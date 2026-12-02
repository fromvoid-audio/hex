//! Ableton Live-style retrospective Capture MIDI state, nonblocking live ingress,
//! and canonical command execution in `hex-ui`.
//!
//! Hardware MIDI (`controller_input/monitoring.rs`) and computer MIDI keyboard
//! (`computer_keyboard.rs`) feed a bounded non-blocking `SyncSender` (`4096`
//! events) using a shared monotonic nanosecond clock and atomic transport
//! snapshot publication. Nothing here touches audio callbacks or blocks CoreMIDI.
use super::{EditorMode, EditorView};
use hex_project::{Command, TrackId};
use hex_session::{
    capture_midi::{
        CaptureMidiBuffer, CaptureMidiEvent, CaptureMidiEventKind, CaptureMidiPlan, CaptureTarget,
        CaptureTransportClock, MAX_CAPTURE_EVENTS, build_capture_midi,
    },
    service::Request,
};
use std::{
    sync::{
        Arc, RwLock,
        atomic::{
            AtomicBool, AtomicUsize,
            Ordering::{AcqRel, Acquire, Relaxed, Release},
        },
        mpsc::{self, Receiver, SyncSender},
    },
    time::Instant,
};

const MAX_DRAIN_PER_TICK: usize = 512;
const MAX_INTERPOLATION_NS: u64 = 250_000_000;

#[derive(Clone, Copy, Default)]
struct CaptureContext {
    generation: u64,
    track: Option<TrackId>,
    playing: bool,
    anchor_frame: u64,
    anchor_ns: u64,
    sample_rate: u32,
    recording_midi: bool,
}

/// The UI publishes to the inactive slot. A producer only tries a read
/// lock, never waits for the UI, and releases it before enqueueing.
pub(super) struct CaptureMidiIngress {
    epoch: Instant,
    tx: SyncSender<CaptureMidiEvent>,
    has_pending: AtomicBool,
    incomplete: AtomicBool,
    current: AtomicUsize,
    snapshots: [RwLock<CaptureContext>; 2],
}

impl CaptureMidiIngress {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn for_test_track(track: TrackId) -> (Arc<Self>, Receiver<CaptureMidiEvent>) {
        let (input, rx) = Self::new();
        input.update_snapshot(1, Some(track), false, 0, 48_000, false);
        (input, rx)
    }

    fn new() -> (Arc<Self>, Receiver<CaptureMidiEvent>) {
        let (tx, rx) = mpsc::sync_channel(MAX_CAPTURE_EVENTS);
        let ingress = Arc::new(Self {
            epoch: Instant::now(),
            tx,
            has_pending: AtomicBool::new(false),
            incomplete: AtomicBool::new(false),
            current: AtomicUsize::new(0),
            snapshots: Default::default(),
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
        let next = 1 - self.current.load(Relaxed);
        *self.snapshots[next]
            .write()
            .unwrap_or_else(|e| e.into_inner()) = CaptureContext {
            generation,
            track,
            playing,
            anchor_frame: arrangement_frame,
            anchor_ns: self.now_ns(),
            sample_rate: sample_rate.max(1),
            recording_midi,
        };
        self.current.store(next, Release);
    }

    fn snapshot(&self) -> Option<CaptureContext> {
        // Retry if the UI cycled through both slots while we were preempted.
        for _ in 0..2 {
            let index = self.current.load(Acquire);
            if let Ok(context) = self.snapshots[index].try_read()
                && index == self.current.load(Acquire)
            {
                return Some(*context);
            }
        }
        None
    }

    pub(super) fn push_live_event(&self, kind: CaptureMidiEventKind) {
        let Some(context) = self.snapshot() else {
            self.incomplete.store(true, Release);
            self.has_pending.store(true, Release);
            return;
        };
        let CaptureContext {
            generation,
            track: Some(track),
            recording_midi: false,
            playing,
            anchor_frame,
            anchor_ns,
            sample_rate,
        } = context
        else {
            return;
        };
        let now_ns = self.now_ns();
        let arrangement_frame = if playing {
            let delta_ns = now_ns.saturating_sub(anchor_ns).min(MAX_INTERPOLATION_NS);
            let delta_frames =
                (u128::from(delta_ns) * u128::from(sample_rate) / 1_000_000_000) as u64;
            anchor_frame.saturating_add(delta_frames)
        } else {
            anchor_frame
        };
        let event = CaptureMidiEvent {
            generation,
            track,
            timestamp_ns: now_ns,
            transport: CaptureTransportClock {
                playing,
                arrangement_frame,
                sample_rate,
            },
            kind,
        };
        self.enqueue(event);
    }

    fn enqueue(&self, event: CaptureMidiEvent) {
        if self.tx.try_send(event).is_err() {
            self.incomplete.store(true, Release);
        }
        self.has_pending.store(true, Release);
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
    rx: Receiver<CaptureMidiEvent>,
    buffer: super::capture_history::CaptureHistory<CaptureMidiBuffer>,
    pending: Option<(u64, TrackId, u64, String)>,
    keyboard_notes: Vec<(u8, TrackId)>,
    planning: bool,
    stopped_during_planning: bool,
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
            buffer: super::capture_history::CaptureHistory::new(
                CaptureMidiBuffer::has_capturable_notes,
            ),
            pending: None,
            keyboard_notes: Vec::new(),
            planning: false,
            stopped_during_planning: false,
            pending_auto_play: false,
            last_has_capturable: false,
        }
    }

    pub(super) fn ingress(&self) -> Arc<CaptureMidiIngress> {
        Arc::clone(&self.ingress)
    }

    pub(super) fn reset(&mut self) {
        self.keyboard_notes.clear();
        self.planning = false;
        self.buffer.clear();
        self.ingress.incomplete.store(false, Release);
        self.ingress.has_pending.store(false, Release);
        for _ in self.rx.try_iter().take(MAX_CAPTURE_EVENTS) {}
        self.pending = None;
        self.pending_auto_play = false;
        self.last_has_capturable = false;
    }

    /// Stop cancels playback intent, not the pending clip transaction.
    pub(super) fn stop_auto_play(&mut self) {
        self.stopped_during_planning = self.planning;
        self.pending_auto_play = false;
    }

    pub(super) fn cancel_pending(&mut self) {
        self.pending = None;
        self.pending_auto_play = false;
    }

    pub(super) fn needs_poll(&self) -> bool {
        self.ingress.has_pending.load(Acquire) || self.pending.is_some() || self.pending_auto_play
    }

    fn drain_ingress(&mut self, generation: u64, limit: usize) -> Result<bool, &'static str> {
        self.ingress.has_pending.swap(false, AcqRel);
        let mut count = 0;
        for event in self.rx.try_iter().take(limit) {
            if event.generation == generation {
                self.buffer.push(event);
            }
            count += 1;
        }
        if count == limit {
            self.ingress.has_pending.store(true, Release);
        }
        if self.ingress.incomplete.swap(false, AcqRel) {
            // A lost release or sustain change makes note pairing unreliable.
            self.buffer.clear();
            for _ in self.rx.try_iter().take(MAX_CAPTURE_EVENTS) {}
            return Err(
                "midi capture missed input · incomplete history cleared · play the phrase again",
            );
        }
        Ok(count != 0)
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

    pub(super) fn capture_key_down(&mut self, pitch: u8, velocity: u8) {
        self.sync_capture_midi_snapshot();
        let Some(CaptureContext {
            track: Some(track),
            recording_midi: false,
            ..
        }) = self.capture_midi.ingress.snapshot()
        else {
            return;
        };
        self.capture_key_up(pitch);
        self.capture_midi.keyboard_notes.push((pitch, track));
        self.capture_midi
            .ingress
            .push_live_event(CaptureMidiEventKind::NoteOn {
                channel: 0,
                pitch,
                velocity,
            });
    }

    pub(super) fn capture_key_up(&mut self, pitch: u8) {
        let Some(index) = self
            .capture_midi
            .keyboard_notes
            .iter()
            .position(|&(p, _)| p == pitch)
        else {
            return;
        };
        let (_, track) = self.capture_midi.keyboard_notes.swap_remove(index);
        // A target change or recording start must not redirect or suppress
        // the release of a note already admitted to recent history.
        self.capture_midi.ingress.enqueue(CaptureMidiEvent {
            generation: self.project_generation,
            track,
            timestamp_ns: self.capture_midi.ingress.now_ns(),
            transport: self.current_capture_transport(),
            kind: CaptureMidiEventKind::NoteOff { channel: 0, pitch },
        });
    }

    pub(super) fn release_capture_keys(&mut self) {
        while let Some(&(pitch, _)) = self.capture_midi.keyboard_notes.last() {
            self.capture_key_up(pitch);
        }
    }

    pub(super) fn has_capturable_midi(&self) -> bool {
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        self.capture_midi
            .buffer
            .available(self.project_generation, &state.project)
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
        let mut changed = match self
            .capture_midi
            .drain_ingress(self.project_generation, MAX_DRAIN_PER_TICK)
        {
            Ok(changed) => changed,
            Err(reason) => {
                self.error = Some(reason.into());
                true
            }
        };

        let audio_settled = self.audio.is_none()
            || (self.audio_pub.pending_playback.is_none()
                && self.audio_pub.playback_candidates.is_empty());
        if self.capture_midi.pending_auto_play
            && self.capture_midi.pending.is_none()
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

    pub(super) fn acknowledge_midi_capture(&mut self) {
        if let Some((generation, track, through, status)) = self.capture_midi.pending.take() {
            self.capture_midi
                .buffer
                .consume_track(generation, track, through);
            self.status = status;
        }
    }

    pub(super) fn recording_blocks_capture(&self) -> bool {
        self.gain_recorder.blocks_edits()
            || self.native_automation_recorder.busy()
            || self.audio_recorder.blocks_edits()
            || self.midi_editor.recorder.blocks_edits()
    }

    pub(super) fn capture_midi(&mut self, cx: &mut gpui::Context<Self>) {
        self.sync_capture_midi_snapshot();
        if let Err(reason) = self
            .capture_midi
            .drain_ingress(self.project_generation, MAX_CAPTURE_EVENTS)
        {
            self.error = Some(reason.into());
            return;
        }
        if self.recording_blocks_capture() {
            self.error = Some("finish active recording before capturing midi".into());
            return;
        }
        if self.edit_pending() || self.capture_midi.planning || self.capture_midi.pending.is_some()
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

        self.capture_midi.stopped_during_planning = false;
        let through = phrase.latest_event_ns;
        if phrase.notes.len() > 512 {
            let generation = self.project_generation;
            let revision = state.revision;
            let project = state.project.clone();
            self.capture_midi.planning = true;
            self.status = "preparing midi capture".into();
            cx.spawn(async move |this, cx| {
                let plan = cx
                    .background_executor()
                    .spawn(async move { build_capture_midi(&project, &phrase, target) })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.project_generation != generation {
                        return;
                    }
                    view.capture_midi.planning = false;
                    if view.edit_pending()
                        || view.recording_blocks_capture()
                        || view.state.as_ref().is_none_or(|s| s.revision != revision)
                    {
                        view.error =
                            Some("project changed during midi capture · retry capture".into());
                    } else {
                        view.submit_midi_capture(plan, target_track, through);
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let plan = build_capture_midi(&state.project, &phrase, target);
        self.submit_midi_capture(plan, target_track, through);
    }

    fn submit_midi_capture(
        &mut self,
        plan: Result<CaptureMidiPlan, &'static str>,
        track: TrackId,
        through: u64,
    ) {
        let plan = match plan {
            Ok(plan) => plan,
            Err(reason) => {
                self.error = Some(reason.into());
                return;
            }
        };

        let (commands, session_notes, auto_play, status) = match plan {
            CaptureMidiPlan::Arrangement {
                commands,
                start_playback,
                detected_tempo_bpm,
                note_count,
                bar_count,
                ..
            } => (
                commands,
                None,
                start_playback,
                format_capture_status(note_count, bar_count, detected_tempo_bpm),
            ),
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
                let mut commands = Vec::new();
                if let Some(cmd) = tempo_command {
                    commands.push(*cmd);
                }
                commands.push(Command::CreateSessionMidiClip {
                    track,
                    scene,
                    name: "captured midi".into(),
                    source_length,
                });
                (
                    commands,
                    Some(notes),
                    false,
                    format_capture_status(note_count, bar_count, detected_tempo_bpm),
                )
            }
        };
        if !self.enqueue(Request::Edit(Command::RetrospectiveCapture {
            commands,
            session_notes,
        })) {
            return;
        }
        self.capture_midi.pending = Some((self.project_generation, track, through, status));
        self.capture_midi.pending_auto_play =
            auto_play && !self.capture_midi.stopped_during_planning;
        self.status = "capturing midi".into();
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

    #[test]
    fn capture_context_is_coherent_during_concurrent_publication() {
        let (input, _rx) = CaptureMidiIngress::new();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for generation in 1..10_000 {
                    input.update_snapshot(generation, None, true, generation * 64, 48000, false);
                }
            });
            for _ in 0..10_000 {
                if let Some(context) = input.snapshot() {
                    assert_eq!(context.anchor_frame, context.generation * 64);
                }
            }
        });
        assert_eq!(input.snapshot().unwrap().generation, 9999);
    }

    #[test]
    fn overflow_rejects_partial_notes_and_a_full_drain_keeps_the_release() {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48000).unwrap(), 2).unwrap();
        let hex_project::Created::Track(track) = editor
            .execute(Command::AddTrack {
                name: "keys".into(),
            })
            .unwrap()
        else {
            panic!("track")
        };
        let mut state = CaptureMidiState::new();
        let input = state.ingress();
        input.update_snapshot(4, Some(track), false, 0, 48000, false);
        let on = CaptureMidiEventKind::NoteOn {
            channel: 0,
            pitch: 60,
            velocity: 99,
        };
        let off = CaptureMidiEventKind::NoteOff {
            channel: 0,
            pitch: 60,
        };
        for _ in 0..MAX_CAPTURE_EVENTS {
            input.push_live_event(on);
        }
        input.push_live_event(off);
        assert!(state.drain_ingress(4, MAX_DRAIN_PER_TICK).is_err());
        assert!(state.rx.try_recv().is_err());
        input.push_live_event(on);
        for _ in 0..MAX_DRAIN_PER_TICK {
            input.push_live_event(CaptureMidiEventKind::Sustain {
                channel: 0,
                down: false,
            });
        }
        input.push_live_event(off);
        assert!(state.drain_ingress(4, MAX_DRAIN_PER_TICK).unwrap());
        assert!(state.needs_poll());
        assert!(state.drain_ingress(4, MAX_CAPTURE_EVENTS).unwrap());
        let now = input.now_ns() + 1_000_000_000;
        let phrase = state
            .buffer
            .extract_latest_phrase(
                4,
                track,
                now,
                CaptureTransportClock {
                    playing: false,
                    arrangement_frame: 0,
                    sample_rate: 48000,
                },
            )
            .unwrap();
        assert_eq!(phrase.notes.len(), 1);
        assert!(phrase.notes[0].end_ns < now);
    }

    #[gpui::test]
    fn focus_loss_closes_only_the_original_computer_key(cx: &mut TestAppContext) {
        let (mut visual, editor, _env, track) = live_instrument_window(cx, None);
        editor.update(&mut visual, |view, _| {
            view.selected_track = Some(track);
            view.capture_key_down(60, 100);
            view.capture_midi
                .ingress
                .push_live_event(CaptureMidiEventKind::NoteOn {
                    channel: 1,
                    pitch: 64,
                    velocity: 100,
                });
            view.selected_track = None;
            view.release_computer_keyboard_on_deactivate();
            view.capture_key_up(60);
            view.tick_capture_midi();
            let future = view.capture_midi.ingress.now_ns() + 1_000_000_000;
            let phrase = view
                .capture_midi
                .buffer
                .extract_latest_phrase(
                    view.project_generation,
                    track,
                    future,
                    view.current_capture_transport(),
                )
                .unwrap();
            assert_eq!(phrase.notes.len(), 2);
            assert!(phrase.notes[0].end_ns < future);
            assert_eq!(phrase.notes[1].end_ns, future);
            view.selected_track = Some(track);
            view.capture_key_down(62, 100);
            view.capture_midi.reset();
            view.release_capture_keys();
            assert!(!view.capture_midi.needs_poll());
        });
    }

    #[gpui::test]
    fn stop_overrides_deferred_play_without_discarding_the_capture(cx: &mut TestAppContext) {
        for count in [1, 513] {
            let (mut visual, editor, _env, track) = live_instrument_window(cx, None);
            editor.update(&mut visual, |view, cx| {
                view.selected_track = Some(track);
                for i in 0..count {
                    view.capture_midi.buffer.push(CaptureMidiEvent {
                        generation: view.project_generation,
                        track,
                        timestamp_ns: i * 125_000_000,
                        transport: CaptureTransportClock {
                            playing: false,
                            arrangement_frame: 0,
                            sample_rate: 48_000,
                        },
                        kind: CaptureMidiEventKind::NoteOn {
                            channel: 0,
                            pitch: 60,
                            velocity: 100,
                        },
                    });
                }
                view.capture_midi(cx);
                assert!(view.capture_midi.planning || view.capture_midi.pending_auto_play);
                view.stop();
            });
            visual.run_until_parked();
            for _ in 0..4 {
                pump(&editor, &mut visual);
            }
            editor.read_with(&visual, |view, _| {
                assert!(!view.capture_midi.pending_auto_play);
                assert!(!view.has_capturable_midi());
                assert_ne!(
                    view.test_probes.last_transport_command,
                    Some(hex_engine::PlaybackCommand::PlayFrom(0))
                );
                let clips = view
                    .state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .midi_clips();
                assert_eq!(clips.len(), 1);
                assert_eq!(clips[0].notes().len(), count as usize);
            });
        }
    }

    #[gpui::test]
    fn dense_capture_retries_after_concurrent_edit(cx: &mut TestAppContext) {
        let (mut visual, editor, _env, track) = live_instrument_window(cx, None);
        editor.update(&mut visual, |view, cx| {
            view.selected_track = Some(track);
            for i in 0..600 {
                view.capture_midi.buffer.push(CaptureMidiEvent {
                    generation: view.project_generation,
                    track,
                    timestamp_ns: i * 125_000_000,
                    transport: CaptureTransportClock {
                        playing: false,
                        arrangement_frame: 0,
                        sample_rate: 48_000,
                    },
                    kind: CaptureMidiEventKind::NoteOn {
                        channel: 0,
                        pitch: 60,
                        velocity: 100,
                    },
                });
            }
            view.capture_midi(cx);
            assert!(view.capture_midi.planning);
            assert!(view.enqueue(Request::Edit(Command::ToggleMute(track))));
        });
        visual.run_until_parked();
        pump(&editor, &mut visual);
        editor.update(&mut visual, |view, cx| {
            assert!(!view.capture_midi.planning);
            assert!(view.has_capturable_midi());
            assert!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .midi_clips()
                    .is_empty()
            );
            view.capture_midi(cx);
        });
        visual.run_until_parked();
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert!(!view.has_capturable_midi());
            let clips = view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .midi_clips();
            assert_eq!(clips.len(), 1);
            assert_eq!(clips[0].notes().len(), 600);
        });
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
            view.capture_key_down(64, 100);
            view.capture_key_up(64);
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
            view.capture_midi(cx);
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
            view.capture_midi(cx);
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
