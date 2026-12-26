//! Shared dial artwork. Parameter laws remain in NumericSpec; this draws only
//! the validated normalized position supplied by the numeric control.
use crate::{ControlStyle, NumericScale};
use gpui::{Bounds, PathBuilder, Pixels, Window, point, px, rgb};

/// Micro dial tile metrics shared with native device layout owners.
pub const MICRO_DIAL_WIDTH: f32 = 58.0;
/// A micro dial with space for full frequency values and units.
pub const WIDE_MICRO_DIAL_WIDTH: f32 = 74.0;
pub const MICRO_DIAL_HEIGHT: f32 = 40.0;
pub const MICRO_DIAL_DIAMETER: f32 = 18.0;

/// Semantic rail orientation, independent of knob density or device identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DialLayout {
    /// Lower-right opening for the readout.
    #[default]
    ReadoutGap,
    /// Bottom-centered opening, for callers with a centered mixer-style rail.
    BottomGap,
    /// Bottom opening, center-up needle and a reset marker above the rail.
    /// The caller must supply a bipolar spec and its canonical neutral default.
    Pan,
    /// Symmetric 0–400% stereo field. The first quarter is mono to unity.
    StereoWidth,
}

impl DialLayout {
    /// Clockwise angle in radians at a normalized rail position.
    pub fn angle(self, position: f32) -> f32 {
        let position = position.clamp(0.0, 1.0);
        if self == Self::StereoWidth {
            // Return the right edge, also used by the modulation overlay.
            let width = position * 4.0;
            return self.start()
                + (width.min(1.0) + (width - 1.0).max(0.0) / 3.0) * std::f32::consts::FRAC_PI_4;
        }
        self.start() + position * SWEEP
    }

    fn start(self) -> f32 {
        match self {
            Self::StereoWidth => -std::f32::consts::FRAC_PI_2,
            Self::ReadoutGap => std::f32::consts::FRAC_PI_2,
            Self::BottomGap | Self::Pan => 3.0 * std::f32::consts::FRAC_PI_4,
        }
    }
}

// The dial arc starts at six o'clock and ends at three
// o'clock after a clockwise 270-degree sweep. The lower-right gap holds text.
#[cfg(test)]
const START: f32 = std::f32::consts::FRAC_PI_2;
const SWEEP: f32 = 3.0 * std::f32::consts::FRAC_PI_2;

#[cfg(test)]
fn angle(position: f32) -> f32 {
    START + position * SWEEP
}

#[derive(Clone, Copy)]
pub(crate) struct DialValue {
    position: f32,
    origin: f32,
    layout: DialLayout,
    rim_marker: bool,
}

impl DialValue {
    pub(crate) fn new(position: f32, scale: NumericScale, layout: DialLayout) -> Self {
        Self {
            position,
            layout,
            rim_marker: false,
            origin: if scale == NumericScale::Bipolar {
                0.5
            } else {
                0.0
            },
        }
    }

    /// Keep the center free for a graphic inside the rail.
    pub(crate) fn with_rim_marker(mut self) -> Self {
        self.rim_marker = true;
        self
    }

    fn angle(self, position: f32) -> f32 {
        self.layout.angle(position)
    }

    fn fill_angles(self) -> Option<(f32, f32)> {
        (self.position != self.origin).then(|| {
            (
                self.angle(self.origin.min(self.position)),
                self.angle(self.origin.max(self.position)),
            )
        })
    }
}

pub(crate) fn paint_dial(
    bounds: Bounds<Pixels>,
    size: f32,
    value: DialValue,
    enabled: bool,
    style: ControlStyle,
    window: &mut Window,
) {
    if value.layout == DialLayout::StereoWidth {
        paint_stereo_width(bounds, value, enabled, style, window);
        return;
    }
    let pan = value.layout == DialLayout::Pan;
    let center =
        bounds.origin + point(px(size / 2.0), px(size / 2.0 + if pan { 1.5 } else { 0.0 }));
    let radius = size / 2.0 - if pan { 3.5 } else { 1.5 };
    let polar = |angle: f32, radius: f32| {
        center + point(px(angle.cos() * radius), px(angle.sin() * radius))
    };
    let stroke_arc = |start: f32, end: f32, width: f32, window: &mut Window, color| {
        let mut arc = PathBuilder::stroke(px(width));
        arc.move_to(polar(start, radius));
        for step in 1..=48 {
            arc.line_to(polar(start + (end - start) * step as f32 / 48.0, radius));
        }
        if let Ok(path) = arc.build() {
            window.paint_path(path, rgb(color));
        }
    };
    stroke_arc(
        value.layout.start(),
        value.angle(1.0),
        1.8,
        window,
        if enabled {
            style.dial_rail
        } else {
            style.muted
        },
    );
    if enabled && let Some((start, end)) = value.fill_angles() {
        stroke_arc(start, end, 1.8, window, style.accent);
    }
    if pan {
        let mut marker = PathBuilder::fill();
        marker.move_to(bounds.origin + point(px(size / 2.0 - 2.5), px(0.5)));
        marker.line_to(bounds.origin + point(px(size / 2.0 + 2.5), px(0.5)));
        marker.line_to(bounds.origin + point(px(size / 2.0), px(3.5)));
        marker.close();
        if let Ok(path) = marker.build() {
            window.paint_path(path, rgb(if enabled { style.text } else { style.muted }));
        }
    }
    let mut needle = PathBuilder::stroke(px(1.5));
    let (inner, outer) = if value.rim_marker {
        (radius - 6.5, radius + 1.0)
    } else {
        (radius * 0.12, radius * 0.85)
    };
    needle.move_to(polar(value.angle(value.position), inner));
    needle.line_to(polar(value.angle(value.position), outer));
    if let Ok(path) = needle.build() {
        window.paint_path(path, rgb(if enabled { style.text } else { style.muted }));
    }
}

fn paint_stereo_width(
    bounds: Bounds<Pixels>,
    value: DialValue,
    enabled: bool,
    style: ControlStyle,
    window: &mut Window,
) {
    use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};
    let size = f32::from(bounds.size.width);
    let pivot = bounds.center() + point(px(0.0), px(size * 0.225));
    let radius = size * 0.475;
    let polar = |angle: f32, distance: f32| {
        pivot + point(px(angle.sin() * distance), px(-angle.cos() * distance))
    };
    let arc = |path: &mut PathBuilder, angle: f32| {
        for step in 1..=48 {
            path.line_to(polar(angle * (step as f32 / 24.0 - 1.0), radius));
        }
    };
    let mut rail = PathBuilder::stroke(px(1.6));
    rail.move_to(polar(-FRAC_PI_2, radius));
    arc(&mut rail, FRAC_PI_2);
    if let Ok(path) = rail.build() {
        window.paint_path(path, rgb(style.dial_rail));
    }
    let angle = value.angle(value.position) + FRAC_PI_2;
    let color = rgb(if enabled { style.accent } else { style.muted });
    if angle > 0.0 {
        let mut fill = PathBuilder::fill();
        fill.move_to(pivot);
        fill.line_to(polar(-angle, radius));
        arc(&mut fill, angle);
        fill.close();
        if let Ok(path) = fill.build() {
            window.paint_path(path, gpui::Hsla::from(color).opacity(0.14));
        }
    }
    let mut edges = PathBuilder::stroke(px(1.3));
    edges.move_to(pivot);
    edges.line_to(polar(-angle, radius));
    if angle > 0.0 {
        arc(&mut edges, angle);
        edges.line_to(pivot);
    }
    if let Ok(path) = edges.build() {
        window.paint_path(path, color);
    }
    let mut marks = PathBuilder::stroke(px(1.0));
    for angle in [-FRAC_PI_4, FRAC_PI_4] {
        marks.move_to(polar(angle, radius + 1.0));
        marks.line_to(polar(angle, radius + 3.0));
    }
    if let Ok(path) = marks.build() {
        window.paint_path(path, rgb(style.muted));
    }
    window.paint_quad(
        gpui::fill(
            Bounds::centered_at(pivot, gpui::size(px(2.5), px(2.5))),
            rgb(style.text),
        )
        .corner_radii(px(1.25)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NumericScale, NumericSpec};

    #[test]
    fn stereo_width_right_edge_opens_symmetrically_from_mono_through_unity() {
        use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};
        let rail = DialLayout::StereoWidth;
        assert_eq!(rail.angle(0.0), -FRAC_PI_2);
        assert_eq!(rail.angle(0.25), -FRAC_PI_4);
        assert_eq!(rail.angle(1.0), 0.0);
    }

    #[test]
    fn dial_amount_uses_parameter_normalization_and_lower_right_gap() {
        let log = NumericSpec::new(
            20.0,
            20_000.0,
            200.0,
            NumericScale::Logarithmic,
            0,
            None::<String>,
        )
        .expect("spec");
        let bipolar =
            NumericSpec::new(-100.0, 100.0, 0.0, NumericScale::Bipolar, 0, None::<String>)
                .expect("spec");
        assert_eq!(angle(log.to_normalized(20.0).expect("min") as f32), START);
        assert_eq!(
            angle(log.to_normalized(20_000.0).expect("max") as f32),
            START + SWEEP
        );
        let middle = log
            .to_normalized((20.0_f64 * 20_000.0).sqrt())
            .expect("mid");
        assert!((angle(middle as f32) - (START + SWEEP / 2.0)).abs() < 1e-6);
        assert_eq!(
            angle(bipolar.to_normalized(0.0).expect("center") as f32),
            angle(0.5)
        );
        assert_eq!(
            DialValue::new(0.0, NumericScale::Linear, DialLayout::ReadoutGap).fill_angles(),
            None
        );
        assert_eq!(
            DialValue::new(1.0, NumericScale::Linear, DialLayout::ReadoutGap).fill_angles(),
            Some((START, START + SWEEP))
        );
        assert_eq!(
            DialValue::new(0.5, NumericScale::Logarithmic, DialLayout::ReadoutGap).fill_angles(),
            Some((START, angle(0.5)))
        );
        assert_eq!(
            DialValue::new(0.5, NumericScale::Bipolar, DialLayout::ReadoutGap).fill_angles(),
            None
        );
        assert_eq!(
            DialValue::new(0.0, NumericScale::Bipolar, DialLayout::ReadoutGap).fill_angles(),
            Some((START, angle(0.5)))
        );
        assert_eq!(
            DialValue::new(1.0, NumericScale::Bipolar, DialLayout::ReadoutGap).fill_angles(),
            Some((angle(0.5), angle(1.0)))
        );
        // Screen y grows downward: minimum points down, maximum points right.
        assert!(angle(0.0).cos().abs() < 1e-6);
        assert!((angle(0.0).sin() - 1.0).abs() < 1e-6);
        assert!((angle(1.0).cos() - 1.0).abs() < 1e-6);
        assert!(angle(1.0).sin().abs() < 1e-6);
    }
    #[test]
    fn pan_center_points_up_and_bottom_gap_stays_density_independent() {
        let pan = DialValue::new(0.5, NumericScale::Bipolar, DialLayout::Pan);
        assert!(pan.angle(0.5).cos().abs() < 1e-6);
        assert!((pan.angle(0.5).sin() + 1.0).abs() < 1e-6);
        assert!(pan.angle(0.0).cos() < 0.0 && pan.angle(0.0).sin() > 0.0);
        assert!(pan.angle(1.0).cos() > 0.0 && pan.angle(1.0).sin() > 0.0);
        assert_eq!(pan.fill_angles(), None);
        let send = DialValue::new(0.5, NumericScale::Linear, DialLayout::BottomGap);
        assert_eq!(send.angle(0.5), pan.angle(0.5));
        assert_eq!(
            send.fill_angles(),
            Some((DialLayout::BottomGap.start(), pan.angle(0.5)))
        );
    }
}
