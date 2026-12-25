//! Workspace chrome, meters, actions, ruler ticks, and modal backdrop styles.

use super::{
    DeviceStyleRole, PaletteRole, ThemeSource, contrast_ratio, device_style, palette::mix,
    readable_text,
};
use hex_ui_model::musical_time::{GridEmphasis, GridLevel};

/// Common widget palette for device panels, workspace fields and preferences.
pub fn control_style(theme: impl ThemeSource) -> hex_widgets::ControlStyle {
    device_style(theme, DeviceStyleRole::Control)
}

/// Minimum waveform body height (logical pixels) to draw separate stereo L/R
/// lanes. Below this threshold, stereo channels sum into one clearer lane.
pub const WAVEFORM_STEREO_MIN_HEIGHT: f32 = 36.0;

/// Workspace panels use the surface fill up to their rounded edges.
pub fn workspace_panel_style(theme: impl ThemeSource) -> hex_widgets::PanelStyle {
    let theme = theme.active_theme();
    hex_widgets::PanelStyle {
        surface: theme.color(PaletteRole::Surface),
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

/// Neutral bar stripes stay visible independently of the saved palette, and
/// quieter than the bar lines drawn on their edges.
pub fn time_grid_band_color(theme: impl ThemeSource, alternate: bool) -> u32 {
    let theme = theme.active_theme();
    mix(
        theme.color(PaletteRole::Background),
        theme.color(PaletteRole::Text),
        if alternate { 0.06 } else { 0.015 },
    )
}

/// Fade from 0 for crowded landmarks to 1 for widely spaced ones. Neighboring
/// musical ranks are 2 to 4 times apart, so they separate at every zoom.
fn grid_spacing_fade(emphasis: GridEmphasis) -> f32 {
    const CROWDED_PX: f32 = 16.0;
    const OPEN_PX: f32 = 160.0;
    ((emphasis.spacing_px as f32 - CROWDED_PX) / (OPEN_PX - CROWDED_PX)).clamp(0.0, 1.0)
}

/// Relative weight of one grid line, from 0 to 1. Every doubling of the pixel
/// spacing adds the same step, so weights change gradually with zoom. The
/// range of each level rises from the one below, so neighboring levels stay
/// distinct both when crowded and when zoomed in far.
fn grid_line_strength(emphasis: GridEmphasis) -> f32 {
    const NARROW_PX: f32 = 24.0;
    const NARROW_STRENGTH: f32 = 0.17;
    const STEP_PER_DOUBLING: f32 = 0.22;
    let (faintest, strongest) = match emphasis.level {
        GridLevel::FineDivision => (0.12, 0.19),
        GridLevel::EighthBeat => (0.14, 0.26),
        GridLevel::QuarterBeat => (0.17, 0.35),
        GridLevel::HalfBeat => (0.20, 0.46),
        GridLevel::Beat => (0.24, 0.60),
        GridLevel::Bar => (0.29, 0.82),
        GridLevel::BarGroup => (0.35, 1.0),
    };
    let doublings = (emphasis.spacing_px.max(1) as f32 / NARROW_PX).log2();
    (NARROW_STRENGTH + STEP_PER_DOUBLING * doublings).clamp(faintest, strongest)
}

/// Grid line ink, darker than the timeline: black down to a soft shade on light
/// backgrounds. A nearly black background leaves no room below it, so its lines
/// are dark gray instead.
fn grid_line_ink(theme: super::ActiveTheme, strength: f32) -> gpui::Hsla {
    /// Background brightness (0 to 255) below which black lines disappear.
    const NEARLY_BLACK: f32 = 24.0;
    /// Brightness the strongest line removes from a dark background.
    const DARK_DROP: f32 = 45.0;
    /// Strongest black opacity on bright backgrounds.
    const LIGHT_OPACITY: f32 = 0.24;
    let background = theme.color(PaletteRole::Background);
    let channel = |shift: u32| ((background >> shift) & 0xff) as f32;
    let brightness = 0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0);
    let (ink, opacity) = if brightness < NEARLY_BLACK {
        (theme.color(PaletteRole::Text), 0.21 * strength)
    } else {
        let strongest = (DARK_DROP / brightness).clamp(LIGHT_OPACITY, 1.0);
        (0x000000, strongest * strength)
    };
    gpui::Hsla::from(gpui::rgb(ink)).opacity(opacity)
}

/// Translucent ink and width of one vertical timeline grid line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridLineStyle {
    pub color: gpui::Hsla,
    /// Logical width covering whole device pixels at the requested scale.
    pub width: f32,
}

/// Bar groups paint thickest and darkest, then bars and beats. Divisions of a
/// beat are hairlines that get fainter with every halving. Time signature
/// markers keep their own accent at full width.
pub fn grid_line_style(
    theme: impl ThemeSource,
    emphasis: GridEmphasis,
    meter_marker: bool,
    scale: f32,
) -> GridLineStyle {
    let theme = theme.active_theme();
    let strength = grid_line_strength(emphasis);
    let scale = if scale.is_finite() {
        scale.max(1.0)
    } else {
        1.0
    };
    // Whole device pixels keep lines crisp, so only levels from beats up have
    // room for extra width. Crowded ones give it up.
    let widest = match emphasis.level {
        _ if meter_marker => 3,
        GridLevel::BarGroup => 4,
        GridLevel::Bar => 3,
        GridLevel::Beat => 2,
        _ => 1,
    };
    let affordable = match strength {
        _ if meter_marker => 3,
        0.9.. => 4,
        0.6.. => 3,
        0.28.. => 2,
        _ => 1,
    };
    let retina_px: u8 = widest.min(affordable);
    let device_px = if scale >= 2.0 {
        retina_px
    } else {
        retina_px.div_ceil(2)
    };
    GridLineStyle {
        color: if meter_marker {
            gpui::Hsla::from(gpui::rgb(theme.color(PaletteRole::Primary))).opacity(0.55)
        } else {
            grid_line_ink(theme, strength)
        },
        width: f32::from(device_px) / scale,
    }
}

/// Dark ink of the same line drawn over clip contents, in light themes too.
pub fn clip_grid_line_color(theme: impl ThemeSource) -> u32 {
    let theme = theme.active_theme();
    let [grid, text] = [PaletteRole::Grid, PaletteRole::Text].map(|role| theme.color(role));
    if contrast_ratio(grid, 0x000000) <= contrast_ratio(text, 0x000000) {
        grid
    } else {
        text
    }
}

/// Opacity of the same line drawn over clip contents. The ceiling keeps
/// waveforms, notes and names readable.
pub fn clip_grid_line_opacity(emphasis: GridEmphasis, meter_marker: bool) -> f32 {
    let strength = if meter_marker {
        1.0
    } else {
        grid_line_strength(emphasis)
    };
    0.08 + 0.34 * strength
}

/// Colors and text size of one ruler tick with its label.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RulerTickStyle {
    pub tick: u32,
    pub label: u32,
    pub font_size: f32,
}

/// Uniform tick for rulers without bars and beats, such as elapsed time.
pub fn plain_ruler_tick_style(theme: impl ThemeSource) -> RulerTickStyle {
    let theme = theme.active_theme();
    RulerTickStyle {
        tick: mix(
            theme.color(PaletteRole::Background),
            theme.color(PaletteRole::Text),
            0.3,
        ),
        label: theme.color(PaletteRole::Muted),
        font_size: 10.0,
    }
}

/// Large bright bar numbers, smaller dimmer beats and smallest off-beats.
/// Bar numbers dim when crowded, leaving bar groups prominent.
pub fn ruler_tick_style(
    theme: impl ThemeSource,
    emphasis: GridEmphasis,
    meter_marker: bool,
    accent_tick: bool,
) -> RulerTickStyle {
    let theme = theme.active_theme();
    let ink = |amount| {
        mix(
            theme.color(PaletteRole::Background),
            theme.color(PaletteRole::Text),
            amount,
        )
    };
    let (tick, label, font_size) = if meter_marker {
        (0.75, 1.0, 11.0)
    } else {
        match emphasis.level {
            GridLevel::FineDivision
            | GridLevel::EighthBeat
            | GridLevel::QuarterBeat
            | GridLevel::HalfBeat => (0.2, 0.5, 8.0),
            GridLevel::Beat => (0.32, 0.6, 9.0),
            GridLevel::Bar | GridLevel::BarGroup => {
                let fade = grid_spacing_fade(emphasis);
                (0.45 + 0.3 * fade, 0.7 + 0.3 * fade, 11.0)
            }
        }
    };
    RulerTickStyle {
        tick: if meter_marker || accent_tick {
            theme.color(PaletteRole::Primary)
        } else {
            ink(tick)
        },
        label: ink(label),
        font_size,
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
pub const TRACK_SELECTION_OPACITY: f32 = 0.10;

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
