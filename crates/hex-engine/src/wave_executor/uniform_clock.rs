//! Compact `Copy` uniform-tempo wave clock snapshot and stage clock view.

use hex_lattice::NativeInstrumentClock;
use std::num::NonZeroU64;

/// Compact `Copy` snapshot of a pure uniform-tempo [`WaveClockWindow`].
///
/// Allows offline worker pools to advance a cached uniform clock across
/// consecutive blocks with a single atomic frame delta (zero mutex locks,
/// zero `Arc` refcount bounces, zero heap allocations) while executing the
/// exact same beat/frame queries as [`WaveClockWindow`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaveUniformClock {
    pub(super) incoming_len: usize,
    pub(super) uniform_incoming: crate::compensation::UniformStampRun,
    pub(super) uniform_history: Option<crate::compensation::UniformStampRun>,
}

impl WaveUniformClock {
    /// Rebase an initially empty clock at a stage boundary. Only the consumed
    /// prefix is available as history, so earlier origins remain absent.
    pub(super) fn startup_window(&self, start: usize) -> Self {
        if start == 0 {
            return *self;
        }
        let remaining = self.incoming_len.saturating_sub(start);
        Self {
            incoming_len: remaining,
            uniform_incoming: self.uniform_incoming.tail(remaining),
            uniform_history: Some(crate::compensation::UniformStampRun {
                len: start,
                ..self.uniform_incoming
            }),
        }
    }

    #[inline]
    fn uniform_lookup(
        &self,
        delay: u32,
        offset: usize,
    ) -> Option<(&crate::compensation::UniformStampRun, usize)> {
        let delay_usize = delay as usize;
        if let Some(upcoming) = offset.checked_sub(delay_usize) {
            (upcoming < self.incoming_len && upcoming < self.uniform_incoming.len)
                .then_some((&self.uniform_incoming, upcoming))
        } else {
            let hist = self.uniform_history.as_ref()?;
            Some((hist, hist.len.checked_sub(delay_usize - offset)?))
        }
    }

    #[inline]
    fn run_advanced(
        run: &crate::compensation::UniformStampRun,
        delta: usize,
    ) -> Option<crate::compensation::UniformStampRun> {
        let start_frame = run.start_frame.checked_add(delta as u64)?;
        let start_perf_frame = run.start_perf_frame.checked_add(delta as u64)?;
        let (perf_base_q, perf_base_r) = run.perf_beats().advance_qr(delta);
        Some(crate::compensation::UniformStampRun {
            start_frame,
            beats: run.beats.shifted(delta),
            start_perf_frame,
            perf_base_q,
            perf_base_r,
            ..*run
        })
    }

    #[inline]
    fn runs_match_at_delta(
        curr: &crate::compensation::UniformStampRun,
        base: &crate::compensation::UniformStampRun,
        delta: usize,
    ) -> bool {
        curr.len == base.len
            && curr.authored_clock_epoch == base.authored_clock_epoch
            && curr.tempo_micro_bpm == base.tempo_micro_bpm
            && curr.transport_is_running == base.transport_is_running
            && curr.meter == base.meter
            && curr.cycle_beats_raw == base.cycle_beats_raw
            && curr.loop_pass == base.loop_pass
            && curr.beats.factor_u64 == base.beats.factor_u64
            && curr.beats.step_q == base.beats.step_q
            && curr.beats.step_r == base.beats.step_r
            && base.start_frame.checked_add(delta as u64) == Some(curr.start_frame)
            && base.beats.advance_qr(delta) == (curr.beats.base_q, curr.beats.base_r)
            && base.start_perf_frame.checked_add(delta as u64) == Some(curr.start_perf_frame)
            && base.perf_beats().advance_qr(delta) == (curr.perf_base_q, curr.perf_base_r)
    }

    /// If `self` is bitwise-identical to `base` advanced forward by `delta`
    /// frames on both its incoming and history runs, returns `Some(delta)`.
    #[inline]
    pub fn frame_delta_from(&self, base: &Self) -> Option<u64> {
        if self.incoming_len != base.incoming_len {
            return None;
        }
        let delta_u64 = self
            .uniform_incoming
            .start_frame
            .checked_sub(base.uniform_incoming.start_frame)?;
        let delta = usize::try_from(delta_u64).ok()?;
        if !Self::runs_match_at_delta(&self.uniform_incoming, &base.uniform_incoming, delta) {
            return None;
        }
        match (&self.uniform_history, &base.uniform_history) {
            (Some(curr_h), Some(base_h)) => {
                Self::runs_match_at_delta(curr_h, base_h, delta).then_some(delta_u64)
            }
            (None, None) => Some(delta_u64),
            _ => None,
        }
    }

    /// Return a copy of `self` advanced forward by `delta` frames.
    #[inline]
    pub fn advanced(&self, delta: u64) -> Option<Self> {
        let delta = usize::try_from(delta).ok()?;
        let uniform_incoming = Self::run_advanced(&self.uniform_incoming, delta)?;
        let uniform_history = match &self.uniform_history {
            Some(hist) => Some(Self::run_advanced(hist, delta)?),
            None => None,
        };
        Some(Self {
            incoming_len: self.incoming_len,
            uniform_incoming,
            uniform_history,
        })
    }
}

/// Borrowed view of a [`WaveUniformClock`] at one stage's arrival delay.
pub(super) struct WaveUniformStageClock<'a> {
    pub(super) uniform: &'a WaveUniformClock,
    pub(super) delay: u32,
}

impl NativeInstrumentClock for WaveUniformStageClock<'_> {
    fn arrangement_meter_at_offset(&self, offset: usize) -> Option<(u8, u8)> {
        let (run, _) = self.uniform.uniform_lookup(self.delay, offset)?;
        Some((run.meter.numerator(), run.meter.denominator()))
    }
    fn arrangement_cycle_at_offset(&self, offset: usize) -> Option<(u64, u64)> {
        let (run, _) = self.uniform.uniform_lookup(self.delay, offset)?;
        run.cycle_beats_raw
    }
    fn beat_at_offset(&self, offset: usize) -> Option<u64> {
        let (run, idx) = self.uniform.uniform_lookup(self.delay, offset)?;
        Some(run.perf_beats().beat_raw_at(idx))
    }
    fn tempo_micro_bpm_at_offset(&self, offset: usize) -> Option<u32> {
        let (run, _) = self.uniform.uniform_lookup(self.delay, offset)?;
        Some(run.tempo_micro_bpm)
    }
    fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
        let (run, idx) = self.uniform.uniform_lookup(self.delay, offset)?;
        Some(run.beats.beat_raw_at(idx))
    }
    fn arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        let (run, idx) = self.uniform.uniform_lookup(self.delay, offset)?;
        Some(run.start_frame + idx as u64)
    }
    fn authored_clock_epoch_at_offset(&self, offset: usize) -> Option<NonZeroU64> {
        let (run, _) = self.uniform.uniform_lookup(self.delay, offset)?;
        run.authored_clock_epoch
    }
    fn authored_arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        let (run, idx) = self.uniform.uniform_lookup(self.delay, offset)?;
        run.transport_is_running
            .then_some(run.start_frame + idx as u64)
    }
    fn loop_pass_at_offset(&self, offset: usize) -> Option<u64> {
        let (run, _) = self.uniform.uniform_lookup(self.delay, offset)?;
        Some(run.loop_pass)
    }
    fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
        let (run, idx) = self.uniform.uniform_lookup(self.delay, offset)?;
        run.transport_is_running
            .then_some(run.start_perf_frame + idx as u64)
    }
    fn transport_is_running(&self) -> Option<bool> {
        let (run, _) = self.uniform.uniform_lookup(self.delay, 0)?;
        Some(run.transport_is_running)
    }
    fn contiguous_running_frames(&self, first_offset: usize, len: usize) -> Option<(u64, u64)> {
        if len == 0 {
            return None;
        }
        let inc = &self.uniform.uniform_incoming;
        let (run0, _) = self.uniform.uniform_lookup(self.delay, 0)?;
        if !run0.transport_is_running {
            return None;
        }
        let end = first_offset.checked_add(len)?;
        let last_offset = end - 1;
        let (first_run, first_idx) = self.uniform.uniform_lookup(self.delay, first_offset)?;
        let (last_run, last_idx) = self.uniform.uniform_lookup(self.delay, last_offset)?;
        if !first_run.transport_is_running || !last_run.transport_is_running {
            return None;
        }
        let arr0 = first_run.start_frame.checked_add(first_idx as u64)?;
        let perf0 = first_run.start_perf_frame.checked_add(first_idx as u64)?;
        let expected_arr_last = arr0.checked_add((len - 1) as u64)?;
        let expected_perf_last = perf0.checked_add((len - 1) as u64)?;
        let delay_usize = self.delay as usize;
        if first_offset >= delay_usize || last_offset < delay_usize {
            return Some((arr0, perf0));
        }
        let hist = self.uniform.uniform_history.as_ref()?;
        if hist.transport_is_running
            && inc.transport_is_running
            && hist.start_frame.checked_add(hist.len as u64) == Some(inc.start_frame)
            && hist.start_perf_frame.checked_add(hist.len as u64) == Some(inc.start_perf_frame)
            && last_run.start_frame.checked_add(last_idx as u64) == Some(expected_arr_last)
            && last_run.start_perf_frame.checked_add(last_idx as u64) == Some(expected_perf_last)
        {
            return Some((arr0, perf0));
        }
        None
    }
    fn constant_tempo_micro_bpm(&self, first_offset: usize, len: usize) -> Option<u32> {
        if len == 0 {
            return None;
        }
        let end = first_offset.checked_add(len)?;
        let (first_run, _) = self.uniform.uniform_lookup(self.delay, first_offset)?;
        let (last_run, _) = self.uniform.uniform_lookup(self.delay, end - 1)?;
        (first_run.tempo_micro_bpm == last_run.tempo_micro_bpm).then_some(first_run.tempo_micro_bpm)
    }
    fn arrangement_beat_range(&self, first_offset: usize, len: usize) -> Option<(u64, u64)> {
        if len == 0 {
            return None;
        }
        let end = first_offset.checked_add(len)?;
        let last_offset = end - 1;
        let (first_run, first_idx) = self.uniform.uniform_lookup(self.delay, first_offset)?;
        let (last_run, last_idx) = self.uniform.uniform_lookup(self.delay, last_offset)?;
        let first_beat = first_run.beats.beat_raw_at(first_idx);
        let last_beat = last_run.beats.beat_raw_at(last_idx);
        let delay_usize = self.delay as usize;
        if first_offset >= delay_usize || last_offset < delay_usize {
            return Some((first_beat, last_beat));
        }
        let hist_last = first_run.beats.beat_raw_at(first_run.len - 1);
        let inc_first = last_run.beats.beat_raw_at(0);
        (inc_first >= hist_last).then_some((first_beat, last_beat))
    }
}
