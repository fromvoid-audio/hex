use super::*;
use gpui::{AppContext, Render, TestAppContext, VisualTestContext, size};
use std::{cell::RefCell, rc::Rc};

#[derive(Debug, PartialEq)]
enum Seen {
    Node(ResponseGraphPhase, u32, [f32; 2]),
    Marquee(ResponseGraphMarqueePhase, Vec<u32>),
}

struct Host {
    graph: Entity<ResponseGraph>,
    other: FocusHandle,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .size_full()
            .child(
                div()
                    .w(px(240.0))
                    .h(px(120.0))
                    .flex_shrink_0()
                    .child(self.graph.clone()),
            )
            .child(
                div()
                    .id("curve-other")
                    .debug_selector(|| "curve-other".into())
                    .w(px(100.0))
                    .h(px(120.0))
                    .track_focus(&self.other)
                    .on_mouse_down(MouseButton::Left, {
                        let other = self.other.clone();
                        move |_, window, _| other.focus(window)
                    }),
            )
    }
}

struct Fixture {
    graph: Entity<ResponseGraph>,
    visual: VisualTestContext,
    seen: Rc<RefCell<Vec<Seen>>>,
    _subscriptions: [Subscription; 2],
}

fn fixture(
    cx: &mut TestAppContext,
    curve_creation: bool,
    nodes: Vec<ResponseGraphNode>,
) -> Fixture {
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let graph = cx
        .update_window(handle, |_, window, cx| {
            let graph = cx.new(|cx| {
                let mut graph = ResponseGraph::new(cx, "curve-graph", crate::tests::STYLE);
                graph.set_circular_nodes(true, cx);
                graph.set_editable(true, cx);
                graph.set_creation_enabled(true);
                graph.set_creation_drag_enabled(true);
                graph.set_blank_marquee_enabled(true, cx);
                graph.set_curve_creation_enabled(curve_creation, cx);
                graph
                    .set_model(
                        ResponseGraphModel {
                            primary: vec![[0.0, 0.5], [1.0, 0.5]],
                            secondary: vec![[0.0, 0.5], [1.0, 0.5]],
                            analyzer: None,
                            input_analyzer: None,
                            analyzer_peak: None,
                            nodes,
                        },
                        crate::tests::STYLE,
                        cx,
                    )
                    .unwrap();
                graph
            });
            window.replace_root(cx, |_, cx| Host {
                graph: graph.clone(),
                other: cx.focus_handle(),
            });
            window.activate_window();
            graph
        })
        .unwrap();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let node_seen = seen.clone();
    let marquee_seen = seen.clone();
    let subscriptions = cx.update(|cx| {
        [
            cx.subscribe(&graph, move |_, event: &ResponseGraphEvent, _| {
                node_seen
                    .borrow_mut()
                    .push(Seen::Node(event.phase, event.node_id, event.position));
            }),
            cx.subscribe(&graph, move |_, event: &ResponseGraphMarqueeEvent, _| {
                marquee_seen
                    .borrow_mut()
                    .push(Seen::Marquee(event.phase, event.selected.clone()));
            }),
        ]
    });
    let visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(360.0), px(180.0)));
    visual.run_until_parked();
    Fixture {
        graph,
        visual,
        seen,
        _subscriptions: subscriptions,
    }
}

fn at(f: &Fixture, [x, y]: [f32; 2]) -> Point<Pixels> {
    let plot = f
        .graph
        .read_with(&f.visual, |graph, _| graph.plot_bounds().unwrap());
    point(
        plot.left() + plot.size.width * x,
        plot.top() + plot.size.height * (1.0 - y),
    )
}

fn hover(f: &mut Fixture, pos: Point<Pixels>, modifiers: Modifiers) {
    f.visual.simulate_mouse_move(pos, None, modifiers);
    f.visual.run_until_parked();
}

#[test]
fn closest_point_on_curve_snaps_flat_sloped_steep_and_rejects_out_of_range() {
    let plot = Bounds::new(point(px(10.0), px(20.0)), size(px(200.0), px(100.0)));
    let flat = [[0.0, 0.5], [1.0, 0.5]];
    // 4 px above flat 0 dB line -> snaps vertically onto the curve.
    let near = closest_point_on_curve(&flat, plot, point(px(110.0), px(66.0)), CURVE_HIT_RADIUS)
        .expect("within hit radius");
    assert!((near[0] - 0.5).abs() < 1e-4);
    assert!((near[1] - 0.5).abs() < 1e-4);

    // 12 px above flat line -> outside hit radius.
    assert!(
        closest_point_on_curve(&flat, plot, point(px(110.0), px(58.0)), CURVE_HIT_RADIUS).is_none()
    );

    // Steep vertical drop (e.g., high-Q notch or steep cut): 4 px beside the stroke still hits.
    let steep = [[0.0, 0.5], [0.5, 0.5], [0.5, 0.0], [1.0, 0.5]];
    let beside = closest_point_on_curve(&steep, plot, point(px(114.0), px(95.0)), CURVE_HIT_RADIUS)
        .expect("steep segment hit");
    assert!((beside[0] - 0.5).abs() < 1e-4);
    assert!((beside[1] - 0.25).abs() < 1e-4);

    // Degenerate zero-length segment and invalid inputs do not divide by zero or panic.
    let degenerate = [[0.5, 0.5], [0.5, 0.5]];
    assert!(
        closest_point_on_curve(
            &degenerate,
            plot,
            point(px(110.0), px(70.0)),
            CURVE_HIT_RADIUS
        )
        .is_some()
    );
    assert!(closest_point_on_curve(&[[0.5, 0.5]], plot, point(px(110.0), px(70.0)), 8.0).is_none());
    assert!(
        closest_point_on_curve(
            &flat,
            Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(100.0))),
            point(px(0.0), px(50.0)),
            8.0
        )
        .is_none()
    );
    assert!(closest_point_on_curve(&flat, plot, point(px(f32::NAN), px(70.0)), 8.0).is_none());
}

#[test]
fn curve_preview_quad_distinguishes_hover_and_grabbed_states() {
    let style = crate::tests::STYLE;
    let center = point(px(40.0), px(50.0));
    let hovered = curve_preview_quad(center, false, style);
    let grabbed = curve_preview_quad(center, true, style);
    assert_eq!(hovered.bounds.size, size(px(6.0), px(6.0)));
    assert_eq!(hovered.corner_radii.top_left, px(3.0));
    assert_eq!(hovered.border_color, rgb(style.accent).into());
    assert_eq!(
        hovered.background,
        gpui::solid_background(gpui::Hsla::from(rgb(style.accent)).opacity(0.45))
    );
    assert_eq!(
        grabbed.background,
        gpui::solid_background(gpui::Hsla::from(rgb(style.accent)))
    );
}

#[gpui::test]
fn hovering_curve_shows_preview_and_plain_grab_creates_without_command(cx: &mut TestAppContext) {
    let mut f = fixture(cx, true, Vec::new());
    let plain = Modifiers::default();

    // Hovering away from the curve hides the preview and plain drag starts a marquee.
    let away = at(&f, [0.3, 0.85]);
    hover(&mut f, away, plain);
    assert_eq!(
        f.graph
            .read_with(&f.visual, |g, _| g.curve_preview_position()),
        None
    );
    assert!(f.visual.debug_bounds("curve-graph-curve-preview").is_none());
    let away_end = at(&f, [0.6, 0.65]);
    f.visual.simulate_mouse_down(away, MouseButton::Left, plain);
    f.visual
        .simulate_mouse_move(away_end, Some(MouseButton::Left), plain);
    f.visual
        .simulate_mouse_up(away_end, MouseButton::Left, plain);
    f.visual.run_until_parked();
    assert!(
        f.seen
            .borrow()
            .iter()
            .all(|seen| matches!(seen, Seen::Marquee(..))),
        "dragging blank space off the curve keeps marquee selection"
    );
    f.seen.take();

    // Hovering near the curve shows the preview snapped right onto the curve.
    let near_curve = at(&f, [0.4, 0.53]);
    hover(&mut f, near_curve, plain);
    let preview = f
        .graph
        .read_with(&f.visual, |g, _| g.curve_preview_position())
        .expect("curve preview is active");
    assert!((preview[0] - 0.4).abs() < 1e-3);
    assert!((preview[1] - 0.5).abs() < 1e-3);
    let bounds = f
        .visual
        .debug_bounds("curve-graph-curve-preview")
        .expect("curve preview element is mounted");
    let expected_center = at(&f, preview);
    assert!((f32::from(bounds.center().x - expected_center.x)).abs() < 0.5);
    assert!((f32::from(bounds.center().y - expected_center.y)).abs() < 0.5);

    // Pressing holds the preview without emitting Create until drag threshold is crossed.
    f.visual
        .simulate_mouse_down(near_curve, MouseButton::Left, plain);
    f.visual.run_until_parked();
    assert!(
        f.seen.borrow().is_empty(),
        "plain press on curve preview must wait for drag threshold"
    );
    assert_eq!(
        f.graph
            .read_with(&f.visual, |g, _| g.curve_preview_position()),
        Some(preview)
    );

    // Dragging past threshold emits Create -> Begin -> Change, then Commit -> Release on up.
    let dragged = at(&f, [0.4, 0.8]);
    f.visual
        .simulate_mouse_move(dragged, Some(MouseButton::Left), plain);
    f.visual.run_until_parked();
    assert_eq!(
        f.graph
            .read_with(&f.visual, |g, _| g.curve_preview_position()),
        None
    );
    f.visual
        .simulate_mouse_up(dragged, MouseButton::Left, plain);
    f.visual.run_until_parked();
    let seen = f.seen.take();
    let phases: Vec<(ResponseGraphPhase, u32)> = seen
        .iter()
        .filter_map(|item| match item {
            Seen::Node(phase, id, _) => Some((*phase, *id)),
            Seen::Marquee(..) => None,
        })
        .collect();
    assert_eq!(
        phases,
        vec![
            (
                ResponseGraphPhase::Create(ResponseGraphCreationTrigger::Grab),
                0,
            ),
            (ResponseGraphPhase::Begin, 0),
            (ResponseGraphPhase::Change, 0),
            (ResponseGraphPhase::Commit, 0),
            (ResponseGraphPhase::Release, 0),
        ]
    );
    assert!(
        seen.iter().all(|item| !matches!(item, Seen::Marquee(..))),
        "curve grab never emits marquee events"
    );
    let Seen::Node(ResponseGraphPhase::Create(ResponseGraphCreationTrigger::Grab), 0, created_at) =
        seen[0]
    else {
        panic!("expected Create first");
    };
    assert!((created_at[0] - 0.4).abs() < 1e-3);
    assert!((created_at[1] - 0.5).abs() < 1e-3);
}

#[gpui::test]
fn curve_grab_requires_active_preview_and_respects_nodes_modifiers_and_stationary_clicks(
    cx: &mut TestAppContext,
) {
    let mut f = fixture(
        cx,
        true,
        vec![ResponseGraphNode {
            id: 5,
            position: [0.5, 0.5],
            enabled: true,
            selected: true,
            accent: None,
        }],
    );
    let plain = Modifiers::default();

    // 1. Pressing and dragging on the curve WITHOUT hovering first must NOT create.
    let on_curve = at(&f, [0.25, 0.5]);
    let drag_end = at(&f, [0.35, 0.75]);
    f.visual
        .simulate_mouse_down(on_curve, MouseButton::Left, plain);
    f.visual
        .simulate_mouse_move(drag_end, Some(MouseButton::Left), plain);
    f.visual
        .simulate_mouse_up(drag_end, MouseButton::Left, plain);
    f.visual.run_until_parked();
    assert!(
        f.seen
            .borrow()
            .iter()
            .all(|item| matches!(item, Seen::Marquee(..))),
        "curve grab must require an active hovered preview"
    );
    f.seen.take();

    // 2. Stationary click on the hovered curve clears selection without creating,
    // and keeps the preview visible under the stationary pointer.
    hover(&mut f, on_curve, plain);
    assert!(
        f.graph
            .read_with(&f.visual, |g, _| g.curve_preview_position().is_some())
    );
    f.visual.simulate_click(on_curve, plain);
    f.visual.run_until_parked();
    assert_eq!(
        f.seen.take(),
        vec![Seen::Marquee(ResponseGraphMarqueePhase::Commit, vec![])]
    );
    assert!(
        f.graph
            .read_with(&f.visual, |g, _| g.curve_preview_position().is_some()),
        "stationary release on the curve keeps preview visible"
    );

    // 3. Double-click on the hovered curve creates once on the second press.
    f.visual.simulate_click(on_curve, plain);
    f.seen.take();
    f.visual.simulate_event(MouseDownEvent {
        position: on_curve,
        modifiers: plain,
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    f.visual.simulate_event(MouseUpEvent {
        position: on_curve,
        modifiers: plain,
        button: MouseButton::Left,
        click_count: 2,
    });
    f.visual.run_until_parked();
    assert_eq!(
        f.seen
            .take()
            .iter()
            .filter(|item| {
                matches!(
                    item,
                    Seen::Node(
                        ResponseGraphPhase::Create(ResponseGraphCreationTrigger::Click),
                        0,
                        _
                    )
                )
            })
            .count(),
        1
    );

    // 4. Existing node on the curve always wins both hover and drag.
    let node_pos = at(&f, [0.5, 0.5]);
    hover(&mut f, node_pos, plain);
    assert_eq!(
        f.graph
            .read_with(&f.visual, |g, _| g.curve_preview_position()),
        None
    );
    f.visual
        .simulate_mouse_down(node_pos, MouseButton::Left, plain);
    f.visual
        .simulate_mouse_move(at(&f, [0.55, 0.7]), Some(MouseButton::Left), plain);
    f.visual
        .simulate_mouse_up(at(&f, [0.55, 0.7]), MouseButton::Left, plain);
    f.visual.run_until_parked();
    let seen = f.seen.take();
    assert!(
        seen.iter().all(|item| matches!(item, Seen::Node(_, 5, _))),
        "existing node on curve owns pointer stream"
    );

    // 5. Shift-hover hides preview and Shift-drag starts marquee instead of creation.
    let shift = Modifiers::shift();
    hover(&mut f, on_curve, shift);
    assert_eq!(
        f.graph
            .read_with(&f.visual, |g, _| g.curve_preview_position()),
        None
    );
    hover(&mut f, on_curve, plain);
    assert!(
        f.graph
            .read_with(&f.visual, |g, _| g.curve_preview_position().is_some())
    );
    f.visual
        .simulate_mouse_down(on_curve, MouseButton::Left, shift);
    f.visual
        .simulate_mouse_move(drag_end, Some(MouseButton::Left), shift);
    f.visual
        .simulate_mouse_up(drag_end, MouseButton::Left, shift);
    f.visual.run_until_parked();
    assert!(
        f.seen
            .take()
            .iter()
            .all(|item| matches!(item, Seen::Marquee(..))),
        "shift-drag on hovered curve still marquees"
    );

    // 6. Pressing Escape before drag threshold cancels without emitting Create or Cancel.
    hover(&mut f, on_curve, plain);
    f.visual
        .simulate_mouse_down(on_curve, MouseButton::Left, plain);
    f.visual.simulate_keystrokes("escape");
    f.visual
        .simulate_mouse_up(on_curve, MouseButton::Left, plain);
    f.visual.run_until_parked();
    assert!(f.seen.take().is_empty());
}

#[gpui::test]
fn curve_preview_retires_on_leave_blur_disable_and_revalidates_on_model_updates(
    cx: &mut TestAppContext,
) {
    let mut f = fixture(cx, true, Vec::new());
    let plain = Modifiers::default();
    let on_curve = at(&f, [0.3, 0.5]);

    // Analyzer-only updates preserve the stationary preview without blinking.
    hover(&mut f, on_curve, plain);
    f.graph.update(&mut f.visual, |graph, cx| {
        graph
            .set_analyzers(Some(vec![[0.0, 0.2], [1.0, 0.8]]), None, None, cx)
            .unwrap();
        graph.set_curve_creation_enabled(true, cx);
    });
    f.visual.run_until_parked();
    assert!(f.visual.debug_bounds("curve-graph-curve-preview").is_some());

    // Moving the primary curve away retires the preview; moving it back restores it.
    f.graph.update(&mut f.visual, |graph, cx| {
        let mut model = graph.model.clone();
        model.primary = vec![[0.0, 0.9], [1.0, 0.9]];
        graph.set_model(model, crate::tests::STYLE, cx).unwrap();
    });
    f.visual.run_until_parked();
    assert!(f.visual.debug_bounds("curve-graph-curve-preview").is_none());
    f.graph.update(&mut f.visual, |graph, cx| {
        let mut model = graph.model.clone();
        model.primary = vec![[0.0, 0.5], [1.0, 0.5]];
        graph.set_model(model, crate::tests::STYLE, cx).unwrap();
    });
    f.visual.run_until_parked();
    assert!(f.visual.debug_bounds("curve-graph-curve-preview").is_some());

    // Leaving the graph retires the preview.
    let outside = f.visual.debug_bounds("curve-other").unwrap().center();
    hover(&mut f, outside, plain);
    assert!(f.visual.debug_bounds("curve-graph-curve-preview").is_none());

    // Blur retires the preview.
    f.visual
        .update(|window, cx| f.graph.read(cx).focus.focus(window));
    f.visual.run_until_parked();
    hover(&mut f, on_curve, plain);
    assert!(f.visual.debug_bounds("curve-graph-curve-preview").is_some());
    f.visual.update(|window, _| window.blur());
    f.visual.run_until_parked();
    assert!(f.visual.debug_bounds("curve-graph-curve-preview").is_none());

    // Disabling curve creation retires both preview and any held deferred press.
    hover(&mut f, on_curve, plain);
    f.visual
        .simulate_mouse_down(on_curve, MouseButton::Left, plain);
    f.graph.update(&mut f.visual, |graph, cx| {
        graph.set_curve_creation_enabled(false, cx);
    });
    f.visual
        .simulate_mouse_move(at(&f, [0.3, 0.8]), Some(MouseButton::Left), plain);
    f.visual
        .simulate_mouse_up(at(&f, [0.3, 0.8]), MouseButton::Left, plain);
    f.visual.run_until_parked();
    assert!(f.seen.take().is_empty());
    assert!(f.visual.debug_bounds("curve-graph-curve-preview").is_none());

    // Unset (disabled) curve creation never previews or intercepts blank marquee on the curve.
    hover(&mut f, on_curve, plain);
    assert!(f.visual.debug_bounds("curve-graph-curve-preview").is_none());
    f.visual
        .simulate_mouse_down(on_curve, MouseButton::Left, plain);
    f.visual
        .simulate_mouse_move(at(&f, [0.5, 0.8]), Some(MouseButton::Left), plain);
    f.visual
        .simulate_mouse_up(at(&f, [0.5, 0.8]), MouseButton::Left, plain);
    f.visual.run_until_parked();
    assert!(
        f.seen
            .take()
            .iter()
            .all(|item| matches!(item, Seen::Marquee(..)))
    );
}
