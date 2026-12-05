//! Control-side macOS live VST3 ordinary-instance build provenance, package
//! inspection, and re-exported static bundle/Mach-O identity types.

pub mod build_identity;
pub mod package;

pub use hex_scan_supervisor::{bundle_identity as identity, macho, validation};
