use super::*;
use crate::{BeatTime, CapturedNoteBatch, ClipId, MidiNoteInsert};

fn fixture(capacity: usize) -> (Editor, ClipId) {
    let mut setup = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let Created::Track(track) = setup
        .execute(
            crate::TrackCommand::AddTrack {
                name: "keys".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Scene(scene) = setup
        .execute(
            crate::ClipCommand::AddScene {
                name: "verse".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("scene")
    };
    let Created::SessionClip(clip) = setup
        .execute(
            crate::ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "pattern".into(),
                source_length: BeatTime::ONE,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("clip")
    };
    setup
        .execute(
            crate::ClipCommand::SetSessionMidiClipSource {
                clip,
                source_length: BeatTime::ONE,
                source_start: BeatTime::ZERO,
                loop_start: BeatTime::ZERO,
                loop_end: BeatTime::ONE,
                looping: true,
            }
            .into(),
        )
        .unwrap();
    (
        Editor::new(setup.project().clone(), capacity).unwrap(),
        clip,
    )
}

fn note(pitch: u8) -> CapturedNoteBatch {
    CapturedNoteBatch::Plain(vec![MidiNoteInsert {
        active: true,
        start: BeatTime::ZERO,
        duration: BeatTime::ONE,
        pitch,
        channel: 0,
        velocity: 100,
    }])
}

fn layers() -> Vec<CapturedNoteBatch> {
    vec![
        note(60),
        note(61),
        note(62),
        CapturedNoteBatch::Expressive(vec![crate::MidiExpressiveNoteInsert {
            active: true,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 72,
            expression: crate::NoteExpression {
                pressure: 80,
                ..Default::default()
            },
            expression_points: Vec::new(),
        }]),
    ]
}

fn apply(
    editor: &mut Editor,
    clip: ClipId,
    passes: Vec<CapturedNoteBatch>,
    prepare: impl FnOnce(&Project) -> Result<(), Invalid>,
) -> Result<(), Invalid> {
    editor
        .execute_midi_overdub_prepared(clip, passes, |_, candidate| prepare(candidate))
        .map(|_| ())
}

#[test]
fn one_prepared_overdub_retains_each_pass_in_performance_order() {
    let (mut editor, clip) = fixture(4);
    let stale = editor
        .stage_edit(
            crate::TrackCommand::AddTrack {
                name: "later".into(),
            }
            .into(),
        )
        .unwrap();
    let mut approved = None;
    apply(&mut editor, clip, layers(), |candidate| {
        approved = Some(candidate.snapshot());
        Ok(())
    })
    .unwrap();
    let finished = approved.unwrap();
    assert_eq!(editor.project().snapshot(), finished);
    assert!(editor.commit_staged_edit(stale).is_err());
    let last = editor
        .project()
        .midi_source(clip)
        .unwrap()
        .notes()
        .iter()
        .find(|note| note.pitch() == 60)
        .unwrap();
    assert_eq!((last.velocity(), last.expression().pressure), (72, 80));
    for count in [3, 2, 1, 0] {
        assert!(editor.undo());
        let notes = editor.project().midi_source(clip).unwrap().notes();
        assert_eq!(notes.len(), count, "undo removed more than one pass");
        assert!(notes.iter().all(|note| note.velocity() == 100));
    }
    assert!(!editor.undo());
    for _ in 0..4 {
        assert!(editor.redo());
    }
    assert_eq!(editor.project().snapshot(), finished);
}

#[test]
fn refused_layers_preserve_ids_and_both_history_stacks() {
    let (mut editor, clip) = fixture(4);
    apply(&mut editor, clip, vec![note(65), note(66)], |_| Ok(())).unwrap();
    assert!(editor.undo());
    let before = editor.project_arc();
    let history = editor.history_descriptions();
    let revision = editor.history_revision();
    for invalid in [
        vec![],
        vec![note(71), note(128)],
        vec![note(65), CapturedNoteBatch::Plain(Vec::new())],
        vec![note(59); Editor::MAX_OVERDUB_PASSES + 1],
    ] {
        assert!(
            apply(&mut editor, clip, invalid, |_| panic!(
                "invalid layers reached publication"
            ))
            .is_err()
        );
    }
    assert_eq!(
        apply(&mut editor, clip, layers(), |_| Err(Invalid(
            "graph refused"
        ))),
        Err(Invalid("graph refused"))
    );
    assert!(Arc::ptr_eq(&before, &editor.project_arc()));
    assert_eq!(editor.history_revision(), revision);
    assert_eq!(editor.history_descriptions(), history);
    assert!(editor.redo());
    assert_eq!(editor.project().midi_source(clip).unwrap().notes().len(), 2);
}

#[test]
fn only_the_oldest_overdub_edges_expire_at_history_capacity() {
    let (mut editor, clip) = fixture(2);
    apply(&mut editor, clip, vec![note(67)], |_| Ok(())).unwrap();
    apply(&mut editor, clip, layers(), |_| Ok(())).unwrap();
    let after = editor.project().snapshot();
    assert!(editor.next_midi_history_effect(false).is_some());
    assert!(editor.undo());
    assert!(editor.undo());
    assert!(!editor.undo());
    let notes = editor.project().midi_source(clip).unwrap().notes();
    assert_eq!(notes.len(), 3);
    assert!(
        notes
            .iter()
            .all(|note| [60, 61, 67].contains(&note.pitch()))
    );
    assert!(editor.redo());
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), after);
}

fn consecutive() -> (Editor, crate::TrackId, Vec<CapturedMidiCell>) {
    let (mut setup, _) = fixture(16);
    let track = setup.project().tracks()[0].id();
    let mut clips = Vec::new();
    for (i, batch) in layers().into_iter().enumerate() {
        let Created::Scene(scene) = setup
            .execute(
                crate::ClipCommand::AddScene {
                    name: format!("take {i}"),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("scene")
        };
        clips.push(CapturedMidiCell {
            track,
            scene,
            source_length: BeatTime::ONE,
            notes: batch,
        });
    }
    (
        Editor::new(setup.project().clone(), 16).unwrap(),
        track,
        clips,
    )
}

#[test]
fn consecutive_midi_cells_publish_once_and_undo_in_performance_order() {
    let (mut editor, _, clips) = consecutive();
    let mut published = 0;
    editor
        .execute_midi_cells_prepared(clips, |_, candidate| {
            published += 1;
            assert_eq!(candidate.session_cells().len(), 5);
            Ok::<(), Invalid>(())
        })
        .unwrap();
    assert_eq!(published, 1);
    let final_state = editor.project().snapshot();
    for expected in [4, 3, 2, 1] {
        assert!(editor.undo());
        assert_eq!(editor.project().session_cells().len(), expected);
    }
    assert!(!editor.undo());
    for expected in 2..=5 {
        assert!(editor.redo());
        assert_eq!(editor.project().session_cells().len(), expected);
    }
    assert_eq!(editor.project().snapshot(), final_state);
}

#[test]
fn refused_consecutive_cells_preserve_the_original_document_and_redo() {
    for case in 0..3 {
        let (mut editor, _, mut cells) = consecutive();
        editor
            .execute(
                crate::TrackCommand::AddTrack {
                    name: "prior".into(),
                }
                .into(),
            )
            .unwrap();
        let prior = editor.project().snapshot();
        assert!(editor.undo());
        let before = editor.project().snapshot();
        if case == 0 {
            cells[3].scene = cells[0].scene;
        }
        if case == 1 {
            cells[3].notes = CapturedNoteBatch::Plain(Vec::new());
        }
        let result = editor.execute_midi_cells_prepared(cells, |_, _| {
            assert_eq!(case, 2, "invalid destination reached preparation");
            Err::<(), _>(Invalid("fixture publication refused"))
        });
        assert!(result.is_err());
        assert_eq!(editor.project().snapshot(), before);
        assert!(!editor.undo());
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), prior);
    }
}

#[test]
fn midi_intervals_keep_their_own_track_even_in_the_same_scene() {
    let (mut editor, first, mut cells) = consecutive();
    let Created::Track(other) = editor
        .execute(
            crate::TrackCommand::AddTrack {
                name: "second keys".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("track")
    };
    let scenes = [cells[0].scene, cells[2].scene];
    cells[1].track = other;
    cells[3].track = other;
    cells[1].scene = scenes[0];
    cells[3].scene = scenes[1];
    let result = editor.execute_midi_cells_prepared(cells, |_, _| Ok::<_, Invalid>(()));
    assert!(
        result.is_ok(),
        "separate midi destinations collapsed: {result:?}"
    );
    let after = editor.project().snapshot();
    for i in (0..4).rev() {
        let track = if i % 2 == 0 { first } else { other };
        let clip = editor
            .project()
            .session_cell(track, scenes[i / 2])
            .unwrap()
            .clip_id()
            .unwrap();
        let source = editor.project().midi_source(clip).unwrap();
        assert_eq!(source.notes()[0].pitch(), [60, 61, 62, 60][i]);
        assert_eq!(source.loop_end(), BeatTime::ONE);
        assert!(editor.undo());
        assert!(
            editor
                .project()
                .session_cell(track, scenes[i / 2])
                .is_none()
        );
    }
    for _ in 0..4 {
        assert!(editor.redo());
    }
    assert_eq!(editor.project().snapshot(), after);
}
