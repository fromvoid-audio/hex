//! Pitch-synchronous and deterministic textured granulation. Beats owns its plan.
use super::{
    resample::{Bandlimited, FrameCache, bank_bytes},
    *,
};

fn hash(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e3779b97f4a7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
    value ^ (value >> 31)
}
const PERIOD_WIDTH: usize = 256;
const MAX_PERIOD_LAG: usize = 200;
const PERIOD_SCRATCH_BYTES: usize = (MAX_PERIOD_LAG + 2 + PERIOD_WIDTH + MAX_PERIOD_LAG) * 8;

fn period<E: From<Error>>(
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
    // retaining the original correlation order and work charge. Nothing is
    // reused across grains or source-validation calls.
    let mut samples = [0.0_f64; PERIOD_WIDTH + MAX_PERIOD_LAG];
    for (index, sample) in samples.iter_mut().take(width + maximum).enumerate() {
        let at = center + (index as i128 - maximum as i128 - width as i128 / 2) * step;
        *sample = read(at)?[channel];
    }
    let x_slice: &[f64; PERIOD_WIDTH] = match samples[maximum..maximum + width].try_into() {
        Ok(arr) => arr,
        Err(_) => return Ok(None),
    };
    let mut xx = 0.0;
    for &x in x_slice {
        xx += x * x;
    }
    let mut selected = None;
    let mut lag = minimum;
    let mut next_check = minimum + 1;
    while lag <= maximum {
        if lag + 3 <= maximum {
            let y0: &[f64; PERIOD_WIDTH] =
                match samples[maximum - lag..maximum - lag + PERIOD_WIDTH].try_into() {
                    Ok(arr) => arr,
                    Err(_) => break,
                };
            let y1: &[f64; PERIOD_WIDTH] =
                match samples[maximum - (lag + 1)..maximum - (lag + 1) + PERIOD_WIDTH].try_into() {
                    Ok(arr) => arr,
                    Err(_) => break,
                };
            let y2: &[f64; PERIOD_WIDTH] =
                match samples[maximum - (lag + 2)..maximum - (lag + 2) + PERIOD_WIDTH].try_into() {
                    Ok(arr) => arr,
                    Err(_) => break,
                };
            let y3: &[f64; PERIOD_WIDTH] =
                match samples[maximum - (lag + 3)..maximum - (lag + 3) + PERIOD_WIDTH].try_into() {
                    Ok(arr) => arr,
                    Err(_) => break,
                };
            let mut xy0 = 0.0;
            let mut yy0 = 0.0;
            let mut xy1 = 0.0;
            let mut yy1 = 0.0;
            let mut xy2 = 0.0;
            let mut yy2 = 0.0;
            let mut xy3 = 0.0;
            let mut yy3 = 0.0;
            for k in 0..PERIOD_WIDTH {
                let x = x_slice[k];
                let v0 = y0[k];
                xy0 += x * v0;
                yy0 += v0 * v0;
                let v1 = y1[k];
                xy1 += x * v1;
                yy1 += v1 * v1;
                let v2 = y2[k];
                xy2 += x * v2;
                yy2 += v2 * v2;
                let v3 = y3[k];
                xy3 += x * v3;
                yy3 += v3 * v3;
            }
            for (offset, (xy, yy)) in [(xy0, yy0), (xy1, yy1), (xy2, yy2), (xy3, yy3)]
                .into_iter()
                .enumerate()
            {
                correlations[lag + offset] = if xx * yy > 1e-20 {
                    xy / (xx * yy).sqrt()
                } else {
                    0.0
                };
            }
            let computed_max = lag + 3;
            while next_check < computed_max && next_check < maximum {
                if correlations[next_check] > 0.75
                    && correlations[next_check] >= correlations[next_check - 1]
                    && correlations[next_check] > correlations[next_check + 1]
                {
                    selected = Some(next_check);
                    break;
                }
                next_check += 1;
            }
            if selected.is_some() {
                break;
            }
            lag += 4;
        } else {
            let y_slice = &samples[maximum - lag..maximum - lag + width];
            let mut xy = 0.0;
            let mut yy = 0.0;
            for (&x, &y) in x_slice.iter().zip(y_slice) {
                xy += x * y;
                yy += y * y;
            }
            correlations[lag] = if xx * yy > 1e-20 {
                xy / (xx * yy).sqrt()
            } else {
                0.0
            };
            while next_check < lag && next_check < maximum {
                if correlations[next_check] > 0.75
                    && correlations[next_check] >= correlations[next_check - 1]
                    && correlations[next_check] > correlations[next_check + 1]
                {
                    selected = Some(next_check);
                    break;
                }
                next_check += 1;
            }
            if selected.is_some() {
                break;
            }
            lag += 1;
        }
    }
    if selected.is_none() {
        while next_check < maximum {
            if correlations[next_check] > 0.75
                && correlations[next_check] >= correlations[next_check - 1]
                && correlations[next_check] > correlations[next_check + 1]
            {
                selected = Some(next_check);
                break;
            }
            next_check += 1;
        }
    }
    let Some(lag) = selected else { return Ok(None) };
    let left = correlations[lag - 1];
    let middle = correlations[lag];
    let right = correlations[lag + 1];
    let denominator = left - 2.0 * middle + right;
    let adjustment = if denominator.abs() > 1e-12 {
        (0.5 * (left - right) / denominator).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    Ok(Some((lag as f64 + adjustment) * step as f64))
}
fn similarity_anchor<E: From<Error>>(
    sample_rate: u32,
    read: &mut impl FnMut(i128) -> Result<[f64; 2], E>,
    desired: f64,
    expected: f64,
    channel: usize,
    window: usize,
    work: &mut Work<'_>,
) -> Result<f64, E> {
    let range = (window / 4).min(256) as i64;
    let step = (sample_rate / 8_000).max(1) as i64;
    let mut best = desired;
    let mut score = f64::NEG_INFINITY;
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
            let x0: &[f64; 64] = match x_samples[step_idx..step_idx + 64].try_into() {
                Ok(arr) => arr,
                Err(_) => break,
            };
            let x1: &[f64; 64] = match x_samples[step_idx + 1..step_idx + 65].try_into() {
                Ok(arr) => arr,
                Err(_) => break,
            };
            let x2: &[f64; 64] = match x_samples[step_idx + 2..step_idx + 66].try_into() {
                Ok(arr) => arr,
                Err(_) => break,
            };
            let x3: &[f64; 64] = match x_samples[step_idx + 3..step_idx + 67].try_into() {
                Ok(arr) => arr,
                Err(_) => break,
            };
            let mut xy0 = 0.0;
            let mut xx0 = 0.0;
            let mut xy1 = 0.0;
            let mut xx1 = 0.0;
            let mut xy2 = 0.0;
            let mut xx2 = 0.0;
            let mut xy3 = 0.0;
            let mut xx3 = 0.0;
            for k in 0..64 {
                let y = expected_samples[k];
                let v0 = x0[k];
                xy0 += v0 * y;
                xx0 += v0 * v0;
                let v1 = x1[k];
                xy1 += v1 * y;
                xx1 += v1 * v1;
                let v2 = x2[k];
                xy2 += v2 * y;
                xx2 += v2 * v2;
                let v3 = x3[k];
                xy3 += v3 * y;
                xx3 += v3 * v3;
            }
            for (k, (xy, xx)) in [(xy0, xx0), (xy1, xx1), (xy2, xx2), (xy3, xx3)]
                .into_iter()
                .enumerate()
            {
                let idx = step_idx + k;
                let offset = -range + idx as i64 * step;
                let candidate = desired + offset as f64;
                let correlation = if xx * yy > 1e-20 {
                    xy / (xx * yy).sqrt()
                } else {
                    -1.0
                };
                let penalty = offset.unsigned_abs() as f64 * 1e-7;
                if correlation - penalty > score {
                    score = correlation - penalty;
                    best = candidate;
                }
            }
            step_idx += 4;
        }
        while step_idx < steps {
            let offset = -range + step_idx as i64 * step;
            let candidate = desired + offset as f64;
            let mut xy = 0.0;
            let mut xx = 0.0;
            for (&x, &y) in x_samples[step_idx..step_idx + 64]
                .iter()
                .zip(&expected_samples)
            {
                xy += x * y;
                xx += x * x;
            }
            let correlation = if xx * yy > 1e-20 {
                xy / (xx * yy).sqrt()
            } else {
                -1.0
            };
            let penalty = offset.unsigned_abs() as f64 * 1e-7;
            if correlation - penalty > score {
                score = correlation - penalty;
                best = candidate;
            }
            step_idx += 1;
        }
        return Ok(best);
    }
    for offset in (-range..=range).step_by(step as usize) {
        let candidate = desired + offset as f64;
        let candidate_center = candidate.round() as i128;
        let mut xy = 0.0;
        let mut xx = 0.0;
        for (i, &y) in expected_samples.iter().enumerate() {
            let delta = (i as i128 - 32) * i128::from(step);
            let x = read(candidate_center + delta)?[channel];
            xy += x * y;
            xx += x * x;
        }
        let correlation = if xx * yy > 1e-20 {
            xy / (xx * yy).sqrt()
        } else {
            -1.0
        };
        let penalty = offset.unsigned_abs() as f64 * 1e-7;
        if correlation - penalty > score {
            score = correlation - penalty;
            best = candidate;
        }
    }
    Ok(best)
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
    let (grain_ms, texture) = match input.mode {
        Mode::Tones { grain_ms } if (8..=200).contains(&grain_ms) => (grain_ms, None),
        Mode::Texture {
            grain_ms,
            fluctuation,
            seed,
        } if (8..=200).contains(&grain_ms) && fluctuation <= 100 => {
            (grain_ms, Some((fluctuation, seed)))
        }
        _ => return Err(Error::Invalid("invalid granular analysis mode").into()),
    };
    // Map metadata is bounded to 2^40 source frames; allow room for
    // extrapolated edge grains and preceding anchors without float saturation.
    let valid_position = |value: f64| value.is_finite() && value.abs() <= (1_u64 << 42) as f64;
    if !(8_000..=192_000).contains(&input.sample_rate)
        || !(-4_800..=4_800).contains(&input.pitch_cents)
        || input.center.unsigned_abs() > u128::from(MAX_STREAMED_OUTPUT_FRAMES) + 38_400
        || !valid_position(input.desired)
        || input
            .previous_anchor
            .is_some_and(|value| !valid_position(value))
        || input.reference_channel > 1
    {
        return Err(Error::Invalid("invalid granular analysis parameters").into());
    }
    let nominal = (u64::from(input.sample_rate) * u64::from(grain_ms) / 1_000).max(16) as usize;
    let pitch = 2.0_f64.powf(f64::from(input.pitch_cents) / 1_200.0);
    let mut work = Work {
        cancel,
        used: 0,
        limit: MAX_WORK_UNITS,
        scratch: 0,
        base_scratch: 0,
        resampler: Resampler::V1,
    };
    work.check(0).map_err(E::from)?;
    let (anchor, length) = analyze(
        input.sample_rate,
        nominal,
        texture,
        pitch,
        input.center,
        input.desired,
        input.previous_anchor,
        input.grain_index,
        input.reference_channel,
        read,
        &mut work,
    )?;
    Ok(GrainDecision {
        anchor,
        length,
        work_units: work.used,
    })
}

#[allow(clippy::too_many_arguments)]
fn analyze<E: From<Error>>(
    sample_rate: u32,
    nominal: usize,
    texture: Option<(u8, u64)>,
    pitch: f64,
    center: i128,
    desired: f64,
    previous: Option<f64>,
    grain_index: u64,
    channel: usize,
    read: &mut impl FnMut(i128) -> Result<[f64; 2], E>,
    work: &mut Work<'_>,
) -> Result<(f64, usize), E> {
    let hop = (nominal / 4).max(1);
    if let Some((fluctuation, seed)) = texture {
        let random = (hash(seed ^ grain_index) >> 11) as f64 / ((1_u64 << 53) as f64) * 2.0 - 1.0;
        let desired = desired + random * f64::from(fluctuation) / 100.0 * nominal as f64 * 0.5;
        let anchor = if let Some(previous) = previous {
            similarity_anchor(
                sample_rate,
                read,
                desired,
                previous + pitch * hop as f64,
                channel,
                nominal,
                work,
            )?
        } else {
            desired
        };
        Ok((anchor, nominal))
    } else if let Some(period) = period(sample_rate, read, desired, channel, work)? {
        let correction =
            (pitch * center as f64 - desired + period * 0.5).rem_euclid(period) - period * 0.5;
        let length = (period * (nominal as f64 / period).round().max(2.0))
            .round()
            .clamp(nominal as f64 * 0.5, nominal as f64 * 2.0) as usize;
        Ok((desired + correction, length.max(2)))
    } else {
        let expected = previous.map_or(desired, |anchor: f64| anchor + pitch * hop as f64);
        Ok((
            similarity_anchor(sample_rate, read, desired, expected, channel, nominal, work)?,
            nominal,
        ))
    }
}
/// Prepared, versioned granular reconstruction for one bounded source window.
///
/// The caller resolves each requested logical position with its own source phase,
/// loop, gain and out-of-region silence. This owns a filter bank, not PCM or source
/// identity. Construction and rendering are control/worker operations.
pub struct GrainSynthesis {
    bank: Bandlimited,
    pitch: f64,
}

impl GrainSynthesis {
    /// Prepare the same pitch filter used by the resident granular renderer.
    pub fn new(
        pitch_cents: i16,
        resampler: Resampler,
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<Self, Error> {
        if !(-4_800..=4_800).contains(&pitch_cents) {
            return Err(Error::Invalid("invalid granular synthesis pitch"));
        }
        let pitch = 2.0_f64.powf(f64::from(pitch_cents) / 1_200.0);
        let mut work = Work {
            cancel,
            used: 0,
            limit: MAX_WORK_UNITS,
            scratch: 0,
            base_scratch: 0,
            resampler,
        };
        work.check(0)?;
        Ok(Self {
            bank: Bandlimited::new(pitch, &mut work)?,
            pitch,
        })
    }

    /// Requested filter payload; compare actual retained capacity before admission.
    pub const fn filter_reservation_bytes(resampler: Resampler) -> usize {
        bank_bytes(resampler)
    }

    /// Actual retained filter allocation, for worker memory accounting.
    pub fn filter_backing_bytes(&self) -> Option<usize> {
        self.bank.backing_bytes()
    }

    /// Conservative half-open unwrapped logical source interval for one grain.
    /// The interval contains all taps of either versioned filter and is bounded
    /// by the 32 MiB scratch ceiling when represented as `[f64; 2]` frames.
    /// The caller must also reserve the filter, overlap and other worker memory.
    pub fn required_source_range(
        &self,
        anchor: f64,
        length: usize,
    ) -> Result<std::ops::Range<i128>, Error> {
        if !anchor.is_finite()
            || anchor.abs() > (1_u64 << 43) as f64
            || !(2..=76_800).contains(&length)
        {
            return Err(Error::Invalid("invalid granular synthesis window"));
        }
        let first_position = anchor + (-(length as i128 / 2)) as f64 * self.pitch;
        let last_position = anchor + (length as i128 - 1 - length as i128 / 2) as f64 * self.pitch;
        let first = ((first_position * Q32 as f64).round() as i128).div_euclid(Q32);
        let last = ((last_position * Q32 as f64).round() as i128).div_euclid(Q32);
        let start = first - (V2_MAX_TAPS as i128 / 2) - 1;
        let end = last + (V2_MAX_TAPS as i128 / 2) + 2;
        let frames = usize::try_from(end - start).map_err(|_| Error::ScratchLimit)?;
        if frames
            .checked_mul(std::mem::size_of::<[f64; 2]>())
            .is_none_or(|bytes| bytes > MAX_SCRATCH_BYTES)
        {
            return Err(Error::ScratchLimit);
        }
        Ok(start..end)
    }

    /// Accumulate one grain from exactly the requested source interval.
    ///
    /// The caller must supply a matching analyzed decision and source; no source
    /// identity is inferred from positions or samples. Cancellation is checked
    /// before the grain and at most every 1,024 reconstructed frames. One grain
    /// performs at most 76,800 reconstructions of at most 512 taps; the caller
    /// owns aggregate work admission. On any error after accumulation starts,
    /// the overlap may be partially changed and must be discarded, not retried.
    pub fn add_grain(
        &self,
        center: i128,
        decision: GrainDecision,
        source_start: i128,
        source: &[[f64; 2]],
        overlap: &mut GranularOverlap,
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<(), Error> {
        let GrainDecision { anchor, length, .. } = decision;
        let range = self.required_source_range(anchor, length)?;
        if center.unsigned_abs() > u128::from(MAX_STREAMED_OUTPUT_FRAMES) + 38_400
            || source_start != range.start
            || usize::try_from(range.end - range.start).ok() != Some(source.len())
        {
            return Err(Error::Invalid("incomplete granular source window"));
        }
        if cancel() {
            return Err(Error::Cancelled);
        }
        let mut produced = 0_usize;
        synthesize(center, anchor, length, self.pitch, overlap, |position| {
            if produced > 0 && produced.is_multiple_of(1_024) && cancel() {
                return Err(Error::Cancelled);
            }
            produced += 1;
            let Some(sample) = self.bank.sample_slice_f64(
                (position * Q32 as f64).round() as i128,
                source_start,
                source,
            ) else {
                return Err(Error::Invalid("granular source window missed a filter tap"));
            };
            Ok(sample)
        })
    }
}

fn fill_hann_window(length: usize, values: &mut Vec<f64>) {
    values.clear();
    let denom = (length - 1) as f64;
    for offset in 0..length {
        values.push(0.5 - 0.5 * (2.0 * std::f64::consts::PI * offset as f64 / denom).cos());
    }
}

fn synthesize(
    center: i128,
    anchor: f64,
    length: usize,
    pitch: f64,
    overlap: &mut GranularOverlap,
    sample: impl FnMut(f64) -> Result<[f64; 2], Error>,
) -> Result<(), Error> {
    synthesize_with_window(center, anchor, length, pitch, None, overlap, sample)
}

fn synthesize_with_window(
    center: i128,
    anchor: f64,
    length: usize,
    pitch: f64,
    window: Option<&[f64]>,
    overlap: &mut GranularOverlap,
    mut sample: impl FnMut(f64) -> Result<[f64; 2], Error>,
) -> Result<(), Error> {
    let first = center - (length / 2) as i128;
    let denom = (length - 1) as f64;
    overlap.add_contiguous(first, length, |offset| {
        let frame = first + offset as i128;
        let w = match window {
            Some(buf) => buf[offset],
            None => 0.5 - 0.5 * (2.0 * std::f64::consts::PI * offset as f64 / denom).cos(),
        };
        let position = anchor + (frame - center) as f64 * pitch;
        Ok((sample(position)?, w))
    })
}

/// Validated grain-window geometry shared by resident [`grains`] and
/// bounded sequential [`crate::SequentialGranular`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct GranularWindowSpec {
    pub(crate) nominal: usize,
    pub(crate) hop: usize,
    pub(crate) ring: usize,
    pub(crate) texture: Option<(u8, u64)>,
}

impl GranularWindowSpec {
    pub(crate) fn from_mode(mode: Mode, sample_rate: u32) -> Result<Self, Error> {
        let (grain_ms, texture) = match mode {
            Mode::Tones { grain_ms } if (8..=200).contains(&grain_ms) => (grain_ms, None),
            Mode::Texture {
                grain_ms,
                fluctuation,
                seed,
            } if (8..=200).contains(&grain_ms) && fluctuation <= 100 => {
                (grain_ms, Some((fluctuation, seed)))
            }
            _ => return Err(Error::Invalid("invalid sequential granular mode")),
        };
        let nominal = (u64::from(sample_rate) * u64::from(grain_ms) / 1_000).max(16) as usize;
        let hop = (nominal / 4).max(1);
        let ring = nominal * 2 + hop + 4;
        Ok(Self {
            nominal,
            hop,
            ring,
            texture,
        })
    }
}

pub(super) fn grains(
    request: &Request<'_>,
    pitch: f64,
    work: &mut Work<'_>,
) -> Result<Vec<Frame>, Error> {
    let spec = GranularWindowSpec::from_mode(request.mode, request.input.sample_rate)?;
    let (nominal, hop, ring, texture) = (spec.nominal, spec.hop, spec.ring, spec.texture);
    let half_limit = nominal;
    let baseline_extra = bank_bytes(work.resampler) + PERIOD_SCRATCH_BYTES;
    let cache_fits = |bytes: usize| {
        ring.checked_mul(24)
            .and_then(|n| n.checked_add(baseline_extra))
            .and_then(|n| n.checked_add(work.base_scratch))
            .and_then(|n| n.checked_add(bytes))
            .is_some_and(|n| n <= MAX_SCRATCH_BYTES)
    };
    // The cache is optional: preserve admission and rendering when the original
    // scratch budget fits but the cache does not, or its allocation fails.
    let mut frame_cache = if cache_fits(FrameCache::minimum_bytes()) {
        FrameCache::try_new(request.input)
            .filter(|cache| cache.allocated_bytes().is_some_and(cache_fits))
    } else {
        None
    };
    let frame_cache_bytes = frame_cache
        .as_ref()
        .and_then(FrameCache::allocated_bytes)
        .unwrap_or(0);
    // Optional cached Hann window for repeated grain lengths (constant in Texture,
    // frequently repeated in Tones). Bounded to `2 * nominal` f64 entries and skipped
    // if it would exceed `MAX_SCRATCH_BYTES`.
    let max_window_len = nominal.saturating_mul(2).max(2);
    let mut window_cache: Option<Vec<f64>> = max_window_len
        .checked_mul(std::mem::size_of::<f64>())
        .and_then(|bytes| bytes.checked_add(frame_cache_bytes))
        .filter(|&bytes| cache_fits(bytes))
        .and_then(|_| {
            let mut buf = Vec::new();
            buf.try_reserve_exact(max_window_len).ok()?;
            Some(buf)
        });
    let window_cache_bytes = window_cache
        .as_ref()
        .and_then(|buf| buf.capacity().checked_mul(std::mem::size_of::<f64>()))
        .unwrap_or(0);
    let extra = baseline_extra + frame_cache_bytes + window_cache_bytes;
    let scratch = ring
        .checked_mul(24)
        .and_then(|bytes| bytes.checked_add(extra))
        .ok_or(Error::ScratchLimit)?;
    work.scratch(scratch)?;
    let mut output = buffer(request.output_frames, [0.0; 2])?;
    let mut accumulator = GranularOverlap::new(request.output_frames as u64, ring)?;
    let bank = Bandlimited::new(pitch, work)?;
    let channel = request.input.reference_channel()?;
    let fast_region = if request.input.envelope.is_empty() && !request.input.looping {
        request.input.frames.get(
            request.input.region_start as usize
                ..(request.input.region_start + request.input.region_length) as usize,
        )
    } else {
        None
    };
    let mut center = -(half_limit as i128);
    let mut grain_index = 0_u64;
    let mut previous = None;
    while center < (request.output_frames + half_limit) as i128 {
        let desired = request.map.position(center)?;
        let mut read = |position: i128| {
            if let Some(region) = fast_region {
                if position < 0 || position >= region.len() as i128 {
                    Ok::<_, Error>([0.0; 2])
                } else {
                    let f = region[position as usize];
                    Ok([f64::from(f[0]), f64::from(f[1])])
                }
            } else {
                Ok::<_, Error>(request.input.frame(position))
            }
        };
        let (anchor, length) = analyze(
            request.input.sample_rate,
            nominal,
            texture,
            pitch,
            center,
            desired,
            previous,
            grain_index,
            channel,
            &mut read,
            work,
        )?;
        work.check(length as u64 * 64)?;
        previous = Some(anchor);
        let cached_window = if let Some(buf) = window_cache.as_mut()
            && length <= buf.capacity()
        {
            if buf.len() != length {
                fill_hann_window(length, buf);
            }
            Some(buf.as_slice())
        } else {
            None
        };
        let first = center - (length / 2) as i128;
        if frame_cache.is_some() && !request.input.envelope.is_empty() {
            synthesize_with_window(
                center,
                anchor,
                length,
                pitch,
                cached_window,
                &mut accumulator,
                |position| {
                    Ok(match frame_cache.as_mut() {
                        Some(cache) => bank.sample_float_cached(position, cache),
                        None => bank.sample_float(request.input, position),
                    })
                },
            )?;
        } else {
            let rel_base = (first - center) as i64;
            accumulator.add_contiguous_batch4(
                first,
                length,
                cached_window,
                |offset| {
                    let off = rel_base + offset as i64;
                    let positions = [
                        anchor + off as f64 * pitch,
                        anchor + (off + 1) as f64 * pitch,
                        anchor + (off + 2) as f64 * pitch,
                        anchor + (off + 3) as f64 * pitch,
                    ];
                    bank.sample_batch4_float(request.input, positions)
                },
                |offset| {
                    let position = anchor + (rel_base + offset as i64) as f64 * pitch;
                    bank.sample_float(request.input, position)
                },
            )?;
        }
        center += hop as i128;
        grain_index = grain_index.wrapping_add(1);
        let finished = (center - half_limit as i128).max(0) as usize;
        drain_output(&mut accumulator, &mut output, finished)?;
    }
    let end = output.len();
    drain_output(&mut accumulator, &mut output, end)?;
    Ok(output)
}

fn drain_output(
    accumulator: &mut GranularOverlap,
    output: &mut [Frame],
    end: usize,
) -> Result<(), Error> {
    let start = usize::try_from(accumulator.position())
        .map_err(|_| Error::Invalid("granular output cursor overflow"))?;
    let end = end.min(output.len());
    if start >= end {
        return Ok(());
    }
    let destination = output
        .get_mut(start..end)
        .ok_or(Error::Invalid("granular output range is invalid"))?;
    accumulator.drain(destination)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_overlap_matches_existing_accumulator_sample_for_sample() {
        let mut cancel = || false;
        let mut work = Work {
            cancel: &mut cancel,
            used: 0,
            limit: MAX_WORK_UNITS,
            scratch: 0,
            base_scratch: 0,
            resampler: Resampler::V1,
        };
        let mut previous = Accumulator::new(1024, 64, &mut work, 0).unwrap();
        let mut bounded = GranularOverlap::new(1024, 64).unwrap();
        let mut output = [[0.0; 2]; 1024];
        for start in (0..1024).step_by(8) {
            for i in 0..32 {
                let frame = (start + i) as i128;
                let sample = [(frame as f64 * 0.017).sin(), (frame as f64 * 0.031).cos()];
                let weight = (i + 1) as f64 / 33.0;
                previous.add(frame, sample, weight).unwrap();
                bounded.add(frame, sample, weight).unwrap();
            }
            let end = (start + 8).min(output.len());
            previous.finish_until(end).unwrap();
            bounded.drain(&mut output[start..end]).unwrap();
        }
        assert_eq!(output.as_slice(), previous.finish().unwrap());
    }

    #[test]
    fn incremental_reference_matches_resident_loop_phase_and_gain() {
        let frames: Vec<_> = (0..8192)
            .map(|i| [(i as f32 * 0.021).sin(), (i as f32 * 0.037).cos() * 0.8])
            .collect();
        let envelope = [
            GainPoint {
                source_frame: 0,
                gain_q16: 32_768,
            },
            GainPoint {
                source_frame: 4000,
                gain_q16: 98_304,
            },
        ];
        for (length, looping, phase) in [(31, false, 0), (4096, false, 0), (8000, true, 97)] {
            let input = Input {
                frames: &frames,
                sample_rate: 16_000,
                region_start: 8,
                region_length: length,
                phase,
                looping,
                envelope: &envelope,
            };
            let count = length.min(4096);
            let stride = (length / count).max(1);
            let mut energy = [0.0; 2];
            for index in 0..count {
                let frame = input.frame(i128::from(index * stride));
                for channel in 0..2 {
                    energy[channel] += frame[channel] * frame[channel];
                }
            }
            assert_eq!(
                input.reference_channel().unwrap(),
                usize::from(energy[1] > energy[0])
            );
        }
    }

    #[test]
    #[ignore = "explicit optimized reference-scan and PCM profile"]
    fn reference_scan_and_granular_pcm_profile() {
        use std::hint::black_box;
        use std::time::Instant;
        let frames: Vec<_> = (0..8192)
            .map(|i| {
                [
                    (i as f32 * 0.021).sin() * 0.25,
                    (i as f32 * 0.037).cos() * 0.75,
                ]
            })
            .collect();
        let envelope = [
            GainPoint {
                source_frame: 0,
                gain_q16: 32_768,
            },
            GainPoint {
                source_frame: 4096,
                gain_q16: 65_536,
            },
        ];
        let input = Input {
            frames: &frames,
            sample_rate: 16_000,
            region_start: 8,
            region_length: 8000,
            phase: 97,
            looping: true,
            envelope: &envelope,
        };
        let map = TimeMap::new(
            vec![MapSegment {
                output_start: 0,
                output_end: 1024,
                source_start_q32: 0,
                source_end_q32: 768 * Q32,
            }],
            1024,
        )
        .unwrap();
        for law in [Resampler::V1, Resampler::V2] {
            for mode in [
                Mode::Tones { grain_ms: 8 },
                Mode::Texture {
                    grain_ms: 8,
                    fluctuation: 35,
                    seed: 42,
                },
            ] {
                let request = Request {
                    input,
                    map: &map,
                    output_frames: 1024,
                    pitch_cents: 300,
                    mode,
                    attacks: &[],
                };
                let mut samples = Vec::new();
                let mut pcm = Vec::new();
                for iteration in 0..8 {
                    let started = Instant::now();
                    pcm = render_with_resampler(&request, law, &mut || false)
                        .unwrap()
                        .frames;
                    if iteration >= 3 {
                        samples.push(started.elapsed().as_nanos());
                    }
                }
                samples.sort_unstable();
                let hash = pcm
                    .iter()
                    .flatten()
                    .fold(0xcbf29ce484222325u64, |h, sample| {
                        (h ^ u64::from(sample.to_bits())).wrapping_mul(0x100000001b3)
                    });
                eprintln!(
                    "granular_pcm law={law:?} mode={mode:?} frames=1024 warmup=3 samples=5 p50_ns={} hash={hash:016x}",
                    samples[2]
                );
            }
        }
        for _ in 0..5 {
            let start = Instant::now();
            for _ in 0..100 {
                black_box(input.reference_channel().unwrap());
            }
            eprintln!(
                "reference_scan rate=16000 region=8000 samples=4096 iterations=100 elapsed_ns={}",
                start.elapsed().as_nanos()
            );
        }
    }
    #[test]
    fn cache_falls_back_when_original_scratch_budget_is_full() {
        let frames: Vec<_> = (0..256)
            .map(|i| [i as f32 / 256.0, -(i as f32) / 256.0])
            .collect();
        let input = Input {
            frames: &frames,
            sample_rate: 8000,
            region_start: 0,
            region_length: 256,
            phase: 0,
            looping: false,
            envelope: &[],
        };
        let map = TimeMap::new(
            vec![MapSegment {
                output_start: 0,
                output_end: 256,
                source_start_q32: 0,
                source_end_q32: 256 * Q32,
            }],
            256,
        )
        .unwrap();
        let request = Request {
            attacks: &[],
            input,
            map: &map,
            output_frames: 256,
            pitch_cents: 0,
            mode: Mode::Texture {
                grain_ms: 20,
                fluctuation: 10,
                seed: 4,
            },
        };
        let baseline = (160 * 2 + 40 + 4) * 24 + bank_bytes(Resampler::V1) + PERIOD_SCRATCH_BYTES;
        let mut cancel = || false;
        let mut cached = Work {
            cancel: &mut cancel,
            used: 0,
            limit: MAX_WORK_UNITS,
            scratch: 0,
            base_scratch: 0,
            resampler: Resampler::V1,
        };
        let expected = grains(&request, 1.0, &mut cached).unwrap();
        let mut cancel = || false;
        let mut fallback = Work {
            cancel: &mut cancel,
            used: 0,
            limit: MAX_WORK_UNITS,
            scratch: 0,
            base_scratch: MAX_SCRATCH_BYTES - baseline,
            resampler: Resampler::V1,
        };
        let actual = grains(&request, 1.0, &mut fallback).unwrap();
        assert_eq!(actual, expected);
        assert_eq!(cached.used, fallback.used);
        assert_eq!(fallback.scratch, MAX_SCRATCH_BYTES);
    }
    #[test]
    fn period_analysis_tracks_pitch_without_cancelling_antiphase_stereo() {
        for (sample_rate, frequency) in [
            (8_000, 220.0),
            (16_000, 880.0),
            (48_000, 220.0),
            (192_000, 880.0),
        ] {
            let frames: Vec<_> = (0..4_000)
                .map(|i| {
                    let sample = (2.0 * std::f64::consts::PI * frequency * i as f64
                        / f64::from(sample_rate))
                    .sin() as f32;
                    [sample, -sample]
                })
                .collect();
            let input = Input {
                frames: &frames,
                sample_rate,
                region_start: 0,
                region_length: 4_000,
                phase: 0,
                looping: false,
                envelope: &[],
            };
            let mut cancel = || false;
            let mut work = Work {
                cancel: &mut cancel,
                used: 0,
                limit: MAX_WORK_UNITS,
                scratch: 0,
                base_scratch: 0,
                resampler: Resampler::V1,
            };
            let mut reads = 0;
            let measured = period(
                input.sample_rate,
                &mut |position| {
                    reads += 1;
                    Ok::<_, Error>(input.frame(position))
                },
                2_000.0,
                input.reference_channel().unwrap(),
                &mut work,
            )
            .unwrap()
            .unwrap();
            assert!((f64::from(sample_rate) / measured - frequency).abs() < frequency * 0.01);
            assert!(
                reads <= 456,
                "period analysis reread source samples: {reads}"
            );
        }
    }

    #[test]
    fn similarity_anchor_fast_path_matches_direct_oracle_and_bounds_reads() {
        let frames: Vec<_> = (0..4_000)
            .map(|i| {
                let l = (i as f64 * 0.043).sin() * 0.6 + (i as f64 * 0.131).cos() * 0.3;
                let r = (i as f64 * 0.029).cos() * 0.5;
                [l as f32, r as f32]
            })
            .collect();
        let input = Input {
            frames: &frames,
            sample_rate: 48_000,
            region_start: 0,
            region_length: 4_000,
            phase: 0,
            looping: false,
            envelope: &[],
        };
        let oracle = |desired: f64, expected: f64, window: usize, sample_rate: u32| -> f64 {
            let range = (window / 4).min(256) as i64;
            let step = (sample_rate / 8_000).max(1) as i64;
            let mut best = desired;
            let mut score = f64::NEG_INFINITY;
            for offset in (-range..=range).step_by(step as usize) {
                let candidate = desired + offset as f64;
                let mut xy = 0.0;
                let mut xx = 0.0;
                let mut yy = 0.0;
                for i in 0..64 {
                    let delta = (i as i128 - 32) * i128::from(step);
                    let x = input.frame(candidate.round() as i128 + delta)[0];
                    let y = input.frame(expected.round() as i128 + delta)[0];
                    xy += x * y;
                    xx += x * x;
                    yy += y * y;
                }
                let correlation = if xx * yy > 1e-20 {
                    xy / (xx * yy).sqrt()
                } else {
                    -1.0
                };
                let penalty = offset.unsigned_abs() as f64 * 1e-7;
                if correlation - penalty > score {
                    score = correlation - penalty;
                    best = candidate;
                }
            }
            best
        };
        // Cover positive fast path, sign-crossing half-integer fallback, and negative fast path.
        for (sample_rate, desired, expected, window, expect_bounded) in [
            (48_000, 1_500.5, 1_480.25, 1_920, true),
            (16_000, 1_200.25, 1_195.75, 640, true),
            (8_000, 900.5, 892.5, 1_024, true),
            (48_000, -0.5, 40.0, 1_920, false),
            (48_000, 100.5, 120.5, 1_920, false),
            (48_000, -400.5, 100.0, 1_920, true),
        ] {
            let mut cancel = || false;
            let mut work = Work {
                cancel: &mut cancel,
                used: 0,
                limit: MAX_WORK_UNITS,
                scratch: 0,
                base_scratch: 0,
                resampler: Resampler::V1,
            };
            let mut reads = 0usize;
            let actual = similarity_anchor(
                sample_rate,
                &mut |pos| {
                    reads += 1;
                    Ok::<_, Error>(input.frame(pos))
                },
                desired,
                expected,
                0,
                window,
                &mut work,
            )
            .unwrap();
            let expected_anchor = oracle(desired, expected, window, sample_rate);
            assert_eq!(
                actual.to_bits(),
                expected_anchor.to_bits(),
                "rate={sample_rate} desired={desired} expected={expected}"
            );
            if expect_bounded {
                let range = (window / 4).min(256) as i64;
                let step = (sample_rate / 8_000).max(1) as i64;
                let steps = (range * 2 / step + 1) as usize;
                assert_eq!(reads, 64 + steps + 63);
            }
        }
    }
}
