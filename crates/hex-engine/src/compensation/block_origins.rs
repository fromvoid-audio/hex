//! Exact effect-stage origins without pre-pushing the upcoming transport stamps.
use crate::compensation::{CompensationRuntime, IncomingStamps, TransportStamp};
use hex_lattice::NativeInstrumentClock;

/// Certified uniform properties of an incoming block's transport stamps.
/// When present, every slot in `OriginWindow::incoming` is `Some` and satisfies
/// the flags below, letting `OriginWindow` answer block queries in O(1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct IncomingStampSummary {
    /// Constant `transport_is_running` across every incoming stamp.
    pub(crate) transport_is_running: bool,
    /// Constant `tempo_micro_bpm` across every incoming stamp, when uniform.
    pub(crate) constant_tempo_micro_bpm: Option<u32>,
    /// True iff every incoming stamp is running with consecutive `+1`
    /// `arrangement_frame` and `performance_frame`.
    pub(crate) contiguous_running: bool,
    /// True iff every incoming stamp has `arrangement_beat_raw.is_some()` and
    /// is non-decreasing across the block.
    pub(crate) monotonic_arr_beats: bool,
}

pub(crate) struct OriginWindow<'a> {
    pub(crate) history: &'a CompensationRuntime,
    pub(crate) incoming: IncomingStamps<'a>,
    pub(crate) delay: u32,
    pub(crate) incoming_summary: Option<IncomingStampSummary>,
    pub(crate) base_offset: usize,
}

impl<'a> OriginWindow<'a> {
    #[inline]
    pub(crate) const fn new(
        history: &'a CompensationRuntime,
        incoming: &'a [Option<TransportStamp>],
        delay: u32,
    ) -> Self {
        Self {
            history,
            incoming: IncomingStamps::Slice(incoming),
            delay,
            incoming_summary: None,
            base_offset: 0,
        }
    }

    #[inline]
    pub(crate) const fn from_incoming(
        history: &'a CompensationRuntime,
        incoming: IncomingStamps<'a>,
        delay: u32,
        incoming_summary: Option<IncomingStampSummary>,
    ) -> Self {
        Self {
            history,
            incoming,
            delay,
            incoming_summary,
            base_offset: 0,
        }
    }

    #[inline]
    pub(crate) const fn subwindow(&self, start: usize) -> Self {
        Self {
            history: self.history,
            incoming: self.incoming,
            delay: self.delay,
            incoming_summary: self.incoming_summary,
            base_offset: self.base_offset + start,
        }
    }

    /// Return the exclusive end index (`> start`, `<= count`) of the maximal
    /// contiguous sub-run starting at `start` where `input` and `output` keep
    /// constant running state and authored clock epoch.
    pub(crate) fn next_clock_subrun_end(
        input: &Self,
        output: &Self,
        start: usize,
        count: usize,
    ) -> usize {
        let key_at = |i: usize| {
            (
                input.transport_is_running_at(i),
                output.transport_is_running_at(i),
                input.authored_clock_epoch_at_offset(i),
            )
        };
        let key_start = key_at(start);
        let mut end = start + 1;
        while end < count && key_at(end) == key_start {
            end += 1;
        }
        end
    }

    #[cfg(test)]
    #[inline]
    pub(crate) const fn with_summary(
        history: &'a CompensationRuntime,
        incoming: &'a [Option<TransportStamp>],
        delay: u32,
        incoming_summary: Option<IncomingStampSummary>,
    ) -> Self {
        Self::from_incoming(
            history,
            IncomingStamps::Slice(incoming),
            delay,
            incoming_summary,
        )
    }

    #[inline]
    pub(crate) fn stamp(&self, offset: usize) -> Option<TransportStamp> {
        let abs = self.base_offset.checked_add(offset)?;
        let delay = self.delay as usize;
        if let Some(upcoming) = abs.checked_sub(delay) {
            self.incoming.stamp(upcoming)
        } else {
            self.history.stamp_at_delay((delay - abs - 1) as u32)
        }
    }

    #[inline]
    pub(crate) fn transport_is_running_at(&self, offset: usize) -> Option<bool> {
        let abs = self.base_offset.checked_add(offset)?;
        let delay = self.delay as usize;
        if let Some(upcoming) = abs.checked_sub(delay) {
            self.incoming.transport_is_running(upcoming)
        } else {
            self.history
                .transport_is_running_at_delay((delay - abs - 1) as u32)
        }
    }

    #[inline]
    pub(crate) fn arrangement_frame_and_running(&self, offset: usize) -> Option<(u64, bool)> {
        let abs = self.base_offset.checked_add(offset)?;
        let delay = self.delay as usize;
        if let Some(upcoming) = abs.checked_sub(delay) {
            let arr = self.incoming.arrangement_frame(upcoming)?;
            let running = self.incoming.transport_is_running(upcoming)?;
            Some((arr, running))
        } else {
            self.history
                .arrangement_frame_and_running_at_delay((delay - abs - 1) as u32)
        }
    }

    #[inline]
    fn running_frames_abs(&self, abs: usize) -> Option<(u64, u64)> {
        let delay = self.delay as usize;
        if let Some(upcoming) = abs.checked_sub(delay) {
            self.incoming.running_frames(upcoming)
        } else {
            self.history
                .running_frames_at_delay((delay - abs - 1) as u32)
        }
    }
}

impl NativeInstrumentClock for OriginWindow<'_> {
    fn arrangement_meter_at_offset(&self, offset: usize) -> Option<(u8, u8)> {
        let abs = self.base_offset.checked_add(offset)?;
        let delay = self.delay as usize;
        if let Some(upcoming) = abs.checked_sub(delay) {
            self.incoming.meter(upcoming)
        } else {
            self.history.meter_at_delay((delay - abs - 1) as u32)
        }
    }
    fn arrangement_cycle_at_offset(&self, offset: usize) -> Option<(u64, u64)> {
        let abs = self.base_offset.checked_add(offset)?;
        let delay = self.delay as usize;
        if let Some(upcoming) = abs.checked_sub(delay) {
            self.incoming.cycle_beats_raw(upcoming)
        } else {
            self.history
                .cycle_beats_raw_at_delay((delay - abs - 1) as u32)
        }
    }
    fn beat_at_offset(&self, offset: usize) -> Option<u64> {
        let abs = self.base_offset.checked_add(offset)?;
        let delay = self.delay as usize;
        if let Some(upcoming) = abs.checked_sub(delay) {
            self.incoming.performance_beat_raw(upcoming)
        } else {
            self.history
                .performance_beat_raw_at_delay((delay - abs - 1) as u32)
        }
    }
    fn tempo_micro_bpm_at_offset(&self, offset: usize) -> Option<u32> {
        let abs = self.base_offset.checked_add(offset)?;
        let delay = self.delay as usize;
        if let Some(upcoming) = abs.checked_sub(delay) {
            self.incoming.tempo_micro_bpm(upcoming)
        } else {
            self.history
                .tempo_micro_bpm_at_delay((delay - abs - 1) as u32)
        }
    }
    fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
        let abs = self.base_offset.checked_add(offset)?;
        let delay = self.delay as usize;
        if let Some(upcoming) = abs.checked_sub(delay) {
            self.incoming.arrangement_beat_raw(upcoming)
        } else {
            self.history
                .arrangement_beat_raw_at_delay((delay - abs - 1) as u32)
        }
    }
    fn arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        let abs = self.base_offset.checked_add(offset)?;
        let delay = self.delay as usize;
        if let Some(upcoming) = abs.checked_sub(delay) {
            self.incoming.arrangement_frame(upcoming)
        } else {
            self.history
                .arrangement_frame_at_delay((delay - abs - 1) as u32)
        }
    }
    fn authored_clock_epoch_at_offset(&self, offset: usize) -> Option<std::num::NonZeroU64> {
        let abs = self.base_offset.checked_add(offset)?;
        let delay = self.delay as usize;
        if let Some(upcoming) = abs.checked_sub(delay) {
            self.incoming.authored_clock_epoch(upcoming)
        } else {
            self.history
                .authored_clock_epoch_at_delay((delay - abs - 1) as u32)
        }
    }
    fn authored_arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        let abs = self.base_offset.checked_add(offset)?;
        let delay = self.delay as usize;
        if let Some(upcoming) = abs.checked_sub(delay) {
            self.incoming.running_arrangement_frame(upcoming)
        } else {
            self.history
                .running_arrangement_frame_at_delay((delay - abs - 1) as u32)
        }
    }
    fn loop_pass_at_offset(&self, offset: usize) -> Option<u64> {
        let abs = self.base_offset.checked_add(offset)?;
        let delay = self.delay as usize;
        if let Some(upcoming) = abs.checked_sub(delay) {
            self.incoming.loop_pass(upcoming)
        } else {
            self.history.loop_pass_at_delay((delay - abs - 1) as u32)
        }
    }
    fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
        let abs = self.base_offset.checked_add(offset)?;
        let delay = self.delay as usize;
        if let Some(upcoming) = abs.checked_sub(delay) {
            self.incoming.running_performance_frame(upcoming)
        } else {
            self.history
                .running_performance_frame_at_delay((delay - abs - 1) as u32)
        }
    }
    fn transport_is_running(&self) -> Option<bool> {
        self.transport_is_running_at(0)
    }
    fn contiguous_running_frames(&self, first_offset: usize, len: usize) -> Option<(u64, u64)> {
        if len == 0 || !self.transport_is_running()? {
            return None;
        }
        let abs_first = self.base_offset.checked_add(first_offset)?;
        let (arr0, perf0) = self.running_frames_abs(abs_first)?;
        arr0.checked_add((len - 1) as u64)?;
        perf0.checked_add((len - 1) as u64)?;
        let delay = self.delay as usize;
        let end = abs_first.checked_add(len)?;
        // O(1) sufficient proof using history streak + certified incoming summary;
        // falls back to the exact scan whenever any portion is non-uniform.
        let hist_needed = delay.saturating_sub(abs_first);
        let streak = self.history.stamp_streak();
        let hist_ok =
            hist_needed == 0 || (streak.contiguous_running_streak as usize) >= hist_needed;
        let inc_needed = end > delay;
        let inc_ok = !inc_needed
            || (end - delay <= self.incoming.len()
                && self
                    .incoming_summary
                    .is_some_and(|summary| summary.contiguous_running));
        if hist_ok && inc_ok {
            if hist_needed > 0 && inc_needed {
                if let Some((inc0_arr, inc0_perf)) = self.incoming.frames_at(0)
                    && streak.last_arr_frame.checked_add(1) == Some(inc0_arr)
                    && streak.last_perf_frame.checked_add(1) == Some(inc0_perf)
                {
                    return Some((arr0, perf0));
                }
            } else {
                return Some((arr0, perf0));
            }
        }
        let hist_end = end.min(delay);
        for offset in (abs_first + 1)..hist_end {
            let (arr, perf) = self
                .history
                .running_frames_at_delay((delay - offset - 1) as u32)?;
            let delta = (offset - abs_first) as u64;
            if arr != arr0 + delta || perf != perf0 + delta {
                return None;
            }
        }
        if end > delay {
            let inc_start = (abs_first + 1).max(delay);
            let mut expected_arr = arr0 + (inc_start - abs_first) as u64;
            let mut expected_perf = perf0 + (inc_start - abs_first) as u64;
            for upcoming in (inc_start - delay)..(end - delay) {
                let (arr, perf) = self.incoming.running_frames(upcoming)?;
                if arr != expected_arr || perf != expected_perf {
                    return None;
                }
                expected_arr += 1;
                expected_perf += 1;
            }
        }
        Some((arr0, perf0))
    }
    fn constant_tempo_micro_bpm(&self, first_offset: usize, len: usize) -> Option<u32> {
        if len == 0 {
            return None;
        }
        let tempo = self.tempo_micro_bpm_at_offset(first_offset)?;
        let abs_first = self.base_offset.checked_add(first_offset)?;
        let delay = self.delay as usize;
        let end = abs_first.checked_add(len)?;
        let hist_needed = delay.saturating_sub(abs_first);
        let streak = self.history.stamp_streak();
        let hist_ok = hist_needed == 0
            || (streak.last_tempo == Some(tempo)
                && (streak.constant_tempo_streak as usize) >= hist_needed);
        let inc_needed = end > delay;
        let inc_ok = !inc_needed
            || (end - delay <= self.incoming.len()
                && self
                    .incoming_summary
                    .is_some_and(|summary| summary.constant_tempo_micro_bpm == Some(tempo)));
        if hist_ok && inc_ok {
            return Some(tempo);
        }
        let hist_end = end.min(delay);
        for offset in (abs_first + 1)..hist_end {
            if self
                .history
                .tempo_micro_bpm_at_delay((delay - offset - 1) as u32)
                != Some(tempo)
            {
                return None;
            }
        }
        if end > delay {
            let inc_start = (abs_first + 1).max(delay);
            for upcoming in (inc_start - delay)..(end - delay) {
                if self.incoming.tempo_micro_bpm(upcoming) != Some(tempo) {
                    return None;
                }
            }
        }
        Some(tempo)
    }
    fn arrangement_beat_range(&self, first_offset: usize, len: usize) -> Option<(u64, u64)> {
        if len == 0 {
            return None;
        }
        let first = self.arrangement_beat_at_offset(first_offset)?;
        let abs_first = self.base_offset.checked_add(first_offset)?;
        let delay = self.delay as usize;
        let end = abs_first.checked_add(len)?;
        let hist_needed = delay.saturating_sub(abs_first);
        let streak = self.history.stamp_streak();
        let hist_ok =
            hist_needed == 0 || (streak.monotonic_arr_beat_streak as usize) >= hist_needed;
        let inc_needed = end > delay;
        let inc_ok = !inc_needed
            || (end - delay <= self.incoming.len()
                && self
                    .incoming_summary
                    .is_some_and(|summary| summary.monotonic_arr_beats));
        if hist_ok && inc_ok {
            let seam_ok = hist_needed == 0
                || !inc_needed
                || self
                    .incoming
                    .arrangement_beat_raw(0)
                    .is_some_and(|inc0_beat| inc0_beat >= streak.last_arr_beat);
            if seam_ok && let Some(last) = self.arrangement_beat_at_offset(first_offset + len - 1) {
                return Some((first, last));
            }
        }
        let mut prev = first;
        let hist_end = end.min(delay);
        for offset in (abs_first + 1)..hist_end {
            let beat = self
                .history
                .arrangement_beat_raw_at_delay((delay - offset - 1) as u32)?;
            if beat < prev {
                return None;
            }
            prev = beat;
        }
        if end > delay {
            let inc_start = (abs_first + 1).max(delay);
            for upcoming in (inc_start - delay)..(end - delay) {
                let beat = self.incoming.arrangement_beat_raw(upcoming)?;
                if beat < prev {
                    return None;
                }
                prev = beat;
            }
        }
        Some((first, prev))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compensation::{CompensationLimits, LatencyNode, LatencyPlan};

    #[test]
    fn origin_window_beat_range_rejects_warmup_gaps_and_loop_wraps() {
        let plan = LatencyPlan::build(
            &[LatencyNode {
                key: 1,
                latency_frames: Some(0),
            }],
            &[],
            CompensationLimits::default(),
        )
        .unwrap();
        let history = CompensationRuntime::new(plan, CompensationLimits::default()).unwrap();
        let stamp = |beat: Option<u64>, frame: u64| TransportStamp {
            arrangement_frame: frame,
            performance_frame: frame,
            arrangement_beat_raw: beat,
            performance_beat_raw: beat.unwrap_or(0),
            tempo_micro_bpm: Some(120_000_000),
            meter: None,
            cycle_beats_raw: None,
            authored_clock_epoch: None,
            loop_pass: 0,
            transport_is_running: true,
        };

        let monotonic = [
            Some(stamp(Some(10), 0)),
            Some(stamp(Some(20), 1)),
            Some(stamp(Some(30), 2)),
        ];
        let win = OriginWindow::new(&history, &monotonic, 0);
        assert_eq!(win.arrangement_beat_range(0, 3), Some((10, 30)));
        assert_eq!(win.arrangement_beat_range(0, 0), None);

        let wrapped = [
            Some(stamp(Some(10), 0)),
            Some(stamp(Some(20), 1)),
            Some(stamp(Some(5), 2)),
        ];
        let win_wrap = OriginWindow::new(&history, &wrapped, 0);
        assert_eq!(win_wrap.arrangement_beat_range(0, 3), None);

        let warmup_gap = [None, Some(stamp(Some(20), 1)), Some(stamp(Some(30), 2))];
        let win_gap = OriginWindow::new(&history, &warmup_gap, 0);
        assert_eq!(win_gap.arrangement_beat_range(0, 3), None);
        assert_eq!(win_gap.arrangement_beat_range(1, 2), Some((20, 30)));
    }

    #[test]
    fn origin_window_o1_summary_matches_scan_across_seams_and_batch_pushes() {
        let plan = LatencyPlan::build(
            &[LatencyNode {
                key: 1,
                latency_frames: Some(5),
            }],
            &[],
            CompensationLimits::default(),
        )
        .unwrap();
        let mut scalar_hist =
            CompensationRuntime::new(plan.try_clone().unwrap(), CompensationLimits::default())
                .unwrap();
        let mut batch_hist = CompensationRuntime::new(plan, CompensationLimits::default()).unwrap();

        let mk =
            |frame: u64, beat: Option<u64>, tempo: Option<u32>, running: bool| TransportStamp {
                arrangement_frame: frame,
                performance_frame: frame + 100,
                arrangement_beat_raw: beat,
                performance_beat_raw: beat.unwrap_or(0),
                tempo_micro_bpm: tempo,
                meter: None,
                cycle_beats_raw: None,
                authored_clock_epoch: None,
                loop_pass: 0,
                transport_is_running: running,
            };

        // Push 12 uniform stamps (> ring capacity 6) via scalar vs batch push.
        let init: Vec<Option<TransportStamp>> = (0..12)
            .map(|i| Some(mk(i, Some(i * 10), Some(120_000_000), true)))
            .collect();
        let init_summary = IncomingStampSummary {
            transport_is_running: true,
            constant_tempo_micro_bpm: Some(120_000_000),
            contiguous_running: true,
            monotonic_arr_beats: true,
        };
        scalar_hist.begin_transaction().unwrap();
        for s in &init {
            scalar_hist.push_transport_stamp(s.unwrap()).unwrap();
        }
        scalar_hist.commit_transaction().unwrap();

        batch_hist.begin_transaction().unwrap();
        batch_hist
            .push_transport_stamps_batch(&init, Some(init_summary))
            .unwrap();
        batch_hist.commit_transaction().unwrap();

        assert_eq!(scalar_hist.stamp_streak(), batch_hist.stamp_streak());
        for d in 0..=5 {
            assert_eq!(scalar_hist.stamp_at_delay(d), batch_hist.stamp_at_delay(d));
        }

        // Query across continuous incoming, tempo-changed incoming, and loop-wrapped seam.
        let cont_inc: Vec<Option<TransportStamp>> = (12..20)
            .map(|i| Some(mk(i, Some(i * 10), Some(120_000_000), true)))
            .collect();
        let seam_wrap_inc: Vec<Option<TransportStamp>> = (0..8)
            .map(|i| Some(mk(i, Some(i * 10), Some(140_000_000), true)))
            .collect();
        let wrap_summary = IncomingStampSummary {
            transport_is_running: true,
            constant_tempo_micro_bpm: Some(140_000_000),
            contiguous_running: true,
            monotonic_arr_beats: true,
        };

        for (inc, sum) in [
            (&cont_inc[..], Some(init_summary)),
            (&seam_wrap_inc[..], Some(wrap_summary)),
        ] {
            for delay in [0_u32, 3, 5] {
                let fast = OriginWindow::with_summary(&batch_hist, inc, delay, sum);
                let slow = OriginWindow::new(&scalar_hist, inc, delay);
                for first in 0..8 {
                    for len in 0..=8 {
                        assert_eq!(
                            fast.constant_tempo_micro_bpm(first, len),
                            slow.constant_tempo_micro_bpm(first, len),
                            "tempo mismatch delay={delay} first={first} len={len}"
                        );
                        assert_eq!(
                            fast.contiguous_running_frames(first, len),
                            slow.contiguous_running_frames(first, len),
                            "contiguous mismatch delay={delay} first={first} len={len}"
                        );
                        assert_eq!(
                            fast.arrangement_beat_range(first, len),
                            slow.arrangement_beat_range(first, len),
                            "beat_range mismatch delay={delay} first={first} len={len}"
                        );
                    }
                }
            }
        }
    }
}
