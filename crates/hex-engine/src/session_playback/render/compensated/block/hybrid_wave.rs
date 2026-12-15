//! Hybrid stage-range parallel wave execution for compensated tracks and Return
//! buses that mix native and foreign (e.g. VST3) effect stages.
//!
//! Pure-native waves take the single-pass zero-copy fast path in `parallel_wave`.
//! When a topological wave includes at least one hybrid owner alongside enough
//! native-bearing owners (`>= min_tasks`), this module:
//! 1. Prepares source/instrument audio for every pure-native and hybrid owner
//!    into its independent per-owner scratch slice (`resident_sources[index]`
//!    for tracks, `returns[index]` for Return buses).
//! 2. Alternates coordinator-side execution of leading foreign stages with
//!    parallel `WaveExecutor` dispatch of contiguous native stage runs
//!    `[stage_start..stage_end)` across all ready pure-native and hybrid owners.
//! 3. Hands completed owners to `finish_hybrid_wave_owner` in exact wave order
//!    so faders, sends, group routing, and captures remain bit-identical to
//!    serial execution.
use super::*;
use crate::wave_executor::{
    MAX_WAVE_STAGES, MAX_WAVE_TASKS, WAVE_CLOCK_HIGH_DELAY_WINDOWS, WaveSlotSpec, WaveStageArrival,
};

#[inline]
fn is_foreign_stage(chain: &[hex_lattice::PreparedRuntimeInstance], stage: usize) -> bool {
    chain.get(stage).is_some_and(|entry| {
        matches!(
            entry.definition,
            Some(hex_lattice::PreparedProcessorFactory::Foreign(_))
        )
    })
}

pub(super) struct HybridWavePlan {
    pub(super) kinds: [parallel_wave::WaveOwnerKind; MAX_WAVE_TASKS],
    pub(super) owners: [Option<crate::signal_graph::Owner>; MAX_WAVE_TASKS],
    pub(super) wave_len: usize,
    pub(super) min_tasks: usize,
    pub(super) base_max_delay: usize,
    pub(super) high_delays: [u32; WAVE_CLOCK_HIGH_DELAY_WINDOWS],
    pub(super) high_delay_count: usize,
    pub(super) wave_uses_external: bool,
}

impl SessionPlayback {
    pub(super) fn execute_hybrid_parallel_wave<P: MediaPages + ?Sized>(
        &mut self,
        mut plan: HybridWavePlan,
        ctx: &RouteBlockContext<'_>,
        mut pages: Option<&mut P>,
        inputs: RenderBlockInputs<'_>,
        stage: ForeignRenderStage<'_>,
        io: &mut RouteBlockWaveIo<'_, '_, '_, '_, '_>,
    ) -> Result<parallel_wave::StagedWave, SessionPlaybackError> {
        let ForeignRenderStage {
            foreign,
            external,
            daw,
        } = stage;
        let count = ctx.count;
        let mut staged = parallel_wave::StagedWave::none();
        let mut cursors = [0usize; MAX_WAVE_TASKS];
        let mut device_counts = [0usize; MAX_WAVE_TASKS];

        // 1. Prepare audio for every pure-native and hybrid owner in this wave.
        for (local, device_count) in device_counts.iter_mut().enumerate().take(plan.wave_len) {
            if plan.kinds[local] == parallel_wave::WaveOwnerKind::Inline {
                continue;
            }
            let owner = plan.owners[local].ok_or(SessionPlaybackError::DeviceRuntime)?;
            match owner {
                crate::signal_graph::Owner::Track(index) => {
                    let work_start = self.telemetry.render_work.track(index);
                    let prep_res = self.prepare_parallel_track_audio(
                        index,
                        ctx,
                        &mut io.scratch.audio[..count],
                        &mut io.scratch.generator[..count],
                        pages.as_deref_mut(),
                        inputs,
                    );
                    self.telemetry.render_work.finish(work_start);
                    prep_res?;
                    self.scratch.resident_sources[index][..count]
                        .copy_from_slice(&io.scratch.audio[..count]);
                    *device_count = self
                        .compensation
                        .as_ref()
                        .ok_or(SessionPlaybackError::DeviceRuntime)?
                        .graph
                        .tracks[index]
                        .devices
                        .len();
                }
                crate::signal_graph::Owner::Return(index) => {
                    if index < 64 && (*io.return_written_mask & (1_u64 << index)) == 0 {
                        self.scratch.returns[index][..count].fill([0.0; 2]);
                        *io.return_written_mask |= 1_u64 << index;
                    }
                    *device_count = self
                        .compensation
                        .as_ref()
                        .ok_or(SessionPlaybackError::DeviceRuntime)?
                        .graph
                        .returns[index]
                        .devices
                        .len();
                }
            }
            staged.owners[local] = Some(owner);
        }

        // 2. Alternate inline foreign stages and parallel native stage-range waves.
        loop {
            // 2a. Advance any leading foreign stages inline on the coordinator thread.
            for local in 0..plan.wave_len {
                if plan.kinds[local] != parallel_wave::WaveOwnerKind::Hybrid {
                    continue;
                }
                let end = device_counts[local];
                if cursors[local] >= end {
                    continue;
                }
                let owner = plan.owners[local].ok_or(SessionPlaybackError::DeviceRuntime)?;
                let mut stage_idx = cursors[local];
                let start_idx = stage_idx;
                while stage_idx < end && self.owner_stage_is_foreign(owner, stage_idx) {
                    stage_idx += 1;
                }
                if stage_idx > start_idx {
                    self.run_hybrid_owner_stages_inline(
                        owner,
                        start_idx..stage_idx,
                        ctx,
                        io.scratch,
                        io.observer,
                        ForeignRenderStage {
                            foreign,
                            external,
                            daw,
                        },
                    )?;
                    cursors[local] = stage_idx;
                }
            }

            // 2b. Collect contiguous ready native stage runs across all active owners.
            let mut native_runs = [None; MAX_WAVE_TASKS];
            let mut ready_native = 0usize;
            for local in 0..plan.wave_len {
                let kind = plan.kinds[local];
                if kind == parallel_wave::WaveOwnerKind::Inline {
                    continue;
                }
                let start = cursors[local];
                let total = device_counts[local];
                if start >= total {
                    continue;
                }
                let owner = plan.owners[local].ok_or(SessionPlaybackError::DeviceRuntime)?;
                let run_end = if kind == parallel_wave::WaveOwnerKind::PureNative {
                    total
                } else {
                    let mut s = start;
                    while s < total && !self.owner_stage_is_foreign(owner, s) {
                        s += 1;
                    }
                    s
                };
                if run_end > start {
                    native_runs[local] = Some((start, run_end));
                    ready_native += 1;
                }
            }

            if ready_native == 0 {
                break;
            }

            // 2c. Dispatch ready native runs in parallel when at least `min_tasks` are ready.
            let mut ran_parallel = false;
            if ready_native >= plan.min_tasks
                && let Some(exec) = io.wave.as_deref_mut()
                && let Some(clock_window) = exec.prepare_clock()
            {
                let Some(compensation) = self.compensation.as_ref() else {
                    exec.finish_wave();
                    return Err(SessionPlaybackError::DeviceRuntime);
                };
                clock_window.fill_from_compensated_delays(
                    &compensation.delays,
                    ctx.stamps,
                    plan.base_max_delay,
                    &mut plan.high_delays[..plan.high_delay_count],
                );
                if plan.wave_uses_external
                    && let (Some(bindings), Some(external)) =
                        (self.revision.scalar_automation.as_deref(), external)
                {
                    clock_window.fill_external_automation(bindings, external, count);
                }

                let mut pushed_slots = [None; MAX_WAVE_TASKS];
                let mut prep_err: Option<SessionPlaybackError> = None;
                for local in 0..plan.wave_len {
                    let Some((stage_start, stage_end)) = native_runs[local] else {
                        continue;
                    };
                    let Some(owner) = plan.owners[local] else {
                        prep_err = Some(SessionPlaybackError::DeviceRuntime);
                        break;
                    };
                    match self.push_hybrid_native_run(owner, stage_start, stage_end, ctx, exec) {
                        Ok(slot) => pushed_slots[local] = Some(slot),
                        Err(err) => {
                            prep_err = Some(err);
                            break;
                        }
                    }
                }

                if let Some(err) = prep_err {
                    let mut discard = [[0.0; 2]; 1];
                    for (local, slot) in pushed_slots.iter().enumerate().take(plan.wave_len) {
                        if let Some(slot) = *slot {
                            let (owner_index, chain, _) = exec.reclaim_task(slot, &mut discard);
                            match plan.owners[local] {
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

                let mut pass_err: Option<SessionPlaybackError> = None;
                for (local, slot) in pushed_slots.iter().enumerate().take(plan.wave_len) {
                    let Some(slot) = *slot else {
                        continue;
                    };
                    match plan.owners[local] {
                        Some(crate::signal_graph::Owner::Track(index)) => {
                            let (owner_index, chain, err) = exec.reclaim_task(
                                slot,
                                &mut self.scratch.resident_sources[index][..count],
                            );
                            self.device_chains[owner_index] = chain;
                            if err.is_some() && pass_err.is_none() {
                                pass_err = Some(SessionPlaybackError::Arrangement(
                                    "native effect processing failed",
                                ));
                            }
                        }
                        Some(crate::signal_graph::Owner::Return(index)) => {
                            let (_, chain, err) =
                                exec.reclaim_task(slot, &mut self.scratch.returns[index][..count]);
                            self.return_chains[index] = chain;
                            if err.is_some() && pass_err.is_none() {
                                pass_err = Some(SessionPlaybackError::Arrangement(
                                    "native effect processing failed",
                                ));
                            }
                        }
                        None => {}
                    }
                }
                exec.finish_wave();
                if let Some(err) = pass_err {
                    return Err(err);
                }
                for local in 0..plan.wave_len {
                    if let Some((_, stage_end)) = native_runs[local] {
                        cursors[local] = stage_end;
                    }
                }
                ran_parallel = true;
            }

            if !ran_parallel {
                for local in 0..plan.wave_len {
                    let Some((stage_start, stage_end)) = native_runs[local] else {
                        continue;
                    };
                    let owner = plan.owners[local].ok_or(SessionPlaybackError::DeviceRuntime)?;
                    self.run_hybrid_owner_stages_inline(
                        owner,
                        stage_start..stage_end,
                        ctx,
                        io.scratch,
                        io.observer,
                        ForeignRenderStage {
                            foreign,
                            external,
                            daw,
                        },
                    )?;
                    cursors[local] = stage_end;
                }
            }
        }

        staged.mode = parallel_wave::StagedWaveMode::HybridFinished;
        Ok(staged)
    }

    pub(super) fn finish_hybrid_wave_owner(
        &mut self,
        owner: crate::signal_graph::Owner,
        ctx: &RouteBlockContext<'_>,
        io: &mut RouteBlockWaveIo<'_, '_, '_, '_, '_>,
        wave_err: &mut Option<SessionPlaybackError>,
    ) {
        let count = ctx.count;
        match owner {
            crate::signal_graph::Owner::Track(index) => {
                let work_start = self.telemetry.render_work.track(index);
                let res = self.finish_compensated_track_block(
                    index,
                    ctx,
                    io.scratch,
                    true,
                    io.capture,
                    io.return_written_mask,
                );
                self.telemetry.render_work.finish(work_start);
                if let Err(err) = res {
                    *wave_err = Some(err);
                }
            }
            crate::signal_graph::Owner::Return(index) => {
                let has_feeds = self.compensation.as_ref().is_some_and(|c| {
                    let ret = &c.graph.returns[index];
                    !ret.feeds.is_empty() || !ret.audio_feeds.is_empty()
                });
                let work_start = self.telemetry.render_work.return_bus(index);
                let res = if has_feeds {
                    io.scratch.send[..count].copy_from_slice(&self.scratch.returns[index][..count]);
                    self.finish_compensated_return_from_send_buf(
                        index,
                        ctx,
                        io.scratch,
                        io.capture,
                        io.return_written_mask,
                    )
                } else {
                    self.finish_compensated_return_in_place(index, ctx, io.capture)
                };
                self.telemetry.render_work.finish(work_start);
                if let Err(err) = res {
                    *wave_err = Some(err);
                }
            }
        }
    }

    #[inline]
    fn owner_stage_is_foreign(&self, owner: crate::signal_graph::Owner, stage: usize) -> bool {
        match owner {
            crate::signal_graph::Owner::Track(index) => is_foreign_stage(
                &self.revision.arrangement().tracks()[index].device_chain,
                stage,
            ),
            crate::signal_graph::Owner::Return(index) => is_foreign_stage(
                &self.revision.arrangement().return_buses()[index].device_chain,
                stage,
            ),
        }
    }

    fn run_hybrid_owner_stages_inline(
        &mut self,
        owner: crate::signal_graph::Owner,
        stages: std::ops::Range<usize>,
        ctx: &RouteBlockContext<'_>,
        scratch: &mut RouteBlockScratch,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
        stage_io: ForeignRenderStage<'_>,
    ) -> Result<(), SessionPlaybackError> {
        let ForeignRenderStage {
            foreign,
            external,
            daw: _,
        } = stage_io;
        let count = ctx.count;
        let work_start = match owner {
            crate::signal_graph::Owner::Track(index) => self.telemetry.render_work.track(index),
            crate::signal_graph::Owner::Return(index) => {
                self.telemetry.render_work.return_bus(index)
            }
        };
        let res: Result<(), SessionPlaybackError> = (|| {
            let compensation = self
                .compensation
                .as_mut()
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let mut stage_window = crate::signal_graph::BlockStageWindow {
                offset: ctx.frame_offset,
                stamps: ctx.stamps,
                stamp_summary: ctx.stamp_summary,
                key_taps: &[],
                key_buf: &mut scratch.key,
            };
            match owner {
                crate::signal_graph::Owner::Track(index) => {
                    let buf = &mut self.scratch.resident_sources[index][..count];
                    let chain = &mut self.device_chains[index];
                    for stage in stages {
                        let node = compensation.graph.tracks[index].devices[stage];
                        compensation
                            .process_effect_stage_block(
                                node,
                                stage,
                                chain,
                                buf,
                                &mut stage_window,
                                crate::native_parameter_input::StageIo {
                                    input: native_parameter_input::active_processing_mut(
                                        &mut self.native_input.native_parameter_state,
                                        &mut self.native_input.live_native_input,
                                    ),
                                    external,
                                    foreign,
                                    key: None,
                                    observer,
                                },
                            )
                            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                    }
                }
                crate::signal_graph::Owner::Return(index) => {
                    let buf = &mut self.scratch.returns[index][..count];
                    let chain = &mut self.return_chains[index];
                    for stage in stages {
                        let node = compensation.graph.returns[index].devices[stage];
                        compensation
                            .process_effect_stage_block(
                                node,
                                stage,
                                chain,
                                buf,
                                &mut stage_window,
                                crate::native_parameter_input::StageIo {
                                    input: native_parameter_input::active_processing_mut(
                                        &mut self.native_input.native_parameter_state,
                                        &mut self.native_input.live_native_input,
                                    ),
                                    external,
                                    foreign,
                                    key: None,
                                    observer,
                                },
                            )
                            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                    }
                }
            }
            Ok(())
        })();
        self.telemetry.render_work.finish(work_start);
        res
    }

    fn push_hybrid_native_run(
        &mut self,
        owner: crate::signal_graph::Owner,
        stage_start: usize,
        stage_end: usize,
        ctx: &RouteBlockContext<'_>,
        exec: &mut dyn crate::wave_executor::WaveExecutor,
    ) -> Result<usize, SessionPlaybackError> {
        let count = ctx.count;
        let run_len = stage_end.saturating_sub(stage_start);
        if run_len == 0 || run_len > MAX_WAVE_STAGES {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        let mut arrivals = [WaveStageArrival::default(); MAX_WAVE_STAGES];
        {
            let compensation = self
                .compensation
                .as_ref()
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let devices = match owner {
                crate::signal_graph::Owner::Track(index) => {
                    &compensation.graph.tracks[index].devices
                }
                crate::signal_graph::Owner::Return(index) => {
                    &compensation.graph.returns[index].devices
                }
            };
            for (offset, &node) in devices[stage_start..stage_end].iter().enumerate() {
                let planned = &compensation.graph.plan.nodes()[node];
                arrivals[offset] = WaveStageArrival {
                    input_delay: planned.input_arrival_frames,
                    output_delay: planned.output_arrival_frames,
                };
            }
        }
        match owner {
            crate::signal_graph::Owner::Track(index) => {
                let moved = std::mem::replace(
                    &mut self.device_chains[index],
                    hex_lattice::NativeRuntimeChain::empty(),
                );
                match exec.push_task(
                    &self.scratch.resident_sources[index][..count],
                    WaveSlotSpec {
                        owner_index: index,
                        chain: moved,
                        frame_offset: ctx.frame_offset,
                        stage_start,
                        stage_end,
                        compensated: true,
                        stage_arrivals: &arrivals[..run_len],
                    },
                ) {
                    Ok(slot) => Ok(slot),
                    Err(returned) => {
                        self.device_chains[index] = returned;
                        Err(SessionPlaybackError::DeviceRuntime)
                    }
                }
            }
            crate::signal_graph::Owner::Return(index) => {
                let moved = std::mem::replace(
                    &mut self.return_chains[index],
                    hex_lattice::NativeRuntimeChain::empty(),
                );
                let owner_index = self.device_chains.len() + index;
                match exec.push_task(
                    &self.scratch.returns[index][..count],
                    WaveSlotSpec {
                        owner_index,
                        chain: moved,
                        frame_offset: ctx.frame_offset,
                        stage_start,
                        stage_end,
                        compensated: true,
                        stage_arrivals: &arrivals[..run_len],
                    },
                ) {
                    Ok(slot) => Ok(slot),
                    Err(returned) => {
                        self.return_chains[index] = returned;
                        Err(SessionPlaybackError::DeviceRuntime)
                    }
                }
            }
        }
    }
}
