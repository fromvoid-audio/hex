use super::*;

pub(super) const SMOOTHED_ENVELOPE: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        modulation: hex_lattice_contract::ParameterModulation::SampleRate,
        smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
        ..crate::parameter_binding::SCALAR_ENVELOPE
    };

pub(super) const LOG_SMOOTHED_ENVELOPE: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        normalization: hex_lattice_contract::ParameterNormalization::PositiveLogarithmic,
        ..SMOOTHED_ENVELOPE
    };

pub(super) const BINDINGS: [crate::parameter_binding::Binding<ChorusSettings>; PARAM_COUNT] = [
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::RATE,
            label: hex_lattice_contract::ParameterLabel::from_static("rate"),
            kind: ParameterKind::Float {
                min: 0.05,
                max: 10.0,
                unit: Some("hz"),
            },
            default: ParameterValue::Float(0.8),
            presentation: ParameterPresentation::Logarithmic,
        },
        LOG_SMOOTHED_ENVELOPE,
        |c| c.rate_hz,
        |c, v| c.rate_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::AMOUNT,
            label: hex_lattice_contract::ParameterLabel::from_static("amount"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.45),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.amount,
        |c, v| c.amount = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::DELAY_MS,
            label: hex_lattice_contract::ParameterLabel::from_static("delay"),
            kind: ParameterKind::Float {
                min: 1.0,
                max: 25.0,
                unit: Some("ms"),
            },
            default: ParameterValue::Float(7.0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.delay_ms,
        |c, v| c.delay_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::FEEDBACK,
            label: hex_lattice_contract::ParameterLabel::from_static("feedback"),
            kind: ParameterKind::Float {
                min: -0.75,
                max: 0.75,
                unit: None,
            },
            default: ParameterValue::Float(0.15),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.feedback,
        |c, v| c.feedback = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::STEREO_WIDTH,
            label: hex_lattice_contract::ParameterLabel::from_static("width"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(1.0),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.stereo_width,
        |c, v| c.stereo_width = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::HPF_HZ,
            label: hex_lattice_contract::ParameterLabel::from_static("hpf"),
            kind: ParameterKind::Float {
                min: 20.0,
                max: 2_000.0,
                unit: Some("hz"),
            },
            default: ParameterValue::Float(80.0),
            presentation: ParameterPresentation::Logarithmic,
        },
        LOG_SMOOTHED_ENVELOPE,
        |c| c.hpf_hz,
        |c, v| c.hpf_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::WARMTH,
            label: hex_lattice_contract::ParameterLabel::from_static("warmth"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.2),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.warmth,
        |c, v| c.warmth = v,
    ),
    crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::DRY_WET,
            label: hex_lattice_contract::ParameterLabel::from_static("dry/wet"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.5),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.dry_wet,
        |c, v| c.dry_wet = v,
    ),
];
pub(super) const DESCRIPTORS: &[ParameterDescriptor] =
    &crate::parameter_binding::descriptors(&BINDINGS, BINDINGS[0].descriptor);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ChorusSettings {
    pub(super) rate_hz: f32,
    pub(super) amount: f32,
    pub(super) delay_ms: f32,
    pub(super) feedback: f32,
    pub(super) stereo_width: f32,
    pub(super) hpf_hz: f32,
    pub(super) warmth: f32,
    pub(super) dry_wet: f32,
}

impl Default for ChorusSettings {
    fn default() -> Self {
        Self {
            rate_hz: 0.8,
            amount: 0.45,
            delay_ms: 7.0,
            feedback: 0.15,
            stereo_width: 1.0,
            hpf_hz: 80.0,
            warmth: 0.2,
            dry_wet: 0.5,
        }
    }
}

pub(super) fn validate(settings: ChorusSettings) -> Result<(), DeviceContractError> {
    for binding in &BINDINGS {
        binding.descriptor.validate(binding.read(&settings))?;
    }
    Ok(())
}

pub(super) fn decode(state: &NativeDeviceState) -> Result<ChorusSettings, DeviceContractError> {
    if state.type_id() != CHORUS_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != CHORUS_STATE_VERSION {
        return Err(DeviceContractError::UnsupportedStateVersion);
    }
    let bytes = state.payload();
    if bytes.len() != STATE_BYTES {
        return Err(DeviceContractError::MalformedState);
    }
    let read = |offset: usize| -> Result<f32, DeviceContractError> {
        let slice: [u8; 4] = bytes
            .get(offset..offset + 4)
            .ok_or(DeviceContractError::MalformedState)?
            .try_into()
            .map_err(|_| DeviceContractError::MalformedState)?;
        Ok(f32::from_le_bytes(slice))
    };
    let settings = ChorusSettings {
        rate_hz: read(0)?,
        amount: read(4)?,
        delay_ms: read(8)?,
        feedback: read(12)?,
        stereo_width: read(16)?,
        hpf_hz: read(20)?,
        warmth: read(24)?,
        dry_wet: read(28)?,
    };
    validate(settings)?;
    Ok(settings)
}

pub(super) fn encode(settings: ChorusSettings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let mut payload = Vec::with_capacity(STATE_BYTES);
    for value in [
        settings.rate_hz,
        settings.amount,
        settings.delay_ms,
        settings.feedback,
        settings.stereo_width,
        settings.hpf_hz,
        settings.warmth,
        settings.dry_wet,
    ] {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    NativeDeviceState::new(CHORUS_TYPE_ID, CHORUS_STATE_VERSION, payload)
}

pub(super) fn parameter_slot(id: ParameterId) -> Option<usize> {
    id.value()
        .checked_sub(1)
        .map(|i| i as usize)
        .filter(|&i| i < PARAM_COUNT)
}
