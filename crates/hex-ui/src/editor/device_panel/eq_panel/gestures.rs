//! Pointer edit plans capture the stable node, parameter pair and worker key.
use super::*;
use hex_session::device_gesture::GestureKey;

#[derive(Clone, Copy)]
pub(super) struct PairDrag {
    node: Node,
    first: ParameterId,
    second: ParameterId,
    key: GestureKey,
    origin_y: f32,
    mode: PairMode,
    touch: super::super::eq_automation::DragTouch,
}

#[derive(Clone, Copy)]
enum PairMode {
    Gain,
    Q,
    CommandQ,
}

fn live_gesture_matches(view: &EditorView, key: GestureKey) -> bool {
    !view.device_panel.gesture.has_pending_terminal()
        && view
            .device_panel
            .gesture
            .snapshot()
            .is_some_and(|snapshot| {
                snapshot.key == key && snapshot.key.generation == view.project_generation
            })
}

pub(super) fn paired_event(
    view: &mut EditorView,
    cx: &Context<EditorView>,
    device: DeviceId,
    node: Node,
    event: ResponseGraphEvent,
) {
    if event.phase == ResponseGraphPhase::Begin {
        // Never wipe an active, non-terminal pair drag on a nested Begin;
        // otherwise subsequent moves/commit drop on the floor and orphan the
        // live worker gesture.
        if let Some(active) = view
            .device_panel
            .eq_panels
            .get(&device)
            .and_then(|panel| panel.pair_drag)
            && live_gesture_matches(view, active.key)
        {
            return;
        }
        // A refused new Begin must never reuse an expired physical stream's
        // plan, even while its terminal worker acknowledgment is pending.
        if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
            panel.pair_drag = None;
        }
        let mode = if node.kind == eq::NodeKind::Bell
            && event.modifiers.secondary()
            && !event.modifiers.alt
            && (!cfg!(target_os = "macos") || !event.modifiers.control)
        {
            PairMode::CommandQ
        } else if matches!(
            node.kind,
            eq::NodeKind::LowCut | eq::NodeKind::HighCut | eq::NodeKind::Notch
        ) {
            PairMode::Q
        } else {
            PairMode::Gain
        };
        let Ok(first) = node.id.parameter(NodeParameter::Frequency) else {
            return;
        };
        let Ok(second) = node.id.parameter(if matches!(mode, PairMode::Gain) {
            NodeParameter::Gain
        } else {
            NodeParameter::Q
        }) else {
            return;
        };
        let initial = ParameterPairValue {
            first: ParameterValue::Float(node.frequency_hz),
            second: ParameterValue::Float(if matches!(mode, PairMode::Gain) {
                node.gain_db
            } else {
                node.q
            }),
        };
        if let Err(error) = view.begin_device_pair_gesture(device, first, second, initial) {
            view.device_panel.message = Some(error.into());
            return;
        }
        let Some(snapshot) = view.device_panel.gesture.snapshot() else {
            return;
        };
        let plan = PairDrag {
            node,
            first,
            second,
            key: snapshot.key,
            origin_y: event.position[1],
            mode,
            touch: super::super::eq_automation::DragTouch::new(
                event.position,
                view.device_panel
                    .eq_panels
                    .get(&device)
                    .and_then(|panel| panel.entity.read(cx).plot_bounds()),
            ),
        };
        if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
            panel.pair_drag = Some(plan);
        }
        return;
    }
    let Some(mut plan) = view
        .device_panel
        .eq_panels
        .get(&device)
        .and_then(|panel| panel.pair_drag)
    else {
        return;
    };
    if node.id != plan.node.id || node.kind != plan.node.kind
        || !view.device_panel.gesture.snapshot().is_some_and(|snapshot|
            snapshot.key == plan.key && snapshot.key.generation == view.project_generation
            && matches!(snapshot.target, GestureTarget::DeviceParameterPair {device:d,first:f,second:s}
                if d == device && f == plan.first && s == plan.second)) { return; }
    if event.phase == ResponseGraphPhase::Cancel {
        let _ = view.cancel_device_gesture();
        for parameter in [plan.first, plan.second] {
            view.device_panel
                .pending_values
                .remove(&ParameterKey { device, parameter });
        }
        if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
            panel.pair_drag = None;
        }
        return;
    }
    if !matches!(
        event.phase,
        ResponseGraphPhase::Change | ResponseGraphPhase::Commit
    ) {
        return;
    }
    let rate = view
        .state
        .as_ref()
        .map_or(48_000, |state| state.project.sample_rate());
    let values = ParameterPairValue {
        first: ParameterValue::Float(if matches!(plan.mode, PairMode::CommandQ) {
            plan.node.frequency_hz
        } else {
            frequency_from_x(event.position[0], rate)
        }),
        second: ParameterValue::Float(match plan.mode {
            PairMode::Gain => event.position[1] * 48.0 - 24.0,
            PairMode::Q => q_from_y(event.position[1]),
            // Use displacement from the pressed node, rather than mapping its
            // gain coordinate to an unrelated absolute Q at the drag threshold.
            PairMode::CommandQ => {
                group_move::relative_q(plan.node.q, event.position[1] - plan.origin_y)
            }
        }),
    };
    let result = if event.phase == ResponseGraphPhase::Commit {
        if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
            panel.pair_drag = None;
        }
        view.finish_device_pair_gesture(values)
    } else {
        view.change_device_pair_gesture(values).map(|_| ())
    };
    if let Err(error) = result {
        view.device_panel.message = Some(error.into());
    } else {
        if let Some(target) = plan.touch.moved(
            event.position,
            (!matches!(plan.mode, PairMode::CommandQ)).then_some(plan.first),
            plan.second,
        ) {
            view.remember_automation_parameter(device, target);
        }
        if event.phase == ResponseGraphPhase::Change
            && let Some(panel) = view.device_panel.eq_panels.get_mut(&device)
        {
            panel.pair_drag = Some(plan);
        }
        for (parameter, value) in [(plan.first, values.first), (plan.second, values.second)] {
            view.device_panel
                .pending_values
                .insert(ParameterKey { device, parameter }, value);
        }
    }
}

/// One grouped-node drag: every node keeps its press-time position plus the
/// pointer delta. Frequency and the vertical field (gain, or Q for cut/notch)
/// travel in one keyed parameter-snapshot gesture, so one Undo reverts it.
#[derive(Clone)]
pub(in crate::editor::device_panel) struct GroupDrag {
    key: GestureKey,
    origin: [f32; 2],
    nodes: Vec<(Node, [f32; 2])>,
    grabbed: NodeId,
    touch: super::super::eq_automation::DragTouch,
}

fn group_snapshot(
    nodes: &[(Node, [f32; 2])],
    delta: [f32; 2],
    rate: u32,
) -> Result<hex_lattice_contract::DeviceParameterSnapshot, &'static str> {
    if nodes.len() > group_move::MAX_GROUP_NODES {
        return Err("eq group move is limited to 32 nodes");
    }
    let mut entries = Vec::with_capacity(nodes.len() * 2);
    for (node, origin) in nodes {
        let (frequency_hz, vertical) = group_move::values(node.kind, *origin, delta, rate);
        let (field, value) = match vertical {
            group_move::Vertical::Q(value) => (NodeParameter::Q, value),
            group_move::Vertical::Gain(value) => (NodeParameter::Gain, value),
        };
        let frequency = node
            .id
            .parameter(NodeParameter::Frequency)
            .map_err(|_| "eq group node is invalid")?;
        let second = node
            .id
            .parameter(field)
            .map_err(|_| "eq group node is invalid")?;
        entries.push((frequency, ParameterValue::Float(frequency_hz)));
        entries.push((second, ParameterValue::Float(value)));
    }
    hex_lattice_contract::DeviceParameterSnapshot::new(&entries)
        .map_err(|_| "eq group move is limited to 32 nodes")
}

pub(in crate::editor::device_panel) fn group_event(
    view: &mut EditorView,
    cx: &Context<EditorView>,
    device: DeviceId,
    node: Node,
    group: &[NodeId],
    event: ResponseGraphEvent,
) {
    let rate = view
        .state
        .as_ref()
        .map_or(48_000, |state| state.project.sample_rate());
    if event.phase == ResponseGraphPhase::Begin {
        // Never wipe an active, non-terminal group drag on a nested Begin.
        if let Some(active_key) = view
            .device_panel
            .eq_panels
            .get(&device)
            .and_then(|panel| panel.group_drag.as_ref().map(|drag| drag.key))
            && live_gesture_matches(view, active_key)
        {
            return;
        }
        if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
            panel.group_drag = None;
        }
        if view.device_panel.gesture.snapshot().is_some() {
            view.device_panel.message = Some("wait for the current device edit, then retry".into());
            return;
        }
        let Some(state) = current(view, device).and_then(|state| EqState::from_editor(&state).ok())
        else {
            return;
        };
        let nodes: Vec<_> = group
            .iter()
            .filter_map(|id| state.node(*id).ok().copied())
            .map(|node| (node, node_position(&node, rate)))
            .collect();
        let result = group_snapshot(&nodes, [0.0, 0.0], rate)
            .and_then(|initial| view.begin_device_snapshot_gesture(device, initial));
        match result {
            Ok(key) => {
                if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
                    panel.group_drag = Some(GroupDrag {
                        key,
                        origin: event.position,
                        nodes,
                        grabbed: node.id,
                        touch: super::super::eq_automation::DragTouch::new(
                            event.position,
                            panel.entity.read(cx).plot_bounds(),
                        ),
                    });
                }
            }
            Err(error) => view.device_panel.message = Some(error.into()),
        }
        return;
    }
    let Some((plan_key, plan_grabbed)) =
        view.device_panel.eq_panels.get(&device).and_then(|panel| {
            panel
                .group_drag
                .as_ref()
                .map(|plan| (plan.key, plan.grabbed))
        })
    else {
        return;
    };
    let owned = view
        .device_panel
        .gesture
        .snapshot()
        .is_some_and(|snapshot| {
            snapshot.key == plan_key
                && snapshot.key.generation == view.project_generation
                && snapshot.target == GestureTarget::DeviceParameterSnapshot { device }
        })
        && !view.device_panel.gesture.has_pending_terminal();
    if !owned {
        if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
            panel.group_drag = None;
        }
        return;
    }
    if node.id != plan_grabbed {
        return;
    }
    let Some(mut plan) = view
        .device_panel
        .eq_panels
        .get_mut(&device)
        .and_then(|panel| panel.group_drag.take())
    else {
        return;
    };
    let delta = [
        event.position[0] - plan.origin[0],
        event.position[1] - plan.origin[1],
    ];
    let result = match event.phase {
        ResponseGraphPhase::Cancel => view.cancel_device_gesture(),
        ResponseGraphPhase::Commit => group_snapshot(&plan.nodes, delta, rate)
            .and_then(|values| view.device_panel.gesture.finish_snapshot(values))
            .map(|()| {
                view.pump_device_gesture();
            }),
        ResponseGraphPhase::Change => group_snapshot(&plan.nodes, delta, rate)
            .and_then(|values| {
                view.device_panel
                    .gesture
                    .change_snapshot(values)
                    .map(|_| ())
            })
            .map(|()| {
                view.pump_device_gesture();
            }),
        _ => Ok(()),
    };
    if let Err(error) = result {
        view.device_panel.message = Some(error.into());
    } else if matches!(
        event.phase,
        ResponseGraphPhase::Change | ResponseGraphPhase::Commit
    ) && let Ok(frequency) = node.id.parameter(NodeParameter::Frequency)
        && let Ok(vertical) = node.id.parameter(if group_move::edits_q(node.kind) {
            NodeParameter::Q
        } else {
            NodeParameter::Gain
        })
        && let Some(target) = plan.touch.moved(event.position, Some(frequency), vertical)
    {
        view.remember_automation_parameter(device, target);
    }
    if event.phase == ResponseGraphPhase::Change
        && let Some(panel) = view.device_panel.eq_panels.get_mut(&device)
    {
        panel.group_drag = Some(plan);
    }
}

#[derive(Clone, Copy)]
pub(in crate::editor::device_panel) struct NodeScroll {
    pub(super) key: GestureKey,
    pub(in crate::editor::device_panel) stream: u64,
    pub(super) parameter: ParameterId,
    pub(super) motion: WheelMotion,
    initial: Node,
}

/// A bounded sequence of clamped translations. Moving both endpoints keeps
/// reversals after saturation even when the initial value awaits a worker ACK.
#[derive(Clone, Copy)]
pub(super) struct WheelMotion {
    pub(super) shift: bool,
    pub(super) steps: i32,
    low: i32,
    high: i32,
}

impl WheelMotion {
    // One tick moves one percent of the logarithmic Q axis.
    const Q_STEPS: i32 = 100;

    fn limit(shift: bool) -> i32 {
        if shift { 3 } else { Self::Q_STEPS }
    }

    pub(super) fn new(shift: bool) -> Self {
        Self {
            shift,
            steps: 0,
            low: 0,
            high: Self::limit(shift),
        }
    }

    pub(super) fn update(&mut self, steps: i32) {
        let delta = steps.saturating_sub(self.steps);
        let limit = Self::limit(self.shift);
        self.low = self.low.saturating_add(delta).clamp(0, limit);
        self.high = self.high.saturating_add(delta).clamp(0, limit);
        self.steps = steps;
    }

    fn value(self, initial: Node) -> ParameterValue {
        let WheelMotion {
            shift,
            steps,
            low,
            high,
        } = self;
        if shift {
            ParameterValue::Choice(
                slope::advance(u32::from(initial.slope), steps).clamp(low as u32, high as u32),
            )
        } else {
            let axis = |n: i32| n as f32 / WheelMotion::Q_STEPS as f32;
            let q = group_move::relative_q(initial.q, axis(steps));
            ParameterValue::Float(q.clamp(q_from_y(axis(low)), q_from_y(axis(high))))
        }
    }
}

impl NodeScroll {
    pub(super) fn value(&self) -> ParameterValue {
        self.motion.value(self.initial)
    }
}

fn supports_slope(node: &Node) -> bool {
    matches!(node.kind, eq::NodeKind::LowCut | eq::NodeKind::HighCut)
}

pub(super) fn scroll_nodes(
    view: &EditorView,
    device: DeviceId,
    state: &EqState,
    cx: &App,
) -> (Vec<u32>, Vec<u32>) {
    let Some(panel) = view.device_panel.eq_panels.get(&device) else {
        return Default::default();
    };
    let editing = view.device_panel.controls.values().any(|control| matches!(control,
        ParameterControl::Float {entity,..} if entity.read(cx).is_editing() || entity.read(cx).is_interacting()));
    if editing || panel.creation.is_some() {
        return Default::default();
    }
    let all = state.nodes.iter().map(|node| node.id.value()).collect();
    let cuts = state
        .nodes
        .iter()
        .filter(|node| supports_slope(node))
        .map(|node| node.id.value())
        .collect();
    (all, cuts)
}

pub(super) fn scroll_event(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    generation: u64,
    event: hex_widgets::ResponseGraphScrollEvent,
) {
    if generation != view.project_generation || event.gesture_id == 0 {
        return;
    }
    if event.phase == hex_widgets::ResponseGraphScrollPhase::Begin
        && !current(view, device)
            .and_then(|s| EqState::from_editor(&s).ok())
            .is_some_and(|state| {
                let (all, cuts) = scroll_nodes(view, device, &state, cx);
                if event.shift { cuts } else { all }.contains(&event.node_id)
            })
    {
        return;
    }
    if !scroll_queue::intercept(view, device, event) {
        scroll_event_core(view, device, generation, event);
    }
    cx.notify();
}

pub(in crate::editor::device_panel) fn scroll_event_core(
    view: &mut EditorView,
    device: DeviceId,
    generation: u64,
    event: hex_widgets::ResponseGraphScrollEvent,
) {
    use hex_widgets::ResponseGraphScrollPhase as Phase;
    if generation != view.project_generation || event.gesture_id == 0 {
        return;
    }
    if event.phase == Phase::Begin {
        // Never wipe an active, non-terminal node scroll on a nested Begin.
        if let Some(active) = view
            .device_panel
            .eq_panels
            .get(&device)
            .and_then(|panel| panel.node_scroll)
            && live_gesture_matches(view, active.key)
        {
            return;
        }
        if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
            panel.node_scroll = None;
        }
        let Some(expected) = current(view, device) else {
            return;
        };
        let Ok(state) = EqState::from_editor(&expected) else {
            return;
        };
        let Ok(id) = NodeId::new(u64::from(event.node_id)) else {
            return;
        };
        let Ok(node) = state.node(id) else { return };
        if event.shift && !supports_slope(node) {
            return;
        }
        if !view
            .device_panel
            .eq_panels
            .get(&device)
            .is_some_and(|panel| panel.authored_state == expected)
            || view.worker_requests_pending != 0
            || !view.pending_requests.is_empty()
            || !view.device_panel.gesture_barriers.is_empty()
            || view.device_panel.gesture.snapshot().is_some()
        {
            view.device_panel.message = Some("wait for the current device edit, then retry".into());
            return;
        }
        let (field, value) = if event.shift {
            (
                NodeParameter::Slope,
                ParameterValue::Choice(u32::from(node.slope)),
            )
        } else {
            (NodeParameter::Q, ParameterValue::Float(node.q))
        };
        let Ok(parameter) = id.parameter(field) else {
            return;
        };
        if let Err(error) =
            view.begin_device_gesture(GestureTarget::DeviceParameter { device, parameter }, value)
        {
            view.device_panel.message = Some(error.into());
            return;
        }
        let Some(snapshot) = view.device_panel.gesture.snapshot() else {
            return;
        };
        let scroll = NodeScroll {
            key: snapshot.key,
            stream: event.gesture_id,
            parameter,
            initial: *node,
            motion: WheelMotion::new(event.shift),
        };
        if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
            panel.node_scroll = Some(scroll);
            panel.selected = Some(id);
        }
        return;
    }
    let Some(mut scroll) = view
        .device_panel
        .eq_panels
        .get(&device)
        .and_then(|panel| panel.node_scroll)
    else {
        return;
    };
    let owns_key = view.device_panel.gesture.snapshot().is_some_and(|snapshot| {
        snapshot.key == scroll.key
            && snapshot.key.generation == generation
            && matches!(snapshot.target, GestureTarget::DeviceParameter { device: d, parameter: p }
                if d == device && p == scroll.parameter)
    });
    if scroll.initial.id.value() != event.node_id
        || scroll.stream != event.gesture_id
        || scroll.motion.shift != event.shift
        || !owns_key
    {
        return;
    }
    if event.phase == Phase::Cancel {
        let _ = view.cancel_device_gesture();
        view.device_panel.pending_values.remove(&ParameterKey {
            device,
            parameter: scroll.parameter,
        });
        if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
            panel.node_scroll = None;
        }
        return;
    }
    if !current(view, device)
        .and_then(|state| EqState::from_editor(&state).ok())
        .is_some_and(|state| {
            state
                .node(scroll.initial.id)
                .is_ok_and(|node| !event.shift || supports_slope(node))
        })
    {
        return;
    }
    scroll.motion.update(event.steps);
    let value = scroll.value();
    let result = if event.phase == Phase::Commit {
        if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
            panel.node_scroll = None;
        }
        view.finish_device_gesture(value)
    } else {
        if let Some(panel) = view.device_panel.eq_panels.get_mut(&device) {
            panel.node_scroll = Some(scroll);
        }
        view.change_device_gesture(value)
    };
    if let Err(error) = result {
        view.device_panel.message = Some(error.into());
    } else {
        if event.phase == Phase::Commit {
            scroll_queue::retiring(view, device, scroll);
        }
        view.device_panel.pending_values.insert(
            ParameterKey {
                device,
                parameter: scroll.parameter,
            },
            value,
        );
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;
    #[test]
    fn q_wheel_reverses_immediately_at_both_limits() {
        let node = Node::new(NodeId::new(1).unwrap(), 1_000.0, 0.0, 0).unwrap();
        let mut motion = WheelMotion::new(false);
        for (steps, expected) in [
            (150, 18.0),
            (149, q_from_y(0.99)),
            (-150, 0.1),
            (-149, q_from_y(0.01)),
        ] {
            motion.update(steps);
            assert_eq!(motion.value(node), ParameterValue::Float(expected));
        }
    }

    #[test]
    fn grouped_node_limit_matches_the_host_snapshot_capacity() {
        assert_eq!(
            group_move::MAX_GROUP_NODES * 2,
            hex_lattice_contract::MAX_PARAMETER_SNAPSHOT_ENTRIES
        );
        let mut nodes: Vec<_> = (1..=32)
            .map(|raw| {
                (
                    Node::new(NodeId::new(raw).unwrap(), 1_000.0, 0.0, 0).unwrap(),
                    [0.5, 0.5],
                )
            })
            .collect();
        assert!(group_snapshot(&nodes, [0.0, 0.0], 48_000).is_ok());
        nodes.push((
            Node::new(NodeId::new(33).unwrap(), 1_000.0, 0.0, 0).unwrap(),
            [0.5, 0.5],
        ));
        assert_eq!(
            group_snapshot(&nodes, [0.0, 0.0], 48_000).unwrap_err(),
            "eq group move is limited to 32 nodes"
        );
    }
}
