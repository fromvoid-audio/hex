//! # Purpose
//! Own the shared standalone scanner utilities, static Mach-O/plist/bundle
//! identity and folder enumeration, and Unix child supervision used by the
//! VST3 and CLAP controlled-scan executables and live plugin worker:
//! controlled-file validation, SHA-256 identity digests, Linux fixture receipt
//! validation, bounded pipe draining, offline packet framing, CLI
//! argument/report helpers, signal-disposition guards, stdin cancellation
//! polling, and Unix helper supervision (Linux process-group subreaper and
//! macOS direct-child profiles).
//!
//! # Dependencies
//! Uses `serde`/`serde_json` for scanner records and reports, `sha2` for
//! artifact identity digests, `signal-hook` on Unix for explicit standalone
//! executable signal disposition, and `rustix` process/event/fs APIs on Linux
//! and macOS for child ownership, no-follow file validation, and cancellation
//! polling. Only plugin scanner/worker crates may depend on this crate, and
//! only standalone executables may invoke process-wide signal or subreaper
//! APIs (`signal`, `unix::run_direct_child`, and `run`).
//!
//! # Does not own
//! Does not decode format-specific VST3 or CLAP scan packets; does not load
//! plugins or own any engine, host, or realtime audio path.
pub mod bundle_identity;
pub mod cli;
pub mod common;
pub mod folder;
pub mod framing;
pub mod io;
#[cfg(target_os = "linux")]
mod linux;
pub mod macho;
pub mod plist;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod signal;
#[cfg(any(test, feature = "test-support"))]
pub mod test_temp;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod unix;
pub mod validation;

#[cfg(target_os = "linux")]
pub use linux::{Cleanup, Output, Pending, run};
