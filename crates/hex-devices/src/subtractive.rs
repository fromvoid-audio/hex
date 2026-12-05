//! Bounded original two-oscillator native subtractive synthesizer.
//!
//! Each voice sums two band-limited oscillators (reusing control-prepared
//! mipmapped periodic tables from `operator_waveform` and `shared_sine_table`),
//! filters the mix through two cascaded double-precision TPT state-variable
//! low-pass sections (`hex_dsp::SvfSection`, 24 dB/oct), and shapes the output
//! with a sample-accurate linear ADSR amplitude envelope.
//!
//! # Bounds & Real-Time Safety
//! - Fixed inline storage: 64 voices, 259 events/block, zero heap allocations
//!   during preflight, rendering, history transfer, retargeting, or reset.
//! - Zero algorithmic buffering latency (`algorithmic_latency_frames() == Some(0)`).
//! - Exact finite release tail (`max_release_tail_frames() == envelope.release`);
//!   the amplitude envelope reaches exact `0.0` at retirement so voices become
//!   quiescent by the declared bound.
//! - Per-oscillator harmonic cap selection strictly keeps all partials below
//!   Nyquist; an oscillator transposed at or above Nyquist mutes cleanly rather
//!   than aliasing.
//! - TPT SVF damping is clamped to `[0.178, sqrt(2)]` and cutoff to
//!   `[20 Hz, 0.45 * sample_rate]`, guaranteeing passive unconditional stability
//!   across `8..=192 kHz` with subnormal flushing on every sample.
//!
//! No claim of named Live device parity; native UI and reference studies remain
//! separate.

use crate::fm4::Envelope;
use crate::operator_waveform::{self, OperatorWaveform, OperatorWaveformBank};
use hex_dsp::SvfSection;
use hex_lattice::{
    DeviceResources, InstrumentHistoryRetargetPreparation, MutableInstrumentRuntime,
    NativeInstrumentClock, NativeInstrumentDefinition, NativeInstrumentEvent,
    NativeInstrumentExpression, NativeInstrumentOccurrenceGain,
    NativeInstrumentRuntimeError as RuntimeError, PreparedAnalyticNote,
    PreparedInstrumentHistoryRetarget, PreparedMutableInstrumentRuntime, PreparedNativeInstrument,
    StereoFrame, TuningTable,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};
use std::any::Any;
use std::f64::consts::{PI, SQRT_2};

pub const SUBTRACTIVE_TYPE_ID: DeviceTypeId =
    DeviceTypeId::from_static("hex.instrument.subtractive");
pub const SUBTRACTIVE_STATE_VERSION: u32 = 1;

const FIELD_COUNT: usize = 14;
const PAYLOAD_BYTES: usize = FIELD_COUNT * std::mem::size_of::<u32>();
const VOICES: usize = 64;
const EVENTS: usize = 259;
use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE,
};
const TWO_POW_64: f64 = 18_446_744_073_709_551_616.0;

mod definition;
mod factory;
mod runtime;
mod settings;
#[cfg(test)]
mod tests;

pub use definition::{SUBTRACTIVE_DEFINITION, SubtractiveDefinition};
use factory::{
    Config, Factory, FilterCoeffs, KeyPitch, PreparedAdsr, Retarget, bent_steps_and_caps,
};
pub use settings::parameter;
use settings::{PARAMETERS, SubtractiveSettings, Waveform};
