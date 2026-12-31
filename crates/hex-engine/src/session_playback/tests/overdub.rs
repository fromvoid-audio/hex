use super::*;
use crate::{
    live_keyboard_runtime::{ComputerKeyboardInput, ComputerKeyboardRuntime},
    midi_capture::{
        AcceptedMidiNote, MidiCaptureEvent as Event, MidiCaptureSource,
        replay::{OverdubLoop, Replay, Scheduled},
    },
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
fn recorded_native_overdub_replaces_original_instead_of_doubling_it() {
    // One uninterrupted launch with two different gate lengths. A separately
    // authored clip supplies the PCM oracle after the first wrap.
    let before = pattern(1 << 29, 100);
    let after = pattern(1 << 28, 83);
    let mut baseline = player(&before);
    let mut replacement = player(&after);
    let mut first = vec![[0.0; 2]; 6000];
    let mut later = first.clone();
    baseline.render(&mut first).unwrap();
    replacement.render(&mut later).unwrap();
    assert_ne!(first, later);
    assert!(later.iter().flatten().any(|v| *v != 0.0));
    let expected = [first, later.clone(), later].concat();
    for size in [37, 64, 128] {
        let mut playing = player(&before);
        let id = before.tracks()[0].id();
        let input = Arc::new(
            ComputerKeyboardInput::default()
                .with_live_notes()
                .unwrap()
                .with_recording_support()
                .unwrap(),
        );
        let activation = input.begin_live_notes_activation_on_control().unwrap();
        let source = MidiCaptureSource::Hardware {
            activation,
            channel: 0,
        };
        playing.live_input.computer_keyboard = Some(Box::new(
            ComputerKeyboardRuntime::prepare(&before, id, input).unwrap(),
        ));
        let mut replay = Replay::prepare(
            before.tempo_map().clone(),
            None,
            hex_project::ResolvedInputGrid::off(),
        )
        .unwrap()
        .with_overdub(OverdubLoop {
            performance: BeatTime::ZERO,
            source: BeatTime::ZERO,
            loop_start: BeatTime::ZERO,
            loop_end: BeatTime::from_ratio(1, 4).unwrap(),
            passes: 3,
        })
        .unwrap();
        for (frame, event) in [
            (
                0,
                Event::On {
                    pitch: 60,
                    velocity: 83,
                },
            ),
            (1500, Event::Off),
        ] {
            replay
                .record(
                    AcceptedMidiNote {
                        source,
                        occurrence_id: 1,
                        performance_frame: frame,
                        event,
                    },
                    frame,
                    false,
                )
                .unwrap();
        }
        let take = Layer {
            track: id.value(),
            clip: playing.revision.session().midi_clips()[0].id,
            replay,
        };
        let mut actual = vec![[0.0; 2]; expected.len()];
        for out in actual.chunks_mut(size) {
            let mut observe = |_, _, _: &[Frame]| {};
            let mut tap = crate::ProjectOutputTap::new(&[], &mut observe)
                .unwrap()
                .with_recorded_source(&take);
            playing
                .render_with_signal_observers(out, None, Some(&mut tap))
                .unwrap();
        }
        if let Some(i) = actual.iter().zip(&expected).position(|(a, b)| a != b) {
            panic!(
                "size {size}, frame {i}, {:?} expected {:?}",
                actual[i], expected[i]
            );
        }
    }
}

fn pattern(duration: u64, velocity: u8) -> Project {
    let mut snapshot = session_only_project(&project(1.0, 0, duration)).snapshot();
    let SessionCellContentSnapshot::Midi(clip) = &mut snapshot.session.cells[0].content else {
        panic!("fixture")
    };
    clip.source.source_length_raw = 1 << 30;
    clip.source.loop_end_raw = 1 << 30;
    clip.source.looping = true;
    clip.source.notes[0].velocity = velocity;
    Project::from_snapshot(snapshot).unwrap()
}

fn player(project: &Project) -> SessionPlayback {
    let prepared = revision(project, Arc::new(hex_devices::SineTable::new()));
    let clip = prepared.session().midi_clips()[0].id;
    let mut playing = SessionPlayback::new(prepared).unwrap();
    playing
        .apply(SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    playing
}
