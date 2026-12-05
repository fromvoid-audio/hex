//! Seatbelt-contained persistent isolated CLAP session supervisor for arm64
//! macOS (`#2526`–`#2531`, `#2534`), with zero unsafe Rust
//! (`unsafe_code = "forbid"`), explicit instance/operation/GUI generation
//! tracking, bounded per-command deadlines, and direct child reaping
//! (`Child::wait()`).
//!
//! This module does not expose a realtime audio-callback plugin host or bypass
//! macOS Seatbelt containment; each persistent helper runs inside
//! [`crate::containment_macos::MacosContainmentPolicy`] denying network,
//! writes, outside reads, IPC, and descendant forks.

use crate::{
    Module,
    containment_macos::{ContainmentError, MacosContainmentPolicy},
    controlled_path, digest_hex, file_bytes, hash, hex_digest,
    macho_identity::{self, ImageRole},
    receipt_macos::{Notice, RuntimeIdentity},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::{Read, Write},
    num::NonZeroU64,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub const PERSISTENT_SCOPE: &str = "trusted-persistent-never-fork-v1";
pub const PERSISTENT_PLATFORM: &str = "macos-arm64";
pub const HELPER_NAME: &str = "hex-clap-persistent-helper";
pub const RECEIPT_FILE: &str = "controlled-persistent-darwin.json";

pub const MAX_FRAME_PAYLOAD: usize = 256 * 1024;
pub const MAX_BLOCK_FRAMES: u32 = 1024;
pub const MAX_BLOCK_EVENTS: usize = 128;
pub const MAX_STATE_BYTES: usize = 65_536;
pub const MAX_STDERR_BYTES: usize = 64 * 1024;
pub const MAX_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

pub const STATUS_CONTINUE: u32 = 1;
pub const STATUS_CONTINUE_IF_NOT_QUIET: u32 = 2;
pub const STATUS_TAIL: u32 = 3;
pub const STATUS_SLEEP: u32 = 4;
pub const STATUS_SLEEP_SKIPPED: u32 = 5;

pub const CLAP_NOTE_DIALECT_CLAP: u32 = 1 << 0;
pub const CLAP_NOTE_DIALECT_MIDI: u32 = 1 << 1;
pub const GAIN_PARAM_ID: u32 = 0x200001;

pub const CLAP_GUI_API_COCOA: &str = "cocoa";
pub const CLAP_GUI_MIN_SCALE: f64 = 0.5;
pub const CLAP_GUI_MAX_SCALE: f64 = 4.0;
pub const CLAP_GUI_MIN_DIMENSION: u32 = 64;
pub const CLAP_GUI_MAX_DIMENSION: u32 = 8192;
pub const MAX_GUI_HOST_EVENTS: usize = 128;

const REQ_MAGIC: &[u8; 8] = b"HCLPPQ01";
const RESP_MAGIC: &[u8; 8] = b"HCLPPR01";
const PIPE_CHUNK_LIMIT: usize = 512;

const OP_CREATE_INIT: u8 = 1;
const OP_QUERY_PORTS: u8 = 2;
const OP_ACTIVATE: u8 = 3;
const OP_START_PROCESSING: u8 = 4;
const OP_PROCESS_BLOCK: u8 = 5;
const OP_STOP_PROCESSING: u8 = 6;
const OP_DEACTIVATE: u8 = 7;
const OP_FLUSH_PARAMS: u8 = 8;
const OP_SAVE_STATE: u8 = 9;
const OP_LOAD_STATE: u8 = 10;
const OP_RESET: u8 = 11;
const OP_DESTROY_UNLOAD: u8 = 12;
const OP_GUI_QUERY: u8 = 13;
const OP_GUI_CREATE: u8 = 14;
const OP_GUI_SET_SCALE: u8 = 15;
const OP_GUI_SET_SIZE: u8 = 16;
const OP_GUI_SET_PARENT: u8 = 17;
const OP_GUI_SHOW: u8 = 18;
const OP_GUI_HIDE: u8 = 19;
const OP_GUI_DESTROY: u8 = 20;
const OP_GUI_DRAIN_EVENTS: u8 = 21;

const GUI_EV_REQUEST_RESIZE: u8 = 1;
const GUI_EV_REQUEST_SHOW: u8 = 2;
const GUI_EV_REQUEST_HIDE: u8 = 3;
const GUI_EV_CLOSED: u8 = 4;
const GUI_EV_RESIZE_HINTS_CHANGED: u8 = 5;

static NEXT_INSTANCE_GEN: AtomicU64 = AtomicU64::new(1);

/// Exact source digest matching `native/build_persistent_macos.py::PERSISTENT_SOURCE`.
pub fn persistent_source_hash() -> String {
    let mut h = Sha256::new();
    for (name, bytes) in [
        (
            "persistent_helper.cpp",
            include_bytes!("../native/persistent_helper.cpp").as_slice(),
        ),
        (
            "offline_wire.hpp",
            include_bytes!("../native/offline_wire.hpp").as_slice(),
        ),
        (
            "delay_wire.hpp",
            include_bytes!("../native/delay_wire.hpp").as_slice(),
        ),
        (
            "processing_fixture.cpp",
            include_bytes!("../native/processing_fixture.cpp").as_slice(),
        ),
        (
            "midi_fixture.cpp",
            include_bytes!("../native/midi_fixture.cpp").as_slice(),
        ),
        (
            "delay_fixture.cpp",
            include_bytes!("../native/delay_fixture.cpp").as_slice(),
        ),
        (
            "gui_fixture.cpp",
            include_bytes!("../native/gui_fixture.cpp").as_slice(),
        ),
        (
            "platform_identity.hpp",
            include_bytes!("../native/platform_identity.hpp").as_slice(),
        ),
        (
            "macos_runtime.hpp",
            include_bytes!("../native/macos_runtime.hpp").as_slice(),
        ),
    ] {
        h.update(name);
        h.update([0]);
        h.update(bytes);
        h.update([0]);
    }
    digest_hex(h.finalize().into())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PersistentDarwinReceipt {
    pub version: u32,
    pub scope: String,
    pub platform: String,
    pub sdk: String,
    pub source_tree: String,
    pub persistent_source_sha256: String,
    pub owner_uid: u32,
    pub fixture_root: String,
    pub compiler: String,
    pub compiler_version: String,
    pub compiler_sha256: String,
    pub apple_sdk_path: String,
    pub apple_sdk_version: String,
    pub build_commands_sha256: String,
    pub build_closure: BTreeMap<String, String>,
    pub notices: BTreeMap<String, Notice>,
    pub helpers: BTreeMap<String, String>,
    pub modules: Vec<Module>,
    pub runtimes: BTreeMap<String, RuntimeIdentity>,
}

fn is_darwin_abs(path: &str) -> bool {
    path.starts_with('/') && !path.contains('\0') && path.len() <= 4096
}

impl PersistentDarwinReceipt {
    pub fn validate(&self) -> Result<(), PersistentError> {
        let reject = |msg: &str| PersistentError::Receipt(msg.into());
        if self.version != 1
            || self.scope != PERSISTENT_SCOPE
            || self.platform != PERSISTENT_PLATFORM
            || self.sdk != crate::SDK
            || self.persistent_source_sha256 != persistent_source_hash()
            || self.source_tree.len() != 40
            || !self
                .source_tree
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || !is_darwin_abs(&self.fixture_root)
            || !is_darwin_abs(&self.compiler)
            || self.compiler_version.is_empty()
            || self.compiler_version.len() > 1024
            || !is_darwin_abs(&self.apple_sdk_path)
            || self.apple_sdk_version.is_empty()
            || self.apple_sdk_version.len() > 64
            || !hex_digest(&self.compiler_sha256)
            || !hex_digest(&self.build_commands_sha256)
            || self.build_closure.is_empty()
            || self.build_closure.len() > 2048
            || self
                .build_closure
                .iter()
                .any(|(k, v)| k.len() > 4096 || !hex_digest(v))
        {
            return Err(reject("persistent Darwin build/source profile refused"));
        }
        if self.helpers.len() != 1
            || self
                .helpers
                .get(HELPER_NAME)
                .is_none_or(|digest| !hex_digest(digest))
            || self.runtimes.len() != 1
            || !self.runtimes.contains_key(HELPER_NAME)
        {
            return Err(reject("persistent Darwin helper/runtime closure refused"));
        }
        for rt in self.runtimes.values() {
            rt.validate().map_err(PersistentError::Receipt)?;
        }
        if self.notices.len() != 3
            || ["clap", "llvm-libcxx", "apple-sdk"].iter().any(|n| {
                self.notices.get(*n).is_none_or(|v| {
                    !hex_digest(&v.sha256)
                        || v.origin.is_empty()
                        || v.origin.len() > 1024
                        || v.file != format!("notice-{n}.txt")
                })
            })
        {
            return Err(reject("persistent Darwin audited notices missing"));
        }
        if self.modules.is_empty() || self.modules.len() > 64 {
            return Err(reject("persistent module inventory bounds refused"));
        }
        let mut names = BTreeSet::new();
        for m in &self.modules {
            if m.name.is_empty()
                || m.name.contains("descendant")
                || m.binary != format!("{}.clap", m.name)
                || !hex_digest(&m.sha256)
                || !names.insert(m.name.as_str())
            {
                return Err(reject(
                    "only audited unique never-fork persistent modules admitted",
                ));
            }
        }
        Ok(())
    }
}

/// Validated read-only persistent operator artifact root.
pub struct PersistentDarwinRoot {
    receipt: PersistentDarwinReceipt,
    root: PathBuf,
}

impl PersistentDarwinRoot {
    pub fn open(root: &Path) -> Result<Self, PersistentError> {
        let canonical = root
            .canonicalize()
            .map_err(|e| PersistentError::Receipt(format!("persistent root unavailable: {e}")))?;
        let receipt_path =
            controlled_path(&canonical, RECEIPT_FILE).map_err(PersistentError::Receipt)?;
        let bytes = file_bytes(&receipt_path, 512 * 1024).map_err(PersistentError::Receipt)?;
        let receipt: PersistentDarwinReceipt = serde_json::from_slice(&bytes)
            .map_err(|_| PersistentError::Receipt("persistent receipt syntax refused".into()))?;
        receipt.validate()?;
        if receipt.fixture_root != canonical.to_string_lossy() {
            return Err(PersistentError::Receipt(
                "persistent fixture root binding mismatch".into(),
            ));
        }
        validate_readonly_root(&canonical, receipt.owner_uid)?;
        let commands =
            controlled_path(&canonical, "build-commands.json").map_err(PersistentError::Receipt)?;
        let commands_bytes = file_bytes(&commands, 512 * 1024).map_err(PersistentError::Receipt)?;
        if hash(&commands_bytes) != receipt.build_commands_sha256 {
            return Err(PersistentError::Receipt(
                "build-commands audit hash mismatch".into(),
            ));
        }
        for notice in receipt.notices.values() {
            let p = controlled_path(&canonical, &notice.file).map_err(PersistentError::Receipt)?;
            let nbytes = file_bytes(&p, 512 * 1024).map_err(PersistentError::Receipt)?;
            if hash(&nbytes) != notice.sha256 {
                return Err(PersistentError::Receipt(
                    "notice bytes hash mismatch".into(),
                ));
            }
        }
        let opened = Self {
            receipt,
            root: canonical,
        };
        let _ = opened.helper_path()?;
        Ok(opened)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn receipt(&self) -> &PersistentDarwinReceipt {
        &self.receipt
    }

    pub fn helper_path(&self) -> Result<PathBuf, PersistentError> {
        let digest = self
            .receipt
            .helpers
            .get(HELPER_NAME)
            .ok_or_else(|| PersistentError::Receipt("missing helper digest".into()))?;
        let path = controlled_path(&self.root, HELPER_NAME).map_err(PersistentError::Receipt)?;
        validate_owner_file(&path, self.receipt.owner_uid, false)?;
        let bytes = file_bytes(&path, crate::MAX_BINARY).map_err(PersistentError::Receipt)?;
        macho_identity::validate(&bytes, digest, ImageRole::Helper)
            .map_err(PersistentError::Receipt)?;
        Ok(path)
    }

    pub fn module_path(&self, name: &str) -> Result<PathBuf, PersistentError> {
        if name.contains("descendant") {
            return Err(PersistentError::Receipt(
                "forking descendant fixtures are refused".into(),
            ));
        }
        let module = self
            .receipt
            .modules
            .iter()
            .find(|m| m.name == name)
            .ok_or_else(|| {
                PersistentError::Receipt(format!("unknown persistent module: {name}"))
            })?;
        let path = controlled_path(&self.root, &module.binary).map_err(PersistentError::Receipt)?;
        validate_owner_file(&path, self.receipt.owner_uid, false)?;
        let bytes = file_bytes(&path, crate::MAX_BINARY).map_err(PersistentError::Receipt)?;
        macho_identity::validate(&bytes, &module.sha256, ImageRole::Module)
            .map_err(PersistentError::Receipt)?;
        Ok(path)
    }
}

#[cfg(unix)]
fn validate_owner_file(path: &Path, uid: u32, directory: bool) -> Result<(), PersistentError> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)
        .map_err(|_| PersistentError::Receipt("operator ownership unavailable".into()))?;
    if meta.uid() != uid
        || meta.mode() & 0o222 != 0
        || (directory && !meta.is_dir())
        || (!directory && !meta.is_file())
    {
        return Err(PersistentError::Receipt(
            "operator root/image ownership or write policy refused".into(),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn validate_readonly_root(root: &Path, uid: u32) -> Result<(), PersistentError> {
    validate_owner_file(root, uid, true)?;
    let entries = std::fs::read_dir(root)
        .map_err(|_| PersistentError::Receipt("sealed persistent root unavailable".into()))?;
    for (index, entry) in entries.enumerate() {
        if index >= 512 {
            return Err(PersistentError::Receipt(
                "sealed persistent root entry ceiling exceeded".into(),
            ));
        }
        let path = entry
            .map_err(|_| PersistentError::Receipt("sealed persistent root listing failed".into()))?
            .path();
        validate_owner_file(&path, uid, false)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn validate_owner_file(_: &Path, _: u32, _: bool) -> Result<(), PersistentError> {
    Err(PersistentError::UnsupportedPlatform)
}

#[cfg(not(unix))]
fn validate_readonly_root(_: &Path, _: u32) -> Result<(), PersistentError> {
    Err(PersistentError::UnsupportedPlatform)
}

/// Unique generation handle identifying one spawned helper instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionToken {
    pub instance_gen: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionPhase {
    Spawned,
    Initialized,
    Active,
    Processing,
    Faulted,
    Closed,
    Crashed,
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperErrorCode {
    Protocol,
    Generation,
    Phase,
    InitFailed,
    BusLayout,
    ActivateFailed,
    Validation,
    StateLoadRefused,
    StateSaveFailed,
    ProcessFault,
    TeardownFault,
    GuiUnsupported,
    GuiFailed,
    Unknown(u16),
}

impl HelperErrorCode {
    fn from_u16(code: u16) -> Self {
        match code {
            1 => Self::Protocol,
            2 => Self::Generation,
            3 => Self::Phase,
            4 => Self::InitFailed,
            5 => Self::BusLayout,
            6 => Self::ActivateFailed,
            7 => Self::Validation,
            8 => Self::StateLoadRefused,
            9 => Self::StateSaveFailed,
            10 => Self::ProcessFault,
            11 => Self::TeardownFault,
            12 => Self::GuiUnsupported,
            13 => Self::GuiFailed,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersistentError {
    UnsupportedPlatform,
    Containment(ContainmentError),
    Receipt(String),
    InvalidTimeout,
    SpawnFailed(String),
    StaleGeneration {
        expected: u64,
        actual: u64,
    },
    InvalidPhase {
        phase: SessionPhase,
        operation: &'static str,
    },
    SessionUnavailable(SessionPhase),
    Validation(String),
    HelperRefused {
        code: HelperErrorCode,
        faulted: bool,
        message: String,
        lifecycle: Vec<String>,
    },
    TimedOut {
        direct_reaped: bool,
        stderr: String,
    },
    Crashed {
        direct_reaped: bool,
        exit_code: Option<i32>,
        stderr: String,
    },
    Protocol(String),
}

impl fmt::Display for PersistentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => {
                write!(
                    f,
                    "persistent macOS CLAP helper is unsupported on this host"
                )
            }
            Self::Containment(e) => write!(f, "containment error: {e}"),
            Self::Receipt(msg) => write!(f, "persistent receipt error: {msg}"),
            Self::InvalidTimeout => {
                write!(f, "command timeout must be positive and <= 30s")
            }
            Self::SpawnFailed(msg) => write!(f, "persistent helper spawn failed: {msg}"),
            Self::StaleGeneration { expected, actual } => {
                write!(
                    f,
                    "stale session token refused (expected gen {expected}, got {actual})"
                )
            }
            Self::InvalidPhase { phase, operation } => {
                write!(f, "operation `{operation}` invalid in phase {phase:?}")
            }
            Self::SessionUnavailable(phase) => {
                write!(
                    f,
                    "persistent session unavailable in terminal phase {phase:?}"
                )
            }
            Self::Validation(msg) => write!(f, "input validation refused: {msg}"),
            Self::HelperRefused {
                code,
                faulted,
                message,
                ..
            } => write!(f, "helper refused ({code:?}, faulted={faulted}): {message}"),
            Self::TimedOut { direct_reaped, .. } => {
                write!(
                    f,
                    "persistent helper command timed out (direct_reaped={direct_reaped})"
                )
            }
            Self::Crashed {
                direct_reaped,
                exit_code,
                ..
            } => write!(
                f,
                "persistent helper crashed/exited (direct_reaped={direct_reaped}, exit_code={exit_code:?})"
            ),
            Self::Protocol(msg) => write!(f, "persistent protocol error: {msg}"),
        }
    }
}

impl std::error::Error for PersistentError {}

#[derive(Clone, Debug, PartialEq)]
pub enum PersistentEvent {
    ParamValue {
        offset: u32,
        param_id: u32,
        value: f64,
    },
    Midi {
        offset: u32,
        port_index: u16,
        data: [u8; 3],
    },
    NoteOn {
        offset: u32,
        port_index: i16,
        channel: i16,
        key: i16,
        note_id: i32,
        velocity: f64,
    },
    NoteOff {
        offset: u32,
        port_index: i16,
        channel: i16,
        key: i16,
        note_id: i32,
        velocity: f64,
    },
}

impl PersistentEvent {
    pub fn offset(&self) -> u32 {
        match *self {
            Self::ParamValue { offset, .. }
            | Self::Midi { offset, .. }
            | Self::NoteOn { offset, .. }
            | Self::NoteOff { offset, .. } => offset,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OutputParamEvent {
    pub offset: u32,
    pub flags: u32,
    pub param_id: u32,
    pub frame: u64,
    pub value: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParamDescriptor {
    pub id: u32,
    pub flags: u32,
    pub min_value: f64,
    pub max_value: f64,
    pub default_value: f64,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginIdentity {
    pub plugin_id: String,
    pub plugin_name: String,
    pub api_version: [u32; 3],
}

#[derive(Clone, Debug, PartialEq)]
pub struct PortLayout {
    pub plugin_id: String,
    pub audio_in_count: u32,
    pub audio_out_count: u32,
    pub audio_in_channels: u32,
    pub audio_out_channels: u32,
    pub note_in_count: u32,
    pub note_out_count: u32,
    pub note_in_supported_dialects: u32,
    pub note_in_preferred_dialect: u32,
    pub params: Vec<ParamDescriptor>,
    pub latency_known: bool,
    pub latency_frames: u32,
    pub tail_frames: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActivateResult {
    pub latency_frames: u32,
    pub tail_frames: u32,
    pub admitted_gain: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct ProcessBlockRequest<'a> {
    pub left: &'a [f32],
    pub right: &'a [f32],
    pub events: &'a [PersistentEvent],
    pub is_drain: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProcessBlockOutput {
    pub start_frame: u64,
    pub end_frame: u64,
    pub status: u32,
    pub latency_frames: u32,
    pub tail_frames: u32,
    pub max_tail_frames: u32,
    pub drained_frames: u32,
    pub left: Vec<f32>,
    pub right: Vec<f32>,
    pub out_events: Vec<OutputParamEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedState {
    pub frame_clock: u64,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoadedState {
    pub frame_clock: u64,
    pub admitted_gain: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeardownReceipt {
    pub unloaded_cleanly: bool,
    pub direct_reaped: bool,
    pub exit_code: Option<i32>,
    pub lifecycle: Vec<String>,
    pub callbacks: Vec<String>,
    pub stderr: String,
    pub profile_sha256: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistentGuiPhase {
    Closed,
    Created,
    Visible,
    Hidden,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersistentGuiCapabilities {
    pub has_extension: bool,
    pub api_supported: bool,
    pub preferred_api: Option<String>,
    pub preferred_is_floating: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PersistentGuiState {
    pub gui_gen: NonZeroU64,
    pub api: String,
    pub width: u32,
    pub height: u32,
    pub can_resize: bool,
    pub scale: f64,
    pub can_resize_horizontally: bool,
    pub can_resize_vertically: bool,
    pub preserve_aspect_ratio: bool,
    pub aspect_ratio_width: u32,
    pub aspect_ratio_height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PersistentGuiDestroyReport {
    pub destroyed_gui_gen: NonZeroU64,
    pub refused_callbacks_after_destroy: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistentGuiHostEvent {
    RequestResize {
        gui_gen: NonZeroU64,
        width: u32,
        height: u32,
    },
    RequestShow {
        gui_gen: NonZeroU64,
    },
    RequestHide {
        gui_gen: NonZeroU64,
    },
    Closed {
        gui_gen: NonZeroU64,
        was_destroyed: bool,
    },
    ResizeHintsChanged {
        gui_gen: NonZeroU64,
    },
}

/// Wire writer for `HCLPPQ01` payloads.
struct WireWriter {
    buf: Vec<u8>,
}

impl WireWriter {
    fn new(instance_gen: u64, op_gen: u64, opcode: u8) -> Self {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(&instance_gen.to_le_bytes());
        buf.extend_from_slice(&op_gen.to_le_bytes());
        buf.push(opcode);
        Self { buf }
    }

    fn push_u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    fn push_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn push_i16(&mut self, v: i16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn push_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn push_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn push_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn push_f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    fn push_f64(&mut self, v: f64) {
        self.buf.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    fn push_blob(&mut self, bytes: &[u8]) -> Result<(), PersistentError> {
        let len = u32::try_from(bytes.len())
            .map_err(|_| PersistentError::Validation("blob length overflow".into()))?;
        self.push_u32(len);
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    fn into_framed(self) -> Result<Vec<u8>, PersistentError> {
        if self.buf.len() > MAX_FRAME_PAYLOAD {
            return Err(PersistentError::Validation(
                "request frame exceeds payload ceiling".into(),
            ));
        }
        let len = u32::try_from(self.buf.len())
            .map_err(|_| PersistentError::Validation("request frame length overflow".into()))?;
        let mut frame = Vec::with_capacity(12 + self.buf.len());
        frame.extend_from_slice(REQ_MAGIC);
        frame.extend_from_slice(&len.to_le_bytes());
        frame.extend_from_slice(&self.buf);
        Ok(frame)
    }
}

struct WireReader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> WireReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], PersistentError> {
        let end = self
            .at
            .checked_add(n)
            .ok_or_else(|| PersistentError::Protocol("wire offset overflow".into()))?;
        let slice = self
            .bytes
            .get(self.at..end)
            .ok_or_else(|| PersistentError::Protocol("truncated response frame".into()))?;
        self.at = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, PersistentError> {
        let b = self.take(1)?;
        Ok(b[0])
    }

    fn u16(&mut self) -> Result<u16, PersistentError> {
        let b: [u8; 2] = self
            .take(2)?
            .try_into()
            .map_err(|_| PersistentError::Protocol("u16 width".into()))?;
        Ok(u16::from_le_bytes(b))
    }

    fn u32(&mut self) -> Result<u32, PersistentError> {
        let b: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| PersistentError::Protocol("u32 width".into()))?;
        Ok(u32::from_le_bytes(b))
    }

    fn u64(&mut self) -> Result<u64, PersistentError> {
        let b: [u8; 8] = self
            .take(8)?
            .try_into()
            .map_err(|_| PersistentError::Protocol("u64 width".into()))?;
        Ok(u64::from_le_bytes(b))
    }

    fn f32(&mut self) -> Result<f32, PersistentError> {
        Ok(f32::from_bits(self.u32()?))
    }

    fn f64(&mut self) -> Result<f64, PersistentError> {
        Ok(f64::from_bits(self.u64()?))
    }

    fn blob(&mut self, limit: usize) -> Result<Vec<u8>, PersistentError> {
        let len = self.u32()? as usize;
        if len > limit {
            return Err(PersistentError::Protocol(
                "response blob exceeds cap".into(),
            ));
        }
        Ok(self.take(len)?.to_vec())
    }

    fn text(&mut self, limit: usize) -> Result<String, PersistentError> {
        let bytes = self.blob(limit)?;
        let s = String::from_utf8(bytes)
            .map_err(|_| PersistentError::Protocol("invalid UTF-8 in response".into()))?;
        if s.contains('\0') {
            return Err(PersistentError::Protocol(
                "embedded NUL in response string".into(),
            ));
        }
        Ok(s)
    }

    fn string_list(
        &mut self,
        max_items: usize,
        max_len: usize,
    ) -> Result<Vec<String>, PersistentError> {
        let count = self.u32()? as usize;
        if count > max_items {
            return Err(PersistentError::Protocol(
                "response list exceeds cap".into(),
            ));
        }
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.text(max_len)?);
        }
        Ok(out)
    }

    fn finish(self) -> Result<(), PersistentError> {
        if self.at != self.bytes.len() {
            return Err(PersistentError::Protocol("trailing response bytes".into()));
        }
        Ok(())
    }
}

/// Decoded response header + validated body cursor.
enum ParsedResponse<'a> {
    Ok(WireReader<'a>),
    Err {
        code: HelperErrorCode,
        faulted: bool,
        message: String,
        lifecycle: Vec<String>,
    },
}

fn parse_response_payload<'a>(
    payload: &'a [u8],
    expected_instance_gen: u64,
    expected_op_gen: u64,
    expected_opcode: u8,
) -> Result<ParsedResponse<'a>, PersistentError> {
    let mut r = WireReader::new(payload);
    let inst = r.u64()?;
    let op = r.u64()?;
    let code = r.u8()?;
    let ok = r.u8()?;
    if inst != expected_instance_gen || op != expected_op_gen || code != expected_opcode {
        return Err(PersistentError::StaleGeneration {
            expected: expected_instance_gen,
            actual: inst,
        });
    }
    if ok == 0 {
        let err_code = HelperErrorCode::from_u16(r.u16()?);
        let faulted = r.u8()? != 0;
        let message = r.text(512)?;
        let lifecycle = r.string_list(256, 512)?;
        r.finish()?;
        return Ok(ParsedResponse::Err {
            code: err_code,
            faulted,
            message,
            lifecycle,
        });
    }
    if ok != 1 {
        return Err(PersistentError::Protocol("invalid response ok byte".into()));
    }
    Ok(ParsedResponse::Ok(r))
}

fn validate_process_request(req: &ProcessBlockRequest<'_>) -> Result<u32, PersistentError> {
    if req.left.len() != req.right.len() {
        return Err(PersistentError::Validation(
            "left and right channel lengths must match".into(),
        ));
    }
    let frames = u32::try_from(req.left.len())
        .map_err(|_| PersistentError::Validation("frame count overflow".into()))?;
    if frames == 0 || frames > MAX_BLOCK_FRAMES {
        return Err(PersistentError::Validation(format!(
            "block frames {frames} outside 1..={MAX_BLOCK_FRAMES}"
        )));
    }
    if req.events.len() > MAX_BLOCK_EVENTS {
        return Err(PersistentError::Validation(format!(
            "event count {} exceeds {MAX_BLOCK_EVENTS}",
            req.events.len()
        )));
    }
    if req.is_drain && !req.events.is_empty() {
        return Err(PersistentError::Validation(
            "drain block must not contain events".into(),
        ));
    }
    let mut prev_offset = 0u32;
    for (idx, ev) in req.events.iter().enumerate() {
        let offset = ev.offset();
        if offset >= frames || (idx > 0 && offset < prev_offset) {
            return Err(PersistentError::Validation(
                "event offset out of bounds or non-monotonic".into(),
            ));
        }
        prev_offset = offset;
        match *ev {
            PersistentEvent::ParamValue { value, .. } => {
                if !value.is_finite() {
                    return Err(PersistentError::Validation(
                        "non-finite parameter value".into(),
                    ));
                }
            }
            PersistentEvent::Midi { .. } => {}
            PersistentEvent::NoteOn {
                port_index,
                channel,
                key,
                velocity,
                ..
            }
            | PersistentEvent::NoteOff {
                port_index,
                channel,
                key,
                velocity,
                ..
            } => {
                if port_index < 0
                    || !(0..=15).contains(&channel)
                    || !(0..=127).contains(&key)
                    || !velocity.is_finite()
                    || !(0.0..=1.0).contains(&velocity)
                {
                    return Err(PersistentError::Validation(
                        "CLAP note event fields out of range".into(),
                    ));
                }
            }
        }
    }
    for &sample in req.left.iter().chain(req.right.iter()) {
        if !sample.is_finite() {
            return Err(PersistentError::Validation("non-finite input PCM".into()));
        }
        if req.is_drain && sample != 0.0 {
            return Err(PersistentError::Validation(
                "drain input PCM must be strictly zero".into(),
            ));
        }
    }
    Ok(frames)
}

fn validate_gui_query_api(api: &str) -> Result<(), PersistentError> {
    if api.is_empty() || api.len() > 32 || api.contains('\0') {
        return Err(PersistentError::Validation(
            "invalid CLAP GUI API identifier".into(),
        ));
    }
    Ok(())
}

fn validate_gui_create_target(api: &str, is_floating: bool) -> Result<(), PersistentError> {
    validate_gui_query_api(api)?;
    if api != CLAP_GUI_API_COCOA {
        return Err(PersistentError::Validation(format!(
            "unsupported CLAP GUI API `{api}`; only `{CLAP_GUI_API_COCOA}` is supported"
        )));
    }
    if is_floating {
        return Err(PersistentError::Validation(
            "floating CLAP GUI windows are unsupported".into(),
        ));
    }
    Ok(())
}

fn validate_gui_scale(scale: f64) -> Result<(), PersistentError> {
    if !scale.is_finite() || !(CLAP_GUI_MIN_SCALE..=CLAP_GUI_MAX_SCALE).contains(&scale) {
        return Err(PersistentError::Validation(format!(
            "CLAP GUI scale must be finite and within {CLAP_GUI_MIN_SCALE}..={CLAP_GUI_MAX_SCALE}"
        )));
    }
    Ok(())
}

fn validate_gui_dimensions(width: u32, height: u32) -> Result<(), PersistentError> {
    if !(CLAP_GUI_MIN_DIMENSION..=CLAP_GUI_MAX_DIMENSION).contains(&width)
        || !(CLAP_GUI_MIN_DIMENSION..=CLAP_GUI_MAX_DIMENSION).contains(&height)
    {
        return Err(PersistentError::Validation(format!(
            "CLAP GUI dimensions {width}x{height} outside {CLAP_GUI_MIN_DIMENSION}..={CLAP_GUI_MAX_DIMENSION}"
        )));
    }
    Ok(())
}

fn decode_gui_host_events(
    r: &mut WireReader<'_>,
    expected_gui_gen: Option<NonZeroU64>,
) -> Result<Vec<PersistentGuiHostEvent>, PersistentError> {
    let count = r.u32()? as usize;
    if count > MAX_GUI_HOST_EVENTS {
        return Err(PersistentError::Protocol(
            "GUI host event count exceeds ceiling".into(),
        ));
    }
    if expected_gui_gen.is_none() && count > 0 {
        return Err(PersistentError::StaleGeneration {
            expected: 0,
            actual: 1,
        });
    }
    let mut events = Vec::with_capacity(count);
    for _ in 0..count {
        let kind = r.u8()?;
        let raw_gen = r.u64()?;
        let width = r.u32()?;
        let height = r.u32()?;
        let was_destroyed = r.u8()? != 0;
        let expected = expected_gui_gen.map(NonZeroU64::get).unwrap_or(0);
        let Some(gui_gen) = NonZeroU64::new(raw_gen) else {
            return Err(PersistentError::StaleGeneration {
                expected,
                actual: 0,
            });
        };
        if raw_gen != expected {
            return Err(PersistentError::StaleGeneration {
                expected,
                actual: raw_gen,
            });
        }
        let ev = match kind {
            GUI_EV_REQUEST_RESIZE => {
                validate_gui_dimensions(width, height).map_err(|_| {
                    PersistentError::Protocol("helper emitted invalid GUI resize dimensions".into())
                })?;
                PersistentGuiHostEvent::RequestResize {
                    gui_gen,
                    width,
                    height,
                }
            }
            GUI_EV_REQUEST_SHOW => PersistentGuiHostEvent::RequestShow { gui_gen },
            GUI_EV_REQUEST_HIDE => PersistentGuiHostEvent::RequestHide { gui_gen },
            GUI_EV_CLOSED => PersistentGuiHostEvent::Closed {
                gui_gen,
                was_destroyed,
            },
            GUI_EV_RESIZE_HINTS_CHANGED => PersistentGuiHostEvent::ResizeHintsChanged { gui_gen },
            _ => {
                return Err(PersistentError::Protocol(
                    "unknown GUI host event kind".into(),
                ));
            }
        };
        events.push(ev);
    }
    Ok(events)
}

/// Seatbelt-contained supervisor owning one persistent isolated CLAP helper process.
pub struct PersistentClapSession {
    instance_gen: u64,
    op_gen: u64,
    next_gui_gen: u64,
    gui_gen: Option<NonZeroU64>,
    gui_phase: PersistentGuiPhase,
    gui_parent_attached: bool,
    phase: SessionPhase,
    command_timeout: Duration,
    profile_sha256: String,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    stderr_reader: Option<JoinHandle<Vec<u8>>>,
    direct_reaped: bool,
    last_exit_code: Option<i32>,
    captured_stderr: String,
}

impl PersistentClapSession {
    /// Launch `hex-clap-persistent-helper` inside macOS Seatbelt containment,
    /// granting read + `file-map-executable` only within `root`.
    pub fn spawn(
        root: &PersistentDarwinRoot,
        command_timeout: Duration,
    ) -> Result<Self, PersistentError> {
        if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            return Err(PersistentError::UnsupportedPlatform);
        }
        if command_timeout.is_zero() || command_timeout > MAX_COMMAND_TIMEOUT {
            return Err(PersistentError::InvalidTimeout);
        }
        let helper_path = root.helper_path()?;
        let allowed_root = root.root().to_path_buf();
        let policy = MacosContainmentPolicy::new(vec![allowed_root.clone()]);
        let profile = policy
            .render_profile_with_executable_roots(&helper_path, &[allowed_root])
            .map_err(PersistentError::Containment)?;
        let (canonical_helper, _) = policy
            .validate(&helper_path)
            .map_err(PersistentError::Containment)?;
        let profile_sha256 = hash(profile.as_bytes());
        let instance_gen = NEXT_INSTANCE_GEN.fetch_add(1, Ordering::Relaxed);

        let mut cmd = Command::new(&policy.sandbox_exec);
        cmd.arg("-p")
            .arg(&profile)
            .arg(&canonical_helper)
            .arg(instance_gen.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| PersistentError::SpawnFailed(e.to_string()))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let mut stderr = child.stderr.take();
        let stderr_reader = std::thread::spawn(move || read_bounded_stderr(stderr.as_mut()));

        Ok(Self {
            instance_gen,
            op_gen: 0,
            next_gui_gen: 1,
            gui_gen: None,
            gui_phase: PersistentGuiPhase::Closed,
            gui_parent_attached: false,
            phase: SessionPhase::Spawned,
            command_timeout,
            profile_sha256,
            child: Some(child),
            stdin,
            stdout,
            stderr_reader: Some(stderr_reader),
            direct_reaped: false,
            last_exit_code: None,
            captured_stderr: String::new(),
        })
    }

    pub fn token(&self) -> SessionToken {
        SessionToken {
            instance_gen: self.instance_gen,
        }
    }

    pub fn instance_gen(&self) -> u64 {
        self.instance_gen
    }

    pub fn last_op_gen(&self) -> u64 {
        self.op_gen
    }

    pub fn active_gui_gen(&self) -> Option<NonZeroU64> {
        self.gui_gen
    }

    pub fn gui_phase(&self) -> PersistentGuiPhase {
        self.gui_phase
    }

    pub fn phase(&self) -> SessionPhase {
        self.phase
    }

    pub fn profile_sha256(&self) -> &str {
        &self.profile_sha256
    }

    pub fn is_direct_reaped(&self) -> bool {
        self.direct_reaped
    }

    pub fn captured_stderr(&self) -> &str {
        &self.captured_stderr
    }

    fn verify_token(&self, token: SessionToken) -> Result<(), PersistentError> {
        if token.instance_gen != self.instance_gen {
            return Err(PersistentError::StaleGeneration {
                expected: self.instance_gen,
                actual: token.instance_gen,
            });
        }
        Ok(())
    }

    fn verify_alive(&self) -> Result<(), PersistentError> {
        match self.phase {
            SessionPhase::Closed | SessionPhase::Crashed | SessionPhase::TimedOut => {
                Err(PersistentError::SessionUnavailable(self.phase))
            }
            _ => Ok(()),
        }
    }

    fn next_op_gen(&mut self) -> Result<u64, PersistentError> {
        self.op_gen = self
            .op_gen
            .checked_add(1)
            .ok_or_else(|| PersistentError::Protocol("op_gen overflow".into()))?;
        Ok(self.op_gen)
    }

    pub fn create_and_init(
        &mut self,
        token: SessionToken,
        module_path: &Path,
        plugin_id: Option<&str>,
    ) -> Result<PluginIdentity, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Spawned {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "create_and_init",
            });
        }
        let path_str = module_path
            .to_str()
            .ok_or_else(|| PersistentError::Validation("module path must be valid UTF-8".into()))?;
        if path_str.is_empty() || path_str.len() > 2048 || path_str.contains('\0') {
            return Err(PersistentError::Validation("invalid module path".into()));
        }
        let id_str = plugin_id.unwrap_or("");
        if id_str.len() > 256 || id_str.contains('\0') {
            return Err(PersistentError::Validation("invalid plugin id".into()));
        }

        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_CREATE_INIT);
        w.push_blob(path_str.as_bytes())?;
        w.push_blob(id_str.as_bytes())?;
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_CREATE_INIT)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let plugin_id = r.text(256)?;
                let plugin_name = r.text(256)?;
                let api_version = [r.u32()?, r.u32()?, r.u32()?];
                r.finish()?;
                self.phase = SessionPhase::Initialized;
                Ok(PluginIdentity {
                    plugin_id,
                    plugin_name,
                    api_version,
                })
            }
        }
    }

    pub fn query_ports(&mut self, token: SessionToken) -> Result<PortLayout, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if !matches!(
            self.phase,
            SessionPhase::Initialized | SessionPhase::Active | SessionPhase::Processing
        ) {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "query_ports",
            });
        }
        let op_gen = self.next_op_gen()?;
        let w = WireWriter::new(self.instance_gen, op_gen, OP_QUERY_PORTS);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_QUERY_PORTS)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let plugin_id = r.text(256)?;
                let audio_in_count = r.u32()?;
                let audio_out_count = r.u32()?;
                let audio_in_channels = r.u32()?;
                let audio_out_channels = r.u32()?;
                let note_in_count = r.u32()?;
                let note_out_count = r.u32()?;
                let note_in_supported_dialects = r.u32()?;
                let note_in_preferred_dialect = r.u32()?;
                let pcount = r.u32()? as usize;
                if pcount > 64 {
                    return Err(PersistentError::Protocol(
                        "parameter descriptor count exceeds ceiling".into(),
                    ));
                }
                let mut params = Vec::with_capacity(pcount);
                for _ in 0..pcount {
                    params.push(ParamDescriptor {
                        id: r.u32()?,
                        flags: r.u32()?,
                        min_value: r.f64()?,
                        max_value: r.f64()?,
                        default_value: r.f64()?,
                        name: r.text(256)?,
                    });
                }
                let latency_known = r.u8()? != 0;
                let latency_frames = r.u32()?;
                let tail_frames = r.u32()?;
                r.finish()?;
                Ok(PortLayout {
                    plugin_id,
                    audio_in_count,
                    audio_out_count,
                    audio_in_channels,
                    audio_out_channels,
                    note_in_count,
                    note_out_count,
                    note_in_supported_dialects,
                    note_in_preferred_dialect,
                    params,
                    latency_known,
                    latency_frames,
                    tail_frames,
                })
            }
        }
    }

    pub fn activate(
        &mut self,
        token: SessionToken,
        sample_rate: u32,
        min_frames: u32,
        max_frames: u32,
    ) -> Result<ActivateResult, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Initialized {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "activate",
            });
        }
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_ACTIVATE);
        w.push_u32(sample_rate);
        w.push_u32(min_frames);
        w.push_u32(max_frames);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_ACTIVATE)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let latency_frames = r.u32()?;
                let tail_frames = r.u32()?;
                let admitted_gain = r.f64()?;
                r.finish()?;
                self.phase = SessionPhase::Active;
                Ok(ActivateResult {
                    latency_frames,
                    tail_frames,
                    admitted_gain,
                })
            }
        }
    }

    pub fn start_processing(&mut self, token: SessionToken) -> Result<(), PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Active {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "start_processing",
            });
        }
        let op_gen = self.next_op_gen()?;
        let w = WireWriter::new(self.instance_gen, op_gen, OP_START_PROCESSING);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_START_PROCESSING)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(r) => {
                r.finish()?;
                self.phase = SessionPhase::Processing;
                Ok(())
            }
        }
    }

    pub fn process_block(
        &mut self,
        token: SessionToken,
        req: ProcessBlockRequest<'_>,
    ) -> Result<ProcessBlockOutput, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Processing {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "process_block",
            });
        }
        let frames = validate_process_request(&req)?;
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_PROCESS_BLOCK);
        w.push_u32(frames);
        w.push_u8(if req.is_drain { 1 } else { 0 });
        w.push_u32(req.events.len() as u32);
        for ev in req.events {
            match *ev {
                PersistentEvent::ParamValue {
                    offset,
                    param_id,
                    value,
                } => {
                    w.push_u8(0);
                    w.push_u32(offset);
                    w.push_u32(param_id);
                    w.push_f64(value);
                }
                PersistentEvent::Midi {
                    offset,
                    port_index,
                    data,
                } => {
                    w.push_u8(1);
                    w.push_u32(offset);
                    w.push_u16(port_index);
                    w.push_u8(data[0]);
                    w.push_u8(data[1]);
                    w.push_u8(data[2]);
                }
                PersistentEvent::NoteOn {
                    offset,
                    port_index,
                    channel,
                    key,
                    note_id,
                    velocity,
                } => {
                    w.push_u8(2);
                    w.push_u32(offset);
                    w.push_i16(port_index);
                    w.push_i16(channel);
                    w.push_i16(key);
                    w.push_i32(note_id);
                    w.push_f64(velocity);
                }
                PersistentEvent::NoteOff {
                    offset,
                    port_index,
                    channel,
                    key,
                    note_id,
                    velocity,
                } => {
                    w.push_u8(3);
                    w.push_u32(offset);
                    w.push_i16(port_index);
                    w.push_i16(channel);
                    w.push_i16(key);
                    w.push_i32(note_id);
                    w.push_f64(velocity);
                }
            }
        }
        for &s in req.left {
            w.push_f32(s);
        }
        for &s in req.right {
            w.push_f32(s);
        }

        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_PROCESS_BLOCK)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let start_frame = r.u64()?;
                let end_frame = r.u64()?;
                let status = r.u32()?;
                let latency_frames = r.u32()?;
                let tail_frames = r.u32()?;
                let max_tail_frames = r.u32()?;
                let drained_frames = r.u32()?;
                let out_frames = r.u32()?;
                if out_frames != frames
                    || end_frame != start_frame.saturating_add(u64::from(frames))
                {
                    return Err(PersistentError::Protocol(
                        "process_block output frame count or clock mismatch".into(),
                    ));
                }
                let n = out_frames as usize;
                let mut left = Vec::with_capacity(n);
                for _ in 0..n {
                    let v = r.f32()?;
                    if !v.is_finite() {
                        return Err(PersistentError::Protocol(
                            "non-finite left output PCM".into(),
                        ));
                    }
                    left.push(v);
                }
                let mut right = Vec::with_capacity(n);
                for _ in 0..n {
                    let v = r.f32()?;
                    if !v.is_finite() {
                        return Err(PersistentError::Protocol(
                            "non-finite right output PCM".into(),
                        ));
                    }
                    right.push(v);
                }
                let out_ev_count = r.u32()? as usize;
                if out_ev_count > MAX_BLOCK_EVENTS {
                    return Err(PersistentError::Protocol(
                        "output event count exceeds ceiling".into(),
                    ));
                }
                let mut out_events = Vec::with_capacity(out_ev_count);
                for _ in 0..out_ev_count {
                    out_events.push(OutputParamEvent {
                        offset: r.u32()?,
                        flags: r.u32()?,
                        param_id: r.u32()?,
                        frame: r.u64()?,
                        value: r.f64()?,
                    });
                }
                r.finish()?;
                Ok(ProcessBlockOutput {
                    start_frame,
                    end_frame,
                    status,
                    latency_frames,
                    tail_frames,
                    max_tail_frames,
                    drained_frames,
                    left,
                    right,
                    out_events,
                })
            }
        }
    }

    pub fn stop_processing(&mut self, token: SessionToken) -> Result<(), PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if !matches!(self.phase, SessionPhase::Processing | SessionPhase::Active) {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "stop_processing",
            });
        }
        let op_gen = self.next_op_gen()?;
        let w = WireWriter::new(self.instance_gen, op_gen, OP_STOP_PROCESSING);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_STOP_PROCESSING)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(r) => {
                r.finish()?;
                self.phase = SessionPhase::Active;
                Ok(())
            }
        }
    }

    pub fn deactivate(&mut self, token: SessionToken) -> Result<(), PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Active {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "deactivate",
            });
        }
        let op_gen = self.next_op_gen()?;
        let w = WireWriter::new(self.instance_gen, op_gen, OP_DEACTIVATE);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_DEACTIVATE)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(r) => {
                r.finish()?;
                self.phase = SessionPhase::Initialized;
                Ok(())
            }
        }
    }

    pub fn flush_params(
        &mut self,
        token: SessionToken,
        events: &[(u32, f64)],
    ) -> Result<f64, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Initialized {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "flush_params",
            });
        }
        if events.len() > MAX_BLOCK_EVENTS {
            return Err(PersistentError::Validation(
                "flush event count exceeds ceiling".into(),
            ));
        }
        for &(_, v) in events {
            if !v.is_finite() {
                return Err(PersistentError::Validation(
                    "non-finite flush parameter value".into(),
                ));
            }
        }
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_FLUSH_PARAMS);
        w.push_u32(events.len() as u32);
        for &(pid, val) in events {
            w.push_u32(pid);
            w.push_f64(val);
        }
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_FLUSH_PARAMS)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let admitted = r.f64()?;
                r.finish()?;
                Ok(admitted)
            }
        }
    }

    pub fn save_state(&mut self, token: SessionToken) -> Result<SavedState, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Initialized {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "save_state",
            });
        }
        let op_gen = self.next_op_gen()?;
        let w = WireWriter::new(self.instance_gen, op_gen, OP_SAVE_STATE);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_SAVE_STATE)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let frame_clock = r.u64()?;
                let bytes = r.blob(MAX_STATE_BYTES)?;
                r.finish()?;
                Ok(SavedState { frame_clock, bytes })
            }
        }
    }

    pub fn load_state(
        &mut self,
        token: SessionToken,
        frame_clock: u64,
        bytes: &[u8],
    ) -> Result<LoadedState, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Initialized {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "load_state",
            });
        }
        if bytes.len() > MAX_STATE_BYTES || frame_clock > i64::MAX as u64 {
            return Err(PersistentError::Validation(
                "state blob size or restore clock exceeds ceiling".into(),
            ));
        }
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_LOAD_STATE);
        w.push_u64(frame_clock);
        w.push_blob(bytes)?;
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_LOAD_STATE)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let frame_clock = r.u64()?;
                let admitted_gain = r.f64()?;
                r.finish()?;
                Ok(LoadedState {
                    frame_clock,
                    admitted_gain,
                })
            }
        }
    }

    pub fn reset(&mut self, token: SessionToken) -> Result<(), PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if !matches!(self.phase, SessionPhase::Active | SessionPhase::Processing) {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "reset",
            });
        }
        let op_gen = self.next_op_gen()?;
        let w = WireWriter::new(self.instance_gen, op_gen, OP_RESET);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_RESET)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(r) => {
                r.finish()?;
                Ok(())
            }
        }
    }

    /// Cleanly stop, deactivate, destroy, deinit, unload, and directly reap the helper.
    pub fn destroy_and_unload(
        &mut self,
        token: SessionToken,
    ) -> Result<TeardownReceipt, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        let op_gen = self.next_op_gen()?;
        let w = WireWriter::new(self.instance_gen, op_gen, OP_DESTROY_UNLOAD);
        let payload = self.round_trip(w.into_framed()?)?;
        let parsed =
            parse_response_payload(&payload, self.instance_gen, op_gen, OP_DESTROY_UNLOAD)?;

        // Close stdin so the helper sees EOF, keep stdout open as the exit-EOF
        // sentinel for event-driven waiting, and directly reap within command_timeout.
        self.stdin = None;
        let (reaped, exit_code) = self.wait_or_kill_and_reap(self.command_timeout);
        self.phase = SessionPhase::Closed;
        self.clear_gui_state();

        match parsed {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => Err(PersistentError::HelperRefused {
                code,
                faulted,
                message,
                lifecycle,
            }),
            ParsedResponse::Ok(mut r) => {
                let unloaded_cleanly = r.u8()? != 0;
                let lifecycle = r.string_list(256, 512)?;
                let callbacks = r.string_list(256, 512)?;
                r.finish()?;
                Ok(TeardownReceipt {
                    unloaded_cleanly,
                    direct_reaped: reaped,
                    exit_code,
                    lifecycle,
                    callbacks,
                    stderr: self.captured_stderr.clone(),
                    profile_sha256: self.profile_sha256.clone(),
                })
            }
        }
    }

    fn clear_gui_state(&mut self) {
        self.gui_gen = None;
        self.gui_phase = PersistentGuiPhase::Closed;
        self.gui_parent_attached = false;
    }

    fn verify_gui_ready_session(&self, operation: &'static str) -> Result<(), PersistentError> {
        self.verify_alive()?;
        if !matches!(
            self.phase,
            SessionPhase::Initialized | SessionPhase::Active | SessionPhase::Processing
        ) {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation,
            });
        }
        Ok(())
    }

    fn require_live_gui(&self, operation: &'static str) -> Result<NonZeroU64, PersistentError> {
        self.verify_gui_ready_session(operation)?;
        self.gui_gen.ok_or(PersistentError::InvalidPhase {
            phase: self.phase,
            operation,
        })
    }

    /// Probe the plugin's `CLAP_EXT_GUI` capabilities for `api` and `is_floating`.
    pub fn gui_query(
        &mut self,
        api: &str,
        is_floating: bool,
    ) -> Result<PersistentGuiCapabilities, PersistentError> {
        self.verify_gui_ready_session("gui_query")?;
        validate_gui_query_api(api)?;
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_QUERY);
        w.push_blob(api.as_bytes())?;
        w.push_u8(u8::from(is_floating));
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_QUERY)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let has_extension = r.u8()? != 0;
                let api_supported = r.u8()? != 0;
                let has_preferred = r.u8()? != 0;
                let preferred_raw = r.text(32)?;
                let preferred_is_floating = r.u8()? != 0;
                r.finish()?;
                Ok(PersistentGuiCapabilities {
                    has_extension,
                    api_supported,
                    preferred_api: if has_preferred {
                        Some(preferred_raw)
                    } else {
                        None
                    },
                    preferred_is_floating,
                })
            }
        }
    }

    /// Create an embedded Cocoa CLAP GUI instance with a fresh monotonic `gui_gen`.
    pub fn gui_create(
        &mut self,
        api: &str,
        is_floating: bool,
    ) -> Result<PersistentGuiState, PersistentError> {
        self.verify_gui_ready_session("gui_create")?;
        if self.gui_gen.is_some() {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "gui_create",
            });
        }
        validate_gui_create_target(api, is_floating)?;
        let gui_gen = NonZeroU64::new(self.next_gui_gen)
            .ok_or_else(|| PersistentError::Protocol("gui_gen exhausted".into()))?;
        let next_gen = self
            .next_gui_gen
            .checked_add(1)
            .ok_or_else(|| PersistentError::Protocol("gui_gen overflow".into()))?;

        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_CREATE);
        w.push_u64(gui_gen.get());
        w.push_blob(api.as_bytes())?;
        w.push_u8(u8::from(is_floating));
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_CREATE)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let ack_gen = r.u64()?;
                if ack_gen != gui_gen.get() {
                    return Err(PersistentError::StaleGeneration {
                        expected: gui_gen.get(),
                        actual: ack_gen,
                    });
                }
                let ack_api = r.text(32)?;
                let width = r.u32()?;
                let height = r.u32()?;
                let can_resize = r.u8()? != 0;
                let scale = r.f64()?;
                let can_resize_horizontally = r.u8()? != 0;
                let can_resize_vertically = r.u8()? != 0;
                let preserve_aspect_ratio = r.u8()? != 0;
                let aspect_ratio_width = r.u32()?;
                let aspect_ratio_height = r.u32()?;
                r.finish()?;
                validate_gui_dimensions(width, height).map_err(|_| {
                    PersistentError::Protocol("helper returned out-of-bounds GUI size".into())
                })?;
                validate_gui_scale(scale).map_err(|_| {
                    PersistentError::Protocol("helper returned invalid GUI scale".into())
                })?;
                self.next_gui_gen = next_gen;
                self.gui_gen = Some(gui_gen);
                self.gui_phase = PersistentGuiPhase::Created;
                self.gui_parent_attached = false;
                Ok(PersistentGuiState {
                    gui_gen,
                    api: ack_api,
                    width,
                    height,
                    can_resize,
                    scale,
                    can_resize_horizontally,
                    can_resize_vertically,
                    preserve_aspect_ratio,
                    aspect_ratio_width,
                    aspect_ratio_height,
                })
            }
        }
    }

    /// Set a validated finite GUI display scale factor within `0.5..=4.0`.
    pub fn gui_set_scale(&mut self, scale: f64) -> Result<(), PersistentError> {
        let gui_gen = self.require_live_gui("gui_set_scale")?;
        validate_gui_scale(scale)?;
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_SET_SCALE);
        w.push_u64(gui_gen.get());
        w.push_f64(scale);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_SET_SCALE)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let ack_gen = r.u64()?;
                let ack_scale = r.f64()?;
                r.finish()?;
                if ack_gen != gui_gen.get() {
                    return Err(PersistentError::StaleGeneration {
                        expected: gui_gen.get(),
                        actual: ack_gen,
                    });
                }
                validate_gui_scale(ack_scale).map_err(|_| {
                    PersistentError::Protocol("helper acknowledged invalid GUI scale".into())
                })?;
                Ok(())
            }
        }
    }

    /// Resize the live GUI within `64..=8192` and return the committed `(width, height)`.
    pub fn gui_set_size(&mut self, width: u32, height: u32) -> Result<(u32, u32), PersistentError> {
        let gui_gen = self.require_live_gui("gui_set_size")?;
        validate_gui_dimensions(width, height)?;
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_SET_SIZE);
        w.push_u64(gui_gen.get());
        w.push_u32(width);
        w.push_u32(height);
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_SET_SIZE)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let ack_gen = r.u64()?;
                let final_w = r.u32()?;
                let final_h = r.u32()?;
                r.finish()?;
                if ack_gen != gui_gen.get() {
                    return Err(PersistentError::StaleGeneration {
                        expected: gui_gen.get(),
                        actual: ack_gen,
                    });
                }
                validate_gui_dimensions(final_w, final_h).map_err(|_| {
                    PersistentError::Protocol("helper acknowledged out-of-bounds GUI size".into())
                })?;
                Ok((final_w, final_h))
            }
        }
    }

    /// Bind an opaque non-zero host parent handle token to the embedded Cocoa GUI.
    pub fn gui_set_parent(&mut self, parent_token: NonZeroU64) -> Result<(), PersistentError> {
        let gui_gen = self.require_live_gui("gui_set_parent")?;
        if self.gui_phase == PersistentGuiPhase::Visible {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "gui_set_parent",
            });
        }
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_SET_PARENT);
        w.push_u64(gui_gen.get());
        w.push_u64(parent_token.get());
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_SET_PARENT)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let ack_gen = r.u64()?;
                r.finish()?;
                if ack_gen != gui_gen.get() {
                    return Err(PersistentError::StaleGeneration {
                        expected: gui_gen.get(),
                        actual: ack_gen,
                    });
                }
                self.gui_parent_attached = true;
                Ok(())
            }
        }
    }

    /// Show the embedded CLAP GUI after binding an opaque parent handle token.
    pub fn gui_show(&mut self) -> Result<(), PersistentError> {
        let gui_gen = self.require_live_gui("gui_show")?;
        if !self.gui_parent_attached {
            return Err(PersistentError::Validation(
                "CLAP GUI parent handle must be bound before show".into(),
            ));
        }
        if !matches!(
            self.gui_phase,
            PersistentGuiPhase::Created | PersistentGuiPhase::Hidden
        ) {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "gui_show",
            });
        }
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_SHOW);
        w.push_u64(gui_gen.get());
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_SHOW)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let ack_gen = r.u64()?;
                r.finish()?;
                if ack_gen != gui_gen.get() {
                    return Err(PersistentError::StaleGeneration {
                        expected: gui_gen.get(),
                        actual: ack_gen,
                    });
                }
                self.gui_phase = PersistentGuiPhase::Visible;
                Ok(())
            }
        }
    }

    /// Hide a currently visible CLAP GUI without destroying its resources.
    pub fn gui_hide(&mut self) -> Result<(), PersistentError> {
        let gui_gen = self.require_live_gui("gui_hide")?;
        if self.gui_phase != PersistentGuiPhase::Visible {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "gui_hide",
            });
        }
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_HIDE);
        w.push_u64(gui_gen.get());
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_HIDE)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let ack_gen = r.u64()?;
                r.finish()?;
                if ack_gen != gui_gen.get() {
                    return Err(PersistentError::StaleGeneration {
                        expected: gui_gen.get(),
                        actual: ack_gen,
                    });
                }
                self.gui_phase = PersistentGuiPhase::Hidden;
                Ok(())
            }
        }
    }

    /// Destroy the live CLAP GUI, fence post-destroy callbacks, and report refused counts.
    pub fn gui_destroy(&mut self) -> Result<PersistentGuiDestroyReport, PersistentError> {
        self.verify_alive()?;
        let Some(gui_gen) = self.gui_gen else {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "gui_destroy",
            });
        };
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_DESTROY);
        w.push_u64(gui_gen.get());
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_DESTROY)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let ack_gen = r.u64()?;
                let refused_callbacks_after_destroy = r.u32()?;
                r.finish()?;
                if ack_gen != gui_gen.get() {
                    return Err(PersistentError::StaleGeneration {
                        expected: gui_gen.get(),
                        actual: ack_gen,
                    });
                }
                self.clear_gui_state();
                Ok(PersistentGuiDestroyReport {
                    destroyed_gui_gen: gui_gen,
                    refused_callbacks_after_destroy,
                })
            }
        }
    }

    /// Drain generation-fenced `clap_host_gui_t` events queued by the live GUI.
    pub fn gui_drain_events(&mut self) -> Result<Vec<PersistentGuiHostEvent>, PersistentError> {
        self.verify_gui_ready_session("gui_drain_events")?;
        let expected = self.gui_gen;
        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_GUI_DRAIN_EVENTS);
        w.push_u64(expected.map(NonZeroU64::get).unwrap_or(0));
        let payload = self.round_trip(w.into_framed()?)?;
        match parse_response_payload(&payload, self.instance_gen, op_gen, OP_GUI_DRAIN_EVENTS)? {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let events = decode_gui_host_events(&mut r, expected)?;
                r.finish()?;
                Ok(events)
            }
        }
    }

    fn round_trip(&mut self, frame: Vec<u8>) -> Result<Vec<u8>, PersistentError> {
        let deadline = Instant::now() + self.command_timeout;
        match self.write_all_deadline(&frame, deadline) {
            Ok(()) => {}
            Err(IoDeadlineErr::TimedOut) => {
                self.kill_and_reap(SessionPhase::TimedOut);
                return Err(PersistentError::TimedOut {
                    direct_reaped: self.direct_reaped,
                    stderr: self.captured_stderr.clone(),
                });
            }
            Err(IoDeadlineErr::Broken) => {
                self.kill_and_reap(SessionPhase::Crashed);
                return Err(PersistentError::Crashed {
                    direct_reaped: self.direct_reaped,
                    exit_code: self.last_exit_code,
                    stderr: self.captured_stderr.clone(),
                });
            }
        }

        let mut hdr = [0u8; 12];
        match self.read_exact_deadline(&mut hdr, deadline) {
            Ok(()) => {}
            Err(IoDeadlineErr::TimedOut) => {
                self.kill_and_reap(SessionPhase::TimedOut);
                return Err(PersistentError::TimedOut {
                    direct_reaped: self.direct_reaped,
                    stderr: self.captured_stderr.clone(),
                });
            }
            Err(IoDeadlineErr::Broken) => {
                self.kill_and_reap(SessionPhase::Crashed);
                return Err(PersistentError::Crashed {
                    direct_reaped: self.direct_reaped,
                    exit_code: self.last_exit_code,
                    stderr: self.captured_stderr.clone(),
                });
            }
        }
        if &hdr[..8] != RESP_MAGIC {
            self.kill_and_reap(SessionPhase::Crashed);
            return Err(PersistentError::Protocol(
                "invalid response frame magic".into(),
            ));
        }
        let len_bytes: [u8; 4] = hdr[8..12]
            .try_into()
            .map_err(|_| PersistentError::Protocol("header width".into()))?;
        let payload_len = u32::from_le_bytes(len_bytes) as usize;
        if !(18..=MAX_FRAME_PAYLOAD).contains(&payload_len) {
            self.kill_and_reap(SessionPhase::Crashed);
            return Err(PersistentError::Protocol(
                "response payload length outside bounds".into(),
            ));
        }

        let mut payload = vec![0u8; payload_len];
        match self.read_exact_deadline(&mut payload, deadline) {
            Ok(()) => Ok(payload),
            Err(IoDeadlineErr::TimedOut) => {
                self.kill_and_reap(SessionPhase::TimedOut);
                Err(PersistentError::TimedOut {
                    direct_reaped: self.direct_reaped,
                    stderr: self.captured_stderr.clone(),
                })
            }
            Err(IoDeadlineErr::Broken) => {
                self.kill_and_reap(SessionPhase::Crashed);
                Err(PersistentError::Crashed {
                    direct_reaped: self.direct_reaped,
                    exit_code: self.last_exit_code,
                    stderr: self.captured_stderr.clone(),
                })
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn write_all_deadline(&mut self, data: &[u8], deadline: Instant) -> Result<(), IoDeadlineErr> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(IoDeadlineErr::Broken);
        };
        let mut offset = 0usize;
        while offset < data.len() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(IoDeadlineErr::TimedOut);
            };
            let ready = poll_fd(stdin, rustix::event::PollFlags::OUT, remaining)?;
            if ready.contains(rustix::event::PollFlags::ERR)
                || ready.contains(rustix::event::PollFlags::HUP)
                || ready.contains(rustix::event::PollFlags::NVAL)
            {
                return Err(IoDeadlineErr::Broken);
            }
            if !ready.contains(rustix::event::PollFlags::OUT) {
                return Err(IoDeadlineErr::TimedOut);
            }
            let end = (offset + PIPE_CHUNK_LIMIT).min(data.len());
            match stdin.write(&data[offset..end]) {
                Ok(0) => return Err(IoDeadlineErr::Broken),
                Ok(n) => offset += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(IoDeadlineErr::Broken),
            }
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn write_all_deadline(&mut self, _: &[u8], _: Instant) -> Result<(), IoDeadlineErr> {
        Err(IoDeadlineErr::Broken)
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn read_exact_deadline(
        &mut self,
        buf: &mut [u8],
        deadline: Instant,
    ) -> Result<(), IoDeadlineErr> {
        let Some(stdout) = self.stdout.as_mut() else {
            return Err(IoDeadlineErr::Broken);
        };
        let mut offset = 0usize;
        while offset < buf.len() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(IoDeadlineErr::TimedOut);
            };
            let ready = poll_fd(stdout, rustix::event::PollFlags::IN, remaining)?;
            if ready.contains(rustix::event::PollFlags::IN) {
                match stdout.read(&mut buf[offset..]) {
                    Ok(0) => return Err(IoDeadlineErr::Broken),
                    Ok(n) => offset += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return Err(IoDeadlineErr::Broken),
                }
            } else if ready.contains(rustix::event::PollFlags::HUP)
                || ready.contains(rustix::event::PollFlags::ERR)
                || ready.contains(rustix::event::PollFlags::NVAL)
            {
                return Err(IoDeadlineErr::Broken);
            } else {
                return Err(IoDeadlineErr::TimedOut);
            }
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn read_exact_deadline(&mut self, _: &mut [u8], _: Instant) -> Result<(), IoDeadlineErr> {
        Err(IoDeadlineErr::Broken)
    }

    fn wait_or_kill_and_reap(&mut self, grace: Duration) -> (bool, Option<i32>) {
        let mut stdout = self.stdout.take();
        let Some(mut child) = self.child.take() else {
            return (self.direct_reaped, self.last_exit_code);
        };
        let status = wait_child_with_eof_sentinel(&mut child, stdout.as_mut(), grace);
        drop(stdout);
        match status {
            Ok(st) => {
                self.direct_reaped = true;
                self.last_exit_code = st.code();
            }
            Err(_) => {
                self.direct_reaped = false;
                self.last_exit_code = None;
            }
        }
        self.collect_stderr();
        (self.direct_reaped, self.last_exit_code)
    }

    fn kill_and_reap(&mut self, terminal: SessionPhase) {
        self.stdin = None;
        self.stdout = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            match child.wait() {
                Ok(st) => {
                    self.direct_reaped = true;
                    self.last_exit_code = st.code();
                }
                Err(_) => {
                    self.direct_reaped = false;
                    self.last_exit_code = None;
                }
            }
        }
        self.collect_stderr();
        self.phase = terminal;
        self.clear_gui_state();
    }

    fn collect_stderr(&mut self) {
        if let Some(handle) = self.stderr_reader.take()
            && let Ok(bytes) = handle.join()
        {
            self.captured_stderr = String::from_utf8_lossy(&bytes).into_owned();
        }
    }
}

impl Drop for PersistentClapSession {
    fn drop(&mut self) {
        if self.child.is_some() {
            self.kill_and_reap(SessionPhase::Closed);
        } else {
            self.collect_stderr();
        }
    }
}

enum IoDeadlineErr {
    TimedOut,
    Broken,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn wait_child_with_eof_sentinel<Fd: std::os::fd::AsFd + Read>(
    child: &mut Child,
    mut sentinel: Option<&mut Fd>,
    grace: Duration,
) -> std::io::Result<std::process::ExitStatus> {
    let deadline = Instant::now() + grace;
    let mut sentinel_eof = sentinel.is_none();
    let mut post_eof_yielded = false;
    let mut discard = [0u8; 256];
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return Ok(st),
            Ok(None) => {}
            Err(_) => {
                let _ = child.kill();
                return child.wait();
            }
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            let _ = child.kill();
            return child.wait();
        };
        if remaining.is_zero() {
            let _ = child.kill();
            return child.wait();
        }
        if !sentinel_eof && let Some(fd) = sentinel.as_deref_mut() {
            match poll_fd(fd, rustix::event::PollFlags::IN, remaining) {
                Ok(ready) => {
                    if ready.contains(rustix::event::PollFlags::IN) {
                        match fd.read(&mut discard) {
                            Ok(0) => sentinel_eof = true,
                            Ok(_) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                            Err(_) => sentinel_eof = true,
                        }
                    } else if ready.intersects(
                        rustix::event::PollFlags::HUP
                            | rustix::event::PollFlags::ERR
                            | rustix::event::PollFlags::NVAL,
                    ) {
                        sentinel_eof = true;
                    }
                }
                Err(IoDeadlineErr::TimedOut) => {}
                Err(IoDeadlineErr::Broken) => sentinel_eof = true,
            }
            continue;
        }
        if !post_eof_yielded {
            post_eof_yielded = true;
            std::thread::yield_now();
            continue;
        }
        let slice = remaining.min(Duration::from_millis(1));
        let ts = rustix::event::Timespec {
            tv_sec: i64::try_from(slice.as_secs()).unwrap_or(0),
            tv_nsec: i64::from(slice.subsec_nanos()),
        };
        let _ = rustix::event::poll(&mut [], Some(&ts));
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn wait_child_with_eof_sentinel<Fd>(
    child: &mut Child,
    _sentinel: Option<&mut Fd>,
    _grace: Duration,
) -> std::io::Result<std::process::ExitStatus> {
    let _ = child.kill();
    child.wait()
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn poll_fd<Fd: std::os::fd::AsFd>(
    fd: &Fd,
    events: rustix::event::PollFlags,
    timeout: Duration,
) -> Result<rustix::event::PollFlags, IoDeadlineErr> {
    let ts = rustix::event::Timespec {
        tv_sec: timeout.as_secs().min(i64::MAX as u64) as i64,
        tv_nsec: i64::from(timeout.subsec_nanos()),
    };
    let mut fds = [rustix::event::PollFd::new(fd, events)];
    loop {
        match rustix::event::poll(&mut fds, Some(&ts)) {
            Ok(0) => return Err(IoDeadlineErr::TimedOut),
            Ok(_) => return Ok(fds[0].revents()),
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return Err(IoDeadlineErr::Broken),
        }
    }
}

fn read_bounded_stderr(pipe: Option<&mut impl Read>) -> Vec<u8> {
    let Some(reader) = pipe else {
        return Vec::new();
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let remaining = MAX_STDERR_BYTES.saturating_sub(buf.len());
                if remaining > 0 {
                    buf.extend_from_slice(&chunk[..n.min(remaining)]);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::receipt_macos::LoadedImage;

    fn sample_runtime() -> RuntimeIdentity {
        RuntimeIdentity {
            kind: "loaded-image-uuid-v1".into(),
            shared_cache_uuid: None,
            os_release: "27.2.0".into(),
            images: vec![LoadedImage {
                path: "/usr/lib/libSystem.B.dylib".into(),
                uuid: "1".repeat(32),
            }],
        }
    }

    fn sample_receipt(root: &Path) -> PersistentDarwinReceipt {
        PersistentDarwinReceipt {
            version: 1,
            scope: PERSISTENT_SCOPE.into(),
            platform: PERSISTENT_PLATFORM.into(),
            sdk: crate::SDK.into(),
            source_tree: "a".repeat(40),
            persistent_source_sha256: persistent_source_hash(),
            owner_uid: 0,
            fixture_root: root.to_string_lossy().into_owned(),
            compiler: "/usr/bin/clang++".into(),
            compiler_version: "Apple clang".into(),
            compiler_sha256: "a".repeat(64),
            apple_sdk_path: "/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk".into(),
            apple_sdk_version: "27.2".into(),
            build_commands_sha256: hash(b"[]"),
            build_closure: BTreeMap::from([(
                "native/persistent_helper.cpp".into(),
                "b".repeat(64),
            )]),
            notices: ["clap", "llvm-libcxx", "apple-sdk"]
                .into_iter()
                .map(|n| {
                    (
                        n.into(),
                        Notice {
                            file: format!("notice-{n}.txt"),
                            sha256: hash(b"notice"),
                            origin: "audited".into(),
                        },
                    )
                })
                .collect(),
            helpers: BTreeMap::from([(HELPER_NAME.into(), "c".repeat(64))]),
            modules: vec![
                Module {
                    name: "process".into(),
                    binary: "process.clap".into(),
                    sha256: "d".repeat(64),
                },
                Module {
                    name: "midi".into(),
                    binary: "midi.clap".into(),
                    sha256: "e".repeat(64),
                },
                Module {
                    name: "delay-16".into(),
                    binary: "delay-16.clap".into(),
                    sha256: "f".repeat(64),
                },
            ],
            runtimes: BTreeMap::from([(HELPER_NAME.into(), sample_runtime())]),
        }
    }

    #[test]
    fn receipt_validation_enforces_never_fork_and_source_binding() {
        let r = sample_receipt(Path::new("/operator/persistent-root"));
        assert!(r.validate().is_ok());

        // Descendant forking modules must always be refused.
        let mut fork_mod = r.clone();
        fork_mod.modules.push(Module {
            name: "process-descendant".into(),
            binary: "process-descendant.clap".into(),
            sha256: "1".repeat(64),
        });
        assert!(fork_mod.validate().is_err());

        // Wrong source hash refused.
        let mut bad_src = r.clone();
        bad_src.persistent_source_sha256 = "0".repeat(64);
        assert!(bad_src.validate().is_err());

        // Missing notice refused.
        let mut bad_notice = r.clone();
        bad_notice.notices.remove("apple-sdk");
        assert!(bad_notice.validate().is_err());

        // Wrong platform refused.
        let mut bad_plat = r;
        bad_plat.platform = "linux-x86_64".into();
        assert!(bad_plat.validate().is_err());
    }

    #[test]
    fn wire_request_and_response_roundtrip_generation_and_truncations() {
        let mut w = WireWriter::new(42, 7, OP_ACTIVATE);
        w.push_u32(48_000);
        w.push_u32(1);
        w.push_u32(1024);
        let framed = w.into_framed().unwrap();
        assert_eq!(&framed[..8], REQ_MAGIC);
        let payload_len = u32::from_le_bytes(framed[8..12].try_into().unwrap()) as usize;
        assert_eq!(payload_len, framed.len() - 12);

        // Build an OK response payload.
        let mut ok_payload = Vec::new();
        ok_payload.extend_from_slice(&42u64.to_le_bytes());
        ok_payload.extend_from_slice(&7u64.to_le_bytes());
        ok_payload.push(OP_ACTIVATE);
        ok_payload.push(1);
        ok_payload.extend_from_slice(&16u32.to_le_bytes());
        ok_payload.extend_from_slice(&16u32.to_le_bytes());
        ok_payload.extend_from_slice(&1.5f64.to_bits().to_le_bytes());

        // Exact generation succeeds.
        match parse_response_payload(&ok_payload, 42, 7, OP_ACTIVATE).unwrap() {
            ParsedResponse::Ok(mut r) => {
                assert_eq!(r.u32().unwrap(), 16);
                assert_eq!(r.u32().unwrap(), 16);
                assert_eq!(r.f64().unwrap(), 1.5);
                r.finish().unwrap();
            }
            ParsedResponse::Err { .. } => panic!("expected ok"),
        }

        // Stale instance_gen or op_gen refused.
        assert!(matches!(
            parse_response_payload(&ok_payload, 99, 7, OP_ACTIVATE),
            Err(PersistentError::StaleGeneration {
                expected: 99,
                actual: 42
            })
        ));
        assert!(matches!(
            parse_response_payload(&ok_payload, 42, 8, OP_ACTIVATE),
            Err(PersistentError::StaleGeneration { .. })
        ));

        // Build an error response payload and test all truncations.
        let mut err_payload = Vec::new();
        err_payload.extend_from_slice(&42u64.to_le_bytes());
        err_payload.extend_from_slice(&8u64.to_le_bytes());
        err_payload.push(OP_LOAD_STATE);
        err_payload.push(0);
        err_payload.extend_from_slice(&8u16.to_le_bytes()); // ERR_STATE_LOAD_REFUSED
        err_payload.push(0); // not faulted
        let msg = b"state refused";
        err_payload.extend_from_slice(&(msg.len() as u32).to_le_bytes());
        err_payload.extend_from_slice(msg);
        err_payload.extend_from_slice(&0u32.to_le_bytes());

        match parse_response_payload(&err_payload, 42, 8, OP_LOAD_STATE).unwrap() {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                assert_eq!(code, HelperErrorCode::StateLoadRefused);
                assert!(!faulted);
                assert_eq!(message, "state refused");
                assert!(lifecycle.is_empty());
            }
            ParsedResponse::Ok(_) => panic!("expected err"),
        }
        for n in 0..err_payload.len() {
            assert!(parse_response_payload(&err_payload[..n], 42, 8, OP_LOAD_STATE).is_err());
        }
    }

    #[test]
    fn process_request_validation_enforces_bounds_monotonicity_and_drain() {
        let ok = ProcessBlockRequest {
            left: &[0.5, -0.5, 0.25, 0.0],
            right: &[-0.5, 0.5, -0.25, 0.0],
            events: &[
                PersistentEvent::ParamValue {
                    offset: 1,
                    param_id: GAIN_PARAM_ID,
                    value: 0.5,
                },
                PersistentEvent::Midi {
                    offset: 1,
                    port_index: 0,
                    data: [0xb0, 7, 127],
                },
            ],
            is_drain: false,
        };
        assert_eq!(validate_process_request(&ok).unwrap(), 4);

        // Non-finite PCM rejected.
        assert!(
            validate_process_request(&ProcessBlockRequest {
                left: &[f32::NAN, 0.0],
                right: &[0.0, 0.0],
                events: &[],
                is_drain: false,
            })
            .is_err()
        );

        // Oversized block rejected.
        let big = vec![0.0f32; (MAX_BLOCK_FRAMES + 1) as usize];
        assert!(
            validate_process_request(&ProcessBlockRequest {
                left: &big,
                right: &big,
                events: &[],
                is_drain: false,
            })
            .is_err()
        );

        // Non-monotonic event offsets rejected.
        assert!(
            validate_process_request(&ProcessBlockRequest {
                left: &[0.0; 4],
                right: &[0.0; 4],
                events: &[
                    PersistentEvent::ParamValue {
                        offset: 2,
                        param_id: GAIN_PARAM_ID,
                        value: 1.0,
                    },
                    PersistentEvent::ParamValue {
                        offset: 1,
                        param_id: GAIN_PARAM_ID,
                        value: 0.5,
                    },
                ],
                is_drain: false,
            })
            .is_err()
        );

        // Drain with non-zero PCM or events rejected.
        assert!(
            validate_process_request(&ProcessBlockRequest {
                left: &[0.0, 0.1],
                right: &[0.0, 0.0],
                events: &[],
                is_drain: true,
            })
            .is_err()
        );
        assert!(
            validate_process_request(&ProcessBlockRequest {
                left: &[0.0; 2],
                right: &[0.0; 2],
                events: &[PersistentEvent::ParamValue {
                    offset: 0,
                    param_id: GAIN_PARAM_ID,
                    value: 1.0,
                }],
                is_drain: true,
            })
            .is_err()
        );
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn seatbelt_profile_with_executable_roots_stays_contained() {
        let allowed = crate::test_temp::TestTempDir::new("clap-persist-sb-allowed");
        let outside = crate::test_temp::TestTempDir::new("clap-persist-sb-outside");
        let exe = std::env::current_exe().unwrap();
        let policy = MacosContainmentPolicy::new(vec![allowed.to_path_buf()]);

        // Executable root outside allowed_read_roots must fail closed.
        assert!(matches!(
            policy.render_profile_with_executable_roots(&exe, &[outside.to_path_buf()]),
            Err(ContainmentError::InvalidPath(_))
        ));

        // Executable root inside allowed_read_roots grants file-map-executable only,
        // preserving process-exec literal restriction and all denies.
        let profile = policy
            .render_profile_with_executable_roots(&exe, &[allowed.to_path_buf()])
            .unwrap();
        let canon_allowed = allowed.canonicalize().unwrap();
        assert!(profile.contains("(deny default)"));
        assert!(profile.contains("(deny network*)"));
        assert!(profile.contains("(deny process-fork)"));
        assert!(profile.contains("(deny file-write*)"));
        assert!(profile.contains(&format!(
            "(subpath \"{}\")",
            canon_allowed.to_string_lossy()
        )));
        assert!(!profile.contains(&format!(
            "(allow process-exec (subpath \"{}\"))",
            canon_allowed.to_string_lossy()
        )));
    }

    #[test]
    fn gui_validation_and_generation_fenced_event_decoding() {
        assert!(validate_gui_create_target(CLAP_GUI_API_COCOA, false).is_ok());
        assert!(validate_gui_create_target("win32", false).is_err());
        assert!(validate_gui_create_target("x11", false).is_err());
        assert!(validate_gui_create_target(CLAP_GUI_API_COCOA, true).is_err());
        assert!(validate_gui_query_api("").is_err());
        assert!(validate_gui_query_api("cocoa\0").is_err());

        assert!(validate_gui_scale(CLAP_GUI_MIN_SCALE).is_ok());
        assert!(validate_gui_scale(CLAP_GUI_MAX_SCALE).is_ok());
        assert!(validate_gui_scale(0.0).is_err());
        assert!(validate_gui_scale(0.49).is_err());
        assert!(validate_gui_scale(4.01).is_err());
        assert!(validate_gui_scale(f64::NAN).is_err());
        assert!(validate_gui_scale(f64::INFINITY).is_err());

        assert!(validate_gui_dimensions(CLAP_GUI_MIN_DIMENSION, CLAP_GUI_MIN_DIMENSION).is_ok());
        assert!(validate_gui_dimensions(CLAP_GUI_MAX_DIMENSION, CLAP_GUI_MAX_DIMENSION).is_ok());
        assert!(validate_gui_dimensions(0, 0).is_err());
        assert!(validate_gui_dimensions(32, 32).is_err());
        assert!(validate_gui_dimensions(99999, 480).is_err());

        let g1 = NonZeroU64::new(1).unwrap();
        let g2 = NonZeroU64::new(2).unwrap();

        let mut buf = Vec::new();
        buf.extend_from_slice(&2u32.to_le_bytes());
        // Event 1: RequestResize(800x600) on gen 1
        buf.push(GUI_EV_REQUEST_RESIZE);
        buf.extend_from_slice(&g1.get().to_le_bytes());
        buf.extend_from_slice(&800u32.to_le_bytes());
        buf.extend_from_slice(&600u32.to_le_bytes());
        buf.push(0);
        // Event 2: Closed(was_destroyed=false) on gen 1
        buf.push(GUI_EV_CLOSED);
        buf.extend_from_slice(&g1.get().to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.push(0);

        let mut r = WireReader::new(&buf);
        let decoded = decode_gui_host_events(&mut r, Some(g1)).unwrap();
        r.finish().unwrap();
        assert_eq!(
            decoded,
            vec![
                PersistentGuiHostEvent::RequestResize {
                    gui_gen: g1,
                    width: 800,
                    height: 600,
                },
                PersistentGuiHostEvent::Closed {
                    gui_gen: g1,
                    was_destroyed: false,
                },
            ]
        );

        // Stale generation (expecting gen 2 or None) must be refused.
        let mut r_stale = WireReader::new(&buf);
        assert!(matches!(
            decode_gui_host_events(&mut r_stale, Some(g2)),
            Err(PersistentError::StaleGeneration {
                expected: 2,
                actual: 1
            })
        ));
        let mut r_closed = WireReader::new(&buf);
        assert!(matches!(
            decode_gui_host_events(&mut r_closed, None),
            Err(PersistentError::StaleGeneration { .. })
        ));

        // Empty list when closed succeeds cleanly.
        let empty = 0u32.to_le_bytes();
        let mut r_empty = WireReader::new(&empty);
        assert!(
            decode_gui_host_events(&mut r_empty, None)
                .unwrap()
                .is_empty()
        );

        // Truncated buffers refused cleanly.
        for n in 0..buf.len() {
            let mut rt = WireReader::new(&buf[..n]);
            assert!(decode_gui_host_events(&mut rt, Some(g1)).is_err());
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn wait_child_with_eof_sentinel_wakes_immediately_on_exit_and_bounds_post_eof_hang() {
        // Immediate wakeup on pipe EOF when child exits normally without sleeping out grace.
        let mut child = Command::new("/usr/bin/true")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn /usr/bin/true");
        let mut stdout = child.stdout.take();
        let started = Instant::now();
        let status =
            wait_child_with_eof_sentinel(&mut child, stdout.as_mut(), Duration::from_secs(5))
                .expect("wait fast exit");
        let elapsed = started.elapsed();
        assert!(status.success());
        assert!(
            elapsed < Duration::from_millis(250),
            "sentinel poll should wake immediately on child exit (took {elapsed:?})"
        );

        // Child that closes stdout early and hangs must not busy-spin and must
        // be killed and directly reaped when grace expires.
        let mut hanging = Command::new("/bin/sh")
            .args(["-c", "exec 1>&-; sleep 10"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn post-eof hanging child");
        let mut hang_stdout = hanging.stdout.take();
        let started = Instant::now();
        let status = wait_child_with_eof_sentinel(
            &mut hanging,
            hang_stdout.as_mut(),
            Duration::from_millis(40),
        )
        .expect("kill and reap post-eof hanging child");
        let elapsed = started.elapsed();
        assert!(!status.success());
        assert!(
            elapsed < Duration::from_millis(500),
            "post-eof hang should terminate promptly at grace deadline (took {elapsed:?})"
        );
    }
}
