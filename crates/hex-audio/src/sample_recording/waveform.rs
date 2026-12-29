//! A bounded view of the confirmed prefix. The WAV writer is the sole producer.
//! Neither endpoint is held by the audio callback.
use std::{
    ops::Range,
    sync::{Arc, Mutex},
};

// 512 KiB at maximum detail. Merge adjacent bins only when the view fills.
const MAX_BINS: usize = 65_536;

#[derive(Clone, Debug)]
pub struct TakeWaveform {
    timeline_start: Option<u64>,
    frames: u64,
    bin_frames: u64,
    peaks: Vec<[f32; 2]>,
}

impl Default for TakeWaveform {
    fn default() -> Self {
        Self {
            timeline_start: None,
            frames: 0,
            bin_frames: 1,
            peaks: Vec::new(),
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

    /// Signed stereo extrema of the bins intersecting a half-open frame range.
    pub fn extrema(&self, range: Range<u64>) -> Option<[f32; 2]> {
        let end = range.end.min(self.frames);
        if range.start >= end {
            return None;
        }
        let start = (range.start / self.bin_frames) as usize;
        let end = end.div_ceil(self.bin_frames) as usize;
        self.peaks[start..end].iter().copied().reduce(merge)
    }

    fn append(&mut self, frames: &[[f32; 2]]) {
        for &[left, right] in frames {
            let peak = [left.min(right), left.max(right)];
            if self.frames.is_multiple_of(self.bin_frames) {
                if self.peaks.len() == MAX_BINS {
                    for i in 0..MAX_BINS / 2 {
                        self.peaks[i] = merge(self.peaks[i * 2], self.peaks[i * 2 + 1]);
                    }
                    self.peaks.truncate(MAX_BINS / 2);
                    self.bin_frames *= 2;
                }
                self.peaks.push(peak);
            } else if let Some(last) = self.peaks.last_mut() {
                *last = merge(*last, peak);
            }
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
        assert!(wave.peaks.len() <= MAX_BINS);
        assert_eq!(wave.bin_frames, 4);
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
