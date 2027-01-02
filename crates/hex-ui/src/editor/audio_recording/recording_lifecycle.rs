//! Live Arrangement audio recording take lifecycle: start, monitor gating,
//! poll tick, stop/retirement, and session take commit.
use super::{
    Binding, EditorMode, EditorView, MonitorAction, Monitoring, PendingCommit, PreparedTake, Stage,
    monitor_action,
};
use hex_audio::input_capture::{CoordinatedOutcome, spawn_selected_take_setup};
use hex_session::{import_batch_decode::AudioBatchContext, service::Request};
use std::{
    path::PathBuf,
    sync::{atomic::Ordering::Acquire, mpsc::TryRecvError},
};

impl EditorView {
    pub(in crate::editor) fn toggle_audio_recording(&mut self) {
        self.toggle_audio_take(None);
    }

    /// End the running take, or start one for the armed track. A `cell` takes
    /// the recording as a new Console clip.
    pub(in crate::editor) fn toggle_audio_take(
        &mut self,
        cell: Option<(hex_project::TrackId, hex_project::SceneId)>,
    ) {
        self.wake_poll();
        if self.recording.audio.record_after_monitor.take().is_some() {
            self.status = "audio recording canceled".into();
            return;
        }
        match &mut self.recording.audio.stage {
            Stage::Routed(take) => {
                take.stop();
                self.status = "finishing track recording".into();
                return;
            }
            Stage::Opening { binding, setup } => {
                setup.cancel();
                if let Some(audio) = self.audio.as_ref().filter(|audio| {
                    audio.control.output_identity() == Some(binding.source.output_identity)
                }) {
                    audio.control.stop_sample_recording();
                }
                self.status = "canceling audio recording".into();
                return;
            }
            Stage::Capturing {
                job,
                started,
                stopping,
                invalidated,
                ..
            } => {
                if !*stopping {
                    *invalidated |= !*started;
                    job.stop_on_control();
                    *stopping = true;
                }
                self.status = "finishing audio recording".into();
                return;
            }
            Stage::Idle => {}
        }
        if self.recording.audio.retiring_monitor_output.is_some()
            && !self.recording.audio.paused_input.pending()
        {
            self.error = Some("wait for software monitoring to finish stopping".into());
            return;
        }
        if !super::NATIVE_RECORDING_SUPPORTED {
            self.error = Some("audio recording requires macos arm64 or windows x64".into());
            return;
        }
        if self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident
            || self.edit_pending()
            || self.persistence.audio_batch.is_some()
            || self.audio_pub.pending_playback.is_some()
            || !self.audio_pub.playback_candidates.is_empty()
            || self.device_panel.gesture.snapshot().is_some()
            || self.recording.gain.has_retained_take()
            || self.midi_editor.recorder.blocks_edits()
            || self.recording.take_recovery.unresolved()
        {
            self.error = Some(
                "finish pending edits and use resident playback before recording audio".into(),
            );
            return;
        }
        self.start_audio_take(cell);
    }

    // Both arms passed the normal record gates before MIDI input preparation.
    // That reservation now owns the edit lock. Recheck the audio destination
    // and applied source without treating our own reservation as another edit.
    pub(in crate::editor) fn start_paired_audio_recording(&mut self, track: hex_project::TrackId) {
        if self
            .recording
            .audio
            .armed_track_for(self.project_generation)
            != Some(track)
            || self.recording.audio.blocks_edits()
        {
            self.error = Some("paired audio track changed before recording".into());
            return;
        }
        self.start_audio_take(None);
    }

    fn start_audio_take(&mut self, cell: Option<(hex_project::TrackId, hex_project::SceneId)>) {
        let Some(state) = self.state.as_ref() else {
            self.error = Some("no project is available".into());
            return;
        };
        let (track, cell) = if let Some((track, scene)) = cell {
            if !self.is_track_armed(track)
                || state
                    .project
                    .track(track)
                    .is_none_or(|t| t.is_group() || t.instrument().is_some())
                || state.project.session_cell(track, scene).is_some()
            {
                self.error = Some("select an empty cell on an armed audio track".into());
                return;
            }
            (track, Some(scene))
        } else {
            let Some(track) = self.recording.audio.target_track(
                self.project_generation,
                &state.project,
                self.selected_track,
            ) else {
                self.error = Some("select an arrangement track before recording audio".into());
                return;
            };
            (track, None)
        };
        let inputs = super::routed::inputs(&state.project, track);
        if cell.is_none() && self.mode != EditorMode::Arrangement && inputs.is_empty() {
            self.error = Some("use the arrangement to record an external audio input".into());
            return;
        }
        let context = AudioBatchContext {
            project_generation: self.project_generation,
            revision: state.revision,
            active_gesture: false,
        };
        let document = state.document_path.clone();
        let use_arm = cell.is_none()
            && self.armed_interface() == Some(track)
            && self.recording.mode.normal_record_enabled();
        let punch = self.arrangement_punch();
        let pair = self.midi_editor.recorder.paired_take_id(track);
        let console_start = self.console_recording_start();
        let Some(audio) = self.audio.as_mut() else {
            self.error = Some("audio output is unavailable".into());
            return;
        };
        let Some(status) = audio.control.status() else {
            self.error = Some("audio output is unavailable".into());
            return;
        };
        if !status.playing.load(Acquire) {
            self.error = Some("start playback before recording audio".into());
            return;
        }
        let Some(source) = status.recording_source().filter(|source| {
            super::super::record_mode::recording_source_is_current(
                state,
                context.project_generation,
                source.context,
            )
        }) else {
            self.error = Some("wait for the current project audio before recording".into());
            return;
        };
        let binding = Binding {
            source,
            track,
            cell,
            context,
        };
        self.recording.audio.begin_sequence(binding);
        if self.recording.audio.paused_input.pending() {
            self.recording.audio.record_after_monitor = Some(binding);
            self.error = None;
            self.status = "releasing input monitor before recording".into();
            return;
        }
        if !inputs.is_empty() {
            self.start_routed_take(binding, &inputs, document);
            return;
        }
        let rate = audio.sample_rate;
        let clock = if use_arm {
            audio.control.start_interface_recording(source, punch, pair)
        } else {
            audio.control.start_bound_output_recording(source)
        };
        let mut reader = match clock {
            Ok(reader) => reader,
            Err(error) => {
                self.error = Some(error.to_string().into());
                return;
            }
        };
        reader.set_interface_destination(binding.track.value());
        if let Some(scene) = binding.cell
            && let Err(error) = audio.control.arm_console_audio(
                binding.track.value(),
                scene.value(),
                &mut reader,
                console_start,
            )
        {
            reader.stop();
            self.error = Some(error.to_string().into());
            return;
        }
        let input = self
            .recording
            .audio
            .input
            .as_ref()
            .map(|(id, _)| id.clone());
        let track_monitoring = self
            .state
            .as_ref()
            .and_then(|state| state.project.track(binding.track))
            .map(hex_project::Track::input_monitoring)
            .unwrap_or_default();
        let software_monitor = match track_monitoring {
            hex_project::InputMonitoring::In => true,
            hex_project::InputMonitoring::Auto => self.recording.audio.software_monitor,
            hex_project::InputMonitoring::Off => false,
        };
        let clock = super::loop_switch::TakeClock::new(
            &reader,
            self.state
                .as_ref()
                .and_then(|state| state.project.loop_region()),
        );
        let root = move || hex_session::service::sample_take_root(document.as_deref());
        let setup = if use_arm {
            self.recording
                .audio
                .claim_arm()
                .map_err(std::io::Error::other)
                .and_then(|owner| owner.start(reader, root))
        } else {
            spawn_selected_take_setup(reader, rate, root, input, software_monitor)
        };
        let setup = match setup {
            Ok(setup) => setup,
            Err(error) => {
                self.error = Some(format!("audio recording setup failed · {error}").into());
                return;
            }
        };
        self.recording.audio.clock = clock;
        self.recording.audio.stage = Stage::Opening { binding, setup };
        self.recording.audio.stop_transport_after = false;
        self.error = None;
        self.status = self.recording.audio.input_status("preparing audio input");
    }

    /// Defer a transport Stop only while a running input take is being drained.
    pub(in crate::editor) fn finish_audio_recording_before_stop(&mut self) -> bool {
        self.recording.audio.record_after_monitor = None;
        match &mut self.recording.audio.stage {
            Stage::Routed(take) => {
                take.stop();
                self.recording.audio.stop_transport_after = true;
                self.status = "finishing track recording before stop".into();
                true
            }
            Stage::Opening { binding, setup } => {
                setup.cancel();
                if let Some(audio) = self.audio.as_ref().filter(|audio| {
                    audio.control.output_identity() == Some(binding.source.output_identity)
                }) {
                    audio.control.stop_sample_recording();
                }
                false
            }
            Stage::Capturing {
                job,
                started,
                stopping,
                invalidated,
                ..
            } => {
                *invalidated |= !*started;
                job.stop_on_control();
                *stopping = true;
                self.recording.audio.stop_transport_after = true;
                self.status = "finishing audio recording before stop".into();
                true
            }
            Stage::Idle => false,
        }
    }

    pub(super) fn stop_recording_monitor(&mut self, output_identity: u64) {
        self.retire_input_monitor(output_identity, false);
    }

    pub(super) fn retire_input_monitor(&mut self, output_identity: u64, release_paused: bool) {
        if let Some(control) = self
            .audio
            .as_mut()
            .filter(|audio| audio.control.output_identity() == Some(output_identity))
            .and_then(|audio| audio.control.input_monitor())
        {
            if release_paused {
                control.release_paused();
            } else {
                control.stop();
            }
            if control.reclaim().is_none() {
                self.recording.audio.retiring_monitor_output = Some(output_identity);
            } else if self.recording.audio.retiring_monitor_output == Some(output_identity) {
                self.recording.audio.retiring_monitor_output = None;
            }
        }
    }

    pub(in crate::editor) fn tick_audio_recording(&mut self) -> bool {
        if self.awaiting_take_edit() {
            return self.recording.audio.refresh_pending_waveform();
        }
        let switched = self.poll_next_audio_cell();
        let changed = self.advance_audio_recording();
        if matches!(self.recording.audio.stage, Stage::Idle) {
            self.recording.audio.clock = None;
        }
        let recorder = &mut self.recording.audio;
        let retired = !recorder.blocks_edits()
            && recorder.pending_commit_path.is_none()
            && recorder.preview.take().is_some();
        switched || changed || retired
    }

    fn advance_audio_recording(&mut self) -> bool {
        if let Some(identity) = self.recording.audio.retiring_monitor_output {
            let finished = match self
                .audio
                .as_mut()
                .filter(|audio| audio.control.output_identity() == Some(identity))
            {
                Some(audio)
                    if audio
                        .control
                        .status()
                        .is_some_and(|status| !status.device_fault.load(Acquire)) =>
                {
                    audio
                        .control
                        .input_monitor()
                        .is_none_or(|control| control.reclaim().is_some())
                }
                _ => true,
            };
            if finished {
                self.recording.audio.retiring_monitor_output = None;
            }
        }
        let paused_changed = self.tick_paused_input() | self.tick_armed_input();
        if !self.recording.audio.paused_input.pending()
            && self.recording.audio.retiring_monitor_output.is_none()
            && let Some(binding) = self.recording.audio.record_after_monitor.take()
        {
            if self.record_target_is_current(binding) {
                // A rolling gesture cannot recover the samples spent retiring
                // the old monitor. Do not silently open a late replacement.
                if binding.cell.is_none()
                    && self.recording.mode.normal_record_enabled()
                    && self.armed_interface() == Some(binding.track)
                {
                    self.disarm_failed_audio_take(binding);
                    self.error = Some(super::super::record_mode::MISSED_INPUT_PUNCH.into());
                } else if self.midi_editor.recorder.paired_audio == Some(binding.track) {
                    self.start_paired_audio_recording(binding.track);
                } else {
                    self.toggle_audio_take(binding.cell.map(|scene| (binding.track, scene)));
                }
            } else {
                self.error = Some("audio recording canceled · input target changed".into());
            }
            return true;
        }
        let stage = std::mem::take(&mut self.recording.audio.stage);
        match stage {
            Stage::Routed(take) => self.poll_routed_take(take),
            Stage::Idle => {
                if self.recording.audio.pending_commit.is_some()
                    && !self.audio_take_commit_deferred()
                    && self.worker_requests_pending == 0
                    && self.pending_requests.is_empty()
                    && !self.recording.gain.blocks_edits()
                    && self.persistence.audio_batch.is_none()
                    && !self.persistence.opening_project
                    && !self.persistence.close_prompt_open
                    && self.device_panel.gesture.snapshot().is_none()
                    && let Some(mut pending) = self.recording.audio.pending_commit.take()
                {
                    let Some(state) = self.state.as_ref().filter(|state| {
                        self.project_generation == pending.binding.context.project_generation
                            && state.revision >= pending.binding.context.revision
                            && state.project.track(pending.binding.track).is_some()
                            && pending.binding.cell.is_none_or(|scene| {
                                state.project.scenes().iter().any(|s| s.id() == scene)
                                    && state
                                        .project
                                        .session_cell(pending.binding.track, scene)
                                        .is_none()
                            })
                    }) else {
                        self.error = Some(
                            format!(
                                "recording target changed · take retained at {}",
                                hex_session::service::text::verbatim(pending.path.display())
                            )
                            .into(),
                        );
                        return true;
                    };
                    pending.binding.context.revision = state.revision;
                    self.commit_audio_take(
                        pending.binding,
                        pending.path,
                        pending.timeline_start,
                        pending.source_offset,
                    );
                    return true;
                }
                paused_changed
            }
            Stage::Opening { binding, mut setup } => match setup.try_recv() {
                Ok(Ok(PreparedTake { job, monitor })) => {
                    let mut stopping = setup.is_canceled()
                        || self.project_generation != binding.context.project_generation
                        || self
                            .state
                            .as_ref()
                            .is_none_or(|state| state.revision != binding.context.revision);
                    let mut monitoring = Monitoring::Hardware;
                    let mut monitor_installed = false;
                    let mut monitor_error = None;
                    if let Some(stream) = monitor {
                        monitoring = Monitoring::Failed;
                        if !stopping {
                            let installed = self
                                .audio
                                .as_mut()
                                .filter(|audio| {
                                    audio.control.output_identity()
                                        == Some(binding.source.output_identity)
                                        && audio
                                            .control
                                            .status()
                                            .and_then(|status| status.recording_source())
                                            == Some(binding.source)
                                })
                                .and_then(|audio| audio.control.input_monitor())
                                .is_some_and(|control| {
                                    control.reclaim();
                                    control
                                        .publish(
                                            stream,
                                            binding.source,
                                            hex_engine::OutputCaptureId::Track(binding.track),
                                        )
                                        .is_ok()
                                });
                            if installed {
                                monitor_installed = true;
                                monitoring = Monitoring::Waiting;
                            } else {
                                self.error = Some("software monitoring is unavailable · recording was not started".into());
                                monitor_error = Some("output is unavailable or busy");
                                stopping = true;
                            }
                        }
                    }
                    if stopping {
                        job.stop_on_control();
                    }
                    self.recording.audio.stage = Stage::Capturing {
                        binding,
                        job,
                        started: false,
                        stopping,
                        invalidated: stopping,
                        monitoring,
                        monitor_installed,
                        monitor_error,
                    };
                    self.status = if stopping {
                        "canceling audio recording".into()
                    } else {
                        self.recording.audio.input_status("preparing audio input")
                    };
                    true
                }
                Ok(Err(error)) => {
                    if let Some(audio) = self.audio.as_mut().filter(|audio| {
                        audio.control.output_identity() == Some(binding.source.output_identity)
                    }) {
                        audio.control.reclaim_sample_recording();
                    }
                    if setup.is_canceled() {
                        self.status = "audio recording canceled".into();
                    } else {
                        self.disarm_failed_audio_take(binding);
                        self.error = Some(format!("audio recording failed · {error}").into());
                    }
                    true
                }
                Err(TryRecvError::Empty) => {
                    if self.project_generation != binding.context.project_generation
                        || self
                            .state
                            .as_ref()
                            .is_none_or(|state| state.revision != binding.context.revision)
                        || self
                            .audio
                            .as_ref()
                            .and_then(|audio| audio.control.output_identity())
                            != Some(binding.source.output_identity)
                    {
                        setup.cancel();
                        if let Some(audio) = self.audio.as_ref().filter(|audio| {
                            audio.control.output_identity() == Some(binding.source.output_identity)
                        }) {
                            audio.control.stop_sample_recording();
                        }
                    }
                    self.recording.audio.stage = Stage::Opening { binding, setup };
                    false
                }
                Err(TryRecvError::Disconnected) => {
                    if let Some(audio) = self.audio.as_mut().filter(|audio| {
                        audio.control.output_identity() == Some(binding.source.output_identity)
                    }) {
                        audio.control.stop_sample_recording();
                        audio.control.reclaim_sample_recording();
                    }
                    self.disarm_failed_audio_take(binding);
                    self.error = Some("audio recording setup ended unexpectedly".into());
                    true
                }
            },
            Stage::Capturing {
                binding,
                mut job,
                mut started,
                mut stopping,
                mut invalidated,
                mut monitoring,
                monitor_installed,
                mut monitor_error,
            } => {
                if self.project_generation != binding.context.project_generation
                    || self
                        .state
                        .as_ref()
                        .is_none_or(|state| state.revision != binding.context.revision)
                    || self
                        .audio
                        .as_ref()
                        .and_then(|audio| audio.control.output_identity())
                        != Some(binding.source.output_identity)
                {
                    job.stop_on_control();
                    stopping = true;
                    invalidated = true;
                }
                let became_started = !started
                    && !stopping
                    && job.input_capturing_on_control()
                    && (binding.cell.is_none()
                        || self
                            .audio
                            .as_ref()
                            .is_some_and(|a| a.control.console_punch().is_some()));
                if became_started {
                    started = true;
                    self.status = if binding.cell.is_some() {
                        self.recording.audio.input_status(&format!(
                            "recording audio input · {} s loop limit",
                            hex_audio::sample_recording::AUDIO_LOOP_SECONDS
                        ))
                    } else {
                        self.recording
                            .audio
                            .input_status("recording audio input · click to stop")
                    };
                }
                let mut monitor_changed = false;
                if monitoring != Monitoring::Hardware && monitoring != Monitoring::Failed {
                    let monitor_status = self
                        .audio
                        .as_mut()
                        .filter(|audio| {
                            audio.control.output_identity() == Some(binding.source.output_identity)
                        })
                        .and_then(|audio| audio.control.input_monitor())
                        .map(|control| {
                            if stopping {
                                control.stop();
                            }
                            control.status()
                        });
                    if !stopping {
                        match monitor_action(monitoring, monitor_status) {
                            MonitorAction::StartInput => {
                                job.permit_input_start_on_control();
                                monitoring = Monitoring::Active;
                                monitor_changed = true;
                            }
                            MonitorAction::Failed(reason) => {
                                self.error =
                                    Some(format!("software monitoring ended · {reason}").into());
                                monitor_error = Some(reason);
                                if started {
                                    self.status =
                                        "recording audio input · monitoring unavailable".into();
                                }
                                if !started {
                                    job.stop_on_control();
                                    stopping = true;
                                    invalidated = true;
                                }
                                monitoring = Monitoring::Failed;
                                monitor_changed = true;
                            }
                            MonitorAction::Wait | MonitorAction::Continue => {}
                        }
                    }
                }
                match job.try_result_on_control() {
                    Ok(None) => {
                        let preview_changed = if invalidated {
                            self.recording.audio.preview.take().is_some()
                        } else {
                            job.waveform().is_some_and(|peaks| {
                                self.recording.audio.show_preview(binding, peaks)
                            })
                        };
                        self.recording.audio.stage = Stage::Capturing {
                            binding,
                            job,
                            started,
                            stopping,
                            invalidated,
                            monitoring,
                            monitor_installed,
                            monitor_error,
                        };
                        became_started || monitor_changed || preview_changed
                    }
                    Ok(Some(outcome)) => {
                        if monitor_installed {
                            self.stop_recording_monitor(binding.source.output_identity);
                        }
                        if let Some(audio) = self.audio.as_mut().filter(|audio| {
                            audio.control.output_identity() == Some(binding.source.output_identity)
                        }) {
                            audio.control.reclaim_sample_recording();
                        }
                        let stop_after =
                            std::mem::take(&mut self.recording.audio.stop_transport_after);
                        if stop_after {
                            self.stop();
                        }
                        let failed_path = invalidated.then(|| job.path().to_owned());
                        self.finish_audio_take(binding, outcome, invalidated);
                        if let (Some(reason), Some(path)) = (monitor_error, failed_path) {
                            self.error = Some(
                                format!(
                                    "software monitoring failed · {reason} · take path {}",
                                    hex_session::service::text::verbatim(path.display())
                                )
                                .into(),
                            );
                        }
                        true
                    }
                    Err(_) => {
                        if monitor_installed {
                            self.stop_recording_monitor(binding.source.output_identity);
                        }
                        if let Some(audio) = self.audio.as_mut().filter(|audio| {
                            audio.control.output_identity() == Some(binding.source.output_identity)
                        }) {
                            audio.control.stop_sample_recording();
                            audio.control.reclaim_sample_recording();
                        }
                        if std::mem::take(&mut self.recording.audio.stop_transport_after) {
                            self.stop();
                        }
                        self.disarm_failed_audio_take(binding);
                        self.error = Some(
                            format!(
                                "audio recording ended without a result · take path {}",
                                hex_session::service::text::verbatim(job.path().display())
                            )
                            .into(),
                        );
                        true
                    }
                }
            }
        }
    }

    pub(super) fn record_target_is_current(&self, binding: Binding) -> bool {
        self.record_target_matches(binding)
            && self
                .audio_status()
                .and_then(|status| status.recording_source())
                == Some(binding.source)
    }

    pub(super) fn record_target_matches(&self, binding: Binding) -> bool {
        self.project_generation == binding.context.project_generation
            && self.state.as_ref().is_some_and(|state| {
                state.revision == binding.context.revision
                    && if binding.cell.is_some() {
                        // The immutable input remains armed even as the foreground
                        // destination advances to another column.
                        self.is_track_armed(binding.track)
                    } else {
                        self.recording.audio.target_track(
                            self.project_generation,
                            &state.project,
                            self.selected_track,
                        ) == Some(binding.track)
                    }
            })
    }

    // A terminal failure must not turn the next transport poll into another
    // take. Leave the user's track arm and automation preference intact.
    pub(super) fn disarm_failed_audio_take(&mut self, binding: Binding) {
        if binding.context.project_generation == self.project_generation
            && self.recording.mode.normal_record_enabled()
        {
            if self.midi_editor.recorder.paired_audio == Some(binding.track) {
                self.finish_midi_recording();
            }
            self.disarm_normal_record();
        }
    }

    pub(super) fn finish_audio_take(
        &mut self,
        binding: Binding,
        outcome: CoordinatedOutcome,
        invalidated: bool,
    ) {
        if invalidated {
            let path = match &outcome {
                CoordinatedOutcome::Completed { path, .. }
                | CoordinatedOutcome::Failed { path, .. } => path,
            };
            self.disarm_failed_audio_take(binding);
            self.error = Some(
                format!(
                    "audio recording canceled or project changed · take path {}",
                    hex_session::service::text::verbatim(path.display())
                )
                .into(),
            );
            return;
        }
        if let CoordinatedOutcome::Failed { path, reason, .. } = &outcome {
            self.disarm_failed_audio_take(binding);
            self.error = Some(
                format!(
                    "audio recording failed · {reason} · take path {}",
                    hex_session::service::text::verbatim(path.display())
                )
                .into(),
            );
            return;
        }
        let region = self
            .recording
            .audio
            .clock
            .as_ref()
            .and_then(|clock| clock.region)
            .filter(|r| r.enabled())
            .map(|r| r.start()..r.end());
        let take = if binding.cell.is_some() {
            if let CoordinatedOutcome::Completed { input, .. } = &outcome {
                self.recording.audio.sequence.frames = Some(input.frames);
            }
            outcome
                .console_take(binding.source)
                .map(|path| (path.to_owned(), 0, 0))
        } else {
            outcome
                .arrangement_take_with_loop(binding.source, region)
                .map(|take| {
                    (
                        take.path.to_owned(),
                        take.timeline_start,
                        take.source_offset,
                    )
                })
        };
        let (path, timeline_start, source_offset) = match take {
            Ok(take) => take,
            Err(error) => {
                let path = match &outcome {
                    CoordinatedOutcome::Completed { path, .. }
                    | CoordinatedOutcome::Failed { path, .. } => path,
                };
                self.disarm_failed_audio_take(binding);
                self.error = Some(
                    format!(
                        "audio recording failed · {error} · take path {}",
                        hex_session::service::text::verbatim(path.display())
                    )
                    .into(),
                );
                return;
            }
        };
        self.commit_or_defer_audio_take(binding, path, timeline_start, source_offset);
    }

    // Stop can revoke VST3 endpoints while the writer is sealing the WAV.
    // Keep the take off the worker queue until the original project can
    // supply current plug-in state, including while earlier edits drain.
    fn audio_take_commit_deferred(&self) -> bool {
        self.audio_pub.stopped_playback_restore.is_some()
            || self.audio_pub.recovery.generation().is_some()
            || self.recording.native_automation.has_deferred_or_busy()
            || self.midi_editor.recorder.blocks_edits()
    }

    pub(super) fn commit_or_defer_audio_take(
        &mut self,
        mut binding: Binding,
        path: PathBuf,
        timeline_start: u64,
        source_offset: u64,
    ) {
        if binding.cell.is_some() {
            // A final cut may have landed between polling the device and
            // receiving the writer's terminal. The file is already closed.
            if let Some((_, cut)) = &self.recording.audio.next_cell {
                cut.cancel();
            }
            self.poll_next_audio_cell();
            let audio = &self.recording.audio;
            if audio.sequence.failed || audio.next_cell.is_some() {
                self.error = Some(
                    format!(
                        "audio recording cut unavailable · take retained at {}",
                        hex_session::service::text::verbatim(path.display())
                    )
                    .into(),
                );
                return;
            }
            if let Some((track, scene)) = audio.sequence.current {
                binding.track = track;
                binding.cell = Some(scene);
            }
        }
        if self.audio_take_commit_deferred() {
            self.recording.audio.pending_commit = Some(PendingCommit {
                binding,
                path,
                timeline_start,
                source_offset,
            });
            self.status = "finishing recording · committing audio take next".into();
            return;
        }
        self.commit_audio_take(binding, path, timeline_start, source_offset);
    }

    pub(super) fn commit_audio_take(
        &mut self,
        binding: Binding,
        path: PathBuf,
        timeline_start: u64,
        source_offset: u64,
    ) {
        if self.persistence.audio_batch.is_some() || self.device_panel.gesture.snapshot().is_some()
        {
            self.error = Some(
                format!(
                    "audio recording could not be committed · take retained at {}",
                    hex_session::service::text::verbatim(path.display())
                )
                .into(),
            );
            return;
        }
        let sequence = &self.recording.audio.sequence;
        let request = match binding.cell {
            Some(scene) if !sequence.earlier.is_empty() => Request::recorded_console_sequence(
                path.clone(),
                binding.track,
                scene,
                binding.context,
                self.cell_audio_period(binding.track, scene),
                sequence.earlier.clone(),
                sequence.frames.unwrap_or(0),
            ),
            Some(scene) => Request::recorded_console_take_with_period(
                path.clone(),
                binding.track,
                scene,
                binding.context,
                self.cell_audio_period(binding.track, scene),
            ),
            None => Request::recorded_audio_take(
                path.clone(),
                binding.track,
                timeline_start,
                source_offset,
                binding.context,
            ),
        };
        let (request, control) = match request {
            Ok(request) => request,
            Err(error) => {
                self.error = Some(
                    format!(
                        "audio recording could not be committed · {error} · take retained at {}",
                        hex_session::service::text::verbatim(path.display())
                    )
                    .into(),
                );
                return;
            }
        };
        if self.enqueue_captured_audio_import(request) {
            self.persistence.audio_batch = Some(control);
            self.persistence.audio_batch_progress = None;
            self.recording.audio.pending_commit_path = Some(path);
            self.status = "committing recorded audio".into();
        } else {
            self.error = Some(
                format!(
                    "audio recording could not be queued · take retained at {}",
                    hex_session::service::text::verbatim(path.display())
                )
                .into(),
            );
        }
    }
}
