//! Modulation route destination labels and per-route row controls.
use super::super::*;
use super::field::Domain;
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
    let selected = if matches!(kind, SourceKind::NoteSnapshots)
        && view.device_panel.note_snapshot_mapping == Some((ctx.device_id, source_id))
    {
        note_snapshot_capture::mapping_pitch(view)
            .zip(note_snapshots::Settings::decode(&source.state).ok())
    } else {
        None
    };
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
                .when_some(selected.as_ref(), |row, (pitch, settings)| {
                    let pitch = *pitch;
                    let output = route.output;
                    let Some(index) = note_snapshots::index_for_output(output) else {
                        return row;
                    };
                    let value = settings.offset_for(pitch, index).unwrap_or_default();
                    row.child(theme::text(note_snapshot_capture::note_name(pitch)))
                        .child(ctx.field(
                            cx,
                            key("key-offset"),
                            Domain::Percent { signed: true },
                            f64::from(value) * 100.,
                            move |v| {
                                Edit::NoteSnapshots(
                                    source_id,
                                    NoteSnapshotsEdit::Offset {
                                        pitch,
                                        output,
                                        amount: (v / 100.) as f32,
                                    },
                                )
                            },
                        ))
                        .child(theme::text("depth"))
                })
                .child(depth_field(ctx, cx, key("depth"), route, view, view_data))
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

pub(super) fn depth_field(
    ctx: &PanelRowCtx<'_>,
    cx: &Context<EditorView>,
    key: String,
    route: &DeviceModulationRoute,
    view: &EditorView,
    data: Option<&NativeDeviceView>,
) -> AnyElement {
    let id = route.id;
    if let Some((span, unit)) = depth_units(view, data, route.destination) {
        return ctx.field(
            cx,
            key,
            Domain::Excursion { span, unit },
            f64::from(route.amount.get()) * span,
            move |value| {
                // A stored f32 fraction converted to display units and scrubbed
                // back to center can miss zero by a rounding error.
                let amount = (value / span).clamp(-1., 1.) as f32;
                Edit::SetDepth(
                    id,
                    if amount.abs() < f32::EPSILON {
                        0.
                    } else {
                        amount
                    },
                )
            },
        );
    }
    ctx.field(
        cx,
        key,
        Domain::Percent { signed: true },
        f64::from(route.amount.get() * 100.0),
        move |v| Edit::SetDepth(id, (v / 100.0) as f32),
    )
}

/// Describe an excursion, not an absolute knob reading. Logarithmic controls
/// have a constant ratio at every base, expressed as a number of octaves.
fn depth_units(
    view: &EditorView,
    data: Option<&NativeDeviceView>,
    destination: ModulationDestination,
) -> Option<(f64, &'static str)> {
    use hex_lattice_contract::{DeviceAutomationTarget as Target, HostGain};
    match destination {
        ModulationDestination::Device {
            target: Target::HostInputGain | Target::HostOutputGain,
            ..
        }
        | ModulationDestination::PeerDevice {
            target: Target::HostInputGain | Target::HostOutputGain,
            ..
        } => Some((f64::from(HostGain::MAX_DB - HostGain::MIN_DB), "db")),
        ModulationDestination::Device {
            target: Target::Parameter(id),
            ..
        } => parameter_units(data?, id),
        ModulationDestination::PeerDevice {
            device,
            target: Target::Parameter(id),
            ..
        } => {
            let project = &view.state.as_ref()?.project;
            let peer = project.device(device)?;
            let class = match project.device_location(device)?.class {
                hex_project::DeviceUnitClass::Instrument => {
                    hex_engine::NativeDeviceClass::Instrument
                }
                hex_project::DeviceUnitClass::Effect => hex_engine::NativeDeviceClass::Effect,
                hex_project::DeviceUnitClass::MidiProcessor => {
                    hex_engine::NativeDeviceClass::MidiProcessor
                }
            };
            let metadata = hex_engine::native_device_view_for_class(class, peer.state()).ok()?;
            parameter_units(&metadata, id)
        }
        ModulationDestination::Modulator {
            module_type: lfo::TYPE_ID,
            parameter: lfo::RATE_PARAMETER,
            ..
        } => Some((4., "oct")),
        _ => None,
    }
}

fn parameter_units(
    data: &NativeDeviceView,
    id: hex_lattice_contract::ParameterId,
) -> Option<(f64, &'static str)> {
    use hex_lattice_contract::{ParameterKind, ParameterNormalization};
    let row = data.parameters.iter().find(|p| p.descriptor.id == id)?;
    let ParameterKind::Float { min, max, unit } = row.descriptor.kind else {
        return None;
    };
    if max <= min
        || row.descriptor.presentation
            == hex_lattice_contract::ParameterPresentation::LinearAmplitudeDecibels
    {
        return None;
    }
    match row.semantics?.normalization {
        ParameterNormalization::Linear => Some((f64::from(max) - f64::from(min), unit?)),
        ParameterNormalization::PositiveLogarithmic if min > 0. => {
            Some(((f64::from(max) / f64::from(min)).log2(), "oct"))
        }
        _ => None,
    }
}

pub(super) fn route_destination_label(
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
        ModulationDestination::PeerDevice {
            device: target_id,
            target,
            ..
        } => {
            let name = view
                .state
                .as_ref()
                .and_then(|state| state.project.device(target_id))
                .map(|peer| peer.state().type_id())
                .and_then(|type_id| {
                    type_id
                        .as_str()
                        .ok()
                        .map(|raw| raw.rsplit('.').next().unwrap_or(raw).to_owned())
                })
                .unwrap_or_else(|| "device".to_owned());
            match target {
                DeviceAutomationTarget::Parameter(p) => format!("{name} p{}", p.value()),
                DeviceAutomationTarget::Vst3 { parameter } => format!("{name} p{parameter}"),
                DeviceAutomationTarget::HostInputGain => format!("{name} in gain"),
                DeviceAutomationTarget::HostOutputGain => format!("{name} out gain"),
                DeviceAutomationTarget::HostBypass => format!("{name} bypass"),
            }
        }
        ModulationDestination::Mixer(target) => match target {
            hex_project::MixerModulationTarget::TrackGain(track) => view
                .state
                .as_ref()
                .and_then(|state| state.project.track(track))
                .map_or_else(
                    || "track gain".to_owned(),
                    |t| format!("{} gain", t.name().to_lowercase()),
                ),
            hex_project::MixerModulationTarget::TrackPan(track) => view
                .state
                .as_ref()
                .and_then(|state| state.project.track(track))
                .map_or_else(
                    || "track pan".to_owned(),
                    |t| format!("{} pan", t.name().to_lowercase()),
                ),
            hex_project::MixerModulationTarget::TrackSend {
                track,
                return_track,
            } => {
                let t = view
                    .state
                    .as_ref()
                    .and_then(|s| s.project.track(track))
                    .map(|t| t.name().to_lowercase());
                let r = view
                    .state
                    .as_ref()
                    .and_then(|s| {
                        s.project
                            .return_tracks()
                            .iter()
                            .find(|r| r.id() == return_track)
                    })
                    .map(|r| r.name().to_lowercase());
                match (t, r) {
                    (Some(t), Some(r)) => format!("{t} → {r}"),
                    _ => "track send".to_owned(),
                }
            }
            hex_project::MixerModulationTarget::ReturnGain(ret) => view
                .state
                .as_ref()
                .and_then(|state| state.project.return_tracks().iter().find(|r| r.id() == ret))
                .map_or_else(
                    || "return gain".to_owned(),
                    |r| format!("{} gain", r.name().to_lowercase()),
                ),
            hex_project::MixerModulationTarget::ReturnPan(ret) => view
                .state
                .as_ref()
                .and_then(|state| state.project.return_tracks().iter().find(|r| r.id() == ret))
                .map_or_else(
                    || "return pan".to_owned(),
                    |r| format!("{} pan", r.name().to_lowercase()),
                ),
            hex_project::MixerModulationTarget::MainGain => "main gain".to_owned(),
        },
        _ => return None,
    };
    Some(label)
}
