//! Modulator parameter target overlays and destination helpers.
use super::*;

pub(in crate::editor) fn target_overlay(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    target: &NativeDeviceParameterView,
) -> Option<AnyElement> {
    let mapping = native_mapping_overlay(view, cx, device, target);
    let feedback = modulation_feedback_overlay(cx, view, device, target);
    combine_overlays(mapping, feedback)
}

fn combine_overlays(
    mapping: Option<AnyElement>,
    feedback: Option<AnyElement>,
) -> Option<AnyElement> {
    match (mapping, feedback) {
        (Some(mapping), Some(feedback)) => Some(
            div()
                .absolute()
                .inset_0()
                .child(feedback)
                .child(mapping)
                .into_any_element(),
        ),
        (mapping, feedback) => mapping.or(feedback),
    }
}

fn native_mapping_overlay(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    target: &NativeDeviceParameterView,
) -> Option<AnyElement> {
    let (owner, source) = view.device_panel.mapping_source?;
    let is_peer = owner != device;
    let state = view.state.as_ref()?;
    let owner_device = state.project.device(owner)?;
    let bank = owner_device.modulation();
    let parameter = target.descriptor.id;
    let source_slot = bank.sources().iter().find(|row| source.valid_for(row))?;
    if !target.enabled
        || !target
            .semantics
            .is_some_and(|semantics| semantics.modulation == ParameterModulation::SampleRate)
    {
        return None;
    }
    if !is_peer
        && !voice_route_allowed(
            owner_device,
            source.source,
            ModulationDestination::Device {
                device_type: owner_device.state().type_id(),
                target: DeviceAutomationTarget::Parameter(parameter),
                vst3_class: None,
            },
        )
    {
        return None;
    }
    if is_peer
        && (!source_supports_daw_wide_targets(source_slot)
            || peer_route_would_cycle(&state.project, owner, device))
    {
        return None;
    }
    let assigned = bank.routes().iter().find(|route| {
        source.owns(route)
            && if is_peer {
                matches!(
                    route.destination,
                    ModulationDestination::PeerDevice {
                        device: peer_id,
                        target: DeviceAutomationTarget::Parameter(id),
                        ..
                    } if peer_id == device && id == parameter
                )
            } else {
                matches!(
                    route.destination,
                    ModulationDestination::Device {
                        target: DeviceAutomationTarget::Parameter(id),
                        ..
                    } if id == parameter
                )
            }
    });
    if assigned.is_none() && bank.routes().len() >= hex_project::MAX_MODULATION_ROUTES_PER_DEVICE {
        return None;
    }
    let accent_color = source_accent_color(&*cx, bank, source.source);
    let mapping = if is_peer {
        MappingTarget::PeerDevice(device, parameter)
    } else {
        MappingTarget::Device(parameter)
    };
    let target = target_drag::Target {
        device: owner,
        source,
        mapping,
    };
    Some(mapped_target_overlay(
        view,
        cx,
        target,
        assigned,
        MappedTargetOverlaySpec {
            revision: state.revision,
            accent_color,
            selector: format!("map-target-{}-{}", device.value(), parameter.value()),
            depth_selector: format!("map-depth-{}-{}", device.value(), parameter.value()),
        },
    ))
}

/// Mapping target and live movement for one mixer control showing `value`.
pub(in crate::editor) fn mixer_target_overlay(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    mixer_target: MixerModulationTarget,
    control: &Entity<hex_widgets::NumericControl>,
    value: f32,
) -> Option<AnyElement> {
    let mapping = mixer_mapping_overlay(view, cx, mixer_target);
    let feedback = mixer_feedback_overlay(view, cx, mixer_target, control, value);
    combine_overlays(mapping, feedback)
}

fn mixer_feedback_overlay(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    mixer_target: MixerModulationTarget,
    control: &Entity<hex_widgets::NumericControl>,
    value: f32,
) -> Option<AnyElement> {
    let external = external_routes(view, |destination| {
        *destination == ModulationDestination::Mixer(mixer_target)
    });
    let selected = view.device_panel.mapping_source.map(|(_, source)| source);
    let range = combined_reach(
        theme::ActiveTheme::get(cx),
        external.iter().map(|e| (e.source, e.route)),
        selected,
    )?;
    let routes = external.iter().map(|e| (e.owner, e.route)).collect();
    let feedback = live::mixer_indicator(view, cx, mixer_target, routes, range, control, value);
    Some(
        div()
            .absolute()
            .inset_0()
            .child(feedback)
            .into_any_element(),
    )
}

fn mixer_mapping_overlay(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    mixer_target: MixerModulationTarget,
) -> Option<AnyElement> {
    let (owner, source) = view.device_panel.mapping_source?;
    let state = view.state.as_ref()?;
    let bank = state.project.device(owner)?.modulation();
    let source_slot = bank.sources().iter().find(|row| source.valid_for(row))?;
    if !source_supports_daw_wide_targets(source_slot) {
        return None;
    }
    let assigned = bank.routes().iter().find(|route| {
        source.owns(route) && route.destination == ModulationDestination::Mixer(mixer_target)
    });
    if assigned.is_none() && bank.routes().len() >= hex_project::MAX_MODULATION_ROUTES_PER_DEVICE {
        return None;
    }
    let accent_color = source_accent_color(&*cx, bank, source.source);
    let suffix = match mixer_target {
        MixerModulationTarget::TrackGain(id) => format!("track-gain-{}", id.value()),
        MixerModulationTarget::TrackPan(id) => format!("track-pan-{}", id.value()),
        MixerModulationTarget::TrackSend {
            track,
            return_track,
        } => format!("track-send-{}-{}", track.value(), return_track.value()),
        MixerModulationTarget::ReturnGain(id) => format!("return-gain-{}", id.value()),
        MixerModulationTarget::ReturnPan(id) => format!("return-pan-{}", id.value()),
        MixerModulationTarget::MainGain => "main-gain".into(),
    };
    let target = target_drag::Target {
        device: owner,
        source,
        mapping: MappingTarget::Mixer(mixer_target),
    };
    Some(mapped_target_overlay(
        view,
        cx,
        target,
        assigned,
        MappedTargetOverlaySpec {
            revision: state.revision,
            accent_color,
            selector: format!("map-mixer-{suffix}"),
            depth_selector: format!("map-mixer-depth-{suffix}"),
        },
    ))
}

pub(in crate::editor) fn vst3_target_overlay(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    row: &hex_session::service::PluginParameterRow,
    control: &'static str,
) -> Option<AnyElement> {
    let mapping = vst3_mapping_overlay(view, cx, device, row, control);
    let target = DeviceAutomationTarget::Vst3 { parameter: row.id };
    let feedback = target_feedback(view, cx, device, target, row.normalized as f32, None);
    combine_overlays(mapping, feedback)
}

fn vst3_mapping_overlay(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    row: &hex_session::service::PluginParameterRow,
    control: &'static str,
) -> Option<AnyElement> {
    let (_, source) = view
        .device_panel
        .mapping_source
        .filter(|(owner, _)| *owner == device)?;
    let mapping = vst3_parameters::mapping_target(view, device, row)?;
    let state = view.state.as_ref()?;
    let bank = state.project.device(device)?.modulation();
    if !bank.sources().iter().any(|slot| source.valid_for(slot)) {
        return None;
    }
    let assigned = bank.routes().iter().find(|route| {
        source.owns(route)
            && matches!(
                route.destination,
                ModulationDestination::Device {
                    target: DeviceAutomationTarget::Vst3 { parameter }, vst3_class: Some(class), ..
                } if parameter == mapping.parameter && class == mapping.class
            )
    });
    if assigned.is_none() && bank.routes().len() >= hex_project::MAX_MODULATION_ROUTES_PER_DEVICE {
        return None;
    }
    let accent_color = source_accent_color(&*cx, bank, source.source);
    Some(mapped_target_overlay(
        view,
        cx,
        target_drag::Target {
            device,
            source,
            mapping: MappingTarget::Vst3(mapping),
        },
        assigned,
        MappedTargetOverlaySpec {
            revision: state.revision,
            accent_color,
            selector: format!("map-vst3-{control}-{}-{}", device.value(), row.id),
            depth_selector: format!("map-vst3-{control}-depth-{}-{}", device.value(), row.id),
        },
    ))
}

pub(in crate::editor) struct MappedTargetOverlaySpec {
    pub(super) revision: u64,
    pub(super) accent_color: u32,
    pub(super) selector: String,
    pub(super) depth_selector: String,
}

pub(in crate::editor) fn mapped_target_overlay(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    target: target_drag::Target,
    assigned: Option<&DeviceModulationRoute>,
    spec: MappedTargetOverlaySpec,
) -> AnyElement {
    let MappedTargetOverlaySpec {
        revision,
        accent_color,
        selector,
        depth_selector,
    } = spec;
    let display = target_drag::displayed_depth(view, target, assigned);
    let affected = affected_color(&*cx);
    let control = div()
        .id(ElementId::Name(selector.clone().into()))
        .debug_selector(move || selector.clone())
        .absolute()
        .inset_0()
        .map(|control| {
            if display.is_some() {
                let selector = format!("{depth_selector}-affected");
                control.border_2().border_color(rgb(affected)).child(
                    div()
                        .absolute()
                        .inset_0()
                        .debug_selector(move || selector.clone())
                        .bg(gpui::Hsla::from(rgb(affected)).opacity(0.18)),
                )
            } else {
                control
                    .border_1()
                    .border_color(gpui::Hsla::from(rgb(accent_color)).opacity(0.35))
            }
        })
        .children(display.map(|depth| {
            let label = mapping_depth_text(view, target, assigned, depth);
            let selector = format!("{depth_selector}-{label}");
            div()
                .absolute()
                .top_0()
                .right_0()
                .px(px(2.0))
                .text_size(px(9.0))
                .bg(rgb(theme::color_in(&*cx, theme::PaletteRole::Background)))
                .text_color(rgb(affected))
                .debug_selector(move || selector.clone())
                .child(theme::text(label))
        }));
    target_drag::attach(view, cx, control, target, assigned, revision).into_any_element()
}

/// Marks what the selected modulator affects, distinct from every other accent
/// on a device. Targets it could reach but does not only get a faint outline.
pub(in crate::editor::device_panel) fn affected_color(theme: impl theme::ThemeSource) -> u32 {
    theme::color_in(theme.active_theme(), theme::PaletteRole::WarmAccent)
}

/// The parameters of `device` that the selected modulator affects.
pub(in crate::editor::device_panel) fn affected_parameters(
    view: &EditorView,
    device: DeviceId,
) -> Vec<ParameterId> {
    let selected = || {
        let (owner, source) = view.device_panel.mapping_source?;
        let bank = view.state.as_ref()?.project.device(owner)?.modulation();
        Some((owner, source, bank))
    };
    let Some((owner, source, bank)) = selected() else {
        return Vec::new();
    };
    bank.routes()
        .iter()
        .filter(|route| source.owns(route))
        .filter_map(|route| match route.destination {
            ModulationDestination::Device {
                target: DeviceAutomationTarget::Parameter(id),
                ..
            } if owner == device => Some(id),
            ModulationDestination::PeerDevice {
                device: peer,
                target: DeviceAutomationTarget::Parameter(id),
                ..
            } if peer == device => Some(id),
            _ => None,
        })
        .collect()
}

pub(super) fn source_accent_color(
    theme: impl theme::ThemeSource,
    bank: &DeviceModulation,
    source_id: ModulationSourceId,
) -> u32 {
    let active_theme = theme.active_theme();
    bank.sources()
        .iter()
        .find(|slot| slot.id == source_id)
        .map_or_else(
            || theme::color_in(active_theme, theme::PaletteRole::Primary),
            |slot| theme::element_colors(active_theme, slot.color).accent,
        )
}

pub(super) fn display_route(
    mut route: DeviceModulationRoute,
    preview: Option<(ModulationRouteId, ModulationAmount)>,
) -> DeviceModulationRoute {
    if let Some((id, amount)) = preview
        && route.id == id
    {
        route.amount = amount;
    }
    route
}

pub(super) fn static_source_output(source: &Modulator, output: ModulationOutputId) -> Option<f32> {
    match source.state.type_id() {
        manual::TYPE_ID if output == ModulationOutputId::MAIN => {
            manual::Settings::decode(&source.state)
                .ok()
                .map(|settings| settings.value.clamp(0.0, 1.0))
        }
        macro_four::TYPE_ID => {
            let index = macro_four::VALUE_PARAMETERS.iter().position(|&parameter| {
                macro_four::output_for_parameter(parameter) == Some(output)
            })?;
            macro_four::Settings::decode(&source.state)
                .ok()
                .and_then(|settings| settings.values.get(index).copied())
                .map(|v| v.clamp(0.0, 1.0))
        }
        manual_button::TYPE_ID if output == ModulationOutputId::MAIN => {
            manual_button::decode(&source.state)
                .ok()
                .map(|on| if on { 1.0 } else { 0.0 })
        }
        buttons::TYPE_ID => {
            let index = buttons::index_for_output(output)?;
            buttons::Settings::decode(&source.state)
                .ok()
                .and_then(|settings| settings.on.get(index).copied())
                .map(|on| if on { 1.0 } else { 0.0 })
        }
        _ => None,
    }
}

pub(super) fn route_static_contribution(
    source: &Modulator,
    route: &DeviceModulationRoute,
) -> Option<f32> {
    let sample = static_source_output(source, route.output)?;
    Some(route_contribution(sample, route, source))
}

// Button routes are admitted only with the identity range.
pub(super) fn route_contribution(
    sample: f32,
    route: &DeviceModulationRoute,
    source: &Modulator,
) -> f32 {
    hex_engine::ModulationContribution::prepare(
        route.amount.get() * source.scale.get(),
        [route.range.start.get(), route.range.end.get()],
    )
    .map_or(0., |mapping| mapping.sample(sample) as f32)
}

/// Dial or normalized offsets and gain ratios use different units. Project
/// them together only once, after all local and external routes are included.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Offset {
    pub(super) dial: f64,
    pub(super) depth: f64,
}

impl Offset {
    pub(super) fn include(&mut self, route: &DeviceModulationRoute, amount: f32) {
        if route.amount.is_gain_depth() {
            self.depth += f64::from(amount);
        } else {
            self.dial += f64::from(amount);
        }
    }

    pub(super) fn apply(self, base: f32, scale: Option<hex_engine::GainModulationScale>) -> f32 {
        if let Some(scale) = scale {
            return scale.compose(base, self.dial, self.depth);
        }
        let value = (f64::from(base) + self.dial).clamp(0., 1.);
        hex_engine::apply_gain_depth(value, self.depth).clamp(0., 1.) as f32
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct Reach {
    pub(super) low: Offset,
    pub(super) high: Offset,
    pub(super) static_delta: Offset,
    pub(super) color: u32,
}

/// An enabled route that reaches a target from outside its own device.
#[derive(Clone, Copy)]
pub(super) struct ExternalRoute<'a> {
    pub(super) owner: DeviceId,
    pub(super) source: &'a Modulator,
    pub(super) route: DeviceModulationRoute,
}

/// Every enabled route to `destination` from other devices or to the mixer.
pub(super) fn external_routes(
    view: &EditorView,
    destination: impl Fn(&ModulationDestination) -> bool,
) -> Vec<ExternalRoute<'_>> {
    let Some(state) = view.state.as_ref() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for device in state.project.devices() {
        let bank = device.modulation();
        for route in bank.routes() {
            if !route.enabled || !destination(&route.destination) {
                continue;
            }
            if let Some(source) = bank
                .sources()
                .iter()
                .find(|source| source.enabled && source.id == route.source)
            {
                found.push(ExternalRoute {
                    owner: device.id(),
                    source,
                    route: display_route(*route, target_drag::preview(view, device.id())),
                });
            }
        }
    }
    found
}

pub(super) fn peer_routes(
    view: &EditorView,
    device: DeviceId,
    target: DeviceAutomationTarget,
) -> Vec<ExternalRoute<'_>> {
    external_routes(view, |destination| {
        matches!(
            destination,
            ModulationDestination::PeerDevice { device: peer, target: t, .. }
                if *peer == device && *t == target
        )
    })
}

pub(super) fn reach(
    theme: theme::ActiveTheme,
    bank: &DeviceModulation,
    external: &[ExternalRoute<'_>],
    target: DeviceAutomationTarget,
    preview: Option<(ModulationRouteId, ModulationAmount)>,
    added: Option<DeviceModulationRoute>,
    selected: Option<MappingOutput>,
) -> Option<Reach> {
    let own = bank
        .routes()
        .iter()
        .chain(added.iter())
        .filter(|route| {
            route.enabled
                && matches!(route.destination, ModulationDestination::Device { target: t, .. } if t == target)
        })
        .filter_map(|route| {
            let source = bank
                .sources()
                .iter()
                .find(|s| s.enabled && s.id == route.source)?;
            Some((source, display_route(*route, preview)))
        });
    let routes = own.chain(external.iter().map(|e| (e.source, e.route)));
    combined_reach(theme, routes, selected)
}

fn combined_reach<'a>(
    theme: theme::ActiveTheme,
    routes: impl Iterator<Item = (&'a Modulator, DeviceModulationRoute)>,
    selected: Option<MappingOutput>,
) -> Option<Reach> {
    let mut low = Offset::default();
    let mut high = Offset::default();
    let mut static_delta = Offset::default();
    let mut color = None;
    // While assigning, isolate that output's reach. Outside mapping mode
    // show the combined envelope. The live dot always tracks the whole sum.
    let mut focused = None;
    for (source, route) in routes {
        let accent = theme::element_colors(theme, source.color).accent;
        color.get_or_insert(accent);
        let unipolar = matches!(
            source.state.type_id(),
            manual::TYPE_ID
                | macro_four::TYPE_ID
                | manual_button::TYPE_ID
                | buttons::TYPE_ID
                | adsr::TYPE_ID
                | ahd_release::TYPE_ID
                | ramp::TYPE_ID
                | follower::TYPE_ID
        ) || (source.state.type_id() == random::TYPE_ID
            && random::Settings::decode(&source.state).is_ok_and(|settings| !settings.bipolar))
            || (source.state.type_id() == curve::TYPE_ID
                && curve::Settings::decode(&source.state)
                    .is_ok_and(|settings| settings.options.positive))
            || (source.state.type_id() == steps::TYPE_ID
                && steps::Settings::decode(&source.state)
                    .is_ok_and(|settings| settings.options.positive))
            || (source.state.type_id() == lfo::TYPE_ID
                && lfo::Settings::decode(&source.state).is_ok_and(|settings| !settings.bipolar))
            || (source.state.type_id() == note_counter::TYPE_ID
                && note_counter::Settings::decode(&source.state)
                    .is_ok_and(|settings| !settings.bipolar));
        let a = route_contribution(if unipolar { 0.0 } else { -1.0 }, &route, source);
        let b = route_contribution(1.0, &route, source);
        if selected.is_some_and(|s| s.owns(&route)) {
            let mut start = Offset::default();
            let mut end = Offset::default();
            start.include(&route, a.min(b));
            end.include(&route, a.max(b));
            focused = Some((start, end, accent));
        }
        low.include(&route, a.min(b));
        high.include(&route, a.max(b));
        static_delta.include(
            &route,
            route_static_contribution(source, &route).unwrap_or_default(),
        );
    }
    let (low, high, color) = focused.unwrap_or((low, high, color?));
    Some(Reach {
        low,
        high,
        static_delta,
        color,
    })
}

fn modulation_feedback_overlay(
    cx: &mut Context<EditorView>,
    view: &EditorView,
    device: DeviceId,
    parameter: &NativeDeviceParameterView,
) -> Option<AnyElement> {
    let semantics = parameter.semantics?;
    if !parameter.enabled || semantics.modulation != ParameterModulation::SampleRate {
        return None;
    }
    let base = semantics
        .normalization
        .normalize(parameter.descriptor, parameter.value)
        .ok()?;
    target_feedback(
        view,
        cx,
        device,
        DeviceAutomationTarget::Parameter(parameter.descriptor.id),
        base,
        Some(parameter),
    )
}

fn target_feedback(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    target: DeviceAutomationTarget,
    base: f32,
    parameter: Option<&NativeDeviceParameterView>,
) -> Option<AnyElement> {
    let bank = view.state.as_ref()?.project.device(device)?.modulation();
    let external = peer_routes(view, device, target);
    let added = target_drag::new_route(view, device, target);
    let selected = view.device_panel.mapping_source.map(|(_, source)| source);
    let range = reach(
        theme::ActiveTheme::get(cx),
        bank,
        &external,
        target,
        target_drag::preview(view, device),
        added,
        selected,
    )?;
    let selector = parameter.map(|row| {
        format!(
            "param-mod-effective-{}-{}-{}",
            device.value(),
            row.descriptor.id.value(),
            if range.static_delta.depth != 0. {
                gain_depth_text(range.static_delta.depth as f32)
            } else {
                depth_text(range.static_delta.dial as f32)
            }
        )
    });
    let feedback = live::target_indicator(
        view,
        cx,
        device,
        live::Signal::Target(target, base, added),
        external.iter().map(|e| (e.owner, e.route)).collect(),
        range,
        parameter,
    );
    Some(
        div()
            .absolute()
            .inset_0()
            .when_some(selector, |el, name| el.debug_selector(move || name.clone()))
            .child(feedback)
            .into_any_element(),
    )
}

pub(in crate::editor) fn mapping_button(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    selector: String,
    label: SharedString,
    target: target_drag::Target,
    route: Option<&DeviceModulationRoute>,
    revision: u64,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let depth = target_drag::displayed_depth(view, target, route);
    let control = hex_widgets::action(label, theme::action_style(active_theme))
        .id(ElementId::Name(selector.clone().into()))
        .debug_selector(move || selector.clone())
        .relative()
        .px(px(3.0))
        .h(px(15.0))
        .gap(px(3.0))
        .border_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Primary,
        )))
        .child(div().min_w(px(30.0)).children(
            depth.map(|depth| theme::text(mapping_depth_text(view, target, route, depth))),
        ));
    target_drag::attach(view, cx, control, target, route, revision)
}

fn gain_depth_text(value: f32) -> String {
    format!("{:+.1} db", value * hex_engine::GAIN_DEPTH_DB)
}

fn mapping_depth_text(
    view: &EditorView,
    target: target_drag::Target,
    route: Option<&DeviceModulationRoute>,
    value: f32,
) -> String {
    let fixed = route
        .map(|r| r.amount)
        .or_else(|| {
            let project = &view.state.as_ref()?.project;
            let device = project.device(target.device)?;
            mapping_amount(project, device, target.source, target.mapping, value).ok()
        })
        .is_some_and(ModulationAmount::is_gain_depth);
    if fixed {
        gain_depth_text(value)
    } else {
        depth_text(value)
    }
}

pub(in crate::editor) fn depth_text(depth: f32) -> String {
    format!("{:+.0}%", depth * 100.0)
}

pub(in crate::editor) fn vst3_route_destination(
    project: &hex_project::Project,
    id: DeviceId,
    parameter: u32,
    class: [u8; 16],
    replacing: Option<ModulationRouteId>,
) -> Result<ModulationDestination, Invalid> {
    let unsupported = || Invalid("this vst3 parameter does not support sample-rate modulation");
    let location = project.device_location(id).ok_or_else(unsupported)?;
    let device = location.device;
    let target = DeviceAutomationTarget::Vst3 { parameter };
    let is_vst3_effect = location.class == hex_project::DeviceUnitClass::Effect
        && !matches!(location.owner, hex_project::DeviceOwner::Source(_));
    let is_vst3_instrument = location.class == hex_project::DeviceUnitClass::Instrument
        && matches!(location.owner, hex_project::DeviceOwner::Source(_));
    if (!is_vst3_effect && !is_vst3_instrument)
        || device.state().type_id() != hex_lattice_contract::VST3_DEVICE_TYPE_ID
        || device.automation_target_class(target)? != Some(class)
        || device
            .reading_automation()
            .any(|lane| lane.target == target)
    {
        return Err(unsupported());
    }
    if let Some((existing_ids, existing_class)) =
        hex_engine::project_vst3_modulation_targets(device)?
    {
        if existing_class != class {
            return Err(unsupported());
        }
        if !existing_ids.contains(&parameter) {
            let mut remaining = existing_ids;
            if let Some(replacing_id) = replacing {
                remaining.clear();
                for route in device.modulation().routes() {
                    if route.id == replacing_id {
                        continue;
                    }
                    if let ModulationDestination::Device {
                        target: DeviceAutomationTarget::Vst3 { parameter: id },
                        ..
                    } = route.destination
                        && !remaining.contains(&id)
                    {
                        remaining.push(id);
                    }
                }
            }
            if remaining.len() >= 16 {
                return Err(unsupported());
            }
        }
    }
    Ok(ModulationDestination::Device {
        device_type: device.state().type_id(),
        target,
        vst3_class: Some(class),
    })
}

pub(in crate::editor) fn is_button_source(sources: &[Modulator], id: ModulationSourceId) -> bool {
    sources
        .iter()
        .any(|source| source.id == id && manual_button::uses_identity_range(source.state.type_id()))
}

pub(in crate::editor) fn unipolar_range() -> Result<ModulationRange, Invalid> {
    Ok(ModulationRange {
        start: ModulationAmount::new(0.0)?,
        end: ModulationAmount::new(1.0)?,
    })
}

pub(in crate::editor) fn action(
    theme: impl theme::ThemeSource,
    key: String,
    label: SharedString,
) -> Stateful<Div> {
    hex_widgets::action(label, theme::action_style(theme))
        .id(ElementId::Name(key.clone().into()))
        .debug_selector(move || key.clone())
        .px(px(3.0))
        .h(px(15.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}
