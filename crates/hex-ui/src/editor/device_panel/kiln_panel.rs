//! Three matching stages with a shared routing strip and output strip.
use super::{
    ControlPresentation, ControlText, DeviceControlIdentity, EditorView, ParameterKey,
    effective_parameter_value, parameter_control_with_presentation,
};
use crate::{
    device_composition::{dense_rail, rail_column},
    theme,
};
use gpui::{Context, Div, ElementId, Stateful, div, prelude::*, px, rgb};
use hex_devices::device_view::{NativeDeviceClass, NativeDeviceView};
use hex_lattice_contract::{ParameterId, ParameterValue};
use hex_project::DeviceId;

const STAGE: f32 = 204.;
const STRIP: f32 = 128.;
pub(super) const FRAME_WIDTH: f32 = 3. * STAGE + 2. * STRIP + 24.;

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Stateful<Div> {
    let active = theme::ActiveTheme::get(cx);
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: device_view.type_id,
    };
    let lives = [13, 23, 33].map(|n| {
        super::modulators::live_shape::overlay(
            view,
            cx,
            super::modulators::live_shape::Subject::effect(device, &device_view.parameters),
            move |state| {
                let value = |id| {
                    super::modulators::live_shape::float(
                        state,
                        NativeDeviceClass::Effect,
                        ParameterId::from_static(id),
                    )
                };
                let drive = value(3)? + value(n + 3)?;
                hex_devices::kiln::transfer_curve(value(n)? as u32, drive, value(n + 4)?)
                    .map(super::modulators::live_shape::Shape::curve)
            },
        )
    });
    let mut value = |id: u32| {
        let parameter = ParameterId::from_static(id);
        device_view
            .parameters
            .iter()
            .find(|p| p.descriptor.id == parameter)
            .map(|p| effective_parameter_value(view, ParameterKey { device, parameter }, p.value))
    };
    let routing = value(1);
    let curves = [13, 23, 33].map(|n| {
        let (
            ParameterValue::Choice(kind),
            ParameterValue::Float(master),
            ParameterValue::Float(drive),
            ParameterValue::Float(bias),
        ) = (value(n)?, value(3)?, value(n + 3)?, value(n + 4)?)
        else {
            return None;
        };
        let points = hex_devices::kiln::transfer_curve(kind, master + drive, bias)?;
        hex_widgets::curve_plot(
            points,
            theme::device_style(active, theme::DeviceStyleRole::Display),
            hex_widgets::CurvePlotGrid::Centered,
        )
    });
    let titles = match routing {
        Some(ParameterValue::Choice(0)) => ["a · low", "b · mid", "c · high"],
        Some(ParameterValue::Choice(3)) => ["a · mid", "b · side", "c · sum"],
        Some(ParameterValue::Choice(4)) => ["a · input", "b · output", "c · feedback"],
        Some(ParameterValue::Choice(5)) => ["a · single", "b · inactive", "c · inactive"],
        _ => ["stage a", "stage b", "stage c"],
    };
    let mut control = |id: u32, label: Option<&'static str>| {
        let presentation = if label.is_some() {
            ControlPresentation::MicroDial
        } else if id <= 2 {
            ControlPresentation::CompactWideSelector
        } else {
            ControlPresentation::CompactSelector
        };
        device_view
            .parameters
            .iter()
            .find(|p| p.descriptor.id.value() == id)
            .map(|p| {
                parameter_control_with_presentation(
                    view,
                    cx,
                    device,
                    identity,
                    p,
                    presentation,
                    ControlText { label, codec: None },
                )
            })
            .unwrap_or_else(|| div().child(theme::text("unsupported")))
    };
    let caption = |s: &'static str| {
        div()
            .h(px(13.))
            .text_size(px(10.))
            .text_color(rgb(theme::color_in(active, theme::PaletteRole::Muted)))
            .child(theme::text(s))
    };
    let column = |s| {
        rail_column()
            .h_full()
            .items_center()
            .justify_between()
            .child(caption(s))
    };
    let row = || div().flex().w_full().items_center().justify_around();
    let input = column("routing")
        .child(control(1, None))
        .child(
            row()
                .child(control(4, Some("low hz")))
                .child(control(5, Some("hi hz"))),
        )
        .child(
            row()
                .child(control(3, Some("drive")))
                .child(control(6, Some("rel"))),
        )
        .child(
            row()
                .child(control(7, Some("feed")))
                .child(control(8, Some("tune"))),
        );
    let mut panel = crate::device_composition::body(active)
        .gap(px(4.))
        .py(px(3.))
        .child(dense_rail(active, input).w(px(STRIP)).flex_shrink_0());
    for (i, ((title, curve), live)) in titles.into_iter().zip(curves).zip(lives).enumerate() {
        let n = 13 + i as u32 * 10;
        let stage = column(title)
            .child(
                row()
                    .child(control(n, None))
                    .child(control(n + 1, None))
                    .child(control(n + 2, None)),
            )
            .child(
                row()
                    .child(control(n + 3, Some("drive")))
                    .child(control(n + 4, Some("bias")))
                    .child(control(n + 5, Some("motion"))),
            )
            .child(
                row()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .w(px(120.))
                            .child(
                                row()
                                    .child(control(n + 6, Some("cutoff")))
                                    .child(control(n + 7, Some("reso"))),
                            )
                            .child(
                                row()
                                    .child(control(n + 8, Some("mix")))
                                    .child(control(n + 9, Some("level"))),
                            ),
                    )
                    .child(
                        div()
                            .w(px(70.))
                            .h(px(74.))
                            .debug_selector(move || format!("kiln-curve-{}-{i}", device.value()))
                            .relative()
                            .children(curve)
                            .children(live),
                    ),
            );
        panel = panel.child(dense_rail(active, stage).w(px(STAGE)).flex_shrink_0());
    }
    let output = column("listen")
        .child(control(2, None))
        .child(
            row()
                .child(control(9, Some("damp")))
                .child(control(10, Some("comp"))),
        )
        .child(
            row()
                .child(control(11, Some("mix")))
                .child(control(12, Some("output"))),
        );
    panel
        .child(dense_rail(active, output).w(px(STRIP)).flex_shrink_0())
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
}
