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
use super::*;
use std::sync::OnceLock;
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

fn build_v1_table_into(coefficients: &mut [f64], cutoff: f64) -> Result<(), Error> {
    let half_phases = PHASES / 2;
    for phase in 0..=half_phases {
        let fraction = phase as f64 / PHASES as f64;
        let row_start = phase * TAPS;
        for tap in 0..TAPS {
            let x = tap as f64 - (TAPS / 2 - 1) as f64 - fraction;
            let sinc = if x.abs() < 1e-12 {
                cutoff
            } else {
                (std::f64::consts::PI * x * cutoff).sin() / (std::f64::consts::PI * x)
            };
            let radius = (x / (TAPS as f64 * 0.5)).clamp(-1.0, 1.0);
            let window = 0.42
                + 0.5 * (std::f64::consts::PI * radius).cos()
                + 0.08 * (2.0 * std::f64::consts::PI * radius).cos();
            coefficients[row_start + tap] = sinc * window;
        }
        if phase > 0 && phase < half_phases {
            let mirror_start = (PHASES - phase) * TAPS;
            let mut mirror_sum = 0.0;
            for tap in 0..TAPS {
                let coeff = coefficients[row_start + (TAPS - 1 - tap)];
                coefficients[mirror_start + tap] = coeff;
                mirror_sum += coeff;
            }
            if !mirror_sum.is_finite() || mirror_sum.abs() < 1e-12 {
                return Err(Error::Invalid("invalid resampling filter normalization"));
            }
            for value in &mut coefficients[mirror_start..mirror_start + TAPS] {
                *value /= mirror_sum;
            }
        }
        let sum: f64 = coefficients[row_start..row_start + TAPS]
            .iter()
            .copied()
            .sum();
        if !sum.is_finite() || sum.abs() < 1e-12 {
            return Err(Error::Invalid("invalid resampling filter normalization"));
        }
        for value in &mut coefficients[row_start..row_start + TAPS] {
            *value /= sum;
        }
    }
    Ok(())
}

fn build_v2_table_into(coefficients: &mut [f64], taps: usize, cutoff: f64) -> Result<(), Error> {
    let beta = 0.1102 * (V2_STOPBAND_DB - 8.7);
    let half = taps as f64 * 0.5;
    let norm = bessel_i0(beta);
    let half_phases = PHASES / 2;
    for phase in 0..=half_phases {
        let fraction = phase as f64 / PHASES as f64;
        let row_start = phase * taps;
        for tap in 0..taps {
            let x = tap as f64 - (taps / 2 - 1) as f64 - fraction;
            let sinc = if x.abs() < 1e-12 {
                cutoff
            } else {
                (std::f64::consts::PI * x * cutoff).sin() / (std::f64::consts::PI * x)
            };
            let r = (x / half).clamp(-1.0, 1.0);
            let window = bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / norm;
            coefficients[row_start + tap] = sinc * window;
        }
        if phase < half_phases {
            let mirror_start = (PHASES - phase) * taps;
            let mut mirror_sum = 0.0;
            for tap in 0..taps {
                let coeff = coefficients[row_start + (taps - 1 - tap)];
                coefficients[mirror_start + tap] = coeff;
                mirror_sum += coeff;
            }
            if !mirror_sum.is_finite() || mirror_sum.abs() < 1e-12 {
                return Err(Error::Invalid("invalid resampling filter normalization"));
            }
            for value in &mut coefficients[mirror_start..mirror_start + taps] {
                *value /= mirror_sum;
            }
        }
        let sum: f64 = coefficients[row_start..row_start + taps]
            .iter()
            .copied()
            .sum();
        if !sum.is_finite() || sum.abs() < 1e-12 {
            return Err(Error::Invalid("invalid resampling filter normalization"));
        }
        for value in &mut coefficients[row_start..row_start + taps] {
            *value /= sum;
        }
    }
    Ok(())
}

static UNITY_V1_TABLE: OnceLock<Vec<f64>> = OnceLock::new();
static UNITY_V2_TABLE: OnceLock<Vec<f64>> = OnceLock::new();

fn unity_v1_table() -> Result<&'static [f64], Error> {
    if let Some(table) = UNITY_V1_TABLE.get() {
        return Ok(table.as_slice());
    }
    let mut table = buffer(TAPS * PHASES, 0.0)?;
    build_v1_table_into(&mut table, 1.0)?;
    Ok(UNITY_V1_TABLE.get_or_init(|| table).as_slice())
}

fn unity_v2_table() -> Result<&'static [f64], Error> {
    if let Some(table) = UNITY_V2_TABLE.get() {
        return Ok(table.as_slice());
    }
    let mut table = buffer(V2_BASE_TAPS * (PHASES + 1), 0.0)?;
    build_v2_table_into(&mut table, V2_BASE_TAPS, 1.0)?;
    Ok(UNITY_V2_TABLE.get_or_init(|| table).as_slice())
}

/// Versioned reconstruction law. Each version's output is fixed once shipped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resampler {
    V1,
    V2,
}

/// Prepared unwarped, non-looping pitch reconstruction for bounded worker
/// windows. Positions are relative to the complete source, not each window.
/// Source PCM must already be at the project rate. This owns a filter bank and
/// is intended for control/worker use, never construction in an audio callback.
pub struct PitchWindow {
    source_frames: u64,
    pitch_q32: i128,
    bank: Bandlimited,
}

/// Bounded, non-looping Re-Pitch reconstruction at complete-map coordinates.
/// The caller owns source identity and supplies the requested source halo.
/// Construction and rendering are control/worker operations, not callback work.
pub struct RepitchWindow {
    source_frames: u64,
    map: TimeMap,
    bank: Bandlimited,
}

impl RepitchWindow {
    /// Prepare the same versioned filter and segment rates as resident Re-Pitch.
    pub fn new(
        source_frames: u64,
        map: TimeMap,
        resampler: Resampler,
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<Self, Error> {
        if source_frames == 0
            || source_frames > (1_u64 << 36)
            || map.segments.capacity() > MAX_MAP_SEGMENTS
        {
            return Err(Error::Invalid("invalid repitch source extent"));
        }
        map.validate_stretch(Mode::RePitch, 0)?;
        let mut work = Work {
            cancel,
            used: 0,
            limit: MAX_WORK_UNITS,
            scratch: 0,
            base_scratch: 0,
            resampler,
        };
        work.check(0)?;
        let bank = Bandlimited::new(map.rate_at(0), &mut work)?;
        Ok(Self {
            source_frames,
            map,
            bank,
        })
    }

    /// Maximum filter payload and actual retained backing capacities for a worker reservation.
    pub const fn filter_reservation_bytes(resampler: Resampler) -> usize {
        bank_bytes(resampler)
    }
    pub fn filter_backing_bytes(&self) -> Option<usize> {
        self.bank
            .coefficients
            .capacity()
            .checked_mul(std::mem::size_of::<f64>())
    }
    pub fn map_backing_bytes(&self) -> Option<usize> {
        self.map
            .segments
            .capacity()
            .checked_mul(std::mem::size_of::<MapSegment>())
    }

    /// Return a conservative halo for at most 4096 output frames. Positions
    /// outside the complete source are zero, just as in resident rendering.
    pub fn required_source_range(
        &self,
        output_start: u64,
        count: usize,
    ) -> Result<std::ops::Range<u64>, Error> {
        if count == 0 || count > 4096 {
            return Err(Error::Invalid("invalid repitch window length"));
        }
        let output_extent = self
            .map
            .segments
            .last()
            .ok_or(Error::Invalid("empty audio map"))?
            .output_end;
        let end = output_start
            .checked_add(count as u64)
            .filter(|end| *end <= output_extent)
            .ok_or(Error::Invalid("repitch window exceeds output extent"))?;
        let first = self
            .map
            .position_q32(i128::from(output_start))?
            .div_euclid(Q32);
        let last = self.map.position_q32(i128::from(end - 1))?.div_euclid(Q32);
        let half = match self.bank.resampler {
            Resampler::V1 => TAPS / 2,
            Resampler::V2 => V2_MAX_TAPS / 2,
        } as i128;
        let limit = i128::from(self.source_frames);
        Ok((first - (half - 1)).clamp(0, limit) as u64..(last + half + 1).clamp(0, limit) as u64)
    }

    /// Render an exact output window from its requested halo. Arbitrary window
    /// order is supported; cancellation may leave output partially written.
    pub fn render(
        &mut self,
        output_start: u64,
        source_start: u64,
        source: &[Frame],
        output: &mut [Frame],
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<(), Error> {
        let range = self.required_source_range(output_start, output.len())?;
        if source_start != range.start || source.len() as u64 != range.end - range.start {
            return Err(Error::Invalid("incomplete repitch source window"));
        }
        let mut work = Work {
            cancel,
            used: 0,
            limit: MAX_WORK_UNITS,
            scratch: 0,
            base_scratch: 0,
            resampler: self.bank.resampler,
        };
        let mut seg_cursor = self.map.segment_index(output_start);
        let mut active_seg = usize::MAX;
        for (index, target) in output.iter_mut().enumerate() {
            if index % 1024 == 0 {
                work.check(1024 * V2_MAX_TAPS as u64)?;
            }
            let frame = output_start + index as u64;
            let segment = self.map.advance_segment(&mut seg_cursor, frame);
            let position = TimeMap::segment_position_q32(segment, i128::from(frame))?;
            if seg_cursor != active_seg {
                self.bank
                    .set_rate(TimeMap::segment_rate(segment), &mut work)?;
                active_seg = seg_cursor;
            }
            *target =
                finite(
                    self.bank
                        .sample_window_f32(position, range.start, range.end, source),
                )?;
        }
        Ok(())
    }
}

impl PitchWindow {
    /// Maximum coefficient payload requested during construction for this law.
    /// The caller must compare actual retained capacity against its reservation.
    pub const fn filter_reservation_bytes(resampler: Resampler) -> usize {
        bank_bytes(resampler)
    }

    /// Actual retained coefficient capacity, excluding this inline value.
    pub fn filter_backing_bytes(&self) -> Option<usize> {
        self.bank
            .coefficients
            .capacity()
            .checked_mul(std::mem::size_of::<f64>())
    }

    /// Prepare the same filter and fixed-point pitch used by resident rendering.
    pub fn new(
        source_frames: u64,
        pitch_cents: i16,
        resampler: Resampler,
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<Self, Error> {
        if source_frames == 0 || source_frames > (1_u64 << 36) {
            return Err(Error::Invalid("invalid pitch window extent"));
        }
        validate_stretch_ratio(1.0, Mode::Resample, pitch_cents)?;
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
        let bank = Bandlimited::new(pitch, &mut work)?;
        Ok(Self {
            source_frames,
            pitch_q32: (pitch * Q32 as f64).round() as i128,
            bank,
        })
    }

    /// Return the complete, clipped source halo needed for an output window.
    /// Output windows are limited to 4096 frames and must lie in the clip.
    pub fn required_source_range(
        &self,
        output_start: u64,
        count: usize,
    ) -> Result<std::ops::Range<u64>, Error> {
        if count == 0 || count > 4096 {
            return Err(Error::Invalid("invalid pitch window length"));
        }
        let end = output_start
            .checked_add(count as u64)
            .filter(|end| *end <= self.source_frames)
            .ok_or(Error::Invalid("pitch window exceeds output extent"))?;
        let first = i128::from(output_start) * self.pitch_q32 / Q32;
        let last = i128::from(end - 1) * self.pitch_q32 / Q32;
        let half = (self.bank.taps / 2) as i128;
        let limit = i128::from(self.source_frames);
        let start = (first - (half - 1)).clamp(0, limit) as u64;
        let end = (last + half + 1).clamp(0, limit) as u64;
        Ok(start..end)
    }

    /// Render from exactly the requested halo. Samples outside the full source
    /// are zero, as in the resident renderer; missing in-range PCM is an error.
    /// An error or cancellation can leave the output partially written.
    pub fn render(
        &self,
        output_start: u64,
        source_start: u64,
        source: &[Frame],
        output: &mut [Frame],
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<(), Error> {
        let range = self.required_source_range(output_start, output.len())?;
        if source_start != range.start || source.len() as u64 != range.end - range.start {
            return Err(Error::Invalid("incomplete pitch source window"));
        }
        for (index, target) in output.iter_mut().enumerate() {
            if index % 1024 == 0 && cancel() {
                return Err(Error::Cancelled);
            }
            let position = i128::from(output_start + index as u64) * self.pitch_q32;
            *target =
                finite(
                    self.bank
                        .sample_window_f32(position, range.start, range.end, source),
                )?;
        }
        Ok(())
    }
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
impl Bandlimited {
    pub(super) fn backing_bytes(&self) -> Option<usize> {
        self.coefficients
            .capacity()
            .checked_mul(std::mem::size_of::<f64>())
    }
    pub(super) fn new(rate: f64, work: &mut Work<'_>) -> Result<Self, Error> {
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
    pub(super) fn set_rate(&mut self, rate: f64, work: &mut Work<'_>) -> Result<(), Error> {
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
    #[inline(always)]
    fn active_taps(&self) -> usize {
        match self.resampler {
            Resampler::V1 => TAPS,
            Resampler::V2 => self.taps,
        }
    }
    #[inline]
    pub(super) fn sample_slice_f64(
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
    fn sample_window_f32(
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
    pub(super) fn sample(&self, input: Input<'_>, position_q32: i128) -> [f64; 2] {
        self.sample_interval(input, position_q32, None)
    }
    #[inline]
    fn sample_interval(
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
        self.sample_with(position_q32, |at| {
            input.frame(interval.map_or(at, |(start, end)| at.clamp(start, end)))
        })
    }
    pub(super) fn sample_with(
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
    fn dot_f32_x4_v1(
        &self,
        region: &[Frame],
        offsets: [usize; 4],
        phases: [usize; 4],
    ) -> [[f64; 2]; 4] {
        let mut l0 = 0.0_f64;
        let mut r0 = 0.0_f64;
        let mut l1 = 0.0_f64;
        let mut r1 = 0.0_f64;
        let mut l2 = 0.0_f64;
        let mut r2 = 0.0_f64;
        let mut l3 = 0.0_f64;
        let mut r3 = 0.0_f64;
        if phases[0] == phases[1]
            && phases[1] == phases[2]
            && phases[2] == phases[3]
            && offsets[1] == offsets[0] + 1
            && offsets[2] == offsets[0] + 2
            && offsets[3] == offsets[0] + 3
        {
            let coeffs: &[f64; TAPS] =
                match self.coefficients[phases[0] * TAPS..(phases[0] + 1) * TAPS].try_into() {
                    Ok(array) => array,
                    Err(_) => return [[0.0; 2]; 4],
                };
            let src = &region[offsets[0]..offsets[0] + TAPS + 3];
            for i in 0..TAPS {
                let c = coeffs[i];
                let s0 = src[i];
                let s1 = src[i + 1];
                let s2 = src[i + 2];
                let s3 = src[i + 3];
                l0 += f64::from(s0[0]) * c;
                r0 += f64::from(s0[1]) * c;
                l1 += f64::from(s1[0]) * c;
                r1 += f64::from(s1[1]) * c;
                l2 += f64::from(s2[0]) * c;
                r2 += f64::from(s2[1]) * c;
                l3 += f64::from(s3[0]) * c;
                r3 += f64::from(s3[1]) * c;
            }
            return [[l0, r0], [l1, r1], [l2, r2], [l3, r3]];
        }
        let f0 = &region[offsets[0]..offsets[0] + TAPS];
        let f1 = &region[offsets[1]..offsets[1] + TAPS];
        let f2 = &region[offsets[2]..offsets[2] + TAPS];
        let f3 = &region[offsets[3]..offsets[3] + TAPS];
        let c0 = &self.coefficients[phases[0] * TAPS..(phases[0] + 1) * TAPS];
        let c1 = &self.coefficients[phases[1] * TAPS..(phases[1] + 1) * TAPS];
        let c2 = &self.coefficients[phases[2] * TAPS..(phases[2] + 1) * TAPS];
        let c3 = &self.coefficients[phases[3] * TAPS..(phases[3] + 1) * TAPS];
        for i in 0..TAPS {
            let k0 = c0[i];
            l0 += f64::from(f0[i][0]) * k0;
            r0 += f64::from(f0[i][1]) * k0;
            let k1 = c1[i];
            l1 += f64::from(f1[i][0]) * k1;
            r1 += f64::from(f1[i][1]) * k1;
            let k2 = c2[i];
            l2 += f64::from(f2[i][0]) * k2;
            r2 += f64::from(f2[i][1]) * k2;
            let k3 = c3[i];
            l3 += f64::from(f3[i][0]) * k3;
            r3 += f64::from(f3[i][1]) * k3;
        }
        [[l0, r0], [l1, r1], [l2, r2], [l3, r3]]
    }
    #[inline]
    fn dot_f32_x4_v2(
        &self,
        region: &[Frame],
        offsets: [usize; 4],
        phases: [usize; 4],
        blends: [f64; 4],
    ) -> [[f64; 2]; 4] {
        let taps = self.taps;
        let mut l0 = 0.0_f64;
        let mut r0 = 0.0_f64;
        let mut l1 = 0.0_f64;
        let mut r1 = 0.0_f64;
        let mut l2 = 0.0_f64;
        let mut r2 = 0.0_f64;
        let mut l3 = 0.0_f64;
        let mut r3 = 0.0_f64;
        if phases[0] == phases[1]
            && phases[1] == phases[2]
            && phases[2] == phases[3]
            && blends[0].to_bits() == blends[1].to_bits()
            && blends[1].to_bits() == blends[2].to_bits()
            && blends[2].to_bits() == blends[3].to_bits()
            && offsets[1] == offsets[0] + 1
            && offsets[2] == offsets[0] + 2
            && offsets[3] == offsets[0] + 3
        {
            let low = &self.coefficients[phases[0] * taps..(phases[0] + 1) * taps];
            let high = &self.coefficients[(phases[0] + 1) * taps..(phases[0] + 2) * taps];
            let b = blends[0];
            let src = &region[offsets[0]..offsets[0] + taps + 3];
            for i in 0..taps {
                let c = low[i] + (high[i] - low[i]) * b;
                let s0 = src[i];
                let s1 = src[i + 1];
                let s2 = src[i + 2];
                let s3 = src[i + 3];
                l0 += f64::from(s0[0]) * c;
                r0 += f64::from(s0[1]) * c;
                l1 += f64::from(s1[0]) * c;
                r1 += f64::from(s1[1]) * c;
                l2 += f64::from(s2[0]) * c;
                r2 += f64::from(s2[1]) * c;
                l3 += f64::from(s3[0]) * c;
                r3 += f64::from(s3[1]) * c;
            }
            return [[l0, r0], [l1, r1], [l2, r2], [l3, r3]];
        }
        let f0 = &region[offsets[0]..offsets[0] + taps];
        let f1 = &region[offsets[1]..offsets[1] + taps];
        let f2 = &region[offsets[2]..offsets[2] + taps];
        let f3 = &region[offsets[3]..offsets[3] + taps];
        let lo0 = &self.coefficients[phases[0] * taps..(phases[0] + 1) * taps];
        let hi0 = &self.coefficients[(phases[0] + 1) * taps..(phases[0] + 2) * taps];
        let lo1 = &self.coefficients[phases[1] * taps..(phases[1] + 1) * taps];
        let hi1 = &self.coefficients[(phases[1] + 1) * taps..(phases[1] + 2) * taps];
        let lo2 = &self.coefficients[phases[2] * taps..(phases[2] + 1) * taps];
        let hi2 = &self.coefficients[(phases[2] + 1) * taps..(phases[2] + 2) * taps];
        let lo3 = &self.coefficients[phases[3] * taps..(phases[3] + 1) * taps];
        let hi3 = &self.coefficients[(phases[3] + 1) * taps..(phases[3] + 2) * taps];
        let [b0, b1, b2, b3] = blends;
        for i in 0..taps {
            let k0 = lo0[i] + (hi0[i] - lo0[i]) * b0;
            l0 += f64::from(f0[i][0]) * k0;
            r0 += f64::from(f0[i][1]) * k0;
            let k1 = lo1[i] + (hi1[i] - lo1[i]) * b1;
            l1 += f64::from(f1[i][0]) * k1;
            r1 += f64::from(f1[i][1]) * k1;
            let k2 = lo2[i] + (hi2[i] - lo2[i]) * b2;
            l2 += f64::from(f2[i][0]) * k2;
            r2 += f64::from(f2[i][1]) * k2;
            let k3 = lo3[i] + (hi3[i] - lo3[i]) * b3;
            l3 += f64::from(f3[i][0]) * k3;
            r3 += f64::from(f3[i][1]) * k3;
        }
        [[l0, r0], [l1, r1], [l2, r2], [l3, r3]]
    }
    /// Sample four positions in lockstep with exact left-to-right per-output tap
    /// accumulation, saturating independent FP pipelines when all four read
    /// contiguous non-looping, envelope-free source frames.
    #[inline]
    pub(super) fn sample_batch4(
        &self,
        input: Input<'_>,
        positions_q32: [i128; 4],
    ) -> [[f64; 2]; 4] {
        if input.envelope.is_empty() && !input.looping {
            let taps = self.active_taps();
            let half_minus_one = (taps / 2 - 1) as i128;
            let region_len = input.region_length as usize;
            let region_start = input.region_start as usize;
            if let Some(region) = input.frames.get(region_start..region_start + region_len)
                && region_len >= taps
            {
                let max_offset = (region_len - taps) as i128;
                let s0 = split_q32(positions_q32[0]);
                let s1 = split_q32(positions_q32[1]);
                let s2 = split_q32(positions_q32[2]);
                let s3 = split_q32(positions_q32[3]);
                let f0 = s0.0 - half_minus_one;
                let f1 = s1.0 - half_minus_one;
                let f2 = s2.0 - half_minus_one;
                let f3 = s3.0 - half_minus_one;
                let no_bypass =
                    self.rate > 1.0 || (s0.1 != 0 && s1.1 != 0 && s2.1 != 0 && s3.1 != 0);
                if no_bypass
                    && f0 >= 0
                    && f0 <= max_offset
                    && f1 >= 0
                    && f1 <= max_offset
                    && f2 >= 0
                    && f2 <= max_offset
                    && f3 >= 0
                    && f3 <= max_offset
                {
                    let offsets = [f0 as usize, f1 as usize, f2 as usize, f3 as usize];
                    let (p0, b0) = phase_and_blend(s0.1);
                    let (p1, b1) = phase_and_blend(s1.1);
                    let (p2, b2) = phase_and_blend(s2.1);
                    let (p3, b3) = phase_and_blend(s3.1);
                    return match self.resampler {
                        Resampler::V1 => self.dot_f32_x4_v1(region, offsets, [p0, p1, p2, p3]),
                        Resampler::V2 => {
                            self.dot_f32_x4_v2(region, offsets, [p0, p1, p2, p3], [b0, b1, b2, b3])
                        }
                    };
                }
            }
        }
        [
            self.sample(input, positions_q32[0]),
            self.sample(input, positions_q32[1]),
            self.sample(input, positions_q32[2]),
            self.sample(input, positions_q32[3]),
        ]
    }
    #[inline]
    pub(super) fn sample_batch4_float(
        &self,
        input: Input<'_>,
        positions: [f64; 4],
    ) -> [[f64; 2]; 4] {
        self.sample_batch4(
            input,
            [
                (positions[0] * Q32 as f64).round() as i128,
                (positions[1] * Q32 as f64).round() as i128,
                (positions[2] * Q32 as f64).round() as i128,
                (positions[3] * Q32 as f64).round() as i128,
            ],
        )
    }
    #[inline]
    pub(super) fn sample_batch4_slice_f64(
        &self,
        positions_q32: [i128; 4],
        source_start: i128,
        source: &[[f64; 2]],
    ) -> Option<[[f64; 2]; 4]> {
        let taps = self.active_taps();
        let half_minus_one = (taps / 2 - 1) as i128;
        let s0 = split_q32(positions_q32[0]);
        let s1 = split_q32(positions_q32[1]);
        let s2 = split_q32(positions_q32[2]);
        let s3 = split_q32(positions_q32[3]);
        let no_bypass = self.rate > 1.0 || (s0.1 != 0 && s1.1 != 0 && s2.1 != 0 && s3.1 != 0);
        if no_bypass && source.len() >= taps {
            let max_offset = (source.len() - taps) as i128;
            let f0 = s0.0 - half_minus_one - source_start;
            let f1 = s1.0 - half_minus_one - source_start;
            let f2 = s2.0 - half_minus_one - source_start;
            let f3 = s3.0 - half_minus_one - source_start;
            if f0 >= 0
                && f0 <= max_offset
                && f1 >= 0
                && f1 <= max_offset
                && f2 >= 0
                && f2 <= max_offset
                && f3 >= 0
                && f3 <= max_offset
            {
                let [o0, o1, o2, o3] = [f0 as usize, f1 as usize, f2 as usize, f3 as usize];
                let (p0, b0) = phase_and_blend(s0.1);
                let (p1, b1) = phase_and_blend(s1.1);
                let (p2, b2) = phase_and_blend(s2.1);
                let (p3, b3) = phase_and_blend(s3.1);
                let mut l0 = 0.0_f64;
                let mut r0 = 0.0_f64;
                let mut l1 = 0.0_f64;
                let mut r1 = 0.0_f64;
                let mut l2 = 0.0_f64;
                let mut r2 = 0.0_f64;
                let mut l3 = 0.0_f64;
                let mut r3 = 0.0_f64;
                match self.resampler {
                    Resampler::V1 => {
                        if p0 == p1
                            && p1 == p2
                            && p2 == p3
                            && o1 == o0 + 1
                            && o2 == o0 + 2
                            && o3 == o0 + 3
                        {
                            let coeffs = &self.coefficients[p0 * TAPS..(p0 + 1) * TAPS];
                            let src = &source[o0..o0 + TAPS + 3];
                            for i in 0..TAPS {
                                let c = coeffs[i];
                                l0 += src[i][0] * c;
                                r0 += src[i][1] * c;
                                l1 += src[i + 1][0] * c;
                                r1 += src[i + 1][1] * c;
                                l2 += src[i + 2][0] * c;
                                r2 += src[i + 2][1] * c;
                                l3 += src[i + 3][0] * c;
                                r3 += src[i + 3][1] * c;
                            }
                        } else {
                            let c0 = &self.coefficients[p0 * TAPS..(p0 + 1) * TAPS];
                            let c1 = &self.coefficients[p1 * TAPS..(p1 + 1) * TAPS];
                            let c2 = &self.coefficients[p2 * TAPS..(p2 + 1) * TAPS];
                            let c3 = &self.coefficients[p3 * TAPS..(p3 + 1) * TAPS];
                            let a0 = &source[o0..o0 + TAPS];
                            let a1 = &source[o1..o1 + TAPS];
                            let a2 = &source[o2..o2 + TAPS];
                            let a3 = &source[o3..o3 + TAPS];
                            for i in 0..TAPS {
                                let k0 = c0[i];
                                l0 += a0[i][0] * k0;
                                r0 += a0[i][1] * k0;
                                let k1 = c1[i];
                                l1 += a1[i][0] * k1;
                                r1 += a1[i][1] * k1;
                                let k2 = c2[i];
                                l2 += a2[i][0] * k2;
                                r2 += a2[i][1] * k2;
                                let k3 = c3[i];
                                l3 += a3[i][0] * k3;
                                r3 += a3[i][1] * k3;
                            }
                        }
                    }
                    Resampler::V2 => {
                        if p0 == p1
                            && p1 == p2
                            && p2 == p3
                            && b0.to_bits() == b1.to_bits()
                            && b1.to_bits() == b2.to_bits()
                            && b2.to_bits() == b3.to_bits()
                            && o1 == o0 + 1
                            && o2 == o0 + 2
                            && o3 == o0 + 3
                        {
                            let lo = &self.coefficients[p0 * taps..(p0 + 1) * taps];
                            let hi = &self.coefficients[(p0 + 1) * taps..(p0 + 2) * taps];
                            let src = &source[o0..o0 + taps + 3];
                            for i in 0..taps {
                                let c = lo[i] + (hi[i] - lo[i]) * b0;
                                l0 += src[i][0] * c;
                                r0 += src[i][1] * c;
                                l1 += src[i + 1][0] * c;
                                r1 += src[i + 1][1] * c;
                                l2 += src[i + 2][0] * c;
                                r2 += src[i + 2][1] * c;
                                l3 += src[i + 3][0] * c;
                                r3 += src[i + 3][1] * c;
                            }
                        } else {
                            let lo0 = &self.coefficients[p0 * taps..(p0 + 1) * taps];
                            let hi0 = &self.coefficients[(p0 + 1) * taps..(p0 + 2) * taps];
                            let lo1 = &self.coefficients[p1 * taps..(p1 + 1) * taps];
                            let hi1 = &self.coefficients[(p1 + 1) * taps..(p1 + 2) * taps];
                            let lo2 = &self.coefficients[p2 * taps..(p2 + 1) * taps];
                            let hi2 = &self.coefficients[(p2 + 1) * taps..(p2 + 2) * taps];
                            let lo3 = &self.coefficients[p3 * taps..(p3 + 1) * taps];
                            let hi3 = &self.coefficients[(p3 + 1) * taps..(p3 + 2) * taps];
                            let a0 = &source[o0..o0 + taps];
                            let a1 = &source[o1..o1 + taps];
                            let a2 = &source[o2..o2 + taps];
                            let a3 = &source[o3..o3 + taps];
                            for i in 0..taps {
                                let k0 = lo0[i] + (hi0[i] - lo0[i]) * b0;
                                l0 += a0[i][0] * k0;
                                r0 += a0[i][1] * k0;
                                let k1 = lo1[i] + (hi1[i] - lo1[i]) * b1;
                                l1 += a1[i][0] * k1;
                                r1 += a1[i][1] * k1;
                                let k2 = lo2[i] + (hi2[i] - lo2[i]) * b2;
                                l2 += a2[i][0] * k2;
                                r2 += a2[i][1] * k2;
                                let k3 = lo3[i] + (hi3[i] - lo3[i]) * b3;
                                l3 += a3[i][0] * k3;
                                r3 += a3[i][1] * k3;
                            }
                        }
                    }
                }
                return Some([[l0, r0], [l1, r1], [l2, r2], [l3, r3]]);
            }
        }
        Some([
            self.sample_slice_f64(positions_q32[0], source_start, source)?,
            self.sample_slice_f64(positions_q32[1], source_start, source)?,
            self.sample_slice_f64(positions_q32[2], source_start, source)?,
            self.sample_slice_f64(positions_q32[3], source_start, source)?,
        ])
    }
    #[inline]
    pub(super) fn sample_float(&self, input: Input<'_>, position: f64) -> [f64; 2] {
        self.sample(input, (position * Q32 as f64).round() as i128)
    }
    pub(super) fn sample_float_cached(
        &self,
        position: f64,
        cache: &mut FrameCache<'_>,
    ) -> [f64; 2] {
        self.sample_with((position * Q32 as f64).round() as i128, |at| {
            cache.frame(at)
        })
    }
    pub(super) fn sample_segment(
        &self,
        input: Input<'_>,
        position: f64,
        start: i128,
        end: i128,
    ) -> [f64; 2] {
        self.sample_interval(
            input,
            (position * Q32 as f64).round() as i128,
            Some((start, end)),
        )
    }

    pub(super) fn try_sample_with<E>(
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

    pub(super) fn try_sample_segment<E>(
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

/// Modified Bessel function of the first kind, order zero (power series).
fn bessel_i0(x: f64) -> f64 {
    let quarter = x * x / 4.0;
    let mut term = 1.0;
    let mut sum = 1.0;
    for k in 1..64 {
        term *= quarter / (k * k) as f64;
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    use crate::GainPoint;

    fn segmented_map(rates: &[(u64, u64)], frames_per_segment: u64) -> TimeMap {
        let mut source = 0_i128;
        let segments = rates
            .iter()
            .enumerate()
            .map(|(i, &(numerator, denominator))| {
                let start = source;
                source += i128::from(frames_per_segment) * i128::from(numerator) * Q32
                    / i128::from(denominator);
                MapSegment {
                    output_start: i as u64 * frames_per_segment,
                    output_end: (i as u64 + 1) * frames_per_segment,
                    source_start_q32: start,
                    source_end_q32: source,
                }
            })
            .collect();
        TimeMap::new_streamed(segments, rates.len() as u64 * frames_per_segment).unwrap()
    }

    #[test]
    fn repitch_rate_changes_match_independently_rebuilt_filters() {
        let map = segmented_map(&[(1, 2), (3, 4), (1, 1), (3, 2), (1, 2), (3, 4)], 32);
        let source: Vec<_> = (0..512)
            .map(|i| [(i as f32 * 0.031).sin(), (i as f32 * 0.047).cos()])
            .collect();
        for law in [Resampler::V1, Resampler::V2] {
            let mut window =
                RepitchWindow::new(source.len() as u64, map.clone(), law, &mut || false).unwrap();
            let range = window.required_source_range(0, 192).unwrap();
            let mut actual = [[0.0; 2]; 192];
            window
                .render(
                    0,
                    range.start,
                    &source[range.start as usize..range.end as usize],
                    &mut actual,
                    &mut || false,
                )
                .unwrap();
            let mut bank = None;
            for (i, actual) in actual.iter().enumerate() {
                if i % 32 == 0 {
                    let mut cancel = || false;
                    let mut work = Work {
                        cancel: &mut cancel,
                        used: 0,
                        limit: MAX_WORK_UNITS,
                        scratch: 0,
                        base_scratch: 0,
                        resampler: law,
                    };
                    bank = Some(Bandlimited::new(map.rate_at(i as u64), &mut work).unwrap());
                }
                let bank = bank.as_ref().unwrap();
                let expected = finite(bank.sample_with(
                    map.position_q32(i as i128).unwrap(),
                    |at| {
                        usize::try_from(at)
                            .ok()
                            .and_then(|at| source.get(at))
                            .map_or([0.0; 2], |frame| [f64::from(frame[0]), f64::from(frame[1])])
                    },
                ))
                .unwrap();
                assert_eq!(*actual, expected, "law {law:?}, frame {i}");
            }
            // Cancellation on a changed segment must leave that segment
            // untouched, and the same prepared window must remain reusable.
            let mut interrupted =
                RepitchWindow::new(source.len() as u64, map.clone(), law, &mut || false).unwrap();
            let mut partial = [[-9.0; 2]; 192];
            let mut checks = 0;
            let error = interrupted
                .render(
                    0,
                    range.start,
                    &source[range.start as usize..range.end as usize],
                    &mut partial,
                    &mut || {
                        checks += 1;
                        checks == 2
                    },
                )
                .unwrap_err();
            assert_eq!(error, Error::Cancelled);
            assert!(partial[32..].iter().all(|frame| *frame == [-9.0; 2]));
            interrupted
                .render(
                    0,
                    range.start,
                    &source[range.start as usize..range.end as usize],
                    &mut partial,
                    &mut || false,
                )
                .unwrap();
            assert_eq!(partial, actual);
        }
    }

    #[test]
    #[ignore = "explicit optimized window timing profile"]
    fn segmented_repitch_window_profile() {
        use std::time::Instant;
        let rates: Vec<_> = (0..32)
            .map(|i| if i % 2 == 0 { (1, 2) } else { (3, 4) })
            .collect();
        let map = segmented_map(&rates, 128);
        let source: Vec<_> = (0..4096)
            .map(|i| [(i as f32 * 0.013).sin(), (i as f32 * 0.017).cos()])
            .collect();
        let mut window =
            RepitchWindow::new(source.len() as u64, map, Resampler::V2, &mut || false).unwrap();
        let range = window.required_source_range(0, 4096).unwrap();
        let source_window = &source[range.start as usize..range.end as usize];
        let mut output = [[0.0; 2]; 4096];
        let mut samples = Vec::new();
        for iteration in 0..8 {
            let start = Instant::now();
            window
                .render(0, range.start, source_window, &mut output, &mut || false)
                .unwrap();
            if iteration >= 3 {
                samples.push(start.elapsed().as_nanos());
            }
        }
        samples.sort_unstable();
        let checksum = output
            .iter()
            .flatten()
            .fold(0u64, |n, value| n.wrapping_add(u64::from(value.to_bits())));
        eprintln!(
            "repitch_window rate=48000 output=4096 segments=32 slopes=0.5,0.75 law=v2 warmup=3 samples=5 p50_ns={} checksum={checksum}",
            samples[2]
        );
    }

    #[test]
    fn cached_samples_match_uncached_for_loops_edges_collisions_and_envelopes() {
        let frames: Vec<_> = (0..300)
            .map(|i| [i as f32 / 300.0, -(i as f32) / 500.0])
            .collect();
        let envelope = [
            GainPoint {
                source_frame: 0,
                gain_q16: 12000,
            },
            GainPoint {
                source_frame: 200,
                gain_q16: 90000,
            },
        ];
        for resampler in [Resampler::V1, Resampler::V2] {
            let mut cancel = || false;
            let mut work = Work {
                cancel: &mut cancel,
                used: 0,
                limit: MAX_WORK_UNITS,
                scratch: 0,
                base_scratch: 0,
                resampler,
            };
            let bank = Bandlimited::new(1.3, &mut work).unwrap();
            for looping in [false, true] {
                let input = Input {
                    frames: &frames,
                    sample_rate: 16000,
                    region_start: 11,
                    region_length: 270,
                    phase: if looping { 17 } else { 0 },
                    looping,
                    envelope: &envelope,
                };
                let mut cache = FrameCache::try_new(input).unwrap();
                for position in [-129.5, -1.25, 0.0, 1.75, 127.5, 255.5, 127.5, 269.75, 300.0] {
                    let expected = bank.sample_float(input, position).map(f64::to_bits);
                    assert_eq!(
                        bank.sample_float_cached(position, &mut cache)
                            .map(f64::to_bits),
                        expected
                    );
                }
            }
        }
    }

    #[test]
    fn symmetric_v1_and_v2_tables_match_direct_oracle_bit_for_bit() {
        for rate in [0.5_f64, 1.0, 1.5, 2.5] {
            let mut cancel = || false;
            let mut work = Work {
                cancel: &mut cancel,
                used: 0,
                limit: MAX_WORK_UNITS,
                scratch: 0,
                base_scratch: 0,
                resampler: Resampler::V1,
            };
            let v1 = Bandlimited::new(rate, &mut work).unwrap();
            let cutoff1 = rate.recip().min(1.0);
            for phase in 0..PHASES {
                let fraction = phase as f64 / PHASES as f64;
                let mut row = [0.0_f64; TAPS];
                let mut sum = 0.0;
                for (tap, slot) in row.iter_mut().enumerate() {
                    let x = tap as f64 - (TAPS / 2 - 1) as f64 - fraction;
                    let sinc = if x.abs() < 1e-12 {
                        cutoff1
                    } else {
                        (std::f64::consts::PI * x * cutoff1).sin() / (std::f64::consts::PI * x)
                    };
                    let radius = (x / (TAPS as f64 * 0.5)).clamp(-1.0, 1.0);
                    let window = 0.42
                        + 0.5 * (std::f64::consts::PI * radius).cos()
                        + 0.08 * (2.0 * std::f64::consts::PI * radius).cos();
                    *slot = sinc * window;
                    sum += *slot;
                }
                for (tap, expected) in row.into_iter().enumerate() {
                    let actual = v1.coefficients[phase * TAPS + tap];
                    assert_eq!(
                        actual.to_bits(),
                        (expected / sum).to_bits(),
                        "V1 rate={rate} phase={phase} tap={tap}"
                    );
                }
            }

            work.resampler = Resampler::V2;
            let v2 = Bandlimited::new(rate, &mut work).unwrap();
            let taps = v2.taps;
            let beta = 0.1102 * (V2_STOPBAND_DB - 8.7);
            let transition = (V2_STOPBAND_DB - 7.95) / (2.285 * taps as f64 * std::f64::consts::PI);
            let cutoff2 = if rate <= 1.0 {
                1.0
            } else {
                rate.recip() - transition / 2.0
            };
            let half = taps as f64 * 0.5;
            let norm = bessel_i0(beta);
            for phase in 0..=PHASES {
                let fraction = phase as f64 / PHASES as f64;
                let mut row = vec![0.0_f64; taps];
                let mut sum = 0.0;
                for (tap, slot) in row.iter_mut().enumerate() {
                    let x = tap as f64 - (taps / 2 - 1) as f64 - fraction;
                    let sinc = if x.abs() < 1e-12 {
                        cutoff2
                    } else {
                        (std::f64::consts::PI * x * cutoff2).sin() / (std::f64::consts::PI * x)
                    };
                    let r = (x / half).clamp(-1.0, 1.0);
                    let window = bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / norm;
                    *slot = sinc * window;
                    sum += *slot;
                }
                for (tap, expected) in row.into_iter().enumerate() {
                    let actual = v2.coefficients[phase * taps + tap];
                    assert_eq!(
                        actual.to_bits(),
                        (expected / sum).to_bits(),
                        "V2 rate={rate} phase={phase} tap={tap}"
                    );
                }
            }
        }
    }

    #[test]
    fn sample_batch4_matches_scalar_sample_bit_for_bit() {
        let frames: Vec<_> = (0..1_200)
            .map(|i| {
                [
                    (i as f32 * 0.037).sin() * 0.7,
                    (i as f32 * 0.053).cos() * 0.6,
                ]
            })
            .collect();
        let input = Input {
            frames: &frames,
            sample_rate: 48_000,
            region_start: 17,
            region_length: 1_100,
            phase: 0,
            looping: false,
            envelope: &[],
        };
        let f64_source: Vec<[f64; 2]> = frames
            .iter()
            .map(|f| [f64::from(f[0]), f64::from(f[1])])
            .collect();
        for resampler in [Resampler::V1, Resampler::V2] {
            for rate in [1.0, 1.4] {
                let mut cancel = || false;
                let mut work = Work {
                    cancel: &mut cancel,
                    used: 0,
                    limit: MAX_WORK_UNITS,
                    scratch: 0,
                    base_scratch: 0,
                    resampler,
                };
                let bank = Bandlimited::new(rate, &mut work).unwrap();
                for positions in [
                    [300.33, 301.33, 302.33, 303.33],
                    [300.125, 301.475, 302.825, 304.175],
                    [-2.5, 0.0, 31.25, 1099.5],
                ] {
                    let q32 = positions.map(|p| (p * Q32 as f64).round() as i128);
                    let batch = bank.sample_batch4(input, q32);
                    for k in 0..4 {
                        let scalar = bank.sample(input, q32[k]);
                        assert_eq!(
                            batch[k].map(f64::to_bits),
                            scalar.map(f64::to_bits),
                            "f32 batch4 mismatch law={resampler:?} rate={rate} k={k}"
                        );
                    }
                    if positions[0] >= 256.0 && positions[3] <= 800.0 {
                        let slice_batch =
                            bank.sample_batch4_slice_f64(q32, 0, &f64_source).unwrap();
                        for k in 0..4 {
                            let slice_scalar =
                                bank.sample_slice_f64(q32[k], 0, &f64_source).unwrap();
                            assert_eq!(
                                slice_batch[k].map(f64::to_bits),
                                slice_scalar.map(f64::to_bits),
                                "f64 batch4 mismatch law={resampler:?} rate={rate} k={k}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn contiguous_slice_fast_path_is_bit_exact_to_sample_with() {
        let frames: Vec<_> = (0..1_200)
            .map(|i| {
                [
                    (i as f32 * 0.037).sin() * 0.7,
                    (i as f32 * 0.053).cos() * 0.6,
                ]
            })
            .collect();
        for resampler in [Resampler::V1, Resampler::V2] {
            for rate in [0.75, 1.0, 1.5] {
                let mut cancel = || false;
                let mut work = Work {
                    cancel: &mut cancel,
                    used: 0,
                    limit: MAX_WORK_UNITS,
                    scratch: 0,
                    base_scratch: 0,
                    resampler,
                };
                let bank = Bandlimited::new(rate, &mut work).unwrap();
                for (looping, phase) in [(false, 0), (true, 0), (true, 37)] {
                    let input = Input {
                        frames: &frames,
                        sample_rate: 48_000,
                        region_start: 17,
                        region_length: 1_100,
                        phase,
                        looping,
                        envelope: &[],
                    };
                    for position in [
                        -10.25, 0.0, 31.5, 100.0, 400.375, 512.0, 700.125, 1060.75, 1099.5,
                    ] {
                        let q32 = (position * Q32 as f64).round() as i128;
                        let fast = bank.sample(input, q32).map(f64::to_bits);
                        let slow = bank
                            .sample_with(q32, |at| input.frame(at))
                            .map(f64::to_bits);
                        assert_eq!(
                            fast, slow,
                            "law={resampler:?} rate={rate} loop={looping} pos={position}"
                        );
                        let clamped_fast = bank
                            .sample_segment(input, position, 120, 820)
                            .map(f64::to_bits);
                        let clamped_slow = bank
                            .sample_with(q32, |at| input.frame(at.clamp(120, 820)))
                            .map(f64::to_bits);
                        assert_eq!(
                            clamped_fast, clamped_slow,
                            "clamped law={resampler:?} rate={rate} loop={looping} pos={position}"
                        );
                    }
                }
            }
        }
    }
}
