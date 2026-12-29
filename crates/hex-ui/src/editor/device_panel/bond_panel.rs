//! Stereo bus compression, external detector controls and committed reduction.
mod meter;
use super::{
    ControlPresentation, ControlText, DeviceControlIdentity, EditorView, device_meter,
    numeric_display::NumericDisplayCodec, parameter_control_with_presentation,
};
use crate::theme;
use gpui::{Context, Div, ElementId, Stateful, div, prelude::*, px, rgb};
use hex_devices::bond::parameter::*;
use hex_engine::{NativeDeviceClass, NativeDeviceView};
use hex_lattice_contract::ParameterId;
use hex_project::Device;
pub(super) use meter::Meter;

pub(super) const FRAME_WIDTH: f32 = 532.;

fn codec(id: ParameterId) -> Option<NumericDisplayCodec> {
    use NumericDisplayCodec::*;
    Some(match id {
        FREQUENCY => Hertz,
        THRESHOLD | RANGE | MAKEUP | KEY_GAIN => Unscaled(" db"),
        MIX | BLEND => RatioAsPercent,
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
    let display = device_meter::bond_view(view, id, cx);
    let route = super::compressor_panel::sidechain::control(view, cx, id);
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: metadata.type_id,
    };
    let mut control = |key, label: Option<&'static str>| {
        let presentation = match key {
            RATIO | ATTACK | RELEASE | DIVISION | MODE => CompactSelector,
            SOFT | OVERSAMPLE | EXTERNAL | LISTEN | EQ => CompactButton,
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

    let timing = column(124.)
        .child(caption("compression"))
        .child(
            row()
                .child(control(THRESHOLD, Some("thresh")))
                .child(control(RANGE, None)),
        )
        .child(row().child(caption("ratio")).child(control(RATIO, None)))
        .child(row().child(caption("attack")).child(control(ATTACK, None)))
        .child(
            row()
                .child(caption("release"))
                .child(control(RELEASE, None)),
        )
        .child(
            row()
                .child(caption("division"))
                .child(control(DIVISION, None)),
        );
    let dial = div()
        .w_full()
        .h(px(134.))
        .flex()
        .flex_col()
        .debug_selector(move || format!("bond-meter-{}", id.value()))
        .child(crate::device_composition::plot(
            active,
            div().size_full().children(display),
        ));
    let level = column(210.).child(dial).child(
        row()
            .child(control(MAKEUP, None))
            .child(control(MIX, None))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(control(SOFT, Some("soft")))
                    .child(control(OVERSAMPLE, None)),
            ),
    );
    let detector = column(148.)
        .child(
            row()
                .child(caption("key"))
                .child(control(EXTERNAL, Some("ext")))
                .child(control(LISTEN, Some("listen"))),
        )
        .children(route.map(|route| route.w_full()))
        .child(
            row()
                .child(control(KEY_GAIN, None))
                .child(control(BLEND, None)),
        )
        .child(
            row()
                .child(control(EQ, Some("eq")))
                .child(control(MODE, None)),
        )
        .child(
            row()
                .child(control(FREQUENCY, Some("freq")))
                .child(control(Q, None)),
        );
    crate::device_composition::body(active)
        .justify_between()
        .child(timing)
        .child(level)
        .child(detector)
        .id(ElementId::Name(
            format!("device-body-{}", id.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", id.value()))
}
