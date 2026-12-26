//! Overdrive's pre-drive filter and six shared parameter controls.
use super::modulators::{self, live_shape};
use super::{
    ControlPresentation, ControlText, DeviceControlIdentity, EditorView, ParameterControl,
    ParameterKey, effect_preview, effective_parameter_value, finalize_controls_except_graph,
    numeric_display::NumericDisplayCodec, parameter_control_with_presentation,
};
use crate::{device_composition, theme};
use gpui::{
    Animation, AnimationExt, Context, Div, ElementId, Entity, Hsla, Stateful, Subscription, canvas,
    div, point, prelude::*, px, rgb,
};
use hex_devices::device_previews::OverdriveFilterResponse;
use hex_devices::device_view::{NativeDeviceClass, NativeDeviceView};
use hex_devices::overdrive::parameter::{BANDWIDTH, DRIVE, DRY_WET, DYNAMICS, FREQUENCY, TONE};
use hex_lattice_contract::{NativeDeviceState, ParameterId, ParameterValue};
use hex_project::DeviceId;
use hex_session::device_gesture::{GestureTarget, ParameterPairValue};
use hex_widgets::{
    ResponseGraph, ResponseGraphAxes, ResponseGraphEvent, ResponseGraphModel, ResponseGraphNode,
    ResponseGraphPhase, ResponseGraphReference,
};
use std::time::Duration;

pub(super) const FRAME_WIDTH: f32 = device_composition::OVERDRIVE_FRAME_WIDTH;
const PARAMETERS: [ParameterId; 2] = [FREQUENCY, BANDWIDTH];

const MIN_PLOT_HZ: f32 = 20.0;
const MAX_PLOT_HZ: f32 = 20_000.0;
const MIN_FREQ_HZ: f32 = 50.0;
const MAX_FREQ_HZ: f32 = 20_000.0;
const MIN_BW_OCT: f32 = 0.5;
const MAX_BW_OCT: f32 = 9.0;
const FIELD_WIDTH: f32 = 60.0;

pub(super) type PreviewCache = effect_preview::PreviewCache<OverdriveFilterResponse, 2, u32>;

pub(super) struct GraphControl {
    pub(super) entity: Entity<ResponseGraph>,
    _subscription: Subscription,
}

impl GraphControl {
    pub(super) fn entity_id(&self) -> gpui::EntityId {
        self.entity.entity_id()
    }

    pub(super) fn release_pointer_capture(&self, cx: &mut Context<EditorView>) {
        self.entity.update(cx, |graph, cx| graph.cancel(cx));
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(super) fn cached_curve(
    view: &EditorView,
    device: DeviceId,
) -> Option<&OverdriveFilterResponse> {
    view.device_panel
        .overdrive_previews
        .get(&device)?
        .ok_curve()
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(super) fn graph_for_test(view: &EditorView, device: DeviceId) -> Entity<ResponseGraph> {
    view.device_panel
        .overdrive_graphs
        .get(&device)
        .expect("overdrive graph")
        .entity
        .clone()
}

fn freq_to_x(hz: f32) -> f32 {
    let hz = hz.clamp(MIN_FREQ_HZ, MAX_FREQ_HZ);
    ((hz / MIN_PLOT_HZ).ln() / (MAX_PLOT_HZ / MIN_PLOT_HZ).ln()).clamp(0.0, 1.0)
}

fn x_to_freq(x: f32) -> f32 {
    (MIN_PLOT_HZ * (MAX_PLOT_HZ / MIN_PLOT_HZ).powf(x.clamp(0.0, 1.0)))
        .clamp(MIN_FREQ_HZ, MAX_FREQ_HZ)
}

fn bw_to_y(bw: f32) -> f32 {
    ((bw - MIN_BW_OCT) / (MAX_BW_OCT - MIN_BW_OCT)).clamp(0.0, 1.0)
}

fn y_to_bw(y: f32) -> f32 {
    (MIN_BW_OCT + y.clamp(0.0, 1.0) * (MAX_BW_OCT - MIN_BW_OCT)).clamp(MIN_BW_OCT, MAX_BW_OCT)
}

// The response is in dB on the left. The handle's height is width in octaves
// on the right, independent of the gain at the center frequency.
fn filter_axes() -> ResponseGraphAxes {
    ResponseGraphAxes {
        horizontal: vec![
            (0.0, "20".into()),
            (freq_to_x(100.0), "100".into()),
            (freq_to_x(1_000.0), "1k".into()),
            (freq_to_x(5_000.0), "5k".into()),
            (1.0, "20k".into()),
        ],
        vertical: vec![
            (1.0, "0 db".into()),
            (0.75, "-12".into()),
            (0.5, "-24".into()),
            (0.25, "-36".into()),
            (0.0, "-48".into()),
        ],
        // Leave one character of clearance for the handle at 20 kHz.
        right: vec![
            (1.0, " 9 oct".into()),
            (bw_to_y(7.0), " 7".into()),
            (bw_to_y(5.0), " 5".into()),
            (bw_to_y(3.0), " 3".into()),
            (0.0, " 0.5".into()),
        ],
    }
}

fn effective_float(
    view: &mut EditorView,
    device: DeviceId,
    device_view: &NativeDeviceView,
    id: ParameterId,
    fallback: f32,
) -> f32 {
    let canonical = device_view
        .parameters
        .iter()
        .find(|p| p.descriptor.id == id)
        .map(|p| p.value)
        .unwrap_or(ParameterValue::Float(fallback));
    match effective_parameter_value(
        view,
        ParameterKey {
            device,
            parameter: id,
        },
        canonical,
    ) {
        ParameterValue::Float(v) if v.is_finite() => v,
        _ => fallback,
    }
}

fn handle_graph_event(
    view: &mut EditorView,
    device: DeviceId,
    graph_id: gpui::EntityId,
    event: ResponseGraphEvent,
    cx: &mut Context<EditorView>,
) {
    if matches!(
        event.phase,
        ResponseGraphPhase::Select
            | ResponseGraphPhase::Remove
            | ResponseGraphPhase::Press
            | ResponseGraphPhase::Release
            | ResponseGraphPhase::ReleaseOutside
    ) {
        return;
    }
    if event.phase == ResponseGraphPhase::Begin {
        if !finalize_controls_except_graph(view, cx, graph_id) {
            return;
        }
        if view.device_panel.gesture.snapshot().is_some() {
            return;
        }
        let Some(canonical) = view
            .state
            .as_ref()
            .and_then(|state| state.project.device(device))
            .map(|dev| dev.state().clone())
        else {
            return;
        };
        let canon_freq = hex_engine::native_device_parameter(&canonical, FREQUENCY)
            .unwrap_or(ParameterValue::Float(1_250.0));
        let canon_bw = hex_engine::native_device_parameter(&canonical, BANDWIDTH)
            .unwrap_or(ParameterValue::Float(6.5));
        let freq = effective_parameter_value(
            view,
            ParameterKey {
                device,
                parameter: FREQUENCY,
            },
            canon_freq,
        );
        let bw = effective_parameter_value(
            view,
            ParameterKey {
                device,
                parameter: BANDWIDTH,
            },
            canon_bw,
        );
        let pair = ParameterPairValue {
            first: freq,
            second: bw,
        };
        if let Err(error) = view.begin_device_pair_gesture(device, FREQUENCY, BANDWIDTH, pair) {
            view.device_panel.message = Some(error.to_owned());
            return;
        }
        view.device_panel.pending_values.insert(
            ParameterKey {
                device,
                parameter: FREQUENCY,
            },
            pair.first,
        );
        view.device_panel.pending_values.insert(
            ParameterKey {
                device,
                parameter: BANDWIDTH,
            },
            pair.second,
        );
        cx.notify();
        return;
    }
    let Some(snapshot) = view.device_panel.gesture.snapshot() else {
        return;
    };
    let GestureTarget::DeviceParameterPair {
        device: target_device,
        first,
        second,
    } = snapshot.target
    else {
        return;
    };
    if target_device != device
        || first != FREQUENCY
        || second != BANDWIDTH
        || view.device_panel.gesture.has_pending_terminal()
    {
        return;
    }
    if event.phase == ResponseGraphPhase::Cancel {
        view.device_panel.pending_values.remove(&ParameterKey {
            device,
            parameter: FREQUENCY,
        });
        view.device_panel.pending_values.remove(&ParameterKey {
            device,
            parameter: BANDWIDTH,
        });
        let _ = view.cancel_device_gesture();
        cx.notify();
        return;
    }
    let pair = ParameterPairValue {
        first: ParameterValue::Float(x_to_freq(event.position[0])),
        second: ParameterValue::Float(y_to_bw(event.position[1])),
    };
    view.device_panel.pending_values.insert(
        ParameterKey {
            device,
            parameter: FREQUENCY,
        },
        pair.first,
    );
    view.device_panel.pending_values.insert(
        ParameterKey {
            device,
            parameter: BANDWIDTH,
        },
        pair.second,
    );
    let result = match event.phase {
        ResponseGraphPhase::Change => view.change_device_pair_gesture(pair),
        ResponseGraphPhase::Commit => view.finish_device_pair_gesture(pair),
        _ => return,
    };
    if let Err(error) = result {
        view.device_panel.message = Some(error.to_owned());
    }
    cx.notify();
}

fn preview(
    view: &mut EditorView,
    device: DeviceId,
    state: &NativeDeviceState,
    device_view: &NativeDeviceView,
) -> Result<OverdriveFilterResponse, String> {
    let sample_rate = view
        .state
        .as_ref()
        .map_or(48_000, |s| s.project.sample_rate());
    effect_preview::resolve(
        view,
        effect_preview::PreviewQuery {
            device,
            state,
            device_view,
            parameters: PARAMETERS,
            missing_error: "missing overdrive parameter",
            extra: sample_rate,
        },
        |view| &mut view.device_panel.overdrive_previews,
        |draft| {
            hex_devices::device_previews::native_overdrive_filter_response(draft, sample_rate)
                .map_err(|error| error.to_string())
        },
    )
}

// Paint in the graph's plot coordinates so the tint follows the actual filter,
// including live modulation. The graph still owns the handles and all input.
fn passband(
    graph: Entity<ResponseGraph>,
    response: OverdriveFilterResponse,
    accent: u32,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |_, _, window, cx| {
            let graph = graph.read(cx);
            let Some(plot) = graph.plot_bounds() else {
                return;
            };
            let (points, color) = graph
                .live()
                .map_or((response.points.as_slice(), accent), |live| {
                    (live.primary.as_slice(), live.color)
                });
            let mut fill = gpui::PathBuilder::fill();
            fill.move_to(plot.bottom_left());
            for &[x, y] in points {
                fill.line_to(point(
                    plot.left() + plot.size.width * x,
                    plot.bottom() - plot.size.height * y,
                ));
            }
            fill.line_to(plot.bottom_right());
            fill.close();
            if let Ok(path) = fill.build() {
                let ink = Hsla::from(rgb(color));
                window.paint_path(
                    path,
                    gpui::linear_gradient(
                        180.0,
                        gpui::linear_color_stop(ink.opacity(0.24), 0.0),
                        gpui::linear_color_stop(ink.opacity(0.025), 1.0),
                    ),
                );
            }
        },
    )
    .absolute()
    .inset_0()
}

fn grab_ring(device: DeviceId, graph: Entity<ResponseGraph>, color: u32) -> impl IntoElement {
    div()
        .absolute()
        .inset_0()
        .debug_selector(move || format!("overdrive-grab-{}", device.value()))
        .with_animation(
            ("overdrive-grab", device.value()),
            Animation::new(Duration::from_millis(150)).with_easing(gpui::ease_out_quint()),
            move |layer, progress| {
                let graph = graph.clone();
                layer.child(
                    canvas(
                        |_, _, _| (),
                        move |_, _, window, cx| {
                            let graph = graph.read(cx);
                            let (Some(plot), Some([x, y])) =
                                (graph.plot_bounds(), graph.node_position(1))
                            else {
                                return;
                            };
                            let center = point(
                                plot.left() + plot.size.width * x,
                                plot.bottom() - plot.size.height * y,
                            );
                            let radius = px(4.5 + 2.0 * progress);
                            let ink = Hsla::from(rgb(color));
                            window.paint_quad(gpui::quad(
                                gpui::Bounds::centered_at(
                                    center,
                                    gpui::size(radius * 2.0, radius * 2.0),
                                ),
                                radius,
                                ink.opacity(0.12),
                                px(1.0),
                                ink.opacity(0.85 - 0.35 * progress),
                                Default::default(),
                            ));
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            },
        )
}

fn graph_entity(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    owner: hex_engine::ProcessorChainOwner,
    response: Result<OverdriveFilterResponse, String>,
    device_view: &NativeDeviceView,
) -> Div {
    let style = theme::device_style(&*cx, theme::DeviceStyleRole::Display);
    let mut container = div()
        .debug_selector(move || format!("overdrive-filter-{}", device.value()))
        .w_full()
        .h_full()
        .flex()
        .flex_1()
        .min_h_0();
    let Ok(response) = response else {
        return container.child(theme::text("preview unavailable"));
    };
    let freq = effective_float(view, device, device_view, FREQUENCY, 1_250.0);
    let bw = effective_float(view, device, device_view, BANDWIDTH, 6.5);
    let [x, y] = [freq_to_x(freq), bw_to_y(bw)];
    let points: Vec<[f32; 2]> = response.points.to_vec();
    let model = ResponseGraphModel {
        primary: points.clone(),
        secondary: points,
        analyzer: None,
        input_analyzer: None,
        analyzer_peak: None,
        nodes: vec![ResponseGraphNode {
            accent: Some(style.text),
            id: 1,
            position: [x, y],
            enabled: true,
            selected: true,
        }],
    };
    let generation = view.project_generation;
    let entity = view
        .device_panel
        .overdrive_graphs
        .entry(device)
        .or_insert_with(|| {
            let entity = cx.new(|graph_cx| {
                let mut graph = ResponseGraph::new(
                    graph_cx,
                    format!("overdrive-xy-graph-{}", device.value()),
                    style,
                );
                graph.set_editable(true, graph_cx);
                graph.set_tab_navigation(true, graph_cx);
                let _ = graph.set_axes(Some(filter_axes()), graph_cx);
                graph
            });
            let subscription = cx.subscribe(
                &entity,
                move |view, graph, event: &ResponseGraphEvent, cx| {
                    if view.project_generation == generation {
                        handle_graph_event(view, device, graph.entity_id(), *event, cx);
                    }
                },
            );
            GraphControl {
                entity,
                _subscription: subscription,
            }
        })
        .entity
        .clone();
    let mapped = modulators::affected_parameters(view, device)
        .iter()
        .any(|id| PARAMETERS.contains(id));
    let dragging = entity.update(cx, |graph, cx| {
        let _ = graph.set_model(model, style, cx);
        graph.set_highlighted_nodes(
            if mapped { vec![1] } else { Vec::new() },
            modulators::affected_color(&*cx),
            cx,
        );
        let dragging = graph.is_dragging();
        let _ = graph.set_references(
            vec![ResponseGraphReference {
                points: [[x, 0.0], [x, y], [1.0, y]].into(),
                color: style.text,
                opacity: if dragging { 0.85 } else { 0.42 },
            }],
            cx,
        );
        dragging
    });
    let rate = view
        .state
        .as_ref()
        .map_or(48_000, |state| state.project.sample_rate());
    super::effect_spectrum::response(
        view,
        cx,
        hex_engine::PostNodeIdentity::new(owner, device.value(), device_view.type_id),
        MAX_PLOT_HZ,
        &entity,
    );
    let follower = live_shape::follow_graph(
        view,
        cx,
        live_shape::Subject::effect(device, &device_view.parameters),
        &entity,
        move |state| {
            let response =
                hex_devices::device_previews::native_overdrive_filter_response(state, rate).ok()?;
            let value = |id| live_shape::float(state, NativeDeviceClass::Effect, id);
            let node = [freq_to_x(value(FREQUENCY)?), bw_to_y(value(BANDWIDTH)?)];
            Some((response.points.to_vec(), vec![(1, node)]))
        },
    );
    container = container
        .relative()
        .child(entity.clone())
        .child(passband(entity.clone(), response, style.accent))
        .when(dragging, |layer| {
            layer.child(grab_ring(device, entity, style.text))
        })
        .children(follower);
    container
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    state: &NativeDeviceState,
    device_view: &NativeDeviceView,
    owner: hex_engine::ProcessorChainOwner,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let response = preview(view, device, state, device_view);
    let graph = div()
        .flex()
        .flex_col()
        .size_full()
        .child(super::effect_spectrum::legend(active_theme))
        .child(graph_entity(view, cx, device, owner, response, device_view));
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: device_view.type_id,
    };
    let style = theme::device_style(active_theme, theme::DeviceStyleRole::Control);
    let mut field = |id, label: &'static str| {
        let Some(parameter) = device_view
            .parameters
            .iter()
            .find(|p| p.descriptor.id == id)
        else {
            return div().child(theme::text("unsupported"));
        };
        let (presentation, codec) = match id {
            FREQUENCY => (
                ControlPresentation::InlineValue,
                Some(NumericDisplayCodec::Hertz),
            ),
            // Use the descriptor's octave unit for both display and text entry.
            BANDWIDTH => (ControlPresentation::InlineValue, None),
            _ => (
                ControlPresentation::FilledSlider,
                Some(NumericDisplayCodec::Percent),
            ),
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
                codec,
            },
        );
        if presentation == ControlPresentation::InlineValue
            && let Some(ParameterControl::Float { entity, .. }) =
                view.device_panel.controls.get(&ParameterKey {
                    device,
                    parameter: id,
                })
        {
            entity.update(cx, |control, cx| {
                let _ = control.set_inline_value_width(FIELD_WIDTH, cx);
            });
        }
        div()
            .flex()
            .items_center()
            .justify_between()
            .text_size(px(9.0))
            .text_color(rgb(style.muted))
            .child(theme::text(label))
            .child(control.w(px(FIELD_WIDTH)).flex_shrink_0())
    };
    let row = |left: Div, right: Div| {
        div()
            .flex()
            .w_full()
            .items_center()
            .gap(px(8.0))
            .child(left.w(px(106.0)).flex_shrink_0())
            .child(right.flex_1())
    };
    let controls = device_composition::control_row(active_theme)
        .flex_col()
        .flex_shrink_0()
        .py(px(3.0))
        .gap(px(2.0))
        .child(row(field(FREQUENCY, "freq"), field(BANDWIDTH, "width")))
        .child(row(field(DRIVE, "drive"), field(TONE, "tone")))
        .child(row(field(DYNAMICS, "dynamics"), field(DRY_WET, "mix")));
    device_composition::body(active_theme)
        .flex_col()
        .py(px(3.0))
        .gap(px(3.0))
        .child(device_composition::plot(active_theme, graph))
        .child(controls)
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
}
