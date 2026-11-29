//! Control-side peak summaries. Compute once after import, cache for visible UI.
use crate::ImportError;
use hex_engine::{Audio, SparseFrameMap};
use std::{
    ops::Range,
    sync::{Arc, atomic::AtomicBool},
};

mod overrange;
mod retained_samples;
pub use overrange::Overrange;

#[cfg(test)]
mod channel_tests;

pub const MAX_BINS: usize = 65_536;
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Peak {
    pub min: f32,
    pub max: f32,
}
/// A bin summarizes a nonempty, disjoint interval of the original PCM. The full
/// source is covered exactly once, even when its length is not divisible by bins.
#[derive(Debug, Clone)]
pub struct Waveform {
    source_frames: usize,
    bins: Vec<[Peak; 2]>,
    identical_channels: bool,
    // Pairwise extrema above the leaf bins; built once on the control worker.
    levels: Vec<Vec<[Peak; 2]>>,
    /// Per-bin mean-square energy (`sum(x^2) / bin_frames`) for inner RMS bands.
    /// Absent for peak-only fixtures constructed via [`Waveform::from_peaks`].
    rms_bins: Option<Vec<[f32; 2]>>,
    /// Frame-count-weighted mean-square pyramid above `rms_bins`.
    rms_levels: Vec<Vec<[f32; 2]>>,
    samples: Option<Audio>,
    sparse: Option<Arc<SparseFrameMap>>,
    /// Present when summary frame `f` reads `samples[offset + (phase + f) % period]`.
    repeat: Option<Repeat>,
    // A bounded pyramid for one cycle prevents an extended clip from losing
    // source detail as its outer-summary bins grow.
    repeat_root: Option<Box<Waveform>>,
}

/// Loop geometry over retained samples, for clips that repeat one shared root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Repeat {
    pub offset: usize,
    pub period: usize,
    pub phase: usize,
}

impl Waveform {
    /// Immutable extent of the signal represented by this summary.
    pub fn source_frames(&self) -> usize {
        self.source_frames
    }

    /// Analyze this exact resident source in the same frame units as its
    /// waveform. Derived repeats, sparse summaries and peak-only sources have
    /// no direct PCM domain here. The caller schedules the bounded work off UI.
    pub fn detect_source_transients(
        &self,
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Vec<u64>>, hex_engine::TransientDetectionError> {
        let Some(source) = self
            .samples
            .as_ref()
            .filter(|_| self.repeat.is_none() && self.sparse.is_none())
        else {
            return Ok(None);
        };
        hex_engine::detect_transients(source.frames(), source.sample_rate(), cancel).map(Some)
    }

    /// Immutable leaf bins; mutation would invalidate their cached hierarchy.
    pub fn bins(&self) -> &[[Peak; 2]] {
        &self.bins
    }

    /// Transfer leaf storage on control, retiring the rest of this summary there.
    pub fn into_bins(self) -> Vec<[Peak; 2]> {
        self.bins
    }

    /// Whether every represented channel sample is known to have identical bits.
    /// False includes unknown peak-only data, even when its extrema match. This
    /// describes signal content, not the original file's channel count.
    pub fn has_identical_channels(&self) -> bool {
        self.identical_channels
    }

    /// Propagate a complete control producer's sample-equality observation.
    /// The caller must have compared every represented sample (or preserve an
    /// existing observation through a channel-preserving conversion). Matching
    /// extrema alone cannot justify this call; contradictory extrema refuse.
    pub fn with_identical_channels(mut self) -> Result<Self, ImportError> {
        if self.bins.iter().any(|pair| pair[0] != pair[1]) {
            return Err(ImportError::LimitExceeded(
                "contradictory identical-channel peaks",
            ));
        }
        self.identical_channels = true;
        Ok(self)
    }

    /// Exact retained PCM identity, for control-side summary reuse across revisions.
    /// A repeated summary never matches here; see `shares_repeat_with`.
    pub fn shares_audio_with(&self, audio: &Audio) -> bool {
        self.repeat.is_none()
            && self.sparse.is_none()
            && self
                .samples
                .as_ref()
                .is_some_and(|samples| samples.shares_pcm_with(audio))
    }

    /// Packed samples alone do not identify their positions on the timeline.
    pub fn shares_sparse_with(&self, audio: &Audio, map: &SparseFrameMap) -> bool {
        self.sparse.as_deref() == Some(map)
            && self
                .samples
                .as_ref()
                .is_some_and(|samples| samples.shares_pcm_with(audio))
    }

    /// Exact retained PCM identity and loop geometry of a repeated summary.
    pub fn shares_repeat_with(&self, audio: &Audio, repeat: Repeat, frames: usize) -> bool {
        self.repeat == Some(repeat)
            && self.source_frames == frames
            && self
                .samples
                .as_ref()
                .is_some_and(|samples| samples.shares_pcm_with(audio))
    }

    /// Exact extrema of retained PCM over a nonempty summary range.
    fn exact_range(&self, start: usize, end: usize) -> Option<[Peak; 2]> {
        if start >= end {
            return None;
        }
        if let Some(map) = &self.sparse {
            return Some(sparse_peaks(self.samples.as_ref()?, map, start..end));
        }
        let frames = self.samples.as_ref()?.frames();
        if let Some(repeat) = self.repeat {
            let root = frames.get(repeat.offset..repeat.offset.checked_add(repeat.period)?)?;
            let length = end - start;
            if length >= repeat.period {
                return scan_peaks_slice(root);
            }
            let phase = start % repeat.period;
            let begin = if repeat.phase >= repeat.period - phase {
                repeat.phase - (repeat.period - phase)
            } else {
                repeat.phase + phase
            };
            let first_len = length.min(repeat.period - begin);
            let mut peaks = scan_peaks_slice(&root[begin..begin + first_len])?;
            if first_len < length {
                merge(&mut peaks, scan_peaks_slice(&root[..length - first_len])?);
            }
            return Some(peaks);
        }
        scan_peaks_slice(frames.get(start..end)?)
    }

    /// Construct immutable cached peaks without resident PCM (e.g. fixtures).
    pub fn from_peaks(source_frames: usize, bins: Vec<[Peak; 2]>) -> Result<Self, ImportError> {
        if source_frames == 0
            || bins.is_empty()
            || bins.len() > MAX_BINS
            || bins.len() > source_frames
        {
            return Err(ImportError::LimitExceeded("invalid waveform extent"));
        }
        if bins
            .iter()
            .flatten()
            .any(|p| !p.min.is_finite() || !p.max.is_finite() || p.min > p.max)
        {
            return Err(ImportError::LimitExceeded("invalid waveform peaks"));
        }
        let mut levels = Vec::new();
        levels
            .try_reserve_exact(16)
            .map_err(|_| ImportError::AllocationFailed)?;
        let mut previous = bins.as_slice();
        while previous.len() > 1 {
            let mut next = Vec::new();
            next.try_reserve_exact(previous.len().div_ceil(2))
                .map_err(|_| ImportError::AllocationFailed)?;
            let pairs = previous.chunks_exact(2);
            let rem = pairs.remainder();
            for pair in pairs {
                let a = pair[0];
                let b = pair[1];
                next.push([
                    Peak {
                        min: a[0].min.min(b[0].min),
                        max: a[0].max.max(b[0].max),
                    },
                    Peak {
                        min: a[1].min.min(b[1].min),
                        max: a[1].max.max(b[1].max),
                    },
                ]);
            }
            if let Some(&tail) = rem.first() {
                next.push(tail);
            }
            levels.push(next);
            previous = levels.last().map(Vec::as_slice).unwrap_or(&[]);
        }
        Ok(Self {
            source_frames,
            bins,
            identical_channels: false,
            levels,
            rms_bins: None,
            rms_levels: Vec::new(),
            samples: None,
            sparse: None,
            repeat: None,
            repeat_root: None,
        })
    }

    fn from_peaks_and_mean_squares(
        source_frames: usize,
        bins: Vec<[Peak; 2]>,
        mean_squares: Vec<[f32; 2]>,
    ) -> Result<Self, ImportError> {
        let mut waveform = Self::from_peaks(source_frames, bins)?;
        let bin_count = waveform.bins.len();
        if mean_squares.len() != bin_count
            || mean_squares
                .iter()
                .flatten()
                .any(|v| !v.is_finite() || *v < 0.0)
        {
            return Err(ImportError::LimitExceeded("invalid waveform rms values"));
        }
        let mut rms_levels = Vec::new();
        rms_levels
            .try_reserve_exact(waveform.levels.len())
            .map_err(|_| ImportError::AllocationFailed)?;
        let width = source_frames / bin_count;
        let extra = source_frames % bin_count;
        let mut level = 0_usize;
        let mut previous = mean_squares.as_slice();
        while previous.len() > 1 {
            let mut next = Vec::new();
            next.try_reserve_exact(previous.len().div_ceil(2))
                .map_err(|_| ImportError::AllocationFailed)?;
            let span = 1_usize.checked_shl(level as u32).unwrap_or(usize::MAX);
            let pairs = previous.chunks_exact(2);
            let rem = pairs.remainder();
            let pair_count = pairs.len();
            // Pairs strictly before `extra` or strictly at/after `extra` (except
            // the last partial pair when `bin_count` isn't a multiple of `2*span`)
            // have identical left and right child frame weights: `0.5 * (a + b)`
            // avoids an f64 division and enables auto-vectorization.
            let pair_span = span.saturating_mul(2);
            let equal_before = extra / pair_span;
            let equal_after_start = extra.div_ceil(pair_span);
            let full_pairs = bin_count / pair_span;
            let equal_after_end = pair_count.min(full_pairs);
            let merge_weighted = |parent_idx: usize, a: [f32; 2], b: [f32; 2]| -> [f32; 2] {
                let start_bin = (parent_idx * 2).saturating_mul(span).min(bin_count);
                let mid_bin = (parent_idx * 2 + 1).saturating_mul(span).min(bin_count);
                let end_bin = (parent_idx * 2 + 2).saturating_mul(span).min(bin_count);
                let b0 = bin_frame_boundary_with(width, extra, start_bin);
                let b1 = bin_frame_boundary_with(width, extra, mid_bin);
                let b2 = bin_frame_boundary_with(width, extra, end_bin);
                let w0 = b1.saturating_sub(b0);
                let w1 = b2.saturating_sub(b1);
                if w0 == w1 {
                    if w0 > 0 {
                        [
                            ((f64::from(a[0]) + f64::from(b[0])) * 0.5) as f32,
                            ((f64::from(a[1]) + f64::from(b[1])) * 0.5) as f32,
                        ]
                    } else {
                        [0.0, 0.0]
                    }
                } else {
                    let total = (w0 + w1) as f64;
                    if total > 0.0 {
                        [
                            ((f64::from(a[0]) * w0 as f64 + f64::from(b[0]) * w1 as f64) / total)
                                as f32,
                            ((f64::from(a[1]) * w0 as f64 + f64::from(b[1]) * w1 as f64) / total)
                                as f32,
                        ]
                    } else {
                        [0.0, 0.0]
                    }
                }
            };
            let first_equal_end = equal_before.min(equal_after_end);
            for pair in previous[..first_equal_end * 2].chunks_exact(2) {
                let a = pair[0];
                let b = pair[1];
                next.push([
                    ((f64::from(a[0]) + f64::from(b[0])) * 0.5) as f32,
                    ((f64::from(a[1]) + f64::from(b[1])) * 0.5) as f32,
                ]);
            }
            let mid_end = equal_after_start.min(equal_after_end).max(first_equal_end);
            for parent_idx in first_equal_end..mid_end {
                next.push(merge_weighted(
                    parent_idx,
                    previous[parent_idx * 2],
                    previous[parent_idx * 2 + 1],
                ));
            }
            for pair in previous[mid_end * 2..equal_after_end * 2].chunks_exact(2) {
                let a = pair[0];
                let b = pair[1];
                next.push([
                    ((f64::from(a[0]) + f64::from(b[0])) * 0.5) as f32,
                    ((f64::from(a[1]) + f64::from(b[1])) * 0.5) as f32,
                ]);
            }
            for parent_idx in equal_after_end..pair_count {
                next.push(merge_weighted(
                    parent_idx,
                    previous[parent_idx * 2],
                    previous[parent_idx * 2 + 1],
                ));
            }
            if let Some(&tail) = rem.first() {
                next.push(tail);
            }
            rms_levels.push(next);
            previous = rms_levels.last().map(Vec::as_slice).unwrap_or(&[]);
            level += 1;
        }
        waveform.rms_bins = Some(mean_squares);
        waveform.rms_levels = rms_levels;
        Ok(waveform)
    }

    /// Leaf bins retained by this summary and its repeat-cycle cache.
    pub fn cached_leaf_count(&self) -> usize {
        self.bins.len().saturating_add(
            self.repeat_root
                .as_ref()
                .map_or(0, |root| root.cached_leaf_count()),
        )
    }

    /// Data bins retained by all resolutions, for control-side resident accounting.
    pub fn cached_bin_count(&self) -> usize {
        let count = self.levels.iter().fold(self.bins.len(), |count, level| {
            count.saturating_add(level.len())
        });
        count.saturating_add(
            self.repeat_root
                .as_ref()
                .map_or(0, |root| root.cached_bin_count()),
        )
    }

    /// RMS bins retained across all resolutions (0 for peak-only summaries).
    pub fn cached_rms_bin_count(&self) -> usize {
        let base = self.rms_bins.as_ref().map_or(0, Vec::len);
        let count = self
            .rms_levels
            .iter()
            .fold(base, |count, level| count.saturating_add(level.len()));
        count.saturating_add(
            self.repeat_root
                .as_ref()
                .map_or(0, |root| root.cached_rms_bin_count()),
        )
    }

    /// Total summary pyramid bytes (peak extrema plus optional RMS mean-square bins).
    /// Adds 8 bytes per bin (+50% over 16-byte stereo peak bins) when RMS is present.
    pub fn summary_bytes(&self) -> Option<usize> {
        let peak_bytes = self
            .cached_bin_count()
            .checked_mul(std::mem::size_of::<[Peak; 2]>())?;
        let rms_bytes = self
            .cached_rms_bin_count()
            .checked_mul(std::mem::size_of::<[f32; 2]>())?;
        peak_bytes.checked_add(rms_bytes)
    }

    /// Whether this summary represents repetitions of retained source PCM.
    pub fn is_repeated(&self) -> bool {
        self.repeat.is_some()
    }

    fn pcm_frames(&self, range: Range<usize>) -> usize {
        let Some(map) = &self.sparse else {
            return range.len();
        };
        let mut count = 0;
        map.visit(range, |_, packed| count += packed.len());
        count
    }

    /// Exact resident-PCM extrema for a caller-bounded range. Returns `None`
    /// when PCM is not retained or the range exceeds the caller's work limit.
    fn exact_peaks_for_frames(
        &self,
        start: usize,
        end: usize,
        max_frames: usize,
    ) -> Option<[Peak; 2]> {
        let start = start.min(self.source_frames);
        let end = end.min(self.source_frames);
        if start >= end || self.pcm_frames(start..end) > max_frames {
            return None;
        }
        self.exact_range(start, end)
    }

    /// Exact extrema using cached whole bins and at most `max_pcm_frames`
    /// resident frames at the two partial boundaries. Returns `None` when the
    /// source has no retained PCM or the boundary work exceeds that limit.
    pub fn bounded_exact_peaks_for_frames(
        &self,
        start: usize,
        end: usize,
        max_pcm_frames: usize,
    ) -> Option<[Peak; 2]> {
        self.samples.as_ref()?;
        let start = start.min(self.source_frames);
        let end = end.min(self.source_frames);
        if start >= end || self.bins.is_empty() || self.bins.len() > self.source_frames {
            return None;
        }
        if let (Some(repeat), Some(root)) = (self.repeat, self.repeat_root.as_deref()) {
            let length = end - start;
            if length >= repeat.period {
                return root.cached_peaks_for_bins(0, root.bins.len());
            }
            let phase = start % repeat.period;
            let begin = if repeat.phase >= repeat.period - phase {
                repeat.phase - (repeat.period - phase)
            } else {
                repeat.phase + phase
            };
            let first_len = length.min(repeat.period - begin);
            if first_len == length {
                return root.bounded_exact_peaks_for_frames(begin, begin + length, max_pcm_frames);
            }
            let first_budget = max_pcm_frames / 2;
            let mut peaks =
                root.bounded_exact_peaks_for_frames(begin, begin + first_len, first_budget)?;
            let rest = root.bounded_exact_peaks_for_frames(
                0,
                length - first_len,
                max_pcm_frames - first_budget,
            )?;
            merge(&mut peaks, rest);
            return Some(peaks);
        }
        let count = self.bins.len();
        let width = self.source_frames / count;
        let extra = self.source_frames % count;
        let wide_frames = (width + 1).saturating_mul(extra);
        let bin_at = |frame: usize| {
            if frame < wide_frames {
                frame / (width + 1)
            } else {
                extra + (frame - wide_frames) / width
            }
        };
        let boundary = |bin: usize| bin * width + bin.min(extra);
        let first = bin_at(start);
        let last = bin_at(end - 1);
        if first == last {
            if start == boundary(first) && end == boundary(first + 1) {
                return self.bins.get(first).copied();
            }
            return self.exact_peaks_for_frames(start, end, max_pcm_frames);
        }
        let whole_start = if start == boundary(first) {
            start
        } else {
            boundary(first + 1)
        };
        let whole_end = if end == boundary(last + 1) {
            end
        } else {
            boundary(last)
        };
        let partial = self
            .pcm_frames(start..whole_start)
            .checked_add(self.pcm_frames(whole_end..end))?;
        if partial > max_pcm_frames {
            return None;
        }
        let mut result = None;
        if start < whole_start {
            include(
                &mut result,
                self.exact_peaks_for_frames(start, whole_start, max_pcm_frames)?,
            );
        }
        if whole_start < whole_end {
            let first_whole = first + usize::from(start < whole_start);
            let after_whole = last + usize::from(whole_end == end);
            include(
                &mut result,
                self.cached_peaks_for_bins(first_whole, after_whole)?,
            );
        }
        if whole_end < end {
            include(
                &mut result,
                self.exact_peaks_for_frames(whole_end, end, max_pcm_frames)?,
            );
        }
        result
    }

    /// Signed channel extrema for a half-open source range, with no allocation.
    /// Deep zoom reads at most 64 shared PCM frames; wider queries use cached
    /// pairwise extrema and conservatively include intersecting boundary bins.
    pub fn peaks_for_frames(&self, start: usize, end: usize) -> Option<[Peak; 2]> {
        let start = start.min(self.source_frames);
        let end = end.min(self.source_frames);
        if start >= end || self.bins.is_empty() || self.bins.len() > self.source_frames {
            return None;
        }
        if end - start <= 64 && self.samples.is_some() {
            return self.exact_range(start, end);
        }
        if let (Some(repeat), Some(root)) = (self.repeat, self.repeat_root.as_deref()) {
            let length = end - start;
            if length >= repeat.period {
                return root.peaks_for_frames(0, repeat.period);
            }
            let phase = start % repeat.period;
            let begin = if repeat.phase >= repeat.period - phase {
                repeat.phase - (repeat.period - phase)
            } else {
                repeat.phase + phase
            };
            let first_len = length.min(repeat.period - begin);
            let mut peaks = root.peaks_for_frames(begin, begin + first_len)?;
            if first_len < length {
                merge(&mut peaks, root.peaks_for_frames(0, length - first_len)?);
            }
            return Some(peaks);
        }
        let count = self.bins.len();
        let width = self.source_frames / count;
        let extra = self.source_frames % count;
        let wide_frames = (width + 1).saturating_mul(extra);
        let bin_at = |frame: usize| {
            if frame < wide_frames {
                frame / (width + 1)
            } else {
                extra + (frame - wide_frames) / width
            }
        };
        self.cached_peaks_for_bins(bin_at(start), bin_at(end - 1) + 1)
    }

    /// Root-mean-square amplitude per channel for a half-open source range.
    /// Returns `None` for peak-only summaries without RMS storage.
    pub fn rms_for_frames(&self, start: usize, end: usize) -> Option<[f32; 2]> {
        self.rms_bins.as_ref()?;
        let start = start.min(self.source_frames);
        let end = end.min(self.source_frames);
        if start >= end || self.bins.is_empty() || self.bins.len() > self.source_frames {
            return None;
        }
        if end - start <= 64 && self.samples.is_some() {
            return self.exact_rms_range(start, end);
        }
        if let (Some(repeat), Some(root)) = (self.repeat, self.repeat_root.as_deref()) {
            let length = end - start;
            if length >= repeat.period {
                return root.rms_for_frames(0, repeat.period);
            }
            let phase = start % repeat.period;
            let begin = if repeat.phase >= repeat.period - phase {
                repeat.phase - (repeat.period - phase)
            } else {
                repeat.phase + phase
            };
            let first_len = length.min(repeat.period - begin);
            let first = root.rms_for_frames(begin, begin + first_len)?;
            if first_len == length {
                return Some(first);
            }
            let second_len = length - first_len;
            let second = root.rms_for_frames(0, second_len)?;
            let total = length as f64;
            return Some([
                ((f64::from(first[0]).powi(2) * first_len as f64
                    + f64::from(second[0]).powi(2) * second_len as f64)
                    / total)
                    .sqrt() as f32,
                ((f64::from(first[1]).powi(2) * first_len as f64
                    + f64::from(second[1]).powi(2) * second_len as f64)
                    / total)
                    .sqrt() as f32,
            ]);
        }
        let count = self.bins.len();
        let width = self.source_frames / count;
        let extra = self.source_frames % count;
        let wide_frames = (width + 1).saturating_mul(extra);
        let bin_at = |frame: usize| {
            if frame < wide_frames {
                frame / (width + 1)
            } else {
                extra + (frame - wide_frames) / width
            }
        };
        let ms =
            self.cached_mean_square_for_bins(bin_at(start), bin_at(end - 1) + 1, width, extra)?;
        Some([ms[0].max(0.0).sqrt(), ms[1].max(0.0).sqrt()])
    }

    fn exact_rms_range(&self, start: usize, end: usize) -> Option<[f32; 2]> {
        let len = end.checked_sub(start)?;
        if len == 0 {
            return None;
        }
        let frames = self.samples.as_ref()?.frames();
        if let Some(map) = &self.sparse {
            let mut sum_sq = [0.0_f64; 2];
            map.visit(start..end, |_, packed| {
                let seg = scan_sum_sq_slice(&frames[packed]);
                sum_sq[0] += seg[0];
                sum_sq[1] += seg[1];
            });
            return Some([
                (sum_sq[0] / len as f64).sqrt() as f32,
                (sum_sq[1] / len as f64).sqrt() as f32,
            ]);
        }
        let sum_sq = if let Some(repeat) = self.repeat {
            let root = frames.get(repeat.offset..repeat.offset.checked_add(repeat.period)?)?;
            let full_cycles = len / repeat.period;
            let rem = len % repeat.period;
            let mut acc = if full_cycles > 0 {
                let cycle_sq = scan_sum_sq_slice(root);
                [
                    cycle_sq[0] * full_cycles as f64,
                    cycle_sq[1] * full_cycles as f64,
                ]
            } else {
                [0.0; 2]
            };
            if rem > 0 {
                let phase = start % repeat.period;
                let begin = if repeat.phase >= repeat.period - phase {
                    repeat.phase - (repeat.period - phase)
                } else {
                    repeat.phase + phase
                };
                let first_len = rem.min(repeat.period - begin);
                let s0 = scan_sum_sq_slice(&root[begin..begin + first_len]);
                acc[0] += s0[0];
                acc[1] += s0[1];
                if first_len < rem {
                    let s1 = scan_sum_sq_slice(&root[..rem - first_len]);
                    acc[0] += s1[0];
                    acc[1] += s1[1];
                }
            }
            acc
        } else {
            scan_sum_sq_slice(frames.get(start..end)?)
        };
        Some([
            (sum_sq[0] / len as f64).sqrt() as f32,
            (sum_sq[1] / len as f64).sqrt() as f32,
        ])
    }

    fn cached_mean_square_for_bins(
        &self,
        mut left: usize,
        mut right: usize,
        width: usize,
        extra: usize,
    ) -> Option<[f32; 2]> {
        let rms_bins = self.rms_bins.as_deref()?;
        let bin_count = rms_bins.len();
        let mut level = 0_usize;
        let mut weighted = [0.0_f64; 2];
        let mut total_frames = 0_usize;
        while left < right {
            let nodes = if level == 0 {
                rms_bins
            } else {
                self.rms_levels.get(level - 1)?.as_slice()
            };
            let span = 1_usize.checked_shl(level as u32).unwrap_or(usize::MAX);
            if left % 2 == 1 {
                let node = *nodes.get(left)?;
                let w = node_frame_count_with(width, extra, bin_count, span, left);
                weighted[0] += f64::from(node[0]) * w as f64;
                weighted[1] += f64::from(node[1]) * w as f64;
                total_frames += w;
                left += 1;
            }
            if right % 2 == 1 {
                right -= 1;
                let node = *nodes.get(right)?;
                let w = node_frame_count_with(width, extra, bin_count, span, right);
                weighted[0] += f64::from(node[0]) * w as f64;
                weighted[1] += f64::from(node[1]) * w as f64;
                total_frames += w;
            }
            left /= 2;
            right /= 2;
            level += 1;
        }
        if total_frames == 0 {
            return None;
        }
        Some([
            (weighted[0] / total_frames as f64) as f32,
            (weighted[1] / total_frames as f64) as f32,
        ])
    }

    fn cached_peaks_for_bins(&self, mut left: usize, mut right: usize) -> Option<[Peak; 2]> {
        let mut level = 0;
        let mut result = None;
        while left < right {
            let nodes = if level == 0 {
                self.bins.as_slice()
            } else {
                self.levels.get(level - 1)?.as_slice()
            };
            if left % 2 == 1 {
                include(&mut result, *nodes.get(left)?);
                left += 1;
            }
            if right % 2 == 1 {
                right -= 1;
                include(&mut result, *nodes.get(right)?);
            }
            left /= 2;
            right /= 2;
            level += 1;
        }
        result
    }
}
#[inline]
fn bin_frame_boundary_with(width: usize, extra: usize, bin: usize) -> usize {
    bin * width + bin.min(extra)
}

#[inline]
fn node_frame_count_with(
    width: usize,
    extra: usize,
    bin_count: usize,
    span: usize,
    index: usize,
) -> usize {
    let start_bin = index.saturating_mul(span).min(bin_count);
    let end_bin = index.saturating_add(1).saturating_mul(span).min(bin_count);
    bin_frame_boundary_with(width, extra, end_bin)
        .saturating_sub(bin_frame_boundary_with(width, extra, start_bin))
}

#[inline]
fn scan_peaks_slice(slice: &[[f32; 2]]) -> Option<[Peak; 2]> {
    let (&first, rest) = slice.split_first()?;
    let mut min_l0 = first[0];
    let mut max_l0 = first[0];
    let mut min_l1 = first[0];
    let mut max_l1 = first[0];
    let mut min_l2 = first[0];
    let mut max_l2 = first[0];
    let mut min_l3 = first[0];
    let mut max_l3 = first[0];
    let mut min_r0 = first[1];
    let mut max_r0 = first[1];
    let mut min_r1 = first[1];
    let mut max_r1 = first[1];
    let mut min_r2 = first[1];
    let mut max_r2 = first[1];
    let mut min_r3 = first[1];
    let mut max_r3 = first[1];
    let chunks = rest.chunks_exact(4);
    let rem = chunks.remainder();
    for chunk in chunks {
        let [a, b, c, d] = [chunk[0], chunk[1], chunk[2], chunk[3]];
        min_l0 = min_l0.min(a[0]);
        max_l0 = max_l0.max(a[0]);
        min_l1 = min_l1.min(b[0]);
        max_l1 = max_l1.max(b[0]);
        min_l2 = min_l2.min(c[0]);
        max_l2 = max_l2.max(c[0]);
        min_l3 = min_l3.min(d[0]);
        max_l3 = max_l3.max(d[0]);
        min_r0 = min_r0.min(a[1]);
        max_r0 = max_r0.max(a[1]);
        min_r1 = min_r1.min(b[1]);
        max_r1 = max_r1.max(b[1]);
        min_r2 = min_r2.min(c[1]);
        max_r2 = max_r2.max(c[1]);
        min_r3 = min_r3.min(d[1]);
        max_r3 = max_r3.max(d[1]);
    }
    let mut min_l = min_l0.min(min_l1).min(min_l2.min(min_l3));
    let mut max_l = max_l0.max(max_l1).max(max_l2.max(max_l3));
    let mut min_r = min_r0.min(min_r1).min(min_r2.min(min_r3));
    let mut max_r = max_r0.max(max_r1).max(max_r2.max(max_r3));
    for &sample in rem {
        min_l = min_l.min(sample[0]);
        max_l = max_l.max(sample[0]);
        min_r = min_r.min(sample[1]);
        max_r = max_r.max(sample[1]);
    }
    Some([
        Peak {
            min: min_l,
            max: max_l,
        },
        Peak {
            min: min_r,
            max: max_r,
        },
    ])
}

#[inline]
fn scan_sum_sq_slice(slice: &[[f32; 2]]) -> [f64; 2] {
    let mut l0 = 0.0_f64;
    let mut l1 = 0.0_f64;
    let mut l2 = 0.0_f64;
    let mut l3 = 0.0_f64;
    let mut r0 = 0.0_f64;
    let mut r1 = 0.0_f64;
    let mut r2 = 0.0_f64;
    let mut r3 = 0.0_f64;
    let chunks = slice.chunks_exact(4);
    let rem = chunks.remainder();
    for chunk in chunks {
        let [a, b, c, d] = [chunk[0], chunk[1], chunk[2], chunk[3]];
        let al = f64::from(a[0]);
        let bl = f64::from(b[0]);
        let cl = f64::from(c[0]);
        let dl = f64::from(d[0]);
        let ar = f64::from(a[1]);
        let br = f64::from(b[1]);
        let cr = f64::from(c[1]);
        let dr = f64::from(d[1]);
        l0 += al * al;
        l1 += bl * bl;
        l2 += cl * cl;
        l3 += dl * dl;
        r0 += ar * ar;
        r1 += br * br;
        r2 += cr * cr;
        r3 += dr * dr;
    }
    let mut sum_l = (l0 + l1) + (l2 + l3);
    let mut sum_r = (r0 + r1) + (r2 + r3);
    for &sample in rem {
        let sl = f64::from(sample[0]);
        let sr = f64::from(sample[1]);
        sum_l += sl * sl;
        sum_r += sr * sr;
    }
    [sum_l, sum_r]
}

#[inline]
fn accumulate_peaks_rms_and_diff(
    window: &[[f32; 2]],
    peaks: &mut [Peak; 2],
    sum_sq: &mut [f64; 2],
    diff_bits: &mut u32,
) {
    let mut min_l = peaks[0].min;
    let mut max_l = peaks[0].max;
    let mut min_r = peaks[1].min;
    let mut max_r = peaks[1].max;
    let mut sum_l = sum_sq[0];
    let mut sum_r = sum_sq[1];
    let mut diff = *diff_bits;
    if window.len() < 16 {
        for &sample in window {
            diff |= sample[0].to_bits() ^ sample[1].to_bits();
            min_l = min_l.min(sample[0]);
            max_l = max_l.max(sample[0]);
            min_r = min_r.min(sample[1]);
            max_r = max_r.max(sample[1]);
            let sl = f64::from(sample[0]);
            let sr = f64::from(sample[1]);
            sum_l += sl * sl;
            sum_r += sr * sr;
        }
    } else {
        // Process in L1-hot 256-frame (2 KiB) strips with separated peak, diff,
        // and sum-of-squares passes so LLVM can NEON-vectorize each pass
        // without hitting ARM64 FP/SIMD register pressure.
        for strip in window.chunks(256) {
            if let Some(p) = scan_peaks_slice(strip) {
                min_l = min_l.min(p[0].min);
                max_l = max_l.max(p[0].max);
                min_r = min_r.min(p[1].min);
                max_r = max_r.max(p[1].max);
            }
            let sq = scan_sum_sq_slice(strip);
            sum_l += sq[0];
            sum_r += sq[1];
            if diff == 0 {
                for &sample in strip {
                    diff |= sample[0].to_bits() ^ sample[1].to_bits();
                }
            }
        }
    }
    peaks[0] = Peak {
        min: min_l,
        max: max_l,
    };
    peaks[1] = Peak {
        min: min_r,
        max: max_r,
    };
    sum_sq[0] = sum_l;
    sum_sq[1] = sum_r;
    *diff_bits = diff;
}

/// Non-negative binary segment tree over per-bin `[f64; 2]` sum-of-squares for
/// fast O(log B) range queries on repeated clips without subtraction cancellation.
struct SumSqTree {
    leaves: Vec<[f64; 2]>,
    levels: Vec<Vec<[f64; 2]>>,
}

impl SumSqTree {
    fn build(leaves: Vec<[f64; 2]>) -> Result<Self, ImportError> {
        let mut levels = Vec::new();
        levels
            .try_reserve_exact(16)
            .map_err(|_| ImportError::AllocationFailed)?;
        let mut previous = leaves.as_slice();
        while previous.len() > 1 {
            let mut next = Vec::new();
            next.try_reserve_exact(previous.len().div_ceil(2))
                .map_err(|_| ImportError::AllocationFailed)?;
            for pair in previous.chunks(2) {
                let sum = if let Some(right) = pair.get(1) {
                    [pair[0][0] + right[0], pair[0][1] + right[1]]
                } else {
                    pair[0]
                };
                next.push(sum);
            }
            levels.push(next);
            previous = levels.last().map(Vec::as_slice).unwrap_or(&[]);
        }
        Ok(Self { leaves, levels })
    }

    fn total(&self) -> [f64; 2] {
        self.levels
            .last()
            .and_then(|top| top.first().copied())
            .or_else(|| self.leaves.first().copied())
            .unwrap_or([0.0; 2])
    }

    fn query_bins(&self, mut left: usize, mut right: usize) -> [f64; 2] {
        let mut level = 0_usize;
        let mut acc = [0.0_f64; 2];
        while left < right {
            let nodes = if level == 0 {
                self.leaves.as_slice()
            } else {
                match self.levels.get(level - 1) {
                    Some(slice) => slice.as_slice(),
                    None => break,
                }
            };
            if left % 2 == 1 {
                if let Some(node) = nodes.get(left) {
                    acc[0] += node[0];
                    acc[1] += node[1];
                }
                left += 1;
            }
            if right % 2 == 1 {
                right -= 1;
                if let Some(node) = nodes.get(right) {
                    acc[0] += node[0];
                    acc[1] += node[1];
                }
            }
            left /= 2;
            right /= 2;
            level += 1;
        }
        acc
    }
}

fn merge(target: &mut [Peak; 2], other: [Peak; 2]) {
    for (target, other) in target.iter_mut().zip(other) {
        target.min = target.min.min(other.min);
        target.max = target.max.max(other.max);
    }
}
fn include(result: &mut Option<[Peak; 2]>, peaks: [Peak; 2]) {
    if let Some(current) = result {
        merge(current, peaks);
    } else {
        *result = Some(peaks);
    }
}

/// Summary for editor deep zoom: shares resident PCM for exact sub-bin queries.
pub fn summarize(audio: &Audio, requested_bins: usize) -> Result<Waveform, ImportError> {
    let mut waveform = summarize_peaks(audio, requested_bins)?;
    waveform.samples = Some(audio.clone());
    Ok(waveform)
}

/// Summarize a packed resident root with exact silence for its empty intervals.
pub fn summarize_sparse(
    audio: &Audio,
    map: Arc<SparseFrameMap>,
    requested_bins: usize,
) -> Result<Waveform, ImportError> {
    if !(1..=MAX_BINS).contains(&requested_bins) || audio.frames().len() != map.packed_len() {
        return Err(ImportError::LimitExceeded("invalid sparse waveform extent"));
    }
    let frames = map.extent();
    let count = requested_bins.min(frames);
    let mut bins = Vec::new();
    bins.try_reserve_exact(count)
        .map_err(|_| ImportError::AllocationFailed)?;
    let mut mean_squares = Vec::new();
    mean_squares
        .try_reserve_exact(count)
        .map_err(|_| ImportError::AllocationFailed)?;
    let width = frames / count;
    let extra = frames % count;
    let mut start = 0;
    let mut identical_channels = true;
    for bin in 0..count {
        let end = start + width + usize::from(bin < extra);
        let len = (end - start) as f64;
        let mut sum_sq = [0.0_f64; 2];
        bins.push(sparse_peaks_observed(audio, &map, start..end, |frame| {
            identical_channels &= frame[0].to_bits() == frame[1].to_bits();
            sum_sq[0] += f64::from(frame[0]) * f64::from(frame[0]);
            sum_sq[1] += f64::from(frame[1]) * f64::from(frame[1]);
        }));
        mean_squares.push([(sum_sq[0] / len) as f32, (sum_sq[1] / len) as f32]);
        start = end;
    }
    let mut waveform = Waveform::from_peaks_and_mean_squares(frames, bins, mean_squares)?;
    waveform.samples = Some(audio.clone());
    waveform.sparse = Some(map);
    waveform.identical_channels = identical_channels;
    Ok(waveform)
}

fn sparse_peaks(audio: &Audio, map: &SparseFrameMap, range: Range<usize>) -> [Peak; 2] {
    sparse_peaks_observed(audio, map, range, |_| {})
}

fn sparse_peaks_observed(
    audio: &Audio,
    map: &SparseFrameMap,
    range: Range<usize>,
    mut observe: impl FnMut([f32; 2]),
) -> [Peak; 2] {
    const SILENCE: [Peak; 2] = [Peak { min: 0.0, max: 0.0 }; 2];
    let length = range.len();
    let mut occupied = 0;
    let mut result = None;
    map.visit(range, |_, packed| {
        occupied += packed.len();
        for &sample in &audio.frames()[packed] {
            observe(sample);
            include(&mut result, sample.map(|x| Peak { min: x, max: x }));
        }
    });
    if occupied < length {
        include(&mut result, SILENCE);
    }
    result.unwrap_or(SILENCE)
}

/// Summary of `frames` frames looping `audio[offset..offset + period)` from
/// `phase`, without materializing the repeated PCM. Shares the root for deep zoom.
pub fn summarize_repeated(
    audio: &Audio,
    repeat: Repeat,
    frames: usize,
    requested_bins: usize,
) -> Result<Waveform, ImportError> {
    if requested_bins == 0 || requested_bins > MAX_BINS {
        return Err(ImportError::LimitExceeded("waveform bins must be 1..65536"));
    }
    if frames == 0
        || repeat.period == 0
        || repeat.phase >= repeat.period
        || repeat
            .offset
            .checked_add(repeat.period)
            .is_none_or(|end| end > audio.frames().len())
    {
        return Err(ImportError::LimitExceeded(
            "invalid repeated waveform extent",
        ));
    }
    let root = &audio.frames()[repeat.offset..repeat.offset + repeat.period];
    let (mut root_summary, root_bin_sum_sq) =
        summarize_slice_inner(root, requested_bins, true, || Ok(()))?;
    let sum_sq_tree = SumSqTree::build(root_bin_sum_sq)?;
    let root_peaks = root_summary
        .levels
        .last()
        .and_then(|top| top.first().copied())
        .or_else(|| root_summary.bins.first().copied())
        .ok_or(ImportError::LimitExceeded(
            "invalid repeated waveform extent",
        ))?;
    let root_total_sq = sum_sq_tree.total();
    let root_bin_count = root_summary.bins.len();
    let root_width = root.len() / root_bin_count;
    let root_extra = root.len() % root_bin_count;
    let root_wide_frames = (root_width + 1).saturating_mul(root_extra);
    let use_tree = root_bin_count >= 8;

    let count = requested_bins.min(frames);
    let mut bins = Vec::new();
    bins.try_reserve_exact(count)
        .map_err(|_| ImportError::AllocationFailed)?;
    let mut mean_squares = Vec::new();
    mean_squares
        .try_reserve_exact(count)
        .map_err(|_| ImportError::AllocationFailed)?;
    let width = frames / count;
    let extra = frames % count;
    let mut index = repeat.phase;
    for bin in 0..count {
        let length = width + usize::from(bin < extra);
        let full_cycles = length / repeat.period;
        let rem = length % repeat.period;
        let (peaks, sum_sq) = if full_cycles > 0 {
            let mut sum_sq = [
                root_total_sq[0] * full_cycles as f64,
                root_total_sq[1] * full_cycles as f64,
            ];
            if rem > 0 {
                let first_len = rem.min(repeat.period - index);
                let (_, s0) = query_root_interval(
                    root,
                    &root_summary,
                    &sum_sq_tree,
                    use_tree,
                    root_width,
                    root_extra,
                    root_wide_frames,
                    index,
                    index + first_len,
                    false,
                );
                sum_sq[0] += s0[0];
                sum_sq[1] += s0[1];
                if first_len < rem {
                    let (_, s1) = query_root_interval(
                        root,
                        &root_summary,
                        &sum_sq_tree,
                        use_tree,
                        root_width,
                        root_extra,
                        root_wide_frames,
                        0,
                        rem - first_len,
                        false,
                    );
                    sum_sq[0] += s1[0];
                    sum_sq[1] += s1[1];
                }
            }
            (root_peaks, sum_sq)
        } else {
            let first_len = rem.min(repeat.period - index);
            let (p0, mut sum_sq) = query_root_interval(
                root,
                &root_summary,
                &sum_sq_tree,
                use_tree,
                root_width,
                root_extra,
                root_wide_frames,
                index,
                index + first_len,
                true,
            );
            let mut peaks = p0.unwrap_or([Peak { min: 0.0, max: 0.0 }; 2]);
            if first_len < rem {
                let (p1, s1) = query_root_interval(
                    root,
                    &root_summary,
                    &sum_sq_tree,
                    use_tree,
                    root_width,
                    root_extra,
                    root_wide_frames,
                    0,
                    rem - first_len,
                    true,
                );
                if let Some(other) = p1 {
                    merge(&mut peaks, other);
                }
                sum_sq[0] += s1[0];
                sum_sq[1] += s1[1];
            }
            (peaks, sum_sq)
        };
        index += rem;
        if index >= repeat.period {
            index -= repeat.period;
        }
        bins.push(peaks);
        mean_squares.push([
            (sum_sq[0] / length as f64) as f32,
            (sum_sq[1] / length as f64) as f32,
        ]);
    }
    let mut waveform = Waveform::from_peaks_and_mean_squares(frames, bins, mean_squares)?;
    waveform.samples = Some(audio.clone());
    waveform.repeat = Some(repeat);
    root_summary.samples = Some(audio.clone());
    root_summary.repeat = Some(Repeat { phase: 0, ..repeat });
    waveform.identical_channels = root_summary.identical_channels;
    waveform.repeat_root = Some(Box::new(root_summary));
    Ok(waveform)
}

#[allow(clippy::too_many_arguments)]
fn query_root_interval(
    root: &[[f32; 2]],
    root_summary: &Waveform,
    sum_sq_tree: &SumSqTree,
    use_tree: bool,
    root_width: usize,
    root_extra: usize,
    root_wide_frames: usize,
    start: usize,
    end: usize,
    need_peaks: bool,
) -> (Option<[Peak; 2]>, [f64; 2]) {
    if start >= end {
        return (None, [0.0; 2]);
    }
    let scan_direct = |slice: &[[f32; 2]]| -> (Option<[Peak; 2]>, [f64; 2]) {
        if need_peaks {
            let first = slice[0];
            let mut peaks = first.map(|sample| Peak {
                min: sample,
                max: sample,
            });
            let mut sq = [
                f64::from(first[0]) * f64::from(first[0]),
                f64::from(first[1]) * f64::from(first[1]),
            ];
            let mut diff = 0_u32;
            accumulate_peaks_rms_and_diff(&slice[1..], &mut peaks, &mut sq, &mut diff);
            (Some(peaks), sq)
        } else {
            (None, scan_sum_sq_slice(slice))
        }
    };
    if !use_tree || end - start <= 2 * (root_width + 1) {
        return scan_direct(&root[start..end]);
    }
    let bin_at = |frame: usize| {
        if frame < root_wide_frames {
            frame / (root_width + 1)
        } else {
            root_extra + (frame - root_wide_frames) / root_width
        }
    };
    let boundary = |bin: usize| bin * root_width + bin.min(root_extra);
    let first = bin_at(start);
    let last = bin_at(end - 1);
    let whole_start = if start == boundary(first) {
        start
    } else {
        boundary(first + 1)
    };
    let whole_end = if end == boundary(last + 1) {
        end
    } else {
        boundary(last)
    };
    if whole_start >= whole_end {
        return scan_direct(&root[start..end]);
    }
    let first_whole = first + usize::from(start < whole_start);
    let after_whole = last + usize::from(whole_end == end);
    let mut sum_sq = sum_sq_tree.query_bins(first_whole, after_whole);
    let mut peaks = if need_peaks {
        root_summary.cached_peaks_for_bins(first_whole, after_whole)
    } else {
        None
    };
    if start < whole_start {
        let (p, s) = scan_direct(&root[start..whole_start]);
        if let Some(p) = p {
            include(&mut peaks, p);
        }
        sum_sq[0] += s[0];
        sum_sq[1] += s[1];
    }
    if whole_end < end {
        let (p, s) = scan_direct(&root[whole_end..end]);
        if let Some(p) = p {
            include(&mut peaks, p);
        }
        sum_sq[0] += s[0];
        sum_sq[1] += s[1];
    }
    (peaks, sum_sq)
}

/// Peak-only browser metadata. Decoded PCM is borrowed during construction and
/// is not kept alive by the summary or its range-query hierarchy.
pub fn summarize_peaks(audio: &Audio, requested_bins: usize) -> Result<Waveform, ImportError> {
    summarize_slice(audio.frames(), requested_bins)
}

/// Peak-only summary with cooperative cancellation on the control worker.
/// Checks before allocation, between bins and at most every 65,536 PCM frames
/// inside a bin. Pyramid construction is bounded by [`MAX_BINS`]; cancellation
/// is checked again afterwards. An uninterrupted result has the same peak bits
/// and range queries as [`summarize_peaks`]. Never returns a partial waveform.
pub fn summarize_peaks_cancellable(
    audio: &Audio,
    requested_bins: usize,
    cancel: &AtomicBool,
) -> Result<Waveform, ImportError> {
    summarize_slice_with_check(audio.frames(), requested_bins, || crate::cancelled(cancel))
}

fn summarize_slice(frames: &[[f32; 2]], requested_bins: usize) -> Result<Waveform, ImportError> {
    summarize_slice_with_check(frames, requested_bins, || Ok(()))
}

fn summarize_slice_with_check(
    frames: &[[f32; 2]],
    requested_bins: usize,
    check: impl FnMut() -> Result<(), ImportError>,
) -> Result<Waveform, ImportError> {
    let (waveform, _) = summarize_slice_inner(frames, requested_bins, false, check)?;
    Ok(waveform)
}

fn summarize_slice_inner(
    frames: &[[f32; 2]],
    requested_bins: usize,
    collect_bin_sum_sq: bool,
    mut check: impl FnMut() -> Result<(), ImportError>,
) -> Result<(Waveform, Vec<[f64; 2]>), ImportError> {
    check()?;
    if requested_bins == 0 || requested_bins > MAX_BINS {
        return Err(ImportError::LimitExceeded("waveform bins must be 1..65536"));
    }
    let count = requested_bins.min(frames.len());
    let mut bins = Vec::new();
    bins.try_reserve_exact(count)
        .map_err(|_| ImportError::AllocationFailed)?;
    let mut mean_squares = Vec::new();
    mean_squares
        .try_reserve_exact(count)
        .map_err(|_| ImportError::AllocationFailed)?;
    let mut bin_sum_sq = Vec::new();
    if collect_bin_sum_sq {
        bin_sum_sq
            .try_reserve_exact(count)
            .map_err(|_| ImportError::AllocationFailed)?;
    }
    // Quotient/remainder avoids multiplication overflow for long resident sources.
    let width = frames.len() / count;
    let extra = frames.len() % count;
    let mut start = 0;
    let mut diff_bits = 0_u32;
    for bin in 0..count {
        check()?;
        let end = start + width + usize::from(bin < extra);
        let first = frames[start];
        diff_bits |= first[0].to_bits() ^ first[1].to_bits();
        let mut peaks = first.map(|sample| Peak {
            min: sample,
            max: sample,
        });
        let mut sum_sq = [
            f64::from(first[0]) * f64::from(first[0]),
            f64::from(first[1]) * f64::from(first[1]),
        ];
        for window in frames[start + 1..end].chunks(crate::CANCEL_CHECK_FRAMES) {
            check()?;
            accumulate_peaks_rms_and_diff(window, &mut peaks, &mut sum_sq, &mut diff_bits);
        }
        let len = (end - start) as f64;
        bins.push(peaks);
        mean_squares.push([(sum_sq[0] / len) as f32, (sum_sq[1] / len) as f32]);
        if collect_bin_sum_sq {
            bin_sum_sq.push(sum_sq);
        }
        start = end;
    }
    let mut waveform = Waveform::from_peaks_and_mean_squares(frames.len(), bins, mean_squares)?;
    waveform.identical_channels = diff_bits == 0;
    check()?;
    Ok((waveform, bin_sum_sq))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_scan_cancellation_interrupts_one_large_bin() {
        let frames = vec![[0.25, -0.5]; 4 * crate::CANCEL_CHECK_FRAMES + 7];
        let cancel = AtomicBool::new(false);
        let mut checks = 0;
        let result = summarize_slice_with_check(&frames, 1, || {
            checks += 1;
            // Entry, bin and two scan windows have been admitted. Cancel at
            // the next window, independently of thread scheduling or clocks.
            if checks == 5 {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            crate::cancelled(&cancel)
        });
        assert!(matches!(result, Err(ImportError::Cancelled)));
        assert_eq!(checks, 5, "no partial result or further scan after refusal");

        let audio = Audio::new(48_000, frames).unwrap();
        assert!(matches!(
            summarize_peaks_cancellable(&audio, 1, &cancel),
            Err(ImportError::Cancelled)
        ));
    }

    #[test]
    fn uninterrupted_cancellable_peaks_preserve_bits_and_range_queries() {
        let mut frames = vec![[-0.0, 0.0]; 2 * crate::CANCEL_CHECK_FRAMES + 7];
        frames[crate::CANCEL_CHECK_FRAMES - 1] = [0.75, -0.5];
        frames[crate::CANCEL_CHECK_FRAMES] = [-0.25, 0.875];
        *frames.last_mut().unwrap() = [1.0, -1.0];
        let audio = Audio::new(48_000, frames).unwrap();
        let cancel = AtomicBool::new(false);
        let bits = |peaks: Option<[Peak; 2]>| {
            peaks.map(|peaks| peaks.map(|peak| (peak.min.to_bits(), peak.max.to_bits())))
        };
        for bins in [1, 17, 4096, MAX_BINS] {
            let expected = summarize_peaks(&audio, bins).unwrap();
            let actual = summarize_peaks_cancellable(&audio, bins, &cancel).unwrap();
            assert_eq!(actual.source_frames, audio.frames().len());
            assert_eq!(actual.bins.len(), expected.bins.len());
            assert!(actual.samples.is_none());
            for (&actual, &expected) in actual.bins.iter().zip(&expected.bins) {
                assert_eq!(bits(Some(actual)), bits(Some(expected)));
            }
            for (start, end) in [
                (0, 1),
                (
                    crate::CANCEL_CHECK_FRAMES - 1,
                    crate::CANCEL_CHECK_FRAMES + 1,
                ),
                (0, audio.frames().len()),
            ] {
                assert_eq!(
                    bits(actual.peaks_for_frames(start, end)),
                    bits(expected.peaks_for_frames(start, end))
                );
            }
        }
    }

    #[test]
    fn repeated_summary_matches_materialized_loop_without_copying_pcm() {
        let root: Vec<_> = (0..97)
            .map(|i| [((i * 37) % 53) as f32, -(((i * 29) % 41) as f32)])
            .collect();
        let audio = Audio::new(48_000, root.clone()).unwrap();
        let repeat = Repeat {
            offset: 11,
            period: 60,
            phase: 17,
        };
        let frames = 1_013;
        let tiled: Vec<_> = (0..frames)
            .map(|f| root[repeat.offset + (repeat.phase + f) % repeat.period])
            .collect();
        let expected = summarize(&Audio::new(48_000, tiled).unwrap(), 37).unwrap();
        let actual = summarize_repeated(&audio, repeat, frames, 37).unwrap();
        assert_eq!(actual.source_frames, frames);
        assert_eq!(actual.bins, expected.bins);
        for (start, end) in [(0, 5), (55, 70), (1_000, 1_013), (40, 900), (0, frames)] {
            assert_eq!(
                actual.peaks_for_frames(start, end),
                expected.peaks_for_frames(start, end),
                "{start}..{end}"
            );
            assert_eq!(
                actual.bounded_exact_peaks_for_frames(start, end, 64),
                expected.bounded_exact_peaks_for_frames(start, end, 64),
                "exact {start}..{end}"
            );
        }
        // Loop geometry is part of identity; plain root reuse never matches it.
        assert!(actual.shares_repeat_with(&audio, repeat, frames));
        assert!(!actual.shares_repeat_with(
            &audio,
            Repeat {
                phase: 18,
                ..repeat
            },
            frames
        ));
        assert!(!actual.shares_repeat_with(&audio, repeat, frames - 1));
        assert!(!actual.shares_audio_with(&audio));
        for invalid in [
            Repeat {
                period: 0,
                ..repeat
            },
            Repeat {
                phase: 60,
                ..repeat
            },
            Repeat {
                offset: 38,
                ..repeat
            },
        ] {
            assert!(summarize_repeated(&audio, invalid, frames, 37).is_err());
        }
        assert!(summarize_repeated(&audio, repeat, 0, 37).is_err());
    }

    #[test]
    fn long_repeated_summary_queries_the_cycle_with_phase_and_wrap() {
        let mut pcm = vec![[0.0, 0.0]; 16_020];
        pcm[10 + 2_010] = [1.0, -0.75];
        pcm[10 + 15_990] = [-0.25, 0.5];
        let audio = Audio::new(48_000, pcm).unwrap();
        let repeat = Repeat {
            offset: 10,
            period: 16_000,
            phase: 100,
        };
        let waveform = summarize_repeated(&audio, repeat, 8_000_000, 1_024).unwrap();
        assert!(waveform.is_repeated());
        let zero = [Peak { min: 0.0, max: 0.0 }; 2];
        for cycle in [0, 249, 498] {
            let start = cycle * repeat.period;
            assert_eq!(
                waveform.peaks_for_frames(start + 6_000, start + 10_097),
                Some(zero)
            );
            let peak = waveform
                .peaks_for_frames(start + 1_900, start + 2_060)
                .unwrap();
            assert_eq!(peak[0].max, 1.0);
            assert_eq!(peak[1].min, -0.75);
            let seam = waveform
                .peaks_for_frames(start + 15_800, start + 16_100)
                .unwrap();
            assert_eq!(seam[0].min, -0.25);
            assert_eq!(seam[1].max, 0.5);
        }
        assert!(
            waveform.cached_bin_count() > waveform.bins.len() * 2,
            "both pyramids count toward retained budget"
        );
    }

    #[test]
    fn bounded_exact_peaks_respect_residency_limits_and_ranges() {
        let mut frames = vec![[0.0, 0.0]; 1_000];
        frames[300] = [0.75, -0.5];
        let audio = Audio::new(48_000, frames).unwrap();
        let resident = summarize(&audio, 1).unwrap();
        let peak_only = summarize_peaks(&audio, 1).unwrap();
        let zero = [Peak { min: 0.0, max: 0.0 }; 2];
        assert_eq!(resident.exact_peaks_for_frames(200, 300, 100), Some(zero));
        assert_eq!(resident.exact_peaks_for_frames(200, 301, 100), None);
        assert_eq!(
            resident.exact_peaks_for_frames(300, 301, 1).unwrap()[0].max,
            0.75
        );
        assert_eq!(
            resident.exact_peaks_for_frames(900, usize::MAX, 100),
            Some(zero)
        );
        assert_eq!(resident.exact_peaks_for_frames(1_000, 1_001, 100), None);
        assert_eq!(peak_only.exact_peaks_for_frames(200, 300, 100), None);
    }

    #[test]
    fn bounded_hierarchy_matches_pcm_for_partial_and_whole_bins() {
        let frames: Vec<_> = (0..257)
            .map(|i| [((i * 37) % 97) as f32, -(((i * 29) % 89) as f32)])
            .collect();
        let audio = Audio::new(48_000, frames).unwrap();
        let resident = summarize(&audio, 17).unwrap();
        let peak_only = summarize_peaks(&audio, 17).unwrap();
        for start in 0..257 {
            for end in (start + 1)..=257 {
                assert_eq!(
                    resident.bounded_exact_peaks_for_frames(start, end, 64),
                    resident.exact_peaks_for_frames(start, end, 257),
                    "range {start}..{end}"
                );
            }
        }
        // The first bin contains 16 frames. Aligned whole bins need no PCM
        // boundary reads; a partial range must respect the supplied budget.
        assert!(resident.bounded_exact_peaks_for_frames(0, 16, 0).is_some());
        assert!(resident.bounded_exact_peaks_for_frames(1, 31, 1).is_none());
        assert!(
            peak_only
                .bounded_exact_peaks_for_frames(0, 16, 64)
                .is_none()
        );
        let mut malformed = resident.clone();
        malformed.bins.clear();
        assert!(
            malformed
                .bounded_exact_peaks_for_frames(0, 16, 64)
                .is_none()
        );
    }

    #[test]
    #[ignore = "manual optimized waveform query comparison"]
    fn event_detail_query_profile() {
        use std::{hint::black_box, time::Instant};
        let frames: Vec<_> = (0..4_194_000)
            .map(|i| {
                let v = ((i % 257) as f32 / 128.0) - 1.0;
                [v, -v]
            })
            .collect();
        let audio = Audio::new(48_000, frames).unwrap();
        let waveform = summarize(&audio, 1_024).unwrap();
        let run = |exact: bool| {
            let start = Instant::now();
            for _ in 0..50 {
                for column in 0..2_000 {
                    let left = column * 2_097;
                    let right = left + 2_097;
                    let peaks = if exact {
                        waveform.bounded_exact_peaks_for_frames(left, right, 2_097)
                    } else {
                        waveform.peaks_for_frames(left, right)
                    };
                    black_box(peaks);
                }
            }
            start.elapsed()
        };
        // Warm both paths; each pass queries 4,194,000 frames.
        black_box(run(false));
        black_box(run(true));
        println!(
            "summary={:?} exact={:?} passes=50 frames_per_pass=4194000 columns=2000",
            run(false),
            run(true)
        );
    }
    #[test]
    fn nondivisible_source_keeps_every_transient_and_stereo_extrema() {
        let audio = Audio::new(
            48_000,
            vec![
                [0.5, -0.5],
                [-0.8, 0.2],
                [0.0, 0.9],
                [2.0, -2.0],
                [-0.2, 0.1],
            ],
        )
        .unwrap();
        let waveform = summarize(&audio, 2).unwrap();
        assert_eq!(waveform.source_frames, 5);
        assert_eq!(
            waveform.bins,
            vec![
                [
                    Peak {
                        min: -0.8,
                        max: 0.5
                    },
                    Peak {
                        min: -0.5,
                        max: 0.9
                    }
                ],
                [
                    Peak {
                        min: -0.2,
                        max: 2.0
                    },
                    Peak {
                        min: -2.0,
                        max: 0.1
                    }
                ],
            ]
        );
    }
    #[test]
    fn detailed_browser_summary_keeps_impulses_and_releases_pcm() {
        let mut frames = vec![[0.125, -0.25]; 8195];
        frames[4097] = [-1.0, 0.875];
        frames[8194] = [0.75, -0.9];
        let audio = Audio::new(48_000, frames).unwrap();
        let summary = summarize_peaks(&audio, 4096).unwrap();
        assert_eq!(summary.bins.len(), 4096);
        assert!(
            summary.samples.is_none(),
            "browser cache must not retain decoded PCM"
        );
        assert!(!summary.shares_audio_with(&audio));
        assert_eq!(
            summary.peaks_for_frames(4097, 4098),
            Some([
                Peak {
                    min: -1.0,
                    max: 0.125
                },
                Peak {
                    min: -0.25,
                    max: 0.875
                }
            ])
        );
        assert_eq!(
            summary.peaks_for_frames(8193, 8195),
            Some([
                Peak {
                    min: 0.125,
                    max: 0.75
                },
                Peak {
                    min: -0.9,
                    max: -0.25
                }
            ])
        );
        drop(audio);
        assert_eq!(
            summary.peaks_for_frames(0, 2),
            Some([
                Peak {
                    min: 0.125,
                    max: 0.125
                },
                Peak {
                    min: -0.25,
                    max: -0.25
                }
            ])
        );
        let silence = Audio::new(8000, vec![[0.0; 2]; 3]).unwrap();
        let tiny = summarize_peaks(&silence, 4096).unwrap();
        assert_eq!(tiny.bins.len(), 3);
        assert_eq!(
            tiny.peaks_for_frames(0, 3),
            Some([Peak { min: 0.0, max: 0.0 }; 2])
        );
    }

    #[test]
    fn tiny_sources_and_limits_are_explicit() {
        let audio = Audio::new(48_000, vec![[0.25, -0.25]]).unwrap();
        assert_eq!(summarize(&audio, 1024).unwrap().bins.len(), 1);
        assert!(summarize(&audio, 0).is_err());
        assert!(summarize(&audio, MAX_BINS + 1).is_err());
    }
    #[test]
    fn cached_range_tree_matches_direct_signed_extrema_for_odd_leaf_counts() {
        let bins: Vec<_> = (0..97)
            .map(|i| {
                let x = ((i * 37) % 97) as f32 / 97.0;
                [
                    Peak {
                        min: -x,
                        max: x / 2.0,
                    },
                    Peak {
                        min: -x / 3.0,
                        max: x,
                    },
                ]
            })
            .collect();
        let waveform = Waveform::from_peaks(97, bins.clone()).expect("cache");
        for start in 0..97 {
            for end in start + 1..=97 {
                let mut expected = bins[start];
                for bin in &bins[start + 1..end] {
                    merge(&mut expected, *bin);
                }
                assert_eq!(waveform.peaks_for_frames(start, end), Some(expected));
            }
        }
        assert!(waveform.peaks_for_frames(97, usize::MAX).is_none());
        assert!(waveform.cached_bin_count() <= 2 * 97 + 16);
    }

    #[test]
    fn deep_zoom_reads_real_samples_without_bleeding_neighboring_transients() {
        let mut frames = vec![[0.0; 2]; 257];
        frames[10] = [-1.0, 0.75];
        let audio = Audio::new(48_000, frames).expect("audio");
        let waveform = summarize(&audio, 2).expect("summary");
        assert_eq!(
            waveform.peaks_for_frames(10, 11),
            Some([
                Peak {
                    min: -1.0,
                    max: -1.0
                },
                Peak {
                    min: 0.75,
                    max: 0.75
                }
            ])
        );
        assert_eq!(
            waveform.peaks_for_frames(11, 12),
            Some([Peak { min: 0.0, max: 0.0 }; 2])
        );
        let full = waveform.peaks_for_frames(0, 257).expect("overview");
        assert_eq!(full[0].min, -1.0);
        assert_eq!(full[1].max, 0.75);
    }

    #[test]
    fn peak_fixture_validation_refuses_invalid_numbers_and_extents() {
        assert!(Waveform::from_peaks(0, Vec::new()).is_err());
        assert!(
            Waveform::from_peaks(
                1,
                vec![
                    [Peak {
                        min: f32::NAN,
                        max: 1.0
                    }; 2]
                ]
            )
            .is_err()
        );
        assert!(
            Waveform::from_peaks(
                1,
                vec![
                    [Peak {
                        min: 1.0,
                        max: -1.0
                    }; 2]
                ]
            )
            .is_err()
        );
    }

    #[test]
    fn rms_pyramid_merges_accurately_and_accounts_for_fifty_percent_memory_growth() {
        // Non-power-of-two frame count (1,003) and bin count (19) with asymmetric stereo.
        let mut frames = Vec::with_capacity(1_003);
        for i in 0..1_003 {
            let t = i as f32 * 0.07;
            let left = (t.sin() * 0.8).clamp(-1.0, 1.0);
            let right = if i < 400 { 0.25 } else { -0.6 };
            frames.push([left, right]);
        }
        let audio = Audio::new(48_000, frames.clone()).unwrap();
        let summary = summarize(&audio, 19).unwrap();

        // Direct RMS over full extent vs pyramid merge.
        let direct_rms = |start: usize, end: usize| -> [f32; 2] {
            let mut sq = [0.0_f64; 2];
            for frame in &frames[start..end] {
                sq[0] += f64::from(frame[0]).powi(2);
                sq[1] += f64::from(frame[1]).powi(2);
            }
            let n = (end - start) as f64;
            [(sq[0] / n).sqrt() as f32, (sq[1] / n).sqrt() as f32]
        };

        let full = summary.rms_for_frames(0, 1_003).expect("full rms");
        let expected_full = direct_rms(0, 1_003);
        assert!((full[0] - expected_full[0]).abs() < 1e-4);
        assert!((full[1] - expected_full[1]).abs() < 1e-4);

        // Exact deep-zoom query (<= 64 frames).
        let detail = summary.rms_for_frames(100, 140).expect("detail rms");
        let expected_detail = direct_rms(100, 140);
        assert!((detail[0] - expected_detail[0]).abs() < 1e-5);
        assert!((detail[1] - expected_detail[1]).abs() < 1e-5);

        // Peak-only summary reports None for RMS and 16 bytes/bin; RMS summary reports 24 bytes/bin (+50%).
        let peak_only = Waveform::from_peaks(1_003, summary.bins().to_vec()).unwrap();
        assert_eq!(peak_only.rms_for_frames(0, 1_003), None);
        assert_eq!(
            peak_only.summary_bytes().unwrap(),
            peak_only.cached_bin_count() * 16
        );
        assert_eq!(
            summary.summary_bytes().unwrap(),
            summary.cached_bin_count() * 24
        );
    }

    #[test]
    fn repeated_summary_multi_and_sub_period_match_materialized_peaks_and_rms() {
        let root: Vec<[f32; 2]> = (0..180)
            .map(|i| {
                let t = i as f32 * 0.13;
                [
                    (t.sin() * 0.75).clamp(-1.0, 1.0),
                    (t.cos() * -0.6).clamp(-1.0, 1.0),
                ]
            })
            .collect();
        let audio = Audio::new(48_000, root.clone()).unwrap();
        let repeat = Repeat {
            offset: 13,
            period: 127,
            phase: 59,
        };
        // Exercise multi-period (exact & remainder), sub-period tree, and single-bin paths.
        for (frames, bins) in [(2_540, 5), (2_500, 7), (2_500, 64), (300, 1)] {
            let tiled: Vec<[f32; 2]> = (0..frames)
                .map(|f| root[repeat.offset + (repeat.phase + f) % repeat.period])
                .collect();
            let expected = summarize(&Audio::new(48_000, tiled).unwrap(), bins).unwrap();
            let actual = summarize_repeated(&audio, repeat, frames, bins).unwrap();
            assert_eq!(actual.bins, expected.bins, "frames={frames} bins={bins}");
            let actual_rms = actual.rms_bins.as_ref().unwrap();
            let expected_rms = expected.rms_bins.as_ref().unwrap();
            assert_eq!(actual_rms.len(), expected_rms.len());
            for (idx, (a, e)) in actual_rms.iter().zip(expected_rms).enumerate() {
                assert!(
                    (a[0] - e[0]).abs() < 1e-6 && (a[1] - e[1]).abs() < 1e-6,
                    "rms_bin[{idx}] frames={frames} bins={bins}: {a:?} vs {e:?}"
                );
            }
            // Deep-zoom (<= 64 frames) reads exact retained PCM on both summaries.
            for &(s, e) in &[(0, 31), (100, 150), (frames - 19, frames)] {
                assert_eq!(
                    actual.peaks_for_frames(s, e),
                    expected.peaks_for_frames(s, e),
                    "peaks {s}..{e} frames={frames} bins={bins}"
                );
                let ar = actual.rms_for_frames(s, e).unwrap();
                let er = expected.rms_for_frames(s, e).unwrap();
                assert!(
                    (ar[0] - er[0]).abs() < 1e-5 && (ar[1] - er[1]).abs() < 1e-5,
                    "rms {s}..{e} frames={frames} bins={bins}: {ar:?} vs {er:?}"
                );
            }
            if frames % repeat.period == 0 {
                let ar = actual.rms_for_frames(0, frames).unwrap();
                let er = expected.rms_for_frames(0, frames).unwrap();
                assert!(
                    (ar[0] - er[0]).abs() < 1e-5 && (ar[1] - er[1]).abs() < 1e-5,
                    "full rms frames={frames} bins={bins}: {ar:?} vs {er:?}"
                );
            }
        }
    }
}
