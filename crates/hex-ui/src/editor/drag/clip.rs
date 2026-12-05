//! Clip drag lifecycle, projection, live move audition, modifier refresh, and drop execution.

use super::geometry::LaneBounds;
use super::logic::{
    ClipDrag, ClipDropDestination, ClipPointerKey, ClipPosition, DropPreview, DropState,
    MoveAudition, PointerDown, candidate_position, context_is_current, copy_command,
    copy_to_new_track_command, group_position, is_current, is_noop, move_command,
    move_to_new_track_command, preview_for, rectangle_part,
};
use super::payloads::copy_cursor;
use crate::editor::{EditorMode, EditorView, UI_REQUEST_CAPACITY};
use gpui::{Context, Window};
use hex_project::{ClipId, Command, TrackId, TrimEdge};
use hex_session::service::Request;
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
            let position =
                candidate_position(&state.project, drag, Some(target_track), pointer_x, lane)?;
            if drag.group.borrow().ids.len() > 1 {
                let mut group = drag.group.borrow_mut();
                group
                    .capture
                    .as_mut()?
                    .update(&state.project, target_track, group_position(position))
                    .ok()?;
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
            if drag.group.borrow().ids.len() > 1 {
                drag.group.borrow_mut().invalidate();
                drag.destination.set(None);
                drag.insertion_line_y.set(None);
                return (None, true);
            }
            let preview = candidate_position(&state.project, drag, None, pointer_x, timeline)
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
        self.browser.active_audio_drag = None;
    }

    /// Submit only changed, valid targets. The worker owns preparation and
    /// publication; this control state never treats submission as application.
    pub(in crate::editor) fn sync_held_clip_move_audition(&mut self) -> bool {
        let Some(drag) = self.interaction.active_clip_drag.as_ref() else {
            return false;
        };
        let eligible = self.mode == EditorMode::Arrangement
            && !self.persistence.drag_bounce_held
            && self
                .audio_status()
                .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire))
            && self.drag_start_is_current(drag);
        let mode = if drag.alias_copy() {
            hex_session::service::ArrangementMoveMode::AliasCopy
        } else if drag.copy_modifier.get() {
            hex_session::service::ArrangementMoveMode::Copy
        } else {
            hex_session::service::ArrangementMoveMode::Move
        };
        let target = if eligible {
            match (drag.destination.get(), drag.preview.get()) {
                (Some(ClipDropDestination::ExistingTrack(track)), Some(preview))
                    if preview.target_track == track
                        && !(drag.source_track == track && drag.position == preview.position) =>
                {
                    Some((
                        hex_session::service::ArrangementMoveDestination::Existing(track),
                        group_position(preview.position),
                        mode,
                    ))
                }
                (
                    Some(ClipDropDestination::NewTrack {
                        before_track,
                        position,
                        ..
                    }),
                    _,
                ) if drag.group.borrow().ids.len() == 1 => {
                    if let Some(audition) = self.interaction.clip_move_audition.as_mut() {
                        if audition.new_track_defaults.is_none()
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
                        audition
                            .new_track_defaults
                            .as_ref()
                            .and_then(|(name, gain)| {
                                hex_session::service::NewTrackMoveDestination::new(
                                    std::sync::Arc::clone(name),
                                    before_track,
                                    *gain,
                                )
                                .map(|destination| {
                                    (
                                        hex_session::service::ArrangementMoveDestination::NewTrack(
                                            destination,
                                        ),
                                        group_position(position),
                                        mode,
                                    )
                                })
                            })
                    } else {
                        None
                    }
                }
                _ => None,
            }
        } else {
            None
        };
        let Some(audition) = self.interaction.clip_move_audition.as_mut() else {
            return false;
        };
        if target
            .as_ref()
            .is_some_and(|(destination, position, mode)| {
                audition.target.as_ref().is_some_and(|last| {
                    &last.destination == destination
                        && (last.position, last.mode) == (*position, *mode)
                })
            })
            || target.is_none() && audition.target.is_none()
        {
            return false;
        }
        let Some((destination, position, mode)) = target else {
            audition.target = None;
            self.interaction.expected_clip_preview = None;
            self.interaction.applied_clip_preview = None;
            self.service.audition_arrangement_move(None);
            return true;
        };
        let Some(sequence) = audition.sequence.checked_add(1) else {
            self.cancel_held_clip_move_audition();
            return true;
        };
        audition.sequence = sequence;
        let target = hex_session::service::ArrangementMoveAudition {
            context: hex_engine::AudioSourceContext {
                project_generation: drag.project_generation,
                editor_revision: drag.effective_revision(),
            },
            gesture: audition.gesture,
            sequence,
            clips: std::sync::Arc::clone(&audition.clips),
            anchor: drag.clip,
            destination,
            position,
            mode,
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

    fn finish_held_clip_move_audition(&mut self) {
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

    pub(in crate::editor) fn drop_clip_to_new_track(
        &mut self,
        drag: &ClipDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if drag.group.borrow().ids.len() > 1 {
            self.error =
                Some("clip group move canceled · choose existing destination tracks".into());
            self.clear_clip_drag(drag.project_generation, drag.clip);
            cx.notify();
            return;
        }
        drag.snap_modifier.set(window.modifiers().platform);
        drag.copy_modifier.set(window.modifiers().alt);
        let owns_gesture = self
            .interaction
            .active_clip_drag
            .as_ref()
            .is_some_and(|active| {
                active.project_generation == drag.project_generation
                    && active.clip == drag.clip
                    && Rc::ptr_eq(&active.destination, &drag.destination)
            });
        if !owns_gesture {
            return;
        }
        let current = self.drag_start_is_current(drag);
        let pointer = window.mouse_position();
        let pointer = (f32::from(pointer.x), f32::from(pointer.y));
        drag.last_pointer.set(Some(pointer));
        let (preview, lane_hovered) = self.clip_drag_drop_position(drag, pointer.0, pointer.1);
        drag.preview.set(preview);
        drag.lane_hovered.set(lane_hovered);
        let destination = drag.destination.get();
        if !current {
            self.clear_clip_drag(drag.project_generation, drag.clip);
            return;
        }
        let Some(ClipDropDestination::NewTrack {
            before_track,
            position,
            ..
        }) = destination
        else {
            self.clear_clip_drag(drag.project_generation, drag.clip);
            return;
        };
        if self.edit_blocked_outside_request_queue() || self.pending_clip_move_active() {
            self.error = Some("clip move canceled · project work pending".into());
            self.clear_clip_drag(drag.project_generation, drag.clip);
            cx.notify();
            return;
        }
        self.sync_held_clip_move_audition();
        let defaults = self
            .interaction
            .clip_move_audition
            .as_ref()
            .and_then(|audition| audition.new_track_defaults.clone());
        let (name, gain) = if let Some((name, gain)) = defaults {
            (name.to_string(), gain)
        } else {
            let gain = match self.settings.track_defaults.captured_gain() {
                Ok(gain) => gain,
                Err(error) => {
                    self.error = Some(error.into());
                    self.clear_clip_drag(drag.project_generation, drag.clip);
                    cx.notify();
                    return;
                }
            };
            let count = self
                .state
                .as_ref()
                .map_or(0, |state| state.project.tracks().len());
            (format!("track {}", count + 1), gain)
        };
        let command = if drag.alias_copy() {
            Command::from(hex_project::ClipCommand::DuplicateAliasClipToNewTrack {
                initial_gain: Some(gain),
                clip: drag.clip,
                name,
                before_track,
                position: group_position(position),
            })
        } else if drag.copy_modifier.get() {
            copy_to_new_track_command(drag.clip, name, before_track, position, gain)
        } else {
            move_to_new_track_command(drag.clip, name, before_track, position, gain)
        };
        let copy_intent = crate::editor::group_copy::Pending::capture(self, &command);
        let Some(source) = self
            .state
            .as_ref()
            .map(|state| std::sync::Arc::clone(&state.project))
        else {
            self.clear_clip_drag(drag.project_generation, drag.clip);
            return;
        };
        let defer = self.clip_move_must_defer();
        self.finish_held_clip_move_audition();
        if defer {
            self.interaction.pending_clip_move =
                self.interaction.active_clip_drag.take().map(|drag| {
                    crate::editor::pending_clip_move::Pending::new_deferred(
                        drag,
                        command.clone(),
                        source,
                        self.interaction.selection_intent_epoch,
                        copy_intent,
                    )
                });
            cx.notify();
            return;
        }
        let revision = drag.effective_revision();
        self.interaction.pending_clip_move = self.interaction.active_clip_drag.take().map(|drag| {
            crate::editor::pending_clip_move::Pending::new(
                drag,
                command.clone(),
                source,
                self.interaction.selection_intent_epoch,
            )
        });
        let before_pending = self.worker_requests_pending;
        if self.enqueue(Request::MoveExistingClips {
            project_generation: drag.project_generation,
            revision,
            command,
        }) {
            if let Some(mut intent) = copy_intent {
                if self.worker_requests_pending > before_pending {
                    intent.submitted(self.worker_requests_pending);
                }
                self.pending_edits.pending_group_copy = Some(intent);
            }
        } else {
            self.retire_pending_clip_move();
            self.clear_clip_drag(drag.project_generation, drag.clip);
        }
        cx.notify();
    }

    pub(in crate::editor) fn drop_clip(
        &mut self,
        drag: &ClipDrag,
        target_track: TrackId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        drag.snap_modifier.set(window.modifiers().platform);
        drag.copy_modifier.set(window.modifiers().alt);
        if !self
            .interaction
            .active_clip_drag
            .as_ref()
            .is_some_and(|active| Rc::ptr_eq(&active.group, &drag.group))
        {
            return;
        }
        let clear = |view: &mut Self| view.clear_clip_drag(drag.project_generation, drag.clip);
        if self.persistence.opening_project || self.persistence.close_prompt_open {
            clear(self);
            return;
        }
        let pointer = window.mouse_position();
        let pointer = (f32::from(pointer.x), f32::from(pointer.y));
        if self
            .painted_track_insertion_target(pointer.0, pointer.1)
            .is_some()
        {
            if self.edit_blocked_outside_request_queue() || self.pending_clip_move_active() {
                self.error = Some("clip move canceled · project work pending".into());
                clear(self);
                cx.notify();
                return;
            }
            if self.persistence.drag_bounce_held {
                self.error = Some("bounce drop needs an existing track".into());
                clear(self);
                cx.notify();
                return;
            }
            self.drop_clip_to_new_track(drag, window, cx);
            return;
        }
        if self.timeline_caches.arrangement_bounds_epoch
            != self.timeline_caches.drag_layout_generation
            || self.timeline_caches.drag_lane_epochs.get(&target_track)
                != Some(&self.timeline_caches.drag_layout_generation)
        {
            clear(self);
            cx.notify();
            return;
        }
        let Some(state) = self.state.as_ref() else {
            clear(self);
            return;
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        if drag.grab_offset.get().is_none() {
            self.error = Some("clip move canceled · pointer position unavailable".into());
            clear(self);
            cx.notify();
            return;
        }
        let Some(lane) = self.timeline_caches.drag_lanes.get(&target_track).copied() else {
            self.error = Some("clip move canceled · target track unavailable".into());
            clear(self);
            cx.notify();
            return;
        };
        let Some(preview) = self.drag_candidate(
            drag,
            target_track,
            f32::from(window.mouse_position().x),
            lane,
        ) else {
            self.error = Some("clip move canceled · invalid timeline position".into());
            clear(self);
            cx.notify();
            return;
        };
        let drop_state = DropState {
            project_generation: self.project_generation,
            revision: state.revision,
            project: &state.project,
            target_track,
            position: preview.position,
            viewport_start: viewport.start,
            viewport_length: viewport.length,
            snap_grid: self.timeline_nav.snap_grid,
        };
        if !(if drag.group.borrow().ids.len() > 1 {
            self.drag_start_is_current(drag) && context_is_current(drag, &drop_state)
        } else {
            is_current(drag, drop_state)
        }) {
            self.error = Some("clip move canceled · project changed".into());
            clear(self);
            cx.notify();
            return;
        }
        drag.destination
            .set(Some(ClipDropDestination::ExistingTrack(target_track)));
        if std::mem::take(&mut self.persistence.drag_bounce_held) {
            self.drop_clip_bounce(drag, target_track, preview);
            cx.notify();
            return;
        }
        if is_noop(drag, &drop_state) {
            clear(self);
            return;
        }
        let command = if drag.alias_copy() {
            Command::from(hex_project::ClipCommand::DuplicateAliasClipsAt {
                clips: drag.group.borrow().ids.clone(),
                anchor: drag.clip,
                track: target_track,
                position: group_position(preview.position),
            })
        } else if drag.group.borrow().ids.len() > 1 {
            Command::from(hex_project::ClipCommand::MoveClipsWithOverwrite {
                clips: drag.group.borrow().ids.clone(),
                anchor: drag.clip,
                track: target_track,
                position: group_position(preview.position),
                copy: drag.copy_modifier.get(),
            })
        } else if drag.copy_modifier.get() {
            copy_command(drag.clip, target_track, preview.position)
        } else {
            move_command(drag.clip, target_track, preview.position)
        };
        let copy_intent = crate::editor::group_copy::Pending::capture(self, &command);
        // Input capture ends here. Keep the frozen destination for moves AND
        // copies until the shared receipt observes this edit's real terminal.
        drag.preview.set(Some(preview));
        let source = std::sync::Arc::clone(&state.project);
        self.sync_held_clip_move_audition();
        let defer = self.clip_move_must_defer();
        self.finish_held_clip_move_audition();
        if defer {
            self.interaction.pending_clip_move =
                self.interaction.active_clip_drag.take().map(|drag| {
                    crate::editor::pending_clip_move::Pending::new_deferred(
                        drag,
                        command.clone(),
                        source,
                        self.interaction.selection_intent_epoch,
                        copy_intent,
                    )
                });
            cx.notify();
            return;
        }
        let revision = drag.effective_revision();
        self.interaction.pending_clip_move = self.interaction.active_clip_drag.take().map(|drag| {
            crate::editor::pending_clip_move::Pending::new(
                drag,
                command.clone(),
                source,
                self.interaction.selection_intent_epoch,
            )
        });
        let before_pending = self.worker_requests_pending;
        if self.enqueue(Request::MoveExistingClips {
            project_generation: drag.project_generation,
            revision,
            command,
        }) {
            if let Some(mut intent) = copy_intent {
                if self.worker_requests_pending > before_pending {
                    intent.submitted(self.worker_requests_pending);
                }
                self.pending_edits.pending_group_copy = Some(intent);
            }
        } else {
            self.retire_pending_clip_move();
            clear(self);
        }
        cx.notify();
    }

    pub(in crate::editor) fn refresh_drag_modifiers(
        &mut self,
        held: bool,
        copy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(drag) = self.interaction.active_clip_drag.clone() {
            let snap_changed = drag.snap_modifier.replace(held) != held;
            let copy_changed = drag.copy_modifier.replace(copy) != copy;
            cx.set_active_drag_cursor_style(copy_cursor(copy), window);
            if (snap_changed || copy_changed)
                && let Some((x, y)) = drag.last_pointer.get()
            {
                let (preview, lane_hovered) = self.clip_drag_drop_position(&drag, x, y);
                drag.preview.set(preview);
                drag.lane_hovered.set(lane_hovered);
                cx.notify();
            }
        }
        if let Some(drag) = self.browser.active_audio_drag.clone() {
            let snap_changed = drag.snap_modifier.replace(held) != held;
            let copy_changed = drag.copy_modifier.replace(copy) != copy;
            cx.set_active_drag_cursor_style(copy_cursor(copy), window);
            if (snap_changed || copy_changed)
                && let Some((x, y)) = drag.last_pointer.get()
            {
                let (preview, lane_hovered) = self.browser_audio_drop_position(&drag, x, y);
                drag.preview.set(preview);
                drag.lane_hovered.set(lane_hovered);
                cx.notify();
            }
        }
    }
}
