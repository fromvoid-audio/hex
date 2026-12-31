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
