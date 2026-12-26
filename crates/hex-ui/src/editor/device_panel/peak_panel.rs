//! Compact effects with a common input/output peak display. The two dynamics
//! processors also show a static characteristic while transport is stopped.
use super::*;
use hex_lattice_contract::DeviceTypeId;
use hex_widgets::CurvePlotGrid;

mod crush;
mod drum_bus;
mod frequency;
mod grain_echo;
mod tone;

pub(super) const WIDTH: f32 = 344.;

pub(super) fn width(kind: DeviceTypeId) -> f32 {
    if kind == hex_devices::drum_bus::TYPE_ID {
        drum_bus::WIDTH
    } else if frequency::supports(hex_devices::effect_panel_type(kind)) {
        frequency::WIDTH
    } else if hex_devices::effect_panel_type(kind) == hex_devices::redux::REDUX_TYPE_ID {
        408.
    } else {
        WIDTH
    }
}

/// Panels that already show the meter's history must not mount it again on hover.
pub(super) fn shows_history(kind: DeviceTypeId) -> bool {
    supports(kind) || hex_devices::effect_panel_type(kind) == hex_devices::kiln::KILN_TYPE_ID
}

pub(super) fn supports(kind: DeviceTypeId) -> bool {
    matches!(
        hex_devices::effect_panel_type(kind).as_str(),
        Ok("hex.drum-bus"
            | "hex.grain-echo"
            | "hex.transient-shaper"
            | "hex.clipper"
            | "hex.declick"
            | "hex.eq_three"
            | "hex.redux"
            | "hex.erosion"
            | "hex.phaser_flanger")
    )
}

/// Memoryless transfer at the clipping stage. Oversampling and reconstruction
/// are deliberately excluded from this static characteristic.
fn transfer(drive: f32, ceiling: f32) -> [[f32; 2]; 129] {
    let drive = 10_f32.powf(drive / 20.);
    let limit = 10_f32.powf(ceiling / 20.);
    std::array::from_fn(|i| {
        let x = i as f32 / 128.;
        let y = ((2. * x - 1.) * drive).clamp(-limit, limit);
        [x, 0.5 + 0.5 * y]
    })
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    metadata: &NativeDeviceView,
    owner: hex_engine::ProcessorChainOwner,
) -> Stateful<Div> {
    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Display);
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: metadata.type_id,
    };
    let panel = hex_devices::effect_panel_type(metadata.type_id);
    if panel == hex_devices::grain_echo::TYPE_ID {
        return grain_echo::render(view, cx, device, metadata, identity);
    }
    if metadata.type_id == hex_devices::drum_bus::TYPE_ID {
        return drum_bus::render(view, cx, device, metadata, identity);
    }
    let spectrum =
        frequency::supports(panel).then(|| frequency::display(view, cx, device, metadata, owner));
    if matches!(
        panel,
        hex_devices::eq_three::EQ_THREE_TYPE_ID | hex_devices::redux::REDUX_TYPE_ID
    ) {
        return tone::render(view, cx, device, metadata, panel, spectrum);
    }
    if !matches!(panel.as_str(), Ok("hex.clipper" | "hex.transient-shaper")) {
        let guided = spectrum.is_some();
        let parameters = &metadata.parameters;
        let count = parameters.len();
        let columns = if count <= 5 {
            count.max(1)
        } else {
            count.div_ceil(2)
        };
        let mut body = crate::device_composition::body(active)
            .min_w(px(width(metadata.type_id)))
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .items_center()
                    .children(spectrum)
                    .children(device_meter::scope_view(view, device, cx)),
            );
        for row in parameters.chunks(columns) {
            let controls = row.iter().map(|entry| {
                let mode = match entry.value {
                    ParameterValue::Float(_) if count <= 5 => ControlPresentation::CompactDial,
                    ParameterValue::Float(_) => ControlPresentation::MicroDial,
                    ParameterValue::Choice(_) => ControlPresentation::CompactSelector,
                    ParameterValue::Bool(_) => ControlPresentation::CompactButton,
                };
                let control = parameter_control_with_presentation(
                    view,
                    cx,
                    device,
                    identity,
                    entry,
                    mode,
                    frequency::control_text(panel, entry.descriptor.id),
                );
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(3.))
                    .w(px(if guided { 464. / columns as f32 } else { 64. }))
                    .when(matches!(entry.value, ParameterValue::Choice(_)), |cell| {
                        cell.child(
                            div()
                                .text_size(px(8.))
                                .text_color(rgb(style.muted))
                                .child(theme::text(entry.descriptor.label.as_str())),
                        )
                    })
                    .child(control)
            });
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(2.))
                    .children(controls),
            );
        }
        return body
            .id(ElementId::Name(
                format!("device-body-{}", device.value()).into(),
            ))
            .debug_selector(move || format!("device-body-{}", device.value()));
    }
    let mut rail = div()
        .flex()
        .flex_col()
        .justify_center()
        .items_center()
        .gap(px(8.))
        .h_full();
    let mut values = [0.; 2];
    for (value, entry) in values.iter_mut().zip(&metadata.parameters) {
        if let ParameterValue::Float(v) = effective_parameter_value(
            view,
            ParameterKey {
                device,
                parameter: entry.descriptor.id,
            },
            entry.value,
        ) {
            *value = v;
        }
        rail = rail.child(parameter_control_with_presentation(
            view,
            cx,
            device,
            identity,
            entry,
            ControlPresentation::CompactDial,
            ControlText::default(),
        ));
    }
    let [a, b] = values;
    let (label, detail, plot) = if panel.as_str() == Ok("hex.clipper") {
        (
            "clip transfer",
            format!("knee {:+.1} dbfs", b - a),
            hex_widgets::curve_plot(transfer(a, b), style, CurvePlotGrid::Centered),
        )
    } else {
        (
            "reference hit",
            "128 ms".to_owned(),
            hex_widgets::curve_plot(
                hex_devices::transient_shaper::reference_hit(a, b),
                style,
                CurvePlotGrid::Horizontal,
            ),
        )
    };
    let display = div()
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(4.))
        .h_full()
        .w(px(236.))
        .child(
            div()
                .flex()
                .justify_between()
                .text_color(rgb(style.muted))
                .text_size(px(9.))
                .child(theme::text(label))
                .child(theme::text(detail)),
        )
        .child(
            div()
                .debug_selector(move || format!("device-{}-characteristic", device.value()))
                .w_full()
                .h(px(78.))
                .children(plot),
        )
        .children(device_meter::scope_view(view, device, cx));
    crate::device_composition::body(active)
        .min_w(px(WIDTH))
        .justify_around()
        .child(rail)
        .child(display)
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clipping_is_symmetric_and_drive_moves_the_knee() {
        let clean = transfer(0., 0.);
        let driven = transfer(12., -6.);
        assert_eq!(clean[80], [0.625, 0.625]);
        assert_eq!(driven[64], [0.5, 0.5]);
        assert_eq!(driven[80], [0.625, driven[128][1]]);
        assert!((driven[0][1] + driven[128][1] - 1.).abs() < 1e-6);
        assert!((driven[128][1] - 0.75059).abs() < 0.0001);
    }
}
