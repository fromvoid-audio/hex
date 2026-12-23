//! Wait-free, lock-free SPSC MIDI output rings and audio-thread producer.
use super::protocol::{
    EncodedMidiMessage, OUTPUT_NORMAL_CAPACITY, OUTPUT_PRIORITY_CAPACITY, OutputEnqueueResult,
    TimestampedOutputMessage,
};
use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
};

struct OutputSlot {
    activation: AtomicU64,
    sequence: AtomicU64,
    timestamp_ns: AtomicU64,
    packed: AtomicU32,
}

impl OutputSlot {
    pub(super) fn new() -> Self {
        Self {
            activation: AtomicU64::new(0),
            sequence: AtomicU64::new(0),
            timestamp_ns: AtomicU64::new(0),
            packed: AtomicU32::new(0),
        }
    }

    fn write(
        &self,
        activation: u64,
        sequence: u64,
        timestamp_ns: u64,
        message: EncodedMidiMessage,
    ) {
        self.activation.store(activation, Ordering::Relaxed);
        self.sequence.store(sequence, Ordering::Relaxed);
        self.timestamp_ns.store(timestamp_ns, Ordering::Relaxed);
        self.packed.store(message.pack(), Ordering::Relaxed);
    }

    fn read(&self) -> QueuedOutputItem {
        QueuedOutputItem {
            activation: self.activation.load(Ordering::Relaxed),
            sequence: self.sequence.load(Ordering::Relaxed),
            timestamp_ns: self.timestamp_ns.load(Ordering::Relaxed),
            message: EncodedMidiMessage::unpack(self.packed.load(Ordering::Relaxed)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct QueuedOutputItem {
    pub(super) activation: u64,
    pub(super) sequence: u64,
    pub(super) timestamp_ns: u64,
    pub(super) message: EncodedMidiMessage,
}

pub(super) struct OutputRing<const N: usize> {
    slots: Box<[OutputSlot; N]>,
    head: AtomicUsize,
    tail: AtomicUsize,
}

impl<const N: usize> OutputRing<N> {
    pub(super) fn new() -> Self {
        debug_assert!(N.is_power_of_two());
        Self {
            slots: Box::new(std::array::from_fn(|_| OutputSlot::new())),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    pub(super) fn push(
        &self,
        activation: u64,
        sequence: u64,
        timestamp_ns: u64,
        message: EncodedMidiMessage,
    ) -> bool {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail.wrapping_sub(head) >= N {
            return false;
        }
        self.slots[tail & (N - 1)].write(activation, sequence, timestamp_ns, message);
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        true
    }

    pub(super) fn peek(&self) -> Option<QueuedOutputItem> {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        Some(self.slots[head & (N - 1)].read())
    }

    pub(super) fn pop(&self) -> Option<QueuedOutputItem> {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        let item = self.slots[head & (N - 1)].read();
        self.head.store(head.wrapping_add(1), Ordering::Release);
        Some(item)
    }

    pub(super) fn discard_all(&self) {
        let tail = self.tail.load(Ordering::Acquire);
        self.head.store(tail, Ordering::Release);
    }

    pub(super) fn is_empty(&self) -> bool {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        head == tail
    }

    pub(super) fn available(&self) -> usize {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        N.saturating_sub(tail.wrapping_sub(head))
    }
}

pub(super) struct SharedOutputHandoff {
    pub(super) normal: OutputRing<OUTPUT_NORMAL_CAPACITY>,
    pub(super) priority: OutputRing<OUTPUT_PRIORITY_CAPACITY>,
    pub(super) active_activation: AtomicU64,
    pub(super) next_sequence: AtomicU64,
    pub(super) stop_epoch: AtomicU64,
    pub(super) stop_activation: AtomicU64,
    pub(super) panic_cleanup_activation: AtomicU64,
    normal_overflow_count: AtomicU64,
    pub(super) closed: AtomicBool,
}

impl SharedOutputHandoff {
    pub(super) fn new() -> Self {
        Self {
            normal: OutputRing::new(),
            priority: OutputRing::new(),
            active_activation: AtomicU64::new(0),
            next_sequence: AtomicU64::new(0),
            stop_epoch: AtomicU64::new(0),
            stop_activation: AtomicU64::new(0),
            panic_cleanup_activation: AtomicU64::new(0),
            normal_overflow_count: AtomicU64::new(0),
            closed: AtomicBool::new(false),
        }
    }

    pub(super) fn has_pending_work(&self, handled_stop_epoch: u64, retry_pending: bool) -> bool {
        self.stop_epoch.load(Ordering::Acquire) != handled_stop_epoch
            || self.panic_cleanup_activation.load(Ordering::Acquire) != 0
            || (!retry_pending && (!self.normal.is_empty() || !self.priority.is_empty()))
    }
}

/// Wait-free, allocation-free, single-producer handle for sending timestamped
/// MIDI events and priority Stop requests to the control [`OutputWorker`].
///
/// Safe to hold and call inside real-time audio callbacks: performs only atomic
/// operations and never allocates, locks a mutex, or invokes OS syscalls.
///
/// This handle is `Send` (so control can move it onto one audio callback owner)
/// and `!Sync`, and mutating operations require `&mut self` to enforce the
/// single-producer SPSC ring invariant at compile time. Control's
/// [`OutputWorker`] retains a strong reference to the underlying ring storage
/// so returning or dropping [`OutputProducer`] while [`OutputWorker`] is alive
/// never deallocates on the audio thread.
pub struct OutputProducer {
    pub(super) shared: Arc<SharedOutputHandoff>,
    pub(super) _not_sync: PhantomData<Cell<()>>,
}

impl std::fmt::Debug for OutputProducer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputProducer")
            .field("active_activation", &self.active_activation())
            .finish()
    }
}

impl OutputProducer {
    pub(super) fn new(shared: Arc<SharedOutputHandoff>) -> Self {
        Self {
            shared,
            _not_sync: PhantomData,
        }
    }

    /// Returns the currently active output activation generation (`0` if
    /// disconnected or shut down).
    pub fn active_activation(&self) -> u64 {
        if self.shared.closed.load(Ordering::Acquire) {
            return 0;
        }
        self.shared.active_activation.load(Ordering::Acquire)
    }

    /// Cumulative count of ordinary messages dropped because the normal output
    /// ring was full.
    pub fn overflow_count(&self) -> u64 {
        self.shared.normal_overflow_count.load(Ordering::Relaxed)
    }

    /// Wait-free lower bound on free slots currently available in the normal
    /// output ring. Because `OutputProducer` is the sole SPSC producer, at
    /// least this many consecutive `try_send` calls will fit without overflow.
    pub fn normal_available(&self) -> usize {
        self.shared.normal.available()
    }

    /// Wait-free, allocation-free, syscall-free enqueue of one timestamped MIDI
    /// message for `activation`.
    pub fn try_send(
        &mut self,
        activation: u64,
        event: TimestampedOutputMessage,
    ) -> OutputEnqueueResult {
        let encoded = match event.message.encode() {
            Ok(encoded) => encoded,
            Err(error) => return OutputEnqueueResult::InvalidMessage(error),
        };
        if self.shared.closed.load(Ordering::Acquire) {
            return OutputEnqueueResult::Disconnected;
        }
        let current = self.shared.active_activation.load(Ordering::Acquire);
        if current == 0 {
            return OutputEnqueueResult::Disconnected;
        }
        if activation == 0 || activation != current {
            return OutputEnqueueResult::StaleActivation;
        }
        let seq = self.shared.next_sequence.fetch_add(1, Ordering::Relaxed) + 1;
        if self
            .shared
            .normal
            .push(activation, seq, event.timestamp_ns, encoded)
        {
            return OutputEnqueueResult::Queued;
        }
        if event.message.is_note_off_or_release() {
            if self
                .shared
                .priority
                .push(activation, seq, event.timestamp_ns, encoded)
            {
                return OutputEnqueueResult::QueuedPriority;
            }
            self.shared
                .panic_cleanup_activation
                .store(activation, Ordering::Release);
            return OutputEnqueueResult::PriorityOverflowCleanupLatched;
        }
        self.shared
            .normal_overflow_count
            .fetch_add(1, Ordering::Relaxed);
        OutputEnqueueResult::Overflowed
    }

    /// Wait-free, allocation-free, syscall-free priority Stop / panic cleanup
    /// request.
    ///
    /// Remains effective even when both event rings are 100% full: the worker
    /// immediately discards queued pending messages and releases every sounding
    /// note and held sustain pedal on the active endpoint.
    pub fn request_stop(&mut self, activation: u64) -> OutputEnqueueResult {
        if self.shared.closed.load(Ordering::Acquire) {
            return OutputEnqueueResult::Disconnected;
        }
        let current = self.shared.active_activation.load(Ordering::Acquire);
        if current == 0 {
            return OutputEnqueueResult::Disconnected;
        }
        if activation == 0 || activation != current {
            return OutputEnqueueResult::StaleActivation;
        }
        self.shared
            .stop_activation
            .store(activation, Ordering::Release);
        self.shared.stop_epoch.fetch_add(1, Ordering::AcqRel);
        OutputEnqueueResult::QueuedPriority
    }
}
