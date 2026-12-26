//! Rattle’s Drive dial. A fixed outer diamond fills inward with ten more
//! outlines as Drive increases. There is no free-running animation.
//! Gesture/recording/pending overrides win over the selected authored envelope
//! at the display playhead, then the ordinary base value. Public project queries
//! own interpolation; this panel neither schedules audio nor reads processor state.
use super::modulators::live_shape::{self, Diamond};
use super::{
    ControlPresentation, ControlText, DeviceControlIdentity, EditorView, ParameterKey,
    automation_tint, effective_parameter_value, numeric_display::NumericDisplayCodec,
    parameter_control_with_presentation,
};
use crate::theme;
use gpui::{Context, Div, ElementId, Stateful, canvas, div, prelude::*, px};
use hex_engine::{NativeDeviceClass, NativeDeviceView};
use hex_lattice_contract::{ParameterId, ParameterValue};
use hex_project::{BeatTime, Device};
use hex_widgets::{GRAPHIC_DIAL_DIAMETER, GRAPHIC_DIAL_WIDTH};

pub(super) const FRAME_WIDTH: f32 = crate::device_composition::RATTLE_FRAME_WIDTH;
const DRIVE: ParameterId = ParameterId::from_static(1);
const DIAMONDS: usize = 11;
const OUTER_RADIUS: f32 = 0.95;

#[derive(Clone, Copy)]
pub(super) struct PreviewCache {
    drive: f32,
    diamonds: [Diamond; DIAMONDS],
}

fn radii(drive: f32) -> Option<[f32; DIAMONDS]> {
    if !drive.is_finite() || !(0.0..=1.0).contains(&drive) {
        return None;
    }
    // Close the gaps slightly as the spiral fills, keeping its rim fixed.
    Some(std::array::from_fn(|index| {
        let depth = (DIAMONDS - 1 - index) as f32 / (DIAMONDS - 1) as f32;
        OUTER_RADIUS - depth * (0.87 - 0.12 * drive)
    }))
}

/// A logarithmic spiral keeps successive corners inside the previous outline.
/// Fade in one outline per tenth of the range, including fractional changes.
fn diamonds(drive: f32) -> Option<[Diamond; DIAMONDS]> {
    let radii = radii(drive)?;
    let visible = 1.0 + drive * (DIAMONDS - 1) as f32;
    Some(std::array::from_fn(|index| {
        let radius = radii[index];
        let angle = 0.8 * (OUTER_RADIUS / radius).ln();
        let (sin, cos) = angle.sin_cos();
        Diamond {
            corner: [radius * sin, -radius * cos],
            visibility: (visible - (DIAMONDS - 1 - index) as f32).clamp(0.0, 1.0),
        }
    }))
}

fn authored_target(
    device: &Device,
    beat: Option<BeatTime>,
    base: ParameterValue,
) -> ParameterValue {
    beat.and_then(|beat| {
        device
            .automation_lane(DRIVE)
            .filter(|lane| lane.is_reading())
            .and_then(|lane| lane.value_at(beat))
    })
    .map_or(base, |value| ParameterValue::Float(value.get()))
}

fn preview(view: &mut EditorView, device: &Device, base: ParameterValue) -> Option<PreviewCache> {
    let playing = view
        .audio_status()
        .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire));
    let beat = view.state.as_ref().filter(|_| !playing).and_then(|state| {
        state
            .project
            .tempo_map()
            .frame_to_beat(view.audible_cursor_position())
            .ok()
    });
    let value = effective_parameter_value(
        view,
        ParameterKey {
            device: device.id(),
            parameter: DRIVE,
        },
        authored_target(device, beat, base),
    );
    let ParameterValue::Float(drive) = value else {
        return None;
    };
    if let Some(cached) = view.device_panel.rattle_previews.get(&device.id())
        && cached.drive == drive
    {
        return Some(*cached);
    }
    let preview = PreviewCache {
        drive,
        diamonds: diamonds(drive)?,
    };
    view.device_panel
        .rattle_previews
        .insert(device.id(), preview);
    Some(preview)
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: &Device,
    device_view: &NativeDeviceView,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let id = device.id();
    let parameter = device_view
        .parameters
        .iter()
        .find(|p| p.descriptor.id == DRIVE);
    let preview = parameter.and_then(|p| preview(view, device, p.value));
    let mut body = crate::device_composition::body(active_theme)
        .flex_col()
        .p(px(4.0));
    if let (Some(parameter), Some(preview)) = (parameter, preview) {
        let color = automation_tint::graph_accent(
            active_theme,
            view,
            automation_tint::native_device(view, id, NativeDeviceClass::Effect).or(Some(device)),
            [DRIVE],
        )
        .unwrap_or_else(|| theme::color_in(active_theme, theme::PaletteRole::WarmAccent));
        let live = live_shape::placed(
            view,
            cx,
            live_shape::Subject::effect(id, &device_view.parameters),
            div().absolute().inset_0(),
            |state| {
                let drive = live_shape::float(state, NativeDeviceClass::Effect, DRIVE)?;
                Some(live_shape::Shape::Diamonds(diamonds(drive)?.to_vec()))
            },
        );
        // The artwork sits behind the shared numeric control. Its face keeps
        // the native drag, reset, mapping, automation and accessibility target.
        let inset = px((GRAPHIC_DIAL_WIDTH - GRAPHIC_DIAL_DIAMETER) * 0.5);
        let display = div()
            .debug_selector(move || format!("rattle-diamonds-{}", id.value()))
            .absolute()
            .left(inset)
            .top(inset)
            .size(px(GRAPHIC_DIAL_DIAMETER))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        live_shape::paint_diamonds(&preview.diamonds, bounds, color, window);
                    },
                )
                .absolute()
                .inset_0(),
            )
            .children(live);
        let drive = parameter_control_with_presentation(
            view,
            cx,
            id,
            DeviceControlIdentity {
                class: NativeDeviceClass::Effect,
                type_id: device_view.type_id,
            },
            parameter,
            ControlPresentation::GraphicDial,
            ControlText {
                label: Some("drive"),
                codec: Some(NumericDisplayCodec::Percent),
            },
        );
        let dial = div().relative().child(display).child(drive);
        body = body.child(
            crate::device_composition::plot(active_theme, dial)
                .items_center()
                .justify_center(),
        );
    } else {
        view.device_panel.rattle_previews.remove(&id);
        body = body.child(theme::text("rattle drive unavailable"));
    }
    body.id(ElementId::Name(
        format!("device-body-{}", id.value()).into(),
    ))
    .debug_selector(move || format!("device-body-{}", id.value()))
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(super) fn displayed(
    view: &EditorView,
    device: hex_project::DeviceId,
) -> Option<(f32, [Diamond; DIAMONDS])> {
    let preview = view.device_panel.rattle_previews.get(&device)?;
    Some((preview.drive, preview.diamonds))
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;

    #[test]
    fn outside_diamond_stays_fixed_as_the_spiral_fills_in() {
        let outer = diamonds(0.).unwrap()[DIAMONDS - 1];
        for step in 1..=100 {
            let points = diamonds(step as f32 / 100.).unwrap();
            assert_eq!(points[DIAMONDS - 1], outer, "rim moves at {step}%");
        }
    }

    #[test]
    fn drive_reveals_one_more_inner_outline_per_tenth_without_reversing() {
        let mut previous = [0.; DIAMONDS];
        for step in 0..=100 {
            let points = diamonds(step as f32 / 100.).unwrap();
            let visibility = points.map(|d| d.visibility);
            assert!(visibility.windows(2).all(|p| p[0] <= p[1]));
            for (old, new) in previous.iter().zip(visibility) {
                assert!(new >= *old);
            }
            let solid = visibility.iter().filter(|&&v| v == 1.).count();
            assert_eq!(solid, 1 + step / 10);
            let total: f32 = visibility.iter().sum();
            assert!((total - (1. + step as f32 / 10.)).abs() < 1e-5);
            previous = visibility;
        }
    }

    #[test]
    fn diamonds_wind_without_crossing_throughout_the_sweep() {
        for step in 0..=100 {
            let drive = step as f32 / 100.;
            let points = diamonds(drive).unwrap().map(|d| d.corner);
            for pair in points.windows(2) {
                let [[x, y], [u, v]] = [pair[0], pair[1]];
                // In the outer diamond's axes, every inner corner must be
                // strictly inside the edge between two consecutive vertices.
                let along = x * u + y * v;
                let across = x * v - y * u;
                assert!(along.abs() + across.abs() < u * u + v * v);
                assert!(across < 0., "inner corners lead the outside");
            }
        }
    }

    #[test]
    fn diamond_radii_stay_finite_ordered_and_tighten_at_full_drive() {
        let low = radii(0.0).unwrap();
        let high = radii(1.0).unwrap();
        for values in [low, high] {
            assert_eq!(values.len(), 11);
            assert!(values.iter().all(|v| v.is_finite() && *v > 0.0 && *v < 1.0));
            assert!(values.windows(2).all(|p| p[0] < p[1]));
            assert!(
                values[DIAMONDS - 1] > 0.9,
                "the outer diamond should still reach the dial at full Drive"
            );
        }
        assert!(
            low.windows(2)
                .zip(high.windows(2))
                .all(|(a, b)| a[1] - a[0] > b[1] - b[0])
        );
        for invalid in [f32::NAN, f32::INFINITY, -0.1, 1.1] {
            assert!(radii(invalid).is_none());
        }
    }
}
