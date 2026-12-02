//! Explicit opt-in export post-processing: deterministic target sample-rate
//! conversion (reusing `hex-media`'s windowed-sinc V2 resampler) and peak or
//! ITU-R BS.1770-4 K-weighted integrated loudness normalization.
//!
//! Normalization is strictly opt-in (`ExportNormalization::Off` by default)
//! and always reports the exact linear and dB gain applied to the exported
//! signal. Digital silence never divides by zero and always applies unity gain
//! (`1.0` linear, `0.0 dB`).

use crate::{ExportControl, ExportError};
use hex_engine::Frame;
use hex_media::{ResampleKernel, ResamplePlan, ResampleVersion};
use std::f64::consts::PI;

/// Supported target sample-rate bounds matching `hex-media`.
const MIN_TARGET_SAMPLE_RATE: u32 = 8_000;
const MAX_TARGET_SAMPLE_RATE: u32 = 192_000;
/// Bounded maximum frame count for post-processed (SRC / normalized) exports.
/// Covers > 2 hours at 48 kHz while preventing runaway allocations.
pub(crate) const MAX_POST_PROCESSED_FRAMES: usize = 360_000_000;
/// Converted frames rendered between cooperative cancellation polls during SRC.
const SRC_CANCEL_CHUNK_FRAMES: usize = crate::wav_pipeline::PIPELINE_CHUNK_FRAMES;
/// Frames processed between cooperative cancellation polls and progress updates
/// during normalization, integrated loudness, and 4x true-peak measurement.
const POST_CANCEL_CHUNK_FRAMES: usize = 4_096;

/// Explicit opt-in normalization mode for an export job.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ExportNormalization {
    /// No gain adjustment (default). Reports unity gain (`1.0`, `0.0 dB`).
    #[default]
    Off,
    /// Normalize sample peak to `target_dbfs` (finite, `<= 0.0`).
    Peak { target_dbfs: f64 },
    /// Normalize ITU-R BS.1770-4 K-weighted integrated loudness to `target_lufs`
    /// (finite, `-70.0..=0.0`), optionally clamping linear gain so 4x oversampled
    /// true peak does not exceed `true_peak_ceiling_dbfs` (finite, `<= 0.0`).
    Loudness {
        target_lufs: f64,
        true_peak_ceiling_dbfs: Option<f64>,
    },
}

impl ExportNormalization {
    pub fn validate(self) -> Result<(), ExportError> {
        match self {
            Self::Off => Ok(()),
            Self::Peak { target_dbfs } => {
                if !target_dbfs.is_finite() || !(-144.0..=0.0).contains(&target_dbfs) {
                    return Err(ExportError::Invalid(
                        "peak normalization target must be finite and within [-144, 0] dbfs",
                    ));
                }
                Ok(())
            }
            Self::Loudness {
                target_lufs,
                true_peak_ceiling_dbfs,
            } => {
                if !target_lufs.is_finite() || !(-70.0..=0.0).contains(&target_lufs) {
                    return Err(ExportError::Invalid(
                        "loudness normalization target must be finite and within [-70, 0] lufs",
                    ));
                }
                if let Some(ceiling) = true_peak_ceiling_dbfs
                    && (!ceiling.is_finite() || !(-144.0..=0.0).contains(&ceiling))
                {
                    return Err(ExportError::Invalid(
                        "loudness peak ceiling must be finite and within [-144, 0] dbfs",
                    ));
                }
                Ok(())
            }
        }
    }
}

/// Optional target sample-rate conversion and normalization applied after
/// causal Arrangement rendering and PDC preroll discard.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ExportOptions {
    /// Optional output sample rate in Hz (`8_000..=192_000`). `None` keeps the
    /// project's native sample rate without resampling.
    pub target_sample_rate: Option<u32>,
    /// Explicit opt-in normalization policy. Defaults to [`ExportNormalization::Off`].
    pub normalization: ExportNormalization,
}

impl ExportOptions {
    pub fn validate(self) -> Result<(), ExportError> {
        if let Some(rate) = self.target_sample_rate
            && !(MIN_TARGET_SAMPLE_RATE..=MAX_TARGET_SAMPLE_RATE).contains(&rate)
        {
            return Err(ExportError::Invalid(
                "target sample rate must be within 8000..=192000 hz",
            ));
        }
        self.normalization.validate()
    }

    pub fn is_identity(self, source_sample_rate: u32) -> bool {
        self.target_sample_rate
            .is_none_or(|rate| rate == source_sample_rate)
            && matches!(self.normalization, ExportNormalization::Off)
    }
}

/// Exact linear and dB gain applied by export normalization.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppliedGain {
    pub linear: f64,
    pub db: f64,
}

impl Default for AppliedGain {
    fn default() -> Self {
        Self::UNITY
    }
}

impl AppliedGain {
    pub const UNITY: Self = Self {
        linear: 1.0,
        db: 0.0,
    };

    fn from_linear(linear: f64) -> Self {
        if !linear.is_finite() || linear <= 0.0 {
            Self::UNITY
        } else {
            Self {
                linear,
                db: 20.0 * linear.log10(),
            }
        }
    }
}

fn map_conversion_error(err: hex_media::ImportError) -> ExportError {
    match err {
        hex_media::ImportError::Cancelled => ExportError::Cancelled,
        hex_media::ImportError::AllocationFailed => {
            ExportError::Invalid("could not allocate resampled export buffer")
        }
        other => ExportError::Media(format!("target sample-rate conversion failed: {other}")),
    }
}

/// Validate the output size before rendering or reserving source PCM.
pub(crate) fn plan_export_conversion(
    source_rate: u32,
    target_rate: u32,
    source_frames: u64,
) -> Result<Option<ResamplePlan>, ExportError> {
    if source_rate == target_rate || source_frames == 0 {
        return Ok(None);
    }
    let limit = MAX_POST_PROCESSED_FRAMES as u64;
    let kernel = ResampleKernel::with_version(source_rate, target_rate, ResampleVersion::V2)
        .map_err(map_conversion_error)?;
    ResamplePlan::with_kernel(kernel, source_frames, limit, limit, SRC_CANCEL_CHUNK_FRAMES)
        .map(Some)
        .map_err(map_conversion_error)
}

/// Reuse the preflight plan and poll live cancellation between windows.
pub(crate) fn resample_export_frames(
    plan: ResamplePlan,
    frames: Vec<Frame>,
    control: &ExportControl,
    mut observe: impl FnMut(&[Frame]) -> Result<(), ExportError>,
) -> Result<Vec<Frame>, ExportError> {
    if frames.len() as u64 != plan.source_frames() {
        return Err(ExportError::Invalid(
            "render length differs from conversion plan",
        ));
    }
    let output_capacity = usize::try_from(plan.output_frames())
        .map_err(|_| ExportError::Invalid("resampled export frame count exceeds range"))?;
    // Conversion work was included in the job total at preflight.
    fill_pcm(output_capacity, control, |start, window| {
        plan.render_window(0, &frames, start as u64, window)
            .map_err(map_conversion_error)?;
        control.advance(window.len());
        observe(window)
    })
}

/// Reserve once, but touch memory only as rendering or conversion advances.
/// Cancellation never needs to wait for initialization of the remaining PCM.
pub(crate) fn fill_pcm(
    count: usize,
    control: &ExportControl,
    mut fill: impl FnMut(usize, &mut [Frame]) -> Result<(), ExportError>,
) -> Result<Vec<Frame>, ExportError> {
    control.check()?;
    let mut pcm = Vec::new();
    pcm.try_reserve_exact(count)
        .map_err(|_| ExportError::Invalid("could not allocate post-processed export buffer"))?;
    while pcm.len() < count {
        control.check()?;
        let start = pcm.len();
        pcm.resize(
            start + (count - start).min(crate::wav_pipeline::PIPELINE_CHUNK_FRAMES),
            [0.0; 2],
        );
        fill(start, &mut pcm[start..])?;
    }
    control.check()?;
    Ok(pcm)
}

/// Measure 4x oversampled inter-sample true peak using a 4-phase, 12-tap-per-phase
/// Blackman-windowed sinc polyphase FIR (phase 0 is the exact integer sample, so
/// the result is always `>= sample_peak`). Zero heap allocations.
fn measure_true_peak_4x(
    frames: &[Frame],
    sample_peak: f64,
    control: &ExportControl,
) -> Result<f64, ExportError> {
    measure_true_peak_4x_with_hook(frames, sample_peak, control, |_| {})
}

/// Register-resident 16-frame Center-6 `f32` screening pass over `win: &[f32; 27]`.
///
/// Exploits both `p1` symmetry (`p1[11 - j] == p1[j]`) and `p0`/`p2` time
/// reversal (`p2[j] == p0[11 - j]`) so all 3 phases x 6 central taps (`j = 3..9`)
/// evaluate in just 3 loop-inverted NEON passes over 16 lanes with 3 tap scalars
/// live per pass and zero stack spills. Returns `true` iff any phase exceeds its
/// exact Hölder tail cutoff `thresh - tile_max * outer6_l1[p]`, meaning the full
/// 12-tap block must be evaluated.
#[inline(always)]
fn center6_may_exceed_block16_f32(
    win: &[f32; 27],
    p0: &[f32; 12],
    p1: &[f32; 12],
    cut_02: f32,
    cut_1: f32,
) -> bool {
    let mut o0 = [0.0_f32; 16];
    let mut o1 = [0.0_f32; 16];
    let mut o2 = [0.0_f32; 16];
    for j in 3..6 {
        let j_hi = 11 - j;
        let s_lo = &win[j..j + 16];
        let s_hi = &win[j_hi..j_hi + 16];
        let c0_lo = p0[j];
        let c0_hi = p0[j_hi];
        let c1 = p1[j];
        for i in 0..16 {
            let xl = s_lo[i];
            let xh = s_hi[i];
            o0[i] += xl * c0_lo + xh * c0_hi;
            o1[i] += (xl + xh) * c1;
            o2[i] += xl * c0_hi + xh * c0_lo;
        }
    }
    let mut m0 = 0.0_f32;
    let mut m1 = 0.0_f32;
    let mut m2 = 0.0_f32;
    for i in 0..16 {
        m0 = m0.max(o0[i].abs());
        m1 = m1.max(o1[i].abs());
        m2 = m2.max(o2[i].abs());
    }
    m0 > cut_02 || m1 > cut_1 || m2 > cut_02
}

/// Cold out-of-line full 12-tap 3-phase `f32` evaluation for a 16-frame block
/// that exceeded the Center-6 cutoff. Kept `#[inline(never)]` so the hot
/// Center-6 screening loop stays completely register-resident with zero spills.
#[inline(never)]
fn eval_full12_block16_f32(
    win: &[f32; 27],
    p0: &[f32; 12],
    p1: &[f32; 12],
    p2: &[f32; 12],
    thresh: f32,
    out_max: &mut [f32; 16],
) -> bool {
    let mut o0 = [0.0_f32; 16];
    let mut o1 = [0.0_f32; 16];
    let mut o2 = [0.0_f32; 16];
    for j in 0..6 {
        let j_hi = 11 - j;
        let s_lo = &win[j..j + 16];
        let s_hi = &win[j_hi..j_hi + 16];
        let (c0_lo, c0_hi) = (p0[j], p0[j_hi]);
        let c1 = p1[j];
        let (c2_lo, c2_hi) = (p2[j], p2[j_hi]);
        for i in 0..16 {
            let xl = s_lo[i];
            let xh = s_hi[i];
            o0[i] += xl * c0_lo + xh * c0_hi;
            o1[i] += (xl + xh) * c1;
            o2[i] += xl * c2_lo + xh * c2_hi;
        }
    }
    let mut peak = 0.0_f32;
    for i in 0..16 {
        let m = o0[i].abs().max(o1[i].abs()).max(o2[i].abs());
        out_max[i] = m;
        peak = peak.max(m);
    }
    peak > thresh
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn screen_remainder_true_peak_f32(
    buf: &[f32],
    window: &[Frame],
    rem: usize,
    p0: &[f32; 12],
    p1: &[f32; 12],
    p2: &[f32; 12],
    margin: f32,
    phases: &[[f64; 12]; 3],
    true_peak: f64,
) -> f64 {
    let mut o0 = [0.0_f32; 16];
    let mut o1 = [0.0_f32; 16];
    let mut o2 = [0.0_f32; 16];
    let mut out_max = [0.0_f32; 16];
    for j in 0..12 {
        let src = &buf[j..j + rem];
        let (c0, c1, c2) = (p0[j], p1[j], p2[j]);
        for i in 0..rem {
            let x = src[i];
            o0[i] += x * c0;
            o1[i] += x * c1;
            o2[i] += x * c2;
        }
    }
    let mut peak = 0.0_f32;
    for i in 0..rem {
        let m = o0[i].abs().max(o1[i].abs()).max(o2[i].abs());
        out_max[i] = m;
        peak = peak.max(m);
    }
    if peak > (true_peak as f32) - margin {
        verify_true_peak_candidates_f64(window, rem, &out_max, margin, phases, true_peak)
    } else {
        true_peak
    }
}

/// Two-stage Center-6 / Full-12 `f32` screening over one channel of a tile
/// (`tile_len <= 64`). Verifies candidate frames in exact `f64` immediately so
/// `true_peak` ratchets up for subsequent blocks in the same tile.
#[allow(clippy::too_many_arguments)]
fn screen_and_verify_true_peak_channel(
    buf: &[f32],
    window: &[Frame],
    tile_len: usize,
    p0: &[f32; 12],
    p1: &[f32; 12],
    p2: &[f32; 12],
    tail6_02: f32,
    tail6_1: f32,
    margin: f32,
    phases: &[[f64; 12]; 3],
    mut true_peak: f64,
) -> f64 {
    let mut out_max = [0.0_f32; 16];
    let mut thresh = (true_peak as f32) - margin;
    let mut cut_02 = thresh - tail6_02;
    let mut cut_1 = thresh - tail6_1;
    let mut k = 0;
    while k + 16 <= tile_len {
        if let Some(win) = buf[k..].first_chunk::<27>()
            && center6_may_exceed_block16_f32(win, p0, p1, cut_02, cut_1)
            && eval_full12_block16_f32(win, p0, p1, p2, thresh, &mut out_max)
        {
            true_peak = verify_true_peak_candidates_f64(
                &window[k..],
                16,
                &out_max,
                margin,
                phases,
                true_peak,
            );
            thresh = (true_peak as f32) - margin;
            cut_02 = thresh - tail6_02;
            cut_1 = thresh - tail6_1;
        }
        k += 16;
    }
    if k < tile_len {
        true_peak = screen_remainder_true_peak_f32(
            &buf[k..],
            &window[k..],
            tile_len - k,
            p0,
            p1,
            p2,
            margin,
            phases,
            true_peak,
        );
    }
    true_peak
}

#[inline(never)]
fn verify_true_peak_candidates_f64(
    window: &[Frame],
    tile_len: usize,
    est: &[f32],
    margin: f32,
    phases: &[[f64; 12]; 3],
    mut true_peak: f64,
) -> f64 {
    let [p0, p1, p2] = phases;
    let mut thresh = (true_peak as f32) - margin;
    for (k, &e) in est[..tile_len].iter().enumerate() {
        if e > thresh
            && let Some(win) = window[k..].first_chunk::<12>()
        {
            let next = eval_true_peak_window_f32(win, p0, p1, p2, true_peak);
            if next > true_peak {
                true_peak = next;
                thresh = (true_peak as f32) - margin;
            }
        }
    }
    true_peak
}

#[inline(always)]
fn eval_true_peak_window_f32(
    win: &[[f32; 2]; 12],
    p0: &[f64; 12],
    p1: &[f64; 12],
    p2: &[f64; 12],
    true_peak: f64,
) -> f64 {
    let mut a0_l = 0.0_f64;
    let mut a0_r = 0.0_f64;
    let mut a1_l = 0.0_f64;
    let mut a1_r = 0.0_f64;
    let mut a2_l = 0.0_f64;
    let mut a2_r = 0.0_f64;
    for j in 0..12 {
        let fl = f64::from(win[j][0]);
        let fr = f64::from(win[j][1]);
        let c0 = p0[j];
        let c1 = p1[j];
        let c2 = p2[j];
        a0_l += fl * c0;
        a0_r += fr * c0;
        a1_l += fl * c1;
        a1_r += fr * c1;
        a2_l += fl * c2;
        a2_r += fr * c2;
    }
    true_peak
        .max(a0_l.abs())
        .max(a0_r.abs())
        .max(a1_l.abs())
        .max(a1_r.abs())
        .max(a2_l.abs())
        .max(a2_r.abs())
}

fn eval_true_peak_boundary(
    frames: &[Frame],
    i: usize,
    phases: &[[f64; 12]; 3],
    mut true_peak: f64,
) -> f64 {
    let len = frames.len();
    for taps in phases {
        let mut acc_l = 0.0_f64;
        let mut acc_r = 0.0_f64;
        for (j, &coeff) in taps.iter().enumerate() {
            let offset = j as isize - 5;
            let idx = i as isize + offset;
            if idx >= 0 && (idx as usize) < len {
                let [l, r] = frames[idx as usize];
                acc_l += f64::from(l) * coeff;
                acc_r += f64::from(r) * coeff;
            }
        }
        true_peak = true_peak.max(acc_l.abs()).max(acc_r.abs());
    }
    true_peak
}

struct TruePeakKernel {
    phases: [[f64; 12]; 3],
    max_phase_l1: f64,
}

static TRUE_PEAK_KERNEL: std::sync::LazyLock<TruePeakKernel> = std::sync::LazyLock::new(|| {
    let phases: [[f64; 12]; 3] = std::array::from_fn(|p| {
        let frac = (p + 1) as f64 * 0.25;
        let mut taps = [0.0_f64; 12];
        let mut sum = 0.0_f64;
        for (j, tap) in taps.iter_mut().enumerate() {
            let t = (j as i32 - 5) as f64 - frac;
            let u = (t + 6.0) / 12.0;
            let window = 0.42 - 0.5 * (2.0 * PI * u).cos() + 0.08 * (4.0 * PI * u).cos();
            let sinc = (PI * t).sin() / (PI * t);
            let value = sinc * window;
            *tap = value;
            sum += value;
        }
        if sum != 0.0 {
            for tap in &mut taps {
                *tap /= sum;
            }
        }
        taps
    });
    // Conservative Hölder L1 envelope bound:
    // `|sum_j h[j] * x[j]| <= tile_max * max_phase_l1`.
    // The 1e-12 margin covers IEEE-754 rounding so skipping a tile is bit-exact.
    let max_phase_l1 = phases
        .iter()
        .map(|taps| taps.iter().map(|c| c.abs()).sum::<f64>())
        .fold(0.0_f64, f64::max)
        * (1.0 + 1.0e-12);
    TruePeakKernel {
        phases,
        max_phase_l1,
    }
});

fn measure_true_peak_4x_with_hook(
    frames: &[Frame],
    sample_peak: f64,
    control: &ExportControl,
    mut after_chunk: impl FnMut(usize),
) -> Result<f64, ExportError> {
    control.check()?;
    if frames.len() < 2 {
        return Ok(sample_peak);
    }
    let TruePeakKernel {
        phases,
        max_phase_l1,
    } = *TRUE_PEAK_KERNEL;
    let p0 = phases[0];
    let p1 = phases[1];
    let p2 = phases[2];
    let p0_f32: [f32; 12] = std::array::from_fn(|j| p0[j] as f32);
    let p1_f32: [f32; 12] = std::array::from_fn(|j| p1[j] as f32);
    let p2_f32: [f32; 12] = std::array::from_fn(|j| p2[j] as f32);
    // Rigorous outer-6 L1 tail bounds (taps 0..3 and 9..12) with 1e-4 safety
    // factor for conservative two-stage Center-6 / Full-12 screening. Phases 0
    // and 2 are exact time-reversals and share the same tail bound.
    let outer6_l1 = |taps: &[f64; 12]| -> f32 {
        let sum: f64 = [0, 1, 2, 9, 10, 11]
            .into_iter()
            .map(|j| taps[j].abs())
            .sum();
        (sum * (1.0 + 1.0e-4)) as f32
    };
    let outer6_02 = outer6_l1(&p0).max(outer6_l1(&p2));
    let outer6_1 = outer6_l1(&p1);

    const TILE: usize = 64;
    let mut buf = [0.0_f32; TILE + 11];

    let len = frames.len();
    let interior_limit = len.saturating_sub(6);
    control.add_total(len as u64);
    let mut true_peak = sample_peak;
    for (chunk_index, chunk_start) in (0..len).step_by(POST_CANCEL_CHUNK_FRAMES).enumerate() {
        control.check()?;
        let chunk_end = (chunk_start + POST_CANCEL_CHUNK_FRAMES).min(len);

        // Leading boundary frames (indices 0..5).
        let lead_end = chunk_end.min(5);
        for i in chunk_start..lead_end {
            true_peak = eval_true_peak_boundary(frames, i, &phases, true_peak);
        }

        // Interior frames (indices 5..len-6):
        // 1. 64-frame Hölder L1 tile skip (skips quiet/body tiles in O(1) NEON scan).
        // 2. Active tiles run two-stage Center-6 / Full-12 `f32` screening with a
        //    1e-4*tile_max conservative margin (~25x the rigorous worst-case f32
        //    FIR rounding error), verifying only candidate peak frames in exact `f64`.
        let int_start = chunk_start.max(5);
        let int_end = chunk_end.min(interior_limit);
        let mut tile_start = int_start;
        while tile_start < int_end {
            let tile_end = (tile_start + TILE).min(int_end);
            let window = &frames[tile_start - 5..tile_end + 6];
            let (tile_max_l, tile_max_r) = scan_tile_max_stereo(window);
            let win_len = window.len();
            let tile_len = tile_end - tile_start;
            // Near overflow, even a verified f64 peak can become infinity
            // in the f32 screening threshold, hiding larger peaks.
            let bound = f64::from(tile_max_l.max(tile_max_r)) * max_phase_l1;
            if bound > f64::from(f32::MAX) * (1.0 - 1e-4) {
                for i in tile_start..tile_end {
                    true_peak = eval_true_peak_boundary(frames, i, &phases, true_peak);
                }
                tile_start = tile_end;
                continue;
            }
            if f64::from(tile_max_l) * max_phase_l1 > true_peak {
                for (dst, &[l, _]) in buf[..win_len].iter_mut().zip(window) {
                    *dst = l;
                }
                let margin = (tile_max_l * 1.0e-4).max(f32::MIN_POSITIVE);
                true_peak = screen_and_verify_true_peak_channel(
                    &buf[..win_len],
                    window,
                    tile_len,
                    &p0_f32,
                    &p1_f32,
                    &p2_f32,
                    tile_max_l * outer6_02,
                    tile_max_l * outer6_1,
                    margin,
                    &phases,
                    true_peak,
                );
            }
            if f64::from(tile_max_r) * max_phase_l1 > true_peak {
                for (dst, &[_, r]) in buf[..win_len].iter_mut().zip(window) {
                    *dst = r;
                }
                let margin = (tile_max_r * 1.0e-4).max(f32::MIN_POSITIVE);
                true_peak = screen_and_verify_true_peak_channel(
                    &buf[..win_len],
                    window,
                    tile_len,
                    &p0_f32,
                    &p1_f32,
                    &p2_f32,
                    tile_max_r * outer6_02,
                    tile_max_r * outer6_1,
                    margin,
                    &phases,
                    true_peak,
                );
            }
            tile_start = tile_end;
        }

        // Trailing boundary frames (indices len-6..len).
        let trail_start = chunk_start.max(int_end.max(lead_end));
        for i in trail_start..chunk_end {
            true_peak = eval_true_peak_boundary(frames, i, &phases, true_peak);
        }

        control.advance(chunk_end - chunk_start);
        after_chunk(chunk_index);
    }
    control.check()?;
    Ok(true_peak)
}

/// 4-way unrolled per-channel peak magnitude scan over a stereo tile window.
#[inline]
fn scan_tile_max_stereo(window: &[Frame]) -> (f32, f32) {
    let mut ml = [0.0_f32; 4];
    let mut mr = [0.0_f32; 4];
    let (chunks, rem) = window.as_chunks::<4>();
    for c in chunks {
        for i in 0..4 {
            ml[i] = ml[i].max(c[i][0].abs());
            mr[i] = mr[i].max(c[i][1].abs());
        }
    }
    let mut max_l = ml[0].max(ml[1]).max(ml[2].max(ml[3]));
    let mut max_r = mr[0].max(mr[1]).max(mr[2].max(mr[3]));
    for &[l, r] in rem {
        max_l = max_l.max(l.abs());
        max_r = max_r.max(r.abs());
    }
    (max_l, max_r)
}

/// Finite nonnegative IEEE values sort by their magnitude bits. All infinity
/// and NaN encodings sort above them, so checking the maximum validates
/// every sample without a second reduction.
#[inline]
pub(crate) fn scan_finite_peak(frames: &[Frame]) -> Result<f32, ExportError> {
    let bits = frames
        .as_flattened()
        .iter()
        .fold(0, |peak, sample| peak.max(sample.to_bits() & 0x7fff_ffff));
    let peak = f32::from_bits(bits);
    if !peak.is_finite() {
        return Err(ExportError::Invalid("render produced a non-finite sample"));
    }
    Ok(peak)
}

/// Apply exact `f64` linear gain from `src` into `dst` (same length), preserving
/// bit-identical `(f64::from(sample) * linear) as f32` rounding.
#[inline]
pub(crate) fn apply_gain_into(src: &[Frame], dst: &mut [Frame], linear: f64) {
    let s = src.as_flattened();
    let d = dst.as_flattened_mut();
    let n = s.len().min(d.len());
    let (s_chunks, s_rem) = s[..n].as_chunks::<8>();
    let (d_chunks, d_rem) = d[..n].as_chunks_mut::<8>();
    for (sc, dc) in s_chunks.iter().zip(d_chunks) {
        for i in 0..8 {
            dc[i] = (f64::from(sc[i]) * linear) as f32;
        }
    }
    for (&sv, dv) in s_rem.iter().zip(d_rem) {
        *dv = (f64::from(sv) * linear) as f32;
    }
}

/// Apply exact `f64` linear gain in-place across stereo frames.
#[inline]
fn apply_gain_in_place(frames: &mut [Frame], linear: f64) {
    let samples = frames.as_flattened_mut();
    let (chunks, rem) = samples.as_chunks_mut::<8>();
    for c in chunks {
        for s in c.iter_mut() {
            *s = (f64::from(*s) * linear) as f32;
        }
    }
    for s in rem {
        *s = (f64::from(*s) * linear) as f32;
    }
}

/// Compute explicit opt-in normalization gain without mutating `frames`.
///
/// When `precomputed_peak` is `Some(peak)`, the caller has already verified
/// finiteness and computed the exact sample peak over `frames`, avoiding a
/// redundant full-buffer scan.
pub(crate) fn compute_normalization_gain_with_peak(
    frames: &[Frame],
    sample_rate: u32,
    mode: ExportNormalization,
    precomputed_peak: Option<f32>,
    control: &ExportControl,
) -> Result<AppliedGain, ExportError> {
    control.check()?;
    mode.validate()?;
    if frames.is_empty() || matches!(mode, ExportNormalization::Off) {
        return Ok(AppliedGain::UNITY);
    }

    let peak_f32 = match precomputed_peak {
        Some(peak) => peak,
        None => {
            control.add_total(frames.len() as u64);
            let mut peak = 0.0_f32;
            for chunk in frames.chunks(POST_CANCEL_CHUNK_FRAMES) {
                control.check()?;
                peak = peak.max(scan_finite_peak(chunk)?);
                control.advance(chunk.len());
            }
            peak
        }
    };
    let peak = f64::from(peak_f32);
    if peak == 0.0 {
        return Ok(AppliedGain::UNITY);
    }

    let gain = match mode {
        ExportNormalization::Off => 1.0,
        ExportNormalization::Peak { target_dbfs } => {
            let target_linear = db_to_linear(target_dbfs);
            target_linear / peak
        }
        ExportNormalization::Loudness {
            target_lufs,
            true_peak_ceiling_dbfs,
        } => {
            // A transient after the last complete loudness block can be
            // loud even if every integrated block falls below the gate.
            let mut linear = measure_integrated_lufs(frames, sample_rate, control)?
                .map_or(1.0, |measured| db_to_linear(target_lufs - measured));
            if let Some(ceiling_dbfs) = true_peak_ceiling_dbfs {
                let ceiling_linear = db_to_linear(ceiling_dbfs);
                // Every phase, including the integer sample and zero-padded
                // boundaries, is bounded by the global peak times this norm.
                // Skip only if even the conservative bound cannot clamp gain.
                let bound = peak * TRUE_PEAK_KERNEL.max_phase_l1.max(1.0);
                if linear >= ceiling_linear / bound {
                    let true_peak = measure_true_peak_4x(frames, peak, control)?;
                    linear = linear.min(ceiling_linear / true_peak);
                }
            }
            linear
        }
    };

    if !gain.is_finite() || gain <= 0.0 {
        return Ok(AppliedGain::UNITY);
    }
    Ok(AppliedGain::from_linear(gain))
}

/// Compute and apply explicit opt-in normalization in-place, returning the
/// exact applied gain. Digital silence is left untouched with unity gain.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn apply_normalization(
    frames: &mut [Frame],
    sample_rate: u32,
    mode: ExportNormalization,
    control: &ExportControl,
) -> Result<AppliedGain, ExportError> {
    let applied = compute_normalization_gain_with_peak(frames, sample_rate, mode, None, control)?;
    if frames.is_empty()
        || matches!(mode, ExportNormalization::Off)
        || applied == AppliedGain::UNITY
    {
        return Ok(applied);
    }
    let linear = applied.linear;
    control.add_total(frames.len() as u64);
    for chunk in frames.chunks_mut(POST_CANCEL_CHUNK_FRAMES) {
        control.check()?;
        apply_gain_in_place(chunk, linear);
        control.advance(chunk.len());
    }
    control.check()?;
    Ok(applied)
}

fn db_to_linear(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

/// Stereo Direct Form II transposed biquad filter in `f64` for K-weighting.
/// Sharing coefficients across both channels lets LLVM emit 128-bit `f64x2`
/// instructions while preserving exact IEEE-754 operation order per channel.
#[derive(Clone, Copy)]
struct StereoBiquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: [f64; 2],
    z2: [f64; 2],
}

impl StereoBiquad {
    fn new(b0: f64, b1: f64, b2: f64, a1: f64, a2: f64) -> Self {
        Self {
            b0,
            b1,
            b2,
            a1,
            a2,
            z1: [0.0; 2],
            z2: [0.0; 2],
        }
    }

    #[inline(always)]
    fn process(&mut self, x: [f64; 2]) -> [f64; 2] {
        let y0 = self.b0 * x[0] + self.z1[0];
        let y1 = self.b0 * x[1] + self.z1[1];
        self.z1[0] = self.b1 * x[0] - self.a1 * y0 + self.z2[0];
        self.z1[1] = self.b1 * x[1] - self.a1 * y1 + self.z2[1];
        self.z2[0] = self.b2 * x[0] - self.a2 * y0;
        self.z2[1] = self.b2 * x[1] - self.a2 * y1;
        [y0, y1]
    }
}

/// ITU-R BS.1770-4 Stage 1 (pre-filter high-shelf) and Stage 2 (RLB high-pass)
/// computed via exact bilinear transform for any sample rate.
fn k_weighting_filters(sample_rate: u32) -> (StereoBiquad, StereoBiquad) {
    let fs = f64::from(sample_rate);
    // Stage 1: +3.999843853973347 dB high-shelf at 1681.974450955533 Hz, Q = 0.7071752369554196
    let f0_shelf = 1_681.974_450_955_533_f64;
    let db_shelf = 3.999_843_853_973_347_f64;
    let q_shelf = 0.707_175_236_955_419_6_f64;
    let k = (PI * f0_shelf / fs).tan();
    let vh = 10.0_f64.powf(db_shelf / 20.0);
    let vb = vh.powf(0.499_666_774_154_541_6);
    let a0 = 1.0 + k / q_shelf + k * k;
    let shelf = StereoBiquad::new(
        (vh + vb * k / q_shelf + k * k) / a0,
        2.0 * (k * k - vh) / a0,
        (vh - vb * k / q_shelf + k * k) / a0,
        2.0 * (k * k - 1.0) / a0,
        (1.0 - k / q_shelf + k * k) / a0,
    );

    // Stage 2: RLB high-pass at 38.13547087602444 Hz, Q = 0.5003270373238773
    let f0_hp = 38.135_470_876_024_44_f64;
    let q_hp = 0.500_327_037_323_877_3_f64;
    let k_hp = (PI * f0_hp / fs).tan();
    let a0_hp = 1.0 + k_hp / q_hp + k_hp * k_hp;
    let highpass = StereoBiquad::new(
        1.0 / a0_hp,
        -2.0 / a0_hp,
        1.0 / a0_hp,
        2.0 * (k_hp * k_hp - 1.0) / a0_hp,
        (1.0 - k_hp / q_hp + k_hp * k_hp) / a0_hp,
    );
    (shelf, highpass)
}

/// Measure ITU-R BS.1770-4 K-weighted integrated loudness in LUFS.
/// Returns `Ok(None)` for digital silence or below-gate signals, and honors
/// cooperative cancellation and progress reporting on `control`.
pub fn measure_integrated_lufs(
    frames: &[Frame],
    sample_rate: u32,
    control: &ExportControl,
) -> Result<Option<f64>, ExportError> {
    measure_integrated_lufs_with_hook(frames, sample_rate, control, |_| {})
}

fn measure_integrated_lufs_with_hook(
    frames: &[Frame],
    sample_rate: u32,
    control: &ExportControl,
    mut after_chunk: impl FnMut(usize),
) -> Result<Option<f64>, ExportError> {
    control.check()?;
    if frames.is_empty() || sample_rate == 0 {
        return Ok(None);
    }
    let (mut shelf, mut hp) = k_weighting_filters(sample_rate);
    let mut accumulate = |segment: &[Frame], mut sum: f64| -> Result<f64, ExportError> {
        for &[l, r] in segment {
            let k = hp.process(shelf.process([f64::from(l), f64::from(r)]));
            sum += k[0] * k[0] + k[1] * k[1];
        }
        // Non-finite power must not disappear into the loudness gate,
        // even in the last incomplete hop.
        if !sum.is_finite() {
            return Err(ExportError::Invalid("non-finite loudness measurement"));
        }
        Ok(sum)
    };

    let block_frames = ((u64::from(sample_rate) * 400) / 1000).max(1) as usize;

    control.add_total(frames.len() as u64);

    // Short-clip fallback when clip duration < 400 ms: measure K-weighted mean
    // power over the entire clip so short cues still normalize deterministically.
    if frames.len() < block_frames {
        let mut sum_sq = 0.0_f64;
        for (chunk_index, chunk) in frames.chunks(POST_CANCEL_CHUNK_FRAMES).enumerate() {
            control.check()?;
            sum_sq = accumulate(chunk, sum_sq)?;
            control.advance(chunk.len());
            after_chunk(chunk_index);
        }
        control.check()?;
        let mean_power = sum_sq / (frames.len() as f64);
        if mean_power <= 0.0 {
            return Ok(None);
        }
        let lufs = -0.691 + 10.0 * mean_power.log10();
        return Ok((lufs > -70.0 && lufs.is_finite()).then_some(lufs));
    }

    // Stream K-weighted squared power in 100 ms sub-blocks so memory stays
    // bounded to O(duration / 100ms). Slicing each chunk at hop boundaries
    // removes per-sample hop-counter branches from the inner biquad loop.
    // Round elapsed time instead of each hop independently. The pattern
    // repeats every second, including rates such as 11025 Hz.
    let boundary = |hop: usize| hop as u64 * u64::from(sample_rate) / 10;
    let hops: [usize; 10] =
        std::array::from_fn(|i| (boundary(i + 1) - boundary(i)).max(1) as usize);
    let mut hop_frames = hops[0];
    let mut hop_sums = Vec::new();
    hop_sums
        .try_reserve_exact(frames.len() / hop_frames)
        .map_err(|_| ExportError::Invalid("could not allocate loudness measurement buffer"))?;
    let mut current_sum = 0.0_f64;
    let mut in_hop = 0_usize;
    for (chunk_index, chunk) in frames.chunks(POST_CANCEL_CHUNK_FRAMES).enumerate() {
        control.check()?;
        let mut rest = chunk;
        while !rest.is_empty() {
            let take = rest.len().min(hop_frames - in_hop);
            let (seg, tail) = rest.split_at(take);
            rest = tail;
            current_sum = accumulate(seg, current_sum)?;
            in_hop += take;
            if in_hop == hop_frames {
                hop_sums.push(current_sum);
                hop_frames = hops[hop_sums.len() % hops.len()];
                current_sum = 0.0;
                in_hop = 0;
            }
        }
        control.advance(chunk.len());
        after_chunk(chunk_index);
    }
    control.check()?;

    if hop_sums.len() < 4 {
        return Ok(None);
    }
    // Reuse the hop buffer for complete window powers across both gates.
    let inv_block: [f64; 10] =
        std::array::from_fn(|i| 1.0 / (boundary(i + 4) - boundary(i)).max(4) as f64);
    let blocks = hop_sums.len() - 3;

    // Step 1: Absolute gate at -70 LUFS.
    control.check()?;
    let abs_threshold = 10.0_f64.powf((-70.0 + 0.691) / 10.0);
    let mut abs_sum = 0.0_f64;
    let mut abs_count = 0_usize;
    for i in 0..blocks {
        let window = &hop_sums[i..i + 4];
        let p = (window[0] + window[1] + window[2] + window[3]) * inv_block[i % hops.len()];
        hop_sums[i] = p;
        if p > abs_threshold {
            abs_sum += p;
            abs_count += 1;
        }
    }
    if abs_count == 0 {
        return Ok(None);
    }
    let ungated_lufs = -0.691 + 10.0 * (abs_sum / abs_count as f64).log10();

    // Step 2: Relative gate at ungated_lufs - 10 LU.
    control.check()?;
    let rel_threshold = 10.0_f64.powf((ungated_lufs - 10.0 + 0.691) / 10.0);
    let gate_threshold = abs_threshold.max(rel_threshold);
    let mut rel_sum = 0.0_f64;
    let mut rel_count = 0_usize;
    for &p in &hop_sums[..blocks] {
        if p > gate_threshold {
            rel_sum += p;
            rel_count += 1;
        }
    }
    if rel_count == 0 {
        return Ok(None);
    }
    let integrated = -0.691 + 10.0 * (rel_sum / rel_count as f64).log10();
    Ok(integrated.is_finite().then_some(integrated))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_stereo(sample_rate: u32, frames: usize, hz: f64, amplitude: f32) -> Vec<Frame> {
        (0..frames)
            .map(|i| {
                let s =
                    ((2.0 * PI * hz * i as f64) / f64::from(sample_rate)).sin() as f32 * amplitude;
                [s, s]
            })
            .collect()
    }

    #[test]
    fn peak_normalization_hits_target_and_reports_exact_gain() {
        let mut frames = sine_stereo(48_000, 4800, 1000.0, 0.25);
        let gain = apply_normalization(
            &mut frames,
            48_000,
            ExportNormalization::Peak { target_dbfs: -6.0 },
            &ExportControl::default(),
        )
        .unwrap();
        let expected_peak = db_to_linear(-6.0);
        let actual_peak = frames
            .iter()
            .flat_map(|f| [f[0].abs(), f[1].abs()])
            .fold(0.0_f32, f32::max);
        assert!((f64::from(actual_peak) - expected_peak).abs() < 1e-4);
        assert!((gain.db - (20.0 * gain.linear.log10())).abs() < 1e-12);
        assert!((gain.linear - expected_peak / 0.25).abs() < 1e-3);
    }

    #[test]
    fn fractional_loudness_hops_include_the_last_sample_without_drift() {
        for rate in [11_025, 44_101, 48_000] {
            for last_hop in [4, 39, 100] {
                let end = rate * last_hop / 10;
                let start = rate * (last_hop - 4) / 10;
                let mut frames = vec![[0.0; 2]; end as usize];
                frames[end as usize - 1] = [1.0, 0.0];
                // Only the last complete window passes the absolute gate.
                let (mut shelf, mut hp) = k_weighting_filters(rate);
                let weighted = hp.process(shelf.process([1.0, 0.0]))[0];
                let expected =
                    -0.691 + 10.0 * (weighted * weighted / f64::from(end - start)).log10();
                let actual = measure_integrated_lufs(&frames, rate, &ExportControl::default())
                    .unwrap()
                    .unwrap();
                assert!((actual - expected).abs() < 1e-10);
            }
        }
    }

    #[test]
    fn loudness_normalization_hits_lufs_target_and_respects_peak_ceiling() {
        // ITU-R BS.1770-4 calibrates a stereo 1 kHz 0 dBFS sine to ~0.0 LUFS
        // (+0.65 dB K-weighting boost at 1 kHz cancels the -0.691 dB offset), so
        // amplitude 0.1 (-20 dBFS) measures ~ -20.04 LUFS.
        let mut frames = sine_stereo(48_000, 48_000, 1000.0, 0.1);
        let control = ExportControl::default();
        let initial_lufs = measure_integrated_lufs(&frames, 48_000, &control)
            .unwrap()
            .unwrap();
        assert!((initial_lufs - (-20.0)).abs() < 0.15, "got {initial_lufs}");

        let norm_control = ExportControl::default();
        let gain = apply_normalization(
            &mut frames,
            48_000,
            ExportNormalization::Loudness {
                target_lufs: -14.0,
                true_peak_ceiling_dbfs: Some(-1.0),
            },
            &norm_control,
        )
        .unwrap();
        let progress = norm_control.progress();
        assert_eq!(progress.processed_frames, progress.total_frames);
        // Peak, loudness and gain. The filter proves the ceiling cannot bind.
        assert_eq!(progress.processed_frames, 3 * 48_000);
        let after_lufs = measure_integrated_lufs(&frames, 48_000, &ExportControl::default())
            .unwrap()
            .unwrap();
        assert!((after_lufs - (-14.0)).abs() < 0.05, "got {after_lufs}");
        assert!((gain.db - (-14.0 - initial_lufs)).abs() < 1e-6);

        // Now push target to -1 LUFS with a -6 dBFS ceiling -> ceiling clamps gain.
        let mut clamped = sine_stereo(48_000, 48_000, 1000.0, 0.1);
        let clamped_gain = apply_normalization(
            &mut clamped,
            48_000,
            ExportNormalization::Loudness {
                target_lufs: -1.0,
                true_peak_ceiling_dbfs: Some(-6.0),
            },
            &ExportControl::default(),
        )
        .unwrap();
        let peak = clamped
            .iter()
            .flat_map(|f| [f[0].abs(), f[1].abs()])
            .fold(0.0_f32, f32::max);
        assert!((f64::from(peak) - db_to_linear(-6.0)).abs() < 1e-4);
        assert!(clamped_gain.db < 19.0);
    }

    #[test]
    fn silence_never_modifies_samples_and_reports_unity_gain() {
        let mut silent = vec![[0.0, 0.0]; 48_000];
        for mode in [
            ExportNormalization::Peak { target_dbfs: -1.0 },
            ExportNormalization::Loudness {
                target_lufs: -14.0,
                true_peak_ceiling_dbfs: Some(-1.0),
            },
        ] {
            let gain =
                apply_normalization(&mut silent, 48_000, mode, &ExportControl::default()).unwrap();
            assert_eq!(gain, AppliedGain::UNITY);
            assert!(silent.iter().all(|&f| f == [0.0, 0.0]));
        }
    }

    #[test]
    fn loudness_refuses_invalid_samples_in_short_full_and_partial_hops() {
        for length in [13, 24_001] {
            let mut frames = sine_stereo(48_000, length, 440.0, 0.25);
            for (pos, value) in [
                (0, f32::NAN),
                (length / 2, f32::INFINITY),
                (length - 1, f32::NEG_INFINITY),
            ] {
                let old = frames[pos][0];
                frames[pos][0] = value;
                assert!(
                    measure_integrated_lufs(&frames, 48_000, &ExportControl::default()).is_err()
                );
                frames[pos][0] = old;
            }
            assert!(
                measure_integrated_lufs(&frames, 48_000, &ExportControl::default())
                    .unwrap()
                    .is_some()
            );
        }
    }

    #[test]
    fn nonbinding_ceiling_matches_full_measurement_without_an_extra_pass() {
        let frames = sine_stereo(48_000, 48_000, 1000.0, 0.5);
        let peak = scan_finite_peak(&frames).unwrap();
        let reference = ExportControl::default();
        let lufs = measure_integrated_lufs(&frames, 48_000, &reference)
            .unwrap()
            .unwrap();
        let true_peak = measure_true_peak_4x(&frames, f64::from(peak), &reference).unwrap();
        for (target_lufs, passes) in [(-30.0, 1), (-1.0, 2)] {
            let control = ExportControl::default();
            let actual = compute_normalization_gain_with_peak(
                &frames,
                48_000,
                ExportNormalization::Loudness {
                    target_lufs,
                    true_peak_ceiling_dbfs: Some(-6.0),
                },
                Some(peak),
                &control,
            )
            .unwrap();
            assert_eq!(
                actual.linear,
                db_to_linear(target_lufs - lufs).min(db_to_linear(-6.0) / true_peak)
            );
            assert_eq!(
                control.progress().processed_frames,
                passes * frames.len() as u64
            );
        }
    }

    #[test]
    fn peak_ceiling_still_applies_to_a_transient_after_the_last_loudness_block() {
        let mut frames = vec![[0.0; 2]; 21_600];
        frames[21_000] = [1.0, -1.0];
        let control = ExportControl::default();
        assert_eq!(
            measure_integrated_lufs(&frames, 48_000, &control).unwrap(),
            None
        );
        let mode = |ceiling| ExportNormalization::Loudness {
            target_lufs: -14.0,
            true_peak_ceiling_dbfs: ceiling,
        };
        assert_eq!(
            apply_normalization(&mut frames, 48_000, mode(None), &control).unwrap(),
            AppliedGain::UNITY
        );
        let gain = apply_normalization(&mut frames, 48_000, mode(Some(-6.0)), &control).unwrap();
        assert!(gain.linear < 1.0);
        let peak = f64::from(scan_finite_peak(&frames).unwrap());
        let actual = measure_true_peak_4x(&frames, peak, &control).unwrap();
        assert!((actual - db_to_linear(-6.0)).abs() < 1e-6);
    }

    #[test]
    fn invalid_options_are_refused() {
        assert!(
            ExportOptions {
                target_sample_rate: Some(1_000),
                normalization: ExportNormalization::Off,
            }
            .validate()
            .is_err()
        );
        assert!(
            ExportNormalization::Peak { target_dbfs: 1.0 }
                .validate()
                .is_err()
        );
        assert!(
            ExportNormalization::Loudness {
                target_lufs: f64::NAN,
                true_peak_ceiling_dbfs: None,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn source_and_converted_pcm_fill_only_complete_requested_windows() {
        let n = SRC_CANCEL_CHUNK_FRAMES;
        let control = ExportControl::default();
        let mut windows = Vec::new();
        let out = fill_pcm(n + 3, &control, |start, frames| {
            windows.push((start, frames.len()));
            frames.fill([start as f32; 2]);
            Ok(())
        })
        .unwrap();
        assert_eq!(windows, [(0, n), (n, 3)]);
        assert_eq!(out[n..], [[n as f32; 2]; 3]);
        let result = fill_pcm(n * 8, &control, |start, frames| {
            assert_eq!((start, frames.len()), (0, n));
            control.cancel();
            Ok(())
        });
        assert!(matches!(result, Err(ExportError::Cancelled)));
    }

    #[test]
    fn conversion_budget_projects_output_before_rendering() {
        let limit = MAX_POST_PROCESSED_FRAMES as u64;
        assert!(plan_export_conversion(48000, 96000, limit / 2 + 1).is_err());
        let plan = plan_export_conversion(48000, 96000, limit / 2)
            .unwrap()
            .unwrap();
        assert_eq!(plan.output_frames(), limit);
        assert_eq!(plan.version(), ResampleVersion::V2);
        assert!(
            plan_export_conversion(48000, 48000, limit)
                .unwrap()
                .is_none()
        );
        assert!(plan_export_conversion(48000, 96000, 0).unwrap().is_none());
    }

    #[test]
    fn resample_export_frames_honors_live_cancellation_mid_conversion() {
        let frames = sine_stereo(48_000, 40_000, 440.0, 0.25);
        let control = ExportControl::default();
        let mut chunks_completed = 0_usize;
        let plan = plan_export_conversion(48_000, 44_100, frames.len() as u64)
            .unwrap()
            .unwrap();
        let result = resample_export_frames(plan, frames, &control, |_| {
            chunks_completed += 1;
            control.cancel();
            Ok(())
        });
        assert!(matches!(result, Err(ExportError::Cancelled)));
        assert_eq!(chunks_completed, 1);
    }

    #[test]
    fn loudness_true_peak_ceiling_clamps_intersample_peaks_above_sample_peak() {
        // Fs/4 alternating pairs [+0.5, +0.5, -0.5, -0.5] have sample peak 0.5
        // (-6.02 dBFS) but 4x oversampled true peak ~0.707 (-3.01 dBTP).
        let pattern = [0.5_f32, 0.5, -0.5, -0.5];
        let mut frames: Vec<Frame> = (0..48_000)
            .map(|i| {
                let s = pattern[i % 4];
                [s, s]
            })
            .collect();
        let initial_tp = measure_true_peak_4x(&frames, 0.5, &ExportControl::default()).unwrap();
        assert!(
            initial_tp > 0.68,
            "expected ~0.707 true peak, got {initial_tp}"
        );

        apply_normalization(
            &mut frames,
            48_000,
            ExportNormalization::Loudness {
                target_lufs: -1.0,
                true_peak_ceiling_dbfs: Some(-6.0),
            },
            &ExportControl::default(),
        )
        .unwrap();
        let after_sample_peak = frames
            .iter()
            .flat_map(|f| [f[0].abs(), f[1].abs()])
            .fold(0.0_f64, |acc, s| acc.max(f64::from(s)));
        let after_true_peak =
            measure_true_peak_4x(&frames, after_sample_peak, &ExportControl::default()).unwrap();
        let ceiling = db_to_linear(-6.0);
        assert!(
            (after_true_peak - ceiling).abs() < 1e-3,
            "expected true peak near {ceiling}, got {after_true_peak}"
        );
        assert!(
            after_sample_peak < ceiling - 0.1,
            "sample peak {after_sample_peak} should be well below true-peak ceiling {ceiling}"
        );
    }

    #[test]
    fn measure_integrated_lufs_and_true_peak_honor_mid_pass_cancellation() {
        let frames = sine_stereo(48_000, POST_CANCEL_CHUNK_FRAMES * 6, 1000.0, 0.25);

        let lufs_control = ExportControl::default();
        let mut lufs_chunks = 0_usize;
        let lufs_result =
            measure_integrated_lufs_with_hook(&frames, 48_000, &lufs_control, |chunk_index| {
                lufs_chunks += 1;
                if chunk_index == 0 {
                    lufs_control.cancel();
                }
            });
        assert!(matches!(lufs_result, Err(ExportError::Cancelled)));
        assert_eq!(lufs_chunks, 1);
        assert_eq!(
            lufs_control.progress().processed_frames,
            POST_CANCEL_CHUNK_FRAMES as u64
        );
        assert_eq!(lufs_control.progress().total_frames, frames.len() as u64);

        let tp_control = ExportControl::default();
        let mut tp_chunks = 0_usize;
        let tp_result = measure_true_peak_4x_with_hook(&frames, 0.25, &tp_control, |chunk_index| {
            tp_chunks += 1;
            if chunk_index == 0 {
                tp_control.cancel();
            }
        });
        assert!(matches!(tp_result, Err(ExportError::Cancelled)));
        assert_eq!(tp_chunks, 1);
        assert_eq!(
            tp_control.progress().processed_frames,
            POST_CANCEL_CHUNK_FRAMES as u64
        );
        assert_eq!(tp_control.progress().total_frames, frames.len() as u64);

        let mut untouched = frames.clone();
        let pre_cancelled = ExportControl::default();
        pre_cancelled.cancel();
        let norm_result = apply_normalization(
            &mut untouched,
            48_000,
            ExportNormalization::Loudness {
                target_lufs: -14.0,
                true_peak_ceiling_dbfs: Some(-1.0),
            },
            &pre_cancelled,
        );
        assert!(matches!(norm_result, Err(ExportError::Cancelled)));
        assert_eq!(untouched, frames);
    }

    fn naive_true_peak_4x(frames: &[Frame], sample_peak: f64) -> f64 {
        if frames.len() < 2 {
            return sample_peak;
        }
        let phases: [[f64; 12]; 3] = std::array::from_fn(|p| {
            let frac = (p + 1) as f64 * 0.25;
            let mut taps = [0.0_f64; 12];
            let mut sum = 0.0_f64;
            for (j, tap) in taps.iter_mut().enumerate() {
                let t = (j as i32 - 5) as f64 - frac;
                let u = (t + 6.0) / 12.0;
                let window = 0.42 - 0.5 * (2.0 * PI * u).cos() + 0.08 * (4.0 * PI * u).cos();
                let sinc = (PI * t).sin() / (PI * t);
                let value = sinc * window;
                *tap = value;
                sum += value;
            }
            if sum != 0.0 {
                for tap in &mut taps {
                    *tap /= sum;
                }
            }
            taps
        });
        let len = frames.len();
        let mut true_peak = sample_peak;
        for i in 0..len {
            for taps in &phases {
                let mut acc_l = 0.0_f64;
                let mut acc_r = 0.0_f64;
                for (j, &coeff) in taps.iter().enumerate() {
                    let offset = j as isize - 5;
                    let idx = i as isize + offset;
                    if idx >= 0 && (idx as usize) < len {
                        let [l, r] = frames[idx as usize];
                        acc_l += f64::from(l) * coeff;
                        acc_r += f64::from(r) * coeff;
                    }
                }
                true_peak = true_peak.max(acc_l.abs()).max(acc_r.abs());
            }
        }
        true_peak
    }

    #[test]
    fn true_peak_4x_matches_naive_reference_bit_for_bit_across_edges_and_signals() {
        let cases: Vec<Vec<Frame>> = vec![
            {
                let mut frames = vec![[0.0; 2]; 160];
                frames[24..26].fill([f32::MAX, 0.0]);
                for (frame, tap) in frames[100..112].iter_mut().zip(TRUE_PEAK_KERNEL.phases[1]) {
                    frame[1] = f32::MAX.copysign(tap as f32);
                }
                frames
            },
            // Short / edge-only buffers (len < 12, peaks at leading and trailing edges)
            vec![[0.9, -0.9], [0.9, 0.9]],
            vec![
                [0.1, -0.8],
                [0.9, 0.9],
                [-0.9, 0.2],
                [0.4, -0.4],
                [0.95, 0.95],
            ],
            (0..15)
                .map(|i| {
                    let s = if i == 2 || i == 3 || i == 12 || i == 13 {
                        0.95
                    } else {
                        -0.15
                    };
                    [s, -s * 0.7]
                })
                .collect(),
            // Dense inter-sample-overshooting multi-tone spanning multiple tiles & chunks
            (0..POST_CANCEL_CHUNK_FRAMES + 137)
                .map(|i| {
                    let t = i as f64 / 48_000.0;
                    let l = 0.52 * (2.0 * PI * 997.0 * t).sin()
                        + 0.44 * (2.0 * PI * 11_800.0 * t + 0.7).sin();
                    let r = 0.48 * (2.0 * PI * 1_231.0 * t + 0.4).sin()
                        + 0.48 * (2.0 * PI * 12_000.0 * t + 0.8).sin();
                    [l as f32, r as f32]
                })
                .collect(),
            // Dynamic sparse-transient signal exercising tile skips + channel-asymmetric peaks
            (0..POST_CANCEL_CHUNK_FRAMES + 211)
                .map(|i| {
                    let t = i as f64 / 48_000.0;
                    let body = 0.05 * (2.0 * PI * 310.0 * t).sin();
                    let burst_l = if (1020..1030).contains(&i) {
                        if i % 2 == 0 { 0.85 } else { -0.85 }
                    } else {
                        0.0
                    };
                    let burst_r = if (3500..3512).contains(&i) {
                        if i % 4 < 2 { 0.92 } else { -0.92 }
                    } else {
                        0.0
                    };
                    [(body + burst_l) as f32, (body + burst_r) as f32]
                })
                .collect(),
            // Tiny near-subnormal signal verifying margin scaling
            (0..256)
                .map(|i| {
                    let s = 1.0e-12 * ((i as f64) * 1.1).sin();
                    [s as f32, -s as f32]
                })
                .collect(),
        ];

        for (case_idx, frames) in cases.iter().enumerate() {
            let sample_peak = frames
                .iter()
                .flat_map(|&[l, r]| [f64::from(l).abs(), f64::from(r).abs()])
                .fold(0.0_f64, f64::max);
            let expected = naive_true_peak_4x(frames, sample_peak);
            let actual =
                measure_true_peak_4x(frames, sample_peak, &ExportControl::default()).unwrap();
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "case {case_idx}: actual={actual} expected={expected}"
            );
        }
    }

    #[test]
    fn scan_finite_peak_and_apply_gain_match_scalar_bit_for_bit() {
        for len in [0usize, 1, 7, 8, 9, 15, 16, 17, 33, 131] {
            let frames: Vec<Frame> = (0..len)
                .map(|i| {
                    if i == 0 {
                        [-0.0_f32, 0.0_f32]
                    } else if i % 9 == 0 {
                        [f32::from_bits(1), -f32::from_bits(1)]
                    } else {
                        let a = ((i as f32) * 0.37).sin() * 0.91;
                        let b = -((i as f32) * 0.61).cos() * 0.97;
                        [a, b]
                    }
                })
                .collect();
            let expected_peak = frames
                .iter()
                .flat_map(|&[l, r]| [l.abs(), r.abs()])
                .fold(0.0_f32, f32::max);
            let actual_peak = scan_finite_peak(&frames).expect("finite frames");
            assert_eq!(actual_peak.to_bits(), expected_peak.to_bits(), "len={len}");

            let linear = 0.713_921_45_f64;
            let mut out = vec![[0.0_f32; 2]; len];
            apply_gain_into(&frames, &mut out, linear);
            let mut in_place = frames.clone();
            apply_gain_in_place(&mut in_place, linear);
            for (i, &[l, r]) in frames.iter().enumerate() {
                let exp = [
                    (f64::from(l) * linear) as f32,
                    (f64::from(r) * linear) as f32,
                ];
                assert_eq!(
                    out[i][0].to_bits(),
                    exp[0].to_bits(),
                    "out L len={len} i={i}"
                );
                assert_eq!(
                    out[i][1].to_bits(),
                    exp[1].to_bits(),
                    "out R len={len} i={i}"
                );
                assert_eq!(
                    in_place[i][0].to_bits(),
                    exp[0].to_bits(),
                    "in_place L len={len} i={i}"
                );
                assert_eq!(
                    in_place[i][1].to_bits(),
                    exp[1].to_bits(),
                    "in_place R len={len} i={i}"
                );
            }
        }

        // Both NaN signs and payloads must outrank even the largest finite magnitude.
        assert_eq!(scan_finite_peak(&[[-f32::MAX, -0.0]]).unwrap(), f32::MAX);
        for bad in [
            f32::NAN,
            f32::from_bits(0xff80_0001),
            f32::from_bits(0x7fff_ffff),
            f32::INFINITY,
            f32::NEG_INFINITY,
        ] {
            for pos in [0usize, 7, 8, 17] {
                let mut frames = vec![[f32::MAX, -f32::MAX]; 19];
                frames[pos][pos % 2] = bad;
                assert!(
                    scan_finite_peak(&frames).is_err(),
                    "must reject {bad:?} at frame {pos}"
                );
            }
        }
    }
}
