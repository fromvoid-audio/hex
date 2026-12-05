//! Operator envelope graph gesture admission, pending edit storage, and retirement.
use super::*;

pub(super) fn begin_gesture(
    view: &mut EditorView,
    key: GraphKey,
    event: ResponseGraphEvent,
    cx: &mut Context<EditorView>,
) {
    let Some(graph) = view
        .device_panel
        .operator_envelope_graphs
        .get(&key)
        .map(|graph| graph.entity.entity_id())
    else {
        return;
    };
    if event.node_id > 3
        || !finalize_controls_except_graph(view, cx, graph)
        || view.device_panel.gesture.snapshot().is_some()
    {
        return;
    }
    let Some([initial, peak, sustain, attack, decay, release]) = envelope_values(view, key) else {
        return;
    };
    let base = 33 + key.operator as u32 * 6;
    let gesture = GraphGesture {
        node_id: event.node_id,
        initial: [initial, peak, sustain, attack, decay, release],
    };
    let begin_result = match event.node_id {
        0 => view.begin_device_gesture(
            GestureTarget::DeviceParameter {
                device: key.device,
                parameter: id(base),
            },
            ParameterValue::Float(initial),
        ),
        1 => view.begin_device_pair_gesture(
            key.device,
            id(base + 1),
            id(base + 3),
            ParameterPairValue {
                first: ParameterValue::Float(peak),
                second: ParameterValue::Float(attack),
            },
        ),
        2 => view.begin_device_pair_gesture(
            key.device,
            id(base + 2),
            id(base + 4),
            ParameterPairValue {
                first: ParameterValue::Float(sustain),
                second: ParameterValue::Float(decay),
            },
        ),
        3 => view.begin_device_gesture(
            GestureTarget::DeviceParameter {
                device: key.device,
                parameter: id(base + 5),
            },
            ParameterValue::Float(release),
        ),
        _ => return,
    };
    if let Err(error) = begin_result {
        view.device_panel.message = Some(error.to_owned());
        return;
    }
    view.device_panel
        .operator_envelope_gestures
        .insert(key, gesture);
    if let Some(graph) = view.device_panel.operator_envelope_graphs.get_mut(&key) {
        graph.selected_node = event.node_id;
    }
    let Some((target, values)) = edit_values(key.operator, gesture, event.position) else {
        let _ = view.cancel_device_gesture();
        view.device_panel.operator_envelope_gestures.remove(&key);
        return;
    };
    store_pending(view, key, target, values);
    cx.notify();
}

#[derive(Clone, Copy)]
pub(super) enum EditValues {
    Single(ParameterValue),
    Pair(ParameterPairValue),
}

pub(super) fn edit_values(
    operator: usize,
    gesture: GraphGesture,
    [x, y]: [f32; 2],
) -> Option<(u32, EditValues)> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let attack = gesture.initial[3];
    let x = x.clamp(0.0, 1.0);
    let y = y.clamp(0.0, 1.0);
    let base = 33 + operator as u32 * 6;
    Some(match gesture.node_id {
        0 => (base, EditValues::Single(ParameterValue::Float(y))),
        1 => {
            let next_attack = stage_seconds(x, 0.0, ATTACK_LIMIT_SECONDS);
            (
                base + 1,
                EditValues::Pair(ParameterPairValue {
                    first: ParameterValue::Float(y),
                    second: ParameterValue::Float(next_attack),
                }),
            )
        }
        2 => {
            let next_decay = stage_seconds(
                x - stage_width(attack, 0.0, ATTACK_LIMIT_SECONDS),
                MIN_DECAY_RELEASE_SECONDS,
                DECAY_LIMIT_SECONDS,
            );
            (
                base + 2,
                EditValues::Pair(ParameterPairValue {
                    first: ParameterValue::Float(y),
                    second: ParameterValue::Float(next_decay),
                }),
            )
        }
        3 => {
            let next_release = stage_seconds(
                x - STAGE_WIDTH * 2.0,
                MIN_DECAY_RELEASE_SECONDS,
                RELEASE_LIMIT_SECONDS,
            );
            (
                base + 5,
                EditValues::Single(ParameterValue::Float(next_release)),
            )
        }
        _ => return None,
    })
}

pub(super) fn store_pending(view: &mut EditorView, key: GraphKey, target: u32, values: EditValues) {
    let base = 33 + key.operator as u32 * 6;
    match values {
        EditValues::Single(value) => {
            view.device_panel.pending_values.insert(
                ParameterKey {
                    device: key.device,
                    parameter: id(target),
                },
                value,
            );
        }
        EditValues::Pair(pair) => {
            let second = match target {
                parameter if parameter == base + 1 => base + 3,
                parameter if parameter == base + 2 => base + 4,
                _ => return,
            };
            view.device_panel.pending_values.insert(
                ParameterKey {
                    device: key.device,
                    parameter: id(target),
                },
                pair.first,
            );
            view.device_panel.pending_values.insert(
                ParameterKey {
                    device: key.device,
                    parameter: id(second),
                },
                pair.second,
            );
        }
    }
}

pub(super) fn clear_pending(view: &mut EditorView, key: GraphKey, node_id: u32) {
    let base = 33 + key.operator as u32 * 6;
    let indices: &[u32] = match node_id {
        0 => &[0],
        1 => &[1, 3],
        2 => &[2, 4],
        3 => &[5],
        _ => &[],
    };
    for index in indices {
        view.device_panel.pending_values.remove(&ParameterKey {
            device: key.device,
            parameter: id(base + index),
        });
    }
}

pub(super) fn envelope_values(view: &mut EditorView, key: GraphKey) -> Option<[f32; 6]> {
    let parameters = view
        .device_panel
        .views
        .get(&key.device)
        .and_then(|(_, _, view)| view.as_ref().ok())?
        .parameters
        .clone();
    let base = 33 + key.operator as u32 * 6;
    let mut values = [0.0; 6];
    for (index, value) in values.iter_mut().enumerate() {
        *value = match super::super::value(view, key.device, &parameters, id(base + index as u32))?
        {
            ParameterValue::Float(value) if value.is_finite() => value,
            _ => return None,
        };
    }
    Some(values)
}

pub(in crate::editor::device_panel) fn retire_removed(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    alive: &HashSet<DeviceId>,
) {
    let stale: Vec<_> = view
        .device_panel
        .operator_envelope_graphs
        .keys()
        .filter(|key| !alive.contains(&key.device))
        .copied()
        .collect();
    for key in stale {
        cancel_key_gesture(view, key);
        if let Some(graph) = view.device_panel.operator_envelope_graphs.remove(&key) {
            graph.entity.update(cx, |graph, cx| graph.cancel(cx));
        }
    }
}

pub(in crate::editor::device_panel) fn retire_hidden(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    visible_operator: Option<usize>,
) {
    let stale: Vec<_> = view
        .device_panel
        .operator_envelope_graphs
        .keys()
        .filter(|key| key.device == device && Some(key.operator) != visible_operator)
        .copied()
        .collect();
    for key in stale {
        cancel_key_gesture(view, key);
        if let Some(graph) = view.device_panel.operator_envelope_graphs.remove(&key) {
            graph.entity.update(cx, |graph, cx| graph.cancel(cx));
        }
    }
}

pub(in crate::editor::device_panel) fn cancel_all(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
) {
    let active: Vec<_> = view
        .device_panel
        .operator_envelope_gestures
        .keys()
        .copied()
        .collect();
    for key in active {
        cancel_key_gesture(view, key);
    }
    let graphs = std::mem::take(&mut view.device_panel.operator_envelope_graphs);
    for (_, graph) in graphs {
        graph.entity.update(cx, |graph, cx| graph.cancel(cx));
    }
    view.device_panel.operator_envelope_gestures.clear();
}

pub(super) fn cancel_key_gesture(view: &mut EditorView, key: GraphKey) {
    let Some(gesture) = view.device_panel.operator_envelope_gestures.remove(&key) else {
        return;
    };
    clear_pending(view, key, gesture.node_id);
    let Some(snapshot) = view.device_panel.gesture.snapshot() else {
        return;
    };
    if gesture_target_matches(key, gesture.node_id, snapshot.target) {
        let _ = view.cancel_device_gesture();
    }
}

pub(super) fn gesture_target_matches(key: GraphKey, node_id: u32, target: GestureTarget) -> bool {
    let base = 33 + key.operator as u32 * 6;
    match (node_id, target) {
        (0, GestureTarget::DeviceParameter { device, parameter }) => {
            device == key.device && parameter == id(base)
        }
        (
            1,
            GestureTarget::DeviceParameterPair {
                device,
                first,
                second,
            },
        ) => device == key.device && first == id(base + 1) && second == id(base + 3),
        (
            2,
            GestureTarget::DeviceParameterPair {
                device,
                first,
                second,
            },
        ) => device == key.device && first == id(base + 2) && second == id(base + 4),
        (3, GestureTarget::DeviceParameter { device, parameter }) => {
            device == key.device && parameter == id(base + 5)
        }
        _ => false,
    }
}
