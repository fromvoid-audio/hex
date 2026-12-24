//! Pure UI data model for the audio performance profiler modal.
//!
//! Tracks bounded callback load/spike history, smoothing + peak holds for
//! per-track/return and per-device render-work contributors, descending impact
//! ranking, and concise lowercase diagnostic summaries.
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

/// Number of 100 ms windows retained in the live load/spike sparkline (~4.8 s).
pub const HISTORY_CAPACITY: usize = 48;

const STALE: Duration = Duration::from_secs(3);

/// One 100 ms observation window in the profiler's callback load timeline.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LoadHistoryPoint {
    /// Window average callback work as a percentage of buffer budget.
    pub average_pct: f32,
    /// Worst single callback inside this window as a percentage of buffer budget.
    pub spike_pct: f32,
    /// Number of callbacks that exceeded 100% of buffer budget in this window.
    pub missed_callbacks: u32,
}

/// Bounded ring buffer of recent callback load and spike windows.
#[derive(Clone, Debug, Default)]
pub struct LoadHistory {
    samples: VecDeque<LoadHistoryPoint>,
}

impl LoadHistory {
    pub fn push(&mut self, point: LoadHistoryPoint) {
        if self.samples.len() >= HISTORY_CAPACITY {
            self.samples.pop_front();
        }
        self.samples.push_back(point);
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }

    pub fn samples(&self) -> impl ExactSizeIterator<Item = &LoadHistoryPoint> {
        self.samples.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Maximum spike or average percentage across the retained timeline,
    /// floored at 100% so the sparkline always shows the 100% budget line.
    pub fn chart_ceiling_pct(&self) -> f32 {
        let max_seen = self
            .samples
            .iter()
            .fold(0.0_f32, |acc, p| acc.max(p.average_pct).max(p.spike_pct));
        if max_seen <= 100.0 {
            100.0
        } else {
            (max_seen * 1.1).min(400.0)
        }
    }
}

/// Canonical owner key for Track / Return render-work entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TrackOwnerKey {
    Track(u64),
    Return(u64),
}

/// Copy of one sampled render-work reading from `hex-engine`/`hex-lattice`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImpactSample {
    pub epoch: u16,
    pub sequence: u16,
    pub hundredths_percent: u32,
}

#[derive(Clone, Copy, Debug)]
struct TrackedEntry {
    sample: ImpactSample,
    received: Instant,
    smoothed_hundredths: f32,
    peak_hundredths: f32,
    progress_verified: bool,
}

impl TrackedEntry {
    fn new(sample: ImpactSample, now: Instant) -> Self {
        Self {
            sample,
            received: now,
            smoothed_hundredths: 0.0,
            peak_hundredths: 0.0,
            progress_verified: false,
        }
    }

    fn observe(&mut self, sample: ImpactSample, now: Instant, elapsed_secs: f32) -> bool {
        if elapsed_secs > STALE.as_secs_f32() {
            self.progress_verified = false;
        }
        self.smoothed_hundredths *= (-elapsed_secs).exp();
        if self.sample != sample {
            self.progress_verified = elapsed_secs <= STALE.as_secs_f32();
            self.sample = sample;
            self.received = now;
            if self.progress_verified {
                let value = sample.hundredths_percent as f32;
                self.peak_hundredths = self.peak_hundredths.max(value);
                if value >= self.smoothed_hundredths {
                    self.smoothed_hundredths = value;
                    return true;
                }
            }
        }
        false
    }
}

/// One ranked contributor row (track, return, or device).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RankedImpact<K> {
    pub key: K,
    /// Smoothed current impact as a percentage of rendered audio duration.
    pub current_pct: f32,
    /// Peak observed impact since modal open or last reset.
    pub peak_pct: f32,
}

/// Smoothed + peak-held render-work tracker for a set of canonical owners.
#[derive(Clone, Debug)]
pub struct ImpactTracker<K: Ord + Copy> {
    entries: BTreeMap<K, TrackedEntry>,
}

impl<K: Ord + Copy> Default for ImpactTracker<K> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }
}

impl<K: Ord + Copy> ImpactTracker<K> {
    /// True when this measurement drives the displayed value. Keep any
    /// matching breakdown while that value decays over quieter updates.
    pub fn observe(
        &mut self,
        key: K,
        sample: ImpactSample,
        now: Instant,
        elapsed_secs: f32,
    ) -> bool {
        use std::collections::btree_map::Entry;
        match self.entries.entry(key) {
            Entry::Occupied(mut entry) => entry.get_mut().observe(sample, now, elapsed_secs),
            Entry::Vacant(entry) => {
                entry.insert(TrackedEntry::new(sample, now));
                false
            }
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn reset_peaks(&mut self) {
        for entry in self.entries.values_mut() {
            entry.peak_hundredths = entry.smoothed_hundredths;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Return verified, non-stale contributors sorted descending by current
    /// impact (with peak impact and key as deterministic tie-breakers).
    pub fn ranked(&self, now: Instant, limit: usize) -> Vec<RankedImpact<K>> {
        let mut rows: Vec<RankedImpact<K>> = self
            .entries
            .iter()
            .filter_map(|(&key, entry)| {
                if !entry.progress_verified || now.saturating_duration_since(entry.received) > STALE
                {
                    return None;
                }
                Some(RankedImpact {
                    key,
                    current_pct: entry.smoothed_hundredths / 100.0,
                    peak_pct: entry.peak_hundredths / 100.0,
                })
            })
            .collect();
        rows.sort_by(|a, b| {
            b.current_pct
                .total_cmp(&a.current_pct)
                .then_with(|| b.peak_pct.total_cmp(&a.peak_pct))
                .then_with(|| a.key.cmp(&b.key))
        });
        rows.truncate(limit);
        rows
    }
}

/// Format nanoseconds as lowercase milliseconds (e.g. `2.90 ms`, `12.4 ms`).
pub fn format_ms_from_ns(ns: u64) -> String {
    format_ms(ns as f64 / 1_000_000.0)
}

/// Format milliseconds cleanly for compact monospace readouts.
pub fn format_ms(ms: f64) -> String {
    if !ms.is_finite() || ms < 0.0 {
        return "—".to_owned();
    }
    if ms < 10.0 {
        format!("{ms:.2} ms")
    } else if ms < 100.0 {
        format!("{ms:.1} ms")
    } else {
        format!("{ms:.0} ms")
    }
}

/// Format a percentage for compact profiler readouts.
pub fn format_pct(pct: f64) -> String {
    if !pct.is_finite() || pct < 0.0 {
        return "—".to_owned();
    }
    let clamped = pct.min(9999.0);
    if clamped < 10.0 {
        format!("{clamped:.1}%")
    } else {
        format!("{clamped:.0}%")
    }
}

/// Semantic severity tier corresponding to [`performance_verdict`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PerformanceSeverity {
    Offline,
    Healthy,
    Warning,
    Critical,
}

/// Classify the current performance telemetry into a semantic severity tier.
pub fn performance_severity(
    avg_pct: Option<f64>,
    peak_pct: f64,
    over_budget: u64,
    disk_underruns: u64,
    degraded_plugins: usize,
) -> PerformanceSeverity {
    if avg_pct.is_none() {
        return PerformanceSeverity::Offline;
    }
    if degraded_plugins > 0 || disk_underruns > 0 || over_budget > 0 || peak_pct >= 100.0 {
        return PerformanceSeverity::Critical;
    }
    if peak_pct >= 75.0 || avg_pct.is_some_and(|avg| avg >= 70.0) {
        return PerformanceSeverity::Warning;
    }
    PerformanceSeverity::Healthy
}

/// Concise lowercase status verdict explaining the current performance state.
pub fn performance_verdict(
    avg_pct: Option<f64>,
    peak_pct: f64,
    over_budget: u64,
    disk_underruns: u64,
    degraded_plugins: usize,
) -> &'static str {
    if avg_pct.is_none() {
        return "audio output unavailable";
    }
    if degraded_plugins > 0 {
        return "vst3 plugin degraded";
    }
    if disk_underruns > 0 {
        return "disk streaming underruns";
    }
    if over_budget > 0 || peak_pct >= 100.0 {
        return "spiking over budget";
    }
    if peak_pct >= 75.0 || avg_pct.is_some_and(|avg| avg >= 70.0) {
        return "near budget ceiling";
    }
    "within budget"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_history_caps_at_capacity_and_tracks_chart_ceiling() {
        let mut history = LoadHistory::default();
        assert_eq!(history.chart_ceiling_pct(), 100.0);
        for i in 0..(HISTORY_CAPACITY + 10) {
            history.push(LoadHistoryPoint {
                average_pct: i as f32,
                spike_pct: i as f32 * 2.5,
                missed_callbacks: 0,
            });
        }
        assert_eq!(history.samples().len(), HISTORY_CAPACITY);
        assert_eq!(history.samples().next().unwrap().average_pct, 10.0);
        assert!(history.chart_ceiling_pct() > 100.0);
        history.clear();
        assert!(history.is_empty());
        assert_eq!(history.chart_ceiling_pct(), 100.0);
    }

    #[test]
    fn impact_tracker_verifies_progress_ranks_descending_and_resets_peaks() {
        let now = Instant::now();
        let mut tracker = ImpactTracker::default();
        let a = TrackOwnerKey::Track(1);
        let b = TrackOwnerKey::Track(2);
        let c = TrackOwnerKey::Return(1);

        // First observation establishes baseline without claiming verified progress yet.
        tracker.observe(
            a,
            ImpactSample {
                epoch: 1,
                sequence: 1,
                hundredths_percent: 400,
            },
            now,
            0.1,
        );
        tracker.observe(
            b,
            ImpactSample {
                epoch: 1,
                sequence: 1,
                hundredths_percent: 1200,
            },
            now,
            0.1,
        );
        tracker.observe(
            c,
            ImpactSample {
                epoch: 1,
                sequence: 1,
                hundredths_percent: 800,
            },
            now,
            0.1,
        );
        assert!(tracker.ranked(now, 8).is_empty());

        // Second observation with advancing sequence verifies progress and ranks descending.
        let t1 = now + Duration::from_millis(100);
        tracker.observe(
            a,
            ImpactSample {
                epoch: 1,
                sequence: 2,
                hundredths_percent: 400,
            },
            t1,
            0.1,
        );
        assert!(tracker.observe(
            b,
            ImpactSample {
                epoch: 1,
                sequence: 2,
                hundredths_percent: 1850,
            },
            t1,
            0.1,
        ));
        tracker.observe(
            c,
            ImpactSample {
                epoch: 1,
                sequence: 2,
                hundredths_percent: 900,
            },
            t1,
            0.1,
        );
        let ranked = tracker.ranked(t1, 2);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].key, b);
        assert!((ranked[0].current_pct - 18.5).abs() < 0.01);
        assert!((ranked[0].peak_pct - 18.5).abs() < 0.01);
        assert_eq!(ranked[1].key, c);

        // Lower subsequent sample decays current while retaining peak until reset.
        let t2 = t1 + Duration::from_millis(500);
        assert!(!tracker.observe(
            b,
            ImpactSample {
                epoch: 1,
                sequence: 3,
                hundredths_percent: 200,
            },
            t2,
            0.5,
        ));
        let after_decay = tracker.ranked(t2, 8);
        let b_row = after_decay.iter().find(|row| row.key == b).unwrap();
        assert!(b_row.current_pct < b_row.peak_pct);
        assert!((b_row.peak_pct - 18.5).abs() < 0.01);

        tracker.reset_peaks();
        let after_reset = tracker.ranked(t2, 8);
        let b_reset = after_reset.iter().find(|row| row.key == b).unwrap();
        assert!((b_reset.peak_pct - b_reset.current_pct).abs() < 0.01);

        // Entries older than STALE drop out cleanly.
        assert!(tracker.ranked(t2 + Duration::from_secs(4), 8).is_empty());
    }

    #[test]
    fn formatting_and_verdict_cover_normal_and_fault_states() {
        assert_eq!(format_ms_from_ns(2_902_494), "2.90 ms");
        assert_eq!(format_ms_from_ns(12_340_000), "12.3 ms");
        assert_eq!(format_ms_from_ns(125_000_000), "125 ms");
        assert_eq!(format_pct(3.46), "3.5%");
        assert_eq!(format_pct(42.6), "43%");
        assert_eq!(
            performance_verdict(None, 0.0, 0, 0, 0),
            "audio output unavailable"
        );
        assert_eq!(
            performance_severity(None, 0.0, 0, 0, 0),
            PerformanceSeverity::Offline
        );
        assert_eq!(
            performance_verdict(Some(10.0), 15.0, 0, 0, 1),
            "vst3 plugin degraded"
        );
        assert_eq!(
            performance_severity(Some(10.0), 15.0, 0, 0, 1),
            PerformanceSeverity::Critical
        );
        assert_eq!(
            performance_verdict(Some(10.0), 15.0, 0, 2, 0),
            "disk streaming underruns"
        );
        assert_eq!(
            performance_severity(Some(10.0), 15.0, 0, 2, 0),
            PerformanceSeverity::Critical
        );
        assert_eq!(
            performance_verdict(Some(20.0), 115.0, 1, 0, 0),
            "spiking over budget"
        );
        assert_eq!(
            performance_severity(Some(20.0), 115.0, 1, 0, 0),
            PerformanceSeverity::Critical
        );
        assert_eq!(
            performance_verdict(Some(45.0), 82.0, 0, 0, 0),
            "near budget ceiling"
        );
        assert_eq!(
            performance_severity(Some(45.0), 82.0, 0, 0, 0),
            PerformanceSeverity::Warning
        );
        assert_eq!(
            performance_verdict(Some(18.0), 32.0, 0, 0, 0),
            "within budget"
        );
        assert_eq!(
            performance_severity(Some(18.0), 32.0, 0, 0, 0),
            PerformanceSeverity::Healthy
        );
    }
}
