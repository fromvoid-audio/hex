//! Device header action buttons and parameter control builders.
use super::*;

pub(in crate::editor) fn instrument_actions(
    view: &EditorView,
    track: TrackId,
    device: &hex_project::Device,
    selected: bool,
    presets_available: bool,
    cx: &mut Context<EditorView>,
) -> Div {
    let id = device.id();
    let actions = div().flex().flex_col().items_center().gap(px(2.0));
    let actions = if presets_available {
        let content = crate::editor::device_preset::actions(
            view,
            id,
            NativeDeviceClass::Instrument,
            selected,
            cx,
        );
        actions.child(content)
    } else {
        actions
    };
    let actions = if device.state().type_id().as_str() == Ok("hex.vst3")
        && !view.device_panel.degraded_plugins.contains(id.value())
    {
        actions.child(vst3_editor_button(view, id, selected, cx))
    } else {
        actions
    };
    let active_theme = theme::ActiveTheme::get(cx);
    let actions = actions.child(
        action_button(
            active_theme,
            format!("instrument-replace-{}", id.value()),
            "↻",
            "replace instrument",
            theme::DeviceActionRole::Normal,
            selected,
        )
        .on_click(cx.listener(|view, _, window, cx| {
            view.device_panel.add_menu_target = None;
            device_picker::open(view, window, cx);
        })),
    );
    let actions = if presets_available {
        actions.child(super::device_comparison::actions(
            view,
            device,
            NativeDeviceClass::Instrument,
            selected,
            cx,
        ))
    } else {
        actions
    };
    actions.child(
        action_button(
            active_theme,
            format!("instrument-remove-{}", id.value()),
            "×",
            "remove instrument",
            theme::DeviceActionRole::Destructive,
            selected,
        )
        .on_click(cx.listener(move |view, _, window, cx| {
            if finalize_controls(view, cx)
                && view.enqueue_device_barrier(Request::Edit(Command::from(
                    hex_project::DeviceCommand::RemoveInstrument { track },
                )))
            {
                keyboard::after_pointer_removal(view, id, window, cx);
            }
            cx.notify();
        })),
    )
}

pub(in crate::editor) fn bypass_action(
    view: &EditorView,
    device: &hex_project::Device,
    class: NativeDeviceClass,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    let id = device.id();
    let base_bypassed = if view.device_panel.bypass.has_pending(id) {
        device.bypassed()
    } else {
        view.device_panel
            .playback_values
            .bypass(id)
            .unwrap_or(device.bypassed())
    };
    let authored_bypassed = view.device_panel.bypass.displayed(id, base_bypassed);
    let ancestor_bypassed = view
        .state
        .as_ref()
        .is_some_and(|state| nested::ancestor_displayed_bypassed(view, &state.project, id));
    let owner_bypassed = view
        .state
        .as_ref()
        .and_then(|state| nested::owner_processing_bypassed(&state.project, id, class));
    let effective_enabled = !authored_bypassed && !ancestor_bypassed && owner_bypassed.is_none();
    let automation_state = super::automation_tint::state(
        view,
        super::automation_tint::native_device(view, id, class).or(Some(device)),
        hex_lattice_contract::DeviceAutomationTarget::HostBypass,
        None,
    );
    let (on_color, off_color) = theme::device_enable_colors(&*cx);
    let tooltip = if let Some(owner) = owner_bypassed {
        match (owner, authored_bypassed) {
            ("main", true) => "bypassed by main fx · switch off",
            ("main", false) => "bypassed by main fx · switch on",
            (_, true) => "bypassed by track fx · switch off",
            (_, false) => "bypassed by track fx · switch on",
        }
    } else if ancestor_bypassed {
        if authored_bypassed {
            "bypassed by parent · child switch off"
        } else {
            "bypassed by parent · child switch on"
        }
    } else if class == NativeDeviceClass::Instrument {
        "toggle instrument bypass"
    } else {
        "toggle device bypass"
    };
    let control = hex_widgets::device_state_indicator(
        format!("device-bypass-{}", id.value()).into(),
        effective_enabled,
        on_color,
        off_color,
    )
    .when(ancestor_bypassed, |indicator| {
        indicator.child(
            div()
                .debug_selector(move || format!("device-bypass-parent-off-{}", id.value()))
                .size_full(),
        )
    })
    .when(owner_bypassed.is_some(), |indicator| {
        indicator.child(
            div()
                .debug_selector(move || format!("device-bypass-owner-off-{}", id.value()))
                .size_full(),
        )
    })
    .tooltip(move |_, cx| {
        cx.new(|_| crate::editor::transport::MiniTooltip {
            kind: crate::tooltips::Kind::Identification,
            description: tooltip.into(),
        })
        .into()
    })
    .on_mouse_down(
        gpui::MouseButton::Right,
        cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
            view.open_parameter_automation_menu(
                event.position,
                id,
                hex_lattice_contract::DeviceAutomationTarget::HostBypass,
                window,
                cx,
            );
            cx.stop_propagation();
        }),
    )
    .on_click(cx.listener(move |view, _, _, cx| {
        if finalize_controls(view, cx) {
            view.remember_automation_parameter(
                id,
                hex_lattice_contract::DeviceAutomationTarget::HostBypass,
            );
            view.toggle_device_bypass(id);
        }
        cx.notify();
    }));
    super::automation_tint::mark(&*cx, control, automation_state)
}

pub(in crate::editor) fn device_actions(
    view: &EditorView,
    device: &hex_project::Device,
    class: NativeDeviceClass,
    selected: bool,
    presets_available: bool,
    cx: &mut Context<EditorView>,
) -> Div {
    let id = device.id();
    let mut actions = div().flex().flex_col().items_center().gap(px(2.0));
    if presets_available {
        let content = crate::editor::device_preset::actions(view, id, class, selected, cx);
        actions = actions.child(content);
    }
    if matches!(
        device.state().type_id(),
        hex_lattice_contract::VST3_DEVICE_TYPE_ID | hex_lattice_contract::CLAP_DEVICE_TYPE_ID
    ) && !view.device_panel.degraded_plugins.contains(id.value())
    {
        actions = actions.child(vst3_editor_button(view, id, selected, cx));
    }
    if presets_available {
        actions = actions.child(super::device_comparison::actions(
            view, device, class, selected, cx,
        ));
    }
    actions.child(
        action_button(
            &*cx,
            format!("device-remove-{}", id.value()),
            "×",
            "remove device",
            theme::DeviceActionRole::Destructive,
            selected,
        )
        .on_click(cx.listener(move |view, _, window, cx| {
            if finalize_controls(view, cx)
                && view.enqueue_device_barrier(Request::Edit(Command::from(
                    hex_project::DeviceCommand::RemoveDevice(id),
                )))
            {
                keyboard::after_pointer_removal(view, id, window, cx);
            }
            cx.notify();
        })),
    )
}

pub(in crate::editor) const VST3_EDITOR_GLYPH: &str = "↗";

pub(in crate::editor) fn vst3_editor_button(
    view: &EditorView,
    id: DeviceId,
    selected: bool,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    let open = view
        .device_panel
        .plugin_editor_windows
        .contains(&id.value());
    action_button(
        &*cx,
        format!("device-vst3-editor-{}", id.value()),
        VST3_EDITOR_GLYPH,
        if open {
            "hide plugin editor"
        } else {
            "show plugin editor"
        },
        if open {
            theme::DeviceActionRole::Enabled
        } else {
            theme::DeviceActionRole::Normal
        },
        selected,
    )
    .on_click(cx.listener(move |view, _, _, cx| {
        view.enqueue(Request::TogglePluginEditor {
            project_generation: view.project_generation,
            device: id,
        });
        cx.notify();
    }))
}

pub(in crate::editor) fn action_button(
    theme: impl theme::ThemeSource,
    id: String,
    icon: &'static str,
    tooltip: &'static str,
    role: theme::DeviceActionRole,
    selected: bool,
) -> Stateful<Div> {
    button_details(
        hex_widgets::device_action(
            theme::text(icon),
            theme::device_header_action_style(theme, selected, role),
        ),
        id,
        tooltip,
    )
}

/// Latched header/toolbar settings retain segment artwork, distinct from commands.
pub(in crate::editor) fn segment_button(
    theme: impl theme::ThemeSource,
    id: String,
    label: &'static str,
    tooltip: &'static str,
    role: theme::DeviceActionRole,
    selected: bool,
) -> Stateful<Div> {
    button_details(
        hex_widgets::device_segment(
            theme::text(label),
            theme::device_header_action_style(theme, selected, role),
        ),
        id,
        tooltip,
    )
}

pub(in crate::editor) fn button_details(
    surface: Div,
    id: String,
    tooltip: &'static str,
) -> Stateful<Div> {
    surface
        .id(ElementId::Name(id.clone().into()))
        .debug_selector(move || id.clone())
        .cursor(gpui::CursorStyle::PointingHand)
        .tooltip(move |_, cx| {
            cx.new(|_| crate::editor::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: tooltip.into(),
            })
            .into()
        })
}

// Host-specific composition policy stays outside the shared bindings.
pub(in crate::editor) fn binding_policy(
    _view: &EditorView,
    _key: ParameterKey,
    identity: DeviceControlIdentity,
    descriptor: ParameterDescriptor,
    presentation: ControlPresentation,
    display: ControlText,
) -> bindings::BindingPolicy {
    let tab_navigation = hex_devices::device_previews::is_operator(identity.type_id);
    let toggle_appearance = if presentation == ControlPresentation::CompactButton {
        match display.label {
            Some("") => ToggleAppearance::MicroSquare,
            _ => ToggleAppearance::CompactButton,
        }
    } else {
        ToggleAppearance::Standard
    };
    let choice_order = match descriptor.kind {
        ParameterKind::Choice { labels } => Some(operator_panel::choice_order(
            identity,
            descriptor.id,
            labels.len(),
        )),
        _ => None,
    };
    bindings::BindingPolicy {
        tab_navigation,
        toggle_appearance,
        choice_order,
    }
}

/// Bind the active Arrangement trim on the persistent device toolbar.
pub(in crate::editor) fn parameter_control(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    parameter: &NativeDeviceParameterView,
) -> Div {
    parameter_control_with_presentation(
        view,
        cx,
        device,
        identity,
        parameter,
        ControlPresentation::Standard,
        ControlText::default(),
    )
}

/// Presentation, display text, and optional label override for one bound parameter control.
pub(in crate::editor) struct ParameterControlStyle {
    pub(in crate::editor) presentation: ControlPresentation,
    pub(in crate::editor) display: ControlText,
    pub(in crate::editor) label_override: Option<gpui::SharedString>,
}

pub(in crate::editor) fn parameter_control_with_presentation(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    parameter: &NativeDeviceParameterView,
    presentation: ControlPresentation,
    display: ControlText,
) -> Div {
    parameter_control_with_label(
        view,
        cx,
        device,
        identity,
        parameter,
        ParameterControlStyle {
            presentation,
            display,
            label_override: None,
        },
    )
}

pub(in crate::editor) fn parameter_control_with_label(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    parameter: &NativeDeviceParameterView,
    style: ParameterControlStyle,
) -> Div {
    let ParameterControlStyle {
        presentation,
        display,
        label_override,
    } = style;
    let label_for_width = label_override
        .as_ref()
        .map(|s| s.as_ref())
        .or(display.label);
    let compact_toggle_width = match label_for_width {
        Some("bass mono" | "mono" | "maximize" | "auto" | "mid/side") => 64.0,
        Some("r" | "q") => 14.0,
        Some("s" | "m")
            if identity.type_id == hex_devices::multiband_dynamics::MULTIBAND_DYNAMICS_TYPE_ID =>
        {
            18.0
        }
        Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "on" | "fix" | "") => 18.0,
        Some("ø l" | "ø r" | "mute" | "dc") => 31.0,
        _ => 40.0,
    };
    let control = bindings::render_parameter(
        view,
        cx,
        device,
        identity,
        parameter,
        bindings::BindingPresentation {
            kind: presentation,
            text: display,
            label_override,
            policy: binding_policy,
            compact_toggle_width,
        },
    );
    let overlay = modulators::target_overlay(view, cx, device, parameter);
    if let Some(overlay) = overlay {
        control.relative().child(overlay)
    } else {
        control
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_panel_action_constants_remain_positive() {
        const { assert!(DEVICE_PANEL_HEIGHT > DEVICE_FRAME_HEIGHT) };
        const { assert!(DEVICE_FRAME_WIDTH > 0.0) };
    }
}
