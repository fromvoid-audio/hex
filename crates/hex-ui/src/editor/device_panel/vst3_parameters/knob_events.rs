//! VST3 parameter live drag display, toggle commit scheduling, and numeric event dispatch.
use super::*;

pub(super) struct LiveDragTarget {
    pub(super) device: DeviceId,
    pub(super) source: hex_lattice_contract::ForeignProcessorBinding,
    pub(super) output_identity: u64,
    pub(super) origin: PluginParameterOrigin,
    pub(super) steps: u32,
}

pub(super) fn update_live_drag_display(
    view: &mut EditorView,
    target: LiveDragTarget,
    emitter: Entity<NumericControl>,
    event: &NumericControlEvent,
    cx: &mut Context<EditorView>,
) {
    let LiveDragTarget {
        device,
        source,
        output_identity,
        origin,
        steps,
    } = target;
    let normalized = normalized_from_control_value(steps, event.value);
    match event.phase {
        NumericEventPhase::Begin => {
            if let Some(panel) = view.device_panel.vst3_parameters.panels.get_mut(&device) {
                let display = panel
                    .current_drag_or_row_display(origin.parameter)
                    .unwrap_or("")
                    .to_owned();
                if !display.is_empty() {
                    panel.drag_preview = Some(DragPreview {
                        source,
                        parameter: origin.parameter,
                        normalized: origin.initial.normalized(),
                        display,
                    });
                }
            }
        }
        NumericEventPhase::Change => {
            let (cached, hold_display, unsupported) = {
                let Some(panel) = view.device_panel.vst3_parameters.panels.get(&device) else {
                    return;
                };
                (
                    panel
                        .cached_step_label(origin.parameter, steps, normalized)
                        .map(str::to_owned),
                    panel
                        .current_drag_or_row_display(origin.parameter)
                        .map(str::to_owned),
                    panel.format_unsupported.contains(&origin.parameter),
                )
            };
            if let Some(display) = cached {
                emitter.update(cx, |control, cx| {
                    let _ = control.set_external_display(event.value, &display, cx);
                });
                if let Some(panel) = view.device_panel.vst3_parameters.panels.get_mut(&device) {
                    panel.drag_preview = Some(DragPreview {
                        source,
                        parameter: origin.parameter,
                        normalized,
                        display,
                    });
                }
            } else if !unsupported {
                // Hold the last plugin-formatted text while the read-only Format
                // query completes (~1–5ms) so raw normalized floats never flash.
                if let Some(display) = hold_display {
                    emitter.update(cx, |control, cx| {
                        let _ = control.set_external_display(event.value, &display, cx);
                    });
                    if let Some(panel) = view.device_panel.vst3_parameters.panels.get_mut(&device) {
                        panel.drag_preview = Some(DragPreview {
                            source,
                            parameter: origin.parameter,
                            normalized,
                            display,
                        });
                    }
                }
                request_live_format(
                    view,
                    QueuedFormat {
                        device,
                        source,
                        output_identity,
                        context: origin.context,
                        parameter: origin.parameter,
                        steps,
                        normalized,
                    },
                    cx,
                );
            } else if let Some(panel) = view.device_panel.vst3_parameters.panels.get_mut(&device) {
                panel.drag_preview = None;
            }
        }
        NumericEventPhase::Commit => {
            if event.gesture.is_none()
                && let Some(panel) = view.device_panel.vst3_parameters.panels.get_mut(&device)
                && let Some(display) = panel
                    .cached_step_label(origin.parameter, steps, normalized)
                    .map(str::to_owned)
            {
                emitter.update(cx, |control, cx| {
                    let _ = control.set_external_display(event.value, &display, cx);
                });
                panel.drag_preview = Some(DragPreview {
                    source,
                    parameter: origin.parameter,
                    normalized,
                    display,
                });
            }
            if view
                .device_panel
                .vst3_parameters
                .queued_format
                .as_ref()
                .is_some_and(|queued| {
                    queued.device == device && queued.parameter == origin.parameter
                })
            {
                view.device_panel.vst3_parameters.queued_format = None;
            }
        }
        NumericEventPhase::Cancel => {
            if view
                .device_panel
                .vst3_parameters
                .queued_format
                .as_ref()
                .is_some_and(|queued| {
                    queued.device == device && queued.parameter == origin.parameter
                })
            {
                view.device_panel.vst3_parameters.queued_format = None;
            }
            let restored = view
                .device_panel
                .vst3_parameters
                .panels
                .get_mut(&device)
                .and_then(|panel| {
                    panel.drag_preview = None;
                    let row = panel
                        .rows()?
                        .iter()
                        .find(|row| row.id == origin.parameter)?;
                    Some((
                        control_value_from_normalized(steps, row.normalized),
                        row.value.clone(),
                    ))
                });
            if let Some((restored_value, restored_display)) = restored
                && !restored_display.is_empty()
            {
                emitter.update(cx, |control, cx| {
                    let _ = control.set_external_display(restored_value, &restored_display, cx);
                });
            }
        }
    }
}

pub(in crate::editor) type KnobDrag = RefCell<Option<(Option<NumericGestureId>, GestureKey)>>;

pub(super) fn toggle_click(
    view: &mut EditorView,
    origin: PluginParameterOrigin,
    normalized: f64,
    continuing_owned: bool,
    drag: &KnobDrag,
) -> Result<GestureKey, &'static str> {
    let value = PluginParameterValue::new(normalized)?;
    if !continuing_owned && view.persistence.automation_close_preflight.frozen() {
        return Err("close is pending · automation recording is unavailable");
    }
    let key = if continuing_owned {
        drag.borrow()
            .as_ref()
            .map(|(_, key)| *key)
            .ok_or("vst3 toggle gesture lost ownership")?
    } else {
        let key = view.begin_vst3_parameter_gesture(origin)?;
        *drag.borrow_mut() = Some((None, key));
        key
    };
    view.device_panel.gesture.change_plugin(value)?;
    Ok(key)
}

pub(super) fn schedule_toggle_commit(
    view: &mut EditorView,
    device: DeviceId,
    parameter: u32,
    is_follow: bool,
    key: GestureKey,
    normalized: f64,
    cx: &mut Context<EditorView>,
) {
    let serial = view
        .device_panel
        .vst3_parameters
        .serial
        .wrapping_add(1)
        .max(1);
    view.device_panel.vst3_parameters.serial = serial;
    view.device_panel.vst3_parameters.pending_toggle_commit = Some(PendingToggleCommit {
        device,
        parameter,
        is_follow,
        key,
        normalized,
        serial,
    });
    let weak = cx.entity().downgrade();
    cx.spawn(async move |_, cx| {
        cx.background_executor()
            .timer(TOGGLE_BURST_SETTLE_DELAY)
            .await;
        let _ = weak.update(cx, |view, cx| {
            let matches = view
                .device_panel
                .vst3_parameters
                .pending_toggle_commit
                .as_ref()
                .is_some_and(|pending| pending.key == key && pending.serial == serial);
            if matches {
                flush_pending_toggle_commit(view, cx);
            }
        });
    })
    .detach();
}

pub(super) fn flush_pending_toggle_commit(view: &mut EditorView, cx: &mut Context<EditorView>) {
    let Some(pending) = view
        .device_panel
        .vst3_parameters
        .pending_toggle_commit
        .take()
    else {
        return;
    };
    if view.device_panel.gesture.has_pending_terminal()
        || !view
            .device_panel
            .gesture
            .snapshot()
            .is_some_and(|active| active.key == pending.key)
    {
        return;
    }
    if let Ok(value) = PluginParameterValue::new(pending.normalized)
        && view.release_vst3_parameter(value).is_ok()
    {
        view.pump_device_gesture();
        cx.notify();
    }
}

pub(super) fn flush_pending_toggle_if_different(
    view: &mut EditorView,
    device: DeviceId,
    parameter: u32,
    is_follow: bool,
    cx: &mut Context<EditorView>,
) {
    let different = view
        .device_panel
        .vst3_parameters
        .pending_toggle_commit
        .as_ref()
        .is_some_and(|pending| {
            pending.device != device
                || pending.parameter != parameter
                || pending.is_follow != is_follow
        });
    if different {
        flush_pending_toggle_commit(view, cx);
    }
}

pub(in crate::editor) fn knob_event(
    view: &mut EditorView,
    origin: PluginParameterOrigin,
    event: &NumericControlEvent,
    steps: u32,
    drag: &KnobDrag,
) -> Result<(), &'static str> {
    let normalized = normalized_from_control_value(steps, event.value);
    let value = PluginParameterValue::new(normalized)?;
    let mut drag = drag.borrow_mut();
    if view.persistence.automation_close_preflight.frozen()
        && (event.phase == NumericEventPhase::Begin
            || (event.phase == NumericEventPhase::Commit && event.gesture.is_none()))
    {
        return Err("close is pending · automation recording is unavailable");
    }
    if event.phase == NumericEventPhase::Begin {
        if view.recording.native_automation.switching_latch() || view.finishing_mapped_plugin() {
            return Ok(());
        }
        let key = view.begin_vst3_parameter_gesture(origin)?;
        *drag = Some((event.gesture.clone(), key));
        view.pump_device_gesture();
        return Ok(());
    }
    if event.phase == NumericEventPhase::Commit
        && event.gesture.is_none()
        && view.device_panel.gesture.snapshot().is_none()
    {
        let key = view.begin_vst3_parameter_gesture(origin)?;
        *drag = Some((None, key));
        view.release_vst3_parameter(value)?;
        view.pump_device_gesture();
        return Ok(());
    }
    let Some((pointer, key)) = drag.as_ref() else {
        return Ok(());
    };
    if *pointer != event.gesture
        || view
            .device_panel
            .gesture
            .snapshot()
            .is_none_or(|active| active.key != *key)
    {
        return Ok(());
    }
    let result = match event.phase {
        NumericEventPhase::Change => view.device_panel.gesture.change_plugin(value).map(|_| ()),
        NumericEventPhase::Commit => view.release_vst3_parameter(value),
        NumericEventPhase::Cancel => view.device_panel.gesture.cancel(),
        NumericEventPhase::Begin => Ok(()),
    };
    if result.is_ok() {
        view.pump_device_gesture();
    }
    result
}
