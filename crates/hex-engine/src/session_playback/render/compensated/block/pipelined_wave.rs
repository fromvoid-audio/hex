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
use crate::wave_executor::{
    MAX_WAVE_STAGES, MAX_WAVE_TASKS, OFFLINE_WIDE_WAVE_FRAMES, WAVE_MAX_FRAMES, WaveStageArrival,
};

const MIN_PIPELINED_BLOCKS: usize = 3;
const MAX_WIDE_RETURNS: usize = 4;

#[derive(Clone, Copy)]
enum PipelinedStageOwner {
    Track(usize),
    Return(usize),
    Main,
}

pub(in crate::session_playback::render) struct PipelinedBlocksCall<'a, 'p, P: MediaPages + ?Sized> {
    pub(in crate::session_playback::render) revision: &'a PreparedRevision,
    pub(in crate::session_playback::render) timing: RouteChunkTiming,
    pub(in crate::session_playback::render) max_span: usize,
    pub(in crate::session_playback::render) pages: Option<&'p mut P>,
    pub(in crate::session_playback::render) inputs: RenderBlockInputs<'a>,
    pub(in crate::session_playback::render) render_scratch: &'a mut RenderScratch,
}

impl SessionPlayback {
    /// Attempt to execute `blocks` consecutive compensated blocks (`blocks >= 3`)
    /// using cross-block software pipelining over `wave`.
    ///
    /// When `wave` advertises `max_wave_frames() >= OFFLINE_WIDE_WAVE_FRAMES` and
    /// the span/graph qualifies, runs wide blocks (`OFFLINE_WIDE_WAVE_FRAMES`) to
    /// amortize cross-core barriers and PDC transactions; otherwise runs standard
    /// `WAVE_MAX_FRAMES` (`256`) blocks.
    pub(in crate::session_playback::render) fn try_render_pipelined_compensated_blocks<
        P: MediaPages + ?Sized,
    >(
        &mut self,
        output: &mut [Frame],
        call: &mut PipelinedBlocksCall<'_, '_, P>,
        sinks: &mut RenderSinks<'_, '_, '_, '_, '_>,
    ) -> Result<Option<usize>, SessionPlaybackError> {
        // Pipelining reads the authored track audio directly. The ordinary
        // compensated block renderer can substitute a live audition source.
        if !self.aux_routers.browser_audition.voices.is_empty() {
            return Ok(None);
        }
        let try_wide = sinks.wave.as_deref().is_some_and(|exec| {
            exec.worker_count() > 0
                && exec.slot_capacity() > 0
                && exec.max_wave_frames() >= OFFLINE_WIDE_WAVE_FRAMES
                && call.max_span / OFFLINE_WIDE_WAVE_FRAMES >= MIN_PIPELINED_BLOCKS
        });
        if try_wide
            && let Some(rendered) = self
                .try_render_pipelined_compensated_blocks_width::<OFFLINE_WIDE_WAVE_FRAMES, true, P>(
                    output, call, sinks,
                )?
        {
            return Ok(Some(rendered));
        }
        self.try_render_pipelined_compensated_blocks_width::<WAVE_MAX_FRAMES, false, P>(
            output, call, sinks,
        )
    }

    fn try_render_pipelined_compensated_blocks_width<
        const BLOCK_FRAMES: usize,
        const WIDE: bool,
        P: MediaPages + ?Sized,
    >(
        &mut self,
        output: &mut [Frame],
        call: &mut PipelinedBlocksCall<'_, '_, P>,
        sinks: &mut RenderSinks<'_, '_, '_, '_, '_>,
    ) -> Result<Option<usize>, SessionPlaybackError> {
        let PipelinedBlocksCall {
            revision,
            timing:
                RouteChunkTiming {
                    performance_frame,
                    arrangement_frame,
                    arrangement_loop_pass: loop_pass,
                    frame_offset: output_offset,
                },
            max_span,
            pages,
            inputs,
            render_scratch,
        } = call;
        let revision = *revision;
        let performance_frame = *performance_frame;
        let arrangement_frame = *arrangement_frame;
        let loop_pass = *loop_pass;
        let output_offset = *output_offset;
        let max_span = *max_span;
        let inputs = *inputs;
        let render_scratch = &mut **render_scratch;
        let observer = &*sinks.observer;
        let capture = &mut *sinks.capture;
        let wave = &mut *sinks.wave;
        let planned_blocks = max_span / BLOCK_FRAMES;
        if planned_blocks < MIN_PIPELINED_BLOCKS {
            return Ok(None);
        }
        let Some(exec) = wave.as_deref_mut() else {
            return Ok(None);
        };
        if exec.worker_count() == 0
            || exec.slot_capacity() == 0
            || exec.max_wave_frames() < BLOCK_FRAMES
        {
            return Ok(None);
        }
        if observer.is_some()
            || inputs.live_audio.is_some()
            || inputs.sources.is_some()
            || self.live_input.computer_keyboard.is_some()
            || self.source_input_receiver().is_some()
            || !self.scratch.releases.is_empty()
            || self.tails.group_limit != 0
            || self
                .scratch
                .routes
                .iter()
                .any(|route| route.audio_release.is_some())
            || native_parameter_input::has_active_processing(
                &self.native_input.native_parameter_state,
                &self.native_input.live_native_input,
            )
            || self.scratch.mixer_recording.is_active()
            || self.return_effect_tails.slots().iter().any(Option::is_some)
            || self
                .aux_routers
                .processor_midi_router
                .as_deref()
                .is_some_and(|pm| pm.has_pending_releases())
            || !self.can_block_compensated_route(WAVE_MAX_FRAMES)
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
            let track_count = self.scratch.routes.len();
            let return_count = self.scratch.returns.len();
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
                    || self
                        .aux_routers
                        .processor_midi_router
                        .as_deref()
                        .is_some_and(|pm| pm.participates_in_routing(index))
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
        let timing = timing_view_for(
            revision.session(),
            self.periodic_tempo(),
            self.clocks.anchor,
        );
        let has_group_input = [false; MAX_TRACKS];
        let main_lag = if return_count > 0 { 2usize } else { 1usize };
        let hist_max_len = usize::try_from(horizon)
            .unwrap_or(0)
            .saturating_add(main_lag * BLOCK_FRAMES + 1);

        // Precompute per-track fast-resident eligibility and stage arrival tables
        // once per multi-block batch (zero heap allocation).
        let mut fast_resident_track = [false; MAX_WAVE_TASKS];
        let mut track_device_counts = [0usize; MAX_WAVE_TASKS];
        let mut track_arrivals = [[WaveStageArrival::default(); MAX_WAVE_STAGES]; MAX_WAVE_TASKS];
        let mut return_device_counts = [0usize; 64];
        let mut return_arrivals = [[WaveStageArrival::default(); MAX_WAVE_STAGES]; 64];
        let mut main_arrivals = [WaveStageArrival::default(); MAX_WAVE_STAGES];
        let main_device_count = {
            let compensation = self
                .compensation
                .as_ref()
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let arr_tracks = self.revision.arrangement().tracks();
            for index in 0..track_count {
                let devices = &compensation.graph.tracks[index].devices;
                track_device_counts[index] = devices.len();
                for (s, &node) in devices.iter().enumerate() {
                    let planned = &compensation.graph.plan.nodes()[node];
                    track_arrivals[index][s] = WaveStageArrival {
                        input_delay: planned.input_arrival_frames,
                        output_delay: planned.output_arrival_frames,
                    };
                }
                let track = &arr_tracks[index];
                let t_graph = &compensation.graph.tracks[index];
                let has_mutable = self
                    .mutable_instruments
                    .get(index)
                    .and_then(Option::as_ref)
                    .is_some();
                fast_resident_track[index] =
                    matches!(self.scratch.routes[index].owner, RouteOwner::Arrangement)
                        && track.instrument.is_none()
                        && track.midi_source_index.is_none()
                        && !has_mutable
                        && !self.revision.source_routing().is_shared(index)
                        && t_graph.generator_merge.is_none()
                        && !self.telemetry.device_metering;
            }
            for index in 0..return_count {
                let devices = &compensation.graph.returns[index].devices;
                return_device_counts[index] = devices.len();
                for (s, &node) in devices.iter().enumerate() {
                    let planned = &compensation.graph.plan.nodes()[node];
                    return_arrivals[index][s] = WaveStageArrival {
                        input_delay: planned.input_arrival_frames,
                        output_delay: planned.output_arrival_frames,
                    };
                }
            }
            for (s, &node) in compensation.graph.main_devices.iter().enumerate() {
                let planned = &compensation.graph.plan.nodes()[node];
                main_arrivals[s] = WaveStageArrival {
                    input_delay: planned.input_arrival_frames,
                    output_delay: planned.output_arrival_frames,
                };
            }
            if WIDE && (return_count > MAX_WIDE_RETURNS || region.is_some()) {
                return Ok(None);
            }
            if WIDE && fast_resident_track[..track_count].iter().any(|&ok| !ok) {
                return Ok(None);
            }
            compensation.graph.main_devices.len()
        };

        let scratch = &mut render_scratch.route;

        let mut pending_main_in = [[[0.0_f32; 2]; BLOCK_FRAMES]; 2];
        // Wide mode uses stack-resident return accumulators + fallback/send scratch
        // so `self.return_scratch` and `RouteBlockScratch` keep their exact 256-frame
        // real-time storage quotes untouched.
        let mut wide_returns = [[[0.0_f32; 2]; BLOCK_FRAMES]; MAX_WIDE_RETURNS];
        let mut wide_fallback = [[0.0_f32; 2]; BLOCK_FRAMES];
        let mut wide_send = [[0.0_f32; 2]; BLOCK_FRAMES];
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
                let uniform_run = if WIDE {
                    self.try_uniform_stamps_run(
                        track_ctx_perf,
                        track_ctx_arr,
                        loop_pass,
                        BLOCK_FRAMES,
                    )?
                } else {
                    match self.fill_compensated_stamps_incoming(
                        track_ctx_perf,
                        track_ctx_arr,
                        loop_pass,
                        &mut render_scratch.stamps[..BLOCK_FRAMES],
                        &mut render_scratch.arr_beats,
                        &mut render_scratch.perf_beats,
                    )? {
                        (IncomingStamps::Uniform(run), _) => Some(run),
                        (IncomingStamps::Slice(_), _) => None,
                    }
                };
                let uniform_ok = if let Some(run) = uniform_run {
                    let mut probe = pipeline_hist;
                    if run.len == BLOCK_FRAMES && probe.try_extend(&run, hist_max_len) {
                        current_inc = Some(run);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                let wide_tracks_ok = !WIDE
                    || self.revision.arrangement().tracks()[..track_count]
                        .iter()
                        .all(|track| {
                            track.can_render_raw_audio_overwrite(track_ctx_arr, BLOCK_FRAMES)
                        });
                if !uniform_ok || !wide_tracks_ok {
                    if step == 0 {
                        return Ok(None);
                    }
                    effective_blocks = step;
                    has_tracks = false;
                    current_inc = None;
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
                let no_loop_fade =
                    !loop_fade.is_some_and(|fade| fade.intersects(track_ctx_arr, BLOCK_FRAMES));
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
                    let stage_res = if no_loop_fade && fast_resident_track[index] {
                        let device_count = track_device_counts[index];
                        let moved = std::mem::replace(
                            &mut self.device_chains[index],
                            hex_lattice::NativeRuntimeChain::empty(),
                        );
                        let mut fast_miss = false;
                        let mut fast_err: Option<SessionPlaybackError> = None;
                        let fallback_slice: &mut [Frame] = if WIDE {
                            &mut wide_fallback[..BLOCK_FRAMES]
                        } else {
                            &mut scratch.audio[..BLOCK_FRAMES]
                        };
                        let res = exec.stage_task_in_place(
                            fallback_slice,
                            crate::wave_executor::WaveSlotSpec {
                                owner_index: index,
                                chain: moved,
                                frame_offset: track_ctx_offset,
                                stage_start: 0,
                                stage_end: device_count,
                                compensated: true,
                                stage_arrivals: &track_arrivals[index][..device_count],
                            },
                            &mut |audio| {
                                let track = &self.revision.arrangement().tracks()[index];
                                if !track.try_render_raw_audio_overwrite(track_ctx_arr, audio) {
                                    fast_miss = true;
                                    return false;
                                }
                                let Some(compensation) = self.compensation.as_mut() else {
                                    fast_err = Some(SessionPlaybackError::DeviceRuntime);
                                    return false;
                                };
                                let source_input_edge =
                                    compensation.graph.tracks[index].source_input;
                                let audio_merge_edge = compensation.graph.tracks[index].audio_merge;
                                if let Err(error) =
                                    compensation.edge_block(source_input_edge, audio)
                                {
                                    fast_err = Some(SessionPlaybackError::Arrangement(error.0));
                                    return false;
                                }
                                track.apply_instrument_input_gain(audio);
                                if let Err(error) = compensation.edge_block(audio_merge_edge, audio)
                                {
                                    fast_err = Some(SessionPlaybackError::Arrangement(error.0));
                                    return false;
                                }
                                track.apply_instrument_output_gain(audio);
                                true
                            },
                        );
                        match res {
                            Ok(slot) => Ok(slot),
                            Err(returned) => {
                                self.device_chains[index] = returned;
                                if fast_miss && !WIDE {
                                    self.stage_parallel_track_task(
                                        index,
                                        &track_ctx,
                                        scratch,
                                        pages.as_deref_mut(),
                                        exec,
                                        inputs,
                                    )
                                } else {
                                    Err(fast_err.unwrap_or(SessionPlaybackError::DeviceRuntime))
                                }
                            }
                        }
                    } else if WIDE {
                        Err(SessionPlaybackError::DeviceRuntime)
                    } else {
                        self.stage_parallel_track_task(
                            index,
                            &track_ctx,
                            scratch,
                            pages.as_deref_mut(),
                            exec,
                            inputs,
                        )
                    };
                    match stage_res {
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

            // 2. Stage Returns for block `step - 1` (reading return accumulators).
            if prep_err.is_none() && has_returns {
                let b_r = step - 1;
                let delay_shift = ((history_end_block - b_r) * BLOCK_FRAMES) as u32;
                let r_offset = output_offset + b_r * BLOCK_FRAMES;
                for index in 0..return_count {
                    let ret_audio: &mut [Frame] = if WIDE {
                        &mut wide_returns[index][..BLOCK_FRAMES]
                    } else {
                        &mut self.scratch.returns[index][..BLOCK_FRAMES]
                    };
                    if (prev_return_written_mask & (1_u64 << index)) == 0 {
                        ret_audio.fill([0.0; 2]);
                    }
                    let device_count = return_device_counts[index];
                    let mut arrivals = [WaveStageArrival::default(); MAX_WAVE_STAGES];
                    for (dst, base) in arrivals[..device_count]
                        .iter_mut()
                        .zip(&return_arrivals[index][..device_count])
                    {
                        *dst = WaveStageArrival {
                            input_delay: base.input_delay + delay_shift,
                            output_delay: base.output_delay + delay_shift,
                        };
                    }
                    let moved = std::mem::replace(
                        &mut self.return_chains[index],
                        hex_lattice::NativeRuntimeChain::empty(),
                    );
                    let owner_key = track_count + index;
                    match exec.push_task(
                        ret_audio,
                        crate::wave_executor::WaveSlotSpec {
                            owner_index: owner_key,
                            chain: moved,
                            frame_offset: r_offset,
                            stage_start: 0,
                            stage_end: device_count,
                            compensated: true,
                            stage_arrivals: &arrivals[..device_count],
                        },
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
                if let Some(sink) = capture.as_mut() {
                    sink.pre_main(
                        m_offset,
                        &pending_main_in[b_m & 1],
                        self.main_serial_latency_frames(),
                    );
                }
                let mut arrivals = [WaveStageArrival::default(); MAX_WAVE_STAGES];
                for (dst, base) in arrivals[..main_device_count]
                    .iter_mut()
                    .zip(&main_arrivals[..main_device_count])
                {
                    *dst = WaveStageArrival {
                        input_delay: base.input_delay + delay_shift,
                        output_delay: base.output_delay + delay_shift,
                    };
                }
                let moved = std::mem::replace(
                    &mut self.main_chain,
                    hex_lattice::NativeRuntimeChain::empty(),
                );
                let owner_key = track_count + return_count;
                match exec.push_task(
                    &pending_main_in[b_m & 1],
                    crate::wave_executor::WaveSlotSpec {
                        owner_index: owner_key,
                        chain: moved,
                        frame_offset: m_offset,
                        stage_start: 0,
                        stage_end: main_device_count,
                        compensated: true,
                        stage_arrivals: &arrivals[..main_device_count],
                    },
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

            // 4b. Reclaim Returns[step - 1] in place, finish bus mix + Main PDC edge, and
            //     sum into `pending_main_in[b_r & 1]` in exact index order `0..R`.
            if has_returns {
                let b_r = step - 1;
                let r_offset = output_offset + b_r * BLOCK_FRAMES;
                let ret_start = if has_tracks { track_count } else { 0 };
                for index in 0..return_count {
                    let slot = staged_slots[ret_start + index];
                    let mut return_res: Result<(), SessionPlaybackError> = Ok(());
                    let fallback_slice: &mut [Frame] = if WIDE {
                        &mut wide_fallback[..BLOCK_FRAMES]
                    } else {
                        &mut scratch.audio[..BLOCK_FRAMES]
                    };
                    let (_, chain, err) =
                        exec.reclaim_task_in_place(slot, fallback_slice, &mut |buf| {
                            if wave_err.is_some() {
                                return;
                            }
                            let work_start = self.telemetry.render_work.return_bus(index);
                            return_res = (|| {
                                let compensation = self
                                    .compensation
                                    .as_mut()
                                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                                let bus = &self.revision.arrangement().return_buses()[index];
                                apply_return_bus_mix(buf, bus, &mut self.scratch.return_fade);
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
                            self.telemetry.render_work.finish(work_start);
                        });
                    self.return_chains[index] = chain;
                    if wave_err.is_none() {
                        if err.is_some() {
                            wave_err = Some(SessionPlaybackError::Arrangement(
                                "native effect processing failed",
                            ));
                        } else if let Err(e) = return_res {
                            wave_err = Some(e);
                        }
                    }
                }
            }

            // 4c. Reclaim Tracks[step] in place, finish fader + sends into `self.return_scratch`,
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
                    let mut track_res: Result<(), SessionPlaybackError> = Ok(());
                    let fallback_slice: &mut [Frame] = if WIDE {
                        &mut wide_fallback[..BLOCK_FRAMES]
                    } else {
                        &mut scratch.audio[..BLOCK_FRAMES]
                    };
                    let (_, chain, err) =
                        exec.reclaim_task_in_place(slot, fallback_slice, &mut |audio| {
                            if wave_err.is_some() {
                                return;
                            }
                            let work_start = self.telemetry.render_work.track(index);
                            track_res = (|| {
                                let (send_buf, ret_accum): (&mut [Frame], Option<&mut [Frame]>) =
                                    if WIDE {
                                        (
                                            &mut wide_send[..BLOCK_FRAMES],
                                            Some(wide_returns.as_flattened_mut()),
                                        )
                                    } else {
                                        (&mut scratch.send[..BLOCK_FRAMES], None)
                                    };
                                self.finish_pipelined_main_track_audio(
                                    index,
                                    audio,
                                    &track_ctx,
                                    send_buf,
                                    ret_accum,
                                    &mut return_written_mask,
                                )?;
                                let track_id = self.scratch.routes[index].id;
                                let capture_selected = capture.as_deref().is_some_and(|sink| {
                                    sink.selects(OutputCaptureId::Track(track_id))
                                });
                                let compensation = self
                                    .compensation
                                    .as_mut()
                                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                                let crate::signal_graph::TrackOutput::Main { edge } =
                                    compensation.graph.tracks[index].output
                                else {
                                    return Err(SessionPlaybackError::DeviceRuntime);
                                };
                                if !capture_selected {
                                    compensation
                                        .edge_add_block(edge, audio, &mut pending_main_in[step & 1])
                                        .map_err(|error| {
                                            SessionPlaybackError::Arrangement(error.0)
                                        })?;
                                } else {
                                    compensation.edge_block(edge, audio).map_err(|error| {
                                        SessionPlaybackError::Arrangement(error.0)
                                    })?;
                                    if let Some(capture) = capture.as_mut() {
                                        capture.add(
                                            OutputCaptureId::Track(track_id),
                                            track_ctx_offset,
                                            audio,
                                        )?;
                                    }
                                    add_main_track(&mut pending_main_in[step & 1], audio);
                                }
                                Ok(())
                            })();
                            self.telemetry.render_work.finish(work_start);
                        });
                    self.device_chains[index] = chain;
                    if wave_err.is_none() {
                        if err.is_some() {
                            wave_err = Some(SessionPlaybackError::Arrangement(
                                "native effect processing failed",
                            ));
                        } else if let Err(e) = track_res {
                            wave_err = Some(e);
                        }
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
