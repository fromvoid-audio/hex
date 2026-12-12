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
                format!("{active}/4"),
                active as f32 / 4.0,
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
            let text = random::Settings::decode(&source.state)
                .map_or_else(|_| "rnd".into(), |s| format!("{:.1} hz", s.rate_hz));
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
        SourceKind::Steps => (
            hex_widgets::HostSlotPreview::Waveform(hex_widgets::HostSlotWaveform::Steps),
            "steps".into(),
            0.5,
        ),
        SourceKind::Follower | SourceKind::AudioRate | SourceKind::NotePressure => (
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
    match source.state.type_id() {
        lfo::TYPE_ID => Some(SourceKind::Lfo),
        follower::TYPE_ID => Some(SourceKind::Follower),
        manual::TYPE_ID => Some(SourceKind::Macro),
        macro_four::TYPE_ID => Some(SourceKind::MacroFour),
        random::TYPE_ID => Some(SourceKind::Random),
        audio_rate::TYPE_ID => Some(SourceKind::AudioRate),
        pressure::TYPE_ID => Some(SourceKind::NotePressure),
        manual_button::TYPE_ID => Some(SourceKind::Button),
        math::TYPE_ID => Some(SourceKind::Math),
        buttons::TYPE_ID => Some(SourceKind::Buttons),
        mix::TYPE_ID => Some(SourceKind::Mix),
        note_counter::TYPE_ID => Some(SourceKind::NoteCounter),
        note_snapshots::TYPE_ID => Some(SourceKind::NoteSnapshots),
        ramp::TYPE_ID => Some(SourceKind::Ramp),
        ahd_release::TYPE_ID => Some(SourceKind::AhdRelease),
        adsr::TYPE_ID => Some(SourceKind::Adsr),
        steps::TYPE_ID => Some(SourceKind::Steps),
        _ => None,
    }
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
        .map(|route| display_route(*route, preview).amount.get())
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
    pub(super) source_id: ModulationSourceId,
    pub(super) live_color: Option<u32>,
    pub(super) kind: SourceKind,
    pub(super) slot_id: &'a str,
    pub(super) armed: bool,
    pub(super) generation: u64,
    pub(super) revision: u64,
}

pub(super) fn slot_interactive_overlay(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    spec: SlotOverlaySpec<'_>,
) -> AnyElement {
    let SlotOverlaySpec {
        device,
        source_id,
        live_color,
        kind,
        slot_id,
        armed,
        generation,
        revision,
    } = spec;
    let focus = view
        .device_panel
        .modulator_slot_focus
        .entry((device, source_id))
        .or_insert_with(|| cx.focus_handle().tab_stop(true).tab_index(0))
        .clone();
    let click_focus = focus.clone();
    let selector = format!("host-slot-action-{slot_id}");
    let focus_marker = theme::device_style(&*cx, theme::DeviceStyleRole::Control).focus_marker;
    let output = MappingOutput::main(source_id);
    let indicator = live_color
        .map(|color| live::indicator(view, cx, device, live::Signal::Source(source_id), color));
    div()
        .id(ElementId::Name(selector.clone().into()))
        .debug_selector(move || selector.clone())
        .key_context("hex_modulator_slot")
        .cursor_pointer()
        .size_full()
        .rounded(px(hex_widgets::DEVICE_CORNER_RADIUS - 1.0))
        .border_1()
        .border_color(gpui::transparent_black())
        .children(indicator)
        .track_focus(&focus)
        .focus(move |slot| slot.border_color(rgb(focus_marker)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |view, _, window, cx| {
            cx.stop_propagation();
            click_focus.focus(window);
            if view.project_generation != generation {
                return;
            }
            view.device_panel.mapping_source = (!armed).then_some((device, output));
            cx.notify();
        }))
        .on_action(cx.listener(move |view, _: &SlotArmToggle, _, cx| {
            cx.stop_propagation();
            if view.project_generation == generation {
                let currently_armed = view.device_panel.mapping_source == Some((device, output));
                view.device_panel.mapping_source = (!currently_armed).then_some((device, output));
                cx.notify();
            }
        }))
        .on_action(cx.listener(move |view, _: &SlotExitModMode, _, cx| {
            if view.device_panel.mapping_source.take().is_some() {
                cx.notify();
                cx.stop_propagation();
            }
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
        .into_any_element()
}
