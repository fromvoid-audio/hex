//! Browser sample drops onto a sampler card load into that card's track.
use super::*;

/// Marks a browser preview as playing on output generation 1.
fn start_preview(view: &mut EditorView, path: &std::path::Path) {
    view.browser.playback_phase = hex_audio::sample_preview::Phase::Playing;
    view.browser.playback_output = Some((1, 1));
    view.browser.playback_path = Some(path.to_path_buf());
}

fn sample_drag(view: &EditorView, path: std::path::PathBuf) -> BrowserAudioDrag {
    let state = view.state.as_ref().expect("project state");
    let viewport = view.visible_viewport(state.timeline_frames);
    BrowserAudioDrag {
        project_asset: None,
        project_generation: view.project_generation,
        revision: state.revision,
        browser_generation: Some(view.browser.scan_generation()),
        sample_rate: state.project.sample_rate(),
        path,
        label: "loop.wav".into(),
        viewport_start: viewport.start,
        viewport_length: viewport.length,
        scroll: Default::default(),
        snap_grid: view.timeline_nav.snap_grid,
        snap_modifier: Rc::new(std::cell::Cell::new(false)),
        copy_modifier: Rc::new(std::cell::Cell::new(false)),
        waveform_slot: Default::default(),
        preview: Rc::new(std::cell::Cell::new(None)),
        destination: Rc::new(std::cell::Cell::new(None)),
        insertion_line_y: Rc::new(std::cell::Cell::new(None)),
        lane_hovered: Rc::new(std::cell::Cell::new(false)),
        last_pointer: Rc::new(std::cell::Cell::new(None)),
    }
}

#[gpui::test]
fn browser_sample_drop_loads_the_target_sampler_not_the_selected_track(cx: &mut TestAppContext) {
    let (handle, editor, tracks, _directory, path) =
        browser_drag_fixture_with_tracks(cx, &["selected", "sampler"]);
    cx.update_window(handle, |_, _, cx| {
        editor.update(cx, |view, cx| {
            let state = view.state.as_ref().unwrap();
            let mut model = Editor::new((*state.project).clone(), 4).unwrap();
            model
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertInstrument {
                        track: tracks[1],
                        state: hex_engine::default_native_device_state_for_class(
                            hex_engine::NativeDeviceClass::Instrument,
                            hex_lattice_contract::DeviceTypeId::from_static(
                                "hex.instrument.sampler",
                            ),
                        )
                        .unwrap(),
                    },
                ))
                .unwrap();
            let project = Arc::new(model.project().clone());
            let sampler = project.track(tracks[1]).unwrap().instrument().unwrap().id();
            view.state = Some(Arc::new(ViewState {
                canonical_audio_source: None,
                comparison_audio: None,
                project,
                waveforms: Default::default(),
                source_overviews: Default::default(),
                audio_clip_waveforms: Default::default(),
                midi_preview: Arc::default(),
                gain_preview: state.gain_preview.clone(),
                timeline_frames: state.timeline_frames,
                can_undo: state.can_undo,
                can_redo: state.can_redo,
                revision: state.revision,
                unsaved: state.unsaved,
                document_path: state.document_path.clone(),
            }));
            view.selected_track = Some(tracks[0]);

            // A drop naming a device that is no longer the card's instrument
            // retires the payload without enqueueing a load, and like any
            // cancelled drop leaves the preview playing.
            start_preview(view, &path);
            let stale = sample_drag(view, path.clone());
            view.begin_browser_audio_drag(&stale);
            let pending = view.worker_requests_pending;
            view.drop_browser_sample_on_sampler(&stale, tracks[0], sampler, cx);
            assert_eq!(view.worker_requests_pending, pending);
            assert!(view.browser.active_audio_drag.is_none());
            assert!(!view.first_sampler_pending_matches(1));
            assert_eq!(view.browser.playback_output, Some((1, 1)));

            let mut stale_browser = sample_drag(view, path.clone());
            stale_browser.browser_generation = Some(view.browser.scan_generation() - 1);
            view.begin_browser_audio_drag(&stale_browser);
            view.drop_browser_sample_on_track(
                &stale_browser,
                Some(tracks[0]),
                hex_project::InstrumentLoadPlacement::First,
                cx,
            );
            assert_eq!(view.worker_requests_pending, pending);
            assert!(view.browser.active_audio_drag.is_none());
            assert_eq!(view.browser.playback_output, Some((1, 1)));

            let drag = sample_drag(view, path.clone());
            view.begin_browser_audio_drag(&drag);
            let preview_generation = view.browser.playback_generation;
            view.drop_browser_sample_on_sampler(&drag, tracks[1], sampler, cx);
            assert!(view.browser.active_audio_drag.is_none());
            assert!(view.first_sampler_pending_matches(1));
            // The admitted load stops the preview through its ordinary cancel.
            assert!(view.browser.playback_output.is_none());
            assert_eq!(
                view.browser.playback_phase,
                hex_audio::sample_preview::Phase::Idle
            );
            assert_eq!(view.browser.playback_generation, preview_generation + 1);
            assert_eq!(view.selected_track, Some(tracks[0]), "drop does not select");

            let blocked = sample_drag(view, path.clone());
            view.begin_browser_audio_drag(&blocked);
            let pending = view.worker_requests_pending;
            view.drop_browser_sample_on_track(
                &blocked,
                Some(tracks[0]),
                hex_project::InstrumentLoadPlacement::First,
                cx,
            );
            assert_eq!(view.worker_requests_pending, pending);
            assert_eq!(
                view.error.as_deref(),
                Some("sampler load is already pending")
            );

            // The pending load belongs to the dropped-on track.
            let generation = view.project_generation;
            view.first_sampler_load_complete(
                Some(hex_session::service::SamplerLoadCompletion {
                    request_id: 1,
                    project_generation: generation,
                    track: Some(tracks[0]),
                }),
                false,
            );
            assert!(view.first_sampler_pending_matches(1));
            view.first_sampler_load_complete(
                Some(hex_session::service::SamplerLoadCompletion {
                    request_id: 1,
                    project_generation: generation,
                    track: Some(tracks[1]),
                }),
                false,
            );
            assert!(!view.first_sampler_pending_matches(1));
        });
    })
    .unwrap();
}

#[gpui::test]
fn browser_sample_real_drop_targets_load_one_sampler_and_preserve_other_tracks(
    cx: &mut TestAppContext,
) {
    exercise_sample_drops(cx, &["panel", "arrangement-header", "console-header"]);
}

#[gpui::test]
fn sampler_card_browses_cancels_commits_and_undoes_one_replacement(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    exercise_sample_drops(cx, &["sampler-card"]);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
#[ignore = "requires signed sampler from build_synth_candidates.py in HEX_TEST_SAMPLER"]
fn installed_sample_card_receives_drop_and_shows_bound_waveform(cx: &mut TestAppContext) {
    use hex_session::package_ingress::{InstallOutcome, PendingDeviceInstall, activate_installed};
    let path = std::path::PathBuf::from(std::env::var_os("HEX_TEST_SAMPLER").unwrap());
    let directory = PreferencesTestDirectory::new();
    let root = directory.0.join("library");
    let InstallOutcome::Installed(record) = PendingDeviceInstall::inspect(&path)
        .unwrap()
        .install_approved(&root)
        .unwrap()
    else {
        panic!("fresh library")
    };
    activate_installed(&root, &record).unwrap();
    exercise_sample_drops(cx, &["package-card"]);
}

#[gpui::test]
fn wavetable_card_imports_browser_audio_without_replacing_the_instrument(cx: &mut TestAppContext) {
    exercise_sample_drops(cx, &["wavetable-card"]);
}

fn exercise_sample_drops(cx: &mut TestAppContext, routes: &[&str]) {
    use crate::editor::{EditorMode, device_panel::DevicePanelOwner, worker_ui_fixture};
    use gpui::size;
    use hex_session::service::Request;
    use std::time::{Duration, Instant};

    for &route in routes {
        let directory = PreferencesTestDirectory::new();
        let path = directory.0.join("loop.WAV");
        std::fs::write(&path, mono_pcm_wav(480)).unwrap();
        let existing = route.ends_with("-card");
        let type_id = if route == "wavetable-card" {
            "hex.instrument.wavetable"
        } else if route == "package-card" {
            "hex.pkg.sampler.modes"
        } else if existing {
            "hex.instrument.sampler"
        } else {
            "hex.utility"
        };
        let class = if existing {
            hex_engine::NativeDeviceClass::Instrument
        } else {
            hex_engine::NativeDeviceClass::Effect
        };
        let mut fixture = worker_ui_fixture::open(
            cx,
            vec![
                Command::from(hex_project::MidiCommand::AddMidiTrack {
                    name: "other".into(),
                }),
                Command::from(hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "target".into(),
                    before_track: None,
                    slot: if existing {
                        hex_project::TrackDeviceSlot::Instrument
                    } else {
                        hex_project::TrackDeviceSlot::Effect
                    },
                    state: hex_engine::default_native_device_state_for_class(
                        class,
                        hex_lattice_contract::DeviceTypeId::from_static(type_id),
                    )
                    .unwrap(),
                }),
            ],
        );
        let editor = fixture.editor.clone();
        let before = editor.read_with(cx, |view, _| Arc::clone(view.state.as_ref().unwrap()));
        let other = before.project.tracks()[0].id();
        let track = before.project.tracks()[1].id();
        let old_sampler = before
            .project
            .track(track)
            .unwrap()
            .instrument()
            .map(hex_project::Device::id);
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        visual.simulate_resize(size(px(1500.0), px(850.0)));
        editor.update(&mut visual, |view, cx| {
            view.mode = if route == "console-header" {
                EditorMode::Session
            } else {
                EditorMode::Arrangement
            };
            view.selected_track = Some(if route.contains("header") {
                other
            } else {
                track
            });
            view.device_panel.owner = Some(DevicePanelOwner::Track(track));
            view.device_panel.active = true;
            view.audio_detail.clip_view_open = true;
            view.browser.open = true;
            view.browser.auto_audition = false;
            view.browser.scans.generation += 1;
            view.browser.places = vec![directory.0.clone()];
            view.browser.directory = directory.0.clone();
            view.browser.section = BrowserSection::Place(directory.0.clone());
            view.browser.loading = false;
            view.browser.error = None;
            view.browser.listing = Some(DirectoryListing {
                directory: directory.0.clone(),
                entries: vec![LibraryEntry {
                    name: "loop.WAV".into(),
                    path: path.clone(),
                    kind: EntryKind::WaveAudio,
                }],
                enumerated_entries: 1,
                truncated: false,
            });
            cx.notify();
        });
        visual.run_until_parked();
        if route == "package-card" {
            assert!(visual.debug_bounds("source-sampler-empty").is_some());
        }
        let source = visual.debug_bounds("browser-entry-0").unwrap().center();
        visual.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            point(source.x + px(12.0), source.y),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        let selector = match route {
            "panel" => format!("device-drop-end-{}", track.value()),
            "arrangement-header" => format!("arrangement-track-header-{}", track.value()),
            "console-header" => format!("session-track-label-{}", track.value()),
            _ => format!("device-drop-card-{}", old_sampler.unwrap().value()),
        };
        let destination = visual
            .debug_bounds(Box::leak(selector.clone().into_boxed_str()))
            .unwrap_or_else(|| panic!("{route} receiver {selector}"))
            .center();
        visual.simulate_mouse_move(destination, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        // A painted panel owns its target even if selection changes before release.
        editor.update(&mut visual, |view, _| view.selected_track = Some(other));
        visual.simulate_mouse_up(destination, MouseButton::Left, Modifiers::default());
        let wait_for_revision = |fixture: &mut worker_ui_fixture::WorkerUiFixture,
                                 visual: &mut VisualTestContext,
                                 revision: u64| {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
                let complete = editor.update(visual, |view, cx| {
                    view.tick(cx);
                    assert!(view.error.is_none(), "{route}: {:?}", view.error);
                    view.state
                        .as_ref()
                        .is_some_and(|state| state.revision == revision)
                        && !view.first_sampler_pending_matches(1)
                        && view.applied_project_revision() == Some(revision)
                });
                if complete {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "{route} revision {revision} did not finish"
                );
                std::thread::yield_now();
            }
        };
        wait_for_revision(&mut fixture, &mut visual, before.revision + 1);
        editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            assert_eq!(view.selected_track, Some(other), "{route}");
            assert_eq!(state.project.track(other), before.project.track(other));
            let target = state.project.track(track).unwrap();
            assert_eq!(
                target.devices(),
                before.project.track(track).unwrap().devices()
            );
            assert_eq!(
                target.instrument_position(),
                Some(usize::from(route == "panel"))
            );
            let sampler = target.instrument().unwrap();
            assert_eq!(
                sampler.state().type_id().as_str(),
                Ok(if existing {
                    type_id
                } else {
                    "hex.instrument.sampler"
                })
            );
            assert_eq!(sampler.state().asset_references().len(), 1);
            assert_eq!(state.project.assets().count(), 1);
            if let Some(id) = old_sampler {
                assert_eq!(sampler.id(), id);
            }
            assert!(view.browser.active_audio_drag.is_none());
        });
        if route == "sampler-card" {
            let next = directory.0.join("next.wav");
            std::fs::write(&next, mono_pcm_wav(960)).unwrap();
            editor.update(&mut visual, |view, cx| {
                view.selected_track = Some(track);
                view.device_panel.owner = Some(DevicePanelOwner::Track(track));
                view.browser.scans.generation += 1;
                let listing = view.browser.listing.as_mut().unwrap();
                listing.entries.push(LibraryEntry {
                    name: "next.wav".into(),
                    path: next.clone(),
                    kind: EntryKind::WaveAudio,
                });
                listing.enumerated_entries += 1;
                view.browser.samples.invalidate_listing();
                view.browser.open = false;
                cx.notify();
            });
            visual.run_until_parked();
            let click = |visual: &mut VisualTestContext, id: &'static str| {
                let center = visual
                    .debug_bounds(id)
                    .unwrap_or_else(|| panic!("missing {id}"))
                    .center();
                visual.simulate_click(center, Modifiers::default());
                visual.run_until_parked();
            };
            for key in ["escape", "enter"] {
                click(&mut visual, "sampler-replace");
                click(&mut visual, "browser-entry-0");
                visual.simulate_keystrokes("down");
                visual.run_until_parked();
                editor.read_with(&visual, |view, _| {
                    assert_eq!(view.browser.replacement_file.as_ref(), Some(&next));
                    assert!(view.browser.playback_output.is_none());
                    assert_eq!(view.state.as_ref().unwrap().revision, before.revision + 1);
                });
                visual.simulate_keystrokes(key);
                visual.run_until_parked();
                editor.read_with(&visual, |view, _| {
                    assert!(view.browser.replacement.is_none())
                });
            }
            wait_for_revision(&mut fixture, &mut visual, before.revision + 2);
            editor.read_with(&visual, |view, _| {
                let project = &view.state.as_ref().unwrap().project;
                let device = project.track(track).unwrap().instrument().unwrap();
                assert_eq!(Some(device.id()), old_sampler);
                assert_eq!(
                    project
                        .device_asset(device.state().asset_references()[0].asset)
                        .unwrap()
                        .path(),
                    next
                );
                assert_eq!(project.assets().count(), 2);
            });
            editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
            wait_for_revision(&mut fixture, &mut visual, before.revision + 3);
            editor.read_with(&visual, |view, _| {
                assert_eq!(view.state.as_ref().unwrap().project.assets().count(), 1)
            });
        }
        if matches!(route, "package-card" | "wavetable-card") {
            editor.update(&mut visual, |view, cx| {
                view.selected_track = Some(track);
                view.device_panel.owner = Some(DevicePanelOwner::Track(track));
                cx.notify();
            });
            visual.run_until_parked();
            if route == "wavetable-card" {
                assert!(visual.debug_bounds("wavetable-sample-a").is_some());
                assert!(visual.debug_bounds("wavetable-source-a").is_some());
            } else {
                assert!(visual.debug_bounds("sampler-source-waveform").is_some());
            }
        }
        if matches!(route, "panel" | "package-card" | "wavetable-card") {
            let loaded = editor.read_with(&visual, |view, _| {
                Arc::clone(&view.state.as_ref().unwrap().project)
            });
            editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
            wait_for_revision(&mut fixture, &mut visual, before.revision + 2);
            editor.read_with(&visual, |view, _| {
                let restored = &view.state.as_ref().unwrap().project;
                // Undo preserves the allocation high-water mark.
                assert_eq!(restored.tracks(), before.project.tracks());
                assert_eq!(restored.native_sources(), before.project.native_sources());
                assert_eq!(restored.assets().count(), before.project.assets().count());
            });
            editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Redo)));
            wait_for_revision(&mut fixture, &mut visual, before.revision + 3);
            editor.read_with(&visual, |view, _| {
                assert_eq!(view.state.as_ref().unwrap().project, loaded)
            });
        }
        if route == "package-card" {
            let replacement = directory.0.join("next.wav");
            std::fs::write(&replacement, mono_pcm_wav(960)).unwrap();
            let id = old_sampler.unwrap();
            editor.update(&mut visual, |view, cx| {
                view.drop_external_paths_on_sampler(
                    std::slice::from_ref(&replacement),
                    hex_session::service::SamplerParameterOwner::Track(track),
                    id,
                    cx,
                )
            });
            wait_for_revision(&mut fixture, &mut visual, before.revision + 4);
            let check_binding = |visual: &VisualTestContext, expected: &std::path::Path| {
                editor.read_with(visual, |view, _| {
                    let project = &view.state.as_ref().unwrap().project;
                    let current = project.track(track).unwrap().instrument().unwrap();
                    assert_eq!(current.id(), id);
                    assert_eq!(current.state().type_id().as_str(), Ok(type_id));
                    let reference = current.state().asset_references()[0];
                    assert_eq!(
                        project.device_asset(reference.asset).unwrap().path(),
                        expected
                    );
                });
            };
            check_binding(&visual, &replacement);
            editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
            wait_for_revision(&mut fixture, &mut visual, before.revision + 5);
            check_binding(&visual, &path);
        }
        fixture.finish(cx);
    }
}

#[gpui::test]
fn unassigned_sampler_real_browser_drop_loads_and_replaces_without_assignment(
    cx: &mut TestAppContext,
) {
    use crate::editor::device_panel::DevicePanelOwner;
    use gpui::size;
    use hex_library::{DirectoryListing, EntryKind, LibraryEntry};
    use std::time::{Duration, Instant};
    cx.update(crate::editor::bind_editor_keys);
    let directory = crate::test_temp::TestTempDir::new("hex-source-drop");
    let path = directory.join("first.wav");
    let samples = [1024_i16, -4096, 8192, 0];
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&(36_u32 + (samples.len() as u32 * 2)).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&48_000_u32.to_le_bytes());
    wav.extend_from_slice(&96_000_u32.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&((samples.len() as u32) * 2).to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(&path, wav).unwrap();
    let empty = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.sampler"),
    )
    .unwrap();
    let mut fixture = crate::editor::worker_ui_fixture::open(
        cx,
        vec![
            Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "other".into(),
            }),
            Command::from(hex_project::DeviceCommand::CreateNativeSource {
                name: "drop sampler".into(),
                devices: vec![empty],
                instrument_index: 0,
            }),
        ],
    );
    let editor = fixture.editor.clone();
    let before = editor.read_with(cx, |view, _| Arc::clone(view.state.as_ref().unwrap()));
    let track = before.project.tracks()[0].id();
    let source = before
        .project
        .native_sources()
        .iter()
        .find(|source| source.name() == "drop sampler")
        .unwrap()
        .id();
    let device = before
        .project
        .native_source(source)
        .unwrap()
        .instrument()
        .id();
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.simulate_resize(size(px(1500.0), px(850.0)));
    editor.update(&mut visual, |view, cx| {
        view.selected_track = Some(track);
        view.device_panel.active = true;
        view.audio_detail.clip_view_open = true;
        cx.notify();
    });
    visual.run_until_parked();
    crate::editor::device_panel::tests::source_picker_ui_tests::open_unassigned_source(
        &mut visual,
        &editor,
        "drop sampler · 0 midi",
    );
    editor.update(&mut visual, |view, cx| {
        view.browser.open = true;
        view.browser.auto_audition = false;
        view.browser.scans.generation += 1;
        let dir_path = directory.path().to_path_buf();
        view.browser.places = vec![dir_path.clone()];
        view.browser.directory = dir_path.clone();
        view.browser.section = crate::editor::browser::BrowserSection::Place(dir_path.clone());
        view.browser.loading = false;
        view.browser.error = None;
        view.browser.listing = Some(DirectoryListing {
            directory: dir_path,
            entries: vec![LibraryEntry {
                name: "first.wav".into(),
                path: path.clone(),
                kind: EntryKind::WaveAudio,
            }],
            enumerated_entries: 1,
            truncated: false,
        });
        cx.notify();
    });
    visual.run_until_parked();
    for n in 1..=2 {
        let origin = visual.debug_bounds("browser-entry-0").unwrap().center();
        visual.simulate_mouse_down(origin, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            point(origin.x + px(12.0), origin.y),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        let destination = visual.debug_bounds("source-device-panel").unwrap().center();
        visual.simulate_mouse_move(destination, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_mouse_up(destination, MouseButton::Left, Modifiers::default());
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let complete = editor.update(&mut visual, |view, cx| {
                view.tick(cx);
                assert!(view.error.is_none(), "drop {n}: {:?}", view.error);
                view.state
                    .as_ref()
                    .is_some_and(|state| state.revision == before.revision + n)
                    && !view.sampler_parameter_pending()
            });
            if complete {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "source drop {n} did not complete"
            );
            std::thread::yield_now();
        }
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            assert_eq!(
                view.device_panel.owner,
                Some(DevicePanelOwner::Source(source))
            );
            assert_eq!(state.project.track(track), before.project.track(track));
            assert_eq!(state.project.source_contributors(source).count(), 0);
            assert_eq!(
                state
                    .project
                    .native_source(source)
                    .unwrap()
                    .instrument()
                    .id(),
                device
            );
            assert_eq!(state.project.assets().count(), n as usize);
        });
    }
    fixture.finish(cx);
}

#[gpui::test]
fn browser_sample_header_gaps_insert_loaded_sampler_tracks(cx: &mut TestAppContext) {
    use crate::editor::{EditorMode, worker_ui_fixture};
    use hex_session::service::Request;
    use std::time::{Duration, Instant};

    let directory = PreferencesTestDirectory::new();
    let path = directory.0.join("loop.wav");
    std::fs::write(&path, mono_pcm_wav(480)).unwrap();
    for (gap, expected_index) in [("top", 0), ("middle", 1), ("below", 2), ("empty", 0)] {
        let mut fixture = worker_ui_fixture::open(
            cx,
            if gap == "empty" {
                vec![]
            } else {
                ["first", "second"]
                    .into_iter()
                    .map(|name| {
                        Command::from(hex_project::MidiCommand::AddMidiTrack { name: name.into() })
                    })
                    .collect()
            },
        );
        let editor = fixture.editor.clone();
        let before = editor.read_with(cx, |view, _| Arc::clone(view.state.as_ref().unwrap()));
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        visual.simulate_resize(gpui::size(px(1500.0), px(850.0)));
        editor.update(&mut visual, |view, cx| {
            view.mode = EditorMode::Arrangement;
            view.browser.open = true;
            view.browser.auto_audition = false;
            view.browser.scans.generation += 1;
            view.browser.places = vec![directory.0.clone()];
            view.browser.directory = directory.0.clone();
            view.browser.section = BrowserSection::Place(directory.0.clone());
            view.browser.loading = false;
            view.browser.error = None;
            view.browser.listing = Some(DirectoryListing {
                directory: directory.0.clone(),
                entries: vec![LibraryEntry {
                    name: "loop.wav".into(),
                    path: path.clone(),
                    kind: EntryKind::WaveAudio,
                }],
                enumerated_entries: 1,
                truncated: false,
            });
            cx.notify();
        });
        visual.run_until_parked();
        let source = visual.debug_bounds("browser-entry-0").unwrap().center();
        let body = visual.debug_bounds("arrangement-content").unwrap();
        let header_width = editor.read_with(&visual, |view, _| view.track_header_width());
        let destination_y = if gap == "empty" {
            body.center().y
        } else {
            let track = &before.project.tracks()[usize::from(gap != "top")];
            let selector = format!("arrangement-track-header-{}", track.id().value());
            let header = visual
                .debug_bounds(Box::leak(selector.into_boxed_str()))
                .unwrap();
            match gap {
                "below" => header.bottom() + px(18.0),
                _ => header.top() + px(1.0),
            }
        };
        let destination = point(body.right() - px(header_width / 2.0), destination_y);
        visual.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            point(source.x + px(12.0), source.y),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        visual.simulate_mouse_move(destination, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds("sampler-track-insert-preview")
                .is_some(),
            "{gap}: the header should show the insertion line",
        );
        assert!(visual.debug_bounds("track-insert-preview").is_none());
        if gap == "top" {
            editor.update(&mut visual, |view, _| {
                let other = sample_drag(view, path.clone());
                let line = view
                    .device_panel
                    .sampler_load
                    .header_insertion_line_y
                    .unwrap();
                view.browser_audio_drop_position(&other, f32::from(source.x), f32::from(source.y));
                assert_eq!(
                    view.device_panel.sampler_load.header_insertion_line_y,
                    Some(line)
                );
            });
        }
        visual.simulate_mouse_up(destination, MouseButton::Left, Modifiers::default());
        assert!(
            editor.read_with(&visual, |view, _| view.first_sampler_pending_matches(1)),
            "{gap} header drop should queue a sampler load"
        );

        let wait_for_revision = |fixture: &mut worker_ui_fixture::WorkerUiFixture,
                                 visual: &mut VisualTestContext,
                                 revision: u64| {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
                let complete = editor.update(visual, |view, cx| {
                    view.tick(cx);
                    assert!(view.error.is_none(), "{gap}: {:?}", view.error);
                    !view.first_sampler_pending_matches(1)
                        && view.applied_project_revision() == Some(revision)
                });
                if complete {
                    break;
                }
                assert!(Instant::now() < deadline, "{gap}: revision {revision}");
                std::thread::yield_now();
            }
        };
        wait_for_revision(&mut fixture, &mut visual, before.revision + 1);
        editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let tracks = state.project.tracks();
            assert_eq!(tracks.len(), before.project.tracks().len() + 1, "{gap}");
            assert!(
                tracks
                    .iter()
                    .take(expected_index)
                    .chain(tracks.iter().skip(expected_index + 1))
                    .eq(before.project.tracks()),
                "{gap}: untouched tracks retain their order and state"
            );
            let track = &tracks[expected_index];
            let sampler = track.instrument().unwrap();
            assert_eq!(
                sampler.state().type_id().as_str(),
                Ok("hex.instrument.sampler")
            );
            let asset = state.project.assets().next().unwrap();
            assert_eq!(asset.path(), path);
            assert_eq!(
                sampler.state().asset_references()[0].asset.value(),
                asset.id().value()
            );
            assert!(track.clips().is_empty(), "{gap}: sample belongs to Sampler");
        });
        if gap == "middle" {
            editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
            wait_for_revision(&mut fixture, &mut visual, before.revision + 2);
            editor.read_with(&visual, |view, _| {
                let project = &view.state.as_ref().unwrap().project;
                assert_eq!(project.tracks(), before.project.tracks());
                assert_eq!(project.assets().count(), before.project.assets().count());
            });
        }
        fixture.finish(cx);
    }
}

#[gpui::test]
fn sample_drag_warns_before_release_only_on_group_headers(cx: &mut TestAppContext) {
    use crate::editor::EditorMode;
    use gpui::CursorStyle;

    for mode in [EditorMode::Arrangement, EditorMode::Session] {
        let mut model = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Track(track) = model
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "child".into(),
            }))
            .unwrap()
        else {
            panic!("child track")
        };
        let Created::Track(group) = model
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
                name: "group".into(),
            }))
            .unwrap()
        else {
            panic!("group track")
        };
        let (handle, editor, _directory, _) = browser_drag_project(cx, model.project());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(gpui::size(px(1500.0), px(850.0)));
        editor.update(&mut visual, |view, cx| {
            view.mode = mode;
            view.browser.open = true;
            view.browser.auto_audition = false;
            cx.notify();
        });
        visual.run_until_parked();
        let source = visual.debug_bounds("browser-entry-0").unwrap().center();
        let mut header = |id: TrackId| {
            let prefix = if mode == EditorMode::Arrangement {
                "arrangement-track-header"
            } else {
                "session-track-label"
            };
            visual
                .debug_bounds(Box::leak(
                    format!("{prefix}-{}", id.value()).into_boxed_str(),
                ))
                .unwrap()
        };
        let blocked = header(group);
        let valid = header(track).center();
        visual.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            point(source.x + px(12.0), source.y),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        let mut hover = |position, expected| {
            visual.simulate_mouse_move(position, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            visual.update(|_, cx| assert_eq!(cx.active_drag_cursor_style(), Some(expected)));
            assert_eq!(
                visual
                    .debug_bounds("browser-audio-floating-preview")
                    .is_some(),
                expected != CursorStyle::OperationNotAllowed
            );
        };
        hover(blocked.center(), CursorStyle::OperationNotAllowed);
        hover(valid, CursorStyle::Arrow);
        if mode == EditorMode::Arrangement {
            hover(
                point(blocked.center().x, blocked.top() + px(1.0)),
                CursorStyle::Arrow,
            );
        }
        hover(blocked.center(), CursorStyle::OperationNotAllowed);
        visual.simulate_modifiers_change(Modifiers {
            alt: true,
            ..Default::default()
        });
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert_eq!(
                cx.active_drag_cursor_style(),
                Some(CursorStyle::OperationNotAllowed)
            )
        });
        visual.simulate_mouse_up(blocked.center(), MouseButton::Left, Modifiers::default());
        editor.read_with(&visual, |view, _| {
            assert!(view.browser.active_audio_drag.is_none());
            assert!(!view.first_sampler_pending_matches(1));
            assert_eq!(
                view.state.as_ref().unwrap().project.tracks(),
                model.project().tracks()
            );
        });
    }
}

#[gpui::test]
fn sampler_accepts_project_sample_external_path_clip_drops_and_slices_session_clip(
    cx: &mut TestAppContext,
) {
    let (handle, editor, tracks, _directory, path) =
        browser_drag_fixture_with_tracks(cx, &["audio", "sampler"]);
    cx.update_window(handle, |_, _, cx| {
        editor.update(cx, |view, cx| {
            let state = view.state.as_ref().unwrap();
            let mut model = Editor::new((*state.project).clone(), 16).unwrap();
            let Created::Asset(asset) = model
                .execute(Command::from(hex_project::ClipCommand::AddAsset {
                    path: path.clone(),
                    sample_rate: 48_000,
                    frames: 480,
                }))
                .unwrap()
            else {
                panic!("asset");
            };
            let Created::Clip(arr_clip) = model
                .execute(Command::from(hex_project::ClipCommand::PlaceClip {
                    track: tracks[0],
                    asset,
                    start: 0,
                    duration: 480,
                    source_offset: 0,
                    source_length: 480,
                    looping: false,
                }))
                .unwrap()
            else {
                panic!("arr clip");
            };
            let Created::Scene(scene) = model
                .execute(Command::from(hex_project::ClipCommand::AddScene {
                    name: "scene 1".into(),
                }))
                .unwrap()
            else {
                panic!("scene");
            };
            let Created::SessionClip(session_clip) = model
                .execute(Command::from(
                    hex_project::ClipCommand::CreateSessionAudioClip {
                        track: tracks[0],
                        scene,
                        name: "session".into(),
                        asset,
                        source_start: 0,
                        source_end: 480,
                    },
                ))
                .unwrap()
            else {
                panic!("session clip");
            };
            let Created::Device(sampler) = model
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertInstrument {
                        track: tracks[1],
                        state: hex_engine::default_native_device_state_for_class(
                            hex_engine::NativeDeviceClass::Instrument,
                            hex_lattice_contract::DeviceTypeId::from_static(
                                "hex.instrument.sampler",
                            ),
                        )
                        .unwrap(),
                    },
                ))
                .unwrap()
            else {
                panic!("sampler");
            };
            let project = Arc::new(model.project().clone());
            view.state = Some(Arc::new(ViewState {
                canonical_audio_source: None,
                comparison_audio: None,
                project,
                waveforms: Default::default(),
                source_overviews: Default::default(),
                audio_clip_waveforms: Default::default(),
                midi_preview: Arc::default(),
                gain_preview: state.gain_preview.clone(),
                timeline_frames: state.timeline_frames,
                can_undo: state.can_undo,
                can_redo: state.can_redo,
                revision: state.revision,
                unsaved: state.unsaved,
                document_path: state.document_path.clone(),
            }));
            let owner = hex_session::service::SamplerParameterOwner::Track(tracks[1]);

            // 1. Project Samples drag (project_asset = Some, browser_generation = None) loads into Sampler.
            let mut project_drag = sample_drag(view, path.clone());
            project_drag.project_asset = Some(asset);
            project_drag.browser_generation = None;
            view.begin_browser_audio_drag(&project_drag);
            view.drop_browser_sample_on_sampler(&project_drag, tracks[1], sampler, cx);
            assert!(
                view.first_sampler_pending_matches(1),
                "Project Samples drop must load into standalone Sampler: {:?}",
                view.error
            );
            view.retire_first_sampler_load();
            view.worker_requests_pending = 0;

            // 2. External Finder path drop loads into Sampler; multi-file drop rejects cleanly.
            view.drop_external_paths_on_sampler(&[path.clone(), path.clone()], owner, sampler, cx);
            assert!(view.error.is_some());
            assert_eq!(view.worker_requests_pending, 0);
            view.error = None;
            view.drop_external_paths_on_sampler(std::slice::from_ref(&path), owner, sampler, cx);
            assert!(
                view.first_sampler_pending_matches(2),
                "External path drop must load into Sampler: {:?}",
                view.error
            );
            view.retire_first_sampler_load();
            view.worker_requests_pending = 0;

            // 3. Arrangement clip drop loads clip's audio into Sampler.
            let generation = view.project_generation;
            let revision = view.state.as_ref().unwrap().revision;
            let arr_drag = crate::editor::drag::ClipDrag {
                project_generation: generation,
                revision,
                source_track: tracks[0],
                clip: arr_clip,
                group: Rc::new(std::cell::RefCell::new(Default::default())),
                position: crate::editor::drag::ClipPosition::Audio {
                    start: 0,
                    duration: 480,
                },
                grab_offset: Rc::new(std::cell::Cell::new(None)),
                snap_edge: Rc::new(std::cell::Cell::new(None)),
                source_span: Rc::new(std::cell::Cell::new(None)),
                capture: Rc::new(std::cell::Cell::new(None)),
                viewport_start: 0,
                viewport_length: 4800,
                scroll: Default::default(),
                snap_grid: view.timeline_nav.snap_grid,
                snap_modifier: Rc::new(std::cell::Cell::new(false)),
                copy_modifier: Rc::new(std::cell::Cell::new(false)),
                preview: Rc::new(std::cell::Cell::new(None)),
                destination: Rc::new(std::cell::Cell::new(None)),
                insertion_line_y: Rc::new(std::cell::Cell::new(None)),
                ghost_label: "loop.wav".into(),
                ghost_waveform: None,
                lane_hovered: Rc::new(std::cell::Cell::new(false)),
                last_pointer: Rc::new(std::cell::Cell::new(None)),
            };
            view.drop_arrangement_clip_on_sampler(&arr_drag, owner, sampler, cx);
            assert!(
                view.first_sampler_pending_matches(3),
                "Arrangement clip drop must load into Sampler: {:?}",
                view.error
            );
            view.retire_first_sampler_load();
            view.worker_requests_pending = 0;

            // 4. Session clip drop loads session audio clip into Sampler.
            let session_drag = crate::editor::console_clip_drag::ConsoleClipDrag {
                generation,
                revision,
                source_track: tracks[0],
                scene,
                clip: session_clip,
            };
            view.drop_session_clip_on_sampler(&session_drag, owner, sampler, cx);
            assert!(
                view.first_sampler_pending_matches(4),
                "Session clip drop must load into Sampler: {:?}",
                view.error
            );
            view.retire_first_sampler_load();
            view.worker_requests_pending = 0;

            // 5. Session audio clip `slice_to_sampler` succeeds.
            view.slice_to_sampler(generation, revision, session_clip, cx)
                .expect("Session audio clip must be sliceable to Sampler");
            assert!(view.first_sampler_pending_matches(5));
        });
    })
    .unwrap();
}
