//! GPUI body and read-only telemetry renderers for declarative package panels.

use super::super::{
    ControlPresentation, ControlText, DEVICE_FRAME_WIDTH, DeviceControlIdentity, EditorView,
    ParameterKey,
    actions::{ParameterControlStyle, parameter_control_with_label},
    control_style, effective_parameter_value,
    numeric_display::NumericDisplayCodec,
    parameter_rows,
};
use crate::theme;
use gpui::{Context, Div, ElementId, SharedString, Stateful, Window, div, prelude::*, px, rgb};
use hex_engine::{NativeDeviceParameterView, NativeDeviceView};
use hex_lattice_contract::package_ui::{
    MAX_PACKAGE_UI_FRAME_WIDTH, MIN_PACKAGE_UI_FRAME_WIDTH, PackageNumericFormat,
    PackagePresentationSnapshot, PackageUiCurvePlot, PackageUiEnvelopePlot,
    PackageUiHarmonicBarGraph, PackageUiItem, PackageUiMeter, PackageUiSchema,
    PackageUiWaveformRegion, PackageUiWidgetKind,
};
use hex_lattice_contract::{ParameterDescriptor, ParameterId};
use hex_project::DeviceId;

/// Compact validated width for a package panel, falling back to generic frame
/// width when no valid schema is present.
pub(in crate::editor) fn frame_width(schema: Option<&Result<PackageUiSchema, String>>) -> f32 {
    match schema {
        Some(Ok(schema)) if schema.frame_width.is_finite() => schema
            .frame_width
            .clamp(MIN_PACKAGE_UI_FRAME_WIDTH, MAX_PACKAGE_UI_FRAME_WIDTH),
        _ => DEVICE_FRAME_WIDTH,
    }
}

/// Read-only device view, schema, and optional telemetry snapshot for a package panel.
pub(in crate::editor) struct PackageRenderInput<'a> {
    pub(in crate::editor) device: DeviceId,
    pub(in crate::editor) identity: DeviceControlIdentity,
    pub(in crate::editor) device_view: &'a NativeDeviceView,
    pub(in crate::editor) schema: Result<&'a PackageUiSchema, &'a str>,
    pub(in crate::editor) snapshot: Option<&'a PackagePresentationSnapshot>,
}

/// Keep the host-owned key selector available even when a package omits its
/// layout or falls back to generic parameter rows.
pub(in crate::editor) fn with_sidechain(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
    body: Stateful<Div>,
) -> Stateful<Div> {
    if device_view.port_capabilities.has_sidechain_input()
        && let Some(control) = super::super::compressor_panel::sidechain::control(view, cx, device)
    {
        return div()
            .id(("keyed-device", device.value()))
            .flex()
            .flex_col()
            .size_full()
            .child(div().flex_1().min_h_0().child(body))
            .child(control);
    }
    body
}

/// Generic declarative body renderer with zero device type-ID special cases.
/// On schema parse/validation refusal, renders an explicit lowercase notice
/// above functional generic [`parameter_rows::body`] controls.
pub(in crate::editor) fn render_body(
    view: &mut EditorView,
    window: Option<&Window>,
    cx: &mut Context<EditorView>,
    input: PackageRenderInput<'_>,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let PackageRenderInput {
        device,
        identity,
        device_view,
        schema,
        snapshot,
    } = input;
    let descriptors: Vec<ParameterDescriptor> = device_view
        .parameters
        .iter()
        .map(|parameter| parameter.descriptor)
        .collect();
    let validated = match schema {
        Ok(schema) => schema
            .validate(&descriptors)
            .map(|()| schema)
            .map_err(|err| err.to_string()),
        Err(reason) => Err(reason.to_owned()),
    };

    let schema = match validated {
        Ok(schema) => schema,
        Err(reason) => {
            let notice = div()
                .w_full()
                .px(px(4.0))
                .py(px(2.0))
                .text_size(px(9.0))
                .text_color(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Muted,
                )))
                .debug_selector(move || format!("package-ui-fallback-{}", device.value()))
                .child(theme::text(format!(
                    "unsupported package ui · {reason} · generic controls"
                )));
            let fallback = parameter_rows::body(view, window, cx, device, identity, device_view);
            return div()
                .id(ElementId::Name(
                    format!("package-device-fallback-{}", device.value()).into(),
                ))
                .w_full()
                .h_full()
                .flex()
                .flex_col()
                .child(notice)
                .child(fallback);
        }
    };

    let find_parameter = |id: ParameterId| -> Option<&NativeDeviceParameterView> {
        device_view
            .parameters
            .iter()
            .find(|parameter| parameter.descriptor.id == id)
    };

    let mut sections_row = div()
        .flex()
        .h_full()
        .w_full()
        .gap(px(3.0))
        .p(px(hex_widgets::DEVICE_BODY_INSET));

    for (section_idx, section) in schema.sections.iter().enumerate() {
        let mut column = crate::device_composition::rail_column()
            .id((
                "package-section",
                device.value().wrapping_mul(31) + section_idx as u64,
            ))
            .debug_selector(move || format!("package-section-{}-{section_idx}", device.value()))
            .h_full()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(hex_widgets::device_caption(
                theme::text(section.heading.as_str()),
                control_style(active_theme),
            ));

        let mut grid = div()
            .flex()
            .flex_wrap()
            .gap(px(2.0))
            .items_center()
            .w_full();

        for item in &section.items {
            match item {
                PackageUiItem::Control(control) => {
                    if let Some(rule) = control.show_when {
                        let visible = find_parameter(rule.parameter_id).is_some_and(|param| {
                            let effective = effective_parameter_value(
                                view,
                                ParameterKey {
                                    device,
                                    parameter: rule.parameter_id,
                                },
                                param.value,
                            );
                            effective == rule.expected
                        });
                        if !visible {
                            continue;
                        }
                    }
                    let Some(parameter) = find_parameter(control.parameter_id) else {
                        continue;
                    };
                    let presentation = map_widget_presentation(control.widget);
                    let codec = map_numeric_codec(control.display_format);
                    let label_override = control.label.as_deref().map(theme::text);
                    let rendered = parameter_control_with_label(
                        view,
                        cx,
                        device,
                        identity,
                        parameter,
                        ParameterControlStyle {
                            presentation,
                            display: ControlText { label: None, codec },
                            label_override,
                        },
                    );
                    let rendered = if let Some(tooltip_text) = control.tooltip.as_deref() {
                        let description: SharedString = theme::text(tooltip_text);
                        div()
                            .id((
                                "package-control-tip",
                                device
                                    .value()
                                    .wrapping_mul(1024)
                                    .wrapping_add(u64::from(control.parameter_id.value())),
                            ))
                            .tooltip(move |_, cx| {
                                let description = description.clone();
                                cx.new(|_| crate::editor::transport::MiniTooltip {
                                    kind: crate::tooltips::Kind::Identification,
                                    description,
                                })
                                .into()
                            })
                            .child(rendered)
                            .into_any_element()
                    } else {
                        rendered.into_any_element()
                    };
                    grid = grid.child(rendered);
                }
                PackageUiItem::Meter(meter) if meter.meter_id == 1 => {
                    grid = grid.child(output_meter(view, device, device_view.type_id, meter, cx));
                }
                PackageUiItem::Meter(meter) => {
                    grid = grid.child(render_readonly_meter(active_theme, meter, snapshot));
                }
                PackageUiItem::CurvePlot(plot) => {
                    grid = grid.child(render_readonly_curve_plot(active_theme, plot, snapshot));
                }
                PackageUiItem::EnvelopePlot(env) => {
                    grid = grid.child(render_readonly_envelope_plot(active_theme, env));
                }
                PackageUiItem::HarmonicBarGraph(harm) => {
                    grid = grid.child(render_readonly_harmonic_bars(active_theme, harm));
                }
                PackageUiItem::WaveformRegion(region) => {
                    grid = grid.child(render_readonly_waveform_region(
                        active_theme,
                        region,
                        snapshot,
                    ));
                }
            }
        }
        column = column.child(grid);
        sections_row = sections_row.child(column);
    }

    let valid_snapshot = snapshot.filter(|snap| snap.validate().is_ok());
    let status_footer = valid_snapshot.and_then(|snap| {
        let mut parts = Vec::new();
        if let Some(voices) = snap.active_voices {
            parts.push(format!("voices {voices}"));
        }
        if let Some(status) = snap.status.as_deref() {
            parts.push(status.to_owned());
        }
        (!parts.is_empty()).then(|| {
            div()
                .w_full()
                .px(px(4.0))
                .text_size(px(9.0))
                .text_color(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Muted,
                )))
                .debug_selector(move || format!("package-ui-telemetry-{}", device.value()))
                .child(theme::text(parts.join(" · ")))
        })
    });

    crate::device_composition::body(active_theme)
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
        .flex()
        .flex_col()
        .w_full()
        .h_full()
        .child(sections_row)
        .children(status_footer)
}

fn map_widget_presentation(widget: PackageUiWidgetKind) -> ControlPresentation {
    match widget {
        PackageUiWidgetKind::Dial => ControlPresentation::CompactDial,
        PackageUiWidgetKind::MicroDial => ControlPresentation::MicroDial,
        PackageUiWidgetKind::Slider => ControlPresentation::Standard,
        PackageUiWidgetKind::FilledSlider => ControlPresentation::FilledSlider,
        PackageUiWidgetKind::InlineValue => ControlPresentation::InlineValue,
        PackageUiWidgetKind::ToggleButton => ControlPresentation::CompactButton,
        PackageUiWidgetKind::ToggleSwitch => ControlPresentation::Standard,
        PackageUiWidgetKind::SelectorMenu => ControlPresentation::CompactSelector,
        PackageUiWidgetKind::SelectorSegments { columns } => ControlPresentation::CompactSegments {
            columns: usize::from(columns),
        },
        PackageUiWidgetKind::ChoiceDial => ControlPresentation::ChoiceDial,
    }
}

fn map_numeric_codec(format: PackageNumericFormat) -> Option<NumericDisplayCodec> {
    match format {
        PackageNumericFormat::Default => None,
        PackageNumericFormat::Percent => Some(NumericDisplayCodec::Percent),
        PackageNumericFormat::AmplitudeDb => Some(NumericDisplayCodec::AmplitudeDb),
        PackageNumericFormat::Hertz => Some(NumericDisplayCodec::Hertz),
        PackageNumericFormat::Balance => Some(NumericDisplayCodec::Balance),
        PackageNumericFormat::MidSide => Some(NumericDisplayCodec::MidSide),
        PackageNumericFormat::Seconds => Some(NumericDisplayCodec::Seconds),
        PackageNumericFormat::Ratio => Some(NumericDisplayCodec::Ratio),
        PackageNumericFormat::Number => Some(NumericDisplayCodec::Number),
    }
}

fn render_readonly_meter(
    theme: impl theme::ThemeSource,
    meter: &PackageUiMeter,
    snapshot: Option<&PackagePresentationSnapshot>,
) -> Div {
    let active_theme = theme.active_theme();
    let peaks = snapshot
        .filter(|snap| snap.validate().is_ok())
        .and_then(|snap| {
            snap.meters
                .iter()
                .find(|sample| sample.meter_id == meter.meter_id)
        })
        .map(|sample| {
            (
                sample.left_peak.clamp(0.0, 1.0),
                sample.right_peak.clamp(0.0, 1.0),
            )
        })
        .unwrap_or((0.0, 0.0));
    meter_bars(active_theme, meter, [peaks.0, peaks.1])
}

/// Meter 1 is the audible host output. This entity repaints independently
/// from the editor, including when the external strip ticks in isolation.
pub(in crate::editor) struct OutputMeter {
    kind: hex_lattice_contract::DeviceTypeId,
    spec: PackageUiMeter,
    pub(in crate::editor) levels: [f32; 2],
}

impl OutputMeter {
    pub(in crate::editor::device_panel) fn sync(
        &mut self,
        kind: hex_lattice_contract::DeviceTypeId,
        levels: [f32; 2],
        cx: &mut Context<Self>,
    ) {
        let next = if self.kind == kind { levels } else { [0.; 2] };
        if self.levels != next {
            self.levels = next;
            cx.notify();
        }
    }
}

impl gpui::Render for OutputMeter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        meter_bars(theme::ActiveTheme::get(cx), &self.spec, self.levels)
    }
}

pub(in crate::editor) fn output_meter(
    view: &mut EditorView,
    device: DeviceId,
    kind: hex_lattice_contract::DeviceTypeId,
    spec: &PackageUiMeter,
    cx: &mut Context<EditorView>,
) -> gpui::Entity<OutputMeter> {
    let panel = &mut view.device_panel;
    if let Some(entity) = panel.package_meters.get(&device)
        && entity.read(cx).kind == kind
        && &entity.read(cx).spec == spec
    {
        return entity.clone();
    }
    let levels = panel
        .meter_states
        .get(&device)
        .filter(|state| state.device_type == Some(kind))
        .map_or([0.; 2], |state| state.levels);
    let entity = cx.new(|_| OutputMeter {
        kind,
        spec: spec.clone(),
        levels,
    });
    panel.package_meters.insert(device, entity.clone());
    entity
}

fn output_lanes(stereo: bool, [left, right]: [f32; 2]) -> [f32; 2] {
    if stereo {
        [left, right]
    } else {
        [left.max(right), 0.]
    }
}

#[cfg(test)]
#[test]
fn mono_meter_includes_right_only_signals_and_stereo_preserves_both_lanes() {
    assert_eq!(output_lanes(false, [0., 0.8]), [0.8, 0.]);
    assert_eq!(output_lanes(true, [0.2, 0.8]), [0.2, 0.8]);
}

fn meter_bars(theme: impl theme::ThemeSource, meter: &PackageUiMeter, peaks: [f32; 2]) -> Div {
    let active_theme = theme.active_theme();
    let colors = theme::meter_colors(active_theme);
    let meter_style = hex_widgets::LevelMeterStyle {
        background: theme::color_in(active_theme, theme::PaletteRole::Surface),
        fill: theme::color_in(active_theme, theme::PaletteRole::Primary),
        above: colors.clipping,
    };
    let bar = |lane: &str, level: f32| {
        let bar_meter = hex_widgets::signal_meter(
            format!("package-meter-{}-{lane}", meter.meter_id).into(),
            level,
            meter_style,
        );
        div().w(px(8.0)).h(px(28.0)).child(bar_meter)
    };
    let peaks = output_lanes(meter.stereo, peaks);
    let mut lanes = div().flex().gap(px(2.0)).child(bar("l", peaks[0]));
    if meter.stereo {
        lanes = lanes.child(bar("r", peaks[1]));
    }
    hex_widgets::device_display(theme::device_style(
        active_theme,
        theme::DeviceStyleRole::Display,
    ))
    .gap(px(2.0))
    .text_size(px(9.0))
    .text_color(rgb(theme::color_in(
        active_theme,
        theme::PaletteRole::Muted,
    )))
    .child(theme::text(meter.label.as_str()))
    .child(lanes)
}

fn render_readonly_curve_plot(
    theme: impl theme::ThemeSource,
    plot: &PackageUiCurvePlot,
    snapshot: Option<&PackagePresentationSnapshot>,
) -> Div {
    let active_theme = theme.active_theme();
    let valid_snap = snapshot.filter(|snap| snap.validate().is_ok());
    let bins = valid_snap.map_or(0, |snap| snap.response_db.len());
    let spectrum_bins = if plot.spectrum_overlay {
        valid_snap.map_or(0, |snap| snap.spectrum_db.len())
    } else {
        0
    };
    hex_widgets::device_display(theme::device_style(
        active_theme,
        theme::DeviceStyleRole::Display,
    ))
    .w(px(160.0))
    .h(px(64.0))
    .justify_between()
    .p(px(4.0))
    .text_size(px(9.0))
    .text_color(rgb(theme::color_in(
        active_theme,
        theme::PaletteRole::Muted,
    )))
    .child(theme::text(plot.label.as_str()))
    .child(theme::text(format!(
        "{} bands · {bins} pts · {spectrum_bins} fft",
        plot.nodes.len()
    )))
}

fn render_readonly_envelope_plot(
    theme: impl theme::ThemeSource,
    env: &PackageUiEnvelopePlot,
) -> Div {
    let active_theme = theme.active_theme();
    hex_widgets::device_display(theme::device_style(
        active_theme,
        theme::DeviceStyleRole::Display,
    ))
    .w(px(120.0))
    .h(px(44.0))
    .justify_between()
    .p(px(4.0))
    .text_size(px(9.0))
    .text_color(rgb(theme::color_in(
        active_theme,
        theme::PaletteRole::Muted,
    )))
    .child(theme::text(env.label.as_str()))
    .child(theme::text("adsr"))
}

fn render_readonly_harmonic_bars(
    theme: impl theme::ThemeSource,
    harm: &PackageUiHarmonicBarGraph,
) -> Div {
    let active_theme = theme.active_theme();
    hex_widgets::device_display(theme::device_style(
        active_theme,
        theme::DeviceStyleRole::Display,
    ))
    .w(px(120.0))
    .h(px(44.0))
    .justify_between()
    .p(px(4.0))
    .text_size(px(9.0))
    .text_color(rgb(theme::color_in(
        active_theme,
        theme::PaletteRole::Muted,
    )))
    .child(theme::text(harm.label.as_str()))
    .child(theme::text(format!(
        "{} partials",
        harm.harmonic_parameters.len()
    )))
}

fn render_readonly_waveform_region(
    theme: impl theme::ThemeSource,
    region: &PackageUiWaveformRegion,
    snapshot: Option<&PackagePresentationSnapshot>,
) -> Div {
    let active_theme = theme.active_theme();
    let valid_snap = snapshot.filter(|snap| snap.validate().is_ok());
    let sample_name = valid_snap
        .and_then(|snap| snap.sample_name.as_deref())
        .unwrap_or("drop sample");
    let peak_count = valid_snap.map_or(0, |snap| snap.waveform_peaks.len());
    hex_widgets::device_display(theme::device_style(
        active_theme,
        theme::DeviceStyleRole::Display,
    ))
    .w(px(184.0))
    .h(px(64.0))
    .justify_between()
    .p(px(4.0))
    .text_size(px(9.0))
    .text_color(rgb(theme::color_in(
        active_theme,
        theme::PaletteRole::Muted,
    )))
    .child(theme::text(region.label.as_str()))
    .child(theme::text(sample_name))
    .child(theme::text(format!(
        "slot {} · {peak_count} peaks",
        region.asset_slot
    )))
}
