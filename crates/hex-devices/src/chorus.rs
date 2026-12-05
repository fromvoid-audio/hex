//! Original bounded stereo Chorus modulation effect for the native Lattice host.
//!
//! Architecture & bounds:
//! - Zero algorithmic latency (`0` frames) and bounded finite tail (`4 s` at the
//!   prepared sample rate with explicit silent-frame drain flush to strict
//!   quiescence).
//! - Twin preallocated delay rings (`committed` + `scratch`, `<= 45 ms + 8`
//!   frames per channel, allocated once on control via `try_reserve_exact`,
//!   zero callback allocations, `O(dirty_len)` commit/rollback, `O(1)` reset).
//! - Dual quadrature-modulated voices per channel with 4-point Catmull-Rom cubic
//!   fractional delay interpolation, wet-path 1-pole high-pass (`20..2000 Hz`)
//!   and analog warmth low-pass damping (`0..1`), bounded bipolar feedback
//!   (`-0.75..=0.75`), 5 ms `LinearRamp` parameter transitions, and full
//!   sample-rate automation across all 8 parameters.
//! - Non-finite input samples pass through untouched without polluting delay
//!   rings or filter histories.
//!
//! Saved state format:
//! - v1 (`32` bytes): 8 little-endian `f32` scalars (`rate_hz`, `amount`,
//!   `delay_ms`, `feedback`, `stereo_width`, `hpf_hz`, `warmth`, `dry_wet`).
//!
//! This is an original bounded Chorus implementation; no proprietary assets or
//! full chorus/flanger/phaser family parity are claimed.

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

pub const CHORUS_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.chorus");
pub const CHORUS_STATE_VERSION: u32 = 1;
const STATE_BYTES: usize = 32;
const PARAM_COUNT: usize = 8;
use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE,
};
const RAMP_MS: f64 = 5.0;
const MAX_MOD_EXCURSION_MS: f64 = 12.0;
const RING_DURATION_SECONDS: f64 = 0.045;
const RING_GUARD_FRAMES: usize = 8;
const TAIL_SECONDS: u32 = 4;

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const RATE: ParameterId = ParameterId::from_static(1);
    pub const AMOUNT: ParameterId = ParameterId::from_static(2);
    pub const DELAY_MS: ParameterId = ParameterId::from_static(3);
    pub const FEEDBACK: ParameterId = ParameterId::from_static(4);
    pub const STEREO_WIDTH: ParameterId = ParameterId::from_static(5);
    pub const HPF_HZ: ParameterId = ParameterId::from_static(6);
    pub const WARMTH: ParameterId = ParameterId::from_static(7);
    pub const DRY_WET: ParameterId = ParameterId::from_static(8);
}

mod definition;
mod runtime;
mod scalar;
mod settings;

pub use definition::{CHORUS_DEFINITION, ChorusDefinition, PreparedChorus};
pub use runtime::ChorusRuntime;
use scalar::ChorusScalar;
use settings::{BINDINGS, ChorusSettings, DESCRIPTORS, decode, encode, parameter_slot};

#[cfg(test)]
mod tests;
