//! Control-side Drum Rack pad drop builders & read-only pad summaries.
//!
//! Owned directly by `hex-devices` alongside the built-in leaf instrument
//! catalog and `Sampler` state codec, bridging `hex-lattice`'s `DrumRackSpec`
//! without coupling device state assembly to `hex-engine`.

use hex_lattice::{
    drum_rack::DRUM_RACK_TYPE_ID, drum_rack::DrumRackSpec, instrument_rack::INSTRUMENT_RACK_TYPE_ID,
};
use hex_lattice_contract::{
    DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot, DeviceTypeId, NativeDeviceState,
};
use std::fmt;
use std::num::NonZeroU64;

/// Control-side error returned by Drum Rack pad drop and projection helpers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrumRackDropError(pub &'static str);

impl DrumRackDropError {
    pub const fn message(self) -> &'static str {
        self.0
    }
}

impl fmt::Display for DrumRackDropError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for DrumRackDropError {}

/// Read-only metadata projection of one Drum Rack pad for UI/session inspection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrumRackPadSummary {
    pub pad_id: NonZeroU64,
    pub name: String,
    pub receive_note: u8,
    pub play_note: u8,
    pub muted: bool,
    pub occupied_type: Option<DeviceTypeId>,
    pub has_sample_asset: bool,
}

/// Returns whether `type_id` is a supported leaf native instrument eligible for
/// dropping onto a Drum Rack pad (explicitly refusing nested racks and unknown types).
pub fn is_supported_pad_instrument(type_id: DeviceTypeId) -> bool {
    if type_id == DRUM_RACK_TYPE_ID || type_id == INSTRUMENT_RACK_TYPE_ID {
        return false;
    }
    crate::native_leaf_instrument_registry()
        .ok()
        .is_some_and(|reg| reg.definition(type_id).is_some())
}

/// Build an initial Drum Rack `NativeDeviceState` pre-populated with `pad_count`
/// empty pads (`receive_note = base_note + i`, `play_note = 60`, `MAIN_STEREO`).
pub fn default_drum_rack_with_empty_pads(
    rack_id: NonZeroU64,
    base_note: u8,
    pad_count: usize,
) -> Result<NativeDeviceState, DrumRackDropError> {
    if pad_count == 0 || pad_count > hex_lattice::drum_rack::DRUM_RACK_MAX_PADS {
        return Err(DrumRackDropError("drum rack pad count out of bounds"));
    }
    DrumRackSpec::empty_grid(rack_id, base_note, pad_count)
        .map_err(|_| DrumRackDropError("drum rack pad note out of midi range"))?
        .encode_state()
        .map_err(|_| DrumRackDropError("invalid drum rack state"))
}

// Older default racks had no authored slots. Materialize them only for display
// and on the first deliberate edit. Preserve all custom mappings and rack gain.
fn editable_rack(state: &NativeDeviceState) -> Result<DrumRackSpec, DrumRackDropError> {
    let mut spec = DrumRackSpec::decode_and_migrate_state(state)
        .map_err(|_| DrumRackDropError("invalid drum rack state"))?;
    if spec.pads.is_empty() {
        spec.pads =
            DrumRackSpec::empty_grid(spec.rack_id, 36, hex_lattice::drum_rack::DRUM_RACK_MAX_PADS)
                .map_err(|_| DrumRackDropError("could not initialize drum rack pads"))?
                .pads;
    }
    Ok(spec)
}

/// Replace a pad's instrument with a configured copy, or clear it. Device assets
/// remain in project custody. The outer reference table is rebuilt by the codec.
pub fn replace_pad(
    rack_state: &NativeDeviceState,
    pad_id: NonZeroU64,
    child: Option<NativeDeviceState>,
    name: Option<&str>,
) -> Result<NativeDeviceState, DrumRackDropError> {
    if child
        .as_ref()
        .is_some_and(|s| !is_supported_pad_instrument(s.type_id()))
    {
        return Err(DrumRackDropError(
            "unsupported instrument for drum rack pad",
        ));
    }
    let mut spec = editable_rack(rack_state)?;
    if child.is_none()
        && let Some(pad) = spec.pads.iter_mut().find(|p| p.pad_id == pad_id)
    {
        pad.muted = false;
    }
    spec.set_pad_state(pad_id, child)
        .map_err(|_| DrumRackDropError("invalid drum rack pad or instrument"))?;
    if let Some(name) = name.filter(|s| !s.trim().is_empty()) {
        spec.rename_pad(pad_id, truncate_pad_name(name))
            .map_err(|_| DrumRackDropError("invalid drum rack pad name"))?;
    }
    encode_edit(&spec, rack_state)
}

/// Adjust the sounding note and mute state without replacing the child device.
pub fn set_pad_playback(
    rack_state: &NativeDeviceState,
    pad_id: NonZeroU64,
    play_note: u8,
    muted: bool,
) -> Result<NativeDeviceState, DrumRackDropError> {
    let mut spec = editable_rack(rack_state)?;
    let pad = spec
        .pads
        .iter_mut()
        .find(|p| p.pad_id == pad_id)
        .ok_or(DrumRackDropError("drum rack pad no longer exists"))?;
    pad.play_note = play_note;
    pad.muted = muted;
    encode_edit(&spec, rack_state)
}

fn encode_edit(
    spec: &DrumRackSpec,
    rack_state: &NativeDeviceState,
) -> Result<NativeDeviceState, DrumRackDropError> {
    spec.encode_state()
        .and_then(|state| state.with_input_gain_millidb(rack_state.input_gain_millidb()))
        .and_then(|state| state.with_output_gain_millidb(rack_state.output_gain_millidb()))
        .map_err(|_| DrumRackDropError("could not encode updated drum rack state"))
}

/// Project read-only pad summaries from an existing Drum Rack `NativeDeviceState`.
pub fn pad_summaries(
    rack_state: &NativeDeviceState,
) -> Result<Vec<DrumRackPadSummary>, DrumRackDropError> {
    let spec = editable_rack(rack_state)?;
    Ok(spec
        .pads
        .iter()
        .map(|pad| DrumRackPadSummary {
            pad_id: pad.pad_id,
            name: pad.name.clone(),
            receive_note: pad.receive_note,
            play_note: pad.play_note,
            muted: pad.muted,
            occupied_type: pad.state.as_ref().map(NativeDeviceState::type_id),
            has_sample_asset: pad
                .state
                .as_ref()
                .is_some_and(|s| !s.asset_references().is_empty()),
        })
        .collect())
}

/// Produce the next validated Drum Rack `NativeDeviceState` after dropping a
/// built-in leaf native instrument onto `pad_id`. Sibling pads and their assets
/// remain completely untouched.
pub fn build_pad_instrument_state(
    rack_state: &NativeDeviceState,
    pad_id: NonZeroU64,
    type_id: DeviceTypeId,
    pad_name: Option<&str>,
) -> Result<NativeDeviceState, DrumRackDropError> {
    if !is_supported_pad_instrument(type_id) {
        return Err(DrumRackDropError(
            "unsupported instrument for drum rack pad",
        ));
    }
    let leaf_reg = crate::native_leaf_instrument_registry()
        .map_err(|_| DrumRackDropError("native instrument registry unavailable"))?;
    let child_state = leaf_reg
        .default_state(type_id)
        .map_err(|_| DrumRackDropError("could not construct default pad instrument state"))?;
    replace_pad(rack_state, pad_id, Some(child_state), pad_name)
}

/// Produce the next validated Drum Rack `NativeDeviceState` after importing a
/// sample file (`asset_key`, `source_frames`) onto `pad_id` as a normal `Sampler`
/// bound via `DeviceAssetReference`. Sibling pads and their assets remain intact.
pub fn build_pad_sampler_state(
    rack_state: &NativeDeviceState,
    pad_id: NonZeroU64,
    asset_key_raw: u64,
    source_frames: u64,
    pad_name: Option<&str>,
) -> Result<NativeDeviceState, DrumRackDropError> {
    if source_frames == 0 {
        return Err(DrumRackDropError(
            "sample drop requires non-empty audio frames",
        ));
    }
    let source_frames = usize::try_from(source_frames)
        .map_err(|_| DrumRackDropError("sample frame count exceeds host range"))?;
    let mut sampler = crate::sampler::state::SamplerState::for_source_frames(source_frames)
        .map_err(|_| DrumRackDropError("sample frame count unsupported by sampler"))?;
    sampler.mode = crate::sampler::state::AuthoredMode::OneShot {
        gate: crate::sampler::GateMode::Trigger,
    };
    sampler.envelope = crate::sampler::Envelope {
        attack_seconds: 0.0,
        decay_seconds: 0.0,
        sustain: 1.0,
        release_seconds: 0.005,
    };
    let slot = DeviceAssetSlot::new(1).map_err(|_| DrumRackDropError("invalid sampler slot"))?;
    let asset_key =
        DeviceAssetKey::new(asset_key_raw).map_err(|_| DrumRackDropError("invalid asset key"))?;
    let sampler_state = sampler
        .to_native()
        .map_err(|_| DrumRackDropError("could not encode sampler state"))?
        .with_asset_references(vec![DeviceAssetReference {
            slot,
            asset: asset_key,
        }])
        .map_err(|_| DrumRackDropError("could not bind sampler asset reference"))?;
    replace_pad(rack_state, pad_id, Some(sampler_state), pad_name)
}

fn truncate_pad_name(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    let mut out = String::new();
    for ch in lower.chars() {
        if out.len() + ch.len_utf8() > hex_lattice::drum_rack::DRUM_RACK_MAX_PAD_NAME_BYTES {
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_rack_exposes_sixteen_assignable_notes() {
        let rack = crate::native_instrument_registry()
            .unwrap()
            .default_state(DRUM_RACK_TYPE_ID)
            .unwrap();
        let pads = pad_summaries(&rack).unwrap();
        assert_eq!(
            pads.iter().map(|p| p.receive_note).collect::<Vec<_>>(),
            (36..52).collect::<Vec<_>>()
        );
    }

    #[test]
    fn legacy_rack_can_be_filled_retuned_muted_and_cleared_without_losing_siblings() {
        let legacy = DrumRackSpec {
            rack_id: NonZeroU64::MIN,
            gain: 0.6,
            pads: vec![],
        }
        .encode_state()
        .unwrap();
        let pads = pad_summaries(&legacy).unwrap();
        let first =
            build_pad_sampler_state(&legacy, pads[0].pad_id, 23, 800, Some("kick")).unwrap();
        let second = build_pad_instrument_state(
            &first,
            pads[15].pad_id,
            crate::SINE_INSTRUMENT_TYPE_ID,
            Some("tone"),
        )
        .unwrap();
        let changed = set_pad_playback(&second, pads[15].pad_id, 48, true).unwrap();
        let cleared = replace_pad(&changed, pads[0].pad_id, None, None).unwrap();
        let spec = DrumRackSpec::decode_state(&cleared).unwrap();
        assert_eq!(spec.gain, 0.6);
        assert!(spec.pads[0].state.is_none());
        assert!(cleared.asset_references().is_empty());
        assert!(spec.pads[15].muted);
        assert_eq!(spec.pads[15].play_note, 48);
        assert_eq!(
            spec.pads[15].state.as_ref().unwrap().type_id(),
            crate::SINE_INSTRUMENT_TYPE_ID
        );
        assert_eq!(changed.asset_references(), first.asset_references());
        assert!(DrumRackSpec::decode_state(&legacy).unwrap().pads.is_empty());
    }

    #[test]
    fn pad_instruments_prepare_in_the_rack() {
        let rack = default_drum_rack_with_empty_pads(NonZeroU64::MIN, 36, 16).unwrap();
        let registry = crate::native_instrument_registry().unwrap();
        for child in crate::native_leaf_instrument_registry()
            .unwrap()
            .definitions()
        {
            let state =
                build_pad_instrument_state(&rack, NonZeroU64::MIN, child.type_id(), None).unwrap();
            let instrument = registry
                .prepare_instrument(
                    &state,
                    &hex_lattice::DevicePreparationContext {
                        sample_rate: 48_000,
                        tuning: &hex_lattice::TuningTable::default(),
                        resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
                    },
                )
                .unwrap_or_else(|error| panic!("{:?}: {error:?}", child.type_id()));
            let factory = instrument.prepare_mutable_runtime().unwrap().unwrap();
            let inline = size_of_val(factory.as_ref());
            let bytes = hex_lattice::drum_rack::DrumRackRuntime::resource_factory_bytes(
                factory.as_ref(),
                inline,
            );
            assert!(bytes.is_some_and(|n| n > inline), "{:?}", child.type_id());
        }
    }

    #[test]
    fn pad_drop_builders_preserve_rack_host_input_and_output_gain() {
        let rack_id = NonZeroU64::new(1).unwrap();
        let pad_id = NonZeroU64::new(1).unwrap();
        let base = default_drum_rack_with_empty_pads(rack_id, 36, 4)
            .unwrap()
            .with_input_gain_millidb(-450)
            .unwrap()
            .with_output_gain_millidb(300)
            .unwrap();

        let with_instrument =
            build_pad_instrument_state(&base, pad_id, crate::SINE_INSTRUMENT_TYPE_ID, Some("Lead"))
                .unwrap();
        assert_eq!(with_instrument.input_gain_millidb(), -450);
        assert_eq!(with_instrument.output_gain_millidb(), 300);

        let with_sampler = build_pad_sampler_state(&base, pad_id, 77, 1024, Some("Kick")).unwrap();
        assert_eq!(with_sampler.input_gain_millidb(), -450);
        assert_eq!(with_sampler.output_gain_millidb(), 300);
    }
}
