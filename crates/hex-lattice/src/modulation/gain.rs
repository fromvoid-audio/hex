//! Gain automation stays linear in amplitude. Modulation depth uses dial
//! travel, including the short continuous segment from silence to -72 dB.
//! Precompute the authored position and upper slope outside the audio thread.
use super::*;
use hex_lattice_contract::{ParameterKind, ParameterNormalization, ParameterPresentation};

/// Full signed gain reach uses the same dB span as the host trim controls.
pub const GAIN_DEPTH_DB: f32 = HostGain::MAX_DB - HostGain::MIN_DB;

/// Apply the sum of fixed dB reaches to a linear amplitude, including a
/// normalized amplitude. The caller applies its target limits once afterwards.
#[inline]
pub fn apply_gain_depth(amplitude: f64, depth: f64) -> f64 {
    if depth == 0.0 || amplitude <= 0.0 {
        return amplitude;
    }
    // Even the largest bank stays finite and subnormal-free. Outside
    // this range the result is beyond the positive f32 amplitude domain.
    amplitude * 10.0_f64.powf((depth * f64::from(GAIN_DEPTH_DB) / 20.0).clamp(-100.0, 100.0))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GainScale {
    max: f64,
    upper_db_per_turn: f64,
}

const FLOOR_TRAVEL: f64 = 0.05;
const SPLIT_TRAVEL: f64 = 0.25;
const LOWER_DB_PER_TURN: f64 = (72.0 - 18.0) / (SPLIT_TRAVEL - FLOOR_TRAVEL);
const FLOOR: f64 = 0.000_251_188_643_150_958;
const SPLIT: f64 = 0.125_892_541_179_416_73;

impl GainScale {
    pub fn prepare(descriptor: ParameterDescriptor, semantics: ParameterSemantics) -> Option<Self> {
        let ParameterKind::Float { min: 0.0, max, .. } = descriptor.kind else {
            return None;
        };
        if descriptor.presentation != ParameterPresentation::LinearAmplitudeDecibels
            || semantics.normalization != ParameterNormalization::Linear
            || f64::from(max) <= SPLIT
        {
            return None;
        }
        let max = f64::from(max);
        Some(Self {
            max,
            upper_db_per_turn: (20.0 * max.log10() + 18.0) / (1.0 - SPLIT_TRAVEL),
        })
    }

    /// Project the same authored amplitude and contributions used by the
    /// audio path to a provider-normalized value for visual feedback.
    pub fn compose(self, base: f32, dial: f64, depth: f64) -> f32 {
        self.compose_at(base, dial, depth, None)
    }

    fn compose_at(self, base: f32, dial: f64, depth: f64, position: Option<f64>) -> f32 {
        let amplitude = f64::from(base);
        let adjusted = if dial == 0. {
            amplitude
        } else {
            let position = position.unwrap_or_else(|| self.position(amplitude * self.max));
            self.normalized((position + dial).clamp(0., 1.))
        };
        apply_gain_depth(adjusted, depth).clamp(0., 1.) as f32
    }

    pub(super) fn position(self, amplitude: f64) -> f64 {
        if amplitude <= FLOOR {
            FLOOR_TRAVEL * amplitude / FLOOR
        } else if amplitude <= SPLIT {
            FLOOR_TRAVEL + (20.0 * amplitude.log10() + 72.0) / LOWER_DB_PER_TURN
        } else {
            SPLIT_TRAVEL + (20.0 * amplitude.log10() + 18.0) / self.upper_db_per_turn
        }
    }

    pub(super) fn normalized(self, position: f64) -> f64 {
        let amplitude = if position <= FLOOR_TRAVEL {
            position * (FLOOR / FLOOR_TRAVEL)
        } else if position <= SPLIT_TRAVEL {
            10.0_f64.powf((-72.0 + (position - FLOOR_TRAVEL) * LOWER_DB_PER_TURN) / 20.0)
        } else if position < 1.0 {
            10.0_f64.powf((-18.0 + (position - SPLIT_TRAVEL) * self.upper_db_per_turn) / 20.0)
        } else {
            return 1.0;
        };
        amplitude / self.max
    }
}

impl Target {
    pub(super) fn composed(&self, base: f32, sum: f64, depth: f64) -> f32 {
        if sum == 0. && depth == 0. {
            return base;
        }
        let Some(scale) = self.gain_scale else {
            return (f64::from(base) + sum).clamp(0., 1.) as f32;
        };
        let position = (base == self.normalized_base).then_some(self.base_position);
        scale.compose_at(base, sum, depth, position)
    }
}
