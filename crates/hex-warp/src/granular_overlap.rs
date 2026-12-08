//! Bounded overlap-normalization state for granular, beats, and spectral output.
use crate::granular::HannStepper;
use crate::{Error, Frame, MAX_SCRATCH_BYTES, MAX_STREAMED_OUTPUT_FRAMES, buffer, finite};

fn ring_backing_bytes(samples: &Vec<[f64; 2]>, weights: &Vec<f64>) -> Option<usize> {
    samples
        .capacity()
        .checked_mul(std::mem::size_of::<[f64; 2]>())?
        .checked_add(weights.capacity().checked_mul(std::mem::size_of::<f64>())?)
}

/// A fixed ring of granular contributions with sequential caller-owned output.
///
/// The caller decides when all contributions to a frame have arrived. Draining
/// too early commits silence or a partial sum. This owns no source or output PCM;
/// allocation and use belong on control/worker threads, not the audio callback.
#[derive(Debug)]
pub struct GranularOverlap {
    total: u64,
    cursor: u64,
    samples: Vec<[f64; 2]>,
    weights: Vec<f64>,
}

/// Private snapshot of the complete normalization ring, including undrained sums.
pub(super) struct OverlapCheckpoint {
    cursor: u64,
    samples: Vec<[f64; 2]>,
    weights: Vec<f64>,
}

impl OverlapCheckpoint {
    pub(super) fn position(&self) -> u64 {
        self.cursor
    }

    pub(super) fn backing_bytes(&self) -> Option<usize> {
        ring_backing_bytes(&self.samples, &self.weights)
    }
}

impl GranularOverlap {
    /// Allocate a nonempty ring within the granular scratch ceiling.
    pub fn new(total_frames: u64, ring_frames: usize) -> Result<Self, Error> {
        if total_frames == 0 || total_frames > MAX_STREAMED_OUTPUT_FRAMES || ring_frames == 0 {
            return Err(Error::Invalid("invalid granular overlap extent"));
        }
        let requested = ring_frames.checked_mul(24).ok_or(Error::ScratchLimit)?;
        if requested > MAX_SCRATCH_BYTES {
            return Err(Error::ScratchLimit);
        }
        let result = Self {
            total: total_frames,
            cursor: 0,
            samples: buffer(ring_frames, [0.0; 2])?,
            weights: buffer(ring_frames, 0.0)?,
        };
        if result
            .backing_bytes()
            .is_none_or(|bytes| bytes > MAX_SCRATCH_BYTES)
        {
            return Err(Error::ScratchLimit);
        }
        Ok(result)
    }

    /// Actual retained ring allocations, excluding this inline value.
    pub fn backing_bytes(&self) -> Option<usize> {
        ring_backing_bytes(&self.samples, &self.weights)
    }

    pub(super) fn checkpoint(&self, budget: usize) -> Result<OverlapCheckpoint, Error> {
        let requested = self
            .samples
            .len()
            .checked_mul(24)
            .ok_or(Error::ScratchLimit)?;
        if requested > budget {
            return Err(Error::ScratchLimit);
        }
        let mut samples = buffer(self.samples.len(), [0.0; 2])?;
        let mut weights = buffer(self.weights.len(), 0.0)?;
        samples.copy_from_slice(&self.samples);
        weights.copy_from_slice(&self.weights);
        let checkpoint = OverlapCheckpoint {
            cursor: self.cursor,
            samples,
            weights,
        };
        if checkpoint
            .backing_bytes()
            .is_none_or(|bytes| bytes > budget)
        {
            return Err(Error::ScratchLimit);
        }
        Ok(checkpoint)
    }

    pub(super) fn refresh_checkpoint(
        &self,
        checkpoint: &mut OverlapCheckpoint,
    ) -> Result<(), Error> {
        if checkpoint.samples.len() != self.samples.len()
            || checkpoint.weights.len() != self.weights.len()
        {
            return Err(Error::Invalid("incompatible granular overlap checkpoint"));
        }
        checkpoint.samples.copy_from_slice(&self.samples);
        checkpoint.weights.copy_from_slice(&self.weights);
        checkpoint.cursor = self.cursor;
        Ok(())
    }

    pub(super) fn validate_checkpoint(&self, checkpoint: &OverlapCheckpoint) -> Result<(), Error> {
        if checkpoint.samples.len() != self.samples.len()
            || checkpoint.weights.len() != self.weights.len()
            || checkpoint.cursor > self.total
        {
            return Err(Error::Invalid("incompatible granular overlap checkpoint"));
        }
        Ok(())
    }

    pub(super) fn restore(&mut self, checkpoint: &OverlapCheckpoint) -> Result<(), Error> {
        self.validate_checkpoint(checkpoint)?;
        self.samples.copy_from_slice(&checkpoint.samples);
        self.weights.copy_from_slice(&checkpoint.weights);
        self.cursor = checkpoint.cursor;
        Ok(())
    }

    /// The next output frame to be drained.
    pub fn position(&self) -> u64 {
        self.cursor
    }

    #[inline(always)]
    fn checked_slot(&self, frame: i128) -> Result<Option<usize>, Error> {
        let Ok(at) = u64::try_from(frame) else {
            return Ok(None);
        };
        if at >= self.total {
            return Ok(None);
        }
        if at < self.cursor || at - self.cursor >= self.samples.len() as u64 {
            return Err(Error::Invalid(
                "audio overlap exceeds bounded normalization ring",
            ));
        }
        Ok(Some((at % self.samples.len() as u64) as usize))
    }

    /// Preview an already-accumulated, not-yet-drained frame from the ring.
    pub(crate) fn preview(&self, frame: i128) -> Option<[f64; 2]> {
        let index = self.checked_slot(frame).ok().flatten()?;
        (self.weights[index] > 1e-12).then(|| self.samples[index].map(|x| x / self.weights[index]))
    }

    /// Accumulate a correlation-compensated weighted sample for Beats WSOLA.
    pub(crate) fn add_correlated(
        &mut self,
        frame: i128,
        sample: [f64; 2],
        weight: f64,
        correlation: f64,
        previous_mean: [f64; 2],
        next_mean: [f64; 2],
    ) -> Result<(), Error> {
        let Some(i) = self.checked_slot(frame)? else {
            return Ok(());
        };
        let a = self.weights[i];
        let b = weight;
        let gain = if a > 1e-12 && b > 1e-12 {
            ((a + b) / (a * a + b * b + 2.0 * correlation.clamp(0.0, 1.0) * a * b).sqrt())
                .clamp(1.0, std::f64::consts::SQRT_2)
        } else {
            1.0
        };
        for c in 0..2 {
            let sum = self.samples[i][c] + sample[c] * b;
            let mean = previous_mean[c] * a + next_mean[c] * b;
            self.samples[i][c] = if gain == 1.0 {
                sum
            } else {
                (sum - mean) * gain + mean
            };
        }
        self.weights[i] += b;
        Ok(())
    }

    /// Accumulate a weighted sample. Frames outside the output extent are ignored;
    /// a frame already drained or beyond the ring window is rejected unchanged.
    #[inline]
    pub fn add(&mut self, frame: i128, sample: [f64; 2], weight: f64) -> Result<(), Error> {
        let Some(index) = self.checked_slot(frame)? else {
            return Ok(());
        };
        self.samples[index][0] += sample[0] * weight;
        self.samples[index][1] += sample[1] * weight;
        self.weights[index] += weight;
        Ok(())
    }

    /// Accumulate a contiguous STFT synthesis window without per-sample modulo.
    pub(crate) fn add_spectral_window(
        &mut self,
        first: i128,
        left: &[crate::fft::Complex],
        right: &[crate::fft::Complex],
        window: &[f64],
    ) -> Result<(), Error> {
        let n = window.len();
        if n == 0 {
            return Ok(());
        }
        let skip = if first < 0 {
            match usize::try_from(-first) {
                Ok(offset) if offset < n => offset,
                _ => return Ok(()),
            }
        } else {
            0
        };
        let Ok(start_frame) = u64::try_from(first + skip as i128) else {
            return Ok(());
        };
        if start_frame >= self.total {
            return Ok(());
        }
        let remaining_total = self.total - start_frame;
        let count = (n - skip).min(usize::try_from(remaining_total).unwrap_or(usize::MAX));
        let ring_len = self.samples.len();
        if start_frame < self.cursor
            || (start_frame + count as u64 - 1) - self.cursor >= ring_len as u64
        {
            return Err(Error::Invalid(
                "audio overlap exceeds bounded normalization ring",
            ));
        }
        let ring_idx = (start_frame % ring_len as u64) as usize;
        let first_chunk = count.min(ring_len - ring_idx);
        for (dst_start, src_start, len) in [
            (ring_idx, skip, first_chunk),
            (0, skip + first_chunk, count - first_chunk),
        ] {
            for k in 0..len {
                let i = src_start + k;
                let w = window[i];
                let denom = w.max(1e-12);
                let weight = w * w;
                let dst = dst_start + k;
                self.samples[dst][0] += (left[i].re / denom) * weight;
                self.samples[dst][1] += (right[i].re / denom) * weight;
                self.weights[dst] += weight;
            }
        }
        Ok(())
    }

    fn interior_ring_start(&self, first: i128, length: usize) -> Option<usize> {
        let ring_len = self.samples.len();
        if length > 0
            && first >= 0
            && let Ok(start) = u64::try_from(first)
            && let Some(last) = start.checked_add(length as u64 - 1)
            && last < self.total
            && start >= self.cursor
            && last - self.cursor < ring_len as u64
        {
            Some((start % ring_len as u64) as usize)
        } else {
            None
        }
    }

    #[inline(always)]
    fn push_ring_slot(&mut self, ring_idx: &mut usize, sample: [f64; 2], weight: f64) {
        self.samples[*ring_idx][0] += sample[0] * weight;
        self.samples[*ring_idx][1] += sample[1] * weight;
        self.weights[*ring_idx] += weight;
        *ring_idx += 1;
        if *ring_idx == self.samples.len() {
            *ring_idx = 0;
        }
    }

    /// Accumulate a contiguous grain span using an incremental ring cursor when the
    /// entire span lies inside the valid ring window, falling back to [`Self::add`]
    /// for edge grains that cross clip boundaries.
    pub(crate) fn add_contiguous(
        &mut self,
        first: i128,
        length: usize,
        mut next_sample: impl FnMut(usize) -> Result<([f64; 2], f64), Error>,
    ) -> Result<(), Error> {
        if let Some(mut ring_idx) = self.interior_ring_start(first, length) {
            for offset in 0..length {
                let (sample, weight) = next_sample(offset)?;
                self.push_ring_slot(&mut ring_idx, sample, weight);
            }
            return Ok(());
        }
        for offset in 0..length {
            let (sample, weight) = next_sample(offset)?;
            self.add(first + offset as i128, sample, weight)?;
        }
        Ok(())
    }

    /// Accumulate a contiguous grain span in 4-frame batches with fallible
    /// resampler callbacks, eliminating per-sample modulo on interior grains and
    /// saturating batched resamplers.
    pub(crate) fn try_add_contiguous_batch4(
        &mut self,
        first: i128,
        length: usize,
        window: Option<&[f64]>,
        mut on_offset: impl FnMut(usize) -> Result<(), Error>,
        mut batch4: impl FnMut(usize) -> Result<[[f64; 2]; 4], Error>,
        mut single: impl FnMut(usize) -> Result<[f64; 2], Error>,
    ) -> Result<(), Error> {
        if length == 0 {
            return Ok(());
        }
        let mut hann = window.is_none().then(|| {
            let denom = length.saturating_sub(1).max(1) as f64;
            HannStepper::new(0, denom)
        });
        let mut next_weight = |offset: usize| match (window, hann.as_mut()) {
            (Some(buf), _) => buf[offset],
            (None, Some(stepper)) => stepper.next_weight(),
            (None, None) => 0.0,
        };
        if let Some(mut ring_idx) = self.interior_ring_start(first, length) {
            let mut offset = 0_usize;
            while offset + 4 <= length {
                on_offset(offset)?;
                for (k, sample) in batch4(offset)?.into_iter().enumerate() {
                    let weight = next_weight(offset + k);
                    self.push_ring_slot(&mut ring_idx, sample, weight);
                }
                offset += 4;
            }
            while offset < length {
                on_offset(offset)?;
                let sample = single(offset)?;
                let weight = next_weight(offset);
                self.push_ring_slot(&mut ring_idx, sample, weight);
                offset += 1;
            }
            return Ok(());
        }
        let mut offset = 0_usize;
        while offset + 4 <= length {
            on_offset(offset)?;
            for (k, sample) in batch4(offset)?.into_iter().enumerate() {
                let weight = next_weight(offset + k);
                self.add(first + (offset + k) as i128, sample, weight)?;
            }
            offset += 4;
        }
        while offset < length {
            on_offset(offset)?;
            let sample = single(offset)?;
            let weight = next_weight(offset);
            self.add(first + offset as i128, sample, weight)?;
            offset += 1;
        }
        Ok(())
    }

    /// Accumulate a contiguous grain span in 4-frame batches when fully inside
    /// the ring window, eliminating per-sample modulo and saturating batched resamplers.
    pub(crate) fn add_contiguous_batch4(
        &mut self,
        first: i128,
        length: usize,
        window: Option<&[f64]>,
        mut batch4: impl FnMut(usize) -> [[f64; 2]; 4],
        mut single: impl FnMut(usize) -> [f64; 2],
    ) -> Result<(), Error> {
        self.try_add_contiguous_batch4(
            first,
            length,
            window,
            |_| Ok(()),
            |offset| Ok(batch4(offset)),
            |offset| Ok(single(offset)),
        )
    }

    /// Drain consecutive normalized frames into caller-owned storage.
    ///
    /// The requested length must not exceed the remaining output or the ring
    /// capacity. If a sample is nonfinite, earlier frames in this call remain
    /// committed; `position()` exposes the exact committed prefix and the
    /// failing frame remains in the ring.
    #[inline]
    pub fn drain(&mut self, output: &mut [Frame]) -> Result<(), Error> {
        let count = u64::try_from(output.len())
            .map_err(|_| Error::Invalid("granular drain length overflow"))?;
        let capacity = self.samples.len();
        if count > self.total - self.cursor || output.len() > capacity {
            return Err(Error::Invalid("granular drain exceeds available extent"));
        }
        if output.is_empty() {
            return Ok(());
        }
        let mut index = (self.cursor % capacity as u64) as usize;
        for target in output {
            let gain = if self.weights[index] > 1e-12 {
                1.0 / self.weights[index]
            } else {
                0.0
            };
            *target = finite(self.samples[index].map(|value| value * gain))?;
            self.samples[index] = [0.0; 2];
            self.weights[index] = 0.0;
            self.cursor += 1;
            index += 1;
            if index == capacity {
                index = 0;
            }
        }
        Ok(())
    }
}
