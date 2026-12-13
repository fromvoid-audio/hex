//! Validated finite numeric parameter domains, scaling laws, and keyboard stepping.
mod format_parse;
#[cfg(test)]
mod tests;

use std::{fmt, sync::Arc};

type NumericFormatter = Arc<dyn Fn(f64) -> String + Send + Sync>;
/// Parses editor text; receives the control's current value when known so a
/// codec can read a bare number in the unit it currently displays.
type NumericParser = Arc<dyn Fn(&str, Option<f64>) -> Option<f64> + Send + Sync>;
type NumericKeyboardStepper = Arc<dyn Fn(f64, f64) -> Option<f64> + Send + Sync>;

/// How a normalized control position maps to a parameter value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumericScale {
    Linear,
    Logarithmic,
    /// Piecewise-linear mapping with zero at the exact midpoint.
    Bipolar,
    /// Linear amplitude values displayed and edited in decibels. This scale
    /// supplies its own `db` suffix; `unit` remains the canonical value's unit.
    LinearAmplitudeDecibels,
}

const DECIBEL_FLOOR: f64 = 0.05;
const DECIBEL_FLOOR_DB: f64 = -72.0;
const DECIBEL_SPLIT: f64 = 0.25;
const DECIBEL_SPLIT_DB: f64 = -18.0;
const DECIBEL_FINE_STEP: f64 = 0.1;
const DECIBEL_STEP: f64 = 1.0;

pub(super) fn amplitude_at_db(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

pub(super) fn db_at_amplitude(amplitude: f64) -> f64 {
    20.0 * amplitude.log10()
}

#[derive(Clone, Copy)]
enum NumericValueDomain {
    F64,
    F32,
    Integer,
}

/// Validated finite domain for a knob, slider, or numeric field.
#[derive(Clone)]
pub struct NumericSpec {
    min: f64,
    max: f64,
    default: f64,
    scale: NumericScale,
    precision: u8,
    unit: Option<Arc<str>>,
    formatter: Option<NumericFormatter>,
    parser: Option<NumericParser>,
    keyboard_steps: Option<(f64, f64)>,
    keyboard_stepper: Option<NumericKeyboardStepper>,
    value_domain: NumericValueDomain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumericError {
    InvalidRange,
    InvalidDefault,
    InvalidScale,
    InvalidPrecision,
    InvalidValue,
    InvalidText,
    InvalidStyle,
}

impl fmt::Display for NumericError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidRange => "numeric range must be finite and increasing",
            Self::InvalidDefault => "numeric default must be finite and inside its range",
            Self::InvalidScale => "numeric range is not valid for its scale",
            Self::InvalidPrecision => "numeric precision must be at most nine digits",
            Self::InvalidValue => "numeric value is non-finite or outside its range",
            Self::InvalidText => "numeric text is not a valid value for this range",
            Self::InvalidStyle => "numeric control style is invalid",
        })
    }
}

impl std::error::Error for NumericError {}

impl NumericSpec {
    pub fn new(
        min: f64,
        max: f64,
        default: f64,
        scale: NumericScale,
        precision: u8,
        unit: Option<impl Into<Arc<str>>>,
    ) -> Result<Self, NumericError> {
        if !min.is_finite() || !max.is_finite() || min >= max || !(max - min).is_finite() {
            return Err(NumericError::InvalidRange);
        }
        if !default.is_finite() || !(min..=max).contains(&default) {
            return Err(NumericError::InvalidDefault);
        }
        if precision > 9 {
            return Err(NumericError::InvalidPrecision);
        }
        match scale {
            NumericScale::Linear => {}
            NumericScale::Logarithmic if min > 0.0 => {}
            NumericScale::Bipolar if min < 0.0 && max > 0.0 => {}
            NumericScale::LinearAmplitudeDecibels if min >= 0.0 => {}
            _ => return Err(NumericError::InvalidScale),
        }
        Ok(Self {
            min,
            max,
            default,
            scale,
            precision,
            unit: unit.map(Into::into),
            formatter: None,
            parser: None,
            keyboard_steps: None,
            keyboard_stepper: None,
            value_domain: NumericValueDomain::F64,
        })
    }

    /// Construct a canonical f32 domain while retaining f64 control geometry.
    /// Scalar inputs and custom-codec results round to f32 before finite
    /// inclusive-range validation. Decimal endpoints therefore
    /// match their descriptor without an epsilon or relaxed f64 range. `new`
    /// retains its strict f64 contract; integer mode selects its own exact grid.
    pub fn new_f32(
        min: f32,
        max: f32,
        default: f32,
        scale: NumericScale,
        precision: u8,
        unit: Option<impl Into<Arc<str>>>,
    ) -> Result<Self, NumericError> {
        let mut spec = Self::new(
            f64::from(min),
            f64::from(max),
            f64::from(default),
            scale,
            precision,
            unit,
        )?;
        spec.value_domain = NumericValueDomain::F32;
        Ok(spec)
    }

    /// Opt into whole values on a linear grid. Typed/external fractions refuse;
    /// only normalized pointer selection rounds to the nearest grid point.
    /// The bounded ±2^31 domain leaves ample f64 precision for normalized
    /// round trips, including negative values and both exact endpoints.
    pub fn with_integer_values(mut self) -> Result<Self, NumericError> {
        if self.scale != NumericScale::Linear {
            return Err(NumericError::InvalidScale);
        }
        if [self.min, self.max, self.default]
            .into_iter()
            .any(|v| !v.is_finite() || v.fract() != 0.0 || v.abs() > 2_147_483_648.0)
        {
            return Err(NumericError::InvalidRange);
        }
        self.value_domain = NumericValueDomain::Integer;
        self.keyboard_steps = Some((1.0, 1.0));
        Ok(self)
    }

    pub const fn integer_values(&self) -> bool {
        matches!(self.value_domain, NumericValueDomain::Integer)
    }

    /// Supply display and input codecs for domain-specific units or notation.
    /// The parser's output is still checked against this spec's finite range.
    pub fn with_codec(
        mut self,
        formatter: impl Fn(f64) -> String + Send + Sync + 'static,
        parser: impl Fn(&str) -> Option<f64> + Send + Sync + 'static,
    ) -> Self {
        self.formatter = Some(Arc::new(formatter));
        self.parser = Some(Arc::new(move |text, _| parser(text)));
        self
    }

    /// Like [`Self::with_codec`], but the parser also receives the control's
    /// current value (when known), so bare numbers can follow a readout whose
    /// unit depends on that value, such as "250 ms" versus "2 s".
    pub fn with_contextual_codec(
        mut self,
        formatter: impl Fn(f64) -> String + Send + Sync + 'static,
        parser: impl Fn(&str, Option<f64>) -> Option<f64> + Send + Sync + 'static,
    ) -> Self {
        self.formatter = Some(Arc::new(formatter));
        self.parser = Some(Arc::new(parser));
        self
    }

    pub const fn min(&self) -> f64 {
        self.min
    }

    pub const fn max(&self) -> f64 {
        self.max
    }

    /// Finite inclusive canonical domain, shared with accessibility.
    pub const fn bounds(&self) -> (f64, f64) {
        (self.min, self.max)
    }

    pub const fn default(&self) -> f64 {
        self.default
    }

    /// Update the reset/default value within this spec's validated domain.
    pub fn set_default(&mut self, default: f64) -> Result<(), NumericError> {
        let default = self
            .validate(default)
            .map_err(|_| NumericError::InvalidDefault)?;
        self.default = default;
        Ok(())
    }

    pub const fn scale(&self) -> NumericScale {
        self.scale
    }

    pub fn validate(&self, value: f64) -> Result<f64, NumericError> {
        let value = match self.value_domain {
            NumericValueDomain::F32 => f64::from(value as f32),
            _ => value,
        };
        if value.is_finite()
            && (self.min..=self.max).contains(&value)
            && (!self.integer_values() || value.fract() == 0.0)
        {
            Ok(value)
        } else {
            Err(NumericError::InvalidValue)
        }
    }

    /// Within one octave the relative difference is bounded and retains
    /// small intervals that subtraction of the endpoint logarithms can lose.
    fn relative_log_span(&self) -> Option<f64> {
        let span = self.max - self.min;
        (span <= self.min).then(|| (span / self.min).ln_1p())
    }

    pub fn to_normalized(&self, value: f64) -> Result<f64, NumericError> {
        let value = self.validate(value)?;
        Ok(match self.scale {
            NumericScale::Linear => (value - self.min) / (self.max - self.min),
            NumericScale::Logarithmic => match self.relative_log_span() {
                Some(span) => ((value - self.min) / self.min).ln_1p() / span,
                None => {
                    let start = self.min.ln();
                    (value.ln() - start) / (self.max.ln() - start)
                }
            },
            NumericScale::Bipolar if value <= 0.0 => 0.5 * (value - self.min) / -self.min,
            NumericScale::Bipolar => 0.5 + 0.5 * value / self.max,
            NumericScale::LinearAmplitudeDecibels => {
                amplitude_to_normalized(value, self.min, self.max)
            }
        })
    }

    pub fn from_normalized(&self, normalized: f64) -> Result<f64, NumericError> {
        if !normalized.is_finite() {
            return Err(NumericError::InvalidValue);
        }
        let position = normalized.clamp(0.0, 1.0);
        // Preserve exact bounds. The logarithmic exp/ln round trip can otherwise
        // land a few ulps outside a valid range at either endpoint.
        if position == 0.0 {
            return Ok(self.min);
        }
        if position == 1.0 {
            return Ok(self.max);
        }
        let value = match self.scale {
            NumericScale::Linear => self.min + position * (self.max - self.min),
            NumericScale::Logarithmic => match self.relative_log_span() {
                Some(span) => (position * span).exp_m1().mul_add(self.min, self.min),
                None => {
                    let start = self.min.ln();
                    (start + position * (self.max.ln() - start)).exp()
                }
            }
            .clamp(self.min, self.max),
            NumericScale::Bipolar if position == 0.5 => 0.0,
            NumericScale::Bipolar if position <= 0.5 => self.min * (1.0 - position * 2.0),
            NumericScale::Bipolar => self.max * ((position - 0.5) * 2.0),
            NumericScale::LinearAmplitudeDecibels => {
                normalized_to_amplitude(position, self.min, self.max)
            }
        };
        self.validate(if self.integer_values() {
            value.round().clamp(self.min, self.max)
        } else {
            value
        })
    }

    /// Honor explicit display-unit increments. Otherwise move a percentage
    /// of the control travel, including on logarithmic device parameters.
    pub(crate) fn wheel_adjust(
        &self,
        value: f64,
        ticks: f64,
        fine: bool,
    ) -> Result<f64, NumericError> {
        if self.integer_values() {
            self.step(value, ticks.signum(), false)
        } else if self.keyboard_steps.is_some()
            || self.keyboard_stepper.is_some()
            || self.scale == NumericScale::LinearAmplitudeDecibels
        {
            self.step(value, ticks, fine)
        } else {
            self.adjust(value, ticks / if fine { 1000. } else { 100. })
        }
    }

    /// Apply a normalized drag delta. Shift/fine adjustment is selected by the caller.
    pub fn adjust(&self, value: f64, normalized_delta: f64) -> Result<f64, NumericError> {
        if !normalized_delta.is_finite() {
            return Err(NumericError::InvalidValue);
        }
        let position = self.to_normalized(value)? + normalized_delta;
        self.from_normalized(position.clamp(0.0, 1.0))
    }

    /// Choose explicit coarse/fine keyboard steps in canonical value units.
    /// These canonical-unit steps take precedence over a display codec's stepper.
    pub fn with_keyboard_steps(mut self, coarse: f64, fine: f64) -> Result<Self, NumericError> {
        if self.scale == NumericScale::LinearAmplitudeDecibels {
            return Err(NumericError::InvalidScale);
        }
        if !coarse.is_finite()
            || !fine.is_finite()
            || fine <= 0.0
            || coarse < fine
            || (self.integer_values() && (coarse.fract() != 0.0 || fine.fract() != 0.0))
        {
            return Err(NumericError::InvalidRange);
        }
        self.keyboard_steps = Some((coarse, fine));
        Ok(self)
    }

    /// Map a keyboard increment in displayed units back to a canonical value.
    /// The supplied delta is +/-1, or +/-0.1 for fine steps. The current value
    /// is validated first; non-finite/refused results fail, and finite results
    /// clamp to this domain before validation. Pointer mapping is unchanged.
    /// Explicit keyboard steps (including integer steps) retain precedence.
    pub fn with_keyboard_stepper(
        mut self,
        stepper: impl Fn(f64, f64) -> Option<f64> + Send + Sync + 'static,
    ) -> Self {
        self.keyboard_stepper = Some(Arc::new(stepper));
        self
    }

    /// Apply explicit canonical steps, a display mapper, or default value-unit
    /// steps (+/-1, fine +/-0.1 when decimal precision is available). The dB
    /// amplitude scale retains its existing zero-safe logarithmic step law.
    pub fn step(&self, value: f64, direction: f64, fine: bool) -> Result<f64, NumericError> {
        if !direction.is_finite() {
            return Err(NumericError::InvalidValue);
        }
        let value = self.validate(value)?;
        if direction == 0.0 {
            return Ok(value);
        }
        if let Some((coarse, small)) = self.keyboard_steps {
            let step = if fine { small } else { coarse };
            return self.validate((value + step * direction).clamp(self.min, self.max));
        }
        if let Some(stepper) = &self.keyboard_stepper {
            let delta = (if fine { 0.1 } else { 1.0 }) * direction;
            let next = stepper(value, delta)
                .filter(|next| next.is_finite())
                .ok_or(NumericError::InvalidValue)?;
            return self.validate(next.clamp(self.min, self.max));
        }
        if self.scale != NumericScale::LinearAmplitudeDecibels {
            let step = if fine && self.precision > 0 { 0.1 } else { 1.0 };
            return self.validate((value + step * direction).clamp(self.min, self.max));
        }

        let position = self.to_normalized(value)?;
        let floor_amplitude = amplitude_at_db(DECIBEL_FLOOR_DB);
        let crosses_floor = self.min < floor_amplitude && self.max > floor_amplitude;
        if self.min >= floor_amplitude
            || (crosses_floor
                && (position > DECIBEL_FLOOR || (position == DECIBEL_FLOOR && direction > 0.0)))
        {
            let current_db = db_at_amplitude(value);
            let delta_db = (if fine {
                DECIBEL_FINE_STEP
            } else {
                DECIBEL_STEP
            }) * direction;
            let next_db = current_db + delta_db;
            let min_db = if self.min > 0.0 {
                db_at_amplitude(self.min)
            } else {
                f64::NEG_INFINITY
            };
            let max_db = db_at_amplitude(self.max);
            if crosses_floor && next_db < DECIBEL_FLOOR_DB {
                return self
                    .validate(floor_amplitude)
                    .map_err(|_| NumericError::InvalidValue);
            }
            if next_db <= min_db {
                return Ok(self.min);
            }
            if next_db >= max_db {
                return Ok(self.max);
            }
            let next = amplitude_at_db(next_db);
            return self.validate(next).map_err(|_| NumericError::InvalidValue);
        }

        if crosses_floor {
            let next_position = (position + (if fine { 0.001 } else { 0.01 }) * direction)
                .clamp(0.0, DECIBEL_FLOOR);
            return self.from_normalized(next_position);
        }
        self.adjust(value, (if fine { 0.001 } else { 0.01 }) * direction)
    }
}

fn amplitude_to_normalized(value: f64, min: f64, max: f64) -> f64 {
    let floor_amplitude = amplitude_at_db(DECIBEL_FLOOR_DB);
    let split_amplitude = amplitude_at_db(DECIBEL_SPLIT_DB);
    if max <= floor_amplitude {
        return (value - min) / (max - min);
    }
    if min >= floor_amplitude {
        return (db_at_amplitude(value) - db_at_amplitude(min))
            / (db_at_amplitude(max) - db_at_amplitude(min));
    }
    if max <= split_amplitude {
        return if value <= floor_amplitude {
            DECIBEL_FLOOR * (value - min) / (floor_amplitude - min)
        } else {
            DECIBEL_FLOOR
                + (1.0 - DECIBEL_FLOOR) * (db_at_amplitude(value) - DECIBEL_FLOOR_DB)
                    / (db_at_amplitude(max) - DECIBEL_FLOOR_DB)
        };
    }
    if value <= floor_amplitude {
        DECIBEL_FLOOR * (value - min) / (floor_amplitude - min)
    } else if value <= split_amplitude {
        DECIBEL_FLOOR
            + (DECIBEL_SPLIT - DECIBEL_FLOOR) * (db_at_amplitude(value) - DECIBEL_FLOOR_DB)
                / (DECIBEL_SPLIT_DB - DECIBEL_FLOOR_DB)
    } else {
        DECIBEL_SPLIT
            + (1.0 - DECIBEL_SPLIT) * (db_at_amplitude(value) - DECIBEL_SPLIT_DB)
                / (db_at_amplitude(max) - DECIBEL_SPLIT_DB)
    }
}

fn normalized_to_amplitude(position: f64, min: f64, max: f64) -> f64 {
    let floor_amplitude = amplitude_at_db(DECIBEL_FLOOR_DB);
    let split_amplitude = amplitude_at_db(DECIBEL_SPLIT_DB);
    if max <= floor_amplitude {
        return min + position * (max - min);
    }
    if min >= floor_amplitude {
        let min_db = db_at_amplitude(min);
        let max_db = db_at_amplitude(max);
        return amplitude_at_db(min_db + position * (max_db - min_db));
    }
    if max <= split_amplitude {
        return if position <= DECIBEL_FLOOR {
            min + (position / DECIBEL_FLOOR) * (floor_amplitude - min)
        } else {
            let max_db = db_at_amplitude(max);
            let db = DECIBEL_FLOOR_DB
                + ((position - DECIBEL_FLOOR) / (1.0 - DECIBEL_FLOOR))
                    * (max_db - DECIBEL_FLOOR_DB);
            amplitude_at_db(db)
        };
    }
    if position <= DECIBEL_FLOOR {
        min + (position / DECIBEL_FLOOR) * (floor_amplitude - min)
    } else if position <= DECIBEL_SPLIT {
        let db = DECIBEL_FLOOR_DB
            + ((position - DECIBEL_FLOOR) / (DECIBEL_SPLIT - DECIBEL_FLOOR))
                * (DECIBEL_SPLIT_DB - DECIBEL_FLOOR_DB);
        amplitude_at_db(db)
    } else {
        let max_db = db_at_amplitude(max);
        let db = DECIBEL_SPLIT_DB
            + ((position - DECIBEL_SPLIT) / (1.0 - DECIBEL_SPLIT)) * (max_db - DECIBEL_SPLIT_DB);
        amplitude_at_db(db)
    }
}
