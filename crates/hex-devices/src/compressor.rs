//! Stereo-linked feed-forward dynamics processor with Ableton Live 12 parity controls.
//!
//! Supports Compress and Expand modes, Peak/RMS detection, Linear and Logarithmic
//! envelopes, program-dependent Auto Release, Auto Makeup, 0/1/10 ms Lookahead
//! (with declared algorithmic latency), and stereo Sidechain Gain, Mix, and EQ
//! filtering (HP/BP/LP/Notch/Bell).
//!
//! Twenty-one controls consume the shared borrowed final-value stream; Lookahead is
//! structural because it changes declared algorithmic latency.
mod automation;
pub mod ballistics;
mod definition;
mod math;
mod runtime;
mod settings;
mod settled;
pub(crate) mod sidechain_eq;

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

pub use ballistics::{
    BallisticsCoeffs, BallisticsCurve, BallisticsCurvePreview, GainBallistics,
    LINEAR_REFERENCE_EXCURSION_DB, ballistics_curve_preview, reference_step_response,
};
pub use definition::{COMPRESSOR_DEFINITION, CompressorDefinition, PreparedCompressor};
pub use runtime::CompressorRuntime;
pub use settings::{CompressorTransferCurve, transfer_curve};
pub use settled::CompressorBlockScratch;

#[cfg(test)]
use math::gain_reduction_db;
use math::{
    compress_reduction_db_precomputed, fast_db_from_linear, fast_db_from_normal_positive,
    fast_db_from_normal_positive_4, fast_linear_from_db, fast_linear_from_db_in_range,
    fast_linear_from_db_in_range_4, gain_reduction_db_for_mode, gain_reduction_db_precomputed,
    linear_amplitude_to_clamped_db,
};
use runtime::CompressorBlockMeter;
use settings::{
    BINDINGS, CompressorMode, CompressorSettings, DESCRIPTORS, Detector, EnvelopeMode, Lookahead,
    auto_makeup_db, decode, encode,
};
use settled::{process_settled_linear_peak_compress, process_settled_log_peak_compress};
use sidechain_eq::{SidechainEq, SidechainEqMode};

pub const COMPRESSOR_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.compressor");
/// Current state version. Supported saved versions (Pulse #3956, #3278), each a
/// little-endian prefix of the next:
/// - v1 (11 Oct 2026, 24 bytes): no dry/wet; migrates fully wet (1.0), as v1 rendered.
/// - v2 (18 Oct 2026, 28 bytes): no detector; migrates to Peak, v2's only detector.
/// - v3 (18 Oct 2026, 32 bytes): adds the detector choice.
/// - v4 (26 Nov 2026, 72 bytes): adds mode, envelope, auto release, auto makeup,
///   lookahead, sidechain gain/mix, and sidechain EQ mode/freq/Q; v3 defaults
///   migrate losslessly to bit-exact v3 processing.
/// - v5 (09 Dec 2026, 80 bytes): adds independent Attack Curve and Release Curve
///   ballistics shapes (`Exponential`, `Linear`, `FastStart`, `SlowStart`,
///   `SCurve`, `Adaptive`); v1–v4 migrate to `(Exponential, Exponential)` and
///   preserve bit-exact legacy processing.
/// - v6 appends linked detector hold (ms) and reduction range (dB).
///   Older projects skip hold and retain unlimited reduction.
pub const COMPRESSOR_STATE_VERSION: u32 = 6;
const STATE_BYTES: usize = 88;
const PARAM_COUNT: usize = 22;
use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE,
};
const MAX_LOOKAHEAD_FRAMES: usize = 1_920; // 10 ms at 192 kHz
const GAIN_SMOOTH_MS: f64 = 5.0;
const RMS_INTEGRATION_SECONDS: f64 = 0.010;
const AUTO_RELEASE_INTEGRATION_SECONDS: f64 = 0.250;
const SILENCE_FLOOR_DB: f64 = -120.0;

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const THRESHOLD: ParameterId = ParameterId::from_static(1);
    pub const RATIO: ParameterId = ParameterId::from_static(2);
    pub const ATTACK: ParameterId = ParameterId::from_static(3);
    pub const RELEASE: ParameterId = ParameterId::from_static(4);
    pub const KNEE: ParameterId = ParameterId::from_static(5);
    pub const MAKEUP: ParameterId = ParameterId::from_static(6);
    pub const DRY_WET: ParameterId = ParameterId::from_static(7);
    pub const DETECTOR: ParameterId = ParameterId::from_static(8);
    pub const MODE: ParameterId = ParameterId::from_static(9);
    pub const ENVELOPE: ParameterId = ParameterId::from_static(10);
    pub const AUTO_RELEASE: ParameterId = ParameterId::from_static(11);
    pub const AUTO_MAKEUP: ParameterId = ParameterId::from_static(12);
    pub const LOOKAHEAD: ParameterId = ParameterId::from_static(13);
    pub const SIDECHAIN_GAIN: ParameterId = ParameterId::from_static(14);
    pub const SIDECHAIN_MIX: ParameterId = ParameterId::from_static(15);
    pub const SIDECHAIN_EQ_MODE: ParameterId = ParameterId::from_static(16);
    pub const SIDECHAIN_EQ_FREQ: ParameterId = ParameterId::from_static(17);
    pub const SIDECHAIN_EQ_Q: ParameterId = ParameterId::from_static(18);
    pub const ATTACK_CURVE: ParameterId = ParameterId::from_static(19);
    pub const RELEASE_CURVE: ParameterId = ParameterId::from_static(20);
    pub const HOLD: ParameterId = ParameterId::from_static(21);
    pub const RANGE: ParameterId = ParameterId::from_static(22);
}

#[cfg(test)]
mod ballistics_tests;
#[cfg(test)]
mod tests;
