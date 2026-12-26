//! Allocation-free `WaveExecutor` implementation for `AudioWorkerPool` with LPT
//! core-affinity scheduling, batched spin-loop clock checks, and chain-preserving
//! stall recovery.
use super::*;

impl AudioWorkerPool {
    pub(crate) fn begin_render(&mut self, start: Instant) {
        self.callback_start = Some(start);
    }

    pub(crate) fn awaiting_tasks(&self) -> bool {
        self.late_wave.is_some()
    }

    pub(crate) fn recovery_status(&self) -> Result<(), Invalid> {
        if let Some(late) = &self.late_wave
            && (late.failed || late.started.elapsed() >= self.live_worker_recovery_budget)
        {
            return Err(Invalid(hex_engine::wave_executor::PROCESSING_STALLED));
        }
        Ok(())
    }

    /// No new wave may reuse a slot until every worker has returned its
    /// chain. Keep failed slots in the pool for control-thread destruction.
    pub(crate) fn recover_late_tasks(
        &mut self,
        mut restore: impl FnMut(&mut WaveTaskSlot) -> bool,
    ) {
        let Some(late) = &mut self.late_wave else {
            return;
        };
        for worker in &mut self.workers {
            while let Ok((index, mut task, _)) = worker.done_rx.pop() {
                late.failed |= self.slot_owners[index] != task.owner_index || !restore(&mut task);
                self.slots[index] = Some(task);
                late.missing -= 1;
            }
        }
        if late.missing == 0 && !late.failed {
            self.late_wave = None;
            self.drain_late_replies();
        }
    }

    pub(super) fn drain_late_replies(&mut self) {
        for worker in &mut self.workers {
            while let Ok(WorkerReply::WaveDone { clock }) = worker.rx.pop() {
                // `self.clocks` owns the base `Arc` (strong count >= 1), so dropping
                // a `General` clone only decrements the refcount with zero deallocation.
                drop(clock);
                worker.outstanding_waves = worker.outstanding_waves.saturating_sub(1);
            }
        }
    }

    pub(super) fn apply_plan_for_wave(&mut self, total: usize, threads: usize) {
        if !self.lpt_plan_dirty
            && let Some(hit) = self
                .lpt_cache
                .iter()
                .position(|entry| entry.matches(total, threads, &self.slot_owners))
        {
            if self.lpt_last_hit != Some(hit) {
                let cached = &self.lpt_cache[hit];
                self.coord_plan_len = cached.coord_len;
                self.coord_plan_slots[..cached.coord_len]
                    .copy_from_slice(&cached.coord_slots[..cached.coord_len]);
                for p in 0..(threads - 1) {
                    let len = cached.worker_lens[p];
                    self.worker_plan_lens[p] = len;
                    self.worker_plan_slots[p][..len]
                        .copy_from_slice(&cached.worker_slots[p][..len]);
                }
                self.lpt_last_hit = Some(hit);
            }
            return;
        }

        if self.lpt_plan_dirty {
            self.lpt_plan_dirty = false;
            for entry in &mut self.lpt_cache {
                entry.total = 0;
            }
            self.lpt_cache_next = 0;
            self.lpt_last_hit = None;
        }
        self.build_lpt_plans(total, threads);
        // Fill empty cache slots first; once full, evict round-robin while
        // preserving slot 0 (largest primary wave) and the immediately preceding hit.
        let slot = if self.lpt_cache[0].total == 0 || total > self.lpt_cache[0].total {
            0
        } else if let Some(empty) = self.lpt_cache.iter().position(|entry| entry.total == 0) {
            empty
        } else {
            let mut candidate = 1 + (self.lpt_cache_next % (LPT_CACHE_SIZE - 1));
            self.lpt_cache_next = self.lpt_cache_next.wrapping_add(1);
            if Some(candidate) == self.lpt_last_hit && LPT_CACHE_SIZE > 2 {
                candidate = 1 + (self.lpt_cache_next % (LPT_CACHE_SIZE - 1));
                self.lpt_cache_next = self.lpt_cache_next.wrapping_add(1);
            }
            candidate
        };
        let entry = &mut self.lpt_cache[slot];
        entry.total = total;
        entry.threads = threads;
        entry.owners[..total].copy_from_slice(&self.slot_owners[..total]);
        entry.coord_len = self.coord_plan_len;
        entry.coord_slots[..self.coord_plan_len]
            .copy_from_slice(&self.coord_plan_slots[..self.coord_plan_len]);
        for p in 0..(threads - 1) {
            let len = self.worker_plan_lens[p];
            entry.worker_lens[p] = len;
            entry.worker_slots[p][..len].copy_from_slice(&self.worker_plan_slots[p][..len]);
        }
        self.lpt_last_hit = Some(slot);
    }

    // Waking seven workers can cost more than a short wave's DSP. Keep
    // one helper for measured light loads so task timing continues to
    // adapt. Unknown owners and heavier waves retain full parallelism.
    fn light_wave(&self) -> bool {
        const LIGHT_WAVE_NS: u64 = 100_000;
        let mut total = 0_u64;
        for &owner in &self.slot_owners[..self.staged] {
            let Some(&cost) = self.owner_ewma_ns.get(owner) else {
                return false;
            };
            total += u64::from(cost);
            if cost == 0 || total > LIGHT_WAVE_NS {
                return false;
            }
        }
        true
    }

    fn build_lpt_plans(&mut self, total: usize, threads: usize) {
        let mut order = [0u8; MAX_WAVE_TASKS];
        for (i, slot) in order.iter_mut().enumerate().take(total) {
            *slot = i as u8;
        }
        // Insertion-sort descending by estimated owner EWMA duration (LPT),
        // preserving canonical order on ties for stable core affinity.
        for i in 1..total {
            let key = order[i];
            let key_owner = self.slot_owners[usize::from(key)];
            let key_cost = if key_owner < MAX_WAVE_TASKS {
                self.owner_ewma_ns[key_owner]
            } else {
                0
            };
            let mut j = i;
            while j > 0 {
                let prev_owner = self.slot_owners[usize::from(order[j - 1])];
                let prev_cost = if prev_owner < MAX_WAVE_TASKS {
                    self.owner_ewma_ns[prev_owner]
                } else {
                    0
                };
                if prev_cost >= key_cost {
                    break;
                }
                order[j] = order[j - 1];
                j -= 1;
            }
            order[j] = key;
        }

        let mut counts = [0usize; MAX_THREADS];
        let mut loads = [0u64; MAX_THREADS];
        for &slot_idx in order.iter().take(total) {
            let mut best_t = 0usize;
            let mut best_load = loads[0];
            for (t, &load) in loads.iter().enumerate().take(threads).skip(1) {
                if load < best_load {
                    best_load = load;
                    best_t = t;
                }
            }
            let pos = counts[best_t];
            if best_t == 0 {
                self.coord_plan_slots[pos] = slot_idx;
            } else {
                self.worker_plan_slots[best_t - 1][pos] = slot_idx;
            }
            counts[best_t] = pos + 1;
            let owner = self.slot_owners[usize::from(slot_idx)];
            let cost = if owner < MAX_WAVE_TASKS && self.owner_ewma_ns[owner] > 0 {
                u64::from(self.owner_ewma_ns[owner])
            } else {
                1
            };
            loads[best_t] = loads[best_t].saturating_add(cost);
        }
        self.coord_plan_len = counts[0];
        for (p, &len) in counts.iter().enumerate().skip(1).take(threads - 1) {
            self.worker_plan_lens[p - 1] = len;
        }
    }

    #[inline]
    fn run_local_slot(
        &self,
        task: &mut WaveTaskSlot,
        uniform: Option<WaveUniformClock>,
        sample: Option<&mut u32>,
    ) {
        let start = sample.as_ref().map(|_| Instant::now());
        if let Some(ref u) = uniform {
            task.run_uniform(u);
        } else {
            task.run(&self.clocks[self.active_clock]);
        }
        if let (Some(start), Some(ns)) = (start, sample) {
            // Zero means unknown to light_wave, even on coarse clocks.
            *ns = start.elapsed().as_nanos().clamp(1, u128::from(u32::MAX)) as u32;
        }
    }

    fn drain_one_worker_done(
        &mut self,
        w: usize,
        completed_tasks: &mut usize,
        sampled_ns: &mut [u32; MAX_WAVE_TASKS],
    ) -> bool {
        let mut any = false;
        while let Ok((slot_index, task, ns)) = self.workers[w].done_rx.pop() {
            self.slots[slot_index] = Some(task);
            if ns > 0 && slot_index < MAX_WAVE_TASKS {
                sampled_ns[slot_index] = ns;
            }
            *completed_tasks += 1;
            any = true;
        }
        any
    }

    fn drain_worker_done_queues(
        &mut self,
        completed_tasks: &mut usize,
        sampled_ns: &mut [u32; MAX_WAVE_TASKS],
    ) -> bool {
        let mut any = false;
        for w in 0..self.workers.len() {
            if self.drain_one_worker_done(w, completed_tasks, sampled_ns) {
                any = true;
            }
        }
        any
    }

    fn drain_unstarted_ready_inline(
        &mut self,
        uniform: Option<WaveUniformClock>,
        completed_tasks: &mut usize,
        mut samples: Option<&mut [u32; MAX_WAVE_TASKS]>,
    ) {
        for queue in &self.shared.worker_queues {
            while let Some((slot_index, mut task)) = queue.ready.pop() {
                // Attribute DSP time to the original owner. Exclude queue time.
                self.run_local_slot(
                    &mut task,
                    uniform,
                    samples.as_mut().map(|ns| &mut ns[slot_index]),
                );
                self.slots[slot_index] = Some(task);
                *completed_tasks += 1;
            }
        }
    }

    fn poll_dispatched_replies(
        &mut self,
        worker_dispatched: &[bool; MAX_WORKERS],
        worker_done: &mut [bool; MAX_WORKERS],
        completed_tasks: &mut usize,
        sampled_ns: &mut [u32; MAX_WAVE_TASKS],
    ) -> bool {
        let mut any = false;
        let count = self.workers.len();
        for w in 0..count {
            if !worker_dispatched[w] || worker_done[w] {
                continue;
            }
            if let Ok(WorkerReply::WaveDone { clock }) = self.workers[w].rx.pop() {
                drop(clock);
                self.workers[w].outstanding_waves =
                    self.workers[w].outstanding_waves.saturating_sub(1);
                worker_done[w] = true;
                // Drain worker `w`'s SPSC done ring in one burst after WaveDone so
                // worker pushes never ping-pong cache lines with coordinator polls.
                self.drain_one_worker_done(w, completed_tasks, sampled_ns);
                any = true;
            } else if self.workers[w].exited.load(Acquire) && self.workers[w].rx.is_empty() {
                self.drain_one_worker_done(w, completed_tasks, sampled_ns);
                self.workers[w].outstanding_waves = 0;
                worker_done[w] = true;
                any = true;
            }
        }
        any
    }

    fn any_pending_worker_alive(
        &self,
        worker_dispatched: &[bool; MAX_WORKERS],
        worker_done: &[bool; MAX_WORKERS],
    ) -> bool {
        for w in 0..self.workers.len() {
            if worker_dispatched[w] && !worker_done[w] && !self.workers[w].exited.load(Acquire) {
                return true;
            }
        }
        false
    }
}

impl WaveExecutor for AudioWorkerPool {
    fn worker_count(&self) -> usize {
        if self.shared.worker_exited.load(Relaxed) {
            0
        } else {
            self.workers.len()
        }
    }

    fn prepare_clock(&mut self) -> Option<&mut WaveClockWindow> {
        if self.staged != 0 || self.awaiting_tasks() {
            return None;
        }
        // Reclaim any late WaveDone replies from a transiently stalled worker so
        // its borrowed clock Arc returns to strong count 1 before selecting a slot.
        self.drain_late_replies();

        if Arc::strong_count(&self.clocks[self.active_clock]) == 1 {
            return Arc::get_mut(&mut self.clocks[self.active_clock]);
        }
        for idx in 0..CLOCK_POOL_SIZE {
            if Arc::strong_count(&self.clocks[idx]) == 1 {
                self.active_clock = idx;
                return Arc::get_mut(&mut self.clocks[idx]);
            }
        }
        None
    }

    fn push_task(
        &mut self,
        audio: &[Frame],
        spec: hex_engine::wave_executor::WaveSlotSpec<'_>,
    ) -> Result<usize, NativeRuntimeChain> {
        if self.staged >= self.slots.len()
            || audio.len() > hex_engine::wave_executor::WAVE_MAX_FRAMES
            || spec.stage_end.saturating_sub(spec.stage_start)
                > hex_engine::wave_executor::MAX_WAVE_STAGES
            || (spec.compensated
                && spec.stage_arrivals.len() < spec.stage_end.saturating_sub(spec.stage_start))
        {
            return Err(spec.chain);
        }
        let Some(slot_index) =
            (self.staged..self.slots.len()).find(|&idx| self.slots[idx].is_some())
        else {
            return Err(spec.chain);
        };
        let Some(slot) = self.slots[slot_index].as_mut() else {
            return Err(spec.chain);
        };
        let owner_index = spec.owner_index;
        slot.load(audio, spec);
        self.slot_owners[slot_index] = owner_index;
        self.staged = slot_index + 1;
        Ok(slot_index)
    }

    fn stage_task_in_place(
        &mut self,
        fallback: &mut [Frame],
        spec: hex_engine::wave_executor::WaveSlotSpec<'_>,
        fill: &mut dyn FnMut(&mut [Frame]) -> bool,
    ) -> Result<usize, NativeRuntimeChain> {
        let frames = fallback.len();
        if self.staged >= self.slots.len()
            || frames > hex_engine::wave_executor::WAVE_MAX_FRAMES
            || spec.stage_end.saturating_sub(spec.stage_start)
                > hex_engine::wave_executor::MAX_WAVE_STAGES
            || (spec.compensated
                && spec.stage_arrivals.len() < spec.stage_end.saturating_sub(spec.stage_start))
        {
            return Err(spec.chain);
        }
        let Some(slot_index) =
            (self.staged..self.slots.len()).find(|&idx| self.slots[idx].is_some())
        else {
            return Err(spec.chain);
        };
        let Some(slot) = self.slots[slot_index].as_mut() else {
            return Err(spec.chain);
        };
        if !fill(&mut slot.buffer[..frames]) {
            return Err(spec.chain);
        }
        let owner_index = spec.owner_index;
        slot.load_in_place(frames, spec);
        self.slot_owners[slot_index] = owner_index;
        self.staged = slot_index + 1;
        Ok(slot_index)
    }

    fn execute_staged(&mut self) {
        self.drain_late_replies();

        // After the first hosted segment the callback can no longer roll back
        // a missed wave. Keep the remaining chains on the coordinator.
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if self.callback_wave.staging() {
            self.execute_inline();
            return;
        }

        let total = self.staged;
        if total < PARALLEL_WAVE_MIN_TASKS
            || self.workers.is_empty()
            || self.shared.worker_exited.load(Acquire)
        {
            self.execute_inline();
            return;
        }

        // A late worker can still steal from any queue using its old clock.
        // Keep every queue empty until all prior requests are acknowledged.
        if self
            .workers
            .iter()
            .any(|worker| worker.outstanding_waves != 0)
        {
            self.execute_inline();
            return;
        }

        let mut eligible = [0usize; MAX_WORKERS];
        let mut eligible_count = 0usize;
        for (w, worker) in self.workers.iter().enumerate() {
            if !worker.exited.load(Acquire) && worker.tx.slots() > 0 {
                eligible[eligible_count] = w;
                eligible_count += 1;
            }
        }
        if eligible_count == 0 {
            self.execute_inline();
            return;
        }

        #[cfg(test)]
        {
            self.waves_executed = self.waves_executed.saturating_add(1);
        }

        let active_workers = if eligible_count > 1 && self.light_wave() {
            1
        } else {
            eligible_count.min(total.saturating_sub(1))
        };
        let threads = active_workers + 1;
        self.apply_plan_for_wave(total, threads);

        let sample = self.lpt_wave_count < 40 || self.lpt_wave_count.is_multiple_of(127);
        self.lpt_wave_count = self.lpt_wave_count.wrapping_add(1);

        let current_uniform = self.clocks[self.active_clock].uniform_clock();
        self.last_wave_epoch = self.last_wave_epoch.wrapping_add(1);
        let wave_epoch = self.last_wave_epoch;

        // Publish each worker's LPT-pinned partition into its core-local ready queue
        // before sending BeginWave so woken workers immediately run cached tracks.
        let mut pushed_tasks = 0usize;
        let mut unpushed_local = false;
        let mut worker_dispatched = [false; MAX_WORKERS];
        let mut dispatched_workers = 0usize;

        for (p, &w) in eligible.iter().enumerate().take(active_workers) {
            let plan_len = self.worker_plan_lens[p];
            let mut pushed_for_worker = 0usize;
            for k in 0..plan_len {
                let slot_index = usize::from(self.worker_plan_slots[p][k]);
                if let Some(task) = self.slots[slot_index].take() {
                    match self.shared.worker_queues[w].ready.push((slot_index, task)) {
                        Ok(()) => {
                            pushed_tasks += 1;
                            pushed_for_worker += 1;
                        }
                        Err((slot_index, task)) => {
                            self.slots[slot_index] = Some(task);
                            unpushed_local = true;
                        }
                    }
                }
            }
            if pushed_for_worker == 0 {
                continue;
            }
            let clock_spec = match current_uniform {
                Some(uniform) => WaveClockSpec::uniform(uniform),
                None => WaveClockSpec::general(Arc::clone(&self.clocks[self.active_clock])),
            };
            let total_workers = self.workers.len();
            if self.workers[w]
                .tx
                .push(WorkerRequest::BeginWave {
                    wave_epoch,
                    clock: clock_spec,
                    sample_timing: sample,
                    watch_pauses: self.timing.is_some(),
                    worker_count: total_workers,
                })
                .is_ok()
            {
                worker_dispatched[w] = true;
                self.workers[w].outstanding_waves += 1;
                dispatched_workers += 1;
            }
        }

        if dispatched_workers > 0 {
            // Release epoch store + single SeqCst fence pairs with each worker's
            // SeqCst parked store + SeqCst epoch recheck for lost-wakeup-free signaling.
            self.shared.wave_epoch.store(wave_epoch, Release);
            std::sync::atomic::fence(SeqCst);
            for (w, &dispatched) in worker_dispatched
                .iter()
                .enumerate()
                .take(self.workers.len())
            {
                if dispatched && self.workers[w].parked.load(Relaxed) {
                    self.workers[w].wakeup.signal();
                }
            }
        }

        let mut sampled_ns = [0_u32; MAX_WAVE_TASKS];
        // Coordinator executes its LPT-pinned partition in place with zero queue traffic.
        for k in 0..self.coord_plan_len {
            let idx = usize::from(self.coord_plan_slots[k]);
            if let Some(mut task) = self.slots[idx].take() {
                self.run_local_slot(
                    &mut task,
                    current_uniform,
                    sample.then_some(&mut sampled_ns[idx]),
                );
                self.slots[idx] = Some(task);
            }
        }

        let mut completed_tasks = 0usize;
        if unpushed_local {
            for (idx, ns) in sampled_ns.iter_mut().enumerate().take(total) {
                if let Some(mut task) = self.slots[idx].take() {
                    let was_coord = self.coord_plan_slots[..self.coord_plan_len]
                        .iter()
                        .any(|&c| usize::from(c) == idx);
                    if !was_coord {
                        self.run_local_slot(&mut task, current_uniform, sample.then_some(ns));
                    }
                    self.slots[idx] = Some(task);
                }
            }
        }
        // Help drain any unstarted tasks if a worker is still backed up.
        self.drain_unstarted_ready_inline(
            current_uniform,
            &mut completed_tasks,
            sample.then_some(&mut sampled_ns),
        );

        // The returned slots carry all DSP state and PCM. WaveDone only fences
        // queue reuse. Usually drain each ring in a burst on acknowledgement,
        // but also check for returned slots when an acknowledgement lags.
        let mut worker_done = [false; MAX_WORKERS];
        let mut wait_spins = 0_u32;
        let mut wait_start: Option<Instant> = None;
        let mut stalled_wave = false;
        let join_start = self.timing.as_mut().and_then(|(clock, timing)| {
            timing.parallel_waves = timing.parallel_waves.saturating_add(1);
            (completed_tasks < pushed_tasks && timing.join_ns.is_some()).then(|| clock.try_now_ns())
        });

        while completed_tasks < pushed_tasks {
            let mut any = self.poll_dispatched_replies(
                &worker_dispatched,
                &mut worker_done,
                &mut completed_tasks,
                &mut sampled_ns,
            );
            if (wait_spins & SPIN_CLOCK_CHECK_MASK) == 0
                && completed_tasks < pushed_tasks
                && self.drain_worker_done_queues(&mut completed_tasks, &mut sampled_ns)
            {
                any = true;
            }
            if any {
                wait_spins = 0;
                continue;
            }

            wait_spins = wait_spins.saturating_add(1);
            if wait_spins < SPIN_BEFORE_CLOCK_CHECK {
                std::hint::spin_loop();
                continue;
            }
            if wait_spins == SPIN_BEFORE_CLOCK_CHECK {
                wait_start = Some(Instant::now());
                std::hint::spin_loop();
                continue;
            }
            if (wait_spins & SPIN_CLOCK_CHECK_MASK) != 0 {
                std::hint::spin_loop();
                continue;
            }
            let expired = match self.callback_start {
                Some(start) => start.elapsed() >= self.callback_join_budget,
                None => wait_start.is_some_and(|start| start.elapsed() >= self.stall_budget),
            };
            if !expired {
                std::hint::spin_loop();
                continue;
            }

            // Stall budget expired: ask live workers to stop popping further tasks
            // for this wave, execute any unstarted tasks inline, and drain done rings.
            stalled_wave = true;
            self.shared.abort_wave_epoch.store(wave_epoch, Release);
            self.drain_unstarted_ready_inline(current_uniform, &mut completed_tasks, None);
            self.drain_worker_done_queues(&mut completed_tasks, &mut sampled_ns);
            self.poll_dispatched_replies(
                &worker_dispatched,
                &mut worker_done,
                &mut completed_tasks,
                &mut sampled_ns,
            );

            if completed_tasks < pushed_tasks {
                if self.callback_start.is_some() {
                    // The worker still owns the slot. The engine reclaims an
                    // empty placeholder and rolls the block back. Rejoin only
                    // at a later block boundary, discarding the missed PCM.
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    self.callback_wave.hold();
                    self.late_wave = Some(LateWave {
                        started: Instant::now(),
                        missing: pushed_tasks - completed_tasks,
                        failed: false,
                    });
                    break;
                }
                // At least one live worker is currently mid-DSP holding a track's
                // `Box<WaveTaskSlot>`. Spin with batched clock checks (no RT
                // `sched_yield` syscalls) up to `live_worker_recovery_budget` so
                // a transiently OS-preempted worker completes its single in-flight
                // slot and returns its live `NativeRuntimeChain`, while preventing
                // a genuinely hung worker from wedging a synchronous caller forever.
                let recovery_start = Instant::now();
                let mut recovery_spins = 0_u32;
                let mut recovery_timed_out = false;
                while completed_tasks < pushed_tasks
                    && self.any_pending_worker_alive(&worker_dispatched, &worker_done)
                {
                    if (recovery_spins & SPIN_CLOCK_CHECK_MASK) == 0
                        && recovery_start.elapsed() >= self.live_worker_recovery_budget
                    {
                        recovery_timed_out = true;
                        break;
                    }
                    recovery_spins = recovery_spins.wrapping_add(1);
                    std::hint::spin_loop();
                    self.drain_unstarted_ready_inline(current_uniform, &mut completed_tasks, None);
                    self.drain_worker_done_queues(&mut completed_tasks, &mut sampled_ns);
                    self.poll_dispatched_replies(
                        &worker_dispatched,
                        &mut worker_done,
                        &mut completed_tasks,
                        &mut sampled_ns,
                    );
                }
                self.drain_worker_done_queues(&mut completed_tasks, &mut sampled_ns);
                self.poll_dispatched_replies(
                    &worker_dispatched,
                    &mut worker_done,
                    &mut completed_tasks,
                    &mut sampled_ns,
                );
                if recovery_timed_out && completed_tasks < pushed_tasks {
                    self.shared.worker_exited.store(true, Release);
                    for w in 0..self.workers.len() {
                        if worker_dispatched[w] && !worker_done[w] {
                            self.workers[w].exited.store(true, Release);
                        }
                    }
                }
            }
            break;
        }

        if let Some(start) = join_start
            && let Some((clock, timing)) = &mut self.timing
        {
            timing.join_ns = timing
                .join_ns
                .and_then(|total| total.checked_add(clock.try_elapsed_ns(start)?));
        }

        if sample && !stalled_wave && !self.shared.worker_exited.load(Acquire) {
            let fast_warmup = self.lpt_wave_count <= 40;
            for (idx, &measured) in sampled_ns.iter().enumerate().take(total) {
                let owner = self.slot_owners[idx];
                if measured > 0 && owner < MAX_WAVE_TASKS {
                    let prev = self.owner_ewma_ns[owner];
                    self.owner_ewma_ns[owner] = if prev == 0 {
                        measured
                    } else {
                        // Clamp single-wave OS preemption spikes before updating EWMA.
                        let clamped = measured.min(prev.saturating_mul(3));
                        if fast_warmup {
                            ((u64::from(prev) + u64::from(clamped)) / 2) as u32
                        } else {
                            ((u64::from(prev) * 3 + u64::from(clamped)) / 4) as u32
                        }
                    };
                }
            }
            self.lpt_plan_dirty = true;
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
                Some(DeviceContractError::ProcessingStalled),
            )
        }
    }

    fn reclaim_task_in_place(
        &mut self,
        slot: usize,
        _fallback: &mut [Frame],
        consume: &mut dyn FnMut(&mut [Frame]),
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        if let Some(task) = self.slots.get_mut(slot).and_then(Option::as_mut) {
            task.take_result_in_place(consume)
        } else {
            let owner_index = self.slot_owners.get(slot).copied().unwrap_or(0);
            (
                owner_index,
                NativeRuntimeChain::empty(),
                Some(DeviceContractError::ProcessingStalled),
            )
        }
    }

    fn finish_wave(&mut self) {
        self.staged = 0;
    }
}
