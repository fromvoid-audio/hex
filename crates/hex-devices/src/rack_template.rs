//! Build standalone rack defaults from built-in leaves only. A template cannot
//! implicitly load another package or assign hardware. After insertion, normal
//! rack edits can add approved devices and the project pins their state.
use hex_lattice::{
    drum_rack::{DrumRackSpec, PadEffect, validate_pad_effect},
    midi_rack::MidiRackSpec,
};
use hex_lattice_contract::{
    DeviceContractError as Error, DeviceTypeId, EXTERNAL_AUDIO_EFFECT_TYPE_ID,
    EXTERNAL_INSTRUMENT_TYPE_ID, NativeDeviceState,
};
use std::num::{NonZeroU8, NonZeroU64};

pub fn midi_rack(branches: [(Option<&str>, bool); 2]) -> Result<NativeDeviceState, Error> {
    let mut rack = MidiRackSpec::default();
    for (branch, (processor, bypassed)) in rack.branches.iter_mut().zip(branches) {
        branch.bypassed = bypassed;
        if let Some(processor) = processor {
            let id = DeviceTypeId::new(processor)?;
            let definition = crate::BUILTIN_LEAF_MIDI_PROCESSORS
                .iter()
                .find(|d| d.type_id() == id)
                .ok_or(Error::InvalidDescriptor)?;
            branch.state = Some(definition.default_state()?);
        }
    }
    rack.encode_state()
}

pub struct DrumPad<'a> {
    pub instrument: &'a str,
    pub play_note: u8,
    pub effects: &'a [String],
}

pub fn drum_rack<'a>(
    base_note: u8,
    pads: impl ExactSizeIterator<Item = Option<DrumPad<'a>>>,
) -> Result<NativeDeviceState, Error> {
    let mut rack = DrumRackSpec::empty_grid(NonZeroU64::MIN, base_note, pads.len())?;
    let effects = crate::native_registry()?;
    for (pad, settings) in rack.pads.iter_mut().zip(pads) {
        let Some(settings) = settings else { continue };
        let id = DeviceTypeId::new(settings.instrument)?;
        let instrument = crate::BUILTIN_LEAF_INSTRUMENTS
            .iter()
            .find(|d| d.type_id() == id && id != EXTERNAL_INSTRUMENT_TYPE_ID)
            .ok_or(Error::InvalidDescriptor)?;
        pad.state = Some(instrument.default_state()?);
        pad.play_note = settings.play_note;
        for (index, name) in settings.effects.iter().enumerate() {
            let id = DeviceTypeId::new(name)?;
            let definition = crate::BUILTIN_NATIVE_DEVICES
                .iter()
                .find(|d| d.type_id() == id && id != EXTERNAL_AUDIO_EFFECT_TYPE_ID)
                .ok_or(Error::InvalidDescriptor)?;
            let effect = PadEffect {
                id: u8::try_from(index + 1)
                    .ok()
                    .and_then(NonZeroU8::new)
                    .ok_or(Error::InvalidId)?,
                state: definition.default_state()?,
                bypassed: false,
            };
            validate_pad_effect(effects, &effect)?;
            pad.effects.push(effect);
        }
    }
    rack.encode_state()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn standalone_racks_keep_branch_and_pad_routing() {
        let midi = midi_rack([
            (Some("hex.midi.pitch"), false),
            (Some("hex.midi.velocity"), true),
        ])
        .unwrap();
        let rack = MidiRackSpec::decode_state(&midi).unwrap();
        assert!(rack.branches[1].bypassed);
        assert_eq!(
            rack.branches[0].state.as_ref().unwrap().type_id(),
            crate::midi_pitch::PITCH_TYPE_ID
        );
        let effects = ["hex.utility".into()];
        let drum = drum_rack(
            36,
            [
                None,
                Some(DrumPad {
                    instrument: "hex.instrument.operator",
                    play_note: 48,
                    effects: &effects,
                }),
            ]
            .into_iter(),
        )
        .unwrap();
        let rack = DrumRackSpec::decode_and_migrate_state(&drum).unwrap();
        assert!(rack.pads[0].state.is_none());
        assert_eq!(rack.pads[1].receive_note, 37);
        assert_eq!(rack.pads[1].play_note, 48);
        assert_eq!(
            rack.pads[1].effects[0].state.type_id(),
            crate::utility::UTILITY_TYPE_ID
        );
    }
    #[test]
    fn standalone_racks_reject_non_leaf_and_hardware_children() {
        for name in ["hex.rack.midi", "example.unknown"] {
            assert!(midi_rack([(Some(name), false), (None, true)]).is_err());
        }
        for (instrument, effect) in [
            ("hex.rack.drum", "hex.utility"),
            ("hex.external_instrument", "hex.utility"),
            ("hex.instrument.operator", "hex.external_audio_effect"),
        ] {
            assert!(
                drum_rack(
                    36,
                    [Some(DrumPad {
                        instrument,
                        play_note: 48,
                        effects: &[effect.into()]
                    })]
                    .into_iter()
                )
                .is_err()
            );
        }
    }
}
