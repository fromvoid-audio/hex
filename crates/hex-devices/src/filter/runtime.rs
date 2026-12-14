//! Fixed-inline filter history, stereo LFO phase/spin/S&H, beat-sync clock
//! integration, keyed peak+hold envelope follower, 10 filter modes (LP/HP/BP/
//! Notch/Morph/DJ/Notch+LP/Comb/Resampling/Vowel), 5 drive circuits, bounded
//! parameter automation/modulation, and deterministic finite-tail drain (`#8951`).
//! The host copies committed state into scratch before each transaction.

use super::*;
use crate::auto_pan::Waveform;
use hex_dsp::{OnePoleSmoother, SvfFilter, SvfFrame, SvfMode, SvfSection, flush_quiet};
use hex_lattice::{
    DeviceResources, NativeInstrumentClock, NativeParameterAutomation, NativeProcessorRuntime,
    OutputTail, PreparedNativeProcessor, StereoFrame,
};
use hex_lattice_contract::{
    DeviceContractError, ParameterDescriptor, ParameterId, ParameterSemantics,
};
use std::{
    any::Any,
    f64::consts::{PI, TAU},
};

mod math;
mod prepared;
mod process;
mod settled;
mod state;

use math::{
    DEFAULT_BPM, MAX_COMB_MASK, ModeKind, StaticModeCache, apply_circuit_drive, envelope_pole,
    max_tail_frames_u32, next_xorshift64, wrap_unit_nonneg, wrap_unit_signed,
};
pub(super) use math::{
    MAX_COMB_DELAY, build_frame, mode_magnitude_at_hz, sync_division_beats, vowel_formants_hz,
};
pub use prepared::PreparedFilter;
pub use settled::FilterBlockScratch;

/// Copy-bounded payload charged by the sealed host storage ledger.
#[derive(Clone, Copy)]
pub struct FilterRuntime {
    base: PreparedFilter,
    controls: crate::parameter_binding::Controls<Settings, COUNT>,
    static_cache: StaticModeCache,
    mode: u32,
    circuit: u32,
    oscillator: Option<Waveform>,
    is_sample_and_hold: bool,
    lfo_sync: bool,
    lfo_sync_beats: f64,
    lfo_spin_mode: bool,
    env_key_routing: u32,
    target_frame: SvfFrame,
    frame: SvfFrame,
    ramp: u32,
    drive_lin: f64,
    phase_step: f64,
    phase_offset: f64,
    lfo_global_offset: f64,
    lfo_spin_ratio: f64,
    lfo_depth: f64,
    envelope_depth: f64,
    lane: [SvfFilter; 2],
    secondary_lp: [SvfSection; 2],
    vowel_banks: [[SvfSection; 3]; 2],
    comb_buf: [[f32; MAX_COMB_DELAY]; 2],
    comb_write: usize,
    resample_hold: [f64; 2],
    resample_phase: [f64; 2],
    env_attack_bits: u32,
    env_attack_coeff: f64,
    env_release_bits: u32,
    env_release_coeff: f64,
    env_hold_frames: u32,
    env_hold_remaining: u32,
    env_level: f64,
    phase_l: f64,
    phase_r: f64,
    sh_rng: [u64; 2],
    sh_value: [f64; 2],
    modulation: [OnePoleSmoother; 2],
    silent_frames: u32,
}
