//! Direct output, independent live retriggers and a separately scheduled scene.
//! The reference does not arm a loop or use a recorded prefix.
//!
//! Replay with the routed print, timestamped interface and streamed action
//! controls. Output reset here occurs after a scene cut with both a loop
//! finish and a new scene command outstanding.
//!
//! ```text
//! cargo test --release --locked -p hex-audio --features allocation-probe --lib -- \
//!   console_mixed_set routed_take_records_the_active_arrangement_or_console_owner_without_main_bleed \
//!   output_lead_input_preroll_yields_alignable_recorded_samples \
//!   split_client_reports_schedule_once_before_activation_and_cancel
//! ```
//!
//! Fault qualification exercises each owner in addition to the complete set.
//! Run on a native build with the test endpoints enabled.
//!
//! ```text
//! python3 scripts/cargo-slot.py cargo test --release --locked -p hex-audio \
//!   --features allocation-probe,stream-test-support --lib -- \
//!   prepared::eligible_publication::tests::monitor:: console_mixed_set \
//!   worker_pool::tests::live_ callback_stops_while_a_worker \
//!   callback_recovers_a_late_chain streamed_worker_hold_preserves_hosted_effect \
//!   one_endpoint_missing_its_reply late_native_effect_replies \
//!   worker_failure_after_audible_pcm actual_callback_finishes_before_dispatch \
//!   late_plugin_reply_after_audible_output \
//!   device::tests::late_callbacks_keep_only_complete_recent_misses_since_reset \
//!   device::tests::callback_timing_reports_start_intervals \
//!   midi_receipt_pressure_preserves_delivered_prefix \
//!   monitor_refuses_buffered_pcm_after_stop_or_input_failure \
//!   pre_fault_session_launch_cannot_restart priority_stop_clears_pending
//! ```
use super::*;
use hex_engine::{LaunchQuantization as Grid, SessionPlaybackCommand as Cmd};
use hex_project::{ClipCommand, TrackCommand as Mix};

#[path = "device_console_rapid_tests.rs"]
mod rapid;

const START: u64 = 8;
const SCENE: u64 = 3000;
const CUT: u64 = 6000;
const LENGTH: u64 = CUT - START;
const HOLD: u64 = 64;
const END: u64 = CUT + LENGTH + 256;

#[derive(Default)]
struct Trace {
    main: Vec<Frame>,
    routes: Vec<(u64, u64, Option<u64>)>,
    notes: Vec<(u64, MidiCaptureEvent)>,
    finish: Option<u64>,
}

#[derive(Debug, PartialEq)]
enum Difference {
    Route(usize),
    Event(usize),
    Finish,
    Sample(u64),
}

fn mismatch<T: PartialEq>(actual: &[T], expected: &[T]) -> Option<usize> {
    actual
        .iter()
        .zip(expected)
        .position(|(a, b)| a != b)
        .or_else(|| (actual.len() != expected.len()).then_some(actual.len().min(expected.len())))
}

impl Trace {
    fn play_to(&mut self, callback: &mut prepared::Callback, block: usize, end: u64) {
        let mut frame = START + self.main.len() as u64;
        assert!(frame <= end);
        while frame < end {
            let count = block.min((end - frame) as usize);
            let mut out = [[0.0; 2]; 128];
            assert!(deliver(callback, &mut out[..count], 2));
            self.main.extend_from_slice(&out[..count]);
            frame += count as u64;
        }
    }

    fn difference(&self, expected: &Self) -> Option<Difference> {
        mismatch(&self.routes, &expected.routes)
            .map(Difference::Route)
            .or_else(|| mismatch(&self.notes, &expected.notes).map(Difference::Event))
            .or_else(|| (self.finish != expected.finish).then_some(Difference::Finish))
            .or_else(|| {
                mismatch(&self.main, &expected.main).map(|i| Difference::Sample(START + i as u64))
            })
    }
}

fn performance(block: usize, record: bool, gain: f32) -> Trace {
    performance_with_hold(block, record, gain, HOLD)
}

fn performance_with_hold(block: usize, record: bool, gain: f32, hold: u64) -> Trace {
    run_set(block, record, gain, hold, None)
}

#[derive(Clone, Copy)]
enum Fault {
    Device,
    Render,
}

fn run_set(block: usize, record: bool, gain: f32, hold: u64, fault: Option<Fault>) -> Trace {
    let finish = CUT + 2 * LENGTH + hold + 192;
    let mut scene_backing = None;
    let (mut control, mut callback, input, mut target, _, mut editor) =
        fixture_with_setup(48000, TestLatency::None, gain, |editor, track, media| {
            let Created::Track(group) = editor
                .execute(
                    Mix::GroupTracks {
                        tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
                        name: "keys".into(),
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!("group")
            };
            let Created::ReturnTrack(return_track) = editor
                .execute(
                    Mix::AddReturnTrackWithGain {
                        name: "parallel".into(),
                        gain: 0.25,
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!("return")
            };
            for command in [
                Mix::Gain {
                    track: group,
                    gain: 0.5,
                },
                Mix::SetReturnSend {
                    track,
                    return_track,
                    gain: 0.5,
                },
            ] {
                editor.execute(command.into()).unwrap();
            }
            let Created::Imported {
                asset,
                track: backing,
                ..
            } = editor
                .execute(
                    ClipCommand::ImportAudioTrack {
                        name: "pulse".into(),
                        path: "pulse.wav".into(),
                        sample_rate: 48000,
                        frames: 16384,
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!("backing")
            };
            // The first half is silent. The scene starts in the second half.
            let mut pcm = vec![[0.0; 2]; 16384];
            for sample in pcm[8192..].iter_mut().step_by(107) {
                *sample = [0.0, -0.125];
            }
            media.insert(asset, hex_engine::Audio::new(48000, pcm).unwrap());
            let Created::Scene(scene) = editor
                .execute(
                    ClipCommand::AddScene {
                        name: "change".into(),
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!("scene")
            };
            editor
                .execute(
                    ClipCommand::CreateSessionAudioClip {
                        track: backing,
                        scene,
                        name: "pulse".into(),
                        asset,
                        source_start: 8192,
                        source_end: 16384,
                    }
                    .into(),
                )
                .unwrap();
            scene_backing = Some((scene, backing, media.clone()));
        });
    let (scene, backing, media) = scene_backing.unwrap();
    let track = target.capture.track;
    assert_eq!(control.status.performance_frame.load(Acquire), START);
    control
        .session_command_with_ticket(Cmd::StopTrack {
            track,
            quantization: Grid::Immediate,
        })
        .unwrap();
    let ticket = control
        .session_command_with_ticket(Cmd::LaunchScene {
            scene,
            quantization: Grid::ThirtySecond,
        })
        .unwrap();
    if record {
        target.capture.first_frame = START;
        target.capture.route =
            hex_engine::midi_capture::MidiCaptureRoute::SessionCell { clock_anchor: None };
        reserve_midi_loop(&mut control, target, scene.value());
        control.midi_recording.begin(target).unwrap();
    } else {
        // The shared fixture reserves ordered capture. Release its pending
        // activation so the independent keyboard plays as ordinary input.
        input
            .seal_ordered_keys_on_control(target.capture.keys)
            .unwrap();
    }
    let mut trace = Trace::default();
    input.set_key(0, Some((60, 100, 1))).unwrap();
    trace.play_to(&mut callback, block, START + hold);
    input.set_key(0, None).unwrap();
    let cell = if record {
        Some(
            control
                .sample_recording
                .queue_console(Grid::Sixteenth)
                .unwrap(),
        )
    } else {
        for (at, token) in [(CUT, 2), (CUT + LENGTH, 3)] {
            trace.play_to(&mut callback, block, at);
            input.set_key(0, Some((60, 100, token))).unwrap();
            trace.play_to(&mut callback, block, at + hold);
            input.set_key(0, None).unwrap();
        }
        None
    };
    if let Some(fault) = fault {
        // A scene has just taken ownership. A loop finish and a new scene
        // request are both outstanding when the endpoint fails.
        let through = SCENE + 137;
        trace.play_to(&mut callback, block, through);
        let pending = control
            .action_with_ticket(hex_engine::PlaybackAction::LaunchAndPlay(
                Cmd::LaunchScene {
                    scene,
                    quantization: Grid::Immediate,
                },
            ))
            .unwrap();
        counted(|| {
            match fault {
                Fault::Device => control
                    .status
                    .device_fault
                    .store(true, std::sync::atomic::Ordering::Release),
                Fault::Render => callback.report_render_fault(
                    Some(&hex_engine::Invalid("fixture output reset")),
                    through,
                ),
            }
            callback.begin_block();
        });
        assert!(control.sample_recording.console_boundary().is_none());
        let result = receipts(&mut control);
        let [
            Receipt::Armed { .. },
            Receipt::Note { .. },
            Receipt::Note { .. },
            Receipt::Aborted {
                reason: AbortReason::OutputFailed,
                last_delivered: Some(clock),
                ..
            },
        ] = result.as_slice()
        else {
            panic!("unexpected recording receipts: {result:?}");
        };
        assert_eq!(clock.performance_frame, through);
        assert_eq!(
            control.status.rejected_action(),
            Some((pending, hex_engine::PlaybackActionRejection::OutputFailed))
        );
        assert!(!control.status.playing.load(Acquire));
        assert!(control.midi_recording.begin(target).is_err());
        let mut silent = [[1.; 2]; 64];
        counted(|| {
            callback.begin_block();
            callback.render(&mut silent).unwrap();
        });
        assert!(silent.iter().all(|f| *f == [0.; 2]));
        assert!(receipts(&mut control).is_empty());
        assert!(control.sample_recording.console_boundary().is_none());
        assert!(!control.status.playing.load(Acquire));
        return trace;
    }
    let observed = if record {
        END
    } else {
        END.max(CUT + LENGTH + hold)
    };
    trace.play_to(&mut callback, block, observed);
    // No status, receipt or editor polling during the performance.
    assert_eq!(control.status.performance_frame.load(Acquire), observed);
    assert_eq!(control.status.consumed_command.load(Acquire), ticket);
    assert_eq!(control.status.rejected_action(), None);
    let drain = control.drain_session_route_transitions(|e| {
        let r = e.transition;
        trace.routes.push((
            r.performance_frame,
            r.track.value(),
            r.scene.map(|s| s.value()),
        ));
    });
    assert!(!drain.overflowed);
    assert!(
        trace
            .routes
            .contains(&(SCENE, backing.value(), Some(scene.value()))),
        "{:?}",
        trace.routes
    );
    if record {
        for receipt in receipts(&mut control) {
            assert_eq!(receipt.target().capture.take_id, target.capture.take_id);
            match receipt {
                Receipt::Armed { clock, .. } => assert_eq!(clock.performance_frame, START),
                Receipt::Note { note, .. } => {
                    trace.notes.push((note.performance_frame, note.event))
                }
                Receipt::Finished { clock: Some(c), .. } => {
                    assert_eq!(trace.finish.replace(c.performance_frame), None)
                }
                other => panic!("take {}: {other:?}", target.capture.take_id),
            }
        }
    } else {
        trace.notes = vec![
            (
                START,
                MidiCaptureEvent::On {
                    pitch: 60,
                    velocity: 100,
                },
            ),
            (START + hold, MidiCaptureEvent::Off),
        ];
        trace.finish = Some(CUT);
    }
    if let Some(cell) = cell {
        // Only now does control poll, build the clip, and publish its graph.
        // Another two blocks of the existing track must play before the join.
        let beat = |frames: u64| BeatTime::from_raw(((frames << 32) + 12_000) / 24_000);
        let Created::SessionClip(clip) = editor
            .execute(
                ClipCommand::CreateSessionMidiClip {
                    track,
                    scene,
                    name: "recorded".into(),
                    source_length: beat(LENGTH),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("recorded clip")
        };
        editor
            .execute(
                hex_project::MidiCommand::AddMidiNote {
                    clip,
                    start: BeatTime::ZERO,
                    duration: beat(hold),
                    pitch: 60,
                    channel: 0,
                    velocity: 100,
                }
                .into(),
            )
            .unwrap();
        let prepared =
            PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
                .unwrap();
        let mut graph = Playback::try_from_prepared_with_session(Arc::new(prepared)).unwrap();
        graph
            .prepare_computer_keyboard(editor.project(), track, Arc::clone(&input))
            .unwrap();
        let revision = control
            .publish_with_admission_and_source_on_control(
                graph,
                prepared::PublicationPolicy::InheritRuntime,
                hex_engine::AudioSourceContext {
                    project_generation: target.project_generation,
                    editor_revision: 12,
                },
                |_| Ok::<_, ()>(()),
            )
            .unwrap();
        let join = END + 2 * block as u64;
        trace.play_to(&mut callback, block, join);
        let applied = control.status.recording_source().unwrap();
        assert_eq!(applied.audio_revision, revision);
        let (launch_frame, raw) = control.sample_recording.console_boundary().unwrap();
        assert_eq!((launch_frame, raw), (CUT, beat(CUT).raw()));
        let ticket = control
            .session_command_with_ticket(Cmd::JoinRecordedClip {
                cell,
                revision: 12,
                clip,
                launch_frame,
                launch_beat: BeatTime::from_raw(raw),
            })
            .unwrap();
        trace.play_to(&mut callback, block, finish);
        assert_eq!(control.status.consumed_command.load(Acquire), ticket);
        assert_eq!(control.status.rejected_action(), None);
        let mut joined = Vec::new();
        let drained = control.drain_session_route_transitions(|e| joined.push(e.transition));
        assert!(!drained.overflowed);
        assert_eq!(joined.len(), 1, "{joined:?}");
        assert_eq!(joined[0].performance_frame, join);
        assert_eq!(joined[0].track, track);
        assert_eq!(
            joined[0].target,
            hex_engine::AppliedSessionRouteTarget::SessionMidi {
                clip,
                origin: hex_engine::SessionMidiOrigin::launch(beat(CUT))
            }
        );
    } else {
        let next = CUT + 2 * LENGTH;
        trace.play_to(&mut callback, block, next);
        input.set_key(0, Some((60, 100, 4))).unwrap();
        trace.play_to(&mut callback, block, next + hold);
        input.set_key(0, None).unwrap();
        trace.play_to(&mut callback, block, finish);
    }
    trace
}

#[test]
fn console_mixed_set_joins_during_a_held_gate_without_retrigger_or_double_tail() {
    let expected = performance_with_hold(64, false, 0.25, 768);
    for block in [37, 64, 128] {
        let actual = performance_with_hold(block, true, 0.25, 768);
        assert_eq!(actual.difference(&expected), None, "block {block}");
    }
}

#[test]
fn console_mixed_set_matches_independently_retriggered_attacks_and_scene() {
    for gain in [0.25, 0.0] {
        let expected = performance(64, false, gain);
        let attack = (CUT - START) as usize;
        assert_eq!(
            expected.main[attack..attack + 64]
                .iter()
                .any(|f| f[0] != 0.0),
            gain != 0.0
        );
        if gain == 0.0 {
            assert!(expected.main.iter().all(|f| *f == [0.0; 2]));
        } else {
            assert!(
                expected.main[(SCENE - START) as usize..attack]
                    .iter()
                    .any(|f| f[1] != 0.0)
            );
        }
        for block in [37, 64, 128] {
            let actual = performance(block, true, gain);
            if let Some(diff) = actual.difference(&expected) {
                let index = match diff {
                    Difference::Sample(frame) => Some((frame - START) as usize),
                    _ => None,
                };
                panic!(
                    "block {block} gain {gain} take 1 first difference {diff:?}, samples {:?} vs {:?}, routes {:?} vs {:?}, events {:?} vs {:?}, end {:?}",
                    index.and_then(|i| actual.main.get(i)),
                    index.and_then(|i| expected.main.get(i)),
                    actual.routes,
                    expected.routes,
                    actual.notes,
                    expected.notes,
                    actual.finish
                );
            }
        }
    }
}

#[test]
fn console_mixed_set_detects_a_slip_a_duplicate_attack_a_leak_and_a_missing_release() {
    let expected = performance(64, false, 0.25);
    let mut actual = performance(64, false, 0.25);
    let attack = actual.main[(CUT - START) as usize..]
        .iter()
        .position(|f| f[0] != 0.0)
        .unwrap()
        + (CUT - START) as usize;
    actual.main[attack..].rotate_right(1);
    assert_eq!(
        actual.difference(&expected),
        Some(Difference::Sample(START + attack as u64))
    );
    actual.main.clone_from(&expected.main);
    actual.main[attack][0] *= 2.0;
    assert_eq!(
        actual.difference(&expected),
        Some(Difference::Sample(START + attack as u64))
    );
    actual.main.clone_from(&expected.main);
    actual.notes.pop();
    assert_eq!(actual.difference(&expected), Some(Difference::Event(1)));
    let silent = performance(64, false, 0.0);
    let mut leak = performance(64, false, 0.0);
    leak.main[attack][0] = expected.main[attack][0];
    assert_eq!(
        leak.difference(&silent),
        Some(Difference::Sample(START + attack as u64))
    );
}

#[test]
fn console_mixed_set_output_loss_ends_once_at_the_confirmed_prefix() {
    let reference = performance(64, false, 0.25);
    for block in [37, 64, 128] {
        for fault in [Fault::Render, Fault::Device] {
            let prefix = run_set(block, true, 0.25, HOLD, Some(fault));
            assert_eq!(prefix.main.len(), (SCENE + 137 - START) as usize);
            assert_eq!(
                mismatch(&prefix.main, &reference.main[..prefix.main.len()]),
                None
            );
        }
    }
}

#[test]
fn ready_midi_input_does_not_cut_the_track_or_record_until_the_grid() {
    use crate::sample_recording::console::punch::{Input, Request};
    for quantum in [37, 64, 128] {
        let (mut control, mut callback, input, mut target) = fixture(48_000);
        let track = target.capture.track;
        target.capture.first_frame = START;
        target.capture.route =
            hex_engine::midi_capture::MidiCaptureRoute::SessionCell { clock_anchor: None };
        control
            .sample_recording
            .prepare_console(Request {
                track: track.value(),
                scene: 1,
                generation: target.project_generation,
                epoch: target.transport_epoch,
                grid: Grid::ThirtySecond,
                input: Input::Midi(
                    target.capture.take_id,
                    Box::new(
                        hex_engine::midi_capture::replay::Replay::prepare(
                            hex_project::TempoMap::constant(48_000, hex_project::Tempo::DEFAULT)
                                .unwrap(),
                            None,
                            hex_project::ResolvedInputGrid::off(),
                        )
                        .unwrap(),
                    ),
                ),
            })
            .unwrap();
        control.midi_recording.begin(target).unwrap();
        let mut trace = Trace::default();
        input.set_key(0, Some((60, 100, 1))).unwrap();
        trace.play_to(&mut callback, quantum, 115);
        input.set_key(0, None).unwrap();
        trace.play_to(&mut callback, quantum, 2979);
        assert!(receipts(&mut control).is_empty());
        assert_eq!(control.sample_recording.pending_punch(), Some(3000));
        let mut cuts = Vec::new();
        assert!(
            !control
                .drain_session_route_transitions(|e| cuts.push(e.transition.performance_frame))
                .overflowed
        );
        assert!(cuts.is_empty());
        trace.play_to(&mut callback, quantum, 3100);
        assert!(
            !control
                .drain_session_route_transitions(|e| cuts.push(e.transition.performance_frame))
                .overflowed
        );
        assert_eq!(cuts, [3000]);
        assert_eq!(control.sample_recording.console_punch().unwrap().0, 3000);
        input.set_key(0, Some((67, 120, 2))).unwrap();
        trace.play_to(&mut callback, quantum, 3200);
        input.set_key(0, None).unwrap();
        control
            .sample_recording
            .queue_console(Grid::ThirtySecond)
            .unwrap();
        trace.play_to(&mut callback, quantum, 6070);
        let events = receipts(&mut control);
        assert_eq!(events.len(), 4, "{events:?}");
        assert!(matches!(events[0],Receipt::Armed {clock,..} if clock.performance_frame==3000));
        assert!(matches!(
            events[1],
            Receipt::Note {
                content_frame: 3100,
                ..
            }
        ));
        assert!(matches!(
            events[2],
            Receipt::Note {
                content_frame: 3200,
                ..
            }
        ));
        assert!(
            matches!(events[3],Receipt::Finished{clock:Some(c),..} if c.performance_frame==6000)
        );
    }
}

/// The performer plays 100 frames after the subdivision. The ongoing input
/// sounds immediately, but the first and later repeats use the saved grid.
#[test]
fn first_midi_repeats_play_the_quantized_note_with_a_live_key_still_available() {
    use crate::sample_recording::console::punch::{Input, Request};
    use hex_project::{MusicalGridSegment, ResolvedInputGrid, Tempo, TempoMap};
    let play = |record, quantum| {
        let (mut control, mut callback, input, mut target) = fixture(48_000);
        if record {
            target.capture.first_frame = START;
            target.capture.route =
                hex_engine::midi_capture::MidiCaptureRoute::SessionCell { clock_anchor: None };
            let grid = ResolvedInputGrid::new(vec![
                MusicalGridSegment::new(BeatTime::ZERO, None, BeatTime::from_ratio(1, 8).unwrap())
                    .unwrap(),
            ])
            .unwrap();
            let replay = hex_engine::midi_capture::replay::Replay::prepare(
                TempoMap::constant(48_000, Tempo::DEFAULT).unwrap(),
                None,
                grid,
            )
            .unwrap();
            control
                .sample_recording
                .prepare_console(Request {
                    track: target.capture.track.value(),
                    scene: 1,
                    generation: target.project_generation,
                    epoch: target.transport_epoch,
                    grid: Grid::ThirtySecond,
                    input: Input::Midi(target.capture.take_id, Box::new(replay)),
                })
                .unwrap();
            control.midi_recording.begin(target).unwrap();
        } else {
            input
                .seal_ordered_keys_on_control(target.capture.keys)
                .unwrap();
        }
        let mut trace = Trace::default();
        trace.play_to(&mut callback, quantum, 3100);
        input.set_key(0, Some((60, 100, 1))).unwrap();
        trace.play_to(&mut callback, quantum, 3200);
        input.set_key(0, None).unwrap();
        if record {
            control
                .sample_recording
                .queue_console(Grid::ThirtySecond)
                .unwrap();
        }
        trace.play_to(&mut callback, quantum, 5900);
        // Keep another live gate open across the wrap. It must not be
        // sampled into the next cycle, so play it only after the boundary.
        for (frame, token) in [(6000, 2), (9000, 3)] {
            if !record {
                trace.play_to(&mut callback, quantum, frame);
                input.set_key(0, Some((60, 100, token))).unwrap();
            }
            if frame == 6000 {
                trace.play_to(&mut callback, quantum, 6034);
                input.set_key(1, Some((67, 80, 4))).unwrap();
            }
            if !record {
                trace.play_to(&mut callback, quantum, frame + 100);
                input.set_key(0, None).unwrap();
            }
        }
        trace.play_to(&mut callback, quantum, 9150);
        input.set_key(1, None).unwrap();
        trace.play_to(&mut callback, quantum, 9450);
        if record {
            let got = receipts(&mut control);
            assert_eq!(got.len(), 4, "{got:?}");
            assert!(
                matches!(got[3],Receipt::Finished{clock:Some(c),..} if c.performance_frame==6000)
            );
        }
        trace.main
    };
    let expected = play(false, 64);
    assert!(
        expected[(6000 - START) as usize..(6034 - START) as usize]
            .iter()
            .any(|f| f[0] != 0.0)
    );
    for size in [37, 64, 128] {
        let actual = play(true, size);
        assert_eq!(
            mismatch(&actual, &expected).map(|i| i as u64 + START),
            None,
            "first different output sample, quantum {size}"
        );
    }
}

#[test]
fn unavailable_print_timing_stops_the_writer_before_the_punch() {
    use crate::sample_recording::{End, OutputCaptureId::Track};
    let (control, _, _, mut target, _, editor) =
        fixture_with_setup(48_000, TestLatency::None, 1.0, |editor, _, _| {
            editor
                .execute(Command::from(Mix::AddTrack {
                    name: "print".into(),
                }))
                .unwrap();
        });
    target.capture.route =
        hex_engine::midi_capture::MidiCaptureRoute::SessionCell { clock_anchor: None };
    let source = control.status.recording_source().unwrap();
    let print = editor.project().tracks()[1].id();
    for delay in [None, Some((u32::MAX, u32::MAX))] {
        let (mut recorder, mut callback) = crate::sample_recording::channel(48_000);
        let mut reader = recorder
            .start_bound_input(source, Track(print), &[(Track(target.capture.track), 1.)])
            .unwrap();
        let replay = hex_engine::midi_capture::replay::Replay::prepare(
            editor.project().tempo_map().clone(),
            None,
            hex_project::ResolvedInputGrid::off(),
        )
        .unwrap();
        recorder
            .prepare_scene(
                1,
                Grid::ThirtySecond,
                target.transport_epoch,
                Some((target, replay)),
                &mut reader,
                &[],
            )
            .unwrap();
        assert!(reader.ready());
        callback.begin(64);
        callback.begin_console(
            target.project_generation,
            target.transport_epoch,
            START,
            true,
            |_| Some((3000, 100)),
            |_| true,
        );
        assert!(!callback.align_scene_print(|_| delay));
        assert_eq!(recorder.console_punch(), None);
        assert_eq!(
            reader.drain(|_, _, _| panic!("rejected print wrote a packet")),
            Some(End::SourceChanged)
        );
    }
}

#[test]
fn one_scene_records_the_keys_and_their_print_on_the_same_two_edges() {
    check_paired_print(false);
}

#[test]
fn paired_print_keeps_the_held_tail_through_the_first_and_second_wrap() {
    check_paired_print(true);
}

fn check_paired_print(hold: bool) {
    use crate::sample_recording::{End, OutputCaptureId::Track, Reader};
    for (quantum, cancel, delay) in [
        (64, true, 0),
        (37, false, 0),
        (64, false, 0),
        (128, false, 0),
        (37, false, 7),
        (61, false, 7),
        (63, false, 7),
        (64, false, 7),
        (128, false, 7),
    ] {
        if (hold && (cancel || quantum == 61)) || (!hold && quantum == 63) {
            continue;
        }
        let latency = if delay == 0 {
            TestLatency::None
        } else {
            TestLatency::SevenFrames
        };
        let (mut control, mut callback, input, mut target, actual_delay, editor) =
            fixture_with_setup(48_000, latency, 1.0, |editor, _, _| {
                editor
                    .execute(Command::from(Mix::AddTrack {
                        name: "print".into(),
                    }))
                    .unwrap();
            });
        assert_eq!(delay, actual_delay);
        let keys = target.capture.track;
        let print = editor.project().tracks()[1].id();
        target.capture.first_frame = START;
        target.capture.route =
            hex_engine::midi_capture::MidiCaptureRoute::SessionCell { clock_anchor: None };
        let source = control.status.recording_source().unwrap();
        let recorder = &mut control.sample_recording;
        let mut reader = recorder
            .start_bound_input(source, Track(print), &[(Track(keys), 1.)])
            .unwrap();
        let grid = Grid::ThirtySecond;
        let replay = hex_engine::midi_capture::replay::Replay::prepare(
            hex_project::TempoMap::constant(48000, hex_project::Tempo::DEFAULT).unwrap(),
            None,
            hex_project::ResolvedInputGrid::off(),
        )
        .unwrap();
        let cells = recorder
            .prepare_scene(
                1,
                grid,
                target.transport_epoch,
                Some((target, replay)),
                &mut reader,
                &[],
            )
            .expect("an instrument and its routed print must share the reservation");
        let &[midi, audio] = cells.as_slice() else {
            panic!("expected exactly two scene recordings")
        };
        assert!(reader.ready());
        assert_ne!(midi.serial, audio.serial);
        assert_eq!((midi.track, audio.track), (keys.value(), print.value()));
        assert_eq!(recorder.console_capacity(START).free_loops, 14);
        control.midi_recording.begin(target).unwrap();
        let mut trace = Trace::default();
        trace.play_to(&mut callback, quantum, 2979);
        assert!(receipts(&mut control).is_empty());
        if cancel {
            control.midi_recording.cancel();
            trace.play_to(&mut callback, quantum, 3120);
            assert!(matches!(
                receipts(&mut control).last(),
                Some(Receipt::Aborted { .. })
            ));
            assert_eq!(
                control.sample_recording.console_capacity(3120).free_loops,
                16
            );
            assert!(
                reader
                    .drain(|_, _, _| panic!("rejected scene wrote PCM"))
                    .is_some()
            );
            continue;
        }
        // The extra partition puts the first compensated attack exactly
        // at the head. It must not be captured again by the departing take.
        let attack = match quantum {
            61 => 3000 + delay,
            // A reattack three samples into the final delay interval.
            63 => 3000 + delay + 3,
            _ => 3100,
        };
        trace.play_to(&mut callback, quantum, attack);
        let mut cuts = Vec::new();
        assert!(
            !control
                .drain_session_route_transitions(|e| cuts.push(e.transition.performance_frame))
                .overflowed
        );
        assert_eq!(cuts, [3000, 3000]);
        assert_eq!(control.sample_recording.console_punch().unwrap().0, 3000);
        assert_eq!(reader.console.as_ref().unwrap().punch().unwrap().0, 3000);
        input.set_key(0, Some((67, 120, 2))).unwrap();
        trace.play_to(&mut callback, quantum, 3200);
        if !hold {
            input.set_key(0, None).unwrap();
        }
        assert_eq!(control.sample_recording.queue_console(grid).unwrap(), midi);
        if hold {
            // Hold the original input across the cut, including any
            // interval before the next cycle's first attack.
            trace.play_to(&mut callback, quantum, 6040);
            input.set_key(0, None).unwrap();
        }
        trace.play_to(&mut callback, quantum, 6256 + delay);
        let boundary = control.sample_recording.console_boundary_for(midi).unwrap();
        assert_eq!(boundary.0, 6000);
        assert_eq!(
            control.sample_recording.console_boundary_for(audio),
            Some(boundary)
        );
        let events = receipts(&mut control);
        assert_eq!(events.len(), if hold { 3 } else { 4 }, "{events:?}");
        assert!(matches!(events[0],Receipt::Armed{clock,..} if clock.performance_frame==3000));
        assert!(
            matches!(events[events.len() - 1],Receipt::Finished{clock:Some(c),..} if c.performance_frame==6000)
        );
        let recorded = if quantum == 128 {
            let folder = crate::test_temp::TestTempDir::uncreated("hex-keys-and-print");
            let takes = crate::sample_recording::write_takes(reader, folder.path()).unwrap();
            assert!(takes.write_error.is_none());
            assert_eq!(takes.end, End::Stopped);
            assert_eq!(takes.takes.len(), 1);
            let take = &takes.takes[0];
            assert_eq!(
                take.source,
                crate::sample_recording::Source::Track(print.value())
            );
            assert_eq!(take.frames, 3000);
            let decoded =
                hex_media::decode_wav_file(&take.path, hex_media::Limits::new(32768, 4096))
                    .unwrap();
            decoded.audio().frames().to_vec()
        } else {
            let mut recorded = Vec::new();
            assert_eq!(
                reader.drain(|n, _, packet| recorded
                    .extend_from_slice(Reader::source_frames(packet, n, 0).unwrap())),
                Some(End::Stopped)
            );
            recorded
        };
        assert_eq!(recorded.len(), 3000);
        let pos = |n: u64| (n - START) as usize;
        // The live signal first traverses the instrument delay. Both
        // repeated parts then traverse the same aligned route to Main.
        let shift = 2 * delay;
        let limit = if hold {
            (6000 + shift).min(3000 + attack)
        } else {
            6000 + delay
        };
        let mut expected = trace.main[pos(3000 + shift)..pos(limit)].to_vec();
        if hold {
            assert!(expected[2993..].iter().flatten().any(|v| v.abs() > 0.001));
        }
        expected.resize(3000, [0.; 2]);
        assert_eq!(
            mismatch(&recorded, &expected),
            None,
            "print drifted with {delay} frames of latency in blocks of {quantum}"
        );
        assert!(recorded[100..200].iter().flatten().any(|v| v.abs() > 0.001));
        if hold {
            control.sample_recording.cancel_console_cell(midi);
            trace.play_to(&mut callback, quantum, 12032);
            for end in [9000 + delay, 12000 + delay] {
                assert_eq!(
                    &trace.main[pos(end - 64)..pos(end)],
                    &recorded[2936..],
                    "audible print tail at {end}"
                );
            }
            continue;
        }
        for (frame, expected) in recorded[..256].iter().enumerate() {
            let out = trace.main[pos(6000 + delay) + frame];
            for channel in 0..2 {
                assert!(
                    (out[channel] - 2.0 * expected[channel]).abs() < 1e-5,
                    "quantum {quantum} at {frame} {out:?} vs {expected:?}"
                );
            }
        }
        control.sample_recording.cancel_console_cell(midi);
        trace.play_to(&mut callback, quantum, 9210);
        // A stopped sibling still occupies storage until the final one retires.
        assert_eq!(
            control.sample_recording.console_capacity(9210).free_loops,
            14
        );
        assert!(
            control
                .sample_recording
                .console_boundary_for(midi)
                .is_none()
        );
        assert_eq!(
            control.sample_recording.console_boundary_for(audio),
            Some(boundary)
        );
        assert_eq!(
            &trace.main[pos(9100 + delay)..pos(9200 + delay)],
            &recorded[100..200]
        );
        control.sample_recording.cancel_console_cell(audio);
        trace.play_to(&mut callback, quantum, 9400);
        assert!(trace.main[pos(9250)..].iter().flatten().all(|v| *v == 0.0));
    }
}
