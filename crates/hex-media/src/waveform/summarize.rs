use super::*;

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
