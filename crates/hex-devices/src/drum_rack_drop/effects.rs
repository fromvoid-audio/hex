use super::*;
use hex_lattice::drum_rack::{MAX_PAD_EFFECTS, PadEffect, validate_pad_effect};
use hex_lattice_contract::{ParameterId, ParameterValue};
use std::num::NonZeroU8;

#[derive(Clone, Copy, Debug)]
pub enum EffectEdit {
    Parameter(ParameterId, ParameterValue),
    Bypass,
    Remove,
    Duplicate,
    Move(usize),
}

fn next_id(chain: &[PadEffect]) -> Result<NonZeroU8, DrumRackDropError> {
    (1..=MAX_PAD_EFFECTS as u8)
        .filter_map(NonZeroU8::new)
        .find(|id| chain.iter().all(|effect| effect.id != *id))
        .ok_or(DrumRackDropError("a pad can hold up to eight effects"))
}

pub fn insert_effect(
    state: &NativeDeviceState,
    id: NonZeroU64,
    effect: NativeDeviceState,
    index: usize,
) -> Result<NativeDeviceState, DrumRackDropError> {
    let mut spec = editable_rack(state)?;
    let pad = spec
        .pads
        .iter_mut()
        .find(|p| p.pad_id == id && p.state.is_some())
        .ok_or(DrumRackDropError(
            "load a pad instrument before adding effects",
        ))?;
    let effect = PadEffect {
        id: next_id(&pad.effects)?,
        bypassed: false,
        state: effect,
    };
    validate_pad_effect(
        crate::native_registry().map_err(|_| DrumRackDropError("effect registry unavailable"))?,
        &effect,
    )
    .map_err(|_| DrumRackDropError("this effect does not support drum pads"))?;
    pad.effects.insert(index.min(pad.effects.len()), effect);
    encode_edit(&spec, state)
}

pub(super) fn edit(
    chain: &mut Vec<PadEffect>,
    slot: u8,
    edit: EffectEdit,
) -> Result<(), DrumRackDropError> {
    let i = chain
        .iter()
        .position(|fx| fx.id.get() == slot)
        .ok_or(DrumRackDropError("missing pad effect"))?;
    match edit {
        EffectEdit::Parameter(key, value) => {
            let registry = crate::native_registry()
                .map_err(|_| DrumRackDropError("effect registry unavailable"))?;
            let old = &chain[i].state;
            if !registry
                .definition(old.type_id())
                .is_some_and(|d| d.parameter_enabled(old, key).unwrap_or(false))
            {
                return Err(DrumRackDropError("effect parameter unavailable"));
            }
            chain[i].state = registry
                .patch_parameter(old, key, value)
                .map_err(|_| DrumRackDropError("invalid effect parameter"))?;
        }
        EffectEdit::Bypass => chain[i].bypassed = !chain[i].bypassed,
        EffectEdit::Remove => {
            chain.remove(i);
        }
        EffectEdit::Duplicate => {
            let id = next_id(chain)?;
            chain.insert(
                i + 1,
                PadEffect {
                    id,
                    ..chain[i].clone()
                },
            );
        }
        EffectEdit::Move(to) => {
            let effect = chain.remove(i);
            chain.insert(to.min(chain.len()), effect);
        }
    }
    Ok(())
}

/// Commit a native editor's compound edit without changing chain order or bypass.
pub fn replace_effect(
    state: &NativeDeviceState,
    pad: NonZeroU64,
    slot: u8,
    child: NativeDeviceState,
) -> Result<NativeDeviceState, DrumRackDropError> {
    let mut spec = editable_rack(state)?;
    let effect = spec
        .pads
        .iter_mut()
        .find(|p| p.pad_id == pad)
        .and_then(|p| p.effects.iter_mut().find(|fx| fx.id.get() == slot))
        .filter(|fx| fx.state.type_id() == child.type_id())
        .ok_or(DrumRackDropError("pad effect changed"))?;
    effect.state = child;
    validate_pad_effect(
        crate::native_registry().map_err(|_| DrumRackDropError("effect registry unavailable"))?,
        effect,
    )
    .map_err(|_| DrumRackDropError("unsupported pad effect settings"))?;
    encode_edit(&spec, state)
}

pub fn effect_state(
    state: &NativeDeviceState,
    pad: NonZeroU64,
    slot: u8,
) -> Option<NativeDeviceState> {
    let spec = editable_rack(state).ok()?;
    spec.pad_by_id(pad)?
        .effects
        .iter()
        .find(|f| f.id.get() == slot)
        .map(|fx| fx.state.clone())
}

#[test]
fn filter_edits_follow_the_insert_across_moves_and_pad_copies() {
    let pad = NonZeroU64::MIN;
    let empty = default_drum_rack_with_empty_pads(pad, 36, 2).unwrap();
    let filter = crate::native_registry()
        .unwrap()
        .default_state(crate::filter::TYPE_ID)
        .unwrap();
    assert!(insert_effect(&empty, pad, filter.clone(), 0).is_err());
    let dry =
        build_pad_instrument_state(&empty, pad, crate::SINE_INSTRUMENT_TYPE_ID, None).unwrap();
    let mut state = insert_effect(&dry, pad, filter.clone(), 0).unwrap();
    for change in [
        EffectEdit::Duplicate,
        EffectEdit::Parameter(
            crate::filter::parameter::CUTOFF,
            ParameterValue::Float(120.),
        ),
        EffectEdit::Bypass,
        EffectEdit::Move(1),
    ] {
        state = edit_pad(&state, pad, PadEdit::Effect(1, change)).unwrap();
    }
    let fx = pad_editor(&state, pad).unwrap().effects;
    assert_eq!((fx[0].id, fx[0].bypassed), (2, false));
    assert_eq!((fx[1].id, fx[1].bypassed), (1, true));
    assert_eq!(effect_state(&state, pad, 2).unwrap(), filter);
    assert_ne!(effect_state(&state, pad, 1).unwrap(), filter);
    let other = NonZeroU64::new(2).unwrap();
    let copied = transfer_pad(&state, pad, other, true).unwrap();
    let cleared = replace_pad(&copied, pad, None, None).unwrap();
    assert!(effect_state(&cleared, pad, 1).is_none());
    assert_eq!(
        effect_state(&cleared, other, 1),
        effect_state(&state, pad, 1)
    );
}
