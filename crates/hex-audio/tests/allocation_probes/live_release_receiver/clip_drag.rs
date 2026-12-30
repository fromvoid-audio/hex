use super::*;
use hex_project::{ClipCommand, ClipEdit, MidiCommand, TrackCommand, TrackSelectionIds};
use std::sync::atomic::Ordering::Acquire;

#[test]
fn copying_a_repeating_clip_to_a_duplicate_does_not_block_playback() {
    // At this cursor more than 350 attacks have passed. Only one gate
    // crosses the cut, even though the instrument admits long tails.
    const CUT: u64 = 5_202_207;
    let start = BeatTime::from_quarters(192).unwrap();
    let end = BeatTime::from_quarters(384).unwrap();
    let mut sampler =
        hex_devices::sampler::state::SamplerState::for_first_load(PATTERN_FRAMES).unwrap();
    sampler.voices = 2;
    let pattern = sampler_with_limiter(143_000_000, end, sampler);
    let store = pattern.original(0.125);
    let SamplerPattern {
        mut editor,
        track,
        budget,
        ..
    } = pattern;
    let Created::Clip(clip) = editor
        .execute(Command::from(MidiCommand::PlaceMidiClip {
            track,
            start,
            length: BeatTime::from_quarters(2).unwrap(),
        }))
        .unwrap()
    else {
        panic!("pattern")
    };
    for step in 0..8 {
        editor
            .execute(Command::from(MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::from_ratio(step, 4).unwrap(),
                duration: BeatTime::from_ratio(1, 4).unwrap(),
                pitch: 59,
                channel: 0,
                velocity: 100,
            }))
            .unwrap();
    }
    editor
        .execute(Command::from(MidiCommand::ResizeMidiClipView {
            clip,
            operation: hex_project::MidiViewResizeOperation::RepeatOuterEnd { beat: end },
        }))
        .unwrap();
    let Created::Tracks { first: copy, .. } = editor
        .execute(Command::from(TrackCommand::DuplicateTracks {
            tracks: TrackSelectionIds::new(&[track]).unwrap(),
            without_clips: true,
        }))
        .unwrap()
    else {
        panic!("duplicate")
    };

    let (mut control, mut callback) = prepared::channel(PATTERN_RATE).unwrap();
    control
        .configure_device_resource_publication_on_control(budget)
        .unwrap();
    control.set_audio_diagnostics(AudioDiagnosticsFlags::ALL);
    let input = Arc::new(ComputerKeyboardInput::default());
    let publish = |control: &mut prepared::Control, editor: &Editor| {
        let (revision, resources) = prepare(editor.project(), &store);
        let mut playback =
            Playback::try_from_prepared_with_device_resources(revision, &resources).unwrap();
        playback
            .prepare_computer_keyboard(editor.project(), track, Arc::clone(&input))
            .unwrap();
        control
            .publish_with_policy_and_context_generation(
                playback,
                prepared::PublicationPolicy::InheritRuntime,
                19,
            )
            .unwrap()
    };
    let mut render = |control: &mut prepared::Control, revision, blocks| {
        let mut output = [[0.; 2]; 128];
        for _ in 0..blocks {
            zero(measure(|| {
                callback.begin_block();
                callback.render(&mut output).unwrap();
            }));
            while let Some(event) = control.take_audio_diagnostic() {
                if matches!(
                    event.kind,
                    AudioDiagnosticKind::PublicationWaiting { .. }
                        | AudioDiagnosticKind::PublicationOutput {
                            restart: Some(_),
                            ..
                        }
                ) {
                    panic!("publication {revision}: {:?}", event.kind);
                }
            }
            assert_eq!(control.status.rejected_revision(), None);
            control.reclaim();
        }
        assert_eq!(control.status.applied_revision.load(Acquire), revision);
        output
    };
    let initial = publish(&mut control, &editor);
    control
        .command(PlaybackCommand::PlayFrom(CUT - 42 * 128))
        .unwrap();
    render(&mut control, initial, 32);
    // The drag first lifts the clip, then places it on the empty duplicate.
    editor
        .execute(Command::from(ClipCommand::EditClips {
            clips: vec![clip],
            edit: ClipEdit::Active { active: false },
        }))
        .unwrap();
    let lifted = publish(&mut control, &editor);
    render(&mut control, lifted, 10);
    assert_eq!(control.status.position.load(Acquire), CUT);
    assert!(editor.undo());
    editor
        .execute(Command::from(MidiCommand::MoveMidiClipWithOverwrite {
            clip,
            track: copy,
            start,
        }))
        .unwrap();
    let moved = publish(&mut control, &editor);
    // Give the existing track mute fade two blocks before the handoff.
    let block = render(&mut control, moved, 3);
    assert!(block.iter().any(|frame| frame[1].abs() > 0.001));
    assert!(editor.undo());
    editor
        .execute(Command::from(MidiCommand::CopyMidiClipTo {
            clip,
            track: copy,
            start,
        }))
        .unwrap();
    let copied = publish(&mut control, &editor);
    let block = render(&mut control, copied, 48);
    assert!(block.iter().any(|frame| frame[0] - frame[1] > 0.01));
    assert_eq!(control.status.position.load(Acquire), CUT + 51 * 128);
    control.command(PlaybackCommand::Pause).unwrap();
    render(&mut control, copied, 1);
    assert!(!control.status.playing.load(Acquire));
    // Pause completes its transport fade before freezing the cursor.
    let paused = control.status.position.load(Acquire);
    assert!(editor.undo());
    let restored = publish(&mut control, &editor);
    render(&mut control, restored, 1);
    assert!(editor.redo());
    let recopied = publish(&mut control, &editor);
    render(&mut control, recopied, 1);
    assert_eq!(control.status.position.load(Acquire), paused);
    editor
        .execute(Command::from(TrackCommand::Gain {
            track: copy,
            gain: 0.5,
        }))
        .unwrap();
    let edited = publish(&mut control, &editor);
    render(&mut control, edited, 1);
    assert_eq!(control.status.position.load(Acquire), paused);
    control.command(PlaybackCommand::Play).unwrap();
    let resumed = render(&mut control, edited, 48);
    assert!(control.status.playing.load(Acquire));
    assert!(resumed.iter().any(|frame| frame[0] - frame[1] > 0.01));
    control.command(PlaybackCommand::Stop).unwrap();
    render(&mut control, edited, 1);
    assert!(!control.status.playing.load(Acquire));
}
