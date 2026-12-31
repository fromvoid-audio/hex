//! Wave eligibility analysis, parallel task staging, execution, and reclamation
//! for compensated block routing.
mod stage;

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WaveOwnerKind {
    Inline,
    PureNative,
    Hybrid,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StagedWaveMode {
    None,
    /// Single-pass pure-native wave currently waiting in `WaveExecutor` for reclamation.
    Parallel,
    /// Multi-pass hybrid wave whose staged owners have completed all effect stages
    /// into their scratch slices and only need post-fader/return finishing in order.
    HybridFinished,
}

pub(super) struct StagedWave {
    pub(super) slots: [Option<usize>; crate::wave_executor::MAX_WAVE_TASKS],
    pub(super) owners: [Option<crate::signal_graph::Owner>; crate::wave_executor::MAX_WAVE_TASKS],
    pub(super) mode: StagedWaveMode,
}

impl StagedWave {
    #[inline]
    pub(super) fn none() -> Self {
        Self {
            slots: [None; crate::wave_executor::MAX_WAVE_TASKS],
            owners: [None; crate::wave_executor::MAX_WAVE_TASKS],
            mode: StagedWaveMode::None,
        }
    }
}

pub(super) struct ParallelWaveCall<'a, P: MediaPages + ?Sized> {
    pub(super) owner_wave: crate::signal_graph::OwnerWave,
    pub(super) history_ready: bool,
    pub(super) pages: Option<&'a mut P>,
    pub(super) inputs: RenderBlockInputs<'a>,
    pub(super) stage: ForeignRenderStage<'a>,
}

impl SessionPlayback {
    pub(super) fn try_execute_parallel_wave<P: MediaPages + ?Sized>(
        &mut self,
        ctx: &RouteBlockContext<'_>,
        call: ParallelWaveCall<'_, P>,
        io: &mut RouteBlockWaveIo<'_, '_, '_, '_, '_>,
    ) -> Result<StagedWave, SessionPlaybackError> {
        let ParallelWaveCall {
            owner_wave,
            history_ready,
            mut pages,
            inputs,
            stage,
        } = call;
        let ForeignRenderStage {
            foreign,
            external,
            daw,
        } = stage;
        let observer = &*io.observer;
        let recorded_track = io
            .capture
            .as_deref()
            .and_then(|sink| sink.recorded_source())
            .map(|source| source.track());
        let min_tasks = io
            .wave
            .as_deref()
            .map_or(crate::wave_executor::PARALLEL_WAVE_MIN_TASKS, |exec| {
                exec.min_parallel_tasks().max(2)
            });
        let mut staged = StagedWave::none();
        let wave_len = owner_wave.end - owner_wave.start;
        if !(min_tasks..=crate::wave_executor::MAX_WAVE_TASKS).contains(&wave_len) {
            return Ok(staged);
        }

        let mut kinds = [WaveOwnerKind::Inline; crate::wave_executor::MAX_WAVE_TASKS];
        let mut owners = [None; crate::wave_executor::MAX_WAVE_TASKS];
        let mut pure_count = 0usize;
        let mut hybrid_count = 0usize;
        let mut base_max_delay = 0usize;
        let mut high_delays = [0u32; crate::wave_executor::WAVE_CLOCK_HIGH_DELAY_WINDOWS];
        let mut high_delay_count = 0usize;
        let source_dragged = native_parameter_input::processing_targets_any_source(
            &self.native_input.native_parameter_state,
            &self.native_input.live_native_input,
        );
        let precompute = self.revision.wave_precompute;
        let mut wave_uses_external = false;
        {
            let compensation = self
                .compensation
                .as_ref()
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let base_limit_u32 = crate::wave_executor::WAVE_CLOCK_HISTORY_FRAMES as u32;
            let horizon = compensation.horizon();
            // A fresh uniform run has exactly one arrival per stage clock.
            // Partial history and external automation need the inline splitter.
            let cold_start = !history_ready
                && external.is_none()
                && matches!(ctx.stamps, IncomingStamps::Uniform(_))
                && compensation.delays.valid_stamp_len() == 0;
            let check_stage_delays =
                |devices: &[usize],
                 high_delays: &mut [u32; crate::wave_executor::WAVE_CLOCK_HIGH_DELAY_WINDOWS],
                 high_delay_count: &mut usize,
                 base_max_delay: &mut usize|
                 -> bool {
                    let mut pending = [0u32; crate::wave_executor::MAX_WAVE_STAGES * 2];
                    let mut pending_len = 0usize;
                    let mut local_base = 0usize;
                    for &node in devices {
                        let planned = &compensation.graph.plan.nodes()[node];
                        for delay in [planned.input_arrival_frames, planned.output_arrival_frames] {
                            if delay > horizon {
                                return false;
                            }
                            if delay <= base_limit_u32 {
                                local_base = local_base.max(delay as usize);
                            } else if !high_delays[..*high_delay_count].contains(&delay)
                                && !pending[..pending_len].contains(&delay)
                            {
                                if *high_delay_count + pending_len >= high_delays.len() {
                                    return false;
                                }
                                pending[pending_len] = delay;
                                pending_len += 1;
                            }
                        }
                    }
                    for &delay in &pending[..pending_len] {
                        high_delays[*high_delay_count] = delay;
                        *high_delay_count += 1;
                    }
                    *base_max_delay = (*base_max_delay).max(local_base);
                    true
                };
            for local in 0..wave_len {
                let owner = if let Some(pm) = self.aux_routers.processor_midi_router.as_deref() {
                    *pm.owner_order
                        .get(owner_wave.start + local)
                        .ok_or(SessionPlaybackError::DeviceRuntime)?
                } else {
                    compensation.graph.owner_order[owner_wave.start + local]
                };
                match owner {
                    crate::signal_graph::Owner::Track(index) => {
                        let is_pure = precompute.track_static_eligible(index);
                        let is_hybrid = precompute.track_hybrid_eligible(index);
                        if !history_ready && !cold_start && !is_pure {
                            continue;
                        }
                        if recorded_track == Some(self.scratch.routes[index].id.value())
                            || (!is_pure && !is_hybrid)
                            || ctx.source_input_receiver == Some(index)
                            || self.source_effects.has_chain(index)
                            || (!ctx.playing
                                && self
                                    .mutable_instruments
                                    .get(index)
                                    .and_then(Option::as_ref)
                                    .is_some_and(|runtime| runtime.is_source_owner()))
                            || self
                                .aux_routers
                                .processor_midi_router
                                .as_deref()
                                .is_some_and(|pm| pm.participates_in_routing(index))
                        {
                            continue;
                        }
                        let route = self.scratch.routes[index];
                        let chain_owner = crate::ProcessorChainOwner::Track(route.id.value());
                        let dragged = native_parameter_input::processing_targets_owner(
                            &self.native_input.native_parameter_state,
                            &self.native_input.live_native_input,
                            chain_owner,
                        ) || (source_dragged
                            && self
                                .mutable_instruments
                                .get(index)
                                .and_then(Option::as_ref)
                                .is_some());
                        if dragged {
                            continue;
                        }
                        let observed = observer
                            .as_deref()
                            .is_some_and(|obs| obs.observes_owner(chain_owner));
                        if observed {
                            continue;
                        }
                        let keyboard_track = self
                            .live_input
                            .computer_keyboard
                            .as_ref()
                            .is_some_and(|kb| !kb.is_source_input() && kb.track() == route.id);
                        if keyboard_track {
                            continue;
                        }
                        // Leave the clock lookback empty on a fresh start. The
                        // worker splits at each arrival against incoming stamps.
                        let delays_ok = precompute.track_zero_delay(index)
                            || cold_start
                            || (history_ready
                                && check_stage_delays(
                                    &compensation.graph.tracks[index].devices,
                                    &mut high_delays,
                                    &mut high_delay_count,
                                    &mut base_max_delay,
                                ));
                        if delays_ok {
                            owners[local] = Some(owner);
                            if is_hybrid {
                                kinds[local] = WaveOwnerKind::Hybrid;
                                hybrid_count += 1;
                            } else {
                                kinds[local] = WaveOwnerKind::PureNative;
                                pure_count += 1;
                            }
                            if external.is_some() && precompute.track_has_scalar_automation(index) {
                                wave_uses_external = true;
                            }
                        }
                    }
                    crate::signal_graph::Owner::Return(index) => {
                        if !history_ready {
                            continue;
                        }
                        let is_pure = precompute.return_static_eligible(index);
                        let is_hybrid = precompute.return_hybrid_eligible(index);
                        if !is_pure && !is_hybrid {
                            continue;
                        }
                        let bus_id = self.revision.arrangement().return_buses()[index].id.value();
                        let chain_owner = crate::ProcessorChainOwner::Return(bus_id);
                        if native_parameter_input::processing_targets_owner(
                            &self.native_input.native_parameter_state,
                            &self.native_input.live_native_input,
                            chain_owner,
                        ) {
                            continue;
                        }
                        let observed = observer
                            .as_deref()
                            .is_some_and(|obs| obs.observes_owner(chain_owner));
                        if observed {
                            continue;
                        }
                        let delays_ok = precompute.return_zero_delay(index)
                            || check_stage_delays(
                                &compensation.graph.returns[index].devices,
                                &mut high_delays,
                                &mut high_delay_count,
                                &mut base_max_delay,
                            );
                        if delays_ok {
                            owners[local] = Some(owner);
                            if is_hybrid {
                                kinds[local] = WaveOwnerKind::Hybrid;
                                hybrid_count += 1;
                            } else {
                                kinds[local] = WaveOwnerKind::PureNative;
                                pure_count += 1;
                            }
                            if external.is_some() && precompute.return_has_scalar_automation(index)
                            {
                                wave_uses_external = true;
                            }
                        }
                    }
                }
            }
        }

        if pure_count + hybrid_count < min_tasks {
            return Ok(staged);
        }
        if hybrid_count > 0 {
            return self.execute_hybrid_parallel_wave(
                hybrid_wave::HybridWavePlan {
                    kinds,
                    owners,
                    wave_len,
                    min_tasks,
                    base_max_delay,
                    high_delays,
                    high_delay_count,
                    wave_uses_external,
                },
                ctx,
                pages,
                inputs,
                ForeignRenderStage {
                    foreign,
                    external,
                    daw,
                },
                io,
            );
        }

        let scratch = &mut *io.scratch;
        let wave = &mut *io.wave;
        let return_written_mask = &mut *io.return_written_mask;
        let Some(exec) = wave.as_deref_mut() else {
            return Ok(staged);
        };
        let Some(clock_window) = exec.prepare_clock() else {
            return Ok(staged);
        };
        let Some(compensation) = self.compensation.as_ref() else {
            exec.finish_wave();
            return Err(SessionPlaybackError::DeviceRuntime);
        };
        clock_window.fill_from_compensated_delays(
            &compensation.delays,
            ctx.stamps,
            base_max_delay,
            &mut high_delays[..high_delay_count],
        );
        if wave_uses_external
            && let (Some(bindings), Some(external)) =
                (self.revision.scalar_automation.as_deref(), external)
        {
            clock_window.fill_external_automation(bindings, external, ctx.count);
        }

        let mut prep_err: Option<SessionPlaybackError> = None;
        for (local, &kind) in kinds.iter().enumerate().take(wave_len) {
            if kind != WaveOwnerKind::PureNative {
                continue;
            }
            let Some(owner) = owners[local] else {
                prep_err = Some(SessionPlaybackError::DeviceRuntime);
                break;
            };
            match owner {
                crate::signal_graph::Owner::Track(index) => {
                    match self.stage_parallel_track_task(
                        index,
                        ctx,
                        scratch,
                        pages.as_deref_mut(),
                        exec,
                        inputs,
                    ) {
                        Ok(slot) => {
                            staged.slots[local] = Some(slot);
                            staged.owners[local] = Some(owner);
                        }
                        Err(err) => {
                            prep_err = Some(err);
                            break;
                        }
                    }
                }
                crate::signal_graph::Owner::Return(index) => {
                    match self.stage_parallel_return_task(index, ctx, exec, return_written_mask) {
                        Ok(slot) => {
                            staged.slots[local] = Some(slot);
                            staged.owners[local] = Some(owner);
                        }
                        Err(err) => {
                            prep_err = Some(err);
                            break;
                        }
                    }
                }
            }
        }

        if let Some(err) = prep_err {
            let mut discard = [[0.0; 2]; 256];
            for local in 0..wave_len {
                if let Some(slot) = staged.slots[local] {
                    let (owner_index, chain, _) = exec.reclaim_task(slot, &mut discard[..1]);
                    match staged.owners[local] {
                        Some(crate::signal_graph::Owner::Track(_)) => {
                            self.device_chains[owner_index] = chain;
                        }
                        Some(crate::signal_graph::Owner::Return(index)) => {
                            self.return_chains[index] = chain;
                        }
                        None => {}
                    }
                }
            }
            exec.finish_wave();
            return Err(err);
        }

        exec.execute_staged();
        staged.mode = StagedWaveMode::Parallel;
        Ok(staged)
    }
}
