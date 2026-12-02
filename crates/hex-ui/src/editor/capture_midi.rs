//! Ableton Live-style retrospective Capture MIDI state, lock-free live ingress,
//! and canonical command execution in `hex-ui`.
//!
//! Hardware MIDI (`controller_input/monitoring.rs`) and computer MIDI keyboard
//! (`computer_keyboard.rs`) feed a bounded non-blocking `SyncSender` (`4096`
//! events) using a shared monotonic nanosecond clock and atomic transport
//! snapshot. Nothing here touches audio callbacks or blocks CoreMIDI.
use super::{EditorMode, EditorView};
use hex_project::{Command, SceneId, TrackId};
use hex_session::{
    capture_midi::{
        CaptureMidiBuffer, CaptureMidiEvent, CaptureMidiEventKind, CaptureMidiPlan, CaptureTarget,
        CaptureTransportClock, CapturedNoteBatch, MAX_CAPTURE_EVENTS, build_capture_midi,
    },
    service::Request,
};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{
            AtomicBool, AtomicU32, AtomicU64,
            Ordering::{AcqRel, Acquire, Relaxed, Release},
        },
        mpsc::{self, Receiver, SyncSender},
    },
    time::Instant,
};

const MAX_DRAIN_PER_TICK: usize = 512;
const MAX_INTERPOLATION_NS: u64 = 250_000_000;

/// Raw wire event queued from CoreMIDI or computer keyboard before resolving
/// `TrackId` against the canonical `Project` on the UI thread.
struct QueuedCaptureEvent {
    generation: u64,
    raw_track_id: u64,
    timestamp_ns: u64,
    transport: CaptureTransportClock,
    kind: CaptureMidiEventKind,
}

/// Lock-free, bounded ingress handle shared with hardware MIDI monitoring
/// callbacks and computer-keyboard input. Never blocks or waits on locks.
pub(super) struct CaptureMidiIngress {
    epoch: Instant,
    tx: SyncSender<QueuedCaptureEvent>,
    has_pending: AtomicBool,
    generation: AtomicU64,
    track_id: AtomicU64,
    playing: AtomicBool,
    anchor_frame: AtomicU64,
    anchor_ns: AtomicU64,
    sample_rate: AtomicU32,
    recording_midi: AtomicBool,
}

impl CaptureMidiIngress {
    fn new() -> (Arc<Self>, Receiver<QueuedCaptureEvent>) {
        let (tx, rx) = mpsc::sync_channel(MAX_CAPTURE_EVENTS);
        let ingress = Arc::new(Self {
            epoch: Instant::now(),
            tx,
            has_pending: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            track_id: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            anchor_frame: AtomicU64::new(0),
            anchor_ns: AtomicU64::new(0),
            sample_rate: AtomicU32::new(48_000),
            recording_midi: AtomicBool::new(false),
        });
        (ingress, rx)
    }

    pub(super) fn now_ns(&self) -> u64 {
        self.epoch.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
    }

    #[allow(clippy::too_many_arguments)]
    fn update_snapshot(
        &self,
        generation: u64,
        track: Option<TrackId>,
        playing: bool,
        arrangement_frame: u64,
        sample_rate: u32,
        recording_midi: bool,
    ) {
        let now = self.now_ns();
        self.generation.store(generation, Relaxed);
        self.track_id
            .store(track.map_or(0, TrackId::value), Relaxed);
        self.sample_rate.store(sample_rate.max(1), Relaxed);
        self.anchor_frame.store(arrangement_frame, Relaxed);
        self.anchor_ns.store(now, Relaxed);
        self.recording_midi.store(recording_midi, Relaxed);
        self.playing.store(playing, Release);
    }

    /// Push one live MIDI event from any thread (CoreMIDI or UI) without
    /// blocking. Silently skips events while active MIDI recording is capturing
    /// a take or when no valid target instrument track is resolved.
    pub(super) fn push_live_event(&self, kind: CaptureMidiEventKind) {
        if self.recording_midi.load(Acquire) {
            return;
        }
        let raw_track_id = self.track_id.load(Relaxed);
        if raw_track_id == 0 {
            return;
        }
        let now_ns = self.now_ns();
        let playing = self.playing.load(Acquire);
        let sample_rate = self.sample_rate.load(Relaxed).max(1);
        let anchor_frame = self.anchor_frame.load(Relaxed);
        let anchor_ns = self.anchor_ns.load(Relaxed);
        let arrangement_frame = if playing {
            let delta_ns = now_ns.saturating_sub(anchor_ns).min(MAX_INTERPOLATION_NS);
            let delta_frames =
                (u128::from(delta_ns) * u128::from(sample_rate) / 1_000_000_000) as u64;
            anchor_frame.saturating_add(delta_frames)
        } else {
            anchor_frame
        };
        let event = QueuedCaptureEvent {
            generation: self.generation.load(Relaxed),
            raw_track_id,
            timestamp_ns: now_ns,
            transport: CaptureTransportClock {
                playing,
                arrangement_frame,
                sample_rate,
            },
            kind,
        };
        if self.tx.try_send(event).is_ok() {
            self.has_pending.store(true, Release);
        }
    }

    /// Map a decoded hardware MIDI wire event into a Capture MIDI event.
    pub(super) fn push_hardware_note_event(&self, event: hex_midi::NoteEvent) {
        let kind = match event {
            hex_midi::NoteEvent::On {
                channel,
                pitch,
                velocity,
            } => CaptureMidiEventKind::NoteOn {
                channel,
                pitch,
                velocity,
            },
            hex_midi::NoteEvent::Off { channel, pitch, .. } => {
                CaptureMidiEventKind::NoteOff { channel, pitch }
            }
            hex_midi::NoteEvent::ControlChange {
                channel,
                cc: 64,
                value,
            } => CaptureMidiEventKind::Sustain {
                channel,
                down: value >= 64,
            },
            hex_midi::NoteEvent::PolyPressure {
                channel,
                pitch,
                value,
            } => CaptureMidiEventKind::PolyPressure {
                channel,
                pitch,
                value,
            },
            hex_midi::NoteEvent::NotePitchBend {
                channel,
                pitch,
                cents,
            } => CaptureMidiEventKind::NotePitchBend {
                channel,
                pitch,
                cents,
            },
            hex_midi::NoteEvent::NoteTimbre {
                channel,
                pitch,
                value,
            } => CaptureMidiEventKind::NoteTimbre {
                channel,
                pitch,
                value,
            },
            hex_midi::NoteEvent::AllNotesOff => CaptureMidiEventKind::AllNotesOff,
            hex_midi::NoteEvent::ControlChange { .. } | hex_midi::NoteEvent::InputLost(_) => {
                return;
            }
        };
        self.push_live_event(kind);
    }
}

pub(super) struct CaptureMidiState {
    ingress: Arc<CaptureMidiIngress>,
    rx: Receiver<QueuedCaptureEvent>,
    buffer: CaptureMidiBuffer,
    pending_commands: VecDeque<Command>,
    pending_session_notes: Option<(TrackId, SceneId, CapturedNoteBatch)>,
    pending_auto_play: bool,
    last_has_capturable: bool,
}

impl Default for CaptureMidiState {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureMidiState {
    pub(super) fn new() -> Self {
        let (ingress, rx) = CaptureMidiIngress::new();
        Self {
            ingress,
            rx,
            buffer: CaptureMidiBuffer::new(),
            pending_commands: VecDeque::new(),
            pending_session_notes: None,
            pending_auto_play: false,
            last_has_capturable: false,
        }
    }

    pub(super) fn ingress(&self) -> Arc<CaptureMidiIngress> {
        Arc::clone(&self.ingress)
    }

    pub(super) fn reset(&mut self) {
        self.buffer.clear();
        while self.rx.try_recv().is_ok() {}
        self.ingress.has_pending.store(false, Release);
        self.pending_commands.clear();
        self.pending_session_notes = None;
        self.pending_auto_play = false;
        self.last_has_capturable = false;
    }

    pub(super) fn cancel_pending(&mut self) {
        self.pending_commands.clear();
        self.pending_session_notes = None;
        self.pending_auto_play = false;
    }

    pub(super) fn needs_poll(&self) -> bool {
        self.ingress.has_pending.load(Acquire)
            || !self.pending_commands.is_empty()
            || self.pending_session_notes.is_some()
            || self.pending_auto_play
    }

    fn drain_ingress(&mut self, project: Option<&hex_project::Project>) -> bool {
        let _ = self.ingress.has_pending.swap(false, AcqRel);
        let mut drained = false;
        for _ in 0..MAX_DRAIN_PER_TICK {
            match self.rx.try_recv() {
                Ok(queued) => {
                    if let Some(track) = project.and_then(|p| {
                        p.tracks()
                            .iter()
                            .find(|t| t.id().value() == queued.raw_track_id)
                            .map(|t| t.id())
                    }) {
                        self.buffer.push(CaptureMidiEvent {
                            generation: queued.generation,
                            track,
                            timestamp_ns: queued.timestamp_ns,
                            transport: queued.transport,
                            kind: queued.kind,
                        });
                        drained = true;
                    }
                }
                Err(_) => break,
            }
        }
        drained
    }
}

impl EditorView {
    fn current_capture_transport(&self) -> CaptureTransportClock {
        let sample_rate = self
            .state
            .as_ref()
            .map_or(48_000, |s| s.project.sample_rate());
        let (playing, arrangement_frame) = self
            .audio_status()
            .map(|status| (status.playing.load(Acquire), status.position.load(Acquire)))
            .unwrap_or_else(|| (false, self.playback_start_frame()));
        CaptureTransportClock {
            playing,
            arrangement_frame,
            sample_rate,
        }
    }

    pub(super) fn sync_capture_midi_snapshot(&self) {
        let state = self.state.as_ref();
        let target_track = state.and_then(|s| self.live_midi_target_track(&s.project));
        let transport = self.current_capture_transport();
        let recording_midi = self.midi_editor.recorder.blocks_edits();
        self.capture_midi.ingress.update_snapshot(
            self.project_generation,
            target_track,
            transport.playing,
            transport.arrangement_frame,
            transport.sample_rate,
            recording_midi,
        );
    }

    pub(super) fn record_capture_midi_event(&self, kind: CaptureMidiEventKind) {
        self.sync_capture_midi_snapshot();
        self.capture_midi.ingress.push_live_event(kind);
    }

    pub(super) fn has_capturable_midi(&self) -> bool {
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        self.capture_midi
            .buffer
            .has_capturable_notes(self.project_generation, &state.project)
    }

    pub(super) fn capture_midi_label(&self) -> &'static str {
        if self.has_capturable_midi() {
            "capture midi · option+cmd+c"
        } else {
            "capture midi · play notes to capture · option+cmd+c"
        }
    }

    pub(super) fn tick_capture_midi(&mut self) -> bool {
        self.sync_capture_midi_snapshot();
        let project = self.state.as_ref().map(|s| Arc::clone(&s.project));
        let mut changed = self.capture_midi.drain_ingress(project.as_deref());
        changed |= self.pump_capture_midi_queue();

        let audio_settled = self.audio.is_none()
            || (self.audio_pub.pending_playback.is_none()
                && self.audio_pub.playback_candidates.is_empty());
        if self.capture_midi.pending_auto_play
            && self.capture_midi.pending_commands.is_empty()
            && self.capture_midi.pending_session_notes.is_none()
            && !self.edit_pending()
            && audio_settled
        {
            self.capture_midi.pending_auto_play = false;
            let already_playing = self.audio_status().is_some_and(|s| s.playing.load(Acquire));
            if !already_playing {
                self.toggle_play_with_clip_cursor(Some(0));
            }
            changed = true;
        }

        let has_now = self.has_capturable_midi();
        if has_now != self.capture_midi.last_has_capturable {
            self.capture_midi.last_has_capturable = has_now;
            changed = true;
        }
        changed
    }

    fn pump_capture_midi_queue(&mut self) -> bool {
        if self.edit_pending() {
            return false;
        }
        let Some(command) = self.capture_midi.pending_commands.pop_front() else {
            return false;
        };
        if !self.enqueue(Request::Edit(command)) {
            self.capture_midi.cancel_pending();
            return false;
        }
        true
    }

    pub(super) fn observe_capture_midi_session_clip(
        &mut self,
        track: TrackId,
        scene: SceneId,
        clip: hex_project::ClipId,
    ) {
        let matches = self
            .capture_midi
            .pending_session_notes
            .as_ref()
            .is_some_and(|(t, s, _)| *t == track && *s == scene);
        if !matches {
            return;
        }
        let Some((_, _, batch)) = self.capture_midi.pending_session_notes.take() else {
            return;
        };
        let command = match batch {
            CapturedNoteBatch::Plain(notes) => Command::AddMidiNotes { clip, notes },
            CapturedNoteBatch::Expressive(notes) => {
                Command::AddMidiNotesWithExpression { clip, notes }
            }
        };
        self.capture_midi.pending_commands.push_front(command);
        self.pump_capture_midi_queue();
    }

    pub(super) fn capture_midi(&mut self) {
        self.sync_capture_midi_snapshot();
        let project = self.state.as_ref().map(|s| Arc::clone(&s.project));
        self.capture_midi.drain_ingress(project.as_deref());
        if self.midi_editor.recorder.blocks_edits()
            || self.audio_recorder.blocks_edits()
            || self.gain_recorder.blocks_edits()
        {
            self.error = Some("finish active recording before capturing midi".into());
            return;
        }
        if self.edit_pending()
            || !self.capture_midi.pending_commands.is_empty()
            || self.capture_midi.pending_session_notes.is_some()
        {
            self.error = Some("wait for pending edits before capturing midi".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let preferred_track = self.live_midi_target_track(&state.project);
        let Some(target_track) = self.capture_midi.buffer.target_track(
            self.project_generation,
            preferred_track,
            &state.project,
        ) else {
            self.status = "no recently played midi notes to capture".into();
            return;
        };
        let now_ns = self.capture_midi.ingress.now_ns();
        let now_transport = self.current_capture_transport();
        let Some(phrase) = self.capture_midi.buffer.extract_latest_phrase(
            self.project_generation,
            target_track,
            now_ns,
            now_transport,
        ) else {
            self.status = "no recently played midi notes to capture".into();
            return;
        };

        let target = if self.mode == EditorMode::Session {
            let Some(scene) = self
                .session_grid
                .selected_scene
                .or_else(|| state.project.scenes().first().map(|s| s.id()))
            else {
                self.error = Some("create a console scene before capturing midi".into());
                return;
            };
            CaptureTarget::Session { scene }
        } else {
            CaptureTarget::Arrangement {
                cursor_frame: self.playback_start_frame(),
                overdub: self.midi_overdub_enabled(),
            }
        };

        let plan = match build_capture_midi(&state.project, &phrase, target) {
            Ok(plan) => plan,
            Err(reason) => {
                self.error = Some(reason.into());
                return;
            }
        };

        self.capture_midi.buffer.consume_track(
            self.project_generation,
            phrase.track,
            phrase.latest_event_ns,
        );
        self.capture_midi.last_has_capturable = self.has_capturable_midi();
        self.error = None;

        match plan {
            CaptureMidiPlan::Arrangement {
                commands,
                detected_tempo_bpm,
                start_playback,
                note_count,
                bar_count,
                ..
            } => {
                self.capture_midi.pending_commands.extend(commands);
                self.capture_midi.pending_auto_play = start_playback;
                self.status = format_capture_status(note_count, bar_count, detected_tempo_bpm);
                self.pump_capture_midi_queue();
            }
            CaptureMidiPlan::Session {
                track,
                scene,
                tempo_command,
                source_length,
                notes,
                detected_tempo_bpm,
                note_count,
                bar_count,
            } => {
                if let Some(cmd) = tempo_command {
                    self.capture_midi.pending_commands.push_back(*cmd);
                }
                self.capture_midi
                    .pending_commands
                    .push_back(Command::CreateSessionMidiClip {
                        track,
                        scene,
                        name: "captured midi".into(),
                        source_length,
                    });
                self.capture_midi.pending_session_notes = Some((track, scene, notes));
                self.capture_midi.pending_auto_play = false;
                self.status = format_capture_status(note_count, bar_count, detected_tempo_bpm);
                self.pump_capture_midi_queue();
            }
        }
        self.wake_poll();
    }
}

fn format_capture_status(
    note_count: usize,
    bar_count: u64,
    detected_tempo_bpm: Option<f64>,
) -> String {
    let note_word = if note_count == 1 { "note" } else { "notes" };
    let bar_word = if bar_count == 1 { "bar" } else { "bars" };
    match detected_tempo_bpm {
        Some(bpm) => {
            format!("captured {note_count} {note_word} · {bar_count} {bar_word} · {bpm:.1} bpm")
        }
        None => format!("captured {note_count} {note_word} · {bar_count} {bar_word}"),
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::super::midi_canvas::creation_tests::pump;
    use super::super::test_environment::Environment;
    use super::*;
    use gpui::{AppContext, Modifiers, TestAppContext, VisualTestContext};
    use hex_project::{BeatTime, MidiNoteInsert};
    use hex_session::service::Service;

    fn next_service_event(service: &Service) -> hex_session::service::Event {
        let until = crate::test_wait::hang_deadline();
        loop {
            if let Ok(event) = service.try_event() {
                assert!(event.error.is_none(), "{:?}", event.error);
                return event;
            }
            assert!(
                std::time::Instant::now() < until,
                "capture_midi test service event hang guard expired"
            );
            std::thread::yield_now();
        }
    }

    fn live_instrument_window(
        cx: &mut TestAppContext,
        initial_clip: Option<Vec<MidiNoteInsert>>,
    ) -> (
        VisualTestContext,
        gpui::Entity<EditorView>,
        Arc<Environment>,
        TrackId,
    ) {
        cx.update(super::super::bind_editor_keys);
        let environment = Environment::new().unwrap();
        let service = Service::new(48_000, 32, 8_000_000).unwrap();
        let _ = next_service_event(&service);
        service
            .submit(Request::Edit(Command::AddMidiTrack {
                name: "keys".into(),
            }))
            .unwrap();
        let ev = next_service_event(&service);
        let track = ev.state.project.tracks()[0].id();
        service
            .submit(Request::Edit(Command::InsertInstrument {
                track,
                state: hex_project::default_instrument_state().unwrap(),
            }))
            .unwrap();
        let mut ev = next_service_event(&service);
        if let Some(notes) = initial_clip {
            service
                .submit(Request::Edit(Command::PlaceMidiClipWithNotes {
                    track,
                    start: BeatTime::ZERO,
                    length: BeatTime::from_quarters(4).unwrap(),
                    notes,
                }))
                .unwrap();
            ev = next_service_event(&service);
        }
        let handle = *cx.add_window(|_, _| gpui::Empty);
        let editor = cx
            .update_window(handle, |_, window, cx| {
                window.activate_window();
                let editor = window.replace_root(cx, |window, cx| {
                    EditorView::new_for_test_with_environment(
                        window,
                        cx,
                        service,
                        Arc::clone(&environment),
                    )
                });
                editor.update(cx, |v, cx| {
                    v.receive(ev);
                    v.selected_track = Some(track);
                    cx.notify();
                });
                editor
            })
            .unwrap();
        let visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        (visual, editor, environment, track)
    }

    #[gpui::test]
    fn stopped_empty_project_capture_detects_tempo_creates_loop_and_starts_playback(
        cx: &mut TestAppContext,
    ) {
        let (mut visual, editor, _env, track) = live_instrument_window(cx, None);

        assert!(visual.debug_bounds("capture-midi-toggle").is_some());

        editor.update(&mut visual, |view, _| {
            view.selected_track = Some(track);
            assert!(!view.has_capturable_midi());
            let generation = view.project_generation;
            // Play 8 quarter notes at 100 BPM (600 ms apart) while stopped.
            for beat in 0..8_u64 {
                let start_ns = (beat * 600 + 100) * 1_000_000;
                let end_ns = start_ns + 350 * 1_000_000;
                view.capture_midi.buffer.push(CaptureMidiEvent {
                    generation,
                    track,
                    timestamp_ns: start_ns,
                    transport: CaptureTransportClock {
                        playing: false,
                        arrangement_frame: 0,
                        sample_rate: 48_000,
                    },
                    kind: CaptureMidiEventKind::NoteOn {
                        channel: 0,
                        pitch: 60 + (beat % 4) as u8,
                        velocity: 100,
                    },
                });
                view.capture_midi.buffer.push(CaptureMidiEvent {
                    generation,
                    track,
                    timestamp_ns: end_ns,
                    transport: CaptureTransportClock {
                        playing: false,
                        arrangement_frame: 0,
                        sample_rate: 48_000,
                    },
                    kind: CaptureMidiEventKind::NoteOff {
                        channel: 0,
                        pitch: 60 + (beat % 4) as u8,
                    },
                });
            }
            assert!(view.has_capturable_midi());
        });

        let capture_btn = visual.debug_bounds("capture-midi-toggle").unwrap().center();
        visual.simulate_click(capture_btn, Modifiers::default());
        for _ in 0..6 {
            pump(&editor, &mut visual);
            editor.update(&mut visual, |view, cx| {
                view.tick(cx);
            });
            visual.run_until_parked();
        }

        editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let bpm = state
                .project
                .tempo_map()
                .tempo_at(BeatTime::ZERO)
                .micro_bpm() as f64
                / 1_000_000.0;
            assert!(
                (bpm - 100.0).abs() <= 1.5,
                "expected ~100 BPM detected tempo, got {bpm}"
            );
            let clips = state.project.track(track).unwrap().midi_clips();
            assert_eq!(clips.len(), 1);
            assert_eq!(clips[0].notes().len(), 8);
            let loop_region = state
                .project
                .loop_region()
                .expect("empty capture should enable loop region");
            assert!(loop_region.enabled());
            assert_eq!(loop_region.start(), 0);
            assert!(
                !view.has_capturable_midi(),
                "captured phrase should be marked consumed"
            );
            assert_eq!(
                view.test_probes.last_transport_command,
                Some(hex_engine::PlaybackCommand::PlayFrom(0)),
                "empty stopped capture should start playback from bar 1"
            );
        });
    }

    #[gpui::test]
    fn playing_capture_merges_with_overdub_on_and_computer_keyboard_feeds_ingress(
        cx: &mut TestAppContext,
    ) {
        let (mut visual, editor, _env, track) = live_instrument_window(
            cx,
            Some(vec![MidiNoteInsert {
                active: true,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(1).unwrap(),
                pitch: 60,
                channel: 0,
                velocity: 90,
            }]),
        );

        editor.update(&mut visual, |view, cx| {
            view.selected_track = Some(track);
            view.toggle_midi_overdub();
            assert!(view.midi_overdub_enabled());

            // Computer keyboard note press/release feeds the retrospective buffer.
            view.computer_keyboard.enabled = true;
            view.record_capture_midi_event(CaptureMidiEventKind::NoteOn {
                channel: 0,
                pitch: 64,
                velocity: 100,
            });
            view.record_capture_midi_event(CaptureMidiEventKind::NoteOff {
                channel: 0,
                pitch: 64,
            });
            assert!(view.tick_capture_midi());
            assert!(view.has_capturable_midi());

            // Clear and test playing timeline-aligned capture over existing clip.
            view.capture_midi.reset();
            let generation = view.project_generation;
            let beat1_frame = view
                .state
                .as_ref()
                .unwrap()
                .project
                .tempo_map()
                .beat_to_frame(BeatTime::from_quarters(1).unwrap())
                .unwrap();
            let beat2_frame = view
                .state
                .as_ref()
                .unwrap()
                .project
                .tempo_map()
                .beat_to_frame(BeatTime::from_quarters(2).unwrap())
                .unwrap();
            view.capture_midi.buffer.push(CaptureMidiEvent {
                generation,
                track,
                timestamp_ns: 1_000_000_000,
                transport: CaptureTransportClock {
                    playing: true,
                    arrangement_frame: beat1_frame,
                    sample_rate: 48_000,
                },
                kind: CaptureMidiEventKind::NoteOn {
                    channel: 0,
                    pitch: 67,
                    velocity: 105,
                },
            });
            view.capture_midi.buffer.push(CaptureMidiEvent {
                generation,
                track,
                timestamp_ns: 1_500_000_000,
                transport: CaptureTransportClock {
                    playing: true,
                    arrangement_frame: beat2_frame,
                    sample_rate: 48_000,
                },
                kind: CaptureMidiEventKind::NoteOff {
                    channel: 0,
                    pitch: 67,
                },
            });
            view.capture_midi();
            cx.notify();
        });

        for _ in 0..4 {
            pump(&editor, &mut visual);
            editor.update(&mut visual, |view, cx| {
                view.tick(cx);
            });
            visual.run_until_parked();
        }

        editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let clips = state.project.track(track).unwrap().midi_clips();
            assert_eq!(clips.len(), 1);
            let pitches: Vec<u8> = clips[0].notes().iter().map(|n| n.pitch()).collect();
            assert!(
                pitches.contains(&60) && pitches.contains(&67),
                "overdub playing capture must merge existing (60) and captured (67) notes, got {pitches:?}"
            );
        });

        // With overdub OFF, playing capture replaces the covered clip range.
        editor.update(&mut visual, |view, cx| {
            view.toggle_midi_overdub();
            assert!(!view.midi_overdub_enabled());
            let generation = view.project_generation;
            let beat1_frame = view
                .state
                .as_ref()
                .unwrap()
                .project
                .tempo_map()
                .beat_to_frame(BeatTime::from_quarters(1).unwrap())
                .unwrap();
            let beat2_frame = view
                .state
                .as_ref()
                .unwrap()
                .project
                .tempo_map()
                .beat_to_frame(BeatTime::from_quarters(2).unwrap())
                .unwrap();
            view.capture_midi.buffer.push(CaptureMidiEvent {
                generation,
                track,
                timestamp_ns: 2_000_000_000,
                transport: CaptureTransportClock {
                    playing: true,
                    arrangement_frame: beat1_frame,
                    sample_rate: 48_000,
                },
                kind: CaptureMidiEventKind::NoteOn {
                    channel: 0,
                    pitch: 72,
                    velocity: 110,
                },
            });
            view.capture_midi.buffer.push(CaptureMidiEvent {
                generation,
                track,
                timestamp_ns: 2_500_000_000,
                transport: CaptureTransportClock {
                    playing: true,
                    arrangement_frame: beat2_frame,
                    sample_rate: 48_000,
                },
                kind: CaptureMidiEventKind::NoteOff {
                    channel: 0,
                    pitch: 72,
                },
            });
            view.capture_midi();
            cx.notify();
        });
        for _ in 0..4 {
            pump(&editor, &mut visual);
            editor.update(&mut visual, |view, cx| {
                view.tick(cx);
            });
            visual.run_until_parked();
        }
        editor.update(&mut visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let clips = state.project.track(track).unwrap().midi_clips();
            assert_eq!(clips.len(), 1);
            let pitches: Vec<u8> = clips[0].notes().iter().map(|n| n.pitch()).collect();
            assert_eq!(pitches, vec![72], "overdub off must replace existing clip");

            // Project replacement resets the retrospective buffer and pending state.
            view.capture_midi.buffer.push(CaptureMidiEvent {
                generation: view.project_generation,
                track,
                timestamp_ns: 3_000_000_000,
                transport: CaptureTransportClock {
                    playing: false,
                    arrangement_frame: 0,
                    sample_rate: 48_000,
                },
                kind: CaptureMidiEventKind::NoteOn {
                    channel: 0,
                    pitch: 62,
                    velocity: 100,
                },
            });
            assert!(view.has_capturable_midi());
            view.capture_midi.reset();
            assert!(!view.has_capturable_midi());
        });
    }
}
