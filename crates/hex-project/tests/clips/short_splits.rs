//! At 48 kHz and 120 bpm the minimum clip length, 1/128, is 750 frames.
use hex_project::{
    BeatTime, ClipCommand, Command, Created, Editor, Invalid, MidiCommand, Project, SplitTarget,
    TimeRange, TrackCommand, TrackId,
};

const START: u64 = 48_000;

/// One clip of `length` frames starting at `START`.
fn fixture(midi: bool, length: u64) -> (Editor, TrackId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(TrackCommand::AddTrack { name: "t".into() }.into())
        .unwrap()
    else {
        panic!("track")
    };
    let place = if midi {
        MidiCommand::PlaceMidiClip {
            track,
            start: beat(START),
            length: beat(length),
        }
        .into()
    } else {
        let Created::Asset(asset) = editor
            .execute(
                ClipCommand::AddAsset {
                    path: "a.wav".into(),
                    sample_rate: 48_000,
                    frames: length,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("asset")
        };
        ClipCommand::PlaceClip {
            track,
            asset,
            start: START,
            duration: length,
            source_offset: 0,
            source_length: length,
            looping: false,
        }
        .into()
    };
    editor.execute(place).unwrap();
    (editor, track)
}

fn beat(frame: u64) -> BeatTime {
    BeatTime::from_ratio(frame, 24_000).unwrap()
}

/// Start and end of every clip, relative to the original clip.
fn pieces(project: &Project, track: TrackId) -> Vec<(u64, u64)> {
    let track = project.track(track).unwrap();
    let frame = |beat| project.tempo_map().beat_to_frame(BeatTime::from_raw(beat));
    let audio = track
        .clips()
        .iter()
        .map(|clip| (clip.start(), clip.start() + clip.duration()));
    let midi = track.midi_clips().iter().map(|clip| {
        let start = clip.start().raw();
        (
            frame(start).unwrap(),
            frame(start + clip.length().raw()).unwrap(),
        )
    });
    audio
        .chain(midi)
        .map(|(start, end)| (start - START, end - START))
        .collect()
}

/// Run an edit the way the session does.
fn run(editor: &mut Editor, command: Command) -> Result<Created, Invalid> {
    let resolved = editor.project().resolve_clip_edit_length(&command)?;
    editor.execute(resolved.unwrap_or(command))
}

fn cut(track: TrackId, from: u64, to: u64, fade: bool) -> Command {
    let target = if from == to {
        SplitTarget::Tracks {
            tracks: vec![track],
            frame: START + from,
        }
    } else {
        SplitTarget::Range(TimeRange::new(vec![track], START + from, START + to).unwrap())
    };
    match target {
        target if fade => ClipCommand::SplitWithAutoFade {
            target,
            milliseconds: 5,
        },
        SplitTarget::Tracks { tracks, frame } => ClipCommand::SplitTracksAtFrame { tracks, frame },
        SplitTarget::Range(range) => ClipCommand::SplitTimeRange { range },
        SplitTarget::Clip { clip, frame } => ClipCommand::SplitClip { clip, frame },
    }
    .into()
}

#[test]
fn a_split_removes_only_the_pieces_below_the_minimum() {
    for (from, to, expected) in [
        (749, 749, vec![(749, 48_000)]),
        (750, 750, vec![(0, 750), (750, 48_000)]),
        (47_250, 47_250, vec![(0, 47_250), (47_250, 48_000)]),
        (47_251, 47_251, vec![(0, 47_251)]),
        (24_000, 24_749, vec![(0, 24_000), (24_749, 48_000)]),
        (300, 47_900, vec![(300, 47_900)]),
    ] {
        for (midi, fade) in [(false, false), (false, true), (true, false)] {
            let (mut editor, track) = fixture(midi, 48_000);
            let before = editor.project().clone();
            let ids = |project: &Project| {
                let track = project.track(track).unwrap();
                let audio = track.clips().iter().map(|clip| clip.id());
                audio
                    .chain(track.midi_clips().iter().map(|clip| clip.id()))
                    .collect::<Vec<_>>()
            };
            run(&mut editor, cut(track, from, to, fade)).unwrap();
            assert_eq!(pieces(editor.project(), track), expected, "midi {midi}");
            // The first remaining piece is still the clip that was selected.
            assert_eq!(ids(editor.project())[0], ids(&before)[0]);
            let after = editor.project().clone();
            assert!(editor.undo());
            assert_eq!(editor.project().tracks(), before.tracks());
            assert!(editor.redo());
            assert_eq!(editor.project().tracks(), after.tracks());
        }
    }
}

#[test]
fn a_single_clip_split_removes_its_short_piece() {
    for (midi, locked) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mut editor, track) = fixture(midi, 48_000);
        let content = editor.project().track(track).unwrap();
        let command = if midi {
            Command::from(MidiCommand::SplitMidiClip {
                clip: content.midi_clips()[0].id(),
                beat: beat(START + 100),
            })
        } else {
            Command::from(ClipCommand::SplitClip {
                clip: content.clips()[0].id(),
                frame: START + 100,
            })
        };
        run(&mut editor, command.with_locked_automation(locked)).unwrap();
        assert_eq!(pieces(editor.project(), track), [(100, 48_000)]);
    }
}

#[test]
fn a_clip_too_small_to_cut_stays_whole() {
    for midi in [false, true] {
        let (mut editor, track) = fixture(midi, 1_000);
        let before = editor.project().clone();
        assert_eq!(
            run(&mut editor, cut(track, 500, 500, false)),
            Err(Invalid("clip would be shorter than 1/128"))
        );
        assert_eq!(editor.project(), &before);
    }
}

#[test]
fn a_cut_at_the_minimum_survives_rounding_to_a_whole_frame() {
    // At 128 bpm 1/128 spans 703.125 frames, so a cut 703 frames in is legal.
    for (at, count) in [(702, 1), (703, 2)] {
        let (mut editor, track) = fixture(true, 48_000);
        editor
            .execute(
                TrackCommand::SetTempoPoint {
                    beat: BeatTime::ZERO,
                    tempo: hex_project::Tempo::new(128_000_000).unwrap(),
                }
                .into(),
            )
            .unwrap();
        let project = editor.project();
        let clip = &project.track(track).unwrap().midi_clips()[0];
        let frame = project.tempo_map().beat_to_frame(clip.start()).unwrap() + at;
        let split = ClipCommand::SplitTracksAtFrame {
            tracks: vec![track],
            frame,
        };
        run(&mut editor, split.into()).unwrap();
        let clips = editor.project().track(track).unwrap().midi_clips();
        assert_eq!(clips.len(), count, "{at}");
    }
}

#[test]
fn range_mute_cleans_only_new_fragments_on_a_mixed_selection_and_undoes_once() {
    let (mut editor, audio) = fixture(false, 48_000);
    let add_track = |editor: &mut Editor, name: &str| {
        let Created::Track(track) = editor
            .execute(TrackCommand::AddTrack { name: name.into() }.into())
            .unwrap()
        else {
            panic!("track")
        };
        track
    };
    let midi = add_track(&mut editor, "midi");
    let short = add_track(&mut editor, "whole");
    editor
        .execute(
            MidiCommand::PlaceMidiClip {
                track: midi,
                start: beat(START),
                length: beat(48_000),
            }
            .into(),
        )
        .unwrap();
    editor
        .execute(
            ClipCommand::ImportPreparedAudioClip {
                track: short,
                start: START + 1_000,
                path: "short.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 120,
                playback_frames: 120,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            }
            .into(),
        )
        .unwrap();
    let before = editor.project().clone();
    let range = TimeRange::new(vec![audio, midi, short], START + 749, START + 47_250).unwrap();
    let toggle = |active| {
        Command::from(ClipCommand::SetTimeRangeActive {
            range: range.clone(),
            active,
        })
    };
    run(&mut editor, toggle(false)).unwrap();
    let after = editor.project().clone();
    for track in [audio, midi] {
        assert_eq!(pieces(&after, track), [(749, 47_250), (47_250, 48_000)]);
        let t = after.track(track).unwrap();
        let states = t
            .clips()
            .iter()
            .map(|c| c.active())
            .chain(t.midi_clips().iter().map(|c| c.active()))
            .collect::<Vec<_>>();
        assert_eq!(states, [false, true]);
    }
    let head = &after.track(audio).unwrap().clips()[0];
    assert_eq!(head.id(), before.track(audio).unwrap().clips()[0].id());
    assert_eq!(head.source_offset(), 749);
    let note = &after.track(midi).unwrap().midi_clips()[0];
    assert_eq!(note.id(), before.track(midi).unwrap().midi_clips()[0].id());
    assert_eq!(
        after
            .tempo_map()
            .beat_to_frame(note.playback_offset())
            .unwrap(),
        749
    );
    assert_eq!(pieces(&after, short), [(1_000, 1_120)]);
    assert_eq!(after.time_range_has_active_clips(&range), Ok(Some(false)));
    assert!(!editor.next_undo_is_clip_split());
    assert!(editor.undo());
    assert_eq!(editor.project().tracks(), before.tracks());
    assert!(editor.redo());
    assert_eq!(editor.project().tracks(), after.tracks());
    run(&mut editor, toggle(true)).unwrap();
    for track in [audio, midi, short] {
        let t = editor.project().track(track).unwrap();
        assert!(t.clips().iter().all(|c| c.active()) && t.midi_clips().iter().all(|c| c.active()));
    }
}

#[test]
fn range_mute_drops_short_middle_and_tail_but_keeps_exact_minimum_on_either_edge() {
    for midi in [false, true] {
        for (start, end, expected) in [
            (750, 47_251, vec![(0, 750, true), (750, 47_251, false)]),
            (
                24_000,
                24_749,
                vec![(0, 24_000, true), (24_749, 48_000, true)],
            ),
            (
                24_000,
                24_750,
                vec![
                    (0, 24_000, true),
                    (24_000, 24_750, false),
                    (24_750, 48_000, true),
                ],
            ),
        ] {
            let (mut editor, track) = fixture(midi, 48_000);
            let range = TimeRange::new(vec![track], START + start, START + end).unwrap();
            run(
                &mut editor,
                ClipCommand::SetTimeRangeActive {
                    range,
                    active: false,
                }
                .into(),
            )
            .unwrap();
            let t = editor.project().track(track).unwrap();
            let active = t
                .clips()
                .iter()
                .map(|c| c.active())
                .chain(t.midi_clips().iter().map(|c| c.active()));
            assert_eq!(
                pieces(editor.project(), track)
                    .into_iter()
                    .zip(active)
                    .map(|((a, b), active)| (a, b, active))
                    .collect::<Vec<_>>(),
                expected,
                "midi {midi}"
            );
        }
    }
}

#[test]
fn range_mute_preserves_an_unsplittable_clip_without_blocking_a_whole_clip_on_another_track() {
    let (mut editor, track) = fixture(false, 1_000);
    let Created::Track(other) = editor
        .execute(
            TrackCommand::AddTrack {
                name: "other".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(
            MidiCommand::PlaceMidiClip {
                track: other,
                start: beat(START + 1_000),
                length: beat(12_000),
            }
            .into(),
        )
        .unwrap();
    let before = editor.project().clone();
    let range = TimeRange::new(vec![track, other], START + 500, START + 24_000).unwrap();
    run(
        &mut editor,
        ClipCommand::SetTimeRangeActive {
            range,
            active: false,
        }
        .into(),
    )
    .unwrap();
    assert_eq!(
        editor.project().track(track).unwrap().clips(),
        before.track(track).unwrap().clips()
    );
    assert!(!editor.project().track(other).unwrap().midi_clips()[0].active());
    assert!(editor.undo());
    assert_eq!(editor.project().tracks(), before.tracks());
}
