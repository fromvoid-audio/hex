//! Playing-transport block rendering and due-route application.
use super::*;

mod routing;

impl SessionPlayback {
    pub(super) fn render_playing<P: MediaPages + ?Sized>(
        &mut self,
        revision: &PreparedRevision,
        output: &mut [Frame],
        pages: Option<&mut P>,
        sinks: &mut RenderSinks<'_, '_, '_, '_, '_>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
        inputs: RenderBlockInputs<'_>,
    ) -> Result<(), SessionPlaybackError> {
        self.with_render_scratch_and_scalar(|playback, render_scratch, scalar, daw_modulation| {
            playback.render_playing_with_scalar(
                revision,
                output,
                pages,
                sinks,
                foreign,
                (render_scratch, scalar, daw_modulation),
                inputs,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn render_playing_with_scalar<P: MediaPages + ?Sized>(
        &mut self,
        revision: &PreparedRevision,
        output: &mut [Frame],
        mut pages: Option<&mut P>,
        sinks: &mut RenderSinks<'_, '_, '_, '_, '_>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
        (render_scratch, mut scalar, mut daw_modulation): (
            &mut RenderScratch,
            Option<&mut crate::scalar_automation::StateSet>,
            Option<&mut crate::daw_modulation::DawModulationRuntime>,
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
        let recorded = capture.as_deref().and_then(|sink| sink.recorded_tracks());
        let recorded_track = recorded.and_then(|takes| takes.instrument());
        let has_recording = recorded.is_some();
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
        if let Some(daw) = daw_modulation.as_deref_mut() {
            daw.begin_block();
        }
        for runtime in self.mutable_instruments.iter_mut().flatten() {
            runtime.begin_block();
        }
        if let Some(keyboard) = &mut self.live_input.computer_keyboard {
            self.foreign_arrangement.pad_audition = keyboard.stage_pad_audition(
                &self.revision,
                &mut self.mutable_instruments,
                &self.route_state.source_voice_envelopes,
            )?;
        }
        let pad_capture = self.begin_pad_capture(observer.as_deref());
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
        self.scratch.pending_scene_follow = self.route_state.pending_scene_follow;
        self.scratch.recall = self.route_state.recall;
        self.sync_scene_recall(self.clocks.performance_frame, self.clocks.arrangement_frame);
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
        let mut next_route = self.next_render_change(performance_frame);
        let mut next_replay = performance_frame;
        // A one-frame loop revisits the same resident mix on every sample.
        // Reuse only the dry pre-Main frame within this render transaction.
        // Main DSP, clocks, loop passes and the block commit still advance.
        let repeat_dry_frame = region
            .is_some_and(|r| arrangement_frame == r.start() && r.end() - r.start() == 1)
            && output.len() > 1
            && next_route.is_none()
            && pages.is_none()
            && observer.is_none()
            && capture.as_ref().is_none_or(|sink| sink.peaks_only())
            && live_audio.is_none()
            && scalar.is_none()
            && daw_modulation.is_none()
            && self.can_repeat_dry_mix(revision);
        let mut dry_frame = None;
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
            let (captured_release, applied_route) =
                if next_route.is_some_and(|next| next <= performance_frame) {
                    self.stage_due_scene_follow(performance_frame);
                    self.stage_due_clip_follows(performance_frame, self.clocks.anchor);
                    let result = self.apply_due_routes(
                        performance_frame,
                        arrangement_frame,
                        arrangement_loop_pass,
                        (arrangement_loop_pass == 0)
                            .then_some(self.clocks.interactive_onset_floor)
                            .flatten(),
                    )?;
                    next_route = self.next_render_change(performance_frame);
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
            // Project the same event deadlines for compensated and ordinary
            // rendering. The first span of a new route releases the old gates.
            if performance_frame >= next_replay || applied_route {
                let timing = timing_view_for(
                    revision.session(),
                    self.periodic_tempo(),
                    self.clocks.anchor,
                );
                let scheduled = recorded_track
                    .and_then(|id| self.scratch.routes.iter().find(|r| r.id.value() == id))
                    .and_then(|route| recorded_source(capture.as_deref(), route))
                    .and_then(|source| source.midi_loop());
                next_replay = if let Some(keyboard) = self.live_input.computer_keyboard.as_mut() {
                    keyboard.stage_recorded_midi(
                        scheduled.filter(|_| recorded_track == Some(keyboard.track().value())),
                        &timing,
                        performance_frame,
                    )
                } else {
                    self.foreign_arrangement.stage_recorded_midi(
                        recorded_track,
                        scheduled,
                        &timing,
                        performance_frame,
                    )
                }
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            }
            let replay_span = usize::try_from(next_replay.saturating_sub(performance_frame))
                .unwrap_or(usize::MAX)
                .max(1);
            let upstream_frame_routing = self
                .compensation
                .as_ref()
                .is_some_and(|runtime| runtime.graph.needs_upstream_frame_routing());
            if upstream_frame_routing && resident_source_index == resident_source_end {
                let mut span_limit = (output.len() - output_offset).min(replay_span);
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
                    && daw_modulation.is_none()
                    && self.aux_routers.multi_output_router.is_none()
                    && !self.jump_crossfade_active(performance_frame)
                    && !has_recording
                    && span_limit >= 3 * 256
                    && let Some(pipelined_frames) = self.try_render_pipelined_compensated_blocks(
                        output,
                        &mut compensated::PipelinedBlocksCall {
                            revision,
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
                    self.prune_expired_scratch_state(performance_frame);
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
                    if let Some(daw) = daw_modulation.as_deref_mut() {
                        let daw_clock = crate::effect_clock::ArrangementEffectClock::session(
                            self.revision.session().timing(),
                            arrangement_frame,
                            performance_frame,
                            arrangement_loop_pass,
                            true,
                        );
                        daw.render_chunk(block_count, output_offset, Some(&daw_clock))
                            .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
                    }
                    let combined_external = crate::daw_modulation::CombinedExternalAutomation {
                        scalar: scalar.as_deref(),
                        daw: daw_modulation.as_deref(),
                    };
                    let external = combined_external.as_option();
                    let rendered = self.render_compensated_route_block(
                        &mut output[output_offset..chunk_end],
                        compensated::CompensatedBlockCall {
                            revision,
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
                            daw: daw_modulation.as_deref(),
                        },
                    );
                    rendered?;
                    if let Some(daw) = daw_modulation.as_deref().filter(|d| d.has_main_gain()) {
                        let master = self.revision.arrangement().master_mix();
                        daw.apply_main_gain(
                            &mut output[output_offset..chunk_end],
                            master.value(),
                            master.mono(),
                        );
                    }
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
                    self.prune_expired_scratch_state(performance_frame);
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
                let observer_touches_mutable = observer.as_deref().is_some_and(|obs| {
                    self.scratch
                        .routes
                        .iter()
                        .enumerate()
                        .any(|(index, route)| {
                            self.mutable_instruments
                                .get(index)
                                .and_then(Option::as_ref)
                                .is_some()
                                && (obs.observes_owner(crate::ProcessorChainOwner::Track(
                                    route.id.value(),
                                )) || self.revision.arrangement().tracks()[index]
                                    .instrument_id
                                    .is_some_and(|id| {
                                        obs.observes_owner(crate::ProcessorChainOwner::Source(
                                            id.value(),
                                        ))
                                    }))
                        })
                });
                let mutable_loop_pass = (count > 1
                    && self.revision.session().has_mutable_instruments()
                    && !observer_touches_mutable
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
                    revision,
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
                // Do not align or bypass the take as a resident dry source.
                if let Some(takes) = capture.as_deref().and_then(|sink| sink.recorded_tracks()) {
                    for (index, route) in self.scratch.routes.iter().enumerate() {
                        if takes.get(route.id.value()).is_some() {
                            resident_source_eligible[index] = false;
                            resident_instrument_eligible[index] = false;
                        }
                    }
                }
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
            chunk_frames = chunk_frames.min(replay_span);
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
            if let Some(daw) = daw_modulation.as_deref_mut() {
                let daw_clock = crate::effect_clock::ArrangementEffectClock::session(
                    self.revision.session().timing(),
                    arrangement_frame,
                    performance_frame,
                    arrangement_loop_pass,
                    true,
                );
                daw.render_chunk(chunk_frames, output_offset, Some(&daw_clock))
                    .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
            }
            let combined_external = crate::daw_modulation::CombinedExternalAutomation {
                scalar: scalar.as_deref(),
                daw: daw_modulation.as_deref(),
            };
            let external = combined_external.as_option();
            if upstream_frame_routing {
                self.render_compensated_route_frame(
                    &mut output[output_offset..chunk_end],
                    compensated::CompensatedFrameCall {
                        revision,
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
                        daw: daw_modulation.as_deref(),
                    },
                )?;
                if use_resident_sources {
                    resident_source_index += 1;
                }
            } else if let Some(frame) = dry_frame {
                output[output_offset] = frame;
            } else {
                self.render_route_chunk(
                    revision,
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
                    ForeignRenderStage {
                        foreign,
                        external,
                        daw: daw_modulation.as_deref(),
                    },
                )?;
                if repeat_dry_frame {
                    dry_frame = Some(output[output_offset]);
                }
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
            if !upstream_frame_routing && chunk_frames > 1 && self.compensation.is_some() {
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
                        daw: daw_modulation.as_deref(),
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
            if let Some(daw) = daw_modulation.as_deref().filter(|d| d.has_main_gain()) {
                let master = self.revision.arrangement().master_mix();
                daw.apply_main_gain(
                    &mut output[output_offset..chunk_end],
                    master.value(),
                    master.mono(),
                );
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
            self.prune_expired_scratch_state(performance_frame);
            output_offset = chunk_end;
        }

        let daw_applied_main_gain = daw_modulation
            .as_deref()
            .is_some_and(crate::daw_modulation::DawModulationRuntime::has_main_gain);
        if let Some(daw) = daw_modulation {
            daw.commit_block();
        }
        self.finish_pad_capture(pad_capture, observer, output.len());
        self.commit_playing_block(routing::PlayingBlockCommit {
            output,
            output_offset,
            timing_run,
            tail_limit,
            performance_frame,
            arrangement_frame,
            arrangement_loop_pass,
            route_changed,
            capture,
            pages,
            daw_applied_main_gain,
        });
        Ok(())
    }

    // A dry audio track has no device meters or per-pass state beyond its last
    // source frame, which is identical on each pass. Never reuse live inputs,
    // fader ramps, releases, taps, or a mix with time-dependent track DSP.
    fn can_repeat_dry_mix(&self, revision: &PreparedRevision) -> bool {
        let project = revision.arrangement();
        self.compensation.is_none()
            && revision.gain_recording_track().is_none()
            && !self.handoff_policy.current_sampler_console
            && self.device_transitions.jump_crossfade.is_none()
            && self.live_input.computer_keyboard.is_none()
            && self.live_input.current_sampler_keyboards.is_empty()
            && self.aux_routers.browser_audition.voices.is_empty()
            && self.capture_gain.gain_recording_override.is_none()
            && !self.scratch.mixer_recording.is_active()
            && self.scratch.releases.is_empty()
            && self.tails.group_limit == 0
            && self.return_effect_tails.slots().iter().all(Option::is_none)
            && project.return_buses().is_empty()
            && !project.contains_streamed_sources()
            && self.scratch.routes.iter().all(|route| {
                matches!(route.owner, RouteOwner::Arrangement)
                    && route.audio_release.is_none()
                    && route
                        .active_clip_fade(
                            self.clocks.arrangement_frame,
                            self.clocks.performance_frame,
                        )
                        .is_none()
            })
            && project.tracks().iter().enumerate().all(|(index, track)| {
                track.instrument_id.is_none()
                    && !track.has_instrument_source()
                    && !track.requires_ordered_processing()
                    && !track.has_gain_automation()
                    && track.sends().is_empty()
                    && !self.scratch.track_faders[index].active()
                    && !self.source_effects.has_chain(index)
                    && !revision.source_routing().is_shared(index)
            })
    }

    fn prune_expired_scratch_state(&mut self, performance_frame: u64) {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::{Command, Created, Editor, Project};
    use std::collections::BTreeMap;

    #[test]
    fn expired_suppressions_are_pruned_and_restore_compensated_block_fast_path() {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "midi".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(
                hex_project::MidiCommand::PlaceMidiClipWithNotes {
                    track,
                    start: hex_project::BeatTime::ZERO,
                    length: hex_project::BeatTime::ONE,
                    notes: vec![hex_project::MidiNoteInsert {
                        active: true,
                        start: hex_project::BeatTime::ZERO,
                        duration: hex_project::BeatTime::from_ratio(1, 2).unwrap(),
                        pitch: 60,
                        channel: 0,
                        velocity: 100,
                    }],
                },
            ))
            .unwrap()
        else {
            panic!("clip")
        };
        let note = editor
            .project()
            .tracks()
            .iter()
            .find(|t| t.id() == track)
            .unwrap()
            .midi_clips()[0]
            .notes()[0]
            .id();
        let limiter =
            crate::default_native_device_state(crate::DeviceTypeId::from_static("hex.limiter"))
                .unwrap();
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: limiter,
            }))
            .unwrap();
        let revision = Arc::new(
            PreparedRevision::prepare(
                editor.project(),
                &BTreeMap::new(),
                Arc::new(crate::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let mut playback = SessionPlayback::new(revision).unwrap();
        let horizon = playback
            .compensation
            .as_ref()
            .expect("limiter track must activate latency compensation")
            .horizon() as usize;
        playback.apply(SessionPlaybackCommand::Play).unwrap();

        // Warm the compensation delay-stamp ring past `horizon` so block-compensated routing is eligible.
        let mut warmup = vec![[0.0; 2]; horizon.max(64) + 64];
        playback.render(&mut warmup).unwrap();
        let before_frame = playback.clocks.performance_frame;
        assert!(playback.route_state.suppressions.is_empty());

        // Seed an expiring suppression and verify render prunes it cleanly.
        let key = crate::mutable_instrument::MutableOccurrenceKey {
            track,
            clip,
            note,
            iteration: 0,
            loop_pass: 0,
        };
        playback.route_state.suppressions.push(
            crate::midi_template::MidiOccurrenceSuppression::analytic(key, before_frame + 32),
        );
        let mut output = [[0.0; 2]; 64];
        playback.render(&mut output).unwrap();
        assert_eq!(playback.clocks.performance_frame, before_frame + 64);
        assert!(
            playback.route_state.suppressions.is_empty(),
            "expired suppression must be pruned after advancing performance_frame"
        );

        // Directly verify the shared fast-path helper prunes expired suppressions while keeping live ones.
        playback.scratch.suppressions.clear();
        playback.scratch.suppressions.push(
            crate::midi_template::MidiOccurrenceSuppression::analytic(key, 100),
        );
        playback.scratch.suppressions.push(
            crate::midi_template::MidiOccurrenceSuppression::analytic(key, 200),
        );
        playback.prune_expired_scratch_state(100);
        assert_eq!(playback.scratch.suppressions.len(), 1);
        assert_eq!(playback.scratch.suppressions[0].until_frame, 200);
    }
}
