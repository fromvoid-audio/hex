//! EQ graph auditioning, marquee/node deletion, node creation, and graph event dispatch.

use super::*;

pub(super) fn update_creation_node(node: &mut Node, position: [f32; 2], sample_rate: u32) {
    node.frequency_hz = frequency_from_x(position[0], sample_rate);
    if matches!(
        node.kind,
        eq::NodeKind::LowCut | eq::NodeKind::HighCut | eq::NodeKind::Notch
    ) {
        node.q = q_from_y(position[1]);
    } else {
        node.gain_db = position[1] * 48.0 - 24.0;
    }
}

pub(super) fn audition(view: &mut EditorView, device: DeviceId, id: NodeId) {
    let Some(state) = view.state.as_ref() else {
        return;
    };
    let owner = state
        .project
        .tracks()
        .iter()
        .find(|track| track.devices().iter().any(|d| d.id() == device))
        .map(|track| hex_engine::ProcessorChainOwner::Track(track.id().value()))
        .or_else(|| {
            state
                .project
                .return_tracks()
                .iter()
                .find(|track| track.devices().iter().any(|d| d.id() == device))
                .map(|track| hex_engine::ProcessorChainOwner::Return(track.id().value()))
        });
    let owner = owner.or_else(|| {
        state
            .project
            .main_devices()
            .iter()
            .any(|d| d.id() == device)
            .then_some(hex_engine::ProcessorChainOwner::Main)
    });
    let Some(owner) = owner else {
        return;
    };
    let Some(floor) = view
        .audio_pub
        .audio_admission
        .published_audio_revision(view.project_generation, state.revision)
    else {
        view.device_panel.message =
            Some("wait for the current eq revision before auditioning".into());
        return;
    };
    let Some(encoded) = current(view, device) else {
        return;
    };
    let Ok(settings) = EqState::from_editor(&encoded) else {
        return;
    };
    let Ok(node) = settings.node(id) else {
        return;
    };
    let lane = if node.bank == 2 || node.bank == 4 {
        1
    } else {
        0
    };
    if let Some(audio) = view.audio.as_mut() {
        let target = hex_audio::processor_audition::ProcessorAuditionTarget {
            identity: hex_engine::PostNodeIdentity::new(owner, device.value(), encoded.type_id()),
            project_generation: view.project_generation,
            activation_floor: floor,
            sample_rate_hz: audio.sample_rate,
            selection: hex_engine::ProcessorAuditionSelection {
                index: id.value(),
                lane,
            },
        };
        if audio.control.audition_select(target).is_err() {
            view.device_panel.message = Some("eq audition unavailable for this node".into());
        }
    }
}
/// Removes `ids` in one atomic replacement, so one Undo restores them all.
pub(super) fn remove_nodes(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    ids: Vec<NodeId>,
) {
    edit(view, cx, device, 0, move |state, _| {
        ids.iter().try_for_each(|id| state.remove(*id))
    });
}
/// Toggles `enabled` uniformly on the EQ panel's selected node(s) in one atomic
/// replacement, returning `true` when selected node(s) owned `/` and consumed it.
pub(in crate::editor::device_panel) fn toggle_selected_nodes_enabled(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    apply: bool,
) -> bool {
    let Some((bank, selected_ids, creation_active, authored_state)) =
        view.device_panel.eq_panels.get(&device).and_then(|panel| {
            if panel.generation != view.project_generation {
                return None;
            }
            let selected_ids = if panel.group.len() > 1 {
                panel.group.clone()
            } else if let Some(id) = panel.selected {
                vec![id]
            } else {
                return None;
            };
            Some((
                panel.bank,
                selected_ids,
                panel.creation.is_some(),
                panel.authored_state.clone(),
            ))
        })
    else {
        return false;
    };
    let Some(expected) = current(view, device) else {
        return false;
    };
    let Ok(decoded) = EqState::from_editor(&expected) else {
        return false;
    };
    let active_ids: Vec<NodeId> = selected_ids
        .into_iter()
        .filter(|id| decoded.node(*id).is_ok_and(|node| node.bank == bank))
        .collect();
    if active_ids.is_empty() {
        return false;
    }
    if !apply || creation_active || expected != authored_state {
        return true;
    }
    edit(view, cx, device, 0, move |state, _| {
        let enable = !active_ids
            .iter()
            .any(|id| state.node(*id).is_ok_and(|node| node.enabled));
        for id in &active_ids {
            if let Some(node) = state.nodes.iter_mut().find(|node| node.id == *id) {
                node.enabled = enable;
            }
        }
        Ok(())
    });
    true
}
pub(super) fn marquee_event(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    generation: u64,
    graph: gpui::EntityId,
    event: &ResponseGraphMarqueeEvent,
) {
    if generation != view.project_generation || !finalize_controls_except_graph(view, cx, graph) {
        return;
    }
    let Some(panel) = view.device_panel.eq_panels.get_mut(&device) else {
        return;
    };
    selection::apply_marquee(&mut panel.selected, &mut panel.group, &event.selected);
    panel.collapse = None;
    panel.delete_on_release = None;
    cx.notify();
}
// Input cancellation is separate from admitted preview custody. The last
// geometry stays with its key until the terminal/canonical installation event.
pub(super) fn reconcile_creation(
    view: &mut EditorView,
    device: DeviceId,
    canonical: &NativeDeviceState,
) {
    let Some((key, valid, finishing)) =
        view.device_panel.eq_panels.get(&device).and_then(|panel| {
            panel.creation.as_ref().map(|creation| {
                (
                    creation.key,
                    &creation.expected == canonical
                        && panel.selected == Some(creation.id)
                        && view.state.as_ref().is_some_and(|state| {
                            state.project.next_identity() == creation.next_id
                                && drum_panel::voice::editor_device(view, device).is_some_and(
                                    |entry| entry.active_variant() == creation.expected_variant,
                                )
                        })
                        && creation
                            .state
                            .node(creation.id)
                            .is_ok_and(|node| node.bank == panel.bank),
                    creation.terminal.is_some(),
                )
            })
        })
    else {
        return;
    };
    let owns_key = view
        .device_panel
        .gesture
        .snapshot()
        .is_some_and(|snapshot| snapshot.key == key);
    if owns_key && finishing {
        return;
    }
    if owns_key && valid && view.device_panel.gesture.terminal().is_none() {
        return;
    }
    if owns_key && !valid && !view.device_panel.gesture.has_pending_terminal() {
        let _ = view.cancel_device_gesture();
    }
    let terminal = view.device_panel.gesture.terminal();
    if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
        panel.cancel_creation_capture = true;
        if owns_key {
            if let Some(creation) = panel.creation.as_mut() {
                creation.terminal = terminal;
            }
        } else if let Some(creation) = panel.creation.take()
            && panel.selected == Some(creation.id)
        {
            panel.selected = creation.selected_before;
        }
    }
}

pub(super) fn begin_creation(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    graph: gpui::EntityId,
    position: [f32; 2],
    trigger: hex_widgets::ResponseGraphCreationTrigger,
    bank: u8,
) {
    if view.device_panel.gesture.is_recovery_pending() && view.device_panel.gesture.snapshot().is_some_and(|snapshot| matches!(snapshot.target, GestureTarget::EqNodeCreation { device: target } if target == device)) {
        let _ = view.cancel_eq_creation();
        view.device_panel.message = Some("previous eq edit is canceling · retry after it finishes".into());
        cx.notify();
        return;
    }
    if !ready_with_excluded_graph(view, cx, Some(graph)) {
        return;
    }
    let Some(expected) = current(view, device) else {
        return;
    };
    let Some(project) = view.state.as_ref().map(|s| &s.project) else {
        return;
    };
    let next_id = project.next_identity();
    let Some(expected_variant) =
        drum_panel::voice::editor_device(view, device).map(hex_project::Device::active_variant)
    else {
        return;
    };
    let sample_rate = project.sample_rate();
    let result: Result<Creation, String> = (|| {
        let mut state = EqState::from_editor(&expected).map_err(|e| e.to_string())?;
        let id =
            NodeId::new(next_id.max(u64::from(state.next_node_id))).map_err(|e| e.to_string())?;
        let mut node = Node::new(id, frequency_from_x(position[0], sample_rate), 0.0, bank)
            .map_err(|e| e.to_string())?;
        node.kind = creation_kind(position, node_geometry::creation_gesture(trigger));
        if trigger == hex_widgets::ResponseGraphCreationTrigger::SpectrumPeak {
            node.q = hex_ui_model::eq_panel::node_geometry::SPECTRUM_PEAK_BELL_Q;
        }
        update_creation_node(&mut node, position, sample_rate);
        state.add(node).map_err(|e| e.to_string())?;
        state.encode().map_err(|e| e.to_string())?;
        let snapshot =
            EqNodeCreationSnapshot::new(node, expected_variant, next_id).map_err(str::to_owned)?;
        let key = view
            .begin_eq_creation_gesture(device, snapshot)
            .map_err(str::to_owned)?;
        if let Err(error) = view.device_panel.gesture.change_eq_creation(snapshot) {
            let _ = view.cancel_device_gesture();
            return Err(error.to_owned());
        }
        let recording = if view.automation_record_active() {
            let mut take = hex_session::device_gesture::EqCreationRecording::new(key, snapshot);
            if let Some(clock) = view.current_pass_clock()
                && let Err(error) = take.push(snapshot, clock)
            {
                let _ = view.cancel_device_gesture();
                return Err(error.to_owned());
            }
            Some(take)
        } else {
            None
        };
        Ok(Creation {
            recording,
            key,
            terminal: None,
            expected,
            expected_variant,
            state,
            next_id,
            id,
            selected_before: None,
            sample_rate,
        })
    })();
    match result {
        Ok(mut creation) => {
            if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
                creation.selected_before = panel.selected;
                panel.selected = Some(creation.id);
                panel.cancel_creation_capture = false;
                panel.creation = Some(creation);
            }
        }
        Err(error) => {
            view.device_panel.message = Some(format!(
                "eq edit refused · {error} · limit: 64 nodes; identity space is finite"
            ))
        }
    }
    cx.notify();
}

// Node ID zero belongs to this whole pointer stream. It can never address an
// ordinary node drag after release, cancellation, publication or ID reuse.
pub(super) fn creation_event(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    event: ResponseGraphEvent,
) {
    let Some(mut creation) = view
        .device_panel
        .eq_panels
        .get_mut(&device)
        .and_then(|panel| panel.creation.take())
    else {
        return;
    };
    if creation.terminal.is_some() {
        if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
            panel.creation = Some(creation);
        }
        return;
    }
    let owns_key = view.device_panel.gesture.snapshot().is_some_and(|snapshot| snapshot.key == creation.key
        && matches!(snapshot.target, GestureTarget::EqNodeCreation { device: target } if target == device));
    let valid = owns_key
        && current(view, device).as_ref() == Some(&creation.expected)
        && view.state.as_ref().is_some_and(|s| {
            s.project.next_identity() == creation.next_id
                && s.project
                    .device(device)
                    .is_some_and(|entry| entry.active_variant() == creation.expected_variant)
        })
        && view
            .device_panel
            .eq_panels
            .get(&device)
            .is_some_and(|panel| {
                panel.selected == Some(creation.id)
                    && creation
                        .state
                        .node(creation.id)
                        .is_ok_and(|node| node.bank == panel.bank)
            });
    if !valid || event.phase == ResponseGraphPhase::Cancel {
        if owns_key && !view.device_panel.gesture.has_pending_terminal() {
            let _ = view.cancel_device_gesture();
        }
        creation.terminal = view.device_panel.gesture.terminal();
        if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
            if panel.selected == Some(creation.id) {
                panel.selected = creation.selected_before;
            }
            if owns_key && creation.terminal.is_some() {
                panel.creation = Some(creation);
            }
        }
        if !valid {
            view.device_panel.message = Some("eq creation cancelled · source changed".into());
        }
    } else {
        let released = matches!(
            event.phase,
            ResponseGraphPhase::Commit
                | ResponseGraphPhase::Release
                | ResponseGraphPhase::ReleaseOutside
        );
        if (released || event.phase == ResponseGraphPhase::Change)
            && !view.device_panel.gesture.has_pending_terminal()
        {
            creation.update(event.position);
            let result = creation.snapshot().and_then(|snapshot| {
                if let Some(take) = &mut creation.recording {
                    let clock = view
                        .current_pass_clock()
                        .or_else(|| if released { take.last_clock() } else { None });
                    if let Some(clock) = clock {
                        take.push(snapshot, clock)?;
                    }
                }
                if !released {
                    return view
                        .device_panel
                        .gesture
                        .change_eq_creation(snapshot)
                        .map(|_| ());
                }
                let Some(take) = creation.recording.take() else {
                    return view.device_panel.gesture.finish_eq_creation(snapshot);
                };
                let clock = take.last_clock().ok_or("eq automation clock unavailable")?;
                let region = view
                    .state
                    .as_ref()
                    .and_then(|state| state.project.loop_region());
                let end = crate::editor::automation_modes::toggle_end(clock, region)
                    .ok_or("eq automation clock exhausted")?;
                view.device_panel
                    .gesture
                    .finish_recorded_eq_creation(snapshot, take, end)
            });
            if let Err(error) = result {
                let _ = view.cancel_device_gesture();
                view.device_panel.message = Some(error.into());
            } else {
                view.pump_device_gesture();
            }
        }
        creation.terminal = view.device_panel.gesture.terminal();
        if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
            panel.creation = Some(creation);
        }
    }
    cx.notify();
}
pub(super) fn handle_event(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    generation: u64,
    graph: gpui::EntityId,
    event: ResponseGraphEvent,
) {
    if generation != view.project_generation {
        return;
    }
    let Some(panel) = view.device_panel.eq_panels.get(&device) else {
        return;
    };
    let (selected, bank) = (panel.selected, panel.bank);
    let group = panel.group.clone();
    if event.phase == ResponseGraphPhase::Remove {
        if view.selection_delete_blocked()
            || panel.creation.is_some()
            || current(view, device).as_ref() != Some(&panel.authored_state)
        {
            return;
        }
        if group.len() > 1 {
            remove_nodes(view, cx, device, group);
        } else if let Some(id) = selected.filter(|id| id.value() == event.node_id) {
            remove_nodes(view, cx, device, vec![id]);
        }
        return;
    }
    if event.node_id == 0 {
        if let ResponseGraphPhase::Create(trigger) = event.phase {
            begin_creation(view, cx, device, graph, event.position, trigger, bank);
        } else {
            creation_event(view, cx, device, event);
        }
        return;
    }
    let Ok(id) = NodeId::new(u64::from(event.node_id)) else {
        return;
    };
    let Some(expected) = current(view, device) else {
        return;
    };
    let Ok(state) = EqState::from_editor(&expected) else {
        return;
    };
    let Ok(node) = state.node(id) else {
        return;
    };
    match event.phase {
        ResponseGraphPhase::Press => {
            let delete_on_release = event.modifiers == gpui::Modifiers::secondary_key()
                || (event.modifiers == gpui::Modifiers::default()
                    && panel.entity.read(cx).is_node_double_pressed(event.node_id));
            if let Some(p) = view.device_panel.eq_panels.get_mut(&device) {
                p.delete_on_release = delete_on_release.then_some(id);
            }
            if !delete_on_release
                && view
                    .device_panel
                    .eq_panels
                    .get(&device)
                    .is_some_and(|p| p.armed)
            {
                audition(view, device, id);
            }
        }
        ResponseGraphPhase::Release => {
            if let Some(audio) = view.audio.as_mut() {
                let _ = audio.control.audition_release();
            }
            let delete_id = view.device_panel.eq_panels.get_mut(&device).and_then(|p| {
                if p.collapse.take() == Some(id) {
                    p.group.clear();
                }
                (p.delete_on_release.take() == Some(id)).then_some(id)
            });
            if let Some(delete_id) = delete_id
                && !view.selection_delete_blocked()
                && view.device_panel.eq_panels.get(&device).is_some_and(|p| {
                    p.creation.is_none()
                        && current(view, device).as_ref() == Some(&p.authored_state)
                })
            {
                remove_nodes(view, cx, device, vec![delete_id]);
            }
        }
        ResponseGraphPhase::ReleaseOutside => {
            if let Some(p) = view.device_panel.eq_panels.get_mut(&device) {
                p.delete_on_release = None;
            }
            if let Some(audio) = view.audio.as_mut() {
                let _ = audio.control.audition_cancel();
            }
        }
        ResponseGraphPhase::Select => {
            if finalize_controls_except_graph(view, cx, graph)
                && let Some(p) = view.device_panel.eq_panels.get_mut(&device)
            {
                selection::select_node(
                    &mut p.selected,
                    &mut p.group,
                    &mut p.collapse,
                    id,
                    event.modifiers.shift,
                );
            }
        }
        ResponseGraphPhase::Begin => {
            let start_audition = view
                .device_panel
                .eq_panels
                .get_mut(&device)
                .is_some_and(|p| {
                    p.collapse = None;
                    let deferred = p.delete_on_release.take().is_some();
                    deferred && p.armed
                });
            if start_audition {
                audition(view, device, id);
            }
            if group.len() > 1 && group.contains(&id) {
                gestures::group_event(view, cx, device, *node, &group, event);
            } else {
                gestures::paired_event(view, cx, device, *node, event);
            }
        }
        ResponseGraphPhase::Change | ResponseGraphPhase::Commit | ResponseGraphPhase::Cancel => {
            if event.phase == ResponseGraphPhase::Cancel {
                if let Some(p) = view.device_panel.eq_panels.get_mut(&device) {
                    p.delete_on_release = None;
                }
                if let Some(audio) = view.audio.as_mut() {
                    let _ = audio.control.audition_cancel();
                }
            }
            if view
                .device_panel
                .eq_panels
                .get(&device)
                .is_some_and(|p| p.group_drag.is_some())
            {
                gestures::group_event(view, cx, device, *node, &group, event);
            } else {
                gestures::paired_event(view, cx, device, *node, event);
            }
        }
        _ => {}
    }
    cx.notify();
}
