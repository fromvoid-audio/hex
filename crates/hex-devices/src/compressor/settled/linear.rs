use super::*;

#[inline(never)]
pub(in crate::compressor) fn process_settled_linear_peak_compress(
    frames: &mut [StereoFrame],
    coeffs: SettledLinearCoeffs,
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
    let curve = coeffs.curve;
    let effective_makeup_db = coeffs.effective_makeup_db;
    let linear_zero_reduction_ceiling = coeffs.linear_zero_reduction_ceiling;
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
    let env_buf = &mut scratch.env_buf;
    let work_buf = &mut scratch.work_buf;
    let block_all_finite = chunk_all_finite(frames);
    let mut e0 = state.energy0;
    let mut e1 = state.energy1;
    let mut env = state.envelope;
    let mut ar_env = state.auto_release_env_db;
    let mut gdb = state.gain_db;
    let mut rdb = state.reduction_db;
    let mut max_neg_red = state.max_neg_reduction_db;
    let mut max_env = state.max_envelope;
    let mut cached_gain_db = 0.0_f64;
    let mut cached_gain_lin = 1.0_f64;

    for chunk in frames.chunks_mut(CHUNK) {
        let n = chunk.len();
        let all_finite = block_all_finite || chunk_all_finite(chunk);
        let mut chunk_min_env = f64::INFINITY;
        let mut chunk_max_env = f64::NEG_INFINITY;

        // Pass 1: warm RMS energy and peak envelope recurrence.
        if all_finite
            && e0 >= rms_no_flush_floor
            && e1 >= rms_no_flush_floor
            && env >= env_no_flush_floor
        {
            let eb = &mut env_buf[..n];
            let mut i = 0;
            while i < n {
                while i < n {
                    let frame = chunk[i];
                    let left = f64::from(frame[0]);
                    let right = f64::from(frame[1]);
                    e0 = rms_alpha * e0 + one_minus_rms * left * left;
                    e1 = rms_alpha * e1 + one_minus_rms * right * right;
                    let detector = left.abs().max(right.abs());
                    if detector > env {
                        env = attack_alpha * env + one_minus_attack * detector;
                        eb[i] = env;
                        chunk_min_env = chunk_min_env.min(env);
                        chunk_max_env = chunk_max_env.max(env);
                        i += 1;
                        break;
                    }
                    env = release_alpha * env + one_minus_release * detector;
                    eb[i] = env;
                    chunk_min_env = chunk_min_env.min(env);
                    chunk_max_env = chunk_max_env.max(env);
                    i += 1;
                }
                while i < n {
                    let frame = chunk[i];
                    let left = f64::from(frame[0]);
                    let right = f64::from(frame[1]);
                    e0 = rms_alpha * e0 + one_minus_rms * left * left;
                    e1 = rms_alpha * e1 + one_minus_rms * right * right;
                    let detector = left.abs().max(right.abs());
                    if detector <= env {
                        env = release_alpha * env + one_minus_release * detector;
                        eb[i] = env;
                        chunk_min_env = chunk_min_env.min(env);
                        chunk_max_env = chunk_max_env.max(env);
                        i += 1;
                        break;
                    }
                    env = attack_alpha * env + one_minus_attack * detector;
                    eb[i] = env;
                    chunk_min_env = chunk_min_env.min(env);
                    chunk_max_env = chunk_max_env.max(env);
                    i += 1;
                }
            }
        } else if all_finite {
            for (frame, env_slot) in chunk.iter().zip(env_buf.iter_mut()) {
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
                *env_slot = env;
                chunk_min_env = chunk_min_env.min(env);
                chunk_max_env = chunk_max_env.max(env);
            }
        } else {
            for (frame, env_slot) in chunk.iter().zip(env_buf.iter_mut()) {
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
                *env_slot = env;
                chunk_min_env = chunk_min_env.min(env);
                chunk_max_env = chunk_max_env.max(env);
            }
        }
        max_env = max_env.max(chunk_max_env);

        // Zero-reduction chunk fast path: no knee crossings (`step_red == 0.0`
        // for all `n` frames). Avoids `work_buf.fill(0.0)` (`bzero`) and the
        // general Pass 3 loop, decaying `ar_env`/`rdb` directly and bypassing
        // per-sample dB->linear conversion whenever `gdb` sits at its fixed point.
        if chunk_max_env < linear_zero_reduction_ceiling {
            let ar_nonzero = ar_env != 0.0;
            let rdb_nonzero = rdb != 0.0;
            if ar_nonzero
                && rdb_nonzero
                && ar_env >= ar_no_flush_floor
                && rdb <= -rdb_no_flush_floor
            {
                ar_env *= auto_release_alpha;
                rdb *= gain_alpha;
                max_neg_red = max_neg_red.max(-rdb);
                for _ in 1..n {
                    ar_env *= auto_release_alpha;
                    rdb *= gain_alpha;
                }
            } else {
                if ar_nonzero {
                    if ar_env >= ar_no_flush_floor {
                        for _ in 0..n {
                            ar_env *= auto_release_alpha;
                        }
                    } else {
                        for _ in 0..n {
                            ar_env = hex_dsp::flush_quiet(auto_release_alpha * ar_env);
                            if ar_env == 0.0 {
                                break;
                            }
                        }
                    }
                }
                if rdb_nonzero {
                    if rdb <= -rdb_no_flush_floor {
                        rdb *= gain_alpha;
                        max_neg_red = max_neg_red.max(-rdb);
                        for _ in 1..n {
                            rdb *= gain_alpha;
                        }
                    } else {
                        for _ in 0..n {
                            rdb = hex_dsp::flush_quiet(gain_alpha * rdb);
                            max_neg_red = max_neg_red.max(-rdb);
                            if rdb == 0.0 {
                                break;
                            }
                        }
                    }
                } else {
                    max_neg_red = max_neg_red.max(0.0);
                }
            }

            let makeup_term = one_minus_gain * effective_makeup_db;
            if hex_dsp::flush_subnormal(gain_alpha * gdb + makeup_term) == gdb {
                apply_constant_chunk_gain(
                    chunk,
                    all_finite,
                    gdb,
                    &mut cached_gain_db,
                    &mut cached_gain_lin,
                );
                continue;
            }

            let mut gain_min = f64::INFINITY;
            let mut gain_max = f64::NEG_INFINITY;
            let gdb_safe = gdb_sterbenz_safe(gdb, gain_alpha, one_minus_gain, effective_makeup_db)
                || (gdb >= gdb_no_flush_floor && effective_makeup_db >= 0.0)
                || (gdb <= -gdb_no_flush_floor && effective_makeup_db <= 0.0);
            if gdb_safe {
                for slot in &mut work_buf[..n] {
                    gdb = gain_alpha * gdb + makeup_term;
                    *slot = gdb;
                    gain_min = gain_min.min(gdb);
                    gain_max = gain_max.max(gdb);
                }
            } else {
                for slot in &mut work_buf[..n] {
                    let next_gain_db = gain_alpha * gdb + makeup_term;
                    gdb = if next_gain_db.abs() < f64::MIN_POSITIVE {
                        0.0
                    } else {
                        next_gain_db
                    };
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
            continue;
        }

        // Pass 2: purely parallel dB conversion + knee law.
        let (min_red, max_red) = if chunk_min_env >= linear_zero_reduction_ceiling {
            compress_reduction_chunk_all_above(&env_buf[..n], &mut work_buf[..n], curve)
        } else {
            compress_reduction_chunk_mixed(
                &env_buf[..n],
                &mut work_buf[..n],
                linear_zero_reduction_ceiling,
                curve,
            )
        };

        // Pass 3: tight 3-smoother recurrence.
        let mut gain_min = f64::INFINITY;
        let mut gain_max = f64::NEG_INFINITY;
        let ar_safe = ar_env >= ar_no_flush_floor
            || (ar_env >= 0.0
                && auto_release_alpha >= 0.0
                && one_minus_auto_release >= 0.0
                && max_red < 0.0
                && (-max_red) * one_minus_auto_release >= hex_dsp::QUIET_FLOOR);
        let rdb_safe = (rdb <= -rdb_no_flush_floor && max_red <= 0.0)
            || (rdb >= rdb_no_flush_floor && min_red >= 0.0)
            || (rdb <= 0.0
                && gain_alpha >= 0.0
                && one_minus_gain >= 0.0
                && max_red * one_minus_gain <= -hex_dsp::QUIET_FLOOR);
        let gdb_safe = gdb_sterbenz_safe(gdb, gain_alpha, one_minus_gain, effective_makeup_db)
            || (gdb >= gdb_no_flush_floor && min_red + effective_makeup_db >= 0.0)
            || (gdb <= -gdb_no_flush_floor && max_red + effective_makeup_db <= 0.0);
        if ar_safe && rdb_safe && gdb_safe {
            let mut gr = [gdb, rdb];
            for slot in &mut work_buf[..n] {
                let step_red = *slot;
                ar_env = auto_release_alpha * ar_env + one_minus_auto_release * step_red.abs();
                let targets = [step_red + effective_makeup_db, step_red];
                gr = [
                    gain_alpha * gr[0] + one_minus_gain * targets[0],
                    gain_alpha * gr[1] + one_minus_gain * targets[1],
                ];
                max_neg_red = max_neg_red.max(-gr[1]);
                *slot = gr[0];
                gain_min = gain_min.min(gr[0]);
                gain_max = gain_max.max(gr[0]);
            }
            gdb = gr[0];
            rdb = gr[1];
        } else {
            for slot in &mut work_buf[..n] {
                let step_red = *slot;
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
                *slot = gdb;
                gain_min = gain_min.min(gdb);
                gain_max = gain_max.max(gdb);
            }
        }

        // Pass 4: purely parallel dB -> linear gain + stereo scaling.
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
    state.auto_release_env_db = ar_env;
    state.gain_db = gdb;
    state.reduction_db = rdb;
    state.max_neg_reduction_db = max_neg_red;
    state.max_envelope = max_env;
}
