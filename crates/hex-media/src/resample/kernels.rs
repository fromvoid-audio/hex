//! Scalar and 4-wide polyphase sinc convolution kernels and cursor stepping.
use crate::{
    ImportError,
    resample_kernel::{PHASE_COUNT, V2_PHASE_COUNT},
};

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
    target_rate: u64,
) -> Result<(u64, usize), ImportError> {
    let phase_scaled = (remainder * PHASE_COUNT as u64 + half_target) / target_rate;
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
) -> (u64, usize, f64) {
    let scaled = remainder * V2_PHASE_COUNT as u64;
    let phase_index = (scaled / target_rate) as usize;
    let fraction = (scaled % target_rate) as f64 / target_rate_f64;
    (raw_center, phase_index, fraction)
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn render_v1_frame(
    table: &[f64],
    source: &[[f32; 2]],
    source_start: u64,
    source_frames: u64,
    center: u64,
    phase_index: usize,
    radius: u64,
    interior_end: u64,
    taps: usize,
) -> Result<[f32; 2], ImportError> {
    let row_start = phase_index * taps;
    let (weights, frames) = if center >= radius && center < interior_end {
        let source_offset = (center - radius - source_start) as usize;
        (
            &table[row_start..row_start + taps],
            &source[source_offset..source_offset + taps],
        )
    } else {
        let first_source = center.saturating_sub(radius);
        let end_source = center
            .saturating_add(radius)
            .saturating_add(1)
            .min(source_frames);
        let first_weight = (radius.saturating_sub(center)) as usize;
        let count = (end_source.saturating_sub(first_source)) as usize;
        let source_offset = (first_source - source_start) as usize;
        (
            &table[row_start + first_weight..row_start + first_weight + count],
            &source[source_offset..source_offset + count],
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

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn render_v2_frame(
    table: &[f64],
    source: &[[f32; 2]],
    source_start: u64,
    source_frames: u64,
    center: u64,
    phase_index: usize,
    fraction: f64,
    radius: u64,
    interior_end: u64,
    taps: usize,
) -> Result<[f32; 2], ImportError> {
    let row_start = phase_index * taps;
    let next_start = row_start + taps;
    let (weights, next, frames) = if center >= radius && center < interior_end {
        let source_offset = (center - radius - source_start) as usize;
        (
            &table[row_start..row_start + taps],
            &table[next_start..next_start + taps],
            &source[source_offset..source_offset + taps],
        )
    } else {
        let first_source = center.saturating_sub(radius);
        let end_source = center
            .saturating_add(radius)
            .saturating_add(1)
            .min(source_frames);
        let first_weight = (radius.saturating_sub(center)) as usize;
        let count = (end_source.saturating_sub(first_source)) as usize;
        let source_offset = (first_source - source_start) as usize;
        (
            &table[row_start + first_weight..row_start + first_weight + count],
            &table[next_start + first_weight..next_start + first_weight + count],
            &source[source_offset..source_offset + count],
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
/// while keeping multiple independent stereo chains in flight.
#[inline]
pub(super) fn dot_v1_batch4(
    table: &[f64],
    source: &[[f32; 2]],
    row_starts: [usize; 4],
    source_offsets: [usize; 4],
    taps: usize,
) -> [[f64; 2]; 4] {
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
        let pairs = taps / 2;
        for pair in 0..pairs {
            let t0 = pair * 2;
            let t1 = t0 + 1;
            let raw3 = src[t0 + 3];
            let raw4 = src[t0 + 4];
            let f3 = [f64::from(raw3[0]), f64::from(raw3[1])];
            let f4 = [f64::from(raw4[0]), f64::from(raw4[1])];

            let wt0_a = w0[t0];
            let wt1_a = w1[t0];
            let wt2_a = w2[t0];
            let wt3_a = w3[t0];
            acc0[0] += f0[0] * wt0_a;
            acc0[1] += f0[1] * wt0_a;
            acc1[0] += f1[0] * wt1_a;
            acc1[1] += f1[1] * wt1_a;
            acc2[0] += f2[0] * wt2_a;
            acc2[1] += f2[1] * wt2_a;
            acc3[0] += f3[0] * wt3_a;
            acc3[1] += f3[1] * wt3_a;

            let wt0_b = w0[t1];
            let wt1_b = w1[t1];
            let wt2_b = w2[t1];
            let wt3_b = w3[t1];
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
    let pairs = taps / 2;
    for pair in 0..pairs {
        let t0 = pair * 2;
        let t1 = t0 + 1;

        let wt0_a = w0[t0];
        let wt1_a = w1[t0];
        let wt2_a = w2[t0];
        let wt3_a = w3[t0];
        let f0_a = s0[t0];
        let f1_a = s1[t0];
        let f2_a = s2[t0];
        let f3_a = s3[t0];
        acc0[0] += f64::from(f0_a[0]) * wt0_a;
        acc0[1] += f64::from(f0_a[1]) * wt0_a;
        acc1[0] += f64::from(f1_a[0]) * wt1_a;
        acc1[1] += f64::from(f1_a[1]) * wt1_a;
        acc2[0] += f64::from(f2_a[0]) * wt2_a;
        acc2[1] += f64::from(f2_a[1]) * wt2_a;
        acc3[0] += f64::from(f3_a[0]) * wt3_a;
        acc3[1] += f64::from(f3_a[1]) * wt3_a;

        let wt0_b = w0[t1];
        let wt1_b = w1[t1];
        let wt2_b = w2[t1];
        let wt3_b = w3[t1];
        let f0_b = s0[t1];
        let f1_b = s1[t1];
        let f2_b = s2[t1];
        let f3_b = s3[t1];
        acc0[0] += f64::from(f0_b[0]) * wt0_b;
        acc0[1] += f64::from(f0_b[1]) * wt0_b;
        acc1[0] += f64::from(f1_b[0]) * wt1_b;
        acc1[1] += f64::from(f1_b[1]) * wt1_b;
        acc2[0] += f64::from(f2_b[0]) * wt2_b;
        acc2[1] += f64::from(f2_b[1]) * wt2_b;
        acc3[0] += f64::from(f3_b[0]) * wt3_b;
        acc3[1] += f64::from(f3_b[1]) * wt3_b;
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
/// accumulation order.
#[inline]
pub(super) fn dot_v2_batch4(
    table: &[f64],
    source: &[[f32; 2]],
    row_starts: [usize; 4],
    source_offsets: [usize; 4],
    fractions: [f64; 4],
    taps: usize,
) -> [[f64; 2]; 4] {
    let w0_lo = &table[row_starts[0]..row_starts[0] + taps];
    let w0_hi = &table[row_starts[0] + taps..row_starts[0] + 2 * taps];
    let w1_lo = &table[row_starts[1]..row_starts[1] + taps];
    let w1_hi = &table[row_starts[1] + taps..row_starts[1] + 2 * taps];
    let w2_lo = &table[row_starts[2]..row_starts[2] + taps];
    let w2_hi = &table[row_starts[2] + taps..row_starts[2] + 2 * taps];
    let w3_lo = &table[row_starts[3]..row_starts[3] + taps];
    let w3_hi = &table[row_starts[3] + taps..row_starts[3] + 2 * taps];

    let [frac0, frac1, frac2, frac3] = fractions;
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
        let pairs = taps / 2;
        for pair in 0..pairs {
            let t0 = pair * 2;
            let t1 = t0 + 1;
            let raw3 = src[t0 + 3];
            let raw4 = src[t0 + 4];
            let f3 = [f64::from(raw3[0]), f64::from(raw3[1])];
            let f4 = [f64::from(raw4[0]), f64::from(raw4[1])];

            let wt0_a = w0_lo[t0] + (w0_hi[t0] - w0_lo[t0]) * frac0;
            let wt0_b = w0_lo[t1] + (w0_hi[t1] - w0_lo[t1]) * frac0;
            let wt1_a = w1_lo[t0] + (w1_hi[t0] - w1_lo[t0]) * frac1;
            let wt1_b = w1_lo[t1] + (w1_hi[t1] - w1_lo[t1]) * frac1;
            let wt2_a = w2_lo[t0] + (w2_hi[t0] - w2_lo[t0]) * frac2;
            let wt2_b = w2_lo[t1] + (w2_hi[t1] - w2_lo[t1]) * frac2;
            let wt3_a = w3_lo[t0] + (w3_hi[t0] - w3_lo[t0]) * frac3;
            let wt3_b = w3_lo[t1] + (w3_hi[t1] - w3_lo[t1]) * frac3;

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
    let pairs = taps / 2;
    for pair in 0..pairs {
        let t0 = pair * 2;
        let t1 = t0 + 1;

        let wt0_a = w0_lo[t0] + (w0_hi[t0] - w0_lo[t0]) * frac0;
        let wt0_b = w0_lo[t1] + (w0_hi[t1] - w0_lo[t1]) * frac0;
        let wt1_a = w1_lo[t0] + (w1_hi[t0] - w1_lo[t0]) * frac1;
        let wt1_b = w1_lo[t1] + (w1_hi[t1] - w1_lo[t1]) * frac1;
        let wt2_a = w2_lo[t0] + (w2_hi[t0] - w2_lo[t0]) * frac2;
        let wt2_b = w2_lo[t1] + (w2_hi[t1] - w2_lo[t1]) * frac2;
        let wt3_a = w3_lo[t0] + (w3_hi[t0] - w3_lo[t0]) * frac3;
        let wt3_b = w3_lo[t1] + (w3_hi[t1] - w3_lo[t1]) * frac3;

        let f0_a = s0[t0];
        let f1_a = s1[t0];
        let f2_a = s2[t0];
        let f3_a = s3[t0];
        acc0[0] += f64::from(f0_a[0]) * wt0_a;
        acc0[1] += f64::from(f0_a[1]) * wt0_a;
        acc1[0] += f64::from(f1_a[0]) * wt1_a;
        acc1[1] += f64::from(f1_a[1]) * wt1_a;
        acc2[0] += f64::from(f2_a[0]) * wt2_a;
        acc2[1] += f64::from(f2_a[1]) * wt2_a;
        acc3[0] += f64::from(f3_a[0]) * wt3_a;
        acc3[1] += f64::from(f3_a[1]) * wt3_a;

        let f0_b = s0[t1];
        let f1_b = s1[t1];
        let f2_b = s2[t1];
        let f3_b = s3[t1];
        acc0[0] += f64::from(f0_b[0]) * wt0_b;
        acc0[1] += f64::from(f0_b[1]) * wt0_b;
        acc1[0] += f64::from(f1_b[0]) * wt1_b;
        acc1[1] += f64::from(f1_b[1]) * wt1_b;
        acc2[0] += f64::from(f2_b[0]) * wt2_b;
        acc2[1] += f64::from(f2_b[1]) * wt2_b;
        acc3[0] += f64::from(f3_b[0]) * wt3_b;
        acc3[1] += f64::from(f3_b[1]) * wt3_b;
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

pub(super) fn checked_sample(value: f64) -> Result<f32, ImportError> {
    if !value.is_finite() || value.abs() > f64::from(f32::MAX) {
        return Err(ImportError::Invalid(
            "resampled sample is non-finite or out of range",
        ));
    }
    let sample = value as f32;
    if !sample.is_finite() {
        return Err(ImportError::Invalid(
            "resampled sample is non-finite or out of range",
        ));
    }
    Ok(sample)
}
