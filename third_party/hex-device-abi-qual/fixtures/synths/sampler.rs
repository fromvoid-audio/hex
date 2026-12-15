//! Resolve normalized region controls against the
//! admitted source on control. No media or native state enters the archive.
use super::*;
use hex_devices::sampler::{
    catalog::DEFINITION,
    control::{
        SamplerParameter::{Gate, Mode},
        SamplerSliceEdit, patch_sampler_parameter_on_control, patch_sampler_slices_on_control,
    },
    package::{SETUP, descriptors},
    state::SamplerState,
};
use hex_lattice_contract::{DeviceAssetReference, NativeDeviceMetadata};

pub(super) fn metadata() -> Option<Metadata> {
    let descriptors = descriptors().ok()?;
    let live = DEFINITION.descriptors().iter().map(|d| d.id).collect();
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
    pub(super) fn bind(
        &self,
        resources: &dyn DeviceResources,
        tail: &mut u32,
        tuning: &TuningTable,
    ) -> Option<Synth> {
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
                tuning,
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
            tuning,
        )
    }
}
