//! Source-bound drag admission retains canonical validation and history ownership.
use super::service_tests::next_event;
use super::*;
use hex_project::BeatTime;

fn run(service: &Service, request: Request) -> Event {
    service.submit(request).unwrap();
    let event = next_event(service);
    assert!(event.error.is_none(), "{:?}", event.error);
    event
}

#[test]
fn clip_move_worker_refuses_stale_or_unrelated_commands_without_history_changes() {
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let added = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "track".into(),
        })),
    );
    let track = added.state.project.tracks()[0].id();
    let placed = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        })),
    );
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("clip")
    };
    let move_command = Command::from(hex_project::MidiCommand::MoveMidiClipWithOverwrite {
        clip,
        track,
        start: BeatTime::ONE,
    });
    for (generation, revision, command) in [
        (1, placed.state.revision, move_command.clone()),
        (0, placed.state.revision + 1, move_command.clone()),
        (
            0,
            placed.state.revision,
            Command::from(hex_project::ClipCommand::MoveClipWithChain {
                clip,
                source: track,
                before_track: None,
                position: hex_project::ClipGroupPosition::Midi(BeatTime::ONE),
                setup: Some(Arc::new(
                    hex_project::ClipTrackSetup::capture(&placed.state.project, track, None)
                        .unwrap(),
                )),
            }),
        ),
        (
            1,
            placed.state.revision,
            Command::from(hex_project::MidiCommand::MoveMidiClipToNewTrack {
                clip,
                name: "new".into(),
                before_track: Some(track),
                start: BeatTime::ONE,
                initial_gain: Some(0.5),
            }),
        ),
        (
            0,
            placed.state.revision + 1,
            Command::from(hex_project::MidiCommand::CopyMidiClipToNewTrack {
                clip,
                name: "new".into(),
                before_track: Some(track),
                start: BeatTime::ONE,
                initial_gain: Some(0.5),
            }),
        ),
        (
            0,
            placed.state.revision,
            Command::from(hex_project::TrackCommand::RenameTrack {
                track,
                name: "wrong".into(),
            }),
        ),
        (
            0,
            placed.state.revision,
            Command::from(hex_project::ClipCommand::MoveClipsWithOverwrite {
                clips: vec![],
                anchor: clip,
                track,
                position: hex_project::ClipGroupPosition::Midi(BeatTime::ONE),
                copy: false,
            }),
        ),
        (
            0,
            placed.state.revision,
            Command::from(hex_project::ClipCommand::MoveClipsWithOverwrite {
                clips: vec![clip; hex_project::MAX_CLIPS + 1],
                anchor: clip,
                track,
                position: hex_project::ClipGroupPosition::Midi(BeatTime::ONE),
                copy: false,
            }),
        ),
    ] {
        service
            .submit(Request::MoveExistingClips {
                project_generation: generation,
                revision,
                command,
            })
            .unwrap();
        let refused = next_event(&service);
        assert!(refused.error.is_some() && refused.request_complete);
        assert!(refused.created.is_none() && refused.playback.is_none());
        assert_eq!(refused.state.project, placed.state.project);
        assert_eq!(refused.state.revision, placed.state.revision);
        assert_eq!(
            (refused.state.can_undo, refused.state.can_redo),
            (placed.state.can_undo, placed.state.can_redo)
        );
    }
    use crate::device_gesture::{GestureKey, GestureRequest, GestureTarget};
    let key = GestureKey {
        generation: 0,
        token: 72,
    };
    run(
        &service,
        Request::device_gesture(GestureRequest::Begin {
            key,
            target: GestureTarget::TrackGain { track },
        }),
    );
    service
        .submit(Request::MoveExistingClips {
            project_generation: 0,
            revision: placed.state.revision,
            command: move_command.clone(),
        })
        .unwrap();
    let refused = next_event(&service);
    assert!(refused.error.as_ref().unwrap().contains("active gesture"));
    assert!(refused.active_device_gesture.is_some());
    assert_eq!(refused.state.project, placed.state.project);
    assert_eq!(refused.state.revision, placed.state.revision);
    run(
        &service,
        Request::device_gesture(GestureRequest::Cancel { key }),
    );
    // A same-revision control request may precede the captured move.
    run(
        &service,
        Request::PrepareTuningAudition {
            revision: placed.state.revision,
            input: Arc::new(hex_engine::tuning_audition::TuningAuditionInput::new(0)),
        },
    );
    let moved = run(
        &service,
        Request::MoveExistingClips {
            project_generation: 0,
            revision: placed.state.revision,
            command: move_command,
        },
    );
    assert_eq!(
        moved.state.project.midi_clip(clip).unwrap().start(),
        BeatTime::ONE
    );
    assert_eq!(moved.state.revision, placed.state.revision + 1);
    let undone = run(&service, Request::Undo);
    assert_eq!(undone.state.project, placed.state.project);
    let redone = run(&service, Request::Redo);
    assert_eq!(redone.state.project, moved.state.project);
}

#[test]
fn alias_destination_uses_source_bound_worker_and_one_undo_step() {
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let added = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "track".into(),
        })),
    );
    let track = added.state.project.tracks()[0].id();
    let placed = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        })),
    );
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("clip")
    };
    let command = Command::from(hex_project::ClipCommand::DuplicateAliasClipsAt {
        clips: vec![clip],
        anchor: clip,
        track,
        position: hex_project::ClipGroupPosition::Midi(BeatTime::from_quarters(2).unwrap()),
    });
    service
        .submit(Request::MoveExistingClips {
            project_generation: 1,
            revision: placed.state.revision,
            command: command.clone(),
        })
        .unwrap();
    let stale = next_event(&service);
    assert!(stale.error.is_some());
    assert_eq!(stale.state.project, placed.state.project);
    let result = run(
        &service,
        Request::MoveExistingClips {
            project_generation: 0,
            revision: placed.state.revision,
            command,
        },
    );
    let Some(Created::Clips { first: alias, .. }) = result.created else {
        panic!("alias")
    };
    assert_eq!(
        result.state.project.clip_alias(clip),
        result.state.project.clip_alias(alias)
    );
    let undone = run(&service, Request::Undo);
    assert!(undone.state.project.midi_clip(alias).is_none());
    assert!(undone.state.project.midi_clip(clip).is_some());
    let redone = run(&service, Request::Redo);
    assert_eq!(
        redone.state.project.clip_alias(clip),
        redone.state.project.clip_alias(alias)
    );
}

#[test]
fn new_track_alias_is_revision_checked_and_undoable_in_one_step() {
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let added = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "track".into(),
        })),
    );
    let track = added.state.project.tracks()[0].id();
    let placed = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        })),
    );
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("clip")
    };
    let command = Command::from(hex_project::ClipCommand::DuplicateAliasClipToNewTrack {
        initial_gain: Some(0.25),
        clip,
        name: "new".into(),
        before_track: None,
        position: hex_project::ClipGroupPosition::Midi(BeatTime::from_quarters(2).unwrap()),
    });
    service
        .submit(Request::MoveExistingClips {
            project_generation: 1,
            revision: placed.state.revision,
            command: command.clone(),
        })
        .unwrap();
    let stale = next_event(&service);
    assert!(stale.error.is_some());
    assert_eq!(stale.state.project, placed.state.project);
    let result = run(
        &service,
        Request::MoveExistingClips {
            project_generation: 0,
            revision: placed.state.revision,
            command,
        },
    );
    let Some(Created::Clips { first: alias, .. }) = result.created else {
        panic!("alias")
    };
    assert_eq!(result.state.project.tracks().len(), 2);
    assert_eq!(result.state.project.tracks()[1].gain(), 0.25);
    assert_eq!(
        result.state.project.clip_alias(clip),
        result.state.project.clip_alias(alias)
    );
    let undone = run(&service, Request::Undo);
    assert_eq!(undone.state.project.tracks().len(), 1);
    assert!(undone.state.project.midi_clip(alias).is_none());
    let redone = run(&service, Request::Redo);
    assert_eq!(redone.state.project.tracks().len(), 2);
    assert_eq!(
        redone.state.project.clip_alias(clip),
        redone.state.project.clip_alias(alias)
    );
}

#[test]
fn moving_clips_and_importing_samples_to_new_track_in_group_respects_auto_color_toggle() {
    use hex_project::{ClipCommand, ElementColor, MidiCommand, TrackCommand, TrackSelectionIds};

    let dir =
        std::env::temp_dir().join(format!("hex-group-auto-color-move-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let wav_path = dir.join("sample.wav");
    std::fs::write(&wav_path, super::service_tests::wav_mono(&[1000; 256])).unwrap();

    let service = Service::new(48_000, 32, 1_000_000).unwrap();
    next_event(&service);

    let Created::Track(g1) = run(
        &service,
        Request::Edit(Command::from(TrackCommand::AddTrack { name: "g1".into() })),
    )
    .created
    .unwrap() else {
        panic!("g1");
    };
    let Created::Track(g2) = run(
        &service,
        Request::Edit(Command::from(TrackCommand::AddTrack { name: "g2".into() })),
    )
    .created
    .unwrap() else {
        panic!("g2");
    };
    let Created::Track(outside) = run(
        &service,
        Request::Edit(Command::from(TrackCommand::AddTrack {
            name: "outside".into(),
        })),
    )
    .created
    .unwrap() else {
        panic!("outside");
    };
    let grouped = run(
        &service,
        Request::Edit(Command::from(TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[g1, g2]).unwrap(),
            name: "bus".into(),
        })),
    );
    let Created::Track(group) = grouped.created.unwrap() else {
        panic!("group");
    };
    let midi_placed = run(
        &service,
        Request::Edit(Command::from(MidiCommand::PlaceMidiClip {
            track: outside,
            start: BeatTime::from_quarters(4).unwrap(),
            length: BeatTime::ONE,
        })),
    );
    let Created::Clip(midi_clip) = midi_placed.created.unwrap() else {
        panic!("midi");
    };
    // Import once to outside track to obtain an audio clip + project asset.
    let imported_base = run(
        &service,
        Request::ImportToTrack {
            path: wav_path.clone(),
            track: outside,
            start: 0,
        },
    );
    let audio_clip = imported_base.state.project.track(outside).unwrap().clips()[0].id();
    let asset = imported_base
        .state
        .project
        .clip(audio_clip)
        .unwrap()
        .asset();

    // Helper: pick a group color guaranteed to differ from the current toggle-off default.
    let color_group = |color: ElementColor| {
        run(
            &service,
            Request::Edit(Command::from(TrackCommand::SetTrackColor {
                track: group,
                color,
            })),
        )
    };

    // Toggle OFF: dragging a MIDI clip to a new track in the group must NOT force the group color.
    service.set_auto_color_group_tracks(false);
    let ev = color_group(ElementColor::Cyan);
    let off_midi = run(
        &service,
        Request::MoveExistingClips {
            project_generation: 0,
            revision: ev.state.revision,
            command: Command::from(MidiCommand::CopyMidiClipToNewTrack {
                clip: midi_clip,
                name: "off midi".into(),
                before_track: Some(g2),
                start: BeatTime::ZERO,
                initial_gain: None,
            }),
        },
    );
    let off_midi_color = off_midi
        .state
        .project
        .tracks()
        .iter()
        .find(|t| t.name() == "off midi")
        .unwrap()
        .color();
    // Pick a target group color guaranteed distinct from what toggle-off produced.
    let target_color = if off_midi_color == ElementColor::Rose {
        ElementColor::Cyan
    } else {
        ElementColor::Rose
    };
    let _ = run(&service, Request::Undo);

    // Toggle OFF again with `target_color` on the group: both clip copy and sample import keep the
    // non-group default color.
    let ev = color_group(target_color);
    let off_again = run(
        &service,
        Request::MoveExistingClips {
            project_generation: 0,
            revision: ev.state.revision,
            command: Command::from(MidiCommand::CopyMidiClipToNewTrack {
                clip: midi_clip,
                name: "off midi 2".into(),
                before_track: Some(g2),
                start: BeatTime::ZERO,
                initial_gain: None,
            }),
        },
    );
    let off_track = off_again
        .state
        .project
        .tracks()
        .iter()
        .find(|t| t.name() == "off midi 2")
        .unwrap();
    assert_eq!(off_track.parent_group(), Some(group));
    assert_ne!(off_track.color(), target_color);
    let _ = run(&service, Request::Undo);

    // Toggle ON: every new-track-in-group creation path adopts `target_color`.
    service.set_auto_color_group_tracks(true);

    // 1. MoveExistingClips (audio MoveClipToNewTrack)
    let ev = run(
        &service,
        Request::MoveExistingClips {
            project_generation: 0,
            revision: off_again.state.revision + 1,
            command: Command::from(ClipCommand::MoveClipToNewTrack {
                clip: audio_clip,
                name: "on audio move".into(),
                before_track: Some(g2),
                start: 0,
                initial_gain: Some(0.5),
            }),
        },
    );
    let t = ev
        .state
        .project
        .tracks()
        .iter()
        .find(|t| t.name() == "on audio move")
        .unwrap();
    assert_eq!(t.parent_group(), Some(group));
    assert_eq!(t.color(), target_color);
    let ev = run(&service, Request::Undo);

    // 2. MoveExistingClips (MIDI CopyMidiClipToNewTrack)
    let ev = run(
        &service,
        Request::MoveExistingClips {
            project_generation: 0,
            revision: ev.state.revision,
            command: Command::from(MidiCommand::CopyMidiClipToNewTrack {
                clip: midi_clip,
                name: "on midi copy".into(),
                before_track: Some(g2),
                start: BeatTime::ZERO,
                initial_gain: None,
            }),
        },
    );
    let t = ev
        .state
        .project
        .tracks()
        .iter()
        .find(|t| t.name() == "on midi copy")
        .unwrap();
    assert_eq!(t.parent_group(), Some(group));
    assert_eq!(t.color(), target_color);
    let ev = run(&service, Request::Undo);

    // 3. CopyArrangementClipToConsoleTrack
    let ev = run(
        &service,
        Request::CopyArrangementClipToConsoleTrack {
            project_generation: 0,
            revision: ev.state.revision,
            source: audio_clip,
            before_track: Some(g2),
            scene: hex_project::SessionSceneTarget::Insert { before: None },
            initial_gain: Some(0.5),
        },
    );
    let console_track = ev
        .state
        .project
        .tracks()
        .iter()
        .find(|t| t.parent_group() == Some(group) && t.id() != g1 && t.id() != g2)
        .unwrap();
    assert_eq!(console_track.color(), target_color);
    let _ = run(&service, Request::Undo);

    // 4. ImportToNewTrack
    let ev = run(
        &service,
        Request::ImportToNewTrack {
            path: wav_path.clone(),
            before_track: Some(g2),
            start: 0,
        },
    );
    let imp_track = ev
        .state
        .project
        .tracks()
        .iter()
        .find(|t| t.parent_group() == Some(group) && t.id() != g1 && t.id() != g2)
        .unwrap();
    assert_eq!(imp_track.color(), target_color);
    let _ = run(&service, Request::Undo);

    // 5. ImportToNewTrackWithGain
    let ev = run(
        &service,
        Request::ImportToNewTrackWithGain {
            path: wav_path.clone(),
            before_track: Some(g2),
            start: 0,
            gain: 0.25,
        },
    );
    let imp_gain_track = ev
        .state
        .project
        .tracks()
        .iter()
        .find(|t| t.parent_group() == Some(group) && t.id() != g1 && t.id() != g2)
        .unwrap();
    assert_eq!(imp_gain_track.color(), target_color);
    assert_eq!(imp_gain_track.gain(), 0.25);
    let ev = run(&service, Request::Undo);

    // 6. InsertProjectSample
    let ev = run(
        &service,
        Request::InsertProjectSample {
            project_generation: 0,
            revision: ev.state.revision,
            asset,
            destination: AudioBatchDestination::NewTracks {
                before_track: Some(g2),
                start: 0,
            },
            new_track_gain: Some(0.5),
            warp: hex_project::AudioImportWarp::Off,
            audition_timing: None,
        },
    );
    let sample_track = ev
        .state
        .project
        .tracks()
        .iter()
        .find(|t| t.parent_group() == Some(group) && t.id() != g1 && t.id() != g2)
        .unwrap();
    assert_eq!(sample_track.color(), target_color);
    let ev = run(&service, Request::Undo);

    // 7. ImportAudioBatch
    let (batch_request, _control) = Request::audio_batch(
        vec![wav_path],
        AudioBatchDestination::NewTracks {
            before_track: Some(g2),
            start: 0,
        },
        AudioBatchContext {
            project_generation: 0,
            revision: ev.state.revision,
            active_gesture: false,
        },
    )
    .unwrap();
    let ev = run(&service, batch_request);
    let batch_track = ev
        .state
        .project
        .tracks()
        .iter()
        .find(|t| t.parent_group() == Some(group) && t.id() != g1 && t.id() != g2)
        .unwrap();
    assert_eq!(batch_track.color(), target_color);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn console_gap_transfer_rechecks_revision_and_builds_one_empty_chain_per_source() {
    use hex_project::{ClipCommand as C, SessionClipPlacement as P, SessionColumnTarget as T};
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let add = |name: &str| {
        run(
            &service,
            Request::Edit(hex_project::TrackCommand::AddTrack { name: name.into() }.into()),
        )
    };
    let left = add("lead").state.project.tracks()[0].id();
    let right = add("bass").state.project.tracks()[1].id();
    let row = run(
        &service,
        Request::Edit(
            C::AddScene {
                name: "drop".into(),
            }
            .into(),
        ),
    )
    .state
    .project
    .scenes()[0]
        .id();
    let place = |track| {
        run(
            &service,
            Request::Edit(
                C::CreateSessionMidiClip {
                    track,
                    scene: row,
                    name: "clip".into(),
                    source_length: BeatTime::ONE,
                }
                .into(),
            ),
        )
    };
    place(left);
    let before = place(right).state;
    let items = [right, left].map(|track| P {
        track,
        scene: row,
        clip: before
            .project
            .session_cell(track, row)
            .unwrap()
            .clip_id()
            .unwrap(),
    });
    let arrange = |revision| Request::MoveExistingClips {
        project_generation: 0,
        revision,
        command: C::PlaceConsoleSelection {
            placements: items
                .iter()
                .map(|p| hex_project::ConsolePlacement {
                    source_track: p.track,
                    track: p.track,
                    scene: p.scene,
                    clip: p.clip,
                    start: BeatTime::ONE,
                })
                .collect(),
            target: T::WithChain {
                before: Some(right),
                setups: None,
            },
            group: None,
        }
        .into(),
    };
    service.submit(arrange(before.revision - 1)).unwrap();
    let refused = next_event(&service);
    assert!(refused.error.is_some());
    assert_eq!(refused.state.project, before.project);
    let arranged = run(&service, arrange(before.revision)).state;
    assert!(arranged.project.session_cells().is_empty());
    assert_eq!(arranged.project.tracks().len(), 4);
    for track in &arranged.project.tracks()[1..3] {
        assert_eq!(track.midi_clips()[0].start(), BeatTime::ONE);
    }
    let restored = run(&service, Request::Undo).state;
    assert_eq!(restored.project.tracks(), before.project.tracks());
    assert_eq!(
        restored.project.session_cells(),
        before.project.session_cells()
    );
    let before = restored;
    let request = |revision| Request::MoveExistingClips {
        project_generation: 0,
        revision,
        command: C::TransferSessionClips {
            placements: items.to_vec(),
            target: T::WithChain {
                before: Some(right),
                setups: None,
            },
            copy: false,
        }
        .into(),
    };
    service.submit(request(before.revision - 1)).unwrap();
    let refused = next_event(&service);
    assert!(refused.error.is_some());
    assert_eq!(refused.state.project, before.project);
    let after = run(&service, request(before.revision)).state;
    let p = &after.project;
    assert_eq!(p.tracks().len(), 4);
    assert_eq!(p.session_cells().len(), 2);
    assert_eq!(
        p.session_cell(p.tracks()[1].id(), row).unwrap().clip_id(),
        Some(items[1].clip)
    );
    assert_eq!(
        p.session_cell(p.tracks()[2].id(), row).unwrap().clip_id(),
        Some(items[0].clip)
    );
    let restored = run(&service, Request::Undo).state;
    assert_eq!(restored.project.tracks(), before.project.tracks());
    assert_eq!(
        restored.project.session_cells(),
        before.project.session_cells()
    );
    assert_eq!(run(&service, Request::Redo).state.project, after.project);
}
