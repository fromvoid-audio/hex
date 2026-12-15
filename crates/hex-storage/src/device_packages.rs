//! Atomic control-side validator, installer, and persistent catalog for
//! `.hexdevice` native device packages (`#2991`).
//!
//! # Purpose
//! Parse, validate, and atomically publish immutable native device package
//! generations into a user or factory library directory without ever loading
//! or executing module code during installation or catalog startup.
//!
//! # Security & Trust Semantics
//! - **No code execution on parse/install**: this module never invokes `dlopen`,
//!   executes install scripts, or performs network resolution. Executable slices
//!   are validated structurally (header magic, declared digest, bounded size)
//!   and remain inert bytes on disk until an explicit runtime adapter admits
//!   them.
//! - **Origin authentication vs content integrity**: SHA-256 content digests
//!   verify integrity only; they do not authenticate origin. Admission requires
//!   an explicit [`AdmissionPolicy`] distinguishing signed distribution
//!   credentials from reviewed development/test fixture authorizations.
//! - **OS quarantine preservation**: on macOS, if the source `.hexdevice`
//!   archive carries `com.apple.quarantine`, the installer records
//!   `quarantined = true` in the catalog and propagates the xattr onto the
//!   installed native slice rather than stripping OS trust metadata.
//! - **Atomicity & recovery**: concurrent installs are serialized via an
//!   exclusive advisory lock (`.installer.lock`). Payloads are staged under
//!   `staging/`, synced, published into immutable `generations/`, and finally
//!   committed into `catalog.json` via write-sync-rename. Interrupted stages
//!   are never visible in `catalog.json` and are cleaned safely on startup
//!   recovery.

mod archive;
mod catalog;
pub mod modulator;
mod profile;
pub use profile::{
    DEVICE_KIND_DRUM_RACK, DEVICE_KIND_EXTERNAL_AUDIO, DEVICE_KIND_EXTERNAL_INSTRUMENT,
    DEVICE_KIND_MIDI_RACK, DEVICE_KIND_MODULATOR, DrumPadProfile, HostProfile, MidiBranchProfile,
};
mod panel;
pub use panel::parse_package_ui_json;
#[cfg(test)]
mod tests;

pub use archive::{encode_hexdevice_archive, sha256_hex};
pub(crate) use catalog::read_regular_file_bounded;
pub use catalog::{ApprovedModule, DevicePackageCatalog, PackagePreset, PendingDeviceInstall};

/// Validate archive structure, digests, and provenance policy without writing
/// to disk, returning the validated `(type_id, device_kind)` pair.
pub(crate) fn validate_archive_identity(
    archive_bytes: &[u8],
    policy: &AdmissionPolicy,
) -> Result<(String, u32), PackageInstallError> {
    let parsed = archive::parse_and_validate_archive(archive_bytes, policy)?;
    Ok((parsed.manifest.type_id, parsed.manifest.device_kind))
}

use hex_lattice_contract::package_abi::{ManifestVersions, PackageIdentityEnvelope};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::io;

/// Magic 8-byte header identifying a v1 `.hexdevice` package archive.
pub const HEXDEVICE_ARCHIVE_MAGIC: &[u8; 8] = b"HEXDEV01";
/// Maximum total `.hexdevice` archive size accepted by the installer (32 MiB).
pub const MAX_ARCHIVE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum total expanded payload bytes across all files in one archive (64 MiB).
pub const MAX_EXPANDED_BYTES: usize = 64 * 1024 * 1024;
/// Maximum size of any single file inside a package archive (16 MiB).
pub const MAX_SINGLE_FILE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum number of files inside one `.hexdevice` archive.
pub const MAX_ARCHIVE_FILES: usize = 128;
/// Maximum declared native dependencies per package.
pub const MAX_DECLARED_DEPENDENCIES: usize = 16;
/// Maximum allowed declared expansion ratio (guards decompression bombs).
pub const MAX_EXPANSION_RATIO: usize = 16;

/// Entry kind carried in a `.hexdevice` archive header. Only `RegularFile` is
/// permitted; symlinks and hardlinks are explicitly rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveEntryKind {
    RegularFile,
    Symlink,
    Hardlink,
    Special,
}

/// Compression mode declared on an archive entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveCompression {
    Stored,
    Unsupported,
}

/// Declared self-contained native dependency metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclaredDependency {
    pub name: String,
    pub sha256: String,
    pub bundled_path: String,
}

/// Provenance and origin trust metadata carried inside a package manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tier", rename_all = "snake_case", deny_unknown_fields)]
pub enum PackageProvenance {
    /// Reviewed development or test fixture authorization, strictly separated
    /// from production distribution signing credentials.
    ReviewedDevelopmentTest {
        authorization_sha256: String,
        reviewer_note: String,
    },
    /// Signed distribution provenance bound to a publisher key identifier.
    SignedDistribution {
        publisher_key_id: String,
        signature_hex: String,
    },
}

/// Strict package manifest stored inside `.hexdevice`. Unknown fields (such as
/// install scripts or network hooks) are rejected via `deny_unknown_fields`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageManifest {
    pub schema_version: u32,
    pub publisher_id: String,
    pub type_id: String,
    pub display_name: String,
    pub package_major: u16,
    pub package_minor: u16,
    pub package_patch: u16,
    pub state_version: u32,
    pub abi_version: u32,
    pub ui_version: u32,
    pub device_kind: u32,
    pub capabilities: u64,
    pub target_os: String,
    pub target_arch: String,
    pub min_os_version: String,
    pub native_module_path: String,
    pub ui_schema_path: Option<String>,
    pub presets: Vec<String>,
    pub assets: Vec<String>,
    pub native_dependencies: Vec<DeclaredDependency>,
    pub content_digests: BTreeMap<String, String>,
    pub provenance: PackageProvenance,
}

impl PackageManifest {
    pub fn versions(&self) -> ManifestVersions {
        ManifestVersions {
            package_major: self.package_major,
            package_minor: self.package_minor,
            package_patch: self.package_patch,
            state_version: self.state_version,
            abi_version: self.abi_version,
            ui_version: self.ui_version,
        }
    }

    pub fn version_tuple(&self) -> (u16, u16, u16) {
        (self.package_major, self.package_minor, self.package_patch)
    }
}

/// Single entry inside a `.hexdevice` archive envelope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveEntryHeader {
    pub path: String,
    pub kind: ArchiveEntryKind,
    pub compression: ArchiveCompression,
    pub compressed_bytes: usize,
    pub expanded_bytes: usize,
}

/// Binary archive index header preceding raw payload slices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HexDeviceArchiveHeader {
    pub manifest: PackageManifest,
    pub entries: Vec<ArchiveEntryHeader>,
}

/// Control-side admission policy separating distribution trust from reviewed
/// development/test fixture admission.
#[derive(Clone, Debug, Default)]
pub struct AdmissionPolicy {
    pub allowed_distribution_keys: HashSet<(String, String)>,
    pub allowed_reviewed_test_authorizations: HashSet<(String, String)>,
    pub current_os: String,
    pub current_arch: String,
}

impl AdmissionPolicy {
    /// Default host target policy with no pre-authorized test fixtures.
    pub fn host_default() -> Self {
        Self {
            allowed_distribution_keys: HashSet::new(),
            allowed_reviewed_test_authorizations: HashSet::new(),
            current_os: std::env::consts::OS.to_owned(),
            current_arch: std::env::consts::ARCH.to_owned(),
        }
    }

    /// Explicitly admit a reviewed development/test fixture publisher and
    /// authorization token digest for offline testing.
    pub fn allow_reviewed_test(
        &mut self,
        publisher_id: impl Into<String>,
        auth_sha256: impl Into<String>,
    ) {
        self.allowed_reviewed_test_authorizations
            .insert((publisher_id.into(), auth_sha256.into()));
    }

    /// Pin a publisher to its hex-encoded 32-byte Ed25519 public key.
    pub fn allow_distribution_key(
        &mut self,
        publisher_id: impl Into<String>,
        key_id: impl Into<String>,
    ) {
        self.allowed_distribution_keys
            .insert((publisher_id.into(), key_id.into()));
    }
}

/// Origin of an installed package generation (`#2996`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackageOrigin {
    #[default]
    User,
    Factory,
}

/// Persisted immutable entry in the installed device package catalog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledPackageRecord {
    pub type_id: String,
    pub publisher_id: String,
    pub package_major: u16,
    pub package_minor: u16,
    pub package_patch: u16,
    pub state_version: u32,
    pub abi_version: u32,
    pub ui_version: u32,
    pub package_sha256: String,
    pub generation_rel_dir: String,
    pub native_module_rel_path: String,
    pub quarantined: bool,
    #[serde(default)]
    pub origin: PackageOrigin,
    #[serde(default)]
    pub removal_pending: bool,
    pub manifest: PackageManifest,
}

/// Result of an atomic package installation attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    Installed(InstalledPackageRecord),
    AlreadyInstalled(InstalledPackageRecord),
}

/// Reason why a pinned `NativeDeviceState` package generation cannot be
/// resolved for active execution (`#2993`). Original opaque state remains
/// preserved verbatim until the user resolves, reinstalls, bypasses, or removes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnavailablePackageReason {
    Missing {
        expected: PackageIdentityEnvelope,
    },
    Quarantined {
        expected: PackageIdentityEnvelope,
        record: Box<InstalledPackageRecord>,
    },
    VersionAbsent {
        expected: PackageIdentityEnvelope,
        installed_versions: Vec<(u16, u16, u16)>,
    },
    HashConflict {
        expected: PackageIdentityEnvelope,
        installed_sha256: String,
    },
    IncompatibleStateVersion {
        expected: PackageIdentityEnvelope,
        installed_state_version: u32,
    },
    IncompatibleAbi {
        expected: PackageIdentityEnvelope,
        installed_abi: u32,
    },
    PublisherMismatch {
        expected: PackageIdentityEnvelope,
        installed_publisher: String,
    },
}

/// Deterministic exact-version resolution result for a persisted native device
/// package state. Never performs silent latest-version substitution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackageResolution {
    Available(Box<InstalledPackageRecord>),
    Unavailable(UnavailablePackageReason),
}

/// Errors returned by `.hexdevice` validation, installation, or recovery.
#[derive(Debug)]
pub enum PackageInstallError {
    Io(io::Error),
    MalformedArchive(&'static str),
    InvalidManifest(&'static str),
    InvalidPath(String),
    PathCollision(String),
    ForbiddenEntryKind(String),
    DecompressionBomb(&'static str),
    LimitExceeded(&'static str),
    UnsupportedPlatform(&'static str),
    UnsupportedExecutable(&'static str),
    DigestMismatch(String),
    UntrustedProvenance(&'static str),
    PublisherTakeover {
        type_id: String,
        existing_publisher: String,
        candidate_publisher: String,
    },
    VersionHashConflict {
        type_id: String,
        version: (u16, u16, u16),
    },
    Cancelled,
}

impl fmt::Display for PackageInstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "package io error: {e}"),
            Self::MalformedArchive(m) => write!(f, "malformed package archive: {m}"),
            Self::InvalidManifest(m) => write!(f, "invalid package manifest: {m}"),
            Self::InvalidPath(p) => write!(f, "invalid package path: {p}"),
            Self::PathCollision(p) => write!(f, "conflicting package path: {p}"),
            Self::ForbiddenEntryKind(p) => write!(f, "forbidden archive entry kind: {p}"),
            Self::DecompressionBomb(m) => write!(f, "package expansion limit exceeded: {m}"),
            Self::LimitExceeded(m) => write!(f, "package bound exceeded: {m}"),
            Self::UnsupportedPlatform(m) => write!(f, "unsupported package platform: {m}"),
            Self::UnsupportedExecutable(m) => write!(f, "unsupported native executable: {m}"),
            Self::DigestMismatch(p) => write!(f, "content digest mismatch: {p}"),
            Self::UntrustedProvenance(m) => write!(f, "untrusted package provenance: {m}"),
            Self::PublisherTakeover {
                type_id,
                existing_publisher,
                candidate_publisher,
            } => write!(
                f,
                "publisher takeover refused for {type_id}: owned by {existing_publisher}, got {candidate_publisher}"
            ),
            Self::VersionHashConflict { type_id, version } => write!(
                f,
                "package {type_id} {}.{}.{} already installed with different content hash",
                version.0, version.1, version.2
            ),
            Self::Cancelled => f.write_str("package installation cancelled"),
        }
    }
}

impl std::error::Error for PackageInstallError {}

impl From<io::Error> for PackageInstallError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}
