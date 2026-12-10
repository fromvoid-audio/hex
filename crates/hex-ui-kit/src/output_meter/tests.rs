use super::*;

#[cfg(test)]
mod unit_tests {
    use super::*;

    fn contrast(first: gpui::Rgba, second: gpui::Rgba) -> f32 {
        let luminance = |c: gpui::Rgba| {
            let linear = |v: f32| {
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
        };
        let (a, b) = (luminance(first), luminance(second));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn actual_meter_label_styles_follow_theme_roles_without_pure_white_fallback() {
        for colors in [
            hex_preferences::ThemePreferences::default(),
            hex_preferences::ThemePreferences {
                background: hex_preferences::RgbColor::new(48, 48, 48),
                primary: hex_preferences::RgbColor::new(121, 121, 121),
                text: hex_preferences::RgbColor::new(255, 255, 255),
                secondary: hex_preferences::RgbColor::new(255, 255, 255),
                ..hex_preferences::ThemePreferences::default()
            },
        ] {
            assert!(theme::colors_are_legible(colors));
            let active = theme::ActiveTheme::from_preferences(colors);
            let is_default = colors == hex_preferences::ThemePreferences::default();
            for input in [
                MeterInput::Offline,
                MeterInput::Stopped,
                MeterInput::Fault,
                MeterInput::Last {
                    left: 0.5,
                    right: 1.0,
                },
                MeterInput::Last {
                    left: 2.0,
                    right: f32::NAN,
                },
            ] {
                let mut component = render(active, input);
                assert_eq!(
                    component.style().background.as_ref().unwrap().color(),
                    Some(gpui::solid_background(rgb(
                        active.color(theme::PaletteRole::Surface)
                    )))
                );
                let mut label = field(active, input, false);
                let foreground_hsla = label.text_style().as_ref().unwrap().color.unwrap();
                let foreground = foreground_hsla.to_rgb();
                let is_warning = matches!(input, MeterInput::Fault)
                    || matches!(input, MeterInput::Last { left, right } if peak(left).above() || peak(right).above() || matches!(peak(left), Peak::Invalid) || matches!(peak(right), Peak::Invalid));
                let expected = active.color(if is_warning {
                    theme::PaletteRole::Primary
                } else {
                    theme::PaletteRole::Muted
                });
                assert_eq!(foreground_hsla, gpui::Hsla::from(rgb(expected)));
                if is_default {
                    assert_ne!(expected, 0xffffff);
                    assert!(
                        contrast(foreground, rgb(active.color(theme::PaletteRole::Surface))) >= 3.0
                    );
                }
                assert_eq!(active.preferences(), colors);
            }
        }
    }
}

#[cfg(feature = "ui-test-support")]
#[path = "tests/rendered.rs"]
mod rendered;
