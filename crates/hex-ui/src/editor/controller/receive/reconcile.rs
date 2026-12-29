//! Post-state reconciliation for project replacement, gestures, playback, and status.
use super::*;

impl EditorView {
    pub(super) fn reconcile_received_event(
        &mut self,
        event: Event,
        post: ReceivePostState,
    ) -> Option<std::path::PathBuf> {
        let ReceivePostState {
            event_state,
            revision,
            clip_cut_completed,
            sampler_edit_complete,
            sampler_load_complete,
            sampler_load_succeeded,
            import_receipt,
            recorded_audio_failed_path,
            bounce_completed,
            bounce_drop_cursor,
            successfully_opened_path,
            scene_duplicate_intent,
            time_duplicate_repeats,
            recovering_refused_resize,
            recovering_refused_time_copy,
            initialize_clip_selection,
            save_confirmation_required,
            bounced_created_tracks,
            clip_drop,
            midi_edit_audition,
            retired_trim,
            group_copy_intent,
            midi_step_complete,
            created_note_selection,
            duplicate_completion,
            track_clipboard_completion,
        } = post;
        if event.project_replaced {
            self.settings.project_target_gain.clear_all();
            self.pending_edits.pending_project_tempo = None;
            self.pending_edits.pending_drum_sampler = None;
            self.session_grid.send_menu_track = None;
            self.session_grid.focused_return = None;
            self.tracks.io.menu = None;
            self.recording.capture_midi.reset();
            self.recording.capture_automation.reset();
            self.settings.playback.pending = None;
            self.interaction.loop_rail_gesture = None;
            self.cancel_midi_note_gesture();
            self.midi_editor.hit_cycle = None;
            self.midi_editor.scene_cache.clear();
            if let Ok(mut cache) = self
                .timeline_caches
                .waveform_geometry_cache
                .try_borrow_mut()
            {
                cache.clear();
            }
            if let Ok(mut cache) = self.audio_detail.waveform_geometry_cache.try_borrow_mut() {
                cache.clear();
            }
            self.midi_editor.piano_beat_start = 0;
            self.midi_editor.piano_beat_span =
                hex_project::BeatTime::from_raw(4 * hex_project::BeatTime::ONE.raw());
            self.project_generation = self.project_generation.saturating_add(1);
            self.audio_pub.document_audio_mode = self
                .persistence
                .requested_audio_mode
                .take()
                .or_else(|| {
                    self.state
                        .as_ref()
                        .and_then(|state| state.canonical_audio_source.as_ref())
                        .map(|snapshot| snapshot.audio_mode())
                })
                .unwrap_or(hex_session::DocumentAudioMode::Resident);
            if self
                .audio_pub
                .pending_audio_result
                .as_ref()
                .is_some_and(|pending| pending.project_generation() <= self.project_generation)
                && let Some(pending) = self.audio_pub.pending_audio_result.take()
            {
                match pending {
                    PendingEditorAudioResult::Opened {
                        project_generation,
                        restart_request,
                        mut audio,
                    } if audio_event_disposition(
                        self.project_generation,
                        self.audio_pub.pending_restart_request,
                        project_generation,
                        restart_request,
                    ) == AudioEventDisposition::Current =>
                    {
                        if self.audio.as_ref().is_some_and(|old| {
                            old.control.has_action_outcomes() && old.control.status().is_none()
                        }) {
                            audio.control.close();
                            self.error =
                                Some("waiting for previous audio outcomes · retry audio".into());
                        } else {
                            self.audio_pub.document_audio_mode = audio.mode;
                            self.audio = Some(audio);
                        }
                        self.audio_pub.pending_restart_request = None;
                    }
                    PendingEditorAudioResult::Unavailable {
                        project_generation,
                        restart_request,
                        error,
                    } if audio_event_disposition(
                        self.project_generation,
                        self.audio_pub.pending_restart_request,
                        project_generation,
                        restart_request,
                    ) == AudioEventDisposition::Current =>
                    {
                        let message = crate::editor::audio_unavailable::unavailable_message(&error);
                        self.status = message.clone();
                        self.error = Some(message.into());
                        self.audio_pub.pending_restart_request = None;
                    }
                    PendingEditorAudioResult::Rebound {
                        project_generation,
                        output_identity,
                    } if project_generation == self.project_generation => {
                        self.apply_output_rebound(output_identity);
                    }
                    result => result.close(),
                }
            }
            self.device_panel.gesture.reset();
            self.device_panel.close_add_menu();
            self.refuse_device_gesture_barriers("device load canceled · project replaced");
            self.interaction.edit_cursor = None;
            self.interaction.timeline_cursor_hover = None;
            self.interaction.clip_drop_cursor_epoch = None;
            self.interaction.locked_play_start = None;
            self.interaction.locked_play_start_drag = None;
            self.interaction.bottom_play_start_marker_bounds.set(None);
            self.interaction.play_start_at_beginning = false;
            self.interaction.escape_stop_armed = false;
            self.interaction.loop_start_over_clip = None;
            self.interaction.selection_loop_start = None;
            self.interaction.clip_paint_gesture = None;
            self.cancel_section_pointer();
            self.interaction.time_selection = None;
            self.interaction.time_selection_project_scope = false;
            self.interaction.time_selection_gesture = None;
            self.interaction.time_range_move_gesture = None;
            self.interaction.pending_time_range_move = None;
            self.interaction.ahead_time_range_move = None;
            self.interaction.suppress_cursor_click = false;
            self.audio_pub.applied_project_revision = None;
            self.audio_pub
                .playback_candidates
                .retain(|candidate| candidate.seek_request_id.is_some());
            self.audio_pub.audible_playback = None;
            self.audio_pub.pending_playback = None;
            self.audio_pub.pending_resident_publication = None;
            self.clear_route_telemetry();
            self.device_panel.degraded_plugins = Default::default();
            self.device_panel.reloading_plugins.clear();
            self.device_panel.plugin_editor_windows.clear();
            self.timeline_caches.drag_lanes.clear();
            self.timeline_caches.track_drop_lanes.clear();
            self.timeline_caches.drag_lane_epochs.clear();
            self.timeline_caches.arrangement_bounds = None;
            self.timeline_caches.arrangement_bounds_epoch = 0;
            self.timeline_caches.main_track_lane_bounds = None;
            self.timeline_caches.main_track_lane_epoch = 0;
            self.retire_active_clip_drag();
            self.interaction.pointer_down = None;
            // The document transaction owns transport and publication during
            // replacement. Reset the UI without revoking a staged effect endpoint.
            self.stop_transport(false);
            self.viewport = None;
            self.interaction.duplicate_intent.reject();
            self.session_grid.pending_scene_duplicate = None;
            self.selected_track = None;
            self.device_panel.main_selected = None;
            self.tracks.selection = crate::editor::selection::TrackSelection::default();
            self.selected_clip = None;
            self.session_grid.selected_scene = None;
            self.session_grid.selected_cell = None;
            self.session_grid.copy_source = None;
            self.session_grid.track_start = 0;
            self.session_grid.scroll_sub_px = 0.0;
            self.tracks.layout.pending_reveal_track = None;
            self.midi_editor.selection.clear();
            self.timeline_nav.arrangement_focus.reset();
            self.reconcile_arrangement_focus();
        } else if let Some(state) = self.state.clone() {
            let previous_clip = self.detail_clip_id();
            if self.session_grid.copy_source.is_some_and(|clip| {
                state.project.midi_clip(clip).is_none()
                    && !state
                        .project
                        .tracks()
                        .iter()
                        .any(|track| track.clips().iter().any(|item| item.id() == clip))
            }) {
                self.session_grid.copy_source = None;
            }
            self.tracks.selection.reconcile(&state.project);
            if self.session_grid.focused_return.is_some_and(|id| {
                state
                    .project
                    .return_tracks()
                    .iter()
                    .all(|ret| ret.id() != id)
            }) {
                self.session_grid.focused_return = None;
            }
            if self.tracks.io.menu.is_some_and(|menu| {
                menu.generation != self.project_generation
                    || state.project.track(menu.track).is_none()
            }) {
                self.tracks.io.menu = None;
            }
            if self
                .session_grid
                .send_menu_track
                .is_some_and(|track| state.project.track(track).is_none())
            {
                self.session_grid.send_menu_track = None;
            }
            self.device_panel
                .reconcile_add_menu(self.project_generation, &state);
            if self.selected_track.is_some() || self.session_grid.focused_return.is_some() {
                self.device_panel.main_selected = None;
            }
            if self.device_panel.main_selected != Some(self.project_generation) {
                // Worker updates must not replace an active range with a clip.
                let range_owns_selection = self.selected_clip.is_none()
                    && self
                        .interaction
                        .edit_cursor
                        .is_some_and(|cursor| cursor.generation == self.project_generation)
                    && (self.interaction.time_selection_gesture.is_some()
                        || self.interaction.time_range_move_gesture.is_some()
                        || self.normalized_time_selection().is_some());
                let previous_primary = self.selected_clip;
                (self.selected_track, self.selected_clip) =
                    selection::reconcile(&state.project, self.selected_track, previous_primary);
                if clip_cut_completed {
                    let survivor = self.surviving_cut_selection(&state.project, state.revision);
                    if previous_primary.is_some() && self.selected_clip != previous_primary {
                        (self.selected_track, self.selected_clip) =
                            selection::reconcile(&state.project, self.selected_track, survivor);
                    }
                }
                if initialize_clip_selection
                    && self.selected_clip.is_none()
                    && let Some((_, track, clip)) = selection::neighbor(&state.project, None, true)
                {
                    self.selected_track = Some(track);
                    self.selected_clip = clip;
                }
                if range_owns_selection {
                    self.selected_clip = None;
                }
            }
            if let Some(clip) = self.selected_clip
                && state.project.session_midi_clip(clip).is_some()
                && let Some(cell) = state.project.session_cells().iter().find(|cell| {
                    matches!(cell.content(), hex_project::SessionCellContent::Midi(item) if item.id() == clip)
                })
            {
                self.selected_track = Some(cell.track());
                self.session_grid.selected_scene = Some(cell.scene());
                self.session_grid.selected_cell = Some((cell.track(), cell.scene()));
            }
            if self
                .session_grid
                .selected_scene
                .is_some_and(|scene| !state.project.scenes().iter().any(|item| item.id() == scene))
            {
                self.session_grid.selected_scene = None;
            }
            if self
                .session_grid
                .selected_cell
                .is_some_and(|(track, scene)| {
                    state.project.track(track).is_none()
                        || !state.project.scenes().iter().any(|item| item.id() == scene)
                })
            {
                self.session_grid.selected_cell = None;
            }
            if self.detail_clip_id() != previous_clip {
                self.cancel_midi_note_gesture();
                self.midi_editor.hit_cycle = None;
                self.midi_editor.selection.clear();
                self.midi_editor.piano_beat_start = 0;
                if let Some(length) = self
                    .detail_clip_id()
                    .and_then(|clip| state.project.midi_source(clip))
                    .map(|source| source.source_length().raw())
                {
                    self.midi_editor.piano_beat_span = hex_project::BeatTime::from_raw(
                        self.midi_editor.piano_beat_span.raw().min(length.max(1)),
                    );
                }
            }
            if let Some(clip) = self
                .detail_clip_id()
                .and_then(|clip| state.project.midi_source(clip))
            {
                // Source markers and Arrangement duration may change independently.
                // Preserve manual navigation across ACKs within the bounded authoring domain.
                let source_length = clip.source_length().raw();
                self.midi_editor.piano_beat_span = hex_project::BeatTime::from_raw(
                    self.midi_editor
                        .piano_beat_span
                        .raw()
                        .min(crate::editor::midi_scene::zoom_limit(source_length))
                        .max(1),
                );
                self.midi_editor.piano_beat_start = crate::editor::midi_scene::clamp_start(
                    self.midi_editor.piano_beat_start,
                    self.midi_editor.piano_beat_span.raw(),
                );
                let valid = clip.notes().iter().map(|note| note.id());
                match self.midi_editor.selection.retain_valid(valid) {
                    Ok(true) => {
                        self.midi_editor.note_gesture = None;
                        self.midi_editor.group_gesture = None;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        self.midi_editor.selection.clear();
                        self.midi_editor.note_gesture = None;
                        self.midi_editor.group_gesture = None;
                        self.error = Some(error.into());
                    }
                }
            } else if self.midi_editor.selection.clear() {
                self.midi_editor.note_gesture = None;
                self.midi_editor.group_gesture = None;
            }
        }
        self.audio_pub.audio_admission.canonical_revision(
            crate::editor::audio_admission::ProjectRevision {
                generation: self.project_generation,
                revision,
            },
        );
        let track_clipboard_handled = track_clipboard_completion.is_some();
        if let Some(completion) = track_clipboard_completion {
            self.complete_track_clipboard(completion);
        }
        if let Some(completion) = duplicate_completion {
            self.complete_clip_duplicate(completion);
        } else if let Some(hex_project::Created::Scene(scene)) = event.created {
            if let Some(intent) = scene_duplicate_intent {
                if intent.select_on_completion
                    && intent.project_generation == self.project_generation
                    && self.mode == crate::editor::EditorMode::Session
                    && !self.persistence.opening_project
                    && !self.persistence.close_prompt_open
                    && self.audio_pub.recovery.generation().is_none()
                    && self.session_grid.selected_scene == Some(intent.source_scene)
                    && self.session_grid.selected_cell.is_none()
                {
                    self.select_session_scene(scene);
                }
            } else if self.mode == crate::editor::EditorMode::Session {
                self.select_session_scene(scene);
            }
        } else if let Some(hex_project::Created::Clips { first, last }) = event.created {
            if let Some(intent) = group_copy_intent
                && intent.is_current(self)
            {
                let count = self.state.as_ref().map_or(0, |state| {
                    intent.expected_count(&state.project, first, last)
                });
                self.select_copied_group(first, last, count);
            }
            if !bounced_created_tracks.is_empty() {
                self.reconcile_arrangement_focus();
                self.timeline_nav
                    .arrangement_focus
                    .reveal_created_tracks(&bounced_created_tracks);
                self.reconcile_arrangement_focus();
            }
        } else if let Some(hex_project::Created::Track(track)) = event.created
            // Pad channels have no lane. Keep the rack (or a later user
            // selection) in focus when its channel finishes loading.
            && !event.state.project.track(track).is_some_and(hex_project::Track::is_drum_pad)
            && !self.tracks.name.is_editing()
            && clip_drop.as_ref().is_none_or(|(cursor, moved)| {
                moved.is_none()
                    || cursor.track != track
                    || self.interaction.selection_intent_epoch == Some(cursor.epoch)
            })
        {
            let moved_selection = self.selected_track == Some(track)
                && clip_drop
                    .as_ref()
                    .is_some_and(|(cursor, moved)| cursor.track == track && moved.is_some());
            self.session_grid.focused_return = None;
            self.device_panel.main_selected = None;
            if let Some(state) = &self.state {
                self.tracks
                    .selection
                    .select(&state.project, track, false, false);
            }
            self.midi_editor.note_gesture = None;
            self.midi_editor.group_gesture = None;
            self.selected_track = Some(track);
            if !moved_selection {
                self.selected_clip = None;
                self.midi_editor.selection.clear();
            }
            self.reconcile_arrangement_focus();
            self.timeline_nav
                .arrangement_focus
                .reveal_created_track(track);
            self.reconcile_arrangement_focus();
            if !event.project_replaced
                && event.error.is_none()
                && self.state.as_ref().is_some_and(|state| {
                    state
                        .project
                        .track(track)
                        .is_some_and(hex_project::Track::is_group)
                })
            {
                self.reveal_group_head_into_view(track);
            }
        } else if let Some(hex_project::Created::Tracks { first, last }) = event.created
            && !track_clipboard_handled
            && !self.tracks.name.is_editing()
        {
            let ids: Vec<_> = self
                .state
                .as_ref()
                .map(|state| {
                    state
                        .project
                        .tracks()
                        .iter()
                        .map(hex_project::Track::id)
                        .filter(|id| *id >= first && *id <= last)
                        .collect()
                })
                .unwrap_or_default();
            if !ids.is_empty() {
                self.tracks.selection.replace(&ids);
                if self.selected_track.is_none_or(|id| !ids.contains(&id)) {
                    self.selected_track = ids.last().copied();
                }
                self.reconcile_arrangement_focus();
                self.timeline_nav
                    .arrangement_focus
                    .reveal_created_tracks(&ids);
                self.reconcile_arrangement_focus();
            }
        } else if let Some(hex_project::Created::Clip(clip)) = event.created
            && !self.tracks.name.is_editing()
        {
            let track = self.state.as_ref().and_then(|state| {
                state
                    .project
                    .tracks()
                    .iter()
                    .find(|track| {
                        track.clips().iter().any(|item| item.id() == clip)
                            || track.midi_clips().iter().any(|item| item.id() == clip)
                    })
                    .map(|track| track.id())
            });
            if let Some(track) = track {
                self.midi_editor.note_gesture = None;
                self.midi_editor.group_gesture = None;
                self.selected_track = Some(track);
                self.selected_clip = Some(clip);
                self.interaction.clip_selection.only(track, clip);
                self.midi_editor.piano_beat_start = 0;
                self.midi_editor.hit_cycle = None;
                self.midi_editor.selection.clear();
            }
        } else if let Some(hex_project::Created::SessionClip(clip)) = event.created
            && !self.tracks.name.is_editing()
        {
            let owner = self.state.as_ref().and_then(|state| {
                state.project.session_cells().iter().find_map(|cell| {
                    let is_midi = matches!(
                        cell.content(),
                        hex_project::SessionCellContent::Midi(item) if item.id() == clip
                    );
                    let is_audio = matches!(
                        cell.content(),
                        hex_project::SessionCellContent::Audio(item) if item.id() == clip
                    );
                    (is_midi || is_audio).then_some((cell.track(), cell.scene(), is_midi))
                })
            });
            if let Some((track, scene, is_midi)) = owner {
                if is_midi {
                    self.select_session_midi(track, scene, clip);
                } else {
                    self.select_session_cell(track, scene);
                }
            }
        }
        if let Some(ack) = event.tuning_gesture_ack.as_ref() {
            let key = self.settings.tuning.client.snapshot().map(|s| s.key);
            let matched = self
                .settings
                .tuning
                .client
                .acknowledge_with_snapshot(ack, event.active_tuning_gesture);
            let retired = !event.tuning_gesture_request
                && event.active_tuning_gesture.is_none()
                && key == Some(ack.key);
            if !ack.accepted
                && (matched || retired)
                && (retired
                    || matches!(
                        ack.phase,
                        hex_session::tuning_gesture::TuningGesturePhase::Begin
                            | hex_session::tuning_gesture::TuningGesturePhase::Commit
                            | hex_session::tuning_gesture::TuningGesturePhase::Cancel
                    ))
            {
                self.refuse_tuning_barriers();
            }
            if !event.tuning_gesture_request
                && event.active_tuning_gesture.is_none()
                && key == Some(ack.key)
            {
                self.settings.tuning.client.reset();
            }
            if let Some(reason) = ack.reason.as_ref() {
                self.settings.tuning.error = Some(reason.clone());
            }
        }
        if event.project_replaced {
            self.settings.tuning.client.reset();
        }
        // Canonical publication remains independent of audio availability.
        // Active or rejected transient gestures retain their applied table.
        if event.tuning_preview.is_none()
            && event.active_tuning_gesture.is_none()
            && self.settings.tuning.client.snapshot().is_none()
        {
            self.settings.tuning.broadcast.observe(
                self.project_generation,
                revision,
                event_state.project.tuning(),
            );
        }
        if let Some(result) = event.tuning_library.as_ref() {
            self.tuning_library_complete(result);
        }
        if event.active_device_gesture.is_none()
            && let Some(ack) = event.gesture_ack.as_ref()
            && self
                .device_panel
                .gesture
                .snapshot()
                .is_some_and(|snapshot| {
                    snapshot.key == ack.key
                        && matches!(
                            snapshot.target,
                            hex_session::device_gesture::GestureTarget::PluginParameter { .. }
                        )
                })
        {
            self.probe_failed_plugin_automation();
        }
        let mut matched_scroll_ack = None;
        if event.gesture_protocol_ack
            && let Some(ack) = event.gesture_ack.as_ref()
        {
            if self.acknowledge_device_gesture_with_snapshot(ack, event.active_device_gesture) {
                matched_scroll_ack = Some(ack);
            }
        } else if let Some(ack) = event.gesture_ack.as_ref()
            && let Some(reason) = ack.reason.as_ref()
            && !self.audio_pub.recovery.holds_stranded_gesture_for(ack.key)
        {
            self.error = Some(reason.clone().into());
        }
        self.observe_vst3_automation_arm(
            event.project_replaced,
            event.gesture_ack.as_ref(),
            event.active_device_gesture.is_some(),
            revision,
        );
        if crate::editor::device_gesture::actor_retired_gesture(
            event.project_replaced,
            event.active_device_gesture.is_some(),
            event.gesture_ack.as_ref(),
            self.device_panel
                .gesture
                .snapshot()
                .map(|snapshot| snapshot.key),
        ) && self.device_panel.gesture.snapshot().is_some()
        {
            self.refuse_deferred_tuning_writes();
            if crate::editor::device_gesture::retire_failed_tuning_library_barriers(
                &mut self.device_panel.gesture_barriers,
            ) {
                self.settings.tuning.library_pending = None;
            }
            if let Some(snapshot) = self.device_panel.gesture.snapshot() {
                self.bind_tuning_library_device_terminal(snapshot.key, false);
            }
            if event.project_replaced {
                self.refuse_device_gesture_barriers("device load canceled · project replaced");
            } else {
                self.refuse_catalog_barriers("device load canceled · device edit was retired");
            }
            self.device_panel.gesture.reset();
            crate::editor::device_gesture::retire_deferred(
                &mut self.pending_requests,
                &mut self.device_panel.gesture_barriers,
                event.project_replaced,
            );
        }
        crate::editor::device_panel::eq_scroll_after_worker_event(
            self,
            matched_scroll_ack,
            event.project_replaced,
        );
        if let Some(preview) = event.device_preview.as_ref().filter(|preview| {
            preview.identity.project_generation == self.project_generation
                && preview.identity.canonical_revision == revision
        }) {
            self.device_panel.resident_preview = Some(hex_session::service::DevicePreview {
                identity: preview.identity,
                state: Arc::clone(&preview.state),
            });
        }
        if let Some(preview) = event.tuning_preview.as_ref().filter(|preview| {
            preview.identity.project_generation == self.project_generation
                && preview.identity.canonical_revision == revision
        }) {
            self.audio_pub.resident_tuning_preview = Some(hex_session::service::TuningPreview {
                identity: preview.identity,
                state: Arc::clone(&preview.state),
            });
        }
        let playback_capability =
            event
                .playback
                .as_ref()
                .map(|playback| match playback.session_capability() {
                    hex_engine::SessionCapability::Unavailable(error) => Some(
                        hex_session::service::text::lowercase_outside_verbatim(&error.to_string()),
                    ),
                    _ => None,
                });
        let mut stopped_restore_error = None;
        let event_playback = event.playback;
        if self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::VerifiedStreaming
            && event_playback.is_some()
        {
            self.error = Some("worker returned resident playback for verified streaming".into());
        }
        if let Some(mut playback) = event_playback.filter(|_| {
            self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
        }) {
            if event.stopped_playback_restore_complete {
                self.audio_pub.stopped_playback_restore =
                    Some(crate::editor::audio_admission::StoppedPlaybackRestore::Ready);
                // Preserve the transient click toggle across the stopped reset.
                // Voice/filter histories and the transport still start fresh.
                let desired_metronome = self
                    .audio_pub
                    .desired_metronome
                    .unwrap_or_else(|| self.metronome_enabled());
                if let Err(reason) =
                    playback.try_apply_action(PlaybackAction::SetMetronome(desired_metronome))
                {
                    stopped_restore_error = Some(reason.message().to_owned());
                }
            }
            let previous_reset = self
                .audio_pub
                .pending_playback
                .as_ref()
                .map(|pending| (pending.project_generation, pending.install_fresh_runtime));
            let source_state = event
                .device_preview
                .as_ref()
                .filter(|preview| {
                    preview.identity.project_generation == self.project_generation
                        && preview.identity.canonical_revision == revision
                })
                .map(|preview| Arc::clone(&preview.state))
                .or_else(|| {
                    event
                        .tuning_preview
                        .as_ref()
                        .filter(|p| {
                            p.identity.project_generation == self.project_generation
                                && p.identity.canonical_revision == revision
                        })
                        .map(|p| Arc::clone(&p.state))
                })
                .unwrap_or_else(|| Arc::clone(&event_state));
            let preview_identity = event
                .device_preview
                .as_ref()
                .filter(|preview| {
                    preview.identity.project_generation == self.project_generation
                        && preview.identity.canonical_revision == revision
                })
                .map(|preview| preview.identity);
            self.retire_seek_before_playback_replacement(preview_identity);
            // Retain the immutable source identity before Playback ownership can
            // move into the audio publication queue.
            let prepared_revision = playback.prepared_revision().cloned();
            let mut pending =
                pending_playback_for_state(source_state, self.project_generation, playback);
            pending.prepared_revision = prepared_revision;
            pending.device_preview_identity = preview_identity;
            pending.tuning_preview_identity = event
                .tuning_preview
                .as_ref()
                .filter(|p| {
                    p.identity.project_generation == self.project_generation
                        && p.identity.canonical_revision == revision
                })
                .map(|p| p.identity);
            pending.install_fresh_runtime = retained_install_fresh_policy(
                event.project_replaced || event.stopped_playback_restore_complete,
                self.project_generation,
                previous_reset,
            );
            self.audio_pub.pending_playback = Some(pending);
        }
        if let Some(summary) = event.history_summary {
            self.history_summary = summary;
        } else if event.project_replaced {
            self.history_summary = Arc::default();
        }
        if event.request_complete
            || event.project_replaced
            || event.error.is_some()
            || event.history_feedback.is_some()
        {
            self.history_feedback = event
                .history_feedback
                .map(|message| (message, std::time::Instant::now()));
        }
        if let Some(status) = event.status {
            self.status = status;
            self.error = None;
        } else if event.save_complete && event.error.is_some() && !save_confirmation_required {
            self.status = "project was not saved".into();
        } else if event.open_complete && event.error.is_some() {
            self.status =
                if event.error.as_deref() == Some(hex_session::service::PROJECT_OPEN_CANCELLED) {
                    hex_session::service::PROJECT_OPEN_CANCELLED.into()
                } else {
                    "project was not opened".into()
                };
        } else if bounce_completed && event.error.is_some() {
            self.status = "arrangement was not bounced".into();
        }
        if recovering_refused_resize {
            self.status = "restarting audio · clip edit will apply when ready".into();
        } else if recovering_refused_time_copy {
            self.status = "restarting audio · time will be duplicated when ready".into();
        }
        let bounce_had_error =
            bounce_completed && (event.error.is_some() || event.project_replaced);
        if let Some(error) = event
            .error
            .filter(|_| !recovering_refused_time_copy && !recovering_refused_resize)
        {
            let mut displayed: crate::editor::display_error::DisplayError = event
                .audio_batch_failure
                .map_or_else(|| error.into(), Into::into);
            if let Some(path) = recorded_audio_failed_path {
                displayed = displayed.with_context(&format!(
                    "take retained at {}",
                    hex_session::service::text::verbatim(path.display())
                ));
            }
            self.error = Some(displayed);
        } else if let Some(error) = stopped_restore_error {
            self.error = Some(error.into());
        }
        if let Some(message) = playback_capability {
            self.session_grid.capability_message = message.clone();
            if let Some(message) = message {
                self.error = Some(message.into());
            }
        }
        if let Some(reason) = self.take_catalog_barrier_error() {
            self.error = Some(reason.into());
        }
        self.finish_sampler_parameter(sampler_edit_complete);
        self.first_sampler_load_complete(sampler_load_complete, sampler_load_succeeded);
        self.reconcile_publication_observation();
        if event.request_complete
            && !event.gesture_request
            && !event.tuning_gesture_request
            && self.mode == crate::editor::EditorMode::Session
            && self.session_grid.selected_cell.is_none()
            && self.session_grid.selected_scene.is_some()
        {
            self.reveal_session_position(None, self.session_grid.selected_scene);
        }
        // Canonical state, generation, gain/loop display extent and selection
        // have now been installed. Normalize only the locally retired owner.
        self.normalize_completed_trim_viewport(retired_trim);
        use crate::editor::midi_pending_drag::EditAudition;
        let clip = self.detail_clip_id();
        let audition_created =
            matches!(midi_edit_audition, Some(EditAudition::Created(id)) if clip == Some(id));
        self.apply_created_note_selection(created_note_selection, audition_created);
        if matches!(midi_edit_audition, Some(EditAudition::Moved(id)) if clip == Some(id)) {
            self.audition_midi_selection();
        }
        self.apply_completed_midi_step(midi_step_complete);
        if let Some((cursor, moved_clip)) =
            clip_drop.or(bounce_drop_cursor.map(|cursor| (cursor, None)))
        {
            self.install_drop_cursor(cursor, moved_clip);
        }
        if let Some(path) = &successfully_opened_path {
            self.check_leftover_recovery(Some(path.clone()));
        }
        if !self.device_panel.reloading_plugins.is_empty()
            && self.worker_requests_pending == 0
            && !self
                .queued_requests()
                .any(|request| matches!(request, Request::ReloadPlugin { .. }))
        {
            self.device_panel.reloading_plugins.clear();
        }
        if let Some((display, success)) = import_receipt {
            self.continue_import(display, success);
        }
        self.start_ahead_time_duplicate();
        self.continue_time_duplicate(time_duplicate_repeats);
        let _ = (bounce_completed, bounce_had_error);
        successfully_opened_path
    }
}
