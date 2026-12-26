//! Persistent background worker thread loop and reply push discipline.
use super::*;
use crate::callback_clock::{checked_elapsed_ns, thread_cpu_ns};

fn push_reply_until_shutdown(
    tx: &mut Producer<WorkerReply>,
    shared: &WorkerShared,
    mut reply: WorkerReply,
) -> bool {
    while let Err(rtrb::PushError::Full(returned)) = tx.push(reply) {
        if shared.shutdown.load(Acquire) {
            return false;
        }
        reply = returned;
        std::hint::spin_loop();
    }
    true
}

#[inline]
fn pop_local_or_steal(
    shared: &WorkerShared,
    worker_index: usize,
    worker_count: usize,
    wave_epoch: u64,
) -> Option<(usize, Box<WaveTaskSlot>)> {
    if shared.abort_wave_epoch.load(Acquire) >= wave_epoch || shared.shutdown.load(Acquire) {
        return None;
    }
    // Prefer core-local LPT-pinned queue first to keep DSP state warm in L1/L2 cache.
    if let Some(local) = shared.worker_queues.get(worker_index)
        && let Some(task) = local.ready.pop()
    {
        return Some(task);
    }
    let total_queues = worker_count.min(shared.worker_queues.len());
    for offset in 1..total_queues {
        if shared.abort_wave_epoch.load(Acquire) >= wave_epoch || shared.shutdown.load(Acquire) {
            return None;
        }
        let victim = (worker_index + offset) % total_queues;
        if let Some(task) = shared.worker_queues[victim].ready.pop() {
            return Some(task);
        }
    }
    None
}

#[inline]
fn run_slot(task: &mut WaveTaskSlot, clock: &WaveClockSpec, sample_timing: bool) -> u32 {
    let _rt_guard = hex_lattice_contract::enter_realtime_callback();
    if sample_timing {
        let t0 = Instant::now();
        if let Some(uniform) = clock.as_uniform() {
            task.run_uniform(uniform);
        } else if let Some(window) = clock.as_general() {
            task.run(window);
        }
        t0.elapsed().as_nanos().min(u128::from(u32::MAX)) as u32
    } else {
        if let Some(uniform) = clock.as_uniform() {
            task.run_uniform(uniform);
        } else if let Some(window) = clock.as_general() {
            task.run(window);
        }
        0
    }
}

/// Finds out how long this worker was not running while it held a task.
struct PauseWatch {
    wall: Instant,
    cpu_ns: Option<u64>,
}

impl PauseWatch {
    /// A task shorter than this cannot hide a pause worth reporting, so it
    /// costs no kernel call.
    const SHORT_TASK: Duration = Duration::from_micros(250);

    fn start() -> Self {
        Self {
            wall: Instant::now(),
            cpu_ns: thread_cpu_ns(),
        }
    }

    fn finish_task(&mut self, shared: &WorkerShared) {
        let wall = self.wall.elapsed();
        if wall < Self::SHORT_TASK {
            return;
        }
        let next = Self::start();
        if let Some(cpu_ns) = checked_elapsed_ns(self.cpu_ns, next.cpu_ns) {
            let wall_ns = u64::try_from(wall.as_nanos()).unwrap_or(u64::MAX);
            shared
                .longest_pause_ns
                .fetch_max(wall_ns.saturating_sub(cpu_ns), Release);
        }
        *self = next;
    }
}

pub(super) struct WorkerLoopArgs {
    pub(super) shared: Arc<WorkerShared>,
    pub(super) worker_index: usize,
    pub(super) parked: Arc<AtomicBool>,
    pub(super) wakeup: Arc<WorkerWakeup>,
    pub(super) worker_exited: Arc<AtomicBool>,
    pub(super) rx: Consumer<WorkerRequest>,
    pub(super) tx: Producer<WorkerReply>,
    pub(super) done_tx: Producer<(usize, Box<WaveTaskSlot>, u32)>,
    pub(super) period: Duration,
    pub(super) workgroup: Option<DeviceWorkgroup>,
}

pub(super) fn worker_loop(args: WorkerLoopArgs) {
    let WorkerLoopArgs {
        shared,
        worker_index,
        parked,
        wakeup,
        worker_exited,
        mut rx,
        mut tx,
        mut done_tx,
        period,
        workgroup,
    } = args;
    let mut exit_guard = ExitFlagGuard {
        pool_flag: &shared.worker_exited,
        worker_flag: &worker_exited,
        clean: false,
    };
    wakeup.register_current_thread();
    let mut deadline = WorkerDeadline::for_current_thread(period, workgroup);
    deadline.enter();
    let mut last_active = Instant::now();
    let mut idle_spins = 0_u32;
    let mut observed_epoch = shared.wave_epoch.load(Acquire);
    let mut unreturned_slot: Option<Box<WaveTaskSlot>> = None;
    let mut unreturned_clock: Option<WaveClockSpec> = None;

    'outer: loop {
        let mut progressed = false;
        while let Ok(WorkerRequest::BeginWave {
            wave_epoch,
            clock,
            sample_timing,
            watch_pauses,
            worker_count,
        }) = rx.pop()
        {
            progressed = true;
            let mut pause = watch_pauses.then(PauseWatch::start);
            // Process LPT-pinned core-local tasks first, then steal any remaining
            // sibling tasks until the wave drains or an abort is signaled.
            while let Some((slot_index, mut task)) =
                pop_local_or_steal(&shared, worker_index, worker_count, wave_epoch)
            {
                #[cfg(test)]
                if shared.hold_one_task.load(Acquire) && !shared.task_held.swap(true, SeqCst) {
                    // Simulate preemption with a live chain. A failed assertion
                    // must not strand the worker during pool teardown.
                    let start = Instant::now();
                    while shared.hold_one_task.load(Acquire)
                        && !shared.shutdown.load(Acquire)
                        && start.elapsed() < Duration::from_millis(400)
                    {
                        thread::yield_now();
                    }
                }
                let ns = run_slot(&mut task, &clock, sample_timing);
                // Record before handing the task back: the callback may read
                // the result as soon as it has the last one.
                if let Some(pause) = &mut pause {
                    pause.finish_task(&shared);
                }
                #[cfg(test)]
                shared.worker_tasks_executed.fetch_add(1, Relaxed);
                let mut pending = (slot_index, task, ns);
                while let Err(rtrb::PushError::Full(returned)) = done_tx.push(pending) {
                    if shared.shutdown.load(Acquire) {
                        unreturned_slot = Some(returned.1);
                        unreturned_clock = Some(clock);
                        break 'outer;
                    }
                    pending = returned;
                    std::hint::spin_loop();
                }
            }
            let reply_clock = clock.into_general();
            if !push_reply_until_shutdown(
                &mut tx,
                &shared,
                WorkerReply::WaveDone { clock: reply_clock },
            ) {
                break 'outer;
            }
            // Re-enter Mach RT scheduling off the callback critical path (after
            // releasing the callback via `WaveDone`) so the next wave starts hot.
            if !deadline.is_active() && !shared.shutdown.load(Acquire) {
                deadline.enter();
            }
        }

        if progressed {
            last_active = Instant::now();
            idle_spins = 0;
            observed_epoch = shared.wave_epoch.load(Acquire);
            continue;
        }

        if shared.shutdown.load(Acquire) {
            break;
        }

        let current_epoch = shared.wave_epoch.load(Acquire);
        if current_epoch != observed_epoch {
            // A wave dispatched only to siblings must not renew our spin budget.
            // Poll our queue again before parking against the new epoch.
            observed_epoch = current_epoch;
            continue;
        }

        // Charge even the initial spins to the time since our last completed
        // wave. Batch clock reads without extending the budget on each poll.
        idle_spins = idle_spins.wrapping_add(1);
        if (idle_spins & SPIN_CLOCK_CHECK_MASK) != 0 {
            std::hint::spin_loop();
            continue;
        }
        let idle_for = last_active.elapsed();
        if idle_for < HOT_SPIN_WINDOW {
            std::hint::spin_loop();
            continue;
        }

        // Publish parked state with SeqCst before re-checking epoch/shutdown so
        // the callback's SeqCst epoch bump + parked check cannot miss a wakeup.
        parked.store(true, SeqCst);
        let recheck_epoch = shared.wave_epoch.load(SeqCst);
        if recheck_epoch != observed_epoch || shared.shutdown.load(SeqCst) {
            parked.store(false, Release);
            observed_epoch = recheck_epoch;
            continue;
        }

        if deadline.is_active() && idle_for < DEADLINE_HOLD_WINDOW {
            let remaining = DEADLINE_HOLD_WINDOW.saturating_sub(idle_for);
            let signaled = wakeup.wait_timeout(remaining);
            parked.store(false, Release);
            if !signaled
                && last_active.elapsed() >= DEADLINE_HOLD_WINDOW
                && shared.wave_epoch.load(Acquire) == observed_epoch
                && !shared.shutdown.load(Acquire)
            {
                deadline.leave();
            }
        } else {
            if deadline.is_active() {
                deadline.leave();
            }
            wakeup.wait();
            parked.store(false, Release);
        }
        idle_spins = 0;
    }

    parked.store(false, Release);
    deadline.leave();
    // Drop any shutdown-interrupted slot or clock only after leaving Mach RT.
    drop(unreturned_slot);
    drop(unreturned_clock);
    exit_guard.clean = true;
}
