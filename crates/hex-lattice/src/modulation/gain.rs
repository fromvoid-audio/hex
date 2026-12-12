//! Gain automation stays linear in amplitude. Modulation depth uses dial
//! travel, including the short continuous segment from silence to -72 dB.
//! Precompute the authored position and upper slope outside the audio thread.
use super::*;
use hex_lattice_contract::{ParameterKind, ParameterNormalization, ParameterPresentation};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct GainScale {
    max: f64,
    upper_db_per_turn: f64,
}

const FLOOR_TRAVEL: f64 = 0.05;
const SPLIT_TRAVEL: f64 = 0.25;
const LOWER_DB_PER_TURN: f64 = (72.0 - 18.0) / (SPLIT_TRAVEL - FLOOR_TRAVEL);
const FLOOR: f64 = 0.000_251_188_643_150_958;
const SPLIT: f64 = 0.125_892_541_179_416_73;

impl GainScale {
    pub(super) fn prepare(
        descriptor: ParameterDescriptor,
        semantics: ParameterSemantics,
    ) -> Option<Self> {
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

    pub(super) fn position(self, normalized: f32) -> f64 {
        let amplitude = f64::from(normalized) * self.max;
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
    pub(super) fn position(&self, base: f32) -> f64 {
        match self.gain_scale {
            Some(_) if base == self.normalized_base => self.base_position,
            Some(scale) => scale.position(base),
            None => f64::from(base),
        }
    }

    pub(super) fn composed(&self, base: f32, sum: f64) -> f32 {
        if sum == 0.0 {
            return base;
        }
        let position = (self.position(base) + sum).clamp(0.0, 1.0);
        self.gain_scale
            .map_or(position, |scale| scale.normalized(position)) as f32
    }
}
