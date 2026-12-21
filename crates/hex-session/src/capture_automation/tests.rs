use super::*;
use super::{
    envelopes::{eval_envelope, eval_gain_envelope},
    samples::{merge_passes, thin_samples},
};
use hex_engine::NativeDeviceClass;
use hex_lattice_contract::ParameterValue;
use hex_lattice_contract::{DeviceTypeId, ParameterId};
use hex_project::{
    AutomationInterpolation, AutomationPoint, AutomationValue, GainInterpolation, GainPoint,
    MAX_DEVICE_AUTOMATION_POINTS_PER_LANE, MAX_GAIN_POINTS_PER_TRACK,
    MAX_MIXER_AUTOMATION_POINTS_PER_LANE,
};
use hex_project::{Created, Editor};

fn make_project_with_utility_and_return() -> (Editor, TrackId, DeviceId, hex_project::ReturnId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 64).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "lead".into(),
        }))
        .unwrap()
    else {
        panic!("expected track");
    };
    let Created::ReturnTrack(ret) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "reverb".into(),
        }))
        .unwrap()
    else {
        panic!("expected return track");
    };
    let utility = hex_engine::default_native_device_state_for_class(
        NativeDeviceClass::Effect,
        DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: utility,
        }))
        .unwrap()
    else {
        panic!("expected utility device");
    };
    (editor, track, device, ret)
}

fn playing_clock(frame: u64) -> CaptureTransportClock {
    CaptureTransportClock {
        playing: true,
        arrangement_frame: frame,
        sample_rate: 48_000,
    }
}

fn stopped_clock(frame: u64) -> CaptureTransportClock {
    CaptureTransportClock {
        playing: false,
        arrangement_frame: frame,
        sample_rate: 48_000,
    }
}

#[test]
fn held_automation_retains_ramp_steps_and_never_aliases_switches() {
    use hex_engine::foreign_automation::{ParameterCapability, Program, QuantumProfile};
    let project = Project::new(48_000).unwrap();
    let map = project.tempo_map();
    let beat = |f| map.frame_to_beat(f).unwrap();
    let samples = [(beat(1), 0.0), (beat(3), 0.5), (beat(5), 1.0)];
    let span = build_device_touch_span(map, &samples).unwrap();
    assert_eq!(span.steps.len(), 3);
    assert_eq!(span.steps[1].beat, samples[1].0);
    assert_eq!(span.steps[1].value, AutomationValue::new(0.5).unwrap());
    assert_eq!(span.end, beat(6));
    let single = build_device_touch_span(map, &[(beat(8), 0.7)]).unwrap();
    assert_eq!(single.end, beat(9));
    let class = [1; 16];
    let lane = hex_project::DeviceAutomation {
        read_selection: AutomationReadSelection::Authored,
        target: DeviceAutomationTarget::Vst3 { parameter: 0 },
        vst3_class: Some(class),
        points: vec![],
        touch: vec![span, single],
    };
    let capability = ParameterCapability {
        id: 0,
        steps: 0,
        normalized_base_bits: 0.5_f64.to_bits(),
    };
    let profile = QuantumProfile::for_arrangement_instrument(64, None);
    assert!(
        Program::prepare(&[lane], class, &[capability], map, profile)
            .unwrap()
            .is_some()
    );
    let same = BeatTime::from_raw(beat(1).raw() + 1);
    assert!(build_device_touch_span(map, &[(beat(1), 0.0), (same, 1.0)]).is_err());
    let held = build_device_touch_span(map, &[(beat(1), 0.0), (beat(5), 0.0)]).unwrap();
    assert_eq!(held.steps.len(), 1);
    assert_eq!(held.end, beat(6));
    let dense: Vec<_> = (0..=MAX_DEVICE_AUTOMATION_POINTS_PER_LANE)
        .map(|i| (beat(i as u64 * 256), (i % 2) as f32))
        .collect();
    assert_eq!(
        build_device_touch_span(map, &dense).unwrap().steps.len(),
        dense.len()
    );
    let pulses = [
        (samples[0].0, 0.0),
        (samples[1].0, 0.00001),
        (samples[2].0, 0.0),
    ];
    assert_eq!(thin_samples(&pulses, true, 3).unwrap(), pulses);
    assert!(thin_samples(&pulses, true, 2).is_err());
}

#[test]
fn late_events_cannot_evict_movements_received_during_capture() {
    let (editor, track, _, _) = make_project_with_utility_and_return();
    let mut buf = CaptureAutomationBuffer::new();
    let event = |timestamp_ns| CaptureAutomationEvent {
        generation: 1,
        target: CaptureAutomationTarget::TrackGain { track },
        timestamp_ns,
        transport: playing_clock(0),
        value: 0.5,
        discrete: false,
    };
    buf.push(event(10));
    buf.push(event(20));
    buf.mark_consumed_through(10);
    for _ in 0..MAX_CAPTURE_AUTOMATION_EVENTS {
        buf.push(event(10));
    }
    let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
    assert_eq!(phrase.lanes[0].events, vec![event(20)]);
    buf.mark_consumed_through(20);
    assert!(buf.events.is_empty());
    buf.clear();
    buf.push(event(10));
    assert!(buf.has_capturable_automation(1, editor.project()));
}

#[test]
fn mixed_capture_rejects_blocked_gain_and_invalid_timing_without_losing_the_phrase() {
    let (mut editor, track, _, _) = make_project_with_utility_and_return();
    let mut buf = CaptureAutomationBuffer::new();
    for target in [
        CaptureAutomationTarget::TrackGain { track },
        CaptureAutomationTarget::TrackMixer {
            track,
            target: MixerLaneTarget::Balance,
        },
    ] {
        buf.push(CaptureAutomationEvent {
            generation: 1,
            target,
            timestamp_ns: 100,
            transport: playing_clock(0),
            value: 0.25,
            discrete: false,
        });
    }
    let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
    let mut invalid = phrase.clone();
    invalid.lanes[1].events[0].transport.arrangement_frame = u64::MAX;
    assert_eq!(
        build_capture_automation(editor.project(), &invalid, 0).err(),
        Some(CAPTURE_TIME_ERROR)
    );
    invalid.playing = false;
    assert_eq!(
        build_capture_automation(editor.project(), &invalid, u64::MAX).err(),
        Some(CAPTURE_TIME_ERROR)
    );
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SpliceGainTouch {
                track,
                expected_epoch: 0,
                span: hex_project::GainTouchSpan {
                    source_start: BeatTime::ZERO,
                    start: BeatTime::ZERO,
                    end: BeatTime::ONE,
                    context: hex_project::GainTouchContext {
                        recording_epoch: 1,
                        project_generation: 0,
                        canonical_revision: 1,
                        audio_revision: 1,
                        transport_epoch: 1,
                        gesture_epoch: 1,
                        gesture_serial: 1,
                        sample_rate: 48_000,
                        loop_pass: 0,
                    },
                    steps: vec![hex_project::GainTouchStep {
                        beat: BeatTime::ZERO,
                        gain: 0.75,
                        origin_beat: BeatTime::ZERO,
                        source_sequence: 1,
                    }],
                },
            },
        ))
        .unwrap();
    assert!(build_capture_automation(editor.project(), &phrase, 0).is_err());
    assert!(editor.undo());
    assert_eq!(
        build_capture_automation(editor.project(), &phrase, 0)
            .unwrap()
            .lane_count,
        2
    );
}

#[test]
fn repeated_backwards_jumps_keep_every_uncovered_tick() {
    let sample = |n: usize| (BeatTime::from_raw(n as u64), n as f32);
    let count = MAX_CAPTURE_AUTOMATION_EVENTS;
    let input: Vec<_> = (0..count).rev().map(sample).collect();
    let allocation = input.as_ptr();
    let merged = merge_passes(input);
    assert_eq!(allocation, merged.as_ptr());
    assert_eq!(merged, (0..count).map(sample).collect::<Vec<_>>());
    let replacement = (sample(1).0, 0.75);
    assert_eq!(
        merge_passes((0..5).map(sample).chain([replacement, sample(3)]).collect()),
        vec![sample(0), replacement, sample(3), sample(4)]
    );
}

#[test]
fn playing_multi_lane_capture_writes_track_mixer_and_device_automation_and_consumes() {
    let (mut editor, track, device, ret) = make_project_with_utility_and_return();
    let param = ParameterId::new(1).unwrap();
    let (norm_lo, discrete) = normalize_device_parameter_value(
        editor.project(),
        device,
        DeviceAutomationTarget::Parameter(param),
        ParameterValue::Float(0.5),
    )
    .unwrap();
    assert!(!discrete);
    let (norm_hi, _) = normalize_device_parameter_value(
        editor.project(),
        device,
        DeviceAutomationTarget::Parameter(param),
        ParameterValue::Float(1.5),
    )
    .unwrap();

    let mut buf = CaptureAutomationBuffer::new();
    assert!(!buf.has_capturable_automation(1, editor.project()));

    // At 120 BPM, 48 kHz: 1 beat = 24,000 frames.
    let targets_and_values = [
        (
            CaptureAutomationTarget::TrackGain { track },
            [(0, 1.0_f32), (24_000, 0.5), (48_000, 1.25)],
            false,
        ),
        (
            CaptureAutomationTarget::TrackMixer {
                track,
                target: MixerLaneTarget::Balance,
            },
            [(0, -0.5), (24_000, 0.0), (48_000, 0.75)],
            false,
        ),
        (
            CaptureAutomationTarget::TrackMixer {
                track,
                target: MixerLaneTarget::Send(ret),
            },
            [(0, 0.0), (24_000, 0.4), (48_000, 0.8)],
            false,
        ),
        (
            CaptureAutomationTarget::TrackMixer {
                track,
                target: MixerLaneTarget::Mute,
            },
            [(0, 0.0), (24_000, 1.0), (48_000, 0.0)],
            true,
        ),
        (
            CaptureAutomationTarget::Device {
                device,
                target: DeviceAutomationTarget::Parameter(param),
            },
            [(0, norm_lo), (24_000, norm_hi), (48_000, norm_lo)],
            false,
        ),
    ];

    let mut ts = 1_000_000_000_u64;
    for (target, pts, disc) in targets_and_values {
        for (frame, value) in pts {
            buf.push(CaptureAutomationEvent {
                generation: 1,
                target,
                timestamp_ns: ts,
                transport: playing_clock(frame),
                value,
                discrete: disc,
            });
            ts += 50_000_000;
        }
    }

    assert!(buf.has_capturable_automation(1, editor.project()));
    let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
    assert!(phrase.playing);
    assert_eq!(phrase.lanes.len(), 5);

    let plan = build_capture_automation(editor.project(), &phrase, 0).unwrap();
    assert_eq!(plan.lane_count, 5);
    assert_eq!(plan.point_count, 13);
    assert_eq!(plan.start_beat, BeatTime::ZERO);
    assert_eq!(plan.end_beat, BeatTime::from_quarters(2).unwrap());

    for cmd in plan.commands {
        editor.execute(cmd).unwrap();
    }

    let t = editor.project().track(track).unwrap();
    assert_eq!(t.gain_envelope().len(), 3);
    assert_eq!(t.balance_lane().points().len(), 2);
    assert!(
        t.balance_lane()
            .value_at(BeatTime::from_quarters(1).unwrap())
            .unwrap()
            .abs()
            < 0.005
    );
    assert_eq!(t.send_lane(ret).unwrap().points().len(), 2); // linear 0 -> 0.4 -> 0.8 thins middle point
    assert_eq!(t.mute_lane().points().len(), 3);
    assert_eq!(
        t.mute_lane().points()[0].outgoing,
        AutomationInterpolation::Step
    );
    let d = editor.project().device(device).unwrap();
    let lane = d
        .automation_target(DeviceAutomationTarget::Parameter(param))
        .unwrap();
    assert_eq!(lane.points.len(), 3);
    assert!(lane.is_reading());

    buf.mark_consumed_through(phrase.latest_event_ns);
    assert!(!buf.has_capturable_automation(1, editor.project()));
}

#[test]
fn stopped_phrase_isolates_after_idle_gap_and_maps_to_cursor_beat() {
    let (mut editor, track, _, _) = make_project_with_utility_and_return();
    let mut buf = CaptureAutomationBuffer::new();
    let target = CaptureAutomationTarget::TrackMixer {
        track,
        target: MixerLaneTarget::Balance,
    };

    // Old phrase at t = 1s..1.5s.
    buf.push(CaptureAutomationEvent {
        generation: 1,
        target,
        timestamp_ns: 1_000_000_000,
        transport: stopped_clock(0),
        value: -1.0,
        discrete: false,
    });
    buf.push(CaptureAutomationEvent {
        generation: 1,
        target,
        timestamp_ns: 1_500_000_000,
        transport: stopped_clock(0),
        value: -0.5,
        discrete: false,
    });

    // New phrase after 5s gap (> 4s threshold): 0.5s apart at 120 BPM = 1 beat apart.
    buf.push(CaptureAutomationEvent {
        generation: 1,
        target,
        timestamp_ns: 7_000_000_000,
        transport: stopped_clock(48_000),
        value: 0.0,
        discrete: false,
    });
    buf.push(CaptureAutomationEvent {
        generation: 1,
        target,
        timestamp_ns: 7_500_000_000,
        transport: stopped_clock(48_000),
        value: 1.0,
        discrete: false,
    });

    let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
    assert!(!phrase.playing);
    assert_eq!(phrase.lanes.len(), 1);
    assert_eq!(phrase.lanes[0].events.len(), 2);

    // Cursor at frame 48,000 = beat 2 at 120 BPM.
    let plan = build_capture_automation(editor.project(), &phrase, 48_000).unwrap();
    assert_eq!(plan.start_beat, BeatTime::from_quarters(2).unwrap());
    assert_eq!(plan.end_beat, BeatTime::from_quarters(3).unwrap());
    for cmd in plan.commands {
        editor.execute(cmd).unwrap();
    }
    let pts = editor
        .project()
        .track(track)
        .unwrap()
        .balance_lane()
        .points();
    assert_eq!(pts.len(), 2);
    assert_eq!(pts[0].beat, BeatTime::from_quarters(2).unwrap());
    assert_eq!(pts[0].value, 0.0);
    assert_eq!(pts[1].beat, BeatTime::from_quarters(3).unwrap());
    assert_eq!(pts[1].value, 1.0);
}

#[test]
fn loop_wrap_overwrites_earlier_pass_while_preserving_non_overlapping_beats() {
    let (mut editor, track, _, _) = make_project_with_utility_and_return();
    let mut buf = CaptureAutomationBuffer::new();
    let target = CaptureAutomationTarget::TrackGain { track };

    // Pass 1 across beats 0..4 (frames 0, 24_000, 48_000, 72_000).
    for (i, (frame, value)) in [
        (0_u64, 0.2_f32),
        (24_000, 0.4),
        (48_000, 0.6),
        (72_000, 0.8),
    ]
    .into_iter()
    .enumerate()
    {
        buf.push(CaptureAutomationEvent {
            generation: 1,
            target,
            timestamp_ns: (i as u64 + 1) * 100_000_000,
            transport: playing_clock(frame),
            value,
            discrete: false,
        });
    }
    // Pass 2 wraps back to beat 0..1 (frames 0, 24_000) with new values 1.5, 1.0.
    buf.push(CaptureAutomationEvent {
        generation: 1,
        target,
        timestamp_ns: 600_000_000,
        transport: playing_clock(0),
        value: 1.5,
        discrete: false,
    });
    buf.push(CaptureAutomationEvent {
        generation: 1,
        target,
        timestamp_ns: 700_000_000,
        transport: playing_clock(24_000),
        value: 1.0,
        discrete: false,
    });

    let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
    let plan = build_capture_automation(editor.project(), &phrase, 0).unwrap();
    for cmd in plan.commands {
        editor.execute(cmd).unwrap();
    }
    let env = editor.project().track(track).unwrap().gain_envelope();
    assert_eq!(env[0].beat, BeatTime::ZERO);
    assert_eq!(env[0].gain, 1.5);
    assert_eq!(env[1].beat, BeatTime::from_quarters(1).unwrap());
    assert_eq!(env[1].gain, 1.0);
    // Beat 2 and 3 from pass 1 preserved!
    assert!(
        env.iter()
            .any(|p| p.beat == BeatTime::from_quarters(3).unwrap() && (p.gain - 0.8).abs() < 1e-5)
    );
}

#[test]
fn splice_preserves_existing_automation_outside_captured_range_and_reenables_base_lane() {
    let (mut editor, _, device, _) = make_project_with_utility_and_return();
    let param = ParameterId::new(1).unwrap();
    let target_kind = DeviceAutomationTarget::Parameter(param);
    let q = |n| BeatTime::from_quarters(n).unwrap();

    // Pre-existing flat lane 0.2 across beats 0..8, currently overridden to Base.
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target: target_kind,
                points: vec![
                    AutomationPoint {
                        beat: q(0),
                        value: AutomationValue::new(0.2).unwrap(),
                        outgoing: AutomationInterpolation::Linear,
                    },
                    AutomationPoint {
                        beat: q(8),
                        value: AutomationValue::new(0.2).unwrap(),
                        outgoing: AutomationInterpolation::Linear,
                    },
                ],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SetDeviceAutomationReadSelection {
                device,
                target: target_kind,
                selection: AutomationReadSelection::Base,
            },
        ))
        .unwrap();
    assert!(
        !editor
            .project()
            .device(device)
            .unwrap()
            .automation_target(target_kind)
            .unwrap()
            .is_reading()
    );

    // Jam across beats 2..4 (frames 48_000..96_000) with peak 0.9.
    let mut buf = CaptureAutomationBuffer::new();
    for (idx, (frame, val)) in [(48_000_u64, 0.8_f32), (72_000, 0.9), (96_000, 0.7)]
        .into_iter()
        .enumerate()
    {
        buf.push(CaptureAutomationEvent {
            generation: 1,
            target: CaptureAutomationTarget::Device {
                device,
                target: target_kind,
            },
            timestamp_ns: (idx as u64 + 1) * 100_000_000,
            transport: playing_clock(frame),
            value: val,
            discrete: false,
        });
    }

    let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
    let plan = build_capture_automation(editor.project(), &phrase, 0).unwrap();
    assert_eq!(plan.commands.len(), 2); // ReplaceDeviceAutomationTarget + SetDeviceAutomationReadSelection
    for cmd in plan.commands {
        editor.execute(cmd).unwrap();
    }
    let lane = editor
        .project()
        .device(device)
        .unwrap()
        .automation_target(target_kind)
        .unwrap();
    let frames: Vec<_> = lane
        .points
        .iter()
        .map(|p| editor.project().tempo_map().beat_to_frame(p.beat).unwrap())
        .collect();
    assert_eq!(frames, [0, 47_999, 48_000, 72_000, 96_000, 96_001, 192_000]);
    assert!(lane.is_reading(), "captured lane must resume Authored read");
    assert!((lane.value_at(q(1)).unwrap().get() - 0.2).abs() < 1e-4);
    assert!((lane.value_at(q(3)).unwrap().get() - 0.9).abs() < 1e-4);
    assert!((lane.value_at(q(6)).unwrap().get() - 0.2).abs() < 1e-4);
}

#[test]
fn splicing_preserves_exterior_steps_and_refuses_one_slot_for_two_endpoints() {
    let project = Project::new(48_000).unwrap();
    let tempo = project.tempo_map();
    let b = |n| tempo.frame_to_beat(n).unwrap();
    let p = |n, gain| GainPoint {
        beat: b(n),
        gain,
        incoming_gain: None,
        outgoing: GainInterpolation::Step,
    };
    let samples = [(b(20), 0.5), (b(40), 0.75)];
    let existing = [p(0, 0.25), p(80, 1.25)];
    let out = build_spliced_gain_envelope(tempo, &existing, &samples, false).unwrap();
    for tick in [0, 19, 41, 60, 80, 90] {
        assert_eq!(
            eval_gain_envelope(&out, b(tick)),
            eval_gain_envelope(&existing, b(tick))
        );
    }
    let many: Vec<_> = (0..MAX_GAIN_POINTS_PER_TRACK - 2)
        .map(|i| p(100 + i as u64, 0.25))
        .collect();
    assert!(build_spliced_gain_envelope(tempo, &many, &samples, false).is_err());
    let mut collision = p(40, 0.25);
    collision.beat = BeatTime::from_raw(collision.beat.raw() + 1);
    assert!(build_spliced_gain_envelope(tempo, &[collision], &samples, false).is_err());
    let mut left = p(20, 0.25);
    left.incoming_gain = Some(1.5);
    let mut first = p(0, 0.25);
    first.outgoing = GainInterpolation::Linear;
    let lane = [first, left];
    let mut delayed = samples;
    delayed[0].0 = BeatTime::from_raw(left.beat.raw() + 1);
    assert_eq!(tempo.beat_to_frame(delayed[0].0).unwrap(), 20);
    assert!(build_spliced_gain_envelope(tempo, &lane, &delayed, false).is_err());
    let exact = build_spliced_gain_envelope(tempo, &lane, &samples, false).unwrap();
    assert_eq!(exact[1].incoming_gain, Some(1.5));
    delayed[0].0 = b(21);
    let adjacent = build_spliced_gain_envelope(tempo, &lane, &delayed, false).unwrap();
    assert_eq!(adjacent[1], left);
    let next = p(41, 0.25);
    let adjacent = build_spliced_gain_envelope(tempo, &[next], &samples, false).unwrap();
    assert_eq!(adjacent.last(), Some(&next));
    assert_eq!(adjacent.iter().filter(|p| p.beat == next.beat).count(), 1);
    let mixer = [MixerAutomationPoint {
        beat: b(80),
        value: 0.25,
        outgoing: AutomationInterpolation::Step,
    }];
    let out = build_spliced_envelope(tempo, &mixer, &samples, false).unwrap();
    let frames: Vec<_> = out
        .iter()
        .map(|p| tempo.beat_to_frame(p.beat).unwrap())
        .collect();
    assert_eq!(frames, [19, 20, 40, 41, 80]);
    let mut collision = mixer[0];
    collision.beat = BeatTime::from_raw(b(20).raw() - 1);
    assert!(build_spliced_envelope(tempo, &[collision], &samples, false).is_err());
    assert_eq!(eval_envelope(&out, b(19)), Some(0.25));
    assert_eq!(eval_envelope(&out, b(41)), Some(0.25));
}

#[test]
fn alternating_capture_preserves_extrema_across_the_phrase() {
    let samples: Vec<_> = (0..MAX_CAPTURE_AUTOMATION_EVENTS)
        .map(|i| (BeatTime::from_raw(i as u64 * 10000), (i % 2) as f32))
        .collect();
    let reduced = thin_samples(&samples, false, 1024).unwrap();
    assert_eq!(reduced.first(), samples.first());
    assert_eq!(reduced.last(), samples.last());
    assert!(reduced.len() <= 1024);
    assert!(reduced.windows(2).all(|p| p[0].0 < p[1].0));
    assert!(reduced.windows(2).filter(|p| p[0].1 != p[1].1).count() >= 490);
}

#[test]
fn dense_capture_thins_within_lane_budget_and_ignores_invalid_values() {
    let (mut editor, track, _, _) = make_project_with_utility_and_return();
    let mut buf = CaptureAutomationBuffer::new();
    let target = CaptureAutomationTarget::TrackGain { track };

    // Invalid values rejected silently.
    buf.push(CaptureAutomationEvent {
        generation: 1,
        target,
        timestamp_ns: 1,
        transport: playing_clock(0),
        value: f32::NAN,
        discrete: false,
    });
    buf.push(CaptureAutomationEvent {
        generation: 1,
        target,
        timestamp_ns: 2,
        transport: playing_clock(0),
        value: 3.0,
        discrete: false,
    });
    assert!(!buf.has_capturable_automation(1, editor.project()));

    // Push 2,500 densely oscillating points (> MAX_GAIN_POINTS_PER_TRACK = 1,024).
    for i in 0..2_500_u64 {
        let phase = (i as f32) * 0.25;
        let value = 1.0 + 0.5 * phase.sin();
        buf.push(CaptureAutomationEvent {
            generation: 1,
            target,
            timestamp_ns: 1_000_000 + i * 1_000_000,
            transport: playing_clock(i * 120),
            value,
            discrete: false,
        });
    }
    let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
    let plan = build_capture_automation(editor.project(), &phrase, 0).unwrap();
    for cmd in plan.commands {
        editor.execute(cmd).unwrap();
    }
    let env = editor.project().track(track).unwrap().gain_envelope();
    assert!(env.len() <= MAX_GAIN_POINTS_PER_TRACK);
    assert!(env.len() >= 10);
}

#[test]
fn captured_gain_preserves_both_endpoints_in_prepared_audio_frames() {
    let (mut editor, track, _, _) = make_project_with_utility_and_return();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                track,
                points: vec![GainPoint {
                    beat: BeatTime::from_quarters(8).unwrap(),
                    gain: 0.25,
                    incoming_gain: Some(0.125),
                    outgoing: GainInterpolation::Step,
                }],
            },
        ))
        .unwrap();
    let mut buf = CaptureAutomationBuffer::new();
    for (frame, value) in [(48_000, 0.5), (96_000, 1.5)] {
        buf.push(CaptureAutomationEvent {
            generation: 1,
            target: CaptureAutomationTarget::TrackGain { track },
            timestamp_ns: frame * 10_000,
            transport: playing_clock(frame),
            value,
            discrete: false,
        });
    }
    let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
    let plan = build_capture_automation(editor.project(), &phrase, 0).unwrap();
    for cmd in plan.commands {
        editor.execute(cmd).unwrap();
    }
    let preview = hex_engine::GainAutomationPreview::prepare(editor.project()).unwrap();
    let values =
        [47_999, 48_000, 72_000, 96_000, 96_001].map(|f| preview.value_at(track, f).unwrap());
    assert_eq!(values, [0.25, 0.5, 1.0, 1.5, 0.25]);
}

#[test]
fn stopped_capture_keeps_elapsed_time_across_a_tempo_change() {
    let (mut editor, track, _, _) = make_project_with_utility_and_return();
    let q = |n| BeatTime::from_quarters(n).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: q(4),
            tempo: hex_project::Tempo::new(60_000_000).unwrap(),
        }))
        .unwrap();
    let mut buf = CaptureAutomationBuffer::new();
    for (timestamp_ns, value) in [(0, 0.5), (1_000_000_000, 1.5), (2_000_000_000, 1.0)] {
        buf.push(CaptureAutomationEvent {
            generation: 1,
            target: CaptureAutomationTarget::TrackGain { track },
            timestamp_ns,
            transport: stopped_clock(0),
            value,
            discrete: false,
        });
    }
    let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
    let plan = build_capture_automation(editor.project(), &phrase, 48_000).unwrap();
    assert_eq!((plan.start_beat, plan.end_beat), (q(2), q(5)));
    for cmd in plan.commands {
        editor.execute(cmd).unwrap();
    }
    let preview = hex_engine::GainAutomationPreview::prepare(editor.project()).unwrap();
    assert_eq!(
        [48_000, 96_000, 144_000].map(|f| preview.value_at(track, f).unwrap()),
        [0.5, 1.5, 1.0]
    );
}

#[test]
fn removed_targets_are_checked_once_and_restored_targets_are_reconsidered() {
    let mut checked = Vec::new();
    let found = crate::capture_history::first_eligible([3, 2, 3, 2, 1, 4].into_iter(), |target| {
        checked.push(target);
        target == 1
    });
    assert_eq!(found, Some(1));
    assert_eq!(checked, [3, 2, 1]);

    let (mut editor, _, device, _) = make_project_with_utility_and_return();
    let mut buf = CaptureAutomationBuffer::new();
    for timestamp_ns in 0..16 {
        buf.push(CaptureAutomationEvent {
            generation: 1,
            timestamp_ns,
            transport: stopped_clock(0),
            value: 0.5,
            discrete: false,
            target: CaptureAutomationTarget::Device {
                device,
                target: DeviceAutomationTarget::HostOutputGain,
            },
        });
    }
    assert!(editor.undo());
    assert!(!buf.has_capturable_automation(1, editor.project()));
    assert!(editor.redo());
    assert!(buf.has_capturable_automation(1, editor.project()));
    assert!(!buf.has_capturable_automation(2, editor.project()));
}

#[test]
fn capture_ending_at_a_curved_breakpoint_preserves_the_exact_tail() {
    let project = Project::new(48_000).unwrap();
    let tempo = project.tempo_map();
    let beat = |frame| tempo.frame_to_beat(frame).unwrap();
    for tension in [-1000, 1000] {
        let outgoing = AutomationInterpolation::Curve(
            hex_project::CurveTension::from_millis(tension).unwrap(),
        );
        let lane = [
            MixerAutomationPoint {
                beat: beat(48_000),
                value: 0.0,
                outgoing,
            },
            MixerAutomationPoint {
                beat: beat(144_000),
                value: 1.0,
                outgoing: AutomationInterpolation::Step,
            },
        ];
        let samples = [(beat(24_000), 0.5), (beat(48_000), 0.0)];
        let captured = build_spliced_envelope(tempo, &lane, &samples, false).unwrap();
        assert_eq!(&captured[captured.len() - 2..], &lane);
        for f in [48_001, 48_002, 72_000, 96_000, 143_999] {
            assert_eq!(
                eval_envelope(&captured, beat(f)),
                eval_envelope(&lane, beat(f))
            );
        }
        for end in [48_000, 72_000] {
            let mismatch = [samples[0], (beat(end), 0.25)];
            let punched = build_spliced_envelope(tempo, &lane, &mismatch, false).unwrap();
            for frame in [end + 1, 96000, 143999] {
                assert!(
                    (eval_envelope(&punched, beat(frame)).unwrap()
                        - eval_envelope(&lane, beat(frame)).unwrap())
                    .abs()
                        < 0.003
                );
            }
        }
    }
}

#[test]
fn matching_boundaries_leave_space_for_the_peak_on_full_lanes() {
    let project = Project::new(48_000).unwrap();
    let tempo = project.tempo_map();
    let beat = |q: usize| BeatTime::from_quarters(q as u64).unwrap();
    let motion = [(beat(10), 0.25), (beat(11), 1.0), (beat(12), 0.25)];
    let mut gain: Vec<_> = (0..MAX_GAIN_POINTS_PER_TRACK)
        .map(|i| GainPoint {
            beat: beat(i),
            gain: 0.25,
            incoming_gain: None,
            outgoing: GainInterpolation::Linear,
        })
        .collect();
    let captured = build_spliced_gain_envelope(tempo, &gain, &motion, false).unwrap();
    gain[11].gain = 1.0;
    assert_eq!(captured, gain);
    let mut mixer: Vec<_> = (0..MAX_MIXER_AUTOMATION_POINTS_PER_LANE)
        .map(|i| MixerAutomationPoint {
            beat: beat(i),
            value: 0.25,
            outgoing: AutomationInterpolation::Linear,
        })
        .collect();
    let captured = build_spliced_envelope(tempo, &mixer, &motion, false).unwrap();
    mixer[11].value = 1.0;
    assert_eq!(captured, mixer);
}

#[test]
fn two_available_gain_points_accept_a_ramp_but_never_flatten_a_peak() {
    let project = Project::new(48_000).unwrap();
    let tempo = project.tempo_map();
    let beat = |q: usize| BeatTime::from_quarters(q as u64).unwrap();
    let lane: Vec<_> = (0..MAX_GAIN_POINTS_PER_TRACK)
        .map(|i| GainPoint {
            beat: beat(i * 2),
            gain: 0.25,
            incoming_gain: None,
            outgoing: GainInterpolation::Linear,
        })
        .collect();
    let peak = [(beat(10), 0.25), (beat(11), 1.0), (beat(12), 0.25)];
    assert!(
        build_spliced_gain_envelope(tempo, &lane, &peak, false)
            .unwrap_err()
            .contains("motion")
    );
    let ramp = [(beat(10), 0.75), (beat(11), 0.5), (beat(12), 0.25)];
    let out = build_spliced_gain_envelope(tempo, &lane, &ramp, false).unwrap();
    assert_eq!(out.len(), lane.len());
    assert_eq!(eval_gain_envelope(&out, beat(11)), Some(0.5));
}

#[test]
fn a_single_move_on_a_dense_authored_lane_exceeds_the_inline_budget() {
    let (mut editor, track, ..) = make_project_with_utility_and_return();
    let mut buf = CaptureAutomationBuffer::new();
    buf.push(CaptureAutomationEvent {
        target: CaptureAutomationTarget::TrackGain { track },
        generation: 1,
        timestamp_ns: 1,
        transport: playing_clock(48_000),
        value: 0.5,
        discrete: false,
    });
    let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
    assert!(!phrase.exceeds_inline_budget(editor.project(), 512));
    let points = (0..512)
        .map(|i| GainPoint {
            beat: BeatTime::from_quarters(i).unwrap(),
            gain: 0.25,
            incoming_gain: None,
            outgoing: GainInterpolation::Linear,
        })
        .collect();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceTrackGainEnvelope { track, points },
        ))
        .unwrap();
    assert!(phrase.exceeds_inline_budget(editor.project(), 512));
    assert!(!phrase.exceeds_inline_budget(editor.project(), 513));
    assert!(build_capture_automation(editor.project(), &phrase, 0).is_ok());
}

#[test]
fn delayed_automation_preserves_playback_order_and_consumption() {
    let (editor, track, _, _) = make_project_with_utility_and_return();
    let mut buf = CaptureAutomationBuffer::new();
    let event = |timestamp_ns, value| CaptureAutomationEvent {
        generation: 1,
        target: CaptureAutomationTarget::TrackGain { track },
        timestamp_ns,
        value,
        transport: playing_clock(timestamp_ns),
        discrete: false,
    };
    for (t, v) in [(10, 0.1), (30, 0.3), (20, 0.2), (20, 0.25)] {
        buf.push(event(t, v));
    }
    let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
    assert_eq!((phrase.earliest_event_ns, phrase.latest_event_ns), (10, 30));
    assert_eq!(
        phrase.lanes[0]
            .events
            .iter()
            .map(|e| e.value)
            .collect::<Vec<_>>(),
        [0.1, 0.2, 0.25, 0.3]
    );
    buf.mark_consumed_through(phrase.latest_event_ns);
    assert!(!buf.has_capturable_automation(1, editor.project()));
    for i in 0..MAX_CAPTURE_AUTOMATION_EVENTS {
        buf.push(event(i as u64 + 100, 0.1));
    }
    buf.push(event(99, 0.9));
    assert_eq!(buf.events.front().unwrap().event.timestamp_ns, 100);
    assert_eq!(buf.events.len(), MAX_CAPTURE_AUTOMATION_EVENTS);
}

#[test]
fn mixed_loop_passes_match_incremental_range_replacement() {
    let mut input = Vec::new();
    let mut expected = BTreeMap::new();
    let mut previous = None;
    for i in 0_u64..2048 {
        let beat = BeatTime::from_raw((i * i + 7 * i) % 113);
        if let Some(from) = previous
            && from < beat
        {
            expected.retain(|&b, _| b <= from || b >= beat);
        }
        previous = Some(beat);
        expected.insert(beat, i as f32);
        input.push((beat, i as f32));
    }
    assert_eq!(
        merge_passes(input),
        expected.into_iter().collect::<Vec<_>>()
    );
}

#[test]
fn drag_normalization_checks_each_value_and_expires_with_the_project_or_device() {
    use std::sync::Arc;
    let (mut editor, track, device, _) = make_project_with_utility_and_return();
    let mut project = Arc::new(editor.project().clone());
    let state = project.device(device).unwrap().state().clone();
    let Created::Device(absent) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state,
        }))
        .unwrap()
    else {
        panic!("expected device")
    };
    let mut cache = DeviceCaptureNormalizer::default();
    let gain = DeviceAutomationTarget::Parameter(ParameterId::new(1).unwrap());
    let value = ParameterValue::Float(0.5);
    for target in [gain, DeviceAutomationTarget::HostInputGain, gain] {
        for value in [
            value,
            ParameterValue::Float(f32::NAN),
            ParameterValue::Float(1.0),
        ] {
            assert_eq!(
                cache.normalize(&project, device, target, value),
                normalize_device_parameter_value(&project, device, target, value)
            );
        }
    }
    assert!(cache.normalize(&project, device, gain, value).is_some());
    assert!(cache.normalize(&project, absent, gain, value).is_none());
    assert!(cache.normalize(&project, device, gain, value).is_some());
    *Arc::make_mut(&mut project) = Project::new(48_000).unwrap();
    assert!(cache.normalize(&project, device, gain, value).is_none());
}

#[test]
fn altered_or_stale_automation_phrases_cannot_partially_capture_or_consume_history() {
    let (mut editor, track, _, _) = make_project_with_utility_and_return();
    let Created::Track(second) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "other".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let mut buffer = CaptureAutomationBuffer::new();
    for track in [track, second] {
        for timestamp_ns in [1, 2] {
            buffer.push(CaptureAutomationEvent {
                generation: 3,
                target: CaptureAutomationTarget::TrackGain { track },
                timestamp_ns,
                transport: playing_clock(20 - timestamp_ns),
                value: 0.5,
                discrete: false,
            });
        }
    }
    let phrase = buffer.extract_latest_phrase(3, editor.project()).unwrap();
    let changes: &[fn(&mut CapturedAutomationPhrase)] = &[
        |p| p.lanes[1].events.clear(),
        |p| p.lanes[1] = p.lanes[0].clone(),
        |p| p.lanes[0].events[0].target = p.lanes[1].target,
        |p| p.lanes[0].events[0].value = f32::NAN,
        |p| p.lanes[0].events[0].generation += 1,
        |p| p.lanes[0].events[0].transport.playing = false,
        |p| p.lanes[0].events[0].transport.sample_rate = 44_100,
        |p| p.lanes[0].events.reverse(),
        |p| p.lanes[0].events[0].discrete = true,
        |p| p.latest_event_ns += 1,
        |p| p.earliest_event_ns -= 1,
        |p| {
            let e = p.lanes[1].events[1];
            p.lanes[1].events.resize(MAX_CAPTURE_AUTOMATION_EVENTS, e);
        },
    ];
    for change in changes {
        let mut invalid = phrase.clone();
        change(&mut invalid);
        assert!(build_capture_automation(editor.project(), &invalid, 0).is_err());
    }
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
            second,
        )))
        .unwrap();
    assert!(build_capture_automation(editor.project(), &phrase, 0).is_err());
    assert!(editor.undo());
    assert_eq!(
        build_capture_automation(editor.project(), &phrase, 0)
            .unwrap()
            .lane_count,
        2
    );
    assert_eq!(
        buffer.extract_latest_phrase(3, editor.project()),
        Some(phrase)
    );
}

#[test]
fn retired_targets_do_not_split_phrases_or_bridge_gaps() {
    let (mut editor, track, _, _) = make_project_with_utility_and_return();
    let Created::Track(retired) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "old".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
            retired,
        )))
        .unwrap();
    let mut buffer = CaptureAutomationBuffer::new();
    let first = CaptureAutomationEvent {
        generation: 1,
        target: CaptureAutomationTarget::TrackGain { track },
        timestamp_ns: PLAYING_PHRASE_GAP_NS + 2,
        transport: playing_clock(200),
        value: 0.25,
        discrete: false,
    };
    let old = CaptureAutomationEvent {
        target: CaptureAutomationTarget::TrackGain { track: retired },
        transport: CaptureTransportClock {
            playing: false,
            ..first.transport
        },
        ..first
    };
    let last = CaptureAutomationEvent {
        value: 0.75,
        discrete: true,
        ..first
    };
    for event in [
        CaptureAutomationEvent {
            timestamp_ns: 1,
            ..first
        },
        CaptureAutomationEvent {
            timestamp_ns: 2,
            ..old
        },
        first,
        old,
        last,
        old,
        CaptureAutomationEvent {
            generation: 2,
            ..old
        },
    ] {
        buffer.push(event);
    }
    let phrase = buffer.extract_latest_phrase(1, editor.project()).unwrap();
    assert_eq!(phrase.lanes.len(), 1);
    assert_eq!(phrase.lanes[0].events, [first, last]);
    assert!(phrase.lanes[0].discrete);
    assert!(editor.undo());
    let phrase = buffer.extract_latest_phrase(1, editor.project()).unwrap();
    assert_eq!(phrase.lanes.len(), 1);
    assert_eq!(phrase.lanes[0].events, [old]);
}

#[test]
fn one_wrap_reuses_storage_and_preserves_uncovered_prefix_and_tail() {
    let first = [10, 20, 30, 40];
    for second in [
        &[1, 2][..],
        &[5, 15],
        &[20],
        &[15, 25, 35],
        &[25, 45],
        &[1, 50],
        &[40, 41],
    ] {
        let mut input: Vec<_> = first
            .iter()
            .map(|&tick| (BeatTime::from_raw(tick), 0.0))
            .collect();
        let mut expected = input.clone();
        let latest = second.iter().map(|&tick| (BeatTime::from_raw(tick), 1.0));
        input.extend(latest.clone());
        expected.retain(|(b, _)| b.raw() < second[0] || b.raw() > *second.last().unwrap());
        expected.extend(latest);
        expected.sort_by_key(|&(beat, _)| beat);
        let storage = input.as_ptr();
        let out = merge_passes(input);
        assert_eq!(out.as_ptr(), storage);
        assert_eq!(out, expected);
    }
}

#[test]
fn captured_movements_follow_the_original_provider_across_replacement_and_undo() {
    let plugin = |class| {
        hex_plugin_state::encode(hex_plugin_state::State {
            identity: hex_plugin_state::Identity {
                class: hex_plugin_state::ClassId::new([class; 16]).unwrap(),
                binary: hex_plugin_state::BinaryIdentity {
                    executable_sha256: [2; 32],
                    info_sha256: [3; 32],
                },
            },
            component: None,
            controller: None,
        })
        .unwrap()
    };
    let (mut editor, _, device, _) = make_project_with_utility_and_return();
    let eq = hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.eq8")).unwrap();
    for (target, replacement) in [
        (DeviceAutomationTarget::HostInputGain, eq),
        (DeviceAutomationTarget::Vst3 { parameter: 7 }, plugin(2)),
    ] {
        if matches!(target, DeviceAutomationTarget::Vst3 { .. }) {
            editor
                .execute(Command::from(
                    hex_project::DeviceCommand::ReplaceDeviceState {
                        device,
                        state: plugin(1),
                    },
                ))
                .unwrap();
        }
        let project = Arc::new(editor.project().clone());
        let mut history = CaptureAutomationBuffer::new();
        let first = CaptureAutomationEvent {
            generation: 1,
            target: CaptureAutomationTarget::Device { device, target },
            timestamp_ns: 1,
            transport: playing_clock(100),
            value: 0.2,
            discrete: false,
        };
        history.push_in_project(&project, first, None);
        assert_eq!(Arc::strong_count(&project), 1);
        let phrase = history.extract_latest_phrase(1, &project).unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device,
                    state: replacement,
                },
            ))
            .unwrap();
        let changed = Arc::new(editor.project().clone());
        assert!(!history.has_capturable_automation(1, &changed));
        assert!(history.extract_latest_phrase(1, &changed).is_none());
        assert!(build_capture_automation(&changed, &phrase, 0).is_err());
        let second = CaptureAutomationEvent {
            timestamp_ns: 2,
            value: 0.9,
            ..first
        };
        history.push_in_project(&changed, second, None);
        assert_eq!(
            history.extract_latest_phrase(1, &changed).unwrap().lanes[0].events,
            [second]
        );
        assert!(editor.undo());
        assert!(history.has_capturable_automation(1, editor.project()));
        assert_eq!(
            history.extract_latest_phrase(1, editor.project()),
            Some(phrase)
        );
    }
}

#[test]
fn one_point_over_budget_preserves_all_but_one_alternating_sample() {
    for budget in [4, 5, 513, 1023, 1024] {
        let samples: Vec<_> = (0..=budget)
            .map(|i| (BeatTime::from_raw(i as u64 * 10000), (i % 2) as f32))
            .collect();
        let reduced = thin_samples(&samples, false, budget).unwrap();
        assert_eq!(reduced.len(), budget);
        assert_eq!(reduced.first(), samples.first());
        assert_eq!(reduced.last(), samples.last());
        assert!(reduced.windows(2).all(|p| p[0].0 < p[1].0));
        assert_eq!(
            reduced.windows(2).filter(|p| p[0].1 != p[1].1).count(),
            budget - 2
        );
    }
}

#[test]
fn long_hold_does_not_crowd_out_short_changes() {
    let mut samples: Vec<_> = (0..2048).map(|i| (BeatTime::from_raw(i), 0.0)).collect();
    samples.extend((2048..2560).map(|i| (BeatTime::from_raw(i), (1 - i % 2) as f32)));
    let points = thin_samples(&samples, false, 514).unwrap();
    assert_eq!(points[0], samples[0]);
    assert_eq!(&points[1..], &samples[2047..]);
}

#[test]
fn a_flat_bucket_keeps_both_edges_when_the_lane_is_full() {
    let samples: Vec<_> = [1., 0., 0., 1., 0., 1., 0., 1., 0.]
        .into_iter()
        .enumerate()
        .map(|(i, value)| (BeatTime::from_raw(i as u64), value))
        .collect();
    let points = thin_samples(&samples, false, 8).unwrap();
    assert_eq!(&points[..4], &samples[..4]);
    assert_eq!(points.len(), 8);
}

#[test]
fn replacing_two_steps_on_a_full_lane_needs_no_extra_guards() {
    let project = Project::new(48_000).unwrap();
    let tempo = project.tempo_map();
    let beat = |frame| tempo.frame_to_beat(frame).unwrap();
    let lane: Vec<_> = (0..MAX_MIXER_AUTOMATION_POINTS_PER_LANE)
        .map(|i| MixerAutomationPoint {
            beat: beat(i as u64 * 100),
            value: (i % 2) as f32,
            outgoing: AutomationInterpolation::Step,
        })
        .collect();
    let captured =
        build_spliced_envelope(tempo, &lane, &[(beat(80), 1.0), (beat(205), 0.0)], true).unwrap();
    assert_eq!(captured.len(), lane.len());
    assert_eq!(captured[0], lane[0]);
    assert_eq!(captured[3..], lane[3..]);
    for (frame, expected) in [
        (79, 0.0),
        (80, 1.0),
        (204, 1.0),
        (205, 0.0),
        (299, 0.0),
        (300, 1.0),
    ] {
        assert_eq!(eval_envelope(&captured, beat(frame)), Some(expected));
    }
    let gain: Vec<_> = (0..MAX_GAIN_POINTS_PER_TRACK)
        .map(|i| GainPoint {
            beat: beat(i as u64 * 100),
            gain: (i % 2) as f32,
            incoming_gain: None,
            outgoing: GainInterpolation::Step,
        })
        .collect();
    let replaced =
        build_spliced_gain_envelope(tempo, &gain, &[(beat(80), 1.0), (beat(205), 0.0)], false)
            .unwrap();
    assert_eq!(replaced.len(), gain.len());
    assert_eq!(eval_gain_envelope(&replaced, beat(79)), Some(0.0));
    assert_eq!(eval_gain_envelope(&replaced, beat(299)), Some(0.0));
    // A changed end needs a restoration point and must still refuse.
    assert!(
        build_spliced_envelope(tempo, &lane, &[(beat(80), 0.0), (beat(205), 1.0)], true).is_err()
    );
}

#[test]
fn dense_bowed_sweep_and_return_keep_detail_with_few_editable_points() {
    let project = Project::new(48_000).unwrap();
    let bow = hex_project::CurveTension::from_millis(780).unwrap();
    let samples: Vec<_> = (0..=2000)
        .map(|i| {
            let t = (i as f64 / 1000.0 - 1.0).abs();
            let jitter = if i % 1000 == 0 {
                0.0
            } else {
                (i as f64).sin() * 0.001
            };
            (
                BeatTime::from_raw(i * 10000),
                (0.9 - 0.8 * bow.shape(t) + jitter) as f32,
            )
        })
        .collect();
    let points: Vec<AutomationPoint> =
        build_spliced_envelope(project.tempo_map(), &[], &samples, false).unwrap();
    assert!(points.len() <= 5, "{} nodes", points.len());
    assert!(
        points
            .iter()
            .any(|p| p.outgoing.curve_tension_millis() != 0)
    );
    for (beat, value) in samples {
        assert!((eval_envelope(&points, beat).unwrap() - value).abs() <= 0.00501);
    }
}

#[test]
fn simplify_refits_curves_before_removing_peaks_and_preserves_steps() {
    let point = |beat, value| AutomationPoint {
        beat: BeatTime::from_raw(beat),
        value: AutomationValue::new(value).unwrap(),
        outgoing: AutomationInterpolation::Linear,
    };
    let dense: Vec<_> = (0..20).map(|i| point(i, i as f32 / 20.)).collect();
    let reduced = simplify(&dense).unwrap();
    assert!(reduced.len() <= 11);
    assert_eq!(reduced.first().unwrap().beat, dense[0].beat);
    assert_eq!(reduced.last(), dense.last());
    assert!(simplify(&reduced).unwrap().len() < reduced.len());
    let mut points = [point(0, 0.0), point(1, 0.15), point(2, 0.5), point(3, 0.0)];
    points[3].outgoing = AutomationInterpolation::Step;
    let reduced = simplify(&points).unwrap();
    assert_eq!(reduced.len(), 3);
    assert!(matches!(
        reduced[0].outgoing,
        AutomationInterpolation::Curve(_)
    ));
    assert_eq!(&reduced[1..], &points[2..]);
    points[1].outgoing = AutomationInterpolation::Step;
    assert!(!can_simplify(&points));
    assert!(simplify(&points).is_none());
    points[1].outgoing = AutomationInterpolation::Linear;
    points[1].beat = points[2].beat;
    assert!(simplify(&points).is_none());
}

#[test]
fn recorded_sweeps_keep_subtle_bends_and_fit_through_quantization_noise() {
    let project = Project::new(48_000).unwrap();
    for (tension, noisy) in [(10, false), (710, true), (-710, true)] {
        let arc = hex_project::CurveTension::from_millis(tension).unwrap();
        let samples: Vec<_> = (0..=200)
            .map(|i| {
                let t = i as f64 / 200.;
                let value = 0.1 + 0.8 * arc.shape(t);
                let noise = if !noisy || i == 0 || i == 200 {
                    0.
                } else if i % 5 == 0 {
                    -0.0048
                } else {
                    0.003
                };
                (BeatTime::from_raw(i * 10000), (value + noise) as f32)
            })
            .collect();
        let points: Vec<AutomationPoint> =
            build_spliced_envelope(project.tempo_map(), &[], &samples, false).unwrap();
        assert_eq!(points.len(), 2, "extra corners on {tension}");
        assert!(matches!(
            points[0].outgoing,
            AutomationInterpolation::Curve(_)
        ));
        for (beat, value) in samples {
            assert!((eval_envelope(&points, beat).unwrap() - value).abs() <= 0.00501);
        }
    }
}

#[test]
fn continuous_quantized_sweep_loses_the_stairs_but_keeps_the_hold() {
    let project = Project::new(48_000).unwrap();
    let samples: Vec<_> = (0..=2000)
        .map(|i| {
            let t = (i as f64 / 800.).min(1.);
            let value = (127. * t).round() / 127.;
            (BeatTime::from_raw(i * 10000), value as f32)
        })
        .collect();
    let points: Vec<AutomationPoint> =
        build_spliced_envelope(project.tempo_map(), &[], &samples, false).unwrap();
    assert!(points.len() <= 4);
    for (beat, value) in samples {
        assert!((eval_envelope(&points, beat).unwrap() - value).abs() <= 0.00501);
    }
    assert_eq!(
        eval_envelope(&points, BeatTime::from_raw(15000000)),
        Some(1.)
    );
}

#[test]
fn continuous_recording_guards_rejoin_without_generated_holds() {
    let project = Project::new(48_000).unwrap();
    let tempo = project.tempo_map();
    let beat = |frame| tempo.frame_to_beat(frame).unwrap();
    let base = AutomationValue::new(0.25).unwrap();
    let span = hex_project::DeviceAutomationTouchSpan {
        start: beat(100),
        end: beat(200),
        steps: vec![hex_project::DeviceAutomationTouchStep {
            beat: beat(100),
            value: AutomationValue::new(0.75).unwrap(),
        }],
    };
    let spans = &[span];
    let points = recorded_curve(tempo, &[], base, spans).unwrap();
    for frame in [0, 99, 100, 199, 200, 201] {
        let expected = if (100..200).contains(&frame) {
            0.75
        } else {
            0.25
        };
        assert_eq!(eval_envelope(&points, beat(frame)), Some(expected));
    }
    assert!(
        points
            .iter()
            .all(|p| p.outgoing != AutomationInterpolation::Step),
        "{points:?}"
    );
    let manual = AutomationPoint {
        beat: beat(300),
        value: base,
        outgoing: AutomationInterpolation::Step,
    };
    let overwritten = recorded_curve(tempo, &[manual], base, spans).unwrap();
    assert_eq!(overwritten.last(), Some(&manual));
    assert!(
        overwritten[..overwritten.len() - 1]
            .iter()
            .all(|p| p.outgoing != AutomationInterpolation::Step)
    );
    let switches = recorded_points(tempo, &[], base, spans, true).unwrap();
    assert!(
        switches
            .iter()
            .all(|p| p.outgoing == AutomationInterpolation::Step)
    );
}
