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
mod effects;
pub use effects::{EffectEdit, effect_state, insert_effect, replace_effect};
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
    pub soloed: bool,
    pub color: u8,
    pub sample_key: Option<u64>,
    pub occupied_type: Option<DeviceTypeId>,
    pub effect_ids: Vec<u8>,
    pub effect_types: Vec<DeviceTypeId>,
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
        spec.pads = DrumRackSpec::empty_grid(spec.rack_id, 36, 16)
            .map_err(|_| DrumRackDropError("could not initialize drum rack pads"))?
            .pads;
    }
    Ok(spec)
}

// Keep original identifiers, order and custom mappings. Fill only missing
// pitches, deterministically, so a displayed target survives worker handoff.
fn fill_grid(spec: &mut DrumRackSpec) -> Result<(), DrumRackDropError> {
    if spec.pads.len() == 128 {
        return Ok(());
    }
    let blank = DrumRackSpec::empty_grid(spec.rack_id, 0, 128)
        .map_err(|_| DrumRackDropError("invalid drum grid"))?;
    let used: std::collections::BTreeSet<_> = spec
        .pads
        .iter()
        .flat_map(|p| [p.pad_id, p.device_id])
        .collect();
    let mut available = (1..=512)
        .filter_map(NonZeroU64::new)
        .filter(|n| !used.contains(n));
    let mut next_id = || {
        available
            .next()
            .ok_or(DrumRackDropError("drum pad ids exhausted"))
    };
    for mut pad in blank.pads {
        if spec.pads.iter().any(|p| p.receive_note == pad.receive_note) {
            continue;
        }
        pad.pad_id = next_id()?;
        pad.device_id = next_id()?;
        spec.pads.push(pad);
    }
    Ok(())
}

/// All playable slots in ascending pitch order without modifying the project.
pub fn full_grid(state: &NativeDeviceState) -> Result<Vec<DrumRackPadSummary>, DrumRackDropError> {
    let mut spec = editable_rack(state)?;
    fill_grid(&mut spec)?;
    spec.pads.sort_unstable_by_key(|p| p.receive_note);
    Ok(summaries(&spec))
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
    if spec.pad_by_id(pad_id).is_none() && child.is_some() {
        fill_grid(&mut spec)?;
    }
    if child.is_none()
        && let Some(pad) = spec.pads.iter_mut().find(|p| p.pad_id == pad_id)
    {
        pad.muted = false;
        pad.soloed = false;
        pad.color = 0;
    }
    spec.set_pad_state(pad_id, child)
        .map_err(|_| DrumRackDropError("invalid drum rack pad or instrument"))?;
    if let Some(name) = name.filter(|s| !s.trim().is_empty()) {
        spec.rename_pad(pad_id, truncate_pad_name(name))
            .map_err(|_| DrumRackDropError("invalid drum rack pad name"))?;
    }
    encode_edit(&spec, rack_state)
}

/// Keep the receiving key and slot identity fixed. Moving onto another
/// populated pad swaps the complete sound, so nothing is silently lost.
pub fn transfer_pad(
    state: &NativeDeviceState,
    source: NonZeroU64,
    destination: NonZeroU64,
    copy: bool,
) -> Result<NativeDeviceState, DrumRackDropError> {
    let mut spec = editable_rack(state)?;
    if spec.pad_by_id(destination).is_none() {
        fill_grid(&mut spec)?;
    }
    let locate = |id| {
        spec.pads
            .iter()
            .position(|p| p.pad_id == id)
            .ok_or(DrumRackDropError("missing drum pad"))
    };
    let from = locate(source)?;
    let to = locate(destination)?;
    if from == to || spec.pads[from].state.is_none() {
        return Err(DrumRackDropError("choose a different, loaded source pad"));
    }
    let source_pad = spec.pads[from].clone();
    let dest = spec.pads[to].clone();
    if copy && dest.state.is_some() {
        return Err(DrumRackDropError(
            "copy to an empty pad or drag without option to swap",
        ));
    }
    spec.pads[to] = hex_lattice::drum_rack::DrumRackPadSpec {
        pad_id: dest.pad_id,
        device_id: dest.device_id,
        receive_note: dest.receive_note,
        ..source_pad.clone()
    };
    if !copy {
        spec.pads[from] = hex_lattice::drum_rack::DrumRackPadSpec {
            pad_id: source_pad.pad_id,
            device_id: source_pad.device_id,
            receive_note: source_pad.receive_note,
            name: if dest.state.is_none() {
                format!("pad {}", from + 1)
            } else {
                dest.name
            },
            ..dest
        };
    }
    encode_edit(&spec, state)
}

#[derive(Clone, Copy, Debug)]
pub enum PadGroupEdit {
    Mute(bool),
    Solo(bool),
    Color(u8),
}

/// Apply a selection in one validated history command.
pub fn edit_group(
    state: &NativeDeviceState,
    notes: u128,
    edit: PadGroupEdit,
) -> Result<NativeDeviceState, DrumRackDropError> {
    let mut spec = editable_rack(state)?;
    let mut changed = false;
    for pad in &mut spec.pads {
        if notes & (1u128 << pad.receive_note) == 0 || pad.state.is_none() {
            continue;
        }
        match edit {
            PadGroupEdit::Mute(value) => pad.muted = value,
            PadGroupEdit::Solo(value) => pad.soloed = value,
            PadGroupEdit::Color(value) => pad.color = value,
        }
        changed = true;
    }
    if !changed {
        return Err(DrumRackDropError("select a loaded drum pad"));
    }
    encode_edit(&spec, state)
}

pub fn rename_pad(
    state: &NativeDeviceState,
    id: NonZeroU64,
    name: &str,
) -> Result<NativeDeviceState, DrumRackDropError> {
    let mut spec = editable_rack(state)?;
    if name.chars().any(char::is_control)
        || name.trim().is_empty()
        || name.len() > hex_lattice::drum_rack::DRUM_RACK_MAX_PAD_NAME_BYTES
    {
        return Err(DrumRackDropError("enter a pad name of 1–48 bytes"));
    }
    spec.rename_pad(id, name.trim())
        .map_err(|_| DrumRackDropError("invalid pad name"))?;
    encode_edit(&spec, state)
}

/// A single, atomic edit to an existing pad. The outer rack retains asset custody.
#[derive(Clone, Copy, Debug)]
pub enum PadEdit {
    Effect(u8, EffectEdit),
    Sampler(crate::device_view::SamplerParameter, f64),
    Gain(f32),
    Choke(u8),
    Auxiliary(bool),
    Parameter(
        hex_lattice_contract::ParameterId,
        hex_lattice_contract::ParameterValue,
    ),
}

pub struct EffectEditor {
    pub state: NativeDeviceState,
    pub id: u8,
    pub bypassed: bool,
    pub device: crate::device_view::NativeDeviceView,
}

/// Selected pad controls, including state-dependent instrument descriptors.
pub struct PadEditor {
    pub effects: Vec<EffectEditor>,
    pub child: NativeDeviceState,
    pub gain: f32,
    pub choke: u8,
    pub auxiliary: bool,
    pub instrument: crate::device_view::NativeDeviceView,
}

pub fn pad_editor(
    state: &NativeDeviceState,
    id: NonZeroU64,
) -> Result<PadEditor, DrumRackDropError> {
    let spec = editable_rack(state)?;
    let pad = spec
        .pad_by_id(id)
        .ok_or(DrumRackDropError("missing drum pad"))?;
    let child = pad
        .state
        .as_ref()
        .ok_or(DrumRackDropError("empty drum pad"))?;
    let instrument = crate::device_view::native_device_view_for_class(
        crate::device_view::NativeDeviceClass::Instrument,
        child,
    )
    .map_err(|_| DrumRackDropError("cannot read pad instrument"))?;
    let effects = pad
        .effects
        .iter()
        .map(|fx| {
            let device = crate::device_view::native_device_view_for_class(
                crate::device_view::NativeDeviceClass::Effect,
                &fx.state,
            )
            .map_err(|_| DrumRackDropError("cannot read pad effect"))?;
            Ok(EffectEditor {
                state: fx.state.clone(),
                id: fx.id.get(),
                bypassed: fx.bypassed,
                device,
            })
        })
        .collect::<Result<_, DrumRackDropError>>()?;
    Ok(PadEditor {
        effects,
        child: child.clone(),
        gain: pad.gain,
        choke: pad.choke_group.map_or(0, std::num::NonZeroU8::get),
        auxiliary: pad.output_port == hex_lattice::multi_output::NativeOutputPortId::AUX_STEREO,
        instrument,
    })
}

pub fn edit_pad(
    state: &NativeDeviceState,
    id: NonZeroU64,
    edit: PadEdit,
) -> Result<NativeDeviceState, DrumRackDropError> {
    use hex_lattice::multi_output::NativeOutputPortId;
    let mut spec = editable_rack(state)?;
    let pad = spec
        .pads
        .iter_mut()
        .find(|p| p.pad_id == id)
        .ok_or(DrumRackDropError("missing drum pad"))?;
    let child = pad
        .state
        .as_mut()
        .ok_or(DrumRackDropError("empty drum pad"))?;
    match edit {
        PadEdit::Effect(slot, edit) => effects::edit(&mut pad.effects, slot, edit)?,
        PadEdit::Sampler(parameter, value) => {
            *child =
                crate::device_view::patch_sampler_parameter_on_control(parameter, child, value)
                    .map_err(|error| DrumRackDropError(error.message()))?;
        }
        PadEdit::Gain(gain) => pad.gain = gain,
        PadEdit::Choke(group) => pad.choke_group = std::num::NonZeroU8::new(group),
        PadEdit::Auxiliary(aux) => {
            pad.output_port = if aux {
                NativeOutputPortId::AUX_STEREO
            } else {
                NativeOutputPortId::MAIN_STEREO
            }
        }
        PadEdit::Parameter(key, value) => {
            let registry = crate::native_leaf_instrument_registry()
                .map_err(|_| DrumRackDropError("instrument registry unavailable"))?;
            let definition = registry
                .definition(child.type_id())
                .ok_or(DrumRackDropError("missing pad instrument"))?;
            if !definition.parameter_enabled(child, key).unwrap_or(false) {
                return Err(DrumRackDropError("pad parameter unavailable"));
            }
            *child = registry
                .patch_parameter(child, key, value)
                .map_err(|_| DrumRackDropError("invalid pad parameter"))?;
        }
    }
    encode_edit(&spec, state)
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
    Ok(summaries(&spec))
}
fn summaries(spec: &DrumRackSpec) -> Vec<DrumRackPadSummary> {
    spec.pads
        .iter()
        .map(|pad| DrumRackPadSummary {
            pad_id: pad.pad_id,
            name: pad.name.clone(),
            receive_note: pad.receive_note,
            play_note: pad.play_note,
            muted: pad.muted,
            soloed: pad.soloed,
            color: pad.color,
            sample_key: pad
                .state
                .as_ref()
                .and_then(|s| s.asset_references().first())
                .map(|r| r.asset.value()),
            occupied_type: pad.state.as_ref().map(NativeDeviceState::type_id),
            effect_types: pad.effects.iter().map(|fx| fx.state.type_id()).collect(),
            effect_ids: pad.effects.iter().map(|fx| fx.id.get()).collect(),
            has_sample_asset: pad
                .state
                .as_ref()
                .is_some_and(|s| !s.asset_references().is_empty()),
        })
        .collect()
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
    let sampler_state = pad_sampler(asset_key_raw, source_frames)?;
    replace_pad(rack_state, pad_id, Some(sampler_state), pad_name)
}

/// One-shot settings shared by channel and embedded pad imports. The project
/// binds a newly allocated asset only after the load has been admitted.
pub fn pad_sampler_template(
    source_frames: u64,
) -> Result<(NativeDeviceState, DeviceAssetSlot), DrumRackDropError> {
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
    let state = sampler
        .to_native()
        .map_err(|_| DrumRackDropError("could not encode sampler state"))?;
    Ok((state, slot))
}

/// Bind an already registered sample, without decoding it or creating another asset.
pub fn pad_sampler(
    asset_key_raw: u64,
    source_frames: u64,
) -> Result<NativeDeviceState, DrumRackDropError> {
    let (state, slot) = pad_sampler_template(source_frames)?;
    let asset_key =
        DeviceAssetKey::new(asset_key_raw).map_err(|_| DrumRackDropError("invalid asset key"))?;
    state
        .with_asset_references(vec![DeviceAssetReference {
            slot,
            asset: asset_key,
        }])
        .map_err(|_| DrumRackDropError("could not bind sampler asset reference"))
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
    fn pad_edits_are_isolated_and_validated() {
        let id = NonZeroU64::MIN;
        let empty = default_drum_rack_with_empty_pads(id, 36, 2).unwrap();
        assert!(edit_pad(&empty, id, PadEdit::Gain(1.0)).is_err());
        let kit = build_pad_instrument_state(
            &empty,
            id,
            DeviceTypeId::from_static("hex.instrument.operator"),
            Some("bell"),
        )
        .unwrap();
        let other = NonZeroU64::new(2).unwrap();
        let kit = build_pad_sampler_state(&kit, other, 23, 800, Some("kick")).unwrap();
        let initial = pad_editor(&kit, id).unwrap();
        use crate::device_view::{SamplerParameter, sampler_parameter_value_on_control};
        let trim = PadEdit::Sampler(SamplerParameter::StartFrame, 42.);
        assert!(edit_pad(&kit, id, trim).is_err());
        let trimmed = edit_pad(&kit, other, trim).unwrap();
        let sampler = pad_editor(&trimmed, other).unwrap();
        assert_eq!(
            sampler_parameter_value_on_control(SamplerParameter::StartFrame, &sampler.child)
                .unwrap(),
            42.
        );
        assert_eq!(trimmed.asset_references(), kit.asset_references());
        assert_eq!(pad_editor(&trimmed, id).unwrap().child, initial.child);
        let index = 1; // Vector's operator one level
        let key = initial.instrument.parameters[index].descriptor.id;
        let mut edited = kit.clone();
        for change in [
            PadEdit::Gain(0.5),
            PadEdit::Choke(3),
            PadEdit::Auxiliary(true),
            PadEdit::Parameter(key, hex_lattice_contract::ParameterValue::Float(0.25)),
        ] {
            edited = edit_pad(&edited, id, change).unwrap();
        }
        let after = pad_editor(&edited, id).unwrap();
        assert_eq!((after.gain, after.choke, after.auxiliary), (0.5, 3, true));
        assert_eq!(
            after.instrument.parameters[index].value,
            hex_lattice_contract::ParameterValue::Float(0.25)
        );
        assert_eq!(edited.asset_references(), kit.asset_references());
        assert_eq!(
            DrumRackSpec::decode_state(&edited).unwrap().pads[1],
            DrumRackSpec::decode_state(&kit).unwrap().pads[1]
        );
        for invalid in [
            PadEdit::Gain(f32::NAN),
            PadEdit::Choke(17),
            PadEdit::Parameter(key, hex_lattice_contract::ParameterValue::Bool(true)),
        ] {
            assert!(edit_pad(&edited, id, invalid).is_err());
        }
    }

    #[test]
    fn move_swap_copy_and_edit_group_preserve_slots_assets_and_history_source() {
        let id = NonZeroU64::MIN;
        let kit = default_drum_rack_with_empty_pads(id, 36, 3).unwrap();
        let kit = build_pad_sampler_state(&kit, id, 23, 800, Some("kick")).unwrap();
        let pads = pad_summaries(&kit).unwrap();
        let second = pads[1].pad_id;
        let third = pads[2].pad_id;
        let copied = transfer_pad(&kit, id, second, true).unwrap();
        assert!(transfer_pad(&copied, id, second, true).is_err());
        let named = rename_pad(&copied, second, "layer").unwrap();
        let moved = transfer_pad(&named, second, third, false).unwrap();
        let swapped = transfer_pad(&moved, id, third, false).unwrap();
        let mask = (1u128 << 36) | (1u128 << 38);
        let mut next = swapped;
        for edit in [
            PadGroupEdit::Color(3),
            PadGroupEdit::Mute(true),
            PadGroupEdit::Solo(true),
        ] {
            next = edit_group(&next, mask, edit).unwrap();
        }
        let result = pad_summaries(&next).unwrap();
        assert_eq!(result[0].name, "layer");
        assert_eq!(result[2].name, "kick");
        assert_eq!(pads[1], result[1]);
        for i in [0, 2] {
            assert_eq!(result[i].pad_id, pads[i].pad_id);
            assert_eq!(result[i].sample_key, Some(23));
            assert_eq!(result[i].color, 3);
            assert!(result[i].muted && result[i].soloed);
        }
        assert_eq!(pad_summaries(&kit).unwrap(), pads);
        assert!(edit_group(&next, mask, PadGroupEdit::Color(9)).is_err());
    }

    #[test]
    fn expanding_sparse_kit_preserves_mapping_names_and_assets() {
        let mut old = DrumRackSpec::empty_grid(NonZeroU64::MIN, 35, 2).unwrap();
        old.pads[0].receive_note = 88;
        old.pads[0].device_id = NonZeroU64::new(500).unwrap();
        let kick = old.pads[0].pad_id;
        let kit =
            build_pad_sampler_state(&old.encode_state().unwrap(), kick, 23, 800, Some("kick"))
                .unwrap();
        let grid = full_grid(&kit).unwrap();
        assert_eq!(grid[88].pad_id, kick);
        assert_eq!(pad_summaries(&kit).unwrap().len(), 2);
        let mut next = kit.clone();
        for note in [0, 127] {
            next = build_pad_instrument_state(
                &next,
                grid[note].pad_id,
                crate::TEST_INSTRUMENT_TYPE_ID,
                None,
            )
            .unwrap();
        }
        let result = full_grid(&next).unwrap();
        assert_eq!(result[88], grid[88]);
        assert_eq!(kit.asset_references(), next.asset_references());
        assert_eq!(
            result.iter().filter(|p| p.occupied_type.is_some()).count(),
            3
        );
        assert_eq!(
            DrumRackSpec::decode_state(&next).unwrap().pads[0].device_id,
            old.pads[0].device_id
        );
    }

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
            crate::TEST_INSTRUMENT_TYPE_ID,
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
            crate::TEST_INSTRUMENT_TYPE_ID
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
            build_pad_instrument_state(&base, pad_id, crate::TEST_INSTRUMENT_TYPE_ID, Some("Lead"))
                .unwrap();
        assert_eq!(with_instrument.input_gain_millidb(), -450);
        assert_eq!(with_instrument.output_gain_millidb(), 300);

        let with_sampler = build_pad_sampler_state(&base, pad_id, 77, 1024, Some("Kick")).unwrap();
        assert_eq!(with_sampler.input_gain_millidb(), -450);
        assert_eq!(with_sampler.output_gain_millidb(), 300);
    }
}
