//! Native and VST3 modulator strip panel layout and controls.
mod browser;
pub(in crate::editor) use browser::BrowserRemap;
mod curve_controls;
mod field;
mod keyboard;
mod macro_strip;
mod map_button;
mod routes;
mod slots;
mod source_controls;
mod source_controls_extra;

use super::*;
use routes::append_source_route_rows;
use slots::{
    SlotOverlaySpec, is_macro_kind, resolve_host_gain_stages, slot_interactive_overlay,
    slot_preview_and_value, slot_source_kind, source_ring,
};
use source_controls::{MultipleSourceFlags, PanelRowCtx, source_row};

enum MappingScope {
    Panel(DeviceId),
    SnapshotKeys(DeviceId, ModulationSourceId),
}

// The housing owns disclosure. Tie each latch to its mounted controls so
// folding the strip or leaving the chain also ends the assignment gesture.
#[derive(gpui::IntoElement)]
struct MappingControls {
    content: Div,
    editor: gpui::WeakEntity<EditorView>,
    scope: MappingScope,
    generation: u64,
}

impl MappingScope {
    fn end_if_active(self, view: &mut EditorView) -> bool {
        let panel = &mut view.device_panel;
        match self {
            Self::Panel(device)
                if panel
                    .mapping_source
                    .is_some_and(|(owner, _)| owner == device) =>
            {
                panel.mapping_source = None;
                view.cancel_modulation_target_drag();
            }
            Self::SnapshotKeys(device, source)
                if panel.note_snapshot_mapping == Some((device, source)) =>
            {
                panel.note_snapshot_mapping = None;
            }
            _ => return false,
        }
        true
    }
}

impl gpui::RenderOnce for MappingControls {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            content,
            editor,
            scope,
            generation,
        } = self;
        let key = match scope {
            MappingScope::Panel(device) => ("modulator-strip", device.value()),
            MappingScope::SnapshotKeys(_, source) => ("snapshot-board", source.value()),
        };
        let on_release = move |_: &mut (), cx: &mut App| {
            cx.defer(move |cx| {
                let _ = editor.update(cx, |view, cx| {
                    if view.project_generation == generation && scope.end_if_active(view) {
                        cx.notify();
                    }
                });
            });
        };
        window.with_id(("mapping-project", generation), |window| {
            window.use_keyed_state(key, cx, |_, cx| {
                cx.on_release(on_release).detach();
            });
        });
        content
    }
}

pub(in crate::editor) fn macro_panel(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: &Device,
    view_data: &NativeDeviceView,
    is_effect: bool,
) -> Option<AnyElement> {
    macro_strip::macro_panel_with_targets(view, cx, device, Some(view_data), is_effect)
}

pub(in crate::editor) fn vst3_macro_panel(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: &Device,
) -> Option<AnyElement> {
    macro_strip::macro_panel_with_targets(view, cx, device, None, true)
}

pub(in crate::editor) fn vst3_instrument_macro_panel(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: &Device,
) -> Option<AnyElement> {
    macro_strip::macro_panel_with_targets(view, cx, device, None, false)
}

pub(in crate::editor) fn panel(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: &Device,
    view_data: &NativeDeviceView,
    is_effect: bool,
) -> Option<AnyElement> {
    panel_with_targets(view, cx, device, Some(view_data), is_effect)
}

pub(in crate::editor) fn vst3_panel(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: &Device,
) -> Option<AnyElement> {
    panel_with_targets(view, cx, device, None, true)
}

pub(in crate::editor) fn vst3_instrument_panel(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: &Device,
) -> Option<AnyElement> {
    panel_with_targets(view, cx, device, None, false)
}

pub(in crate::editor) fn panel_with_targets(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: &Device,
    view_data: Option<&NativeDeviceView>,
    is_effect: bool,
) -> Option<AnyElement> {
    let active_theme = theme::ActiveTheme::get(cx);
    let state = view.state.as_ref()?;
    let id = device.id();
    let revision = state.revision;
    let maximum_hz = f64::from(state.project.sample_rate()) * 0.5;
    let has_notes = hex_engine::project_device_has_modulation_note_events(&state.project, id);
    let generation = view.project_generation;
    let is_midi_processor = state
        .project
        .device_location(id)
        .is_some_and(|location| location.class == hex_project::DeviceUnitClass::MidiProcessor);
    let bank = device.modulation();
    if !is_effect
        && !is_midi_processor
        && bank.is_empty()
        && !hex_engine::instrument_modulation_supported(device.state())
    {
        return None;
    }
    let has_target = view_data.map_or_else(
        || vst3_parameters::has_mapping_target(view, id),
        |view_data| {
            view_data.parameters.iter().any(|row| {
                row.enabled
                    && row.semantics.is_some_and(|semantics| {
                        semantics.modulation == ParameterModulation::SampleRate
                    })
            })
        },
    );
    let selected = view
        .device_panel
        .mapping_source
        .filter(|(device, source)| {
            *device == id && bank.sources().iter().any(|slot| source.valid_for(slot))
        })
        .map(|(_, source)| source);
    let host_gains = resolve_host_gain_stages(
        view,
        id,
        generation,
        revision,
        selected.is_some() || (!has_target && bank.is_empty()),
    );
    let host_gain_available = host_gains.input || host_gains.output;
    if !has_target && !host_gain_available && bank.is_empty() {
        return None;
    }
    let mut slot_cfg = hex_widgets::HostSlotPanelConfig::new(
        "device-modulator-slots",
        "no modulators",
        theme::device_style(active_theme, theme::DeviceStyleRole::Control),
    );
    let mut body = div().flex().flex_col().flex_shrink_0().gap(px(3.0));
    if let Some(source) = selected
        && host_gain_available
        && !voice_source(bank, source.source)
    {
        let targets = [HostGainTarget::Input, HostGainTarget::Output]
            .into_iter()
            .filter(|&stage| host_gains.supports(stage))
            .filter_map(|stage| {
                let (parameter, key, label) = stage.mapping();
                let route = bank.routes().iter().find(|route| {
                    source.owns(route)
                        && matches!(
                            route.destination,
                            ModulationDestination::Device { target, .. } if target == parameter
                        )
                });
                if route.is_none()
                    && bank.routes().len() >= hex_project::MAX_MODULATION_ROUTES_PER_DEVICE
                {
                    return None;
                }
                let target = target_drag::Target {
                    device: id,
                    source,
                    mapping: MappingTarget::HostGain(stage),
                };
                Some(mapping_button(
                    view,
                    cx,
                    format!("map-{key}-{}", id.value()),
                    theme::text(label),
                    target,
                    route,
                    revision,
                ))
            });
        body = body.child(div().flex().flex_wrap().gap(px(4.0)).children(targets));
    }
    let current = view
        .device_panel
        .selected_modulator
        .filter(|(owner, _)| *owner == id)
        .and_then(|(_, wanted)| {
            bank.sources()
                .iter()
                .enumerate()
                .find(|(_, source)| source.id == wanted)
        })
        .and_then(|(index, source)| Some((index, source, slot_source_kind(source)?)));
    let row_ctx = PanelRowCtx {
        has_notes,
        device_id: id,
        maximum_hz,
        generation,
        revision,
        bank,
        multiple: MultipleSourceFlags::from_bank(bank),
    };
    if let Some((slot, source, kind)) = current {
        body = body.child(source_row(
            &row_ctx,
            view,
            cx,
            slot,
            source,
            kind,
            selected.is_some(),
        ));
        body = append_source_route_rows(&row_ctx, view, cx, body, view_data, source, kind);
    }
    if let Some(source) = selected {
        let mut inputs = Vec::new();
        visit_inputs(bank, source, |label, mapping, destination| {
            let route = bank
                .routes()
                .iter()
                .find(|r| source.owns(r) && r.destination == destination);
            if route.is_none()
                && bank.routes().len() >= hex_project::MAX_MODULATION_ROUTES_PER_DEVICE
            {
                return;
            }
            let ModulationDestination::Modulator {
                module_type,
                parameter,
                ..
            } = destination
            else {
                return;
            };
            let key = match mapping {
                MappingTarget::Macro(m) => format!("map-macro-{}-{}", id.value(), m.value()),
                MappingTarget::MacroFour(m, p) => {
                    format!("map-macro-4-{}-{}-{}", id.value(), m.value(), p.value())
                }
                MappingTarget::LfoRate(m) => format!("map-lfo-rate-{}-{}", id.value(), m.value()),
                MappingTarget::CompositionInput(m, _) => {
                    let kind = if module_type == math::TYPE_ID {
                        "math"
                    } else {
                        "mix"
                    };
                    let input = composition_input_name(module_type, parameter)
                        .expect("known modulation input");
                    format!("map-{kind}-{input}-{}-{}", id.value(), m.value())
                }
                _ => return,
            };
            let target = target_drag::Target {
                device: id,
                source,
                mapping,
            };
            inputs.push(mapping_button(
                view,
                cx,
                key,
                theme::text(label),
                target,
                route,
                revision,
            ));
        });
        body = body.children(inputs);
    }
    let depth_preview = target_drag::preview(view, id);
    let mut modulator_index = 0usize;
    for source in bank.sources() {
        let Some(kind) = slot_source_kind(source) else {
            modulator_index += 1;
            slot_cfg.slots.push(hex_widgets::HostSlotItem {
                id: format!("mod-{}", source.id.value()).into(),
                label: format!("unsupported {modulator_index}").into(),
                value: "unsupported".into(),
                accent_color: theme::color_in(active_theme, theme::PaletteRole::Border),
                enabled: false,
                armed: false,
                unsupported: true,
                preview: hex_widgets::HostSlotPreview::Level(0.0),
                modulation_ring: None,
                interactive: None,
            });
            continue;
        };
        if is_macro_kind(kind) {
            continue;
        }
        modulator_index += 1;
        let color = theme::element_colors(active_theme, source.color).accent;
        let (preview, value, base) = slot_preview_and_value(source, kind);
        let ring = source_ring(depth_preview, bank, source.id, base, color);
        let slot_id = format!("mod-{}", source.id.value());
        let armed = selected.is_some_and(|output| output.source == source.id);
        let interactive = slot_interactive_overlay(
            view,
            cx,
            SlotOverlaySpec {
                device: id,
                source,
                color,
                kind,
                slot_id: &slot_id,
                generation,
                revision,
            },
        );
        slot_cfg.slots.push(hex_widgets::HostSlotItem {
            id: slot_id.into(),
            label: format!("{} {modulator_index}", kind.label()).into(),
            value: value.into(),
            accent_color: color,
            enabled: source.enabled,
            armed,
            unsupported: false,
            preview,
            modulation_ring: ring,
            interactive: Some(interactive),
        });
    }
    if bank.sources().len() < hex_project::MAX_MODULATORS_PER_DEVICE
        && hex_engine::device_available_modulation_outputs(device) > 0
    {
        let target = ModulatorTarget {
            generation,
            revision,
            owner: view.device_panel.owner,
            device: id,
        };
        slot_cfg.set_add_slots(|index| {
            add_slot(active_theme, format!("add-modulator-{}", id.value()), index)
                .on_click(
                    cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                        cx.stop_propagation();
                        open_add_menu(view, target, is_effect, event.position(), window, cx);
                    }),
                )
                .into_any_element()
        });
    }
    if current.is_some() || selected.is_some() {
        slot_cfg.detail = Some(
            div()
                .id("device-modulator-scroll")
                .debug_selector(|| "device-modulator-scroll".into())
                .flex()
                .flex_col()
                // Give the destination controls their space back during mapping.
                .w(px(if selected.is_some() { 104. } else { 272. }))
                .h_full()
                .occlude()
                .overflow_y_scroll()
                .child(body)
                .into_any_element(),
        );
    }
    Some(
        MappingControls {
            content: hex_widgets::host_slot_panel(slot_cfg),
            editor: cx.entity().downgrade(),
            scope: MappingScope::Panel(id),
            generation,
        }
        .into_any_element(),
    )
}

// Both the browser and the selected source's assignment list skip cycles.
fn visit_inputs(
    bank: &DeviceModulation,
    source: MappingOutput,
    mut add: impl FnMut(String, MappingTarget, ModulationDestination),
) {
    if voice_source(bank, source.source) {
        return;
    }
    let blocked: Vec<_> = bank.source_route_ancestors(source.source).collect();
    for (i, slot) in bank.sources().iter().enumerate() {
        let id = slot.id;
        if blocked.contains(&id) || per_voice(&slot.state) {
            continue;
        }
        let n = i + 1;
        let ty = slot.state.type_id();
        match ty {
            manual::TYPE_ID => add(
                format!("macro {n} value"),
                MappingTarget::Macro(id),
                macro_destination(id),
            ),
            lfo::TYPE_ID => add(
                format!("lfo {n} rate"),
                MappingTarget::LfoRate(id),
                lfo_rate_destination(id),
            ),
            macro_four::TYPE_ID => {
                for param in macro_four::VALUE_PARAMETERS {
                    add(
                        format!("macro-4 {n} control {}", param.value()),
                        MappingTarget::MacroFour(id, param),
                        macro_four_destination(id, param),
                    );
                }
            }
            math::TYPE_ID | mix::TYPE_ID => {
                for param in [mix::INPUT_A, mix::INPUT_B, mix::BLEND] {
                    if let Some(input) = composition_input_name(ty, param) {
                        let kind = if ty == math::TYPE_ID { "math" } else { "mix" };
                        add(
                            format!("{kind} {n} {input}"),
                            MappingTarget::CompositionInput(id, param),
                            composition_destination(id, ty, param),
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

fn add_slot(
    active_theme: theme::ActiveTheme,
    key: String,
    index: usize,
) -> gpui::Stateful<gpui::Div> {
    let key = if index == 0 {
        key
    } else {
        format!("{key}-{index}")
    };
    let style = theme::device_style(active_theme, theme::DeviceStyleRole::Control);
    div()
        .id(ElementId::Name(key.clone().into()))
        .debug_selector(move || key.clone())
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(hex_widgets::DEVICE_CORNER_RADIUS - 1.0))
        .border_1()
        .border_color(rgb(style.muted))
        .text_size(px(16.0))
        .text_color(rgb(style.text))
        .cursor_pointer()
        .hover(move |slot| {
            slot.bg(rgb(style.surface))
                .border_color(rgb(style.focus_marker))
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(theme::text("+"))
}
