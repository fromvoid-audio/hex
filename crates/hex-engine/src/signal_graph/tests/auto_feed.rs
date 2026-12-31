//! A routed print replaces its monitored source on the same input clock.
use super::*;
use hex_project::{ClipCommand, InputMonitoring, RoutingCommand, RoutingOwner, TrackCommand};

fn set(returning: bool, mode: InputMonitoring, latency: u32) -> Fixture {
    let mut f = fixture(&[&[latency], &[]], 256);
    let [source, destination] = [f.tracks[0], f.tracks[1]];
    let input = if returning {
        let Created::ReturnTrack(bus) = f
            .editor
            .execute(
                TrackCommand::AddReturnTrack {
                    name: "print send".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("return")
        };
        f.editor
            .execute(
                TrackCommand::SetReturnSend {
                    track: source,
                    return_track: bus,
                    gain: 0.5,
                }
                .into(),
            )
            .unwrap();
        RoutingOwner::Return(bus)
    } else {
        RoutingOwner::Track(source)
    };
    f.editor
        .execute(
            RoutingCommand::SetAudioFeed {
                source: input,
                destination,
                gain: 1.,
            }
            .into(),
        )
        .unwrap();
    if mode != InputMonitoring::Auto {
        f.editor
            .execute(
                RoutingCommand::SetTrackInputMonitoring {
                    track: destination,
                    mode,
                }
                .into(),
            )
            .unwrap();
    }
    for value in f.media.values_mut() {
        *value = Audio::new(48000, vec![[0.125; 2]; 256]).unwrap();
    }
    f
}

#[test]
fn launched_print_replaces_only_the_auto_input() {
    for returning in [false, true] {
        for mode in [
            InputMonitoring::Auto,
            InputMonitoring::Off,
            InputMonitoring::In,
        ] {
            let mut f = set(returning, mode, 0);
            let Created::Scene(scene) = f
                .editor
                .execute(ClipCommand::AddScene { name: "row".into() }.into())
                .unwrap()
            else {
                panic!("scene")
            };
            let Created::SessionClip(clip) = f
                .editor
                .execute(
                    ClipCommand::CreateSessionAudioClip {
                        track: f.tracks[1],
                        scene,
                        name: "print".into(),
                        asset: *f.media.keys().next().unwrap(),
                        source_start: 0,
                        source_end: 128,
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!("clip")
            };
            let mut playback = SessionPlayback::new(prepare(&f).unwrap()).unwrap();
            playback.apply(SessionPlaybackCommand::Play).unwrap();
            playback
                .apply(SessionPlaybackCommand::LaunchClip {
                    clip,
                    quantization: crate::LaunchQuantization::Immediate,
                })
                .unwrap();
            let mut block = [[0.; 2]; 64];
            playback.render(&mut block).unwrap();
            // Both feeds have the same direct contribution. The Return
            // also has its own output. In passes only the chosen input.
            let expected = if returning && mode != InputMonitoring::In {
                0.3125
            } else {
                0.25
            };
            for actual in block {
                assert_eq!(actual, [expected; 2], "{returning} {mode:?}");
            }
        }
    }
}

struct Print(TrackId);
impl crate::session_playback::RecordedTrackSource for Print {
    fn track(&self) -> u64 {
        self.0.value()
    }
    fn is_instrument(&self) -> bool {
        false
    }
    fn audio_playback_window(&self) -> Option<std::ops::Range<u64>> {
        Some(7..43)
    }
    fn render(&self, first: u64, dry: &mut [Frame], _: &dyn crate::MidiTiming) {
        for (i, sample) in dry.iter_mut().enumerate() {
            if (7..43).contains(&(first + i as u64)) {
                *sample = [0.25; 2];
            }
        }
    }
}

#[test]
fn pending_print_replaces_the_monitor_only_between_its_launch_and_stop() {
    for returning in [false, true] {
        for delay in [0, 5] {
            let f = set(returning, InputMonitoring::Auto, delay);
            let take = Print(f.tracks[1]);
            let revision = prepare(&f).unwrap();
            for block in [1, 17, 64] {
                let mut playback = SessionPlayback::new(Arc::clone(&revision)).unwrap();
                playback.apply(SessionPlaybackCommand::Play).unwrap();
                playback
                    .apply(SessionPlaybackCommand::StopTrack {
                        track: take.0,
                        quantization: crate::LaunchQuantization::Immediate,
                    })
                    .unwrap();
                let mut observer = |_: crate::ProjectSignal, _: usize, _: &[Frame]| {};
                let mut tap = crate::ProjectOutputTap::new(&[], &mut observer)
                    .unwrap()
                    .with_recorded_source(&take);
                let mut output = [[0.; 2]; 64];
                for slice in output.chunks_mut(block) {
                    playback
                        .render_with_signal_observers(slice, None, Some(&mut tap))
                        .unwrap();
                }
                for (i, frame) in output.iter().enumerate() {
                    let actual = i as u32;
                    let dry = if returning { 0.1875 } else { 0.125 };
                    let feed = if returning { 0.0625 } else { 0.125 };
                    let level = if actual < delay {
                        0.
                    } else if (7..43).contains(&(actual - delay)) {
                        dry + 0.25
                    } else {
                        dry + feed
                    };
                    assert_eq!(
                        *frame, [level; 2],
                        "return {returning}, delay {delay}, block {block}, frame {i}"
                    );
                }
            }
        }
    }
}
