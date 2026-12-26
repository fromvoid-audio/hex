//! Compact stereo Chorus panel using shared Lattice controls.
use super::modulators::live_shape::{self, Shape, Subject};
use super::{
    ControlPresentation, ControlText, DeviceControlIdentity, EditorView,
    numeric_display::NumericDisplayCodec, parameter_control_with_presentation,
};
use crate::theme;
use gpui::{Context, Div, ElementId, Stateful, div, prelude::*, px, rgb};
use hex_devices::chorus::parameter::{
    AMOUNT, DELAY_MS, DRY_WET, FEEDBACK, HPF_HZ, RATE, STEREO_WIDTH, WARMTH,
};
use hex_devices::device_previews::{ChorusPreview, native_chorus_preview as preview};
use hex_engine::{NativeDeviceClass, NativeDeviceView};
use hex_lattice_contract::ParameterId;
use hex_project::DeviceId;

pub(super) const FRAME_WIDTH: f32 = crate::device_composition::CHORUS_FRAME_WIDTH;

fn voice(p: &ChorusPreview, index: usize, floor: f32) -> [[f32; 2]; 129] {
    std::array::from_fn(|i| {
        [
            i as f32 / 128.,
            ((p.voices[index][i] - floor) / 14.).clamp(0., 1.),
        ]
    })
}

fn motion(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    metadata: &NativeDeviceView,
) -> Div {
    let active = theme::ActiveTheme::get(cx);
    let subject = Subject::effect(device, &metadata.parameters);
    let Some(p) = subject
        .displayed(view)
        .and_then(|state| preview(&state).ok())
    else {
        return div().flex_1().child(theme::text("preview unavailable"));
    };
    let floor = (p.delay_ms - 7.).max(0.);
    let mut style = theme::device_style(active, theme::DeviceStyleRole::Display);
    let [low, high] = p.range_ms;
    let mut display = div()
        .flex()
        .flex_col()
        .size_full()
        .px(px(4.))
        .text_size(px(10.))
        .text_color(rgb(style.muted))
        .debug_selector(move || format!("chorus-voices-{}", device.value()))
        .child(
            div()
                .flex()
                .justify_between()
                .child(theme::text("delay"))
                .child(theme::text(format!("{low:.1} – {high:.1} ms")))
                .child(theme::text("1 s")),
        );
    for (index, label, color) in [
        (0, "l", style.accent),
        (2, "r", active.color(theme::PaletteRole::WarmAccent)),
    ] {
        style.accent = color;
        let Some(plot) = hex_widgets::curve_plot(
            voice(&p, index, floor),
            style,
            hex_widgets::CurvePlotGrid::Centered,
        ) else {
            continue;
        };
        let mut lane = div()
            .relative()
            .flex_1()
            .h_full()
            .child(plot)
            .child(live_shape::reference(
                voice(&p, index + 1, floor),
                style.muted,
            ));
        for n in index..index + 2 {
            lane = lane.children(live_shape::overlay(view, cx, subject, move |state| {
                Some(Shape::curve(voice(&preview(state).ok()?, n, floor)))
            }));
        }
        display = display.child(
            div()
                .flex()
                .flex_1()
                .items_center()
                .child(
                    div()
                        .w(px(12.))
                        .text_color(rgb(color))
                        .child(theme::text(label)),
                )
                .child(lane),
        );
    }
    crate::device_composition::plot(active, display)
}

fn display_codec(id: ParameterId) -> Option<NumericDisplayCodec> {
    if id == HPF_HZ {
        Some(NumericDisplayCodec::Hertz)
    } else if id == DELAY_MS {
        Some(NumericDisplayCodec::Unscaled(" ms"))
    } else if [AMOUNT, FEEDBACK, STEREO_WIDTH, WARMTH, DRY_WET].contains(&id) {
        Some(NumericDisplayCodec::Percent)
    } else {
        None
    }
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let motion = motion(view, cx, device, device_view);
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: device_view.type_id,
    };
    let mut control = |id, label: Option<&'static str>| {
        device_view
            .parameters
            .iter()
            .find(|p| p.descriptor.id == id)
            .map(|parameter| {
                parameter_control_with_presentation(
                    view,
                    cx,
                    device,
                    identity,
                    parameter,
                    ControlPresentation::MicroDial,
                    ControlText {
                        label,
                        codec: display_codec(id),
                    },
                )
            })
            .unwrap_or_else(|| div().child(theme::text("unsupported")))
    };

    let row = || div().flex().items_center().justify_around().w_full();
    crate::device_composition::body(active_theme)
        .flex_col()
        .gap(px(4.))
        .child(motion)
        .child(
            row()
                .child(control(RATE, None))
                .child(control(AMOUNT, None))
                .child(control(DELAY_MS, None))
                .child(control(STEREO_WIDTH, None)),
        )
        .child(
            row()
                .child(control(FEEDBACK, Some("feedback")))
                .child(control(HPF_HZ, Some("high pass")))
                .child(control(WARMTH, None))
                .child(control(DRY_WET, Some("mix"))),
        )
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
}
