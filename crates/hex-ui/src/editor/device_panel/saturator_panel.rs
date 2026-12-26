//! Saturator transfer and level controls, with a fixed Waveshaper bank and tone strip.
use super::modulators::live_shape;
use super::{
    ControlPresentation, ControlText, DeviceControlIdentity, EditorView, ParameterKey,
    effect_preview, effective_parameter_value, numeric_display::NumericDisplayCodec,
    parameter_control_with_presentation,
};
use crate::theme;
use gpui::{Context, Div, ElementId, Stateful, div, prelude::*, px, rgb};
use hex_devices::device_previews::SaturatorTransferCurve;
use hex_devices::device_view::{NativeDeviceClass, NativeDeviceView};
use hex_devices::saturator::parameter::{
    BASE, COLOR, COLOR_DEPTH, COLOR_FREQ, COLOR_WIDTH, CURVE, DC_FILTER, DRIVE, DRY_WET as WET,
    OUTPUT, SOFT_CLIP_OUT, WS_CURVE, WS_DAMP, WS_DEPTH, WS_DRIVE, WS_LIN, WS_PERIOD,
};
use hex_lattice_contract::{NativeDeviceState, ParameterId, ParameterValue};
use hex_project::DeviceId;

pub(super) const FRAME_WIDTH: f32 = crate::device_composition::SATURATOR_FRAME_WIDTH;
const WAVESHAPER: ParameterValue = ParameterValue::Choice(7);
const WAVESHAPER_WIDTH: f32 = 110.0;
const PARAMETERS: [ParameterId; 11] = [
    DRIVE,
    OUTPUT,
    WET,
    CURVE,
    SOFT_CLIP_OUT,
    WS_DRIVE,
    WS_CURVE,
    WS_DEPTH,
    WS_LIN,
    WS_DAMP,
    WS_PERIOD,
];

pub(super) type PreviewCache = effect_preview::PreviewCache<SaturatorTransferCurve, 11>;

#[cfg(all(test, feature = "ui-test-support"))]
pub(super) fn cached_curve(view: &EditorView, device: DeviceId) -> Option<&SaturatorTransferCurve> {
    view.device_panel
        .saturator_previews
        .get(&device)?
        .ok_curve()
}

fn preview(
    view: &mut EditorView,
    device: DeviceId,
    state: &NativeDeviceState,
    device_view: &NativeDeviceView,
) -> Result<SaturatorTransferCurve, String> {
    effect_preview::resolve(
        view,
        effect_preview::PreviewQuery {
            device,
            state,
            device_view,
            parameters: PARAMETERS,
            missing_error: "missing saturator parameter",
            extra: (),
        },
        |view| &mut view.device_panel.saturator_previews,
        |draft| {
            hex_devices::device_previews::native_saturator_transfer_curve(draft)
                .map_err(|error| error.to_string())
        },
    )
}

fn display_codec(id: ParameterId) -> Option<NumericDisplayCodec> {
    if id == COLOR_FREQ {
        Some(NumericDisplayCodec::Hertz)
    } else if [
        WET,
        COLOR_WIDTH,
        WS_DRIVE,
        WS_CURVE,
        WS_DEPTH,
        WS_LIN,
        WS_DAMP,
        WS_PERIOD,
    ]
    .contains(&id)
    {
        Some(NumericDisplayCodec::Percent)
    } else {
        None
    }
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    state: &NativeDeviceState,
    device_view: &NativeDeviceView,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let curve = preview(view, device, state, device_view);
    let live = live_shape::overlay(
        view,
        cx,
        live_shape::Subject::effect(device, &device_view.parameters),
        |state| {
            let curve =
                hex_devices::device_previews::native_saturator_transfer_curve(state).ok()?;
            Some(live_shape::Shape::curve(curve.points))
        },
    );
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: device_view.type_id,
    };
    let parameter = |id| {
        device_view
            .parameters
            .iter()
            .find(|p| p.descriptor.id == id)
    };
    let waveshaper_selected = parameter(CURVE).is_some_and(|curve| {
        effective_parameter_value(
            view,
            ParameterKey {
                device,
                parameter: CURVE,
            },
            curve.value,
        ) == WAVESHAPER
    });
    let mut control = |id, presentation, label: Option<&'static str>| match parameter(id) {
        Some(parameter) => parameter_control_with_presentation(
            view,
            cx,
            device,
            identity,
            parameter,
            presentation,
            ControlText {
                label,
                codec: display_codec(id),
            },
        ),
        None => div().child(theme::text("unsupported")),
    };

    let chooser = control(CURVE, ControlPresentation::CompactWideSelector, None);
    let drive = control(DRIVE, ControlPresentation::CompactDial, None);
    let output = control(OUTPUT, ControlPresentation::CompactDial, None);
    let wet = control(WET, ControlPresentation::CompactDial, Some("mix"));
    let soft_clip = control(
        SOFT_CLIP_OUT,
        ControlPresentation::CompactButton,
        Some("soft clip"),
    )
    .w(px(52.0));
    let dc_filter = control(DC_FILTER, ControlPresentation::CompactButton, Some("dc"));

    let color_toggle =
        control(COLOR, ControlPresentation::CompactButton, Some("color")).w(px(34.0));
    let base = control(BASE, ControlPresentation::WideMicroDial, None);
    let color_freq = control(COLOR_FREQ, ControlPresentation::WideMicroDial, Some("freq"));
    let color_width = control(COLOR_WIDTH, ControlPresentation::MicroDial, Some("width"));
    let color_depth = control(
        COLOR_DEPTH,
        ControlPresentation::WideMicroDial,
        Some("depth"),
    );

    let mut graph = div()
        .id(ElementId::Name(
            format!("saturator-transfer-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("saturator-transfer-{}", device.value()))
        .relative()
        .w_full()
        .flex_1()
        .min_h_0();
    let range = match curve {
        Ok(curve) => {
            if let Some(plot) = hex_widgets::curve_plot(
                curve.points,
                theme::device_style(active_theme, theme::DeviceStyleRole::Display),
                hex_widgets::CurvePlotGrid::Centered,
            ) {
                graph = graph.child(plot);
            }
            format!("in ±1 · out ±{:.2}", curve.output_peak)
        }
        Err(error) => {
            graph = graph.child(theme::text(format!("preview unavailable · {error}")));
            "".to_owned()
        }
    };
    let muted = theme::color_in(active_theme, theme::PaletteRole::Muted);
    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .h(px(14.0))
        .flex_shrink_0()
        .child(chooser)
        .child(soft_clip)
        .child(dc_filter);
    let range = div()
        .h(px(10.0))
        .flex_shrink_0()
        .text_size(px(8.0))
        .line_height(px(10.0))
        .text_color(rgb(muted))
        .child(theme::text(range));
    let main_dials = crate::device_composition::control_row(active_theme)
        .h(px(hex_widgets::COMPACT_DIAL_HEIGHT))
        .flex_shrink_0()
        .justify_between()
        .child(drive)
        .child(output)
        .child(wet);
    let main = crate::device_composition::rail_column()
        .flex_1()
        .h_full()
        .child(header)
        .child(crate::device_composition::plot(
            active_theme,
            graph.children(live),
        ))
        .child(range)
        .child(main_dials);

    // Keep the six amounts editable in every mode so settings can be prepared
    // without changing the sound or moving the controls under the pointer.
    let shaper_row = || {
        div().flex().items_center().justify_between().w(px(
            WAVESHAPER_WIDTH - 2.0 * hex_widgets::DEVICE_SECTION_INSET
        ))
    };
    let caption = shaper_row()
        .id(("saturator-waveshaper", device.value()))
        .tooltip(|_, cx| {
            cx.new(|_| super::super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Help,
                description: theme::text(
                    "choose waveshaper in the curve menu to hear these controls",
                ),
            })
            .into()
        })
        .h(px(14.0))
        .child(theme::text("waveshaper"))
        .child(if waveshaper_selected {
            div()
                .debug_selector(move || format!("saturator-waveshaper-active-{}", device.value()))
                .text_color(rgb(theme::device_style(
                    active_theme,
                    theme::DeviceStyleRole::Readout,
                )
                .text))
                .child(theme::text("active"))
        } else {
            div().text_color(rgb(muted)).child(theme::text("idle"))
        });
    let amounts = [
        (WS_DRIVE, "drive"),
        (WS_CURVE, "curve"),
        (WS_DEPTH, "depth"),
        (WS_LIN, "linear"),
        (WS_DAMP, "damp"),
        (WS_PERIOD, "period"),
    ]
    .map(|(id, label)| {
        shaper_row()
            .text_color(rgb(muted))
            .child(theme::text(label))
            .child(control(id, ControlPresentation::FilledSlider, Some(label)))
    });
    let waveshaper = crate::device_composition::compact_rail(
        active_theme,
        crate::device_composition::rail_column()
            .w(px(WAVESHAPER_WIDTH))
            .h_full()
            .items_center()
            .justify_between()
            .text_size(px(8.0))
            .line_height(px(12.0))
            .child(caption)
            .children(amounts),
    )
    .w(px(WAVESHAPER_WIDTH))
    .flex_shrink_0();
    let top = div()
        .flex()
        .flex_1()
        .min_h_0()
        .gap(px(4.0))
        .child(main)
        .child(waveshaper);

    // Base is an independent low shelf. Color only switches the other three controls.
    let tone = div()
        .flex()
        .items_center()
        .h(px(hex_widgets::MICRO_DIAL_HEIGHT + 4.0))
        .flex_shrink_0()
        .gap(px(4.0))
        .child(base)
        .child(
            crate::device_composition::control_row(active_theme)
                .h_full()
                .flex_1()
                .justify_between()
                .child(color_toggle)
                .child(color_freq)
                .child(color_width)
                .child(color_depth),
        );

    crate::device_composition::body(active_theme)
        .flex_col()
        .gap(px(4.0))
        .py(px(3.0))
        .child(top)
        .child(tone)
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
}
