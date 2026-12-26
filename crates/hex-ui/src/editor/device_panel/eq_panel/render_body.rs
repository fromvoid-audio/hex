//! EQ panel header controls, response graph container, and band parameter body rendering.

use super::*;

// The shared EQ sidebar has 156 px inside its padding. Keep the band
// selector and the value fields on the same pair of column edges.
const LABEL_WIDTH: f32 = 40.0;
const VALUE_WIDTH: f32 = 114.0;

fn row() -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(2.))
        .w_full()
        .flex_shrink_0()
}

pub(super) fn text_segment_button(
    theme: impl theme::ThemeSource,
    id: String,
    label: &'static str,
    tooltip: &'static str,
    selected: bool,
) -> Stateful<Div> {
    button_details(
        hex_widgets::device_segment(
            theme::text(label),
            theme::device_segment_style(theme, selected),
        ),
        id,
        tooltip,
    )
    .h(px(15.))
    .line_height(px(10.))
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
            graph.set_center_fill(true, cx);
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
    let selected_band = displayed
        .nodes
        .iter()
        .enumerate()
        .find(|(_, node)| Some(node.id) == panel.selected && node.bank == panel.bank);
    let selected = selected_band.map(|(_, node)| node.id);
    let show_creation_hint =
        creation_idle && displayed.nodes.len() < eq::MAX_NODES && panel.creation.is_none();
    let grab_peak = panel.grab_peak;
    let show_input = panel.show_input;
    let armed = panel.armed;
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
        // The EQ axis can stop below the master spectrum's upper frequency.
        let x = |hz: u16| axes::x(f32::from(hz), sample_rate);
        let passbands = view
            .spectrum_monitor_band()
            .unwrap_or_default()
            .ranges()
            .map(|(low, high)| [low.map_or(0.0, x), high.map_or(1.0, x)])
            .collect();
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
            let _ = graph.set_listening_ranges(passbands, cx);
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
    let style = theme::device_style(active_theme, theme::DeviceStyleRole::Control);
    let global = row()
        .child(div().w(px(LABEL_WIDTH)).child(theme::text("mode")))
        .child(control(
            view,
            cx,
            device,
            identity,
            device_view,
            eq::MODE,
            "mode",
        ))
        .child(
            div()
                .ml_auto()
                .text_color(rgb(style.muted))
                .whitespace_nowrap()
                .child(theme::text(match displayed.nodes.len() {
                    1 => "1 band".to_owned(),
                    count => format!("{count} bands"),
                })),
        );

    let mut channels = row();
    for (index, (label, width)) in [
        ("stereo", 36.),
        ("left", 27.),
        ("right", 32.),
        ("mid", 25.),
        ("side", 28.),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = index as u8;
        channels = channels.child(
            text_segment_button(
                active_theme,
                format!("eq-bank-{}-{index}", device.value()),
                label,
                "choose which bands to view and edit",
                channel == bank,
            )
            .w(px(width))
            .on_click(cx.listener(move |view, _, _, cx| {
                if finalize_controls(view, cx)
                    && let Some(panel) = view.device_panel.eq_panels.get_mut(&device)
                {
                    if panel.bank != channel {
                        // Never leave an edit or removal target on a hidden band.
                        panel.selected = None;
                        panel.bank = channel;
                    }
                    panel.group.clear();
                }
                cx.notify();
            })),
        );
    }

    let analyzer = row()
        .child(spectrum::toggle(view, cx, device, owner, canonical.type_id()).w(px(54.)))
        .child(
            text_segment_button(
                active_theme,
                format!("eq-spectrum-input-{}", device.value()),
                "input",
                "overlay the input spectrum on the output",
                show_input,
            )
            .w(px(40.))
            .on_click(cx.listener(move |view, _, _, cx| {
                if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
                    panel.show_input = !panel.show_input;
                }
                cx.notify();
            })),
        )
        .child(
            text_segment_button(
                active_theme,
                format!("eq-grab-peak-{}", device.value()),
                "grab peak",
                "hover over the spectrum, then pull a highlighted peak down",
                grab_peak,
            )
            .w(px(58.))
            .on_click(cx.listener(move |view, _, _, cx| {
                if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
                    panel.grab_peak = !panel.grab_peak;
                }
                cx.notify();
            })),
        );
    let toolbar = div()
        .debug_selector(move || format!("eq-toolbar-{}", device.value()))
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(global)
        .child(channels)
        .child(analyzer);

    let listen = text_segment_button(
        active_theme,
        format!("eq-audition-{}", device.value()),
        "listen",
        "hold a band to audition its filter",
        armed,
    )
    .w(px(44.))
    .h(px(14.))
    .on_click(cx.listener(move |view, _, _, cx| {
        if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
            panel.armed = !panel.armed;
        }
        if let Some(audio) = view.audio.as_mut() {
            let _ = audio.control.audition_cancel();
        }
        cx.notify();
    }));
    let mut band = div()
        .flex()
        .flex_col()
        .gap(px(5.))
        .child(hex_widgets::device_divider(style).w_full().h(px(1.)));
    if let Some((index, node)) = selected_band {
        let id = node.id;
        let removed = if group.len() > 1 { group } else { vec![id] };
        let remove_label = if removed.len() > 1 {
            theme::text(format!("remove {}", removed.len()))
        } else {
            theme::text("remove")
        };
        let heading = row()
            .child(
                row()
                    .debug_selector(move || format!("eq-band-{}", device.value()))
                    .w(px(52.))
                    .gap(px(5.))
                    .child(hex_widgets::device_identity_marker(if node.enabled {
                        style.accent
                    } else {
                        style.muted
                    }))
                    .child(theme::text(format!("band {}", index + 1))),
            )
            .child(listen)
            .child(
                button_details(
                    hex_widgets::device_action(
                        remove_label,
                        theme::device_header_action_style(
                            active_theme,
                            false,
                            theme::DeviceActionRole::Normal,
                        ),
                    ),
                    format!("eq-remove-{}", device.value()),
                    "remove selected bands and their automation",
                )
                .w_auto()
                .ml_auto()
                .h(px(14.))
                .px(px(4.))
                .whitespace_nowrap()
                .on_click(cx.listener(move |view, _, _, cx| {
                    remove_nodes(view, cx, device, removed.clone());
                })),
            );
        band = band.child(heading);
        let mut parameter_control = |field, label| {
            let parameter = id.parameter(field).ok()?;
            Some(control(
                view,
                cx,
                device,
                identity,
                device_view,
                parameter,
                label,
            ))
        };
        band = band.child(
            row()
                .children(parameter_control(NodeParameter::Enabled, "on"))
                .children(parameter_control(NodeParameter::Kind, "shape")),
        );
        // Locate the band, adjust its width or resonance, then set the
        // amount. Keep the two common targets fixed across shape changes.
        let (frequency, q, amount) = match node.kind {
            eq::NodeKind::Bell => ("freq", "width q", Some((NodeParameter::Gain, "gain"))),
            eq::NodeKind::LowShelf | eq::NodeKind::HighShelf => {
                ("freq", "q", Some((NodeParameter::Gain, "gain")))
            }
            eq::NodeKind::LowCut | eq::NodeKind::HighCut => {
                ("cutoff", "res q", Some((NodeParameter::Slope, "slope")))
            }
            eq::NodeKind::Notch => ("freq", "width q", None),
        };
        band = band
            .children(parameter_control(NodeParameter::Frequency, frequency))
            .children(parameter_control(NodeParameter::Q, q));
        if let Some((field, label)) = amount {
            band = band.children(parameter_control(field, label));
        }
    } else {
        band = band
            .child(
                row()
                    .child(
                        div()
                            .w(px(52.))
                            .text_color(rgb(style.muted))
                            .child(theme::text("band –")),
                    )
                    .child(listen),
            )
            .child(
                div()
                    .debug_selector(move || format!("eq-hint-{}", device.value()))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .pt(px(12.))
                    .child(theme::text("double-click to add a band"))
                    .child(
                        div()
                            .text_color(rgb(style.muted))
                            .child(theme::text(shortcut!("drag the curve or ", cmd, "-drag"))),
                    ),
            );
    }

    // Keep the output separator anchored to the fixed footer, outside the
    // scrollable band controls that change height with the filter shape.
    let footer = row()
        .relative()
        .debug_selector(move || format!("eq-footer-{}", device.value()))
        .child(
            hex_widgets::device_divider(style)
                .absolute()
                .left_0()
                .top(px(-10.))
                .w_full()
                .h(px(1.)),
        )
        .child(control(
            view,
            cx,
            device,
            identity,
            device_view,
            eq::OUTPUT_GAIN,
            "output",
        ));
    let sidebar = crate::device_composition::eq_sidebar(
        format!("eq-sidebar-{}", device.value()),
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(toolbar)
            .child(band),
        footer,
    )
    .debug_selector(move || format!("eq-sidebar-{}", device.value()));
    let graph = view.device_overlay_slot_or_inline(entity);
    crate::device_composition::eq_graph_body(active_theme, graph, sidebar)
        .min_w(px(FRAME_WIDTH))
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
        let height = if id == eq::OUTPUT_GAIN { 14. } else { 16. };
        let mut caption = div()
            .w(px(LABEL_WIDTH))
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
                let _ = control.set_inline_value_width(VALUE_WIDTH, cx);
            });
            if id != eq::OUTPUT_GAIN && parameter.enabled && binding.pad.is_none() {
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
        let control = control.w(px(VALUE_WIDTH)).flex_shrink_0();
        row().h(px(height)).child(caption).child(control)
    } else if label == "slope" {
        row()
            .h(px(14.))
            .child(div().w(px(LABEL_WIDTH)).child(theme::text(label)))
            .child(control.w(px(VALUE_WIDTH)))
    } else {
        let width = match label {
            "mode" => 72.,
            "on" => LABEL_WIDTH,
            _ => VALUE_WIDTH,
        };
        control.w(px(width)).h(px(14.))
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
