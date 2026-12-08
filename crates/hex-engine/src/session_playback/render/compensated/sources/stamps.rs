//! Native origin windows and compensated transport stamp ring population.
use super::*;

impl SessionPlayback {
    /// Return the contiguous running history available to independent stages.
    /// A long delay on another track, such as a VST3 bridge, does not enlarge
    /// the native batching window or exclude tracks with shorter arrivals.
    pub(in crate::session_playback::render) fn prepare_native_origin_window(
        &self,
        performance_frame: u64,
        arrangement_frame: u64,
        loop_pass: u64,
        stamps: &mut [Option<TransportStamp>],
    ) -> Result<Option<u32>, SessionPlaybackError> {
        let Some(compensation) = self.compensation.as_ref() else {
            return Ok(None);
        };
        if !compensation.graph.independent_main_routes()
            || self.tails.output_scratch.iter().any(|active| *active)
            || self
                .return_effect_tails
                .slots()
                .iter()
                .flatten()
                .any(|tail| tail.output_active)
        {
            return Ok(None);
        }
        let lookback = compensation.graph.main_latency().min(256);
        let history_frames = (0..lookback)
            .take_while(|&delay| {
                compensation
                    .delays
                    .stamp_at_delay(delay)
                    .is_some_and(|stamp| stamp.transport_is_running)
            })
            .count() as u32;
        for (offset, stamp) in stamps.iter_mut().enumerate() {
            let performance = performance_frame
                .checked_add(offset as u64)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            let arrangement = arrangement_frame
                .checked_add(offset as u64)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            *stamp = Some(self.compensated_stamp(performance, arrangement, loop_pass)?);
        }
        Ok(Some(history_frames))
    }

    pub(in super::super) fn compensated_stamp(
        &self,
        performance_frame: u64,
        arrangement_frame: u64,
        loop_pass: u64,
    ) -> Result<TransportStamp, SessionPlaybackError> {
        let session = self.revision.session();
        let timing = timing_view_for(session, self.periodic_tempo(), self.clocks.anchor);
        let beat = timing
            .frame_to_beat(performance_frame)
            .map_err(|_| SessionPlaybackError::TempoConversion)?;
        let arrangement_beat = session.timing().frame_to_beat(arrangement_frame).ok();
        Ok(TransportStamp {
            authored_clock_epoch: Some(self.clocks.authored_epoch),
            tempo_micro_bpm: timing.micro_bpm_at_frame(performance_frame).ok(),
            performance_frame,
            transport_is_running: self.clocks.playing,
            arrangement_frame,
            loop_pass,
            performance_beat_raw: beat.raw(),
            arrangement_beat_raw: arrangement_beat.map(hex_project::BeatTime::raw),
            meter: arrangement_beat.map(|beat| session.meter_map().meter_at(beat)),
            cycle_beats_raw: self
                .periodic_tempo_at(arrangement_frame)
                .map(|cycle| cycle.beat_range_raw()),
        })
    }

    /// Prepare the upcoming block's transport stamps either as an O(1) affine
    /// `IncomingStamps::Uniform` run (when canonical-aligned within a single
    /// constant-tempo segment and constant meter) or as a materialized slice in
    /// `out`.
    pub(in crate::session_playback::render) fn try_uniform_stamps_run(
        &self,
        performance_frame: u64,
        arrangement_frame: u64,
        loop_pass: u64,
        count: usize,
    ) -> Result<Option<UniformStampRun>, SessionPlaybackError> {
        if count == 0 {
            return Ok(None);
        }
        performance_frame
            .checked_add((count - 1) as u64)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        arrangement_frame
            .checked_add((count - 1) as u64)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        let session = self.revision.session();
        let cycle_first = self
            .periodic_tempo_at(arrangement_frame)
            .map(|cycle| cycle.beat_range_raw());
        let cycle_last = self
            .periodic_tempo_at(arrangement_frame + (count - 1) as u64)
            .map(|cycle| cycle.beat_range_raw());
        if cycle_first == cycle_last && self.clocks.anchor.is_none() {
            let meter_map = session.meter_map();
            if meter_map.points().len() <= 1
                && let Some((arr_micro_bpm, beats)) = session
                    .timing()
                    .single_constant_tempo_beat_formula(arrangement_frame, count)
            {
                let timing = timing_view_for(session, self.periodic_tempo(), self.clocks.anchor);
                let perf =
                    if self.periodic_tempo().is_none() && performance_frame == arrangement_frame {
                        Some((arr_micro_bpm, beats))
                    } else {
                        timing.single_constant_tempo_beat_formula(performance_frame, count)
                    };
                if let Some((micro_bpm, perf_beats)) = perf
                    && perf_beats.factor_u64 == beats.factor_u64
                    && perf_beats.step_q == beats.step_q
                    && perf_beats.step_r == beats.step_r
                {
                    let meter = meter_map.meter_at(hex_project::BeatTime::ZERO);
                    return Ok(Some(UniformStampRun {
                        len: count,
                        authored_clock_epoch: Some(self.clocks.authored_epoch),
                        tempo_micro_bpm: micro_bpm,
                        transport_is_running: self.clocks.playing,
                        meter,
                        cycle_beats_raw: cycle_first,
                        loop_pass,
                        start_frame: arrangement_frame,
                        beats,
                        start_perf_frame: performance_frame,
                        perf_base_q: perf_beats.base_q,
                        perf_base_r: perf_beats.base_r,
                    }));
                }
            }
        }
        Ok(None)
    }

    pub(in crate::session_playback::render) fn fill_compensated_stamps_incoming<'a>(
        &self,
        performance_frame: u64,
        arrangement_frame: u64,
        loop_pass: u64,
        out: &'a mut [Option<TransportStamp>],
        arr_beats: &mut [hex_project::BeatTime; 256],
        perf_beats: &mut [hex_project::BeatTime; 256],
    ) -> Result<(IncomingStamps<'a>, Option<IncomingStampSummary>), SessionPlaybackError> {
        let count = out.len();
        if count == 0 {
            return Ok((IncomingStamps::Slice(out), None));
        }
        if count <= 256
            && let Some(run) =
                self.try_uniform_stamps_run(performance_frame, arrangement_frame, loop_pass, count)?
        {
            return Ok((IncomingStamps::Uniform(run), Some(run.summary())));
        }
        let summary = self.fill_compensated_stamps(
            performance_frame,
            arrangement_frame,
            loop_pass,
            out,
            arr_beats,
            perf_beats,
        )?;
        Ok((IncomingStamps::Slice(out), summary))
    }

    pub(in crate::session_playback::render) fn fill_compensated_stamps(
        &self,
        performance_frame: u64,
        arrangement_frame: u64,
        loop_pass: u64,
        out: &mut [Option<TransportStamp>],
        arr_beats: &mut [hex_project::BeatTime; 256],
        perf_beats: &mut [hex_project::BeatTime; 256],
    ) -> Result<Option<IncomingStampSummary>, SessionPlaybackError> {
        let count = out.len();
        if count == 0 {
            return Ok(None);
        }
        performance_frame
            .checked_add((count - 1) as u64)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        arrangement_frame
            .checked_add((count - 1) as u64)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        let session = self.revision.session();
        let cycle_first = self
            .periodic_tempo_at(arrangement_frame)
            .map(|cycle| cycle.beat_range_raw());
        let cycle_last = self
            .periodic_tempo_at(arrangement_frame + (count - 1) as u64)
            .map(|cycle| cycle.beat_range_raw());
        if count <= 256 && cycle_first == cycle_last {
            let canonical_aligned = self.periodic_tempo().is_none()
                && self.clocks.anchor.is_none()
                && performance_frame == arrangement_frame;
            if canonical_aligned {
                if let Some(summary) = self.fill_canonical_constant_stamps(
                    arrangement_frame,
                    loop_pass,
                    cycle_first,
                    out,
                    &mut arr_beats[..count],
                ) {
                    return Ok(Some(summary));
                }
            } else {
                let timing = timing_view_for(session, self.periodic_tempo(), self.clocks.anchor);
                if let Some(micro_bpm) =
                    timing.fill_constant_range_beats(performance_frame, &mut perf_beats[..count])
                    && session
                        .timing()
                        .fill_constant_segment_beats(arrangement_frame, &mut arr_beats[..count])
                        .is_some()
                {
                    let meter_map = session.meter_map();
                    let constant_meter =
                        (meter_map.points().len() <= 1).then(|| meter_map.meter_at(arr_beats[0]));
                    let epoch = Some(self.clocks.authored_epoch);
                    let playing = self.clocks.playing;
                    for (i, slot) in out.iter_mut().enumerate() {
                        let arr_beat = arr_beats[i];
                        let meter = constant_meter.unwrap_or_else(|| meter_map.meter_at(arr_beat));
                        *slot = Some(TransportStamp {
                            authored_clock_epoch: epoch,
                            tempo_micro_bpm: Some(micro_bpm),
                            performance_frame: performance_frame + i as u64,
                            transport_is_running: playing,
                            arrangement_frame: arrangement_frame + i as u64,
                            loop_pass,
                            performance_beat_raw: perf_beats[i].raw(),
                            arrangement_beat_raw: Some(arr_beat.raw()),
                            meter: Some(meter),
                            cycle_beats_raw: cycle_first,
                        });
                    }
                    return Ok(Some(IncomingStampSummary {
                        transport_is_running: playing,
                        constant_tempo_micro_bpm: Some(micro_bpm),
                        contiguous_running: playing,
                        monotonic_arr_beats: true,
                    }));
                }
            }
        }
        for (offset, slot) in out.iter_mut().enumerate() {
            let perf = performance_frame + offset as u64;
            let arr = arrangement_frame + offset as u64;
            *slot = Some(self.compensated_stamp(perf, arr, loop_pass)?);
        }
        Ok(None)
    }

    fn fill_canonical_constant_stamps(
        &self,
        arrangement_frame: u64,
        loop_pass: u64,
        cycle_first: Option<(u64, u64)>,
        out: &mut [Option<TransportStamp>],
        arr_beats: &mut [hex_project::BeatTime],
    ) -> Option<IncomingStampSummary> {
        let session = self.revision.session();
        let micro_bpm = session
            .timing()
            .fill_constant_segment_beats(arrangement_frame, arr_beats)?;
        let meter_map = session.meter_map();
        let constant_meter =
            (meter_map.points().len() <= 1).then(|| meter_map.meter_at(arr_beats[0]));
        let epoch = Some(self.clocks.authored_epoch);
        let playing = self.clocks.playing;
        let mut frame = arrangement_frame;
        for (slot, &arr_beat) in out.iter_mut().zip(arr_beats.iter()) {
            let beat_raw = arr_beat.raw();
            let meter = constant_meter.unwrap_or_else(|| meter_map.meter_at(arr_beat));
            *slot = Some(TransportStamp {
                authored_clock_epoch: epoch,
                tempo_micro_bpm: Some(micro_bpm),
                performance_frame: frame,
                transport_is_running: playing,
                arrangement_frame: frame,
                loop_pass,
                performance_beat_raw: beat_raw,
                arrangement_beat_raw: Some(beat_raw),
                meter: Some(meter),
                cycle_beats_raw: cycle_first,
            });
            frame += 1;
        }
        Some(IncomingStampSummary {
            transport_is_running: playing,
            constant_tempo_micro_bpm: Some(micro_bpm),
            contiguous_running: playing,
            monotonic_arr_beats: true,
        })
    }

    /// Append a stamp immediately before consuming that frame. Pre-pushing
    /// a whole window could overwrite the bounded delay history.
    pub(in crate::session_playback::render) fn push_compensated_stamp(
        &mut self,
        performance_frame: u64,
        arrangement_frame: u64,
        loop_pass: u64,
    ) -> Result<(), SessionPlaybackError> {
        let stamp = self.compensated_stamp(performance_frame, arrangement_frame, loop_pass)?;
        self.push_stamp(stamp)
    }

    pub(in super::super) fn push_stamp(
        &mut self,
        stamp: TransportStamp,
    ) -> Result<(), SessionPlaybackError> {
        self.compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?
            .delays
            .push_transport_stamp(stamp)
            .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
        Ok(())
    }
}
