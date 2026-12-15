//! Shared Operator panel control builders, value lookups, and waveform helpers.
use super::*;

pub(super) const FIELD_WIDTH: f32 = 46.0;

// Display order is independent of stable serialized parameter choices.
pub(in crate::editor::device_panel) fn choice_order(
    identity: DeviceControlIdentity,
    parameter: ParameterId,
    count: usize,
) -> Vec<u32> {
    if hex_devices::device_previews::is_operator(identity.type_id)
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

pub(super) fn detail_caption(theme: impl theme::ThemeSource, label: &'static str) -> Div {
    hex_widgets::device_inline_caption(
        theme::text(label),
        crate::editor::device_panel::control_style(theme),
    )
    .h(px(7.0))
    .text_size(px(7.0))
    .line_height(px(7.0))
    .overflow_hidden()
}

pub(super) fn detail_field(
    theme: impl theme::ThemeSource,
    device: DeviceId,
    parameter: ParameterId,
    label: &'static str,
    width: f32,
    control: Div,
) -> Stateful<Div> {
    let id_key = (device.value() << 16) ^ u64::from(parameter.value());
    div()
        .id(("operator-field", id_key))
        .debug_selector(move || format!("operator-field-{}-{}", device.value(), parameter.value()))
        .w(px(width))
        .h(px(21.0))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(
            detail_caption(theme, label)
                .id(("operator-field-label", id_key))
                .debug_selector(move || {
                    format!(
                        "operator-field-{}-{}-label",
                        device.value(),
                        parameter.value()
                    )
                }),
        )
        // Constrain even long typed drafts to this field's own hit/paint bounds.
        .child(
            div()
                .id(("operator-field-value", id_key))
                .debug_selector(move || {
                    format!(
                        "operator-field-{}-{}-value",
                        device.value(),
                        parameter.value()
                    )
                })
                .w_full()
                .h(px(14.0))
                .overflow_hidden()
                .child(control),
        )
}

/// Bound Operator device context shared across compact and shell parameter builders.
#[derive(Clone, Copy)]
pub(super) struct OperatorBinding<'a> {
    pub(super) device: DeviceId,
    pub(super) identity: DeviceControlIdentity,
    pub(super) parameters: &'a [NativeDeviceParameterView],
}

pub(super) fn compact_control(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    binding: OperatorBinding<'_>,
    parameter_id: ParameterId,
    presentation: ControlPresentation,
    label: Option<&'static str>,
) -> Div {
    compact_control_with_codec(
        view,
        cx,
        binding,
        parameter_id,
        presentation,
        ControlText { label, codec: None },
    )
}

pub(super) fn shell_control(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    binding: OperatorBinding<'_>,
    parameter_id: ParameterId,
    presentation: ControlPresentation,
    label: Option<&'static str>,
) -> Div {
    let codec = match label {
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
    };
    compact_control_with_codec(
        view,
        cx,
        binding,
        parameter_id,
        presentation,
        ControlText { label, codec },
    )
}

pub(super) fn compact_control_with_codec(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    binding: OperatorBinding<'_>,
    parameter_id: ParameterId,
    presentation: ControlPresentation,
    text: ControlText,
) -> Div {
    let Some(parameter) = binding
        .parameters
        .iter()
        .find(|parameter| parameter.descriptor.id == parameter_id)
    else {
        return div()
            .w(px(FIELD_WIDTH))
            .h(px(14.0))
            .text_size(px(7.0))
            .text_color(rgb(theme::color_in(&*cx, theme::PaletteRole::Muted)))
            .child(theme::text("n/a"));
    };
    parameter_control_with_presentation(
        view,
        cx,
        binding.device,
        binding.identity,
        parameter,
        presentation,
        text,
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

pub(in crate::editor::device_panel) fn display_style(
    theme: impl theme::ThemeSource,
) -> hex_widgets::ControlStyle {
    theme::device_style(theme, theme::DeviceStyleRole::Display)
}

pub(super) fn section_title(theme: impl theme::ThemeSource, label: impl AsRef<str>) -> Div {
    hex_widgets::device_inline_caption(
        theme::text(label),
        crate::editor::device_panel::control_style(theme),
    )
}
