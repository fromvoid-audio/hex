use super::*;
use gpui::TestAppContext;
use std::cell::RefCell;
use std::rc::Rc;

fn test_style() -> ControlStyle {
    crate::tests::STYLE
}

fn synthetic_spectrum(peaks: &[(f32, f32, f32)], floor: f32) -> Vec<[f32; 2]> {
    const N: usize = 128;
    (0..N)
        .map(|i| {
            let x = i as f32 / (N - 1) as f32;
            let mut y = floor;
            for &(center, height, width) in peaks {
                let d = (x - center) / width;
                let bump = (height - floor) * (-0.5 * d * d).exp();
                y = y.max(floor + bump);
            }
            [x, y.clamp(0.0, 1.0)]
        })
        .collect()
}

fn plot_point(plot: Bounds<Pixels>, x: f32, y: f32) -> Point<Pixels> {
    point(
        plot.left() + plot.size.width * x,
        plot.top() + plot.size.height * (1.0 - y),
    )
}

fn format_x(x: f32, _rate: u32) -> SharedString {
    format!("{}%", (x * 100.0).round() as u32).into()
}

#[test]
fn detect_peaks_finds_prominent_separated_maxima_and_ignores_silence() {
    let silent = synthetic_spectrum(&[], 0.0);
    assert!(detect_peaks(&silent).is_empty());

    let flat_high = synthetic_spectrum(&[], 0.6);
    assert!(detect_peaks(&flat_high).is_empty());

    let curve = synthetic_spectrum(
        &[(0.2, 0.72, 0.02), (0.55, 0.88, 0.025), (0.82, 0.65, 0.02)],
        0.12,
    );
    let peaks = detect_peaks(&curve);
    assert_eq!(peaks.len(), 3, "expected 3 distinct peaks, got {peaks:?}");
    assert!((peaks[0][0] - 0.2).abs() < 0.02);
    assert!((peaks[1][0] - 0.55).abs() < 0.02);
    assert!((peaks[2][0] - 0.82).abs() < 0.02);
    assert!(peaks.windows(2).all(|pair| pair[0][0] < pair[1][0]));

    // Close peaks within MIN_PEAK_SEPARATION_X collapse to the stronger one.
    let crowded = synthetic_spectrum(&[(0.50, 0.62, 0.008), (0.52, 0.86, 0.008)], 0.1);
    let peaks = detect_peaks(&crowded);
    assert_eq!(peaks.len(), 1);
    assert!((peaks[0][0] - 0.52).abs() < 0.02);
}

#[test]
fn pointer_over_spectrum_matches_fill_and_crest_margin_but_not_empty_air_or_silence() {
    let plot = Bounds::new(point(px(10.0), px(20.0)), size(px(400.0), px(200.0)));
    let curve = synthetic_spectrum(&[(0.5, 0.6, 0.04)], 0.1);
    // Inside fill below peak.
    assert!(pointer_over_spectrum(
        &curve,
        None,
        plot,
        plot_point(plot, 0.5, 0.35)
    ));
    // Right on peak crest and within the above-crest margin.
    assert!(pointer_over_spectrum(
        &curve,
        None,
        plot,
        plot_point(plot, 0.5, 0.62)
    ));
    // Far above the spectrum in empty air does not engage.
    assert!(!pointer_over_spectrum(
        &curve,
        None,
        plot,
        plot_point(plot, 0.5, 0.95)
    ));
    // Silent spectrum does not engage.
    let silent = synthetic_spectrum(&[], 0.0);
    assert!(!pointer_over_spectrum(
        &silent,
        None,
        plot,
        plot_point(plot, 0.5, 0.05)
    ));
}

#[gpui::test]
fn hovering_spectrum_slows_freezes_and_grab_dragging_peak_creates_and_pulls_down(
    cx: &mut TestAppContext,
) {
    let events: Rc<RefCell<Vec<ResponseGraphEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let recorded = Rc::clone(&events);
    let held_peaks = synthetic_spectrum(&[(0.25, 0.78, 0.025), (0.72, 0.85, 0.025)], 0.12);
    let analyzer_a = synthetic_spectrum(&[(0.45, 0.20, 0.025)], 0.10);
    let analyzer_b = synthetic_spectrum(&[], 0.08);
    let analyzer_c = synthetic_spectrum(&[(0.45, 0.90, 0.025)], 0.10);

    let (graph, visual) = cx.add_window_view(|_, cx| {
        let mut graph = ResponseGraph::new(cx, "spec-grab-test", test_style());
        graph.set_editable(true, cx);
        graph.set_creation_enabled(true);
        graph.set_creation_drag_enabled(true);
        graph.set_blank_marquee_enabled(true, cx);
        graph.set_curve_creation_enabled(true, cx);
        graph.set_spectrum_grab_enabled(true, cx);
        graph.set_spectrum_grab_label_formatter(Some((48_000, format_x)), cx);
        let _ = graph.set_model(
            ResponseGraphModel {
                primary: vec![[0.0, 0.5], [1.0, 0.5]],
                secondary: vec![[0.0, 0.5], [1.0, 0.5]],
                analyzer: Some(analyzer_a.clone()),
                input_analyzer: None,
                analyzer_peak: Some(held_peaks.clone()),
                nodes: Vec::new(),
            },
            test_style(),
            cx,
        );
        cx.subscribe(&cx.entity(), move |_, _, event: &ResponseGraphEvent, _| {
            recorded.borrow_mut().push(*event);
        })
        .detach();
        graph
    });
    visual.run_until_parked();

    let plot = graph.read_with(visual, |g, _| g.plot_bounds().unwrap());
    let hover_pt = plot_point(plot, 0.25, 0.65);

    // 1. Hover over the spectrum: before ENGAGE_DELAY it is neither slowing nor frozen.
    visual.simulate_mouse_move(hover_pt, None, Modifiers::default());
    visual.run_until_parked();
    assert!(!graph.read_with(visual, |g, _| g.spectrum_grab_slowing()));
    assert!(!graph.read_with(visual, |g, _| g.spectrum_grab_frozen()));

    // 2. After ENGAGE_DELAY it enters the slowing phase and blends new frames smoothly.
    visual.background_executor.advance_clock(ENGAGE_DELAY);
    visual.run_until_parked();
    assert!(graph.read_with(visual, |g, _| g.spectrum_grab_slowing()));
    assert!(!graph.read_with(visual, |g, _| g.spectrum_grab_frozen()));

    let updated = graph.update(visual, |g, cx| {
        g.set_analyzers(Some(analyzer_b), None, Some(held_peaks.clone()), cx)
            .unwrap()
    });
    assert!(updated, "slowing phase must blend incoming analyzer frames");

    // 3. Advance through remaining slow steps -> spectrum freezes with detected peaks.
    visual
        .background_executor
        .advance_clock(SLOW_STEP_INTERVAL * u32::from(SLOW_STEPS));
    visual.run_until_parked();
    assert!(graph.read_with(visual, |g, _| g.spectrum_grab_frozen()));
    let peaks = graph.read_with(visual, |g, _| g.spectrum_grab_peaks().to_vec());
    assert_eq!(peaks, detect_peaks(&held_peaks));
    assert!(
        visual
            .debug_bounds("spec-grab-test-spectrum-grab-badge")
            .is_some()
    );
    assert!(
        visual
            .debug_bounds("spec-grab-test-spectrum-peak-0")
            .is_some()
    );
    assert!(
        visual
            .debug_bounds("spec-grab-test-spectrum-peak-1")
            .is_some()
    );

    // 4. Incoming live frames while frozen do not move the frozen peaks.
    let updated_while_frozen = graph.update(visual, |g, cx| {
        g.set_analyzers(Some(analyzer_c.clone()), None, None, cx)
            .unwrap()
    });
    assert!(!updated_while_frozen);
    assert_eq!(
        graph.read_with(visual, |g, _| g.spectrum_grab_peaks().to_vec()),
        peaks
    );

    // 5. Hover the second frozen peak, grab it, and pull straight down by 25% of plot height.
    let target_peak = peaks[1];
    let peak_pt = plot_point(plot, target_peak[0], target_peak[1]);
    visual.simulate_mouse_move(peak_pt, None, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        graph.read_with(visual, |g, _| g.hovered_spectrum_peak()),
        Some(target_peak)
    );

    let pulled_pt = plot_point(plot, target_peak[0], target_peak[1] - 0.25);
    visual.simulate_mouse_down(peak_pt, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(pulled_pt, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(pulled_pt, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    // Dragging the peak unfreezes back to live immediately.
    assert!(!graph.read_with(visual, |g, _| g.spectrum_grab_frozen()));

    let emitted = events.borrow();
    assert!(
        matches!(
            emitted.first(),
            Some(ResponseGraphEvent {
                phase: ResponseGraphPhase::Create(ResponseGraphCreationTrigger::SpectrumPeak),
                node_id: 0,
                position,
                ..
            }) if (position[0] - target_peak[0]).abs() < 1e-4 && (position[1] - 0.5).abs() < 1e-4
        ),
        "expected SpectrumPeak Create anchored at [peak_x, 0.5], got {emitted:?}"
    );
    let commit = emitted
        .iter()
        .find(|e| e.phase == ResponseGraphPhase::Commit)
        .expect("expected Commit event");
    assert!(
        (commit.position[0] - target_peak[0]).abs() < 1e-3,
        "peak frequency must stay aligned on vertical pull"
    );
    assert!(
        (commit.position[1] - 0.25).abs() < 1e-2,
        "pulling down 25% must cut from 0.5 down to 0.25, got {}",
        commit.position[1]
    );
}

#[gpui::test]
fn leaving_plot_or_clearing_analyzer_unfreezes_spectrum_grab(cx: &mut TestAppContext) {
    let analyzer = synthetic_spectrum(&[(0.5, 0.80, 0.03)], 0.12);
    let (graph, visual) = cx.add_window_view(|_, cx| {
        let mut graph = ResponseGraph::new(cx, "spec-grab-leave", test_style());
        graph.set_editable(true, cx);
        graph.set_creation_enabled(true);
        graph.set_creation_drag_enabled(true);
        graph.set_blank_marquee_enabled(true, cx);
        graph.set_spectrum_grab_enabled(true, cx);
        let _ = graph.set_model(
            ResponseGraphModel {
                primary: vec![[0.0, 0.5], [1.0, 0.5]],
                secondary: vec![[0.0, 0.5], [1.0, 0.5]],
                analyzer: Some(analyzer),
                input_analyzer: None,
                analyzer_peak: None,
                nodes: Vec::new(),
            },
            test_style(),
            cx,
        );
        graph
    });
    visual.run_until_parked();

    let plot = graph.read_with(visual, |g, _| g.plot_bounds().unwrap());
    visual.simulate_mouse_move(plot_point(plot, 0.5, 0.6), None, Modifiers::default());
    visual
        .background_executor
        .advance_clock(ENGAGE_DELAY + SLOW_STEP_INTERVAL * u32::from(SLOW_STEPS));
    visual.run_until_parked();
    assert!(graph.read_with(visual, |g, _| g.spectrum_grab_frozen()));

    // Moving outside plot unfreezes immediately.
    visual.simulate_mouse_move(
        point(plot.right() + px(20.0), plot.bottom() + px(20.0)),
        None,
        Modifiers::default(),
    );
    visual.run_until_parked();
    assert!(!graph.read_with(visual, |g, _| g.spectrum_grab_frozen()));

    // Re-freeze and verify clearing analyzer unfreezes immediately.
    visual.simulate_mouse_move(plot_point(plot, 0.5, 0.6), None, Modifiers::default());
    visual
        .background_executor
        .advance_clock(ENGAGE_DELAY + SLOW_STEP_INTERVAL * u32::from(SLOW_STEPS));
    visual.run_until_parked();
    assert!(graph.read_with(visual, |g, _| g.spectrum_grab_frozen()));

    graph.update(visual, |g, cx| {
        let _ = g.set_analyzers(None, None, None, cx).unwrap();
    });
    visual.run_until_parked();
    assert!(!graph.read_with(visual, |g, _| g.spectrum_grab_frozen()));
}
