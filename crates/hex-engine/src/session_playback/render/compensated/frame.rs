//! Scalar per-frame compensated track, Return, and Main routing renderer
//! (used during startup pre-roll and for sources requiring frame-by-frame routing).
use super::*;
mod post_source;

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
        let ForeignRenderStage {
            foreign,
            external,
            daw,
        } = stage;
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
        let mut detached_pre = if detached_sends.is_some()
            && self
                .revision
                .arrangement()
                .return_buses()
                .iter()
                .any(|b| b.pre_fader)
        {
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
                    routed_pre: detached_pre.as_mut().map(|p| p.as_mut_slice()),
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
                    let (mixed, key, pre_fader) = if let Some(batch) = resident_source
                        .filter(|batch| batch.passthrough[index] != ResidentRoute::Scalar)
                    {
                        let route = batch.passthrough[index];
                        let frame = resident_return_track_taps(
                            track,
                            self.scratch.resident_sources[index][batch.index],
                            route,
                            self.telemetry.device_metering,
                        );
                        let pre_fader =
                            self.scratch.track_faders[index].pre_fader(track.mix(), frame);
                        let mixed = if route == ResidentRoute::Unity {
                            frame
                        } else {
                            // The current stamp was just pushed. Admission proves
                            // zero fader arrival, no gain automation and no group
                            // mute, so its mix is exactly the static track mix.
                            track
                                .mix()
                                .with_channel_gain(self.scratch.track_faders[index].next())
                                .apply_frame(frame)
                        };
                        (mixed, mixed, pre_fader)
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
                                    &pm.delivered_tokens[..pm.delivered.len()],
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
                                        )
                                        .with_overdub(overdub(recorded_source(
                                            capture.as_deref(),
                                            &route,
                                        ))),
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
                                        self.aux_routers.browser_audition.window.as_ref(),
                                    ),
                                )?;
                                quantized_jump::apply_or_record_track_source(
                                    &mut self.scratch.routes[index],
                                    self.device_transitions.jump_crossfade,
                                    performance_frame,
                                    &mut audio,
                                );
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
                                        )
                                        .with_overdub(overdub(recorded_source(
                                            capture.as_deref(),
                                            &route,
                                        ))),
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
                                        )
                                        .with_overdub(overdub(recorded_source(
                                            capture.as_deref(),
                                            &route,
                                        ))),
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
                                        daw,
                                    },
                                    index,
                                    &mut generator,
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
                                self.source_effects.stage_effect_notes(
                                    index,
                                    &mut self.device_chains[index],
                                    &self.analytic_state.mutable_events,
                                    generator.len(),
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
                                self.source_effects.stage_effect_notes(
                                    index,
                                    &mut self.device_chains[index],
                                    &self.analytic_state.mutable_events,
                                    generator.len(),
                                )?;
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
                        self.finish_compensated_track_mix(
                            audio,
                            generator,
                            post_source::TrackPostSourceContext {
                                take: recorded_source(capture.as_deref(), &route)
                                    .filter(|_| self.clocks.playing),
                                daw,
                                index,
                                route,
                                is_pm_dest,
                                is_pm_source,
                                performance_frame,
                                arrangement_frame,
                                loop_pass,
                                frame_offset,
                                timing: &timing,
                                live_audio,
                                external,
                                foreign,
                                observer,
                            },
                        )?
                    };
                    let mut pre_fader = pre_fader;
                    if let Some(plane) = &detached_pre {
                        pre_fader[0] += plane[index][0];
                        pre_fader[1] += plane[index][1];
                    }
                    self.route_compensated_track_output(post_source::TrackOutputRouting {
                        performance_frame,
                        daw,
                        owner,
                        index,
                        route,
                        mixed,
                        key,
                        pre_fader,
                        detached: detached.as_ref(),
                        detached_sends: detached_sends.as_ref(),
                        batched_sends,
                        return_offset,
                        frame_offset,
                        capture,
                    })?;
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
                    } else if let Some(daw) = daw.filter(|d| d.affects_return(bus.id)) {
                        let gain = daw.return_gain_at(bus.id, 0).unwrap_or(bus.gain);
                        let pan = daw.return_pan_at(bus.id, 0).unwrap_or(0.0);
                        crate::daw_modulation::apply_gain_and_pan(frame, gain, pan)
                    } else {
                        [frame[0] * bus.gain, frame[1] * bus.gain]
                    };
                    for feed_index in 0..compensation.graph.returns[index].audio_feeds.len() {
                        let feed = &compensation.graph.returns[index].audio_feeds[feed_index];
                        let (target, gain, edge) = (feed.target, feed.gain, feed.edge);
                        let sent = compensation
                            .edge(edge, [frame[0] * gain, frame[1] * gain])
                            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                        if muted_input(
                            &revision.arrangement().tracks()[target],
                            &self.scratch.routes[target],
                            capture.as_deref(),
                            performance_frame,
                            compensation.track_input_delay(target),
                            1,
                        )
                        .is_empty()
                        {
                            compensation.inputs[target][0] += sent[0];
                            compensation.inputs[target][1] += sent[1];
                        }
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
