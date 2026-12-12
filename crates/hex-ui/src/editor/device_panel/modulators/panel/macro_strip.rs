//! Macro host-slot strip layout for native and VST3 device panels.
use super::super::*;
use super::slots::{
    SlotOverlaySpec, effective_macro_slot_value, is_macro_kind, resolve_host_gain_stages,
    slot_interactive_overlay, slot_preview_and_value, slot_source_kind, source_ring,
};

pub(super) fn macro_panel_with_targets(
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
    let generation = view.project_generation;
    let bank = device.modulation();
    if !is_effect && bank.is_empty() && !hex_engine::instrument_modulation_supported(device.state())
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
        !has_target && bank.is_empty(),
    );
    let host_gain_available = host_gains.input || host_gains.output;
    if !has_target && !host_gain_available && bank.is_empty() {
        return None;
    }
    let mut cfg = hex_widgets::HostSlotPanelConfig::new(
        "device-macro-slots",
        "macros",
        "no macros",
        theme::device_style(active_theme, theme::DeviceStyleRole::Control),
    );
    let armed_macro = selected.is_some_and(|output| {
        bank.sources().iter().any(|source| {
            source.id == output.source && slot_source_kind(source).is_some_and(is_macro_kind)
        })
    });
    let can_add_macro = (has_target || host_gain_available || !bank.is_empty())
        && bank.sources().len() < hex_project::MAX_MODULATORS_PER_DEVICE
        && hex_engine::device_available_modulation_outputs(device) > 0;
    if armed_macro || can_add_macro {
        let mut header_actions = div().flex().items_center().gap(px(2.0));
        if armed_macro {
            let control = action(
                active_theme,
                format!("macro-done-{}", id.value()),
                theme::text("done"),
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                cx.stop_propagation();
                view.device_panel.mapping_source = None;
                cx.notify();
            }));
            header_actions = header_actions.child(control);
        }
        if can_add_macro {
            let control = action(
                active_theme,
                format!("add-macro-{}", id.value()),
                theme::text("+"),
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                cx.stop_propagation();
                submit(view, generation, revision, id, Edit::Add(SourceKind::Macro));
                cx.notify();
            }));
            header_actions = header_actions.child(control);
        }
        cfg.header_action = Some(header_actions.into_any_element());
    }
    let mut macro_index = 0usize;
    for source in bank.sources() {
        let Some(kind) = slot_source_kind(source) else {
            continue;
        };
        if !is_macro_kind(kind) {
            continue;
        }
        macro_index += 1;
        let color = theme::element_colors(active_theme, source.color).accent;
        let (preview, value, base) = if matches!(kind, SourceKind::Macro) {
            let eff = effective_macro_slot_value(bank, source);
            (
                hex_widgets::HostSlotPreview::MacroDial(eff),
                format!("{:.0}%", eff * 100.0),
                eff,
            )
        } else {
            slot_preview_and_value(source, kind)
        };
        let ring = source_ring(bank, source.id, base, color);
        let slot_id = format!("macro-{}", source.id.value());
        let armed = selected.is_some_and(|output| output.source == source.id);
        let interactive = slot_interactive_overlay(
            view,
            cx,
            SlotOverlaySpec {
                device: id,
                source_id: source.id,
                live_color: source.enabled.then_some(color),
                kind,
                slot_id: &slot_id,
                armed,
                generation,
                revision,
            },
        );
        cfg.slots.push(hex_widgets::HostSlotItem {
            id: slot_id.into(),
            label: format!("m{macro_index}").into(),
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
    Some(hex_widgets::host_slot_panel(cfg).into_any_element())
}
