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
