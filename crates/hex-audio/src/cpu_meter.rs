//! Bounded callback load telemetry. Percentages measure callback work divided by
//! the current buffer period; they do not measure scheduler or device overruns.
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{Relaxed, SeqCst},
};

/// Cumulative callback work and budget, plus peak load in hundredths of a percent.
#[derive(Default)]
pub struct CpuMeter {
    elapsed: AtomicU64,
    budget: AtomicU64,
    peak: AtomicU32,
    window_peak: AtomicU32,
    frames: AtomicU32,
    rate: AtomicU32,
    clock_unavailable: AtomicU64,
    misses: [MissSlot; 8],
}

/// One over-budget host callback. Transport observations are taken at callback
/// completion, not at the start of the rendered block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeadlineMiss {
    pub number: u64,
    pub elapsed_ns: u64,
    pub deadline_ns: u64,
    pub frames: usize,
    pub rate: u32,
    pub arrangement_frame: u64,
    pub performance_frame: u64,
    pub revision: u64,
    pub playing: bool,
}

#[derive(Default)]
struct MissSlot {
    number: AtomicU64,
    elapsed_ns: AtomicU64,
    deadline_ns: AtomicU64,
    frames: AtomicUsize,
    rate: AtomicU32,
    arrangement_frame: AtomicU64,
    performance_frame: AtomicU64,
    revision: AtomicU64,
    playing: AtomicBool,
}

impl CpuMeter {
    /// One output callback writes. Invalidate before overwriting the oldest
    /// record, then publish its unique number. Sequential ordering across all
    /// fields lets readers discard a concurrent overwrite without retrying.
    pub(crate) fn record_miss(&self, miss: DeadlineMiss) {
        let slot = &self.misses[miss.number as usize % self.misses.len()];
        slot.number.store(0, SeqCst);
        slot.elapsed_ns.store(miss.elapsed_ns, SeqCst);
        slot.deadline_ns.store(miss.deadline_ns, SeqCst);
        slot.frames.store(miss.frames, SeqCst);
        slot.rate.store(miss.rate, SeqCst);
        slot.arrangement_frame.store(miss.arrangement_frame, SeqCst);
        slot.performance_frame.store(miss.performance_frame, SeqCst);
        slot.revision.store(miss.revision, SeqCst);
        slot.playing.store(miss.playing, SeqCst);
        slot.number.store(miss.number, SeqCst);
    }

    /// Control-side, newest first. Limit the eight retained samples to the
    /// caller's reset window. A slot overwritten while reading is omitted.
    pub fn recent_misses(&self, total: u64, since_reset: u64) -> Vec<DeadlineMiss> {
        (0..since_reset.min(total).min(self.misses.len() as u64))
            .filter_map(|offset| {
                let number = total - offset;
                let slot = &self.misses[number as usize % self.misses.len()];
                if slot.number.load(SeqCst) != number {
                    return None;
                }
                let miss = DeadlineMiss {
                    number,
                    elapsed_ns: slot.elapsed_ns.load(SeqCst),
                    deadline_ns: slot.deadline_ns.load(SeqCst),
                    frames: slot.frames.load(SeqCst),
                    rate: slot.rate.load(SeqCst),
                    arrangement_frame: slot.arrangement_frame.load(SeqCst),
                    performance_frame: slot.performance_frame.load(SeqCst),
                    revision: slot.revision.load(SeqCst),
                    playing: slot.playing.load(SeqCst),
                };
                (slot.number.load(SeqCst) == number).then_some(miss)
            })
            .collect()
    }
}

/// Callback period in nanoseconds for a non-empty block at a nonzero sample rate.
pub(crate) fn callback_deadline_ns(frames: usize, rate: u32) -> Option<u64> {
    u64::try_from(frames)
        .ok()
        .and_then(|n| n.checked_mul(1_000_000_000))
        .and_then(|n| n.checked_div(u64::from(rate)))
        .filter(|n| *n != 0)
}

impl CpuMeter {
    /// Called by the output callback after timing its work. No allocation or locks.
    pub(crate) fn record(&self, elapsed_ns: u64, frames: usize, rate: u32) {
        let Some(deadline) = callback_deadline_ns(frames, rate) else {
            return;
        };
        let load = elapsed_ns.saturating_mul(10_000) / deadline;
        let load = load.min(u64::from(u32::MAX)) as u32;
        self.elapsed.fetch_add(elapsed_ns, Relaxed);
        self.budget.fetch_add(deadline, Relaxed);
        self.peak.fetch_max(load, Relaxed);
        self.window_peak.fetch_max(load, Relaxed);
        self.frames
            .store(frames.min(u32::MAX as usize) as u32, Relaxed);
        self.rate.store(rate, Relaxed);
    }

    /// Record a callback whose wall-clock measurement was unavailable without
    /// fabricating `0 ns` load or mutating peak/budget counters.
    pub(crate) fn record_clock_unavailable(&self) {
        self.clock_unavailable.fetch_add(1, Relaxed);
    }

    /// Best-effort independent observations; samples may straddle callbacks.
    pub fn snapshot(&self) -> CpuSample {
        CpuSample {
            elapsed: self.elapsed.load(Relaxed),
            budget: self.budget.load(Relaxed),
            peak: self.peak.load(Relaxed),
            frames: self.frames.load(Relaxed),
            rate: self.rate.load(Relaxed),
            clock_unavailable: self.clock_unavailable.load(Relaxed),
        }
    }

    /// Drain the maximum single-callback load (in hundredths of a percent)
    /// observed since the previous drain. Useful for per-window spike graphs.
    pub fn take_window_peak(&self) -> u32 {
        self.window_peak.swap(0, Relaxed)
    }

    /// Reset the peak without resetting other users' monotonic overload counter.
    pub fn reset_peak(&self) {
        self.peak.swap(0, Relaxed);
        self.window_peak.swap(0, Relaxed);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuSample {
    pub elapsed: u64,
    pub budget: u64,
    pub peak: u32,
    pub frames: u32,
    pub rate: u32,
    pub clock_unavailable: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn load_uses_each_buffers_period_and_peak_is_resettable() {
        let meter = CpuMeter::default();
        meter.record(1_000_000, 480, 48_000);
        assert_eq!(
            meter.snapshot(),
            CpuSample {
                elapsed: 1_000_000,
                budget: 10_000_000,
                peak: 1000,
                frames: 480,
                rate: 48_000,
                clock_unavailable: 0,
            }
        );
        meter.record(2_000_000, 96, 48_000);
        assert_eq!(meter.snapshot().peak, 10_000);
        meter.record(250_000, 96, 48_000);
        assert_eq!(meter.snapshot().elapsed, 3_250_000);
        assert_eq!(meter.snapshot().budget, 14_000_000);
        meter.record_clock_unavailable();
        assert_eq!(meter.snapshot().clock_unavailable, 1);
        assert_eq!(meter.snapshot().elapsed, 3_250_000);
        assert_eq!(meter.snapshot().budget, 14_000_000);
        assert_eq!(meter.take_window_peak(), 10_000);
        assert_eq!(meter.take_window_peak(), 0);
        meter.record(500_000, 96, 48_000);
        assert_eq!(meter.take_window_peak(), 2500);
        meter.reset_peak();
        assert_eq!(meter.snapshot().peak, 0);
        assert_eq!(meter.take_window_peak(), 0);
        assert_eq!(meter.snapshot().clock_unavailable, 1);
        meter.record(1, 0, 48_000);
        assert_eq!(meter.snapshot().peak, 0);
    }

    #[cfg(feature = "allocation-probe")]
    #[test]
    fn callback_measurement_does_not_allocate_or_free() {
        let meter = CpuMeter::default();
        let measured = allocation_counter::measure(|| {
            for _ in 0..256 {
                meter.record(1_000_000, 256, 44_100);
            }
        });
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }

    #[test]
    #[ignore = "optimized telemetry microbenchmark; not a native deadline test"]
    fn measurement_overhead() {
        use std::hint::black_box;
        use std::time::Instant;
        const ITERATIONS: u64 = 1_000_000;
        let meter = CpuMeter::default();
        for _ in 0..3 {
            let start = Instant::now();
            for i in 0..ITERATIONS {
                black_box((i, 256_usize, 44_100_u32));
            }
            let baseline = start.elapsed();
            let start = Instant::now();
            for i in 0..ITERATIONS {
                black_box(&meter).record(black_box(i), black_box(256), black_box(44_100));
            }
            let measured = start.elapsed();
            eprintln!(
                "cpu-meter iterations={ITERATIONS} frames=256 rate=44100 baseline_ns={} instrumented_ns={}",
                baseline.as_nanos(),
                measured.as_nanos()
            );
            black_box(meter.snapshot());
        }
    }
}
