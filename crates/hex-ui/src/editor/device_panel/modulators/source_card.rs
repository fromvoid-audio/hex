//! Source-stage Utility modulator card rendering.
use super::*;
use crate::editor::device_comparison;

pub(in crate::editor) const SOURCE_EFFECT_CARD_WIDTH: f32 = 172.0;

/// Static Utility matrix controls share the verified source handoff.
#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor) fn source_utility_gain_available(
    project: &hex_project::Project,
    device: &Device,
) -> bool {
    hex_engine::project_source_utility_matrix_edit_supported(
        project,
        device.id(),
        utility_panel::GAIN,
    )
}

/// The bound receiver owns these controls. The card reuses the ordinary
/// modulator housing and deliberately has no track-chain drop geometry.
pub(in crate::editor) fn source_effect_card(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: &Device,
) -> Stateful<Div> {
    let id = device.id();
    let selector = format!("source-effect-modulation-{}", id.value());
    let measured = view.device_panel.chain_window.measure_source_effect(id);
    let entity = cx.entity();
    let min_width = SOURCE_EFFECT_CARD_WIDTH + device_meter::WIDTH;
    let outer = div()
        .on_children_prepainted(move |children, _, cx| {
            let width = if children.is_empty() {
                min_width
            } else {
                children
                    .iter()
                    .take(2)
                    .map(|frame| f32::from(frame.size.width))
                    .sum::<f32>()
                    .max(min_width)
            };
            if width.is_finite() && measured.replace(width) != width {
                let entity = entity.clone();
                cx.defer(move |cx| entity.update(cx, |_, cx| cx.notify()));
            }
        })
        .id(ElementId::Name(selector.clone().into()))
        .debug_selector(move || selector.clone())
        .min_w(px(min_width))
        .h(px(DEVICE_FRAME_HEIGHT))
        .flex()
        .flex_row()
        .flex_shrink_0();
    let Some(mut metadata) = view
        .device_panel
        .views
        .get(&id)
        .and_then(|(_, _, metadata)| metadata.as_ref().ok())
        .cloned()
    else {
        return outer.child(theme::text("source effect unavailable"));
    };
    automation_playback::sample(view, device, NativeDeviceClass::Effect, Some(&metadata));
    let Some(state) = view.state.as_ref() else {
        return outer;
    };
    // The housing owns scrolling; let this compact card contribute its full
    // content height so its lower mapping targets are not clipped.
    let active_theme = theme::ActiveTheme::get(cx);
    let mut body = hex_widgets::device_body(theme::device_style(
        active_theme,
        theme::DeviceStyleRole::Layout,
    ))
    .w(px(SOURCE_EFFECT_CARD_WIDTH
        - hex_widgets::DEVICE_FRAME_HEADER_WIDTH
        - 2.0 * hex_widgets::DEVICE_FRAME_BORDER_WIDTH))
    .flex()
    .flex_col()
    .gap(px(1.0));
    body = body.child(theme::text("source effect"));
    let is_utility =
        metadata.type_id == hex_lattice_contract::DeviceTypeId::from_static("hex.utility");
    let playing = view
        .audio_status()
        .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire));
    let live_writing_device = playing && view.device_writes_live_automation(id).is_some();
    let live_record_eligible = |parameter: ParameterId| -> bool {
        if !playing {
            return false;
        }
        let kind = DeviceAutomationTarget::Parameter(parameter);
        (live_writing_device || view.native_automation_arm_selected(id, kind))
            && hex_engine::native_parameter_input_target(&state.project, id, kind).is_ok()
    };
    let mode_parameter = utility_panel::MID_SIDE_ENABLED;
    let pending_mode = view.device_panel.gesture.snapshot().and_then(|snapshot| {
        match (snapshot.target, snapshot.value) {
            (GestureTarget::DeviceParameter { device, parameter }, ParameterValue::Bool(value))
                if device == id && parameter == mode_parameter =>
            {
                Some(value)
            }
            _ => None,
        }
    });
    let utility_row = |parameter: ParameterId, static_eligible: bool| {
        is_utility
            .then(|| {
                metadata
                    .parameters
                    .iter()
                    .find(|row| row.descriptor.id == parameter)
                    .copied()
            })
            .flatten()
            .map(|mut row| {
                row.enabled &= static_eligible || live_record_eligible(parameter);
                row
            })
    };
    let matrix_row = |parameter: ParameterId| {
        utility_row(
            parameter,
            hex_engine::project_source_utility_matrix_edit_supported(&state.project, id, parameter),
        )
    };
    let mode_row = matrix_row(mode_parameter);
    let mono_row = matrix_row(utility_panel::MONO);
    let polarity_rows = [utility_panel::INVERT_LEFT, utility_panel::INVERT_RIGHT].map(matrix_row);
    let mute_row = utility_row(
        utility_panel::MUTE,
        hex_engine::project_source_utility_mute_edit_supported(&state.project, id),
    );
    let channel_row = matrix_row(utility_panel::CHANNEL);
    let canonical_mid_side = matches!(
        metadata
            .parameters
            .iter()
            .find(|row| row.descriptor.id == mode_parameter)
            .map(|row| row.value),
        Some(ParameterValue::Bool(true))
    );
    let mid_side_active = pending_mode.unwrap_or(canonical_mid_side);
    let modulated = !device.modulation().is_empty();
    let controls = [
        (utility_panel::GAIN, "gain", None),
        (
            utility_panel::BALANCE,
            "balance",
            Some(numeric_display::NumericDisplayCodec::Balance),
        ),
        (
            utility_panel::WIDTH,
            "width",
            Some(numeric_display::NumericDisplayCodec::Percent),
        ),
        (
            utility_panel::MID_SIDE_BALANCE,
            "mid/side",
            Some(numeric_display::NumericDisplayCodec::MidSide),
        ),
    ]
    .map(|(parameter, label, codec)| {
        if !is_utility || modulated {
            return None;
        }
        let is_mode_value = matches!(
            parameter,
            utility_panel::WIDTH | utility_panel::MID_SIDE_BALANCE
        );
        let selected_pending = pending_mode.is_some_and(|mid_side| {
            is_mode_value && mid_side == (parameter == utility_panel::MID_SIDE_BALANCE)
        });
        if is_mode_value && mid_side_active != (parameter == utility_panel::MID_SIDE_BALANCE) {
            return None;
        }
        let editable = !selected_pending
            && (hex_engine::project_source_utility_matrix_edit_supported(
                &state.project,
                id,
                parameter,
            ) || live_record_eligible(parameter));
        metadata
            .parameters
            .iter()
            .find(|row| row.descriptor.id == parameter)
            .copied()
            .map(|mut row| {
                row.enabled &= editable;
                (row, label, codec)
            })
    });
    metadata.parameters.retain(|row| {
        row.enabled
            && row
                .semantics
                .is_some_and(|semantics| semantics.modulation == ParameterModulation::SampleRate)
            && hex_engine::project_device_modulation_target_supported(
                &state.project,
                id,
                row.descriptor.id,
            )
    });
    let mut control_row = div().flex().flex_wrap().w_full().gap(px(2.0));
    for (row, label, codec) in controls.iter().flatten() {
        let identity = DeviceControlIdentity {
            class: NativeDeviceClass::Effect,
            type_id: metadata.type_id,
        };
        control_row = control_row.child(parameter_control_with_presentation(
            view,
            cx,
            id,
            identity,
            row,
            ControlPresentation::CompactDial,
            ControlText {
                label: Some(label),
                codec: *codec,
            },
        ));
    }
    if let Some(row) = mode_row {
        let identity = DeviceControlIdentity {
            class: NativeDeviceClass::Effect,
            type_id: metadata.type_id,
        };
        control_row = control_row.child(parameter_control_with_presentation(
            view,
            cx,
            id,
            identity,
            &row,
            ControlPresentation::CompactButton,
            ControlText {
                label: Some("mid/side"),
                codec: None,
            },
        ));
    }
    if let Some(row) = mono_row {
        control_row = control_row.child(parameter_control_with_presentation(
            view,
            cx,
            id,
            DeviceControlIdentity {
                class: NativeDeviceClass::Effect,
                type_id: metadata.type_id,
            },
            &row,
            ControlPresentation::CompactButton,
            ControlText {
                label: Some("mono"),
                codec: None,
            },
        ));
    }
    if let Some(row) = mute_row {
        control_row = control_row.child(parameter_control_with_presentation(
            view,
            cx,
            id,
            DeviceControlIdentity {
                class: NativeDeviceClass::Effect,
                type_id: metadata.type_id,
            },
            &row,
            ControlPresentation::CompactButton,
            ControlText {
                label: Some("mute"),
                codec: None,
            },
        ));
    }
    if let Some(row) = channel_row {
        control_row = control_row.child(parameter_control_with_presentation(
            view,
            cx,
            id,
            DeviceControlIdentity {
                class: NativeDeviceClass::Effect,
                type_id: metadata.type_id,
            },
            &row,
            ControlPresentation::CompactSelector,
            ControlText {
                label: None,
                codec: None,
            },
        ));
    }
    for (row, label) in polarity_rows.iter().zip(["ø l", "ø r"]) {
        if let Some(row) = row {
            control_row = control_row.child(parameter_control_with_presentation(
                view,
                cx,
                id,
                DeviceControlIdentity {
                    class: NativeDeviceClass::Effect,
                    type_id: metadata.type_id,
                },
                row,
                ControlPresentation::CompactButton,
                ControlText {
                    label: Some(label),
                    codec: None,
                },
            ));
        }
    }
    if controls.iter().any(Option::is_some)
        || mode_row.is_some()
        || mono_row.is_some()
        || mute_row.is_some()
        || channel_row.is_some()
        || polarity_rows.iter().any(Option::is_some)
    {
        body = body.child(control_row);
    }
    for row in &metadata.parameters {
        if controls.iter().all(Option::is_none) {
            let param_id = row.descriptor.id;
            let kind = DeviceAutomationTarget::Parameter(param_id);
            let automation_state = super::automation_tint::state(
                view,
                super::automation_tint::native_device(view, id, NativeDeviceClass::Effect)
                    .or(Some(device)),
                kind,
                None,
            );
            let label_row = super::automation_tint::mark(
                active_theme,
                div()
                    .relative()
                    .px(px(4.0))
                    .h(px(15.0))
                    .child(theme::text(row.descriptor.label))
                    .children(target_overlay(view, cx, id, row)),
                automation_state,
            )
            .capture_any_mouse_down(cx.listener(
                move |view, event: &gpui::MouseDownEvent, window, cx| {
                    if event.button == gpui::MouseButton::Right
                        && view.open_parameter_automation_menu(event.position, id, kind, window, cx)
                    {
                        cx.stop_propagation();
                    }
                },
            ));
            body = body.child(label_row);
        }
    }
    let modulation = panel(view, cx, device, &metadata, true);
    let selected = view.device_panel.is_selected(id);
    let class = NativeDeviceClass::Effect;
    let focus = view.device_panel.chain_window.focus(id, cx);
    let nest_depth = view
        .state
        .as_ref()
        .map_or(0, |state| nested::depth(&state.project, id));
    let marker = nested::membership_marker(active_theme, device, nest_depth);
    let output = device_meter::render(view, device, cx, false);
    let title = device_comparison::source_title(id, metadata.name, cx);
    let rendered = hex_widgets::device_frame_with_modulators(
        with_device_drag(view, cx, device, class, title),
        theme::device_frame_style(active_theme, selected),
        bypass_action(view, device, class, cx),
        device_comparison::actions(view, device, class, selected, cx),
        body,
        modulation,
    )
    .h_full();
    let rendered = div()
        .relative()
        .h_full()
        .flex_shrink_0()
        .child(rendered)
        .children(marker);
    let card = outer.track_focus(&focus).child(rendered).child(output);
    keyboard::activation_card(view, cx, id, class, focus, card)
}
