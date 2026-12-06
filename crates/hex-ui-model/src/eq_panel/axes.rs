//! Calibrated EQ frequency normalization matching authored curves and nodes.

const MIN_FREQUENCY_HZ: f32 = 20.0;
const MAX_FREQUENCY_HZ: f32 = 20_000.0;

pub fn upper(rate: u32) -> f32 {
    (rate as f32 * 0.49).clamp(MIN_FREQUENCY_HZ, MAX_FREQUENCY_HZ)
}

pub fn x(frequency: f32, rate: u32) -> f32 {
    x_with_upper(frequency, upper(rate))
}

pub fn x_with_upper(frequency: f32, upper: f32) -> f32 {
    if !frequency.is_finite()
        || !upper.is_finite()
        || upper <= MIN_FREQUENCY_HZ
        || frequency <= MIN_FREQUENCY_HZ
    {
        return 0.0;
    }
    let span = (upper / MIN_FREQUENCY_HZ).ln();
    if !span.is_finite() || span <= 0.0 {
        return 0.0;
    }
    let ratio = (frequency / MIN_FREQUENCY_HZ).ln() / span;
    if !ratio.is_finite() {
        return 0.0;
    }
    ratio.clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axes_guard_low_rates_and_invalid_bounds_without_nan() {
        for rate in [0, 1, 40, 41, 48_000, 192_000] {
            let top = upper(rate);
            assert!(top.is_finite() && (MIN_FREQUENCY_HZ..=MAX_FREQUENCY_HZ).contains(&top));
            for freq in [
                f32::NAN,
                f32::NEG_INFINITY,
                -10.0,
                0.0,
                20.0,
                1_000.0,
                20_000.0,
                f32::INFINITY,
            ] {
                let normalized = x(freq, rate);
                assert!(
                    normalized.is_finite() && (0.0..=1.0).contains(&normalized),
                    "rate={rate} freq={freq} -> {normalized}"
                );
            }
        }
        for bad_upper in [
            f32::NAN,
            f32::NEG_INFINITY,
            -1.0,
            0.0,
            19.6,
            20.0,
            f32::INFINITY,
        ] {
            for freq in [0.0, 20.0, 100.0, 20_000.0, f32::NAN, f32::INFINITY] {
                let normalized = x_with_upper(freq, bad_upper);
                assert!(
                    normalized.is_finite() && (0.0..=1.0).contains(&normalized),
                    "upper={bad_upper} freq={freq} -> {normalized}"
                );
            }
        }
        assert_eq!(x_with_upper(20.0, 20_000.0), 0.0);
        assert_eq!(x_with_upper(20_000.0, 20_000.0), 1.0);
    }
}
