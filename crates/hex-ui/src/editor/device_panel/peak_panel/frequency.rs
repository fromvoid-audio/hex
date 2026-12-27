//! Frequency markers describe the controls, even with no audio. Measured
//! spectra use the same horizontal axis and their own calibrated level scale.
mod sweep;

use super::*;
use gpui::{Hsla, PathBuilder, canvas, point};
use hex_devices::{eq_three, erosion, phaser_flanger};
use hex_lattice_contract::ParameterId;
use modulators::live_shape::{self, Shape, Subject};
use numeric_display::NumericDisplayCodec as Codec;

pub(super) const WIDTH: f32 = 492.;

pub(super) fn supports(panel: DeviceTypeId) -> bool {
    matches!(
        panel,
        eq_three::EQ_THREE_TYPE_ID
            | erosion::EROSION_TYPE_ID
            | phaser_flanger::PHASER_FLANGER_TYPE_ID
    )
}

pub(super) fn control_text(panel: DeviceTypeId, id: ParameterId) -> ControlText {
    use phaser_flanger::parameter::*;
    let codec = match (panel, id) {
        (erosion::EROSION_TYPE_ID, erosion::parameter::FREQUENCY)
        | (phaser_flanger::PHASER_FLANGER_TYPE_ID, CENTER_FREQ) => Some(Codec::Hertz),
        (erosion::EROSION_TYPE_ID, erosion::parameter::AMOUNT)
        | (phaser_flanger::PHASER_FLANGER_TYPE_ID, FEEDBACK | LFO_AMOUNT | DRY_WET) => {
            Some(Codec::Percent)
        }
        (phaser_flanger::PHASER_FLANGER_TYPE_ID, DELAY_MS) => Some(Codec::Unscaled(" ms")),
        (phaser_flanger::PHASER_FLANGER_TYPE_ID, LFO_PHASE) => Some(Codec::Unscaled(" deg")),
        _ => None,
    };
    ControlText { label: None, codec }
}

fn position(hz: f32) -> f32 {
    ((hz / 20.).log10() / 3.).clamp(0., 1.)
}

struct Guide {
    caption: &'static str,
    sweep: Option<[f32; 2]>,
    marks: Vec<f32>,
    curve: Vec<[f32; 2]>,
}

fn guide(state: &NativeDeviceState, rate: u32, include_curve: bool) -> Option<Guide> {
    let get = |id| live_shape::float(state, NativeDeviceClass::Effect, id);
    let cutoff = |hz: f32| position(hz.min(rate as f32 * 0.45));
    let mut sweep = None;
    let mut curve = Vec::new();
    let (caption, marks) = match state.type_id() {
        erosion::EROSION_TYPE_ID => {
            use erosion::parameter::*;
            if get(MODE)? != 2. {
                if include_curve {
                    curve = erosion::noise_response(state, rate).ok()??.into();
                }
                ("noise band", vec![cutoff(get(FREQUENCY)?)])
            } else {
                ("sine", vec![position(get(FREQUENCY)?)])
            }
        }
        phaser_flanger::PHASER_FLANGER_TYPE_ID => {
            use phaser_flanger::parameter::*;
            match get(MODE)? as u32 {
                0 => {
                    let center = get(CENTER_FREQ)?;
                    let ratio = (2.5 * get(LFO_AMOUNT)?).exp2();
                    let range = [cutoff(center / ratio), cutoff(center * ratio)];
                    sweep = Some(range);
                    ("sweep", vec![cutoff(center), range[0], range[1]])
                }
                mode => {
                    // Nominal comb spacing. The doubler adds ten milliseconds.
                    let delay = get(DELAY_MS)? + if mode == 2 { 10. } else { 0. };
                    let spacing = 1000. / delay;
                    let marks = (1..=24)
                        .map(|k| k as f32 * spacing)
                        .take_while(|&hz| hz <= 20_000.)
                        .map(position)
                        .collect();
                    ("spacing", marks)
                }
            }
        }
        eq_three::EQ_THREE_TYPE_ID => {
            use eq_three::parameter::*;
            if get(SHAPE)? as u32 == eq_three::SPLIT {
                let a = position(get(FREQ_LOW)?);
                let b = position(get(FREQ_HIGH)?);
                if include_curve {
                    for (start, end, gain, kill) in [
                        (0., a, LOW, KILL_LOW),
                        (a, b, MID, KILL_MID),
                        (b, 1., HIGH, KILL_HIGH),
                    ] {
                        let level = if get(kill)? > 0. {
                            0.
                        } else {
                            (0.5 + get(gain)? / 48.).clamp(0., 1.)
                        };
                        curve.extend([[start, level], [end, level]]);
                    }
                }
                ("band gains", vec![a, b])
            } else {
                if include_curve {
                    let hz: [f32; 129] =
                        std::array::from_fn(|i| 20. * 1000_f32.powf(i as f32 / 128.));
                    let n = hz.partition_point(|&h| h < rate as f32 * 0.5);
                    let gains = hex_engine::native_effect_frequency_response(state, rate, &hz[..n])
                        .ok()??;
                    curve = gains
                        .iter()
                        .enumerate()
                        .map(|(i, gain)| {
                            let db = 20. * gain[0].max(1e-6).log10();
                            [i as f32 / 128., (0.5 + db / 48.).clamp(0., 1.)]
                        })
                        .collect();
                }
                ("response", vec![position(get(MID_FREQ)?)])
            }
        }
        _ => return None,
    };
    Some(Guide {
        caption,
        sweep,
        marks,
        curve,
    })
}

pub(super) fn display(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    metadata: &NativeDeviceView,
    owner: hex_engine::ProcessorChainOwner,
) -> Div {
    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Display);
    let rate = view
        .state
        .as_ref()
        .map_or(48_000, |state| state.project.sample_rate());
    let subject = Subject::effect(device, &metadata.parameters);
    let Some(base) = subject
        .displayed(view)
        .and_then(|state| guide(&state, rate, true))
    else {
        return div().child(theme::text("preview unavailable"));
    };
    let caption = base.caption;
    let spectrum = effect_spectrum::overlay(
        view,
        cx,
        hex_engine::PostNodeIdentity::new(owner, device.value(), metadata.type_id),
        effect_spectrum::Signals::Both,
    );
    let area = || div().absolute().inset_0();
    let marks = live_shape::placed(view, cx, subject, area(), move |state| {
        Some(Shape::Marks(guide(state, rate, false)?.marks))
    });
    let curve = live_shape::placed(view, cx, subject, area(), move |state| {
        let points = guide(state, rate, true)?.curve;
        (!points.is_empty()).then(|| Shape::curve(points))
    });
    let motion = (hex_devices::effect_panel_type(metadata.type_id)
        == phaser_flanger::PHASER_FLANGER_TYPE_ID)
        .then(|| sweep::overlay(view, cx, device, metadata.type_id, rate));
    let graph = div()
        .relative()
        .flex_1()
        .mx(px(5.))
        .child(spectrum)
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| paint(bounds, &base, style, window),
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
        .children(marks)
        .children(curve)
        .children(motion);
    let content = div()
        .flex()
        .flex_col()
        .size_full()
        .gap(px(2.))
        .text_size(px(9.))
        .line_height(px(11.))
        .text_color(rgb(style.muted))
        .debug_selector(move || format!("band-guide-{}", device.value()))
        .child(effect_spectrum::legend(active))
        .child(graph)
        .child(
            div()
                .flex()
                .justify_between()
                .px(px(4.))
                .child(theme::text("20 hz"))
                .child(
                    div()
                        .text_color(rgb(style.accent))
                        .child(theme::text(caption)),
                )
                .child(theme::text("20 khz")),
        );
    div()
        .w(px(236.))
        .h(px(92.))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .child(crate::device_composition::plot(active, content))
}

fn paint(b: Bounds<Pixels>, guide: &Guide, style: ControlStyle, window: &mut Window) {
    let at = |x: f32, y: f32| point(b.left() + b.size.width * x, b.bottom() - b.size.height * y);
    let mut grid = PathBuilder::stroke(px(0.5));
    for x in [0., 1. / 3., 2. / 3., 1.] {
        grid.move_to(at(x, 0.));
        grid.line_to(at(x, 1.));
    }
    grid.move_to(at(0., 0.5));
    grid.line_to(at(1., 0.5));
    if let Ok(path) = grid.build() {
        window.paint_path(path, rgb(style.rail));
    }
    let accent = Hsla::from(rgb(style.accent));
    if let Some([lo, hi]) = guide.sweep
        && hi > lo
    {
        window.paint_quad(gpui::fill(
            Bounds::from_corners(at(lo, 1.), at(hi, 0.)),
            accent.opacity(0.14),
        ));
    }
    for (i, &x) in guide.marks.iter().enumerate() {
        let mut line = PathBuilder::stroke(px(if i == 0 { 1.6 } else { 1. }));
        line.move_to(at(x, 0.));
        line.line_to(at(x, 1.));
        if let Ok(path) = line.build() {
            window.paint_path(
                path,
                accent.opacity(if i == 0 || guide.marks.len() == 2 {
                    1.
                } else {
                    0.52
                }),
            );
        }
    }
    if let Some((&[x, y], rest)) = guide.curve.split_first() {
        let mut line = PathBuilder::stroke(px(1.6));
        line.move_to(at(x, y));
        for &[x, y] in rest {
            line.line_to(at(x, y));
        }
        if let Ok(path) = line.build() {
            window.paint_path(path, accent);
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use hex_engine::{
        default_native_device_state as default, patch_native_device_parameter as patch,
    };

    #[test]
    fn sweep_turns_into_mode_specific_comb_spacing() {
        use phaser_flanger::{PHASER_FLANGER_TYPE_ID, parameter::*};
        let state = default(PHASER_FLANGER_TYPE_ID).unwrap();
        let phaser = guide(&state, 48_000, true).unwrap();
        let [lo, hi] = phaser.sweep.unwrap();
        assert!(lo < position(800.) && position(800.) < hi);
        for (mode, spacing) in [(1, 400.), (2, 80.)] {
            let state = patch(&state, MODE, ParameterValue::Choice(mode)).unwrap();
            let comb = guide(&state, 48_000, true).unwrap();
            assert!(comb.sweep.is_none());
            assert_eq!(comb.marks[0], position(spacing));
            assert_eq!(comb.marks[1], position(2. * spacing));
        }
    }

    #[test]
    fn gentle_uses_the_response_and_split_shows_muted_bands() {
        use eq_three::{EQ_THREE_TYPE_ID, SPLIT, parameter::*};
        let state = default(EQ_THREE_TYPE_ID).unwrap();
        let boosted = patch(&state, MID, ParameterValue::Float(6.)).unwrap();
        let response = guide(&boosted, 48_000, true).unwrap();
        assert_eq!(response.marks, [position(1000.)]);
        assert!(response.curve.iter().any(|point| point[1] > 0.62));
        let split = patch(&state, SHAPE, ParameterValue::Choice(SPLIT)).unwrap();
        let killed = patch(&split, KILL_MID, ParameterValue::Bool(true)).unwrap();
        let bands = guide(&killed, 48_000, true).unwrap();
        assert_eq!(bands.marks.len(), 2);
        assert!(bands.marks[0] < bands.marks[1]);
        assert_eq!(bands.curve[2][1], 0.);
        assert_eq!(bands.curve[4][1], 0.5);
    }
}
