//! Buffered ordered and unordered per-track route-chunk rendering.

use super::*;

impl SessionPlayback {
    pub(super) fn render_ordered_track_buffer<P: MediaPages + ?Sized>(
        &mut self,
        ctx: &InlineTrackContext<'_>,
        target: OrderedTrackTarget<'_>,
        render_output: &mut [Frame],
        io: &mut InlineTrackIo<'_, '_, '_, '_, '_, P>,
    ) -> Result<(), SessionPlaybackError> {
        let OrderedTrackTarget {
            index,
            track,
            midi_route,
            audition,
            flags,
            release_range,
        } = target;
        let RouteChunkTiming {
            performance_frame,
            arrangement_frame,
            arrangement_loop_pass,
            frame_offset,
        } = ctx.chunk_timing;
        let raw = flags.has_source_effects
            || flags.live_target
            || flags.shared_source
            || flags.smoothing
            || flags.mixer_recording_track;

        render_route_source_chunk(
            RouteSourceContext {
                revision: &self.revision,
                midi: crate::session_inventory::EffectiveSessionMidi::new(
                    self.revision.session(),
                    self.midi_admission.as_ref(),
                ),
                route: self.scratch.routes[index],
                historical_floor: self.historical_floor_for(index),
                interactive_onset_floor: (arrangement_loop_pass == 0)
                    .then_some(self.clocks.interactive_onset_floor)
                    .flatten(),
                suppressions: &self.scratch.suppressions,
                continuations: &self.analytic_state.analytic_continuations,
                index,
                raw,
                loop_fade: ctx.loop_fade,
                timing: ctx.timing,
                table: ctx.table,
            },
            &mut self.spans,
            performance_frame,
            arrangement_frame,
            render_output,
            io.pages.as_deref_mut(),
            SourceStage::audio(audition, self.aux_routers.browser_audition.window.as_ref()),
        )?;
        quantized_jump::apply_or_record_track_source(
            &mut self.scratch.routes[index],
            self.device_transitions.jump_crossfade,
            performance_frame,
            render_output,
        );
        let take = recorded_source(io.capture.as_deref(), &self.scratch.routes[index]);
        if let Some(source) = take.filter(|source| !source.is_instrument()) {
            source.render(performance_frame, render_output, ctx.timing);
        }
        if let Some(input) = ctx
            .live_audio
            .filter(|input| input.track == self.scratch.routes[index].id)
        {
            let frame_count = render_output.len();
            for (i, (frame, source)) in render_output
                .iter_mut()
                .zip(&input.frames[frame_offset..frame_offset + frame_count])
                .enumerate()
            {
                if self.track_monitors_live_audio(index, arrangement_frame + i as u64, true) {
                    frame[0] += source[0];
                    frame[1] += source[1];
                }
            }
        }
        if flags.stateful_effects {
            crate::native_parameter_input::process_range_with_external(
                &mut self.device_chains[index],
                0..track.instrument_position(),
                render_output,
                crate::native_parameter_input::StageTiming::zero_latency(
                    frame_offset,
                    Some(ctx.effect_clock),
                ),
                crate::native_parameter_input::StageIo {
                    input: native_parameter_input::active_processing_mut(
                        &mut self.native_input.native_parameter_state,
                        &mut self.native_input.live_native_input,
                    ),
                    external: ctx.external,
                    foreign: &mut hex_lattice::foreign::RefuseForeign,
                    key: None,
                    observer: &mut *io.observer,
                },
            )
            .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
        } else {
            track.apply_ordered_prefix(render_output);
        }
        track.apply_instrument_input_gain(render_output);
        if self.telemetry.device_metering {
            track.instrument_meter.observe_input(render_output);
        }
        // For a prepared source unit, isolate the complete generator
        // sum from the receiver's own clips before its effects run.
        let mut generator_buffer;
        let instrument_take = take.filter(|source| source.is_instrument());
        let mut isolated = if flags.has_source_effects || instrument_take.is_some() {
            generator_buffer = [[0.0; 2]; 256];
            Some(&mut generator_buffer[..render_output.len()])
        } else {
            None
        };
        let generator = isolated.as_deref_mut().unwrap_or(&mut *render_output);
        for release in &self.scratch.releases[release_range] {
            if release.location.tail_group().is_none() {
                render_release_raw(
                    release,
                    self.revision.arrangement().shared_contexts(),
                    &self.analytic_state.retained_contexts,
                    &self.analytic_state.analytic_continuations,
                    performance_frame,
                    self.clocks.playing,
                    generator,
                )?;
            }
        }
        render_source_instrument_chunk(
            RouteSourceContext {
                revision: &self.revision,
                midi: crate::session_inventory::EffectiveSessionMidi::new(
                    self.revision.session(),
                    self.midi_admission.as_ref(),
                )
                .with_overdub(overdub(take)),
                route: midi_route,
                historical_floor: self.historical_floor_for(index),
                interactive_onset_floor: (arrangement_loop_pass == 0)
                    .then_some(self.clocks.interactive_onset_floor)
                    .flatten(),
                suppressions: &self.scratch.suppressions,
                continuations: &self.analytic_state.analytic_continuations,
                index,
                raw,
                loop_fade: ctx.loop_fade,
                timing: ctx.timing,
                table: ctx.table,
            },
            shared_source::SharedSourceRoutes {
                routes: &self.scratch.routes,
                historical_floor: self.clocks.historical_floor,
                route_floors: &self.clocks.route_historical_floors,
            },
            &mut self.spans,
            performance_frame,
            arrangement_frame,
            generator,
        )?;
        if self.source_input_receiver() == Some(index) {
            let authored = self.authored_source_voices(index)?;
            source_live::render_source_live_input(
                source_live::SourceLiveInput {
                    revision: &self.revision,
                    keyboard: self.live_input.computer_keyboard.as_mut().map(Box::as_mut),
                    source: self.mutable_instruments[index].as_mut(),
                    onsets: &mut self.analytic_state.mutable_onsets,
                    events: &mut self.analytic_state.mutable_events,
                    authored,
                    performance: performance_frame,
                    timing: ctx.timing,
                    playing: true,
                    parameter_values: None,
                    pending: self.route_state.pending_shared_live,
                },
                generator,
            )?;
        }
        render_mutable_instrument_chunk(
            MutableInstrumentChunkContext {
                revision: &self.revision,
                midi: crate::session_inventory::EffectiveSessionMidi::new(
                    self.revision.session(),
                    self.midi_admission.as_ref(),
                )
                .with_overdub(overdub(take)),
                sources: ctx.sources,
                routes: &self.scratch.routes,
                runtimes: &mut self.mutable_instruments,
                onsets: &mut self.analytic_state.mutable_onsets,
                suppressions: &self.scratch.suppressions,
                events: &mut self.analytic_state.mutable_events,
                spans: &mut self.spans,
                performance_frame,
                arrangement_frame,
                arrangement_loop_pass,
                transient: None,
                chase_at_start: self.clocks.interactive_start_frame == Some(performance_frame),
                interactive_onset_floor: (arrangement_loop_pass == 0)
                    .then_some(self.clocks.interactive_onset_floor)
                    .flatten(),
                pending_shared_chase: self.route_state.pending_shared_chase,
                loop_region: if self.handoff_policy.linear_arrangement_export {
                    None
                } else {
                    ctx.region.filter(|region| region.enabled())
                },
                timing: ctx.timing,
                daw: ctx.daw,
            },
            index,
            generator,
            native_parameter_input::active_processing_mut(
                &mut self.native_input.native_parameter_state,
                &mut self.native_input.live_native_input,
            ),
        )?;
        if self.mutable_instruments[index].is_some() {
            self.source_effects.stage_effect_notes(
                index,
                &mut self.device_chains[index],
                &self.analytic_state.mutable_events,
                generator.len(),
            )?;
        }
        if let Some(keyboard) = self
            .live_input
            .computer_keyboard
            .as_mut()
            .filter(|keyboard| {
                !keyboard.is_source_input() && keyboard.track() == self.scratch.routes[index].id
            })
        {
            let clock = keyboard
                .musical_clock(ctx.timing, performance_frame, true)
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            keyboard
                .render(generator, Some(&clock))
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        }
        for keyboard in self
            .live_input
            .current_sampler_keyboards
            .iter_mut()
            .filter(|k| k.track() == self.scratch.routes[index].id)
        {
            let source = ctx.sources.ok_or(SessionPlaybackError::DeviceRuntime)?;
            let resources = source
                .resources(keyboard.track())
                .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
            keyboard
                .render_with_resources(generator, None, &resources)
                .map_err(|e| SessionPlaybackError::Arrangement(e.0))?;
        }
        if let Some(slot) = flags.power_off_slot
            && let Some(tail) = self.tails.mutable_instruments[slot].as_mut()
        {
            process_mutable_tail(
                tail,
                &mut self.analytic_state.mutable_onsets,
                &mut self.analytic_state.mutable_events,
                performance_frame,
                generator,
                ctx.timing,
                true,
            )?;
        }
        if let Some(source) = instrument_take {
            source.render(performance_frame, generator, ctx.timing);
        }
        if let Some(generated) = isolated {
            if flags.has_source_effects {
                self.source_effects
                    .process_with_live_input(
                        index,
                        generated,
                        ctx.effect_clock,
                        frame_offset,
                        native_parameter_input::active_processing_mut(
                            &mut self.native_input.native_parameter_state,
                            &mut self.native_input.live_native_input,
                        ),
                    )
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            }
            for (target, source) in render_output.iter_mut().zip(generated) {
                target[0] += source[0];
                target[1] += source[1];
            }
        }
        track.apply_instrument_output_gain(render_output);
        if self.telemetry.device_metering {
            track.instrument_meter.observe_output(render_output);
        }
        if flags.stateful_effects {
            let chain = self
                .device_chains
                .get_mut(index)
                .ok_or(SessionPlaybackError::UnknownTrack)?;
            let effect_count = chain.len();
            crate::native_parameter_input::process_range_with_external(
                chain,
                track.instrument_position()..effect_count,
                render_output,
                crate::native_parameter_input::StageTiming::zero_latency(
                    frame_offset,
                    Some(ctx.effect_clock),
                ),
                crate::native_parameter_input::StageIo {
                    input: native_parameter_input::active_processing_mut(
                        &mut self.native_input.native_parameter_state,
                        &mut self.native_input.live_native_input,
                    ),
                    external: ctx.external,
                    foreign: &mut hex_lattice::foreign::RefuseForeign,
                    key: None,
                    observer: &mut *io.observer,
                },
            )
            .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
        } else {
            track.apply_ordered_suffix(render_output);
        }
        Ok(())
    }

    pub(super) fn render_unordered_track_buffer<P: MediaPages + ?Sized>(
        &mut self,
        ctx: &InlineTrackContext<'_>,
        target: UnorderedTrackTarget<'_>,
        render_output: &mut [Frame],
        io: &mut InlineTrackIo<'_, '_, '_, '_, '_, P>,
    ) -> Result<(), SessionPlaybackError> {
        let UnorderedTrackTarget {
            index,
            track,
            already_mixed,
            metered_instrument,
            release_range,
        } = target;
        let RouteChunkTiming {
            performance_frame,
            arrangement_frame,
            arrangement_loop_pass,
            frame_offset,
        } = ctx.chunk_timing;

        for release in &self.scratch.releases[release_range] {
            if release.location.tail_group().is_none() {
                if already_mixed {
                    render_release_captured(
                        release,
                        ReleaseRenderContext {
                            contexts: self.revision.arrangement().shared_contexts(),
                            retained: &self.analytic_state.retained_contexts,
                            continuations: &self.analytic_state.analytic_continuations,
                            performance_frame,
                            parameters_running: self.clocks.playing,
                        },
                        render_output,
                        None,
                    )?;
                    continue;
                }
                render_release_raw(
                    release,
                    self.revision.arrangement().shared_contexts(),
                    &self.analytic_state.retained_contexts,
                    &self.analytic_state.analytic_continuations,
                    performance_frame,
                    self.clocks.playing,
                    render_output,
                )?;
            }
        }
        if metered_instrument {
            let mut input = [[0.0; 2]; 256];
            let input = &mut input[..render_output.len()];
            render_route_source_chunk(
                RouteSourceContext {
                    revision: &self.revision,
                    midi: crate::session_inventory::EffectiveSessionMidi::new(
                        self.revision.session(),
                        self.midi_admission.as_ref(),
                    )
                    .with_overdub(overdub(recorded_source(
                        io.capture.as_deref(),
                        &self.scratch.routes[index],
                    ))),
                    route: self.scratch.routes[index],
                    historical_floor: self.historical_floor_for(index),
                    interactive_onset_floor: (arrangement_loop_pass == 0)
                        .then_some(self.clocks.interactive_onset_floor)
                        .flatten(),
                    suppressions: &self.scratch.suppressions,
                    continuations: &self.analytic_state.analytic_continuations,
                    index,
                    raw: false,
                    loop_fade: ctx.loop_fade,
                    timing: ctx.timing,
                    table: ctx.table,
                },
                &mut self.spans,
                performance_frame,
                arrangement_frame,
                input,
                io.pages.as_deref_mut(),
                SourceStage::Audio,
            )?;
            track
                .instrument_meter
                .observe_mixed(input, track.source_mix().channel_gain(), true);
        }
        render_route_source_chunk(
            RouteSourceContext {
                revision: &self.revision,
                midi: crate::session_inventory::EffectiveSessionMidi::new(
                    self.revision.session(),
                    self.midi_admission.as_ref(),
                )
                .with_overdub(overdub(recorded_source(
                    io.capture.as_deref(),
                    &self.scratch.routes[index],
                ))),
                route: self.scratch.routes[index],
                historical_floor: self.historical_floor_for(index),
                interactive_onset_floor: (arrangement_loop_pass == 0)
                    .then_some(self.clocks.interactive_onset_floor)
                    .flatten(),
                suppressions: &self.scratch.suppressions,
                continuations: &self.analytic_state.analytic_continuations,
                index,
                raw: false,
                loop_fade: ctx.loop_fade,
                timing: ctx.timing,
                table: ctx.table,
            },
            &mut self.spans,
            performance_frame,
            arrangement_frame,
            render_output,
            io.pages.as_deref_mut(),
            SourceStage::Whole,
        )?;
        quantized_jump::apply_or_record_track_source(
            &mut self.scratch.routes[index],
            self.device_transitions.jump_crossfade,
            performance_frame,
            render_output,
        );
        if metered_instrument {
            track.instrument_meter.observe_mixed(
                render_output,
                track.source_mix().channel_gain(),
                false,
            );
        }
        let chain = self
            .device_chains
            .get_mut(index)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        if chain.is_empty() {
            return Ok(());
        }
        let range = 0..chain.len();
        crate::native_parameter_input::process_range_with_external(
            chain,
            range,
            render_output,
            crate::native_parameter_input::StageTiming::zero_latency(
                frame_offset,
                Some(ctx.effect_clock),
            ),
            crate::native_parameter_input::StageIo {
                input: native_parameter_input::active_processing_mut(
                    &mut self.native_input.native_parameter_state,
                    &mut self.native_input.live_native_input,
                ),
                external: ctx.external,
                foreign: &mut hex_lattice::foreign::RefuseForeign,
                key: None,
                observer: &mut *io.observer,
            },
        )
        .map_err(|_| SessionPlaybackError::DeviceRuntime)
    }
}
