//! Selected-device browser. The device panel owns routing and numeric gestures.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) struct BrowserRemap {
    generation: u64,
    revision: u64,
    device: DeviceId,
    source: MappingOutput,
    route: Option<ModulationRouteId>,
}

impl BrowserRemap {
    fn current(self, view: &EditorView) -> bool {
        view.device_panel.selected_device == Some(self.device)
            && self.generation == view.project_generation
            && view
                .state
                .as_ref()
                .is_some_and(|s| s.revision == self.revision)
    }

    fn assign(self, view: &mut EditorView, target: MappingTarget, cx: &mut Context<EditorView>) {
        if view.browser.remap != Some(self) || !self.current(view) {
            return;
        }
        if let MappingTarget::Vst3(t) = target
            && !vst3_parameters::browser_target_current(view, self.device, t, self.route)
        {
            view.error = Some("plug-in parameters changed · choose a destination again".into());
            cx.notify();
            return;
        }
        let edit = self.route.map_or(
            Edit::Map(self.source, target, DEFAULT_MAPPING_DEPTH),
            |id| Edit::Remap(id, target),
        );
        view.browser.remap = None;
        submit(view, self.generation, self.revision, self.device, edit);
        cx.notify();
    }

    fn button(self, key: String, label: String, cx: &mut Context<EditorView>) -> Stateful<Div> {
        action(&*cx, key, theme::text(label)).on_click(cx.listener(move |view, _, _, cx| {
            if self.current(view) {
                view.browser.remap = Some(self);
                cx.notify();
            }
        }))
    }
}

impl EditorView {
    pub(in crate::editor) fn browser_modulators(
        &mut self,
        query: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = theme::ActiveTheme::get(cx);
        let mut panel = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .p(px(5.0))
            .gap(px(5.0))
            .text_size(px(10.0));
        if self.browser.remap.is_some_and(|r| !r.current(self)) {
            self.browser.remap = None;
        }
        let Some((state, location)) = self.state.as_ref().and_then(|state| {
            Some((
                state,
                state
                    .project
                    .device_location(self.device_panel.selected_device?)?,
            ))
        }) else {
            return panel.child(theme::text("select a device"));
        };
        let device = location.device;
        let id = device.id();
        let bank = device.modulation();
        let class = match location.class {
            hex_project::DeviceUnitClass::Instrument => NativeDeviceClass::Instrument,
            hex_project::DeviceUnitClass::Effect => NativeDeviceClass::Effect,
            hex_project::DeviceUnitClass::MidiProcessor => NativeDeviceClass::MidiProcessor,
        };
        let vst = device.state().type_id() == hex_lattice_contract::VST3_DEVICE_TYPE_ID;
        if !vst {
            cache_device_metadata(&mut self.device_panel, device, class);
        }
        let data = self
            .device_panel
            .views
            .get(&id)
            .filter(|(_, cached, _)| cached == device.state())
            .and_then(|(_, _, data)| data.as_ref().ok());
        let title = if vst {
            self.vst3_device_title(device)
        } else {
            theme::text(data.map_or("device", |data| data.name.as_str()))
        };
        panel = panel.child(
            div()
                .flex_shrink_0()
                .truncate()
                .text_color(rgb(theme.color(theme::PaletteRole::Muted)))
                .child(title),
        );
        if bank.sources().is_empty() {
            return panel.child(theme::text("no modulators"));
        }
        if let Some(remap) = self.browser.remap {
            return panel.child(destination_picker(self, device, data, remap, cx));
        }
        let ctx = PanelRowCtx {
            device_id: id,
            maximum_hz: f64::from(state.project.sample_rate()) * 0.5,
            generation: self.project_generation,
            revision: state.revision,
            bank,
            selected: None,
            blocked_targets: &[],
            pressure_selected: false,
            is_effect: class == NativeDeviceClass::Effect,
            multiple: MultipleSourceFlags::from_bank(bank),
        };
        let mut list = div()
            .id(ElementId::Name(
                format!("browser-modulators-{}", id.value()).into(),
            ))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap(px(6.0));
        let mut found = false;
        for (index, source) in bank.sources().iter().enumerate() {
            let kind = slot_source_kind(source);
            let name = format!(
                "{} · {}{}",
                index + 1,
                kind.map_or("unsupported", SourceKind::label),
                if source.enabled { "" } else { " · off" }
            );
            let routes: Vec<_> = bank
                .routes()
                .iter()
                .filter(|r| r.source == source.id)
                .map(|r| {
                    let label = routes::route_destination_label(&ctx, self, data, r)
                        .unwrap_or_else(|| "unavailable".into());
                    (r, label)
                })
                .collect();
            if !name.contains(query)
                && !routes
                    .iter()
                    .any(|(_, label)| label.to_lowercase().contains(query))
            {
                continue;
            }
            found = true;
            let color = theme::element_colors(theme, source.color).accent;
            let source_id = source.id.value();
            let mut group = div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .border_l_1()
                .border_color(rgb(color))
                .pl(px(5.0))
                .gap(px(3.0))
                .debug_selector(move || format!("browser-modulator-{source_id}"))
                .child(div().text_color(rgb(color)).child(theme::text(name)));
            let outputs = kind.map_or(1, |k| k.required_outputs().max(1));
            for number in 1..=outputs {
                let Ok(output) = ModulationOutputId::new(number as u32) else {
                    continue;
                };
                let mapping = MappingOutput {
                    source: source.id,
                    output,
                };
                let choice = BrowserRemap {
                    generation: ctx.generation,
                    revision: ctx.revision,
                    device: id,
                    source: mapping,
                    route: None,
                };
                let prefix = if outputs > 1 {
                    format!("{number} → ")
                } else {
                    String::new()
                };
                let mut assigned = false;
                for (route, label) in routes.iter().filter(|(route, _)| mapping.owns(route)) {
                    assigned = true;
                    let rid = route.id;
                    let mut row = div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(3.0))
                        .flex_shrink_0()
                        .child(div().w_full().truncate().child(theme::text(format!(
                            "{prefix}{label}{}",
                            if route.enabled { "" } else { " · off" }
                        ))));
                    if kind.is_some() {
                        row = row
                            .child(routes::depth_field(
                                &ctx,
                                cx,
                                format!("browser-depth-{}", rid.value()),
                                route,
                            ))
                            .child(
                                BrowserRemap {
                                    route: Some(rid),
                                    ..choice
                                }
                                .button(
                                    format!("browser-remap-{}", rid.value()),
                                    "remap".into(),
                                    cx,
                                ),
                            );
                    }
                    group = group.child(row);
                }
                if !assigned
                    && kind.is_some()
                    && mapping.valid_for(source)
                    && bank.routes().len() < hex_project::MAX_MODULATION_ROUTES_PER_DEVICE
                {
                    group = group.child(choice.button(
                        format!("browser-map-{}-{number}", source.id.value()),
                        format!("{prefix}map"),
                        cx,
                    ));
                }
            }
            list = list.child(group);
        }
        if !found {
            return panel.child(theme::text("no matching modulators"));
        }
        panel.child(list)
    }
}

fn destination_picker(
    view: &EditorView,
    device: &Device,
    data: Option<&NativeDeviceView>,
    choice: BrowserRemap,
    cx: &mut Context<EditorView>,
) -> Div {
    let panel = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap(px(4.0))
        .child(
            action(&*cx, "browser-remap-cancel".into(), theme::text("‹ back")).on_click(
                cx.listener(|view, _, _, cx| {
                    view.browser.remap = None;
                    cx.notify();
                }),
            ),
        )
        .child(theme::text(if choice.route.is_some() {
            "remap to"
        } else {
            "map to"
        }));
    let targets = destinations(view, device, data, choice);
    if targets.is_empty() {
        return panel.child(theme::text("no available destinations"));
    }
    let list = gpui::uniform_list(
        "browser-modulation-targets",
        targets.len(),
        cx.processor(move |_view, range: std::ops::Range<usize>, _, cx| {
            range
                .filter_map(|index| {
                    let (label, target) = targets.get(index)?;
                    let target = *target;
                    let key = match target {
                        MappingTarget::Device(p) => {
                            format!("browser-destination-parameter-{}", p.value())
                        }
                        _ => format!("browser-destination-{index}"),
                    };
                    Some(
                        action(&*cx, key, theme::text(label.clone()))
                            .w_full()
                            .h(px(21.0))
                            .justify_start()
                            .overflow_hidden()
                            .on_click(cx.listener(move |view, _, _, cx| {
                                choice.assign(view, target, cx);
                            })),
                    )
                })
                .collect()
        }),
    )
    .flex_1()
    .min_h_0()
    .w_full();
    panel.child(list)
}

fn destinations(
    view: &EditorView,
    device: &Device,
    data: Option<&NativeDeviceView>,
    choice: BrowserRemap,
) -> Vec<(String, MappingTarget)> {
    let Some(state) = &view.state else {
        return Vec::new();
    };
    let bank = device.modulation();
    let pressure = is_pressure_source(bank.sources(), choice.source.source);
    let mut targets = Vec::new();
    let mut add = |label: String, target: MappingTarget, destination: ModulationDestination| {
        if !bank
            .routes()
            .iter()
            .any(|r| choice.source.owns(r) && r.destination == destination)
        {
            targets.push((label, target));
        }
    };
    let native = |target| ModulationDestination::Device {
        device_type: device.state().type_id(),
        target,
        vst3_class: None,
    };
    if let Some(data) = data {
        for row in &data.parameters {
            let id = row.descriptor.id;
            if row.enabled
                && row
                    .semantics
                    .is_some_and(|s| s.modulation == ParameterModulation::SampleRate)
                && (!pressure || hex_engine::fm4_note_pressure_parameter_supported(id))
            {
                add(
                    row.descriptor.label.to_string(),
                    MappingTarget::Device(id),
                    native(DeviceAutomationTarget::Parameter(id)),
                );
            }
        }
        if !pressure {
            let both = hex_engine::project_device_host_gain_modulation_supported(
                &state.project,
                device.id(),
            );
            for stage in [HostGainTarget::Input, HostGainTarget::Output] {
                if both
                    || (stage == HostGainTarget::Output
                        && hex_engine::project_device_instrument_output_modulation_supported(
                            &state.project,
                            device.id(),
                        ))
                {
                    let (target, _, label) = stage.mapping();
                    add(label.into(), MappingTarget::HostGain(stage), native(target));
                }
            }
        }
    } else {
        for (name, target) in vst3_parameters::browser_targets(view, device.id(), choice.route) {
            add(
                name,
                MappingTarget::Vst3(target),
                ModulationDestination::Device {
                    device_type: device.state().type_id(),
                    target: DeviceAutomationTarget::Vst3 {
                        parameter: target.parameter,
                    },
                    vst3_class: Some(target.class),
                },
            );
        }
    }
    if !pressure {
        let blocked: Vec<_> = bank.source_route_ancestors(choice.source.source).collect();
        for (i, slot) in bank.sources().iter().enumerate() {
            let id = slot.id;
            if blocked.contains(&id) {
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
    targets
}
