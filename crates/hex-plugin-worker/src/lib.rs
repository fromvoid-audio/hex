//! # Purpose
//! Own the live macOS VST3 ordinary-instance worker native sources
//! (`macos_instance_worker.mm`, `macos_host.hpp`, `macos_instance.hpp`,
//! `macos_editor.hpp`, `macos_instance_shm.hpp`, and companion wire/DSP/editor
//! headers) together with control-side instance artifact provenance
//! (`InstanceBuild`, `InstancePackage`, fixed-inventory revalidation, and
//! retained storage bounds).
//!
//! # Dependencies
//! Uses `hex-scan-supervisor` for shared static Mach-O/bundle identity and
//! controlled-file validation, plus `serde`/`serde_json` and `sha2` for
//! instance build-receipt verification. Does not depend on any scanner crate.
//!
//! # Does not own
//! Does not own factory/catalog plugin discovery (`hex-plugin-scan`,
//! `hex-clap-scan`, `hex-plugin-catalog`), in-process plugin loading, or
//! realtime audio callback scheduling (`hex-plugin-host`, `hex-audio`).

pub mod macos;

pub use hex_scan_supervisor::common::{MAX_BINARY, digest_hex, file_bytes, hash, hex_digest};
#[cfg(any(test, feature = "test-support"))]
pub use hex_scan_supervisor::test_temp;

/// Pinned VST3 SDK commit shared across macOS instance worker receipts.
pub const SDK: &str = "3cdf9ca5d1f5b1b21e0a86832aa4abe55607bd96";
/// Pinned VST3 `public.sdk` commit shared across macOS instance worker receipts.
pub const PUBLIC_SDK: &str = "586dc5e6c8012c3e4b01c79389375cbe96bdb1da";
