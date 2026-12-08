//! Explicit opt-in export post-processing: deterministic target sample-rate
//! conversion (reusing `hex-media`'s windowed-sinc V2 resampler) and peak or
//! ITU-R BS.1770-4 K-weighted integrated loudness normalization.
//!
//! Normalization is strictly opt-in (`ExportNormalization::Off` by default)
//! and always reports the exact linear and dB gain applied to the exported
//! signal. Digital silence never divides by zero and always applies unity gain
//! (`1.0` linear, `0.0 dB`).

mod true_peak;

use crate::{ExportControl, ExportError};
use hex_engine::Frame;
use hex_media::{ResampleKernel, ResamplePlan, ResampleVersion};
use std::f64::consts::PI;

/// Supported target sample-rate bounds matching `hex-media`.
const MIN_TARGET_SAMPLE_RATE: u32 = crate::MIN_EXPORT_SAMPLE_RATE;
const MAX_TARGET_SAMPLE_RATE: u32 = crate::MAX_EXPORT_SAMPLE_RATE;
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
#[cfg(test)]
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
                let bound = true_peak::upper_bound(peak);
                if linear >= ceiling_linear / bound {
                    let true_peak = true_peak::measure_true_peak_4x(frames, peak, control)?;
                    linear = linear.min(ceiling_linear / true_peak);
                }
            }
            linear
        }
    };

    if !gain.is_finite() || gain <= 0.0 {
        return Ok(AppliedGain::UNITY);
    }
    // A peak after the last full loudness block can be arbitrarily larger
    // than the measured signal. Match the encoder's final rounding to f32.
    if !((peak * gain) as f32).is_finite() {
        return Err(ExportError::Invalid(
            "normalization would overflow a sample",
        ));
    }
    Ok(AppliedGain::from_linear(gain))
}

/// Compute and apply explicit opt-in normalization in-place, returning the
/// exact applied gain. Digital silence is left untouched with unity gain.
#[cfg(test)]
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
    if sample_rate < MIN_TARGET_SAMPLE_RATE {
        return Err(ExportError::Invalid(
            "loudness measurement requires a sample rate above the K-weighting Nyquist floor",
        ));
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
mod tests;
