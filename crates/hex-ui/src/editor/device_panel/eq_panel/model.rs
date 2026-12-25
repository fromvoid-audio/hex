//! EQ panel canonical state submission, upgrade, response model, and live spectrum projection.

use super::*;

pub(super) fn current(view: &EditorView, device: DeviceId) -> Option<NativeDeviceState> {
    Some(
        drum_panel::voice::editor_device(view, device)?
            .state()
            .clone(),
    )
}
pub(super) fn ready(view: &mut EditorView, cx: &mut Context<EditorView>) -> bool {
    ready_with_excluded_graph(view, cx, None)
}

pub(super) fn ready_with_excluded_graph(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    excluded_graph: Option<gpui::EntityId>,
) -> bool {
    let finalized = match excluded_graph {
        Some(graph) => finalize_controls_except_graph(view, cx, graph),
        None => finalize_controls(view, cx),
    };
    if !finalized {
        return false;
    }
    if let Err(error) = view.check_device_gesture_admission() {
        view.device_panel.message = Some(error.into());
        return false;
    }
    if view.worker_requests_pending != 0
        || !view.pending_requests.is_empty()
        || !view.device_panel.gesture_barriers.is_empty()
        || view.device_panel.gesture.snapshot().is_some()
    {
        view.device_panel.message = Some("wait for the current device edit, then retry".into());
        return false;
    }
    true
}
pub(super) fn submit(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    expected: NativeDeviceState,
    state: NativeDeviceState,
    reserve: u64,
) {
    if !ready(view, cx) {
        return;
    }
    let Some(project) = view.state.as_ref().map(|s| &s.project) else {
        return;
    };
    if let Some(model) = drum_panel::voice::model(view, device) {
        if model.state() == &expected {
            drum_panel::voice::submit_state(view, device, state);
        }
        return;
    }
    let next = project.next_identity();
    let Some(expected_variant) = project
        .device(device)
        .map(hex_project::Device::active_variant)
    else {
        return;
    };
    let Some(entry) = project.device(device) else {
        return;
    };
    let (state, automation) = match state_edit::prepare(entry, &expected, state) {
        Ok(prepared) => prepared,
        Err(error) => {
            view.device_panel.message = Some(format!("eq edit refused · {error}"));
            cx.notify();
            return;
        }
    };
    let reserved_ids = if reserve == 0 {
        0
    } else {
        EqState::from_editor(&state).map_or(reserve, |s| {
            u64::from(s.next_node_id).saturating_sub(next).max(reserve)
        })
    };
    view.enqueue_device_barrier(Request::Edit(Command::from(
        hex_project::DeviceCommand::ReplaceDeviceStateWithIdentityReservation {
            automation,
            device,
            expected_state: expected,
            expected_variant,
            state,
            expected_next_id: next,
            reserved_ids,
        },
    )));
    cx.notify();
}
pub(super) fn edit(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    reserve: u64,
    change: impl FnOnce(&mut EqState, u64) -> Result<(), hex_lattice_contract::DeviceContractError>,
) {
    if !ready(view, cx) {
        return;
    }
    let Some(expected) = current(view, device) else {
        return;
    };
    let Some(next) = view.state.as_ref().map(|s| s.project.next_identity()) else {
        return;
    };
    let result = EqState::from_editor(&expected).and_then(|mut s| {
        let first = next.max(u64::from(s.next_node_id));
        change(&mut s, first)?;
        s.encode_for(&expected)
    });
    match result {
        Ok(state) => submit(view, cx, device, expected, state, reserve),
        Err(error) => {
            view.device_panel.message = Some(format!(
                "eq edit refused · {error} · limit: 64 nodes, 64 lanes, 160 points; identity space is finite"
            ))
        }
    }
    cx.notify();
}
pub(in crate::editor::device_panel) fn upgrade(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
) {
    if !ready(view, cx) {
        return;
    }
    let Some(expected) = current(view, device) else {
        return;
    };
    let Some(next) = view.state.as_ref().map(|s| s.project.next_identity()) else {
        return;
    };
    let rate = view
        .state
        .as_ref()
        .map_or(48000, |s| s.project.sample_rate());
    let result = EqState::upgrade_legacy(&expected, next)
        .and_then(|s| s.encode())
        .and_then(|s| {
            hex_engine::native_effect_frequency_response(&s, rate, &[1000.0])
                .map_err(|_| hex_lattice_contract::DeviceContractError::InvalidParameterValue)?;
            Ok(s)
        });
    match result {
        Ok(state) => submit(view, cx, device, expected, state, 40),
        Err(error) => {
            view.device_panel.message = Some(format!(
                "eq upgrade refused · {error}; legacy state preserved"
            ))
        }
    }
    cx.notify();
}
pub(super) struct ResponseModelInput<'a> {
    pub device: DeviceId,
    pub state: &'a EqState,
    pub device_view: &'a NativeDeviceView,
    pub rate: u32,
    pub bank: u8,
    pub selected: Option<NodeId>,
    pub group: &'a [NodeId],
    pub owner: hex_engine::ProcessorChainOwner,
}

pub(super) fn response_model(
    view: &mut EditorView,
    theme: impl theme::ThemeSource,
    input: ResponseModelInput<'_>,
) -> Option<ResponseGraphModel> {
    let ResponseModelInput {
        device,
        state,
        device_view,
        rate,
        bank,
        selected,
        group,
        owner,
    } = input;
    let active_theme = theme.active_theme();
    let mut authored = state.encode().ok()?;
    for parameter in &device_view.parameters {
        let effective = super::super::effective_parameter_value(
            view,
            ParameterKey {
                device,
                parameter: parameter.descriptor.id,
            },
            parameter.value,
        );
        if effective != parameter.value {
            authored = hex_engine::patch_native_device_parameter_for_class(
                NativeDeviceClass::Effect,
                &authored,
                parameter.descriptor.id,
                effective,
            )
            .ok()?;
        }
    }
    let state = EqState::decode(&authored).ok()?;
    let upper = (rate as f32 * 0.49).min(20000.0);
    if view
        .device_panel
        .eq_panels
        .get(&device)
        .is_none_or(|panel| {
            panel
                .response
                .as_ref()
                .is_none_or(|(state, cached_rate, _)| state != &authored || *cached_rate != rate)
        })
    {
        let response = response::curves(&authored, &state, rate)?;
        view.device_panel.eq_panels.get_mut(&device)?.response =
            Some((authored.clone(), rate, response));
    }
    let response = &view
        .device_panel
        .eq_panels
        .get(&device)?
        .response
        .as_ref()?
        .2;
    let channel = usize::from(bank == 2 || bank == 4);
    let primary = response[channel].clone();
    let secondary = response[1 - channel].clone();
    let canonical =
        super::super::automation_tint::native_device(view, device, NativeDeviceClass::Effect);
    let nodes = state
        .nodes
        .iter()
        .filter(|n| n.bank == bank)
        .map(|n| ResponseGraphNode {
            accent: super::super::automation_tint::graph_accent(
                active_theme,
                view,
                canonical,
                NodeParameter::ALL
                    .into_iter()
                    .filter_map(|field| n.id.parameter(field).ok()),
            ),
            id: n.id.value(),
            position: node_position(n, rate),
            enabled: n.enabled,
            selected: selected == Some(n.id) || group.contains(&n.id),
        })
        .collect();
    let identity = hex_engine::PostNodeIdentity::new(owner, device.value(), device_view.type_id);
    let spectra = spectrum::result(view, identity);
    let show_input = view
        .device_panel
        .eq_panels
        .get(&device)
        .is_some_and(|panel| panel.show_input);
    let (analyzer, input_analyzer, analyzer_peak) = spectrum_layers(spectra, show_input, upper);
    Some(ResponseGraphModel {
        primary,
        secondary,
        analyzer,
        input_analyzer,
        analyzer_peak,
        nodes,
    })
}
type SpectrumCurve = Vec<[f32; 2]>;

pub(in crate::editor::device_panel) fn push_live_spectrum(
    view: &EditorView,
    device: DeviceId,
    panel: &Panel,
    cx: &mut Context<EditorView>,
) -> bool {
    let upper = (panel.sample_rate as f32 * 0.49).min(20_000.0);
    let identity = hex_engine::PostNodeIdentity::new(
        panel.owner,
        device.value(),
        panel.authored_state.type_id(),
    );
    let spectra = spectrum::result(view, identity);
    let (analyzer, input_analyzer, analyzer_peak) =
        spectrum_layers(spectra, panel.show_input, upper);
    panel.entity.update(cx, |graph, cx| {
        graph
            .set_analyzers(analyzer, input_analyzer, analyzer_peak, cx)
            .unwrap_or(false)
    })
}

/// Output level, optional input level and output held-peak curves.
pub(super) fn spectrum_layers(
    spectra: Option<&hex_audio::spectrum_worker::PublishedSpectra>,
    show_input: bool,
    upper: f32,
) -> (
    Option<SpectrumCurve>,
    Option<SpectrumCurve>,
    Option<SpectrumCurve>,
) {
    let x = |hz| axes::x_with_upper(hz, upper);
    let output = spectra.map(|pair| super::super::spectrum_display::curves(&pair.output.frame, x));
    let input = spectra
        .and_then(|pair| pair.input.as_ref())
        .filter(|_| show_input)
        .map(|frame| super::super::spectrum_display::curves(frame, x).level);
    match output {
        Some(curves) => (Some(curves.level), input, Some(curves.peak)),
        None => (None, input, None),
    }
}

/// Move the curve and nodes with live modulation, without redrawing the panel.
pub(in crate::editor::device_panel) fn push_live_modulation(
    view: &EditorView,
    device: DeviceId,
    panel: &Panel,
    cx: &mut Context<EditorView>,
) {
    let live = live_response(view, device, panel, theme::ActiveTheme::get(cx));
    let _ = panel
        .entity
        .update(cx, |graph, cx| graph.set_live(live, cx));
}

fn live_response(
    view: &EditorView,
    device: DeviceId,
    panel: &Panel,
    theme: theme::ActiveTheme,
) -> Option<ResponseGraphLive> {
    let (displayed, rate, _) = panel.response.as_ref()?;
    let modulated = super::super::modulators::live::modulated_state(
        view,
        device,
        NativeDeviceClass::Effect,
        displayed,
        theme,
    )?;
    let authored = EqState::decode(displayed).ok()?;
    let state = EqState::decode(&modulated.state).ok()?;
    let mut curves = response::curves(&modulated.state, &state, *rate)?;
    let primary = std::mem::take(&mut curves[usize::from(panel.bank == 2 || panel.bank == 4)]);
    let nodes = state
        .nodes
        .iter()
        .filter(|node| node.bank == panel.bank)
        .filter_map(|node| {
            let position = node_position(node, *rate);
            let own = node_position(authored.node(node.id).ok()?, *rate);
            Some(ResponseGraphLiveNode {
                id: node.id.value(),
                position,
                color: modulated.color(
                    NodeParameter::ALL
                        .into_iter()
                        .filter_map(|field| node.id.parameter(field).ok()),
                )?,
            })
            .filter(|_| position != own)
        })
        .collect();
    Some(ResponseGraphLive {
        primary,
        nodes,
        color: modulated.first_color()?,
    })
}
