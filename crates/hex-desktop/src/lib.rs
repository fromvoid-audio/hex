//! # Purpose
//! Provide the desktop shell library boundary (`startup_failure` and the
//! re-exported `native_audio` backend facade) so the `hex-desktop` binary
//! (`main.rs`) remains a thin application composition root.
//!
//! # Dependencies
//! Uses `hex-native-audio` for the native audio host-adapter boundary, plus
//! `hex-ui`/GPUI, `hex-audio`, `hex-diagnostics`, `hex-report`, `hex-midi`,
//! and `hex-mts` in the desktop binary. Uses `fs2`, `sha2`, `serde_json`, and
//! `nix` on control workers for local update custody, receipt identity,
//! startup open-file limit configuration, and bounded owned-helper
//! cancellation; none is used by an audio callback.
//!
//! # Does not own
//! Does not implement project edits, codecs, musical DSP, native audio source
//! or publication adapters (`hex-native-audio`), or window/menu widgets
//! (`hex-ui`).

pub use hex_native_audio::native_audio;
pub mod startup_failure;
