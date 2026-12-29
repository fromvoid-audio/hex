//! Shared pointer gestures in original recording or reference frames.
//! Media ownership, playback and storing a loop stay with each panel.
use super::EditorView;
use gpui::{
    Bounds, Context, Div, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, ScrollDelta, ScrollWheelEvent, Stateful, prelude::*, px,
};

pub(super) const EDGE_HIT_PX: f32 = 8.;
const DRAG_THRESHOLD_PX: f32 = 4.;
pub(super) const GRIP_HEIGHT: f32 = 6.;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Range {
    pub(super) start: u64,
    pub(super) end: u64,
}
impl Range {
    pub(super) fn full(frames: u64) -> Self {
        Self {
            start: 0,
            end: frames,
        }
    }
    pub(super) fn frames(self) -> u64 {
        self.end - self.start
    }
    pub(super) fn between(a: u64, b: u64, frames: u64) -> Self {
        let start = a.min(b).min(frames - 1);
        let end = a.max(b).clamp(start + 1, frames);
        Self { start, end }
    }
    pub(super) fn zoom(self, frame: u64, frames: u64, inward: bool) -> Self {
        let len = if inward {
            (self.frames() / 2).max(2).min(frames)
        } else {
            self.frames().saturating_mul(2).min(frames)
        };
        let start = frame.saturating_sub(len / 2).min(frames - len);
        Self {
            start,
            end: start + len,
        }
    }
    pub(super) fn pan(self, frame: u64, frames: u64) -> Self {
        let len = self.frames();
        let start = frame.saturating_sub(len / 2).min(frames - len);
        Self {
            start,
            end: start + len,
        }
    }
    pub(super) fn slide(self, anchor: u64, to: u64, frames: u64, stepped: bool) -> Self {
        let len = self.frames();
        let delta = i128::from(to) - i128::from(anchor);
        let step = i128::from(len);
        let delta = if stepped {
            ((delta.abs() + step / 2) / step) * step * delta.signum()
        } else {
            delta
        };
        let requested = i128::from(self.start) + delta;
        let start = requested.clamp(0, i128::from(frames - len)) as u64;
        if stepped && i128::from(start) != requested {
            return self;
        }
        Self {
            start,
            end: start + len,
        }
    }
}

impl Range {
    pub(super) fn zoom_at(self, frame: u64, frames: u64, inward: bool, minimum: u64) -> Self {
        let span = self.frames().max(1);
        let len = if inward {
            (span / 2).max(minimum.min(frames))
        } else {
            span.saturating_mul(2).min(frames)
        };
        let anchor = frame.clamp(self.start, self.end);
        let offset = ((anchor - self.start) as f64 / span as f64 * len as f64).round() as u64;
        let start = anchor.saturating_sub(offset).min(frames - len);
        Self {
            start,
            end: start + len,
        }
    }
    fn shifted(self, origin: u64, fraction: f64, frames: u64) -> Self {
        let len = self.frames().min(frames);
        let shift = (len as f64 * fraction).round() as i64;
        let start = origin.saturating_add_signed(shift).min(frames - len);
        Self {
            start,
            end: start + len,
        }
    }
}

pub(super) fn frame_at(view: Range, bounds: Bounds<Pixels>, point: Point<Pixels>) -> u64 {
    let fraction = (f64::from(f32::from(point.x - bounds.left()))
        / f64::from(f32::from(bounds.size.width)))
    .clamp(0., 1.);
    view.start + (fraction * view.frames() as f64).round() as u64
}
pub(super) fn x_at(view: Range, bounds: Bounds<Pixels>, frame: u64) -> Pixels {
    let fraction = (frame.clamp(view.start, view.end) - view.start) as f64 / view.frames() as f64;
    bounds.left() + bounds.size.width * fraction as f32
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Drag {
    Pending {
        anchor: u64,
        x: Pixels,
        root: u64,
    },
    Draw {
        anchor: u64,
        root: u64,
    },
    Resize {
        anchor: u64,
        range: Range,
        left: bool,
    },
    Slide {
        anchor: u64,
        range: Range,
    },
}
#[derive(Default)]
pub(super) struct Gestures {
    pub(super) drag: Option<Drag>,
    pub(super) pan_anchor: Option<(Pixels, u64)>,
}

pub(super) enum Input<'a> {
    Down(&'a MouseDownEvent),
    Drag(MouseButton, Point<Pixels>, Modifiers, bool),
    Wheel(&'a ScrollWheelEvent),
}

pub(super) enum Action {
    View(Range),
    Seek(u64),
    Region {
        range: Range,
        drawing: bool,
        release: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Reference,
    Take,
}
pub(super) struct Timeline {
    pub(super) bounds: Bounds<Pixels>,
    pub(super) frames: u64,
    pub(super) view: Range,
    pub(super) region: Option<Range>,
    pub(super) mode: Mode,
}

impl Timeline {
    fn hit(&self, event: &MouseDownEvent) -> Drag {
        let at = event.position;
        let anchor = frame_at(self.view, self.bounds, at);
        if let Some(range) = self.region {
            let distance = |frame| {
                if (self.view.start..=self.view.end).contains(&frame) {
                    f32::from(x_at(self.view, self.bounds, frame) - at.x).abs()
                } else {
                    f32::INFINITY
                }
            };
            let left = distance(range.start);
            let right = distance(range.end);
            if left.min(right) <= EDGE_HIT_PX {
                return Drag::Resize {
                    anchor,
                    range,
                    left: left <= right,
                };
            }
            let slide = match self.mode {
                Mode::Reference => event.modifiers.shift,
                Mode::Take => event.modifiers.alt,
            };
            if (range.start..range.end).contains(&anchor)
                && (slide || at.y >= self.bounds.bottom() - px(GRIP_HEIGHT))
            {
                return Drag::Slide { anchor, range };
            }
        }
        Drag::Pending {
            anchor,
            x: at.x,
            root: self.region.map_or(0, |r| r.start),
        }
    }
}

impl Gestures {
    /// Snap is supplied by the take's captured tempo map. Reference edits
    /// retain exact frame precision. Only a pending body click can seek.
    pub(super) fn update(
        &mut self,
        timeline: Timeline,
        event: Input<'_>,
        snap: impl Fn(u64, u64) -> u64,
    ) -> Option<Action> {
        let Timeline {
            bounds,
            frames,
            view,
            mode,
            ..
        } = timeline;
        if frames == 0 || view.end <= view.start || bounds.size.width <= px(1.) {
            return None;
        }
        let (position, modifiers, release) = match event {
            Input::Down(event) => {
                if self.pan_anchor.is_none() && self.drag.is_none() {
                    match event.button {
                        MouseButton::Middle => {
                            self.pan_anchor = Some((event.position.x, view.start))
                        }
                        MouseButton::Left => self.drag = Some(timeline.hit(event)),
                        _ => {}
                    }
                }
                return None;
            }
            Input::Wheel(event) => {
                if self.pan_anchor.is_some() || self.drag.is_some() {
                    return None;
                }
                let (dx, dy) = match event.delta {
                    ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
                    ScrollDelta::Lines(l) => (l.x * 16., l.y * 16.),
                };
                if event.modifiers.shift || dx.abs() > dy.abs() {
                    let delta = if dx.abs() > dy.abs() { -dx } else { -dy };
                    return Some(Action::View(view.shifted(
                        view.start,
                        f64::from(delta) / 240.,
                        frames,
                    )));
                }
                let min = if mode == Mode::Take { 2 } else { 256 };
                return (dy.abs() > 0.5).then(|| {
                    Action::View(view.zoom_at(
                        frame_at(view, bounds, event.position),
                        frames,
                        dy > 0.,
                        min,
                    ))
                });
            }
            Input::Drag(MouseButton::Middle, at, _, release) => {
                let (x, origin) = self.pan_anchor?;
                if release {
                    self.pan_anchor = None;
                }
                return Some(Action::View(view.shifted(
                    origin,
                    f64::from((x - at.x) / bounds.size.width),
                    frames,
                )));
            }
            Input::Drag(MouseButton::Left, position, modifiers, release) => {
                (position, modifiers, release)
            }
            _ => return None,
        };
        let drag = self.drag?;
        if release {
            self.drag = None;
        }
        let frame = frame_at(view, bounds, position);
        let stepped = mode == Mode::Take && modifiers.alt;
        let snapped = |value, root| {
            if modifiers.shift || modifiers.alt {
                value
            } else {
                snap(value, root)
            }
        };
        let (range, drawing) = match drag {
            Drag::Pending { x, .. } if (position.x - x).abs() < px(DRAG_THRESHOLD_PX) => {
                return release.then(|| Action::Seek(frame.min(frames - 1)));
            }
            Drag::Pending { anchor, root, .. } | Drag::Draw { anchor, root } => {
                if !release {
                    self.drag = Some(Drag::Draw { anchor, root });
                }

                let (a, b) = (snapped(anchor, root), snapped(frame, root));
                (Range::between(a, b, frames), true)
            }
            Drag::Resize {
                anchor,
                range,
                left,
            } => {
                let edge = if left { range.start } else { range.end };
                let delta = i128::from(frame) - i128::from(anchor);
                let target = if stepped {
                    let step = i128::from(range.frames());
                    let value = i128::from(edge)
                        + ((delta.abs() + step / 2) / step) * step * delta.signum();
                    if (0..=i128::from(frames)).contains(&value) {
                        value as u64
                    } else {
                        edge
                    }
                } else {
                    snapped(
                        (i128::from(edge) + delta).clamp(0, i128::from(frames)) as u64,
                        range.start,
                    )
                };
                let new = if left && (!stepped || target < range.end) {
                    Range {
                        start: target.min(range.end - 1),
                        ..range
                    }
                } else if !left && (!stepped || target > range.start) {
                    Range {
                        end: target.max(range.start + 1).min(frames),
                        ..range
                    }
                } else {
                    range
                };
                (new, false)
            }
            Drag::Slide { anchor, range } => (range.slide(anchor, frame, frames, stepped), false),
        };
        Some(Action::Region {
            range,
            drawing,
            release,
        })
    }
}

pub(super) fn bind(
    mut body: Stateful<Div>,
    cx: &mut Context<EditorView>,
    handle: fn(&mut EditorView, Input<'_>, &mut Context<EditorView>),
) -> Stateful<Div> {
    for button in [MouseButton::Left, MouseButton::Middle] {
        body = body
            .on_mouse_down(
                button,
                cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    handle(view, Input::Down(event), cx);
                }),
            )
            .on_mouse_up(
                button,
                cx.listener(move |view, event: &MouseUpEvent, _, cx| {
                    handle(
                        view,
                        Input::Drag(button, event.position, event.modifiers, true),
                        cx,
                    );
                }),
            )
            .on_mouse_up_out(
                button,
                cx.listener(move |view, event: &MouseUpEvent, _, cx| {
                    handle(
                        view,
                        Input::Drag(button, event.position, event.modifiers, true),
                        cx,
                    );
                }),
            );
    }
    body.on_mouse_move(cx.listener(move |view, event: &MouseMoveEvent, _, cx| {
        if let Some(button) = event.pressed_button {
            handle(
                view,
                Input::Drag(button, event.position, event.modifiers, false),
                cx,
            );
        }
    }))
    .on_scroll_wheel(cx.listener(move |view, event: &ScrollWheelEvent, _, cx| {
        cx.stop_propagation();
        handle(view, Input::Wheel(event), cx);
    }))
}
