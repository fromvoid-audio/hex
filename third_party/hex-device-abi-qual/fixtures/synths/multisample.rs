//! Multisample comparison. Slot zero disables a zone. Several enabled zones
//! may use the same borrowed source. The host retains all audio custody.
use super::*;
use hex_devices::multisample::{
    KeyZoneSpec, MAX_ZONES, ZoneOverlapPolicy,
    instrument::{GAIN, MULTISAMPLE_DEFINITION as DEFINITION, MultisampleState},
};
use hex_lattice_contract::{
    DeviceAssetReference, DeviceAssetSlot, NativeDeviceMetadata, ParameterLabel,
    ParameterPresentation,
};

// Keep the larger view array off the single-source render path.
#[inline(never)]
pub(super) fn with_sources(
    sources: &[Option<&table::Source>],
    render: impl FnOnce(&dyn DeviceResources) -> bool,
) -> Option<bool> {
    let first = sources.first()?.as_ref()?.view()?;
    let mut views = [first; 64];
    let views = views.get_mut(..sources.len())?;
    for (out, source) in views.iter_mut().zip(sources).skip(1) {
        *out = source.as_ref()?.view()?;
    }
    Some(render(&BorrowedDeviceResources(views)))
}

const FIELDS: [(&str, f32, f32, f32, Option<&str>); 9] = [
    ("slot", 0., 64., 0., None),
    ("low key", 0., 127., 0., None),
    ("high key", 0., 127., 127., None),
    ("low velocity", 1., 127., 1., None),
    ("high velocity", 1., 127., 127., None),
    ("root", 0., 127., 60., None),
    ("detune", -100., 100., 0., Some("ct")),
    ("gain", 0., 2., 1., None),
    ("release", 0., 10., 0.05, Some("s")),
];

pub(super) fn metadata() -> Option<Metadata> {
    let mut descriptors = DEFINITION.descriptors().to_vec();
    for zone in 1..=MAX_ZONES {
        for (label, min, max, default, unit) in FIELDS {
            let default = if zone == 1 && label == "slot" {
                1.
            } else {
                default
            };
            descriptors.push(ParameterDescriptor {
                id: ParameterId::new(descriptors.len() as u32 + 1).ok()?,
                label: ParameterLabel::from_dynamic(&format!("zone {zone} {label}")).ok()?,
                kind: ParameterKind::Float { min, max, unit },
                default: ParameterValue::Float(default),
                presentation: ParameterPresentation::Linear,
            });
        }
    }
    Some(Metadata {
        descriptors,
        live: vec![GAIN],
    })
}

pub struct Settings {
    state: MultisampleState,
    rate: u32,
    tail: u32,
}

pub(super) fn prepare(
    meta: &Metadata,
    rate: u32,
    values: Option<&[f32]>,
    tail: &mut u32,
) -> Option<Box<Synth>> {
    let mut state = MultisampleState::empty();
    if let Some(bank) = values {
        if bank.len() != meta.descriptors.len() {
            return None;
        }
        for (desc, &value) in meta.descriptors.iter().zip(bank) {
            typed(desc, value)?;
        }
        let &[gain, overlap, limit, ref zones @ ..] = bank else {
            return None;
        };
        state.gain = gain;
        state.overlap_policy = match overlap {
            0. => ZoneOverlapPolicy::FirstMatch,
            1. => ZoneOverlapPolicy::HighestRootProximity,
            2. => ZoneOverlapPolicy::LayerAll,
            _ => return None,
        };
        state.voice_limit = limit.round() as u8;
        for fields in zones.chunks_exact(FIELDS.len()) {
            let &[
                slot,
                low,
                high,
                soft,
                loud,
                root,
                detune_cents,
                gain,
                release_seconds,
            ] = fields
            else {
                return None;
            };
            let slot = slot.round() as u32;
            if slot == 0 {
                continue;
            }
            state.zones.push(KeyZoneSpec {
                slot: DeviceAssetSlot::new(slot).ok()?,
                low_key: low.round() as u8,
                high_key: high.round() as u8,
                low_velocity: soft.round() as u8,
                high_velocity: loud.round() as u8,
                root_key: root.round() as u8,
                detune_cents,
                gain,
                release_seconds,
            });
        }
    }
    state.validate().ok()?;
    *tail = state
        .zones
        .iter()
        .map(|z| (f64::from(z.release_seconds) * f64::from(rate)).round() as u32)
        .fold(((rate + 500) / 1000).max(1), u32::max);
    Some(Box::new(Synth::Multisample(Settings {
        state,
        rate,
        tail: *tail,
    })))
}

impl Settings {
    pub(super) fn bind(
        &self,
        resources: &dyn DeviceResources,
        tuning: &TuningTable,
    ) -> Option<Synth> {
        let references = (0..resources.len())
            .map(|i| {
                let view = resources.get(i)?;
                Some(DeviceAssetReference {
                    slot: view.slot,
                    asset: view.identity.asset,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let native = self.state.to_native_with_assets(references).ok()?;
        let mut tail = 0;
        let next = voices(
            &DEFINITION,
            &native,
            self.rate,
            resources,
            &[GAIN],
            &mut tail,
            tuning,
        )?;
        (tail == self.tail).then_some(next)
    }
}
