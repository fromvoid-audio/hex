//! Settled constant-tempo block kernels for Filter (`runtime.rs`).
//!
//! Preserves bit-for-bit parity with `FilterRuntime::process_frame_with_cache`
//! while hoisting precomputed SVF/Notch+LP/Vowel norms, `frame.g().atan()`,
//! constant-tempo LFO phase advance, drive-identity dispatch, and register-local
//! filter and envelope state out of the inner sample loop.
use super::*;

#[inline(always)]
fn clamp_f32(v: f64) -> f32 {
    v.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32
}

#[inline(always)]
fn detector_peak_f64(l: f64, r: f64, env_key_routing: u32) -> f64 {
    let raw = match env_key_routing {
        0 => l.abs().max(r.abs()),
        1 => l.abs(),
        2 => r.abs(),
        3 => (0.5 * (l + r)).abs(),
        4 => (0.5 * (l - r)).abs(),
        _ => l.abs().max(r.abs()),
    };
    raw.min(1.0)
}

const SVF_SPECULATIVE_CHUNK: usize = 256;

/// Reusable per-block scratch buffer for `FilterRuntime`, owned by the
/// control-allocated [`crate::InlineOwnedRuntime`] wrapper so hot settled SVF
/// blocks avoid zero-initializing a 2 KiB stack buffer on every call.
pub struct FilterBlockScratch {
    out_buf: [StereoFrame; SVF_SPECULATIVE_CHUNK],
}

impl Default for FilterBlockScratch {
    #[inline]
    fn default() -> Self {
        Self {
            out_buf: [[0.0; 2]; SVF_SPECULATIVE_CHUNK],
        }
    }
}

#[inline(always)]
fn step_envelope_no_hold_stereo(dry: [f64; 2], env_level: &mut f64, atk: f64, rel: f64) {
    let peak = dry[0].abs().max(dry[1].abs()).min(1.0);
    let env = *env_level;
    let coeff = if peak > env { atk } else { rel };
    *env_level = flush_quiet(env + (peak - env) * coeff);
}

#[derive(Clone, Copy)]
struct EnvelopeCoeffs {
    key_routing: u32,
    hold_frames: u32,
    attack_coeff: f64,
    release_coeff: f64,
}

#[derive(Clone, Copy)]
struct NoHoldEnvCoeffs {
    atk: f64,
    rel: f64,
}

#[derive(Clone, Copy)]
struct WetDryMix {
    mix_norm: f64,
    dry_mix: f64,
}

#[inline(always)]
fn step_envelope(
    l: f64,
    r: f64,
    env_level: &mut f64,
    env_hold_remaining: &mut u32,
    coeffs: EnvelopeCoeffs,
) {
    let peak = detector_peak_f64(l, r, coeffs.key_routing);
    if peak > *env_level {
        *env_level = flush_quiet(*env_level + (peak - *env_level) * coeffs.attack_coeff);
        *env_hold_remaining = coeffs.hold_frames;
    } else if *env_hold_remaining > 0 {
        *env_hold_remaining -= 1;
    } else {
        *env_level = flush_quiet(*env_level + (peak - *env_level) * coeffs.release_coeff);
    }
}

mod env_modulated;
mod lfo;
mod svf_speculative;
mod unmodulated;
