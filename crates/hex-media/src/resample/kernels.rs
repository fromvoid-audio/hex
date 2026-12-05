//! Scalar and 4-wide polyphase sinc convolution kernels and cursor stepping.
use crate::{
    ImportError,
    resample_kernel::{PHASE_COUNT, V2_PHASE_COUNT},
};

/// Computes the exact 64-bit reciprocal multiplier for `target_rate` in
/// `8_000..=192_000` so `((u128::from(n) * recip) >> 64) as u64 == n / target_rate`
/// for all `n < 2^32`.
#[inline(always)]
pub(super) fn target_rate_recip(target_rate: u64) -> u128 {
    (1_u128 << 64).div_ceil(u128::from(target_rate))
}

#[inline(always)]
pub(super) fn advance_resample_cursor(
    raw_center: &mut u64,
    remainder: &mut u64,
    step_whole: u64,
    step_rem: u64,
    target_rate: u64,
) -> Result<(), ImportError> {
    *raw_center = raw_center
        .checked_add(step_whole)
        .ok_or(ImportError::Invalid("resampling position overflow"))?;
    *remainder += step_rem;
    if *remainder >= target_rate {
        *remainder -= target_rate;
        *raw_center = raw_center
            .checked_add(1)
            .ok_or(ImportError::Invalid("resampling position overflow"))?;
    }
    Ok(())
}

#[inline(always)]
pub(super) fn v1_frame_position(
    raw_center: u64,
    remainder: u64,
    half_target: u64,
    target_recip: u128,
) -> Result<(u64, usize), ImportError> {
    let num = remainder * PHASE_COUNT as u64 + half_target;
    let phase_scaled = ((u128::from(num) * target_recip) >> 64) as u64;
    if phase_scaled >= PHASE_COUNT as u64 {
        Ok((
            raw_center
                .checked_add(1)
                .ok_or(ImportError::Invalid("resampling position overflow"))?,
            0_usize,
        ))
    } else {
        Ok((raw_center, phase_scaled as usize))
    }
}

#[inline(always)]
pub(super) fn v2_frame_position(
    raw_center: u64,
    remainder: u64,
    target_rate: u64,
    target_rate_f64: f64,
    target_recip: u128,
) -> (u64, usize, f64) {
    let scaled = remainder * V2_PHASE_COUNT as u64;
    let phase_index = ((u128::from(scaled) * target_recip) >> 64) as u64;
    let rem = scaled - phase_index * target_rate;
    let fraction = rem as f64 / target_rate_f64;
    (raw_center, phase_index as usize, fraction)
}

#[derive(Clone, Copy)]
pub(super) struct ResampleSourceWindow<'a> {
    pub(super) table: &'a [f64],
    pub(super) source: &'a [[f32; 2]],
    pub(super) source_start: u64,
    pub(super) source_frames: u64,
    pub(super) radius: u64,
    pub(super) interior_end: u64,
    pub(super) taps: usize,
}

#[inline]
pub(super) fn render_v1_frame(
    win: ResampleSourceWindow<'_>,
    center: u64,
    row_start: usize,
) -> Result<[f32; 2], ImportError> {
    let (weights, frames) = if center >= win.radius && center < win.interior_end {
        let source_offset = (center - win.radius - win.source_start) as usize;
        (
            &win.table[row_start..row_start + win.taps],
            &win.source[source_offset..source_offset + win.taps],
        )
    } else {
        let first_source = center.saturating_sub(win.radius);
        let end_source = center
            .saturating_add(win.radius)
            .saturating_add(1)
            .min(win.source_frames);
        let first_weight = (win.radius.saturating_sub(center)) as usize;
        let count = (end_source.saturating_sub(first_source)) as usize;
        let source_offset = (first_source - win.source_start) as usize;
        (
            &win.table[row_start + first_weight..row_start + first_weight + count],
            &win.source[source_offset..source_offset + count],
        )
    };
    // Every halo sample is already verified finite above, and `left`/`right`
    // start at +0.0, so multiplying by a 0.0 weight preserves exact IEEE-754
    // bits without branching.
    let mut left = 0.0_f64;
    let mut right = 0.0_f64;
    for (&weight, frame) in weights.iter().zip(frames) {
        left += f64::from(frame[0]) * weight;
        right += f64::from(frame[1]) * weight;
    }
    Ok([checked_sample(left)?, checked_sample(right)?])
}

#[inline]
pub(super) fn render_v2_frame(
    win: ResampleSourceWindow<'_>,
    center: u64,
    row_start: usize,
    next_start: usize,
    fraction: f64,
) -> Result<[f32; 2], ImportError> {
    let (weights, next, frames) = if center >= win.radius && center < win.interior_end {
        let source_offset = (center - win.radius - win.source_start) as usize;
        (
            &win.table[row_start..row_start + win.taps],
            &win.table[next_start..next_start + win.taps],
            &win.source[source_offset..source_offset + win.taps],
        )
    } else {
        let first_source = center.saturating_sub(win.radius);
        let end_source = center
            .saturating_add(win.radius)
            .saturating_add(1)
            .min(win.source_frames);
        let first_weight = (win.radius.saturating_sub(center)) as usize;
        let count = (end_source.saturating_sub(first_source)) as usize;
        let source_offset = (first_source - win.source_start) as usize;
        (
            &win.table[row_start + first_weight..row_start + first_weight + count],
            &win.table[next_start + first_weight..next_start + first_weight + count],
            &win.source[source_offset..source_offset + count],
        )
    };
    let mut left = 0.0_f64;
    let mut right = 0.0_f64;
    for ((&low, &high), frame) in weights.iter().zip(next).zip(frames) {
        let weight = low + (high - low) * fraction;
        left += f64::from(frame[0]) * weight;
        right += f64::from(frame[1]) * weight;
    }
    Ok([checked_sample(left)?, checked_sample(right)?])
}

/// Evaluates 4 interior v1 output frames in lockstep across `0..taps`,
/// preserving exact left-to-right IEEE-754 accumulation per output channel
/// while keeping multiple independent stereo chains in flight with zero
/// inner-loop bounds checks.
#[inline(always)]
pub(super) fn dot_v1_batch4(
    table: &[f64],
    source: &[[f32; 2]],
    row_starts: [usize; 4],
    source_offsets: [usize; 4],
    taps: usize,
) -> [[f64; 2]; 4] {
    // Fast path for integer downsampling ratios (e.g. 48k -> 16k, 96k -> 48k)
    // where all 4 output frames share a single phase row.
    let r0 = row_starts[0];
    if row_starts[1] == r0 && row_starts[2] == r0 && row_starts[3] == r0 {
        let w = &table[r0..r0 + taps];
        let s0 = &source[source_offsets[0]..source_offsets[0] + taps];
        let s1 = &source[source_offsets[1]..source_offsets[1] + taps];
        let s2 = &source[source_offsets[2]..source_offsets[2] + taps];
        let s3 = &source[source_offsets[3]..source_offsets[3] + taps];
        let mut acc0 = [0.0_f64; 2];
        let mut acc1 = [0.0_f64; 2];
        let mut acc2 = [0.0_f64; 2];
        let mut acc3 = [0.0_f64; 2];
        let w_chunks = w.chunks_exact(2);
        let s0_chunks = s0.chunks_exact(2);
        let s1_chunks = s1.chunks_exact(2);
        let s2_chunks = s2.chunks_exact(2);
        let s3_chunks = s3.chunks_exact(2);
        for ((((wc, c0), c1), c2), c3) in w_chunks
            .zip(s0_chunks)
            .zip(s1_chunks)
            .zip(s2_chunks)
            .zip(s3_chunks)
        {
            let wt_a = wc[0];
            let wt_b = wc[1];
            acc0[0] += f64::from(c0[0][0]) * wt_a;
            acc0[1] += f64::from(c0[0][1]) * wt_a;
            acc1[0] += f64::from(c1[0][0]) * wt_a;
            acc1[1] += f64::from(c1[0][1]) * wt_a;
            acc2[0] += f64::from(c2[0][0]) * wt_a;
            acc2[1] += f64::from(c2[0][1]) * wt_a;
            acc3[0] += f64::from(c3[0][0]) * wt_a;
            acc3[1] += f64::from(c3[0][1]) * wt_a;

            acc0[0] += f64::from(c0[1][0]) * wt_b;
            acc0[1] += f64::from(c0[1][1]) * wt_b;
            acc1[0] += f64::from(c1[1][0]) * wt_b;
            acc1[1] += f64::from(c1[1][1]) * wt_b;
            acc2[0] += f64::from(c2[1][0]) * wt_b;
            acc2[1] += f64::from(c2[1][1]) * wt_b;
            acc3[0] += f64::from(c3[1][0]) * wt_b;
            acc3[1] += f64::from(c3[1][1]) * wt_b;
        }
        if taps % 2 == 1 {
            let t = taps - 1;
            let wt = w[t];
            let f0 = s0[t];
            let f1 = s1[t];
            let f2 = s2[t];
            let f3 = s3[t];
            acc0[0] += f64::from(f0[0]) * wt;
            acc0[1] += f64::from(f0[1]) * wt;
            acc1[0] += f64::from(f1[0]) * wt;
            acc1[1] += f64::from(f1[1]) * wt;
            acc2[0] += f64::from(f2[0]) * wt;
            acc2[1] += f64::from(f2[1]) * wt;
            acc3[0] += f64::from(f3[0]) * wt;
            acc3[1] += f64::from(f3[1]) * wt;
        }
        return [acc0, acc1, acc2, acc3];
    }

    let w0 = &table[row_starts[0]..row_starts[0] + taps];
    let w1 = &table[row_starts[1]..row_starts[1] + taps];
    let w2 = &table[row_starts[2]..row_starts[2] + taps];
    let w3 = &table[row_starts[3]..row_starts[3] + taps];

    let base = source_offsets[0];
    if source_offsets[1] == base + 1
        && source_offsets[2] == base + 2
        && source_offsets[3] == base + 3
    {
        let src = &source[base..base + taps + 3];
        let mut f0 = [f64::from(src[0][0]), f64::from(src[0][1])];
        let mut f1 = [f64::from(src[1][0]), f64::from(src[1][1])];
        let mut f2 = [f64::from(src[2][0]), f64::from(src[2][1])];
        let mut acc0 = [0.0_f64; 2];
        let mut acc1 = [0.0_f64; 2];
        let mut acc2 = [0.0_f64; 2];
        let mut acc3 = [0.0_f64; 2];
        let src_tail = &src[3..taps + 3];
        for ((((sc, c0), c1), c2), c3) in src_tail
            .chunks_exact(2)
            .zip(w0.chunks_exact(2))
            .zip(w1.chunks_exact(2))
            .zip(w2.chunks_exact(2))
            .zip(w3.chunks_exact(2))
        {
            let f3 = [f64::from(sc[0][0]), f64::from(sc[0][1])];
            let f4 = [f64::from(sc[1][0]), f64::from(sc[1][1])];

            acc0[0] += f0[0] * c0[0];
            acc0[1] += f0[1] * c0[0];
            acc1[0] += f1[0] * c1[0];
            acc1[1] += f1[1] * c1[0];
            acc2[0] += f2[0] * c2[0];
            acc2[1] += f2[1] * c2[0];
            acc3[0] += f3[0] * c3[0];
            acc3[1] += f3[1] * c3[0];

            acc0[0] += f1[0] * c0[1];
            acc0[1] += f1[1] * c0[1];
            acc1[0] += f2[0] * c1[1];
            acc1[1] += f2[1] * c1[1];
            acc2[0] += f3[0] * c2[1];
            acc2[1] += f3[1] * c2[1];
            acc3[0] += f4[0] * c3[1];
            acc3[1] += f4[1] * c3[1];

            f0 = f2;
            f1 = f3;
            f2 = f4;
        }
        if taps % 2 == 1 {
            let t = taps - 1;
            let raw3 = src[t + 3];
            let f3 = [f64::from(raw3[0]), f64::from(raw3[1])];
            let wt0 = w0[t];
            let wt1 = w1[t];
            let wt2 = w2[t];
            let wt3 = w3[t];
            acc0[0] += f0[0] * wt0;
            acc0[1] += f0[1] * wt0;
            acc1[0] += f1[0] * wt1;
            acc1[1] += f1[1] * wt1;
            acc2[0] += f2[0] * wt2;
            acc2[1] += f2[1] * wt2;
            acc3[0] += f3[0] * wt3;
            acc3[1] += f3[1] * wt3;
        }
        return [acc0, acc1, acc2, acc3];
    }

    let s0 = &source[source_offsets[0]..source_offsets[0] + taps];
    let s1 = &source[source_offsets[1]..source_offsets[1] + taps];
    let s2 = &source[source_offsets[2]..source_offsets[2] + taps];
    let s3 = &source[source_offsets[3]..source_offsets[3] + taps];

    let mut acc0 = [0.0_f64; 2];
    let mut acc1 = [0.0_f64; 2];
    let mut acc2 = [0.0_f64; 2];
    let mut acc3 = [0.0_f64; 2];
    for (((((((wc0, wc1), wc2), wc3), sc0), sc1), sc2), sc3) in w0
        .chunks_exact(2)
        .zip(w1.chunks_exact(2))
        .zip(w2.chunks_exact(2))
        .zip(w3.chunks_exact(2))
        .zip(s0.chunks_exact(2))
        .zip(s1.chunks_exact(2))
        .zip(s2.chunks_exact(2))
        .zip(s3.chunks_exact(2))
    {
        acc0[0] += f64::from(sc0[0][0]) * wc0[0];
        acc0[1] += f64::from(sc0[0][1]) * wc0[0];
        acc1[0] += f64::from(sc1[0][0]) * wc1[0];
        acc1[1] += f64::from(sc1[0][1]) * wc1[0];
        acc2[0] += f64::from(sc2[0][0]) * wc2[0];
        acc2[1] += f64::from(sc2[0][1]) * wc2[0];
        acc3[0] += f64::from(sc3[0][0]) * wc3[0];
        acc3[1] += f64::from(sc3[0][1]) * wc3[0];

        acc0[0] += f64::from(sc0[1][0]) * wc0[1];
        acc0[1] += f64::from(sc0[1][1]) * wc0[1];
        acc1[0] += f64::from(sc1[1][0]) * wc1[1];
        acc1[1] += f64::from(sc1[1][1]) * wc1[1];
        acc2[0] += f64::from(sc2[1][0]) * wc2[1];
        acc2[1] += f64::from(sc2[1][1]) * wc2[1];
        acc3[0] += f64::from(sc3[1][0]) * wc3[1];
        acc3[1] += f64::from(sc3[1][1]) * wc3[1];
    }
    if taps % 2 == 1 {
        let t = taps - 1;
        let wt0 = w0[t];
        let wt1 = w1[t];
        let wt2 = w2[t];
        let wt3 = w3[t];
        let f0 = s0[t];
        let f1 = s1[t];
        let f2 = s2[t];
        let f3 = s3[t];
        acc0[0] += f64::from(f0[0]) * wt0;
        acc0[1] += f64::from(f0[1]) * wt0;
        acc1[0] += f64::from(f1[0]) * wt1;
        acc1[1] += f64::from(f1[1]) * wt1;
        acc2[0] += f64::from(f2[0]) * wt2;
        acc2[1] += f64::from(f2[1]) * wt2;
        acc3[0] += f64::from(f3[0]) * wt3;
        acc3[1] += f64::from(f3[1]) * wt3;
    }
    [acc0, acc1, acc2, acc3]
}

/// Evaluates 4 interior v2 output frames in lockstep across `0..taps`,
/// interpolating adjacent phase rows per tap in exact left-to-right IEEE-754
/// accumulation order with zero inner-loop bounds checks.
#[inline(always)]
pub(super) fn dot_v2_batch4(
    table: &[f64],
    source: &[[f32; 2]],
    lo_starts: [usize; 4],
    hi_starts: [usize; 4],
    source_offsets: [usize; 4],
    fractions: [f64; 4],
    taps: usize,
) -> [[f64; 2]; 4] {
    let [frac0, frac1, frac2, frac3] = fractions;
    let l0 = lo_starts[0];
    let h0 = hi_starts[0];
    if lo_starts[1] == l0
        && lo_starts[2] == l0
        && lo_starts[3] == l0
        && hi_starts[1] == h0
        && hi_starts[2] == h0
        && hi_starts[3] == h0
        && frac1.to_bits() == frac0.to_bits()
        && frac2.to_bits() == frac0.to_bits()
        && frac3.to_bits() == frac0.to_bits()
    {
        let w_lo = &table[l0..l0 + taps];
        let w_hi = &table[h0..h0 + taps];
        let s0 = &source[source_offsets[0]..source_offsets[0] + taps];
        let s1 = &source[source_offsets[1]..source_offsets[1] + taps];
        let s2 = &source[source_offsets[2]..source_offsets[2] + taps];
        let s3 = &source[source_offsets[3]..source_offsets[3] + taps];
        let mut acc0 = [0.0_f64; 2];
        let mut acc1 = [0.0_f64; 2];
        let mut acc2 = [0.0_f64; 2];
        let mut acc3 = [0.0_f64; 2];
        for (((((lo_c, hi_c), c0), c1), c2), c3) in w_lo
            .chunks_exact(2)
            .zip(w_hi.chunks_exact(2))
            .zip(s0.chunks_exact(2))
            .zip(s1.chunks_exact(2))
            .zip(s2.chunks_exact(2))
            .zip(s3.chunks_exact(2))
        {
            let wt_a = lo_c[0] + (hi_c[0] - lo_c[0]) * frac0;
            let wt_b = lo_c[1] + (hi_c[1] - lo_c[1]) * frac0;

            acc0[0] += f64::from(c0[0][0]) * wt_a;
            acc0[1] += f64::from(c0[0][1]) * wt_a;
            acc1[0] += f64::from(c1[0][0]) * wt_a;
            acc1[1] += f64::from(c1[0][1]) * wt_a;
            acc2[0] += f64::from(c2[0][0]) * wt_a;
            acc2[1] += f64::from(c2[0][1]) * wt_a;
            acc3[0] += f64::from(c3[0][0]) * wt_a;
            acc3[1] += f64::from(c3[0][1]) * wt_a;

            acc0[0] += f64::from(c0[1][0]) * wt_b;
            acc0[1] += f64::from(c0[1][1]) * wt_b;
            acc1[0] += f64::from(c1[1][0]) * wt_b;
            acc1[1] += f64::from(c1[1][1]) * wt_b;
            acc2[0] += f64::from(c2[1][0]) * wt_b;
            acc2[1] += f64::from(c2[1][1]) * wt_b;
            acc3[0] += f64::from(c3[1][0]) * wt_b;
            acc3[1] += f64::from(c3[1][1]) * wt_b;
        }
        if taps % 2 == 1 {
            let t = taps - 1;
            let wt = w_lo[t] + (w_hi[t] - w_lo[t]) * frac0;
            let f0 = s0[t];
            let f1 = s1[t];
            let f2 = s2[t];
            let f3 = s3[t];
            acc0[0] += f64::from(f0[0]) * wt;
            acc0[1] += f64::from(f0[1]) * wt;
            acc1[0] += f64::from(f1[0]) * wt;
            acc1[1] += f64::from(f1[1]) * wt;
            acc2[0] += f64::from(f2[0]) * wt;
            acc2[1] += f64::from(f2[1]) * wt;
            acc3[0] += f64::from(f3[0]) * wt;
            acc3[1] += f64::from(f3[1]) * wt;
        }
        return [acc0, acc1, acc2, acc3];
    }

    let w0_lo = &table[lo_starts[0]..lo_starts[0] + taps];
    let w0_hi = &table[hi_starts[0]..hi_starts[0] + taps];
    let w1_lo = &table[lo_starts[1]..lo_starts[1] + taps];
    let w1_hi = &table[hi_starts[1]..hi_starts[1] + taps];
    let w2_lo = &table[lo_starts[2]..lo_starts[2] + taps];
    let w2_hi = &table[hi_starts[2]..hi_starts[2] + taps];
    let w3_lo = &table[lo_starts[3]..lo_starts[3] + taps];
    let w3_hi = &table[hi_starts[3]..hi_starts[3] + taps];

    let base = source_offsets[0];
    if source_offsets[1] == base + 1
        && source_offsets[2] == base + 2
        && source_offsets[3] == base + 3
    {
        let src = &source[base..base + taps + 3];
        let mut f0 = [f64::from(src[0][0]), f64::from(src[0][1])];
        let mut f1 = [f64::from(src[1][0]), f64::from(src[1][1])];
        let mut f2 = [f64::from(src[2][0]), f64::from(src[2][1])];
        let mut acc0 = [0.0_f64; 2];
        let mut acc1 = [0.0_f64; 2];
        let mut acc2 = [0.0_f64; 2];
        let mut acc3 = [0.0_f64; 2];
        let src_tail = &src[3..taps + 3];
        for ((((((((sc, l0), h0), l1), h1), l2), h2), l3), h3) in src_tail
            .chunks_exact(2)
            .zip(w0_lo.chunks_exact(2))
            .zip(w0_hi.chunks_exact(2))
            .zip(w1_lo.chunks_exact(2))
            .zip(w1_hi.chunks_exact(2))
            .zip(w2_lo.chunks_exact(2))
            .zip(w2_hi.chunks_exact(2))
            .zip(w3_lo.chunks_exact(2))
            .zip(w3_hi.chunks_exact(2))
        {
            let f3 = [f64::from(sc[0][0]), f64::from(sc[0][1])];
            let f4 = [f64::from(sc[1][0]), f64::from(sc[1][1])];

            let wt0_a = l0[0] + (h0[0] - l0[0]) * frac0;
            let wt0_b = l0[1] + (h0[1] - l0[1]) * frac0;
            let wt1_a = l1[0] + (h1[0] - l1[0]) * frac1;
            let wt1_b = l1[1] + (h1[1] - l1[1]) * frac1;
            let wt2_a = l2[0] + (h2[0] - l2[0]) * frac2;
            let wt2_b = l2[1] + (h2[1] - l2[1]) * frac2;
            let wt3_a = l3[0] + (h3[0] - l3[0]) * frac3;
            let wt3_b = l3[1] + (h3[1] - l3[1]) * frac3;

            acc0[0] += f0[0] * wt0_a;
            acc0[1] += f0[1] * wt0_a;
            acc1[0] += f1[0] * wt1_a;
            acc1[1] += f1[1] * wt1_a;
            acc2[0] += f2[0] * wt2_a;
            acc2[1] += f2[1] * wt2_a;
            acc3[0] += f3[0] * wt3_a;
            acc3[1] += f3[1] * wt3_a;

            acc0[0] += f1[0] * wt0_b;
            acc0[1] += f1[1] * wt0_b;
            acc1[0] += f2[0] * wt1_b;
            acc1[1] += f2[1] * wt1_b;
            acc2[0] += f3[0] * wt2_b;
            acc2[1] += f3[1] * wt2_b;
            acc3[0] += f4[0] * wt3_b;
            acc3[1] += f4[1] * wt3_b;

            f0 = f2;
            f1 = f3;
            f2 = f4;
        }
        if taps % 2 == 1 {
            let t = taps - 1;
            let raw3 = src[t + 3];
            let f3 = [f64::from(raw3[0]), f64::from(raw3[1])];
            let wt0 = w0_lo[t] + (w0_hi[t] - w0_lo[t]) * frac0;
            let wt1 = w1_lo[t] + (w1_hi[t] - w1_lo[t]) * frac1;
            let wt2 = w2_lo[t] + (w2_hi[t] - w2_lo[t]) * frac2;
            let wt3 = w3_lo[t] + (w3_hi[t] - w3_lo[t]) * frac3;
            acc0[0] += f0[0] * wt0;
            acc0[1] += f0[1] * wt0;
            acc1[0] += f1[0] * wt1;
            acc1[1] += f1[1] * wt1;
            acc2[0] += f2[0] * wt2;
            acc2[1] += f2[1] * wt2;
            acc3[0] += f3[0] * wt3;
            acc3[1] += f3[1] * wt3;
        }
        return [acc0, acc1, acc2, acc3];
    }

    let s0 = &source[source_offsets[0]..source_offsets[0] + taps];
    let s1 = &source[source_offsets[1]..source_offsets[1] + taps];
    let s2 = &source[source_offsets[2]..source_offsets[2] + taps];
    let s3 = &source[source_offsets[3]..source_offsets[3] + taps];

    let mut acc0 = [0.0_f64; 2];
    let mut acc1 = [0.0_f64; 2];
    let mut acc2 = [0.0_f64; 2];
    let mut acc3 = [0.0_f64; 2];
    for (((((((((((l0, h0), l1), h1), l2), h2), l3), h3), c0), c1), c2), c3) in w0_lo
        .chunks_exact(2)
        .zip(w0_hi.chunks_exact(2))
        .zip(w1_lo.chunks_exact(2))
        .zip(w1_hi.chunks_exact(2))
        .zip(w2_lo.chunks_exact(2))
        .zip(w2_hi.chunks_exact(2))
        .zip(w3_lo.chunks_exact(2))
        .zip(w3_hi.chunks_exact(2))
        .zip(s0.chunks_exact(2))
        .zip(s1.chunks_exact(2))
        .zip(s2.chunks_exact(2))
        .zip(s3.chunks_exact(2))
    {
        let wt0_a = l0[0] + (h0[0] - l0[0]) * frac0;
        let wt0_b = l0[1] + (h0[1] - l0[1]) * frac0;
        let wt1_a = l1[0] + (h1[0] - l1[0]) * frac1;
        let wt1_b = l1[1] + (h1[1] - l1[1]) * frac1;
        let wt2_a = l2[0] + (h2[0] - l2[0]) * frac2;
        let wt2_b = l2[1] + (h2[1] - l2[1]) * frac2;
        let wt3_a = l3[0] + (h3[0] - l3[0]) * frac3;
        let wt3_b = l3[1] + (h3[1] - l3[1]) * frac3;

        acc0[0] += f64::from(c0[0][0]) * wt0_a;
        acc0[1] += f64::from(c0[0][1]) * wt0_a;
        acc1[0] += f64::from(c1[0][0]) * wt1_a;
        acc1[1] += f64::from(c1[0][1]) * wt1_a;
        acc2[0] += f64::from(c2[0][0]) * wt2_a;
        acc2[1] += f64::from(c2[0][1]) * wt2_a;
        acc3[0] += f64::from(c3[0][0]) * wt3_a;
        acc3[1] += f64::from(c3[0][1]) * wt3_a;

        acc0[0] += f64::from(c0[1][0]) * wt0_b;
        acc0[1] += f64::from(c0[1][1]) * wt0_b;
        acc1[0] += f64::from(c1[1][0]) * wt1_b;
        acc1[1] += f64::from(c1[1][1]) * wt1_b;
        acc2[0] += f64::from(c2[1][0]) * wt2_b;
        acc2[1] += f64::from(c2[1][1]) * wt2_b;
        acc3[0] += f64::from(c3[1][0]) * wt3_b;
        acc3[1] += f64::from(c3[1][1]) * wt3_b;
    }
    if taps % 2 == 1 {
        let t = taps - 1;
        let wt0 = w0_lo[t] + (w0_hi[t] - w0_lo[t]) * frac0;
        let wt1 = w1_lo[t] + (w1_hi[t] - w1_lo[t]) * frac1;
        let wt2 = w2_lo[t] + (w2_hi[t] - w2_lo[t]) * frac2;
        let wt3 = w3_lo[t] + (w3_hi[t] - w3_lo[t]) * frac3;
        let f0 = s0[t];
        let f1 = s1[t];
        let f2 = s2[t];
        let f3 = s3[t];
        acc0[0] += f64::from(f0[0]) * wt0;
        acc0[1] += f64::from(f0[1]) * wt0;
        acc1[0] += f64::from(f1[0]) * wt1;
        acc1[1] += f64::from(f1[1]) * wt1;
        acc2[0] += f64::from(f2[0]) * wt2;
        acc2[1] += f64::from(f2[1]) * wt2;
        acc3[0] += f64::from(f3[0]) * wt3;
        acc3[1] += f64::from(f3[1]) * wt3;
    }
    [acc0, acc1, acc2, acc3]
}

#[inline(always)]
pub(super) fn checked_sample(value: f64) -> Result<f32, ImportError> {
    if value.abs() <= f64::from(f32::MAX) {
        Ok(value as f32)
    } else {
        Err(ImportError::Invalid(
            "resampled sample is non-finite or out of range",
        ))
    }
}
