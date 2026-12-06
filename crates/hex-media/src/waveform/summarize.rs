use super::*;

/// Convert a non-negative `f64` mean-square accumulator to a finite `f32`
/// without overflowing valid finite samples with `|sample| > sqrt(f32::MAX)`
/// to `+inf`, while preserving non-finite values so corrupt PCM still fails.
#[inline]
fn finite_mean_square(mean_sq: f64) -> f32 {
    if mean_sq.is_finite() {
        mean_sq.min(f64::from(f32::MAX)) as f32
    } else {
        mean_sq as f32
    }
}

/// Summary for editor deep zoom: shares resident PCM for exact sub-bin queries.
pub fn summarize(audio: &Audio, requested_bins: usize) -> Result<Waveform, ImportError> {
    summarize_with_cancel(audio, requested_bins, || false)
}

/// Resident summary that checks for cancellation while scanning PCM and retains
/// the original samples for exact editor range queries on success.
pub fn summarize_cancellable(
    audio: &Audio,
    requested_bins: usize,
    cancel: &AtomicBool,
) -> Result<Waveform, ImportError> {
    summarize_with_cancel(audio, requested_bins, || {
        cancel.load(std::sync::atomic::Ordering::Relaxed)
    })
}

/// Retain exact resident PCM while polling the caller's cancellation predicate
/// during the peak and RMS scan.
pub fn summarize_with_cancel(
    audio: &Audio,
    requested_bins: usize,
    mut cancelled: impl FnMut() -> bool,
) -> Result<Waveform, ImportError> {
    let mut waveform = summarize_slice_with_check(audio.frames(), requested_bins, || {
        if cancelled() {
            Err(ImportError::Cancelled)
        } else {
            Ok(())
        }
    })?;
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
        mean_squares.push([
            finite_mean_square(sum_sq[0] / len),
            finite_mean_square(sum_sq[1] / len),
        ]);
        start = end;
    }
    let mut waveform = Waveform::from_peaks_and_mean_squares(frames, bins, mean_squares)?;
    waveform.samples = Some(audio.clone());
    waveform.sparse = Some(map);
    waveform.identical_channels = identical_channels;
    Ok(waveform)
}

pub(super) fn sparse_peaks(audio: &Audio, map: &SparseFrameMap, range: Range<usize>) -> [Peak; 2] {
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
    let root_peaks = root_summary.root_peaks().ok_or(ImportError::LimitExceeded(
        "invalid repeated waveform extent",
    ))?;
    let root_total_sq = sum_sq_tree.total();
    let root_bin_count = root_summary.bins.len();
    let root_width = root_summary.bin_layout.width;
    let use_tree = root_bin_count >= 8;

    let count = requested_bins.min(frames);
    let mut bins = Vec::new();
    bins.try_reserve_exact(count)
        .map_err(|_| ImportError::AllocationFailed)?;
    let mut mean_squares = Vec::new();
    mean_squares
        .try_reserve_exact(count)
        .map_err(|_| ImportError::AllocationFailed)?;
    let root_query = RootQueryCtx {
        root,
        summary: &root_summary,
        sum_sq_tree: &sum_sq_tree,
        use_tree,
        root_width,
    };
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
                let (_, s0) = root_query.query(index, index + first_len, false);
                sum_sq[0] += s0[0];
                sum_sq[1] += s0[1];
                if first_len < rem {
                    let (_, s1) = root_query.query(0, rem - first_len, false);
                    sum_sq[0] += s1[0];
                    sum_sq[1] += s1[1];
                }
            }
            (root_peaks, sum_sq)
        } else {
            let first_len = rem.min(repeat.period - index);
            let (p0, mut sum_sq) = root_query.query(index, index + first_len, true);
            let mut peaks = p0.unwrap_or([Peak { min: 0.0, max: 0.0 }; 2]);
            if first_len < rem {
                let (p1, s1) = root_query.query(0, rem - first_len, true);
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
            finite_mean_square(sum_sq[0] / length as f64),
            finite_mean_square(sum_sq[1] / length as f64),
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

struct RootQueryCtx<'a> {
    root: &'a [[f32; 2]],
    summary: &'a Waveform,
    sum_sq_tree: &'a SumSqTree,
    use_tree: bool,
    root_width: usize,
}

impl RootQueryCtx<'_> {
    fn query(&self, start: usize, end: usize, need_peaks: bool) -> (Option<[Peak; 2]>, [f64; 2]) {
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
                // `identical_channels` is already computed on `root_summary`; skip
                // redundant channel-diff scanning during boundary interval queries.
                let mut diff = 1_u32;
                accumulate_peaks_rms_and_diff(&slice[1..], &mut peaks, &mut sq, &mut diff);
                (Some(peaks), sq)
            } else {
                (None, scan_sum_sq_slice(slice))
            }
        };
        if !self.use_tree || end - start <= 2 * (self.root_width + 1) {
            return scan_direct(&self.root[start..end]);
        }
        let layout = &self.summary.bin_layout;
        let first = layout.bin_at(start);
        let last = layout.bin_at(end - 1);
        let whole_start = if start == layout.boundary(first) {
            start
        } else {
            layout.boundary(first + 1)
        };
        let whole_end = if end == layout.boundary(last + 1) {
            end
        } else {
            layout.boundary(last)
        };
        if whole_start >= whole_end {
            return scan_direct(&self.root[start..end]);
        }
        let first_whole = first + usize::from(start < whole_start);
        let after_whole = last + usize::from(whole_end == end);
        let mut sum_sq = self.sum_sq_tree.query_bins(first_whole, after_whole);
        let mut peaks = if need_peaks {
            self.summary.cached_peaks_for_bins(first_whole, after_whole)
        } else {
            None
        };
        if start < whole_start {
            let (p, s) = scan_direct(&self.root[start..whole_start]);
            if let Some(p) = p {
                include(&mut peaks, p);
            }
            sum_sq[0] += s[0];
            sum_sq[1] += s[1];
        }
        if whole_end < end {
            let (p, s) = scan_direct(&self.root[whole_end..end]);
            if let Some(p) = p {
                include(&mut peaks, p);
            }
            sum_sq[0] += s[0];
            sum_sq[1] += s[1];
        }
        (peaks, sum_sq)
    }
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

/// Incremental peak and RMS waveform summary for bounded recorder and file reads.
pub struct PeakBuilder {
    original: usize,
    playback: usize,
    processed: usize,
    layout: BinLayout,
    bins: Vec<[Peak; 2]>,
    mean_squares: Vec<[f32; 2]>,
    partial: Option<[Peak; 2]>,
    partial_sum_sq: [f64; 2],
    identical: bool,
}

impl PeakBuilder {
    pub fn new(
        original: usize,
        playback: usize,
        requested_bins: usize,
    ) -> Result<Self, ImportError> {
        let count = requested_bins.min(playback).min(original);
        if count == 0 || requested_bins > MAX_BINS {
            return Err(ImportError::LimitExceeded(
                "invalid preview waveform extent",
            ));
        }
        let mut bins = Vec::new();
        bins.try_reserve_exact(count)
            .map_err(|_| ImportError::AllocationFailed)?;
        let mut mean_squares = Vec::new();
        mean_squares
            .try_reserve_exact(count)
            .map_err(|_| ImportError::AllocationFailed)?;
        Ok(Self {
            original,
            playback,
            processed: 0,
            layout: BinLayout::new(original, count),
            bins,
            mean_squares,
            partial: None,
            partial_sum_sq: [0.0; 2],
            identical: true,
        })
    }

    pub fn processed(&self) -> usize {
        self.processed
    }
    pub fn playback_frames(&self) -> usize {
        self.playback
    }
    /// Completed prefix peak bins produced so far, in source order.
    /// Never includes an unfinished partial bin or fabricated trailing peaks.
    pub fn completed_bins(&self) -> &[[Peak; 2]] {
        &self.bins
    }
    /// Total peak bins this builder will contain once every frame is observed.
    pub fn total_bins(&self) -> usize {
        self.layout.bin_count
    }
    /// Whether every observed sample so far had identical left/right channel bits.
    pub fn is_identical_channels(&self) -> bool {
        self.identical
    }

    /// Reject a whole invalid block before updating any partial bin.
    pub fn observe(&mut self, frames: &[[f32; 2]]) -> Result<(), &'static str> {
        if frames.len() > self.original - self.processed {
            return Err("waveform exceeds the selected range");
        }
        if !frames
            .iter()
            .fold(true, |valid, [l, r]| valid & l.is_finite() & r.is_finite())
        {
            return Err("render produced a non-finite sample");
        }
        self.observe_finite(frames);
        Ok(())
    }

    fn observe_finite(&mut self, mut frames: &[[f32; 2]]) {
        if self.identical {
            self.identical = frames
                .iter()
                .fold(0_u32, |diff, [l, r]| diff | (l.to_bits() ^ r.to_bits()))
                == 0;
        }
        if self.layout.bin_count == self.original {
            // Every frame completes a whole bin, even across separate observations.
            for &frame in frames {
                self.bins.push(frame.map(|sample| Peak {
                    min: sample,
                    max: sample,
                }));
                self.mean_squares.push(frame.map(|sample| {
                    let s = f64::from(sample);
                    finite_mean_square(s * s)
                }));
            }
            self.processed += frames.len();
            return;
        }
        while !frames.is_empty() {
            let bin_idx = self.bins.len();
            let bin_start = self.layout.boundary(bin_idx);
            let end = self.layout.boundary(bin_idx + 1);
            let (part, rest) = frames.split_at(frames.len().min(end - self.processed));
            if let Some(peaks) = scan_peaks_slice(part) {
                include(&mut self.partial, peaks);
            }
            let sq = scan_sum_sq_slice(part);
            self.partial_sum_sq[0] += sq[0];
            self.partial_sum_sq[1] += sq[1];
            self.processed += part.len();
            if self.processed == end
                && let Some(completed) = self.partial.take()
            {
                let len = (end - bin_start) as f64;
                self.bins.push(completed);
                self.mean_squares.push([
                    finite_mean_square(self.partial_sum_sq[0] / len),
                    finite_mean_square(self.partial_sum_sq[1] / len),
                ]);
                self.partial_sum_sq = [0.0; 2];
            }
            frames = rest;
        }
    }

    pub fn finish(self) -> Result<Waveform, ImportError> {
        if self.processed != self.original {
            return Err(ImportError::Invalid("incomplete peak summary"));
        }
        let mut waveform = Waveform::from_preview_peaks_and_mean_squares(
            self.original,
            self.playback,
            self.bins,
            self.mean_squares,
        )?;
        waveform.identical_channels = self.identical;
        Ok(waveform)
    }
}

/// Source-rate peaks for a preview spanning the converted playback length.
pub fn summarize_preview(
    audio: &Audio,
    playback_frames: usize,
    requested_bins: usize,
    cancel: &AtomicBool,
) -> Result<Waveform, ImportError> {
    crate::cancelled(cancel)?;
    let mut peaks = PeakBuilder::new(audio.frames().len(), playback_frames, requested_bins)?;
    // Audio already validates finite samples when the PCM owner is created.
    for part in audio.frames().chunks(crate::CANCEL_CHECK_FRAMES) {
        crate::cancelled(cancel)?;
        peaks.observe_finite(part);
    }
    let summary = peaks.finish()?;
    crate::cancelled(cancel)?;
    Ok(summary)
}

fn summarize_slice(frames: &[[f32; 2]], requested_bins: usize) -> Result<Waveform, ImportError> {
    summarize_slice_with_check(frames, requested_bins, || Ok(()))
}

pub(super) fn summarize_slice_with_check(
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
    if frames.is_empty() {
        return Err(ImportError::LimitExceeded("invalid waveform extent"));
    }
    let count = requested_bins.min(frames.len());
    let mut bins = Vec::new();
    bins.try_reserve_exact(count)
        .map_err(|_| ImportError::AllocationFailed)?;
    bins.resize(count, [Peak { min: 0.0, max: 0.0 }; 2]);
    let mut mean_squares = Vec::new();
    mean_squares
        .try_reserve_exact(count)
        .map_err(|_| ImportError::AllocationFailed)?;
    mean_squares.resize(count, [0.0_f32; 2]);
    let mut bin_sum_sq = Vec::new();
    if collect_bin_sum_sq {
        bin_sum_sq
            .try_reserve_exact(count)
            .map_err(|_| ImportError::AllocationFailed)?;
        bin_sum_sq.resize(count, [0.0_f64; 2]);
    }
    // Quotient/remainder avoids multiplication overflow for long resident sources.
    let width = frames.len() / count;
    let extra = frames.len() % count;
    let wide_frames = (width + 1).saturating_mul(extra);
    let mut diff_bits = 0_u32;
    if extra > 0 {
        summarize_uniform_bins(
            &frames[..wide_frames],
            width + 1,
            &mut bins[..extra],
            &mut mean_squares[..extra],
            if collect_bin_sum_sq {
                Some(&mut bin_sum_sq[..extra])
            } else {
                None
            },
            &mut diff_bits,
            &mut check,
        )?;
    }
    if extra < count {
        summarize_uniform_bins(
            &frames[wide_frames..],
            width,
            &mut bins[extra..],
            &mut mean_squares[extra..],
            if collect_bin_sum_sq {
                Some(&mut bin_sum_sq[extra..])
            } else {
                None
            },
            &mut diff_bits,
            &mut check,
        )?;
    }
    let mut waveform = Waveform::from_summarized_bins(frames.len(), bins, mean_squares)?;
    waveform.identical_channels = diff_bits == 0;
    check()?;
    Ok((waveform, bin_sum_sq))
}

fn summarize_uniform_bins(
    slice: &[[f32; 2]],
    bin_len: usize,
    out_bins: &mut [[Peak; 2]],
    out_ms: &mut [[f32; 2]],
    mut out_sum_sq: Option<&mut [[f64; 2]]>,
    diff_bits: &mut u32,
    check: &mut impl FnMut() -> Result<(), ImportError>,
) -> Result<(), ImportError> {
    let len_f64 = bin_len as f64;
    let exact_inv = bin_len.is_power_of_two().then_some(1.0 / len_f64);
    let mut diff = *diff_bits;
    if bin_len <= 16 {
        // Small-bin fast path (e.g. 65,536-bin summaries): avoids per-bin
        // function-call overhead, `CANCEL_CHECK_FRAMES` window setup, and
        // bounds checks while preserving exact sequential f64 summation order.
        for (idx, ((out_bin, out_m), chunk)) in out_bins
            .iter_mut()
            .zip(out_ms.iter_mut())
            .zip(slice.chunks_exact(bin_len))
            .enumerate()
        {
            // A group of 64 small bins contains at most 1,024 frames.
            if idx.is_multiple_of(64) {
                check()?;
            }
            let first = chunk[0];
            if diff == 0 {
                diff |= first[0].to_bits() ^ first[1].to_bits();
            }
            let mut min_lr = first;
            let mut max_lr = first;
            let mut sum_l = f64::from(first[0]) * f64::from(first[0]);
            let mut sum_r = f64::from(first[1]) * f64::from(first[1]);
            let rest = &chunk[1..];
            if !rest.is_empty() {
                if diff == 0 {
                    for &sample in rest {
                        diff |= sample[0].to_bits() ^ sample[1].to_bits();
                    }
                }
                for &sample in rest {
                    min_lr = [min_lr[0].min(sample[0]), min_lr[1].min(sample[1])];
                    max_lr = [max_lr[0].max(sample[0]), max_lr[1].max(sample[1])];
                    let sl = f64::from(sample[0]);
                    let sr = f64::from(sample[1]);
                    sum_l += sl * sl;
                    sum_r += sr * sr;
                }
            }
            *out_bin = [
                Peak {
                    min: min_lr[0],
                    max: max_lr[0],
                },
                Peak {
                    min: min_lr[1],
                    max: max_lr[1],
                },
            ];
            *out_m = if let Some(inv) = exact_inv {
                [
                    finite_mean_square(sum_l * inv),
                    finite_mean_square(sum_r * inv),
                ]
            } else {
                [
                    finite_mean_square(sum_l / len_f64),
                    finite_mean_square(sum_r / len_f64),
                ]
            };
            if let Some(ref mut sq) = out_sum_sq {
                sq[idx] = [sum_l, sum_r];
            }
        }
    } else {
        for (idx, ((out_bin, out_m), chunk)) in out_bins
            .iter_mut()
            .zip(out_ms.iter_mut())
            .zip(slice.chunks_exact(bin_len))
            .enumerate()
        {
            check()?;
            let first = chunk[0];
            if diff == 0 {
                diff |= first[0].to_bits() ^ first[1].to_bits();
            }
            let mut peaks = first.map(|sample| Peak {
                min: sample,
                max: sample,
            });
            let mut sum_sq = [
                f64::from(first[0]) * f64::from(first[0]),
                f64::from(first[1]) * f64::from(first[1]),
            ];
            for window in chunk[1..].chunks(crate::CANCEL_CHECK_FRAMES) {
                check()?;
                accumulate_peaks_rms_and_diff(window, &mut peaks, &mut sum_sq, &mut diff);
            }
            *out_bin = peaks;
            *out_m = if let Some(inv) = exact_inv {
                [
                    finite_mean_square(sum_sq[0] * inv),
                    finite_mean_square(sum_sq[1] * inv),
                ]
            } else {
                [
                    finite_mean_square(sum_sq[0] / len_f64),
                    finite_mean_square(sum_sq[1] / len_f64),
                ]
            };
            if let Some(ref mut sq) = out_sum_sq {
                sq[idx] = sum_sq;
            }
        }
    }
    *diff_bits = diff;
    Ok(())
}
