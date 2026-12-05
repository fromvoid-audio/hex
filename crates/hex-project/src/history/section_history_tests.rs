//! Unit tests for section history, CoW sharing, scoped validation, and capture no-ops.
use super::*;
#[test]
fn structural_origin_survives_batch_refusal_noop_and_both_history_paths() {
    for batch in [false, true] {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::ArrangementSection(section) = editor
            .execute(Command::from(
                crate::SectionCommand::AddArrangementSection {
                    name: "one".into(),
                    color: crate::ElementColor::Blue,
                    start: crate::BeatTime::ZERO,
                    end: crate::BeatTime::from_quarters(2).unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("section")
        };
        assert!(!editor.next_section_history_requires_publication(false));
        let command = Command::from(crate::SectionCommand::DuplicateArrangementSection(section));
        if batch {
            editor
                .execute_many_prepared(vec![command], |_, _| Ok::<(), Invalid>(()))
                .unwrap();
        } else {
            editor.execute(command).unwrap();
        }
        assert!(editor.next_section_history_requires_publication(false));
        let before = editor.project().snapshot();
        assert!(
            editor
                .undo_prepared(|_| Err::<(), Invalid>(Invalid("fixture publication refusal")))
                .is_err()
        );
        assert_eq!(editor.project().snapshot(), before);
        assert!(editor.next_section_history_requires_publication(false));
        assert!(editor.undo());
        assert!(editor.next_section_history_requires_publication(true));
        editor
            .execute(Command::from(
                crate::SectionCommand::RenameArrangementSection {
                    section,
                    name: "one".into(),
                },
            ))
            .unwrap();
        assert!(
            editor.next_section_history_requires_publication(true),
            "no-op must preserve the real redo edge"
        );
        assert!(
            editor
                .redo_prepared(|_| Ok::<(), Invalid>(()))
                .unwrap()
                .is_some()
        );
        assert!(editor.next_section_history_requires_publication(false));
        assert!(
            editor
                .undo_prepared(|_| Ok::<(), Invalid>(()))
                .unwrap()
                .is_some()
        );
        assert!(editor.next_section_history_requires_publication(true));
        assert!(editor.redo());
        editor
            .execute(Command::from(
                crate::SectionCommand::RenameArrangementSection {
                    section,
                    name: "renamed".into(),
                },
            ))
            .unwrap();
        assert!(!editor.next_section_history_requires_publication(false));
        assert!(editor.undo());
        assert!(editor.next_section_history_requires_publication(false));
        assert!(!editor.next_section_history_requires_publication(true));
    }
}

#[test]
fn arc_sharing_and_fast_validation_preserve_noop_preview_and_history_invariants() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("track expected");
    };
    let baseline = editor.project_arc();
    let rev_before = editor.history_revision();

    // Pure mixer no-op reuses exact Arc without cloning or advancing history.
    let noop = editor
        .stage_edit(Command::from(crate::TrackCommand::Mute {
            track,
            muted: false,
        }))
        .unwrap();
    assert!(!noop.changed());
    assert!(Arc::ptr_eq(&noop.project_arc(), &baseline));
    editor.commit_staged_edit(noop).unwrap();
    assert_eq!(editor.history_revision(), rev_before);
    assert!(Arc::ptr_eq(&editor.project_arc(), &baseline));

    // Preview no-op reuses exact Arc; real preview returns distinct Arc without touching history.
    let preview_noop = editor
        .stage_preview(Command::from(crate::TrackCommand::Gain {
            track,
            gain: 1.0,
        }))
        .unwrap();
    assert!(Arc::ptr_eq(&preview_noop, &baseline));
    let preview_changed = editor
        .stage_preview(Command::from(crate::TrackCommand::Gain {
            track,
            gain: 0.5,
        }))
        .unwrap();
    assert!(!Arc::ptr_eq(&preview_changed, &baseline));
    assert_eq!(preview_changed.track(track).unwrap().gain(), 0.5);
    assert_eq!(editor.history_revision(), rev_before);
    assert!(Arc::ptr_eq(&editor.project_arc(), &baseline));

    // Invalid pure-mixer value still fails cleanly.
    assert!(
        editor
            .stage_preview(Command::from(crate::TrackCommand::Gain {
                track,
                gain: f32::NAN,
            }))
            .is_err()
    );

    // Real mixer edit commits, and Undo returns the exact baseline Arc without re-cloning.
    editor
        .execute(Command::from(crate::TrackCommand::Mute {
            track,
            muted: true,
        }))
        .unwrap();
    assert!(editor.project().track(track).unwrap().muted());
    assert!(!Arc::ptr_eq(&editor.project_arc(), &baseline));
    assert!(editor.undo());
    assert!(Arc::ptr_eq(&editor.project_arc(), &baseline));
    assert!(editor.redo());
    assert!(editor.project().track(track).unwrap().muted());

    // Single-clip MIDI note add/update/undo fast-path preserves exact behavior.
    let Created::Clip(clip) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track,
            start: crate::BeatTime::ZERO,
            length: crate::BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap()
    else {
        panic!("midi clip expected");
    };
    let Created::Note(note) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiNote {
            clip,
            start: crate::BeatTime::ZERO,
            duration: crate::BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap()
    else {
        panic!("note expected");
    };
    let after_add = editor.project_arc();
    editor
        .execute(Command::from(crate::MidiCommand::UpdateMidiNote {
            note,
            start: crate::BeatTime::ONE,
            duration: crate::BeatTime::ONE,
            pitch: 64,
            channel: 0,
            velocity: 96,
        }))
        .unwrap();
    assert_eq!(
        editor.project().track(track).unwrap().midi_clips()[0].notes()[0].pitch(),
        64
    );
    assert!(editor.undo());
    assert!(Arc::ptr_eq(&editor.project_arc(), &after_add));

    // Session/Console MIDI clip note updates must also be detected as changed (never treated as no-ops).
    let Created::Scene(scene) = editor
        .execute(Command::from(crate::ClipCommand::AddScene {
            name: "s".into(),
        }))
        .unwrap()
    else {
        panic!("scene expected");
    };
    let Created::SessionClip(session_clip) = editor
        .execute(Command::from(crate::ClipCommand::CreateSessionMidiClip {
            track,
            scene,
            name: "session".into(),
            source_length: crate::BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap()
    else {
        panic!("session clip expected");
    };
    let Created::Note(session_note) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiNote {
            clip: session_clip,
            start: crate::BeatTime::ZERO,
            duration: crate::BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap()
    else {
        panic!("session note expected");
    };
    let before_session_update = editor.project_arc();
    let staged = editor
        .stage_edit(Command::from(crate::MidiCommand::UpdateMidiNote {
            note: session_note,
            start: crate::BeatTime::ONE,
            duration: crate::BeatTime::ONE,
            pitch: 67,
            channel: 0,
            velocity: 110,
        }))
        .unwrap();
    assert!(staged.changed());
    assert!(!Arc::ptr_eq(&staged.project_arc(), &before_session_update));
    editor.commit_staged_edit(staged).unwrap();
    assert_eq!(
        editor.project().midi_source(session_clip).unwrap().notes()[0].pitch(),
        67
    );
}

#[test]
fn track_cow_shares_untouched_tracks_and_m9_commands_use_scoped_validation() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut track_ids = Vec::new();
    for index in 0..8 {
        let Created::Track(id) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: format!("track {index}"),
            }))
            .unwrap()
        else {
            panic!("track expected");
        };
        track_ids.push(id);
    }
    let Created::Clip(midi_clip) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track: track_ids[0],
            start: crate::BeatTime::ZERO,
            length: crate::BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap()
    else {
        panic!("midi clip expected");
    };
    let Created::Note(note) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiNote {
            clip: midi_clip,
            start: crate::BeatTime::ZERO,
            duration: crate::BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap()
    else {
        panic!("note expected");
    };

    // 1. Single-track gain edit clones only the mutated track and shares Arc<TrackData> for all peers.
    let before_gain = editor.project_arc();
    let preview = editor
        .stage_preview(Command::from(crate::TrackCommand::Gain {
            track: track_ids[0],
            gain: 0.5,
        }))
        .unwrap();
    assert!(!before_gain.tracks()[0].ptr_eq(&preview.tracks()[0]));
    assert!(Arc::ptr_eq(
        &before_gain.tracks()[0].content.0,
        &preview.tracks()[0].content.0,
    ));
    for index in 1..track_ids.len() {
        assert!(before_gain.tracks()[index].ptr_eq(&preview.tracks()[index]));
    }

    // 2. SetTrackMixerAutomation uses TrackMixerAutomation scope, detects changes/no-ops,
    //    and shares untouched tracks.
    let points = vec![crate::MixerAutomationPoint {
        beat: crate::BeatTime::ZERO,
        value: -0.25,
        outgoing: crate::AutomationInterpolation::Linear,
    }];
    let cmd = Command::from(crate::AutomationCommand::SetTrackMixerAutomation {
        track: track_ids[1],
        target: crate::MixerLaneTarget::Balance,
        points: points.clone(),
    });
    assert_eq!(
        command_validation_scope(editor.project(), &cmd),
        CommandValidationScope::TrackMixerAutomation(track_ids[1])
    );
    let before_auto = editor.project_arc();
    editor.execute(cmd).unwrap();
    let after_auto = editor.project_arc();
    assert!(!before_auto.tracks()[1].ptr_eq(&after_auto.tracks()[1]));
    assert!(before_auto.tracks()[0].ptr_eq(&after_auto.tracks()[0]));
    assert!(before_auto.tracks()[2].ptr_eq(&after_auto.tracks()[2]));
    let noop_auto = editor
        .stage_edit(Command::from(
            crate::AutomationCommand::SetTrackMixerAutomation {
                track: track_ids[1],
                target: crate::MixerLaneTarget::Balance,
                points,
            },
        ))
        .unwrap();
    assert!(!noop_auto.changed());

    // 3. SetMidiExpressionLane and SetMidiNoteExpression use MidiExpressionOnly scope,
    //    propagate through aliases via direct validate_aliases(), and share untouched tracks.
    editor
        .execute(Command::from(crate::ClipCommand::DuplicateAliasClips(
            vec![midi_clip],
        )))
        .unwrap();
    let expr_lane_cmd = Command::from(crate::MidiCommand::SetMidiExpressionLane {
        clip: midi_clip,
        kind: crate::MidiLaneKind::ControlChange(1),
        points: vec![crate::MidiLanePoint {
            beat: crate::BeatTime::ZERO,
            channel: 0,
            value: 96,
        }],
    });
    assert_eq!(
        command_validation_scope(editor.project(), &expr_lane_cmd),
        CommandValidationScope::MidiExpressionOnly
    );
    let before_expr = editor.project_arc();
    editor.execute(expr_lane_cmd.clone()).unwrap();
    let after_expr = editor.project_arc();
    assert!(before_expr.tracks()[1].ptr_eq(&after_expr.tracks()[1]));
    let noop_expr = editor.stage_edit(expr_lane_cmd).unwrap();
    assert!(!noop_expr.changed());

    let note_expr_cmd = Command::from(crate::MidiCommand::SetMidiNoteExpression {
        clip: midi_clip,
        note,
        expression: crate::NoteExpression {
            pitch_offset_cents: 200,
            timbre: 90,
            pressure: 75,
        },
        points: vec![crate::NoteExpressionPoint {
            offset: crate::BeatTime::ZERO,
            pitch_offset_cents: 200,
            timbre: 90,
            pressure: 75,
        }],
    });
    assert_eq!(
        command_validation_scope(editor.project(), &note_expr_cmd),
        CommandValidationScope::MidiExpressionOnly
    );
    editor.execute(note_expr_cmd.clone()).unwrap();
    let noop_note_expr = editor.stage_edit(note_expr_cmd).unwrap();
    assert!(!noop_note_expr.changed());

    // 4. Direct validate_aliases() still rejects orphan/corrupt alias sources.
    let mut corrupt = (*editor.project_arc()).clone();
    std::sync::Arc::make_mut(&mut corrupt.aliases)
        .members
        .clear();
    assert!(corrupt.validate_aliases().is_err());
}

#[test]
fn replace_captured_device_state_treats_identical_capture_as_clean_noop() {
    let state = |payload: u8| {
        hex_lattice_contract::NativeDeviceState::new(
            hex_lattice_contract::DeviceTypeId::from_static("hex.vst3"),
            1,
            vec![payload],
        )
        .unwrap()
    };
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(crate::DeviceCommand::InsertMainDevice {
            before: None,
            state: state(1),
        }))
        .unwrap()
    else {
        panic!("device expected");
    };
    editor
        .execute(Command::from(crate::DeviceCommand::SetDeviceBypass {
            device,
            bypassed: true,
        }))
        .unwrap();
    assert!(editor.undo());
    assert!(editor.can_undo());
    assert!(editor.can_redo());

    let revision_before = editor.history_revision();
    let project_before = editor.project_arc();
    let mut saw_same_pointer = false;
    let result: Result<u32, Invalid> =
        editor.replace_captured_device_state(device, state(1), state(1), |source, candidate| {
            saw_same_pointer = std::ptr::eq(source, candidate);
            Ok(42)
        });
    assert_eq!(result, Ok(42));
    assert!(saw_same_pointer);
    assert!(Arc::ptr_eq(&project_before, &editor.project_arc()));
    assert_eq!(editor.history_revision(), revision_before);
    assert!(editor.can_undo());
    assert!(editor.can_redo());

    // Distinct before/after states still commit and push before onto undo.
    let mut saw_distinct_pointer = false;
    let committed: Result<u32, Invalid> =
        editor.replace_captured_device_state(device, state(2), state(3), |source, candidate| {
            saw_distinct_pointer = !std::ptr::eq(source, candidate);
            Ok(99)
        });
    assert_eq!(committed, Ok(99));
    assert!(saw_distinct_pointer);
    assert_eq!(editor.project().device(device).unwrap().state(), &state(3));
    assert!(!editor.can_redo());
    assert!(editor.undo());
    assert_eq!(editor.project().device(device).unwrap().state(), &state(2));
}

#[test]
fn arrangement_audio_clip_scope_matches_full_validation_and_preserves_noop_redo() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(first) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "first".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Track(second) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "second".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Asset(asset) = editor
        .execute(Command::from(crate::ClipCommand::AddAsset {
            path: std::path::PathBuf::from("a.wav"),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("asset")
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(crate::ClipCommand::PlaceClip {
            track: first,
            asset,
            start: 0,
            duration: 24_000,
            source_offset: 0,
            source_length: 24_000,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    editor
        .execute(Command::from(crate::ClipCommand::MoveClip {
            clip,
            track: first,
            start: 1_000,
        }))
        .unwrap();
    assert!(editor.undo());
    assert!(editor.can_redo());

    // No-op MoveClip must preserve Arc<Project>, history_revision, and redo stack.
    let before = editor.project_arc();
    let rev = editor.history_revision();
    let preview = editor
        .stage_preview(Command::from(crate::ClipCommand::MoveClip {
            clip,
            track: first,
            start: 0,
        }))
        .unwrap();
    assert!(Arc::ptr_eq(&before, &preview));
    editor
        .execute(Command::from(crate::ClipCommand::MoveClip {
            clip,
            track: first,
            start: 0,
        }))
        .unwrap();
    assert!(Arc::ptr_eq(&before, &editor.project_arc()));
    assert_eq!(editor.history_revision(), rev);
    assert!(editor.can_redo());

    // Real MoveClip updates only the touched track and passes full snapshot validation.
    editor
        .execute(Command::from(crate::ClipCommand::MoveClip {
            clip,
            track: first,
            start: 2_000,
        }))
        .unwrap();
    let after = editor.project_arc();
    assert!(
        before
            .track(second)
            .unwrap()
            .ptr_eq(after.track(second).unwrap())
    );
    assert_eq!(after.clip(clip).unwrap().start(), 2_000);
    Project::from_snapshot(after.snapshot()).unwrap();
}

#[test]
fn clip_previews_on_later_track_keeps_earlier_rows_shared() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let import = |name: &str| {
        Command::from(crate::ClipCommand::ImportAudioTrack {
            name: name.into(),
            path: format!("{name}.wav").into(),
            sample_rate: 48_000,
            frames: 24_000,
        })
    };
    editor.execute(import("first")).unwrap();
    let Created::Imported { clip, .. } = editor.execute(import("second")).unwrap() else {
        panic!("import")
    };
    let flavor = editor.project().clip(clip).unwrap().flavor().toggled();
    for command in [
        Command::from(crate::ClipCommand::SetClipFades {
            clip,
            fade_in: 200,
            fade_out: 100,
        }),
        Command::from(crate::ClipCommand::SetClipActive {
            clip,
            active: false,
        }),
        Command::from(crate::ClipCommand::SetClipFlavor { clip, flavor }),
        Command::from(crate::ClipCommand::EditClips {
            clips: vec![clip],
            edit: crate::ClipEdit::Active { active: false },
        }),
        Command::from(crate::ClipCommand::EditClips {
            clips: vec![clip],
            edit: crate::ClipEdit::Flavor { flavor },
        }),
        Command::from(crate::ClipCommand::EditClips {
            clips: vec![clip],
            edit: crate::ClipEdit::Rename {
                name: "renamed".into(),
            },
        }),
    ] {
        let preview = editor.stage_preview(command).unwrap();
        assert!(editor.project().tracks()[0].ptr_eq(&preview.tracks()[0]));
        assert_ne!(editor.project().clip(clip), preview.clip(clip));
    }
}
