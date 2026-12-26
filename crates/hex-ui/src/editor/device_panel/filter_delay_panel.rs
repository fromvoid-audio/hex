//! Rows compare the same setting across the left, summed and right input taps.
use super::*;
use hex_devices::filter_delay::parameter::*;
use numeric_display::NumericDisplayCodec as Codec;

mod display;

pub(super) const FRAME_WIDTH: f32 = 540.;

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    metadata: &NativeDeviceView,
    owner: hex_engine::ProcessorChainOwner,
) -> Stateful<Div> {
    use ControlPresentation::{BipolarSlider, CompactButton, FilledSlider};
    const TAP_WIDTH: f32 = 70.;
    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Layout);
    let spectrum = effect_spectrum::overlay(
        view,
        cx,
        hex_engine::PostNodeIdentity::new(owner, device.value(), metadata.type_id),
        effect_spectrum::Signals::Both,
    );
    let display = display::render(view, cx, device, metadata, spectrum);
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: metadata.type_id,
    };
    let mut control = |id, kind, label, codec| {
        let Some(p) = metadata.parameters.iter().find(|p| p.descriptor.id == id) else {
            return div().child(theme::text("unavailable"));
        };
        parameter_control_with_presentation(
            view,
            cx,
            device,
            identity,
            p,
            kind,
            ControlText { label, codec },
        )
    };
    let row = |label: &'static str| {
        div()
            .flex()
            .w_full()
            .items_center()
            .gap(px(4.))
            .child(div().w(px(56.)).child(theme::text(label)))
    };
    let header = row("input").children(
        [(L_ON, "left"), (C_ON, "l+r"), (R_ON, "right")]
            .map(|(id, label)| control(id, CompactButton, Some(label), None).w(px(TAP_WIDTH))),
    );
    let mut body = div()
        .flex()
        .w(px(278.))
        .h_full()
        .flex_col()
        .justify_between()
        .gap(px(2.))
        .text_size(px(10.))
        .text_color(rgb(style.muted))
        .child(header);
    for (label, ids, kind, codec) in [
        (
            "time",
            [L_TIME_MS, C_TIME_MS, R_TIME_MS],
            FilledSlider,
            Codec::Unscaled(" ms"),
        ),
        (
            "feedback",
            [L_FEEDBACK, C_FEEDBACK, R_FEEDBACK],
            FilledSlider,
            Codec::Percent,
        ),
        (
            "freq",
            [L_FILTER_FREQ, C_FILTER_FREQ, R_FILTER_FREQ],
            FilledSlider,
            Codec::Hertz,
        ),
        (
            "filter q",
            [L_FILTER_WIDTH, C_FILTER_WIDTH, R_FILTER_WIDTH],
            FilledSlider,
            Codec::Number,
        ),
        (
            "level",
            [L_VOLUME_DB, C_VOLUME_DB, R_VOLUME_DB],
            BipolarSlider,
            Codec::Unscaled(" db"),
        ),
        ("pan", [L_PAN, C_PAN, R_PAN], BipolarSlider, Codec::Balance),
    ] {
        body = body.child(
            row(label)
                .children(ids.map(|id| control(id, kind, None, Some(codec)).w(px(TAP_WIDTH)))),
        );
    }
    let controls = body.child(
        row("dry")
            .child(control(DRY_DB, BipolarSlider, None, Some(Codec::Unscaled(" db"))).flex_1()),
    );
    crate::device_composition::body(active)
        .min_w(px(FRAME_WIDTH))
        .gap(px(8.))
        .child(controls)
        .child(display)
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
}
