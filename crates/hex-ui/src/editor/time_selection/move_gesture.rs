//! Arrangement time-range move and Option-copy drag gesture lifecycle.

use super::hit_test::lane_contains;
use super::*;
use crate::editor::{
    EditorMode,
    pending_edit::{Disposition, Receipt},
};
use hex_project::Command;
use hex_session::service::{Event, Request};
use hex_widgets::RangeSelectionTarget;

impl TimeRangeMoveGesture {
    pub(in crate::editor) fn clear_workspace_preview(&mut self) {
        self.preview = None;
        self.last_tick = Instant::now();
    }
}

impl EditorView {
    pub(in crate::editor) fn drop_console_range(
        &mut self,
        track: TrackId,
        scene: hex_project::SceneId,
    ) {
        let Some(gesture) = self.interaction.time_range_move_gesture.take() else {
            return;
        };
        self.interaction.suppress_cursor_click = false;
        self.disarm_merge_bounce_in_drag();
        let Some(state) = self.state.as_ref() else {
            return;
        };
        if self.mode != EditorMode::Session
            || gesture.generation != self.project_generation
            || gesture.revision != state.revision
            || self.edit_pending()
            || self.has_blocking_overlay()
            || self.any_recording_blocks_edits()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.is_time_range_locked_by_bounce(&gesture.range)
        {
            return;
        }
        let tracks = state.project.tracks();
        let Some(first) = tracks
            .iter()
            .position(|row| row.id() == track)
            .and_then(|index| index.checked_sub(gesture.grab_track_offset))
            .and_then(|index| tracks.get(index))
        else {
            self.error = Some("not enough tracks for this time selection".into());
            return;
        };
        self.enqueue(Request::MoveExistingClips {
            project_generation: gesture.generation,
            revision: gesture.revision,
            command: Command::from(hex_project::ClipCommand::CopyTimeRangeToConsole {
                range: gesture.range,
                track: first.id(),
                scene,
            }),
        });
    }

    /// Existing Main range handle has priority over an empty-lane point click.
    /// Capture and section-lane arbitration share this exact geometry query.
    pub(in super::super) fn main_time_range_grab(
        &self,
        x: f32,
        y: f32,
    ) -> Option<(hex_project::TimeRange, u64)> {
        if !self.interaction.time_selection_project_scope {
            return None;
        }
        let range = self.normalized_time_selection()?;
        let state = self.state.as_ref()?;
        let lane = self.timeline_caches.main_track_lane_bounds.filter(|lane| {
            self.timeline_caches.main_track_lane_epoch
                == self.timeline_caches.drag_layout_generation
                && lane_contains(x, y, *lane)
        })?;
        if RangeSelectionZones::new(lane.height, super::super::clip_name::CLIP_NAME_HEIGHT)?.target(
            y - lane.top,
            true,
            false,
        ) != Some(RangeSelectionTarget::Move)
        {
            return None;
        }
        let frame = super::super::seek::pointer_to_frame(
            x,
            lane.left,
            lane.width,
            self.visible_viewport(state.timeline_frames),
        )?;
        if frame < range.start() || frame >= range.end() {
            return None;
        }
        let offset = frame.checked_sub(range.start())?;
        Some((range, offset))
    }

    pub(in super::super) fn begin_main_time_range_move_gesture(&mut self, x: f32, y: f32) -> bool {
        self.interaction.suppress_cursor_click = false;
        if let Some((range, _)) = self.main_time_range_grab(x, y)
            && self.is_time_range_locked_by_bounce(&range)
        {
            self.error = Some(super::super::bounce_lock::BOUNCE_LOCKED_RANGE_ERROR.into());
            return false;
        }
        if !self.interaction.time_selection_project_scope
            || self.mode != EditorMode::Arrangement
            || self.edit_pending()
            || self.has_blocking_overlay()
            || self.any_recording_blocks_edits()
            || self.interaction.clip_name_edit.is_some()
            || self.timeline_nav.sections.naming()
            || self.timeline_nav.locators.naming()
            || self.tracks.name.is_editing()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.interaction.active_clip_drag.is_some()
            || self.browser.active_audio_drag.is_some()
            || self.device_panel.active_native_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.locked_play_start_drag_active()
        {
            return false;
        }
        let Some((range, grab_frame_offset)) = self.main_time_range_grab(x, y) else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        self.interaction.time_range_move_gesture = Some(TimeRangeMoveGesture {
            range,
            generation: self.project_generation,
            revision: state.revision,
            grab_frame_offset,
            grab_track_offset: 0,
            from_group_lane: false,
            copy_modifier: false,
            pointer_x: x,
            pointer_y: y,
            free_modifier: false,
            last_tick: Instant::now(),
            preview: None,
        });
        self.activate_merge_bounce_for_drag();
        true
    }

    pub(in super::super) fn begin_time_range_move_gesture(&mut self, x: f32, y: f32) -> bool {
        if self.mode != EditorMode::Arrangement
            || self.has_blocking_overlay()
            || self.any_recording_blocks_edits()
            || self.interaction.clip_name_edit.is_some()
            || self.timeline_nav.sections.naming()
            || self.timeline_nav.locators.naming()
            || self.tracks.name.is_editing()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.interaction.active_clip_drag.is_some()
            || self.browser.active_audio_drag.is_some()
            || self.device_panel.active_native_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.locked_play_start_drag_active()
        {
            return false;
        }
        let Some(range) = self.content_time_selection() else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some((track, lane)) = self.visible_lane_at(x, y) else {
            return false;
        };
        // The visible header is the handle; the rest reselects.
        let local_y = y - lane.top;
        if !(0.0..self.range_handle_height(track, lane.height)).contains(&local_y) {
            return false;
        }
        let group_lane = self.selected_group_lane();
        if group_lane.is_some_and(|group| group != track) {
            return false;
        }
        let Some(track_offset) = range.tracks().iter().position(|item| *item == track) else {
            return false;
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        let Some(frame) = super::super::seek::pointer_to_frame(x, lane.left, lane.width, viewport)
        else {
            return false;
        };
        if frame < range.start() || frame >= range.end() {
            return false;
        }
        if self.is_time_range_locked_by_bounce(&range) {
            self.error = Some(super::super::bounce_lock::BOUNCE_LOCKED_RANGE_ERROR.into());
            return false;
        }
        if self.edit_pending() {
            return false;
        }
        let Some(grab_frame_offset) = frame.checked_sub(range.start()) else {
            return false;
        };
        self.interaction.time_range_move_gesture = Some(TimeRangeMoveGesture {
            range,
            generation: self.project_generation,
            revision: state.revision,
            grab_frame_offset,
            grab_track_offset: track_offset,
            from_group_lane: group_lane.is_some(),
            copy_modifier: false,
            pointer_x: x,
            pointer_y: y,
            free_modifier: false,
            last_tick: Instant::now(),
            preview: None,
        });
        self.activate_merge_bounce_for_drag();
        self.interaction.suppress_cursor_click = false;
        true
    }

    pub(in super::super) fn update_time_range_move_gesture(
        &mut self,
        x: f32,
        y: f32,
        free: bool,
    ) -> bool {
        // A held selection can cross to Console and back. Its pointer no
        // longer projects onto Arrangement lanes while Console is showing.
        if self.mode == EditorMode::Session {
            return false;
        }
        let Some(mut gesture) = self.interaction.time_range_move_gesture.take() else {
            return false;
        };
        if gesture.preview.is_none()
            && (x - gesture.pointer_x).abs() == 0.0
            && (y - gesture.pointer_y).abs() == 0.0
        {
            self.interaction.time_range_move_gesture = Some(gesture);
            return false;
        }
        // A dragged range must not also become a fresh lane click on release.
        self.interaction.suppress_cursor_click = true;
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        if self.mode != EditorMode::Arrangement
            || gesture.generation != self.project_generation
            || gesture.revision != state.revision
            || self.interaction.clip_name_edit.is_some()
            || self.timeline_nav.sections.naming()
            || self.timeline_nav.locators.naming()
            || self.tracks.name.is_editing()
            || self.has_blocking_overlay()
            || self.any_recording_blocks_edits()
            || self.persistence.close_prompt_open
            || self.persistence.opening_project
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
        {
            return true;
        }
        gesture.pointer_x = x;
        gesture.pointer_y = y;
        gesture.free_modifier = free;
        let merge_bounce = self.merge_bounce_drag_active();
        // A group block moves in time without remapping its children to
        // unrelated lanes or creating tracks at a row divider.
        if !merge_bounce
            && !gesture.from_group_lane
            && !self.interaction.time_selection_project_scope
            && let Some((before_track, timeline, insertion_line_y)) =
                self.painted_track_insertion_target(x, y)
        {
            if !can_insert_range_tracks(&state.project, &gesture.range) {
                gesture.preview = None;
                self.interaction.time_range_move_gesture = Some(gesture);
                return true;
            }
            if let Some((start_frame, end_frame)) = self.time_range_move_frame_bounds(
                state,
                &gesture,
                x,
                timeline.left,
                timeline.width,
                free,
            ) {
                gesture.preview = Some(TimeRangeMovePreview {
                    destination: TimeRangeMoveDestination::NewTracks {
                        before_track,
                        insertion_line_y,
                    },
                    start_frame,
                    end_frame,
                });
            }
            self.interaction.time_range_move_gesture = Some(gesture);
            return true;
        }
        let Some((Some(pointer_track), lane)) = self.time_gesture_lane_near_y(y) else {
            self.interaction.time_range_move_gesture = Some(gesture);
            return true;
        };
        let Some(pointer_index) = state
            .project
            .tracks()
            .iter()
            .position(|track| track.id() == pointer_track)
        else {
            return true;
        };
        let (first_index, last_index, source_contiguous) = if merge_bounce {
            (pointer_index, pointer_index, false)
        } else {
            let Some((source_first, source_last, source_contiguous)) =
                time_range_track_span(&state.project, &gesture.range)
            else {
                return true;
            };
            if source_contiguous && !gesture.from_group_lane {
                let row_count = gesture.range.tracks().len();
                let max_first = state.project.tracks().len().saturating_sub(row_count);
                let first_index = pointer_index
                    .saturating_sub(gesture.grab_track_offset)
                    .min(max_first);
                let Some(last_index) = first_index.checked_add(gesture.range.tracks().len() - 1)
                else {
                    gesture.preview = None;
                    self.interaction.time_range_move_gesture = Some(gesture);
                    return true;
                };
                (first_index, last_index, true)
            } else {
                (source_first, source_last, false)
            }
        };
        let Some(rows) = state.project.tracks().get(first_index..=last_index) else {
            gesture.preview = None;
            self.interaction.time_range_move_gesture = Some(gesture);
            return true;
        };
        if !self.interaction.time_selection_project_scope
            && source_contiguous
            && !rows
                .iter()
                .all(|track| self.arrangement_track_visible(track.id()))
        {
            gesture.preview = None;
            self.interaction.time_range_move_gesture = Some(gesture);
            return true;
        }
        let Some((start_frame, end_frame)) =
            self.time_range_move_frame_bounds(state, &gesture, x, lane.left, lane.width, free)
        else {
            self.interaction.time_range_move_gesture = Some(gesture);
            return true;
        };
        let (Some(first_track), Some(last_track)) = (rows.first(), rows.last()) else {
            self.interaction.time_range_move_gesture = Some(gesture);
            return true;
        };
        gesture.preview = Some(TimeRangeMovePreview {
            destination: TimeRangeMoveDestination::ExistingTracks {
                first_track: first_track.id(),
                last_track: last_track.id(),
                first_index,
                last_index,
            },
            start_frame,
            end_frame,
        });
        self.interaction.time_range_move_gesture = Some(gesture);
        true
    }

    fn time_range_move_frame_bounds(
        &self,
        state: &hex_session::service::ViewState,
        gesture: &TimeRangeMoveGesture,
        x: f32,
        lane_left: f32,
        lane_width: f32,
        free: bool,
    ) -> Option<(u64, u64)> {
        let viewport = self.visible_viewport(state.timeline_frames);
        let pointer_frame =
            super::super::seek::pointer_to_frame(x, lane_left, lane_width, viewport)?;
        let candidate_frame = pointer_frame.saturating_sub(gesture.grab_frame_offset);
        let candidate_frame = self
            .timeline_nav
            .snap_grid
            .with_platform_modifier(free)
            .snap_frame(&state.project, candidate_frame, viewport, lane_width)?;
        let end_frame = candidate_frame.checked_add(gesture.range.duration())?;
        Some((candidate_frame, end_frame))
    }

    pub(in super::super) fn refresh_time_range_move_preview(&mut self) {
        let Some((x, y, free)) = self
            .interaction
            .time_range_move_gesture
            .as_ref()
            .filter(|gesture| gesture.preview.is_some())
            .map(|gesture| (gesture.pointer_x, gesture.pointer_y, gesture.free_modifier))
        else {
            return;
        };
        self.update_time_range_move_gesture(x, y, free);
    }

    pub(in super::super) fn finish_time_range_move_gesture(&mut self) -> bool {
        let Some(mut gesture) = self.interaction.time_range_move_gesture.take() else {
            return false;
        };
        let merge_bounce = self.take_merge_bounce_drag();
        if self.mode != EditorMode::Arrangement
            || gesture.generation != self.project_generation
            || self
                .state
                .as_ref()
                .is_none_or(|state| state.revision != gesture.revision)
            || self.interaction.clip_name_edit.is_some()
            || self.timeline_nav.sections.naming()
            || self.timeline_nav.locators.naming()
            || self.tracks.name.is_editing()
            || self.has_blocking_overlay()
            || self.any_recording_blocks_edits()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
        {
            return true;
        }
        let Some(preview) = gesture.preview else {
            return true;
        };
        if self.edit_pending() {
            return true;
        }
        let Some(state) = self.state.as_ref() else {
            return true;
        };
        if merge_bounce {
            match preview.destination {
                TimeRangeMoveDestination::ExistingTracks { first_track, .. } => {
                    self.drop_time_range_merge_bounce(
                        gesture.range,
                        first_track,
                        preview.start_frame,
                    );
                }
                TimeRangeMoveDestination::NewTracks { .. } => {
                    self.error = Some("merge bounce needs an existing track".into());
                }
            }
            return true;
        }
        let source_revision = gesture.revision;
        gesture.range = gesture
            .range
            .with_transfer_fade(self.settings.track_defaults.auto_split_fade_ms());
        let source = gesture.range.clone();
        let project_scope = self.interaction.time_selection_project_scope;
        let (command, destination) = match preview.destination {
            TimeRangeMoveDestination::NewTracks {
                before_track,
                insertion_line_y,
            } => {
                if !can_insert_range_tracks(&state.project, &gesture.range) {
                    self.error = Some("track limit reached".into());
                    return true;
                }
                let initial_gain = match self.settings.track_defaults.captured_gain() {
                    Ok(gain) => Some(gain),
                    Err(error) => {
                        self.error = Some(error.into());
                        return true;
                    }
                };
                let command = if gesture.copy_modifier {
                    Command::from(hex_project::ClipCommand::CopyTimeRangeToNewTracks {
                        range: gesture.range,
                        before_track,
                        frame: preview.start_frame,
                        initial_gain,
                    })
                } else {
                    Command::from(hex_project::ClipCommand::MoveTimeRangeToNewTracks {
                        range: gesture.range,
                        before_track,
                        frame: preview.start_frame,
                        initial_gain,
                    })
                }
                .with_auto_group_color(self.settings.track_defaults.auto_color_group_tracks())
                .with_locked_automation(self.tracks.automation_view.locked);
                (
                    command,
                    PendingTimeRangeDestination::NewTracks {
                        before_track,
                        insertion_line_y,
                        start_frame: preview.start_frame,
                        end_frame: preview.end_frame,
                    },
                )
            }
            TimeRangeMoveDestination::ExistingTracks {
                first_track,
                last_track,
                ..
            } => {
                if first_track == gesture.range.tracks()[0]
                    && gesture.range.tracks().last().copied() == Some(last_track)
                    && preview.start_frame == gesture.range.start()
                {
                    return true;
                }
                let Some(first) = state
                    .project
                    .tracks()
                    .iter()
                    .position(|track| track.id() == first_track)
                else {
                    return true;
                };
                let Some(last) = state
                    .project
                    .tracks()
                    .iter()
                    .position(|track| track.id() == last_track)
                else {
                    return true;
                };
                let Some((_, _, source_contiguous)) =
                    time_range_track_span(&state.project, &gesture.range)
                else {
                    return true;
                };
                let destination_tracks = if gesture.from_group_lane {
                    gesture.range.tracks().to_vec()
                } else if source_contiguous {
                    let Some(rows) = state.project.tracks().get(first..=last) else {
                        return true;
                    };
                    if !self.interaction.time_selection_project_scope
                        && !rows
                            .iter()
                            .all(|track| self.arrangement_track_visible(track.id()))
                    {
                        return true;
                    }
                    rows.iter().map(|track| track.id()).collect()
                } else {
                    if !self.interaction.time_selection_project_scope
                        && !gesture
                            .range
                            .tracks()
                            .iter()
                            .all(|id| self.arrangement_track_visible(*id))
                    {
                        return true;
                    }
                    gesture.range.tracks().to_vec()
                };
                let Ok(range) = hex_project::TimeRange::new(
                    destination_tracks,
                    preview.start_frame,
                    preview.end_frame,
                ) else {
                    return true;
                };
                let command = if gesture.copy_modifier {
                    Command::from(hex_project::ClipCommand::CopyTimeRangeTo {
                        range: gesture.range,
                        track: first_track,
                        frame: range.start(),
                    })
                } else {
                    Command::from(hex_project::ClipCommand::MoveTimeRange {
                        range: gesture.range,
                        track: first_track,
                        frame: range.start(),
                    })
                }
                .with_locked_automation(self.tracks.automation_view.locked);
                (
                    command,
                    PendingTimeRangeDestination::Existing {
                        range,
                        first_index: first,
                        last_index: last,
                    },
                )
            }
        };
        let Some(selection_intent_epoch) = self.interaction.selection_intent_epoch else {
            self.error = Some(
                "selection intent exhausted · reopen the editor before moving or copying time"
                    .into(),
            );
            return true;
        };
        self.interaction.pending_time_range_move = Some(PendingTimeRangeMove {
            receipt: Receipt::new(self.project_generation),
            selection_intent_epoch,
            source,
            destination,
            project_scope,
            source_revision,
            copy_modifier: gesture.copy_modifier,
            keyboard: None,
        });
        if !self.enqueue(Request::Edit(command)) {
            self.interaction.pending_time_range_move = None;
        }
        true
    }

    pub(in super::super) fn move_time_selection_complete(&mut self, event: &Event) -> u8 {
        let Some(mut pending) = self.interaction.pending_time_range_move.take() else {
            return 0;
        };
        match pending.receipt.observe(
            self.project_generation,
            event.project_replaced,
            event.request_complete && !event.plugin_parameter_observation,
        ) {
            Disposition::Waiting => {
                self.interaction.pending_time_range_move = Some(pending);
                return 0;
            }
            Disposition::Invalidated => return 0,
            Disposition::Terminal => {}
        }
        let mut repeats = 0;
        if let Some(keyboard) = &mut pending.keyboard {
            let context = hex_engine::AudioSourceContext {
                project_generation: self.project_generation,
                editor_revision: pending.source_revision,
            };
            if !keyboard.recovery_attempted
                && event.error.is_some()
                && event.resident_edit_source_unavailable == Some(context)
                && event.state.revision == pending.source_revision
                && self
                    .state
                    .as_ref()
                    .is_some_and(|state| state.revision == pending.source_revision)
                && self.interaction.ahead_time_range_move.is_none()
                && !self.edit_pending()
                && self.audio.is_some()
                && self.interaction.selection_intent_epoch == Some(pending.selection_intent_epoch)
                && self.interaction.time_selection_project_scope == pending.project_scope
                && self.content_time_selection().as_ref() == Some(&pending.source)
            {
                keyboard.recovery_attempted = true;
                pending.receipt = Receipt::new(self.project_generation);
                let PendingTimeRangeDestination::Existing { range, .. } = &pending.destination
                else {
                    return 0;
                };
                let request = Request::Edit(
                    Command::from(hex_project::ClipCommand::CopyTimeRangeTo {
                        track: pending.source.tracks()[0],
                        frame: range.start(),
                        range: pending.source.clone(),
                    })
                    .with_locked_automation(self.tracks.automation_view.locked),
                );
                self.interaction.pending_time_range_move = Some(pending);
                if !self.recover_before_graph_edit(
                    super::super::recovery_state::DeferredEditKind::TimeDuplicate,
                    request,
                ) {
                    self.interaction.pending_time_range_move = None;
                }
                return 0;
            }
            if pending.source_revision.checked_add(1) != Some(event.state.revision) {
                return 0;
            }
            if event.error.is_none() {
                repeats = keyboard.repeats.unwrap_or(0);
            }
        }
        // The copy/move is admitted with no other pending edit. Its advanced
        // canonical revision witnesses the commit; a later recovery checkpoint
        // can still attach an error to that same completion. Keep that diagnostic,
        // but settle the committed destination. Refused edits do not advance it.
        if event.state.revision <= pending.source_revision {
            return 0;
        }
        // The accepted copy still commits, but its selection intent does not
        // own a later pointer choice or a range the user has cancelled.
        if self.interaction.selection_intent_epoch != Some(pending.selection_intent_epoch)
            || self
                .interaction
                .edit_cursor
                .is_none_or(|cursor| cursor.generation != self.project_generation)
            || self.interaction.time_selection_project_scope != pending.project_scope
            || self
                .content_time_selection()
                .is_none_or(|range| !range.same_selection(&pending.source))
        {
            return 0;
        }
        let (first_track, last_track, start_frame, end_frame) = match pending.destination {
            PendingTimeRangeDestination::Existing { range, .. } => {
                let (first_track, last_track) = if pending.project_scope {
                    let Some(first) = event.state.project.tracks().first().map(|track| track.id())
                    else {
                        self.interaction.time_selection = None;
                        self.interaction.time_selection_project_scope = false;
                        self.interaction.edit_cursor = None;
                        return 0;
                    };
                    let Some(last) = event.state.project.tracks().last().map(|track| track.id())
                    else {
                        self.interaction.time_selection = None;
                        self.interaction.time_selection_project_scope = false;
                        self.interaction.edit_cursor = None;
                        return 0;
                    };
                    (first, last)
                } else if let Some(group) = self.selected_group_lane() {
                    (group, group)
                } else {
                    let Some((&first, rest)) = range.tracks().split_first() else {
                        return 0;
                    };
                    (first, rest.last().copied().unwrap_or(first))
                };
                (first_track, last_track, range.start(), range.end())
            }
            PendingTimeRangeDestination::NewTracks {
                start_frame,
                end_frame,
                ..
            } => {
                let (first_track, last_track) = match event.created {
                    Some(hex_project::Created::Track(track)) => (track, track),
                    Some(hex_project::Created::Tracks { first, last }) => (first, last),
                    _ => return 0,
                };
                if event.state.project.track(first_track).is_none()
                    || event.state.project.track(last_track).is_none()
                {
                    return 0;
                }
                (first_track, last_track, start_frame, end_frame)
            }
        };
        let source = self.duplicate_selection_snapshot();
        self.interaction.time_selection = Some(TimeSelection {
            anchor_track: Some(first_track),
            end_track: Some(last_track),
            anchor_frame: start_frame,
            end_frame,
        });
        if let Some(cursor) = &mut self.interaction.edit_cursor {
            cursor.track = Some(last_track);
            cursor.frame = start_frame;
        }
        self.interaction.time_selection_project_scope = pending.project_scope;
        if !self.interaction.time_selection_project_scope {
            self.selected_track = Some(last_track);
        }
        self.selected_clip = None;
        if pending.keyboard.is_some() {
            self.remember_time_duplicate(event, source);
        }
        repeats
    }

    pub(in super::super) fn cancel_time_range_move_gesture(&mut self) -> bool {
        self.disarm_merge_bounce_in_drag();
        self.interaction.time_range_move_gesture.take().is_some()
    }

    pub(in super::super) fn update_time_range_copy_modifier(&mut self, held: bool) -> bool {
        let Some(gesture) = self.interaction.time_range_move_gesture.as_mut() else {
            return false;
        };
        if gesture.copy_modifier == held {
            return false;
        }
        gesture.copy_modifier = held;
        true
    }
}

fn can_insert_range_tracks(project: &hex_project::Project, range: &hex_project::TimeRange) -> bool {
    project
        .tracks()
        .len()
        .checked_add(range.tracks().len())
        .is_some_and(|total| total <= hex_project::MAX_TRACKS)
}

fn time_range_track_span(
    project: &hex_project::Project,
    range: &hex_project::TimeRange,
) -> Option<(usize, usize, bool)> {
    let first = project
        .tracks()
        .iter()
        .position(|track| Some(&track.id()) == range.tracks().first())?;
    let last = project
        .tracks()
        .iter()
        .position(|track| Some(&track.id()) == range.tracks().last())?;
    if last < first {
        return None;
    }
    let contiguous = last - first + 1 == range.tracks().len()
        && project.tracks()[first..=last]
            .iter()
            .map(|track| track.id())
            .eq(range.tracks().iter().copied());
    Some((first, last, contiguous))
}
