//! Shared wave clock snapshots and stage-delayed clock views.

use super::{
    WAVE_CLOCK_HIGH_DELAY_WINDOWS, WAVE_CLOCK_HISTORY_FRAMES, WAVE_MAX_FRAMES, WaveUniformClock,
};
use crate::compensation::TransportStamp;
use crate::scalar_automation::{MAX_SCALAR_AUTOMATION_BINDINGS, PreparedBinding};
use hex_lattice::{
    ExternalParameterAutomation, NativeExternalAutomation, NativeExternalAutomationSet,
    NativeInstrumentClock, NormalizedAutomationValue, ProcessorInstanceIdentity,
};
use hex_lattice_contract::DeviceAutomationTarget;
use std::num::NonZeroU64;

#[derive(Clone, Debug)]
struct WaveExternalGroup {
    identity: Option<ProcessorInstanceIdentity>,
    frame_offset: usize,
    frames: usize,
    target_len: usize,
    targets: [DeviceAutomationTarget; MAX_SCALAR_AUTOMATION_BINDINGS],
    /// `f32::NAN` encodes `None` (uncovered frame); finite `0.0..=1.0` encodes `Some`.
    values: [[f32; WAVE_MAX_FRAMES]; MAX_SCALAR_AUTOMATION_BINDINGS],
}

impl Default for WaveExternalGroup {
    fn default() -> Self {
        Self {
            identity: None,
            frame_offset: 0,
            frames: 0,
            target_len: 0,
            targets: [DeviceAutomationTarget::HostInputGain; MAX_SCALAR_AUTOMATION_BINDINGS],
            values: [[f32::NAN; WAVE_MAX_FRAMES]; MAX_SCALAR_AUTOMATION_BINDINGS],
        }
    }
}

impl ExternalParameterAutomation for WaveExternalGroup {
    fn frames(&self) -> usize {
        self.frames
    }

    fn targets(&self) -> &[DeviceAutomationTarget] {
        &self.targets[..self.target_len]
    }

    fn value_at(
        &self,
        target: DeviceAutomationTarget,
        offset: usize,
    ) -> Option<NormalizedAutomationValue> {
        if offset >= self.frames {
            return None;
        }
        let index = self.targets[..self.target_len]
            .binary_search(&target)
            .ok()?;
        let raw = self.values[index][offset];
        if raw.is_nan() {
            None
        } else {
            NormalizedAutomationValue::new(raw).ok()
        }
    }
}

/// Preallocated, zero-allocation snapshot of active recorded scalar automation
/// groups copied once per wave into [`WaveClockWindow`] so automated tracks and
/// return buses execute in parallel across worker threads.
#[derive(Clone, Debug)]
pub(super) struct WaveExternalAutomation {
    group_len: usize,
    groups: [WaveExternalGroup; MAX_SCALAR_AUTOMATION_BINDINGS],
}

impl Default for WaveExternalAutomation {
    fn default() -> Self {
        Self {
            group_len: 0,
            groups: std::array::from_fn(|_| WaveExternalGroup::default()),
        }
    }
}

impl WaveExternalAutomation {
    #[inline]
    fn clear(&mut self) {
        self.group_len = 0;
    }

    #[inline]
    fn is_active(&self) -> bool {
        self.group_len > 0
    }

    fn fill(
        &mut self,
        bindings: &[PreparedBinding],
        external: &dyn NativeExternalAutomationSet,
        max_frames: usize,
    ) {
        self.group_len = 0;
        let clamped = max_frames.min(WAVE_MAX_FRAMES);
        for slice in bindings.chunk_by(|a, b| a.input.identity() == b.input.identity()) {
            if self.group_len >= MAX_SCALAR_AUTOMATION_BINDINGS {
                break;
            }
            let identity = slice[0].input.identity();
            let Some(window) = external.window(identity) else {
                continue;
            };
            let targets = window.values.targets();
            if targets.is_empty() || targets.len() > MAX_SCALAR_AUTOMATION_BINDINGS {
                continue;
            }
            let frames = window.values.frames().min(clamped);
            let group = &mut self.groups[self.group_len];
            group.identity = Some(window.identity);
            group.frame_offset = window.frame_offset;
            group.frames = frames;
            group.target_len = targets.len();
            group.targets[..targets.len()].copy_from_slice(targets);
            for (t_idx, &target) in targets.iter().enumerate() {
                let lane = &mut group.values[t_idx][..frames];
                for (offset, dst) in lane.iter_mut().enumerate() {
                    *dst = window
                        .values
                        .value_at(target, offset)
                        .map_or(f32::NAN, NormalizedAutomationValue::get);
                }
            }
            self.group_len += 1;
        }
    }
}

impl NativeExternalAutomationSet for WaveExternalAutomation {
    fn window(&self, identity: ProcessorInstanceIdentity) -> Option<NativeExternalAutomation<'_>> {
        let group = self.groups[..self.group_len]
            .iter()
            .find(|group| group.identity == Some(identity))?;
        Some(NativeExternalAutomation {
            identity,
            frame_offset: group.frame_offset,
            values: group,
        })
    }
}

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
    pub(super) uniform_incoming: Option<crate::compensation::UniformStampRun>,
    pub(super) uniform_history: Option<crate::compensation::UniformStampRun>,
    pub history: [WaveStamp; WAVE_CLOCK_HISTORY_FRAMES],
    pub incoming: [WaveStamp; WAVE_MAX_FRAMES],
    pub(super) high_delays: Box<[WaveDelayWindow]>,
    pub(super) external: Box<WaveExternalAutomation>,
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
            external: Box::new(WaveExternalAutomation::default()),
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
        self.external.clear();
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
        self.external.clear();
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
        self.external.clear();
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

    /// Copy active recorded scalar automation values for this wave into the
    /// preallocated snapshot so automated tracks and returns execute in parallel.
    pub(crate) fn fill_external_automation(
        &mut self,
        bindings: &[PreparedBinding],
        external: &dyn NativeExternalAutomationSet,
        frames: usize,
    ) {
        self.external.fill(bindings, external, frames);
    }

    #[inline]
    pub(super) fn external_automation(&self) -> Option<&dyn NativeExternalAutomationSet> {
        self.external
            .is_active()
            .then_some(self.external.as_ref() as &dyn NativeExternalAutomationSet)
    }

    /// Extract a compact `Copy` uniform-tempo snapshot when this window uses
    /// the pure uniform fast path (`history_len == 0 && high_delay_len == 0`
    /// and no external scalar automation snapshot is attached).
    #[inline]
    pub fn uniform_clock(&self) -> Option<WaveUniformClock> {
        let uniform_incoming = self.uniform_incoming?;
        if self.history_len != 0 || self.high_delay_len != 0 || self.external.is_active() {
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

/// Borrowed view of a `WaveClockWindow` at one stage's arrival delay.
pub struct WaveStageClock<'a> {
    pub(super) window: &'a WaveClockWindow,
    pub(super) delay: u32,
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
