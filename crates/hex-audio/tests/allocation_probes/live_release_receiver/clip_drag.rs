use super::*;
use hex_project::{
    ClipCommand, ClipEdit, ClipId, MidiCommand, TimeRange, TrackCommand, TrackId, TrackSelectionIds,
};
use std::sync::atomic::Ordering::Acquire;

/// A 143 BPM two-beat pattern of sixteenths repeated over `start..end` on a
/// two-voice Sampler, beside a latency-compensated reference track.
fn repeating_pattern(start: BeatTime, end: BeatTime) -> (SamplerPattern, ClipId) {
    let mut sampler =
        hex_devices::sampler::state::SamplerState::for_first_load(PATTERN_FRAMES).unwrap();
    sampler.voices = 2;
    let mut pattern = sampler_with_limiter(143_000_000, end, sampler);
    let Created::Clip(clip) = pattern
        .editor
        .execute(Command::from(MidiCommand::PlaceMidiClip {
            track: pattern.track,
            start,
            length: BeatTime::from_quarters(2).unwrap(),
        }))
        .unwrap()
    else {
        panic!("pattern")
    };
    for step in 0..8 {
        pattern
            .editor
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
    pattern
        .editor
        .execute(Command::from(MidiCommand::ResizeMidiClipView {
            clip,
            operation: hex_project::MidiViewResizeOperation::RepeatOuterEnd { beat: end },
        }))
        .unwrap();
    (pattern, clip)
}

/// Prepared playback fed by complete revisions, rendered in 128-frame blocks.
struct Rig {
    control: prepared::Control,
    callback: prepared::Callback,
    store: ResidentDeviceAssets,
    input: Arc<ComputerKeyboardInput>,
    track: TrackId,
}

impl Rig {
    fn new(pattern: &SamplerPattern) -> Self {
        let (mut control, callback) = prepared::channel(PATTERN_RATE).unwrap();
        control
            .configure_device_resource_publication_on_control(pattern.budget)
            .unwrap();
        control.set_audio_diagnostics(AudioDiagnosticsFlags::ALL);
        Self {
            control,
            callback,
            store: pattern.original(0.125),
            input: Arc::new(ComputerKeyboardInput::default()),
            track: pattern.track,
        }
    }

    fn publish(&mut self, editor: &Editor) -> u64 {
        let (revision, resources) = prepare(editor.project(), &self.store);
        let mut playback =
            Playback::try_from_prepared_with_device_resources(revision, &resources).unwrap();
        playback
            .prepare_computer_keyboard(editor.project(), self.track, Arc::clone(&self.input))
            .unwrap();
        self.control
            .publish_with_policy_and_context_generation(
                playback,
                prepared::PublicationPolicy::InheritRuntime,
                19,
            )
            .unwrap()
    }

    /// Renders `blocks` and requires `revision` to apply without waiting,
    /// restarting or allocating. Returns the last block.
    fn render(&mut self, revision: u64, blocks: usize) -> [[f32; 2]; 128] {
        let mut output = [[0.; 2]; 128];
        for _ in 0..blocks {
            zero(measure(|| {
                self.callback.begin_block();
                self.callback.render(&mut output).unwrap();
            }));
            while let Some(event) = self.control.take_audio_diagnostic() {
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
            assert_eq!(self.control.status.rejected_revision(), None);
            self.control.reclaim();
        }
        assert_eq!(self.applied(), revision);
        output
    }

    fn applied(&self) -> u64 {
        self.control.status.applied_revision.load(Acquire)
    }

    fn position(&self) -> u64 {
        self.control.status.position.load(Acquire)
    }

    fn playing(&self) -> bool {
        self.control.status.playing.load(Acquire)
    }
}

#[test]
fn copying_a_repeating_clip_to_a_duplicate_does_not_block_playback() {
    // At this cursor more than 350 attacks have passed. Only one gate
    // crosses the cut, even though the instrument admits long tails.
    const CUT: u64 = 5_202_207;
    let start = BeatTime::from_quarters(192).unwrap();
    let end = BeatTime::from_quarters(384).unwrap();
    let (mut pattern, clip) = repeating_pattern(start, end);
    let mut rig = Rig::new(&pattern);
    let track = pattern.track;
    let editor = &mut pattern.editor;
    let Created::Tracks { first: copy, .. } = editor
        .execute(Command::from(TrackCommand::DuplicateTracks {
            tracks: TrackSelectionIds::new(&[track]).unwrap(),
            without_clips: true,
        }))
        .unwrap()
    else {
        panic!("duplicate")
    };

    let initial = rig.publish(editor);
    rig.control
        .command(PlaybackCommand::PlayFrom(CUT - 42 * 128))
        .unwrap();
    rig.render(initial, 32);
    // The drag first lifts the clip, then places it on the empty duplicate.
    editor
        .execute(Command::from(ClipCommand::EditClips {
            clips: vec![clip],
            edit: ClipEdit::Active { active: false },
        }))
        .unwrap();
    let lifted = rig.publish(editor);
    rig.render(lifted, 10);
    assert_eq!(rig.position(), CUT);
    assert!(editor.undo());
    editor
        .execute(Command::from(MidiCommand::MoveMidiClipWithOverwrite {
            clip,
            track: copy,
            start,
        }))
        .unwrap();
    let moved = rig.publish(editor);
    // Give the existing track mute fade two blocks before the handoff.
    let block = rig.render(moved, 3);
    assert!(block.iter().any(|frame| frame[1].abs() > 0.001));
    assert!(editor.undo());
    editor
        .execute(Command::from(MidiCommand::CopyMidiClipTo {
            clip,
            track: copy,
            start,
        }))
        .unwrap();
    let copied = rig.publish(editor);
    let block = rig.render(copied, 48);
    assert!(block.iter().any(|frame| frame[0] - frame[1] > 0.01));
    assert_eq!(rig.position(), CUT + 51 * 128);
    rig.control.command(PlaybackCommand::Pause).unwrap();
    rig.render(copied, 1);
    assert!(!rig.playing());
    // Pause completes its transport fade before freezing the cursor.
    let paused = rig.position();
    assert!(editor.undo());
    let restored = rig.publish(editor);
    rig.render(restored, 1);
    assert!(editor.redo());
    let recopied = rig.publish(editor);
    rig.render(recopied, 1);
    assert_eq!(rig.position(), paused);
    editor
        .execute(Command::from(TrackCommand::Gain {
            track: copy,
            gain: 0.5,
        }))
        .unwrap();
    let edited = rig.publish(editor);
    rig.render(edited, 1);
    assert_eq!(rig.position(), paused);
    rig.control.command(PlaybackCommand::Play).unwrap();
    let resumed = rig.render(edited, 48);
    assert!(rig.playing());
    assert!(resumed.iter().any(|frame| frame[0] - frame[1] > 0.01));
    rig.control.command(PlaybackCommand::Stop).unwrap();
    rig.render(edited, 1);
    assert!(!rig.playing());
}

#[test]
fn deleting_a_range_late_in_a_repeating_clip_does_not_block_playback() {
    // The cursor is inside the deleted range, after more than 500 finished hits.
    const CUT: u64 = 5_968_183;
    let beat = |quarters| BeatTime::from_quarters(quarters).unwrap();
    for paused in [true, false] {
        let (mut pattern, _) = repeating_pattern(beat(192), beat(384));
        let mut rig = Rig::new(&pattern);
        let track = pattern.track;
        let editor = &mut pattern.editor;
        let initial = rig.publish(editor);
        rig.control
            .command(PlaybackCommand::PlayFrom(CUT - 32 * 128))
            .unwrap();
        rig.render(initial, 32);
        assert_eq!(rig.position(), CUT);
        if paused {
            rig.control.command(PlaybackCommand::Pause).unwrap();
            rig.render(initial, 1);
            assert!(!rig.playing());
        }
        let cursor = rig.position();

        let frame = |quarters: u64| quarters * 60 * u64::from(PATTERN_RATE) / 143;
        editor
            .execute(Command::from(ClipCommand::DeleteTimeRange {
                range: TimeRange::new(vec![track], frame(320), frame(332)).unwrap(),
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(track).unwrap().midi_clips().len(),
            2,
            "the pattern must continue after the gap"
        );
        let deleted = rig.publish(editor);
        rig.render(deleted, 3);

        // The following edit and transport command must not find playback busy.
        editor
            .execute(Command::from(TrackCommand::Gain { track, gain: 0.5 }))
            .unwrap();
        let edited = rig.publish(editor);
        rig.render(edited, 3);
        assert_eq!(rig.playing(), !paused);
        let advanced = if paused { 0 } else { 6 * 128 };
        assert_eq!(rig.position(), cursor + advanced);
        rig.control
            .command(PlaybackCommand::PlayFrom(frame(332)))
            .unwrap();
        let resumed = rig.render(edited, 48);
        assert!(resumed.iter().any(|frame| frame[0] - frame[1] > 0.01));
        rig.control.command(PlaybackCommand::Stop).unwrap();
        rig.render(edited, 1);
        assert!(!rig.playing());
    }
}
