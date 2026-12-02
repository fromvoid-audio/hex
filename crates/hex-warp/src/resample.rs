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
const BANK_BYTES_V1: usize = TAPS * PHASES * 8;
const BANK_BYTES_V2: usize = V2_MAX_TAPS * (PHASES + 1) * 8;
const INV_Q32: f64 = 1.0 / Q32 as f64;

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

pub(super) fn render(
    request: &Request<'_>,
    pitch: f64,
    work: &mut Work<'_>,
) -> Result<Vec<Frame>, Error> {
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
            work.check(1_024 * bank.taps as u64)?;
        }
        let segment = request.map.advance_segment(&mut seg_cursor, index as u64);
        if request.mode != Mode::Resample && seg_cursor != active_seg {
            bank.set_rate(TimeMap::segment_rate(segment), work)?;
            active_seg = seg_cursor;
        }
        // Batch four consecutive frames whenever they stay inside one segment
        // and do not cross a 1,024-frame work-check boundary.
        let chunk_limit = ((index / 1_024) + 1) * 1_024;
        let seg_end = usize::try_from(segment.output_end)
            .unwrap_or(total)
            .min(total);
        let batch_end = chunk_limit.min(seg_end);
        if index + 4 <= batch_end {
            let mut positions = [0_i128; 4];
            for (k, slot) in positions.iter_mut().enumerate() {
                let mut position = TimeMap::segment_position_q32(segment, (index + k) as i128)?;
                if request.mode == Mode::Resample {
                    position = position
                        .checked_mul(pitch_q32)
                        .ok_or(Error::Invalid("pitch position overflow"))?
                        / Q32;
                }
                *slot = position;
            }
            let samples = bank.sample_batch4(request.input, positions);
            for (k, sample) in samples.into_iter().enumerate() {
                output[index + k] = finite(sample)?;
            }
            index += 4;
        } else {
            let mut position = TimeMap::segment_position_q32(segment, index as i128)?;
            if request.mode == Mode::Resample {
                position = position
                    .checked_mul(pitch_q32)
                    .ok_or(Error::Invalid("pitch position overflow"))?
                    / Q32;
            }
            output[index] = finite(bank.sample(request.input, position))?;
            index += 1;
        }
    }
    Ok(output)
}
