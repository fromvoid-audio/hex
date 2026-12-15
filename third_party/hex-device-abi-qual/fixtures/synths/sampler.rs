//! Classic playback only. Resolve normalized region controls against the
//! admitted source on control. No media or native state enters the archive.
use super::*;
use hex_devices::sampler::{
    catalog::{DEFINITION, RELEASE},
    control::{
        SamplerParameter::{self, *},
        patch_sampler_parameter_on_control, sampler_parameter_value_on_control,
    },
    state::SamplerState,
};
use hex_lattice_contract::{
    DeviceAssetReference, NativeDeviceMetadata, ParameterLabel, ParameterPresentation,
};

// Stable setup IDs follow the native automation bank, starting at 19.
const SETUP: &[SamplerParameter] = &[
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

pub(super) fn metadata() -> Option<Metadata> {
    // At full extent, normalized defaults are independent of media length.
    let state = SamplerState::for_source_frames(1).ok()?.to_native().ok()?;
    let mut descriptors = DEFINITION.descriptors().to_vec();
    for d in &mut descriptors {
        d.default = DEFINITION.read_parameter(&state, d.id).ok()?;
    }
    let live = descriptors.iter().map(|d| d.id).collect();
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
        let raw = sampler_parameter_value_on_control(param, &state).ok()?;
        descriptors.push(ParameterDescriptor {
            id: ParameterId::new(19 + i as u32).ok()?,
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
    Some(Metadata { descriptors, live })
}

pub struct Settings {
    meta: &'static Metadata,
    rate: u32,
    edits: Vec<(usize, f32)>,
    tail: u32,
}

pub(super) fn prepare(
    meta: &'static Metadata,
    rate: u32,
    values: Option<&[f32]>,
    tail: &mut u32,
) -> Option<Box<Synth>> {
    let mut edits = Vec::new();
    if values.is_some_and(|v| v.len() != meta.descriptors.len()) {
        return None;
    }
    for (i, d) in meta.descriptors.iter().enumerate() {
        let value = if let Some(bank) = values {
            let raw = *bank.get(i)?;
            let v = typed(d, raw)?;
            if v != d.default {
                edits.push((i, raw));
            }
            v
        } else {
            d.default
        };
        if d.id == RELEASE {
            let ParameterValue::Float(seconds) = value else {
                return None;
            };
            *tail = (f64::from(seconds).max(0.002) * f64::from(rate))
                .round()
                .max(1.) as u32;
        }
    }
    // Enable loops before trimming so native edits clamp their bounds.
    let live_edits = edits.partition_point(|(i, _)| *i < meta.live.len());
    edits.rotate_left(live_edits);
    Some(Box::new(Synth::Sampler(Settings {
        meta,
        rate,
        edits,
        tail: *tail,
    })))
}

impl Settings {
    pub(super) fn bind(&self, resources: &dyn DeviceResources) -> Option<Synth> {
        let view = resources.get(0)?;
        let mut state = SamplerState::for_source_frames(view.pcm.frames())
            .ok()?
            .to_native()
            .ok()?
            .with_asset_references(vec![DeviceAssetReference {
                slot: view.slot,
                asset: view.identity.asset,
            }])
            .ok()?;
        for &(i, raw) in &self.edits {
            state = if i < self.meta.live.len() {
                DEFINITION
                    .patch_parameter(&state, *self.meta.live.get(i)?, ParameterValue::Float(raw))
                    .ok()?
            } else {
                let p = *SETUP.get(i - self.meta.live.len())?;
                let value = if p.is_integer() { raw.round() } else { raw };
                patch_sampler_parameter_on_control(p, &state, f64::from(value)).ok()?
            };
        }
        let mut tail = 0;
        let next = voices(
            &DEFINITION,
            &state,
            self.rate,
            resources,
            &self.meta.live,
            &mut tail,
        )?;
        (tail == self.tail).then_some(next)
    }
}
