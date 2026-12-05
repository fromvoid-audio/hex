//! Scalar per-frame compensated track, Return, and Main routing renderer
//! (used during startup pre-roll and for sources requiring frame-by-frame routing).
use super::*;

pub(in super::super) struct CompensatedFrameCall<'a, 'obs, 'obs_in, 'cap, P: MediaPages + ?Sized> {
    pub(in super::super) revision: &'a PreparedRevision,
    pub(in super::super) timing: RouteChunkTiming,
    pub(in super::super) pages: Option<&'a mut P>,
    pub(in super::super) observer: &'a mut Option<&'obs mut crate::NodeSignalObserver<'obs_in>>,
    pub(in super::super) capture: &'a mut Option<&'cap mut dyn CaptureSink>,
    pub(in super::super) sources: Option<crate::native_device_resources::SamplerSourcesRef<'a>>,
    pub(in super::super) resident_source: Option<BatchedSources<'a>>,
    pub(in super::super) live_audio: Option<LiveTrackAudio<'a>>,
}

impl SessionPlayback {
    pub(in super::super) fn render_compensated_route_frame<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        call: CompensatedFrameCall<'_, '_, '_, '_, P>,
        stage: ForeignRenderStage<'_>,
    ) -> Result<(), SessionPlaybackError> {
        let CompensatedFrameCall {
            revision,
            timing:
                RouteChunkTiming {
                    performance_frame,
                    arrangement_frame,
                    arrangement_loop_pass: loop_pass,
                    frame_offset,
                },
            mut pages,
            observer,
            capture,
            sources,
            resident_source,
            live_audio,
        } = call;
        let ForeignRenderStage { foreign, external } = stage;
        let loop_fade = self
            .active_loop_region_at(arrangement_frame)
            .and_then(|region| {
                crate::loop_seam::LoopEndFade::new(
                    region,
                    self.revision.arrangement().sample_rate(),
                )
            });
        if output.len() != 1 {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        if let Some(stamp) =
            resident_source.and_then(|batch| batch.stamps?.get(batch.index).copied().flatten())
        {
            self.push_stamp(stamp)?;
        } else {
            self.push_compensated_stamp(performance_frame, arrangement_frame, loop_pass)?;
        }
        let grouped = self
            .compensation
            .as_ref()
            .is_some_and(|runtime| runtime.graph.has_group_outputs());
        let mut detached = if grouped {
            Some([[0.0; 2]; MAX_TRACKS])
        } else {
            None
        };
        let mut detached_sends = if grouped && self.tails.has_route_sends {
            Some([[0.0; 2]; MAX_TRACKS])
        } else {
            None
        };
        if let Some(detached) = detached.as_mut() {
            self.render_detached_tails(
                performance_frame,
                output,
                frame_offset,
                capture,
                DetachedTailRouting {
                    routed: Some(detached),
                    routed_sends: detached_sends.as_mut().map(|sends| sends.as_mut_slice()),
                },
                foreign,
            )?;
        }
        let region = self.active_loop_region();
        let timing = timing_view_for(
            revision.session(),
            self.periodic_tempo(),
            self.clocks.anchor,
        );
        let batched_sends = resident_source.is_some_and(|batch| batch.batched_sends);
        let return_offset = resident_source
            .filter(|batch| batch.batched_sends)
            .map_or(0, |batch| batch.index);
        if !batched_sends {
            for scratch in &mut self.scratch.returns {
                scratch[0] = [0.0; 2];
            }
        }
        let compensation = self
            .compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let batched_main = resident_source.and_then(|batch| batch.main);
        if batched_main.is_none() {
            compensation.inputs.fill([0.0; 2]);
            compensation.main.fill([0.0; 2]);
        }
        if let Some(mo) = self.aux_routers.multi_output_router.as_deref_mut() {
            mo.begin_chunk();
        }
        let use_pm_order = self.aux_routers.processor_midi_router.is_some();
        let owner_count = if batched_main.is_none() || batched_sends {
            if use_pm_order {
                self.aux_routers
                    .processor_midi_router
                    .as_deref()
                    .map_or(0, |pm| pm.owner_order.len())
            } else {
                compensation.graph.owner_order.len()
            }
        } else {
            0
        };
        for order in 0..owner_count {
            let owner = if use_pm_order {
                self.aux_routers
                    .processor_midi_router
                    .as_deref()
                    .and_then(|pm| pm.owner_order.get(order).copied())
                    .ok_or(SessionPlaybackError::DeviceRuntime)?
            } else {
                self.compensation
                    .as_ref()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?
                    .graph
                    .owner_order[order]
            };
            match owner {
                crate::signal_graph::Owner::Track(index) => {
                    let track = &self.revision.arrangement().tracks()[index];
                    if let Some(batch) = resident_source.filter(|batch| batch.main.is_some()) {
                        if self.telemetry.device_metering {
                            let work_start = self.telemetry.render_work.track(index);
                            resident_return_track_taps(
                                track,
                                self.scratch.resident_sources[index][batch.index],
                                batch.passthrough[index],
                                true,
                            );
                            self.telemetry.render_work.finish(work_start);
                        }
                        continue;
                    }
                    let route = self.scratch.routes[index];
                    // The aligned owner was already timed with its batch.
                    if let Some(batch) = resident_source.filter(|batch| batch.aligned[index]) {
                        let main = self.scratch.resident_sources[index][batch.index];
                        self.compensation
                            .as_mut()
                            .ok_or(SessionPlaybackError::DeviceRuntime)?
                            .main[index] = main;
                        if let Some(capture) = capture.as_mut() {
                            capture.add_prepared_frame(
                                owner,
                                OutputCaptureId::Track(route.id),
                                frame_offset,
                                main,
                            )?;
                        }
                        continue;
                    }
                    let work_start = self.telemetry.render_work.track(index);
                    let mixed = if let Some(batch) = resident_source
                        .filter(|batch| batch.passthrough[index] != ResidentRoute::Scalar)
                    {
                        let route = batch.passthrough[index];
                        let frame = resident_return_track_taps(
                            track,
                            self.scratch.resident_sources[index][batch.index],
                            route,
                            self.telemetry.device_metering,
                        );
                        if route == ResidentRoute::Unity {
                            frame
                        } else {
                            // The current stamp was just pushed. Admission proves
                            // zero fader arrival, no gain automation and no group
                            // mute, so its mix is exactly the static track mix.
                            track
                                .mix()
                                .with_channel_gain(self.scratch.track_faders[index].next())
                                .apply_frame(frame)
                        }
                    } else {
                        let mut audio = [[0.0; 2]];
                        let mut generator = [[0.0; 2]];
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
                        if is_pm_dest
                            && let Some(pm) = self.aux_routers.processor_midi_router.as_deref_mut()
                        {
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
                                    frame_offset,
                                    1,
                                )?;
                            }
                        }
                        if self.clocks.playing {
                            let instrument_index = resident_source
                                .filter(|batch| batch.instrument[index])
                                .map(|batch| batch.index);
                            if instrument_index.is_some() {
                                // This route has no audio source; its scratch window
                                // holds the instrument side of the ordered graph.
                            } else if let Some(sample_index) = resident_source
                                .filter(|batch| batch.audio.get(index).copied().unwrap_or(false))
                                .map(|batch| batch.index)
                            {
                                audio[0] = *self
                                    .scratch
                                    .resident_sources
                                    .get(index)
                                    .and_then(|samples| samples.get(sample_index))
                                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                            } else {
                                render_route_source_chunk(
                                    RouteSourceContext {
                                        revision: &self.revision,
                                        midi: crate::session_inventory::EffectiveSessionMidi::new(
                                            self.revision.session(),
                                            self.midi_admission.as_ref(),
                                        ),
                                        route,
                                        historical_floor: self.historical_floor_for(index),
                                        interactive_onset_floor: (loop_pass == 0)
                                            .then_some(self.clocks.interactive_onset_floor)
                                            .flatten(),
                                        suppressions: &self.scratch.suppressions,
                                        continuations: &self.analytic_state.analytic_continuations,
                                        index,
                                        // Retained Main history can keep this path active
                                        // after the current graph returns to a fused mix.
                                        // The content-origin fader below owns that mix.
                                        raw: true,
                                        loop_fade,
                                        timing: &timing,
                                        table: self.revision.session().sine_table(),
                                    },
                                    &mut self.spans,
                                    performance_frame,
                                    arrangement_frame,
                                    &mut audio,
                                    pages.as_deref_mut(),
                                    SourceStage::audio(
                                        self.aux_routers.browser_audition.voices.for_track(&route),
                                    ),
                                )?;
                            }
                            // An ordinary arrangement audio track without a MIDI
                            // source cannot contribute instrument samples. Shared
                            // sources and session routes must still use the normal
                            // scheduler, even when this track has no local instrument.
                            if let Some(sample_index) = instrument_index {
                                generator[0] = *self
                                    .scratch
                                    .resident_sources
                                    .get(index)
                                    .and_then(|samples| samples.get(sample_index))
                                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                            } else if track.instrument.is_some()
                                || track.midi_source_index.is_some()
                                || self.revision.source_routing().is_shared(index)
                                || !matches!(route.owner, RouteOwner::Arrangement)
                            {
                                render_source_instrument_chunk(
                                    RouteSourceContext {
                                        revision: &self.revision,
                                        midi: crate::session_inventory::EffectiveSessionMidi::new(
                                            self.revision.session(),
                                            self.midi_admission.as_ref(),
                                        ),
                                        route: effective_midi_route(
                                            &self.revision,
                                            &self.scratch.routes,
                                            index,
                                        )?,
                                        historical_floor: self.historical_floor_for(index),
                                        interactive_onset_floor: (loop_pass == 0)
                                            .then_some(self.clocks.interactive_onset_floor)
                                            .flatten(),
                                        suppressions: &self.scratch.suppressions,
                                        continuations: &self.analytic_state.analytic_continuations,
                                        index,
                                        raw: true,
                                        loop_fade: None,
                                        timing: &timing,
                                        table: self.revision.session().sine_table(),
                                    },
                                    shared_source::SharedSourceRoutes {
                                        routes: &self.scratch.routes,
                                        historical_floor: self.clocks.historical_floor,
                                        route_floors: &self.clocks.route_historical_floors,
                                    },
                                    &mut self.spans,
                                    performance_frame,
                                    arrangement_frame,
                                    &mut generator,
                                )?;
                            }
                            if self.source_input_receiver() == Some(index) {
                                let authored = self.authored_source_voices(index)?;
                                source_live::render_source_live_input(
                                    source_live::SourceLiveInput {
                                        revision: &self.revision,
                                        keyboard: self
                                            .live_input
                                            .computer_keyboard
                                            .as_mut()
                                            .map(Box::as_mut),
                                        source: self.mutable_instruments[index].as_mut(),
                                        onsets: &mut self.analytic_state.mutable_onsets,
                                        events: &mut self.analytic_state.mutable_events,
                                        authored,
                                        performance: performance_frame,
                                        timing: &timing,
                                        playing: true,
                                        parameter_values: None,
                                        pending: None,
                                    },
                                    &mut generator,
                                )?;
                            }
                            if instrument_index.is_none()
                                && self
                                    .mutable_instruments
                                    .get(index)
                                    .and_then(Option::as_ref)
                                    .is_some()
                            {
                                render_mutable_instrument_chunk(
                                    MutableInstrumentChunkContext {
                                        revision: &self.revision,
                                        midi: crate::session_inventory::EffectiveSessionMidi::new(
                                            self.revision.session(),
                                            self.midi_admission.as_ref(),
                                        ),
                                        sources,
                                        routes: &self.scratch.routes,
                                        runtimes: &mut self.mutable_instruments,
                                        onsets: &mut self.analytic_state.mutable_onsets,
                                        suppressions: &self.scratch.suppressions,
                                        events: &mut self.analytic_state.mutable_events,
                                        spans: &mut self.spans,
                                        performance_frame,
                                        arrangement_frame,
                                        arrangement_loop_pass: loop_pass,
                                        transient: None,
                                        chase_at_start: self.clocks.interactive_start_frame
                                            == Some(performance_frame),
                                        interactive_onset_floor: (loop_pass == 0)
                                            .then_some(self.clocks.interactive_onset_floor)
                                            .flatten(),
                                        pending_shared_chase: self.route_state.pending_shared_chase,
                                        loop_region: if self
                                            .handoff_policy
                                            .linear_arrangement_export
                                        {
                                            None
                                        } else {
                                            region.filter(|region| region.enabled())
                                        },
                                        timing: &timing,
                                    },
                                    index,
                                    &mut generator,
                                    native_parameter_input::active_processing_mut(
                                        &mut self.native_input.native_parameter_state,
                                        &mut self.native_input.live_native_input,
                                    ),
                                )?;
                            }
                        }
                        for release in &self.scratch.releases {
                            if release.location.track_index() == index
                                && release.location.tail_group().is_none()
                            {
                                render_release_raw(
                                    release,
                                    self.revision.arrangement().shared_contexts(),
                                    &self.analytic_state.retained_contexts,
                                    &self.analytic_state.analytic_continuations,
                                    performance_frame,
                                    self.clocks.playing,
                                    &mut generator,
                                )?;
                            }
                        }
                        if !self.clocks.playing {
                            if self.source_input_receiver() == Some(index) {
                                let parameter_context =
                                    instrument_automation::SourceAutomation::new(
                                        &self.revision,
                                        index,
                                        instrument_automation::Origin {
                                            arrangement: Some(arrangement_frame),
                                            performance: performance_frame,
                                            pass: loop_pass,
                                            running: false,
                                        },
                                        generator.len(),
                                    )?;
                                let parameter_block = parameter_context.block();
                                source_live::render_source_live_input(
                                    source_live::SourceLiveInput {
                                        revision: &self.revision,
                                        keyboard: self
                                            .live_input
                                            .computer_keyboard
                                            .as_mut()
                                            .map(Box::as_mut),
                                        source: self.mutable_instruments[index].as_mut(),
                                        onsets: &mut self.analytic_state.mutable_onsets,
                                        events: &mut self.analytic_state.mutable_events,
                                        authored: 0,
                                        performance: performance_frame,
                                        timing: &timing,
                                        playing: false,
                                        parameter_values: parameter_block.as_ref().map(|values| {
                                            values as &dyn hex_lattice::NativeParameterAutomation
                                        }),
                                        pending: None,
                                    },
                                    &mut generator,
                                )?;
                            } else if let Some(runtime) = self.mutable_instruments[index]
                                .as_mut()
                                .filter(|runtime| runtime.is_source_owner())
                            {
                                self.analytic_state.mutable_onsets.clear();
                                let source_clock = runtime
                                    .source_monitor_clock(
                                        timing
                                            .frame_to_beat(self.clocks.performance_frame)
                                            .map_err(|_| SessionPlaybackError::TempoConversion)?
                                            .raw(),
                                        timing
                                            .tempo_micro_bpm_at_frame(self.clocks.performance_frame)
                                            .ok_or(SessionPlaybackError::TempoConversion)?,
                                        timing.sample_rate(),
                                    )
                                    .map_err(|error| error.render_error())?;
                                let parameter_context =
                                    instrument_automation::SourceAutomation::new(
                                        &self.revision,
                                        index,
                                        instrument_automation::Origin {
                                            arrangement: Some(arrangement_frame),
                                            performance: performance_frame,
                                            pass: loop_pass,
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
                                        performance_frame,
                                        &mut generator,
                                        &mut self.analytic_state.mutable_onsets,
                                        &mut self.analytic_state.mutable_events,
                                        crate::mutable_instrument::SegmentHostInputs {
                                            clock: Some(&source_clock),
                                            arrangement_clock: parameter_context.arrangement_clock(),
                                            automation: parameter_block
                                                .as_ref()
                                                .filter(|values| {
                                                    !hex_lattice::NativeParameterAutomation::parameter_ids(
                                                        *values,
                                                    )
                                                    .is_empty()
                                                })
                                                .map(|values| {
                                                    values
                                                        as &dyn hex_lattice::NativeParameterAutomation
                                                }),
                                            instrument_bypass,
                                            ..Default::default()
                                        },
                                        None,
                                    )
                                    .map_err(|error| error.render_error())?;
                            }
                        }
                        if let Some(keyboard) =
                            self.live_input
                                .computer_keyboard
                                .as_mut()
                                .filter(|keyboard| {
                                    !keyboard.is_source_input() && keyboard.track() == route.id
                                })
                        {
                            let clock = keyboard
                                .musical_clock(&timing, performance_frame, self.clocks.playing)
                                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                            keyboard
                                .render(&mut generator, Some(&clock))
                                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                        }
                        for keyboard in self
                            .live_input
                            .current_sampler_keyboards
                            .iter_mut()
                            .filter(|keyboard| keyboard.track() == route.id)
                        {
                            let source = sources.ok_or(SessionPlaybackError::DeviceRuntime)?;
                            let resources = source
                                .resources(keyboard.track())
                                .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
                            keyboard
                                .render_with_resources(&mut generator, None, &resources)
                                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                        }
                        let compensation = self
                            .compensation
                            .as_mut()
                            .ok_or(SessionPlaybackError::DeviceRuntime)?;
                        if track.foreign_instrument.is_some() {
                            let stamp0 = compensation.delays.stamp_at_delay(0);
                            let clock = crate::signal_graph::OriginClock(stamp0.as_ref());
                            let mut wet = [[0.0; 2]];
                            let mut pm = (is_pm_dest || is_pm_source)
                                .then(|| self.aux_routers.processor_midi_router.take())
                                .flatten();
                            let is_mo_source = self
                                .aux_routers
                                .multi_output_router
                                .as_deref()
                                .is_some_and(|mo| mo.is_source_track(index));
                            let mut mo = is_mo_source
                                .then(|| self.aux_routers.multi_output_router.take())
                                .flatten();
                            let mut routing_error = None;
                            let block_frames = frame_offset.saturating_add(1);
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
                                    delivered.as_slice()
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
                                        local_offset: 0,
                                        chunk_len: 1,
                                    };
                                    &mut multi_out
                                } else {
                                    base_foreign
                                };
                            let frame_res = self.foreign_arrangement.render_frame(
                                index,
                                track,
                                foreign_arrangement::FrameContext {
                                    performance: performance_frame,
                                    arrangement: arrangement_frame,
                                    loop_pass,
                                    playing: self.clocks.playing,
                                    chase: self.clocks.interactive_start_frame
                                        == Some(performance_frame),
                                    interactive_onset_floor: (loop_pass == 0)
                                        .then_some(self.clocks.interactive_onset_floor)
                                        .flatten(),
                                },
                                foreign_arrangement::SessionRoute {
                                    route: effective_midi_route(
                                        &self.revision,
                                        &self.scratch.routes,
                                        index,
                                    )?,
                                    midi: crate::session_inventory::EffectiveSessionMidi::new(
                                        self.revision.session(),
                                        self.midi_admission.as_ref(),
                                    ),
                                    timing: &timing,
                                    spans: &mut self.spans,
                                },
                                foreign_arrangement::FrameRenderIo {
                                    offset: frame_offset,
                                    output: &mut wet,
                                    onsets: &mut self.analytic_state.mutable_onsets,
                                    routed_notes: routed,
                                    foreign: frame_foreign,
                                    clock: &clock,
                                },
                            );
                            if let Some(state) = mo {
                                self.aux_routers.multi_output_router = Some(state);
                            }
                            if let Some(state) = pm {
                                self.aux_routers.processor_midi_router = Some(state);
                            }
                            if let Some(err) = routing_error {
                                return Err(SessionPlaybackError::ProcessorMidiRouting(err));
                            }
                            frame_res?;
                            generator[0][0] += wet[0][0];
                            generator[0][1] += wet[0][1];
                        }
                        if self.source_effects.has_chain(index) {
                            let stamp0 = compensation.delays.stamp_at_delay(0);
                            let clock = crate::signal_graph::OriginClock(stamp0.as_ref());
                            self.source_effects
                                .process_with_live_input(
                                    index,
                                    &mut generator,
                                    &clock,
                                    frame_offset,
                                    native_parameter_input::active_processing_mut(
                                        &mut self.native_input.native_parameter_state,
                                        &mut self.native_input.live_native_input,
                                    ),
                                )
                                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                        }
                        if let Some(input) = live_audio.filter(|input| {
                            input.track == route.id
                                && Self::track_monitors_live_audio_for(
                                    track,
                                    route.owner,
                                    arrangement_frame,
                                    self.clocks.playing,
                                )
                        }) {
                            let source = input.frames[frame_offset];
                            audio[0][0] += source[0];
                            audio[0][1] += source[1];
                        }
                        let mut pm = is_pm_source
                            .then(|| self.aux_routers.processor_midi_router.take())
                            .flatten();
                        let mut routing_error = None;
                        let block_frames = frame_offset.saturating_add(1);
                        let processed_res = {
                            let mut collecting;
                            let track_foreign: &mut dyn hex_lattice::foreign::ForeignProcessors =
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
                            compensation
                                .process_track_with_foreign(
                                    index,
                                    track,
                                    &mut self.device_chains[index],
                                    crate::signal_graph::TrackFrameInput {
                                        audio: audio[0],
                                        generator: generator[0],
                                        offset: frame_offset,
                                        metered: self.telemetry.device_metering,
                                    },
                                    crate::native_parameter_input::StageIo {
                                        input: native_parameter_input::active_processing_mut(
                                            &mut self.native_input.native_parameter_state,
                                            &mut self.native_input.live_native_input,
                                        ),
                                        external,
                                        foreign: track_foreign,
                                        key: None,
                                        observer,
                                    },
                                )
                                .map_err(|error| SessionPlaybackError::Arrangement(error.0))
                        };
                        if let Some(state) = pm {
                            self.aux_routers.processor_midi_router = Some(state);
                        }
                        if let Some(err) = routing_error {
                            return Err(SessionPlaybackError::ProcessorMidiRouting(err));
                        }
                        let processed = processed_res?;
                        let recording_track =
                            self.revision.gain_recording_track() == Some(route.id);
                        let mixer_recording_track =
                            self.scratch.mixer_recording.affects_track(route.id);
                        let override_gain = self
                            .capture_gain
                            .gain_recording_override
                            .filter(|_| recording_track);
                        let sample_rate = self.revision.arrangement().sample_rate();
                        let live_gain = if recording_track {
                            compensation.fader_content_frame(index).and_then(|frame| {
                                self.scratch.live_gain.next(
                                    track,
                                    frame,
                                    override_gain,
                                    sample_rate,
                                )
                            })
                        } else {
                            None
                        };
                        let live_mixer = if mixer_recording_track {
                            compensation.fader_content_frame(index).map_or_else(
                                Default::default,
                                |frame| {
                                    self.scratch.mixer_recording.next_mix_for_track(
                                        track,
                                        frame,
                                        sample_rate,
                                    )
                                },
                            )
                        } else {
                            Default::default()
                        };
                        let mix = if live_mixer.has_mix_override() {
                            compensation.fader_mix_override(
                                track,
                                index,
                                live_mixer.gain,
                                live_mixer.balance,
                            )
                        } else {
                            compensation.fader_mix(track, index, live_gain)
                        };
                        if let Some(mix) = mix {
                            let fader = &mut self.scratch.track_faders[index];
                            let mix = if live_gain.is_some() || live_mixer.has_mix_override() {
                                fader.follow(mix.channel_gain());
                                mix
                            } else if track.has_gain_automation() || override_gain.is_some() {
                                mix.with_channel_gain(fader.next_automated(mix.channel_gain()))
                            } else {
                                mix.with_channel_gain(fader.next())
                            };
                            mix.apply_frame(processed)
                        } else {
                            [0.0; 2]
                        }
                    };
                    let compensation = self
                        .compensation
                        .as_mut()
                        .ok_or(SessionPlaybackError::DeviceRuntime)?;
                    // Only tails with an identical-graph handoff proof may
                    // re-enter current authored sends and feeds.
                    let routed = if let Some(detached) = detached.as_ref() {
                        [mixed[0] + detached[index][0], mixed[1] + detached[index][1]]
                    } else {
                        mixed
                    };
                    let send_mixed = if let Some(detached_sends) = detached_sends.as_ref() {
                        [
                            mixed[0] + detached_sends[index][0],
                            mixed[1] + detached_sends[index][1],
                        ]
                    } else {
                        mixed
                    };
                    let main = compensation
                        .route_track_output(index, routed)
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                    if let crate::signal_graph::TrackOutput::Return { target, .. } =
                        compensation.graph.tracks[index].output
                    {
                        self.scratch.returns[target][return_offset][0] += main[0];
                        self.scratch.returns[target][return_offset][1] += main[1];
                    }
                    if let Some(capture) = capture.as_mut() {
                        capture.add_prepared_frame(
                            owner,
                            OutputCaptureId::Track(route.id),
                            frame_offset,
                            main,
                        )?;
                    }
                    for feed_index in 0..compensation.graph.tracks[index].audio_feeds.len() {
                        let feed = &compensation.graph.tracks[index].audio_feeds[feed_index];
                        let (target, gain, edge) = (feed.target, feed.gain, feed.edge);
                        let sent = compensation
                            .edge(edge, [send_mixed[0] * gain, send_mixed[1] * gain])
                            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                        compensation.inputs[target][0] += sent[0];
                        compensation.inputs[target][1] += sent[1];
                    }
                    if !batched_sends {
                        let send_frame = compensation.fader_content_frame(index);
                        let compiled_track = &self.revision.arrangement().tracks()[index];
                        let return_buses = self.revision.arrangement().return_buses();
                        let sample_rate = self.revision.arrangement().sample_rate();
                        for send_index in 0..compensation.graph.tracks[index].sends.len() {
                            let send = &compensation.graph.tracks[index].sends[send_index];
                            let live_send_active = self.scratch.mixer_recording.affects_send(
                                route.id,
                                send_index,
                                return_buses,
                                compiled_track,
                            );
                            let gain = if let Some(frame) = send_frame
                                && live_send_active
                            {
                                self.scratch
                                    .mixer_recording
                                    .next_send_for_track(
                                        compiled_track,
                                        return_buses,
                                        send_index,
                                        frame,
                                        sample_rate,
                                    )
                                    .unwrap_or_else(|| {
                                        compiled_track.send_gain_at(send_index, frame)
                                    })
                            } else if let Some(frame) = send_frame
                                && compiled_track.has_send_automation()
                            {
                                compiled_track.send_gain_at(send_index, frame)
                            } else {
                                send.gain
                            };
                            let (target, edge) = (send.target, send.edge);
                            let sent = compensation
                                .edge(edge, [send_mixed[0] * gain, send_mixed[1] * gain])
                                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                            self.scratch.returns[target][return_offset][0] += sent[0];
                            self.scratch.returns[target][return_offset][1] += sent[1];
                        }
                        if let Some(target) = self.scratch.mixer_recording.extra_return_send_index(
                            route.id,
                            return_buses,
                            compiled_track,
                        ) {
                            let gain = self.scratch.mixer_recording.next_extra_send(sample_rate);
                            self.scratch.returns[target][return_offset][0] += send_mixed[0] * gain;
                            self.scratch.returns[target][return_offset][1] += send_mixed[1] * gain;
                        }
                    }
                    self.telemetry.render_work.finish(work_start);
                }
                crate::signal_graph::Owner::Return(index) => {
                    let work_start = self.telemetry.render_work.return_bus(index);
                    let compensation = self
                        .compensation
                        .as_mut()
                        .ok_or(SessionPlaybackError::DeviceRuntime)?;

                    let bus = &self.revision.arrangement().return_buses()[index];
                    let mut frame = self.scratch.returns[index][return_offset];
                    compensation
                        .effects_with_foreign(
                            crate::signal_graph::Owner::Return(index),
                            0..compensation.graph.returns[index].devices.len(),
                            &mut self.return_chains[index],
                            &mut frame,
                            frame_offset,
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
                    if let Some(matrix) = bus.matrix {
                        frame = matrix.apply(frame);
                    }
                    if let Some(fade) = self
                        .scratch
                        .return_fade
                        .as_mut()
                        .filter(|fade| fade.id == bus.id)
                    {
                        let gain = fade.fader.next();
                        frame[0] *= gain[0];
                        frame[1] *= gain[1];
                    }
                    frame = if bus.muted {
                        [0.0; 2]
                    } else {
                        [frame[0] * bus.gain, frame[1] * bus.gain]
                    };
                    for feed_index in 0..compensation.graph.returns[index].audio_feeds.len() {
                        let feed = &compensation.graph.returns[index].audio_feeds[feed_index];
                        let (target, gain, edge) = (feed.target, feed.gain, feed.edge);
                        let sent = compensation
                            .edge(edge, [frame[0] * gain, frame[1] * gain])
                            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                        compensation.inputs[target][0] += sent[0];
                        compensation.inputs[target][1] += sent[1];
                    }
                    for feed_index in 0..compensation.graph.returns[index].feeds.len() {
                        let feed = &compensation.graph.returns[index].feeds[feed_index];
                        let (target, gain, edge) = (feed.target, feed.gain, feed.edge);
                        let sent = compensation
                            .edge(edge, [frame[0] * gain, frame[1] * gain])
                            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                        self.scratch.returns[target][return_offset][0] += sent[0];
                        self.scratch.returns[target][return_offset][1] += sent[1];
                    }
                    let main = compensation
                        .edge(compensation.graph.returns[index].main, frame)
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                    self.scratch.returns[index][return_offset] = main;
                    if let Some(capture) = capture.as_mut() {
                        capture.add_prepared_frame(
                            owner,
                            OutputCaptureId::Return(bus.id),
                            frame_offset,
                            main,
                        )?;
                    }
                    self.telemetry.render_work.finish(work_start);
                }
            }
        }
        if let Some(main) = batched_main {
            output[0] = main;
        } else {
            for main in &self
                .compensation
                .as_ref()
                .ok_or(SessionPlaybackError::DeviceRuntime)?
                .main
            {
                output[0][0] += main[0];
                output[0][1] += main[1];
            }
        }
        for scratch in &self.scratch.returns {
            output[0][0] += scratch[return_offset][0];
            output[0][1] += scratch[return_offset][1];
        }
        self.flush_multi_output_routes(1, frame_offset, output, capture, true)?;
        // Grouped tails were routed through their track output above. Flat tails
        // enter Main directly after the handoff has proved their alignment.
        if !grouped {
            self.render_detached_tails(
                performance_frame,
                output,
                frame_offset,
                capture,
                DetachedTailRouting::UNROUTED,
                foreign,
            )?;
        }
        if self.clocks.playing {
            self.return_effect_tails
                .render_chunk(output, frame_offset, capture, foreign)?;
        }
        Ok(())
    }
}
