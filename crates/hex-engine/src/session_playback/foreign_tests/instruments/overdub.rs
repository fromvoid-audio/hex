use super::*;
use crate::{
    live_keyboard_runtime::{ComputerKeyboardInput, KeyboardActivationClock},
    midi_capture::{
        AcceptedMidiNote, MidiCaptureEvent as Event, MidiCaptureSource,
        replay::{OverdubLoop, Replay, Scheduled},
    },
    session_playback::RecordedTrackSource,
};

struct Layer {
    track: u64,
    clip: hex_project::ClipId,
    replay: Replay,
}
impl RecordedTrackSource for Layer {
    fn track(&self) -> u64 {
        self.track
    }
    fn is_instrument(&self) -> bool {
        true
    }
    fn overdub_target(&self) -> Option<(hex_project::ClipId, crate::SessionMidiOrigin)> {
        Some((self.clip, crate::SessionMidiOrigin::launch(BeatTime::ZERO)))
    }
    fn midi_loop(&self) -> Option<Scheduled<'_>> {
        self.replay.overdub_schedule(65, u64::MAX)
    }
    fn render(&self, _: u64, _: &mut [Frame], _: &dyn crate::MidiTiming) {}
}

#[test]
fn existing_clip_and_recorded_overdubs_share_gates_until_relaunch() {
    for block in [1, 37, 128] {
        exercise(block);
    }
}
fn exercise(block: usize) {
    let (mut editor, identity, clip) = session_held_note_project();
    let track = editor.project().tracks()[0].id();
    let end = BeatTime::from_ratio(1, 32).unwrap();
    editor
        .execute(
            hex_project::ClipCommand::SetSessionMidiClipSource {
                clip,
                source_length: end,
                source_start: BeatTime::ZERO,
                loop_start: BeatTime::ZERO,
                loop_end: end,
                looping: true,
            }
            .into(),
        )
        .unwrap();
    let revision = prepare(&editor, identity, true).unwrap();
    assert_eq!(revision.arrangement().main_latency_frames(), 19);
    let mut playback = SessionPlayback::new(revision).unwrap();
    let input = Arc::new(
        ComputerKeyboardInput::with_output_activation(Arc::new(KeyboardActivationClock::default()))
            .unwrap()
            .with_live_notes()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    playback
        .prepare_foreign_keyboard(track, Arc::clone(&input))
        .unwrap();
    let activation = input.begin_live_notes_activation_on_control().unwrap();
    let tempo = editor.project().tempo_map();
    assert_eq!(tempo.beat_to_frame(end).unwrap(), 750);
    let mut replay = Replay::prepare(tempo.clone(), None, hex_project::ResolvedInputGrid::off())
        .unwrap()
        .with_overdub(OverdubLoop {
            performance: BeatTime::ZERO,
            source: BeatTime::ZERO,
            loop_start: BeatTime::ZERO,
            loop_end: end,
            passes: 3,
        })
        .unwrap();
    for (id, pitch, first, last) in [(1, 64, 128, 306), (2, 68, 700, 732), (3, 64, 750, 800)] {
        for (frame, event) in [
            (
                first,
                Event::On {
                    pitch,
                    velocity: 111,
                },
            ),
            (last, Event::Off),
        ] {
            replay
                .record(
                    AcceptedMidiNote {
                        source: MidiCaptureSource::Hardware {
                            activation,
                            channel: 3,
                        },
                        occurrence_id: id,
                        performance_frame: frame,
                        event,
                    },
                    frame,
                    false,
                )
                .unwrap();
        }
    }
    let take = Layer {
        track: track.value(),
        clip,
        replay,
    };
    let launch = SessionPlaybackCommand::LaunchClip {
        clip,
        quantization: LaunchQuantization::Immediate,
    };
    playback.apply(launch).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut endpoint = MultiEndpoint {
        left: Some(identity.device_id()),
        ..Default::default()
    };
    let mut events = Vec::new();
    let mut at = 0;
    for until in [2250, 2675] {
        if at == 2250 {
            playback.apply(launch).unwrap();
        }
        while at < until {
            let count = block.min(until - at);
            let mut observe = |_, _, _: &[Frame]| {};
            let mut tap = crate::ProjectOutputTap::new(&[], &mut observe)
                .unwrap()
                .with_recorded_source(&take);
            let mut output = [[0.0; 2]; 128];
            playback
                .render_with_foreign_processors(
                    &mut output[..count],
                    None,
                    None,
                    Some(&mut tap),
                    &mut endpoint,
                )
                .unwrap();
            for (_, offset, n) in endpoint.notes.drain(..) {
                if matches!(n.kind, On | Off) {
                    assert!(!n.is_live);
                    events.push((
                        at + offset + usize::from(n.frame),
                        n.kind,
                        n.pitch,
                        n.value,
                        n.note_id.unwrap(),
                    ));
                }
            }
            at += count;
        }
    }
    assert_eq!(
        events
            .iter()
            .map(|&(at, kind, pitch, value, _)| (at, kind, pitch, value))
            .collect::<Vec<_>>(),
        [
            (0, On, 64, 98),
            (375, Off, 64, 0),
            (750, On, 64, 98),
            (878, Off, 64, 0),
            (878, On, 64, 111),
            (1056, Off, 64, 0),
            (1450, On, 68, 111),
            (1482, Off, 68, 0),
            (1500, On, 64, 111),
            (1550, Off, 64, 0),
            (1628, On, 64, 111),
            (1806, Off, 64, 0),
            (2200, On, 68, 111),
            (2232, Off, 68, 0),
            (2250, On, 64, 98),
            (2625, Off, 64, 0)
        ],
        "block {block}"
    );
    for pair in events.chunks_exact(2) {
        assert_eq!(pair[0].4, pair[1].4);
    }
}
