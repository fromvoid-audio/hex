//! Dyadra's per-voice macro oscillator. The caller owns note timing and pitch.
//! Both phases run continuously so changing a macro never restarts a note.

mod bank;
pub use bank::{Algorithm, MACROS};
mod device;
mod filter;
pub use filter::Filter;
#[cfg(test)]
mod host_tests;
pub mod matrix;
pub mod motion;
mod runtime;
mod voice_controls;
pub use voice_controls::supports_voice_modulation;
pub mod voices;
pub use device::{DEFINITION, TYPE_ID};

use std::f64::consts::TAU;

#[derive(Clone, Copy, Default)]
pub struct Oscillator {
    phase: f64,
    copy: f64,
    bank: bank::Bank,
}

#[derive(Clone, Copy)]
pub enum Model {
    /// Normalized width maps to 10–90% duty, neutral at the midpoint.
    Shape {
        width: f64,
    },
    /// A second oscillator up to two percent above the played pitch.
    Dual {
        detune: f64,
    },
    Macro {
        algorithm: Algorithm,
        amount: f64,
    },
}

impl Oscillator {
    /// Restart both phases at the next sample.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Morph through sine, triangle, saw and pulse over 0..=1.
    /// Invalid controls or frequencies outside the audible digital band
    /// return silence without advancing either oscillator.
    pub fn next_sample(&mut self, rate: u32, hz: f64, shape: f64, model: Model) -> f64 {
        self.tuned_sample(rate, hz, shape, model, None)
    }

    fn tuned_sample(
        &mut self,
        rate: u32,
        hz: f64,
        shape: f64,
        model: Model,
        scale: Option<bank::Scale<'_>>,
    ) -> f64 {
        let (width, ratio) = match model {
            Model::Shape { width } if (0.0..=1.0).contains(&width) => (0.1 + 0.8 * width, 1.0),
            Model::Dual { detune } if (0.0..=1.0).contains(&detune) => (
                0.5,
                scale.map_or(1.0 + 0.02 * detune, |s| {
                    s.ratio((detune * 7.).round() as usize)
                }),
            ),
            Model::Macro { amount, .. } if (0.0..=1.0).contains(&amount) => (0.5, 1.0),
            _ => return 0.0,
        };
        let valid = hex_lattice_contract::is_supported_device_sample_rate(rate)
            && (0.0..=1.0).contains(&shape)
            && hz > 0.0
            && hz < f64::from(rate) * 0.5
            && (scale.is_some() || hz * ratio < f64::from(rate) * 0.5);
        if !valid {
            return 0.0;
        }
        let step = hz / f64::from(rate);
        if let Model::Macro { algorithm, amount } = model {
            let value = self.bank.sample(
                algorithm,
                shape,
                amount,
                bank::Input {
                    step,
                    rate: f64::from(rate),
                    phase: self.phase,
                    scale,
                },
            );
            self.phase = (self.phase + step).fract();
            return value;
        }
        self.bank = bank::Bank::default();
        let sample = morph(self.phase, step, shape, width);
        if !(ratio > 0. && step * ratio < 0.5) {
            self.phase = (self.phase + step).fract();
            return sample;
        }
        let output = match model {
            Model::Shape { .. } | Model::Macro { .. } => sample,
            Model::Dual { .. } => (sample + morph(self.copy, step * ratio, shape, width)) * 0.5,
        };
        self.phase = (self.phase + step).fract();
        self.copy = (self.copy + step * ratio).fract();
        output
    }
}

// Two-sample polynomial correction around a rising edge.
fn blep(phase: f64, step: f64) -> f64 {
    if phase < step {
        -(1.0 - phase / step).powi(2)
    } else if phase > 1.0 - step {
        (1.0 + (phase - 1.0) / step).powi(2)
    } else {
        0.0
    }
}

fn morph(phase: f64, step: f64, shape: f64, width: f64) -> f64 {
    let warped = if phase < width {
        0.5 * phase / width
    } else {
        0.5 + 0.5 * (phase - width) / (1.0 - width)
    };
    let triangle = 1.0 - 4.0 * (warped - 0.25).abs().min((warped - 1.25).abs());
    let position = shape * 3.0;
    if position < 1.0 {
        return (TAU * warped).sin() * (1.0 - position) + triangle * position;
    }
    let edge = blep(phase, step);
    let saw = 2.0 * warped - 1.0 - edge;
    if position < 2.0 {
        return triangle * (2.0 - position) + saw * (position - 1.0);
    }
    let pulse = if phase < width { 1.0 } else { -1.0 };
    let square = pulse + edge - blep((phase - width).rem_euclid(1.0), step);
    saw * (3.0 - position) + square * (position - 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    const CENTER: Model = Model::Shape { width: 0.5 };

    fn cycle(shape: f64, model: Model) -> [f64; 96] {
        let mut osc = Oscillator::default();
        std::array::from_fn(|_| osc.next_sample(48000, 500., shape, model))
    }

    #[test]
    fn morph_and_width() {
        for (i, expected) in [0.5_f64.sqrt(), 0.5, -0.75, 1.0].into_iter().enumerate() {
            assert!((cycle(i as f64 / 3., CENTER)[12] - expected).abs() < 1e-8);
        }
        assert!((cycle(0.5, CENTER)[12] + 0.125).abs() < 1e-8);
        let narrow = cycle(1., Model::Shape { width: 0. });
        assert!(narrow[24] < -0.99 && cycle(1., CENTER)[24] > 0.99);
    }

    #[test]
    fn detuned_copy_beats_against_the_fundamental() {
        assert_eq!(cycle(0., CENTER), cycle(0., Model::Dual { detune: 0. }));
        let mut osc = Oscillator::default();
        // At 50 ms the 500 and 510 Hz waves are opposite in phase.
        // Check a window around that point so silence cannot pass as a beat.
        let mut peak = 0.0_f64;
        for frame in 0..=2424 {
            let value = osc.next_sample(48000, 500., 0., Model::Dual { detune: 1. });
            if frame < 48 {
                peak = peak.max(value.abs());
            } else if frame >= 2376 {
                assert!(value.abs() < 0.02);
            }
        }
        assert!(peak > 0.99);
    }

    #[test]
    fn pitch_reset_and_invalid_controls() {
        for rate in [8000, 44100, 48000, 96000, 192000] {
            let mut osc = Oscillator::default();
            for frame in 0..1024 {
                let expected = (TAU * 440.0 * f64::from(frame) / f64::from(rate)).sin();
                assert!((osc.next_sample(rate, 440., 0., CENTER) - expected).abs() < 1e-10);
            }
            osc.reset();
            for (r, hz, s, m) in [
                (0, 440., 0., CENTER),
                (rate, f64::NAN, 0., CENTER),
                (rate, f64::from(rate), 0., CENTER),
                (rate, 440., -1., CENTER),
                (
                    rate,
                    440.,
                    0.,
                    Model::Dual {
                        detune: f64::INFINITY,
                    },
                ),
            ] {
                assert_eq!(osc.next_sample(r, hz, s, m), 0.);
            }
            assert_eq!(osc.next_sample(rate, 440., 0., CENTER), 0.);
            for i in 0..2048 {
                let v = osc.next_sample(
                    rate,
                    f64::from(rate) * 0.43,
                    f64::from(i % 101) / 100.,
                    Model::Shape {
                        width: f64::from(i % 2),
                    },
                );
                assert!(v.abs() <= 1.000001);
            }
        }
    }
}
