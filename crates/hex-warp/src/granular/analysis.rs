//! Pitch-period autocorrelation, waveform similarity anchoring, and grain
//! analysis decisions shared by resident and sequential granular warp.

use super::{GrainCursor, GranularParams, GranularWindowSpec, pitch_ratio};
use crate::{Error, MAX_STREAMED_OUTPUT_FRAMES, MAX_WORK_UNITS, Mode, Resampler, Work};

const PERIOD_WIDTH: usize = 256;
const MAX_PERIOD_LAG: usize = 200;
pub(super) const PERIOD_SCRATCH_BYTES: usize =
    (MAX_PERIOD_LAG + 2 + PERIOD_WIDTH + MAX_PERIOD_LAG) * 8;
const MAX_ANALYSIS_POSITION: f64 = (1_u64 << 42) as f64;

fn hash(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e3779b97f4a7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
    value ^ (value >> 31)
}

#[inline(always)]
fn normalized_correlation(xy: f64, xx: f64, yy: f64, silent: f64) -> f64 {
    if xx * yy > 1e-20 {
        xy / (xx * yy).sqrt()
    } else {
        silent
    }
}

#[inline(always)]
fn find_period_peak(
    correlations: &[f64; MAX_PERIOD_LAG + 2],
    next_check: &mut usize,
    upper: usize,
    maximum: usize,
) -> Option<usize> {
    let limit = upper.min(maximum);
    while *next_check < limit {
        let lag = *next_check;
        if correlations[lag] > 0.75
            && correlations[lag] >= correlations[lag - 1]
            && correlations[lag] > correlations[lag + 1]
        {
            return Some(lag);
        }
        *next_check += 1;
    }
    None
}

struct BestAnchor {
    desired: f64,
    best: f64,
    score: f64,
}

impl BestAnchor {
    fn new(desired: f64) -> Self {
        Self {
            desired,
            best: desired,
            score: f64::NEG_INFINITY,
        }
    }

    #[inline(always)]
    fn consider(&mut self, offset: i64, xy: f64, xx: f64, yy: f64) {
        let correlation = normalized_correlation(xy, xx, yy, -1.0);
        let penalty = offset.unsigned_abs() as f64 * 1e-7;
        if correlation - penalty > self.score {
            self.score = correlation - penalty;
            self.best = self.desired + offset as f64;
        }
    }
}

pub(super) fn period<E: From<Error>>(
    sample_rate: u32,
    read: &mut impl FnMut(i128) -> Result<[f64; 2], E>,
    center: f64,
    channel: usize,
    work: &mut Work<'_>,
) -> Result<Option<f64>, E> {
    let step = (sample_rate / 8_000).max(1) as i128;
    let minimum = (sample_rate / 2_000).max(2) as usize / step as usize;
    let maximum = ((sample_rate / 50) as usize / step as usize).min(MAX_PERIOD_LAG);
    let minimum = minimum.max(2).min(maximum.saturating_sub(1));
    let mut correlations = [0.0_f64; MAX_PERIOD_LAG + 2];
    let center = center.round() as i128;
    let width = PERIOD_WIDTH;
    work.check(((maximum - minimum + 1) * width * 2) as u64)
        .map_err(E::from)?;
    // Every lag reads this same bounded set. Resolve it once per analysis,
    // retaining the original correlation order and work charge.
    let mut samples = [0.0_f64; PERIOD_WIDTH + MAX_PERIOD_LAG];
    for (index, sample) in samples.iter_mut().take(width + maximum).enumerate() {
        let at = center + (index as i128 - maximum as i128 - width as i128 / 2) * step;
        *sample = read(at)?[channel];
    }
    let Ok(x_slice): Result<&[f64; PERIOD_WIDTH], _> = samples[maximum..maximum + width].try_into()
    else {
        return Ok(None);
    };
    let xx: f64 = x_slice.iter().map(|&x| x * x).sum();
    let mut selected = None;
    let mut lag = minimum;
    let mut next_check = minimum + 1;
    while lag <= maximum {
        if lag + 3 <= maximum {
            let y = |offset: usize| -> Option<&[f64; PERIOD_WIDTH]> {
                samples[maximum - (lag + offset)..maximum - (lag + offset) + PERIOD_WIDTH]
                    .try_into()
                    .ok()
            };
            let (Some(y0), Some(y1), Some(y2), Some(y3)) = (y(0), y(1), y(2), y(3)) else {
                break;
            };
            let (mut xy0, mut yy0, mut xy1, mut yy1) = (0.0, 0.0, 0.0, 0.0);
            let (mut xy2, mut yy2, mut xy3, mut yy3) = (0.0, 0.0, 0.0, 0.0);
            for k in 0..PERIOD_WIDTH {
                let x = x_slice[k];
                let (v0, v1, v2, v3) = (y0[k], y1[k], y2[k], y3[k]);
                xy0 += x * v0;
                yy0 += v0 * v0;
                xy1 += x * v1;
                yy1 += v1 * v1;
                xy2 += x * v2;
                yy2 += v2 * v2;
                xy3 += x * v3;
                yy3 += v3 * v3;
            }
            for (offset, (xy, yy)) in [(xy0, yy0), (xy1, yy1), (xy2, yy2), (xy3, yy3)]
                .into_iter()
                .enumerate()
            {
                correlations[lag + offset] = normalized_correlation(xy, xx, yy, 0.0);
            }
            selected = find_period_peak(&correlations, &mut next_check, lag + 3, maximum);
            if selected.is_some() {
                break;
            }
            lag += 4;
        } else {
            let y_slice = &samples[maximum - lag..maximum - lag + width];
            let (mut xy, mut yy) = (0.0, 0.0);
            for (&x, &y) in x_slice.iter().zip(y_slice) {
                xy += x * y;
                yy += y * y;
            }
            correlations[lag] = normalized_correlation(xy, xx, yy, 0.0);
            selected = find_period_peak(&correlations, &mut next_check, lag, maximum);
            if selected.is_some() {
                break;
            }
            lag += 1;
        }
    }
    if selected.is_none() {
        selected = find_period_peak(&correlations, &mut next_check, maximum, maximum);
    }
    let Some(lag) = selected else { return Ok(None) };
    let (left, middle, right) = (
        correlations[lag - 1],
        correlations[lag],
        correlations[lag + 1],
    );
    let denominator = left - 2.0 * middle + right;
    let adjustment = if denominator.abs() > 1e-12 {
        (0.5 * (left - right) / denominator).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    Ok(Some((lag as f64 + adjustment) * step as f64))
}

#[derive(Clone, Copy)]
pub(super) struct AnchorSearch {
    pub(super) sample_rate: u32,
    pub(super) desired: f64,
    pub(super) expected: f64,
    pub(super) channel: usize,
    pub(super) window: usize,
}

pub(super) fn similarity_anchor<E: From<Error>>(
    search: AnchorSearch,
    read: &mut impl FnMut(i128) -> Result<[f64; 2], E>,
    work: &mut Work<'_>,
) -> Result<f64, E> {
    let AnchorSearch {
        sample_rate,
        desired,
        expected,
        channel,
        window,
    } = search;
    let range = (window / 4).min(256) as i64;
    let step = (sample_rate / 8_000).max(1) as i64;
    let mut best = BestAnchor::new(desired);
    work.check((range as u64 * 2 / step as u64 + 1) * 64)
        .map_err(E::from)?;
    // Every offset correlates against the same 64 expected samples.
    let expected_center = expected.round() as i128;
    let mut expected_samples = [0.0_f64; 64];
    let mut yy = 0.0;
    for (i, slot) in expected_samples.iter_mut().enumerate() {
        let delta = (i as i128 - 32) * i128::from(step);
        let y = read(expected_center + delta)?[channel];
        *slot = y;
        yy += y * y;
    }
    let steps = (range * 2 / step + 1) as usize;
    // When `desired + offset` does not cross zero across `[-range, +range]`,
    // `(desired + offset).round() == desired.round() + offset` is exact
    // (for bounded `|desired| <= 2^42` and integer `offset`), so all candidate
    // windows share one contiguous strided slice.
    let uniform_rounding = (desired - range as f64) >= 0.0 || (desired + range as f64) <= 0.0;
    if uniform_rounding && steps <= 513 {
        let base = desired.round() as i128 - i128::from(range);
        let total = steps + 63;
        let mut x_samples = [0.0_f64; 513 + 63];
        for (idx, slot) in x_samples.iter_mut().take(total).enumerate() {
            let at = base + (idx as i128 - 32) * i128::from(step);
            *slot = read(at)?[channel];
        }
        let mut step_idx = 0_usize;
        while step_idx + 4 <= steps {
            let x = |offset: usize| -> Option<&[f64; 64]> {
                x_samples[step_idx + offset..step_idx + offset + 64]
                    .try_into()
                    .ok()
            };
            let (Some(x0), Some(x1), Some(x2), Some(x3)) = (x(0), x(1), x(2), x(3)) else {
                break;
            };
            let (mut xy0, mut xx0, mut xy1, mut xx1) = (0.0, 0.0, 0.0, 0.0);
            let (mut xy2, mut xx2, mut xy3, mut xx3) = (0.0, 0.0, 0.0, 0.0);
            for k in 0..64 {
                let y = expected_samples[k];
                let (v0, v1, v2, v3) = (x0[k], x1[k], x2[k], x3[k]);
                xy0 += v0 * y;
                xx0 += v0 * v0;
                xy1 += v1 * y;
                xx1 += v1 * v1;
                xy2 += v2 * y;
                xx2 += v2 * v2;
                xy3 += v3 * y;
                xx3 += v3 * v3;
            }
            for (k, (xy, xx)) in [(xy0, xx0), (xy1, xx1), (xy2, xx2), (xy3, xx3)]
                .into_iter()
                .enumerate()
            {
                best.consider(-range + (step_idx + k) as i64 * step, xy, xx, yy);
            }
            step_idx += 4;
        }
        while step_idx < steps {
            let (mut xy, mut xx) = (0.0, 0.0);
            for (&x, &y) in x_samples[step_idx..step_idx + 64]
                .iter()
                .zip(&expected_samples)
            {
                xy += x * y;
                xx += x * x;
            }
            best.consider(-range + step_idx as i64 * step, xy, xx, yy);
            step_idx += 1;
        }
        return Ok(best.best);
    }
    for offset in (-range..=range).step_by(step as usize) {
        let candidate_center = (desired + offset as f64).round() as i128;
        let (mut xy, mut xx) = (0.0, 0.0);
        for (i, &y) in expected_samples.iter().enumerate() {
            let delta = (i as i128 - 32) * i128::from(step);
            let x = read(candidate_center + delta)?[channel];
            xy += x * y;
            xx += x * x;
        }
        best.consider(offset, xy, xx, yy);
    }
    Ok(best.best)
}

pub(super) fn validate_cursor_and_desired(
    center: i128,
    desired: f64,
    previous_anchor: Option<f64>,
) -> Result<(), Error> {
    let valid_position = |value: f64| value.is_finite() && value.abs() <= MAX_ANALYSIS_POSITION;
    if center.unsigned_abs() > u128::from(MAX_STREAMED_OUTPUT_FRAMES) + 38_400
        || !valid_position(desired)
        || previous_anchor.is_some_and(|value| !valid_position(value))
    {
        return Err(Error::Invalid("invalid granular analysis parameters"));
    }
    Ok(())
}

/// Parameters for one Tones or Texture grain's control-side analysis.
/// Positions are unwrapped region-relative source frames; `previous_anchor`
/// must be the prior grain's committed result. The caller owns this state.
#[derive(Clone, Copy, Debug)]
pub struct GrainAnalysis {
    pub sample_rate: u32,
    pub mode: Mode,
    pub pitch_cents: i16,
    pub center: i128,
    pub desired: f64,
    pub previous_anchor: Option<f64>,
    pub grain_index: u64,
    pub reference_channel: usize,
}

/// A grain's source anchor and window length, and analysis work charged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GrainDecision {
    pub anchor: f64,
    pub length: usize,
    pub work_units: u64,
}

/// Analyze a single grain using source samples resolved by the caller.
///
/// The reader receives unwrapped integral region-relative frame positions and
/// must apply the source's phase, looping, gain and out-of-region silence, just
/// as the resident input does. It should use preloaded bounded windows; this
/// function may request the same position repeatedly and performs no I/O itself.
/// It requests at most 167,552 frames per grain; cancellation is checked at
/// analysis phase boundaries, not between individual sample requests. A reader
/// may use a bounded demand-filled cache instead of preloading all windows.
/// The reader error type must accept warp errors; source errors are returned
/// unchanged so callers can retain their specific I/O or custody context.
/// A reader error or cancellation returns no decision, though reader side effects
/// are not rolled back. Construction and analysis belong on a control worker,
/// never the audio callback. Source identity and custody remain with the caller.
pub fn analyze_grain<E: From<Error>>(
    input: GrainAnalysis,
    read: &mut impl FnMut(i128) -> Result<[f64; 2], E>,
    cancel: &mut dyn FnMut() -> bool,
) -> Result<GrainDecision, E> {
    let spec = GranularWindowSpec::from_mode(input.mode, input.sample_rate).map_err(E::from)?;
    if !crate::is_supported_warp_sample_rate(input.sample_rate) || input.reference_channel > 1 {
        return Err(Error::Invalid("invalid granular analysis parameters").into());
    }
    let pitch = pitch_ratio(input.pitch_cents).map_err(E::from)?;
    validate_cursor_and_desired(input.center, input.desired, input.previous_anchor)
        .map_err(E::from)?;
    let params = GranularParams {
        sample_rate: input.sample_rate,
        spec,
        pitch,
        reference_channel: input.reference_channel,
    };
    let cursor = GrainCursor {
        center: input.center,
        index: input.grain_index,
        previous: input.previous_anchor,
        ready_end: 0,
    };
    let mut work = Work {
        cancel,
        used: 0,
        limit: MAX_WORK_UNITS,
        scratch: 0,
        base_scratch: 0,
        resampler: Resampler::V1,
    };
    work.check(0).map_err(E::from)?;
    let (anchor, length) = analyze_with_work(params, cursor, input.desired, read, &mut work)?;
    Ok(GrainDecision {
        anchor,
        length,
        work_units: work.used,
    })
}

pub(super) fn analyze_with_work<E: From<Error>>(
    params: GranularParams,
    cursor: GrainCursor,
    desired: f64,
    read: &mut impl FnMut(i128) -> Result<[f64; 2], E>,
    work: &mut Work<'_>,
) -> Result<(f64, usize), E> {
    let (nominal, hop) = (params.spec.nominal, params.spec.hop);
    if let Some((fluctuation, seed)) = params.spec.texture {
        let random = (hash(seed ^ cursor.index) >> 11) as f64 / ((1_u64 << 53) as f64) * 2.0 - 1.0;
        let desired = desired + random * f64::from(fluctuation) / 100.0 * nominal as f64 * 0.5;
        let anchor = if let Some(previous) = cursor.previous {
            similarity_anchor(
                AnchorSearch {
                    sample_rate: params.sample_rate,
                    desired,
                    expected: previous + params.pitch * hop as f64,
                    channel: params.reference_channel,
                    window: nominal,
                },
                read,
                work,
            )?
        } else {
            desired
        };
        Ok((anchor, nominal))
    } else if let Some(measured) = period(
        params.sample_rate,
        read,
        desired,
        params.reference_channel,
        work,
    )? {
        let correction = (params.pitch * cursor.center as f64 - desired + measured * 0.5)
            .rem_euclid(measured)
            - measured * 0.5;
        let length = (measured * (nominal as f64 / measured).round().max(2.0))
            .round()
            .clamp(nominal as f64 * 0.5, nominal as f64 * 2.0) as usize;
        Ok((desired + correction, length.max(2)))
    } else {
        let expected = cursor
            .previous
            .map_or(desired, |anchor| anchor + params.pitch * hop as f64);
        Ok((
            similarity_anchor(
                AnchorSearch {
                    sample_rate: params.sample_rate,
                    desired,
                    expected,
                    channel: params.reference_channel,
                    window: nominal,
                },
                read,
                work,
            )?,
            nominal,
        ))
    }
}
