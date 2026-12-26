use super::*;

fn model() -> ResponseGraphModel {
    ResponseGraphModel {
        primary: vec![[0.0, 0.0], [0.5, 1.0], [1.0, 0.0]],
        secondary: vec![[0.0, 0.1], [0.5, 0.5], [1.0, 0.1]],
        analyzer: None,
        input_analyzer: None,
        analyzer_peak: None,
        nodes: vec![ResponseGraphNode {
            accent: None,
            id: 3,
            position: [0.5, 0.5],
            enabled: true,
            selected: true,
        }],
    }
}

#[test]
fn response_graph_accepts_bounded_curves_and_rejects_invalid_models() {
    assert!(model().validate().is_ok());
    let mut with_analyzer = model();
    with_analyzer.analyzer = Some(vec![[0.0, 0.4], [0.5, 0.8], [1.0, 0.2]]);
    assert!(with_analyzer.validate().is_ok());
    with_analyzer.analyzer.as_mut().unwrap()[1][1] = f32::NAN;
    assert!(with_analyzer.validate().is_err());
    let mut with_input = model();
    with_input.input_analyzer = Some(vec![[0.0, 0.3], [1.0, 0.7]]);
    assert!(with_input.validate().is_ok());
    with_input.input_analyzer.as_mut().unwrap()[0][1] = f32::INFINITY;
    assert!(with_input.validate().is_err());
    let mut invalid = model();
    invalid.nodes[0].position[0] = f32::NAN;
    assert!(invalid.validate().is_err());
    let mut invalid = model();
    invalid.primary[1][0] = 1.5;
    assert!(invalid.validate().is_err());
    let mut invalid = model();
    invalid.secondary.pop();
    assert!(invalid.validate().is_err());
    let mut invalid = model();
    invalid.nodes.push(ResponseGraphNode {
        accent: None,
        id: invalid.nodes[0].id,
        position: [0.75, 0.5],
        enabled: true,
        selected: false,
    });
    assert!(invalid.validate().is_err());
}

#[gpui::test]
fn listening_ranges_are_passive_and_reject_invalid_updates(cx: &mut gpui::TestAppContext) {
    let graph = cx.new(|cx| ResponseGraph::new(cx, "listening", crate::tests::STYLE));
    graph.update(cx, |graph, cx| {
        graph.set_model(model(), crate::tests::STYLE, cx).unwrap();
        let epoch = graph.curve_epoch;
        let bands = [[0.0, 0.2], [0.6, 1.0]];
        graph.set_listening_ranges(bands.to_vec(), cx).unwrap();
        for invalid in [
            vec![[0.0, f32::NAN]],
            vec![[0.0, 1.1]],
            vec![[0.7, 0.2]],
            vec![[0.0, 0.5], [0.4, 1.0]],
            vec![[0.0, 0.0]; spectrum_painter::MAX_POINTS + 1],
        ] {
            assert!(graph.set_listening_ranges(invalid, cx).is_err());
            assert_eq!(graph.listening_ranges, bands);
        }
        graph.set_listening_ranges(vec![[1.0, 1.0]], cx).unwrap();
        graph.set_listening_ranges(Vec::new(), cx).unwrap();
        assert!(graph.listening_ranges.is_empty());
        assert_eq!(graph.curve_epoch, epoch);
        assert_eq!(graph.model.nodes, model().nodes);
    });
}

#[test]
fn graph_drag_threshold_uses_pointer_origin_and_fine_mode_preserves_origin() {
    assert!(!drag_threshold_crossed(2.0, 1.0));
    assert!(drag_threshold_crossed(3.0, 0.0));
    let drag = Drag {
        node_id: 3,
        pointer_origin: [0.5, 0.5],
        node_origin: [0.45, 0.55],
        modifiers: Modifiers::default(),
        relative_command_y: false,
        unclamped_pointer: false,
        policy: None,
    };
    let normal = drag_position([0.7, 0.4], drag, true);
    assert!((normal[0] - 0.65).abs() < 0.00001);
    assert!((normal[1] - 0.45).abs() < 0.00001);
    let fine = Drag {
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::default()
        },
        ..drag
    };
    let fine_position = drag_position([0.7, 0.4], fine, true);
    assert!((fine_position[0] - 0.47).abs() < 0.00001);
    assert!((fine_position[1] - 0.54).abs() < 0.00001);
    let unmodified = drag_position([0.7, 0.4], fine, false);
    assert!((unmodified[0] - 0.65).abs() < 0.00001);
    assert!((unmodified[1] - 0.45).abs() < 0.00001);
    assert_eq!(drag_position([5.0, -2.0], drag, true), [1.0, 0.0]);
}

#[test]
fn relative_command_y_is_explicit_bounded_and_keeps_shift_precision() {
    let ordinary = Drag {
        node_id: 3,
        pointer_origin: [0.5, 0.5],
        node_origin: [0.5, 0.0],
        modifiers: Modifiers::secondary_key(),
        relative_command_y: false,
        unclamped_pointer: false,
        policy: None,
    };
    assert_eq!(drag_position([0.5, -0.5], ordinary, true), [0.5, 0.0]);
    let relative = Drag {
        relative_command_y: true,
        ..ordinary
    };
    assert_eq!(drag_position([0.5, -0.5], relative, true), [0.5, -1.0]);
    assert_eq!(drag_position([20.0, -100.0], relative, true), [1.0, -8.0]);
    assert_eq!(drag_position([-20.0, 100.0], relative, true), [0.0, 8.0]);
    let fine = Drag {
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::secondary_key()
        },
        ..relative
    };
    let position = drag_position([0.5, -0.5], fine, true);
    assert!((position[1] + 0.1).abs() < 0.00001);
}

#[test]
fn pointer_press_lifecycle_distinguishes_outside_release_from_cancellation() {
    assert_eq!(
        pointer_end_phases(false, true),
        (ResponseGraphPhase::Release, None)
    );
    assert_eq!(
        pointer_end_phases(false, false),
        (ResponseGraphPhase::ReleaseOutside, None)
    );
    assert_eq!(
        pointer_end_phases(true, true),
        (
            ResponseGraphPhase::Commit,
            Some(ResponseGraphPhase::Release)
        )
    );
    assert_eq!(
        pointer_end_phases(true, false),
        (
            ResponseGraphPhase::Commit,
            Some(ResponseGraphPhase::ReleaseOutside)
        )
    );
}

#[test]
fn release_hit_test_uses_graph_bounds_while_drag_positions_remain_clamped() {
    let bounds = Bounds {
        origin: point(px(10.0), px(20.0)),
        size: gpui::size(px(100.0), px(80.0)),
    };
    let inside = point(px(50.0), px(50.0));
    let outside = point(px(150.0), px(50.0));

    assert!(point_inside_graph(Some(bounds), inside));
    assert!(!point_inside_graph(Some(bounds), outside));
    assert!(!point_inside_graph(None, inside));
    assert_eq!(
        pointer_end_phases(true, point_inside_graph(Some(bounds), inside)).1,
        Some(ResponseGraphPhase::Release)
    );
    assert_eq!(
        pointer_end_phases(true, point_inside_graph(Some(bounds), outside)),
        (
            ResponseGraphPhase::Commit,
            Some(ResponseGraphPhase::ReleaseOutside)
        )
    );
}

#[test]
fn keyboard_node_cycle_handles_coincident_nodes_and_empty_graphs() {
    assert_eq!(cycle_node(None, 0, false), None);
    assert_eq!(cycle_node(None, 4, false), Some(0));
    assert_eq!(cycle_node(Some(1), 4, false), Some(2));
    assert_eq!(cycle_node(Some(3), 4, false), Some(0));
    assert_eq!(cycle_node(None, 4, true), Some(3));
    assert_eq!(cycle_node(Some(0), 4, true), Some(3));
    assert_eq!(cycle_node(Some(2), 4, true), Some(1));
}

#[gpui::test]
fn center_fill_shades_only_the_area_between_the_curve_and_midline(cx: &mut gpui::TestAppContext) {
    let handle = cx.add_window(|_, cx| {
        let mut graph = ResponseGraph::new(cx, "response", crate::tests::STYLE);
        graph
            .set_axes(Some(ResponseGraphAxes::default()), cx)
            .unwrap();
        graph.set_model(model(), crate::tests::STYLE, cx).unwrap();
        graph
    });
    let mut visual = gpui::VisualTestContext::from_window(*handle, cx);
    visual.simulate_resize(size(px(384.), px(188.)));
    visual.run_until_parked();
    assert!(visual.rendered_path_triangles("response-plot").is_empty());
    let graph = handle.entity(cx).unwrap();
    graph.update(&mut visual, |graph, cx| graph.set_center_fill(true, cx));
    visual.run_until_parked();
    let plot = visual.debug_bounds("response-plot").unwrap();
    let mesh = visual.rendered_path_triangles("response-plot");
    // Two cuts and one boost, each bounded by the diagonal and the center line.
    let area: f64 = mesh
        .iter()
        .map(|triangle| {
            let [a, b, c] = triangle.vertices;
            let x = |p: gpui::Point<gpui::ScaledPixels>| f64::from(p.x);
            let y = |p: gpui::Point<gpui::ScaledPixels>| f64::from(p.y);
            ((x(b) - x(a)) * (y(c) - y(a)) - (x(c) - x(a)) * (y(b) - y(a))).abs() / 2.
        })
        .sum();
    let scale = visual.update(|window, _| window.scale_factor());
    let size = plot.size.scale(scale);
    let ratio = area / (f64::from(size.width) * f64::from(size.height));
    assert!((ratio - 0.25).abs() < 0.001, "shaded fraction {ratio}");
    assert!(paint::build_center_fill(plot, &[[0., 0.5], [1., 0.5]]).is_none());
}

#[gpui::test]
fn set_analyzers_reuses_cached_static_paths_and_rebuilds_on_curve_or_size_change(
    cx: &mut gpui::TestAppContext,
) {
    let style = ControlStyle {
        background: 0x111111,
        surface: 0x181818,
        raised: 0x222222,
        rail: 0x333333,
        border: 0x444444,
        text: 0xeeeeee,
        muted: 0x888888,
        accent: 0xffaa00,
        accent_text: 0x111111,
        numeric_fill: 0x2a2a2a,
        hover_text: 0xffffff,
        focus_marker: 0xffffff,
        dial_rail: 0x333333,
        hover: 0x2c2c2c,
        selection: 0x445566,
        invalid: 0xcc3333,
        font_size: 11.0,
        text_case: crate::TextCase::Lowercase,
    };
    let entity = cx.new(|cx| ResponseGraph::new(cx, "cache-test", style));
    let bounds = Bounds {
        origin: point(px(0.0), px(0.0)),
        size: size(px(320.0), px(120.0)),
    };

    entity.update(cx, |graph, cx| {
        graph
            .set_model(
                ResponseGraphModel {
                    primary: vec![[0.0, 0.25], [0.5, 0.75], [1.0, 0.5]],
                    secondary: vec![[0.0, 0.5], [0.5, 0.5], [1.0, 0.5]],
                    analyzer: None,
                    input_analyzer: None,
                    analyzer_peak: None,
                    nodes: vec![],
                },
                style,
                cx,
            )
            .unwrap();
        assert!(graph.ensure_static_paths(bounds).is_some());
        assert_eq!(graph.static_path_builds, 1);

        // Repeated frames at same size/style/epoch reuse cached paths.
        assert!(graph.ensure_static_paths(bounds).is_some());
        assert_eq!(graph.static_path_builds, 1);

        // Analyzer-only updates validate and update traces without
        // bumping curve_epoch or re-tessellating static paths.
        let changed = graph
            .set_analyzers(
                Some(vec![[0.0, 0.2], [1.0, 0.8]]),
                Some(vec![[0.0, 0.1], [1.0, 0.6]]),
                Some(vec![[0.0, 0.3], [1.0, 0.9]]),
                cx,
            )
            .unwrap();
        assert!(changed);
        assert!(graph.ensure_static_paths(bounds).is_some());
        assert_eq!(graph.static_path_builds, 1);

        // Identical analyzer update is a no-op.
        assert!(
            !graph
                .set_analyzers(
                    Some(vec![[0.0, 0.2], [1.0, 0.8]]),
                    Some(vec![[0.0, 0.1], [1.0, 0.6]]),
                    Some(vec![[0.0, 0.3], [1.0, 0.9]]),
                    cx,
                )
                .unwrap()
        );

        // Invalid analyzer points are refused without mutating state.
        assert!(
            graph
                .set_analyzers(Some(vec![[0.5, f32::NAN], [1.0, 0.5]]), None, None, cx)
                .is_err()
        );
        assert!(
            graph
                .set_analyzers(Some(vec![[0.5, 0.5]]), None, None, cx)
                .is_err()
        );
        assert!(graph.analyzer_layers()[0].is_some());

        // Expiring a live frame must erase it even when no grab is active.
        assert!(graph.set_analyzers(None, None, None, cx).unwrap());
        assert!(!graph.set_analyzers(None, None, None, cx).unwrap());
        assert_eq!(graph.analyzer_layers(), [None, None]);
        assert!(graph.ensure_static_paths(bounds).is_some());
        assert_eq!(graph.static_path_builds, 1);

        // Resizing invalidates the static path cache.
        let resized = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(400.0), px(120.0)),
        };
        assert!(graph.ensure_static_paths(resized).is_some());
        assert_eq!(graph.static_path_builds, 2);

        // Changing primary response invalidates the static path cache.
        graph
            .set_model(
                ResponseGraphModel {
                    primary: vec![[0.0, 0.8], [0.5, 0.2], [1.0, 0.6]],
                    secondary: vec![[0.0, 0.5], [0.5, 0.5], [1.0, 0.5]],
                    analyzer: None,
                    input_analyzer: None,
                    analyzer_peak: None,
                    nodes: vec![],
                },
                style,
                cx,
            )
            .unwrap();
        assert!(graph.ensure_static_paths(resized).is_some());
        assert_eq!(graph.static_path_builds, 3);
    });
}

#[gpui::test]
fn axis_label_widths_cache_across_analyzer_updates_and_refresh_on_axes_change(
    cx: &mut gpui::TestAppContext,
) {
    let handle = cx.add_window(|_, cx| {
        let mut graph = ResponseGraph::new(cx, "axis-cache", crate::tests::STYLE);
        graph
            .set_axes(
                Some(ResponseGraphAxes {
                    horizontal: vec![(0.0, "20".into()), (0.5, "1k".into()), (1.0, "20k".into())],
                    vertical: vec![(0.5, "0".into())],
                    right: vec![],
                }),
                cx,
            )
            .unwrap();
        graph
    });
    let graph = handle.entity(cx).unwrap();
    let mut visual = gpui::VisualTestContext::from_window(*handle, cx);
    visual.run_until_parked();
    assert_eq!(graph.read_with(&visual, |g, _| g.axis_label_shapes), 1);

    // Live analyzer redraws reuse cached axis widths without re-shaping text.
    graph.update(&mut visual, |graph, cx| {
        graph
            .set_analyzers(Some(vec![[0.0, 0.2], [1.0, 0.8]]), None, None, cx)
            .unwrap();
    });
    visual.run_until_parked();
    assert_eq!(graph.read_with(&visual, |g, _| g.axis_label_shapes), 1);

    // Changing axes invalidates cached widths and re-shapes once.
    graph.update(&mut visual, |graph, cx| {
        graph
            .set_axes(
                Some(ResponseGraphAxes {
                    horizontal: vec![(0.0, "50".into()), (1.0, "10k".into())],
                    vertical: vec![(0.5, "0".into())],
                    right: vec![],
                }),
                cx,
            )
            .unwrap();
    });
    visual.run_until_parked();
    assert_eq!(graph.read_with(&visual, |g, _| g.axis_label_shapes), 2);
}
