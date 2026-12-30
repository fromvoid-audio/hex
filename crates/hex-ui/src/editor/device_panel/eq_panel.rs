//! Sparse EQ editing. Opaque edits use atomic canonical state replacement;
//! scalar graph drags use the existing paired-parameter gesture protocol.
//! Selection is view state: `selected` drives the footer controls and a
//! marquee `group` holds a multi-selection. A blank click clears selection,
//! a blank drag draws a marquee, and dragging a curve preview adds a node.
//! Double-click blank space to add a node. Drag on the second press or
//! Command-drag blank space to position it.
//! Double-click or Command-click an existing node to delete it in one edit.
//! Command-drag a bell vertically to adjust Q without moving frequency or gain.
//! The wheel edits the hovered node’s Q. Shift-wheel edits low/high cut slope.
//! Shift-Command toggles marquee hits.
//! Shift-press on a node adds it to the group. Dragging a grouped
//! node moves the group as one parameter-snapshot gesture, and removal deletes
//! the group in one atomic replacement, so one Undo reverts either.
use super::*;
use gpui::{Entity, Focusable as _, Subscription};
use hex_devices::eq::{self, EqState, Node, NodeId, NodeParameter};
use hex_lattice_contract::ParameterId;
use hex_session::device_gesture::{
    EqNodeCreationSnapshot, GestureKey, GesturePhase, GestureTarget, ParameterPairValue,
};
use hex_widgets::{
    ResponseGraph, ResponseGraphEvent, ResponseGraphLive, ResponseGraphLiveNode,
    ResponseGraphMarqueeEvent, ResponseGraphModel, ResponseGraphNode, ResponseGraphPhase,
};

mod axes;
pub(super) mod gestures;
mod group_move;
mod state_edit;
use group_move::{frequency_from_x, q_from_y};
mod node_geometry;
use node_geometry::{creation_kind, node_position};
mod scroll_queue;
pub(in crate::editor) use scroll_queue::after_worker_event as after_scroll_worker_event;
mod response;
mod sampling;
mod selection;
mod slope;
mod spectrum;
pub(super) use spectrum::SpectrumSelection;
pub(in crate::editor) use spectrum::reconcile as reconcile_spectrum;
pub(super) use spectrum::{
    result as spectrum_result, sync_visible as sync_visible_spectra, toggle as spectrum_toggle,
};

mod actions;
mod interaction;
mod model;
mod render_body;

#[cfg(all(test, feature = "ui-test-support"))]
pub(super) use actions::{
    graph_for_test, nested_pair_begin_for_test, queued_scrolls_for_test, selection_for_test,
    spectrum_intent_for_test,
};
pub(super) use interaction::toggle_selected_nodes_enabled;
use interaction::{
    handle_event, marquee_event, reconcile_creation, remove_nodes, update_creation_node,
};
#[cfg(all(test, not(feature = "ui-test-support")))]
use model::spectrum_layers;
use model::{ResponseModelInput, current, edit, ready_with_excluded_graph, response_model};
pub(super) use model::{push_live_modulation, push_live_spectrum};
pub(super) use render_body::render_body;
use render_body::text_segment_button;

pub(super) const FRAME_WIDTH: f32 = crate::device_composition::EQ_FRAME_WIDTH;

pub(super) fn is_eq_panel(kind: hex_lattice_contract::DeviceTypeId) -> bool {
    hex_devices::effect_panel_type(kind) == eq::EQ_TYPE_ID
}

fn listening_ranges(
    selection: Option<hex_audio::reference_player::MonitorSelection>,
    sample_rate: u32,
) -> Vec<[f32; 2]> {
    // Keep a range clipped to the right edge so a band above the EQ axis
    // dims the whole plot. Only bypass or unavailable monitoring clears it.
    let x = |hz: u16| axes::x(f32::from(hz), sample_rate);
    selection
        .unwrap_or_default()
        .ranges()
        .map(|(low, high)| [low.map_or(0.0, x), high.map_or(1.0, x)])
        .collect()
}

pub(in crate::editor) fn supports_eq_audition(kind: hex_lattice_contract::DeviceTypeId) -> bool {
    is_eq_panel(kind)
        && hex_devices::native_registry()
            .ok()
            .and_then(|registry| registry.definition(kind))
            .is_some_and(|definition| definition.supports_transient_audition())
}

pub(super) struct Panel {
    entity: Entity<ResponseGraph>,
    _subscription: Subscription,
    _scroll_subscription: Subscription,
    _marquee_subscription: Subscription,
    generation: u64,
    authored_state: NativeDeviceState,
    selected: Option<NodeId>,
    /// Marquee multi-selection (two or more nodes, including `selected`).
    group: Vec<NodeId>,
    /// A stationary press on a grouped node collapses the group on release.
    collapse: Option<NodeId>,
    /// A drag or cancellation disarms double-click and Command-click removal.
    delete_on_release: Option<NodeId>,
    pub(in crate::editor::device_panel) group_drag: Option<gestures::GroupDrag>,
    armed: bool,
    show_input: bool,
    grab_peak: bool,
    focus_subscription: Option<Subscription>,
    graph_focus_subscription: Option<Subscription>,
    pair_drag: Option<gestures::PairDrag>,
    pub(in crate::editor::device_panel) node_scroll: Option<gestures::NodeScroll>,
    scroll_queue: scroll_queue::Queue,
    scroll_blur_subscription: Option<Subscription>,
    bank: u8,
    creation: Option<Creation>,
    cancel_creation_capture: bool,
    response: Option<(NativeDeviceState, u32, response::Curves)>,
    owner: hex_engine::ProcessorChainOwner,
    sample_rate: u32,
}

impl Panel {
    pub(super) fn entity_id(&self) -> gpui::EntityId {
        self.entity.entity_id()
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn graph(&self) -> Entity<ResponseGraph> {
        self.entity.clone()
    }

    pub(in crate::editor) fn entity_focus_handle(&self, cx: &gpui::App) -> gpui::FocusHandle {
        self.entity.read(cx).focus_handle(cx)
    }

    pub(super) fn cancel(&self, cx: &mut Context<EditorView>) {
        self.entity.update(cx, |graph, cx| graph.cancel(cx));
    }

    pub(super) fn set_hover_modifiers(
        &self,
        modifiers: gpui::Modifiers,
        cx: &mut Context<EditorView>,
    ) {
        self.entity
            .update(cx, |graph, cx| graph.set_hover_modifiers(modifiers, cx));
    }

    pub(super) fn release_pointer_capture(&mut self, cx: &mut Context<EditorView>) -> bool {
        let had_active = self.pair_drag.take().is_some()
            | self.group_drag.take().is_some()
            | self.delete_on_release.take().is_some()
            | self.node_scroll.take().is_some();
        self.scroll_queue.clear_pending();
        let had_graph = self
            .entity
            .update(cx, |graph, cx| graph.release_pointer_capture(cx));
        had_active || had_graph
    }
}

struct Creation {
    recording: Option<hex_session::device_gesture::EqCreationRecording>,
    key: GestureKey,
    terminal: Option<(GesturePhase, u64)>,
    expected: NativeDeviceState,
    expected_variant: hex_project::DeviceVariant,
    state: EqState,
    next_id: u64,
    id: NodeId,
    selected_before: Option<NodeId>,
    sample_rate: u32,
}

impl Creation {
    fn update(&mut self, position: [f32; 2]) {
        if let Some(node) = self.state.nodes.iter_mut().find(|node| node.id == self.id) {
            update_creation_node(node, position, self.sample_rate);
        }
    }
    fn snapshot(&self) -> Result<EqNodeCreationSnapshot, &'static str> {
        let node = *self
            .state
            .node(self.id)
            .map_err(|_| "eq creation node is missing")?;
        EqNodeCreationSnapshot::new(node, self.expected_variant, self.next_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_audio::reference_player::MonitorBand;

    #[test]
    fn listening_ranges_clip_to_the_eq_axis_without_turning_into_bypass() {
        let rate = 8_000;
        let ranges = |band: MonitorBand| listening_ranges(Some(band.into()), rate);
        assert!(listening_ranges(None, rate).is_empty());
        assert!(ranges(MonitorBand::Full).is_empty());
        assert_eq!(ranges(MonitorBand::Sub), [[0.0, axes::x(60.0, rate)]]);
        assert_eq!(
            ranges(MonitorBand::Presence),
            [[axes::x(2_000.0, rate), 1.0]]
        );
        assert_eq!(ranges(MonitorBand::High), [[1.0, 1.0]]);
    }
}
