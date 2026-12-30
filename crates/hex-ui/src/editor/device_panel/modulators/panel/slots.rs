//! Modulator/macro host-slot previews, host gain availability, and interactive slot overlays.
use super::super::*;

pub(super) fn slot_preview_and_value(
    source: &hex_project::Modulator,
    kind: SourceKind,
) -> (hex_widgets::HostSlotPreview, String, f32) {
    match kind {
        SourceKind::Macro => {
            let v =
                manual::Settings::decode(&source.state).map_or(0.0, |s| s.value.clamp(0.0, 1.0));
            (
                hex_widgets::HostSlotPreview::MacroDial(v),
                format!("{:.0}%", v * 100.0),
                v,
            )
        }
        SourceKind::MacroFour => {
            let v = macro_four::Settings::decode(&source.state)
                .map_or(0.0, |s| s.values[0].clamp(0.0, 1.0));
            (
                hex_widgets::HostSlotPreview::MacroDial(v),
                format!("{:.0}%", v * 100.0),
                v,
            )
        }
        SourceKind::Button => {
            let on = manual_button::decode(&source.state).unwrap_or(false);
            (
                hex_widgets::HostSlotPreview::Toggle(on),
                if on { "on".into() } else { "off".into() },
                if on { 1.0 } else { 0.0 },
            )
        }
        SourceKind::Buttons => {
            let active = buttons::Settings::decode(&source.state)
                .map_or(0, |s| s.on.into_iter().filter(|on| *on).count());
            (
                hex_widgets::HostSlotPreview::Toggle(active > 0),
                format!("{active}/{}", buttons::OUTPUT_COUNT),
                active as f32 / buttons::OUTPUT_COUNT as f32,
            )
        }
        SourceKind::Lfo => {
            let (wf, text) = lfo::Settings::decode(&source.state).map_or(
                (hex_widgets::HostSlotWaveform::Sine, "lfo".into()),
                |s| {
                    let wf = match s.waveform {
                        lfo::Waveform::Sine => hex_widgets::HostSlotWaveform::Sine,
                        lfo::Waveform::Triangle => hex_widgets::HostSlotWaveform::Triangle,
                        lfo::Waveform::RisingRamp => hex_widgets::HostSlotWaveform::Ramp,
                        lfo::Waveform::Square => hex_widgets::HostSlotWaveform::Square,
                    };
                    let text = match s.rate {
                        lfo::Rate::Hertz(hz) => format!("{hz:.1} hz"),
                        lfo::Rate::BeatsPerCycle(beats) => format!("{beats:.2} b"),
                    };
                    (wf, text)
                },
            );
            (hex_widgets::HostSlotPreview::Waveform(wf), text, 0.5)
        }
        SourceKind::Random => {
            let text = random::Settings::decode(&source.state).map_or_else(
                |_| "rnd".into(),
                |s| match s.rate {
                    random::Rate::Hertz(hz) => format!("{hz:.1} hz"),
                    random::Rate::BeatsPerCycle(beats) => format!("{beats:.2} b"),
                },
            );
            (
                hex_widgets::HostSlotPreview::Waveform(hex_widgets::HostSlotWaveform::Random),
                text,
                0.5,
            )
        }
        SourceKind::AhdRelease | SourceKind::Adsr | SourceKind::Ramp => (
            hex_widgets::HostSlotPreview::Waveform(hex_widgets::HostSlotWaveform::Envelope),
            kind.label().to_owned(),
            0.5,
        ),
        SourceKind::Curve => (
            hex_widgets::HostSlotPreview::Waveform(hex_widgets::HostSlotWaveform::Envelope),
            curve::Settings::decode(&source.state).map_or_else(
                |_| "unavailable".into(),
                |s| match s.options.unit {
                    curve::Unit::Beats => curve_editor::length_label(s.sixteenths).into(),
                    curve::Unit::Hertz => "hz".into(),
                    curve::Unit::Kilohertz => "khz".into(),
                    curve::Unit::Pitch => "pitch".into(),
                    curve::Unit::Hold => "hold".into(),
                },
            ),
            0.5,
        ),
        SourceKind::Steps => (
            hex_widgets::HostSlotPreview::Waveform(hex_widgets::HostSlotWaveform::Steps),
            "steps".into(),
            0.5,
        ),
        SourceKind::Follower | SourceKind::AudioRate => (
            hex_widgets::HostSlotPreview::Level(0.5),
            kind.label().to_owned(),
            0.5,
        ),
        SourceKind::Math | SourceKind::Mix | SourceKind::NoteCounter => (
            hex_widgets::HostSlotPreview::Level(0.5),
            kind.label().to_owned(),
            0.5,
        ),
        SourceKind::NoteSnapshots => {
            let count =
                note_snapshots::Settings::decode(&source.state).map_or(0, |s| s.snapshots.len());
            (
                hex_widgets::HostSlotPreview::Level(
                    (count as f32 / note_snapshots::MAX_NOTES as f32).clamp(0.0, 1.0),
                ),
                format!("{count} notes"),
                0.0,
            )
        }
    }
}

pub(super) fn slot_source_kind(source: &hex_project::Modulator) -> Option<SourceKind> {
    SourceKind::from_state(&source.state)
}

pub(super) fn source_ring(
    preview: Option<(ModulationRouteId, ModulationAmount)>,
    bank: &DeviceModulation,
    source_id: ModulationSourceId,
    base: f32,
    color: u32,
) -> Option<hex_widgets::HostSlotModulationRing> {
    let delta = bank
        .routes()
        .iter()
        .filter(|route| route.enabled && route.source == source_id)
        .map(|route| bank.scaled_amount(&display_route(*route, preview)))
        .next()?;
    Some(hex_widgets::HostSlotModulationRing { base, delta, color })
}

pub(super) fn is_macro_kind(kind: SourceKind) -> bool {
    matches!(
        kind,
        SourceKind::Macro | SourceKind::MacroFour | SourceKind::Button | SourceKind::Buttons
    )
}

pub(super) fn resolve_host_gain_stages(
    view: &mut EditorView,
    id: DeviceId,
    generation: u64,
    revision: u64,
    needed: bool,
) -> HostGainStages {
    if !needed {
        return HostGainStages::default();
    }
    let Some(state) = view.state.as_ref() else {
        return HostGainStages::default();
    };
    let cache = &mut view.device_panel.host_gain_mapping_availability;
    if let Some(cached) = cache.as_ref().filter(|entry| {
        entry.device == id && entry.generation == generation && entry.revision == revision
    }) {
        return cached.stages;
    }
    let effect = hex_engine::project_device_host_gain_modulation_supported(&state.project, id);
    let stages = HostGainStages {
        input: effect,
        output: effect
            || hex_engine::project_device_instrument_output_modulation_supported(
                &state.project,
                id,
            ),
    };
    *cache = Some(HostGainMappingAvailability {
        device: id,
        generation,
        revision,
        stages,
    });
    stages
}

pub(super) fn effective_macro_slot_value(
    preview: Option<(ModulationRouteId, ModulationAmount)>,
    bank: &DeviceModulation,
    source: &hex_project::Modulator,
) -> f32 {
    let base = manual::Settings::decode(&source.state).map_or(0.0, |s| s.value.clamp(0.0, 1.0));
    let mut delta = 0.0_f64;
    for route in bank.routes() {
        if !route.enabled {
            continue;
        }
        let targets_this = matches!(
            route.destination,
            ModulationDestination::Modulator {
                source: target,
                module_type: manual::TYPE_ID,
                parameter: manual::VALUE_PARAMETER,
            } if target == source.id
        );
        if !targets_this {
            continue;
        }
        let Some(upstream) = bank.sources().iter().find(|s| s.id == route.source) else {
            continue;
        };
        if !upstream.enabled {
            continue;
        }
        if let Some(contribution) =
            route_static_contribution(upstream, &display_route(*route, preview))
        {
            delta += f64::from(contribution);
        }
    }
    (f64::from(base) + delta).clamp(0.0, 1.0) as f32
}

pub(super) struct SlotOverlaySpec<'a> {
    pub(super) device: DeviceId,
    pub(super) source: &'a Modulator,
    pub(super) color: u32,
    pub(super) kind: SourceKind,
    pub(super) slot_id: &'a str,
    pub(super) generation: u64,
    pub(super) revision: u64,
}

pub(super) fn slot_interactive_overlay(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    spec: SlotOverlaySpec<'_>,
) -> hex_widgets::HostSlotInteraction {
    let SlotOverlaySpec {
        device,
        source,
        color,
        kind,
        slot_id,
        generation,
        revision,
    } = spec;
    let source_id = source.id;
    let focus = view
        .device_panel
        .modulator_slot_focus
        .entry((device, source_id))
        .or_insert_with(|| cx.focus_handle().tab_stop(true).tab_index(0))
        .clone();
    let click_focus = focus.clone();
    let map_focus = focus.clone();
    let selected = view.device_panel.selected_modulator == Some((device, source_id));
    let select = move |view: &mut EditorView, window: &mut Window, cx: &mut Context<EditorView>| {
        if view.project_generation != generation {
            return;
        }
        select_source(view, Some((device, source_id)));
        if is_macro_kind(kind) {
            window.dispatch_action(Box::new(hex_widgets::ShowModulators), cx);
        }
        cx.notify();
    };
    let selector = format!("host-slot-action-{slot_id}");
    let focus_marker = theme::device_style(&*cx, theme::DeviceStyleRole::Control).focus_marker;
    let output = view
        .device_panel
        .mapping_source
        .filter(|(id, key)| *id == device && key.source == source_id)
        .map_or_else(|| MappingOutput::main(source_id), |(_, key)| key);
    let graphic = live::graphic(view, cx, device, source, kind, color, live::ViewSize::Slot);
    let body = div()
        .id(ElementId::Name(selector.clone().into()))
        .debug_selector(move || selector.clone())
        .key_context("hex_modulator_slot")
        .cursor_pointer()
        .size_full()
        .rounded(px(hex_widgets::DEVICE_CORNER_RADIUS - 1.0))
        .border_1()
        .border_color(gpui::transparent_black())
        .when(selected, |el| el.border_color(rgb(focus_marker)))
        .track_focus(&focus)
        .focus(move |slot| slot.border_color(rgb(focus_marker)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |view, _, window, cx| {
            cx.stop_propagation();
            click_focus.focus(window);
            select(view, window, cx);
        }))
        .on_action(cx.listener(move |view, _: &SlotSelect, window, cx| {
            cx.stop_propagation();
            select(view, window, cx);
        }))
        .on_action(cx.listener(move |view, _: &SlotExitModMode, _, cx| {
            if view.device_panel.mapping_source.is_some() {
                select_source(view, view.device_panel.selected_modulator);
            } else if view.device_panel.selected_modulator == Some((device, source_id)) {
                select_source(view, None);
            } else {
                return;
            }
            cx.notify();
            cx.stop_propagation();
        }))
        .on_action(cx.listener(move |view, _: &SlotStepUp, _, cx| match kind {
            SourceKind::Macro => {
                cx.stop_propagation();
                submit(
                    view,
                    generation,
                    revision,
                    device,
                    Edit::MacroValue(source_id, 0.05),
                );
                cx.notify();
            }
            SourceKind::Button => {
                cx.stop_propagation();
                submit(
                    view,
                    generation,
                    revision,
                    device,
                    Edit::ToggleButton(source_id),
                );
                cx.notify();
            }
            _ => {}
        }))
        .on_action(
            cx.listener(move |view, _: &SlotStepDown, _, cx| match kind {
                SourceKind::Macro => {
                    cx.stop_propagation();
                    submit(
                        view,
                        generation,
                        revision,
                        device,
                        Edit::MacroValue(source_id, -0.05),
                    );
                    cx.notify();
                }
                SourceKind::Button => {
                    cx.stop_propagation();
                    submit(
                        view,
                        generation,
                        revision,
                        device,
                        Edit::ToggleButton(source_id),
                    );
                    cx.notify();
                }
                _ => {}
            }),
        )
        .on_action(cx.listener(move |view, _: &SlotRemove, _, cx| {
            cx.stop_propagation();
            submit(
                view,
                generation,
                revision,
                device,
                Edit::RemoveSource(source_id),
            );
            cx.notify();
        }))
        .on_key_down(move |event, window, cx| {
            let mods = event.keystroke.modifiers;
            if event.keystroke.key == "tab" && !mods.control && !mods.alt && !mods.platform {
                if mods.shift {
                    window.focus_prev();
                } else {
                    window.focus_next();
                }
                cx.stop_propagation();
            }
        })
        .into_any_element();
    let map = super::map_button::MapButton::new(
        view,
        cx,
        device,
        output,
        format!("slot-map-{slot_id}"),
        color,
    )
    .in_slot(map_focus)
    .into_any_element();
    hex_widgets::HostSlotInteraction { body, graphic, map }
}
