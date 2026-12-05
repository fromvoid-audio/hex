//! Joining off-callback CLAP worker thread and adaptive idle-backoff scheduler.

use super::endpoint::{ClapBridgeShared, ClapBridgeWorkerEndpoint};
use super::types::{
    ClapBridgeError, ClapBridgeRequest, ClapBridgeResponse, ClapBridgeSlot, ClapResponseStatus,
    ClapRetirementReport, ClapWorkerResult,
};
use hex_plugin_host::clap::CLAP_MAX_BLOCK_FRAMES;
use rtrb::PushError;
use std::sync::{Arc, atomic::Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(super) const WORKER_SPIN_ITERS: u32 = 16;
pub(super) const WORKER_ACTIVE_WINDOW: Duration = Duration::from_millis(250);
pub(super) const WORKER_ACTIVE_POLL: Duration = Duration::from_micros(250);
pub(super) const WORKER_IDLE_BACKOFF_SCHEDULE: &[Duration] = &[
    Duration::from_millis(1),
    Duration::from_millis(2),
    Duration::from_millis(4),
    Duration::from_millis(8),
    Duration::from_millis(16),
];

/// Stack-only adaptive park-timeout backoff for the off-callback CLAP worker.
///
/// Keeps sub-millisecond polling during active streaming (`< active_window`), then
/// escalates monotonically along `idle_schedule` when quiet instead of burning 500 Hz
/// idle wakeups. Control-side shutdown unparks immediately.
pub(super) struct WorkerIdleBackoff {
    active_window: Duration,
    active_poll: Duration,
    idle_schedule: &'static [Duration],
    last_activity: Instant,
    idle_step: usize,
}

impl WorkerIdleBackoff {
    fn new(
        active_window: Duration,
        active_poll: Duration,
        idle_schedule: &'static [Duration],
    ) -> Self {
        Self::new_at(active_window, active_poll, idle_schedule, Instant::now())
    }

    pub(super) fn new_at(
        active_window: Duration,
        active_poll: Duration,
        idle_schedule: &'static [Duration],
        now: Instant,
    ) -> Self {
        Self {
            active_window,
            active_poll,
            idle_schedule,
            last_activity: now,
            idle_step: 0,
        }
    }

    fn record_activity(&mut self) {
        self.record_activity_at(Instant::now());
    }

    pub(super) fn record_activity_at(&mut self, now: Instant) {
        self.last_activity = now;
        self.idle_step = 0;
    }

    fn next_wait(&mut self) -> Duration {
        self.next_wait_at(Instant::now())
    }

    pub(super) fn next_wait_at(&mut self, now: Instant) -> Duration {
        if now.saturating_duration_since(self.last_activity) < self.active_window
            || self.idle_schedule.is_empty()
        {
            self.idle_step = 0;
            return self.active_poll;
        }
        let idx = self.idle_step.min(self.idle_schedule.len() - 1);
        self.idle_step = (self.idle_step + 1).min(self.idle_schedule.len() - 1);
        self.idle_schedule[idx]
    }
}

pub(super) fn execute_slot<F>(slot: &mut ClapBridgeSlot, processor: &mut F)
where
    F: FnMut(&ClapBridgeRequest, &mut ClapBridgeResponse) -> ClapWorkerResult,
{
    let frames = slot.request.frame_count.min(CLAP_MAX_BLOCK_FRAMES);
    slot.response.generation = slot.request.generation;
    slot.response.sequence = slot.request.sequence;
    slot.response.sample_position = slot.request.sample_position;
    slot.response.frame_count = frames;
    slot.response.events.clear();
    slot.response.left[..frames].fill(0.0);
    slot.response.right[..frames].fill(0.0);

    let result = processor(&slot.request, &mut slot.response);
    slot.response.status = match result {
        ClapWorkerResult::Ok => ClapResponseStatus::Ok,
        ClapWorkerResult::TailDrain => ClapResponseStatus::TailDrain,
        ClapWorkerResult::Timeout => ClapResponseStatus::Timeout,
        ClapWorkerResult::Crashed => ClapResponseStatus::Crashed,
    };
    // Re-stamp authoritative routing identity so a processor cannot forge epoch/sequence.
    slot.response.generation = slot.request.generation;
    slot.response.sequence = slot.request.sequence;
    slot.response.sample_position = slot.request.sample_position;
    slot.response.frame_count = frames;
}

struct ClapWorkerJoinOutcome {
    processed_blocks: u64,
    unreturned_slots: Vec<Box<ClapBridgeSlot>>,
    endpoint: ClapBridgeWorkerEndpoint,
}

/// Joining off-callback worker thread owning the CLAP processor closure.
///
/// [`Drop`] unconditionally signals shutdown, unparks, and joins the worker thread so a
/// live worker is never detached and cleanup ownership is never leaked.
pub struct ClapBridgeWorker {
    generation: u64,
    shared: Arc<ClapBridgeShared>,
    join: Option<JoinHandle<ClapWorkerJoinOutcome>>,
}

impl ClapBridgeWorker {
    /// Spawn a joining off-callback worker thread for `endpoint`.
    pub fn spawn<F>(
        endpoint: ClapBridgeWorkerEndpoint,
        mut processor: F,
    ) -> Result<Self, ClapBridgeError>
    where
        F: FnMut(&ClapBridgeRequest, &mut ClapBridgeResponse) -> ClapWorkerResult + Send + 'static,
    {
        let generation = endpoint.generation;
        let shared = Arc::clone(&endpoint.shared);
        let handle = thread::Builder::new()
            .name(format!("hex-clap-bridge-g{generation}"))
            .spawn(move || {
                let mut endpoint = endpoint;
                let mut processed_blocks: u64 = 0;
                let mut unreturned_slots: Vec<Box<ClapBridgeSlot>> = Vec::new();
                let mut backoff = WorkerIdleBackoff::new(
                    WORKER_ACTIVE_WINDOW,
                    WORKER_ACTIVE_POLL,
                    WORKER_IDLE_BACKOFF_SCHEDULE,
                );
                let mut seen_epoch: u64 = 0;
                let mut idle_spins: u32 = 0;

                loop {
                    if endpoint.shared.shutdown_requested.load(Ordering::SeqCst) {
                        break;
                    }
                    match endpoint.from_callback.pop() {
                        Ok(mut slot) => {
                            idle_spins = 0;
                            seen_epoch = endpoint.shared.signal_epoch.load(Ordering::Acquire);
                            backoff.record_activity();
                            execute_slot(&mut slot, &mut processor);
                            processed_blocks = processed_blocks.saturating_add(1);
                            endpoint
                                .shared
                                .worker_processed
                                .fetch_add(1, Ordering::Relaxed);
                            if let Err(PushError::Full(slot)) = endpoint.to_callback.push(slot) {
                                unreturned_slots.push(slot);
                            }
                        }
                        Err(_) => {
                            if endpoint.shared.shutdown_requested.load(Ordering::SeqCst) {
                                break;
                            }
                            let current_epoch =
                                endpoint.shared.signal_epoch.load(Ordering::Acquire);
                            if current_epoch != seen_epoch {
                                seen_epoch = current_epoch;
                                idle_spins = 0;
                                continue;
                            }
                            if idle_spins < WORKER_SPIN_ITERS {
                                idle_spins += 1;
                                std::hint::spin_loop();
                                continue;
                            }
                            endpoint.shared.worker_parked.store(true, Ordering::SeqCst);
                            if endpoint.shared.shutdown_requested.load(Ordering::SeqCst)
                                || endpoint.shared.signal_epoch.load(Ordering::Acquire)
                                    != seen_epoch
                            {
                                endpoint.shared.worker_parked.store(false, Ordering::SeqCst);
                                continue;
                            }
                            thread::park_timeout(backoff.next_wait());
                            endpoint.shared.worker_parked.store(false, Ordering::SeqCst);
                        }
                    }
                }

                while let Ok(slot) = endpoint.from_callback.pop() {
                    unreturned_slots.push(slot);
                }

                ClapWorkerJoinOutcome {
                    processed_blocks,
                    unreturned_slots,
                    endpoint,
                }
            })
            .map_err(|_| ClapBridgeError::WorkerSpawnFailed)?;

        let _ = shared.worker_thread.set(handle.thread().clone());

        Ok(Self {
            generation,
            shared,
            join: Some(handle),
        })
    }

    /// Generation owned by this worker.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Signal the worker thread to exit cleanly without waiting.
    pub fn request_shutdown(&self) {
        self.shared.shutdown_requested.store(true, Ordering::SeqCst);
        self.shared.unpark_for_shutdown_on_control();
    }

    /// Shut down, join the worker thread, and drop any worker-held slots on control.
    pub fn join_and_reclaim(mut self) -> ClapRetirementReport {
        let (reclaimed_slots, worker_joined) = self.join_inner();
        ClapRetirementReport {
            generation: self.generation,
            reclaimed_slots,
            worker_joined,
        }
    }

    pub(super) fn join_inner(&mut self) -> (usize, bool) {
        self.request_shutdown();
        let Some(handle) = self.join.take() else {
            return (0, false);
        };
        match handle.join() {
            Ok(outcome) => {
                let _ = outcome.processed_blocks;
                let mut reclaimed = 0;
                for slot in outcome.unreturned_slots {
                    drop(slot);
                    reclaimed += 1;
                }
                reclaimed += outcome.endpoint.drain_all_slots_on_control();
                (reclaimed, true)
            }
            Err(_) => (0, true),
        }
    }
}

impl Drop for ClapBridgeWorker {
    fn drop(&mut self) {
        let _ = self.join_inner();
    }
}
