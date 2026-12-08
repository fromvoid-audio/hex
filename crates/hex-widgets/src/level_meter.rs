//! Normalized vertical gauge with a click-clear clipping cap. Owners supply
//! signal meaning, colors, dimensions and update cadence. The cap remembers observed clipping;
//! there is no audio detector or signal timing state.
use gpui::{Div, SharedString, div, prelude::*, relative, rgb};

/// Display caution begins at the dBFS equivalent of 0.95 f32 amplitude.
pub const METER_NEAR_PEAK_DBFS: f32 = -0.445_528;
/// Near-unity linear sample amplitude warning threshold.
pub const METER_NEAR_PEAK_AMPLITUDE: f32 = 0.95;

/// Pure display classification from actual amplitude/dBFS or explicit overload
/// evidence. Normalized display height never implies clipping. No state is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeterLevel {
    Normal,
    NearPeak,
    Clipping,
}
impl MeterLevel {
    /// Height for a linear sample amplitude on the shared -60 to 0 dBFS
    /// display scale. Nonpositive and non-finite readings draw empty.
    pub fn fraction_from_amplitude(amplitude: f32) -> f32 {
        if !amplitude.is_finite() || amplitude <= 0.0 {
            return 0.0;
        }
        ((20.0 * amplitude.log10() + 60.0) / 60.0).clamp(0.0, 1.0)
    }

    pub fn from_dbfs(dbfs: f32, clipping: bool) -> Self {
        if clipping || (dbfs.is_finite() && dbfs > 0.0) {
            Self::Clipping
        } else if dbfs.is_finite() && dbfs >= METER_NEAR_PEAK_DBFS {
            Self::NearPeak
        } else {
            Self::Normal
        }
    }
    pub fn from_amplitude(amplitude: f32, clipping: bool) -> Self {
        if clipping || (amplitude.is_finite() && amplitude > 1.0) {
            Self::Clipping
        } else if amplitude.is_finite() && amplitude >= METER_NEAR_PEAK_AMPLITUDE {
            Self::NearPeak
        } else {
            Self::Normal
        }
    }
}

/// Theme/caller-owned colors shared by calibrated and uncalibrated meter owners.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeterColors {
    pub signal: u32,
    pub near_peak: u32,
    pub clipping: u32,
}
impl MeterColors {
    pub fn color(self, level: MeterLevel) -> u32 {
        match level {
            MeterLevel::Normal => self.signal,
            MeterLevel::NearPeak => self.near_peak,
            MeterLevel::Clipping => self.clipping,
        }
    }
}

/// Theme/caller-owned colors for the project target-gain headroom overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeterTargetColors {
    /// Subtle fill for the top target zone while the signal stays below target.
    pub zone: u32,
    /// Brighter fill for the top target zone while the signal intersects target.
    pub zone_active: u32,
    /// Crisp 1px boundary line at the target threshold while idle.
    pub threshold_line: u32,
    /// Vivid lit-up color for the signal portion inside the target zone and
    /// non-clipping held peak markers at or above the target.
    pub hit: u32,
    /// High-contrast pop-out highlight at the exact intersection crossing point.
    pub intersection: u32,
}

/// Project target-gain reference in dBFS paired with theme-resolved colors.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeterTargetSpec {
    pub target_db: f32,
    pub colors: MeterTargetColors,
}

impl MeterTargetSpec {
    /// Bitwise equality helper for `Option<MeterTargetSpec>` in UI view sync checks.
    pub fn same_bits(a: Option<Self>, b: Option<Self>) -> bool {
        match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.target_db.to_bits() == b.target_db.to_bits() && a.colors == b.colors
            }
            _ => false,
        }
    }

    /// True when linear `amplitude` reaches or exceeds `target_db`.
    pub fn intersects_amplitude(self, amplitude: f32) -> bool {
        if !self.target_db.is_finite() || !amplitude.is_finite() || amplitude <= 0.0 {
            return false;
        }
        amplitude >= 10_f32.powf(self.target_db / 20.0)
    }

    /// Resolve on the shared -60..0 dBFS meter scale from a linear amplitude.
    pub fn resolve_60db_amplitude(self, amplitude: f32) -> Option<MeterTarget> {
        if !self.target_db.is_finite() {
            return None;
        }
        let clamped_db = self.target_db.clamp(-60.0, 0.0);
        let threshold_fraction = ((clamped_db + 60.0) / 60.0).clamp(0.0, 1.0);
        Some(MeterTarget {
            threshold_fraction,
            intersecting: self.intersects_amplitude(amplitude),
            colors: self.colors,
        })
    }

    /// Resolve on the shared -60..0 dBFS meter scale from a dBFS reading.
    pub fn resolve_60db_dbfs(self, level_dbfs: f32) -> Option<MeterTarget> {
        if !self.target_db.is_finite() {
            return None;
        }
        let clamped_db = self.target_db.clamp(-60.0, 0.0);
        let threshold_fraction = ((clamped_db + 60.0) / 60.0).clamp(0.0, 1.0);
        let intersecting = level_dbfs.is_finite() && level_dbfs >= self.target_db;
        Some(MeterTarget {
            threshold_fraction,
            intersecting,
            colors: self.colors,
        })
    }

    /// Resolve using a caller-supplied normalized scale fraction (e.g. -70..+6 dBFS
    /// track meter scale or a custom fader dB range).
    pub fn resolve_fraction_amplitude(
        self,
        threshold_fraction: f32,
        amplitude: f32,
    ) -> Option<MeterTarget> {
        if !self.target_db.is_finite() || !threshold_fraction.is_finite() {
            return None;
        }
        Some(MeterTarget {
            threshold_fraction: threshold_fraction.clamp(0.0, 1.0),
            intersecting: self.intersects_amplitude(amplitude),
            colors: self.colors,
        })
    }
}

/// Resolved target headroom overlay for one vertical signal meter channel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeterTarget {
    /// Normalized target threshold height in `0.0..=1.0` (0 = bottom, 1 = top).
    pub threshold_fraction: f32,
    /// True when the metered signal reaches or exceeds the target.
    pub intersecting: bool,
    pub colors: MeterTargetColors,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LevelMeterStyle {
    pub background: u32,
    pub fill: u32,
    pub above: u32,
}
fn bounded_fraction(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}
/// Empty for non-finite fractions, bounded for finite out-of-range inputs.
/// `above` is caller evidence, independent of normalized height. Its top cap
/// latches until clicked, then rearms on a subsequently observed false→true edge.
pub fn level_meter(id: SharedString, fraction: f32, above: bool, style: LevelMeterStyle) -> Div {
    level_meter_with_target(id, fraction, above, style, None)
}

/// [`level_meter`] with an optional target-gain headroom zone and intersection pop-out.
pub fn level_meter_with_target(
    id: SharedString,
    fraction: f32,
    above: bool,
    style: LevelMeterStyle,
    target: Option<MeterTarget>,
) -> Div {
    let cap = crate::meter_clip::ClipIndicator {
        selector: MeterSelector::Plain(id.clone()),
        clipping: above,
        held_clipping: false,
        color: style.above,
    };
    signal_meter_with_target(id, fraction, style, target).child(cap)
}

/// Passive normalized signal well without a clipping cap or input behavior.
/// Owners supply calibrated fractions and may overlay scale/peak marks. Device
/// gain meters use this same well and install their cap after the gain handle.
pub fn signal_meter(id: SharedString, fraction: f32, style: LevelMeterStyle) -> Div {
    signal_meter_with_target(id, fraction, style, None)
}

#[derive(Clone)]
pub(crate) enum MeterSelector {
    Plain(SharedString),
    Side(SharedString, &'static str),
    Channel(SharedString, usize),
}

impl MeterSelector {
    fn base(&self) -> String {
        match self {
            Self::Plain(id) => id.to_string(),
            Self::Side(id, side) => format!("{id}-{side}"),
            Self::Channel(id, index) => format!("{id}-channel-{index}"),
        }
    }

    pub(crate) fn with_suffix(&self, suffix: &str) -> String {
        match self {
            Self::Plain(id) => format!("{id}{suffix}"),
            Self::Side(id, side) => format!("{id}-{side}{suffix}"),
            Self::Channel(id, index) => format!("{id}-channel-{index}{suffix}"),
        }
    }

    pub(crate) fn element_id(&self, tag: usize) -> gpui::ElementId {
        // Pack `tag` in the upper bits so distinct tags (such as 0xC110 / 0xC111)
        // never collide across channels or stereo sides.
        let base = tag.wrapping_shl(16);
        let slot = match self {
            Self::Plain(_) => 0,
            Self::Side(_, side) => {
                if *side == "right" {
                    2
                } else {
                    1
                }
            }
            Self::Channel(_, index) => 0x0100usize.wrapping_add(*index),
        };
        let id = match self {
            Self::Plain(id) | Self::Side(id, _) | Self::Channel(id, _) => id.clone(),
        };
        (id, base | (slot & 0xFFFF)).into()
    }
}

/// [`signal_meter_with_target`] for a stereo side (`"left"` / `"right"`) without
/// eagerly allocating a `String` on every 60 Hz frame.
pub(crate) fn signal_meter_side_with_target(
    id: SharedString,
    side: &'static str,
    fraction: f32,
    style: LevelMeterStyle,
    target: Option<MeterTarget>,
) -> Div {
    meter_body_direction(
        MeterSelector::Side(id, side),
        fraction,
        style,
        false,
        target,
    )
}

/// [`signal_meter`] for an indexed channel without eagerly formatting a `String`
/// for debug selectors on release builds.
pub(crate) fn signal_meter_channel(
    id: SharedString,
    channel: usize,
    fraction: f32,
    style: LevelMeterStyle,
) -> Div {
    meter_body_direction(
        MeterSelector::Channel(id, channel),
        fraction,
        style,
        false,
        None,
    )
}

/// [`signal_meter`] with an optional target-gain headroom zone and intersection pop-out.
pub fn signal_meter_with_target(
    id: SharedString,
    fraction: f32,
    style: LevelMeterStyle,
    target: Option<MeterTarget>,
) -> Div {
    meter_body_direction(MeterSelector::Plain(id), fraction, style, false, target)
}

/// Read-only attenuation gauge, growing down from zero at the top. No clipping
/// cap is inferred from gain reduction; caller supplies a normalized dB extent.
pub fn reduction_meter(id: SharedString, fraction: f32, style: LevelMeterStyle) -> Div {
    meter_body_direction(MeterSelector::Plain(id), fraction, style, true, None)
}

pub(crate) fn append_fill_and_target(
    mut well: Div,
    selector: MeterSelector,
    fill_suffix: &'static str,
    fraction: f32,
    fill_color: u32,
    clipping_color: u32,
    target: Option<MeterTarget>,
) -> Div {
    let frac = bounded_fraction(fraction);
    let target = target.and_then(|t| {
        t.threshold_fraction.is_finite().then_some(MeterTarget {
            threshold_fraction: t.threshold_fraction.clamp(0.0, 1.0),
            ..t
        })
    });
    if let Some(target) = target {
        let thresh = target.threshold_fraction;
        let zone_height = (1.0 - thresh).clamp(0.0, 1.0);
        if zone_height > 0.0 {
            let zone_selector = selector.clone();
            well = well.child(
                div()
                    .debug_selector(move || zone_selector.with_suffix("-target-zone"))
                    .absolute()
                    .top_0()
                    .w_full()
                    .h(relative(zone_height))
                    .bg(rgb(if target.intersecting {
                        target.colors.zone_active
                    } else {
                        target.colors.zone
                    })),
            );
        }
        let lower_frac = if target.intersecting || frac > thresh {
            frac.min(thresh)
        } else {
            frac
        };
        let fill_selector = selector.clone();
        well = well.child(
            div()
                .debug_selector(move || fill_selector.with_suffix(fill_suffix))
                .absolute()
                .bottom_0()
                .w_full()
                .h(relative(lower_frac))
                .bg(rgb(fill_color)),
        );
        if frac > thresh {
            let hit_selector = selector.clone();
            let hit_color = if fill_color == clipping_color {
                clipping_color
            } else {
                target.colors.hit
            };
            well = well.child(
                div()
                    .debug_selector(move || hit_selector.with_suffix("-target-hit"))
                    .absolute()
                    .bottom(relative(thresh))
                    .w_full()
                    .h(relative(frac - thresh))
                    .bg(rgb(hit_color)),
            );
        }
        let top = 1.0 - thresh;
        if target.intersecting {
            well = well.child(
                div()
                    .debug_selector(move || selector.with_suffix("-target-intersection"))
                    .absolute()
                    .top(relative(top))
                    .mt(gpui::px(-top * 2.0))
                    .w_full()
                    .h(gpui::px(2.0))
                    .bg(rgb(target.colors.intersection)),
            );
        } else {
            well = well.child(
                div()
                    .debug_selector(move || selector.with_suffix("-target-line"))
                    .absolute()
                    .top(relative(top))
                    .mt(gpui::px(-top))
                    .w_full()
                    .h(gpui::px(1.0))
                    .bg(rgb(target.colors.threshold_line)),
            );
        }
        well
    } else {
        well.child(
            div()
                .debug_selector(move || selector.with_suffix(fill_suffix))
                .absolute()
                .bottom_0()
                .w_full()
                .h(relative(frac))
                .bg(rgb(fill_color)),
        )
    }
}

fn meter_body_direction(
    selector: MeterSelector,
    fraction: f32,
    style: LevelMeterStyle,
    downward: bool,
    target: Option<MeterTarget>,
) -> Div {
    let well = div()
        .debug_selector({
            let selector = selector.clone();
            move || selector.base()
        })
        .relative()
        .size_full()
        .flex_shrink_0()
        .overflow_hidden()
        .bg(rgb(style.background));
    if downward {
        well.child(
            div()
                .debug_selector(move || selector.with_suffix("-fill"))
                .absolute()
                .top_0()
                .w_full()
                .h(relative(bounded_fraction(fraction)))
                .bg(rgb(style.fill)),
        )
    } else {
        append_fill_and_target(
            well,
            selector,
            "-fill",
            fraction,
            style.fill,
            style.above,
            target,
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn amplitude_fraction_uses_sixty_db_floor_and_bounds_invalid_readings() {
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0, 0.0, 0.001] {
            assert_eq!(MeterLevel::fraction_from_amplitude(value), 0.0);
        }
        for (amplitude, expected) in [(0.01, 1.0 / 3.0), (0.1, 2.0 / 3.0), (1.0, 1.0), (2.0, 1.0)] {
            assert!((MeterLevel::fraction_from_amplitude(amplitude) - expected).abs() < 1e-6);
        }
    }
    #[test]
    fn near_peak_units_and_explicit_overload_are_independent_of_display_height() {
        for (dbfs, expected) in [
            (-30.0, MeterLevel::Normal),
            (-6.0, MeterLevel::Normal),
            (-0.45, MeterLevel::Normal),
            (METER_NEAR_PEAK_DBFS, MeterLevel::NearPeak),
            (0.0, MeterLevel::NearPeak),
            (12.0, MeterLevel::Clipping),
            (f32::NAN, MeterLevel::Normal),
            (f32::INFINITY, MeterLevel::Normal),
            (f32::NEG_INFINITY, MeterLevel::Normal),
        ] {
            assert_eq!(MeterLevel::from_dbfs(dbfs, false), expected);
            assert_eq!(MeterLevel::from_dbfs(dbfs, true), MeterLevel::Clipping);
        }
        for (amplitude, expected) in [
            (0.0, MeterLevel::Normal),
            (-1.0, MeterLevel::Normal),
            (
                f32::from_bits(METER_NEAR_PEAK_AMPLITUDE.to_bits() - 1),
                MeterLevel::Normal,
            ),
            (METER_NEAR_PEAK_AMPLITUDE, MeterLevel::NearPeak),
            (1.0, MeterLevel::NearPeak),
            (f32::from_bits(1.0_f32.to_bits() + 1), MeterLevel::Clipping),
            (2.0, MeterLevel::Clipping),
            (f32::NAN, MeterLevel::Normal),
            (f32::INFINITY, MeterLevel::Normal),
        ] {
            assert_eq!(MeterLevel::from_amplitude(amplitude, false), expected);
            assert_eq!(
                MeterLevel::from_amplitude(amplitude, true),
                MeterLevel::Clipping
            );
        }
    }
    #[test]
    fn invalid_and_out_of_range_levels_have_bounded_geometry() {
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0, 0.0] {
            assert_eq!(super::bounded_fraction(value), 0.0);
        }
        assert_eq!(super::bounded_fraction(0.35), 0.35);
        assert_eq!(super::bounded_fraction(2.0), 1.0);
    }

    #[test]
    fn target_spec_resolves_scale_fraction_and_intersection() {
        let colors = MeterTargetColors {
            zone: 0x5c421e,
            zone_active: 0x8b6023,
            threshold_line: 0xbd8029,
            hit: 0xf4ae35,
            intersection: 0xfff4c2,
        };
        let spec = MeterTargetSpec {
            target_db: -6.0,
            colors,
        };
        let below = spec.resolve_60db_amplitude(0.25).unwrap();
        assert!((below.threshold_fraction - 0.9).abs() < 1e-6);
        assert!(!below.intersecting);

        let exact_hit = spec
            .resolve_60db_amplitude(10_f32.powf(-6.0 / 20.0))
            .unwrap();
        assert!(exact_hit.intersecting);

        let above_hit = spec.resolve_60db_amplitude(0.8).unwrap();
        assert!(above_hit.intersecting);

        assert!(!spec.intersects_amplitude(0.0));
        assert!(!spec.intersects_amplitude(f32::NAN));
        assert!(!spec.intersects_amplitude(-1.0));
        assert!(
            MeterTargetSpec {
                target_db: f32::NAN,
                colors,
            }
            .resolve_60db_amplitude(0.8)
            .is_none()
        );
    }

    #[test]
    fn meter_selector_element_ids_never_collide_across_tags_and_channels() {
        use crate::meter_clip::{CLIP_DIV_ID_TAG, CLIP_LATCH_STATE_TAG};
        let base: SharedString = "meter".into();
        let mut seen = std::collections::HashSet::new();
        for selector in [
            super::MeterSelector::Plain(base.clone()),
            super::MeterSelector::Side(base.clone(), "left"),
            super::MeterSelector::Side(base.clone(), "right"),
            super::MeterSelector::Channel(base.clone(), 0),
            super::MeterSelector::Channel(base.clone(), 1),
            super::MeterSelector::Channel(base.clone(), 2),
            super::MeterSelector::Channel(base, 15),
        ] {
            for tag in [CLIP_LATCH_STATE_TAG, CLIP_DIV_ID_TAG] {
                assert!(seen.insert(selector.element_id(tag)));
            }
        }
    }
}
