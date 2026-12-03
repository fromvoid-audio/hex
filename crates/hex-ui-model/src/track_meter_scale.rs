//! Track/return sample-peak display units; fader values and audio are untouched.
pub const FLOOR_AMPLITUDE: f32 = 0.000_316_227_76;
const FLOOR_DB: f64 = -70.0;
const CEILING_DB: f64 = 6.0;
const REFERENCE_HEIGHT: f64 = 1080.0;
const UNITY_HEIGHT: f64 = 969.0;
pub const UNITY_FRACTION: f32 = (UNITY_HEIGHT / REFERENCE_HEIGHT) as f32;

// Piecewise meter tick heights above the bottom of the expanded meter,
// with labeled ticks down to -60 dB and an exact midpoint at -24 dB.
const TICKS: [(f64, f64); 13] = [
    (FLOOR_DB, 0.0),
    (-60.0, 61.0),
    (-54.0, 121.0),
    (-48.0, 185.0),
    (-42.0, 257.0),
    (-36.0, 337.0),
    (-30.0, 433.0),
    (-24.0, REFERENCE_HEIGHT / 2.0),
    (-18.0, 647.0),
    (-12.0, 755.0),
    (-6.0, 863.0),
    (0.0, UNITY_HEIGHT),
    (CEILING_DB, REFERENCE_HEIGHT),
];

/// One labeled decibel reference mark shared by Console meters and faders.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScaleTick {
    pub db: f64,
    pub label: &'static str,
    pub fraction: f32,
    /// 0 = always shown (except ultra-tiny), 1 = medium+, 2 = tall+.
    pub priority: u8,
}

/// Ordered top-to-bottom labeled ticks matching [`TICKS`] and the Ableton-style
/// Console mixer dB ruler (`6, 0, 6, 12, ... 60`).
pub const LABELED_TICKS: [ScaleTick; 12] = [
    ScaleTick {
        db: 6.0,
        label: "6",
        fraction: 1.0,
        priority: 0,
    },
    ScaleTick {
        db: 0.0,
        label: "0",
        fraction: (969.0 / REFERENCE_HEIGHT) as f32,
        priority: 0,
    },
    ScaleTick {
        db: -6.0,
        label: "6",
        fraction: (863.0 / REFERENCE_HEIGHT) as f32,
        priority: 2,
    },
    ScaleTick {
        db: -12.0,
        label: "12",
        fraction: (755.0 / REFERENCE_HEIGHT) as f32,
        priority: 1,
    },
    ScaleTick {
        db: -18.0,
        label: "18",
        fraction: (647.0 / REFERENCE_HEIGHT) as f32,
        priority: 2,
    },
    ScaleTick {
        db: -24.0,
        label: "24",
        fraction: 0.5,
        priority: 0,
    },
    ScaleTick {
        db: -30.0,
        label: "30",
        fraction: (433.0 / REFERENCE_HEIGHT) as f32,
        priority: 2,
    },
    ScaleTick {
        db: -36.0,
        label: "36",
        fraction: (337.0 / REFERENCE_HEIGHT) as f32,
        priority: 1,
    },
    ScaleTick {
        db: -42.0,
        label: "42",
        fraction: (257.0 / REFERENCE_HEIGHT) as f32,
        priority: 2,
    },
    ScaleTick {
        db: -48.0,
        label: "48",
        fraction: (185.0 / REFERENCE_HEIGHT) as f32,
        priority: 1,
    },
    ScaleTick {
        db: -54.0,
        label: "54",
        fraction: (121.0 / REFERENCE_HEIGHT) as f32,
        priority: 2,
    },
    ScaleTick {
        db: -60.0,
        label: "60",
        fraction: (61.0 / REFERENCE_HEIGHT) as f32,
        priority: 0,
    },
];

/// Whether a decibel scale label should be painted at the given meter well height
/// so adjacent labels never collide when faders are resized compactly.
pub fn label_visible_for_height(tick: ScaleTick, meter_height: f32) -> bool {
    if !meter_height.is_finite() || meter_height < 52.0 {
        return tick.db == 0.0;
    }
    if meter_height < 120.0 {
        tick.priority == 0
    } else if meter_height < 200.0 {
        tick.priority <= 1
    } else {
        true
    }
}

/// Compact peak-hold box text for Console mixer strips (no `dbfs` suffix).
pub fn compact_peak_readout(amplitude: f32) -> String {
    if !amplitude.is_finite() || amplitude < 0.0 {
        return "--".into();
    }
    if amplitude <= FLOOR_AMPLITUDE {
        return "-inf".into();
    }
    let db = 20.0 * f64::from(amplitude).log10();
    if db.abs() < 0.05 {
        "0.0".into()
    } else if db > 0.0 {
        format!("+{db:.1}")
    } else if db > -10.0 {
        format!("{db:.2}")
    } else {
        format!("{db:.1}")
    }
}

pub fn fraction(amplitude: f32) -> f32 {
    if !amplitude.is_finite() || amplitude <= FLOOR_AMPLITUDE {
        return 0.0;
    }
    let db = 20.0 * f64::from(amplitude).log10();
    for (&(lower_db, lower_height), &(upper_db, upper_height)) in TICKS.iter().zip(&TICKS[1..]) {
        if db <= upper_db {
            let step = ((db - lower_db) / (upper_db - lower_db)).max(0.0);
            return ((lower_height + (upper_height - lower_height) * step) / REFERENCE_HEIGHT)
                as f32;
        }
    }
    1.0
}

pub fn readout(amplitude: f32) -> String {
    if !amplitude.is_finite() || amplitude < 0.0 {
        return "invalid".into();
    }
    if amplitude == 0.0 {
        return "−∞ dbfs".into();
    }
    if amplitude < FLOOR_AMPLITUDE {
        return "<−70 dbfs".into();
    }
    let db = if amplitude == FLOOR_AMPLITUDE {
        FLOOR_DB
    } else {
        20.0 * f64::from(amplitude).log10()
    };
    if db.abs() < 0.05 {
        "0.0 dbfs".into()
    } else if db > 0.0 {
        format!("+{db:.1} dbfs")
    } else {
        format!("{db:.1} dbfs")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_floor_unity_and_headroom_use_the_display_scale() {
        for (amplitude, expected) in [
            (0.0, 0.0),
            (FLOOR_AMPLITUDE, 0.0),
            (0.001, 0.0565),
            (10_f32.powf(-48.0 / 20.0), 0.1713),
            (10_f32.powf(-30.0 / 20.0), 0.4009),
            (10_f32.powf(-24.0 / 20.0), 0.5),
            (10_f32.powf(-12.0 / 20.0), 0.6991),
            (1.0, 0.8972),
            (10_f32.powf(6.0 / 20.0), 1.0),
            (100.0, 1.0),
        ] {
            assert!(
                (fraction(amplitude) - expected).abs() < 0.0001,
                "amplitude={amplitude}, expected={expected}, actual={}",
                fraction(amplitude)
            );
        }
        assert_eq!(readout(0.0), "−∞ dbfs");
        assert_eq!(readout(FLOOR_AMPLITUDE / 2.0), "<−70 dbfs");
        assert_eq!(readout(FLOOR_AMPLITUDE), "-70.0 dbfs");
        assert_eq!(readout(1.0), "0.0 dbfs");
        assert!((fraction(1.0) - UNITY_FRACTION).abs() < 0.0001);
        assert_eq!(readout(10_f32.powf(6.0 / 20.0)), "+6.0 dbfs");
        assert_eq!(readout(100.0), "+40.0 dbfs");
        // An intermediate value stays between the adjacent labeled ticks.
        assert!((0.5..0.5991).contains(&fraction(10_f32.powf(-21.0 / 20.0))));
    }

    #[test]
    fn malformed_and_extreme_inputs_have_bounded_display_geometry() {
        for amplitude in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0] {
            assert_eq!(fraction(amplitude), 0.0);
            assert_eq!(readout(amplitude), "invalid");
        }
        assert_eq!(fraction(f32::MAX), 1.0);
        assert_eq!(fraction(f32::MIN_POSITIVE), 0.0);
        assert_eq!(readout(-0.0), "−∞ dbfs");
    }

    #[test]
    fn labeled_ticks_align_with_fraction_and_adapt_to_meter_height() {
        for tick in LABELED_TICKS {
            let amp = 10_f32.powf((tick.db / 20.0) as f32);
            assert!(
                (fraction(amp) - tick.fraction).abs() < 0.0002,
                "tick {} dB fraction mismatch: {} vs {}",
                tick.db,
                tick.fraction,
                fraction(amp)
            );
        }
        let compact: Vec<_> = LABELED_TICKS
            .into_iter()
            .filter(|t| label_visible_for_height(*t, 80.0))
            .collect();
        let medium: Vec<_> = LABELED_TICKS
            .into_iter()
            .filter(|t| label_visible_for_height(*t, 150.0))
            .collect();
        let tall: Vec<_> = LABELED_TICKS
            .into_iter()
            .filter(|t| label_visible_for_height(*t, 240.0))
            .collect();
        assert_eq!(compact.len(), 4);
        assert_eq!(medium.len(), 7);
        assert_eq!(tall.len(), 12);
        assert_eq!(compact_peak_readout(0.0), "-inf");
        assert_eq!(compact_peak_readout(1.0), "0.0");
        assert_eq!(compact_peak_readout(10_f32.powf(-7.65 / 20.0)), "-7.65");
        assert_eq!(compact_peak_readout(10_f32.powf(-11.7 / 20.0)), "-11.7");
        assert_eq!(compact_peak_readout(10_f32.powf(1.2 / 20.0)), "+1.2");
        assert_eq!(compact_peak_readout(f32::NAN), "--");
    }
}
