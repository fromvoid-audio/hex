//! Compare the stage transfer curves with the shared input and output history.
use super::modulators::live_shape;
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

const STAGE: f32 = 164.;
const SHARED: f32 = 264.;
const GAP: f32 = 4.;
pub(super) const FRAME_WIDTH: f32 = SHARED
    + 3. * (STAGE + GAP)
    + 2. * (hex_widgets::DEVICE_BODY_INSET + hex_widgets::DEVICE_FRAME_BORDER_WIDTH);

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Stateful<Div> {
    use super::numeric_display::NumericDisplayCodec::{Hertz, Percent};
    use ControlPresentation::{BipolarSlider, CompactDial, CompactSelector, FilledSlider};

    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Display);
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: device_view.type_id,
    };
    let lives = [13, 23, 33].map(|n| {
        live_shape::overlay(
            view,
            cx,
            live_shape::Subject::effect(device, &device_view.parameters),
            move |state| {
                let value = |id| {
                    live_shape::float(
                        state,
                        NativeDeviceClass::Effect,
                        ParameterId::from_static(id),
                    )
                };
                let drive = value(3)? + value(n + 3)?;
                hex_devices::kiln::transfer_curve(value(n)? as u32, drive, value(n + 4)?)
                    .map(live_shape::Shape::curve)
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
    let listen = value(2);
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
        hex_widgets::curve_plot(points, style, hex_widgets::CurvePlotGrid::Centered)
    });
    let titles = match routing {
        Some(ParameterValue::Choice(0)) => ["a · low", "b · mid", "c · high"],
        Some(ParameterValue::Choice(3)) => ["a · mid", "b · side", "c · sum"],
        Some(ParameterValue::Choice(4)) => ["a · input", "b · output", "c · return"],
        Some(ParameterValue::Choice(5)) => ["a · single", "b · idle", "c · idle"],
        _ => ["stage a", "stage b", "stage c"],
    };
    let scope = super::device_meter::scope_view(view, device, cx);
    let caption = |label: &'static str| {
        div()
            .text_size(px(9.))
            .line_height(px(10.))
            .h(px(10.))
            .text_color(rgb(style.muted))
            .child(theme::text(label))
    };
    let column = || {
        rail_column()
            .h_full()
            .items_center()
            .gap_0()
            .justify_between()
    };
    let row = || div().flex().w_full().items_center().justify_around();
    let mut field = |id: u32, label: Option<&'static str>, presentation, codec| {
        let Some(parameter) = device_view
            .parameters
            .iter()
            .find(|p| p.descriptor.id.value() == id)
        else {
            return div().child(theme::text("unsupported"));
        };
        let widget = parameter_control_with_presentation(
            view,
            cx,
            device,
            identity,
            parameter,
            presentation,
            ControlText { label, codec },
        );
        match label {
            Some(label) if presentation != CompactDial => div()
                .flex()
                .flex_col()
                .items_center()
                .w(px(64.))
                .child(caption(label))
                .child(widget),
            _ => widget,
        }
    };
    let shared = column()
        .children(scope)
        .child(
            row()
                .child(field(1, Some("routing"), CompactSelector, None))
                .child(field(4, Some("low split"), FilledSlider, Some(Hertz)))
                .child(field(5, Some("high split"), FilledSlider, Some(Hertz)))
                .child(field(3, Some("drive"), BipolarSlider, None)),
        )
        .child(
            row()
                .child(field(7, Some("feedback"), BipolarSlider, None))
                .child(field(8, Some("tune"), FilledSlider, Some(Hertz)))
                .child(field(9, Some("damping"), FilledSlider, Some(Hertz)))
                .child(field(6, Some("release"), FilledSlider, None)),
        )
        .child(
            row()
                .child(field(2, Some("listen"), CompactSelector, None))
                .child(field(10, Some("compress"), FilledSlider, Some(Percent)))
                .child(field(11, Some("mix"), FilledSlider, Some(Percent)))
                .child(field(12, Some("output"), BipolarSlider, None)),
        );
    let mut panel = crate::device_composition::body(active)
        .gap(px(GAP))
        .py(px(2.))
        .child(dense_rail(active, shared).w(px(SHARED)).flex_shrink_0());
    for (i, ((title, curve), live)) in titles.into_iter().zip(curves).zip(lives).enumerate() {
        let n = 13 + i as u32 * 10;
        let solo = listen == Some(ParameterValue::Choice(i as u32 + 1));
        let inactive = routing == Some(ParameterValue::Choice(5)) && i != 0;
        let graph = div()
            .w(px(94.))
            .h(px(82.))
            .relative()
            .debug_selector(move || format!("kiln-curve-{}-{i}", device.value()))
            .children(curve.map(|plot| plot.child(dry_reference(style.muted))))
            .children(live);
        let shaper = column()
            .w(px(64.))
            .child(
                caption(title)
                    .text_color(rgb(if solo { style.accent } else { style.text }))
                    .when(solo, |title| title.underline()),
            )
            .child(field(n, None, CompactSelector, None))
            .child(field(n + 3, Some("drive"), CompactDial, None));
        let stage = column()
            .child(row().h(px(82.)).child(graph).child(shaper))
            .child(
                row()
                    .child(field(n + 1, Some("filter"), CompactSelector, None))
                    .child(field(n + 2, Some("key"), CompactSelector, None)),
            )
            .child(
                row()
                    .child(field(n + 6, Some("cutoff"), FilledSlider, Some(Hertz)))
                    .child(field(n + 5, Some("motion"), BipolarSlider, None)),
            )
            .child(
                row()
                    .child(field(n + 7, Some("reso"), FilledSlider, Some(Percent)))
                    .child(field(n + 4, Some("bias"), BipolarSlider, None)),
            )
            .child(
                row()
                    .child(field(n + 8, Some("mix"), FilledSlider, Some(Percent)))
                    .child(field(n + 9, Some("level"), BipolarSlider, None)),
            )
            .when(inactive, |stage| stage.opacity(0.55));
        panel = panel.child(dense_rail(active, stage).w(px(STAGE)).flex_shrink_0());
    }
    panel
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
}

/// Unity gain on the same ±1 axes as the stage transfer plot.
fn dry_reference(color: u32) -> Div {
    div().absolute().inset(px(1.)).opacity(0.45).child(
        gpui::canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let at = |t: f32| {
                    gpui::point(
                        bounds.left() + bounds.size.width * t,
                        bounds.bottom() - bounds.size.height * t,
                    )
                };
                let mut path = gpui::PathBuilder::stroke(px(0.8));
                for i in 0..16 {
                    path.move_to(at(i as f32 / 16.));
                    path.line_to(at((i as f32 + 0.5) / 16.));
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, rgb(color));
                }
            },
        )
        .size_full(),
    )
}
