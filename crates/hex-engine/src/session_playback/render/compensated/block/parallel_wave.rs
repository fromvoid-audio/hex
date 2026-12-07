//! Wave eligibility analysis, parallel task staging, execution, and reclamation
//! for steady-state compensated block routing.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WaveOwnerKind {
    Inline,
    PureNative,
    Hybrid,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StagedWaveMode {
    None,
    /// Single-pass pure-native wave currently waiting in `WaveExecutor` for reclamation.
    Parallel,
    /// Multi-pass hybrid wave whose staged owners have completed all effect stages
    /// into their scratch slices and only need post-fader/return finishing in order.
    HybridFinished,
}

pub(super) struct StagedWave {
    pub(super) slots: [Option<usize>; crate::wave_executor::MAX_WAVE_TASKS],
    pub(super) owners: [Option<crate::signal_graph::Owner>; crate::wave_executor::MAX_WAVE_TASKS],
    pub(super) mode: StagedWaveMode,
}

impl StagedWave {
    #[inline]
    pub(super) fn none() -> Self {
        Self {
            slots: [None; crate::wave_executor::MAX_WAVE_TASKS],
            owners: [None; crate::wave_executor::MAX_WAVE_TASKS],
            mode: StagedWaveMode::None,
        }
    }
}

pub(super) struct ParallelWaveCall<'a, P: MediaPages + ?Sized> {
    pub(super) owner_wave: crate::signal_graph::OwnerWave,
    pub(super) pages: Option<&'a mut P>,
    pub(super) inputs: RenderBlockInputs<'a>,
    pub(super) stage: ForeignRenderStage<'a>,
}

impl SessionPlayback {
    pub(super) fn try_execute_parallel_wave<P: MediaPages + ?Sized>(
        &mut self,
        ctx: &RouteBlockContext<'_>,
        call: ParallelWaveCall<'_, P>,
        io: &mut RouteBlockWaveIo<'_, '_, '_, '_, '_>,
    ) -> Result<StagedWave, SessionPlaybackError> {
        let ParallelWaveCall {
            owner_wave,
            mut pages,
            inputs,
            stage,
        } = call;
        let ForeignRenderStage { foreign, external } = stage;
        let observer = &*io.observer;
        let min_tasks = io
            .wave
            .as_deref()
            .map_or(crate::wave_executor::PARALLEL_WAVE_MIN_TASKS, |exec| {
                exec.min_parallel_tasks().max(2)
            });
        let mut staged = StagedWave::none();
        let wave_len = owner_wave.end - owner_wave.start;
        if !(min_tasks..=crate::wave_executor::MAX_WAVE_TASKS).contains(&wave_len) {
            return Ok(staged);
        }

        let mut kinds = [WaveOwnerKind::Inline; crate::wave_executor::MAX_WAVE_TASKS];
        let mut owners = [None; crate::wave_executor::MAX_WAVE_TASKS];
        let mut pure_count = 0usize;
        let mut hybrid_count = 0usize;
        let mut base_max_delay = 0usize;
        let mut high_delays = [0u32; crate::wave_executor::WAVE_CLOCK_HIGH_DELAY_WINDOWS];
        let mut high_delay_count = 0usize;
        let active_drag_owner = native_parameter_input::active_processing_owner(
            &self.native_input.native_parameter_state,
            &self.native_input.live_native_input,
        );
        let precompute = self.revision.wave_precompute;
        let mut wave_uses_external = false;
        {
            let compensation = self
                .compensation
                .as_ref()
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let base_limit_u32 = crate::wave_executor::WAVE_CLOCK_HISTORY_FRAMES as u32;
            let horizon = compensation.horizon();
            let check_stage_delays =
                |devices: &[usize],
                 high_delays: &mut [u32; crate::wave_executor::WAVE_CLOCK_HIGH_DELAY_WINDOWS],
                 high_delay_count: &mut usize,
                 base_max_delay: &mut usize|
                 -> bool {
                    let mut pending = [0u32; crate::wave_executor::MAX_WAVE_STAGES * 2];
                    let mut pending_len = 0usize;
                    let mut local_base = 0usize;
                    for &node in devices {
                        let planned = &compensation.graph.plan.nodes()[node];
                        for delay in [planned.input_arrival_frames, planned.output_arrival_frames] {
                            if delay > horizon {
                                return false;
                            }
                            if delay <= base_limit_u32 {
                                local_base = local_base.max(delay as usize);
                            } else if !high_delays[..*high_delay_count].contains(&delay)
                                && !pending[..pending_len].contains(&delay)
                            {
                                if *high_delay_count + pending_len >= high_delays.len() {
                                    return false;
                                }
                                pending[pending_len] = delay;
                                pending_len += 1;
                            }
                        }
                    }
                    for &delay in &pending[..pending_len] {
                        high_delays[*high_delay_count] = delay;
                        *high_delay_count += 1;
                    }
                    *base_max_delay = (*base_max_delay).max(local_base);
                    true
                };
            for local in 0..wave_len {
                let owner = if let Some(pm) = self.aux_routers.processor_midi_router.as_deref() {
                    *pm.owner_order
                        .get(owner_wave.start + local)
                        .ok_or(SessionPlaybackError::DeviceRuntime)?
                } else {
                    compensation.graph.owner_order[owner_wave.start + local]
                };
                match owner {
                    crate::signal_graph::Owner::Track(index) => {
                        let is_pure = precompute.track_static_eligible(index);
                        let is_hybrid = precompute.track_hybrid_eligible(index);
                        if (!is_pure && !is_hybrid)
                            || ctx.source_input_receiver == Some(index)
                            || self.source_effects.has_chain(index)
                            || (!ctx.playing
                                && self
                                    .mutable_instruments
                                    .get(index)
                                    .and_then(Option::as_ref)
                                    .is_some_and(|runtime| runtime.is_source_owner()))
                            || self
                                .aux_routers
                                .processor_midi_router
                                .as_deref()
                                .is_some_and(|pm| pm.participates_in_routing(index))
                        {
                            continue;
                        }
                        let route = self.scratch.routes[index];
                        let chain_owner = crate::ProcessorChainOwner::Track(route.id.value());
                        let dragged = match active_drag_owner {
                            Some(drag_owner) if drag_owner == chain_owner => true,
                            Some(crate::ProcessorChainOwner::Source(_)) => self
                                .mutable_instruments
                                .get(index)
                                .and_then(Option::as_ref)
                                .is_some(),
                            _ => false,
                        };
                        if dragged {
                            continue;
                        }
                        let observed = observer
                            .as_deref()
                            .is_some_and(|obs| obs.observes_owner(chain_owner));
                        if observed {
                            continue;
                        }
                        let keyboard_track = self
                            .live_input
                            .computer_keyboard
                            .as_ref()
                            .is_some_and(|kb| !kb.is_source_input() && kb.track() == route.id);
                        if keyboard_track {
                            continue;
                        }
                        let delays_ok = precompute.track_zero_delay(index)
                            || check_stage_delays(
                                &compensation.graph.tracks[index].devices,
                                &mut high_delays,
                                &mut high_delay_count,
                                &mut base_max_delay,
                            );
                        if delays_ok {
                            owners[local] = Some(owner);
                            if is_hybrid {
                                kinds[local] = WaveOwnerKind::Hybrid;
                                hybrid_count += 1;
                            } else {
                                kinds[local] = WaveOwnerKind::PureNative;
                                pure_count += 1;
                            }
                            if external.is_some() && precompute.track_has_scalar_automation(index) {
                                wave_uses_external = true;
                            }
                        }
                    }
                    crate::signal_graph::Owner::Return(index) => {
                        let is_pure = precompute.return_static_eligible(index);
                        let is_hybrid = precompute.return_hybrid_eligible(index);
                        if !is_pure && !is_hybrid {
                            continue;
                        }
                        let bus_id = self.revision.arrangement().return_buses()[index].id.value();
                        let chain_owner = crate::ProcessorChainOwner::Return(bus_id);
                        if active_drag_owner == Some(chain_owner) {
                            continue;
                        }
                        let observed = observer
                            .as_deref()
                            .is_some_and(|obs| obs.observes_owner(chain_owner));
                        if observed {
                            continue;
                        }
                        let delays_ok = precompute.return_zero_delay(index)
                            || check_stage_delays(
                                &compensation.graph.returns[index].devices,
                                &mut high_delays,
                                &mut high_delay_count,
                                &mut base_max_delay,
                            );
                        if delays_ok {
                            owners[local] = Some(owner);
                            if is_hybrid {
                                kinds[local] = WaveOwnerKind::Hybrid;
                                hybrid_count += 1;
                            } else {
                                kinds[local] = WaveOwnerKind::PureNative;
                                pure_count += 1;
                            }
                            if external.is_some() && precompute.return_has_scalar_automation(index)
                            {
                                wave_uses_external = true;
                            }
                        }
                    }
                }
            }
        }

        if pure_count + hybrid_count < min_tasks {
            return Ok(staged);
        }
        if hybrid_count > 0 {
            return self.execute_hybrid_parallel_wave(
                hybrid_wave::HybridWavePlan {
                    kinds,
                    owners,
                    wave_len,
                    min_tasks,
                    base_max_delay,
                    high_delays,
                    high_delay_count,
                    wave_uses_external,
                },
                ctx,
                pages,
                inputs,
                ForeignRenderStage { foreign, external },
                io,
            );
        }

        let scratch = &mut *io.scratch;
        let wave = &mut *io.wave;
        let return_written_mask = &mut *io.return_written_mask;
        let Some(exec) = wave.as_deref_mut() else {
            return Ok(staged);
        };
        let Some(clock_window) = exec.prepare_clock() else {
            return Ok(staged);
        };
        let Some(compensation) = self.compensation.as_ref() else {
            exec.finish_wave();
            return Err(SessionPlaybackError::DeviceRuntime);
        };
        clock_window.fill_from_compensated_delays(
            &compensation.delays,
            ctx.stamps,
            base_max_delay,
            &mut high_delays[..high_delay_count],
        );
        if wave_uses_external
            && let (Some(bindings), Some(external)) =
                (self.revision.scalar_automation.as_deref(), external)
        {
            clock_window.fill_external_automation(bindings, external, ctx.count);
        }

        let mut prep_err: Option<SessionPlaybackError> = None;
        for (local, &kind) in kinds.iter().enumerate().take(wave_len) {
            if kind != WaveOwnerKind::PureNative {
                continue;
            }
            let Some(owner) = owners[local] else {
                prep_err = Some(SessionPlaybackError::DeviceRuntime);
                break;
            };
            match owner {
                crate::signal_graph::Owner::Track(index) => {
                    match self.stage_parallel_track_task(
                        index,
                        ctx,
                        scratch,
                        pages.as_deref_mut(),
                        exec,
                        inputs,
                    ) {
                        Ok(slot) => {
                            staged.slots[local] = Some(slot);
                            staged.owners[local] = Some(owner);
                        }
                        Err(err) => {
                            prep_err = Some(err);
                            break;
                        }
                    }
                }
                crate::signal_graph::Owner::Return(index) => {
                    match self.stage_parallel_return_task(index, ctx, exec, return_written_mask) {
                        Ok(slot) => {
                            staged.slots[local] = Some(slot);
                            staged.owners[local] = Some(owner);
                        }
                        Err(err) => {
                            prep_err = Some(err);
                            break;
                        }
                    }
                }
            }
        }

        if let Some(err) = prep_err {
            let mut discard = [[0.0; 2]; 256];
            for local in 0..wave_len {
                if let Some(slot) = staged.slots[local] {
                    let (owner_index, chain, _) = exec.reclaim_task(slot, &mut discard[..1]);
                    match staged.owners[local] {
                        Some(crate::signal_graph::Owner::Track(_)) => {
                            self.device_chains[owner_index] = chain;
                        }
                        Some(crate::signal_graph::Owner::Return(index)) => {
                            self.return_chains[index] = chain;
                        }
                        None => {}
                    }
                }
            }
            exec.finish_wave();
            return Err(err);
        }

        exec.execute_staged();
        staged.mode = StagedWaveMode::Parallel;
        Ok(staged)
    }

    pub(super) fn prepare_parallel_track_audio<P: MediaPages + ?Sized>(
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
                    SourceStage::audio(self.aux_routers.browser_audition.voices.for_track(&route)),
                )?;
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
                    },
                    index,
                    generator,
                    None,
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

    pub(super) fn stage_parallel_track_task<P: MediaPages + ?Sized>(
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

    fn stage_parallel_return_task(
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

    pub(super) fn reclaim_parallel_wave_owner(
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
                if err.is_some() {
                    *wave_err = Some(SessionPlaybackError::Arrangement(
                        "native effect processing failed",
                    ));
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
                if err.is_some() {
                    *wave_err = Some(SessionPlaybackError::Arrangement(
                        "native effect processing failed",
                    ));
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
