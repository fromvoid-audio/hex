use super::*;

#[test]
fn logarithmic_positions_round_trip_across_narrow_and_wide_ranges() {
    for min in [1.0e-300, 20_000.0f64, 1.0e300] {
        let max = f64::from_bits(min.to_bits() + 8);
        let log =
            NumericSpec::new(min, max, min, NumericScale::Logarithmic, 2, None::<String>).unwrap();
        let mut previous = -1.0;
        for step in 0..=8 {
            let value = f64::from_bits(min.to_bits() + step);
            let position = log.to_normalized(value).unwrap();
            assert!(
                (0.0..=1.0).contains(&position) && position > previous,
                "invalid log position {position} for step {step}"
            );
            assert_eq!(log.from_normalized(position).unwrap(), value);
            previous = position;
        }
        assert_eq!(
            log.from_normalized(0.5).unwrap(),
            f64::from_bits(min.to_bits() + 4)
        );
    }

    // Taking max/min for this span would overflow, although both bounds are finite.
    let min = f64::MIN_POSITIVE;
    let max = f64::MAX;
    let log =
        NumericSpec::new(min, max, 1.0, NumericScale::Logarithmic, 2, None::<String>).unwrap();
    assert_eq!(log.to_normalized(min).unwrap(), 0.0);
    assert_eq!(log.to_normalized(max).unwrap(), 1.0);
    let middle = log.from_normalized(0.5).unwrap();
    assert!((middle - 2.0).abs() < 1e-12);
    assert!((log.to_normalized(middle).unwrap() - 0.5).abs() < 1e-12);
}

#[test]
fn linear_logarithmic_and_bipolar_mapping_obey_endpoints_and_center() {
    let linear =
        NumericSpec::new(0.0, 100.0, 50.0, NumericScale::Linear, 1, None::<Arc<str>>).unwrap();
    assert_eq!(linear.from_normalized(0.0).unwrap(), 0.0);
    assert_eq!(linear.from_normalized(0.5).unwrap(), 50.0);
    assert_eq!(linear.from_normalized(1.0).unwrap(), 100.0);
    assert_eq!(linear.to_normalized(25.0).unwrap(), 0.25);

    let log = NumericSpec::new(
        20.0,
        20_000.0,
        200.0,
        NumericScale::Logarithmic,
        0,
        None::<Arc<str>>,
    )
    .unwrap();
    assert_eq!(log.from_normalized(0.0).unwrap(), 20.0);
    assert_eq!(log.from_normalized(1.0).unwrap(), 20_000.0);
    assert_eq!(log.from_normalized(-1.0).unwrap(), 20.0);
    assert_eq!(log.from_normalized(2.0).unwrap(), 20_000.0);
    assert!((log.from_normalized(0.5).unwrap() - 632.4555).abs() < 0.01);
    assert!((log.to_normalized(20_000.0).unwrap() - 1.0).abs() < 1.0e-12);

    let bipolar =
        NumericSpec::new(-2.0, 8.0, 0.0, NumericScale::Bipolar, 2, None::<Arc<str>>).unwrap();
    assert_eq!(bipolar.to_normalized(0.0).unwrap(), 0.5);
    assert_eq!(bipolar.from_normalized(0.5).unwrap(), 0.0);
    assert!(!bipolar.from_normalized(0.5).unwrap().is_sign_negative());
    assert_eq!(bipolar.from_normalized(0.25).unwrap(), -1.0);
    assert_eq!(bipolar.from_normalized(0.75).unwrap(), 4.0);
}

#[test]
fn domains_reject_nonfinite_values_and_clamp_pointer_deltas() {
    let spec = NumericSpec::new(0.0, 1.0, 0.5, NumericScale::Linear, 2, None::<Arc<str>>).unwrap();
    assert_eq!(spec.adjust(0.9, 0.5).unwrap(), 1.0);
    assert_eq!(spec.adjust(0.1, -0.5).unwrap(), 0.0);
    assert!(spec.from_normalized(f64::NAN).is_err());
    assert!(spec.validate(f64::INFINITY).is_err());
    assert!(
        NumericSpec::new(
            0.0,
            1.0,
            0.5,
            NumericScale::Logarithmic,
            2,
            None::<Arc<str>>
        )
        .is_err()
    );
    assert!(
        NumericSpec::new(
            -1.0,
            1.0,
            0.0,
            NumericScale::Logarithmic,
            2,
            None::<Arc<str>>
        )
        .is_err()
    );
    assert!(NumericSpec::new(-1.0, 1.0, 0.0, NumericScale::Linear, 10, None::<Arc<str>>).is_err());
    assert!(
        NumericSpec::new(
            -f64::MAX,
            f64::MAX,
            0.0,
            NumericScale::Linear,
            2,
            None::<Arc<str>>,
        )
        .is_err()
    );
}

#[test]
fn custom_formatter_cannot_inject_line_breaks_into_the_value_field() {
    let spec = NumericSpec::new(
        1.0,
        20_000.0,
        20_000.0,
        NumericScale::Logarithmic,
        0,
        None::<Arc<str>>,
    )
    .unwrap()
    .with_codec(|_| "20\n000\r hz".to_owned(), |_| Some(20_000.0));
    assert_eq!(spec.format(20_000.0).unwrap(), "20 000  hz");
}

#[test]
fn formatted_values_parse_units_and_refuse_out_of_range_text() {
    let spec = NumericSpec::new(0.0, 2.0, 1.25, NumericScale::Linear, 2, Some("db")).unwrap();
    assert_eq!(spec.format(1.25).unwrap(), "1.25 db");
    assert_eq!(spec.parse(" 1.25 db ").unwrap(), 1.25);
    assert!(spec.parse("nan").is_err());
    assert!(spec.parse("2.01 db").is_err());
}

#[test]
fn absent_and_empty_units_do_not_add_a_separator() {
    for unit in [None, Some("")] {
        let spec = NumericSpec::new(0.0, 2.0, 1.25, NumericScale::Linear, 2, unit).unwrap();
        assert_eq!(spec.format(1.25).unwrap(), "1.25");
        assert_eq!(spec.parse("1.25").unwrap(), 1.25);
    }
}

#[test]
fn caller_codec_formats_and_parses_while_retaining_domain_validation() {
    let spec = NumericSpec::new(0.0, 1.0, 0.5, NumericScale::Linear, 2, None::<Arc<str>>)
        .unwrap()
        .with_codec(
            |value| format!("{}%", (value * 100.0).round()),
            |text| {
                text.strip_suffix('%')?
                    .parse::<f64>()
                    .ok()
                    .map(|value| value / 100.0)
            },
        );
    assert_eq!(spec.format(0.25).unwrap(), "25%");
    assert_eq!(spec.parse("25%").unwrap(), 0.25);
    assert!(spec.parse("150%").is_err());
    let invalid_display =
        NumericSpec::new(0.0, 1.0, 0.5, NumericScale::Linear, 2, None::<Arc<str>>)
            .unwrap()
            .with_codec(|_| "line\nbreak".to_owned(), |_| Some(0.5));
    assert_eq!(invalid_display.format(0.5).unwrap(), "line break");
}

#[test]
fn amplitude_decibel_mapping_is_bounded_invertible_and_monotonic() {
    let max = f64::from(56.234_13_f32);
    let spec = NumericSpec::new(
        0.0,
        max,
        1.0,
        NumericScale::LinearAmplitudeDecibels,
        2,
        Some("db"),
    )
    .unwrap();
    let split = amplitude_at_db(DECIBEL_SPLIT_DB);
    let floor = amplitude_at_db(DECIBEL_FLOOR_DB);
    assert!((spec.from_normalized(DECIBEL_SPLIT).unwrap() - split).abs() < 1.0e-12);
    assert!((spec.to_normalized(split).unwrap() - DECIBEL_SPLIT).abs() < 1.0e-12);
    assert!((spec.from_normalized(DECIBEL_FLOOR).unwrap() - floor).abs() < 1.0e-12);
    assert!((spec.to_normalized(floor).unwrap() - DECIBEL_FLOOR).abs() < 1.0e-12);
    assert!((spec.to_normalized(1.0).unwrap() - 0.5047).abs() < 1.0e-3);
    let neg36 = spec.to_normalized(amplitude_at_db(-36.0)).unwrap();
    assert!(
        neg36 > 0.15 && neg36 < DECIBEL_SPLIT,
        "-36 db keeps vertical resolution: {neg36}"
    );
    assert_eq!(spec.from_normalized(0.0).unwrap(), 0.0);
    assert_eq!(spec.from_normalized(1.0).unwrap(), max);
    assert_eq!(spec.format(0.0).unwrap(), "-inf db");
    assert_eq!(spec.format(1.0).unwrap(), "0.00 db");
    assert_eq!(spec.format(max).unwrap(), "+35.00 db");
    assert_eq!(spec.parse("-inf db").unwrap(), 0.0);
    assert_eq!(spec.parse("0.00 db").unwrap(), 1.0);
    assert_eq!(spec.parse("35.00 db").unwrap(), max);
    assert_eq!(spec.parse("+35.00 db").unwrap(), max);
    assert!(spec.parse("35.01 db").is_err());

    for (lo, hi) in [
        (0.0, max),
        (0.0, 16.0),
        (0.0, 2.0),
        (0.0, 0.05),
        (0.001, 1.0),
        (0.0, 0.0001),
    ] {
        let range = NumericSpec::new(
            lo,
            hi,
            lo,
            NumericScale::LinearAmplitudeDecibels,
            2,
            Some("db"),
        )
        .unwrap();
        let mut previous = lo;
        for index in 0..=1000 {
            let position = f64::from(index) / 1000.0;
            let value = range.from_normalized(position).unwrap();
            assert!(
                value >= previous,
                "mapping decreased at {position} for {lo}..={hi}"
            );
            assert!(
                (range.to_normalized(value).unwrap() - position).abs() < 1.0e-10,
                "round trip drifted at {position} for {lo}..={hi}"
            );
            previous = value;
        }
    }
}

#[test]
fn amplitude_decibel_input_rejects_malformed_nonfinite_and_f32_underflow() {
    let spec = NumericSpec::new(
        0.0,
        f64::from(56.234_13_f32),
        1.0,
        NumericScale::LinearAmplitudeDecibels,
        2,
        Some("db"),
    )
    .unwrap();
    for input in [
        "nan",
        "inf",
        "+inf",
        "-1000 db",
        "35.004 db",
        "35.01 db",
        "oops",
    ] {
        assert!(spec.parse(input).is_err(), "accepted {input:?}");
    }
    assert!(
        NumericSpec::new(
            1.0,
            2.0,
            1.0,
            NumericScale::LinearAmplitudeDecibels,
            2,
            Some("db"),
        )
        .unwrap()
        .parse("-inf db")
        .is_err()
    );
    assert!(
        NumericSpec::new(
            -0.1,
            2.0,
            1.0,
            NumericScale::LinearAmplitudeDecibels,
            2,
            Some("db"),
        )
        .is_err()
    );
    let rounded_min = f64::from(0.1_f32);
    let bounded = NumericSpec::new(
        rounded_min,
        1.0,
        rounded_min,
        NumericScale::LinearAmplitudeDecibels,
        2,
        Some("db"),
    )
    .unwrap();
    assert_eq!(bounded.parse("-20.00 db").unwrap(), rounded_min);
    assert!(bounded.parse("-20.01 db").is_err());
}

#[test]
fn amplitude_decibel_keyboard_steps_use_db_above_the_split_and_fine_shift_steps() {
    let spec = NumericSpec::new(
        0.0,
        f64::from(56.234_13_f32),
        1.0,
        NumericScale::LinearAmplitudeDecibels,
        2,
        Some("db"),
    )
    .unwrap();
    let next_db = spec.step(1.0, 1.0, false).unwrap();
    assert!((db_at_amplitude(next_db) - 1.0).abs() < 1.0e-12);
    let fine_db = spec.step(1.0, -1.0, true).unwrap();
    assert!((db_at_amplitude(fine_db) + 0.1).abs() < 1.0e-12);
    let split = amplitude_at_db(DECIBEL_SPLIT_DB);
    assert!((db_at_amplitude(spec.step(split, -1.0, false).unwrap()) + 19.0).abs() < 1.0e-12);
    assert_eq!(spec.step(0.0, -1.0, false).unwrap(), 0.0);
    assert_eq!(spec.step(spec.max(), 1.0, false).unwrap(), spec.max());

    let positive_range = NumericSpec::new(
        1.0,
        2.0,
        1.0,
        NumericScale::LinearAmplitudeDecibels,
        2,
        Some("db"),
    )
    .unwrap();
    assert_eq!(positive_range.step(1.0, -1.0, false).unwrap(), 1.0);
    assert!((positive_range.step(1.0, 1.0, false).unwrap() - amplitude_at_db(1.0)).abs() < 1.0e-12);
}

mod keyboard_step_tests {
    use super::*;

    #[test]
    fn ordinary_steps_use_value_units_and_custom_display_steps_still_validate() {
        for scale in [NumericScale::Linear, NumericScale::Logarithmic] {
            let spec = NumericSpec::new(1.0, 10000.0, 220.0, scale, 2, None::<&str>).unwrap();
            assert_eq!(spec.step(220.0, 1.0, false), Ok(221.0));
            assert_eq!(spec.step(220.0, -1.0, true), Ok(219.9));
            assert_eq!(spec.step(1.0, -1.0, false), Ok(1.0));
        }
        let spec = NumericSpec::new(0.0, 4.0, 1.0, NumericScale::Linear, 2, None::<&str>).unwrap();
        let percent = spec
            .clone()
            .with_keyboard_stepper(|value, delta| Some(value + delta / 100.0));
        assert_eq!(percent.step(1.0, 1.0, false), Ok(1.01));
        assert_eq!(percent.step(1.0, -1.0, true), Ok(0.999));
        assert_eq!(percent.step(4.0, 1.0, false), Ok(4.0));
        assert!(percent.step(f64::NAN, 1.0, false).is_err());
        assert!(percent.step(1.0, f64::INFINITY, false).is_err());
        assert!(
            spec.clone()
                .with_keyboard_stepper(|_, _| Some(f64::NAN))
                .step(1.0, 1.0, false)
                .is_err()
        );
        assert!(
            spec.clone()
                .with_keyboard_stepper(|_, _| None)
                .step(1.0, 1.0, false)
                .is_err()
        );
        let integer = percent.with_integer_values().unwrap();
        assert_eq!(integer.step(1.0, 1.0, true), Ok(2.0));
        let explicit = spec
            .with_keyboard_stepper(|_, _| None)
            .with_keyboard_steps(0.5, 0.05)
            .unwrap();
        assert_eq!(explicit.step(1.0, 1.0, true), Ok(1.05));
    }

    #[test]
    fn explicit_steps_keep_integer_counts_and_fine_pitch_edits_in_their_domains() {
        let count = NumericSpec::new(3.0, 48.0, 7.0, NumericScale::Linear, 0, None::<Arc<str>>)
            .unwrap()
            .with_keyboard_steps(1.0, 1.0)
            .unwrap();
        assert_eq!(count.step(7.0, 1.0, false).unwrap(), 8.0);
        assert_eq!(count.step(7.0, -1.0, true).unwrap(), 6.0);
        assert_eq!(count.step(48.0, 1.0, false).unwrap(), 48.0);
        let hz = NumericSpec::new(
            10.0,
            20000.0,
            220.0,
            NumericScale::Logarithmic,
            2,
            None::<Arc<str>>,
        )
        .unwrap()
        .with_keyboard_steps(1.0, 0.01)
        .unwrap();
        assert_eq!(hz.step(220.0, 1.0, true).unwrap(), 220.01);
        assert!(hz.with_keyboard_steps(f64::NAN, 0.01).is_err());
    }
}

mod integer_tests {
    use super::*;

    #[test]
    fn whole_domain_refuses_fractional_inputs_and_normalized_selection_is_exact() {
        let spec = NumericSpec::new(-8.0, 8.0, 0.0, NumericScale::Linear, 0, None::<String>)
            .unwrap()
            .with_integer_values()
            .unwrap();
        for value in -8..=8 {
            let value = f64::from(value);
            assert_eq!(spec.parse(&spec.format(value).unwrap()).unwrap(), value);
            assert_eq!(
                spec.from_normalized(spec.to_normalized(value).unwrap())
                    .unwrap(),
                value
            );
        }
        for input in ["0.5", "-0.5", "nan", "inf", "9"] {
            assert!(spec.parse(input).is_err(), "{input}");
        }
        assert!(spec.validate(0.5).is_err());
        assert!(spec.format(0.5).is_err());
        assert!(spec.clone().with_keyboard_steps(1.0, 0.1).is_err());
        assert_eq!(spec.from_normalized(0.51).unwrap(), 0.0);
        assert_eq!(spec.from_normalized(0.54).unwrap(), 1.0);
        assert_eq!(spec.from_normalized(-10.0).unwrap(), -8.0);
        assert_eq!(spec.from_normalized(10.0).unwrap(), 8.0);
        assert!(spec.from_normalized(f64::NAN).is_err());
        assert_eq!(spec.step(0.0, 1.0, true).unwrap(), 1.0);
        let continuous =
            NumericSpec::new(-8.0, 8.0, 0.0, NumericScale::Linear, 0, None::<String>).unwrap();
        assert_eq!(continuous.parse("0.5").unwrap(), 0.5);
        assert!(!continuous.integer_values());
    }

    #[test]
    fn whole_domain_refuses_ambiguous_large_bounds_and_retains_large_safe_endpoints() {
        for (min, max, default) in [
            (0.5, 4.0, 1.0),
            (0.0, 4.5, 1.0),
            (0.0, 4.0, 1.5),
            (0.0, 9_007_199_254_740_992.0, 0.0),
        ] {
            assert!(
                NumericSpec::new(min, max, default, NumericScale::Linear, 0, None::<String>)
                    .unwrap()
                    .with_integer_values()
                    .is_err()
            );
        }
        let spec = NumericSpec::new(
            -2_147_483_648.0,
            2_147_483_648.0,
            0.0,
            NumericScale::Linear,
            0,
            None::<String>,
        )
        .unwrap()
        .with_integer_values()
        .unwrap();
        for value in [
            -2_147_483_648.0,
            -2_147_483_647.0,
            -1.0,
            0.0,
            1.0,
            16_777_215.0,
            16_777_216.0,
            2_147_483_647.0,
            2_147_483_648.0,
        ] {
            assert_eq!(
                spec.from_normalized(spec.to_normalized(value).unwrap())
                    .unwrap(),
                value
            );
        }
    }
}

mod f32_domain_tests {
    use super::*;

    #[test]
    fn decimal_endpoints_and_codec_results_follow_the_canonical_f32_domain() {
        let spec =
            NumericSpec::new_f32(0.1, 0.7, 0.2, NumericScale::Logarithmic, 2, None::<String>)
                .unwrap();
        for (text, value) in [("0.1", 0.1_f32), ("0.7", 0.7_f32)] {
            let canonical = f64::from(value);
            assert_eq!(spec.parse(text).unwrap(), canonical);
            assert_eq!(spec.validate(text.parse().unwrap()).unwrap(), canonical);
            assert_eq!(
                spec.parse(&spec.format(canonical).unwrap()).unwrap(),
                canonical
            );
        }
        for value in [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::MAX,
            f64::from(f32::from_bits(0.1_f32.to_bits() - 1)),
            f64::from(f32::from_bits(0.7_f32.to_bits() + 1)),
        ] {
            assert!(spec.validate(value).is_err());
        }
        for text in ["0.0999", "0.7001", "nan", "inf", "-inf", "1e100"] {
            assert!(spec.parse(text).is_err(), "{text}");
        }
        let codec = spec.with_codec(
            |v| format!("{v:.1}x"),
            |s| s.strip_suffix('x')?.parse().ok(),
        );
        assert_eq!(codec.parse("0.1x").unwrap(), f64::from(0.1_f32));
        assert_eq!(codec.parse("0.7x").unwrap(), f64::from(0.7_f32));
        assert!(codec.parse("0.09x").is_err());
    }

    #[test]
    fn f64_and_integer_consumers_keep_their_original_strict_domains() {
        let spec = NumericSpec::new(
            f64::from(0.1_f32),
            f64::from(0.7_f32),
            0.2,
            NumericScale::Linear,
            2,
            None::<String>,
        )
        .unwrap();
        assert!(spec.parse("0.1").is_err());
        assert!(spec.parse("0.7").is_err());
        assert_eq!(spec.parse("0.123456789").unwrap(), 0.123456789);
        let integer = NumericSpec::new_f32(0.0, 8.0, 1.0, NumericScale::Linear, 0, None::<String>)
            .unwrap()
            .with_integer_values()
            .unwrap();
        assert!(integer.validate(1.000000001).is_err());
        assert!(integer.parse("1.000000001").is_err());
        assert_eq!(integer.parse("8").unwrap(), 8.0);
    }

    #[test]
    fn f32_amplitude_parser_returns_canonical_values_and_preserves_refusals() {
        let spec = NumericSpec::new_f32(
            0.0,
            2.0,
            1.0,
            NumericScale::LinearAmplitudeDecibels,
            1,
            None::<String>,
        )
        .unwrap();
        assert_eq!(spec.parse("-6 db").unwrap(), f64::from(0.5011872_f32));
        assert_eq!(spec.parse("-inf db").unwrap(), 0.0);
        // Existing 0.1 dB display rounding remains: 2x displays +6.0 dB.
        assert_eq!(
            spec.parse(&spec.format(2.0).unwrap()).unwrap(),
            f64::from(1.9952623_f32)
        );
        for text in ["7 db", "nan db", "inf db", "-10000 db"] {
            assert!(spec.parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn contextual_parser_receives_the_current_value_only_when_supplied() {
        let spec = NumericSpec::new(0.0, 10.0, 0.0, NumericScale::Linear, 2, None::<&str>)
            .unwrap()
            .with_contextual_codec(
                |value| value.to_string(),
                |text, current| Some(text.parse::<f64>().ok()? + current.unwrap_or(0.0)),
            );
        assert_eq!(spec.parse("1").unwrap(), 1.0);
        assert_eq!(spec.parse_with_current("1", Some(2.0)).unwrap(), 3.0);
        assert!(spec.parse_with_current("1", Some(20.0)).is_err());
    }
}
