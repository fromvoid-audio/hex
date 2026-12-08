//! Controlled arm64 macOS persistent CLAP receipt validation, source-hash
//! binding, and exclusive read-only root custody checks.

use super::*;
use crate::{
    Module, controlled_path, digest_hex, file_bytes, hash, hex_digest,
    macho_identity::{self, ImageRole},
    receipt_macos::{Notice, RuntimeIdentity},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub(super) const PERSISTENT_SOURCE_ENTRIES: &[(&str, &[u8])] = &[
    (
        "persistent_helper.cpp",
        include_bytes!("../../native/persistent_helper.cpp").as_slice(),
    ),
    (
        "persistent/protocol.hpp",
        include_bytes!("../../native/persistent/protocol.hpp").as_slice(),
    ),
    (
        "persistent/host.hpp",
        include_bytes!("../../native/persistent/host.hpp").as_slice(),
    ),
    (
        "persistent/audio_worker.hpp",
        include_bytes!("../../native/persistent/audio_worker.hpp").as_slice(),
    ),
    (
        "persistent/session.hpp",
        include_bytes!("../../native/persistent/session.hpp").as_slice(),
    ),
    (
        "persistent/lifecycle_ops.hpp",
        include_bytes!("../../native/persistent/lifecycle_ops.hpp").as_slice(),
    ),
    (
        "persistent/dsp_ops.hpp",
        include_bytes!("../../native/persistent/dsp_ops.hpp").as_slice(),
    ),
    (
        "persistent/gui_ops.hpp",
        include_bytes!("../../native/persistent/gui_ops.hpp").as_slice(),
    ),
    (
        "offline_wire.hpp",
        include_bytes!("../../native/offline_wire.hpp").as_slice(),
    ),
    (
        "../../hex-scan-supervisor/native/offline_wire_base.hpp",
        include_bytes!("../../../hex-scan-supervisor/native/offline_wire_base.hpp").as_slice(),
    ),
    (
        "delay_wire.hpp",
        include_bytes!("../../native/delay_wire.hpp").as_slice(),
    ),
    (
        "processing_fixture.cpp",
        include_bytes!("../../native/processing_fixture.cpp").as_slice(),
    ),
    (
        "midi_fixture.cpp",
        include_bytes!("../../native/midi_fixture.cpp").as_slice(),
    ),
    (
        "delay_fixture.cpp",
        include_bytes!("../../native/delay_fixture.cpp").as_slice(),
    ),
    (
        "gui_fixture.cpp",
        include_bytes!("../../native/gui_fixture.cpp").as_slice(),
    ),
    (
        "platform_identity.hpp",
        include_bytes!("../../native/platform_identity.hpp").as_slice(),
    ),
    (
        "macos_runtime.hpp",
        include_bytes!("../../native/macos_runtime.hpp").as_slice(),
    ),
];

/// Exact source digest matching `native/build_persistent_macos.py::PERSISTENT_SOURCE`.
pub fn persistent_source_hash() -> String {
    let mut h = Sha256::new();
    for &(name, bytes) in PERSISTENT_SOURCE_ENTRIES {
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
