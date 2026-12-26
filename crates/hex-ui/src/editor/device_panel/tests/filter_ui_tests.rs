use super::*;

#[gpui::test]
fn filter_panel_exposes_controls_and_wet_response(cx: &mut TestAppContext) {
    exercise_filter(
        cx,
        hex_lattice_contract::DeviceTypeId::from_static("hex.filter"),
    );
}

pub(super) fn exercise_filter(
    cx: &mut TestAppContext,
    type_id: hex_lattice_contract::DeviceTypeId,
) {
    let (project, track, _, _) = crate::editor::clip_drag_ui_test::midi_project();
    let mut controller = Editor::new(project, 8).unwrap();
    controller
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state(type_id).unwrap(),
        }))
        .unwrap();
    let device = controller.project().track(track).unwrap().devices()[0].id();
    let (handle, editor) = crate::editor::clip_drag_ui_test::editor_window(
        cx,
        controller.project().clone(),
        Arc::default(),
    );
    let mut callback = editor.update(cx, |view, cx| {
        view.selected_track = Some(track);
        view.device_panel.active = true;
        view.audio_detail.clip_view_open = true;
        cx.notify();
        install_spectrum_test_channel(view)
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.0), px(800.0)));
    visual.run_until_parked();
    let response = visual
        .debug_bounds(Box::leak(
            format!("filter-response-{}", device.value()).into_boxed_str(),
        ))
        .unwrap();
    let body = visual
        .debug_bounds(Box::leak(
            format!("device-body-{}", device.value()).into_boxed_str(),
        ))
        .unwrap();
    assert!(response.size.width >= px(340.0));
    assert!(response.size.height >= px(80.0));
    for parameter in [
        1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 21,
    ] {
        let selector =
            Box::leak(format!("device-{}-parameter-{parameter}", device.value()).into_boxed_str());
        let control = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("filter parameter {parameter}"));
        assert!(control.origin.x >= body.origin.x);
        assert!(control.origin.x + control.size.width <= body.origin.x + body.size.width);
        assert!(control.origin.y >= body.origin.y);
        assert!(control.origin.y + control.size.height <= body.origin.y + body.size.height);
    }

    let selector = |prefix: &str| -> &'static str {
        Box::leak(format!("{prefix}-{}", device.value()).into_boxed_str())
    };
    assert!(visual.debug_bounds(selector("filter-cutoff")).is_some());
    assert!(visual.debug_bounds(selector("filter-spectrum")).is_none());
    callback.begin_block();
    let target = callback
        .current()
        .expect("mounted filter requests a real output tap");
    assert_eq!(target.identity.device_type, type_id);
    let at = std::time::Instant::now();
    let pair = eq_ui_tests::graph_layout_tests::analyzed_tone(target, 1000., 0.25, at);
    editor.update(cx, |view, cx| {
        view.device_panel.eq_spectrum.test_now = Some(at);
        view.device_panel
            .spectrum_results
            .insert(target.token, pair);
        assert_eq!(push_live_spectra(view, cx), (true, false));
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds(selector("filter-spectrum")).is_some());
    assert!(visual.debug_bounds(selector("filter-input")).is_some());
    let button = visual.debug_bounds(selector("eq-spectrum")).unwrap();
    assert!(button.right() <= response.right() + px(6.));
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    callback.begin_block();
    assert!(callback.current().is_none());
    assert!(visual.debug_bounds(selector("filter-spectrum")).is_none());
    assert!(visual.debug_bounds(selector("filter-cutoff")).is_some());
}

#[gpui::test]
fn peak_panels_keep_every_control_and_scope_inside_the_card(cx: &mut TestAppContext) {
    let split = Some(hex_devices::eq_three::SPLIT);
    for (name, shape) in [
        ("hex.drum-bus", None),
        ("hex.grain-echo", None),
        ("hex.transient-shaper", None),
        ("hex.clipper", None),
        ("hex.declick", None),
        ("hex.eq_three", None),
        ("hex.eq_three", split),
        ("hex.redux", None),
        ("hex.erosion", None),
        ("hex.phaser_flanger", None),
    ] {
        let (project, track, _, _) = crate::editor::clip_drag_ui_test::midi_project();
        let kind = hex_lattice_contract::DeviceTypeId::from_static(name);
        let mut state = hex_engine::default_native_device_state(kind).unwrap();
        if let Some(shape) = shape {
            state = hex_engine::patch_native_device_parameter_for_class(
                NativeDeviceClass::Effect,
                &state,
                hex_devices::eq_three::parameter::SHAPE,
                ParameterValue::Choice(shape),
            )
            .unwrap();
        }
        let metadata =
            hex_engine::native_device_view_for_class(NativeDeviceClass::Effect, &state).unwrap();
        let mut controller = Editor::new(project, 8).unwrap();
        controller
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))
            .unwrap();
        let device_id = controller.project().track(track).unwrap().devices()[0].id();
        let device = device_id.value();
        let (handle, editor) = crate::editor::clip_drag_ui_test::editor_window(
            cx,
            controller.project().clone(),
            Arc::default(),
        );
        editor.update(cx, |view, cx| {
            view.selected_track = Some(track);
            view.device_panel.active = true;
            view.audio_detail.clip_view_open = true;
            cx.notify();
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.run_until_parked();
        let mut bounds = |s: String| {
            visual
                .debug_bounds(Box::leak(s.clone().into_boxed_str()))
                .unwrap_or_else(|| panic!("{name} missing {s}"))
        };
        let body = bounds(format!("device-body-{device}"));
        let scope = bounds(format!("device-{device}-peak-history"));
        let contained = |b: Bounds<Pixels>| {
            b.left() >= body.left()
                && b.right() <= body.right()
                && b.top() >= body.top()
                && b.bottom() <= body.bottom()
        };
        assert!(contained(scope), "{name} {scope:?} outside {body:?}");
        let mut occupied = vec![scope];
        if matches!(name, "hex.erosion" | "hex.phaser_flanger" | "hex.eq_three") {
            let guide = bounds(format!("band-guide-{device}"));
            assert!(
                contained(guide) && !guide.intersects(&scope),
                "{name} {guide:?} {scope:?}"
            );
            assert!(guide.size.width >= px(216.) && guide.size.height >= px(84.));
            occupied.push(guide);
        }
        if kind == hex_devices::redux::REDUX_TYPE_ID {
            let wave = bounds(format!("crush-preview-{device}"));
            assert!(contained(wave) && !wave.intersects(&scope));
            assert!(wave.size.width >= px(200.) && wave.size.height >= px(72.));
            occupied.push(wave);
        }
        if kind == hex_devices::drum_bus::TYPE_ID {
            editor.read_with(cx, |view, app| {
                for (id, expected) in [
                    (3, "0%"),
                    (5, "0%"),
                    (6, "20 khz"),
                    (7, "0%"),
                    (8, "0%"),
                    (10, "55 hz"),
                    (12, "300 ms"),
                    (15, "100%"),
                ] {
                    let key = ParameterKey {
                        device: device_id,
                        parameter: hex_lattice_contract::ParameterId::from_static(id),
                    };
                    let ParameterControl::Float { entity, .. } = &view.device_panel.controls[&key]
                    else {
                        panic!("expected numeric control {id}")
                    };
                    assert_eq!(entity.read(app).display_text(), expected);
                    if matches!(id, 3 | 5 | 7 | 8) {
                        assert_eq!(
                            entity.read(app).device_dial().map(|(_, layout)| layout),
                            Some(DialLayout::BottomGap)
                        );
                    }
                }
            });
            let preview = bounds(format!("drum-bus-resonance-{device}"));
            assert!(contained(preview) && preview.bottom() <= scope.top());
            assert!(preview.size.height >= px(50.) && scope.size.height >= px(60.));
            assert_eq!(preview.left(), scope.left());
            assert_eq!(preview.right(), scope.right());
            let [bass, tune, snap, decay] =
                [9, 10, 11, 12].map(|id| bounds(format!("device-{device}-parameter-{id}")));
            for field in [bass, tune, snap, decay] {
                assert!(field.top() >= preview.bottom() && field.bottom() <= scope.top());
            }
            assert_eq!(bass.left(), snap.left());
            assert_eq!(tune.left(), decay.left());
            assert!(bass.right() < tune.left() && bass.bottom() < snap.top());
            for ids in [[1, 2, 4, 6], [13, 14, 15, 16]] {
                let edges = ids.map(|id| bounds(format!("device-{device}-parameter-{id}")).right());
                assert!(
                    edges.iter().all(|edge| *edge == edges[0]),
                    "{ids:?}: {edges:?}"
                );
            }
            for id in [2, 4, 6, 9, 11, 13, 14, 15] {
                let bar = bounds(format!("device-{device}-parameter-{id}-slider"));
                assert!(bar.size.width >= px(60.) && bar.size.height >= px(14.));
            }
            assert!(
                body.size.width < px(534.),
                "use less rack space than the twelve-dial panel"
            );
            occupied.push(preview);
        }
        if matches!(name, "hex.transient-shaper" | "hex.clipper") {
            let curve = bounds(format!("device-{device}-characteristic"));
            assert!(contained(curve) && curve.bottom() <= scope.top());
        }
        for p in metadata.parameters {
            let shown = name != "hex.eq_three"
                || hex_devices::eq_three::parameter_acts_in_shape(
                    p.descriptor.id,
                    shape.unwrap_or(hex_devices::eq_three::GENTLE),
                );
            if !shown {
                continue;
            }
            let b = bounds(format!(
                "device-{device}-parameter-{}",
                p.descriptor.id.value()
            ));
            assert!(
                contained(b) && !b.intersects(&scope),
                "{name} control {b:?} vs {scope:?} in {body:?}"
            );
            if matches!(
                name,
                "hex.eq_three"
                    | "hex.redux"
                    | "hex.grain-echo"
                    | "hex.erosion"
                    | "hex.phaser_flanger"
            ) {
                if matches!(p.value, ParameterValue::Bool(_)) {
                    let label = p.descriptor.label.as_str();
                    assert!(
                        b.size.width >= px(64.),
                        "{name} {label} too narrow at {b:?}"
                    );
                }
                assert!(
                    occupied.iter().all(|other| !b.intersects(other)),
                    "{name} overlap at {b:?}"
                );
                occupied.push(b);
            }
            if kind == hex_devices::drum_bus::TYPE_ID {
                let min_height = match p.descriptor.id.value() {
                    3 | 5 | 7 | 8 => hex_widgets::COMPACT_DIAL_HEIGHT,
                    1 | 10 | 12 | 16 => hex_widgets::INLINE_VALUE_HEIGHT,
                    _ => 18.,
                };
                assert!(
                    b.size.width >= px(64.) && b.size.height >= px(min_height),
                    "{b:?}"
                );
                assert!(
                    occupied.iter().all(|other| !b.intersects(other)),
                    "overlap at {b:?}"
                );
                occupied.push(b);
            }
        }
    }
}

#[gpui::test]
fn eq_shape_keeps_band_positions_and_independent_switches(cx: &mut TestAppContext) {
    use hex_devices::eq_three::{EQ_THREE_TYPE_ID, parameter::*};
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, device) = actor_native_effect_fixture(EQ_THREE_TYPE_ID);
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1400.), px(750.)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    let selector = |id: hex_lattice_contract::ParameterId, suffix: &str| -> &'static str {
        Box::leak(
            format!("device-{}-parameter-{}{suffix}", device.value(), id.value()).into_boxed_str(),
        )
    };
    let gains = [LOW, MID, HIGH].map(|id| selector(id, ""));
    let before = gains.map(|id| visual.debug_bounds(id).unwrap());
    assert!(visual.debug_bounds(selector(KILL_MID, "")).is_none());
    editor.read_with(cx, |view, app| {
        let key = ParameterKey {
            device,
            parameter: MID_FREQ,
        };
        let ParameterControl::Float { entity, .. } = &view.device_panel.controls[&key] else {
            panic!("expected mid frequency")
        };
        assert_eq!(entity.read(app).display_text(), "1 khz");
    });
    enter_typed_value(&mut visual, device, MID_FREQ, "1.7 khz");
    visual.simulate_keystrokes("enter");
    pump_until(&editor, cx, |view| {
        parameter_value(view.state.as_ref().unwrap(), track, device, MID_FREQ)
            == ParameterValue::Float(1700.)
    });
    click_toggle(&mut visual, device, HIGH_PASS);
    pump_until(&editor, cx, |view| {
        bool_value(view.state.as_ref().unwrap(), track, device, HIGH_PASS)
    });
    let split = visual
        .debug_bounds(selector(SHAPE, "-option-1"))
        .expect("direct split selection");
    visual.simulate_click(split.center(), Modifiers::default());
    pump_until(&editor, cx, |view| {
        parameter_value(view.state.as_ref().unwrap(), track, device, SHAPE)
            == ParameterValue::Choice(hex_devices::eq_three::SPLIT)
    });
    visual.run_until_parked();
    assert_eq!(before, gains.map(|id| visual.debug_bounds(id).unwrap()));
    assert!(visual.debug_bounds(selector(MID_FREQ, "")).is_none());
    click_toggle(&mut visual, device, KILL_MID);
    pump_until(&editor, cx, |view| {
        bool_value(view.state.as_ref().unwrap(), track, device, KILL_MID)
    });
    editor.read_with(cx, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert!(bool_value(state, track, device, HIGH_PASS));
        assert!(!bool_value(state, track, device, KILL_LOW));
        assert!(!bool_value(state, track, device, KILL_HIGH));
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        !bool_value(view.state.as_ref().unwrap(), track, device, KILL_MID)
    });
}

#[gpui::test]
fn crush_readouts_and_filter_switches_follow_their_own_parameters(cx: &mut TestAppContext) {
    use hex_devices::redux::{REDUX_TYPE_ID, parameter::*};
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, device) = actor_native_effect_fixture(REDUX_TYPE_ID);
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1400.), px(750.)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    editor.read_with(cx, |view, app| {
        for (parameter, expected) in [
            (RATE, "40 khz"),
            (JITTER, "0%"),
            (BITS, "16 bit"),
            (SHAPE, "0%"),
            (DRY_WET, "100%"),
        ] {
            let key = ParameterKey { device, parameter };
            let ParameterControl::Float { entity, .. } = &view.device_panel.controls[&key] else {
                panic!("expected numeric control")
            };
            assert_eq!(entity.read(app).display_text(), expected);
        }
    });
    for (id, text, value) in [
        (RATE, "8.5 khz", 8500.),
        (BITS, "7.5 bit", 7.5),
        (DRY_WET, "40%", 0.4),
    ] {
        enter_typed_value(&mut visual, device, id, text);
        visual.simulate_keystrokes("enter");
        pump_until(&editor, cx, |view| {
            parameter_value(view.state.as_ref().unwrap(), track, device, id)
                == ParameterValue::Float(value)
        });
    }
    for (id, pre, post) in [
        (PRE_FILTER, true, false),
        (POST_FILTER, true, true),
        (PRE_FILTER, false, true),
    ] {
        click_toggle(&mut visual, device, id);
        pump_until(&editor, cx, |view| {
            let state = view.state.as_ref().unwrap();
            bool_value(state, track, device, PRE_FILTER) == pre
                && bool_value(state, track, device, POST_FILTER) == post
        });
    }
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        let state = view.state.as_ref().unwrap();
        bool_value(state, track, device, PRE_FILTER)
            && bool_value(state, track, device, POST_FILTER)
    });
}

#[gpui::test]
fn drum_bus_tune_field_commits_exact_hz_and_undo_restores_the_project(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, device) =
        actor_native_effect_fixture(hex_devices::drum_bus::TYPE_ID);
    let original = state.project.clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1500.), px(800.)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();

    let tune = hex_lattice_contract::ParameterId::from_static(10);
    enter_typed_value(&mut visual, device, tune, "54.25 hz");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let idle = |view: &EditorView| {
        view.worker_requests_pending == 0
            && view.pending_requests.is_empty()
            && view.device_panel.gesture_barriers.is_empty()
    };
    pump_until(&editor, cx, idle);
    editor.update(cx, |view, _| {
        assert_eq!(
            parameter_value(view.state.as_ref().unwrap(), track, device, tune),
            ParameterValue::Float(54.25)
        );
        assert!(view.enqueue(Request::Undo));
    });
    pump_until(&editor, cx, idle);
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, original)
    });
}

#[gpui::test]
fn filter_curve_drags_preview_cancel_and_undo_both_parameters(cx: &mut TestAppContext) {
    let service = Service::new(44_100, 8, 8_000_000).expect("service");
    let _ = receive_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "filter".into(),
            },
        )))
        .expect("track");
    let Created::Track(track) = receive_service_event(&service).created.expect("track") else {
        panic!("track");
    };
    service
        .submit(Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
                "hex.filter",
            )),
            before: None,
        })
        .expect("device");
    let state = receive_service_event(&service).state;
    let device = state.project.track(track).expect("track").devices()[0].id();
    let original = state.project.track(track).expect("track").devices()[0]
        .state()
        .clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    let selector = |prefix: &str| -> &'static str { format!("{prefix}-{}", device.value()).leak() };
    let plot = visual.debug_bounds(selector("filter-plot")).unwrap();
    assert!(
        plot.size.width >= px(340.) && plot.size.height >= px(80.),
        "painted graph {plot:?}"
    );
    let start = visual
        .debug_bounds(selector("filter-point"))
        .unwrap()
        .center();
    assert!(plot.contains(&start));
    let end = start + point(px(50.), px(-24.));
    let settled = |view: &EditorView| {
        view.worker_requests_pending == 0
            && view.pending_requests.is_empty()
            && view.device_panel.gesture.snapshot().is_none()
    };
    let wheel = |visual: &mut VisualTestContext, ticks: f32, expected| {
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: plot.center(),
            delta: gpui::ScrollDelta::Lines(point(0., ticks)),
            ..Default::default()
        });
        visual.run_until_parked();
        pump_until(&editor, visual, settled);
        editor.read_with(visual, |view, _| {
            let state = view
                .state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state();
            let slope = hex_devices::filter::parameter::SLOPE;
            assert_eq!(
                hex_engine::native_device_parameter(state, slope).unwrap(),
                ParameterValue::Choice(expected)
            );
            assert_eq!(
                hex_engine::patch_native_device_parameter(state, slope, ParameterValue::Choice(0))
                    .unwrap(),
                original
            );
        });
    };
    wheel(&mut visual, 1., 0);
    visual.simulate_click(start, Modifiers::default());
    pump_until(&editor, &mut visual, settled);
    wheel(&mut visual, 0.5, 0);
    wheel(&mut visual, 0.5, 1);
    wheel(&mut visual, 1., 1);
    wheel(&mut visual, -1., 0);
    visual.simulate_click(plot.center(), Modifiers::default());
    visual.run_until_parked();
    wheel(&mut visual, 1., 0);
    for cancel in [true, false] {
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        visual.run_until_parked();
        pump_until(&editor, &mut visual, |v| {
            v.worker_requests_pending == 0
                && v.device_panel
                    .gesture
                    .snapshot()
                    .is_some_and(|s| s.sequence > 0)
        });
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .state(),
                &original
            );
            let draft = view.device_panel.gesture.snapshot().unwrap();
            assert!(matches!(draft.value, ParameterValue::Float(hz) if hz > 1000.));
            assert!(matches!(draft.secondary_value, Some(ParameterValue::Float(q)) if q > 0.));
        });
        let moved = visual
            .debug_bounds(selector("filter-point"))
            .unwrap()
            .center();
        assert!(moved.x > start.x + px(40.));
        if cancel {
            visual.simulate_keystrokes("escape");
        }
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        pump_until(&editor, &mut visual, settled);
        if !cancel {
            editor.read_with(&visual, |view, _| {
                let state = view
                    .state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .state();
                for parameter in [
                    hex_devices::filter::parameter::CUTOFF,
                    hex_devices::filter::parameter::RESONANCE,
                ] {
                    assert_ne!(
                        hex_engine::native_device_parameter(state, parameter).unwrap(),
                        hex_engine::native_device_parameter(&original, parameter).unwrap()
                    );
                }
            });
            editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
            pump_until(&editor, &mut visual, settled);
        }
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .state(),
                &original
            )
        });
        visual.run_until_parked();
    }
}

#[gpui::test]
fn grain_echo_free_time_pitch_and_blend_edit_in_musical_units(cx: &mut TestAppContext) {
    use hex_devices::grain_echo::{TYPE_ID, parameter::*};
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, device) = actor_native_effect_fixture(TYPE_ID);
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.), px(700.)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    let selector = |id: hex_lattice_contract::ParameterId, suffix: &str| -> &'static str {
        Box::leak(
            format!("device-{}-parameter-{}{suffix}", device.value(), id.value()).into_boxed_str(),
        )
    };
    let time = visual.debug_bounds(selector(TIME, "")).unwrap();
    let grid = visual.debug_bounds(selector(GRID, "")).unwrap();
    visual.simulate_click(grid.center(), Modifiers::default());
    visual.run_until_parked();
    let free = visual.debug_bounds(selector(GRID, "-option-0")).unwrap();
    visual.simulate_click(free.center(), Modifiers::default());
    pump_until(&editor, cx, |view| {
        parameter_value(view.state.as_ref().unwrap(), track, device, GRID)
            == ParameterValue::Choice(0)
    });
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds(selector(TIME, "")), Some(time));
    for (id, text, value) in [
        (TIME, "312.5 ms", 312.5),
        (PITCH, "-7 st", -7.),
        (ANCHOR, "60%", 0.6),
    ] {
        enter_typed_value(&mut visual, device, id, text);
        visual.simulate_keystrokes("enter");
        pump_until(&editor, cx, |view| {
            parameter_value(view.state.as_ref().unwrap(), track, device, id)
                == ParameterValue::Float(value)
        });
    }
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        parameter_value(view.state.as_ref().unwrap(), track, device, ANCHOR)
            == ParameterValue::Float(0.35)
    });
}
