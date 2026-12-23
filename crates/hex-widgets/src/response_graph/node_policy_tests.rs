//! Focused contract tests for opt-in `ResponseGraph` per-node interaction policies.
use super::*;
use gpui::{AppContext, Render, TestAppContext, VisualTestContext, size};
use std::{cell::RefCell, rc::Rc};

struct PolicyHost {
    graph: Entity<ResponseGraph>,
}

impl Render for PolicyHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mut slot = div().w(px(240.)).h(px(120.));
        div()
            .size_full()
            .child(gpui::AnyView::from(self.graph.clone()).cached(slot.style().clone()))
    }
}

fn node(id: u32, position: [f32; 2], selected: bool) -> ResponseGraphNode {
    ResponseGraphNode {
        id,
        position,
        enabled: true,
        selected,
        accent: None,
    }
}

fn model_with(nodes: Vec<ResponseGraphNode>) -> ResponseGraphModel {
    ResponseGraphModel {
        primary: vec![[0.0, 0.5], [1.0, 0.5]],
        secondary: vec![[0.0, 0.5], [1.0, 0.5]],
        analyzer: None,
        input_analyzer: None,
        analyzer_peak: None,
        nodes,
    }
}

fn point_for(bounds: Bounds<Pixels>, norm: [f32; 2]) -> Point<Pixels> {
    point(
        bounds.left() + bounds.size.width * norm[0],
        bounds.top() + bounds.size.height * (1.0 - norm[1]),
    )
}

fn mount_graph(
    cx: &mut TestAppContext,
    nodes: Vec<ResponseGraphNode>,
    policies: Vec<ResponseGraphNodePolicy>,
) -> (
    gpui::AnyWindowHandle,
    Entity<ResponseGraph>,
    Rc<RefCell<Vec<ResponseGraphEvent>>>,
) {
    let handle = cx.add_window(|_, cx| PolicyHost {
        graph: cx.new(|cx| {
            let mut graph = ResponseGraph::new(cx, "policy-graph", crate::tests::STYLE);
            graph.set_editable(true, cx);
            graph.set_backspace_removal(true);
            graph
                .set_model_with_node_policies(model_with(nodes), policies, crate::tests::STYLE, cx)
                .expect("initial policy model valid");
            graph
        }),
    });
    let graph = handle.read_with(cx, |host, _| host.graph.clone()).unwrap();
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    let _sub = cx.update(|cx| {
        cx.subscribe(&graph, move |_, event: &ResponseGraphEvent, _| {
            sink.borrow_mut().push(*event);
        })
    });
    std::mem::forget(_sub);
    (*handle, graph, events)
}

#[gpui::test]
fn set_model_with_node_policies_rejects_invalid_atomically(cx: &mut TestAppContext) {
    let initial_nodes = vec![node(1, [0.25, 0.5], true), node(2, [0.75, 0.5], false)];
    let initial_policies = vec![
        ResponseGraphNodePolicy {
            node_id: 1,
            selectable: true,
            editable: true,
            x: ResponseGraphAxisConstraint::locked(),
            y: ResponseGraphAxisConstraint::full(),
        },
        ResponseGraphNodePolicy::full(2),
    ];
    let (_, graph, _) = mount_graph(cx, initial_nodes.clone(), initial_policies.clone());

    let bad_cases: Vec<(Vec<ResponseGraphNode>, Vec<ResponseGraphNodePolicy>)> = vec![
        // Missing policy for node 2
        (initial_nodes.clone(), vec![initial_policies[0]]),
        // Duplicate node_id in policies
        (
            initial_nodes.clone(),
            vec![
                ResponseGraphNodePolicy::full(1),
                ResponseGraphNodePolicy::full(1),
            ],
        ),
        // Unknown node_id in policies
        (
            initial_nodes.clone(),
            vec![
                ResponseGraphNodePolicy::full(1),
                ResponseGraphNodePolicy::full(99),
            ],
        ),
        // Inverted range bounds
        (
            vec![node(1, [0.5, 0.5], true)],
            vec![ResponseGraphNodePolicy {
                node_id: 1,
                selectable: true,
                editable: true,
                x: ResponseGraphAxisConstraint::range(0.6, 0.4),
                y: ResponseGraphAxisConstraint::full(),
            }],
        ),
        // NaN / out-of-range axis bounds
        (
            vec![node(1, [0.5, 0.5], true)],
            vec![ResponseGraphNodePolicy {
                node_id: 1,
                selectable: true,
                editable: true,
                x: ResponseGraphAxisConstraint::range(f32::NAN, 1.0),
                y: ResponseGraphAxisConstraint::full(),
            }],
        ),
        (
            vec![node(1, [0.5, 0.5], true)],
            vec![ResponseGraphNodePolicy {
                node_id: 1,
                selectable: true,
                editable: true,
                x: ResponseGraphAxisConstraint::full(),
                y: ResponseGraphAxisConstraint::range(-0.1, 1.0),
            }],
        ),
        // Editable without selectable
        (
            vec![node(1, [0.5, 0.5], true)],
            vec![ResponseGraphNodePolicy {
                node_id: 1,
                selectable: false,
                editable: true,
                x: ResponseGraphAxisConstraint::full(),
                y: ResponseGraphAxisConstraint::full(),
            }],
        ),
    ];

    for (nodes, policies) in bad_cases {
        let result = graph.update(cx, |graph, cx| {
            graph.set_model_with_node_policies(model_with(nodes), policies, crate::tests::STYLE, cx)
        });
        assert!(result.is_err());
    }

    graph.read_with(cx, |graph, _| {
        assert_eq!(graph.model.nodes, initial_nodes);
        assert_eq!(graph.node_policy(1), Some(initial_policies[0]));
        assert_eq!(graph.node_policy(2), Some(initial_policies[1]));
    });

    // Ordinary set_model clears installed policies and keeps legacy behavior.
    graph
        .update(cx, |graph, cx| {
            graph.set_model(model_with(initial_nodes.clone()), crate::tests::STYLE, cx)
        })
        .unwrap();
    graph.read_with(cx, |graph, _| {
        assert_eq!(graph.node_policy(1), None);
        assert_eq!(graph.node_policy(2), None);
    });
}

#[gpui::test]
fn axis_constraints_clamp_drag_and_arrow_nudge_while_preserving_relative_command_y(
    cx: &mut TestAppContext,
) {
    let nodes = vec![node(1, [0.2, 0.5], true), node(2, [0.6, 0.5], false)];
    let policies = vec![
        ResponseGraphNodePolicy {
            node_id: 1,
            selectable: true,
            editable: true,
            x: ResponseGraphAxisConstraint::locked(),
            y: ResponseGraphAxisConstraint::range(0.25, 0.75),
        },
        ResponseGraphNodePolicy {
            node_id: 2,
            selectable: true,
            editable: true,
            x: ResponseGraphAxisConstraint::range(0.4, 0.8),
            y: ResponseGraphAxisConstraint::locked(),
        },
    ];
    let (handle, graph, events) = mount_graph(cx, nodes, policies);
    graph
        .update(cx, |graph, cx| {
            graph.set_relative_command_y_nodes(vec![2], cx)
        })
        .unwrap();

    let mut v = VisualTestContext::from_window(handle, cx);
    v.simulate_resize(size(px(300.), px(160.)));
    v.run_until_parked();
    let plot = graph.read_with(cx, |g, _| g.plot_bounds().unwrap());

    // Drag node 1 far right and far up -> X stays locked at 0.2, Y clamps to 0.75.
    let start = point_for(plot, [0.2, 0.5]);
    let target = point_for(plot, [0.95, 0.98]);
    v.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    v.simulate_mouse_move(target, Some(MouseButton::Left), Modifiers::default());
    v.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    v.run_until_parked();

    let commit = events
        .borrow()
        .iter()
        .copied()
        .find(|e| e.node_id == 1 && e.phase == ResponseGraphPhase::Commit)
        .expect("commit for node 1");
    assert!((commit.position[0] - 0.2).abs() < 1e-4);
    assert!((commit.position[1] - 0.75).abs() < 1e-4);

    // Arrow nudge on locked X emits nothing; arrow nudge on Y emits clamped update.
    events.borrow_mut().clear();
    v.simulate_keystrokes("right");
    v.run_until_parked();
    assert!(
        events.borrow().is_empty(),
        "locked axis arrow nudge is a no-op"
    );

    v.simulate_keystrokes("up");
    v.run_until_parked();
    let nudge_commit = events
        .borrow()
        .iter()
        .copied()
        .find(|e| e.node_id == 1 && e.phase == ResponseGraphPhase::Commit)
        .expect("y arrow nudge commit");
    assert!((nudge_commit.position[0] - 0.2).abs() < 1e-4);
    assert!((nudge_commit.position[1] - 0.51).abs() < 1e-4);

    // Option-drag on node 2 no longer unlocks relative Y and stays locked to 0.5.
    events.borrow_mut().clear();
    let start2 = point_for(plot, [0.6, 0.5]);
    let target2 = point(plot.left() + plot.size.width * 0.99, plot.top() - px(40.));
    v.simulate_mouse_down(start2, MouseButton::Left, Modifiers::alt());
    v.simulate_mouse_move(target2, Some(MouseButton::Left), Modifiers::alt());
    v.simulate_mouse_up(target2, MouseButton::Left, Modifiers::alt());
    v.run_until_parked();

    let alt_commit2 = events
        .borrow()
        .iter()
        .copied()
        .find(|e| e.node_id == 2 && e.phase == ResponseGraphPhase::Commit)
        .expect("option-drag commit for node 2");
    assert!((alt_commit2.position[0] - 0.8).abs() < 1e-4);
    assert!((alt_commit2.position[1] - 0.5).abs() < 1e-4);

    // Command-drag on node 2 preserves unclamped relative_command_y even though Y is Locked,
    // while still clamping X to 0.4..=0.8.
    events.borrow_mut().clear();
    v.simulate_mouse_down(start2, MouseButton::Left, Modifiers::secondary_key());
    v.simulate_mouse_move(target2, Some(MouseButton::Left), Modifiers::secondary_key());
    v.simulate_mouse_up(target2, MouseButton::Left, Modifiers::secondary_key());
    v.run_until_parked();

    let commit2 = events
        .borrow()
        .iter()
        .copied()
        .find(|e| e.node_id == 2 && e.phase == ResponseGraphPhase::Commit)
        .expect("command-drag commit for node 2");
    assert!((commit2.position[0] - 0.8).abs() < 1e-4);
    assert!(
        commit2.position[1] > 1.0,
        "relative Command-Y must remain unclamped for EQ Q gestures"
    );
}

#[gpui::test]
fn selectable_only_and_non_selectable_policies_gate_selection_edits_marquee_and_tab(
    cx: &mut TestAppContext,
) {
    let nodes = vec![
        node(1, [0.2, 0.5], false),
        node(2, [0.5, 0.5], false),
        node(3, [0.8, 0.5], false),
    ];
    let policies = vec![
        ResponseGraphNodePolicy {
            node_id: 1,
            selectable: false,
            editable: false,
            x: ResponseGraphAxisConstraint::locked(),
            y: ResponseGraphAxisConstraint::locked(),
        },
        ResponseGraphNodePolicy::selectable_only(2),
        ResponseGraphNodePolicy::full(3),
    ];
    let (handle, graph, events) = mount_graph(cx, nodes, policies);
    let marquee_events = Rc::new(RefCell::new(Vec::new()));
    let msink = marquee_events.clone();
    let _msub = cx.update(|cx| {
        graph.update(cx, |g, cx| g.set_blank_marquee_enabled(true, cx));
        cx.subscribe(&graph, move |_, event: &ResponseGraphMarqueeEvent, _| {
            msink.borrow_mut().push(event.clone());
        })
    });
    std::mem::forget(_msub);

    let mut v = VisualTestContext::from_window(handle, cx);
    v.simulate_resize(size(px(300.), px(160.)));
    v.run_until_parked();
    let plot = graph.read_with(cx, |g, _| g.plot_bounds().unwrap());

    // Pressing non-selectable node 1 emits nothing.
    let p1 = point_for(plot, [0.2, 0.5]);
    v.simulate_mouse_down(p1, MouseButton::Left, Modifiers::default());
    v.simulate_mouse_up(p1, MouseButton::Left, Modifiers::default());
    v.run_until_parked();
    assert!(events.borrow().is_empty());

    // Pressing and dragging selectable-only node 2 emits Select, Press, Release
    // (preserving audition semantics) without Begin, Change, or Commit.
    let p2 = point_for(plot, [0.5, 0.5]);
    let p2_moved = point_for(plot, [0.65, 0.8]);
    v.simulate_mouse_down(p2, MouseButton::Left, Modifiers::default());
    v.simulate_mouse_move(p2_moved, Some(MouseButton::Left), Modifiers::default());
    v.simulate_mouse_up(p2_moved, MouseButton::Left, Modifiers::default());
    v.run_until_parked();
    let phases: Vec<_> = events
        .borrow()
        .iter()
        .map(|e| (e.node_id, e.phase))
        .collect();
    assert_eq!(
        phases,
        vec![
            (2, ResponseGraphPhase::Select),
            (2, ResponseGraphPhase::Press),
            (2, ResponseGraphPhase::Release),
        ]
    );

    // Mark node 2 selected in model: Backspace and arrow keys must not edit/remove it,
    // and Tab skips non-selectable node 1.
    graph.update(cx, |g, cx| {
        g.set_model_with_node_policies(
            model_with(vec![
                node(1, [0.2, 0.5], false),
                node(2, [0.5, 0.5], true),
                node(3, [0.8, 0.5], false),
            ]),
            vec![
                ResponseGraphNodePolicy {
                    node_id: 1,
                    selectable: false,
                    editable: false,
                    x: ResponseGraphAxisConstraint::locked(),
                    y: ResponseGraphAxisConstraint::locked(),
                },
                ResponseGraphNodePolicy::selectable_only(2),
                ResponseGraphNodePolicy::full(3),
            ],
            crate::tests::STYLE,
            cx,
        )
        .unwrap();
    });
    events.borrow_mut().clear();
    v.simulate_keystrokes("backspace");
    v.simulate_keystrokes("up");
    v.run_until_parked();
    assert!(events.borrow().is_empty());

    v.simulate_keystrokes("tab");
    v.run_until_parked();
    assert_eq!(
        events
            .borrow()
            .iter()
            .map(|e| (e.node_id, e.phase))
            .collect::<Vec<_>>(),
        vec![(3, ResponseGraphPhase::Select)]
    );

    // Blank marquee across entire plot only selects selectable nodes 2 and 3 (never 1).
    let start = point(plot.left() + px(2.), plot.top() + px(2.));
    let end = point(plot.right() - px(2.), plot.bottom() - px(2.));
    v.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    v.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    v.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    v.run_until_parked();
    let commit = marquee_events
        .borrow()
        .iter()
        .find(|e| e.phase == ResponseGraphMarqueePhase::Commit)
        .cloned()
        .expect("marquee commit");
    assert_eq!(commit.selected, vec![2, 3]);
}

#[gpui::test]
fn value_refresh_keeps_drag_alive_while_revocation_retires_once(cx: &mut TestAppContext) {
    let nodes = vec![node(1, [0.4, 0.5], true)];
    let policies = vec![ResponseGraphNodePolicy {
        node_id: 1,
        selectable: true,
        editable: true,
        x: ResponseGraphAxisConstraint::range(0.1, 0.9),
        y: ResponseGraphAxisConstraint::full(),
    }];
    let (handle, graph, events) = mount_graph(cx, nodes, policies);
    let mut v = VisualTestContext::from_window(handle, cx);
    v.simulate_resize(size(px(300.), px(160.)));
    v.run_until_parked();
    let plot = graph.read_with(cx, |g, _| g.plot_bounds().unwrap());

    let start = point_for(plot, [0.4, 0.5]);
    let mid = point_for(plot, [0.6, 0.6]);
    v.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    v.simulate_mouse_move(mid, Some(MouseButton::Left), Modifiers::default());
    v.run_until_parked();
    assert!(graph.read_with(cx, |g, _| g.is_dragging()));

    // Routine value refresh (model updated while policy still permits editing) must NOT
    // restart or cancel the active drag.
    graph.update(cx, |g, cx| {
        g.set_model_with_node_policies(
            model_with(vec![node(1, [0.6, 0.6], true)]),
            vec![ResponseGraphNodePolicy {
                node_id: 1,
                selectable: true,
                editable: true,
                x: ResponseGraphAxisConstraint::range(0.1, 0.9),
                y: ResponseGraphAxisConstraint::full(),
            }],
            crate::tests::STYLE,
            cx,
        )
        .unwrap();
    });
    assert!(graph.read_with(cx, |g, _| g.is_dragging()));
    assert!(
        !events
            .borrow()
            .iter()
            .any(|e| e.phase == ResponseGraphPhase::Cancel)
    );

    // Revoking editability mid-drag emits Cancel exactly once and ignores late move/up.
    graph.update(cx, |g, cx| {
        g.set_model_with_node_policies(
            model_with(vec![node(1, [0.6, 0.6], true)]),
            vec![ResponseGraphNodePolicy::selectable_only(1)],
            crate::tests::STYLE,
            cx,
        )
        .unwrap();
    });
    assert!(!graph.read_with(cx, |g, _| g.is_dragging()));
    let after_cancel_len = events.borrow().len();
    assert_eq!(
        events
            .borrow()
            .iter()
            .filter(|e| e.phase == ResponseGraphPhase::Cancel)
            .count(),
        1
    );

    let late = point_for(plot, [0.8, 0.8]);
    v.simulate_mouse_move(late, Some(MouseButton::Left), Modifiers::default());
    v.simulate_mouse_up(late, MouseButton::Left, Modifiers::default());
    v.run_until_parked();
    assert_eq!(
        events.borrow().len(),
        after_cancel_len,
        "late pointer moves and release after policy revocation must emit nothing"
    );

    // Revoking selectability during an active Press (before drag) emits Release once.
    events.borrow_mut().clear();
    let press_pt = point_for(plot, [0.6, 0.6]);
    v.simulate_mouse_down(press_pt, MouseButton::Left, Modifiers::default());
    v.run_until_parked();
    assert_eq!(
        events.borrow().iter().map(|e| e.phase).collect::<Vec<_>>(),
        vec![ResponseGraphPhase::Select, ResponseGraphPhase::Press]
    );
    graph.update(cx, |g, cx| {
        g.set_model_with_node_policies(
            model_with(vec![node(1, [0.6, 0.6], false)]),
            vec![ResponseGraphNodePolicy {
                node_id: 1,
                selectable: false,
                editable: false,
                x: ResponseGraphAxisConstraint::locked(),
                y: ResponseGraphAxisConstraint::locked(),
            }],
            crate::tests::STYLE,
            cx,
        )
        .unwrap();
    });
    assert_eq!(
        events
            .borrow()
            .iter()
            .filter(|e| e.phase == ResponseGraphPhase::Release)
            .count(),
        1
    );
    v.simulate_mouse_up(press_pt, MouseButton::Left, Modifiers::default());
    v.run_until_parked();
    assert_eq!(
        events
            .borrow()
            .iter()
            .filter(|e| e.phase == ResponseGraphPhase::Release)
            .count(),
        1
    );
}

#[gpui::test]
fn scroll_wheel_respects_node_policy_and_set_model_reconciles_active_gestures(
    cx: &mut TestAppContext,
) {
    let nodes = vec![node(1, [0.3, 0.5], false), node(2, [0.7, 0.5], false)];
    let policies = vec![
        ResponseGraphNodePolicy::selectable_only(1),
        ResponseGraphNodePolicy::full(2),
    ];
    let (handle, graph, events) = mount_graph(cx, nodes, policies);
    let scroll_events = Rc::new(RefCell::new(Vec::new()));
    let ssink = scroll_events.clone();
    let _ssub = cx.update(|cx| {
        graph.update(cx, |g, cx| {
            g.set_scroll_nodes(vec![1, 2], vec![], cx).unwrap();
        });
        cx.subscribe(&graph, move |_, event: &ResponseGraphScrollEvent, _| {
            ssink.borrow_mut().push(*event);
        })
    });
    std::mem::forget(_ssub);

    let mut v = VisualTestContext::from_window(handle, cx);
    v.simulate_resize(size(px(300.), px(160.)));
    v.run_until_parked();
    let plot = graph.read_with(cx, |g, _| g.plot_bounds().unwrap());

    use gpui::{ScrollDelta, ScrollWheelEvent, TouchPhase};
    // 1. Wheel scrolling over selectable-only (non-editable) node 1 must emit nothing.
    let p1 = point_for(plot, [0.3, 0.5]);
    v.simulate_event(ScrollWheelEvent {
        position: p1,
        delta: ScrollDelta::Lines(point(0.0, 2.0)),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        ..Default::default()
    });
    v.run_until_parked();
    assert!(
        scroll_events.borrow().is_empty(),
        "wheel scroll over non-editable node must be ignored"
    );

    // 2. Wheel scrolling over editable node 2 begins a scroll gesture; revoking editability
    //    via set_model_with_node_policies cancels that active scroll gesture once.
    let p2 = point_for(plot, [0.7, 0.5]);
    v.simulate_event(ScrollWheelEvent {
        position: p2,
        delta: ScrollDelta::Lines(point(0.0, 2.0)),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        ..Default::default()
    });
    v.run_until_parked();
    assert!(
        scroll_events
            .borrow()
            .iter()
            .any(|e| e.node_id == 2 && e.phase == ResponseGraphScrollPhase::Begin),
        "editable scroll node must begin a scroll gesture"
    );

    graph.update(cx, |g, cx| {
        g.set_model_with_node_policies(
            model_with(vec![node(1, [0.3, 0.5], false), node(2, [0.7, 0.5], false)]),
            vec![
                ResponseGraphNodePolicy::selectable_only(1),
                ResponseGraphNodePolicy::selectable_only(2),
            ],
            crate::tests::STYLE,
            cx,
        )
        .unwrap();
    });
    assert!(
        scroll_events
            .borrow()
            .iter()
            .any(|e| e.node_id == 2 && e.phase == ResponseGraphScrollPhase::Cancel),
        "revoking node editability must cancel active scroll gesture"
    );

    // 3. Switching to unconstrained set_model clears stale press.policy so dragging works,
    //    and removing a dragged node via set_model cancels the active drag cleanly.
    events.borrow_mut().clear();
    v.simulate_mouse_down(p1, MouseButton::Left, Modifiers::default());
    v.run_until_parked();
    // Node 1 was selectable_only during mouse_down; set_model drops policies so node 1
    // becomes freely draggable without carrying stale selectable_only policy.
    graph.update(cx, |g, cx| {
        g.set_model(
            model_with(vec![node(1, [0.3, 0.5], true)]),
            crate::tests::STYLE,
            cx,
        )
        .unwrap();
    });
    let moved = point_for(plot, [0.45, 0.65]);
    v.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
    v.run_until_parked();
    assert!(
        events
            .borrow()
            .iter()
            .any(|e| e.node_id == 1 && e.phase == ResponseGraphPhase::Begin),
        "set_model must clear stale press.policy so node becomes editable"
    );

    // Removing the actively dragged node in set_model cancels the drag immediately.
    graph.update(cx, |g, cx| {
        g.set_model(model_with(vec![]), crate::tests::STYLE, cx)
            .unwrap();
    });
    assert!(!graph.read_with(cx, |g, _| g.is_dragging()));
    assert!(
        events
            .borrow()
            .iter()
            .any(|e| e.node_id == 1 && e.phase == ResponseGraphPhase::Cancel),
        "removing a dragged node in set_model must cancel the active drag"
    );
}

#[gpui::test]
fn mid_drag_policy_update_refreshes_active_drag_constraints(cx: &mut TestAppContext) {
    let nodes = vec![node(1, [0.5, 0.5], true)];
    let initial_policy = vec![ResponseGraphNodePolicy {
        node_id: 1,
        selectable: true,
        editable: true,
        x: ResponseGraphAxisConstraint::full(),
        y: ResponseGraphAxisConstraint::full(),
    }];
    let (handle, graph, events) = mount_graph(cx, nodes, initial_policy);
    let mut v = VisualTestContext::from_window(handle, cx);
    v.simulate_resize(size(px(300.), px(160.)));
    v.run_until_parked();
    let plot = graph.read_with(cx, |g, _| g.plot_bounds().unwrap());

    let start = point_for(plot, [0.5, 0.5]);
    let mid = point_for(plot, [0.6, 0.6]);
    v.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    v.simulate_mouse_move(mid, Some(MouseButton::Left), Modifiers::default());
    v.run_until_parked();
    assert!(graph.read_with(cx, |g, _| g.is_dragging()));

    // Tighten policy mid-drag: lock Y axis and clamp X to [0.2, 0.7].
    graph.update(cx, |g, cx| {
        g.set_model_with_node_policies(
            model_with(vec![node(1, [0.6, 0.6], true)]),
            vec![ResponseGraphNodePolicy {
                node_id: 1,
                selectable: true,
                editable: true,
                x: ResponseGraphAxisConstraint::range(0.2, 0.7),
                y: ResponseGraphAxisConstraint::locked(),
            }],
            crate::tests::STYLE,
            cx,
        )
        .unwrap();
    });
    events.borrow_mut().clear();

    // Drag past X=0.95 and Y=0.95 -> must obey updated policy (X <= 0.7, Y locked at origin 0.5).
    let far = point_for(plot, [0.95, 0.95]);
    v.simulate_mouse_move(far, Some(MouseButton::Left), Modifiers::default());
    v.run_until_parked();
    let last_change = events
        .borrow()
        .iter()
        .rev()
        .find(|e| e.phase == ResponseGraphPhase::Change)
        .copied()
        .expect("change event after policy update");
    assert!(
        last_change.position[0] <= 0.7 + 1e-3,
        "updated X upper bound must apply mid-drag, got {:?}",
        last_change.position
    );
    assert!(
        (last_change.position[1] - 0.5).abs() < 1e-3,
        "updated Y lock must apply mid-drag, got {:?}",
        last_change.position
    );
    v.simulate_mouse_up(far, MouseButton::Left, Modifiers::default());
}
