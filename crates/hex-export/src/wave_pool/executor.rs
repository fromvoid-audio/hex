//! `WaveExecutor` trait implementation for [`super::OfflineWaveExecutor`].

use super::*;

impl WaveExecutor for OfflineWaveExecutor {
    fn worker_count(&self) -> usize {
        if self.shared.degraded.load(Relaxed) {
            0
        } else {
            self.workers.len()
        }
    }

    fn min_parallel_tasks(&self) -> usize {
        OFFLINE_MIN_WAVE_TASKS
    }

    fn max_wave_frames(&self) -> usize {
        OFFLINE_WIDE_WAVE_FRAMES
    }

    fn prepare_clock(&mut self) -> Option<&mut WaveClockWindow> {
        if self.staged != 0 {
            return None;
        }
        Arc::get_mut(&mut self.clock)
    }

    fn push_task(
        &mut self,
        audio: &[Frame],
        spec: hex_engine::wave_executor::WaveSlotSpec<'_>,
    ) -> Result<usize, NativeRuntimeChain> {
        if self.staged >= self.local_slots.len()
            || audio.len() > OFFLINE_WIDE_WAVE_FRAMES
            || spec.stage_end.saturating_sub(spec.stage_start) > MAX_WAVE_STAGES
            || (spec.compensated
                && spec.stage_arrivals.len() < spec.stage_end.saturating_sub(spec.stage_start))
        {
            return Err(spec.chain);
        }
        let slot_index = self.staged;
        let Some(task) = self.local_slots[slot_index].as_deref_mut() else {
            return Err(spec.chain);
        };
        let owner_index = spec.owner_index;
        task.load(audio, spec);
        self.slot_owners[slot_index] = owner_index;
        self.staged += 1;
        Ok(slot_index)
    }

    fn stage_task_in_place(
        &mut self,
        fallback: &mut [Frame],
        spec: hex_engine::wave_executor::WaveSlotSpec<'_>,
        fill: &mut dyn FnMut(&mut [Frame]) -> bool,
    ) -> Result<usize, NativeRuntimeChain> {
        let frames = fallback.len();
        if self.staged >= self.local_slots.len()
            || frames > OFFLINE_WIDE_WAVE_FRAMES
            || spec.stage_end.saturating_sub(spec.stage_start) > MAX_WAVE_STAGES
            || (spec.compensated
                && spec.stage_arrivals.len() < spec.stage_end.saturating_sub(spec.stage_start))
        {
            return Err(spec.chain);
        }
        let slot_index = self.staged;
        let Some(task) = self.local_slots[slot_index].as_deref_mut() else {
            return Err(spec.chain);
        };
        if !fill(&mut task.buffer[..frames]) {
            return Err(spec.chain);
        }
        let owner_index = spec.owner_index;
        task.load_in_place(frames, spec);
        self.slot_owners[slot_index] = owner_index;
        self.staged += 1;
        Ok(slot_index)
    }

    fn execute_staged(&mut self) {
        let total = self.staged;
        if total < OFFLINE_MIN_WAVE_TASKS
            || self.workers.is_empty()
            || self.shared.degraded.load(Acquire)
        {
            self.execute_inline();
            return;
        }

        let threads = (self.workers.len() + 1).min(total);
        let active_workers = threads - 1;
        let use_lpt = total >= PARALLEL_WAVE_MIN_TASKS;

        self.apply_plan_for_wave(total, threads, use_lpt);

        let sample =
            use_lpt && (self.lpt_wave_count < 40 || self.lpt_wave_count.is_multiple_of(127));
        if use_lpt {
            self.lpt_wave_count = self.lpt_wave_count.wrapping_add(1);
            self.last_lpt_sampled = sample;
            self.last_lpt_len = total;
        }

        let current_uniform = self.clock.uniform_clock();
        for w in 0..active_workers {
            let ch = &self.shared.channels[w];
            ch.sample_timing.store(sample, Relaxed);
            let count = self.worker_plan_lens[w];
            let mut batch = lock_unpoison(&ch.batch);
            batch.len = count;
            batch.completed = 0;
            for k in 0..count {
                let idx = self.worker_plan_slots[w][k];
                batch.slot_indices[k] = idx;
                batch.slots[k] = self.local_slots[usize::from(idx)].take();
            }
            batch.clock_mode = match current_uniform {
                Some(uniform) => {
                    if let Some(delta) = self.worker_uniform_bases[w].as_ref().and_then(|base| {
                        let delta = uniform.frame_delta_from(base)?;
                        base.advanced(delta)?;
                        Some(delta)
                    }) {
                        BatchClockMode::UniformDelta(delta)
                    } else {
                        self.worker_uniform_bases[w] = Some(uniform);
                        batch.uniform_base = Some(uniform);
                        BatchClockMode::UniformBase
                    }
                }
                None => BatchClockMode::General(Arc::clone(&self.clock)),
            };
            drop(batch);
            let next_epoch = self.worker_epochs[w].wrapping_add(1);
            self.worker_epochs[w] = next_epoch;
            ch.epoch.store(next_epoch, Release);
        }
        // Single SeqCst fence pairs with each worker's `parked.store(true, SeqCst)`
        // + `epoch.load(SeqCst)` so no worker can park after missing a dispatch.
        fence(SeqCst);
        let mut need_notify = false;
        for w in 0..active_workers {
            if self.shared.channels[w].parked.load(Relaxed) {
                need_notify = true;
            }
        }
        if need_notify {
            let guard = lock_unpoison(&self.shared.park_lock);
            self.shared.park_cvar.notify_all();
            drop(guard);
        }

        let mut sampled_ns = [0_u32; MAX_WAVE_TASKS];
        // Coordinator executes its pinned partition directly with zero mutex locks.
        if let Some(uniform) = current_uniform {
            for k in 0..self.coord_plan_len {
                let idx = usize::from(self.coord_plan_slots[k]);
                if let Some(task) = self.local_slots[idx].as_deref_mut() {
                    if sample {
                        let t0 = Instant::now();
                        task.run_uniform(&uniform);
                        sampled_ns[idx] = t0.elapsed().as_nanos().min(u128::from(u32::MAX)) as u32;
                    } else {
                        task.run_uniform(&uniform);
                    }
                }
            }
        } else {
            for k in 0..self.coord_plan_len {
                let idx = usize::from(self.coord_plan_slots[k]);
                if let Some(task) = self.local_slots[idx].as_deref_mut() {
                    if sample {
                        let t0 = Instant::now();
                        task.run(&self.clock);
                        sampled_ns[idx] = t0.elapsed().as_nanos().min(u128::from(u32::MAX)) as u32;
                    } else {
                        task.run(&self.clock);
                    }
                }
            }
        }

        // Wait for each dispatched worker and immediately reclaim its slot pointers.
        // Bound active spinning before yielding so oversubscribed exports do not
        // starve workers competing for the same CPU cores.
        const COORDINATOR_SPIN_BUDGET: u32 = 256;
        let mut degraded = false;
        for w in 0..active_workers {
            let target = self.worker_epochs[w];
            let ch = &self.shared.channels[w];
            let mut spins = 0_u32;
            while ch.done_epoch.0.load(Acquire) != target {
                if self.shared.degraded.load(Acquire) {
                    degraded = true;
                    break;
                }
                if spins < COORDINATOR_SPIN_BUDGET {
                    spins += 1;
                    std::hint::spin_loop();
                } else {
                    std::thread::yield_now();
                }
            }
            let mut batch = lock_unpoison(&ch.batch);
            let count = batch.len;
            let completed = batch.completed;
            if let Some(err) = batch.clock_error.take() {
                self.last_clock_error = Some(err);
                self.worker_uniform_bases[w] = None;
                degraded = true;
            }
            for k in 0..count {
                let idx = usize::from(batch.slot_indices[k]);
                if sample && k < completed {
                    sampled_ns[idx] = batch.last_ns[k];
                }
                if let Some(mut slot) = batch.slots[k].take() {
                    if k >= completed {
                        if let Some(uniform) = current_uniform {
                            slot.run_uniform(&uniform);
                        } else {
                            slot.run(&self.clock);
                        }
                    }
                    self.local_slots[idx] = Some(slot);
                }
            }
            batch.len = 0;
            batch.completed = 0;
            batch.clock_mode = BatchClockMode::UniformDelta(0);
            drop(batch);
        }

        if degraded || self.shared.degraded.load(Acquire) {
            return;
        }

        // Attribute measured durations while `self.slot_owners[..total]` matches
        // this exact wave, so prologue/steady/epilogue waves never misattribute EWMA.
        if sample {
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
        if let Some(Some(task)) = self.local_slots.get_mut(slot) {
            task.take_result(audio_out)
        } else {
            (
                0,
                NativeRuntimeChain::empty(),
                Some(DeviceContractError::InvalidDescriptor),
            )
        }
    }

    fn reclaim_task_in_place(
        &mut self,
        slot: usize,
        _fallback: &mut [Frame],
        consume: &mut dyn FnMut(&mut [Frame]),
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        if let Some(Some(task)) = self.local_slots.get_mut(slot) {
            task.take_result_in_place(consume)
        } else {
            (
                0,
                NativeRuntimeChain::empty(),
                Some(DeviceContractError::InvalidDescriptor),
            )
        }
    }

    fn finish_wave(&mut self) {
        self.staged = 0;
    }

    fn slot_capacity(&self) -> usize {
        self.local_slots.len()
    }
}
