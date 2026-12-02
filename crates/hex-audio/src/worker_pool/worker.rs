//! Persistent background worker thread loop and reply push discipline.
use super::*;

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

pub(super) fn worker_loop(
    shared: Arc<WorkerShared>,
    parked: Arc<AtomicBool>,
    wakeup: Arc<WorkerWakeup>,
    worker_exited: Arc<AtomicBool>,
    mut rx: Consumer<WorkerRequest>,
    mut tx: Producer<WorkerReply>,
    sample_rate: u32,
) {
    let mut exit_guard = ExitFlagGuard {
        pool_flag: &shared.worker_exited,
        worker_flag: &worker_exited,
        clean: false,
    };
    let mut deadline = WorkerDeadline::for_current_thread(sample_rate);
    deadline.enter();
    let mut last_active = Instant::now();
    let mut observed_epoch = shared.wave_epoch.load(Acquire);

    'outer: loop {
        let mut progressed = false;
        while let Ok(WorkerRequest::BeginWave(clock)) = rx.pop() {
            progressed = true;
            // Steal tasks lock-free until the wave's ready queue drains,
            // without running `thread_policy_set` on the synchronous BeginWave path.
            while let Some((slot_index, mut task)) = shared.ready_queue.pop() {
                task.run(&clock);
                #[cfg(test)]
                shared.worker_tasks_executed.fetch_add(1, Relaxed);
                let mut pending = (slot_index, task);
                while let Err(returned) = shared.done_queue.push(pending) {
                    if shared.shutdown.load(Acquire) {
                        break 'outer;
                    }
                    pending = returned;
                    std::hint::spin_loop();
                }
            }
            if !push_reply_until_shutdown(&mut tx, &shared, WorkerReply::WaveDone(clock)) {
                break 'outer;
            }
            last_active = Instant::now();
            // Re-enter Mach RT scheduling off the callback critical path (after
            // releasing the callback via `WaveDone`) so the next wave starts hot.
            if !deadline.is_active() && !shared.shutdown.load(Acquire) {
                deadline.enter();
            }
        }

        if progressed {
            last_active = Instant::now();
            observed_epoch = shared.wave_epoch.load(Acquire);
            continue;
        }

        if shared.shutdown.load(Acquire) {
            break;
        }

        let current_epoch = shared.wave_epoch.load(Acquire);
        if current_epoch != observed_epoch {
            observed_epoch = current_epoch;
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
    }

    parked.store(false, Release);
    deadline.leave();
    exit_guard.clean = true;
}
