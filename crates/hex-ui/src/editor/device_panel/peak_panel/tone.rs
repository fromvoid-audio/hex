//! Keep the peak history in view while grouping controls by signal path.
use super::*;
use hex_widgets::DeviceSectionSurface;
use numeric_display::NumericDisplayCodec as Codec;

pub(super) fn render(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    metadata: &NativeDeviceView,
    panel: DeviceTypeId,
) -> Stateful<Div> {
    use ControlPresentation::{CenteredCompactDial as Dial, CompactButton, Standard, WideSegments};
    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Layout);
    let scope = device_meter::scope_view(view, device, cx);
    let wave = (panel == hex_devices::redux::REDUX_TYPE_ID)
        .then(|| crush::display(view, cx, device, metadata));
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
    let row = || div().flex().items_center().justify_between().w_full();
    let column = || div().flex().flex_col().items_center().justify_between();
    let section = || {
        hex_widgets::device_section(style, DeviceSectionSurface::Rail)
            .flex()
            .flex_col()
            .items_center()
            .justify_between()
    };
    let body = crate::device_composition::body(active)
        .min_w(px(width(metadata.type_id)))
        .items_center();
    let body = if panel == hex_devices::eq_three::EQ_THREE_TYPE_ID {
        use hex_devices::eq_three::{SPLIT, parameter::*};
        let split = metadata.parameters.iter().any(|entry| {
            entry.descriptor.id == SHAPE && entry.value == ParameterValue::Choice(SPLIT)
        });
        let db = Some(Codec::Unscaled(" db"));
        let segments = WideSegments { columns: 2 };
        let shape = control(SHAPE, segments, None, None);
        // Keep the gain targets fixed when the kill buttons appear.
        let bands = row().items_start().h(px(74.)).children(
            [(LOW, KILL_LOW), (MID, KILL_MID), (HIGH, KILL_HIGH)].map(|(gain, kill)| {
                column()
                    .h_full()
                    .child(control(gain, Dial, None, db))
                    .when(split, |band| {
                        band.child(control(kill, CompactButton, Some("kill"), None).w(px(64.)))
                    })
            }),
        );
        let main = column()
            .w(px(236.))
            .h_full()
            .py(px(4.))
            .child(shape)
            .children(scope)
            .child(bands);
        let tuning = column().justify_center().w_full().h(px(76.)).gap(px(5.));
        let tuning = if split {
            tuning
                .child(row().children(
                    [FREQ_LOW, FREQ_HIGH].map(|id| control(id, Dial, None, Some(Codec::Hertz))),
                ))
                .child(control(SLOPE, segments, None, None).w(px(136.)))
        } else {
            tuning.child(control(MID_FREQ, Dial, None, Some(Codec::Hertz)))
        };
        let side = section()
            .w(px(150.))
            .h_full()
            .py(px(6.))
            .child(tuning)
            .child(control(HIGH_PASS, Standard, None, None))
            .child(control(OUTPUT_GAIN, Dial, Some("output"), db));
        body.justify_around().child(main).child(side)
    } else {
        use hex_devices::redux::parameter::*;
        let graphs = column()
            .w(px(236.))
            .h_full()
            .gap(px(5.))
            .children(wave)
            .children(scope);
        let groups = [
            (RATE, Codec::Hertz, JITTER, PRE_FILTER),
            (BITS, Codec::Unscaled(" bit"), SHAPE, POST_FILTER),
        ]
        .map(|(id, codec, amount, filter)| {
            section()
                .w_full()
                .h(px(81.))
                .py(px(2.))
                .child(
                    row()
                        .child(control(id, Dial, None, Some(codec)))
                        .child(control(amount, Dial, None, Some(Codec::Percent))),
                )
                .child(control(filter, Standard, None, None))
        });
        let mix = row()
            .text_color(rgb(style.muted))
            .text_size(px(10.))
            .child(theme::text("dry/wet"))
            .child(
                control(
                    DRY_WET,
                    ControlPresentation::FilledSlider,
                    None,
                    Some(Codec::Percent),
                )
                .w(px(96.)),
            );
        let side = column()
            .w(px(154.))
            .h_full()
            .py(px(2.))
            .children(groups)
            .child(mix);
        body.justify_around().child(graphs).child(side)
    };
    body.id(ElementId::Name(
        format!("device-body-{}", device.value()).into(),
    ))
    .debug_selector(move || format!("device-body-{}", device.value()))
}
