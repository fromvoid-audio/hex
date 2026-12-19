//! Original, phase-aligned factory cycles for the borrowed mono oscillator.

use super::{
    DEFAULT_WAVETABLE_FRAME_SIZE, MAX_SAMPLE_RATE, MIN_SAMPLE_RATE, WavetableError,
    step_from_frequency,
};
use std::f64::consts::TAU;

/// Build sine, triangle, saw and square cycles on the control thread.
/// Each cycle has `DEFAULT_WAVETABLE_FRAME_SIZE` samples and unit sample peak.
/// Supply the highest fundamental in the intended pitch band, including bend.
/// Harmonics stay strictly below both output and table Nyquist at that pitch.
/// Interpolation and modulation can still introduce additional frequencies.
pub fn basic_shapes(output_rate: u32, highest_hz: f64) -> Result<Vec<f32>, WavetableError> {
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&output_rate) {
        return Err(WavetableError::InvalidSampleRate);
    }
    step_from_frequency(highest_hz, output_rate)?;
    const N: usize = DEFAULT_WAVETABLE_FRAME_SIZE as usize;
    let [mut sine, mut triangle, mut saw, mut square] = [[0.0_f64; N]; 4];
    for harmonic in 1..N / 2 {
        let h = harmonic as f64;
        if h * highest_hz >= f64::from(output_rate) * 0.5 {
            break;
        }
        for (i, sample) in sine.iter_mut().enumerate() {
            let wave = (TAU * h * i as f64 / N as f64).sin();
            if harmonic == 1 {
                *sample = wave;
            }
            if harmonic % 2 == 1 {
                let sign = if harmonic % 4 == 1 { 1. } else { -1. };
                triangle[i] += sign * wave / (h * h);
                square[i] += wave / h;
            }
            saw[i] += wave / h;
        }
    }
    let mut bank = Vec::with_capacity(4 * N);
    for cycle in [sine, triangle, saw, square] {
        let peak = cycle.iter().map(|x| x.abs()).fold(0., f64::max);
        bank.extend(cycle.map(|v| (v / peak) as f32));
    }
    Ok(bank)
}

pub const BANK_NAMES: [&str; 8] = [
    "basic shapes",
    "ember",
    "reed",
    "prism",
    "hollow",
    "wire",
    "throat",
    "comb",
];

/// Four spectral keyframes for each original bank. The same harmonic ceiling
/// and peak convention as basic shapes apply before nonlinear processing.
pub fn factory_cycles(bank: usize, rate: u32, highest_hz: f64) -> Result<Vec<f32>, WavetableError> {
    if bank == 0 {
        return basic_shapes(rate, highest_hz);
    }
    if bank >= BANK_NAMES.len() {
        return Err(WavetableError::InvalidOscillatorSettings);
    }
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&rate) {
        return Err(WavetableError::InvalidSampleRate);
    }
    step_from_frequency(highest_hz, rate)?;
    const N: usize = DEFAULT_WAVETABLE_FRAME_SIZE as usize;
    let mut frames = [[0.0_f64; N]; 4];
    for k in 1..N / 2 {
        let h = k as f64;
        if h * highest_hz >= f64::from(rate) * 0.5 {
            break;
        }
        let partial = std::array::from_fn::<_, N, _>(|i| (TAU * h * i as f64 / N as f64).sin());
        for (frame, cycle) in frames.iter_mut().enumerate() {
            let t = frame as f64;
            let peak = |center: f64, width: f64| 1. / (1. + ((h - center) / width).powi(2));
            let weight = if k == 1 {
                1.
            } else {
                match bank {
                    1 => h.powf(-1.6 + 0.38 * t) * if k % 2 == 0 { 1.4 } else { 0.6 },
                    2 => {
                        if k % 2 == 1 {
                            (0.65 + 3. * peak(3. + 4. * t, 1.3)) / h
                        } else {
                            0.04 / h
                        }
                    }
                    3 => 0.7 * peak(5. + 3. * t, 0.42) + 0.4 * peak(12. + 7. * t, 0.6),
                    4 => {
                        if k % 2 == 0 {
                            (0.8 + t * 0.25) / h.sqrt()
                        } else {
                            0.
                        }
                    }
                    5 => (h * (1.9 + t * 0.7)).sin() / h.powf(0.68),
                    6 => 0.8 * peak(3. + 2. * t, 1.) + 0.6 * peak(13. - 2. * t, 1.4),
                    _ => {
                        if (k - 1) % (3 + frame * 2) == 0 {
                            1.2 / h.sqrt()
                        } else {
                            0.
                        }
                    }
                }
            };
            for (dst, s) in cycle.iter_mut().zip(&partial) {
                *dst += weight * s;
            }
        }
    }
    let mut samples = Vec::with_capacity(4 * N);
    for frame in frames {
        let peak = frame.iter().map(|x| x.abs()).fold(0., f64::max);
        samples.extend(frame.map(|s| (s / peak) as f32));
    }
    Ok(samples)
}

pub const WARP_NAMES: [&str; 6] = ["off", "fm", "sync", "fold", "pulse", "bend"];

/// Normalized cycle mapping shared by the scope and oscillator. FM uses
/// a phase-locked 2:1 sinusoidal modulator. Sync restarts at each master turn.
/// Nonlinear modes can introduce harmonics beyond the source band.
#[derive(Clone, Copy, Debug, Default)]
pub struct Warp {
    pub mode: u32,
    pub amount: f64,
}
impl Warp {
    pub fn phase(self, p: f64) -> f64 {
        let d = self.amount;
        if d == 0. {
            return p;
        }
        match self.mode {
            1 => (p + d * 0.42 * (2. * TAU * p).sin()).rem_euclid(1.),
            2 => (p * (1. + 7. * d)).fract(),
            4 => {
                let split = 0.5 - 0.46 * d;
                if p < split {
                    0.5 * p / split
                } else {
                    0.5 + 0.5 * (p - split) / (1. - split)
                }
            }
            5 => p.powf(1. + 4. * d),
            _ => p,
        }
    }
    pub fn shape(self, s: f64) -> f64 {
        if self.mode == 3 && self.amount > 0. {
            1. - ((s * (1. + 7. * self.amount) + 1.).rem_euclid(4.) - 2.).abs()
        } else {
            s
        }
    }
}
