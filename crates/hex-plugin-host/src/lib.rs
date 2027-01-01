//! # Purpose
//! Own the control/worker client for one source-bound ordinary VST3 instance.
//! The SDK component/controller remain together in the existing native helper.
//! Its independent cancellation guardian starts before foreign code, so control
//! can retire even a startup-hung instance without signalling numeric PIDs.
//! A real child-custody preflight refuses unsupported inherited auto-reap;
//! the client never changes caller signal dispositions.
//! Optional source-bound startup restore precedes configuration and raw facts.
//! Facts precede presentation/final state capture/processing finalization. The
//! pending type cannot exchange PCM or grant graph/canonical acceptance.
//! Configuration, prepared state and PCM are copied and strictly bounded.
//! A serialized quiescent owner can retain the same loaded component/controller
//! through a newer epoch. Actual stop/facts/restart acknowledgements fence that
//! transition; original startup capture stays historical. Old copied queues and
//! graph/callback custody remain the audio owner's separate responsibility.
//!
//! # Dependencies
//! On macOS arm64, hex-clap-scan supplies the isolated session supervisor
//! and verified bundle identity for CLAP workers. No scanner process setup
//! or global signal handling is admitted into the host.
//! Uses hex-plugin-worker's fresh source/helper provenance, hex-plugin-state's
//! strict provider codec and hex-lattice-contract's immutable state envelope.
//! Owns the bounded copied transport vocabulary/rings independently of native
//! output. On Unix, uses the narrow excluded `hex-shm-ring` adapter for bounded
//! shared-memory PCM ring buffers and `rustix` event-only readiness for
//! control/worker I/O; there are no process-global handlers or rustix process
//! APIs in this client.
//!
//! # Does not own
//! No SDK ABI/pointers, unsafe Rust, native device/callback, worker scheduling, canonical
//! edits/history, graph/publication/retirement or plugin admission authority.
//! All client I/O, cancellation, waiting and destruction belong on control or
//! the existing joining transport worker, never an audio callback. Ready is a
//! prepared instance fact, not canonical/audio application. Numeric child IDs
//! are never used after reap/unknown custody; no descendant containment is claimed.
//! Retained preparation and epoch failures preserve their actual child lease for Root's
//! independent disposal polling. Synchronous convenience APIs join before
//! returning an error; neither path grants graph/callback retirement authority.

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
macro_rules! include_vst3_sdk_tests {
    ($($item:item)*) => {};
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) use include_vst3_sdk_tests;

#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), all(test, unix)))]
mod channel;
pub mod clap;
mod editor_shortcut;
mod error;
pub mod midi_translation;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod native;
pub mod protocol;
#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
pub(crate) use hex_plugin_worker::test_temp;
/// Copied bounded exchange; native callback and joining-worker custody belong to audio.
pub mod transport;

pub use editor_shortcut::EditorShortcut;
pub use error::{CustodyError, Error, NATIVE_DIAGNOSTIC_DATA_BYTES, Result};
