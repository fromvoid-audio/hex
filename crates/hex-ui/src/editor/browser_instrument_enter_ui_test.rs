//! Actual instrument browser key dispatch and canonical Service completion.
use super::*;
use crate::editor::test_environment::Environment;

fn instrument_environment() -> Arc<Environment> {
    let environment = Environment::new().unwrap();
    std::fs::create_dir(environment.root().join("samples")).unwrap();
    environment
}

fn instrument_enter_worker_window(
    cx: &mut TestAppContext,
    directory: &Arc<Environment>,
) -> (
    gpui::AnyWindowHandle,
    gpui::Entity<EditorView>,
    Arc<hex_project::Project>,
) {
    use hex_session::service::{Request, Service};
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    let next = || {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            if let Ok(event) = service.try_event() {
                assert!(event.error.is_none(), "{:?}", event.error);
                break event;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "instrument worker event"
            );
            std::thread::yield_now();
        }
    };
    next();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "existing".into(),
            },
        )))
        .unwrap();
    let state = next().state;
    let original = Arc::clone(&state.project);
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_environment(
                    window,
                    cx,
                    service,
                    Arc::clone(directory),
                )
            });
            editor.update(cx, |view, cx| {
                view.selected_track = Some(state.project.tracks()[0].id());
                view.state = Some(state);
                view.browser.section = BrowserSection::Instruments;
                cx.notify();
            });
            editor
        })
        .unwrap();
    (handle, editor, original)
}

fn pump_instrument_enter(
    editor: &gpui::Entity<EditorView>,
    visual: &mut VisualTestContext,
    tracks: usize,
) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        editor.update(visual, |view, cx| {
            view.tick(cx);
            cx.notify();
        });
        visual.run_until_parked();
        if editor.read_with(visual, |view, _| {
            view.worker_requests_pending == 0
                && view
                    .state
                    .as_ref()
                    .is_some_and(|state| state.project.tracks().len() == tracks)
        }) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "instrument Enter actual worker completion"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

#[gpui::test]
fn browser_instrument_enter_reveals_the_session_append_on_a_full_page(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let directory = instrument_environment();
    let (handle, editor, _) = instrument_enter_worker_window(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(gpui::px(960.0), gpui::px(840.0)));
    editor.update(&mut visual, |view, cx| {
        view.set_mode(crate::editor::EditorMode::Session);
        cx.notify();
    });
    visual.run_until_parked();
    // Keep the instrument browser visible and fill the actual Console page.
    let columns = editor.read_with(&visual, |view, _| view.session_grid.visible_columns);
    assert!(columns > 0);
    for index in 1..columns {
        editor.update(&mut visual, |view, _| {
            assert!(
                view.enqueue(hex_session::service::Request::Edit(Command::from(
                    hex_project::TrackCommand::AddTrack {
                        name: format!("existing {index}"),
                    }
                )))
            );
        });
        pump_instrument_enter(&editor, &mut visual, index + 1);
    }
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.session_grid.track_start, 0);
        assert_eq!(
            view.state.as_ref().unwrap().project.tracks().len(),
            view.session_grid.visible_columns
        );
    });
    let source = visual
        .debug_bounds("browser-device-instrument-hex.instrument.operator")
        .unwrap()
        .center();
    visual.simulate_click(source, gpui::Modifiers::default());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let proposed = visual
        .debug_bounds("session-pending-device-track")
        .expect("append reveals its loading column");
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.tracks().len(), columns)
    });
    pump_instrument_enter(&editor, &mut visual, columns + 1);
    let born = editor.read_with(&visual, |view, _| {
        let appended = &view.state.as_ref().unwrap().project.tracks()[columns];
        assert_eq!(view.selected_track, Some(appended.id()));
        assert!(appended.instrument().is_some());
        appended.id()
    });
    let selector = Box::leak(format!("session-track-{}", born.value()).into_boxed_str());
    assert_eq!(
        visual.debug_bounds(selector).unwrap().left(),
        proposed.left()
    );
    assert!(
        visual
            .debug_bounds("session-pending-device-track")
            .is_none()
    );
}

#[gpui::test]
fn browser_instrument_enter_uses_selected_registered_state_and_single_worker_undo(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let directory = instrument_environment();
    hex_preferences::save_track_defaults(
        &directory.root().join("config/track-defaults.json"),
        hex_preferences::TrackDefaults::new(0.5).unwrap(),
    )
    .unwrap();
    let (handle, editor, original) = instrument_enter_worker_window(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    for (kind, name) in [
        ("hex.instrument.operator", "vector"),
        ("hex.instrument.sine", "sine"),
    ] {
        visual.run_until_parked();
        let selector = Box::leak(format!("browser-device-instrument-{kind}").into_boxed_str());
        let bounds = visual
            .debug_bounds(selector)
            .expect("actual registered instrument row");
        let point = gpui::point(
            bounds.origin.x + bounds.size.width / 2.0,
            bounds.origin.y + bounds.size.height / 2.0,
        );
        visual.simulate_mouse_down(point, gpui::MouseButton::Left, gpui::Modifiers::default());
        visual.simulate_mouse_up(point, gpui::MouseButton::Left, gpui::Modifiers::default());
        visual.simulate_keystrokes("enter");
        assert!(
            visual
                .debug_bounds("arrangement-pending-device-track")
                .is_some()
        );
        let expected = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Instrument,
            hex_lattice_contract::DeviceTypeId::new(kind).unwrap(),
        )
        .unwrap();
        editor.read_with(&visual, |view, _| {
            assert!(
                view.test_probes.last_enqueued_edit.is_none(),
                "UI must send identity, not construct a device edit"
            );
            assert_eq!(
                view.worker_requests_pending, 1,
                "actual key queued one typed worker request"
            );
            assert_eq!(
                view.state.as_ref().unwrap().project.tracks(),
                original.tracks()
            );
        });
        pump_instrument_enter(&editor, &mut visual, 2);
        assert!(
            visual
                .debug_bounds("arrangement-pending-device-track")
                .is_none()
        );
        let after = editor.read_with(&visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            let project = &view.state.as_ref().unwrap().project;
            assert_eq!(project.tracks()[0], original.tracks()[0]);
            let added = &project.tracks()[1];
            assert_eq!(added.name(), name);
            assert!(added.name_is_automatic());
            assert_eq!(added.gain(), 0.5);
            assert_eq!(added.ordered_device_chain().count(), 1);
            assert_eq!(added.instrument().unwrap().state(), &expected);
            assert_eq!(
                view.selected_track,
                Some(added.id()),
                "retain existing created-track selection policy"
            );
            Arc::clone(project)
        });
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(hex_session::service::Request::Undo))
        });
        pump_instrument_enter(&editor, &mut visual, 1);
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.state.as_ref().unwrap().project.tracks(),
                original.tracks()
            )
        });
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(hex_session::service::Request::Redo))
        });
        pump_instrument_enter(&editor, &mut visual, 2);
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.state.as_ref().unwrap().project.as_ref(),
                after.as_ref()
            )
        });
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(hex_session::service::Request::Undo))
        });
        pump_instrument_enter(&editor, &mut visual, 1);
    }
}

#[gpui::test]
fn browser_instrument_enter_refuses_absent_stale_and_invalid_selection_without_queue(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let directory = instrument_environment();
    let (handle, editor, original) = instrument_enter_worker_window(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    for case in 0..6 {
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                let class = hex_engine::NativeDeviceClass::Instrument;
                let mut entry = hex_engine::native_device_catalog_for_class(class)
                    .unwrap()
                    .into_iter()
                    .next()
                    .unwrap();
                let mut selected_class = class;
                view.browser.results_focused = true;
                view.browser.selected_index = 0;
                view.test_probes.last_enqueued_edit = None;
                view.error = None;
                match case {
                    0 => view.browser.results_focused = false,
                    1 => view.browser.selected_index = usize::MAX,
                    2 => {}
                    3 => selected_class = hex_engine::NativeDeviceClass::Effect,
                    4 => {
                        entry.type_id =
                            hex_lattice_contract::DeviceTypeId::from_static("missing.instrument")
                    }
                    5 => {
                        entry.type_id =
                            hex_lattice_contract::DeviceTypeId::from_static("hex.utility")
                    }
                    _ => unreachable!(),
                }
                view.browser.device_catalog = Some(if case == 2 {
                    Err("catalog unavailable".into())
                } else {
                    Ok(vec![(selected_class, entry)])
                });
                view.browser.results_focus.focus(window);
                cx.notify();
            })
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("enter");
        editor.read_with(&visual, |view, _| {
            assert!(
                view.test_probes.last_enqueued_edit.is_none(),
                "case{case} must refuse before queue"
            );
            assert_eq!(view.worker_requests_pending, 0);
            assert_eq!(
                view.state.as_ref().unwrap().project.as_ref(),
                original.as_ref()
            );
        });
        visual.run_until_parked();
    }
}

#[gpui::test]
fn browser_midi_append_chains_multiple_processors_up_to_limit(cx: &mut TestAppContext) {
    use hex_engine::NativeDeviceClass::MidiProcessor;
    let directory = instrument_environment();
    let (handle, editor, original) = instrument_enter_worker_window(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let track = original.tracks()[0].id();
    visual.run_until_parked();
    let (pitch_id, chord_id) = editor.update(&mut visual, |view, cx| {
        let visible = view.browser_visible_devices(cx);
        let midi_count = visible
            .iter()
            .filter(|(class, _)| *class == MidiProcessor)
            .count();
        assert_eq!(
            midi_count, 9,
            "all 9 native MIDI effects must surface in browser"
        );
        let pitch = visible
            .iter()
            .find(|(class, entry)| {
                *class == MidiProcessor && entry.type_id.as_str() == Ok("hex.midi.pitch")
            })
            .expect("pitch in browser")
            .1
            .type_id;
        let chord = visible
            .iter()
            .find(|(class, entry)| {
                *class == MidiProcessor && entry.type_id.as_str() == Ok("hex.midi.chord")
            })
            .expect("chord in browser")
            .1
            .type_id;
        let request = view
            .browser_device_append_request(track, MidiProcessor, pitch, cx)
            .unwrap();
        assert!(view.enqueue_catalog_device(request));
        (pitch, chord)
    });
    pump_instrument_enter(&editor, &mut visual, 1);
    editor.update(&mut visual, |view, cx| {
        let append = view
            .browser_device_append_request(track, MidiProcessor, chord_id, cx)
            .unwrap();
        assert!(view.enqueue_catalog_device(append));
    });
    pump_instrument_enter(&editor, &mut visual, 1);
    editor.read_with(&visual, |view, _| {
        let chain = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .midi_processors();
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0].state().type_id(), pitch_id);
        assert_eq!(chain[1].state().type_id(), chord_id);
    });
}
