//! Bandlimited pitch-shifted grain reconstruction and Hann windowing shared by
//! resident and sequential granular warp.

use super::{GrainDecision, ResidentSource};
use crate::resample::{Bandlimited, bank_bytes, f64_to_q32};
use crate::{
    Error, GranularOverlap, MAX_SCRATCH_BYTES, MAX_STREAMED_OUTPUT_FRAMES, MAX_WORK_UNITS, Q32,
    Resampler, V2_MAX_TAPS, Work,
};

/// Convert validated pitch cents (`-4800..=4800`) to a linear resampling ratio.
pub(crate) fn pitch_ratio(pitch_cents: i16) -> Result<f64, Error> {
    if !(-4_800..=4_800).contains(&pitch_cents) {
        return Err(Error::Invalid("invalid granular pitch"));
    }
    Ok(2.0_f64.powf(f64::from(pitch_cents) / 1_200.0))
}

/// Periodic-resync quadrature stepper evaluating `0.5 - 0.5 * cos(TAU * i / denom)`
/// without per-sample `cos()` calls.
pub(crate) struct HannStepper {
    denom: f64,
    step_sin: f64,
    step_cos: f64,
    sin: f64,
    cos: f64,
    index: usize,
    steps_since_sync: u32,
}

impl HannStepper {
    const RESYNC_PERIOD: u32 = 256;

    #[inline]
    pub(crate) fn new(start_index: usize, denom: f64) -> Self {
        let (sin, cos) = if start_index == 0 {
            (0.0, 1.0)
        } else {
            (std::f64::consts::TAU * start_index as f64 / denom).sin_cos()
        };
        let (step_sin, step_cos) = (std::f64::consts::TAU / denom).sin_cos();
        Self {
            denom,
            step_sin,
            step_cos,
            sin,
            cos,
            index: start_index,
            steps_since_sync: 0,
        }
    }

    #[inline(always)]
    pub(crate) fn next_weight(&mut self) -> f64 {
        let weight = 0.5 - 0.5 * self.cos;
        self.index += 1;
        self.steps_since_sync += 1;
        if self.steps_since_sync >= Self::RESYNC_PERIOD {
            self.steps_since_sync = 0;
            let (s, c) = (std::f64::consts::TAU * self.index as f64 / self.denom).sin_cos();
            self.sin = s;
            self.cos = c;
        } else {
            let next_sin = self.sin * self.step_cos + self.cos * self.step_sin;
            let next_cos = self.cos * self.step_cos - self.sin * self.step_sin;
            self.sin = next_sin;
            self.cos = next_cos;
        }
        weight
    }
}

/// Optional reusable Hann window buffer bounded by the granular scratch ceiling.
pub(super) struct HannWindowCache {
    values: Option<Vec<f64>>,
}

impl HannWindowCache {
    pub(super) fn try_new(max_window_len: usize, fits: impl Fn(usize) -> bool) -> Self {
        let values = max_window_len
            .checked_mul(std::mem::size_of::<f64>())
            .filter(|&bytes| fits(bytes))
            .and_then(|_| {
                let mut buf = Vec::new();
                buf.try_reserve_exact(max_window_len).ok()?;
                Some(buf)
            });
        Self { values }
    }

    pub(super) fn allocated_bytes(&self) -> usize {
        self.values
            .as_ref()
            .and_then(|buf| buf.capacity().checked_mul(std::mem::size_of::<f64>()))
            .unwrap_or(0)
    }

    pub(super) fn window_for(&mut self, length: usize) -> Option<&[f64]> {
        let buf = self.values.as_mut()?;
        if length < 2 || length > buf.capacity() {
            return None;
        }
        if buf.len() != length {
            buf.clear();
            let mut hann = HannStepper::new(0, (length - 1) as f64);
            for _ in 0..length {
                buf.push(hann.next_weight());
            }
        }
        Some(buf.as_slice())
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
        let pitch = pitch_ratio(pitch_cents)?;
        let mut work = Work {
            cancel,
            used: 0,
            limit: MAX_WORK_UNITS,
            scratch: 0,
            base_scratch: 0,
            resampler,
        };
        work.check(0)?;
        Self::with_work(pitch, &mut work)
    }

    pub(super) fn with_work(pitch: f64, work: &mut Work<'_>) -> Result<Self, Error> {
        Ok(Self {
            bank: Bandlimited::new(pitch, work)?,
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
        let first = center - (length / 2) as i128;
        let rel_base = (first - center) as i64;
        overlap.try_add_contiguous_batch4(
            first,
            length,
            None,
            |offset| {
                if offset > 0 && offset.is_multiple_of(1_024) && cancel() {
                    return Err(Error::Cancelled);
                }
                Ok(())
            },
            |offset| {
                let off = rel_base + offset as i64;
                let positions_q32 = [
                    f64_to_q32(anchor + off as f64 * self.pitch),
                    f64_to_q32(anchor + (off + 1) as f64 * self.pitch),
                    f64_to_q32(anchor + (off + 2) as f64 * self.pitch),
                    f64_to_q32(anchor + (off + 3) as f64 * self.pitch),
                ];
                self.bank
                    .sample_batch4_slice_f64(positions_q32, source_start, source)
                    .ok_or(Error::Invalid("granular source window missed a filter tap"))
            },
            |offset| {
                let position = anchor + (rel_base + offset as i64) as f64 * self.pitch;
                self.bank
                    .sample_slice_f64(f64_to_q32(position), source_start, source)
                    .ok_or(Error::Invalid("granular source window missed a filter tap"))
            },
        )
    }

    pub(super) fn add_resident_grain(
        &self,
        center: i128,
        decision: GrainDecision,
        source: &mut ResidentSource<'_>,
        window: Option<&[f64]>,
        overlap: &mut GranularOverlap,
    ) -> Result<(), Error> {
        let GrainDecision { anchor, length, .. } = decision;
        if !source.input.envelope.is_empty()
            && let Some(cache) = source.frame_cache.as_mut()
        {
            synthesize_with_window(
                center,
                anchor,
                length,
                self.pitch,
                window,
                overlap,
                |position| Ok(self.bank.sample_float_cached(position, cache)),
            )
        } else {
            let input = source.input;
            let first = center - (length / 2) as i128;
            let rel_base = (first - center) as i64;
            overlap.add_contiguous_batch4(
                first,
                length,
                window,
                |offset| {
                    let off = rel_base + offset as i64;
                    let positions = [
                        anchor + off as f64 * self.pitch,
                        anchor + (off + 1) as f64 * self.pitch,
                        anchor + (off + 2) as f64 * self.pitch,
                        anchor + (off + 3) as f64 * self.pitch,
                    ];
                    self.bank.sample_batch4_float(input, positions)
                },
                |offset| {
                    let position = anchor + (rel_base + offset as i64) as f64 * self.pitch;
                    self.bank.sample_float(input, position)
                },
            )
        }
    }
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
    let mut hann = window.is_none().then(|| {
        let denom = length.saturating_sub(1).max(1) as f64;
        HannStepper::new(0, denom)
    });
    overlap.add_contiguous(first, length, |offset| {
        let frame = first + offset as i128;
        let w = match (window, hann.as_mut()) {
            (Some(buf), _) => buf[offset],
            (None, Some(stepper)) => stepper.next_weight(),
            (None, None) => 0.0,
        };
        let position = anchor + (frame - center) as f64 * pitch;
        Ok((sample(position)?, w))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hann_window_cache_rejects_lengths_below_two_and_matches_exact_hann() {
        let mut cache = HannWindowCache::try_new(1024, |_| true);
        assert!(cache.window_for(0).is_none());
        assert!(cache.window_for(1).is_none());

        let w2 = cache.window_for(2).expect("length 2 is valid");
        assert_eq!(w2.len(), 2);
        assert!(w2[0].abs() < 1e-15);
        assert!(w2[1].abs() < 1e-15);

        let len = 1024;
        let cached = cache.window_for(len).expect("length 1024 fits");
        let denom = (len - 1) as f64;
        let mut max_err = 0.0_f64;
        for (i, &w) in cached.iter().enumerate() {
            let exact = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / denom).cos();
            max_err = max_err.max((w - exact).abs());
        }
        assert!(max_err < 1e-12, "max HannStepper error {max_err}");
    }
}
