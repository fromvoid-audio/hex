use super::*;
use crate::{NoteExpression, NoteId};

#[test]
fn three_phrases_are_repeatable_and_bounded() {
    let end = BeatTime::from_ratio(31, 8).unwrap();
    let [rail, orbit, drift] = [Kind::Rail, Kind::Orbit, Kind::Drift].map(|kind| {
        let g = Generator::new(kind);
        let notes = g.notes(end, &[]).unwrap();
        assert!(!notes.is_empty());
        assert_eq!(notes, g.notes(end, &[]).unwrap());
        assert!(
            notes
                .iter()
                .all(|n| n.duration.raw() > 0 && n.start.raw() + n.duration.raw() <= end.raw())
        );
        notes
    });
    assert_eq!(rail[0].pitch, 48);
    assert_eq!(rail[1].pitch, 55);
    assert_eq!(
        orbit
            .iter()
            .map(|n| n.start.raw() * 4 / BeatTime::ONE.raw())
            .collect::<Vec<_>>(),
        [0, 4, 7, 10, 13]
    );
    assert!(drift.iter().any(|n| n.pitch != 48));
    assert_ne!(drift, rail);
}

#[test]
fn movement_is_stepped_and_existing_gates_win() {
    let mut g = Generator::new(Kind::Rail);
    g.steps.fill(1);
    g.moves.push((BeatTime::ONE, Control::Root, 60));
    let existing = MidiNote {
        id: NoteId(1),
        active: true,
        start: BeatTime::from_ratio(1, 8).unwrap(),
        duration: BeatTime::from_ratio(1, 4).unwrap(),
        pitch: 48,
        channel: 3,
        velocity: 90,
        expression: NoteExpression::default(),
        expression_points: vec![],
    };
    let notes = g
        .notes(BeatTime::from_quarters(2).unwrap(), &[existing])
        .unwrap();
    assert_eq!(
        notes.iter().map(|n| n.pitch).collect::<Vec<_>>(),
        [48, 48, 60, 60, 60, 60]
    );
    assert_eq!(notes[0].start, BeatTime::from_ratio(1, 2).unwrap());
    assert_eq!(notes[2].start, BeatTime::ONE);
}

#[test]
fn invalid_or_oversized_patterns_fail_before_expansion() {
    let mut g = Generator::new(Kind::Drift);
    assert!(g.notes(BeatTime::from_raw(u64::MAX), &[]).is_err());
    g.moves.push((BeatTime::ZERO, Control::Step(16), 1));
    assert!(g.notes(BeatTime::ONE, &[]).is_err());
    g.moves.clear();
    g.division = 0;
    assert!(g.notes(BeatTime::ONE, &[]).is_err());
}

#[test]
fn overdubbing_rotation_keeps_velocity_and_rejects_bad_moves() {
    let mut g = Generator::new(Kind::Orbit);
    g.set(Control::Pulses, 1, None).unwrap();
    let at = Some(BeatTime::ZERO);
    g.set(Control::Rotate, 1, at).unwrap();
    g.set(Control::Velocity, 65, at).unwrap();
    g.set(Control::Rotate, 3, at).unwrap();
    assert_eq!(g.moves.len(), 2);
    let notes = g.notes(BeatTime::ONE, &[]).unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].start, BeatTime::from_ratio(3, 4).unwrap());
    assert_eq!(notes[0].velocity, 65);
    assert!(g.set(Control::Step(0), 1, at).is_err());
    assert!(g.set(Control::Length, 0, at).is_err());
    g.moves.reverse();
    assert!(g.validate(BeatTime::ONE).is_err());
}

#[test]
fn changing_seed_changes_the_walk_and_zero_density_rests() {
    let mut g = Generator::new(Kind::Drift);
    let end = BeatTime::from_quarters(8).unwrap();
    g.density = 100;
    let a = g.notes(end, &[]).unwrap();
    g.set(Control::Seed, 18, None).unwrap();
    let b = g.notes(end, &[]).unwrap();
    assert_eq!(a.len(), 32);
    assert_ne!(a, b);
    g.set(Control::Density, 0, None).unwrap();
    assert!(g.notes(end, &[]).unwrap().is_empty());
}

#[test]
fn live_layer_and_bake_are_reversible_without_rewriting_authored_notes() {
    use crate::{Created, Editor, MidiCommand, Project};
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(
            MidiCommand::AddMidiTrack {
                name: "midi".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!()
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
        panic!()
    };
    editor
        .execute(
            MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 48,
                channel: 3,
                velocity: 90,
            }
            .into(),
        )
        .unwrap();
    let authored = editor.project().midi_source(clip).unwrap().notes()[0].clone();
    let mut g = Generator::new(Kind::Orbit);
    g.set(Control::Root, 60, Some(BeatTime::ONE)).unwrap();
    editor
        .execute(
            MidiCommand::SetMidiGenerator {
                clip,
                generator: Some(g.clone()),
            }
            .into(),
        )
        .unwrap();
    let live = editor.project().clone();
    let source = live.midi_source(clip).unwrap();
    assert_eq!(source.generator(), Some(&g));
    assert_eq!(source.notes(), std::slice::from_ref(&authored));
    let ghosts = source.generated_notes().unwrap();
    assert_eq!(ghosts.len(), 4);
    assert_eq!(Project::from_snapshot(live.snapshot()).unwrap(), live);
    editor
        .execute(MidiCommand::BakeMidiGenerator { clip }.into())
        .unwrap();
    let baked = editor.project().clone();
    let source = baked.midi_source(clip).unwrap();
    assert!(source.generator().is_none());
    assert_eq!(source.notes()[0], authored);
    assert_eq!(source.notes().len(), ghosts.len() + 1);
    for (n, ghost) in source.notes()[1..].iter().zip(ghosts) {
        assert_eq!(
            (n.start(), n.duration(), n.pitch(), n.velocity()),
            (ghost.start, ghost.duration, ghost.pitch, ghost.velocity)
        );
    }
    assert!(editor.undo());
    // Undo restores musical state while keeping allocated identities retired.
    let mut expected = live.snapshot();
    expected.next_id = baked.next_identity();
    assert_eq!(editor.project().snapshot(), expected);
    assert!(editor.redo());
    assert_eq!(editor.project(), &baked);
}
