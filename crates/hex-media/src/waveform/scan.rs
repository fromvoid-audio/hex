use super::*;

/// Maximum number of parent pyramid levels above `MAX_BINS = 65_536` (`log2(65536) = 16`).
pub(super) const MAX_PYRAMID_LEVELS: usize = 16;

/// Exact unsigned integer divider for an immutable bin width `d >= 1`.
#[derive(Debug, Clone, Copy)]
pub(super) enum FastDiv {
    One,
    #[cfg(target_pointer_width = "64")]
    MulShift {
        magic: u64,
        shift: u32,
    },
    Exact(usize),
}

impl FastDiv {
    pub(super) fn new(divisor: usize, max_dividend: usize) -> Self {
        if divisor <= 1 {
            return Self::One;
        }
        #[cfg(target_pointer_width = "64")]
        if max_dividend < (1_usize << 63) {
            let d = divisor as u64;
            if d.is_power_of_two() {
                let s = d.trailing_zeros();
                return Self::MulShift {
                    magic: 1_u64 << (64 - s),
                    shift: 0,
                };
            }
            let s = d.ilog2();
            // `d > 2^s` and `s <= 62` guarantees `floor(2^(64+s) / d) + 1 < 2^64`
            // and exact quotient for every `n < 2^63`.
            let magic = ((1_u128 << (64 + s)) / u128::from(d) + 1) as u64;
            return Self::MulShift { magic, shift: s };
        }
        #[cfg(not(target_pointer_width = "64"))]
        let _ = max_dividend;
        Self::Exact(divisor)
    }

    #[inline(always)]
    pub(super) fn div(self, n: usize) -> usize {
        match self {
            Self::One => n,
            #[cfg(target_pointer_width = "64")]
            Self::MulShift { magic, shift } => {
                (((u128::from(n as u64) * u128::from(magic)) >> 64) as usize) >> shift
            }
            Self::Exact(d) => n / d,
        }
    }
}

/// Precomputed bin geometry for a [`Waveform`], avoiding runtime divisions on queries.
#[derive(Debug, Clone, Copy)]
pub(super) struct BinLayout {
    pub(super) bin_count: usize,
    pub(super) width: usize,
    pub(super) extra: usize,
    pub(super) wide_frames: usize,
    div_wide: FastDiv,
    div_narrow: FastDiv,
}

impl BinLayout {
    pub(super) fn new(source_frames: usize, bin_count: usize) -> Self {
        let width = source_frames / bin_count;
        let extra = source_frames % bin_count;
        let wide_frames = (width + 1).saturating_mul(extra);
        let div_wide = FastDiv::new(width.saturating_add(1), wide_frames.saturating_sub(1));
        let narrow_max = source_frames.saturating_sub(wide_frames).saturating_sub(1);
        let div_narrow = FastDiv::new(width, narrow_max);
        Self {
            bin_count,
            width,
            extra,
            wide_frames,
            div_wide,
            div_narrow,
        }
    }

    #[inline(always)]
    pub(super) fn bin_at(&self, frame: usize) -> usize {
        if frame < self.wide_frames {
            self.div_wide.div(frame)
        } else {
            self.extra + self.div_narrow.div(frame - self.wide_frames)
        }
    }

    #[inline(always)]
    pub(super) fn boundary(&self, bin: usize) -> usize {
        bin * self.width + bin.min(self.extra)
    }
}

#[inline]
pub(super) fn bin_frame_boundary_with(width: usize, extra: usize, bin: usize) -> usize {
    bin * width + bin.min(extra)
}

#[inline(always)]
fn min4(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]
}

#[inline(always)]
fn max4(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

#[inline(always)]
fn pack_pair(a: [f32; 2], b: [f32; 2]) -> [f32; 4] {
    [a[0], a[1], b[0], b[1]]
}

#[inline]
pub(super) fn scan_peaks_slice(slice: &[[f32; 2]]) -> Option<[Peak; 2]> {
    let (&first, rest) = slice.split_first()?;
    let init = [first[0], first[1], first[0], first[1]];
    let mut min_v0 = init;
    let mut max_v0 = init;
    let mut min_v1 = init;
    let mut max_v1 = init;
    let mut min_v2 = init;
    let mut max_v2 = init;
    let mut min_v3 = init;
    let mut max_v3 = init;

    let chunks8 = rest.chunks_exact(8);
    let rem8 = chunks8.remainder();
    for chunk in chunks8 {
        let v0 = pack_pair(chunk[0], chunk[1]);
        let v1 = pack_pair(chunk[2], chunk[3]);
        let v2 = pack_pair(chunk[4], chunk[5]);
        let v3 = pack_pair(chunk[6], chunk[7]);
        min_v0 = min4(min_v0, v0);
        max_v0 = max4(max_v0, v0);
        min_v1 = min4(min_v1, v1);
        max_v1 = max4(max_v1, v1);
        min_v2 = min4(min_v2, v2);
        max_v2 = max4(max_v2, v2);
        min_v3 = min4(min_v3, v3);
        max_v3 = max4(max_v3, v3);
    }
    let mut min_v = min4(min4(min_v0, min_v1), min4(min_v2, min_v3));
    let mut max_v = max4(max4(max_v0, max_v1), max4(max_v2, max_v3));

    let chunks2 = rem8.chunks_exact(2);
    let rem1 = chunks2.remainder();
    for pair in chunks2 {
        let v = pack_pair(pair[0], pair[1]);
        min_v = min4(min_v, v);
        max_v = max4(max_v, v);
    }

    let mut min_l = min_v[0].min(min_v[2]);
    let mut max_l = max_v[0].max(max_v[2]);
    let mut min_r = min_v[1].min(min_v[3]);
    let mut max_r = max_v[1].max(max_v[3]);
    if let Some(&last) = rem1.first() {
        min_l = min_l.min(last[0]);
        max_l = max_l.max(last[0]);
        min_r = min_r.min(last[1]);
        max_r = max_r.max(last[1]);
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
    // `rem` has at most 3 elements; explicit match prevents LLVM from emitting
    // a large unreachable vectorized epilogue loop.
    match rem {
        [] => {}
        [a] => {
            sum_l += f64::from(a[0]) * f64::from(a[0]);
            sum_r += f64::from(a[1]) * f64::from(a[1]);
        }
        [a, b] => {
            sum_l += f64::from(a[0]) * f64::from(a[0]);
            sum_r += f64::from(a[1]) * f64::from(a[1]);
            sum_l += f64::from(b[0]) * f64::from(b[0]);
            sum_r += f64::from(b[1]) * f64::from(b[1]);
        }
        [a, b, c, ..] => {
            sum_l += f64::from(a[0]) * f64::from(a[0]);
            sum_r += f64::from(a[1]) * f64::from(a[1]);
            sum_l += f64::from(b[0]) * f64::from(b[0]);
            sum_r += f64::from(b[1]) * f64::from(b[1]);
            sum_l += f64::from(c[0]) * f64::from(c[0]);
            sum_r += f64::from(c[1]) * f64::from(c[1]);
        }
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
        if diff == 0 {
            for &sample in window {
                diff |= sample[0].to_bits() ^ sample[1].to_bits();
            }
        }
        for &sample in window {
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
    levels: Vec<[f64; 2]>,
    level_offsets: [usize; MAX_PYRAMID_LEVELS + 1],
    level_count: u8,
}

impl SumSqTree {
    pub(super) fn build(leaves: Vec<[f64; 2]>) -> Result<Self, ImportError> {
        let mut level_offsets = [0_usize; MAX_PYRAMID_LEVELS + 1];
        let mut level_count = 0_usize;
        let mut len = leaves.len();
        let mut total_nodes = 0_usize;
        while len > 1 && level_count < MAX_PYRAMID_LEVELS {
            len = len.div_ceil(2);
            total_nodes += len;
            level_count += 1;
            level_offsets[level_count] = total_nodes;
        }
        let mut levels = Vec::new();
        levels
            .try_reserve_exact(total_nodes)
            .map_err(|_| ImportError::AllocationFailed)?;
        levels.resize(total_nodes, [0.0_f64; 2]);
        for level_idx in 0..level_count {
            let start = level_offsets[level_idx];
            let end = level_offsets[level_idx + 1];
            if level_idx == 0 {
                merge_sum_sq_level(&leaves, &mut levels[start..end]);
            } else {
                let prev_start = level_offsets[level_idx - 1];
                let (done, rest) = levels.split_at_mut(start);
                merge_sum_sq_level(&done[prev_start..start], &mut rest[..end - start]);
            }
        }
        Ok(Self {
            leaves,
            levels,
            level_offsets,
            level_count: level_count as u8,
        })
    }

    pub(super) fn total(&self) -> [f64; 2] {
        self.levels
            .last()
            .copied()
            .or_else(|| self.leaves.first().copied())
            .unwrap_or([0.0; 2])
    }

    #[inline]
    pub(super) fn query_bins(&self, mut left: usize, mut right: usize) -> [f64; 2] {
        let level_count = usize::from(self.level_count).min(MAX_PYRAMID_LEVELS);
        let mut level = 0_usize;
        let mut acc = [0.0_f64; 2];
        while left < right {
            let nodes = if level == 0 {
                self.leaves.as_slice()
            } else {
                let idx = level - 1;
                if idx >= level_count {
                    break;
                }
                let start = self.level_offsets[idx];
                let end = self.level_offsets[idx + 1];
                match self.levels.get(start..end) {
                    Some(slice) => slice,
                    None => break,
                }
            };
            if left & 1 == 1 {
                if let Some(node) = nodes.get(left) {
                    acc[0] += node[0];
                    acc[1] += node[1];
                }
                left += 1;
            }
            if right & 1 == 1 {
                right -= 1;
                if let Some(node) = nodes.get(right) {
                    acc[0] += node[0];
                    acc[1] += node[1];
                }
            }
            left >>= 1;
            right >>= 1;
            level += 1;
        }
        acc
    }
}

fn merge_sum_sq_level(previous: &[[f64; 2]], dst: &mut [[f64; 2]]) {
    let pairs = previous.chunks_exact(2);
    let rem = pairs.remainder();
    for (out, pair) in dst.iter_mut().zip(pairs) {
        *out = [pair[0][0] + pair[1][0], pair[0][1] + pair[1][1]];
    }
    if let (Some(&tail), Some(last)) = (rem.first(), dst.last_mut()) {
        *last = tail;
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
