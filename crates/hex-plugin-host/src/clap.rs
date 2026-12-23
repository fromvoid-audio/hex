//! Safe-Rust CLAP host session contracts:
//! - Audio & note bus layout validation and invalidation (`#2528`).
//! - Persistent isolated component lifecycle & thread-phase enforcement (`#2526`).
//! - Bounded owned PCM block and note/parameter event exchange without replay (`#2527`, `#2529`).
//! - Fixed processing latency metadata and explicit finite tail drain ledger (`#2531`).
//! - Safe-Rust native editor window lifecycle & generation-fenced GUI callbacks (`#2534`).
//!
//! This module contains zero `unsafe` code, zero foreign pointers, and zero
//! audio-callback blocking. Native CLAP helper execution remains confined to the
//! separately built native helper boundary.

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod installed;
#[cfg(all(target_os = "macos", target_arch = "aarch64", feature = "test-support"))]
pub use hex_clap_scan::user_folder::inspect_clap_bundle;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use installed::{ClapRestore, InstalledClapEffect, InstalledClapSource};
mod block;
mod gui;
mod layout;
mod session;
#[cfg(test)]
mod tests;

pub use block::{
    ClapBlockOutput, ClapDrainLedger, ClapInputEvent, ClapLatencyMetadata, ClapOutputEvent,
    ClapPcmBlock,
};
pub use gui::{
    ClapGuiApi, ClapGuiCallbackEffect, ClapGuiConfig, ClapGuiError, ClapGuiGeneration,
    ClapGuiHostCallback, ClapGuiPhase, ClapGuiSize, ClapGuiTeardownReason, ClapGuiWindowSession,
    ClapParentHandleToken, validate_gui_scale,
};
pub use layout::{
    ClapAudioPort, ClapBusLayout, ClapLifecyclePhase, ClapNoteDialect, ClapNotePort,
    ClapSessionError,
};
pub use session::ClapComponentSession;

pub const CLAP_MAX_AUDIO_PORTS: usize = 8;
pub const CLAP_MAX_NOTE_PORTS: usize = 4;
pub const CLAP_MAX_CHANNELS_PER_PORT: u32 = 2;
pub const CLAP_MAX_BLOCK_FRAMES: usize = 1024;
pub const CLAP_MAX_INPUT_EVENTS: usize = 256;
pub const CLAP_MAX_OUTPUT_EVENTS: usize = 128;
pub const CLAP_MAX_TAIL_FRAMES: u32 = 48_000 * 10;
pub const CLAP_MAX_LATENCY_FRAMES: u32 = 48_000;
pub const CLAP_GUI_MIN_SCALE: f64 = 0.5;
pub const CLAP_GUI_MAX_SCALE: f64 = 4.0;
pub const CLAP_GUI_MIN_DIMENSION: u32 = 64;
pub const CLAP_GUI_MAX_DIMENSION: u32 = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapThreadRole {
    MainThread,
    AudioThread,
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
#[test]
#[ignore = "requires an explicitly supplied installed CLAP bundle"]
fn installed_clap_transport() {
    use crate::transport::{Block, MAX_FRAMES};
    use hex_lattice_contract::ForeignProcessorBinding as Binding;
    use std::path::PathBuf;
    let path = PathBuf::from(std::env::var_os("HEX_TEST_CLAP_BUNDLE").unwrap());
    let helper =
        PathBuf::from(std::env::var_os("HEX_TEST_CLAP_TOOLS").unwrap()).join("hex-clap-live");
    let id = std::env::var("HEX_TEST_CLAP_ID").unwrap();
    let bundle = hex_clap_scan::user_folder::inspect_clap_bundle(&path).unwrap();
    let source = InstalledClapSource {
        helper: &helper,
        bundle: &bundle,
        plugin_id: &id,
    };
    let binding = Binding {
        root: 1,
        instance: 2,
        graph: 3,
        epoch: 4,
    };
    let mut fx = source.prepare(binding, 48000, 128, None).unwrap();
    let initial = fx.state().clone();
    assert_eq!(
        hex_plugin_state::clap::decode(&initial)
            .unwrap()
            .identity
            .plugin_id,
        id
    );
    let mut block = Block {
        binding,
        sequence: 0,
        first_frame: 0,
        frames: 128,
        pcm: [[0.0; 2]; MAX_FRAMES],
        events: Default::default(),
        parameters: Default::default(),
        timing: None,
        timing_changes: Default::default(),
    };
    block.pcm[..128].fill([0.1, -0.2]);
    let processed = fx.process(block).unwrap();
    assert_eq!(processed.binding, binding);
    assert!(processed.pcm[..128].iter().flatten().all(|v| v.is_finite()));
    assert!(processed.pcm[..128].iter().flatten().any(|v| *v != 0.0));
    assert!(fx.process(block).is_err());
    assert!(fx.renew_on_control(binding).is_err());
    let mut restarted = block;
    for _ in 0..2 {
        restarted.binding.epoch += 1;
        fx.renew_on_control(restarted.binding).unwrap();
        assert!(fx.process(block).is_err());
        assert_eq!(fx.process(restarted).unwrap().binding, restarted.binding);
    }
    let state = fx
        .finish()
        .unwrap()
        .with_input_gain_millidb(-300)
        .unwrap()
        .with_output_gain_millidb(600)
        .unwrap();
    let mut restored = source.prepare(binding, 48000, 128, Some(&state)).unwrap();
    let mut stale = processed;
    stale.binding.epoch += 1;
    assert!(restored.process(stale).is_err());
    let captured = restored.finish().unwrap();
    assert_eq!(
        (
            captured.input_gain_millidb(),
            captured.output_gain_millidb()
        ),
        (-300, 600)
    );
}
