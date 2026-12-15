//! Resolve normalized region controls against the
//! admitted source on control. No media or native state enters the archive.
use super::*;
use hex_devices::sampler::{
    MAX_SLICES,
    catalog::DEFINITION,
    control::{
        SamplerParameter::{self, *},
        SamplerSliceEdit, patch_sampler_parameter_on_control, patch_sampler_slices_on_control,
        sampler_parameter_value_on_control,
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
    for (id, label, kind, default) in [
        (
            53,
            "mode",
            ParameterKind::Choice {
                labels: &["classic", "one shot", "slice"],
            },
            ParameterValue::Choice(0),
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
            id: ParameterId::new(id).ok()?,
            label: ParameterLabel::from_static(label),
            kind,
            default,
            presentation: ParameterPresentation::Linear,
        });
    }
    Some(Metadata { descriptors, live })
}

pub struct Settings {
    meta: &'static Metadata,
    rate: u32,
    edits: Vec<(usize, f32)>,
    mode: u32,
    trigger: bool,
    base_note: u8,
    slices: usize,
    authored: Option<hex_lattice_contract::NativeDeviceState>,
}

pub(super) fn prepare(
    meta: &'static Metadata,
    rate: u32,
    values: Option<&[f32]>,
    tail: &mut u32,
) -> Option<Box<Synth>> {
    // Empty instruments have no tail. Binding computes the duration from
    // the actual PCM rate, trimmed region, pitch range and gate mode.
    *tail = 0;
    let mut settings = Settings {
        meta,
        rate,
        edits: Vec::new(),
        mode: 0,
        trigger: true,
        base_note: 36,
        slices: 1,
        authored: None,
    };
    if let Some(bank) = values {
        if bank.len() != meta.descriptors.len() {
            return None;
        }
        for (i, (d, &raw)) in meta.descriptors.iter().zip(bank).enumerate() {
            let v = typed(d, raw)?;
            match (d.id.value(), v) {
                (53, ParameterValue::Choice(mode)) => settings.mode = mode,
                (54, ParameterValue::Bool(trigger)) => settings.trigger = trigger,
                (55, ParameterValue::Float(note)) => settings.base_note = note.round() as u8,
                (56, ParameterValue::Float(count)) => settings.slices = count.round() as usize,
                _ if v != d.default => settings.edits.push((i, raw)),
                _ => {}
            }
        }
    }
    // Enable loops before trimming so native edits clamp their bounds.
    let live_edits = settings
        .edits
        .partition_point(|(i, _)| *i < meta.live.len());
    settings.edits.rotate_left(live_edits);
    Some(Box::new(Synth::Sampler(settings)))
}

// Full editor setup supersedes the older normalized setup controls. Live
// parameter events still use the same IDs for automation during playback.
#[unsafe(no_mangle)]
pub extern "C" fn sampler_restore(
    synth: &mut Synth,
    bytes: &[u8; PACKAGE_ABI_MAX_STATE_BYTES as usize],
    len: u32,
) -> bool {
    let Synth::Sampler(settings) = synth else {
        return false;
    };
    let Some((version, payload)) = bytes
        .get(..len as usize)
        .and_then(|b| b.split_first_chunk::<4>())
    else {
        return false;
    };
    let Ok(state) = hex_lattice_contract::NativeDeviceState::new(
        SAMPLER,
        u32::from_le_bytes(*version),
        payload.to_vec(),
    ) else {
        return false;
    };
    if SamplerState::from_native(&state).is_err() {
        return false;
    }
    settings.authored = Some(state);
    true
}

impl Settings {
    pub(super) fn bind(&self, resources: &dyn DeviceResources, tail: &mut u32) -> Option<Synth> {
        let view = resources.get(0)?;
        let binding = DeviceAssetReference {
            slot: view.slot,
            asset: view.identity.asset,
        };
        if let Some(authored) = &self.authored {
            let state = authored.clone().with_asset_references(vec![binding]).ok()?;
            return voices(
                &DEFINITION,
                &state,
                self.rate,
                resources,
                &self.meta.live,
                tail,
            );
        }
        let mut state = SamplerState::for_source_frames(view.pcm.frames())
            .ok()?
            .to_native()
            .ok()?
            .with_asset_references(vec![binding])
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
        // The trimmed region determines the first marker and every split.
        if self.mode != 0 {
            state = patch_sampler_parameter_on_control(Mode, &state, f64::from(self.mode)).ok()?;
            state =
                patch_sampler_parameter_on_control(Gate, &state, f64::from(u8::from(self.trigger)))
                    .ok()?;
        }
        if self.mode == 2 {
            let region = SamplerState::from_native(&state).ok()?.region;
            let len = region.end.checked_sub(region.start)?;
            if self.slices > len || usize::from(self.base_note) + self.slices > 128 {
                return None;
            }
            let starts = (0..self.slices)
                .map(|i| region.start + (len as u128 * i as u128 / self.slices as u128) as usize)
                .collect();
            state = patch_sampler_slices_on_control(
                SamplerSliceEdit::Replace {
                    starts,
                    base_note: Some(self.base_note),
                },
                &state,
            )
            .ok()?;
        }
        voices(
            &DEFINITION,
            &state,
            self.rate,
            resources,
            &self.meta.live,
            tail,
        )
    }
}
