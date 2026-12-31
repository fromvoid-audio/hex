use super::*;
use crate::{ClipCommand, Command, Editor, MidiCommand, SessionAudioLoop, TrackCommand};

fn beat(value: u64) -> BeatTime {
    BeatTime::from_quarters(value).unwrap()
}

/// One audio and one MIDI track with a Console clip each. At 120 bpm and
/// 48 kHz a beat is 24,000 frames.
fn fixture() -> (Editor, [TrackId; 2], [ClipId; 2]) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut run = |command: Command| editor.execute(command).unwrap();
    let Created::Track(audio) = run(TrackCommand::AddTrack { name: "a".into() }.into()) else {
        panic!("track")
    };
    let Created::Track(midi) = run(TrackCommand::AddTrack { name: "m".into() }.into()) else {
        panic!("track")
    };
    let Created::Scene(scene) = run(ClipCommand::AddScene { name: "s".into() }.into()) else {
        panic!("scene")
    };
    let Created::Asset(asset) = run(ClipCommand::AddAsset {
        path: "/test/take.wav".into(),
        sample_rate: 48_000,
        frames: 96_000,
    }
    .into()) else {
        panic!("asset")
    };
    let Created::SessionClip(audio_clip) = run(ClipCommand::CreateSessionAudioClip {
        track: audio,
        scene,
        name: "loop".into(),
        asset,
        source_start: 0,
        source_end: 96_000,
    }
    .into()) else {
        panic!("clip")
    };
    run(ClipCommand::SetSessionAudioClipLoop {
        clip: audio_clip,
        loop_range: Some(SessionAudioLoop::new(24_000, 72_000).unwrap()),
    }
    .into());
    let Created::SessionClip(midi_clip) = run(ClipCommand::CreateSessionMidiClip {
        track: midi,
        scene,
        name: "riff".into(),
        source_length: beat(4),
    }
    .into()) else {
        panic!("clip")
    };
    run(MidiCommand::AddMidiNote {
        clip: midi_clip,
        start: BeatTime::ZERO,
        duration: BeatTime::ONE,
        pitch: 60,
        channel: 0,
        velocity: 100,
    }
    .into());
    (editor, [audio, midi], [audio_clip, midi_clip])
}

fn take(
    track: TrackId,
    start: u64,
    end: u64,
    clip: Option<(ClipId, ConsoleElapsed)>,
) -> ConsoleTake {
    ConsoleTake {
        track,
        start: start * 24_000,
        end: end * 24_000,
        clip: clip.map(|(id, elapsed)| ConsoleTakeClip { id, elapsed }),
    }
}

fn place(editor: &mut Editor, takes: Vec<ConsoleTake>) -> Result<Created, Invalid> {
    editor.execute(ClipCommand::PlaceConsolePerformance(takes.into()).into())
}

/// First and last beat of every clip on `track`, as heard.
fn midi_frames(editor: &Editor, track: TrackId) -> Vec<(u64, u64)> {
    let project = editor.project();
    let frame = |raw| {
        let frame = project.tempo_map().beat_to_frame(BeatTime::from_raw(raw));
        frame.unwrap() / 24_000
    };
    let clips = project.track(track).unwrap().midi_clips().iter();
    let mut ranges: Vec<_> = clips
        .map(|clip| {
            let start = clip.start().raw();
            (frame(start), frame(start + clip.length().raw()))
        })
        .collect();
    ranges.sort_unstable();
    ranges
}

#[test]
fn takes_keep_the_loop_phase_of_each_clip() {
    let (mut editor, [audio, midi], [audio_clip, midi_clip]) = fixture();
    // The audio plays its first beat once, then beats 1 to 3 of the file in a loop.
    let elapsed = |beats: u64| ConsoleElapsed::Audio(beats * 24_000);
    let takes = vec![
        take(audio, 0, 6, Some((audio_clip, elapsed(0)))),
        take(audio, 8, 10, Some((audio_clip, elapsed(4)))),
        take(midi, 0, 6, Some((midi_clip, ConsoleElapsed::Midi(beat(0))))),
        take(midi, 6, 7, None),
        take(midi, 7, 9, Some((midi_clip, ConsoleElapsed::Midi(beat(9))))),
    ];
    place(&mut editor, takes).unwrap();
    let project = editor.project();
    let clips = project.track(audio).unwrap().clips();
    let ranges: Vec<_> = clips
        .iter()
        .map(|clip| (clip.start() / 24_000, clip.duration() / 24_000))
        .collect();
    assert_eq!(ranges, [(0, 1), (1, 5), (8, 2)]);
    let phase = |index: usize| {
        let placement = clips[index].edit.as_ref().unwrap().placement.unwrap();
        (placement.mode, placement.cycle_phase)
    };
    assert_eq!(phase(1), (AudioViewMode::Repeat, 0));
    assert_eq!(phase(2), (AudioViewMode::Repeat, 24_000));

    let clips = project.track(midi).unwrap().midi_clips();
    let ranges: Vec<_> = clips
        .iter()
        .map(|clip| (clip.start(), clip.length(), clip.playback_offset()))
        .collect();
    // Beat 9 of a four beat loop is beat 1, one pass in.
    assert_eq!(
        ranges,
        [(beat(0), beat(6), beat(0)), (beat(7), beat(2), beat(5))]
    );
    assert_ne!(
        clips[0].source_identity(),
        project
            .session_midi_clip(midi_clip)
            .unwrap()
            .source_identity(),
        "editing the recording must not change the console clip"
    );
}

#[test]
fn a_clip_that_plays_once_ends_and_the_rest_of_its_range_is_cleared() {
    let (mut editor, [_, midi], [_, midi_clip]) = fixture();
    let once = ClipCommand::SetSessionMidiClipSource {
        clip: midi_clip,
        source_length: beat(4),
        source_start: BeatTime::ZERO,
        loop_start: BeatTime::ZERO,
        loop_end: beat(4),
        looping: false,
    };
    editor.execute(once.into()).unwrap();
    let old = MidiCommand::PlaceMidiClip {
        track: midi,
        start: beat(5),
        length: beat(8),
    };
    editor.execute(old.into()).unwrap();
    let before = editor.project().snapshot();
    let started = Some((midi_clip, ConsoleElapsed::Midi(beat(1))));
    place(&mut editor, vec![take(midi, 0, 8, started)]).unwrap();
    // The old clip keeps what sounded from the end of the take.
    assert_eq!(midi_frames(&editor, midi), [(0, 3), (8, 13)]);
    assert!(editor.undo());
    let mut restored = editor.project().snapshot();
    restored.next_id = before.next_id;
    assert_eq!(restored, before);
}

#[test]
fn a_looping_take_meets_the_clip_it_cuts_without_overlap() {
    let (mut editor, [_, midi], [_, midi_clip]) = fixture();
    let old = MidiCommand::PlaceMidiClip {
        track: midi,
        start: beat(0),
        length: beat(16),
    };
    editor.execute(old.into()).unwrap();
    let started = Some((midi_clip, ConsoleElapsed::Midi(BeatTime::ZERO)));
    place(&mut editor, vec![take(midi, 4, 10, started)]).unwrap();
    let clips = editor.project().track(midi).unwrap().midi_clips();
    let mut ranges: Vec<_> = clips
        .iter()
        .map(|clip| (clip.start(), clip.length()))
        .collect();
    ranges.sort_unstable();
    assert_eq!(
        ranges,
        [(beat(0), beat(4)), (beat(4), beat(6)), (beat(10), beat(6))]
    );
}

#[test]
fn overlapping_or_missing_takes_change_nothing() {
    let (mut editor, [audio, midi], [audio_clip, midi_clip]) = fixture();
    let before = editor.project().clone();
    let played = |clip| Some((clip, ConsoleElapsed::Midi(BeatTime::ZERO)));
    for takes in [
        vec![take(midi, 0, 4, None), take(midi, 3, 5, None)],
        vec![take(audio, 0, 4, played(midi_clip))],
        vec![take(audio, 0, 4, played(audio_clip))],
        vec![take(midi, 4, 4, None)],
    ] {
        assert!(place(&mut editor, takes).is_err());
        assert_eq!(editor.project(), &before);
    }
}

#[test]
fn a_frame_on_the_grid_returns_the_grid_beat() {
    // 48 kHz at 121 bpm puts most grid lines between two frames.
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let tempo = TrackCommand::SetProjectTempo {
        tempo: crate::Tempo::new(121_000_000).unwrap(),
    };
    editor.execute(tempo.into()).unwrap();
    let tempo = editor.project().tempo_map();
    for (numerator, denominator) in [(7, 1), (31, 8), (22, 3), (401, 12)] {
        let line = BeatTime::from_ratio(numerator, denominator).unwrap();
        let frame = tempo.beat_to_frame(line).unwrap();
        assert_eq!(grid_beat_at_frame(tempo, frame), Ok(line));
    }
    let off = grid_beat_at_frame(tempo, 100).unwrap();
    assert_eq!(off, tempo.frame_to_beat(100).unwrap());
}

#[test]
fn recorded_period_survives_scene_copy_and_a_partial_performance() {
    let (mut editor, [track, _], [id, _]) = fixture();
    let scene = editor.project().scenes()[0].id();
    let period = beat(4);
    for command in [
        Command::from(TrackCommand::SetTempoPoint {
            beat: beat(0),
            tempo: crate::Tempo::new(127_000_000).unwrap(),
        }),
        Command::from(TrackCommand::SetTempoPoint {
            beat: beat(64),
            tempo: crate::Tempo::new(137_000_000).unwrap(),
        }),
        Command::from(ClipCommand::SetSessionAudioClipLoop {
            clip: id,
            loop_range: Some(
                SessionAudioLoop::new(0, 96_000)
                    .unwrap()
                    .with_period(period)
                    .unwrap(),
            ),
        }),
    ] {
        editor.execute(command).unwrap();
    }
    let start = beat(8);
    assert_eq!(
        editor
            .project()
            .console_scene_copy_end(scene, start)
            .unwrap(),
        beat(12)
    );
    let Created::Clip(placed) = editor
        .execute(
            ClipCommand::CopyConsoleClipToArrangement {
                source_track: track,
                scene,
                clip: id,
                track,
                start,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("copy")
    };
    let project = editor.project();
    let frame = |i| project.tempo_map().beat_to_frame(beat(i)).unwrap();
    let copy = project.clip(placed).unwrap();
    assert_eq!(
        (copy.start(), copy.duration()),
        (frame(8), frame(12) - frame(8))
    );
    assert_eq!(
        copy.asset(),
        project.session_audio_clip(id).unwrap().asset()
    );
    assert_eq!(
        copy.audio_edit().unwrap().domain.clock,
        AudioDomainClock::Beats(period)
    );
    let before = project.snapshot();
    let range = ConsoleTake {
        track,
        start: frame(17),
        end: frame(4018),
        clip: Some(ConsoleTakeClip {
            id,
            elapsed: ConsoleElapsed::Audio(frame(17) - frame(12)),
        }),
    };
    place(&mut editor, vec![range]).unwrap();
    let after = editor.project().snapshot();
    let reopened = Project::from_snapshot(after.clone()).unwrap();
    let clip = &reopened.track(track).unwrap().clips()[1];
    let view = crate::AudioViewProjection::new(clip, reopened.tempo_map()).unwrap();
    assert_eq!(view.occurrence_count(), 1001);
    let frame = |i| reopened.tempo_map().beat_to_frame(beat(i)).unwrap();
    assert_eq!(view.outer_frame_bounds(), (frame(17), frame(4018)));
    for i in 1..=1000 {
        let pass = view.occurrence(i).unwrap();
        assert_eq!(pass.destination_start, frame(16 + 4 * i), "pass {i}");
        assert_eq!(pass.root_start, 0);
    }
    assert!(editor.undo());
    assert_eq!(editor.project().track(track).unwrap().clips().len(), 1);
    assert_eq!(editor.project().snapshot().session, before.session);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), after);
}

#[test]
fn a_recorded_audio_window_keeps_phase_on_a_later_arrangement_pass() {
    let (mut editor, [track, _], [id, _]) = fixture();
    editor
        .execute(
            ClipCommand::SetSessionAudioClipLoop {
                clip: id,
                loop_range: Some(
                    SessionAudioLoop::new(0, 96_000)
                        .unwrap()
                        .with_period(beat(4))
                        .unwrap(),
                ),
            }
            .into(),
        )
        .unwrap();
    // Recording the jam started at beat 9, after three passes of a 3-beat loop.
    let window = ConsoleTake {
        track,
        start: 0,
        end: 48_000,
        clip: Some(ConsoleTakeClip {
            id,
            elapsed: ConsoleElapsed::Audio(9 * 24_000),
        }),
    };
    place(&mut editor, vec![window]).unwrap();
    let clip = &editor.project().track(track).unwrap().clips()[0];
    assert_eq!(
        clip.audio_edit().unwrap().placement.unwrap().cycle_phase,
        beat(1).raw()
    );
}

#[test]
fn a_wrapped_jam_uses_the_loop_tempo_instead_of_the_tempo_before_it() {
    let (mut editor, [track, _], [id, _]) = fixture();
    for change in [
        Command::from(TrackCommand::SetTempoPoint {
            beat: beat(1),
            tempo: crate::Tempo::new(60_000_000).unwrap(),
        }),
        Command::from(ClipCommand::SetSessionAudioClipLoop {
            clip: id,
            loop_range: Some(
                SessionAudioLoop::new(0, 96_000)
                    .unwrap()
                    .with_period(beat(4))
                    .unwrap(),
            ),
        }),
    ] {
        editor.execute(change).unwrap();
    }
    // A three-beat region starts after a single faster beat. Two completed
    // passes have advanced six beats on the four-beat recording.
    let mut window = ConsoleTake {
        track,
        start: 24_000,
        end: 72_000,
        clip: Some(ConsoleTakeClip {
            id,
            elapsed: ConsoleElapsed::LoopedAudio {
                launch_frame: 24_000,
                frame: 312_000,
                region: (24_000, 168_000),
            },
        }),
    };
    place(&mut editor, vec![window.clone()]).unwrap();
    let clip = &editor.project().track(track).unwrap().clips()[0];
    assert_eq!(
        clip.audio_edit().unwrap().placement.unwrap().cycle_phase,
        beat(2).raw()
    );
    window.clip.as_mut().unwrap().elapsed = ConsoleElapsed::LoopedAudio {
        launch_frame: 0,
        frame: 1,
        region: (0, 0),
    };
    let snapshot = editor.project().snapshot();
    assert!(place(&mut editor, vec![window]).is_err());
    assert_eq!(editor.project().snapshot(), snapshot);
}
