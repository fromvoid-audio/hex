//! Clipboard metadata is worker-owned; media and publication use existing owners.
use super::service_tests::{TestDir, next_event, wav_mono};
use super::*;
use hex_project::TrackSelectionIds;

fn run(service: &Service, request: Request) -> Event {
    service.submit(request).unwrap();
    let event = next_event(service);
    assert!(event.error.is_none(), "{:?}", event.error);
    event
}
fn request(event: &Event, action: TrackClipboardAction) -> Request {
    Request::TrackClipboard {
        project_generation: event
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .context()
            .project_generation,
        revision: event.state.revision,
        action,
    }
}
fn members(event: &Event) -> TrackSelectionIds {
    TrackSelectionIds::new(
        &event
            .state
            .project
            .tracks()
            .iter()
            .map(|t| t.id())
            .collect::<Vec<_>>(),
    )
    .unwrap()
}
#[test]
fn track_clipboard_copy_cut_paste_duplicate_reuses_missing_media_and_one_history_edge() {
    let dir = TestDir::new();
    let path = dir.0.join("original.wav");
    std::fs::write(&path, wav_mono(&[1000; 512])).unwrap();
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next_event(&service);
    let imported = run(&service, Request::Import(path.clone()));
    let original = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "empty".into(),
        })),
    );
    let asset = original.state.project.tracks()[0].clips()[0].asset();
    let copied = run(
        &service,
        request(&original, TrackClipboardAction::Copy(members(&original))),
    );
    assert_eq!(copied.state.revision, original.state.revision);
    assert_eq!(copied.state.project, original.state.project);
    std::fs::remove_file(path).unwrap();
    let pasted = run(
        &service,
        request(&copied, TrackClipboardAction::Paste { before: None }),
    );
    assert_eq!(pasted.state.project.tracks().len(), 4);
    assert_eq!(pasted.state.revision, copied.state.revision + 1);
    assert!(matches!(pasted.created, Some(Created::Tracks { .. })));
    assert!(Arc::ptr_eq(
        &pasted.state.waveforms[&asset],
        &imported.state.waveforms[&asset]
    ));
    let resident = |e: &Event| {
        let source = e.state.canonical_audio_source.as_ref().unwrap();
        let (_, crate::AudioSourceBinding::Resident(audio)) =
            source.required_sources().next().unwrap()
        else {
            panic!("pcm")
        };
        audio.clone()
    };
    assert!(resident(&pasted).shares_pcm_with(&resident(&original)));
    let undone = run(&service, Request::Undo);
    let mut expected = original.state.project.snapshot();
    expected.next_id = undone.state.project.snapshot().next_id;
    assert_eq!(undone.state.project.snapshot(), expected);
    let redone = run(&service, Request::Redo);
    assert_eq!(redone.state.project, pasted.state.project);
    let setup = run(
        &service,
        request(
            &redone,
            TrackClipboardAction::Duplicate {
                tracks: members(&original),
                without_clips: true,
            },
        ),
    );
    assert_eq!(setup.state.project.tracks().len(), 6);
    assert!(
        setup.state.project.tracks()[2..4]
            .iter()
            .all(|t| t.clips().is_empty() && t.midi_clips().is_empty())
    );
    let cut = run(
        &service,
        request(&setup, TrackClipboardAction::Cut(members(&original))),
    );
    assert_eq!(cut.state.project.tracks().len(), 4);
    let restored = run(
        &service,
        request(&cut, TrackClipboardAction::Paste { before: None }),
    );
    assert_eq!(restored.state.project.tracks().len(), 6);
    assert_eq!(restored.state.project.tracks()[4].clips().len(), 1);
    assert!(resident(&restored).shares_pcm_with(&resident(&original)));
}
#[test]
fn track_clipboard_stale_cut_preserves_previous_copy_and_replacement_clears_it() {
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let first = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "copied".into(),
        })),
    );
    let copy = run(
        &service,
        request(&first, TrackClipboardAction::Copy(members(&first))),
    );
    let second = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "keep".into(),
        })),
    );
    service
        .submit(request(&copy, TrackClipboardAction::Cut(members(&second))))
        .unwrap();
    let refused = next_event(&service);
    assert!(
        refused
            .error
            .as_deref()
            .unwrap()
            .contains("project changed")
    );
    assert_eq!(refused.state.project, second.state.project);
    let pasted = run(
        &service,
        request(&refused, TrackClipboardAction::Paste { before: None }),
    );
    let names: Vec<_> = pasted
        .state
        .project
        .tracks()
        .iter()
        .map(hex_project::Track::name)
        .collect();
    assert_eq!(names, ["copied", "keep", "copied 2"]);
    let new = run(
        &service,
        Request::NewWithAudioMode {
            reservation: None,
            mode: crate::DocumentAudioMode::Resident,
        },
    );
    service
        .submit(Request::TrackClipboard {
            project_generation: 1,
            revision: new.state.revision,
            action: TrackClipboardAction::Paste { before: None },
        })
        .unwrap();
    let empty = next_event(&service);
    assert!(
        empty
            .error
            .as_deref()
            .unwrap()
            .contains("clipboard is empty")
    );
    assert!(empty.state.project.tracks().is_empty());
}

#[test]
fn track_clipboard_full_midi_copy_renders_both_independent_instruments_across_note_off() {
    let service = Service::new(48_000, 32, 0).unwrap();
    let initial = next_event(&service);
    let inserted = run(
        &service,
        Request::InsertBrowserInstrumentTrack {
            project_generation: 0,
            revision: initial.state.revision,
            class: hex_engine::NativeDeviceClass::Instrument,
            type_id: hex_lattice_contract::DeviceTypeId::from_static("hex.test.sine"),
            new_track_gain: None,
            control: None,
        },
    );
    let track = inserted.state.project.tracks()[0].id();
    let placed = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: hex_project::BeatTime::ZERO,
            length: hex_project::BeatTime::ONE,
        })),
    );
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("clip")
    };
    let mut original = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: hex_project::BeatTime::ZERO,
            duration: hex_project::BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 80,
        })),
    );
    let mut copied = run(
        &service,
        request(
            &original,
            TrackClipboardAction::Duplicate {
                tracks: members(&original),
                without_clips: false,
            },
        ),
    );
    let mut before = original.playback.take().unwrap();
    let mut after = copied.playback.take().unwrap();
    before.apply(hex_engine::PlaybackCommand::PlayFrom(23_800));
    after.apply(hex_engine::PlaybackCommand::PlayFrom(23_800));
    let mut signal = false;
    for _ in 0..8 {
        let mut expected = [[0.0; 2]; 64];
        let mut actual = [[0.0; 2]; 64];
        before.render(&mut expected).unwrap();
        after.render(&mut actual).unwrap();
        signal |= expected.iter().flatten().any(|sample| *sample != 0.0);
        for (actual, expected) in actual.into_iter().zip(expected) {
            assert_eq!(actual, expected.map(|sample| sample * 2.0));
        }
    }
    assert!(signal, "actual prepared instrument output was exercised");
}

#[test]
fn grouping_commits_and_undo_redo_preserve_canonical_hierarchy() {
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next_event(&service);
    let added = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "child".into(),
        })),
    );
    let track = added.state.project.tracks()[0].id();
    let grouped = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[track]).unwrap(),
            name: "group".into(),
        })),
    );
    assert!(grouped.state.project.has_group_tracks());
    let undone = run(&service, Request::Undo);
    let mut before = added.state.project.snapshot();
    // Undo preserves the monotonic identity high-water mark.
    before.next_id = grouped.state.project.snapshot().next_id;
    assert_eq!(undone.state.project.snapshot(), before);
    let redone = run(&service, Request::Redo);
    assert_eq!(
        redone.state.project.snapshot(),
        grouped.state.project.snapshot()
    );
}

#[test]
fn saved_track_import_reads_relative_media_preserves_document_and_rejects_stale_sources() {
    let dir = TestDir::new();
    let path = dir.0.join("Song_b1.hex");
    let wav = dir.0.join("take.wav");
    let bytes = wav_mono(&[3000; 512]);
    std::fs::write(&wav, &bytes).unwrap();
    let mut source = hex_project::Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    source
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "take".into(),
            path: "take.wav".into(),
            sample_rate: 48_000,
            frames: 512,
        }))
        .unwrap();
    let original = hex_storage::encode(source.project()).unwrap();
    std::fs::write(&path, &original).unwrap();
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next_event(&service);
    let current = dir.0.join("current.hex");
    let initial = run(&service, Request::SaveNew(current.clone()));
    let track = saved_project_tracks(path.clone()).unwrap().remove(0);
    assert_eq!(track.name(), "take");
    let import = |event: &Event| {
        request(
            event,
            TrackClipboardAction::Import {
                source: track.clone(),
                before: None,
            },
        )
    };
    std::fs::remove_file(&wav).unwrap();
    service.submit(import(&initial)).unwrap();
    let refused = next_event(&service);
    assert!(refused.error.is_some());
    assert_eq!(refused.state.revision, initial.state.revision);
    assert!(refused.state.project.tracks().is_empty());
    std::fs::write(&wav, bytes).unwrap();
    let imported = run(&service, import(&initial));
    assert_eq!(imported.state.document_path.as_ref(), Some(&current));
    assert_eq!(imported.state.project.tracks().len(), 1);
    let clip = &imported.state.project.tracks()[0].clips()[0];
    assert_eq!(
        imported.state.project.asset(clip.asset()).unwrap().path(),
        wav
    );
    assert!(
        run(&service, Request::Undo)
            .state
            .project
            .tracks()
            .is_empty()
    );
    let redone = run(&service, Request::Redo);
    assert_eq!(
        redone.state.project.tracks(),
        imported.state.project.tracks()
    );
    let saved = run(&service, Request::SaveVersion(Default::default()));
    let opened = run(
        &service,
        Request::Open(saved.state.document_path.clone().unwrap()),
    );
    assert_eq!(
        opened.state.project.tracks(),
        imported.state.project.tracks()
    );
    assert_eq!(std::fs::read(&path).unwrap(), original);
    std::fs::write(&path, b"replaced").unwrap();
    service
        .submit(Request::TrackClipboard {
            project_generation: 1,
            revision: opened.state.revision,
            action: TrackClipboardAction::Import {
                source: track,
                before: None,
            },
        })
        .unwrap();
    let stale = next_event(&service);
    assert!(stale.error.as_deref().unwrap().contains("changed or moved"));
    assert_eq!(stale.state.project, opened.state.project);
}

fn saved_audio_group(dir: &TestDir) -> SavedTrack {
    use hex_project::{ClipCommand, TrackCommand};
    use std::fs;

    // Cross the real per-file byte ceiling with a sparse JUNK chunk, keeping
    // audio analysis small. The other group member should stay resident.
    let path = dir.0.join("large.wav");
    let mut wav = wav_mono(&[3000; 512]);
    fs::write(dir.0.join("small.wav"), &wav).unwrap();
    let padding = crate::resident_import::IMPORT_FILE_LIMIT as u32;
    wav.extend_from_slice(b"JUNK");
    wav.extend_from_slice(&padding.to_le_bytes());
    let size = wav.len() as u32 + padding;
    wav[4..8].copy_from_slice(&(size - 8).to_le_bytes());
    fs::write(&path, wav).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(u64::from(size))
        .unwrap();

    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    for file in ["large.wav", "small.wav"] {
        editor
            .execute(Command::from(ClipCommand::ImportAudioTrack {
                name: file.into(),
                path: file.into(),
                sample_rate: 48_000,
                frames: 512,
            }))
            .unwrap();
    }
    let ids = editor
        .project()
        .tracks()
        .iter()
        .map(|track| track.id())
        .collect::<Vec<_>>();
    editor
        .execute(Command::from(TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&ids).unwrap(),
            name: "group".into(),
        }))
        .unwrap();
    let song = dir.0.join("source.hex");
    fs::write(&song, hex_storage::encode(editor.project()).unwrap()).unwrap();
    let group = saved_project_tracks(song).unwrap().remove(0);
    assert_eq!(group.name(), "group");
    group
}

fn group_reservation() -> crate::SourcePlanReservation {
    let mut reservation = super::verified_source_tests::reservation(2);
    reservation.reader.reader.max_file_bytes = crate::MAX_STREAMED_FILE_BYTES;
    reservation
}

#[test]
fn saved_group_drop_streams_over_limit_audio_and_preserves_history() {
    let dir = TestDir::new();
    let group = saved_audio_group(&dir);
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next_event(&service);
    run(
        &service,
        Request::NewWithAudioMode {
            mode: crate::DocumentAudioMode::Resident,
            reservation: Some(group_reservation()),
        },
    );
    let before = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "existing".into(),
        })),
    );
    let imported = run(
        &service,
        request(
            &before,
            TrackClipboardAction::Import {
                source: group,
                before: None,
            },
        ),
    );
    assert!(imported.state.project.has_group_tracks());
    assert_eq!(imported.state.project.tracks().len(), 4);
    let check_sources = |event: &Event| {
        let sources = event
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .sources();
        assert_eq!(sources.len(), 2);
        for (id, binding) in sources {
            let asset = event.state.project.asset(*id).unwrap();
            assert_eq!(
                matches!(binding, crate::AudioSourceBinding::VerifiedFile(_)),
                asset.path().ends_with("large.wav")
            );
        }
    };
    check_sources(&imported);
    assert_eq!(
        run(&service, Request::Undo).state.project.tracks(),
        before.state.project.tracks()
    );
    let redo = run(&service, Request::Redo);
    assert_eq!(redo.state.project.tracks(), imported.state.project.tracks());
    check_sources(&redo);
}

#[test]
fn saved_group_drop_refusal_releases_both_banks_and_restores_the_epoch() {
    let dir = TestDir::new();
    let group = saved_audio_group(&dir);
    let mut session = Session::new_with_audio_mode(
        48_000,
        8,
        8_000_000,
        crate::DocumentAudioMode::Resident,
        Some(group_reservation()),
    )
    .unwrap();
    let epoch = session.semantic_source_epoch;
    let command = group
        .command(session.project(), None, None, None, || false)
        .unwrap();
    let refused = saved_track::with_media(&mut session, command, Vec::new(), |candidate, _, _| {
        assert_eq!(candidate.media.len(), 1);
        assert_eq!(candidate.verified_sources.len(), 1);
        assert_ne!(candidate.semantic_source_epoch, epoch);
        Err::<(), _>(SessionError::Invalid("refused publication"))
    });
    assert!(matches!(
        refused,
        Err(SessionError::Invalid("refused publication"))
    ));
    assert!(session.media.is_empty() && session.verified_sources.is_empty());
    assert_eq!(session.semantic_source_epoch, epoch);
    assert_eq!(session.resident_frames, 0);
}

#[test]
fn saved_tracks_that_shared_an_instrument_are_offered_as_a_group_holding_it() {
    use hex_project::{Created, DeviceCommand, MidiCommand};
    use std::fs;

    let dir = TestDir::new();
    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let mut ids = Vec::new();
    for name in ["keys", "player"] {
        let Created::Track(id) = editor
            .execute(Command::from(MidiCommand::AddMidiTrack {
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        ids.push(id);
    }
    editor
        .execute(Command::from(DeviceCommand::InsertInstrument {
            track: ids[0],
            state: hex_project::test_instrument_state().unwrap(),
        }))
        .unwrap();
    let source = editor.project().track(ids[0]).unwrap().source_id();
    editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track: ids[1],
                source,
            },
        ))
        .unwrap();
    let song = dir.0.join("shared.hex");
    let saved = hex_storage::encode(editor.project()).unwrap();
    fs::write(&song, &saved).unwrap();

    let tracks = saved_project_tracks(song.clone()).unwrap();
    assert_eq!(
        fs::read(&song).unwrap(),
        saved,
        "the saved project is only read"
    );
    let group = tracks.into_iter().next().unwrap();
    assert_eq!((group.name(), group.depth()), ("keys", 0));

    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    let before = next_event(&service);
    let imported = run(
        &service,
        request(
            &before,
            TrackClipboardAction::Import {
                source: group,
                before: None,
            },
        ),
    );
    let project = &imported.state.project;
    let group = project
        .tracks()
        .iter()
        .find(|track| track.is_group())
        .expect("imported group");
    assert!(project.own_instrument(group.id()).is_some());
    let player = project
        .tracks()
        .iter()
        .find(|track| track.name() == "player")
        .expect("imported player");
    assert_eq!(player.parent_group(), Some(group.id()));
    assert_eq!(
        project.group_instrument_owner(player.id()),
        Some(group.id())
    );
}

#[test]
fn library_clip_auditions_from_one_file_then_transfers_with_media_and_history() {
    let dir = TestDir::new();
    let wav = dir.0.join("take.wav");
    let bytes = wav_mono(&[3000; 4096]);
    std::fs::write(&wav, &bytes).unwrap();
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next_event(&service);
    let initial = run(&service, Request::Import(wav.clone()));
    let track = &initial.state.project.tracks()[0];
    let clip = track.clips()[0].id();
    let library = dir.0.join("library");
    std::fs::create_dir(&library).unwrap();
    let path = library.join("take.hexclip");
    let save = |clip| Request::SaveLibraryItem {
        project_generation: initial
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .context()
            .project_generation,
        revision: initial.state.revision,
        clip,
        track: track.id(),
        directory: library.clone(),
        control: Default::default(),
    };
    let saved = run(&service, save(Some(clip)));
    assert_eq!(saved.state.revision, initial.state.revision);
    assert!(path.exists(), "browser save must create an editable clip");
    assert_eq!(
        std::fs::read_dir(&library).unwrap().count(),
        1,
        "clip must be self-contained"
    );
    run(&service, save(None));
    run(&service, save(Some(clip)));
    assert!(library.join("take 2.hexclip").exists());
    assert_eq!(
        std::fs::read_dir(library.join("samples")).unwrap().count(),
        1
    );
    let whole = std::fs::read_dir(&library)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| LibraryItemKind::from_path(p) == Some(LibraryItemKind::Track))
        .unwrap();
    assert_eq!(saved_project_tracks(whole).unwrap().len(), 1);
    std::fs::remove_file(&wav).unwrap();
    let offline = dir.0.join("offline");
    std::fs::rename(library.join("samples"), &offline).unwrap();
    let pcm = PreviewSources::default()
        .prepare_playback(&path, 48_000, &std::sync::atomic::AtomicBool::new(false))
        .unwrap();
    assert!(pcm.frames().iter().any(|frame| frame[0].abs() > 0.05));
    let moved = dir.0.join("moved");
    std::fs::create_dir(&moved).unwrap();
    collect_library_item_media(&path, &moved).unwrap();
    assert_eq!(std::fs::read_dir(&moved).unwrap().count(), 0);
    std::fs::rename(&path, moved.join("take.hexclip")).unwrap();
    let path = moved.join("take.hexclip");
    let packed = std::fs::read(&path).unwrap();
    assert_eq!(&packed[..8], b"HEXCLP02");
    assert!(packed.ends_with(&bytes));
    let (_, token) = hex_storage::library_item::load_with_token(&path).unwrap();
    assert_eq!(token.overview().len(), 4096);
    assert_eq!(token.overview()[4095][0], [3000. / 32768.; 2]);
    let source = saved_project_tracks(path.clone()).unwrap().remove(0);
    let mut damaged = packed.clone();
    *damaged.last_mut().unwrap() ^= 1;
    std::fs::write(&path, damaged).unwrap();
    let destination = Service::new(48000, 32, 8000000).unwrap();
    next_event(&destination);
    let empty = run(
        &destination,
        Request::SaveProjectAs {
            path: dir.0.join("destination.hex"),
            include_bpm: false,
            extension_added: false,
        },
    );
    destination
        .submit(request(
            &empty,
            TrackClipboardAction::Import {
                source: source.clone(),
                before: None,
            },
        ))
        .unwrap();
    let refused = next_event(&destination);
    assert!(refused.error.is_some());
    assert_eq!(refused.state.revision, empty.state.revision);
    assert!(refused.state.project.tracks().is_empty());
    std::fs::write(&path, &packed).unwrap();
    let placed = run(
        &destination,
        request(
            &empty,
            TrackClipboardAction::Import {
                source,
                before: None,
            },
        ),
    );
    let project = &placed.state.project;
    let asset = project
        .asset(project.tracks()[0].clips()[0].asset())
        .unwrap();
    assert!(!moved.join("samples").exists());
    assert!(
        asset.path().starts_with(
            empty
                .state
                .document_path
                .as_ref()
                .unwrap()
                .parent()
                .unwrap()
                .join("samples")
        )
    );
    let draft = Service::with_recovery(
        48000,
        32,
        8000000,
        dir.0.join("recovery/untitled.hex-journal"),
    )
    .unwrap();
    let blank = next_event(&draft);
    let imported = run(
        &draft,
        request(
            &blank,
            TrackClipboardAction::Import {
                source: saved_project_tracks(path.clone()).unwrap().remove(0),
                before: None,
            },
        ),
    );
    let staged = imported.state.project.assets().next().unwrap().path();
    assert_eq!(std::fs::read(staged).unwrap(), bytes);
    let collected = run(
        &draft,
        Request::SaveProjectAs {
            path: dir.0.join("collected.hex"),
            include_bpm: false,
            extension_added: false,
        },
    );
    let document = collected.state.document_path.as_ref().unwrap();
    let image = hex_storage::load(document).unwrap();
    let relative = image.assets().next().unwrap().path();
    assert!(relative.starts_with("samples/clips"));
    assert_eq!(
        std::fs::read(document.parent().unwrap().join(relative)).unwrap(),
        bytes
    );
    std::fs::remove_file(&path).unwrap();
    assert_eq!(std::fs::read(asset.path()).unwrap(), bytes);
    assert!(
        run(&destination, Request::Undo)
            .state
            .project
            .tracks()
            .is_empty()
    );
    let restored = run(&destination, Request::Redo);
    let saved = run(&destination, Request::SaveVersion(Default::default()));
    let reopened = run(
        &destination,
        Request::Open(saved.state.document_path.clone().unwrap()),
    );
    assert_eq!(
        reopened.state.project.tracks(),
        restored.state.project.tracks()
    );
}

#[test]
fn library_midi_preview_plays_the_saved_instrument_and_moves_notes_to_a_blank_track() {
    let service = Service::new(48_000, 32, 0).unwrap();
    let initial = next_event(&service);
    let inserted = run(
        &service,
        Request::InsertBrowserInstrumentTrack {
            project_generation: 0,
            revision: initial.state.revision,
            class: hex_engine::NativeDeviceClass::Instrument,
            type_id: hex_lattice_contract::DeviceTypeId::from_static("hex.test.sine"),
            new_track_gain: None,
            control: None,
        },
    );
    let track = inserted.state.project.tracks()[0].id();
    let placed = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: hex_project::BeatTime::ZERO,
            length: hex_project::BeatTime::ONE,
        })),
    );
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("clip")
    };
    let original = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: hex_project::BeatTime::ZERO,
            duration: hex_project::BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 80,
        })),
    );

    let dir = TestDir::new();
    run(
        &service,
        Request::SaveLibraryItem {
            project_generation: 0,
            revision: original.state.revision,
            track,
            clip: Some(clip),
            directory: dir.0.clone(),
            control: Default::default(),
        },
    );
    let path = std::fs::read_dir(&dir.0)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| LibraryItemKind::from_path(p) == Some(LibraryItemKind::Clip))
        .unwrap();
    let sound = PreviewSources::default()
        .prepare_playback(&path, 44100, &std::sync::atomic::AtomicBool::new(false))
        .unwrap();
    assert!(sound.frames().iter().any(|pair| pair[0].abs() > 0.0001));
    let blank = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "blank".into(),
        })),
    );
    let id = blank.state.project.tracks()[1].id();
    let beat = hex_project::BeatTime::from_quarters(4).unwrap();
    let source = saved_project_tracks(path)
        .unwrap()
        .remove(0)
        .at_library_drop(Some(id), beat);
    let placed = run(
        &service,
        request(
            &blank,
            TrackClipboardAction::Import {
                source,
                before: None,
            },
        ),
    );
    let row = placed.state.project.track(id).unwrap();
    assert_eq!(placed.state.project.tracks().len(), 2);
    assert!(row.instrument().is_some());
    assert_eq!(row.midi_clips()[0].notes()[0].pitch(), 60);
    assert_eq!(row.midi_clips()[0].start(), beat);
}
