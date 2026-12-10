//! Pure conversion of independent output sample peaks to display values.
const FLOOR_DB: f64 = -60.0;

/// Availability is supplied by the consumer; unchanged values never imply stale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MeterInput {
    Offline,
    Stopped,
    Fault,
    /// Raw, independently published channel sample peaks; their age is unknown.
    Last {
        left: f32,
        right: f32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Peak {
    Zero,
    BelowFloor,
    Level { db: f64, fraction: f32, above: bool },
    Invalid,
}

pub fn peak(amplitude: f32) -> Peak {
    if !amplitude.is_finite() || amplitude < 0.0 {
        return Peak::Invalid;
    }
    if amplitude == 0.0 {
        return Peak::Zero;
    }
    let db = if amplitude == 0.001 {
        FLOOR_DB
    } else {
        20.0 * f64::from(amplitude).log10()
    };
    // Compare in the input domain so the representable floor is not lost to
    // log rounding, and above-unity indication survives rounded 0.0 readouts.
    if amplitude < 0.001 {
        Peak::BelowFloor
    } else {
        Peak::Level {
            db,
            fraction: ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0) as f32,
            above: amplitude > 1.0,
        }
    }
}

impl Peak {
    fn write_to(self, out: &mut String) {
        use std::fmt::Write as _;
        match self {
            Self::Zero => out.push_str("-inf"),
            Self::BelowFloor => out.push_str("<-60"),
            Self::Invalid => out.push_str("invalid"),
            Self::Level { db, above, .. } => {
                if db > 99.9 {
                    out.push_str(">99.9");
                } else if db.abs() < 0.05 {
                    out.push_str(if above { "+0.0" } else { "0.0" });
                } else if db > 0.0 {
                    let _ = write!(out, "+{db:.1}");
                } else {
                    let _ = write!(out, "{db:.1}");
                }
                if above {
                    out.push('!');
                }
            }
        }
    }

    #[cfg(test)]
    fn text(self) -> String {
        let mut out = String::new();
        self.write_to(&mut out);
        out
    }

    pub fn fraction(self) -> f32 {
        match self {
            Self::Level { fraction, .. } => fraction,
            _ => 0.0,
        }
    }

    pub fn above(self) -> bool {
        matches!(self, Self::Level { above: true, .. })
    }
}

/// Bounded visible text; `!` indicates only a reported sample magnitude above 1.
pub fn readout(input: MeterInput) -> String {
    match input {
        MeterInput::Offline => "sample peak · offline".into(),
        MeterInput::Stopped => "sample peak · stopped".into(),
        MeterInput::Fault => "sample peak · fault".into(),
        MeterInput::Last { left, right } => {
            let mut out = String::with_capacity(32);
            out.push_str("last l ");
            peak(left).write_to(&mut out);
            out.push_str(" r ");
            peak(right).write_to(&mut out);
            out.push_str(" dbfs");
            out
        }
    }
}

/// Compact visible text for the bottom status bar meter.
pub fn compact_readout(input: MeterInput) -> String {
    match input {
        MeterInput::Offline => "offline".into(),
        MeterInput::Stopped => "-inf db".into(),
        MeterInput::Fault => "fault".into(),
        MeterInput::Last { left, right } => {
            let mut out = String::with_capacity(20);
            peak(left).write_to(&mut out);
            out.push_str(" / ");
            peak(right).write_to(&mut out);
            out.push_str(" db");
            out
        }
    }
}

/// Descriptive textual state for a consumer; this does not register OS AX roles.
pub fn description(input: MeterInput) -> String {
    match input {
        MeterInput::Last { .. } => format!(
            "{} · pre-conversion sample peaks · age unknown · channels independently reported · scale -60 to 0 dbfs · ! means sample above unity",
            readout(input)
        ),
        _ => readout(input),
    }
}

#[cfg(test)]
#[path = "output_meter_logic_tests.rs"]
mod tests;
