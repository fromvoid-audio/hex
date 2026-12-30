use super::*;
use hex_lattice_contract::{NativeDeviceMetadata, ParameterId};
use hex_project::{AutomationInterpolation, AutomationPoint, AutomationValue};

fn fixture() -> (Editor, hex_project::TrackId, hex_project::DeviceId) {
    fixture_at_rate(8000)
}
fn fixture_at_rate(rate: u32) -> (Editor, hex_project::TrackId, hex_project::DeviceId) {
    let mut editor = Editor::new(Project::new(rate).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "frozen vector".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_devices::operator_state::OPERATOR_METADATA
                    .default_state()
                    .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("track")
    };
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(4).unwrap(),
            pitch: 60,
            channel: 0,
            velocity: 120,
        }))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter: ParameterId::from_static(2),
                points: vec![
                    point(BeatTime::ZERO, 0.75),
                    point(BeatTime::from_raw(BeatTime::ONE.raw() / 128), 0.9),
                ],
            },
        ))
        .unwrap();
    (editor, track, device)
}
fn point(beat: BeatTime, value: f32) -> AutomationPoint {
    AutomationPoint {
        beat,
        value: AutomationValue::new(value).unwrap(),
        outgoing: AutomationInterpolation::Step,
    }
}
fn prepared(editor: &Editor) -> Arc<PreparedRevision> {
    Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    )
}
fn playback(editor: &Editor) -> SessionPlayback {
    SessionPlayback::new(prepared(editor)).unwrap()
}
fn render(runtime: &mut SessionPlayback, count: usize, partition: usize) -> Vec<Frame> {
    let mut output = vec![[0.0; 2]; count];
    for block in output.chunks_mut(partition) {
        runtime.render(block).unwrap();
    }
    output
}
#[track_caller]
fn assert_signal_eq(actual: Vec<Frame>, expected: Vec<Frame>) {
    assert!(
        actual.iter().flatten().any(|sample| sample.abs() > 1e-6),
        "PCM comparison must include audible nonzero samples"
    );
    assert_eq!(actual, expected);
}
#[test]
fn detached_vector_freezes_latest_target_across_pause_bypass_removal_and_revision() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            for paused in [false, true] {
                for removed in [false, true] {
                    let (mut editor, track, device) = fixture();
                    let mut old = playback(&editor);
                    let mut reference = playback(&editor);
                    for runtime in [&mut old, &mut reference] {
                        runtime.apply(SessionPlaybackCommand::Play).unwrap();
                        render(runtime, 20, 20);
                        // A planning observation must not freeze the eventual value.
                        runtime.mutable_instruments[0]
                            .as_ref()
                            .unwrap()
                            .preflight_tail_parameters()
                            .unwrap();
                        render(runtime, 33, 7);
                    }
                    let mut oracle_editor = Editor::new(editor.project().clone(), 16).unwrap();
                    oracle_editor
                        .execute(Command::from(
                            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                                device,
                                parameter: ParameterId::from_static(2),
                                points: vec![point(BeatTime::ZERO, 0.9)],
                            },
                        ))
                        .unwrap();
                    let mut oracle = playback(&oracle_editor);
                    oracle.try_inherit_state_from(&mut reference).unwrap();
                    if paused || removed {
                        oracle.apply(SessionPlaybackCommand::Pause).unwrap();
                    }
                    if paused {
                        old.apply(SessionPlaybackCommand::Pause).unwrap();
                    }
                    if removed {
                        editor
                            .execute(Command::from(hex_project::TrackCommand::RemoveTrack(track)))
                            .unwrap();
                    } else {
                        editor
                            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                                device,
                                bypassed: true,
                            }))
                            .unwrap();
                    }
                    let mut actual = playback(&editor);
                    actual.try_inherit_state_from(&mut old).unwrap();
                    assert_eq!(actual.tails.mutable_instruments.iter().flatten().count(), 1);
                    // A refused tail render must restore the borrowed frame before
                    // rollback; the retry below must match uninterrupted audio.
                    let cut = actual.clocks.performance_frame;
                    let tail = actual
                        .tails
                        .mutable_instruments
                        .iter_mut()
                        .flatten()
                        .next()
                        .unwrap();
                    tail.begin_block();
                    let track = tail.track_id;
                    let mut provisional = [[0.0; 2]; 2];
                    let mut onsets = Default::default();
                    let mut events =
                        Vec::with_capacity(crate::mutable_instrument::MAX_MUTABLE_EVENTS_PER_QUERY);
                    for frame in [u64::MAX, cut] {
                        let result = tail.render_source(
                            &mut provisional,
                            crate::session_playback::SessionPlaybackError::DeviceRuntime,
                            |runtime, frames| {
                                runtime
                                    .with_frozen_parameters(|runtime, values| {
                                        runtime.process_frozen_tail_segment(
                                            crate::mutable_instrument::FrozenTailContext {
                                                track: Some(track),
                                                performance: frame,
                                                clock: None,
                                                values,
                                            },
                                            frames,
                                            &mut onsets,
                                            &mut events,
                                        )
                                    })
                                    .map_err(|error| error.render_error())?
                                    .map_err(|error| error.render_error())
                            },
                        );
                        assert_eq!(result.is_err(), frame == u64::MAX);
                    }
                    tail.rollback_block();
                    let mut expected = render(&mut oracle, 113, 113);
                    if !removed {
                        const FADE: usize = 40;
                        for (offset, frame) in expected.iter_mut().enumerate() {
                            let gain = FADE.saturating_sub(offset) as f32 / FADE as f32;
                            *frame = frame.map(|sample| sample * gain);
                        }
                    }
                    let head = render(&mut actual, 11, 3);
                    assert!(head.iter().flatten().any(|sample| sample.abs() > 1e-6));
                    assert_eq!(head, expected[..11], "paused={paused} removed={removed}");
                    // A further canonical revision carries the latest frozen
                    // parameter frame and only the remaining power fade.
                    let mut successor = playback(&editor);
                    successor.try_inherit_state_from(&mut actual).unwrap();
                    assert_eq!(render(&mut successor, 102, 3), expected[11..]);
                    let expected = if removed {
                        render(&mut oracle, 9000, 4097)
                    } else {
                        vec![[0.0; 2]; 9000]
                    };
                    assert_eq!(render(&mut successor, 9000, 31), expected);
                    assert!(expected[8000..].iter().all(|frame| *frame == [0.0; 2]));
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

fn map_vector_output(
    editor: &mut Editor,
    device: hex_project::DeviceId,
    state: hex_lattice_contract::NativeDeviceState,
) {
    map_vector_target(
        editor,
        device,
        state,
        hex_project::DeviceAutomationTarget::HostOutputGain,
        true,
    );
}

fn map_vector_target(
    editor: &mut Editor,
    device: hex_project::DeviceId,
    state: hex_lattice_contract::NativeDeviceState,
    target: hex_project::DeviceAutomationTarget,
    enabled: bool,
) {
    use hex_devices::operator_state::OPERATOR_TYPE_ID;
    use hex_project::{
        DeviceModulation, DeviceModulationRoute, ModulationAmount, ModulationDestination,
        ModulationOutputId, ModulationRange, ModulationRouteId, ModulationSourceId, Modulator,
    };

    let next = editor.project().next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: DeviceModulation::new(
                    vec![Modulator {
                        input_track: None,
                        scale: Default::default(),
                        id: source,
                        color: Default::default(),
                        enabled: true,
                        state,
                    }],
                    vec![DeviceModulationRoute {
                        id: ModulationRouteId::new(next + 1).unwrap(),
                        source,
                        output: ModulationOutputId::MAIN,
                        destination: ModulationDestination::Device {
                            device_type: OPERATOR_TYPE_ID,
                            target,
                            vst3_class: None,
                        },
                        amount: ModulationAmount::new(6.0 / 84.0).unwrap(),
                        range: ModulationRange::default(),
                        enabled,
                    }],
                )
                .unwrap(),
            },
        ))
        .unwrap();
}

#[test]
fn recalled_voice_oscillators_keep_notes_independent_through_automation() {
    use hex_devices::modulation::{lfo, random_hold};
    use hex_project::DeviceAutomationTarget;
    let run = |state| {
        let (mut editor, track, device) = fixture();
        let clip = editor.project().track(track).unwrap().midi_clips()[0].id();
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::from_raw(BeatTime::ONE.raw() / 64),
                duration: BeatTime::ONE,
                pitch: 67,
                velocity: 109,
                channel: 0,
            }))
            .unwrap();
        map_vector_target(
            &mut editor,
            device,
            state,
            DeviceAutomationTarget::Parameter(ParameterId::from_static(2)),
            true,
        );
        let mut original = playback(&editor);
        original.apply(SessionPlaybackCommand::Play).unwrap();
        let pcm = render(&mut original, 320, 31);
        let restored = Project::from_snapshot(editor.project().snapshot()).unwrap();
        let reopened = Editor::new(restored, 8).unwrap();
        let mut other = playback(&reopened);
        other.apply(SessionPlaybackCommand::Play).unwrap();
        assert_signal_eq(render(&mut other, 320, 83), pcm.clone());
        pcm
    };
    for random in [false, true] {
        let state = |per_voice| {
            if random {
                random_hold::Settings {
                    rate: lfo::Rate::Hertz(0.),
                    trigger: random_hold::Trigger::Note,
                    per_voice,
                    ..Default::default()
                }
                .encode()
                .unwrap()
            } else {
                lfo::Settings {
                    rate: lfo::Rate::Hertz(127.),
                    trigger: lfo::Trigger::Note,
                    per_voice,
                    ..Default::default()
                }
                .encode()
                .unwrap()
            }
        };
        let shared = run(state(false));
        let voices = run(state(true));
        assert_ne!(voices[64..], shared[64..]);
    }
}

#[test]
fn recalled_voice_oscillators_reject_shared_controls_even_when_disabled() {
    use hex_devices::modulation::lfo;
    use hex_project::DeviceAutomationTarget;
    for target in [
        DeviceAutomationTarget::HostOutputGain,
        DeviceAutomationTarget::Parameter(hex_devices::operator_state::parameter::FILTER_FREQUENCY),
    ] {
        for enabled in [true, false] {
            let (mut editor, _, device) = fixture();
            let state = lfo::Settings {
                trigger: lfo::Trigger::Note,
                per_voice: true,
                ..Default::default()
            }
            .encode()
            .unwrap();
            map_vector_target(&mut editor, device, state, target, enabled);
            let project = editor.project();
            let planned = crate::device_modulation::EffectModulation::plan_instrument(
                project.device(device).unwrap(),
                project,
                &[],
            );
            assert!(
                planned.is_err(),
                "allowed a shared target {target:?} enabled={enabled}"
            );
        }
    }
}

#[test]
fn vector_song_modulation_uses_the_loop_position_inside_and_between_chunks() {
    use hex_devices::modulation::lfo::{Rate, Settings, Trigger, Waveform};
    let settings = Settings {
        rate: Rate::Hertz(1000.),
        waveform: Waveform::Square,
        trigger: Trigger::Song,
        ..Default::default()
    };
    check_vector_loop_modulation(53, settings.encode().unwrap(), |frame| Some(frame % 8 < 4));
}

#[test]
fn vector_curve_reads_the_returned_beat_after_each_wrap() {
    use hex_devices::modulation::curve::{CURVE_POINTS, Settings};
    let mut points = [-127; CURVE_POINTS];
    points[..2].fill(127);
    let curve = Settings {
        options: Default::default(),
        sixteenths: 1,
        points,
    };
    // Test the plateaus on either side of the ramp. The partition comparison
    // also covers every interpolated sample in the transition.
    check_vector_loop_modulation(53, curve.encode().unwrap(), |frame| match frame {
        0..=10 => Some(true),
        38.. => Some(false),
        _ => None,
    });
}

#[test]
fn vector_steps_follow_swing_and_return_to_the_first_step_at_a_wrap() {
    use hex_devices::modulation::steps;
    let settings = steps::Settings {
        timing: steps::Timing::Arrangement { steps_per_beat: 16 },
        pattern: vec![32767, -32767],
        options: steps::Options {
            swing_percent: 100,
            ..Default::default()
        },
        ..Default::default()
    };
    // 8 kHz, 120 BPM. Straight steps last 250 samples. Full swing changes
    // a pair to 375 and 125, then the loop interrupts the next pair early.
    check_vector_loop_modulation(547, settings.encode().unwrap(), |frame| {
        Some(!(375..500).contains(&frame))
    });
}

fn check_vector_loop_modulation(
    len: usize,
    state: hex_lattice_contract::NativeDeviceState,
    high: impl Fn(usize) -> Option<bool>,
) {
    use hex_lattice_contract::HostGain;
    let (mut editor, _track, device) = fixture();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: len as u64,
            enabled: true,
        }))
        .unwrap();
    let run = |editor: &Editor, chunk| {
        let mut runtime = playback(editor);
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        render(&mut runtime, len * 3, chunk)
    };
    let plain = run(&editor, 19);
    assert!(
        plain[len..]
            .iter()
            .flatten()
            .any(|sample| sample.abs() > 1e-4)
    );
    let boost = HostGain::from_millidb(6000).unwrap().linear();
    let cut = HostGain::from_millidb(-6000).unwrap().linear();
    map_vector_output(&mut editor, device, state);
    let scalar = run(&editor, 1);
    for block in [7, 79] {
        let wet = run(&editor, block);
        assert_eq!(wet, scalar, "block size {block}");
        for (frame, (actual, dry)) in wet.iter().zip(&plain).enumerate() {
            let Some(high) = high(frame % len) else {
                continue;
            };
            let gain = if high { boost } else { cut };
            for (&rendered, reference) in actual.iter().zip(dry) {
                let expected = reference * gain;
                assert!(
                    (rendered - expected).abs() < 1e-6,
                    "{frame} at {block}: {rendered} != {expected}"
                );
            }
        }
    }
}

#[test]
fn vector_output_trim_is_sample_accurate_through_live_handoff_and_detached_release() {
    use hex_devices::modulation::lfo::{Rate, Settings, Waveform};
    use hex_lattice_contract::HostGain;
    let (mut editor, track, device) = fixture();
    let mut plain = Editor::new(editor.project().clone(), 16).unwrap();
    map_vector_output(
        &mut editor,
        device,
        Settings {
            rate: Rate::Hertz(1000.),
            phase: 0.,
            waveform: Waveform::Square,
            ..Default::default()
        }
        .encode()
        .unwrap(),
    );
    const DETACH: usize = 53;
    let run = |editor: &mut Editor| {
        let mut old = playback(editor);
        old.apply(SessionPlaybackCommand::Seek(0)).unwrap();
        old.apply(SessionPlaybackCommand::Play).unwrap();
        let mut attached = render(&mut old, 13, 5);
        let mut successor = playback(editor);
        successor.try_inherit_state_live_from(&mut old).unwrap();
        attached.extend(render(&mut successor, DETACH - 13, 11));
        editor
            .execute(Command::from(hex_project::TrackCommand::RemoveTrack(track)))
            .unwrap();
        let mut detached = playback(editor);
        detached.try_inherit_state_from(&mut successor).unwrap();
        (attached, render(&mut detached, 113, 11))
    };
    let (attached, detached) = run(&mut editor);
    // The trim scales the signal, so the unmodulated run is the oracle.
    let (plain_attached, plain_detached) = run(&mut plain);
    let assert_scaled = |actual: Vec<Frame>, plain: Vec<Frame>, scale: &dyn Fn(usize) -> f32| {
        assert!(plain.iter().flatten().any(|sample| sample.abs() > 1e-4));
        for (age, (actual, plain)) in actual.into_iter().zip(plain).enumerate() {
            for (actual, plain) in actual.into_iter().zip(plain) {
                let expected = plain * scale(age);
                assert!(
                    (actual - expected).abs() < 1e-6,
                    "frame {age}: {actual} != {expected}"
                );
            }
        }
    };
    // At 8 kHz the square is high for four frames and low for the next four.
    // It is low on frame 52, so the release keeps the low value.
    let gain = |millidb| HostGain::from_millidb(millidb).unwrap().linear();
    let (high, low) = (gain(6_000), gain(-6_000));
    assert_scaled(attached, plain_attached, &|age| {
        if age % 8 < 4 { high } else { low }
    });
    assert_scaled(detached, plain_detached, &|_| low);
}

#[test]
fn second_capture_refusal_preserves_both_donor_voices_and_retry() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            let (mut editor, track, _) = fixture();
            editor
                .execute(Command::from(hex_project::TrackCommand::DuplicateTracks {
                    tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
                    without_clips: false,
                }))
                .unwrap();
            let mut old = playback(&editor);
            let mut reference = playback(&editor);
            for runtime in [&mut old, &mut reference] {
                runtime.apply(SessionPlaybackCommand::Play).unwrap();
                render(runtime, 73, 7);
            }
            let tracks: Vec<_> = editor
                .project()
                .tracks()
                .iter()
                .map(|track| track.id())
                .collect();
            for track in tracks {
                editor
                    .execute(Command::from(hex_project::TrackCommand::RemoveTrack(track)))
                    .unwrap();
            }
            let mut candidate = playback(&editor);
            crate::mutable_instrument::frozen_parameters::with_capture_failure(1, || {
                assert!(candidate.try_inherit_state_from(&mut old).is_err());
            });
            assert_eq!(old.mutable_instruments.iter().flatten().count(), 2);
            assert!(
                candidate
                    .tails
                    .mutable_instruments
                    .iter()
                    .all(Option::is_none)
            );
            assert_eq!(render(&mut old, 97, 7), render(&mut reference, 97, 97));
            // Existing publication candidates are single-use after refusal.
            let mut candidate = playback(&editor);
            candidate.try_inherit_state_from(&mut old).unwrap();
            assert_eq!(
                candidate.tails.mutable_instruments.iter().flatten().count(),
                2
            );
            assert!(
                render(&mut candidate, 64, 3)
                    .iter()
                    .flatten()
                    .any(|sample| sample.abs() > 1e-6)
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
#[cfg(not(debug_assertions))]
#[ignore = "release CPU measurement; run with --release --ignored --nocapture"]
fn profile_four_level_playing_and_detached_release_cost() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            for voices in [1, 16] {
                for block in [128, 512] {
                    for repeat in 0..3 {
                        let cases = if repeat % 2 == 0 { [false, true] } else { [true, false] };
                        for curves in cases {
                            let (mut editor, track, device) = fixture_at_rate(48000);
                            let mut state = crate::patch_native_device_parameter_for_class(
                                crate::NativeDeviceClass::Instrument,
                                editor.project().device(device).unwrap().state(),
                                ParameterId::from_static(36),
                                hex_lattice_contract::ParameterValue::Float(2.0),
                            ).unwrap();
                            // Both cases render the same four active operators;
                            // authored curves start from these exact Base values.
                            for (index,id) in (29..=32).enumerate() {
                                let normalized=0.55+index as f32*0.05;
                                state=crate::patch_native_device_parameter_for_class(
                                    crate::NativeDeviceClass::Instrument,&state,
                                    ParameterId::from_static(id),
                                    hex_lattice_contract::ParameterValue::Float(2.0*normalized-1.0),
                                ).unwrap();
                            }
                            editor.execute(Command::from(hex_project::DeviceCommand::ReplaceDeviceState { device, state })).unwrap();
                            let clip = editor.project().track(track).unwrap().midi_clips()[0].id();
                            for index in 1..voices {
                                editor.execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                                    clip, start: BeatTime::ZERO,
                                    duration: BeatTime::from_quarters(4).unwrap(),
                                    pitch: 60 + index as u8, channel: 0, velocity: 120,
                                })).unwrap();
                            }
                            for (index, id) in (29..=32).enumerate() {
                                let points = if curves {
                                    vec![
                                        AutomationPoint {
                                            beat: BeatTime::ZERO,
                                            value: AutomationValue::new(0.55 + index as f32 * 0.05).unwrap(),
                                            outgoing: AutomationInterpolation::Linear,
                                        },
                                        AutomationPoint {
                                            beat: BeatTime::from_quarters(16).unwrap(),
                                            value: AutomationValue::new(0.8 + index as f32 * 0.03).unwrap(),
                                            outgoing: AutomationInterpolation::Linear,
                                        },
                                    ]
                                } else { vec![] };
                                editor.execute(Command::from(hex_project::AutomationCommand::ReplaceDeviceAutomation {
                                    device, parameter: ParameterId::from_static(id), points,
                                })).unwrap();
                            }
                            let mut runtime = playback(&editor);
                            runtime.apply(SessionPlaybackCommand::Play).unwrap();
                            let mut output = vec![[0.0; 2]; block];
                            for _ in 0..8 { runtime.render(&mut output).unwrap(); }
                            for detached in [false, true] {
                                if detached {
                                    editor.execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass { device, bypassed: true })).unwrap();
                                    let mut tail = playback(&editor);
                                    tail.try_inherit_state_from(&mut runtime).unwrap();
                                    runtime = tail;
                                }
                                let start = std::time::Instant::now();
                                for _ in 0..64 {
                                    runtime.render(std::hint::black_box(&mut output)).unwrap();
                                    std::hint::black_box(&output);
                                }
                                let elapsed = start.elapsed();
                                if detached {
                                    let tail = runtime.tails.mutable_instruments.iter().flatten().next().unwrap();
                                    assert!(!tail.runtime.committed_is_quiescent());
                                }
                                eprintln!(
                                    "vector-carriers rate=48000 tracks=1 voices={} block={} repeat={} authored-streams={} phase={} frozen-targets={} release-seconds=2 \
                                     warmup-playing-blocks=8 measured-blocks=64 total-ns={} ns-per-frame={:.3}; \
                                     excludes construction/handoff; no physical deadline claim",
                                    voices, block, repeat, if curves { 4 } else { 0 },
                                    if detached { "detached" } else { "playing" }, if detached {4}else{0},
                                    elapsed.as_nanos(), elapsed.as_nanos() as f64 / (block * 64) as f64,
                                );
                            }
                        }
                    }
                }
            }
        })
        .unwrap().join().unwrap();
}

#[test]
fn four_level_curves_match_base_oracle_with_shared_clip_gain_pause_and_seek() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            let (mut editor, track, device) = fixture();
            let source = editor.project().track(track).unwrap().source_id().unwrap();
            let Created::Track(contributor) = editor
                .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                    name: "contributor".into(),
                }))
                .unwrap()
            else {
                panic!("track")
            };
            editor
                .execute(Command::from(
                    hex_project::LinkedSourceEdit::BindTrackSource {
                        track: contributor,
                        source: Some(source),
                    },
                ))
                .unwrap();
            let Created::Clip(clip) = editor
                .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                    track: contributor,
                    start: BeatTime::ZERO,
                    length: BeatTime::from_quarters(4).unwrap(),
                }))
                .unwrap()
            else {
                panic!("clip")
            };
            editor
                .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                    clip,
                    start: BeatTime::ZERO,
                    duration: BeatTime::from_quarters(4).unwrap(),
                    pitch: 67,
                    channel: 0,
                    velocity: 100,
                }))
                .unwrap();
            for (track, db) in [(track, -6000), (contributor, -12000)] {
                let clip = editor.project().track(track).unwrap().midi_clips()[0].id();
                editor
                    .execute(Command::from(hex_project::MidiCommand::SetMidiClipGain {
                        clip,
                        gain: hex_project::ClipGain::new(db).unwrap(),
                    }))
                    .unwrap();
            }
            for (id, value) in [2, 5, 8, 11].into_iter().zip([0.75, 0.625, 0.375, 0.25]) {
                editor
                    .execute(Command::from(
                        hex_project::AutomationCommand::ReplaceDeviceAutomation {
                            device,
                            parameter: ParameterId::from_static(id),
                            points: vec![point(BeatTime::ZERO, value)],
                        },
                    ))
                    .unwrap();
            }
            let original_base = editor.project().device(device).unwrap().state().clone();
            let mut oracle_editor = Editor::new(editor.project().clone(), 16).unwrap();
            let mut state = oracle_editor
                .project()
                .device(device)
                .unwrap()
                .state()
                .clone();
            for (id, value) in [2, 5, 8, 11].into_iter().zip([6.0, 5.0, 3.0, 2.0]) {
                state = crate::patch_native_device_parameter_for_class(
                    crate::NativeDeviceClass::Instrument,
                    &state,
                    ParameterId::from_static(id),
                    hex_lattice_contract::ParameterValue::Float(value),
                )
                .unwrap();
                oracle_editor
                    .execute(Command::from(
                        hex_project::AutomationCommand::ReplaceDeviceAutomation {
                            device,
                            parameter: ParameterId::from_static(id),
                            points: vec![],
                        },
                    ))
                    .unwrap();
            }
            oracle_editor
                .execute(Command::from(
                    hex_project::DeviceCommand::ReplaceDeviceState {
                        device,
                        state: state.clone(),
                    },
                ))
                .unwrap();
            let mut actual = playback(&editor);
            let mut expected = playback(&oracle_editor);
            assert_eq!(actual.mutable_instruments.iter().flatten().count(), 1);
            assert!(
                actual
                    .revision
                    .session()
                    .instrument_automation(track, device)
                    .is_some()
            );
            assert!(
                actual
                    .revision
                    .session()
                    .instrument_automation(contributor, device)
                    .is_none()
            );
            for runtime in [&mut actual, &mut expected] {
                runtime.apply(SessionPlaybackCommand::Play).unwrap();
                render(runtime, 256, 17);
            }
            assert_signal_eq(
                render(&mut actual, 4097, 31),
                render(&mut expected, 4097, 4097),
            );
            for id in [2, 5, 8, 11] {
                editor
                    .execute(Command::from(
                        hex_project::AutomationCommand::ReplaceDeviceAutomation {
                            device,
                            parameter: ParameterId::from_static(id),
                            points: vec![],
                        },
                    ))
                    .unwrap();
            }
            oracle_editor
                .execute(Command::from(
                    hex_project::DeviceCommand::ReplaceDeviceState {
                        device,
                        state: original_base,
                    },
                ))
                .unwrap();
            let adopt = |editor: &Editor, old: &mut SessionPlayback| {
                let mut next = playback(editor);
                next.try_inherit_state_from(old).unwrap();
                *old = next;
            };
            // Clearing or restoring the lanes moves the held notes to exactly
            // the levels a fresh run with those base levels has settled on.
            let settled = |editor: &Editor, position: usize| {
                let mut fresh = playback(editor);
                fresh.apply(SessionPlaybackCommand::Play).unwrap();
                render(&mut fresh, position, 257);
                fresh
            };
            adopt(&editor, &mut actual);
            render(&mut actual, 256, 17);
            let mut expected = settled(&oracle_editor, 4353 + 256);
            assert_signal_eq(render(&mut actual, 257, 7), render(&mut expected, 257, 257));
            for _ in 0..4 {
                assert!(editor.undo());
            }
            oracle_editor
                .execute(Command::from(
                    hex_project::DeviceCommand::ReplaceDeviceState { device, state },
                ))
                .unwrap();
            adopt(&editor, &mut actual);
            render(&mut actual, 256, 17);
            let mut expected = settled(&oracle_editor, 4353 + 256 + 257 + 256);
            assert_signal_eq(render(&mut actual, 257, 7), render(&mut expected, 257, 257));
            for runtime in [&mut actual, &mut expected] {
                runtime.apply(SessionPlaybackCommand::Pause).unwrap();
            }
            assert_signal_eq(
                render(&mut actual, 2500, 13),
                render(&mut expected, 2500, 2500),
            );
            // Supported interactive starts reset source history and use the current
            // content position; wait only for the deliberate five-ms carrier ramp.
            for runtime in [&mut actual, &mut expected] {
                runtime.play_from(4000).unwrap();
                render(runtime, 256, 256);
            }
            assert_signal_eq(render(&mut actual, 257, 7), render(&mut expected, 257, 257));
            for editor in [&mut editor, &mut oracle_editor] {
                editor
                    .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                        start: 0,
                        end: 8000,
                        enabled: true,
                    }))
                    .unwrap();
            }
            let mut actual = playback(&editor);
            let mut expected = playback(&oracle_editor);
            for runtime in [&mut actual, &mut expected] {
                runtime.apply(SessionPlaybackCommand::Play).unwrap();
                render(runtime, 256, 256);
            }
            assert_signal_eq(
                render(&mut actual, 9000, 31),
                render(&mut expected, 9000, 512),
            );

            let mut session_ids = Vec::new();
            for editor in [&mut editor, &mut oracle_editor] {
                let Created::Scene(scene) = editor
                    .execute(Command::from(hex_project::ClipCommand::AddScene {
                        name: "carrier session".into(),
                    }))
                    .unwrap()
                else {
                    panic!("scene")
                };
                let source = editor.project().track(track).unwrap().midi_clips()[0].id();
                let Created::SessionClip(clip) = editor
                    .execute(Command::from(
                        hex_project::ClipCommand::CopyArrangementMidiToSession { source, scene },
                    ))
                    .unwrap()
                else {
                    panic!("session clip")
                };
                session_ids.push(clip);
            }
            let mut actual = playback(&editor);
            let mut expected = playback(&oracle_editor);
            for (runtime, clip) in [&mut actual, &mut expected].into_iter().zip(session_ids) {
                runtime.apply(SessionPlaybackCommand::Play).unwrap();
                runtime
                    .apply(SessionPlaybackCommand::LaunchClip {
                        clip,
                        quantization: LaunchQuantization::Immediate,
                    })
                    .unwrap();
                render(runtime, 256, 256);
            }
            assert_signal_eq(
                render(&mut actual, 9000, 31),
                render(&mut expected, 9000, 512),
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
