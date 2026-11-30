use super::*;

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
    pub(super) fn exact_range(&self, start: usize, end: usize) -> Option<[Peak; 2]> {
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

    pub(super) fn from_peaks_and_mean_squares(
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
}
