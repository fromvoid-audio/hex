use super::*;
use crate::editor::{EditorMode, drag::LaneBounds};
use gpui::{MouseDownEvent, Window};

/// Lock a gesture to its initial occurrence so crossing a seam never jumps
/// the pointer back to the start of the loop.
#[derive(Clone, Copy)]
pub(in crate::editor::audio_event_editor) struct Mapping {
    lane: LaneBounds,
    viewport: Viewport,
    cycle: geometry::Cycle,
}

fn pointer_frame(lane: LaneBounds, viewport: Viewport, x: f32) -> u64 {
    let fraction = ((x - lane.left) / lane.width).clamp(0., 1.);
    viewport
        .start
        .saturating_add((f64::from(fraction) * viewport.length as f64).round() as u64)
}

impl Mapping {
    pub(in crate::editor::audio_event_editor) fn position(
        self,
        view: &EditorView,
        x: f32,
        platform: bool,
    ) -> Option<u64> {
        self.at_frame(view, pointer_frame(self.lane, self.viewport, x), platform)
    }
    pub(in crate::editor::audio_event_editor) fn snap(
        self,
        view: &EditorView,
        pos: u64,
        platform: bool,
    ) -> Option<u64> {
        let project = &view.state.as_ref()?.project;
        let clip = project.clip(view.selected_clip?)?;
        let p = AudioViewProjection::new(clip, project.tempo_map()).ok()?;
        self.at_frame(view, self.cycle.frame(&p, pos)?, platform)
    }
    fn at_frame(self, view: &EditorView, frame: u64, platform: bool) -> Option<u64> {
        let project = &view.state.as_ref()?.project;
        let clip = project.clip(view.selected_clip?)?;
        let p = AudioViewProjection::new(clip, project.tempo_map()).ok()?;
        let frame = view
            .timeline_nav
            .snap_grid
            .with_platform_modifier(platform)
            .snap_frame(project, frame, self.viewport, self.lane.width)?;
        let (start, end) = p.outer_frame_bounds();
        let elapsed = p.elapsed_at_frame(frame.clamp(start, end)).ok()?;
        let (a, b) = content_bounds(&clip.audio_event_root());
        Some(self.cycle.root(elapsed).clamp(i128::from(a), i128::from(b)) as u64)
    }
}

impl EditorView {
    pub(in crate::editor) fn arranged_event_press(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.mode != EditorMode::Arrangement
            || self.tracks.automation_view.enabled
            || (event.click_count != 2 && self.audio_detail.event.inline.is_none())
        {
            return false;
        }
        let (x, y) = (f32::from(event.position.x), f32::from(event.position.y));
        let Some((track, lane)) = self.visible_lane_at(x, y) else {
            return false;
        };
        let id = self.visible_clip_at_pointer(track, x, y).filter(|id| {
            self.state
                .as_ref()
                .is_some_and(|s| s.project.clip(*id).is_some())
        });
        let open = id.is_some_and(|id| self.open_event_clip(id).is_some());
        if !open && self.audio_detail.event.inline.take().is_some() {
            self.focus.focus(window);
            cx.notify();
        }
        let Some(id) = id else { return false };
        if y < lane.top + CLIP_NAME_HEIGHT {
            if event.click_count != 2 || self.edit_pending() || self.clip_name_is_editing(id) {
                return false;
            }
            if open {
                self.audio_detail.event.inline = None;
                self.focus.focus(window);
            } else {
                self.select_clip_header(track, id, event.modifiers, window, cx);
                if self.selected_clip != Some(id) {
                    return true;
                }
                self.audio_detail.event.retained_ancestors.clear();
                self.audio_detail.event.source_view = false;
                self.sync_audio_navigation();
                let focus = cx.focus_handle();
                focus.focus(window);
                self.audio_detail.event.inline = Some(Inline { focus, drag: None });
            }
            cx.notify();
            return true;
        }
        if !open {
            return false;
        }
        self.sync_audio_navigation();
        if !self.edit_pending() && self.event_context_current() {
            self.begin_inline_event(event, lane, window, cx);
        }
        true
    }

    fn begin_inline_event(
        &mut self,
        event: &MouseDownEvent,
        lane: LaneBounds,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<()> {
        let state = self.state.as_ref()?;
        let clip = state.project.clip(self.selected_clip?)?;
        let viewport = self.visible_viewport(state.timeline_frames);
        let p = AudioViewProjection::new(clip, state.project.tempo_map()).ok()?;
        let (start, end) = p.outer_frame_bounds();
        let (x, y) = (f32::from(event.position.x), f32::from(event.position.y));
        let frame = pointer_frame(lane, viewport, x).clamp(start, end - 1);
        let raw = p.root_position_for_frame(frame).ok()??;
        let events = clip.editable_audio_events_view().ok()?;
        let layout = geometry::layout(
            &p,
            &events.events,
            start.max(viewport.start)..end.min(viewport.end()?),
        )?;
        let hit = layout.spans.iter().find(|s| s.frames.contains(&frame));
        let elapsed = p.elapsed_at_frame(frame).ok()?;
        let cycle = hit.map(|s| s.cycle).or_else(|| {
            layout.cycles.into_iter().find(|c| {
                let pos = c.root(elapsed) - i128::from(c.reversed);
                (i128::from(c.start)..i128::from(c.end)).contains(&pos)
            })
        })?;
        let map = Mapping {
            lane,
            viewport,
            cycle,
        };
        let position = map.position(self, x, event.modifiers.secondary())?;
        let kind = if let Some(s) = hit.filter(|_| y < lane.top + 2. * CLIP_NAME_HEIGHT + 1.) {
            let width =
                (s.frames.end - s.frames.start) as f32 / viewport.length as f32 * lane.width;
            let grip = crate::editor::trim::handle_width(width);
            let dx = (frame - s.frames.start) as f32 / viewport.length as f32 * lane.width;
            let (leading, trailing) = if cycle.reversed {
                (width - dx, dx)
            } else {
                (dx, width - dx)
            };
            if s.leading && leading < grip {
                Kind::Leading(s.event)
            } else if s.trailing && trailing < grip {
                Kind::Trailing(s.event)
            } else if event.modifiers.shift || event.modifiers.secondary() {
                Kind::Header {
                    event: s.event,
                    modifiers: event.modifiers,
                    limits: None,
                }
            } else {
                Kind::Move {
                    event: s.event,
                    limits: None,
                    duplicate: event.modifiers.alt,
                }
            }
        } else {
            Kind::Select
        };
        self.open_event_clip(clip.id())?.focus.focus(window);
        if !self.capture_audio_event_pointer(kind, window, cx) {
            return None;
        }
        self.advance_audio_event_selection_intent();
        let editor = &mut self.audio_detail.event;
        editor.inline.as_mut()?.drag = Some(map);
        editor.retained_selection = None;
        if matches!(kind, Kind::Select) {
            editor.range = Some((position, position));
            editor.select_only(None);
        } else if !matches!(kind, Kind::Header { .. }) {
            editor.focus_event(hit?.event.id);
        }
        editor.cursor = position;
        editor.gesture = Some(Gesture {
            anchor: if matches!(kind, Kind::Select) || event.modifiers.shift {
                position
            } else {
                raw
            },
            pointer_x: x,
            origin_x: x,
            moved: false,
            kind,
            placement: None,
            operation: None,
        });
        cx.notify();
        Some(())
    }
}
