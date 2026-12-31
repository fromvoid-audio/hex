//! All rows use the same beat displacement and display-space transformation.
use super::super::transform_box::{BoxGeometry, Handle};
use super::*;
use crate::editor::{gain_lane, musical_time::SnapGrid};
use gpui::{CursorStyle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent};

pub(in super::super) struct Drag {
    pub(super) preview: Vec<Curve>,
    revision: u64,
    original: Span,
    curves: Vec<Curve>,
    rect: [f32; 4],
    viewport: Viewport,
    handle: Option<Handle>,
    origin: [f32; 2],
}

impl Drag {
    fn cursor(&self) -> CursorStyle {
        self.handle.map_or(CursorStyle::ClosedHand, Handle::cursor)
    }

    fn destination(&self, project: &Project, grid: SnapGrid, x: f32) -> Option<Span> {
        let mut dest = self.original.clone();
        let beat = |x: f32| {
            super::super::paint::pointer_beat(
                project,
                grid,
                self.viewport,
                self.rect,
                x.clamp(self.rect[0], self.rect[0] + self.rect[2]),
            )
        };
        match self.handle {
            Some(Handle::LeftCenter) => dest.start = beat(x)?,
            Some(Handle::RightCenter) => dest.end = beat(x)?,
            Some(_) => (),
            None => {
                let delta = i128::from(beat(x)?.raw()) - i128::from(beat(self.origin[0])?.raw());
                let start = (i128::from(dest.start.raw()) + delta).max(0);
                dest = dest.at(BeatTime::from_raw(start.try_into().ok()?))?;
            }
        }
        (dest.start < dest.end).then_some(dest)
    }

    fn value(&self, beat: BeatTime, original: f32, y: f32) -> f32 {
        let amount =
            (beat.raw() - self.original.start.raw()) as f32 / self.original.duration() as f32;
        let delta = (self.origin[1] - y) / (self.rect[3] - 8.).max(1.);
        let weight = match self.handle {
            Some(Handle::TopLeft | Handle::BottomLeft) => 1. - amount,
            Some(Handle::TopRight | Handle::BottomRight) => amount,
            _ => 1.,
        };
        match self.handle {
            None => original + delta,
            Some(Handle::TopLeft | Handle::TopCenter | Handle::TopRight) => {
                original * (1. + delta * weight).max(0.)
            }
            Some(Handle::BottomLeft | Handle::BottomCenter | Handle::BottomRight) => {
                1. - (1. - original) * (1. - delta * weight).max(0.)
            }
            Some(_) => original,
        }
        .clamp(0., 1.)
    }

    fn update(&self, lanes: &Lanes, dest: &Span, y: f32) -> Option<Vec<Curve>> {
        let time = |beat: BeatTime| {
            let offset = u128::from(beat.raw() - self.original.start.raw())
                * u128::from(dest.duration())
                / u128::from(self.original.duration());
            BeatTime::from_raw(dest.start.raw() + offset as u64)
        };
        let change_values =
            (y - self.origin[1]).abs() > 1.5 && !self.handle.is_some_and(Handle::is_horizontal);
        let mut curves = self.curves.clone();
        for curve in &mut curves {
            match curve {
                Curve::Device(target, points) => {
                    let entry = lanes.entry(*target)?;
                    for p in points.iter_mut().filter(|p| self.original.contains(p.beat)) {
                        if change_values {
                            let display =
                                self.value(p.beat, entry.display_position(p.value.get()), y);
                            p.value = AutomationValue::new(
                                entry.quantize(entry.canonical_from_display(display)?)?,
                            )
                            .ok()?;
                        }
                        p.beat = time(p.beat);
                    }
                    points.sort_by_key(|p| p.beat);
                    if points.windows(3).any(|p| p[0].beat == p[2].beat) {
                        return None;
                    }
                }
                Curve::Volume(_, points) => {
                    for p in points.iter_mut().filter(|p| self.original.contains(p.beat)) {
                        if change_values {
                            let map = |gain| {
                                gain_lane::gain_from_display_position(self.value(
                                    p.beat,
                                    gain_lane::gain_display_position(gain),
                                    y,
                                ))
                            };
                            p.gain = map(p.gain);
                            p.incoming_gain = p.incoming_gain.map(map);
                        }
                        p.beat = time(p.beat);
                    }
                    points.sort_by_key(|p| p.beat);
                    if points.windows(2).any(|p| p[0].beat == p[1].beat) {
                        return None;
                    }
                }
            }
        }
        Some(curves)
    }
}

impl Group {
    pub(in crate::editor) fn paint_handles(
        &self,
        lane: Lane,
        bounds: Bounds<Pixels>,
        [left, right]: [f32; 2],
        window: &mut Window,
        owner: gpui::EntityId,
        theme: theme::ActiveTheme,
    ) {
        if self
            .span
            .as_ref()
            .is_none_or(|s| s.lanes.len() < 2 || !s.lanes.contains(&lane))
        {
            return;
        }
        if let Some(drag) = &self.drag {
            window.renew_pointer_capture(owner, drag.cursor());
        }
        let rect = [
            bounds.left().into(),
            bounds.top().into(),
            bounds.size.width.into(),
            bounds.size.height.into(),
        ];
        let Some(geom) = BoxGeometry::resting(left, right, rect) else {
            return;
        };
        for handle in Handle::ALL {
            if !geom.show_center_horizontal()
                && matches!(handle, Handle::TopCenter | Handle::BottomCenter)
            {
                continue;
            }
            let [x, y] = geom.handle_position(handle);
            window.paint_quad(gpui::fill(
                Bounds::new(point(px(x - 3.), px(y - 3.)), size(px(6.), px(6.))),
                rgb(theme.color(theme::PaletteRole::Primary)),
            ));
        }
    }

    pub(in crate::editor) fn cancel_drag(&mut self) -> bool {
        if let Some(drag) = self.drag.take() {
            self.span = Some(drag.original);
            return true;
        }
        false
    }
}

impl EditorView {
    pub(in crate::editor) fn begin_group_transform(
        &mut self,
        lane: Lane,
        viewport: Viewport,
        rect: [f32; 4],
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let group = &self.tracks.automation_view.devices.group;
        let Some(span) = group
            .span
            .as_ref()
            .filter(|s| s.lanes.len() > 1 && s.lanes.contains(&lane) && s.start < s.end)
        else {
            return false;
        };
        let Some(state) = &self.state else {
            return false;
        };
        let x = |beat| {
            state.project.tempo_map().beat_to_frame(beat).ok().map(|f| {
                rect[0]
                    + ((f as f64 - viewport.start as f64) / viewport.length.max(1) as f64) as f32
                        * rect[2]
            })
        };
        let Some(geom) = x(span.start)
            .zip(x(span.end))
            .and_then(|(l, r)| BoxGeometry::resting(l, r, rect))
        else {
            return false;
        };
        let origin = [event.position.x.into(), event.position.y.into()];
        let handle = geom.hit_test(origin, rect);
        if handle.is_none() && !(geom.x_left..geom.x_right).contains(&origin[0]) {
            return false;
        }
        let curves = span
            .lanes
            .iter()
            .map(|lane| Curve::read(*lane, &state.project, self.project_generation))
            .collect::<Result<Vec<_>, _>>();
        let curves = match curves {
            Ok(curves) => curves,
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
                return true;
            }
        };
        let drag = Drag {
            preview: curves.clone(),
            curves,
            revision: state.revision,
            original: span.clone(),
            rect,
            viewport,
            handle,
            origin,
        };
        let owner = cx.entity().downgrade();
        let cancel = owner.clone();
        if window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            drag.cursor(),
            move |event, _, cx| {
                let (pos, free, done) = if let Some(e) = event.downcast_ref::<MouseMoveEvent>() {
                    (e.position, e.modifiers.secondary(), false)
                } else if let Some(e) = event
                    .downcast_ref::<MouseUpEvent>()
                    .filter(|e| e.button == MouseButton::Left)
                {
                    (e.position, e.modifiers.secondary(), true)
                } else {
                    return;
                };
                let _ = owner.update(cx, |view, cx| {
                    view.move_group_transform([pos.x.into(), pos.y.into()], free, done);
                    cx.notify();
                });
            },
            move |_, cx| {
                let _ = cancel.update(cx, |view, cx| {
                    view.tracks.automation_view.devices.group.cancel_drag();
                    cx.notify();
                });
            },
            cx,
        ) {
            self.tracks.automation_view.devices.group.drag = Some(drag);
            self.focus.focus(window);
            cx.notify();
        }
        true
    }

    fn move_group_transform(&mut self, pos: [f32; 2], free: bool, done: bool) {
        let lanes = &mut self.tracks.automation_view.devices;
        let Some(mut drag) = lanes.group.drag.take() else {
            return;
        };
        let Some(state) = self.state.as_ref().filter(|s| s.revision == drag.revision) else {
            return;
        };
        let grid = self.timeline_nav.snap_grid.with_platform_modifier(free);
        if (pos[0] - drag.origin[0])
            .abs()
            .max((pos[1] - drag.origin[1]).abs())
            < 2.
        {
            drag.preview.clone_from(&drag.curves);
            lanes.group.span = Some(drag.original.clone());
        } else if let Some(dest) = drag.destination(&state.project, grid, pos[0])
            && let Some(preview) = drag.update(lanes, &dest, pos[1])
        {
            drag.preview = preview;
            lanes.group.span = Some(dest);
        }
        if !done {
            lanes.group.drag = Some(drag);
        } else {
            let dest = lanes.group.span.replace(drag.original);
            if drag.preview != drag.curves
                && let Err(error) = self.commit_group(drag.preview, dest, None)
            {
                self.error = Some(error.into());
            }
        }
    }
}
