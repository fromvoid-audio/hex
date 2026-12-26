//! One shared dB axis. The side columns follow the same three row centers.
pub(super) mod meters;

use super::{modulators::live_shape, numeric_display::NumericDisplayCodec as Codec, *};
use hex_devices::multiband_dynamics::parameter::*;
use hex_lattice_contract::ParameterId;

const ROW: f32 = 60.;
const LANE: f32 = 410.;
const GRAPH_TOP: f32 = 23.;
const BASELINE: f32 = 40.;
const LEFT: f32 = 72.;
const NAME: f32 = 66.;
const DIALS: f32 = 3. * hex_widgets::COMPACT_DIAL_WIDTH;
const RIGHT: f32 = 66.;
const GAP: f32 = hex_widgets::DEVICE_ROW_GUTTER;
pub(super) const FRAME_WIDTH: f32 = LEFT
    + NAME
    + LANE
    + DIALS
    + RIGHT
    + 2. * (hex_widgets::DEVICE_BODY_INSET + GAP + hex_widgets::DEVICE_FRAME_BORDER_WIDTH);

// The processor and meter use low-to-high order. Only the screen is reversed.
const SWITCHES: [[ParameterId; 3]; 3] = [
    [LOW_ENABLED, LOW_SOLO, LOW_MUTE],
    [MID_ENABLED, MID_SOLO, MID_MUTE],
    [HIGH_ENABLED, HIGH_SOLO, HIGH_MUTE],
];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum BandState {
    #[default]
    Active,
    Bypassed,
    Muted,
    Excluded,
}

impl BandState {
    fn label(self) -> Option<&'static str> {
        match self {
            Self::Active => None,
            Self::Bypassed => Some("bypass"),
            Self::Muted => Some("muted"),
            Self::Excluded => Some("other solo"),
        }
    }

    fn opacity(self) -> f32 {
        match self {
            Self::Active => 1.,
            Self::Bypassed => 0.5,
            Self::Muted | Self::Excluded => 0.31,
        }
    }
}

fn band_states(
    view: &mut EditorView,
    device: DeviceId,
    metadata: &NativeDeviceView,
) -> [BandState; 3] {
    let switches = SWITCHES.map(|ids| {
        ids.map(|parameter| {
            metadata
                .parameters
                .iter()
                .find(|p| p.descriptor.id == parameter)
                .is_some_and(|p| {
                    effective_parameter_value(view, ParameterKey { device, parameter }, p.value)
                        == ParameterValue::Bool(true)
                })
        })
    });
    let soloing = switches.iter().any(|flags| flags[1]);
    switches.map(|[enabled, solo, mute]| {
        if mute {
            BandState::Muted
        } else if soloing && !solo {
            BandState::Excluded
        } else if !enabled {
            BandState::Bypassed
        } else {
            BandState::Active
        }
    })
}

fn position(db: f32) -> f32 {
    (1. + db / 80.).clamp(0., 1.)
}

// Share the gap at the midpoint. Even two coincident thresholds have
// separate targets on the sides into which they can be pulled apart.
fn handles([lower, upper]: [f32; 2]) -> [(f32, f32); 2] {
    let mid = (lower + upper) * 0.5;
    [
        ((lower - 8.).max(0.), (lower + 8.).min(mid)),
        ((upper - 8.).max(mid), (upper + 8.).min(LANE)),
    ]
}

#[test]
fn either_threshold_can_be_grabbed_when_the_edges_touch() {
    for edge in [LANE * 0.25, LANE * 0.5, LANE * 0.925] {
        let [(left, lower_end), (upper_start, right)] = handles([edge, edge]);
        assert!(lower_end <= upper_start, "overlap at {edge}");
        assert!(left <= edge - 5. && right >= edge + 5.);
    }
}

fn column(width: f32) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w(px(width))
        .h(px(3. * ROW))
}

fn cell() -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .h(px(ROW))
        .flex_shrink_0()
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    metadata: &NativeDeviceView,
) -> Stateful<Div> {
    use ControlPresentation::{
        CompactButton, CompactDial, CompactSelector, GraphValue, InlineValue,
    };
    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Display);
    let group = theme::device_style(active, theme::DeviceStyleRole::ControlGroup);
    let group_cell = |width| {
        hex_widgets::device_dense_section(group, hex_widgets::DeviceSectionSurface::Rail)
            .w(px(width))
            .h(px(ROW - GAP))
            .my(px(GAP * 0.5))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
    };
    let side = |width, controls: Div| {
        crate::device_composition::dense_rail(active, controls)
            .w(px(width))
            .h(px(3. * ROW + 2.))
            .flex_shrink_0()
    };
    let states = band_states(view, device, metadata);
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: metadata.type_id,
    };
    let mut left = column(LEFT);
    let mut names = column(NAME);
    let mut lanes = column(LANE).relative().overflow_hidden();
    let mut dials = column(DIALS);
    let mut right = column(RIGHT);
    for (band, name, first, split, caption, global, title) in [
        (
            2,
            "high",
            HIGH_ABOVE_THRESH,
            FREQ_HIGH,
            "hi split",
            AMOUNT,
            "amount",
        ),
        (
            1,
            "mid",
            MID_ABOVE_THRESH,
            DETECTOR,
            "detector",
            TIME,
            "time ×",
        ),
        (
            0,
            "low",
            LOW_ABOVE_THRESH,
            FREQ_LOW,
            "lo split",
            OUTPUT_GAIN,
            "out",
        ),
    ] {
        // Each band's seven consecutive descriptors share the saved order.
        let id = |offset: u32| ParameterId::from_static(first.value() + offset);
        let mut control = |parameter, label, presentation, codec| {
            metadata
                .parameters
                .iter()
                .find(|p| p.descriptor.id == parameter)
                .map(|p| {
                    parameter_control_with_presentation(
                        view,
                        cx,
                        device,
                        identity,
                        p,
                        presentation,
                        ControlText {
                            label: Some(label),
                            codec,
                        },
                    )
                })
                .unwrap_or_else(|| div().child(theme::text("unavailable")))
        };
        let split_control = if split == DETECTOR {
            control(split, caption, CompactSelector, None)
        } else {
            control(split, caption, InlineValue, Some(Codec::Hertz))
        };
        left = left.child(
            cell()
                .flex_col()
                .gap(px(4.))
                .text_size(px(10.))
                .text_color(rgb(style.muted))
                .child(theme::text(caption))
                .child(split_control),
        );
        let buttons = SWITCHES[band]
            .into_iter()
            .zip([("on", "dynamics and gain"), ("s", "solo"), ("m", "mute")])
            .map(|(parameter, (label, action))| {
                control(parameter, label, CompactButton, None)
                    .id(("multiband-switch", u64::from(parameter.value())))
                    .tooltip(move |_, cx| {
                        cx.new(|_| crate::editor::transport::MiniTooltip {
                            kind: crate::tooltips::Kind::Identification,
                            description: theme::text(format!("{name} band {action}")),
                        })
                        .into()
                    })
            });
        names = names.child(
            group_cell(NAME)
                .flex_col()
                .gap(px(4.))
                .text_size(px(12.))
                .line_height(px(14.))
                .text_color(rgb(group.text))
                .child(theme::text(name))
                .child(div().flex().gap(px(GAP)).children(buttons)),
        );
        dials = dials.child(
            group_cell(DIALS)
                .child(control(id(4), "attack", CompactDial, None))
                .child(control(id(5), "release", CompactDial, None))
                .child(control(id(6), "gain", CompactDial, None)),
        );
        right = right.child(cell().child(control(
            global,
            title,
            CompactDial,
            (global == AMOUNT).then_some(Codec::Percent),
        )));
        let pair = |a: Div, b: Div| div().flex().gap(px(2.)).child(a).child(b);
        let below = pair(
            control(id(2), "below threshold", GraphValue, Some(Codec::Number)),
            control(id(3), "below ratio", GraphValue, Some(Codec::Ratio)),
        );
        let above = pair(
            control(id(0), "above threshold", GraphValue, Some(Codec::Number)),
            control(id(1), "above ratio", GraphValue, Some(Codec::Ratio)),
        );
        let mut value = |parameter| {
            let p = metadata
                .parameters
                .iter()
                .find(|p| p.descriptor.id == parameter)?;
            match effective_parameter_value(view, ParameterKey { device, parameter }, p.value) {
                ParameterValue::Float(v) => Some(v),
                _ => None,
            }
        };
        let upper = value(id(0)).unwrap_or(0.);
        let lower = value(id(2)).unwrap_or(-80.).min(upper);
        let ratios = [value(id(3)).unwrap_or(1.), value(id(1)).unwrap_or(1.)];
        let live = live_shape::placed(
            view,
            cx,
            live_shape::Subject::effect(device, &metadata.parameters),
            div().absolute().inset_0().top(px(GRAPH_TOP)),
            move |state| {
                let read = |offset: u32| {
                    live_shape::float(
                        state,
                        NativeDeviceClass::Effect,
                        ParameterId::from_static(first.value() + offset),
                    )
                };
                let high = read(0)?;
                Some(live_shape::Shape::Marks(vec![
                    position(read(2)?.min(high)),
                    position(high),
                ]))
            },
        );
        let edges = [position(lower) * LANE, position(upper) * LANE];
        let mut lane = div()
            .relative()
            .flex_shrink_0()
            .w(px(LANE))
            .h(px(ROW))
            .overflow_hidden()
            .debug_selector(move || format!("multiband-lane-{}-{band}", device.value()))
            .child(plot(style, edges, ratios, states[band].opacity()))
            .children(live);
        if let Some(label) = states[band].label() {
            lane = lane.child(
                div()
                    .debug_selector(move || {
                        format!("multiband-state-{}-{band}-{label}", device.value())
                    })
                    .absolute()
                    .top(px(5.))
                    .left(px(LANE * 0.5 - 40.))
                    .w(px(80.))
                    .text_center()
                    .text_size(px(10.))
                    .line_height(px(14.))
                    .text_color(rgb(style.muted))
                    .child(theme::text(label)),
            );
        }
        let [(a, b), (c, d)] = handles(edges);
        for (start, end, parameter, hint, hint_x, threshold) in [
            (0., a, id(3), "↕ lift", 102., false),
            (a, b, id(2), "↔ below", 102., true),
            (c, d, id(0), "above ↔", LANE - 164., true),
            (d, LANE, id(1), "cut ↕", LANE - 164., false),
        ] {
            if end <= start {
                continue;
            }
            let Some(ParameterKind::Float { min, max, .. }) = metadata
                .parameters
                .iter()
                .find(|p| p.descriptor.id == parameter)
                .map(|p| p.descriptor.kind)
            else {
                continue;
            };
            let area = div()
                .absolute()
                .top(px(GRAPH_TOP))
                .left(px(start))
                .w(px(end - start))
                .bottom_0()
                .group("multiband-gesture")
                .child(
                    div()
                        .absolute()
                        .top(px(5. - GRAPH_TOP))
                        .left(px(hint_x - start))
                        .w(px(62.))
                        .text_center()
                        .text_size(px(10.))
                        .line_height(px(14.))
                        .text_color(rgb(style.accent))
                        .opacity(0.)
                        .group_hover("multiband-gesture", |s| s.opacity(1.))
                        .child(theme::text(hint)),
                );
            lane = lane.child(drag(
                view,
                device,
                parameter,
                area,
                threshold.then_some(LANE * (max - min) / 80.),
            ));
        }
        lane = lane
            .child(div().absolute().left(px(5.)).top(px(5.)).child(below))
            .child(div().absolute().right(px(5.)).top(px(5.)).child(above));
        lanes = lanes.child(lane);
    }
    crate::device_composition::body(active)
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
        .items_center()
        .gap_0()
        .child(side(LEFT, left).mr(px(GAP)))
        .child(names)
        .child(lanes.children(device_meter::band_view(view, device, states, cx)))
        .child(dials)
        .child(side(RIGHT, right).ml(px(GAP)))
}

fn plot(style: ControlStyle, edges: [f32; 2], ratios: [f32; 2], strength: f32) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let mut fill = |x, y, w, h, color: gpui::Rgba| {
                let rect = Bounds::new(
                    bounds.origin + gpui::point(px(x), px(y)),
                    gpui::size(px(w), px(h)),
                );
                window.paint_quad(gpui::fill(rect, color));
            };
            fill(0., GAP * 0.5, LANE, ROW - GAP, rgb(style.background));
            let accent = |opacity| {
                gpui::Hsla::from(rgb(style.accent))
                    .opacity(opacity * strength)
                    .into()
            };
            for (i, (start, width)) in [(0., edges[0]), (edges[1], LANE - edges[1])]
                .into_iter()
                .enumerate()
            {
                let opacity = if ratios[i] > 1. { 0.17 } else { 0.075 };
                fill(
                    start,
                    GRAPH_TOP,
                    width,
                    ROW - GRAPH_TOP - GAP * 0.5,
                    accent(opacity),
                );
                let edge = (edges[i] - 0.5).clamp(0., LANE - 1.);
                let foot = if i == 0 { edge - 6. } else { edge };
                fill(edge, GRAPH_TOP, 1., ROW - GRAPH_TOP - 4., accent(1.));
                fill(foot.clamp(0., LANE - 7.), ROW - 6., 7., 2., accent(1.));
            }
            fill(0., BASELINE, LANE, 1., rgb(style.rail));
        },
    )
    .absolute()
    .inset_0()
}

fn drag(
    view: &EditorView,
    device: DeviceId,
    parameter: ParameterId,
    area: Div,
    travel: Option<f32>,
) -> Div {
    let Some(ParameterControl::Float { entity, .. }) = view
        .device_panel
        .controls
        .get(&ParameterKey { device, parameter })
    else {
        return area;
    };
    let control = entity.clone();
    area.cursor(if travel.is_some() {
        gpui::CursorStyle::ResizeLeftRight
    } else {
        gpui::CursorStyle::ResizeUpDown
    })
    .on_mouse_down(MouseButton::Left, move |event, window, cx| {
        control.update(cx, |control, cx| {
            if let Some(width) = travel {
                control.horizontal_handle_mouse_down(px(width), event, window, cx);
            } else {
                control.control_mouse_down(event, window, cx);
            }
        });
    })
}
