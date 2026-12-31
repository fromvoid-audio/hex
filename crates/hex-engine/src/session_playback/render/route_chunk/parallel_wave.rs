//! Phase 0 parallel flat-track wave eligibility scan, pre-effect source preparation,
//! task staging, and slot reclamation for native device chains.

use super::super::*;
use super::mix::{TrackMixChunk, TrackMixOptions, advance_release_range, with_zeroed_track_buffer};
use super::source::{
    RouteSourceContext, SourceStage, render_release_raw, render_route_source_chunk,
};

pub(super) struct ParallelWaveContext<'a, T> {
    pub(super) revision: &'a PreparedRevision,
    pub(super) chunk_timing: RouteChunkTiming,
    pub(super) frame_count: usize,
    pub(super) sources: Option<crate::native_device_resources::SamplerSourcesRef<'a>>,
    pub(super) recorded_track: Option<u64>,
    pub(super) live_audio: Option<LiveTrackAudio<'a>>,
    pub(super) region: Option<LoopRegion>,
    pub(super) loop_fade: Option<crate::loop_seam::LoopEndFade>,
    pub(super) timing: &'a T,
    pub(super) effect_clock: &'a crate::effect_clock::ArrangementEffectClock<'a>,
    pub(super) table: &'a hex_devices::SineTable,
    pub(super) external: Option<&'a dyn hex_lattice::NativeExternalAutomationSet>,
    pub(super) daw: Option<&'a crate::daw_modulation::DawModulationRuntime>,
}

pub(super) struct ParallelTrackFinish<'a, 'cap, 'wave> {
    pub(super) revision: &'a PreparedRevision,
    pub(super) arrangement_frame: u64,
    pub(super) frame_offset: usize,
    pub(super) output: &'a mut [Frame],
    pub(super) fallback: &'a mut [Frame],
    pub(super) capture: &'a mut Option<&'cap mut dyn CaptureSink>,
    pub(super) wave: &'a mut Option<&'wave mut dyn crate::wave_executor::WaveExecutor>,
    pub(super) release_cursor: &'a mut usize,
    pub(super) wave_err: &'a mut Option<SessionPlaybackError>,
}

impl SessionPlayback {
    pub(super) fn try_execute_parallel_track_wave<
        P: MediaPages + ?Sized,
        T: crate::prepared_tempo::MidiTempoBreaks + MidiTiming,
    >(
        &mut self,
        track_range: std::ops::Range<usize>,
        ctx: &ParallelWaveContext<'_, T>,
        pages: &mut Option<&mut P>,
        observer: Option<&crate::NodeSignalObserver<'_>>,
        wave: &mut Option<&mut dyn crate::wave_executor::WaveExecutor>,
    ) -> Result<(bool, [Option<usize>; crate::wave_executor::MAX_WAVE_TASKS]), SessionPlaybackError>
    {
        let mut staged_slots = [None; crate::wave_executor::MAX_WAVE_TASKS];
        let tracks = ctx.revision.arrangement().tracks();
        let range_len = track_range.len();
        let min_tasks = wave
            .as_deref()
            .map_or(crate::wave_executor::PARALLEL_WAVE_MIN_TASKS, |exec| {
                exec.min_parallel_tasks().max(2)
            });
        let can_parallel_tracks = ctx.daw.is_none()
            && ctx.frame_count <= crate::wave_executor::WAVE_MAX_FRAMES
            && (min_tasks..=crate::wave_executor::MAX_WAVE_TASKS).contains(&range_len)
            && !self.jump_crossfade_active(ctx.chunk_timing.performance_frame)
            && wave.as_deref().is_some_and(|exec| exec.worker_count() > 0);
        if !can_parallel_tracks {
            return Ok((false, staged_slots));
        }

        let source_dragged = native_parameter_input::processing_targets_any_source(
            &self.native_input.native_parameter_state,
            &self.native_input.live_native_input,
        );
        let precompute = ctx.revision.wave_precompute;
        let mut eligible = [false; crate::wave_executor::MAX_WAVE_TASKS];
        let mut eligible_count = 0usize;
        let mut wave_uses_external = false;
        let mut scan_release_cursor = self
            .scratch
            .releases
            .partition_point(|entry| entry.location.track_index() < track_range.start);
        for (local, index) in track_range.clone().enumerate() {
            let release_range =
                advance_release_range(&self.scratch.releases, &mut scan_release_cursor, index);
            if !precompute.track_static_eligible(index)
                || ctx.recorded_track == Some(self.scratch.routes[index].id.value())
            {
                continue;
            }
            let chain_owner =
                crate::ProcessorChainOwner::Track(self.scratch.routes[index].id.value());
            let dragged = native_parameter_input::processing_targets_owner(
                &self.native_input.native_parameter_state,
                &self.native_input.live_native_input,
                chain_owner,
            ) || (source_dragged
                && self
                    .mutable_instruments
                    .get(index)
                    .and_then(Option::as_ref)
                    .is_some());
            if dragged {
                continue;
            }
            if observer.is_some_and(|obs| obs.observes_owner(chain_owner)) {
                continue;
            }
            let chain = &self.device_chains[index];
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
            let has_source_effects = self.source_effects.has_chain(index);
            let power_off_slot = self.tails.receiver_power_off_slots[index]
                .map(usize::from)
                .filter(|&slot| {
                    self.tails.mutable_instruments[slot]
                        .as_ref()
                        .is_some_and(|tail| !tail.speculative_is_quiescent())
                });
            if live_target || shared_source || has_source_effects || power_off_slot.is_some() {
                continue;
            }
            let mutable_active = self.mutable_instruments.get(index).is_some_and(|runtime| {
                runtime
                    .as_ref()
                    .is_some_and(|runtime| !runtime.committed_is_quiescent())
            });
            let has_current_release = self.scratch.releases[release_range]
                .iter()
                .any(|entry| entry.location.tail_group().is_none());
            let midi_route = effective_midi_route(&self.revision, &self.scratch.routes, index)?;
            let has_current_route = mutable_active
                || !matches!(self.scratch.routes[index].owner, RouteOwner::Silence)
                || self.scratch.routes[index].audio_release.is_some()
                || !matches!(midi_route.owner, RouteOwner::Silence);
            let has_current_effect_work =
                !has_current_route && !has_current_release && chain.needs_zero_input_render();
            if has_current_route || has_current_release || has_current_effect_work {
                eligible[local] = true;
                eligible_count += 1;
                if ctx.external.is_some() && precompute.track_has_scalar_automation(index) {
                    wave_uses_external = true;
                }
            }
        }

        let (Some(exec), true) = (wave.as_deref_mut(), eligible_count >= min_tasks) else {
            return Ok((false, staged_slots));
        };
        let Some(clock_window) = exec.prepare_clock() else {
            return Ok((false, staged_slots));
        };

        clock_window.fill_from_clock(ctx.effect_clock, ctx.frame_count);
        if wave_uses_external
            && let (Some(bindings), Some(external)) =
                (ctx.revision.scalar_automation.as_deref(), ctx.external)
        {
            clock_window.fill_external_automation(bindings, external, ctx.frame_count);
        }
        let mut prep_err: Option<SessionPlaybackError> = None;
        let mut prep_release_cursor = self
            .scratch
            .releases
            .partition_point(|entry| entry.location.track_index() < track_range.start);
        for (local, index) in track_range.clone().enumerate() {
            let track = &tracks[index];
            let release_range =
                advance_release_range(&self.scratch.releases, &mut prep_release_cursor, index);
            if !eligible[local] {
                continue;
            }
            let work_start = self.telemetry.render_work.track(index);
            let mut failed = false;
            with_zeroed_track_buffer(ctx.frame_count, |render_output| {
                let prep_res = self.prepare_parallel_track_source(
                    ctx,
                    index,
                    track,
                    release_range,
                    render_output,
                    pages.as_deref_mut(),
                );
                self.telemetry.render_work.finish(work_start);
                if let Err(err) = prep_res {
                    prep_err = Some(err);
                    failed = true;
                    return;
                }
                let effect_count = self.device_chains[index].len();
                let moved = std::mem::replace(
                    &mut self.device_chains[index],
                    hex_lattice::NativeRuntimeChain::empty(),
                );
                match exec.push_task(
                    render_output,
                    crate::wave_executor::WaveSlotSpec {
                        owner_index: index,
                        chain: moved,
                        frame_offset: ctx.chunk_timing.frame_offset,
                        stage_start: 0,
                        stage_end: effect_count,
                        compensated: false,
                        stage_arrivals: &[],
                    },
                ) {
                    Ok(slot) => staged_slots[local] = Some(slot),
                    Err(returned) => {
                        self.device_chains[index] = returned;
                        prep_err = Some(SessionPlaybackError::DeviceRuntime);
                        failed = true;
                    }
                }
            });
            if failed {
                break;
            }
        }
        if let Some(err) = prep_err {
            let mut discard = [[0.0; 2]; 256];
            for slot in staged_slots[..range_len].iter().flatten() {
                let (owner_index, chain, _) = exec.reclaim_task(*slot, &mut discard[..1]);
                self.device_chains[owner_index] = chain;
            }
            exec.finish_wave();
            return Err(err);
        }
        exec.execute_staged();
        Ok((true, staged_slots))
    }

    fn prepare_parallel_track_source<
        P: MediaPages + ?Sized,
        T: crate::prepared_tempo::MidiTempoBreaks + MidiTiming,
    >(
        &mut self,
        ctx: &ParallelWaveContext<'_, T>,
        index: usize,
        track: &crate::Track,
        release_range: std::ops::Range<usize>,
        render_output: &mut [Frame],
        mut pages: Option<&mut P>,
    ) -> Result<(), SessionPlaybackError> {
        let RouteChunkTiming {
            performance_frame,
            arrangement_frame,
            arrangement_loop_pass,
            ..
        } = ctx.chunk_timing;
        let recording_track =
            self.revision.gain_recording_track() == Some(self.scratch.routes[index].id);
        let recording_override = self
            .capture_gain
            .gain_recording_override
            .filter(|_| recording_track);
        let smoothing = self.scratch.track_faders[index].active()
            && !track.has_gain_automation()
            && recording_override.is_none();
        let ordered = smoothing || track.requires_ordered_processing();
        let metered_instrument = self.telemetry.device_metering && track.instrument_id.is_some();

        if ordered {
            let midi_route = effective_midi_route(&self.revision, &self.scratch.routes, index)?;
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
                    raw: smoothing,
                    loop_fade: ctx.loop_fade,
                    timing: ctx.timing,
                    table: ctx.table,
                },
                &mut self.spans,
                performance_frame,
                arrangement_frame,
                render_output,
                pages.as_deref_mut(),
                SourceStage::Audio,
            )?;
            if let Some(&last) = render_output.last() {
                quantized_jump::record_track_source_frame(&mut self.scratch.routes[index], last);
            }
            track.apply_instrument_input_gain(render_output);
            if self.telemetry.device_metering {
                track.instrument_meter.observe_input(render_output);
            }
            for release in &self.scratch.releases[release_range] {
                if release.location.tail_group().is_none() {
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
                    raw: smoothing,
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
                render_output,
            )?;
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
                    daw: ctx.daw,
                },
                index,
                render_output,
                None,
            )?;
            if self.mutable_instruments[index].is_some() {
                self.source_effects.stage_effect_notes(
                    index,
                    &mut self.device_chains[index],
                    &self.analytic_state.mutable_events,
                    render_output.len(),
                )?;
            }
            track.apply_instrument_output_gain(render_output);
            if self.telemetry.device_metering {
                track.instrument_meter.observe_output(render_output);
            }
            return Ok(());
        }

        for release in &self.scratch.releases[release_range] {
            if release.location.tail_group().is_none() {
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
                pages.as_deref_mut(),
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
            pages,
            SourceStage::Whole,
        )?;
        if let Some(&last) = render_output.last() {
            quantized_jump::record_track_source_frame(&mut self.scratch.routes[index], last);
        }
        if metered_instrument {
            track.instrument_meter.observe_mixed(
                render_output,
                track.source_mix().channel_gain(),
                false,
            );
        }
        Ok(())
    }

    pub(super) fn finish_parallel_track_slot(
        &mut self,
        index: usize,
        slot: usize,
        finish: ParallelTrackFinish<'_, '_, '_>,
    ) {
        let ParallelTrackFinish {
            revision,
            arrangement_frame,
            frame_offset,
            output,
            fallback,
            capture,
            wave,
            release_cursor,
            wave_err,
        } = finish;
        let Some(exec) = wave.as_deref_mut() else {
            if wave_err.is_none() {
                *wave_err = Some(SessionPlaybackError::DeviceRuntime);
            }
            return;
        };
        let mut finish_res: Result<(), SessionPlaybackError> = Ok(());
        let (owner_index, chain, err) =
            exec.reclaim_task_in_place(slot, fallback, &mut |render_output| {
                if wave_err.is_some() {
                    return;
                }
                let work_start = self.telemetry.render_work.track(index);
                finish_res = (|| {
                    let track = revision
                        .arrangement()
                        .tracks()
                        .get(index)
                        .ok_or(SessionPlaybackError::UnknownTrack)?;
                    let recording_track =
                        self.revision.gain_recording_track() == Some(self.scratch.routes[index].id);
                    let recording_override = self
                        .capture_gain
                        .gain_recording_override
                        .filter(|_| recording_track);
                    let smoothing = self.scratch.track_faders[index].active()
                        && !track.has_gain_automation()
                        && recording_override.is_none();
                    self.mix_rendered_track_chunk(
                        TrackMixChunk {
                            index,
                            track,
                            sample_rate: revision.arrangement().sample_rate(),
                            arrangement_frame,
                            frame_offset,
                            options: TrackMixOptions {
                                live_target: false,
                                already_mixed: false,
                                smoothing,
                            },
                            daw: None,
                        },
                        render_output,
                        output,
                        capture,
                    )
                })();
                self.telemetry.render_work.finish(work_start);
            });
        self.device_chains[owner_index] = chain;
        let _ = advance_release_range(&self.scratch.releases, release_cursor, index);
        if wave_err.is_none() {
            if let Some(err) = err {
                *wave_err = Some(SessionPlaybackError::from_wave_task(err));
            } else if let Err(err) = finish_res {
                *wave_err = Some(err);
            }
        }
    }
}
