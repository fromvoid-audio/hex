//! Resident whole-buffer stereo warp rendering and overlap-add accumulator.

use crate::{
    Error, Frame, MAX_OUTPUT_FRAMES, MAX_POINTS, MapSegment, Mode, Rendered, Request, Resampler,
    Work, beats, buffer, fft, granular, render_work_limit, resample, spectral,
};

pub(crate) fn finite(frame: [f64; 2]) -> Result<Frame, Error> {
    let frame = frame.map(|s| s as f32);
    if frame.iter().any(|v| !v.is_finite()) {
        return Err(Error::Invalid(
            "audio transform produced a nonfinite sample",
        ));
    }
    Ok(frame)
}
/// Render with the frozen v1 reconstruction law.
pub fn render(request: &Request<'_>, cancel: &mut dyn FnMut() -> bool) -> Result<Rendered, Error> {
    render_with_resampler(request, Resampler::V1, cancel)
}

/// Render with an explicit reconstruction law. Every mode's fractional reads
/// use it; analysis and grain/beat/spectral decisions are unchanged.
pub fn render_with_resampler(
    request: &Request<'_>,
    resampler: Resampler,
    cancel: &mut dyn FnMut() -> bool,
) -> Result<Rendered, Error> {
    request.input.validate()?;
    if request.attacks.len() > MAX_POINTS
        || (!request.attacks.is_empty() && request.attacks.first() != Some(&0))
        || request
            .attacks
            .iter()
            .any(|&frame| frame >= request.input.region_length)
        || request.attacks.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(Error::Invalid(
            "explicit beat attacks must be sorted within the source region and begin at zero",
        ));
    }

    match request.mode {
        Mode::Beats {
            division_frames,
            decay,
            ..
        } if decay > 100 || division_frames == Some(0) => {
            return Err(Error::Invalid("invalid transient division or decay"));
        }
        Mode::Tones { grain_ms } | Mode::Texture { grain_ms, .. }
            if !(8..=200).contains(&grain_ms) =>
        {
            return Err(Error::Invalid("grain size must be within 8..200 ms"));
        }
        Mode::Texture { fluctuation, .. } if fluctuation > 100 => {
            return Err(Error::Invalid("grain fluctuation must be within 0..100"));
        }
        Mode::ComplexPro { formants, envelope }
            if formants > 100 || !(32..=512).contains(&envelope) =>
        {
            return Err(Error::Invalid("invalid formant or envelope setting"));
        }
        _ => {}
    }
    if request
        .map
        .segments
        .last()
        .is_none_or(|segment| segment.output_end != request.output_frames as u64)
    {
        return Err(Error::Invalid(
            "audio map extent differs from requested output",
        ));
    }

    if request.output_frames == 0
        || request.output_frames > MAX_OUTPUT_FRAMES
        || !(-4_800..=4_800).contains(&request.pitch_cents)
    {
        return Err(Error::Invalid("invalid audio transform extent or pitch"));
    }
    request
        .map
        .validate_stretch(request.mode, request.pitch_cents)?;
    let pitch = 2.0_f64.powf(f64::from(request.pitch_cents) / 1_200.0);
    let base_scratch = request.map.segments.len() * std::mem::size_of::<MapSegment>()
        + std::mem::size_of_val(request.input.envelope)
        + std::mem::size_of_val(request.attacks);
    let mut work = Work {
        cancel,
        used: 0,
        limit: render_work_limit(request.output_frames as u64, request.input.region_length),
        scratch: base_scratch,
        base_scratch,
        resampler,
    };
    work.check(0)?;
    let frames = match request.mode {
        Mode::Resample | Mode::RePitch => resample::render(request, pitch, &mut work)?,
        Mode::Beats { .. } => beats::render(request, pitch, &mut work)?,
        Mode::Tones { .. } | Mode::Texture { .. } => granular::grains(request, pitch, &mut work)?,
        Mode::Complex | Mode::ComplexPro { .. } => spectral::render(request, pitch, &mut work)?,
    };
    Ok(Rendered {
        frames,
        work_units: work.used,
        peak_scratch_bytes: work.scratch,
    })
}

/// Ring-only WOLA normalization: output-sized weight/mapping arrays are forbidden.
pub(crate) struct Accumulator {
    pub(crate) output: Vec<Frame>,
    samples: Vec<[f64; 2]>,
    weights: Vec<f64>,
    pub(crate) cursor: usize,
}
impl Accumulator {
    // Read-only already-finalized context for a continuation's overlap search.
    // It borrows the same output storage; it neither rewrites past audio nor
    // allocates another history/PCM buffer.
    pub(crate) fn reference(&self, frame: i128) -> Option<[f64; 2]> {
        let frame = usize::try_from(frame).ok()?;
        if frame < self.cursor {
            self.output.get(frame).map(|x| x.map(f64::from))
        } else {
            self.preview(frame as i128)
        }
    }
    pub(crate) fn previous(&self) -> [f64; 2] {
        self.cursor
            .checked_sub(1)
            .and_then(|i| self.output.get(i))
            .map_or([0.0; 2], |x| x.map(f64::from))
    }
    pub(crate) fn preview(&self, frame: i128) -> Option<[f64; 2]> {
        let frame = usize::try_from(frame).ok()?;
        if frame < self.cursor
            || frame >= self.output.len()
            || frame - self.cursor >= self.samples.len()
        {
            return None;
        }
        let i = frame % self.samples.len();
        (self.weights[i] > 1e-12).then(|| self.samples[i].map(|x| x / self.weights[i]))
    }
    pub(crate) fn add_correlated(
        &mut self,
        frame: i128,
        sample: [f64; 2],
        weight: f64,
        correlation: f64,
        previous_mean: [f64; 2],
        next_mean: [f64; 2],
    ) -> Result<(), Error> {
        let Ok(at) = usize::try_from(frame) else {
            return Ok(());
        };
        if at >= self.output.len() {
            return Ok(());
        }
        if at < self.cursor || at - self.cursor >= self.samples.len() {
            return Err(Error::Invalid(
                "audio overlap exceeds bounded normalization ring",
            ));
        }
        let i = at % self.samples.len();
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
    pub(crate) fn add_correlated_contiguous(
        &mut self,
        first: usize,
        samples: &[[f64; 2]],
        weights: &[f64],
        correlation: f64,
        previous_mean: [f64; 2],
        next_mean: [f64; 2],
    ) -> Result<(), Error> {
        let count = samples.len();
        if count == 0 {
            return Ok(());
        }
        let ring_len = self.samples.len();
        if first + count > self.output.len()
            || first < self.cursor
            || (first + count - 1) - self.cursor >= ring_len
        {
            return Err(Error::Invalid(
                "audio overlap exceeds bounded normalization ring",
            ));
        }
        let corr2 = 2.0 * correlation.clamp(0.0, 1.0);
        let mut ring_idx = first % ring_len;
        for (sample, &b) in samples.iter().zip(weights) {
            let a = self.weights[ring_idx];
            let gain = if a > 1e-12 && b > 1e-12 {
                ((a + b) / (a * a + b * b + corr2 * a * b).sqrt())
                    .clamp(1.0, std::f64::consts::SQRT_2)
            } else {
                1.0
            };
            let s = &mut self.samples[ring_idx];
            for c in 0..2 {
                let sum = s[c] + sample[c] * b;
                let mean = previous_mean[c] * a + next_mean[c] * b;
                s[c] = if gain == 1.0 {
                    sum
                } else {
                    (sum - mean) * gain + mean
                };
            }
            self.weights[ring_idx] += b;
            ring_idx += 1;
            if ring_idx == ring_len {
                ring_idx = 0;
            }
        }
        Ok(())
    }
    pub(crate) fn new(
        frames: usize,
        ring: usize,
        work: &mut Work<'_>,
        extra: usize,
    ) -> Result<Self, Error> {
        let bytes = ring
            .checked_mul(24)
            .and_then(|n| n.checked_add(extra))
            .ok_or(Error::ScratchLimit)?;
        work.scratch(bytes)?;
        Ok(Self {
            output: buffer(frames, [0.0; 2])?,
            samples: buffer(ring, [0.0; 2])?,
            weights: buffer(ring, 0.0)?,
            cursor: 0,
        })
    }
    pub(crate) fn add(&mut self, frame: i128, sample: [f64; 2], weight: f64) -> Result<(), Error> {
        let Ok(frame) = usize::try_from(frame) else {
            return Ok(());
        };
        if frame >= self.output.len() {
            return Ok(());
        }
        if frame < self.cursor || frame - self.cursor >= self.samples.len() {
            return Err(Error::Invalid(
                "audio overlap exceeds bounded normalization ring",
            ));
        }
        let index = frame % self.samples.len();
        self.samples[index][0] += sample[0] * weight;
        self.samples[index][1] += sample[1] * weight;
        self.weights[index] += weight;
        Ok(())
    }
    pub(crate) fn add_spectral_window(
        &mut self,
        first: i128,
        left: &[fft::Complex],
        right: &[fft::Complex],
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
        let Ok(start_frame) = usize::try_from(first + skip as i128) else {
            return Ok(());
        };
        if start_frame >= self.output.len() {
            return Ok(());
        }
        let count = (n - skip).min(self.output.len() - start_frame);
        let ring_len = self.samples.len();
        if start_frame < self.cursor || (start_frame + count - 1) - self.cursor >= ring_len {
            return Err(Error::Invalid(
                "audio overlap exceeds bounded normalization ring",
            ));
        }
        let ring_idx = start_frame % ring_len;
        let first_chunk = count.min(ring_len - ring_idx);
        for k in 0..first_chunk {
            let i = skip + k;
            let w = window[i];
            let denom = w.max(1e-12);
            let weight = w * w;
            let dst = ring_idx + k;
            self.samples[dst][0] += (left[i].re / denom) * weight;
            self.samples[dst][1] += (right[i].re / denom) * weight;
            self.weights[dst] += weight;
        }
        if first_chunk < count {
            let rem = count - first_chunk;
            let base = skip + first_chunk;
            for k in 0..rem {
                let i = base + k;
                let w = window[i];
                let denom = w.max(1e-12);
                let weight = w * w;
                self.samples[k][0] += (left[i].re / denom) * weight;
                self.samples[k][1] += (right[i].re / denom) * weight;
                self.weights[k] += weight;
            }
        }
        Ok(())
    }
    pub(crate) fn finish_until(&mut self, end: usize) -> Result<(), Error> {
        while self.cursor < end.min(self.output.len()) {
            let index = self.cursor % self.samples.len();
            let gain = if self.weights[index] > 1e-12 {
                1.0 / self.weights[index]
            } else {
                0.0
            };
            self.output[self.cursor] = finite(self.samples[index].map(|v| v * gain))?;
            self.samples[index] = [0.0; 2];
            self.weights[index] = 0.0;
            self.cursor += 1;
        }
        Ok(())
    }
    pub(crate) fn finish(mut self) -> Result<Vec<Frame>, Error> {
        self.finish_until(self.output.len())?;
        Ok(self.output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Input, Q32, Tail, TimeMap};

    /// Renders a short excerpt and projects its cost to the longest clip, so
    /// the full extent is covered without rendering minutes of audio.
    #[test]
    fn every_mode_can_repitch_the_longest_clip() {
        const EXCERPT: usize = 65_536;
        let mut state = 1_u32;
        let frames: Vec<Frame> = (0..EXCERPT)
            .map(|i| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (state >> 16) as f32 / 65_536.0 - 0.5;
                if i % 110 == 0 {
                    [0.9, -0.4]
                } else {
                    [noise, -noise]
                }
            })
            .collect();
        let map = TimeMap::new(
            vec![MapSegment {
                output_start: 0,
                output_end: EXCERPT as u64,
                source_start_q32: 0,
                source_end_q32: EXCERPT as i128 * Q32,
            }],
            EXCERPT,
        )
        .unwrap();
        for mode in [
            Mode::Resample,
            Mode::Beats {
                division_frames: None,
                tail: Tail::Forward,
                decay: 100,
            },
            Mode::Tones { grain_ms: 8 },
            Mode::Tones { grain_ms: 40 },
            Mode::Texture {
                grain_ms: 40,
                fluctuation: 20,
                seed: 1,
            },
            Mode::Complex,
            Mode::ComplexPro {
                formants: 100,
                envelope: 128,
            },
        ] {
            let request = Request {
                attacks: &[],
                input: Input {
                    frames: &frames,
                    sample_rate: 44_100,
                    region_start: 0,
                    region_length: EXCERPT as u64,
                    phase: 0,
                    looping: false,
                    envelope: &[],
                },
                map: &map,
                output_frames: EXCERPT,
                pitch_cents: -100,
                mode,
            };
            let rendered = render_with_resampler(&request, Resampler::V2, &mut || false).unwrap();
            let longest = MAX_OUTPUT_FRAMES as u64;
            let projected = rendered.work_units * (longest / EXCERPT as u64);
            assert!(
                projected <= render_work_limit(longest, longest),
                "{mode:?} needs {projected} units"
            );
        }
    }
}
