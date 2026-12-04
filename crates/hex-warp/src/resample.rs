//! Windowed-sinc reconstruction with rate-dependent anti-alias cutoff.
//!
//! **v1** ([`Resampler::V1`]): 64 Blackman-windowed taps at every rate,
//! 256 nearest phase rows, cutoff `1/rate`. Frozen bit-for-bit.
//!
//! **v2** ([`Resampler::V2`]): Kaiser window (90 dB design), length
//! `128 * max(rate, 1)` taps capped at [`V2_MAX_TAPS`], so the transition
//! keeps its relative width when decimating; 256 + 1 phase rows linearly
//! interpolated by the exact Q32 fraction. Above unity rate the stopband edge
//! sits at the output Nyquist (`cutoff = 1/rate - transition/2`); at or below
//! unity it reconstructs at full band like v1, so integer positions remain
//! exact. Beyond the tap cap (rate > 4) the transition widens proportionally.

mod batch4;
#[cfg(test)]
mod cache_tests;
mod sample;
mod tables;
mod windows;

pub use windows::{PitchWindow, RepitchWindow};

use super::*;

const TAPS: usize = 64;
const PHASES: usize = 256;
const V2_BASE_TAPS: usize = 128;
/// Largest v2 filter length; reached at rate 4.
pub const V2_MAX_TAPS: usize = 512;
const V2_STOPBAND_DB: f64 = 90.0;
// V2 resampling scales filter length up to V2_MAX_TAPS (512) at high rates,
// so full-extent pitched or Re-Pitch clips exceed the 1B shared ceiling.
pub(super) const MAX_RENDER_WORK_UNITS: u64 = 10 * MAX_WORK_UNITS;
const BANK_BYTES_V1: usize = TAPS * PHASES * 8;
const BANK_BYTES_V2: usize = V2_MAX_TAPS * (PHASES + 1) * 8;
const INV_Q32: f64 = 1.0 / Q32 as f64;

#[inline(always)]
pub(crate) fn f64_to_q32(position: f64) -> i128 {
    let scaled = (position * Q32 as f64).round();
    if scaled >= -((1_i64 << 62) as f64) && scaled <= (1_i64 << 62) as f64 {
        i128::from(scaled as i64)
    } else {
        scaled as i128
    }
}

#[inline(always)]
fn split_q32(position_q32: i128) -> (i128, u64) {
    (position_q32 >> 32, (position_q32 & (Q32 - 1)) as u64)
}

#[inline(always)]
fn phase_and_blend(fraction: u64) -> (usize, f64) {
    let scaled = fraction * PHASES as u64;
    let phase = (scaled >> 32) as usize;
    let blend = (scaled & 0xffff_ffff) as f64 * INV_Q32;
    (phase, blend)
}

/// Versioned reconstruction law. Each version's output is fixed once shipped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resampler {
    V1,
    V2,
}

/// Coefficient bank size a render with `resampler` accounts as scratch.
pub(super) const fn bank_bytes(resampler: Resampler) -> usize {
    match resampler {
        Resampler::V1 => BANK_BYTES_V1,
        Resampler::V2 => BANK_BYTES_V2,
    }
}

pub(super) struct Bandlimited {
    coefficients: Vec<f64>,
    rate: f64,
    resampler: Resampler,
    taps: usize,
}

/// Render-local direct-mapped memoization of already evaluated input frames.
/// The key is the full unwrapped source position; looping and gain still use
/// `Input::frame` exactly once per miss. It never outlives this render.
pub(super) struct FrameCache<'a> {
    input: Input<'a>,
    slots: Vec<Option<(i128, [f64; 2])>>,
}

impl<'a> FrameCache<'a> {
    const SLOTS: usize = 128;

    pub(super) fn minimum_bytes() -> usize {
        std::mem::size_of::<Self>() + Self::SLOTS * std::mem::size_of::<Option<(i128, [f64; 2])>>()
    }

    pub(super) fn try_new(input: Input<'a>) -> Option<Self> {
        let mut slots = Vec::new();
        slots.try_reserve_exact(Self::SLOTS).ok()?;
        slots.resize(Self::SLOTS, None);
        Some(Self { input, slots })
    }

    pub(super) fn allocated_bytes(&self) -> Option<usize> {
        self.slots
            .capacity()
            .checked_mul(std::mem::size_of::<Option<(i128, [f64; 2])>>())?
            .checked_add(std::mem::size_of::<Self>())
    }

    fn frame(&mut self, position: i128) -> [f64; 2] {
        let index = (position as u128 & (Self::SLOTS as u128 - 1)) as usize;
        if let Some((key, value)) = self.slots[index]
            && key == position
        {
            return value;
        }
        let value = self.input.frame(position);
        self.slots[index] = Some((position, value));
        value
    }
}

fn is_unity_integer_map(request: &Request<'_>) -> bool {
    (request.mode == Mode::RePitch || request.pitch_cents == 0)
        && request.map.segments().iter().all(|segment| {
            segment.source_start_q32 & (Q32 - 1) == 0
                && segment.source_end_q32.checked_sub(segment.source_start_q32)
                    == i128::from(segment.output_end - segment.output_start).checked_mul(Q32)
        })
}

fn copy_unity(request: &Request<'_>, work: &mut Work<'_>) -> Result<Vec<Frame>, Error> {
    let mut output = buffer(request.output_frames, [0.0; 2])?;
    let total = output.len();
    let direct_region = if !request.input.looping && request.input.envelope.is_empty() {
        request.input.frames.get(
            request.input.region_start as usize
                ..(request.input.region_start + request.input.region_length) as usize,
        )
    } else {
        None
    };
    let region_len = direct_region.map_or(0, |region| region.len() as i128);
    for segment in request.map.segments() {
        let out_start = usize::try_from(segment.output_start)
            .map_err(|_| Error::Invalid("audio map position overflow"))?;
        let out_end = usize::try_from(segment.output_end)
            .map_err(|_| Error::Invalid("audio map position overflow"))?
            .min(total);
        let src_base = segment.source_start_q32 >> 32;
        let mut index = out_start;
        while index < out_end {
            let chunk_end = (index + 1_024).min(out_end);
            work.check((chunk_end - index) as u64)?;
            let src_start = src_base + (index - out_start) as i128;
            let chunk_len = chunk_end - index;
            if let Some(region) = direct_region {
                let src_end = src_start + chunk_len as i128;
                if src_start >= 0 && src_end <= region_len {
                    let src = &region[src_start as usize..src_end as usize];
                    for (dst, &frame) in output[index..chunk_end].iter_mut().zip(src) {
                        if !frame[0].is_finite() || !frame[1].is_finite() {
                            return Err(Error::Invalid(
                                "audio transform produced a nonfinite sample",
                            ));
                        }
                        *dst = frame;
                    }
                } else {
                    for offset in 0..chunk_len {
                        let integer = src_start + offset as i128;
                        if integer >= 0 && integer < region_len {
                            let frame = region[integer as usize];
                            if !frame[0].is_finite() || !frame[1].is_finite() {
                                return Err(Error::Invalid(
                                    "audio transform produced a nonfinite sample",
                                ));
                            }
                            output[index + offset] = frame;
                        }
                    }
                }
            } else {
                for offset in 0..chunk_len {
                    output[index + offset] =
                        finite(request.input.frame(src_start + offset as i128))?;
                }
            }
            index = chunk_end;
        }
    }
    Ok(output)
}

pub(super) fn render(
    request: &Request<'_>,
    pitch: f64,
    work: &mut Work<'_>,
) -> Result<Vec<Frame>, Error> {
    if is_unity_integer_map(request) {
        return copy_unity(request, work);
    }
    let mut output = buffer(request.output_frames, [0.0; 2])?;
    let pitch_q32 = (pitch * Q32 as f64).round() as i128;
    let first_rate = if request.mode == Mode::Resample {
        pitch
    } else {
        request.map.rate_at(0)
    };
    let mut bank = Bandlimited::new(first_rate, work)?;
    let mut seg_cursor = 0_usize;
    let mut active_seg = 0_usize;
    let total = output.len();
    let mut index = 0_usize;
    while index < total {
        if index.is_multiple_of(1_024) {
            work.check((total - index).min(1_024) as u64 * bank.active_taps() as u64)?;
        }
        let segment = request.map.advance_segment(&mut seg_cursor, index as u64);
        if request.mode != Mode::Resample && seg_cursor != active_seg {
            bank.set_rate(TimeMap::segment_rate(segment), work)?;
            active_seg = seg_cursor;
        }
        // Batch four consecutive frames whenever they stay inside one segment
        // and do not cross a 1,024-frame work-check boundary. Use exact
        // quotient/remainder stepping across the segment to avoid per-sample
        // 128-bit multiplication and division.
        let chunk_limit = ((index / 1_024) + 1) * 1_024;
        let seg_end = usize::try_from(segment.output_end)
            .unwrap_or(total)
            .min(total);
        let batch_end = chunk_limit.min(seg_end);
        let out_span = i128::from(segment.output_end - segment.output_start);
        let src_span = segment.source_end_q32 - segment.source_start_q32;
        let delta = index as i128 - i128::from(segment.output_start);
        let prod = delta
            .checked_mul(src_span)
            .ok_or(Error::Invalid("audio map position overflow"))?;
        let mut cur_q = segment
            .source_start_q32
            .checked_add(prod / out_span)
            .ok_or(Error::Invalid("audio map position overflow"))?;
        let mut cur_r = prod % out_span;
        let step_q = src_span / out_span;
        let step_r = src_span % out_span;
        let is_resample = request.mode == Mode::Resample;
        let next_pos = |q: &mut i128, r: &mut i128| -> Result<i128, Error> {
            let mut pos = *q;
            *q += step_q;
            *r += step_r;
            if *r >= out_span {
                *r -= out_span;
                *q += 1;
            }
            if is_resample {
                pos = pos
                    .checked_mul(pitch_q32)
                    .ok_or(Error::Invalid("pitch position overflow"))?
                    / Q32;
            }
            Ok(pos)
        };
        if bank.rate <= 1.0 && request.input.envelope.is_empty() && !request.input.looping {
            // Coalesce fractional positions into full 4-wide batches while
            // resolving exact integer positions directly without wasted taps.
            let region = request.input.frames.get(
                request.input.region_start as usize
                    ..(request.input.region_start + request.input.region_length) as usize,
            );
            let region_len_i = region.map_or(0, |r| r.len() as i128);
            let mut pending_idx = [0_usize; 4];
            let mut pending_pos = [0_i128; 4];
            let mut pending_len = 0_usize;
            while index < batch_end {
                let position = next_pos(&mut cur_q, &mut cur_r)?;
                let (integer, frac) = split_q32(position);
                if frac == 0 {
                    let sample = if let Some(region) = region
                        && integer >= 0
                        && integer < region_len_i
                    {
                        let frame = region[integer as usize];
                        [f64::from(frame[0]), f64::from(frame[1])]
                    } else {
                        [0.0; 2]
                    };
                    output[index] = finite(sample)?;
                } else {
                    pending_idx[pending_len] = index;
                    pending_pos[pending_len] = position;
                    pending_len += 1;
                    if pending_len == 4 {
                        let samples = bank.sample_batch4(request.input, pending_pos);
                        for k in 0..4 {
                            output[pending_idx[k]] = finite(samples[k])?;
                        }
                        pending_len = 0;
                    }
                }
                index += 1;
            }
            for k in 0..pending_len {
                output[pending_idx[k]] = finite(bank.sample(request.input, pending_pos[k]))?;
            }
        } else {
            while index + 4 <= batch_end {
                let positions = [
                    next_pos(&mut cur_q, &mut cur_r)?,
                    next_pos(&mut cur_q, &mut cur_r)?,
                    next_pos(&mut cur_q, &mut cur_r)?,
                    next_pos(&mut cur_q, &mut cur_r)?,
                ];
                let samples = bank.sample_batch4(request.input, positions);
                for (k, sample) in samples.into_iter().enumerate() {
                    output[index + k] = finite(sample)?;
                }
                index += 4;
            }
            while index < batch_end {
                let position = next_pos(&mut cur_q, &mut cur_r)?;
                output[index] = finite(bank.sample(request.input, position))?;
                index += 1;
            }
        }
    }
    Ok(output)
}
