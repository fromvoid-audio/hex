//! Workspace chrome, meters, actions, ruler ticks, and modal backdrop styles.

use super::{
    DeviceStyleRole, PaletteRole, ThemeSource, contrast_ratio, device_style, palette::mix,
    readable_text,
};

/// Common widget palette for device panels, workspace fields and preferences.
pub fn control_style(theme: impl ThemeSource) -> hex_widgets::ControlStyle {
    device_style(theme, DeviceStyleRole::Control)
}

/// Minimum waveform body height (logical pixels) to draw separate stereo L/R
/// lanes. Below this threshold, stereo channels sum into one clearer lane.
pub const WAVEFORM_STEREO_MIN_HEIGHT: f32 = 36.0;

/// Workspace outlines stay visible above graphite surfaces without changing the
/// darker borders used by meters and controls. Custom palette roles still apply.
pub fn workspace_panel_style(theme: impl ThemeSource) -> hex_widgets::PanelStyle {
    let theme = theme.active_theme();
    hex_widgets::PanelStyle {
        surface: theme.color(PaletteRole::Surface),
        border: mix(
            theme.color(PaletteRole::Background),
            theme.color(PaletteRole::Text),
            0.15,
        ),
    }
}

pub fn workspace_gutter_fill(theme: impl ThemeSource) -> u32 {
    mix(
        theme.active_theme().color(PaletteRole::Background),
        0x000000,
        0.33,
    )
}

/// Semi-transparent scrim behind modal dialogs and overlays, adapted to the active theme.
pub fn modal_backdrop(theme: impl ThemeSource) -> gpui::Rgba {
    theme.active_theme().modal_backdrop()
}

/// Shared product colors for all sample-level meters; widgets own no palette.
pub fn meter_colors(theme: impl ThemeSource) -> hex_widgets::MeterColors {
    let theme = theme.active_theme();
    hex_widgets::MeterColors {
        signal: theme.color(PaletteRole::Secondary),
        near_peak: theme.color(PaletteRole::Primary),
        clipping: 0xe34b4b,
    }
}

/// Theme-adapted warm amber/gold headroom target colors for a meter rail.
/// Distinct from cool signal fills and red clipping, with a high-contrast
/// pop-out highlight right at the intersection point.
pub fn meter_target_colors(theme: impl ThemeSource, rail: u32) -> hex_widgets::MeterTargetColors {
    let theme = theme.active_theme();
    let warm = mix(theme.color(PaletteRole::WarmAccent), 0xf59e0b, 0.55);
    let light_rail = contrast_ratio(rail, 0x000000) > contrast_ratio(rail, 0xffffff);
    if light_rail {
        hex_widgets::MeterTargetColors {
            zone: mix(rail, 0xd97706, 0.24),
            zone_active: mix(rail, 0xd97706, 0.42),
            threshold_line: 0xb45309,
            hit: 0xd97706,
            intersection: 0x7c2d12,
        }
    } else {
        hex_widgets::MeterTargetColors {
            zone: mix(rail, warm, 0.34),
            zone_active: mix(rail, warm, 0.56),
            threshold_line: mix(rail, warm, 0.80),
            hit: mix(warm, 0xffbe3b, 0.55),
            intersection: 0xfff4c2,
        }
    }
}

/// Pair an optional project target gain (dBFS) with theme-adapted target colors.
pub fn meter_target_spec(
    theme: impl ThemeSource,
    rail: u32,
    target_db: Option<f32>,
) -> Option<hex_widgets::MeterTargetSpec> {
    let target_db = target_db.filter(|db| db.is_finite())?;
    Some(hex_widgets::MeterTargetSpec {
        target_db,
        colors: meter_target_colors(theme, rail),
    })
}

/// Three-band waveform palette (Low / Mid / High) adapted to dark or light display surfaces.
pub fn multiband_waveform_palette(
    theme: impl ThemeSource,
) -> hex_widgets::MultibandWaveformPalette {
    let theme = theme.active_theme();
    let surface = device_style(theme, DeviceStyleRole::Display).background;
    let light_surface = contrast_ratio(surface, 0x000000) > contrast_ratio(surface, 0xffffff);
    let (low, mid, high) = if light_surface {
        (0xc93a3a, 0x1a8f63, 0x2668c9)
    } else {
        (0xf0625d, 0x4cd49a, 0x61adff)
    };
    hex_widgets::MultibandWaveformPalette {
        low,
        mid,
        high,
        neutral: theme.color(PaletteRole::Muted),
        clipping: meter_colors(theme).clipping,
    }
}

/// High-contrast colors for full-source overview waveforms rendered over
/// `PaletteRole::WaveBackground` / `PaletteRole::Surface` (sampler, drum rack
/// pad previews, and browser audition). Unlike `PaletteRole::Waveform`, which
/// contrasts against `PaletteRole::ClipFill`, active ink resolves against the
/// overview surface while trimmed inactive regions remain visibly subdued.
pub fn overview_waveform_colors(theme: impl ThemeSource) -> hex_widgets::WaveformColors {
    let theme = theme.active_theme();
    let surface = theme.color(PaletteRole::Surface);
    let wave_bg = theme.color(PaletteRole::WaveBackground);
    let waveform = readable_text(surface, theme.color(PaletteRole::Text));
    hex_widgets::WaveformColors {
        waveform,
        inactive: mix(wave_bg, waveform, 0.38),
        centerline: mix(surface, waveform, 0.16),
        overrange: theme.color(PaletteRole::Error),
    }
}

/// Quiet track/Return signal wells, separate from editable gain controls.
/// The live signal stays desaturated blue through the meter's +6 dB headroom.
pub fn track_meter_style(theme: impl ThemeSource) -> hex_widgets::ControlStyle {
    let theme = theme.active_theme();
    let rail = mix(theme.color(PaletteRole::Background), 0x000000, 0.8);
    let text = theme.color(PaletteRole::Text);
    hex_widgets::ControlStyle {
        rail,
        accent: mix(text, theme.color(PaletteRole::Secondary), 0.35),
        border: mix(rail, text, 0.18),
        text: mix(rail, text, 0.45),
        ..control_style(theme)
    }
}

/// Common workspace action colors, resolved from the native widget palette.
pub fn action_style(theme: impl ThemeSource) -> hex_widgets::ActionStyle {
    let style = control_style(theme);
    hex_widgets::ActionStyle {
        background: style.raised,
        text: readable_text(style.raised, style.text),
        hover_background: style.hover,
        hover_text: Some(style.hover_text),
    }
}

/// Brighter momentary press fill with foreground resolved against that fill.
pub fn action_press_style(style: hex_widgets::ActionStyle) -> hex_widgets::ActionPressStyle {
    let background = mix(style.background, 0xffffff, 0.22);
    hex_widgets::ActionPressStyle {
        background,
        text: readable_text(background, style.text),
    }
}

/// High-contrast time-position triangles over the ruler and Arrangement.
pub fn time_position_marker_color(theme: impl ThemeSource) -> u32 {
    readable_text(theme.active_theme().color(PaletteRole::Surface), 0xffffff)
}

/// Both ends of the locked play-start pulse stay red and distinct from the ruler.
pub fn locked_time_position_marker_color(theme: impl ThemeSource, blend: f32) -> u32 {
    let [rest, peak] = theme.active_theme().tokens.locked_marker_colors;
    mix(rest, peak, blend)
}

/// Neutral four-unit bands stay visible independently of the saved palette.
pub fn time_grid_band_color(theme: impl ThemeSource, alternate: bool) -> u32 {
    let theme = theme.active_theme();
    mix(
        theme.color(PaletteRole::Background),
        theme.color(PaletteRole::Text),
        if alternate { 0.07 } else { 0.015 },
    )
}

/// Stronger bar ticks retain a quieter intermediate-beat hierarchy.
pub fn ruler_tick_color(theme: impl ThemeSource, bar_start: bool, meter_marker: bool) -> u32 {
    let theme = theme.active_theme();
    if meter_marker {
        theme.color(PaletteRole::Primary)
    } else {
        mix(
            theme.color(PaletteRole::Background),
            theme.color(PaletteRole::Text),
            if bar_start { 0.55 } else { 0.3 },
        )
    }
}

/// Near-white time-range fill shared by the arranger and clip editors, tinted
/// slightly toward the palette text so it stays within the saved theme.
pub fn time_selection_fill(theme: impl ThemeSource) -> u32 {
    mix(theme.active_theme().color(PaletteRole::Text), 0xffffff, 0.8)
}

/// Shared translucency for arranger and clip-editor time ranges. The fill
/// paints above clips, so this stays low enough for waveforms and clip names
/// to remain readable through the bright band.
pub const TIME_SELECTION_OPACITY: f32 = 0.42;

/// Move-destination ranges stay quieter than the committed selection.
pub const TIME_SELECTION_PREVIEW_OPACITY: f32 = 0.2;

/// Pale cyan distinguishes explicit track membership on the graphite workspace.
/// Keep an explicitly customized secondary color instead of imposing that hue.
pub fn track_selection_fill(theme: impl ThemeSource) -> u32 {
    let secondary = theme.active_theme().color(PaletteRole::Secondary);
    if secondary
        == hex_preferences::ThemePreferences::default()
            .secondary
            .packed()
    {
        0xa4ccd7
    } else {
        secondary
    }
}

/// Track membership paints below clips, independently of the brighter time band.
pub const TRACK_SELECTION_OPACITY: f32 = 0.16;

/// Resolved RGB color and opacity for a scope bar fill in idle or lit hover/active state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScopeBarFill {
    pub color: u32,
    pub opacity: f32,
}

impl ScopeBarFill {
    pub fn hsla(self) -> gpui::Hsla {
        gpui::Hsla::from(gpui::rgb(self.color)).alpha(self.opacity)
    }
}

/// Shared scope-bar fill for the Arrangement and clip-editor loop rails.
/// Idle preserves the primary/muted hierarchy; hover lifts brightness and
/// opacity while keeping disabled bars clearly distinct from enabled ones.
pub fn scope_bar_fill(theme: impl ThemeSource, enabled: bool, hovered: bool) -> ScopeBarFill {
    let theme = theme.active_theme();
    if enabled {
        let primary = theme.color(PaletteRole::Primary);
        if hovered {
            ScopeBarFill {
                color: mix(primary, 0xffffff, 0.28),
                opacity: 1.0,
            }
        } else {
            ScopeBarFill {
                color: primary,
                opacity: 0.94,
            }
        }
    } else {
        let muted = theme.color(PaletteRole::Muted);
        if hovered {
            ScopeBarFill {
                color: mix(muted, theme.color(PaletteRole::Text), 0.55),
                opacity: 0.88,
            }
        } else {
            ScopeBarFill {
                color: muted,
                opacity: 0.62,
            }
        }
    }
}

/// Quiet theme-adapted scrollbar thumb color over `PaletteRole::Surface`.
/// Idle stays subdued inside the workspace surface hierarchy instead of
/// snapping to a high-contrast white text fallback; active drag lifts into the
/// theme's primary accent while staying harmonized with the surface.
pub fn scrollbar_thumb_color(theme: impl ThemeSource, active: bool) -> u32 {
    let theme = theme.active_theme();
    let surface = theme.color(PaletteRole::Surface);
    if active {
        mix(surface, theme.color(PaletteRole::Primary), 0.78)
    } else {
        mix(surface, theme.color(PaletteRole::Text), 0.24)
    }
}
