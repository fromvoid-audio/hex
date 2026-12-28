//! Amp and filter stages follow the source timeline. Pitch shares a separate plot with the LFO.
use super::chain_render::sampler::SamplerTab;
use super::*;
use gpui::{PathBuilder, Point, point, relative};
use hex_engine::SamplerParameter::{self, AttackMs, SustainPercent};

const PITCH_STAGE_SPAN: f64 = 0.18;
const HIT_SIZE: f32 = 16.;
// Keep the loop readout and edge lane clear of the node hit areas.
const TOP: f32 = 25.;
const BOTTOM: f32 = LOOP_LANE + 9.;

fn pitch_time(ms: f64) -> f64 {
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
        } else if matches!(
            self.parameter,
            SamplerParameter::PitchEnvAttackMs | SamplerParameter::PitchEnvDecayMs
        ) {
            ((pitch_time(self.original) + offset).clamp(0., 1.) * max.ln_1p()).exp_m1()
        } else {
            self.original + offset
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

#[derive(Clone, Copy)]
pub(super) struct Layout {
    pub(super) view_range: ViewRange,
    pub(super) slice: Option<hex_widgets::RegionSpan>,
    pub(super) reverse: bool,
    pub(super) bpm: f64,
}

/// Project the entire played region before clipping to the viewport. The signed
/// width makes a reverse edit use the same conversion as the drawn contour.
#[derive(Clone, Copy)]
pub(super) struct Timeline {
    origin: f64,
    width: f64,
    duration_ms: f64,
}

impl Timeline {
    pub(super) fn read(
        source: SourceTarget,
        layout: Layout,
        read: &impl Fn(SamplerParameter) -> Option<f64>,
    ) -> Option<Self> {
        use SamplerParameter::*;
        let span = match layout.slice {
            Some(slice) => slice,
            None => hex_widgets::RegionSpan::from_frames(
                read(StartFrame)?,
                read(EndFrame)?,
                source.frames,
            )?,
        };
        let frames = span.width() * source.frames as f64;
        let beats = read(SyncBeats)?;
        let duration_ms = if beats > 0. {
            // Sync assigns the beat count to one loop when looping is enabled.
            let sync_frames = if read(LoopEnabled) == Some(1.) {
                read(LoopEndFrame)? - read(LoopStartFrame)?
            } else {
                frames
            };
            beats * 60_000. / layout.bpm * frames / sync_frames
        } else {
            let semitones = read(Transpose)? + read(DetuneCents)? / 100.;
            frames * 1000. / (f64::from(source.rate) * 2f64.powf(semitones / 12.))
        };
        if !duration_ms.is_finite() || duration_ms <= 0. {
            return None;
        }
        let start = layout.view_range.source_to_view(span.start());
        let end = layout.view_range.source_to_view(span.end());
        let reverse = read(Reverse).map_or(layout.reverse, |v| v == 1.);
        Some(Self {
            origin: if reverse { end } else { start },
            width: if reverse { start - end } else { end - start },
            duration_ms,
        })
    }

    fn x(self, progress: f64) -> f32 {
        (self.origin + self.width * progress) as f32
    }

    pub(super) fn duration_ms(self) -> f64 {
        self.duration_ms
    }

    /// Choose a readable 1, 2 or 5 division of the visible time scale. Start
    /// at a multiple of the division so marks stay on the sound while panning.
    pub(super) fn ticks(self) -> impl Iterator<Item = (f32, f64)> {
        let target = (self.duration_ms / self.width.abs() / 10.).max(0.001);
        let unit = 10f64.powf(target.log10().floor());
        let step = [1., 2., 5.]
            .into_iter()
            .map(|n| n * unit)
            .find(|ms| *ms >= target)
            .unwrap_or(10. * unit);
        let [left, right] = self.visible();
        let first = (left * self.duration_ms / step).ceil().max(1.);
        (0..=10).filter_map(move |i| {
            let ms = (first + f64::from(i)) * step;
            let position = ms / self.duration_ms;
            let x = self.x(position);
            (position < right && (0.06..=0.93).contains(&x)).then_some((x, ms))
        })
    }

    fn visible(self) -> [f64; 2] {
        let a = -self.origin / self.width;
        let b = (1. - self.origin) / self.width;
        [a.min(b).max(0.), a.max(b).min(1.)]
    }
}

#[derive(Clone, Copy)]
pub(super) struct Graph {
    timeline: Timeline,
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
        timeline: Option<Timeline>,
        reverse: bool,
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
                    timeline: Timeline {
                        origin: if reverse { 0.54 } else { 0. },
                        width: if reverse { -0.54 } else { 0.54 },
                        duration_ms: 1.,
                    },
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
        // The duration readout still needs the clock when panned past the trim.
        let timeline = timeline?;
        let [start, end] = timeline.visible();
        if start >= end {
            return None;
        }
        Some(Self {
            timeline,
            contour,
            attack: read(a)?,
            decay: read(d)?,
            sustain: read(s)?,
            release: if gated { Some(read(r)?) } else { None },
        })
    }
}

// Preview key-up so the release ends at the region edge when it fits.
// Earlier stages always keep their actual length, even on a very short hit.
fn stages(a: f64, h: f64, d: f64, r: Option<f64>) -> [f64; 5] {
    let hold = a + h;
    let decay = hold + d;
    let tail = r.unwrap_or_default();
    let release = (1. - tail).max(decay);
    [a, hold, decay, release, release + tail]
}

fn contour_points<T>(
    [attack, hold, decay, release, end]: [f64; 5],
    [left, right]: [f64; 2],
    [base, peak, level]: [f64; 3],
    curve: f64,
    pitch: bool,
    gated: bool,
    position: impl Fn(f64, f64) -> T,
) -> Vec<T> {
    let mut points = Vec::with_capacity(8);
    // Match PreparedEnvelope::held and the quadratic pitch decay.
    let mut segment = |from: f64, to: f64, start: f64, end: f64, power: f64, rising: bool| {
        if from > right || to < left {
            return;
        }
        let (first, last) = if from == to {
            (0., 1.)
        } else {
            (
                ((left - from) / (to - from)).max(0.),
                ((right - from) / (to - from)).min(1.),
            )
        };
        let steps = if from == to || power == 1. { 1 } else { 40 };
        let first_step = if points.is_empty() { 0 } else { 1 };
        for i in first_step..=steps {
            let t = (first + (last - first) * f64::from(i) / f64::from(steps)).min(1.);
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
        segment(release, end, level, base, fall, false);
    }

    points
}

#[test]
fn plotted_contours_follow_authored_levels_and_curvature() {
    let line = contour_points(
        stages(0., 0., 0., Some(0.)),
        [0., 1.],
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
        [0.2, 0.3, 0.5, 0.8, 1.],
        [0., 1.],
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
    assert_eq!(stages(0., 0., 0., Some(0.)), [0., 0., 0., 1., 1.]);
    let [a, h, d, r, _] = stages(0.01, 0.10, 0., None);
    assert!(a > 0. && h > a && h == d && r == 1.);
}

#[test]
fn time_marks_follow_the_played_region_while_zooming_and_panning() {
    // At 2x zoom the middle half of a 2 s sound is visible.
    let mut timeline = Timeline {
        origin: -0.5,
        width: 2.,
        duration_ms: 2000.,
    };
    let mark = |t: Timeline| t.ticks().find(|(_, ms)| *ms == 700.).unwrap().0;
    assert!((mark(timeline) - 0.2).abs() < 1e-6);
    timeline.origin -= 0.1;
    assert!((mark(timeline) - 0.1).abs() < 1e-6);
    timeline.origin = 1.5;
    timeline.width = -2.;
    assert!((mark(timeline) - 0.8).abs() < 1e-6);
    timeline.duration_ms = 0.001;
    assert_eq!(timeline.ticks().count(), 0);
}

#[test]
fn short_regions_clip_stages_without_rescaling_or_folding_them() {
    let mut graph = Graph {
        timeline: Timeline {
            origin: 0.25,
            width: 0.125,
            duration_ms: 100.,
        },
        contour: Contour::Amp {
            hold: 0.,
            curve: 0.,
        },
        attack: 200.,
        decay: 100.,
        sustain: 40.,
        release: Some(50.),
    };
    assert_eq!(graph.points(), [[0.25, 0.], [0.375, 0.5]]);
    assert_eq!(graph.handles()[0], [0.375, 0.5]);
    // Only the middle of the attack is visible, in reverse order.
    graph.timeline.origin = 1.5;
    graph.timeline.width = -2.;
    assert_eq!(graph.points(), [[1., 0.125], [0., 0.375]]);
    graph.timeline.origin = 0.;
    graph.timeline.width = 1.;
    graph.attack = 25.;
    graph.decay = 50.;
    let points = graph.points();
    assert!(points.windows(2).all(|p| p[0][0] <= p[1][0]));
    assert_eq!(points.last(), Some(&[1., 0.2])); // Half of the release fits.
    graph.release = Some(10.);
    assert_eq!(graph.handles()[4], [0.9, 0.6]);
    assert_eq!(graph.points().last(), Some(&[1., 0.]));
}

/// The base, peak and sustain levels, downward from the top.
fn levels(graph: &Graph) -> [f64; 3] {
    match graph.contour {
        Contour::Pitch { depth, .. } => [0.5, 0.5 - depth / 96., 0.5],
        _ => [1., 0., 1. - graph.sustain / 100.],
    }
}

impl Graph {
    fn stages(self) -> [f64; 5] {
        if matches!(self.contour, Contour::Pitch { .. }) {
            return stages(
                PITCH_STAGE_SPAN * pitch_time(self.attack),
                0.,
                PITCH_STAGE_SPAN * pitch_time(self.decay),
                None,
            );
        }
        let ms = self.timeline.duration_ms;
        let hold = match self.contour {
            Contour::Amp { hold, .. } => hold,
            _ => 0.,
        };
        stages(
            self.attack / ms,
            hold / ms,
            self.decay / ms,
            self.release.map(|r| r / ms),
        )
    }

    /// The drawn contour in [`area`], with y upward. Both live modulation and
    /// the static trace use the same visible segment, including partial ramps.
    pub(super) fn points(&self) -> Vec<[f32; 2]> {
        let curve = match self.contour {
            Contour::Amp { curve, .. } => curve,
            _ => 0.,
        };
        contour_points(
            self.stages(),
            self.timeline.visible(),
            levels(self),
            curve,
            matches!(self.contour, Contour::Pitch { .. }),
            self.release.is_some(),
            |u, v| [self.timeline.x(u).clamp(0., 1.), (1. - v) as f32],
        )
    }

    fn handles(self) -> [[f32; 2]; 5] {
        let [a, h, d, r, _] = self.stages();
        let [_, peak, level] = levels(&self);
        let [left, right] = self.timeline.visible();
        let sustain = if matches!(self.contour, Contour::Pitch { .. }) {
            (a, peak)
        } else {
            ((d.max(left) + r.min(right)) * 0.5, level)
        };
        // Longer stages are still available for reset at the cut. Pin them
        // to the actual level reached there, without inventing a peak.
        let cut = if d > 1. {
            self.points().last().map_or(level as f32, |p| 1. - p[1])
        } else {
            level as f32
        };
        [(a, peak), (h, peak), (d, level), sustain, (r, level)].map(|(u, v)| {
            [
                self.timeline.x(u.min(1.)),
                if u > 1. { cut } else { v as f32 },
            ]
        })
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
    reference: Graph,
    slices: bool,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    cx: &Context<EditorView>,
) -> Div {
    use SamplerParameter::*;
    let [base, _, _] = levels(&graph);
    let Graph {
        contour,
        timeline,
        attack: a,
        decay: d,
        sustain: s,
        release: r,
    } = graph;
    let (h, role) = match contour {
        Contour::Amp { hold, .. } => (hold, theme::PaletteRole::Primary),
        Contour::Filter => (0., theme::PaletteRole::WarmAccent),
        Contour::Pitch { .. } => (0., theme::PaletteRole::Secondary),
    };
    let pitch = matches!(contour, Contour::Pitch { .. });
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
                    let [from, to] = timeline.visible().map(|u| timeline.x(u));
                    for y in [0.25, 0.5, 0.75] {
                        guides.move_to(pos(from, y));
                        guides.line_to(pos(to, y));
                    }
                    if pitch {
                        guides.move_to(pos(0.59, 0.5));
                        guides.line_to(pos(0.98, 0.5));
                    }
                    if let Ok(path) = guides.build() {
                        window.paint_path(path, gpui::Hsla::from(ink).opacity(0.12));
                    }
                    let mut draw = |points: &[Point<Pixels>], fill: bool| {
                        let Some((&first, rest)) = points.split_first() else {
                            return;
                        };
                        if fill {
                            let mut path = PathBuilder::fill();
                            path.move_to(first);
                            for p in rest {
                                path.line_to(*p);
                            }
                            path.line_to(pos(to, base));
                            path.line_to(pos(from, base));
                            path.close();
                            if let Ok(path) = path.build() {
                                window.paint_path(path, gpui::Hsla::from(ink).opacity(0.075));
                            }
                        }
                        for (weight, color) in [(2.5, bg), (1.25, ink)] {
                            let mut line = PathBuilder::stroke(px(weight));
                            line.move_to(first);
                            for p in rest {
                                line.line_to(*p);
                            }
                            if let Ok(path) = line.build() {
                                window.paint_path(path, color);
                            }
                        }
                    };
                    let points: Vec<_> = graph
                        .points()
                        .into_iter()
                        .map(|[x, y]| pos(x, 1. - f64::from(y)))
                        .collect();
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
    let sustain = match contour {
        Contour::Pitch { depth, .. } => (sus, depth, "p"),
        _ => (sus, s, "s"),
    };
    let mut nodes = Vec::with_capacity(5);
    let handles = graph.handles();
    let anchors = reference.handles();
    let parameters = [
        (atk, a, "a"),
        (AmpHoldMs, h, "h"),
        (dec, d, "d"),
        sustain,
        (rel, r.unwrap_or_default(), "r"),
    ];
    for (index, (parameter, original, label)) in parameters.into_iter().enumerate() {
        let handle = handles[index];
        if (parameter == rel && r.is_none())
            || (parameter == AmpHoldMs && !matches!(contour, Contour::Amp { .. }))
            || !(0.0..=1.0).contains(&handle[0])
        {
            continue;
        }
        let bounds = Rc::clone(&bounds);
        let vertical = parameter == sus;
        let node = div()
            .id(("sampler-envelope", parameter as u64))
            .size(px(HIT_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .group("sampler-envelope-node")
            .debug_selector(move || format!("sampler-node-{label}"))
            .child(
                div()
                    .debug_selector(move || format!("sampler-dot-{label}"))
                    .size(px(7.))
                    .rounded_full()
                    .bg(ink)
                    .border_1()
                    .border_color(bg)
                    .group_hover("sampler-envelope-node", |style| {
                        style.size(px(9.)).border_color(ink)
                    }),
            )
            .tooltip(move |_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: theme::text(parameter.label()),
                })
                .into()
            })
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
                        let span = timeline.width * f64::from(f32::from(bounds.size.width));
                        if pitch {
                            span * PITCH_STAGE_SPAN
                        } else if parameter == rel {
                            -span / timeline.duration_ms
                        } else {
                            span / timeline.duration_ms
                        }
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
            );
        nodes.push(Handle {
            point: handle,
            original: anchors[index],
            element: node.into_any_element(),
        });
    }
    surface.child(handle_layer(nodes, ink, timeline.width < 0.))
}

struct Handle {
    point: [f32; 2],
    original: [f32; 2],
    element: gpui::AnyElement,
}

/// Pack crowded handles in playback order, then work back from the far edge
/// so every target fits. Only handles in overlapping rows need separation.
fn handle_layer(mut nodes: Vec<Handle>, ink: gpui::Rgba, reverse: bool) -> impl IntoElement {
    canvas(
        move |area, window, cx| {
            let width = f32::from(area.size.width);
            let height = f32::from(area.size.height);
            let radius = HIT_SIZE / 2.;
            let right = (width - radius).max(radius);
            let forward = |x: f32| if reverse { width - x } else { x };
            let column = |node: &Handle| forward(node.original[0] * width);
            nodes.sort_by(|a, b| column(a).total_cmp(&column(b)));
            let mut placed = Vec::<(f32, f32)>::with_capacity(nodes.len());
            for node in &nodes {
                let row = node.original[1] * height;
                let x = placed
                    .iter()
                    .filter(|(_, y)| (row - y).abs() < HIT_SIZE)
                    .fold(column(node).max(radius), |x, (prior, _)| {
                        x.max(prior + HIT_SIZE)
                    });
                placed.push((x, row));
            }
            for i in (0..placed.len()).rev() {
                let (x, row) = placed[i];
                let limit = placed[i + 1..]
                    .iter()
                    .filter(|(_, y)| (row - y).abs() < HIT_SIZE)
                    .fold(right, |limit, (next, _)| limit.min(next - HIT_SIZE));
                placed[i].0 = x.min(limit);
            }

            let mut leads = PathBuilder::stroke(px(1.));
            for (node, (anchor, _)) in nodes.iter_mut().zip(placed) {
                let [x, y] = node.point;
                let offset = forward(anchor) - node.original[0] * width;
                let at = (x * width + offset).clamp(radius, right);
                let center = area.origin + point(px(at), px(y * height));
                if (at - x * width).abs() > 0.5 {
                    leads.move_to(point(area.left() + px(x * width), center.y));
                    leads.line_to(center);
                }
                node.element.prepaint_as_root(
                    center - point(px(radius), px(radius)),
                    gpui::size(px(HIT_SIZE), px(HIT_SIZE)).map(gpui::AvailableSpace::Definite),
                    window,
                    cx,
                );
            }
            (leads, nodes)
        },
        move |_, (leads, mut nodes), window, cx| {
            if let Ok(path) = leads.build() {
                window.paint_path(path, gpui::Hsla::from(ink).opacity(0.7));
            }
            for node in &mut nodes {
                node.element.paint(window, cx);
            }
        },
    )
    .absolute()
    .inset_0()
}
