//! Vector shell oscillator rows, FM routing handles, power toggle, and performance rail.
use super::*;

pub(super) fn performance_column(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    parameters: &[NativeDeviceParameterView],
) -> Stateful<Div> {
    let mut column =
        hex_widgets::device_rail(crate::editor::device_panel::device_layout_style(&*cx))
            .id(ElementId::Name(
                format!("operator-performance-column-{}", device.value()).into(),
            ))
            .debug_selector(move || format!("operator-performance-column-{}", device.value()))
            .w(px(
                crate::device_composition::VECTOR_PERFORMANCE_COLUMN_WIDTH,
            ))
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_between()
            .py(px(4.0))
            .pl(px(2.0));
    let binding = OperatorBinding {
        device,
        identity,
        parameters,
    };
    for (parameter, label, codec) in [
        (617, "time", None),
        (618, "tone", None),
        (619, "vol", None),
        (
            605,
            "pan",
            Some(crate::editor::device_panel::numeric_display::NumericDisplayCodec::Pan),
        ),
    ] {
        column = column.child(compact_control_with_codec(
            view,
            cx,
            binding,
            id(parameter),
            ControlPresentation::MicroDial,
            ControlText {
                label: Some(label),
                codec,
            },
        ));
    }
    column
}

pub(super) fn operator_row(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    metadata: &NativeDeviceView,
    operator: usize,
    state: OperatorPanelState,
) -> Stateful<Div> {
    let armed_fm_source = state.armed_fm_source;
    let active_theme = theme::ActiveTheme::get(cx);
    let base = operator as u32 * 3 + 1;
    let parameters = &metadata.parameters;
    let device_state = metadata.editor_projection.clone().or_else(|| {
        crate::editor::device_panel::drum_panel::voice::editor_device(view, device)
            .map(|d| d.state().clone())
    });
    let fm_summary = device_state
        .as_ref()
        .and_then(|state| hex_devices::device_previews::native_operator_fm_summary(state).ok());
    let binding = OperatorBinding {
        device,
        identity,
        parameters,
    };
    let primary = shell_control(
        view,
        cx,
        binding,
        id(base),
        ControlPresentation::FilledSlider,
        Some("coarse"),
    );
    let primary_overlay = armed_fm_source.and_then(|src| {
        let state = device_state.as_ref()?;
        if src == operator
            || hex_devices::device_previews::native_operator_can_map_fm_edge(state, src, operator)
                .is_err()
        {
            return None;
        }
        let existing_turns = fm_summary.map_or(0.0, |s| s.matrix[src][operator]);
        let mapped = existing_turns != 0.0;
        let mod_depth =
            hex_devices::device_previews::native_operator_mod_depth_from_turns(existing_turns);
        let accent = theme::oscillator_identity_color(src)
            .unwrap_or_else(|| theme::color_in(active_theme, theme::PaletteRole::Primary));
        let owner = context::Owner::capture(view, device);
        let overlay = hex_widgets::device_target_outline(accent)
            .id((
                "operator-fm-target",
                (device.value() << 6) | ((src as u64) << 3) | (operator as u64),
            ))
            .debug_selector(move || {
                format!("operator-fm-target-{}-{src}-{operator}", device.value())
            })
            .cursor(gpui::CursorStyle::PointingHand)
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, cx| {
                cx.stop_propagation();
                if !owner.is_some_and(|o| o.is_current(view)) || !finalize_controls(view, cx) {
                    return;
                }
                let Some(current) =
                    crate::editor::device_panel::drum_panel::voice::editor_device(view, device)
                        .map(|d| d.state().clone())
                else {
                    return;
                };
                let original = current;
                let Ok(current) = hex_devices::device_previews::instrument_editor_state(&original)
                else {
                    view.error = Some("operator controls are unavailable".into());
                    cx.notify();
                    return;
                };
                let next = if event.modifiers().shift && mapped {
                    let next_depth = if mod_depth >= 0.99 {
                        hex_devices::device_previews::NATIVE_OPERATOR_DEFAULT_FM_DEPTH_TURNS
                    } else {
                        (mod_depth + 0.25).min(1.0)
                    };
                    hex_devices::device_previews::native_operator_set_fm_edge_depth(
                        &current, src, operator, next_depth,
                    )
                } else {
                    hex_devices::device_previews::native_operator_toggle_fm_edge(
                        &current, src, operator,
                    )
                };
                let next = next.map_err(|error| error.reason()).and_then(|state| {
                    hex_devices::native_instrument_registry()
                        .ok()
                        .and_then(|registry| registry.definition(original.type_id()))
                        .and_then(|definition| {
                            definition.apply_editor_state(&original, &state).ok()
                        })
                        .ok_or("operator routing edit was refused")
                });
                match next {
                    Ok(state)
                        if super::super::drum_panel::voice::address(view, device).is_some() =>
                    {
                        super::super::drum_panel::voice::submit_state(view, device, state);
                    }
                    Ok(state) => {
                        let _ = view.enqueue_device_barrier(hex_session::service::Request::Edit(
                            hex_project::Command::from(
                                hex_project::DeviceCommand::ReplaceDeviceState { device, state },
                            ),
                        ));
                    }
                    Err(error) => {
                        view.error = Some(error.into());
                    }
                }
                cx.notify();
            }))
            .children(mapped.then(|| {
                hex_widgets::device_depth_tag(
                    theme::color_in(active_theme, theme::PaletteRole::Background),
                    accent,
                )
                .debug_selector(move || {
                    format!("operator-fm-depth-{}-{src}-{operator}", device.value())
                })
                .child(theme::text(format!("{:+.0}%", mod_depth * 100.0)))
            }));
        Some(overlay)
    });
    let primary = if let Some(overlay) = primary_overlay {
        div().relative().child(primary).children([overlay])
    } else {
        primary
    };
    let fine = compact_control_with_codec(
        view,
        cx,
        binding,
        id(609 + operator as u32),
        ControlPresentation::FilledSlider,
        ControlText {
            label: Some("fine"),
            codec: Some(
                crate::editor::device_panel::numeric_display::NumericDisplayCodec::HertzOffset,
            ),
        },
    );
    let level = shell_control(
        view,
        cx,
        binding,
        id(base + 1),
        ControlPresentation::FilledSlider,
        Some("level"),
    );
    let (section_focus, focused) =
        context::section_focus(view, cx, device, Section::Oscillator(operator));
    let owner = context::Owner::capture(view, device);
    let background_focus = section_focus.clone();
    let row = hex_widgets::device_grouped_row(
        crate::editor::device_panel::device_layout_style(active_theme),
        focused,
    )
    .on_children_prepainted(context::section_listener(
        view,
        cx,
        device,
        Section::Oscillator(operator),
    ))
    .id(ElementId::Name(
        format!("operator-row-{}-{operator}", device.value()).into(),
    ))
    .debug_selector(move || format!("operator-row-{}-{operator}", device.value()))
    .w_full()
    .h(px(44.0))
    .flex()
    .items_center()
    .gap(px(1.0))
    .relative()
    .track_focus(&section_focus)
    .key_context("hex_operator_section")
    .on_action(cx.listener(move |view, _: &ActivateSection, _, cx| {
        if let Some(owner) = owner {
            context::select_oscillator(view, cx, owner, operator);
        }
        cx.stop_propagation();
    }))
    .on_mouse_down(
        gpui::MouseButton::Left,
        cx.listener(move |view, _, window, cx| {
            if let Some(owner) = owner
                && context::select_oscillator(view, cx, owner, operator)
            {
                background_focus.focus(window);
            }
            cx.stop_propagation();
        }),
    );
    let control = compact_control(
        view,
        cx,
        binding,
        id(613 + operator as u32),
        ControlPresentation::FilledVerticalSlider,
        Some("pitch keytrack"),
    );
    let waveform = compact_control(
        view,
        cx,
        binding,
        id(57 + operator as u32),
        ControlPresentation::CompactSelector,
        Some("wave"),
    );
    let icon = gpui::svg()
        .path("icons/device/keyboard.svg")
        .w(px(10.0))
        .h(px(8.0))
        .text_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Muted,
        )))
        .debug_selector(move || format!("operator-keytrack-icon-{}-{operator}", device.value()));
    let fm_handle = operator_fm_handle(view, cx, device, operator, fm_summary, armed_fm_source);
    let selected = state.selected_operator == operator;
    let identity = theme::device_identity_style(active_theme, operator, true, selected);
    let mut style = theme::device_segment_style(active_theme, selected);
    if selected {
        style = style.with_state_colors(identity.surface, identity.text);
    }
    // The row owns selection and keyboard focus. Let pointer presses bubble
    // to it so the visible target observes the same pending-edit checks.
    let letter = ["a", "b", "c", "d"].get(operator).copied().unwrap_or("?");
    let selector = hex_widgets::device_segment(theme::text(letter), style)
        .id(("operator-edit", (device.value() << 3) | operator as u64))
        .debug_selector(move || format!("operator-edit-{}-{operator}", device.value()))
        .w(px(20.0))
        .h(px(36.0))
        .text_size(px(11.0))
        .tooltip(move |_, cx| {
            cx.new(|_| crate::editor::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: theme::text(format!("edit oscillator {letter}")),
            })
            .into()
        });
    row.child(operator_power(view, cx, device, parameters, operator))
        .children([fm_handle])
        .child(
            div()
                .w(px(60.0))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(primary)
                .child(fine),
        )
        .child(
            div()
                .w(px(64.0))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(level)
                .child(waveform),
        )
        .child(
            div()
                .w(px(12.0))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(1.0))
                .child(control)
                .child(icon),
        )
        .child(selector)
        .children(selected.then(|| {
            hex_widgets::device_target_outline(identity.surface)
                .rounded(px(hex_widgets::DEVICE_SECTION_RADIUS))
                .debug_selector(move || format!("operator-selection-{}-{operator}", device.value()))
        }))
}

fn operator_fm_handle(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    operator: usize,
    fm_summary: Option<hex_devices::device_previews::OperatorFmSummary>,
    armed_fm_source: Option<usize>,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let owner = context::Owner::capture(view, device);
    let armed = armed_fm_source == Some(operator);
    let role = fm_summary.map_or("out", |summary| summary.row_role_label(operator));
    let accent = theme::oscillator_identity_color(operator)
        .unwrap_or_else(|| theme::color_in(active_theme, theme::PaletteRole::Primary));
    let style = crate::editor::device_panel::device_layout_style(active_theme);
    hex_widgets::device_mod_handle_pill(armed, accent, style)
        .id((
            "operator-fm-handle",
            (device.value() << 3) | (operator as u64),
        ))
        .debug_selector(move || format!("operator-fm-handle-{}-{operator}", device.value()))
        .cursor(gpui::CursorStyle::PointingHand)
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            if !owner.is_some_and(|o| o.is_current(view)) {
                return;
            }
            let entry = view.device_panel.operator_pages.entry(device).or_default();
            let next = if entry.armed_fm_source == Some(operator) {
                None
            } else {
                view.device_panel.mapping_source = None;
                Some(operator)
            };
            entry.armed_fm_source = next;
            cx.notify();
        }))
        .child(
            div()
                .debug_selector(move || {
                    format!("operator-fm-role-{}-{operator}-{role}", device.value())
                })
                .text_size(px(6.0))
                .text_color(rgb(if armed { style.background } else { style.muted }))
                .child(theme::text(role)),
        )
        .child(
            div()
                .text_size(px(7.0))
                .text_color(rgb(if armed { style.background } else { accent }))
                .child(theme::text("●→")),
        )
        .children(armed.then(|| {
            div()
                .debug_selector(move || format!("operator-fm-armed-{}-{operator}", device.value()))
                .absolute()
                .top_0()
                .right_0()
                .size(px(2.0))
        }))
}

fn operator_power(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    parameters: &[NativeDeviceParameterView],
    operator: usize,
) -> Stateful<Div> {
    let owner = context::Owner::capture(view, device);
    let enabled = matches!(
        value(view, device, parameters, id(513 + operator as u32)),
        Some(ParameterValue::Bool(true))
    );
    let focus = navigation_focus(view, cx, device, NavigationTarget::Oscillator(operator));
    hex_widgets::device_badge(
        theme::text(""),
        theme::device_identity_style(&*cx, operator, enabled, false),
    )
    .id(ElementId::Name(
        format!("operator-select-{}-{operator}", device.value()).into(),
    ))
    .debug_selector(move || format!("operator-select-{}-{operator}", device.value()))
    .w(px(6.0))
    .h(px(36.0))
    .border_0()
    .track_focus(&focus)
    .key_context("hex_operator_power")
    .cursor(gpui::CursorStyle::PointingHand)
    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
    .on_click(cx.listener(move |view, _, window, cx| {
        if owner.is_some_and(|owner| owner.is_current(view))
            && finalize_controls(view, cx)
            && toggle_enable(view, device, operator)
        {
            focus.focus(window);
            cx.notify();
        }
    }))
    .on_action(cx.trace(move |view, _: &ActivatePower, _, cx| {
        if owner.is_some_and(|owner| owner.is_current(view)) && finalize_controls(view, cx) {
            toggle_enable(view, device, operator);
            cx.notify();
        }
        cx.stop_propagation();
    }))
}

/// One ordinary canonical Boolean edit, with pending state retained on queue
/// refusal. Rapid clicks read the latest queued value rather than a render's
/// captured flag. Project history and audio publication remain session-owned.
pub(in crate::editor::device_panel) fn toggle_enable(
    view: &mut EditorView,
    device: DeviceId,
    operator: usize,
) -> bool {
    if operator >= 4 {
        return false;
    }
    let key = ParameterKey {
        device,
        parameter: id(513 + operator as u32),
    };
    let canonical = view
        .device_panel
        .views
        .get(&device)
        .and_then(|(_, _, device_view)| device_view.as_ref().ok())
        .and_then(|device_view| {
            device_view
                .parameters
                .iter()
                .find(|parameter| parameter.descriptor.id == key.parameter)
        })
        .map(|parameter| parameter.value);
    let previous_pending = view.device_panel.pending_values.get(&key).copied();
    let Some(ParameterValue::Bool(previous)) = previous_pending.or(canonical) else {
        view.error = Some("oscillator enable control is unavailable".into());
        return false;
    };
    let value = ParameterValue::Bool(!previous);
    view.device_panel.pending_values.insert(key, value);
    if !super::submit_parameter(view, key, value) {
        if let Some(previous) = previous_pending {
            view.device_panel.pending_values.insert(key, previous);
        } else {
            view.device_panel.pending_values.remove(&key);
        }
        return false;
    }
    true
}
