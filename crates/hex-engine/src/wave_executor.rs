//! Thread-free topological wave execution contract for independent native DSP chains.
//!
//! `hex-engine` owns graph wave partitioning and the `WaveExecutor` interface without
//! spawning OS threads or depending on audio I/O backends. `hex-audio` supplies the
//! bounded lock-free worker pool implementation (`AudioWorkerPool`), while
//! `SerialWaveExecutor` provides deterministic inline fallback and test verification.
//!
//! All task slots and audio buffers are preallocated once on control by the executor
//! implementation so callback rendering incurs zero heap allocations and never drops
//! processor chains on the audio thread.

use crate::{Frame, compensation::TransportStamp};
use hex_lattice::NativeInstrumentClock;
pub use hex_lattice::NativeRuntimeChain;
pub use hex_lattice_contract::DeviceContractError;
use std::num::NonZeroU64;

/// Maximum stereo frame count processed in a single wave dispatch on the real-time path.
pub const WAVE_MAX_FRAMES: usize = 256;

/// Wide block width (in frames) supported by offline parallel wave executors
/// (such as `hex-export::OfflineWaveExecutor`) to amortize cross-core barriers,
/// PDC delay-line transactions, and per-block device setup over longer runs.
pub const OFFLINE_WIDE_WAVE_FRAMES: usize = 1024;

/// Maximum inline low-delay compensation lookback frames carried by a wave clock snapshot.
pub const WAVE_CLOCK_HISTORY_FRAMES: usize = 256;

/// Maximum distinct high-delay (`> WAVE_CLOCK_HISTORY_FRAMES`) history windows
/// carried per wave. Each window covers up to `WAVE_MAX_FRAMES` consecutive
/// history stamps at arbitrary PDC arrival delays (up to `MAX_COMPENSATION_FRAMES`),
/// allowing VST3 bridges (512+ frames), linear-phase EQs, and lookahead limiters
/// to run in parallel waves without copying the entire compensation ring.
pub const WAVE_CLOCK_HIGH_DELAY_WINDOWS: usize = 64;

/// Maximum independent chain tasks admitted in one topological wave.
pub const MAX_WAVE_TASKS: usize = 128;

/// Maximum per-stage arrival records carried by one wave task.
pub const MAX_WAVE_STAGES: usize = 32;

/// Minimum independent tasks required before fanning out across worker threads.
/// Smaller waves execute inline on the calling thread to avoid wakeup overhead.
pub const PARALLEL_WAVE_MIN_TASKS: usize = 4;

/// Compact per-frame clock sample copied once per wave into a shared read-only
/// `WaveClockWindow`. Preserves exact `OriginWindow` and `ArrangementEffectClock`
/// semantics across worker threads without borrowing graph or delay-ring references.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaveStamp {
    pub present: bool,
    pub transport_is_running: bool,
    pub authored_clock_epoch: Option<NonZeroU64>,
    pub tempo_micro_bpm: Option<u32>,
    pub performance_frame: u64,
    pub arrangement_frame: u64,
    pub loop_pass: Option<u64>,
    pub performance_beat_raw: Option<u64>,
    pub arrangement_beat_raw: Option<u64>,
    pub meter: Option<(u8, u8)>,
    pub cycle_beats_raw: Option<(u64, u64)>,
}

impl WaveStamp {
    /// Convert a compensated `TransportStamp` into an equivalent `WaveStamp`.
    #[inline]
    pub fn from_transport_stamp(stamp: TransportStamp) -> Self {
        Self {
            present: true,
            transport_is_running: stamp.transport_is_running,
            authored_clock_epoch: stamp.authored_clock_epoch,
            tempo_micro_bpm: stamp.tempo_micro_bpm,
            performance_frame: stamp.performance_frame,
            arrangement_frame: stamp.arrangement_frame,
            loop_pass: Some(stamp.loop_pass),
            performance_beat_raw: Some(stamp.performance_beat_raw),
            arrangement_beat_raw: stamp.arrangement_beat_raw,
            meter: stamp.meter.map(|m| (m.numerator(), m.denominator())),
            cycle_beats_raw: stamp.cycle_beats_raw,
        }
    }
}

/// Contiguous slice of compensation stamp history for high-latency stages
/// (`delay > WAVE_CLOCK_HISTORY_FRAMES`).
#[derive(Clone, Debug)]
pub struct WaveDelayWindow {
    pub start_delay: u32,
    pub len: usize,
    pub stamps: [WaveStamp; WAVE_MAX_FRAMES],
}

impl Default for WaveDelayWindow {
    fn default() -> Self {
        Self {
            start_delay: 0,
            len: 0,
            stamps: [WaveStamp::default(); WAVE_MAX_FRAMES],
        }
    }
}

/// Shared read-only clock snapshot for all tasks in one topological wave.
///
/// Allocated once on control inside the `WaveExecutor` implementation and updated
/// in place before each wave dispatch without heap allocation.
#[derive(Clone, Debug)]
pub struct WaveClockWindow {
    pub history_len: usize,
    pub incoming_len: usize,
    pub high_delay_len: usize,
    uniform_incoming: Option<crate::compensation::UniformStampRun>,
    uniform_history: Option<crate::compensation::UniformStampRun>,
    pub history: [WaveStamp; WAVE_CLOCK_HISTORY_FRAMES],
    pub incoming: [WaveStamp; WAVE_MAX_FRAMES],
    high_delays: Box<[WaveDelayWindow]>,
}

impl Default for WaveClockWindow {
    fn default() -> Self {
        let high_delays = std::iter::repeat_with(WaveDelayWindow::default)
            .take(WAVE_CLOCK_HIGH_DELAY_WINDOWS)
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            history_len: 0,
            incoming_len: 0,
            high_delay_len: 0,
            uniform_incoming: None,
            uniform_history: None,
            history: [WaveStamp::default(); WAVE_CLOCK_HISTORY_FRAMES],
            incoming: [WaveStamp::default(); WAVE_MAX_FRAMES],
            high_delays,
        }
    }
}

impl WaveClockWindow {
    /// Allocate a zeroed clock window on the control thread.
    pub fn boxed_default() -> Box<Self> {
        Box::new(Self::default())
    }

    /// Populate from a compensated delay ring and upcoming transport stamp window
    /// for stages with arrival delays `<= WAVE_CLOCK_HISTORY_FRAMES`.
    #[allow(dead_code)]
    pub(crate) fn fill_from_compensated(
        &mut self,
        delays: &crate::compensation::CompensationRuntime,
        stamps: &[Option<TransportStamp>],
        max_delay: usize,
    ) {
        self.fill_from_compensated_delays(
            delays,
            crate::compensation::IncomingStamps::Slice(stamps),
            max_delay,
            &mut [],
        );
    }

    /// Populate from a compensated delay ring for both low-delay stages
    /// (`<= WAVE_CLOCK_HISTORY_FRAMES`) and arbitrary high-delay stages
    /// (up to `MAX_COMPENSATION_FRAMES`) without copying unused intermediate history.
    pub(crate) fn fill_from_compensated_delays(
        &mut self,
        delays: &crate::compensation::CompensationRuntime,
        stamps: crate::compensation::IncomingStamps<'_>,
        base_max_delay: usize,
        high_delays: &mut [u32],
    ) {
        let incoming_len = stamps.len().min(WAVE_MAX_FRAMES);
        self.incoming_len = incoming_len;
        if let crate::compensation::IncomingStamps::Uniform(inc_run) = stamps {
            let needs_history = base_max_delay > 0 || !high_delays.is_empty();
            let uniform_hist = if !needs_history {
                Some(None)
            } else {
                delays.pure_uniform_history().map(Some)
            };
            if let Some(hist) = uniform_hist {
                self.uniform_incoming = Some(inc_run);
                self.uniform_history = hist;
                self.history_len = 0;
                self.high_delay_len = 0;
                return;
            }
        }
        self.uniform_incoming = None;
        self.uniform_history = None;
        for (i, slot) in self.incoming[..incoming_len].iter_mut().enumerate() {
            *slot = stamps
                .stamp(i)
                .map(WaveStamp::from_transport_stamp)
                .unwrap_or_default();
        }
        let history_len = base_max_delay.min(WAVE_CLOCK_HISTORY_FRAMES);
        self.history_len = history_len;
        for (delay, slot) in self.history[..history_len].iter_mut().enumerate() {
            *slot = delays
                .stamp_at_delay(delay as u32)
                .map(WaveStamp::from_transport_stamp)
                .unwrap_or_default();
        }
        high_delays.sort_unstable();
        let mut window_count = 0usize;
        let mut covered_end = history_len as u32;
        let incoming_u32 = incoming_len as u32;
        for &delay in high_delays.iter() {
            if delay <= covered_end || window_count >= self.high_delays.len() {
                continue;
            }
            let start = delay.saturating_sub(incoming_u32).max(covered_end);
            let len = (delay - start) as usize;
            debug_assert!(len <= WAVE_MAX_FRAMES);
            let len = len.min(WAVE_MAX_FRAMES);
            let window = &mut self.high_delays[window_count];
            window.start_delay = start;
            window.len = len;
            for (i, slot) in window.stamps[..len].iter_mut().enumerate() {
                *slot = delays
                    .stamp_at_delay(start + i as u32)
                    .map(WaveStamp::from_transport_stamp)
                    .unwrap_or_default();
            }
            covered_end = start + len as u32;
            window_count += 1;
        }
        self.high_delay_len = window_count;
    }

    /// Populate from a contiguous uniform incoming run (or `None` during
    /// pipelined drain waves where all stages read strictly from `history`)
    /// paired with a uniform lookback run covering the full pipelined horizon.
    pub(crate) fn fill_uniform_pipeline(
        &mut self,
        incoming: Option<crate::compensation::UniformStampRun>,
        history: crate::compensation::UniformStampRun,
    ) {
        self.history_len = 0;
        self.high_delay_len = 0;
        self.uniform_history = Some(history);
        match incoming {
            Some(inc) => {
                self.incoming_len = inc.len;
                self.uniform_incoming = Some(inc);
            }
            None => {
                self.incoming_len = 0;
                self.uniform_incoming =
                    Some(crate::compensation::UniformStampRun { len: 0, ..history });
            }
        }
    }

    /// Populate from any `NativeInstrumentClock` (such as `ArrangementEffectClock`)
    /// for `frames` samples with zero history lookback.
    pub(crate) fn fill_from_clock(&mut self, clock: &dyn NativeInstrumentClock, frames: usize) {
        self.uniform_incoming = None;
        self.uniform_history = None;
        self.history_len = 0;
        self.high_delay_len = 0;
        let incoming_len = frames.min(WAVE_MAX_FRAMES);
        self.incoming_len = incoming_len;
        let running = clock.transport_is_running().unwrap_or(false);
        for (offset, slot) in self.incoming[..incoming_len].iter_mut().enumerate() {
            let arrangement_frame = clock.arrangement_frame_at_offset(offset);
            let performance_frame = clock.performance_frame_at_offset(offset);
            *slot = WaveStamp {
                present: arrangement_frame.is_some()
                    || performance_frame.is_some()
                    || clock.beat_at_offset(offset).is_some()
                    || clock.tempo_micro_bpm_at_offset(offset).is_some(),
                transport_is_running: running,
                authored_clock_epoch: clock.authored_clock_epoch_at_offset(offset),
                tempo_micro_bpm: clock.tempo_micro_bpm_at_offset(offset),
                performance_frame: performance_frame.unwrap_or(0),
                arrangement_frame: arrangement_frame.unwrap_or(0),
                loop_pass: clock.loop_pass_at_offset(offset),
                performance_beat_raw: clock.beat_at_offset(offset),
                arrangement_beat_raw: clock.arrangement_beat_at_offset(offset),
                meter: clock.arrangement_meter_at_offset(offset),
                cycle_beats_raw: clock.arrangement_cycle_at_offset(offset),
            };
        }
    }

    #[inline]
    fn uniform_lookup(
        &self,
        delay: u32,
        offset: usize,
    ) -> Option<(&crate::compensation::UniformStampRun, usize)> {
        let inc = self.uniform_incoming.as_ref()?;
        let delay_usize = delay as usize;
        if let Some(upcoming) = offset.checked_sub(delay_usize) {
            (upcoming < self.incoming_len && upcoming < inc.len).then_some((inc, upcoming))
        } else {
            let hist_index = delay_usize - offset - 1;
            let hist = self.uniform_history.as_ref()?;
            (hist_index < hist.len).then_some((hist, hist.len - 1 - hist_index))
        }
    }

    /// Extract a compact `Copy` uniform-tempo snapshot when this window uses
    /// the pure uniform fast path (`history_len == 0 && high_delay_len == 0`).
    #[inline]
    pub fn uniform_clock(&self) -> Option<WaveUniformClock> {
        let uniform_incoming = self.uniform_incoming?;
        if self.history_len != 0 || self.high_delay_len != 0 {
            return None;
        }
        Some(WaveUniformClock {
            incoming_len: self.incoming_len,
            uniform_incoming,
            uniform_history: self.uniform_history,
        })
    }

    #[inline]
    fn stamp_ref(&self, delay: u32, offset: usize) -> Option<&WaveStamp> {
        let delay_usize = delay as usize;
        let stamp = if let Some(upcoming) = offset.checked_sub(delay_usize) {
            self.incoming
                .get(upcoming)
                .filter(|_| upcoming < self.incoming_len)?
        } else {
            let hist_index = delay_usize - offset - 1;
            if hist_index < self.history_len {
                self.history.get(hist_index)?
            } else {
                let hist_u32 = u32::try_from(hist_index).ok()?;
                let windows = &self.high_delays[..self.high_delay_len];
                let pos = windows
                    .binary_search_by(|w| {
                        let end = w.start_delay.saturating_add(w.len as u32);
                        if hist_u32 < w.start_delay {
                            std::cmp::Ordering::Greater
                        } else if hist_u32 >= end {
                            std::cmp::Ordering::Less
                        } else {
                            std::cmp::Ordering::Equal
                        }
                    })
                    .ok()?;
                let window = &windows[pos];
                window
                    .stamps
                    .get((hist_u32 - window.start_delay) as usize)?
            }
        };
        stamp.present.then_some(stamp)
    }
}

/// Compact `Copy` snapshot of a pure uniform-tempo [`WaveClockWindow`].
///
/// Allows offline worker pools to advance a cached uniform clock across
/// consecutive blocks with a single atomic frame delta (zero mutex locks,
/// zero `Arc` refcount bounces, zero heap allocations) while executing the
/// exact same beat/frame queries as [`WaveClockWindow`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaveUniformClock {
    incoming_len: usize,
    uniform_incoming: crate::compensation::UniformStampRun,
    uniform_history: Option<crate::compensation::UniformStampRun>,
}

impl WaveUniformClock {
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
            let hist_index = delay_usize - offset - 1;
            let hist = self.uniform_history.as_ref()?;
            (hist_index < hist.len).then_some((hist, hist.len - 1 - hist_index))
        }
    }

    #[inline]
    fn run_advanced(
        run: &crate::compensation::UniformStampRun,
        delta: usize,
    ) -> Option<crate::compensation::UniformStampRun> {
        let start_frame = run.start_frame.checked_add(delta as u64)?;
        Some(crate::compensation::UniformStampRun {
            start_frame,
            beats: run.beats.shifted(delta),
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
struct WaveUniformStageClock<'a> {
    uniform: &'a WaveUniformClock,
    delay: u32,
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
        Some(run.beats.beat_raw_at(idx))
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
            .then_some(run.start_frame + idx as u64)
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
        let f0 = first_run.start_frame.checked_add(first_idx as u64)?;
        let expected_last = f0.checked_add((len - 1) as u64)?;
        let delay_usize = self.delay as usize;
        if first_offset >= delay_usize || last_offset < delay_usize {
            return Some((f0, f0));
        }
        let hist = self.uniform.uniform_history.as_ref()?;
        if hist.transport_is_running
            && inc.transport_is_running
            && hist.start_frame.checked_add(hist.len as u64) == Some(inc.start_frame)
            && last_run.start_frame.checked_add(last_idx as u64) == Some(expected_last)
        {
            return Some((f0, f0));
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

/// Borrowed view of a `WaveClockWindow` at one stage's arrival delay.
pub struct WaveStageClock<'a> {
    window: &'a WaveClockWindow,
    delay: u32,
}

impl NativeInstrumentClock for WaveStageClock<'_> {
    fn arrangement_meter_at_offset(&self, offset: usize) -> Option<(u8, u8)> {
        if self.window.uniform_incoming.is_some() {
            let (run, _) = self.window.uniform_lookup(self.delay, offset)?;
            return Some((run.meter.numerator(), run.meter.denominator()));
        }
        self.window.stamp_ref(self.delay, offset)?.meter
    }
    fn arrangement_cycle_at_offset(&self, offset: usize) -> Option<(u64, u64)> {
        if self.window.uniform_incoming.is_some() {
            let (run, _) = self.window.uniform_lookup(self.delay, offset)?;
            return run.cycle_beats_raw;
        }
        self.window.stamp_ref(self.delay, offset)?.cycle_beats_raw
    }
    fn beat_at_offset(&self, offset: usize) -> Option<u64> {
        if self.window.uniform_incoming.is_some() {
            let (run, idx) = self.window.uniform_lookup(self.delay, offset)?;
            return Some(run.beats.beat_raw_at(idx));
        }
        self.window
            .stamp_ref(self.delay, offset)?
            .performance_beat_raw
    }
    fn tempo_micro_bpm_at_offset(&self, offset: usize) -> Option<u32> {
        if self.window.uniform_incoming.is_some() {
            let (run, _) = self.window.uniform_lookup(self.delay, offset)?;
            return Some(run.tempo_micro_bpm);
        }
        self.window.stamp_ref(self.delay, offset)?.tempo_micro_bpm
    }
    fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
        if self.window.uniform_incoming.is_some() {
            let (run, idx) = self.window.uniform_lookup(self.delay, offset)?;
            return Some(run.beats.beat_raw_at(idx));
        }
        self.window
            .stamp_ref(self.delay, offset)?
            .arrangement_beat_raw
    }
    fn arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        if self.window.uniform_incoming.is_some() {
            let (run, idx) = self.window.uniform_lookup(self.delay, offset)?;
            return Some(run.start_frame + idx as u64);
        }
        self.window
            .stamp_ref(self.delay, offset)
            .map(|stamp| stamp.arrangement_frame)
    }
    fn authored_clock_epoch_at_offset(&self, offset: usize) -> Option<NonZeroU64> {
        if self.window.uniform_incoming.is_some() {
            let (run, _) = self.window.uniform_lookup(self.delay, offset)?;
            return run.authored_clock_epoch;
        }
        self.window
            .stamp_ref(self.delay, offset)?
            .authored_clock_epoch
    }
    fn authored_arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        if self.window.uniform_incoming.is_some() {
            let (run, idx) = self.window.uniform_lookup(self.delay, offset)?;
            return run
                .transport_is_running
                .then_some(run.start_frame + idx as u64);
        }
        self.window
            .stamp_ref(self.delay, offset)
            .filter(|stamp| stamp.transport_is_running)
            .map(|stamp| stamp.arrangement_frame)
    }
    fn loop_pass_at_offset(&self, offset: usize) -> Option<u64> {
        if self.window.uniform_incoming.is_some() {
            let (run, _) = self.window.uniform_lookup(self.delay, offset)?;
            return Some(run.loop_pass);
        }
        self.window.stamp_ref(self.delay, offset)?.loop_pass
    }
    fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
        if self.window.uniform_incoming.is_some() {
            let (run, idx) = self.window.uniform_lookup(self.delay, offset)?;
            return run
                .transport_is_running
                .then_some(run.start_frame + idx as u64);
        }
        self.window
            .stamp_ref(self.delay, offset)
            .filter(|stamp| stamp.transport_is_running)
            .map(|stamp| stamp.performance_frame)
    }
    fn transport_is_running(&self) -> Option<bool> {
        if self.window.uniform_incoming.is_some() {
            let (run, _) = self.window.uniform_lookup(self.delay, 0)?;
            return Some(run.transport_is_running);
        }
        self.window
            .stamp_ref(self.delay, 0)
            .map(|stamp| stamp.transport_is_running)
    }
    fn contiguous_running_frames(&self, first_offset: usize, len: usize) -> Option<(u64, u64)> {
        if len == 0 {
            return None;
        }
        if let Some(inc) = self.window.uniform_incoming.as_ref() {
            let (run0, _) = self.window.uniform_lookup(self.delay, 0)?;
            if !run0.transport_is_running {
                return None;
            }
            let end = first_offset.checked_add(len)?;
            let last_offset = end - 1;
            let (first_run, first_idx) = self.window.uniform_lookup(self.delay, first_offset)?;
            let (last_run, last_idx) = self.window.uniform_lookup(self.delay, last_offset)?;
            if !first_run.transport_is_running || !last_run.transport_is_running {
                return None;
            }
            let f0 = first_run.start_frame.checked_add(first_idx as u64)?;
            let expected_last = f0.checked_add((len - 1) as u64)?;
            let delay_usize = self.delay as usize;
            if first_offset >= delay_usize || last_offset < delay_usize {
                // Entire span lies within one uniform run (`inc` or `hist`).
                return Some((f0, f0));
            }
            // Span crosses the `hist -> inc` boundary: contiguous iff `hist` ends right before `inc`.
            let hist = self.window.uniform_history.as_ref()?;
            let _ = last_idx;
            if hist.transport_is_running
                && inc.transport_is_running
                && hist.start_frame.checked_add(hist.len as u64) == Some(inc.start_frame)
                && last_run.start_frame.checked_add(last_idx as u64) == Some(expected_last)
            {
                return Some((f0, f0));
            }
            return None;
        }
        if !self.window.stamp_ref(self.delay, 0)?.transport_is_running {
            return None;
        }
        let first = self.window.stamp_ref(self.delay, first_offset)?;
        if !first.transport_is_running {
            return None;
        }
        let arr0 = first.arrangement_frame;
        let perf0 = first.performance_frame;
        arr0.checked_add((len - 1) as u64)?;
        perf0.checked_add((len - 1) as u64)?;
        let end = first_offset.checked_add(len)?;
        for offset in (first_offset + 1)..end {
            let stamp = self.window.stamp_ref(self.delay, offset)?;
            let delta = (offset - first_offset) as u64;
            if !stamp.transport_is_running
                || stamp.arrangement_frame != arr0 + delta
                || stamp.performance_frame != perf0 + delta
            {
                return None;
            }
        }
        Some((arr0, perf0))
    }
    fn constant_tempo_micro_bpm(&self, first_offset: usize, len: usize) -> Option<u32> {
        if len == 0 {
            return None;
        }
        if self.window.uniform_incoming.is_some() {
            let end = first_offset.checked_add(len)?;
            let (first_run, _) = self.window.uniform_lookup(self.delay, first_offset)?;
            let (last_run, _) = self.window.uniform_lookup(self.delay, end - 1)?;
            return (first_run.tempo_micro_bpm == last_run.tempo_micro_bpm)
                .then_some(first_run.tempo_micro_bpm);
        }
        let tempo = self
            .window
            .stamp_ref(self.delay, first_offset)?
            .tempo_micro_bpm?;
        let end = first_offset.checked_add(len)?;
        for offset in (first_offset + 1)..end {
            if self.window.stamp_ref(self.delay, offset)?.tempo_micro_bpm != Some(tempo) {
                return None;
            }
        }
        Some(tempo)
    }
    fn arrangement_beat_range(&self, first_offset: usize, len: usize) -> Option<(u64, u64)> {
        if len == 0 {
            return None;
        }
        if self.window.uniform_incoming.is_some() {
            let end = first_offset.checked_add(len)?;
            let last_offset = end - 1;
            let (first_run, first_idx) = self.window.uniform_lookup(self.delay, first_offset)?;
            let (last_run, last_idx) = self.window.uniform_lookup(self.delay, last_offset)?;
            let first_beat = first_run.beats.beat_raw_at(first_idx);
            let last_beat = last_run.beats.beat_raw_at(last_idx);
            let delay_usize = self.delay as usize;
            if first_offset >= delay_usize || last_offset < delay_usize {
                return Some((first_beat, last_beat));
            }
            // Boundary check across `hist -> inc`: monotone within each run, so just verify boundary!
            let hist_last = first_run.beats.beat_raw_at(first_run.len - 1);
            let inc_first = last_run.beats.beat_raw_at(0);
            return (inc_first >= hist_last).then_some((first_beat, last_beat));
        }
        let first = self
            .window
            .stamp_ref(self.delay, first_offset)?
            .arrangement_beat_raw?;
        let mut prev = first;
        let end = first_offset.checked_add(len)?;
        for offset in (first_offset + 1)..end {
            let beat = self
                .window
                .stamp_ref(self.delay, offset)?
                .arrangement_beat_raw?;
            if beat < prev {
                return None;
            }
            prev = beat;
        }
        Some((first, prev))
    }
}

/// Per-stage arrival delays for compensated wave tasks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaveStageArrival {
    pub input_delay: u32,
    pub output_delay: u32,
}

/// Preallocated wave task slot owning a stereo audio scratch buffer and a temporarily
/// moved `NativeRuntimeChain`. Moves safely across threads without heap allocation.
pub struct WaveTaskSlot {
    pub owner_index: usize,
    pub chain: NativeRuntimeChain,
    pub buffer: Box<[Frame]>,
    pub frames: usize,
    pub frame_offset: usize,
    pub stage_start: usize,
    pub stage_end: usize,
    pub compensated: bool,
    pub stage_arrivals: [WaveStageArrival; MAX_WAVE_STAGES],
    pub error: Option<DeviceContractError>,
}

impl WaveTaskSlot {
    /// Allocate an idle task slot on the control thread sized for `WAVE_MAX_FRAMES`.
    pub fn new_idle() -> Self {
        Self::new_idle_with_frames(WAVE_MAX_FRAMES)
    }

    /// Allocate an idle task slot on the control thread sized for `max_frames`.
    pub fn new_idle_with_frames(max_frames: usize) -> Self {
        Self {
            owner_index: 0,
            chain: NativeRuntimeChain::empty(),
            buffer: vec![[0.0; 2]; max_frames.max(1)].into_boxed_slice(),
            frames: 0,
            frame_offset: 0,
            stage_start: 0,
            stage_end: 0,
            compensated: false,
            stage_arrivals: [WaveStageArrival::default(); MAX_WAVE_STAGES],
            error: None,
        }
    }

    /// Populate this preallocated slot with a task without allocating.
    #[allow(clippy::too_many_arguments)]
    pub fn load(
        &mut self,
        owner_index: usize,
        chain: NativeRuntimeChain,
        audio: &[Frame],
        frame_offset: usize,
        stage_start: usize,
        stage_end: usize,
        compensated: bool,
        stage_arrivals: &[WaveStageArrival],
    ) {
        self.buffer[..audio.len()].copy_from_slice(audio);
        self.load_in_place(
            owner_index,
            chain,
            audio.len(),
            frame_offset,
            stage_start,
            stage_end,
            compensated,
            stage_arrivals,
        );
    }

    /// Populate this preallocated slot's metadata after the caller has already
    /// written `frames` stereo samples directly into `self.buffer[..frames]`.
    #[allow(clippy::too_many_arguments)]
    pub fn load_in_place(
        &mut self,
        owner_index: usize,
        chain: NativeRuntimeChain,
        frames: usize,
        frame_offset: usize,
        stage_start: usize,
        stage_end: usize,
        compensated: bool,
        stage_arrivals: &[WaveStageArrival],
    ) {
        self.owner_index = owner_index;
        self.chain = chain;
        self.frames = frames;
        self.frame_offset = frame_offset;
        self.stage_start = stage_start;
        self.stage_end = stage_end;
        self.compensated = compensated;
        if compensated {
            let count = stage_arrivals.len().min(MAX_WAVE_STAGES);
            self.stage_arrivals[..count].copy_from_slice(&stage_arrivals[..count]);
        }
        self.error = None;
    }

    /// Execute this task's native processor stages against a compact uniform clock.
    pub fn run_uniform(&mut self, clock: &WaveUniformClock) {
        if self.stage_start >= self.stage_end || self.frames == 0 {
            return;
        }
        let frames = &mut self.buffer[..self.frames];
        let mut ignore_observer = |_, _, _, _, _, _: &[Frame]| {};
        if !self.compensated {
            let stage_clock = WaveUniformStageClock {
                uniform: clock,
                delay: 0,
            };
            let result = self.chain.process_range_tapped_with_context(
                self.stage_start..self.stage_end,
                frames,
                hex_lattice::StageProcessContext::new(
                    self.frame_offset,
                    Some(&stage_clock),
                    Some(&stage_clock),
                )
                .with_foreign(&mut hex_lattice::RefuseForeign),
                &mut ignore_observer,
            );
            if let Err(err) = result {
                self.error = Some(err);
            }
            return;
        }
        for (offset, stage) in (self.stage_start..self.stage_end).enumerate() {
            let arrival = self.stage_arrivals[offset];
            let input_clock = WaveUniformStageClock {
                uniform: clock,
                delay: arrival.input_delay,
            };
            let output_clock = WaveUniformStageClock {
                uniform: clock,
                delay: arrival.output_delay,
            };
            let result = self.chain.process_range_tapped_with_context(
                stage..stage + 1,
                frames,
                hex_lattice::StageProcessContext::new(
                    self.frame_offset,
                    Some(&input_clock),
                    Some(&output_clock),
                )
                .with_foreign(&mut hex_lattice::RefuseForeign),
                &mut ignore_observer,
            );
            if let Err(err) = result {
                self.error = Some(err);
                return;
            }
        }
    }

    /// Execute this task's native processor stages against the shared wave clock.
    pub fn run(&mut self, clock: &WaveClockWindow) {
        if let Some(uniform) = clock.uniform_clock() {
            self.run_uniform(&uniform);
            return;
        }
        if self.stage_start >= self.stage_end || self.frames == 0 {
            return;
        }
        let frames = &mut self.buffer[..self.frames];
        let mut ignore_observer = |_, _, _, _, _, _: &[Frame]| {};
        if !self.compensated {
            let stage_clock = WaveStageClock {
                window: clock,
                delay: 0,
            };
            let result = self.chain.process_range_tapped_with_context(
                self.stage_start..self.stage_end,
                frames,
                hex_lattice::StageProcessContext::new(
                    self.frame_offset,
                    Some(&stage_clock),
                    Some(&stage_clock),
                )
                .with_foreign(&mut hex_lattice::RefuseForeign),
                &mut ignore_observer,
            );
            if let Err(err) = result {
                self.error = Some(err);
            }
            return;
        }
        for (offset, stage) in (self.stage_start..self.stage_end).enumerate() {
            let arrival = self.stage_arrivals[offset];
            let input_clock = WaveStageClock {
                window: clock,
                delay: arrival.input_delay,
            };
            let output_clock = WaveStageClock {
                window: clock,
                delay: arrival.output_delay,
            };
            let result = self.chain.process_range_tapped_with_context(
                stage..stage + 1,
                frames,
                hex_lattice::StageProcessContext::new(
                    self.frame_offset,
                    Some(&input_clock),
                    Some(&output_clock),
                )
                .with_foreign(&mut hex_lattice::RefuseForeign),
                &mut ignore_observer,
            );
            if let Err(err) = result {
                self.error = Some(err);
                return;
            }
        }
    }

    /// Reclaim the moved chain and copy processed frames into `audio_out`.
    pub fn take_result(
        &mut self,
        audio_out: &mut [Frame],
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        let count = self.frames.min(audio_out.len());
        audio_out[..count].copy_from_slice(&self.buffer[..count]);
        let chain = std::mem::replace(&mut self.chain, NativeRuntimeChain::empty());
        let error = self.error.take();
        self.frames = 0;
        self.stage_start = 0;
        self.stage_end = 0;
        (self.owner_index, chain, error)
    }

    /// Reclaim the moved chain while letting `consume` process completed frames
    /// directly inside `self.buffer[..count]`, avoiding an intermediate copy.
    /// When the task recorded an error, `consume` is skipped.
    pub fn take_result_in_place(
        &mut self,
        consume: &mut dyn FnMut(&mut [Frame]),
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        let count = self.frames;
        let chain = std::mem::replace(&mut self.chain, NativeRuntimeChain::empty());
        let error = self.error.take();
        if error.is_none() && count > 0 {
            consume(&mut self.buffer[..count]);
        }
        self.frames = 0;
        self.stage_start = 0;
        self.stage_end = 0;
        (self.owner_index, chain, error)
    }
}

/// Bounded lock-free wave execution contract implemented by `hex-audio::AudioWorkerPool`
/// (and `SerialWaveExecutor` for deterministic single-threaded execution).
pub trait WaveExecutor {
    /// Number of background worker threads available (`0` executes inline).
    fn worker_count(&self) -> usize;

    /// Minimum independent tasks required before fanning out a wave across
    /// worker threads. Real-time executors default to `PARALLEL_WAVE_MIN_TASKS`
    /// (`4`); hot-spinning offline executors may override this down to `2`.
    fn min_parallel_tasks(&self) -> usize {
        PARALLEL_WAVE_MIN_TASKS
    }

    /// Borrow the preallocated mutable clock snapshot before staging tasks.
    /// Returns `None` if the executor is unavailable (caller runs serially).
    fn prepare_clock(&mut self) -> Option<&mut WaveClockWindow>;

    /// Stage one independent native chain task into a preallocated slot.
    /// Returns `Err(chain)` without dropping `chain` if capacity or bounds are exceeded.
    #[allow(clippy::too_many_arguments)]
    fn push_task(
        &mut self,
        owner_index: usize,
        chain: NativeRuntimeChain,
        audio: &[Frame],
        frame_offset: usize,
        stage_start: usize,
        stage_end: usize,
        compensated: bool,
        stage_arrivals: &[WaveStageArrival],
    ) -> Result<usize, NativeRuntimeChain>;

    /// Stage one independent native chain task by rendering its input audio
    /// directly into the preallocated slot buffer via `fill`, avoiding an
    /// intermediate scratch-to-slot copy when supported by the executor.
    ///
    /// Returning `false` from `fill` aborts staging and returns `Err(chain)`
    /// without consuming a slot. Executors that do not override this method
    /// fall back cleanly to `fallback` + `push_task`.
    #[allow(clippy::too_many_arguments)]
    fn stage_task_in_place(
        &mut self,
        owner_index: usize,
        chain: NativeRuntimeChain,
        fallback: &mut [Frame],
        frame_offset: usize,
        stage_start: usize,
        stage_end: usize,
        compensated: bool,
        stage_arrivals: &[WaveStageArrival],
        fill: &mut dyn FnMut(&mut [Frame]) -> bool,
    ) -> Result<usize, NativeRuntimeChain> {
        if !fill(fallback) {
            return Err(chain);
        }
        self.push_task(
            owner_index,
            chain,
            fallback,
            frame_offset,
            stage_start,
            stage_end,
            compensated,
            stage_arrivals,
        )
    }

    /// Execute all staged tasks (fanning out across workers when eligible) and wait
    /// for every task to complete before returning.
    fn execute_staged(&mut self);

    /// Reclaim the `slot`-th completed task's chain, processed audio, and optional error.
    fn reclaim_task(
        &mut self,
        slot: usize,
        audio_out: &mut [Frame],
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>);

    /// Reclaim the `slot`-th completed task while consuming its processed
    /// frames directly inside the executor's slot buffer via `consume`,
    /// avoiding an intermediate copy when supported by the executor.
    ///
    /// Executors that do not override this method fall back cleanly to
    /// `reclaim_task` into `fallback` followed by `consume(fallback)`.
    fn reclaim_task_in_place(
        &mut self,
        slot: usize,
        fallback: &mut [Frame],
        consume: &mut dyn FnMut(&mut [Frame]),
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        let (owner, chain, err) = self.reclaim_task(slot, fallback);
        if err.is_none() && !fallback.is_empty() {
            consume(fallback);
        }
        (owner, chain, err)
    }

    /// Reset staged counters after all slots have been reclaimed.
    fn finish_wave(&mut self);

    /// Number of preallocated task slots available in a single wave.
    /// Returns `0` by default for executors that do not advertise multi-stage
    /// cross-block pipelining capacity.
    fn slot_capacity(&self) -> usize {
        0
    }

    /// Maximum frames accepted per staged task slot. Real-time executors
    /// default to `WAVE_MAX_FRAMES` (`256`); offline export executors may
    /// allocate wider slot buffers (e.g. `OFFLINE_WIDE_WAVE_FRAMES`) to
    /// amortize cross-core barriers across longer uniform blocks.
    fn max_wave_frames(&self) -> usize {
        WAVE_MAX_FRAMES
    }
}

/// Deterministic single-threaded `WaveExecutor` used for testing and serial fallback.
pub struct SerialWaveExecutor {
    clock: Box<WaveClockWindow>,
    slots: Vec<WaveTaskSlot>,
    max_frames: usize,
    staged: usize,
}

impl SerialWaveExecutor {
    /// Allocate a serial wave executor on control with `capacity` (`<= MAX_WAVE_TASKS`) slots.
    pub fn new(capacity: usize) -> Self {
        Self::with_max_frames(capacity, WAVE_MAX_FRAMES)
    }

    /// Allocate a serial wave executor with `capacity` slots sized for up to `max_frames` each.
    pub fn with_max_frames(capacity: usize, max_frames: usize) -> Self {
        let cap = capacity.min(MAX_WAVE_TASKS);
        let max_frames = max_frames.max(WAVE_MAX_FRAMES);
        let mut slots = Vec::with_capacity(cap);
        for _ in 0..cap {
            slots.push(WaveTaskSlot::new_idle_with_frames(max_frames));
        }
        Self {
            clock: WaveClockWindow::boxed_default(),
            slots,
            max_frames,
            staged: 0,
        }
    }
}

impl Default for SerialWaveExecutor {
    fn default() -> Self {
        Self::new(MAX_WAVE_TASKS)
    }
}

impl WaveExecutor for SerialWaveExecutor {
    fn worker_count(&self) -> usize {
        0
    }

    fn prepare_clock(&mut self) -> Option<&mut WaveClockWindow> {
        if self.staged != 0 {
            return None;
        }
        Some(&mut self.clock)
    }

    fn push_task(
        &mut self,
        owner_index: usize,
        chain: NativeRuntimeChain,
        audio: &[Frame],
        frame_offset: usize,
        stage_start: usize,
        stage_end: usize,
        compensated: bool,
        stage_arrivals: &[WaveStageArrival],
    ) -> Result<usize, NativeRuntimeChain> {
        if self.staged >= self.slots.len()
            || audio.len() > self.max_frames
            || stage_end.saturating_sub(stage_start) > MAX_WAVE_STAGES
            || (compensated && stage_arrivals.len() < stage_end.saturating_sub(stage_start))
        {
            return Err(chain);
        }
        let slot = self.staged;
        self.slots[slot].load(
            owner_index,
            chain,
            audio,
            frame_offset,
            stage_start,
            stage_end,
            compensated,
            stage_arrivals,
        );
        self.staged += 1;
        Ok(slot)
    }

    fn stage_task_in_place(
        &mut self,
        owner_index: usize,
        chain: NativeRuntimeChain,
        fallback: &mut [Frame],
        frame_offset: usize,
        stage_start: usize,
        stage_end: usize,
        compensated: bool,
        stage_arrivals: &[WaveStageArrival],
        fill: &mut dyn FnMut(&mut [Frame]) -> bool,
    ) -> Result<usize, NativeRuntimeChain> {
        let frames = fallback.len();
        if self.staged >= self.slots.len()
            || frames > self.max_frames
            || stage_end.saturating_sub(stage_start) > MAX_WAVE_STAGES
            || (compensated && stage_arrivals.len() < stage_end.saturating_sub(stage_start))
        {
            return Err(chain);
        }
        let slot = self.staged;
        if !fill(&mut self.slots[slot].buffer[..frames]) {
            return Err(chain);
        }
        self.slots[slot].load_in_place(
            owner_index,
            chain,
            frames,
            frame_offset,
            stage_start,
            stage_end,
            compensated,
            stage_arrivals,
        );
        self.staged += 1;
        Ok(slot)
    }

    fn execute_staged(&mut self) {
        let clock = &*self.clock;
        for slot in &mut self.slots[..self.staged] {
            slot.run(clock);
        }
    }

    fn reclaim_task(
        &mut self,
        slot: usize,
        audio_out: &mut [Frame],
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        self.slots[slot].take_result(audio_out)
    }

    fn reclaim_task_in_place(
        &mut self,
        slot: usize,
        _fallback: &mut [Frame],
        consume: &mut dyn FnMut(&mut [Frame]),
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        self.slots[slot].take_result_in_place(consume)
    }

    fn finish_wave(&mut self) {
        self.staged = 0;
    }

    fn slot_capacity(&self) -> usize {
        self.slots.len()
    }

    fn max_wave_frames(&self) -> usize {
        self.max_frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_wave_executor_preserves_chain_ownership_and_enforces_bounds() {
        let mut exec = SerialWaveExecutor::new(2);
        assert_eq!(exec.worker_count(), 0);
        assert!(exec.prepare_clock().is_some());

        let audio = [[0.25_f32, -0.5_f32]; 16];
        let s0 = exec
            .push_task(0, NativeRuntimeChain::empty(), &audio, 0, 0, 0, false, &[])
            .ok()
            .unwrap();
        let s1 = exec
            .push_task(1, NativeRuntimeChain::empty(), &audio, 0, 0, 0, false, &[])
            .ok()
            .unwrap();
        // Capacity bound returns the chain safely without dropping it.
        assert!(
            exec.push_task(2, NativeRuntimeChain::empty(), &audio, 0, 0, 0, false, &[])
                .is_err()
        );
        exec.execute_staged();

        let mut out = [[0.0_f32; 2]; 16];
        let (owner0, _chain0, err0) = exec.reclaim_task(s0, &mut out);
        assert_eq!(owner0, 0);
        assert!(err0.is_none());
        assert_eq!(out, audio);

        let (owner1, _chain1, err1) = exec.reclaim_task(s1, &mut out);
        assert_eq!(owner1, 1);
        assert!(err1.is_none());
        exec.finish_wave();
        assert!(exec.prepare_clock().is_some());
    }

    #[test]
    fn reclaim_task_in_place_matches_reclaim_and_skips_consume_on_error() {
        let mut exec = SerialWaveExecutor::new(2);
        assert!(exec.prepare_clock().is_some());
        let audio = [[0.25_f32, -0.5_f32]; 8];
        let s0 = exec
            .push_task(7, NativeRuntimeChain::empty(), &audio, 0, 0, 0, false, &[])
            .ok()
            .unwrap();
        exec.execute_staged();

        let mut fallback = [[0.0_f32; 2]; 8];
        let mut observed = [[0.0_f32; 2]; 8];
        let (owner, _chain, err) = exec.reclaim_task_in_place(s0, &mut fallback, &mut |frames| {
            observed.copy_from_slice(frames);
        });
        assert_eq!(owner, 7);
        assert!(err.is_none());
        assert_eq!(observed, audio);
        // Zero-copy override does not touch fallback.
        assert_eq!(fallback, [[0.0_f32; 2]; 8]);

        // Recorded slot error skips `consume` and surfaces the exact error.
        let mut slot = WaveTaskSlot::new_idle();
        slot.load(9, NativeRuntimeChain::empty(), &audio, 0, 0, 0, false, &[]);
        slot.error = Some(DeviceContractError::InvalidDescriptor);
        let mut called = false;
        let (err_owner, _chain, slot_err) = slot.take_result_in_place(&mut |_| {
            called = true;
        });
        assert_eq!(err_owner, 9);
        assert_eq!(slot_err, Some(DeviceContractError::InvalidDescriptor));
        assert!(!called);
        exec.finish_wave();
    }

    #[test]
    fn wave_stage_clock_matches_transport_stamp_history_and_incoming() {
        let mut window = WaveClockWindow {
            history_len: 2,
            incoming_len: 2,
            ..Default::default()
        };
        // delay=0 is newest history sample (frame 99), delay=1 is frame 98.
        window.history[0] = WaveStamp {
            present: true,
            transport_is_running: true,
            tempo_micro_bpm: Some(120_000_000),
            performance_frame: 99,
            arrangement_frame: 99,
            loop_pass: Some(0),
            performance_beat_raw: Some(1000),
            arrangement_beat_raw: Some(1000),
            meter: Some((4, 4)),
            cycle_beats_raw: None,
            authored_clock_epoch: None,
        };
        window.history[1] = WaveStamp {
            present: true,
            transport_is_running: true,
            tempo_micro_bpm: Some(120_000_000),
            performance_frame: 98,
            arrangement_frame: 98,
            loop_pass: Some(0),
            performance_beat_raw: Some(900),
            arrangement_beat_raw: Some(900),
            meter: Some((4, 4)),
            cycle_beats_raw: None,
            authored_clock_epoch: None,
        };
        window.incoming[0] = WaveStamp {
            present: true,
            transport_is_running: true,
            tempo_micro_bpm: Some(120_000_000),
            performance_frame: 100,
            arrangement_frame: 100,
            loop_pass: Some(0),
            performance_beat_raw: Some(1100),
            arrangement_beat_raw: Some(1100),
            meter: Some((4, 4)),
            cycle_beats_raw: None,
            authored_clock_epoch: None,
        };
        window.incoming[1] = WaveStamp {
            present: true,
            transport_is_running: true,
            tempo_micro_bpm: Some(120_000_000),
            performance_frame: 101,
            arrangement_frame: 101,
            loop_pass: Some(0),
            performance_beat_raw: Some(1200),
            arrangement_beat_raw: Some(1200),
            meter: Some((4, 4)),
            cycle_beats_raw: None,
            authored_clock_epoch: None,
        };
        let clock = WaveStageClock {
            window: &window,
            delay: 2,
        };
        assert_eq!(clock.arrangement_frame_at_offset(0), Some(98));
        assert_eq!(clock.arrangement_frame_at_offset(1), Some(99));
        assert_eq!(clock.arrangement_frame_at_offset(2), Some(100));
        assert_eq!(clock.arrangement_frame_at_offset(3), Some(101));
        assert_eq!(clock.contiguous_running_frames(0, 4), Some((98, 98)));
        assert_eq!(clock.constant_tempo_micro_bpm(0, 4), Some(120_000_000));
        assert_eq!(clock.arrangement_meter_at_offset(0), Some((4, 4)));
    }

    #[test]
    fn wave_clock_window_serves_high_pdc_delays_above_256_frames() {
        use crate::compensation::{
            CompensationLimits, CompensationRuntime, LatencyEdge, LatencyNode, LatencyPlan,
        };

        let plan = LatencyPlan::build(
            &[
                LatencyNode {
                    key: 0,
                    latency_frames: Some(4096),
                },
                LatencyNode {
                    key: 1,
                    latency_frames: Some(0),
                },
            ],
            &[LatencyEdge {
                key: 0,
                from: 0,
                to: 1,
            }],
            CompensationLimits::default(),
        )
        .unwrap();
        let mut runtime = CompensationRuntime::new(plan, CompensationLimits::default()).unwrap();
        runtime.begin_transaction().unwrap();
        for frame in 0..4096u64 {
            runtime
                .push_transport_stamp(TransportStamp {
                    authored_clock_epoch: None,
                    tempo_micro_bpm: Some(120_000_000),
                    performance_frame: frame,
                    transport_is_running: true,
                    arrangement_frame: frame,
                    loop_pass: 0,
                    performance_beat_raw: frame,
                    arrangement_beat_raw: Some(frame),
                    meter: None,
                    cycle_beats_raw: None,
                })
                .unwrap();
        }
        let incoming: Vec<Option<TransportStamp>> = (4096..4160u64)
            .map(|frame| {
                Some(TransportStamp {
                    authored_clock_epoch: None,
                    tempo_micro_bpm: Some(120_000_000),
                    performance_frame: frame,
                    transport_is_running: true,
                    arrangement_frame: frame,
                    loop_pass: 0,
                    performance_beat_raw: frame,
                    arrangement_beat_raw: Some(frame),
                    meter: None,
                    cycle_beats_raw: None,
                })
            })
            .collect();

        let mut window = WaveClockWindow::default();
        // Mix overlapping and disjoint high PDC arrival delays (>= 512 frames).
        let mut high = [4096, 512, 600, 2048, 512];
        window.fill_from_compensated_delays(
            &runtime,
            crate::compensation::IncomingStamps::Slice(&incoming),
            64,
            &mut high,
        );
        assert!(window.high_delay_len >= 3);

        for delay in [64u32, 512, 600, 2048, 4096] {
            let clock = WaveStageClock {
                window: &window,
                delay,
            };
            let origin = crate::compensation::OriginWindow::new(&runtime, &incoming, delay);
            for offset in 0..incoming.len() {
                assert_eq!(
                    clock.arrangement_frame_at_offset(offset),
                    origin.arrangement_frame_at_offset(offset),
                    "delay={delay} offset={offset}"
                );
                assert_eq!(
                    clock.performance_frame_at_offset(offset),
                    origin.performance_frame_at_offset(offset),
                    "delay={delay} offset={offset}"
                );
            }
            assert_eq!(
                clock.contiguous_running_frames(0, incoming.len()),
                origin.contiguous_running_frames(0, incoming.len()),
                "delay={delay}"
            );
        }
    }

    #[test]
    fn wave_clock_window_uniform_fast_path_matches_materialized_stamps() {
        use crate::compensation::{
            CompensationLimits, CompensationRuntime, IncomingStamps, LatencyEdge, LatencyNode,
            LatencyPlan, UniformBeatFormula, UniformStampRun,
        };

        let plan = LatencyPlan::build(
            &[
                LatencyNode {
                    key: 0,
                    latency_frames: Some(128),
                },
                LatencyNode {
                    key: 1,
                    latency_frames: Some(0),
                },
            ],
            &[LatencyEdge {
                key: 0,
                from: 0,
                to: 1,
            }],
            CompensationLimits::default(),
        )
        .unwrap();
        let mut runtime = CompensationRuntime::new(plan, CompensationLimits::default()).unwrap();
        runtime.begin_transaction().unwrap();

        let beats = UniformBeatFormula {
            factor_u64: 48_000,
            step_q: 2,
            step_r: 0,
            base_q: 0,
            base_r: 0,
        };
        let hist_run = UniformStampRun {
            len: 129,
            authored_clock_epoch: NonZeroU64::new(7),
            tempo_micro_bpm: 120_000_000,
            transport_is_running: true,
            meter: hex_project::Meter::new(4, 4).unwrap(),
            cycle_beats_raw: Some((0, 4_000)),
            loop_pass: 2,
            start_frame: 0,
            beats,
        };
        runtime
            .push_incoming_stamps(IncomingStamps::Uniform(hist_run), Some(hist_run.summary()))
            .unwrap();

        let inc_run = UniformStampRun {
            len: 64,
            start_frame: 129,
            beats: beats.shifted(129),
            ..hist_run
        };
        let materialized: Vec<Option<TransportStamp>> =
            (0..inc_run.len).map(|i| inc_run.stamp(i)).collect();

        let mut fast = WaveClockWindow::default();
        fast.fill_from_compensated_delays(&runtime, IncomingStamps::Uniform(inc_run), 128, &mut []);
        assert!(fast.uniform_incoming.is_some());
        assert!(fast.uniform_history.is_some());

        let mut slow = WaveClockWindow::default();
        slow.fill_from_compensated_delays(
            &runtime,
            IncomingStamps::Slice(&materialized),
            128,
            &mut [],
        );
        assert!(slow.uniform_incoming.is_none());

        for delay in [0u32, 32, 64, 128] {
            let cf = WaveStageClock {
                window: &fast,
                delay,
            };
            let cs = WaveStageClock {
                window: &slow,
                delay,
            };
            assert_eq!(cf.transport_is_running(), cs.transport_is_running());
            assert_eq!(
                cf.contiguous_running_frames(0, inc_run.len),
                cs.contiguous_running_frames(0, inc_run.len),
                "delay={delay}"
            );
            assert_eq!(
                cf.constant_tempo_micro_bpm(0, inc_run.len),
                cs.constant_tempo_micro_bpm(0, inc_run.len),
                "delay={delay}"
            );
            assert_eq!(
                cf.arrangement_beat_range(0, inc_run.len),
                cs.arrangement_beat_range(0, inc_run.len),
                "delay={delay}"
            );
            for offset in 0..inc_run.len {
                assert_eq!(
                    cf.arrangement_frame_at_offset(offset),
                    cs.arrangement_frame_at_offset(offset)
                );
                assert_eq!(
                    cf.performance_frame_at_offset(offset),
                    cs.performance_frame_at_offset(offset)
                );
                assert_eq!(
                    cf.authored_arrangement_frame_at_offset(offset),
                    cs.authored_arrangement_frame_at_offset(offset)
                );
                assert_eq!(
                    cf.arrangement_beat_at_offset(offset),
                    cs.arrangement_beat_at_offset(offset)
                );
                assert_eq!(cf.beat_at_offset(offset), cs.beat_at_offset(offset));
                assert_eq!(
                    cf.tempo_micro_bpm_at_offset(offset),
                    cs.tempo_micro_bpm_at_offset(offset)
                );
                assert_eq!(
                    cf.arrangement_meter_at_offset(offset),
                    cs.arrangement_meter_at_offset(offset)
                );
                assert_eq!(
                    cf.arrangement_cycle_at_offset(offset),
                    cs.arrangement_cycle_at_offset(offset)
                );
                assert_eq!(
                    cf.loop_pass_at_offset(offset),
                    cs.loop_pass_at_offset(offset)
                );
                assert_eq!(
                    cf.authored_clock_epoch_at_offset(offset),
                    cs.authored_clock_epoch_at_offset(offset)
                );
            }
        }
    }

    #[test]
    fn stage_task_in_place_matches_push_and_preserves_slot_on_abort() {
        let mut exec = SerialWaveExecutor::new(2);
        let mut fallback = [[0.0_f32; 2]; 4];
        // Aborted fill must return Err(chain) without consuming a slot.
        let aborted = exec.stage_task_in_place(
            7,
            NativeRuntimeChain::empty(),
            &mut fallback,
            0,
            0,
            0,
            false,
            &[],
            &mut |_| false,
        );
        assert!(aborted.is_err());

        // Subsequent in-place stage takes slot 0 and writes directly into the slot buffer.
        let slot = exec
            .stage_task_in_place(
                7,
                NativeRuntimeChain::empty(),
                &mut fallback,
                0,
                0,
                0,
                false,
                &[],
                &mut |buf| {
                    for (i, frame) in buf.iter_mut().enumerate() {
                        *frame = [i as f32 * 0.25, -(i as f32) * 0.5];
                    }
                    true
                },
            )
            .ok()
            .expect("slot 0 available after aborted fill");
        assert_eq!(slot, 0);
        // `SerialWaveExecutor::stage_task_in_place` bypassed `fallback`.
        assert_eq!(fallback, [[0.0; 2]; 4]);

        exec.execute_staged();
        let mut out = [[0.0_f32; 2]; 4];
        let (owner, _chain, err) = exec.reclaim_task(slot, &mut out);
        assert_eq!(owner, 7);
        assert!(err.is_none());
        assert_eq!(out, [[0.0, 0.0], [0.25, -0.5], [0.5, -1.0], [0.75, -1.5]]);
        exec.finish_wave();
    }

    #[test]
    fn wave_uniform_clock_delta_and_stage_queries_match_full_window() {
        use crate::compensation::{
            CompensationLimits, CompensationRuntime, IncomingStamps, LatencyEdge, LatencyNode,
            LatencyPlan, UniformBeatFormula, UniformStampRun,
        };

        let plan = LatencyPlan::build(
            &[
                LatencyNode {
                    key: 0,
                    latency_frames: Some(128),
                },
                LatencyNode {
                    key: 1,
                    latency_frames: Some(0),
                },
            ],
            &[LatencyEdge {
                key: 0,
                from: 0,
                to: 1,
            }],
            CompensationLimits::default(),
        )
        .unwrap();
        let mut runtime = CompensationRuntime::new(plan, CompensationLimits::default()).unwrap();
        runtime.set_direct_commit(true);
        runtime.begin_transaction().unwrap();

        let beats = UniformBeatFormula {
            factor_u64: 48_000,
            step_q: 2,
            step_r: 7,
            base_q: 10,
            base_r: 3,
        };
        let hist_run = UniformStampRun {
            len: 129,
            authored_clock_epoch: NonZeroU64::new(3),
            tempo_micro_bpm: 120_000_000,
            transport_is_running: true,
            meter: hex_project::Meter::new(4, 4).unwrap(),
            cycle_beats_raw: Some((0, 4_000)),
            loop_pass: 1,
            start_frame: 0,
            beats,
        };
        runtime
            .push_incoming_stamps(IncomingStamps::Uniform(hist_run), Some(hist_run.summary()))
            .unwrap();
        runtime.commit_transaction().unwrap();

        let inc0 = UniformStampRun {
            len: 64,
            start_frame: 129,
            beats: beats.shifted(129),
            ..hist_run
        };
        let mut w0 = WaveClockWindow::default();
        w0.fill_from_compensated_delays(&runtime, IncomingStamps::Uniform(inc0), 128, &mut []);
        let u0 = w0.uniform_clock().expect("pure uniform clock");

        // Advance one block of 64 frames in compensation history + incoming.
        runtime.begin_transaction().unwrap();
        runtime
            .push_incoming_stamps(IncomingStamps::Uniform(inc0), Some(inc0.summary()))
            .unwrap();
        runtime.commit_transaction().unwrap();
        let inc1 = UniformStampRun {
            len: 64,
            start_frame: 193,
            beats: beats.shifted(193),
            ..hist_run
        };
        let mut w1 = WaveClockWindow::default();
        w1.fill_from_compensated_delays(&runtime, IncomingStamps::Uniform(inc1), 128, &mut []);
        let u1 = w1.uniform_clock().expect("advanced uniform clock");

        assert_eq!(u1.frame_delta_from(&u0), Some(64));
        let advanced = u0.advanced(64).expect("advance by 64");
        assert_eq!(advanced, u1);

        // Non-matching tempo or length must reject delta reuse.
        let mut diff_tempo = u1;
        diff_tempo.uniform_incoming.tempo_micro_bpm = 128_000_000;
        assert_eq!(diff_tempo.frame_delta_from(&u0), None);
        let mut diff_len = u1;
        diff_len.incoming_len = 32;
        assert_eq!(diff_len.frame_delta_from(&u0), None);

        // Every NativeInstrumentClock query on WaveUniformStageClock must match WaveStageClock.
        for delay in [0u32, 32, 64, 128] {
            let cu = WaveUniformStageClock {
                uniform: &advanced,
                delay,
            };
            let cw = WaveStageClock { window: &w1, delay };
            assert_eq!(cu.transport_is_running(), cw.transport_is_running());
            assert_eq!(
                cu.contiguous_running_frames(0, inc1.len),
                cw.contiguous_running_frames(0, inc1.len)
            );
            assert_eq!(
                cu.constant_tempo_micro_bpm(0, inc1.len),
                cw.constant_tempo_micro_bpm(0, inc1.len)
            );
            assert_eq!(
                cu.arrangement_beat_range(0, inc1.len),
                cw.arrangement_beat_range(0, inc1.len)
            );
            for offset in 0..inc1.len {
                assert_eq!(
                    cu.arrangement_frame_at_offset(offset),
                    cw.arrangement_frame_at_offset(offset)
                );
                assert_eq!(
                    cu.performance_frame_at_offset(offset),
                    cw.performance_frame_at_offset(offset)
                );
                assert_eq!(
                    cu.authored_arrangement_frame_at_offset(offset),
                    cw.authored_arrangement_frame_at_offset(offset)
                );
                assert_eq!(
                    cu.arrangement_beat_at_offset(offset),
                    cw.arrangement_beat_at_offset(offset)
                );
                assert_eq!(cu.beat_at_offset(offset), cw.beat_at_offset(offset));
                assert_eq!(
                    cu.tempo_micro_bpm_at_offset(offset),
                    cw.tempo_micro_bpm_at_offset(offset)
                );
                assert_eq!(
                    cu.arrangement_meter_at_offset(offset),
                    cw.arrangement_meter_at_offset(offset)
                );
                assert_eq!(
                    cu.arrangement_cycle_at_offset(offset),
                    cw.arrangement_cycle_at_offset(offset)
                );
                assert_eq!(
                    cu.loop_pass_at_offset(offset),
                    cw.loop_pass_at_offset(offset)
                );
                assert_eq!(
                    cu.authored_clock_epoch_at_offset(offset),
                    cw.authored_clock_epoch_at_offset(offset)
                );
            }
        }
    }
}
