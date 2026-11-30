use super::*;

#[inline]
pub(super) fn bin_frame_boundary_with(width: usize, extra: usize, bin: usize) -> usize {
    bin * width + bin.min(extra)
}

#[inline]
pub(super) fn node_frame_count_with(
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
pub(super) fn scan_peaks_slice(slice: &[[f32; 2]]) -> Option<[Peak; 2]> {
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
pub(super) fn scan_sum_sq_slice(slice: &[[f32; 2]]) -> [f64; 2] {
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
pub(super) fn accumulate_peaks_rms_and_diff(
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
pub(super) struct SumSqTree {
    leaves: Vec<[f64; 2]>,
    levels: Vec<Vec<[f64; 2]>>,
}

impl SumSqTree {
    pub(super) fn build(leaves: Vec<[f64; 2]>) -> Result<Self, ImportError> {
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

    pub(super) fn total(&self) -> [f64; 2] {
        self.levels
            .last()
            .and_then(|top| top.first().copied())
            .or_else(|| self.leaves.first().copied())
            .unwrap_or([0.0; 2])
    }

    pub(super) fn query_bins(&self, mut left: usize, mut right: usize) -> [f64; 2] {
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

pub(super) fn merge(target: &mut [Peak; 2], other: [Peak; 2]) {
    for (target, other) in target.iter_mut().zip(other) {
        target.min = target.min.min(other.min);
        target.max = target.max.max(other.max);
    }
}
pub(super) fn include(result: &mut Option<[Peak; 2]>, peaks: [Peak; 2]) {
    if let Some(current) = result {
        merge(current, peaks);
    } else {
        *result = Some(peaks);
    }
}
