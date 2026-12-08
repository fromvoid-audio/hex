//! Eligibility validation and arrival-table precomputation for pipelined wave execution.

use super::*;

pub(super) struct PipelinedWavePlan {
    pub(super) track_count: usize,
    pub(super) return_count: usize,
    pub(super) pipeline_hist: crate::compensation::UniformStampRun,
    pub(super) region: Option<LoopRegion>,
    pub(super) main_lag: usize,
    pub(super) hist_max_len: usize,
    pub(super) observed_tracks: [bool; MAX_WAVE_TASKS],
    pub(super) fast_resident_track: [bool; MAX_WAVE_TASKS],
    pub(super) track_device_counts: [usize; MAX_WAVE_TASKS],
    pub(super) track_arrivals: [[WaveStageArrival; MAX_WAVE_STAGES]; MAX_WAVE_TASKS],
    pub(super) return_device_counts: [usize; 64],
    pub(super) return_arrivals: [[WaveStageArrival; MAX_WAVE_STAGES]; 64],
    pub(super) main_arrivals: [WaveStageArrival; MAX_WAVE_STAGES],
    pub(super) main_device_count: usize,
}

impl SessionPlayback {
    pub(super) fn plan_pipelined_wave<const BLOCK_FRAMES: usize, const WIDE: bool>(
        &self,
        planned_blocks: usize,
        inputs: RenderBlockInputs<'_>,
        observer: Option<&crate::NodeSignalObserver<'_>>,
        exec: &dyn crate::wave_executor::WaveExecutor,
    ) -> Result<Option<PipelinedWavePlan>, SessionPlaybackError> {
        if planned_blocks < MIN_PIPELINED_BLOCKS {
            return Ok(None);
        }
        if exec.worker_count() == 0
            || exec.slot_capacity() == 0
            || exec.max_wave_frames() < BLOCK_FRAMES
        {
            return Ok(None);
        }
        if observer.is_some_and(|obs| obs.observes_owner(crate::ProcessorChainOwner::Main))
            || inputs.live_audio.is_some()
            || inputs.sources.is_some()
            || self.live_input.computer_keyboard.is_some()
            || self.source_input_receiver().is_some()
            || !self.scratch.releases.is_empty()
            || self.tails.group_limit != 0
            || self
                .scratch
                .routes
                .iter()
                .any(|route| route.audio_release.is_some())
            || native_parameter_input::has_active_processing(
                &self.native_input.native_parameter_state,
                &self.native_input.live_native_input,
            )
            || self.scratch.mixer_recording.is_active()
            || self.return_effect_tails.slots().iter().any(Option::is_some)
            || self
                .aux_routers
                .processor_midi_router
                .as_deref()
                .is_some_and(|pm| pm.has_pending_releases())
            || !self.can_block_compensated_route(WAVE_MAX_FRAMES)
        {
            return Ok(None);
        }

        let mut observed_tracks = [false; MAX_WAVE_TASKS];
        let (track_count, return_count, horizon, pipeline_hist) = {
            let Some(compensation) = self.compensation.as_ref() else {
                return Ok(None);
            };
            if compensation.graph.has_group_outputs() {
                return Ok(None);
            }
            let waves = compensation.graph.owner_waves();
            if waves.is_empty() || waves.len() > 2 {
                return Ok(None);
            }
            let horizon = compensation.horizon();
            if compensation.delays.running_stamp_streak() < horizon {
                return Ok(None);
            }
            let horizon_usize = usize::try_from(horizon).unwrap_or(usize::MAX);
            let Some(hist) = compensation
                .delays
                .pure_uniform_history()
                .filter(|run| run.len >= horizon_usize.max(1))
            else {
                return Ok(None);
            };
            let track_count = self.scratch.routes.len();
            let return_count = self.scratch.returns.len();
            if track_count == 0
                || track_count != compensation.graph.tracks.len()
                || return_count != compensation.graph.returns.len()
                || return_count > 64
            {
                return Ok(None);
            }
            let main_devices = &compensation.graph.main_devices;
            if main_devices.is_empty()
                || main_devices.len() > MAX_WAVE_STAGES
                || self.main_chain.len() != main_devices.len()
                || self.main_chain.foreign_bindings().next().is_some()
                || main_devices.iter().any(|&node| {
                    let planned = &compensation.graph.plan.nodes()[node];
                    compensation.graph.stage_has_key(node)
                        || planned.input_arrival_frames > horizon
                        || planned.output_arrival_frames > horizon
                })
            {
                return Ok(None);
            }
            // Validate Wave 0 (all Tracks) and optional Wave 1 (all Returns).
            let mut wave0_tracks = 0usize;
            let mut observed_track_count = 0usize;
            for &owner in &compensation.graph.owner_order[waves[0].start..waves[0].end] {
                let crate::signal_graph::Owner::Track(index) = owner else {
                    return Ok(None);
                };
                if index >= MAX_WAVE_TASKS {
                    return Ok(None);
                }
                let track = &self.revision.arrangement().tracks()[index];
                let t_graph = &compensation.graph.tracks[index];
                if !matches!(
                    t_graph.output,
                    crate::signal_graph::TrackOutput::Main { .. }
                ) || !t_graph.audio_feeds.is_empty()
                    || track.instrument_position() != 0
                    || track.foreign_instrument.is_some()
                    || self.source_effects.has_chain(index)
                    || self
                        .aux_routers
                        .processor_midi_router
                        .as_deref()
                        .is_some_and(|pm| pm.participates_in_routing(index))
                    || t_graph.devices.is_empty()
                    || t_graph.devices.len() > MAX_WAVE_STAGES
                    || self.device_chains[index]
                        .foreign_bindings()
                        .next()
                        .is_some()
                    || t_graph.devices.iter().any(|&node| {
                        let planned = &compensation.graph.plan.nodes()[node];
                        compensation.graph.stage_has_key(node)
                            || planned.input_arrival_frames > horizon
                            || planned.output_arrival_frames > horizon
                    })
                {
                    return Ok(None);
                }
                let track_id = self.scratch.routes[index].id.value();
                if observer.is_some_and(|obs| {
                    obs.observes_owner(crate::ProcessorChainOwner::Track(track_id))
                }) {
                    if WIDE {
                        return Ok(None);
                    }
                    observed_tracks[index] = true;
                    observed_track_count += 1;
                }
                wave0_tracks += 1;
            }
            if wave0_tracks != track_count || observed_track_count == track_count {
                return Ok(None);
            }
            let mut wave1_returns = 0usize;
            if waves.len() == 2 {
                for &owner in &compensation.graph.owner_order[waves[1].start..waves[1].end] {
                    let crate::signal_graph::Owner::Return(index) = owner else {
                        return Ok(None);
                    };
                    let bus_id = self.revision.arrangement().return_buses()[index].id.value();
                    if observer.is_some_and(|obs| {
                        obs.observes_owner(crate::ProcessorChainOwner::Return(bus_id))
                    }) {
                        return Ok(None);
                    }
                    let r_graph = &compensation.graph.returns[index];
                    if !r_graph.feeds.is_empty()
                        || !r_graph.audio_feeds.is_empty()
                        || r_graph.devices.is_empty()
                        || r_graph.devices.len() > MAX_WAVE_STAGES
                        || self.return_chains[index]
                            .foreign_bindings()
                            .next()
                            .is_some()
                        || r_graph.devices.iter().any(|&node| {
                            let planned = &compensation.graph.plan.nodes()[node];
                            compensation.graph.stage_has_key(node)
                                || planned.input_arrival_frames > horizon
                                || planned.output_arrival_frames > horizon
                        })
                    {
                        return Ok(None);
                    }
                    wave1_returns += 1;
                }
            }
            if wave1_returns != return_count {
                return Ok(None);
            }
            let total_tasks = (track_count - observed_track_count) + return_count + 1;
            if total_tasks > exec.slot_capacity().min(MAX_WAVE_TASKS) {
                return Ok(None);
            }
            (track_count, return_count, horizon, hist)
        };

        let region = self.active_loop_region();
        let main_lag = if return_count > 0 { 2usize } else { 1usize };
        let hist_max_len = usize::try_from(horizon)
            .unwrap_or(0)
            .saturating_add(main_lag * BLOCK_FRAMES + 1);

        // Precompute per-track fast-resident eligibility and stage arrival tables
        // once per multi-block batch (zero heap allocation).
        let mut fast_resident_track = [false; MAX_WAVE_TASKS];
        let mut track_device_counts = [0usize; MAX_WAVE_TASKS];
        let mut track_arrivals = [[WaveStageArrival::default(); MAX_WAVE_STAGES]; MAX_WAVE_TASKS];
        let mut return_device_counts = [0usize; 64];
        let mut return_arrivals = [[WaveStageArrival::default(); MAX_WAVE_STAGES]; 64];
        let mut main_arrivals = [WaveStageArrival::default(); MAX_WAVE_STAGES];
        let main_device_count = {
            let compensation = self
                .compensation
                .as_ref()
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let arr_tracks = self.revision.arrangement().tracks();
            for index in 0..track_count {
                let devices = &compensation.graph.tracks[index].devices;
                track_device_counts[index] = devices.len();
                for (s, &node) in devices.iter().enumerate() {
                    let planned = &compensation.graph.plan.nodes()[node];
                    track_arrivals[index][s] = WaveStageArrival {
                        input_delay: planned.input_arrival_frames,
                        output_delay: planned.output_arrival_frames,
                    };
                }
                let track = &arr_tracks[index];
                let t_graph = &compensation.graph.tracks[index];
                let has_mutable = self
                    .mutable_instruments
                    .get(index)
                    .and_then(Option::as_ref)
                    .is_some();
                fast_resident_track[index] =
                    matches!(self.scratch.routes[index].owner, RouteOwner::Arrangement)
                        && track.instrument.is_none()
                        && track.midi_source_index.is_none()
                        && !has_mutable
                        && !self.revision.source_routing().is_shared(index)
                        && t_graph.generator_merge.is_none()
                        && !self.telemetry.device_metering;
            }
            for index in 0..return_count {
                let devices = &compensation.graph.returns[index].devices;
                return_device_counts[index] = devices.len();
                for (s, &node) in devices.iter().enumerate() {
                    let planned = &compensation.graph.plan.nodes()[node];
                    return_arrivals[index][s] = WaveStageArrival {
                        input_delay: planned.input_arrival_frames,
                        output_delay: planned.output_arrival_frames,
                    };
                }
            }
            for (s, &node) in compensation.graph.main_devices.iter().enumerate() {
                let planned = &compensation.graph.plan.nodes()[node];
                main_arrivals[s] = WaveStageArrival {
                    input_delay: planned.input_arrival_frames,
                    output_delay: planned.output_arrival_frames,
                };
            }
            if WIDE && (return_count > MAX_WIDE_RETURNS || region.is_some()) {
                return Ok(None);
            }
            if WIDE && fast_resident_track[..track_count].iter().any(|&ok| !ok) {
                return Ok(None);
            }
            compensation.graph.main_devices.len()
        };
        Ok(Some(PipelinedWavePlan {
            track_count,
            return_count,
            pipeline_hist,
            region,
            main_lag,
            hist_max_len,
            observed_tracks,
            fast_resident_track,
            track_device_counts,
            track_arrivals,
            return_device_counts,
            return_arrivals,
            main_arrivals,
            main_device_count,
        }))
    }
}
