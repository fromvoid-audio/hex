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
    spectrum: Option<Div>,
) -> Stateful<Div> {
    use ControlPresentation::{CenteredCompactDial as Dial, CompactButton, Standard, WideSegments};
    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Layout);
    let scope = device_meter::scope_view(view, device, cx);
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
            .children(spectrum)
            .child(shape)
            .child(bands);
        let mut tuning = row();
        if split {
            for id in [FREQ_LOW, FREQ_HIGH] {
                tuning = tuning.child(control(id, Dial, None, Some(Codec::Hertz)));
            }
        } else {
            tuning = tuning.child(control(MID_FREQ, Dial, None, Some(Codec::Hertz)));
        }
        let tuning = tuning.child(control(OUTPUT_GAIN, Dial, Some("output"), db));
        let switches = row()
            .child(control(HIGH_PASS, Standard, None, None))
            .when(split, |row| {
                row.child(control(SLOPE, segments, None, None).w(px(120.)))
            });
        let side = column()
            .w(px(236.))
            .h_full()
            .py(px(4.))
            .children(scope)
            .child(
                section()
                    .w_full()
                    .py(px(4.))
                    .gap(px(5.))
                    .child(tuning)
                    .child(switches),
            );
        body.justify_around().child(main).child(side)
    } else {
        use hex_devices::redux::parameter::*;
        let top = row()
            .children(scope)
            .child(control(DRY_WET, Dial, None, Some(Codec::Percent)));
        let groups = [
            (RATE, Codec::Hertz, JITTER, PRE_FILTER),
            (BITS, Codec::Unscaled(" bit"), SHAPE, POST_FILTER),
        ]
        .map(|(id, codec, amount, filter)| {
            section()
                .w(px(154.))
                .py(px(5.))
                .gap(px(6.))
                .child(
                    row()
                        .child(control(id, Dial, None, Some(codec)))
                        .child(control(amount, Dial, None, Some(Codec::Percent))),
                )
                .child(control(filter, Standard, None, None))
        });
        body.flex_col()
            .justify_around()
            .px(px(8.))
            .child(top)
            .child(row().children(groups))
    };
    body.id(ElementId::Name(
        format!("device-body-{}", device.value()).into(),
    ))
    .debug_selector(move || format!("device-body-{}", device.value()))
}
