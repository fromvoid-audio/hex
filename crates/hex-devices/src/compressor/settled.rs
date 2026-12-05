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

#[derive(Clone, Copy)]
pub(in crate::compressor) struct SettledAlphas {
    pub(in crate::compressor) rms: f64,
    pub(in crate::compressor) one_minus_rms: f64,
    pub(in crate::compressor) attack: f64,
    pub(in crate::compressor) one_minus_attack: f64,
    pub(in crate::compressor) release: f64,
    pub(in crate::compressor) one_minus_release: f64,
    pub(in crate::compressor) auto_release: f64,
    pub(in crate::compressor) one_minus_auto_release: f64,
    pub(in crate::compressor) gain: f64,
    pub(in crate::compressor) one_minus_gain: f64,
}

#[derive(Clone, Copy)]
pub(in crate::compressor) struct CompressCurveCoeffs {
    pub(in crate::compressor) threshold_db: f64,
    pub(in crate::compressor) ratio_slope: f64,
    pub(in crate::compressor) knee_db: f64,
    pub(in crate::compressor) knee_half: f64,
    pub(in crate::compressor) inv_two_knee: f64,
}

#[derive(Clone, Copy)]
pub(in crate::compressor) struct SettledLinearCoeffs {
    pub(in crate::compressor) alphas: SettledAlphas,
    pub(in crate::compressor) curve: CompressCurveCoeffs,
    pub(in crate::compressor) effective_makeup_db: f64,
    pub(in crate::compressor) linear_zero_reduction_ceiling: f64,
}

#[derive(Clone, Copy)]
pub(in crate::compressor) struct SettledLogCoeffs {
    pub(in crate::compressor) alphas: SettledAlphas,
    pub(in crate::compressor) curve: CompressCurveCoeffs,
    pub(in crate::compressor) effective_makeup_db: f64,
}

#[derive(Clone, Copy)]
pub(in crate::compressor) struct SettledVaryingCoeffs {
    pub(in crate::compressor) alphas: SettledAlphas,
    pub(in crate::compressor) ratio_slope: f64,
    pub(in crate::compressor) knee_db: f64,
    pub(in crate::compressor) effective_makeup_db: f64,
}

#[derive(Clone, Copy)]
pub(in crate::compressor) struct SettledPeakState {
    pub(in crate::compressor) energy0: f64,
    pub(in crate::compressor) energy1: f64,
    pub(in crate::compressor) envelope: f64,
    pub(in crate::compressor) log_envelope_db: f64,
    pub(in crate::compressor) auto_release_env_db: f64,
    pub(in crate::compressor) gain_db: f64,
    pub(in crate::compressor) reduction_db: f64,
    pub(in crate::compressor) max_neg_reduction_db: f64,
    pub(in crate::compressor) max_envelope: f64,
    pub(in crate::compressor) max_log_envelope_db: f64,
}

mod chunks;
mod linear;
mod log;
mod varying;

use chunks::{
    apply_chunk_gains, apply_constant_chunk_gain, compress_reduction_chunk_all_above,
    compress_reduction_chunk_mixed, detector_db_chunk_positive,
};
pub(super) use linear::process_settled_linear_peak_compress;
pub(super) use log::process_settled_log_peak_compress;
pub(super) use varying::process_settled_peak_compress_varying_threshold;
