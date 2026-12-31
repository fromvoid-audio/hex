//! Open-ended takes into an empty Console cell.
use super::*;
use hex_project::SessionCellContent;

/// 4,000 frames per beat at 120 bpm.
fn empty_cell() -> (Editor, TrackId, SceneId) {
    let (project, track, _) = fixture();
    let mut editor = Editor::new(project, 16).unwrap();
    let add = hex_project::ClipCommand::AddScene { name: "a".into() };
    let Created::Scene(scene) = editor.execute(Command::from(add)).unwrap() else {
        panic!("scene")
    };
    (editor, track, scene)
}

fn punch(editor: &Editor, track: TrackId, scene: SceneId, frame: u64) -> MidiTakeBinding {
    let grid = hex_project::ResolvedInputGrid::off();
    MidiTakeBinding::capture_session_cell(editor.project(), track, scene, None, frame, grid)
        .unwrap()
}

/// Commits the take and returns the clip length and its `(start, duration, pitch)`.
fn commit(
    editor: &mut Editor,
    take: &MidiTakeBinding,
    notes: &[RecordedMidiNote],
    stop: u64,
) -> (BeatTime, Vec<(BeatTime, BeatTime, u8)>) {
    let command = finish_take(editor.project(), take, notes, stop).unwrap();
    editor.execute(command.unwrap()).unwrap();
    let (track, scene) = take.new_session_cell().unwrap();
    let Some(SessionCellContent::Midi(clip)) = editor.project().session_cell(track, scene) else {
        panic!("recorded clip")
    };
    assert!(clip.source().looping());
    let notes = clip.source().notes().iter();
    (
        clip.source().loop_end(),
        notes
            .map(|note| (note.start(), note.duration(), note.pitch()))
            .collect(),
    )
}

#[test]
fn a_cell_take_starts_and_ends_on_beat_lines_and_is_one_undo_step() {
    let (mut editor, track, scene) = empty_cell();
    // The arrangement loop does not concern the performance clock.
    let region = hex_project::TrackCommand::SetLoopRegion {
        start: 0,
        end: 8_000,
        enabled: true,
    };
    editor.execute(Command::from(region)).unwrap();
    let take = punch(&editor, track, scene, 9_000);
    assert_eq!(take.first_frame(), 8_000);
    assert!(take.is_open_ended());
    // Ended a quarter beat late: the clip is four beats, and the note played
    // after the line is trimmed.
    let notes = [
        note(10_000, 12_000, 60),
        note(22_000, 24_900, 64),
        note(24_200, 24_900, 67),
    ];
    let (length, recorded) = commit(&mut editor, &take, &notes, 25_000);
    assert_eq!(length, beat(4));
    let half = BeatTime::from_ratio(1, 2).unwrap();
    assert_eq!(
        recorded,
        [
            (half, half, 60),
            (BeatTime::from_ratio(7, 2).unwrap(), half, 64)
        ]
    );
    // A second take cannot overwrite the new clip.
    assert!(finish_take(editor.project(), &take, &notes, 25_000).is_err());
    assert!(editor.undo());
    // Undo keeps the next free id, so compare what the take added.
    assert!(editor.project().session_cells().is_empty());
}

#[test]
fn a_short_or_early_ended_cell_take_keeps_what_was_played() {
    let (mut editor, track, scene) = empty_cell();
    let take = punch(&editor, track, scene, 8_000);
    // Rounding down would drop the only note.
    let (length, recorded) = commit(&mut editor, &take, &[note(12_400, 12_800, 60)], 13_000);
    assert_eq!((length, recorded.len()), (beat(2), 1));
    editor.undo();
    let (length, _) = commit(&mut editor, &take, &[note(8_100, 8_200, 60)], 8_300);
    assert_eq!(length, beat(1));
    editor.undo();
    assert!(
        finish_take(editor.project(), &take, &[], 30_000)
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_cell_take_quantizes_to_the_performance_grid() {
    let (mut editor, track, scene) = empty_cell();
    let grid =
        hex_project::ResolvedInputGrid::fixed(editor.project().meter_map(), BeatTime::ONE).unwrap();
    let take =
        MidiTakeBinding::capture_session_cell(editor.project(), track, scene, None, 9_000, grid)
            .unwrap();
    let (_, recorded) = commit(&mut editor, &take, &[note(12_300, 14_000, 60)], 16_000);
    assert_eq!(recorded[0].0, beat(1));
}

#[test]
fn a_cell_take_refuses_an_occupied_cell_and_a_missing_instrument() {
    let (mut editor, track, scene) = empty_cell();
    let grid = hex_project::ResolvedInputGrid::off();
    let stop = hex_project::ClipCommand::SetSessionStopCell { track, scene };
    editor.execute(Command::from(stop)).unwrap();
    let capture = |editor: &Editor, track| {
        MidiTakeBinding::capture_session_cell(editor.project(), track, scene, None, 0, grid.clone())
    };
    assert!(capture(&editor, track).is_err());
    editor.undo();
    assert!(capture(&editor, track).is_ok());
    let add = hex_project::TrackCommand::AddTrack {
        name: "audio".into(),
    };
    let Created::Track(audio) = editor.execute(Command::from(add)).unwrap() else {
        panic!("track")
    };
    assert!(capture(&editor, audio).is_err());
}

#[test]
fn scheduled_cell_end_keeps_the_subdivision_and_cuts_a_held_note() {
    let (mut editor, track, scene) = empty_cell();
    let mut take = punch(&editor, track, scene, 8_000);
    let half = BeatTime::from_ratio(1, 2).unwrap();
    take.set_session_end(BeatTime::from_ratio(5, 2).unwrap())
        .unwrap();
    let (length, notes) = commit(&mut editor, &take, &[note(8_000, 10_000, 60)], 10_000);
    assert_eq!((length, notes), (half, vec![(BeatTime::ZERO, half, 60)]));
}

#[test]
fn the_acknowledged_punch_defines_the_saved_loop_not_the_request() {
    let (mut editor, track, scene) = empty_cell();
    let mut take = punch(&editor, track, scene, 9000);
    assert!(take.set_session_start(15990, beat(4)).is_err());
    take.set_session_start(16000, beat(4)).unwrap();
    take.set_session_end(beat(8)).unwrap();
    assert_eq!(take.first_frame(), 16000);
    let (length, events) = commit(
        &mut editor,
        &take,
        &[note(16000, 20000, 60), note(28000, 32000, 61)],
        32000,
    );
    assert_eq!(length, beat(4));
    assert_eq!(
        events,
        [(BeatTime::ZERO, beat(1), 60), (beat(3), beat(1), 61)]
    );
}

const BAR: u64 = 16_000;

fn performance() -> CompletedMidiTake {
    let mut notes = Vec::new();
    let mut expressions = Vec::new();
    for i in 0..16 {
        if i == 6 {
            continue;
        }
        let start = i * BAR;
        let edge = start + BAR;
        notes.push(note(start, start + 800, 48 + i as u8));
        expressions.push(RecordedNoteExpression::default());
        let release = (edge + 320).min(BAR * 16);
        notes.push(note(edge - 301, release, 80));
        expressions.push(RecordedNoteExpression {
            initial: Default::default(),
            points: [edge - 34, release]
                .into_iter()
                .map(|frame| RecordedExpressionSample {
                    frame,
                    pitch_offset_cents: 0,
                    timbre: 32,
                    pressure: i as u8 + 1,
                })
                .collect(),
        });
    }
    CompletedMidiTake {
        notes,
        expressions,
        author_order: None,
        stop_frame: BAR * 16,
    }
}

#[test]
fn consecutive_cells_commit_once_each_with_their_own_gates_and_expression() {
    let (mut editor, track, _) = empty_cell();
    let cuts = (1..16).map(|i| i * BAR).collect::<Vec<_>>();
    let segments = performance()
        .into_console_segments(0, &cuts)
        .map_err(|(_, why)| why)
        .unwrap();
    assert_eq!(segments.len(), 16);
    for (i, capture) in segments.iter().enumerate() {
        let i = i as u64;
        assert_eq!(capture.stop_frame, (i + 1) * BAR);
        let Created::Scene(scene) = editor
            .execute(
                hex_project::ClipCommand::AddScene {
                    name: format!("part {i}"),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("scene")
        };
        let mut take = punch(&editor, track, scene, i * BAR);
        take.set_session_end(beat(4 * (i + 1))).unwrap();
        let command = finish_take_with_expression(
            editor.project(),
            &take,
            &capture.notes,
            &capture.expressions,
            capture.stop_frame,
        )
        .unwrap();
        if i == 6 {
            assert!(command.is_none());
            continue;
        }
        editor.execute(command.unwrap()).unwrap();
        let Some(SessionCellContent::Midi(clip)) = editor.project().session_cell(track, scene)
        else {
            panic!("recorded clip")
        };
        let source = clip.source();
        assert_eq!(source.loop_end(), beat(4));
        assert_eq!(source.notes().len(), 2);
        assert_eq!(source.notes()[0].pitch(), 48 + i as u8);
        assert_eq!(source.notes()[0].start(), BeatTime::ZERO);
        assert_eq!(capture.notes[1].end_frame, (i + 1) * BAR);
        let curve = &capture.expressions[1].points;
        assert_eq!(curve[0].pressure, i as u8 + 1);
        assert!(curve.iter().all(|p| p.frame <= capture.stop_frame));
    }
}

#[test]
fn segment_refusal_returns_the_original_notes_and_curves() {
    fn refused(take: CompletedMidiTake, cuts: &[u64]) {
        let expected = (
            take.stop_frame,
            take.notes.clone(),
            take.expressions.clone(),
        );
        let (retained, _) = take.into_console_segments(0, cuts).err().unwrap();
        assert_eq!(
            (retained.stop_frame, retained.notes, retained.expressions),
            expected
        );
    }
    for cuts in [
        &[BAR, BAR][..],
        &[0],
        &[BAR * 16],
        &[BAR * 17],
        &[BAR, BAR - 1],
    ] {
        refused(performance(), cuts);
    }
    let mut t = performance();
    t.expressions.pop();
    refused(t, &[BAR]);
    let mut t = performance();
    t.notes.swap(0, 2);
    refused(t, &[BAR]);
    let mut t = performance();
    t.expressions[1].points[1].frame = BAR + 321;
    refused(t, &[BAR]);
    let mut t = performance();
    t.author_order = Some(MidiAuthorOrder(vec![]));
    refused(t, &[BAR]);
}

#[test]
fn plain_takes_keep_empty_cells_and_clip_at_the_last_sample() {
    let capture = CompletedMidiTake {
        notes: vec![note(BAR - 1, BAR + 100, 64), note(BAR, BAR + 100, 65)],
        expressions: Vec::new(),
        author_order: None,
        stop_frame: BAR * 3,
    };
    let cells = capture
        .into_console_segments(0, &[BAR, BAR * 2])
        .map_err(|(_, e)| e)
        .unwrap();
    assert_eq!(cells.len(), 3);
    assert_eq!(cells[0].notes, [note(BAR - 1, BAR, 64)]);
    assert_eq!(cells[1].notes, [note(BAR, BAR + 100, 65)]);
    assert!(cells[2].notes.is_empty());
    assert!(cells.iter().all(|t| t.expressions.is_empty()));
}
