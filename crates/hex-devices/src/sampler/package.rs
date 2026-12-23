//! Signed Sampler bank shared by the independent processor and host editor.
//! The full authored payload keeps exact frames and dormant mode settings.
use super::{
    MAX_SLICES,
    catalog::{DEFINITION, SamplerDefinition},
    control::{
        SamplerParameter::{self, *},
        sampler_parameter_value_on_control, sampler_slices_on_control,
    },
    state::{SamplerState, is_empty_state},
};
use hex_lattice_contract::{
    DeviceContractError as Error, NativeDeviceMetadata, NativeDeviceState, ParameterDescriptor,
    ParameterId, ParameterKind, ParameterLabel, ParameterPresentation, ParameterValue,
};

// Stable setup IDs follow the native automation bank, starting at 19.
pub const SETUP: &[SamplerParameter] = &[
    Reverse,
    LoopEnabled,
    RootNote,
    VelocityAmount,
    Voices,
    LoopCrossfadeMs,
    LoopMode,
    CrossfadeLaw,
    DownPitchInterp,
    VoiceMode,
    ChokeSelf,
    SustainLoopReleaseTail,
    PitchBendRange,
    AmpHoldMs,
    AmpCurve,
    FadeInMs,
    FadeOutMs,
    GlideMs,
    FilterMode,
    FilterDriveDb,
    FilterKeytrack,
    FilterVelAmount,
    FilterEnvAmount,
    FilterAttackMs,
    FilterDecayMs,
    FilterSustainPercent,
    FilterReleaseMs,
    PitchEnvSemitones,
    PitchEnvAttackMs,
    PitchEnvDecayMs,
    LfoShape,
    LfoRetrigger,
    LfoPanDepth,
    ModWheelDepth,
];

pub fn descriptors() -> Result<Vec<ParameterDescriptor>, Error> {
    // At full extent, normalized defaults are independent of media length.
    let mut template = SamplerState::for_source_frames(1)?;
    template.envelope = super::envelope::FIRST_LOAD;
    let state = template.to_native()?;
    let mut descriptors = DEFINITION.descriptors().to_vec();
    for d in &mut descriptors {
        d.default = DEFINITION.read_parameter(&state, d.id)?;
    }
    for (i, &param) in SETUP.iter().enumerate() {
        let (min, max) = param.bounds();
        let kind = match param {
            Reverse | LoopEnabled | ChokeSelf | SustainLoopReleaseTail | LfoRetrigger => {
                ParameterKind::Bool
            }
            LoopMode => ParameterKind::Choice {
                labels: &["forward", "ping pong"],
            },
            CrossfadeLaw => ParameterKind::Choice {
                labels: &["linear", "equal power"],
            },
            DownPitchInterp => ParameterKind::Choice {
                labels: &["linear", "cubic hermite"],
            },
            VoiceMode => ParameterKind::Choice {
                labels: &["poly", "mono", "legato"],
            },
            FilterMode => ParameterKind::Choice {
                labels: &["off", "low pass", "high pass", "band pass", "notch"],
            },
            LfoShape => ParameterKind::Choice {
                labels: &["sine", "triangle", "saw", "square"],
            },
            _ => ParameterKind::Float {
                min: min as f32,
                max: max as f32,
                unit: param.unit(),
            },
        };
        let raw = sampler_parameter_value_on_control(param, &state)
            .map_err(|_| Error::InvalidDescriptor)?;
        descriptors.push(ParameterDescriptor {
            id: ParameterId::new(19 + i as u32)?,
            label: ParameterLabel::from_static(param.label()),
            kind,
            default: match kind {
                ParameterKind::Float { .. } => ParameterValue::Float(raw as f32),
                ParameterKind::Bool => ParameterValue::Bool(raw != 0.),
                ParameterKind::Choice { .. } => ParameterValue::Choice(raw as u32),
            },
            presentation: ParameterPresentation::Linear,
        });
    }
    for (id, label, kind, default) in [
        (
            53,
            "mode",
            ParameterKind::Choice {
                labels: &["classic", "one shot", "slice"],
            },
            ParameterValue::Choice(1),
        ),
        (
            54,
            "trigger",
            ParameterKind::Bool,
            ParameterValue::Bool(true),
        ),
        (
            55,
            "slice base note",
            ParameterKind::Float {
                min: 0.,
                max: 127.,
                unit: None,
            },
            ParameterValue::Float(36.),
        ),
        (
            56,
            "equal slices",
            ParameterKind::Float {
                min: 1.,
                max: MAX_SLICES as f32,
                unit: None,
            },
            ParameterValue::Float(1.),
        ),
    ] {
        descriptors.push(ParameterDescriptor {
            id: ParameterId::new(id)?,
            label: ParameterLabel::from_static(label),
            kind,
            default,
            presentation: ParameterPresentation::Linear,
        });
    }
    Ok(descriptors)
}

impl hex_lattice::InstrumentControlModel for SamplerDefinition {
    fn preparation_bank(&self) -> Result<Option<Vec<ParameterDescriptor>>, Error> {
        descriptors().map(Some)
    }

    fn control_values(&self, state: &NativeDeviceState) -> Result<Vec<ParameterValue>, Error> {
        let bank = descriptors()?;
        if is_empty_state(state) {
            return Ok(bank.into_iter().map(|d| d.default).collect());
        }
        let slices = sampler_slices_on_control(state).map_err(|_| Error::MalformedState)?;
        let scalar = |p| sampler_parameter_value_on_control(p, state);
        let mode = scalar(Mode).map_err(|_| Error::MalformedState)? as u32;
        let mut values = Vec::with_capacity(bank.len());
        for d in self.descriptors() {
            values.push(self.read_parameter(state, d.id)?);
        }
        for (&p, d) in SETUP.iter().zip(bank.iter().skip(self.descriptors().len())) {
            let raw = match scalar(p) {
                Ok(value) => value,
                Err(super::control::ControlError::RequiresClassic) => {
                    values.push(d.default);
                    continue;
                }
                Err(_) => return Err(Error::MalformedState),
            };
            values.push(match d.kind {
                ParameterKind::Bool => ParameterValue::Bool(raw != 0.),
                ParameterKind::Choice { .. } => ParameterValue::Choice(raw as u32),
                ParameterKind::Float { .. } => ParameterValue::Float(raw as f32),
            });
        }
        let (base, count) = slices.map_or((36, 1), |(base, starts)| (base, starts.len()));
        values.extend([
            ParameterValue::Choice(mode),
            ParameterValue::Bool(
                mode == 0 || scalar(Gate).map_err(|_| Error::MalformedState)? != 0.,
            ),
            ParameterValue::Float(f32::from(base)),
            ParameterValue::Float(count as f32),
        ]);
        Ok(values)
    }
}
