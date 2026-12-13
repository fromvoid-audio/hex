//! Momentary Arrangement tools. Capture one painted lane and freeze its clock
//! for the entire drag. Only release can submit an edit to the session.
mod paint;
use super::{EditorMode, EditorView, drag::LaneBounds, seek::pointer_to_frame, viewport::Viewport};
use crate::theme::{self, PaletteRole};
use gpui::{
    Context, CursorStyle, Div, MouseButton, MouseMoveEvent, MouseUpEvent, Window, canvas, div,
    point, prelude::*, px, rgb,
};
use hex_project::{Command, TrackId};
use hex_session::service::Request;
use paint::Sample;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Tool {
    Line,
    Free,
}
impl Tool {
    pub fn digit(self) -> char {
        match self {
            Self::Line => '3',
            Self::Free => '4',
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    pub armed: Option<Tool>,
    drag: Option<Drag>,
}
impl State {
    pub fn held(&self) -> bool {
        self.drag.is_some()
    }
    pub fn cancel(&mut self) -> bool {
        self.drag.take().is_some()
    }
}

struct Drag {
    tool: Tool,
    generation: u64,
    revision: u64,
    viewport: Viewport,
    track: TrackId,
    lane: LaneBounds,
    origin: Sample,
    tip: Sample,
    path: Vec<Sample>,
}

impl Drag {
    fn paint(
        &self,
        window: &mut Window,
        cx: &gpui::App,
    ) -> (gpui::ShapedLine, gpui::Point<gpui::Pixels>) {
        let lane = self.lane;
        let pos = |p: Sample| {
            point(
                px(lane.left + lane.width * self.viewport.fraction(p.frame).unwrap_or(1.)),
                px(lane.top + lane.height * (1. - p.level)),
            )
        };
        let color = |role| rgb(theme::color_in(cx, role));
        let accent = color(PaletteRole::Primary);
        let dark = color(PaletteRole::Background);
        let mid = lane.top + lane.height * 0.5;
        window.paint_quad(gpui::fill(
            gpui::Bounds::new(
                point(px(lane.left), px(mid)),
                gpui::size(px(lane.width), px(1.)),
            ),
            gpui::Hsla::from(accent).opacity(0.5),
        ));
        for (width, ink) in [(4., dark), (2., accent)] {
            let mut path = gpui::PathBuilder::stroke(px(width));
            path.move_to(pos(self.path[0]));
            for p in &self.path[1..] {
                path.line_to(pos(*p));
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, ink);
            }
        }
        let tip = pos(self.tip);
        for p in [pos(self.path[0]), pos(*self.path.last().unwrap()), tip] {
            window.paint_quad(
                gpui::fill(
                    gpui::Bounds::new(p - point(px(3.), px(3.)), gpui::size(px(6.), px(6.))),
                    accent,
                )
                .corner_radii(px(3.)),
            );
        }
        let label = if self.tip.level == 0. {
            "−∞ dB".to_owned()
        } else {
            format!("{:+.1} dB", 20. * (2. * self.tip.level).log10())
        };
        let text = theme::text(format!("{}   ·   Vel {}", label, self.tip.velocity()));
        let run = gpui::TextRun {
            len: text.len(),
            font: window.text_style().font(),
            color: color(PaletteRole::Text).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window.text_system().shape_line(text, px(11.), &[run], None);
        let x = (tip.x + px(10.))
            .min(px(lane.left + lane.width) - line.width - px(12.))
            .max(px(lane.left));
        let y = if tip.y < px(mid) {
            px(lane.top + lane.height - 20.)
        } else {
            px(lane.top + 2.)
        };
        window.paint_quad(
            gpui::fill(
                gpui::Bounds::new(point(x, y), gpui::size(line.width + px(12.), px(18.))),
                dark,
            )
            .corner_radii(px(3.)),
        );
        (line, point(x + px(6.), y + px(2.)))
    }

    fn current(&self, view: &EditorView) -> bool {
        view.mode == EditorMode::Arrangement
            && view.project_generation == self.generation
            && view.drag_available()
            && !view.edit_pending()
            && !view.has_blocking_overlay()
            && view.state.as_ref().is_some_and(|s| {
                s.revision == self.revision
                    && view.visible_viewport(s.timeline_frames) == self.viewport
            })
            && view.timeline_caches.drag_lanes.get(&self.track) == Some(&self.lane)
            && view.timeline_caches.drag_lane_epochs.get(&self.track)
                == Some(&view.timeline_caches.drag_layout_generation)
            && view.arrangement_track_visible(self.track)
    }

    fn extend(&mut self, p: Sample) {
        if self.tool == Tool::Line {
            self.path.clear();
            if self.origin.frame != p.frame {
                self.path.push(self.origin);
            }
        } else {
            let lo = self.tip.frame.min(p.frame);
            let hi = self.tip.frame.max(p.frame);
            self.path.retain(|q| {
                q.frame < lo || q.frame > hi || (q.frame == self.tip.frame && p.frame != q.frame)
            });
        }
        self.tip = p;
        self.path
            .insert(self.path.partition_point(|q| q.frame < p.frame), p);
        // Keep long drawing sessions below the envelope's point budget.
        if self.path.len() > hex_project::MAX_AUDIO_POINTS - 2 {
            let mut i = 0;
            let end = self.path.last().unwrap().frame;
            self.path.retain(|q| {
                i += 1;
                i % 2 == 1 || q.frame == p.frame || q.frame == end
            });
        }
    }
}

fn sample(x: f32, y: f32, lane: LaneBounds, viewport: Viewport) -> Option<Sample> {
    let frame = pointer_to_frame(
        x.clamp(lane.left, lane.left + lane.width),
        lane.left,
        lane.width,
        viewport,
    )?;
    let level = (1. - (y - lane.top) / lane.height).clamp(0., 1.);
    level.is_finite().then_some(Sample { frame, level })
}

impl EditorView {
    pub(super) fn begin_gain_brush(
        &mut self,
        x: f32,
        y: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((track, lane)) = self.visible_lane_at(x, y) else {
            return;
        };
        let Some(tool) = self.interaction.gain_brush.armed else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        let Some(origin) = sample(x, y, lane, viewport) else {
            return;
        };
        let drag = Drag {
            tool,
            generation: self.project_generation,
            revision: state.revision,
            viewport,
            track,
            lane,
            origin,
            tip: origin,
            path: vec![origin],
        };
        if !drag.current(self) {
            return;
        }
        self.focus.focus(window);
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        if window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            CursorStyle::Crosshair,
            move |event, window, cx| {
                let release = event
                    .downcast_ref::<MouseUpEvent>()
                    .filter(|e| e.button == MouseButton::Left);
                let Some(pos) = event
                    .downcast_ref::<MouseMoveEvent>()
                    .map(|e| e.position)
                    .or_else(|| release.map(|e| e.position))
                else {
                    return;
                };
                let _ = owner.update(cx, |v, cx| {
                    let Some(mut drag) = v.interaction.gain_brush.drag.take() else {
                        return;
                    };
                    cx.notify();
                    if !v.focus.is_focused(window) || !drag.current(v) {
                        return;
                    }
                    let Some(p) = sample(pos.x.into(), pos.y.into(), drag.lane, drag.viewport)
                    else {
                        return;
                    };
                    drag.extend(p);
                    if release.is_none() {
                        v.interaction.gain_brush.drag = Some(drag);
                        return;
                    }
                    let Some(state) = &v.state else { return };
                    match paint::command(&state.project, drag.track, &drag.path) {
                        Ok(Some(command)) => {
                            v.enqueue(Request::Edit(Command::from(command)));
                        }
                        Ok(None) => (),
                        Err(error) => v.error = Some(error.0.into()),
                    }
                });
            },
            move |_, cx| {
                let _ = cancelled.update(cx, |v, cx| {
                    if v.interaction.gain_brush.cancel() {
                        cx.notify()
                    }
                });
            },
            cx,
        ) {
            self.interaction.gain_brush.drag = Some(drag);
            cx.notify();
        }
    }

    pub(super) fn gain_brush_layer(&self, cx: &Context<Self>) -> Option<Div> {
        let brush = &self.interaction.gain_brush;
        if brush.armed.is_none() && !brush.held() {
            return None;
        }
        let owner = cx.entity();
        Some(
            div()
                .absolute()
                .inset_0()
                .cursor(CursorStyle::Crosshair)
                .child(
                    canvas(
                        |_, _, _| (),
                        move |_, _, window, cx| {
                            let v = owner.read(cx);
                            let Some(d) = v
                                .interaction
                                .gain_brush
                                .drag
                                .as_ref()
                                .filter(|d| v.focus.is_focused(window) && d.current(v))
                            else {
                                return;
                            };
                            window.renew_pointer_capture(owner.entity_id(), CursorStyle::Crosshair);
                            let (label, position) = d.paint(window, cx);
                            let _ = label.paint(position, px(14.), window, cx);
                        },
                    )
                    .absolute()
                    .inset_0(),
                ),
        )
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
