use super::*;

#[inline(never)]
pub(super) fn apply_constant_chunk_gain(
    chunk: &mut [StereoFrame],
    all_finite: bool,
    gain_db: f64,
    cached_gain_db: &mut f64,
    cached_gain_lin: &mut f64,
) {
    let gain = if gain_db == *cached_gain_db {
        *cached_gain_lin
    } else {
        let linear = fast_linear_from_db(gain_db);
        *cached_gain_db = gain_db;
        *cached_gain_lin = linear;
        linear
    };
    if all_finite {
        if gain != 1.0 {
            for frame in chunk.iter_mut() {
                frame[0] = (f64::from(frame[0]) * gain) as f32;
                frame[1] = (f64::from(frame[1]) * gain) as f32;
            }
        }
    } else {
        for frame in chunk.iter_mut() {
            let left = if frame[0].is_finite() {
                f64::from(frame[0])
            } else {
                0.0
            };
            let right = if frame[1].is_finite() {
                f64::from(frame[1])
            } else {
                0.0
            };
            frame[0] = (left * gain) as f32;
            frame[1] = (right * gain) as f32;
        }
    }
}

/// Branchless bit-exact `f64` select so LLVM vectorizes piecewise knee laws
/// into NEON `fcm*` + `bsl` instead of scalarizing across control-flow branches.
#[inline(always)]
pub(super) fn select_f64(cond: bool, if_true: f64, if_false: f64) -> f64 {
    let mask = 0_u64.wrapping_sub(u64::from(cond));
    f64::from_bits((if_true.to_bits() & mask) | (if_false.to_bits() & !mask))
}

#[inline(never)]
pub(super) fn compress_reduction_chunk_all_above(
    env: &[f64],
    out: &mut [f64],
    curve: CompressCurveCoeffs,
) -> (f64, f64) {
    let threshold_db = curve.threshold_db;
    let ratio_slope = curve.ratio_slope;
    let knee_db = curve.knee_db;
    let knee_half = curve.knee_half;
    let inv_two_knee = curve.inv_two_knee;
    let n = env.len().min(out.len());
    let env = &env[..n];
    let out = &mut out[..n];
    let (env_chunks, env_rem) = env.as_chunks::<4>();
    let (out_chunks, out_rem) = out.as_chunks_mut::<4>();
    if knee_db <= 0.0 {
        for (&e4, dst4) in env_chunks.iter().zip(out_chunks.iter_mut()) {
            let db4 = fast_db_from_normal_positive_4(e4);
            for m in 0..4 {
                let over = db4[m] - threshold_db;
                dst4[m] = select_f64(over > 0.0, ratio_slope * over, 0.0);
            }
        }
        for (&e, dst) in env_rem.iter().zip(out_rem.iter_mut()) {
            let over = fast_db_from_normal_positive(e) - threshold_db;
            *dst = select_f64(over > 0.0, ratio_slope * over, 0.0);
        }
    } else {
        let neg_knee_half = -knee_half;
        for (&e4, dst4) in env_chunks.iter().zip(out_chunks.iter_mut()) {
            let db4 = fast_db_from_normal_positive_4(e4);
            for m in 0..4 {
                let over = db4[m] - threshold_db;
                let delta = over + knee_half;
                let knee_red = ratio_slope * (delta * delta) * inv_two_knee;
                let linear_red = ratio_slope * over;
                let selected = select_f64(over >= knee_half, linear_red, knee_red);
                dst4[m] = select_f64(over <= neg_knee_half, 0.0, selected);
            }
        }
        for (&e, dst) in env_rem.iter().zip(out_rem.iter_mut()) {
            let over = fast_db_from_normal_positive(e) - threshold_db;
            let delta = over + knee_half;
            let knee_red = ratio_slope * (delta * delta) * inv_two_knee;
            let linear_red = ratio_slope * over;
            let selected = select_f64(over >= knee_half, linear_red, knee_red);
            *dst = select_f64(over <= neg_knee_half, 0.0, selected);
        }
    }
    let mut min_red = f64::INFINITY;
    let mut max_red = f64::NEG_INFINITY;
    for &red in out.iter() {
        min_red = min_red.min(red);
        max_red = max_red.max(red);
    }
    (min_red, max_red)
}

#[inline(never)]
pub(super) fn compress_reduction_chunk_mixed(
    env: &[f64],
    out: &mut [f64],
    ceiling: f64,
    curve: CompressCurveCoeffs,
) -> (f64, f64) {
    let threshold_db = curve.threshold_db;
    let ratio_slope = curve.ratio_slope;
    let knee_db = curve.knee_db;
    let knee_half = curve.knee_half;
    let inv_two_knee = curve.inv_two_knee;
    let n = env.len().min(out.len());
    let env = &env[..n];
    let out = &mut out[..n];
    let safe_floor = ceiling.max(f64::MIN_POSITIVE);
    let (env_chunks, env_rem) = env.as_chunks::<4>();
    let (out_chunks, out_rem) = out.as_chunks_mut::<4>();
    if knee_db <= 0.0 {
        for (&e4, dst4) in env_chunks.iter().zip(out_chunks.iter_mut()) {
            let clamped = [
                e4[0].max(safe_floor),
                e4[1].max(safe_floor),
                e4[2].max(safe_floor),
                e4[3].max(safe_floor),
            ];
            let db4 = fast_db_from_normal_positive_4(clamped);
            for m in 0..4 {
                let over = db4[m] - threshold_db;
                let active = select_f64(over > 0.0, ratio_slope * over, 0.0);
                dst4[m] = select_f64(e4[m] < ceiling, 0.0, active);
            }
        }
        for (&e, dst) in env_rem.iter().zip(out_rem.iter_mut()) {
            let over = fast_db_from_normal_positive(e.max(safe_floor)) - threshold_db;
            let active = select_f64(over > 0.0, ratio_slope * over, 0.0);
            *dst = select_f64(e < ceiling, 0.0, active);
        }
    } else {
        let neg_knee_half = -knee_half;
        for (&e4, dst4) in env_chunks.iter().zip(out_chunks.iter_mut()) {
            let clamped = [
                e4[0].max(safe_floor),
                e4[1].max(safe_floor),
                e4[2].max(safe_floor),
                e4[3].max(safe_floor),
            ];
            let db4 = fast_db_from_normal_positive_4(clamped);
            for m in 0..4 {
                let over = db4[m] - threshold_db;
                let delta = over + knee_half;
                let knee_red = ratio_slope * (delta * delta) * inv_two_knee;
                let linear_red = ratio_slope * over;
                let selected = select_f64(over >= knee_half, linear_red, knee_red);
                let active = select_f64(over <= neg_knee_half, 0.0, selected);
                dst4[m] = select_f64(e4[m] < ceiling, 0.0, active);
            }
        }
        for (&e, dst) in env_rem.iter().zip(out_rem.iter_mut()) {
            let over = fast_db_from_normal_positive(e.max(safe_floor)) - threshold_db;
            let delta = over + knee_half;
            let knee_red = ratio_slope * (delta * delta) * inv_two_knee;
            let linear_red = ratio_slope * over;
            let selected = select_f64(over >= knee_half, linear_red, knee_red);
            let active = select_f64(over <= neg_knee_half, 0.0, selected);
            *dst = select_f64(e < ceiling, 0.0, active);
        }
    }
    let mut min_red = f64::INFINITY;
    let mut max_red = f64::NEG_INFINITY;
    for &red in out.iter() {
        min_red = min_red.min(red);
        max_red = max_red.max(red);
    }
    (min_red, max_red)
}

#[inline(never)]
pub(super) fn detector_db_chunk_positive(detectors: &[f64], out: &mut [f64]) {
    let n = detectors.len().min(out.len());
    let (det_chunks, det_rem) = detectors[..n].as_chunks::<4>();
    let (out_chunks, out_rem) = out[..n].as_chunks_mut::<4>();
    for (&d4, dst4) in det_chunks.iter().zip(out_chunks.iter_mut()) {
        let db4 = fast_db_from_normal_positive_4(d4);
        for m in 0..4 {
            dst4[m] = db4[m].max(SILENCE_FLOOR_DB);
        }
    }
    for (&det, dst) in det_rem.iter().zip(out_rem.iter_mut()) {
        *dst = fast_db_from_normal_positive(det).max(SILENCE_FLOOR_DB);
    }
}

#[inline(always)]
pub(super) fn convert_db_gains_in_range_in_place(gain_dbs: &mut [f64]) {
    let (chunks, rem) = gain_dbs.as_chunks_mut::<4>();
    for c in chunks {
        *c = fast_linear_from_db_in_range_4(*c);
    }
    for slot in rem {
        *slot = fast_linear_from_db_in_range(*slot);
    }
}

#[inline(never)]
pub(super) fn apply_db_gains_chunk_in_range(chunk: &mut [StereoFrame], gain_dbs: &mut [f64]) {
    convert_db_gains_in_range_in_place(gain_dbs);
    for (frame, &gain) in chunk.iter_mut().zip(gain_dbs.iter()) {
        frame[0] = (f64::from(frame[0]) * gain) as f32;
        frame[1] = (f64::from(frame[1]) * gain) as f32;
    }
}

#[inline(never)]
pub(super) fn apply_chunk_gains(
    chunk: &mut [StereoFrame],
    gain_dbs: &mut [f64],
    all_finite: bool,
    gain_min: f64,
    gain_max: f64,
    cached_gain_db: &mut f64,
    cached_gain_lin: &mut f64,
) {
    if gain_min == gain_max {
        apply_constant_chunk_gain(chunk, all_finite, gain_min, cached_gain_db, cached_gain_lin);
    } else if all_finite
        && gain_min.is_finite()
        && gain_max.is_finite()
        && (-2000.0..=2000.0).contains(&gain_min)
        && (-2000.0..=2000.0).contains(&gain_max)
    {
        let last_db = gain_dbs.last().copied();
        apply_db_gains_chunk_in_range(chunk, gain_dbs);
        if let (Some(db), Some(&lin)) = (last_db, gain_dbs.last()) {
            *cached_gain_db = db;
            *cached_gain_lin = lin;
        }
    } else {
        for (frame, &gdb) in chunk.iter_mut().zip(gain_dbs.iter()) {
            let left = if frame[0].is_finite() {
                f64::from(frame[0])
            } else {
                0.0
            };
            let right = if frame[1].is_finite() {
                f64::from(frame[1])
            } else {
                0.0
            };
            if left.to_bits() == 0 && right.to_bits() == 0 {
                frame[0] = 0.0;
                frame[1] = 0.0;
                continue;
            }
            let gain = if gdb == *cached_gain_db {
                *cached_gain_lin
            } else {
                let linear = fast_linear_from_db(gdb);
                *cached_gain_db = gdb;
                *cached_gain_lin = linear;
                linear
            };
            frame[0] = (left * gain) as f32;
            frame[1] = (right * gain) as f32;
        }
    }
}
