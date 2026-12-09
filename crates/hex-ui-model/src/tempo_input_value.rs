//! Convert, clamp, and format BPM input values for project and clip tempo controls.
//!
//! Interactive BPM controls cap at `999.99` BPM (five digits plus decimal point),
//! while `hex_project::Tempo` retains `1..=1000` BPM so older saved projects at
//! 1000 BPM still load cleanly.
use hex_project::Tempo;

pub const MIN_BPM: f64 = 1.0;
pub const MAX_BPM: f64 = 999.99;
pub const MAX_INPUT_MICRO_BPM: u32 = 999_990_000;
pub const BPM_DISPLAY_DECIMALS: u8 = 2;

pub fn tempo_value(value: f64) -> Option<Tempo> {
    if !value.is_finite() || !(MIN_BPM..=MAX_BPM).contains(&value) {
        return None;
    }
    let micro_bpm = (value * 1_000_000.0).round() as u32;
    if micro_bpm > MAX_INPUT_MICRO_BPM {
        return None;
    }
    Tempo::new(micro_bpm).ok()
}

/// Convert canonical `Tempo` to an in-range BPM value for interactive controls.
/// Legacy projects saved above `MAX_BPM` (up to canonical 1000 BPM) clamp for
/// display without mutating canonical project state.
pub fn clamp_display_bpm(tempo: Tempo) -> f64 {
    (f64::from(tempo.micro_bpm()) / 1_000_000.0).clamp(MIN_BPM, MAX_BPM)
}

/// Format a BPM value to at most two decimal places (`999.99`), trimming
/// trailing fractional zeros so whole tempos stay compact.
pub fn format_bpm(value: f64) -> String {
    format!("{value:.*}", usize::from(BPM_DISPLAY_DECIMALS))
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::{MAX_BPM, MIN_BPM, clamp_display_bpm, format_bpm, tempo_value};
    use hex_project::Tempo;

    #[test]
    fn project_tempo_range_and_micro_bpm_precision() {
        for value in [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            0.0,
            -1.0,
            0.999999,
            999.990001,
            1000.0,
            1000.000001,
        ] {
            assert!(tempo_value(value).is_none(), "value {value} must fail");
        }
        for (value, micro) in [
            (MIN_BPM, 1_000_000),
            (123.456789, 123_456_789),
            (MAX_BPM, 999_990_000),
        ] {
            assert_eq!(tempo_value(value).unwrap().micro_bpm(), micro);
        }
    }

    #[test]
    fn bpm_display_clamps_legacy_1000_bpm_and_formats_within_five_digits() {
        assert_eq!(
            clamp_display_bpm(Tempo::new(1_000_000_000).unwrap()),
            MAX_BPM
        );
        assert_eq!(clamp_display_bpm(Tempo::new(999_990_000).unwrap()), MAX_BPM);
        assert_eq!(clamp_display_bpm(Tempo::new(1_000_000).unwrap()), MIN_BPM);
        for (value, expected) in [
            (1.0, "1"),
            (120.0, "120"),
            (120.5, "120.5"),
            (120.05, "120.05"),
            (123.456789, "123.46"),
            (999.99, "999.99"),
        ] {
            let formatted = format_bpm(value);
            assert_eq!(formatted, expected);
            assert!(
                formatted.chars().filter(char::is_ascii_digit).count() <= 5,
                "{formatted:?} exceeds five digits"
            );
            assert!(formatted.len() <= 6, "{formatted:?} exceeds `999.99` width");
        }
    }
}
