//! Product-owned device roles. Widgets receive resolved colors, never identities.
use super::{PaletteRole, ThemeSource, readable_text};
use hex_widgets::{ActionStyle, ControlStyle, DeviceFrameStyle};

/// Visual purpose, independent of device type, layout and parameter identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceStyleRole {
    Control,
    ControlGroup,
    GraphicDial,
    Layout,
    Display,
    Readout,
    GraphValue,
    ErrorDisplay,
}

/// Resolve the active product palette for production panels and widget galleries.
/// Updating these tokens does not replace retained controls or interaction state.
pub fn device_style(theme: impl ThemeSource, role: DeviceStyleRole) -> ControlStyle {
    let theme = theme.active_theme();
    let surface = theme.color(PaletteRole::Surface);
    let display = theme.color(PaletteRole::Raised);
    let text = theme.color(PaletteRole::Text);
    let mut style = ControlStyle {
        background: theme.color(PaletteRole::Background),
        surface,
        raised: display,
        rail: theme.color(PaletteRole::Border),
        border: theme.color(PaletteRole::Border),
        text: readable_text(surface, text),
        muted: theme.color(PaletteRole::Muted),
        accent: theme.color(PaletteRole::Secondary),
        accent_text: readable_text(theme.color(PaletteRole::Secondary), text),
        numeric_fill: theme.color(PaletteRole::Border),
        hover_text: readable_text(theme.color(PaletteRole::Hover), text),
        focus_marker: text,
        dial_rail: theme.color(PaletteRole::Border),
        hover: theme.color(PaletteRole::Hover),
        selection: theme.color(PaletteRole::Secondary),
        invalid: theme.color(PaletteRole::Error),
        font_size: 9.0,
        text_case: hex_widgets::TextCase::Lowercase,
    };
    match role {
        DeviceStyleRole::Control => {}
        DeviceStyleRole::ControlGroup => {
            // Separate a row of related controls from the recessed side rails.
            style.rail = super::mix(surface, style.text, 0.08);
            style.text = readable_text(style.rail, text);
        }
        DeviceStyleRole::GraphicDial => {
            style.background = display;
            style.text = readable_text(display, text);
            style.accent = theme.color(PaletteRole::WarmAccent);
            style.accent_text = readable_text(style.accent, text);
            style.dial_rail = super::mix(display, text, 0.18);
            style.font_size = 11.0;
        }
        DeviceStyleRole::Layout => {
            // An idle header is the same surround as the body. Recessed displays
            // and grouped rails remain distinct without an identity-specific skin.
            style.background = display;
            style.raised = surface;
            style.rail = theme.color(PaletteRole::Background);
            style.border = surface;
        }
        DeviceStyleRole::Display
        | DeviceStyleRole::Readout
        | DeviceStyleRole::GraphValue
        | DeviceStyleRole::ErrorDisplay => {
            style.background = display;
            style.rail = theme.color(PaletteRole::Border);
            style.text = readable_text(display, text);
            if role == DeviceStyleRole::GraphValue {
                // In-plot controls leave the accent to the moving signal.
                style.border = display;
            } else if role == DeviceStyleRole::Readout {
                style.text = readable_text(display, style.accent);
            } else if role == DeviceStyleRole::ErrorDisplay {
                style.text = readable_text(display, theme.color(PaletteRole::Error));
            }
        }
    }
    style.numeric_fill = [0.35, 0.30, 0.25, 0.20, 0.15, 0.10, 0.0]
        .into_iter()
        .map(|opacity| super::mix(style.rail, style.accent, opacity))
        .find(|fill| super::contrast_ratio(*fill, style.text) >= 4.5)
        .unwrap_or(style.rail);
    // Text selection sits behind field text on `raised`; keep that text readable.
    style.selection = [0.4, 0.3, 0.2, 0.1]
        .into_iter()
        .map(|opacity| super::mix(style.raised, style.accent, opacity))
        .find(|fill| super::contrast_ratio(*fill, style.text) >= 4.5)
        .unwrap_or(style.raised);
    style
}

/// A curve and its labels share one editable identity. Keep its hue when
/// possible and move toward the text color on low-contrast surfaces.
pub fn device_curve_style(
    theme: impl ThemeSource,
    identity: hex_project::ElementColor,
) -> ControlStyle {
    let theme = theme.active_theme();
    let mut style = device_style(theme, DeviceStyleRole::Display);
    let rail = theme.color(PaletteRole::Background);
    let text = readable_text(rail, theme.color(PaletteRole::Text));
    let accent = super::element_colors(theme, identity).accent;
    style.accent = [0., 0.25, 0.5, 0.75]
        .into_iter()
        .map(|amount| super::mix(accent, text, amount))
        .find(|ink| {
            super::contrast_ratio(rail, *ink) >= 4.5
                && super::contrast_ratio(style.background, *ink) >= 3.
        })
        .unwrap_or(text);
    style.accent_text = readable_text(style.accent, text);
    style
}

/// One border-only selection policy for every instrument, effect and return shell.
/// The header and body keep their neutral surfaces and readable foregrounds.
pub fn device_frame_style(theme: impl ThemeSource, selected: bool) -> DeviceFrameStyle {
    let theme = theme.active_theme();
    let mut style = device_style(theme, DeviceStyleRole::Layout);
    style.border = theme.color(PaletteRole::Border);
    let primary = theme.color(PaletteRole::Primary);
    style
        .with_device_selection(selected)
        .with_modulator_accent(primary, readable_text(primary, style.text))
}

/// Stable musical identities a/b/c/d, shared by badges and routing diagrams.
/// These are identity cues, not neutral surfaces or editable palette roles.
/// Foregrounds are resolved against them rather than assuming dark text.
pub fn oscillator_identity_color(index: usize) -> Option<u32> {
    [0xe2cf25, 0x22bcb5, 0x6374e8, 0xf18428].get(index).copied()
}

#[cfg(test)]
mod tests {
    use super::super::ActiveTheme;
    use super::*;

    #[test]
    fn device_roles_follow_contrasting_palettes_and_keep_readable_foregrounds() {
        let palettes = [
            hex_preferences::ThemePreferences::default(),
            hex_preferences::ThemePreferences {
                background: hex_preferences::RgbColor::new(225, 229, 238),
                text: hex_preferences::RgbColor::new(24, 27, 34),
                primary: hex_preferences::RgbColor::new(145, 25, 45),
                secondary: hex_preferences::RgbColor::new(16, 70, 145),
                ..hex_preferences::ThemePreferences::default()
            },
        ];
        let mut layouts = Vec::new();
        for palette in palettes {
            let theme = ActiveTheme::from_preferences(palette);
            let layout = device_style(theme, DeviceStyleRole::Layout);
            let group = device_style(theme, DeviceStyleRole::ControlGroup);
            assert_ne!(group.rail, layout.rail);
            assert_ne!(group.rail, layout.surface);
            assert!(super::super::contrast_ratio(group.rail, group.text) >= 4.5);
            assert!(super::super::contrast_ratio(group.rail, group.muted) >= 4.5);
            let dial = device_style(theme, DeviceStyleRole::GraphicDial);
            assert_eq!(dial.background, layout.background);
            assert_eq!(dial.accent, theme.color(PaletteRole::WarmAccent));
            assert!(super::super::contrast_ratio(dial.background, dial.text) >= 4.5);
            let display = device_style(theme, DeviceStyleRole::Display);
            let graph = device_style(theme, DeviceStyleRole::GraphValue);
            assert_eq!(graph.border, display.background);
            assert_eq!(graph.text, display.text);
            let readout = device_style(theme, DeviceStyleRole::Readout);
            let error = device_style(theme, DeviceStyleRole::ErrorDisplay);
            assert!(super::super::contrast_ratio(error.background, error.text) >= 4.5);
            let control = device_style(theme, DeviceStyleRole::Control);
            assert_eq!(layout.surface, theme.color(PaletteRole::Surface));
            assert_eq!(layout.raised, layout.surface);
            assert_eq!(display.background, layout.background);
            assert_ne!(layout.surface, layout.rail);
            assert_ne!(layout.rail, layout.background);
            assert!(super::super::contrast_ratio(layout.surface, layout.text) >= 4.5);
            assert!(super::super::contrast_ratio(display.background, display.text) >= 4.5);
            assert!(super::super::contrast_ratio(readout.background, readout.text) >= 4.5);
            assert_ne!(control.text, control.muted);
            assert_eq!(control.hover, theme.color(PaletteRole::Hover));
            assert_eq!(control.focus_marker, palette.text.packed());
            assert_eq!(control.accent, palette.secondary.packed());
            assert_eq!(control.invalid, theme.color(PaletteRole::Error));
            assert_ne!(control.selection, control.raised);
            assert!(super::super::contrast_ratio(control.selection, control.text) >= 4.5);
            assert_eq!(oscillator_identity_color(0), Some(0xe2cf25));
            assert_eq!(oscillator_identity_color(3), Some(0xf18428));
            assert_eq!(oscillator_identity_color(4), None);
            layouts.push(layout);
        }
        assert_ne!(layouts[0], layouts[1]);
    }
}

/// Semantic action intent; device identity never selects header metrics/colors.
#[derive(Clone, Copy)]
pub enum DeviceActionRole {
    Normal,
    Destructive,
    Enabled,
    Bypassed,
}

pub fn device_header_action_style(
    theme: impl ThemeSource,
    _selected: bool,
    role: DeviceActionRole,
) -> ActionStyle {
    // Power is a canonical device state, independent of the selected header.
    // Keep the accent on hover too, so focus/hover cannot suggest a bypass edit.
    let theme = theme.active_theme();
    let layout = device_style(theme, DeviceStyleRole::Layout);
    let background = match role {
        DeviceActionRole::Enabled => theme.color(PaletteRole::Primary),
        DeviceActionRole::Bypassed => theme.color(PaletteRole::Border),
        _ => layout.surface,
    };
    let preferred = theme.color(match role {
        DeviceActionRole::Normal | DeviceActionRole::Enabled => PaletteRole::Text,
        DeviceActionRole::Bypassed => PaletteRole::Muted,
        DeviceActionRole::Destructive => PaletteRole::Primary,
    });
    let hover_background = if matches!(role, DeviceActionRole::Enabled) {
        super::mix(background, theme.color(PaletteRole::Text), 0.12)
    } else {
        theme.color(PaletteRole::Hover)
    };
    ActionStyle {
        background,
        text: readable_text(background, preferred),
        hover_background,
        hover_text: Some(readable_text(hover_background, preferred)),
    }
}

/// Existing enabled-red/bypassed-gray palette tokens for the boolean header
/// indicator. Selection and transient input never replace the acknowledged color.
pub fn device_enable_colors(theme: impl ThemeSource) -> (u32, u32) {
    let theme = theme.active_theme();
    (
        device_header_action_style(theme, false, DeviceActionRole::Enabled).background,
        device_header_action_style(theme, false, DeviceActionRole::Bypassed).background,
    )
}

pub fn device_segment_style(theme: impl ThemeSource, selected: bool) -> ActionStyle {
    let theme = theme.active_theme();
    let background = theme.color(if selected {
        PaletteRole::Secondary
    } else {
        PaletteRole::Raised
    });
    let hover_background = if selected {
        background
    } else {
        theme.color(PaletteRole::Hover)
    };
    ActionStyle {
        background,
        text: readable_text(background, theme.color(PaletteRole::Text)),
        hover_background,
        hover_text: Some(readable_text(
            hover_background,
            theme.color(PaletteRole::Text),
        )),
    }
}

pub fn device_identity_style(
    theme: impl ThemeSource,
    index: usize,
    enabled: bool,
    selected: bool,
) -> ControlStyle {
    let theme = theme.active_theme();
    let mut style = device_style(theme, DeviceStyleRole::Control);
    style.surface = if enabled {
        oscillator_identity_color(index).unwrap_or(style.accent)
    } else {
        device_style(theme, DeviceStyleRole::Layout).background
    };
    style.text = if enabled {
        readable_text(style.surface, style.text)
    } else {
        style.muted
    };
    style.border = if selected {
        theme.color(PaletteRole::Text)
    } else {
        theme.color(PaletteRole::Border)
    };
    style
}

#[cfg(test)]
mod action_tests {
    use super::super::ActiveTheme;
    use super::*;

    #[test]
    fn header_and_segment_actions_remain_readable_on_selected_and_hover_surfaces() {
        for palette in [
            hex_preferences::ThemePreferences::default(),
            hex_preferences::ThemePreferences {
                background: hex_preferences::RgbColor::new(225, 229, 238),
                text: hex_preferences::RgbColor::new(24, 27, 34),
                primary: hex_preferences::RgbColor::new(145, 25, 45),
                secondary: hex_preferences::RgbColor::new(16, 70, 145),
                ..hex_preferences::ThemePreferences::default()
            },
        ] {
            let theme = ActiveTheme::from_preferences(palette);
            let controls = device_style(theme, DeviceStyleRole::Control);
            assert!(super::super::contrast_ratio(controls.accent, controls.accent_text) >= 4.5);
            assert!(super::super::contrast_ratio(controls.hover, controls.hover_text) >= 4.5);
            // Filled numeric rails paint accent at 35% over the rail; text must
            // remain readable both above the fill and above the empty rail.
            let filled = controls.numeric_fill;
            assert!(super::super::contrast_ratio(controls.rail, controls.text) >= 4.5);
            assert!(super::super::contrast_ratio(filled, controls.text) >= 4.5);
            let workspace = super::super::action_style(theme);
            assert!(super::super::contrast_ratio(workspace.background, workspace.text) >= 4.5);
            assert!(
                super::super::contrast_ratio(
                    workspace.hover_background,
                    workspace.hover_text.unwrap_or(workspace.text)
                ) >= 4.5
            );
            for selected in [false, true] {
                for role in [
                    DeviceActionRole::Normal,
                    DeviceActionRole::Destructive,
                    DeviceActionRole::Enabled,
                    DeviceActionRole::Bypassed,
                ] {
                    let style = device_header_action_style(theme, selected, role);
                    assert_eq!(style, device_header_action_style(theme, !selected, role));
                    assert!(super::super::contrast_ratio(style.background, style.text) >= 4.5);
                    assert!(
                        super::super::contrast_ratio(
                            style.hover_background,
                            style.hover_text.unwrap_or(style.text)
                        ) >= 4.5
                    );
                }
                let segment = device_segment_style(theme, selected);
                if selected {
                    assert_eq!(segment.hover_background, segment.background);
                }
                assert!(super::super::contrast_ratio(segment.background, segment.text) >= 4.5);
                assert!(
                    super::super::contrast_ratio(
                        segment.hover_background,
                        segment.hover_text.unwrap_or(segment.text)
                    ) >= 4.5
                );
            }
        }
    }
}

/// Input remains subdued; output uses readable foreground behind the EQ curve.
pub fn device_analyzer_style(theme: impl ThemeSource) -> hex_widgets::ResponseGraphAnalyzerStyle {
    let theme = theme.active_theme();
    hex_widgets::ResponseGraphAnalyzerStyle {
        input: theme.color(PaletteRole::Muted),
        output: readable_text(
            theme.color(PaletteRole::Raised),
            theme.color(PaletteRole::Text),
        ),
    }
}
