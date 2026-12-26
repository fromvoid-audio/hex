//! Static parameter descriptor table, routing presets, and index helpers for Operator.
use super::{
    CORE_FIELDS, ENVELOPE_FIELDS, FEEDBACK_COUNT, FLOAT_PARAMETER_COUNT,
    VELOCITY_SENSITIVITY_COUNT, WAVEFORM_COUNT, algorithms, companion, enable, filter_env,
    filter_shaper, fine, global, harmonics, keytrack, lfo, lfo_ext, modulation, osc_env_shape,
    performance, pitch_env, pitch_perf, tuning,
};
use crate::fm::OPERATORS;
use hex_lattice_contract::{
    DeviceContractError, ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation,
    ParameterValue,
};

const FILTER_PARAMETERS: usize = crate::operator_filter::COUNT - 1;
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
pub(super) const PARAMETER_COUNT: usize = STORED_PARAMETER_COUNT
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
const ENVELOPE_DEFAULTS: [f32; ENVELOPE_FIELDS] = [0.0, 1.0, 0.7, 0.005, 0.1, 0.1];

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

pub(super) const ROUTING_PRESET_LABELS: [&str; 4] = ["custom", "serial", "parallel", "two pairs"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OperatorRoutingPreset {
    Custom,
    Serial,
    Parallel,
    TwoPairs,
}

impl OperatorRoutingPreset {
    pub(super) const fn from_choice(choice: u32) -> Option<Self> {
        match choice {
            0 => Some(Self::Custom),
            1 => Some(Self::Serial),
            2 => Some(Self::Parallel),
            3 => Some(Self::TwoPairs),
            _ => None,
        }
    }

    pub(super) const fn choice(self) -> u32 {
        match self {
            Self::Custom => 0,
            Self::Serial => 1,
            Self::Parallel => 2,
            Self::TwoPairs => 3,
        }
    }

    pub(super) const fn routing_fields(self) -> Option<[f32; 20]> {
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
    let mut result = [super::core_parameters::PARAMETERS[0]; PARAMETER_COUNT];
    let mut index = 0;
    while index < CORE_FIELDS - OPERATORS {
        result[index] = super::core_parameters::PARAMETERS[index];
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
            label: hex_lattice_contract::ParameterLabel::from_static(ENVELOPE_LABELS[envelope]),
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
            label: hex_lattice_contract::ParameterLabel::from_static(waveforms[operator]),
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
        label: hex_lattice_contract::ParameterLabel::from_static("routing preset"),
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
            label: hex_lattice_contract::ParameterLabel::from_static(velocity_labels[operator]),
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
            label: hex_lattice_contract::ParameterLabel::from_static(feedback_labels[operator]),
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

pub(super) static PARAMETERS: [ParameterDescriptor; PARAMETER_COUNT] = parameters();

pub(super) fn parameter_index(parameter: ParameterId) -> Result<usize, DeviceContractError> {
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

pub(super) fn waveform_index(parameter: ParameterId) -> Option<usize> {
    let index = parameter.value().checked_sub(57)? as usize;
    (index < OPERATORS).then_some(index)
}
