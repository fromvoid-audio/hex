use super::*;

#[inline(never)]
pub(in crate::compressor) fn process_settled_log_peak_compress(
    frames: &mut [StereoFrame],
    coeffs: SettledLogCoeffs,
    state: &mut SettledPeakState,
    scratch: &mut CompressorBlockScratch,
) {
    let SettledAlphas {
        rms: rms_alpha,
        one_minus_rms,
        attack: attack_alpha,
        one_minus_attack,
        release: release_alpha,
        one_minus_release,
        auto_release: auto_release_alpha,
        one_minus_auto_release,
        gain: gain_alpha,
        one_minus_gain,
    } = coeffs.alphas;
    let CompressCurveCoeffs {
        threshold_db,
        ratio_slope,
        knee_db,
        knee_half,
        inv_two_knee,
    } = coeffs.curve;
    let effective_makeup_db = coeffs.effective_makeup_db;
    let floors = scratch.floors_for(
        rms_alpha,
        attack_alpha,
        release_alpha,
        auto_release_alpha,
        gain_alpha,
    );
    let rms_no_flush_floor = floors.rms;
    let env_no_flush_floor = floors.env;
    let ar_no_flush_floor = floors.ar;
    let rdb_no_flush_floor = floors.rdb;
    let gdb_no_flush_floor = floors.gdb;
    let det_buf = &mut scratch.env_buf;
    let work_buf = &mut scratch.work_buf;
    let block_all_finite = chunk_all_finite(frames);
    let mut e0 = state.energy0;
    let mut e1 = state.energy1;
    let mut env = state.envelope;
    let mut log_env = state.log_envelope_db;
    let mut ar_env = state.auto_release_env_db;
    let mut gdb = state.gain_db;
    let mut rdb = state.reduction_db;
    let mut max_neg_red = state.max_neg_reduction_db;
    let mut max_log_env = state.max_log_envelope_db;
    let mut cached_gain_db = 0.0_f64;
    let mut cached_gain_lin = 1.0_f64;

    for chunk in frames.chunks_mut(CHUNK) {
        let n = chunk.len();
        let all_finite = block_all_finite || chunk_all_finite(chunk);
        let mut chunk_min_det = f64::INFINITY;

        if all_finite
            && e0 >= rms_no_flush_floor
            && e1 >= rms_no_flush_floor
            && env >= env_no_flush_floor
        {
            let db = &mut det_buf[..n];
            let mut i = 0;
            while i < n {
                while i < n {
                    let frame = chunk[i];
                    let left = f64::from(frame[0]);
                    let right = f64::from(frame[1]);
                    e0 = rms_alpha * e0 + one_minus_rms * left * left;
                    e1 = rms_alpha * e1 + one_minus_rms * right * right;
                    let detector = left.abs().max(right.abs());
                    db[i] = detector;
                    chunk_min_det = chunk_min_det.min(detector);
                    if detector > env {
                        env = attack_alpha * env + one_minus_attack * detector;
                        i += 1;
                        break;
                    }
                    env = release_alpha * env + one_minus_release * detector;
                    i += 1;
                }
                while i < n {
                    let frame = chunk[i];
                    let left = f64::from(frame[0]);
                    let right = f64::from(frame[1]);
                    e0 = rms_alpha * e0 + one_minus_rms * left * left;
                    e1 = rms_alpha * e1 + one_minus_rms * right * right;
                    let detector = left.abs().max(right.abs());
                    db[i] = detector;
                    chunk_min_det = chunk_min_det.min(detector);
                    if detector <= env {
                        env = release_alpha * env + one_minus_release * detector;
                        i += 1;
                        break;
                    }
                    env = attack_alpha * env + one_minus_attack * detector;
                    i += 1;
                }
            }
        } else if all_finite {
            for (frame, det_slot) in chunk.iter().zip(det_buf.iter_mut()) {
                let left = f64::from(frame[0]);
                let right = f64::from(frame[1]);
                e0 = hex_dsp::flush_below(
                    rms_alpha * e0 + one_minus_rms * left * left,
                    hex_dsp::POWER_FLOOR,
                );
                e1 = hex_dsp::flush_below(
                    rms_alpha * e1 + one_minus_rms * right * right,
                    hex_dsp::POWER_FLOOR,
                );
                let detector = left.abs().max(right.abs());
                let att = attack_alpha * env + one_minus_attack * detector;
                let rel = release_alpha * env + one_minus_release * detector;
                env = hex_dsp::flush_quiet(if detector > env { att } else { rel });
                *det_slot = detector;
                chunk_min_det = chunk_min_det.min(detector);
            }
        } else {
            for (frame, det_slot) in chunk.iter().zip(det_buf.iter_mut()) {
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
                e0 = hex_dsp::flush_below(
                    rms_alpha * e0 + one_minus_rms * left * left,
                    hex_dsp::POWER_FLOOR,
                );
                e1 = hex_dsp::flush_below(
                    rms_alpha * e1 + one_minus_rms * right * right,
                    hex_dsp::POWER_FLOOR,
                );
                let detector = left.abs().max(right.abs());
                let att = attack_alpha * env + one_minus_attack * detector;
                let rel = release_alpha * env + one_minus_release * detector;
                env = hex_dsp::flush_quiet(if detector > env { att } else { rel });
                *det_slot = detector;
                chunk_min_det = chunk_min_det.min(detector);
            }
        }

        if chunk_min_det >= f64::MIN_POSITIVE {
            detector_db_chunk_positive(&det_buf[..n], &mut work_buf[..n]);
        } else {
            for (&det, dst) in det_buf[..n].iter().zip(work_buf[..n].iter_mut()) {
                *dst = if det == 0.0 {
                    SILENCE_FLOOR_DB
                } else {
                    fast_db_from_linear(det).max(SILENCE_FLOOR_DB)
                };
            }
        }

        let mut gain_min = f64::INFINITY;
        let mut gain_max = f64::NEG_INFINITY;
        let ar_safe = ar_env >= ar_no_flush_floor;
        let rdb_safe = ratio_slope <= 0.0 && rdb <= -rdb_no_flush_floor;
        let gdb_safe = gdb_sterbenz_safe(gdb, gain_alpha, one_minus_gain, effective_makeup_db)
            || (ratio_slope <= 0.0 && effective_makeup_db <= 0.0 && gdb <= -gdb_no_flush_floor);
        if ar_safe && rdb_safe && gdb_safe {
            for slot in &mut work_buf[..n] {
                let detector_db = *slot;
                let log_att = attack_alpha * log_env + one_minus_attack * detector_db;
                let log_rel = release_alpha * log_env + one_minus_release * detector_db;
                log_env = if detector_db > log_env {
                    log_att
                } else {
                    log_rel
                }
                .clamp(SILENCE_FLOOR_DB, 60.0);
                let step_red = compress_reduction_db_precomputed(
                    log_env,
                    threshold_db,
                    ratio_slope,
                    knee_db,
                    knee_half,
                    inv_two_knee,
                );
                ar_env = auto_release_alpha * ar_env + one_minus_auto_release * step_red.abs();
                let target_gain_db = step_red + effective_makeup_db;
                gdb = gain_alpha * gdb + one_minus_gain * target_gain_db;
                rdb = gain_alpha * rdb + one_minus_gain * step_red;
                max_neg_red = max_neg_red.max(-rdb);
                max_log_env = max_log_env.max(log_env);
                *slot = gdb;
                gain_min = gain_min.min(gdb);
                gain_max = gain_max.max(gdb);
            }
        } else {
            for slot in &mut work_buf[..n] {
                let detector_db = *slot;
                let log_att = attack_alpha * log_env + one_minus_attack * detector_db;
                let log_rel = release_alpha * log_env + one_minus_release * detector_db;
                log_env = if detector_db > log_env {
                    log_att
                } else {
                    log_rel
                }
                .clamp(SILENCE_FLOOR_DB, 60.0);
                let step_red = compress_reduction_db_precomputed(
                    log_env,
                    threshold_db,
                    ratio_slope,
                    knee_db,
                    knee_half,
                    inv_two_knee,
                );
                ar_env = hex_dsp::flush_quiet(
                    auto_release_alpha * ar_env + one_minus_auto_release * step_red.abs(),
                );
                let target_gain_db = step_red + effective_makeup_db;
                let next_gain_db = gain_alpha * gdb + one_minus_gain * target_gain_db;
                gdb = if next_gain_db.abs() < f64::MIN_POSITIVE {
                    0.0
                } else {
                    next_gain_db
                };
                rdb = hex_dsp::flush_quiet(gain_alpha * rdb + one_minus_gain * step_red);
                max_neg_red = max_neg_red.max(-rdb);
                max_log_env = max_log_env.max(log_env);
                *slot = gdb;
                gain_min = gain_min.min(gdb);
                gain_max = gain_max.max(gdb);
            }
        }

        apply_chunk_gains(
            chunk,
            &mut work_buf[..n],
            all_finite,
            gain_min,
            gain_max,
            &mut cached_gain_db,
            &mut cached_gain_lin,
        );
    }

    state.energy0 = e0;
    state.energy1 = e1;
    state.envelope = env;
    state.log_envelope_db = log_env;
    state.auto_release_env_db = ar_env;
    state.gain_db = gdb;
    state.reduction_db = rdb;
    state.max_neg_reduction_db = max_neg_red;
    state.max_log_envelope_db = max_log_env;
}
