use hex_project::{BeatTime, Command, Created, Editor, Invalid, Project, TimeRange, TrackId};
use std::sync::Arc;

fn beat(n: u64) -> BeatTime {
    BeatTime::from_quarters(n).expect("beat")
}
fn track(editor: &mut Editor, name: &str) -> TrackId {
    match editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: name.into(),
        }))
        .expect("track")
    {
        Created::Track(id) => id,
        other => panic!("{other:?}"),
    }
}
fn fixture() -> (Editor, TrackId, TrackId) {
    let mut editor = Editor::new(Project::new(48_000).expect("project"), 32).expect("editor");
    let a = track(&mut editor, "a");
    let b = track(&mut editor, "b");
    let asset = match editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "Audio/original.wav".into(),
            sample_rate: 48_000,
            frames: 240_000,
        }))
        .expect("asset")
    {
        Created::Asset(id) => id,
        other => panic!("{other:?}"),
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track: a,
            asset,
            start: 0,
            duration: 96_000,
            source_offset: 100,
            source_length: 120_000,
            looping: false,
        }))
        .expect("audio");
    let clip = match editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: b,
            start: beat(0),
            length: beat(4),
        }))
        .expect("midi")
    {
        Created::Clip(id) => id,
        other => panic!("{other:?}"),
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: beat(0),
            duration: beat(4),
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .expect("note");
    (editor, a, b)
}

#[test]
fn cut_mixed_range_preserves_tails_and_one_undo_restores_exact_state() {
    let (mut editor, a, b) = fixture();
    let mut before = editor.project().snapshot();
    editor
        .execute(Command::from(hex_project::ClipCommand::DeleteTimeRange {
            range: TimeRange::new(vec![a, b], 24_000, 72_000).expect("range"),
        }))
        .expect("cut");
    let audio = editor.project().track(a).expect("track").clips();
    assert_eq!(audio.len(), 2);
    assert_eq!(
        (
            audio[0].start(),
            audio[0].duration(),
            audio[0].source_offset()
        ),
        (0, 24_000, 100)
    );
    assert_eq!(
        (
            audio[1].start(),
            audio[1].duration(),
            audio[1].source_offset()
        ),
        (72_000, 24_000, 72_100)
    );
    let midi = editor.project().track(b).expect("track").midi_clips();
    assert_eq!(midi.len(), 2);
    assert_eq!(midi[1].notes()[0].start(), BeatTime::ZERO);
    let after = editor.project().snapshot();
    assert!(editor.undo());
    before.next_id = editor.project().snapshot().next_id;
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), after);
    Project::from_snapshot(after).expect("round trip");
}

#[test]
fn paste_uses_fresh_ids_and_replaces_silence_in_the_whole_rectangle() {
    let (mut editor, a, b) = fixture();
    let original = editor.project().track(a).expect("track").clips()[0].clone();
    let range = TimeRange::new(vec![a, b], 24_000, 120_000).expect("range");
    let copied = Arc::new(editor.project().capture_time_range(&range).expect("copy"));
    editor
        .execute(Command::from(hex_project::ClipCommand::PasteTimeRange {
            clipboard: copied,
            track: a,
            frame: 0,
        }))
        .expect("paste");
    let audio = editor.project().track(a).expect("track").clips();
    assert_eq!(audio.len(), 1);
    assert_ne!(audio[0].id(), original.id());
    assert_eq!(
        (
            audio[0].start(),
            audio[0].duration(),
            audio[0].source_offset()
        ),
        (0, 72_000, 24_100)
    );
    let midi = editor.project().track(b).expect("track").midi_clips();
    assert_eq!(midi.len(), 1);
    assert!(!midi[0].looping());
    assert_eq!(midi[0].notes()[0].duration(), beat(3));
}

#[test]
fn keyboard_multitrack_paste_uses_source_ids_across_inserted_rows() {
    let (mut editor, audio_track, midi_track) = fixture();
    let clipboard = Arc::new(
        editor
            .project()
            .capture_time_range(
                &TimeRange::new(vec![audio_track, midi_track], 24_000, 72_000).expect("range"),
            )
            .expect("copy"),
    );
    let inserted = match editor
        .execute(Command::from(hex_project::TrackCommand::InsertTrack {
            name: "intervening".into(),
            before_track: Some(midi_track),
        }))
        .expect("insert track")
    {
        Created::Track(track) => track,
        other => panic!("{other:?}"),
    };
    editor
        .execute(Command::from(
            hex_project::ClipCommand::PasteTimeRangeOnSourceTracks {
                clipboard,
                track: inserted,
                frame: 120_000,
            },
        ))
        .expect("paste to original rows");

    assert!(
        editor
            .project()
            .track(audio_track)
            .expect("audio source row")
            .clips()
            .iter()
            .any(|clip| clip.start() == 120_000)
    );
    assert!(
        editor
            .project()
            .track(midi_track)
            .expect("midi source row")
            .midi_clips()
            .iter()
            .any(|clip| editor
                .project()
                .tempo_map()
                .beat_to_frame(clip.start())
                .unwrap()
                == 120_000)
    );
    assert!(
        editor
            .project()
            .track(inserted)
            .expect("intervening row")
            .clips()
            .is_empty()
    );
    assert!(
        editor
            .project()
            .track(inserted)
            .expect("intervening row")
            .midi_clips()
            .is_empty()
    );
    let after = editor.project().snapshot();
    assert!(editor.undo());
    assert!(
        editor
            .project()
            .track(audio_track)
            .expect("audio source row")
            .clips()
            .iter()
            .all(|clip| clip.start() < 120_000)
    );
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), after);
}

#[test]
fn keyboard_multitrack_ripple_insert_uses_source_ids_across_inserted_rows() {
    let (mut editor, audio_track, midi_track) = fixture();
    let source_asset = editor
        .project()
        .track(audio_track)
        .expect("audio row")
        .clips()[0]
        .asset();
    editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track: audio_track,
            asset: source_asset,
            start: 192_000,
            duration: 24_000,
            source_offset: 0,
            source_length: 24_000,
            looping: false,
        }))
        .expect("later audio");
    editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: midi_track,
            start: beat(8),
            length: beat(1),
        }))
        .expect("later midi");
    let clipboard = Arc::new(
        editor
            .project()
            .capture_time_range(
                &TimeRange::new(vec![audio_track, midi_track], 0, 24_000).expect("range"),
            )
            .expect("copy"),
    );
    editor
        .execute(Command::from(hex_project::TrackCommand::InsertTrack {
            name: "intervening".into(),
            before_track: Some(midi_track),
        }))
        .expect("insert track");
    let inserted = editor.project().tracks()[1].id();

    editor
        .execute(Command::from(
            hex_project::ClipCommand::InsertTimeRangeOnSourceTracks {
                clipboard,
                track: inserted,
                frame: 96_000,
            },
        ))
        .expect("ripple insert to original rows");

    let audio = editor
        .project()
        .track(audio_track)
        .expect("audio row")
        .clips();
    assert!(audio.iter().any(|clip| clip.start() == 96_000));
    assert!(audio.iter().any(|clip| clip.start() == 216_000));
    let midi = editor
        .project()
        .track(midi_track)
        .expect("midi row")
        .midi_clips();
    assert!(midi.iter().any(|clip| {
        editor
            .project()
            .tempo_map()
            .beat_to_frame(clip.start())
            .unwrap()
            == 96_000
    }));
    assert!(midi.iter().any(|clip| {
        editor
            .project()
            .tempo_map()
            .beat_to_frame(clip.start())
            .unwrap()
            == 216_000
    }));
    assert!(
        editor
            .project()
            .track(inserted)
            .expect("intervening row")
            .clips()
            .is_empty()
    );
    assert!(
        editor
            .project()
            .track(inserted)
            .expect("intervening row")
            .midi_clips()
            .is_empty()
    );
}

#[test]
fn keyboard_one_row_paste_still_uses_the_current_target_track() {
    let (mut editor, audio_track, midi_track) = fixture();
    let clipboard = Arc::new(
        editor
            .project()
            .capture_time_range(&TimeRange::new(vec![midi_track], 0, 48_000).expect("range"))
            .expect("copy"),
    );
    editor
        .execute(Command::from(
            hex_project::ClipCommand::PasteTimeRangeOnSourceTracks {
                clipboard,
                track: audio_track,
                frame: 120_000,
            },
        ))
        .expect("cross-track paste");
    assert!(
        editor
            .project()
            .track(audio_track)
            .expect("target")
            .midi_clips()
            .iter()
            .any(|clip| editor
                .project()
                .tempo_map()
                .beat_to_frame(clip.start())
                .unwrap()
                == 120_000)
    );
}

#[test]
fn source_anchored_paste_refuses_missing_tracks_without_changing_history() {
    let (mut editor, audio_track, midi_track) = fixture();
    let clipboard = Arc::new(
        editor
            .project()
            .capture_time_range(
                &TimeRange::new(vec![audio_track, midi_track], 24_000, 72_000).expect("range"),
            )
            .expect("copy"),
    );
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
            midi_track,
        )))
        .expect("remove source row");
    editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "redo branch".into(),
        }))
        .expect("create redo branch");
    assert!(editor.undo());
    assert!(editor.project().track(midi_track).is_none());
    let before = editor.project().snapshot();
    assert!(editor.can_redo());
    assert!(
        editor
            .execute(Command::from(
                hex_project::ClipCommand::PasteTimeRangeOnSourceTracks {
                    clipboard,
                    track: audio_track,
                    frame: 120_000,
                }
            ))
            .is_err()
    );
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.can_redo());
    assert!(editor.redo(), "failed paste preserves the redo branch");
    assert!(editor.project().track(midi_track).is_none());
}

#[test]
fn copy_time_range_to_copies_fragments_in_one_step_and_replaces_only_the_destination() {
    let (mut editor, audio_track, midi_track) = fixture();
    let source = editor.project().track(audio_track).unwrap().clips()[0].clone();
    let range = TimeRange::new(vec![audio_track], 24_000, 72_000).expect("range");
    editor
        .execute(Command::from(hex_project::ClipCommand::CopyTimeRangeTo {
            range: range.clone(),
            track: audio_track,
            frame: 48_000,
        }))
        .expect("copy time range");
    let clips = editor.project().track(audio_track).unwrap().clips();
    assert_eq!(clips.len(), 2);
    assert!(clips.iter().any(|clip| {
        clip.id() == source.id() && clip.start() == 0 && clip.duration() == 48_000
    }));
    assert!(clips.iter().any(|clip| {
        clip.id() != source.id()
            && clip.start() == 48_000
            && clip.duration() == 48_000
            && clip.source_offset() == source.source_offset() + 24_000
    }));
    assert_eq!(
        editor.project().track(midi_track).unwrap().midi_clips()[0].start(),
        beat(0),
        "unselected rows remain unchanged"
    );
    assert!(editor.undo());
    assert_eq!(
        editor.project().track(audio_track).unwrap().clips()[0],
        source
    );
}

#[test]
fn visual_time_range_copy_keeps_cross_track_destination_mapping() {
    let (mut editor, source_audio, source_midi) = fixture();
    let first_destination = track(&mut editor, "destination audio");
    let second_destination = track(&mut editor, "destination midi");

    editor
        .execute(Command::from(hex_project::ClipCommand::CopyTimeRangeTo {
            range: TimeRange::new(vec![source_audio, source_midi], 24_000, 72_000).expect("range"),
            track: first_destination,
            frame: 120_000,
        }))
        .expect("visual cross-track copy");

    assert!(
        editor
            .project()
            .track(first_destination)
            .expect("first destination")
            .clips()
            .iter()
            .any(|clip| clip.start() == 120_000)
    );
    assert!(
        editor
            .project()
            .track(second_destination)
            .expect("second destination")
            .midi_clips()
            .iter()
            .any(|clip| editor
                .project()
                .tempo_map()
                .beat_to_frame(clip.start())
                .unwrap()
                == 120_000)
    );
}

#[test]
fn copy_time_range_at_its_origin_is_a_noop_that_keeps_redo() {
    let (mut editor, audio_track, _) = fixture();
    let range = TimeRange::new(vec![audio_track], 24_000, 72_000).expect("range");
    editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "temporary".into(),
        }))
        .expect("track");
    assert!(editor.undo());
    assert!(editor.can_redo());
    editor
        .execute(Command::from(hex_project::ClipCommand::CopyTimeRangeTo {
            range,
            track: audio_track,
            frame: 24_000,
        }))
        .expect("no-op copy");
    assert!(editor.can_redo());
}

#[test]
fn overlapping_move_captures_before_erasing_and_is_atomic() {
    let (mut editor, a, b) = fixture();
    let mut before = editor.project().snapshot();
    editor
        .execute(Command::from(hex_project::ClipCommand::MoveTimeRange {
            range: TimeRange::new(vec![a, b], 24_000, 72_000).expect("range"),
            track: a,
            frame: 48_000,
        }))
        .expect("move");
    let audio = editor.project().track(a).expect("track").clips();
    assert_eq!(audio.len(), 2);
    assert!(
        audio
            .iter()
            .any(|c| c.start() == 48_000 && c.duration() == 48_000 && c.source_offset() == 24_100)
    );
    assert!(editor.undo());
    before.next_id = editor.project().snapshot().next_id;
    assert_eq!(editor.project().snapshot(), before);
}

#[test]
fn malformed_destination_and_prepare_failure_preserve_project_and_redo() {
    let (mut editor, a, b) = fixture();
    let range = TimeRange::new(vec![a, b], 24_000, 72_000).expect("range");
    let clipboard = Arc::new(editor.project().capture_time_range(&range).expect("copy"));
    editor
        .execute(Command::from(hex_project::ClipCommand::DeleteTimeRange {
            range: range.clone(),
        }))
        .expect("delete");
    assert!(editor.undo());
    let before = editor.project().snapshot();
    assert!(
        editor
            .execute(Command::from(hex_project::ClipCommand::PasteTimeRange {
                clipboard: clipboard.clone(),
                track: b,
                frame: 0
            }))
            .is_err()
    );
    assert!(
        editor
            .execute(Command::from(hex_project::ClipCommand::PasteTimeRange {
                clipboard,
                track: a,
                frame: u64::MAX
            }))
            .is_err()
    );
    let rejected: Result<_, Invalid> = editor.execute_prepared(
        Command::from(hex_project::ClipCommand::DeleteTimeRange { range }),
        |_| Err(Invalid("compile refused")) as Result<(), Invalid>,
    );
    assert!(rejected.is_err());
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.redo());
    assert!(TimeRange::new(vec![a, a], 0, 1).is_err());
    assert!(TimeRange::new(vec![a], 1, 1).is_err());
    assert!(
        editor
            .project()
            .capture_time_range(&TimeRange::new(vec![b, a], 0, 1).expect("shape"))
            .is_err()
    );
}

#[test]
fn moving_to_same_origin_is_a_noop_that_keeps_redo() {
    let (mut editor, a, b) = fixture();
    let range = TimeRange::new(vec![a, b], 0, 96_000).expect("range");
    editor
        .execute(Command::from(hex_project::ClipCommand::DeleteTimeRange {
            range: range.clone(),
        }))
        .expect("delete");
    assert!(editor.undo());
    let before = editor.project().snapshot();
    editor
        .execute(Command::from(hex_project::ClipCommand::MoveTimeRange {
            range,
            track: a,
            frame: 0,
        }))
        .expect("noop");
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.redo());
}

#[test]
fn midi_paste_keeps_frame_alignment_across_a_tempo_change() {
    let (mut editor, a, b) = fixture();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: beat(4),
            tempo: hex_project::Tempo::new(60_000_000).expect("tempo"),
        }))
        .expect("tempo point");
    let clipboard = Arc::new(
        editor
            .project()
            .capture_time_range(&TimeRange::new(vec![b], 24_000, 72_000).expect("range"))
            .expect("capture"),
    );
    editor
        .execute(Command::from(hex_project::ClipCommand::PasteTimeRange {
            clipboard,
            track: a,
            frame: 96_000,
        }))
        .expect("paste");
    let clip = &editor.project().track(a).expect("track").midi_clips()[0];
    assert_eq!(clip.start(), beat(4));
    assert_eq!(clip.length(), beat(1));
    assert_eq!(clip.notes()[0].duration(), beat(1));
}

#[test]
fn repeated_midi_source_is_materialized_as_finite_selected_gates() {
    let (mut editor, a, b) = fixture();
    let clip = editor.project().track(b).expect("track").midi_clips()[0].id();
    // A two-beat source gate loops four times in an eight-beat arrangement clip.
    editor
        .execute(Command::from(hex_project::MidiCommand::SetMidiClipSource {
            clip,
            source_length: beat(4),
            source_start: beat(0),
            loop_start: beat(0),
            loop_end: beat(2),
            looping: true,
            length: beat(8),
        }))
        .expect("loop");
    let clipboard = Arc::new(
        editor
            .project()
            .capture_time_range(&TimeRange::new(vec![b], 24_000, 120_000).expect("range"))
            .expect("capture"),
    );
    editor
        .execute(Command::from(hex_project::ClipCommand::PasteTimeRange {
            clipboard,
            track: a,
            frame: 192_000,
        }))
        .expect("paste");
    let copied = &editor.project().track(a).expect("track").midi_clips()[0];
    assert!(!copied.looping());
    assert_eq!(copied.notes().len(), 3);
    assert_eq!(copied.notes()[0].start(), BeatTime::ZERO);
    assert_eq!(copied.length(), beat(4));
    assert!(
        copied
            .notes()
            .iter()
            .all(|n| n.start().raw() + n.duration().raw() <= copied.length().raw())
    );
}

#[test]
fn pasted_audio_inherits_the_selected_fade_domain() {
    let (mut editor, a, _) = fixture();
    let original = editor.project().track(a).expect("track").clips()[0].id();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip: original,
            fade_in: 48_000,
            fade_out: 24_000,
        }))
        .expect("fades");
    let clipboard = Arc::new(
        editor
            .project()
            .capture_time_range(&TimeRange::new(vec![a], 24_000, 72_000).expect("range"))
            .expect("copy"),
    );
    editor
        .execute(Command::from(hex_project::ClipCommand::PasteTimeRange {
            clipboard,
            track: a,
            frame: 120_000,
        }))
        .expect("paste");
    let pasted = editor
        .project()
        .track(a)
        .expect("track")
        .clips()
        .iter()
        .find(|c| c.start() == 120_000)
        .expect("pasted");
    assert_eq!(pasted.fade().offset(), 0);
    assert_eq!(pasted.fade().span(), pasted.duration());
    assert_eq!(pasted.fade().in_start(), 0);
    assert_eq!(pasted.fade().out_end_offset(), 0);
    // The copied range starts halfway up the fade in and ends before the fade out.
    assert_eq!(pasted.fade().fade_in(), 24_000);
    assert_eq!(pasted.fade().endpoint_floors(), [500, 0]);
    assert_eq!(pasted.fade().fade_out(), 0);
}

#[test]
fn bounded_loop_capture_refuses_excessive_occurrences_without_editing() {
    let (mut editor, _, b) = fixture();
    let clip = editor.project().track(b).expect("track").midi_clips()[0].id();
    editor
        .execute(Command::from(hex_project::MidiCommand::SetMidiClipSource {
            clip,
            source_length: beat(4),
            source_start: BeatTime::ZERO,
            loop_start: BeatTime::ZERO,
            loop_end: BeatTime::from_raw(1),
            looping: true,
            length: beat(4),
        }))
        .expect("canonical metadata permits dense loop");
    let before = editor.project().snapshot();
    assert!(
        editor
            .project()
            .capture_time_range(&TimeRange::new(vec![b], 0, 24_000).expect("range"))
            .is_err()
    );
    assert_eq!(editor.project().snapshot(), before);
}

#[test]
fn frame_edits_keep_static_expression_and_crop_curve_offsets() {
    let (mut editor, _, track) = fixture();
    let clip = &editor.project().track(track).unwrap().midi_clips()[0];
    let expression = hex_project::NoteExpression {
        pressure: 21,
        timbre: 34,
        pitch_offset_cents: 56,
    };
    let point = |at, pressure| hex_project::NoteExpressionPoint {
        offset: beat(at),
        pressure,
        timbre: 45,
        pitch_offset_cents: -17,
    };
    editor
        .execute(Command::from(
            hex_project::MidiCommand::SetMidiNoteExpression {
                clip: clip.id(),
                note: clip.notes()[0].id(),
                expression,
                points: vec![point(1, 10), point(2, 20), point(3, 30)],
            },
        ))
        .unwrap();
    let clip = editor.project().track(track).unwrap().midi_clips()[0].id();
    let kind = hex_project::MidiLaneKind::ControlChange(74);
    let cc = |at, channel, value| hex_project::MidiLanePoint {
        beat: beat(at),
        channel,
        value,
    };
    editor
        .execute(Command::from(
            hex_project::MidiCommand::SetMidiExpressionLane {
                clip,
                kind,
                points: vec![
                    cc(0, 0, 1),
                    cc(1, 0, 2),
                    cc(1, 1, 3),
                    hex_project::MidiLanePoint {
                        beat: BeatTime::from_raw(beat(1).raw() + 1),
                        ..cc(1, 0, 4)
                    },
                    cc(2, 0, 5),
                ],
            },
        ))
        .unwrap();
    let range = TimeRange::new(vec![track], 24_000, 96_000).unwrap();
    let clipboard = Arc::new(editor.project().capture_time_range(&range).unwrap());
    let full = vec![point(0, 10), point(1, 20), point(2, 30)];
    for (command, at, expected) in [
        (
            Command::from(hex_project::ClipCommand::PasteTimeRange {
                clipboard: clipboard.clone(),
                track,
                frame: 120_000,
            }),
            5,
            full.clone(),
        ),
        (
            Command::from(hex_project::ClipCommand::PasteTimeRangeInto {
                clipboard: clipboard.clone(),
                target: TimeRange::new(vec![track], 120_000, 144_000).unwrap(),
            }),
            5,
            vec![point(0, 10), point(1, 20)],
        ),
        (
            Command::from(hex_project::ClipCommand::InsertTimeRange {
                clipboard,
                track,
                frame: 24_000,
            }),
            4,
            full,
        ),
    ] {
        let mut before = editor.project().snapshot();
        editor.execute(command).unwrap();
        let clip = editor
            .project()
            .track(track)
            .unwrap()
            .midi_clips()
            .iter()
            .find(|c| c.start() == beat(at))
            .unwrap();
        let note = &clip.notes()[0];
        assert_eq!(note.expression(), expression);
        assert_eq!(note.expression_points(), expected);
        let mut controllers = vec![cc(0, 0, 4), cc(0, 1, 3)];
        if clip.length() > beat(1) {
            controllers.push(cc(1, 0, 5));
        }
        assert_eq!(clip.expression_lane(kind).unwrap().points, controllers);
        let after = editor.project().snapshot();
        before.next_id = after.next_id;
        assert_eq!(
            Project::from_snapshot(after.clone()).unwrap().snapshot(),
            after
        );
        assert!(editor.undo());
        assert_eq!(editor.project().snapshot(), before);
    }
}

#[test]
fn ripple_and_section_slices_keep_the_leading_reversed_source_window() {
    let (mut editor, _, track) = fixture();
    let clip = editor.project().track(track).unwrap().midi_clips()[0].id();
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            clip,
        ])))
        .unwrap();
    let Created::ArrangementSection(section) = editor
        .execute(Command::from(
            hex_project::SectionCommand::AddArrangementSection {
                name: "prefix".into(),
                color: hex_project::ElementColor::Cyan,
                start: beat(0),
                end: beat(2),
            },
        ))
        .unwrap()
    else {
        panic!("section")
    };
    let range = TimeRange::new(vec![track], 0, 24_000).unwrap();
    let clipboard = Arc::new(editor.project().capture_time_range(&range).unwrap());
    let original = editor
        .project()
        .midi_clip(clip)
        .unwrap()
        .source_playback()
        .unwrap();
    for command in [
        Command::from(hex_project::ClipCommand::InsertTimeRange {
            clipboard,
            track,
            frame: 48_000,
        }),
        Command::from(hex_project::SectionCommand::DuplicateArrangementSection(
            section,
        )),
    ] {
        let mut before = editor.project().snapshot();
        editor.execute(command).unwrap();
        let prefix = editor.project().midi_clip(clip).unwrap();
        assert_eq!(prefix.length(), beat(2));
        let playback = prefix.source_playback().unwrap();
        assert!(playback.playback_reversed());
        for at in [beat(0), beat(1)] {
            assert_eq!(
                playback.source_phase_at_elapsed(at),
                original.source_phase_at_elapsed(at)
            );
        }
        let after = editor.project().snapshot();
        before.next_id = after.next_id;
        assert_eq!(
            Project::from_snapshot(after.clone()).unwrap().snapshot(),
            after
        );
        assert!(editor.undo());
        assert_eq!(editor.project().snapshot(), before);
    }
}

#[test]
fn ripple_detaches_only_a_remapped_linked_source() {
    let (mut editor, peer_track, track) = fixture();
    let clip = editor.project().track(track).unwrap().midi_clips()[0].id();
    let Created::Clips { first: peer, .. } = editor
        .execute(Command::from(
            hex_project::ClipCommand::DuplicateAliasClipsAt {
                clips: vec![clip],
                anchor: clip,
                track: peer_track,
                position: hex_project::ClipGroupPosition::Midi(beat(8)),
            },
        ))
        .unwrap()
    else {
        panic!("peer")
    };
    for marker in [None, Some(5), Some(2)] {
        let remap = marker == Some(2);
        if let Some(at) = marker {
            editor
                .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
                    beat: beat(at),
                    tempo: hex_project::Tempo::new(60_000_000).unwrap(),
                }))
                .unwrap();
        }
        let gap = TimeRange::new(vec![track], 192_000, 216_000).unwrap();
        let clipboard = Arc::new(editor.project().capture_time_range(&gap).unwrap());
        let mut before = editor.project().snapshot();
        let old_end = editor.project().tempo_map().beat_to_frame(beat(4)).unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::InsertTimeRange {
                clipboard,
                track,
                frame: 0,
            }))
            .unwrap();
        let project = editor.project();
        let moved = project.midi_clip(clip).unwrap();
        assert_eq!(project.clip_alias(clip).is_none(), remap);
        assert!(project.clip_alias(peer).is_some());
        assert_eq!(
            moved.notes()[0].id() != project.midi_clip(peer).unwrap().notes()[0].id(),
            remap
        );
        let end = BeatTime::from_raw(moved.start().raw() + moved.length().raw());
        assert_eq!(
            project.tempo_map().beat_to_frame(end).unwrap(),
            old_end + 24_000
        );
        let after = project.snapshot();
        before.next_id = after.next_id;
        assert_eq!(
            Project::from_snapshot(after.clone()).unwrap().snapshot(),
            after
        );
        assert!(editor.undo());
        assert_eq!(editor.project().snapshot(), before);
    }
}

#[test]
fn range_edits_drop_only_new_short_audio_and_midi_fragments() {
    for length in [749, 750] {
        let (editor, a, b) = fixture();
        let before = editor.project().clone();
        let range = |start, end| TimeRange::new(vec![a, b], start, end).unwrap();
        let clipboard = Arc::new(before.capture_time_range(&range(0, 24_000)).unwrap());
        let clips = before
            .capture_clips(&[
                before.track(a).unwrap().clips()[0].id(),
                before.track(b).unwrap().midi_clips()[0].id(),
            ])
            .unwrap();
        for (command, base_count) in [
            (
                hex_project::ClipCommand::PasteClipsInto {
                    clipboard: Arc::new(clips),
                    target: range(96_000, 192_000 + length),
                },
                2,
            ),
            (
                hex_project::ClipCommand::InsertTimeRange {
                    clipboard: clipboard.clone(),
                    track: a,
                    frame: length,
                },
                2,
            ),
            (
                hex_project::ClipCommand::PasteTimeRangeInto {
                    clipboard: clipboard.clone(),
                    target: range(96_000, 120_000 + length),
                },
                2,
            ),
            (
                hex_project::ClipCommand::PasteTimeRangeInto {
                    clipboard: Arc::new(
                        before
                            .capture_time_range(&range(96_000 - length, 120_000))
                            .unwrap(),
                    ),
                    target: range(96_000, 120_000 + length),
                },
                1,
            ),
        ] {
            let mut editor = Editor::new(before.clone(), 4).unwrap();
            editor.execute(Command::from(command)).unwrap();
            let expected = base_count + usize::from(length == 750);
            assert_eq!(editor.project().track(a).unwrap().clips().len(), expected);
            assert_eq!(
                editor.project().track(b).unwrap().midi_clips().len(),
                expected
            );
            assert_eq!(editor.undo(), expected > 1);
            assert_eq!(editor.project().tracks(), before.tracks());
        }
    }
}

#[test]
fn moving_an_entirely_subminimum_slice_never_erases_the_source() {
    let (mut editor, a, b) = fixture();
    let before = editor.project().clone();
    let range = TimeRange::new(vec![a, b], 24_000, 24_100).unwrap();
    let result = editor.execute(Command::from(hex_project::ClipCommand::MoveTimeRange {
        range,
        track: a,
        frame: 48_000,
    }));
    assert!(result.is_err());
    assert_eq!(editor.project(), &before);
}
