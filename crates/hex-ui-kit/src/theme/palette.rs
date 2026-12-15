//! Palette roles, derived [`ThemeTokens`], and WCAG color/contrast math.

use super::elements::{
    ClipWaveformInks, ElementColors, arrangement_clip_activity_body_fill, element_hue,
    muted_clip_fill, resolve_element_colors, resolve_inactive_surface_tokens,
    resolve_section_focus_borders, waveform_ink_for_background,
};

/// Editable palette roles used throughout the native UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteRole {
    Background,
    Surface,
    Raised,
    Clip,
    ClipFill,
    ClipText,
    /// High-contrast foreground ink for text/icons placed directly on a [`Self::Secondary`] fill.
    /// Do not use on dark `Background`/`Surface`/`Raised` chrome; use [`Self::Muted`] or [`Self::Text`].
    OnSecondary,
    Hover,
    Border,
    /// Unselected clip boundary/outline stroke.
    ClipOutline,
    Grid,
    Text,
    Muted,
    Primary,
    /// Recording is red independently of the editable interaction highlight.
    Recording,
    /// Validation and hard-fault alerts must remain recognizable when the highlight is changed.
    Error,
    /// Non-fatal cautions (unsaved state, missing files, elevated load, deadline misses) that
    /// stay distinct from selection highlights and hard errors across custom themes.
    Warning,
    /// Healthy or confirmed status (e.g. within-budget telemetry) independent of custom highlights.
    Success,
    PrimaryDark,
    Waveform,
    WaveBackground,
    Secondary,
    /// Warm ornamental feedback on native displays, drawn from the orange identity.
    WarmAccent,
}

#[derive(Clone, Copy)]
pub(super) struct ThemeTokens {
    pub(super) colors: hex_preferences::ThemePreferences,
    pub(super) elements: [ElementColors; 10],
    pub(super) muted_clip_fills: [u32; 10],
    pub(super) inactive_clip_fills: [[u32; 2]; 10],
    pub(super) inactive_clip_outline: u32,
    pub(super) inactive_active_outline: u32,
    pub(super) clip_waveform_inks: [ClipWaveformInks; 10],
    pub(super) inactive_waveform_inks: [u32; 2],
    pub(super) locked_marker_colors: [u32; 2],
    pub(super) section_focus_borders: [u32; 3],
    pub(super) clip: u32,
    pub(super) clip_fill: u32,
    pub(super) clip_text: u32,
    pub(super) on_secondary: u32,
    pub(super) surface: u32,
    pub(super) raised: u32,
    pub(super) hover: u32,
    pub(super) border: u32,
    pub(super) clip_outline: u32,
    pub(super) muted: u32,
    pub(super) primary_dark: u32,
    pub(super) error: u32,
    pub(super) warning: u32,
    pub(super) success: u32,
    pub(super) waveform: u32,
}

impl ThemeTokens {
    pub(super) fn from_preferences(colors: hex_preferences::ThemePreferences) -> Self {
        let background = colors.background.packed();
        let text = colors.text.packed();
        let primary = colors.primary.packed();
        let surface = lighten(background, 5);
        let elements = hex_project::ElementColor::ALL.map(|identity| {
            resolve_element_colors(identity, element_hue(colors.elements, identity), surface)
        });
        let muted_clip_fills = elements.map(|colors| muted_clip_fill(colors.accent));
        let event_fill = mix(background, text, 0.15);
        let clip_waveform_inks = std::array::from_fn(|index| {
            ClipWaveformInks::resolve(
                elements[index].accent,
                muted_clip_fills[index],
                surface,
                event_fill,
            )
        });
        let inactive = resolve_inactive_surface_tokens(background, &elements);
        let neutral = resolve_element_colors(
            hex_project::ElementColor::Gray,
            hex_preferences::ElementPalette::default().gray.packed(),
            surface,
        )
        .accent;
        let inactive_waveform_inks = [false, true].map(|selected| {
            let fill = arrangement_clip_activity_body_fill(inactive.neutral_fill, selected, false);
            mix(fill, waveform_ink_for_background(neutral, fill), 0.36)
        });
        Self {
            colors,
            muted_clip_fills,
            inactive_clip_fills: inactive.clip_fills,
            inactive_clip_outline: inactive.clip_outline,
            inactive_active_outline: inactive.active_outline,
            clip_waveform_inks,
            inactive_waveform_inks,
            locked_marker_colors: locked_marker_colors_for(
                surface,
                readable_text(surface, 0xffffff),
            ),
            section_focus_borders: resolve_section_focus_borders(surface, primary),
            elements,
            clip: mix(background, text, 0.15),
            clip_fill: mix(primary, text, 0.15),
            clip_text: contrast_text(mix(primary, text, 0.15), text),
            on_secondary: contrast_text(colors.secondary.packed(), text),
            surface: lighten(background, 5),
            raised: darken(background, 6),
            hover: lighten(background, 12),
            border: darken(background, 17),
            // Keep outlines dark against clip fills while following custom backgrounds.
            clip_outline: mix(0x000000, darken(background, 42), 0.25),
            muted: mix(background, text, 0.68),
            primary_dark: mix(background, primary, 0.08),
            error: semantic_ink(
                &[0xe35c5c, 0xb32828, 0x7a1111, 0x4c0000, 0xffcccc],
                background,
                surface,
            ),
            warning: semantic_ink(
                &[0xe5a54b, 0x9a5b00, 0x6b3e00, 0x452600, 0xffdfa8],
                background,
                surface,
            ),
            success: semantic_ink(
                &[0x63c174, 0x1f7a3a, 0x145528, 0x0b3618, 0xc7f5cf],
                background,
                surface,
            ),
            waveform: contrast_text(mix(primary, text, 0.15), text),
        }
    }

    pub(super) fn color(self, role: PaletteRole) -> u32 {
        match role {
            PaletteRole::Background => self.colors.background.packed(),
            PaletteRole::Surface => self.surface,
            PaletteRole::Raised | PaletteRole::WaveBackground => self.raised,
            PaletteRole::Clip => self.clip,
            PaletteRole::ClipFill => self.clip_fill,
            PaletteRole::ClipText => self.clip_text,
            PaletteRole::OnSecondary => self.on_secondary,
            PaletteRole::Hover | PaletteRole::Grid => self.hover,
            PaletteRole::Border => self.border,
            PaletteRole::ClipOutline => self.clip_outline,
            PaletteRole::Text => self.colors.text.packed(),
            PaletteRole::Muted => self.muted,
            PaletteRole::Primary => self.colors.primary.packed(),
            PaletteRole::Recording => 0xc33737,
            PaletteRole::Error => self.error,
            PaletteRole::Warning => self.warning,
            PaletteRole::Success => self.success,
            PaletteRole::PrimaryDark => self.primary_dark,
            PaletteRole::Waveform => self.waveform,
            PaletteRole::Secondary => self.colors.secondary.packed(),
            PaletteRole::WarmAccent => {
                self.elements[hex_project::ElementColor::Orange as usize].accent
            }
        }
    }
}

fn semantic_ink(candidates: &[u32], background: u32, surface: u32) -> u32 {
    candidates
        .iter()
        .copied()
        .find(|color| {
            contrast_ratio(*color, background) >= 4.5 && contrast_ratio(*color, surface) >= 4.5
        })
        .unwrap_or_else(|| contrast_text(background, candidates[0]))
}

pub(super) fn locked_marker_colors_for(surface: u32, normal: u32) -> [u32; 2] {
    let score = |candidate| {
        (contrast_ratio(candidate, surface) / 3.0).min(contrast_ratio(candidate, normal) / 1.5)
    };
    let light = [0xef5350, 0xff9b90];
    let dark = [0x742020, 0xb63838];
    if score(light[0]).min(score(light[1])) >= score(dark[0]).min(score(dark[1])) {
        light
    } else {
        dark
    }
}

pub(super) fn mix(first: u32, second: u32, amount: f32) -> u32 {
    let channel = |shift: u32| {
        let left = ((first >> shift) & 0xff) as f32;
        let right = ((second >> shift) & 0xff) as f32;
        (left + (right - left) * amount).round().clamp(0.0, 255.0) as u32
    };
    (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

pub(super) fn lighten(color: u32, amount: u32) -> u32 {
    let channel = |shift: u32| (((color >> shift) & 0xff) + amount).min(0xff);
    (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

pub(super) fn darken(color: u32, amount: u32) -> u32 {
    let channel = |shift: u32| ((color >> shift) & 0xff).saturating_sub(amount);
    (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

pub(super) fn contrast_text(background: u32, preferred: u32) -> u32 {
    if contrast_ratio(background, preferred) >= 4.5 {
        return preferred;
    }
    let black = 0x000000;
    let white = 0xffffff;
    if contrast_ratio(background, black) >= contrast_ratio(background, white) {
        black
    } else {
        white
    }
}

pub fn contrast_ratio(first: u32, second: u32) -> f32 {
    let luminance = |color: u32| {
        let linear = |shift: u32| {
            let channel = ((color >> shift) & 0xff) as f32 / 255.0;
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
    };
    let (light, dark) = if luminance(first) >= luminance(second) {
        (luminance(first), luminance(second))
    } else {
        (luminance(second), luminance(first))
    };
    (light + 0.05) / (dark + 0.05)
}

pub fn colors_are_legible(colors: hex_preferences::ThemePreferences) -> bool {
    contrast_ratio(colors.background.packed(), colors.text.packed()) >= 4.5
        && contrast_ratio(colors.background.packed(), colors.primary.packed()) >= 3.0
        && contrast_ratio(colors.background.packed(), colors.secondary.packed()) >= 3.0
}

/// Choose a readable derived foreground without changing any saved color role.
pub fn readable_text(background: u32, preferred: u32) -> u32 {
    contrast_text(background, preferred)
}
