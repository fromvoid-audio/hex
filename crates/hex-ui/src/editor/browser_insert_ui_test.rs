//! Real Enter routing into the canonical worker, using bounded private startup roots.
use super::*;
use crate::editor::browser::BrowserItemKey;
use gpui::size;
use hex_session::service::Request;

fn receive_worker(editor: &gpui::Entity<EditorView>, cx: &mut TestAppContext, initial: bool) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let done = editor.update(cx, |view, cx| {
            if view.tick(cx) {
                cx.notify();
            }
            if initial {
                view.state.is_some()
            } else {
                view.worker_requests_pending == 0
                    && view.pending_requests.is_empty()
                    && view.persistence.audio_batch.is_none()
                    && view.browser.pending_insertions.is_empty()
            }
        });
        if done {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "sample insertion worker timed out"
        );
        std::thread::yield_now();
    }
}

fn fixture(
    cx: &mut TestAppContext,
) -> (
    gpui::AnyWindowHandle,
    gpui::Entity<EditorView>,
    std::sync::Arc<crate::editor::test_environment::Environment>,
    std::path::PathBuf,
) {
    cx.update(crate::editor::bind_editor_keys);
    let directory = crate::editor::test_environment::Environment::new().unwrap();
    let samples = directory.root().join("samples");
    std::fs::create_dir_all(&samples).unwrap();
    let path = samples.join("Loop.WAV");
    std::fs::write(&path, mono_pcm_wav(24)).unwrap();
    let handle = *cx.add_window(|_, _| Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_environment(
                    window,
                    cx,
                    Service::new(48_000, 32, 8_000_000).unwrap(),
                    std::sync::Arc::clone(&directory),
                )
            })
        })
        .unwrap();
    editor.read_with(cx, |view, _| {
        assert!(std::sync::Arc::ptr_eq(&directory, &view.test_environment));
        for (actual, name) in [
            (view.browser.test_preferences_path(), "browser.json"),
            (
                view.settings.recent_projects.test_path(),
                "recent-projects.json",
            ),
            (view.settings.theme.test_path(), "theme.json"),
            (
                view.settings.project_directory.test_path(),
                "project-directory.json",
            ),
        ] {
            assert_eq!(actual, directory.root().join("config").join(name));
        }
        assert_eq!(view.browser.directory, samples);
        assert_eq!(view.browser.places, vec![samples.clone()]);
        assert_eq!(view.sample_roots(), vec![samples.clone()]);
    });
    receive_worker(&editor, cx, true);
    for name in ["selected", "other"] {
        editor.update(cx, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::AddTrack { name: name.into() }
            ))))
        });
        receive_worker(&editor, cx, false);
    }
    editor.update(cx, |view, cx| {
        view.browser.auto_audition = false;
        view.select_browser_source(BrowserSection::Place(samples), cx);
    });
    (handle, editor, directory, path)
}

#[gpui::test]
fn browser_insert_no_selected_track_refuses_without_new_track(cx: &mut TestAppContext) {
    let (handle, editor, _directory, path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let row = visual.debug_bounds("browser-entry-0").unwrap();
    visual.simulate_click(row.center(), Modifiers::default());
    let before = editor.update(visual, |view, cx| {
        assert_eq!(view.browser_visible_entries(cx)[0].path, path);
        view.selected_track = None;
        view.state.as_ref().unwrap().clone()
    });
    visual.simulate_keystrokes("enter");
    receive_worker(&editor, cx, false);
    editor.read_with(cx, |view, _| {
        let after = view.state.as_ref().unwrap();
        assert_eq!(
            after.project.tracks().len(),
            before.project.tracks().len(),
            "Enter without selected track must not create a fallback track"
        );
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.project, before.project);
        assert!(
            view.error
                .as_deref()
                .is_some_and(|error| error.contains("select"))
        );
        assert!(
            view.pending_requests.is_empty() && view.audio_pub.pending_audio_commands.is_empty()
        );
    });
}

fn select_sample(
    editor: &gpui::Entity<EditorView>,
    visual: &mut VisualTestContext,
) -> hex_project::TrackId {
    visual.run_until_parked();
    let row = visual.debug_bounds("browser-entry-0").unwrap();
    visual.simulate_click(row.center(), Modifiers::default());
    editor.update(visual, |view, _| {
        let track = view.state.as_ref().unwrap().project.tracks()[0].id();
        view.selected_track = Some(track);
        track
    })
}

#[gpui::test]
fn enter_after_place_refresh_does_not_activate_a_different_kind_at_the_selected_path(
    cx: &mut TestAppContext,
) {
    use crate::editor::browser::tree::Disclosure;

    let (handle, editor, _directory, path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    select_sample(&editor, visual);
    let revision = editor.read_with(visual, |view, _| view.state.as_ref().unwrap().revision);

    for replacement in [EntryKind::Directory, EntryKind::WaveAudio] {
        assert!(editor.read_with(visual, |view, cx| {
            view.browser_selected_item(cx).is_some()
                && view
                    .browser_selected_entry(cx)
                    .is_some_and(|entry| entry.path == path && entry.kind != replacement)
        }));
        if replacement == EntryKind::Directory {
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
        } else {
            std::fs::remove_dir(&path).unwrap();
            std::fs::write(&path, mono_pcm_wav(24)).unwrap();
        }
        editor.update(visual, |view, cx| {
            view.request_browser_scan(view.browser.directory.clone(), cx);
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        receive_worker(&editor, visual, false);
        editor.read_with(visual, |view, cx| {
            assert_eq!(view.browser_visible_entries(cx)[0].kind, replacement);
            assert_eq!(view.browser.tree.disclosure(&path), Disclosure::Collapsed);
            assert_eq!(view.state.as_ref().unwrap().revision, revision);
            assert!(view.browser_selected_item(cx).is_none());
        });
        visual.simulate_keystrokes("down");
    }
}

#[gpui::test]
fn project_sample_drag_places_resident_asset_on_arrangement(cx: &mut TestAppContext) {
    let (handle, editor, _directory, path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1400.0), px(900.0)));
    let track = select_sample(&editor, visual);
    visual.simulate_keystrokes("enter");
    receive_worker(&editor, cx, false);
    let asset = editor.read_with(cx, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .assets()
            .next()
            .unwrap()
            .id()
    });
    let source = visual.debug_bounds("browser-project-samples").unwrap();
    visual.simulate_click(source.center(), Modifiers::default());
    visual.run_until_parked();
    let source = visual
        .debug_bounds("browser-project-sample-0")
        .unwrap()
        .center();
    let selector = Box::leak(format!("arrangement-lane-{}", track.value()).into_boxed_str());
    let lane = visual.debug_bounds(selector).unwrap();
    let target = gpui::point(
        lane.origin.x + lane.size.width * 0.7,
        lane.origin.y + lane.size.height / 2.0,
    );
    std::fs::remove_file(path).unwrap();
    visual.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        gpui::point(source.x + px(12.0), source.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        let drag = view
            .browser
            .active_audio_drag
            .as_ref()
            .expect("project sample drag");
        assert_eq!(drag.project_asset, Some(asset));
        assert!(drag.preview.get().is_some());
    });
    let before = visual
        .debug_bounds("clip-drop-preview")
        .expect("held preview");
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    let terminal = editor.update(&mut *visual, |view, cx| {
        assert!(view.browser.pending_sample_drop.is_some());
        let deadline = crate::test_wait::hang_deadline();
        loop {
            if let Ok(event) = view.service.try_event() {
                if event.request_complete {
                    assert!(event.error.is_none(), "{:?}", event.error);
                    cx.notify();
                    break event;
                }
                view.receive(event);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "project sample terminal"
            );
            std::thread::yield_now();
        }
    });
    for _ in 0..2 {
        visual.run_until_parked();
        assert_eq!(visual.debug_bounds("clip-drop-preview"), Some(before));
    }
    editor.update(&mut *visual, |view, cx| {
        view.receive(terminal);
        assert!(view.browser.pending_sample_drop.is_none());
        cx.notify();
    });
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.assets().count(), 1);
        let clips = project.track(track).unwrap().clips();
        assert_eq!(clips.len(), 2);
        assert!(clips.iter().all(|clip| clip.asset() == asset));
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    receive_worker(&editor, cx, false);
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .clips()
                .len(),
            1
        )
    });
}

#[gpui::test]
fn project_sample_history_resolves_asset_identity_after_rows_move(cx: &mut TestAppContext) {
    let (handle, editor, _directory, first) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let second = first.with_file_name("second.wav");
    std::fs::copy(&first, &second).unwrap();
    select_sample(&editor, visual);
    for path in [first, second] {
        editor.update(visual, |view, cx| view.insert_browser_audio(path, cx));
        receive_worker(&editor, visual, false);
    }
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::ProjectSamples, cx);
        let first = view.browser_item_at(0, cx).unwrap();
        let second = view.browser_item_at(1, cx).unwrap();
        for selected in [0, 1, usize::MAX] {
            view.browser.selected_index = selected;
            assert_eq!(view.browser_history_index(&first, cx), Some(0));
            assert_eq!(view.browser_history_index(&second, cx), Some(1));
            let state = view.state.as_ref().unwrap();
            for key in [&first, &second] {
                let BrowserItemKey::ProjectSample(_, _, asset) = key else {
                    panic!("expected project sample")
                };
                assert!(view.browser_project_sample_importable(state, *asset));
            }
        }
        view.browser.selected_index = 0;
        view.browser
            .search
            .update(cx, |input, cx| input.set_text("second", cx));
        assert_eq!(view.browser_history_index(&first, cx), None);
        assert_eq!(view.browser_history_index(&second, cx), Some(0));
        let BrowserItemKey::ProjectSample(generation, revision, asset) = second else {
            panic!("expected project sample");
        };
        for stale in [
            BrowserItemKey::ProjectSample(generation + 1, revision, asset),
            BrowserItemKey::ProjectSample(generation, revision + 1, asset),
        ] {
            assert_eq!(view.browser_history_index(&stale, cx), None);
        }
    });
}

#[gpui::test]
fn project_sample_search_keeps_case_insensitive_results_across_cached_repaints(
    cx: &mut TestAppContext,
) {
    use crate::editor::rendered_test_fixture::{audio_project, editor_window};

    let (project, _, _, _) = audio_project();
    let mut model = Editor::new(project, 1).unwrap();
    model
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "kit".into(),
            path: "ΟΣ Kit.WAV".into(),
            sample_rate: 48_000,
            frames: 24,
        }))
        .unwrap();
    let (_, editor) = editor_window(cx, model.project().clone(), Arc::default());
    editor.update(cx, |view, cx| {
        for (query, expected) in [
            ("tag:sample KIT", Some("ΟΣ Kit.WAV")),
            ("tag:preset KIT", None),
            ("KIT", Some("ΟΣ Kit.WAV")),
            ("kIt", Some("ΟΣ Kit.WAV")),
            ("ΟΣ", Some("ΟΣ Kit.WAV")),
            ("ος", Some("ΟΣ Kit.WAV")),
            ("οσ", None),
            ("MISSING", Some("missing.wav")),
        ] {
            view.browser
                .search
                .update(cx, |input, cx| input.set_text(query, cx));
            for _ in 0..2 {
                let rows = view.browser_project_samples(cx).unwrap();
                assert_eq!(rows.rows.len(), usize::from(expected.is_some()));
                assert_eq!(
                    rows.rows.first().map(|sample| sample.name.as_str()),
                    expected
                );
            }
        }
    });
}

#[gpui::test]
fn project_sample_label_follows_the_selected_asset_when_rows_move(cx: &mut TestAppContext) {
    use crate::editor::rendered_test_fixture::{audio_project, editor_window};

    let (project, _, _, _) = audio_project();
    let first = project.assets().next().unwrap().id();
    let mut model = Editor::new(project, 1).unwrap();
    model
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "second".into(),
            path: "Zed.WAV".into(),
            sample_rate: 48_000,
            frames: 24,
        }))
        .unwrap();
    let project = model.project();
    let (_, alternate) = editor_window(
        cx,
        project.clone().with_offline_assets([first]).unwrap(),
        Arc::default(),
    );
    let replacement = alternate.read_with(cx, |view, _| view.state.clone().unwrap());
    let (_, editor) = editor_window(cx, project.clone(), Arc::default());
    editor.update(cx, |view, cx| {
        let initial = view.state.clone().unwrap();
        assert_eq!(initial.revision, replacement.revision);
        for (steps, before, after) in [
            (1, "missing.wav", "no item selected"),
            (2, "Zed.WAV", "Zed.WAV"),
        ] {
            view.state = Some(initial.clone());
            view.select_browser_source(BrowserSection::ProjectSamples, cx);
            view.browser.auto_audition = false;
            assert!(!view.browser.results_focused);
            assert_eq!(
                crate::theme::text(view.browser_selected_label(cx)).as_ref(),
                "missing.wav"
            );
            for _ in 0..steps {
                view.move_browser_selection(true, cx);
            }
            assert_eq!(
                crate::theme::text(view.browser_selected_label(cx)).as_ref(),
                before
            );
            view.state = Some(replacement.clone());
            assert_eq!(view.browser_project_samples(cx).unwrap().rows.len(), 1);
            assert_eq!(
                crate::theme::text(view.browser_selected_label(cx)).as_ref(),
                after
            );
        }
    });
}

#[gpui::test]
fn project_sample_rows_and_audition_recheck_a_replaced_snapshot_at_the_same_revision(
    cx: &mut TestAppContext,
) {
    use crate::editor::device_panel::tests::receive_service_event;
    use crate::editor::rendered_test_fixture::editor_window;

    let _serial = hex_audio::worker_fixture::serial_output();
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let directory = PreferencesTestDirectory::new();
    let path = directory.0.join("online.wav");
    std::fs::write(&path, mono_pcm_wav(24)).unwrap();
    let service = Service::new(48_000, 8, 128).unwrap();
    receive_service_event(&service);
    service.submit(Request::Import(path)).unwrap();
    let imported = receive_service_event(&service);
    assert!(imported.error.is_none(), "{:?}", imported.error);
    let initial = imported.state;
    let id = initial.project.assets().next().unwrap().id();
    let offline = (*initial.project)
        .clone()
        .with_offline_assets([id])
        .unwrap();
    let (_, editor) = editor_window(cx, offline, Arc::default());
    let (selected, replacement) = editor.update(cx, |view, cx| {
        let replacement = view.state.replace(Arc::clone(&initial)).unwrap();
        assert_eq!(initial.revision, replacement.revision);
        assert!(replacement.project.asset_offline(id));
        view.audio = Some(crate::editor_backend::EditorAudio {
            control: output.take_client().unwrap(),
            sample_rate: 48_000,
            label: "test output".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.select_browser_source(BrowserSection::ProjectSamples, cx);
        let selected = view.browser_item_at(0, cx).unwrap();
        view.browser.auto_audition = true;
        view.browser.results_focused = true;
        view.select_project_sample(Some(selected.clone()), cx);
        assert!(view.browser_project_sample_importable(&initial, id));
        assert!(!view.browser_project_sample_importable(&replacement, id));
        (selected, replacement)
    });
    cx.run_until_parked();
    let mut frames = [[0.0; 2]; 2];
    backend.render(&mut frames).unwrap();
    assert_eq!(
        frames,
        [[4_000.0 / 32_768.0 * 10_f32.powf(-12.0 / 20.0); 2]; 2]
    );
    editor.update(cx, |view, cx| {
        view.poll_browser_sample_playback();
        assert_eq!(
            view.browser.playback_phase,
            hex_audio::sample_preview::Phase::Playing
        );
        view.state = Some(replacement);
        assert!(view.browser_item_at(0, cx).is_none());
        assert_eq!(view.browser_history_index(&selected, cx), None);
        view.poll_browser_sample_playback();
    });
    backend.render(&mut frames).unwrap();
    assert_eq!(frames, [[0.0; 2]; 2], "offline source continued playing");
    editor.update(cx, |view, cx| {
        let offline = view.state.replace(initial);
        assert_eq!(view.browser_item_at(0, cx).as_ref(), Some(&selected));
        view.play_browser_project_sample_from(&selected, 0.0, cx);
        assert_eq!(
            view.browser.playback_phase,
            hex_audio::sample_preview::Phase::Preparing
        );
        // Replace the source before the resident preparation can publish.
        view.state = offline;
    });
    cx.run_until_parked();
    backend.render(&mut frames).unwrap();
    editor.update(cx, |view, _| {
        assert!(view.browser.playback_output.is_none());
        view.audio.take().unwrap().control.close();
    });
    backend.close();
    assert_eq!(
        frames, [[0.0; 2]; 2],
        "late preparation replayed offline audio"
    );
}

#[gpui::test]
fn project_sample_placement_retires_worker_seek_before_edit_response(cx: &mut TestAppContext) {
    use std::sync::{Arc, atomic::Ordering::Acquire};

    let mut fixture = crate::editor::worker_ui_fixture::open(cx, vec![]);
    let path = fixture.editor.read_with(cx, |view, _| {
        view.test_environment.root().join("seek-source.wav")
    });
    std::fs::write(&path, mono_pcm_wav(24)).unwrap();
    fixture.editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::Import(path)));
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let ready = fixture.editor.update(cx, |view, cx| {
            view.tick(cx);
            let state = view.state.as_ref().unwrap();
            assert!(view.error.is_none(), "{:?}", view.error);
            state.project.assets().next().is_some()
                && view.audio_pub.applied_project_revision == Some(state.revision)
                && view.worker_requests_pending == 0
        });
        if ready {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "import was not applied"
        );
        std::thread::yield_now();
    }
    fixture.editor.update(cx, |view, _| {
        let control = &mut view.audio.as_mut().unwrap().control;
        let token = control.preview_request().unwrap();
        control
            .preview_publish(
                token,
                hex_engine::Audio::new(48_000, vec![[0.25; 2]; 64]).unwrap(),
            )
            .unwrap();
        view.browser.playback_output = Some((control.output_identity().unwrap(), token));
    });
    let mut frames = [[0.0; 2]; 2];
    fixture.backend.render(&mut frames).unwrap();
    assert_eq!(frames, [[0.25; 2]; 2]);
    let cancelled_before_response = fixture.editor.update(cx, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let revision = state.revision;
        let asset = state.project.assets().next().unwrap().id();
        view.selected_track = Some(state.project.tracks()[0].id());
        view.request_history_playback(16);
        let pending = view
            .audio_pub
            .prepared_seek
            .as_ref()
            .expect("worker seek admitted");
        let cancelled = Arc::clone(&pending.worker_cancel);
        assert!(!cancelled.load(Acquire));
        assert!(view.poll_browser_sample_playback());
        assert_eq!(view.status.as_str(), "sample preview playing");
        view.insert_browser_project_sample(view.project_generation, revision, asset, cx);
        assert!(view.browser.insertion_flight.is_some(), "{:?}", view.error);
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
        assert!(view.browser.playback_output.is_none());
        assert_eq!(view.status.as_str(), "sample preview stopped");
        cancelled.load(Acquire)
    });
    fixture.backend.render(&mut frames).unwrap();
    assert_eq!(frames, [[0.0; 2]; 2]);
    fixture.finish(cx);
    assert!(
        cancelled_before_response,
        "placement left the preceding seek live"
    );
}

#[gpui::test]
fn project_sample_audition_uses_resident_audio_after_a_device_comparison(cx: &mut TestAppContext) {
    use hex_project::{DeviceComparisonAction, DeviceVariant, TrackDeviceSlot};

    let _serial = hex_audio::worker_fixture::serial_output();
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let (handle, editor, _directory, path) = fixture(cx);
    cx.run_until_parked();
    for request in [
        Request::Import(path),
        Request::Edit(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "comparison".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_project::default_instrument_state().unwrap(),
            },
        )),
    ] {
        editor.update(cx, |view, _| {
            assert!(view.enqueue(request), "{:?}", view.error)
        });
        receive_worker(&editor, cx, false);
    }
    let previous = editor.update(cx, |view, _| {
        let state = view.state.clone().unwrap();
        let device = state.project.tracks().last().unwrap().instrument().unwrap();
        assert!(view.enqueue(Request::CompareDevice {
            owner: hex_session::service::preset::Owner {
                project_generation: view.project_generation,
                revision: state.revision,
                device: device.id(),
                class: hex_engine::NativeDeviceClass::Instrument,
                type_id: device.state().type_id(),
            },
            expected: DeviceVariant::A,
            action: DeviceComparisonAction::Switch,
        }));
        state
    });
    receive_worker(&editor, cx, false);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    editor.update(visual, |view, cx| {
        let state = view.state.as_ref().unwrap();
        assert!(state.comparison_audio.as_ref().unwrap().follows(
            &previous,
            state,
            view.project_generation
        ));
        view.audio = Some(crate::editor_backend::EditorAudio {
            control: output.take_client().unwrap(),
            sample_rate: 48_000,
            label: "test output".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.select_browser_source(BrowserSection::ProjectSamples, cx);
        view.browser.auto_audition = true;
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        !visual
            .rendered_monochrome_colors("browser-project-sample-icon-0")
            .is_empty()
    );
    let row = visual.debug_bounds("browser-project-sample-0").unwrap();
    visual.simulate_click(row.center(), Modifiers::default());
    visual.run_until_parked();
    let mut frames = [[0.0; 2]; 25];
    backend.render(&mut frames).unwrap();
    editor.update(visual, |view, cx| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let asset = previous.project.assets().next().unwrap().id();
        let stale =
            BrowserItemKey::ProjectSample(view.project_generation, previous.revision, asset);
        view.play_browser_project_sample_from(&stale, 0.0, cx);
        assert!(view.browser.playback_output.is_none());
        assert_eq!(
            view.error.as_deref(),
            Some("sample preview unavailable · current resident source required")
        );
        view.audio.take().unwrap().control.close();
    });
    backend.close();
    assert_eq!(
        frames[..24],
        [[4_000.0 / 32_768.0 * 10_f32.powf(-12.0 / 20.0); 2]; 24]
    );
    assert_eq!(frames[24], [0.0; 2]);
}

#[gpui::test]
fn project_sample_enter_reuses_asset_and_undoes_placement(cx: &mut TestAppContext) {
    let (handle, editor, _directory, path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1400.0), px(900.0)));
    let track = select_sample(&editor, visual);
    visual.simulate_keystrokes("enter");
    receive_worker(&editor, cx, false);
    let (asset, revision, generation) = editor.update(cx, |view, _| {
        let state = view.state.as_ref().unwrap();
        let asset = state.project.assets().next().unwrap().id();
        assert_eq!(state.project.assets().count(), 1);
        let revision = state.revision;
        let generation = view.project_generation;
        view.audio_pub.offline_cursor = 5_300;
        (asset, revision, generation)
    });
    editor.update(cx, |view, _| {
        view.set_auto_warp_imports_for_test(true);
        let captured = view.capture_audio_import_policy(Request::InsertProjectSample {
            project_generation: generation,
            revision,
            asset,
            destination: hex_session::import_batch::AudioBatchDestination::Track {
                track,
                start: 6_000,
            },
            new_track_gain: None,
            warp: hex_project::AudioImportWarp::Off,
            audition_timing: None,
        });
        assert!(matches!(
            captured,
            Ok(Request::InsertProjectSample {
                warp: hex_project::AudioImportWarp::Beats,
                ..
            })
        ));
        view.set_auto_warp_imports_for_test(false);
    });
    let source = visual.debug_bounds("browser-project-samples").unwrap();
    visual.simulate_click(source.center(), Modifiers::default());
    visual.run_until_parked();
    let search = visual.debug_bounds("browser-search").unwrap();
    visual.simulate_click(search.center(), Modifiers::default());
    visual.simulate_input("absent");
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser.section, BrowserSection::ProjectSamples);
        assert!(view.browser_project_samples(cx).unwrap().rows.is_empty());
    });
    visual.simulate_keystrokes("secondary-a");
    visual.simulate_input("Loop");
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser.section, BrowserSection::ProjectSamples);
        let list = view.browser_project_samples(cx).unwrap();
        let rows = &list.rows;
        assert_eq!(
            rows.len(),
            1,
            "project sample search should retain the asset"
        );
        assert_eq!(rows[0].name, "Loop.WAV");
        assert_eq!(rows[0].asset, asset);
    });
    let key = BrowserItemKey::ProjectSample(generation, revision, asset);
    let row = visual.debug_bounds("browser-project-sample-0").unwrap();
    visual.simulate_click(row.center(), Modifiers::default());
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser_selected_item(cx).as_ref(), Some(&key));
        assert!(view.project_sample_waveform(&key).is_some());
        assert_eq!(
            crate::theme::text(view.browser_selected_label(cx)).as_ref(),
            "Loop.WAV"
        );
    });
    for selector in ["browser-section-devices", "browser-history-back"] {
        let bounds = visual.debug_bounds(selector).unwrap();
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
    }
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser.section, BrowserSection::ProjectSamples);
        assert_eq!(view.browser_selected_item(cx).as_ref(), Some(&key));
    });
    let row = visual.debug_bounds("browser-project-sample-0").unwrap();
    visual.simulate_click(row.center(), Modifiers::default());
    visual
        .update(|window, cx| editor.update(cx, |view, cx| view.show_gain_lane(track, window, cx)));
    visual.run_until_parked();
    let plot = visual.debug_bounds("gain-lane-plot").unwrap().center();
    visual.simulate_mouse_down(plot, MouseButton::Left, Modifiers::default());
    assert!(editor.read_with(visual, |view, _| view.tracks.gain_lane.draft.is_some()));
    visual.update(|window, cx| editor.read(cx).browser.results_focus.focus(window));
    visual.simulate_keystrokes("enter");
    editor.update(&mut *visual, |view, cx| {
        assert_eq!(
            view.worker_requests_pending, 0,
            "Enter submitted an edit during the gain gesture"
        );
        assert!(
            view.error
                .as_deref()
                .is_some_and(|e| e.contains("gain point gesture")),
            "Enter admitted a project sample while the gain point was still local: {:?}",
            view.error
        );
        assert!(view.tracks.gain_lane.draft.is_some() && view.browser.insertion_flight.is_none());
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
        assert!(view.cancel_gain_draft(cx));
    });
    visual.simulate_mouse_up(plot, MouseButton::Left, Modifiers::default());
    visual.update(|window, cx| editor.read(cx).browser.results_focus.focus(window));
    // Placement owns the retained project asset and must not reopen the source path.
    std::fs::remove_file(&path).unwrap();
    visual.simulate_keystrokes("enter");
    receive_worker(&editor, cx, false);
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.assets().count(), 1);
        let clips = project.track(track).unwrap().clips();
        assert_eq!(clips.len(), 2);
        assert!(clips.iter().all(|clip| clip.asset() == asset));
        assert_eq!(clips[1].start(), 6_000);
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    receive_worker(&editor, cx, false);
    let before = editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser_selected_item(cx).as_ref(), Some(&key));
        view.state.as_ref().unwrap().clone()
    });
    visual.simulate_keystrokes("enter");
    receive_worker(&editor, cx, false);
    editor.read_with(cx, |view, _| {
        let after = view.state.as_ref().unwrap();
        assert_eq!(after.project, before.project);
        assert_eq!(after.revision, before.revision);
        assert!(
            view.error
                .as_deref()
                .is_some_and(|error| error.contains("project changed"))
        );
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    receive_worker(&editor, cx, false);
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .clips()
                .len(),
            2
        );
        assert_eq!(view.state.as_ref().unwrap().project.assets().count(), 1);
    });
}

#[gpui::test]
fn browser_insert_captures_selected_track_frame_native_path_and_atomic_overwrite(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _directory, path) = fixture(cx);
    // Leave a prefix longer than the 1/128-note overwrite minimum.
    std::fs::write(&path, mono_pcm_wav(4_800)).unwrap();
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let track = select_sample(&editor, visual);
    editor.update(visual, |view, _| {
        view.set_input_quantization(hex_project::InputQuantization::Off);
        view.audio_pub.offline_cursor = 100;
    });
    visual.simulate_keystrokes("enter");
    // No worker response/tick has been consumed. Changing UI selection/cursor must
    // not retarget the captured metadata even if the service has already decoded.
    editor.update(visual, |view, _| {
        assert_eq!(
            view.test_probes.last_enqueued_import_to_track,
            Some((path.clone(), track, 100, true))
        );
        view.selected_track = Some(view.state.as_ref().unwrap().project.tracks()[1].id());
        view.audio_pub.offline_cursor = 999;
    });
    receive_worker(&editor, cx, false);
    let before = editor.update(cx, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert_eq!(state.project.track(track).unwrap().clips()[0].start(), 100);
        assert!(state.project.tracks()[1].clips().is_empty());
        let clip = &state.project.track(track).unwrap().clips()[0];
        assert_eq!(
            state
                .project
                .assets()
                .find(|asset| asset.id() == clip.asset())
                .unwrap()
                .path(),
            path
        );
        view.selected_track = Some(track);
        view.audio_pub.offline_cursor = 2_500;
        state.project.clone()
    });
    visual.simulate_keystrokes("enter");
    receive_worker(&editor, cx, false);
    let after = editor.read_with(cx, |view, _| {
        let state = view.state.as_ref().unwrap();
        let clips = state.project.track(track).unwrap().clips();
        assert_eq!(clips.len(), 2);
        assert_eq!((clips[0].start(), clips[0].duration()), (100, 2_400));
        assert_eq!((clips[1].start(), clips[1].duration()), (2_500, 4_800));
        assert_eq!(clips[0].id(), before.track(track).unwrap().clips()[0].id());
        assert_eq!(state.project.tracks()[1], before.tracks()[1]);
        state.project.clone()
    });
    // One Undo restores the complete original source clip; Redo needs no file IO.
    std::fs::remove_file(&path).unwrap();
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    receive_worker(&editor, cx, false);
    editor.read_with(cx, |view, _| {
        let restored = &view.state.as_ref().unwrap().project;
        // Canonical Undo deliberately keeps ID allocation monotonic.
        assert_eq!(restored.tracks(), before.tracks());
        assert_eq!(
            restored.assets().collect::<Vec<_>>(),
            before.assets().collect::<Vec<_>>()
        );
        assert_eq!(restored.tempo_map(), before.tempo_map());
        assert_eq!(restored.meter_map(), before.meter_map());
        assert!(view.state.as_ref().unwrap().can_redo);
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    receive_worker(&editor, cx, false);
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, after)
    });
}

#[gpui::test]
fn browser_insert_quantized_toggle_uses_nearest_canonical_grid_and_snapshots_mode(
    cx: &mut TestAppContext,
) {
    use crate::editor::musical_time::SnapGrid;
    for (quantized, candidate, expected) in [
        (false, 25_000, 25_000),
        (true, 25_000, 24_000),
        (true, 37_000, 48_000),
    ] {
        let (handle, editor, _directory, _path) = fixture(cx);
        let visual = &mut VisualTestContext::from_window(handle, cx);
        let track = select_sample(&editor, visual);
        editor.update(visual, |view, cx| {
            view.set_input_quantization(hex_project::InputQuantization::Off);
            cx.notify();
        });
        if quantized {
            let toggle = visual.debug_bounds("browser-insert-grid").unwrap();
            visual.simulate_click(toggle.center(), Modifiers::default());
            select_sample(&editor, visual);
        }
        editor.update(visual, |view, _| {
            assert_eq!(
                view.recording.input_quantization != hex_project::InputQuantization::Off,
                quantized
            );
            view.timeline_nav.snap_grid = SnapGrid::Quarter;
            view.audio_pub.offline_cursor = candidate;
        });
        visual.simulate_keystrokes("enter");
        editor.update(visual, |view, _| {
            assert_eq!(
                view.test_probes
                    .last_enqueued_import_to_track
                    .as_ref()
                    .unwrap()
                    .2,
                expected
            );
            view.timeline_nav.snap_grid = SnapGrid::Off;
            view.recording.input_quantization = if !quantized {
                hex_project::InputQuantization::Adaptive
            } else {
                hex_project::InputQuantization::Off
            };
            view.audio_pub.offline_cursor = 123_456;
        });
        receive_worker(&editor, cx, false);
        editor.read_with(cx, |view, _| {
            assert_eq!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .clips()[0]
                    .start(),
                expected
            )
        });
    }
}

#[gpui::test]
fn browser_insert_adaptive_grid_uses_tempo_meter_and_current_viewport(cx: &mut TestAppContext) {
    use crate::editor::musical_time::SnapGrid;
    for zoom in [48_000, 1_500_000] {
        let (handle, editor, _directory, _path) = fixture(cx);
        for command in [
            Command::from(hex_project::TrackCommand::SetTempoPoint {
                beat: hex_project::BeatTime::ZERO,
                tempo: hex_project::Tempo::new(60_000_000).unwrap(),
            }),
            Command::from(hex_project::TrackCommand::SetMeterPoint {
                beat: hex_project::BeatTime::ZERO,
                meter: hex_project::Meter::new(3, 4).unwrap(),
            }),
        ] {
            editor.update(cx, |view, _| assert!(view.enqueue(Request::Edit(command))));
            receive_worker(&editor, cx, false);
        }
        let visual = &mut VisualTestContext::from_window(handle, cx);
        let track = select_sample(&editor, visual);
        let expected = editor.update(visual, |view, _| {
            view.recording.input_quantization = hex_project::InputQuantization::Adaptive;
            view.timeline_nav.snap_grid = SnapGrid::Adaptive;
            view.viewport = Some(crate::editor::Viewport {
                start: 0,
                length: zoom,
            });
            view.audio_pub.offline_cursor = 49_000;
            let state = view.state.as_ref().unwrap();
            let lane = view.timeline_caches.main_track_lane_bounds.unwrap();
            view.timeline_nav
                .snap_grid
                .snap_frame(
                    &state.project,
                    49_000,
                    view.visible_viewport(state.timeline_frames),
                    lane.width,
                )
                .unwrap()
        });
        assert_ne!(expected, 49_000);
        visual.simulate_keystrokes("enter");
        receive_worker(&editor, cx, false);
        editor.read_with(cx, |view, _| {
            assert_eq!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .clips()[0]
                    .start(),
                expected
            )
        });
    }
}

#[gpui::test]
fn browser_insert_refuses_stale_target_busy_session_grid_and_missing_file_atomically(
    cx: &mut TestAppContext,
) {
    use crate::editor::musical_time::SnapGrid;
    for refusal in 0..8 {
        let (handle, editor, _directory, path) = fixture(cx);
        let visual = &mut VisualTestContext::from_window(handle, cx);
        let track = select_sample(&editor, visual);
        if refusal == 0 {
            editor.update(visual, |view, _| {
                assert!(view.enqueue(Request::Edit(Command::from(
                    hex_project::TrackCommand::RemoveTrack(track)
                ))))
            });
            receive_worker(&editor, cx, false);
        }
        let before = editor.update(visual, |view, _| {
            let before = view.state.as_ref().unwrap().clone();
            match refusal {
                0 => view.selected_track = Some(track),
                1 => view.selected_track = None,
                2 => view.persistence.opening_project = true,
                3 => view.mode = crate::editor::EditorMode::Session,
                4 => {
                    view.recording.input_quantization = hex_project::InputQuantization::Adaptive;
                    view.timeline_nav.snap_grid = SnapGrid::Off;
                }
                5 => {
                    view.recording.input_quantization = hex_project::InputQuantization::Adaptive;
                    view.timeline_caches.drag_layout_generation =
                        view.timeline_caches.drag_layout_generation.wrapping_add(1);
                }
                6 => std::fs::remove_file(&path).unwrap(),
                7 => view.project_generation = view.project_generation.wrapping_add(1),
                _ => unreachable!(),
            }
            before
        });
        visual.simulate_keystrokes("enter");
        if refusal == 2 {
            // The loading overlay consumes Enter. Also exercise the insertion
            // guard directly in case an activation was already dispatched.
            editor.update(visual, |view, cx| {
                assert!(view.project_loading());
                assert_eq!(view.worker_requests_pending, 0);
                assert!(view.pending_requests.is_empty());
                view.insert_browser_audio(path.clone(), cx);
                assert_eq!(
                    view.error.as_deref(),
                    Some("sample insertion refused · arrangement is busy")
                );
            });
        }
        receive_worker(&editor, cx, false);
        editor.read_with(cx, |view, _| {
            assert_eq!(
                view.state.as_ref().unwrap().project,
                before.project,
                "refusal {refusal}"
            );
            assert_eq!(
                view.state.as_ref().unwrap().revision,
                before.revision,
                "refusal {refusal}"
            );
            assert!(view.error.is_some(), "refusal {refusal}");
        });
    }
}

#[gpui::test]
fn enter_after_deselecting_a_project_keeps_the_current_document(cx: &mut TestAppContext) {
    check_filesystem_activation_after_escape(cx, hex_library::EntryKind::Project);
}

#[gpui::test]
fn enter_after_deselecting_a_folder_keeps_it_collapsed(cx: &mut TestAppContext) {
    check_filesystem_activation_after_escape(cx, hex_library::EntryKind::Directory);
}

fn check_filesystem_activation_after_escape(cx: &mut TestAppContext, kind: hex_library::EntryKind) {
    use crate::editor::browser::tree::Disclosure;

    let (handle, editor, directory, _wave) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let place = directory.root().join("samples");
    let path = if kind == hex_library::EntryKind::Project {
        let path = place.join("A.hex");
        let project = hex_project::Project::new(48_000).unwrap();
        hex_storage::save_new(&path, &project).unwrap();
        path
    } else {
        let path = place.join("Drums");
        std::fs::create_dir(&path).unwrap();
        path
    };
    visual.run_until_parked();
    let listing = hex_library::scan_directory(&place).unwrap();
    editor.update(visual, |view, cx| {
        view.browser.section = BrowserSection::Projects;
        view.browser.directory = place;
        view.browser.listing = Some(listing);
        view.browser.samples.invalidate_listing();
        assert_eq!(view.browser_visible_entries(cx)[0].path, path);
        cx.notify();
    });
    visual.run_until_parked();
    let row = visual.debug_bounds("browser-entry-0").unwrap();
    visual.simulate_click(row.center(), Modifiers::default());
    visual.simulate_keystrokes("escape");
    editor.read_with(visual, |view, cx| {
        assert!(view.browser_selected_item(cx).is_none())
    });
    visual.update(|window, cx| {
        let v = editor.read(cx);
        assert!(v.browser.results_focus.is_focused(window));
        assert_eq!(v.browser_visible_entries(cx)[0].path, path);
    });
    visual.simulate_keystrokes("enter");
    editor.read_with(visual, |view, _| {
        assert!(
            !view.persistence.opening_project
                && !view.persistence.close_prompt_open
                && !view.persistence.project_open.busy(),
            "project action started: {} {:?}",
            view.status,
            view.error
        );
        assert_ne!(
            view.state.as_ref().unwrap().document_path.as_ref(),
            Some(&path)
        );
        assert!(view.persistence.pending_open_path.is_none());
        assert_eq!(view.browser.tree.disclosure(&path), Disclosure::Collapsed);
    });
    visual.simulate_keystrokes("down");
    editor.read_with(visual, |view, cx| {
        assert_eq!(
            view.browser_selected_item(cx),
            Some(BrowserItemKey::Entry(path.clone(), kind))
        )
    });
    visual.simulate_keystrokes("enter");
    editor.read_with(visual, |view, _| {
        if kind == hex_library::EntryKind::Project {
            assert!(
                view.persistence.pending_open_path.as_ref() == Some(&path)
                    || view.persistence.project_open.busy()
            );
        } else {
            assert!(matches!(
                view.browser.tree.disclosure(&path),
                Disclosure::Expanded | Disclosure::Loading
            ));
        }
    });
}

#[gpui::test]
fn browser_insert_enter_after_escape_requires_a_new_sample_selection(cx: &mut TestAppContext) {
    let (handle, editor, _directory, path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let track = select_sample(&editor, visual);
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    visual.update(|window, cx| {
        let view = editor.read(cx);
        assert!(view.browser.results_focus.is_focused(window));
        assert!(view.browser_selected_item(cx).is_none());
        assert_eq!(view.browser_visible_entries(cx)[0].path, path);
    });
    let before = editor.read_with(visual, |view, _| view.state.as_ref().unwrap().clone());
    visual.simulate_keystrokes("enter");
    receive_worker(&editor, cx, false);
    editor.read_with(cx, |view, _| {
        let after = view.state.as_ref().unwrap();
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.project, before.project);
        assert!(view.test_probes.last_enqueued_import_to_track.is_none());
        assert!(view.browser.pending_insertions.is_empty());
    });
    assert_eq!(select_sample(&editor, visual), track);
    visual.simulate_keystrokes("enter");
    receive_worker(&editor, cx, false);
    editor.read_with(cx, |view, _| {
        let after = view.state.as_ref().unwrap();
        let clips = after.project.track(track).unwrap().clips();
        assert_eq!(clips.len(), 1);
        assert_eq!(after.project.asset(clips[0].asset()).unwrap().path(), path);
    });
}

#[gpui::test]
fn browser_insert_enter_in_query_cannot_enqueue_sample_or_commit_ime(cx: &mut TestAppContext) {
    let (handle, editor, _directory, _path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    select_sample(&editor, visual);
    visual.simulate_keystrokes("secondary-f");
    visual.simulate_input("Loop");
    visual.run_until_parked();
    let before = editor.read_with(visual, |view, cx| {
        assert!(
            view.browser_visible_entries(cx)
                .iter()
                .any(|entry| entry.kind == hex_library::EntryKind::WaveAudio)
        );
        view.state.as_ref().unwrap().clone()
    });
    visual.simulate_keystrokes("enter");
    receive_worker(&editor, cx, false);
    editor.read_with(cx, |view, _| {
        assert!(view.test_probes.last_enqueued_import_to_track.is_none())
    });
    use gpui::EntityInputHandler;
    visual.update(|window, cx| {
        let input = editor.read(cx).browser.search.clone();
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(Some(0..4), "Loop", Some(1..1), window, cx);
            assert_eq!(input.marked_text_range(window, cx), Some(0..4));
        });
    });
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        assert!(
            view.browser_visible_entries(cx)
                .iter()
                .any(|entry| entry.kind == hex_library::EntryKind::WaveAudio)
        )
    });
    visual.simulate_keystrokes("enter");
    visual.update(|window, cx| {
        let input = editor.read(cx).browser.search.clone();
        input.update(cx, |input, cx| {
            assert_eq!(input.marked_text_range(window, cx), Some(0..4))
        });
    });
    receive_worker(&editor, cx, false);
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, before.project);
        assert_eq!(view.state.as_ref().unwrap().revision, before.revision);
        assert!(view.test_probes.last_enqueued_import_to_track.is_none());
    });
}

#[gpui::test]
fn browser_insert_all_disabled_densities_refuse_actual_enter(cx: &mut TestAppContext) {
    use crate::editor::musical_time::{AdaptiveGridDensity, SnapGrid};
    let (handle, editor, _directory, _path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    select_sample(&editor, visual);
    let before = editor.read_with(visual, |view, _| view.state.as_ref().unwrap().clone());
    for grid in
        std::iter::once(SnapGrid::Off).chain(AdaptiveGridDensity::ALL.map(SnapGrid::OffDensity))
    {
        editor.update(visual, |view, _| {
            view.recording.input_quantization = hex_project::InputQuantization::Adaptive;
            view.timeline_nav.snap_grid = grid;
            view.audio_pub.offline_cursor = 25_000;
            view.error = None;
        });
        visual.simulate_keystrokes("enter");
        editor.read_with(visual, |view, _| {
            assert!(
                view.error
                    .as_deref()
                    .is_some_and(|error| error.contains("enable the arrangement grid")),
                "{grid:?} must visibly refuse"
            );
            assert_eq!(view.worker_requests_pending, 0, "{grid:?}");
            assert!(
                view.pending_requests.is_empty()
                    && view.audio_pub.pending_audio_commands.is_empty()
            );
            assert!(
                view.persistence.audio_batch.is_none()
                    && view.test_probes.last_enqueued_import_to_track.is_none()
            );
            let state = view.state.as_ref().unwrap();
            assert_eq!(state.project, before.project);
            assert_eq!(
                (
                    state.revision,
                    state.can_undo,
                    state.can_redo,
                    state.unsaved
                ),
                (
                    before.revision,
                    before.can_undo,
                    before.can_redo,
                    before.unsaved
                )
            );
            assert_eq!(view.timeline_nav.snap_grid, grid);
        });
        eprintln!("ACTUAL_DISABLED_GRID_REFUSAL {grid:?}");
    }
}

#[gpui::test]
fn browser_insert_active_densities_snap_and_disabled_unquantized_keeps_frame(
    cx: &mut TestAppContext,
) {
    use crate::editor::musical_time::{AdaptiveGridDensity, SnapGrid};
    let (handle, editor, _directory, path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let track = select_sample(&editor, visual);
    for density in AdaptiveGridDensity::ALL {
        for quantized in [true, false] {
            let expected = editor.update(visual, |view, _| {
                view.recording.input_quantization = if quantized {
                    hex_project::InputQuantization::Adaptive
                } else {
                    hex_project::InputQuantization::Off
                };
                view.timeline_nav.snap_grid = if quantized {
                    SnapGrid::AdaptiveDensity(density)
                } else {
                    SnapGrid::OffDensity(density)
                };
                view.audio_pub.offline_cursor = 25_000;
                assert!(
                    view.state
                        .as_ref()
                        .unwrap()
                        .project
                        .track(track)
                        .unwrap()
                        .clips()
                        .is_empty()
                );
                if quantized {
                    let state = view.state.as_ref().unwrap();
                    let lane = view.timeline_caches.main_track_lane_bounds.unwrap();
                    let expected = view
                        .timeline_nav
                        .snap_grid
                        .snap_frame(
                            &state.project,
                            25_000,
                            view.visible_viewport(state.timeline_frames),
                            lane.width,
                        )
                        .unwrap();
                    assert_ne!(expected, 25_000, "actual nearest-grid control must snap");
                    expected
                } else {
                    25_000
                }
            });
            visual.simulate_keystrokes("enter");
            editor.read_with(visual, |view, _| {
                assert_eq!(
                    view.test_probes.last_enqueued_import_to_track,
                    Some((path.clone(), track, expected, true))
                );
            });
            receive_worker(&editor, cx, false);
            editor.read_with(cx, |view, _| {
                let clips = view
                    .state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .clips();
                assert_eq!(clips.len(), 1);
                assert_eq!((clips[0].start(), clips[0].duration()), (expected, 24));
                assert!(view.error.is_none());
            });
            editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
            receive_worker(&editor, cx, false);
            editor.read_with(cx, |view, _| {
                assert!(
                    view.state
                        .as_ref()
                        .unwrap()
                        .project
                        .track(track)
                        .unwrap()
                        .clips()
                        .is_empty()
                );
                assert_eq!(view.worker_requests_pending, 0);
                assert!(view.pending_requests.is_empty() && view.persistence.audio_batch.is_none());
            });
            eprintln!("ACTUAL_DENSITY_INPUT {density:?} quantized={quantized} frame={expected}");
        }
    }
}

#[gpui::test]
fn input_quantization_menu_controls_fixed_browser_insertion_and_freezes_pending_policy(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _directory, _path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(visual, |view, cx| {
        view.set_input_quantization(hex_project::InputQuantization::Adaptive);
        cx.notify();
    });
    for width in [880.0, 1_000.0, 1_280.0] {
        visual.simulate_resize(gpui::size(gpui::px(width), gpui::px(540.0)));
        visual.run_until_parked();
        for id in ["input-quantization", "arrange-zoom-back"] {
            let bounds = visual.debug_bounds(id).unwrap();
            assert!(
                f32::from(bounds.origin.x) >= 0.0
                    && f32::from(bounds.origin.x + bounds.size.width) <= width,
                "{id} must remain inside the toolbar at {width}: {bounds:?}"
            );
        }
    }
    editor.update(visual, |view, cx| {
        view.set_input_quantization(hex_project::InputQuantization::Off);
        cx.notify();
    });
    visual.run_until_parked();
    let control = visual.debug_bounds("input-quantization").unwrap();
    visual.simulate_mouse_down(control.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(control.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(visual, |view, _| {
        let menu = view.interaction.context_menu.as_ref().unwrap();
        assert_eq!(
            menu.items.iter().map(|item| item.label).collect::<Vec<_>>(),
            ["off", "1/4", "1/8", "1/16", "adaptive"]
        );
        assert_eq!(menu.items.iter().filter(|item| item.checked).count(), 1);
    });
    visual.simulate_keystrokes("down down enter");
    let track = select_sample(&editor, visual);
    editor.update(visual, |view, _| {
        assert_eq!(
            view.recording.input_quantization,
            hex_project::InputQuantization::Eighth
        );
        view.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Off;
        view.audio_pub.offline_cursor = 15_600;
    });
    visual.simulate_keystrokes("enter");
    editor.update(visual, |view, _| {
        assert_eq!(
            view.test_probes
                .last_enqueued_import_to_track
                .as_ref()
                .unwrap()
                .2,
            12_000
        );
        view.set_input_quantization(hex_project::InputQuantization::Sixteenth);
        view.audio_pub.offline_cursor = 99_999;
    });
    receive_worker(&editor, visual, false);
    editor.read_with(visual, |view, _| {
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .clips()[0]
                .start(),
            12_000
        );
    });
}

#[gpui::test]
fn rapid_browser_enter_queues_follow_up_insertions_without_busy_refusal(cx: &mut TestAppContext) {
    let (handle, editor, _directory, _path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let track = select_sample(&editor, visual);
    editor.update(visual, |view, _| {
        view.recording.input_quantization = hex_project::InputQuantization::Off;
        view.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Off;
        view.audio_pub.offline_cursor = 1_000;
    });
    visual.simulate_keystrokes("enter");
    editor.update(visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(view.persistence.audio_batch.is_some());
        assert!(view.browser.insertion_flight.is_some());
        assert!(view.browser.pending_insertions.is_empty());
        view.audio_pub.offline_cursor = 2_000;
    });
    // macOS keeps sending key-down events while Return is physically held.
    for _ in 0..3 {
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
            is_held: true,
        });
    }
    editor.read_with(visual, |view, _| {
        assert!(
            view.browser.pending_insertions.is_empty(),
            "held Enter queued extra sample insertions"
        );
    });
    visual.simulate_keystrokes("enter");
    editor.update(visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert_eq!(view.browser.pending_insertions.len(), 1);
        view.audio_pub.offline_cursor = 3_000;
    });
    visual.simulate_keystrokes("enter");
    editor.read_with(visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert_eq!(view.browser.pending_insertions.len(), 2);
    });
    receive_worker(&editor, visual, false);
    // Repeats can also arrive after the worker finishes the last real press.
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: true,
    });
    editor.read_with(visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(view.browser.insertion_flight.is_none());
        assert!(view.browser.pending_insertions.is_empty());
        let starts: Vec<_> = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .clips()
            .iter()
            .map(|clip| clip.start())
            .collect();
        assert_eq!(starts, vec![1_000, 2_000, 3_000]);
    });
}

#[gpui::test]
fn rapid_enter_waits_behind_its_own_deferred_request_only(cx: &mut TestAppContext) {
    let (handle, editor, _directory, _path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let track = select_sample(&editor, visual);
    let mut expected = Vec::new();
    for start in [1_000, 3_000] {
        if start == 3_000 {
            let places = visual.debug_bounds("browser-project-samples").unwrap();
            visual.simulate_click(places.center(), Modifiers::default());
            let row = visual.debug_bounds("browser-project-sample-0").unwrap();
            visual.simulate_click(row.center(), Modifiers::default());
        }
        editor.update(visual, |view, _| {
            view.selected_track = Some(track);
            view.recording.input_quantization = hex_project::InputQuantization::Off;
            view.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Off;
            view.audio_pub.offline_cursor = start;
            let tuning = view.state.as_ref().unwrap().project.tuning();
            let client = &mut view.settings.tuning.client;
            client.begin(view.project_generation, tuning).unwrap();
            client.cancel().unwrap();
        });
        visual.dispatch_keystroke(handle, gpui::Keystroke::parse("enter").unwrap());
        editor.update(visual, |view, _| {
            assert_eq!(
                view.pending_requests.len(),
                1,
                "first Enter awaits submission"
            );
            assert!(view.browser.insertion_flight.is_some());
            view.audio_pub.offline_cursor = start + 1_000;
        });
        visual.dispatch_keystroke(handle, gpui::Keystroke::parse("enter").unwrap());
        editor.update(visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert_eq!(view.browser.pending_insertions.len(), 1);
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::AddTrack {
                    name: "unrelated".into()
                }
            ))));
            assert_eq!(view.pending_requests.len(), 2);
            view.audio_pub.offline_cursor = start + 500;
        });
        visual.dispatch_keystroke(handle, gpui::Keystroke::parse("enter").unwrap());
        editor.read_with(visual, |view, _| {
            assert_eq!(
                view.error.as_deref(),
                Some("sample insertion refused · arrangement is busy")
            );
            assert_eq!(view.browser.pending_insertions.len(), 1);
        });
        receive_worker(&editor, visual, false);
        expected.extend([start, start + 1_000]);
        editor.read_with(visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            let starts: Vec<_> = project
                .track(track)
                .unwrap()
                .clips()
                .iter()
                .map(|clip| clip.start())
                .collect();
            assert_eq!(starts, expected);
            assert_eq!(project.assets().count(), 1);
            assert!(view.browser.insertion_flight.is_none());
        });
    }
}

#[gpui::test]
fn switching_to_console_discards_only_browser_insertions_waiting_to_submit(
    cx: &mut TestAppContext,
) {
    use crate::editor::EditorMode;

    let (handle, editor, _directory, _path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let track = select_sample(&editor, visual);
    editor.update(visual, |view, _| {
        view.recording.input_quantization = hex_project::InputQuantization::Off;
        view.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Off;
        view.audio_pub.offline_cursor = 1_000;
    });
    visual.simulate_keystrokes("enter");
    editor.update(visual, |view, _| view.audio_pub.offline_cursor = 2_000);
    visual.simulate_keystrokes("enter");
    editor.update(visual, |view, _| {
        view.set_mode(EditorMode::Arrangement);
        assert_eq!(view.browser.pending_insertions.len(), 1);
    });
    let toggle = visual
        .debug_bounds("workspace-view-toggle")
        .unwrap()
        .center();
    visual.simulate_click(toggle, Modifiers::default());
    editor.read_with(visual, |view, _| {
        assert_eq!(view.mode, EditorMode::Session);
        assert!(view.browser.insertion_flight.is_some());
        assert!(view.browser.pending_insertions.is_empty());
    });
    visual.simulate_keystrokes("tab");
    receive_worker(&editor, visual, false);
    editor.read_with(visual, |view, _| {
        assert_eq!(view.mode, EditorMode::Arrangement);
        assert!(view.error.is_none(), "{:?}", view.error);
        let clips = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .clips();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].start(), 1_000);
    });
}

#[gpui::test]
fn escape_clears_queued_browser_insertions_and_hard_busy_still_refuses(cx: &mut TestAppContext) {
    let (handle, editor, _directory, _path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let track = select_sample(&editor, visual);
    editor.update(visual, |view, _| {
        view.recording.input_quantization = hex_project::InputQuantization::Off;
        view.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Off;
        view.audio_pub.offline_cursor = 1_000;
    });
    visual.simulate_keystrokes("enter");
    editor.update(visual, |view, _| {
        view.audio_pub.offline_cursor = 2_000;
    });
    visual.simulate_keystrokes("enter");
    editor.update(visual, |view, cx| {
        assert_eq!(view.browser.pending_insertions.len(), 1);
        assert!(view.cancel_audio_batch(cx));
        assert!(view.browser.pending_insertions.is_empty());
    });
    receive_worker(&editor, visual, false);
    editor.update(visual, |view, _| {
        let clips = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .clips();
        assert!(
            clips.iter().all(|clip| clip.start() != 2_000),
            "cancelled queued insertion must not commit"
        );
        view.error = None;
        view.persistence.save_dialog_open = true;
        view.audio_pub.offline_cursor = 4_000;
    });
    visual.simulate_keystrokes("enter");
    editor.read_with(visual, |view, _| {
        assert_eq!(
            view.error.as_deref(),
            Some("sample insertion refused · arrangement is busy")
        );
        assert!(view.browser.pending_insertions.is_empty());
    });
}

#[gpui::test]
fn accepted_browser_paths_survive_a_modal_place_change_and_unrelated_refusal(
    cx: &mut TestAppContext,
) {
    let (handle, editor, directory, path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let track = select_sample(&editor, visual);
    editor.update(visual, |view, cx| {
        view.recording.input_quantization = hex_project::InputQuantization::Off;
        view.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Off;
        view.audio_pub.offline_cursor = 1_000;
        view.insert_browser_audio(path.clone(), cx);
        view.audio_pub.offline_cursor = 2_000;
        view.insert_browser_audio(path, cx);
        view.audio_pub.offline_cursor = 3_000;
        view.insert_browser_audio(directory.root().join("missing.wav"), cx);
        assert_eq!(view.browser.pending_insertions.len(), 2);
        view.persistence.save_dialog_open = true;
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let settled = editor.update(visual, |view, cx| {
            view.tick(cx);
            view.persistence.audio_batch.is_none()
        });
        if settled {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    editor.update(visual, |view, _| {
        assert_eq!(view.browser.pending_insertions.len(), 2);
        assert!(view.enqueue(Request::CopyClips(Vec::new())));
    });
    loop {
        let settled = editor.update(visual, |view, cx| {
            view.tick(cx);
            view.worker_requests_pending == 0
        });
        if settled {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    editor.update(visual, |view, _| {
        assert!(
            view.error.is_some(),
            "unrelated worker refused the empty copy"
        );
        assert_eq!(view.browser.pending_insertions.len(), 2);
        view.persistence.save_dialog_open = false;
        view.browser.section = BrowserSection::Place(directory.root().join("other"));
        view.browser.error = Some("unavailable place".into());
    });
    receive_worker(&editor, visual, false);
    editor.read_with(visual, |view, _| {
        let starts: Vec<_> = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .clips()
            .iter()
            .map(|clip| clip.start())
            .collect();
        assert_eq!(starts, vec![1_000, 2_000]);
        assert!(
            view.error
                .as_deref()
                .is_some_and(|message| message.contains("missing.wav")),
            "{:?}",
            view.error
        );
    });
}

#[gpui::test]
fn replacing_project_retires_accepted_browser_paths(cx: &mut TestAppContext) {
    let (handle, editor, _directory, path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    select_sample(&editor, visual);
    visual.simulate_keystrokes("c");
    let generation = editor.update(visual, |view, cx| {
        assert!(view.browser.marked_sample.is_some());
        view.insert_browser_audio(path.clone(), cx);
        view.insert_browser_audio(path, cx);
        assert_eq!(view.browser.pending_insertions.len(), 1);
        view.persistence.save_dialog_open = true;
        view.project_generation
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        if editor.update(visual, |view, cx| {
            view.tick(cx);
            view.persistence.audio_batch.is_none()
        }) {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    editor.update(visual, |view, _| {
        assert!(view.enqueue(Request::NewWithAudioMode {
            mode: hex_session::DocumentAudioMode::Resident,
            reservation: None,
        }));
        view.persistence.save_dialog_open = false;
    });
    receive_worker(&editor, visual, false);
    editor.read_with(visual, |view, _| {
        assert!(view.project_generation > generation);
        assert!(view.browser.marked_sample.is_none());
        assert!(view.state.as_ref().unwrap().project.tracks().is_empty());
        assert!(view.browser.pending_insertions.is_empty());
    });
}

#[gpui::test]
fn queued_file_and_project_sample_keep_each_enter_taps_warp_setting(cx: &mut TestAppContext) {
    let (handle, editor, _directory, path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let track = select_sample(&editor, visual);
    visual.simulate_keystrokes("enter");
    receive_worker(&editor, visual, false);
    let (generation, revision, asset) = editor.read_with(visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        (
            view.project_generation,
            state.revision,
            state.project.assets().next().unwrap().id(),
        )
    });
    editor.update(visual, |view, cx| {
        view.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Off;
        view.recording.input_quantization = hex_project::InputQuantization::Off;
        view.set_auto_warp_imports_for_test(false);
        view.audio_pub.offline_cursor = 1_000;
        view.insert_browser_audio(path.clone(), cx);
        view.set_auto_warp_imports_for_test(true);
        view.audio_pub.offline_cursor = 2_000;
        view.insert_browser_audio(path.clone(), cx);
        view.audio_pub.offline_cursor = 3_000;
        view.insert_browser_project_sample(generation, revision, asset, cx);
        view.set_auto_warp_imports_for_test(false);
        view.audio_pub.offline_cursor = 4_000;
        view.insert_browser_audio(path, cx);
        assert_eq!(view.browser.pending_insertions.len(), 3);
    });
    receive_worker(&editor, visual, false);
    editor.read_with(visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let state = view.state.as_ref().unwrap();
        let clips = state.project.track(track).unwrap().clips();
        let settings: Vec<_> = clips
            .iter()
            .filter(|clip| clip.start() >= 1_000)
            .map(|clip| {
                (
                    clip.start(),
                    clip.audio_edit()
                        .is_some_and(|edit| edit.domain.warp_enabled),
                )
            })
            .collect();
        assert_eq!(
            settings,
            vec![(1_000, false), (2_000, true), (3_000, true), (4_000, false)]
        );
        assert_eq!(state.revision, revision + 4);
    });
}

#[gpui::test]
fn project_sample_replacement_cancels_then_commits_one_edit(cx: &mut TestAppContext) {
    let (handle, editor, _directory, first) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1400.0), px(900.0)));
    let second = first.with_file_name("second.wav");
    std::fs::copy(&first, &second).unwrap();
    let track = select_sample(&editor, visual);
    for (offset, path) in [(0, first), (5000, second)] {
        editor.update(visual, |view, cx| {
            view.audio_pub.offline_cursor = offset;
            view.insert_browser_audio(path, cx);
        });
        receive_worker(&editor, visual, false);
    }
    let (original, other, revision) = editor.update(visual, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let clips = state.project.track(track).unwrap().clips();
        assert_eq!(clips.len(), 2);
        let pair = (clips[0].clone(), clips[1].clone(), state.revision);
        view.selected_clip = Some(pair.0.id());
        view.select_browser_source(BrowserSection::ProjectSamples, cx);
        cx.notify();
        pair
    });
    let click = |visual: &mut VisualTestContext, id: &'static str| {
        visual.run_until_parked();
        let row = visual.debug_bounds(id).unwrap();
        visual.simulate_click(row.center(), Modifiers::default());
    };
    click(visual, "browser-replace-sample");
    click(visual, "browser-project-sample-0");
    visual.simulate_keystrokes("down");
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-audition-transport").is_none());
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            let generation = view.browser.playback_generation;
            view.browser_preview_selected(window, cx);
            assert_eq!(view.browser.playback_generation, generation);
        });
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-audition-transport").is_some());
    editor.read_with(visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
    });
    click(visual, "browser-replace-sample");
    click(visual, "browser-project-sample-1");
    visual.simulate_keystrokes("enter");
    receive_worker(&editor, visual, false);
    editor.update(visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert_eq!(state.revision, revision + 1, "{:?}", view.error);
        assert_eq!(
            state.project.clip(original.id()).unwrap().asset(),
            other.asset()
        );
        assert_eq!(state.project.clip(other.id()), Some(&other));
        assert!(view.enqueue(Request::Undo));
    });
    receive_worker(&editor, visual, false);
    editor.read_with(visual, |view, _| {
        assert_eq!(
            view.state.as_ref().unwrap().project.clip(original.id()),
            Some(&original)
        );
    });
}

#[gpui::test]
fn file_replacement_with_auto_audition_off_cancels_then_commits_on_the_same_clip(
    cx: &mut TestAppContext,
) {
    let (handle, editor, dir, path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    let track = select_sample(&editor, visual);
    let original = dir.root().join("original.wav");
    std::fs::write(&original, mono_pcm_wav(16)).unwrap();
    editor.update(visual, |view, cx| view.insert_browser_audio(original, cx));
    receive_worker(&editor, visual, false);
    let (clip, revision) = editor.update(visual, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let clip = state.project.track(track).unwrap().clips()[0].clone();
        view.selected_clip = Some(clip.id());
        cx.notify();
        (clip, state.revision)
    });
    let click = |visual: &mut VisualTestContext, id: &'static str| {
        visual.run_until_parked();
        let row = visual.debug_bounds(id).unwrap();
        visual.simulate_click(row.center(), Modifiers::default());
        visual.run_until_parked();
    };
    click(visual, "browser-replace-sample");
    click(visual, "browser-entry-0");
    editor.read_with(visual, |view, _| {
        assert_eq!(view.browser.replacement_file.as_ref(), Some(&path));
        assert!(view.browser.playback_output.is_none());
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    editor.read_with(visual, |view, _| {
        assert!(view.browser.replacement_file.is_none());
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
    });
    click(visual, "browser-replace-sample");
    visual.simulate_keystrokes("enter");
    receive_worker(&editor, visual, false);
    editor.update(visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert_eq!(state.revision, revision + 1, "{:?}", view.error);
        assert_eq!(state.project.track(track).unwrap().clips().len(), 1);
        let replaced = state.project.clip(clip.id()).unwrap();
        assert_eq!(state.project.asset(replaced.asset()).unwrap().path(), path);
        assert_eq!(replaced.duration(), clip.duration());
        assert!(view.enqueue(Request::Undo));
    });
    receive_worker(&editor, visual, false);
    editor.read_with(visual, |view, _| {
        assert_eq!(
            view.state.as_ref().unwrap().project.clip(clip.id()),
            Some(&clip)
        )
    });
}

#[gpui::test]
fn project_search_jumps_to_sample_without_inserting_it(cx: &mut TestAppContext) {
    let (handle, editor, _directory, path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    select_sample(&editor, visual);
    editor.update(visual, |view, cx| {
        view.insert_browser_audio(path.clone(), cx)
    });
    receive_worker(&editor, visual, false);
    let before = editor.read_with(visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    visual.simulate_keystrokes("secondary-shift-f");
    visual.run_until_parked();
    visual.simulate_input("sample loop.wav");
    visual.simulate_keystrokes("enter");
    editor.read_with(visual, |v, cx| {
        assert_eq!(v.browser.section, BrowserSection::ProjectSamples);
        let key = v.browser.project_sample_selection.as_ref().unwrap();
        assert!(v.project_sample_current(key));
        assert_eq!(
            v.browser_item_at(v.browser.selected_index, cx).as_ref(),
            Some(key)
        );
        let BrowserItemKey::ProjectSample(_, _, id) = key else {
            panic!("expected a project sample")
        };
        assert_eq!(
            v.state.as_ref().unwrap().project.asset(*id).unwrap().path(),
            path
        );
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
}

#[gpui::test]
fn marked_sample_follows_v_taps_across_tracks_without_following_browser_focus(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _directory, path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let first = select_sample(&editor, visual);
    let second = editor.update(visual, |view, _| {
        view.set_input_quantization(hex_project::InputQuantization::Off);
        view.audio_pub.offline_cursor = 100;
        view.state.as_ref().unwrap().project.tracks()[1].id()
    });
    visual.simulate_keystrokes("c");
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-sample-mark-0").is_some());
    visual.simulate_keystrokes("c");
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-sample-mark-0").is_none());
    visual.simulate_keystrokes("secondary-c");
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-sample-mark-0").is_some());
    visual.simulate_keystrokes("v");
    editor.read_with(visual, |view, _| {
        assert_eq!(
            view.test_probes.last_enqueued_import_to_track,
            Some((path.clone(), first, 100, true))
        )
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.focus.focus(window);
            view.selected_track = Some(second);
            view.audio_pub.offline_cursor = 200;
            cx.notify();
        })
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("v");
    receive_worker(&editor, visual, false);
    editor.read_with(visual, |view, _| {
        let p = &view.state.as_ref().unwrap().project;
        for (track, start) in [(first, 100), (second, 200)] {
            let clips = p.track(track).unwrap().clips();
            assert_eq!(clips.len(), 1);
            assert_eq!(clips[0].start(), start);
            assert_eq!(p.asset(clips[0].asset()).unwrap().path(), path);
        }
    });
    // Both queued taps share the successful import. A later tap must
    // use the resident asset even if the original file has disappeared.
    std::fs::remove_file(&path).unwrap();
    editor.update(visual, |view, _| view.audio_pub.offline_cursor = 400);
    visual.simulate_keystrokes("v");
    editor.read_with(visual, |view, _| {
        assert!(view.persistence.audio_batch.is_none())
    });
    receive_worker(&editor, visual, false);
    editor.read_with(visual, |view, _| {
        let p = &view.state.as_ref().unwrap().project;
        let first_asset = p.track(first).unwrap().clips()[0].asset();
        let clips = p.track(second).unwrap().clips();
        assert_eq!(clips.len(), 2, "{:?}", view.error);
        assert!(clips.iter().all(|clip| clip.asset() == first_asset));
        assert_eq!(clips[1].start(), 400);
    });
    for remaining in [1, 0] {
        visual.simulate_keystrokes("secondary-z");
        receive_worker(&editor, visual, false);
        editor.read_with(visual, |view, _| {
            let p = &view.state.as_ref().unwrap().project;
            assert_eq!(p.track(second).unwrap().clips().len(), remaining);
            assert_eq!(p.track(first).unwrap().clips().len(), 1);
        });
    }
}

#[gpui::test]
fn marked_sample_reuses_project_asset_until_clip_copy(cx: &mut TestAppContext) {
    let (handle, editor, _directory, path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1400.0), px(900.0)));
    let track = select_sample(&editor, visual);
    editor.update(visual, |view, _| {
        view.set_input_quantization(hex_project::InputQuantization::Off);
        view.audio_pub.offline_cursor = 100;
    });
    visual.simulate_keystrokes("enter");
    receive_worker(&editor, visual, false);
    for selector in ["browser-project-samples", "browser-project-sample-0"] {
        let bounds = visual.debug_bounds(selector).unwrap();
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
    }
    visual.simulate_keystrokes("c");
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-sample-mark-0").is_some());
    std::fs::remove_file(path).unwrap();
    for frame in [1000, 2000] {
        editor.update(visual, |view, _| view.audio_pub.offline_cursor = frame);
        visual.simulate_keystrokes("v");
        receive_worker(&editor, visual, false);
    }
    editor.update(visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let clips = project.track(track).unwrap().clips();
        assert_eq!(
            clips.iter().map(|clip| clip.start()).collect::<Vec<_>>(),
            [100, 1000, 2000]
        );
        assert!(clips.iter().all(|clip| clip.asset() == clips[0].asset()));
        assert!(view.enqueue(Request::CopyClips(vec![clips[0].id()])));
        assert!(view.browser.marked_sample.is_none());
    });
}

#[gpui::test]
fn event_replacement_toolbar_previews_cancels_and_accepts_a_double_click(cx: &mut TestAppContext) {
    let (handle, editor, dir, path) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    let track = select_sample(&editor, visual);
    let original = dir.root().join("original.wav");
    std::fs::write(&original, mono_pcm_wav(48000)).unwrap();
    editor.update(visual, |view, cx| view.insert_browser_audio(original, cx));
    receive_worker(&editor, visual, false);
    let (clip, revision) = editor.update(visual, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let clip = state.project.track(track).unwrap().clips()[0].clone();
        view.selected_clip = Some(clip.id());
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = false;
        view.browser.open = false;
        cx.notify();
        (clip, state.revision)
    });
    visual.run_until_parked();
    let click = |visual: &mut VisualTestContext, id: &'static str| {
        let bounds = visual
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"));
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
    };
    let body = visual.debug_bounds("audio-event-1").unwrap();
    visual.simulate_click(
        gpui::point(body.center().x, body.top() + px(10.)),
        Modifiers::default(),
    );
    visual.run_until_parked();
    click(visual, "audio-event-replace");
    click(visual, "browser-entry-0");
    editor.read_with(visual, |view, _| {
        assert_eq!(view.browser.replacement_file.as_ref(), Some(&path));
        assert!(view.browser.playback_output.is_none());
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    editor.read_with(visual, |view, _| {
        assert!(view.browser.replacement_file.is_none());
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
    });
    click(visual, "audio-event-replace");
    let at = visual.debug_bounds("browser-entry-0").unwrap().center();
    super::search_selection::double_click_at(visual, at, 1);
    receive_worker(&editor, visual, false);
    editor.read_with(visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert_eq!(state.revision, revision + 1, "{:?}", view.error);
        assert_eq!(state.project.track(track).unwrap().clips().len(), 1);
        let events = state.project.clip(clip.id()).unwrap().audio_events();
        let root = events.retained_source(events.events[0].source).unwrap();
        assert_eq!(state.project.asset(root.clip.asset()).unwrap().path(), path);
    });
}

#[gpui::test]
fn live_v_renders_a_marked_project_sample_on_the_next_callback(cx: &mut TestAppContext) {
    check_live_v(cx, false);
}

#[gpui::test]
fn live_v_renders_on_an_empty_destination_track(cx: &mut TestAppContext) {
    check_live_v(cx, true);
}

fn check_live_v(cx: &mut TestAppContext, cross_track: bool) {
    cx.update(crate::editor::bind_editor_keys);
    let commands = if cross_track {
        vec![hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "target".into(),
            },
        )]
    } else {
        vec![]
    };
    let mut fixture = crate::editor::worker_ui_fixture::open(cx, commands);
    let path = fixture.editor.read_with(cx, |view, _| {
        view.test_environment.root().join("seek-source.wav")
    });
    std::fs::write(&path, mono_pcm_wav(24)).unwrap();
    fixture.editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::Import(path)));
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let ready = fixture.editor.update(cx, |view, cx| {
            view.tick(cx);
            let state = view.state.as_ref().unwrap();
            assert!(view.error.is_none(), "{:?}", view.error);
            state.project.assets().next().is_some()
                && view.audio_pub.applied_project_revision == Some(state.revision)
                && view.worker_requests_pending == 0
        });
        if ready {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "import was not applied"
        );
        std::thread::yield_now();
    }

    fixture.editor.update(cx, |view, _| {
        let state = view.state.as_ref().unwrap();
        let asset = state.project.assets().next().unwrap().id();
        view.selected_track = Some(
            state
                .project
                .tracks()
                .iter()
                .find(|t| t.clips().is_empty() == cross_track)
                .unwrap()
                .id(),
        );
        view.browser.marked_sample = Some(
            crate::editor::browser::insertion::PendingBrowserInsertionSource::ProjectSample(asset),
        );
        view.set_input_quantization(hex_project::InputQuantization::Off);
        view.audio
            .as_mut()
            .unwrap()
            .control
            .action_with_ticket(hex_engine::playback::PlaybackAction::Transport(
                hex_engine::playback::PlaybackCommand::Play,
            ))
            .unwrap();
    });
    let mut block = [[0.0; 2]; 128];
    for _ in 0..4 {
        fixture.backend.render(&mut block).unwrap();
    }
    assert_eq!(block, [[0.0; 2]; 128]);
    fixture.editor.update(cx, |view, cx| {
        view.tick(cx);
    });
    let mut visual = gpui::VisualTestContext::from_window(fixture.handle, cx);
    visual.update(|window, cx| fixture.editor.read(cx).focus.focus(window));
    visual.run_until_parked();
    // The edit cannot win the race and mask a missing callback tap.
    let gate = fixture.publication_gate.lock().unwrap();
    visual.simulate_keystrokes("v");
    fixture.editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(
            view.browser.insertion_flight.is_some(),
            "V was not dispatched"
        );
    });
    fixture.backend.render(&mut block).unwrap();
    drop(gate);
    assert!(block[0][0] > 0.01, "missing V onset {:?}", &block[..4]);
    fixture.finish(cx);
}

#[gpui::test]
fn live_v_renders_a_marked_file_before_its_first_import(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let mut fixture = crate::editor::worker_ui_fixture::open(
        cx,
        vec![Command::from(hex_project::TrackCommand::AddTrack {
            name: "target".into(),
        })],
    );
    let mut visual = gpui::VisualTestContext::from_window(fixture.handle, cx);
    fixture.editor.update(&mut visual, |view, cx| {
        let directory = view.test_environment.root().join("samples");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("hit.wav"), mono_pcm_wav(24)).unwrap();
        view.browser.auto_audition = false;
        view.browser.places = vec![directory.clone()];
        view.select_browser_source(BrowserSection::Place(directory), cx);
        view.set_input_quantization(hex_project::InputQuantization::Off);
        view.audio
            .as_mut()
            .unwrap()
            .control
            .command(hex_engine::playback::PlaybackCommand::Play)
            .unwrap();
    });
    let mut block = [[0.0; 2]; 128];
    fixture.backend.render(&mut block).unwrap();
    fixture.editor.update(&mut visual, |view, cx| {
        view.tick(cx);
    });
    select_sample(&fixture.editor, &mut visual);
    visual.update(|window, cx| {
        fixture.editor.update(cx, |view, cx| {
            assert!(
                view.browser_selected_sample(cx).is_some(),
                "{:?} {:?}",
                view.browser.section,
                view.browser.error
            );
            view.browser.results_focus.focus(window);
        })
    });
    visual.simulate_keystrokes("c");
    visual.run_until_parked();
    fixture.editor.read_with(&visual, |view, _| {
        assert!(view.browser.marked_sample.is_some())
    });
    let gate = fixture.publication_gate.lock().unwrap();
    visual.simulate_keystrokes("v");
    fixture.backend.render(&mut block).unwrap();
    visual.simulate_keystrokes("v");
    let mut second = [[0.0; 2]; 128];
    fixture.backend.render(&mut second).unwrap();
    drop(gate);
    assert_eq!(second, block, "a queued V must sound on press");
    assert_eq!(
        block[..24],
        [[4000.0 / 32768.0; 2]; 24],
        "first V lost the attack"
    );
    assert_eq!(block[24..], [[0.0; 2]; 104]);
    fixture.finish(cx);
}
