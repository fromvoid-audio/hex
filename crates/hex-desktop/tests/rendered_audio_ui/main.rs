//! Rendered GPUI window integration tests for sampler and resident-preview audio workflows.
//!
//! Kept in `hex-desktop` (which owns the GPUI boundary) so `hex-native-audio`
//! remains free of `gpui`.
#![allow(dead_code, unused_imports)]

#[path = "../../../hex-native-audio/src/audio_policy.rs"]
mod audio_policy;
#[path = "../../../hex-native-audio/src/granular_sources.rs"]
mod granular_sources;
#[path = "../../../hex-native-audio/src/native_audio/mod.rs"]
mod native_audio;
#[path = "../../../hex-native-audio/src/native_sources/mod.rs"]
mod native_sources;
#[path = "../../../hex-native-audio/src/streamed_export.rs"]
mod streamed_export;
#[path = "../../../hex-native-audio/src/test_temp.rs"]
mod test_temp;

mod resident_preview;
mod sampler;
