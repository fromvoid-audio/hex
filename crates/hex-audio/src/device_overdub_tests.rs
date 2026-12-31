use super::*;

pub(super) struct Set {
    pub control: prepared::Control,
    pub callback: prepared::Callback,
    pub input: Arc<ComputerKeyboardInput>,
    pub target: Target,
    pub editor: Editor,
    pub scene: hex_project::SceneId,
}

impl Set {
    fn replay(&self, loops: bool) -> hex_engine::midi_capture::replay::Replay {
        use hex_engine::midi_capture::{
            MidiCaptureRoute,
            replay::{OverdubLoop, Replay},
        };
        let MidiCaptureRoute::SessionMidi {
            origin,
            clock_anchor,
            ..
        } = self.target.capture.route
        else {
            unreachable!()
        };
        let replay = Replay::prepare(
            self.editor.project().tempo_map().clone(),
            clock_anchor,
            hex_project::ResolvedInputGrid::off(),
        )
        .unwrap();
        if !loops {
            return replay;
        }
        replay
            .with_overdub(OverdubLoop {
                performance: origin.performance_anchor,
                source: BeatTime::ZERO,
                loop_start: BeatTime::ZERO,
                loop_end: BeatTime::from_ratio(1, 4).unwrap(),
                passes: 16,
            })
            .unwrap()
    }
    fn arm(&mut self) {
        let replay = self.replay(true);
        self.control
            .sample_recording
            .prepare_overdub(self.target, self.scene.value(), replay)
            .unwrap();
        self.control.midi_recording.begin(self.target).unwrap();
    }
}

const WIDTH: usize = 6000;
fn advance(callback: &mut prepared::Callback, until: usize, out: &mut Vec<Frame>, size: usize) {
    while out.len() < until {
        let n = size.min(until - out.len());
        let mut block = [[0.; 2]; 128];
        assert!(deliver(callback, &mut block[..n], 2));
        out.extend_from_slice(&block[..n]);
    }
}

#[test]
fn four_passes_sound_before_the_editor_drains_receipts() {
    for (size, wrap) in [(37, false), (64, true), (128, false)] {
        let mut set = prepare_console_pass(wrap, true);
        set.arm();
        let Set {
            mut control,
            mut callback,
            input,
            target,
            ..
        } = set;
        let mut out = vec![[0.0; 2]; 64];
        for pass in 0..4 {
            let at = pass * WIDTH + 64 + 1500 * pass;
            advance(&mut callback, at, &mut out, size);
            input
                .set_key(0, Some((60 + pass as u8, 100, 1 + pass as u64)))
                .unwrap();
            advance(&mut callback, at + 192, &mut out, size);
            input.set_key(0, None).unwrap();
            advance(&mut callback, (pass + 1) * WIDTH, &mut out, size);
        }
        control.midi_recording.finish();
        advance(&mut callback, 5 * WIDTH, &mut out, size);
        let seen = receipts(&mut control);
        assert!(
            matches!(seen.first(),Some(Receipt::Armed{clock,..}) if clock.performance_frame==128),
            "{seen:?}"
        );
        assert!(
            matches!(seen.last(),Some(Receipt::Finished{clock:Some(c),..}) if c.performance_frame==24064),
            "{seen:?}"
        );
        let frames = seen
            .iter()
            .filter_map(|r| match r {
                Receipt::Note { content_frame, .. } => Some(*content_frame),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(frames, [128, 320, 7628, 7820, 15128, 15320, 22628, 22820]);
        // A separate performance plays every expected gate by hand. Compare
        // the entire mix, including the previous gate's release at a new attack.
        let mut manual = prepare_console_pass(wrap, true);
        manual
            .input
            .seal_ordered_keys_on_control(manual.target.capture.keys)
            .unwrap();
        let mut reference = vec![[0.; 2]; 64];
        let mut key = 0;
        for cycle in 0..5 {
            for pass in 0..=cycle.min(3) {
                let at = cycle * WIDTH + 64 + pass * 1500;
                advance(&mut manual.callback, at, &mut reference, size);
                key += 1;
                manual
                    .input
                    .set_key(0, Some((60 + pass as u8, 100, key)))
                    .unwrap();
                advance(&mut manual.callback, at + 192, &mut reference, size);
                manual.input.set_key(0, None).unwrap();
                assert!(reference[at..].iter().flatten().any(|v| *v != 0.0));
            }
        }
        advance(&mut manual.callback, 5 * WIDTH, &mut reference, size);
        if let Some(i) = reference.iter().zip(&out).position(|(a, b)| a != b) {
            panic!(
                "block {size}, frame {i}: {:?} expected {:?}",
                out[i], reference[i]
            );
        }
        control
            .session_command_with_ticket(hex_engine::SessionPlaybackCommand::StopTrack {
                track: target.capture.track,
                quantization: hex_engine::LaunchQuantization::Immediate,
            })
            .unwrap();
        advance(&mut callback, 6 * WIDTH, &mut out, size);
        assert!(out[5 * WIDTH + 1500..].iter().all(|v| *v == [0.; 2]));
    }
}

fn single_gate(set: &mut Set, held: bool) -> Vec<Frame> {
    set.arm();
    set.input.set_key(0, Some((60, 100, 1))).unwrap();
    let mut out = vec![[0.; 2]; 64];
    advance(&mut set.callback, 256, &mut out, 37);
    if !held {
        set.input.set_key(0, None).unwrap();
    }
    out
}

#[test]
fn cancel_or_stop_retires_confirmed_passes_without_a_late_replay() {
    for (stop, finish) in [(false, false), (true, false), (true, true)] {
        let mut set = prepare_console_pass(false, true);
        let mut out = single_gate(&mut set, false);
        advance(&mut set.callback, WIDTH + 320, &mut out, 64);
        assert_eq!(&out[64..256], &out[WIDTH + 64..WIDTH + 256]);
        assert!(out[64..256].iter().flatten().any(|v| *v != 0.0));
        if finish {
            // Console's priority Stop seals the confirmed prefix. A raw
            // transport change interrupts the take instead.
            set.control.stop_with_declick();
        } else if stop {
            set.control
                .command(hex_engine::PlaybackCommand::Stop)
                .unwrap();
        } else {
            set.control.midi_recording.cancel();
        }
        advance(&mut set.callback, WIDTH + 512, &mut out, 64);
        let events = receipts(&mut set.control);
        if stop {
            if finish {
                assert!(
                    matches!(events.last(),Some(Receipt::Finished{clock:Some(c),..}) if c.performance_frame==6384),
                    "{events:?}"
                );
            } else {
                assert!(
                    matches!(
                        events.last(),
                        Some(Receipt::Aborted {
                            reason: AbortReason::TransportChanged,
                            ..
                        })
                    ),
                    "{events:?}"
                );
            }
            set.control
                .command(hex_engine::PlaybackCommand::Play)
                .unwrap();
        } else {
            assert!(
                matches!(
                    events.last(),
                    Some(Receipt::Aborted {
                        reason: AbortReason::Cancelled,
                        ..
                    })
                ),
                "{events:?}"
            );
        }
        advance(&mut set.callback, 4 * WIDTH, &mut out, 64);
        assert!(out[2 * WIDTH..].iter().all(|v| *v == [0.; 2]));
    }
}

#[test]
fn finish_closes_a_held_key_at_the_confirmed_cursor() {
    let capture = |held| {
        let mut set = prepare_console_pass(false, true);
        let mut out = single_gate(&mut set, held);
        if !held {
            advance(&mut set.callback, 320, &mut out, 37);
        }
        set.control.midi_recording.finish();
        advance(&mut set.callback, 384, &mut out, 37);
        set.input.set_key(0, None).unwrap();
        advance(&mut set.callback, 2 * WIDTH, &mut out, 37);
        let events = receipts(&mut set.control);
        let end = if held { 320 } else { 384 };
        assert!(
            matches!(events.last(),Some(Receipt::Finished{clock:Some(c),..}) if c.performance_frame==end),
            "{events:?}"
        );
        assert!(out[WIDTH..].iter().flatten().any(|v| *v != 0.0));
        out.split_off(WIDTH)
    };
    assert_eq!(capture(true), capture(false));
}

#[test]
fn an_unrelated_discard_cannot_cancel_the_take_and_a_new_graph_retires_it() {
    let mut set = prepare_console_pass(false, true);
    let mut out = single_gate(&mut set, false);
    advance(&mut set.callback, 512, &mut out, 64);
    set.control.midi_recording.finish();
    set.control
        .sample_recording
        .cancel_overdub(set.target.capture.take_id + 1);
    advance(&mut set.callback, WIDTH + 1600, &mut out, 64);
    assert_eq!(&out[64..256], &out[WIDTH + 64..WIDTH + 256]);
    assert!(matches!(
        receipts(&mut set.control).last(),
        Some(Receipt::Finished { .. })
    ));
    let prep = Arc::new(
        PreparedRevision::prepare(
            set.editor.project(),
            &BTreeMap::new(),
            Arc::new(SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut graph = Playback::try_from_prepared_with_session(prep).unwrap();
    graph
        .prepare_computer_keyboard(
            set.editor.project(),
            set.target.capture.track,
            Arc::clone(&set.input),
        )
        .unwrap();
    let revision = set
        .control
        .publish_with_admission_and_source_on_control(
            graph,
            prepared::PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: set.target.project_generation,
                editor_revision: set.target.canonical_revision + 1,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    advance(&mut set.callback, 4 * WIDTH, &mut out, 37);
    assert_eq!(
        set.control
            .status
            .recording_source()
            .unwrap()
            .audio_revision,
        revision
    );
    assert!(out[2 * WIDTH..].iter().all(|v| *v == [0.; 2]));
}

#[test]
fn a_missing_tape_or_cancelled_arm_never_claims_the_loop() {
    let mut set = prepare_console_pass(false, true);
    let replay = set.replay(false);
    assert!(
        set.control
            .sample_recording
            .prepare_overdub(set.target, set.scene.value(), replay)
            .is_err()
    );
    set.arm();
    set.control.midi_recording.cancel();
    let mut out = vec![];
    advance(&mut set.callback, 2 * WIDTH, &mut out, 128);
    assert!(matches!(
        receipts(&mut set.control).as_slice(),
        [Receipt::Aborted {
            reason: AbortReason::Cancelled,
            ..
        }]
    ));
    assert!(out.iter().all(|v| *v == [0.; 2]));
}
