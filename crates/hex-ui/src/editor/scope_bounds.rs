//! Keyboard `[` / `]` scope boundary edits for Arrangement and MIDI/Audio clip editors.
//! Uses the hovered point when the pointer is over a visible scope bar, otherwise the
//! focused editor's cursor, respecting active grid snapping and preserving scope length
//! when the requested boundary crosses the opposite edge.
use super::{
    EditorMode, EditorView,
    audio_event_editor::{editor_bounds, event_grid_origin},
    midi_drag,
    midi_source_controls::SourceValues,
    midi_stroke::CanvasBounds,
};
use gpui::{Context, Window};
use hex_project::{AudioViewResizeOperation, BeatTime, LoopRegion};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScopeBoundaryEdge {
    Start,
    End,
}

/// Adjust `[current_start, current_end)` when setting `edge` to `target` within `[min_pos, max_pos]`.
/// When `target` reaches or crosses the opposite edge, pushes the entire scope while retaining
/// `current_end - current_start`, clamped to `[min_pos, max_pos]`.
pub(super) fn adjust_scope_range(
    current: (u64, u64),
    edge: ScopeBoundaryEdge,
    target: u64,
    min_pos: u64,
    max_pos: u64,
) -> Option<(u64, u64)> {
    let (current_start, current_end) = current;
    if current_start >= current_end || min_pos >= max_pos {
        return None;
    }
    let length = (current_end - current_start).min(max_pos - min_pos);
    let target = target.clamp(min_pos, max_pos);
    let (start, end) = match edge {
        ScopeBoundaryEdge::Start => {
            if target < current_end {
                (target, current_end)
            } else {
                let start = target.min(max_pos - length);
                (start, start + length)
            }
        }
        ScopeBoundaryEdge::End => {
            if target > current_start {
                (current_start, target)
            } else {
                let end = target.max(min_pos + length);
                (end - length, end)
            }
        }
    };
    (start < end).then_some((start, end))
}

/// Create a default `[start, end)` scope when no Arrangement loop region exists yet.
pub(super) fn default_scope_range(
    edge: ScopeBoundaryEdge,
    target: u64,
    default_length: u64,
    min_pos: u64,
    max_pos: u64,
) -> Option<(u64, u64)> {
    if default_length == 0 || min_pos >= max_pos {
        return None;
    }
    let length = default_length.min(max_pos - min_pos);
    let target = target.clamp(min_pos, max_pos);
    let (start, end) = match edge {
        ScopeBoundaryEdge::Start => {
            let start = target.min(max_pos - length);
            (start, start + length)
        }
        ScopeBoundaryEdge::End => {
            let end = target.max(min_pos + length);
            (end - length, end)
        }
    };
    (start < end).then_some((start, end))
}

fn default_arrangement_scope_length(project: &hex_project::Project, at_frame: u64) -> u64 {
    let fallback = u64::from(project.sample_rate().max(1)).saturating_mul(2);
    let Ok(beat) = project.tempo_map().frame_to_beat(at_frame) else {
        return fallback;
    };
    let meter = project.meter_map().meter_at(beat);
    let bar_raw = (4_u64.saturating_mul(BeatTime::ONE.raw())
        / u64::from(meter.denominator().max(1)))
    .saturating_mul(u64::from(meter.numerator().max(1)));
    let Some(end_raw) = beat.raw().checked_add(bar_raw) else {
        return fallback;
    };
    project
        .tempo_map()
        .beat_to_frame(BeatTime::from_raw(end_raw))
        .ok()
        .and_then(|end| end.checked_sub(at_frame))
        .filter(|&len| len > 0)
        .unwrap_or(fallback)
}

impl EditorView {
    pub(super) fn set_scope_boundary_key(
        &mut self,
        edge: ScopeBoundaryEdge,
        window: &Window,
        cx: &Context<Self>,
    ) {
        if !self.loop_shortcut_clear()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.device_panel.preset_dialog_open
            || window.context_stack().iter().any(|context| {
                context.contains("hex_text_editing")
                    || context.contains("hex_text_input")
                    || context.contains("hex_numeric_control")
            })
        {
            return;
        }
        let mouse = window.mouse_position();
        let mouse_valid = f32::from(mouse.x).is_finite() && f32::from(mouse.y).is_finite();

        // 1. Hovering a visible scope bar targets that scope bar at the hovered position.
        if mouse_valid
            && self.mode == EditorMode::Arrangement
            && let Some(bounds) = self.interaction.loop_rail_bounds.filter(|bounds| {
                super::arrangement::bounds_or_leading_buffer_contains(*bounds, mouse)
            })
        {
            self.set_arrangement_scope_boundary(edge, Some((bounds, f32::from(mouse.x))), cx);
            return;
        }

        let clip_detail_visible = self.audio_detail.clip_view_open && !self.device_panel.active;
        if mouse_valid && clip_detail_visible {
            if self.is_midi_detail_active()
                && let Some(bounds) = self
                    .midi_editor
                    .ruler
                    .loop_bounds
                    .filter(|bounds| bounds.contains(&mouse))
            {
                self.set_midi_clip_scope_boundary(edge, Some((bounds, f32::from(mouse.x))));
                return;
            }
            if !self.audio_detail.event.source_view
                && self.audio_loop_current()
                && let Some(bounds) = self
                    .audio_detail
                    .clip_loop
                    .audio_bounds()
                    .filter(|bounds| bounds.contains(&mouse))
            {
                self.set_audio_clip_scope_boundary(edge, Some((bounds, f32::from(mouse.x))));
                return;
            }
        }

        // 2. Otherwise use the focused editor's cursor.
        if clip_detail_visible && self.midi_editor.focus.is_focused(window) {
            self.set_midi_clip_scope_boundary(edge, None);
        } else if clip_detail_visible
            && !self.audio_detail.event.source_view
            && self.audio_detail.focus.is_focused(window)
        {
            self.set_audio_clip_scope_boundary(edge, None);
        } else if self.mode == EditorMode::Arrangement
            && (self.focus.is_focused(window) || self.track_header_focused(window))
        {
            self.set_arrangement_scope_boundary(edge, None, cx);
        }
    }

    fn is_midi_detail_active(&self) -> bool {
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(clip) = self.detail_clip_id() else {
            return false;
        };
        state.project.midi_clip(clip).is_some() || state.project.session_midi_clip(clip).is_some()
    }

    fn arrangement_scope_cursor_frame(&self) -> u64 {
        if let Some(cursor) = self
            .interaction
            .edit_cursor
            .filter(|cursor| cursor.generation == self.project_generation)
        {
            return cursor.frame;
        }
        if let Some(cursor) = self.valid_locked_play_start() {
            return cursor.frame;
        }
        self.audio_status()
            .map(|status| status.position.load(std::sync::atomic::Ordering::Acquire))
            .unwrap_or(self.audio_pub.offline_cursor)
    }

    fn set_arrangement_scope_boundary(
        &mut self,
        edge: ScopeBoundaryEdge,
        hover: Option<(gpui::Bounds<gpui::Pixels>, f32)>,
        cx: &Context<Self>,
    ) {
        let gates = self.loop_edit_gates();
        if gates.iter().any(|(_, active)| *active) {
            self.record_loop_refusal(cx, &gates, false);
            self.error = Some("finish the current edit before changing the scope".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        let (raw_frame, snap_width) = match hover {
            Some((bounds, x)) => {
                let left = f32::from(bounds.origin.x);
                let width = f32::from(bounds.size.width);
                let Some(frame) = super::seek::pointer_to_frame(x, left, width, viewport) else {
                    return;
                };
                (frame, width)
            }
            None => {
                let width = self
                    .interaction
                    .loop_rail_bounds
                    .map(|b| f32::from(b.size.width))
                    .filter(|w| w.is_finite() && *w > 0.0)
                    .unwrap_or(1000.0);
                (self.arrangement_scope_cursor_frame(), width)
            }
        };
        let Some(target) =
            self.timeline_nav
                .snap_grid
                .snap_frame(&state.project, raw_frame, viewport, snap_width)
        else {
            return;
        };
        let existing = state.project.loop_region();
        let next = match existing {
            Some(region) => {
                let Some((start, end)) =
                    adjust_scope_range((region.start(), region.end()), edge, target, 0, u64::MAX)
                else {
                    return;
                };
                LoopRegion::new(start, end, region.enabled())
            }
            None => {
                let default_len = default_arrangement_scope_length(&state.project, target);
                let Some((start, end)) =
                    default_scope_range(edge, target, default_len, 0, u64::MAX)
                else {
                    return;
                };
                LoopRegion::new(start, end, true)
            }
        };
        match next {
            Ok(region) if Some(region) != existing => {
                self.submit_loop_preview(self.project_generation, region);
            }
            Ok(_) => {}
            Err(error) => self.error = Some(error.0.into()),
        }
    }

    fn set_midi_clip_scope_boundary(
        &mut self,
        edge: ScopeBoundaryEdge,
        hover: Option<(gpui::Bounds<gpui::Pixels>, f32)>,
    ) {
        if self.edit_pending()
            || self.audio_detail.clip_loop.has_pending()
            || self.midi_editor.note_gesture.is_some()
            || self.midi_editor.group_gesture.is_some()
            || self.midi_editor.stroke.is_some()
            || self.midi_editor.ruler.held()
            || self.midi_editor.time_selection.gesture.is_some()
        {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(clip) = self.detail_clip_id() else {
            return;
        };
        let Some(values) = SourceValues::for_clip(&state.project, clip) else {
            return;
        };
        let arrangement = state.project.midi_clip(clip);
        let grid = self.midi_editor.snap_grid;
        let origin = values.source_start;

        let raw_beat = match hover {
            Some((bounds, x)) => {
                let b = CanvasBounds {
                    x: f32::from(bounds.origin.x),
                    y: f32::from(bounds.origin.y),
                    width: f32::from(bounds.size.width),
                    height: f32::from(bounds.size.height),
                };
                if !b.is_valid() {
                    return;
                }
                let Some(raw) = midi_drag::beat_at_point(
                    x,
                    [b.x, b.y, b.width, b.height],
                    self.midi_editor.piano_beat_start,
                    self.midi_editor.piano_beat_span.raw(),
                ) else {
                    return;
                };
                raw
            }
            None => self.midi_editor.marker.unwrap_or(values.source_start),
        };

        let (min_pos, max_pos) = if arrangement.is_some() && !values.looping {
            (
                values.loop_start.saturating_sub(values.arrangement_start),
                values
                    .loop_start
                    .saturating_add(u64::MAX - values.arrangement_start),
            )
        } else if arrangement.is_some() {
            (
                0,
                super::midi_scene::zoom_limit(values.source_length).max(values.loop_end),
            )
        } else {
            (0, values.source_length)
        };
        if min_pos >= max_pos {
            return;
        }
        let snapped = midi_drag::snap_signed_aligned(i128::from(raw_beat), grid, origin);
        let target = clamp_midi_target(snapped, min_pos, max_pos, grid, origin);

        let Some((new_start, new_end)) = adjust_scope_range(
            (values.loop_start, values.loop_end),
            edge,
            target,
            min_pos,
            max_pos,
        ) else {
            return;
        };
        if (new_start, new_end) == (values.loop_start, values.loop_end) {
            return;
        }

        if arrangement.is_some() {
            self.commit_midi_clip_scope_range(
                clip,
                BeatTime::from_raw(new_start),
                BeatTime::from_raw(new_end),
                values.looping,
            );
        } else {
            let mut next = values;
            next.loop_start = new_start;
            next.loop_end = new_end;
            if next.looping && next.source_start >= next.loop_end {
                next.source_start = next.loop_start;
            }
            self.commit_midi_clip_loop(clip, next);
        }
    }

    fn set_audio_clip_scope_boundary(
        &mut self,
        edge: ScopeBoundaryEdge,
        hover: Option<(gpui::Bounds<gpui::Pixels>, f32)>,
    ) {
        self.reconcile_audio_loop();
        if self.clip_loop_held()
            || self.edit_pending()
            || self.audio_detail.clip_loop.has_pending()
            || self.audio_detail.event.gesture.is_some()
            || self.audio_detail.event.source_view
            || !self.audio_loop_current()
        {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(clip) = self.detail_clip_id() else {
            return;
        };
        let Some(source) = state.project.clip(clip) else {
            return;
        };
        let root = source.audio_event_root();
        let tempo = state.project.tempo_map();
        let clock_length = root.domain.clock.length();
        let Ok(horizon) = root.root_frame_at(clock_length, tempo) else {
            return;
        };
        let Ok(grid_origin) = root.root_frame_at(event_grid_origin(source, &root, tempo), tempo)
        else {
            return;
        };
        let viewport = self.event_frame_window(&root);
        let (raw_frame, width) = match hover {
            Some((bounds, x)) => {
                let width = f32::from(bounds.size.width);
                if !width.is_finite() || width <= 0.0 {
                    return;
                }
                let Ok(first) = root.root_frame_at(editor_bounds(&root).0, tempo) else {
                    return;
                };
                let Some(shifted) = viewport.shifted(i128::from(first)) else {
                    return;
                };
                let fraction = (f64::from(x) - f64::from(bounds.origin.x)) / f64::from(width);
                let offset = (fraction * shifted.length as f64)
                    .round()
                    .clamp(-(u64::MAX as f64), u64::MAX as f64)
                    as i128;
                let frame = (shifted.start + offset).clamp(0, i128::from(horizon)) as u64;
                (frame, width)
            }
            None => {
                let Ok(frame) = root.root_frame_at(self.audio_detail.event.cursor(), tempo) else {
                    return;
                };
                let width = self
                    .audio_detail
                    .clip_loop
                    .audio_bounds()
                    .map(|b| f32::from(b.size.width))
                    .filter(|w| w.is_finite() && *w > 0.0)
                    .unwrap_or(1000.0);
                (frame, width)
            }
        };
        let absolute = i128::from(source.start()) + i128::from(raw_frame) - i128::from(grid_origin);
        let snapped_frame = self
            .event_project_window(&root)
            .and_then(|window| {
                self.audio_loop_grid()
                    .snap_signed_frame(&state.project, absolute, window, width)
            })
            .map_or(raw_frame, |frame| {
                (i128::from(grid_origin) + frame - i128::from(source.start()))
                    .clamp(0, i128::from(horizon)) as u64
            });
        let Ok(target) = root.root_position_at(snapped_frame, tempo) else {
            return;
        };
        let Some((new_start, new_end)) = adjust_scope_range(
            (root.view_start, root.view_end),
            edge,
            target,
            0,
            clock_length,
        ) else {
            return;
        };
        if (new_start, new_end) == (root.view_start, root.view_end) {
            return;
        }
        let looping = source
            .audio_edit()
            .and_then(|edit| edit.placement)
            .map_or(source.looping(), |placement| {
                placement.mode == hex_project::AudioViewMode::Repeat
            });
        self.commit_audio_clip_loop(
            clip,
            AudioViewResizeOperation::ScopeRange {
                start: new_start,
                end: new_end,
                looping,
            },
        );
    }
}

fn clamp_midi_target(
    raw: i128,
    first: u64,
    last: u64,
    grid: midi_drag::MidiGrid,
    origin: u64,
) -> u64 {
    if let Some(step) = grid.step_raw()
        && let (Some(snapped_first), Some(snapped_last)) = (
            midi_drag::first_grid_at_or_after(first, step, origin),
            midi_drag::last_grid_at_or_before(last, step, origin),
        )
        && snapped_first <= snapped_last
    {
        return raw.clamp(i128::from(snapped_first), i128::from(snapped_last)) as u64;
    }
    raw.clamp(i128::from(first), i128::from(last)) as u64
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "scope_bounds_ui_tests.rs"]
mod ui_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjust_scope_range_resizes_in_bounds_and_pushes_preserving_length_when_crossed() {
        // Normal resize within existing bounds.
        assert_eq!(
            adjust_scope_range((4, 8), ScopeBoundaryEdge::Start, 6, 0, 32),
            Some((6, 8))
        );
        assert_eq!(
            adjust_scope_range((4, 8), ScopeBoundaryEdge::Start, 2, 0, 32),
            Some((2, 8))
        );
        assert_eq!(
            adjust_scope_range((4, 8), ScopeBoundaryEdge::End, 12, 0, 32),
            Some((4, 12))
        );
        assert_eq!(
            adjust_scope_range((4, 8), ScopeBoundaryEdge::End, 6, 0, 32),
            Some((4, 6))
        );

        // Start set at or beyond current end pushes the whole scope right, retaining length.
        assert_eq!(
            adjust_scope_range((4, 8), ScopeBoundaryEdge::Start, 8, 0, 32),
            Some((8, 12))
        );
        assert_eq!(
            adjust_scope_range((4, 8), ScopeBoundaryEdge::Start, 10, 0, 32),
            Some((10, 14))
        );
        // Upper-wall clamp retains length.
        assert_eq!(
            adjust_scope_range((4, 8), ScopeBoundaryEdge::Start, 30, 0, 32),
            Some((28, 32))
        );

        // End set at or before current start pushes the whole scope left, retaining length.
        assert_eq!(
            adjust_scope_range((8, 12), ScopeBoundaryEdge::End, 8, 0, 32),
            Some((4, 8))
        );
        assert_eq!(
            adjust_scope_range((8, 12), ScopeBoundaryEdge::End, 6, 0, 32),
            Some((2, 6))
        );
        // Lower-wall clamp retains length.
        assert_eq!(
            adjust_scope_range((8, 12), ScopeBoundaryEdge::End, 2, 0, 32),
            Some((0, 4))
        );
        assert_eq!(
            adjust_scope_range((8, 12), ScopeBoundaryEdge::End, 0, 0, 32),
            Some((0, 4))
        );
    }

    #[test]
    fn default_scope_range_aligns_start_or_end_within_bounds() {
        assert_eq!(
            default_scope_range(ScopeBoundaryEdge::Start, 8, 4, 0, 32),
            Some((8, 12))
        );
        assert_eq!(
            default_scope_range(ScopeBoundaryEdge::End, 8, 4, 0, 32),
            Some((4, 8))
        );
        assert_eq!(
            default_scope_range(ScopeBoundaryEdge::End, 2, 4, 0, 32),
            Some((0, 4))
        );
        assert_eq!(
            default_scope_range(ScopeBoundaryEdge::Start, 30, 4, 0, 32),
            Some((28, 32))
        );
    }
}
