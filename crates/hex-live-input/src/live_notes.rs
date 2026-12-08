//! Bounded ordered live MIDI note ingress for one prepared runtime activation.
//!
//! Control constructs and destroys the input. A native input producer appends
//! complete note events; the sole runtime consumer snapshots at most 128 events
//! and commits their token only after the corresponding runtime transaction
//! succeeds. The ring never overwrites an uncommitted event. Invalid payloads,
//! full capacity, counter exhaustion and concurrent producers fault the exact
//! activation out of band. Stale publishers and consumer commits cannot fault a
//! newer activation. No operation allocates, waits, schedules playback, or owns
//! project/audio identity.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

/// Capacity of one live note input queue.
pub const LIVE_NOTE_INPUT_CAPACITY: usize = 256;
/// Maximum number of ordered events copied for one runtime transaction.
pub const LIVE_NOTE_BATCH_CAPACITY: usize = 128;
const ACTIVATION_STATE_BITS: u64 = 2;
const ACTIVATION_STATE_MASK: u64 = (1 << ACTIVATION_STATE_BITS) - 1;
const ACTIVATION_PREPARING: u64 = 0;
const ACTIVATION_ACTIVE: u64 = 1;
const ACTIVATION_CANCELLED: u64 = 2;
const ACTIVATION_FAULTED: u64 = 3;
const WRITER_IDLE: u8 = 0;
const WRITER_PRODUCER: u8 = 1;
const WRITER_CONTROL: u8 = 2;

/// Scalar identity for one live input activation. It carries no ownership or
/// authority beyond matching events and acknowledgements to that activation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveNoteActivation(u64);

impl LiveNoteActivation {
    /// Monotonic activation epoch, useful for correlating host input events.
    pub fn epoch(self) -> u64 {
        self.0 >> ACTIVATION_STATE_BITS
    }
}

/// One ordered live MIDI input event. Velocity is kept at the full MIDI value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LiveNoteEvent {
    /// A new note, with MIDI velocity in `1..=127`.
    NoteOn {
        channel: u8,
        pitch: u8,
        velocity: u8,
    },
    /// A note release, preserving MIDI release velocity in `0..=127`.
    NoteOff {
        channel: u8,
        pitch: u8,
        velocity: u8,
    },
    /// Polyphonic pressure for the currently held note on one channel and key.
    /// A later NoteOn on the same key creates a new occurrence.
    PolyPressure { channel: u8, pitch: u8, value: u8 },
    /// Channel Control Change (including CC64 Sustain, CC11 Expression, and general CCs).
    ControlChange { channel: u8, cc: u8, value: u8 },
    /// MPE per-note pitch bend (`-9600..=9600` cents) bound to the active note on
    /// `(channel, pitch)`.
    NotePitchBend { channel: u8, pitch: u8, cents: i16 },
    /// MPE per-note slide / timbre (`0..=127`, CC74) bound to the active note on
    /// `(channel, pitch)`.
    NoteTimbre { channel: u8, pitch: u8, value: u8 },
    /// Release every live note owned by this input.
    #[default]
    AllNotesOff,
}

impl LiveNoteEvent {
    fn encode(self) -> Option<u64> {
        let (kind, channel, pitch, value) = match self {
            Self::NoteOn {
                channel,
                pitch,
                velocity,
            } if channel <= 15 && pitch <= 127 && (1..=127).contains(&velocity) => {
                (1_u64, channel, pitch, u16::from(velocity))
            }
            Self::NoteOff {
                channel,
                pitch,
                velocity,
            } if channel <= 15 && pitch <= 127 && velocity <= 127 => {
                (2_u64, channel, pitch, u16::from(velocity))
            }
            Self::AllNotesOff => (3_u64, 0, 0, 0),
            Self::PolyPressure {
                channel,
                pitch,
                value,
            } if channel <= 15 && pitch <= 127 && value <= 127 => {
                (4_u64, channel, pitch, u16::from(value))
            }
            Self::ControlChange { channel, cc, value }
                if channel <= 15 && cc <= 127 && value <= 127 =>
            {
                (5_u64, channel, cc, u16::from(value))
            }
            Self::NotePitchBend {
                channel,
                pitch,
                cents,
            } if channel <= 15 && pitch <= 127 && (-9600..=9600).contains(&cents) => {
                (6_u64, channel, pitch, (cents + 9600) as u16)
            }
            Self::NoteTimbre {
                channel,
                pitch,
                value,
            } if channel <= 15 && pitch <= 127 && value <= 127 => {
                (7_u64, channel, pitch, u16::from(value))
            }
            _ => return None,
        };
        Some(
            (kind << 28) | (u64::from(channel) << 24) | (u64::from(pitch) << 16) | u64::from(value),
        )
    }

    fn decode(word: u64) -> Option<Self> {
        if word >> 32 != 0 {
            return None;
        }
        let kind = (word >> 28) & 0x0f;
        let channel = ((word >> 24) & 0x0f) as u8;
        let pitch_raw = (word >> 16) & 0xff;
        if pitch_raw > 127 {
            return None;
        }
        let pitch = pitch_raw as u8;
        let value = (word & 0xffff) as u16;
        match kind {
            1 if (1..=127).contains(&value) => Some(Self::NoteOn {
                channel,
                pitch,
                velocity: value as u8,
            }),
            2 if value <= 127 => Some(Self::NoteOff {
                channel,
                pitch,
                velocity: value as u8,
            }),
            3 if word == (3_u64 << 28) => Some(Self::AllNotesOff),
            4 if value <= 127 => Some(Self::PolyPressure {
                channel,
                pitch,
                value: value as u8,
            }),
            5 if value <= 127 => Some(Self::ControlChange {
                channel,
                cc: pitch,
                value: value as u8,
            }),
            6 if value <= 19200 => Some(Self::NotePitchBend {
                channel,
                pitch,
                cents: value as i16 - 9600,
            }),
            7 if value <= 127 => Some(Self::NoteTimbre {
                channel,
                pitch,
                value: value as u8,
            }),
            _ => None,
        }
    }
}

/// Why a live event could not be appended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveNotePublishError {
    InvalidEvent,
    Cancelled,
    Retired,
    Busy,
    Full,
    ConcurrentProducer,
    IdentityExhausted,
    StaleCommit,
    StaleActivation,
}

/// One fixed-size consumer snapshot. Its token is valid only until the input
/// head advances; committing it acknowledges all included events atomically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveNoteBatch {
    pub events: [LiveNoteEvent; LIVE_NOTE_BATCH_CAPACITY],
    pub timestamps: [u64; LIVE_NOTE_BATCH_CAPACITY],
    pub len: usize,
    pub activation: LiveNoteActivation,
    start: u64,
    end: u64,
}

impl LiveNoteBatch {
    pub fn events(&self) -> &[LiveNoteEvent] {
        &self.events[..self.len]
    }

    pub fn timestamps(&self) -> &[u64] {
        &self.timestamps[..self.len]
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Ordered, nonblocking note-event queue for one runtime activation.
///
/// A single producer is supported. Concurrent or recursive publishing is a
/// misuse and cancels the input immediately rather than waiting for the active
/// producer. The runtime is the sole consumer. `snapshot` is speculative and
/// may be repeated after a failed runtime transaction; only `commit` advances
/// the queue. Construct and drop this value on control, after callback readers
/// have quiesced.
#[derive(Debug)]
pub struct LiveNoteInput {
    slots: [AtomicU64; LIVE_NOTE_INPUT_CAPACITY],
    timestamps: [AtomicU64; LIVE_NOTE_INPUT_CAPACITY],
    tail: AtomicU64,
    head: AtomicU64,
    writer: AtomicU8,
    activation: AtomicU64,
    retired: AtomicBool,
}

impl Default for LiveNoteInput {
    fn default() -> Self {
        Self {
            slots: std::array::from_fn(|_| AtomicU64::new(0)),
            timestamps: std::array::from_fn(|_| AtomicU64::new(0)),
            tail: AtomicU64::new(0),
            head: AtomicU64::new(0),
            writer: AtomicU8::new(WRITER_IDLE),
            activation: AtomicU64::new((1 << ACTIVATION_STATE_BITS) | ACTIVATION_ACTIVE),
            retired: AtomicBool::new(false),
        }
    }
}

impl LiveNoteInput {
    fn state(raw: u64) -> u64 {
        raw & ACTIVATION_STATE_MASK
    }

    fn error_for(&self, token: LiveNoteActivation) -> LiveNotePublishError {
        if self.retired.load(Ordering::Acquire) {
            return LiveNotePublishError::Retired;
        }
        let raw = self.activation.load(Ordering::Acquire);
        if raw >> ACTIVATION_STATE_BITS != token.epoch() {
            LiveNotePublishError::StaleActivation
        } else {
            match Self::state(raw) {
                ACTIVATION_PREPARING => LiveNotePublishError::Busy,
                ACTIVATION_ACTIVE => LiveNotePublishError::StaleCommit,
                ACTIVATION_CANCELLED | ACTIVATION_FAULTED => LiveNotePublishError::Cancelled,
                _ => LiveNotePublishError::IdentityExhausted,
            }
        }
    }

    fn require_active(&self, token: LiveNoteActivation) -> Result<(), LiveNotePublishError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(LiveNotePublishError::Retired);
        }
        match self.activation.load(Ordering::Acquire) {
            raw if raw == token.0 && Self::state(raw) == ACTIVATION_ACTIVE => Ok(()),
            raw if raw >> ACTIVATION_STATE_BITS != token.epoch() => {
                Err(LiveNotePublishError::StaleActivation)
            }
            raw if Self::state(raw) == ACTIVATION_PREPARING => Err(LiveNotePublishError::Busy),
            _ => Err(LiveNotePublishError::Cancelled),
        }
    }

    fn fault_activation(
        &self,
        token: LiveNoteActivation,
        reason: LiveNotePublishError,
    ) -> LiveNotePublishError {
        if self.retired.load(Ordering::Acquire) {
            return LiveNotePublishError::Retired;
        }
        if self
            .activation
            .compare_exchange(
                token.0,
                (token.epoch() << ACTIVATION_STATE_BITS) | ACTIVATION_FAULTED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            reason
        } else {
            self.error_for(token)
        }
    }

    /// Fail only the named activation, for a runtime-side bounded refusal.
    pub fn fail_activation(
        &self,
        activation: LiveNoteActivation,
    ) -> Result<(), LiveNotePublishError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(LiveNotePublishError::Retired);
        }
        match self.activation.compare_exchange(
            activation.0,
            (activation.epoch() << ACTIVATION_STATE_BITS) | ACTIVATION_FAULTED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => Ok(()),
            Err(_) => Err(self.error_for(activation)),
        }
    }

    /// Token for the current active activation, for scalar event correlation.
    pub fn current_activation_on_control(
        &self,
    ) -> Result<LiveNoteActivation, LiveNotePublishError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(LiveNotePublishError::Retired);
        }
        let raw = self.activation.load(Ordering::Acquire);
        if Self::state(raw) == ACTIVATION_ACTIVE {
            Ok(LiveNoteActivation(raw))
        } else {
            match Self::state(raw) {
                ACTIVATION_PREPARING => Err(LiveNotePublishError::Busy),
                ACTIVATION_CANCELLED | ACTIVATION_FAULTED => Err(LiveNotePublishError::Cancelled),
                _ => Err(LiveNotePublishError::IdentityExhausted),
            }
        }
    }

    /// Start a fresh input activation and discard any unconsumed events from
    /// the previous one. The writer guard is tried once; contention is retryable
    /// and does not cancel either activation.
    pub fn begin_activation_on_control(&self) -> Result<LiveNoteActivation, LiveNotePublishError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(LiveNotePublishError::Retired);
        }
        if self
            .writer
            .compare_exchange(
                WRITER_IDLE,
                WRITER_CONTROL,
                Ordering::Acquire,
                Ordering::Relaxed,
            )
            .is_err()
        {
            return Err(LiveNotePublishError::Busy);
        }
        let result = self.begin_activation_locked();
        self.writer.store(WRITER_IDLE, Ordering::Release);
        result
    }

    fn begin_activation_locked(&self) -> Result<LiveNoteActivation, LiveNotePublishError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(LiveNotePublishError::Retired);
        }
        let previous = self.activation.load(Ordering::Acquire);
        let previous_epoch = previous >> ACTIVATION_STATE_BITS;
        let Some(epoch) = previous_epoch
            .checked_add(1)
            .filter(|epoch| *epoch <= (u64::MAX >> ACTIVATION_STATE_BITS))
        else {
            let token =
                LiveNoteActivation((previous_epoch << ACTIVATION_STATE_BITS) | ACTIVATION_ACTIVE);
            return Err(self.fault_activation(token, LiveNotePublishError::IdentityExhausted));
        };
        let preparing = epoch << ACTIVATION_STATE_BITS;
        if self
            .activation
            .compare_exchange(previous, preparing, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(if self.retired.load(Ordering::Acquire) {
                LiveNotePublishError::Retired
            } else {
                LiveNotePublishError::Busy
            });
        }
        let tail = self.tail.load(Ordering::Acquire);
        self.head.store(tail, Ordering::Release);
        if self.retired.load(Ordering::Acquire) {
            let _ = self.activation.compare_exchange(
                preparing,
                preparing | ACTIVATION_CANCELLED,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            return Err(LiveNotePublishError::Retired);
        }
        let active = preparing | ACTIVATION_ACTIVE;
        if self
            .activation
            .compare_exchange(preparing, active, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(self.error_for(LiveNoteActivation(active)));
        }
        if self.retired.load(Ordering::Acquire) {
            let _ = self.activation.compare_exchange(
                active,
                preparing | ACTIVATION_CANCELLED,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            return Err(LiveNotePublishError::Retired);
        }
        Ok(LiveNoteActivation(active))
    }

    /// Append one event only for the activation that observed it. Stale native
    /// callbacks cannot fault or write into a reconnected activation.
    pub fn publish(
        &self,
        activation: LiveNoteActivation,
        event: LiveNoteEvent,
    ) -> Result<(), LiveNotePublishError> {
        self.publish_at(activation, event, 0)
    }

    /// Append one event with its monotonic hardware nanosecond timestamp.
    pub fn publish_at(
        &self,
        activation: LiveNoteActivation,
        event: LiveNoteEvent,
        timestamp_ns: u64,
    ) -> Result<(), LiveNotePublishError> {
        self.require_active(activation)?;
        let Some(word) = event.encode() else {
            return Err(self.fault_activation(activation, LiveNotePublishError::InvalidEvent));
        };
        if let Err(observed) = self.writer.compare_exchange(
            WRITER_IDLE,
            WRITER_PRODUCER,
            Ordering::Acquire,
            Ordering::Acquire,
        ) {
            if observed == WRITER_CONTROL {
                return Err(LiveNotePublishError::Busy);
            }
            return Err(self.fault_activation(activation, LiveNotePublishError::ConcurrentProducer));
        }
        let result = self.publish_locked(activation, word, timestamp_ns);
        self.writer.store(WRITER_IDLE, Ordering::Release);
        result
    }

    fn publish_locked(
        &self,
        activation: LiveNoteActivation,
        word: u64,
        timestamp_ns: u64,
    ) -> Result<(), LiveNotePublishError> {
        self.require_active(activation)?;
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        let Some(used) = tail.checked_sub(head) else {
            return Err(self.fault_activation(activation, LiveNotePublishError::IdentityExhausted));
        };
        if used > LIVE_NOTE_INPUT_CAPACITY as u64 {
            return Err(self.fault_activation(activation, LiveNotePublishError::IdentityExhausted));
        }
        if used == LIVE_NOTE_INPUT_CAPACITY as u64 {
            return Err(self.fault_activation(activation, LiveNotePublishError::Full));
        }
        let Some(next) = tail.checked_add(1) else {
            return Err(self.fault_activation(activation, LiveNotePublishError::IdentityExhausted));
        };
        let index = (tail % LIVE_NOTE_INPUT_CAPACITY as u64) as usize;
        // A speculative old reader may overlap slot reuse after rearm. Reading
        // this replacement with Acquire must also observe the new activation;
        // the tail release alone cannot fence that old reader's earlier tail.
        self.timestamps[index].store(timestamp_ns, Ordering::Release);
        self.slots[index].store(word, Ordering::Release);
        self.require_active(activation)?;
        self.tail.store(next, Ordering::Release);
        Ok(())
    }

    /// Cancel only the matching activation. A late cancellation cannot affect
    /// a newer connection on the same input root.
    pub fn cancel_activation(
        &self,
        activation: LiveNoteActivation,
    ) -> Result<(), LiveNotePublishError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(LiveNotePublishError::Retired);
        }
        match self.activation.compare_exchange(
            activation.0,
            (activation.epoch() << ACTIVATION_STATE_BITS) | ACTIVATION_CANCELLED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => Ok(()),
            Err(_) => Err(self.error_for(activation)),
        }
    }

    /// Retire the entire root permanently. Reconnection requires a new root.
    pub fn cancel(&self) {
        self.retired.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.retired.load(Ordering::Acquire)
            || Self::state(self.activation.load(Ordering::Acquire)) != ACTIVATION_ACTIVE
    }

    pub fn rejected(&self) -> bool {
        Self::state(self.activation.load(Ordering::Acquire)) == ACTIVATION_FAULTED
    }

    pub fn activation_rejected(&self, activation: LiveNoteActivation) -> bool {
        self.activation.load(Ordering::Acquire)
            == ((activation.epoch() << ACTIVATION_STATE_BITS) | ACTIVATION_FAULTED)
    }

    pub fn same_current_activation(&self, activation: LiveNoteActivation) -> bool {
        !self.retired.load(Ordering::Acquire)
            && self.activation.load(Ordering::Acquire) == activation.0
    }

    /// Copy at most 128 committed events into `out` without advancing the queue
    /// head or zero-initializing the 128-slot arrays when idle (`available == 0`).
    /// Returns the number of events written into `out`.
    pub fn snapshot_into(&self, out: &mut LiveNoteBatch) -> Result<usize, LiveNotePublishError> {
        let raw = self.activation.load(Ordering::Acquire);
        let activation = LiveNoteActivation(raw);
        self.require_active(activation)?;
        let start = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        self.require_active(activation)?;
        let Some(available) = tail.checked_sub(start) else {
            return Err(self.fault_activation(activation, LiveNotePublishError::IdentityExhausted));
        };
        if available > LIVE_NOTE_INPUT_CAPACITY as u64 {
            return Err(self.fault_activation(activation, LiveNotePublishError::IdentityExhausted));
        }
        let len = match usize::try_from(available.min(LIVE_NOTE_BATCH_CAPACITY as u64)) {
            Ok(len) => len,
            Err(_) => {
                return Err(
                    self.fault_activation(activation, LiveNotePublishError::IdentityExhausted)
                );
            }
        };
        let Some(end) = start.checked_add(len as u64) else {
            return Err(self.fault_activation(activation, LiveNotePublishError::IdentityExhausted));
        };
        for offset in 0..len {
            let index = ((start + offset as u64) % LIVE_NOTE_INPUT_CAPACITY as u64) as usize;
            let word = self.slots[index].load(Ordering::Acquire);
            let timestamp_ns = self.timestamps[index].load(Ordering::Acquire);
            self.require_active(activation)?;
            let Some(event) = LiveNoteEvent::decode(word) else {
                return Err(
                    self.fault_activation(activation, LiveNotePublishError::IdentityExhausted)
                );
            };
            out.events[offset] = event;
            out.timestamps[offset] = timestamp_ns;
        }
        self.require_active(activation)?;
        out.len = len;
        out.activation = activation;
        out.start = start;
        out.end = end;
        Ok(len)
    }

    /// Return `Ok(None)` without initializing a `LiveNoteBatch` on the stack
    /// when the queue is empty; otherwise populate and return the batch.
    pub fn snapshot_non_empty(&self) -> Result<Option<LiveNoteBatch>, LiveNotePublishError> {
        let raw = self.activation.load(Ordering::Acquire);
        let activation = LiveNoteActivation(raw);
        self.require_active(activation)?;
        let start = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        self.require_active(activation)?;
        if tail == start {
            return Ok(None);
        }
        self.snapshot().map(Some)
    }

    /// Copy at most 128 committed events without advancing the queue head.
    /// A final activation check rejects mixed snapshots across reconnects.
    pub fn snapshot(&self) -> Result<LiveNoteBatch, LiveNotePublishError> {
        let mut batch = LiveNoteBatch {
            events: [LiveNoteEvent::AllNotesOff; LIVE_NOTE_BATCH_CAPACITY],
            timestamps: [0; LIVE_NOTE_BATCH_CAPACITY],
            len: 0,
            activation: LiveNoteActivation(0),
            start: 0,
            end: 0,
        };
        self.snapshot_into(&mut batch)?;
        Ok(batch)
    }

    /// Acknowledge a prefix of one activation's snapshot. Old acknowledgements
    /// never fault or move the head of a newer activation.
    pub fn commit(
        &self,
        batch: &LiveNoteBatch,
        consumed: usize,
    ) -> Result<(), LiveNotePublishError> {
        self.require_active(batch.activation)?;
        if consumed > batch.len || batch.len > LIVE_NOTE_BATCH_CAPACITY {
            return Err(self.fault_activation(batch.activation, LiveNotePublishError::StaleCommit));
        }
        if consumed == 0 {
            return Ok(());
        }
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        self.require_active(batch.activation)?;
        if head != batch.start
            || batch.end < batch.start
            || batch.end > tail
            || batch.end - batch.start != batch.len as u64
        {
            return Err(self.fault_activation(batch.activation, LiveNotePublishError::StaleCommit));
        }
        let Some(next_head) = batch.start.checked_add(consumed as u64) else {
            return Err(self.fault_activation(batch.activation, LiveNotePublishError::StaleCommit));
        };
        if self
            .head
            .compare_exchange(batch.start, next_head, Ordering::Release, Ordering::Relaxed)
            .is_err()
        {
            self.require_active(batch.activation)?;
            return Err(self.fault_activation(batch.activation, LiveNotePublishError::StaleCommit));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(pitch: u8, velocity: u8) -> LiveNoteEvent {
        LiveNoteEvent::NoteOn {
            channel: 2,
            pitch,
            velocity,
        }
    }

    fn push(input: &LiveNoteInput, event: LiveNoteEvent) -> Result<(), LiveNotePublishError> {
        let activation = input.current_activation_on_control()?;
        input.publish(activation, event)
    }

    #[test]
    fn preserves_exact_velocity_order_and_short_note_pairs() {
        let input = LiveNoteInput::default();
        push(&input, on(60, 37)).unwrap();
        push(
            &input,
            LiveNoteEvent::NoteOff {
                channel: 2,
                pitch: 60,
                velocity: 9,
            },
        )
        .unwrap();
        push(&input, on(64, 121)).unwrap();

        let batch = input.snapshot().unwrap();
        assert_eq!(
            batch.events(),
            &[
                on(60, 37),
                LiveNoteEvent::NoteOff {
                    channel: 2,
                    pitch: 60,
                    velocity: 9
                },
                on(64, 121)
            ]
        );
    }

    #[test]
    fn packed_event_round_trips_all_boundary_fields_without_overlap() {
        let input = LiveNoteInput::default();
        let mut expected = Vec::new();
        for channel in [0, 15] {
            for pitch in [0, 127] {
                for velocity in [1, 127] {
                    let event = LiveNoteEvent::NoteOn {
                        channel,
                        pitch,
                        velocity,
                    };
                    assert_eq!(LiveNoteEvent::decode(event.encode().unwrap()), Some(event));
                    push(&input, event).unwrap();
                    expected.push(event);
                }
                for velocity in [0, 127] {
                    let event = LiveNoteEvent::NoteOff {
                        channel,
                        pitch,
                        velocity,
                    };
                    assert_eq!(LiveNoteEvent::decode(event.encode().unwrap()), Some(event));
                    push(&input, event).unwrap();
                    expected.push(event);
                }
            }
        }
        let batch = input.snapshot().unwrap();
        assert_eq!(batch.events(), expected.as_slice());
    }

    #[test]
    fn snapshot_can_be_retried_without_consuming_then_commit_turns_over_slots() {
        let input = LiveNoteInput::default();
        for pitch in 0..LIVE_NOTE_BATCH_CAPACITY as u8 {
            push(&input, on(pitch, 100)).unwrap();
        }
        let first = input.snapshot().unwrap();
        let retry = input.snapshot().unwrap();
        assert_eq!(first.events(), retry.events());
        assert_eq!(first.start, retry.start);
        assert_eq!(first.end, retry.end);
        input.commit(&first, first.len).unwrap();
        for pitch in 0..LIVE_NOTE_BATCH_CAPACITY as u8 {
            push(&input, on(pitch, 90)).unwrap();
        }
        let next = input.snapshot().unwrap();
        assert_eq!(next.len, LIVE_NOTE_BATCH_CAPACITY);
        assert_eq!(next.events()[0], on(0, 90));
    }

    #[test]
    fn partial_commit_leaves_the_exact_suffix_for_the_next_snapshot() {
        let input = LiveNoteInput::default();
        push(&input, on(60, 100)).unwrap();
        push(&input, on(61, 101)).unwrap();
        push(&input, on(62, 102)).unwrap();

        let first = input.snapshot().unwrap();
        input.commit(&first, 1).unwrap();
        let suffix = input.snapshot().unwrap();
        assert_eq!(suffix.events(), &[on(61, 101), on(62, 102)]);
        input.commit(&suffix, 0).unwrap();
        assert_eq!(input.snapshot().unwrap().events(), suffix.events());
        input.commit(&suffix, suffix.len).unwrap();
        assert!(input.snapshot().unwrap().is_empty());
    }

    #[test]
    fn full_queue_cancels_even_when_the_rejected_event_is_a_note_off() {
        let input = LiveNoteInput::default();
        let activation = input.current_activation_on_control().unwrap();
        for pitch in 0..LIVE_NOTE_INPUT_CAPACITY {
            input
                .publish(activation, on((pitch % 128) as u8, 100))
                .unwrap();
        }
        assert_eq!(
            input.publish(
                activation,
                LiveNoteEvent::NoteOff {
                    channel: 0,
                    pitch: 60,
                    velocity: 0
                }
            ),
            Err(LiveNotePublishError::Full)
        );
        assert!(input.rejected());
        assert!(input.is_cancelled());
        assert_eq!(input.snapshot(), Err(LiveNotePublishError::Cancelled));
    }

    #[test]
    fn invalid_payload_cancels_and_rejects_late_note_offs() {
        let input = LiveNoteInput::default();
        let activation = input.current_activation_on_control().unwrap();
        assert_eq!(
            input.publish(activation, on(60, 0)),
            Err(LiveNotePublishError::InvalidEvent)
        );
        assert!(input.rejected());
        assert!(input.is_cancelled());
        assert_eq!(
            input.publish(
                activation,
                LiveNoteEvent::NoteOff {
                    channel: 2,
                    pitch: 60,
                    velocity: 0,
                }
            ),
            Err(LiveNotePublishError::Cancelled)
        );
    }

    #[test]
    fn overlapping_producer_fails_closed_without_waiting() {
        let input = LiveNoteInput::default();
        let activation = input.current_activation_on_control().unwrap();
        input.writer.store(WRITER_PRODUCER, Ordering::Relaxed);
        assert_eq!(
            input.publish(activation, on(60, 100)),
            Err(LiveNotePublishError::ConcurrentProducer)
        );
        assert!(input.is_cancelled());
        assert!(input.rejected());
    }

    #[test]
    fn stale_duplicate_commit_cancels_instead_of_skipping_events() {
        let input = LiveNoteInput::default();
        push(&input, on(60, 100)).unwrap();
        let first = input.snapshot().unwrap();
        input.commit(&first, 1).unwrap();
        assert_eq!(
            input.commit(&first, 1),
            Err(LiveNotePublishError::StaleCommit)
        );
        assert!(input.is_cancelled());
    }

    #[test]
    fn all_notes_off_is_ordered_as_a_distinct_event() {
        let input = LiveNoteInput::default();
        push(&input, on(60, 100)).unwrap();
        push(&input, LiveNoteEvent::AllNotesOff).unwrap();
        let batch = input.snapshot().unwrap();
        assert_eq!(batch.events(), &[on(60, 100), LiveNoteEvent::AllNotesOff]);
    }

    #[test]
    fn reactivation_discards_old_prefix_and_stale_calls_cannot_affect_new_epoch() {
        let input = LiveNoteInput::default();
        let old = input.current_activation_on_control().unwrap();
        input.publish(old, on(60, 100)).unwrap();
        let old_batch = input.snapshot().unwrap();

        let fresh = input.begin_activation_on_control().unwrap();
        assert_eq!(fresh.epoch(), old.epoch() + 1);
        assert_eq!(
            input.publish(
                old,
                LiveNoteEvent::NoteOff {
                    channel: 2,
                    pitch: 60,
                    velocity: 0,
                }
            ),
            Err(LiveNotePublishError::StaleActivation)
        );
        assert_eq!(
            input.publish(old, on(61, 0)),
            Err(LiveNotePublishError::StaleActivation)
        );
        assert_eq!(
            input.cancel_activation(old),
            Err(LiveNotePublishError::StaleActivation)
        );
        assert_eq!(
            input.fail_activation(old),
            Err(LiveNotePublishError::StaleActivation)
        );
        assert_eq!(
            input.commit(&old_batch, 1),
            Err(LiveNotePublishError::StaleActivation)
        );
        assert!(!input.rejected());
        assert!(!input.is_cancelled());
        assert!(input.same_current_activation(fresh));

        input.publish(fresh, on(64, 127)).unwrap();
        assert_eq!(input.snapshot().unwrap().events(), &[on(64, 127)]);
    }

    #[test]
    fn busy_reactivation_is_retryable_and_does_not_cancel_current_activation() {
        let input = LiveNoteInput::default();
        let current = input.current_activation_on_control().unwrap();
        input.writer.store(WRITER_CONTROL, Ordering::Relaxed);
        assert_eq!(
            input.begin_activation_on_control(),
            Err(LiveNotePublishError::Busy)
        );
        assert!(input.same_current_activation(current));
        assert!(!input.is_cancelled());
        input.writer.store(WRITER_IDLE, Ordering::Relaxed);
        let fresh = input.begin_activation_on_control().unwrap();
        assert_eq!(fresh.epoch(), current.epoch() + 1);
    }

    #[test]
    fn control_contention_during_publish_never_faults_as_concurrent_producer() {
        let input = std::sync::Arc::new(LiveNoteInput::default());
        let token = input.current_activation_on_control().unwrap();

        // Direct deterministic check while WRITER_CONTROL is held.
        input.writer.store(WRITER_CONTROL, Ordering::Release);
        assert_eq!(
            input.publish_at(token, on(60, 100), 1_000),
            Err(LiveNotePublishError::Busy)
        );
        assert!(!input.rejected());
        assert!(!input.is_cancelled());
        assert!(input.same_current_activation(token));
        input.writer.store(WRITER_IDLE, Ordering::Release);

        // Concurrent toggling of WRITER_CONTROL <-> WRITER_IDLE against a single
        // producer must only yield Ok, Full, or Busy — never ConcurrentProducer.
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let control_input = std::sync::Arc::clone(&input);
        let control_stop = std::sync::Arc::clone(&stop);
        let control = std::thread::spawn(move || {
            while !control_stop.load(Ordering::Relaxed) {
                if control_input
                    .writer
                    .compare_exchange(
                        WRITER_IDLE,
                        WRITER_CONTROL,
                        Ordering::Acquire,
                        Ordering::Relaxed,
                    )
                    .is_ok()
                {
                    control_input.writer.store(WRITER_IDLE, Ordering::Release);
                }
            }
        });

        let mut published = 0usize;
        for i in 0..5_000_u64 {
            match input.publish_at(token, on(60, 100), i) {
                Ok(()) => {
                    published += 1;
                    if published >= 64 {
                        let batch = input.snapshot().unwrap();
                        let count = batch.events().len();
                        input.commit(&batch, count).unwrap();
                        published = 0;
                    }
                }
                Err(LiveNotePublishError::Busy) => {}
                Err(other) => {
                    panic!("unexpected publish error under control contention: {other:?}")
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        control.join().unwrap();
        assert!(!input.rejected());
        assert!(!input.is_cancelled());
        assert!(input.same_current_activation(token));
    }

    #[test]
    fn whole_root_cancellation_is_terminal_across_activation_changes() {
        let input = LiveNoteInput::default();
        let current = input.current_activation_on_control().unwrap();
        input.cancel_activation(current).unwrap();
        input.begin_activation_on_control().unwrap();
        input.cancel();
        assert_eq!(
            input.begin_activation_on_control(),
            Err(LiveNotePublishError::Retired)
        );
        assert_eq!(
            input.current_activation_on_control(),
            Err(LiveNotePublishError::Retired)
        );
        assert!(input.is_cancelled());
    }

    #[test]
    fn control_change_and_monotonic_timestamps_survive_burst_snapshot_and_commit() {
        let input = LiveNoteInput::default();
        let token = input.current_activation_on_control().unwrap();
        let events = [
            (
                LiveNoteEvent::NoteOn {
                    channel: 2,
                    pitch: 60,
                    velocity: 100,
                },
                1_000_000_u64,
            ),
            (
                LiveNoteEvent::ControlChange {
                    channel: 2,
                    cc: 64,
                    value: 127,
                },
                1_500_000_u64,
            ),
            (
                LiveNoteEvent::ControlChange {
                    channel: 2,
                    cc: 11,
                    value: 92,
                },
                2_000_000_u64,
            ),
            (
                LiveNoteEvent::ControlChange {
                    channel: 2,
                    cc: 74,
                    value: 64,
                },
                2_000_000_u64,
            ),
            (
                LiveNoteEvent::NoteOff {
                    channel: 2,
                    pitch: 60,
                    velocity: 0,
                },
                2_500_000_u64,
            ),
            (
                LiveNoteEvent::ControlChange {
                    channel: 2,
                    cc: 64,
                    value: 0,
                },
                3_000_000_u64,
            ),
        ];
        for (event, ts) in events {
            input.publish_at(token, event, ts).unwrap();
        }
        let batch = input.snapshot().unwrap();
        assert_eq!(batch.events().len(), events.len());
        assert_eq!(
            batch.timestamps(),
            &[
                1_000_000, 1_500_000, 2_000_000, 2_000_000, 2_500_000, 3_000_000
            ]
        );
        assert!(batch.timestamps().windows(2).all(|w| w[0] <= w[1]));
        input.commit(&batch, events.len()).unwrap();
        assert!(input.snapshot().unwrap().is_empty());

        // Out-of-range ControlChange faults the activation cleanly.
        assert_eq!(
            input.publish_at(
                token,
                LiveNoteEvent::ControlChange {
                    channel: 2,
                    cc: 128,
                    value: 0,
                },
                4_000_000,
            ),
            Err(LiveNotePublishError::InvalidEvent)
        );
    }

    #[test]
    fn mpe_note_pitch_bend_and_timbre_roundtrip_and_refuse_out_of_range() {
        for &(ch, pitch, cents) in &[
            (0_u8, 0_u8, -9600_i16),
            (0, 60, -5000),
            (0, 0, -4800),
            (1, 60, 0),
            (15, 127, 4800),
            (15, 60, 5000),
            (15, 127, 9600),
            (7, 64, -1234),
            (14, 72, 2345),
        ] {
            let ev = LiveNoteEvent::NotePitchBend {
                channel: ch,
                pitch,
                cents,
            };
            assert_eq!(LiveNoteEvent::decode(ev.encode().unwrap()), Some(ev));
        }
        assert!(
            LiveNoteEvent::NotePitchBend {
                channel: 1,
                pitch: 60,
                cents: 9601,
            }
            .encode()
            .is_none()
        );
        assert!(
            LiveNoteEvent::NotePitchBend {
                channel: 1,
                pitch: 60,
                cents: -9601,
            }
            .encode()
            .is_none()
        );
        for &(ch, pitch, value) in &[(1_u8, 60_u8, 0_u8), (15, 127, 127), (4, 48, 74)] {
            let ev = LiveNoteEvent::NoteTimbre {
                channel: ch,
                pitch,
                value,
            };
            assert_eq!(LiveNoteEvent::decode(ev.encode().unwrap()), Some(ev));
        }
        assert!(
            LiveNoteEvent::NoteTimbre {
                channel: 1,
                pitch: 60,
                value: 128,
            }
            .encode()
            .is_none()
        );
    }
}
