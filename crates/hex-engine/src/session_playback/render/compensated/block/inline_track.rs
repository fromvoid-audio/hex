//! Inline steady-state compensated track rendering: audio/instrument sources,
//! releases, live input, source effects, pre/post-instrument effect stages,
//! and handoff into shared post-fader/send routing.
use super::*;

pub(super) struct InlineTrackInput<'a, P: MediaPages + ?Sized> {
    pub(super) pages: Option<&'a mut P>,
    pub(super) inputs: RenderBlockInputs<'a>,
}

impl SessionPlayback {
    pub(super) fn render_compensated_track_inline<P: MediaPages + ?Sized>(
        &mut self,
        index: usize,
        ctx: &RouteBlockContext<'_>,
        input: InlineTrackInput<'_, P>,
        io: &mut RouteBlockWaveIo<'_, '_, '_, '_, '_>,
        stage: ForeignRenderStage<'_>,
    ) -> Result<(), SessionPlaybackError> {
        let InlineTrackInput { mut pages, inputs } = input;
        let scratch = &mut *io.scratch;
        let observer = &mut *io.observer;
        let capture = &mut *io.capture;
        let return_written_mask = &mut *io.return_written_mask;
        let ForeignRenderStage {
            foreign,
            external,
            daw,
        } = stage;
        let count = ctx.count;
        let work_start = self.telemetry.render_work.track(index);
        let inline_res: Result<(), SessionPlaybackError> = (|| {
            let route = self.scratch.routes[index];
            let generator = &mut scratch.generator[..count];

            let (
                has_instrument,
                has_midi_source,
                has_foreign_instrument,
                slot,
                device_count,
                track_has_key,
            ) = {
                let track = &self.revision.arrangement().tracks()[index];
                let compensation = self
                    .compensation
                    .as_ref()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                let devices = &compensation.graph.tracks[index].devices;
                (
                    track.instrument.is_some(),
                    track.midi_source_index.is_some(),
                    track.foreign_instrument.is_some(),
                    track.instrument_position(),
                    devices.len(),
                    devices
                        .iter()
                        .any(|&node| compensation.graph.stage_has_key(node)),
                )
            };
            let take = recorded_source(capture.as_deref(), &route).filter(|_| ctx.playing);
            let has_live_audio_for_track = take.is_some()
                || inputs
                    .live_audio
                    .is_some_and(|input| input.track == route.id);
            let in_place_resident = !ctx.has_routed_input[index]
                && !track_has_key
                && !has_live_audio_for_track
                && index < self.scratch.resident_sources.len();
            let historical_floor = self.historical_floor_for(index);
            let has_mutable_instrument = self
                .mutable_instruments
                .get(index)
                .and_then(Option::as_ref)
                .is_some();
            let has_source_owner = !ctx.playing
                && self
                    .mutable_instruments
                    .get(index)
                    .and_then(Option::as_ref)
                    .is_some_and(|runtime| runtime.is_source_owner());
            let has_source_effects = self.source_effects.has_chain(index);
            let has_analytic_source = ctx.playing
                && (has_instrument
                    || has_midi_source
                    || self.revision.source_routing().is_shared(index)
                    || !matches!(route.owner, RouteOwner::Arrangement));
            // Release entries are sorted by track, tail group and voice order.
            // The graph visits tracks in topological rather than index order.
            let first_release = self
                .scratch
                .releases
                .partition_point(|entry| entry.location.track_index() < index);
            let remaining = &self.scratch.releases[first_release..];
            let releases = &remaining
                [..remaining.partition_point(|entry| entry.location.track_index() == index)];
            let keyboard_track = self
                .live_input
                .computer_keyboard
                .as_ref()
                .is_some_and(|kb| !kb.is_source_input() && kb.track() == route.id);
            let has_generator = take.is_some_and(|source| source.is_instrument())
                || keyboard_track
                || ctx.source_input_receiver == Some(index)
                || !releases.is_empty()
                || has_analytic_source
                || (ctx.playing && has_mutable_instrument)
                || has_source_owner
                || has_foreign_instrument
                || has_source_effects;

            {
                let audio = if in_place_resident {
                    &mut self.scratch.resident_sources[index][..count]
                } else {
                    &mut scratch.audio[..count]
                };
                if ctx.playing {
                    let direct_overwrite = matches!(route.owner, RouteOwner::Arrangement)
                        && route
                            .active_clip_fade(ctx.arrangement_frame, ctx.performance_frame)
                            .is_none()
                        && route.audio_release.is_none()
                        && self
                            .aux_routers
                            .browser_audition
                            .voices
                            .for_track(&route)
                            .is_empty()
                        && !ctx
                            .loop_fade
                            .is_some_and(|fade| fade.intersects(ctx.arrangement_frame, count))
                        && self.revision.arrangement().tracks()[index]
                            .try_render_raw_audio_overwrite(ctx.arrangement_frame, audio);
                    if !direct_overwrite {
                        audio.fill([0.0; 2]);
                        render_route_source_chunk(
                            RouteSourceContext {
                                revision: &self.revision,
                                midi: crate::session_inventory::EffectiveSessionMidi::new(
                                    self.revision.session(),
                                    self.midi_admission.as_ref(),
                                ),
                                route,
                                historical_floor,
                                interactive_onset_floor: (ctx.loop_pass == 0)
                                    .then_some(self.clocks.interactive_onset_floor)
                                    .flatten(),
                                suppressions: &self.scratch.suppressions,
                                continuations: &self.analytic_state.analytic_continuations,
                                index,
                                raw: true,
                                loop_fade: ctx.loop_fade,
                                timing: &ctx.timing,
                                table: self.revision.session().sine_table(),
                            },
                            &mut self.spans,
                            ctx.performance_frame,
                            ctx.arrangement_frame,
                            audio,
                            pages.as_deref_mut(),
                            SourceStage::audio(
                                self.aux_routers.browser_audition.voices.for_track(&route),
                                self.aux_routers.browser_audition.window.as_ref(),
                            ),
                        )?;
                    }
                    quantized_jump::apply_or_record_track_source(
                        &mut self.scratch.routes[index],
                        self.device_transitions.jump_crossfade,
                        ctx.performance_frame,
                        audio,
                    );
                } else {
                    audio.fill([0.0; 2]);
                }
            }

            if let Some(source) = take.filter(|source| !source.is_instrument()) {
                source.render(
                    ctx.performance_frame,
                    &mut scratch.audio[..count],
                    &ctx.timing,
                );
            }
            if let Some(input) = inputs.live_audio.filter(|input| input.track == route.id) {
                let audio = &mut scratch.audio[..count];
                if ctx.playing {
                    for (i, (dst, src)) in audio
                        .iter_mut()
                        .zip(&input.frames[ctx.frame_offset..ctx.frame_offset + count])
                        .enumerate()
                    {
                        if self.track_monitors_live_audio(
                            index,
                            ctx.arrangement_frame + i as u64,
                            true,
                        ) {
                            dst[0] += src[0];
                            dst[1] += src[1];
                        }
                    }
                } else {
                    let track = &self.revision.arrangement().tracks()[index];
                    if Self::track_monitors_live_audio_for(
                        track,
                        route.owner,
                        ctx.arrangement_frame,
                        false,
                    ) {
                        audio.copy_from_slice(
                            &input.frames[ctx.frame_offset..ctx.frame_offset + count],
                        );
                    }
                }
            }

            if has_generator {
                generator.fill([0.0; 2]);
            }

            if has_analytic_source {
                render_source_instrument_chunk(
                    RouteSourceContext {
                        revision: &self.revision,
                        midi: crate::session_inventory::EffectiveSessionMidi::new(
                            self.revision.session(),
                            self.midi_admission.as_ref(),
                        )
                        .with_overdub(overdub(take)),
                        route: effective_midi_route(&self.revision, &self.scratch.routes, index)?,
                        historical_floor: self.historical_floor_for(index),
                        interactive_onset_floor: (ctx.loop_pass == 0)
                            .then_some(self.clocks.interactive_onset_floor)
                            .flatten(),
                        suppressions: &self.scratch.suppressions,
                        continuations: &self.analytic_state.analytic_continuations,
                        index,
                        raw: true,
                        loop_fade: None,
                        timing: &ctx.timing,
                        table: self.revision.session().sine_table(),
                    },
                    shared_source::SharedSourceRoutes {
                        routes: &self.scratch.routes,
                        historical_floor: self.clocks.historical_floor,
                        route_floors: &self.clocks.route_historical_floors,
                    },
                    &mut self.spans,
                    ctx.performance_frame,
                    ctx.arrangement_frame,
                    generator,
                )?;
            }

            if ctx.source_input_receiver == Some(index) {
                if ctx.playing {
                    let authored = self.authored_source_voices(index)?;
                    source_live::render_source_live_input(
                        source_live::SourceLiveInput {
                            revision: &self.revision,
                            keyboard: self.live_input.computer_keyboard.as_deref_mut(),
                            source: self.mutable_instruments[index].as_mut(),
                            onsets: &mut self.analytic_state.mutable_onsets,
                            events: &mut self.analytic_state.mutable_events,
                            authored,
                            performance: ctx.performance_frame,
                            timing: &ctx.timing,
                            playing: true,
                            parameter_values: None,
                            pending: self.route_state.pending_shared_live,
                        },
                        generator,
                    )?;
                } else {
                    let parameter_context = instrument_automation::SourceAutomation::new(
                        &self.revision,
                        index,
                        instrument_automation::Origin {
                            arrangement: Some(ctx.arrangement_frame),
                            performance: ctx.performance_frame,
                            pass: ctx.loop_pass,
                            running: false,
                        },
                        generator.len(),
                    )?;
                    let parameter_block = parameter_context.block();
                    source_live::render_source_live_input(
                        source_live::SourceLiveInput {
                            revision: &self.revision,
                            keyboard: self.live_input.computer_keyboard.as_deref_mut(),
                            source: self.mutable_instruments[index].as_mut(),
                            onsets: &mut self.analytic_state.mutable_onsets,
                            events: &mut self.analytic_state.mutable_events,
                            authored: 0,
                            performance: ctx.performance_frame,
                            timing: &ctx.timing,
                            playing: false,
                            parameter_values: parameter_block.as_ref().map(|values| {
                                values as &dyn hex_lattice::NativeParameterAutomation
                            }),
                            pending: None,
                        },
                        generator,
                    )?;
                    self.source_effects.stage_effect_notes(
                        index,
                        &mut self.device_chains[index],
                        &self.analytic_state.mutable_events,
                        generator.len(),
                    )?;
                }
            } else if has_source_owner
                && let Some(runtime) = self.mutable_instruments[index]
                    .as_mut()
                    .filter(|runtime| runtime.is_source_owner())
            {
                self.analytic_state.mutable_onsets.clear();
                let source_clock = runtime
                    .source_monitor_clock(
                        ctx.timing
                            .frame_to_beat(ctx.performance_frame)
                            .map_err(|_| SessionPlaybackError::TempoConversion)?
                            .raw(),
                        ctx.timing
                            .tempo_micro_bpm_at_frame(ctx.performance_frame)
                            .ok_or(SessionPlaybackError::TempoConversion)?,
                        ctx.timing.sample_rate(),
                    )
                    .map_err(|error| error.render_error())?;
                let parameter_context = instrument_automation::SourceAutomation::new(
                    &self.revision,
                    index,
                    instrument_automation::Origin {
                        arrangement: Some(ctx.arrangement_frame),
                        performance: ctx.performance_frame,
                        pass: ctx.loop_pass,
                        running: false,
                    },
                    generator.len(),
                )?;
                let parameter_block = parameter_context.block();
                let static_bypassed =
                    self.revision.arrangement().tracks()[index].instrument_bypassed;
                let instrument_bypass = parameter_block.as_ref().map(|block| {
                    crate::mutable_instrument::InstrumentBypassInput {
                        block,
                        offset: 0,
                        static_bypassed,
                    }
                });
                runtime
                    .process_source_segment(
                        ctx.performance_frame,
                        generator,
                        &mut self.analytic_state.mutable_onsets,
                        &mut self.analytic_state.mutable_events,
                        crate::mutable_instrument::SegmentHostInputs {
                            clock: Some(&source_clock),
                            arrangement_clock: parameter_context.arrangement_clock(),
                            automation: parameter_block
                                .as_ref()
                                .filter(|values| {
                                    !hex_lattice::NativeParameterAutomation::parameter_ids(*values)
                                        .is_empty()
                                })
                                .map(|values| {
                                    values as &dyn hex_lattice::NativeParameterAutomation
                                }),
                            instrument_bypass,
                            ..Default::default()
                        },
                        None,
                    )
                    .map_err(|error| error.render_error())?;
                self.source_effects.stage_effect_notes(
                    index,
                    &mut self.device_chains[index],
                    &self.analytic_state.mutable_events,
                    generator.len(),
                )?;
            }

            let is_pm_dest = self
                .aux_routers
                .processor_midi_router
                .as_deref()
                .is_some_and(|pm| pm.is_destination_track(index));
            let is_pm_source = self
                .aux_routers
                .processor_midi_router
                .as_deref()
                .is_some_and(|pm| pm.is_source_track(index));
            if is_pm_dest && let Some(pm) = self.aux_routers.processor_midi_router.as_deref_mut() {
                pm.deliver_for_track(route.id.value())?;
                if !pm.delivered.is_empty()
                    && let Some(runtime) = self
                        .mutable_instruments
                        .get_mut(index)
                        .and_then(Option::as_mut)
                {
                    processor_midi::stage_delivered_to_mutable_instrument(
                        runtime,
                        route.id,
                        pm.delivered.as_slice(),
                        &pm.delivered_tokens[..pm.delivered.len()],
                        ctx.frame_offset,
                        count,
                    )?;
                }
            }

            if ctx.playing && has_mutable_instrument {
                render_mutable_instrument_chunk(
                    MutableInstrumentChunkContext {
                        revision: &self.revision,
                        midi: crate::session_inventory::EffectiveSessionMidi::new(
                            self.revision.session(),
                            self.midi_admission.as_ref(),
                        )
                        .with_overdub(overdub(take)),
                        sources: inputs.sources,
                        routes: &self.scratch.routes,
                        runtimes: &mut self.mutable_instruments,
                        onsets: &mut self.analytic_state.mutable_onsets,
                        suppressions: &self.scratch.suppressions,
                        events: &mut self.analytic_state.mutable_events,
                        spans: &mut self.spans,
                        performance_frame: ctx.performance_frame,
                        arrangement_frame: ctx.arrangement_frame,
                        arrangement_loop_pass: ctx.loop_pass,
                        transient: None,
                        chase_at_start: self.clocks.interactive_start_frame
                            == Some(ctx.performance_frame),
                        interactive_onset_floor: (ctx.loop_pass == 0)
                            .then_some(self.clocks.interactive_onset_floor)
                            .flatten(),
                        pending_shared_chase: self.route_state.pending_shared_chase,
                        loop_region: if self.handoff_policy.linear_arrangement_export {
                            None
                        } else {
                            ctx.region.filter(|region| region.enabled())
                        },
                        timing: &ctx.timing,
                        daw,
                    },
                    index,
                    generator,
                    native_parameter_input::active_processing_mut(
                        &mut self.native_input.native_parameter_state,
                        &mut self.native_input.live_native_input,
                    ),
                )?;
                self.source_effects.stage_effect_notes(
                    index,
                    &mut self.device_chains[index],
                    &self.analytic_state.mutable_events,
                    generator.len(),
                )?;
            }

            for release in releases {
                let remaining = release.end_frame().saturating_sub(ctx.performance_frame);
                let frames = count.min(usize::try_from(remaining).unwrap_or(usize::MAX));
                render_release_raw(
                    release,
                    self.revision.arrangement().shared_contexts(),
                    &self.analytic_state.retained_contexts,
                    &self.analytic_state.analytic_continuations,
                    ctx.performance_frame,
                    ctx.playing,
                    &mut generator[..frames],
                )?;
            }

            if let Some(keyboard) = self
                .live_input
                .computer_keyboard
                .as_deref_mut()
                .filter(|_| keyboard_track)
            {
                let clock = keyboard
                    .musical_clock(&ctx.timing, ctx.performance_frame, ctx.playing)
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                keyboard
                    .render(generator, Some(&clock))
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            }

            if has_foreign_instrument {
                let track = &self.revision.arrangement().tracks()[index];
                let midi_route = effective_midi_route(&self.revision, &self.scratch.routes, index)?;
                let is_mo_source = self
                    .aux_routers
                    .multi_output_router
                    .as_deref()
                    .is_some_and(|mo| mo.is_source_track(index));
                let mid_block_interactive_start =
                    self.clocks.interactive_start_frame.is_some_and(|start| {
                        start > ctx.performance_frame
                            && start < ctx.performance_frame.saturating_add(count as u64)
                    });
                let batched_foreign_instrument = if !is_pm_dest
                    && !is_pm_source
                    && !is_mo_source
                    && !mid_block_interactive_start
                    && let Some(compensation) = self.compensation.as_ref()
                {
                    let clock = OriginWindow::from_incoming(
                        &compensation.delays,
                        ctx.stamps,
                        0,
                        ctx.stamp_summary,
                    );
                    let wet = &mut scratch.send[..count];
                    let handled = self.foreign_arrangement.try_render_block(
                        index,
                        track,
                        foreign_arrangement::FrameContext {
                            performance: ctx.performance_frame,
                            arrangement: ctx.arrangement_frame,
                            loop_pass: ctx.loop_pass,
                            playing: ctx.playing,
                            chase: self.clocks.interactive_start_frame
                                == Some(ctx.performance_frame),
                            interactive_onset_floor: (ctx.loop_pass == 0)
                                .then_some(self.clocks.interactive_onset_floor)
                                .flatten(),
                        },
                        foreign_arrangement::SessionRoute {
                            route: midi_route,
                            midi: crate::session_inventory::EffectiveSessionMidi::new(
                                self.revision.session(),
                                self.midi_admission.as_ref(),
                            )
                            .with_overdub(overdub(take)),
                            timing: &ctx.timing,
                            spans: &mut self.spans,
                        },
                        foreign_arrangement::BlockRenderIo {
                            offset: ctx.frame_offset,
                            output: wet,
                            onsets: &mut self.analytic_state.mutable_onsets,
                            foreign,
                            clock: &clock,
                        },
                    )?;
                    if handled {
                        for (dst, src) in generator.iter_mut().zip(wet.iter()) {
                            dst[0] += src[0];
                            dst[1] += src[1];
                        }
                    }
                    handled
                } else {
                    false
                };
                if !batched_foreign_instrument {
                    let mut pm = (is_pm_dest || is_pm_source)
                        .then(|| self.aux_routers.processor_midi_router.take())
                        .flatten();
                    let mut mo = is_mo_source
                        .then(|| self.aux_routers.multi_output_router.take())
                        .flatten();
                    let mut routed_cursor = 0_usize;
                    let block_frames = ctx.frame_offset.saturating_add(count);
                    let mut render_res: Result<(), SessionPlaybackError> = Ok(());
                    for (i, dst) in generator.iter_mut().enumerate().take(count) {
                        let stamp = ctx.stamps.stamp(i);
                        let clock = crate::signal_graph::OriginClock(stamp.as_ref());
                        let mut wet = [[0.0; 2]];
                        let mut routing_error = None;
                        let mut collecting;
                        let mut multi_out;
                        let (routed, base_foreign): (
                            &[hex_lattice::foreign::ForeignNote],
                            &mut dyn hex_lattice::foreign::ForeignProcessors,
                        ) = if let Some(state) = pm.as_deref_mut() {
                            let processor_midi::ProcessorMidiState {
                                router, delivered, ..
                            } = state;
                            let routed = if is_pm_dest {
                                processor_midi::routed_notes_for_frame(
                                    delivered.as_slice(),
                                    &mut routed_cursor,
                                    ctx.frame_offset,
                                    count,
                                    i,
                                )
                            } else {
                                &[]
                            };
                            let inner: &mut dyn hex_lattice::foreign::ForeignProcessors =
                                if is_pm_source {
                                    collecting = processor_midi::CollectingForeign {
                                        inner: foreign,
                                        router,
                                        block_frames,
                                        routing_error: &mut routing_error,
                                    };
                                    &mut collecting
                                } else {
                                    foreign
                                };
                            (routed, inner)
                        } else {
                            (&[], foreign)
                        };
                        let frame_foreign: &mut dyn hex_lattice::foreign::ForeignProcessors =
                            if let Some(slot) =
                                mo.as_deref_mut().and_then(|s| s.slot_for_track_mut(index))
                            {
                                multi_out = multi_output::MultiOutputForeign {
                                    inner: base_foreign,
                                    slot,
                                    local_offset: i,
                                    chunk_len: count,
                                };
                                &mut multi_out
                            } else {
                                base_foreign
                            };
                        let frame_perf = if ctx.playing {
                            ctx.performance_frame + i as u64
                        } else {
                            ctx.performance_frame
                        };
                        let frame_arr = if ctx.playing {
                            ctx.arrangement_frame + i as u64
                        } else {
                            ctx.arrangement_frame
                        };
                        let frame_res = self.foreign_arrangement.render_frame(
                            index,
                            track,
                            foreign_arrangement::FrameContext {
                                performance: frame_perf,
                                arrangement: frame_arr,
                                loop_pass: ctx.loop_pass,
                                playing: ctx.playing,
                                chase: self.clocks.interactive_start_frame == Some(frame_perf),
                                interactive_onset_floor: (ctx.loop_pass == 0)
                                    .then_some(self.clocks.interactive_onset_floor)
                                    .flatten(),
                            },
                            foreign_arrangement::SessionRoute {
                                route: midi_route,
                                midi: crate::session_inventory::EffectiveSessionMidi::new(
                                    self.revision.session(),
                                    self.midi_admission.as_ref(),
                                )
                                .with_overdub(overdub(take)),
                                timing: &ctx.timing,
                                spans: &mut self.spans,
                            },
                            foreign_arrangement::FrameRenderIo {
                                offset: ctx.frame_offset + i,
                                output: &mut wet,
                                onsets: &mut self.analytic_state.mutable_onsets,
                                routed_notes: routed,
                                foreign: frame_foreign,
                                clock: &clock,
                            },
                        );
                        if let Some(err) = routing_error {
                            render_res = Err(SessionPlaybackError::ProcessorMidiRouting(err));
                            break;
                        }
                        if let Err(err) = frame_res {
                            render_res = Err(err);
                            break;
                        }
                        dst[0] += wet[0][0];
                        dst[1] += wet[0][1];
                    }
                    if let Some(state) = mo {
                        self.aux_routers.multi_output_router = Some(state);
                    }
                    if let Some(state) = pm {
                        self.aux_routers.processor_midi_router = Some(state);
                    }
                    render_res?;
                }
            }

            let compensation = self
                .compensation
                .as_mut()
                .ok_or(SessionPlaybackError::DeviceRuntime)?;

            if let Some(source) = take.filter(|source| source.is_instrument()) {
                source.render(ctx.performance_frame, generator, &ctx.timing);
            }
            if has_source_effects {
                let clock = OriginWindow::from_incoming(
                    &compensation.delays,
                    ctx.stamps,
                    0,
                    ctx.stamp_summary,
                );
                self.source_effects
                    .process_with_live_input(
                        index,
                        generator,
                        &clock,
                        ctx.frame_offset,
                        native_parameter_input::active_processing_mut(
                            &mut self.native_input.native_parameter_state,
                            &mut self.native_input.live_native_input,
                        ),
                    )
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            }

            let track = &self.revision.arrangement().tracks()[index];
            let source_input_edge = compensation.graph.tracks[index].source_input;
            let audio_merge_edge = compensation.graph.tracks[index].audio_merge;
            let generator_merge_edge = compensation.graph.tracks[index].generator_merge;

            let (audio, key_taps): (&mut [Frame], &[[Frame; 256]]) = if in_place_resident {
                (&mut self.scratch.resident_sources[index][..count], &[])
            } else {
                (&mut scratch.audio[..count], &self.scratch.resident_sources)
            };

            compensation
                .edge_block(source_input_edge, audio)
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            if ctx.has_routed_input[index] {
                add_main_track(audio, &key_taps[index][..count]);
            }
            if device_count == 0
                && !has_generator
                && !ctx.has_routed_input[index]
                && generator_merge_edge.is_none()
                && audio.iter().all(|f| (f[0].to_bits() | f[1].to_bits()) == 0)
            {
                compensation
                    .edge_block(audio_merge_edge, audio)
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            } else {
                let mut pm = is_pm_source
                    .then(|| self.aux_routers.processor_midi_router.take())
                    .flatten();
                let mut routing_error = None;
                let block_frames = ctx.frame_offset.saturating_add(count);
                let mut collecting;
                let stage_foreign: &mut dyn hex_lattice::foreign::ForeignProcessors =
                    if let Some(state) = pm.as_deref_mut() {
                        collecting = processor_midi::CollectingForeign {
                            inner: foreign,
                            router: &mut state.router,
                            block_frames,
                            routing_error: &mut routing_error,
                        };
                        &mut collecting
                    } else {
                        foreign
                    };
                let mut stage_window = crate::signal_graph::BlockStageWindow {
                    offset: ctx.frame_offset,
                    stamps: ctx.stamps,
                    stamp_summary: ctx.stamp_summary,
                    key_taps,
                    key_buf: &mut scratch.key,
                };
                let stage_res: Result<(), SessionPlaybackError> = (|| {
                    for stage in 0..slot {
                        let node = compensation.graph.tracks[index].devices[stage];
                        compensation
                            .process_effect_stage_block(
                                node,
                                stage,
                                &mut self.device_chains[index],
                                audio,
                                &mut stage_window,
                                crate::native_parameter_input::StageIo {
                                    input: native_parameter_input::active_processing_mut(
                                        &mut self.native_input.native_parameter_state,
                                        &mut self.native_input.live_native_input,
                                    ),
                                    external,
                                    foreign: stage_foreign,
                                    key: None,
                                    observer,
                                },
                            )
                            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                    }
                    track.apply_instrument_input_gain(audio);
                    if self.telemetry.device_metering {
                        track.instrument_meter.observe_input(audio);
                    }
                    compensation
                        .edge_block(audio_merge_edge, audio)
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                    if has_generator
                        && let Some(gen_node) = compensation.graph.tracks[index].generator
                    {
                        let gen_delay =
                            compensation.graph.plan.nodes()[gen_node].output_arrival_frames;
                        let missing = (gen_delay as usize)
                            .saturating_sub(compensation.delays.valid_stamp_len())
                            .min(count);
                        if missing > 0 {
                            generator[..missing].fill([0.0; 2]);
                        }
                    }
                    if let Some(edge) = generator_merge_edge {
                        if !has_generator {
                            generator.fill([0.0; 2]);
                        }
                        compensation
                            .edge_block(edge, generator)
                            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                        for i in 0..count {
                            audio[i][0] += generator[i][0];
                            audio[i][1] += generator[i][1];
                        }
                    } else if has_generator {
                        for i in 0..count {
                            audio[i][0] += generator[i][0];
                            audio[i][1] += generator[i][1];
                        }
                    }
                    track.apply_instrument_output_gain(audio);
                    if self.telemetry.device_metering {
                        track.instrument_meter.observe_output(audio);
                    }
                    for stage in slot..device_count {
                        let node = compensation.graph.tracks[index].devices[stage];
                        compensation
                            .process_effect_stage_block(
                                node,
                                stage,
                                &mut self.device_chains[index],
                                audio,
                                &mut stage_window,
                                crate::native_parameter_input::StageIo {
                                    input: native_parameter_input::active_processing_mut(
                                        &mut self.native_input.native_parameter_state,
                                        &mut self.native_input.live_native_input,
                                    ),
                                    external,
                                    foreign: stage_foreign,
                                    key: None,
                                    observer,
                                },
                            )
                            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                    }
                    Ok(())
                })();
                if let Some(state) = pm {
                    self.aux_routers.processor_midi_router = Some(state);
                }
                if let Some(err) = routing_error {
                    return Err(SessionPlaybackError::ProcessorMidiRouting(err));
                }
                stage_res?;
            }

            self.finish_compensated_track_block(
                index,
                ctx,
                scratch,
                in_place_resident,
                capture,
                return_written_mask,
            )
        })();
        self.telemetry.render_work.finish(work_start);
        inline_res
    }
}
