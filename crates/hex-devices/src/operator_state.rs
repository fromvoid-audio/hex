//! Original Operator control state and registered shared-context instrument.
//!
//! Versioned state preserves every earlier prefix and appends fixed controls.
//! The old FM4 device keeps its separate type, state layout and global ADSR.
use crate::operator_waveform::OperatorWaveform;
use crate::{
    SineTable,
    fm4::{
        OPERATORS, Oscillator, PreparedOperatorConfiguration, PreparedOperatorFm4,
        PreparedOperatorNote, Routing,
    },
    operator_envelope::OperatorEnvelope,
};
use hex_lattice::{
    NativeInstrumentDefinition, PreparedAnalyticNote, PreparedNativeInstrument,
    PreparedSharedAnalyticContext, PreparedSharedAnalyticNote, StereoFrame,
};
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
const FILTER_PARAMETERS: usize = crate::operator_filter::COUNT - 1;
const ENABLE_STATE_VERSION: u32 = 8;
const FEEDBACK_STATE_VERSION: u32 = 5;
const TUNING_STATE_VERSION: u32 = 3;
const WAVEFORM_STATE_VERSION: u32 = 2;
pub mod algorithms;
mod automation;
mod companion;
mod enable;
mod filter_env;
mod filter_response;
mod filter_shaper;
mod fine;
pub use filter_env::filter_envelope_destination_hz;
pub use filter_response::operator_filter_frequency_response;
mod global;
mod harmonic_runtime;
mod harmonics;
mod keytrack;
mod mod_env;
pub mod mod_matrix;
mod modulation;
pub use mod_matrix::{
    DEFAULT_FM_DEPTH_TURNS, LfoSlotMigration, MAX_MOD_MODE_FM_DEPTH_TURNS, ModMatrix,
    OperatorFmSummary, QUALITY_UPGRADE_COMPATIBILITY_WARNING,
    SUPPORTED_NON_PITCH_AUDIO_RATE_TARGETS, VectorModError, VectorModRoute, VectorModSource,
    VectorModTarget, check_route_eligibility, fm_depth_turns_from_mod_depth,
    migrate_lfo_to_shared_slot, mod_depth_from_fm_depth_turns, operator_can_map_fm_edge,
    operator_fm_summary, operator_set_fm_edge_depth,
    operator_state_requires_quality_upgrade_warning, operator_toggle_fm_edge,
};
mod osc_env_shape;
mod performance;
mod pitch_env;
mod pitch_perf;
mod tlv_codec;
pub use harmonics::{
    partial as harmonic_parameter, range as harmonic_range_parameter,
    repeat as harmonic_repeat_parameter,
};
mod enable_continuation;
#[cfg(test)]
mod feedback_runtime;
mod lfo;
mod lfo_ext;
#[cfg(test)]
mod lfo_runtime;
mod occurrence_gain;
mod tuning;
const LEGACY_STATE_VERSION: u32 = 1;
const CORE_FIELDS: usize = 32;
const ENVELOPE_FIELDS: usize = 6;
const FIELD_COUNT: usize = CORE_FIELDS + OPERATORS * ENVELOPE_FIELDS;
const FLOAT_PARAMETER_COUNT: usize = FIELD_COUNT - OPERATORS;
const WAVEFORM_COUNT: usize = OPERATORS;
const VELOCITY_SENSITIVITY_COUNT: usize = OPERATORS;
const STORED_PARAMETER_COUNT: usize = FLOAT_PARAMETER_COUNT
    + WAVEFORM_COUNT
    + 1
    + OPERATORS * 3
    + VELOCITY_SENSITIVITY_COUNT
    + FEEDBACK_COUNT
    + lfo::COUNT
    + enable::COUNT
    + FILTER_PARAMETERS
    + harmonics::COUNT
    + companion::COUNT;
const PARAMETER_COUNT: usize = STORED_PARAMETER_COUNT
    + global::COUNT
    + modulation::COUNT
    + 1
    + fine::COUNT
    + keytrack::COUNT
    + performance::COUNT
    + pitch_perf::COUNT
    + pitch_env::COUNT
    + filter_env::COUNT
    + filter_shaper::COUNT
    + osc_env_shape::COUNT
    + lfo_ext::COUNT;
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
const ENVELOPE_DEFAULTS: [f32; ENVELOPE_FIELDS] = [0.0, 1.0, 0.7, 0.005, 0.1, 0.1];

pub mod parameter {
    pub use super::automation::{FILTER_FREQUENCY, FILTER_MORPH, FILTER_RESONANCE};
    pub use crate::fm4::device::parameter::{
        carrier, modulation, oscillator_level, oscillator_phase, oscillator_ratio,
    };
    use hex_lattice_contract::ParameterId;

    /// Note-pitch tracking, 0–100%, from fixed to normal keyboard tuning. Operators are one-based.
    pub const fn pitch_keytrack(operator: u32) -> ParameterId {
        super::keytrack::parameter(operator)
    }

    /// Signed Hz added after ratio or fixed-frequency multiplication. Operators are one-based.
    pub const fn fine_offset(operator: u32) -> ParameterId {
        super::fine::parameter(operator)
    }

    /// Stable independently persisted enable switch; operators are one-based.
    pub const fn enabled(operator: u32) -> ParameterId {
        super::enable::parameter(operator)
    }

    /// Stable per-operator envelope field order in the opaque state.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[repr(u32)]
    pub enum EnvelopeField {
        Initial,
        Peak,
        Sustain,
        Attack,
        Decay,
        Release,
    }

    /// Operator numbers are one-based. Zero denotes an invalid endpoint.
    pub const fn envelope(operator: u32, field: EnvelopeField) -> ParameterId {
        if operator == 0 || operator > 4 {
            return ParameterId::from_static(0);
        }
        ParameterId::from_static(33 + (operator - 1) * 6 + field as u32)
    }

    /// Operator numbers are one-based. Zero denotes an invalid endpoint.
    pub const fn waveform(operator: u32) -> ParameterId {
        if operator == 0 || operator > 4 {
            return ParameterId::from_static(0);
        }
        ParameterId::from_static(56 + operator)
    }

    pub const fn fixed(operator: u32) -> ParameterId {
        tuning_parameter(operator, 0)
    }
    pub const fn fixed_frequency(operator: u32) -> ParameterId {
        tuning_parameter(operator, 1)
    }
    pub const fn fixed_multiplier(operator: u32) -> ParameterId {
        tuning_parameter(operator, 2)
    }

    /// Operator numbers are one-based. Zero denotes an invalid endpoint.
    pub const fn amplitude_velocity(operator: u32) -> ParameterId {
        if operator == 0 || operator > 4 {
            return ParameterId::from_static(0);
        }
        ParameterId::from_static(73 + operator)
    }
    /// Operator numbers are one-based. Zero denotes an invalid endpoint.
    pub const fn feedback(operator: u32) -> ParameterId {
        if operator == 0 || operator > 4 {
            return ParameterId::from_static(0);
        }
        ParameterId::from_static(77 + operator)
    }
    const fn tuning_parameter(operator: u32, field: u32) -> ParameterId {
        if operator == 0 || operator > 4 {
            return ParameterId::from_static(0);
        }
        ParameterId::from_static(62 + (operator - 1) * 3 + field)
    }

    pub const LFO_ENABLED: ParameterId = ParameterId::from_static(82);
    pub const LFO_WAVEFORM: ParameterId = ParameterId::from_static(83);
    pub const LFO_SYNC: ParameterId = ParameterId::from_static(84);
    pub const LFO_RATE: ParameterId = ParameterId::from_static(85);
    pub const LFO_DIVISION: ParameterId = ParameterId::from_static(86);
    pub const LFO_AMOUNT: ParameterId = ParameterId::from_static(87);
    pub const LFO_RETRIGGER: ParameterId = ParameterId::from_static(88);
    pub const fn lfo_destination(operator: u32) -> ParameterId {
        if operator == 0 || operator > 4 {
            return ParameterId::from_static(0);
        }
        ParameterId::from_static(88 + operator)
    }

    /// Sounding voice limit, independent of the64-occurrence admission ledger.
    pub const VOICES: ParameterId = ParameterId::from_static(601);
    pub const RETRIGGER: ParameterId = ParameterId::from_static(602);
    pub const INTERPOLATION: ParameterId = ParameterId::from_static(603);
    pub const ANTIALIAS: ParameterId = ParameterId::from_static(604);
    pub const PAN: ParameterId = ParameterId::from_static(605);
    pub const PAN_KEY: ParameterId = ParameterId::from_static(606);
    pub const PAN_RANDOM: ParameterId = ParameterId::from_static(607);
    pub const GLOBAL_MODE: ParameterId = ParameterId::from_static(608);

    /// Global envelope time multiplier (-100..+100%, default 0%).
    pub const TIME: ParameterId = ParameterId::from_static(super::performance::TIME_ID);
    /// Global output tone filter (0..100%, default 100% bypassed).
    pub const TONE: ParameterId = ParameterId::from_static(super::performance::TONE_ID);
    /// Global output volume (-72..+6 dB, default 0 dB).
    pub const VOLUME: ParameterId = ParameterId::from_static(super::performance::VOLUME_ID);
    /// Global pitch transpose (-48..+48 st, default 0 st).
    pub const TRANSPOSE: ParameterId = ParameterId::from_static(super::pitch_perf::TRANSPOSE_ID);
    /// Global stereo detune spread (0..100%, default 0%).
    pub const SPREAD: ParameterId = ParameterId::from_static(super::pitch_perf::SPREAD_ID);
    /// Global portamento glide enable switch (default false).
    pub const GLIDE_ENABLED: ParameterId =
        ParameterId::from_static(super::pitch_perf::GLIDE_ENABLED_ID);
    /// Global portamento glide duration (0.001..5.0 s, default 0.05 s).
    pub const GLIDE_TIME: ParameterId = ParameterId::from_static(super::pitch_perf::GLIDE_TIME_ID);

    pub const PITCH_ENV_ENABLED: ParameterId =
        ParameterId::from_static(super::pitch_env::ENABLED_ID);
    pub const PITCH_ENV_AMOUNT: ParameterId = ParameterId::from_static(super::pitch_env::AMOUNT_ID);
    pub const PITCH_ENV_AMOUNT_VEL: ParameterId =
        ParameterId::from_static(super::pitch_env::AMOUNT_VEL_ID);
    pub const PITCH_ENV_INITIAL: ParameterId =
        ParameterId::from_static(super::pitch_env::INITIAL_ID);
    pub const PITCH_ENV_PEAK: ParameterId = ParameterId::from_static(super::pitch_env::PEAK_ID);
    pub const PITCH_ENV_SUSTAIN: ParameterId =
        ParameterId::from_static(super::pitch_env::SUSTAIN_ID);
    pub const PITCH_ENV_END: ParameterId = ParameterId::from_static(super::pitch_env::END_ID);
    pub const PITCH_ENV_ATTACK: ParameterId = ParameterId::from_static(super::pitch_env::ATTACK_ID);
    pub const PITCH_ENV_DECAY: ParameterId = ParameterId::from_static(super::pitch_env::DECAY_ID);
    pub const PITCH_ENV_RELEASE: ParameterId =
        ParameterId::from_static(super::pitch_env::RELEASE_ID);
    pub const PITCH_ENV_ATTACK_SLOPE: ParameterId =
        ParameterId::from_static(super::pitch_env::ATTACK_SLOPE_ID);
    pub const PITCH_ENV_DECAY_SLOPE: ParameterId =
        ParameterId::from_static(super::pitch_env::DECAY_SLOPE_ID);
    pub const PITCH_ENV_RELEASE_SLOPE: ParameterId =
        ParameterId::from_static(super::pitch_env::RELEASE_SLOPE_ID);
    pub const PITCH_ENV_LOOP: ParameterId = ParameterId::from_static(super::pitch_env::LOOP_ID);
    pub const PITCH_ENV_LOOP_TIME: ParameterId =
        ParameterId::from_static(super::pitch_env::LOOP_TIME_ID);
    pub const PITCH_ENV_BEAT: ParameterId = ParameterId::from_static(super::pitch_env::BEAT_ID);
    pub const PITCH_ENV_DEST_A: ParameterId = ParameterId::from_static(super::pitch_env::DEST_A_ID);
    pub const PITCH_ENV_DEST_B: ParameterId = ParameterId::from_static(super::pitch_env::DEST_B_ID);
    pub const PITCH_ENV_DEST_C: ParameterId = ParameterId::from_static(super::pitch_env::DEST_C_ID);
    pub const PITCH_ENV_DEST_D: ParameterId = ParameterId::from_static(super::pitch_env::DEST_D_ID);
    pub const PITCH_ENV_DEST_LFO: ParameterId =
        ParameterId::from_static(super::pitch_env::DEST_LFO_ID);

    pub const FILTER_ENV_AMOUNT: ParameterId =
        ParameterId::from_static(super::filter_env::AMOUNT_ID);
    pub const FILTER_ENV_INITIAL: ParameterId =
        ParameterId::from_static(super::filter_env::INITIAL_ID);
    pub const FILTER_ENV_PEAK: ParameterId = ParameterId::from_static(super::filter_env::PEAK_ID);
    pub const FILTER_ENV_SUSTAIN: ParameterId =
        ParameterId::from_static(super::filter_env::SUSTAIN_ID);
    pub const FILTER_ENV_END: ParameterId = ParameterId::from_static(super::filter_env::END_ID);
    pub const FILTER_ENV_ATTACK: ParameterId =
        ParameterId::from_static(super::filter_env::ATTACK_ID);
    pub const FILTER_ENV_DECAY: ParameterId = ParameterId::from_static(super::filter_env::DECAY_ID);
    pub const FILTER_ENV_RELEASE: ParameterId =
        ParameterId::from_static(super::filter_env::RELEASE_ID);
    pub const FILTER_ENV_ATTACK_SLOPE: ParameterId =
        ParameterId::from_static(super::filter_env::ATTACK_SLOPE_ID);
    pub const FILTER_ENV_DECAY_SLOPE: ParameterId =
        ParameterId::from_static(super::filter_env::DECAY_SLOPE_ID);
    pub const FILTER_ENV_RELEASE_SLOPE: ParameterId =
        ParameterId::from_static(super::filter_env::RELEASE_SLOPE_ID);
    pub const FILTER_ENV_LOOP: ParameterId = ParameterId::from_static(super::filter_env::LOOP_ID);
    pub const FILTER_ENV_LOOP_TIME: ParameterId =
        ParameterId::from_static(super::filter_env::LOOP_TIME_ID);
    pub const FILTER_ENV_BEAT: ParameterId = ParameterId::from_static(super::filter_env::BEAT_ID);
    pub const FILTER_FREQ_VEL: ParameterId =
        ParameterId::from_static(super::filter_env::FREQ_VEL_ID);
    pub const FILTER_FREQ_KEY: ParameterId =
        ParameterId::from_static(super::filter_env::FREQ_KEY_ID);

    pub const SHAPER_TYPE: ParameterId =
        ParameterId::from_static(super::filter_shaper::SHAPER_TYPE_ID);
    pub const SHAPER_DRIVE: ParameterId =
        ParameterId::from_static(super::filter_shaper::SHAPER_DRIVE_ID);
    pub const SHAPER_DRY_WET: ParameterId =
        ParameterId::from_static(super::filter_shaper::SHAPER_DRY_WET_ID);
    pub const FILTER_DRIVE: ParameterId =
        ParameterId::from_static(super::filter_shaper::FILTER_DRIVE_ID);

    /// Per-operator attack segment slope (-100..+100%, default 0%). Operators are one-based.
    pub const fn oscillator_attack_slope(operator: u32) -> ParameterId {
        super::osc_env_shape::param_id(operator, 0)
    }
    /// Per-operator decay segment slope (-100..+100%, default 0%). Operators are one-based.
    pub const fn oscillator_decay_slope(operator: u32) -> ParameterId {
        super::osc_env_shape::param_id(operator, 1)
    }
    /// Per-operator release segment slope (-100..+100%, default 0%). Operators are one-based.
    pub const fn oscillator_release_slope(operator: u32) -> ParameterId {
        super::osc_env_shape::param_id(operator, 2)
    }
    /// Per-operator release end level (0..1, default 0.0). Operators are one-based.
    pub const fn oscillator_end(operator: u32) -> ParameterId {
        super::osc_env_shape::param_id(operator, 3)
    }
    /// Per-operator note-pitch envelope loop ratio (0.25..4.0x, default 1.0x). Operators are one-based.
    pub const fn oscillator_loop_note_ratio(operator: u32) -> ParameterId {
        super::osc_env_shape::param_id(operator, 4)
    }

    pub const LFO_RANGE: ParameterId = ParameterId::from_static(super::lfo_ext::RANGE_ID);
    pub const LFO_DEST_FILTER: ParameterId =
        ParameterId::from_static(super::lfo_ext::DEST_FILTER_ID);
    pub const LFO_RATE_KEY: ParameterId = ParameterId::from_static(super::lfo_ext::RATE_KEY_ID);
    pub const LFO_AMOUNT_VEL: ParameterId = ParameterId::from_static(super::lfo_ext::AMOUNT_VEL_ID);
    pub const LFO_ENV_ENABLED: ParameterId =
        ParameterId::from_static(super::lfo_ext::ENV_ENABLED_ID);
    pub const LFO_ENV_INITIAL: ParameterId =
        ParameterId::from_static(super::lfo_ext::ENV_INITIAL_ID);
    pub const LFO_ENV_PEAK: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_PEAK_ID);
    pub const LFO_ENV_SUSTAIN: ParameterId =
        ParameterId::from_static(super::lfo_ext::ENV_SUSTAIN_ID);
    pub const LFO_ENV_END: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_END_ID);
    pub const LFO_ENV_ATTACK: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_ATTACK_ID);
    pub const LFO_ENV_DECAY: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_DECAY_ID);
    pub const LFO_ENV_RELEASE: ParameterId =
        ParameterId::from_static(super::lfo_ext::ENV_RELEASE_ID);
    pub const LFO_ENV_ATTACK_SLOPE: ParameterId =
        ParameterId::from_static(super::lfo_ext::ENV_ATTACK_SLOPE_ID);
    pub const LFO_ENV_DECAY_SLOPE: ParameterId =
        ParameterId::from_static(super::lfo_ext::ENV_DECAY_SLOPE_ID);
    pub const LFO_ENV_RELEASE_SLOPE: ParameterId =
        ParameterId::from_static(super::lfo_ext::ENV_RELEASE_SLOPE_ID);
    pub const LFO_ENV_LOOP: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_LOOP_ID);
    pub const LFO_ENV_LOOP_TIME: ParameterId =
        ParameterId::from_static(super::lfo_ext::ENV_LOOP_TIME_ID);
    pub const LFO_ENV_BEAT: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_BEAT_ID);

    /// Derived eleven-algorithm selector; zero preserves custom legacy routing.
    pub const ALGORITHM: ParameterId = ParameterId::from_static(600);

    /// Derived topology selector. Custom is inferred from the stored routing.
    pub const fn routing_preset() -> ParameterId {
        ParameterId::from_static(61)
    }
}

const ENVELOPE_LABELS: [&str; OPERATORS * ENVELOPE_FIELDS] = [
    "op1 initial",
    "op1 peak",
    "op1 sustain",
    "op1 attack",
    "op1 decay",
    "op1 release",
    "op2 initial",
    "op2 peak",
    "op2 sustain",
    "op2 attack",
    "op2 decay",
    "op2 release",
    "op3 initial",
    "op3 peak",
    "op3 sustain",
    "op3 attack",
    "op3 decay",
    "op3 release",
    "op4 initial",
    "op4 peak",
    "op4 sustain",
    "op4 attack",
    "op4 decay",
    "op4 release",
];

const ROUTING_PRESET_LABELS: [&str; 4] = ["custom", "serial", "parallel", "two pairs"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OperatorRoutingPreset {
    Custom,
    Serial,
    Parallel,
    TwoPairs,
}

impl OperatorRoutingPreset {
    const fn from_choice(choice: u32) -> Option<Self> {
        match choice {
            0 => Some(Self::Custom),
            1 => Some(Self::Serial),
            2 => Some(Self::Parallel),
            3 => Some(Self::TwoPairs),
            _ => None,
        }
    }

    const fn choice(self) -> u32 {
        match self {
            Self::Custom => 0,
            Self::Serial => 1,
            Self::Parallel => 2,
            Self::TwoPairs => 3,
        }
    }

    const fn routing_fields(self) -> Option<[f32; 20]> {
        let mut fields = [0.0; 20];
        match self {
            Self::Custom => None,
            Self::Serial => {
                fields[4] = 0.25; // op2 -> op1
                fields[9] = 0.25; // op3 -> op2
                fields[14] = 0.25; // op4 -> op3
                fields[16] = 1.0; // op1 carrier
                Some(fields)
            }
            Self::Parallel => {
                fields[16] = 0.25;
                fields[17] = 0.25;
                fields[18] = 0.25;
                fields[19] = 0.25;
                Some(fields)
            }
            Self::TwoPairs => {
                fields[4] = 0.25; // op2 -> op1
                fields[14] = 0.25; // op4 -> op3
                fields[16] = 0.5; // op1 carrier
                fields[18] = 0.5; // op3 carrier
                Some(fields)
            }
        }
    }
}

const fn parameters() -> [ParameterDescriptor; PARAMETER_COUNT] {
    let mut result = [crate::fm4::device::PARAMETERS[0]; PARAMETER_COUNT];
    let mut index = 0;
    while index < CORE_FIELDS - OPERATORS {
        result[index] = crate::fm4::device::PARAMETERS[index];
        if index < 12 && index % 3 == 1 && index > 1 {
            result[index].default = ParameterValue::Float(0.0);
        }
        index += 1;
    }
    let mut envelope = 0;
    while envelope < ENVELOPE_LABELS.len() {
        let field = envelope % ENVELOPE_FIELDS;
        let time = field >= 3;
        result[index] = ParameterDescriptor {
            id: ParameterId::from_static((CORE_FIELDS + envelope + 1) as u32),
            label: ENVELOPE_LABELS[envelope],
            kind: ParameterKind::Float {
                min: if field >= 4 { 0.001 } else { 0.0 },
                max: match field {
                    3 => crate::operator_envelope::MAX_ATTACK_SECONDS as f32,
                    4 => crate::operator_envelope::MAX_DECAY_SECONDS as f32,
                    5 => crate::operator_envelope::MAX_RELEASE_SECONDS as f32,
                    _ => 1.0,
                },
                unit: if time { Some("s") } else { None },
            },
            default: ParameterValue::Float(ENVELOPE_DEFAULTS[field]),
            presentation: ParameterPresentation::Linear,
        };
        index += 1;
        envelope += 1;
    }
    let waveforms = [
        "op1 waveform",
        "op2 waveform",
        "op3 waveform",
        "op4 waveform",
    ];
    let mut operator = 0;
    while operator < OPERATORS {
        result[index] = ParameterDescriptor {
            id: ParameterId::from_static((57 + operator) as u32),
            label: waveforms[operator],
            kind: ParameterKind::Choice {
                labels: &harmonics::WAVE_LABELS,
            },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        };
        index += 1;
        operator += 1;
    }
    result[index] = ParameterDescriptor {
        id: ParameterId::from_static(61),
        label: "routing preset",
        kind: ParameterKind::Choice {
            labels: &ROUTING_PRESET_LABELS,
        },
        default: ParameterValue::Choice(1),
        presentation: ParameterPresentation::Linear,
    };
    index += 1;
    let tuning = tuning::descriptors();
    let mut offset = 0;
    while offset < tuning.len() {
        result[index + offset] = tuning[offset];
        offset += 1;
    }
    index += tuning.len();
    let velocity_labels = [
        "op1 amplitude velocity",
        "op2 amplitude velocity",
        "op3 amplitude velocity",
        "op4 amplitude velocity",
    ];
    let mut operator = 0;
    while operator < OPERATORS {
        result[index + operator] = ParameterDescriptor {
            id: ParameterId::from_static(74 + operator as u32),
            label: velocity_labels[operator],
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        };
        operator += 1;
    }
    let feedback_labels = [
        "op1 feedback",
        "op2 feedback",
        "op3 feedback",
        "op4 feedback",
    ];
    operator = 0;
    while operator < OPERATORS {
        result[index + OPERATORS + operator] = ParameterDescriptor {
            id: ParameterId::from_static(78 + operator as u32),
            label: feedback_labels[operator],
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        };
        operator += 1;
    }
    let lfo = lfo::descriptors();
    let mut offset = 0;
    while offset < lfo::COUNT {
        result[STORED_PARAMETER_COUNT
            - companion::COUNT
            - harmonics::COUNT
            - FILTER_PARAMETERS
            - lfo::COUNT
            - enable::COUNT
            + offset] = lfo[offset];
        offset += 1;
    }
    let enabled = enable::descriptors();
    let mut offset = 0;
    while offset < enable::COUNT {
        result[STORED_PARAMETER_COUNT
            - companion::COUNT
            - harmonics::COUNT
            - FILTER_PARAMETERS
            - enable::COUNT
            + offset] = enabled[offset];
        offset += 1;
    }
    let filter = crate::operator_filter::descriptors();
    let mut offset = 0;
    while offset < FILTER_PARAMETERS {
        result[STORED_PARAMETER_COUNT - companion::COUNT - harmonics::COUNT - FILTER_PARAMETERS
            + offset] = filter[offset];
        offset += 1;
    }
    index = STORED_PARAMETER_COUNT - companion::COUNT - harmonics::COUNT;
    let harmonic = harmonics::descriptors();
    let mut extra = 0;
    while extra < harmonics::COUNT {
        result[index] = harmonic[extra];
        index += 1;
        extra += 1;
    }
    let companion = companion::descriptors();
    let mut offset = 0;
    while offset < companion::COUNT {
        result[STORED_PARAMETER_COUNT - companion::COUNT + offset] = companion[offset];
        offset += 1;
    }

    let globals = global::descriptors();
    let mut offset = 0;
    while offset < global::COUNT {
        result[STORED_PARAMETER_COUNT + offset] = globals[offset];
        offset += 1;
    }
    let assignments = modulation::descriptors();
    let mut offset = 0;
    while offset < modulation::COUNT {
        result[STORED_PARAMETER_COUNT + global::COUNT + offset] = assignments[offset];
        offset += 1;
    }
    result[STORED_PARAMETER_COUNT + global::COUNT + modulation::COUNT] = algorithms::DESCRIPTOR;
    let fine = fine::descriptors();
    let mut offset = 0;
    while offset < fine::COUNT {
        result[PARAMETER_COUNT
            - lfo_ext::COUNT
            - osc_env_shape::COUNT
            - filter_shaper::COUNT
            - filter_env::COUNT
            - pitch_env::COUNT
            - pitch_perf::COUNT
            - performance::COUNT
            - keytrack::COUNT
            - fine::COUNT
            + offset] = fine[offset];
        offset += 1;
    }
    let keytrack = keytrack::descriptors();
    let mut offset = 0;
    while offset < keytrack::COUNT {
        result[PARAMETER_COUNT
            - lfo_ext::COUNT
            - osc_env_shape::COUNT
            - filter_shaper::COUNT
            - filter_env::COUNT
            - pitch_env::COUNT
            - pitch_perf::COUNT
            - performance::COUNT
            - keytrack::COUNT
            + offset] = keytrack[offset];
        offset += 1;
    }
    let performance = performance::descriptors();
    let mut offset = 0;
    while offset < performance::COUNT {
        result[PARAMETER_COUNT
            - lfo_ext::COUNT
            - osc_env_shape::COUNT
            - filter_shaper::COUNT
            - filter_env::COUNT
            - pitch_env::COUNT
            - pitch_perf::COUNT
            - performance::COUNT
            + offset] = performance[offset];
        offset += 1;
    }
    let pitch_perf = pitch_perf::descriptors();
    let mut offset = 0;
    while offset < pitch_perf::COUNT {
        result[PARAMETER_COUNT
            - lfo_ext::COUNT
            - osc_env_shape::COUNT
            - filter_shaper::COUNT
            - filter_env::COUNT
            - pitch_env::COUNT
            - pitch_perf::COUNT
            + offset] = pitch_perf[offset];
        offset += 1;
    }
    let pitch_env = pitch_env::descriptors();
    let mut offset = 0;
    while offset < pitch_env::COUNT {
        result[PARAMETER_COUNT
            - lfo_ext::COUNT
            - osc_env_shape::COUNT
            - filter_shaper::COUNT
            - filter_env::COUNT
            - pitch_env::COUNT
            + offset] = pitch_env[offset];
        offset += 1;
    }
    let filter_env = filter_env::descriptors();
    let mut offset = 0;
    while offset < filter_env::COUNT {
        result[PARAMETER_COUNT
            - lfo_ext::COUNT
            - osc_env_shape::COUNT
            - filter_shaper::COUNT
            - filter_env::COUNT
            + offset] = filter_env[offset];
        offset += 1;
    }
    let filter_shaper = filter_shaper::descriptors();
    let mut offset = 0;
    while offset < filter_shaper::COUNT {
        result[PARAMETER_COUNT - lfo_ext::COUNT - osc_env_shape::COUNT - filter_shaper::COUNT
            + offset] = filter_shaper[offset];
        offset += 1;
    }
    let osc_env_shape = osc_env_shape::descriptors();
    let mut offset = 0;
    while offset < osc_env_shape::COUNT {
        result[PARAMETER_COUNT - lfo_ext::COUNT - osc_env_shape::COUNT + offset] =
            osc_env_shape[offset];
        offset += 1;
    }
    let lfo_ext = lfo_ext::descriptors();
    let mut offset = 0;
    while offset < lfo_ext::COUNT {
        result[PARAMETER_COUNT - lfo_ext::COUNT + offset] = lfo_ext[offset];
        offset += 1;
    }
    result
}

static PARAMETERS: [ParameterDescriptor; PARAMETER_COUNT] = parameters();

/// Validated control-side configuration. It owns no runtime voices or assets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OperatorSettings {
    fields: [f32; FIELD_COUNT],
    waveforms: [OperatorWaveform; OPERATORS],
    tuning: tuning::TuningState,
    amplitude_velocity: [f32; OPERATORS],
    feedback: [f32; OPERATORS],
    lfo: lfo::LfoSettings,
    enabled: enable::EnableSettings,
    harmonics: harmonics::Harmonics,
    filter: crate::operator_filter::Settings,
    companion: companion::Settings,
    global: global::Settings,
    modulation: modulation::Settings,
    fine: fine::Settings,
    pitch_keytrack: keytrack::Settings,
    performance: performance::Settings,
    pitch_perf: pitch_perf::Settings,
    pitch_env: pitch_env::Settings,
    filter_env: filter_env::Settings,
    filter_shaper: filter_shaper::Settings,
    osc_env_shape: osc_env_shape::Settings,
    lfo_ext: lfo_ext::Settings,
    pub mod_matrix: mod_matrix::ModMatrix,
}

impl OperatorSettings {
    /// Original Hex defaults.
    pub fn defaults() -> Self {
        let mut fields = [0.0; FIELD_COUNT];
        for descriptor in PARAMETERS.iter().take(FLOAT_PARAMETER_COUNT) {
            if let ParameterValue::Float(value) = descriptor.default {
                fields[descriptor.id.value() as usize - 1] = value;
            }
        }
        fields[12..32].copy_from_slice(&algorithms::CATALOG[0].routing_fields());
        let mut settings = Self {
            fields,
            waveforms: [OperatorWaveform::Sine; OPERATORS],
            tuning: tuning::TuningState::default(),
            amplitude_velocity: [0.0; OPERATORS],
            feedback: [0.0; OPERATORS],
            lfo: lfo::LfoSettings::default(),
            enabled: enable::EnableSettings::default(),
            harmonics: harmonics::Harmonics::default(),
            filter: crate::operator_filter::Settings::default(),
            companion: companion::Settings::default(),
            global: global::Settings::default(),
            modulation: modulation::Settings::default(),
            fine: fine::Settings::default(),
            pitch_keytrack: keytrack::Settings::default(),
            performance: performance::Settings::default(),
            pitch_perf: pitch_perf::Settings::default(),
            pitch_env: pitch_env::Settings::default(),
            filter_env: filter_env::Settings::default(),
            filter_shaper: filter_shaper::Settings::default(),
            osc_env_shape: osc_env_shape::Settings::default(),
            lfo_ext: lfo_ext::Settings::default(),
            mod_matrix: mod_matrix::ModMatrix::default(),
        };
        settings.mod_matrix = mod_matrix::ModMatrix::migrate_from_settings(&settings, false);
        settings
    }

    /// Global voice settings select the mutable harmonic renderer. This
    /// control-side query does not prepare a voice, context or runtime pair.
    pub fn has_global_voice_runtime(&self) -> bool {
        self.global.active
    }

    pub fn from_state(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        if state.type_id() != OPERATOR_TYPE_ID {
            return Err(DeviceContractError::WrongDeviceType);
        }
        if matches!(
            state.state_version(),
            TLV_STATE_VERSION
                | PERFORMANCE_STATE_VERSION
                | PITCH_PERF_STATE_VERSION
                | PITCH_ENV_STATE_VERSION
                | FILTER_ENV_STATE_VERSION
                | FILTER_SHAPER_STATE_VERSION
                | OSC_ENV_SHAPE_STATE_VERSION
                | LFO_EXT_STATE_VERSION
                | MOD_MATRIX_STATE_VERSION
        ) {
            return tlv_codec::decode(state.payload(), state.state_version());
        }
        let expected_len = match state.state_version() {
            LEGACY_STATE_VERSION => LEGACY_PAYLOAD_BYTES,
            WAVEFORM_STATE_VERSION => WAVEFORM_PAYLOAD_BYTES,
            TUNING_STATE_VERSION => TUNING_PAYLOAD_BYTES,
            4 => VELOCITY_PAYLOAD_BYTES,
            FEEDBACK_STATE_VERSION | 6 => FEEDBACK_PAYLOAD_BYTES,
            LFO_STATE_VERSION => LFO_PAYLOAD_BYTES,
            ENABLE_STATE_VERSION => ENABLE_PAYLOAD_BYTES,
            11 => FILTER_PAYLOAD_BYTES,
            HARMONIC_STATE_VERSION | CATALOG_STATE_VERSION => HARMONIC_PAYLOAD_BYTES,
            COMPANION_STATE_VERSION => COMPANION_PAYLOAD_BYTES,
            GLOBAL_STATE_VERSION => MODULATION_PAYLOAD_BYTES,
            FINE_STATE_VERSION => FINE_PAYLOAD_BYTES,
            KEYTRACK_STATE_VERSION => PAYLOAD_BYTES,
            _ => return Err(DeviceContractError::UnsupportedStateVersion),
        };
        if state.payload().len() != expected_len {
            return Err(DeviceContractError::MalformedState);
        }
        let mut fields = [0.0; FIELD_COUNT];
        for (index, bytes) in state.payload()[..LEGACY_PAYLOAD_BYTES]
            .chunks_exact(size_of::<f32>())
            .enumerate()
        {
            let bytes: [u8; 4] = bytes
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?;
            let field = fields
                .get_mut(index)
                .ok_or(DeviceContractError::MalformedState)?;
            *field = f32::from_le_bytes(bytes);
        }
        // Versions 1–5 permitted every stage up to 120s. Validate the old
        // domain before clamping; malformed values must remain errors.
        if state.state_version() < 6 {
            for operator in 0..OPERATORS {
                for (field, max) in [
                    (3, crate::operator_envelope::MAX_ATTACK_SECONDS),
                    (4, crate::operator_envelope::MAX_DECAY_SECONDS),
                    (5, crate::operator_envelope::MAX_RELEASE_SECONDS),
                ] {
                    let value = &mut fields[CORE_FIELDS + operator * ENVELOPE_FIELDS + field];
                    if !value.is_finite() || !(0.0..=120.0).contains(value) {
                        return Err(DeviceContractError::InvalidParameterValue);
                    }
                    *value = value.clamp(if field >= 4 { 0.001 } else { 0.0 }, max as f32);
                }
            }
        }
        let mut waveforms = [OperatorWaveform::Sine; OPERATORS];
        if state.state_version() >= WAVEFORM_STATE_VERSION {
            for (index, bytes) in state.payload()[LEGACY_PAYLOAD_BYTES..WAVEFORM_PAYLOAD_BYTES]
                .chunks_exact(size_of::<u32>())
                .enumerate()
            {
                let bytes: [u8; 4] = bytes
                    .try_into()
                    .map_err(|_| DeviceContractError::MalformedState)?;
                let choice = u32::from_le_bytes(bytes);
                if state.state_version() < CATALOG_STATE_VERSION && choice > 3 {
                    return Err(DeviceContractError::MalformedState);
                }
                waveforms[index] = OperatorWaveform::from_choice(choice)
                    .ok_or(DeviceContractError::MalformedState)?;
            }
        }
        let tuning = if state.state_version() >= TUNING_STATE_VERSION {
            tuning::TuningState::decode(
                &state.payload()[WAVEFORM_PAYLOAD_BYTES..TUNING_PAYLOAD_BYTES],
            )?
        } else {
            tuning::TuningState::default()
        };
        let mut amplitude_velocity = [0.0; OPERATORS];
        if state.state_version() >= 4 {
            for (index, bytes) in state.payload()[TUNING_PAYLOAD_BYTES..VELOCITY_PAYLOAD_BYTES]
                .chunks_exact(size_of::<f32>())
                .enumerate()
            {
                let bytes: [u8; 4] = bytes
                    .try_into()
                    .map_err(|_| DeviceContractError::MalformedState)?;
                amplitude_velocity[index] = f32::from_le_bytes(bytes);
            }
        }
        let mut feedback = [0.0; OPERATORS];
        if state.state_version() >= FEEDBACK_STATE_VERSION {
            for (index, bytes) in state.payload()[VELOCITY_PAYLOAD_BYTES..FEEDBACK_PAYLOAD_BYTES]
                .chunks_exact(size_of::<f32>())
                .enumerate()
            {
                let bytes: [u8; 4] = bytes
                    .try_into()
                    .map_err(|_| DeviceContractError::MalformedState)?;
                feedback[index] = f32::from_le_bytes(bytes);
            }
        }
        let lfo = if state.state_version() >= LFO_STATE_VERSION {
            let decoded = lfo::LfoSettings::decode(
                &state.payload()[FEEDBACK_PAYLOAD_BYTES..LFO_PAYLOAD_BYTES],
            )?;
            if decoded.uses_v25_waveform() {
                return Err(DeviceContractError::MalformedState);
            }
            decoded
        } else {
            lfo::LfoSettings::default()
        };
        let enabled = if state.state_version() >= ENABLE_STATE_VERSION {
            enable::EnableSettings::decode(
                &state.payload()[LFO_PAYLOAD_BYTES..ENABLE_PAYLOAD_BYTES],
            )?
        } else {
            enable::EnableSettings::default()
        };
        let harmonics = if state.state_version() >= HARMONIC_STATE_VERSION {
            harmonics::Harmonics::decode(
                &state.payload()[FILTER_PAYLOAD_BYTES..HARMONIC_PAYLOAD_BYTES],
            )?
        } else {
            harmonics::Harmonics::default()
        };
        let filter = if state.state_version() >= 11 {
            let decoded = crate::operator_filter::Settings::decode(
                &state.payload()[ENABLE_PAYLOAD_BYTES..FILTER_PAYLOAD_BYTES],
            )?;
            if decoded.circuit() != 0 {
                return Err(DeviceContractError::MalformedState);
            }
            decoded
        } else {
            crate::operator_filter::Settings::default()
        };
        let companion = if state.state_version() >= COMPANION_STATE_VERSION {
            let decoded = companion::Settings::decode(
                &state.payload()[HARMONIC_PAYLOAD_BYTES..COMPANION_PAYLOAD_BYTES],
            )?;
            if decoded.has_note_pitch_loop() {
                return Err(DeviceContractError::MalformedState);
            }
            decoded
        } else {
            companion::Settings::default()
        };
        let global = if state.state_version() >= GLOBAL_STATE_VERSION {
            global::Settings::decode(
                &state.payload()[COMPANION_PAYLOAD_BYTES..GLOBAL_PAYLOAD_BYTES],
            )?
        } else {
            global::Settings::legacy()
        };
        let modulation = if state.state_version() >= GLOBAL_STATE_VERSION {
            modulation::Settings::decode(
                &state.payload()[GLOBAL_PAYLOAD_BYTES..MODULATION_PAYLOAD_BYTES],
            )?
        } else {
            modulation::Settings::default()
        };
        let fine = if state.state_version() >= FINE_STATE_VERSION {
            fine::Settings::decode(&state.payload()[MODULATION_PAYLOAD_BYTES..FINE_PAYLOAD_BYTES])?
        } else {
            fine::Settings::default()
        };
        let pitch_keytrack = if state.state_version() >= KEYTRACK_STATE_VERSION {
            keytrack::Settings::decode(&state.payload()[FINE_PAYLOAD_BYTES..])?
        } else {
            keytrack::Settings::from_fixed(tuning.fixed_flags())
        };
        if tuning.fixed_flags() != pitch_keytrack.fixed_flags() {
            return Err(DeviceContractError::MalformedState);
        }
        let mut result = Self {
            mod_matrix: mod_matrix::ModMatrix::default(),
            lfo_ext: lfo_ext::Settings::default(),
            osc_env_shape: osc_env_shape::Settings::default(),
            filter_shaper: filter_shaper::Settings::default(),
            filter_env: filter_env::Settings::default(),
            pitch_env: pitch_env::Settings::default(),
            pitch_perf: pitch_perf::Settings::default(),
            performance: performance::Settings::default(),
            pitch_keytrack,
            fine,
            modulation,
            global,
            companion,
            filter,
            fields,
            waveforms,
            tuning,
            amplitude_velocity,
            feedback,
            lfo,
            enabled,
            harmonics,
        };
        result.mod_matrix = mod_matrix::ModMatrix::migrate_from_settings(&result, false);
        result.kernel_parts()?;
        Ok(result)
    }

    pub fn to_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        self.kernel_parts()?;
        let mut synced = *self;
        synced.mod_matrix = mod_matrix::ModMatrix::migrate_from_settings(
            self,
            self.mod_matrix.quality_upgraded_from_legacy,
        );
        let payload = tlv_codec::encode(&synced)?;
        NativeDeviceState::new(OPERATOR_TYPE_ID, OPERATOR_STATE_VERSION, payload)
    }

    /// Encode the historical v17 flat positional layout (used for lossless
    /// migration fixtures and compatibility checks).
    #[cfg(test)]
    pub(crate) fn to_v17_state(self) -> Result<NativeDeviceState, DeviceContractError> {
        self.kernel_parts()?;
        let mut payload = Vec::new();
        payload
            .try_reserve_exact(PAYLOAD_BYTES)
            .map_err(|_| DeviceContractError::RuntimeAllocation)?;
        for field in self.fields {
            payload.extend_from_slice(&field.to_le_bytes());
        }
        for waveform in self.waveforms {
            payload.extend_from_slice(&waveform.choice().to_le_bytes());
        }
        self.tuning.append(&mut payload);
        for amount in self.amplitude_velocity {
            payload.extend_from_slice(&amount.to_le_bytes());
        }
        for amount in self.feedback {
            payload.extend_from_slice(&amount.to_le_bytes());
        }
        self.lfo.append(&mut payload);
        self.enabled.append(&mut payload);
        self.filter.append(&mut payload);
        self.harmonics.append(&mut payload);
        self.companion.append(&mut payload);
        self.global.append(&mut payload);
        self.modulation.append(&mut payload);
        self.fine.append(&mut payload);
        self.pitch_keytrack.append(&mut payload);
        NativeDeviceState::new(OPERATOR_TYPE_ID, KEYTRACK_STATE_VERSION, payload)
    }

    /// Canonical fixed-layout base prefix (fields + waveforms + tuning + velocity +
    /// feedback + lfo + enabled) used for runtime retarget compatibility checks.
    ///
    /// Called during real-time analytic-to-mutable handoff, so this writes directly
    /// into the stack buffer with zero heap allocation.
    pub(super) fn encode_base_prefix(&self) -> [u8; ENABLE_PAYLOAD_BYTES] {
        let mut bytes = [0_u8; ENABLE_PAYLOAD_BYTES];
        let mut cursor = 0;
        for field in self.fields {
            bytes[cursor..cursor + 4].copy_from_slice(&field.to_le_bytes());
            cursor += 4;
        }
        for waveform in self.waveforms {
            bytes[cursor..cursor + 4].copy_from_slice(&waveform.choice().to_le_bytes());
            cursor += 4;
        }
        self.tuning
            .write_into(&mut bytes[cursor..cursor + tuning::BYTES]);
        cursor += tuning::BYTES;
        for amount in self.amplitude_velocity {
            bytes[cursor..cursor + 4].copy_from_slice(&amount.to_le_bytes());
            cursor += 4;
        }
        for amount in self.feedback {
            bytes[cursor..cursor + 4].copy_from_slice(&amount.to_le_bytes());
            cursor += 4;
        }
        self.lfo.write_into(&mut bytes[cursor..cursor + lfo::BYTES]);
        cursor += lfo::BYTES;
        self.enabled
            .write_into(&mut bytes[cursor..cursor + enable::BYTES]);
        cursor += enable::BYTES;
        debug_assert_eq!(cursor, ENABLE_PAYLOAD_BYTES);
        bytes
    }

    // Control preparation still runs the canonical encoder and preserves its
    // error ordering. Reuse only the exact validated type/version/byte owner;
    // migration or normalization must retain the newly encoded allocation.
    fn prepared_authored_state(
        &self,
        input: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let canonical = self.to_state()?;
        Ok(if input == &canonical {
            input.clone()
        } else {
            canonical
        })
    }

    /// Decode validated original oscillator, graph and envelope laws on control.
    pub fn kernel_parts(
        &self,
    ) -> Result<
        (
            [Oscillator; OPERATORS],
            Routing,
            [OperatorEnvelope; OPERATORS],
        ),
        DeviceContractError,
    > {
        self.tuning.modes()?;
        if self.tuning.fixed_flags() != self.pitch_keytrack.fixed_flags() {
            return Err(DeviceContractError::MalformedState);
        }
        self.lfo.validate()?;
        self.filter.validate()?;
        self.companion.validate()?;
        self.global.validate()?;
        self.modulation.validate()?;
        self.performance.validate()?;
        self.pitch_perf.validate()?;
        self.pitch_env.validate()?;
        self.filter_env.validate()?;
        self.filter_shaper.validate()?;
        self.osc_env_shape.validate()?;
        self.lfo_ext.validate()?;
        for descriptor in PARAMETERS.iter().take(FLOAT_PARAMETER_COUNT) {
            descriptor.validate(ParameterValue::Float(
                self.fields[descriptor.id.value() as usize - 1],
            ))?;
        }
        for (index, amount) in self.amplitude_velocity.iter().enumerate() {
            PARAMETERS
                .iter()
                .find(|descriptor| descriptor.id == parameter::amplitude_velocity(index as u32 + 1))
                .ok_or(DeviceContractError::UnknownParameter)?
                .validate(ParameterValue::Float(*amount))?;
        }
        for (index, amount) in self.feedback.iter().enumerate() {
            PARAMETERS
                .iter()
                .find(|descriptor| descriptor.id == parameter::feedback(index as u32 + 1))
                .ok_or(DeviceContractError::UnknownParameter)?
                .validate(ParameterValue::Float(*amount))?;
        }
        if (0..OPERATORS).any(|operator| self.fields[12 + operator * OPERATORS + operator] != 0.0) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let oscillators = std::array::from_fn(|operator| {
            let offset = operator * 3;
            Oscillator::new(
                f64::from(self.fields[offset]),
                if self.enabled.flags()[operator] {
                    f64::from(self.fields[offset + 1])
                } else {
                    0.0
                },
                f64::from(self.fields[offset + 2]),
            )
            .map_err(|_| DeviceContractError::InvalidParameterValue)
        });
        let [a, b, c, d] = oscillators;
        let routing = Routing::new(
            std::array::from_fn(|source| {
                std::array::from_fn(|target| {
                    f64::from(self.fields[12 + source * OPERATORS + target])
                })
            }),
            std::array::from_fn(|operator| f64::from(self.fields[28 + operator])),
        )
        .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let envelopes = std::array::from_fn(|operator| {
            let offset = CORE_FIELDS + operator * ENVELOPE_FIELDS;
            OperatorEnvelope::new(
                f64::from(self.fields[offset]),
                f64::from(self.fields[offset + 1]),
                f64::from(self.fields[offset + 2]),
                f64::from(self.fields[offset + 3]),
                f64::from(self.fields[offset + 4]),
                f64::from(self.fields[offset + 5]),
            )
            .map_err(|_| DeviceContractError::InvalidParameterValue)
        });
        let [ea, eb, ec, ed] = envelopes;
        Ok(([a?, b?, c?, d?], routing, [ea?, eb?, ec?, ed?]))
    }

    fn routing_preset(&self) -> OperatorRoutingPreset {
        for preset in [
            OperatorRoutingPreset::Serial,
            OperatorRoutingPreset::Parallel,
            OperatorRoutingPreset::TwoPairs,
        ] {
            if let Some(expected) = preset.routing_fields()
                && self.fields[12..32] == expected
            {
                return preset;
            }
        }
        OperatorRoutingPreset::Custom
    }

    fn apply_routing_preset(&mut self, preset: OperatorRoutingPreset) {
        if let Some(fields) = preset.routing_fields() {
            self.fields[12..32].copy_from_slice(&fields);
        }
    }

    fn amplitude_velocity_index(parameter: ParameterId) -> Option<usize> {
        let index = parameter.value().checked_sub(74)? as usize;
        (index < OPERATORS).then_some(index)
    }

    fn feedback_index(parameter: ParameterId) -> Option<usize> {
        let index = parameter.value().checked_sub(78)? as usize;
        (index < FEEDBACK_COUNT).then_some(index)
    }

    fn feedback_enabled(&self, operator: usize) -> bool {
        operator < OPERATORS
            && (0..OPERATORS).all(|source| {
                source == operator || self.fields[12 + source * OPERATORS + operator] == 0.0
            })
    }

    fn effective_feedback(&self) -> [f32; OPERATORS] {
        std::array::from_fn(|operator| {
            if self.feedback_enabled(operator) {
                self.feedback[operator]
            } else {
                0.0
            }
        })
    }

    /// Standalone control preparation only; no native sampler/registry admission.
    pub fn prepare_configuration(
        &self,
        sample_rate: u32,
    ) -> Result<PreparedOperatorConfiguration, DeviceContractError> {
        let (oscillators, routing, envelopes) = self.kernel_parts()?;
        let fixed_anchors = self.tuning.fixed_anchors()?;
        PreparedOperatorConfiguration::new_with_tuning_and_amplitude_velocity(
            sample_rate,
            oscillators,
            routing,
            envelopes,
            self.waveforms,
            self.tuning.modes()?,
            self.amplitude_velocity,
        )
        .and_then(|configuration| {
            configuration.with_note_modifiers(
                std::array::from_fn(|i| self.companion.float(i, 4) as f32),
                std::array::from_fn(|i| self.companion.float(i, 1) as f32),
                std::array::from_fn(|i| self.companion.words[i][2] != 0),
            )
        })
        .and_then(|configuration| configuration.with_fine_offsets(self.fine.values()))
        .and_then(|configuration| {
            configuration.with_pitch_keytrack(self.pitch_keytrack.values(), fixed_anchors)
        })
        .map_err(|_| DeviceContractError::InvalidParameterValue)
    }

    /// Standalone control preparation only. Free-run and loops require native runtime clocks.
    pub fn prepare_note(
        &self,
        sample_rate: u32,
        pitch: u8,
        velocity: u8,
    ) -> Result<PreparedOperatorFm4, DeviceContractError> {
        if !self.companion.standalone_supported() {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        let configuration = self.prepare_configuration(sample_rate)?;
        let envelopes = self.companion.envelopes(&self.fields, velocity)?;
        configuration
            .standalone_note(pitch, velocity, envelopes)
            .map_err(|_| DeviceContractError::InvalidParameterValue)
    }
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) struct FilterVoiceSeed {
    note: PreparedOperatorNote,
    age: u64,
    gate: Option<u64>,
    previous: [f64; 4],
    id: u64,
}

/// Generic Operator control metadata and shared analytic instrument definition.
#[derive(Clone, Copy, Debug, Default)]
pub struct OperatorMetadata;
pub static OPERATOR_METADATA: OperatorMetadata = OperatorMetadata;

impl NativeDeviceMetadata for OperatorMetadata {
    fn type_id(&self) -> DeviceTypeId {
        OPERATOR_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("vector")
    }
    fn state_version(&self) -> u32 {
        OPERATOR_STATE_VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &PARAMETERS
    }
    fn static_descriptors_for_state(
        &self,
        _: &hex_lattice_contract::NativeDeviceState,
    ) -> Result<
        Option<&'static [hex_lattice_contract::ParameterDescriptor]>,
        hex_lattice_contract::DeviceContractError,
    > {
        Ok(Some(self.descriptors()))
    }
    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::STEREO_INSTRUMENT_PORTS
    }
    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<Option<hex_lattice_contract::ParameterSemantics>, DeviceContractError> {
        OperatorSettings::from_state(state)?;
        Ok(automation::parameter_semantics(parameter))
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        OperatorSettings::defaults().to_state()
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        decode_migrated_settings(state)?.to_state()
    }
    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        read_parameter_from_settings(&OperatorSettings::from_state(state)?, parameter)
    }
    fn parameter_enabled(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        let settings = OperatorSettings::from_state(state)?;
        if !settings.global.active
            && ((601..=607).contains(&parameter.value())
                || (620..=639).contains(&parameter.value()))
        {
            return Ok(false);
        }
        if let Some(index) = OperatorSettings::feedback_index(parameter) {
            return Ok(settings.feedback_enabled(index));
        }
        let descriptor = PARAMETERS
            .iter()
            .find(|descriptor| descriptor.id == parameter)
            .ok_or(DeviceContractError::UnknownParameter)?;
        descriptor.validate(read_parameter_from_settings(&settings, parameter)?)?;
        Ok(true)
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let descriptor = PARAMETERS
            .iter()
            .find(|descriptor| descriptor.id == parameter)
            .ok_or(DeviceContractError::UnknownParameter)?;
        descriptor.validate(value)?;
        let mut settings = OperatorSettings::from_state(state)?;
        apply_parameter_to_settings(&mut settings, parameter, value)?;
        settings.to_state()
    }
    fn patch_parameters(
        &self,
        state: &NativeDeviceState,
        snapshot: &hex_lattice_contract::DeviceParameterSnapshot,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut settings = decode_migrated_settings(state)?;
        // Validate every entry and access rule before mutating settings so any
        // error rejects atomically without partially transforming state.
        for &(parameter, value) in snapshot.entries() {
            let descriptor = PARAMETERS
                .iter()
                .find(|descriptor| descriptor.id == parameter)
                .ok_or(DeviceContractError::UnknownParameter)?;
            descriptor.validate(value)?;
            if automation::parameter_semantics(parameter).is_some_and(|semantics| {
                semantics.access == hex_lattice_contract::ParameterAccess::ReadOnly
            }) {
                return Err(DeviceContractError::InvalidParameterValue);
            }
        }
        for &(parameter, value) in snapshot.entries() {
            apply_parameter_to_settings(&mut settings, parameter, value)?;
        }
        settings.to_state()?.with_host_metadata_from(state)
    }
}

fn decode_migrated_settings(
    state: &NativeDeviceState,
) -> Result<OperatorSettings, DeviceContractError> {
    let mut settings = OperatorSettings::from_state(state)?;
    if state.state_version() < MOD_MATRIX_STATE_VERSION {
        let legacy_quality_disabled = !settings.global.interpolation || !settings.global.antialias;
        settings.global.interpolation = true;
        settings.global.antialias = true;
        settings.mod_matrix =
            mod_matrix::ModMatrix::migrate_from_settings(&settings, legacy_quality_disabled);
    }
    Ok(settings)
}

fn read_parameter_from_settings(
    settings: &OperatorSettings,
    parameter: ParameterId,
) -> Result<ParameterValue, DeviceContractError> {
    if let Some(value) = settings.lfo_ext.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.osc_env_shape.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.filter_shaper.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.filter_env.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.pitch_env.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.pitch_perf.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.performance.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.pitch_keytrack.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.fine.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.modulation.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.global.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.companion.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.filter.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.harmonics.read(parameter, settings.waveforms)? {
        return Ok(value);
    }
    if let Some(value) = settings.enabled.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.lfo.read(parameter) {
        return Ok(value);
    }
    if let Some(value) = settings.tuning.read(parameter) {
        return Ok(value);
    }
    if parameter == parameter::ALGORITHM {
        return Ok(ParameterValue::Choice(algorithms::choice(
            &settings.fields[12..32],
        )));
    }
    if parameter == parameter::routing_preset() {
        return Ok(ParameterValue::Choice(settings.routing_preset().choice()));
    }
    if let Some(index) = OperatorSettings::amplitude_velocity_index(parameter) {
        return settings
            .amplitude_velocity
            .get(index)
            .copied()
            .map(ParameterValue::Float)
            .ok_or(DeviceContractError::UnknownParameter);
    }
    if let Some(index) = OperatorSettings::feedback_index(parameter) {
        return settings
            .feedback
            .get(index)
            .copied()
            .map(ParameterValue::Float)
            .ok_or(DeviceContractError::UnknownParameter);
    }
    if let Some(index) = waveform_index(parameter) {
        return settings
            .waveforms
            .get(index)
            .copied()
            .map(|waveform| {
                ParameterValue::Choice(if settings.harmonics.custom[index] {
                    4
                } else {
                    waveform.choice()
                })
            })
            .ok_or(DeviceContractError::UnknownParameter);
    }
    settings
        .fields
        .get(parameter_index(parameter)?)
        .copied()
        .map(ParameterValue::Float)
        .ok_or(DeviceContractError::UnknownParameter)
}

fn apply_parameter_to_settings(
    settings: &mut OperatorSettings,
    parameter: ParameterId,
    value: ParameterValue,
) -> Result<(), DeviceContractError> {
    if settings.lfo_ext.patch(parameter, value)? {
        if parameter == parameter::LFO_RANGE {
            settings.lfo.set_sync(settings.lfo_ext.is_sync());
        }
        settings.global.active = true;
        return Ok(());
    }
    if settings.osc_env_shape.patch(parameter, value)? {
        settings.global.active = true;
        return Ok(());
    }
    if settings.filter_shaper.patch(parameter, value)? {
        settings.global.active = true;
        return Ok(());
    }
    if settings.filter_env.patch(parameter, value)? {
        settings.global.active = true;
        return Ok(());
    }
    if settings.pitch_env.patch(parameter, value)? {
        settings.global.active = true;
        return Ok(());
    }
    if settings.pitch_perf.patch(parameter, value)? {
        settings.global.active = true;
        return Ok(());
    }
    if settings.performance.patch(parameter, value)? {
        settings.global.active = true;
        return Ok(());
    }
    if settings.pitch_keytrack.patch(parameter, value)? {
        settings
            .tuning
            .set_fixed_flags(settings.pitch_keytrack.fixed_flags());
        return Ok(());
    }
    if settings.fine.patch(parameter, value)? {
        return Ok(());
    }
    if settings.modulation.patch(parameter, value)? {
        settings.global.active = true;
        return Ok(());
    }
    if settings.global.patch(parameter, value)? {
        return Ok(());
    }
    if settings.companion.patch(parameter, value) {
        return Ok(());
    }
    if settings.filter.patch(parameter, value)? {
        if settings.filter.circuit() != 0 {
            settings.global.active = true;
        }
        return Ok(());
    }
    if settings
        .harmonics
        .patch(parameter, value, settings.waveforms)?
    {
        return Ok(());
    }
    if settings.enabled.patch(parameter, value)? {
        return Ok(());
    }
    if settings.lfo.patch(parameter, value) {
        if parameter == parameter::LFO_SYNC {
            if settings.lfo.sync() {
                settings.lfo_ext.set_range(2);
            } else if settings.lfo_ext.is_sync() {
                settings.lfo_ext.set_range(0);
            }
        }
        if settings.lfo.uses_v25_waveform() {
            settings.global.active = true;
        }
        return Ok(());
    }
    if let Some(index) = OperatorSettings::feedback_index(parameter) {
        let ParameterValue::Float(amount) = value else {
            return Err(DeviceContractError::InvalidParameterValue);
        };
        let field = settings
            .feedback
            .get_mut(index)
            .ok_or(DeviceContractError::UnknownParameter)?;
        *field = amount;
        return Ok(());
    }
    if settings.tuning.patch(parameter, value)? {
        for operator in 1..=OPERATORS as u32 {
            if parameter == parameter::fixed(operator) {
                let fixed = settings.tuning.fixed_flags()[operator as usize - 1];
                settings.pitch_keytrack.patch(
                    parameter::pitch_keytrack(operator),
                    ParameterValue::Float(if fixed { 0.0 } else { 100.0 }),
                )?;
            }
        }
        return Ok(());
    }
    if parameter == parameter::ALGORITHM {
        let ParameterValue::Choice(choice) = value else {
            return Err(DeviceContractError::InvalidParameterValue);
        };
        if let Some(algorithm) = algorithms::from_choice(choice)? {
            settings.global.active = true;
            settings.fields[12..32].copy_from_slice(&algorithm.routing_fields());
        }
        return Ok(());
    }
    if parameter == parameter::routing_preset() {
        let ParameterValue::Choice(choice) = value else {
            return Err(DeviceContractError::InvalidParameterValue);
        };
        let preset = OperatorRoutingPreset::from_choice(choice)
            .ok_or(DeviceContractError::InvalidParameterValue)?;
        settings.apply_routing_preset(preset);
        return Ok(());
    }
    if let Some(index) = OperatorSettings::amplitude_velocity_index(parameter) {
        let ParameterValue::Float(amount) = value else {
            return Err(DeviceContractError::InvalidParameterValue);
        };
        let field = settings
            .amplitude_velocity
            .get_mut(index)
            .ok_or(DeviceContractError::UnknownParameter)?;
        *field = amount;
        return Ok(());
    }
    if let Some(index) = waveform_index(parameter) {
        let ParameterValue::Choice(value) = value else {
            return Err(DeviceContractError::InvalidParameterValue);
        };
        if value == 4 {
            if !settings.harmonics.authored[index] {
                settings.harmonics.seed(index, settings.waveforms[index])?;
            }
            settings.harmonics.custom[index] = true;
            settings.harmonics.authored[index] = true;
        } else {
            settings.waveforms[index] = OperatorWaveform::from_choice(value)
                .ok_or(DeviceContractError::InvalidParameterValue)?;
            settings.harmonics.custom[index] = false;
        }
        return Ok(());
    }
    let ParameterValue::Float(value) = value else {
        return Err(DeviceContractError::InvalidParameterValue);
    };
    let field = settings
        .fields
        .get_mut(parameter_index(parameter)?)
        .ok_or(DeviceContractError::UnknownParameter)?;
    *field = value;
    Ok(())
}

impl NativeInstrumentDefinition for OperatorMetadata {
    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        let sample_rate = context.sample_rate;
        let tuning = context.tuning;
        let settings = OperatorSettings::from_state(state)?;
        let configuration = settings.prepare_configuration(sample_rate)?;
        let authored_state = settings.prepared_authored_state(state)?;
        let effective_levels = *configuration
            .feedback_parameters([0.0; OPERATORS])
            .map_err(|_| DeviceContractError::InvalidParameterValue)?
            .oscillator_levels();
        let continuation_format =
            hex_lattice::AnalyticContinuationFormat::new(OPERATOR_TYPE_ID, 2)?;
        // The shared table is initialized on the control side before any
        // callback can borrow it for note sampling.
        let sine_table = crate::shared_sine_table();
        Ok(Box::new(PreparedOperatorInstrument {
            configuration: configuration.clone(),
            authored_state,
            effective_levels,
            continuation_format,
            sine_table,
            harmonic_runtime: harmonic_runtime::Factory::new_with_tuning(
                settings,
                configuration.clone(),
                sine_table,
                sample_rate,
                (!tuning.is_neutral()).then_some(*tuning),
            )?,
        }))
    }
}

struct PreparedOperatorInstrument {
    configuration: PreparedOperatorConfiguration,
    authored_state: NativeDeviceState,
    effective_levels: [f64; OPERATORS],
    continuation_format: hex_lattice::AnalyticContinuationFormat,
    sine_table: &'static SineTable,
    harmonic_runtime: harmonic_runtime::Factory,
}

impl PreparedNativeInstrument for PreparedOperatorInstrument {
    fn prefers_mutable_continuation(&self) -> bool {
        self.harmonic_runtime.tuning.is_some()
            || !self.harmonic_runtime.settings.performance.is_neutral()
            || !self.harmonic_runtime.settings.pitch_perf.is_neutral()
            || self.harmonic_runtime.settings.pitch_env.enabled()
            || !self.harmonic_runtime.settings.filter_env.is_neutral()
            || !self.harmonic_runtime.settings.filter_shaper.is_neutral()
            || !self.harmonic_runtime.settings.osc_env_shape.is_neutral()
            || !self.harmonic_runtime.settings.lfo_ext.is_neutral()
            || self.harmonic_runtime.settings.lfo.uses_v25_waveform()
            || self.harmonic_runtime.settings.filter.circuit() != 0
            || self.harmonic_runtime.settings.fine.values() != [0.0; OPERATORS]
            || self
                .harmonic_runtime
                .settings
                .pitch_keytrack
                .values()
                .iter()
                .any(|v| *v != 0.0 && *v != 100.0)
            || self
                .harmonic_runtime
                .settings
                .harmonics
                .custom
                .iter()
                .any(|v| *v)
            || self.harmonic_runtime.settings.companion.requires_runtime()
            || self.harmonic_runtime.settings.global.active
    }
    fn prepare_mutable_continuation_runtime(
        &self,
    ) -> Result<Option<Box<dyn hex_lattice::PreparedMutableInstrumentRuntime>>, DeviceContractError>
    {
        Ok(Some(Box::new(self.harmonic_runtime.clone())))
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }

    fn validate_event_note(&self, pitch: u8, velocity: u8) -> Result<(), DeviceContractError> {
        let tuning = self.harmonic_runtime.tuning.as_ref();
        if self.harmonic_runtime.settings.lfo.active() {
            self.configuration
                .prepare_lfo_note_with_tuning(pitch, velocity, tuning)
        } else {
            self.configuration
                .prepare_note_with_tuning(pitch, velocity, tuning)
        }
        .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        Ok(())
    }

    fn prepare_note(&self, _: u8, _: u8) -> Result<PreparedAnalyticNote, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }

    fn prepare_shared_analytic_context(
        &self,
    ) -> Result<Option<Box<dyn PreparedSharedAnalyticContext>>, DeviceContractError> {
        if self.prefers_mutable_continuation()
            || self.harmonic_runtime.settings.lfo.active()
            || self.harmonic_runtime.settings.effective_feedback() != [0.0; OPERATORS]
            || self.harmonic_runtime.settings.filter.armed
        {
            // Mutable execution (feedback, LFO, filter, harmonics, global,
            // companion, tuning, or parameter automation/modulation) routes
            // through the single unified `harmonic_runtime::Factory`.
            return Ok(None);
        }
        Ok(Some(Box::new(PreparedOperatorContext {
            companion: self.harmonic_runtime.settings.companion,
            configuration: self.configuration.clone(),
            authored_state: self.authored_state.clone(),
            effective_levels: self.effective_levels,
            continuation_format: self.continuation_format,
            sine_table: self.sine_table,
        })))
    }

    fn prepare_mutable_runtime(
        &self,
    ) -> Result<Option<Box<dyn hex_lattice::PreparedMutableInstrumentRuntime>>, DeviceContractError>
    {
        if self.prefers_mutable_continuation()
            || self.harmonic_runtime.settings.lfo.active()
            || self.harmonic_runtime.settings.effective_feedback() != [0.0; OPERATORS]
            || self.harmonic_runtime.settings.filter.armed
        {
            return self.prepare_mutable_continuation_runtime();
        }
        Ok(None)
    }
}

pub(super) struct PreparedOperatorContext {
    companion: companion::Settings,
    configuration: PreparedOperatorConfiguration,
    authored_state: NativeDeviceState,
    effective_levels: [f64; OPERATORS],
    continuation_format: hex_lattice::AnalyticContinuationFormat,
    sine_table: &'static SineTable,
}

impl PreparedSharedAnalyticContext for PreparedOperatorContext {
    fn analytic_continuation(&self) -> Option<&dyn hex_lattice::PreparedAnalyticContinuation> {
        Some(self)
    }

    fn import_identity(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn declared_context_bytes(&self) -> usize {
        // Charge the canonical payload even while the control factory shares
        // its Arc. The allocation includes the two reference-count words.
        size_of::<Self>() + self.authored_state.payload().len() + 2 * size_of::<usize>()
    }

    fn prepare_note(
        &self,
        pitch: u8,
        velocity: u8,
    ) -> Result<PreparedSharedAnalyticNote, DeviceContractError> {
        let note = self
            .configuration
            .prepare_note(pitch, velocity)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        Ok(PreparedSharedAnalyticNote::new(
            note.into_shared_payload(),
            self.configuration.release_frames(),
        ))
    }

    fn sample(
        &self,
        note: &PreparedSharedAnalyticNote,
        age_frames: u64,
        gate_frames: u64,
        _resources: &dyn hex_lattice::DeviceResources,
    ) -> StereoFrame {
        if note.release_frames() != self.configuration.release_frames() {
            return [0.0; 2];
        }
        let Some(note) = PreparedOperatorNote::from_shared_payload(note.payload()) else {
            return [0.0; 2];
        };
        if !self.configuration.note_matches_configuration(&note) {
            return [0.0; 2];
        }
        let sample = self
            .configuration
            .sample(self.sine_table, &note, age_frames, gate_frames);
        [sample, sample]
    }
}

fn parameter_index(parameter: ParameterId) -> Result<usize, DeviceContractError> {
    if !PARAMETERS
        .iter()
        .take(FLOAT_PARAMETER_COUNT)
        .any(|descriptor| descriptor.id == parameter)
    {
        return Err(DeviceContractError::UnknownParameter);
    }
    usize::try_from(parameter.value())
        .ok()
        .and_then(|id| id.checked_sub(1))
        .ok_or(DeviceContractError::UnknownParameter)
}

fn waveform_index(parameter: ParameterId) -> Option<usize> {
    let index = parameter.value().checked_sub(57)? as usize;
    (index < OPERATORS).then_some(index)
}

#[cfg(test)]
mod canonical_reuse_tests;
#[cfg(test)]
mod capture_proof;
#[cfg(test)]
mod fixed_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod filter_runtime_tests;
