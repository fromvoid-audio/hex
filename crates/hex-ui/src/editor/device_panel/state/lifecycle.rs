//! Device panel control finalization, cancellation, owner retirement, and transfer previews.
use super::*;

/// Commit every live numeric draft before a save, panel transition, or destructive edit.
/// A bad typed value stays in its field and blocks the caller.
pub(in crate::editor) fn finalize_controls(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
) -> bool {
    finalize_controls_with_excluded_graph(view, cx, None)
}

/// Commit every live numeric draft and release other graph captures while
/// preserving the pointer capture of the graph handling the current input event.
pub(in super::super) fn finalize_controls_except_graph(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    excluded_graph: gpui::EntityId,
) -> bool {
    finalize_controls_with_excluded_graph(view, cx, Some(excluded_graph))
}

fn finalize_controls_with_excluded_graph(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    excluded_graph: Option<gpui::EntityId>,
) -> bool {
    if source_sampler_edit_active(view) {
        view.error = Some("finish the sampler edit before changing the source view".into());
        cx.notify();
        return false;
    }
    if source_manager::naming(view) {
        view.error = Some("finish or cancel the source name before continuing".into());
        cx.notify();
        return false;
    }
    finalize_controls_except(view, cx, &[], excluded_graph)
}

/// Finish every device edit except controls whose pointer-down must continue
/// into a new gesture in the same update (for example an Operator shell row
/// that is changing which oscillator is shown in the center panel) and an
/// optional response graph whose active pointer capture initiated this check.
pub(in super::super) fn finalize_controls_except(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    excluded: &[ParameterKey],
    excluded_graph: Option<gpui::EntityId>,
) -> bool {
    retire_removed_send_controls(view, cx);
    // A canonical replacement can arrive before the next render reconciles
    // cached widgets. Retire those drafts before synchronous owner submission.
    let stale: Vec<_> = view
        .device_panel
        .controls
        .iter()
        .filter_map(|(key, control)| (!control.binding().current(view, true)).then_some(*key))
        .collect();
    for key in stale {
        if let Some(mut control) = view.device_panel.controls.remove(&key) {
            cancel_control(view, cx, key, &mut control);
        }
        view.device_panel.pending_values.remove(&key);
    }
    let mut first_error = None;
    let active = view
        .device_panel
        .gesture
        .snapshot()
        .map(|snapshot| snapshot.target);
    let mut controls = Vec::new();
    for (key, control) in &view.device_panel.controls {
        if excluded.contains(key) {
            continue;
        }
        if let ParameterControl::Float { entity, lease, .. } = control {
            controls.push((
                GestureTarget::DeviceParameter {
                    device: key.device,
                    parameter: key.parameter,
                },
                entity.clone(),
                Some((*key, lease.clone())),
            ));
        }
    }
    for (key, control) in &view.device_panel.send_controls {
        controls.push((
            GestureTarget::ReturnSend {
                track: key.track,
                return_track: key.return_track,
            },
            control.entity.clone(),
            None,
        ));
    }
    controls.extend(
        crate::editor::track_gain::controls_for_finalize(view, cx)
            .into_iter()
            .map(|(target, entity)| (target, entity, None)),
    );
    controls.sort_by_key(|(target, _, _)| u8::from(Some(*target) != active));
    for (target, entity, parameter_key) in controls {
        let finalized =
            match entity.update(cx, |control, cx| control.prepare_finish_edit_for_owner(cx)) {
                Ok(value) => value,
                Err(error) => {
                    first_error.get_or_insert_with(|| error.to_string());
                    continue;
                }
            };
        if let Some(finalized) = finalized {
            let active_gesture_matches = match parameter_key.as_ref() {
                Some((_, lease)) => gesture_adapter::owns_numeric_gesture(view, target, lease),
                None => {
                    view.device_panel
                        .gesture
                        .snapshot()
                        .is_some_and(|snapshot| snapshot.target == target)
                        && !view.device_panel.gesture.has_pending_terminal()
                }
            };
            if finalized.previous != finalized.value || active_gesture_matches {
                let result = match parameter_key.as_ref() {
                    Some((_, lease)) => {
                        gesture_adapter::commit_bound_numeric_edit(view, target, lease, &finalized)
                    }
                    None => commit_owned_numeric_edit(view, target, &finalized),
                };
                if let Err(error) = result {
                    first_error.get_or_insert_with(|| error.to_owned());
                    continue;
                }
                if let Some((key, _)) = parameter_key.as_ref() {
                    view.device_panel
                        .pending_values
                        .insert(*key, ParameterValue::Float(finalized.value as f32));
                }
            }
            if let Some((key, _)) = parameter_key.as_ref() {
                bindings::fence_finished_delivery(view, cx, *key, entity.entity_id());
            }
            entity.update(cx, |control, cx| {
                control.accept_finish_edit_for_owner(finalized, cx)
            });
        }
    }
    if view.device_panel.vst3_parameters.has_pending_text_edit(cx) {
        first_error.get_or_insert_with(|| {
            "finish or cancel the vst3 parameter value edit first".to_owned()
        });
    }
    if let Some(error) = first_error {
        view.error = Some(
            format!("finish the device value edit: {error}")
                .to_lowercase()
                .into(),
        );
        false
    } else {
        release_active_graph_captures(view, cx, excluded_graph);
        true
    }
}

/// Finalize any valid device/send/track-gain numeric drafts, cancelling any
/// invalid or unfinished text drafts so global search (`Cmd+F`) never traps focus.
pub(in crate::editor) fn finalize_or_cancel_controls(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
) {
    if finalize_controls(view, cx) {
        return;
    }
    let mut controls: Vec<_> = view
        .device_panel
        .controls
        .values()
        .filter_map(|control| match control {
            ParameterControl::Float { entity, .. } => Some(entity.clone()),
            _ => None,
        })
        .chain(
            view.device_panel
                .send_controls
                .values()
                .map(|control| control.entity.clone()),
        )
        .collect();
    controls.extend(
        crate::editor::track_gain::controls_for_finalize(view, cx)
            .into_iter()
            .map(|(_, entity)| entity),
    );
    for entity in controls {
        if entity.read(cx).is_editing() {
            entity.update(cx, |control, cx| control.cancel(cx));
        }
    }
    view.device_panel.vst3_parameters.cancel_text_edits(cx);
    release_active_graph_captures(view, cx, None);
    if view
        .error
        .as_ref()
        .is_some_and(|error| error.starts_with("finish the device value edit:"))
    {
        view.error = None;
    }
}

fn release_active_graph_captures(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    excluded_graph: Option<gpui::EntityId>,
) {
    let mut cancel_audition = false;
    for panel in view.device_panel.eq_panels.values_mut() {
        if Some(panel.entity_id()) != excluded_graph && panel.release_pointer_capture(cx) {
            cancel_audition = true;
        }
    }
    let mut excluded_eq8_device = None;
    for (&device, graph) in &mut view.device_panel.eq8_graphs {
        if Some(graph.entity_id()) == excluded_graph {
            excluded_eq8_device = Some(device);
        } else if graph.release_pointer_capture(cx) {
            cancel_audition = true;
            if let Some(panel) = view.device_panel.eq8_panels.get_mut(&device) {
                panel.audition_gesture_active = false;
            }
        }
    }
    if cancel_audition && let Some(audio) = view.audio.as_mut() {
        let _ = audio.control.audition_cancel();
    }
    if let Some(device) = excluded_eq8_device {
        view.device_panel
            .eq8_graph_gestures
            .retain(|&gesture_device, _| gesture_device == device);
    } else {
        view.device_panel.eq8_graph_gestures.clear();
    }
    for panel in view.device_panel.delay_panels.values_mut() {
        if Some(panel.entity_id()) != excluded_graph {
            panel.release_pointer_capture(cx);
        }
    }
    for graph in view.device_panel.overdrive_graphs.values() {
        if Some(graph.entity_id()) != excluded_graph {
            graph.release_pointer_capture(cx);
        }
    }
    for display in view.device_panel.compressor_displays.values() {
        if Some(display.entity_id()) != excluded_graph {
            display.release_pointer_capture(cx);
        }
    }
    for display in view.device_panel.gate_displays.values() {
        if Some(display.entity_id()) != excluded_graph {
            display.release_pointer_capture(cx);
        }
    }
    for preview in view.device_panel.operator_previews.values_mut() {
        preview.routing_popup = None;
        if let Some(control) = preview.filter_response.as_ref()
            && Some(control.entity_id()) != excluded_graph
        {
            control.release_pointer_capture(cx);
        }
        if let Some(control) = preview.pitch_envelope.as_mut()
            && Some(control.entity_id()) != excluded_graph
        {
            control.release_pointer_capture(cx);
        }
    }
    let mut excluded_envelope_key = None;
    for (&key, graph) in &view.device_panel.operator_envelope_graphs {
        if Some(graph.entity_id()) == excluded_graph {
            excluded_envelope_key = Some(key);
        } else {
            graph.release_pointer_capture(cx);
        }
    }
    if let Some(key) = excluded_envelope_key {
        view.device_panel
            .operator_envelope_gestures
            .retain(|&gesture_key, _| gesture_key == key);
    } else {
        view.device_panel.operator_envelope_gestures.clear();
    }
    for control in view.device_panel.operator_harmonics.values_mut() {
        if Some(control.entity_id()) != excluded_graph {
            control.release_pointer_capture(cx);
        }
    }
    let selectors: Vec<_> = view
        .device_panel
        .controls
        .values()
        .filter_map(|control| match control {
            ParameterControl::Choice { entity, .. }
                if Some(entity.entity_id()) != excluded_graph =>
            {
                Some(entity.clone())
            }
            _ => None,
        })
        .collect();
    for entity in selectors {
        entity.update(cx, |selector, cx| selector.release_pointer_capture(cx));
    }
}

pub(in crate::editor) fn retire_removed_send_controls(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
) {
    let Some(state) = view.state.as_ref() else {
        return;
    };
    let tracks: HashSet<_> = state
        .project
        .tracks()
        .iter()
        .map(hex_project::Track::id)
        .collect();
    let returns: HashSet<_> = state
        .project
        .return_tracks()
        .iter()
        .map(hex_project::ReturnTrack::id)
        .collect();
    let stale: Vec<_> = view
        .device_panel
        .send_controls
        .keys()
        .filter(|key| !tracks.contains(&key.track) || !returns.contains(&key.return_track))
        .copied()
        .collect();
    for key in stale {
        let target = GestureTarget::ReturnSend {
            track: key.track,
            return_track: key.return_track,
        };
        if let Some(control) = view.device_panel.send_controls.remove(&key) {
            control.entity.update(cx, |control, cx| control.cancel(cx));
        }
        if view
            .device_panel
            .gesture
            .snapshot()
            .is_some_and(|snapshot| {
                snapshot.target == target && !view.device_panel.gesture.has_pending_terminal()
            })
        {
            let _ = view.cancel_device_gesture();
        }
    }
}

/// Serialize a return-owned project edit after any active native parameter edit.
pub(in crate::editor) fn enqueue_return_edit(
    view: &mut EditorView,
    command: Command,
    cx: &mut Context<EditorView>,
) -> bool {
    finalize_controls(view, cx) && view.enqueue_device_barrier(Request::Edit(command))
}

pub(in crate::editor) fn clear_owner_state(
    view: &mut EditorView,
    hovered_meter: &mut Option<DeviceId>,
    cx: &mut Context<EditorView>,
    full_reset: bool,
    next_owner: Option<DevicePanelOwner>,
) {
    if full_reset {
        cancel_all_controls(view, cx);
        cancel_send_controls(view, cx);
        operator_panel::preview::cancel_all(view, cx);
        view.device_panel.operator_preview_inventory = None;
    } else {
        operator_panel::preview::cancel_interactions(view, cx);
        operator_panel::envelope::cancel_all(view, cx);
        operator_panel::harmonics::retire(view, cx, |_| false);
        retire_removed_eq8_graphs(view, cx, &HashSet::new());
    }
    let delay_panels: Vec<_> = view.device_panel.delay_panels.drain().collect();
    for (_, panel) in delay_panels {
        panel.cancel(cx);
    }
    view.device_panel.controls.clear();
    view.device_panel.views.clear();
    view.device_panel.pending_values.clear();
    view.device_panel.drum_name = None;
    view.device_panel.drum_grids.clear();
    view.service.audition_sampler_edit(None);
    view.device_panel.drum_sample = None;
    view.device_panel.drum_voice = None;
    view.device_panel.eq_spectrum.retire_pad_keys();
    view.device_panel.drum_picker = None;
    view.device_panel.drum_chain = Default::default();
    view.device_panel.drum_pad = None;
    view.device_panel.operator_pages.clear();
    view.device_panel.operator_navigation_focus.clear();
    view.device_panel.operator_section_focus.clear();
    view.device_panel.modulator_slot_focus.clear();
    view.device_panel.eq8_panels.clear();
    view.device_panel.eq_panels.clear();
    view.device_panel.eq8_audition_toggles.clear();
    view.device_panel.eq8_graphs.clear();
    view.device_panel.eq8_responses.clear();
    view.device_panel.saturator_previews.clear();
    view.device_panel.compressor_previews.clear();
    view.device_panel.filter_previews.clear();
    let compressor_displays = std::mem::take(&mut view.device_panel.compressor_displays);
    for (_, display) in compressor_displays {
        display.cancel_drag(cx);
    }
    let gate_displays = std::mem::take(&mut view.device_panel.gate_displays);
    for (_, display) in gate_displays {
        display.cancel_drag(cx);
    }
    if full_reset {
        view.device_panel.compressor_panels.clear();
        view.device_panel.compressor_modes.clear();
    }
    view.device_panel.auto_pan_previews.clear();
    view.device_panel.shifter_previews.clear();
    view.device_panel.reverb_previews.clear();
    view.device_panel.overdrive_previews.clear();
    view.device_panel.overdrive_graphs.clear();
    view.device_panel.rattle_previews.clear();
    view.device_panel.meter_states.clear();
    view.device_panel.package_meters.clear();
    view.device_panel.meter_views.clear();
    *hovered_meter = None;
    view.device_panel.eq8_graph_gestures.clear();
    view.device_panel.spectrum_results.clear();
    view.device_panel.chain_window = Default::default();
    view.device_panel.out_section.reset_owner_window();
    view.device_panel.parameter_rows.clear();
    view.device_panel.package_snapshots.clear();
    view.device_panel.owner = next_owner;
    view.device_panel.add_slides.reset();
    view.device_panel.reconciled_track_chain = None;
    view.device_panel.drag_selection = None;
    view.device_panel.select_only(None);
    if full_reset {
        if let Some(audio) = view.audio.as_mut() {
            let _ = audio.control.spectrum_clear();
            let _ = audio.control.audition_cancel();
        }
        view.device_panel.expanded_wavetable = None;
        view.device_panel.wavetable_page = None;
        view.device_panel.dyadra = None;
        view.device_panel.collapsed.clear();
        view.device_panel.collapsed_children.clear();
        view.device_panel.generation = view.project_generation;
    } else {
        view.device_panel.message = None;
    }
}

pub(in crate::editor) fn clear_eq8_audition_gesture_flags(view: &mut EditorView) {
    for panel in view.device_panel.eq8_panels.values_mut() {
        panel.audition_gesture_active = false;
    }
}

pub(in crate::editor) fn owner_exists(state: &ViewState, owner: DevicePanelOwner) -> bool {
    match owner {
        DevicePanelOwner::Main => true,
        DevicePanelOwner::Track(track) => state.project.track(track).is_some(),
        DevicePanelOwner::Return(return_track) => state
            .project
            .return_tracks()
            .iter()
            .any(|candidate| candidate.id() == return_track),
        DevicePanelOwner::Source(source) => state.project.native_source(source).is_some(),
    }
}

/// Applied display custody can lag selection while a control is finalized.
pub(in crate::editor) fn displayed_owner(view: &EditorView) -> Option<DevicePanelOwner> {
    view.device_panel.owner
}

pub(in crate::editor) fn source_owner_current(
    view: &EditorView,
    source: hex_project::SourceId,
) -> bool {
    if !view.audio_detail.clip_view_open
        || !view.device_panel.active
        || view.device_panel.owner != Some(DevicePanelOwner::Source(source))
    {
        return false;
    }
    let Some(state) = view.state.as_ref() else {
        return false;
    };
    view.device_panel
        .source_manager
        .source_view
        .is_some_and(|(generation, selected, anchor)| {
            generation == view.project_generation
                && selected == source
                && anchor == effect_bus::selected_track_owner(view, state)
        })
        && state.project.native_source(source).is_some()
        && !state
            .project
            .tracks()
            .iter()
            .any(|track| track.source_id() == Some(source))
}

pub(in crate::editor) fn cancel_all_controls(view: &mut EditorView, cx: &mut Context<EditorView>) {
    let keys: Vec<_> = view.device_panel.controls.keys().copied().collect();
    for key in keys {
        if let Some(mut control) = view.device_panel.controls.remove(&key) {
            cancel_control(view, cx, key, &mut control);
        }
    }
    operator_panel::envelope::cancel_all(view, cx);
    operator_panel::harmonics::retire(view, cx, |_| false);
    for display in view.device_panel.compressor_displays.values() {
        display.cancel_drag(cx);
    }
    for display in view.device_panel.gate_displays.values() {
        display.cancel_drag(cx);
    }
    view.device_panel.views.clear();
    view.device_panel.pending_values.clear();
    retire_removed_eq8_graphs(view, cx, &HashSet::new());
}

pub(in crate::editor) fn retire_removed_eq8_graphs(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    alive: &HashSet<DeviceId>,
) {
    let stale_eq: Vec<_> = view
        .device_panel
        .eq_panels
        .keys()
        .filter(|device| !alive.contains(device))
        .copied()
        .collect();
    for device in stale_eq {
        if let Some(panel) = view.device_panel.eq_panels.remove(&device) {
            panel.cancel(cx);
        }
    }
    let stale: Vec<_> = view
        .device_panel
        .eq8_graphs
        .keys()
        .filter(|device| !alive.contains(device))
        .copied()
        .collect();
    for device in stale {
        if let Some(graph) = view.device_panel.eq8_graphs.remove(&device) {
            graph.entity.update(cx, |graph, cx| graph.cancel(cx));
        }
        view.device_panel.eq8_responses.remove(&device);
        view.device_panel.eq8_panels.remove(&device);
        view.device_panel.eq8_audition_toggles.remove(&device);
        view.device_panel.eq8_graph_gestures.remove(&device);
    }
}

pub(in crate::editor) fn clear_removed_processor_audition_target(
    view: &mut EditorView,
    owner: hex_engine::ProcessorChainOwner,
    identities: &HashMap<DeviceId, DeviceControlIdentity>,
) {
    let stale = view.audio.as_ref().and_then(|audio| {
        audio.control.audition_desired().map(|target| {
            target.identity.owner == owner
                && !identities.iter().any(|(device, identity)| {
                    device.value() == target.identity.device_id
                        && identity.class == NativeDeviceClass::Effect
                        && identity.type_id == target.identity.device_type
                        && eq8_panel::is_eq_panel(identity.type_id)
                })
        })
    }) == Some(true);
    if stale && let Some(audio) = view.audio.as_mut() {
        let _ = audio.control.audition_cancel();
    }
}

pub(in crate::editor) fn cancel_send_controls(view: &mut EditorView, cx: &mut Context<EditorView>) {
    let controls = std::mem::take(&mut view.device_panel.send_controls);
    for (_, control) in controls {
        control.entity.update(cx, |control, cx| control.cancel(cx));
    }
}

/// Keep only previews belonging to live effects of the matching registered type.
pub(in crate::editor) fn retire_transfer_previews(
    panel: &mut DevicePanelState,
    type_of: impl Fn(DeviceId) -> Option<hex_lattice_contract::DeviceTypeId>,
) {
    let type_of = |device| type_of(device).map(hex_devices::effect_panel_type);
    panel.delay_panels.retain(|device, _| {
        type_of(*device).is_some_and(|type_id| type_id.as_str() == Ok("hex.delay"))
    });
    panel.saturator_previews.retain(|device, _| {
        type_of(*device).is_some_and(|type_id| type_id.as_str() == Ok("hex.saturator"))
    });
    panel.filter_previews.retain(|device, _| {
        type_of(*device).is_some_and(|type_id| type_id.as_str() == Ok("hex.filter"))
    });
    panel.compressor_previews.retain(|device, _| {
        type_of(*device).is_some_and(|type_id| type_id.as_str() == Ok("hex.compressor"))
    });
    panel.compressor_panels.retain(|device, _| {
        type_of(*device).is_some_and(|type_id| type_id.as_str() == Ok("hex.compressor"))
    });
    panel.compressor_modes.retain(|device, _| {
        type_of(*device).is_some_and(|type_id| type_id.as_str() == Ok("hex.compressor"))
    });
    panel.compressor_displays.retain(|device, _| {
        type_of(*device).is_some_and(|type_id| type_id.as_str() == Ok("hex.compressor"))
    });
    panel.gate_displays.retain(|device, _| {
        type_of(*device).is_some_and(|type_id| type_id.as_str() == Ok("hex.gate"))
    });
    panel.overdrive_previews.retain(|device, _| {
        type_of(*device).is_some_and(|type_id| type_id.as_str() == Ok("hex.overdrive"))
    });
    panel.overdrive_graphs.retain(|device, _| {
        type_of(*device).is_some_and(|type_id| type_id.as_str() == Ok("hex.overdrive"))
    });
    panel.rattle_previews.retain(|device, _| {
        type_of(*device).is_some_and(|type_id| type_id.as_str() == Ok("hex.rattle"))
    });
    panel.auto_pan_previews.retain(|device, _| {
        type_of(*device).is_some_and(|type_id| type_id.as_str() == Ok("hex.auto-pan"))
    });
    panel.shifter_previews.retain(|device, _| {
        type_of(*device).is_some_and(|type_id| type_id.as_str() == Ok("hex.shifter"))
    });
    panel.reverb_previews.retain(|device, _| {
        type_of(*device).is_some_and(|type_id| type_id.as_str() == Ok("hex.reverb"))
    });
}
