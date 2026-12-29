//! MIDI processor, audio effect card, and automation trim strip rendering.
use super::*;

pub(in crate::editor) fn render_midi_processor(
    view: &mut EditorView,
    window: Option<&Window>,
    cx: &mut Context<EditorView>,
    device: &hex_project::Device,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let device_id = device.id();
    let selected = view.device_panel.is_selected(device_id);
    let device_view = view
        .device_panel
        .views
        .remove(&device_id)
        .filter(|(class, cached, _)| {
            *class == NativeDeviceClass::MidiProcessor && cached == device.state()
        })
        .map(|(_, _, result)| result)
        .unwrap_or_else(|| {
            hex_engine::native_device_view_for_class(
                NativeDeviceClass::MidiProcessor,
                device.state(),
            )
            .map_err(|error| {
                hex_session::service::text::lowercase_outside_verbatim(&error.to_string())
            })
        });
    automation_playback::sample(
        view,
        device,
        NativeDeviceClass::MidiProcessor,
        device_view.as_ref().ok(),
    );
    let leading = bypass_action(view, device, NativeDeviceClass::MidiProcessor, cx);
    let header_actions = device_actions(
        view,
        device,
        NativeDeviceClass::MidiProcessor,
        selected,
        device_view.is_ok(),
        cx,
    );
    let rendered = match &device_view {
        _ if view.device_panel.collapsed.contains(&device_id) => fold::frame(
            view,
            cx,
            device,
            NativeDeviceClass::MidiProcessor,
            device_view.as_ref().ok(),
            leading,
            header_actions,
        ),
        Ok(device_view) => {
            let body = midi_processors::render_body(view, cx, device_id, device_view)
                .unwrap_or_else(|| {
                    parameter_rows::body(
                        view,
                        window,
                        cx,
                        device_id,
                        DeviceControlIdentity {
                            class: NativeDeviceClass::MidiProcessor,
                            type_id: device_view.type_id,
                        },
                        device_view,
                    )
                });
            hex_widgets::device_frame_with_panels(
                device_drag_title(
                    view,
                    cx,
                    device,
                    NativeDeviceClass::MidiProcessor,
                    theme::text(device_view.name.clone()),
                ),
                theme::device_frame_style(active_theme, selected),
                leading,
                header_actions,
                body,
                modulators::macro_panel(view, cx, device, device_view, false),
                modulators::panel(view, cx, device, device_view, false),
            )
        }
        Err(error) => {
            let body = crate::device_composition::unsupported_body(
                active_theme,
                theme::text(format!("unsupported midi processor state · {error}")),
            )
            .id(ElementId::Name(
                format!("device-body-{}", device_id.value()).into(),
            ))
            .debug_selector(move || format!("device-body-{}", device_id.value()));
            let title = theme::text(
                device
                    .state()
                    .type_id()
                    .as_str()
                    .unwrap_or("unknown midi processor"),
            );
            device_frame(
                device_drag_title(view, cx, device, NativeDeviceClass::MidiProcessor, title),
                theme::device_frame_style(active_theme, selected),
                leading,
                header_actions,
                body,
            )
        }
    };
    let rendered = rendered
        .h_full()
        .debug_selector(move || format!("device-shell-{}", device_id.value()));
    view.device_panel.views.insert(
        device_id,
        (
            NativeDeviceClass::MidiProcessor,
            device.state().clone(),
            device_view,
        ),
    );
    let card_width = device_card_width(view, NativeDeviceClass::MidiProcessor, device);
    div()
        .id(("midi-processor-device", device_id.value()))
        .debug_selector(move || format!("midi-processor-device-{}", device_id.value()))
        .min_w(px(card_width))
        .h(px(DEVICE_FRAME_HEIGHT))
        .flex()
        .flex_shrink_0()
        .capture_any_mouse_down(device_selection_listener(
            device_id,
            view.project_generation,
            view.device_panel.owner,
            cx,
        ))
        .child(rendered)
}

pub(in crate::editor) fn render_effect(
    view: &mut EditorView,
    window: Option<&Window>,
    cx: &mut Context<EditorView>,
    track: TrackId,
    device: &hex_project::Device,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let device_id = device.id();
    let selected = view.device_panel.is_selected(device_id);
    let device_view = view
        .device_panel
        .views
        .remove(&device_id)
        .filter(|(class, cached, _)| {
            *class == NativeDeviceClass::Effect && cached == device.state()
        })
        .map(|(_, _, result)| result)
        .unwrap_or_else(|| {
            hex_engine::native_device_view_for_class(NativeDeviceClass::Effect, device.state())
                .map_err(|error| {
                    hex_session::service::text::lowercase_outside_verbatim(&error.to_string())
                })
        });
    automation_playback::sample(
        view,
        device,
        NativeDeviceClass::Effect,
        device_view.as_ref().ok(),
    );
    let leading = bypass_action(view, device, NativeDeviceClass::Effect, cx);
    let header_actions = device_actions(
        view,
        device,
        NativeDeviceClass::Effect,
        selected,
        device_view.is_ok(),
        cx,
    );
    let output = device_meter::render(
        view,
        device,
        cx,
        device_view.is_ok()
            && peak_panel::shows_history(device.state().type_id())
            && !view.device_panel.collapsed.contains(&device.id()),
    );
    let rendered = match &device_view {
        _ if view.device_panel.collapsed.contains(&device_id) => fold::frame(
            view,
            cx,
            device,
            NativeDeviceClass::Effect,
            device_view.as_ref().ok(),
            leading,
            header_actions,
        ),
        _ if matches!(
            device.state().type_id(),
            hex_lattice_contract::VST3_DEVICE_TYPE_ID | hex_lattice_contract::CLAP_DEVICE_TYPE_ID
        ) =>
        {
            let body = vst3_status_body(view, device, cx);
            hex_widgets::device_frame_with_panels(
                device_drag_title(
                    view,
                    cx,
                    device,
                    NativeDeviceClass::Effect,
                    view.vst3_device_title(device),
                ),
                theme::device_frame_style(active_theme, selected),
                leading,
                header_actions,
                body,
                modulators::vst3_macro_panel(view, cx, device),
                modulators::vst3_panel(view, cx, device),
            )
        }
        Ok(device_view) => {
            let body = effect_body(
                view,
                window,
                cx,
                device,
                device_view,
                hex_engine::ProcessorChainOwner::Track(track.value()),
            );
            hex_widgets::device_frame_with_panels(
                device_drag_title(
                    view,
                    cx,
                    device,
                    NativeDeviceClass::Effect,
                    theme::text(device_view.name.clone()),
                ),
                theme::device_frame_style(active_theme, selected),
                leading,
                header_actions,
                body,
                modulators::macro_panel(view, cx, device, device_view, true),
                modulators::panel(view, cx, device, device_view, true),
            )
        }
        Err(error) => {
            let body = crate::device_composition::unsupported_body(
                active_theme,
                theme::text(format!("unsupported device state · {error}")),
            )
            .id(ElementId::Name(
                format!("device-body-{}", device_id.value()).into(),
            ))
            .debug_selector(move || format!("device-body-{}", device_id.value()));
            let title = theme::text(
                device
                    .state()
                    .type_id()
                    .as_str()
                    .unwrap_or("unknown device"),
            );
            device_frame(
                device_drag_title(view, cx, device, NativeDeviceClass::Effect, title),
                theme::device_frame_style(active_theme, selected),
                leading,
                header_actions,
                body,
            )
        }
    };
    let rendered = rendered
        .h_full()
        .debug_selector(move || format!("device-shell-{}", device_id.value()));
    view.device_panel.views.insert(
        device_id,
        (
            NativeDeviceClass::Effect,
            device.state().clone(),
            device_view,
        ),
    );
    let card_width = device_card_width(view, NativeDeviceClass::Effect, device);
    let nest_depth = view
        .state
        .as_ref()
        .map_or(0, |state| nested::depth(&state.project, device_id));
    let marker = nested::membership_marker(active_theme, device, nest_depth);
    let rendered = div()
        .relative()
        .min_w(px(card_width - device_meter::WIDTH))
        .flex_shrink_0()
        .child(rendered)
        .children(marker);
    div()
        .id(("effect-device", device_id.value()))
        .debug_selector(move || format!("effect-device-{}", device_id.value()))
        .min_w(px(card_width))
        .h(px(DEVICE_FRAME_HEIGHT))
        .flex()
        .flex_shrink_0()
        .capture_any_mouse_down(device_selection_listener(
            device_id,
            view.project_generation,
            view.device_panel.owner,
            cx,
        ))
        .child(rendered)
        .child(output)
}

pub(in crate::editor) fn render_automation_trim(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
) -> Option<Div> {
    use hex_lattice_contract::DeviceAutomationTarget;
    let target = view.selected_automation_trim()?;
    let descriptor = match target.kind {
        DeviceAutomationTarget::HostInputGain => hex_engine::DEVICE_INPUT_GAIN,
        DeviceAutomationTarget::HostOutputGain => hex_engine::DEVICE_OUTPUT_GAIN,
        _ => return None,
    };
    let state = view.state.as_ref()?;
    let device = target.current(&state.project, view.project_generation)?;
    let identity = DeviceControlIdentity {
        class: target.class,
        type_id: device.state().type_id(),
    };
    let value =
        hex_engine::native_device_parameter_for_class(target.class, device.state(), descriptor.id)
            .ok()?;
    let control = bindings::render_parameter(
        view,
        cx,
        target.device,
        identity,
        &NativeDeviceParameterView {
            descriptor,
            semantics: None,
            value,
            enabled: true,
        },
        bindings::BindingPresentation {
            kind: ControlPresentation::InlineValue,
            text: ControlText::default(),
            label_override: None,
            policy: binding_policy,
            compact_toggle_width: 0.0,
        },
    );
    Some(
        div()
            .flex()
            .items_center()
            .gap(px(3.0))
            .flex_shrink_0()
            .child(theme::text(descriptor.label))
            .child(control),
    )
}

/// Track, return, main and pad hosts share all native layouts and display laws.
pub(in crate::editor::device_panel) fn effect_body(
    view: &mut EditorView,
    window: Option<&Window>,
    cx: &mut Context<EditorView>,
    device: &hex_project::Device,
    device_view: &NativeDeviceView,
    owner: hex_engine::ProcessorChainOwner,
) -> Stateful<Div> {
    let device_id = device.id();
    let panel = hex_devices::effect_panel_type(device_view.type_id);
    #[cfg(all(test, feature = "ui-test-support"))]
    let panel = view.device_panel.effect_panel_fixture.unwrap_or(panel);
    if panel == hex_devices::container::TYPE_ID
        && let [mix] = device_view.parameters.as_slice()
    {
        let control = parameter_control_with_presentation(
            view,
            cx,
            device_id,
            DeviceControlIdentity {
                class: NativeDeviceClass::Effect,
                type_id: device_view.type_id,
            },
            mix,
            ControlPresentation::CompactDial,
            ControlText::default(),
        );
        div()
            .id(ElementId::Name(
                format!("device-body-{}", device_id.value()).into(),
            ))
            .debug_selector(move || format!("device-body-{}", device_id.value()))
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(control)
    } else if device_view.type_id == hex_lattice_contract::EXTERNAL_AUDIO_EFFECT_TYPE_ID {
        external_panel::render_body(view, cx, device, device_view)
    } else if panel.as_str() == Ok("hex.utility") {
        utility_panel::render_body(view, cx, device_id, device_view)
    } else if panel.as_str() == Ok("hex.limiter") {
        limiter_panel::render_body(view, cx, device, device_view)
    } else if panel.as_str() == Ok("hex.compressor") {
        compressor_panel::render_body(view, cx, device, device_view)
    } else if panel.as_str() == Ok("hex.saturator") {
        saturator_panel::render_body(view, cx, device_id, device.state(), device_view)
    } else if panel.as_str() == Ok("hex.reverb") {
        reverb_panel::render_body(view, cx, device_id, device_view, owner)
    } else if panel == hex_devices::wave_bank::TYPE_ID {
        wave_bank_panel::render_body(view, cx, device_id, device_view)
    } else if panel == hex_devices::filter_delay::FILTER_DELAY_TYPE_ID {
        filter_delay_panel::render_body(view, cx, device_id, device_view, owner)
    } else if panel.as_str() == Ok("hex.delay") {
        delay_panel::render_body(view, cx, device_id, device.state(), device_view, owner)
    } else if panel == hex_devices::multiband_dynamics::MULTIBAND_DYNAMICS_TYPE_ID {
        multiband_panel::render_body(view, cx, device_id, device_view)
    } else if panel.as_str() == Ok("hex.kiln") {
        kiln_panel::render_body(view, cx, device_id, device_view)
    } else if panel.as_str() == Ok("hex.overdrive") {
        overdrive_panel::render_body(view, cx, device_id, device.state(), device_view, owner)
    } else if panel.as_str() == Ok("hex.rattle") {
        rattle_panel::render_body(view, cx, device, device_view)
    } else if peak_panel::supports(device_view.type_id) {
        peak_panel::render_body(view, cx, device.id(), device_view, owner)
    } else if panel.as_str() == Ok("hex.filter") {
        filter_panel::render_body(view, cx, device, device_view, owner)
    } else if panel.as_str() == Ok("hex.gate") {
        gate_panel::render_body(view, cx, device, device_view)
    } else if panel.as_str() == Ok("hex.auto-pan") {
        auto_pan_panel::render_body(view, cx, device_id, device_view)
    } else if panel.as_str() == Ok("hex.chorus") {
        chorus_panel::render_body(view, cx, device_id, device_view)
    } else if panel == hex_devices::bond::TYPE_ID {
        bond_panel::render_body(view, cx, device, device_view)
    } else if panel == hex_devices::alloy::TYPE_ID {
        alloy_panel::render_body(view, cx, device, device_view)
    } else if panel.as_str() == Ok("hex.shifter") {
        shifter_panel::render_body(view, cx, device_id, device_view)
    } else if panel.as_str() == Ok("hex.eq") {
        let sample_rate = view
            .state
            .as_ref()
            .map_or(48000, |state| state.project.sample_rate());
        eq_panel::render_body(
            view,
            cx,
            device_id,
            owner,
            device.state(),
            device_view,
            sample_rate,
        )
    } else {
        let body = if let Some(schema) = package_panel::installed_schema(device_view.type_id) {
            let snapshot = view.device_panel.package_snapshots.get(&device_id).cloned();
            package_panel::render_body(
                view,
                window,
                cx,
                package_panel::PackageRenderInput {
                    device: device_id,
                    identity: DeviceControlIdentity {
                        class: NativeDeviceClass::Effect,
                        type_id: device_view.type_id,
                    },
                    device_view,
                    schema: schema.as_ref().map_err(String::as_str),
                    snapshot: snapshot.as_ref(),
                },
            )
        } else {
            parameter_rows::body(
                view,
                window,
                cx,
                device_id,
                DeviceControlIdentity {
                    class: NativeDeviceClass::Effect,
                    type_id: device_view.type_id,
                },
                device_view,
            )
        };
        package_panel::with_sidechain(view, cx, device_id, device_view, body)
    }
}
