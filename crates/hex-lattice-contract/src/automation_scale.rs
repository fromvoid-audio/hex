//! Control travel for device automation. Points stay in provider-normalized
//! units. Only a bent segment interpolates in the control's coordinate system.
use crate::{
    HostGain, ParameterDescriptor, ParameterKind, ParameterNormalization, ParameterPresentation,
};

/// Prepared projection shared by the lane, the parameter readout and playback.
/// All positions are fractions of the full control travel, including for trims.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutomationScale(Projection);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Projection {
    Identity,
    Bipolar {
        zero: f64,
    },
    Float {
        min: f64,
        max: f64,
        canonical_log: bool,
        presentation: ParameterPresentation,
        log_span: f64,
    },
}

// Match the amplitude fader: silence to -72 dB occupies the first 5%,
// -18 dB sits at 25%, and the upper range is uniform in decibels.
const FLOOR: f64 = 0.000_251_188_643_150_958;
const SPLIT: f64 = 0.125_892_541_179_416_73;
const LOWER_LOG_SPAN: f64 = 2.7 * std::f64::consts::LN_10;

impl AutomationScale {
    pub const IDENTITY: Self = Self(Projection::Identity);
    pub const HOST_GAIN: Self = Self(Projection::Bipolar {
        zero: -(HostGain::MIN_DB as f64) / (HostGain::MAX_DB as f64 - HostGain::MIN_DB as f64),
    });

    /// Resolve once from validated provider metadata. Discrete and already
    /// control-normalized values require no secondary projection.
    pub fn for_parameter(
        descriptor: ParameterDescriptor,
        normalization: ParameterNormalization,
    ) -> Self {
        let ParameterKind::Float { min, max, .. } = descriptor.kind else {
            return Self::IDENTITY;
        };
        let (min, max) = (f64::from(min), f64::from(max));
        if !min.is_finite() || !max.is_finite() || max <= min {
            return Self::IDENTITY;
        }
        let canonical_log = normalization == ParameterNormalization::PositiveLogarithmic;
        if canonical_log && min <= 0.0 {
            return Self::IDENTITY;
        }
        let presentation = descriptor.presentation;
        let log_span = match presentation {
            ParameterPresentation::Linear if min < 0.0 && max > 0.0 && (min + max).abs() > 1e-6 => {
                return Self(Projection::Bipolar {
                    zero: -min / (max - min),
                });
            }
            ParameterPresentation::Linear if !canonical_log => return Self::IDENTITY,
            ParameterPresentation::Logarithmic if canonical_log => return Self::IDENTITY,
            ParameterPresentation::LinearAmplitudeDecibels if min < FLOOR => {
                if max <= FLOOR {
                    0.0
                } else {
                    (max / if max <= SPLIT { FLOOR } else { SPLIT }).ln()
                }
            }
            _ if min > 0.0 => (max / min).ln(),
            _ => return Self::IDENTITY,
        };
        Self(Projection::Float {
            min,
            max,
            canonical_log,
            presentation,
            log_span,
        })
    }

    pub fn bipolar_zero(self) -> Option<f32> {
        match self.0 {
            Projection::Bipolar { zero } => Some(zero as f32),
            _ => None,
        }
    }

    /// Convert a validated normalized point to its vertical control position.
    pub fn position(self, normalized: f64) -> f64 {
        if normalized <= 0.0 || normalized >= 1.0 {
            return normalized.clamp(0.0, 1.0);
        }
        let result = match self.0 {
            Projection::Identity => normalized,
            Projection::Bipolar { zero } if normalized <= zero => 0.5 * normalized / zero,
            Projection::Bipolar { zero } => 0.5 + 0.5 * (normalized - zero) / (1.0 - zero),
            Projection::Float {
                min,
                max,
                canonical_log,
                presentation,
                log_span,
            } => {
                let value = if canonical_log {
                    min * (max / min).powf(normalized)
                } else {
                    min + normalized * (max - min)
                };
                match presentation {
                    ParameterPresentation::Linear => (value - min) / (max - min),
                    ParameterPresentation::LinearAmplitudeDecibels if max <= FLOOR => {
                        (value - min) / (max - min)
                    }
                    ParameterPresentation::LinearAmplitudeDecibels if min < FLOOR => {
                        if value <= FLOOR {
                            0.05 * (value - min) / (FLOOR - min)
                        } else if max <= SPLIT {
                            0.05 + 0.95 * (value / FLOOR).ln() / log_span
                        } else if value <= SPLIT {
                            0.05 + 0.2 * (value / FLOOR).ln() / LOWER_LOG_SPAN
                        } else {
                            0.25 + 0.75 * (value / SPLIT).ln() / log_span
                        }
                    }
                    _ => (value / min).ln() / log_span,
                }
            }
        };
        result.clamp(0.0, 1.0)
    }

    /// Convert a control position back before applying provider stepping.
    pub fn normalized(self, position: f64) -> f64 {
        if position <= 0.0 || position >= 1.0 {
            return position.clamp(0.0, 1.0);
        }
        let result = match self.0 {
            Projection::Identity => position,
            Projection::Bipolar { zero } if position <= 0.5 => position * 2.0 * zero,
            Projection::Bipolar { zero } => zero + (position * 2.0 - 1.0) * (1.0 - zero),
            Projection::Float {
                min,
                max,
                canonical_log,
                presentation,
                log_span,
            } => {
                let value = match presentation {
                    ParameterPresentation::Linear => min + position * (max - min),
                    ParameterPresentation::LinearAmplitudeDecibels if max <= FLOOR => {
                        min + position * (max - min)
                    }
                    ParameterPresentation::LinearAmplitudeDecibels if min < FLOOR => {
                        if position <= 0.05 {
                            min + position / 0.05 * (FLOOR - min)
                        } else if max <= SPLIT {
                            FLOOR * ((position - 0.05) / 0.95 * log_span).exp()
                        } else if position <= 0.25 {
                            FLOOR * ((position - 0.05) / 0.2 * LOWER_LOG_SPAN).exp()
                        } else {
                            SPLIT * ((position - 0.25) / 0.75 * log_span).exp()
                        }
                    }
                    _ => min * (position * log_span).exp(),
                };
                if canonical_log {
                    (value / min).ln() / (max / min).ln()
                } else {
                    (value - min) / (max - min)
                }
            }
        };
        result.clamp(0.0, 1.0)
    }
}
