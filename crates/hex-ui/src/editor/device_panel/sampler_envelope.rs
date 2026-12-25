//! Authored contours on a logarithmic stage axis, independent of source time.
use super::chain_render::sampler::SamplerTab;
use super::*;
use gpui::{PathBuilder, Point, point, relative};
use hex_engine::SamplerParameter::{self, AttackMs, SustainPercent};

const TIME_SPAN: f64 = 0.18;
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
        matches!(
            self.parameter,
            SustainPercent
                | SamplerParameter::FilterSustainPercent
                | SamplerParameter::PitchEnvSemitones
        )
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
            self.original - offset * (max - min)
        } else {
            ((time(self.original) + offset).clamp(0., 1.) * max.ln_1p()).exp_m1()
        };
        Some(value.clamp(min, max))
    }
}

#[derive(Clone, Copy)]
enum Contour {
    Amp {
        hold: f64,
        curve: f64,
    },
    Filter,
    Pitch {
        depth: f64,
        shape: hex_devices::sampler::LfoShape,
        hz: f64,
    },
}

pub(super) struct Graph {
    contour: Contour,
    attack: f64,
    decay: f64,
    sustain: f64,
    release: Option<f64>,
}

impl Graph {
    pub(super) fn read(
        tab: SamplerTab,
        device: &NativeDeviceState,
        read: impl Fn(SamplerParameter) -> Option<f64>,
    ) -> Option<Self> {
        use SamplerParameter::*;
        let gated = hex_engine::sampler_parameter_active_on_control(ReleaseMs, device).ok()?;
        let (contour, [a, d, s, r]) = match tab {
            SamplerTab::Playback | SamplerTab::Grain => return None,
            SamplerTab::Main | SamplerTab::Voice => (
                Contour::Amp {
                    hold: read(AmpHoldMs)?,
                    curve: read(AmpCurve)?,
                },
                [AttackMs, DecayMs, SustainPercent, ReleaseMs],
            ),
            SamplerTab::Filter => {
                if read(FilterMode)? == 0. {
                    return None;
                }
                (
                    Contour::Filter,
                    [
                        FilterAttackMs,
                        FilterDecayMs,
                        FilterSustainPercent,
                        FilterReleaseMs,
                    ],
                )
            }
            SamplerTab::Mod => {
                return Some(Self {
                    contour: Contour::Pitch {
                        depth: read(PitchEnvSemitones)?,
                        shape: hex_devices::sampler::LfoShape::from_u8(read(LfoShape)? as u8)?,
                        hz: read(LfoRateHz)?,
                    },
                    attack: read(PitchEnvAttackMs)?,
                    decay: read(PitchEnvDecayMs)?,
                    sustain: 0.,
                    release: None,
                });
            }
        };
        Some(Self {
            contour,
            attack: read(a)?,
            decay: read(d)?,
            sustain: read(s)?,
            release: if gated { Some(read(r)?) } else { None },
        })
    }
}

// Stage lengths are logarithmic. Sustain fills the unknown time to note-off.
// Only the handles get a pixel offset, so coincident stages remain editable.
fn stages(a: f64, h: f64, d: f64, r: Option<f64>) -> [f64; 4] {
    let attack = TIME_SPAN * time(a);
    let hold = attack + TIME_SPAN * time(h);
    let decay = hold + TIME_SPAN * time(d);
    [
        attack,
        hold,
        decay,
        1. - TIME_SPAN * time(r.unwrap_or_default()),
    ]
}

fn contour_points<T>(
    [attack, hold, decay, release]: [f64; 4],
    [base, peak, level]: [f64; 3],
    curve: f64,
    pitch: bool,
    gated: bool,
    position: impl Fn(f64, f64) -> T,
) -> Vec<T> {
    let mut points = Vec::with_capacity(8);
    points.push(position(0., base));
    // Match PreparedEnvelope::held and the quadratic pitch decay.
    let mut segment = |from: f64, to: f64, start: f64, end: f64, power: f64, rising: bool| {
        let steps = if from == to || power == 1. { 1 } else { 40 };
        for i in 1..=steps {
            let t = f64::from(i) / f64::from(steps);
            let amount = if rising {
                t.powf(power)
            } else {
                1. - (1. - t).powf(power)
            };
            points.push(position(
                from + (to - from) * t,
                start + (end - start) * amount,
            ));
        }
    };
    segment(0., attack, base, peak, 2f64.powf(-curve * 2.), true);
    segment(attack, hold, peak, peak, 1., true);
    let fall = if pitch { 2. } else { 2f64.powf(curve * 2.) };
    segment(hold, decay, peak, level, fall, false);
    segment(decay, release, level, level, 1., false);
    if gated {
        segment(release, 1., level, base, fall, false);
    }

    points
}

#[test]
fn plotted_contours_follow_authored_levels_and_curvature() {
    let line = contour_points(
        stages(0., 0., 0., Some(0.)),
        [1., 0., 0.75],
        0.,
        false,
        true,
        |x, y| (x, y),
    );
    assert_eq!(
        line,
        [
            (0., 1.),
            (0., 0.),
            (0., 0.),
            (0., 0.75),
            (1., 0.75),
            (1., 1.)
        ]
    );
    let line = contour_points(
        [0.2, 0.3, 0.5, 0.8],
        [1., 0., 1.],
        0.5,
        false,
        true,
        |x, y| (x, y),
    );
    assert!((line[20].1 - (1. - 0.5f64.sqrt())).abs() < 1e-10);
    assert!((line[61].1 - 0.75).abs() < 1e-10);
}

#[test]
fn instantaneous_stages_have_no_horizontal_run() {
    assert_eq!(stages(0., 0., 0., Some(0.)), [0., 0., 0., 1.]);
    let [a, h, d, r] = stages(10., 100., 0., None);
    assert!(a > 0. && h > a && h == d && r == 1.);
}

pub(super) struct Layout {
    pub(super) reverse: bool,
    pub(super) slices: bool,
}

/// Where the contour sits inside the visible region, as left edge and width.
fn placement(contour: Contour, span: hex_widgets::RegionSpan) -> (f64, f64) {
    if matches!(contour, Contour::Pitch { .. }) {
        return (0., 0.54);
    }
    let width = span.width().max(0.45);
    let left = ((span.start() + span.end() - width) * 0.5).clamp(0., 1. - width);
    (left, width)
}

/// The base, peak and sustain levels, downward from the top.
fn levels(graph: &Graph) -> [f64; 3] {
    match graph.contour {
        Contour::Pitch { depth, .. } => [0.5, 0.5 - depth / 96., 0.5],
        _ => [1., 0., 1. - graph.sustain / 100.],
    }
}

impl Graph {
    /// The drawn contour in [`area`], with y upward.
    pub(super) fn points(&self, span: hex_widgets::RegionSpan, reverse: bool) -> Vec<[f32; 2]> {
        let (left, width) = placement(self.contour, span);
        let (hold, curve) = match self.contour {
            Contour::Amp { hold, curve } => (hold, curve),
            _ => (0., 0.),
        };
        contour_points(
            stages(self.attack, hold, self.decay, self.release),
            levels(self),
            curve,
            matches!(self.contour, Contour::Pitch { .. }),
            self.release.is_some(),
            |u, v| {
                let u = if reverse { 1. - u } else { u };
                [(left + width * u) as f32, (1. - v) as f32]
            },
        )
    }
}

/// The part of the overview that holds the contour. Slice mode has no lower
/// loop lane. Its space above the graph keeps the marker strip clear even at
/// full sustain.
pub(super) fn area(slices: bool) -> Div {
    let marker_lane = if slices { LOOP_LANE } else { 0. };
    div()
        .absolute()
        .left_0()
        .right_0()
        .top(px(TOP + marker_lane))
        .bottom(px(RULER_HEIGHT + BOTTOM - marker_lane))
}

pub(super) fn overlay(
    view: &EditorView,
    source: SourceTarget,
    graph: Graph,
    span: hex_widgets::RegionSpan,
    Layout { reverse, slices }: Layout,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    cx: &Context<EditorView>,
) -> Option<Div> {
    use SamplerParameter::*;
    let (left, width) = placement(graph.contour, span);
    let [base, peak, level] = levels(&graph);
    let Graph {
        contour,
        attack: a,
        decay: d,
        sustain: s,
        release: r,
    } = graph;
    let (h, curve, role) = match contour {
        Contour::Amp { hold, curve } => (hold, curve, theme::PaletteRole::Primary),
        Contour::Filter => (0., 0., theme::PaletteRole::WarmAccent),
        Contour::Pitch { .. } => (0., 0., theme::PaletteRole::Secondary),
    };
    let pitch = matches!(contour, Contour::Pitch { .. });
    let x = move |v: f64| (left + width * if reverse { 1. - v } else { v }) as f32;
    let [attack, hold, decay, release] = stages(a, h, d, r);
    let accent = theme::color_in(&**cx, role);
    let ink = rgb(accent);
    let bg = rgb(theme::color_in(&**cx, theme::PaletteRole::WaveBackground));
    let disabled = view.device_control_pending();
    let mut surface = area(slices)
        .when(!matches!(contour, Contour::Amp { .. }), |panel| {
            panel.bg(gpui::Hsla::from(bg).opacity(0.72))
        })
        .debug_selector(|| "sampler-envelope".into())
        .child(
            canvas(
                |_, _, _| (),
                move |area, _, window, _| {
                    let pos = |u: f32, v: f64| {
                        point(
                            area.left() + area.size.width * u,
                            area.top() + area.size.height * v as f32,
                        )
                    };
                    let mut guides = PathBuilder::stroke(px(1.));
                    for y in [0.25, 0.5, 0.75] {
                        guides.move_to(pos(x(0.), y));
                        guides.line_to(pos(x(1.), y));
                    }
                    if pitch {
                        guides.move_to(pos(0.59, 0.5));
                        guides.line_to(pos(0.98, 0.5));
                    }
                    if let Ok(path) = guides.build() {
                        window.paint_path(path, gpui::Hsla::from(ink).opacity(0.22));
                    }
                    let mut draw = |points: &[Point<Pixels>], fill: bool| {
                        if fill {
                            let mut path = PathBuilder::fill();
                            path.move_to(points[0]);
                            for p in &points[1..] {
                                path.line_to(*p);
                            }
                            path.line_to(pos(x(1.), base));
                            path.close();
                            if let Ok(path) = path.build() {
                                window.paint_path(path, gpui::Hsla::from(ink).opacity(0.14));
                            }
                        }
                        for (weight, color) in [(3.5, bg), (1.5, ink)] {
                            let mut line = PathBuilder::stroke(px(weight));
                            line.move_to(points[0]);
                            for p in &points[1..] {
                                line.line_to(*p);
                            }
                            if let Ok(path) = line.build() {
                                window.paint_path(path, color);
                            }
                        }
                    };
                    let points: Vec<_> = contour_points(
                        [attack, hold, decay, release],
                        [base, peak, level],
                        curve,
                        pitch,
                        r.is_some(),
                        |u, v| pos(x(u), v),
                    );
                    draw(&points, true);
                    if let Contour::Pitch { shape, .. } = contour {
                        let wave: [_; 193] = std::array::from_fn(|i| {
                            let phase = i as f64 / 96.;
                            pos(
                                (0.59 + phase * 0.195) as f32,
                                0.5 - 0.4 * shape.sample(phase),
                            )
                        });
                        draw(&wave, false);
                    }
                },
            )
            .size_full(),
        );
    if let Contour::Pitch { hz, .. } = contour {
        surface = surface.child(
            div()
                .absolute()
                .left(relative(0.59))
                .top_0()
                .text_size(px(10.))
                .bg(bg)
                .text_color(ink)
                .child(theme::text(format!(
                    "lfo · {:.2} hz · {:.1} ms/cycle",
                    hz,
                    1000. / hz
                ))),
        );
    }
    let (atk, dec, sus, rel) = match contour {
        Contour::Amp { .. } => (AttackMs, DecayMs, SustainPercent, ReleaseMs),
        Contour::Filter => (
            FilterAttackMs,
            FilterDecayMs,
            FilterSustainPercent,
            FilterReleaseMs,
        ),
        Contour::Pitch { .. } => (
            PitchEnvAttackMs,
            PitchEnvDecayMs,
            PitchEnvSemitones,
            ReleaseMs,
        ),
    };
    let sustain_node = match contour {
        Contour::Pitch { depth, .. } => (sus, depth, "p", attack, peak, 29.),
        _ => (sus, s, "s", (decay + release) * 0.5, level, 0.),
    };
    let sign: f32 = if reverse { -1. } else { 1. };
    let amp = matches!(contour, Contour::Amp { .. });
    for (parameter, original, label, u, y, offset) in [
        (atk, a, "a", attack, peak, 10.),
        (AmpHoldMs, h, "h", hold, peak, 29.),
        (
            dec,
            d,
            "d",
            decay,
            level,
            if amp || pitch { 48. } else { 29. },
        ),
        sustain_node,
        (rel, r.unwrap_or_default(), "r", release, level, -10.),
    ] {
        if (parameter == rel && r.is_none()) || (parameter == AmpHoldMs && !amp) {
            continue;
        }
        let x = x(u);
        let y = y as f32;
        let bounds = Rc::clone(&bounds);
        let vertical = parameter == sus;
        // The small tick marks the exact breakpoint even when handles coincide.
        let shift = sign * offset;
        if shift != 0. {
            surface = surface
                .child(
                    div()
                        .absolute()
                        .left(relative(x))
                        .top(relative(y))
                        .ml(px(shift.min(0.)))
                        .w(px(shift.abs()))
                        .h(px(1.))
                        .bg(gpui::Hsla::from(ink).opacity(0.65)),
                )
                .child(
                    div()
                        .absolute()
                        .left(relative(x))
                        .top(relative(y))
                        .ml(px(-1.))
                        .mt(px(-3.))
                        .w(px(2.))
                        .h(px(6.))
                        .bg(ink),
                );
        }
        surface = surface.child(
            div()
                .absolute()
                .left(relative(x))
                .top(relative(y))
                .ml(px(shift - 8.))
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
                            let sign = if reverse == (parameter == rel) {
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
