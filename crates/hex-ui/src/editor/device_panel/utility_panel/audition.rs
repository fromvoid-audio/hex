//! The headphones borrow a preview, never a project toggle. Only a deliberate
//! cutoff adjustment leaves the preview via the normal manual edit barrier.
use super::*;
use gpui::{
    CursorStyle, FocusHandle, KeyDownEvent, KeyUpEvent, MouseMoveEvent, MouseUpEvent, Subscription,
    Window,
};
use hex_lattice_contract::DeviceParameterSnapshot;
use hex_session::device_gesture::GestureKey;

#[derive(Clone, Copy)]
pub(super) struct Settings {
    pub(super) bass: bool,
    pub(super) hz: f32,
    pub(super) listen: bool,
}

impl Settings {
    fn snapshot(self) -> Result<DeviceParameterSnapshot, &'static str> {
        DeviceParameterSnapshot::new(&[
            (BASS_MONO, ParameterValue::Bool(self.bass)),
            (BASS_MONO_CUTOFF, ParameterValue::Float(self.hz)),
            (BASS_MONO_AUDITION, ParameterValue::Bool(self.listen)),
        ])
        .map_err(|_| "bass audition unavailable")
    }
}

pub(in crate::editor::device_panel) struct Hold {
    device: DeviceId,
    key: GestureKey,
    original: f32,
    hz: f32,
    trigger: Option<String>,
    _blur: Subscription,
    _activation: Subscription,
}

fn owns(view: &EditorView, key: GestureKey) -> bool {
    key.generation == view.project_generation
        && !view.device_panel.gesture.has_pending_terminal()
        && view
            .device_panel
            .gesture
            .snapshot()
            .is_some_and(|s| s.key == key)
}

pub(in crate::editor::device_panel) fn cancel(view: &mut EditorView, cx: &mut Context<EditorView>) {
    if let Some(hold) = view.device_panel.bass_audition.take() {
        if owns(view, hold.key) {
            let _ = view.cancel_device_gesture();
        }
        cx.notify();
    }
}

fn release(view: &mut EditorView, key: GestureKey, cx: &mut Context<EditorView>) {
    let Some(hold) = &view.device_panel.bass_audition else {
        return;
    };
    if hold.key != key || !owns(view, key) {
        return;
    }
    let edit = (hold.hz != hold.original).then(|| {
        view.manual_device_parameter_request(
            hold.device,
            BASS_MONO_CUTOFF,
            ParameterValue::Float(hold.hz),
        )
    });
    cancel(view, cx);
    match edit {
        Some(Ok(request)) => {
            view.enqueue_device_barrier(request);
        }
        Some(Err(error)) => view.error = Some(error.into()),
        None => {}
    }
}

fn adjust(view: &mut EditorView, key: GestureKey, delta: f32, cx: &mut Context<EditorView>) {
    if !owns(view, key) {
        return;
    }
    let Some(hold) = &mut view.device_panel.bass_audition else {
        return;
    };
    let hz = (hold.hz + delta).clamp(50.0, 500.0);
    if hold.key != key || hold.hz == hz {
        return;
    }
    let preview = Settings {
        bass: true,
        listen: true,
        hz,
    };
    match preview
        .snapshot()
        .and_then(|s| view.device_panel.gesture.change_snapshot(s))
    {
        Ok(_) => {
            hold.hz = hz;
            view.pump_device_gesture();
            cx.notify();
        }
        Err(reason) => {
            cancel(view, cx);
            view.error = Some(reason.into());
        }
    }
}

fn begin(
    view: &mut EditorView,
    device: DeviceId,
    settings: Settings,
    trigger: Option<String>,
    focus: &FocusHandle,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) -> Option<GestureKey> {
    if view.device_panel.bass_audition.is_some() || !super::super::finalize_controls(view, cx) {
        return None;
    }
    let result = view.check_device_gesture_admission().and_then(|()| {
        let initial = settings.snapshot()?;
        let preview = Settings {
            bass: true,
            listen: true,
            ..settings
        }
        .snapshot()?;
        let client = &mut view.device_panel.gesture;
        let key = client.begin_preview_snapshot(view.project_generation, device, initial)?;
        if let Err(reason) = client.change_snapshot(preview) {
            client.cancel()?;
            view.pump_device_gesture();
            return Err(reason);
        }
        Ok(key)
    });
    let key = match result {
        Ok(key) => key,
        Err(reason) => {
            view.error = Some(reason.into());
            cx.notify();
            return None;
        }
    };
    view.device_panel.select_only(Some(device));
    focus.focus(window);
    view.device_panel.bass_audition = Some(Hold {
        device,
        key,
        trigger,
        original: settings.hz,
        hz: settings.hz,
        _blur: cx.on_blur(focus, window, |view, _, cx| cancel(view, cx)),
        _activation: cx.observe_window_activation(window, |view, window, cx| {
            if !window.is_window_active() {
                cancel(view, cx);
            }
        }),
    });
    view.pump_device_gesture();
    cx.notify();
    Some(key)
}

fn capture(
    view: &mut EditorView,
    key: GestureKey,
    down: &MouseDownEvent,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    let owner = cx.weak_entity();
    let cancelled = owner.clone();
    let mut last = down.position.y;
    if !window.capture_pointer(
        cx.entity_id(),
        MouseButton::Left,
        CursorStyle::PointingHand,
        move |event, _, cx| {
            let _ = owner.update(cx, |view, cx| {
                if let Some(moved) = event.downcast_ref::<MouseMoveEvent>() {
                    let step = if moved.modifiers.shift { 0.3 } else { 3.0 };
                    adjust(view, key, f32::from(last - moved.position.y) * step, cx);
                    last = moved.position.y;
                } else if event.is::<MouseUpEvent>() {
                    release(view, key, cx);
                }
            });
        },
        move |_, cx| {
            let _ = cancelled.update(cx, |view, cx| {
                if view
                    .device_panel
                    .bass_audition
                    .as_ref()
                    .is_some_and(|h| h.key == key)
                {
                    cancel(view, cx);
                }
            });
        },
        cx,
    ) {
        cancel(view, cx);
    }
}

pub(super) fn button(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    settings: Option<Settings>,
) -> Stateful<Div> {
    let held = view
        .device_panel
        .bass_audition
        .as_ref()
        .filter(|h| h.device == device);
    if held.is_some_and(|h| {
        settings.is_none() || !owns(view, h.key) || !view.device_panel.is_selected(device)
    }) {
        cancel(view, cx);
    }
    let held = view
        .device_panel
        .bass_audition
        .as_ref()
        .filter(|h| h.device == device);
    let pointer = held.is_some_and(|h| h.trigger.is_none());
    let owner = cx.entity_id();
    let style = theme::device_segment_style(&*cx, held.is_some());
    let button = hex_widgets::action_surface(style)
        .id(("utility-bass-mono-audition", device.value()))
        .debug_selector(|| format!("utility-bass-mono-audition-{}", device.value()))
        .relative()
        .w(px(16.0))
        .h(px(14.0))
        .child(gpui::svg().path("icons/browser-place/headphones.svg").size(px(11.0)).text_color(rgb(style.text)))
        .tooltip(|_, cx| cx.new(|_| crate::editor::transport::MiniTooltip {
            kind: crate::tooltips::Kind::control("bass mono audition"),
            description: "hold to hear bass · drag vertically or use arrows for cutoff · shift for fine adjustment".into(),
        }).into());
    let Some(settings) = settings else {
        return button.opacity(0.35).cursor_default();
    };
    let focus = view
        .device_panel
        .audition_focus
        .entry(device)
        .or_insert_with(|| cx.focus_handle().tab_stop(true))
        .clone();
    let keyboard = focus.clone();
    button
        .track_focus(&focus)
        .key_context(if held.is_some() {
            "hex_mix_headphones hex_mix_audition"
        } else {
            "hex_mix_headphones"
        })
        .focus(move |button| button.border_1().border_color(rgb(style.text)))
        .when(pointer, |button| {
            button.child(
                gpui::canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        window.renew_pointer_capture(owner, CursorStyle::PointingHand);
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, event, window, cx| {
                cx.stop_propagation();
                if let Some(key) = begin(view, device, settings, None, &focus, window, cx) {
                    capture(view, key, event, window, cx);
                }
            }),
        )
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
            let key = event.keystroke.key.as_str();
            let modifiers = event.keystroke.modifiers;
            match key {
                "space" | "enter" => {
                    if !event.is_held {
                        begin(
                            view,
                            device,
                            settings,
                            Some(key.to_owned()),
                            &keyboard,
                            window,
                            cx,
                        );
                    }
                }
                "escape" if view.device_panel.bass_audition.is_some() => cancel(view, cx),
                "up" | "down" | "left" | "right" => {
                    let Some(hold) = &view.device_panel.bass_audition else {
                        return;
                    };
                    let sign = if matches!(key, "up" | "right") {
                        1.0
                    } else {
                        -1.0
                    };
                    adjust(
                        view,
                        hold.key,
                        sign * if modifiers.shift { 1.0 } else { 5.0 },
                        cx,
                    );
                }
                "tab" if !(modifiers.control || modifiers.alt || modifiers.platform) => {
                    if modifiers.shift {
                        window.focus_prev();
                    } else {
                        window.focus_next();
                    }
                }
                _ => return,
            }
            cx.stop_propagation();
        }))
        .on_key_up(cx.listener(move |view, event: &KeyUpEvent, _, cx| {
            if let Some(hold) = &view.device_panel.bass_audition
                && hold.device == device
                && hold.trigger.as_deref() == Some(event.keystroke.key.as_str())
            {
                release(view, hold.key, cx);
                cx.stop_propagation();
            }
        }))
}
