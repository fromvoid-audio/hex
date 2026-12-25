//! The audible, modulated shape of a device display, drawn over the shape of
//! the user's own settings. A display supplies one function from device state to
//! shape. Only this small view repaints while the modulated shape changes.
use super::*;
use gpui::AnyView;

/// Coordinates run from 0 to 1, with y upward, in the display's own area.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::editor::device_panel) enum Shape {
    Curve {
        points: Vec<[f32; 2]>,
        node: Option<[f32; 2]>,
    },
    /// Horizontal lines. A line that is not away from its setting is not drawn.
    Levels(Vec<f32>),
    /// Centered diamonds by radius, relative to half the shorter side.
    Diamonds(Vec<f32>),
}

impl Shape {
    pub(in crate::editor::device_panel) fn curve(points: impl Into<Vec<[f32; 2]>>) -> Self {
        Self::Curve {
            points: points.into(),
            node: None,
        }
    }

    fn valid(&self) -> bool {
        let unit = |v: &f32| (0.0..=1.0).contains(v);
        match self {
            Self::Curve { points, node } => points.iter().chain(node).flatten().all(unit),
            Self::Levels(values) | Self::Diamonds(values) => values.iter().all(unit),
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
            Self::Levels(levels) => {
                let own = match own {
                    Self::Levels(own) => own.as_slice(),
                    _ => &[],
                };
                for (index, &level) in levels.iter().enumerate() {
                    if own.get(index) != Some(&level) {
                        path.move_to(at([0.0, level]));
                        path.line_to(at([1.0, level]));
                    }
                }
            }
            Self::Diamonds(radii) => {
                let center = bounds.center();
                let extent = bounds.size.width.min(bounds.size.height) * 0.5 - px(3.0);
                if extent <= px(0.0) {
                    return;
                }
                for &radius in radii {
                    let radius = extent * radius;
                    path.move_to(gpui::point(center.x, center.y - radius));
                    path.line_to(gpui::point(center.x + radius, center.y));
                    path.line_to(gpui::point(center.x, center.y + radius));
                    path.line_to(gpui::point(center.x - radius, center.y));
                    path.close();
                }
            }
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, rgb(color));
        }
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

/// The state a panel draws: the user's settings with automation and any drag in
/// progress, without modulation.
fn displayed_state(
    view: &mut EditorView,
    device: DeviceId,
    class: NativeDeviceClass,
) -> Option<NativeDeviceState> {
    let authored = view.state.as_ref()?.project.device(device)?.state();
    let mut state = match class {
        NativeDeviceClass::Effect => {
            hex_devices::device_previews::effect_preview_state(authored).ok()?
        }
        _ => authored.clone(),
    };
    let (_, _, metadata) = view.device_panel.views.get(&device)?;
    let parameters: Vec<_> = metadata
        .as_ref()
        .ok()?
        .parameters
        .iter()
        .map(|row| (row.descriptor.id, row.value))
        .collect();
    for (parameter, value) in parameters {
        let shown = effective_parameter_value(view, ParameterKey { device, parameter }, value);
        if shown != value {
            state = hex_engine::patch_native_device_parameter_for_class(
                class, &state, parameter, shown,
            )
            .ok()?;
        }
    }
    Some(state)
}

fn modulated(view: &EditorView, device: DeviceId) -> bool {
    view.state
        .as_ref()
        .and_then(|state| state.project.device(device))
        .is_some_and(|device| !device.modulation().is_empty())
        || !external_routes(view, |destination| {
            matches!(
                destination,
                ModulationDestination::PeerDevice { device: peer, .. } if *peer == device
            )
        })
        .is_empty()
}

/// A view of the live shape, for a display that places it itself. `None` when
/// nothing modulates the device or its state has no such shape.
pub(in crate::editor::device_panel) fn live_view(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    class: NativeDeviceClass,
    shape: impl Fn(&NativeDeviceState) -> Option<Shape> + 'static,
) -> Option<AnyView> {
    if !modulated(view, device) {
        return None;
    }
    let displayed = displayed_state(view, device, class)?;
    let own = shape(&displayed).filter(Shape::valid)?;
    let sample = {
        let own = own.clone();
        move |view: &EditorView, cx: &gpui::App| {
            let theme = theme::ActiveTheme::get(cx);
            let modulated = live::modulated_state(view, device, class, &displayed, theme)?;
            let live = shape(&modulated.state).filter(Shape::valid)?;
            (live != own).then(|| Some((live, modulated.first_color()?)))?
        }
    };
    let editor = cx.entity();
    let live = sample(view, cx);
    let shape = cx.new(|cx: &mut Context<LiveShape>| LiveShape {
        own,
        live,
        _tick: cx.subscribe(&editor, move |this, editor, _: &live::Tick, cx| {
            let next = sample(editor.read(cx), cx);
            if this.live != next {
                #[cfg(all(test, feature = "ui-test-support"))]
                if next.is_some() {
                    tests::CHANGES.with(|count| count.set(count.get() + 1));
                }
                this.live = next;
                cx.notify();
            }
        }),
    });
    Some(shape.into())
}

/// The live shape over a display with a one-pixel border. Add it as the last
/// child of the element that holds the display.
pub(in crate::editor::device_panel) fn overlay(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    class: NativeDeviceClass,
    shape: impl Fn(&NativeDeviceState) -> Option<Shape> + 'static,
) -> Option<Div> {
    let live = live_view(view, cx, device, class, shape)?;
    Some(placed(view.device_overlay_slot_or_inline(cx.new(|_| Mount(live)))))
}

fn placed(live: impl IntoElement) -> Div {
    div().absolute().inset(px(1.0)).child(live)
}

/// Hosts an [`AnyView`] where a typed entity is required.
struct Mount(AnyView);

impl Render for Mount {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "live_shape_tests.rs"]
pub(super) mod tests;
