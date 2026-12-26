//! The audible, modulated shape of a device display, drawn over the shape of
//! the user's own settings. A display supplies one function from device state to
//! shape. Only this small view repaints while the modulated shape changes.
use super::*;
use gpui::AnyView;
use hex_widgets::{ResponseGraph, ResponseGraphLive, ResponseGraphLiveNode};

/// One corner in dial radii and the fraction of this outline to reveal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::editor::device_panel) struct Diamond {
    pub corner: [f32; 2],
    pub visibility: f32,
}

/// Coordinates run from 0 to 1, with y upward, in the display's own area.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::editor::device_panel) enum Shape {
    Curve {
        points: Vec<[f32; 2]>,
        node: Option<[f32; 2]>,
    },
    /// Horizontal lines. A line that is not away from its setting is not drawn.
    Levels(Vec<f32>),
    /// Vertical lines, drawn like levels. A line outside the display is hidden.
    Marks(Vec<f32>),
    Diamonds(Vec<Diamond>),
}

impl Shape {
    pub(in crate::editor::device_panel) fn curve(points: impl Into<Vec<[f32; 2]>>) -> Self {
        Self::Curve {
            points: points.into(),
            node: None,
        }
    }

    fn valid(&self) -> bool {
        match self {
            Self::Curve { points, node } => {
                points.iter().chain(node).flatten().all(|v| v.is_finite())
            }
            Self::Diamonds(diamonds) => diamonds.iter().all(|d| {
                d.corner.iter().all(|v| v.is_finite()) && (0.0..=1.0).contains(&d.visibility)
            }),
            Self::Levels(values) | Self::Marks(values) => values.iter().all(|v| v.is_finite()),
        }
    }

    fn paint(&self, own: &Self, bounds: gpui::Bounds<Pixels>, color: u32, window: &mut Window) {
        let at = |[x, y]: [f32; 2]| {
            gpui::point(
                bounds.left() + bounds.size.width * x,
                bounds.bottom() - bounds.size.height * y,
            )
        };
        let mut path = gpui::PathBuilder::stroke(px(1.5));
        match self {
            Self::Curve { points, node } => {
                for (index, &point) in points.iter().enumerate() {
                    if index == 0 {
                        path.move_to(at(point));
                    } else {
                        path.line_to(at(point));
                    }
                }
                if let Some(node) = node {
                    let size = gpui::size(px(6.0), px(6.0));
                    window.paint_quad(
                        gpui::fill(gpui::Bounds::centered_at(at(*node), size), rgb(color))
                            .corner_radii(px(3.0)),
                    );
                }
            }
            Self::Levels(lines) | Self::Marks(lines) => {
                let own = match own {
                    Self::Levels(own) | Self::Marks(own) => own.as_slice(),
                    _ => &[],
                };
                for (index, &line) in lines.iter().enumerate() {
                    if own.get(index) == Some(&line) || !(0.0..=1.0).contains(&line) {
                        continue;
                    }
                    let [from, to] = if matches!(self, Self::Levels(_)) {
                        [[0.0, line], [1.0, line]]
                    } else {
                        [[line, 0.0], [line, 1.0]]
                    };
                    path.move_to(at(from));
                    path.line_to(at(to));
                }
            }
            Self::Diamonds(diamonds) => return paint_diamonds(diamonds, bounds, color, window),
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, rgb(color));
        }
    }
}

/// Keep the setting and live overlay on the same axis, clear of the dial rail.
/// Batch equal strokes by depth. Only the innermost visible outline can be
/// partially revealed, so a frame needs at most one extra stroke for its fade.
pub(in crate::editor::device_panel) fn paint_diamonds(
    diamonds: &[Diamond],
    bounds: gpui::Bounds<Pixels>,
    color: u32,
    window: &mut Window,
) {
    let extent = f32::from(bounds.size.width.min(bounds.size.height)) * 0.5 - 10.;
    if !extent.is_finite() || extent <= 0. {
        return;
    }
    let center = bounds.center();
    for (layer, group) in diamonds.chunks(3).enumerate() {
        let width = if layer == 3 { 1.25 } else { 1. };
        for batch in group.chunk_by(|a, b| a.visibility == b.visibility) {
            let opacity = batch[0].visibility * (0.46 + 0.18 * layer as f32);
            if opacity == 0. {
                continue;
            }
            let mut path = gpui::PathBuilder::stroke(px(width));
            for diamond in batch {
                let [x, y] = diamond.corner;
                let x = px(x * extent);
                let y = px(y * extent);
                path.move_to(center + gpui::point(x, y));
                path.line_to(center + gpui::point(-y, x));
                path.line_to(center + gpui::point(-x, -y));
                path.line_to(center + gpui::point(y, -x));
                path.close();
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, gpui::Hsla::from(rgb(color)).opacity(opacity));
            }
        }
    }
}

/// One labeled channel in a stacked stereo plot. The second voice or
/// reference and live modulation share the plot's inset and axes.
pub(in crate::editor::device_panel) fn channel_plot(
    active: theme::ActiveTheme,
    right: bool,
    grid: hex_widgets::CurvePlotGrid,
    points: [[f32; 2]; 129],
    reference: Option<[[f32; 2]; 129]>,
    live: impl IntoIterator<Item = Div>,
) -> Option<Div> {
    let mut style = theme::device_style(active, theme::DeviceStyleRole::Display);
    if right {
        style.accent = active.color(theme::PaletteRole::WarmAccent);
    }
    let plot = hex_widgets::curve_plot(points, style, grid)?;
    let guide = reference.map(|points| {
        let curve = Shape::curve(points);
        div().absolute().inset(px(1.)).opacity(0.65).child(
            gpui::canvas(
                |_, _, _| (),
                move |bounds, _, window, _| curve.paint(&curve, bounds, style.accent, window),
            )
            .size_full(),
        )
    });
    let lane = div()
        .relative()
        .flex_1()
        .min_w_0()
        .h_full()
        .child(plot)
        .children(guide)
        .children(live);
    Some(
        div()
            .flex()
            .flex_1()
            .w_full()
            .min_h_0()
            .items_center()
            .child(
                div()
                    .w(px(12.))
                    .flex_shrink_0()
                    .text_size(px(10.))
                    .text_color(rgb(style.accent))
                    .child(theme::text(if right { "r" } else { "l" })),
            )
            .child(lane),
    )
}

/// The device behind a display, with the parameters its panel is drawing. A
/// panel takes them out of the view while it renders.
#[derive(Clone, Copy)]
pub(in crate::editor::device_panel) struct Subject<'a> {
    device: DeviceId,
    class: NativeDeviceClass,
    parameters: &'a [NativeDeviceParameterView],
}

impl<'a> Subject<'a> {
    pub(in crate::editor::device_panel) fn effect(
        device: DeviceId,
        parameters: &'a [NativeDeviceParameterView],
    ) -> Self {
        Self {
            device,
            class: NativeDeviceClass::Effect,
            parameters,
        }
    }

    pub(in crate::editor::device_panel) fn instrument(
        device: DeviceId,
        parameters: &'a [NativeDeviceParameterView],
    ) -> Self {
        Self {
            device,
            class: NativeDeviceClass::Instrument,
            parameters,
        }
    }

    pub(in crate::editor::device_panel) fn device(self) -> DeviceId {
        self.device
    }

    /// The state a panel draws: the user's settings with automation and any
    /// drag in progress, without modulation.
    pub(in crate::editor::device_panel) fn displayed(
        self,
        view: &mut EditorView,
    ) -> Option<NativeDeviceState> {
        let authored = view.state.as_ref()?.project.device(self.device)?.state();
        let mut state = match self.class {
            NativeDeviceClass::Effect => {
                hex_devices::device_previews::effect_preview_state(authored).ok()?
            }
            _ => authored.clone(),
        };
        for row in self.parameters {
            let parameter = row.descriptor.id;
            let key = ParameterKey {
                device: self.device,
                parameter,
            };
            let shown = effective_parameter_value(view, key, row.value);
            if shown != row.value {
                state = hex_engine::patch_native_device_parameter_for_class(
                    self.class, &state, parameter, shown,
                )
                .ok()?;
            }
        }
        Some(state)
    }

    fn modulated(self, view: &EditorView) -> bool {
        view.state
            .as_ref()
            .and_then(|state| state.project.device(self.device))
            .is_some_and(|device| !device.modulation().is_empty())
            || !external_routes(view, |destination| {
                matches!(
                    destination,
                    ModulationDestination::PeerDevice { device, .. } if *device == self.device
                )
            })
            .is_empty()
    }
}

pub(in crate::editor::device_panel) fn float(
    state: &NativeDeviceState,
    class: NativeDeviceClass,
    parameter: ParameterId,
) -> Option<f32> {
    match hex_engine::native_device_parameter_for_class(class, state, parameter).ok()? {
        ParameterValue::Float(value) => value.is_finite().then_some(value),
        ParameterValue::Choice(value) => Some(value as f32),
        ParameterValue::Bool(value) => Some(f32::from(u8::from(value))),
    }
}

/// What a display draws from a state, read again with live modulation added.
struct Follow<T, F> {
    device: DeviceId,
    class: NativeDeviceClass,
    displayed: NativeDeviceState,
    own: T,
    read: F,
}

impl<T: PartialEq, F: Fn(&NativeDeviceState) -> Option<T>> Follow<T, F> {
    /// `None` when nothing modulates the device or its state cannot be drawn.
    fn new(view: &mut EditorView, subject: Subject<'_>, read: F) -> Option<Self> {
        if !subject.modulated(view) {
            return None;
        }
        let displayed = subject.displayed(view)?;
        Some(Self {
            device: subject.device,
            class: subject.class,
            own: read(&displayed)?,
            displayed,
            read,
        })
    }

    /// The modulated picture and its color, while it differs from the user's.
    fn sample(
        &self,
        view: &EditorView,
        parameters: Option<&[NativeDeviceParameterView]>,
        cx: &gpui::App,
    ) -> Option<(T, u32)> {
        let theme = theme::ActiveTheme::get(cx);
        let modulated = match parameters {
            Some(parameters) => live::modulated_state_with(
                view,
                self.device,
                self.class,
                parameters,
                &self.displayed,
                theme,
            ),
            None => live::modulated_state(view, self.device, self.class, &self.displayed, theme),
        }?;
        let next = (self.read)(&modulated.state)?;
        (next != self.own).then(|| Some((next, modulated.first_color()?)))?
    }
}

struct LiveShape {
    own: Shape,
    /// The modulated shape and its modulator's color, while it differs from `own`.
    live: Option<(Shape, u32)>,
    _tick: Subscription,
}

impl Render for LiveShape {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let area = div().size_full();
        let Some((shape, color)) = self.live.clone() else {
            return area;
        };
        let own = self.own.clone();
        area.debug_selector(|| "modulation-live-shape".into())
            .child(
                gpui::canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| shape.paint(&own, bounds, color, window),
                )
                .size_full(),
            )
    }
}

fn live_shape(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    subject: Subject<'_>,
    shape: impl Fn(&NativeDeviceState) -> Option<Shape> + 'static,
) -> Option<Entity<LiveShape>> {
    let follow = Follow::new(view, subject, move |state: &NativeDeviceState| {
        shape(state).filter(Shape::valid)
    })?;
    let editor = cx.entity();
    let live = follow.sample(view, Some(subject.parameters), cx);
    #[cfg(all(test, feature = "ui-test-support"))]
    let (device, own) = (subject.device, follow.own.clone());
    #[cfg(all(test, feature = "ui-test-support"))]
    tests::record(device, &own, live.as_ref());
    Some(cx.new(|cx: &mut Context<LiveShape>| LiveShape {
        own: follow.own.clone(),
        live,
        _tick: cx.subscribe(&editor, move |this, editor, _: &live::Tick, cx| {
            let next = follow.sample(editor.read(cx), None, cx);
            if this.live != next {
                #[cfg(all(test, feature = "ui-test-support"))]
                tests::record(device, &own, next.as_ref());
                this.live = next;
                cx.notify();
            }
        }),
    }))
}

/// The live shape as a view, for a display that places it itself.
pub(in crate::editor::device_panel) fn live_view(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    subject: Subject<'_>,
    shape: impl Fn(&NativeDeviceState) -> Option<Shape> + 'static,
) -> Option<AnyView> {
    live_shape(view, cx, subject, shape).map(AnyView::from)
}

/// The live shape inside a display with a one-pixel border. Add it after the
/// display, to an element that holds only the display.
pub(in crate::editor::device_panel) fn overlay(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    subject: Subject<'_>,
    shape: impl Fn(&NativeDeviceState) -> Option<Shape> + 'static,
) -> Option<Div> {
    placed(view, cx, subject, div().absolute().inset(px(1.0)), shape)
}

/// The live shape filling `area`, for a display that is not a plain bordered
/// plot.
pub(in crate::editor::device_panel) fn placed(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    subject: Subject<'_>,
    area: Div,
    shape: impl Fn(&NativeDeviceState) -> Option<Shape> + 'static,
) -> Option<Div> {
    let live = live_shape(view, cx, subject, shape)?;
    Some(area.child(view.device_overlay_slot_or_inline(live)))
}

/// Keeps a [`ResponseGraph`] following live modulation. Draws nothing itself.
struct GraphFollower(#[allow(dead_code)] Subscription);

impl Render for GraphFollower {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// The curve and node positions a graph draws.
pub(in crate::editor::device_panel) type Response = (Vec<[f32; 2]>, Vec<(u32, [f32; 2])>);

/// Move the curve and nodes of `graph` with live modulation. Mount the returned
/// element beside the graph.
pub(in crate::editor::device_panel) fn follow_graph(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    subject: Subject<'_>,
    graph: &Entity<ResponseGraph>,
    response: impl Fn(&NativeDeviceState) -> Option<Response> + 'static,
) -> Option<Div> {
    let Some(follow) = Follow::new(view, subject, response) else {
        graph.update(cx, |graph, cx| {
            let _ = graph.set_live(None, cx);
        });
        return None;
    };
    let own_nodes = follow.own.1.clone();
    let push = {
        let graph = graph.clone();
        move |live: Option<(Response, u32)>, cx: &mut gpui::App| {
            let live = live.map(|((primary, nodes), color)| ResponseGraphLive {
                primary,
                nodes: nodes
                    .into_iter()
                    .filter(|node| !own_nodes.contains(node))
                    .map(|(id, position)| ResponseGraphLiveNode {
                        id,
                        position,
                        color,
                    })
                    .collect(),
                color,
            });
            graph.update(cx, |graph, cx| {
                let _ = graph.set_live(live, cx);
            });
        }
    };
    push(follow.sample(view, Some(subject.parameters), cx), cx);
    let editor = cx.entity();
    let follower = cx.new(|cx: &mut Context<GraphFollower>| {
        GraphFollower(cx.subscribe(&editor, move |_, editor, _: &live::Tick, cx| {
            let live = follow.sample(editor.read(cx), None, cx);
            push(live, cx);
        }))
    });
    Some(
        div()
            .absolute()
            .inset_0()
            .child(view.device_overlay_slot_or_inline(follower)),
    )
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "live_shape_tests.rs"]
pub(super) mod tests;
