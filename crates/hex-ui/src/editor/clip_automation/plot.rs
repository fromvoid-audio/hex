//! Only a completed pointer capture may publish a curve. The draft stays
//! local to the clip and the exact geometry and revision that began it.
use super::*;
use gpui::{
    Bounds, CursorStyle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder,
    Pixels, Point, canvas, point, rgb, size,
};
use std::{cell::Cell, rc::Rc};
type Area = Bounds<Pixels>;
type Pos = Point<Pixels>;

pub(super) struct Drag {
    pub revision: u64,
    pub points: Vec<Knot>,
    pub index: usize,
    bounds: Area,
    span: Span,
    down: Pos,
    offset: Pos,
    step: Option<u64>,
    moved: bool,
    incoming: Option<f64>,
}

/// A visible piece of the waveform and the corresponding media boundaries.
/// Display fractions include blank space from the signed pan viewport.
#[derive(Clone, Copy, PartialEq)]
pub(in crate::editor) struct Span {
    pub left: f32,
    pub right: f32,
    pub first: u64,
    pub end: u64,
}

impl Span {
    pub(super) fn full(end: u64) -> Self {
        Self {
            left: 0.,
            right: 1.,
            first: 0,
            end,
        }
    }

    pub(in crate::editor) fn source(
        view: crate::editor::signed_frame_viewport::SignedFrameViewport,
        length: u64,
    ) -> Option<Self> {
        let (first, end) = view.intersect(0, length)?;
        Some(Self {
            first,
            end,
            left: view.fraction(first.into())? as f32,
            right: view.fraction(end.into())? as f32,
        })
    }

    fn plot(self, domain: Domain, area: Area) -> Plot {
        let mut bounds = area;
        bounds.origin.x += area.size.width * self.left;
        bounds.size.width = area.size.width * (self.right - self.left);
        Plot {
            domain,
            bounds,
            span: self,
        }
    }
}

#[derive(Clone, Copy)]
struct Plot {
    domain: Domain,
    bounds: Area,
    span: Span,
}

impl Plot {
    fn position(self, time: u64, gain: f64) -> Pos {
        let fraction = (i128::from(time) - i128::from(self.span.first)) as f64
            / (self.span.end - self.span.first) as f64;
        point(
            self.bounds.left() + self.bounds.size.width * fraction as f32,
            self.bounds.bottom() - self.bounds.size.height * (gain / 4.) as f32,
        )
    }

    fn knot(self, pos: Pos, step: Option<u64>) -> Knot {
        let x = f64::from(f32::from(pos.x - self.bounds.left()))
            / f64::from(f32::from(self.bounds.size.width));
        let mut time = self.span.first.saturating_add(
            (x.clamp(0., 1.) * (self.span.end - self.span.first) as f64).round() as u64,
        );
        if let Some(step) = step
            && time != self.domain.length
        {
            time = time.saturating_add(step / 2) / step * step;
        }
        let gain = 4. * f64::from(f32::from(self.bounds.bottom() - pos.y))
            / f64::from(f32::from(self.bounds.size.height));
        let gain = gain.clamp(0., 4.);
        let gain = if matches!(self.domain.clock, Clock::Audio(_)) {
            let unit = f64::from(hex_project::SOURCE_GAIN_UNITY);
            (gain * unit).round() / unit
        } else {
            gain
        };
        Knot::linear(time.min(self.domain.length), gain)
    }
}

pub(super) fn graph(
    view: &EditorView,
    lane: &Lane,
    revision: u64,
    spans: Vec<Span>,
    cx: &mut Context<EditorView>,
) -> Div {
    let domain = lane.domain;
    let generation = lane.generation;
    let snap = lane.snap.then(|| match domain.clock {
        Clock::Midi => hex_project::BeatTime::ONE.raw() / 4,
        Clock::Audio(rate) => (u64::from(rate) / 100).max(1),
    });
    let spans = Rc::new(spans);
    let hit_spans = Rc::clone(&spans);
    let measured = Rc::new(Cell::new(None::<Area>));
    let hit = measured.clone();
    let entity = cx.entity();
    let theme = theme::ActiveTheme::get(cx);
    let busy = view.edit_pending();
    div()
        .flex_1()
        .min_h_0()
        .when(domain.clock == Clock::Midi, |d| {
            d.mx(px(8.))
                .my(px(5.))
                .bg(rgb(theme.color(theme::PaletteRole::WaveBackground)))
        })
        .relative()
        .debug_selector(|| "clip-automation-graph".into())
        .when(!busy, |d| d.cursor_crosshair())
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |v, event: &MouseDownEvent, window, cx| {
                let Some(bounds) = hit.get().filter(|b| {
                    b.contains(&event.position) && b.size.width > px(0.) && b.size.height > px(0.)
                }) else {
                    return;
                };
                if busy
                    || v.edit_pending()
                    || v.project_generation != generation
                    || v.curve_domain() != Some(domain)
                {
                    return;
                }
                let Some(state) = v.state.as_ref().filter(|s| s.revision == revision) else {
                    return;
                };
                let Some(lane) = v
                    .audio_detail
                    .automation
                    .as_mut()
                    .filter(|l| l.domain == domain)
                else {
                    return;
                };
                let Some(plot) = hit_spans
                    .iter()
                    .map(|s| s.plot(domain, bounds))
                    .find(|p| p.bounds.size.width > px(0.) && p.bounds.contains(&event.position))
                else {
                    return;
                };
                window.prevent_default();
                cx.stop_propagation();
                lane.focus.focus(window);

                let mut knots = domain.knots(&state.project);
                let picked = knots
                    .iter()
                    .enumerate()
                    .filter_map(|(i, k)| {
                        if !(plot.span.first..=plot.span.end).contains(&k.time) {
                            return None;
                        }
                        let delta = plot.position(k.time, k.gain) - event.position;
                        let distance = f32::from(delta.x).hypot(f32::from(delta.y));
                        (distance <= 8.).then_some((i, distance))
                    })
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(i, _)| i);
                if let Some(i) = picked
                    && event.click_count == 2
                {
                    knots.remove(i);
                    v.apply_curve(domain, revision, knots, None);
                    cx.notify();
                    return;
                }
                let index = picked
                    .unwrap_or_else(|| curve::insert(&mut knots, plot.knot(event.position, snap)));
                let k = knots[index];
                let offset = if picked.is_some() {
                    plot.position(k.time, k.gain) - event.position
                } else {
                    point(px(0.), px(0.))
                };
                let drag_spans = Rc::clone(&hit_spans);
                let weak = cx.entity().downgrade();
                let cancel = weak.clone();
                if window.capture_pointer(
                    cx.entity_id(),
                    MouseButton::Left,
                    CursorStyle::Crosshair,
                    move |input, window, cx| {
                        let movement = input.downcast_ref::<MouseMoveEvent>();
                        let release = input
                            .downcast_ref::<MouseUpEvent>()
                            .filter(|e| e.button == MouseButton::Left);
                        let Some(position) = release
                            .map(|e| e.position)
                            .or_else(|| movement.map(|e| e.position))
                        else {
                            return;
                        };
                        let lost =
                            movement.is_some_and(|e| e.pressed_button != Some(MouseButton::Left));
                        let _ = weak.update(cx, |v, cx| {
                            let Some(lane) = v
                                .audio_detail
                                .automation
                                .as_mut()
                                .filter(|l| l.generation == generation && l.domain == domain)
                            else {
                                return;
                            };
                            let Some(mut drag) = lane.drag.take() else {
                                return;
                            };
                            cx.notify();
                            if lost
                                || !lane.focus.is_focused(window)
                                || drag.bounds != bounds
                                || drag.revision != revision
                            {
                                return;
                            }
                            let delta = position - drag.down;
                            drag.moved |= f32::from(delta.x).hypot(f32::from(delta.y)) >= 2.;
                            if drag.moved {
                                let target = position + drag.offset;
                                let current = drag_spans
                                    .iter()
                                    .map(|span| span.plot(domain, bounds))
                                    .find(|p| {
                                        p.bounds.size.width > px(0.)
                                            && target.x >= p.bounds.left()
                                            && target.x <= p.bounds.right()
                                    })
                                    .unwrap_or(plot);
                                let mut next = current.knot(target, drag.step);
                                if let Some(before) = drag.incoming {
                                    next.before = before;
                                }
                                curve::move_knot(&mut drag.points, drag.index, next);
                            }
                            if release.is_some() {
                                let selected = drag.points[drag.index];
                                v.apply_curve(domain, revision, drag.points, Some(selected));
                            } else {
                                lane.drag = Some(drag);
                            }
                        });
                    },
                    move |_, cx| {
                        let _ = cancel.update(cx, |v, cx| {
                            if v.cancel_clip_curve_drag() {
                                cx.notify();
                            }
                        });
                    },
                    cx,
                ) {
                    lane.drag = Some(Drag {
                        revision,
                        points: knots,
                        index,
                        bounds,
                        span: plot.span,
                        down: event.position,
                        offset,
                        step: snap,
                        moved: false,
                        incoming: (k.before != k.gain).then_some(k.before),
                    });
                    cx.notify();
                }
            }),
        )
        .child(
            canvas(
                move |bounds, _, _| measured.set(Some(bounds)),
                move |bounds, _, window, cx| {
                    let view = entity.read(cx);
                    let Some(lane) = &view.audio_detail.automation else {
                        return;
                    };
                    let Some(state) = &view.state else {
                        return;
                    };
                    if lane.focus.is_focused(window)
                        && lane.drag.as_ref().is_some_and(|d| {
                            d.bounds == bounds && d.revision == revision && spans.contains(&d.span)
                        })
                    {
                        window.renew_pointer_capture(entity.entity_id(), CursorStyle::Crosshair);
                    }
                    let (points, selected) = lane.display_points(&state.project);
                    for span in spans.iter() {
                        let plot = span.plot(domain, bounds);
                        if domain.clock == Clock::Midi {
                            paint_notes(plot, view, theme, window);
                            paint_grid(plot, snap, theme, window);
                        }
                        paint(plot, &points, selected, theme, window);
                    }
                },
            )
            .size_full(),
        )
        .when(domain.clock == Clock::Midi, |d| {
            d.child(
                div()
                    .absolute()
                    .left(px(4.))
                    .bottom(gpui::relative(0.25))
                    .text_size(px(10.))
                    .child(theme::text("0 db")),
            )
        })
}

fn paint_grid(plot: Plot, snap: Option<u64>, theme: theme::ActiveTheme, window: &mut gpui::Window) {
    use theme::PaletteRole::*;
    let area = plot.bounds;

    let guide = rgb(theme.color(Border));
    let divisions = snap.filter(|s| plot.domain.length / s <= 128);
    // Audio clips divide this plot by seconds, not by bars and beats.
    let musical = divisions.is_some() && plot.domain.clock == Clock::Midi;
    let scale = window.scale_factor();
    let step = divisions.unwrap_or_else(|| (plot.domain.length / 8).max(1));
    for n in 1..=plot.domain.length / step {
        let time = n * step;
        let (width, color) = if musical {
            let style = theme::grid_line_style(
                theme,
                crate::editor::midi_viewport_grid::emphasis(
                    i128::from(time),
                    plot.span.end - plot.span.first,
                    f32::from(area.size.width),
                ),
                false,
                scale,
            );
            (style.width, style.color)
        } else {
            (1., guide.into())
        };
        window.paint_quad(gpui::fill(
            Bounds::new(plot.position(time, 4.), size(px(width), area.size.height)),
            color,
        ));
    }
    for gain in [0., 1., 2., 3., 4.] {
        window.paint_quad(gpui::fill(
            Bounds::new(plot.position(0, gain), size(area.size.width, px(1.))),
            if gain == 1. {
                rgb(theme.color(Muted))
            } else {
                guide
            },
        ));
    }
}

// Clip before tessellation so deep zoom never sends distant points to the GPU.
fn paint(
    plot: Plot,
    points: &[Knot],
    selected: Option<usize>,
    theme: theme::ActiveTheme,
    window: &mut gpui::Window,
) {
    use theme::PaletteRole::*;
    let accent = rgb(theme.color(Primary));
    let Span { first, end, .. } = plot.span;
    let start = points.partition_point(|p| p.time < first);
    let stop = points.partition_point(|p| p.time <= end);
    let boundary = |time: u64, index: usize| {
        let before = index.checked_sub(1).and_then(|i| points.get(i));
        match (before, points.get(index)) {
            (Some(a), Some(b)) => {
                a.gain + (b.before - a.gain) * (time - a.time) as f64 / (b.time - a.time) as f64
            }
            (None, Some(b)) => b.before,
            (Some(a), None) => a.gain,
            _ => 1.,
        }
    };
    let visible = &points[start..stop];
    let mut path = PathBuilder::stroke(px(1.6));
    path.move_to(plot.position(first, boundary(first, start)));
    for k in visible {
        path.line_to(plot.position(k.time, k.before));
        if k.before != k.gain {
            path.line_to(plot.position(k.time, k.gain));
        }
    }
    path.line_to(plot.position(end, boundary(end, stop)));
    if let Ok(path) = path.build() {
        window.paint_path(path, accent);
    }
    for (offset, k) in visible.iter().enumerate() {
        let i = start + offset;
        let center = plot.position(k.time, k.gain);
        let (r, ink) = if selected == Some(i) {
            (px(5.), rgb(theme.color(Secondary)))
        } else {
            (px(3.), accent)
        };
        window.paint_quad(
            gpui::fill(Bounds::new(center - point(r, r), size(r * 2., r * 2.)), ink)
                .corner_radii(r),
        );
    }
}

fn paint_notes(
    plot: Plot,
    view: &EditorView,
    theme: theme::ActiveTheme,
    window: &mut gpui::Window,
) {
    let Some(state) = view.state.as_ref() else {
        return;
    };
    let project = &state.project;
    let ink = gpui::Hsla::from(rgb(theme.color(theme::PaletteRole::Muted))).opacity(0.26);
    let bounds = plot.bounds;
    if let Some(clip) = project.midi_clip(plot.domain.clip) {
        let notes = clip.notes();
        let Some(low) = notes.iter().map(|n| n.pitch()).min() else {
            return;
        };
        let high = notes.iter().map(|n| n.pitch()).max().unwrap_or(low);
        let height = bounds.size.height / f32::from(high - low + 3);
        for note in notes {
            let start = plot.position(note.start().raw(), 0.).x;
            let end = plot
                .position(
                    note.start()
                        .raw()
                        .saturating_add(note.duration().raw())
                        .min(plot.domain.length),
                    0.,
                )
                .x;
            let y = bounds.top() + height * f32::from(high - note.pitch() + 1);
            window.paint_quad(gpui::fill(
                Bounds::new(
                    point(start, y),
                    size((end - start).max(px(1.)), height.min(px(5.))),
                ),
                ink,
            ));
        }
    }
}
