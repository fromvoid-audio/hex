//! Playing-transport block rendering and due-route application.
use super::*;

impl SessionPlayback {
    fn with_render_scratch_and_scalar<T>(
        &mut self,
        f: impl FnOnce(
            &mut Self,
            &mut RenderScratch,
            Option<&mut crate::scalar_automation::StateSet>,
        ) -> Result<T, SessionPlaybackError>,
    ) -> Result<T, SessionPlaybackError> {
        // Move only the existing scratch Boxes, then restore them on every result.
        // No callback allocation, new owner, or final source/graph drop occurs.
        let Some(mut render_scratch) = self.render_scratch.take() else {
            return Err(SessionPlaybackError::DeviceRuntime);
        };
        let mut scalar = self
            .native_input
            .native_parameter_state
            .as_deref_mut()
            .and_then(|state| state.scalar.take());
        let result = f(self, &mut render_scratch, scalar.as_deref_mut());
        self.render_scratch = Some(render_scratch);
        if let Some(state) = self.native_input.native_parameter_state.as_deref_mut() {
            state.scalar = scalar;
        }
        result
    }

    fn fill_scalar_automation_window<P: MediaPages + ?Sized>(
        &self,
        scalar: &mut Option<&mut crate::scalar_automation::StateSet>,
        pages: &mut Option<&mut P>,
        arrangement_frame: u64,
        frame_count: usize,
        output_offset: usize,
    ) -> Result<(), SessionPlaybackError> {
        let Some(scalar) = scalar.as_deref_mut() else {
            return Ok(());
        };
        let bindings = self
            .revision
            .scalar_automation
            .as_deref()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let endpoint = pages
            .as_deref_mut()
            .ok_or(SessionPlaybackError::MediaPagesUnavailable)?;
        let history = self.compensation.as_ref().map(|runtime| &runtime.delays);
        let origin = |source_offset| {
            arrangement_frame
                .checked_add(source_offset)
                .map(Some)
                .ok_or(crate::Invalid("scalar automation origin overflow"))
        };
        scalar
            .fill(
                bindings,
                endpoint,
                frame_count,
                output_offset,
                |delay, index| {
                    if delay == 0 {
                        origin(index as u64)
                    } else {
                        crate::compensation::CompensationRuntime::preview_stage_frame(
                            history,
                            delay,
                            index as u64,
                            origin,
                        )
                    }
                },
            )
            .map_err(|_| SessionPlaybackError::MediaPagesUnavailable)
    }

    pub(super) fn render_playing<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: Option<&mut P>,
        sinks: &mut RenderSinks<'_, '_, '_, '_, '_>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
        inputs: RenderBlockInputs<'_>,
    ) -> Result<(), SessionPlaybackError> {
        self.with_render_scratch_and_scalar(|playback, render_scratch, scalar| {
            playback.render_playing_with_scalar(
                output,
                pages,
                sinks,
                foreign,
                (render_scratch, scalar),
                inputs,
            )
        })
    }

    fn render_playing_with_scalar<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        mut pages: Option<&mut P>,
        sinks: &mut RenderSinks<'_, '_, '_, '_, '_>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
        (render_scratch, mut scalar): (
            &mut RenderScratch,
            Option<&mut crate::scalar_automation::StateSet>,
        ),
        inputs: RenderBlockInputs<'_>,
    ) -> Result<(), SessionPlaybackError> {
        let RenderBlockInputs {
            sources,
            live_audio,
            ..
        } = inputs;
        let observer = &mut *sinks.observer;
        let capture = &mut *sinks.capture;
        let wave = &mut *sinks.wave;
        let width =
            u64::try_from(output.len()).map_err(|_| SessionPlaybackError::ArithmeticOverflow)?;
        self.clocks
            .performance_frame
            .checked_add(width)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        for chain in &mut self.device_chains {
            chain.begin_block();
        }
        for chain in self.source_effects.chains_mut() {
            chain.begin_block();
        }
        for chain in &mut self.return_chains {
            chain.begin_block();
        }
        self.main_chain.begin_block();
        self.return_effect_tails.begin_block();
        for runtime in self.mutable_instruments.iter_mut().flatten() {
            runtime.begin_block();
        }
        let tail_limit = self.tails.group_limit;
        for tail in self.tails.mutable_instruments[..tail_limit]
            .iter_mut()
            .flatten()
        {
            tail.begin_block();
        }
        for chain in self.tails.groups[..tail_limit].iter_mut().flatten() {
            chain.begin_block();
        }
        if tail_limit > 0 {
            self.tails.output_scratch[..tail_limit]
                .copy_from_slice(&self.tails.output_active[..tail_limit]);
        }
        self.scratch
            .routes
            .copy_from_slice(&self.route_state.routes);
        self.route_state.transitions.begin_scratch();
        self.scratch.releases.clear();
        self.scratch
            .releases
            .extend_from_slice(&self.route_state.releases);
        self.scratch.release_order = self.route_state.release_order;
        self.scratch
            .releases
            .retain(|entry| entry.end_frame() > self.clocks.performance_frame);
        self.scratch.suppressions.clear();
        self.scratch.suppressions.extend(
            self.route_state
                .suppressions
                .iter()
                .copied()
                .filter(|entry| entry.until_frame > self.clocks.performance_frame),
        );
        let mut performance_frame = self.clocks.performance_frame;
        let mut arrangement_frame = self.clocks.arrangement_frame;
        let mut arrangement_loop_pass = self.clocks.arrangement_loop_pass;
        let mut output_offset = 0;
        let mut timing_run = capture
            .as_ref()
            .filter(|sink| sink.observes_timing())
            .map(|_| (0, arrangement_frame));
        let mut route_changed = false;
        let region = self.active_loop_region();
        // Pending route frames only change when apply_due_routes consumes them.
        // Keep the next deadline for this render transaction so compensated
        // graphs do not rescan every track several times for every sample.
        let mut next_route = next_pending_frame(&self.scratch.routes)
            .into_iter()
            .chain(
                self.route_state
                    .pending_scene_follow
                    .map(|f| f.trigger_frame),
            )
            .min();
        let mut resident_source_index = 0;
        let mut resident_source_end = 0;
        let mut resident_source_eligible = [false; MAX_TRACKS];
        let mut resident_instrument_eligible = [false; MAX_TRACKS];
        let mut aligned = [false; MAX_TRACKS];
        let mut passthrough = [compensated::ResidentRoute::Scalar; MAX_TRACKS];
        let mut main_is_batched = false;
        let mut projected_history = None;
        let mut batched_sends = false;
        // Shared-source contributions can cross track ownership; retain the
        // scalar route for that graph until its live-input batching is proven.
        let live_source_batch_safe = live_audio.is_none_or(|input| {
            self.scratch
                .routes
                .iter()
                .position(|route| route.id == input.track)
                .is_some_and(|index| {
                    !self.revision.source_routing().is_shared(index)
                        && !self.revision.source_routing().contributes(index)
                })
        });

        // Borrow one revision handle across the whole render block instead of
        // cloning and dropping `Arc<PreparedRevision>` per scalar frame.
        let revision = Arc::clone(&self.revision);

        while output_offset < output.len() {
            if let Some(region) = region {
                (arrangement_frame, arrangement_loop_pass) =
                    normalize_loop_cursor(arrangement_frame, region, arrangement_loop_pass)?;
            }
            self.aux_routers.browser_audition.voices.settle(
                performance_frame,
                arrangement_frame,
                arrangement_loop_pass,
            );
            if let Some((offset, start)) = timing_run
                && start.checked_add((output_offset - offset) as u64) != Some(arrangement_frame)
            {
                if output_offset > offset
                    && let Some(sink) = capture.as_mut()
                {
                    sink.timing(
                        offset,
                        start,
                        output_offset - offset,
                        self.revision.session().timing(),
                    );
                }
                timing_run = Some((output_offset, arrangement_frame));
            }
            let (captured_release, applied_route) = if self.handoff_policy.current_sampler_console
                || next_route.is_some_and(|next| next <= performance_frame)
            {
                self.stage_due_scene_follow(performance_frame);
                let result = self.apply_due_routes(
                    performance_frame,
                    arrangement_frame,
                    arrangement_loop_pass,
                    (arrangement_loop_pass == 0)
                        .then_some(self.clocks.interactive_onset_floor)
                        .flatten(),
                )?;
                next_route = next_pending_frame(&self.scratch.routes)
                    .into_iter()
                    .chain(
                        self.route_state
                            .pending_scene_follow
                            .map(|f| f.trigger_frame),
                    )
                    .min();
                result
            } else {
                (false, false)
            };
            route_changed |= applied_route;
            if captured_release {
                self.scratch.releases.sort_unstable_by_key(|entry| {
                    (
                        entry.location.track_index(),
                        entry.location.tail_group(),
                        entry.order,
                    )
                });
            }
            let upstream_frame_routing = self
                .compensation
                .as_ref()
                .is_some_and(|runtime| runtime.graph.needs_upstream_frame_routing());
            if upstream_frame_routing && resident_source_index == resident_source_end {
                let mut span_limit = output.len() - output_offset;
                if let Some(next) = next_route.filter(|next| *next > performance_frame) {
                    span_limit = span_limit
                        .min(usize::try_from(next - performance_frame).unwrap_or(usize::MAX));
                }
                if let Some(region) = region {
                    let until_wrap = if arrangement_frame < region.start() {
                        region.start() - arrangement_frame
                    } else {
                        region.end() - arrangement_frame
                    };
                    span_limit = span_limit.min(usize::try_from(until_wrap).unwrap_or(usize::MAX));
                }
                if let Some(keyboard) = self.live_input.computer_keyboard.as_ref() {
                    span_limit = keyboard.source_input_span(span_limit);
                }
                if scalar.is_none()
                    && self.aux_routers.multi_output_router.is_none()
                    && span_limit >= 3 * 256
                    && let Some(pipelined_frames) = self.try_render_pipelined_compensated_blocks(
                        output,
                        &mut compensated::PipelinedBlocksCall {
                            revision: &revision,
                            timing: RouteChunkTiming {
                                performance_frame,
                                arrangement_frame,
                                arrangement_loop_pass,
                                frame_offset: output_offset,
                            },
                            max_span: span_limit,
                            pages: pages.as_deref_mut(),
                            inputs,
                            render_scratch: &mut *render_scratch,
                        },
                        &mut RenderSinks {
                            observer: &mut *observer,
                            capture: &mut *capture,
                            wave: &mut *wave,
                        },
                    )?
                {
                    let chunk = u64::try_from(pipelined_frames)
                        .map_err(|_| SessionPlaybackError::ArithmeticOverflow)?;
                    performance_frame = performance_frame
                        .checked_add(chunk)
                        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                    arrangement_frame = arrangement_frame
                        .checked_add(chunk)
                        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                    if let Some(region) = region {
                        (arrangement_frame, arrangement_loop_pass) = normalize_loop_cursor(
                            arrangement_frame,
                            region,
                            arrangement_loop_pass,
                        )?;
                    }
                    output_offset = output_offset
                        .checked_add(pipelined_frames)
                        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                    continue;
                }
                let block_count = self
                    .aux_routers
                    .browser_audition
                    .voices
                    .block_span(performance_frame, span_limit.min(256));
                if self.can_block_compensated_route(block_count) {
                    let chunk_end = output_offset
                        .checked_add(block_count)
                        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                    self.fill_scalar_automation_window(
                        &mut scalar,
                        &mut pages,
                        arrangement_frame,
                        block_count,
                        output_offset,
                    )?;
                    let external = scalar
                        .as_deref()
                        .map(|state| state as &dyn hex_lattice::NativeExternalAutomationSet);
                    let rendered = self.render_compensated_route_block(
                        &mut output[output_offset..chunk_end],
                        compensated::CompensatedBlockCall {
                            revision: &revision,
                            timing: RouteChunkTiming {
                                performance_frame,
                                arrangement_frame,
                                arrangement_loop_pass,
                                frame_offset: output_offset,
                            },
                            pages: pages.as_deref_mut(),
                            inputs,
                            render_scratch: &mut *render_scratch,
                        },
                        &mut RenderSinks {
                            observer: &mut *observer,
                            capture: &mut *capture,
                            wave: &mut *wave,
                        },
                        ForeignRenderStage {
                            foreign: &mut *foreign,
                            external,
                        },
                    );
                    rendered?;
                    let chunk = u64::try_from(block_count)
                        .map_err(|_| SessionPlaybackError::ArithmeticOverflow)?;
                    performance_frame = performance_frame
                        .checked_add(chunk)
                        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                    arrangement_frame = arrangement_frame
                        .checked_add(chunk)
                        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                    if let Some(region) = region {
                        (arrangement_frame, arrangement_loop_pass) = normalize_loop_cursor(
                            arrangement_frame,
                            region,
                            arrangement_loop_pass,
                        )?;
                    }
                    self.scratch
                        .releases
                        .retain(|entry| entry.end_frame() > performance_frame);
                    for route in &mut self.scratch.routes {
                        route.audio_release = route
                            .audio_release
                            .filter(|release| release.active_at(performance_frame));
                    }
                    output_offset = chunk_end;
                    continue;
                }
            }
            let use_resident_sources = upstream_frame_routing
                && self.clocks.playing
                && self.aux_routers.multi_output_router.is_none()
                && !self.scratch.resident_sources.is_empty()
                && self.live_input.computer_keyboard.is_none()
                && self.live_input.current_sampler_keyboards.is_empty()
                && !self.handoff_policy.current_sampler_console
                && live_source_batch_safe;
            if use_resident_sources && resident_source_index == resident_source_end {
                let mut count =
                    self.span_before_block_routing((output.len() - output_offset).min(256));
                if let Some(next) = next_route.filter(|next| *next > performance_frame) {
                    count =
                        count.min(usize::try_from(next - performance_frame).unwrap_or(usize::MAX));
                }
                if let Some(region) = region {
                    let until = if arrangement_frame < region.start() {
                        region.start() - arrangement_frame
                    } else {
                        region.end() - arrangement_frame
                    };
                    count = count.min(usize::try_from(until).unwrap_or(usize::MAX));
                }
                if count == 0 {
                    return Err(SessionPlaybackError::ArithmeticOverflow);
                }
                let mutable_loop_pass = (count > 1
                    && self.revision.session().has_mutable_instruments()
                    && observer.is_none()
                    && capture.is_none()
                    && pages.is_none()
                    && sources.is_none()
                    && scalar.is_none()
                    && live_audio.is_none()
                    && self.scratch.releases.is_empty()
                    && !native_parameter_input::has_active_processing(
                        &self.native_input.native_parameter_state,
                        &self.native_input.live_native_input,
                    )
                    && !self.scratch.mixer_recording.is_active()
                    && self
                        .compensation
                        .as_ref()
                        .is_some_and(|runtime| runtime.graph.independent_main_routes()))
                .then_some(arrangement_loop_pass);
                self.prepare_resident_sources(
                    compensated::ResidentSourceWindow {
                        performance_frame,
                        arrangement_frame,
                        frames: count,
                        mutable_loop_pass,
                        interactive_onset_floor: (arrangement_loop_pass == 0)
                            .then_some(self.clocks.interactive_onset_floor)
                            .flatten(),
                        chase_at_start: self.clocks.interactive_start_frame
                            == Some(performance_frame),
                    },
                    if capture.is_none() {
                        pages.as_deref_mut()
                    } else {
                        None
                    },
                    &mut resident_source_eligible,
                    &mut resident_instrument_eligible,
                    live_audio.map(|input| input.track),
                )?;
                projected_history = self.prepare_native_origin_window(
                    performance_frame,
                    arrangement_frame,
                    arrangement_loop_pass,
                    &mut render_scratch.stamps[..count],
                )?;
                self.align_resident_tracks(
                    compensated::ResidentAlignContext {
                        arrangement_frame,
                        frames: count,
                        origins: projected_history
                            .map(|frames| (&render_scratch.stamps[..count], frames)),
                        observer: observer.as_deref(),
                        has_scalar: scalar.is_some(),
                    },
                    &resident_source_eligible,
                    &mut aligned,
                )?;
                passthrough.fill(compensated::ResidentRoute::Scalar);
                if !self.tails.output_scratch.iter().any(|active| *active)
                    && !self
                        .return_effect_tails
                        .slots()
                        .iter()
                        .flatten()
                        .any(|tail| tail.output_active)
                {
                    self.classify_resident_passthrough_tracks(
                        &resident_source_eligible,
                        observer.as_deref(),
                        scalar.is_some(),
                        &mut passthrough,
                    );
                }
                self.prepare_unity_faders(count, &mut passthrough, &aligned);
                batched_sends = self.prepare_resident_return_sends(count, &passthrough);
                // Capture still needs individual per-frame track taps.
                // A fully aligned flat graph, or the independent Return
                // send path, can sum track PCM in Main order ahead of time.
                main_is_batched = count > 1
                    && capture.is_none()
                    && !self.scratch.routes.is_empty()
                    && (batched_sends
                        || aligned[..self.scratch.routes.len()]
                            .iter()
                            .all(|ready| *ready));
                if main_is_batched {
                    let main = &mut render_scratch.aligned_main[..count];
                    main.copy_from_slice(&output[output_offset..output_offset + count]);
                    if batched_sends {
                        self.prepare_resident_return_main(main, &passthrough)?;
                    } else {
                        for track in &self.scratch.resident_sources {
                            compensated::add_main_track(main, track);
                        }
                    }
                }
                resident_source_index = 0;
                resident_source_end = count;
            }
            let mut chunk_frames = if upstream_frame_routing {
                1
            } else {
                self.aux_routers.browser_audition.voices.block_span(
                    performance_frame,
                    self.span_before_block_routing((output.len() - output_offset).min(256)),
                )
            };
            if let Some(keyboard) = self.live_input.computer_keyboard.as_ref() {
                chunk_frames = keyboard.source_input_span(chunk_frames);
            }
            let current_first_frame = self.handoff_policy.current_sampler_console
                && self.scratch.routes.iter().any(|r| r.current_first_frame);
            if current_first_frame {
                chunk_frames = chunk_frames.min(1);
            }
            if let Some(next) = next_route
                && next > performance_frame
            {
                let until = usize::try_from(next - performance_frame).unwrap_or(usize::MAX);
                chunk_frames = chunk_frames.min(until);
            }
            if let Some(region) = region {
                let until_wrap = if arrangement_frame < region.start() {
                    region.start() - arrangement_frame
                } else {
                    region.end() - arrangement_frame
                };
                chunk_frames = chunk_frames.min(usize::try_from(until_wrap).unwrap_or(usize::MAX));
            }
            if chunk_frames == 0 {
                if let Some(region) = region {
                    (arrangement_frame, arrangement_loop_pass) =
                        normalize_loop_cursor(arrangement_frame, region, arrangement_loop_pass)?;
                    continue;
                }
                return Err(SessionPlaybackError::ArithmeticOverflow);
            }
            let chunk_end = output_offset
                .checked_add(chunk_frames)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            self.fill_scalar_automation_window(
                &mut scalar,
                &mut pages,
                arrangement_frame,
                chunk_frames,
                output_offset,
            )?;
            let external = scalar
                .as_deref()
                .map(|state| state as &dyn hex_lattice::NativeExternalAutomationSet);
            if upstream_frame_routing {
                self.render_compensated_route_frame(
                    &mut output[output_offset..chunk_end],
                    compensated::CompensatedFrameCall {
                        revision: &revision,
                        timing: RouteChunkTiming {
                            performance_frame,
                            arrangement_frame,
                            arrangement_loop_pass,
                            frame_offset: output_offset,
                        },
                        pages: pages.as_deref_mut(),
                        observer: &mut *observer,
                        capture: &mut *capture,
                        sources,
                        resident_source: use_resident_sources.then(|| {
                            compensated::BatchedSources {
                                index: resident_source_index,
                                audio: &resident_source_eligible,
                                instrument: &resident_instrument_eligible,
                                stamps: projected_history
                                    .map(|_| &render_scratch.stamps[..resident_source_end]),
                                aligned: &aligned,
                                passthrough: &passthrough,
                                batched_sends,
                                main: main_is_batched
                                    .then(|| render_scratch.aligned_main[resident_source_index]),
                            }
                        }),
                        live_audio,
                    },
                    ForeignRenderStage {
                        foreign: &mut *foreign,
                        external,
                    },
                )?;
                if use_resident_sources {
                    resident_source_index += 1;
                }
            } else {
                self.render_route_chunk(
                    &mut output[output_offset..chunk_end],
                    pages.as_deref_mut(),
                    RouteChunkTiming {
                        performance_frame,
                        arrangement_frame,
                        arrangement_loop_pass,
                        frame_offset: output_offset,
                    },
                    inputs,
                    &mut RenderSinks {
                        observer,
                        capture,
                        wave,
                    },
                    ForeignRenderStage { foreign, external },
                )?;
            }
            if current_first_frame {
                for route in &mut self.scratch.routes {
                    route.current_first_frame = false;
                }
            }
            if let Some(sink) = capture.as_mut() {
                sink.pre_main(
                    output_offset,
                    &output[output_offset..chunk_end],
                    self.main_serial_latency_frames(),
                );
            }
            if !upstream_frame_routing
                && chunk_frames > 1
                && self.compensation.as_ref().is_some_and(|runtime| {
                    runtime.delays.running_stamp_streak() >= runtime.horizon()
                })
            {
                let (stamps, stamp_summary) = self.fill_compensated_stamps_incoming(
                    performance_frame,
                    arrangement_frame,
                    arrangement_loop_pass,
                    &mut render_scratch.stamps[..chunk_frames],
                    &mut render_scratch.arr_beats,
                    &mut render_scratch.perf_beats,
                )?;
                self.render_compensated_main_block(
                    &mut output[output_offset..chunk_end],
                    compensated::CompensatedMainWindow {
                        frame_offset: output_offset,
                        stamps,
                        stamp_summary,
                        key_buf: &mut render_scratch.route.key,
                    },
                    observer,
                    ForeignRenderStage {
                        foreign: &mut *foreign,
                        external,
                    },
                )?;
            } else if self.compensation.is_some() && !upstream_frame_routing {
                // During pre-roll each stage must silence frames whose content
                // origin has not yet arrived. Upstream processing stays batched.
                for index in output_offset..chunk_end {
                    let advance = (index - output_offset) as u64;
                    let performance = performance_frame
                        .checked_add(advance)
                        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                    let arrangement = arrangement_frame
                        .checked_add(advance)
                        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                    self.push_compensated_stamp(performance, arrangement, arrangement_loop_pass)?;
                    self.compensation
                        .as_mut()
                        .ok_or(SessionPlaybackError::DeviceRuntime)?
                        .process_main_with_foreign(
                            &mut self.main_chain,
                            &mut output[index..index + 1],
                            index,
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
                    let clock = crate::effect_clock::ArrangementEffectClock::session(
                        self.revision.session().timing(),
                        arrangement,
                        performance,
                        arrangement_loop_pass,
                        true,
                    );
                    self.return_effect_tails.render_main_chunk(
                        &mut output[index..index + 1],
                        MainTailClock::current(self.compensation.as_ref(), &clock),
                        index,
                        foreign,
                    )?;
                }
            } else {
                if let Some(compensation) = self.compensation.as_mut() {
                    compensation
                        .process_main_with_foreign(
                            &mut self.main_chain,
                            &mut output[output_offset..chunk_end],
                            output_offset,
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
                } else {
                    let main_clock = crate::effect_clock::ArrangementEffectClock::session(
                        self.revision.session().timing(),
                        arrangement_frame,
                        performance_frame,
                        arrangement_loop_pass,
                        true,
                    );
                    crate::main_chain::process_with_native_input_and_external(
                        &mut self.main_chain,
                        &mut output[output_offset..chunk_end],
                        output_offset,
                        Some(&main_clock),
                        native_parameter_input::active_processing_mut(
                            &mut self.native_input.native_parameter_state,
                            &mut self.native_input.live_native_input,
                        ),
                        external,
                        observer,
                    )
                    .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
                }
                let tail_clock = crate::effect_clock::ArrangementEffectClock::session(
                    self.revision.session().timing(),
                    arrangement_frame,
                    performance_frame,
                    arrangement_loop_pass,
                    true,
                );
                self.return_effect_tails.render_main_chunk(
                    &mut output[output_offset..chunk_end],
                    MainTailClock::current(self.compensation.as_ref(), &tail_clock),
                    output_offset,
                    foreign,
                )?;
            }
            let chunk = u64::try_from(chunk_frames)
                .map_err(|_| SessionPlaybackError::ArithmeticOverflow)?;
            performance_frame = performance_frame
                .checked_add(chunk)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            arrangement_frame = arrangement_frame
                .checked_add(chunk)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            if let Some(region) = region {
                (arrangement_frame, arrangement_loop_pass) =
                    normalize_loop_cursor(arrangement_frame, region, arrangement_loop_pass)?;
            }
            self.scratch
                .releases
                .retain(|entry| entry.end_frame() > performance_frame);
            for route in &mut self.scratch.routes {
                route.audio_release = route
                    .audio_release
                    .filter(|release| release.active_at(performance_frame));
            }
            self.scratch
                .suppressions
                .retain(|entry| entry.until_frame > performance_frame);
            output_offset = chunk_end;
        }

        if let Some((offset, start)) = timing_run
            && let Some(sink) = capture.as_mut()
        {
            sink.timing(
                offset,
                start,
                output_offset - offset,
                self.revision.session().timing(),
            );
        }
        self.main_chain.commit_block();
        if let Some(delay) = self.device_transitions.main_pass_delay.as_mut() {
            delay.process(output);
        }
        self.revision.arrangement().master_mix().apply(output);
        for chain in &mut self.device_chains {
            chain.commit_block();
        }
        for chain in self.source_effects.chains_mut() {
            chain.commit_block();
        }
        for chain in &mut self.return_chains {
            chain.commit_block();
        }
        self.return_effect_tails.commit_block();
        for runtime in self.mutable_instruments.iter_mut().flatten() {
            runtime.commit_block();
        }
        for tail in self.tails.mutable_instruments[..tail_limit]
            .iter_mut()
            .flatten()
        {
            tail.commit_block();
        }
        for chain in self.tails.groups[..tail_limit].iter_mut().flatten() {
            chain.commit_block();
        }
        if tail_limit > 0 {
            self.tails.output_active[..tail_limit]
                .copy_from_slice(&self.tails.output_scratch[..tail_limit]);
        }
        std::mem::swap(&mut self.route_state.routes, &mut self.scratch.routes);
        std::mem::swap(&mut self.route_state.releases, &mut self.scratch.releases);
        std::mem::swap(
            &mut self.route_state.suppressions,
            &mut self.scratch.suppressions,
        );
        self.route_state.release_order = self.scratch.release_order;
        self.route_state.transitions.commit_scratch();
        self.clocks.performance_frame = performance_frame;
        self.clocks.arrangement_frame = arrangement_frame;
        self.clocks.arrangement_loop_pass = arrangement_loop_pass;
        self.clocks.interactive_start_frame = None;
        self.route_state.pending_shared_chase = None;
        self.route_state.pending_shared_live = None;
        if route_changed {
            self.advance_route_state_generation();
        }
        if let Some(pages) = pages {
            self.prefetch_upcoming_stream_pages(pages);
        }
        Ok(())
    }

    /// Reconsider block routing as soon as the scalar preroll has supplied
    /// the missing running stamps, for both upstream and Main-only effects.
    fn span_before_block_routing(&self, frames: usize) -> usize {
        let Some(runtime) = &self.compensation else {
            return frames;
        };
        match runtime
            .horizon()
            .saturating_sub(runtime.delays.running_stamp_streak())
        {
            0 => frames,
            missing => frames.min(missing as usize),
        }
    }

    /// Stage a due deterministic next-scene follow action into `self.route_scratch`
    /// right before `apply_due_routes` executes, performing zero heap allocations.
    fn stage_due_scene_follow(&mut self, performance_frame: u64) {
        let Some(follow) = self.route_state.pending_scene_follow else {
            return;
        };
        if follow.trigger_frame > performance_frame {
            return;
        }
        self.route_state.pending_scene_follow = None;
        let Some((start, end)) = self.revision.session().scene_cell_range(follow.next_scene) else {
            return;
        };
        for scene_position in start..end {
            let Some(cell_index) = self.revision.session().scene_cell_index(scene_position) else {
                continue;
            };
            let Some(cell) = self.revision.session().cells().get(cell_index).copied() else {
                continue;
            };
            let target = match cell.content {
                crate::PreparedSessionCellContent::Stop => RouteTarget::Silence,
                crate::PreparedSessionCellContent::Midi(clip) => {
                    if crate::session_inventory::EffectiveSessionMidi::new(
                        self.revision.session(),
                        self.midi_admission.as_ref(),
                    )
                    .midi_clip(clip)
                    .is_some_and(|prepared| prepared.track == cell.track)
                    {
                        RouteTarget::Session(clip)
                    } else {
                        continue;
                    }
                }
                crate::PreparedSessionCellContent::Audio(clip) => {
                    if self
                        .revision
                        .session()
                        .audio_clip(clip)
                        .is_some_and(|prepared| prepared.track == cell.track)
                    {
                        RouteTarget::Session(clip)
                    } else {
                        continue;
                    }
                }
            };
            let Some(track_index) = self
                .scratch
                .routes
                .iter()
                .position(|route| route.id == cell.track)
            else {
                continue;
            };
            if self.scratch.routes[track_index]
                .pending
                .is_none_or(|existing| existing.frame > performance_frame)
            {
                self.scratch.routes[track_index].pending = Some(PendingRoute {
                    note_chase: follow.note_chase,
                    frame: performance_frame,
                    beat: follow.trigger_beat,
                    target,
                    scene: Some(follow.next_scene),
                    current_reservation: None,
                });
            }
        }
        self.route_state.pending_scene_follow =
            self.plan_scene_follow(follow.next_scene, follow.trigger_beat, follow.note_chase);
    }

    fn apply_due_routes(
        &mut self,
        performance_frame: u64,
        arrangement_frame: u64,
        arrangement_loop_pass: u64,
        interactive_onset_floor: Option<crate::midi_compile::InteractiveOnsetFloor>,
    ) -> Result<(bool, bool), SessionPlaybackError> {
        let mut captured_release = false;
        let mut applied_route = false;
        self.preflight_current_due_routes(performance_frame, arrangement_frame)?;
        self.preflight_shared_due_routes(performance_frame)?;
        // Validate every shared restart identity before cutting any speculative
        // gate. Selected MIDI roots may own several independent destinations.
        for (index, route) in self.scratch.routes.iter().enumerate() {
            if route
                .pending
                .is_none_or(|pending| pending.frame > performance_frame)
            {
                continue;
            }
            for destination in 0..self.scratch.routes.len() {
                if self.revision.source_routing().is_shared(destination)
                    && self.revision.arrangement().tracks()[destination]
                        .midi_source_index
                        .unwrap_or(destination)
                        == index
                {
                    self.scratch.routes[destination]
                        .current_incarnation
                        .checked_add(1)
                        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                }
            }
        }

        for index in 0..self.scratch.routes.len() {
            let Some(pending) = self.scratch.routes[index]
                .pending
                .filter(|pending| pending.frame <= performance_frame)
            else {
                continue;
            };
            let owner = self.scratch.routes[index].owner;
            let current_plan = self.scratch.current_route_cut.get(index).copied().flatten();
            if self.current_sampler_route_track(index) {
                let plan = current_plan.ok_or(SessionPlaybackError::InvalidCommand)?;
                if plan.current_sampler_cut {
                    self.mutable_instruments
                        .get_mut(index)
                        .and_then(Option::as_mut)
                        .ok_or(SessionPlaybackError::MutableInstrumentRuntime)?
                        .cut_speculative_gate_deadlines_at(plan.frame);
                    self.scratch.routes[index].current_incarnation = plan.incarnation;
                    self.scratch.routes[index].current_first_frame = true;
                }
                self.scratch.routes[index].owner = plan.owner;
                self.scratch.routes[index].pending = None;
                let fade = self.audio_release_fade();
                super::audio_release::begin(
                    &mut self.scratch.routes[index],
                    owner,
                    performance_frame,
                    fade,
                )?;
                let track = self.scratch.routes[index].id;
                let applied_beat = timing_view_for(
                    self.revision.session(),
                    self.periodic_tempo(),
                    self.clocks.anchor,
                )
                .frame_to_beat(performance_frame)
                .unwrap_or(pending.beat);
                if owner != plan.owner || matches!(pending.target, RouteTarget::Session(_)) {
                    self.route_state.transitions.stage(
                        route_transitions::AppliedSessionRouteTransition {
                            track,
                            scene: pending.scene,
                            previous: owner.into(),
                            target: plan.owner.into(),
                            performance_frame,
                            content_frame: arrangement_frame,
                            loop_pass: arrangement_loop_pass,
                            beat: applied_beat,
                        },
                    );
                }
                self.scratch.suppressions.retain(|e| e.track != track);
                applied_route = true;
                continue;
            }
            for destination in 0..self.scratch.routes.len() {
                if self.revision.arrangement().tracks()[destination]
                    .midi_source_index
                    .unwrap_or(destination)
                    != index
                {
                    continue;
                }
                if self.revision.source_routing().is_shared(destination) {
                    self.scratch.routes[destination].current_incarnation = self.scratch.routes
                        [destination]
                        .current_incarnation
                        .checked_add(1)
                        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                    if let Some(receiver) =
                        self.revision.source_routing().receiver_index(destination)
                        && let Some(runtime) = self
                            .mutable_instruments
                            .get_mut(receiver)
                            .and_then(Option::as_mut)
                    {
                        runtime.cut_contributor_speculative_at(
                            self.scratch.routes[destination].id,
                            performance_frame,
                        );
                        continue;
                    }
                }
                if self
                    .mutable_instruments
                    .get(destination)
                    .and_then(Option::as_ref)
                    .is_some_and(|runtime| !runtime.speculative_is_quiescent())
                {
                    return Err(SessionPlaybackError::MutableInstrumentActive);
                }
                if transition_captures(owner, pending.target) {
                    self.capture_outgoing(
                        destination,
                        owner,
                        arrangement_frame,
                        performance_frame,
                        interactive_onset_floor,
                    )?;
                    captured_release = true;
                }
            }
            let is_audio = matches!(pending.target, RouteTarget::Session(clip) if self.revision.session().audio_clip(clip).is_some());
            let target_beat = if matches!(pending.target, RouteTarget::Session(_)) && !is_audio {
                timing_view_for(
                    self.revision.session(),
                    self.periodic_tempo(),
                    self.clocks.anchor,
                )
                .frame_to_beat(performance_frame)
                .map_err(|_| SessionPlaybackError::TempoConversion)?
            } else {
                pending.beat
            };
            let next_owner = if let Some(plan) = current_plan {
                plan.owner
            } else {
                self.owner_for_target(
                    pending.target,
                    target_beat,
                    performance_frame,
                    pending.note_chase,
                )?
            };
            self.scratch.routes[index].owner = next_owner;
            self.scratch.routes[index].pending = None;
            let fade = self.audio_release_fade();
            super::audio_release::begin(
                &mut self.scratch.routes[index],
                owner,
                performance_frame,
                fade,
            )?;
            let applied_beat = if matches!(pending.target, RouteTarget::Session(_)) && !is_audio {
                target_beat
            } else {
                timing_view_for(
                    self.revision.session(),
                    self.periodic_tempo(),
                    self.clocks.anchor,
                )
                .frame_to_beat(performance_frame)
                .unwrap_or(pending.beat)
            };
            if owner != next_owner || matches!(pending.target, RouteTarget::Session(_)) {
                self.route_state.transitions.stage(
                    route_transitions::AppliedSessionRouteTransition {
                        track: self.scratch.routes[index].id,
                        scene: pending.scene,
                        previous: owner.into(),
                        target: next_owner.into(),
                        performance_frame,
                        content_frame: arrangement_frame,
                        loop_pass: arrangement_loop_pass,
                        beat: applied_beat,
                    },
                );
            }
            applied_route = true;
            if transition_captures(owner, pending.target) {
                for destination in 0..self.scratch.routes.len() {
                    if self.revision.arrangement().tracks()[destination]
                        .midi_source_index
                        .unwrap_or(destination)
                        == index
                    {
                        let track = self.scratch.routes[destination].id;
                        self.scratch
                            .suppressions
                            .retain(|entry| entry.track != track);
                    }
                }
            }
        }
        Ok((captured_release, applied_route))
    }
}
