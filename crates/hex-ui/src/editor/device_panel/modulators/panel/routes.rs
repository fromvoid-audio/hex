//! Modulation route destination labels and per-route row controls.
use super::super::*;
use super::source_controls::PanelRowCtx;

pub(super) fn append_source_route_rows(
    ctx: &PanelRowCtx<'_>,
    view: &EditorView,
    cx: &mut Context<EditorView>,
    mut body: gpui::Div,
    view_data: Option<&NativeDeviceView>,
    source: &hex_project::Modulator,
    kind: SourceKind,
) -> gpui::Div {
    let source_id = source.id;
    for route in ctx
        .bank
        .routes()
        .iter()
        .filter(|route| route.source == source_id)
    {
        let Some(label) = route_destination_label(ctx, view, view_data, route) else {
            continue;
        };
        let label = if matches!(
            kind,
            SourceKind::MacroFour | SourceKind::Buttons | SourceKind::NoteSnapshots
        ) {
            format!("{} → {label}", route.output.value())
        } else {
            label
        };
        let key = |suffix| format!("modulation-route-{}-{suffix}", route.id.value());
        let range = if route.range == ModulationRange::default() {
            "bipolar"
        } else {
            "unipolar"
        };
        let live = (source.enabled && route.enabled).then(|| {
            let color = theme::element_colors(&*cx, source.color).accent;
            live::indicator(view, cx, ctx.device_id, live::Signal::Route(*route), color)
        });
        body = body.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(3.0))
                .child(
                    div()
                        .relative()
                        .pb(px(3.0))
                        .child(theme::text(label))
                        .children(live),
                )
                .child(ctx.button(
                    cx,
                    key("less"),
                    theme::text("−"),
                    Edit::Adjust(route.id, -0.05),
                ))
                .child(theme::text(format!("{:+.0}%", route.amount.get() * 100.0)))
                .child(ctx.button(
                    cx,
                    key("more"),
                    theme::text("+"),
                    Edit::Adjust(route.id, 0.05),
                ))
                .children(
                    (!manual_button::uses_identity_range(source.state.type_id())
                        && source.state.type_id() != note_snapshots::TYPE_ID)
                        .then(|| {
                            ctx.button(cx, key("range"), theme::text(range), Edit::Range(route.id))
                        }),
                )
                .child(ctx.button(
                    cx,
                    key("toggle"),
                    theme::text(if route.enabled { "on" } else { "off" }),
                    Edit::ToggleRoute(route.id),
                ))
                .child(ctx.button(
                    cx,
                    key("remove"),
                    theme::text("×"),
                    Edit::RemoveRoute(route.id),
                )),
        );
    }
    body
}

fn route_destination_label(
    ctx: &PanelRowCtx<'_>,
    view: &EditorView,
    view_data: Option<&NativeDeviceView>,
    route: &DeviceModulationRoute,
) -> Option<String> {
    let bank = ctx.bank;
    let id = ctx.device_id;
    let label = match route.destination {
        ModulationDestination::Device {
            target: DeviceAutomationTarget::Parameter(parameter),
            ..
        } => view_data
            .and_then(|view_data| {
                view_data
                    .parameters
                    .iter()
                    .find(|row| row.descriptor.id == parameter)
            })
            .map_or("unavailable", |row| row.descriptor.label.as_str())
            .to_owned(),
        ModulationDestination::Device {
            target: DeviceAutomationTarget::Vst3 { parameter },
            ..
        } => vst3_parameters::mapping_label(view, id, parameter).map_or_else(
            || format!("parameter {parameter}"),
            hex_session::service::text::verbatim,
        ),
        ModulationDestination::Device {
            target: DeviceAutomationTarget::HostInputGain,
            ..
        } => HostGainTarget::Input.mapping().2.to_owned(),
        ModulationDestination::Device {
            target: DeviceAutomationTarget::HostOutputGain,
            ..
        } => HostGainTarget::Output.mapping().2.to_owned(),
        ModulationDestination::Modulator {
            source,
            module_type: lfo::TYPE_ID,
            parameter: lfo::RATE_PARAMETER,
        } => {
            let slot = bank.sources().iter().position(|slot| slot.id == source)?;
            if ctx.multiple.lfos {
                format!("lfo {} rate", slot + 1)
            } else {
                "lfo rate".to_owned()
            }
        }
        ModulationDestination::Modulator {
            source,
            module_type: manual::TYPE_ID,
            parameter: manual::VALUE_PARAMETER,
        } => {
            let slot = bank.sources().iter().position(|slot| slot.id == source)?;
            if ctx.multiple.macros {
                format!("macro {} value", slot + 1)
            } else {
                "macro value".to_owned()
            }
        }
        ModulationDestination::Modulator {
            source,
            module_type: macro_four::TYPE_ID,
            parameter,
        } => {
            let slot = bank.sources().iter().position(|slot| slot.id == source)?;
            format!("macro-4 {} control {}", slot + 1, parameter.value())
        }
        ModulationDestination::Modulator {
            source,
            module_type,
            parameter,
        } if matches!(module_type, math::TYPE_ID | mix::TYPE_ID) => {
            let slot = bank.sources().iter().position(|slot| slot.id == source)?;
            let input = composition_input_name(module_type, parameter)?;
            if module_type == math::TYPE_ID {
                if ctx.multiple.math {
                    format!("math {} input {input}", slot + 1)
                } else {
                    format!("math input {input}")
                }
            } else if ctx.multiple.mix {
                format!("mix {} {input}", slot + 1)
            } else {
                format!("mix {input}")
            }
        }
        _ => return None,
    };
    Some(label)
}
