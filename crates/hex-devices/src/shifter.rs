//! Original native stereo Shifter (`hex.shifter`) with Pitch, Frequency (SSB),
//! and Ring modulation modes, stereo Wide spread, Tone low-pass, feedback Delay,
//! built-in LFO with Duty Cycle and Phase/Spin stereo, Envelope Follower, Drive,
//! Output gain, and Dry/Wet mix.
//!
//! Architecture & bounds:
//! - Zero algorithmic latency (`0` frames) and bounded finite tail (`2 s` without
//!   delay or `8 s` with delay/automation enabled, flushing to strict quiescence).
//! - Twin preallocated transaction rings (`committed` + `scratch`) for both the
//!   pitch-shifter grain buffer (`<= 150 ms + 16` frames) and tiered feedback
//!   delay line (`64` stub frames when delay is off and unautomated; `2 s + 8`
//!   frames when delay is enabled or delay controls are automated). All heap
//!   storage is allocated once on control via `try_reserve_exact`; callback paths
//!   perform zero allocations, zero locks, `O(dirty_len)` commit/rollback, and
//!   `O(1)` reset.
//! - Frequency and Ring modes reuse `hex_dsp::FrequencyShifter` (16th-order
//!   elliptic Hilbert SSB + quadrature carrier). Pitch mode uses dual Hann-
//!   windowed fractional-delay grains with 4-point Catmull-Rom interpolation.
//! - Tempo-synced Delay and LFO divisions follow `NativeInstrumentClock` with
//!   a deterministic 120 BPM fallback when no clock is supplied.
//! - Full sample-rate automation across all 28 parameters, smoothed bypass, and
//!   authored power-off support.
//!
//! Saved state format:
//! - v1 (`112` bytes): 28 little-endian 4-byte fields in parameter-ID order
//!   (`u32` tags for Choice/Bool parameters, `f32` scalars for Float parameters).
//!
//! This is an independent native implementation; measured Live 12.4.6 reference
//! comparisons, MIDI pitch-tracking host ingress, and macOS listening review
//! remain tracked separately in Pulse #3267.

use hex_dsp::{FrequencyShiftParameters, FrequencyShifter, LinearRamp, ShiftMode};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeInstrumentClock,
    NativeParameterAutomation, OutputTail, OwnedProcessorRuntime, PreparedOwnedProcessorRuntime,
    PreparedProcessorFactory, PreparedRuntimeDevice, ProcessorInstanceIdentity, StereoFrame,
    StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};
use std::any::Any;
use std::f64::consts::TAU;
use std::sync::Arc;

pub const SHIFTER_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.shifter");
pub const SHIFTER_STATE_VERSION: u32 = 1;
const PARAM_COUNT: usize = 28;
const STATE_BYTES: usize = PARAM_COUNT * 4;
use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE,
};
const RAMP_MS: f64 = 5.0;
const FALLBACK_TEMPO_MICRO_BPM: u32 = 120_000_000;
const PITCH_RING_SECONDS: f64 = 0.250;
const PITCH_RING_GUARD: usize = 32;
const DELAY_RING_SECONDS: usize = 2;
const DELAY_RING_GUARD: usize = 8;
const DELAY_STUB_FRAMES: usize = 64;
const TAIL_SECONDS_BASE: u32 = 2;
const TAIL_SECONDS_DELAY: u32 = 8;
const MAX_LFO_PITCH_ST: f64 = 24.0;
const MAX_LFO_FREQ_HZ: f64 = 2_500.0;
const RANDOM_STEPS_PER_CYCLE: usize = 8;

mod bindings;
mod definition;
pub mod parameter;
mod runtime;
mod scalar;
mod settings;

use bindings::*;
use definition::*;
pub use definition::{PreparedShifter, SHIFTER_DEFINITION, ShifterDefinition};
pub use runtime::ShifterRuntime;
use scalar::*;
use settings::*;
pub use settings::{ShifterLfoPreview, ShifterMode, lfo_preview};

#[cfg(test)]
mod tests;
