//! Workspace chrome, meters, actions, ruler ticks, and modal backdrop styles.

use super::{
    DeviceStyleRole, PaletteRole, color, contrast_ratio, current_tokens, device_style,
    palette::mix, readable_text,
};

/// Common widget palette for device panels, workspace fields and preferences.
pub fn control_style() -> hex_widgets::ControlStyle {
    device_style(DeviceStyleRole::Control)
}

/// Minimum waveform body height (logical pixels) to draw separate stereo L/R
/// lanes. Below this threshold, stereo channels sum into one clearer lane.
pub const WAVEFORM_STEREO_MIN_HEIGHT: f32 = 36.0;

/// Workspace outlines stay visible above graphite surfaces without changing the
/// darker borders used by meters and controls. Custom palette roles still apply.
pub fn workspace_panel_style() -> hex_widgets::PanelStyle {
    hex_widgets::PanelStyle {
        surface: color(PaletteRole::Surface),
        border: mix(
            color(PaletteRole::Background),
            color(PaletteRole::Text),
            0.15,
        ),
    }
}

pub fn workspace_gutter_fill() -> u32 {
    mix(color(PaletteRole::Background), 0x000000, 0.33)
}

/// Semi-transparent scrim behind modal dialogs and overlays, adapted to the active theme.
pub fn modal_backdrop() -> gpui::Rgba {
    let surface = color(PaletteRole::Background);
    let light_surface = contrast_ratio(surface, 0x000000) > contrast_ratio(surface, 0xffffff);
    let alpha = if light_surface { 0x66 } else { 0x80 };
    gpui::rgba(alpha)
}

/// Shared product colors for all sample-level meters; widgets own no palette.
pub fn meter_colors() -> hex_widgets::MeterColors {
    hex_widgets::MeterColors {
        signal: color(PaletteRole::Secondary),
        near_peak: color(PaletteRole::Primary),
        clipping: 0xe34b4b,
    }
}

/// Three-band waveform palette (Low / Mid / High) adapted to dark or light display surfaces.
pub fn multiband_waveform_palette() -> hex_widgets::MultibandWaveformPalette {
    let surface = device_style(DeviceStyleRole::Display).background;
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
        neutral: color(PaletteRole::Muted),
        clipping: meter_colors().clipping,
    }
}

/// Quiet track/Return signal wells, separate from editable gain controls.
/// The live signal stays desaturated blue through the meter's +6 dB headroom.
pub fn track_meter_style() -> hex_widgets::ControlStyle {
    let rail = mix(color(PaletteRole::Background), 0x000000, 0.8);
    let text = color(PaletteRole::Text);
    hex_widgets::ControlStyle {
        rail,
        accent: mix(text, color(PaletteRole::Secondary), 0.35),
        border: mix(rail, text, 0.18),
        text: mix(rail, text, 0.45),
        ..control_style()
    }
}

/// Common workspace action colors, resolved from the native widget palette.
pub fn action_style() -> hex_widgets::ActionStyle {
    let style = control_style();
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
pub fn time_position_marker_color() -> u32 {
    readable_text(color(PaletteRole::Surface), 0xffffff)
}

/// Both ends of the locked play-start pulse stay red and distinct from the ruler.
pub fn locked_time_position_marker_color(blend: f32) -> u32 {
    let [rest, peak] = current_tokens().locked_marker_colors;
    mix(rest, peak, blend)
}

/// Neutral four-unit bands stay visible independently of the saved palette.
pub fn time_grid_band_color(alternate: bool) -> u32 {
    mix(
        color(PaletteRole::Background),
        color(PaletteRole::Text),
        if alternate { 0.07 } else { 0.015 },
    )
}

/// Stronger bar ticks retain a quieter intermediate-beat hierarchy.
pub fn ruler_tick_color(bar_start: bool, meter_marker: bool) -> u32 {
    if meter_marker {
        color(PaletteRole::Primary)
    } else {
        mix(
            color(PaletteRole::Background),
            color(PaletteRole::Text),
            if bar_start { 0.55 } else { 0.3 },
        )
    }
}

/// Near-white time-range fill shared by the arranger and clip editors, tinted
/// slightly toward the palette text so it stays within the saved theme.
pub fn time_selection_fill() -> u32 {
    mix(color(PaletteRole::Text), 0xffffff, 0.8)
}

/// Shared translucency for arranger and clip-editor time ranges. The fill
/// paints above clips, so this stays low enough for waveforms and clip names
/// to remain readable through the bright band.
pub const TIME_SELECTION_OPACITY: f32 = 0.42;

/// Move-destination ranges stay quieter than the committed selection.
pub const TIME_SELECTION_PREVIEW_OPACITY: f32 = 0.2;

/// Pale cyan distinguishes explicit track membership on the graphite workspace.
/// Keep an explicitly customized secondary color instead of imposing that hue.
pub fn track_selection_fill() -> u32 {
    let secondary = color(PaletteRole::Secondary);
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
pub const TRACK_SELECTION_OPACITY: f32 = 0.28;
