//! Stereo-linked hysteresis gate with Ableton Live 12 parity controls.
//!
//! Supports Threshold/Return hysteresis, Floor attenuation, Attack/Hold/Release
//! envelopes, Flip (inverted ducking) mode, 0/1.5/10 ms Lookahead with declared
//! algorithmic latency, external stereo sidechain routing, Sidechain Gain/Mix/EQ
//! filtering, and live `DynamicsMeter` reporting.
//!
//! Twelve controls consume the shared borrowed final-value stream; Lookahead is
//! structural because it changes declared algorithmic latency.
mod automation;
use crate::compressor::sidechain_eq::{SidechainEq, SidechainEqMode};

use hex_lattice::{
    DynamicsMeter, NativeDeviceDefinition, NativeInstrumentClock, NativeParameterAutomation,
    NativeProcessorRuntime, OutputTail, PreparedNativeProcessor, StereoAuxiliaryBlock, StereoFrame,
    StereoMatrix,
};
use hex_lattice_contract::{
    AuxiliaryInput, DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};
use std::any::Any;

pub const GATE_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.gate");
/// Current state version. Supported saved versions (Pulse #3280):
/// - v1 (24 bytes): threshold, return, floor, attack, hold, release.
/// - v2 (26 Nov 2026, 52 bytes): adds flip, lookahead, sidechain gain/mix, and
///   sidechain EQ mode/freq/Q; v1 migrates losslessly to bit-exact v1 behavior.
pub const GATE_STATE_VERSION: u32 = 2;
const STATE_BYTES: usize = 52;
const PARAM_COUNT: usize = 13;
use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE,
};
const MAX_LOOKAHEAD_FRAMES: usize = 1_920; // 10 ms at 192 kHz
/// Shortest internal hold, whatever the hold control says (Pulse #4107).
///
/// The detector is the instantaneous linked peak, so a low-frequency tone
/// dips below the return level around every zero crossing. With no hold the
/// gate closed there and chattered. Holding at least 5 ms rides through those
/// dips (a sine at amplitude `a` stays below return `r` for
/// `2 asin(r / a) / omega`, about 4.75 ms at 40 Hz just above a 5 dB
/// hysteresis), so the hold control's range below 5 ms acts as 5 ms. Lower
/// tones, or a return level close to the threshold, can still exceed it.
/// This is a hex decision, not a measured reference behaviour.
const MIN_HOLD_MS: f32 = 5.0;

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const THRESHOLD: ParameterId = ParameterId::from_static(1);
    pub const RETURN: ParameterId = ParameterId::from_static(2);
    pub const FLOOR: ParameterId = ParameterId::from_static(3);
    pub const ATTACK: ParameterId = ParameterId::from_static(4);
    pub const HOLD: ParameterId = ParameterId::from_static(5);
    pub const RELEASE: ParameterId = ParameterId::from_static(6);
    pub const FLIP: ParameterId = ParameterId::from_static(7);
    pub const LOOKAHEAD: ParameterId = ParameterId::from_static(8);
    pub const SIDECHAIN_GAIN: ParameterId = ParameterId::from_static(9);
    pub const SIDECHAIN_MIX: ParameterId = ParameterId::from_static(10);
    pub const SIDECHAIN_EQ_MODE: ParameterId = ParameterId::from_static(11);
    pub const SIDECHAIN_EQ_FREQ: ParameterId = ParameterId::from_static(12);
    pub const SIDECHAIN_EQ_Q: ParameterId = ParameterId::from_static(13);
}

mod definition;
mod runtime;
mod settings;

pub use definition::{GATE_DEFINITION, GateDefinition, PreparedGate};
use definition::{checked_frames, db_to_gain};
use runtime::GateBlockMeter;
pub use runtime::GateRuntime;
use settings::{BINDINGS, DESCRIPTORS, GateLookahead, GateSettings, decode, encode};

#[cfg(test)]
mod tests;
