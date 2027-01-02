//! Audio-endpoint MIDI take arming and bounded receipt polling.
use super::*;

impl EditorView {
    pub(super) fn arm_prepared_midi_take(&mut self) -> Result<bool, &'static str> {
        if !self.recording.computer_keyboard.prepared || !self.controller_capture_ready() {
            return Ok(false);
        }
        self.validate_recording_scene()?;
        let punch = self.arrangement_punch();
        let interface = self
            .midi_editor
            .recorder
            .paired_audio
            .is_some_and(|track| self.armed_interface() == Some(track));
        let route_snapshot = self.current_route_snapshot();
        let binding = self
            .midi_editor
            .recorder
            .binding
            .as_ref()
            .ok_or("midi take binding is missing")?;
        let input = self
            .recording
            .computer_keyboard
            .input
            .as_ref()
            .ok_or("midi recording input was cancelled")?;
        let hardware = self.controller_capture_activation(input)?;
        let console_start = self.console_recording_start();
        let audio = self.audio.as_mut().ok_or("midi recording output closed")?;
        let status = audio
            .control
            .status()
            .ok_or("midi recording output closed")?;
        let Some(source) = status.recording_source().filter(|s| {
            s.context.project_generation == self.midi_editor.recorder.generation
                && s.context.editor_revision == self.midi_editor.recorder.revision
                && Some(s.output_identity) == self.midi_editor.recorder.output_identity
                && self
                    .midi_editor
                    .recorder
                    .prepared_audio_revision
                    .is_some_and(|revision| s.audio_revision >= revision)
        }) else {
            return Ok(false);
        };
        // Preparing the input can replace the graph, so punch in on its clock.
        let punched = if binding.new_session_cell().is_some() {
            let Some(snapshot) =
                route_snapshot.filter(|snapshot| snapshot.audio_revision == source.audio_revision)
            else {
                return Ok(false);
            };
            let state = self.state.as_ref().ok_or("midi recording project closed")?;
            Some(Arc::new(binding.repunch_session_cell(
                &state.project,
                snapshot.clock_anchor,
                status.performance_frame.load(Acquire),
            )?))
        } else {
            None
        };
        let binding = punched.as_ref().unwrap_or(binding);
        const PASSES: usize = hex_project::Editor::MAX_OVERDUB_PASSES;
        const _: () = assert!(PASSES == hex_engine::midi_capture::replay::MAX_PASSES);
        let overdub = binding.overdub(PASSES)?;
        let replay = if punched.is_some() || overdub.is_some() {
            Some(binding.prepare_console_replay()?)
        } else {
            None
        };
        let Some(take_id) = self
            .midi_editor
            .recorder
            .serial
            .checked_add(1)
            .filter(|id| *id <= u64::MAX >> 2)
        else {
            return Err("midi take identity exhausted");
        };
        let output_epoch = input
            .output_epoch_on_control()
            .ok_or("midi recording output activation is unavailable")?;
        let keys = input
            .begin_ordered_keys_on_control()
            .map_err(|_| "midi recording input could not be activated")?;
        let target = Target {
            capture: MidiCaptureBinding {
                take_id,
                track: binding.track(),
                device: binding.instrument(),
                sample_rate: binding.sample_rate(),
                output_epoch,
                keys,
                hardware,
                first_frame: binding.first_frame(),
                end_frame: overdub
                    .as_ref()
                    .map_or_else(|| binding.end_frame(), |span| span.end_frame()),
                loop_region: binding.loop_region(),
                route: binding.capture_route(),
            },
            project_generation: self.midi_editor.recorder.generation,
            canonical_revision: self.midi_editor.recorder.revision,
            audio_revision: source.audio_revision,
            output_identity: source.output_identity,
            transport_epoch: status.transport_epoch.load(Acquire),
        };
        let result = if let Some(take) = self.midi_editor.recorder.scene.as_mut() {
            replay
                .ok_or("missing replay for armed scene")
                .and_then(|replay| {
                    take.arm(
                        &mut audio.control,
                        source,
                        console_start,
                        Some((target, replay)),
                        self.state.as_ref().and_then(|s| s.document_path.clone()),
                    )
                })
        } else {
            match (overdub, binding.new_session_cell(), replay) {
                (Some(span), _, Some(replay)) => {
                    audio
                        .control
                        .midi_begin_overdub(target, span.scene().value(), replay)
                }
                (_, Some((_, scene)), Some(replay)) => audio
                    .control
                    .arm_console_midi(target, scene.value(), console_start, replay)
                    .map_err(|_| "could not prepare recorded clip playback")
                    .and_then(|()| {
                        audio
                            .control
                            .midi_begin(target)
                            .inspect_err(|_| audio.control.cancel_console_loop())
                    }),
                (None, None, None) if interface => {
                    audio.control.midi_begin_with_interface(target, punch)
                }
                (None, None, None) => match punch {
                    Some(start) => audio.control.midi_begin_after_count(target, start),
                    None => audio.control.midi_begin(target),
                },
                _ => Err("console recording target changed"),
            }
        };
        if let Err(reason) = result {
            let _ = input.seal_ordered_keys_on_control(keys);
            return Err(reason);
        }
        if punched.is_some() {
            self.midi_editor.recorder.binding = punched;
        }
        self.midi_editor.recorder.serial = take_id;
        self.midi_editor.recorder.keys = Some(keys);
        self.midi_editor.recorder.input = Some(Arc::clone(input));
        self.midi_editor.recorder.target = Some(target);
        self.midi_editor.recorder.mode = Mode::Capturing;
        self.status = "midi recording requested · waiting for output".into();
        Ok(true)
    }
    fn cancel_invalid_midi_delivery(&mut self, reason: &'static str) {
        self.error = Some(reason.into());
        if let Some(audio) = &self.audio {
            audio.control.midi_cancel();
        }
        self.midi_editor.recorder.mode = Mode::Finishing;
    }

    pub(in crate::editor) fn tick_midi_recording(&mut self) -> bool {
        if !self.midi_editor.recorder.blocks_edits() {
            // An explicit discard can precede a late terminal on a faulted
            // output. Drain that cancelled take so admission can be released.
            let mut changed = false;
            for _ in 0..1026 {
                if self
                    .audio
                    .as_mut()
                    .and_then(|audio| audio.control.midi_receipt())
                    .is_none()
                {
                    break;
                }
                changed = true;
            }
            return changed;
        }
        if self.poll_scene_writer() {
            return true;
        }
        let switched = self.poll_next_midi_cell();
        if matches!(
            self.midi_editor.recorder.mode,
            Mode::Preparing | Mode::Capturing | Mode::Finishing
        ) && self.midi_editor.recorder.output_identity.is_some()
            && self.audio.as_ref().is_none_or(|audio| {
                audio.control.output_identity() != self.midi_editor.recorder.output_identity
                    || audio.control.status().is_none()
            })
        {
            self.keep_interrupted_midi_take(None, "the audio output changed");
            return true;
        }
        if self.midi_editor.recorder.preparing() {
            if self.recording.computer_keyboard.suspended {
                self.midi_editor.recorder.clear();
                self.error = Some("midi recording input preparation refused".into());
                return true;
            }
            match self.arm_prepared_midi_take() {
                Ok(changed) => {
                    if changed {
                        if let Some(track) = self.midi_editor.recorder.paired_audio {
                            self.start_paired_audio_recording(track);
                            if !self.recording.audio.capture_active_on_audio() {
                                self.finish_midi_recording();
                                self.disarm_normal_record();
                            }
                        }
                        return true;
                    }
                }
                Err(reason) => {
                    self.midi_editor.recorder.clear();
                    self.error = Some(reason.into());
                    return true;
                }
            }
        }
        if self.midi_editor.recorder.mode == Mode::Ready
            && self.midi_editor.recorder.commit_deferred
            && self.midi_editor.recorder.pending_commit.is_none()
            && self.device_panel.pending_plugin_effect.is_none()
            && !self.recording.audio.capture_active_on_audio()
            && self.audio_pub.stopped_playback_restore.is_none()
            && self.audio_pub.recovery.generation().is_none()
            && !self.recording.native_automation.has_deferred_or_busy()
            && !self.has_output_fault_requiring_recovery()
        {
            self.midi_editor.recorder.commit_deferred = false;
            self.commit_midi_take();
            return true;
        }
        let previous_count = self.midi_editor.recorder.console_onsets;
        let mut changed = switched;
        // The callback's bounded ring is drained on control, without taking any
        // project/audio owner into GPUI. Terminal has independent queue capacity.
        for _ in 0..1026 {
            let receipt = self
                .audio
                .as_mut()
                .and_then(|audio| audio.control.midi_receipt());
            let Some(receipt) = receipt else {
                break;
            };
            if Some(receipt.target()) != self.midi_editor.recorder.target {
                continue;
            }
            changed = true;
            if matches!(receipt, Receipt::Finished { .. } | Receipt::Aborted { .. }) {
                self.poll_next_midi_cell();
            }
            if self.midi_editor.recorder.mode == Mode::Interrupted {
                if matches!(receipt, Receipt::Finished { .. } | Receipt::Aborted { .. }) {
                    self.midi_editor.recorder.seal();
                }
                continue;
            }
            match receipt {
                Receipt::Armed {
                    target,
                    clock,
                    latency_frames,
                } => {
                    let mut first = target.capture.first_frame;
                    if let Some(binding) = self
                        .midi_editor
                        .recorder
                        .binding
                        .as_mut()
                        .filter(|b| b.new_session_cell().is_some())
                    {
                        let result = self
                            .audio
                            .as_ref()
                            .and_then(|a| a.control.console_punch())
                            .filter(|(at, _)| *at == clock.performance_frame)
                            .ok_or("console recording start was not confirmed")
                            .and_then(|(at, beat)| {
                                Arc::get_mut(binding)
                                    .ok_or("recorded clip binding is still in use")?
                                    .set_session_start(at, hex_project::BeatTime::from_raw(beat))
                            });
                        if let Err(reason) = result {
                            self.cancel_invalid_midi_delivery(reason);
                            continue;
                        }
                        first = clock.performance_frame;
                    }
                    match MidiTake::new_with_latency_and_loop(
                        first,
                        target.capture.end_frame,
                        clock,
                        latency_frames,
                        target.capture.loop_region,
                    ) {
                        Ok(take) => {
                            self.midi_editor.recorder.take = Some(take);
                            self.status = "midi recording · next-block input timing".into();
                        }
                        Err(reason) => self.cancel_invalid_midi_delivery(reason),
                    }
                }
                Receipt::LoopChanged { clock, region, .. } => {
                    let recorder = &mut self.midi_editor.recorder;
                    if region.is_some()
                        && region != recorder.binding.as_ref().and_then(|b| b.loop_bounds())
                    {
                        self.cancel_invalid_midi_delivery(
                            "midi loop bounds changed during recording",
                        );
                    } else if let Some(take) = &mut recorder.take
                        && let Err(reason) = take.switch_loop(clock, region)
                    {
                        self.cancel_invalid_midi_delivery(reason);
                    }
                }
                Receipt::Note {
                    note,
                    content_frame,
                    ..
                } => {
                    let recorder = &mut self.midi_editor.recorder;
                    if let Some(take) = &mut recorder.take {
                        if let Err(reason) = take.push(note, content_frame) {
                            self.cancel_invalid_midi_delivery(reason);
                        } else if matches!(
                            note.event,
                            hex_engine::midi_capture::MidiCaptureEvent::On { .. }
                        ) && recorder.target.is_some_and(|target| {
                            !matches!(
                                target.capture.route,
                                hex_engine::midi_capture::MidiCaptureRoute::Arrangement
                            )
                        }) {
                            recorder.console_onsets += 1;
                        }
                    }
                }
                Receipt::Finished { clock, target } => {
                    self.midi_editor.recorder.seal();
                    if clock.is_none() && self.midi_editor.recorder.take.is_none() {
                        self.midi_editor.recorder.clear();
                        continue;
                    }
                    let recorder = &mut self.midi_editor.recorder;
                    let Some((clock, take)) =
                        clock.and_then(|c| recorder.take.take().map(|t| (c, t)))
                    else {
                        self.keep_interrupted_midi_take(None, "its end was not confirmed");
                        continue;
                    };
                    if let Some((frame, beat)) = self
                        .audio
                        .as_ref()
                        .and_then(|a| a.control.console_boundary())
                        && frame == clock.performance_frame
                        && let Some(binding) = recorder
                            .binding
                            .as_mut()
                            .filter(|b| b.new_session_cell().is_some())
                        && let Err(reason) = Arc::get_mut(binding)
                            .ok_or("recorded clip binding is still in use")
                            .and_then(|b| b.set_session_end(hex_project::BeatTime::from_raw(beat)))
                    {
                        recorder.take = Some(take);
                        self.keep_interrupted_midi_take(Some(clock), reason);
                        continue;
                    }
                    match take.finish_for_commit(clock) {
                        Ok(payload) => {
                            let overdub_full = matches!(
                                target.capture.route,
                                hex_engine::midi_capture::MidiCaptureRoute::SessionMidi { .. }
                            ) && payload.stop_frame == target.capture.end_frame
                                && recorder
                                    .binding
                                    .as_ref()
                                    .is_some_and(|b| b.end_frame() < payload.stop_frame);
                            recorder.complete(payload);
                            // Without a button press, normal Record would
                            // automatically arm again after publication.
                            if overdub_full {
                                self.disarm_normal_record();
                                self.status =
                                    "overdub pass limit reached · recording stopped".into();
                            }
                            self.commit_midi_take();
                        }
                        Err((take, reason)) => {
                            recorder.take = Some(take);
                            self.keep_interrupted_midi_take(Some(clock), reason);
                        }
                    }
                }
                Receipt::Aborted { reason, .. } if self.midi_editor.recorder.take.is_none() => {
                    // Nothing was captured, so there is nothing to keep or discard.
                    self.midi_editor.recorder.clear();
                    self.status = "midi recording did not start".into();
                    self.error = Some(
                        format!(
                            "midi recording did not start · {}",
                            crate::editor::user_errors::midi_abort(reason)
                        )
                        .into(),
                    );
                }
                Receipt::Aborted {
                    reason,
                    last_delivered,
                    ..
                } => self.keep_interrupted_midi_take(
                    last_delivered,
                    crate::editor::user_errors::midi_abort(reason),
                ),
            }
        }
        if changed {
            let recorder = &mut self.midi_editor.recorder;
            recorder.update_overview();
            let remaining =
                hex_audio::midi_recording::MAX_TAKE_NOTES.saturating_sub(recorder.console_onsets);
            if recorder.mode == Mode::Capturing
                && previous_count != recorder.console_onsets
                && remaining <= 512
            {
                self.status =
                    format!("midi recording · {remaining} notes remaining · finish the clip");
            }
        }
        if self.midi_editor.recorder.mode == Mode::Capturing
            && self.midi_editor.recorder.take.is_some()
            && let Some(pos) = self
                .audio_status()
                .map(|s| s.performance_frame.load(Acquire))
            && self.midi_editor.recorder.last_live_preview_frame != Some(pos)
        {
            self.midi_editor.recorder.last_live_preview_frame = Some(pos);
            changed = true;
        }
        changed
    }
}
