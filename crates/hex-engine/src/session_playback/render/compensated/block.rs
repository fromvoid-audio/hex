//! Steady-state block-batched compensated track, Return, and Main routing renderer.
//!
//! Coordinates wave-ordered parallel and inline track/Return execution,
//! post-fader routing, and Main bus rendering across cohesive sibling
//! submodules:
//! - `parallel_wave`: wave eligibility checks, clock staging, task submission,
//!   and parallel task reclamation.
//! - `hybrid_wave`: multi-pass stage-range parallel wave execution for tracks
//!   and Return buses mixing native and foreign (VST3) effect stages.
//! - `inline_track`: inline track source, instrument, release, and effect-stage
//!   execution.
//! - `post_fader`: shared post-effect track fader/sends/group routing, Return
//!   bus rendering/finishing, and Main bus track/Return summation.
use super::*;

mod hybrid_wave;
mod inline_track;
mod parallel_wave;
mod pipelined_wave;
mod post_fader;

pub(in super::super) use pipelined_wave::PipelinedBlocksCall;

pub(in super::super) struct CompensatedBlockCall<'a, P: MediaPages + ?Sized> {
    pub(in super::super) revision: &'a PreparedRevision,
    pub(in super::super) timing: RouteChunkTiming,
    pub(in super::super) pages: Option<&'a mut P>,
    pub(in super::super) inputs: RenderBlockInputs<'a>,
    pub(in super::super) render_scratch: &'a mut RenderScratch,
}

pub(in super::super) struct CompensatedMainWindow<'a> {
    pub(in super::super) frame_offset: usize,
    pub(in super::super) stamps: IncomingStamps<'a>,
    pub(in super::super) stamp_summary: Option<IncomingStampSummary>,
    pub(in super::super) key_buf: &'a mut [Frame; 256],
}

pub(super) struct RouteBlockWaveIo<'a, 'obs, 'obs_in, 'cap, 'wave> {
    pub(super) scratch: &'a mut RouteBlockScratch,
    pub(super) observer: &'a mut Option<&'obs mut crate::NodeSignalObserver<'obs_in>>,
    pub(super) capture: &'a mut Option<&'cap mut dyn CaptureSink>,
    pub(super) wave: &'a mut Option<&'wave mut dyn crate::wave_executor::WaveExecutor>,
    pub(super) return_written_mask: &'a mut u64,
}

pub(super) struct RouteBlockContext<'a> {
    pub(super) daw: Option<&'a crate::daw_modulation::DawModulationRuntime>,
    pub(super) playing: bool,
    pub(super) performance_frame: u64,
    pub(super) arrangement_frame: u64,
    pub(super) loop_pass: u64,
    pub(super) count: usize,
    pub(super) frame_offset: usize,
    pub(super) stamps: IncomingStamps<'a>,
    pub(super) stamp_summary: Option<IncomingStampSummary>,
    pub(super) region: Option<hex_project::LoopRegion>,
    pub(super) loop_fade: Option<crate::loop_seam::LoopEndFade>,
    pub(super) timing: SessionTimingView<'a>,
    pub(super) source_input_receiver: Option<usize>,
    pub(super) has_routed_input: &'a [bool; MAX_TRACKS],
    pub(super) detached: Option<&'a [Frame]>,
    pub(super) detached_sends: Option<&'a [Frame]>,
    pub(super) detached_pre: Option<&'a [Frame]>,
}

struct CompensatedWaveSchedule {
    wave_count: usize,
    use_pm_waves: bool,
}

impl SessionPlayback {
    fn has_grouped_detached_tails(&self) -> bool {
        self.compensation
            .as_ref()
            .is_some_and(|runtime| runtime.graph.has_group_outputs())
            && (self.tails.group_limit != 0
                || self
                    .scratch
                    .releases
                    .last()
                    .is_some_and(|entry| entry.location.track_index() >= self.scratch.routes.len()))
    }

    /// Block execution for compensated graphs (including pre-roll, Play/Pause
    /// transitions, sidechains, return buses, native effects, VST3
    /// effects/instruments, Samplers, automation, metering and observers).
    ///
    /// Stage clocks partition any pre-roll or transport-state transition into
    /// exact uniform sub-runs without falling back to per-sample graph
    /// traversal. Native tracks can use workers with an empty uniform start
    /// or zero arrival delay while history warms up. Track-owned MIDI
    /// releases are summed into their generators before source effects.
    pub(in super::super) fn can_block_compensated_route(&self, count: usize) -> bool {
        if count <= 1
            || count > 256
            || !self.clocks.playing
            || self.scratch.resident_sources.len() != self.scratch.routes.len()
            || self.scratch.resident_sources.is_empty()
            || !self.live_input.current_sampler_keyboards.is_empty()
            || self.handoff_policy.current_sampler_console
            // Mutable instruments check each onset against its suppression
            // deadline inside the block. A carried note must not force every
            // unrelated effect through the per-frame renderer.
            || self
                .scratch
                .suppressions
                .iter()
                .any(|entry| entry.mutable_signature().is_none())
            || self
                .analytic_state
                .analytic_continuations
                .iter()
                .any(Option::is_some)
        {
            return false;
        }
        let Some(compensation) = self.compensation.as_ref() else {
            return false;
        };
        compensation.graph.supports_block_compensated_routing()
            && self.scratch.returns.len() == compensation.graph.returns.len()
    }

    /// Block execution for stopped/paused compensated monitoring (including
    /// Play-to-Pause drain transitions before `stopped_stamp_streak` reaches
    /// `horizon`).
    ///
    /// Stage clocks partition any unpopulated or running-to-stopped transition
    /// into exact uniform sub-runs, avoiding per-sample graph traversal and
    /// per-sample VST3 staging while pausing, idle, or monitoring live input.
    pub(in super::super) fn can_block_compensated_monitor(&self, count: usize) -> bool {
        if count <= 1
            || count > 256
            || self.clocks.playing
            || self.scratch.resident_sources.len() != self.scratch.routes.len()
            || self.scratch.resident_sources.is_empty()
            // Current-track releases use the normal generator bus. Detached
            // voices need their original routing and remain on the scalar path.
            || self.scratch.releases.last().is_some_and(|entry| {
                entry.location.track_index() >= self.scratch.routes.len()
            })
            || self.tails.group_limit != 0
            || !self.live_input.current_sampler_keyboards.is_empty()
            || self.aux_routers.processor_midi_router.is_some()
        {
            return false;
        }
        let Some(compensation) = self.compensation.as_ref() else {
            return false;
        };
        compensation.graph.supports_block_compensated_routing()
            && self.scratch.returns.len() == compensation.graph.returns.len()
    }

    pub(in super::super) fn render_compensated_monitor_block(
        &mut self,
        output: &mut [Frame],
        call: CompensatedBlockCall<'_, dyn MediaPages>,
        drain_edit_tails: bool,
        sinks: &mut RenderSinks<'_, '_, '_, '_, '_>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        let CompensatedBlockCall {
            revision,
            timing:
                RouteChunkTiming {
                    performance_frame,
                    arrangement_frame,
                    arrangement_loop_pass: loop_pass,
                    frame_offset,
                },
            pages,
            inputs,
            render_scratch,
        } = call;
        let observer = &mut *sinks.observer;
        let capture = &mut *sinks.capture;
        let wave = &mut *sinks.wave;
        let count = output.len();
        if count == 0 || count > 256 {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        let frozen = self.compensated_stamp(performance_frame, arrangement_frame, loop_pass)?;
        render_scratch.stamps[..count].fill(Some(frozen));
        let stamps = IncomingStamps::Slice(&render_scratch.stamps[..count]);
        let stamp_summary = Some(IncomingStampSummary {
            transport_is_running: false,
            constant_tempo_micro_bpm: frozen.tempo_micro_bpm,
            contiguous_running: false,
            monotonic_arr_beats: frozen.arrangement_beat_raw.is_some(),
        });
        let mut return_written_mask = 0_u64;
        if self.scratch.returns.len() > 64 {
            for scratch in &mut self.scratch.returns[64..] {
                scratch[..count].fill([0.0; 2]);
            }
        }
        let timing = timing_view_for(
            revision.session(),
            self.periodic_tempo(),
            self.clocks.anchor,
        );
        let wave_count = self
            .compensation
            .as_ref()
            .ok_or(SessionPlaybackError::DeviceRuntime)?
            .graph
            .owner_waves()
            .len();
        let mut has_routed_input = [false; MAX_TRACKS];
        if let Some(compensation) = self.compensation.as_ref() {
            compensation.graph.visit_routed_track_inputs(|target| {
                if !has_routed_input[target] {
                    has_routed_input[target] = true;
                    self.scratch.resident_sources[target][..count].fill([0.0; 2]);
                }
            });
        }
        let scratch = &mut render_scratch.route;
        let ctx = RouteBlockContext {
            daw: None,
            playing: false,
            performance_frame,
            arrangement_frame,
            loop_pass,
            count,
            frame_offset,
            stamps,
            stamp_summary,
            region: None,
            loop_fade: None,
            timing,
            source_input_receiver: self.source_input_receiver(),
            has_routed_input: &has_routed_input,
            detached: None,
            detached_sends: None,
            detached_pre: None,
        };
        if let Some(mo) = self.aux_routers.multi_output_router.as_deref_mut() {
            mo.begin_chunk();
        }
        let mut wave_io = RouteBlockWaveIo {
            scratch: &mut *scratch,
            observer: &mut *observer,
            capture: &mut *capture,
            wave: &mut *wave,
            return_written_mask: &mut return_written_mask,
        };
        self.execute_compensated_waves(
            CompensatedWaveSchedule {
                wave_count,
                use_pm_waves: false,
            },
            &ctx,
            pages,
            inputs,
            &mut wave_io,
            ForeignRenderStage {
                foreign: &mut *foreign,
                external: None,
                daw: None,
            },
        )?;

        self.sum_compensated_tracks_and_returns_to_main(output, &ctx, scratch, capture)?;
        self.flush_multi_output_routes(count, ctx.frame_offset, output, capture, false)?;
        if drain_edit_tails {
            self.return_effect_tails
                .render_chunk(output, frame_offset, capture, foreign)?;
        }
        if let Some(sink) = capture.as_mut() {
            sink.pre_main(frame_offset, output, self.main_serial_latency_frames());
        }
        self.render_compensated_main_block_with_tails(
            output,
            CompensatedMainWindow {
                frame_offset,
                stamps,
                stamp_summary,
                key_buf: &mut scratch.key,
            },
            drain_edit_tails,
            observer,
            ForeignRenderStage {
                foreign,
                external: None,
                daw: None,
            },
        )
    }

    pub(in super::super) fn render_compensated_route_block<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        call: CompensatedBlockCall<'_, P>,
        sinks: &mut RenderSinks<'_, '_, '_, '_, '_>,
        stage: ForeignRenderStage<'_>,
    ) -> Result<(), SessionPlaybackError> {
        let CompensatedBlockCall {
            revision,
            timing:
                RouteChunkTiming {
                    performance_frame,
                    arrangement_frame,
                    arrangement_loop_pass: loop_pass,
                    frame_offset,
                },
            pages,
            inputs,
            render_scratch,
        } = call;
        let observer = &mut *sinks.observer;
        let capture = &mut *sinks.capture;
        let wave = &mut *sinks.wave;
        let ForeignRenderStage {
            foreign,
            external,
            daw,
        } = stage;
        let count = output.len();
        if count == 0 || count > 256 {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        let (stamps, stamp_summary) = self.fill_compensated_stamps_incoming(
            performance_frame,
            arrangement_frame,
            loop_pass,
            &mut render_scratch.stamps[..count],
            &mut render_scratch.arr_beats,
            &mut render_scratch.perf_beats,
        )?;
        let mut return_written_mask = 0_u64;
        if self.scratch.returns.len() > 64 {
            for scratch in &mut self.scratch.returns[64..] {
                scratch[..count].fill([0.0; 2]);
            }
        }
        let (detached, detached_sends, detached_pre) = if self.has_grouped_detached_tails() {
            let cells = self.scratch.routes.len() * count;
            let with_pre = self.tails.has_route_sends
                && self
                    .revision
                    .arrangement()
                    .return_buses()
                    .iter()
                    .any(|b| b.pre_fader);
            let planes = render_scratch
                .grouped_tail
                .as_flattened_mut()
                .get_mut(..(2 + usize::from(with_pre)) * cells)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let (output_plane, send_plane) = planes.split_at_mut(cells);
            let (send_plane, pre_plane) = send_plane.split_at_mut(cells);
            pre_plane.fill([0.0; 2]);
            output_plane.fill([0.0; 2]);
            let mut sends = self.tails.has_route_sends.then_some(send_plane);
            if let Some(plane) = sends.as_deref_mut() {
                plane.fill([0.0; 2]);
            }
            self.render_detached_tails(
                performance_frame,
                output,
                frame_offset,
                capture,
                DetachedTailRouting {
                    routed: Some(output_plane),
                    routed_sends: sends.as_deref_mut(),
                    routed_pre: with_pre.then_some(&mut *pre_plane),
                },
                foreign,
            )?;
            (
                Some(&*output_plane),
                sends.map(|plane| &*plane),
                with_pre.then_some(&*pre_plane),
            )
        } else {
            (None, None, None)
        };
        let region = self.active_loop_region();
        let loop_fade = self
            .active_loop_region_at(arrangement_frame)
            .and_then(|region| {
                crate::loop_seam::LoopEndFade::new(
                    region,
                    self.revision.arrangement().sample_rate(),
                )
            });
        let timing = timing_view_for(
            revision.session(),
            self.periodic_tempo(),
            self.clocks.anchor,
        );
        let use_pm_waves = self.aux_routers.processor_midi_router.is_some();
        let wave_count = if use_pm_waves {
            self.aux_routers
                .processor_midi_router
                .as_deref()
                .map_or(0, |state| state.owner_waves.len())
        } else {
            self.compensation
                .as_ref()
                .ok_or(SessionPlaybackError::DeviceRuntime)?
                .graph
                .owner_waves()
                .len()
        };
        let mut has_routed_input = [false; MAX_TRACKS];
        if let Some(compensation) = self.compensation.as_ref() {
            compensation.graph.visit_routed_track_inputs(|target| {
                if !has_routed_input[target] {
                    has_routed_input[target] = true;
                    self.scratch.resident_sources[target][..count].fill([0.0; 2]);
                }
            });
        }
        let scratch = &mut render_scratch.route;
        let ctx = RouteBlockContext {
            daw,
            playing: true,
            performance_frame,
            arrangement_frame,
            loop_pass,
            count,
            frame_offset,
            stamps,
            stamp_summary,
            region,
            loop_fade,
            timing,
            source_input_receiver: self.source_input_receiver(),
            has_routed_input: &has_routed_input,
            detached,
            detached_sends,
            detached_pre,
        };
        if let Some(mo) = self.aux_routers.multi_output_router.as_deref_mut() {
            mo.begin_chunk();
        }
        let mut wave_io = RouteBlockWaveIo {
            scratch: &mut *scratch,
            observer: &mut *observer,
            capture: &mut *capture,
            wave: &mut *wave,
            return_written_mask: &mut return_written_mask,
        };
        self.execute_compensated_waves(
            CompensatedWaveSchedule {
                wave_count,
                use_pm_waves,
            },
            &ctx,
            pages,
            inputs,
            &mut wave_io,
            ForeignRenderStage {
                foreign: &mut *foreign,
                external,
                daw,
            },
        )?;

        self.sum_compensated_tracks_and_returns_to_main(output, &ctx, scratch, capture)?;
        self.flush_multi_output_routes(count, ctx.frame_offset, output, capture, false)?;

        // The handoff keeps flat detached track output post-fader. It joins
        // Main after current Returns and keeps its original track capture.
        if self
            .compensation
            .as_ref()
            .is_some_and(|runtime| !runtime.graph.has_group_outputs())
        {
            self.render_detached_tails(
                performance_frame,
                output,
                frame_offset,
                capture,
                DetachedTailRouting::UNROUTED,
                foreign,
            )?;
        }
        self.return_effect_tails
            .render_chunk(output, frame_offset, capture, foreign)?;

        self.render_compensated_main_block(
            output,
            CompensatedMainWindow {
                frame_offset,
                stamps,
                stamp_summary,
                key_buf: &mut scratch.key,
            },
            observer,
            ForeignRenderStage {
                foreign,
                external,
                daw,
            },
        )
    }

    fn execute_compensated_waves<P: MediaPages + ?Sized>(
        &mut self,
        schedule: CompensatedWaveSchedule,
        ctx: &RouteBlockContext<'_>,
        mut pages: Option<&mut P>,
        inputs: RenderBlockInputs<'_>,
        wave_io: &mut RouteBlockWaveIo<'_, '_, '_, '_, '_>,
        stage: ForeignRenderStage<'_>,
    ) -> Result<(), SessionPlaybackError> {
        let CompensatedWaveSchedule {
            wave_count,
            use_pm_waves,
        } = schedule;
        let ForeignRenderStage {
            foreign,
            external,
            daw,
        } = stage;
        let stamps_uniform_for_wave = self.compensation.as_ref().is_some_and(|c| {
            let streak = if ctx.playing {
                c.delays.running_stamp_streak()
            } else {
                c.delays.stopped_stamp_streak()
            };
            streak >= c.horizon()
        });
        // Paused parallel staging handles live audio only. Keep release
        // voices on the inline block path until their envelopes have ended.
        let parallel_wave_allowed = daw.is_none()
            && (ctx.playing || (self.scratch.releases.is_empty() && stamps_uniform_for_wave))
            && !self.jump_crossfade_active(ctx.performance_frame)
            && wave_io
                .wave
                .as_deref()
                .is_some_and(|exec| exec.worker_count() > 0);
        for wave_index in 0..wave_count {
            let full_wave = if use_pm_waves {
                self.aux_routers
                    .processor_midi_router
                    .as_deref()
                    .and_then(|state| state.owner_waves.get(wave_index).copied())
                    .ok_or(SessionPlaybackError::DeviceRuntime)?
            } else {
                self.compensation
                    .as_ref()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?
                    .graph
                    .owner_waves()[wave_index]
            };
            // Chunk waves exceeding MAX_WAVE_TASKS (128) into independent sub-waves
            // so 129..=256 track mixes execute in parallel instead of collapsing serially.
            let mut sub_start = full_wave.start;
            while sub_start < full_wave.end {
                let sub_end = (sub_start + crate::wave_executor::MAX_WAVE_TASKS).min(full_wave.end);
                let owner_wave = crate::signal_graph::OwnerWave {
                    start: sub_start,
                    end: sub_end,
                };
                let staged = if parallel_wave_allowed {
                    self.try_execute_parallel_wave(
                        ctx,
                        parallel_wave::ParallelWaveCall {
                            owner_wave,
                            history_ready: stamps_uniform_for_wave,
                            pages: pages.as_deref_mut(),
                            inputs,
                            stage: ForeignRenderStage {
                                foreign: &mut *foreign,
                                external,
                                daw,
                            },
                        },
                        wave_io,
                    )?
                } else {
                    parallel_wave::StagedWave::none()
                };

                let wave_len = owner_wave.end - owner_wave.start;
                let mut wave_err: Option<SessionPlaybackError> = None;
                for local in 0..wave_len {
                    let order = owner_wave.start + local;
                    match staged.mode {
                        parallel_wave::StagedWaveMode::Parallel => {
                            if let Some(slot) = staged.slots[local]
                                && let Some(owner) = staged.owners[local]
                            {
                                self.reclaim_parallel_wave_owner(
                                    slot,
                                    owner,
                                    ctx,
                                    wave_io,
                                    &mut wave_err,
                                );
                                continue;
                            }
                        }
                        parallel_wave::StagedWaveMode::HybridFinished => {
                            if let Some(owner) = staged.owners[local] {
                                if wave_err.is_none() {
                                    self.finish_hybrid_wave_owner(
                                        owner,
                                        ctx,
                                        wave_io,
                                        &mut wave_err,
                                    );
                                }
                                continue;
                            }
                        }
                        parallel_wave::StagedWaveMode::None => {}
                    }
                    if wave_err.is_some() {
                        continue;
                    }
                    let Some(owner) = (if use_pm_waves {
                        self.aux_routers
                            .processor_midi_router
                            .as_deref()
                            .and_then(|state| state.owner_order.get(order).copied())
                    } else {
                        self.compensation
                            .as_ref()
                            .map(|c| c.graph.owner_order[order])
                    }) else {
                        wave_err = Some(SessionPlaybackError::DeviceRuntime);
                        continue;
                    };
                    let inline_res = match owner {
                        crate::signal_graph::Owner::Track(index) => self
                            .render_compensated_track_inline(
                                index,
                                ctx,
                                inline_track::InlineTrackInput {
                                    pages: pages.as_deref_mut(),
                                    inputs,
                                },
                                wave_io,
                                ForeignRenderStage {
                                    foreign: &mut *foreign,
                                    external,
                                    daw,
                                },
                            ),
                        crate::signal_graph::Owner::Return(index) => self
                            .render_compensated_return_inline(
                                index,
                                ctx,
                                wave_io,
                                ForeignRenderStage {
                                    foreign: &mut *foreign,
                                    external,
                                    daw,
                                },
                            ),
                    };
                    if let Err(err) = inline_res {
                        wave_err = Some(err);
                    }
                }
                if staged.mode == parallel_wave::StagedWaveMode::Parallel
                    && let Some(exec) = wave_io.wave.as_deref_mut()
                {
                    exec.finish_wave();
                }
                if let Some(err) = wave_err {
                    return Err(err);
                }
                sub_start = sub_end;
            }
        }
        Ok(())
    }

    pub(in super::super) fn render_compensated_main_block(
        &mut self,
        output: &mut [Frame],
        window: CompensatedMainWindow<'_>,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
        stage: ForeignRenderStage<'_>,
    ) -> Result<(), SessionPlaybackError> {
        self.render_compensated_main_block_with_tails(output, window, true, observer, stage)
    }

    fn render_compensated_main_block_with_tails(
        &mut self,
        output: &mut [Frame],
        window: CompensatedMainWindow<'_>,
        render_main_tails: bool,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
        stage: ForeignRenderStage<'_>,
    ) -> Result<(), SessionPlaybackError> {
        let CompensatedMainWindow {
            frame_offset,
            stamps,
            stamp_summary,
            key_buf,
        } = window;
        let ForeignRenderStage {
            foreign,
            external,
            daw: _,
        } = stage;
        let compensation = self
            .compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let mut stage_window = crate::signal_graph::BlockStageWindow {
            offset: frame_offset,
            stamps,
            stamp_summary,
            key_taps: &self.scratch.resident_sources,
            key_buf,
        };
        compensation
            .process_main_block(
                &mut self.main_chain,
                output,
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
            .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
        if render_main_tails {
            self.return_effect_tails.render_main_chunk(
                output,
                MainTailClock::Window(compensation, stamps),
                frame_offset,
                foreign,
            )?;
        }
        // Both current Main and any retained suffix read the same history.
        compensation
            .delays
            .push_incoming_stamps(stamps, stamp_summary)
            .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
        Ok(())
    }

    pub(super) fn sum_compensated_tracks_and_returns_to_main(
        &mut self,
        output: &mut [Frame],
        ctx: &RouteBlockContext<'_>,
        scratch: &mut RouteBlockScratch,
        capture: &mut Option<&mut dyn CaptureSink>,
    ) -> Result<(), SessionPlaybackError> {
        let count = ctx.count;
        let main_has_key = self.compensation.as_ref().is_some_and(|compensation| {
            compensation
                .graph
                .main_devices
                .iter()
                .any(|&node| compensation.graph.stage_has_key(node))
        });
        let track_count = self.scratch.routes.len();
        for index in 0..track_count {
            let edge = {
                let compensation = self
                    .compensation
                    .as_ref()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                let crate::signal_graph::TrackOutput::Main { edge } =
                    compensation.graph.tracks[index].output
                else {
                    continue;
                };
                edge
            };
            let work_start = self.telemetry.render_work.track(index);
            let compensation = self
                .compensation
                .as_mut()
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            // `resident_sources[index]` holds the key signal (+ `ctx.detached`
            // folded at the end of `finish_compensated_track_block`). When this
            // track's audible output differs from its key signal (`Silent` for a
            // solo-muted key source, or `Fade` during an audible-only solo/un-solo
            // ramp), route the audible signal through the Main edge without
            // mutating `resident_sources[index]` so Main-chain sidechains still
            // observe the un-solo-muted key tap.
            match scratch.track_audible_mode[index] {
                TrackAudibleMode::SameAsKey => {
                    if capture.is_none() {
                        compensation
                            .edge_add_block(
                                edge,
                                &self.scratch.resident_sources[index][..count],
                                output,
                            )
                            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                    } else {
                        let routed: &mut [Frame] = if main_has_key {
                            let routed = &mut scratch.audio[..count];
                            routed.copy_from_slice(&self.scratch.resident_sources[index][..count]);
                            routed
                        } else {
                            &mut self.scratch.resident_sources[index][..count]
                        };
                        compensation
                            .edge_block(edge, routed)
                            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                        if let Some(capture) = capture.as_mut() {
                            capture.add(
                                OutputCaptureId::Track(self.scratch.routes[index].id),
                                ctx.frame_offset,
                                routed,
                            )?;
                        }
                        add_main_track(output, routed);
                    }
                }
                TrackAudibleMode::Silent => {
                    let routed = &mut scratch.audio[..count];
                    if let Some(tails) = ctx.detached {
                        routed.copy_from_slice(&tails[index * count..(index + 1) * count]);
                    } else {
                        routed.fill([0.0; 2]);
                    }
                    compensation
                        .edge_block(edge, routed)
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                    if let Some(capture) = capture.as_mut() {
                        capture.add(
                            OutputCaptureId::Track(self.scratch.routes[index].id),
                            ctx.frame_offset,
                            routed,
                        )?;
                    }
                    add_main_track(output, routed);
                }
                TrackAudibleMode::Fade { offset, ramp } => {
                    let routed = &mut scratch.audio[..count];
                    if let Some(tails) = ctx.detached {
                        let tail_slice = &tails[index * count..(index + 1) * count];
                        let pre_tail = &mut scratch.send[..count];
                        for ((dst, &sum), &tail) in pre_tail
                            .iter_mut()
                            .zip(&self.scratch.resident_sources[index][..count])
                            .zip(tail_slice)
                        {
                            *dst = [sum[0] - tail[0], sum[1] - tail[1]];
                        }
                        ramp.apply_block(pre_tail, routed, offset);
                        add_main_track(routed, tail_slice);
                    } else {
                        ramp.apply_block(
                            &self.scratch.resident_sources[index][..count],
                            routed,
                            offset,
                        );
                    }
                    compensation
                        .edge_block(edge, routed)
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                    if let Some(capture) = capture.as_mut() {
                        capture.add(
                            OutputCaptureId::Track(self.scratch.routes[index].id),
                            ctx.frame_offset,
                            routed,
                        )?;
                    }
                    add_main_track(output, routed);
                }
            }
            self.telemetry.render_work.finish(work_start);
        }
        for scratch in &self.scratch.returns {
            add_main_track(output, &scratch[..count]);
        }
        Ok(())
    }
}
