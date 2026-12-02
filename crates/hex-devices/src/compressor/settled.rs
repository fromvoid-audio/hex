//! Chunked 64-frame NEON-vectorizable settled Linear and Logarithmic Compressor pipelines.
use super::*;

const CHUNK: usize = 64;

#[derive(Clone, Copy)]
struct NoFlushFloors {
    key: [u64; 5],
    rms: f64,
    env: f64,
    ar: f64,
    rdb: f64,
    gdb: f64,
}

impl Default for NoFlushFloors {
    fn default() -> Self {
        Self {
            key: [u64::MAX; 5],
            rms: f64::INFINITY,
            env: f64::INFINITY,
            ar: f64::INFINITY,
            rdb: f64::INFINITY,
            gdb: f64::INFINITY,
        }
    }
}

/// Control-allocated per-instance scratch owned by [`crate::InlineOwnedRuntime`]
/// to reuse Compressor settled chunk buffers and cached no-flush decay floors
/// across audio blocks without per-block stack zeroing or `powi`/`fdiv` work.
pub struct CompressorBlockScratch {
    env_buf: [f64; CHUNK],
    work_buf: [f64; CHUNK],
    floors: NoFlushFloors,
}

impl Default for CompressorBlockScratch {
    fn default() -> Self {
        Self {
            env_buf: [0.0; CHUNK],
            work_buf: [0.0; CHUNK],
            floors: NoFlushFloors::default(),
        }
    }
}

impl CompressorBlockScratch {
    #[inline]
    fn floors_for(
        &mut self,
        rms_alpha: f64,
        attack_alpha: f64,
        release_alpha: f64,
        auto_release_alpha: f64,
        gain_alpha: f64,
    ) -> NoFlushFloors {
        let key = [
            rms_alpha.to_bits(),
            attack_alpha.to_bits(),
            release_alpha.to_bits(),
            auto_release_alpha.to_bits(),
            gain_alpha.to_bits(),
        ];
        if self.floors.key != key {
            self.floors = Self::compute_floors(
                key,
                rms_alpha,
                attack_alpha,
                release_alpha,
                auto_release_alpha,
                gain_alpha,
            );
        }
        self.floors
    }

    #[cold]
    #[inline(never)]
    fn compute_floors(
        key: [u64; 5],
        rms_alpha: f64,
        attack_alpha: f64,
        release_alpha: f64,
        auto_release_alpha: f64,
        gain_alpha: f64,
    ) -> NoFlushFloors {
        let gain_inv_decay = chunk_inv_decay(gain_alpha);
        NoFlushFloors {
            key,
            rms: floor_from_inv_decay(hex_dsp::POWER_FLOOR, chunk_inv_decay(rms_alpha)),
            env: if (0.0..=1.0).contains(&attack_alpha) {
                floor_from_inv_decay(hex_dsp::QUIET_FLOOR, chunk_inv_decay(release_alpha))
            } else {
                f64::INFINITY
            },
            ar: floor_from_inv_decay(hex_dsp::QUIET_FLOOR, chunk_inv_decay(auto_release_alpha)),
            rdb: floor_from_inv_decay(hex_dsp::QUIET_FLOOR, gain_inv_decay),
            gdb: floor_from_inv_decay(1.0e-200, gain_inv_decay),
        }
    }
}

#[inline]
fn chunk_all_finite(chunk: &[StereoFrame]) -> bool {
    const EXP_MASK: u32 = 0x7f80_0000;
    let mut non_finite = 0_u32;
    for &sample in chunk.as_flattened() {
        non_finite |= u32::from((sample.to_bits() & EXP_MASK) == EXP_MASK);
    }
    non_finite == 0
}

#[inline]
fn chunk_inv_decay(alpha: f64) -> f64 {
    if alpha > 0.0 && alpha <= 1.0 {
        let decay = alpha.powi(CHUNK as i32);
        if decay > 1.0e-100 {
            return 1.0 / decay;
        }
    }
    f64::INFINITY
}

#[inline]
fn floor_from_inv_decay(floor: f64, inv_decay: f64) -> f64 {
    if inv_decay.is_finite() {
        (floor * 2.0) * inv_decay
    } else {
        f64::INFINITY
    }
}

/// Exact IEEE-754 Sterbenz non-subnormal bound for `gdb = gain_alpha * gdb +
/// one_minus_gain * (step_red + effective_makeup_db)` over at most `CHUNK` steps:
/// when `|effective_makeup_db| >= 1e-100` (`> 2^-333`) and `one_minus_gain >= 1e-20`
/// (`> 2^-67`), every non-zero `one_minus_gain * target` has magnitude `>= 2^-454`
/// and every non-zero cancellation result has magnitude `>= 2^-508`; even `CHUNK`
/// (`<= 256`) pure decay steps with `gain_alpha >= 0.5` stay `>= 2^-764 >> f64::MIN_POSITIVE`
/// and can never produce `-0.0` when `gdb` starts at `+0.0` or `|gdb| >= 1e-150`.
#[inline]
fn gdb_sterbenz_safe(
    gdb: f64,
    gain_alpha: f64,
    one_minus_gain: f64,
    effective_makeup_db: f64,
) -> bool {
    (0.5..=1.0).contains(&gain_alpha)
        && one_minus_gain >= 1.0e-20
        && effective_makeup_db.abs() >= 1.0e-100
        && (gdb.to_bits() == 0 || gdb.abs() >= 1.0e-150)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn process_settled_linear_peak_compress(
    frames: &mut [StereoFrame],
    rms_alpha: f64,
    one_minus_rms: f64,
    attack_alpha: f64,
    one_minus_attack: f64,
    release_alpha: f64,
    one_minus_release: f64,
    auto_release_alpha: f64,
    one_minus_auto_release: f64,
    gain_alpha: f64,
    one_minus_gain: f64,
    threshold_db: f64,
    ratio_slope: f64,
    knee_db: f64,
    knee_half: f64,
    inv_two_knee: f64,
    effective_makeup_db: f64,
    linear_zero_reduction_ceiling: f64,
    energy0: &mut f64,
    energy1: &mut f64,
    envelope: &mut f64,
    auto_release_env_db: &mut f64,
    gain_db: &mut f64,
    reduction_db: &mut f64,
    max_neg_reduction_db: &mut f64,
    max_envelope: &mut f64,
    scratch: &mut CompressorBlockScratch,
) {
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
    let mut e0 = *energy0;
    let mut e1 = *energy1;
    let mut env = *envelope;
    let mut ar_env = *auto_release_env_db;
    let mut gdb = *gain_db;
    let mut rdb = *reduction_db;
    let mut max_neg_red = *max_neg_reduction_db;
    let mut max_env = *max_envelope;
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
            compress_reduction_chunk_all_above(
                &env_buf[..n],
                &mut work_buf[..n],
                threshold_db,
                ratio_slope,
                knee_db,
                knee_half,
                inv_two_knee,
            )
        } else {
            compress_reduction_chunk_mixed(
                &env_buf[..n],
                &mut work_buf[..n],
                linear_zero_reduction_ceiling,
                threshold_db,
                ratio_slope,
                knee_db,
                knee_half,
                inv_two_knee,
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

    *energy0 = e0;
    *energy1 = e1;
    *envelope = env;
    *auto_release_env_db = ar_env;
    *gain_db = gdb;
    *reduction_db = rdb;
    *max_neg_reduction_db = max_neg_red;
    *max_envelope = max_env;
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn process_settled_log_peak_compress(
    frames: &mut [StereoFrame],
    rms_alpha: f64,
    one_minus_rms: f64,
    attack_alpha: f64,
    one_minus_attack: f64,
    release_alpha: f64,
    one_minus_release: f64,
    auto_release_alpha: f64,
    one_minus_auto_release: f64,
    gain_alpha: f64,
    one_minus_gain: f64,
    threshold_db: f64,
    ratio_slope: f64,
    knee_db: f64,
    knee_half: f64,
    inv_two_knee: f64,
    effective_makeup_db: f64,
    energy0: &mut f64,
    energy1: &mut f64,
    envelope: &mut f64,
    log_envelope_db: &mut f64,
    auto_release_env_db: &mut f64,
    gain_db: &mut f64,
    reduction_db: &mut f64,
    max_neg_reduction_db: &mut f64,
    max_log_envelope_db: &mut f64,
    scratch: &mut CompressorBlockScratch,
) {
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
    let mut e0 = *energy0;
    let mut e1 = *energy1;
    let mut env = *envelope;
    let mut log_env = *log_envelope_db;
    let mut ar_env = *auto_release_env_db;
    let mut gdb = *gain_db;
    let mut rdb = *reduction_db;
    let mut max_neg_red = *max_neg_reduction_db;
    let mut max_log_env = *max_log_envelope_db;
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

    *energy0 = e0;
    *energy1 = e1;
    *envelope = env;
    *log_envelope_db = log_env;
    *auto_release_env_db = ar_env;
    *gain_db = gdb;
    *reduction_db = rdb;
    *max_neg_reduction_db = max_neg_red;
    *max_log_envelope_db = max_log_env;
}

/// Bit-exact chunked NEON-vectorizable Peak Compress pipeline for single-lane
/// varying `THRESHOLD` automation (both Logarithmic and Linear envelopes).
/// Uses the exact `/ (2.0 * knee_db)` knee division of `gain_reduction_db` so
/// every output sample matches per-frame `process_frame_metered` at 0 ULP.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn process_settled_peak_compress_varying_threshold<const IS_LOG: bool>(
    frames: &mut [StereoFrame],
    thresholds: &[f64],
    rms_alpha: f64,
    one_minus_rms: f64,
    attack_alpha: f64,
    one_minus_attack: f64,
    release_alpha: f64,
    one_minus_release: f64,
    auto_release_alpha: f64,
    one_minus_auto_release: f64,
    gain_alpha: f64,
    one_minus_gain: f64,
    ratio_slope: f64,
    knee_db: f64,
    effective_makeup_db: f64,
    energy0: &mut f64,
    energy1: &mut f64,
    envelope: &mut f64,
    log_envelope_db: &mut f64,
    auto_release_env_db: &mut f64,
    gain_db: &mut f64,
    reduction_db: &mut f64,
    max_neg_reduction_db: &mut f64,
    max_envelope: &mut f64,
    max_log_envelope_db: &mut f64,
    scratch: &mut CompressorBlockScratch,
) {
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
    let knee_start = -knee_db * 0.5;
    let knee_end = knee_db * 0.5;
    let two_knee = 2.0 * knee_db;
    let mut e0 = *energy0;
    let mut e1 = *energy1;
    let mut env = *envelope;
    let mut log_env = *log_envelope_db;
    let mut ar_env = *auto_release_env_db;
    let mut gdb = *gain_db;
    let mut rdb = *reduction_db;
    let mut max_neg_red = *max_neg_reduction_db;
    let mut max_env = *max_envelope;
    let mut max_log_env = *max_log_envelope_db;
    let mut cached_gain_db = 0.0_f64;
    let mut cached_gain_lin = 1.0_f64;

    for (chunk_idx, chunk) in frames.chunks_mut(CHUNK).enumerate() {
        let n = chunk.len();
        let thresh_chunk = &thresholds[chunk_idx * CHUNK..chunk_idx * CHUNK + n];
        let all_finite = block_all_finite || chunk_all_finite(chunk);
        let mut chunk_min_val = f64::INFINITY;
        let mut chunk_max_env = f64::NEG_INFINITY;

        // Pass 1: warm RMS energy and peak envelope recurrence.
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
                    if detector > env {
                        env = attack_alpha * env + one_minus_attack * detector;
                        let stored = if IS_LOG { detector } else { env };
                        db[i] = stored;
                        chunk_min_val = chunk_min_val.min(stored);
                        chunk_max_env = chunk_max_env.max(env);
                        i += 1;
                        break;
                    }
                    env = release_alpha * env + one_minus_release * detector;
                    let stored = if IS_LOG { detector } else { env };
                    db[i] = stored;
                    chunk_min_val = chunk_min_val.min(stored);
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
                        let stored = if IS_LOG { detector } else { env };
                        db[i] = stored;
                        chunk_min_val = chunk_min_val.min(stored);
                        chunk_max_env = chunk_max_env.max(env);
                        i += 1;
                        break;
                    }
                    env = attack_alpha * env + one_minus_attack * detector;
                    let stored = if IS_LOG { detector } else { env };
                    db[i] = stored;
                    chunk_min_val = chunk_min_val.min(stored);
                    chunk_max_env = chunk_max_env.max(env);
                    i += 1;
                }
            }
        } else {
            for (frame, slot) in chunk.iter().zip(det_buf.iter_mut()) {
                let left = if all_finite || frame[0].is_finite() {
                    f64::from(frame[0])
                } else {
                    0.0
                };
                let right = if all_finite || frame[1].is_finite() {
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
                let stored = if IS_LOG { detector } else { env };
                *slot = stored;
                chunk_min_val = chunk_min_val.min(stored);
                chunk_max_env = chunk_max_env.max(env);
            }
        }
        max_env = max_env.max(chunk_max_env);

        // Pass 2: 4-wide NEON linear -> dB conversion.
        if IS_LOG {
            if chunk_min_val >= f64::MIN_POSITIVE {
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
        } else if chunk_min_val >= 1.0e-4 {
            let (e_chunks, e_rem) = det_buf[..n].as_chunks::<4>();
            let (w_chunks, w_rem) = work_buf[..n].as_chunks_mut::<4>();
            for (&e4, dst4) in e_chunks.iter().zip(w_chunks.iter_mut()) {
                *dst4 = fast_db_from_normal_positive_4(e4);
            }
            for (&e, dst) in e_rem.iter().zip(w_rem.iter_mut()) {
                *dst = fast_db_from_normal_positive(e);
            }
        } else {
            for (&e, dst) in det_buf[..n].iter().zip(work_buf[..n].iter_mut()) {
                *dst = if e < 1.0e-4 {
                    f64::NEG_INFINITY
                } else {
                    fast_db_from_linear(e)
                };
            }
        }

        // Pass 3: per-sample reduction with varying threshold + smoothers.
        #[inline(always)]
        fn exact_compress_red(
            level_db: f64,
            threshold_db: f64,
            ratio_slope: f64,
            knee_db: f64,
            knee_start: f64,
            knee_end: f64,
            two_knee: f64,
        ) -> f64 {
            let over = level_db - threshold_db;
            if knee_db <= 0.0 {
                if over > 0.0 { ratio_slope * over } else { 0.0 }
            } else if over <= knee_start {
                0.0
            } else if over >= knee_end {
                ratio_slope * over
            } else {
                let delta = over - knee_start;
                ratio_slope * (delta * delta) / two_knee
            }
        }

        let mut gain_min = f64::INFINITY;
        let mut gain_max = f64::NEG_INFINITY;
        let ar_safe = ar_env >= ar_no_flush_floor;
        let rdb_safe = ratio_slope <= 0.0 && rdb <= -rdb_no_flush_floor;
        let gdb_safe = gdb_sterbenz_safe(gdb, gain_alpha, one_minus_gain, effective_makeup_db)
            || (ratio_slope <= 0.0 && effective_makeup_db <= 0.0 && gdb <= -gdb_no_flush_floor);

        if ar_safe && rdb_safe && gdb_safe {
            for (slot, &threshold_db) in work_buf[..n].iter_mut().zip(thresh_chunk.iter()) {
                let level_db = if IS_LOG {
                    let detector_db = *slot;
                    let log_att = attack_alpha * log_env + one_minus_attack * detector_db;
                    let log_rel = release_alpha * log_env + one_minus_release * detector_db;
                    log_env = if detector_db > log_env {
                        log_att
                    } else {
                        log_rel
                    }
                    .clamp(SILENCE_FLOOR_DB, 60.0);
                    max_log_env = max_log_env.max(log_env);
                    log_env
                } else {
                    *slot
                };
                let step_red = if !IS_LOG && !level_db.is_finite() {
                    0.0
                } else {
                    exact_compress_red(
                        level_db,
                        threshold_db,
                        ratio_slope,
                        knee_db,
                        knee_start,
                        knee_end,
                        two_knee,
                    )
                };
                ar_env = auto_release_alpha * ar_env + one_minus_auto_release * step_red.abs();
                let target_gain_db = step_red + effective_makeup_db;
                gdb = gain_alpha * gdb + one_minus_gain * target_gain_db;
                rdb = gain_alpha * rdb + one_minus_gain * step_red;
                max_neg_red = max_neg_red.max(-rdb);
                *slot = gdb;
                gain_min = gain_min.min(gdb);
                gain_max = gain_max.max(gdb);
            }
        } else {
            for (slot, &threshold_db) in work_buf[..n].iter_mut().zip(thresh_chunk.iter()) {
                let level_db = if IS_LOG {
                    let detector_db = *slot;
                    let log_att = attack_alpha * log_env + one_minus_attack * detector_db;
                    let log_rel = release_alpha * log_env + one_minus_release * detector_db;
                    log_env = if detector_db > log_env {
                        log_att
                    } else {
                        log_rel
                    }
                    .clamp(SILENCE_FLOOR_DB, 60.0);
                    max_log_env = max_log_env.max(log_env);
                    log_env
                } else {
                    *slot
                };
                let step_red = if !IS_LOG && !level_db.is_finite() {
                    0.0
                } else {
                    exact_compress_red(
                        level_db,
                        threshold_db,
                        ratio_slope,
                        knee_db,
                        knee_start,
                        knee_end,
                        two_knee,
                    )
                };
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

        // Pass 4: 4-wide NEON dB -> linear gain + stereo scaling.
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

    *energy0 = e0;
    *energy1 = e1;
    *envelope = env;
    *log_envelope_db = log_env;
    *auto_release_env_db = ar_env;
    *gain_db = gdb;
    *reduction_db = rdb;
    *max_neg_reduction_db = max_neg_red;
    *max_envelope = max_env;
    *max_log_envelope_db = max_log_env;
}

#[inline(never)]
fn apply_constant_chunk_gain(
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
fn select_f64(cond: bool, if_true: f64, if_false: f64) -> f64 {
    let mask = 0_u64.wrapping_sub(u64::from(cond));
    f64::from_bits((if_true.to_bits() & mask) | (if_false.to_bits() & !mask))
}

#[inline(never)]
fn compress_reduction_chunk_all_above(
    env: &[f64],
    out: &mut [f64],
    threshold_db: f64,
    ratio_slope: f64,
    knee_db: f64,
    knee_half: f64,
    inv_two_knee: f64,
) -> (f64, f64) {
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

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn compress_reduction_chunk_mixed(
    env: &[f64],
    out: &mut [f64],
    ceiling: f64,
    threshold_db: f64,
    ratio_slope: f64,
    knee_db: f64,
    knee_half: f64,
    inv_two_knee: f64,
) -> (f64, f64) {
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
fn detector_db_chunk_positive(detectors: &[f64], out: &mut [f64]) {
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
fn convert_db_gains_in_range_in_place(gain_dbs: &mut [f64]) {
    let (chunks, rem) = gain_dbs.as_chunks_mut::<4>();
    for c in chunks {
        *c = fast_linear_from_db_in_range_4(*c);
    }
    for slot in rem {
        *slot = fast_linear_from_db_in_range(*slot);
    }
}

#[inline(never)]
fn apply_db_gains_chunk_in_range(chunk: &mut [StereoFrame], gain_dbs: &mut [f64]) {
    convert_db_gains_in_range_in_place(gain_dbs);
    for (frame, &gain) in chunk.iter_mut().zip(gain_dbs.iter()) {
        frame[0] = (f64::from(frame[0]) * gain) as f32;
        frame[1] = (f64::from(frame[1]) * gain) as f32;
    }
}

#[inline(never)]
fn apply_chunk_gains(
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
