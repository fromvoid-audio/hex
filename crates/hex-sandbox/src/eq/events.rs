//! EQ fixture bank, marquee, and graph event handlers backed by `hex-ui-model::eq_panel`.
use super::controls::sync_selected_controls;
use super::{DragSnapshot, SAMPLE_RATE, current};
use crate::gallery::{Fixture, Gallery};
use gpui::Context;
use hex_devices::eq::{self, Node, NodeId, NodeKind};
use hex_ui_kit::eq_panel::node_geometry as ui_node_geometry;
use hex_ui_model::eq_panel::{group_move, node_geometry, selection};
use hex_widgets::{ResponseGraphEvent, ResponseGraphMarqueeEvent, ResponseGraphPhase};

pub(super) fn select_bank(
    fixture: &mut Fixture,
    bank: u8,
    cx: &mut Context<Gallery>,
) -> Result<(), String> {
    let state = current(fixture, cx).ok_or("eq fixture unavailable")?;
    let local = fixture.eq_local.as_mut().ok_or("eq fixture unavailable")?;
    local.state = state;
    local.bank = bank;
    local.group.clear();
    local.collapse = None;
    local.select_first_in_bank();
    sync_selected_controls(fixture, cx)
}

pub(super) fn handle_marquee(
    fixture: &mut Fixture,
    event: &ResponseGraphMarqueeEvent,
    cx: &mut Context<Gallery>,
) -> Result<(), String> {
    let state = current(fixture, cx).ok_or("eq fixture unavailable")?;
    let local = fixture.eq_local.as_mut().ok_or("eq fixture unavailable")?;
    local.state = state;
    local.collapse = None;
    let members: Vec<_> = event
        .selected
        .iter()
        .copied()
        .filter(|raw| {
            NodeId::new(u64::from(*raw))
                .ok()
                .and_then(|id| local.state.node(id).ok())
                .is_some_and(|node| node.bank == local.bank)
        })
        .collect();
    selection::apply_marquee(&mut local.selected, &mut local.group, &members);
    sync_selected_controls(fixture, cx)
}

pub(super) fn handle_graph_event(
    fixture: &mut Fixture,
    event: ResponseGraphEvent,
    cx: &mut Context<Gallery>,
) -> Result<(), String> {
    let mut state = current(fixture, cx).ok_or("eq fixture unavailable")?;
    let local = fixture.eq_local.as_mut().ok_or("eq fixture unavailable")?;
    match event.phase {
        ResponseGraphPhase::Create(trigger) => {
            if state.nodes.len() >= eq::MAX_NODES {
                return Err("eq band limit reached".into());
            }
            let id = NodeId::new(u64::from(state.next_node_id)).map_err(|e| e.to_string())?;
            let mut node = Node::new(id, 1_000.0, 0.0, local.bank).map_err(|e| e.to_string())?;
            node.kind = node_geometry::creation_kind(
                event.position,
                ui_node_geometry::creation_gesture(trigger),
            );
            group_move::apply_node_position(&mut node, event.position, SAMPLE_RATE);
            state.add(node).map_err(|e| e.to_string())?;
            local.state = state;
            local.selected = Some(id);
            local.group.clear();
            local.collapse = None;
            sync_selected_controls(fixture, cx)?;
        }
        ResponseGraphPhase::Select => {
            let id = NodeId::new(u64::from(event.node_id)).map_err(|e| e.to_string())?;
            let _ = state.node(id).map_err(|e| e.to_string())?;
            local.state = state;
            selection::select_node(
                &mut local.selected,
                &mut local.group,
                &mut local.collapse,
                id,
                event.modifiers.shift,
            );
            sync_selected_controls(fixture, cx)?;
        }
        ResponseGraphPhase::Remove => {
            let id = NodeId::new(u64::from(event.node_id)).map_err(|e| e.to_string())?;
            let targets: Vec<NodeId> = if local.group.contains(&id) {
                local.group.clone()
            } else {
                vec![id]
            };
            for target in &targets {
                state.remove(*target).map_err(|e| e.to_string())?;
            }
            local.state = state;
            local.group.retain(|member| !targets.contains(member));
            if local.group.len() < 2 {
                local.group.clear();
            }
            local.collapse = None;
            local.select_first_in_bank();
            sync_selected_controls(fixture, cx)?;
        }
        ResponseGraphPhase::Begin => {
            let id = NodeId::new(u64::from(event.node_id)).map_err(|e| e.to_string())?;
            let node = *state.node(id).map_err(|e| e.to_string())?;
            let group_origins = if local.group.contains(&id) {
                if local.group.len() > group_move::MAX_GROUP_NODES {
                    return Err("eq group move is limited to 32 nodes".into());
                }
                local
                    .group
                    .iter()
                    .filter_map(|member| state.node(*member).ok().copied())
                    .map(|member| {
                        (
                            member.id,
                            member.kind,
                            node_geometry::node_position(&member, SAMPLE_RATE),
                        )
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let command_q_origin = (group_origins.is_empty()
                && node.kind == NodeKind::Bell
                && event.modifiers.platform
                && !event.modifiers.alt
                && !event.modifiers.control)
                .then_some(node.q);
            local.drag = Some(DragSnapshot {
                before: state.clone(),
                selected: local.selected,
                group: local.group.clone(),
                origin: event.position,
                command_q_origin,
                group_origins,
            });
            local.selected = Some(id);
            local.collapse = None;
            local.state = state;
        }
        ResponseGraphPhase::Change | ResponseGraphPhase::Commit => {
            let id = NodeId::new(u64::from(event.node_id)).map_err(|e| e.to_string())?;
            if let Some(drag) = local.drag.as_ref()
                && !drag.group_origins.is_empty()
            {
                let delta = [
                    event.position[0] - drag.origin[0],
                    event.position[1] - drag.origin[1],
                ];
                for &(member_id, kind, origin) in &drag.group_origins {
                    if let Some(node) = state.nodes.iter_mut().find(|n| n.id == member_id) {
                        let (freq, vertical) = group_move::values(kind, origin, delta, SAMPLE_RATE);
                        node.frequency_hz = freq;
                        match vertical {
                            group_move::Vertical::Gain(value) => node.gain_db = value,
                            group_move::Vertical::Q(value) => node.q = value,
                        }
                    }
                }
            } else if let Some(drag) = local.drag.as_ref()
                && let Some(initial_q) = drag.command_q_origin
            {
                if let Some(node) = state.nodes.iter_mut().find(|n| n.id == id) {
                    node.q = group_move::relative_q(initial_q, event.position[1] - drag.origin[1]);
                }
            } else if let Some(node) = state.nodes.iter_mut().find(|n| n.id == id) {
                group_move::apply_node_position(node, event.position, SAMPLE_RATE);
            }
            local.state = state;
            if event.phase == ResponseGraphPhase::Commit {
                local.drag = None;
            }
            sync_selected_controls(fixture, cx)?;
        }
        ResponseGraphPhase::Cancel => {
            if let Some(drag) = local.drag.take() {
                local.state = drag.before;
                local.selected = drag.selected;
                local.group = drag.group;
                local.collapse = None;
                sync_selected_controls(fixture, cx)?;
            }
        }
        ResponseGraphPhase::Release | ResponseGraphPhase::ReleaseOutside => {
            if let Some(id) = local.collapse.take() {
                local.group.clear();
                local.selected = Some(id);
                sync_selected_controls(fixture, cx)?;
            }
        }
        ResponseGraphPhase::Press => {}
    }
    Ok(())
}
