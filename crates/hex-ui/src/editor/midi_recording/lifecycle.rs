//! MIDI recording control commands, state transitions, and take commit custody.
use super::*;

impl EditorView {
    pub(in crate::editor) fn midi_recording_published(
        &mut self,
        context: hex_engine::AudioSourceContext,
        request_id: Option<u64>,
        audio_revision: u64,
    ) {
        let keyboard = &mut self.recording.computer_keyboard;
        if request_id != Some(keyboard.request_id) {
            return;
        }
        if keyboard.target.is_some_and(|(generation, revision, _)| {
            generation == context.project_generation && revision == context.editor_revision
        }) {
            keyboard.published_audio_revision = Some(audio_revision);
        }
        if self.midi_editor.recorder.preparing()
            && context.project_generation == self.midi_editor.recorder.generation
            && context.editor_revision == self.midi_editor.recorder.revision
            && self
                .audio
                .as_ref()
                .and_then(|audio| audio.control.output_identity())
                == self.midi_editor.recorder.output_identity
        {
            self.midi_editor.recorder.prepared_audio_revision = Some(audio_revision);
        }
    }

    fn monitored_midi_revision(&self) -> Option<u64> {
        let keyboard = &self.recording.computer_keyboard;
        let recorder = &self.midi_editor.recorder;
        let input = keyboard.input.as_ref()?;
        let track = recorder.target_track()?;
        let revision = keyboard.published_audio_revision?;
        if !keyboard.prepared
            || keyboard.target != Some((recorder.generation, recorder.revision, track))
            || !self
                .audio
                .as_ref()?
                .control
                .computer_keyboard_input_matches_output(input)
            || input.ordered_keys.as_ref()?.has_recording_prefix()
        {
            return None;
        }
        let hardware = self.controller_capture_activation(input).ok()?;
        if hardware.is_none() {
            input.ensure_output_activation_on_control().ok()?;
        }
        input
            .validate_output_and_hardware_for_capture(
                input.output_epoch_on_control()?,
                hardware,
                None,
            )
            .then_some(revision)
    }

    pub(in crate::editor) fn midi_take_not_submitted(&mut self, request: &Request) {
        if let Request::CommitMidiTake { request_id, .. } = request
            && self.midi_editor.recorder.pending_commit == Some(*request_id)
        {
            self.withdraw_midi_overdub();
            self.midi_editor.recorder.mode = Mode::Ready;
            self.midi_editor.recorder.pending_commit = None;
        }
    }
    pub(in crate::editor) fn midi_service_disconnected(&mut self) {
        self.cancel_scene_loops();
        self.withdraw_midi_overdub();
        if self.midi_editor.recorder.mode == Mode::Committing {
            self.status = "midi commit outcome unknown · take retained".into();
        }
        if matches!(
            self.midi_editor.recorder.mode,
            Mode::Preparing | Mode::Capturing | Mode::Finishing | Mode::Committing
        ) {
            self.midi_editor.recorder.seal();
            if let Some(audio) = &self.audio {
                audio.control.midi_cancel();
            }
            if let Some(take) = &mut self.midi_editor.recorder.take {
                take.interrupt();
            }
            self.midi_editor.recorder.mode = Mode::Interrupted;
        }
    }
    pub(in crate::editor) fn midi_recording_preparation_failed(&mut self) {
        if self.midi_editor.recorder.preparing() {
            // Preparation failed before any take or note was captured; return
            // to idle rather than locking the editor in Interrupted custody.
            self.midi_editor.recorder.clear();
            self.recording.mode.disarm_normal_record();
        }
    }
    /// Decide before priority Stop cancels its own input prefix. A known
    /// disconnect/refusal must stay interrupted, even if no callback has yet
    /// observed it. Cancel wins over the endpoint's subsequent normal Stop.
    pub(in crate::editor) fn finish_midi_recording(&mut self) {
        if self.midi_editor.recorder.preparing() {
            self.midi_editor.recorder.clear();
            return;
        }
        if self.midi_editor.recorder.mode != Mode::Capturing {
            return;
        }
        if self.stop_audio_scene() {
            return;
        }
        let valid = self
            .midi_editor
            .recorder
            .input
            .as_ref()
            .zip(self.midi_editor.recorder.target)
            .is_some_and(|(input, target)| {
                input.recording_input_current_on_control(
                    target.capture.keys,
                    target.capture.output_epoch,
                    target.capture.hardware,
                )
            });
        if let Some(audio) = &self.audio {
            if valid {
                audio.control.midi_finish();
            } else {
                audio.control.midi_cancel();
            }
        }
        self.midi_editor.recorder.mode = Mode::Finishing;
    }
    pub(in crate::editor) fn toggle_midi_recording(&mut self) {
        self.toggle_midi_recording_for_track(None);
    }

    pub(in crate::editor) fn toggle_midi_recording_for_track(
        &mut self,
        explicit_track: Option<hex_project::TrackId>,
    ) {
        self.toggle_midi_take(explicit_track, None);
    }

    /// `cell` records a new clip into that empty console cell of `explicit_track`.
    pub(super) fn toggle_midi_take(
        &mut self,
        explicit_track: Option<hex_project::TrackId>,
        cell: Option<hex_project::SceneId>,
    ) {
        match self.midi_editor.recorder.mode {
            Mode::Capturing => {
                self.finish_midi_recording();
                return;
            }
            Mode::Preparing => {
                self.midi_editor.recorder.clear();
                return;
            }
            Mode::Ready => {
                self.commit_midi_take();
                return;
            }
            Mode::Interrupted => {
                if self.midi_editor.recorder.take.is_none()
                    && self.midi_editor.recorder.notes.is_none()
                {
                    self.midi_editor.recorder.clear();
                    self.status = "midi recording cleared".into();
                } else {
                    self.error = Some(
                        "interrupted midi take retained · click × to discard before recording"
                            .into(),
                    );
                }
                return;
            }
            Mode::Idle => {
                if cell.is_none() && !self.midi_record_enabled() {
                    self.status = "midi record is off · enable midi record to record midi".into();
                    return;
                }
            }
            _ => return,
        }
        if self.edit_pending()
            || self.recording.gain.has_retained_take()
            || self.recording.audio.blocks_edits()
            || self.midi_editor.step.enabled
            || self.audio_pub.pending_playback.is_some()
            || !self.audio_pub.playback_candidates.is_empty()
            || !matches!(self.mode, EditorMode::Arrangement | EditorMode::Session)
            || self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident
            || !self.worker_owns_keyboard_publication()
        {
            self.error =
                Some("finish pending edits and use resident playback before recording midi".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let grid = match self.resolve_input_grid() {
            Ok(grid) => grid,
            Err(reason) => {
                self.error = Some(reason.into());
                return;
            }
        };
        let Some((playing, position, performance_frame)) = self.audio_status().map(|s| {
            (
                s.playing.load(Acquire),
                s.position.load(Acquire),
                s.performance_frame.load(Acquire),
            )
        }) else {
            self.error = Some("start playback before recording midi".into());
            return;
        };
        if !playing {
            self.error = Some("start playback before recording midi".into());
            return;
        }
        let overdub = self.midi_overdub_enabled();
        let (binding, current_frame) = if let Some((track, scene)) = explicit_track.zip(cell) {
            let Some(snapshot) = self.current_route_snapshot() else {
                self.error = Some("wait for the current console audio before recording".into());
                return;
            };
            let binding = MidiTakeBinding::capture_session_cell(
                &state.project,
                track,
                scene,
                snapshot.clock_anchor,
                performance_frame,
                grid,
            );
            (binding, performance_frame)
        } else if self.mode == EditorMode::Session && explicit_track.is_none() {
            let Some(clip) = self.detail_clip_id() else {
                self.error = Some("select an existing console midi clip before recording".into());
                return;
            };
            let Some(track) = state.project.session_cells().iter().find_map(|cell| {
                matches!(cell.content(), hex_project::SessionCellContent::Midi(item) if item.id() == clip)
                    .then_some(cell.track())
            }) else {
                self.error = Some("select an existing console midi clip before recording".into());
                return;
            };
            let Some(snapshot) = self.current_route_snapshot() else {
                self.error =
                    Some("wait for the current console clip audio before recording".into());
                return;
            };
            let ready = self.session_grid.routes.routes_available(
                snapshot,
                &state.project,
                state.revision,
                self.project_generation,
            );
            let route = self
                .session_grid
                .routes
                .entry_for_track(snapshot, ready, track.value());
            let Some(origin) = route.and_then(|route| {
                (route.owner
                    == hex_audio::prepared::SessionRouteOwner::Session {
                        clip_id: clip.value(),
                    })
                .then_some(route.active_origin)
                .flatten()
            }) else {
                self.error = Some("launch the selected console midi clip before recording".into());
                return;
            };
            (
                MidiTakeBinding::capture_session_clip_with(
                    hex_session::midi_recording::SessionClipCapture {
                        project: &state.project,
                        track,
                        clip,
                        origin,
                        clock_anchor: snapshot.clock_anchor,
                        current_performance_frame: performance_frame,
                        input_grid: grid,
                        overdub,
                    },
                ),
                performance_frame,
            )
        } else {
            let Some(track) = explicit_track.or(self.selected_track) else {
                self.error =
                    Some("select an arrangement midi track or clip before recording".into());
                return;
            };
            let position = if let Some(punch) = self.arrangement_punch() {
                let region = state
                    .project
                    .loop_region()
                    .filter(|r| r.enabled())
                    .map(|r| (r.start(), r.end()));
                let Some((frame, _)) = hex_engine::midi_capture::advance_midi_capture_clock(
                    position,
                    0,
                    punch.saturating_sub(performance_frame),
                    region,
                ) else {
                    self.error = Some("invalid arrangement punch position".into());
                    return;
                };
                frame
            } else {
                position
            };
            let binding = MidiTakeBinding::capture_track_with_overdub(
                &state.project,
                track,
                position,
                grid,
                overdub,
            );
            (binding, position)
        };
        let binding = match binding {
            Ok(binding) => Arc::new(binding),
            Err(reason) => {
                self.error = Some(reason.into());
                return;
            }
        };
        let position_valid = match binding.loop_region() {
            Some((_, loop_end)) => current_frame < loop_end,
            None => (binding.first_frame()..binding.end_frame()).contains(&current_frame),
        };
        if !position_valid {
            self.error =
                Some("start playback inside the selected midi clip before recording".into());
            return;
        }
        self.midi_editor.recorder.generation = self.project_generation;
        self.midi_editor.recorder.revision = state.revision;
        self.midi_editor.recorder.binding = Some(binding);
        self.midi_editor.recorder.output_identity = self
            .audio
            .as_ref()
            .and_then(|audio| audio.control.output_identity());
        self.midi_editor.recorder.mode = Mode::Preparing;
        let keyboard = &mut self.recording.computer_keyboard;
        if !keyboard.enabled {
            keyboard.enabled = true;
            keyboard.enabled_for_take = true;
        }
        self.midi_editor.audition.clear();
        self.midi_editor.recorder.prepared_audio_revision = self.monitored_midi_revision();
        if self.midi_editor.recorder.prepared_audio_revision.is_none() {
            self.reprepare_controller_for_recording();
            self.cancel_computer_keyboard();
        }
        self.recording.computer_keyboard.suspended = false;
        self.tick_computer_keyboard();
        self.error = None;
        self.status = "preparing midi recording · waiting for admitted input".into();
    }
    fn withdraw_midi_overdub(&self) {
        if let Some(target) = self.midi_editor.recorder.target
            && matches!(
                target.capture.route,
                hex_engine::midi_capture::MidiCaptureRoute::SessionMidi { .. }
            )
            && let Some(audio) = &self.audio
            && audio.control.output_identity() == Some(target.output_identity)
        {
            audio.control.cancel_console_overdub(target.capture.take_id);
        }
    }

    pub(in crate::editor) fn discard_midi_take(&mut self) {
        if matches!(
            self.midi_editor.recorder.mode,
            Mode::Capturing | Mode::Finishing | Mode::Committing
        ) {
            self.error = Some("finish the active recording or commit before discarding".into());
            return;
        }
        if let Some(audio) = &self.audio
            && audio.control.midi_target() == self.midi_editor.recorder.target
            && self.midi_editor.recorder.target.is_some()
        {
            audio.control.midi_cancel();
        }
        self.cancel_scene_loops();
        self.withdraw_midi_overdub();
        self.midi_editor.recorder.clear();
        self.status = "midi take discarded".into();
    }
    pub(in crate::editor) fn observe_midi_take_completion(
        &mut self,
        completion: Option<hex_session::service::MidiTakeCompletion>,
    ) {
        let Some(completion) =
            completion.filter(|c| Some(c.request_id) == self.midi_editor.recorder.pending_commit)
        else {
            return;
        };
        // An empty take has no replacement graph to retire live playback.
        // On refusal keep the editable notes for retry without ghost audio.
        if !completion.accepted
            || self
                .midi_editor
                .recorder
                .notes
                .as_ref()
                .is_none_or(|n| n.is_empty())
        {
            self.withdraw_midi_overdub();
        }
        if completion.accepted {
            self.midi_editor.recorder.clear();
        } else {
            self.midi_editor.recorder.mode = Mode::Ready;
            self.midi_editor.recorder.pending_commit = None;
        }
    }
    /// Commit what a cut-short take delivered, so neither the notes nor the
    /// ability to record and edit depends on discarding it by hand.
    pub(super) fn keep_interrupted_midi_take(
        &mut self,
        clock: Option<hex_engine::midi_capture::MidiCaptureClock>,
        reason: &str,
    ) {
        self.disarm_normal_record();
        let recorder = &mut self.midi_editor.recorder;
        recorder.seal();
        self.status = "midi recording stopped early".into();
        let outcome = if let Some(payload) = recorder.take.take().and_then(|t| t.salvage(clock)) {
            recorder.complete(payload);
            self.commit_midi_take();
            "the notes played so far are kept"
        } else {
            recorder.clear();
            "no notes were recorded"
        };
        self.error = Some(format!("midi recording stopped early · {reason} · {outcome}").into());
    }
    pub(super) fn commit_midi_take(&mut self) {
        if self.midi_editor.recorder.mode != Mode::Ready {
            return;
        }
        // Stop has sealed the notes. An accepted insert can still advance the
        // project before the worker sees a commit stamped with this revision.
        if self.device_panel.pending_plugin_effect.is_some() {
            self.midi_editor.recorder.commit_deferred = true;
            self.status = "finishing device insert · committing midi take next".into();
            return;
        }
        // Stopping a VST3 track revokes its native endpoint until
        // RestoreStoppedPlayback or output recovery finishes. Defer submitting
        // CommitMidiTake until restoration completes so the graph source is live.
        if self.recording.audio.capture_active_on_audio()
            || self.audio_pub.stopped_playback_restore.is_some()
            || self.audio_pub.recovery.generation().is_some()
            || self.recording.native_automation.has_deferred_or_busy()
        {
            self.midi_editor.recorder.commit_deferred = true;
            self.status = if self.recording.audio.capture_active_on_audio() {
                "finishing audio recording · committing midi take next"
            } else if self.recording.native_automation.has_deferred_or_busy() {
                "finishing automation takes · committing midi take next"
            } else {
                "restoring audio · committing midi take next"
            }
            .into();
            return;
        }
        if let Some(state) = self.state.as_ref()
            && self.project_generation == self.midi_editor.recorder.generation
            && state.revision > self.midi_editor.recorder.revision
        {
            self.midi_editor.recorder.revision = state.revision;
        }
        self.midi_editor.recorder.commit_deferred = false;
        if self.audio_scene_only() {
            self.commit_scene_take(None);
            return;
        }
        let Some(request_id) = self.midi_editor.recorder.commit_serial.checked_add(1) else {
            self.error = Some("midi commit identity exhausted".into());
            return;
        };
        let Some((binding, notes, stop_frame)) = self
            .midi_editor
            .recorder
            .binding
            .as_ref()
            .zip(self.midi_editor.recorder.notes.as_ref())
            .zip(self.midi_editor.recorder.stop_frame)
            .map(|((binding, notes), end)| (Arc::clone(binding), Arc::clone(notes), end))
        else {
            return;
        };
        let expressions = self
            .midi_editor
            .recorder
            .expressions
            .as_ref()
            .map(Arc::clone)
            .unwrap_or_else(|| Arc::from([]));
        // Keep immutable notes and binding until this request's own terminal,
        // including queue refusal and delayed service preparation.
        if self.midi_editor.recorder.scene.is_some() {
            self.commit_scene_take(Some(hex_session::midi_recording::SceneMidiTake {
                binding,
                notes,
                expressions,
                stop_frame,
            }));
            return;
        }
        let request = Request::CommitMidiTake {
            request_id,
            project_generation: self.midi_editor.recorder.generation,
            revision: self.midi_editor.recorder.revision,
            binding,
            notes,
            expressions,
            author_order: self.midi_editor.recorder.author_order.clone(),
            stop_frame,
        };
        self.midi_editor.recorder.commit_serial = request_id;
        self.midi_editor.recorder.pending_commit = Some(request_id);
        if self.enqueue(request) {
            self.midi_editor.recorder.mode = Mode::Committing;
        } else {
            self.midi_editor.recorder.pending_commit = None;
        }
    }
}
