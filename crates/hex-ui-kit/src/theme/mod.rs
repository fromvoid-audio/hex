//! Product-wide display text, typography, and GPUI `Global` theme state.
//!
//! App-owned labels, status, units, tooltips and accessibility text pass through [`text`]. Do not
//! case-fold paths, identifiers, file contents or saved user names. Root views inherit bundled
//! Ioskeley Mono; [`load_fonts`] must register and verify it before UI startup, with no silent
//! system-font fallback. OS dialogs/menu chrome retain OS fonts. Transparent titlebar rows reserve
//! [`TITLEBAR_LEADING_INSET`] independently of compact panel padding so app controls do not paint
//! under native window chrome.
//!
//! [`ActiveTheme`] is registered as a GPUI [`gpui::Global`] on the application context so views
//! can observe and query theme snapshots per-`App` without cross-app leakage.

mod chrome;
mod device;
mod elements;
mod palette;
#[cfg(test)]
mod tests;

pub use chrome::{
    TIME_SELECTION_OPACITY, TIME_SELECTION_PREVIEW_OPACITY, TRACK_SELECTION_OPACITY,
    WAVEFORM_STEREO_MIN_HEIGHT, action_press_style, action_style, control_style,
    locked_time_position_marker_color, meter_colors, modal_backdrop, multiband_waveform_palette,
    ruler_tick_color, time_grid_band_color, time_position_marker_color, time_selection_fill,
    track_meter_style, track_selection_fill, workspace_gutter_fill, workspace_panel_style,
};
pub use device::{
    DeviceActionRole, DeviceStyleRole, device_analyzer_style, device_enable_colors,
    device_frame_style, device_header_action_style, device_identity_style, device_segment_style,
    device_style, oscillator_identity_color,
};
pub use elements::{
    CLIP_FADE_SHADE, CLIP_FADE_STROKE, ClipHeaderRamp, ClipWaveformBackground, ElementColors,
    FadeHandleState, FadeHandleStyle, SECTION_FOCUS_BACKGROUND_TINT_OPACITY, SECTION_FOCUS_HATCH,
    SECTION_MARKER_ONLY_OUTLINE_DEVICE_PX, SectionFocusHatch, arrangement_clip_activity_body_fill,
    arrangement_clip_body_fill, clip_activity_fill, clip_activity_outline, clip_detail_opacity,
    clip_fill, clip_waveform_ink, element_colors, fade_handle_style, section_colors,
    section_focus_background_tint, section_focus_ink, section_marker_only_colors,
    waveform_ink_for_fill,
};
pub use palette::{PaletteRole, colors_are_legible, contrast_ratio, readable_text};

use gpui::{App, Global, SharedString};
use palette::{ThemeTokens, mix};
use std::borrow::Cow;
use std::cell::Cell;

/// GPUI [`Global`] holding the active derived theme tokens for an [`App`] instance.
///
/// Views can install and update it via [`apply_preferences_in`], read it via
/// [`ActiveTheme::get`] / [`color_in`] / [`preferences_in`], and react to live
/// theme switches via `cx.observe_global::<ActiveTheme>(...)`.
#[derive(Clone, Copy)]
pub struct ActiveTheme {
    tokens: ThemeTokens,
}

impl Global for ActiveTheme {}

impl Default for ActiveTheme {
    fn default() -> Self {
        Self::from_preferences(hex_preferences::ThemePreferences::default())
    }
}

impl ActiveTheme {
    pub fn from_preferences(colors: hex_preferences::ThemePreferences) -> Self {
        Self {
            tokens: ThemeTokens::from_preferences(colors),
        }
    }

    /// Ensure an [`ActiveTheme`] global exists on `cx` and return a copy of it.
    pub fn get(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }

    pub fn preferences(self) -> hex_preferences::ThemePreferences {
        self.tokens.colors
    }

    pub fn color(self, role: PaletteRole) -> u32 {
        self.tokens.color(role)
    }

    pub fn modal_backdrop(self) -> gpui::Rgba {
        let surface = self.color(PaletteRole::Background);
        let light_surface = contrast_ratio(surface, 0x000000) > contrast_ratio(surface, 0xffffff);
        let alpha = if light_surface { 0x66 } else { 0x80 };
        gpui::rgba(alpha)
    }
}

thread_local! {
    /// Legacy zero-argument UI-thread mirror kept synchronized with [`ActiveTheme`]
    /// for existing `hex-ui` helpers that do not yet take `&App`.
    static LEGACY_THEME_MIRROR: Cell<ThemeTokens> = Cell::new(ThemeTokens::from_preferences(
        hex_preferences::ThemePreferences::default(),
    ));
}

fn current_tokens() -> ThemeTokens {
    LEGACY_THEME_MIRROR.with(Cell::get)
}

/// Update the GPUI [`ActiveTheme`] global on `cx` and keep the zero-argument mirror in sync.
pub fn apply_preferences_in(cx: &mut App, colors: hex_preferences::ThemePreferences) {
    let active = ActiveTheme::from_preferences(colors);
    LEGACY_THEME_MIRROR.with(|mirror| mirror.set(active.tokens));
    cx.set_global(active);
}

/// Read the active [`hex_preferences::ThemePreferences`] from GPUI [`ActiveTheme`] global state.
pub fn preferences_in(cx: &App) -> hex_preferences::ThemePreferences {
    ActiveTheme::get(cx).preferences()
}

/// Read one [`PaletteRole`] color from GPUI [`ActiveTheme`] global state.
pub fn color_in(cx: &App, role: PaletteRole) -> u32 {
    ActiveTheme::get(cx).color(role)
}

pub fn color(role: PaletteRole) -> u32 {
    current_tokens().color(role)
}

/// Test-only injection of the clip-outline role. The returned guard restores
/// the derived tokens of the active preferences when dropped.
#[cfg(any(test, feature = "ui-test-support"))]
#[allow(dead_code)]
#[must_use]
pub fn inject_test_clip_outline(outline: u32) -> TestClipOutline {
    LEGACY_THEME_MIRROR.with(|mirror| {
        let mut tokens = mirror.get();
        tokens.clip_outline = outline;
        mirror.set(tokens);
    });
    TestClipOutline
}

#[cfg(any(test, feature = "ui-test-support"))]
#[allow(dead_code)]
pub struct TestClipOutline;

#[cfg(any(test, feature = "ui-test-support"))]
impl Drop for TestClipOutline {
    fn drop(&mut self) {
        apply_preferences(preferences());
    }
}

pub fn preferences() -> hex_preferences::ThemePreferences {
    current_tokens().colors
}

pub fn apply_preferences(colors: hex_preferences::ThemePreferences) {
    LEGACY_THEME_MIRROR.with(|mirror| mirror.set(ThemeTokens::from_preferences(colors)));
}

// Transparent macOS titlebars overlay native window controls on the first row.
// Keep this chrome reservation separate from compact panel padding.
pub const TITLEBAR_LEADING_INSET: f32 = if cfg!(target_os = "macos") { 80.0 } else { 8.0 };

/// Trailing inset reserved on the first top row for Windows caption controls
/// (minimize, maximize/restore, close), keeping app controls clear of them.
pub const TITLEBAR_TRAILING_INSET: f32 = if cfg!(target_os = "windows") {
    98.0
} else {
    8.0
};

pub const FONT_FAMILY: &str = "Ioskeley Mono";
const REGULAR: &[u8] =
    include_bytes!("../../../../assets/fonts/ioskeley-mono/ioskeley-mono-regular.ttf");
const MEDIUM: &[u8] =
    include_bytes!("../../../../assets/fonts/ioskeley-mono/ioskeley-mono-medium.ttf");
const BOLD: &[u8] = include_bytes!("../../../../assets/fonts/ioskeley-mono/ioskeley-mono-bold.ttf");
const ITALIC: &[u8] =
    include_bytes!("../../../../assets/fonts/ioskeley-mono/ioskeley-mono-italic.ttf");

pub fn load_fonts(cx: &App) -> Result<(), String> {
    cx.text_system()
        .add_fonts(vec![
            Cow::Borrowed(REGULAR),
            Cow::Borrowed(MEDIUM),
            Cow::Borrowed(BOLD),
            Cow::Borrowed(ITALIC),
        ])
        .map_err(|error| format!("could not load bundled ioskeley mono: {error}"))?;
    if !cx
        .text_system()
        .all_font_names()
        .iter()
        .any(|name| name == FONT_FAMILY)
    {
        return Err("bundled ioskeley mono was not registered".into());
    }
    Ok(())
}

/// Display normalization only. Lowercases app text but keeps spans marked with
/// `hex_session::service::text::verbatim` (paths, saved names) exactly as written,
/// then removes the marks. Pass bare paths, project IDs or saved names unmarked
/// only through `verbatim`, never as plain text.
pub fn text(value: impl AsRef<str>) -> SharedString {
    hex_text::lowercase_plain(value.as_ref()).into()
}
