//! Calibrated UI axes; frequency normalization matches the authored curve and nodes.
use hex_widgets::ResponseGraphAxes;

pub fn upper(rate: u32) -> f32 {
    hex_ui_model::eq_panel::axes::upper(rate)
}
pub fn x(frequency: f32, rate: u32) -> f32 {
    hex_ui_model::eq_panel::axes::x(frequency, rate)
}
pub fn x_with_upper(frequency: f32, upper: f32) -> f32 {
    hex_ui_model::eq_panel::axes::x_with_upper(frequency, upper)
}

/// Format the calibrated frequency at normalized plot `x` as concise lowercase text.
pub fn format_frequency_at_x(x: f32, rate: u32) -> gpui::SharedString {
    let hz = hex_ui_model::eq_panel::group_move::frequency_from_x(x, rate);
    if hz >= 1_000.0 {
        let khz = hz / 1_000.0;
        let rounded = (khz * 10.0).round() / 10.0;
        if (rounded - rounded.round()).abs() < 0.05 {
            crate::theme::text(format!("{} khz", rounded.round() as u32))
        } else {
            crate::theme::text(format!("{rounded:.1} khz"))
        }
    } else {
        crate::theme::text(format!("{} hz", hz.round() as u32))
    }
}
pub fn frequency_axes(rate: u32) -> ResponseGraphAxes {
    let ticks = [
        (20.0, "20 hz"),
        (30.0, ""),
        (40.0, ""),
        (50.0, "50"),
        (60.0, ""),
        (80.0, ""),
        (100.0, "100"),
        (200.0, "200"),
        (300.0, ""),
        (400.0, ""),
        (500.0, "500"),
        (600.0, ""),
        (800.0, ""),
        (1000.0, "1 khz"),
        (2000.0, "2k"),
        (3000.0, ""),
        (4000.0, ""),
        (5000.0, "5k"),
        (6000.0, ""),
        (8000.0, ""),
        (10000.0, "10k"),
        (20000.0, "20 khz"),
    ];
    ResponseGraphAxes {
        horizontal: ticks
            .into_iter()
            .filter(|(f, _)| *f <= upper(rate))
            .map(|(f, label)| (x(f, rate), crate::theme::text(label)))
            .collect(),
        vertical: [
            (0.0, "-24"),
            (0.25, "-12"),
            (0.5, "0 db"),
            (0.75, "+12"),
            (1.0, "+24"),
        ]
        .map(|(y, t)| (y, crate::theme::text(t)))
        .into(),
        right: [
            (0.0, "-96"),
            (0.25, "-72"),
            (0.5, "-48"),
            (0.75, "-24"),
            (1.0, "0 dbfs"),
        ]
        .map(|(y, t)| (y, crate::theme::text(t)))
        .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn eq_log_axes_follow_rate_and_separate_gain_from_analyzer_scale() {
        for rate in [8000, 44100, 48000, 192000] {
            let axes = frequency_axes(rate);
            assert!(axes.horizontal.windows(2).all(|p| p[0].0 < p[1].0));
            assert_eq!(x(20.0, rate), 0.0);
            assert_eq!(x(upper(rate), rate), 1.0);
            let middle = (20.0 * upper(rate)).sqrt();
            assert!((x(middle, rate) - 0.5).abs() < 0.000001);
            assert_eq!(axes.vertical[2].1.as_ref(), "0 db");
            assert_eq!(axes.right[2].1.as_ref(), "-48");
        }
    }

    #[test]
    fn eq_log_axes_guard_extreme_rates_and_bounds() {
        for rate in [0, 40, 41] {
            let axes = frequency_axes(rate);
            assert!(
                axes.horizontal
                    .iter()
                    .all(|(pos, _)| pos.is_finite() && (0.0..=1.0).contains(pos))
            );
            assert!(axes.horizontal.windows(2).all(|p| p[0].0 < p[1].0));
        }
        for bad_upper in [f32::NAN, -10.0, 0.0, 20.0, f32::INFINITY] {
            let pos = x_with_upper(1_000.0, bad_upper);
            assert!(pos.is_finite() && (0.0..=1.0).contains(&pos));
        }
    }

    #[test]
    fn format_frequency_at_x_uses_compact_lowercase_units() {
        assert_eq!(format_frequency_at_x(0.0, 48_000).as_ref(), "20 hz");
        assert_eq!(
            format_frequency_at_x(x(100.0, 48_000), 48_000).as_ref(),
            "100 hz"
        );
        assert_eq!(
            format_frequency_at_x(x(1_000.0, 48_000), 48_000).as_ref(),
            "1 khz"
        );
        assert_eq!(
            format_frequency_at_x(x(2_400.0, 48_000), 48_000).as_ref(),
            "2.4 khz"
        );
        assert_eq!(format_frequency_at_x(1.0, 48_000).as_ref(), "20 khz");
    }
}
