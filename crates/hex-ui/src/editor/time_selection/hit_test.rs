//! Arrangement lane and clip handle pointer hit-testing for time selection.

use super::*;

impl EditorView {
    pub(in super::super) fn visible_lane_at(
        &self,
        x: f32,
        y: f32,
    ) -> Option<(TrackId, super::super::drag::LaneBounds)> {
        if !self.arrangement_body_contains_y(y) {
            return None;
        }
        let state = self.state.as_ref()?;
        let (track, lane) = self
            .timeline_caches
            .drag_lanes
            .iter()
            .filter(|(track, _)| {
                self.arrangement_track_visible(**track)
                    && self.timeline_caches.drag_lane_epochs.get(track)
                        == Some(&self.timeline_caches.drag_layout_generation)
            })
            .find(|(_, lane)| lane_contains(x, y, **lane))?;
        state.project.track(*track)?;
        Some((*track, *lane))
    }

    /// Explicit controls win; ordinary headers yield only to double-press painting.
    pub(in super::super) fn clip_handle_at_pointer(
        &self,
        track: TrackId,
        x: f32,
        y: f32,
        viewport: super::super::viewport::Viewport,
        painting: bool,
    ) -> bool {
        let (ordinary, priority, _, _) = self.clip_pointer_handles(
            track,
            x,
            y,
            viewport,
            self.interaction.option_held,
            !painting,
        );
        ordinary || priority
    }
    /// Hit the topmost painted clip body using the same bounds as its controls.
    pub(in super::super) fn visible_clip_at_pointer(
        &self,
        track: TrackId,
        x: f32,
        y: f32,
    ) -> Option<ClipId> {
        let state = self.state.as_ref()?;
        let viewport = self.visible_viewport(state.timeline_frames);
        self.clip_pointer_handles(track, x, y, viewport, false, true)
            .3
    }

    pub(in super::super) fn pointer_hits_priority_clip_control(
        &self,
        x: f32,
        y: f32,
        option: bool,
        scale: f32,
    ) -> bool {
        let Some((track, lane)) = self.visible_lane_at(x, y) else {
            return false;
        };
        // Yield capture to the automation surface before a slide or double
        // click can act on the underlying clip, even with no curve selected.
        if self.tracks.automation_view.enabled && y >= lane.top + header_hit_height(lane.height) {
            return true;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        self.clip_pointer_handles_with_query(
            track,
            ClipHandleQuery {
                x,
                y,
                viewport: self.visible_viewport(state.timeline_frames),
                option,
                include_header: true,
                scale,
            },
        )
        .1
    }

    /// Resolve the cursor shown over an unlocked time-selection move handle so
    /// priority top-rail loop controls (Option-repeat right edge and
    /// first-boundary loop handle) keep their interactive cursor affordance.
    pub(super) fn time_selection_handle_cursor(
        &self,
        x: f32,
        y: f32,
        scale: f32,
    ) -> gpui::CursorStyle {
        if self.arrangement_range_override_held() {
            return gpui::CursorStyle::OpenHand;
        }
        let Some((track, _)) = self.visible_lane_at(x, y) else {
            return gpui::CursorStyle::OpenHand;
        };
        let Some(state) = self.state.as_ref() else {
            return gpui::CursorStyle::OpenHand;
        };
        let (_, _, loop_cursor, _) = self.clip_pointer_handles_with_query(
            track,
            ClipHandleQuery {
                x,
                y,
                viewport: self.visible_viewport(state.timeline_frames),
                option: self.interaction.option_held,
                include_header: true,
                scale,
            },
        );
        loop_cursor.unwrap_or(gpui::CursorStyle::OpenHand)
    }

    /// Ordinary headers/trim edges may yield to a selected time range; visible
    /// fade and loop controls and an eligible Option-repeat edge take priority.
    /// Returns ordinary hit, priority hit, priority loop cursor, and topmost clip.
    pub(super) fn clip_pointer_handles(
        &self,
        track: TrackId,
        x: f32,
        y: f32,
        viewport: super::super::viewport::Viewport,
        option: bool,
        include_header: bool,
    ) -> (bool, bool, Option<gpui::CursorStyle>, Option<ClipId>) {
        self.clip_pointer_handles_with_query(
            track,
            ClipHandleQuery {
                x,
                y,
                viewport,
                option,
                include_header,
                scale: 1.0,
            },
        )
    }

    fn clip_pointer_handles_with_query(
        &self,
        track: TrackId,
        query: ClipHandleQuery,
    ) -> (bool, bool, Option<gpui::CursorStyle>, Option<ClipId>) {
        let ClipHandleQuery {
            x,
            y,
            viewport,
            option,
            include_header,
            scale,
        } = query;
        let Some(state) = self.state.as_ref() else {
            return (true, false, None, None);
        };
        let Some(track) = state.project.track(track) else {
            return (true, false, None, None);
        };
        let Some(lane) = self.timeline_caches.drag_lanes.get(&track.id()) else {
            return (true, false, None, None);
        };
        let Some(viewport_end) = viewport.end().filter(|_| viewport.length > 0) else {
            return (true, false, None, None);
        };
        let snap = |val: f64| {
            let s = f64::from(scale.max(1.0));
            ((val * s).round() / s) as f32
        };
        let loop_cursor_for = |repeat: bool, boundary: bool| {
            if repeat {
                Some(gpui::CursorStyle::Loop)
            } else if boundary {
                Some(gpui::CursorStyle::ResizeLeftRight)
            } else {
                None
            }
        };
        let handle_hit = |start: u64, end: u64| {
            let visible_start = start.max(viewport.start);
            let visible_end = end.min(viewport_end);
            if visible_start >= visible_end {
                return None;
            }
            let left_frac = (visible_start - viewport.start) as f64 / viewport.length as f64;
            let width_frac = (visible_end - visible_start) as f64 / viewport.length as f64;
            let raw_left = f64::from(lane.left) + left_frac * f64::from(lane.width);
            let raw_right = f64::from(lane.left) + (left_frac + width_frac) * f64::from(lane.width);
            let raw_width = super::super::trim::rendered_clip_width(lane.width, width_frac);
            let left = snap(raw_left);
            let right = snap(raw_right);
            let width = if raw_width <= 0.0 {
                0.0
            } else {
                (right - left).max(1.0 / scale.max(1.0))
            };
            if x < left || x > left + width {
                return None;
            }
            // Edge trim strips only cover the header rail (the whole row when
            // it is header-only); below that the edge is ordinary body.
            let edge = super::super::trim::handle_width(width);
            let on_edge = (visible_start == start && x < left + edge)
                || (visible_end == end && x >= left + width - edge);
            let in_edge_rail = y < lane.top + super::super::trim::edge_trim_height(lane.height);
            let repeat_edge = on_edge && in_edge_rail;
            Some((
                (include_header && y < lane.top + header_hit_height(lane.height)) || repeat_edge,
                repeat_edge,
            ))
        };
        // MIDI is drawn after audio; later clips cover earlier clips of each kind.
        // A visible body must win over any obscured header or resize edge.
        track
            .midi_clips()
            .iter()
            .rev()
            .find_map(|clip| {
                if !self.arrangement_clip_visible(clip.id()) {
                    return None;
                }
                let preview = state.midi_preview.get(clip.id())?;
                handle_hit(preview.frame_start, preview.frame_end).map(|(ordinary, repeat_edge)| {
                    let repeat = option
                        && repeat_edge
                        && super::super::trim::loop_handles::midi_repeat_available(clip);
                    let boundary = super::super::trim::loop_handles::midi_controls(
                        clip,
                        &state.project,
                        *lane,
                        viewport,
                    )
                    .is_some_and(|c| c.hit(x, y));
                    (
                        ordinary,
                        repeat || boundary,
                        loop_cursor_for(repeat, boundary),
                        Some(clip.id()),
                    )
                })
            })
            .or_else(|| {
                track.clips().iter().rev().find_map(|clip| {
                    if !self.arrangement_clip_visible(clip.id()) {
                        return None;
                    }
                    let end = clip.start().checked_add(clip.duration())?;
                    handle_hit(clip.start(), end).map(|(ordinary, repeat_edge)| {
                        let repeat = option
                            && repeat_edge
                            && super::super::trim::loop_handles::audio_repeat_available(
                                clip,
                                &state.project,
                            );
                        let boundary = super::super::trim::loop_handles::audio_controls(
                            clip,
                            &state.project,
                            *lane,
                            viewport,
                        )
                        .is_some_and(|c| c.hit(x, y));
                        (
                            ordinary,
                            repeat
                                || boundary
                                || self.fade_handle_hit(track.id(), clip, x, y, viewport),
                            loop_cursor_for(repeat, boundary),
                            Some(clip.id()),
                        )
                    })
                })
            })
            .unwrap_or((false, false, None, None))
    }
}

#[derive(Clone, Copy)]
struct ClipHandleQuery {
    x: f32,
    y: f32,
    viewport: super::super::viewport::Viewport,
    option: bool,
    include_header: bool,
    scale: f32,
}

pub(super) fn lane_contains(x: f32, y: f32, lane: super::super::drag::LaneBounds) -> bool {
    super::super::arrangement::timeline_x_in_bounds_or_buffer(x, lane.left, lane.width)
        && y.is_finite()
        && lane.top.is_finite()
        && lane.height.is_finite()
        && lane.height > 0.0
        && y >= lane.top
        && y < lane.top + lane.height - 1.0
}
