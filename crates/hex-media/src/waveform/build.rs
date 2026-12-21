use super::*;

impl Waveform {
    /// Immutable extent of the signal represented by this summary.
    pub fn source_frames(&self) -> usize {
        self.source_frames
    }

    /// Borrow the retained resident PCM buffer when this summary represents a
    /// direct contiguous source (not a derived repeat, sparse layout, or
    /// peak-only summary). Callers that need engine-side analysis (such as
    /// transient detection) inspect these frames on their own worker boundary.
    pub fn resident_source_pcm(&self) -> Option<&Audio> {
        self.samples
            .as_ref()
            .filter(|_| self.repeat.is_none() && self.sparse.is_none())
    }

    /// Immutable leaf bins; mutation would invalidate their cached hierarchy.
    pub fn bins(&self) -> &[[Peak; 2]] {
        &self.bins
    }

    /// Borrow a cached resolution whose peaks each cover the same power-of-two
    /// number of base bins. Uneven groups need their own range reduction.
    pub fn evenly_grouped_peaks(&self, count: usize) -> Option<&[[Peak; 2]]> {
        let width = self.bins.len().checked_div(count)?;
        if !width.is_power_of_two() || !self.bins.len().is_multiple_of(count) {
            return None;
        }
        if width == 1 {
            return Some(self.bins());
        }
        let level = width.ilog2() as usize;
        let start = *self.level_offsets.get(level - 1)?;
        let end = *self.level_offsets.get(level)?;
        self.levels.get(start..end)
    }

    /// Immutable per-bin mean-square values when RMS summary data is present.
    pub fn rms_bins(&self) -> Option<&[[f32; 2]]> {
        self.rms_bins.as_deref()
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

    /// Retained PCM allocation identity for control-side O(1) cache indexing.
    /// Callers must keep the owning `Waveform` alive and confirm matches with
    /// `shares_audio_with` or `shares_repeat_with`.
    pub fn retained_pcm_identity(&self) -> Option<usize> {
        self.samples
            .as_ref()
            .map(|samples| Arc::as_ptr(samples.shared_data()) as usize)
    }

    /// Loop geometry when this summary was built via `summarize_repeated`.
    pub fn repeat(&self) -> Option<Repeat> {
        self.repeat
    }

    /// True when this summary wraps a sparse frame map rather than contiguous PCM.
    pub fn is_sparse(&self) -> bool {
        self.sparse.is_some()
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
        Self::build_peaks_unchecked(source_frames, bins)
    }

    /// Keep the original peak-bin geometry when displaying a preview
    /// across a converted playback extent. No source PCM is retained.
    pub fn from_preview_peaks(
        original_frames: usize,
        playback_frames: usize,
        bins: Vec<[Peak; 2]>,
    ) -> Result<Self, ImportError> {
        if bins.len() > playback_frames {
            return Err(ImportError::LimitExceeded(
                "invalid preview waveform extent",
            ));
        }
        let mut waveform = Self::from_peaks(original_frames, bins)?;
        waveform.source_frames = playback_frames;
        Ok(waveform)
    }

    /// Keep the original peak-and-RMS bin geometry when displaying a preview
    /// across a converted playback extent. No source PCM is retained.
    pub fn from_preview_peaks_and_mean_squares(
        original_frames: usize,
        playback_frames: usize,
        bins: Vec<[Peak; 2]>,
        mean_squares: Vec<[f32; 2]>,
    ) -> Result<Self, ImportError> {
        if bins.len() > playback_frames {
            return Err(ImportError::LimitExceeded(
                "invalid preview waveform extent",
            ));
        }
        let mut waveform = Self::from_peaks_and_mean_squares(original_frames, bins, mean_squares)?;
        waveform.source_frames = playback_frames;
        Ok(waveform)
    }

    fn build_peaks_unchecked(
        source_frames: usize,
        bins: Vec<[Peak; 2]>,
    ) -> Result<Self, ImportError> {
        let bin_count = bins.len();
        let (level_offsets, level_count, total_nodes) = compute_level_offsets(bin_count);
        let mut levels = Vec::new();
        levels
            .try_reserve_exact(total_nodes)
            .map_err(|_| ImportError::AllocationFailed)?;
        levels.resize(total_nodes, [Peak { min: 0.0, max: 0.0 }; 2]);
        for level_idx in 0..level_count {
            let start = level_offsets[level_idx];
            let end = level_offsets[level_idx + 1];
            if level_idx == 0 {
                merge_peak_level(&bins, &mut levels[start..end]);
            } else {
                let prev_start = level_offsets[level_idx - 1];
                let (done, rest) = levels.split_at_mut(start);
                merge_peak_level(&done[prev_start..start], &mut rest[..end - start]);
            }
        }
        let bin_layout = BinLayout::new(source_frames, bin_count);
        Ok(Self {
            source_frames,
            bins,
            bin_layout,
            identical_channels: false,
            levels,
            level_offsets,
            level_count: level_count as u8,
            rms_bins: None,
            rms_levels: Vec::new(),
            samples: None,
            sparse: None,
            repeat: None,
            reader: None,
            repeat_root: None,
        })
    }

    /// Build a waveform from newly summarized non-empty bins and mean squares.
    /// Every bin was computed from `>= 1` raw PCM frames so `min <= max` when
    /// finite and any NaN/Inf in any bin propagates monotonically to the single
    /// RMS pyramid root, letting us validate in O(1) on the hot path while
    /// preserving exact error diagnostics on invalid inputs.
    pub(super) fn from_summarized_bins(
        source_frames: usize,
        bins: Vec<[Peak; 2]>,
        mean_squares: Vec<[f32; 2]>,
    ) -> Result<Self, ImportError> {
        if source_frames == 0
            || bins.is_empty()
            || bins.len() > MAX_BINS
            || bins.len() > source_frames
        {
            return Err(ImportError::LimitExceeded("invalid waveform extent"));
        }
        if mean_squares.len() != bins.len() {
            return Err(ImportError::LimitExceeded("invalid waveform rms values"));
        }
        let mut waveform = Self::build_peaks_unchecked(source_frames, bins)?;
        let rms_levels = build_rms_pyramid(
            &mean_squares,
            waveform.bin_layout.width,
            waveform.bin_layout.extra,
            &waveform.level_offsets,
            usize::from(waveform.level_count),
        )?;
        let root_rms = rms_levels
            .last()
            .copied()
            .or_else(|| mean_squares.first().copied())
            .unwrap_or([0.0; 2]);
        if !root_rms[0].is_finite() || !root_rms[1].is_finite() {
            return Err(classify_invalid_summary(&waveform.bins, &mean_squares));
        }
        waveform.rms_bins = Some(mean_squares);
        waveform.rms_levels = rms_levels;
        Ok(waveform)
    }

    /// Construct immutable cached peak and RMS bins without resident PCM.
    pub fn from_peaks_and_mean_squares(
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
        let rms_levels = build_rms_pyramid(
            &mean_squares,
            waveform.bin_layout.width,
            waveform.bin_layout.extra,
            &waveform.level_offsets,
            usize::from(waveform.level_count),
        )?;
        waveform.rms_bins = Some(mean_squares);
        waveform.rms_levels = rms_levels;
        Ok(waveform)
    }

    #[inline]
    pub(super) fn root_peaks(&self) -> Option<[Peak; 2]> {
        self.levels
            .last()
            .copied()
            .or_else(|| self.bins.first().copied())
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
        let count = self.bins.len().saturating_add(self.levels.len());
        count.saturating_add(
            self.repeat_root
                .as_ref()
                .map_or(0, |root| root.cached_bin_count()),
        )
    }

    /// RMS bins retained across all resolutions (0 for peak-only summaries).
    pub fn cached_rms_bin_count(&self) -> usize {
        let base = self.rms_bins.as_ref().map_or(0, Vec::len);
        let count = base.saturating_add(self.rms_levels.len());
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

#[cold]
fn classify_invalid_summary(bins: &[[Peak; 2]], mean_squares: &[[f32; 2]]) -> ImportError {
    if bins
        .iter()
        .flatten()
        .any(|p| !p.min.is_finite() || !p.max.is_finite() || p.min > p.max)
    {
        return ImportError::LimitExceeded("invalid waveform peaks");
    }
    let _ = mean_squares;
    ImportError::LimitExceeded("invalid waveform rms values")
}

fn compute_level_offsets(bin_count: usize) -> ([usize; MAX_PYRAMID_LEVELS + 1], usize, usize) {
    let mut offsets = [0_usize; MAX_PYRAMID_LEVELS + 1];
    let mut level_count = 0_usize;
    let mut len = bin_count;
    let mut total_nodes = 0_usize;
    while len > 1 && level_count < MAX_PYRAMID_LEVELS {
        len = len.div_ceil(2);
        total_nodes += len;
        level_count += 1;
        offsets[level_count] = total_nodes;
    }
    (offsets, level_count, total_nodes)
}

fn merge_peak_level(previous: &[[Peak; 2]], dst: &mut [[Peak; 2]]) {
    let pairs = previous.chunks_exact(2);
    let rem = pairs.remainder();
    for (out, pair) in dst.iter_mut().zip(pairs) {
        let a = pair[0];
        let b = pair[1];
        *out = [
            Peak {
                min: a[0].min.min(b[0].min),
                max: a[0].max.max(b[0].max),
            },
            Peak {
                min: a[1].min.min(b[1].min),
                max: a[1].max.max(b[1].max),
            },
        ];
    }
    if let (Some(&tail), Some(last)) = (rem.first(), dst.last_mut()) {
        *last = tail;
    }
}

fn build_rms_pyramid(
    mean_squares: &[[f32; 2]],
    width: usize,
    extra: usize,
    level_offsets: &[usize; MAX_PYRAMID_LEVELS + 1],
    level_count: usize,
) -> Result<Vec<[f32; 2]>, ImportError> {
    let total_nodes = level_offsets[level_count];
    let mut rms_levels = Vec::new();
    rms_levels
        .try_reserve_exact(total_nodes)
        .map_err(|_| ImportError::AllocationFailed)?;
    rms_levels.resize(total_nodes, [0.0_f32; 2]);
    let bin_count = mean_squares.len();
    for level in 0..level_count {
        let start = level_offsets[level];
        let end = level_offsets[level + 1];
        if level == 0 {
            merge_rms_level(
                mean_squares,
                &mut rms_levels[start..end],
                width,
                extra,
                bin_count,
                level,
            );
        } else {
            let prev_start = level_offsets[level - 1];
            let (done, rest) = rms_levels.split_at_mut(start);
            merge_rms_level(
                &done[prev_start..start],
                &mut rest[..end - start],
                width,
                extra,
                bin_count,
                level,
            );
        }
    }
    Ok(rms_levels)
}

fn merge_rms_level(
    previous: &[[f32; 2]],
    dst: &mut [[f32; 2]],
    width: usize,
    extra: usize,
    bin_count: usize,
    level: usize,
) {
    let span = 1_usize.checked_shl(level as u32).unwrap_or(usize::MAX);
    let pair_count = previous.len() / 2;
    // Pairs strictly before `extra` or strictly at/after `extra` (except the
    // last partial pair when `bin_count` isn't a multiple of `2*span`) have
    // identical left and right child frame weights: writing directly into a
    // pre-sized slice with `0.5 * (a + b)` avoids `grow_one` checks and enables
    // NEON auto-vectorization.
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
                    ((f64::from(a[0]) * w0 as f64 + f64::from(b[0]) * w1 as f64) / total) as f32,
                    ((f64::from(a[1]) * w0 as f64 + f64::from(b[1]) * w1 as f64) / total) as f32,
                ]
            } else {
                [0.0, 0.0]
            }
        }
    };
    let first_equal_end = equal_before.min(equal_after_end);
    for (out, pair) in dst[..first_equal_end]
        .iter_mut()
        .zip(previous[..first_equal_end * 2].chunks_exact(2))
    {
        let a = pair[0];
        let b = pair[1];
        *out = [
            ((f64::from(a[0]) + f64::from(b[0])) * 0.5) as f32,
            ((f64::from(a[1]) + f64::from(b[1])) * 0.5) as f32,
        ];
    }
    let mid_end = equal_after_start.min(equal_after_end).max(first_equal_end);
    for parent_idx in first_equal_end..mid_end {
        dst[parent_idx] = merge_weighted(
            parent_idx,
            previous[parent_idx * 2],
            previous[parent_idx * 2 + 1],
        );
    }
    for (out, pair) in dst[mid_end..equal_after_end]
        .iter_mut()
        .zip(previous[mid_end * 2..equal_after_end * 2].chunks_exact(2))
    {
        let a = pair[0];
        let b = pair[1];
        *out = [
            ((f64::from(a[0]) + f64::from(b[0])) * 0.5) as f32,
            ((f64::from(a[1]) + f64::from(b[1])) * 0.5) as f32,
        ];
    }
    for parent_idx in equal_after_end..pair_count {
        dst[parent_idx] = merge_weighted(
            parent_idx,
            previous[parent_idx * 2],
            previous[parent_idx * 2 + 1],
        );
    }
    if previous.len() % 2 == 1
        && let (Some(&tail), Some(last)) = (previous.last(), dst.last_mut())
    {
        *last = tail;
    }
}
