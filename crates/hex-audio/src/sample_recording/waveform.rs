//! A bounded view of the confirmed prefix. The WAV writer is the sole producer.
//! Neither endpoint is held by the audio callback.
use std::{
    ops::Range,
    sync::{Arc, Mutex},
};

// 512 KiB at maximum detail, plus 2 KiB for the overview. Merge adjacent bins only when the view fills.
const MAX_BINS: usize = 65_536;

#[derive(Clone, Debug, Default)]
pub struct TakeWaveform {
    timeline_start: Option<u64>,
    frames: u64,
    detail: Bins<MAX_BINS>,
    overview: Bins<256>,
}

#[derive(Clone, Debug)]
struct Bins<const LIMIT: usize> {
    bin_frames: u64,
    peaks: Vec<[f32; 2]>,
}

impl<const LIMIT: usize> Default for Bins<LIMIT> {
    fn default() -> Self {
        Self {
            bin_frames: 1,
            peaks: Vec::new(),
        }
    }
}

impl<const LIMIT: usize> Bins<LIMIT> {
    fn push(&mut self, frame: u64, peak: [f32; 2]) {
        if frame.is_multiple_of(self.bin_frames) {
            if self.peaks.len() == LIMIT {
                for i in 0..LIMIT / 2 {
                    self.peaks[i] = merge(self.peaks[i * 2], self.peaks[i * 2 + 1]);
                }
                self.peaks.truncate(LIMIT / 2);
                self.bin_frames *= 2;
            }
            self.peaks.push(peak);
        } else if let Some(last) = self.peaks.last_mut() {
            *last = merge(*last, peak);
        }
    }
}

fn merge([low, high]: [f32; 2], [other_low, other_high]: [f32; 2]) -> [f32; 2] {
    [low.min(other_low), high.max(other_high)]
}

impl TakeWaveform {
    /// First audible frame of the current Arrangement pass. Free-running
    /// recorder takes are independent of the Arrangement clock.
    pub fn timeline_start(&self) -> Option<u64> {
        self.timeline_start
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Signed stereo extrema and their half-open sample ranges, with at most
    /// 256 bins for a small Console preview. No allocation or detailed scan.
    pub fn overview(&self) -> impl ExactSizeIterator<Item = (Range<u64>, [f32; 2])> + '_ {
        self.overview
            .peaks
            .iter()
            .copied()
            .enumerate()
            .map(|(index, peak)| {
                let first = index as u64 * self.overview.bin_frames;
                (
                    first..(first + self.overview.bin_frames).min(self.frames),
                    peak,
                )
            })
    }

    /// Signed stereo extrema of the bins intersecting a half-open frame range.
    pub fn extrema(&self, range: Range<u64>) -> Option<[f32; 2]> {
        let end = range.end.min(self.frames);
        if range.start >= end {
            return None;
        }
        let start = (range.start / self.detail.bin_frames) as usize;
        let end = end.div_ceil(self.detail.bin_frames) as usize;
        self.detail.peaks[start..end].iter().copied().reduce(merge)
    }

    fn append(&mut self, frames: &[[f32; 2]]) {
        for &[left, right] in frames {
            let peak = [left.min(right), left.max(right)];
            self.detail.push(self.frames, peak);
            self.overview.push(self.frames, peak);
            self.frames += 1;
        }
    }
}

/// The editor only clones an Arc under a nonblocking lock. It can paint a
/// complete snapshot while the writer appends the next packet independently.
#[derive(Clone, Default)]
pub(crate) struct LiveWaveform(Arc<Mutex<Arc<TakeWaveform>>>);

impl LiveWaveform {
    pub(crate) fn snapshot(&self) -> Option<Arc<TakeWaveform>> {
        let wave = self.0.try_lock().ok()?;
        (wave.frames != 0).then(|| Arc::clone(&wave))
    }

    /// Keep only the newest contiguous pass for the display. The WAV keeps all
    /// passes, and final placement still validates every clock transition.
    pub(crate) fn append_at(&self, start: u64, frames: &[[f32; 2]]) {
        if frames.is_empty() {
            return;
        }
        if let Ok(mut wave) = self.0.lock() {
            if wave.timeline_start.and_then(|t| t.checked_add(wave.frames)) != Some(start) {
                *wave = Arc::new(TakeWaveform {
                    timeline_start: Some(start),
                    ..TakeWaveform::default()
                });
            }
            Arc::make_mut(&mut wave).append(frames);
        }
    }

    pub(crate) fn append(&self, frames: &[[f32; 2]]) {
        if let Ok(mut wave) = self.0.lock() {
            Arc::make_mut(&mut wave).append(frames);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overview_covers_only_the_retained_prefix_in_bounded_work() {
        let live = LiveWaveform::default();
        let mut frames = vec![[0.0_f32; 2]; 131_075];
        frames[1] = [-0.5, 0.25];
        frames[65_535] = [0.75, -0.125];
        frames[65_536] = [-1.0, 0.375];
        frames[131_074] = [0.25, 1.0];
        let check = |wave: &TakeWaveform| {
            let peaks = wave.overview();
            assert!(peaks.len() <= 256, "{} bins for one tile", peaks.len());
            let mut first = 0;
            for (range, peak) in peaks {
                assert_eq!(range.start, first);
                assert!(range.end > first && range.end <= wave.frames());
                let expected = frames[first as usize..range.end as usize]
                    .iter()
                    .map(|&[l, r]| [l.min(r), l.max(r)])
                    .reduce(merge);
                assert_eq!(Some(peak), expected, "{range:?}");
                first = range.end;
            }
            assert_eq!(first, wave.frames());
        };
        check(&TakeWaveform::default());
        live.append(&frames[..257]);
        let early = live.snapshot().unwrap();
        check(&early);
        for packet in frames[257..].chunks(37) {
            live.append(packet);
        }
        check(&live.snapshot().unwrap());
        check(&early);
        live.append_at(0, &frames[..5]);
        check(&live.snapshot().unwrap());
    }

    #[test]
    fn arrangement_preview_isolates_the_latest_pass_and_its_peaks() {
        let live = LiveWaveform::default();
        live.append_at(102, &[[1.0, -1.0]; 2]);
        live.append_at(104, &[[0.0; 2]; 2]);
        let first = live.snapshot().unwrap();
        assert_eq!(first.timeline_start(), Some(102));
        assert_eq!(first.frames(), 4);
        live.append_at(100, &[[0.0; 2], [-0.01, 0.02]]);
        let current = live.snapshot().unwrap();
        assert_eq!(current.timeline_start(), Some(100));
        assert_eq!(current.frames(), 2);
        assert_eq!(current.extrema(0..1), Some([0.0; 2]));
        assert_eq!(current.extrema(0..2), Some([-0.01, 0.02]));
        assert_eq!(first.extrema(0..4), Some([-1.0, 1.0]));
    }

    #[test]
    fn retained_views_stay_stable_and_compaction_preserves_both_channels() {
        let live = LiveWaveform::default();
        assert!(live.snapshot().is_none());
        live.append(&[[0.0; 2], [-0.125, 0.25], [0.0; 2]]);
        let first = live.snapshot().unwrap();
        assert_eq!(first.extrema(0..1), Some([0.0; 2]));
        assert_eq!(first.extrema(1..2), Some([-0.125, 0.25]));
        assert_eq!(first.extrema(3..4), None);
        live.append(&vec![[0.0; 2]; MAX_BINS * 2 - 4]);
        live.append(&[[0.0, -0.75], [0.875, 0.0]]);
        let wave = live.snapshot().unwrap();
        assert_eq!(first.frames(), 3);
        assert!(wave.detail.peaks.len() <= MAX_BINS);
        assert_eq!(wave.detail.bin_frames, 4);
        assert_eq!(wave.extrema(0..4), Some([-0.125, 0.25]));
        assert_eq!(wave.extrema(4..8), Some([0.0; 2]));
        assert_eq!(wave.extrema(0..wave.frames()), Some([-0.75, 0.875]));
        assert_eq!(
            wave.extrema(wave.frames() - 1..u64::MAX),
            Some([0.0, 0.875])
        );
        let _busy = live.0.lock().unwrap();
        assert!(live.snapshot().is_none());
    }
}
