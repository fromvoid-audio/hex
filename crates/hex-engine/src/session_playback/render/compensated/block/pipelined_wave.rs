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
mod plan;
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

struct PipelinedTrackMix<'a> {
    send_buf: &'a mut [Frame],
    ret_accum: Option<&'a mut [Frame]>,
    return_written_mask: &'a mut u64,
    main_accum: &'a mut [Frame],
}

struct WideScratch<'a> {
    returns: &'a mut [[[f32; 2]; OFFLINE_WIDE_WAVE_FRAMES]; MAX_WIDE_RETURNS],
    fallback: &'a mut [[f32; 2]; OFFLINE_WIDE_WAVE_FRAMES],
    send: &'a mut [[f32; 2]; OFFLINE_WIDE_WAVE_FRAMES],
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
            && let Some(rendered) =
                self.try_render_pipelined_compensated_blocks_wide(output, call, sinks)?
        {
            return Ok(Some(rendered));
        }
        self.try_render_pipelined_compensated_blocks_width::<WAVE_MAX_FRAMES, false, P>(
            output, call, sinks, None,
        )
    }

    /// Offline-only wide-block entry point. Kept `#[inline(never)]` so LLVM
    /// never hoists the 64 KiB wide scratch frame onto CoreAudio's RT stack.
    #[inline(never)]
    fn try_render_pipelined_compensated_blocks_wide<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        call: &mut PipelinedBlocksCall<'_, '_, P>,
        sinks: &mut RenderSinks<'_, '_, '_, '_, '_>,
    ) -> Result<Option<usize>, SessionPlaybackError> {
        let mut wide_returns = [[[0.0_f32; 2]; OFFLINE_WIDE_WAVE_FRAMES]; MAX_WIDE_RETURNS];
        let mut wide_fallback = [[0.0_f32; 2]; OFFLINE_WIDE_WAVE_FRAMES];
        let mut wide_send = [[0.0_f32; 2]; OFFLINE_WIDE_WAVE_FRAMES];
        let mut wide = WideScratch {
            returns: &mut wide_returns,
            fallback: &mut wide_fallback,
            send: &mut wide_send,
        };
        self.try_render_pipelined_compensated_blocks_width::<OFFLINE_WIDE_WAVE_FRAMES, true, P>(
            output,
            call,
            sinks,
            Some(&mut wide),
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
        mut wide: Option<&mut WideScratch<'_>>,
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
        let observer = &mut *sinks.observer;
        let capture = &mut *sinks.capture;
        let wave = &mut *sinks.wave;
        let planned_blocks = max_span / BLOCK_FRAMES;
        let Some(exec) = wave.as_deref_mut() else {
            return Ok(None);
        };
        let Some(plan) = self.plan_pipelined_wave::<BLOCK_FRAMES, WIDE>(
            planned_blocks,
            inputs,
            observer.as_deref(),
            exec,
        )?
        else {
            return Ok(None);
        };
        let plan::PipelinedWavePlan {
            track_count,
            return_count,
            mut pipeline_hist,
            region,
            main_lag,
            hist_max_len,
            observed_tracks,
            fast_resident_track,
            track_device_counts,
            track_arrivals,
            return_device_counts,
            return_arrivals,
            main_arrivals,
            main_device_count,
        } = plan;
        let timing = timing_view_for(
            revision.session(),
            self.periodic_tempo(),
            self.clocks.anchor,
        );
        let has_routed_input = [false; MAX_TRACKS];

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
            let mut track_slots = [None; MAX_WAVE_TASKS];
            let mut staged_track_count = 0usize;
            let mut step_loop_fade = None;
            let mut prep_err: Option<SessionPlaybackError> = None;

            // 1. Stage unobserved Tracks for block `step` (in-place source rendering).
            if has_tracks {
                let inc_run = current_inc.ok_or(SessionPlaybackError::DeviceRuntime)?;
                let loop_fade = self.active_loop_region_at(track_ctx_arr).and_then(|r| {
                    crate::loop_seam::LoopEndFade::new(r, self.revision.arrangement().sample_rate())
                });
                step_loop_fade = loop_fade;
                let no_loop_fade =
                    !loop_fade.is_some_and(|fade| fade.intersects(track_ctx_arr, BLOCK_FRAMES));
                let track_ctx = RouteBlockContext {
                    playing: true,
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
                    has_routed_input: &has_routed_input,
                    detached: None,
                    detached_sends: None,
                };
                for index in 0..track_count {
                    if observed_tracks[index] {
                        continue;
                    }
                    let stage_res = if no_loop_fade && fast_resident_track[index] {
                        let device_count = track_device_counts[index];
                        let moved = std::mem::replace(
                            &mut self.device_chains[index],
                            hex_lattice::NativeRuntimeChain::empty(),
                        );
                        let mut fast_miss = false;
                        let mut fast_err: Option<SessionPlaybackError> = None;
                        let fallback_slice: &mut [Frame] =
                            if WIDE && let Some(wide) = wide.as_deref_mut() {
                                &mut wide.fallback[..BLOCK_FRAMES]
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
                            track_slots[index] = Some(slot);
                            staged_slots[staged_len] = slot;
                            staged_owners[staged_len] = PipelinedStageOwner::Track(index);
                            staged_len += 1;
                            staged_track_count += 1;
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
                    let ret_audio: &mut [Frame] = if WIDE && let Some(wide) = wide.as_deref_mut() {
                        &mut wide.returns[index][..BLOCK_FRAMES]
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
                let ret_start = staged_track_count;
                for index in 0..return_count {
                    let slot = staged_slots[ret_start + index];
                    let mut return_res: Result<(), SessionPlaybackError> = Ok(());
                    let fallback_slice: &mut [Frame] =
                        if WIDE && let Some(wide) = wide.as_deref_mut() {
                            &mut wide.fallback[..BLOCK_FRAMES]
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
                    playing: true,
                    performance_frame: track_ctx_perf,
                    arrangement_frame: track_ctx_arr,
                    loop_pass,
                    count: BLOCK_FRAMES,
                    frame_offset: track_ctx_offset,
                    stamps: IncomingStamps::Uniform(inc_run),
                    stamp_summary: Some(inc_run.summary()),
                    region,
                    loop_fade: step_loop_fade,
                    timing,
                    source_input_receiver: None,
                    has_routed_input: &has_routed_input,
                    detached: None,
                    detached_sends: None,
                };
                for index in 0..track_count {
                    if let Some(slot) = track_slots[index] {
                        let mut track_res: Result<(), SessionPlaybackError> = Ok(());
                        let (fallback_slice, send_buf, mut ret_accum): (
                            &mut [Frame],
                            &mut [Frame],
                            Option<&mut [Frame]>,
                        ) = if WIDE && let Some(wide) = wide.as_deref_mut() {
                            (
                                &mut wide.fallback[..BLOCK_FRAMES],
                                &mut wide.send[..BLOCK_FRAMES],
                                Some(wide.returns.as_flattened_mut()),
                            )
                        } else {
                            (
                                &mut scratch.audio[..BLOCK_FRAMES],
                                &mut scratch.send[..BLOCK_FRAMES],
                                None,
                            )
                        };
                        let (_, chain, err) =
                            exec.reclaim_task_in_place(slot, fallback_slice, &mut |audio| {
                                if wave_err.is_some() {
                                    return;
                                }
                                let work_start = self.telemetry.render_work.track(index);
                                track_res = self.finish_pipelined_track_into_main(
                                    index,
                                    audio,
                                    &track_ctx,
                                    PipelinedTrackMix {
                                        send_buf: &mut *send_buf,
                                        ret_accum: ret_accum.as_deref_mut(),
                                        return_written_mask: &mut return_written_mask,
                                        main_accum: &mut pending_main_in[step & 1],
                                    },
                                    capture,
                                );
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
                    } else if wave_err.is_none() {
                        let work_start = self.telemetry.render_work.track(index);
                        let inline_res: Result<(), SessionPlaybackError> = (|| {
                            let audio = &mut scratch.audio[..BLOCK_FRAMES];
                            let generator = &mut scratch.generator[..BLOCK_FRAMES];
                            self.prepare_parallel_track_audio(
                                index,
                                &track_ctx,
                                audio,
                                generator,
                                pages.as_deref_mut(),
                                inputs,
                            )?;
                            let device_count = track_device_counts[index];
                            let mut stage_window = crate::signal_graph::BlockStageWindow {
                                offset: track_ctx_offset,
                                stamps: track_ctx.stamps,
                                stamp_summary: track_ctx.stamp_summary,
                                key_taps: &self.scratch.resident_sources,
                                key_buf: &mut scratch.key,
                            };
                            let compensation = self
                                .compensation
                                .as_mut()
                                .ok_or(SessionPlaybackError::DeviceRuntime)?;
                            for stage in 0..device_count {
                                let node = compensation.graph.tracks[index].devices[stage];
                                compensation
                                    .process_effect_stage_block(
                                        node,
                                        stage,
                                        &mut self.device_chains[index],
                                        audio,
                                        &mut stage_window,
                                        crate::native_parameter_input::StageIo {
                                            input: None,
                                            external: None,
                                            foreign: &mut hex_lattice::foreign::RefuseForeign,
                                            key: None,
                                            observer,
                                        },
                                    )
                                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                            }
                            self.finish_pipelined_track_into_main(
                                index,
                                audio,
                                &track_ctx,
                                PipelinedTrackMix {
                                    send_buf: &mut scratch.send[..BLOCK_FRAMES],
                                    ret_accum: None,
                                    return_written_mask: &mut return_written_mask,
                                    main_accum: &mut pending_main_in[step & 1],
                                },
                                capture,
                            )
                        })(
                        );
                        self.telemetry.render_work.finish(work_start);
                        if let Err(err) = inline_res {
                            wave_err = Some(err);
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

    fn finish_pipelined_track_into_main(
        &mut self,
        index: usize,
        audio: &mut [Frame],
        track_ctx: &RouteBlockContext<'_>,
        mix: PipelinedTrackMix<'_>,
        capture: &mut Option<&mut dyn CaptureSink>,
    ) -> Result<(), SessionPlaybackError> {
        let PipelinedTrackMix {
            send_buf,
            ret_accum,
            return_written_mask,
            main_accum,
        } = mix;
        self.finish_pipelined_main_track_audio(
            index,
            audio,
            track_ctx,
            send_buf,
            ret_accum,
            return_written_mask,
        )?;
        let track_id = self.scratch.routes[index].id;
        let capture_selected = capture
            .as_deref()
            .is_some_and(|sink| sink.selects(OutputCaptureId::Track(track_id)));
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
                .edge_add_block(edge, audio, main_accum)
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        } else {
            compensation
                .edge_block(edge, audio)
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            if let Some(capture) = capture.as_mut() {
                capture.add(
                    OutputCaptureId::Track(track_id),
                    track_ctx.frame_offset,
                    audio,
                )?;
            }
            add_main_track(main_accum, audio);
        }
        Ok(())
    }
}
