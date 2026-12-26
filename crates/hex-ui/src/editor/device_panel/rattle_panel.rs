//! Rattle’s Drive dial. Eleven nested diamonds show the target value.
//! The traveling ripple follows the setting directly, with no free-running animation.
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

#[derive(Clone, Copy)]
pub(super) struct PreviewCache {
    drive: f32,
    diamonds: [Diamond; DIAMONDS],
}

fn diamonds(drive: f32) -> Option<[Diamond; DIAMONDS]> {
    use std::f32::consts::TAU;
    if !drive.is_finite() || !(0.0..=1.0).contains(&drive) {
        return None;
    }
    // Two waves move from the center to the rim over the full sweep. Fade
    // them at the stops so both endpoints resolve to straight-sided diamonds.
    let phase = TAU * 2.0 * drive;
    let strength = 4.0 * drive * (1.0 - drive);
    let pulse = phase.sin();
    let inner = 0.12 + 0.08 * drive + 0.06 * strength * pulse;
    let outer = 0.99 - 0.04 * drive;
    let sweep = TAU * 0.75 * drive;
    // Ease the twist while the sides pinch inward to keep the contours apart.
    let twist =
        drive * (1.25 - 0.58 * drive) * (1.0 - 0.33 * strength * (1.0 - (phase - 0.85).cos()));

    Some(std::array::from_fn(|index| {
        let depth = index as f32 / (DIAMONDS - 1) as f32;
        // Anchor the wave at both ends and delay the bend of the outer edges.
        let offset = 0.065 * strength * ((TAU * depth - phase).sin() + pulse);
        let radius = inner + (outer - inner) * (depth + offset);
        let angle = sweep + twist * (outer / radius).ln();
        let (sin, cos) = angle.sin_cos();
        Diamond {
            corner: [radius * sin, -radius * cos],
            weight: 0.5 + strength * (0.05 + 0.22 * (phase - 1.1 * depth).cos()),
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

    fn radii(drive: f32) -> Option<[f32; DIAMONDS]> {
        Some(diamonds(drive)?.map(|diamond| {
            let [x, y] = diamond.corner;
            x.hypot(y)
        }))
    }

    #[test]
    fn a_wave_bows_the_edges_and_moves_the_tightest_gap_outward() {
        let tightest_gap = |drive| {
            let radii = radii(drive).unwrap();
            radii
                .windows(2)
                .enumerate()
                .min_by(|(_, a), (_, b)| (a[1] - a[0]).total_cmp(&(b[1] - b[0])))
                .unwrap()
                .0
        };
        assert!(tightest_gap(0.35) < tightest_gap(0.5));
        assert!(tightest_gap(0.5) < tightest_gap(0.65));
        // The center has opened while the rim is still pinched.
        let wave = diamonds(0.4).unwrap();
        assert!(wave[0].weight > 0.5 && wave[DIAMONDS - 1].weight < 0.5);
        let radii = radii(0.5).unwrap();
        let gaps = radii.windows(2).map(|p| p[1] - p[0]);
        assert!(gaps.clone().fold(0., f32::max) > 1.8 * gaps.fold(1., f32::min));
    }

    #[test]
    fn diamonds_wind_without_crossing_throughout_the_sweep() {
        for step in 0..=100 {
            let drive = step as f32 / 100.;
            let points = diamonds(drive).unwrap();
            for pair in points.windows(2) {
                let [x, y] = pair[0].corner;
                let [u, v] = pair[1].corner;
                if step > 0 {
                    assert!(x * v - y * u < 0., "inner corners lead the outside");
                }
                // By symmetry, one edge covers the full contour. Sample it in
                // the outer diamond's axes, where the edge is a parabola.
                for sample in 0..=32 {
                    let t = sample as f32 / 32.;
                    let bend = 2. * pair[0].weight * t * (1. - t);
                    let a = (1. - t).powi(2) + bend;
                    let b = t * t + bend;
                    let (px, py) = (a * x - b * y, a * y + b * x);
                    let r2 = u * u + v * v;
                    let along = (px * u + py * v).abs() / r2;
                    let across = (px * v - py * u).abs() / r2;
                    let edge = 1. + (pair[1].weight - 0.5) * (1. - (along - across).powi(2));
                    assert!(along + across < edge, "crossing at {drive}");
                }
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
