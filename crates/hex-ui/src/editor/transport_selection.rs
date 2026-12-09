//! Selection, transport toggle, track switch, and viewport helpers for `EditorView`.

use super::*;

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
        if device_panel::source_sampler_edit_active(self) {
            self.error = Some("finish the sampler edit before changing the source view".into());
            return;
        }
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

    pub(super) fn toggle_play_with_clip_cursor(&mut self, clip_cursor: Option<u64>) {
        self.interaction.escape_stop_armed = false;
        if self.persistence.opening_project || self.persistence.close_prompt_open {
            self.error = Some("project change pending · playback is paused".into());
            return;
        }
        let device_playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire));
        if self.settings.playback.pending.take().is_some()
            || self.audio_pub.deferred_toggle_play.take().is_some()
            || (self.audio_pub.stopped_playback_restore.is_some()
                && self.audio_pub.deferred_play.take().is_some())
        {
            self.status = "playback start cancelled".into();
            if self.desired_playing(device_playing) {
                self.pause_from_play_toggle();
            }
            return;
        }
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
            self.defer_toggle_play(start_frame, TogglePlayTarget::DeviceProposal { output });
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
        self.audio_pub.deferred_toggle_play = Some(DeferredTogglePlay {
            frame,
            generation: self.project_generation,
            target,
        });
        self.status = "applying audio update · playback starts when ready".into();
        user_errors::clear_stale_playback_unavailable_error(&mut self.error);
        self.wake_poll();
    }

    pub(super) fn pause_from_play_toggle(&mut self) {
        if self.midi_editor.recorder.blocks_edits() || self.recording.audio.blocks_edits() {
            self.stop();
            return;
        }
        self.recording.mode.disarm_normal_record();
        self.audio_pub.deferred_toggle_play = None;
        self.audio_pub.deferred_metadata_seek = None;
        #[cfg(test)]
        {
            self.test_probes.last_transport_command = Some(PlaybackCommand::Pause);
        }
        self.queue_audio_command(PlaybackCommand::Pause);
    }

    /// A Stop reset supplies absolute frame zero until the next selection
    /// intent or project replacement. It leaves the edit cursor, ranges, clip
    /// selection, play-start lock and loop intact. The reset wins over all of
    /// those sources, including a loop whose start is later in the song.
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
        if self.interaction.play_start_at_beginning {
            return 0;
        }
        if let Some(cursor) = self.valid_locked_play_start() {
            return cursor.frame;
        }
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
        if let Some(selection) = self.normalized_time_selection() {
            return selection.start();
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

    pub(super) fn observed_track_switches(&self, track: TrackId) -> Option<(u64, (bool, bool))> {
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
                    .map(|switches| (view.revision, (switches.muted, switches.soloed)))
            })
    }

    pub(super) fn displayed_track_switches(&self, track: &hex_project::Track) -> (bool, bool) {
        self.observed_track_switches(track.id())
            .map_or_else(|| (track.muted(), track.soloed()), |(_, switches)| switches)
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
        if !self.edit_pending()
            && self.state.as_ref().is_some_and(|state| {
                state
                    .project
                    .tracks()
                    .iter()
                    .all(|track| track.soloed() == ids.contains(&track.id()))
            })
        {
            return;
        }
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
                self.tracks
                    .scroll
                    .scroll_to_item(self.arrangement_list_row(row), gpui::ScrollStrategy::Top);
            }
        }
    }

    pub(super) fn toggle_mute(&mut self, track: TrackId) {
        let selected = self.selected_track_ids();
        let command = if selected.len() > 1 && selected.contains(&track) {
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
            let Some(muted) = self.state.as_ref().and_then(|state| {
                state
                    .project
                    .return_tracks()
                    .iter()
                    .find(|track| track.id() == return_track)
                    .map(|track| !track.muted())
            }) else {
                return;
            };
            self.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::ReturnMute {
                    return_track,
                    muted,
                },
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

    /// Ordinary creation follows the selected row; Return/Main and an absent or
    /// stale ordinary selection append within the ordinary-track section. Drops
    /// and context menus retain their explicitly captured insertion anchors.
    pub(super) fn new_track_insertion_anchor(&self) -> Option<TrackId> {
        if self.session_grid.focused_return.is_some() {
            return None;
        }
        let selected = self.selected_track?;
        self.state
            .as_ref()?
            .project
            .tracks()
            .iter()
            .skip_while(|track| track.id() != selected)
            .nth(1)
            .map(|track| track.id())
    }

    pub(super) fn add_track(&mut self) {
        self.insert_default_track(self.new_track_insertion_anchor());
    }

    pub(super) fn remove_track(&mut self, cx: &mut Context<Self>) {
        if self.selection_delete_blocked() || !device_panel::finalize_controls(self, cx) {
            return;
        }
        if let (Some(track), Some(state)) = (self.selected_track, self.state.as_ref())
            && state.project.track(track).is_some()
        {
            self.interaction.duplicate_intent.cancel_chain();
            self.enqueue_device_barrier(Request::Edit(Command::from(
                hex_project::TrackCommand::RemoveTrack(track),
            )));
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
        self.viewport
            .unwrap_or_else(|| Viewport::fit(horizon))
            .clamp(horizon)
    }

    pub(super) fn selected_track(&self) -> Option<TrackId> {
        self.selected_track
    }

    pub(super) fn selected_clip(&self) -> Option<ClipId> {
        self.selected_clip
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
