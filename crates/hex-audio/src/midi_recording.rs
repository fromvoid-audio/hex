//! Bounded MIDI recording commands and receipts for confirmed direct output.
//!
//! The engine supplies accepted note transitions from one completed render.
//! Only the native output owner may confirm them after conversion into its sink.
//! Receipt note positions account for the admitted graph's fixed Main latency;
//! Arm and terminal clocks remain raw so control can validate continuity. Control
//! retains take construction/history. Neither endpoint owns a project,
//! graph, input worker or native device. Ordinary receipt pressure interrupts a
//! take explicitly; independent terminal capacity keeps Stop effective.
//! There is one pending Arm, 1024 ordered note or loop receipts and two critical receipts
//! (Armed plus terminal). One callback consumes at most one Arm and the engine
//! bounds a delivered batch to 576 transitions. A take admits at most 16384 On
//! events. Console control additionally drains to a bounded 32,768-event
//! backlog. Control must consume the terminal before admission can be reused.
use hex_engine::midi_capture::{
    AcceptedMidiNote, MidiCaptureBinding, MidiCaptureClock, MidiCaptureEvent, MidiCaptureRender,
    MidiCaptureRoute, MidiCaptureTimeline,
};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::{
    Arc,
    atomic::{
        AtomicU64,
        Ordering::{AcqRel, Acquire, Release},
    },
};

mod inbox;
pub use inbox::MidiBacklog;

const EVENT_CAPACITY: usize = 1024;
const TERMINAL_CAPACITY: usize = 2; // one Armed plus one Finished/Aborted per take
/// Maximum number of onsets buffered and replayed for a Console take.
pub const MAX_TAKE_NOTES: u64 = hex_engine::midi_capture::replay::MAX_GATES as u64;
const FINISH: u64 = 1;
const CANCEL: u64 = 2;
const MAX_TAKE_ID: u64 = u64::MAX >> 2;

/// Audio-source correlation is checked against the actual installed callback
/// owner; a copied target alone grants no admission or delivery authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub capture: MidiCaptureBinding,
    pub project_generation: u64,
    pub canonical_revision: u64,
    pub audio_revision: u64,
    pub output_identity: u64,
    pub transport_epoch: u64,
}
impl Target {
    fn valid(self) -> bool {
        (1..=MAX_TAKE_ID).contains(&self.capture.take_id)
            && self.canonical_revision != 0
            && self.audio_revision != 0
            && self.output_identity != 0
            && self.transport_epoch != 0
            && hex_lattice_contract::is_supported_device_sample_rate(self.capture.sample_rate)
            && self.capture.first_frame < self.capture.end_frame
            && self
                .capture
                .loop_region
                .is_none_or(|(start, end)| start < end)
            && (self.capture.route == MidiCaptureRoute::Arrangement
                || self.capture.loop_region.is_none())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbortReason {
    SourceChanged,
    TransportChanged,
    InputChanged,
    OutputFailed,
    ReceiptPressure,
    TakeFull,
    InvalidClock,
    Cancelled,
    Capacity,
    RenderFailed,
    RouteChanged,
    UnsupportedOutput,
    /// The engine could not start the take at the current playback position.
    ArmRefused,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Receipt {
    Armed {
        target: Target,
        clock: MidiCaptureClock,
        /// Main graph latency, frozen for this source-bound take.
        latency_frames: u32,
    },
    /// Applied before the notes of this delivered block, even if it is silent.
    LoopChanged {
        target: Target,
        clock: MidiCaptureClock,
        region: Option<(u64, u64)>,
    },
    Note {
        target: Target,
        note: AcceptedMidiNote,
        content_frame: u64,
    },
    /// None means Stop preceded the first delivered recording quantum. No note
    /// receipts then exist, so control may finish the empty take without an edit.
    Finished {
        target: Target,
        clock: Option<MidiCaptureClock>,
    },
    Aborted {
        target: Target,
        reason: AbortReason,
        last_delivered: Option<MidiCaptureClock>,
    },
}
impl Receipt {
    pub fn target(self) -> Target {
        match self {
            Self::Armed { target, .. }
            | Self::LoopChanged { target, .. }
            | Self::Note { target, .. }
            | Self::Finished { target, .. }
            | Self::Aborted { target, .. } => target,
        }
    }
}

#[derive(Clone, Copy)]
struct Arm {
    target: Target,
    punch: Option<u64>,
    interface: bool,
}

pub struct Control {
    commands: Producer<Arm>,
    events: inbox::Inbox,
    terminals: Consumer<Receipt>,
    finish_intent: Arc<AtomicU64>,
    target: Option<Target>,
    last_take: u64,
    armed_seen: bool,
    status: Option<Arc<crate::prepared::Status>>,
}
#[derive(Clone, Copy)]
pub(crate) struct OverdubEnd {
    pub frame: u64,
    pub audio_revision: u64,
}
pub(crate) struct Callback {
    overdub_end: Option<OverdubEnd>,
    commands: Consumer<Arm>,
    arrangement_punch: Option<u64>,
    events: Producer<Receipt>,
    terminals: Producer<Receipt>,
    finish_intent: Arc<AtomicU64>,
    target: Option<Target>,
    /// Canonical and audio revision of the graph that now holds the take. The
    /// target keeps the revisions it was armed on, as its receipts name them.
    source: Option<(u64, u64)>,
    staged: Option<(MidiCaptureClock, usize, u32)>,
    latency_frames: Option<u32>,
    last_delivered: Option<MidiCaptureClock>,
    timeline: Option<MidiCaptureTimeline>,
    note_ons: u64,
    pub(crate) receipt_fault: bool,
    pub(crate) scene_end: Option<u64>,
}
pub(crate) fn constructor_storage_quote() -> Option<usize> {
    use crate::native_callback_owner::ChannelStorage;
    ChannelStorage::ring_bytes::<Arm>(1)?
        .checked_add(ChannelStorage::ring_bytes::<Receipt>(EVENT_CAPACITY)?)?
        .checked_add(ChannelStorage::ring_bytes::<Receipt>(TERMINAL_CAPACITY)?)?
        .checked_add(std::mem::size_of::<AtomicU64>())
}
pub(crate) fn channel() -> (Control, Callback) {
    let (commands, incoming) = RingBuffer::new(1);
    let (events, outgoing) = RingBuffer::new(EVENT_CAPACITY);
    let (terminals, returned) = RingBuffer::new(TERMINAL_CAPACITY);
    let finish_intent = Arc::new(AtomicU64::new(0));
    (
        Control {
            commands,
            events: inbox::Inbox::new(outgoing),
            terminals: returned,
            finish_intent: Arc::clone(&finish_intent),
            target: None,
            last_take: 0,
            armed_seen: false,
            status: None,
        },
        Callback {
            commands: incoming,
            arrangement_punch: None,
            events,
            terminals,
            finish_intent,
            target: None,
            source: None,
            staged: None,
            latency_frames: None,
            last_delivered: None,
            timeline: None,
            note_ons: 0,
            overdub_end: None,
            receipt_fault: false,
            scene_end: None,
        },
    )
}
impl Control {
    pub(crate) fn bind_status(&mut self, status: Arc<crate::prepared::Status>) {
        self.status = Some(status);
    }
    pub fn backlog(&self) -> MidiBacklog {
        self.events.backlog()
    }
    pub fn target(&self) -> Option<Target> {
        self.target
    }
    pub fn begin(&mut self, target: Target) -> Result<(), &'static str> {
        self.begin_at(target, None)
    }
    pub(crate) fn begin_at(
        &mut self,
        target: Target,
        punch: Option<u64>,
    ) -> Result<(), &'static str> {
        self.begin_recording(target, punch, false)
    }

    pub(crate) fn begin_recording(
        &mut self,
        target: Target,
        punch: Option<u64>,
        interface: bool,
    ) -> Result<(), &'static str> {
        if (punch.is_some() || interface) && target.capture.route != MidiCaptureRoute::Arrangement {
            return Err("a rolling punch requires an arrangement target");
        }
        if self.target.is_some() {
            return Err("finish the current midi take first");
        }
        if !target.valid() || target.capture.take_id <= self.last_take {
            return Err("midi recording target is invalid or stale");
        }
        let console = !matches!(target.capture.route, MidiCaptureRoute::Arrangement);
        if console {
            self.events.prepare()?;
        }
        if let Some(status) = &self.status {
            status.reserve_midi_begin()?;
        }
        self.finish_intent.store(0, Release);
        if self
            .commands
            .push(Arm {
                target,
                punch,
                interface,
            })
            .is_err()
        {
            if let Some(status) = &self.status {
                status.midi_end();
            }
            return Err("midi recording arm is still pending");
        }
        self.events.begin(console);
        self.last_take = target.capture.take_id;
        self.armed_seen = false;
        self.target = Some(target);
        Ok(())
    }
    /// Out-of-band and take scoped. Called BEFORE input/output revocation by
    /// priority Stop, including when ordinary command/receipt queues are full.
    /// Call Cancel first for a known input interruption. A normal Stop finishes
    /// the confirmed prefix; it cannot infer whether input cancellation was
    /// caused by its own revocation or occurred earlier on a different producer.
    pub fn finish(&self) {
        if let Some(target) = self.target {
            let cancelled = (target.capture.take_id << 2) | CANCEL;
            let finished = (target.capture.take_id << 2) | FINISH;
            let _ = self.finish_intent.fetch_update(AcqRel, Acquire, |current| {
                (current != cancelled).then_some(finished)
            });
        }
    }
    pub fn cancel(&self) {
        if let Some(target) = self.target {
            self.finish_intent
                .store((target.capture.take_id << 2) | CANCEL, Release);
        }
    }
    pub fn try_receipt(&mut self) -> Option<Receipt> {
        // Before Armed, do not inspect the event ring: the producer can publish
        // between reads of the two independent queues. A refused/unstarted take
        // has only its terminal. Once Armed is seen, drain the event prefix.
        let receipt = if !self.armed_seen {
            let receipt = self.terminals.pop().ok()?;
            self.armed_seen = matches!(receipt, Receipt::Armed { .. });
            receipt
        } else if let Some(event) = self.events.pop() {
            event
        } else {
            // Acquire the terminal, then RECHECK events. Its release follows all
            // event pushes, including those racing the earlier empty-ring read.
            self.terminals.peek().ok()?;
            self.events.pop().or_else(|| self.terminals.pop().ok())?
        };
        if matches!(receipt, Receipt::Finished { .. } | Receipt::Aborted { .. })
            && Some(receipt.target()) == self.target
        {
            self.events.set_recording(false);
            self.target = None;
            if let Some(status) = &self.status {
                status.midi_end();
            }
        }
        Some(receipt)
    }
}
impl Callback {
    pub(crate) fn constructor_channel_storage(
        &self,
    ) -> Option<crate::native_callback_owner::ChannelStorage> {
        use crate::native_callback_owner::ChannelStorage;
        ChannelStorage::ring(self.commands.buffer())?
            .plus(ChannelStorage::ring(self.events.buffer())?)?
            .plus(ChannelStorage::ring(self.terminals.buffer())?)?
            .plus(ChannelStorage::paired_payload(self.finish_intent.as_ref()))?
            // The prepared factory binds exactly one additional Status handle
            // in Control; its payload/group is already owned by the output root.
            .plus(ChannelStorage {
                data_bytes: 0,
                shared_groups: 0,
                shared_handles: 1,
            })
    }
    pub(crate) fn target(&self) -> Option<Target> {
        self.target
    }
    /// Peek before consuming. A cancelled request must still be reaped even
    /// if its partner could not open or was withdrawn during preparation.
    pub(crate) fn pending_arm(&mut self) -> Option<(u64, bool)> {
        let arm = self.commands.peek().ok()?;
        let id = arm.target.capture.take_id;
        let finishing = self.finish_intent.load(Acquire) >> 2 == id;
        Some((id, arm.interface && !finishing))
    }
    pub(crate) fn next_arm(&mut self) -> Option<Target> {
        let Arm { target, punch, .. } = self.commands.pop().ok()?;
        self.arrangement_punch = punch;
        Some(target)
    }
    /// Monitor ordered input through the count. The original clip bounds
    /// stay on the target and are enforced when confirming delivered events.
    pub(crate) fn render_binding(&self, target: Target) -> MidiCaptureBinding {
        let mut binding = target.capture;
        if self.arrangement_punch.is_some() {
            binding.first_frame = 0;
        }
        binding
    }
    pub(crate) fn accept(&mut self, target: Target) {
        self.target = Some(target);
        self.scene_end = None;
        self.overdub_end = None;
        self.source = Some((target.canonical_revision, target.audio_revision));
        self.staged = None;
        self.latency_frames = None;
        self.last_delivered = None;
        self.timeline = None;
        self.note_ons = 0;
    }
    pub(crate) fn source(&self) -> Option<(u64, u64)> {
        self.source
    }
    /// The installed graph took over the capture of the running take.
    pub(crate) fn carried_to(&mut self, canonical_revision: u64, audio_revision: u64) {
        if self.target.is_some() {
            self.source = Some((canonical_revision, audio_revision));
        }
    }
    pub(crate) fn requested_finish(&self) -> Option<bool> {
        let target = self.target?;
        let word = self.finish_intent.load(Acquire);
        (word >> 2 == target.capture.take_id)
            .then_some(word & 3 == CANCEL)
            .filter(|_| word & 3 != 0)
    }
    pub(crate) fn has_staged(&self) -> bool {
        self.staged.is_some()
    }
    pub(crate) fn stage(
        &mut self,
        clock: MidiCaptureClock,
        frames: usize,
        latency_frames: u32,
    ) -> bool {
        if self.latency_frames.is_some_and(|old| old != latency_frames) {
            return false;
        }
        self.latency_frames = Some(latency_frames);
        self.staged = Some((clock, frames, latency_frames));
        true
    }
    pub(crate) fn overdub_end(&self) -> Option<OverdubEnd> {
        self.overdub_end
    }
    fn delivered_overdub_end(&self, receipt: Receipt) -> Option<OverdubEnd> {
        let Receipt::Finished {
            target,
            clock: Some(clock),
        } = receipt
        else {
            return None;
        };
        if self.receipt_fault
            || !matches!(target.capture.route, MidiCaptureRoute::SessionMidi { .. })
        {
            return None;
        }
        let first = target.capture.first_frame;
        let (frame, _) = self.timeline?.audible_at(
            clock.performance_frame,
            u64::from(self.latency_frames?),
            first,
        )?;
        Some(OverdubEnd {
            frame: frame.clamp(first, target.capture.end_frame),
            audio_revision: self.source?.1,
        })
    }
    fn terminal(&mut self, receipt: Receipt) {
        if self.terminals.push(receipt).is_err() {
            self.receipt_fault = true;
        }
        self.scene_end = match receipt {
            Receipt::Finished {
                clock: Some(clock), ..
            } if !self.receipt_fault => Some(clock.performance_frame),
            _ => None,
        };
        self.overdub_end = self.delivered_overdub_end(receipt);
        self.target = None;
        self.staged = None;
    }
    pub(crate) fn abort(&mut self, reason: AbortReason) {
        if let Some(target) = self.target {
            self.terminal(Receipt::Aborted {
                target,
                reason,
                last_delivered: self.last_delivered,
            });
        }
    }
    /// Normal Stop uses the cached delivered boundary, never reset playback
    /// position. A queued Arm also receives its reserved empty terminal.
    pub(crate) fn finish(&mut self) {
        if self.requested_finish() == Some(true) {
            self.abort(AbortReason::Cancelled);
            return;
        }
        if let Some(target) = self.target {
            self.terminal(Receipt::Finished {
                target,
                clock: self.last_delivered,
            });
        }
    }
    /// The quantum delivered silence while playback stood still.
    pub(crate) fn held(&mut self) {
        self.staged = None;
    }
    /// Confirm only ordinary direct-copy output. Delayed/plugin transport has
    /// a separate delivery contract and is refused by this initial recorder.
    #[cfg(test)]
    pub(crate) fn delivered(&mut self, render: MidiCaptureRender<'_>) {
        self.deliver_window(render, None, None, None);
    }

    pub(crate) fn deliver_window(
        &mut self,
        render: MidiCaptureRender<'_>,
        punch: Option<u64>,
        boundary: Option<u64>,
        mut replay: Option<&mut hex_engine::midi_capture::replay::Replay>,
    ) {
        let Some(target) = self.target else {
            return;
        };
        let Some((clock, frames, latency_frames)) = self.staged.take() else {
            self.abort(AbortReason::InvalidClock);
            return;
        };
        let region = render.binding.loop_region;
        // The engine can change the active arrangement loop at a quantum
        // boundary. The original source, route, take and input stay pinned.
        let expected = MidiCaptureBinding {
            loop_region: region,
            ..self.render_binding(target)
        };
        if render.binding != expected
            || (region.is_some() && !matches!(expected.route, MidiCaptureRoute::Arrangement))
            || render.clock != clock
            || self.last_delivered.is_some_and(|end| end != clock)
            || render.frames == 0
            || render.frames > frames
            || render.events.len() > hex_engine::midi_capture::MAX_ACCEPTED_MIDI_NOTES_PER_RENDER
        {
            self.abort(AbortReason::InvalidClock);
            return;
        }
        let Some(frame_count) = u64::try_from(render.frames).ok() else {
            self.abort(AbortReason::InvalidClock);
            return;
        };
        let Some(performance_end) = clock.performance_frame.checked_add(frame_count) else {
            self.abort(AbortReason::InvalidClock);
            return;
        };
        // A Console input can be prepared while another clip owns the
        // track. Keep that live input audible, but announce and time the
        // take only at the first included frame, even inside a quantum.
        let punch =
            punch.filter(|_| matches!(expected.route, MidiCaptureRoute::SessionCell { .. }));
        let start = punch.or(self.arrangement_punch);
        if start.is_some_and(|start| start >= performance_end) {
            return;
        }
        let admitted = if let Some(start) = start.filter(|start| *start > clock.performance_frame) {
            // Performance time never wraps, whereas the song can loop or
            // have started at a different cursor position.
            let Some((content_frame, loop_pass)) =
                hex_engine::midi_capture::advance_midi_capture_clock(
                    clock.content_frame,
                    clock.loop_pass,
                    start - clock.performance_frame,
                    region,
                )
            else {
                self.abort(AbortReason::InvalidClock);
                return;
            };
            MidiCaptureClock {
                content_frame,
                performance_frame: start,
                loop_pass,
            }
        } else {
            clock
        };
        let Some(previous) = self
            .timeline
            .or_else(|| MidiCaptureTimeline::new(admitted, target.capture.loop_region))
        else {
            self.abort(AbortReason::InvalidClock);
            return;
        };
        let switched = previous.active_region() != region;
        let Some(timeline) = previous
            .with_loop_at(admitted, region)
            .filter(|next| next.active_region() == region)
        else {
            self.abort(AbortReason::InvalidClock);
            return;
        };
        let first = timeline.capture_start(
            punch.unwrap_or(target.capture.first_frame),
            target.capture.end_frame,
        );
        let mut delivered_end = performance_end;
        let mut auto_finish = false;
        if region.is_none() {
            let Some(remaining) = target
                .capture
                .end_frame
                .checked_add(u64::from(latency_frames))
                .and_then(|end| end.checked_sub(clock.content_frame))
                .filter(|&remaining| remaining > 0)
            else {
                self.abort(AbortReason::InvalidClock);
                return;
            };
            if remaining <= frame_count {
                delivered_end = clock.performance_frame + remaining;
                auto_finish = true;
            }
        }
        if let Some(due) = boundary
            && matches!(target.capture.route, MidiCaptureRoute::SessionCell { .. })
            && due <= delivered_end
        {
            if due <= clock.performance_frame {
                self.finish();
                return;
            }
            delivered_end = due;
            auto_finish = true;
        }
        let Some(last_delivered) = timeline.clock_at(delivered_end) else {
            self.abort(AbortReason::InvalidClock);
            return;
        };
        if self.timeline.is_none()
            && self
                .terminals
                .push(Receipt::Armed {
                    target,
                    clock: admitted,
                    latency_frames,
                })
                .is_err()
        {
            self.receipt_fault = true;
            self.abort(AbortReason::ReceiptPressure);
            return;
        }
        if switched
            && self
                .events
                .push(Receipt::LoopChanged {
                    target,
                    clock,
                    region,
                })
                .is_err()
        {
            self.abort(AbortReason::ReceiptPressure);
            return;
        }
        self.timeline = Some(timeline);
        self.last_delivered = Some(last_delivered);
        for note in render.events {
            let Some(offset) = note.performance_frame.checked_sub(clock.performance_frame) else {
                self.abort(AbortReason::InvalidClock);
                return;
            };
            if offset >= frame_count {
                self.abort(AbortReason::InvalidClock);
                return;
            }
            if note.performance_frame >= delivered_end
                || note.performance_frame < admitted.performance_frame
            {
                continue;
            }
            if region.is_none() && clock.content_frame.saturating_add(offset) < first {
                self.abort(AbortReason::InvalidClock);
                return;
            }
            let Some((content_frame, _)) =
                timeline.audible_at(note.performance_frame, u64::from(latency_frames), first)
            else {
                self.abort(AbortReason::InvalidClock);
                return;
            };
            if matches!(note.event, MidiCaptureEvent::On { .. }) {
                // The arrangement loop can extend beyond this clip. Only
                // admitted gates consume capacity. Releases outside the
                // window may still close a gate from the previous pass.
                if content_frame < first || content_frame >= target.capture.end_frame {
                    continue;
                }
                if self.note_ons >= target.capture.route.note_limit() as u64 {
                    self.abort(AbortReason::TakeFull);
                    return;
                }
                self.note_ons += 1;
            }
            if self
                .events
                .push(Receipt::Note {
                    target,
                    note: *note,
                    content_frame,
                })
                .is_err()
            {
                self.abort(AbortReason::ReceiptPressure);
                return;
            }
            // Conversion and the reserved editor receipt must both succeed.
            // Distinguish a genuine one-sample gate from two edges folded
            // onto the start by latency compensation.
            if let Some(replay) = replay.as_deref_mut() {
                let clamped = content_frame == first
                    && note.performance_frame < first.saturating_add(u64::from(latency_frames));
                if replay.record(*note, content_frame, clamped).is_err() {
                    self.abort(AbortReason::Capacity);
                    return;
                }
            }
        }
        if auto_finish {
            self.finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_engine::midi_capture::MidiCaptureSource;
    use hex_live_input::ComputerKeyboardInput;
    fn target() -> Target {
        use hex_project::{Command, Created, Editor, Project};
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "take".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: hex_project::test_instrument_state().unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("track")
        };
        let input = ComputerKeyboardInput::default()
            .with_recording_support()
            .unwrap();
        Target {
            capture: MidiCaptureBinding {
                take_id: 1,
                track,
                device: editor
                    .project()
                    .track(track)
                    .unwrap()
                    .instrument()
                    .unwrap()
                    .id(),
                sample_rate: 48_000,
                output_epoch: 1,
                keys: input.begin_ordered_keys_on_control().unwrap(),
                hardware: None,
                first_frame: 0,
                end_frame: 48_000,
                loop_region: None,
                route: hex_engine::midi_capture::MidiCaptureRoute::Arrangement,
            },
            project_generation: 1,
            canonical_revision: 1,
            audio_revision: 1,
            output_identity: 1,
            transport_epoch: 1,
        }
    }
    fn note(target: Target, frame: u64) -> AcceptedMidiNote {
        AcceptedMidiNote {
            source: MidiCaptureSource::Computer {
                activation: target.capture.keys,
                key: 0,
                press_token: frame / 2 + 1,
            },
            occurrence_id: frame / 2 + 1,
            performance_frame: frame,
            event: if frame.is_multiple_of(2) {
                MidiCaptureEvent::On {
                    pitch: 60,
                    velocity: 100,
                }
            } else {
                MidiCaptureEvent::Off
            },
        }
    }
    #[test]
    fn withdrawing_a_paired_arm_before_device_admission_releases_the_next_arm() {
        let (mut control, mut callback) = channel();
        let mut target = target();
        for cancel in [true, false] {
            let id = target.capture.take_id;
            control.begin_recording(target, Some(912), true).unwrap();
            assert_eq!(callback.pending_arm(), Some((id, true)));
            if cancel {
                control.cancel();
            } else {
                control.finish();
            }
            assert_eq!(callback.pending_arm(), Some((id, false)));
            let request = callback.next_arm().unwrap();
            callback.accept(request);
            callback.finish();
            let receipt = control.try_receipt();
            if cancel {
                assert!(matches!(
                    receipt,
                    Some(Receipt::Aborted {
                        reason: AbortReason::Cancelled,
                        last_delivered: None,
                        ..
                    })
                ));
            } else {
                assert!(matches!(
                    receipt,
                    Some(Receipt::Finished { clock: None, .. })
                ));
            }
            assert!(control.try_receipt().is_none());
            assert!(control.target().is_none());
            target.capture.take_id += 1;
        }
    }

    #[test]
    fn arrangement_punch_uses_performance_time_inside_a_looping_quantum() {
        for (region, expected, pass) in [(None, 117, 0), (Some((40, 110)), 47, 1)] {
            let (mut control, mut callback) = channel();
            let mut target = target();
            target.capture.first_frame = expected;
            target.capture.loop_region = region;
            control.begin_at(target, Some(500)).unwrap();
            let request = callback.next_arm().unwrap();
            callback.accept(request);
            let clock = MidiCaptureClock {
                performance_frame: 483,
                content_frame: 100,
                loop_pass: 0,
            };
            let events = [note(target, 499), note(target, 500), note(target, 501)];
            assert!(callback.stage(clock, 32, 0));
            callback.delivered(MidiCaptureRender {
                binding: callback.render_binding(target),
                clock,
                frames: 32,
                events: &events,
            });
            assert!(
                matches!(control.try_receipt(),Some(Receipt::Armed{clock,..})
                if (clock.performance_frame,clock.content_frame,clock.loop_pass)==(500,expected,pass))
            );
            for (at, frame) in [(500, expected), (501, expected + 1)] {
                assert!(
                    matches!(control.try_receipt(),Some(Receipt::Note{note,content_frame,..})
                    if (note.performance_frame,content_frame)==(at,frame))
                );
            }
            assert!(control.try_receipt().is_none());
        }
    }

    #[test]
    fn console_punch_excludes_preroll_and_includes_the_last_in_window_event() {
        for quantum in [1, 32, 37, 64, 128] {
            let (mut control, mut callback) = channel();
            let mut target = target();
            target.capture.route = MidiCaptureRoute::SessionCell { clock_anchor: None };
            control.begin(target).unwrap();
            let request = callback.next_arm().unwrap();
            callback.accept(request);
            let mut at = 0;
            let punch = 37;
            let tempo =
                hex_project::TempoMap::constant(48_000, hex_project::Tempo::DEFAULT).unwrap();
            let mut replay = hex_engine::midi_capture::replay::Replay::prepare(
                tempo.clone(),
                None,
                hex_project::ResolvedInputGrid::off(),
            )
            .unwrap();
            while at < 99 {
                let clock = MidiCaptureClock {
                    performance_frame: at,
                    content_frame: at,
                    loop_pass: 0,
                };
                let events: Vec<_> = [2, 3, 36, 37, 38, 39, 98, 99]
                    .into_iter()
                    .filter(|f| (at..at + quantum).contains(f))
                    .map(|f| note(target, f))
                    .collect();
                assert!(callback.stage(clock, quantum as usize, 7));
                callback.deliver_window(
                    MidiCaptureRender {
                        binding: target.capture,
                        clock,
                        frames: quantum as usize,
                        events: &events,
                    },
                    Some(punch),
                    Some(99),
                    Some(&mut replay),
                );
                at += quantum;
                if at <= punch {
                    assert!(
                        control.try_receipt().is_none(),
                        "announced a take before the grid"
                    );
                }
            }
            // The first loop must be available even without a control poll.
            // Both edges of the first gate clamp to the start, so only the
            // last, still-held attack survives into this window.
            let beat = |frame| tempo.frame_to_beat(frame).unwrap();
            let window = replay.window(beat(punch), beat(99), 99).unwrap();
            let gates: Vec<_> = window.attacks(0..u64::MAX).collect();
            assert_eq!(
                gates.len(),
                1,
                "missing confirmed gate for quantum {quantum}"
            );
            assert_eq!(gates[0].start, beat(91).raw() - beat(punch).raw());
            assert_eq!(gates[0].end, beat(99).raw() - beat(punch).raw());
            assert!(
                matches!(control.try_receipt(), Some(Receipt::Armed {clock,..}) if clock.performance_frame == punch)
            );
            for (event, delivered) in [(37, 37), (38, 37), (39, 37), (98, 91)] {
                assert!(
                    matches!(control.try_receipt(), Some(Receipt::Note {note, content_frame,..}) if note.performance_frame==event && content_frame==delivered)
                );
            }
            assert!(
                matches!(control.try_receipt(), Some(Receipt::Finished { clock: Some(c), .. }) if c.performance_frame==99)
            );
            assert!(control.try_receipt().is_none());
        }
    }

    #[test]
    fn only_the_current_confirmed_performance_is_visible_to_the_instrument() {
        use crate::sample_recording::console::punch::{Input, Request};
        use hex_engine::LaunchQuantization::Quarter;
        let mut target = target();
        target.capture.route = MidiCaptureRoute::SessionCell { clock_anchor: None };
        let (mut owner, mut capture) = crate::sample_recording::channel(48_000);
        let tempo = hex_project::TempoMap::constant(48_000, hex_project::Tempo::DEFAULT).unwrap();
        let boundary = tempo.frame_to_beat(64).unwrap().raw();
        let source = |id| Request {
            track: target.capture.track.value(),
            scene: 1,
            generation: 1,
            epoch: 1,
            grid: Quarter,
            input: Input::Midi(
                id,
                Box::new(
                    hex_engine::midi_capture::replay::Replay::prepare(
                        tempo.clone(),
                        None,
                        hex_project::ResolvedInputGrid::off(),
                    )
                    .unwrap(),
                ),
            ),
        };
        let (mut control, mut callback) = channel();
        for (id, reservation, cancelled) in [(1, 1, false), (2, 3, false), (3, 3, true)] {
            target.capture.take_id = id;
            owner.prepare_console(source(reservation)).unwrap();
            control.begin(target).unwrap();
            let request = callback.next_arm().unwrap();
            callback.accept(request);
            let clock = MidiCaptureClock {
                performance_frame: 0,
                content_frame: 0,
                loop_pass: 0,
            };
            let events = [note(target, 2), note(target, 3), note(target, 62)];
            let mut arm = || {
                capture.begin_console(1, 1, 0, true, |_| None, |_| true);
                assert!(capture.punch_console(
                    0,
                    0..64,
                    Some(reservation),
                    |_| Some((0, 0)),
                    |_, _| true
                ));
            };
            #[cfg(feature = "allocation-probe")]
            {
                let info = allocation_counter::measure(&mut arm);
                assert_eq!((info.count_total, info.count_current), (0, 0));
            }
            #[cfg(not(feature = "allocation-probe"))]
            arm();
            let cell = owner.queue_console(Quarter).unwrap();

            let mut run = || {
                capture.begin_console(1, 1, 0, true, |_| Some((64, boundary)), |_| true);
                if cancelled {
                    owner.cancel_console();
                }
                assert!(callback.stage(clock, 64, 0));
                capture.deliver_midi(
                    &mut callback,
                    MidiCaptureRender {
                        clock,
                        frames: 64,
                        binding: target.capture,
                        events: &events,
                    },
                );
                let source = capture.console_observation().0;
                if !cancelled {
                    let loops = source.unwrap();
                    let scheduled = loops.tracks()[0].midi_loop().unwrap();
                    assert_eq!(
                        (scheduled.serial, scheduled.launch_frame),
                        (cell.serial, 64)
                    );
                    let window = scheduled.window().unwrap();
                    assert_eq!(
                        window.attacks(0..boundary).count(),
                        if reservation == id { 2 } else { 0 }
                    );
                } else {
                    assert!(source.is_none());
                }
            };
            #[cfg(feature = "allocation-probe")]
            {
                let info = allocation_counter::measure(&mut run);
                assert_eq!((info.count_total, info.count_current), (0, 0));
            }
            #[cfg(not(feature = "allocation-probe"))]
            run();
            let receipts: Vec<_> = std::iter::from_fn(|| control.try_receipt()).collect();
            if reservation != id {
                assert!(matches!(
                    receipts.as_slice(),
                    [Receipt::Aborted {
                        reason: AbortReason::SourceChanged,
                        ..
                    }]
                ));
            } else if cancelled {
                assert!(matches!(
                    receipts.as_slice(),
                    [Receipt::Aborted {
                        reason: AbortReason::Cancelled,
                        ..
                    }]
                ));
            } else {
                assert_eq!(receipts.len(), 5);
                assert!(matches!(receipts.last(), Some(Receipt::Finished { .. })));
                // A second reservation must not displace a still-owned cell.
                assert!(owner.prepare_console(source(id + 1)).is_err());
                assert_eq!(
                    capture.console_observation().0.unwrap().tracks()[0]
                        .midi_loop()
                        .unwrap()
                        .serial,
                    cell.serial
                );
            }
            // Each case starts on the same cell at frame zero.
            owner.cancel_console_cell(cell);
            assert!(capture.console_observation().0.is_none());
        }
    }

    #[test]
    fn replay_exhaustion_preserves_receipts_and_aborts_once() {
        let mut target = target();
        target.capture.route = MidiCaptureRoute::SessionCell { clock_anchor: None };
        let activation = hex_live_input::live_notes::LiveNoteInput::default()
            .begin_activation_on_control()
            .unwrap();
        let source = MidiCaptureSource::Hardware {
            activation,
            channel: 2,
        };
        let mut events = vec![AcceptedMidiNote {
            source,
            ..note(target, 0)
        }];
        for value in 0..=64 {
            events.push(AcceptedMidiNote {
                source,
                occurrence_id: 1,
                performance_frame: u64::from(value),
                event: MidiCaptureEvent::Pressure { value },
            });
        }
        let (mut control, mut callback) = channel();
        control.begin(target).unwrap();
        let request = callback.next_arm().unwrap();
        callback.accept(request);
        let tempo = hex_project::TempoMap::constant(48_000, hex_project::Tempo::DEFAULT).unwrap();
        let mut replay = hex_engine::midi_capture::replay::Replay::prepare(
            tempo.clone(),
            None,
            hex_project::ResolvedInputGrid::off(),
        )
        .unwrap();
        let clock = MidiCaptureClock {
            performance_frame: 0,
            content_frame: 0,
            loop_pass: 0,
        };
        assert!(callback.stage(clock, 128, 0));
        callback.deliver_window(
            MidiCaptureRender {
                clock,
                frames: 128,
                binding: target.capture,
                events: &events,
            },
            Some(0),
            Some(128),
            Some(&mut replay),
        );
        let receipts: Vec<_> = std::iter::from_fn(|| control.try_receipt()).collect();
        assert_eq!(receipts.len(), events.len() + 2);
        assert!(matches!(receipts.first(), Some(Receipt::Armed { .. })));
        assert!(matches!(
            receipts.last(),
            Some(Receipt::Aborted {
                reason: AbortReason::Capacity,
                ..
            })
        ));
        let gate = replay
            .window(
                hex_project::BeatTime::ZERO,
                tempo.frame_to_beat(128).unwrap(),
                128,
            )
            .unwrap()
            .gate(0)
            .unwrap();
        assert_eq!(
            (
                gate.channel,
                gate.points.len(),
                gate.points.last().unwrap().pressure
            ),
            (2, 64, 63)
        );
    }

    #[test]
    fn delivered_clock_past_capture_end_aborts_without_underflow() {
        let (mut control, mut callback) = channel();
        let target = target();
        control.begin(target).unwrap();
        let requested = callback.next_arm().unwrap();
        callback.accept(requested);
        let clock = MidiCaptureClock {
            content_frame: target.capture.end_frame + 1,
            performance_frame: 0,
            loop_pass: 0,
        };
        assert!(callback.stage(clock, 1, 0));
        callback.delivered(MidiCaptureRender {
            binding: target.capture,
            clock,
            frames: 1,
            events: &[],
        });
        assert!(matches!(
            control.try_receipt(),
            Some(Receipt::Aborted {
                reason: AbortReason::InvalidClock,
                ..
            })
        ));
    }

    #[test]
    fn delivered_note_uses_fixed_latency_across_block_boundaries() {
        for (latency, expected) in [(0, 100), (7, 93)] {
            for partition in [1_u64, 4, 8] {
                let (mut control, mut callback) = channel();
                let target = target();
                control.begin(target).unwrap();
                let requested = callback.next_arm().unwrap();
                callback.accept(requested);
                let event = note(target, 100);
                for start in (96..104).step_by(partition as usize) {
                    let clock = MidiCaptureClock {
                        content_frame: start,
                        performance_frame: start,
                        loop_pass: 0,
                    };
                    assert!(callback.stage(clock, partition as usize, latency));
                    let events = if (start..start + partition).contains(&100) {
                        std::slice::from_ref(&event)
                    } else {
                        &[]
                    };
                    callback.delivered(MidiCaptureRender {
                        binding: target.capture,
                        clock,
                        frames: partition as usize,
                        events,
                    });
                }
                let receipts: Vec<_> = std::iter::from_fn(|| control.try_receipt()).collect();
                assert!(
                    receipts.iter().any(|receipt| matches!(receipt,
                        Receipt::Note { content_frame, .. } if *content_frame == expected
                    )),
                    "latency={latency} partition={partition} receipts={receipts:?}"
                );
            }
        }
    }
    #[test]
    fn console_limits_keep_ordered_prefix_and_one_terminal_before_rearm() {
        use std::time::{Duration, Instant};
        for expression in [false, true] {
            let (mut control, mut callback) = channel();
            let (mut target, source) = hardware_cell();
            control.begin(target).unwrap();
            let requested = callback.next_arm().unwrap();
            callback.accept(requested);
            let accepted = MAX_TAKE_NOTES * 2 + if expression { EVENT_CAPACITY as u64 } else { 0 };
            let event_at = |frame| AcceptedMidiNote {
                source,
                occurrence_id: if expression { 1 } else { frame / 2 + 1 },
                performance_frame: frame,
                event: if expression && frame > 0 {
                    MidiCaptureEvent::Timbre {
                        value: (frame % 128) as u8,
                    }
                } else {
                    note(target, frame).event
                },
            };
            let deadline = Instant::now() + Duration::from_millis(750);
            for start in (0..=accepted).step_by(512) {
                let count = if start == accepted { 1 } else { 512 };
                let events: Vec<_> = (start..start + count).map(event_at).collect();
                // Offline producer pacing only, never drain from the editor.
                while start < accepted
                    && callback.events.slots() < events.len()
                    && Instant::now() < deadline
                {
                    std::thread::yield_now();
                }
                let clock = MidiCaptureClock {
                    performance_frame: start,
                    content_frame: start,
                    loop_pass: 0,
                };
                callback.stage(clock, count as usize, 0);
                callback.delivered(MidiCaptureRender {
                    binding: target.capture,
                    clock,
                    frames: count as usize,
                    events: &events,
                });
            }
            assert!(callback.target().is_none());
            assert!(matches!(control.try_receipt(), Some(Receipt::Armed { .. })));
            for frame in 0..accepted {
                assert_eq!(
                    control.try_receipt(),
                    Some(Receipt::Note {
                        target,
                        note: event_at(frame),
                        content_frame: frame
                    })
                );
            }
            let expected = if expression {
                AbortReason::ReceiptPressure
            } else {
                AbortReason::TakeFull
            };
            assert!(
                matches!(control.try_receipt(),Some(Receipt::Aborted {reason,last_delivered:Some(clock),..}) if reason == expected && clock.performance_frame == accepted + 1)
            );
            assert!(control.try_receipt().is_none());
            target.capture.take_id += 1;
            control.begin(target).unwrap();
        }
    }

    fn hardware_cell() -> (Target, MidiCaptureSource) {
        let input = ComputerKeyboardInput::default()
            .with_live_notes()
            .unwrap()
            .with_recording_support()
            .unwrap();
        let activation = input
            .live_notes()
            .unwrap()
            .current_activation_on_control()
            .unwrap();
        let mut target = target();
        target.capture.hardware = Some(activation);
        target.capture.route = MidiCaptureRoute::SessionCell { clock_anchor: None };
        target.capture.end_frame = 192_000;
        (
            target,
            MidiCaptureSource::Hardware {
                activation,
                channel: 2,
            },
        )
    }

    #[test]
    fn console_recording_keeps_two_seconds_of_expression_without_editor_polling() {
        use std::time::{Duration, Instant};
        let (mut control, mut callback) = channel();
        let (mut target, source) = hardware_cell();
        control.begin(target).unwrap();
        let requested = callback.next_arm().unwrap();
        callback.accept(requested);
        let mut expected = Vec::new();
        // 768 direct, confirmed 125-frame packets at 48 kHz. Let the independent
        // reader run when the offline producer gets a whole queue ahead. No
        // receipt is read on control until all two seconds have been delivered.
        let deadline = Instant::now() + Duration::from_millis(750);
        for packet in 0..768 {
            let frame = packet * 125;
            let clock = MidiCaptureClock {
                performance_frame: frame,
                content_frame: frame,
                loop_pass: 0,
            };
            let on = AcceptedMidiNote {
                source,
                performance_frame: frame,
                ..note(target, packet * 2)
            };
            let expression = AcceptedMidiNote {
                performance_frame: frame + 17,
                event: MidiCaptureEvent::Timbre {
                    value: (packet % 128) as u8,
                },
                ..on
            };
            let off = AcceptedMidiNote {
                source,
                performance_frame: frame + 93,
                ..note(target, packet * 2 + 1)
            };
            let events = [on, expression, off];
            while callback.events.slots() < events.len() && Instant::now() < deadline {
                std::thread::yield_now();
            }
            callback.stage(clock, 125, 0);
            callback.delivered(MidiCaptureRender {
                binding: target.capture,
                clock,
                frames: 125,
                events: &events,
            });
            expected.extend(events);
        }
        control.finish();
        callback.finish();
        let pressure = control.backlog();
        assert_eq!(pressure.pending, expected.len());
        assert_eq!(pressure.peak, expected.len());
        assert_eq!(
            pressure.capacity,
            EVENT_CAPACITY + 2 * MAX_TAKE_NOTES as usize
        );
        assert_eq!(control.backlog(), pressure);
        assert!(matches!(control.try_receipt(), Some(Receipt::Armed { .. })));
        for (i, note) in expected.into_iter().enumerate() {
            assert_eq!(
                control.try_receipt(),
                Some(Receipt::Note {
                    target,
                    note,
                    content_frame: note.performance_frame
                }),
                "event {i}"
            );
        }
        assert!(
            matches!(control.try_receipt(),Some(Receipt::Finished{clock:Some(c),..}) if c.performance_frame==96_000)
        );
        assert!(control.try_receipt().is_none());
        assert_eq!(
            control.backlog(),
            MidiBacklog {
                pending: 0,
                ..pressure
            }
        );
        target.capture.take_id += 1;
        control.begin(target).unwrap();
        assert_eq!(
            control.backlog(),
            MidiBacklog {
                pending: 0,
                peak: 0,
                ..pressure
            }
        );
    }

    #[test]
    fn event_pressure_preserves_prefix_and_reserved_aborted_terminal_before_rearm() {
        let (mut control, mut callback) = channel();
        let target = target();
        control.begin(target).unwrap();
        let requested = callback.next_arm().unwrap();
        callback.accept(requested);
        let mut notes = [note(target, 0); 512];
        for block in 0..3 {
            let start = block * 512;
            for (index, event) in notes.iter_mut().enumerate() {
                *event = note(target, start + index as u64);
            }
            callback.stage(
                MidiCaptureClock {
                    content_frame: start,
                    performance_frame: start,
                    loop_pass: 0,
                },
                512,
                0,
            );
            callback.delivered(MidiCaptureRender {
                binding: target.capture,
                clock: MidiCaptureClock {
                    content_frame: start,
                    performance_frame: start,
                    loop_pass: 0,
                },
                frames: 512,
                events: &notes,
            });
        }
        assert!(callback.target().is_none());
        assert!(
            !callback.receipt_fault,
            "terminal capacity is independent of note pressure"
        );
        let next = Target {
            capture: MidiCaptureBinding {
                take_id: 2,
                ..target.capture
            },
            ..target
        };
        assert!(
            control.begin(next).is_err(),
            "unconsumed terminal retains take admission"
        );
        assert!(matches!(control.try_receipt(), Some(Receipt::Armed { .. })));
        for frame in 0..1024 {
            assert!(
                matches!(control.try_receipt(), Some(Receipt::Note { content_frame, .. }) if content_frame == frame)
            );
        }
        assert!(matches!(
            control.try_receipt(),
            Some(Receipt::Aborted {
                reason: AbortReason::ReceiptPressure,
                last_delivered: Some(MidiCaptureClock {
                    content_frame: 1536,
                    ..
                }),
                ..
            })
        ));
        assert!(control.try_receipt().is_none());
        assert!(control.begin(next).is_ok());
    }
    #[test]
    fn switching_off_delivers_the_previous_pass_release_before_linear_stop() {
        let (mut control, mut callback) = channel();
        let mut target = target();
        target.capture.loop_region = Some((10, 14));
        control.begin(target).unwrap();
        let requested = callback.next_arm().unwrap();
        callback.accept(requested);
        let mut binding = target.capture;
        for (start, content_frame, loop_pass, frames) in [(0, 12, 0, 2), (2, 10, 1, 6)] {
            let clock = MidiCaptureClock {
                content_frame,
                performance_frame: start,
                loop_pass,
            };
            if start == 2 {
                binding.loop_region = None;
            }
            assert!(callback.stage(clock, frames, 2));
            callback.delivered(MidiCaptureRender {
                binding,
                clock,
                frames,
                events: &[if start == 0 {
                    note(target, 0)
                } else {
                    AcceptedMidiNote {
                        performance_frame: 3,
                        ..note(target, 1)
                    }
                }],
            });
        }
        callback.finish();
        let receipts: Vec<_> = std::iter::from_fn(|| control.try_receipt()).collect();
        assert!(
            matches!(
                receipts.last(),
                Some(Receipt::Finished {
                    clock: Some(MidiCaptureClock {
                        content_frame: 16,
                        performance_frame: 8,
                        loop_pass: 1
                    }),
                    ..
                })
            ),
            "{receipts:?}"
        );
        assert!(
            matches!(receipts[2], Receipt::LoopChanged {target: original, clock: MidiCaptureClock{content_frame:10,performance_frame:2, loop_pass:1},region:None} if original==target)
        );
        assert!(matches!(
            receipts[3],
            Receipt::Note {
                content_frame: 13,
                ..
            }
        ));
    }

    #[test]
    fn loop_switches_in_silent_blocks_share_the_event_bound_and_preserve_the_terminal() {
        let (mut control, mut callback) = channel();
        let target = target();
        control.begin(target).unwrap();
        let requested = callback.next_arm().unwrap();
        callback.accept(requested);
        for frame in 0..=EVENT_CAPACITY as u64 {
            let clock = MidiCaptureClock {
                content_frame: frame,
                performance_frame: frame,
                loop_pass: 0,
            };
            assert!(callback.stage(clock, 1, 0));
            callback.delivered(MidiCaptureRender {
                binding: MidiCaptureBinding {
                    loop_region: frame.is_multiple_of(2).then_some((0, 2048)),
                    ..target.capture
                },
                clock,
                frames: 1,
                events: &[],
            });
        }
        assert!(matches!(control.try_receipt(), Some(Receipt::Armed { .. })));
        for index in 0..EVENT_CAPACITY {
            assert!(
                matches!(control.try_receipt(), Some(Receipt::LoopChanged{clock, ..}) if clock.performance_frame == index as u64)
            );
        }
        assert!(matches!(control.try_receipt(), Some(Receipt::Aborted {
            reason: AbortReason::ReceiptPressure, last_delivered: Some(clock), ..
        }) if clock.performance_frame == EVENT_CAPACITY as u64));
        assert!(control.try_receipt().is_none());
    }

    #[test]
    fn a_loop_switch_cannot_replace_the_scope_or_input_binding() {
        for change_input in [true, false] {
            let (mut control, mut callback) = channel();
            let mut target = target();
            target.capture.loop_region = Some((10, 14));
            control.begin(target).unwrap();
            let requested = callback.next_arm().unwrap();
            callback.accept(requested);
            let mut binding = target.capture;
            binding.loop_region = if change_input { None } else { Some((9, 14)) };
            if change_input {
                binding.output_epoch += 1;
            }
            let clock = MidiCaptureClock {
                content_frame: 11,
                performance_frame: 0,
                loop_pass: 0,
            };
            assert!(callback.stage(clock, 1, 0));
            callback.delivered(MidiCaptureRender {
                binding,
                clock,
                frames: 1,
                events: &[],
            });
            assert!(matches!(
                control.try_receipt(),
                Some(Receipt::Aborted {
                    reason: AbortReason::InvalidClock,
                    last_delivered: None,
                    ..
                })
            ));
        }
    }

    #[test]
    fn only_contiguous_quanta_extend_the_delivered_prefix() {
        for next in [2, 4, 6] {
            let (mut control, mut callback) = channel();
            let mut target = target();
            target.capture.loop_region = Some((0, 4));
            control.begin(target).unwrap();
            let requested = callback.next_arm().unwrap();
            callback.accept(requested);
            let clock = |performance_frame| MidiCaptureClock {
                content_frame: performance_frame % 4,
                performance_frame,
                loop_pass: performance_frame / 4,
            };
            for start in [0, next] {
                assert!(callback.stage(clock(start), 4, 0));
                callback.delivered(MidiCaptureRender {
                    binding: target.capture,
                    clock: clock(start),
                    frames: 4,
                    events: &[note(target, start)],
                });
            }
            callback.finish();
            assert!(matches!(control.try_receipt(), Some(Receipt::Armed { .. })));
            assert!(matches!(control.try_receipt(), Some(Receipt::Note { .. })));
            if next == 4 {
                assert!(matches!(control.try_receipt(), Some(Receipt::Note { .. })));
                assert!(
                    matches!(control.try_receipt(), Some(Receipt::Finished{clock:Some(end),..}) if end==clock(8))
                );
            } else {
                assert!(matches!(control.try_receipt(), Some(Receipt::Aborted {
                    reason:AbortReason::InvalidClock, last_delivered:Some(end), ..
                }) if end==clock(4)));
            }
            assert!(control.try_receipt().is_none());
        }
    }

    #[test]
    fn loop_onsets_outside_the_clip_do_not_consume_take_capacity() {
        let (mut control, mut callback) = channel();
        let mut target = target();
        target.capture.first_frame = 2;
        target.capture.end_frame = 3;
        target.capture.loop_region = Some((0, 8));
        control.begin(target).unwrap();
        let requested = callback.next_arm().unwrap();
        callback.accept(requested);
        callback.note_ons = target.capture.route.note_limit() as u64 - 1;
        let clock = MidiCaptureClock {
            content_frame: 0,
            performance_frame: 0,
            loop_pass: 1,
        };
        let notes = [
            note(target, 0),
            note(target, 2),
            note(target, 3),
            note(target, 4),
        ];
        callback.stage(clock, 5, 0);
        callback.delivered(MidiCaptureRender {
            binding: target.capture,
            clock,
            frames: 5,
            events: &notes,
        });
        callback.finish();
        assert!(matches!(control.try_receipt(), Some(Receipt::Armed { .. })));
        for frame in [2, 3] {
            assert!(
                matches!(control.try_receipt(),Some(Receipt::Note{content_frame,..}) if content_frame==frame)
            );
        }
        assert!(matches!(
            control.try_receipt(),
            Some(Receipt::Finished { .. })
        ));
        assert!(control.try_receipt().is_none());
    }

    #[test]
    fn linear_admission_continues_across_the_console_replay_limit() {
        let (mut control, mut callback) = channel();
        let target = target();
        control.begin(target).unwrap();
        let requested = callback.next_arm().unwrap();
        callback.accept(requested);
        callback.note_ons = MAX_TAKE_NOTES - 1;
        let clock = MidiCaptureClock {
            content_frame: 0,
            performance_frame: 0,
            loop_pass: 0,
        };
        let notes = [
            note(target, 0),
            note(target, 1),
            note(target, 2),
            note(target, 3),
        ];
        callback.stage(clock, 4, 0);
        let mut render = || {
            callback.delivered(MidiCaptureRender {
                binding: target.capture,
                clock,
                frames: 4,
                events: &notes,
            })
        };
        #[cfg(feature = "allocation-probe")]
        assert_eq!(allocation_counter::measure(&mut render), Default::default());
        #[cfg(not(feature = "allocation-probe"))]
        render();
        callback.finish();
        assert!(matches!(control.try_receipt(), Some(Receipt::Armed { .. })));
        for frame in 0..4 {
            assert!(matches!(
                control.try_receipt(),
                Some(Receipt::Note { content_frame, .. }) if content_frame == frame
            ));
        }
        assert!(matches!(
            control.try_receipt(),
            Some(Receipt::Finished { .. })
        ));
    }
    #[test]
    fn note_limit_and_clock_refusals_are_explicit_and_do_not_publish_finish() {
        for invalid_clock in [false, true] {
            let (mut control, mut callback) = channel();
            let target = target();
            control.begin(target).unwrap();
            let requested = callback.next_arm().unwrap();
            callback.accept(requested);
            callback.note_ons = target.capture.route.note_limit() as u64 - 1;
            let notes = [note(target, 0), note(target, 2)];
            let clock = MidiCaptureClock {
                content_frame: 0,
                performance_frame: 0,
                loop_pass: 0,
            };
            callback.stage(clock, 4, 0);
            callback.delivered(MidiCaptureRender {
                binding: target.capture,
                clock: MidiCaptureClock {
                    content_frame: u64::from(invalid_clock),
                    ..clock
                },
                frames: 4,
                events: &notes,
            });
            let receipts: Vec<_> = std::iter::from_fn(|| control.try_receipt()).collect();
            assert!(
                matches!(receipts.last(), Some(Receipt::Aborted { reason, .. }) if *reason == if invalid_clock { AbortReason::InvalidClock } else { AbortReason::TakeFull })
            );
            assert!(
                !receipts
                    .iter()
                    .any(|receipt| matches!(receipt, Receipt::Finished { .. }))
            );
        }
    }
}
