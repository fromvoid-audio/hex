use super::*;
use hex_devices::utility::parameter as p;
use hex_lattice_contract::ParameterId;

fn value(view: &EditorView, device: DeviceId, id: ParameterId) -> ParameterValue {
    let device = view.state.as_ref().unwrap().project.device(device).unwrap();
    hex_engine::native_device_parameter_for_class(NativeDeviceClass::Effect, device.state(), id)
        .unwrap()
}

fn headphones(visual: &mut VisualTestContext, device: DeviceId) -> gpui::Point<gpui::Pixels> {
    visual
        .debug_bounds(Box::leak(
            format!("utility-bass-mono-audition-{}", device.value()).into_boxed_str(),
        ))
        .expect("headphones")
        .center()
}

#[gpui::test]
fn utility_mono_and_mute_gate_pointer_and_accessible_controls(cx: &mut TestAppContext) {
    let (service, state, track, device, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let pos = |visual: &mut VisualTestContext, id: ParameterId| {
        visual
            .debug_bounds(Box::leak(
                format!("device-{}-parameter-{}", device.value(), id.value()).into_boxed_str(),
            ))
            .expect("switch")
            .center()
    };
    let mono = pos(&mut visual, p::MONO);
    let mute = pos(&mut visual, p::MUTE);
    let bass = pos(&mut visual, p::BASS_MONO);
    let audition = headphones(&mut visual, device);
    for (position, parameter, on) in [
        (bass, p::BASS_MONO, true),
        (mono, p::MONO, true),
        (mute, p::MUTE, true),
        (mute, p::MUTE, false),
        (mono, p::MONO, false),
    ] {
        visual.simulate_click(position, Modifiers::default());
        pump_until(&editor, cx, |view| {
            value(view, device, parameter) == ParameterValue::Bool(on)
                && view.worker_requests_pending == 0
        });
        visual.run_until_parked();
        let (folded, muted) = editor.read_with(cx, |v, _| {
            (
                value(v, device, p::MONO) == ParameterValue::Bool(true),
                value(v, device, p::MUTE) == ParameterValue::Bool(true),
            )
        });
        for parameter in [
            p::WIDTH,
            p::GAIN,
            p::BALANCE,
            p::BASS_MONO_CUTOFF,
            p::BASS_MONO,
            p::CHANNEL,
            p::INVERT_LEFT,
            p::INVERT_RIGHT,
            p::MONO,
            p::DC_REMOVE,
            p::MUTE,
        ] {
            let id = editor.read_with(cx, |v, _| {
                let key = ParameterKey { device, parameter };
                let entity = match &v.device_panel.controls[&key] {
                    ParameterControl::Bool { entity, .. } => entity.entity_id(),
                    ParameterControl::Float { entity, .. } => entity.entity_id(),
                    ParameterControl::Choice { entity, .. } => entity.entity_id(),
                };
                gpui::AccessibilityId(entity.as_u64())
            });
            let enabled = visual.update(|w, _| {
                w.accessibility_nodes()
                    .find(|n| n.descriptor.id == id)
                    .expect("Mix parameter")
                    .descriptor
                    .enabled
            });
            let stereo_only = matches!(parameter, p::WIDTH | p::BASS_MONO | p::BASS_MONO_CUTOFF);
            assert_eq!(
                enabled,
                parameter == p::MUTE || !(muted || folded && stereo_only),
                "{parameter:?}"
            );
        }
        if folded || muted {
            visual.simulate_click(bass, Modifiers::default());
            visual.simulate_mouse_down(audition, MouseButton::Left, Modifiers::default());
            editor.read_with(cx, |v, _| {
                assert!(v.device_panel.gesture.snapshot().is_none());
                assert_eq!(v.worker_requests_pending, 0);
            });
            visual.simulate_mouse_up(audition, MouseButton::Left, Modifiers::default());
        }
        editor.read_with(cx, |v, _| {
            assert_eq!(value(v, device, p::BASS_MONO), ParameterValue::Bool(true))
        });
    }
}

#[gpui::test]
fn utility_headphones_only_commit_the_dragged_frequency(cx: &mut TestAppContext) {
    let (service, state, track, device, _, _) = actor_utility_fixture();
    let revision = state.revision;
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let start = headphones(&mut visual, device);
    let outside = start - point(px(60.), px(10.));
    for drag in [false, true] {
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(cx, |view, _| {
            let preview = view
                .device_panel
                .gesture
                .snapshot()
                .expect("press starts preview");
            let values = preview.parameters.unwrap();
            assert!(
                values
                    .entries()
                    .contains(&(p::BASS_MONO_AUDITION, ParameterValue::Bool(true)))
            );
            assert_eq!(
                value(view, device, p::BASS_MONO_AUDITION),
                ParameterValue::Bool(false)
            );
        });
        if drag {
            visual.simulate_mouse_move(outside, Some(MouseButton::Left), Modifiers::default());
        }
        visual.simulate_mouse_up(outside, MouseButton::Left, Modifiers::default());
        pump_until(&editor, cx, |view| {
            view.device_panel.gesture.snapshot().is_none()
                && view.worker_requests_pending == 0
                && view.device_panel.gesture_barriers.is_empty()
        });
        visual.run_until_parked();
        editor.read_with(cx, |view, _| {
            assert_eq!(
                value(view, device, p::BASS_MONO_AUDITION),
                ParameterValue::Bool(false)
            );
            assert_eq!(
                value(view, device, p::BASS_MONO),
                ParameterValue::Bool(false)
            );
            assert_eq!(
                value(view, device, p::BASS_MONO_CUTOFF),
                ParameterValue::Float(if drag { 230. } else { 200. })
            );
            if !drag {
                assert_eq!(view.state.as_ref().unwrap().revision, revision);
            }
        });
    }
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |v| {
        value(v, device, p::BASS_MONO_CUTOFF) == ParameterValue::Float(200.)
    });
}

#[gpui::test]
fn utility_keyboard_audition_cancels_on_escape_and_mono(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, device, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let mono = visual
        .debug_bounds(Box::leak(
            format!("device-{}-parameter-7", device.value()).into_boxed_str(),
        ))
        .unwrap()
        .center();
    let key = gpui::Keystroke::parse("space").unwrap();
    for fold in [false, true] {
        let focus = editor.read_with(cx, |v, _| v.device_panel.audition_focus[&device].clone());
        visual.update(|window, _| focus.focus(window));
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: key.clone(),
            is_held: false,
        });
        visual.simulate_keystrokes("up");
        visual.run_until_parked();
        editor.read_with(cx, |view, _| {
            let parameters = view
                .device_panel
                .gesture
                .snapshot()
                .unwrap()
                .parameters
                .unwrap();
            assert!(
                parameters
                    .entries()
                    .contains(&(p::BASS_MONO_CUTOFF, ParameterValue::Float(205.0)))
            );
        });
        if fold {
            visual.simulate_click(mono, Modifiers::default());
        } else {
            visual.simulate_keystrokes("escape");
        }
        visual.simulate_event(gpui::KeyUpEvent {
            keystroke: key.clone(),
        });
        pump_until(&editor, cx, |v| {
            v.device_panel.gesture.snapshot().is_none()
                && v.worker_requests_pending == 0
                && v.device_panel.gesture_barriers.is_empty()
        });
        editor.read_with(cx, |v, _| {
            assert_eq!(value(v, device, p::MONO), ParameterValue::Bool(fold));
            assert_eq!(
                value(v, device, p::BASS_MONO_CUTOFF),
                ParameterValue::Float(200.0)
            );
            assert_eq!(
                value(v, device, p::BASS_MONO_AUDITION),
                ParameterValue::Bool(false)
            );
        });
        visual.run_until_parked();
    }
}
