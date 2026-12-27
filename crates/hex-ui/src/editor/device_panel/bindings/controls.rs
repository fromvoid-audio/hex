//! Parameter numeric/toggle widget creation, discrete edits, and gesture fencing.
use super::*;

pub(super) fn create_parameter_control(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    key: ParameterKey,
    identity: DeviceControlIdentity,
    parameter: &NativeDeviceParameterView,
    rendering: BindingPresentation,
) -> Option<()> {
    let BindingPresentation {
        kind: presentation,
        text: display,
        label_override,
        policy,
        ..
    } = rendering;

    let descriptor = parameter.descriptor;
    let binding = CapturedBinding::capture(view, key, identity, descriptor);
    let adapter = presentation;
    let presentation = adapter.widget();
    let value = adapter.widget_value(parameter.value);
    let BindingPolicy {
        tab_navigation,
        toggle_appearance,
        choice_order,
    } = policy(view, key, identity, descriptor, presentation, display);
    let style = parameter_style(&*cx, presentation);
    let ControlText {
        label: display_label,
        codec: display_codec,
    } = display;
    let resolved_label = || {
        label_override
            .clone()
            .unwrap_or_else(|| theme::text(display_label.unwrap_or(descriptor.label.as_str())))
    };
    let id = format!(
        "device-{}-parameter-{}",
        key.device.value(),
        key.parameter.value()
    );
    match (adapter.widget_kind(descriptor.kind), value) {
        (ParameterKind::Float { .. }, ParameterValue::Float(value)) => {
            let mut spec = numeric_spec(descriptor, presentation, display_codec)?;
            if let Some(codec) = display_codec {
                spec = codec.apply(spec);
            }
            let appearance = match presentation {
                ControlPresentation::GroupedDial(_) => NumericControlPresentation::GroupedDial,
                ControlPresentation::GraphicDial => NumericControlPresentation::GraphicDial,
                ControlPresentation::CompactDial | ControlPresentation::CenteredCompactDial => {
                    NumericControlPresentation::CompactDial
                }
                ControlPresentation::MicroDial => NumericControlPresentation::MicroDial,
                ControlPresentation::WideMicroDial => NumericControlPresentation::WideMicroDial,
                ControlPresentation::InlineValue | ControlPresentation::GraphValue => {
                    NumericControlPresentation::InlineValue
                }
                ControlPresentation::MeterFader => NumericControlPresentation::MeterFader,
                ControlPresentation::FilledSlider | ControlPresentation::BipolarSlider => {
                    NumericControlPresentation::FilledSlider
                }
                ControlPresentation::FilledVerticalSlider => {
                    NumericControlPresentation::FilledVerticalSlider
                }
                _ => NumericControlPresentation::HorizontalSlider,
            };
            let config = NumericControlConfig::new(
                id,
                resolved_label(),
                appearance,
                spec,
                f64::from(value),
                style,
            )
            .ok()?
            .with_device_gestures()
            .with_dial_layout(
                if let ControlPresentation::GroupedDial(layout) = presentation {
                    layout
                } else if matches!(
                    display_codec,
                    Some(
                        numeric_display::NumericDisplayCodec::Balance
                            | numeric_display::NumericDisplayCodec::Pan
                    )
                ) {
                    DialLayout::Pan
                } else if matches!(
                    presentation,
                    ControlPresentation::CenteredCompactDial | ControlPresentation::GraphicDial
                ) {
                    DialLayout::BottomGap
                } else {
                    DialLayout::ReadoutGap
                },
            );
            let entity = cx.new(|control_cx| NumericControl::from_config(control_cx, config));
            entity.update(cx, |control, _| control.set_commit_unchanged_text(true));
            let target = GestureTarget::DeviceParameter {
                device: key.device,
                parameter: key.parameter,
            };
            let lease = Rc::new(Cell::new(None));
            let event_lease = lease.clone();
            let delivery_fence = Rc::new(Cell::new(0));
            let event_fence = delivery_fence.clone();
            let subscription = cx.subscribe(
                &entity,
                move |view, emitter, event: &NumericControlEvent, cx| {
                    let is_current = |view: &EditorView| {
                        event_fence.get() == 0
                            && (if event.phase == NumericEventPhase::Cancel {
                                binding.current(view, false)
                            } else {
                                binding.accepts_event(view, true)
                            })
                            && matches!(view.device_panel.controls.get(&key),
                                Some(ParameterControl::Float { entity, .. })
                                    if entity.entity_id() == emitter.entity_id())
                    };
                    if !is_current(view) {
                        return;
                    }
                    if let Some(pad) = binding.pad {
                        pad.change(
                            view,
                            key,
                            ParameterValue::Float(event.value as f32),
                            event.phase,
                            cx,
                        );
                        return;
                    }
                    if event.phase == NumericEventPhase::Begin {
                        if view.finishing_mapped_plugin() {
                            return;
                        }
                        view.remember_automation_parameter(
                            key.device,
                            automation_target(key.parameter),
                        );
                    }
                    let value = ParameterValue::Float(event.value as f32);
                    if event.phase == NumericEventPhase::Commit
                        && event.gesture.is_none()
                        && event_lease.get().is_none()
                        && view.device_panel.gesture.snapshot().is_none()
                    {
                        let result = view
                            .begin_device_gesture(target, value)
                            .and_then(|_| view.change_device_gesture(value))
                            .and_then(|_| view.finish_device_gesture(value));
                        if let Err(error) = result {
                            view.error = Some(error.into());
                        }
                        cx.notify();
                        return;
                    }
                    if let Err(error) = dispatch_bound_numeric_gesture(
                        view,
                        target,
                        &event_lease,
                        event.phase,
                        value,
                    ) && event.phase != NumericEventPhase::Cancel
                    {
                        view.error = Some(error.to_owned().into());
                    }
                    cx.notify();
                },
            );
            view.device_panel.controls.insert(
                key,
                ParameterControl::Float {
                    lease,
                    delivery_fence,
                    entity,
                    _subscription: subscription,
                    binding,
                    tab_navigation,
                },
            );
            Some(())
        }
        (ParameterKind::Bool, ParameterValue::Bool(value)) => {
            let appearance = toggle_appearance;
            let config = ToggleConfig::new(id, resolved_label(), value, style)
                .ok()?
                .with_appearance(appearance);
            let entity = cx.new(|control_cx| Toggle::from_config(control_cx, config));
            let target = key;
            let subscription = cx.subscribe(&entity, move |view, emitter, event: &ToggleChanged, cx| {
                if !binding.accepts_event(view, true) || !matches!(view.device_panel.controls.get(&key),
                    Some(ParameterControl::Bool { entity, .. }) if entity.entity_id() == emitter.entity_id()) { return; }
                if let Some(pad)=binding.pad{
                    pad.change(view,key,adapter.authored(ParameterValue::Bool(event.checked)),NumericEventPhase::Commit,cx);
                    return;
                }
                // A discrete control may hide a numeric field (for example,
                // switching Vector tuning to fixed frequency). Do not let
                // that transition strand an invalid draft offscreen.
                if !finalize_controls(view, cx) {
                    let previous = view
                        .device_panel
                        .pending_values
                        .get(&target)
                        .copied()
                        .or_else(|| {
                            view.device_panel
                                .views
                                .get(&target.device)
                                .and_then(|(_, _, device_view)| device_view.as_ref().ok())
                                .and_then(|device_view| {
                                    device_view.parameters.iter().find(|parameter| {
                                        parameter.descriptor.id == target.parameter
                                    })
                                })
                                .map(|parameter| parameter.value)
                        })
                        .map(|v|adapter.widget_value(v))
                        .unwrap_or(ParameterValue::Bool(!event.checked));
                    if let (
                        ParameterValue::Bool(previous),
                        Some(ParameterControl::Bool { entity, .. }),
                    ) = (previous, view.device_panel.controls.get(&target))
                    {
                        let entity = entity.clone();
                        entity.update(cx, |control, cx| control.set_checked(previous, cx));
                    }
                    return;
                }
                view.remember_automation_parameter(key.device, automation_target(key.parameter));
                let source_matrix_switch = matches!(key.parameter, super::utility_panel::MID_SIDE_ENABLED | super::utility_panel::MONO | super::utility_panel::MUTE | super::utility_panel::INVERT_LEFT | super::utility_panel::INVERT_RIGHT)
                    && view.state.as_ref().is_some_and(|state| {
                        state.project.device_location(key.device).is_some_and(|location|
                            matches!(location.owner, hex_project::DeviceOwner::Source(_))
                                && location.device.state().type_id().as_str() == Ok("hex.utility"))
                    });
                if source_matrix_switch {
                    let value = ParameterValue::Bool(event.checked);
                    let target = GestureTarget::DeviceParameter { device: key.device, parameter: key.parameter };
                    match view.begin_native_automation_step(target, value) {
                        Ok(true) => {
                            cx.notify();
                            return;
                        }
                        Err(reason) => {
                            view.error = Some(reason.into());
                            cx.notify();
                            return;
                        }
                        Ok(false) => {}
                    }
                    let eligible = view.state.as_ref().is_some_and(|state| {
                        if key.parameter == super::utility_panel::MUTE {
                            hex_engine::project_source_utility_mute_edit_supported(&state.project, key.device)
                        } else {
                            hex_engine::project_source_utility_matrix_edit_supported(&state.project, key.device, key.parameter)
                        }
                    });
                    let result = if eligible {
                        match view.begin_device_gesture(target, value) {
                            Ok(()) => {
                                let result = view.change_device_gesture(value)
                                    .and_then(|_| view.finish_device_gesture(value));
                                if result.is_err() { let _ = view.cancel_device_gesture(); }
                                result
                            }
                            Err(error) => Err(error),
                        }
                    } else {
                        Err("source control is no longer available")
                    };
                    if let Err(error) = result {
                        view.error = Some(error.into());
                    }
                } else {
                    apply_discrete_parameter(view, target, adapter.authored(ParameterValue::Bool(event.checked)));
                }
                cx.notify();
            });
            view.device_panel.controls.insert(
                key,
                ParameterControl::Bool {
                    entity,
                    _subscription: subscription,
                    binding,
                    tab_navigation,
                },
            );
            Some(())
        }
        (ParameterKind::Choice { labels }, ParameterValue::Choice(value)) => {
            let values = choice_order.unwrap_or_else(|| (0..labels.len() as u32).collect());
            if values.len() != labels.len()
                || values.iter().enumerate().any(|(index, value)| {
                    *value as usize >= labels.len() || values[..index].contains(value)
                })
            {
                return None;
            }

            let selected = values.iter().position(|candidate| *candidate == value)?;
            let choices = values
                .iter()
                .map(|index| theme::text(labels[*index as usize]));
            let appearance = if matches!(
                presentation,
                ControlPresentation::CompactSelector
                    | ControlPresentation::CompactConfirmSelector
                    | ControlPresentation::CompactWideSelector
            ) {
                SelectorAppearance::CompactSelector
            } else if presentation == ControlPresentation::ChoiceDial {
                SelectorAppearance::CompactDial
            } else {
                SelectorAppearance::Standard
            };
            let config = SelectorConfig::new(id, choices, selected, style)
                .ok()?
                .with_accessibility_name(resolved_label())
                .with_appearance(appearance);
            let config = match presentation {
                ControlPresentation::CompactSegments { columns }
                | ControlPresentation::WideSegments { columns } => {
                    config.with_segment_columns(columns).ok()?
                }
                _ => config,
            };
            let entity = cx.new(|control_cx| Selector::from_config(control_cx, config));
            let target = key;
            let event_values = values.clone();
            let subscription =
                cx.subscribe(&entity, move |view, emitter, event: &SelectorChanged, cx| {
                    if !binding.accepts_event(view, true) || !matches!(view.device_panel.controls.get(&key),
                        Some(ParameterControl::Choice { entity, .. }) if entity.entity_id() == emitter.entity_id()) { return; }
                    let Some(&value) = event_values.get(event.index) else {
                        return;
                    };
                    if let Some(pad)=binding.pad{
                        pad.change(view,key,adapter.authored(ParameterValue::Choice(value)),NumericEventPhase::Commit,cx);
                        return;
                    }
                    if !finalize_controls_except_graph(view, cx, emitter.entity_id()) {
                        return;
                    }
                    view.remember_automation_parameter(key.device, automation_target(key.parameter));
                    let source_channel = key.parameter == super::utility_panel::CHANNEL
                        && view.state.as_ref().is_some_and(|state| state.project.device_location(key.device).is_some_and(|location|
                            matches!(location.owner, hex_project::DeviceOwner::Source(_))
                                && location.device.state().type_id().as_str() == Ok("hex.utility")));
                    if source_channel {
                        let value = ParameterValue::Choice(value);
                        let target = GestureTarget::DeviceParameter { device: key.device, parameter: key.parameter };
                        match view.begin_native_automation_step(target, value) {
                            Ok(true) => {
                                cx.notify();
                                return;
                            }
                            Err(reason) => {
                                view.error = Some(reason.into());
                                cx.notify();
                                return;
                            }
                            Ok(false) => {}
                        }
                        let eligible = view.state.as_ref().is_some_and(|state|
                            hex_engine::project_source_utility_matrix_edit_supported(&state.project, key.device, key.parameter));
                        let result = if eligible {
                            match view.begin_device_gesture(target, value) {
                                Ok(()) => {
                                    let result = view.change_device_gesture(value).and_then(|_| view.finish_device_gesture(value));
                                    if result.is_err() { let _ = view.cancel_device_gesture(); }
                                    result
                                }
                                Err(error) => Err(error),
                            }
                        } else {
                            Err("source control is no longer available")
                        };
                        if let Err(error) = result { view.error = Some(error.into()); }
                    } else {
                        apply_discrete_parameter(view, target, adapter.authored(ParameterValue::Choice(value)));
                    }
                    cx.notify();
                });
            view.device_panel.controls.insert(
                key,
                ParameterControl::Choice {
                    entity,
                    _subscription: subscription,
                    binding,
                    tab_navigation,
                    values,
                },
            );
            Some(())
        }
        _ => None,
    }
}

pub(super) fn apply_discrete_parameter(
    view: &mut EditorView,
    target: ParameterKey,
    value: ParameterValue,
) {
    let gesture = GestureTarget::DeviceParameter {
        device: target.device,
        parameter: target.parameter,
    };
    match view.begin_native_automation_step(gesture, value) {
        Ok(true) => return,
        Err(reason) => {
            view.error = Some(reason.into());
            return;
        }
        Ok(false) => {}
    }
    view.device_panel.pending_values.insert(target, value);
    if !view
        .manual_device_parameter_request(target.device, target.parameter, value)
        .is_ok_and(|request| view.enqueue_device_barrier(request))
    {
        view.device_panel.pending_values.remove(&target);
    }
}

/// Owner finalization can precede queued widget effects in the same App update.
/// Suppress only that completed delivery cycle, reopening this same binding
/// after the already-enqueued effects. Refused finalization never enters here.
pub(in super::super) fn fence_finished_delivery(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    key: ParameterKey,
    emitter: gpui::EntityId,
) {
    let Some(ParameterControl::Float { delivery_fence, .. }) = view.device_panel.controls.get(&key)
    else {
        return;
    };
    let fence = delivery_fence.clone();
    let epoch = fence.get().wrapping_add(1).max(1);
    fence.set(epoch);
    let owner = cx.weak_entity();
    cx.defer(move |cx| {
        let _ = owner.update(cx, |view, _| {
            if fence.get() == epoch
                && let Some(ParameterControl::Float {
                    entity,
                    binding,
                    delivery_fence,
                    ..
                }) = view.device_panel.controls.get(&key)
                && entity.entity_id() == emitter
                && Rc::ptr_eq(delivery_fence, &fence)
                && binding.generation == view.project_generation
                && binding.owner == view.device_panel.owner
            {
                fence.set(0);
            }
        });
    });
}

pub(in super::super) fn cancel_control(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    key: ParameterKey,
    control: &mut ParameterControl,
) {
    if let ParameterControl::Float {
        entity,
        lease,
        delivery_fence,
        ..
    } = control
    {
        let target = GestureTarget::DeviceParameter {
            device: key.device,
            parameter: key.parameter,
        };
        let owns_native = owns_native_automation(view, target, lease);
        let owns = owns_numeric_gesture(view, target, lease);
        // Revoke before local cancellation can enqueue a subscription event.
        lease.set(None);
        delivery_fence.set(delivery_fence.get().wrapping_add(1).max(1));
        entity.update(cx, |control, cx| control.cancel(cx));
        if owns_native {
            view.cancel_native_automation_touch();
        } else if owns {
            let _ = view.cancel_device_gesture();
        }
    }
}

pub(super) fn unsupported_parameter(theme: impl theme::ThemeSource, label: &str) -> Div {
    div()
        .w(px(136.0))
        .h(px(22.0))
        .flex()
        .items_center()
        .text_xs()
        .text_color(rgb(theme::color_in(theme, theme::PaletteRole::Muted)))
        .child(theme::text(format!("{label} · unsupported")))
}

fn numeric_spec(
    descriptor: ParameterDescriptor,
    presentation: ControlPresentation,
    codec: Option<numeric_display::NumericDisplayCodec>,
) -> Option<NumericSpec> {
    let ParameterKind::Float { min, max, unit } = descriptor.kind else {
        return None;
    };
    if min >= max {
        return None;
    }
    let default = match descriptor.default {
        ParameterValue::Float(default) => default,
        _ => return None,
    };
    // The program-off sentinel (-1) is one discrete step below program 0,
    // not the negative half of a bipolar dial.
    use numeric_display::NumericDisplayCodec::{Integer, MidiProgram};
    if matches!(codec, Some(Integer | MidiProgram)) {
        return NumericSpec::new_f32(min, max, default, NumericScale::Linear, 0, None::<&str>)
            .and_then(NumericSpec::with_integer_values)
            .ok();
    }
    let scale = match descriptor.presentation {
        ParameterPresentation::LinearAmplitudeDecibels => NumericScale::LinearAmplitudeDecibels,
        ParameterPresentation::Logarithmic => NumericScale::Logarithmic,
        ParameterPresentation::Linear
            if min < 0.0 && max > 0.0 && presentation != ControlPresentation::FilledSlider =>
        {
            NumericScale::Bipolar
        }
        ParameterPresentation::Linear => NumericScale::Linear,
    };
    NumericSpec::new_f32(
        min,
        max,
        default,
        scale,
        if matches!(presentation, ControlPresentation::GroupedDial(_)) {
            1
        } else {
            2
        },
        unit.map(|unit| std::sync::Arc::<str>::from(theme::text(unit).as_ref())),
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_devices::external_instrument::{ExternalInstrumentState, parameter};
    use numeric_display::NumericDisplayCodec::{Integer, MidiProgram};

    #[test]
    fn hardware_midi_fields_use_the_whole_integer_range_for_drag_step_and_entry() {
        let state = ExternalInstrumentState::default().encode_state().unwrap();
        let data = hex_engine::native_device_view_for_class(NativeDeviceClass::Instrument, &state)
            .unwrap();
        for (id, codec, min, max) in [
            (parameter::MIDI_CHANNEL, Integer, 1., 16.),
            (parameter::PROGRAM_CHANGE, MidiProgram, -1., 127.),
        ] {
            let descriptor = data
                .parameters
                .iter()
                .find(|p| p.descriptor.id == id)
                .unwrap()
                .descriptor;
            let spec = codec.apply(
                numeric_spec(descriptor, ControlPresentation::InlineValue, Some(codec)).unwrap(),
            );
            assert_eq!(spec.from_normalized(0.).unwrap(), min);
            assert_eq!(spec.from_normalized(1.).unwrap(), max);
            assert_eq!(
                spec.from_normalized(0.5).unwrap(),
                ((min + max) / 2.).round()
            );
            assert_eq!(spec.step(min, 1., true).unwrap(), min + 1.);
            assert!(spec.parse("2.5").is_err());
            assert_eq!(
                spec.parse("off").ok(),
                (codec == MidiProgram).then_some(-1.)
            );
        }
    }
}
