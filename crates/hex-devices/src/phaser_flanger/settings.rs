use hex_lattice_contract::{
    DeviceContractError, NativeDeviceState, ParameterDescriptor, ParameterId, ParameterKind,
    ParameterModulation, ParameterNormalization, ParameterPresentation, ParameterSemantics,
    ParameterSmoothing, ParameterValue,
};

use super::{
    LFO_SHAPES, MODES, NOTCH_CHOICES, PHASER_FLANGER_STATE_VERSION, PHASER_FLANGER_TYPE_ID,
    STATE_BYTES, STATE_WORDS, parameter,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Settings {
    pub(super) mode: u32,
    pub(super) notches: u32,
    pub(super) center_freq_hz: f32,
    pub(super) delay_ms: f32,
    pub(super) feedback: f32,
    pub(super) lfo_rate_hz: f32,
    pub(super) lfo_amount: f32,
    pub(super) lfo_shape: u32,
    pub(super) lfo_phase_deg: f32,
    pub(super) dry_wet: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: 0,
            notches: 2, // 6 stages
            center_freq_hz: 800.0,
            delay_ms: 2.5,
            feedback: 0.35,
            lfo_rate_hz: 0.5,
            lfo_amount: 0.5,
            lfo_shape: 0,
            lfo_phase_deg: 90.0,
            dry_wet: 0.5,
        }
    }
}

const SCALAR_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const LOG_SEMANTICS: ParameterSemantics = ParameterSemantics {
    normalization: ParameterNormalization::PositiveLogarithmic,
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const CHOICE_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    ..crate::parameter_binding::CHOICE_ENVELOPE
};

const fn float_desc(
    id: ParameterId,
    label: &'static str,
    min: f32,
    max: f32,
    default: f32,
    unit: Option<&'static str>,
    presentation: ParameterPresentation,
) -> ParameterDescriptor {
    ParameterDescriptor {
        id,
        label: hex_lattice_contract::ParameterLabel::from_static(label),
        kind: ParameterKind::Float { min, max, unit },
        default: ParameterValue::Float(default),
        presentation,
    }
}

pub(super) const BINDINGS: [crate::parameter_binding::Binding<Settings>; STATE_WORDS] = [
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::MODE,
            label: hex_lattice_contract::ParameterLabel::from_static("mode"),
            kind: ParameterKind::Choice { labels: MODES },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        CHOICE_SEMANTICS,
        |s| s.mode,
        |s, v| {
            if (v as usize) < MODES.len() {
                s.mode = v;
                Ok(())
            } else {
                Err(DeviceContractError::InvalidParameterValue)
            }
        },
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::NOTCHES,
            label: hex_lattice_contract::ParameterLabel::from_static("notches"),
            kind: ParameterKind::Choice {
                labels: NOTCH_CHOICES,
            },
            default: ParameterValue::Choice(2),
            presentation: ParameterPresentation::Linear,
        },
        CHOICE_SEMANTICS,
        |s| s.notches,
        |s, v| {
            if (v as usize) < NOTCH_CHOICES.len() {
                s.notches = v;
                Ok(())
            } else {
                Err(DeviceContractError::InvalidParameterValue)
            }
        },
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::CENTER_FREQ,
            "center freq",
            50.0,
            12_000.0,
            800.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.center_freq_hz,
        |s, v| s.center_freq_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::DELAY_MS,
            "delay",
            0.1,
            20.0,
            2.5,
            Some("ms"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.delay_ms,
        |s, v| s.delay_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::FEEDBACK,
            "feedback",
            -0.95,
            0.95,
            0.35,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.feedback,
        |s, v| s.feedback = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LFO_RATE,
            "lfo rate",
            0.02,
            20.0,
            0.5,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.lfo_rate_hz,
        |s, v| s.lfo_rate_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LFO_AMOUNT,
            "lfo amount",
            0.0,
            1.0,
            0.5,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.lfo_amount,
        |s, v| s.lfo_amount = v,
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::LFO_SHAPE,
            label: hex_lattice_contract::ParameterLabel::from_static("lfo shape"),
            kind: ParameterKind::Choice { labels: LFO_SHAPES },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        CHOICE_SEMANTICS,
        |s| s.lfo_shape,
        |s, v| {
            if (v as usize) < LFO_SHAPES.len() {
                s.lfo_shape = v;
                Ok(())
            } else {
                Err(DeviceContractError::InvalidParameterValue)
            }
        },
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LFO_PHASE,
            "lfo phase",
            0.0,
            180.0,
            90.0,
            Some("deg"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.lfo_phase_deg,
        |s, v| s.lfo_phase_deg = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::DRY_WET,
            "dry/wet",
            0.0,
            1.0,
            0.5,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.dry_wet,
        |s, v| s.dry_wet = v,
    ),
];

pub(super) const DESCRIPTORS: &[ParameterDescriptor] =
    &crate::parameter_binding::descriptors(&BINDINGS, BINDINGS[0].descriptor);

fn validate(settings: Settings) -> Result<(), DeviceContractError> {
    for binding in &BINDINGS {
        binding.descriptor.validate(binding.read(&settings))?;
    }
    Ok(())
}

pub(super) fn decode(state: &NativeDeviceState) -> Result<Settings, DeviceContractError> {
    if state.type_id() != PHASER_FLANGER_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != PHASER_FLANGER_STATE_VERSION {
        return Err(DeviceContractError::UnsupportedStateVersion);
    }
    if state.payload().len() != STATE_BYTES {
        return Err(DeviceContractError::MalformedState);
    }
    let mut words = [0u32; STATE_WORDS];
    for (slot, chunk) in words.iter_mut().zip(state.payload().chunks_exact(4)) {
        let bytes: [u8; 4] = chunk
            .try_into()
            .map_err(|_| DeviceContractError::MalformedState)?;
        *slot = u32::from_le_bytes(bytes);
    }
    let settings = Settings {
        mode: words[0],
        notches: words[1],
        center_freq_hz: f32::from_bits(words[2]),
        delay_ms: f32::from_bits(words[3]),
        feedback: f32::from_bits(words[4]),
        lfo_rate_hz: f32::from_bits(words[5]),
        lfo_amount: f32::from_bits(words[6]),
        lfo_shape: words[7],
        lfo_phase_deg: f32::from_bits(words[8]),
        dry_wet: f32::from_bits(words[9]),
    };
    validate(settings)?;
    Ok(settings)
}

pub(super) fn encode(settings: Settings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let words = [
        settings.mode,
        settings.notches,
        settings.center_freq_hz.to_bits(),
        settings.delay_ms.to_bits(),
        settings.feedback.to_bits(),
        settings.lfo_rate_hz.to_bits(),
        settings.lfo_amount.to_bits(),
        settings.lfo_shape,
        settings.lfo_phase_deg.to_bits(),
        settings.dry_wet.to_bits(),
    ];
    let mut bytes = Vec::with_capacity(STATE_BYTES);
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    NativeDeviceState::new(PHASER_FLANGER_TYPE_ID, PHASER_FLANGER_STATE_VERSION, bytes)
}

pub(super) fn automation_supported(parameter: ParameterId) -> bool {
    crate::parameter_binding::binding(&BINDINGS, parameter)
        .is_ok_and(crate::parameter_binding::Binding::declares_arrangement_automation)
}
