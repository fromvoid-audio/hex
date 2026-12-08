//! Compact affine representation for contiguous constant-tempo transport stamp runs.
//!
//! In steady-state playback within a single constant-tempo segment (and constant
//! meter, cycle, clock epoch, loop pass, and running state), an entire block or
//! compensation-horizon history of `TransportStamp`s is determined exactly by its
//! origin frame, invariant metadata, and Euclidean beat-stepping parameters.
//! Evaluating fields on demand avoids materializing and double-copying 256 full
//! `Option<TransportStamp>` entries (24 KiB each pass) per block while remaining
//! bit-for-bit identical to the materialized slice and ring history.
use super::{IncomingStampSummary, TransportStamp};
use std::num::NonZeroU64;

/// Exact Euclidean affine beat stepper matching `TempoMap::frame_to_beat`
/// for `offset` frames from `start_frame` inside a single constant-tempo segment
/// where `base_q + offset * step_q + carry + round <= u64::MAX`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UniformBeatFormula {
    pub(crate) factor_u64: u64,
    pub(crate) step_q: u64,
    pub(crate) step_r: u64,
    pub(crate) base_q: u64,
    pub(crate) base_r: u64,
}

impl UniformBeatFormula {
    /// Maximum `offset` for which `base_r + offset * step_r` is guaranteed to fit
    /// in `u64` for every valid sample rate (`<= 192_000 Hz`, `factor_u64 <= 1.152e13`).
    const MAX_FAST_U64_OFFSET: usize = 1_000_000;

    #[inline]
    pub(crate) fn advance_qr(&self, offset: usize) -> (u64, u64) {
        if offset <= Self::MAX_FAST_U64_OFFSET {
            let off = offset as u64;
            let r_sum = self.base_r + off * self.step_r;
            let carry = r_sum / self.factor_u64;
            let rem = r_sum - carry * self.factor_u64;
            (self.base_q + off * self.step_q + carry, rem)
        } else {
            let off = offset as u128;
            let factor = u128::from(self.factor_u64);
            let r_sum = u128::from(self.base_r) + off * u128::from(self.step_r);
            let carry = r_sum / factor;
            let rem = (r_sum - carry * factor) as u64;
            let q = u128::from(self.base_q) + off * u128::from(self.step_q) + carry;
            (q as u64, rem)
        }
    }

    #[inline]
    pub(crate) fn beat_raw_at(&self, offset: usize) -> u64 {
        let (q, rem) = self.advance_qr(offset);
        q + u64::from(rem >= self.factor_u64 / 2)
    }

    #[inline]
    pub(crate) fn shifted(&self, offset: usize) -> Self {
        let (base_q, base_r) = self.advance_qr(offset);
        Self {
            base_q,
            base_r,
            ..*self
        }
    }
}

/// A non-empty contiguous run of constant-tempo transport stamps.
///
/// Supports both canonical-aligned playback (`start_perf_frame == start_frame`)
/// and seeked or looped constant-tempo playback where performance and arrangement
/// timelines advance in lockstep (`+1` frame per sample with the same tempo step).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UniformStampRun {
    pub(crate) len: usize,
    pub(crate) authored_clock_epoch: Option<NonZeroU64>,
    pub(crate) tempo_micro_bpm: u32,
    pub(crate) transport_is_running: bool,
    pub(crate) meter: hex_project::Meter,
    pub(crate) cycle_beats_raw: Option<(u64, u64)>,
    pub(crate) loop_pass: u64,
    pub(crate) start_frame: u64,
    pub(crate) beats: UniformBeatFormula,
    pub(crate) start_perf_frame: u64,
    pub(crate) perf_base_q: u64,
    pub(crate) perf_base_r: u64,
}

impl UniformStampRun {
    #[inline]
    pub(crate) const fn perf_beats(&self) -> UniformBeatFormula {
        UniformBeatFormula {
            factor_u64: self.beats.factor_u64,
            step_q: self.beats.step_q,
            step_r: self.beats.step_r,
            base_q: self.perf_base_q,
            base_r: self.perf_base_r,
        }
    }

    #[inline]
    pub(crate) const fn summary(&self) -> IncomingStampSummary {
        IncomingStampSummary {
            transport_is_running: self.transport_is_running,
            constant_tempo_micro_bpm: Some(self.tempo_micro_bpm),
            contiguous_running: self.transport_is_running,
            monotonic_arr_beats: true,
        }
    }

    #[inline]
    pub(crate) const fn frame_at(&self, offset: usize) -> Option<u64> {
        if offset < self.len {
            Some(self.start_frame + offset as u64)
        } else {
            None
        }
    }

    #[inline]
    pub(crate) const fn frame_at_delay(&self, delay: usize) -> Option<u64> {
        if delay < self.len {
            Some(self.start_frame + (self.len - 1 - delay) as u64)
        } else {
            None
        }
    }

    #[inline]
    pub(crate) const fn perf_frame_at_delay(&self, delay: usize) -> Option<u64> {
        if delay < self.len {
            Some(self.start_perf_frame + (self.len - 1 - delay) as u64)
        } else {
            None
        }
    }

    #[inline]
    pub(crate) const fn frames_at_delay(&self, delay: usize) -> Option<(u64, u64)> {
        if delay < self.len {
            let idx = (self.len - 1 - delay) as u64;
            Some((self.start_frame + idx, self.start_perf_frame + idx))
        } else {
            None
        }
    }

    #[inline]
    pub(crate) fn beat_raw_at(&self, offset: usize) -> Option<u64> {
        if offset < self.len {
            Some(self.beats.beat_raw_at(offset))
        } else {
            None
        }
    }

    #[inline]
    pub(crate) fn beat_raw_at_delay(&self, delay: usize) -> Option<u64> {
        if delay < self.len {
            Some(self.beats.beat_raw_at(self.len - 1 - delay))
        } else {
            None
        }
    }

    #[inline]
    pub(crate) fn perf_beat_raw_at(&self, offset: usize) -> Option<u64> {
        if offset < self.len {
            Some(self.perf_beats().beat_raw_at(offset))
        } else {
            None
        }
    }

    #[inline]
    pub(crate) fn perf_beat_raw_at_delay(&self, delay: usize) -> Option<u64> {
        if delay < self.len {
            Some(self.perf_beats().beat_raw_at(self.len - 1 - delay))
        } else {
            None
        }
    }

    #[inline]
    pub(crate) fn stamp(&self, offset: usize) -> Option<TransportStamp> {
        if offset >= self.len {
            return None;
        }
        let arr_frame = self.start_frame + offset as u64;
        let perf_frame = self.start_perf_frame + offset as u64;
        let arr_beat_raw = self.beats.beat_raw_at(offset);
        let perf_beat_raw = self.perf_beats().beat_raw_at(offset);
        Some(TransportStamp {
            authored_clock_epoch: self.authored_clock_epoch,
            tempo_micro_bpm: Some(self.tempo_micro_bpm),
            performance_frame: perf_frame,
            transport_is_running: self.transport_is_running,
            arrangement_frame: arr_frame,
            loop_pass: self.loop_pass,
            performance_beat_raw: perf_beat_raw,
            arrangement_beat_raw: Some(arr_beat_raw),
            meter: Some(self.meter),
            cycle_beats_raw: self.cycle_beats_raw,
        })
    }

    #[inline]
    pub(crate) fn stamp_at_delay(&self, delay: usize) -> Option<TransportStamp> {
        if delay >= self.len {
            return None;
        }
        self.stamp(self.len - 1 - delay)
    }

    #[inline]
    pub(crate) fn tail(&self, keep: usize) -> Self {
        let keep = keep.min(self.len);
        let drop = self.len - keep;
        if drop == 0 {
            *self
        } else {
            let (perf_base_q, perf_base_r) = self.perf_beats().advance_qr(drop);
            Self {
                len: keep,
                start_frame: self.start_frame + drop as u64,
                beats: self.beats.shifted(drop),
                start_perf_frame: self.start_perf_frame + drop as u64,
                perf_base_q,
                perf_base_r,
                ..*self
            }
        }
    }

    /// Extend `self` with `next` if `next` seamlessly continues the exact same
    /// uniform run, keeping at most `max_len` newest frames.
    #[inline]
    pub(crate) fn try_extend(&mut self, next: &Self, max_len: usize) -> bool {
        if max_len == 0
            || self.authored_clock_epoch != next.authored_clock_epoch
            || self.tempo_micro_bpm != next.tempo_micro_bpm
            || self.transport_is_running != next.transport_is_running
            || self.meter != next.meter
            || self.cycle_beats_raw != next.cycle_beats_raw
            || self.loop_pass != next.loop_pass
            || self.beats.factor_u64 != next.beats.factor_u64
            || self.beats.step_q != next.beats.step_q
            || self.beats.step_r != next.beats.step_r
            || self.start_frame.checked_add(self.len as u64) != Some(next.start_frame)
            || self.beats.advance_qr(self.len) != (next.beats.base_q, next.beats.base_r)
            || self.start_perf_frame.checked_add(self.len as u64) != Some(next.start_perf_frame)
            || self.perf_beats().advance_qr(self.len) != (next.perf_base_q, next.perf_base_r)
        {
            return false;
        }
        if next.len >= max_len {
            *self = next.tail(max_len);
            return true;
        }
        let Some(total) = self.len.checked_add(next.len) else {
            return false;
        };
        if total <= max_len {
            self.len = total;
        } else {
            let drop = total - max_len;
            self.start_frame += drop as u64;
            self.beats = self.beats.shifted(drop);
            self.start_perf_frame += drop as u64;
            let (perf_base_q, perf_base_r) = self.perf_beats().advance_qr(drop);
            self.perf_base_q = perf_base_q;
            self.perf_base_r = perf_base_r;
            self.len = max_len;
        }
        true
    }
}

/// Borrowed upcoming transport stamps for one compensated render block: either
/// a compact O(1) uniform run or a materialized fallback slice.
#[derive(Clone, Copy, Debug)]
pub(crate) enum IncomingStamps<'a> {
    Uniform(UniformStampRun),
    Slice(&'a [Option<TransportStamp>]),
}

impl<'a> IncomingStamps<'a> {
    #[inline]
    pub(crate) const fn len(&self) -> usize {
        match self {
            Self::Uniform(run) => run.len,
            Self::Slice(slice) => slice.len(),
        }
    }

    #[inline]
    pub(crate) fn stamp(&self, offset: usize) -> Option<TransportStamp> {
        match self {
            Self::Uniform(run) => run.stamp(offset),
            Self::Slice(slice) => slice.get(offset).copied().flatten(),
        }
    }

    #[inline]
    pub(crate) fn meter(&self, offset: usize) -> Option<(u8, u8)> {
        match self {
            Self::Uniform(run) => {
                (offset < run.len).then_some((run.meter.numerator(), run.meter.denominator()))
            }
            Self::Slice(slice) => {
                let meter = slice.get(offset)?.as_ref()?.meter?;
                Some((meter.numerator(), meter.denominator()))
            }
        }
    }

    #[inline]
    pub(crate) fn cycle_beats_raw(&self, offset: usize) -> Option<(u64, u64)> {
        match self {
            Self::Uniform(run) => (offset < run.len).then_some(run.cycle_beats_raw).flatten(),
            Self::Slice(slice) => slice.get(offset)?.as_ref()?.cycle_beats_raw,
        }
    }

    #[inline]
    pub(crate) fn performance_beat_raw(&self, offset: usize) -> Option<u64> {
        match self {
            Self::Uniform(run) => run.perf_beat_raw_at(offset),
            Self::Slice(slice) => Some(slice.get(offset)?.as_ref()?.performance_beat_raw),
        }
    }

    #[inline]
    pub(crate) fn arrangement_beat_raw(&self, offset: usize) -> Option<u64> {
        match self {
            Self::Uniform(run) => run.beat_raw_at(offset),
            Self::Slice(slice) => slice.get(offset)?.as_ref()?.arrangement_beat_raw,
        }
    }

    #[inline]
    pub(crate) fn tempo_micro_bpm(&self, offset: usize) -> Option<u32> {
        match self {
            Self::Uniform(run) => (offset < run.len).then_some(run.tempo_micro_bpm),
            Self::Slice(slice) => slice.get(offset)?.as_ref()?.tempo_micro_bpm,
        }
    }

    #[inline]
    pub(crate) fn arrangement_frame(&self, offset: usize) -> Option<u64> {
        match self {
            Self::Uniform(run) => run.frame_at(offset),
            Self::Slice(slice) => Some(slice.get(offset)?.as_ref()?.arrangement_frame),
        }
    }

    #[inline]
    pub(crate) fn authored_clock_epoch(&self, offset: usize) -> Option<NonZeroU64> {
        match self {
            Self::Uniform(run) => (offset < run.len)
                .then_some(run.authored_clock_epoch)
                .flatten(),
            Self::Slice(slice) => slice.get(offset)?.as_ref()?.authored_clock_epoch,
        }
    }

    #[inline]
    pub(crate) fn running_arrangement_frame(&self, offset: usize) -> Option<u64> {
        match self {
            Self::Uniform(run) => (run.transport_is_running && offset < run.len)
                .then_some(run.start_frame + offset as u64),
            Self::Slice(slice) => slice
                .get(offset)?
                .as_ref()
                .filter(|s| s.transport_is_running)
                .map(|s| s.arrangement_frame),
        }
    }

    #[inline]
    pub(crate) fn running_performance_frame(&self, offset: usize) -> Option<u64> {
        match self {
            Self::Uniform(run) => (run.transport_is_running && offset < run.len)
                .then_some(run.start_perf_frame + offset as u64),
            Self::Slice(slice) => slice
                .get(offset)?
                .as_ref()
                .filter(|s| s.transport_is_running)
                .map(|s| s.performance_frame),
        }
    }

    #[inline]
    pub(crate) fn loop_pass(&self, offset: usize) -> Option<u64> {
        match self {
            Self::Uniform(run) => (offset < run.len).then_some(run.loop_pass),
            Self::Slice(slice) => Some(slice.get(offset)?.as_ref()?.loop_pass),
        }
    }

    #[inline]
    pub(crate) fn transport_is_running(&self, offset: usize) -> Option<bool> {
        match self {
            Self::Uniform(run) => (offset < run.len).then_some(run.transport_is_running),
            Self::Slice(slice) => Some(slice.get(offset)?.as_ref()?.transport_is_running),
        }
    }

    #[inline]
    pub(crate) fn running_frames(&self, offset: usize) -> Option<(u64, u64)> {
        match self {
            Self::Uniform(run) => {
                if run.transport_is_running && offset < run.len {
                    let off = offset as u64;
                    Some((run.start_frame + off, run.start_perf_frame + off))
                } else {
                    None
                }
            }
            Self::Slice(slice) => {
                let s = slice.get(offset)?.as_ref()?;
                s.transport_is_running
                    .then_some((s.arrangement_frame, s.performance_frame))
            }
        }
    }

    #[inline]
    pub(crate) fn frames_at(&self, offset: usize) -> Option<(u64, u64)> {
        match self {
            Self::Uniform(run) => (offset < run.len).then(|| {
                let off = offset as u64;
                (run.start_frame + off, run.start_perf_frame + off)
            }),
            Self::Slice(slice) => {
                let s = slice.get(offset)?.as_ref()?;
                Some((s.arrangement_frame, s.performance_frame))
            }
        }
    }
}

/// Transactional storage mode for `CompensationRuntime::stamps`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum StampStorageMode {
    /// `stamps` `RingPair` holds all valid history.
    #[default]
    Ring,
    /// `stamps` `RingPair` holds the newest `stamps.valid_len()` stamps; older
    /// delays `stamps.valid_len()..cap` come from `bg` at `d - stamps.valid_len()`.
    RingWithBg(UniformStampRun),
    /// The entire ring capacity (`run.len == cap`) is covered by `run`; the
    /// `stamps` `RingPair` is neither read nor written while in this mode.
    PureUniform(UniformStampRun),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct StampHistoryState {
    pub(super) mode: StampStorageMode,
    pub(super) tail_run: Option<UniformStampRun>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        PreparedTempoMap,
        compensation::{
            CompensationLimits, CompensationRuntime, LatencyNode, LatencyPlan, OriginWindow,
        },
    };
    use hex_lattice::NativeInstrumentClock;
    use hex_project::{BeatTime, Meter, Tempo, TempoMap, TempoPoint};

    fn make_runtime(max_latency: u32) -> CompensationRuntime {
        let plan = LatencyPlan::build(
            &[LatencyNode {
                key: 1,
                latency_frames: Some(max_latency),
            }],
            &[],
            CompensationLimits::default(),
        )
        .unwrap();
        CompensationRuntime::new(plan, CompensationLimits::default()).unwrap()
    }

    fn make_run(
        tempo: &PreparedTempoMap,
        start_frame: u64,
        len: usize,
        running: bool,
        loop_pass: u64,
        epoch: u64,
    ) -> UniformStampRun {
        let (micro_bpm, beats) = tempo
            .single_constant_tempo_beat_formula(start_frame, len)
            .unwrap();
        UniformStampRun {
            len,
            authored_clock_epoch: NonZeroU64::new(epoch),
            tempo_micro_bpm: micro_bpm,
            transport_is_running: running,
            meter: Meter::new(4, 4).unwrap(),
            cycle_beats_raw: None,
            loop_pass,
            start_frame,
            beats,
            start_perf_frame: start_frame,
            perf_base_q: beats.base_q,
            perf_base_r: beats.base_r,
        }
    }

    #[test]
    fn single_constant_tempo_formula_matches_frame_to_beat_across_rates_and_tempos() {
        for &rate in &[44_100_u32, 48_000, 96_000, 192_000] {
            for &micro_bpm in &[20_000_000_u32, 120_000_000, 127_345_678, 300_000_000] {
                let map = TempoMap::constant(rate, Tempo::new(micro_bpm).unwrap()).unwrap();
                let prepared = PreparedTempoMap::prepare(map.clone(), rate).unwrap();
                assert!(prepared.single_constant_tempo_beat_formula(1, 0).is_none());
                for &start in &[0_u64, 1, 257, 48_001, 5_760_000] {
                    let (got_bpm, formula) = prepared
                        .single_constant_tempo_beat_formula(start, 256)
                        .unwrap();
                    assert_eq!(got_bpm, micro_bpm);
                    for i in [0_usize, 1, 7, 63, 128, 254, 255] {
                        let expected = map.frame_to_beat(start + i as u64).unwrap().raw();
                        assert_eq!(
                            formula.beat_raw_at(i),
                            expected,
                            "rate={rate} bpm={micro_bpm} start={start} i={i}"
                        );
                    }
                }
            }
        }
        // Multi-point tempo maps conservatively fall back to None.
        let multi = TempoMap::new(
            48_000,
            vec![
                TempoPoint::new(BeatTime::ZERO, Tempo::new(120_000_000).unwrap()),
                TempoPoint::new(
                    BeatTime::from_quarters(4).unwrap(),
                    Tempo::new(140_000_000).unwrap(),
                ),
            ],
        )
        .unwrap();
        let prepared_multi = PreparedTempoMap::prepare(multi, 48_000).unwrap();
        assert!(
            prepared_multi
                .single_constant_tempo_beat_formula(1, 64)
                .is_none()
        );
    }

    #[test]
    fn uniform_history_transitions_rollback_and_copy_match_materialized_oracle() {
        let map120 = TempoMap::constant(48_000, Tempo::new(120_000_000).unwrap()).unwrap();
        let map135 = TempoMap::constant(48_000, Tempo::new(135_000_000).unwrap()).unwrap();
        let prep120 = PreparedTempoMap::prepare(map120, 48_000).unwrap();
        let prep135 = PreparedTempoMap::prepare(map135, 48_000).unwrap();

        let cap_latency = 9_u32; // capacity = 10
        let mut fast = make_runtime(cap_latency);
        let mut oracle = make_runtime(cap_latency);

        let assert_identical =
            |fast: &CompensationRuntime, oracle: &CompensationRuntime, label: &str| {
                assert_eq!(
                    fast.stamp_streak(),
                    oracle.stamp_streak(),
                    "{label}: streak"
                );
                assert_eq!(
                    fast.history_ready(),
                    oracle.history_ready(),
                    "{label}: ready"
                );
                for d in 0..=cap_latency + 2 {
                    assert_eq!(
                        fast.stamp_at_delay(d),
                        oracle.stamp_at_delay(d),
                        "{label}: delay {d}"
                    );
                    assert_eq!(
                        fast.oldest_pending_stage_clock(d),
                        oracle.oldest_pending_stage_clock(d),
                        "{label}: oldest {d}"
                    );
                }
            };

        // 1. Warm-up in Ring mode via two uniform chunks (4 + 4 < 10), then promote on 3rd (4 -> total 12 >= 10).
        for chunk_idx in 0..5_u64 {
            let run = make_run(&prep120, 1 + chunk_idx * 4, 4, true, 0, 7);
            fast.begin_transaction().unwrap();
            fast.push_uniform_transport_stamps(run).unwrap();
            oracle.begin_transaction().unwrap();
            for i in 0..run.len {
                oracle.push_transport_stamp(run.stamp(i).unwrap()).unwrap();
            }
            assert_identical(&fast, &oracle, &format!("in-tx warmup {chunk_idx}"));
            fast.commit_transaction().unwrap();
            oracle.commit_transaction().unwrap();
            assert_identical(&fast, &oracle, &format!("committed warmup {chunk_idx}"));
        }

        // 2. Rollback in PureUniform mode leaves committed state untouched.
        let rolled_run = make_run(&prep120, 21, 4, true, 0, 7);
        fast.begin_transaction().unwrap();
        fast.push_uniform_transport_stamps(rolled_run).unwrap();
        oracle.begin_transaction().unwrap();
        for i in 0..rolled_run.len {
            oracle
                .push_transport_stamp(rolled_run.stamp(i).unwrap())
                .unwrap();
        }
        assert_identical(&fast, &oracle, "in-tx before rollback");
        fast.rollback_transaction().unwrap();
        oracle.rollback_transaction().unwrap();
        assert_identical(&fast, &oracle, "after PureUniform rollback");

        // 3. Discontinuity (tempo change + loop wrap) demotes PureUniform -> RingWithBg, then rollback, then commit.
        let disc_run = make_run(&prep135, 1, 3, true, 1, 8);
        fast.begin_transaction().unwrap();
        fast.push_uniform_transport_stamps(disc_run).unwrap();
        oracle.begin_transaction().unwrap();
        for i in 0..disc_run.len {
            oracle
                .push_transport_stamp(disc_run.stamp(i).unwrap())
                .unwrap();
        }
        assert_identical(&fast, &oracle, "in-tx demotion");
        fast.rollback_transaction().unwrap();
        oracle.rollback_transaction().unwrap();
        assert_identical(&fast, &oracle, "after demotion rollback");

        fast.begin_transaction().unwrap();
        fast.push_uniform_transport_stamps(disc_run).unwrap();
        oracle.begin_transaction().unwrap();
        for i in 0..disc_run.len {
            oracle
                .push_transport_stamp(disc_run.stamp(i).unwrap())
                .unwrap();
        }
        fast.commit_transaction().unwrap();
        oracle.commit_transaction().unwrap();
        assert_identical(&fast, &oracle, "after demotion commit (RingWithBg)");

        // 4. Copy RingWithBg history into a larger runtime (capacity = 16) preserves exact horizon & None beyond source cap.
        let mut larger_fast = make_runtime(15);
        let mut larger_oracle = make_runtime(15);
        larger_fast.copy_stamp_history_from(&fast).unwrap();
        larger_oracle.copy_stamp_history_from(&oracle).unwrap();
        for d in 0..=16 {
            assert_eq!(
                larger_fast.stamp_at_delay(d),
                larger_oracle.stamp_at_delay(d),
                "copied RingWithBg delay {d}"
            );
        }

        // 5. Compare OriginWindow::from_incoming(Uniform) against materialized OriginWindow::new(Slice).
        let incoming_run = make_run(&prep135, 4, 6, true, 1, 8);
        let incoming_slice: Vec<Option<TransportStamp>> = (0..incoming_run.len)
            .map(|i| incoming_run.stamp(i))
            .collect();
        for delay in [0_u32, 3, 6, 9] {
            let win_fast = OriginWindow::from_incoming(
                &fast,
                IncomingStamps::Uniform(incoming_run),
                delay,
                Some(incoming_run.summary()),
            );
            let win_oracle = OriginWindow::new(&oracle, &incoming_slice, delay);
            assert_eq!(
                win_fast.transport_is_running(),
                win_oracle.transport_is_running()
            );
            for offset in 0..incoming_run.len {
                assert_eq!(win_fast.stamp(offset), win_oracle.stamp(offset));
                assert_eq!(
                    win_fast.arrangement_meter_at_offset(offset),
                    win_oracle.arrangement_meter_at_offset(offset)
                );
                assert_eq!(
                    win_fast.beat_at_offset(offset),
                    win_oracle.beat_at_offset(offset)
                );
                assert_eq!(
                    win_fast.arrangement_beat_at_offset(offset),
                    win_oracle.arrangement_beat_at_offset(offset)
                );
                assert_eq!(
                    win_fast.tempo_micro_bpm_at_offset(offset),
                    win_oracle.tempo_micro_bpm_at_offset(offset)
                );
                assert_eq!(
                    win_fast.arrangement_frame_at_offset(offset),
                    win_oracle.arrangement_frame_at_offset(offset)
                );
                assert_eq!(
                    win_fast.authored_clock_epoch_at_offset(offset),
                    win_oracle.authored_clock_epoch_at_offset(offset)
                );
                assert_eq!(
                    win_fast.loop_pass_at_offset(offset),
                    win_oracle.loop_pass_at_offset(offset)
                );
                assert_eq!(
                    win_fast.performance_frame_at_offset(offset),
                    win_oracle.performance_frame_at_offset(offset)
                );
            }
            for first in 0..incoming_run.len {
                for len in 0..=(incoming_run.len - first) {
                    assert_eq!(
                        win_fast.contiguous_running_frames(first, len),
                        win_oracle.contiguous_running_frames(first, len)
                    );
                    assert_eq!(
                        win_fast.constant_tempo_micro_bpm(first, len),
                        win_oracle.constant_tempo_micro_bpm(first, len)
                    );
                    assert_eq!(
                        win_fast.arrangement_beat_range(first, len),
                        win_oracle.arrangement_beat_range(first, len)
                    );
                }
            }
        }

        // 6. Re-promote to PureUniform via a single chunk >= capacity, and test copy_stamp_history_from PureUniform.
        let big_run = make_run(&prep135, 10, 12, true, 1, 8);
        fast.begin_transaction().unwrap();
        fast.push_uniform_transport_stamps(big_run).unwrap();
        fast.commit_transaction().unwrap();
        oracle.begin_transaction().unwrap();
        for i in 0..big_run.len {
            oracle
                .push_transport_stamp(big_run.stamp(i).unwrap())
                .unwrap();
        }
        oracle.commit_transaction().unwrap();
        assert_identical(&fast, &oracle, "re-promoted PureUniform");

        let mut larger_fast2 = make_runtime(15);
        let mut larger_oracle2 = make_runtime(15);
        larger_fast2.copy_stamp_history_from(&fast).unwrap();
        larger_oracle2.copy_stamp_history_from(&oracle).unwrap();
        for d in 0..=16 {
            assert_eq!(
                larger_fast2.stamp_at_delay(d),
                larger_oracle2.stamp_at_delay(d),
                "copied PureUniform delay {d}"
            );
        }
    }

    #[test]
    fn uniform_stamps_and_periodic_formula_match_materialized_when_perf_differs_from_arrangement() {
        use crate::prepared_tempo::{
            MidiTiming, PreparedPeriodicSessionTempo, SessionBaseTimingView, SessionTimingView,
        };
        use crate::wave_executor::{WaveClockWindow, WaveStageClock};
        use hex_project::LoopRegion;

        let rate = 44_100_u32;
        let map = TempoMap::constant(rate, Tempo::new(143_000_000).unwrap()).unwrap();
        let prepared = PreparedTempoMap::prepare(map, rate).unwrap();
        let loop_region = LoopRegion::new(1_184_224, 2_368_448, true).unwrap();
        let periodic = PreparedPeriodicSessionTempo::prepare(&prepared, loop_region).unwrap();
        let view =
            SessionTimingView::from_base(SessionBaseTimingView::Periodic(periodic.view(&prepared)));

        // 1. Periodic beat formula matches frame_to_beat across cycle 0, cycle 1, cycle 5,
        //    loop-start seam, and returns None when crossing a loop seam.
        for &start in &[
            0_u64,
            1_184_000,
            1_184_224,
            1_184_352,
            2_368_448,
            2_368_576,
            1_184_224 + 5 * 1_184_224 + 1024,
        ] {
            let (bpm, formula) = view
                .single_constant_tempo_beat_formula(start, 128)
                .unwrap_or_else(|| panic!("expected periodic formula at start={start}"));
            assert_eq!(bpm, 143_000_000);
            for i in [0_usize, 1, 17, 63, 127] {
                let expected = view.frame_to_beat(start + i as u64).unwrap().raw();
                assert_eq!(formula.beat_raw_at(i), expected, "start={start} i={i}");
            }
        }
        assert!(
            view.single_constant_tempo_beat_formula(1_184_200, 64)
                .is_none(),
            "crossing loop start must fall back"
        );
        assert!(
            view.single_constant_tempo_beat_formula(2_368_400, 64)
                .is_none(),
            "crossing loop wrap must fall back"
        );

        // 2. UniformStampRun with start_perf_frame != start_frame matches materialized stamps
        //    across CompensationRuntime, OriginWindow, WaveClockWindow, and WaveUniformClock.
        let arr_start = 1_184_224_u64;
        let perf_start = 2_368_448_u64; // 1 full loop cycle ahead of arrangement
        let (bpm, arr_hist_beats) = prepared
            .single_constant_tempo_beat_formula(arr_start, 256)
            .unwrap();
        let (_, perf_hist_beats) = view
            .single_constant_tempo_beat_formula(perf_start, 256)
            .unwrap();
        let hist_run = UniformStampRun {
            len: 256,
            authored_clock_epoch: NonZeroU64::new(4),
            tempo_micro_bpm: bpm,
            transport_is_running: true,
            meter: Meter::new(4, 4).unwrap(),
            cycle_beats_raw: Some(periodic.beat_range_raw()),
            loop_pass: 1,
            start_frame: arr_start,
            beats: arr_hist_beats,
            start_perf_frame: perf_start,
            perf_base_q: perf_hist_beats.base_q,
            perf_base_r: perf_hist_beats.base_r,
        };
        let (_, arr_inc_beats) = prepared
            .single_constant_tempo_beat_formula(arr_start + 256, 128)
            .unwrap();
        let (_, perf_inc_beats) = view
            .single_constant_tempo_beat_formula(perf_start + 256, 128)
            .unwrap();
        let inc_run = UniformStampRun {
            len: 128,
            start_frame: arr_start + 256,
            beats: arr_inc_beats,
            start_perf_frame: perf_start + 256,
            perf_base_q: perf_inc_beats.base_q,
            perf_base_r: perf_inc_beats.base_r,
            ..hist_run
        };

        let mut rt_fast = make_runtime(255);
        let mut rt_oracle = make_runtime(255);
        rt_fast.begin_transaction().unwrap();
        rt_fast.push_uniform_transport_stamps(hist_run).unwrap();
        rt_fast.commit_transaction().unwrap();
        rt_oracle.begin_transaction().unwrap();
        for i in 0..hist_run.len {
            rt_oracle
                .push_transport_stamp(hist_run.stamp(i).unwrap())
                .unwrap();
        }
        rt_oracle.commit_transaction().unwrap();

        let inc_slice: Vec<Option<TransportStamp>> =
            (0..inc_run.len).map(|i| inc_run.stamp(i)).collect();
        let mut w_fast = WaveClockWindow::default();
        w_fast.fill_from_compensated_delays(
            &rt_fast,
            IncomingStamps::Uniform(inc_run),
            255,
            &mut [],
        );
        let mut w_slow = WaveClockWindow::default();
        w_slow.fill_from_compensated_delays(
            &rt_oracle,
            IncomingStamps::Slice(&inc_slice),
            255,
            &mut [],
        );
        let u0 = w_fast.uniform_clock().expect("expected WaveUniformClock");

        // Advancing by 128 frames must preserve both arrangement and performance timelines.
        let (_, arr_inc2) = prepared
            .single_constant_tempo_beat_formula(arr_start + 384, 128)
            .unwrap();
        let (_, perf_inc2) = view
            .single_constant_tempo_beat_formula(perf_start + 384, 128)
            .unwrap();
        let inc2 = UniformStampRun {
            len: 128,
            start_frame: arr_start + 384,
            beats: arr_inc2,
            start_perf_frame: perf_start + 384,
            perf_base_q: perf_inc2.base_q,
            perf_base_r: perf_inc2.base_r,
            ..hist_run
        };
        rt_fast.begin_transaction().unwrap();
        rt_fast.push_uniform_transport_stamps(inc_run).unwrap();
        rt_fast.commit_transaction().unwrap();
        let mut w_fast2 = WaveClockWindow::default();
        w_fast2.fill_from_compensated_delays(&rt_fast, IncomingStamps::Uniform(inc2), 255, &mut []);
        let u1 = w_fast2
            .uniform_clock()
            .expect("expected advanced WaveUniformClock");
        assert_eq!(u1.frame_delta_from(&u0), Some(128));
        assert_eq!(u0.advanced(128), Some(u1));

        // Compare every NativeInstrumentClock query across WaveStageClock (uniform vs slow).
        for delay in [0_u32, 64, 128, 255] {
            let cf = WaveStageClock::for_test(&w_fast, delay);
            let cs = WaveStageClock::for_test(&w_slow, delay);
            for offset in [0_usize, 1, 63, 127] {
                assert_eq!(cf.beat_at_offset(offset), cs.beat_at_offset(offset));
                assert_eq!(
                    cf.arrangement_beat_at_offset(offset),
                    cs.arrangement_beat_at_offset(offset)
                );
                assert_ne!(
                    cf.beat_at_offset(offset),
                    cf.arrangement_beat_at_offset(offset),
                    "performance and arrangement beats must stay distinct"
                );
                assert_eq!(
                    cf.performance_frame_at_offset(offset),
                    cs.performance_frame_at_offset(offset)
                );
                assert_eq!(
                    cf.arrangement_frame_at_offset(offset),
                    cs.arrangement_frame_at_offset(offset)
                );
            }
            assert_eq!(
                cf.contiguous_running_frames(0, 128),
                cs.contiguous_running_frames(0, 128)
            );
            assert_eq!(
                cf.arrangement_beat_range(0, 128),
                cs.arrangement_beat_range(0, 128)
            );
        }
    }
}
