//! Logarithmic stage lengths keep short attacks editable. The hold is illustrative:
//! note-off is unknown. Reserve a gap even for zero times and full sustain.
use super::*;
use gpui::{PathBuilder, Point, point, relative};
use hex_engine::SamplerParameter::{self, AttackMs, DecayMs, ReleaseMs, SustainPercent};

const TIME_SPAN: f64 = 0.26;
const GAP: f64 = 0.04;
// Keep the loop readout and edge lane clear of the node hit areas.
const TOP: f32 = 25.;
const BOTTOM: f32 = LOOP_LANE + 9.;

fn time(ms: f64) -> f64 {
    ms.ln_1p() / AttackMs.bounds().1.ln_1p()
}

pub(super) struct Drag {
    pub(super) parameter: SamplerParameter,
    pub(super) original: f64,
    down: Point<Pixels>,
    extent: f64,
    last: Point<Pixels>,
    accumulated_px: f64,
}

impl Drag {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn new_for_test(
        parameter: SamplerParameter,
        original: f64,
        down: Point<Pixels>,
        extent: f64,
    ) -> Self {
        Self {
            parameter,
            original,
            down,
            extent,
            last: down,
            accumulated_px: 0.0,
        }
    }

    pub(super) fn vertical(&self) -> bool {
        self.parameter == SustainPercent
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn value(&self, position: Point<Pixels>) -> Option<f64> {
        let mut copy = Self {
            parameter: self.parameter,
            original: self.original,
            down: self.down,
            extent: self.extent,
            last: self.down,
            accumulated_px: 0.0,
        };
        copy.advance(position, false)
    }

    pub(super) fn advance(&mut self, position: Point<Pixels>, fine: bool) -> Option<f64> {
        let step = position - self.last;
        let step_px = f64::from(f32::from(if self.vertical() { step.y } else { step.x }));
        if !step_px.is_finite()
            || !self.extent.is_finite()
            || self.extent == 0.
            || (self.vertical() && self.extent <= 0.)
        {
            return None;
        }
        self.last = position;
        self.accumulated_px += if fine { step_px * 0.1 } else { step_px };
        let total = position - self.down;
        let raw_px = f64::from(f32::from(if self.vertical() { total.y } else { total.x }));
        if !fine && raw_px.abs() < f64::from(hex_widgets::REGION_DRAG_DEADZONE_PX) {
            return Some(self.original);
        }
        if fine && self.accumulated_px.abs() < 0.05 {
            return Some(self.original);
        }
        let offset = self.accumulated_px / self.extent;
        let (min, max) = self.parameter.bounds();
        let value = if self.vertical() {
            self.original - offset * 100.
        } else {
            ((time(self.original) + offset).clamp(0., 1.) * max.ln_1p()).exp_m1()
        };
        Some(value.clamp(min, max))
    }
}

pub(super) fn overlay(
    view: &EditorView,
    source: SourceTarget,
    (device, values): (&NativeDeviceState, [Option<f64>; 4]),
    span: hex_widgets::RegionSpan,
    reverse: bool,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    cx: &Context<EditorView>,
) -> Option<Div> {
    let [Some(a), Some(d), Some(s), Some(r)] = values else {
        return None;
    };
    let gated = hex_engine::sampler_parameter_active_on_control(ReleaseMs, device).ok()?;
    // Expand very narrow trims just enough to separate the four hit targets.
    let width = span.width().max(0.45);
    let left = ((span.start() + span.end() - width) * 0.5).clamp(0., 1. - width);
    let x = |v: f64| (left + width * if reverse { 1. - v } else { v }) as f32;
    let attack = GAP + TIME_SPAN * time(a);
    let decay = attack + GAP + TIME_SPAN * time(d);
    let release = if gated {
        1. - GAP - TIME_SPAN * time(r)
    } else {
        1.
    };
    let level = 1. - s as f32 / 100.;
    let points = [
        (x(0.), 1.),
        (x(attack), 0.),
        (x(decay), level),
        (x(release), level),
        (x(1.), if gated { 1. } else { level }),
    ];
    let accent = theme::color_in(&**cx, theme::PaletteRole::Primary);
    let ink = rgb(accent);
    let bg = rgb(theme::color_in(&**cx, theme::PaletteRole::WaveBackground));
    let disabled = view.edit_pending();
    let mut surface = div()
        .absolute()
        .left_0()
        .right_0()
        .top(px(TOP))
        .bottom(px(RULER_HEIGHT + BOTTOM))
        .debug_selector(|| "sampler-envelope".into())
        .child(
            canvas(
                |_, _, _| (),
                move |area, _, window, _| {
                    let positions = points.map(|(x, y)| {
                        point(
                            area.left() + area.size.width * x,
                            area.top() + area.size.height * y,
                        )
                    });
                    let mut fill = PathBuilder::fill();
                    fill.move_to(positions[0]);
                    for pos in &positions[1..] {
                        fill.line_to(*pos);
                    }
                    fill.line_to(point(positions[4].x, positions[0].y));
                    fill.close();
                    if let Ok(path) = fill.build() {
                        window.paint_path(path, gpui::Hsla::from(ink).opacity(0.14));
                    }
                    for (weight, color) in [(3.5, bg), (1.5, ink)] {
                        let mut line = PathBuilder::stroke(px(weight));
                        line.move_to(positions[0]);
                        for pos in &positions[1..] {
                            line.line_to(*pos);
                        }
                        if let Ok(path) = line.build() {
                            window.paint_path(path, color);
                        }
                    }
                },
            )
            .size_full(),
        );
    for (parameter, original, label, (x, y)) in [
        (AttackMs, a, "a", points[1]),
        (DecayMs, d, "d", points[2]),
        (SustainPercent, s, "s", (x((decay + release) * 0.5), level)),
        (ReleaseMs, r, "r", points[3]),
    ] {
        if parameter == ReleaseMs && !gated {
            continue;
        }
        let bounds = Rc::clone(&bounds);
        let vertical = parameter == SustainPercent;
        surface = surface.child(
            div()
                .absolute()
                .left(relative(x))
                .top(relative(y))
                .ml(px(-8.))
                .mt(px(-8.))
                .size(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(ink)
                .border_1()
                .border_color(bg)
                .text_color(rgb(theme::readable_text(accent, 0)))
                .text_size(px(10.))
                .line_height(px(14.))
                .debug_selector(move || format!("sampler-node-{label}"))
                .child(theme::text(label))
                .when(!disabled, |node| {
                    if vertical {
                        node.cursor_row_resize()
                    } else {
                        node.cursor_col_resize()
                    }
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        let Some(bounds) = bounds.get() else { return };
                        let extent = if vertical {
                            f64::from(f32::from(bounds.size.height)) - f64::from(TOP + BOTTOM)
                        } else {
                            let sign = if reverse == (parameter == ReleaseMs) {
                                1.
                            } else {
                                -1.
                            };
                            sign * width * TIME_SPAN * f64::from(f32::from(bounds.size.width))
                        };
                        if !extent.is_finite() || extent == 0. || (vertical && extent <= 0.) {
                            return;
                        }
                        view.focus.focus(window);
                        if event.click_count >= 2 {
                            boundary::reset_parameter(view, source, parameter, cx);
                            cx.notify();
                            return;
                        }
                        boundary::begin_envelope(
                            view,
                            source,
                            bounds,
                            Drag {
                                parameter,
                                original,
                                down: event.position,
                                extent,
                                last: event.position,
                                accumulated_px: 0.0,
                            },
                            window,
                            cx,
                        );
                    }),
                ),
        );
    }
    Some(surface)
}
