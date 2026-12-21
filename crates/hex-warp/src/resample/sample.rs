//! `Bandlimited` filter-bank construction, rate switching, and scalar/fallible sampling.

use super::super::*;
use super::tables::{build_v1_table_into, build_v2_table_into, unity_v1_table, unity_v2_table};
use super::{
    Bandlimited, FrameCache, PHASES, Resampler, TAPS, V2_BASE_TAPS, V2_MAX_TAPS, V2_STOPBAND_DB,
    bank_bytes, phase_and_blend, split_q32,
};

impl Bandlimited {
    pub(in crate::resample) fn active_taps(&self) -> usize {
        match self.resampler {
            Resampler::V1 => TAPS,
            Resampler::V2 => self.taps,
        }
    }

    pub(crate) fn backing_bytes(&self) -> Option<usize> {
        self.coefficients
            .capacity()
            .checked_mul(std::mem::size_of::<f64>())
    }

    pub(crate) fn new(rate: f64, work: &mut Work<'_>) -> Result<Self, Error> {
        let resampler = work.resampler;
        work.scratch(bank_bytes(resampler))?;
        let capacity = match resampler {
            Resampler::V1 => TAPS * PHASES,
            Resampler::V2 => V2_MAX_TAPS * (PHASES + 1),
        };
        let mut result = Self {
            coefficients: buffer(capacity, 0.0)?,
            rate: 0.0,
            resampler,
            taps: TAPS,
        };
        result.set_rate(rate, work)?;
        Ok(result)
    }

    pub(crate) fn set_rate(&mut self, rate: f64, work: &mut Work<'_>) -> Result<(), Error> {
        if !rate.is_finite() || rate <= 0.0 || rate > 128.0 {
            return Err(Error::Invalid("invalid resampling rate"));
        }
        if self.rate.to_bits() == rate.to_bits() {
            return Ok(());
        }
        // Both reconstruction laws use the same full-band coefficients for
        // every positive rate at or below unity. Keep the cancellation check
        // at a changed segment, but do not charge work for a rebuild we skip.
        if self.rate > 0.0 && self.rate <= 1.0 && rate <= 1.0 {
            work.check(0)?;
            self.rate = rate;
            return Ok(());
        }
        match self.resampler {
            Resampler::V1 => self.set_rate_v1(rate, work),
            Resampler::V2 => self.set_rate_v2(rate, work),
        }
    }

    fn set_rate_v1(&mut self, rate: f64, work: &mut Work<'_>) -> Result<(), Error> {
        work.check((TAPS * PHASES) as u64)?;
        self.rate = rate;
        if rate <= 1.0 {
            let table = unity_v1_table()?;
            self.coefficients[..TAPS * PHASES].copy_from_slice(table);
            return Ok(());
        }
        let cutoff = rate.recip().min(1.0);
        build_v1_table_into(&mut self.coefficients[..TAPS * PHASES], cutoff)
    }

    fn set_rate_v2(&mut self, rate: f64, work: &mut Work<'_>) -> Result<(), Error> {
        // Even length keeps the (taps/2 - 1) center convention of v1.
        let scaled = (V2_BASE_TAPS as f64 * rate.max(1.0)).ceil() as usize;
        let taps = (scaled.div_ceil(2) * 2).min(V2_MAX_TAPS);
        work.check((taps * (PHASES + 1)) as u64)?;
        if rate <= 1.0 {
            let table = unity_v2_table()?;
            self.coefficients[..taps * (PHASES + 1)].copy_from_slice(table);
            self.rate = rate;
            self.taps = taps;
            return Ok(());
        }
        let transition = (V2_STOPBAND_DB - 7.95) / (2.285 * taps as f64 * std::f64::consts::PI);
        let cutoff = rate.recip() - transition / 2.0;
        if cutoff.is_nan() || cutoff <= 0.0 {
            return Err(Error::Invalid("invalid resampling filter cutoff"));
        }
        build_v2_table_into(&mut self.coefficients[..taps * (PHASES + 1)], taps, cutoff)?;
        self.rate = rate;
        self.taps = taps;
        Ok(())
    }

    #[inline]
    fn dot_f32_slice(&self, phase: usize, blend: f64, frames: &[Frame]) -> [f64; 2] {
        let mut l = 0.0_f64;
        let mut r = 0.0_f64;
        match self.resampler {
            Resampler::V1 => {
                let frames: &[Frame; TAPS] = match frames.try_into() {
                    Ok(array) => array,
                    Err(_) => return [0.0, 0.0],
                };
                let coeffs: &[f64; TAPS] =
                    match self.coefficients[phase * TAPS..(phase + 1) * TAPS].try_into() {
                        Ok(array) => array,
                        Err(_) => return [0.0, 0.0],
                    };
                for i in 0..TAPS {
                    let coefficient = coeffs[i];
                    l += f64::from(frames[i][0]) * coefficient;
                    r += f64::from(frames[i][1]) * coefficient;
                }
            }
            Resampler::V2 => {
                let taps = self.taps;
                let frames = &frames[..taps];
                let low = &self.coefficients[phase * taps..(phase + 1) * taps];
                let high = &self.coefficients[(phase + 1) * taps..(phase + 2) * taps];
                for i in 0..taps {
                    let coefficient = low[i] + (high[i] - low[i]) * blend;
                    l += f64::from(frames[i][0]) * coefficient;
                    r += f64::from(frames[i][1]) * coefficient;
                }
            }
        }
        [l, r]
    }

    #[inline]
    fn dot_f64_slice(&self, phase: usize, blend: f64, frames: &[[f64; 2]]) -> [f64; 2] {
        let mut l = 0.0_f64;
        let mut r = 0.0_f64;
        match self.resampler {
            Resampler::V1 => {
                let frames: &[[f64; 2]; TAPS] = match frames.try_into() {
                    Ok(array) => array,
                    Err(_) => return [0.0, 0.0],
                };
                let coeffs: &[f64; TAPS] =
                    match self.coefficients[phase * TAPS..(phase + 1) * TAPS].try_into() {
                        Ok(array) => array,
                        Err(_) => return [0.0, 0.0],
                    };
                for i in 0..TAPS {
                    let coefficient = coeffs[i];
                    l += frames[i][0] * coefficient;
                    r += frames[i][1] * coefficient;
                }
            }
            Resampler::V2 => {
                let taps = self.taps;
                let frames = &frames[..taps];
                let low = &self.coefficients[phase * taps..(phase + 1) * taps];
                let high = &self.coefficients[(phase + 1) * taps..(phase + 2) * taps];
                for i in 0..taps {
                    let coefficient = low[i] + (high[i] - low[i]) * blend;
                    l += frames[i][0] * coefficient;
                    r += frames[i][1] * coefficient;
                }
            }
        }
        [l, r]
    }

    #[inline]
    pub(crate) fn sample_slice_f64(
        &self,
        position_q32: i128,
        source_start: i128,
        source: &[[f64; 2]],
    ) -> Option<[f64; 2]> {
        let (integer, fraction) = split_q32(position_q32);
        if fraction == 0 && self.rate <= 1.0 {
            let offset = integer.checked_sub(source_start)?;
            let index = usize::try_from(offset).ok()?;
            return source.get(index).copied();
        }
        let taps = self.active_taps();
        let first = integer - (taps / 2 - 1) as i128;
        let start = usize::try_from(first.checked_sub(source_start)?).ok()?;
        let slice = source.get(start..start.checked_add(taps)?)?;
        let (phase, blend) = phase_and_blend(fraction);
        Some(self.dot_f64_slice(phase, blend, slice))
    }

    #[inline]
    pub(super) fn sample_window_f32(
        &self,
        position_q32: i128,
        range_start: u64,
        range_end: u64,
        source: &[Frame],
    ) -> [f64; 2] {
        let (integer, fraction) = split_q32(position_q32);
        let start_i = i128::from(range_start);
        let end_i = i128::from(range_end);
        if fraction == 0 && self.rate <= 1.0 {
            if integer < start_i || integer >= end_i {
                return [0.0; 2];
            }
            let frame = source[(integer - start_i) as usize];
            return [f64::from(frame[0]), f64::from(frame[1])];
        }
        let taps = self.active_taps();
        let first = integer - (taps / 2 - 1) as i128;
        if first >= start_i && first + taps as i128 <= end_i {
            let offset = (first - start_i) as usize;
            let (phase, blend) = phase_and_blend(fraction);
            return self.dot_f32_slice(phase, blend, &source[offset..offset + taps]);
        }
        self.sample_with(position_q32, |at| {
            if at < start_i || at >= end_i {
                return [0.0; 2];
            }
            let frame = source[(at - start_i) as usize];
            [f64::from(frame[0]), f64::from(frame[1])]
        })
    }

    #[inline]
    pub(crate) fn sample(&self, input: Input<'_>, position_q32: i128) -> [f64; 2] {
        self.sample_interval(input, position_q32, None)
    }

    #[inline]
    pub(in crate::resample) fn sample_interval(
        &self,
        input: Input<'_>,
        position_q32: i128,
        interval: Option<(i128, i128)>,
    ) -> [f64; 2] {
        // A transient segment may not read the following attack through its
        // reconstruction filter, including during a tail wrap or reversal.
        let (integer, fraction) = split_q32(position_q32);
        if fraction == 0 && self.rate <= 1.0 {
            let at = interval.map_or(integer, |(start, end)| integer.clamp(start, end));
            return input.frame(at);
        }
        let taps = self.active_taps();
        let first = integer - (taps / 2 - 1) as i128;
        if input.envelope.is_empty()
            && interval.is_none_or(|(start, end)| first >= start && first + taps as i128 - 1 <= end)
            && let Some(slice) = input.contiguous_frames(first, taps)
        {
            let (phase, blend) = phase_and_blend(fraction);
            return self.dot_f32_slice(phase, blend, slice);
        }
        // A pitched clip can run past its source for many output blocks.
        // Keep the entire filter tail, including its last overlapping tap.
        if !input.looping
            && interval.is_none()
            && (first >= i128::from(input.region_length) || first + taps as i128 <= 0)
        {
            return [0.0; 2];
        }
        self.sample_with(position_q32, |at| {
            input.frame(interval.map_or(at, |(start, end)| at.clamp(start, end)))
        })
    }

    pub(crate) fn sample_with(
        &self,
        position_q32: i128,
        mut frame: impl FnMut(i128) -> [f64; 2],
    ) -> [f64; 2] {
        let (integer, fraction) = split_q32(position_q32);
        if fraction == 0 && self.rate <= 1.0 {
            return frame(integer);
        }
        let (phase, blend) = phase_and_blend(fraction);
        let mut result = [0.0; 2];
        match self.resampler {
            Resampler::V1 => {
                let coeffs = &self.coefficients[phase * TAPS..(phase + 1) * TAPS];
                let first = integer - (TAPS / 2 - 1) as i128;
                for (tap, &coefficient) in coeffs.iter().enumerate() {
                    let sample = frame(first + tap as i128);
                    result[0] += sample[0] * coefficient;
                    result[1] += sample[1] * coefficient;
                }
            }
            Resampler::V2 => {
                let taps = self.taps;
                let low = &self.coefficients[phase * taps..(phase + 1) * taps];
                let high = &self.coefficients[(phase + 1) * taps..(phase + 2) * taps];
                let first = integer - (taps / 2 - 1) as i128;
                for (tap, (&a, &b)) in low.iter().zip(high).enumerate() {
                    let sample = frame(first + tap as i128);
                    let coefficient = a + (b - a) * blend;
                    result[0] += sample[0] * coefficient;
                    result[1] += sample[1] * coefficient;
                }
            }
        }
        result
    }

    #[inline]
    pub(crate) fn sample_float(&self, input: Input<'_>, position: f64) -> [f64; 2] {
        self.sample(input, super::f64_to_q32(position))
    }

    pub(crate) fn sample_float_cached(
        &self,
        position: f64,
        cache: &mut FrameCache<'_>,
    ) -> [f64; 2] {
        self.sample_with(super::f64_to_q32(position), |at| cache.frame(at))
    }

    pub(crate) fn sample_segment(
        &self,
        input: Input<'_>,
        position: f64,
        start: i128,
        end: i128,
    ) -> [f64; 2] {
        self.sample_interval(input, super::f64_to_q32(position), Some((start, end)))
    }

    pub(crate) fn try_sample_with<E>(
        &self,
        position_q32: i128,
        mut frame: impl FnMut(i128) -> Result<[f64; 2], E>,
    ) -> Result<[f64; 2], E> {
        let (integer, fraction) = split_q32(position_q32);
        if fraction == 0 && self.rate <= 1.0 {
            return frame(integer);
        }
        let (phase, blend) = phase_and_blend(fraction);
        let mut result = [0.0; 2];
        match self.resampler {
            Resampler::V1 => {
                let coeffs = &self.coefficients[phase * TAPS..(phase + 1) * TAPS];
                let first = integer - (TAPS / 2 - 1) as i128;
                for (tap, &coefficient) in coeffs.iter().enumerate() {
                    let sample = frame(first + tap as i128)?;
                    result[0] += sample[0] * coefficient;
                    result[1] += sample[1] * coefficient;
                }
            }
            Resampler::V2 => {
                let taps = self.taps;
                let low = &self.coefficients[phase * taps..(phase + 1) * taps];
                let high = &self.coefficients[(phase + 1) * taps..(phase + 2) * taps];
                let first = integer - (taps / 2 - 1) as i128;
                for (tap, (&a, &b)) in low.iter().zip(high).enumerate() {
                    let sample = frame(first + tap as i128)?;
                    let coefficient = a + (b - a) * blend;
                    result[0] += sample[0] * coefficient;
                    result[1] += sample[1] * coefficient;
                }
            }
        }
        Ok(result)
    }

    pub(crate) fn try_sample_segment<E>(
        &self,
        position: f64,
        start: i128,
        end: i128,
        mut frame: impl FnMut(i128) -> Result<[f64; 2], E>,
    ) -> Result<[f64; 2], E> {
        let end = end.max(start);
        self.try_sample_with((position * Q32 as f64).round() as i128, |at| {
            frame(at.clamp(start, end))
        })
    }
}
