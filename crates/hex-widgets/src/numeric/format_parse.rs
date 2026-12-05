//! Formatting, parsing, and strict draft-prefix validation for [`NumericSpec`].
use super::{NumericError, NumericScale, NumericSpec, amplitude_at_db, db_at_amplitude};

impl NumericSpec {
    pub fn format(&self, value: f64) -> Result<String, NumericError> {
        let value = self.validate(value)?;
        if let Some(formatter) = &self.formatter {
            let formatted = formatter(value);
            // Keep the widget's value field single-line even when a caller codec
            // accidentally returns multiline display text.
            return Ok(formatted.replace(['\n', '\r'], " "));
        }
        if self.scale == NumericScale::LinearAmplitudeDecibels {
            if value == 0.0 {
                return Ok("-inf db".to_owned());
            }
            let decibels = db_at_amplitude(value);
            let sign = if decibels > 0.0 { "+" } else { "" };
            return Ok(format!(
                "{sign}{:.*} db",
                usize::from(self.precision),
                decibels
            ));
        }
        let mut formatted = format!("{:.*}", usize::from(self.precision), value);
        if let Some(unit) = &self.unit
            && !unit.is_empty()
        {
            formatted.push(' ');
            formatted.push_str(unit);
        }
        Ok(formatted)
    }

    /// Parse the displayed numeric value, accepting its optional unit suffix.
    pub fn parse(&self, text: &str) -> Result<f64, NumericError> {
        self.parse_with_current(text, None)
    }

    /// Parse editor text for a control currently showing `current`.
    pub fn parse_with_current(
        &self,
        text: &str,
        current: Option<f64>,
    ) -> Result<f64, NumericError> {
        if let Some(parser) = &self.parser {
            return parser(text, current)
                .ok_or(NumericError::InvalidText)
                .and_then(|value| self.validate(value).map_err(|_| NumericError::InvalidText));
        }
        let text = text.trim();
        if self.scale == NumericScale::LinearAmplitudeDecibels {
            return self.parse_amplitude_decibels(text);
        }
        let numeric = if let Some(unit) = &self.unit {
            text.strip_suffix(unit.as_ref())
                .map(str::trim_end)
                .unwrap_or(text)
        } else {
            text
        };
        let value = numeric
            .parse::<f64>()
            .map_err(|_| NumericError::InvalidText)?;
        self.validate(value).map_err(|_| NumericError::InvalidText)
    }

    fn parse_amplitude_decibels(&self, text: &str) -> Result<f64, NumericError> {
        let lower = text.to_ascii_lowercase();
        let numeric = lower
            .strip_suffix("db")
            .map(str::trim_end)
            .unwrap_or(lower.as_str());
        if numeric == "-inf" {
            return if self.min == 0.0 {
                Ok(0.0)
            } else {
                Err(NumericError::InvalidText)
            };
        }
        let decibels = numeric
            .parse::<f64>()
            .map_err(|_| NumericError::InvalidText)?;
        if !decibels.is_finite() {
            return Err(NumericError::InvalidText);
        }
        let max_db = db_at_amplitude(self.max);
        let rounded_max = format!("{:.*}", usize::from(self.precision), max_db);
        let min_db = if self.min > 0.0 {
            db_at_amplitude(self.min)
        } else {
            f64::NEG_INFINITY
        };
        let rounded_min = if min_db.is_finite() {
            format!("{:.*}", usize::from(self.precision), min_db)
        } else {
            String::new()
        };
        if min_db.is_finite() && rounded_min.parse::<f64>().ok() == Some(decibels) {
            return Ok(self.min);
        }
        // The canonical maximum may be an f32-rounded amplitude whose printed
        // dB value is a tiny fraction above its mathematical value. Accept the
        // displayed endpoint exactly, while refusing numerically higher values.
        if decibels > max_db {
            if rounded_max.parse::<f64>().ok() == Some(decibels) {
                return Ok(self.max);
            }
            return Err(NumericError::InvalidText);
        }
        let amplitude = amplitude_at_db(decibels);
        if !amplitude.is_finite()
            || amplitude == 0.0
            || (amplitude as f32) == 0.0
            || !(self.min..=self.max).contains(&amplitude)
        {
            return Err(NumericError::InvalidText);
        }
        self.validate(amplitude)
            .map_err(|_| NumericError::InvalidText)
    }

    /// Return whether `text` is a syntactically plausible in-progress draft
    /// for this numeric spec, used when strict character filtering is enabled.
    pub fn is_valid_draft_prefix(&self, text: &str) -> bool {
        if self.parser.is_some() {
            return true;
        }
        match self.scale {
            NumericScale::LinearAmplitudeDecibels => {
                is_valid_db_draft_prefix(text, self.min == 0.0)
            }
            _ => is_valid_standard_numeric_prefix(
                text,
                self.min < 0.0,
                !self.integer_values(),
                self.unit.as_deref(),
            ),
        }
    }
}

fn is_valid_db_draft_prefix(text: &str, allow_neg_inf: bool) -> bool {
    let s = text.trim_start_matches(' ');
    if s.is_empty() {
        return true;
    }
    let bytes = s.as_bytes();
    let mut idx = 0;
    let mut negative = false;
    if matches!(bytes[idx], b'+' | b'-') {
        negative = bytes[idx] == b'-';
        idx += 1;
        if idx == bytes.len() {
            return true;
        }
    }
    if negative && allow_neg_inf && bytes[idx].eq_ignore_ascii_case(&b'i') {
        const INF: &[u8] = b"inf";
        let mut matched = 0;
        while idx < bytes.len() && matched < INF.len() {
            if !bytes[idx].eq_ignore_ascii_case(&INF[matched]) {
                return false;
            }
            idx += 1;
            matched += 1;
        }
        if idx == bytes.len() {
            return true;
        }
        if matched < INF.len() {
            return false;
        }
        return is_valid_unit_suffix_prefix(&s[idx..], "db");
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    while idx < bytes.len() {
        match bytes[idx] {
            b'0'..=b'9' => {
                saw_digit = true;
                idx += 1;
            }
            b'.' if !saw_dot => {
                saw_dot = true;
                idx += 1;
            }
            _ => break,
        }
    }
    if idx == bytes.len() {
        return true;
    }
    if !saw_digit {
        return false;
    }
    is_valid_unit_suffix_prefix(&s[idx..], "db")
}

fn is_valid_standard_numeric_prefix(
    text: &str,
    allow_negative: bool,
    allow_decimal: bool,
    unit: Option<&str>,
) -> bool {
    let s = text.trim_start_matches(' ');
    if s.is_empty() {
        return true;
    }
    let bytes = s.as_bytes();
    let mut idx = 0;
    if bytes[idx] == b'+' || (allow_negative && bytes[idx] == b'-') {
        idx += 1;
        if idx == bytes.len() {
            return true;
        }
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    while idx < bytes.len() {
        match bytes[idx] {
            b'0'..=b'9' => {
                saw_digit = true;
                idx += 1;
            }
            b'.' if allow_decimal && !saw_dot => {
                saw_dot = true;
                idx += 1;
            }
            _ => break,
        }
    }
    if idx == bytes.len() {
        return true;
    }
    if !saw_digit {
        return false;
    }
    match unit.filter(|u| !u.is_empty()) {
        Some(unit) => is_valid_unit_suffix_prefix(&s[idx..], unit),
        None => s[idx..].bytes().all(|b| b == b' '),
    }
}

fn is_valid_unit_suffix_prefix(rest: &str, unit: &str) -> bool {
    let rest = rest.trim_start_matches(' ');
    if rest.is_empty() {
        return true;
    }
    let trimmed = rest.trim_end_matches(' ');
    if trimmed.len() > unit.len() || !trimmed.is_ascii() {
        return false;
    }
    if trimmed.len() < rest.len() && trimmed.len() < unit.len() {
        return false;
    }
    unit.as_bytes()[..trimmed.len()]
        .iter()
        .zip(trimmed.as_bytes())
        .all(|(expected, actual)| expected.eq_ignore_ascii_case(actual))
}
