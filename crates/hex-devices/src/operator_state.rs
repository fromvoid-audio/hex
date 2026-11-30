//! Original Operator control state and registered shared-context instrument.
//!
//! Versioned state preserves every earlier prefix and appends fixed controls.
//! The old FM4 device keeps its separate type, state layout and global ADSR.
#[allow(unused_imports)]
use crate::{
    SineTable,
    fm4::{
        OPERATORS, Oscillator, PreparedOperatorConfiguration, PreparedOperatorFm4,
        PreparedOperatorNote, Routing,
    },
    operator_envelope::OperatorEnvelope,
    operator_waveform::OperatorWaveform,
};
#[allow(unused_imports)]
use hex_lattice::{
    NativeInstrumentDefinition, PreparedAnalyticNote, PreparedNativeInstrument,
    PreparedSharedAnalyticContext, PreparedSharedAnalyticNote, StereoFrame,
};
#[allow(unused_imports)]
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};

pub const OPERATOR_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.instrument.operator");
pub const OPERATOR_STATE_VERSION: u32 = MOD_MATRIX_STATE_VERSION;
const MOD_MATRIX_STATE_VERSION: u32 = 26;
const LFO_EXT_STATE_VERSION: u32 = 25;
const OSC_ENV_SHAPE_STATE_VERSION: u32 = 24;
const FILTER_SHAPER_STATE_VERSION: u32 = 23;
const FILTER_ENV_STATE_VERSION: u32 = 22;
const PITCH_ENV_STATE_VERSION: u32 = 21;
const PITCH_PERF_STATE_VERSION: u32 = 20;
const PERFORMANCE_STATE_VERSION: u32 = 19;
const TLV_STATE_VERSION: u32 = 18;
const KEYTRACK_STATE_VERSION: u32 = 17;
const FINE_STATE_VERSION: u32 = 16;
const GLOBAL_STATE_VERSION: u32 = 15;
const COMPANION_STATE_VERSION: u32 = 14;
const CATALOG_STATE_VERSION: u32 = 13;
const HARMONIC_STATE_VERSION: u32 = 12;
const LFO_STATE_VERSION: u32 = 7;
const ENABLE_STATE_VERSION: u32 = 8;
const FEEDBACK_STATE_VERSION: u32 = 5;
const TUNING_STATE_VERSION: u32 = 3;
const WAVEFORM_STATE_VERSION: u32 = 2;

pub mod algorithms;
mod automation;
mod companion;
mod descriptors;
mod enable;
mod enable_continuation;
#[cfg(test)]
mod feedback_runtime;
mod filter_env;
mod filter_response;
mod filter_shaper;
mod fine;
mod global;
mod harmonic_runtime;
mod harmonics;
mod instrument;
mod keytrack;
mod lfo;
mod lfo_ext;
#[cfg(test)]
mod lfo_runtime;
mod metadata;
mod mod_env;
pub mod mod_matrix;
mod modulation;
mod occurrence_gain;
mod osc_env_shape;
pub mod parameter;
mod performance;
mod pitch_env;
mod pitch_perf;
mod settings;
mod tlv_codec;
mod tuning;

pub use filter_env::filter_envelope_destination_hz;
pub use filter_response::operator_filter_frequency_response;
pub use harmonics::{
    partial as harmonic_parameter, range as harmonic_range_parameter,
    repeat as harmonic_repeat_parameter,
};
pub use metadata::{OPERATOR_METADATA, OperatorMetadata};
pub use mod_matrix::{
    DEFAULT_FM_DEPTH_TURNS, LfoSlotMigration, MAX_MOD_MODE_FM_DEPTH_TURNS, ModMatrix,
    OperatorFmSummary, QUALITY_UPGRADE_COMPATIBILITY_WARNING,
    SUPPORTED_NON_PITCH_AUDIO_RATE_TARGETS, VectorModError, VectorModRoute, VectorModSource,
    VectorModTarget, check_route_eligibility, fm_depth_turns_from_mod_depth,
    migrate_lfo_to_shared_slot, mod_depth_from_fm_depth_turns, operator_can_map_fm_edge,
    operator_fm_summary, operator_set_fm_edge_depth,
    operator_state_requires_quality_upgrade_warning, operator_toggle_fm_edge,
};
pub use settings::OperatorSettings;

#[allow(unused_imports)]
use descriptors::{
    OperatorRoutingPreset, PARAMETER_COUNT, PARAMETERS, ROUTING_PRESET_LABELS, parameter_index,
    waveform_index,
};
#[cfg(test)]
use instrument::FilterVoiceSeed;
use instrument::PreparedOperatorContext;

const LEGACY_STATE_VERSION: u32 = 1;
const CORE_FIELDS: usize = 32;
const ENVELOPE_FIELDS: usize = 6;
const FIELD_COUNT: usize = CORE_FIELDS + OPERATORS * ENVELOPE_FIELDS;
const FLOAT_PARAMETER_COUNT: usize = FIELD_COUNT - OPERATORS;
const WAVEFORM_COUNT: usize = OPERATORS;
const VELOCITY_SENSITIVITY_COUNT: usize = OPERATORS;
const LEGACY_PAYLOAD_BYTES: usize = FIELD_COUNT * size_of::<f32>();
const WAVEFORM_PAYLOAD_BYTES: usize = LEGACY_PAYLOAD_BYTES + WAVEFORM_COUNT * size_of::<u32>();
const TUNING_PAYLOAD_BYTES: usize = WAVEFORM_PAYLOAD_BYTES + tuning::BYTES;
const VELOCITY_PAYLOAD_BYTES: usize =
    TUNING_PAYLOAD_BYTES + VELOCITY_SENSITIVITY_COUNT * size_of::<f32>();
const FEEDBACK_COUNT: usize = OPERATORS;
const FEEDBACK_PAYLOAD_BYTES: usize = VELOCITY_PAYLOAD_BYTES + FEEDBACK_COUNT * size_of::<f32>();
const LFO_PAYLOAD_BYTES: usize = FEEDBACK_PAYLOAD_BYTES + lfo::BYTES;
const ENABLE_PAYLOAD_BYTES: usize = LFO_PAYLOAD_BYTES + enable::BYTES;
const FILTER_PAYLOAD_BYTES: usize = ENABLE_PAYLOAD_BYTES + crate::operator_filter::BYTES;
const HARMONIC_PAYLOAD_BYTES: usize = FILTER_PAYLOAD_BYTES + harmonics::BYTES;
const COMPANION_PAYLOAD_BYTES: usize = HARMONIC_PAYLOAD_BYTES + companion::BYTES;
const GLOBAL_PAYLOAD_BYTES: usize = COMPANION_PAYLOAD_BYTES + global::BYTES;
const MODULATION_PAYLOAD_BYTES: usize = GLOBAL_PAYLOAD_BYTES + modulation::BYTES;
const FINE_PAYLOAD_BYTES: usize = MODULATION_PAYLOAD_BYTES + fine::BYTES;
const PAYLOAD_BYTES: usize = FINE_PAYLOAD_BYTES + keytrack::BYTES;

#[cfg(test)]
mod canonical_reuse_tests;
#[cfg(test)]
mod capture_proof;
#[cfg(test)]
mod filter_runtime_tests;
#[cfg(test)]
mod fixed_tests;
#[cfg(test)]
mod tests;
