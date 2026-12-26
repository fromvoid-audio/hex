use super::*;

#[gpui::test]
fn overdrive_separates_input_and_output(cx: &mut TestAppContext) {
    check(cx, "hex.overdrive");
}

#[gpui::test]
fn delay_separates_input_and_output(cx: &mut TestAppContext) {
    check(cx, "hex.delay");
}

#[gpui::test]
fn filter_delay_analyzes_the_mix(cx: &mut TestAppContext) {
    check(cx, "hex.filter_delay");
}

#[gpui::test]
fn reverb_input_graph_shows_only_incoming_audio(cx: &mut TestAppContext) {
    check(cx, "hex.reverb");
}

#[gpui::test]
fn fray_compares_spectra(cx: &mut TestAppContext) {
    check(cx, "hex.erosion");
}
#[gpui::test]
fn phaser_flanger_compares_spectra(cx: &mut TestAppContext) {
    check(cx, "hex.phaser_flanger");
}
#[gpui::test]
fn three_band_eq_compares_spectra(cx: &mut TestAppContext) {
    check(cx, "hex.eq_three");
}

fn check(cx: &mut TestAppContext, name: &'static str) {
    let kind = hex_lattice_contract::DeviceTypeId::from_static(name);
    let (service, state, track, device) = actor_native_effect_fixture(kind);
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut callback = editor.update(cx, |view, cx| {
        let channel = install_spectrum_test_channel(view);
        cx.notify();
        channel
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1500.), px(850.)));
    visual.run_until_parked();
    callback.begin_block();
    let target = callback
        .current()
        .expect("a visible frequency graph needs a live tap");
    assert_eq!(
        target.identity,
        hex_engine::PostNodeIdentity::new(
            hex_engine::ProcessorChainOwner::Track(track.value()),
            device.value(),
            kind
        )
    );
    let graph = editor.read_with(cx, |view, _| match name {
        "hex.overdrive" => Some(overdrive_panel::graph_for_test(view, device)),
        "hex.delay" => Some(delay_panel::graph_for_test(view, device)),
        _ => None,
    });
    let key: &'static str =
        Box::leak(format!("effect-spectrum-{}", device.value()).into_boxed_str());
    let idle = |visual: &mut VisualTestContext, cx: &mut TestAppContext| {
        if let Some(graph) = &graph {
            assert_eq!(
                graph.read_with(cx, |graph, _| graph.analyzer_layers().map(|l| l.is_some())),
                [false; 2]
            );
        } else {
            assert!(visual.debug_bounds(key).is_none());
            assert!(
                editor
                    .read_with(cx, |view, app| view.device_panel.frequency_displays[0]
                        .overlay_layers(app))
                    .is_empty()
            );
        }
    };
    idle(&mut visual, cx);
    let now = std::time::Instant::now();
    use eq_ui_tests::graph_layout_tests::analyzed_tone;
    let mut pair = analyzed_tone(target, 2000., 0.125, now);
    pair.input = analyzed_tone(target, 250., 0.5, now).input;
    editor.update(cx, |view, cx| {
        view.device_panel.eq_spectrum.test_now = Some(now);
        view.device_panel
            .spectrum_results
            .insert(target.token, pair);
        assert_eq!(push_live_spectra(view, cx), (true, false));
    });
    visual.run_until_parked();
    if let Some(graph) = &graph {
        graph.read_with(cx, |graph, _| {
            let [out, input] = graph.analyzer_layers().map(|curve| {
                *curve
                    .unwrap()
                    .iter()
                    .max_by(|a, b| a[1].total_cmp(&b[1]))
                    .unwrap()
            });
            assert!(input[0] < out[0] && input[1] > out[1]);
            assert!((input[0] - 0.366).abs() < 0.04 && (out[0] - 0.667).abs() < 0.04);
        });
    } else {
        let plot = visual.debug_bounds(key).expect("live spectra");
        assert!(
            plot.size.width > px(40.) && plot.size.height > px(10.),
            "{plot:?}"
        );
        let layers = editor.read_with(cx, |view, app| {
            view.device_panel.frequency_displays[0].overlay_layers(app)
        });
        assert_eq!(layers.len(), if name == "hex.reverb" { 1 } else { 2 });
        for (layer, peak) in layers.iter().zip([0.366, 0.667]) {
            let loudest = layer
                .points
                .iter()
                .max_by(|a, b| a[1].total_cmp(&b[1]))
                .unwrap();
            assert!((loudest[0] - peak).abs() < 0.04);
        }
    }
    editor.update(cx, |view, cx| {
        view.device_panel.eq_spectrum.test_now = Some(now + std::time::Duration::from_secs(5));
        assert_eq!(push_live_spectra(view, cx), (true, false));
    });
    visual.run_until_parked();
    idle(&mut visual, cx);
    editor.update(cx, |view, cx| {
        view.device_panel.collapsed.insert(device);
        cx.notify();
    });
    visual.run_until_parked();
    callback.begin_block();
    assert!(callback.current().is_none());
}
