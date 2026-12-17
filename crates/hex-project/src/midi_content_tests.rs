//! Shared content survives local marker edits; note edits detach retained history.
use crate::{BeatTime, Command, Created, Editor, Project};
use std::sync::Arc;

fn check_window_history(console: bool) {
    let beat = |n| BeatTime::from_quarters(n).unwrap();
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "track".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let command = if console {
        let Created::Scene(scene) = editor
            .execute(Command::from(crate::ClipCommand::AddScene {
                name: "scene".into(),
            }))
            .unwrap()
        else {
            panic!("scene")
        };
        Command::from(crate::ClipCommand::CreateSessionMidiClip {
            track,
            scene,
            name: "clip".into(),
            source_length: beat(4),
        })
    } else {
        Command::from(crate::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: beat(4),
        })
    };
    let clip = match editor.execute(command).unwrap() {
        Created::Clip(clip) | Created::SessionClip(clip) => clip,
        other => panic!("unexpected clip result: {other:?}"),
    };
    editor
        .execute(Command::from(crate::MidiCommand::AddMidiNote {
            clip,
            start: beat(2),
            duration: beat(1),
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    let content = Arc::clone(&editor.project().midi_source(clip).unwrap().content);
    let command = if console {
        Command::from(crate::ClipCommand::SetSessionMidiClipSource {
            clip,
            source_length: beat(4),
            source_start: beat(1),
            loop_start: beat(1),
            loop_end: beat(4),
            looping: true,
        })
    } else {
        Command::from(crate::MidiCommand::SetMidiClipSource {
            clip,
            source_length: beat(4),
            source_start: beat(1),
            loop_start: beat(1),
            loop_end: beat(4),
            looping: true,
            length: beat(4),
        })
    };
    editor.execute(command).unwrap();
    let source = editor.project().midi_source(clip).unwrap();
    assert!(
        Arc::ptr_eq(&content, &source.content),
        "local markers retain the actual note backing"
    );
    assert_eq!(source.source_start(), beat(1));
    assert!(source.looping());
    editor
        .execute(Command::from(crate::MidiCommand::AddMidiNote {
            clip,
            start: beat(3),
            duration: beat(1),
            pitch: 64,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    let source = editor.project().midi_source(clip).unwrap();
    assert!(!Arc::ptr_eq(&content, &source.content));
    assert_eq!(source.notes().len(), 2);
    assert_eq!(content.notes().len(), 1, "retained history is immutable");
    assert!(editor.undo());
    assert!(Arc::ptr_eq(
        &content,
        &editor.project().midi_source(clip).unwrap().content
    ));
    assert!(editor.undo());
    assert_eq!(
        editor.project().midi_source(clip).unwrap().source_start(),
        BeatTime::ZERO
    );
    assert!(editor.redo());
    assert!(editor.redo());
    assert_eq!(editor.project().midi_source(clip).unwrap().notes().len(), 2);
    assert_eq!(
        Project::from_snapshot(editor.project().snapshot()).unwrap(),
        *editor.project()
    );
}

#[test]
fn arrangement_markers_retain_content_and_note_edits_preserve_history() {
    check_window_history(false);
}

#[test]
fn console_markers_retain_content_and_note_edits_preserve_history() {
    check_window_history(true);
}

#[test]
fn pattern_length_and_repeated_gates_are_one_reversible_edit() {
    use crate::{MidiCommand, MidiNoteInsert};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(MidiCommand::AddMidiTrack { name: "kit".into() }.into())
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Clip(clip) = editor
        .execute(
            MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("clip")
    };
    let change = |pitch, trigs, insert| {
        Command::from(MidiCommand::SetMidiPatternLength {
            clip,
            pitch,
            trigs,
            remove: vec![],
            insert,
        })
    };
    editor.execute(change(36, 8, vec![])).unwrap();
    let mut silent = editor.project().clone();
    assert_eq!(
        silent.midi_source(clip).unwrap().pattern_length(36),
        Some(8)
    );
    let hit = MidiNoteInsert {
        active: true,
        start: BeatTime::ZERO,
        duration: BeatTime::from_raw(BeatTime::ONE.raw() / 4),
        pitch: 36,
        channel: 0,
        velocity: 99,
    };
    for command in [
        change(128, 2, vec![]),
        change(36, 0, vec![]),
        change(36, 4097, vec![]),
        change(38, 4, vec![hit]),
    ] {
        assert!(editor.execute(command).is_err());
        assert_eq!(editor.project(), &silent);
    }
    editor
        .execute(change(
            36,
            4,
            (0..4)
                .map(|i| MidiNoteInsert {
                    start: BeatTime::from_quarters(i).unwrap(),
                    ..hit
                })
                .collect(),
        ))
        .unwrap();
    let filled = editor.project().clone();
    assert_eq!(
        filled.midi_source(clip).unwrap().pattern_length(36),
        Some(4)
    );
    assert_eq!(filled.midi_source(clip).unwrap().notes().len(), 4);
    assert!(editor.undo());
    // Undo retains the allocated note IDs to prevent reuse.
    silent.next_id = filled.next_id;
    assert_eq!(editor.project(), &silent);
    assert!(editor.redo());
    assert_eq!(editor.project(), &filled);
}
