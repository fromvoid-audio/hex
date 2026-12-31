//! Inline per-track route-chunk rendering (buffered ordered/unordered and direct/captured paths)
//! and top-level `SessionPlayback::render_route_chunk` orchestration.

mod buffers;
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
    daw: Option<&'a crate::daw_modulation::DawModulationRuntime>,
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
    #[allow(clippy::too_many_arguments)]
    pub(in crate::session_playback::render) fn render_route_chunk<P: MediaPages + ?Sized>(
        &mut self,
        revision: &PreparedRevision,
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
        let ForeignRenderStage {
            foreign,
            external,
            daw,
        } = stage;
        let region = self.active_loop_region();
        let loop_fade = region.and_then(|region| {
            crate::loop_seam::LoopEndFade::new(region, revision.arrangement().sample_rate())
        });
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
            revision,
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
            daw,
        };
        let inline_ctx = InlineTrackContext {
            revision,
            chunk_timing,
            sources,
            live_audio,
            region,
            loop_fade,
            timing: &timing,
            effect_clock: &effect_clock,
            table,
            external,
            daw,
        };
        let mut release_cursor = 0;
        let mut sub_start = 0;
        while sub_start < tracks.len() {
            let sub_end = (sub_start + crate::wave_executor::MAX_WAVE_TASKS).min(tracks.len());
            let (used_parallel_wave, staged_slots) = self.try_execute_parallel_track_wave(
                sub_start..sub_end,
                &parallel_ctx,
                capture.as_deref(),
                &mut pages,
                observer.as_deref(),
                wave,
            )?;

            let mut wave_err: Option<SessionPlaybackError> = None;
            if used_parallel_wave {
                let mut reclaim_fallback = [[0.0_f32; 2]; crate::wave_executor::WAVE_MAX_FRAMES];
                let fallback_len = output.len().min(reclaim_fallback.len());
                for (local, index) in (sub_start..sub_end).enumerate() {
                    if let Some(slot) = staged_slots[local] {
                        self.finish_parallel_track_slot(
                            index,
                            slot,
                            ParallelTrackFinish {
                                revision,
                                arrangement_frame,
                                frame_offset,
                                output: &mut *output,
                                fallback: &mut reclaim_fallback[..fallback_len],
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
            } else {
                for index in sub_start..sub_end {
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
                        break;
                    }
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
            ForeignRenderStage {
                foreign,
                external,
                daw,
            },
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
        let daw_modulated_track = ctx
            .daw
            .is_some_and(|d| d.affects_track(self.scratch.routes[index].id));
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
            || recorded_source(io.capture.as_deref(), &self.scratch.routes[index]).is_some()
            || ctx
                .live_audio
                .is_some_and(|input| input.track == self.scratch.routes[index].id)
            || self
                .live_input
                .current_sampler_keyboards
                .iter()
                .any(|k| k.track() == self.scratch.routes[index].id);
        let shared_source = ctx.revision.source_routing().is_shared(index);
        // A send touch or modulation still needs the dry fader ramp.
        // Per-frame mixer overrides take priority in the mix loop.
        let smoothing = self.scratch.track_faders[index].active()
            && !track.has_gain_automation()
            && recording_override.is_none();
        let has_source_effects = self.source_effects.has_chain(index);
        let power_off_slot = self.tails.receiver_power_off_slots[index]
            .map(usize::from)
            .filter(|&slot| {
                self.tails.mutable_instruments[slot]
                    .as_ref()
                    .is_some_and(|tail| !tail.speculative_is_quiescent())
            });
        // Only Arrangement has a direct additive capture path. A Session
        // launch replacing a recording must keep reporting the track even
        // when device metering and all track effects are off.
        let selected = io
            .capture
            .as_ref()
            .is_some_and(|capture| capture.selects(capture_id));
        let arrangement = matches!(self.scratch.routes[index].owner, RouteOwner::Arrangement);
        let buffered_for_capture = selected && !arrangement;
        let buffered = buffered_for_capture
            || has_source_effects
            || power_off_slot.is_some()
            || shared_source
            || live_target
            || stateful_effects
            || mutable_active
            || !track.sends().is_empty()
            || track.has_gain_automation()
            || mixer_recording_track
            || daw_modulated_track
            || smoothing
            || self.telemetry.device_metering
            || self.scratch.routes[index]
                .active_clip_fade(arrangement_frame, performance_frame)
                .is_some()
            || self.jump_crossfade_active(performance_frame);
        let ordered = has_source_effects
            || power_off_slot.is_some()
            || shared_source
            || live_target
            || smoothing
            || mixer_recording_track
            || daw_modulated_track
            || track.requires_ordered_processing();
        let already_mixed = (self.telemetry.device_metering || buffered_for_capture)
            && !ordered
            && !stateful_effects
            && track.sends().is_empty()
            && !track.has_gain_automation()
            && !mixer_recording_track
            && !daw_modulated_track;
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
                        daw: ctx.daw,
                    },
                    render_output,
                    output,
                    io.capture,
                )
            });
        }

        if selected && arrangement {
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
                        paste: midi_route.midi_paste,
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
            if let Some(&last) = captured[..output.len()].last() {
                quantized_jump::record_track_source_frame(&mut self.scratch.routes[index], last);
            }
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
        let before_last = output.last().copied().unwrap_or([0.0; 2]);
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
            output,
            io.pages.as_deref_mut(),
            SourceStage::Whole,
        )?;
        if let Some(&after_last) = output.last() {
            quantized_jump::record_track_source_frame(
                &mut self.scratch.routes[index],
                [
                    after_last[0] - before_last[0],
                    after_last[1] - before_last[1],
                ],
            );
        }
        Ok(())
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
