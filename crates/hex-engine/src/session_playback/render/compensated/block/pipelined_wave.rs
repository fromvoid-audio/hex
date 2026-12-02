//! Cross-block software-pipelined topological wave executor for steady-state
//! compensated multi-block renders.
//!
//! When rendering a contiguous run of `B >= 3` full 256-frame blocks through a
//! `WaveExecutor` with sufficient preallocated slot capacity (such as offline
//! WAV and stem exports), overlaps independent topological stages from adjacent
//! blocks inside a single parallel wave barrier per 256 frames:
//! - Track chains of block `b`
//! - Return chains of block `b - 1`
//! - Main chain of block `b - 2` (or `b - 1` when no Return buses exist)
//!
//! Because every track, return, and Main stage is causal and acyclic, overlapping
//! `Tracks[b] || Returns[b - 1] || Main[b - 2]` eliminates the serial Return and
//! Main barriers while preserving 100% bit-exact floating-point summation order,
//! PDC delay-line advancement, uniform transport clock timestamps, `OutputCapture`
//! offsets, and transactional chain reclamation on any error.
use super::post_fader::apply_return_bus_mix;
use super::*;
use crate::wave_executor::{MAX_WAVE_STAGES, MAX_WAVE_TASKS, WAVE_MAX_FRAMES, WaveStageArrival};

const BLOCK_FRAMES: usize = WAVE_MAX_FRAMES;
const MIN_PIPELINED_BLOCKS: usize = 3;

#[derive(Clone, Copy)]
enum PipelinedStageOwner {
    Track(usize),
    Return(usize),
    Main,
}

impl SessionPlayback {
    /// Attempt to execute `blocks` consecutive 256-frame compensated blocks
    /// (`blocks >= 3`) using cross-block software pipelining over `wave`.
    ///
    /// Returns:
    /// - `Ok(Some(frames))` when at least one 256-frame block was rendered and
    ///   committed into `output[output_offset..output_offset + frames]`.
    /// - `Ok(None)` when the graph, runtime state, or wave executor is not
    ///   eligible for pipelining (the caller falls back transparently to the
    ///   ordinary per-256-frame block path).
    /// - `Err(err)` if any source, device, capture, or compensation step fails;
    ///   every moved `NativeRuntimeChain` is reclaimed before returning.
    #[allow(clippy::too_many_arguments)]
    pub(in super::super::super) fn try_render_pipelined_compensated_blocks<
        P: MediaPages + ?Sized,
    >(
        &mut self,
        revision: &PreparedRevision,
        performance_frame: u64,
        arrangement_frame: u64,
        loop_pass: u64,
        output: &mut [Frame],
        output_offset: usize,
        max_span: usize,
        mut pages: Option<&mut P>,
        observer: &Option<&mut crate::NodeSignalObserver<'_>>,
        capture: &mut Option<&mut dyn CaptureSink>,
        wave: &mut Option<&mut dyn crate::wave_executor::WaveExecutor>,
        inputs: RenderBlockInputs<'_>,
        render_scratch: &mut RenderScratch,
    ) -> Result<Option<usize>, SessionPlaybackError> {
        let planned_blocks = max_span / BLOCK_FRAMES;
        if planned_blocks < MIN_PIPELINED_BLOCKS {
            return Ok(None);
        }
        let Some(exec) = wave.as_deref_mut() else {
            return Ok(None);
        };
        if exec.worker_count() == 0 || exec.slot_capacity() == 0 {
            return Ok(None);
        }
        if observer.is_some()
            || inputs.live_audio.is_some()
            || inputs.sources.is_some()
            || self.computer_keyboard.is_some()
            || self.source_input_receiver().is_some()
            || !self.release_scratch.is_empty()
            || self.detached_tail_group_limit != 0
            || self
                .route_scratch
                .iter()
                .any(|route| route.audio_release.is_some())
            || self
                .native_parameter_state
                .as_deref()
                .is_some_and(|state| state.processing.is_some())
            || self.return_effect_tails.slots().iter().any(Option::is_some)
            || !self.can_block_compensated_route(BLOCK_FRAMES)
        {
            return Ok(None);
        }

        let (track_count, return_count, horizon, mut pipeline_hist) = {
            let Some(compensation) = self.compensation.as_ref() else {
                return Ok(None);
            };
            if compensation.graph.has_group_outputs() {
                return Ok(None);
            }
            let waves = compensation.graph.owner_waves();
            if waves.is_empty() || waves.len() > 2 {
                return Ok(None);
            }
            let horizon = compensation.horizon();
            let horizon_usize = usize::try_from(horizon).unwrap_or(usize::MAX);
            let Some(hist) = compensation
                .delays
                .pure_uniform_history()
                .filter(|run| run.len >= horizon_usize.max(1))
            else {
                return Ok(None);
            };
            let track_count = self.route_scratch.len();
            let return_count = self.return_scratch.len();
            if track_count == 0
                || track_count != compensation.graph.tracks.len()
                || return_count != compensation.graph.returns.len()
                || return_count > 64
            {
                return Ok(None);
            }
            let main_devices = &compensation.graph.main_devices;
            if main_devices.is_empty()
                || main_devices.len() > MAX_WAVE_STAGES
                || self.main_chain.len() != main_devices.len()
                || self.main_chain.foreign_bindings().next().is_some()
                || main_devices.iter().any(|&node| {
                    let planned = &compensation.graph.plan.nodes()[node];
                    compensation.graph.stage_has_key(node)
                        || planned.input_arrival_frames > horizon
                        || planned.output_arrival_frames > horizon
                })
            {
                return Ok(None);
            }
            // Validate Wave 0 (all Tracks) and optional Wave 1 (all Returns).
            let mut wave0_tracks = 0usize;
            for &owner in &compensation.graph.owner_order[waves[0].start..waves[0].end] {
                let crate::signal_graph::Owner::Track(index) = owner else {
                    return Ok(None);
                };
                let track = &self.revision.arrangement().tracks()[index];
                let t_graph = &compensation.graph.tracks[index];
                if !matches!(
                    t_graph.output,
                    crate::signal_graph::TrackOutput::Main { .. }
                ) || track.instrument_position() != 0
                    || track.foreign_instrument.is_some()
                    || self.source_effects.has_chain(index)
                    || t_graph.devices.is_empty()
                    || t_graph.devices.len() > MAX_WAVE_STAGES
                    || self.device_chains[index]
                        .foreign_bindings()
                        .next()
                        .is_some()
                    || t_graph.devices.iter().any(|&node| {
                        let planned = &compensation.graph.plan.nodes()[node];
                        compensation.graph.stage_has_key(node)
                            || planned.input_arrival_frames > horizon
                            || planned.output_arrival_frames > horizon
                    })
                {
                    return Ok(None);
                }
                wave0_tracks += 1;
            }
            if wave0_tracks != track_count {
                return Ok(None);
            }
            let mut wave1_returns = 0usize;
            if waves.len() == 2 {
                for &owner in &compensation.graph.owner_order[waves[1].start..waves[1].end] {
                    let crate::signal_graph::Owner::Return(index) = owner else {
                        return Ok(None);
                    };
                    let r_graph = &compensation.graph.returns[index];
                    if !r_graph.feeds.is_empty()
                        || r_graph.devices.is_empty()
                        || r_graph.devices.len() > MAX_WAVE_STAGES
                        || self.return_chains[index]
                            .foreign_bindings()
                            .next()
                            .is_some()
                        || r_graph.devices.iter().any(|&node| {
                            let planned = &compensation.graph.plan.nodes()[node];
                            compensation.graph.stage_has_key(node)
                                || planned.input_arrival_frames > horizon
                                || planned.output_arrival_frames > horizon
                        })
                    {
                        return Ok(None);
                    }
                    wave1_returns += 1;
                }
            }
            if wave1_returns != return_count {
                return Ok(None);
            }
            let total_tasks = track_count + return_count + 1;
            if total_tasks > exec.slot_capacity().min(MAX_WAVE_TASKS) {
                return Ok(None);
            }
            (track_count, return_count, horizon, hist)
        };

        let region = self.active_loop_region();
        let timing = timing_view_for(revision.session(), self.periodic_tempo(), self.anchor);
        let has_group_input = [false; MAX_TRACKS];
        let main_lag = if return_count > 0 { 2usize } else { 1usize };
        let hist_max_len = usize::try_from(horizon)
            .unwrap_or(0)
            .saturating_add(main_lag * BLOCK_FRAMES + 1);
        let scratch = &mut render_scratch.route;

        let mut pending_main_in = [[[0.0_f32; 2]; BLOCK_FRAMES]; 2];
        let mut prev_return_written_mask = 0_u64;
        let mut effective_blocks = planned_blocks;
        let mut step = 0usize;

        while step < effective_blocks + main_lag {
            let mut has_tracks = step < effective_blocks;
            let mut current_inc = None;
            let mut track_ctx_perf = 0u64;
            let mut track_ctx_arr = 0u64;
            let mut track_ctx_offset = 0usize;

            if has_tracks {
                let delta = (step * BLOCK_FRAMES) as u64;
                track_ctx_perf = performance_frame
                    .checked_add(delta)
                    .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                track_ctx_arr = arrangement_frame
                    .checked_add(delta)
                    .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                track_ctx_offset = output_offset + step * BLOCK_FRAMES;
                let (stamps, _) = self.fill_compensated_stamps_incoming(
                    track_ctx_perf,
                    track_ctx_arr,
                    loop_pass,
                    &mut render_scratch.stamps[..BLOCK_FRAMES],
                    &mut render_scratch.arr_beats,
                    &mut render_scratch.perf_beats,
                )?;
                let uniform_ok = match stamps {
                    IncomingStamps::Uniform(run) => {
                        let mut probe = pipeline_hist;
                        if run.len == BLOCK_FRAMES && probe.try_extend(&run, hist_max_len) {
                            current_inc = Some(run);
                            true
                        } else {
                            false
                        }
                    }
                    IncomingStamps::Slice(_) => false,
                };
                if !uniform_ok {
                    if step == 0 {
                        return Ok(None);
                    }
                    effective_blocks = step;
                    has_tracks = false;
                }
            }

            let has_returns = return_count > 0 && step >= 1 && (step - 1) < effective_blocks;
            let has_main = step >= main_lag && (step - main_lag) < effective_blocks;
            if !has_tracks && !has_returns && !has_main {
                break;
            }

            let Some(clock_window) = exec.prepare_clock() else {
                return if step == 0 {
                    Ok(None)
                } else {
                    Err(SessionPlaybackError::DeviceRuntime)
                };
            };
            clock_window.fill_uniform_pipeline(current_inc, pipeline_hist);

            let history_end_block = if has_tracks { step } else { effective_blocks };
            let mut staged_slots = [0usize; MAX_WAVE_TASKS];
            let mut staged_owners = [PipelinedStageOwner::Main; MAX_WAVE_TASKS];
            let mut staged_len = 0usize;
            let mut prep_err: Option<SessionPlaybackError> = None;

            // 1. Stage Tracks for block `step` (in-place source rendering).
            if has_tracks {
                let inc_run = current_inc.ok_or(SessionPlaybackError::DeviceRuntime)?;
                let loop_fade = self.active_loop_region_at(track_ctx_arr).and_then(|r| {
                    crate::loop_seam::LoopEndFade::new(r, self.revision.arrangement().sample_rate())
                });
                let track_ctx = RouteBlockContext {
                    performance_frame: track_ctx_perf,
                    arrangement_frame: track_ctx_arr,
                    loop_pass,
                    count: BLOCK_FRAMES,
                    frame_offset: track_ctx_offset,
                    stamps: IncomingStamps::Uniform(inc_run),
                    stamp_summary: Some(inc_run.summary()),
                    region,
                    loop_fade,
                    timing,
                    source_input_receiver: None,
                    has_group_input: &has_group_input,
                    detached: None,
                    detached_sends: None,
                };
                for index in 0..track_count {
                    match self.stage_parallel_track_task(
                        index,
                        &track_ctx,
                        scratch,
                        pages.as_deref_mut(),
                        exec,
                        inputs,
                    ) {
                        Ok(slot) => {
                            staged_slots[staged_len] = slot;
                            staged_owners[staged_len] = PipelinedStageOwner::Track(index);
                            staged_len += 1;
                        }
                        Err(err) => {
                            prep_err = Some(err);
                            break;
                        }
                    }
                }
            }

            // 2. Stage Returns for block `step - 1` (reading `self.return_scratch`).
            if prep_err.is_none() && has_returns {
                let b_r = step - 1;
                let delay_shift = ((history_end_block - b_r) * BLOCK_FRAMES) as u32;
                let r_offset = output_offset + b_r * BLOCK_FRAMES;
                for index in 0..return_count {
                    if (prev_return_written_mask & (1_u64 << index)) == 0 {
                        self.return_scratch[index][..BLOCK_FRAMES].fill([0.0; 2]);
                    }
                    let mut arrivals = [WaveStageArrival::default(); MAX_WAVE_STAGES];
                    let device_count = {
                        let Some(compensation) = self.compensation.as_ref() else {
                            prep_err = Some(SessionPlaybackError::DeviceRuntime);
                            break;
                        };
                        let devices = &compensation.graph.returns[index].devices;
                        for (s, &node) in devices.iter().enumerate() {
                            let planned = &compensation.graph.plan.nodes()[node];
                            arrivals[s] = WaveStageArrival {
                                input_delay: planned.input_arrival_frames + delay_shift,
                                output_delay: planned.output_arrival_frames + delay_shift,
                            };
                        }
                        devices.len()
                    };
                    let moved = std::mem::replace(
                        &mut self.return_chains[index],
                        hex_lattice::NativeRuntimeChain::empty(),
                    );
                    let owner_key = track_count + index;
                    match exec.push_task(
                        owner_key,
                        moved,
                        &self.return_scratch[index][..BLOCK_FRAMES],
                        r_offset,
                        0,
                        device_count,
                        true,
                        &arrivals[..device_count],
                    ) {
                        Ok(slot) => {
                            staged_slots[staged_len] = slot;
                            staged_owners[staged_len] = PipelinedStageOwner::Return(index);
                            staged_len += 1;
                        }
                        Err(returned) => {
                            self.return_chains[index] = returned;
                            prep_err = Some(SessionPlaybackError::DeviceRuntime);
                            break;
                        }
                    }
                }
            }

            // 3. Stage Main for block `step - main_lag` (reading `pending_main_in[b_m & 1]`).
            if prep_err.is_none() && has_main {
                let b_m = step - main_lag;
                let delay_shift = ((history_end_block - b_m) * BLOCK_FRAMES) as u32;
                let m_offset = output_offset + b_m * BLOCK_FRAMES;
                let mut arrivals = [WaveStageArrival::default(); MAX_WAVE_STAGES];
                let device_count = if let Some(compensation) = self.compensation.as_ref() {
                    let devices = &compensation.graph.main_devices;
                    for (s, &node) in devices.iter().enumerate() {
                        let planned = &compensation.graph.plan.nodes()[node];
                        arrivals[s] = WaveStageArrival {
                            input_delay: planned.input_arrival_frames + delay_shift,
                            output_delay: planned.output_arrival_frames + delay_shift,
                        };
                    }
                    devices.len()
                } else {
                    prep_err = Some(SessionPlaybackError::DeviceRuntime);
                    0
                };
                if prep_err.is_none() {
                    let moved = std::mem::replace(
                        &mut self.main_chain,
                        hex_lattice::NativeRuntimeChain::empty(),
                    );
                    let owner_key = track_count + return_count;
                    match exec.push_task(
                        owner_key,
                        moved,
                        &pending_main_in[b_m & 1],
                        m_offset,
                        0,
                        device_count,
                        true,
                        &arrivals[..device_count],
                    ) {
                        Ok(slot) => {
                            staged_slots[staged_len] = slot;
                            staged_owners[staged_len] = PipelinedStageOwner::Main;
                            staged_len += 1;
                        }
                        Err(returned) => {
                            self.main_chain = returned;
                            prep_err = Some(SessionPlaybackError::DeviceRuntime);
                        }
                    }
                }
            }

            if let Some(err) = prep_err {
                let mut discard = [[0.0_f32; 2]; 1];
                for i in 0..staged_len {
                    let (_, chain, _) = exec.reclaim_task(staged_slots[i], &mut discard);
                    match staged_owners[i] {
                        PipelinedStageOwner::Track(idx) => self.device_chains[idx] = chain,
                        PipelinedStageOwner::Return(idx) => self.return_chains[idx] = chain,
                        PipelinedStageOwner::Main => self.main_chain = chain,
                    }
                }
                exec.finish_wave();
                return Err(err);
            }

            // Execute Tracks[step] || Returns[step - 1] || Main[step - main_lag] in one wave!
            exec.execute_staged();

            // Reclaim in reverse pipeline order: Main -> Returns -> Tracks so
            // `pending_main_in` and `self.return_scratch` have zero aliasing.
            let mut wave_err: Option<SessionPlaybackError> = None;

            // 4a. Reclaim Main[step - main_lag] directly into `output`.
            if has_main {
                let b_m = step - main_lag;
                let m_offset = output_offset + b_m * BLOCK_FRAMES;
                let main_pos = staged_len - 1;
                let (_, chain, err) = exec.reclaim_task(
                    staged_slots[main_pos],
                    &mut output[m_offset..m_offset + BLOCK_FRAMES],
                );
                self.main_chain = chain;
                if err.is_some() && wave_err.is_none() {
                    wave_err = Some(SessionPlaybackError::DeviceRuntime);
                }
            }

            // 4b. Reclaim Returns[step - 1], finish bus mix + Main PDC edge, and
            //     sum into `pending_main_in[b_r & 1]` in exact index order `0..R`.
            if has_returns {
                let b_r = step - 1;
                let r_offset = output_offset + b_r * BLOCK_FRAMES;
                let ret_start = if has_tracks { track_count } else { 0 };
                for index in 0..return_count {
                    let slot = staged_slots[ret_start + index];
                    let (_, chain, err) =
                        exec.reclaim_task(slot, &mut self.return_scratch[index][..BLOCK_FRAMES]);
                    self.return_chains[index] = chain;
                    if wave_err.is_some() {
                        continue;
                    }
                    if err.is_some() {
                        wave_err = Some(SessionPlaybackError::Arrangement(
                            "native effect processing failed",
                        ));
                        continue;
                    }
                    let work_start = self.render_work.return_bus(index);
                    let res: Result<(), SessionPlaybackError> = (|| {
                        let compensation = self
                            .compensation
                            .as_mut()
                            .ok_or(SessionPlaybackError::DeviceRuntime)?;
                        let bus = &self.revision.arrangement().return_buses()[index];
                        let buf = &mut self.return_scratch[index][..BLOCK_FRAMES];
                        apply_return_bus_mix(buf, bus, &mut self.return_fade_scratch);
                        let main_edge = compensation.graph.returns[index].main;
                        compensation
                            .edge_block(main_edge, buf)
                            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                        if let Some(capture) = capture.as_mut() {
                            capture.add(OutputCaptureId::Return(bus.id), r_offset, buf)?;
                        }
                        add_main_track(&mut pending_main_in[b_r & 1], buf);
                        Ok(())
                    })();
                    self.render_work.finish(work_start);
                    if let Err(err) = res {
                        wave_err = Some(err);
                    }
                }
            }

            // 4c. Reclaim Tracks[step], finish fader + sends into `self.return_scratch`,
            //     advance Main PDC edge, capture, and sum into `pending_main_in[step & 1]`
            //     in exact index order `0..T`.
            if has_tracks {
                let inc_run = current_inc.ok_or(SessionPlaybackError::DeviceRuntime)?;
                let mut return_written_mask = 0_u64;
                let main_slot = &mut pending_main_in[step & 1];
                main_slot.fill([0.0; 2]);
                let track_ctx = RouteBlockContext {
                    performance_frame: track_ctx_perf,
                    arrangement_frame: track_ctx_arr,
                    loop_pass,
                    count: BLOCK_FRAMES,
                    frame_offset: track_ctx_offset,
                    stamps: IncomingStamps::Uniform(inc_run),
                    stamp_summary: Some(inc_run.summary()),
                    region,
                    loop_fade: None,
                    timing,
                    source_input_receiver: None,
                    has_group_input: &has_group_input,
                    detached: None,
                    detached_sends: None,
                };
                for (index, &slot) in staged_slots.iter().enumerate().take(track_count) {
                    let (_, chain, err) = exec.reclaim_task(
                        slot,
                        &mut self.resident_source_scratch[index][..BLOCK_FRAMES],
                    );
                    self.device_chains[index] = chain;
                    if wave_err.is_some() {
                        continue;
                    }
                    if err.is_some() {
                        wave_err = Some(SessionPlaybackError::Arrangement(
                            "native effect processing failed",
                        ));
                        continue;
                    }
                    let work_start = self.render_work.track(index);
                    let res: Result<(), SessionPlaybackError> = (|| {
                        self.finish_compensated_track_block(
                            index,
                            &track_ctx,
                            scratch,
                            true,
                            capture,
                            &mut return_written_mask,
                        )?;
                        let compensation = self
                            .compensation
                            .as_mut()
                            .ok_or(SessionPlaybackError::DeviceRuntime)?;
                        let crate::signal_graph::TrackOutput::Main { edge } =
                            compensation.graph.tracks[index].output
                        else {
                            return Err(SessionPlaybackError::DeviceRuntime);
                        };
                        if capture.is_none() {
                            compensation
                                .edge_add_block(
                                    edge,
                                    &self.resident_source_scratch[index][..BLOCK_FRAMES],
                                    &mut pending_main_in[step & 1],
                                )
                                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                        } else {
                            let routed = &mut self.resident_source_scratch[index][..BLOCK_FRAMES];
                            compensation
                                .edge_block(edge, routed)
                                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                            if let Some(capture) = capture.as_mut() {
                                capture.add(
                                    OutputCaptureId::Track(self.route_scratch[index].id),
                                    track_ctx_offset,
                                    routed,
                                )?;
                            }
                            add_main_track(&mut pending_main_in[step & 1], routed);
                        }
                        Ok(())
                    })();
                    self.render_work.finish(work_start);
                    if let Err(err) = res {
                        wave_err = Some(err);
                    }
                }
                prev_return_written_mask = return_written_mask;
                if wave_err.is_none() {
                    let compensation = self
                        .compensation
                        .as_mut()
                        .ok_or(SessionPlaybackError::DeviceRuntime)?;
                    compensation
                        .delays
                        .push_uniform_transport_stamps(inc_run)
                        .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
                    if !pipeline_hist.try_extend(&inc_run, hist_max_len) {
                        wave_err = Some(SessionPlaybackError::DeviceRuntime);
                    }
                }
            }

            exec.finish_wave();
            if let Some(err) = wave_err {
                return Err(err);
            }
            step += 1;
        }

        Ok(Some(effective_blocks * BLOCK_FRAMES))
    }
}
