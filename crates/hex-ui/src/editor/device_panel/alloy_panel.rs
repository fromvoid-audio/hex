//! Hit and listen positions on the projected resonator, beside two modal
//! spectra. Only the limit lamp reads audio telemetry.
mod field;
mod surface;
use super::modulators::live_shape::{self, Shape, Subject};
use super::{
    ControlPresentation, ControlText, DeviceControlIdentity, EditorView, device_meter,
    numeric_display::NumericDisplayCodec, parameter_control_with_presentation,
};
use crate::theme;
use gpui::{Context, Div, ElementId, Stateful, div, prelude::*, px, rgb};
use hex_devices::alloy::{self, Settings, parameter::*};
use hex_engine::{NativeDeviceClass, NativeDeviceView};
use hex_lattice_contract::ParameterId;
use hex_project::Device;

pub(super) const FRAME_WIDTH: f32 = 646.;

fn positions(settings: &Settings, sympathetic: bool) -> Vec<f32> {
    let count = [4, 8, 16][settings.quality as usize];
    let interval = if sympathetic { settings.interval } else { 0. };
    // Two octaves below the root through ten octaves above it. Keep the
    // horizontal scale fixed across quality, shape and interval changes.
    (0..count)
        .filter_map(|i| alloy::partial_ratio(settings, i))
        .map(|ratio| ((24. + interval + 12. * ratio.log2() as f32) / 144.).clamp(0., 1.))
        .collect()
}

fn mode_display(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    subject: Subject<'_>,
    settings: &Settings,
) -> Div {
    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Display);
    let device = subject.device();
    let rate = view
        .state
        .as_ref()
        .map_or(48_000, |state| state.project.sample_rate());
    let second_color = theme::color_in(active, theme::PaletteRole::WarmAccent);
    let response: Vec<_> = alloy::strike_response(settings, rate, rate / 60).collect();
    let mut lanes = div().flex().flex_col().w(px(78.)).h_full().gap(px(1.));
    for second in [false, true] {
        let color = if second { second_color } else { style.accent };
        let overlay = live_shape::overlay(view, cx, subject, move |state| {
            Some(Shape::Marks(positions(&alloy::decode(state).ok()?, second)))
        });
        let modes = positions(settings, second);
        let levels: Vec<_> = response
            .iter()
            .map(|mode| {
                let gain = if second { mode.secondary } else { mode.primary };
                (gain / 0.026).clamp(0., 1.).sqrt()
            })
            .collect();
        let lane = div()
            .relative()
            .flex_1()
            .h_full()
            .mx(px(3.))
            .child(
                gpui::canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        for (i, &x) in modes.iter().enumerate() {
                            let height =
                                px(2.) + (bounds.size.height - px(5.)).max(px(0.)) * levels[i];
                            let top = bounds.size.height - height - px(1.);
                            let width = px(if i == 0 { 2. } else { 1. });
                            let bar = gpui::Bounds::new(
                                gpui::point(
                                    bounds.left() + (bounds.size.width - width) * x,
                                    bounds.top() + top,
                                ),
                                gpui::size(width, height),
                            );
                            window.paint_quad(gpui::fill(bar, rgb(color)));
                        }
                    },
                )
                .size_full(),
            )
            .children(overlay);
        lanes = lanes.child(
            div()
                .flex()
                .items_center()
                .w_full()
                .flex_1()
                .child(
                    div()
                        .w(px(17.))
                        .text_center()
                        .text_color(rgb(color))
                        .text_size(px(10.))
                        .child(theme::text(if second { "b" } else { "a" })),
                )
                .child(lane.opacity(if second && settings.coupling == 0. {
                    0.32
                } else {
                    1.
                })),
        );
    }
    let position = |name, value: f32, color| {
        div()
            .text_size(px(10.))
            .line_height(px(12.))
            .text_color(rgb(color))
            .child(theme::text(format!("{name} {:.0}%", value * 100.)))
    };
    let display = div()
        .flex()
        .w_full()
        .h(px(74.))
        .gap(px(4.))
        .debug_selector(move || format!("alloy-modes-{}", device.value()))
        .child(field::Field {
            editor: cx.entity().downgrade(),
            generation: view.project_generation,
            device,
            settings: *settings,
            rate,
            hit: style.accent,
            listen: second_color,
        })
        .child(
            lanes
                .child(position("hit", settings.strike, style.accent))
                .child(position("listen", settings.pickup, second_color)),
        );
    crate::device_composition::plot(active, display)
}

fn codec(id: ParameterId) -> Option<NumericDisplayCodec> {
    use NumericDisplayCodec::*;
    Some(match id {
        FREQUENCY | CUTOFF | LFO_RATE => Hertz,
        DECAY => Seconds,
        TRANSPOSE | INTERVAL | BEND_RANGE | LFO_DEPTH => Unscaled(" st"),
        DETUNE | FINE => Unscaled(" ct"),
        OFFSET | PHASE => Unscaled("°"),
        SPIN => Unscaled(" hz"),
        GAIN => Unscaled(" db"),
        MATERIAL | BRIGHTNESS | GEOMETRY | STRIKE | PICKUP | COUPLING | MIX | BLEED | DAMPING
        | WIDTH => RatioAsPercent,
        _ => return None,
    })
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: &Device,
    metadata: &NativeDeviceView,
) -> Stateful<Div> {
    use ControlPresentation::*;
    let id = device.id();
    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Display);
    let subject = Subject::effect(id, &metadata.parameters);
    let settings = subject
        .displayed(view)
        .and_then(|state| alloy::decode(&state).ok())
        .unwrap_or_default();
    let display = mode_display(view, cx, subject, &settings);
    let limiting = device_meter::dynamics(view, device, Some(0)).is_some_and(|m| m.clipped);
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: metadata.type_id,
    };
    let mut control = |key, label: Option<&'static str>| {
        let presentation = match key {
            BODY | QUALITY | TRACKING | LFO_SHAPE => CompactWideSelector,
            DIVISION => CompactSelector,
            FILTER | LFO_SYNC => CompactButton,
            _ => MicroDial,
        };
        let Some(row) = metadata.parameters.iter().find(|p| p.descriptor.id == key) else {
            return div().child(theme::text("unavailable"));
        };
        parameter_control_with_presentation(
            view,
            cx,
            id,
            identity,
            row,
            presentation,
            ControlText {
                label,
                codec: codec(key),
            },
        )
    };
    let row = || div().flex().w_full().items_center().justify_between();
    let column = |w| {
        div()
            .flex()
            .flex_col()
            .w(px(w))
            .flex_shrink_0()
            .h_full()
            .py(px(2.))
            .items_center()
            .justify_between()
    };
    let caption = |s: &'static str| {
        div()
            .text_color(rgb(style.muted))
            .text_size(px(10.))
            .child(theme::text(s))
    };
    let body = column(244.)
        .child(
            row()
                .child(control(BODY, None))
                .child(control(QUALITY, None)),
        )
        .child(display)
        .child(
            row()
                .child(control(FREQUENCY, None))
                .child(control(DECAY, None))
                .child(control(
                    MATERIAL,
                    Some(if settings.body >= 5 {
                        "radius"
                    } else {
                        "material"
                    }),
                ))
                .child(control(GEOMETRY, None)),
        )
        .child(
            row()
                .child(control(STRIKE, None))
                .child(control(PICKUP, None))
                .child(control(BRIGHTNESS, None))
                .child(control(DISPERSION, Some("spread"))),
        );
    let tuning = column(120.)
        .child(
            row()
                .child(control(COUPLING, None))
                .child(control(INTERVAL, None)),
        )
        .child(
            row()
                .child(control(WIDTH, None))
                .child(control(DETUNE, None)),
        )
        .child(control(TRACKING, None))
        .child(
            row()
                .child(control(TRANSPOSE, Some("coarse")))
                .child(control(FINE, None)),
        )
        .child(
            row()
                .child(control(BEND_RANGE, None))
                .child(control(DAMPING, Some("damp"))),
        );
    let rate = if settings.lfo_sync {
        DIVISION
    } else {
        LFO_RATE
    };
    let motion = column(124.)
        .child(caption("pitch lfo"))
        .child(control(LFO_SHAPE, None))
        .child(
            row()
                .h(px(40.))
                .child(control(LFO_SYNC, None))
                .child(control(rate, None)),
        )
        .child(
            row()
                .child(control(LFO_DEPTH, None))
                .child(control(SPIN, None).opacity(if settings.lfo_sync { 0.5 } else { 1. })),
        )
        .child(
            row()
                .child(control(PHASE, None))
                .child(control(OFFSET, None)),
        );
    let lamp = div()
        .text_size(px(10.))
        .text_color(rgb(if limiting {
            theme::meter_colors(active).clipping
        } else {
            style.muted
        }))
        .child(theme::text(if limiting { "• limit" } else { "limit" }));
    let output = column(120.)
        .child(row().child(control(FILTER, None)).child(lamp))
        .child(
            row()
                .child(control(CUTOFF, None))
                .child(control(BANDWIDTH, Some("band"))),
        )
        .child(control(BLEED, None))
        .child(
            row()
                .child(control(GAIN, Some("gain")))
                .child(control(MIX, None)),
        );
    crate::device_composition::body(active)
        .justify_between()
        .child(body)
        .child(tuning)
        .child(motion)
        .child(output)
        .id(ElementId::Name(
            format!("device-body-{}", id.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", id.value()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn coupled_body_moves_by_one_octave_without_moving_the_primary() {
        let mut settings = Settings::default();
        for (quality, count) in [4, 8, 16].into_iter().enumerate() {
            settings.quality = quality as u32;
            for body in 0..7 {
                settings.body = body;
                settings.interval = 0.;
                let first = positions(&settings, false);
                assert_eq!(first.len(), count);
                assert_eq!(first, positions(&settings, true));
                settings.interval = 12.;
                assert_eq!(first, positions(&settings, false));
                for (a, b) in first.iter().zip(positions(&settings, true)) {
                    assert!((b - a - 1. / 12.).abs() < 1e-6);
                }
            }
        }
    }
}
