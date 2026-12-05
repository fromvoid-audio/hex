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
        CaptureTransportClock, MAX_CAPTURE_EVENTS, MAX_INTERPOLATION_NS, build_capture_midi,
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
const MAX_INLINE_NOTES: usize = 512;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct CaptureContext {
    generation: u64,
    track: Option<TrackId>,
    playing: bool,
    anchor_frame: u64,
    anchor_ns: u64,
    sample_rate: u32,
    recording_midi: bool,
    loop_region: Option<hex_project::LoopRegion>,
}

impl CaptureContext {
    fn new(
        generation: u64,
        track: Option<TrackId>,
        transport: CaptureTransportClock,
        recording_midi: bool,
        loop_region: Option<hex_project::LoopRegion>,
    ) -> Self {
        CaptureContext {
            generation,
            track,
            playing: transport.playing,
            anchor_frame: transport.arrangement_frame,
            anchor_ns: 0,
            sample_rate: transport.sample_rate.max(1),
            loop_region,
            recording_midi,
        }
    }
    fn frame_at(&self, now_ns: u64) -> u64 {
        if !self.playing {
            return self.anchor_frame;
        }
        let elapsed = now_ns
            .saturating_sub(self.anchor_ns)
            .min(MAX_INTERPOLATION_NS);
        let frames = (u128::from(elapsed) * u128::from(self.sample_rate) / 1_000_000_000) as u64;
        // Playback advances linearly if the user sought to or past the loop end.
        if let Some(region) = self.loop_region
            && region.enabled()
            && self.anchor_frame < region.end()
        {
            let remaining = region.end() - self.anchor_frame;
            if frames >= remaining {
                return region.start() + (frames - remaining) % (region.end() - region.start());
            }
        }
        self.anchor_frame.saturating_add(frames)
    }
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
    #[cfg(test)]
    pub(super) fn for_test_track(track: TrackId) -> (Arc<Self>, Receiver<CaptureMidiEvent>) {
        let (input, rx) = Self::new();
        input.publish(CaptureContext::new(
            1,
            Some(track),
            CaptureTransportClock {
                playing: false,
                arrangement_frame: 0,
                sample_rate: 48_000,
            },
            false,
            None,
        ));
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

    fn publish(&self, mut context: CaptureContext) -> CaptureContext {
        let next = 1 - self.current.load(Relaxed);
        if context.playing {
            context.anchor_ns = self.now_ns();
        }
        *self.snapshots[next]
            .write()
            .unwrap_or_else(|e| e.into_inner()) = context;
        self.current.store(next, Release);
        context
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

    #[cfg(all(test, feature = "ui-test-support"))]
    fn push_live_event(&self, kind: CaptureMidiEventKind) {
        let Some(context) = self.snapshot() else {
            self.report_loss();
            return;
        };
        self.push_in_context(kind, context);
    }

    fn push_in_context(&self, kind: CaptureMidiEventKind, context: CaptureContext) {
        let CaptureContext {
            generation,
            track: Some(track),
            recording_midi: false,
            playing,
            sample_rate,
            ..
        } = context
        else {
            return;
        };
        let now_ns = self.now_ns();
        let arrangement_frame = context.frame_at(now_ns);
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

    fn report_loss(&self) {
        self.incomplete.store(true, Release);
        self.has_pending.store(true, Release);
    }

    #[cfg(test)]
    pub(super) fn missed_input(&self) -> bool {
        self.incomplete.load(Acquire)
    }

    fn enqueue(&self, event: CaptureMidiEvent) {
        if self.tx.try_send(event).is_err() {
            self.report_loss();
            return;
        }
        self.has_pending.store(true, Release);
    }
}

mod hardware;
pub(super) use hardware::HardwareCapture;

pub(super) struct CaptureMidiState {
    ingress: Arc<CaptureMidiIngress>,
    rx: Receiver<CaptureMidiEvent>,
    buffer: super::capture_history::CaptureHistory<CaptureMidiBuffer>,
    published: Option<(
        CaptureContext,
        Option<hex_audio::prepared::TransportObservation>,
    )>,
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
            published: None,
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
        self.published = None;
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

    fn publish_context(
        &mut self,
        context: CaptureContext,
        observation: Option<hex_audio::prepared::TransportObservation>,
    ) -> CaptureContext {
        if let Some((prior, clock)) = self.published {
            // Re-anchoring one callback twice sends interpolated MIDI time
            // backwards. Repeated arrangement positions on another loop pass
            // are distinct observations. Legacy playback still refreshes.
            let same_clock = !context.playing || (observation.is_some() && observation == clock);
            if same_clock
                && prior
                    == (CaptureContext {
                        anchor_ns: prior.anchor_ns,
                        ..context
                    })
            {
                return prior;
            }
        }
        let anchored = self.ingress.publish(context);
        self.published = Some((anchored, observation));
        anchored
    }

    pub(super) fn needs_poll(&self) -> bool {
        self.ingress.has_pending.load(Acquire) || self.pending.is_some() || self.pending_auto_play
    }

    fn drain_ingress(&mut self, generation: u64, limit: usize) -> Result<bool, &'static str> {
        if limit == MAX_DRAIN_PER_TICK && !self.ingress.has_pending.load(Acquire) {
            return Ok(false);
        }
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
    fn sync_capture_midi_snapshot(&mut self) -> CaptureContext {
        let state = self.state.as_ref();
        let target_track = state.and_then(|s| self.live_midi_target_track(&s.project));
        let (transport, observation) = self.capture_transport_snapshot();
        let recording_midi = self.midi_editor.recorder.blocks_edits();
        let context = CaptureContext::new(
            self.project_generation,
            target_track,
            transport,
            recording_midi,
            match observation.and_then(|clock| clock.loop_state) {
                Some(state) => state
                    .active_region
                    .and_then(|(start, end)| hex_project::LoopRegion::new(start, end, true).ok()),
                None => self
                    .audio_pub
                    .audible_playback
                    .as_ref()
                    .filter(|audible| audible.project_generation == self.project_generation)
                    .and_then(|audible| audible.state.project.loop_region()),
            },
        );
        self.recording
            .capture_midi
            .publish_context(context, observation)
    }

    pub(super) fn capture_key_down(&mut self, pitch: u8, velocity: u8) {
        let context = self.sync_capture_midi_snapshot();
        let Some(track) = context.track.filter(|_| !context.recording_midi) else {
            return;
        };
        self.release_capture_pitch(pitch, context);
        self.recording
            .capture_midi
            .keyboard_notes
            .push((pitch, track));
        self.recording.capture_midi.ingress.push_in_context(
            CaptureMidiEventKind::ComputerKey { pitch, velocity },
            context,
        );
    }

    pub(super) fn capture_key_up(&mut self, pitch: u8) {
        if self.recording.capture_midi.keyboard_notes.is_empty() {
            return;
        }
        let context = self.sync_capture_midi_snapshot();
        self.release_capture_pitch(pitch, context);
    }

    fn release_capture_pitch(&mut self, pitch: u8, context: CaptureContext) {
        let Some(index) = self
            .recording
            .capture_midi
            .keyboard_notes
            .iter()
            .position(|&(p, _)| p == pitch)
        else {
            return;
        };
        let (_, track) = self
            .recording
            .capture_midi
            .keyboard_notes
            .swap_remove(index);
        // Release uses the onset's owner even if a different track is armed
        // or recording began. Both edges use the same interpolated clock.
        self.recording.capture_midi.ingress.push_in_context(
            CaptureMidiEventKind::ComputerKey { pitch, velocity: 0 },
            CaptureContext {
                track: Some(track),
                recording_midi: false,
                ..context
            },
        );
    }

    pub(super) fn release_capture_keys(&mut self) {
        if self.recording.capture_midi.keyboard_notes.is_empty() {
            return;
        }
        let context = self.sync_capture_midi_snapshot();
        while let Some(&(pitch, _)) = self.recording.capture_midi.keyboard_notes.last() {
            self.release_capture_pitch(pitch, context);
        }
    }

    pub(super) fn has_capturable_midi(&self) -> bool {
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        self.recording
            .capture_midi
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
            .recording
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
        if self.recording.capture_midi.pending_auto_play
            && self.recording.capture_midi.pending.is_none()
            && !self.edit_pending()
            && audio_settled
        {
            self.recording.capture_midi.pending_auto_play = false;
            let already_playing = self.audio_status().is_some_and(|s| s.playing.load(Acquire));
            if !already_playing {
                self.toggle_play_with_clip_cursor(Some(0));
            }
            changed = true;
        }

        let has_now = self.has_capturable_midi();
        if has_now != self.recording.capture_midi.last_has_capturable {
            self.recording.capture_midi.last_has_capturable = has_now;
            changed = true;
        }
        changed
    }

    pub(super) fn acknowledge_midi_capture(&mut self) {
        if let Some((generation, track, through, status)) =
            self.recording.capture_midi.pending.take()
        {
            self.recording
                .capture_midi
                .buffer
                .consume_track(generation, track, through);
            self.status = status;
        }
    }

    pub(super) fn recording_blocks_capture(&self) -> bool {
        self.recording.gain.blocks_edits()
            || self.recording.native_automation.busy()
            || self.recording.audio.blocks_edits()
            || self.midi_editor.recorder.blocks_edits()
    }

    pub(super) fn capture_midi(&mut self, cx: &mut gpui::Context<Self>) {
        self.sync_capture_midi_snapshot();
        if let Err(reason) = self
            .recording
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
        if self.edit_pending()
            || self.recording.capture_midi.planning
            || self.recording.capture_midi.pending.is_some()
        {
            self.error = Some("wait for pending edits before capturing midi".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let preferred_track = self.live_midi_target_track(&state.project);
        let Some(target_track) = self.recording.capture_midi.buffer.target_track(
            self.project_generation,
            preferred_track,
            &state.project,
        ) else {
            self.status = "no recently played midi notes to capture".into();
            return;
        };
        let now_ns = self.recording.capture_midi.ingress.now_ns();
        let now_transport = self.current_capture_transport();
        let Some(phrase) = self.recording.capture_midi.buffer.extract_latest_phrase(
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

        self.recording.capture_midi.stopped_during_planning = false;
        let through = phrase.latest_event_ns;
        // Flattening an overdub may project far more existing notes than
        // the incoming phrase. Bound inline work without expanding loops.
        let mut count = phrase.notes.len();
        let dense_overdub = matches!(target, CaptureTarget::Arrangement { overdub: true, .. })
            && state.project.track(target_track).is_some_and(|track| {
                track.midi_clips().len() > MAX_INLINE_NOTES
                    || track.midi_clips().iter().any(|clip| {
                        count = count.saturating_add(clip.notes().len());
                        count > MAX_INLINE_NOTES || clip.first_repeat_boundary().is_some()
                    })
            });
        if phrase.notes.len() > MAX_INLINE_NOTES || dense_overdub {
            let generation = self.project_generation;
            let revision = state.revision;
            let project = state.project.clone();
            self.recording.capture_midi.planning = true;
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
                    view.recording.capture_midi.planning = false;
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
                commands.push(Command::from(
                    hex_project::ClipCommand::CreateSessionMidiClip {
                        track,
                        scene,
                        name: "captured midi".into(),
                        source_length,
                    },
                ));
                (
                    commands,
                    Some(notes),
                    false,
                    format_capture_status(note_count, bar_count, detected_tempo_bpm),
                )
            }
        };
        if !self.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::RetrospectiveCapture {
                commands,
                session_notes,
            },
        ))) {
            return;
        }
        self.recording.capture_midi.pending =
            Some((self.project_generation, track, through, status));
        self.recording.capture_midi.pending_auto_play =
            auto_play && !self.recording.capture_midi.stopped_during_planning;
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
mod tests;
