use super::*;
use gpui::{AppContext, Empty, Modifiers, TestAppContext, VisualTestContext, point};
use hex_session::service::Service;

fn settle(editor: &gpui::Entity<EditorView>, visual: &mut VisualTestContext) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        visual.run_until_parked();
        let ready = editor.update(visual, |view, cx| {
            view.tick(cx);
            view.state.is_some()
                && !view.browser.preferences_loading
                && !view.browser.loading
                && !view.browser.file_transfer_pending
                && !view.browser.collecting_samples
                && !view.browser.folder_bookmark_pending
                && !view.browser.places_save_in_flight
                && view.browser.pending_places_save.is_none()
        });
        if ready {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "browser workers did not settle"
        );
        std::thread::yield_now();
    }
}

fn fixture(
    cx: &mut TestAppContext,
) -> (
    gpui::AnyWindowHandle,
    gpui::Entity<EditorView>,
    Arc<super::super::test_environment::Environment>,
    PathBuf,
) {
    cx.update(super::super::bind_editor_keys);
    let environment = super::super::test_environment::Environment::new().unwrap();
    let samples = environment.root().join("samples");
    std::fs::create_dir_all(samples.join("outer/nested")).unwrap();
    // A real small WAV exists before any startup/catalog/preview worker.
    let data = [0_u8; 48];
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36_u32 + data.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&48_000_u32.to_le_bytes());
    wav.extend_from_slice(&96_000_u32.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
    wav.extend_from_slice(&data);
    std::fs::write(samples.join("file.wav"), wav).unwrap();
    let handle = *cx.add_window(|_, _| Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_environment(
                    window,
                    cx,
                    Service::with_recovery(
                        48_000,
                        32,
                        8_000_000,
                        environment.root().join("recovery/untitled.hex-journal"),
                    )
                    .unwrap(),
                    Arc::clone(&environment),
                )
            })
        })
        .unwrap();
    editor.read_with(cx, |view, _| {
        assert!(Arc::ptr_eq(&environment, &view.test_environment));
        assert_eq!(
            view.browser.preferences_path,
            Some(environment.root().join("config/browser.json"))
        );
        assert_eq!(view.browser.directory, samples);
    });
    (handle, editor, environment, samples)
}

fn drag_row(visual: &mut VisualTestContext, row: usize, target: gpui::Point<gpui::Pixels>) {
    let from = visual
        .debug_bounds(
            [
                "browser-entry-0",
                "browser-entry-1",
                "browser-entry-2",
                "browser-entry-3",
            ][row],
        )
        .unwrap()
        .center();
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        from + point(px(12.0), px(0.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
}

#[test]
fn drag_captions_keep_the_native_file_or_directory_name_through_paint() {
    for (kind, name, expected) in [
        (
            EntryKind::WaveAudio,
            "Snare\u{2069}L.WAV",
            "Snare\u{2069}L.WAV",
        ),
        (EntryKind::Project, "My Mix.HEX", "My Mix.HEX"),
        (EntryKind::Directory, "DrumKits", "folder · DrumKits"),
    ] {
        assert_eq!(
            theme::text(drag_source_caption(kind, name)).as_ref(),
            expected
        );
    }
}

#[gpui::test]
fn long_places_list_supports_drag_scrolling_selection_and_picker(cx: &mut TestAppContext) {
    let (handle, editor, environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    settle(&editor, visual);
    let mut added = (0..32)
        .map(|i| {
            let folder = environment.root().join(format!("place-{i}"));
            std::fs::create_dir(&folder).unwrap();
            folder
        })
        .collect::<Vec<_>>();
    editor.update(visual, |view, cx| {
        view.browser_places_loaded(Ok(BrowserPlaces::new(added.clone()).unwrap()), cx);
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx)
    });
    settle(&editor, visual);
    let before = editor.read_with(visual, |view, _| {
        (
            format!("{:?}", view.state.as_ref().unwrap().project),
            view.state.as_ref().unwrap().revision,
            view.browser.playback_generation,
        )
    });
    let row = editor.read_with(visual, |view, cx| {
        view.browser_visible_entries(cx)
            .iter()
            .position(|entry| entry.path == samples.join("outer"))
            .unwrap()
    });
    let target = visual.debug_bounds("browser-place-0").unwrap().center();
    drag_row(visual, row, target);
    settle(&editor, visual);
    let saved = hex_preferences::load(&environment.root().join("config/browser.json")).unwrap();
    added.insert(0, samples.clone());
    added.push(samples.join("outer"));
    assert_eq!(saved.additional(), added);
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser.section, BrowserSection::Place(samples.clone()));
        assert_eq!(view.browser.search.read(cx).text(), "");
        assert_eq!(
            before,
            (
                format!("{:?}", view.state.as_ref().unwrap().project),
                view.state.as_ref().unwrap().revision,
                view.browser.playback_generation
            )
        );
        assert!(view.pending_requests.is_empty());
        assert!(view.audio_pub.pending_audio_commands.is_empty());
    });

    visual.simulate_resize(gpui::size(px(960.), px(600.)));
    let sources = visual.debug_bounds("browser-sidebar-sources").unwrap();
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: sources.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-3000.))),
        ..Default::default()
    });
    visual.run_until_parked();
    let last = visual.debug_bounds("browser-place-33").unwrap();
    assert!(sources.contains(&last.center()));
    visual.simulate_click(last.center(), Modifiers::default());
    settle(&editor, visual);
    editor.read_with(visual, |view, _| {
        assert_eq!(
            view.browser.section,
            BrowserSection::Place(samples.join("outer"))
        );
    });

    let picked = samples.join("outer/nested");
    let add = visual.debug_bounds("browser-control-+").unwrap().center();
    assert!(sources.contains(&add));
    visual.simulate_click(add, Modifiers::default());
    assert!(visual.did_prompt_for_paths());
    visual.simulate_paths_selection(Some(vec![picked.clone()]));
    settle(&editor, visual);
    added.push(picked);
    let saved = hex_preferences::load(&environment.root().join("config/browser.json")).unwrap();
    assert_eq!(saved.additional(), added);
}

#[gpui::test]
fn file_moves_from_results_to_folder_and_place(cx: &mut TestAppContext) {
    let (handle, editor, environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let source = samples.join("file.wav");
    let folder = samples.join("outer");
    let moved = folder.join("file.wav");
    let offline = source.join("historical-take.wav");
    let bytes = std::fs::read(&source).unwrap();
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx);
        let catalog = view.browser.samples.catalog_mut();
        catalog.add_tag(&source, "kick").unwrap();
        catalog.add_tag(&offline, "archived").unwrap();
        catalog.add_to_collection("favorites", &offline).unwrap();
    });
    settle(&editor, visual);

    let gate = environment.gate_next_catalog_save();
    editor.update(visual, |view, cx| view.refresh_sample_catalog(cx));
    visual.run_until_parked();
    assert!(gate.reached.load(Ordering::Acquire));

    let row = row_for(&editor, visual, &source);
    let target = visual.debug_bounds("browser-entry-0").unwrap().center();
    drag_row(visual, row, target);
    settle(&editor, visual);
    gate.release();
    settle_catalog(&editor, visual);
    assert!(!source.exists());
    assert_eq!(std::fs::read(&moved).unwrap(), bytes);
    let saved = hex_library::catalog::SampleCatalog::load(
        &environment.root().join("config/browser.samples-v1.db"),
    )
    .unwrap();
    assert!(
        saved
            .tags_for(&offline)
            .is_some_and(|tags| tags.contains("archived")),
        "moving a single file rewrote the tag on another missing sample"
    );
    assert!(
        saved
            .collection_members("favorites")
            .unwrap()
            .contains(&offline)
    );
    assert!(saved.tags_for(&moved.join("historical-take.wav")).is_none());
    editor.update(visual, |view, cx| {
        assert!(
            view.browser
                .samples
                .catalog
                .tags_for(&moved)
                .unwrap()
                .contains("kick")
        );
        assert!(
            !view
                .browser_visible_entries(cx)
                .iter()
                .any(|entry| entry.path == source)
        );
        view.toggle_browser_folder(folder.clone(), false, cx);
    });
    settle_catalog(&editor, visual);
    let row = row_for(&editor, visual, &moved);
    let target = visual.debug_bounds("browser-place-0").unwrap().center();
    drag_row(visual, row, target);
    settle_catalog(&editor, visual);
    assert!(!moved.exists());
    assert_eq!(std::fs::read(&source).unwrap(), bytes);
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser.section, BrowserSection::Place(samples.clone()));
        assert!(
            view.browser_visible_entries(cx)
                .iter()
                .any(|entry| entry.path == source)
        );
        assert!(
            view.browser
                .samples
                .catalog
                .tags_for(&source)
                .unwrap()
                .contains("kick")
        );
        assert!(view.browser.active_audio_drag.is_none());
    });
}

#[gpui::test]
fn arrangement_clip_bounces_to_folder_and_place_using_clip_or_track_name(cx: &mut TestAppContext) {
    use hex_project::{ClipCommand, Command, Created, Editor, Project};
    use hex_session::service::Request;

    let (handle, editor, environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    // Import now derives the label from the stem. Use the placeholder
    // label to keep exercising the track-name fallback.
    let source = samples.join("clip.wav");
    let bytes = super::ui_test::mono_pcm_wav(96_000);
    std::fs::write(&source, &bytes).unwrap();

    let mut document = Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
    let Created::Imported { clip, track, asset } = document
        .execute(Command::from(ClipCommand::ImportPreparedAudioTrackAt {
            name: "kit".into(),
            before_track: None,
            start: 0,
            path: "samples/clip.wav".into(),
            source_sample_rate: 48_000,
            source_frames: 96_000,
            playback_frames: 96_000,
            conversion_version: hex_project::IDENTITY_CONVERSION,
        }))
        .unwrap()
    else {
        panic!("fixture must create a sample clip");
    };
    document
        .execute(Command::from(ClipCommand::SetAudioClipGain {
            clip,
            millidb: -6_000,
        }))
        .unwrap();
    let Created::Clip(named) = document
        .execute(Command::from(ClipCommand::PlaceClip {
            track,
            asset,
            start: 96_000,
            duration: 96_000,
            source_offset: 0,
            source_length: 96_000,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("fixture must place a second clip")
    };
    document
        .execute(Command::from(ClipCommand::RenameClip {
            clip: named,
            name: "bright hit".into(),
        }))
        .unwrap();
    document
        .execute(Command::from(ClipCommand::SetAudioClipGain {
            clip: named,
            millidb: -6_000,
        }))
        .unwrap();
    let occupied = samples.join("bright hit.wav");
    std::fs::write(&occupied, &bytes).unwrap();
    let project_path = environment.root().join("set.hex");
    hex_storage::save_new(&project_path, document.project()).unwrap();
    settle_catalog(&editor, visual);
    editor.update(visual, |view, _| {
        assert!(view.enqueue(Request::Open(project_path.clone())));
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        settle(&editor, visual);
        if editor.read_with(visual, |view, _| {
            view.state
                .as_ref()
                .and_then(|state| state.document_path.as_ref())
                == Some(&project_path)
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "fixture project did not open"
        );
    }
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx);
    });
    settle_catalog(&editor, visual);
    let before = editor.read_with(visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        (state.revision, Arc::clone(&state.project))
    });
    for (clip, selector_target, bounced) in [
        (clip, "browser-entry-0", samples.join("outer/kit.wav")),
        (named, "browser-place-0", samples.join("bright hit 2.wav")),
        (
            clip,
            "browser-section-devices",
            editor.read_with(visual, |view, _| view.library_folder().join("kit.wav")),
        ),
    ] {
        let selector = Box::leak(format!("clip-drag-surface-{}", clip.value()).into_boxed_str());
        let from = visual.debug_bounds(selector).unwrap().center();
        let target = visual.debug_bounds(selector_target).unwrap().center();
        visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            from + point(px(12.0), px(0.0)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        editor.read_with(visual, |view, _| {
            assert!(view.interaction.active_clip_drag.is_some());
        });
        let option = Modifiers {
            alt: true,
            ..Default::default()
        };
        visual.simulate_modifiers_change(option);
        visual.simulate_mouse_move(target, MouseButton::Left, option);
        visual.simulate_mouse_up(target, MouseButton::Left, option);
        visual.simulate_modifiers_change(Modifiers::default());
        settle_catalog(&editor, visual);
        editor.read_with(visual, |view, _| {
            assert!(view.error.is_none(), "bounce failed: {:?}", view.error);
        });
        let audio =
            hex_media::decode_wav_file(&bounced, hex_media::Limits::new(4_000_000, 480_000))
                .unwrap_or_else(|error| panic!("could not decode {}: {error}", bounced.display()));
        let original_level = 4_000.0 / 32_768.0;
        let baked = audio.audio().frames()[1_024][0];
        assert!((baked - original_level * 10_f32.powf(-6.0 / 20.0)).abs() < 0.001);
        assert!(audio.frames() >= 96_000);
        assert_eq!(std::fs::read(&occupied).unwrap(), bytes);
        assert_eq!(std::fs::read(&source).unwrap(), bytes);
        editor.read_with(visual, |view, _| {
            assert!(view.interaction.active_clip_drag.is_none());
            let state = view.state.as_ref().unwrap();
            assert_eq!(state.revision, before.0);
            assert_eq!(state.project, before.1);
        });
    }
    let from = visual
        .debug_bounds(Box::leak(
            format!("clip-drag-surface-{}", named.value()).into_boxed_str(),
        ))
        .unwrap()
        .center();
    let devices = visual
        .debug_bounds("browser-section-devices")
        .unwrap()
        .center();
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        from + point(px(12.), px(0.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    visual.simulate_mouse_move(devices, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(devices, MouseButton::Left, Modifiers::default());
    settle_catalog(&editor, visual);
    let path = editor.read_with(visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        view.library_folder().join("bright hit.hexclip")
    });
    let (saved, _) = hex_storage::library_item::load_with_token(&path).unwrap();
    assert_eq!(saved.tracks()[0].clips().len(), 1);
    let (_, preview) = hex_storage::library_item::preview(&path).unwrap();
    assert!((preview[1024][0] - 4000. / 32768. * 10_f32.powf(-6. / 20.)).abs() < 0.001);
    visual.simulate_click(devices, Modifiers::default());
    settle_catalog(&editor, visual);
    assert_eq!(row_for(&editor, visual, &path), 0);
    assert_eq!(row_for(&editor, visual, &path.with_file_name("kit.wav")), 1);
    {
        let _serial = hex_audio::worker_fixture::serial_output();
        let (mut output, mut backend) =
            hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
        editor.update(visual, |view, _| {
            view.audio = Some(crate::editor_backend::EditorAudio {
                control: output.take_client().unwrap(),
                sample_rate: 48_000,
                label: "test output".into(),
                spectrum_error: None,
                mode: hex_session::DocumentAudioMode::Resident,
            });
            view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::Resident;
        });
        let item = visual.debug_bounds("browser-entry-0").unwrap().center();
        visual.simulate_click(item, Modifiers::default());
        let deadline = crate::test_wait::hang_deadline();
        loop {
            visual.run_until_parked();
            let mut frames = [[0.; 2]; 64];
            backend.render(&mut frames).unwrap();
            if frames.iter().any(|frame| frame[0].abs() > 0.001) {
                break;
            }
            editor.read_with(visual, |view, _| {
                assert!(view.error.is_none(), "{:?}", view.error);
                assert_eq!(view.browser.playback_path.as_ref(), Some(&path));
            });
            assert!(std::time::Instant::now() < deadline, "silent clip preview");
            visual
                .executor()
                .advance_clock(std::time::Duration::from_millis(5));
        }
        editor.update(visual, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().revision, before.0);
            view.cancel_browser_sample_playback();
            view.audio.take().unwrap().control.close();
            view.browser.auto_audition = false;
        });
        backend.close();
    }

    let target = editor.read_with(visual, |view, _| {
        let lane = view.painted_track_drop_lane(track).unwrap();
        point(
            px(lane.left + lane.width * 0.8),
            px(lane.top + lane.height / 2.),
        )
    });
    let from = visual.debug_bounds("browser-entry-0").unwrap().center();
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        from + point(px(12.), px(0.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let preview = visual
        .debug_bounds("library-clip-waveform")
        .expect("saved audio should paint its waveform while held");
    let outline = visual.debug_bounds("library-clip-preview").unwrap();
    assert!(preview.size.width > px(5.));
    editor.read_with(visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, before.0);
        let lane = view.painted_track_drop_lane(track).unwrap();
        assert!((f32::from(outline.top()) - lane.top).abs() < 3.);
    });
    visual.simulate_mouse_move(from, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("library-clip-preview").is_none());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("library-clip-preview"), Some(outline));
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("library-clip-preview").is_none());
    let deadline = crate::test_wait::hang_deadline();
    loop {
        settle(&editor, visual);
        if editor.read_with(visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            let project = &view.state.as_ref().unwrap().project;
            assert_eq!(project.tracks().len(), 1);
            project.track(track).unwrap().clips().len() == 3
        }) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no added clip");
    }
}

#[gpui::test]
fn saved_midi_drag_shows_notes_and_matches_the_new_track_drop(cx: &mut TestAppContext) {
    use hex_project::{BeatTime, Command, Editor, MidiCommand, Project, TrackCommand};
    let (handle, editor, _environment, _) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    settle_catalog(&editor, visual);
    let mut image = Editor::new(Project::new(48000).unwrap(), 4).unwrap();
    image
        .execute(Command::from(TrackCommand::AddTrack {
            name: "pulse".into(),
        }))
        .unwrap();
    let track = image.project().tracks()[0].id();
    image
        .execute(Command::from(MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(2).unwrap(),
        }))
        .unwrap();
    let clip = image.project().tracks()[0].midi_clips()[0].id();
    image
        .execute(Command::from(MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    let folder = editor.read_with(visual, |view, _| view.library_folder());
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("pulse.hexclip");
    hex_storage::library_item::save_new(&path, image.project(), &[]).unwrap();
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Instruments, cx);
    });
    settle_catalog(&editor, visual);
    let row = row_for(&editor, visual, &path);
    let (lane, viewport) = editor.read_with(visual, |view, _| {
        (
            view.painted_arrangement_timeline().unwrap(),
            view.visible_viewport(view.state.as_ref().unwrap().timeline_frames),
        )
    });
    begin_folder_drag(visual, row);
    let target = point(px(lane.left + lane.width * 0.41), px(lane.top + 16.));
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let outline = visual
        .debug_bounds("library-clip-preview")
        .expect("held MIDI clip");
    assert!(visual.debug_bounds("library-clip-notes").is_some());
    visual.simulate_modifiers_change(Modifiers {
        platform: true,
        ..Modifiers::default()
    });
    visual.run_until_parked();
    let free = visual.debug_bounds("library-clip-preview").unwrap();
    assert!((f32::from(free.left() - target.x)).abs() <= 2.);
    visual.simulate_modifiers_change(Modifiers::default());
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("library-clip-preview"), Some(outline));
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    let deadline = crate::test_wait::hang_deadline();
    loop {
        settle(&editor, visual);
        if editor.read_with(visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            let project = &view.state.as_ref().unwrap().project;
            let Some(track) = project.tracks().first() else {
                return false;
            };
            let placed = &track.midi_clips()[0];
            let start = project.tempo_map().beat_to_frame(placed.start()).unwrap();
            let end = project
                .tempo_map()
                .beat_to_frame(BeatTime::from_raw(
                    placed.start().raw() + placed.length().raw(),
                ))
                .unwrap();
            let x = |frame| {
                lane.left + (frame - viewport.start) as f32 * lane.width / viewport.length as f32
            };
            assert!((f32::from(outline.left()) - x(start)).abs() <= 2.);
            assert!((f32::from(outline.right()) - x(end)).abs() <= 2.);
            true
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "MIDI drop did not arrive"
        );
    }
    assert!(visual.debug_bounds("library-clip-preview").is_none());
}

#[cfg(unix)]
#[gpui::test]
fn browser_moves_keep_open_document_and_relative_media_through_a_directory_alias(
    cx: &mut TestAppContext,
) {
    use hex_project::{Command, Editor, Project};
    let (handle, editor, environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let alias = environment.root().join("linked-samples");
    std::os::unix::fs::symlink(&samples, &alias).unwrap();
    let mut document = Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
    document
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrackAt {
                name: "kit".into(),
                before_track: None,
                start: 0,
                path: "file.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 24,
                playback_frames: 24,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap();
    let project_path = alias.join("set.hex");
    hex_storage::save_new(&project_path, document.project()).unwrap();
    settle_catalog(&editor, visual);
    editor.update(visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Open(project_path.clone())))
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        settle(&editor, visual);
        if editor.read_with(visual, |view, _| {
            view.state
                .as_ref()
                .and_then(|state| state.document_path.as_ref())
                == Some(&project_path)
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "fixture project did not open"
        );
    }
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx)
    });
    settle_catalog(&editor, visual);
    for name in ["file.wav", "set.hex"] {
        let source = samples.join(name);
        let bytes = std::fs::read(&source).unwrap();
        let row = row_for(&editor, visual, &source);
        let target = visual.debug_bounds("browser-entry-0").unwrap().center();
        drag_row(visual, row, target);
        settle(&editor, visual);
        assert!(
            source.is_file(),
            "moved the open project's {name} through a directory alias"
        );
        assert_eq!(std::fs::read(alias.join(name)).unwrap(), bytes);
        assert!(!samples.join("outer").join(name).exists());
        editor.read_with(visual, |view, _| {
            assert!(
                view.browser
                    .tree
                    .status
                    .as_deref()
                    .is_some_and(|s| s.contains("open project uses this file"))
            )
        });
    }
}

fn choose_browser_action(
    editor: &gpui::Entity<EditorView>,
    visual: &mut VisualTestContext,
    selector: &'static str,
    label: &str,
) {
    let point = visual.debug_bounds(selector).unwrap().center();
    visual.simulate_mouse_down(point, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(point, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    let index = editor.read_with(visual, |view, _| {
        view.interaction
            .context_menu
            .as_ref()
            .and_then(|menu| menu.items.iter().position(|item| item.label == label))
            .unwrap_or_else(|| panic!("missing browser action {label}"))
    });
    for _ in 0..index {
        visual.simulate_keystrokes("down");
    }
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
}

fn select_copy_row(
    editor: &gpui::Entity<EditorView>,
    visual: &mut VisualTestContext,
    path: &std::path::Path,
    shift: bool,
) {
    let index = row_for(editor, visual, path);
    let selector = Box::leak(format!("browser-entry-{index}").into_boxed_str());
    let point = visual.debug_bounds(selector).unwrap().center();
    visual.simulate_click(
        point,
        Modifiers {
            shift,
            ..Modifiers::default()
        },
    );
    visual.run_until_parked();
}

#[gpui::test]
fn result_shortcuts_duplicate_copy_and_paste_files_without_replacing(cx: &mut TestAppContext) {
    let (handle, editor, _environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx)
    });
    settle(&editor, visual);
    let file = samples.join("file.wav");
    let original = std::fs::read(&file).unwrap();
    let revision = editor.read_with(visual, |view, _| view.state.as_ref().unwrap().revision);
    select_copy_row(&editor, visual, &file, false);
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("secondary-d").unwrap(),
        is_held: true,
    });
    settle(&editor, visual);
    assert!(!samples.join("file copy.wav").exists());
    visual.simulate_keystrokes("secondary-d");
    settle(&editor, visual);
    assert_eq!(
        std::fs::read(samples.join("file copy.wav")).unwrap(),
        original
    );
    let folder = samples.join("outer");
    select_copy_row(&editor, visual, &file, false);
    visual.simulate_keystrokes("secondary-c");
    select_copy_row(&editor, visual, &folder, false);
    visual.simulate_keystrokes("secondary-v");
    settle(&editor, visual);
    assert_eq!(std::fs::read(folder.join("file.wav")).unwrap(), original);
    select_copy_row(&editor, visual, &folder, false);
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("secondary-v").unwrap(),
        is_held: true,
    });
    settle(&editor, visual);
    assert!(!folder.join("file copy.wav").exists());
    visual.simulate_keystrokes("secondary-v");
    settle(&editor, visual);
    assert_eq!(
        std::fs::read(folder.join("file copy.wav")).unwrap(),
        original
    );
    assert_eq!(std::fs::read(&file).unwrap(), original);
    editor.read_with(visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
    });
}

#[gpui::test]
fn copy_selection_pastes_both_files_and_rejects_a_changed_source(cx: &mut TestAppContext) {
    let (handle, editor, _environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let first = samples.join("file.wav");
    let last = samples.join("last.wav");
    let target = samples.join("outer");
    std::fs::copy(&first, &last).unwrap();
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx)
    });
    settle(&editor, visual);
    select_copy_row(&editor, visual, &first, false);
    select_copy_row(&editor, visual, &last, true);
    visual.simulate_keystrokes("secondary-c");
    select_copy_row(&editor, visual, &target, false);
    visual.simulate_keystrokes("secondary-v");
    settle(&editor, visual);
    assert!(target.join("file.wav").is_file() && target.join("last.wav").is_file());
    assert!(first.is_file() && last.is_file());
    std::fs::remove_file(&first).unwrap();
    std::fs::create_dir(&first).unwrap();
    select_copy_row(&editor, visual, &target, false);
    visual.simulate_keystrokes("secondary-v");
    settle(&editor, visual);
    assert!(!target.join("file copy.wav").exists());
    assert!(!target.join("last copy.wav").exists());
    editor.read_with(visual, |view, _| {
        assert!(
            view.browser
                .tree
                .status
                .as_deref()
                .is_some_and(|s| s.contains("copy stopped"))
        );
    });
}

#[gpui::test]
fn context_menu_duplicate_and_paste_keep_folder_contents(cx: &mut TestAppContext) {
    let (handle, editor, _environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let inside = PathBuf::from("nested/voice.hexpreset");
    let folder = samples.join("outer");
    std::fs::write(folder.join(&inside), b"preset").unwrap();
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx)
    });
    settle(&editor, visual);
    let choose = |visual: &mut VisualTestContext, path: &std::path::Path, label: &str| {
        let index = row_for(&editor, visual, path);
        let selector = Box::leak(format!("browser-entry-{index}").into_boxed_str());
        choose_browser_action(&editor, visual, selector, label);
        settle(&editor, visual);
    };
    choose(visual, &folder, "duplicate");
    let copy = samples.join("outer copy");
    assert_eq!(std::fs::read(copy.join(&inside)).unwrap(), b"preset");
    choose(visual, &folder, "copy");
    choose(visual, &copy, "paste");
    assert_eq!(
        std::fs::read(copy.join("outer").join(&inside)).unwrap(),
        b"preset"
    );
    std::fs::write(copy.join(&inside), b"changed").unwrap();
    assert_eq!(std::fs::read(folder.join(&inside)).unwrap(), b"preset");
}

#[gpui::test]
fn drag_selected_audio_files_into_a_folder_without_overwriting(cx: &mut TestAppContext) {
    let (handle, editor, _environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let first = samples.join("file.wav");
    let last = samples.join("last.wav");
    let target = samples.join("outer");
    std::fs::copy(&first, &last).unwrap();
    std::fs::write(target.join("last.wav"), b"keep").unwrap();
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx)
    });
    settle(&editor, visual);
    for collision in [true, false] {
        let destination = visual.debug_bounds("browser-entry-0").unwrap().center();
        let start = visual.debug_bounds("browser-entry-1").unwrap().center();
        let end = visual.debug_bounds("browser-entry-2").unwrap().center();
        visual.simulate_click(start, Modifiers::default());
        visual.simulate_click(
            end,
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        );
        visual.run_until_parked();
        drag_row(visual, 1, destination);
        settle(&editor, visual);
        if collision {
            assert!(first.is_file() && last.is_file());
            assert!(!target.join("file.wav").exists());
            assert_eq!(std::fs::read(target.join("last.wav")).unwrap(), b"keep");
            std::fs::remove_file(target.join("last.wav")).unwrap();
        }
    }
    assert!(!first.exists() && !last.exists());
    assert!(target.join("file.wav").is_file() && target.join("last.wav").is_file());
}

#[gpui::test]
fn drag_folder_and_saved_item_into_another_folder(cx: &mut TestAppContext) {
    let (handle, editor, _environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let target = samples.join("outer");
    let folder = samples.join("pads");
    std::fs::create_dir(&folder).unwrap();
    let kick = folder.join("kick.wav");
    std::fs::copy(samples.join("file.wav"), &kick).unwrap();
    let clip = samples.join("pattern.hexclip");
    let relative = PathBuf::from("samples/shared.wav");
    std::fs::create_dir_all(samples.join("samples")).unwrap();
    std::fs::copy(&kick, samples.join(&relative)).unwrap();
    let mut project =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 4).unwrap();
    project
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::ImportAudioTrack {
                path: relative.clone(),
                name: "shared".into(),
                sample_rate: 48_000,
                frames: 48,
            },
        ))
        .unwrap();
    let project = project.project();
    let asset = project.assets().next().unwrap().id();
    let fingerprint = hex_media::source_file_fingerprint(&kick, 4096, || false).unwrap();
    let project = project
        .clone()
        .with_asset_fingerprints([(asset, fingerprint)])
        .unwrap();
    // Historical clips share adjacent samples, including on Browser moves.
    let mut legacy = b"HEXCLP01".to_vec();
    legacy.extend(project.sample_rate().to_le_bytes());
    legacy.extend(0_u32.to_le_bytes());
    legacy.extend(hex_storage::encode(&project).unwrap());
    std::fs::write(&clip, legacy).unwrap();
    let original = std::fs::read(&clip).unwrap();
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx);
        view.browser
            .samples
            .catalog_mut()
            .add_tag(&kick, "drums")
            .unwrap();
    });
    settle(&editor, visual);
    for source in [&folder, &clip] {
        let row = row_for(&editor, visual, source);
        let destination = visual.debug_bounds("browser-entry-0").unwrap().center();
        if source == &clip {
            std::fs::create_dir_all(target.join("samples")).unwrap();
            std::fs::write(target.join(&relative), b"existing").unwrap();
            drag_row(visual, row, destination);
            settle(&editor, visual);
            assert_eq!(std::fs::read(&clip).unwrap(), original);
            assert_eq!(std::fs::read(target.join(&relative)).unwrap(), b"existing");
            std::fs::remove_file(target.join(&relative)).unwrap();
        }
        drag_row(visual, row, destination);
        settle(&editor, visual);
        assert!(!source.exists(), "failed to move {source:?}");
    }
    settle_catalog(&editor, visual);
    let moved = target.join("pads/kick.wav");
    assert_eq!(
        std::fs::read(&moved).unwrap(),
        std::fs::read(samples.join("file.wav")).unwrap()
    );
    assert_eq!(
        std::fs::read(target.join("pattern.hexclip")).unwrap(),
        original
    );
    assert_eq!(
        std::fs::read(target.join(&relative)).unwrap(),
        std::fs::read(samples.join(&relative)).unwrap()
    );
    editor.read_with(visual, |view, _| {
        assert!(
            view.browser
                .samples
                .catalog
                .tags_for(&moved)
                .is_some_and(|tags| tags.contains("drums"))
        );
    });
}

#[gpui::test]
fn manage_library_folders_from_the_header_and_folder_rows(cx: &mut TestAppContext) {
    let (handle, editor, _environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx)
    });
    settle(&editor, visual);
    let choose = |visual: &mut VisualTestContext, selector: &'static str, label: &str| {
        choose_browser_action(&editor, visual, selector, label);
    };
    let file = samples.join("file.wav");
    let row = row_for(&editor, visual, &file);
    let selector = Box::leak(format!("browser-entry-{row}").into_boxed_str());
    choose(visual, selector, "move to trash…");
    visual.simulate_prompt_answer("cancel");
    settle(&editor, visual);
    assert!(file.is_file());
    choose(visual, selector, "move to trash…");
    editor.update(visual, |view, cx| {
        view.request_browser_scan(samples.clone(), cx)
    });
    visual.simulate_prompt_answer("move to trash");
    settle(&editor, visual);
    assert!(file.is_file());
    editor.read_with(visual, |view, _| {
        assert_eq!(
            view.browser.tree.status.as_deref(),
            Some("file changed · choose it again")
        );
    });
    choose(visual, selector, "rename…");
    visual.simulate_input("hat");
    visual.simulate_keystrokes("enter");
    settle(&editor, visual);
    assert!(!file.exists());
    assert!(samples.join("hat.wav").is_file());
    choose(visual, "browser-folder-context", "new folder…");
    visual.simulate_input("beats");
    visual.simulate_keystrokes("enter");
    settle(&editor, visual);
    let folder = samples.join("beats");
    assert!(folder.is_dir());
    let row = row_for(&editor, visual, &folder);
    let selector = Box::leak(format!("browser-entry-{row}").into_boxed_str());
    choose(visual, selector, "new folder…");
    visual.simulate_input("kicks");
    visual.simulate_keystrokes("enter");
    settle(&editor, visual);
    assert!(folder.join("kicks").is_dir());
    choose(visual, selector, "rename…");
    visual.simulate_input("drums");
    visual.simulate_keystrokes("enter");
    settle(&editor, visual);
    let renamed = samples.join("drums");
    assert!(!folder.exists());
    assert!(renamed.join("kicks").is_dir());
    let row = row_for(&editor, visual, &renamed);
    let selector = Box::leak(format!("browser-entry-{row}").into_boxed_str());
    choose(visual, selector, "move to trash…");
    visual.simulate_prompt_answer("cancel");
    settle(&editor, visual);
    assert!(renamed.join("kicks").is_dir());
    choose(visual, selector, "move to trash…");
    editor.update(visual, |view, cx| {
        view.request_browser_scan(samples.clone(), cx)
    });
    visual.simulate_prompt_answer("move to trash");
    settle(&editor, visual);
    assert!(renamed.join("kicks").is_dir());
    editor.read_with(visual, |view, _| {
        assert_eq!(
            view.browser.tree.status.as_deref(),
            Some("folder changed · choose it again")
        );
    });
}

#[gpui::test]
fn browser_rename_edits_the_selected_file_and_preserves_its_suffix(cx: &mut TestAppContext) {
    let (handle, editor, _environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let source = samples.join("first.hexpreset");
    let other = samples.join("other.hexpreset");
    std::fs::write(&source, b"original").unwrap();
    std::fs::write(&other, b"existing").unwrap();
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx)
    });
    settle(&editor, visual);
    let index = row_for(&editor, visual, &source);
    let row = Box::leak(format!("browser-entry-{index}").into_boxed_str());
    let start = visual.debug_bounds(row).unwrap().center();
    visual.simulate_click(start, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("f2");
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-file-rename").is_none());
    for (name, key) in [
        ("cancelled", "escape"),
        ("first", "enter"),
        ("other", "enter"),
        ("warm", "enter"),
    ] {
        visual.simulate_keystrokes("cmd-r");
        visual.run_until_parked();
        let field = visual.debug_bounds("browser-file-rename").unwrap();
        assert_eq!(field.center().y, start.y);
        visual.simulate_input(name);
        visual.simulate_keystrokes(key);
        settle(&editor, visual);
        if name == "other" {
            assert!(visual.debug_bounds("browser-file-rename").is_some());
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
        }
    }
    assert_eq!(std::fs::read(other).unwrap(), b"existing");
    assert_eq!(
        std::fs::read(samples.join("warm.hexpreset")).unwrap(),
        b"original"
    );
    assert!(!source.exists());
    assert!(!samples.join("cancelled.hexpreset").exists());
}

#[gpui::test]
fn project_file_drop_reports_collision_and_can_be_retried(cx: &mut TestAppContext) {
    let (handle, editor, _environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let source = samples.join("set.hex");
    let destination = samples.join("outer/set.hex");
    std::fs::write(&source, b"source").unwrap();
    std::fs::write(&destination, b"existing").unwrap();
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx)
    });
    settle(&editor, visual);
    let row = row_for(&editor, visual, &source);
    let target = visual.debug_bounds("browser-entry-0").unwrap().center();
    drag_row(visual, row, target);
    settle(&editor, visual);
    assert_eq!(std::fs::read(&source).unwrap(), b"source");
    assert_eq!(std::fs::read(&destination).unwrap(), b"existing");
    editor.read_with(visual, |view, _| {
        assert!(
            view.browser
                .tree
                .status
                .as_ref()
                .unwrap()
                .contains("already exists")
        )
    });
    std::fs::remove_file(&destination).unwrap();
    drag_row(visual, row, target);
    settle(&editor, visual);
    assert!(!source.exists());
    assert_eq!(std::fs::read(destination).unwrap(), b"source");
}

fn row_for(
    editor: &gpui::Entity<EditorView>,
    visual: &mut VisualTestContext,
    path: &std::path::Path,
) -> usize {
    editor.read_with(visual, |view, cx| {
        view.browser_visible_entries(cx)
            .iter()
            .position(|entry| entry.path == path)
            .unwrap()
    })
}

fn begin_folder_drag(visual: &mut VisualTestContext, row: usize) {
    let from = visual
        .debug_bounds(
            [
                "browser-entry-0",
                "browser-entry-1",
                "browser-entry-2",
                "browser-entry-3",
            ][row],
        )
        .unwrap()
        .center();
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        from + point(px(12.0), px(0.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    assert!(visual.update(|_, cx| cx.has_active_drag()));
}

#[gpui::test]
fn nested_folder_duplicate_preserves_icon_order_and_reopens(cx: &mut TestAppContext) {
    let (handle, editor, environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    settle(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx)
    });
    settle(&editor, visual);
    let row = row_for(&editor, visual, &samples.join("outer"));
    let disclosure = visual
        .debug_bounds(["browser-disclosure-0", "browser-disclosure-1"][row])
        .unwrap()
        .center();
    visual.simulate_mouse_down(disclosure, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(disclosure, MouseButton::Left, Modifiers::default());
    let deadline = crate::test_wait::hang_deadline();
    loop {
        visual.run_until_parked();
        if editor.read_with(visual, |view, cx| {
            view.browser_visible_entries(cx)
                .iter()
                .any(|entry| entry.path == samples.join("outer/nested"))
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "nested_folder_duplicate_preserves_icon_order_and_reopens: hang guard expired"
        );
        std::thread::yield_now();
    }
    let row = row_for(&editor, visual, &samples.join("outer/nested"));
    let target = visual.debug_bounds("browser-places-drop").unwrap().center();
    drag_row(visual, row, target);
    let deadline = crate::test_wait::hang_deadline();
    loop {
        settle(&editor, visual);
        if editor.read_with(visual, |view, _| {
            view.browser.places.contains(&samples.join("outer/nested"))
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "nested_folder_duplicate_preserves_icon_order_and_reopens: hang guard expired"
        );
        std::thread::yield_now();
    }
    editor.update(visual, |view, cx| {
        view.set_browser_place_icon(samples.join("outer/nested"), Some("waveform"), cx)
    });
    settle(&editor, visual);
    let before = std::fs::read(environment.root().join("config/browser.json")).unwrap();
    let before_order = editor.read_with(visual, |view, _| view.browser.places.clone());
    let target = visual.debug_bounds("browser-places-drop").unwrap().center();
    drag_row(visual, row, target);
    // Run the actual background directory check to completion, even for duplicates.
    let deadline = crate::test_wait::hang_deadline();
    loop {
        visual.run_until_parked();
        if editor.read_with(visual, |view, _| !view.browser.folder_bookmark_pending) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "nested_folder_duplicate_preserves_icon_order_and_reopens: hang guard expired"
        );
        std::thread::yield_now();
    }
    settle(&editor, visual);
    assert_eq!(
        before,
        std::fs::read(environment.root().join("config/browser.json")).unwrap()
    );
    editor.read_with(visual, |view, _| {
        assert_eq!(view.browser.places, before_order);
        assert_eq!(
            view.browser
                .place_icons
                .get(&samples.join("outer/nested"))
                .map(String::as_str),
            Some("waveform")
        );
    });
    let reopened_handle = *visual.add_window(|_, _| Empty);
    let reopened = visual
        .update_window(reopened_handle, |_, window, cx| {
            window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_environment(
                    window,
                    cx,
                    Service::new(48_000, 32, 8_000_000).unwrap(),
                    Arc::clone(&environment),
                )
            })
        })
        .unwrap();
    let reopened_visual = &mut VisualTestContext::from_window(reopened_handle, visual);
    settle(&reopened, reopened_visual);
    reopened.read_with(reopened_visual, |view, _| {
        assert!(Arc::ptr_eq(&environment, &view.test_environment));
        assert_eq!(view.browser.places, before_order);
        assert_eq!(
            view.browser
                .place_icons
                .get(&samples.join("outer/nested"))
                .map(String::as_str),
            Some("waveform")
        );
    });
}

#[gpui::test]
fn cancelled_outside_stale_and_missing_folder_do_not_bookmark(cx: &mut TestAppContext) {
    let (handle, editor, environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    settle(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx)
    });
    settle(&editor, visual);
    let before = editor.read_with(visual, |view, _| {
        (
            view.browser.places.clone(),
            format!("{:?}", view.state.as_ref().unwrap().project),
            view.state.as_ref().unwrap().revision,
        )
    });
    let row = row_for(&editor, visual, &samples.join("outer"));
    // Actual Escape retires the GPUI drag before a later Places release.
    begin_folder_drag(visual, row);
    visual.simulate_keystrokes("escape");
    assert!(!visual.update(|_, cx| cx.has_active_drag()));
    let target = visual.debug_bounds("browser-places-drop").unwrap().center();
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    drag_row(visual, row, point(px(1000.0), px(5.0)));
    assert!(!visual.update(|_, cx| cx.has_active_drag()));
    // A source change during a held drag invalidates the old visible-row payload.
    begin_folder_drag(visual, row);
    visual.simulate_keystrokes("cmd-f");
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    settle(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx)
    });
    settle(&editor, visual);
    let row = row_for(&editor, visual, &samples.join("outer"));
    begin_folder_drag(visual, row);
    std::fs::remove_dir_all(samples.join("outer")).unwrap();
    let target = visual.debug_bounds("browser-places-drop").unwrap().center();
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    let deadline = crate::test_wait::hang_deadline();
    loop {
        visual.run_until_parked();
        if editor.read_with(visual, |view, _| {
            view.browser
                .places_status
                .as_deref()
                .is_some_and(|message| message.starts_with("could not bookmark folder"))
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "cancelled_outside_stale_and_missing_folder_do_not_bookmark: hang guard expired"
        );
        std::thread::yield_now();
    }
    editor.read_with(visual, |view, _| {
        assert_eq!(
            before,
            (
                view.browser.places.clone(),
                format!("{:?}", view.state.as_ref().unwrap().project),
                view.state.as_ref().unwrap().revision
            )
        );
        assert!(view.pending_requests.is_empty());
        assert!(view.audio_pub.pending_audio_commands.is_empty());
    });
    assert!(!environment.root().join("config/browser.json").exists());
    assert!(!visual.update(|_, cx| cx.has_active_drag()));
}

#[gpui::test]
fn file_drop_is_not_a_bookmark_and_malformed_preferences_remain_untouched(cx: &mut TestAppContext) {
    let (handle, editor, environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    settle(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx)
    });
    settle(&editor, visual);
    let before = editor.read_with(visual, |view, _| {
        (
            view.browser.places.clone(),
            format!("{:?}", view.state.as_ref().unwrap().project),
            view.state.as_ref().unwrap().revision,
        )
    });
    let row = row_for(&editor, visual, &samples.join("file.wav"));
    let target = visual.debug_bounds("browser-places-drop").unwrap().center();
    drag_row(visual, row, target);
    settle(&editor, visual);
    editor.read_with(visual, |view, _| {
        assert_eq!(
            before,
            (
                view.browser.places.clone(),
                format!("{:?}", view.state.as_ref().unwrap().project),
                view.state.as_ref().unwrap().revision
            )
        );
        assert!(!view.browser.folder_bookmark_pending);
        assert!(view.pending_requests.is_empty());
        assert!(view.audio_pub.pending_audio_commands.is_empty());
    });
    let path = environment.root().join("config/browser.json");
    std::fs::write(&path, b"malformed settings must survive").unwrap();
    editor.update(visual, |view, cx| view.start_browser_places_load(cx));
    // This reload uses the actual error completion, rather than editing writability.
    let deadline = crate::test_wait::hang_deadline();
    loop {
        visual.run_until_parked();
        if editor.read_with(visual, |view, _| !view.browser.preferences_writable) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "file_drop_is_not_a_bookmark_and_malformed_preferences_remain_untouched: hang guard expired"
        );
        std::thread::yield_now();
    }
    let row = row_for(&editor, visual, &samples.join("outer"));
    drag_row(visual, row, target);
    settle(&editor, visual);
    assert_eq!(
        std::fs::read(path).unwrap(),
        b"malformed settings must survive"
    );
    editor.read_with(visual, |view, _| {
        assert_eq!(view.browser.places, before.0);
        assert!(
            view.browser
                .places_status
                .as_ref()
                .unwrap()
                .starts_with("could not load browser places")
        );
    });
    assert!(!visual.update(|_, cx| cx.has_active_drag()));
}

#[gpui::test]
fn bookmark_fixture_catalog_worker_retains_same_root_after_view_drop(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering;
    let (handle, editor, environment, samples) = fixture(cx);
    let root = environment.root().to_owned();
    let weak = Arc::downgrade(&environment);
    let gate = environment.gate_next_catalog_save();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    assert!(gate.reached.load(Ordering::Acquire));
    editor.read_with(&visual, |view, _| {
        assert!(Arc::ptr_eq(&environment, &view.test_environment));
        assert_eq!(view.browser.directory, samples);
        assert_eq!(
            view.browser
                .preferences_path
                .as_ref()
                .unwrap()
                .with_extension("samples-v1.db"),
            root.join("config/browser.samples-v1.db")
        );
    });
    visual.update(|window, cx| {
        let _ = window.replace_root(cx, |_, _| Empty);
    });
    let editor_weak = editor.downgrade();
    drop(editor);
    visual.update(|_, _| {});
    visual.run_until_parked();
    assert!(editor_weak.upgrade().is_none());
    drop(environment);
    assert_eq!(
        weak.strong_count(),
        1,
        "only actual catalog job retains the fixture root"
    );
    assert!(root.is_dir());
    gate.release();
    visual.run_until_parked();
    assert!(gate.finished.load(Ordering::Acquire));
    assert!(gate.save_succeeded.load(Ordering::Relaxed));
    assert!(gate.root_present_during_save.load(Ordering::Relaxed));
    visual.update(|_, _| {});
    assert!(weak.upgrade().is_none());
    let deadline = crate::test_wait::hang_deadline();
    while root.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "bookmark_fixture_catalog_worker_retains_same_root_after_view_drop: hang guard expired"
        );
        std::thread::yield_now();
    }
    visual.run_until_parked();
    assert!(!root.exists());
}

#[gpui::test]
fn folder_drag_feedback_and_geometry_are_stable_in_normal_and_compact_places(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    settle(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx)
    });
    settle(&editor, visual);
    for compact in [false, true] {
        if compact {
            let divider = visual
                .debug_bounds("browser-sidebar-resize")
                .unwrap()
                .center();
            visual.simulate_mouse_down(divider, MouseButton::Left, Modifiers::default());
            let minimum = divider - point(px(500.0), px(0.0));
            visual.simulate_mouse_move(minimum, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(minimum, MouseButton::Left, Modifiers::default());
        }
        let geometry = visual.debug_bounds("browser-place-0").unwrap();
        let row = row_for(&editor, visual, &samples.join("outer"));
        begin_folder_drag(visual, row);
        assert!(
            visual
                .debug_bounds("browser-folder-bookmark-ghost")
                .is_some()
        );
        let target = visual.debug_bounds("browser-places-drop").unwrap().center();
        visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
        assert_eq!(visual.debug_bounds("browser-place-0"), Some(geometry));
        assert_eq!(
            visual.rendered_background("browser-places-drop"),
            Some(rgb(theme::color_in(&*visual, theme::PaletteRole::Hover)).into())
        );
        visual.simulate_keystrokes("escape");
        visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert!(!visual.update(|_, cx| cx.has_active_drag()));
        assert_ne!(
            visual.rendered_background("browser-places-drop"),
            Some(rgb(theme::color_in(&*visual, theme::PaletteRole::Hover)).into())
        );
        assert_eq!(visual.debug_bounds("browser-place-0"), Some(geometry));
        editor.read_with(visual, |view, _| {
            assert_eq!(view.browser.places, vec![samples.clone()]);
            assert!(view.pending_requests.is_empty());
        });
    }
}

#[gpui::test]
fn existing_audio_device_escape_precede_folder_fallback_and_idle_escape_clears_query(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    settle(&editor, visual);
    visual.simulate_keystrokes("cmd-f");
    visual.simulate_input("file");
    settle(&editor, visual);
    let before = editor.read_with(visual, |view, _| {
        (
            format!("{:?}", view.state.as_ref().unwrap().project),
            view.state.as_ref().unwrap().revision,
        )
    });
    let row = row_for(&editor, visual, &samples.join("file.wav"));
    begin_folder_drag(visual, row);
    editor.read_with(visual, |view, _| {
        assert!(view.browser.active_audio_drag.is_some())
    });
    visual.simulate_keystrokes("escape");
    editor.read_with(visual, |view, cx| {
        assert!(
            view.browser.active_audio_drag.is_none(),
            "existing audio cancellation branch must run"
        );
        assert_eq!(
            view.browser.search.read(cx).text(),
            "file",
            "audio cancellation precedes query clearing"
        );
    });
    let target = visual.debug_bounds("browser-places-drop").unwrap().center();
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("cmd-f");
    visual.simulate_input("sine");
    settle(&editor, visual);
    let device = visual
        .debug_bounds("browser-device-instrument-hex.test.sine")
        .unwrap()
        .center();
    visual.simulate_mouse_down(device, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        device + point(px(12.0), px(0.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    editor.read_with(visual, |view, _| {
        assert!(view.device_panel.active_native_drag.is_some())
    });
    assert!(visual.update(|_, cx| cx.has_active_drag()));
    visual.simulate_keystrokes("escape");
    editor.read_with(visual, |view, cx| {
        assert!(
            view.device_panel.active_native_drag.is_none(),
            "existing device cancellation branch must run"
        );
        assert_eq!(view.browser.search.read(cx).text(), "sine");
    });
    assert!(!visual.update(|_, cx| cx.has_active_drag()));
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("cmd-f");
    visual.simulate_input("query");
    assert!(!visual.update(|_, cx| cx.has_active_drag()));
    visual.simulate_keystrokes("escape");
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser.search.read(cx).text(), "");
        assert_eq!(
            before,
            (
                format!("{:?}", view.state.as_ref().unwrap().project),
                view.state.as_ref().unwrap().revision
            )
        );
        assert_eq!(view.browser.places, vec![samples.clone()]);
        assert!(view.pending_requests.is_empty());
        assert!(view.audio_pub.pending_audio_commands.is_empty());
    });
}

#[gpui::test]
fn folder_validation_job_retains_root_after_view_and_caller_drop(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering;
    let (handle, editor, environment, samples) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    settle(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx)
    });
    settle(&editor, &mut visual);
    let root = environment.root().to_owned();
    let weak = Arc::downgrade(&environment);
    let gate = environment.gate_next_folder_validation();
    let row = row_for(&editor, &mut visual, &samples.join("outer"));
    let target = visual.debug_bounds("browser-places-drop").unwrap().center();
    drag_row(&mut visual, row, target);
    assert!(gate.reached.load(Ordering::Acquire));
    assert!(!gate.finished.load(Ordering::Acquire));
    let editor_weak = editor.downgrade();
    visual.update(|window, cx| {
        let _ = window.replace_root(cx, |_, _| Empty);
    });
    drop(editor);
    drop(environment);
    visual.update(|_, _| {});
    visual.run_until_parked();
    assert!(editor_weak.upgrade().is_none());
    assert_eq!(
        weak.strong_count(),
        1,
        "only actual metadata job retains the root"
    );
    assert!(samples.join("outer").is_dir());
    gate.release();
    visual.run_until_parked();
    assert!(gate.finished.load(Ordering::Acquire));
    assert!(gate.validation_succeeded.load(Ordering::Relaxed));
    assert!(gate.root_present_during_validation.load(Ordering::Relaxed));
    visual.update(|_, _| {});
    assert!(weak.upgrade().is_none());
    let deadline = crate::test_wait::hang_deadline();
    while root.exists() {
        assert!(std::time::Instant::now() < deadline, "owned root cleanup");
        std::thread::yield_now();
    }
    visual.run_until_parked();
    assert!(!root.exists());
}

fn settle_catalog(editor: &gpui::Entity<EditorView>, visual: &mut VisualTestContext) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        settle(editor, visual);
        if editor.read_with(visual, |view, _| !view.browser.samples.history_loading()) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "sample catalog did not settle"
        );
        std::thread::yield_now();
    }
}

#[gpui::test]
fn moved_place_shows_missing_and_relocates_with_icon_order_and_samples(cx: &mut TestAppContext) {
    let (handle, editor, environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let old = environment.root().join("library/drums");
    let new = environment.root().join("moved/drums");
    std::fs::create_dir_all(old.join("kicks")).unwrap();
    std::fs::copy(samples.join("file.wav"), old.join("kicks/kick.wav")).unwrap();
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.browser.places.push(old.clone());
        view.queue_browser_places_save(cx);
        view.refresh_sample_catalog(cx);
    });
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.set_browser_place_icon(old.clone(), Some("waveform"), cx);
        view.select_browser_source(BrowserSection::Place(old.clone()), cx);
    });
    settle_catalog(&editor, visual);
    let index = editor.read_with(visual, |view, _| {
        assert!(!view.browser_place_missing(&old));
        assert!(
            view.browser
                .samples
                .catalog
                .record(&old.join("kicks/kick.wav"))
                .is_some_and(|record| record.fingerprint.is_some())
        );
        view.browser
            .places
            .iter()
            .position(|place| *place == old)
            .unwrap()
    });

    std::fs::create_dir_all(new.parent().unwrap()).unwrap();
    std::fs::rename(&old, &new).unwrap();
    editor.update(visual, |view, cx| view.refresh_sample_catalog(cx));
    settle_catalog(&editor, visual);
    editor.read_with(visual, |view, _| assert!(view.browser_place_missing(&old)));
    let labels = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_browser_place_icons(old.clone(), point(px(10.0), px(10.0)), window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .map(|item| item.label)
                .collect::<Vec<_>>()
        })
    });
    assert!(labels.contains(&"relocate…"));
    editor.update(visual, |view, cx| {
        view.interaction.context_menu = None;
        // Relocating onto an existing place is refused without changes.
        view.relocate_browser_place(old.clone(), samples.clone(), cx);
        assert_eq!(view.browser.places[index], old);
        view.relocate_browser_place(old.clone(), new.clone(), cx);
    });
    settle_catalog(&editor, visual);
    editor.read_with(visual, |view, _| {
        assert_eq!(view.browser.places[index], new);
        assert!(!view.browser.places.contains(&old));
        assert_eq!(
            view.browser.place_icons.get(&new).map(String::as_str),
            Some("waveform")
        );
        assert_eq!(view.browser.section, BrowserSection::Place(new.clone()));
        assert!(!view.browser_place_missing(&new) && !view.browser_place_missing(&old));
        let moved = new.join("kicks/kick.wav");
        assert!(view.browser.samples.catalog.record(&moved).is_some());
        assert!(
            view.browser
                .samples
                .catalog
                .entries()
                .iter()
                .all(|entry| !entry.path.starts_with(&old))
        );
    });
    let saved = hex_preferences::load(&environment.root().join("config/browser.json")).unwrap();
    assert!(saved.additional().contains(&new) && !saved.additional().contains(&old));
    assert_eq!(saved.icon(&new), Some("waveform"));
    assert!(
        new.join("kicks/kick.wav").is_file() && !old.exists(),
        "relocation never moves sample files"
    );
}

#[gpui::test]
fn sample_permission_recovery_card_opens_settings_retries_and_dismisses_subdir_notice(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    settle(&editor, visual);
    settle_catalog(&editor, visual);

    // 1. Sample scan passes `home` so `<home>/Music/Music` is skipped silently while
    //    real user samples under `<home>/Music/Samples` remain indexed.
    let (home, music) = editor.read_with(visual, |view, _| {
        (view.browser.home.clone(), view.browser.music.clone())
    });
    assert_eq!(music, home.join("Music"));
    std::fs::create_dir_all(music.join("Music")).unwrap();
    std::fs::create_dir_all(music.join("Samples")).unwrap();
    let wav = std::fs::read(samples.join("file.wav")).unwrap();
    std::fs::write(music.join("Music/apple.wav"), &wav).unwrap();
    let user_kick = music.join("Samples/kick.wav");
    std::fs::write(&user_kick, &wav).unwrap();
    editor.update(visual, |view, cx| {
        if !view.browser.places.contains(&music) {
            view.browser.places.push(music.clone());
        }
        view.select_browser_source(BrowserSection::Samples, cx);
        view.refresh_sample_catalog(cx);
    });
    settle_catalog(&editor, visual);
    editor.read_with(visual, |view, _| {
        assert!(view.browser.samples.status.is_none());
        assert!(view.browser.samples.permission_denied_roots.is_empty());
        assert!(view.browser.samples.permission_denied_subdirs.is_empty());
        assert!(
            view.browser
                .samples
                .catalog
                .entries()
                .iter()
                .any(|entry| entry.path == user_kick)
        );
        assert!(
            view.browser
                .samples
                .catalog
                .entries()
                .iter()
                .all(|entry| !entry.path.starts_with(music.join("Music")))
        );
    });

    // 2. Root permission denial renders recovery card with open settings + retry.
    editor.update(visual, |view, cx| {
        view.browser.samples.permission_denied_roots = vec![samples.clone()];
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("browser-sample-permission-card")
            .is_some()
    );

    #[cfg(target_os = "macos")]
    {
        let open_btn = visual
            .debug_bounds("browser-sample-open-settings")
            .expect("open settings button")
            .center();
        visual.simulate_mouse_down(open_btn, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(open_btn, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual.opened_url().as_deref(),
            Some(samples::MACOS_FILES_AND_FOLDERS_SETTINGS_URL)
        );
    }

    let retry_btn = visual
        .debug_bounds("browser-sample-retry-access")
        .expect("retry button")
        .center();
    visual.simulate_mouse_down(retry_btn, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(retry_btn, MouseButton::Left, Modifiers::default());
    settle_catalog(&editor, visual);
    editor.read_with(visual, |view, _| {
        assert!(view.browser.samples.permission_denied_roots.is_empty());
    });
    assert!(
        visual
            .debug_bounds("browser-sample-permission-card")
            .is_none()
    );

    // 3. Subfolder permission notice can be dismissed cleanly.
    editor.update(visual, |view, cx| {
        view.browser.samples.permission_denied_subdirs = vec![samples.join("locked")];
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("browser-sample-subdir-permission-notice")
            .is_some()
    );
    let dismiss_btn = visual
        .debug_bounds("browser-sample-dismiss-subdir-notice")
        .expect("dismiss button")
        .center();
    visual.simulate_mouse_down(dismiss_btn, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(dismiss_btn, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("browser-sample-subdir-permission-notice")
            .is_none()
    );
}

#[gpui::test]
fn folder_permission_denied_renders_recovery_card_opens_settings_and_retries(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    settle(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx);
    });
    settle(&editor, visual);

    // Deliver a PermissionDenied folder scan error for the current scan generation.
    editor.update(visual, |view, cx| {
        let generation = view.browser.scans.generation;
        view.browser_scan_finished(
            ScanRequest {
                generation,
                directory: samples.clone(),
            },
            Err(ScanError::ReadDirectory {
                path: samples.clone(),
                source: std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "operation not permitted",
                ),
            }),
            cx,
        );
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(visual, |view, _| {
        assert!(view.browser.error_permission_denied);
        assert!(view.browser.listing.is_none());
    });
    assert!(
        visual
            .debug_bounds("browser-folder-permission-card")
            .is_some()
    );

    #[cfg(target_os = "macos")]
    {
        let open_btn = visual
            .debug_bounds("browser-folder-open-settings")
            .expect("open settings button")
            .center();
        visual.simulate_mouse_down(open_btn, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(open_btn, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual.opened_url().as_deref(),
            Some(samples::MACOS_FILES_AND_FOLDERS_SETTINGS_URL)
        );
    }

    // Retry re-scans the folder and clears the permission card once readable.
    let retry_btn = visual
        .debug_bounds("browser-folder-retry-access")
        .expect("retry button")
        .center();
    visual.simulate_mouse_down(retry_btn, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(retry_btn, MouseButton::Left, Modifiers::default());
    settle(&editor, visual);
    settle_catalog(&editor, visual);
    editor.read_with(visual, |view, _| {
        assert!(!view.browser.error_permission_denied);
        assert!(view.browser.error.is_none());
        assert!(view.browser.listing.is_some());
    });
    assert!(
        visual
            .debug_bounds("browser-folder-permission-card")
            .is_none()
    );
}

#[gpui::test]
fn projects_folder_picker_persists_and_projects_reopens_the_root(cx: &mut TestAppContext) {
    let (handle, editor, environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    settle(&editor, visual);
    let root = environment.root().join("Projects");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("Song_b1.hex"), []).unwrap();
    editor.update(visual, |view, cx| view.choose_projects_folder(cx));
    visual.simulate_paths_selection(Some(vec![root.clone()]));
    settle(&editor, visual);
    let saved = hex_preferences::load(&environment.root().join("config/browser.json")).unwrap();
    assert_eq!(saved.projects_folder(), Some(root.as_path()));
    editor.update(visual, |view, cx| {
        view.choose_projects_folder(cx);
        view.select_browser_source(BrowserSection::Place(samples), cx);
    });
    visual.simulate_paths_selection(None);
    settle(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Projects, cx)
    });
    settle(&editor, visual);
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser.directory, root);
        assert!(
            view.browser_visible_entries(cx)
                .iter()
                .any(|entry| entry.path == root.join("Song_b1.hex"))
        );
    });
}

#[gpui::test]
fn projects_reveal_clicked_folder_and_file_without_opening(cx: &mut TestAppContext) {
    use crate::editor::context_menu::EditorContextAction;

    let (handle, editor, environment, _) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let root = environment.root().join("Projects");
    let folder = root.join("Song");
    let project = root.join("Other_b1.hex");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(&project, b"version").unwrap();
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.set_projects_folder(Some(root), cx);
        view.select_browser_source(BrowserSection::Projects, cx);
    });
    settle(&editor, visual);
    for path in [&folder, &project] {
        let index = row_for(&editor, visual, path);
        let row = ["browser-entry-0", "browser-entry-1"][index];
        let point = visual.debug_bounds(row).unwrap().center();
        visual.simulate_mouse_down(point, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(point, MouseButton::Right, Modifiers::default());
        editor.read_with(visual, |view, _| {
            let menu = view.interaction.context_menu.as_ref().unwrap();
            assert!(menu.items.iter().any(|item| {
                matches!(&item.action, EditorContextAction::RevealPath(target) if target == path)
            }));
            assert!(!view.persistence.opening_project);
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
    }
}

#[gpui::test]
fn project_folder_auditions_latest_mix_without_selecting_or_opening_a_file(
    cx: &mut TestAppContext,
) {
    let (handle, editor, environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let root = environment.root().join("Projects");
    let song = root.join("first");
    let empty = root.join("second");
    let exports = song.join("exports");
    std::fs::create_dir_all(&exports).unwrap();
    std::fs::create_dir(&empty).unwrap();
    for folder in [&song, &empty] {
        std::fs::write(folder.join(".hex-project"), []).unwrap();
    }
    let mix = exports.join("mix.wav");
    let latest = exports.join(".hex-latest");
    std::fs::copy(samples.join("file.wav"), &mix).unwrap();
    std::fs::write(&latest, "mix.wav").unwrap();
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.set_projects_folder(Some(root), cx);
        view.select_browser_source(BrowserSection::Projects, cx);
        view.browser.auto_audition = false;
    });
    settle(&editor, visual);
    assert_eq!(row_for(&editor, visual, &song), 0);
    let row = visual.debug_bounds("browser-entry-0").unwrap();
    visual.simulate_click(row.center(), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser_selected_entry(cx).unwrap().path, song);
        assert!(view.browser_selected_sample(cx).is_none());
        assert!(!view.persistence.opening_project);
        assert!(view.browser.playback_path.is_none());
        assert_eq!(
            view.browser.preview_selected.as_ref().map(|key| &key.path),
            Some(&mix)
        );
    });
    let play = visual.debug_bounds("browser-audition-transport").unwrap();
    visual.simulate_click(play.center(), Modifiers::default());
    editor.read_with(visual, |view, _| {
        assert_eq!(view.browser.playback_path.as_ref(), Some(&mix));
    });
    let wave = visual.debug_bounds("browser-audition-waveform").unwrap();
    visual.simulate_click(wave.center(), Modifiers::default());
    editor.read_with(visual, |view, _| {
        assert!((view.browser.playback_fraction - 0.5).abs() < 0.02);
    });
    let next = exports.join("second mix.wav");
    std::fs::copy(&mix, &next).unwrap();
    std::fs::write(&latest, "second mix.wav").unwrap();
    editor.update(visual, |view, cx| {
        view.browser.auto_audition = true;
        view.move_browser_selection(true, cx);
        view.move_browser_selection(false, cx);
        view.move_browser_selection(true, cx);
    });
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser_selected_entry(cx).unwrap().path, empty);
        assert!(view.browser.preview_selected.is_none());
        assert!(view.browser.playback_path.is_none());
    });
    editor.update(visual, |view, cx| view.move_browser_selection(false, cx));
    visual.run_until_parked();
    editor.read_with(visual, |view, _| {
        assert_eq!(view.browser.playback_path.as_ref(), Some(&next));
        assert!(view.persistence.pending_open_path.is_none());
    });
}

#[gpui::test]
fn selected_project_folder_refreshes_when_an_export_finishes(cx: &mut TestAppContext) {
    let (handle, editor, environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    settle_catalog(&editor, visual);
    let root = environment.root().join("Projects");
    std::fs::create_dir(&root).unwrap();
    let run = |request, visual: &mut VisualTestContext| {
        editor.update(visual, |view, _| {
            let export = matches!(request, Request::Export(_));
            assert!(view.enqueue(request), "{:?}", view.error);
            view.persistence.export_pending = export;
        });
        let deadline = crate::test_wait::hang_deadline();
        loop {
            visual.run_until_parked();
            if editor.update(visual, |view, cx| {
                if view.tick(cx) {
                    cx.notify();
                }
                assert!(view.error.is_none(), "{:?}", view.error);
                view.worker_requests_pending == 0
                    && view.pending_requests.is_empty()
                    && !view.persistence.export_pending
            }) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "export fixture timed out"
            );
            std::thread::yield_now();
        }
        visual.run_until_parked();
    };
    run(Request::Import(samples.join("file.wav")), visual);
    run(
        Request::SaveProjectAs {
            path: root.join("song.hex"),
            include_bpm: false,
            extension_added: false,
        },
        visual,
    );
    editor.update(visual, |view, cx| {
        view.set_projects_folder(Some(root.clone()), cx);
        view.select_browser_source(BrowserSection::Projects, cx);
        view.browser.auto_audition = true;
    });
    settle(&editor, visual);
    let row = visual.debug_bounds("browser-entry-0").unwrap();
    visual.simulate_click(row.center(), Modifiers::default());
    visual.run_until_parked();
    for name in ["first.wav", "last.wav"] {
        run(Request::Export(environment.root().join(name)), visual);
        editor.read_with(visual, |view, _| {
            assert_eq!(
                view.browser.preview_selected.as_ref().map(|key| &key.path),
                Some(&root.join("song/exports").join(name))
            );
            assert!(
                view.browser.playback_path.is_none(),
                "an export must not start playback"
            );
        });
    }
}

#[gpui::test]
fn projects_double_click_starts_project_open(cx: &mut TestAppContext) {
    check_project_folder_open(cx, "song_b1.hex", false);
}

#[gpui::test]
fn projects_double_click_opens_a_single_unnumbered_project(cx: &mut TestAppContext) {
    check_project_folder_open(cx, "song.hex", true);
}

fn check_project_folder_open(cx: &mut TestAppContext, name: &str, marked: bool) {
    let (handle, editor, environment, _) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let root = environment.root().join("Projects");
    let folder = root.join("renamed");
    std::fs::create_dir_all(&folder).unwrap();
    if marked {
        std::fs::write(folder.join(".hex-project"), []).unwrap();
    }
    let path = folder.join(name);
    std::fs::write(&path, []).unwrap();
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.set_projects_folder(Some(root), cx);
        view.select_browser_source(BrowserSection::Projects, cx);
    });
    settle(&editor, visual);
    let position = visual.debug_bounds("browser-entry-0").unwrap().center();
    visual.simulate_click(position, Modifiers::default());
    visual.simulate_event(gpui::MouseDownEvent {
        position,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        assert_eq!(
            view.browser.tree.disclosure(&folder),
            tree::Disclosure::Collapsed
        );
        assert!(
            view.persistence.pending_open_path.as_ref() == Some(&path)
                || view.persistence.project_open.busy()
                || view.persistence.opening_project,
            "expected project open, got {} {:?} {:?}",
            view.status,
            view.error,
            view.browser_selected_item(cx)
        );
    });
}

#[gpui::test]
fn projects_expand_and_drop_saved_track_without_opening_source(cx: &mut TestAppContext) {
    let (handle, editor, environment, _) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    settle(&editor, visual);
    visual.simulate_resize(gpui::size(px(1440.0), px(1100.0)));
    let root = environment.root().join("Projects");
    std::fs::create_dir(&root).unwrap();
    let mut model = hex_project::Editor::new(hex_project::Project::new(48000).unwrap(), 4).unwrap();
    for name in ["drums", "bass"] {
        model
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack { name: name.into() },
            ))
            .unwrap();
    }
    let bytes = hex_storage::encode(model.project()).unwrap();
    let path = root.join("song_b1.hex");
    std::fs::write(&path, &bytes).unwrap();
    std::fs::write(root.join("song_b2.hex"), b"invalid").unwrap();
    editor.update(visual, |view, cx| {
        view.set_projects_folder(Some(root), cx);
        view.select_browser_source(BrowserSection::Projects, cx);
    });
    settle(&editor, visual);
    assert!(
        !visual
            .rendered_monochrome_colors("browser-file-icon-0")
            .is_empty()
    );
    let arrow = visual
        .debug_bounds("browser-disclosure-0")
        .unwrap()
        .center();
    visual.simulate_click(arrow, Modifiers::default());
    visual.run_until_parked();
    assert!(
        !visual
            .rendered_monochrome_colors("saved-track-icon-0")
            .is_empty()
    );
    for (count, selector) in [(1, "saved-track-1"), (2, "saved-track-0")] {
        let from = visual.debug_bounds(selector).expect("saved track").center();
        let target = editor.read_with(visual, |view, cx| {
            assert_eq!(view.browser_scroll_row(1, cx), 3);
            let tracks = view.state.as_ref().unwrap().project.tracks();
            assert_eq!(tracks.len(), count - 1);
            let lane = if let Some(track) = tracks.first() {
                view.painted_track_drop_lane(track.id()).unwrap()
            } else {
                view.painted_arrangement_timeline().unwrap()
            };
            point(
                px(lane.left + lane.width / 2.0),
                px(lane.top + lane.height / 2.0),
            )
        });
        visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            from + point(px(12.0), px(0.0)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        if count == 2 {
            assert!(visual.debug_bounds("track-insert-preview").is_some());
        }
        visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        let deadline = crate::test_wait::hang_deadline();
        loop {
            visual.run_until_parked();
            if editor.update(visual, |view, cx| {
                view.tick(cx);
                assert!(view.error.is_none(), "{:?}", view.error);
                let state = view.state.as_ref().unwrap();
                assert!(state.document_path.is_none());
                if state.project.tracks().len() < count {
                    return false;
                }
                assert_eq!(state.project.tracks().len(), count);
                assert_eq!(state.project.tracks()[count - 1].name(), "bass");
                if count == 2 {
                    assert_eq!(state.project.tracks()[0].name(), "drums");
                }
                // The worker receipt precedes the frame that paints the new lane.
                cx.notify();
                true
            }) {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "no imported track");
            std::thread::yield_now();
        }
        visual.run_until_parked();
    }

    let (group, target) = fold_browser_target(&editor, visual);
    let from = visual.debug_bounds("saved-track-1").unwrap().center();
    let mods = Modifiers::default();
    visual.simulate_mouse_down(from, MouseButton::Left, mods);
    visual.simulate_mouse_move(from + point(px(12.), px(0.)), MouseButton::Left, mods);
    visual.simulate_mouse_move(target, MouseButton::Left, mods);
    visual.simulate_mouse_up(target, MouseButton::Left, mods);
    visual.run_until_parked();
    editor.read_with(visual, |v, _| {
        assert!(v.edit_pending(), "submit the group import")
    });
    super::super::track_reorder_ui_test::receive(visual, &editor);
    editor.read_with(visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        let child = p.track(v.selected_track.unwrap()).unwrap();
        assert_eq!(child.parent_group(), Some(group));
        assert!(child.name().starts_with("bass"));
        assert!(v.arrangement_track_visible(child.id()));
    });
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    visual.simulate_click(arrow, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("saved-track-0").is_none());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[gpui::test]
fn projects_stage_updates_selected_folders_only(cx: &mut TestAppContext) {
    use hex_preferences::ProjectStage;
    let (handle, editor, environment, _) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let root = environment.root().join("Projects");
    let folders = ["a", "b", "c"].map(|name| root.join(name));
    for folder in &folders {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join(".hex-project"), []).unwrap();
    }
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.set_projects_folder(Some(root), cx);
        view.select_browser_source(BrowserSection::Projects, cx);
    });
    settle(&editor, visual);
    let [first, middle, last] = ["browser-entry-0", "browser-entry-1", "browser-entry-2"]
        .map(|row| visual.debug_bounds(row).unwrap().center());
    let assign = |visual: &mut VisualTestContext, position, keys: &str| {
        visual.simulate_mouse_down(position, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(position, MouseButton::Right, Modifiers::default());
        visual.simulate_keystrokes(keys);
        settle(&editor, visual);
        let saved = hex_preferences::load(&environment.root().join("config/browser.json")).unwrap();
        folders.each_ref().map(|path| saved.project_stage(path))
    };
    visual.simulate_click(first, Modifiers::default());
    visual.simulate_click(
        last,
        Modifiers {
            platform: true,
            ..Default::default()
        },
    );
    let archived = Some(ProjectStage::Archived);
    assert_eq!(
        assign(visual, first, "up enter"),
        [archived, None, archived]
    );
    assert_eq!(assign(visual, last, "down enter"), [None; 3]);
    assert_eq!(assign(visual, middle, "up enter"), [None, archived, None]);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[gpui::test]
fn projects_rename_folder_preserves_stage_and_version_names(cx: &mut TestAppContext) {
    let (handle, editor, environment, _) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let root = environment.root().join("Projects");
    let source = root.join("Song.1");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join(".hex-project"), []).unwrap();
    std::fs::write(source.join("Song_b1.hex"), b"version").unwrap();
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.set_projects_folder(Some(root.clone()), cx);
        view.select_browser_source(BrowserSection::Projects, cx);
    });
    settle(&editor, visual);
    let index = row_for(&editor, visual, &source);
    let row = Box::leak(format!("browser-entry-{index}").into_boxed_str());
    let start = visual.debug_bounds(row).unwrap().center();
    let config = environment.root().join("config/browser.json");
    visual.simulate_mouse_down(start, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(start, MouseButton::Right, Modifiers::default());
    visual.simulate_keystrokes("up enter");
    settle(&editor, visual);
    assert!(visual.debug_bounds("browser-project-stage-0").is_some());
    let saved = hex_preferences::load(&config).unwrap();
    assert_eq!(
        saved.project_stage(&source),
        Some(hex_preferences::ProjectStage::Archived)
    );
    assert_eq!(saved.project_stage(&source.join("Song_b1.hex")), None);
    visual.simulate_click(start, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-r");
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-file-rename").is_some());
    visual.simulate_input("Remix.2");
    visual.simulate_keystrokes("enter");
    settle(&editor, visual);
    assert_eq!(
        std::fs::read(root.join("Remix.2/Song_b1.hex")).unwrap(),
        b"version"
    );
    let renamed = root.join("Remix.2");
    let saved = hex_preferences::load(&config).unwrap();
    assert_eq!(saved.project_stage(&source), None);
    assert_eq!(
        saved.project_stage(&renamed),
        Some(hex_preferences::ProjectStage::Archived)
    );
    visual.simulate_mouse_down(start, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(start, MouseButton::Right, Modifiers::default());
    visual.simulate_keystrokes("down enter");
    settle(&editor, visual);
    assert!(visual.debug_bounds("browser-project-stage-0").is_none());
    assert_eq!(
        hex_preferences::load(&config)
            .unwrap()
            .project_stage(&renamed),
        None
    );
}

#[gpui::test]
fn browser_preset_drag_to_folder_still_moves_the_file(cx: &mut TestAppContext) {
    let (handle, editor, _environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    let source = samples.join("warm.hexpreset");
    std::fs::write(&source, b"preserve these bytes").unwrap();
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx);
    });
    settle(&editor, visual);
    let row = row_for(&editor, visual, &source);
    let target = visual.debug_bounds("browser-entry-0").unwrap().center();
    drag_row(visual, row, target);
    settle_catalog(&editor, visual);
    assert!(!source.exists());
    assert_eq!(
        std::fs::read(samples.join("outer/warm.hexpreset")).unwrap(),
        b"preserve these bytes"
    );
    editor.read_with(visual, |view, _| {
        assert!(view.device_panel.active_native_drag.is_none());
        assert!(
            view.test_probes
                .last_enqueued_arrangement_device_drop
                .is_none()
        );
    });
}

#[gpui::test]
fn library_header_drop_saves_an_editable_track_and_imports_from_places(cx: &mut TestAppContext) {
    use hex_project::{Command, TrackCommand};
    let (handle, editor, _environment, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1440.0), px(1100.0)));
    settle_catalog(&editor, visual);
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::Place(samples.clone()), cx);
        assert!(
            view.enqueue(hex_session::service::Request::Edit(Command::from(
                TrackCommand::AddTrack { name: "pad".into() }
            )))
        );
    });
    let deadline = crate::test_wait::hang_deadline();
    let track = loop {
        settle_catalog(&editor, visual);
        if let Some(id) = editor.read_with(visual, |view, _| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .tracks()
                .first()
                .map(|t| t.id())
        }) {
            break id;
        }
        assert!(std::time::Instant::now() < deadline);
    };
    visual.run_until_parked();
    editor.update(visual, |_, cx| cx.notify());
    visual.simulate_resize(gpui::size(px(1441.0), px(1100.0)));
    visual.run_until_parked();
    let original = editor.read_with(visual, |view, _| view.state.as_ref().unwrap().revision);
    let from = super::super::track_reorder_ui_test::bounds(visual, track).center();
    let to = visual.debug_bounds("browser-place-0").unwrap().center();
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    settle_catalog(&editor, visual);
    editor.read_with(visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, original);
        assert!(view.error.is_none(), "{:?}", view.error);
    });
    assert!(
        samples.join("pad.hextrack").exists(),
        "no editable track saved"
    );
    let row = row_for(&editor, visual, &samples.join("pad.hextrack"));
    let target = editor.read_with(visual, |view, _| {
        let lane = view.painted_track_drop_lane(track).unwrap();
        point(
            px(lane.left + lane.width / 2.),
            px(lane.top + lane.height + 18.),
        )
    });
    drag_row(visual, row, target);
    let deadline = crate::test_wait::hang_deadline();
    loop {
        settle(&editor, visual);
        if editor.read_with(visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            view.state.as_ref().unwrap().project.tracks().len() == 2
        }) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no imported track");
    }
    let (parent, inside) = fold_browser_target(&editor, visual);
    let row = row_for(&editor, visual, &samples.join("pad.hextrack"));
    drag_row(visual, row, inside);
    let deadline = crate::test_wait::hang_deadline();
    loop {
        settle(&editor, visual);
        if editor.read_with(visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let p = &v.state.as_ref().unwrap().project;
            if p.tracks().len() < 4 {
                return false;
            }
            let track = p.track(v.selected_track.unwrap()).unwrap();
            assert_eq!(track.parent_group(), Some(parent));
            assert!(track.name().starts_with("pad"));
            assert!(v.arrangement_track_visible(track.id()));
            true
        }) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no library track");
    }
}

fn fold_browser_target(
    editor: &gpui::Entity<EditorView>,
    visual: &mut VisualTestContext,
) -> (hex_project::TrackId, gpui::Point<gpui::Pixels>) {
    editor.update(visual, |v, _| {
        let id = v.state.as_ref().unwrap().project.tracks()[0].id();
        assert!(
            v.enqueue(hex_session::service::Request::Edit(
                hex_project::TrackCommand::GroupTracks {
                    tracks: hex_project::TrackSelectionIds::new(&[id]).unwrap(),
                    name: "kit".into()
                }
                .into()
            ))
        );
    });
    super::super::track_reorder_ui_test::receive(visual, editor);
    let id = editor.update(visual, |v, cx| {
        let id = v.state.as_ref().unwrap().project.tracks()[0].id();
        v.timeline_nav.arrangement_focus.projection.toggle_fold(id);
        v.reconcile_arrangement_focus();
        cx.notify();
        id
    });
    visual.run_until_parked();
    editor.read_with(visual, |v, _| {
        let lane = v.painted_track_drop_lane(id).unwrap();
        (
            id,
            point(
                px(lane.left + lane.width * 0.4),
                px(lane.top + lane.height * 0.5),
            ),
        )
    })
}

#[gpui::test]
fn browser_sample_on_nested_folded_group_reveals_one_child(cx: &mut TestAppContext) {
    use super::super::track_reorder_ui_test::receive;
    use hex_session::service::Request;
    let (handle, editor, _env, samples) = fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1440.), px(1100.)));
    settle_catalog(&editor, visual);
    editor.update(visual, |v, cx| {
        v.select_browser_source(BrowserSection::Place(samples.clone()), cx);
        assert!(v.enqueue(Request::Edit(
            hex_project::TrackCommand::AddTrack { name: "row".into() }.into()
        )));
    });
    receive(visual, &editor);
    settle_catalog(&editor, visual);
    let (inner, _) = fold_browser_target(&editor, visual);
    let (outer, _) = fold_browser_target(&editor, visual);
    editor.update(visual, |v, cx| {
        v.timeline_nav
            .arrangement_focus
            .projection
            .toggle_fold(outer);
        v.reconcile_arrangement_focus();
        cx.notify()
    });
    visual.run_until_parked();
    let target = editor.read_with(visual, |v, _| {
        let lane = v.painted_track_drop_lane(inner).unwrap();
        point(
            px(lane.left + lane.width * 0.4),
            px(lane.top + lane.height * 0.5),
        )
    });
    let row = row_for(&editor, visual, &samples.join("file.wav"));
    drag_row(visual, row, target);
    editor.read_with(visual, |v, _| {
        assert!(v.edit_pending(), "submit the sample drop")
    });
    receive(visual, &editor);
    editor.read_with(visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        assert_eq!(p.tracks().len(), 4);
        let t = p.track(v.selected_track.unwrap()).unwrap();
        assert_eq!(t.parent_group(), Some(inner));
        assert!(t.clips()[0].start() > 0);
        assert!(v.arrangement_track_visible(t.id()));
        assert!(p.track(inner).unwrap().clips().is_empty());
    });
    editor.update(visual, |v, _| assert!(v.enqueue(Request::Undo)));
    receive(visual, &editor);
    editor.read_with(visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.tracks().len(), 3)
    });
}
