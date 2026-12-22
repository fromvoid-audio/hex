//! Seatbelt-contained persistent isolated CLAP session supervisor for arm64
//! macOS (`#2526`–`#2531`, `#2534`), with zero unsafe Rust
//! (`unsafe_code = "forbid"`), explicit instance/operation/GUI generation
//! tracking, bounded per-command deadlines, and direct child reaping
//! (`Child::wait()`).
//!
//! This module does not expose a realtime audio-callback plugin host or bypass
//! macOS Seatbelt containment; each persistent helper runs inside
//! [`crate::containment_macos::MacosContainmentPolicy`] denying network,
//! regular-file writes, outside reads, and descendant forks. Scans and fixtures
//! deny Mach lookup. Live sessions allow only WindowServer lookups. Only the
//! persistent helper can redirect stray plug-in output to `/dev/null`.

mod dsp_ops;
mod gui_ops;
mod receipt;
mod session;
mod transport;
mod types;
mod wire;

#[cfg(test)]
mod tests;

pub use receipt::{PersistentDarwinReceipt, PersistentDarwinRoot, persistent_source_hash};
pub use session::PersistentClapSession;
pub use types::{
    ActivateResult, HelperErrorCode, LoadedState, OutputParamEvent, ParamDescriptor,
    PersistentError, PersistentEvent, PersistentGuiCapabilities, PersistentGuiDestroyReport,
    PersistentGuiHostEvent, PersistentGuiPhase, PersistentGuiState, PluginIdentity, PortLayout,
    ProcessBlockOutput, ProcessBlockRequest, SavedState, SessionPhase, SessionToken,
    TeardownReceipt,
};

use std::{sync::atomic::AtomicU64, time::Duration};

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
#[cfg(any(target_os = "macos", target_os = "linux"))]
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
