//! Opt-in scalar timing publication, independent of sample peaks. One render
//! owner writes; one control owner changes enablement. Each snapshot is one
//! atomic word: epoch, sequence and hundredths of the audio-buffer budget.
//! Epoch matching rejects a sample that races disable/re-enable. Readers never
//! spin and no endpoint owns heap, clock, graph or processor resources.
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

#[derive(Debug, Default)]
pub struct RenderWorkMeter {
    request: AtomicU32,
    sample: AtomicU64,
    // Device share tagged with the containing track's epoch and sequence.
    // The independently ranked device sample can come from another buffer.
    track_part: AtomicU64,
}

/// A sampled wall-time fraction of the rendered audio duration. This is not
/// process CPU, worker CPU, physical latency, or proof of an audio dropout.
/// This is the last sampled render, not a continuous maximum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderWorkSample {
    pub epoch: u16,
    pub sequence: u16,
    pub hundredths_percent: u32,
}

impl RenderWorkMeter {
    /// Control only; repeated requests preserve freshness. A changed request
    /// advances the epoch so old or racing samples cannot become fresh zeroes.
    pub fn set_enabled(&self, enabled: bool) {
        let previous = self.request.load(Relaxed);
        if (previous & 1 != 0) == enabled {
            return;
        }
        let epoch = ((previous >> 1) as u16).wrapping_add(1).max(1);
        self.track_part.store(0, Relaxed);
        self.request
            .store((u32::from(epoch) << 1) | u32::from(enabled), Relaxed);
    }

    /// Capture once before timing; a disabled endpoint requires no clock read.
    pub fn requested_epoch(&self) -> Option<u16> {
        let request = self.request.load(Relaxed);
        (request & 1 != 0).then_some((request >> 1) as u16)
    }

    /// Single render writer. The caller supplies disjoint measured scopes for
    /// this owner and the complete rendered duration, excluding build/pre-roll.
    /// Invalid duration is unavailable, never a fabricated zero-cost sample.
    pub fn publish(&self, epoch: u16, elapsed_ns: u64, frames: usize, rate: u32) {
        if frames == 0 || rate == 0 || self.requested_epoch() != Some(epoch) {
            return;
        }
        let load = load_hundredths(elapsed_ns, frames, rate);
        let sequence = ((self.sample.load(Relaxed) >> 32) as u16).wrapping_add(1);
        self.sample.store(
            (u64::from(epoch) << 48) | (u64::from(sequence) << 32) | u64::from(load),
            Relaxed,
        );
    }

    /// Only contributions from this exact track sample may be added together.
    /// The caller must use the matching track and device from the same observation.
    pub fn contribution(&self, track: RenderWorkSample) -> Option<u32> {
        self.requested_epoch()?;
        let word = self.track_part.load(Relaxed);
        ((word >> 48) as u16 == track.epoch && (word >> 32) as u16 == track.sequence)
            .then_some(word as u32)
    }

    /// Non-destructive, bounded snapshot; no coherent graph/publication claim.
    /// The caller must correlate the containing observation with applied audio.
    pub fn sample(&self) -> Option<RenderWorkSample> {
        let epoch = self.requested_epoch()?;
        let sample = self.sample.load(Relaxed);
        if (sample >> 48) as u16 != epoch || self.requested_epoch() != Some(epoch) {
            return None;
        }
        Some(RenderWorkSample {
            epoch,
            sequence: (sample >> 32) as u16,
            hundredths_percent: sample as u32,
        })
    }
}

fn load_hundredths(elapsed_ns: u64, frames: usize, rate: u32) -> u32 {
    (u128::from(elapsed_ns) * u128::from(rate) * 10_000 / (frames as u128 * 1_000_000_000))
        .min(u128::from(u32::MAX)) as u32
}

/// Single-owner scratch for one rotating track sample. Sum disjoint stage
/// calls before dividing by the duration of the entire render transaction.
#[derive(Default)]
pub struct BlockRenderWork {
    epoch: Option<u16>,
    elapsed_ns: u64,
    measured: bool,
}

impl BlockRenderWork {
    pub fn begin(&mut self, meter: &RenderWorkMeter) {
        *self = Self {
            epoch: meter.requested_epoch(),
            ..Self::default()
        };
    }

    pub(crate) fn enabled(&self) -> bool {
        self.epoch.is_some()
    }

    pub fn start(&self) -> Option<std::time::Instant> {
        self.epoch.map(|_| std::time::Instant::now())
    }

    pub fn record(&mut self, elapsed_ns: u64) {
        if self.epoch.is_some() {
            self.measured = true;
            self.elapsed_ns = self.elapsed_ns.saturating_add(elapsed_ns);
        }
    }

    /// Publish once for a successful, measured instrument block. Effects
    /// already have a separate, independently sampled per-call device lane.
    pub fn publish(&self, meter: &RenderWorkMeter, frames: usize, rate: u32) {
        if let Some(epoch) = self.epoch
            && self.measured
        {
            meter.publish(epoch, self.elapsed_ns, frames, rate);
        }
    }

    pub fn publish_contribution(
        &self,
        meter: &RenderWorkMeter,
        track: RenderWorkSample,
        frames: usize,
        rate: u32,
    ) {
        if self.measured && self.epoch == meter.requested_epoch() && frames > 0 && rate > 0 {
            let load = load_hundredths(self.elapsed_ns, frames, rate);
            meter.track_part.store(
                (u64::from(track.epoch) << 48)
                    | (u64::from(track.sequence) << 32)
                    | u64::from(load),
                Relaxed,
            );
        } else {
            // Missing stages must stay missing even after a sequence wrap.
            meter.track_part.store(0, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_calls_share_the_full_budget_and_only_match_their_track_sample() {
        let meter = RenderWorkMeter::default();
        let mut work = BlockRenderWork::default();
        work.begin(&meter);
        assert!(work.start().is_none());
        meter.set_enabled(true);
        work.begin(&meter);
        let track = RenderWorkSample {
            epoch: 5,
            sequence: 7,
            hundredths_percent: 1221,
        };
        work.record(50_000);
        work.record(20_000);
        work.publish_contribution(&meter, track, 48, 48_000);
        assert_eq!(meter.contribution(track), Some(700));
        assert_eq!(
            meter.contribution(RenderWorkSample {
                sequence: 8,
                ..track
            }),
            None
        );
        assert_eq!(
            meter.contribution(RenderWorkSample { epoch: 6, ..track }),
            None
        );
        meter.set_enabled(false);
        meter.set_enabled(true);
        work.publish_contribution(&meter, track, 48, 48_000);
        assert_eq!(meter.contribution(track), None);
    }

    #[test]
    fn enablement_duration_and_epoch_reject_unknown_and_late_work() {
        let meter = RenderWorkMeter::default();
        assert_eq!(meter.requested_epoch(), None);
        assert_eq!(meter.sample(), None);
        meter.set_enabled(true);
        let epoch = meter.requested_epoch().unwrap();
        assert_eq!(meter.sample(), None);
        meter.publish(epoch, 500_000, 0, 48_000);
        meter.publish(epoch, 500_000, 48, 0);
        assert_eq!(meter.sample(), None);
        meter.publish(epoch, 500_000, 48, 48_000);
        let sample = meter.sample().unwrap();
        assert_eq!(sample.hundredths_percent, 5000);
        meter.set_enabled(true);
        assert_eq!(meter.sample(), Some(sample));
        meter.publish(epoch, 2_000_000, 48, 48_000);
        assert_eq!(meter.sample().unwrap().hundredths_percent, 20_000);
        assert_ne!(meter.sample().unwrap().sequence, sample.sequence);
        meter.set_enabled(false);
        assert_eq!(meter.sample(), None);
        meter.set_enabled(true);
        meter.publish(epoch, 0, 48, 48_000);
        assert_eq!(meter.sample(), None);
        meter.publish(meter.requested_epoch().unwrap(), 0, 48, 48_000);
        assert_eq!(meter.sample().unwrap().hundredths_percent, 0);
    }
}
