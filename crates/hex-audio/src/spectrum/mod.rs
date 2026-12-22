//! Bounded, offline stereo spectrum analysis primitives shared by every
//! spectrum view (EQ backgrounds and the project spectrum).
//!
//! The analysis is multi-resolution. A full-rate [`FFT_SIZE`] stage resolves
//! the mids and highs with a short window; a [`BASS_FFT_SIZE`] stage, fed by a
//! rate-dependent cascade of 2:1 decimators ([`SpectrumWindow`]), resolves the
//! bass with a longer window. Display points align the bass stage's local band
//! energy to the shorter full-rate window during transients and crossfade in dB
//! across a sample-rate-derived crossover, avoiding splits during attacks and
//! decays.
//!
//! Each display point reports a sine-calibrated level in dBFS:
//! - a fractional-octave power average of the Hann power spectrum, integrated
//!   exactly over a piecewise-linear interpolation between bins, so sparse bass
//!   bins produce a continuous curve rather than stair steps;
//! - or, where a tonal peak stands well above its local noise reference
//!   (a cell-averaging detector with guard bins), that peak's level after
//!   log-parabolic interpolation, which removes Hann scalloping loss. A
//!   continuous confidence blend avoids a hard jump near the detector threshold.
//!
//! A configurable slope tilts the result around 1 kHz. Time-domain display
//! behavior (attack, release, peak hold) is owned by [`SpectrumBallistics`].
//!
//! This module does not own rolling-window cadence, gaps, freshness or
//! threads. Construction allocates fixed workspaces on the control side;
//! [`SpectrumKernel::analyze`] and [`SpectrumWindow::push`] never allocate.

use std::{error::Error, fmt};

mod ballistics;
mod window;
pub use ballistics::{BallisticsSettings, SpectrumBallistics};
pub use window::SpectrumWindow;

/// Full-rate stage transform length, in frames.
pub const FFT_SIZE: usize = 4096;
/// Decimated bass stage transform length, in decimated frames.
pub const BASS_FFT_SIZE: usize = 2048;
/// Logarithmically spaced display points per frame.
pub const SPECTRUM_BANDS: usize = 256;
pub const MIN_FREQUENCY_HZ: f64 = 20.0;
pub const MAX_FREQUENCY_HZ: f64 = 20_000.0;
pub const FLOOR_DBFS: f32 = -120.0;

const MIN_SAMPLE_RATE_HZ: u32 = hex_lattice_contract::MIN_DEVICE_SAMPLE_RATE;
const MAX_SAMPLE_RATE_HZ: u32 = hex_lattice_contract::MAX_DEVICE_SAMPLE_RATE;
/// The bass stage runs at the highest rate of the form `rate / 2^n`, n <= 3,
/// that stays at or above this rate.
const MIN_BASS_RATE_HZ: u32 = 4_000;
const SLOPE_PIVOT_HZ: f64 = 1_000.0;
/// Bass weight is 1 below `CROSSOVER_BINS` full-rate bins and 0 above twice
/// that, blended with a smoothstep curve in dB in between.
const CROSSOVER_BINS: f64 = 16.0;
/// Half-width, in full-rate bins, for matching the decimated bass stage's
/// transient envelope against the shorter full-rate window over the same band.
const ALIGN_HALF_WIDTH_BINS: f64 = 5.0;
/// Fade local transient alignment in above the lowest two full-rate bins so
/// sub-bass tones whose negative-frequency Hann lobe reaches bin 0 keep exact
/// phase-independent bass-stage calibration at every rate.
const ALIGN_MIN_BINS: f64 = 2.0;
const ALIGN_FULL_BINS: f64 = 3.5;
/// Soft deadzone knee, in dB, for local bass-vs-high transient alignment.
/// Suppresses steady-state random noise jitter around 0 dB while tracking real
/// transient attacks and decays within ~3 dB of the shorter full-rate window.
const ALIGN_DEADZONE_DB: f64 = 3.0;
const MAX_ALIGN_DB: f64 = 40.0;
/// Hann main lobe half-width plus one bin excluded around a peak candidate.
const GUARD_BINS: usize = 3;
/// Reference bins averaged on each side of the guard.
const REFERENCE_BINS: usize = 8;
/// Blend tonal correction over 12..18 dB above the local noise reference.
/// A hard classifier makes a tiny input change jump the display by many dB.
const TONAL_LOW_RATIO: f64 = 15.848_931_924_611_133;
const TONAL_HIGH_RATIO: f64 = 63.095_734_448_019_33;
const SILENT_POWER: f64 = 1.0e-12;
/// Smoothed (non-tonal) power is expressed per this bandwidth, the finest
/// bass-stage resolution at any supported rate (4000 Hz / 2048). Broadband
/// material therefore reads the same through both stages and at every sample
/// rate, while detected tones keep their calibrated sine level.
const REFERENCE_BANDWIDTH_HZ: f64 = MIN_BASS_RATE_HZ as f64 / BASS_FFT_SIZE as f64;

/// Frequency-domain display options.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpectrumSettings {
    /// Tilt added around 1 kHz, in dB per octave. Valid range -12..=12.
    pub slope_db_per_octave: f32,
    /// Power-averaging width, in octaves. Valid range 0..=1; zero disables.
    pub smoothing_octaves: f32,
}

impl SpectrumSettings {
    pub const DEFAULT: Self = Self {
        slope_db_per_octave: 4.5,
        smoothing_octaves: 1.0 / 24.0,
    };

    fn is_valid(self) -> bool {
        self.slope_db_per_octave.is_finite()
            && (-12.0..=12.0).contains(&self.slope_db_per_octave)
            && self.smoothing_octaves.is_finite()
            && (0.0..=1.0).contains(&self.smoothing_octaves)
    }
}

impl Default for SpectrumSettings {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpectrumError {
    InvalidSampleRate(u32),
    InvalidSettings,
    WindowNotReady,
    SampleRateMismatch { kernel: u32, window: u32 },
    NonFiniteSample { frame: usize, channel: usize },
}

impl fmt::Display for SpectrumError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSampleRate(rate) => {
                write!(
                    formatter,
                    "spectrum sample rate {rate} is outside {MIN_SAMPLE_RATE_HZ}..={MAX_SAMPLE_RATE_HZ} hz"
                )
            }
            Self::InvalidSettings => formatter.write_str("spectrum settings are out of range"),
            Self::WindowNotReady => {
                write!(
                    formatter,
                    "spectrum window holds fewer than {FFT_SIZE} frames"
                )
            }
            Self::SampleRateMismatch { kernel, window } => write!(
                formatter,
                "spectrum window rate {window} hz does not match kernel rate {kernel} hz"
            ),
            Self::NonFiniteSample { frame, channel } => {
                write!(
                    formatter,
                    "spectrum input frame {frame} channel {channel} is not finite"
                )
            }
        }
    }
}

impl Error for SpectrumError {}

#[derive(Clone, Debug, PartialEq)]
pub struct SpectrumFrame {
    pub sample_rate_hz: u32,
    /// Displayed level per point, in dBFS with a -120 dBFS floor. A full-scale
    /// sine reads 0 dBFS at the slope pivot. Raw kernel output until a
    /// [`SpectrumBallistics`] update smooths it.
    pub bins_dbfs: [f32; SPECTRUM_BANDS],
    /// Held peak per point, in the same scale. Equal to `bins_dbfs` in raw
    /// kernel output; [`SpectrumBallistics`] holds and slowly releases it.
    pub peak_dbfs: [f32; SPECTRUM_BANDS],
}

impl SpectrumFrame {
    pub fn silent(sample_rate_hz: u32) -> Self {
        Self {
            sample_rate_hz,
            bins_dbfs: [FLOOR_DBFS; SPECTRUM_BANDS],
            peak_dbfs: [FLOOR_DBFS; SPECTRUM_BANDS],
        }
    }
}

mod stage;
use stage::Stage;

#[derive(Clone, Copy)]
struct Point {
    center_hz: f64,
    bass_weight: f64,
    align_weight: f64,
    align_low_hz: f64,
    align_high_hz: f64,
    slope_db: f32,
}

/// Multi-resolution FFT, smoothing and tonal-peak reducer for one sample rate.
pub struct SpectrumKernel {
    sample_rate_hz: u32,
    settings: SpectrumSettings,
    smoothing_ratio: f64,
    bass_limit_hz: f64,
    points: Box<[Point; SPECTRUM_BANDS]>,
    high: Stage,
    bass: Stage,
}

impl SpectrumKernel {
    pub(crate) fn heap_storage_quote() -> Option<usize> {
        Stage::storage_quote(FFT_SIZE)?
            .checked_add(Stage::storage_quote(BASS_FFT_SIZE)?)?
            .checked_add(std::mem::size_of::<[Point; SPECTRUM_BANDS]>())
    }

    pub(crate) fn heap_data_bytes(&self) -> Option<usize> {
        self.high
            .data_bytes()?
            .checked_add(self.bass.data_bytes()?)?
            .checked_add(std::mem::size_of_val(self.points.as_ref()))
    }

    /// Construct with [`SpectrumSettings::DEFAULT`].
    pub fn new(sample_rate_hz: u32) -> Result<Self, SpectrumError> {
        Self::with_settings(sample_rate_hz, SpectrumSettings::DEFAULT)
    }

    /// Construct reusable fixed storage for a supported audio sample rate.
    pub fn with_settings(
        sample_rate_hz: u32,
        settings: SpectrumSettings,
    ) -> Result<Self, SpectrumError> {
        validate_rate(sample_rate_hz)?;
        if !settings.is_valid() {
            return Err(SpectrumError::InvalidSettings);
        }
        let rate = f64::from(sample_rate_hz);
        let stages = bass_decimation_stages(sample_rate_hz);
        let input_rates: Vec<f64> = (0..stages)
            .map(|stage| rate / f64::from(1u32 << stage))
            .collect();
        let bass_rate = rate / f64::from(1u32 << stages);
        let high = Stage::new(FFT_SIZE, rate, &[]);
        let bass = Stage::new(BASS_FFT_SIZE, bass_rate, &input_rates);
        let crossover_low = high.resolution_hz * CROSSOVER_BINS;
        let crossover_high = crossover_low * 2.0;
        let nyquist = rate * 0.5;
        let align_half_width_hz = high.resolution_hz * ALIGN_HALF_WIDTH_BINS;
        let slope = f64::from(settings.slope_db_per_octave);
        let points = Box::new(std::array::from_fn(|index| {
            let (low_hz, high_hz) = band_bounds(sample_rate_hz, index);
            let center_hz = (low_hz * high_hz).sqrt();
            let bass_weight = if center_hz <= crossover_low {
                1.0
            } else if center_hz >= crossover_high {
                0.0
            } else {
                1.0 - smoothstep((center_hz / crossover_low).log2())
            };
            let align_weight = smoothstep(
                (center_hz / high.resolution_hz - ALIGN_MIN_BINS)
                    / (ALIGN_FULL_BINS - ALIGN_MIN_BINS),
            );
            let align_low_hz = (center_hz - align_half_width_hz).max(high.resolution_hz);
            let align_high_hz = (align_low_hz + 2.0 * align_half_width_hz).min(nyquist);
            Point {
                center_hz,
                bass_weight,
                align_weight,
                align_low_hz,
                align_high_hz,
                slope_db: (slope * (center_hz / SLOPE_PIVOT_HZ).log2()) as f32,
            }
        }));
        Ok(Self {
            sample_rate_hz,
            settings,
            smoothing_ratio: 2f64.powf(f64::from(settings.smoothing_octaves) * 0.5),
            bass_limit_hz: crossover_high * 2f64.powf(1.0 / 6.0),
            points,
            high,
            bass,
        })
    }

    pub fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    pub fn settings(&self) -> SpectrumSettings {
        self.settings
    }

    /// Analyze the newest complete window without modifying it.
    ///
    /// Stereo power is averaged between channels, so opposite-polarity
    /// material does not cancel. Inputs above full scale may produce positive
    /// dBFS values. The returned peak curve equals the level curve.
    pub fn analyze(&mut self, window: &SpectrumWindow) -> Result<SpectrumFrame, SpectrumError> {
        if window.sample_rate_hz() != self.sample_rate_hz {
            return Err(SpectrumError::SampleRateMismatch {
                kernel: self.sample_rate_hz,
                window: window.sample_rate_hz(),
            });
        }
        if !window.is_ready() {
            return Err(SpectrumError::WindowNotReady);
        }
        let nyquist = f64::from(self.sample_rate_hz) * 0.5;
        self.high.transform(&window.high, window.high_write);
        self.high.detect_tonal(self.sample_rate_hz, nyquist);
        let bass_ready = window.bass_ready();
        if bass_ready {
            self.bass.transform(&window.bass, window.bass_write);
            self.bass
                .detect_tonal(self.sample_rate_hz, self.bass_limit_hz);
        }

        let mut bins_dbfs = [FLOOR_DBFS; SPECTRUM_BANDS];
        for (index, point) in self.points.iter().enumerate() {
            let low = point.center_hz / self.smoothing_ratio;
            let high = point.center_hz * self.smoothing_ratio;
            let bass_weight = if bass_ready { point.bass_weight } else { 0.0 };
            let high_level = if bass_weight < 1.0 {
                self.high.smoothed(low, high).max(self.high.tonal[index])
            } else {
                0.0
            };
            let bass_db = if bass_weight > 0.0 {
                let raw = self.bass.smoothed(low, high).max(self.bass.tonal[index]);
                self.aligned_bass_db(point, index, low, high, raw)
            } else {
                None
            };
            let high_active = bass_weight < 1.0 && high_level > SILENT_POWER;
            if !high_active && bass_db.is_none() {
                continue;
            }
            let high_db = power_to_db(high_level);
            let bass_db = bass_db.unwrap_or(f64::from(FLOOR_DBFS));
            let db = if bass_weight <= 0.0 {
                high_db
            } else if bass_weight >= 1.0 {
                bass_db
            } else {
                bass_weight * bass_db + (1.0 - bass_weight) * high_db
            };
            bins_dbfs[index] = (db as f32 + point.slope_db).max(FLOOR_DBFS);
        }
        Ok(SpectrumFrame {
            sample_rate_hz: self.sample_rate_hz,
            bins_dbfs,
            peak_dbfs: bins_dbfs,
        })
    }

    /// Match the longer decimated bass window's local band energy to the newer
    /// full-rate window over the same frequency span so transients attack and
    /// decay together across the crossover without adding steady-state jitter
    /// or losing bass frequency resolution. Returns `None` when silent.
    fn aligned_bass_db(
        &self,
        point: &Point,
        index: usize,
        low: f64,
        high: f64,
        bass_level: f64,
    ) -> Option<f64> {
        if point.align_weight <= 0.0 {
            return (bass_level > SILENT_POWER).then(|| power_to_db(bass_level));
        }
        let high_energy = self
            .high
            .band_energy(point.align_low_hz, point.align_high_hz);
        let bass_energy = self
            .bass
            .band_energy(point.align_low_hz, point.align_high_hz);
        if bass_energy <= SILENT_POWER || bass_level <= SILENT_POWER {
            if high_energy > SILENT_POWER {
                let fallback = self.high.smoothed(low, high).max(self.high.tonal[index]);
                if fallback > SILENT_POWER {
                    let fallback_db = power_to_db(fallback);
                    return Some(
                        point.align_weight * fallback_db
                            + (1.0 - point.align_weight) * f64::from(FLOOR_DBFS),
                    );
                }
            }
            return None;
        }
        let bass_db = power_to_db(bass_level);
        let diff_db =
            (power_to_db(high_energy) - power_to_db(bass_energy)).clamp(-120.0, MAX_ALIGN_DB);
        let adjustment_db = (diff_db - ALIGN_DEADZONE_DB * (diff_db / ALIGN_DEADZONE_DB).tanh())
            * point.align_weight;
        let adjusted = (bass_db + adjustment_db).max(f64::from(FLOOR_DBFS));
        (adjusted > f64::from(FLOOR_DBFS)).then_some(adjusted)
    }

    /// Clear transform workspaces after a caller-observed stream gap.
    pub fn reset(&mut self) {
        self.high.reset();
        self.bass.reset();
    }
}

#[inline]
fn smoothstep(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn power_to_db(power: f64) -> f64 {
    if power > SILENT_POWER {
        (10.0 * power.log10()).max(f64::from(FLOOR_DBFS))
    } else {
        f64::from(FLOOR_DBFS)
    }
}

fn validate_rate(sample_rate_hz: u32) -> Result<(), SpectrumError> {
    if (MIN_SAMPLE_RATE_HZ..=MAX_SAMPLE_RATE_HZ).contains(&sample_rate_hz) {
        Ok(())
    } else {
        Err(SpectrumError::InvalidSampleRate(sample_rate_hz))
    }
}

/// Number of 2:1 decimators feeding the bass stage at a supported rate.
fn bass_decimation_stages(sample_rate_hz: u32) -> usize {
    (1..=window::MAX_DECIMATION_STAGES)
        .rev()
        .find(|stages| sample_rate_hz >> stages >= MIN_BASS_RATE_HZ)
        .unwrap_or(1)
}

/// Return the logarithmic frequency bounds for a spectrum band.
pub fn band_bounds_hz(sample_rate_hz: u32, band: usize) -> Option<(f32, f32)> {
    if validate_rate(sample_rate_hz).is_err() || band >= SPECTRUM_BANDS {
        return None;
    }
    let (lower, upper) = band_bounds(sample_rate_hz, band);
    Some((lower as f32, upper as f32))
}

/// Return a band's geometric center frequency, where its point is plotted.
pub fn band_center_hz(sample_rate_hz: u32, band: usize) -> Option<f32> {
    if validate_rate(sample_rate_hz).is_err() || band >= SPECTRUM_BANDS {
        return None;
    }
    let (lower, upper) = band_bounds(sample_rate_hz, band);
    Some((lower * upper).sqrt() as f32)
}

/// Highest displayed frequency at a supported sample rate.
pub fn maximum_frequency_hz(sample_rate_hz: u32) -> Option<f32> {
    validate_rate(sample_rate_hz).ok()?;
    Some(maximum_frequency(sample_rate_hz) as f32)
}

fn band_bounds(sample_rate_hz: u32, band: usize) -> (f64, f64) {
    let ratio = maximum_frequency(sample_rate_hz) / MIN_FREQUENCY_HZ;
    let lower = MIN_FREQUENCY_HZ * ratio.powf(band as f64 / SPECTRUM_BANDS as f64);
    let upper = MIN_FREQUENCY_HZ * ratio.powf((band + 1) as f64 / SPECTRUM_BANDS as f64);
    (lower, upper)
}

#[cfg(test)]
fn point_position(sample_rate_hz: u32, frequency_hz: f64) -> Option<f64> {
    let maximum = maximum_frequency(sample_rate_hz);
    if !(MIN_FREQUENCY_HZ..maximum).contains(&frequency_hz) {
        return None;
    }
    let position = (frequency_hz / MIN_FREQUENCY_HZ).ln() / (maximum / MIN_FREQUENCY_HZ).ln();
    Some(position * SPECTRUM_BANDS as f64)
}

#[cfg(test)]
fn point_index(sample_rate_hz: u32, frequency_hz: f64) -> Option<usize> {
    point_position(sample_rate_hz, frequency_hz)
        .map(|position| (position as usize).min(SPECTRUM_BANDS - 1))
}

fn maximum_frequency(sample_rate_hz: u32) -> f64 {
    MAX_FREQUENCY_HZ.min(f64::from(sample_rate_hz) * 0.49)
}

/// In-place radix-2 FFT. `twiddles[j] = exp(-2 pi i j / n)` for `j < n / 2`.
fn fft(real: &mut [f64], imaginary: &mut [f64], twiddles: &[(f64, f64)]) {
    let size = real.len();
    let mut reversed = 0usize;
    for index in 1..size {
        let mut bit = size >> 1;
        while reversed & bit != 0 {
            reversed ^= bit;
            bit >>= 1;
        }
        reversed ^= bit;
        if index < reversed {
            real.swap(index, reversed);
            imaginary.swap(index, reversed);
        }
    }

    // Stage 1 (size 2): twiddle = (1, 0), zero multiplications.
    if size >= 2 {
        for start in (0..size).step_by(2) {
            let r0 = real[start];
            let i0 = imaginary[start];
            let r1 = real[start + 1];
            let i1 = imaginary[start + 1];
            real[start] = r0 + r1;
            imaginary[start] = i0 + i1;
            real[start + 1] = r0 - r1;
            imaginary[start + 1] = i0 - i1;
        }
    }

    // Stage 2 (size 4): twiddles = (1, 0) and (0, -1), zero multiplications.
    if size >= 4 {
        for start in (0..size).step_by(4) {
            // offset 0: W = (1, 0)
            let r0 = real[start];
            let i0 = imaginary[start];
            let r2 = real[start + 2];
            let i2 = imaginary[start + 2];
            real[start] = r0 + r2;
            imaginary[start] = i0 + i2;
            real[start + 2] = r0 - r2;
            imaginary[start + 2] = i0 - i2;

            // offset 1: W = (0, -1) => odd * W = (i3, -r3)
            let r1 = real[start + 1];
            let i1 = imaginary[start + 1];
            let r3 = real[start + 3];
            let i3 = imaginary[start + 3];
            real[start + 1] = r1 + i3;
            imaginary[start + 1] = i1 - r3;
            real[start + 3] = r1 - i3;
            imaginary[start + 3] = i1 + r3;
        }
    }

    let mut stage = 8;
    while stage <= size {
        let half = stage / 2;
        let stride = size / stage;
        for start in (0..size).step_by(stage) {
            // offset 0: twiddle = (1, 0)
            let er0 = real[start];
            let ei0 = imaginary[start];
            let or0 = real[start + half];
            let oi0 = imaginary[start + half];
            real[start] = er0 + or0;
            imaginary[start] = ei0 + oi0;
            real[start + half] = er0 - or0;
            imaginary[start + half] = ei0 - oi0;

            for offset in 1..half {
                let (twiddle_real, twiddle_imaginary) = twiddles[offset * stride];
                let even = start + offset;
                let odd = even + half;
                let ro = real[odd];
                let io = imaginary[odd];
                let odd_real = ro.mul_add(twiddle_real, -(io * twiddle_imaginary));
                let odd_imaginary = ro.mul_add(twiddle_imaginary, io * twiddle_real);
                let even_real = real[even];
                let even_imaginary = imaginary[even];
                real[even] = even_real + odd_real;
                imaginary[even] = even_imaginary + odd_imaginary;
                real[odd] = even_real - odd_real;
                imaginary[odd] = even_imaginary - odd_imaginary;
            }
        }
        stage *= 2;
    }
}

/// Remove [`SpectrumSettings::DEFAULT`]'s slope from a frame's level curve,
/// leaving floor values in place, for calibrated assertions in worker tests.
#[cfg(test)]
pub(crate) fn without_default_slope(frame: &SpectrumFrame) -> [f32; SPECTRUM_BANDS] {
    std::array::from_fn(|point| {
        let level = frame.bins_dbfs[point];
        if level <= FLOOR_DBFS {
            return level;
        }
        let (low, high) = band_bounds(frame.sample_rate_hz, point);
        let octaves = ((low * high).sqrt() / SLOPE_PIVOT_HZ).log2();
        level - (f64::from(SpectrumSettings::DEFAULT.slope_db_per_octave) * octaves) as f32
    })
}

#[cfg(test)]
mod tests;

mod bass;
pub use bass::{BassPeak, BassProfile};
