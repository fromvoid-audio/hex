//! Selection, transport toggle, track switch, and viewport helpers for `EditorView`.

use super::*;

/// Pause must leave the recording source live until the worker releases its hold.
/// A stalled worker can delay the first stop briefly. A repeated stop always resets.
#[derive(Clone, Copy)]
pub(super) struct RecordPause {
    generation: u64,
    output: Option<u64>,
    key: Option<hex_session::device_gesture::GestureKey>,
    stop: bool,
    deadline: std::time::Instant,
}

impl EditorView {
    pub(super) fn selected(&self) -> Option<(TrackId, ClipId)> {
        Some((self.selected_track?, self.selected_clip?))
    }

    pub(super) fn selected_clip_data(&self) -> Option<(TrackId, ClipId, u64, u64, u64, u64)> {
        let (track_id, clip_id) = self.selected()?;
        let state = self.state.as_ref()?;
        let track = state.project.track(track_id)?;
        let clip = track.clips().iter().find(|clip| clip.id() == clip_id)?;
        Some((
            track_id,
            clip_id,
            clip.start(),
            clip.duration(),
            clip.source_offset(),
            clip.source_length(),
        ))
    }

    pub(super) fn select_track(&mut self, track: TrackId, window: &mut Window) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        if self
            .tracks
            .selection
            .select(&state.project, track, false, false)
        {
            self.focus_selected_track(track, window);
        }
    }

    pub(super) fn focus_selected_track(&mut self, track: TrackId, window: &mut Window) {
        self.advance_selection_intent();
        let header_focused = self.track_header_focused(window);
        self.interaction.duplicate_intent.cancel_chain();
        self.midi_editor.note_gesture = None;
        self.midi_editor.hit_cycle = None;
        self.focus_track_details(window);
        self.selected_track = Some(track);
        if let Some(state) = self.state.as_ref() {
            self.tracks.gain_lane.change_owner(track, &state.project);
        }
        self.session_grid.focused_return = None;
        self.selected_clip = None;
        self.midi_editor.selection.clear();
        self.update_track_selection_status();
        if header_focused {
            self.focus_track_header_after_navigation(track, window);
        }
    }

    pub(super) fn toggle_play(&mut self) {
        self.toggle_play_with_clip_cursor(None);
    }

    /// One start can be waiting at several stages of an edit. Withdraw all
    /// start requests together, leaving the edit and its restore in place.
    pub(super) fn cancel_waiting_play(&mut self) -> bool {
        let settings = self.settings.playback.pending.take();
        let publication = self.audio_pub.deferred_toggle_play.take();
        let deferred = self.audio_pub.deferred_play.take();
        let sampler = self.device_panel.sampler_edit_resume.take();
        let latency = match &mut self.audio_pub.latency_rebuild {
            Some(audio_admission::LatencyRebuild::Restoring { resume, .. }) => {
                std::mem::take(resume)
            }
            _ => false,
        };
        settings.is_some()
            || publication.is_some()
            || deferred.is_some()
            || sampler.is_some()
            || latency
    }

    /// Start at `frame`, or continue from there when already playing. Replaces a
    /// start that is still waiting, where the toggle would cancel it.
    pub(super) fn play_from(&mut self, frame: u64) {
        let playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire));
        if self.desired_playing(playing) {
            self.request_seek(frame);
            return;
        }
        self.cancel_waiting_play();
        self.toggle_play_with_clip_cursor(Some(frame));
    }

    pub(super) fn toggle_play_with_clip_cursor(&mut self, clip_cursor: Option<u64>) {
        self.interaction.escape_stop_armed = false;
        if self.persistence.opening_project || self.persistence.close_prompt_open {
            self.error = Some("project change pending · playback is paused".into());
            return;
        }
        let device_playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire));
        if self.cancel_waiting_play() {
            self.status = "playback start cancelled".into();
            if self.desired_playing(device_playing) {
                self.pause_from_play_toggle();
            }
            return;
        }
        if self.count_remaining().is_some() && !device_playing {
            self.cancel_pre_roll();
            self.cancel_cell_launch();
            self.status = "pre-roll cancelled".into();
            return;
        }
        if !self.desired_playing(device_playing) && self.count_before_play(clip_cursor) {
            return;
        }
        self.continue_play_toggle(clip_cursor, device_playing);
    }

    pub(super) fn continue_play_toggle(&mut self, clip_cursor: Option<u64>, device_playing: bool) {
        if self.audio_pub.recovery.generation().is_some() {
            self.queue_normal_play(self.playback_start_frame_with_cursor(None, clip_cursor));
            return;
        }
        if self.audio_pub.stopped_playback_restore.is_some()
            && !self.timeline_nav.sections.pending()
        {
            if self.desired_playing(device_playing) {
                self.pause_from_play_toggle();
            } else if self.audio_pub.deferred_play.take().is_some() {
                self.status = "playback start cancelled".into();
            } else {
                self.queue_normal_play(self.playback_start_frame_with_cursor(None, clip_cursor));
            }
            return;
        }
        if self.section_install_pending() {
            if self.desired_playing(device_playing) {
                self.pause_from_play_toggle();
            } else if let Some(source) = self.section_copy_play_source() {
                if let Some(frame) = self.section_copy_play_start() {
                    self.queue_section_copy_play(frame, source);
                } else {
                    self.error = Some("applying edit · wait for audio".into());
                }
            } else {
                self.error = Some("applying edit · wait for audio".into());
            }
            return;
        }
        let start_frame = self.playback_start_frame_with_cursor(None, clip_cursor);
        let action = self.play_toggle_action(device_playing, start_frame);
        if !matches!(action, arrangement_seek::ToggleAction::Pause)
            && self.device_panel.pending_plugin_effect.is_some()
            && let Some(output) = self
                .audio
                .as_ref()
                .and_then(|audio| audio.control.output_identity())
        {
            self.defer_toggle_play(
                start_frame,
                TogglePlayTarget::DeviceProposal {
                    output,
                    resume_revision: None,
                },
            );
            return;
        }
        // A refused republish cannot supply a new source. Let normal Play
        // request stopped restoration even while the worker is finishing
        // that refusal, before waiting for a publication that cannot arrive.
        if !matches!(action, arrangement_seek::ToggleAction::Pause)
            && self.paused_republish_exhausted_for_current()
            && self.normal_start_source().is_none()
        {
            self.queue_normal_play(start_frame);
            return;
        }
        if !matches!(action, arrangement_seek::ToggleAction::Pause)
            && (self.audio_publication_pending()
                || self.device_panel.gesture.has_submitted_request()
                // The callback can finish publication before the editor receives
                // the matching snapshot. Keep Play cancellable until they agree.
                || (self.worker_requests_pending != 0 && self.normal_start_source().is_none()))
            && self.can_defer_toggle_play_for_inflight_publication()
        {
            self.defer_toggle_play(start_frame, TogglePlayTarget::Publication);
            return;
        }
        match action {
            arrangement_seek::ToggleAction::Pause => self.pause_from_play_toggle(),
            arrangement_seek::ToggleAction::PlayFrom(frame) => {
                // Offline UI tests construct `EditorView` without an audio
                // output (`self.audio == None`) and inspect
                // `last_transport_command` as a routing diagnostic, matching
                // `pause_from_play_toggle`. Live audio fencing in
                // `queue_normal_play` still runs unchanged.
                #[cfg(test)]
                if self.audio.is_none()
                    && !self.settings.playback.loading
                    && !self.has_degraded_vst3_output()
                    && self.audio_pub.pending_audio_commands.is_empty()
                    && self.audio_pub.stopped_playback_restore.is_none()
                {
                    self.test_probes.last_transport_command =
                        Some(PlaybackCommand::PlayFrom(frame));
                }
                self.queue_normal_play(frame);
            }
            arrangement_seek::ToggleAction::Unavailable => {
                if self.has_degraded_vst3_output()
                    || (self.audio_pub.document_audio_mode
                        == hex_session::DocumentAudioMode::Resident
                        && self.normal_start_source().is_some())
                {
                    self.queue_normal_play(start_frame);
                } else if self.can_defer_toggle_play_for_inflight_publication() {
                    self.defer_toggle_play(start_frame, TogglePlayTarget::Publication);
                } else {
                    self.error = Some("playback source is unavailable · cannot seek safely".into());
                }
            }
        }
    }

    pub(in crate::editor) fn reload_plugin_device(
        &mut self,
        device: hex_project::DeviceId,
        cx: &mut Context<Self>,
    ) {
        if self.device_panel.reloading_plugins.contains(&device)
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
        {
            return;
        }
        if self.enqueue(Request::ReloadPlugin {
            project_generation: self.project_generation,
            device,
        }) {
            self.device_panel.reloading_plugins.insert(device);
            self.status = "reloading vst3 plugin".into();
            self.error = None;
        }
        cx.notify();
    }

    pub(super) fn defer_toggle_play(&mut self, frame: u64, target: TogglePlayTarget) {
        self.defer_toggle_play_with_retries(
            frame,
            target,
            super::MAX_PLAY_START_BUSY_RETRIES,
            hex_engine::PlaybackStartFade::Audition,
        );
    }

    pub(super) fn defer_toggle_play_with_retries(
        &mut self,
        frame: u64,
        target: TogglePlayTarget,
        busy_retries_remaining: u8,
        fade: hex_engine::PlaybackStartFade,
    ) {
        self.audio_pub.deferred_toggle_play = Some(DeferredTogglePlay {
            frame,
            generation: self.project_generation,
            target,
            busy_retries_remaining,
            fade,
        });
        self.status = "applying audio update · playback starts when ready".into();
        user_errors::clear_stale_playback_unavailable_error(&mut self.error);
        self.wake_poll();
    }

    pub(super) fn record_play_start_retry(
        &mut self,
        ticket: u64,
        frame: u64,
        fade: hex_engine::PlaybackStartFade,
    ) {
        self.audio_pub
            .record_play_start_retry(ticket, self.project_generation, frame, fade);
    }

    pub(super) fn pause_from_play_toggle(&mut self) {
        self.cancel_cell_joins();
        self.cancel_pre_roll();
        self.cancel_cell_launch();
        if self.midi_editor.recorder.blocks_edits() || self.recording.audio.blocks_edits() {
            self.stop();
            return;
        }
        self.recording.mode.end_record_attempt();
        if self.automation_record_armed() {
            self.finish_automation_pass_before_stop();
        }
        self.audio_pub.deferred_toggle_play = None;
        self.audio_pub.pending_play_start_retry = None;
        self.audio_pub.deferred_metadata_seek = None;
        if self.wait_for_plugin_releases(false) {
            return;
        }
        self.dispatch_toggle_pause();
    }
    pub(in crate::editor) fn wait_for_plugin_releases(&mut self, stop: bool) -> bool {
        let key = self
            .device_panel
            .gesture
            .snapshot()
            .filter(|active| {
                self.owns_vst3_recording(active.key)
                    && self.device_panel.gesture.has_pending_terminal()
            })
            .map(|active| active.key);
        if ((!stop && key.is_some()) || self.recording.native_automation.releasing_plugins())
            && self.audio_pub.deferred_record_pause.is_none()
        {
            self.audio_pub.deferred_record_pause = Some(RecordPause {
                generation: self.project_generation,
                output: self
                    .audio
                    .as_ref()
                    .and_then(|audio| audio.control.output_identity()),
                key,
                stop,
                deadline: std::time::Instant::now() + std::time::Duration::from_millis(250),
            });
            self.wake_poll();
            return true;
        }
        false
    }

    pub(super) fn tick_record_pause(&mut self, now: std::time::Instant) -> bool {
        let Some(pause) = self.audio_pub.deferred_record_pause else {
            return false;
        };
        if pause.generation != self.project_generation
            || pause.output
                != self
                    .audio
                    .as_ref()
                    .and_then(|audio| audio.control.output_identity())
        {
            self.audio_pub.deferred_record_pause = None;
            return true;
        }
        if now < pause.deadline
            && (self.recording.native_automation.releasing_plugins()
                || (pause.key.is_some_and(|key| self.owns_vst3_recording(key))
                    && self.device_panel.gesture.has_pending_terminal()))
        {
            return false;
        }
        self.audio_pub.deferred_record_pause = None;
        if pause.stop {
            self.stop_transport(true);
        } else {
            self.dispatch_toggle_pause();
        }
        true
    }

    fn dispatch_toggle_pause(&mut self) {
        #[cfg(test)]
        {
            self.test_probes.last_transport_command = Some(PlaybackCommand::Pause);
        }
        self.queue_audio_command(PlaybackCommand::Pause);
        // This graph's live VST3 history is intentional. Leave it on the
        // callback until another Play supplies input or priority Stop resets it.
        if !self.desired_playing(true) {
            self.release_unlocked_arms();
            self.audio_pub.vst3_dsp_dirty = false;
        }
    }

    /// A Stop reset supplies absolute frame zero until the next selection
    /// intent or project replacement. It leaves the edit cursor, ranges, clip
    /// selection, play-start lock and loop intact. Follow confines ordinary
    /// starts to the scope and always honors a valid locked start.
    pub(super) fn playback_start_frame(&self) -> u64 {
        self.playback_start_frame_with_section_override(None)
    }

    pub(super) fn playback_start_frame_with_section_override(&self, section: Option<u64>) -> u64 {
        self.playback_start_frame_with_cursor(section, None)
    }

    pub(super) fn playback_start_frame_with_cursor(
        &self,
        section: Option<u64>,
        clip_cursor: Option<u64>,
    ) -> u64 {
        let scope =
            if self.mode == EditorMode::Arrangement && self.interaction.scope_follow.enabled() {
                self.state().and_then(|state| state.project.loop_region())
            } else {
                None
            };
        let reset = self.interaction.play_start_at_beginning;
        if (!reset || scope.is_some())
            && let Some(cursor) = self.valid_locked_play_start()
        {
            return cursor.frame;
        }
        let start = if reset {
            0
        } else {
            self.unpinned_playback_start_frame(section, clip_cursor)
        };
        match scope {
            Some(region) if !(region.start()..region.end()).contains(&start) => region.start(),
            _ => start,
        }
    }

    /// Resolve the current Arrangement target independently of the pinned marker
    /// and the transport's temporary return-to-zero override.
    pub(super) fn unpinned_playback_start_frame(
        &self,
        section: Option<u64>,
        clip_cursor: Option<u64>,
    ) -> u64 {
        if let Some(frame) = clip_cursor {
            return frame;
        }
        if let Some((epoch, region)) = self.interaction.selection_loop_start
            && self.interaction.selection_intent_epoch == Some(epoch)
            && self
                .state
                .as_ref()
                .and_then(|state| state.project.loop_region())
                == Some(region)
        {
            return region.start();
        }
        // The user's placed position wins, even outside an enabled loop; the
        // acknowledged canonical loop only supplies a start when none is placed.
        // Enabling the loop retires an earlier point cursor (Pulse #3838).
        // A whole-rectangle selection replaces the point cursor, not a time range.
        // In automation mode, a point cursor placed in an automation lane wins
        // over a retained background clip time selection.
        if self.tracks.automation_view.enabled
            && let Some(cursor) = self.project_point_cursor()
        {
            return cursor.frame;
        }
        if let Some((start, _)) = self.selected_time_span() {
            return start;
        }
        if let Some(frame) = self.selected_arrangement_play_start() {
            return section.unwrap_or(frame);
        }
        if let Some(cursor) = self
            .interaction
            .edit_cursor
            .filter(|cursor| cursor.generation == self.project_generation)
        {
            return cursor.frame;
        }
        self.state
            .as_ref()
            .and_then(|state| state.project.loop_region())
            .filter(|region| region.enabled())
            .map_or(0, |region| region.start())
    }

    pub(super) fn observe_track_switch_view(
        &mut self,
        mut view: hex_session::service::TrackSwitchViewObservation,
    ) -> bool {
        let Some(installed) = self.state.as_ref().map(|state| state.revision) else {
            return false;
        };
        let predecessor = self
            .diagnostics
            .track_switch_observation
            .as_ref()
            .filter(|old| old.project_generation == self.project_generation)
            .map_or(installed, |old| old.revision.max(installed));
        if view.project_generation != self.project_generation
            || view.first_previous_revision > view.previous_revision
            || predecessor < view.first_previous_revision
            || predecessor > view.previous_revision
            || view.previous_revision.checked_add(1) != Some(view.revision)
        {
            return false;
        }
        if installed < view.first_previous_revision
            && let Some(previous) = self
                .diagnostics
                .track_switch_observation
                .as_ref()
                .filter(|old| old.project_generation == self.project_generation)
        {
            view.first_previous_revision = previous.first_previous_revision;
        }
        self.diagnostics.track_switch_observation = Some(view);
        true
    }

    pub(super) fn observed_track_switches(
        &self,
        track: TrackId,
    ) -> Option<(u64, (bool, bool, bool))> {
        self.diagnostics
            .track_switch_observation
            .as_ref()
            .filter(|view| {
                view.project_generation == self.project_generation
                    && self.state.as_ref().is_some_and(|state| {
                        state.revision >= view.first_previous_revision
                            && state.revision < view.revision
                    })
            })
            .and_then(|view| {
                view.tracks
                    .iter()
                    .find(|switches| switches.track == track)
                    .map(|switches| {
                        (
                            view.revision,
                            (switches.muted, switches.soloed, switches.solo_locked),
                        )
                    })
            })
    }

    pub(super) fn displayed_track_switches(
        &self,
        track: &hex_project::Track,
    ) -> (bool, bool, bool) {
        self.observed_track_switches(track.id()).map_or_else(
            || (track.muted(), track.soloed(), track.solo_locked()),
            |(_, switches)| switches,
        )
    }

    pub(super) fn toggle_solo(&mut self, track: TrackId, exclusive: bool) {
        let selected = self.selected_track_ids();
        let command = if selected.len() > 1 && selected.contains(&track) {
            match hex_project::TrackSelectionIds::new(&selected) {
                Ok(tracks) => {
                    Command::from(hex_project::TrackCommand::ToggleSoloTracks { tracks, exclusive })
                }
                Err(error) => {
                    self.error = Some(error.to_string().into());
                    return;
                }
            }
        } else {
            Command::from(hex_project::TrackCommand::ToggleSolo { track, exclusive })
        };
        self.enqueue(Request::Edit(command));
    }

    pub(super) fn toggle_solo_lock(&mut self, track: TrackId) {
        let selected = self.selected_track_ids();
        let command = if selected.len() > 1 && selected.contains(&track) {
            match hex_project::TrackSelectionIds::new(&selected) {
                Ok(tracks) => {
                    Command::from(hex_project::TrackCommand::ToggleSoloLockTracks { tracks })
                }
                Err(error) => {
                    self.error = Some(error.to_string().into());
                    return;
                }
            }
        } else {
            Command::from(hex_project::TrackCommand::ToggleSoloLock { track })
        };
        self.enqueue(Request::Edit(command));
    }

    pub(super) fn toggle_processing_bypass(&mut self, track: TrackId) {
        self.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleProcessingBypass { track },
        )));
    }

    pub(super) fn toggle_main_processing_bypass(&mut self) {
        self.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleMainProcessingBypass,
        )));
    }

    pub(super) fn toggle_main_mono(&mut self) {
        self.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleMainMono,
        )));
    }

    fn solo_shortcut_blocked_by_dialog(&self) -> bool {
        self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.device_panel.preset_dialog_open
    }

    pub(super) fn apply_solo_shortcut(&mut self, shortcut: super::render::SoloShortcut) {
        match shortcut {
            super::render::SoloShortcut::Toggle => self.toggle_selected_tracks_solo(false),
            super::render::SoloShortcut::Isolate => self.isolate_selected_tracks_solo(),
            super::render::SoloShortcut::ClearAll => self.clear_all_solos(),
            super::render::SoloShortcut::ToggleLock => self.toggle_selected_tracks_solo_lock(),
        }
    }

    pub(super) fn toggle_selected_tracks_solo_lock(&mut self) {
        if self.solo_shortcut_blocked_by_dialog() {
            return;
        }
        let selected = self.selected_track_ids();
        if selected.len() > 1 {
            match hex_project::TrackSelectionIds::new(&selected) {
                Ok(tracks) => {
                    self.enqueue(Request::Edit(Command::from(
                        hex_project::TrackCommand::ToggleSoloLockTracks { tracks },
                    )));
                }
                Err(error) => {
                    self.error = Some(error.to_string().into());
                }
            }
        } else if let Some(track) = selected.first().copied().or(self.selected_track) {
            self.toggle_solo_lock(track);
        }
    }

    pub(super) fn toggle_selected_tracks_solo(&mut self, exclusive: bool) {
        if self.solo_shortcut_blocked_by_dialog() {
            return;
        }
        let selected = self.selected_track_ids();
        if selected.len() > 1 {
            match hex_project::TrackSelectionIds::new(&selected) {
                Ok(tracks) => {
                    self.enqueue(Request::Edit(Command::from(
                        hex_project::TrackCommand::ToggleSoloTracks { tracks, exclusive },
                    )));
                }
                Err(error) => {
                    self.error = Some(error.to_string().into());
                }
            }
        } else if let Some(track) = selected.first().copied().or(self.selected_track) {
            self.toggle_solo(track, exclusive);
        }
    }

    pub(super) fn isolate_selected_tracks_solo(&mut self) {
        if self.solo_shortcut_blocked_by_dialog() {
            return;
        }
        let selected = self.selected_track_ids();
        let ids: Vec<TrackId> = if !selected.is_empty() {
            selected
        } else if let Some(track) = self.selected_track {
            vec![track]
        } else {
            return;
        };
        match hex_project::TrackSelectionIds::new(&ids) {
            Ok(tracks) => {
                self.enqueue(Request::Edit(Command::from(
                    hex_project::TrackCommand::IsolateSoloTracks { tracks },
                )));
            }
            Err(error) => {
                self.error = Some(error.to_string().into());
            }
        }
    }

    pub(super) fn clear_all_solos(&mut self) {
        if self.solo_shortcut_blocked_by_dialog() {
            return;
        }
        if !self.edit_pending()
            && self
                .state
                .as_ref()
                .is_none_or(|state| !state.project.tracks().iter().any(|track| track.soloed()))
        {
            return;
        }
        self.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::ClearAllSolos,
        )));
    }

    pub(super) fn select_neighbor_track(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.persistence.opening_project || self.persistence.close_prompt_open {
            return;
        }
        let choice = if self.mode == EditorMode::Arrangement
            && (self.timeline_nav.arrangement_focus.projection.enabled
                || self.timeline_nav.arrangement_focus.projection.filtering())
        {
            self.focused_neighbor_track(forward)
        } else {
            self.state
                .as_ref()
                .and_then(|state| selection::neighbor(&state.project, self.selected_track, forward))
        };
        if let Some((index, track, clip)) = choice {
            self.select_track(track, window);
            if let Some(clip) = clip
                && self.focus_clip_details(window, cx)
            {
                self.selected_clip = Some(clip);
                self.fit_clip_editor_to_selected_clip();
            }
            let row = if self.mode == EditorMode::Arrangement
                && (self.timeline_nav.arrangement_focus.projection.enabled
                    || self.timeline_nav.arrangement_focus.projection.filtering())
            {
                Some(index)
            } else {
                self.arrangement_row_index(index)
            };
            if let Some(row) = row {
                self.scroll_arrangement_row_into_view(self.arrangement_list_row(row));
            }
        }
    }

    pub(super) fn toggle_mute(&mut self, track: TrackId) {
        let selected = self.selected_track_ids();
        let multi = selected.len() > 1 && selected.contains(&track);
        if !multi && self.try_record_live_mute_toggle(track) {
            return;
        }
        let command = if multi {
            match hex_project::TrackSelectionIds::new(&selected) {
                Ok(tracks) => Command::from(hex_project::TrackCommand::ToggleTracksMute(tracks)),
                Err(error) => {
                    self.error = Some(error.to_string().into());
                    return;
                }
            }
        } else {
            Command::from(hex_project::TrackCommand::ToggleMute(track))
        };
        self.enqueue(Request::Edit(command));
    }

    pub(super) fn toggle_selected_tracks_mute(&mut self) {
        if self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.device_panel.preset_dialog_open
        {
            return;
        }
        if let Some(return_track) = self.session_grid.focused_return {
            if !self.state.as_ref().is_some_and(|state| {
                state
                    .project
                    .return_tracks()
                    .iter()
                    .any(|track| track.id() == return_track)
            }) {
                return;
            }
            self.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::ToggleReturnMute(return_track),
            )));
            return;
        }
        let selected = self.selected_track_ids();
        if selected.len() > 1 {
            match hex_project::TrackSelectionIds::new(&selected) {
                Ok(tracks) => {
                    self.enqueue(Request::Edit(Command::from(
                        hex_project::TrackCommand::ToggleTracksMute(tracks),
                    )));
                }
                Err(error) => {
                    self.error = Some(error.to_string().into());
                }
            }
        } else if let Some(track) = selected.first().copied().or(self.selected_track) {
            self.toggle_mute(track);
        }
    }

    /// Insert a sibling after the selected subtree. Return/Main and missing
    /// selections append at the root. Menus and drops capture their own anchors.
    pub(super) fn add_track(&mut self) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(selected) = self.selected_track.filter(|id| {
            self.session_grid.focused_return.is_none() && state.project.track(*id).is_some()
        }) else {
            self.insert_default_track(None);
            return;
        };
        match hex_project::TrackSelectionIds::new(&[selected])
            .and_then(|selection| state.project.track_destination_after_selection(&selection))
        {
            Ok(destination) => self.insert_default_track_at(destination),
            Err(error) => self.error = Some(error.to_string().into()),
        }
    }

    pub(super) fn remove_track(&mut self, cx: &mut Context<Self>) {
        if self.selection_delete_blocked() || !device_panel::finalize_controls(self, cx) {
            return;
        }
        if let (Some(track), Some(state)) = (self.selected_track, self.state.as_ref())
            && state.project.track(track).is_some()
            && self.enqueue_device_barrier(Request::Edit(Command::from(
                hex_project::TrackCommand::RemoveTrack(track),
            )))
        {
            self.interaction.duplicate_intent.cancel_chain();
            self.selected_track = None;
            self.selected_clip = None;
        }
    }

    pub(super) fn state(&self) -> Option<&Arc<ViewState>> {
        self.state.as_ref()
    }

    pub(super) fn audio_status(&self) -> Option<&Status> {
        self.audio.as_ref().and_then(|audio| audio.status())
    }

    pub(super) fn viewport_horizon(&self, horizon: u64) -> u64 {
        // Display all authored points while this editor is open. Canonical content/export
        // extent stays unchanged; a held gain endpoint is not an audible source duration.
        let gain_end = self.state.as_ref().and_then(|state| {
            self.tracks
                .gain_lane
                .track
                .and_then(|id| state.project.track(id))
                .and_then(|track| {
                    track
                        .gain_envelope()
                        .last()
                        .map(|point| point.beat)
                        .into_iter()
                        .chain(track.gain_lane().spans().last().map(|span| span.end))
                        .max()
                })
                .and_then(|beat| state.project.tempo_map().beat_to_frame(beat).ok())
        });
        let device_end = self.state.as_ref().and_then(|state| {
            self.tracks
                .automation_view
                .devices
                .display_end(&state.project)
        });
        let horizon = self
            .retained_navigation_horizon(horizon)
            .max(gain_end.map_or(0, |frame| frame.saturating_add(1)))
            .max(device_end.map_or(0, |frame| frame.saturating_add(1)));
        // Only a current resize owner may extend the transient display extent.
        horizon.max(self.trim_display_end().unwrap_or(0))
    }

    pub(super) fn visible_viewport(&self, horizon: u64) -> Viewport {
        let horizon = self.viewport_horizon(horizon);
        self.interaction
            .momentary_zoom
            .or(self.viewport)
            .unwrap_or_else(|| Viewport::fit(horizon))
            .clamp(horizon)
    }

    pub(super) fn selected_track(&self) -> Option<TrackId> {
        self.selected_track
    }

    pub(super) fn selected_clip(&self) -> Option<ClipId> {
        self.selected_clip
    }

    /// Focus a clip whose fade handle was clicked while preserving any active
    /// multi-clip selection that already includes `clip`.
    pub(super) fn focus_fade_handle_clip(
        &mut self,
        track: TrackId,
        clip: ClipId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.clip_is_selected(clip) && self.selected_clip_count() > 1 {
            if !self.focus_clip_details(window, cx) {
                return false;
            }
            self.advance_selection_intent();
            self.interaction.duplicate_intent.cancel_chain();
            self.retire_clip_detail_state_for(clip);
            self.audio_detail.detail_context = None;
            self.selected_track = Some(track);
            self.selected_clip = Some(clip);
            self.focus.focus(window);
            return true;
        }
        self.set_selected_clip(track, clip, window, cx)
    }

    pub(super) fn set_selected_clip(
        &mut self,
        track: TrackId,
        clip: ClipId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.focus_clip_details(window, cx) {
            return false;
        }
        self.advance_selection_intent();
        self.select_arrangement_clip(track, clip);
        if !self.tracks.selection.contains(track)
            && let Some(state) = self.state.as_ref()
        {
            self.tracks
                .selection
                .select(&state.project, track, false, false);
            self.update_track_selection_status();
        }
        self.focus.focus(window);
        true
    }

    /// Change the clip subject without switching panes or taking keyboard focus.
    pub(super) fn select_arrangement_clip(&mut self, track: TrackId, clip: ClipId) {
        self.interaction.duplicate_intent.cancel_chain();
        self.retire_clip_detail_state_for(clip);
        self.audio_detail.detail_context = None;
        self.selected_track = Some(track);
        self.selected_clip = Some(clip);
        self.interaction.clip_selection.only(track, clip);
    }

    /// Reset clip-local editor state when the clip editor's subject changes.
    pub(super) fn retire_clip_detail_state_for(&mut self, clip: ClipId) {
        if self.detail_clip_id() == Some(clip) {
            return;
        }
        self.midi_editor.piano_view_clip = None;
        self.timeline_nav.zoom_fit.clear_clip();
        self.audio_detail.event.clear_fit_back();
        self.midi_editor.creation = None;
        self.midi_editor.note_gesture = None;
        self.midi_editor.hit_cycle = None;
        self.midi_editor.scene_cache.clear();
        self.midi_editor.selection.clear();
        self.midi_editor.piano_beat_start = 0;
        if let Some(length) = self
            .state
            .as_ref()
            .and_then(|state| state.project.midi_clip(clip))
            .map(|midi| midi.source_length())
        {
            self.midi_editor.piano_beat_span = hex_project::BeatTime::from_raw(
                self.midi_editor
                    .piano_beat_span
                    .raw()
                    .min(length.raw().max(1)),
            );
        }
    }

    pub(super) fn applied_project_revision(&self) -> Option<u64> {
        self.audio_pub.applied_project_revision
    }

    pub(super) fn audio_label(&self) -> Option<&str> {
        self.audio.as_ref().map(|audio| audio.label.as_str())
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::super::clip_drag_ui_test::editor_window;
    use super::*;
    use gpui::{Modifiers, Pixels, TestAppContext, VisualTestContext, px, size};
    use hex_project::{Command, Created, Editor, Project, TrackCommand};
    use std::sync::Arc;

    #[gpui::test]
    fn refused_track_removal_keeps_the_clip_and_track_selected(cx: &mut TestAppContext) {
        let (handle, editor, track, clip) =
            super::super::clip_view_ui_test::audio_detail_fixture(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        editor.update(&mut visual, |view, _| {
            view.pending_requests
                .resize_with(crate::editor::UI_REQUEST_CAPACITY, || Request::Undo);
        });
        visual.update(|window, cx| {
            window.dispatch_action(Box::new(crate::editor::RemoveTrack), cx);
        });
        editor.update(&mut visual, |view, _| {
            assert_eq!(
                view.error.as_deref(),
                Some("request queue full · edit was not applied")
            );
            assert_eq!(
                view.pending_requests.len(),
                crate::editor::UI_REQUEST_CAPACITY
            );
            view.pending_requests.clear();
            assert_eq!(view.selected_track, Some(track));
            assert_eq!(view.selected_clip, Some(clip));
        });
    }

    fn multi_track_editor(
        cx: &mut TestAppContext,
        count: usize,
    ) -> (VisualTestContext, gpui::Entity<EditorView>, Vec<TrackId>) {
        cx.update(super::bind_editor_keys);
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let mut ids = Vec::with_capacity(count);
        for index in 0..count {
            let Created::Track(id) = editor
                .execute(Command::from(TrackCommand::AddTrack {
                    name: format!("track {}", index + 1),
                }))
                .unwrap()
            else {
                panic!("expected track id");
            };
            ids.push(id);
        }
        let (handle, view) = editor_window(cx, editor.project().clone(), Arc::default());
        let visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1200.0), px(420.0)));
        visual.run_until_parked();
        (visual, view, ids)
    }

    fn scroll_top_tuple(view: &EditorView) -> (usize, Pixels) {
        let top = view.tracks.scroll.list.logical_scroll_top();
        (top.item_ix, top.offset_in_item)
    }

    fn header_bounds(
        visual: &mut VisualTestContext,
        track: TrackId,
    ) -> Option<gpui::Bounds<Pixels>> {
        let key = Box::leak(format!("arrangement-track-header-{}", track.value()).into_boxed_str());
        visual.debug_bounds(key)
    }

    fn name_bounds(visual: &mut VisualTestContext, track: TrackId) -> Option<gpui::Bounds<Pixels>> {
        let key = Box::leak(format!("track-name-{}", track.value()).into_boxed_str());
        visual.debug_bounds(key)
    }

    fn fits_in_viewport(bounds: gpui::Bounds<Pixels>, viewport: gpui::Bounds<Pixels>) -> bool {
        bounds.top() >= viewport.top() - px(0.5) && bounds.bottom() <= viewport.bottom() + px(0.5)
    }

    #[gpui::test]
    fn keyboard_track_header_navigation_only_scrolls_when_header_would_leave_viewport(
        cx: &mut TestAppContext,
    ) {
        let (mut visual, editor, tracks) = multi_track_editor(cx, 14);
        let first_name = name_bounds(&mut visual, tracks[0]).expect("first track name");
        visual.simulate_click(first_name.center(), Modifiers::default());
        visual.run_until_parked();

        let viewport =
            editor.read_with(&visual, |view, _| view.tracks.scroll.list.viewport_bounds());
        visual.update(|window, cx| {
            editor.read_with(cx, |view, _| {
                assert_eq!(view.selected_track, Some(tracks[0]));
                assert!(view.track_header_focused(window));
            });
        });

        let fully_visible_count = tracks
            .iter()
            .take_while(|&&track| {
                header_bounds(&mut visual, track)
                    .is_some_and(|bounds| fits_in_viewport(bounds, viewport))
            })
            .count();
        assert!(
            fully_visible_count >= 2 && fully_visible_count < tracks.len(),
            "expected some visible tracks and some offscreen tracks, got {fully_visible_count} of {}",
            tracks.len()
        );

        let initial_top = editor.read_with(&visual, |view, _| scroll_top_tuple(view));
        let initial_offset = editor.read_with(&visual, |view, _| view.tracks.scroll.offset());

        // Stepping down across every already-visible track header must not scroll at all.
        for &track in &tracks[1..fully_visible_count] {
            visual.simulate_keystrokes("down");
            visual.run_until_parked();
            visual.update(|window, cx| {
                editor.read_with(cx, |view, _| {
                    assert_eq!(view.selected_track, Some(track));
                    assert!(view.track_header_focused(window));
                    assert_eq!(
                        scroll_top_tuple(view),
                        initial_top,
                        "visible track header must not change logical scroll top"
                    );
                    assert_eq!(
                        view.tracks.scroll.offset(),
                        initial_offset,
                        "visible track header must not scroll"
                    );
                });
            });
        }

        // Stepping down onto the first clipped/offscreen track scrolls minimally to reveal it at the bottom.
        let revealed_down = tracks[fully_visible_count];
        visual.simulate_keystrokes("down");
        visual.run_until_parked();
        let after_down_top = editor.read_with(&visual, |view, _| scroll_top_tuple(view));
        let after_down_offset = editor.read_with(&visual, |view, _| view.tracks.scroll.offset());
        visual.update(|window, cx| {
            editor.read_with(cx, |view, _| {
                assert_eq!(view.selected_track, Some(revealed_down));
                assert!(view.track_header_focused(window));
            });
        });
        assert!(
            after_down_offset.y < initial_offset.y,
            "offscreen track below viewport must scroll down into view"
        );
        let revealed_bounds =
            header_bounds(&mut visual, revealed_down).expect("revealed track header");
        assert!(
            fits_in_viewport(revealed_bounds, viewport),
            "revealed track header {revealed_bounds:?} must fit inside viewport {viewport:?}"
        );
        assert!(
            revealed_bounds.bottom() >= viewport.bottom() - px(1.0)
                && revealed_bounds.top() > viewport.top() + px(1.0),
            "downward reveal should align near bottom rather than jumping to top: {revealed_bounds:?} vs {viewport:?}"
        );

        // Stepping back up through headers still completely inside the viewport must not scroll.
        let top_still_visible = (0..fully_visible_count)
            .rev()
            .take_while(|&index| {
                header_bounds(&mut visual, tracks[index])
                    .is_some_and(|bounds| fits_in_viewport(bounds, viewport))
            })
            .collect::<Vec<_>>();
        assert!(
            !top_still_visible.is_empty(),
            "at least one preceding track must still be fully visible after minimal downward scroll"
        );
        for index in &top_still_visible {
            visual.simulate_keystrokes("up");
            visual.run_until_parked();
            editor.read_with(&visual, |view, _| {
                assert_eq!(view.selected_track, Some(tracks[*index]));
                assert_eq!(
                    scroll_top_tuple(view),
                    after_down_top,
                    "upward navigation across visible tracks must not scroll"
                );
                assert_eq!(view.tracks.scroll.offset(), after_down_offset);
            });
        }

        // Stepping up onto the clipped/above track scrolls minimally upward to align it at the top.
        let clipped_above_index = top_still_visible.last().unwrap() - 1;
        let clipped_above = tracks[clipped_above_index];
        visual.simulate_keystrokes("up");
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.selected_track, Some(clipped_above));
            assert!(
                view.tracks.scroll.offset().y > after_down_offset.y,
                "clipped/above track must scroll upward into view"
            );
        });
        let above_bounds =
            header_bounds(&mut visual, clipped_above).expect("revealed upper track header");
        assert!(
            fits_in_viewport(above_bounds, viewport)
                && above_bounds.top() <= viewport.top() + px(1.0),
            "upward reveal should top-align the track header: {above_bounds:?} vs {viewport:?}"
        );
    }

    #[gpui::test]
    fn keyboard_track_navigation_reveals_manually_scrolled_offscreen_target(
        cx: &mut TestAppContext,
    ) {
        let (mut visual, editor, tracks) = multi_track_editor(cx, 14);

        // Selected track is offscreen ABOVE the viewport; pressing Down reveals tracks[2] at top.
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                view.focus.focus(window);
                view.select_track(tracks[1], window);
                view.tracks
                    .scroll
                    .scroll_to_item(6, gpui::ScrollStrategy::Top);
                cx.notify();
            });
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("down");
        visual.run_until_parked();
        let viewport = editor.read_with(&visual, |view, _| {
            assert_eq!(view.selected_track, Some(tracks[2]));
            view.tracks.scroll.list.viewport_bounds()
        });
        let upper = header_bounds(&mut visual, tracks[2]).expect("tracks[2] revealed");
        assert!(
            fits_in_viewport(upper, viewport) && upper.top() <= viewport.top() + px(1.0),
            "offscreen-above target should align to viewport top: {upper:?} vs {viewport:?}"
        );

        // Selected track is offscreen BELOW the viewport; pressing Up reveals tracks[11] at bottom.
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                view.select_track(tracks[12], window);
                view.tracks
                    .scroll
                    .scroll_to_item(0, gpui::ScrollStrategy::Top);
                cx.notify();
            });
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("up");
        visual.run_until_parked();
        let viewport = editor.read_with(&visual, |view, _| {
            assert_eq!(view.selected_track, Some(tracks[11]));
            view.tracks.scroll.list.viewport_bounds()
        });
        let lower = header_bounds(&mut visual, tracks[11]).expect("tracks[11] revealed");
        assert!(
            fits_in_viewport(lower, viewport) && lower.bottom() >= viewport.bottom() - px(1.0),
            "offscreen-below target should align to viewport bottom: {lower:?} vs {viewport:?}"
        );
    }
}
