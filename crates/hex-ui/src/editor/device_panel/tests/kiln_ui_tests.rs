use super::*;

fn press(visual: &mut VisualTestContext, selector: String) {
    let bounds = visual
        .debug_bounds(Box::leak(selector.into_boxed_str()))
        .expect("Kiln action");
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
}

#[test]
fn kiln_stage_inks_follow_the_element_palette_and_contrast_with_both_surfaces() {
    use hex_preferences::{RgbColor, ThemePreferences};
    use hex_project::ElementColor::{Cyan, Orange, Violet};
    let inks = |active| kiln_panel::stage_styles(active).map(|style| style.accent);
    let mut prefs = ThemePreferences::default();
    let dark = theme::ActiveTheme::from_preferences(prefs);
    assert_eq!(
        inks(dark),
        [Orange, Cyan, Violet].map(|role| theme::element_colors(dark, role).accent)
    );
    prefs.elements.orange = prefs.elements.green;
    let custom = theme::ActiveTheme::from_preferences(prefs);
    assert_eq!(
        inks(custom)[0],
        theme::element_colors(custom, Orange).accent
    );
    prefs.background = RgbColor::new(225, 229, 238);
    prefs.text = RgbColor::new(24, 27, 34);
    let light = theme::ActiveTheme::from_preferences(prefs);
    for theme in [dark, custom, light] {
        let [a, b, c] = inks(theme);
        assert!(a != b && b != c && a != c);
        for color in [a, b, c] {
            assert!(
                theme::contrast_ratio(color, theme.color(theme::PaletteRole::Background)) >= 4.5
            );
            assert!(theme::contrast_ratio(color, theme.color(theme::PaletteRole::Raised)) >= 3.);
        }
    }
}

#[test]
fn kiln_band_mutes_round_trip_through_undo_redo_and_project_reopen() {
    let (service, _, track, device) = actor_native_effect_fixture(hex_devices::kiln::KILN_TYPE_ID);
    let edit = |request| {
        service.submit(request).unwrap();
        let event = receive_service_event(&service);
        assert!(event.error.is_none(), "{:?}", event.error);
        event.state
    };
    let mute = |id| Request::SetDeviceParameter {
        device,
        parameter: hex_lattice_contract::ParameterId::from_static(id),
        value: ParameterValue::Bool(true),
    };
    let a = edit(mute(43));
    let ac = edit(mute(45));
    let device_state = |state: &ViewState| state.project.device(device).unwrap().state().clone();
    assert_ne!(device_state(&a), device_state(&ac));
    assert_eq!(device_state(&edit(Request::Undo)), device_state(&a));
    assert_eq!(device_state(&edit(Request::Redo)), device_state(&ac));
    let temp = crate::test_temp::TestTempFile::new("kiln-mutes", "hex");
    let saved = edit(Request::SaveNew(temp.path().to_path_buf()));
    let reload = Service::new(48_000, 8, 8_000_000).unwrap();
    let _ = receive_service_event(&reload);
    reload
        .submit(Request::Open(saved.document_path.clone().unwrap()))
        .unwrap();
    let reopened = receive_service_event(&reload);
    assert!(reopened.error.is_none(), "{:?}", reopened.error);
    assert_eq!(device_state(&reopened.state), device_state(&ac));
    for (id, muted) in [(43, true), (44, false), (45, true)] {
        let parameter = hex_lattice_contract::ParameterId::from_static(id);
        assert_eq!(
            parameter_value(&reopened.state, track, device, parameter),
            ParameterValue::Bool(muted)
        );
    }
}

#[gpui::test]
fn kiln_marks_a_hidden_mapping_at_its_default_value(cx: &mut TestAppContext) {
    use hex_project::{
        DeviceAutomationTarget, DeviceModulation, DeviceModulationRoute, ModulationAmount,
        ModulationDestination, ModulationOutputId, ModulationRouteId, ModulationSourceId,
        Modulator,
    };
    let kind = hex_devices::kiln::KILN_TYPE_ID;
    let (service, state, track, device) = actor_native_effect_fixture(kind);
    let next = state.project.next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    let modulation = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: source,
            color: Default::default(),
            enabled: true,
            state: hex_devices::modulation::lfo::Settings::default()
                .encode()
                .unwrap(),
        }],
        vec![DeviceModulationRoute {
            id: ModulationRouteId::new(next + 1).unwrap(),
            source,
            output: ModulationOutputId::MAIN,
            destination: ModulationDestination::Device {
                device_type: kind,
                target: DeviceAutomationTarget::Parameter(
                    hex_lattice_contract::ParameterId::from_static(28),
                ),
                vst3_class: None,
            },
            amount: ModulationAmount::new(0.5).unwrap(),
            range: Default::default(),
            enabled: true,
        }],
    )
    .unwrap();
    let revision = state.revision;
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1500.), px(900.)));
    visual.run_until_parked();
    let marker: &'static str =
        Box::leak(format!("kiln-motion-{}-changed-b", device.value()).into_boxed_str());
    assert!(visual.debug_bounds(marker).is_none());
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::ReplaceDeviceModulation {
            project_generation: view.project_generation,
            revision,
            device,
            modulation
        }))
    });
    pump_until(&editor, cx, |view| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .routes()
            .len()
            == 1
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds(marker).is_some());
    press(&mut visual, format!("kiln-motion-{}", device.value()));
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("device-{}-parameter-28", device.value()).into_boxed_str()
            ))
            .is_some()
    );
}

#[gpui::test]
fn kiln_edit_views_leave_solo_and_mute_alone_and_delta_is_undoable(cx: &mut TestAppContext) {
    let (service, state, track, device) =
        actor_native_effect_fixture(hex_devices::kiln::KILN_TYPE_ID);
    let original = state.project.device(device).unwrap().state().clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1440.), px(900.)));
    visual.run_until_parked();
    let id = device.value();
    press(&mut visual, format!("kiln-filter-{id}"));
    visual.simulate_keystrokes("right");
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("device-{id}-parameter-18").into_boxed_str()
            ))
            .is_some()
    );
    editor.read_with(cx, |view, _| {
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
    });
    let listen = hex_lattice_contract::ParameterId::from_static(2);
    let mute = hex_lattice_contract::ParameterId::from_static(44);
    press(&mut visual, format!("device-{id}-parameter-44"));
    pump_until(&editor, cx, |view| {
        parameter_value(view.state.as_ref().unwrap(), track, device, mute)
            == ParameterValue::Bool(true)
    });
    visual.run_until_parked();
    for (action, tap) in [
        ("solo-b", 2),
        ("solo-a", 1),
        ("solo-a", 0),
        ("delta", 4),
        ("delta", 0),
    ] {
        press(&mut visual, format!("kiln-{action}-{id}"));
        pump_until(&editor, cx, |view| {
            parameter_value(view.state.as_ref().unwrap(), track, device, listen)
                == ParameterValue::Choice(tap)
                && parameter_value(view.state.as_ref().unwrap(), track, device, mute)
                    == ParameterValue::Bool(true)
        });
        visual.run_until_parked();
    }
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        parameter_value(view.state.as_ref().unwrap(), track, device, listen)
            == ParameterValue::Choice(4)
    });
}

#[gpui::test]
fn kiln_routing_switches_the_signal_path_and_keeps_stage_edits(cx: &mut TestAppContext) {
    let (service, state, track, device) =
        actor_native_effect_fixture(hex_devices::kiln::KILN_TYPE_ID);
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    // The fixture puts an instrument before Kiln. Keep C's mute in the viewport.
    visual.simulate_resize(size(px(2200.), px(900.)));
    visual.run_until_parked();
    let id = device.value();
    let routing = hex_lattice_contract::ParameterId::from_static(1);
    let mute = hex_lattice_contract::ParameterId::from_static(45);
    let check_edit = |cx: &mut TestAppContext, parameter, expected| {
        pump_until(&editor, cx, |view| {
            view.worker_requests_pending == 0 && view.pending_requests.is_empty()
        });
        editor.read_with(cx, |view, _| {
            assert_eq!(
                parameter_value(view.state.as_ref().unwrap(), track, device, parameter),
                expected
            );
        });
    };
    press(&mut visual, format!("kiln-filter-{id}"));
    press(&mut visual, format!("device-{id}-parameter-45"));
    check_edit(cx, mute, ParameterValue::Bool(true));
    visual.run_until_parked();
    for (mode, role) in [
        (1, "last"),
        (2, "path"),
        (3, "sum"),
        (4, "return off"),
        (5, "single"),
        (0, "high"),
    ] {
        press(
            &mut visual,
            format!("device-{id}-parameter-1-option-{mode}"),
        );
        check_edit(cx, routing, ParameterValue::Choice(mode));
        visual.run_until_parked();
        let mut bounds = |key: String| visual.debug_bounds(Box::leak(key.into_boxed_str()));
        let stage = if mode == 5 { "a" } else { "c" };
        assert!(bounds(format!("kiln-stage-{id}-{stage} · {role}")).is_some());
        assert_eq!(
            bounds(format!("device-{id}-parameter-45")).is_some(),
            mode == 0
        );
        assert_eq!(bounds(format!("kiln-curve-{id}-2")).is_none(), mode == 5);
        if mode == 5 {
            assert!(bounds(format!("kiln-curve-{id}-0")).unwrap().size.width > px(220.));
            for parameter in 13..=42 {
                assert_eq!(
                    bounds(format!("device-{id}-parameter-{parameter}")).is_some(),
                    parameter < 23
                );
            }
        } else {
            assert!(
                bounds(format!("device-{id}-parameter-39")).is_some(),
                "filter view retained"
            );
        }
    }
    editor.read_with(cx, |view, _| {
        assert_eq!(
            parameter_value(view.state.as_ref().unwrap(), track, device, mute),
            ParameterValue::Bool(true)
        );
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    check_edit(cx, routing, ParameterValue::Choice(5));
}

#[gpui::test]
fn kiln_single_mode_hides_band_mutes_and_lets_you_release_an_existing_solo(
    cx: &mut TestAppContext,
) {
    let (service, _, track, device) = actor_native_effect_fixture(hex_devices::kiln::KILN_TYPE_ID);
    let choose = |id, choice| {
        service
            .submit(Request::SetDeviceParameter {
                device,
                parameter: hex_lattice_contract::ParameterId::from_static(id),
                value: ParameterValue::Choice(choice),
            })
            .unwrap();
        let event = receive_service_event(&service);
        assert!(event.error.is_none());
        event.state
    };
    choose(2, 2);
    let state = choose(1, 5);
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1440.), px(900.)));
    visual.run_until_parked();
    for id in 43..=45 {
        assert!(
            visual
                .debug_bounds(Box::leak(
                    format!("device-{}-parameter-{id}", device.value()).into_boxed_str()
                ))
                .is_none()
        );
    }
    press(&mut visual, format!("kiln-solo-b-{}", device.value()));
    let listen = hex_lattice_contract::ParameterId::from_static(2);
    pump_until(&editor, cx, |view| {
        parameter_value(view.state.as_ref().unwrap(), track, device, listen)
            == ParameterValue::Choice(0)
    });
}

#[gpui::test]
fn kiln_fields_preserve_units_signed_fill_and_undo(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, device) =
        actor_native_effect_fixture(hex_devices::kiln::KILN_TYPE_ID);
    let original = state.project.device(device).unwrap().state().clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1440.), px(900.)));
    visual.run_until_parked();

    for (tab, id, text, expected) in [
        ("motion", 18, "-18", -18.),
        ("filter", 19, "2.5 khz", 2500.),
        ("balance", 21, "75%", 0.75),
    ] {
        press(&mut visual, format!("kiln-{tab}-{}", device.value()));
        let parameter = hex_lattice_contract::ParameterId::from_static(id);
        enter_typed_value(&mut visual, device, parameter, text);
        visual.simulate_keystrokes("enter");
        pump_until(&editor, cx, |view| {
            parameter_value(view.state.as_ref().unwrap(), track, device, parameter)
                == ParameterValue::Float(expected)
        });
        visual.run_until_parked();
        if id == 18 {
            let mut bounds = |suffix| {
                visual
                    .debug_bounds(Box::leak(
                        format!("device-{}-parameter-18-{suffix}", device.value()).into_boxed_str(),
                    ))
                    .expect("motion slider")
            };
            let slider = bounds("slider");
            let fill = bounds("bar-fill");
            assert_eq!(fill.right(), slider.center().x);
            // The quarter point can round to a neighboring pixel at 1×.
            assert!((fill.size.width - slider.size.width * 0.25).abs() < px(1.));
        }
        press(&mut visual, format!("kiln-drive-{}", device.value()));
        assert!(
            visual
                .debug_bounds(Box::leak(
                    format!("kiln-{tab}-{}-changed-a", device.value()).into_boxed_str()
                ))
                .is_some()
        );
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, cx, |view| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state()
                == &original
        });
        visual.run_until_parked();
    }
}

#[gpui::test]
fn kiln_all_controls_fit_on_track_and_return_cards(cx: &mut TestAppContext) {
    let service = Service::new(48_000, 8, 8_000_000).expect("service");
    let _ = receive_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "kiln".into(),
            },
        )))
        .expect("track");
    let event = receive_service_event(&service);
    let Created::Track(track) = event.created.expect("track result") else {
        panic!("track")
    };
    service
        .submit(Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static("hex.kiln")),
            before: None,
        })
        .expect("device");
    let state = receive_service_event(&service).state;
    let device = state.project.track(track).expect("track").devices()[0].id();
    let original = state.project.track(track).expect("track").devices()[0]
        .state()
        .clone();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddReturnTrack {
                name: "kiln return".into(),
            },
        )))
        .expect("return track");
    let event = receive_service_event(&service);
    let Created::ReturnTrack(return_track) = event.created.expect("return result") else {
        panic!("return track")
    };
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track,
                before: None,
                state: original.clone(),
            },
        )))
        .expect("return kiln");
    let state = receive_service_event(&service).state;
    let return_device = state.project.return_tracks()[0].devices()[0].id();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let selector = |name: &str| -> &'static str {
        Box::leak(format!("{name}-{}", device.value()).into_boxed_str())
    };
    let card = visual
        .debug_bounds(selector("effect-device"))
        .expect("card");
    assert_eq!(
        card.size.width,
        px(kiln_panel::FRAME_WIDTH + hex_widgets::DEVICE_FRAME_HEADER_WIDTH + device_meter::WIDTH)
    );
    assert_eq!(card.size.height, px(DEVICE_FRAME_HEIGHT));
    let check_panel = |visual: &mut VisualTestContext, id: hex_project::DeviceId| {
        let mut seen = [false; 45];
        for (page, offsets) in [
            ("drive", &[3, 4][..]),
            ("filter", &[1, 6, 7]),
            ("motion", &[2, 5]),
            ("balance", &[8, 9]),
        ] {
            if page != "drive" {
                press(visual, format!("kiln-{page}-{}", id.value()));
            }
            let body = visual
                .debug_bounds(Box::leak(
                    format!("device-body-{}", id.value()).into_boxed_str(),
                ))
                .expect("body");
            assert!(body.size.width <= px(750.), "compact Kiln body {body:?}");
            let scope = visual
                .debug_bounds(Box::leak(
                    format!("device-{}-peak-history", id.value()).into_boxed_str(),
                ))
                .expect("inline input and output history");
            assert!(scope.size.width >= px(230.) && scope.size.height >= px(75.));
            let mut occupied = vec![scope];
            for action in ["solo-a", "solo-b", "solo-c", "delta"] {
                let button = visual
                    .debug_bounds(Box::leak(
                        format!("kiln-{action}-{}", id.value()).into_boxed_str(),
                    ))
                    .expect("one-click audition");
                assert!(button.size.width >= px(31.) && button.size.height >= px(14.));
                occupied.push(button);
            }
            for i in 0..3 {
                let plot = visual
                    .debug_bounds(Box::leak(
                        format!("kiln-curve-{}-{i}", id.value()).into_boxed_str(),
                    ))
                    .expect("transfer curve");
                assert!(plot.size.width >= px(124.) && plot.size.height >= px(80.));
                occupied.push(plot);
            }
            for tab in ["drive", "filter", "motion", "balance"] {
                occupied.push(
                    visual
                        .debug_bounds(Box::leak(
                            format!("kiln-{tab}-{}", id.value()).into_boxed_str(),
                        ))
                        .expect("stage edit tab"),
                );
            }
            for (index, seen) in seen.iter_mut().enumerate() {
                let parameter = index + 1;
                let control = visual.debug_bounds(Box::leak(
                    format!("device-{}-parameter-{parameter}", id.value()).into_boxed_str(),
                ));
                if parameter == 2 {
                    // The four audition toggles above share the original listen lane.
                    assert!(control.is_none(), "remove the separate Listen section");
                    *seen = true;
                    continue;
                }
                if (13..=42).contains(&parameter)
                    && !matches!(parameter, 13 | 23 | 33)
                    && !offsets.contains(&((parameter - 13) % 10))
                {
                    assert!(
                        control.is_none(),
                        "unexpected control on {page}: {parameter}"
                    );
                    continue;
                }
                *seen = true;
                let control = control.expect("shared control");
                // Compact selectors have a 12 px face in a 14 px layout slot.
                // Numeric fields keep their full 18 px drag target.
                let (width, height) = match parameter {
                    43..=45 => (31., 14.),
                    1 => (230., 30.),
                    13..=15 | 23..=25 | 33..=35 => (64., 12.),
                    3 | 16 | 19 | 26 | 29 | 36 | 39 => (
                        hex_widgets::COMPACT_DIAL_WIDTH,
                        hex_widgets::COMPACT_DIAL_HEIGHT,
                    ),
                    _ => (60., 18.),
                };
                assert!(
                    control.size.width >= px(width) && control.size.height >= px(height),
                    "undersized parameter {parameter}: {control:?}"
                );
                occupied.push(control);
            }
            for (i, a) in occupied.iter().enumerate() {
                assert!(a.left() >= body.left() && a.top() >= body.top());
                assert!(a.right() <= body.right() && a.bottom() <= body.bottom());
                for b in &occupied[..i] {
                    assert!(
                        a.right() <= b.left()
                            || b.right() <= a.left()
                            || a.bottom() <= b.top()
                            || b.bottom() <= a.top(),
                        "overlap between {a:?} and {b:?}"
                    );
                }
            }
        }
        assert!(seen.into_iter().all(|visible| visible));
    };
    check_panel(&mut visual, device);
    editor.update(cx, |view, cx| {
        view.session_grid.focused_return = Some(return_track);
        cx.notify();
    });
    visual.run_until_parked();
    let return_card = visual
        .debug_bounds(Box::leak(
            format!("effect-device-{}", return_device.value()).into_boxed_str(),
        ))
        .expect("return card");

    assert_eq!(return_card.size, card.size);
    check_panel(&mut visual, return_device);
}
