//! Control-prepared periodic Session tempo cycle metadata and borrowed views.
use super::*;

/// Control-prepared cycle metadata for Session time over an enabled
/// Arrangement loop. It owns only scalar boundaries; the canonical map remains
/// owned by the immutable prepared revision and is borrowed through `view`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PreparedPeriodicSessionTempo {
    pub(super) start_frame: u64,
    pub(super) end_frame: u64,
    pub(super) start_beat: BeatTime,
    pub(super) end_beat: BeatTime,
    pub(super) frame_period: u64,
    pub(super) beat_period: u64,
    pub(super) admitted_max_micro_bpm: u64,
}

impl PreparedPeriodicSessionTempo {
    pub(crate) fn prepare(
        map: &PreparedTempoMap,
        loop_region: LoopRegion,
    ) -> Result<Self, PreparedTempoError> {
        if !loop_region.enabled() || loop_region.end() <= loop_region.start() {
            return Err(PreparedTempoError::InvalidLoop(
                "session tempo loop must have positive frame length",
            ));
        }
        let start_frame = loop_region.start();
        let end_frame = loop_region.end();
        let start_beat = map.frame_to_beat(start_frame)?;
        let end_beat = map.frame_to_beat(end_frame)?;
        let frame_period =
            end_frame
                .checked_sub(start_frame)
                .ok_or(PreparedTempoError::InvalidLoop(
                    "session tempo loop frame range is invalid",
                ))?;
        let beat_period = end_beat
            .raw()
            .checked_sub(start_beat.raw())
            .filter(|period| *period > 0)
            .ok_or(PreparedTempoError::InvalidLoop(
                "session tempo loop beat period must be positive",
            ))?;
        if map.beat_to_frame(start_beat)? != start_frame
            || map.beat_to_frame(end_beat)? != end_frame
        {
            return Err(PreparedTempoError::InvalidLoop(
                "session tempo loop endpoints do not round-trip",
            ));
        }
        let factor = u128::from(map.sample_rate()) * 60_000_000;
        let numerator =
            u128::from(beat_period)
                .checked_mul(factor)
                .ok_or(PreparedTempoError::InvalidLoop(
                    "session tempo loop rate overflow",
                ))?;
        let denominator = u128::from(frame_period) << 32;
        let rate = numerator / denominator + u128::from(numerator % denominator != 0);
        // The same published source can also play a canonical first pass from
        // a cursor beyond the loop. Admit both reachable clocks on control;
        // this upper bound does not change the periodic mapping itself.
        let admitted_max_micro_bpm = u64::try_from(rate.max(u128::from(map.max_micro_bpm())))
            .map_err(|_| PreparedTempoError::InvalidLoop("session tempo loop rate overflow"))?;
        Ok(Self {
            start_frame,
            end_frame,
            start_beat,
            end_beat,
            frame_period,
            beat_period,
            admitted_max_micro_bpm,
        })
    }

    pub(crate) fn matches_region(self, region: LoopRegion) -> bool {
        region.enabled() && self.start_frame == region.start() && self.end_frame == region.end()
    }

    pub(crate) fn view<'a>(self, canonical: &'a PreparedTempoMap) -> PeriodicSessionTempoView<'a> {
        PeriodicSessionTempoView {
            canonical,
            cycle: self,
        }
    }

    pub(crate) const fn beat_range_raw(self) -> (u64, u64) {
        (self.start_beat.raw(), self.end_beat.raw())
    }

    #[cfg(test)]
    pub fn start_beat(self) -> BeatTime {
        self.start_beat
    }
    #[cfg(test)]
    pub fn end_beat(self) -> BeatTime {
        self.end_beat
    }
    #[cfg(test)]
    pub fn frame_period(self) -> u64 {
        self.frame_period
    }
    #[cfg(test)]
    pub fn beat_period(self) -> u64 {
        self.beat_period
    }
}

/// Borrowed conversion view: no self-reference, allocation, or Arc operation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PeriodicSessionTempoView<'a> {
    pub(super) canonical: &'a PreparedTempoMap,
    pub(super) cycle: PreparedPeriodicSessionTempo,
}

impl PeriodicSessionTempoView<'_> {
    pub(super) fn lift_raw(
        &self,
        cycles: u64,
        local_raw: u64,
    ) -> Result<BeatTime, PreparedTempoError> {
        let local_delta = local_raw.checked_sub(self.cycle.start_beat.raw()).ok_or(
            PreparedTempoError::FrameToBeat("periodic local beat precedes its loop"),
        )?;
        let offset = u128::from(cycles)
            .checked_mul(u128::from(self.cycle.beat_period))
            .and_then(|value| value.checked_add(u128::from(local_delta)))
            .ok_or(PreparedTempoError::FrameToBeat(
                "periodic session beat overflow",
            ))?;
        let raw = u128::from(self.cycle.start_beat.raw())
            .checked_add(offset)
            .ok_or(PreparedTempoError::FrameToBeat(
                "periodic session beat overflow",
            ))?;
        let raw = u64::try_from(raw).map_err(|_| {
            PreparedTempoError::FrameToBeat("periodic session beat exceeds the beat domain")
        })?;
        Ok(BeatTime::from_raw(raw))
    }

    fn periodic_frame(&self, beat: BeatTime) -> Result<u64, PreparedTempoError> {
        if beat < self.cycle.start_beat {
            return self.canonical.beat_to_frame(beat);
        }
        let delta = beat.raw().checked_sub(self.cycle.start_beat.raw()).ok_or(
            PreparedTempoError::BeatToFrame("periodic session beat precedes its loop"),
        )?;
        let cycles = delta / self.cycle.beat_period;
        let local_raw = self.cycle.start_beat.raw() + delta % self.cycle.beat_period;
        let local_frame = self
            .canonical
            .beat_to_frame(BeatTime::from_raw(local_raw))?;
        let local_offset = local_frame.checked_sub(self.cycle.start_frame).ok_or(
            PreparedTempoError::BeatToFrame("periodic session beat maps before its loop"),
        )?;
        let offset = cycles
            .checked_mul(self.cycle.frame_period)
            .and_then(|value| value.checked_add(local_offset))
            .ok_or(PreparedTempoError::BeatToFrame(
                "periodic session frame overflow",
            ))?;
        self.cycle
            .start_frame
            .checked_add(offset)
            .ok_or(PreparedTempoError::BeatToFrame(
                "periodic session frame overflow",
            ))
    }

    fn scoped_local_inverse(&self, frame: u64) -> Result<BeatTime, PreparedTempoError> {
        let candidate = self.canonical.frame_to_beat(frame);
        if let Ok(beat) = candidate
            && beat >= self.cycle.start_beat
            && beat < self.cycle.end_beat
        {
            return Ok(beat);
        }
        let lower = self.canonical.beat_lower_bound_for_frame(frame)?;
        let upper_frame = frame.checked_add(1).ok_or(PreparedTempoError::FrameToBeat(
            "periodic local frame overflow",
        ))?;
        let upper = self.canonical.beat_lower_bound_for_frame(upper_frame)?;
        let raw = lower.max(u128::from(self.cycle.start_beat.raw()));
        let raw = raw
            .min(upper.saturating_sub(1))
            .min(u128::from(self.cycle.end_beat.raw() - 1));
        let raw = u64::try_from(raw).map_err(|_| {
            PreparedTempoError::FrameToBeat("periodic local beat exceeds the beat domain")
        })?;
        let beat = BeatTime::from_raw(raw);
        if self.canonical.beat_to_frame(beat)? != frame {
            return Err(PreparedTempoError::FrameToBeat(
                "frame has no local beat in the periodic tempo segment",
            ));
        }
        Ok(beat)
    }
}

impl MidiTiming for PeriodicSessionTempoView<'_> {
    fn tempo_micro_bpm_at_frame(&self, frame: u64) -> Option<u32> {
        SessionBaseTimingView::Periodic(*self)
            .micro_bpm_at_frame(frame)
            .ok()
    }
    fn sample_rate(&self) -> u32 {
        self.canonical.sample_rate()
    }
    fn max_micro_bpm(&self) -> u64 {
        self.cycle.admitted_max_micro_bpm
    }
    fn beat_to_frame(&self, beat: BeatTime) -> Result<u64, PreparedTempoError> {
        self.periodic_frame(beat)
    }

    fn frame_to_beat(&self, frame: u64) -> Result<BeatTime, PreparedTempoError> {
        if frame < self.cycle.start_frame {
            return self.canonical.frame_to_beat(frame);
        }
        let elapsed = frame - self.cycle.start_frame;
        let cycles = elapsed / self.cycle.frame_period;
        let local_offset = elapsed % self.cycle.frame_period;
        let beat = if local_offset == 0 {
            self.cycle.start_beat
        } else {
            let local_frame = self.cycle.start_frame.checked_add(local_offset).ok_or(
                PreparedTempoError::FrameToBeat("periodic local frame overflow"),
            )?;
            self.scoped_local_inverse(local_frame)?
        };
        self.lift_raw(cycles, beat.raw())
    }

    fn beat_lower_bound_for_frame(&self, frame: u64) -> Result<u128, PreparedTempoError> {
        if frame <= self.cycle.start_frame {
            return self.canonical.beat_lower_bound_for_frame(frame);
        }
        let elapsed = frame - self.cycle.start_frame;
        let cycles = elapsed / self.cycle.frame_period;
        let local_offset = elapsed % self.cycle.frame_period;
        if local_offset == 0 {
            // Beats at the end of the preceding cycle may already round to
            // this seam. The canonical lower bound at E captures that tail.
            if cycles > 0 {
                let tail = self
                    .canonical
                    .beat_lower_bound_for_frame(self.cycle.end_frame)?;
                let tail = tail.max(u128::from(self.cycle.start_beat.raw()));
                if tail < u128::from(self.cycle.end_beat.raw()) {
                    let raw = u128::from(cycles - 1)
                        .checked_mul(u128::from(self.cycle.beat_period))
                        .and_then(|value| value.checked_add(tail))
                        .ok_or(PreparedTempoError::BeatLowerBound(
                            "periodic seam lower bound overflow",
                        ))?;
                    return Ok(raw.min(TempoMap::BEAT_RANGE_SENTINEL));
                }
            }
            let raw = u128::from(self.cycle.start_beat.raw())
                .checked_add(
                    u128::from(cycles)
                        .checked_mul(u128::from(self.cycle.beat_period))
                        .ok_or(PreparedTempoError::BeatLowerBound(
                            "periodic lower bound overflow",
                        ))?,
                )
                .ok_or(PreparedTempoError::BeatLowerBound(
                    "periodic lower bound overflow",
                ))?;
            return Ok(raw.min(TempoMap::BEAT_RANGE_SENTINEL));
        }
        let local_frame = self.cycle.start_frame.checked_add(local_offset).ok_or(
            PreparedTempoError::BeatLowerBound("periodic local frame overflow"),
        )?;
        let local = self
            .canonical
            .beat_lower_bound_for_frame(local_frame)?
            .max(u128::from(self.cycle.start_beat.raw()));
        if local >= u128::from(self.cycle.end_beat.raw()) {
            return Err(PreparedTempoError::BeatLowerBound(
                "periodic frame is not reached inside the loop cycle",
            ));
        }
        let raw = u128::from(self.cycle.start_beat.raw())
            .checked_add(
                u128::from(cycles)
                    .checked_mul(u128::from(self.cycle.beat_period))
                    .and_then(|value| {
                        value.checked_add(local - u128::from(self.cycle.start_beat.raw()))
                    })
                    .ok_or(PreparedTempoError::BeatLowerBound(
                        "periodic lower bound overflow",
                    ))?,
            )
            .ok_or(PreparedTempoError::BeatLowerBound(
                "periodic lower bound overflow",
            ))?;
        Ok(raw.min(TempoMap::BEAT_RANGE_SENTINEL))
    }
}
