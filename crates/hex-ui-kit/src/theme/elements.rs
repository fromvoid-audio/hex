//! Track/clip/section semantic element colors, waveform inks, and fade-handle tokens.

use super::{
    PaletteRole, ThemeSource, contrast_ratio,
    palette::{contrast_text, darken, lighten, mix},
    readable_text,
};

/// Reusable element palette for tracks, collections and other semantic markers.
/// Fixed, restrained hues are mixed with the active neutral surfaces.
#[derive(Clone, Copy)]
pub struct ElementColors {
    pub muted: u32,
    pub accent: u32,
    pub muted_text: u32,
    pub accent_text: u32,
    /// Arrangement name plate and connected group rails when selected.
    pub selected_track: u32,
    pub selected_track_text: u32,
}

pub fn element_colors(
    theme: impl ThemeSource,
    identity: hex_project::ElementColor,
) -> ElementColors {
    theme.active_theme().tokens.elements[identity as usize]
}

pub(super) fn element_hue(
    palette: hex_preferences::ElementPalette,
    identity: hex_project::ElementColor,
) -> u32 {
    use hex_project::ElementColor;
    match identity {
        ElementColor::Gray => palette.gray.packed(),
        ElementColor::Red => palette.red.packed(),
        ElementColor::Orange => palette.orange.packed(),
        ElementColor::Amber => palette.amber.packed(),
        ElementColor::Olive => palette.olive.packed(),
        ElementColor::Green => palette.green.packed(),
        ElementColor::Cyan => palette.cyan.packed(),
        ElementColor::Blue => palette.blue.packed(),
        ElementColor::Violet => palette.violet.packed(),
        ElementColor::Rose => palette.rose.packed(),
    }
}

pub(super) fn resolve_element_colors(
    identity: hex_project::ElementColor,
    hue: u32,
    surface: u32,
) -> ElementColors {
    // Neutral gray markers stay neutral even when a custom surface is tinted.
    let is_neutral_gray = identity == hex_project::ElementColor::Gray
        && ((hue >> 16) & 255) == ((hue >> 8) & 255)
        && ((hue >> 8) & 255) == (hue & 255);
    let surface = if is_neutral_gray {
        neutral_gray(surface)
    } else {
        surface
    };
    let muted = mix(surface, hue, 0.82);
    let accent = mix(surface, hue, 0.98);
    let selected_track = mix(accent, 0xffffff, 0.18);
    ElementColors {
        selected_track,
        selected_track_text: contrast_text(selected_track, 0x000000),
        muted,
        accent,
        muted_text: contrast_text(muted, 0x000000),
        accent_text: contrast_text(accent, 0x000000),
    }
}

/// Actual backdrop used by the clip's shared waveform painter. Paint context
/// never participates in the waveform geometry cache or saved project state.
#[derive(Clone, Copy)]
pub enum ClipWaveformBackground {
    Arrangement {
        flavor: hex_project::ClipFlavor,
        selected: bool,
    },
    Events,
    Source,
}

/// Shared fade-handle feedback; capture and receipt owners choose the state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FadeHandleState {
    Idle,
    Hover,
    Active,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FadeHandleStyle {
    pub fill: u32,
    pub stroke: u32,
}

pub fn fade_handle_style(theme: impl ThemeSource, state: FadeHandleState) -> FadeHandleStyle {
    let theme = theme.active_theme();
    let (color, opacity) = match state {
        FadeHandleState::Idle => {
            return FadeHandleStyle {
                fill: 0x00000020,
                stroke: 0x000000cc,
            };
        }
        FadeHandleState::Hover => (theme.color(PaletteRole::Secondary), 0x59),
        FadeHandleState::Active => (theme.color(PaletteRole::Primary), 0xbf),
    };
    FadeHandleStyle {
        fill: (color << 8) | opacity,
        stroke: (color << 8) | 0xff,
    }
}

#[derive(Clone, Copy)]
pub(super) struct ClipWaveformInks {
    pub(super) muted: [u32; 2],
    pub(super) accent: [u32; 2],
    pub(super) source: u32,
    pub(super) events: u32,
}

impl ClipWaveformInks {
    pub(super) fn resolve(hue: u32, muted: u32, source: u32, events: u32) -> Self {
        Self {
            muted: [false, true].map(|selected| {
                waveform_ink_for_background(hue, arrangement_clip_body_fill(muted, selected))
            }),
            accent: [false, true].map(|selected| {
                waveform_ink_for_background(hue, arrangement_clip_body_fill(hue, selected))
            }),
            source: waveform_ink_for_background(hue, source),
            events: waveform_ink_for_background(hue, events),
        }
    }
}

pub(super) fn waveform_ink_for_background(hue: u32, background: u32) -> u32 {
    let dark = mix(0x000000, hue, 0.18);
    let light = mix(hue, 0xffffff, 0.80);
    if contrast_ratio(dark, background) >= contrast_ratio(light, background) {
        dark
    } else {
        light
    }
}

/// Passive fragments already carry their resolved clip fill, without an owner ID.
/// Their bounded paint-only tone stays in that hue and changes no sample geometry.
pub fn waveform_ink_for_fill(fill: u32) -> u32 {
    waveform_ink_for_background(fill, fill)
}

/// Constant-time palette query. Resolve relative-luminance contrast once per
/// theme, including the selected Arrangement body lift. Inactive ink stays
/// neutral; the existing waveform opacity remains with its presentation owner.
pub fn clip_waveform_ink(
    theme: impl ThemeSource,
    identity: hex_project::ElementColor,
    background: ClipWaveformBackground,
    active: bool,
) -> u32 {
    let theme = theme.active_theme().tokens;
    let hue = if active {
        identity
    } else {
        hex_project::ElementColor::Gray
    };
    let inks = theme.clip_waveform_inks[hue as usize];
    match background {
        ClipWaveformBackground::Arrangement { flavor, selected } => {
            if !active {
                return theme.inactive_waveform_inks[usize::from(selected)];
            }
            let values = match flavor {
                hex_project::ClipFlavor::Muted => inks.muted,
                hex_project::ClipFlavor::Accent => inks.accent,
                hex_project::ClipFlavor::Rgb([r, g, b]) => {
                    let fill = u32::from_be_bytes([0, r, g, b]);
                    return waveform_ink_for_background(
                        fill,
                        arrangement_clip_body_fill(fill, selected),
                    );
                }
            };
            values[usize::from(selected)]
        }
        ClipWaveformBackground::Events => inks.events,
        ClipWaveformBackground::Source => inks.source,
    }
}

/// Darken the track hue by removing neutral light, increasing saturation without
/// shifting its hue. Resolve once per theme; retain 4.5:1 contrast for the
/// readable foreground on that fill, including dark custom hues and historical gray.
pub(super) fn muted_clip_fill(accent: u32) -> u32 {
    let ink = contrast_text(accent, 0x000000);
    (0..=40)
        .rev()
        .map(|amount| darken(accent, amount))
        .find(|fill| contrast_ratio(*fill, ink) >= 4.5)
        .unwrap_or(accent)
}

/// Black shading above a clip's fade envelope, at 40 percent opacity. Shared
/// canonical and projected clip layers use it independently of curve/handle ink.
pub const CLIP_FADE_SHADE: u32 = 0x00000066;

/// High-contrast dark stroke outlining a clip's fade envelope curve.
pub const CLIP_FADE_STROKE: u32 = 0x000000e0;

const CLIP_SELECTION_LIFT: u32 = 22;

/// Additional white mixed into selected Arrangement bodies after the ordinary
/// selection lift. Header strips and Console cells retain their own fills.
const SELECTED_CLIP_BODY_WHITENING: f32 = 0.35;

/// Derive the Arrangement content surface from its unselected header color.
/// This changes no geometry and requires no project traversal.
pub fn arrangement_clip_body_fill(header: u32, selected: bool) -> u32 {
    if selected {
        mix(
            lighten(header, CLIP_SELECTION_LIFT),
            0xffffff,
            SELECTED_CLIP_BODY_WHITENING,
        )
    } else {
        header
    }
}

/// A restrained loop accent that moves away from the title foreground.
#[derive(Clone, Copy)]
pub struct ClipHeaderRamp {
    start: u32,
    end: u32,
}

impl ClipHeaderRamp {
    pub fn new(theme: impl ThemeSource, fill: u32) -> Self {
        let text = readable_text(fill, theme.active_theme().color(PaletteRole::Text));
        let toward = if contrast_ratio(text, 0xffffff) >= contrast_ratio(text, 0) {
            0xffffff
        } else {
            0
        };
        Self {
            start: mix(fill, toward, 0.16),
            end: fill,
        }
    }

    pub fn color(self, phase: f32) -> u32 {
        mix(self.start, self.end, phase)
    }
}

/// Shared clip palette for Console cells, drag previews and unselected titles.
/// The persisted `Muted` flavor is darker and more saturated; Accent keeps the track hue.
/// Track strips, sections and browser marker palettes retain their own surfaces.
pub fn clip_fill(
    theme: impl ThemeSource,
    color: hex_project::ElementColor,
    flavor: hex_project::ClipFlavor,
    selected: bool,
) -> u32 {
    let theme = theme.active_theme().tokens;
    let base = match flavor {
        hex_project::ClipFlavor::Muted => theme.muted_clip_fills[color as usize],
        hex_project::ClipFlavor::Accent => theme.elements[color as usize].accent,
        hex_project::ClipFlavor::Rgb([r, g, b]) => u32::from_be_bytes([0, r, g, b]),
    };
    if selected {
        lighten(base, CLIP_SELECTION_LIFT)
    } else {
        base
    }
}

const INACTIVE_BASE_STEP: f32 = 0.12;
const INACTIVE_HUE_TINT: f32 = 0.15;
const INACTIVE_SELECTED_STEP: f32 = 0.10;
const INACTIVE_OUTLINE_STEP: f32 = 0.22;
const INACTIVE_ACTIVE_OUTLINE_STEP: f32 = 0.44;

pub(super) fn neutral_gray(color: u32) -> u32 {
    let channel = (((color >> 16) & 255) + ((color >> 8) & 255) + (color & 255)) / 3;
    channel * 0x010101
}

fn contrasting_pole(color: u32) -> u32 {
    if contrast_ratio(color, 0xffffff) >= contrast_ratio(color, 0x000000) {
        0xffffff
    } else {
        0x000000
    }
}

fn inactive_selected_fill(base: u32) -> u32 {
    mix(base, contrasting_pole(base), INACTIVE_SELECTED_STEP)
}

pub(super) struct InactiveSurfaceTokens {
    pub(super) neutral_fill: u32,
    pub(super) clip_fills: [[u32; 2]; 10],
    pub(super) clip_outline: u32,
    pub(super) active_outline: u32,
}

/// Derive dull, background-receding muted surfaces that merge neutral graying
/// with a restrained trace of the track hue so muted clips and muted groups
/// share one visual language across dark and light themes.
pub(super) fn resolve_inactive_surface_tokens(
    background: u32,
    elements: &[ElementColors; 10],
) -> InactiveSurfaceTokens {
    let bg_gray = neutral_gray(background);
    let pole = contrasting_pole(bg_gray);
    let base_neutral = mix(bg_gray, pole, INACTIVE_BASE_STEP);
    let clip_fills = elements.map(|colors| {
        let unselected = mix(base_neutral, colors.muted, INACTIVE_HUE_TINT);
        [unselected, inactive_selected_fill(unselected)]
    });
    let neutral_fill = neutral_gray(clip_fills[hex_project::ElementColor::Gray as usize][0]);
    InactiveSurfaceTokens {
        neutral_fill,
        clip_fills,
        clip_outline: mix(bg_gray, pole, INACTIVE_OUTLINE_STEP),
        active_outline: mix(bg_gray, pole, INACTIVE_ACTIVE_OUTLINE_STEP),
    }
}

/// Inactive clips and muted group surfaces share one subdued, background-receding
/// fill that merges neutral graying with a restrained trace of the track hue.
pub fn clip_activity_fill(
    theme: impl ThemeSource,
    color: hex_project::ElementColor,
    flavor: hex_project::ClipFlavor,
    selected: bool,
    active: bool,
) -> u32 {
    if active {
        clip_fill(theme, color, flavor, selected)
    } else if let hex_project::ClipFlavor::Rgb([r, g, b]) = flavor {
        let gray = neutral_gray(theme.active_theme().color(PaletteRole::Background));
        let base = mix(gray, contrasting_pole(gray), INACTIVE_BASE_STEP);
        let fill = mix(base, u32::from_be_bytes([0, r, g, b]), INACTIVE_HUE_TINT);
        if selected {
            inactive_selected_fill(fill)
        } else {
            fill
        }
    } else {
        theme.active_theme().tokens.inactive_clip_fills[color as usize][usize::from(selected)]
    }
}

pub fn arrangement_clip_activity_body_fill(header: u32, selected: bool, active: bool) -> u32 {
    if active {
        arrangement_clip_body_fill(header, selected)
    } else if selected {
        inactive_selected_fill(header)
    } else {
        header
    }
}

/// The neutral outline still distinguishes a selected or hovered inactive surface.
pub fn clip_activity_outline(theme: impl ThemeSource, active: bool, role: PaletteRole) -> u32 {
    if active {
        theme.active_theme().color(role)
    } else if role == PaletteRole::ClipOutline {
        theme.active_theme().tokens.inactive_clip_outline
    } else {
        theme.active_theme().tokens.inactive_active_outline
    }
}

/// Shared diagonal stripe geometry and opacity for muted clips and muted group ranges.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MutedSurfaceHatch {
    pub angle_degrees: f32,
    pub spacing: f32,
    pub alpha: f32,
    pub inherited_alpha: f32,
    pub stroke_device_px: f32,
}

pub const MUTED_SURFACE_HATCH: MutedSurfaceHatch = MutedSurfaceHatch {
    angle_degrees: 45.0,
    spacing: 8.0,
    alpha: 0.26,
    inherited_alpha: 0.22,
    stroke_device_px: 1.0,
};

/// Neutral stripe ink and opacity shared by muted clips and muted group overlays.
pub fn muted_surface_hatch_ink(theme: impl ThemeSource, inherited: bool) -> (u32, f32) {
    let ink = clip_activity_outline(theme, false, PaletteRole::Text);
    let alpha = if inherited {
        MUTED_SURFACE_HATCH.inherited_alpha
    } else {
        MUTED_SURFACE_HATCH.alpha
    };
    (ink, alpha)
}

const INACTIVE_TEXT_CONTRAST_STEP: f32 = 0.45;

/// Clip title and header icon ink. Active clips use full-contrast readable text
/// against their header fill; muted clips recede to a subdued neutral gray that
/// remains legible against the muted fill across dark and light themes.
pub fn clip_activity_text(theme: impl ThemeSource, fill: u32, active: bool) -> u32 {
    let text = readable_text(fill, theme.active_theme().color(PaletteRole::Text));
    if active {
        text
    } else {
        mix(
            neutral_gray(fill),
            neutral_gray(text),
            INACTIVE_TEXT_CONTRAST_STEP,
        )
    }
}

/// MIDI clip note-preview ink `(rgb, opacity)` shared by Arrangement canvas quads,
/// rasterized loop tiles, fallback lanes, and drag/trim/time-move previews.
/// Active clips prefer `ClipText` where it contrasts. Muted clips use neutral
/// ink at `clip_detail_opacity(false)`.
pub fn clip_note_preview_ink(theme: impl ThemeSource, body_fill: u32, active: bool) -> (u32, f32) {
    let rgb = if active {
        let preferred = theme.active_theme().color(PaletteRole::ClipText);
        if contrast_ratio(body_fill, preferred) >= 3.0 {
            preferred
        } else {
            contrasting_pole(body_fill)
        }
    } else {
        neutral_gray(readable_text(
            body_fill,
            theme.active_theme().color(PaletteRole::Text),
        ))
    };
    (rgb, clip_detail_opacity(active))
}

pub fn clip_detail_opacity(active: bool) -> f32 {
    if active { 1.0 } else { 0.28 }
}

#[derive(Clone, Copy)]
pub struct SectionFocusHatch {
    pub angle_degrees: f32,
    pub spacing: f32,
    pub alpha: u8,
    pub stroke_device_px: f32,
    pub outline_device_px: f32,
}

pub const SECTION_FOCUS_HATCH: SectionFocusHatch = SectionFocusHatch {
    angle_degrees: 45.0,
    spacing: 8.0,
    alpha: 0x59,
    stroke_device_px: 1.0,
    outline_device_px: 2.0,
};

/// Semantic section border state communicating what pressing Smart Q will do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SectionFocusBorder {
    /// Ordinary selection/hover border (not conveying a pending Q filter action).
    #[default]
    Default,
    /// The Arrangement ruler owns filter feedback. Only selection draws an outline.
    SelectionOnly,
    /// Section is cleanly, fully filtered: pressing Q disables section focus.
    FilteredClean,
    /// Section is focused with unmatched/retained tracks: pressing Q sweeps/filters more.
    FilteredDirty,
    /// Unfiltered section prepared by the cursor: pressing Q runs the filter on it.
    ReadyToFilter,
}

fn rgb_distance_sq(a: u32, b: u32) -> i32 {
    let dr = ((a >> 16) & 0xff) as i32 - ((b >> 16) & 0xff) as i32;
    let dg = ((a >> 8) & 0xff) as i32 - ((b >> 8) & 0xff) as i32;
    let db = (a & 0xff) as i32 - (b & 0xff) as i32;
    dr * dr + dg * dg + db * db
}

pub(super) fn resolve_section_focus_borders(surface: u32, primary: u32) -> [u32; 3] {
    const MIN_DIST_SQ: i32 = 90 * 90;
    let prefer_light = contrast_ratio(surface, 0xffffff) >= contrast_ratio(surface, 0x000000);
    let pick = |light: [u32; 4], dark: [u32; 4], avoid: &[u32]| -> u32 {
        let ordered = if prefer_light {
            [
                light[0], light[1], light[2], light[3], dark[0], dark[1], dark[2], dark[3],
            ]
        } else {
            [
                dark[0], dark[1], dark[2], dark[3], light[0], light[1], light[2], light[3],
            ]
        };
        if let Some(color) = ordered.into_iter().find(|&c| {
            contrast_ratio(c, surface) >= 3.0
                && avoid
                    .iter()
                    .all(|&other| rgb_distance_sq(c, other) >= MIN_DIST_SQ)
        }) {
            return color;
        }
        ordered
            .into_iter()
            .filter(|&c| avoid.iter().all(|&other| c != other))
            .max_by(|&a, &b| {
                let score = |c| {
                    let min_dist = avoid
                        .iter()
                        .map(|&other| rgb_distance_sq(c, other))
                        .min()
                        .unwrap_or(MIN_DIST_SQ)
                        .min(MIN_DIST_SQ) as f32
                        / MIN_DIST_SQ as f32;
                    contrast_ratio(c, surface).min(4.5) * min_dist
                };
                score(a).total_cmp(&score(b))
            })
            .unwrap_or(ordered[0])
    };
    let ready = pick(
        [0x4cd98a, 0x3dd6cc, 0x5cc8ff, 0xc084fc],
        [0x15804d, 0x0f766e, 0x1d4ed8, 0x7e22ce],
        &[primary],
    );
    let dirty = pick(
        [0xf5dc48, 0xd07cf5, 0x3dd6cc, 0xff9f43],
        [0xa16207, 0x7e22ce, 0x0f766e, 0xc2410c],
        &[primary, ready],
    );
    [primary, dirty, ready]
}

/// Border color for a section's Smart Q focus state, or `None` for ordinary borders.
pub fn section_focus_border_color(
    theme: impl ThemeSource,
    border: SectionFocusBorder,
) -> Option<u32> {
    let borders = theme.active_theme().tokens.section_focus_borders;
    match border {
        SectionFocusBorder::Default | SectionFocusBorder::SelectionOnly => None,
        SectionFocusBorder::FilteredClean => Some(borders[0]),
        SectionFocusBorder::FilteredDirty => Some(borders[1]),
        SectionFocusBorder::ReadyToFilter => Some(borders[2]),
    }
}

pub fn section_focus_ink(theme: impl ThemeSource, identity: hex_project::ElementColor) -> u32 {
    (element_colors(theme, identity).accent << 8) | u32::from(SECTION_FOCUS_HATCH.alpha)
}

/// Translucent arranger background wash behind focused section intervals.
/// Keeps alternating bar bands, grid lines, track selection, and clips legible.
pub const SECTION_FOCUS_BACKGROUND_TINT_OPACITY: f32 = 0.14;

pub fn section_focus_background_tint(
    theme: impl ThemeSource,
    identity: hex_project::ElementColor,
) -> u32 {
    element_colors(theme, identity).accent
}

/// Marker-only edits stay near-hollow across identities and selected states.
pub const SECTION_MARKER_ONLY_OUTLINE_DEVICE_PX: f32 = 2.0;

pub fn section_marker_only_colors(
    theme: impl ThemeSource,
    identity: hex_project::ElementColor,
    selected: bool,
) -> (u32, u32) {
    let theme = theme.active_theme();
    (
        arrangement_clip_body_fill(
            mix(
                theme.color(PaletteRole::Surface),
                element_colors(theme, identity).muted,
                0.08,
            ),
            selected,
        ),
        theme.color(PaletteRole::Primary),
    )
}

/// Restrained Main section surfaces share the clip body selection lift and
/// primary outline. Unselected identity and hover remain unchanged.
pub fn section_colors(
    theme: impl ThemeSource,
    identity: hex_project::ElementColor,
    selected: bool,
    hovered: bool,
) -> (u32, u32, u32) {
    let theme = theme.active_theme();
    let surface = theme.color(PaletteRole::Surface);
    let hue = element_colors(theme, identity).muted;
    let base = mix(surface, hue, if hovered { 0.44 } else { 0.30 });
    let fill = arrangement_clip_body_fill(base, selected);
    let text = contrast_text(fill, theme.color(PaletteRole::Text));
    let border = if selected {
        theme.color(PaletteRole::Primary)
    } else if hovered {
        mix(hue, text, 0.4)
    } else {
        mix(surface, hue, 0.5)
    };
    (fill, text, border)
}
