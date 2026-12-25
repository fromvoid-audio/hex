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
