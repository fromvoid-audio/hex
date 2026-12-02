//! Allocation-free `WaveExecutor` implementation for `AudioWorkerPool`.
use super::*;

impl WaveExecutor for AudioWorkerPool {
    fn worker_count(&self) -> usize {
        if self.shared.worker_exited.load(Relaxed) {
            0
        } else {
            self.workers.len()
        }
    }

    fn prepare_clock(&mut self) -> Option<&mut WaveClockWindow> {
        if self.staged != 0 {
            return None;
        }
        Arc::get_mut(&mut self.clock)
    }

    fn push_task(
        &mut self,
        owner_index: usize,
        chain: NativeRuntimeChain,
        audio: &[Frame],
        frame_offset: usize,
        stage_start: usize,
        stage_end: usize,
        compensated: bool,
        stage_arrivals: &[WaveStageArrival],
    ) -> Result<usize, NativeRuntimeChain> {
        if self.staged >= self.slots.len()
            || audio.len() > hex_engine::wave_executor::WAVE_MAX_FRAMES
            || stage_end.saturating_sub(stage_start) > hex_engine::wave_executor::MAX_WAVE_STAGES
            || (compensated && stage_arrivals.len() < stage_end.saturating_sub(stage_start))
        {
            return Err(chain);
        }
        let slot_index = self.staged;
        let Some(slot) = self.slots[slot_index].as_mut() else {
            return Err(chain);
        };
        slot.load(
            owner_index,
            chain,
            audio,
            frame_offset,
            stage_start,
            stage_end,
            compensated,
            stage_arrivals,
        );
        self.slot_owners[slot_index] = owner_index;
        self.staged += 1;
        Ok(slot_index)
    }

    fn execute_staged(&mut self) {
        if self.staged < PARALLEL_WAVE_MIN_TASKS
            || self.workers.is_empty()
            || self.shared.worker_exited.load(Acquire)
        {
            self.execute_inline();
            return;
        }

        let total = self.staged;
        #[cfg(test)]
        {
            self.waves_executed = self.waves_executed.saturating_add(1);
        }
        let active_workers = self.workers.len().min(total.saturating_sub(1));
        let mut worker_dispatched = [false; MAX_WORKERS];
        let mut dispatched_workers = 0usize;

        // Publish every staged task into the lock-free work-stealing queue before
        // signaling workers so woken workers immediately steal work on arrival.
        let mut pushed_tasks = 0usize;
        for slot_index in 0..total {
            if let Some(task) = self.slots[slot_index].take() {
                match self.shared.ready_queue.push((slot_index, task)) {
                    Ok(()) => pushed_tasks += 1,
                    Err((slot_index, task)) => {
                        self.slots[slot_index] = Some(task);
                    }
                }
            }
        }

        if pushed_tasks > 0 {
            for (w, dispatched) in worker_dispatched
                .iter_mut()
                .enumerate()
                .take(active_workers)
            {
                let worker = &mut self.workers[w];
                if worker.exited.load(Acquire) || worker.tx.slots() == 0 {
                    continue;
                }
                if worker
                    .tx
                    .push(WorkerRequest::BeginWave(Arc::clone(&self.clock)))
                    .is_ok()
                {
                    *dispatched = true;
                    dispatched_workers += 1;
                }
            }
        }

        if dispatched_workers > 0 {
            // SeqCst epoch bump + per-worker parked check pairs with worker's
            // SeqCst parked store + epoch recheck for lost-wakeup-free signaling.
            self.shared.wave_epoch.fetch_add(1, SeqCst);
            for (w, &dispatched) in worker_dispatched.iter().enumerate().take(active_workers) {
                if dispatched && self.workers[w].parked.load(SeqCst) {
                    self.workers[w].wakeup.signal();
                }
            }
        }

        // Caller participates in the same lock-free work-stealing queue over 0..total
        // and also executes any unpushed slot that remained resident locally.
        let mut completed_tasks = 0usize;
        for slot in self.slots[..total].iter_mut().flatten() {
            slot.run(&self.clock);
        }
        while let Some((slot_index, mut task)) = self.shared.ready_queue.pop() {
            task.run(&self.clock);
            self.slots[slot_index] = Some(task);
            completed_tasks += 1;
        }

        // Drain completed worker tasks and WaveDone framing under a bounded wait budget
        // so a wedged or exited worker can never spin the audio callback unboundedly.
        let mut worker_done = [false; MAX_WORKERS];
        let mut remaining_workers = dispatched_workers;
        let wait_start = Instant::now();
        while remaining_workers > 0 || completed_tasks < pushed_tasks {
            let mut any = false;
            while let Some((slot_index, task)) = self.shared.done_queue.pop() {
                self.slots[slot_index] = Some(task);
                completed_tasks += 1;
                any = true;
            }
            for (w, (dispatched, done)) in worker_dispatched
                .iter()
                .zip(worker_done.iter_mut())
                .enumerate()
                .take(active_workers)
            {
                if !*dispatched || *done {
                    continue;
                }
                if let Ok(WorkerReply::WaveDone(clock_clone)) = self.workers[w].rx.pop() {
                    any = true;
                    // `self.clock` remains alive (strong count >= 1), so this drop
                    // only decrements the atomic refcount with zero deallocation.
                    drop(clock_clone);
                    *done = true;
                    remaining_workers -= 1;
                }
                if !*done && self.workers[w].exited.load(Acquire) && self.workers[w].rx.is_empty() {
                    *done = true;
                    remaining_workers -= 1;
                    any = true;
                }
            }
            if !any && (remaining_workers > 0 || completed_tasks < pushed_tasks) {
                if wait_start.elapsed() >= self.stall_budget {
                    // Mark degraded so subsequent waves execute inline without waiting.
                    self.shared.worker_exited.store(true, Release);
                    for (w, (&dispatched, &done)) in worker_dispatched
                        .iter()
                        .zip(worker_done.iter())
                        .enumerate()
                        .take(active_workers)
                    {
                        if dispatched && !done {
                            self.workers[w].exited.store(true, Release);
                        }
                    }
                    // Recover any remaining unstarted or finished tasks without blocking.
                    while let Some((slot_index, mut task)) = self.shared.ready_queue.pop() {
                        task.run(&self.clock);
                        self.slots[slot_index] = Some(task);
                    }
                    while let Some((slot_index, task)) = self.shared.done_queue.pop() {
                        self.slots[slot_index] = Some(task);
                    }
                    break;
                }
                std::hint::spin_loop();
            }
        }
    }

    fn reclaim_task(
        &mut self,
        slot: usize,
        audio_out: &mut [Frame],
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        if let Some(task) = self.slots.get_mut(slot).and_then(Option::as_mut) {
            task.take_result(audio_out)
        } else {
            let owner_index = self.slot_owners.get(slot).copied().unwrap_or(0);
            (
                owner_index,
                NativeRuntimeChain::empty(),
                Some(DeviceContractError::InvalidDescriptor),
            )
        }
    }

    fn finish_wave(&mut self) {
        self.staged = 0;
    }
}
