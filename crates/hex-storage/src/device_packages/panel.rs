//! Strict JSON parser for declarative Hex-native device package UI schemas.

use hex_lattice_contract::package_ui::{
    MAX_PACKAGE_UI_JSON_BYTES, PACKAGE_UI_VERSION_V1, PackageNumericFormat, PackageUiControl,
    PackageUiCurveNodeBinding, PackageUiCurvePlot, PackageUiEnvelopePlot,
    PackageUiHarmonicBarGraph, PackageUiItem, PackageUiMeter, PackageUiSchema, PackageUiSection,
    PackageUiWaveformRegion, PackageUiWidgetKind, PackageVisibilityRule,
    UI_CAP_CONDITIONAL_VISIBILITY, UI_CAP_CURVE_PLOT, UI_CAP_ENVELOPE_PLOT, UI_CAP_HARMONIC_EDITOR,
    UI_CAP_METER, UI_CAP_SCALAR, UI_CAP_SECTIONS, UI_CAP_SELECTOR, UI_CAP_SPECTRUM_OVERLAY,
    UI_CAP_TOGGLE, UI_CAP_WAVEFORM_REGION,
};
use hex_lattice_contract::{ParameterId, ParameterValue};
use serde_json::Value;

/// Parse a bounded JSON declarative package UI schema strictly, refusing
/// unknown keys, unknown widget kinds, unknown capability names, and oversized
/// payloads before any GPUI construction occurs.
pub fn parse_package_ui_json(raw: &str) -> Result<PackageUiSchema, String> {
    if raw.len() > MAX_PACKAGE_UI_JSON_BYTES {
        return Err("package ui schema exceeds size limit".to_owned());
    }
    let root: Value =
        serde_json::from_str(raw).map_err(|_| "package ui schema is not valid json".to_owned())?;
    let obj = root
        .as_object()
        .ok_or_else(|| "package ui schema root must be an object".to_owned())?;
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "ui_version" | "capabilities" | "frame_width" | "sections"
        ) {
            return Err(format!("unknown package ui schema field '{key}'"));
        }
    }
    let ui_version = obj
        .get("ui_version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| "missing or invalid ui_version".to_owned())?;
    if ui_version != PACKAGE_UI_VERSION_V1 {
        return Err(format!("unsupported package ui_version {ui_version}"));
    }

    let caps_arr = obj
        .get("capabilities")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing or invalid capabilities list".to_owned())?;
    let mut required_capabilities = 0u64;
    for cap in caps_arr {
        let name = cap
            .as_str()
            .ok_or_else(|| "capability entry must be a string".to_owned())?;
        let bit = match name {
            "scalar" => UI_CAP_SCALAR,
            "toggle" => UI_CAP_TOGGLE,
            "selector" => UI_CAP_SELECTOR,
            "meter" => UI_CAP_METER,
            "sections" => UI_CAP_SECTIONS,
            "conditional_visibility" => UI_CAP_CONDITIONAL_VISIBILITY,
            "curve_plot" => UI_CAP_CURVE_PLOT,
            "spectrum_overlay" => UI_CAP_SPECTRUM_OVERLAY,
            "envelope_plot" => UI_CAP_ENVELOPE_PLOT,
            "harmonic_editor" => UI_CAP_HARMONIC_EDITOR,
            "waveform_region" => UI_CAP_WAVEFORM_REGION,
            unknown => {
                return Err(format!("unsupported package ui capability '{unknown}'"));
            }
        };
        required_capabilities |= bit;
    }

    let frame_width = obj
        .get("frame_width")
        .and_then(Value::as_f64)
        .map(|v| v as f32)
        .filter(|v| v.is_finite())
        .ok_or_else(|| "missing or invalid frame_width".to_owned())?;

    let raw_sections = obj
        .get("sections")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing or invalid sections array".to_owned())?;
    let mut sections = Vec::with_capacity(raw_sections.len());
    for raw_section in raw_sections {
        sections.push(parse_section(raw_section)?);
    }

    Ok(PackageUiSchema {
        ui_version,
        required_capabilities,
        frame_width,
        sections,
    })
}

fn parse_section(value: &Value) -> Result<PackageUiSection, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "package ui section must be an object".to_owned())?;
    for key in obj.keys() {
        if !matches!(key.as_str(), "heading" | "columns" | "items") {
            return Err(format!("unknown package ui section field '{key}'"));
        }
    }
    let heading = obj
        .get("heading")
        .and_then(Value::as_str)
        .ok_or_else(|| "section heading must be a string".to_owned())?
        .to_owned();
    let columns = obj
        .get("columns")
        .and_then(Value::as_u64)
        .and_then(|v| u8::try_from(v).ok())
        .unwrap_or(1);
    let raw_items = obj
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "section items must be an array".to_owned())?;
    let mut items = Vec::with_capacity(raw_items.len());
    for raw_item in raw_items {
        items.push(parse_item(raw_item)?);
    }
    Ok(PackageUiSection {
        heading,
        columns,
        items,
    })
}

fn parse_item(value: &Value) -> Result<PackageUiItem, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "package ui item must be an object".to_owned())?;
    let item_kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| "package ui item missing kind".to_owned())?;
    match item_kind {
        "control" => {
            for key in obj.keys() {
                if !matches!(
                    key.as_str(),
                    "kind"
                        | "parameter_id"
                        | "widget"
                        | "segments_columns"
                        | "label"
                        | "tooltip"
                        | "format"
                        | "show_when"
                ) {
                    return Err(format!("unknown package ui control field '{key}'"));
                }
            }
            let raw_id = obj
                .get("parameter_id")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| "control missing valid parameter_id".to_owned())?;
            let parameter_id =
                ParameterId::new(raw_id).map_err(|_| format!("invalid parameter_id {raw_id}"))?;
            let widget_name = obj
                .get("widget")
                .and_then(Value::as_str)
                .ok_or_else(|| "control missing widget kind".to_owned())?;
            let widget = match widget_name {
                "dial" => PackageUiWidgetKind::Dial,
                "micro_dial" => PackageUiWidgetKind::MicroDial,
                "slider" => PackageUiWidgetKind::Slider,
                "filled_slider" => PackageUiWidgetKind::FilledSlider,
                "inline_value" => PackageUiWidgetKind::InlineValue,
                "toggle_button" => PackageUiWidgetKind::ToggleButton,
                "toggle_switch" => PackageUiWidgetKind::ToggleSwitch,
                "selector_menu" => PackageUiWidgetKind::SelectorMenu,
                "selector_segments" => {
                    let columns = obj
                        .get("segments_columns")
                        .and_then(Value::as_u64)
                        .and_then(|v| u8::try_from(v).ok())
                        .ok_or_else(|| "selector_segments requires segments_columns".to_owned())?;
                    PackageUiWidgetKind::SelectorSegments { columns }
                }
                "choice_dial" => PackageUiWidgetKind::ChoiceDial,
                unknown => {
                    return Err(format!("unknown package ui widget '{unknown}'"));
                }
            };
            let label = match obj.get("label") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => return Err("control label must be a string".to_owned()),
            };
            let tooltip = match obj.get("tooltip") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => return Err("control tooltip must be a string".to_owned()),
            };
            let display_format = match obj.get("format").and_then(Value::as_str) {
                None | Some("default") => PackageNumericFormat::Default,
                Some("percent") => PackageNumericFormat::Percent,
                Some("amplitude_db") => PackageNumericFormat::AmplitudeDb,
                Some("hertz") => PackageNumericFormat::Hertz,
                Some("balance") => PackageNumericFormat::Balance,
                Some("mid_side") => PackageNumericFormat::MidSide,
                Some("seconds") => PackageNumericFormat::Seconds,
                Some("ratio") => PackageNumericFormat::Ratio,
                Some("number") => PackageNumericFormat::Number,
                Some(unknown) => {
                    return Err(format!("unknown package ui numeric format '{unknown}'"));
                }
            };
            let show_when = match obj.get("show_when") {
                None | Some(Value::Null) => None,
                Some(rule_val) => Some(parse_visibility_rule(rule_val)?),
            };
            Ok(PackageUiItem::Control(PackageUiControl {
                parameter_id,
                widget,
                label,
                tooltip,
                display_format,
                show_when,
            }))
        }
        "meter" => {
            for key in obj.keys() {
                if !matches!(key.as_str(), "kind" | "meter_id" | "label" | "stereo") {
                    return Err(format!("unknown package ui meter field '{key}'"));
                }
            }
            let meter_id = obj
                .get("meter_id")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| "meter missing valid meter_id".to_owned())?;
            let label = obj
                .get("label")
                .and_then(Value::as_str)
                .ok_or_else(|| "meter missing label".to_owned())?
                .to_owned();
            let stereo = obj.get("stereo").and_then(Value::as_bool).unwrap_or(true);
            Ok(PackageUiItem::Meter(PackageUiMeter {
                meter_id,
                label,
                stereo,
            }))
        }
        "curve_plot" => {
            for key in obj.keys() {
                if !matches!(
                    key.as_str(),
                    "kind"
                        | "plot_id"
                        | "label"
                        | "min_freq_hz"
                        | "max_freq_hz"
                        | "min_db"
                        | "max_db"
                        | "spectrum_overlay"
                        | "nodes"
                ) {
                    return Err(format!("unknown package ui curve_plot field '{key}'"));
                }
            }
            let plot_id = obj
                .get("plot_id")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| "curve_plot missing valid plot_id".to_owned())?;
            let label = obj
                .get("label")
                .and_then(Value::as_str)
                .ok_or_else(|| "curve_plot missing label".to_owned())?
                .to_owned();
            let f32_field = |name: &str| -> Result<f32, String> {
                obj.get(name)
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| format!("curve_plot missing valid {name}"))
            };
            let min_freq_hz = f32_field("min_freq_hz")?;
            let max_freq_hz = f32_field("max_freq_hz")?;
            let min_db = f32_field("min_db")?;
            let max_db = f32_field("max_db")?;
            let spectrum_overlay = obj
                .get("spectrum_overlay")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let raw_nodes = obj
                .get("nodes")
                .and_then(Value::as_array)
                .ok_or_else(|| "curve_plot missing nodes array".to_owned())?;
            let mut nodes = Vec::with_capacity(raw_nodes.len());
            for raw_node in raw_nodes {
                let nobj = raw_node
                    .as_object()
                    .ok_or_else(|| "curve_plot node must be an object".to_owned())?;
                let u32_id = |name: &str| -> Result<u32, String> {
                    nobj.get(name)
                        .and_then(Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok())
                        .ok_or_else(|| format!("curve_plot node missing valid {name}"))
                };
                let opt_param = |name: &str| -> Result<Option<ParameterId>, String> {
                    match nobj.get(name) {
                        None | Some(Value::Null) => Ok(None),
                        Some(v) => {
                            let id = v
                                .as_u64()
                                .and_then(|raw| u32::try_from(raw).ok())
                                .ok_or_else(|| format!("invalid {name}"))?;
                            ParameterId::new(id)
                                .map(Some)
                                .map_err(|_| format!("invalid {name} {id}"))
                        }
                    }
                };
                nodes.push(PackageUiCurveNodeBinding {
                    node_id: u32_id("node_id")?,
                    freq_parameter: ParameterId::new(u32_id("freq_parameter")?)
                        .map_err(|_| "invalid freq_parameter".to_owned())?,
                    gain_parameter: ParameterId::new(u32_id("gain_parameter")?)
                        .map_err(|_| "invalid gain_parameter".to_owned())?,
                    q_parameter: opt_param("q_parameter")?,
                    enable_parameter: opt_param("enable_parameter")?,
                });
            }
            Ok(PackageUiItem::CurvePlot(PackageUiCurvePlot {
                plot_id,
                label,
                min_freq_hz,
                max_freq_hz,
                min_db,
                max_db,
                spectrum_overlay,
                nodes,
            }))
        }
        "envelope_plot" => {
            for key in obj.keys() {
                if !matches!(
                    key.as_str(),
                    "kind"
                        | "plot_id"
                        | "label"
                        | "attack_parameter"
                        | "decay_parameter"
                        | "sustain_parameter"
                        | "release_parameter"
                ) {
                    return Err(format!("unknown package ui envelope_plot field '{key}'"));
                }
            }
            let pid = |name: &str| -> Result<ParameterId, String> {
                let raw = obj
                    .get(name)
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| format!("envelope_plot missing valid {name}"))?;
                ParameterId::new(raw).map_err(|_| format!("invalid {name} {raw}"))
            };
            let plot_id = obj
                .get("plot_id")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| "envelope_plot missing valid plot_id".to_owned())?;
            let label = obj
                .get("label")
                .and_then(Value::as_str)
                .ok_or_else(|| "envelope_plot missing label".to_owned())?
                .to_owned();
            Ok(PackageUiItem::EnvelopePlot(PackageUiEnvelopePlot {
                plot_id,
                label,
                attack_parameter: pid("attack_parameter")?,
                decay_parameter: pid("decay_parameter")?,
                sustain_parameter: pid("sustain_parameter")?,
                release_parameter: pid("release_parameter")?,
            }))
        }
        "harmonic_bars" => {
            for key in obj.keys() {
                if !matches!(
                    key.as_str(),
                    "kind" | "graph_id" | "label" | "harmonic_parameters"
                ) {
                    return Err(format!("unknown package ui harmonic_bars field '{key}'"));
                }
            }
            let graph_id = obj
                .get("graph_id")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| "harmonic_bars missing valid graph_id".to_owned())?;
            let label = obj
                .get("label")
                .and_then(Value::as_str)
                .ok_or_else(|| "harmonic_bars missing label".to_owned())?
                .to_owned();
            let raw_params = obj
                .get("harmonic_parameters")
                .and_then(Value::as_array)
                .ok_or_else(|| "harmonic_bars missing harmonic_parameters".to_owned())?;
            let mut harmonic_parameters = Vec::with_capacity(raw_params.len());
            for entry in raw_params {
                let raw = entry
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| "invalid harmonic parameter id".to_owned())?;
                harmonic_parameters
                    .push(ParameterId::new(raw).map_err(|_| format!("invalid harmonic id {raw}"))?);
            }
            Ok(PackageUiItem::HarmonicBarGraph(PackageUiHarmonicBarGraph {
                graph_id,
                label,
                harmonic_parameters,
            }))
        }
        "waveform_region" => {
            for key in obj.keys() {
                if !matches!(
                    key.as_str(),
                    "kind"
                        | "region_id"
                        | "asset_slot"
                        | "label"
                        | "start_parameter"
                        | "end_parameter"
                        | "loop_start_parameter"
                        | "loop_end_parameter"
                        | "loop_enable_parameter"
                ) {
                    return Err(format!("unknown package ui waveform_region field '{key}'"));
                }
            }
            let u32_req = |name: &str| -> Result<u32, String> {
                obj.get(name)
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| format!("waveform_region missing valid {name}"))
            };
            let opt_pid = |name: &str| -> Result<Option<ParameterId>, String> {
                match obj.get(name) {
                    None | Some(Value::Null) => Ok(None),
                    Some(v) => {
                        let raw = v
                            .as_u64()
                            .and_then(|n| u32::try_from(n).ok())
                            .ok_or_else(|| format!("invalid {name}"))?;
                        ParameterId::new(raw)
                            .map(Some)
                            .map_err(|_| format!("invalid {name} {raw}"))
                    }
                }
            };
            let region_id = u32_req("region_id")?;
            let asset_slot = u32_req("asset_slot")?;
            let label = obj
                .get("label")
                .and_then(Value::as_str)
                .ok_or_else(|| "waveform_region missing label".to_owned())?
                .to_owned();
            let start_parameter = ParameterId::new(u32_req("start_parameter")?)
                .map_err(|_| "invalid start_parameter".to_owned())?;
            let end_parameter = ParameterId::new(u32_req("end_parameter")?)
                .map_err(|_| "invalid end_parameter".to_owned())?;
            Ok(PackageUiItem::WaveformRegion(PackageUiWaveformRegion {
                region_id,
                asset_slot,
                label,
                start_parameter,
                end_parameter,
                loop_start_parameter: opt_pid("loop_start_parameter")?,
                loop_end_parameter: opt_pid("loop_end_parameter")?,
                loop_enable_parameter: opt_pid("loop_enable_parameter")?,
            }))
        }
        unknown => Err(format!("unknown package ui item kind '{unknown}'")),
    }
}

fn parse_visibility_rule(value: &Value) -> Result<PackageVisibilityRule, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "show_when must be an object".to_owned())?;
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "parameter_id" | "equals_bool" | "equals_choice"
        ) {
            return Err(format!("unknown show_when field '{key}'"));
        }
    }
    let raw_id = obj
        .get("parameter_id")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| "show_when missing valid parameter_id".to_owned())?;
    let parameter_id =
        ParameterId::new(raw_id).map_err(|_| format!("invalid show_when parameter_id {raw_id}"))?;
    let expected = if let Some(flag) = obj.get("equals_bool").and_then(Value::as_bool) {
        ParameterValue::Bool(flag)
    } else if let Some(choice) = obj
        .get("equals_choice")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
    {
        ParameterValue::Choice(choice)
    } else {
        return Err("show_when must specify equals_bool or equals_choice".to_owned());
    };
    Ok(PackageVisibilityRule {
        parameter_id,
        expected,
    })
}
