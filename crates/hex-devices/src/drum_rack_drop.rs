//! Control-side Drum Rack pad drop builders & read-only pad summaries.
//!
//! Owned directly by `hex-devices` alongside the built-in leaf instrument
//! catalog and `Sampler` state codec, bridging `hex-lattice`'s `DrumRackSpec`
//! without coupling device state assembly to `hex-engine`.

use hex_lattice::{
    drum_rack::DRUM_RACK_TYPE_ID, drum_rack::DrumRackPadSpec, drum_rack::DrumRackSpec,
    instrument_rack::INSTRUMENT_RACK_TYPE_ID, multi_output::NativeOutputPortId,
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
    let mut pads = Vec::with_capacity(pad_count);
    for idx in 0..pad_count {
        let receive_note = base_note
            .checked_add(idx as u8)
            .filter(|&n| n <= 127)
            .ok_or(DrumRackDropError("drum rack pad note out of midi range"))?;
        let pad_id =
            NonZeroU64::new((idx as u64) + 1).ok_or(DrumRackDropError("invalid pad id"))?;
        let device_id = NonZeroU64::new(100 + (idx as u64) + 1)
            .ok_or(DrumRackDropError("invalid pad device id"))?;
        pads.push(DrumRackPadSpec {
            pad_id,
            device_id,
            name: format!("pad {}", idx + 1),
            receive_note,
            play_note: 60,
            choke_group: None,
            gain: 1.0,
            muted: false,
            output_port: NativeOutputPortId::MAIN_STEREO,
            state: None,
        });
    }
    DrumRackSpec {
        rack_id,
        gain: 1.0,
        pads,
    }
    .encode_state()
    .map_err(|_| DrumRackDropError("invalid drum rack state"))
}

/// Project read-only pad summaries from an existing Drum Rack `NativeDeviceState`.
pub fn pad_summaries(
    rack_state: &NativeDeviceState,
) -> Result<Vec<DrumRackPadSummary>, DrumRackDropError> {
    let spec = DrumRackSpec::decode_and_migrate_state(rack_state)
        .map_err(|_| DrumRackDropError("device is not a valid drum rack"))?;
    Ok(spec
        .pads
        .iter()
        .map(|pad| DrumRackPadSummary {
            pad_id: pad.pad_id,
            name: pad.name.clone(),
            receive_note: pad.receive_note,
            play_note: pad.play_note,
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
    let mut spec = DrumRackSpec::decode_and_migrate_state(rack_state)
        .map_err(|_| DrumRackDropError("target device is not a valid drum rack"))?;
    let leaf_reg = crate::native_leaf_instrument_registry()
        .map_err(|_| DrumRackDropError("native instrument registry unavailable"))?;
    let child_state = leaf_reg
        .default_state(type_id)
        .map_err(|_| DrumRackDropError("could not construct default pad instrument state"))?;
    spec.set_pad_state(pad_id, Some(child_state))
        .map_err(|_| DrumRackDropError("drum rack pad target no longer exists"))?;
    if let Some(name) = pad_name
        && !name.trim().is_empty()
    {
        let trimmed = truncate_pad_name(name);
        let _ = spec.rename_pad(pad_id, trimmed);
    }
    spec.encode_state()
        .and_then(|state| state.with_input_gain_millidb(rack_state.input_gain_millidb()))
        .and_then(|state| state.with_output_gain_millidb(rack_state.output_gain_millidb()))
        .map_err(|_| DrumRackDropError("could not encode updated drum rack state"))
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
    let mut spec = DrumRackSpec::decode_and_migrate_state(rack_state)
        .map_err(|_| DrumRackDropError("target device is not a valid drum rack"))?;
    if spec.pad_by_id(pad_id).is_none() {
        return Err(DrumRackDropError("drum rack pad target no longer exists"));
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
    spec.set_pad_state(pad_id, Some(sampler_state))
        .map_err(|_| DrumRackDropError("could not assign sampler to drum rack pad"))?;
    if let Some(name) = pad_name
        && !name.trim().is_empty()
    {
        let trimmed = truncate_pad_name(name);
        let _ = spec.rename_pad(pad_id, trimmed);
    }
    spec.encode_state()
        .and_then(|state| state.with_input_gain_millidb(rack_state.input_gain_millidb()))
        .and_then(|state| state.with_output_gain_millidb(rack_state.output_gain_millidb()))
        .map_err(|_| DrumRackDropError("could not encode updated drum rack state"))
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
