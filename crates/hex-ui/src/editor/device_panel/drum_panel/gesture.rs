//! Compound editor gestures preview from the normal coalescer. Only the
//! terminal state goes to the worker, addressed to the enclosing rack.
use super::*;
use hex_session::device_gesture::{
    DeviceParameterSnapshot, GesturePhase, GestureSnapshot, GestureTarget,
};

pub(in crate::editor) fn pump(view: &mut EditorView) -> Option<bool> {
    let panel = &mut view.device_panel;
    if panel.drum_voice.is_none() && panel.drum_chain.gesture.is_none() {
        return None;
    }
    let snapshot = panel.gesture.snapshot()?;
    let device = match snapshot.target {
        GestureTarget::DeviceParameter { device, .. }
        | GestureTarget::DeviceParameterPair { device, .. }
        | GestureTarget::DeviceParameterSnapshot { device }
        | GestureTarget::EqNodeCreation { device } => device,
        _ => return None,
    };
    let address = match panel.drum_chain.gesture {
        Some((key, address)) if key == snapshot.key => address,
        _ => {
            let address = voice::address(view, device)?;
            view.device_panel.drum_chain.gesture = Some((snapshot.key, address));
            address
        }
    };
    let valid = address.current(view, device);
    let terminal = view.device_panel.gesture.terminal();
    if valid && terminal.is_none() {
        return Some(false);
    }
    view.device_panel.gesture.reset();
    view.device_panel.drum_chain.gesture = None;
    if valid && matches!(terminal, Some((GesturePhase::Commit, _))) {
        let model = voice::model(view, device)?;
        match patch(model.state(), address.slot, snapshot) {
            Ok(next) if next != *model.state() => {
                voice::submit_state(view, device, next);
            }
            Ok(_) => {}
            Err(reason) => view.error = Some(reason.into()),
        }
    }
    crate::editor::device_gesture::release_deferred(
        &mut view.pending_requests,
        &mut view.device_panel.gesture_barriers,
    );
    Some(true)
}

fn patch(
    state: &NativeDeviceState,
    slot: u8,
    s: GestureSnapshot,
) -> Result<NativeDeviceState, &'static str> {
    const INVALID: &str = "invalid drum pad editor change";
    if let Some(creation) = s.creation {
        let mut eq = hex_devices::eq::EqState::decode(state).map_err(|_| INVALID)?;
        eq.add(creation.node).map_err(|_| INVALID)?;
        return eq
            .encode()
            .and_then(|next| next.with_host_metadata_from(state))
            .map_err(|_| INVALID);
    }
    let params = match s.target {
        GestureTarget::DeviceParameter { parameter, .. } => {
            DeviceParameterSnapshot::new(&[(parameter, s.value)]).map_err(|_| INVALID)?
        }
        GestureTarget::DeviceParameterPair { first, second, .. } => {
            DeviceParameterSnapshot::new(&[
                (first, s.value),
                (second, s.secondary_value.ok_or(INVALID)?),
            ])
            .map_err(|_| INVALID)?
        }
        _ => s.parameters.ok_or(INVALID)?,
    };
    if slot == 0 {
        hex_devices::native_leaf_instrument_registry()
            .and_then(|r| r.patch_parameters(state, &params))
    } else {
        hex_devices::native_registry().and_then(|r| r.patch_parameters(state, &params))
    }
    .map_err(|_| INVALID)
}
