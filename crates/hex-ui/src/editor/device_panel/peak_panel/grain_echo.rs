//! Keep timing beside the input/output history and the four grain controls
//! together. The free delay retains its position and value under sync.
use super::*;
use hex_devices::grain_echo::parameter::*;
use numeric_display::NumericDisplayCodec as Codec;

pub(super) fn render(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    metadata: &NativeDeviceView,
    identity: DeviceControlIdentity,
) -> Stateful<Div> {
    use ControlPresentation::{CenteredCompactDial as Dial, CompactSelector, FilledSlider};
    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Layout);
    let scope = device_meter::scope_view(view, device, cx);
    let mut control = |id, kind, codec| {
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
            ControlText { label: None, codec },
        )
    };
    let row = || div().flex().items_center().justify_between().w_full();
    let ms = Some(Codec::Unscaled(" ms"));
    let st = Some(Codec::Unscaled(" st"));
    let timing = hex_widgets::device_section(style, hex_widgets::DeviceSectionSurface::Rail)
        .flex()
        .flex_col()
        .items_center()
        .justify_between()
        .w(px(90.))
        .h(px(78.))
        .child(theme::text("grid"))
        .child(control(GRID, CompactSelector, None).w(px(76.)))
        .child(theme::text("time"))
        .child(control(TIME, FilledSlider, ms).w(px(76.)));
    let grains = row().justify_around().children(
        [(SIZE, ms), (PITCH, st), (SCATTER, ms), (DRIFT, st)]
            .map(|(id, codec)| control(id, Dial, codec)),
    );
    let mut blend = |label: &'static str, id| {
        row()
            .w(px(160.))
            .child(theme::text(label))
            .child(control(id, FilledSlider, Some(Codec::Percent)).w(px(98.)))
    };
    crate::device_composition::body(active)
        .flex_col()
        .justify_between()
        .py(px(4.))
        .text_size(px(10.))
        .text_color(rgb(style.muted))
        .child(
            row()
                .justify_end()
                .gap(px(8.))
                .children(scope)
                .child(timing),
        )
        .child(grains)
        .child(
            row()
                .child(blend("spread", SPREAD))
                .child(blend("anchor", ANCHOR)),
        )
        .child(
            row()
                .child(blend("feedback", FEEDBACK))
                .child(blend("mix", MIX)),
        )
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
}
