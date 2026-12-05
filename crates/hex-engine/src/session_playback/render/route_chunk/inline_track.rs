//! Inline per-track route-chunk rendering (buffered ordered/unordered and direct/captured paths)
//! and top-level `SessionPlayback::render_route_chunk` orchestration.

use super::super::*;
use super::mix::{TrackMixChunk, TrackMixOptions, advance_release_range, with_zeroed_track_buffer};
use super::parallel_wave::{ParallelTrackFinish, ParallelWaveContext};
use super::source::{
    ReleaseRenderContext, RouteSourceContext, SourceStage, render_release_captured,
    render_release_raw, render_route_source_chunk,
};

struct InlineTrackContext<'a> {
    revision: &'a PreparedRevision,
    chunk_timing: RouteChunkTiming,
    sources: Option<crate::native_device_resources::SamplerSourcesRef<'a>>,
    live_audio: Option<LiveTrackAudio<'a>>,
    region: Option<LoopRegion>,
    loop_fade: Option<crate::loop_seam::LoopEndFade>,
    timing: &'a crate::prepared_tempo::SessionTimingView<'a>,
    effect_clock: &'a crate::effect_clock::ArrangementEffectClock<'a>,
    table: &'a hex_devices::SineTable,
    external: Option<&'a dyn hex_lattice::NativeExternalAutomationSet>,
}

struct InlineTrackIo<'a, 'p, 'obs, 'obs_in, 'cap, P: MediaPages + ?Sized> {
    pages: &'a mut Option<&'p mut P>,
    observer: &'a mut Option<&'obs mut crate::NodeSignalObserver<'obs_in>>,
    capture: &'a mut Option<&'cap mut dyn CaptureSink>,
    release_cursor: &'a mut usize,
}

struct OrderedTrackTarget<'a> {
    index: usize,
    track: &'a crate::Track,
    midi_route: TrackRoute,
    audition: browser_audition::Voices,
    flags: OrderedTrackFlags,
    release_range: std::ops::Range<usize>,
}

struct UnorderedTrackTarget<'a> {
    index: usize,
    track: &'a crate::Track,
    already_mixed: bool,
    metered_instrument: bool,
    release_range: std::ops::Range<usize>,
}

impl SessionPlayback {
    pub(in crate::session_playback::render) fn render_route_chunk<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        mut pages: Option<&mut P>,
        chunk_timing: RouteChunkTiming,
        inputs: RenderBlockInputs<'_>,
        sinks: &mut RenderSinks<'_, '_, '_, '_, '_>,
        stage: ForeignRenderStage<'_>,
    ) -> Result<(), SessionPlaybackError> {
        let RouteChunkTiming {
            performance_frame,
            arrangement_frame,
            arrangement_loop_pass,
            frame_offset,
        } = chunk_timing;
        let RenderBlockInputs {
            sources,
            live_audio,
            ..
        } = inputs;
        let observer = &mut *sinks.observer;
        let capture = &mut *sinks.capture;
        let wave = &mut *sinks.wave;
        let ForeignRenderStage { foreign, external } = stage;
        let region = self.active_loop_region();
        let loop_fade = region.and_then(|region| {
            crate::loop_seam::LoopEndFade::new(region, self.revision.arrangement().sample_rate())
        });
        let revision = Arc::clone(&self.revision);
        let tracks = revision.arrangement().tracks();
        for scratch in &mut self.scratch.returns {
            scratch[..output.len()].fill([0.0; 2]);
        }
        let timing = timing_view_for(
            revision.session(),
            self.periodic_tempo(),
            self.clocks.anchor,
        );
        let effect_clock = crate::effect_clock::ArrangementEffectClock::session(
            revision.session().timing(),
            arrangement_frame,
            performance_frame,
            arrangement_loop_pass,
            self.clocks.playing,
        );
        let table = revision.session().sine_table().as_ref();

        // Phase 0: Check whether this flat track wave qualifies for parallel native DSP execution.
        let parallel_ctx = ParallelWaveContext {
            revision: &revision,
            chunk_timing,
            frame_count: output.len(),
            sources,
            live_audio,
            region,
            loop_fade,
            timing: &timing,
            effect_clock: &effect_clock,
            table,
            external,
        };
        let inline_ctx = InlineTrackContext {
            revision: &revision,
            chunk_timing,
            sources,
            live_audio,
            region,
            loop_fade,
            timing: &timing,
            effect_clock: &effect_clock,
            table,
            external,
        };
        let mut release_cursor = 0;
        let mut sub_start = 0;
        while sub_start < tracks.len() {
            let sub_end = (sub_start + crate::wave_executor::MAX_WAVE_TASKS).min(tracks.len());
            let (used_parallel_wave, staged_slots) = self.try_execute_parallel_track_wave(
                sub_start..sub_end,
                &parallel_ctx,
                &mut pages,
                observer.as_deref(),
                wave,
            )?;

            let mut wave_err: Option<SessionPlaybackError> = None;
            for (local, index) in (sub_start..sub_end).enumerate() {
                if used_parallel_wave && let Some(slot) = staged_slots[local] {
                    self.finish_parallel_track_slot(
                        index,
                        slot,
                        ParallelTrackFinish {
                            revision: &revision,
                            arrangement_frame,
                            frame_offset,
                            output: &mut *output,
                            capture: &mut *capture,
                            wave: &mut *wave,
                            release_cursor: &mut release_cursor,
                            wave_err: &mut wave_err,
                        },
                    );
                    continue;
                }
                if wave_err.is_some() {
                    continue;
                }
                let work_start = self.telemetry.render_work.track(index);
                let mut io = InlineTrackIo {
                    pages: &mut pages,
                    observer: &mut *observer,
                    capture: &mut *capture,
                    release_cursor: &mut release_cursor,
                };
                let inline_res =
                    self.render_inline_track_chunk(&inline_ctx, index, output, &mut io);
                self.telemetry.render_work.finish(work_start);
                if let Err(err) = inline_res {
                    wave_err = Some(err);
                }
            }
            if used_parallel_wave && let Some(exec) = wave.as_deref_mut() {
                exec.finish_wave();
            }
            if let Some(err) = wave_err {
                return Err(err);
            }
            sub_start = sub_end;
        }
        self.render_detached_tails(
            performance_frame,
            output,
            frame_offset,
            capture,
            DetachedTailRouting::UNROUTED,
            foreign,
        )?;
        self.render_return_buses(
            output,
            frame_offset,
            Some(&effect_clock),
            &mut RenderSinks {
                observer,
                capture,
                wave,
            },
            ForeignRenderStage { foreign, external },
        )
    }

    fn render_inline_track_chunk<P: MediaPages + ?Sized>(
        &mut self,
        ctx: &InlineTrackContext<'_>,
        index: usize,
        output: &mut [Frame],
        io: &mut InlineTrackIo<'_, '_, '_, '_, '_, P>,
    ) -> Result<(), SessionPlaybackError> {
        let RouteChunkTiming {
            performance_frame,
            arrangement_frame,
            arrangement_loop_pass,
            frame_offset,
        } = ctx.chunk_timing;
        let track = ctx
            .revision
            .arrangement()
            .tracks()
            .get(index)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        let capture_id = OutputCaptureId::Track(self.scratch.routes[index].id);
        let recording_track =
            self.revision.gain_recording_track() == Some(self.scratch.routes[index].id);
        let mixer_recording_track = self
            .scratch
            .mixer_recording
            .affects_track(self.scratch.routes[index].id);
        let recording_override = self
            .capture_gain
            .gain_recording_override
            .filter(|_| recording_track);
        let stateful_effects = self
            .device_chains
            .get(index)
            .is_some_and(|chain| !chain.is_empty());
        let mutable_active = self.mutable_instruments.get(index).is_some_and(|runtime| {
            runtime
                .as_ref()
                .is_some_and(|runtime| !runtime.committed_is_quiescent())
        });
        let metered_instrument = self.telemetry.device_metering && track.instrument_id.is_some();
        let audition = self
            .aux_routers
            .browser_audition
            .voices
            .for_track(&self.scratch.routes[index]);
        let live_target = self
            .live_input
            .computer_keyboard
            .as_ref()
            .is_some_and(|keyboard| {
                !keyboard.is_source_input() && keyboard.track() == self.scratch.routes[index].id
            })
            || self.source_input_receiver() == Some(index)
            || !audition.is_empty()
            || ctx
                .live_audio
                .is_some_and(|input| input.track == self.scratch.routes[index].id)
            || self
                .live_input
                .current_sampler_keyboards
                .iter()
                .any(|k| k.track() == self.scratch.routes[index].id);
        let shared_source = ctx.revision.source_routing().is_shared(index);
        let smoothing = self.scratch.track_faders[index].active()
            && !track.has_gain_automation()
            && recording_override.is_none()
            && !mixer_recording_track;
        let has_source_effects = self.source_effects.has_chain(index);
        let power_off_slot = self.tails.receiver_power_off_slots[index]
            .map(usize::from)
            .filter(|&slot| {
                self.tails.mutable_instruments[slot]
                    .as_ref()
                    .is_some_and(|tail| !tail.speculative_is_quiescent())
            });
        let buffered = has_source_effects
            || power_off_slot.is_some()
            || shared_source
            || live_target
            || stateful_effects
            || mutable_active
            || !track.sends().is_empty()
            || track.has_gain_automation()
            || mixer_recording_track
            || smoothing
            || self.telemetry.device_metering;
        let ordered = has_source_effects
            || power_off_slot.is_some()
            || shared_source
            || live_target
            || smoothing
            || mixer_recording_track
            || track.requires_ordered_processing();
        let already_mixed = self.telemetry.device_metering
            && !ordered
            && !stateful_effects
            && track.sends().is_empty()
            && !track.has_gain_automation()
            && !mixer_recording_track;
        let release_range = advance_release_range(&self.scratch.releases, io.release_cursor, index);
        let has_current_release = self.scratch.releases[release_range.clone()]
            .iter()
            .any(|entry| entry.location.tail_group().is_none());
        let midi_route = effective_midi_route(&self.revision, &self.scratch.routes, index)?;
        let has_current_route = (shared_source
            && shared_source_has_route(&self.revision, &self.scratch.routes, index)?)
            || mutable_active
            || power_off_slot.is_some()
            || live_target
            || !matches!(self.scratch.routes[index].owner, RouteOwner::Silence)
            || self.scratch.routes[index].audio_release.is_some()
            || !matches!(midi_route.owner, RouteOwner::Silence);
        let has_current_effect_work = !has_current_route
            && !has_current_release
            && (self.source_effects.needs_zero_input_render(index)
                || self
                    .device_chains
                    .get(index)
                    .is_some_and(|chain| chain.needs_zero_input_render()));

        if (buffered || ordered)
            && (has_current_route || has_current_release || has_current_effect_work || live_target)
        {
            return with_zeroed_track_buffer(output.len(), |render_output| {
                if ordered {
                    self.render_ordered_track_buffer(
                        ctx,
                        OrderedTrackTarget {
                            index,
                            track,
                            midi_route,
                            audition,
                            flags: OrderedTrackFlags {
                                stateful_effects,
                                has_source_effects,
                                live_target,
                                shared_source,
                                smoothing,
                                mixer_recording_track,
                                power_off_slot,
                            },
                            release_range,
                        },
                        render_output,
                        io,
                    )?;
                } else {
                    self.render_unordered_track_buffer(
                        ctx,
                        UnorderedTrackTarget {
                            index,
                            track,
                            already_mixed,
                            metered_instrument,
                            release_range,
                        },
                        render_output,
                        io,
                    )?;
                }
                self.mix_rendered_track_chunk(
                    TrackMixChunk {
                        index,
                        track,
                        sample_rate: self.revision.arrangement().sample_rate(),
                        arrangement_frame,
                        frame_offset,
                        options: TrackMixOptions {
                            live_target,
                            already_mixed,
                            smoothing,
                        },
                    },
                    render_output,
                    output,
                    io.capture,
                )
            });
        }

        let selected = io
            .capture
            .as_ref()
            .is_some_and(|capture| capture.selects(capture_id))
            && matches!(self.scratch.routes[index].owner, RouteOwner::Arrangement);
        if selected {
            let mut captured = [[0.0; 2]; 256];
            for release in &self.scratch.releases[release_range] {
                if release.location.tail_group().is_none() {
                    render_release_captured(
                        release,
                        ReleaseRenderContext {
                            contexts: self.revision.arrangement().shared_contexts(),
                            retained: &self.analytic_state.retained_contexts,
                            continuations: &self.analytic_state.analytic_continuations,
                            performance_frame,
                            parameters_running: self.clocks.playing,
                        },
                        output,
                        Some(&mut captured[..output.len()]),
                    )?;
                }
            }

            track
                .render_additive_captured(
                    arrangement_frame,
                    output,
                    &mut captured[..output.len()],
                    io.pages.as_deref_mut(),
                    ctx.loop_fade,
                    crate::track::TrackInstrumentContext {
                        performance_frame,
                        suppressions: &self.scratch.suppressions,
                        continuations: &self.analytic_state.analytic_continuations,
                        timing: Some(self.revision.session().timing()),
                        interactive_onset_floor: (arrangement_loop_pass == 0)
                            .then_some(self.clocks.interactive_onset_floor)
                            .flatten(),
                    },
                )
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            if let Some(capture) = io.capture.as_mut() {
                capture.add(capture_id, frame_offset, &captured[..output.len()])?;
            }
            return Ok(());
        }

        for release in &self.scratch.releases[release_range] {
            if release.location.tail_group().is_none() {
                render_release_captured(
                    release,
                    ReleaseRenderContext {
                        contexts: self.revision.arrangement().shared_contexts(),
                        retained: &self.analytic_state.retained_contexts,
                        continuations: &self.analytic_state.analytic_continuations,
                        performance_frame,
                        parameters_running: self.clocks.playing,
                    },
                    output,
                    None,
                )?;
            }
        }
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
                raw: false,
                loop_fade: ctx.loop_fade,
                timing: ctx.timing,
                table: ctx.table,
            },
            &mut self.spans,
            performance_frame,
            arrangement_frame,
            output,
            io.pages.as_deref_mut(),
            SourceStage::Whole,
        )
    }

    fn render_ordered_track_buffer<P: MediaPages + ?Sized>(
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
            SourceStage::audio(audition),
        )?;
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
        let mut isolated = if flags.has_source_effects {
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
                ),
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
                ),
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
            },
            index,
            generator,
            native_parameter_input::active_processing_mut(
                &mut self.native_input.native_parameter_state,
                &mut self.native_input.live_native_input,
            ),
        )?;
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
        if let Some(generated) = isolated {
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

    fn render_unordered_track_buffer<P: MediaPages + ?Sized>(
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
                    ),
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
                ),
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

#[derive(Clone, Copy)]
struct OrderedTrackFlags {
    stateful_effects: bool,
    has_source_effects: bool,
    live_target: bool,
    shared_source: bool,
    smoothing: bool,
    mixer_recording_track: bool,
    power_off_slot: Option<usize>,
}
