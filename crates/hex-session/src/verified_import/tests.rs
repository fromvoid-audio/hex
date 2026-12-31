use super::*;

fn test_reservation() -> SourcePlanReservation {
    SourcePlanReservation {
        reader: hex_media::VerifiedWavReaderLimits {
            reader: hex_media::WavReaderLimits {
                max_file_bytes: 1 << 20,
                max_source_frames: 1 << 20,
                max_header_count: 32,
                max_window_frames: 4096,
            },
            max_manifest_bytes: 1024 * 1024,
        },
        max_retained_sources: 8,
        max_path_bytes: 1024 * 1024,
        max_manifest_bytes: 4 * 1024 * 1024,
    }
}

#[test]
fn verified_import_names_single_and_stacked_tracks_after_their_files() {
    let dir = crate::test_temp::TempDir::new("verified-import-name");
    let a = dir.path().join("01_alpha.wav");
    let b = dir.path().join("beta.wav");
    let c = dir.path().join("gamma.wav");
    crate::write_mono_pcm16_wav(&a, 48_000, 16);
    crate::write_mono_pcm16_wav(&b, 48_000, 16);
    crate::write_mono_pcm16_wav(&c, 48_000, 16);

    let mut session = Session::new_with_audio_mode(
        48_000,
        8,
        8_000_000,
        DocumentAudioMode::VerifiedStreaming,
        Some(test_reservation()),
    )
    .unwrap();

    let src_a = session.verify_import(a).unwrap();
    let (Created::Imported { track: t1, .. }, _) = session
        .import_verified_revision(
            src_a,
            VerifiedImportDestination::NewTrack {
                before: None,
                start: 0,
            },
            None,
        )
        .unwrap()
    else {
        panic!("expected verified single import");
    };
    assert_eq!(session.project().track(t1).unwrap().name(), "alpha");

    let src_b = session.verify_import(b).unwrap();
    let src_c = session
        .verify_import_with_pending(c, std::slice::from_ref(&src_b), || false)
        .unwrap();
    let expected = session.project().clone();
    let (created, _) = session
        .import_verified_batch_with(
            VerifiedBatchImport {
                recording: None,
                sources: vec![src_b, src_c],
                destination: crate::import_batch::AudioBatchDestination::NewTracks {
                    before_track: None,
                    start: 0,
                },
                expected: &expected,
                previous: None,
                options: Default::default(),
            },
            || Ok(()),
            crate::import_batch::prepare_asset_free,
        )
        .unwrap();
    let Created::Imported { track: t2, .. } = created[0] else {
        panic!("expected second verified track");
    };
    let Created::Imported { track: t3, .. } = created[1] else {
        panic!("expected third verified track");
    };
    for (id, name) in [(t2, "beta"), (t3, "gamma")] {
        let track = session.project().track(id).unwrap();
        assert_eq!(track.name(), name);
        assert_eq!(track.clips()[0].name(), name);
    }
}

#[test]
fn uses_ordinary_worker_publication_for_command_covers_instrument_tracks_and_paste() {
    let mut session = Session::new_with_audio_mode(
        48_000,
        8,
        8_000_000,
        DocumentAudioMode::VerifiedStreaming,
        Some(test_reservation()),
    )
    .unwrap();
    let Created::Track(audio_track) = session
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "audio".into(),
        }))
        .unwrap()
    else {
        panic!("expected track");
    };
    assert!(!session.uses_ordinary_worker_publication());

    let instr_state = hex_project::test_instrument_state().unwrap();

    // Instrument track creation commands require ordinary worker publication;
    // audio-effect-only track creation stays on the verified path.
    assert!(
        session.uses_ordinary_worker_publication_for_command(&Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "synth".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: instr_state.clone(),
            }
        ))
    );
    assert!(
        session.uses_ordinary_worker_publication_for_command(&Command::from(
            hex_project::TrackCommand::InsertDefaultTrackWithDevice {
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: instr_state.clone(),
                device_name: "synth".into(),
            }
        ))
    );
    assert!(
        session.uses_ordinary_worker_publication_for_command(&Command::from(
            hex_project::TrackCommand::InsertDefaultTrackWithDeviceAndGain {
                before_track: None,
                gain: 0.75,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: instr_state.clone(),
                device_name: "synth".into(),
            }
        ))
    );
    assert!(
        !session.uses_ordinary_worker_publication_for_command(&Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "fx".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Effect,
                state: instr_state.clone(),
            }
        ))
    );

    // Build clipboards from a separate editor to test PasteTracks and PasteDevices.
    let mut src_editor = hex_project::Editor::new(session.project().clone(), 4).unwrap();
    let Created::Track(instr_track) = src_editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "lead".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: instr_state,
            },
        ))
        .unwrap()
    else {
        panic!("expected instrument track");
    };
    let instr_device = src_editor
        .project()
        .track(instr_track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();

    let audio_sel = hex_project::TrackSelectionIds::new(&[audio_track]).unwrap();
    let instr_sel = hex_project::TrackSelectionIds::new(&[instr_track]).unwrap();
    let audio_clip = Arc::new(session.project().capture_tracks(&audio_sel, false).unwrap());
    let instr_clip = Arc::new(
        src_editor
            .project()
            .capture_tracks(&instr_sel, false)
            .unwrap(),
    );
    let dest = hex_project::TrackDestination {
        parent_group: None,
        before: None,
    };
    assert!(
        !session.uses_ordinary_worker_publication_for_command(&Command::from(
            hex_project::TrackCommand::PasteTracks {
                clipboard: audio_clip,
                destination: dest,
            }
        ))
    );
    assert!(
        session.uses_ordinary_worker_publication_for_command(&Command::from(
            hex_project::TrackCommand::PasteTracks {
                clipboard: instr_clip,
                destination: dest,
            }
        ))
    );

    let dev_ids = hex_project::DeviceSelectionIds::new(&[instr_device]).unwrap();
    let dev_clip = Arc::new(
        src_editor
            .project()
            .capture_devices(hex_project::DeviceChainOwner::Track(instr_track), &dev_ids)
            .unwrap(),
    );
    assert!(
        session.uses_ordinary_worker_publication_for_command(&Command::from(
            hex_project::DeviceCommand::PasteDevices {
                clipboard: dev_clip,
                owner: hex_project::DeviceChainOwner::Track(audio_track),
                before: None,
            }
        ))
    );

    // Session MIDI clips also engage ordinary verified playback.
    let mut midi_editor = hex_project::Editor::new(session.project().clone(), 4).unwrap();
    let Created::Scene(scene) = midi_editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "scene 1".into(),
        }))
        .unwrap()
    else {
        panic!("expected scene");
    };
    midi_editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionMidiClip {
                track: audio_track,
                scene,
                name: "loop".into(),
                source_length: hex_project::BeatTime::from_quarters(4).unwrap(),
            },
        ))
        .unwrap();
    assert!(project_uses_ordinary_verified_playback(
        midi_editor.project()
    ));

    // H12: GroupTimeRangeOrCreate on a MIDI track and MIDI-bearing PasteClips/PasteTimeRange/
    // InsertTimeRange must route through ordinary worker publication on VerifiedStreaming docs.
    let mut midi_src_editor = hex_project::Editor::new(session.project().clone(), 4).unwrap();
    let Created::Track(midi_track) = midi_src_editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "midi".into(),
        }))
        .unwrap()
    else {
        panic!("expected midi track");
    };
    let Created::Clip(midi_clip_id) = midi_src_editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: midi_track,
            start: hex_project::BeatTime::ZERO,
            length: hex_project::BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap()
    else {
        panic!("expected midi clip");
    };
    let midi_clip_cb = Arc::new(
        midi_src_editor
            .project()
            .capture_clips(&[midi_clip_id])
            .unwrap(),
    );
    let midi_range = hex_project::TimeRange::new(vec![midi_track], 0, 48_000).unwrap();
    let midi_range_cb = Arc::new(
        midi_src_editor
            .project()
            .capture_time_range(&midi_range)
            .unwrap(),
    );

    // Add an empty MIDI track to the VerifiedStreaming session (still pure verified — no clips/instruments).
    let Created::Track(dst_midi_track) = session
        .editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "dst-midi".into(),
        }))
        .unwrap()
    else {
        panic!("expected dst midi track");
    };
    assert!(!session.uses_ordinary_worker_publication());

    let dst_range = hex_project::TimeRange::new(vec![dst_midi_track], 0, 48_000).unwrap();
    assert!(
        session.uses_ordinary_worker_publication_for_command(&Command::from(
            hex_project::ClipCommand::GroupTimeRangeOrCreate(dst_range.clone())
        )),
        "GroupTimeRangeOrCreate on a MIDI track creates a MIDI clip and must trigger ordinary publication"
    );
    assert!(
        session.uses_ordinary_worker_publication_for_command(&Command::from(
            hex_project::ClipCommand::PasteClips {
                clipboard: Arc::clone(&midi_clip_cb),
                track: dst_midi_track,
                frame: 0,
                insert: false,
            }
        )),
        "MIDI-bearing PasteClips must trigger ordinary publication"
    );
    assert!(
        session.uses_ordinary_worker_publication_for_command(&Command::from(
            hex_project::ClipCommand::PasteTimeRange {
                clipboard: Arc::clone(&midi_range_cb),
                track: dst_midi_track,
                frame: 0,
            }
        )),
        "MIDI-bearing PasteTimeRange must trigger ordinary publication"
    );
    assert!(
        session.uses_ordinary_worker_publication_for_command(&Command::from(
            hex_project::ClipCommand::InsertTimeRange {
                clipboard: midi_range_cb,
                track: dst_midi_track,
                frame: 0,
            }
        )),
        "MIDI-bearing InsertTimeRange must trigger ordinary publication"
    );
    // An empty audio-only time range paste stays pure VerifiedStreaming.
    let audio_range = hex_project::TimeRange::new(vec![audio_track], 0, 48_000).unwrap();
    let empty_audio_cb = Arc::new(session.project().capture_time_range(&audio_range).unwrap());
    assert!(
        !session.uses_ordinary_worker_publication_for_command(&Command::from(
            hex_project::ClipCommand::PasteTimeRange {
                clipboard: empty_audio_cb,
                track: audio_track,
                frame: 48_000,
            }
        )),
        "audio-only PasteTimeRange without MIDI must stay pure VerifiedStreaming"
    );

    // Pass-5 H10: MIDI-bearing PasteArrangementSection triggers ordinary worker publication.
    let mut section_src_editor = hex_project::Editor::new(session.project().clone(), 4).unwrap();
    section_src_editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: dst_midi_track,
            start: hex_project::BeatTime::ZERO,
            length: hex_project::BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap();
    let midi_section = match section_src_editor.project().arrangement_sections().first() {
        Some(existing) => existing.id(),
        None => {
            section_src_editor
                .execute(Command::from(
                    hex_project::SectionCommand::AddArrangementSection {
                        name: "verse".into(),
                        color: hex_project::ElementColor::default(),
                        start: hex_project::BeatTime::from_quarters(0).unwrap(),
                        end: hex_project::BeatTime::from_quarters(4).unwrap(),
                    },
                ))
                .unwrap();
            section_src_editor
                .project()
                .arrangement_sections()
                .last()
                .unwrap()
                .id()
        }
    };
    let section_cb = Arc::new(
        section_src_editor
            .project()
            .capture_arrangement_section(midi_section)
            .unwrap(),
    );
    assert!(
        session.uses_ordinary_worker_publication_for_command(&Command::from(
            hex_project::SectionCommand::PasteArrangementSection {
                clipboard: section_cb,
                at: hex_project::BeatTime::ZERO,
                gap_name: "gap".into(),
                gap_color: hex_project::ElementColor::default(),
            }
        )),
        "MIDI-bearing PasteArrangementSection must trigger ordinary publication"
    );

    // Pass-5 H11: require_resident_mix rejects pure VerifiedStreaming but permits mixed VerifiedStreaming.
    assert!(crate::device_gesture::test_require_resident_mix(&session).is_err());
    let mut mixed_session = session;
    mixed_session
        .editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: dst_midi_track,
            start: hex_project::BeatTime::from_quarters(0).unwrap(),
            length: hex_project::BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap();
    assert_eq!(
        mixed_session.audio_mode(),
        DocumentAudioMode::VerifiedStreaming
    );
    assert!(mixed_session.uses_ordinary_worker_publication());
    assert!(crate::device_gesture::test_require_resident_mix(&mixed_session).is_ok());

    // Pass-5 H12: PluginEffectDestination::is_instrument identifies instrument destinations.
    assert!(crate::service::PluginEffectDestination::Instrument(audio_track).is_instrument());
    assert!(
        crate::service::PluginEffectDestination::NewTrack {
            before_track: None,
            slot: hex_project::TrackDeviceSlot::Instrument,
            gain: 1.0,
            track_identity: 1,
        }
        .is_instrument()
    );
    assert!(!crate::service::PluginEffectDestination::Track(audio_track).is_instrument());
}

#[test]
fn first_processed_console_copy_requests_ordinary_publication_before_the_edit() {
    use hex_project::ClipCommand;
    let mut session = Session::new_with_audio_mode(
        48_000,
        8,
        8_000_000,
        DocumentAudioMode::VerifiedStreaming,
        Some(test_reservation()),
    )
    .unwrap();
    let Created::Imported { clip, track, .. } = session
        .editor
        .execute(
            ClipCommand::ImportAudioTrack {
                name: "source".into(),
                path: "source.wav".into(),
                sample_rate: 48_000,
                frames: 128,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("import")
    };
    let Created::Scene(scene) = session
        .editor
        .execute(ClipCommand::AddScene { name: "row".into() }.into())
        .unwrap()
    else {
        panic!("scene")
    };
    let copy = Command::from(ClipCommand::CopyArrangementClipToConsoleCell { clip, track, scene });
    assert!(!session.uses_ordinary_worker_publication_for_command(&copy));
    let Created::SessionClip(cell) = session.editor.execute(copy.clone()).unwrap() else {
        panic!("source window")
    };
    assert!(!session.uses_ordinary_worker_publication());
    let inner = Command::from(ClipCommand::EditAudioEvents {
        clip: cell,
        operation: hex_project::AudioEventEdit::Split { at: 64 },
    });
    assert!(session.uses_ordinary_worker_publication_for_command(&inner));
    session.editor.execute(inner).unwrap();
    assert!(session.uses_ordinary_worker_publication());
    assert!(session.editor.undo());
    assert!(!session.uses_ordinary_worker_publication());
    assert!(session.editor.undo());
    session
        .editor
        .execute(
            ClipCommand::SetClipFades {
                clip,
                fade_in: 8,
                fade_out: 12,
            }
            .into(),
        )
        .unwrap();
    assert!(!session.uses_ordinary_worker_publication());
    assert!(session.uses_ordinary_worker_publication_for_command(&copy));
    session.editor.execute(copy).unwrap();
    assert!(session.uses_ordinary_worker_publication());
}
