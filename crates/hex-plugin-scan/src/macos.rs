//! Control-side Mac discovery admission and wire types; never loads a plugin.
//! Process/signal ownership belongs only to the standalone scanner executable.
pub mod build_identity;
pub mod package;
pub mod protocol;
pub mod report;

pub use hex_scan_supervisor::{bundle_identity as identity, macho, validation};
