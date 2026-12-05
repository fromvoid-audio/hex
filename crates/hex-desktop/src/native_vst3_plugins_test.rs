//! Opt-in native macOS arm64 VST3 SDK integration test target.
//!
//! Kept out of `src/main.rs` so default `--bins` and `allocation-probe`
//! builds do not compile or link the 273 ignored native SDK tests under
//! `tests/native_vst3_plugins/`. Run explicitly with:
//! `cargo test -p hex-desktop --features ui-test-support --test native_vst3_plugins --locked -- --ignored <filter>`
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
#![allow(dead_code, unused_imports)]

#[path = "../../hex-native-audio/src/audio_policy.rs"]
mod audio_policy;
#[path = "../../hex-native-audio/src/granular_sources.rs"]
mod granular_sources;
#[path = "../../hex-native-audio/src/native_audio/mod.rs"]
mod native_audio;
#[path = "../../hex-native-audio/src/native_sources/mod.rs"]
mod native_sources;
#[path = "../../hex-native-audio/src/streamed_export.rs"]
mod streamed_export;
#[path = "../../hex-native-audio/src/test_temp.rs"]
mod test_temp;

pub(crate) use native_audio::tests::*;

#[path = "../tests/native_vst3_plugins/mod.rs"]
mod plugins;
