//! Shared atomic diagnostics, submitted-block tracking, and SPSC endpoint halves.

use super::types::{
    CLAP_BRIDGE_MAX_SLOT_CAPACITY, ClapBridgeConfig, ClapBridgeDiagnosticsSnapshot,
    ClapBridgeOutputEvents, ClapBridgeRequest, ClapBridgeResponse, ClapBridgeSlot,
    ClapLatencyReport, ClapResponseStatus, ClapWorkerResult, SENTINEL_OUTPUT_EVENT, TransportEvent,
};
use super::worker::execute_slot;
use hex_plugin_host::clap::{CLAP_MAX_OUTPUT_EVENTS, ClapDrainLedger, ClapOutputEvent};
use rtrb::{Consumer, Producer, PushError, RingBuffer};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};
use std::thread::Thread;

pub(super) struct ClapBridgeShared {
    pub(super) active_generation: AtomicU64,
    pub(super) shutdown_requested: AtomicBool,
    pub(super) signal_epoch: AtomicU64,
    pub(super) worker_parked: AtomicBool,
    pub(super) blocks_submitted: AtomicU64,
    pub(super) blocks_completed: AtomicU64,
    pub(super) worker_processed: AtomicU64,
    pub(super) underruns: AtomicU64,
    pub(super) stale_dropped: AtomicU64,
    pub(super) faults: AtomicU64,
    pub(super) worker_thread: OnceLock<Thread>,
}

impl ClapBridgeShared {
    pub(super) fn new(generation: u64) -> Self {
        Self {
            active_generation: AtomicU64::new(generation),
            shutdown_requested: AtomicBool::new(false),
            signal_epoch: AtomicU64::new(0),
            worker_parked: AtomicBool::new(false),
            blocks_submitted: AtomicU64::new(0),
            blocks_completed: AtomicU64::new(0),
            worker_processed: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            stale_dropped: AtomicU64::new(0),
            faults: AtomicU64::new(0),
            worker_thread: OnceLock::new(),
        }
    }

    pub(super) fn snapshot(&self) -> ClapBridgeDiagnosticsSnapshot {
        ClapBridgeDiagnosticsSnapshot {
            active_generation: self.active_generation.load(Ordering::Acquire),
            blocks_submitted: self.blocks_submitted.load(Ordering::Relaxed),
            blocks_completed: self.blocks_completed.load(Ordering::Relaxed),
            worker_processed: self.worker_processed.load(Ordering::Relaxed),
            underruns: self.underruns.load(Ordering::Relaxed),
            stale_dropped: self.stale_dropped.load(Ordering::Relaxed),
            faults: self.faults.load(Ordering::Relaxed),
        }
    }

    /// Wait-free, syscall-free signal called strictly from the audio callback thread
    /// after pushing a block or discontinuity marker into `to_worker`.
    #[inline]
    pub(super) fn signal_work_on_callback(&self) {
        self.signal_epoch.fetch_add(1, Ordering::Release);
    }

    /// Control-side wake used exclusively during shutdown/Drop so a parked worker
    /// exits immediately. Never call from an audio callback thread.
    pub(super) fn unpark_for_shutdown_on_control(&self) {
        self.worker_parked.store(false, Ordering::SeqCst);
        if let Some(thread) = self.worker_thread.get() {
            thread.unpark();
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SubmittedBlockMeta {
    pub(super) sequence: u64,
    pub(super) sample_position: u64,
    pub(super) frame_count: usize,
}

pub(super) struct SubmittedRing {
    entries: [SubmittedBlockMeta; CLAP_BRIDGE_MAX_SLOT_CAPACITY],
    head: usize,
    len: usize,
    capacity: usize,
}

impl SubmittedRing {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            entries: [SubmittedBlockMeta::default(); CLAP_BRIDGE_MAX_SLOT_CAPACITY],
            head: 0,
            len: 0,
            capacity: capacity.min(CLAP_BRIDGE_MAX_SLOT_CAPACITY),
        }
    }

    pub(super) fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    pub(super) fn is_full(&self) -> bool {
        self.len >= self.capacity
    }

    pub(super) fn peek(&self) -> Option<SubmittedBlockMeta> {
        if self.len == 0 {
            return None;
        }
        Some(self.entries[self.head])
    }

    pub(super) fn push(&mut self, meta: SubmittedBlockMeta) -> bool {
        if self.len >= self.capacity {
            return false;
        }
        let idx = (self.head + self.len) % self.capacity;
        self.entries[idx] = meta;
        self.len += 1;
        true
    }

    pub(super) fn pop(&mut self) -> Option<SubmittedBlockMeta> {
        if self.len == 0 {
            return None;
        }
        let entry = self.entries[self.head];
        self.head = (self.head + 1) % self.capacity;
        self.len -= 1;
        Some(entry)
    }
}

pub(super) struct ActiveEndpoint {
    pub(super) config: ClapBridgeConfig,
    pub(super) latency: ClapLatencyReport,
    pub(super) generation: u64,
    pub(super) initial_generation: u64,
    pub(super) next_sequence: u64,
    pub(super) sample_position: u64,
    pub(super) current_sample_rate: u32,
    pub(super) primed_for_gen: bool,
    pub(super) stopped: bool,
    pub(super) paused: bool,
    pub(super) draining_tail: bool,
    pub(super) drain_exhausted: bool,
    pub(super) drain_declick_engaged: bool,
    pub(super) faulted: bool,
    pub(super) last_fault_status: ClapResponseStatus,
    pub(super) pending_discontinuity: Option<TransportEvent>,
    pub(super) drain_ledger: ClapDrainLedger,
    pub(super) submitted: SubmittedRing,
    pub(super) out_fifo_left: Vec<f32>,
    pub(super) out_fifo_right: Vec<f32>,
    pub(super) out_fifo_head: usize,
    pub(super) out_fifo_len: usize,
    pub(super) out_fifo_events: Box<[ClapOutputEvent]>,
    pub(super) out_fifo_events_len: usize,
    pub(super) out_fifo_last_status: ClapResponseStatus,
    pub(super) free_slots: [Option<Box<ClapBridgeSlot>>; CLAP_BRIDGE_MAX_SLOT_CAPACITY],
    pub(super) free_len: usize,
    pub(super) slot_capacity: usize,
    pub(super) to_worker: Producer<Box<ClapBridgeSlot>>,
    pub(super) from_worker: Consumer<Box<ClapBridgeSlot>>,
    pub(super) retire_to_control: Producer<Box<ClapBridgeSlot>>,
    pub(super) recycle_from_control: Consumer<Box<ClapBridgeSlot>>,
    pub(super) shared: Arc<ClapBridgeShared>,
}

impl ActiveEndpoint {
    pub(super) fn new(
        config: ClapBridgeConfig,
        latency: ClapLatencyReport,
        generation: u64,
        drop_counter: Option<Arc<AtomicUsize>>,
    ) -> (Box<Self>, ClapBridgeWorkerEndpoint, ActiveEndpointControl) {
        let cap = config.slot_capacity;
        let (to_worker, worker_rx) = RingBuffer::new(cap);
        let (worker_tx, from_worker) = RingBuffer::new(cap);
        let (retire_to_control, retire_from_callback) = RingBuffer::new(cap);
        let (recycle_to_callback, recycle_from_control) = RingBuffer::new(cap);
        let shared = Arc::new(ClapBridgeShared::new(generation));

        let mut free_slots: [Option<Box<ClapBridgeSlot>>; CLAP_BRIDGE_MAX_SLOT_CAPACITY] =
            std::array::from_fn(|_| None);
        for slot in free_slots.iter_mut().take(cap) {
            *slot = Some(ClapBridgeSlot::new(drop_counter.clone()));
        }

        let callback_endpoint = Box::new(Self {
            config,
            latency,
            generation,
            initial_generation: generation,
            next_sequence: 1,
            sample_position: 0,
            current_sample_rate: config.sample_rate,
            primed_for_gen: false,
            stopped: false,
            paused: false,
            draining_tail: false,
            drain_exhausted: false,
            drain_declick_engaged: false,
            faulted: false,
            last_fault_status: ClapResponseStatus::Ok,
            pending_discontinuity: None,
            drain_ledger: ClapDrainLedger::new(config.tail_frames),
            submitted: SubmittedRing::new(cap),
            out_fifo_left: vec![0.0; config.max_block_frames.saturating_mul(2)],
            out_fifo_right: vec![0.0; config.max_block_frames.saturating_mul(2)],
            out_fifo_head: 0,
            out_fifo_len: 0,
            out_fifo_events: vec![SENTINEL_OUTPUT_EVENT; CLAP_MAX_OUTPUT_EVENTS * 2]
                .into_boxed_slice(),
            out_fifo_events_len: 0,
            out_fifo_last_status: ClapResponseStatus::Ok,
            free_slots,
            free_len: cap,
            slot_capacity: cap,
            to_worker,
            from_worker,
            retire_to_control,
            recycle_from_control,
            shared: Arc::clone(&shared),
        });

        let worker_endpoint = ClapBridgeWorkerEndpoint {
            generation,
            from_callback: worker_rx,
            to_callback: worker_tx,
            shared: Arc::clone(&shared),
        };

        let control_endpoint = ActiveEndpointControl {
            config,
            latency,
            initial_generation: generation,
            retire_from_callback,
            recycle_to_callback,
            shared,
        };

        (callback_endpoint, worker_endpoint, control_endpoint)
    }

    pub(super) fn pop_free_slot(&mut self) -> Option<Box<ClapBridgeSlot>> {
        if self.free_len == 0 {
            return None;
        }
        self.free_len -= 1;
        self.free_slots[self.free_len].take()
    }

    pub(super) fn push_free_slot(&mut self, slot: Box<ClapBridgeSlot>) {
        if self.free_len < self.slot_capacity {
            self.free_slots[self.free_len] = Some(slot);
            self.free_len += 1;
        } else {
            // Unreachable under the conservation invariant; fall back to retire ring
            // so a slot never drops on the audio callback thread.
            let _ = self.retire_to_control.push(slot);
        }
    }

    /// Route a stale-generation slot to `retire_to_control` when safe, or recycle it
    /// locally if control has not pumped yet and no other free slot remains.
    /// Never drops a slot on the audio callback thread.
    pub(super) fn route_stale_slot(&mut self, slot: Box<ClapBridgeSlot>) {
        if self.free_len > 0 && !self.retire_to_control.is_full() {
            if let Err(PushError::Full(slot)) = self.retire_to_control.push(slot) {
                self.push_free_slot(slot);
            }
        } else {
            self.push_free_slot(slot);
        }
    }

    pub(super) fn reclaim_recycled_slots(&mut self) {
        for _ in 0..self.slot_capacity {
            if self.free_len >= self.slot_capacity {
                break;
            }
            match self.recycle_from_control.pop() {
                Ok(slot) => self.push_free_slot(slot),
                Err(_) => break,
            }
        }
    }

    pub(super) fn record_fault(&mut self, status: ClapResponseStatus) {
        self.faulted = true;
        self.last_fault_status = status;
        self.shared.faults.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn advance_generation_for_discontinuity(&mut self, event: TransportEvent) {
        match self.generation.checked_add(1) {
            Some(next) => {
                self.generation = next;
                self.shared.active_generation.store(next, Ordering::Release);
            }
            None => {
                self.record_fault(ClapResponseStatus::Crashed);
            }
        }
        self.drain_ledger.reset();
        self.draining_tail = false;
        self.drain_exhausted = false;
        self.drain_declick_engaged = false;
        self.submitted.clear();
        self.clear_output_fifo();
        self.primed_for_gen = false;
        self.pending_discontinuity = Some(event);
    }

    pub(super) fn clear_output_fifo(&mut self) {
        self.out_fifo_head = 0;
        self.out_fifo_len = 0;
        self.out_fifo_events_len = 0;
        self.out_fifo_last_status = ClapResponseStatus::Ok;
    }

    pub(super) fn out_fifo_frame_headroom(&self) -> usize {
        self.out_fifo_left.len().saturating_sub(self.out_fifo_len)
    }

    pub(super) fn out_fifo_event_headroom(&self) -> usize {
        self.out_fifo_events
            .len()
            .saturating_sub(self.out_fifo_events_len)
    }

    pub(super) fn push_output_fifo(
        &mut self,
        left: &[f32],
        right: &[f32],
        events: &ClapBridgeOutputEvents,
        status: ClapResponseStatus,
    ) -> bool {
        let cap = self.out_fifo_left.len();
        let n = left.len().min(right.len());
        if cap == 0
            || n == 0
            || n > self.out_fifo_frame_headroom()
            || events.len() > self.out_fifo_event_headroom()
        {
            return false;
        }
        let base_offset = self.out_fifo_len as u32;
        let tail = (self.out_fifo_head + self.out_fifo_len) % cap;
        let first = n.min(cap - tail);
        self.out_fifo_left[tail..tail + first].copy_from_slice(&left[..first]);
        self.out_fifo_right[tail..tail + first].copy_from_slice(&right[..first]);
        if first < n {
            let rem = n - first;
            self.out_fifo_left[..rem].copy_from_slice(&left[first..n]);
            self.out_fifo_right[..rem].copy_from_slice(&right[first..n]);
        }
        self.out_fifo_len += n;
        self.out_fifo_last_status = status;

        for &event in events.as_slice() {
            let shifted = shift_output_event_offset(event, base_offset, true);
            self.out_fifo_events[self.out_fifo_events_len] = shifted;
            self.out_fifo_events_len += 1;
        }
        true
    }

    pub(super) fn pop_output_fifo_events(
        &mut self,
        consumed_frames: usize,
        dst: &mut ClapBridgeOutputEvents,
    ) {
        let limit = consumed_frames as u32;
        let mut write = 0usize;
        for read in 0..self.out_fifo_events_len {
            let event = self.out_fifo_events[read];
            let offset = output_event_offset(&event);
            if offset < limit {
                let _ = dst.push(event);
            } else {
                self.out_fifo_events[write] = shift_output_event_offset(event, limit, false);
                write += 1;
            }
        }
        self.out_fifo_events_len = write;
    }

    pub(super) fn drain_stale_only(&mut self) -> usize {
        let mut stale = 0;
        for _ in 0..self.slot_capacity {
            let Ok(slot) = self.from_worker.pop() else {
                break;
            };
            if slot.response.generation != self.generation {
                stale += 1;
                self.shared.stale_dropped.fetch_add(1, Ordering::Relaxed);
                self.route_stale_slot(slot);
            } else {
                let fault = matches!(
                    slot.response.status,
                    ClapResponseStatus::Timeout | ClapResponseStatus::Crashed
                )
                .then_some(slot.response.status);
                self.push_free_slot(slot);
                if let Some(status) = fault
                    && !self.faulted
                {
                    self.record_fault(status);
                }
            }
        }
        stale
    }

    pub(super) fn try_send_discontinuity_marker(&mut self) {
        let Some(event) = self.pending_discontinuity else {
            return;
        };
        if self.to_worker.is_full() {
            return;
        }
        let Some(mut slot) = self.pop_free_slot() else {
            return;
        };
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);
        slot.request.generation = self.generation;
        slot.request.sequence = sequence;
        slot.request.sample_position = self.sample_position;
        slot.request.frame_count = 0;
        slot.request.sample_rate = self.current_sample_rate;
        slot.request.transport_event = event;
        slot.request.drain = false;
        slot.request.events.clear();
        slot.response.clear_header();

        match self.to_worker.push(slot) {
            Ok(()) => {
                self.pending_discontinuity = None;
                self.shared.signal_work_on_callback();
            }
            Err(PushError::Full(slot)) => {
                self.push_free_slot(slot);
            }
        }
    }

    /// Reclaim and drop every slot owned by this endpoint strictly on the control thread.
    pub(super) fn drain_all_slots_on_control(mut self) -> usize {
        let mut reclaimed = 0;
        for slot in &mut self.free_slots {
            if let Some(boxed) = slot.take() {
                drop(boxed);
                reclaimed += 1;
            }
        }
        self.free_len = 0;
        while let Ok(boxed) = self.from_worker.pop() {
            drop(boxed);
            reclaimed += 1;
        }
        while let Ok(boxed) = self.recycle_from_control.pop() {
            drop(boxed);
            reclaimed += 1;
        }
        reclaimed
    }
}

pub(super) struct ActiveEndpointControl {
    pub(super) config: ClapBridgeConfig,
    pub(super) latency: ClapLatencyReport,
    pub(super) initial_generation: u64,
    pub(super) retire_from_callback: Consumer<Box<ClapBridgeSlot>>,
    pub(super) recycle_to_callback: Producer<Box<ClapBridgeSlot>>,
    pub(super) shared: Arc<ClapBridgeShared>,
}

impl ActiveEndpointControl {
    pub(super) fn drain_retired_slots_on_control(&mut self) -> usize {
        let mut reclaimed = 0;
        while let Ok(boxed) = self.retire_from_callback.pop() {
            drop(boxed);
            reclaimed += 1;
        }
        reclaimed
    }
}

/// Worker-side bounded ring endpoint consumed either by [`ClapBridgeWorker::spawn`]
/// or driven deterministically in unit tests without spawning threads.
pub struct ClapBridgeWorkerEndpoint {
    pub(super) generation: u64,
    pub(super) from_callback: Consumer<Box<ClapBridgeSlot>>,
    pub(super) to_callback: Producer<Box<ClapBridgeSlot>>,
    pub(super) shared: Arc<ClapBridgeShared>,
}

impl ClapBridgeWorkerEndpoint {
    /// Generation stamped when this endpoint was created.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Non-blocking receive of the next request slot from the callback.
    pub fn try_recv_request(&mut self) -> Option<Box<ClapBridgeSlot>> {
        self.from_callback.pop().ok()
    }

    /// Non-blocking return of a processed slot back to the callback.
    pub fn try_send_response(
        &mut self,
        slot: Box<ClapBridgeSlot>,
    ) -> Result<(), Box<ClapBridgeSlot>> {
        self.to_callback.push(slot).map_err(|PushError::Full(s)| s)
    }

    /// Process one queued request slot synchronously using `processor` (for deterministic tests).
    pub fn step_once<F>(&mut self, mut processor: F) -> bool
    where
        F: FnMut(&ClapBridgeRequest, &mut ClapBridgeResponse) -> ClapWorkerResult,
    {
        let Some(mut slot) = self.try_recv_request() else {
            return false;
        };
        execute_slot(&mut slot, &mut processor);
        self.shared.worker_processed.fetch_add(1, Ordering::Relaxed);
        let _ = self.to_callback.push(slot);
        true
    }

    pub(super) fn drain_all_slots_on_control(mut self) -> usize {
        let mut reclaimed = 0;
        while let Ok(boxed) = self.from_callback.pop() {
            drop(boxed);
            reclaimed += 1;
        }
        reclaimed
    }
}

fn output_event_offset(event: &ClapOutputEvent) -> u32 {
    match *event {
        ClapOutputEvent::ParamAck { sample_offset, .. }
        | ClapOutputEvent::NoteOut { sample_offset, .. } => sample_offset,
    }
}

fn shift_output_event_offset(event: ClapOutputEvent, delta: u32, add: bool) -> ClapOutputEvent {
    let adjust = |offset: u32| {
        if add {
            offset.saturating_add(delta)
        } else {
            offset.saturating_sub(delta)
        }
    };
    match event {
        ClapOutputEvent::ParamAck {
            sample_offset,
            param_id,
            value,
        } => ClapOutputEvent::ParamAck {
            sample_offset: adjust(sample_offset),
            param_id,
            value,
        },
        ClapOutputEvent::NoteOut {
            sample_offset,
            port_index,
            channel,
            key,
            note_id,
            is_note_on,
        } => ClapOutputEvent::NoteOut {
            sample_offset: adjust(sample_offset),
            port_index,
            channel,
            key,
            note_id,
            is_note_on,
        },
    }
}
