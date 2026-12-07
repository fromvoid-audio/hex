//! Audio-free EQ catalog using the production response graph, shared
//! `hex-ui-model::eq_panel` math, and `hex-ui-kit::eq_panel` display adapters.
//! The fixture owns disposable EQ state only; it does not maintain a parallel
//! undo stack, async action queue, or production worker choreography.
#[path = "eq/controls.rs"]
mod controls;
#[path = "eq/events.rs"]
mod events;
#[cfg(all(test, feature = "ui-test-support"))]
#[path = "eq/tests.rs"]
mod tests;
#[path = "eq/view.rs"]
mod view;

use super::Fixture;
use hex_devices::eq::{EqState, Node, NodeId, NodeKind};

pub(super) const SAMPLE_RATE: u32 = 48_000;
pub(super) const SPECTRUM_TOGGLE: usize = 6;
pub(super) const INPUT_TOGGLE: usize = 7;
pub(super) const AUDITION_TOGGLE: usize = 8;

pub(super) const NODE_KINDS: [NodeKind; 6] = [
    NodeKind::Bell,
    NodeKind::LowShelf,
    NodeKind::HighShelf,
    NodeKind::LowCut,
    NodeKind::HighCut,
    NodeKind::Notch,
];

pub(super) use controls::fixture;
#[cfg(all(test, feature = "ui-test-support"))]
pub(super) use view::model;
pub(super) use view::{body, sync};

/// Pre-drag state and shared `eq_panel::group_move` anchor snapshot for one active drag.
pub(super) struct DragSnapshot {
    pub(super) before: EqState,
    pub(super) selected: Option<NodeId>,
    pub(super) group: Vec<NodeId>,
    pub(super) origin: [f32; 2],
    pub(super) command_q_origin: Option<f32>,
    pub(super) group_origins: Vec<(NodeId, NodeKind, [f32; 2])>,
}

/// Ephemeral catalog state; it never owns a project, history stack, or audio resource.
pub(super) struct Local {
    pub(super) state: EqState,
    pub(super) selected: Option<NodeId>,
    pub(super) bank: u8,
    pub(super) group: Vec<NodeId>,
    pub(super) collapse: Option<NodeId>,
    pub(super) drag: Option<DragSnapshot>,
}

impl Local {
    pub(super) fn new() -> Result<Self, String> {
        let id = NodeId::new(1).map_err(|e| e.to_string())?;
        let mut state = EqState::default();
        state
            .add(Node::new(id, 1_000.0, 6.0, 0).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        Ok(Self {
            state,
            selected: Some(id),
            bank: 0,
            group: Vec::new(),
            collapse: None,
            drag: None,
        })
    }

    pub(super) fn selected_node(&self) -> Option<Node> {
        self.selected
            .and_then(|id| self.state.node(id).ok().copied())
    }

    pub(super) fn selected_node_mut(&mut self) -> Option<&mut Node> {
        let id = self.selected?;
        self.state.nodes.iter_mut().find(|node| node.id == id)
    }

    pub(super) fn select_first_in_bank(&mut self) {
        self.selected = self
            .state
            .nodes
            .iter()
            .find(|node| node.bank == self.bank)
            .map(|node| node.id);
    }
}

pub(super) fn has_selected(fixture: &Fixture) -> bool {
    fixture
        .eq_local
        .as_ref()
        .is_some_and(|local| local.selected.is_some())
}

pub(super) fn apply_numeric(fixture: &mut Fixture, index: usize, value: f64) {
    let Some(local) = fixture.eq_local.as_mut() else {
        return;
    };
    let value = value as f32;
    if index == 0 {
        local.state.output_gain = value;
    } else if let Some(node) = local.selected_node_mut() {
        match index {
            1 => node.frequency_hz = value,
            2 => node.gain_db = value,
            3 => node.q = value,
            _ => {}
        }
    }
}

pub(super) fn current(fixture: &Fixture, cx: &gpui::App) -> Option<EqState> {
    let local = fixture.eq_local.as_ref()?;
    let mut state = local.state.clone();
    let value = |i: usize| fixture.numbers[i].entity.read(cx).value() as f32;
    state.mode = fixture.selectors[0].read(cx).selected() as u8;
    state.output_gain = value(0);
    if let Some(node) = local
        .selected
        .and_then(|id| state.nodes.iter_mut().find(|n| n.id == id))
    {
        node.frequency_hz = value(1);
        node.gain_db = value(2);
        node.q = value(3);
        node.slope = fixture.selectors[2].read(cx).selected() as u8;
        node.enabled = fixture.toggles[0].read(cx).checked();
        node.kind = NODE_KINDS[fixture.selectors[1].read(cx).selected()];
    }
    Some(state)
}
