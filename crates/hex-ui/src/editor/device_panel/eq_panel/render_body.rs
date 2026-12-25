//! EQ panel header controls, response graph container, and band parameter body rendering.

use super::*;

// Commands and latched settings share text geometry, retaining distinct paint.
fn text_action_button(
    theme: impl theme::ThemeSource,
    id: String,
    label: &'static str,
    tooltip: &'static str,
    role: theme::DeviceActionRole,
    selected: bool,
) -> Stateful<Div> {
    text_button(action_button(theme, id, label, tooltip, role, selected))
}

pub(super) fn text_segment_button(
    theme: impl theme::ThemeSource,
    id: String,
    label: &'static str,
    tooltip: &'static str,
    role: theme::DeviceActionRole,
    selected: bool,
) -> Stateful<Div> {
    text_button(segment_button(theme, id, label, tooltip, role, selected))
}

fn text_button(surface: Stateful<Div>) -> Stateful<Div> {
    surface
        .w_auto()
        .min_w(px(hex_widgets::DEVICE_HEADER_ACTION_SIZE))
        .px(px(3.0))
        .text_size(px(8.0))
        .line_height(px(10.0))
        .whitespace_nowrap()
}

/// Per-node policies for EQ bands: every displayed band remains selectable for
/// Press/Release audition, while edit admission pauses during an in-flight
/// creation draft without disturbing node-zero creation drags.
fn node_policies(
    nodes: &[hex_widgets::ResponseGraphNode],
    editable: bool,
) -> Vec<hex_widgets::ResponseGraphNodePolicy> {
    nodes
        .iter()
        .map(|node| {
            if editable {
                hex_widgets::ResponseGraphNodePolicy::full(node.id)
            } else {
                hex_widgets::ResponseGraphNodePolicy::selectable_only(node.id)
            }
        })
        .collect()
}

pub(in crate::editor::device_panel) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    owner: hex_engine::ProcessorChainOwner,
    canonical: &NativeDeviceState,
    device_view: &NativeDeviceView,
    sample_rate: u32,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let Ok(state) = EqState::from_editor(canonical) else {
        return div()
            .id("eq-unavailable")
            .child(theme::text("eq state unavailable"));
    };
    if view
        .device_panel
        .eq_panels
        .get(&device)
        .is_some_and(|p| p.generation != view.project_generation)
    {
        view.device_panel.eq_panels.remove(&device);
    }
    if !view.device_panel.eq_panels.contains_key(&device) {
        let style = theme::device_style(active_theme, theme::DeviceStyleRole::Display);
        let entity = cx.new(|cx| {
            let mut graph =
                ResponseGraph::new(cx, format!("eq-response-{}", device.value()), style);
            graph.set_circular_nodes(true, cx);
            graph.set_editable(true, cx);
            graph.set_tab_navigation(true, cx);
            graph.set_creation_enabled(true);
            graph.set_blank_marquee_enabled(true, cx);
            graph.set_backspace_removal(true);
            graph
        });
        let generation = view.project_generation;
        let subscription = cx.subscribe(
            &entity,
            move |view, graph, event: &ResponseGraphEvent, cx| {
                handle_event(view, cx, device, generation, graph.entity_id(), *event);
            },
        );
        let scroll_subscription = cx.subscribe(
            &entity,
            move |view, _, event: &hex_widgets::ResponseGraphScrollEvent, cx| {
                gestures::scroll_event(view, cx, device, generation, *event);
            },
        );
        let marquee_subscription = cx.subscribe(
            &entity,
            move |view, graph, event: &ResponseGraphMarqueeEvent, cx| {
                marquee_event(view, cx, device, generation, graph.entity_id(), event);
            },
        );
        view.device_panel.eq_panels.insert(
            device,
            Panel {
                entity,
                _subscription: subscription,
                _scroll_subscription: scroll_subscription,
                _marquee_subscription: marquee_subscription,
                generation,
                authored_state: canonical.clone(),
                selected: state.nodes.first().map(|n| n.id),
                group: Vec::new(),
                collapse: None,
                delete_on_release: None,
                group_drag: None,
                armed: false,
                show_input: true,
                grab_peak: false,
                focus_subscription: None,
                graph_focus_subscription: None,
                pair_drag: None,
                node_scroll: None,
                scroll_queue: Default::default(),
                scroll_blur_subscription: None,
                bank: 0,
                creation: None,
                cancel_creation_capture: false,
                response: None,
                owner,
                sample_rate,
            },
        );
    }
    reconcile_creation(view, device, canonical);
    let creation_idle = !view.persistence.opening_project
        && !view.persistence.close_prompt_open
        && view.worker_requests_pending == 0
        && view.pending_requests.is_empty()
        && view.device_panel.gesture_barriers.is_empty()
        && view.device_panel.gesture.snapshot().is_none()
        && !view.device_panel.has_pending_draft(cx);
    let Some(panel) = view.device_panel.eq_panels.get_mut(&device) else {
        return div().id("eq-unavailable");
    };
    panel.owner = owner;
    panel.sample_rate = sample_rate;
    if panel.cancel_creation_capture {
        panel.cancel_creation_capture = false;
        if panel
            .creation
            .as_ref()
            .is_none_or(|creation| creation.terminal.is_some())
            && panel.pair_drag.is_none()
            && panel.node_scroll.is_none()
        {
            panel.entity.update(cx, |graph, cx| graph.cancel(cx));
        }
    }
    // Canonical replacement retires held drafts through the keyed worker event.
    // A released draft remains frozen until its exact terminal is installed.
    if &panel.authored_state != canonical {
        panel.authored_state = canonical.clone();
        // Events share this persistent mode with rendering. Repair only when
        // canonical state changes: a newly created node is selected optimistically
        // before its ID appears in the worker's published state.
        panel.selected = panel.selected.filter(|id| state.node(*id).is_ok());
        panel.group.retain(|id| state.node(*id).is_ok());
        if panel.group.len() < 2 {
            panel.group.clear();
        }
    }
    let displayed = panel
        .creation
        .as_ref()
        .map(|creation| &creation.state)
        .unwrap_or(&state)
        .clone();
    let selected = panel.selected.filter(|id| displayed.node(*id).is_ok());
    let show_creation_hint =
        creation_idle && displayed.nodes.len() < eq::MAX_NODES && panel.creation.is_none();
    let grab_peak = panel.grab_peak;
    let bank = panel.bank;
    let group = panel.group.clone();
    let entity = panel.entity.clone();
    let nodes_editable = panel.creation.is_none();
    let model = response_model(
        view,
        active_theme,
        ResponseModelInput {
            device,
            state: &displayed,
            device_view,
            rate: sample_rate,
            bank,
            selected,
            group: &group,
            owner,
        },
    );
    let (scroll_nodes, slope_nodes) = gestures::scroll_nodes(view, device, &displayed, cx);
    let relative_command_y_nodes = displayed
        .nodes
        .iter()
        .filter(|node| node.kind == eq::NodeKind::Bell)
        .map(|node| node.id.value())
        .collect();
    let affected = super::super::modulators::affected_parameters(view, device);
    let highlighted = displayed
        .nodes
        .iter()
        .filter(|node| {
            NodeParameter::ALL.into_iter().any(|field| {
                node.id
                    .parameter(field)
                    .is_ok_and(|id| affected.contains(&id))
            })
        })
        .map(|node| node.id.value())
        .collect();
    let highlight = super::super::modulators::affected_color(active_theme);
    if let Some(model) = model {
        let policies = node_policies(&model.nodes, nodes_editable);
        entity.update(cx, |graph, cx| {
            graph.set_highlighted_nodes(highlighted, highlight, cx);
            graph.set_creation_drag_enabled(true);
            graph.set_curve_creation_enabled(show_creation_hint, cx);
            graph.set_spectrum_grab_enabled(grab_peak && show_creation_hint, cx);
            graph.set_spectrum_grab_label_formatter(
                Some((sample_rate, axes::format_frequency_at_x)),
                cx,
            );
            graph.set_creation_hint_resolver(
                show_creation_hint.then_some(node_geometry::creation_hint),
                cx,
            );
            let _ = graph.set_axes(Some(axes::frequency_axes(sample_rate)), cx);
            let _ = graph.set_analyzer_style(theme::device_analyzer_style(active_theme), cx);
            let _ = graph.set_scroll_nodes(scroll_nodes, slope_nodes, cx);
            let _ = graph.set_relative_command_y_nodes(relative_command_y_nodes, cx);
            let _ = graph.set_model_with_node_policies(
                model,
                policies,
                theme::device_style(active_theme, theme::DeviceStyleRole::Display),
                cx,
            );
        });
    }
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: canonical.type_id(),
    };
    let mut toolbar = div()
        .debug_selector(move || format!("eq-toolbar-{}", device.value()))
        .flex()
        .items_center()
        .gap(px(3.0))
        .flex_wrap()
        .content_start()
        .w_full()
        .text_size(px(8.0))
        .line_height(px(10.0))
        .flex_shrink_0();
    toolbar = toolbar.child(control(
        view,
        cx,
        device,
        identity,
        device_view,
        eq::MODE,
        "mode",
    ));
    toolbar = toolbar.child(control(
        view,
        cx,
        device,
        identity,
        device_view,
        eq::OUTPUT_GAIN,
        "out",
    ));
    for (index, label) in ["st", "l", "r", "m", "s"].into_iter().enumerate() {
        toolbar = toolbar.child(
            text_segment_button(
                active_theme,
                format!("eq-bank-{}-{index}", device.value()),
                label,
                "select authored channel bank",
                theme::DeviceActionRole::Normal,
                index as u8 == bank,
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                if finalize_controls(view, cx)
                    && let Some(p) = view.device_panel.eq_panels.get_mut(&device)
                {
                    p.bank = index as u8;
                    p.group.clear();
                }
                cx.notify();
            })),
        );
    }
    toolbar = toolbar.child(theme::text(format!("{} / 64", state.nodes.len())));
    toolbar = {
        let control = spectrum::toggle(view, cx, device, owner, canonical.type_id());
        toolbar.child(control)
    };
    let show_input = view
        .device_panel
        .eq_panels
        .get(&device)
        .is_some_and(|panel| panel.show_input);
    toolbar = toolbar.child(
        text_segment_button(
            active_theme,
            format!("eq-spectrum-input-{}", device.value()),
            "input",
            "show actual pre-eq input spectrum; output stays visible",
            theme::DeviceActionRole::Normal,
            show_input,
        )
        .on_click(cx.listener(move |view, _, _, cx| {
            if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
                panel.show_input = !panel.show_input;
            }
            cx.notify();
        })),
    );
    let armed = view
        .device_panel
        .eq_panels
        .get(&device)
        .is_some_and(|p| p.armed);
    toolbar = toolbar.child(
        text_segment_button(
            active_theme,
            format!("eq-audition-{}", device.value()),
            "listen",
            "hold a node to audition its filter",
            theme::DeviceActionRole::Normal,
            armed,
        )
        .on_click(cx.listener(move |view, _, _, cx| {
            if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
                panel.armed = !panel.armed;
            }
            if let Some(audio) = view.audio.as_mut() {
                let _ = audio.control.audition_cancel();
            }
            cx.notify();
        })),
    );
    toolbar = toolbar.child(
        text_segment_button(
            active_theme,
            format!("eq-grab-peak-{}", device.value()),
            "grab peak",
            "hover over the peak spectrum, then pull a highlighted peak down",
            theme::DeviceActionRole::Normal,
            grab_peak,
        )
        .on_click(cx.listener(move |view, _, _, cx| {
            if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
                panel.grab_peak = !panel.grab_peak;
            }
            cx.notify();
        })),
    );
    let mut bottom = div()
        .debug_selector(move || format!("eq-footer-{}", device.value()))
        .flex()
        .items_center()
        .gap(px(2.0))
        .flex_wrap()
        .content_start()
        .w_full()
        .flex_shrink_0();
    let mut actions = div().flex().items_center().gap(px(2.0)).h(px(14.0));
    if let Some(id) = selected {
        for (field, label) in [
            (NodeParameter::Enabled, "on"),
            (NodeParameter::Kind, "shape"),
            (NodeParameter::Frequency, "freq"),
            (NodeParameter::Gain, "gain"),
            (NodeParameter::Q, "q"),
            (NodeParameter::Slope, "slope"),
        ] {
            if let Ok(parameter) = id.parameter(field) {
                bottom = bottom.child(control(
                    view,
                    cx,
                    device,
                    identity,
                    device_view,
                    parameter,
                    label,
                ));
            }
        }
        let removed = if group.len() > 1 { group } else { vec![id] };
        actions = actions.child(
            text_action_button(
                active_theme,
                format!("eq-remove-{}", device.value()),
                "remove",
                "remove selected nodes and their automation",
                theme::DeviceActionRole::Normal,
                true,
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                remove_nodes(view, cx, device, removed.clone());
            })),
        );
    } else {
        bottom = bottom.child(theme::text(shortcut!(
            "drag curve or double-click to add · ",
            cmd,
            "-drag anywhere"
        )));
    }
    let body = bottom;
    let sidebar = crate::device_composition::eq_sidebar(
        format!("eq-sidebar-{}", device.value()),
        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(toolbar)
            .child(body),
        actions,
    )
    .debug_selector(move || format!("eq-sidebar-{}", device.value()));
    let graph = view.device_overlay_slot_or_inline(entity);
    crate::device_composition::eq_graph_body(active_theme, graph, sidebar)
        .min_w(px(crate::device_composition::EQ8_FRAME_WIDTH))
        .on_children_prepainted(spectrum::focus_listener(view, cx, device))
        .id(ElementId::Name(
            format!("eq-body-{}", device.value()).into(),
        ))
}

fn control(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    device_view: &NativeDeviceView,
    id: ParameterId,
    label: &'static str,
) -> Stateful<Div> {
    let Some(parameter) = device_view
        .parameters
        .iter()
        .find(|p| p.descriptor.id == id)
    else {
        return div().id(ElementId::Name(format!("eq-missing-{}", id.value()).into()));
    };
    let numeric = matches!(
        parameter.descriptor.kind,
        hex_lattice_contract::ParameterKind::Float { .. }
    );
    let presentation = if numeric {
        ControlPresentation::InlineValue
    } else {
        match parameter.descriptor.kind {
            hex_lattice_contract::ParameterKind::Bool => ControlPresentation::CompactButton,
            _ => ControlPresentation::CompactSelector,
        }
    };
    let control = parameter_control_with_presentation(
        view,
        cx,
        device,
        identity,
        parameter,
        presentation,
        ControlText {
            label: Some(label),
            codec: None,
        },
    );
    let row = if numeric {
        let width = if label == "out" { 58.0 } else { 104.0 };
        let mut caption = div()
            .w(px(if label == "out" { 18.0 } else { 32.0 }))
            .flex_shrink_0()
            .text_size(px(8.0))
            .child(theme::text(label));
        if let Some(ParameterControl::Float {
            entity, binding, ..
        }) = view.device_panel.controls.get(&ParameterKey {
            device,
            parameter: id,
        }) {
            entity.update(cx, |control, cx| {
                let _ = control.set_inline_value_width(width, cx);
            });
            if matches!(label, "freq" | "gain" | "q") && parameter.enabled && binding.pad.is_none()
            {
                use gpui::Focusable as _;
                caption = bindings::parameter_pointer_target(
                    caption.h(px(16.)).flex().items_center().cursor_pointer(),
                    *binding,
                    view.state.as_ref().map_or(0, |state| state.revision),
                    true,
                    Some(entity.focus_handle(cx)),
                    cx,
                );
            }
        }
        let control = control.w(px(width)).flex_shrink_0();
        div()
            .flex()
            .items_center()
            .h(px(16.0))
            .w(px(if label == "out" { 78.0 } else { 140.0 }))
            .gap(px(2.0))
            .child(caption)
            .child(control)
    } else {
        let width = if label == "mode" {
            72.0
        } else if label == "shape" {
            120.0
        } else if label == "on" {
            14.0
        } else {
            140.0
        };
        if label == "slope" {
            let control = control.w(px(104.0));
            div()
                .w(px(width))
                .h(px(14.0))
                .flex()
                .items_center()
                .gap(px(2.0))
                .child(
                    div()
                        .w(px(32.0))
                        .text_size(px(8.0))
                        .child(theme::text(label)),
                )
                .child(control)
        } else {
            control.w(px(width)).h(px(14.0))
        }
    };
    row.id(ElementId::Name(
        format!("eq-control-{}-{}", device.value(), id.value()).into(),
    ))
    .debug_selector(move || format!("eq-control-{}-{}", device.value(), id.value()))
    .flex_shrink_0()
}

#[cfg(test)]
mod node_policy_tests {
    use super::*;

    #[test]
    fn eq_node_policies_preserve_audition_selectability_and_gate_edits_during_creation() {
        let nodes = vec![
            hex_widgets::ResponseGraphNode {
                id: 1,
                position: [0.3, 0.5],
                enabled: true,
                selected: true,
                accent: None,
            },
            hex_widgets::ResponseGraphNode {
                id: 2,
                position: [0.7, 0.5],
                enabled: true,
                selected: false,
                accent: None,
            },
        ];
        let editable = node_policies(&nodes, true);
        assert_eq!(editable.len(), 2);
        assert!(editable.iter().all(|p| p.selectable && p.editable));
        assert!(editable.iter().all(|p| {
            p.x == hex_widgets::ResponseGraphAxisConstraint::full()
                && p.y == hex_widgets::ResponseGraphAxisConstraint::full()
        }));

        let creating = node_policies(&nodes, false);
        assert_eq!(creating.len(), 2);
        assert!(creating.iter().all(|p| p.selectable && !p.editable));
    }
}
