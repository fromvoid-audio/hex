//! Clip drag lifecycle, projection, live move audition, modifier refresh, and drop execution.

use super::geometry::LaneBounds;
use super::logic::{
    ClipDrag, ClipDropDestination, ClipPointerKey, ClipPosition, DropPreview, DropState,
    MoveAudition, PointerDown, candidate_position, context_is_current, group_position, is_current,
    preview_for, rectangle_part,
};
use crate::editor::{EditorMode, EditorView, UI_REQUEST_CAPACITY};
use hex_project::{ClipId, TrackId, TrimEdge};
use std::rc::Rc;

impl EditorView {
    pub(in crate::editor) fn remember_pointer_down(
        &mut self,
        generation: u64,
        clip: ClipId,
        edge: Option<TrimEdge>,
        x: f32,
    ) {
        self.interaction.pointer_down = PointerDown::begin(
            ClipPointerKey { generation, clip },
            rectangle_part(edge),
            x,
            true,
        );
    }

    pub(in crate::editor) fn take_pointer_down(
        &mut self,
        generation: u64,
        clip: ClipId,
        edge: Option<TrimEdge>,
    ) -> Option<PointerDown> {
        PointerDown::take_matching(
            &mut self.interaction.pointer_down,
            ClipPointerKey { generation, clip },
            rectangle_part(edge),
        )
    }

    pub(in crate::editor) fn clear_pointer_down(
        &mut self,
        generation: u64,
        clip: ClipId,
        edge: Option<TrimEdge>,
    ) {
        PointerDown::take_matching(
            &mut self.interaction.pointer_down,
            ClipPointerKey { generation, clip },
            rectangle_part(edge),
        );
    }

    pub(in crate::editor) fn drag_start_is_current(&self, drag: &ClipDrag) -> bool {
        let current = (|| {
            if drag.group.borrow().ids.len() > 1
                && drag.group.borrow().selection_epoch
                    != Some(self.interaction.clip_selection.epoch)
            {
                return false;
            }
            // Source validity follows the installed canonical state. Harmless
            // worker work does not retire a held gesture; existing-track release
            // also validates this captured revision on the worker before editing.
            if self.persistence.opening_project || self.persistence.close_prompt_open {
                return false;
            }
            if self.is_clip_locked_by_bounce(drag.clip)
                || drag
                    .group
                    .borrow()
                    .ids
                    .iter()
                    .any(|&id| self.is_clip_locked_by_bounce(id))
            {
                return false;
            }
            let Some(state) = self.state.as_ref() else {
                return false;
            };
            let viewport = self.visible_viewport(state.timeline_frames);
            let drop_state = DropState {
                project_generation: self.project_generation,
                revision: state.revision,
                project: &state.project,
                target_track: drag.source_track,
                position: drag.position,
                viewport_start: viewport.start,
                viewport_length: viewport.length,
                snap_grid: self.timeline_nav.snap_grid,
            };
            let group = drag.group.borrow();
            if group.ids.len() > 1 {
                let length = match drag.position {
                    ClipPosition::Audio { duration, .. } => duration,
                    ClipPosition::Midi { length, .. } => length.raw(),
                };
                context_is_current(drag, &drop_state)
                    && group.capture.as_ref().is_some_and(|capture| {
                        capture.anchor_matches(
                            &state.project,
                            drag.clip,
                            drag.source_track,
                            group_position(drag.position),
                            length,
                        )
                    })
            } else {
                is_current(drag, drop_state)
            }
        })();
        if !current {
            // Context retirement happens inside the shared payload owner; a
            // GPUI payload clone cannot keep a usable source capture alive.
            drag.group.borrow_mut().capture = None;
        }
        current
    }

    pub(in crate::editor) fn drag_candidate(
        &self,
        drag: &ClipDrag,
        target_track: TrackId,
        pointer_x: f32,
        lane: LaneBounds,
    ) -> Option<DropPreview> {
        // Every unsuccessful projection invalidates ALL row destinations,
        // including early stale/no-state/position failures and final bounds.
        let preview = (|| {
            if !self.drag_start_is_current(drag) {
                return None;
            }
            let state = self.state.as_ref()?;
            if self.mode == EditorMode::Arrangement && !self.arrangement_track_visible(target_track)
            {
                return None;
            }
            let position =
                candidate_position(&state.project, drag, Some(target_track), pointer_x, lane)?;
            if drag.group.borrow().ids.len() > 1 {
                let mut group = drag.group.borrow_mut();
                group
                    .capture
                    .as_mut()?
                    .update(&state.project, target_track, group_position(position))
                    .ok()?;
                if self.mode == EditorMode::Arrangement
                    && !group
                        .previews()
                        .iter()
                        .all(|item| self.arrangement_track_visible(item.track))
                {
                    return None;
                }
            }
            let position = if drag.group.borrow().ids.len() > 1 {
                let group = drag.group.borrow();
                match &group
                    .previews()
                    .iter()
                    .find(|p| p.id() == drag.clip)?
                    .content
                {
                    hex_project::ClipGroupContent::Audio(c) => ClipPosition::Audio {
                        start: c.start(),
                        duration: c.duration(),
                    },
                    hex_project::ClipGroupContent::Midi(c) => ClipPosition::Midi {
                        start: c.start(),
                        length: c.length(),
                    },
                }
            } else {
                position
            };
            preview_for(&state.project, target_track, position)
        })();
        if preview.is_none() {
            drag.group.borrow_mut().invalidate();
        }
        preview
    }

    pub(in crate::editor) fn clip_drag_drop_position(
        &self,
        drag: &ClipDrag,
        pointer_x: f32,
        pointer_y: f32,
    ) -> (Option<DropPreview>, bool) {
        drag.group.borrow_mut().invalidate();
        let Some(pointer_x) = PointerDown::pointer(&drag.capture, pointer_x) else {
            drag.destination.set(None);
            drag.insertion_line_y.set(None);
            return (None, false);
        };
        if !self.drag_start_is_current(drag) {
            drag.destination.set(None);
            drag.insertion_line_y.set(None);
            return (None, false);
        }
        let Some(state) = self.state.as_ref() else {
            drag.destination.set(None);
            drag.insertion_line_y.set(None);
            return (None, false);
        };
        if let Some((before_track, timeline, line_y)) =
            self.painted_track_insertion_target(pointer_x, pointer_y)
        {
            let position = candidate_position(&state.project, drag, None, pointer_x, timeline);
            let position = if drag.group.borrow().ids.len() > 1 {
                let group = drag.group.borrow();
                position.and_then(|position| {
                    let capture = group.capture.as_ref()?;
                    let needed_tracks = capture.distinct_source_track_count();
                    if needed_tracks == 0
                        || state
                            .project
                            .tracks()
                            .len()
                            .checked_add(needed_tracks)
                            .is_none_or(|total| total > hex_project::MAX_TRACKS)
                    {
                        return None;
                    }
                    let clamped = capture
                        .clamp_anchor_position(&state.project, group_position(position))
                        .ok()?;
                    match (position, clamped) {
                        (
                            ClipPosition::Audio { duration, .. },
                            hex_project::ClipGroupPosition::Audio(start),
                        ) => Some(ClipPosition::Audio { start, duration }),
                        (
                            ClipPosition::Midi { length, .. },
                            hex_project::ClipGroupPosition::Midi(start),
                        ) => Some(ClipPosition::Midi { start, length }),
                        _ => None,
                    }
                })
            } else {
                position
            };
            let preview = position
                .and_then(|position| preview_for(&state.project, drag.source_track, position));
            let Some(preview) = preview else {
                drag.destination.set(None);
                drag.insertion_line_y.set(None);
                return (None, false);
            };
            drag.destination.set(Some(ClipDropDestination::NewTrack {
                before_track,
                position: preview.position,
                start_frame: preview.start_frame,
            }));
            drag.insertion_line_y.set(Some(line_y));
            return (None, true);
        }
        if let Some((track, lane)) = self.hovered_drag_target(pointer_x, pointer_y) {
            let preview = self.drag_candidate(drag, track, pointer_x, lane);
            drag.destination
                .set(preview.map(|_| ClipDropDestination::ExistingTrack(track)));
            drag.insertion_line_y.set(None);
            return (preview, true);
        }
        drag.destination.set(None);
        drag.insertion_line_y.set(None);
        (None, false)
    }

    pub(in crate::editor) fn retire_active_clip_drag(&mut self) -> bool {
        self.cancel_held_clip_move_audition();
        self.persistence.drag_bounce_held = false;
        self.disarm_merge_bounce_in_drag();
        let Some(drag) = self.interaction.active_clip_drag.take() else {
            return false;
        };
        drag.retire();
        true
    }

    pub(in crate::editor) fn clear_clip_drag(&mut self, generation: u64, clip: ClipId) {
        if self
            .interaction
            .active_clip_drag
            .as_ref()
            .is_some_and(|drag| drag.project_generation == generation && drag.clip == clip)
        {
            self.retire_active_clip_drag();
        }
    }

    pub(in crate::editor) fn begin_clip_drag(&mut self, drag: &ClipDrag) {
        if drag.group.borrow().ids.is_empty() {
            drag.group.borrow_mut().ids = if self.clip_is_selected(drag.clip) {
                self.selected_clip_ids()
            } else {
                vec![drag.clip]
            };
            drag.group.borrow_mut().selection_epoch = Some(self.interaction.clip_selection.epoch);
        }
        if self
            .interaction
            .active_clip_drag
            .as_ref()
            .is_some_and(|active| Rc::ptr_eq(&active.group, &drag.group))
        {
            return;
        }
        self.retire_active_clip_drag();
        if drag.group.borrow().ids.len() > 1 {
            let capture = self.state.as_ref().and_then(|state| {
                hex_project::ClipGroupMovePreview::capture(
                    &state.project,
                    &drag.group.borrow().ids,
                    drag.clip,
                )
                .ok()
            });
            drag.group.borrow_mut().capture = capture;
        }
        if let Some(gesture) = self.interaction.clip_move_gesture.checked_add(1) {
            self.interaction.clip_move_gesture = gesture;
            self.interaction.clip_move_audition = Some(MoveAudition {
                clips: drag.group.borrow().ids.clone().into(),
                gesture,
                sequence: 0,
                new_track_defaults: None,
                target: None,
            });
        }
        self.device_panel.active_native_drag = None;
        drag.group.borrow_mut().source_project = self
            .state
            .as_ref()
            .map(|s| std::sync::Arc::clone(&s.project));
        self.interaction.active_clip_drag = Some(drag.clone());
        self.activate_merge_bounce_for_drag();
        self.browser.active_audio_drag = None;
    }

    /// Publish one source-only preview for the held move. Pointer motion
    /// updates the ghost independently. Copies leave the source playing.
    pub(in crate::editor) fn sync_held_clip_move_audition(&mut self) -> bool {
        let Some(drag) = self.interaction.active_clip_drag.as_ref() else {
            return false;
        };
        let eligible = self.mode == EditorMode::Arrangement
            && !self.any_drag_bounce_active()
            && self
                .audio_status()
                .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire))
            && self.drag_start_is_current(drag);
        let Some(audition) = self.interaction.clip_move_audition.as_mut() else {
            return false;
        };
        if eligible
            && matches!(
                drag.destination.get(),
                Some(ClipDropDestination::NewTrack { .. })
            )
            && audition.new_track_defaults.is_none()
            && let (Ok(gain), Some(state)) = (
                self.settings.track_defaults.captured_gain(),
                self.state.as_ref(),
            )
        {
            audition.new_track_defaults = Some((
                format!("track {}", state.project.tracks().len() + 1).into(),
                gain,
            ));
        }
        let context = hex_engine::AudioSourceContext {
            project_generation: drag.project_generation,
            editor_revision: drag.effective_revision(),
        };
        if !eligible || drag.copies_clip() {
            if audition.target.take().is_none() {
                return false;
            }
            self.interaction.expected_clip_preview = None;
            self.interaction.applied_clip_preview = None;
            self.service.audition_arrangement_move(None);
            return true;
        }
        if audition
            .target
            .as_ref()
            .is_some_and(|last| last.context == context)
        {
            return false;
        }
        let Some(sequence) = audition.sequence.checked_add(1) else {
            self.cancel_held_clip_move_audition();
            return true;
        };
        audition.sequence = sequence;
        let target = hex_session::service::ArrangementMoveAudition {
            context,
            gesture: audition.gesture,
            sequence,
            clips: std::sync::Arc::clone(&audition.clips),
            anchor: drag.clip,
            destination: hex_session::service::ArrangementMoveDestination::Lifted,
            position: group_position(drag.position),
            mode: hex_session::service::ArrangementMoveMode::Move,
        };
        self.interaction.expected_clip_preview = Some(target.identity());
        self.pending_edits.clip_preview_may_apply = true;
        self.service.audition_arrangement_move(Some(target.clone()));
        audition.target = Some(target);
        true
    }

    pub(in crate::editor) fn cancel_held_clip_move_audition(&mut self) {
        if self.interaction.clip_move_audition.take().is_some() {
            self.service.audition_arrangement_move(None);
        }
        self.interaction.expected_clip_preview = None;
        self.interaction.applied_clip_preview = None;
    }

    pub(super) fn finish_held_clip_move_audition(&mut self) {
        if self
            .interaction
            .clip_move_audition
            .take()
            .is_some_and(|state| state.target.is_some())
        {
            self.service.finish_arrangement_move_audition();
        }
    }

    /// Revision-advancing requests must settle before `MoveExistingClips` is
    /// dispatched because the worker checks `captured_revision == worker.revision`.
    /// Same-revision worker work (such as tuning audition) does not need deferral.
    pub(in crate::editor) fn clip_move_must_defer(&self) -> bool {
        self.pending_requests.len() < UI_REQUEST_CAPACITY
            && (!self.pending_requests.is_empty()
                || self.interaction.duplicate_intent.is_pending()
                || self.timeline_nav.sections.pending()
                || self.pending_edits.pending_track_clipboard.is_some()
                || self.track_reorder_active()
                || self.midi_editor.pending_drag.is_some()
                || self.tracks.gain_lane.pending.is_some())
    }
}
