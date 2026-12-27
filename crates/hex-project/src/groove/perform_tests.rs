use super::*;
use crate::{
    AudioEventEdit, ClipCommand, Created, Editor, MidiCommand, MidiNoteInsert, TrackCommand,
};

const STEP: u64 = BeatTime::ONE.raw() / 4;

fn source() -> Groove {
    Groove {
        name: "laid back".into(),
        cycle: BeatTime::ONE,
        hits: vec![
            (BeatTime::ZERO, 120),
            (BeatTime::from_raw(STEP + STEP / 4), 60),
        ]
        .into(),
        settings: GrooveSettings {
            accent: 50,
            timing: 50,
            ..Default::default()
        },
    }
}

fn fixture() -> (Editor, ClipId, ClipId) {
    let mut e = Editor::new(Project::new(48000).unwrap(), 24).unwrap();
    let Created::Track(track) = e
        .execute(
            TrackCommand::AddTrack {
                name: "notes".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("track")
    };
    let note = |time, pitch| MidiNoteInsert {
        active: true,
        start: BeatTime::from_raw(time),
        duration: BeatTime::from_raw(STEP / 2),
        pitch,
        channel: 2,
        velocity: 100,
    };
    let Created::Clip(midi) = e
        .execute(
            MidiCommand::PlaceMidiClipWithNotes {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(2).unwrap(),
                notes: vec![
                    note(STEP, 60),
                    note(STEP, 64),
                    note(2 * STEP, 70),
                    note(5 * STEP, 60),
                ],
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("midi")
    };
    let Created::Imported { clip: audio, .. } = e
        .execute(
            ClipCommand::ImportAudioTrack {
                name: "hits".into(),
                path: "hits.wav".into(),
                sample_rate: 48000,
                frames: 48000,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("audio")
    };
    for (start, end) in [(0, 6000), (9000, 48000)] {
        e.execute(
            ClipCommand::EditAudioEvents {
                clip: audio,
                operation: AudioEventEdit::Delete { start, end },
            }
            .into(),
        )
        .unwrap();
    }
    e.execute(TrackCommand::EditGroove(GrooveEdit::Add(source())).into())
        .unwrap();
    (e, midi, audio)
}

#[test]
fn same_performance_moves_layered_notes_and_event_gaps_in_one_history_step() {
    let (mut e, midi, audio) = fixture();
    let before = e.project().clone();
    let event = before.clip(audio).unwrap().audio_events().events[0];
    e.execute(
        TrackCommand::EditGroove(GrooveEdit::Apply {
            original: source(),
            clips: vec![midi, audio],
        })
        .into(),
    )
    .unwrap();
    let notes = e.project().midi_clip(midi).unwrap().notes();
    for old in before.midi_clip(midi).unwrap().notes() {
        let n = notes.iter().find(|n| n.id() == old.id()).unwrap();
        if n.pitch() == 70 {
            assert_eq!(n, old);
            continue;
        }
        assert_eq!(n.start().raw(), old.start().raw() + STEP / 8);
        assert_eq!(n.velocity(), 80);
        assert_eq!(n.duration(), old.duration());
        assert_eq!(n.expression(), old.expression());
        assert_eq!(n.channel(), old.channel());
    }
    let moved = e.project().clip(audio).unwrap().audio_events().events[0];
    assert_eq!((moved.start, moved.end), (6750, 9750));
    assert_eq!(
        (moved.source_start, moved.id),
        (event.source_start, event.id)
    );
    assert!((moved.gain.linear() - 0.75).abs() < 0.0001);
    let after = e.project().clone();
    assert!(e.undo());
    assert_eq!(e.project(), &before);
    assert!(e.redo());
    assert_eq!(e.project(), &after);
}

#[test]
fn neutral_strengths_preserve_the_source_and_random_is_repeatable() {
    let (e, midi, audio) = fixture();
    let before = e.project();
    let mut neutral = source();
    neutral.settings.timing = 0;
    neutral.settings.accent = 0;
    let perform = |g: &Groove| {
        let mut p = before.clone();
        p.perform_groove(g, &[midi, audio]).unwrap();
        p
    };
    assert_eq!(perform(&neutral), *before);
    neutral.settings.random = 100;
    let changed = perform(&neutral);
    assert_eq!(changed, perform(&neutral));
    let notes = changed.midi_clip(midi).unwrap().notes();
    assert_eq!(notes[0].start(), notes[1].start());
    assert_ne!(notes[0].start().raw(), STEP);
    assert!(notes[0].start().raw().abs_diff(STEP) <= STEP / 4);
    let mut q = source();
    q.settings = GrooveSettings {
        timing: 0,
        accent: 0,
        quantize: 100,
        ..Default::default()
    };
    assert_eq!(
        Pattern::new(&q).perform(STEP + STEP / 5).0,
        -i128::from(STEP / 5)
    );
}

#[test]
fn nearby_gates_and_muted_notes_are_never_overwritten() {
    let (e, midi, _) = fixture();
    let mut p = e.project().clone();
    let notes = &mut p.midi_source_mut(midi).unwrap().notes;
    let later = notes
        .iter_mut()
        .find(|n| n.start.raw() == 5 * STEP)
        .unwrap();
    later.start = BeatTime::from_raw(STEP + STEP / 2 + STEP / 16);
    later.active = false;
    let muted = later.clone();
    p.perform_groove(&source(), &[midi]).unwrap();
    let notes = p.midi_clip(midi).unwrap().notes();
    let first = notes.iter().find(|n| n.pitch == 60 && n.active).unwrap();
    assert_eq!(first.start.raw() + first.duration.raw(), muted.start.raw());
    assert_eq!(notes.iter().find(|n| n.id == muted.id), Some(&muted));
}

#[test]
fn tempo_at_the_audio_onset_controls_the_shift_and_invalid_batches_are_atomic() {
    let (mut e, midi, audio) = fixture();
    e.execute(
        TrackCommand::SetTempoPoint {
            beat: BeatTime::from_raw(STEP),
            tempo: crate::Tempo::new(60_000_000).unwrap(),
        }
        .into(),
    )
    .unwrap();
    let before = e.project().clone();
    let apply = |clips| {
        TrackCommand::EditGroove(GrooveEdit::Apply {
            original: source(),
            clips,
        })
        .into()
    };
    assert!(e.execute(apply(vec![midi, audio, audio])).is_err());
    assert_eq!(e.project(), &before);
    e.execute(apply(vec![audio])).unwrap();
    let event = e.project().clip(audio).unwrap().audio_events().events[0];
    assert_eq!((event.start, event.end), (7500, 10500));
    assert_eq!(event.source_start, 6000);
}

#[test]
fn an_adjacent_muted_event_blocks_movement_without_losing_its_source_or_changing_gain() {
    let (mut e, _, audio) = fixture();
    e.execute(
        ClipCommand::EditAudioEvents {
            clip: audio,
            operation: AudioEventEdit::SetRangeActive {
                start: 7500,
                end: 9000,
                active: false,
            },
        }
        .into(),
    )
    .unwrap();
    let before = e.project().clip(audio).unwrap().audio_events();
    assert_eq!(before.events.len(), 2);
    e.execute(
        TrackCommand::EditGroove(GrooveEdit::Apply {
            original: source(),
            clips: vec![audio],
        })
        .into(),
    )
    .unwrap();
    let after = e.project().clip(audio).unwrap().audio_events();
    assert_eq!(after.events[1], before.events[1]);
    let first = after.events[0];
    assert_eq!((first.start, first.end), (6000, 7500));
    assert!((first.gain.linear() - 0.75).abs() < 0.0001);
}

#[test]
fn links_play_from_authored_material_commit_only_one_and_recall_the_rest() {
    let (mut e, midi, audio) = fixture();
    let before = e.project().clone();
    let edit = |op| TrackCommand::EditGroove(op).into();
    e.execute(edit(GrooveEdit::Assign {
        groove: Some(source()),
        clips: vec![midi, audio],
    }))
    .unwrap();
    let authored = e.project().clone();
    assert_eq!(authored.midi_clip(midi), before.midi_clip(midi));
    assert_eq!(authored.clip(audio), before.clip(audio));
    let heard = authored.groove_playback().unwrap().into_owned();
    assert_ne!(heard.midi_clip(midi), before.midi_clip(midi));
    assert_ne!(heard.clip(audio), before.clip(audio));
    let change = |original: Groove, timing| GrooveEdit::Update {
        settings: GrooveSettings {
            timing,
            ..original.settings
        },
        name: original.name.to_string(),
        original,
    };
    e.execute(edit(change(source(), 80))).unwrap();
    assert_ne!(
        e.project().groove_playback().unwrap().clip(audio),
        heard.clip(audio)
    );
    e.execute(edit(change(e.project().grooves()[0].clone(), 50)))
        .unwrap();
    assert_eq!(e.project().groove_playback().unwrap().as_ref(), &heard);
    e.execute(edit(GrooveEdit::Commit(vec![midi]))).unwrap();
    assert_eq!(e.project().midi_clip(midi), heard.midi_clip(midi));
    assert!(e.project().groove_for_clip(midi).is_none());
    assert_eq!(e.project().groove_for_clip(audio), Some(&source()));
    assert_eq!(e.project().groove_playback().unwrap().as_ref(), &heard);
    let restored = Project::from_snapshot(e.project().snapshot()).unwrap();
    assert_eq!(&restored, e.project());
    assert!(e.undo());
    assert_eq!(e.project(), &authored);
    assert!(e.redo());
    e.execute(edit(GrooveEdit::Assign {
        groove: None,
        clips: vec![audio],
    }))
    .unwrap();
    assert_eq!(
        e.project().groove_playback().unwrap().clip(audio),
        before.clip(audio)
    );
    e.execute(edit(GrooveEdit::Remove(source()))).unwrap();
    assert_eq!(e.project().midi_clip(midi), heard.midi_clip(midi));
    assert!(!e.project().has_groove_links());
}

#[test]
fn removing_a_groove_or_clip_preserves_the_other_assignments_and_bounce_scope() {
    let (mut e, midi, audio) = fixture();
    let mut second = source();
    second.name = "second".into();
    let edit = |op| TrackCommand::EditGroove(op).into();
    e.execute(edit(GrooveEdit::Add(second.clone()))).unwrap();
    for (clip, g) in [(midi, source()), (audio, second.clone())] {
        e.execute(edit(GrooveEdit::Assign {
            groove: Some(g),
            clips: vec![clip],
        }))
        .unwrap();
    }
    let track = e.project().tracks()[0].id();
    let subset = e.project().snapshot_for_track_bounce(track).unwrap();
    let bounced = Project::from_snapshot(subset).unwrap();
    assert_eq!(bounced.groove_for_clip(midi), Some(&source()));
    assert_eq!(bounced.groove_for_clip(audio), None);
    e.execute(edit(GrooveEdit::Remove(source()))).unwrap();
    assert_eq!(e.project().groove_for_clip(midi), None);
    assert_eq!(e.project().groove_for_clip(audio), Some(&second));
    e.execute(ClipCommand::RemoveClip(audio).into()).unwrap();
    assert!(!e.project().has_groove_links());
    assert!(e.undo());
    assert_eq!(e.project().groove_for_clip(audio), Some(&second));
}
