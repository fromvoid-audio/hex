//! Two-mode transport recording orchestration (normal audio/MIDI record +
//! persistent automation record) and unified track arming.
use super::{EditorMode, EditorView};
use hex_project::{DeviceId, Project, Track, TrackId};
use std::sync::atomic::Ordering::Acquire;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TrackRecordKind {
    Midi,
    Audio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingNormalRecord {
    generation: u64,
    revision: u64,
    kind: TrackRecordKind,
    /// Armed Arrangement track (`None` for Console/Session clip recording).
    track: Option<TrackId>,
}

#[derive(Default)]
pub(super) struct RecordMode {
    /// Persistent mode toggle: when enabled, automation can be recorded into armed tracks.
    automation_record: bool,
    /// Unified armed arrangement tracks (scoped by `project_generation`).
    armed_tracks: Vec<(u64, TrackId)>,
    /// Deferred normal recording start while transport transitions from stopped to playing.
    pending_normal_record: Option<PendingNormalRecord>,
}

impl RecordMode {
    pub(super) fn automation_record_enabled(&self) -> bool {
        self.automation_record
    }

    pub(super) fn set_automation_record(&mut self, enabled: bool) {
        self.automation_record = enabled;
    }

    pub(super) fn pending_normal_record(&self) -> bool {
        self.pending_normal_record.is_some()
    }

    pub(super) fn cancel_pending_normal_record(&mut self) -> bool {
        self.pending_normal_record.take().is_some()
    }

    pub(super) fn is_armed(&self, generation: u64, track: TrackId) -> bool {
        self.armed_tracks.contains(&(generation, track))
    }

    pub(super) fn armed_tracks_for(&self, generation: u64) -> impl Iterator<Item = TrackId> + '_ {
        self.armed_tracks
            .iter()
            .filter(move |(owner, _)| *owner == generation)
            .map(|(_, track)| *track)
    }

    pub(super) fn has_armed_tracks(&self, generation: u64) -> bool {
        self.armed_tracks
            .iter()
            .any(|(owner, _)| *owner == generation)
    }

    pub(super) fn reconcile(&mut self, generation: u64, project: &Project, replaced: bool) {
        if replaced {
            self.armed_tracks.clear();
            self.pending_normal_record = None;
            return;
        }
        self.armed_tracks.retain(|(owner, id)| {
            *owner == generation && project.track(*id).is_some_and(|track| !track.is_group())
        });
        if self.pending_normal_record.is_some_and(|pending| {
            pending.generation != generation
                || pending
                    .track
                    .is_some_and(|id| project.track(id).is_none_or(|track| track.is_group()))
        }) {
            self.pending_normal_record = None;
        }
    }
}

/// Classify a hybrid track for normal recording: tracks with an instrument record
/// MIDI; tracks without an instrument record audio.
pub(super) fn classify_track(track: &Track) -> TrackRecordKind {
    if track.instrument().is_some() {
        TrackRecordKind::Midi
    } else {
        TrackRecordKind::Audio
    }
}

impl EditorView {
    pub(super) fn is_track_armed(&self, track: TrackId) -> bool {
        self.record_mode.is_armed(self.project_generation, track)
            || self
                .audio_recorder
                .is_audio_armed(self.project_generation, track)
    }

    pub(super) fn automation_record_enabled(&self) -> bool {
        self.record_mode.automation_record_enabled()
    }

    pub(super) fn normal_record_active(&self) -> bool {
        self.audio_recorder.blocks_edits()
            || self.midi_editor.recorder.blocks_edits()
            || self.record_mode.pending_normal_record()
    }

    pub(super) fn normal_record_label(&self) -> &'static str {
        if self.record_mode.pending_normal_record() {
            return "starting playback for recording · click to cancel";
        }
        if self.audio_recorder.blocks_edits() {
            return self.audio_recorder.label();
        }
        if self.midi_editor.recorder.blocks_edits() {
            return self.midi_editor.recorder.label();
        }
        "record audio or midi into armed tracks"
    }

    pub(super) fn automation_record_label(&self) -> &'static str {
        if self.record_mode.automation_record_enabled() {
            "automation record on · click to disable"
        } else {
            "automation record · record automation into armed tracks"
        }
    }

    /// Resolve the live MIDI input target track: an active MIDI take's track
    /// takes priority, then an armed instrument track (preferring the selected
    /// track if armed), falling back to the selected track.
    pub(super) fn live_midi_target_track(&self, project: &Project) -> Option<TrackId> {
        if let Some(track) = self.midi_editor.recorder.target_track() {
            return Some(track);
        }
        if let Some(selected) = self.selected_track
            && self.is_track_armed(selected)
            && project
                .track(selected)
                .is_some_and(|track| track.instrument().is_some())
        {
            return Some(selected);
        }
        if let Some(armed_midi) = self
            .record_mode
            .armed_tracks_for(self.project_generation)
            .find(|id| {
                project
                    .track(*id)
                    .is_some_and(|track| track.instrument().is_some())
            })
        {
            return Some(armed_midi);
        }
        self.selected_track
    }

    /// True when `device` is an instrument, MIDI processor, or effect owned by
    /// a currently armed arrangement track.
    pub(super) fn device_belongs_to_armed_track(&self, device: DeviceId) -> bool {
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        state.project.tracks().iter().any(|track| {
            self.is_track_armed(track.id())
                && (track.instrument().is_some_and(|d| d.id() == device)
                    || track.midi_processor().is_some_and(|d| d.id() == device)
                    || track.devices().iter().any(|d| d.id() == device))
        })
    }

    pub(super) fn reconcile_record_arms(&mut self, project: &Project, replaced: bool) {
        self.record_mode
            .reconcile(self.project_generation, project, replaced);
        self.audio_recorder.reconcile_audio_arm(project, replaced);
        self.sync_audio_recorder_arm(project);
    }

    fn sync_audio_recorder_arm(&mut self, project: &Project) {
        let generation = self.project_generation;
        let audio_track = self
            .record_mode
            .armed_tracks_for(generation)
            .find(|id| {
                project.track(*id).is_some_and(|track| {
                    !track.is_group() && classify_track(track) == TrackRecordKind::Audio
                })
            })
            .map(|id| (generation, id));
        self.audio_recorder.set_armed_track(audio_track);
    }

    pub(super) fn toggle_track_arm(&mut self, track: TrackId, generation: u64, additive: bool) {
        if generation != self.project_generation {
            return;
        }
        if self.audio_recorder.blocks_edits() {
            self.error = Some("finish the audio recording before changing its armed track".into());
            return;
        }
        if self.midi_editor.recorder.blocks_edits() || self.record_mode.pending_normal_record() {
            self.error = Some("finish recording before changing armed tracks".into());
            return;
        }
        let Some(project) = self
            .state
            .as_ref()
            .map(|state| std::sync::Arc::clone(&state.project))
        else {
            return;
        };
        let Some(track_ref) = project.track(track).filter(|t| !t.is_group()) else {
            self.error = Some("recording requires an ordinary resident arrangement track".into());
            return;
        };
        if self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident {
            self.error = Some("recording requires an ordinary resident arrangement track".into());
            return;
        }
        let key = (generation, track);
        let was_armed = self.record_mode.armed_tracks.contains(&key);
        if additive {
            if was_armed {
                self.record_mode.armed_tracks.retain(|entry| *entry != key);
            } else {
                self.record_mode.armed_tracks.push(key);
            }
        } else if self.record_mode.armed_tracks.as_slice() == [key] {
            self.record_mode.armed_tracks.clear();
        } else {
            self.record_mode.armed_tracks.clear();
            self.record_mode.armed_tracks.push(key);
        }
        self.sync_audio_recorder_arm(&project);
        self.audio_recorder.mark_paused_input_target_changed();
        let now_armed = self.record_mode.armed_tracks.contains(&key);
        self.status = if now_armed {
            match classify_track(track_ref) {
                TrackRecordKind::Midi => "track armed for midi and automation recording",
                TrackRecordKind::Audio => "track armed for audio and automation recording",
            }
        } else {
            "track disarmed"
        }
        .into();
        self.error = None;
        self.wake_poll();
    }

    pub(super) fn toggle_automation_record(&mut self) {
        let next = !self.record_mode.automation_record_enabled();
        self.record_mode.set_automation_record(next);
        if next {
            self.status = if self.record_mode.has_armed_tracks(self.project_generation) {
                "automation record enabled for armed tracks"
            } else {
                "automation record enabled · arm a track to record automation"
            }
            .into();
        } else {
            self.disarm_automation_record_idle_targets();
            self.status = "automation record disabled".into();
        }
        self.wake_poll();
    }

    pub(super) fn toggle_normal_record(&mut self) {
        self.wake_poll();
        // Turning normal record OFF stops/cancels normal recording and leaves
        // automation record unchanged (persistent mode toggle).
        if self.record_mode.cancel_pending_normal_record() {
            self.status = "recording cancelled".into();
            return;
        }
        if self.audio_recorder.blocks_edits() {
            self.toggle_audio_recording();
            return;
        }
        if self.midi_editor.recorder.blocks_edits() {
            self.toggle_midi_recording();
            return;
        }
        if self.audio.is_none() {
            self.error = Some("audio output is unavailable".into());
            return;
        }
        if self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident
            || self.edit_pending()
            || self.persistence.audio_batch.is_some()
            || self.audio_pub.pending_playback.is_some()
            || !self.audio_pub.playback_candidates.is_empty()
            || self.device_panel.gesture.snapshot().is_some()
            || self.gain_recorder.blocks_edits()
            || self.native_automation_recorder.busy()
            || self.automation_take_recovery.unresolved()
        {
            self.error =
                Some("finish pending edits and use resident playback before recording".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            self.error = Some("no project is available".into());
            return;
        };
        let revision = state.revision;
        let (kind, target_track) = match self.mode {
            EditorMode::Session => (TrackRecordKind::Midi, None),
            EditorMode::Arrangement => {
                let mut armed: Vec<TrackId> = self
                    .record_mode
                    .armed_tracks_for(self.project_generation)
                    .filter(|id| {
                        state
                            .project
                            .track(*id)
                            .is_some_and(|track| !track.is_group())
                    })
                    .collect();
                if armed.is_empty()
                    && let Some(audio_track) =
                        self.audio_recorder.armed_track_for(self.project_generation)
                    && state
                        .project
                        .track(audio_track)
                        .is_some_and(|track| !track.is_group())
                {
                    armed.push(audio_track);
                }
                match armed.as_slice() {
                    [] => {
                        self.error = Some("arm a track before recording".into());
                        return;
                    }
                    [track_id] => {
                        let Some(track) = state.project.track(*track_id) else {
                            self.error = Some("arm a track before recording".into());
                            return;
                        };
                        (classify_track(track), Some(*track_id))
                    }
                    _ => {
                        self.error =
                            Some("arm one track at a time for audio or midi recording".into());
                        return;
                    }
                }
            }
        };
        match kind {
            TrackRecordKind::Midi => {
                if self.midi_editor.step.enabled || !self.worker_owns_keyboard_publication() {
                    self.error = Some(
                        "finish pending edits and use resident playback before recording midi"
                            .into(),
                    );
                    return;
                }
                if !self.computer_keyboard.enabled && !self.controller_wants_live_notes() {
                    self.error = Some(
                        "enable the computer midi keyboard or configure a hardware input before recording"
                            .into(),
                    );
                    return;
                }
            }
            TrackRecordKind::Audio => {
                if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
                    self.error = Some("audio recording currently requires macos arm64".into());
                    return;
                }
                if self.audio_recorder.waiting_for_monitor_retirement() {
                    self.error = Some("wait for software monitoring to finish stopping".into());
                    return;
                }
            }
        }
        // Automatically enable automation record by default when normal record is turned on.
        if self.automation_record_with_record_enabled() {
            self.record_mode.set_automation_record(true);
        }
        let playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(Acquire));
        if playing {
            self.start_normal_record_target(kind, target_track);
        } else {
            self.record_mode.pending_normal_record = Some(PendingNormalRecord {
                generation: self.project_generation,
                revision,
                kind,
                track: target_track,
            });
            self.toggle_play();
            if self.record_mode.pending_normal_record.is_some() {
                self.status = "starting playback for recording".into();
            }
        }
    }

    fn start_normal_record_target(&mut self, kind: TrackRecordKind, track: Option<TrackId>) {
        match kind {
            TrackRecordKind::Audio => self.toggle_audio_recording(),
            TrackRecordKind::Midi => self.toggle_midi_recording_for_track(track),
        }
    }

    pub(super) fn tick_record_mode(&mut self) -> bool {
        let Some(pending) = self.record_mode.pending_normal_record else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            self.record_mode.pending_normal_record = None;
            return true;
        };
        if pending.generation != self.project_generation || state.revision != pending.revision {
            self.record_mode.pending_normal_record = None;
            return true;
        }
        let Some(status) = self.audio_status() else {
            self.record_mode.pending_normal_record = None;
            return true;
        };
        if status.device_fault.load(Acquire) || status.render_fault.load(Acquire) {
            self.record_mode.pending_normal_record = None;
            return true;
        }
        let playing = status.playing.load(Acquire);
        if !playing {
            let still_starting = self.desired_playing(false)
                || self.settings.playback.pending.is_some()
                || self.audio_pub.deferred_toggle_play.is_some();
            if !still_starting {
                self.record_mode.pending_normal_record = None;
                return true;
            }
            return false;
        }
        let source_ready = status.recording_source().is_some_and(|source| {
            source.context.project_generation == pending.generation
                && source.context.editor_revision == pending.revision
        });
        if !source_ready {
            return false;
        }
        self.record_mode.pending_normal_record = None;
        self.start_normal_record_target(pending.kind, pending.track);
        true
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use hex_project::{Command, Created, Editor, Project};
    use std::sync::Arc;

    fn hybrid_project() -> (Project, TrackId, TrackId, TrackId) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(audio_track) = editor
            .execute(Command::AddTrack {
                name: "audio".into(),
            })
            .unwrap()
        else {
            panic!("audio track")
        };
        let Created::Track(midi_track) = editor
            .execute(Command::AddTrack {
                name: "synth".into(),
            })
            .unwrap()
        else {
            panic!("midi track")
        };
        let fm4 = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Instrument,
            hex_engine::DeviceTypeId::from_static("hex.instrument.fm4"),
        )
        .unwrap();
        editor
            .execute(Command::InsertInstrument {
                track: midi_track,
                state: fm4,
            })
            .unwrap();
        let Created::Track(second_audio) = editor
            .execute(Command::AddTrack {
                name: "audio 2".into(),
            })
            .unwrap()
        else {
            panic!("second audio track")
        };
        (
            editor.project().clone(),
            audio_track,
            midi_track,
            second_audio,
        )
    }

    #[test]
    fn hybrid_track_classification_follows_instrument_presence() {
        let (project, audio_track, midi_track, _) = hybrid_project();
        assert_eq!(
            classify_track(project.track(audio_track).unwrap()),
            TrackRecordKind::Audio
        );
        assert_eq!(
            classify_track(project.track(midi_track).unwrap()),
            TrackRecordKind::Midi
        );
    }

    #[gpui::test]
    fn transport_shows_two_record_buttons_and_supports_isolated_automation_record(
        cx: &mut TestAppContext,
    ) {
        let (project, audio_track, midi_track, _) = hybrid_project();
        let (window, editor) =
            super::super::rendered_test_fixture::editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.run_until_parked();

        assert!(visual.debug_bounds("record-toggle").is_some());
        assert!(visual.debug_bounds("automation-record-toggle").is_some());
        assert!(visual.debug_bounds("audio-record-toggle").is_none());

        // Automation record toggles on/off in isolation while stopped.
        let auto_btn = visual
            .debug_bounds("automation-record-toggle")
            .unwrap()
            .center();
        visual.simulate_click(auto_btn, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.automation_record_enabled());
            assert!(!view.normal_record_active());
        });
        visual.simulate_click(auto_btn, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(!view.automation_record_enabled());
        });

        // Plain click arms exclusively; Cmd+click arms multiple tracks.
        let arm_audio = visual
            .debug_bounds(Box::leak(
                format!("track-audio-arm-{}", audio_track.value()).into_boxed_str(),
            ))
            .unwrap()
            .center();
        let arm_midi = visual
            .debug_bounds(Box::leak(
                format!("track-audio-arm-{}", midi_track.value()).into_boxed_str(),
            ))
            .unwrap()
            .center();
        visual.simulate_click(arm_audio, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.is_track_armed(audio_track));
            assert!(!view.is_track_armed(midi_track));
        });
        visual.simulate_click(arm_midi, Modifiers::command());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.is_track_armed(audio_track));
            assert!(view.is_track_armed(midi_track));
            // Armed MIDI track becomes live MIDI target even when another track is selected.
            let project = &view.state.as_ref().unwrap().project;
            assert_eq!(view.live_midi_target_track(project), Some(midi_track));
        });
    }

    #[gpui::test]
    fn normal_record_auto_enables_automation_record_per_setting_and_keeps_it_on_when_stopped(
        cx: &mut TestAppContext,
    ) {
        let mut fixture = super::super::worker_ui_fixture::open_with_section_support(
            cx,
            vec![Command::AddTrack {
                name: "synth".into(),
            }],
            false,
            true,
        );
        let editor = fixture.editor.clone();
        let midi_track = editor.update(cx, |view, _| {
            let track = view.state.as_ref().unwrap().project.tracks()[0].id();
            track
        });
        // Insert Operator instrument via Service so worker + audio graph stay canonical.
        editor.update(cx, |view, _| {
            let fm4 = hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Instrument,
                hex_engine::DeviceTypeId::from_static("hex.instrument.fm4"),
            )
            .unwrap();
            assert!(view.enqueue(hex_session::service::Request::Edit(
                Command::InsertInstrument {
                    track: midi_track,
                    state: fm4,
                },
            )));
        });
        let deadline = crate::test_wait::hang_deadline();
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            editor.update(cx, |view, cx| view.tick(cx));
            let ready = editor.read_with(cx, |view, _| {
                view.state
                    .as_ref()
                    .and_then(|s| s.project.track(midi_track))
                    .is_some_and(|t| t.instrument().is_some())
                    && !view.edit_pending()
            });
            if ready {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }

        // Unarmed track is refused honestly.
        editor.update(cx, |view, _| {
            view.computer_keyboard.enabled = true;
            view.toggle_normal_record();
            assert!(!view.normal_record_active());
            assert!(!view.automation_record_enabled());
            assert!(
                view.error
                    .as_deref()
                    .is_some_and(|err| err.contains("arm a track"))
            );
        });

        // Arm the MIDI track. With default setting (true), pressing normal record while stopped
        // starts playback, queues MIDI recording, and auto-enables automation record.
        editor.update(cx, |view, _| {
            view.error = None;
            view.toggle_track_arm(midi_track, view.project_generation, false);
            assert!(view.automation_record_with_record_enabled());
            view.toggle_normal_record();
            assert!(view.normal_record_active());
            assert!(view.automation_record_enabled());
        });

        // Turning normal record off cancels pending start and leaves automation record ON.
        editor.update(cx, |view, _| {
            view.toggle_normal_record();
            assert!(!view.normal_record_active());
            assert!(
                view.automation_record_enabled(),
                "automation record must stay enabled when normal record turns off"
            );
            view.stop();
        });
        for _ in 0..4 {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            editor.update(cx, |view, cx| view.tick(cx));
        }

        // With setting disabled, turning normal record on does NOT auto-enable automation record.
        editor.update(cx, |view, _| {
            view.toggle_automation_record();
            assert!(!view.automation_record_enabled());
            view.settings
                .playback
                .preferences
                .automation_record_with_record = false;
            view.toggle_normal_record();
            assert!(view.normal_record_active());
            assert!(
                !view.automation_record_enabled(),
                "automation record must stay off when auto-enable setting is disabled"
            );
            view.toggle_normal_record();
            view.stop();
        });
        fixture.finish(cx);
    }

    #[gpui::test]
    fn automation_record_mode_records_vst3_host_parameter_on_armed_track_without_pre_arm(
        cx: &mut TestAppContext,
    ) {
        let (project, _, midi_track, _) = hybrid_project();
        let instrument_id = project
            .track(midi_track)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        let (_, editor) =
            super::super::rendered_test_fixture::editor_window(cx, project, Arc::default());
        editor.update(cx, |view, _| {
            assert!(!view.device_belongs_to_armed_track(instrument_id));
            view.toggle_track_arm(midi_track, view.project_generation, false);
            assert!(view.device_belongs_to_armed_track(instrument_id));
            assert!(!view.automation_record_enabled());
            view.toggle_automation_record();
            assert!(view.automation_record_enabled());

            let revision = view.state.as_ref().unwrap().revision;
            let origin = hex_session::device_gesture::PluginParameterOrigin {
                context: hex_engine::AudioSourceContext {
                    project_generation: view.project_generation,
                    editor_revision: revision,
                },
                device: instrument_id,
                parameter: 7,
                page_first: 0,
                metadata_revision: 1,
                initial: hex_session::device_gesture::PluginParameterValue::new(0.25).unwrap(),
            };
            // While stopped, automation record does not start a recording take.
            let mut stopped_client = hex_session::device_gesture::GestureClient::default();
            let stopped_key = view
                .native_automation_recorder
                .begin_plugin_for_mode(
                    &mut stopped_client,
                    origin,
                    Some([0x2a; 16]),
                    false,
                    false,
                    true,
                )
                .unwrap();
            assert!(!view.owns_vst3_recording(stopped_key));

            // While playing with automation record ON and track armed, dragging any VST3
            // parameter automatically starts recording without per-parameter pre-arming.
            let mut playing_client = hex_session::device_gesture::GestureClient::default();
            let playing_key = view
                .native_automation_recorder
                .begin_plugin_for_mode(
                    &mut playing_client,
                    origin,
                    Some([0x2a; 16]),
                    true,
                    true,
                    true,
                )
                .unwrap();
            assert!(view.owns_vst3_recording(playing_key));
            assert_eq!(
                playing_client.next_request(),
                Some(hex_session::device_gesture::GestureRequest::BeginPlugin {
                    key: playing_key,
                    origin,
                    recording: true,
                })
            );
        });
    }

    #[gpui::test]
    fn midi_preparation_failure_clears_record_mode_and_preserves_live_midi_monitoring(
        cx: &mut TestAppContext,
    ) {
        let (project, audio_track, midi_track, _) = hybrid_project();
        let (_, editor) =
            super::super::rendered_test_fixture::editor_window(cx, project, Arc::default());
        editor.update(cx, |view, _| {
            // Select a different track than the armed MIDI track to also verify
            // receive/controller target routing agrees with live_midi_target_track.
            view.selected_track = Some(audio_track);
            view.toggle_track_arm(midi_track, view.project_generation, false);
            view.set_test_audition_port();
            let state = Arc::clone(view.state.as_ref().unwrap());
            let instrument = state
                .project
                .track(midi_track)
                .unwrap()
                .instrument()
                .unwrap()
                .id();
            assert_eq!(
                view.controller_target(),
                Some((view.project_generation, midi_track, instrument))
            );

            // Simulate PrepareComputerKeyboard in flight for MIDI recording.
            view.midi_editor.recorder.set_test_preparing();
            view.computer_keyboard.request_id = 42;
            view.computer_keyboard.target =
                Some((view.project_generation, state.revision, midi_track));
            view.computer_keyboard.input = Some(Arc::new(
                hex_engine::computer_keyboard::ComputerKeyboardInput::default(),
            ));
            assert!(view.normal_record_active());
            assert!(view.midi_editor.recorder.blocks_edits());

            // Deliver a preparation failure (e.g. VST3 monitoring does not support recording).
            let service = hex_session::service::Service::new(48_000, 32, 8_000_000).unwrap();
            let deadline = crate::test_wait::hang_deadline();
            let mut event = loop {
                if let Ok(event) = service.try_event() {
                    break event;
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            };
            event.state = state;
            event.computer_keyboard_complete = Some(42);
            event.error = Some("vst3 monitoring does not support recording".into());
            view.receive(event);

            assert!(
                !view.normal_record_active(),
                "failed preparation must not trap hex in record mode"
            );
            assert!(!view.midi_editor.recorder.blocks_edits());
            assert!(
                !view.computer_keyboard.hardware_retry_blocked,
                "failed recording prep must not permanently block live hardware MIDI"
            );
            assert!(!view.computer_keyboard.suspended);
            assert!(
                view.error
                    .as_deref()
                    .is_some_and(|err| err.contains("vst3 monitoring does not support recording"))
            );
        });
    }
}
