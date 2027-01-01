//! Arrangement clip drop commit and drag-modifier refresh.

use super::logic::{
    ClipDrag, ClipDropDestination, DropState, context_is_current, copy_command, group_position,
    is_current, is_noop, move_command, move_to_new_track_command,
};
use super::payloads::copy_cursor;
use crate::editor::EditorView;
use gpui::{Context, Window};
use hex_project::{Command, TrackId};
use hex_session::service::Request;
use std::rc::Rc;

impl EditorView {
    pub(in crate::editor) fn drop_clip_to_new_track(
        &mut self,
        drag: &ClipDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        drag.snap_modifier.set(window.modifiers().secondary());
        self.set_clip_alignment(drag, window.modifiers().shift);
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
        let command = if drag.moves_with_chain() {
            Command::from(hex_project::ClipCommand::MoveClipWithChain {
                clip: drag.clip,
                source: drag.source_track,
                before_track,
                position: group_position(position),
                setup: None,
            })
        } else {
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
            let is_group = drag.group.borrow().ids.len() > 1;
            if is_group {
                let clips = drag.group.borrow().ids.clone();
                if drag.alias_copy() {
                    Command::from(hex_project::ClipCommand::DuplicateAliasClipsToNewTracks {
                        clips,
                        anchor: drag.clip,
                        before_track,
                        position: group_position(position),
                        initial_gain: Some(gain),
                    })
                } else {
                    Command::from(hex_project::ClipCommand::MoveClipsToNewTracks {
                        clips,
                        anchor: drag.clip,
                        before_track,
                        position: group_position(position),
                        copy: drag.copy_modifier.get(),
                        initial_gain: Some(gain),
                    })
                }
            } else if drag.alias_copy() {
                Command::from(hex_project::ClipCommand::DuplicateAliasClipToNewTrack {
                    initial_gain: Some(gain),
                    clip: drag.clip,
                    name,
                    before_track,
                    position: group_position(position),
                })
            } else {
                move_to_new_track_command(drag.clip, name, before_track, position, gain)
            }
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
        drag.snap_modifier.set(window.modifiers().secondary());
        self.set_clip_alignment(drag, window.modifiers().shift);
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
            if self.any_drag_bounce_active() {
                self.take_merge_bounce_drag();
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
        let is_noop_drop = is_noop(drag, &drop_state);
        let source = std::sync::Arc::clone(&state.project);
        drag.destination
            .set(Some(ClipDropDestination::ExistingTrack(target_track)));
        if self.take_merge_bounce_drag() {
            self.drop_clip_merge_bounce(drag, target_track, preview);
            cx.notify();
            return;
        }
        if std::mem::take(&mut self.persistence.drag_bounce_held) {
            self.drop_clip_bounce(drag, target_track, preview);
            cx.notify();
            return;
        }
        if is_noop_drop {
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
        modifiers: gpui::Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let held = modifiers.secondary();
        if let Some(drag) = &self.browser.saved_clip {
            self.hover_library_item(drag, window.mouse_position(), held, cx);
        }
        let copy = modifiers.alt;
        if let Some(drag) = self.interaction.active_clip_drag.clone() {
            let alignment_changed = self.set_clip_alignment(&drag, modifiers.shift);
            let snap_changed = drag.snap_modifier.replace(held) != held;
            let copy_changed = drag.copy_modifier.replace(copy) != copy;
            cx.set_active_drag_cursor_style(copy_cursor(drag.copies_clip()), window);
            if (snap_changed || copy_changed || alignment_changed)
                && let Some((x, y)) = drag.last_pointer.get()
            {
                let (preview, lane_hovered) = self.clip_drag_drop_position(&drag, x, y);
                drag.preview.set(preview);
                drag.lane_hovered.set(lane_hovered);
                self.sync_held_clip_move_audition();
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
