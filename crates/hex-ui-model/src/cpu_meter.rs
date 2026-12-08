//! UI-side smoothing and overload hold for the audio callback load meter.
use crate::cpu_profiler::{LoadHistory, LoadHistoryPoint};
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_millis(100);
const HOLD: Duration = Duration::from_secs(3);

/// Audio callback timing counters observed from the audio status channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuSample {
    pub elapsed: u64,
    pub budget: u64,
    pub peak: u32,
    pub frames: u32,
    pub rate: u32,
}

#[derive(Default)]
pub struct CpuMeter {
    source: Option<u64>,
    last_update: Option<Instant>,
    average: Option<f64>,
    sample: CpuSample,
    baseline: u64,
    count: u64,
    window_start_count: u64,
    lit_until: Option<Instant>,
    shown: bool,
    history: LoadHistory,
}

impl CpuMeter {
    pub fn observe(&mut self, input: Option<(u64, CpuSample, u64)>, now: Instant) -> bool {
        self.observe_with_window_peak(input, None, now)
    }

    /// Observe callback timing counters alongside an optional drained per-window
    /// spike peak (in hundredths of a percent). The `drain_window_peak` closure
    /// is invoked only when a 100 ms sample window completes so faster 60 Hz
    /// ticks never lose intra-window spikes.
    pub fn observe_with_window_peak(
        &mut self,
        input: Option<(u64, CpuSample, u64)>,
        window_peak_hundredths: Option<&dyn Fn() -> u32>,
        now: Instant,
    ) -> bool {
        let Some((source, sample, misses)) = input else {
            let changed = self.source.is_some();
            *self = Self::default();
            return changed;
        };
        let source_changed = self.source != Some(source);
        if source_changed {
            *self = Self {
                source: Some(source),
                ..Self::default()
            };
        }
        let previous_shown = self.shown;
        let previous_count = self.count;
        self.count = misses.saturating_sub(self.baseline);
        if self.count > previous_count {
            self.lit_until = now.checked_add(HOLD);
        }
        self.shown = self.lit_until.is_some_and(|until| now < until);
        let due = self
            .last_update
            .is_none_or(|last| now.saturating_duration_since(last) >= INTERVAL);
        if !due {
            return source_changed
                || previous_shown != self.shown
                || (self.shown && self.count != previous_count);
        }
        self.last_update = Some(now);
        let previous_percent = self.percent();
        let previous_sample = self.sample;
        let elapsed = sample.elapsed.wrapping_sub(previous_sample.elapsed);
        let budget = sample.budget.wrapping_sub(previous_sample.budget);
        self.sample = if sample.frames != 0 && sample.rate != 0 && budget != 0 {
            let drained_peak = window_peak_hundredths.map(|drain| drain());
            let missed_in_window = self
                .count
                .saturating_sub(self.window_start_count)
                .min(u64::from(u32::MAX)) as u32;
            self.window_start_count = self.count;
            let value = elapsed as f64 * 100.0 / budget as f64;
            self.average = Some(self.average.map_or(value, |old| old * 0.7 + value * 0.3));
            let spike_pct = drained_peak
                .map(|raw| f64::from(raw) / 100.0)
                .unwrap_or(value)
                .max(value);
            self.history.push(LoadHistoryPoint {
                average_pct: value.min(9999.0) as f32,
                spike_pct: spike_pct.min(9999.0) as f32,
                missed_callbacks: missed_in_window,
            });
            sample
        } else {
            // Callback counters are read independently. Keep both baselines
            // until there is a measured period, while publishing current metadata.
            CpuSample {
                elapsed: previous_sample.elapsed,
                budget: previous_sample.budget,
                ..sample
            }
        };
        source_changed
            || previous_percent != self.percent()
            || previous_sample.peak != sample.peak
            || previous_sample.frames != sample.frames
            || previous_sample.rate != sample.rate
            || previous_shown != self.shown
            || (self.shown && self.count != previous_count)
    }

    pub fn reset(&mut self, misses: u64) {
        self.baseline = misses;
        self.count = 0;
        self.window_start_count = 0;
        self.sample.peak = 0;
        self.lit_until = None;
        self.shown = false;
        self.history.clear();
    }

    /// Reset peak/history and anchor the deadline-miss baseline for `source`
    /// (even before the first `observe` poll). When `source` changes (or is
    /// `None`), also clears cumulative timing counters so a replacement output
    /// cannot underflow against the previous output's monotonic counters.
    pub fn reset_for_source(&mut self, source: Option<u64>, misses: u64) {
        if self.source != source {
            *self = Self {
                source,
                ..Self::default()
            };
        }
        self.reset(misses);
    }

    /// Deadline misses observed for `source` since the latest reset. A new or
    /// replaced output identity starts cleanly from its raw count without underflow.
    pub fn misses_since_reset(&self, source: Option<u64>, raw_misses: u64) -> u64 {
        if source.is_some() && self.source == source {
            raw_misses.saturating_sub(self.baseline)
        } else {
            raw_misses
        }
    }

    pub fn average_percent(&self) -> Option<f64> {
        self.average
    }

    pub fn peak_percent(&self) -> f64 {
        f64::from(self.sample.peak) / 100.0
    }

    pub fn frames(&self) -> u32 {
        self.sample.frames
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample.rate
    }

    pub fn over_budget_count(&self) -> u64 {
        self.count
    }

    pub fn buffer_budget_ms(&self) -> Option<f64> {
        if self.sample.frames == 0 || self.sample.rate == 0 {
            return None;
        }
        Some(f64::from(self.sample.frames) * 1000.0 / f64::from(self.sample.rate))
    }

    pub fn history(&self) -> &LoadHistory {
        &self.history
    }

    /// Displayed whole-percentage readout rounded identically to [`Self::label`].
    pub fn percent(&self) -> Option<u32> {
        self.average
            .map(|value| value.clamp(0.0, 9999.0).round_ties_even() as u32)
    }

    pub fn label(&self) -> String {
        self.percent()
            .map_or_else(|| "cpu —".to_owned(), |pct| format!("cpu {pct}%"))
    }

    pub fn warning(&self) -> bool {
        self.shown
    }

    pub fn fraction(&self) -> f32 {
        self.average.unwrap_or(0.0).clamp(0.0, 100.0) as f32 / 100.0
    }

    pub fn description(&self) -> String {
        if self.average.is_none() {
            return "audio callback load · output unavailable".into();
        }
        let frame_unit = if self.sample.frames == 1 {
            "frame"
        } else {
            "frames"
        };
        let callback_unit = if self.count == 1 {
            "callback"
        } else {
            "callbacks"
        };
        format!(
            "audio callback load · peak {:.1}% · {} {frame_unit} · {} hz · {} {callback_unit} over budget · click to open performance profiler",
            f64::from(self.sample.peak) / 100.0,
            self.sample.frames,
            self.sample.rate,
            self.count
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(elapsed: u64, budget: u64, peak: u32) -> CpuSample {
        CpuSample {
            elapsed,
            budget,
            peak,
            frames: 256,
            rate: 44_100,
        }
    }

    #[test]
    fn smoothing_throttling_peak_reset_and_overload_hold() {
        let now = Instant::now();
        let mut meter = CpuMeter::default();
        assert_eq!(meter.label(), "cpu —");
        assert!(meter.observe(Some((1, sample(10, 100, 1000), 0)), now));
        assert_eq!(meter.label(), "cpu 10%");
        assert!((meter.fraction() - 0.1).abs() < f32::EPSILON);
        assert!(!meter.observe(
            Some((1, sample(60, 200, 5000), 0)),
            now + Duration::from_millis(20)
        ));
        let one_frame = CpuSample {
            frames: 1,
            ..sample(60, 200, 5000)
        };
        assert!(meter.observe(Some((1, one_frame, 1)), now + INTERVAL));
        assert_eq!(meter.label(), "cpu 22%");
        assert!(meter.warning());
        assert!(
            meter
                .description()
                .contains("1 frame · 44100 hz · 1 callback over budget")
        );
        assert!(meter.observe(Some((1, sample(110, 300, 5000), 1)), now + INTERVAL + HOLD));
        assert!(!meter.warning());
        meter.reset(1);
        assert!(meter.description().contains("0 callbacks over budget"));
        assert!(meter.observe(None, now + INTERVAL + HOLD));
        assert_eq!(meter.label(), "cpu —");
    }

    #[test]
    fn incomplete_timing_observations_preserve_callback_work_for_the_next_budget() {
        let start = Instant::now();
        let mut meter = CpuMeter::default();
        meter.observe(Some((1, sample(20, 100, 2000), 0)), start);

        // A poll read the new elapsed count before the matching budget increment.
        meter.observe(Some((1, sample(100, 100, 8000), 1)), start + INTERVAL);
        assert_eq!(meter.label(), "cpu 20%");
        assert!(meter.warning());
        assert!(meter.description().contains("peak 80.0%"));
        meter.observe(Some((1, sample(100, 200, 8000), 1)), start + INTERVAL * 2);
        assert_eq!(meter.label(), "cpu 38%");
        // A complete period with zero measured work must still lower the average.
        meter.observe(Some((1, sample(100, 300, 8000), 1)), start + INTERVAL * 3);
        assert_eq!(meter.label(), "cpu 27%");

        // A fresh output can publish its first budget before its sample rate.
        let first = sample(80, 100, 8000);
        meter.observe(
            Some((2, CpuSample { rate: 0, ..first }, 0)),
            start + INTERVAL * 4,
        );
        assert_eq!(meter.label(), "cpu —");
        meter.observe(Some((2, first, 0)), start + INTERVAL * 5);
        assert_eq!(meter.label(), "cpu 80%");
    }

    #[test]
    fn replacement_output_resets_the_old_peak_and_miss_count() {
        let now = Instant::now();
        let mut meter = CpuMeter::default();
        meter.observe(Some((1, sample(100, 100, 10_000), 3)), now);
        assert!(meter.description().contains("3 callbacks over budget"));
        meter.observe(Some((1, sample(200, 200, 10_000), 4)), now + INTERVAL);
        meter.observe(Some((2, sample(5, 100, 500), 0)), now + INTERVAL * 2);
        assert_eq!(meter.label(), "cpu 5%");
        assert!(!meter.warning());
        assert!(meter.description().contains("0 callbacks over budget"));
    }

    #[test]
    fn window_peak_and_history_drain_only_on_interval_and_reset_cleanly() {
        use std::cell::Cell;
        let now = Instant::now();
        let mut meter = CpuMeter::default();
        let drains = Cell::new(0_u32);
        let drain_95 = || {
            drains.set(drains.get() + 1);
            9500_u32
        };

        meter.observe_with_window_peak(Some((1, sample(20, 100, 9500), 0)), Some(&drain_95), now);
        assert_eq!(drains.get(), 1);
        assert_eq!(meter.history().samples().len(), 1);
        let first = meter.history().samples().next().unwrap();
        assert!((first.average_pct - 20.0).abs() < 0.01);
        assert!((first.spike_pct - 95.0).abs() < 0.01);
        assert_eq!(first.missed_callbacks, 0);

        // Sub-interval tick must not drain the window peak.
        meter.observe_with_window_peak(
            Some((1, sample(40, 200, 12_000), 1)),
            Some(&drain_95),
            now + Duration::from_millis(20),
        );
        assert_eq!(drains.get(), 1);

        // Next 100ms interval records spike and missed callbacks in that window.
        let drain_120 = || {
            drains.set(drains.get() + 1);
            12_000_u32
        };
        meter.observe_with_window_peak(
            Some((1, sample(40, 200, 12_000), 2)),
            Some(&drain_120),
            now + INTERVAL,
        );
        assert_eq!(drains.get(), 2);
        assert_eq!(meter.history().samples().len(), 2);
        let second = meter.history().samples().nth(1).unwrap();
        assert!((second.spike_pct - 120.0).abs() < 0.01);
        assert_eq!(second.missed_callbacks, 2);
        assert!(meter.buffer_budget_ms().is_some());
        assert!(
            meter
                .description()
                .contains("click to open performance profiler")
        );

        meter.reset(2);
        assert!(meter.history().is_empty());
        assert_eq!(meter.over_budget_count(), 0);
        assert_eq!(meter.peak_percent(), 0.0);
    }

    #[test]
    fn misses_since_reset_tracks_delta_per_source_and_handles_replacement_without_underflow() {
        let now = Instant::now();
        let mut meter = CpuMeter::default();

        // Before any observe call, raw count passes through directly.
        assert_eq!(meter.misses_since_reset(Some(7), 42), 42);

        // Reset before first observe anchors the source baseline cleanly.
        meter.reset_for_source(Some(7), 42);
        assert_eq!(meter.misses_since_reset(Some(7), 42), 0);
        assert_eq!(meter.misses_since_reset(Some(7), 45), 3);

        // Saturating subtraction guards against stale/lower raw values.
        assert_eq!(meter.misses_since_reset(Some(7), 10), 0);

        // A replaced output identity never reuses the old output's baseline.
        assert_eq!(meter.misses_since_reset(Some(8), 0), 0);
        assert_eq!(meter.misses_since_reset(Some(8), 2), 2);
        assert_eq!(meter.misses_since_reset(None, 5), 5);

        // Observing the new output replaces the active source and resets baseline.
        meter.observe(Some((8, sample(10, 100, 1000), 2)), now);
        assert_eq!(meter.misses_since_reset(Some(8), 2), 2);
        meter.reset_for_source(Some(8), 2);
        assert_eq!(meter.misses_since_reset(Some(8), 2), 0);
        assert_eq!(meter.misses_since_reset(Some(8), 6), 4);
    }

    #[test]
    fn reset_for_source_on_replacement_output_clears_cumulative_counters_without_spike() {
        let now = Instant::now();
        let mut meter = CpuMeter::default();
        meter.observe(Some((1, sample(500_000, 1_000_000, 5000), 2)), now);
        assert_eq!(meter.label(), "cpu 50%");

        // Audio output is replaced with id=2 (fresh small counters), and the user
        // clicks Reset before the next observe tick arrives.
        meter.reset_for_source(Some(2), 0);
        assert_eq!(meter.average_percent(), None);
        meter.observe(
            Some((2, sample(10, 100, 1000), 0)),
            now + Duration::from_millis(10),
        );
        assert_eq!(
            meter.label(),
            "cpu 10%",
            "replacement output after reset_for_source must compute 10%, not wrapping_sub spike"
        );
        let point = meter.history().samples().next().unwrap();
        assert!((point.average_pct - 10.0).abs() < 0.01);

        // Resetting with None clears the active source and resets state cleanly.
        meter.reset_for_source(None, 0);
        assert_eq!(meter.average_percent(), None);
        assert_eq!(meter.label(), "cpu —");
    }
}
