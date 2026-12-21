use super::*;

impl Waveform {
    /// Attach exact detail to a peak-only overview, keeping the shared source virtual.
    pub fn with_reader(mut self, reader: Arc<dyn WaveformReader>) -> Self {
        self.reader = Some(reader);
        self
    }

    pub fn has_reader(&self) -> bool {
        self.reader.is_some()
    }

    fn reader_peaks(&self, start: usize, end: usize) -> Option<[Peak; 2]> {
        let reader = self.reader.as_ref()?;
        let mut peaks = None;
        for i in start..end {
            include(
                &mut peaks,
                reader.frame(i)?.map(|x| Peak { min: x, max: x }),
            );
        }
        peaks
    }

    pub(super) fn pcm_frames(&self, range: Range<usize>) -> usize {
        let Some(map) = &self.sparse else {
            return range.len();
        };
        let mut count = 0;
        map.visit(range, |_, packed| count += packed.len());
        count
    }

    /// Exact resident-PCM extrema for a caller-bounded range. Returns `None`
    /// when PCM is not retained or the range exceeds the caller's work limit.
    pub(super) fn exact_peaks_for_frames(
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
        let start = start.min(self.source_frames);
        let end = end.min(self.source_frames);
        if start >= end || self.bins.is_empty() || self.bins.len() > self.source_frames {
            return None;
        }
        if self.reader.is_some() {
            return (end - start <= max_pcm_frames)
                .then(|| self.reader_peaks(start, end))
                .flatten();
        }
        self.samples.as_ref()?;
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
        let layout = &self.bin_layout;
        if self.bins.len() != layout.bin_count {
            return None;
        }
        let first = layout.bin_at(start);
        let last = layout.bin_at(end - 1);
        if first == last {
            if start == layout.boundary(first) && end == layout.boundary(first + 1) {
                return self.bins.get(first).copied();
            }
            return self.exact_peaks_for_frames(start, end, max_pcm_frames);
        }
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
        if end - start <= 64 && self.reader.is_some() {
            return self.reader_peaks(start, end);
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
        let layout = &self.bin_layout;
        if self.bins.len() != layout.bin_count {
            return None;
        }
        // Only a peak-only preview can have bins in another time
        // domain. Round outwards so a narrow query never drops a transient.
        let grid_frames = layout.boundary(layout.bin_count);
        let (start, end) = if grid_frames == self.source_frames {
            (start, end)
        } else {
            let scale = |frame: usize| frame as u128 * grid_frames as u128;
            let extent = self.source_frames as u128;
            (
                (scale(start) / extent) as usize,
                scale(end).div_ceil(extent) as usize,
            )
        };
        self.cached_peaks_for_bins(layout.bin_at(start), layout.bin_at(end - 1) + 1)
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
        if end - start <= 64
            && let Some(reader) = &self.reader
        {
            let mut sq = [0.0_f64; 2];
            for i in start..end {
                for (sum, x) in sq.iter_mut().zip(reader.frame(i)?) {
                    *sum += f64::from(x).powi(2);
                }
            }
            return Some(sq.map(|x| (x / (end - start) as f64).sqrt() as f32));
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
        let layout = &self.bin_layout;
        if self.bins.len() != layout.bin_count {
            return None;
        }
        let grid_frames = layout.boundary(layout.bin_count);
        let (start, end) = if grid_frames == self.source_frames {
            (start, end)
        } else {
            let scale = |frame: usize| frame as u128 * grid_frames as u128;
            let extent = self.source_frames as u128;
            (
                (scale(start) / extent) as usize,
                scale(end).div_ceil(extent) as usize,
            )
        };
        let ms = self.cached_mean_square_for_bins(
            layout.bin_at(start),
            layout.bin_at(end - 1) + 1,
            layout.width,
            layout.extra,
        )?;
        Some([ms[0].max(0.0).sqrt(), ms[1].max(0.0).sqrt()])
    }

    pub(super) fn exact_rms_range(&self, start: usize, end: usize) -> Option<[f32; 2]> {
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

    #[inline]
    pub(super) fn cached_mean_square_for_bins(
        &self,
        mut left: usize,
        mut right: usize,
        width: usize,
        extra: usize,
    ) -> Option<[f32; 2]> {
        let rms_bins = self.rms_bins.as_deref()?;
        let bin_count = rms_bins.len();
        let level_count = usize::from(self.level_count).min(MAX_PYRAMID_LEVELS);
        let mut level = 0_usize;
        let mut weighted = [0.0_f64; 2];
        let mut total_frames = 0_usize;
        // `bin_count <= MAX_BINS` and `level <= MAX_PYRAMID_LEVELS`, so shifts
        // and `(end_bin - start_bin) * width` stay strictly within `source_frames`.
        let node_frames = |index: usize, level: usize| -> usize {
            let start_bin = (index << level).min(bin_count);
            let end_bin = ((index + 1) << level).min(bin_count);
            let bins = end_bin - start_bin;
            bins * width + (end_bin.min(extra) - start_bin.min(extra))
        };
        while left < right {
            let nodes = if level == 0 {
                rms_bins
            } else {
                let idx = level - 1;
                if idx >= level_count {
                    return None;
                }
                let start = self.level_offsets[idx];
                let end = self.level_offsets[idx + 1];
                self.rms_levels.get(start..end)?
            };
            if left & 1 == 1 {
                let node = *nodes.get(left)?;
                let w = node_frames(left, level);
                weighted[0] += f64::from(node[0]) * w as f64;
                weighted[1] += f64::from(node[1]) * w as f64;
                total_frames += w;
                left += 1;
            }
            if right & 1 == 1 {
                right -= 1;
                let node = *nodes.get(right)?;
                let w = node_frames(right, level);
                weighted[0] += f64::from(node[0]) * w as f64;
                weighted[1] += f64::from(node[1]) * w as f64;
                total_frames += w;
            }
            left >>= 1;
            right >>= 1;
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

    #[inline]
    pub(super) fn cached_peaks_for_bins(
        &self,
        mut left: usize,
        mut right: usize,
    ) -> Option<[Peak; 2]> {
        let level_count = usize::from(self.level_count).min(MAX_PYRAMID_LEVELS);
        let mut level = 0;
        let mut result = None;
        while left < right {
            let nodes = if level == 0 {
                self.bins.as_slice()
            } else {
                let idx = level - 1;
                if idx >= level_count {
                    return None;
                }
                let start = self.level_offsets[idx];
                let end = self.level_offsets[idx + 1];
                self.levels.get(start..end)?
            };
            if left & 1 == 1 {
                include(&mut result, *nodes.get(left)?);
                left += 1;
            }
            if right & 1 == 1 {
                right -= 1;
                include(&mut result, *nodes.get(right)?);
            }
            left >>= 1;
            right >>= 1;
            level += 1;
        }
        result
    }
}
