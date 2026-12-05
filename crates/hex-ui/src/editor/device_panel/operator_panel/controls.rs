//! Shared Operator panel control builders, value lookups, and waveform helpers.
use super::*;

pub(super) const FIELD_WIDTH: f32 = 46.0;

// Display order is independent of stable serialized parameter choices.
pub(in crate::editor::device_panel) fn choice_order(
    identity: DeviceControlIdentity,
    parameter: ParameterId,
    count: usize,
) -> Vec<u32> {
    if identity.type_id.as_str() == Ok("hex.instrument.operator")
        && (57..=60).contains(&parameter.value())
        && count == 23
    {
        vec![
            0, 5, 6, 7, 8, 9, 10, 11, 12, 13, 1, 14, 15, 16, 17, 18, 19, 20, 2, 3, 21, 22, 4,
        ]
    } else {
        (0..count as u32).collect()
    }
}

pub(super) fn waveform_cycle(choice: u32) -> Result<[[f32; 2]; 256], hex_engine::Invalid> {
    hex_devices::device_previews::native_operator_waveform_preview(choice)
        .map_err(|_| hex_engine::Invalid("could not prepare oscillator waveform preview"))
        .map(|samples| {
            std::array::from_fn(|index| {
                [
                    index as f32 / 255.0,
                    (samples[index] * 0.5 + 0.5).clamp(0.0, 1.0),
                ]
            })
        })
}

pub(super) fn detail_caption(label: &'static str) -> Div {
    hex_widgets::device_inline_caption(
        theme::text(label),
        crate::editor::device_panel::control_style(),
    )
    .h(px(7.0))
    .text_size(px(7.0))
    .line_height(px(7.0))
    .overflow_hidden()
}

pub(super) fn detail_field(
    device: DeviceId,
    parameter: ParameterId,
    label: &'static str,
    width: f32,
    control: Div,
) -> Stateful<Div> {
    let selector = format!("operator-field-{}-{}", device.value(), parameter.value());
    let caption_selector = format!("{selector}-label");
    let value_selector = format!("{selector}-value");
    div()
        .id(ElementId::Name(selector.clone().into()))
        .debug_selector(move || selector.clone())
        .w(px(width))
        .h(px(21.0))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(
            detail_caption(label)
                .id(ElementId::Name(caption_selector.clone().into()))
                .debug_selector(move || caption_selector.clone()),
        )
        // Constrain even long typed drafts to this field's own hit/paint bounds.
        .child(
            div()
                .id(ElementId::Name(value_selector.clone().into()))
                .debug_selector(move || value_selector.clone())
                .w_full()
                .h(px(14.0))
                .overflow_hidden()
                .child(control),
        )
}

#[allow(clippy::too_many_arguments)] // Keeps GPUI context, binding identity and presentation explicit.
pub(super) fn compact_control(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    parameters: &[NativeDeviceParameterView],
    parameter_id: ParameterId,
    presentation: ControlPresentation,
    label: Option<&'static str>,
) -> Div {
    compact_control_with_codec(
        view,
        cx,
        device,
        identity,
        parameters,
        parameter_id,
        presentation,
        label,
        None,
    )
}

#[allow(clippy::too_many_arguments)] // Keeps row context and the shared control binding explicit.
pub(super) fn shell_control(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    parameters: &[NativeDeviceParameterView],
    parameter_id: ParameterId,
    presentation: ControlPresentation,
    label: Option<&'static str>,
) -> Div {
    compact_control_with_codec(
        view,
        cx,
        device,
        identity,
        parameters,
        parameter_id,
        presentation,
        label,
        match label {
            Some("level") => {
                Some(crate::editor::device_panel::numeric_display::NumericDisplayCodec::AmplitudeDb)
            }
            Some("coarse") => {
                Some(crate::editor::device_panel::numeric_display::NumericDisplayCodec::Number)
            }
            Some("freq") => {
                Some(crate::editor::device_panel::numeric_display::NumericDisplayCodec::Hertz)
            }
            _ => None,
        },
    )
}

#[allow(clippy::too_many_arguments)] // Codec is an optional view-only layer on the same canonical binding.
pub(super) fn compact_control_with_codec(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    parameters: &[NativeDeviceParameterView],
    parameter_id: ParameterId,
    presentation: ControlPresentation,
    label: Option<&'static str>,
    codec: Option<crate::editor::device_panel::numeric_display::NumericDisplayCodec>,
) -> Div {
    let Some(parameter) = parameters
        .iter()
        .find(|parameter| parameter.descriptor.id == parameter_id)
    else {
        return div()
            .w(px(FIELD_WIDTH))
            .h(px(14.0))
            .text_size(px(7.0))
            .text_color(rgb(theme::color(theme::PaletteRole::Muted)))
            .child(theme::text("n/a"));
    };
    parameter_control_with_presentation(
        view,
        cx,
        device,
        identity,
        parameter,
        presentation,
        crate::editor::device_panel::ControlText { label, codec },
    )
    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

pub(super) fn value(
    view: &mut EditorView,
    device: DeviceId,
    parameters: &[NativeDeviceParameterView],
    parameter_id: ParameterId,
) -> Option<ParameterValue> {
    let parameter = parameters
        .iter()
        .find(|parameter| parameter.descriptor.id == parameter_id)?;
    Some(effective_parameter_value(
        view,
        ParameterKey {
            device,
            parameter: parameter_id,
        },
        parameter.value,
    ))
}

pub(in crate::editor::device_panel) fn display_style() -> hex_widgets::ControlStyle {
    theme::device_style(theme::DeviceStyleRole::Display)
}

pub(super) fn section_title(label: impl AsRef<str>) -> Div {
    hex_widgets::device_inline_caption(
        theme::text(label),
        crate::editor::device_panel::control_style(),
    )
}
