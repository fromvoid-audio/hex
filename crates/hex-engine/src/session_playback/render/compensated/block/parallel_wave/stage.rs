//! Parallel-wave per-track audio preparation, task staging, and owner reclamation.
use super::*;

impl SessionPlayback {
    pub(in super::super) fn prepare_parallel_track_audio<P: MediaPages + ?Sized>(
        &mut self,
        index: usize,
        ctx: &RouteBlockContext<'_>,
        audio: &mut [Frame],
        generator: &mut [Frame],
        pages: Option<&mut P>,
        inputs: RenderBlockInputs<'_>,
    ) -> Result<(), SessionPlaybackError> {
        let count = ctx.count;
        let route = self.scratch.routes[index];
        let has_generator = if ctx.playing {
            let (has_instrument, has_midi_source) = {
                let track = &self.revision.arrangement().tracks()[index];
                (
                    track.instrument.is_some(),
                    track.midi_source_index.is_some(),
                )
            };
            let has_mutable_instrument = self
                .mutable_instruments
                .get(index)
                .and_then(Option::as_ref)
                .is_some();
            let has_analytic_source = has_instrument
                || has_midi_source
                || self.revision.source_routing().is_shared(index)
                || !matches!(route.owner, RouteOwner::Arrangement);
            let first_release = self
                .scratch
                .releases
                .partition_point(|entry| entry.location.track_index() < index);
            let release_end = first_release
                + self.scratch.releases[first_release..]
                    .partition_point(|entry| entry.location.track_index() == index);
            let has_generator =
                first_release < release_end || has_analytic_source || has_mutable_instrument;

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
                        historical_floor: self.historical_floor_for(index),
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
                    pages,
                    SourceStage::audio(
                        self.aux_routers.browser_audition.voices.for_track(&route),
                        self.aux_routers.browser_audition.window.as_ref(),
                    ),
                )?;
            }
            if let Some(&last) = audio.last() {
                quantized_jump::record_track_source_frame(&mut self.scratch.routes[index], last);
            }
            if let Some(input) = inputs.live_audio.filter(|input| input.track == route.id) {
                for (i, (dst, src)) in audio
                    .iter_mut()
                    .zip(&input.frames[ctx.frame_offset..ctx.frame_offset + count])
                    .enumerate()
                {
                    if self.track_monitors_live_audio(index, ctx.arrangement_frame + i as u64, true)
                    {
                        dst[0] += src[0];
                        dst[1] += src[1];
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
                        ),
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
            if has_mutable_instrument {
                render_mutable_instrument_chunk(
                    MutableInstrumentChunkContext {
                        revision: &self.revision,
                        midi: crate::session_inventory::EffectiveSessionMidi::new(
                            self.revision.session(),
                            self.midi_admission.as_ref(),
                        ),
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
                        daw: None,
                    },
                    index,
                    generator,
                    None,
                )?;
                self.source_effects.stage_effect_notes(
                    index,
                    &mut self.device_chains[index],
                    &self.analytic_state.mutable_events,
                    generator.len(),
                )?;
            }
            for release in &self.scratch.releases[first_release..release_end] {
                let remaining = release.end_frame().saturating_sub(ctx.performance_frame);
                let frames = count.min(usize::try_from(remaining).unwrap_or(usize::MAX));
                render_release_raw(
                    release,
                    self.revision.arrangement().shared_contexts(),
                    &self.analytic_state.retained_contexts,
                    &self.analytic_state.analytic_continuations,
                    ctx.performance_frame,
                    true,
                    &mut generator[..frames],
                )?;
            }
            has_generator
        } else {
            let track = &self.revision.arrangement().tracks()[index];
            if let Some(input) = inputs.live_audio.filter(|input| {
                input.track == route.id
                    && Self::track_monitors_live_audio_for(
                        track,
                        route.owner,
                        ctx.arrangement_frame,
                        false,
                    )
            }) {
                audio.copy_from_slice(&input.frames[ctx.frame_offset..ctx.frame_offset + count]);
            } else {
                audio.fill([0.0; 2]);
            }
            false
        };
        let compensation = self
            .compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let track = &self.revision.arrangement().tracks()[index];
        let source_input_edge = compensation.graph.tracks[index].source_input;
        let audio_merge_edge = compensation.graph.tracks[index].audio_merge;
        let generator_merge_edge = compensation.graph.tracks[index].generator_merge;
        compensation
            .edge_block(source_input_edge, audio)
            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        if ctx.has_routed_input[index] {
            add_main_track(audio, &self.scratch.resident_sources[index][..count]);
        }
        track.apply_instrument_input_gain(audio);
        if self.telemetry.device_metering {
            track.instrument_meter.observe_input(audio);
        }
        compensation
            .edge_block(audio_merge_edge, audio)
            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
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
        Ok(())
    }

    pub(in super::super) fn stage_parallel_track_task<P: MediaPages + ?Sized>(
        &mut self,
        index: usize,
        ctx: &RouteBlockContext<'_>,
        scratch: &mut RouteBlockScratch,
        mut pages: Option<&mut P>,
        exec: &mut dyn crate::wave_executor::WaveExecutor,
        inputs: RenderBlockInputs<'_>,
    ) -> Result<usize, SessionPlaybackError> {
        let count = ctx.count;
        let work_start = self.telemetry.render_work.track(index);
        let mut arrivals = [crate::wave_executor::WaveStageArrival::default();
            crate::wave_executor::MAX_WAVE_STAGES];
        let device_count = {
            let Some(compensation) = self.compensation.as_ref() else {
                self.telemetry.render_work.finish(work_start);
                return Err(SessionPlaybackError::DeviceRuntime);
            };
            let devices = &compensation.graph.tracks[index].devices;
            for (s, &node) in devices.iter().enumerate() {
                let planned = &compensation.graph.plan.nodes()[node];
                arrivals[s] = crate::wave_executor::WaveStageArrival {
                    input_delay: planned.input_arrival_frames,
                    output_delay: planned.output_arrival_frames,
                };
            }
            devices.len()
        };

        let moved = std::mem::replace(
            &mut self.device_chains[index],
            hex_lattice::NativeRuntimeChain::empty(),
        );
        let mut prep_err: Option<SessionPlaybackError> = None;
        let generator = &mut scratch.generator[..count];
        let fallback = &mut scratch.audio[..count];
        let stage_res = exec.stage_task_in_place(
            fallback,
            crate::wave_executor::WaveSlotSpec {
                owner_index: index,
                chain: moved,
                frame_offset: ctx.frame_offset,
                stage_start: 0,
                stage_end: device_count,
                compensated: true,
                stage_arrivals: &arrivals[..device_count],
            },
            &mut |audio| match self.prepare_parallel_track_audio(
                index,
                ctx,
                audio,
                generator,
                pages.as_deref_mut(),
                inputs,
            ) {
                Ok(()) => true,
                Err(err) => {
                    prep_err = Some(err);
                    false
                }
            },
        );
        self.telemetry.render_work.finish(work_start);
        match stage_res {
            Ok(slot) => Ok(slot),
            Err(returned) => {
                self.device_chains[index] = returned;
                Err(prep_err.unwrap_or(SessionPlaybackError::DeviceRuntime))
            }
        }
    }

    pub(super) fn stage_parallel_return_task(
        &mut self,
        index: usize,
        ctx: &RouteBlockContext<'_>,
        exec: &mut dyn crate::wave_executor::WaveExecutor,
        return_written_mask: &mut u64,
    ) -> Result<usize, SessionPlaybackError> {
        if index < 64 && (*return_written_mask & (1_u64 << index)) == 0 {
            self.scratch.returns[index][..ctx.count].fill([0.0; 2]);
            *return_written_mask |= 1_u64 << index;
        }
        let mut arrivals = [crate::wave_executor::WaveStageArrival::default();
            crate::wave_executor::MAX_WAVE_STAGES];
        let device_count = {
            let compensation = self
                .compensation
                .as_ref()
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let devices = &compensation.graph.returns[index].devices;
            for (s, &node) in devices.iter().enumerate() {
                let planned = &compensation.graph.plan.nodes()[node];
                arrivals[s] = crate::wave_executor::WaveStageArrival {
                    input_delay: planned.input_arrival_frames,
                    output_delay: planned.output_arrival_frames,
                };
            }
            devices.len()
        };
        let moved = std::mem::replace(
            &mut self.return_chains[index],
            hex_lattice::NativeRuntimeChain::empty(),
        );
        let owner_index = self.device_chains.len() + index;
        match exec.push_task(
            &self.scratch.returns[index][..ctx.count],
            crate::wave_executor::WaveSlotSpec {
                owner_index,
                chain: moved,
                frame_offset: ctx.frame_offset,
                stage_start: 0,
                stage_end: device_count,
                compensated: true,
                stage_arrivals: &arrivals[..device_count],
            },
        ) {
            Ok(slot) => Ok(slot),
            Err(returned) => {
                self.return_chains[index] = returned;
                Err(SessionPlaybackError::DeviceRuntime)
            }
        }
    }

    pub(in super::super) fn reclaim_parallel_wave_owner(
        &mut self,
        slot: usize,
        owner: crate::signal_graph::Owner,
        ctx: &RouteBlockContext<'_>,
        io: &mut RouteBlockWaveIo<'_, '_, '_, '_, '_>,
        wave_err: &mut Option<SessionPlaybackError>,
    ) {
        let scratch = &mut *io.scratch;
        let capture = &mut *io.capture;
        let wave = &mut *io.wave;
        let return_written_mask = &mut *io.return_written_mask;
        let count = ctx.count;
        match owner {
            crate::signal_graph::Owner::Track(index) => {
                let Some(exec) = wave.as_deref_mut() else {
                    if wave_err.is_none() {
                        *wave_err = Some(SessionPlaybackError::DeviceRuntime);
                    }
                    return;
                };
                // Topological waves guarantee all Group inputs from earlier waves have
                // already been consumed during staging, so reclaiming directly into
                // `resident_source_scratch[index]` eliminates a full scratch copy.
                let (owner_index, chain, err) =
                    exec.reclaim_task(slot, &mut self.scratch.resident_sources[index][..count]);
                self.device_chains[owner_index] = chain;
                if wave_err.is_some() {
                    return;
                }
                if let Some(err) = err {
                    *wave_err = Some(SessionPlaybackError::from_wave_task(err));
                    return;
                }
                let work_start = self.telemetry.render_work.track(index);
                let res = self.finish_compensated_track_block(
                    index,
                    ctx,
                    scratch,
                    true,
                    capture,
                    return_written_mask,
                );
                self.telemetry.render_work.finish(work_start);
                if let Err(err) = res {
                    *wave_err = Some(err);
                }
            }
            crate::signal_graph::Owner::Return(index) => {
                let Some(exec) = wave.as_deref_mut() else {
                    if wave_err.is_none() {
                        *wave_err = Some(SessionPlaybackError::DeviceRuntime);
                    }
                    return;
                };
                let has_feeds = self.compensation.as_ref().is_some_and(|c| {
                    let ret = &c.graph.returns[index];
                    !ret.feeds.is_empty() || !ret.audio_feeds.is_empty()
                });
                let (_, chain, err) = if has_feeds {
                    exec.reclaim_task(slot, &mut scratch.send[..count])
                } else {
                    exec.reclaim_task(slot, &mut self.scratch.returns[index][..count])
                };
                self.return_chains[index] = chain;
                if wave_err.is_some() {
                    return;
                }
                if let Some(err) = err {
                    *wave_err = Some(SessionPlaybackError::from_wave_task(err));
                    return;
                }
                let work_start = self.telemetry.render_work.return_bus(index);
                let res = if has_feeds {
                    self.finish_compensated_return_from_send_buf(
                        index,
                        ctx,
                        scratch,
                        capture,
                        return_written_mask,
                    )
                } else {
                    self.finish_compensated_return_in_place(index, ctx, capture)
                };
                self.telemetry.render_work.finish(work_start);
                if let Err(err) = res {
                    *wave_err = Some(err);
                }
            }
        }
    }
}
