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
    down: Pos,
    offset: Pos,
    step: Option<u64>,
    moved: bool,
    incoming: Option<f64>,
}

#[derive(Clone, Copy)]
struct Plot {
    domain: Domain,
    bounds: Area,
}

impl Plot {
    fn position(self, time: u64, gain: f64) -> Pos {
        point(
            self.bounds.left()
                + self.bounds.size.width * (time as f64 / self.domain.length as f64) as f32,
            self.bounds.bottom() - self.bounds.size.height * (gain / 4.) as f32,
        )
    }

    fn knot(self, pos: Pos, step: Option<u64>) -> Knot {
        let x = f64::from(f32::from(pos.x - self.bounds.left()))
            / f64::from(f32::from(self.bounds.size.width));
        let mut time = (x.clamp(0., 1.) * self.domain.length as f64).round() as u64;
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
    points: Vec<Knot>,
    selected: Option<usize>,
    step: u64,
    cx: &mut Context<EditorView>,
) -> Div {
    let domain = lane.domain;
    let generation = lane.generation;
    let snap = lane.snap.then_some(step);
    let measured = Rc::new(Cell::new(None::<Area>));
    let hit = measured.clone();
    let entity = cx.entity();
    let theme = theme::ActiveTheme::get(cx);
    let busy = view.edit_pending();
    div()
        .flex_1()
        .min_h_0()
        .mx(px(8.))
        .my(px(5.))
        .relative()
        .debug_selector(|| "clip-automation-graph".into())
        .bg(rgb(theme.color(theme::PaletteRole::WaveBackground)))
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
                window.prevent_default();
                cx.stop_propagation();
                lane.focus.focus(window);
                let plot = Plot { domain, bounds };
                let mut knots = domain.knots(&state.project);
                let picked = knots
                    .iter()
                    .enumerate()
                    .filter_map(|(i, k)| {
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
                                let mut next = plot.knot(position + drag.offset, drag.step);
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
                    if entity
                        .read(cx)
                        .audio_detail
                        .automation
                        .as_ref()
                        .is_some_and(|l| {
                            l.focus.is_focused(window)
                                && l.drag
                                    .as_ref()
                                    .is_some_and(|d| d.bounds == bounds && d.revision == revision)
                        })
                    {
                        window.renew_pointer_capture(entity.entity_id(), CursorStyle::Crosshair);
                    }
                    let plot = Plot { domain, bounds };
                    paint_source(plot, entity.read(cx), theme, window);
                    paint(plot, &points, selected, snap, theme, window);
                },
            )
            .size_full(),
        )
        .child(
            div()
                .absolute()
                .left(px(4.))
                .bottom(gpui::relative(0.25))
                .text_size(px(10.))
                .child(theme::text("0 db")),
        )
}

fn paint(
    plot: Plot,
    points: &[Knot],
    selected: Option<usize>,
    snap: Option<u64>,
    theme: theme::ActiveTheme,
    window: &mut gpui::Window,
) {
    use theme::PaletteRole::*;
    let area = plot.bounds;
    let accent = rgb(theme.color(Primary));
    let guide = rgb(theme.color(Border));
    let divisions = snap.filter(|s| plot.domain.length / s <= 128);
    let step = divisions.unwrap_or_else(|| (plot.domain.length / 8).max(1));
    for n in 1..=plot.domain.length / step {
        window.paint_quad(gpui::fill(
            Bounds::new(plot.position(n * step, 4.), size(px(1.), area.size.height)),
            guide,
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
    let mut path = PathBuilder::stroke(px(1.6));
    path.move_to(plot.position(0, points.first().map_or(1., |p| p.before)));
    for k in points {
        path.line_to(plot.position(k.time, k.before));
        if k.before != k.gain {
            path.line_to(plot.position(k.time, k.gain));
        }
    }
    path.line_to(plot.position(plot.domain.length, points.last().map_or(1., |p| p.gain)));
    if let Ok(path) = path.build() {
        window.paint_path(path, accent);
    }
    for (i, k) in points.iter().enumerate() {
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

// Borrow the cached source overview. No file reads or waveform preparation
// during pointer previews. MIDI uses note positions in the same source clock.
fn paint_source(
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
    } else if let Some(wave) = project
        .clip(plot.domain.clip)
        .and_then(|clip| state.waveforms.get(&clip.asset()))
    {
        let frames = wave.source_frames();
        let columns = (f32::from(bounds.size.width) / 2.).ceil() as usize;
        let columns = columns.min(1024).min(frames);
        for x in 0..columns {
            let Some([l, r]) =
                wave.peaks_for_frames(x * frames / columns, (x + 1) * frames / columns)
            else {
                continue;
            };
            let top =
                bounds.center().y - bounds.size.height * (0.46 * l.max.max(r.max).clamp(-1., 1.));
            let bottom =
                bounds.center().y - bounds.size.height * (0.46 * l.min.min(r.min).clamp(-1., 1.));
            let width = bounds.size.width / columns as f32;
            window.paint_quad(gpui::fill(
                Bounds::new(
                    point(bounds.left() + width * x as f32, top),
                    size(width, (bottom - top).max(px(1.))),
                ),
                ink,
            ));
        }
    }
}
