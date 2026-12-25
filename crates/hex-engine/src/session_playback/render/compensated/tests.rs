use super::*;
use crate::signal_graph::tests::fixture;

#[test]
fn grouped_passthrough_preserves_nested_inputs_and_delayed_stereo_pcm() {
    use hex_project::{Command, Created, TrackSelectionIds};

    let mut f = fixture(&[&[19], &[], &[]], 512);
    for audio in f.media.values_mut() {
        let samples = (0..512).map(|i| [i as f32 / 1024.0, -0.25]).collect();
        *audio = crate::Audio::new(48_000, samples).unwrap();
    }
    let dry = f.tracks[1];
    let group = |editor: &mut hex_project::Editor, tracks: &[hex_project::TrackId]| {
        let result = editor
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(tracks).unwrap(),
                name: "bus".into(),
            }))
            .unwrap();
        let Created::Track(id) = result else {
            panic!("expected group track")
        };
        id
    };
    let inner = group(&mut f.editor, &f.tracks[..2]);
    let outer = group(&mut f.editor, &[inner, f.tracks[2]]);
    for (track, gain) in [(dry, 0.25), (inner, 0.5), (outer, 0.75)] {
        f.editor
            .execute(Command::from(hex_project::TrackCommand::Gain {
                track,
                gain,
            }))
            .unwrap();
    }
    let revision = crate::signal_graph::tests::prepare(&f).unwrap();
    let mut block = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut scalar = SessionPlayback::new(revision).unwrap();
    scalar.scratch.resident_sources.clear();
    for runtime in [&mut block, &mut scalar] {
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        runtime.render(&mut [[0.; 2]; 1]).unwrap();
    }
    let mut routes = [ResidentRoute::Scalar; MAX_TRACKS];
    block.classify_resident_passthrough_tracks(&[true; MAX_TRACKS], None, false, &mut routes);
    for (i, track) in block.revision.arrangement().tracks().iter().enumerate() {
        let id = track.canonical_track_id().unwrap();
        let eligible = id == dry || id == f.tracks[2];
        assert_eq!(
            routes[i] == ResidentRoute::Passthrough,
            eligible,
            "track {id:?}"
        );
    }
    for size in [8, 32, 128] {
        for runtime in [&mut block, &mut scalar] {
            runtime.apply(SessionPlaybackCommand::Stop).unwrap();
            runtime.apply(SessionPlaybackCommand::Play).unwrap();
        }
        let mut actual = [[0.; 2]; 257];
        let mut expected = actual;
        for chunk in actual.chunks_mut(size) {
            block.render(chunk).unwrap();
        }
        for frame in expected.chunks_mut(1) {
            scalar.render(frame).unwrap();
        }
        assert!(expected.iter().any(|f| f[0] > 0.1 && f[1] < -0.1));
        for (a, e) in actual.into_iter().zip(expected) {
            assert_eq!(a.map(f32::to_bits), e.map(f32::to_bits), "block {size}");
        }
    }
}

#[test]
fn aligned_main_sum_preserves_sample_order_across_a_loop() {
    let mut f = fixture(&[&[], &[], &[], &[7]], 384);
    let small = f32::EPSILON / 4.0;
    // Summing the small contribution after the cancellation changes the
    // PCM bits. Render the oracle through scalar routing.
    for (audio, frame) in
        f.media
            .values_mut()
            .zip([[1.0, -1.0], [small, -small], [-1.0, 1.0], [0.125, -0.125]])
    {
        *audio = crate::Audio::new(48_000, vec![frame; 384]).unwrap();
    }
    f.editor
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::SetLoopRegion {
                start: 32,
                end: 321,
                enabled: true,
            },
        ))
        .unwrap();
    let revision = crate::signal_graph::tests::prepare(&f).unwrap();
    assert_eq!(revision.arrangement().main_latency_frames(), 7);
    let mut batched = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut scalar = SessionPlayback::new(revision).unwrap();
    scalar.scratch.resident_sources.clear();
    for playback in [&mut batched, &mut scalar] {
        playback.apply(SessionPlaybackCommand::Play).unwrap();
    }
    let mut actual = [[0.0; 2]; 704];
    let mut expected = actual;
    for block in actual.chunks_mut(257) {
        batched.render(block).unwrap();
    }
    for frame in expected.chunks_mut(1) {
        scalar.render(frame).unwrap();
    }
    assert!(expected.contains(&[0.125, -0.125]));
    for (actual, expected) in actual.into_iter().zip(expected) {
        assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits));
    }
    assert_eq!(
        batched.clocks.arrangement_frame,
        scalar.clocks.arrangement_frame
    );
    assert_eq!(
        batched.clocks.arrangement_loop_pass,
        scalar.clocks.arrangement_loop_pass
    );
    assert_eq!(
        batched.clocks.performance_frame,
        scalar.clocks.performance_frame
    );
}

#[test]
fn unity_batch_preserves_each_meter_tap_and_refuses_active_faders() {
    let f = fixture(&[&[]], 8);
    let revision = Arc::new(
        PreparedRevision::prepare(
            f.editor.project(),
            &f.media,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut runtime = SessionPlayback::new(revision).unwrap();
    runtime.scratch.resident_sources = vec![[[0.0; 2]; 256]];
    runtime.scratch.track_faders[0] =
        crate::session_playback::track_fader::TrackFader::new([1.0; 2]);
    let input = [
        [-0.0, 0.0],
        [f32::from_bits(1), -f32::from_bits(1)],
        [0.75, -0.25],
        [f32::INFINITY, f32::NAN],
    ];
    runtime.scratch.resident_sources[0][..input.len()].copy_from_slice(&input);
    let mut routes = [ResidentRoute::Scalar; MAX_TRACKS];
    routes[0] = ResidentRoute::Passthrough;
    let aligned = [false; MAX_TRACKS];
    runtime.prepare_unity_faders(input.len(), &mut routes, &aligned);
    assert!(routes[0] == ResidentRoute::Unity);
    let actual = hex_lattice::DeviceMeter::default();
    let expected = hex_lattice::DeviceMeter::default();
    for (original, batched) in input.into_iter().zip(runtime.scratch.resident_sources[0]) {
        let first = original.map(|sample| sample + 0.0);
        let second = first.map(|sample| sample + 0.0);
        expected.observe_input(&[first]);
        actual.observe_input(&[batched]);
        // The display can drain between the input and output publications.
        assert_eq!(actual.take_peaks(), expected.take_peaks());
        expected.observe_output(&[second]);
        actual.observe_output(&[batched]);
        assert_eq!(actual.take_peaks(), expected.take_peaks());
    }
    runtime.scratch.track_faders[0].retarget([0.5; 2], 48_000);
    runtime.scratch.resident_sources[0][0] = [-0.25, 0.5];
    routes[0] = ResidentRoute::Passthrough;
    runtime.prepare_unity_faders(1, &mut routes, &aligned);
    assert!(routes[0] == ResidentRoute::Passthrough);
    assert_eq!(runtime.scratch.resident_sources[0][0], [-0.25, 0.5]);
}

#[test]
fn unity_return_capture_and_refusal_preserve_pcm_and_transaction() {
    return_capture_and_refusal(1.0, false);
}

#[test]
fn static_gain_return_capture_and_refusal_preserve_pcm_and_transaction() {
    return_capture_and_refusal(0.5, false);
}

#[test]
fn session_return_capture_and_refusal_preserve_pcm_and_transaction() {
    return_capture_and_refusal(0.5, true);
}

fn return_capture_and_refusal(gain: f32, session: bool) {
    use crate::session_playback::capture::{OutputCapture, OutputCaptureId};
    use hex_lattice_contract::NativeDeviceMetadata;
    use hex_project::{Command, Created};

    struct RefuseAfter(TrackId, bool);
    impl CaptureSink for RefuseAfter {
        fn selects(&self, id: OutputCaptureId) -> bool {
            id == OutputCaptureId::Track(self.0)
        }
        fn add(
            &mut self,
            id: OutputCaptureId,
            offset: usize,
            frames: &[Frame],
        ) -> Result<(), SessionPlaybackError> {
            if self.selects(id) && (offset..offset + frames.len()).contains(&13) {
                Err(SessionPlaybackError::DeviceRuntime)
            } else {
                Ok(())
            }
        }
        fn invalidate(&mut self) {
            self.1 = true;
        }
    }

    let mut f = if session {
        fixture(&[&[], &[], &[], &[]], 1024)
    } else {
        fixture(&[&[]], 1024)
    };
    // Keep a second impulse in the first callback so the send buffer
    // contains signal after the renderer switches out of scalar preroll.
    f.samples[128] = [-0.125, 0.25];
    f.samples[512..].fill([0.0625, -0.125]);
    for audio in f.media.values_mut() {
        *audio = crate::Audio::new(48_000, f.samples.clone()).unwrap();
    }
    let mut snapshot = f.editor.project().snapshot();
    for track in &mut snapshot.tracks {
        track.gain = gain;
    }
    f.editor = hex_project::Editor::new(hex_project::Project::from_snapshot(snapshot).unwrap(), 32)
        .unwrap();
    let track = f.tracks[0];
    let Created::ReturnTrack(bus) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "return".into(),
        }))
        .unwrap()
    else {
        panic!("return fixture")
    };
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: bus,
                before: None,
                state: hex_devices::limiter::DEFINITION.default_state().unwrap(),
            },
        ))
        .unwrap();
    for &id in &f.tracks {
        f.editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track: id,
                return_track: bus,
                gain: 0.5,
            }))
            .unwrap();
    }
    let scene = if session {
        let Created::Scene(scene) = f
            .editor
            .execute(Command::from(hex_project::ClipCommand::AddScene {
                name: "session".into(),
            }))
            .unwrap()
        else {
            panic!("scene")
        };
        for &id in &f.tracks {
            let asset = f.editor.project().track(id).unwrap().clips()[0].asset();
            f.editor
                .execute(Command::from(
                    hex_project::ClipCommand::CreateSessionAudioClip {
                        track: id,
                        scene,
                        name: "clip".into(),
                        asset,
                        source_start: 0,
                        source_end: 1024,
                    },
                ))
                .unwrap();
        }
        Some(scene)
    } else {
        None
    };
    let create_runtime = || {
        let revision = Arc::new(
            PreparedRevision::prepare(
                f.editor.project(),
                &f.media,
                Arc::new(crate::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        if session {
            SessionPlayback::new(revision)
        } else {
            SessionPlayback::new_linear_arrangement_export(revision)
        }
        .unwrap()
    };
    // Each runtime has its own meter endpoints for independent readings.
    let mut actual = create_runtime();
    let mut scalar = create_runtime();
    scalar.scratch.resident_sources.clear();
    for runtime in [&mut actual, &mut scalar] {
        runtime.set_device_metering(true);
        if let Some(scene) = scene {
            runtime
                .apply(SessionPlaybackCommand::LaunchScene {
                    scene,
                    quantization: LaunchQuantization::Immediate,
                })
                .unwrap();
        }
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
    }
    let ids = [OutputCaptureId::Track(track), OutputCaptureId::Return(bus)];
    let actual_plan = (!session).then(|| actual.output_capture_plan(&ids, 256).unwrap());
    let scalar_plan = (!session).then(|| scalar.output_capture_plan(&ids, 256).unwrap());
    let capture =
        |runtime: &mut SessionPlayback,
         plan: Option<&crate::session_playback::capture::OutputCapturePlan>| {
            let mut main = [[0.0; 2]; 256];
            let mut track_frames = [[0.0; 2]; 256];
            let mut return_frames = [[0.0; 2]; 256];
            if let Some(plan) = plan {
                let mut buffers = [&mut track_frames[..], &mut return_frames[..]];
                let mut captured = OutputCapture::new(plan, &mut buffers);
                runtime
                    .render_with_capture(&mut main, &mut captured)
                    .unwrap();
                assert_eq!(captured.valid_frames(), 256);
            } else {
                let mut observer = |signal, offset: usize, frames: &[Frame]| {
                    let destination = match signal {
                        crate::ProjectSignal::Track(_) => &mut track_frames,
                        crate::ProjectSignal::Return(_) => &mut return_frames,
                        _ => return,
                    };
                    for (target, source) in destination[offset..].iter_mut().zip(frames) {
                        target[0] += source[0];
                        target[1] += source[1];
                    }
                };
                let tracks = [track.value()];
                let returns = [bus];
                let mut tap =
                    crate::ProjectOutputTap::with_returns(&tracks, &returns, &mut observer)
                        .unwrap();
                runtime
                    .render_internal::<dyn MediaPages>(&mut main, None, None, Some(&mut tap), None)
                    .unwrap();
            }
            (main, track_frames, return_frames)
        };
    let expected = capture(&mut scalar, scalar_plan.as_ref());
    let captured = capture(&mut actual, actual_plan.as_ref());
    assert!(
        actual.scratch.returns[0][1..]
            .iter()
            .any(|frame| *frame != [0.0; 2]),
        "batched send window"
    );
    assert_eq!(captured, expected);
    assert!(captured.1.iter().flatten().any(|sample| *sample != 0.0));
    assert!(captured.2.iter().flatten().any(|sample| *sample != 0.0));

    let position = (actual.performance_frame(), actual.arrangement_frame());
    let mut refused_output = [[9.0; 2]; 256];
    let mut refusal = RefuseAfter(track, false);
    assert_eq!(
        actual.render_internal::<dyn MediaPages>(
            &mut refused_output,
            None,
            None,
            Some(&mut refusal),
            None
        ),
        Err(SessionPlaybackError::DeviceRuntime),
    );
    assert!(refusal.1);
    assert_eq!(refused_output, [[0.0; 2]; 256]);
    assert_eq!(
        (actual.performance_frame(), actual.arrangement_frame()),
        position
    );
    assert_eq!(
        capture(&mut actual, actual_plan.as_ref()),
        capture(&mut scalar, scalar_plan.as_ref())
    );
    for runtime in [&actual, &scalar] {
        for track in runtime.revision.arrangement().tracks() {
            track.instrument_meter.take_peaks();
        }
    }
    for count in [129, 257] {
        let mut output = [[0.0; 2]; 257];
        let mut expected = output;
        actual.render(&mut output[..count]).unwrap();
        scalar.render(&mut expected[..count]).unwrap();
        assert!(expected[..count].iter().any(|frame| *frame != [0.0; 2]));
        for (actual, expected) in output[..count].iter().zip(&expected[..count]) {
            assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits));
        }
        for (track, reference) in actual
            .revision
            .arrangement()
            .tracks()
            .iter()
            .zip(scalar.revision.arrangement().tracks())
        {
            let peaks = track.instrument_meter.take_peaks();
            assert!(peaks.input > 0.0);
            assert_eq!(peaks, reference.instrument_meter.take_peaks());
        }
    }
    assert_eq!(
        capture(&mut actual, actual_plan.as_ref()),
        capture(&mut scalar, scalar_plan.as_ref())
    );
}

#[test]
fn session_return_quantized_relaunch_matches_scalar_at_boundary() {
    use hex_lattice_contract::NativeDeviceMetadata;
    use hex_project::{Command, Created};

    let mut f = fixture(&[&[], &[], &[], &[]], 256);
    for (index, audio) in f.media.values_mut().enumerate() {
        let sample = if index == 1 {
            [0.25, -0.5]
        } else {
            [0.125, -0.25]
        };
        *audio = crate::Audio::new(48_000, vec![sample; 256]).unwrap();
    }
    let replacement_asset = f.editor.project().track(f.tracks[1]).unwrap().clips()[0].asset();
    let Created::ReturnTrack(bus) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "return".into(),
        }))
        .unwrap()
    else {
        panic!("return")
    };
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: bus,
                before: None,
                state: hex_devices::limiter::DEFINITION.default_state().unwrap(),
            },
        ))
        .unwrap();
    let Created::Scene(scene) = f
        .editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    let Created::Scene(next) = f
        .editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "next".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    let mut replacement = None;
    for (index, &track) in f.tracks.iter().enumerate() {
        let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
        f.editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track,
                return_track: bus,
                gain: 0.25,
            }))
            .unwrap();
        f.editor
            .execute(Command::from(
                hex_project::ClipCommand::CreateSessionAudioClip {
                    track,
                    scene,
                    name: "first".into(),
                    asset,
                    source_start: 0,
                    source_end: 256,
                },
            ))
            .unwrap();
        if index == 0 {
            let Created::SessionClip(clip) = f
                .editor
                .execute(Command::from(
                    hex_project::ClipCommand::CreateSessionAudioClip {
                        track,
                        scene: next,
                        name: "replacement".into(),
                        asset: replacement_asset,
                        source_start: 32,
                        source_end: 256,
                    },
                ))
                .unwrap()
            else {
                panic!("clip")
            };
            replacement = Some(clip);
        }
    }
    let revision = Arc::new(
        PreparedRevision::prepare(
            f.editor.project(),
            &f.media,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut actual = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut scalar = SessionPlayback::new(revision).unwrap();
    for runtime in [&mut actual, &mut scalar] {
        runtime.set_device_metering(true);
        runtime.apply(SessionPlaybackCommand::Seek(95_990)).unwrap();
        runtime
            .apply(SessionPlaybackCommand::LaunchScene {
                scene,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
    }
    let mut first_actual = [[0.0; 2]; 1];
    let mut first_expected = first_actual;
    actual.render(&mut first_actual).unwrap();
    scalar
        .render_with_post_node_observer(&mut first_expected, Some(&mut |_, _, _| {}))
        .unwrap();
    assert_eq!(first_actual, first_expected);
    for runtime in [&mut actual, &mut scalar] {
        runtime
            .apply(SessionPlaybackCommand::LaunchClip {
                clip: replacement.unwrap(),
                quantization: LaunchQuantization::FourQuarter,
            })
            .unwrap();
    }
    let mut output = [[0.0; 2]; 150];
    let mut expected = output;
    for (chunk, reference) in output.chunks_mut(17).zip(expected.chunks_mut(17)) {
        actual.render(chunk).unwrap();
        scalar
            .render_with_post_node_observer(reference, Some(&mut |_, _, _| {}))
            .unwrap();
    }
    assert_eq!(output, expected);
    assert!(output.iter().flatten().any(|sample| *sample != 0.0));
    assert_ne!(
        output[75], output[145],
        "relaunch must change the sounding mix"
    );
    assert_eq!(
        (actual.performance_frame(), actual.arrangement_frame()),
        (scalar.performance_frame(), scalar.arrangement_frame())
    );
}

#[test]
fn compensated_clock_keeps_meter_and_cycle_across_the_actual_loop_wrap() {
    use hex_project::{BeatTime, Command, Meter};

    let start = 23_998;
    let end = 24_002;
    let mut f = fixture(&[&[]], 24_010);
    let limiter = hex_lattice_contract::DeviceTypeId::from_static("hex.limiter");
    f.editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: f.tracks[0],
            before: None,
            state: crate::default_native_device_state(limiter).unwrap(),
        }))
        .unwrap();
    let seven_eight = Meter::new(7, 8).unwrap();
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetMeterPoint {
            beat: BeatTime::from_ratio(1, 1).unwrap(),
            meter: seven_eight,
        }))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start,
            end,
            enabled: true,
        }))
        .unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare(
            f.editor.project(),
            &f.media,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let timing = revision.session().timing();
    let cycle = Some((
        timing.frame_to_beat(start).unwrap().raw(),
        timing.frame_to_beat(end).unwrap().raw(),
    ));
    let export = SessionPlayback::new_linear_arrangement_export(Arc::clone(&revision)).unwrap();
    let export_stamp = export.compensated_stamp(start, start, 0).unwrap();
    assert_eq!(
        (export_stamp.meter, export_stamp.cycle_beats_raw),
        (Some(Meter::COMMON_TIME), None)
    );
    let mut runtime = SessionPlayback::new(revision).unwrap();
    runtime.apply(SessionPlaybackCommand::Seek(start)).unwrap();
    runtime.apply(SessionPlaybackCommand::Play).unwrap();
    runtime.render(&mut [[0.0; 2]; 5]).unwrap();
    let history = &runtime.compensation.as_ref().unwrap().delays;
    let wrapped = history.stamp_at_delay(0).unwrap();
    assert_eq!((wrapped.arrangement_frame, wrapped.loop_pass), (start, 1));
    assert_eq!(
        (wrapped.meter, wrapped.cycle_beats_raw),
        (Some(Meter::COMMON_TIME), cycle)
    );
    let before_wrap = history.stamp_at_delay(2).unwrap();
    assert_eq!(
        (before_wrap.arrangement_frame, before_wrap.loop_pass),
        (24_000, 0)
    );
    assert_eq!(
        (before_wrap.meter, before_wrap.cycle_beats_raw),
        (Some(seven_eight), cycle)
    );
    runtime.apply(SessionPlaybackCommand::Seek(end)).unwrap();
    runtime.render(&mut [[0.0; 2]; 1]).unwrap();
    let after_loop = runtime
        .compensation
        .as_ref()
        .unwrap()
        .delays
        .stamp_at_delay(0)
        .unwrap();
    assert_eq!(
        (after_loop.arrangement_frame, after_loop.cycle_beats_raw),
        (end, None)
    );
}

struct RefuseTrack(TrackId);

impl CaptureSink for RefuseTrack {
    fn selects(&self, id: OutputCaptureId) -> bool {
        id == OutputCaptureId::Track(self.0)
    }

    fn add(
        &mut self,
        id: OutputCaptureId,
        offset: usize,
        frames: &[Frame],
    ) -> Result<(), SessionPlaybackError> {
        if self.selects(id) && (offset..offset + frames.len()).contains(&13) {
            Err(SessionPlaybackError::DeviceRuntime)
        } else {
            Ok(())
        }
    }
}

#[test]
fn resident_alignment_matches_scalar_automation_capture_seek_and_rollback() {
    use hex_lattice_contract::{
        DeviceAutomationTarget, DeviceTypeId, HostGain, NativeDeviceMetadata, ParameterValue,
    };
    use hex_project::{
        AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime, GainInterpolation,
        GainPoint,
    };

    let mut f = fixture(&[&[], &[], &[]], 333);
    for audio in f.media.values_mut() {
        *audio = crate::Audio::new(48_000, vec![[0.125, -0.375]; 333]).unwrap();
    }
    f.editor
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::SetLoopRegion {
                start: 49,
                end: 313,
                enabled: true,
            },
        ))
        .unwrap();
    let wet = f.tracks[1];
    for kind in ["hex.rattle", "hex.utility"] {
        f.editor
            .execute(hex_project::Command::from(
                hex_project::DeviceCommand::InsertDevice {
                    track: wet,
                    before: None,
                    state: crate::default_native_device_state(DeviceTypeId::from_static(kind))
                        .unwrap(),
                },
            ))
            .unwrap();
    }
    // A long independent path must retain its scalar processing without
    // forcing the short-arrival native track onto that path.
    let limiter = &hex_devices::limiter::DEFINITION;
    let limiter_state = limiter
        .patch_parameter(
            &limiter.default_state().unwrap(),
            hex_devices::limiter::parameter::LOOKAHEAD,
            ParameterValue::Choice(2),
        )
        .unwrap();
    f.editor
        .execute(hex_project::Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track: f.tracks[2],
                before: None,
                state: limiter_state,
            },
        ))
        .unwrap();
    let second_stage = f.editor.project().track(wet).unwrap().devices()[1].id();
    let step = f.editor.project().tempo_map().frame_to_beat(170).unwrap();
    f.editor
        .execute(hex_project::Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                device: second_stage,
                target: DeviceAutomationTarget::HostOutputGain,
                points: [
                    (BeatTime::ZERO, HostGain::ZERO),
                    (step, HostGain::from_millidb(-3000).unwrap()),
                ]
                .into_iter()
                .map(|(beat, gain)| AutomationPoint {
                    beat,
                    value: AutomationValue::new(gain.normalized()).unwrap(),
                    outgoing: AutomationInterpolation::Step,
                })
                .collect(),
            },
        ))
        .unwrap();
    f.editor
        .execute(hex_project::Command::from(
            hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                track: wet,
                points: [(BeatTime::ZERO, 0.3), (step, 1.1)]
                    .into_iter()
                    .map(|(beat, gain)| GainPoint {
                        incoming_gain: None,
                        beat,
                        gain,
                        outgoing: GainInterpolation::Linear,
                    })
                    .collect(),
            },
        ))
        .unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare(
            f.editor.project(),
            &f.media,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    assert_eq!(revision.arrangement().main_latency_frames(), 288);
    let mut batched = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut scalar = SessionPlayback::new(revision).unwrap();
    scalar.scratch.resident_sources.clear();
    for runtime in [&mut batched, &mut scalar] {
        runtime.route_state.track_faders[0].retarget([0.7, 0.2], 48_000);
        runtime.set_device_metering(true);
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
    }
    let mut warmup = [[0.0; 2]; 32];
    let mut expected_warmup = warmup;
    batched.render(&mut warmup).unwrap();
    scalar.render(&mut expected_warmup).unwrap();
    assert_eq!(warmup, expected_warmup);
    assert_eq!(
        batched
            .prepare_native_origin_window(32, 32, 0, &mut [None; 4])
            .unwrap(),
        Some(32)
    );
    let mut output = [[9.0; 2]; 512];
    assert_eq!(
        batched.render_internal::<dyn MediaPages>(
            &mut output,
            None,
            None,
            Some(&mut RefuseTrack(wet)),
            None,
        ),
        Err(SessionPlaybackError::DeviceRuntime)
    );
    assert_eq!(output, [[0.0; 2]; 512]);
    let render = |runtime: &mut SessionPlayback, len| {
        let mut out = vec![[0.0; 2]; len];
        let mut track = out.clone();
        let selection = [wet.value()];
        let mut observer = |signal, offset, frames: &[Frame]| {
            if signal == crate::ProjectSignal::Track(wet.value()) {
                track[offset..offset + frames.len()].copy_from_slice(frames);
            }
        };
        let mut capture = crate::ProjectOutputTap::new(&selection, &mut observer).unwrap();
        runtime
            .render_internal::<dyn MediaPages>(&mut out, None, None, Some(&mut capture), None)
            .unwrap();
        (out, track)
    };
    for size in [1, 7, 256, 512] {
        assert_eq!(render(&mut batched, size), render(&mut scalar, size));
    }
    assert_eq!(
        batched.route_state.track_faders[0],
        scalar.route_state.track_faders[0]
    );
    assert_eq!(
        batched.clocks.arrangement_frame,
        scalar.clocks.arrangement_frame
    );
    for runtime in [&mut batched, &mut scalar] {
        runtime.apply(SessionPlaybackCommand::Seek(61)).unwrap();
    }
    for size in [9, 128, 256] {
        assert_eq!(render(&mut batched, size), render(&mut scalar, size));
    }
}

fn grouped_sidechain_fixture() -> (
    crate::signal_graph::tests::Fixture,
    hex_project::TrackId,
    hex_project::DeviceId,
) {
    use hex_lattice_contract::DeviceTypeId;
    use hex_project::{Command, Created, TrackSelectionIds};

    let mut f = fixture(&[&[], &[], &[]], 333);
    for (i, audio) in f.media.values_mut().enumerate() {
        let frames: Vec<Frame> = (0..333)
            .map(|n| {
                let phase = (n as f32 + 1.0) * (0.07 + i as f32 * 0.03);
                [phase.sin() * 0.35, (phase * 1.3).cos() * 0.25]
            })
            .collect();
        *audio = crate::Audio::new(48_000, frames).unwrap();
    }
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 49,
            end: 313,
            enabled: true,
        }))
        .unwrap();
    // Sidechain compressor on track 1 keyed from track 0, plus latency-bearing
    // Saturator on track 0 and EQ + Delay on track 2.
    f.editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: f.tracks[0],
            before: None,
            state: crate::default_native_device_state(DeviceTypeId::from_static("hex.saturator"))
                .unwrap(),
        }))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: f.tracks[1],
            before: None,
            state: crate::default_native_device_state(DeviceTypeId::from_static("hex.compressor"))
                .unwrap(),
        }))
        .unwrap();
    let comp_id = f.editor.project().track(f.tracks[1]).unwrap().devices()[0].id();
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
            device: comp_id,
            source: Some(f.tracks[0]),
        }))
        .unwrap();
    for kind in ["hex.eq", "hex.delay"] {
        f.editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: f.tracks[2],
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static(kind)).unwrap(),
            }))
            .unwrap();
    }
    // Group track wrapping track 1 and track 2, with a Saturator on the group bus.
    let Created::Track(group) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[f.tracks[1], f.tracks[2]]).unwrap(),
            name: "bus".into(),
        }))
        .unwrap()
    else {
        panic!("group");
    };
    f.editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: group,
            before: None,
            state: crate::default_native_device_state(DeviceTypeId::from_static("hex.saturator"))
                .unwrap(),
        }))
        .unwrap();
    // Return bus fed by track 0 and the group bus, plus Main Limiter.
    let Created::ReturnTrack(ret) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "ret".into(),
        }))
        .unwrap()
    else {
        panic!("return");
    };
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: f.tracks[0],
            return_track: ret,
            gain: 0.35,
        }))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: group,
            return_track: ret,
            gain: 0.25,
        }))
        .unwrap();
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.limiter"))
                    .unwrap(),
            },
        ))
        .unwrap();

    (f, group, comp_id)
}

#[test]
fn active_browser_insert_blocks_match_single_frames_through_launch_finish_and_wrap() {
    use hex_project::{BeatTime, Command, ResolvedInputGrid, TrackSelectionIds};

    for (grouped, looped) in [(true, false), (true, true), (false, false), (false, true)] {
        let mut f = crate::signal_graph::tests::fixture_at_rate(&[&[], &[]], 137, 44_100);
        let track = f.tracks[0];
        let clip = f.editor.project().track(track).unwrap().clips()[0].id();
        f.editor
            .execute(Command::from(hex_project::ClipCommand::MoveClip {
                clip,
                track,
                start: 247,
            }))
            .unwrap();
        if grouped {
            f.editor
                .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                    tracks: TrackSelectionIds::new(&f.tracks).unwrap(),
                    name: "bus".into(),
                }))
                .unwrap();
        }
        if looped {
            f.editor
                .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                    start: 3,
                    end: 351,
                    enabled: true,
                }))
                .unwrap();
        }
        let project = f.editor.project();
        let launch = project.tempo_map().frame_to_beat(51).unwrap();
        let grid = ResolvedInputGrid::fixed(project.meter_map(), BeatTime::ONE)
            .unwrap()
            .with_visible_landmarks(0, 351, vec![launch])
            .unwrap();
        let revision = crate::signal_graph::tests::prepare(&f).unwrap();
        let previous = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        let mut batched = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        let mut scalar = SessionPlayback::new(revision).unwrap();
        for playback in [&mut batched, &mut scalar] {
            playback.apply(SessionPlaybackCommand::Play).unwrap();
            playback.render(&mut [[0.0; 2]; 32]).unwrap();
            playback.arm_browser_audition(
                track,
                247,
                crate::playback::BrowserAuditionTiming {
                    live_paste: None,
                    output_identity: 7,
                    grid: grid.clone(),
                    transport_epoch: 1,
                },
            );
            playback.bind_browser_audition_transport(7, 1);
            playback.inherit_browser_audition(&previous);
        }
        if grouped {
            assert!(
                batched.can_block_compensated_route(128),
                "active audition forced the whole graph onto single frames"
            );
        }
        let mut actual = [[0.0; 2]; 640];
        let mut expected = actual;
        for block in actual.chunks_mut(128) {
            batched.render(block).unwrap();
        }
        for frame in expected.chunks_mut(1) {
            scalar.render(frame).unwrap();
        }
        // The first impulse is the scheduled audition. The second is the later
        // authored occurrence after the audition has finished.
        for frame in [51, 247] {
            assert_ne!(
                expected[frame - 32],
                [0.0; 2],
                "frame {frame}, grouped={grouped}, looped={looped}"
            );
            assert_eq!(
                actual[frame - 32],
                expected[frame - 32],
                "frame {frame}, grouped={grouped}, looped={looped}"
            );
        }
        assert_eq!(actual, expected);
        assert_eq!(
            batched.clocks.arrangement_frame,
            scalar.clocks.arrangement_frame
        );
        assert_eq!(
            batched.clocks.arrangement_loop_pass,
            scalar.clocks.arrangement_loop_pass
        );
    }
}

#[test]
fn completed_browser_insert_audition_restores_compensated_blocks() {
    use hex_project::{Command, ResolvedInputGrid, TrackSelectionIds};

    let mut f = crate::signal_graph::tests::fixture_at_rate(&[&[], &[]], 128, 44_100);
    f.editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&f.tracks).unwrap(),
            name: "bus".into(),
        }))
        .unwrap();
    let revision = crate::signal_graph::tests::prepare(&f).unwrap();
    let previous = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut playback = SessionPlayback::new(revision).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut block = [[0.0; 2]; 128];
    playback.render(&mut block).unwrap();
    assert!(playback.can_block_compensated_route(block.len()));

    playback.arm_browser_audition(
        f.tracks[0],
        0,
        crate::playback::BrowserAuditionTiming {
            live_paste: None,
            output_identity: 7,
            grid: ResolvedInputGrid::off(),
            transport_epoch: 1,
        },
    );
    playback.bind_browser_audition_transport(7, 1);
    playback.inherit_browser_audition(&previous);
    // The authored clip already ended. Only its late audition can sound here.
    playback.render(&mut block).unwrap();
    assert!(block.iter().any(|frame| *frame != [0.0; 2]));
    playback.render(&mut block).unwrap();
    assert!(block.iter().all(|frame| *frame == [0.0; 2]));
    assert!(
        playback.can_block_compensated_route(block.len()),
        "finished audition left the graph in per-frame rendering"
    );

    for (output, epoch) in [(7, 2), (8, 1)] {
        let grid = ResolvedInputGrid::fixed(
            f.editor.project().meter_map(),
            hex_project::BeatTime::from_ratio(1, 256).unwrap(),
        )
        .unwrap();
        // A leaked audition would start within this very buffer.
        let frame = playback.arrangement_frame();
        assert!(
            grid.next_frame(f.editor.project().tempo_map(), frame)
                .unwrap()
                < frame + block.len() as u64
        );
        playback.arm_browser_audition(
            f.tracks[0],
            0,
            crate::playback::BrowserAuditionTiming {
                live_paste: None,
                grid,
                output_identity: 7,
                transport_epoch: 1,
            },
        );
        playback.bind_browser_audition_transport(output, epoch);
        playback.inherit_browser_audition(&previous);
        playback.render(&mut block).unwrap();
        assert!(block.iter().all(|frame| *frame == [0.0; 2]));
        assert!(playback.can_block_compensated_route(block.len()));
    }
}

#[test]
fn block_compensated_route_matches_scalar_with_sidechain_group_return_and_main_limiter() {
    let (f, group, _) = grouped_sidechain_fixture();
    let revision = Arc::new(
        PreparedRevision::prepare(
            f.editor.project(),
            &f.media,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut batched = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut scalar = SessionPlayback::new(revision).unwrap();
    scalar.scratch.resident_sources.clear();
    for runtime in [&mut batched, &mut scalar] {
        runtime.set_device_metering(true);
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
    }
    // Warm up past max_latency_frames so `can_block_compensated_route` activates.
    let latency = batched
        .compensation
        .as_ref()
        .unwrap()
        .graph
        .plan
        .max_latency_frames() as usize;
    let mut warmup_a = vec![[0.0; 2]; latency + 32];
    let mut warmup_b = warmup_a.clone();
    batched.render(&mut warmup_a).unwrap();
    scalar.render(&mut warmup_b).unwrap();
    assert_eq!(warmup_a, warmup_b);
    assert!(batched.can_block_compensated_route(256));

    // Verify rollback leaves batched state exact.
    let mut rolled = [[9.0; 2]; 128];
    assert_eq!(
        batched.render_internal::<dyn MediaPages>(
            &mut rolled,
            None,
            None,
            Some(&mut RefuseTrack(group)),
            None,
        ),
        Err(SessionPlaybackError::DeviceRuntime)
    );
    assert_eq!(rolled, [[0.0; 2]; 128]);

    let render = |runtime: &mut SessionPlayback, len| {
        let mut out = vec![[0.0; 2]; len];
        let mut captured_group = out.clone();
        let mut captured_t1 = out.clone();
        let mut selection = [group.value(), f.tracks[1].value()];
        selection.sort_unstable();
        let mut observer = |signal, offset, frames: &[Frame]| {
            if signal == crate::ProjectSignal::Track(group.value()) {
                captured_group[offset..offset + frames.len()].copy_from_slice(frames);
            } else if signal == crate::ProjectSignal::Track(f.tracks[1].value()) {
                captured_t1[offset..offset + frames.len()].copy_from_slice(frames);
            }
        };
        let mut capture = crate::ProjectOutputTap::new(&selection, &mut observer).unwrap();
        runtime
            .render_internal::<dyn MediaPages>(&mut out, None, None, Some(&mut capture), None)
            .unwrap();
        (out, captured_group, captured_t1)
    };
    // Cross multiple loop boundaries with mixed block sizes.
    for size in [256, 256, 73, 512, 19, 256] {
        assert_eq!(render(&mut batched, size), render(&mut scalar, size));
    }
    // Monitor each side of the keyed/group routes across internal loop splits.
    // The device tap exposes the actual DSP slice size, even for identical PCM.
    let input: Vec<Frame> = (0..512)
        .map(|i| [i as f32 / 1024.0, -(i as f32) / 2048.0])
        .collect();
    for track in [f.tracks[0], f.tracks[1], group] {
        let monitored = |runtime: &mut SessionPlayback| {
            let mut out = vec![[0.0; 2]; input.len()];
            let mut max_slice = 0;
            runtime
                .render_with_live_track_audio(
                    &mut out,
                    LiveTrackAudio {
                        track,
                        frames: &input,
                    },
                    None,
                    Some(&mut |_, _, _, frames: &[Frame]| max_slice = max_slice.max(frames.len())),
                    None,
                    &mut hex_lattice::foreign::RefuseForeign,
                )
                .unwrap();
            (out, max_slice)
        };
        let (actual, batch_size) = monitored(&mut batched);
        let (expected, scalar_size) = monitored(&mut scalar);
        assert_eq!(actual, expected);
        assert!(batch_size > 1);
        assert_eq!(scalar_size, 1);
    }
    assert_eq!(
        batched.clocks.arrangement_frame,
        scalar.clocks.arrangement_frame
    );
    for runtime in [&mut batched, &mut scalar] {
        runtime.apply(SessionPlaybackCommand::Seek(61)).unwrap();
    }
    for size in [64, 256, 256] {
        assert_eq!(render(&mut batched, size), render(&mut scalar, size));
    }
}

#[test]
fn monitored_keyboard_blocks_match_scalar_press_and_release() {
    use crate::{
        live_keyboard_runtime::ComputerKeyboardInput,
        playback::{Playback, PlaybackCommand},
    };
    use hex_lattice_contract::NativeDeviceMetadata;
    use hex_project::Command;

    let id = std::num::NonZeroU64::MIN;
    let rack = hex_devices::drum_rack_drop::default_drum_rack_with_empty_pads(id, 60, 2).unwrap();
    let drum = hex_devices::drum_rack_drop::build_pad_instrument_state(
        &rack,
        id,
        hex_devices::wavetable::WAVETABLE_TYPE_ID,
        None,
    )
    .unwrap();
    for instrument in [
        drum,
        hex_project::default_instrument_state().unwrap(),
        hex_devices::operator_state::OPERATOR_METADATA
            .default_state()
            .unwrap(),
    ] {
        let mut f = fixture(&[&[7], &[]], 2048);
        let track = f.tracks[1];
        f.editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: instrument,
                },
            ))
            .unwrap();
        let revision = crate::signal_graph::tests::prepare(&f).unwrap();
        let run = |scalar: bool| {
            let mut playback = Playback::from_prepared(Arc::clone(&revision));
            let keys = Arc::new(ComputerKeyboardInput::default());
            playback
                .prepare_computer_keyboard(f.editor.project(), track, Arc::clone(&keys))
                .unwrap();
            playback.apply(PlaybackCommand::Play);
            playback.render(&mut [[0.0; 2]; 32]).unwrap();
            // After activation, an idle selection should leave the entire
            // callback available to effects on unrelated tracks.
            let mut idle = [[0.0; 2]; 128];
            let mut observed = false;
            let block_size = if scalar { 1 } else { idle.len() };
            for chunk in idle.chunks_mut(block_size) {
                playback
                    .render_with_node_signal_observer(
                        chunk,
                        Some(&mut |_, _, _, slice: &[Frame]| {
                            assert_eq!(slice.len(), block_size);
                            observed = true;
                        }),
                    )
                    .unwrap();
            }
            assert!(observed);
            let mut pcm = [[0.0; 2]; 514];
            for (key, frames) in [Some((60, 100, 1)), None]
                .into_iter()
                .zip(pcm.chunks_mut(257))
            {
                keys.set_key(0, key).unwrap();
                let mut max_slice = 0;
                for chunk in frames.chunks_mut(if scalar { 1 } else { 257 }) {
                    playback
                        .render_with_node_signal_observer(
                            chunk,
                            Some(&mut |_, _, _, slice: &[Frame]| {
                                max_slice = max_slice.max(slice.len())
                            }),
                        )
                        .unwrap();
                }
                assert_eq!(max_slice > 1, !scalar);
                assert!(frames.iter().flatten().any(|x| x.abs() > 1e-6));
            }
            (
                idle.map(|frame| frame.map(f32::to_bits)),
                pcm.map(|frame| frame.map(f32::to_bits)),
            )
        };
        assert_eq!(run(false), run(true));
    }
}

#[test]
fn compensated_parameter_gestures_match_scalar_pcm_and_receipts() {
    use hex_lattice::{NativeTransientOperation, NativeTransientValue};
    use hex_lattice_contract::{DeviceAutomationTarget, DeviceTypeId, HostGain};

    let (mut f, group, keyed) = grouped_sidechain_fixture();
    let ret = f.editor.project().return_tracks()[0].id();
    let hex_project::Created::Device(bus) = f
        .editor
        .execute(hex_project::Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: ret,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.utility"))
                    .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("expected a return effect")
    };
    let group_effect = f.editor.project().track(group).unwrap().devices()[0].id();
    let main = f.editor.project().main_devices()[0].id();
    let gain = HostGain::from_db(-6.0).unwrap();
    for device in [keyed, group_effect, bus, main] {
        for (target, value) in [
            (
                DeviceAutomationTarget::HostInputGain,
                NativeTransientValue::HostInputGain(gain),
            ),
            (
                DeviceAutomationTarget::HostOutputGain,
                NativeTransientValue::HostOutputGain(gain),
            ),
        ] {
            let revision = Arc::new(
                PreparedRevision::prepare_for_native_parameter_input(
                    f.editor.project(),
                    &f.media,
                    Arc::new(crate::SineTable::new()),
                    None,
                    device,
                    target,
                )
                .unwrap(),
            );
            let mut block = SessionPlayback::new(Arc::clone(&revision)).unwrap();
            let mut scalar = SessionPlayback::new(revision).unwrap();
            scalar.scratch.resident_sources.clear();
            for playback in [&mut block, &mut scalar] {
                playback.apply(SessionPlaybackCommand::Play).unwrap();
                playback.render(&mut [[0.0; 2]; 768]).unwrap();
            }
            for operation in [
                NativeTransientOperation::Set(value),
                NativeTransientOperation::Clear(target),
            ] {
                let render = |playback: &mut SessionPlayback| {
                    playback.set_native_parameter_input(operation).unwrap();
                    let mut pcm = [[0.0; 2]; 257];
                    let mut max_slice = 0;
                    playback
                        .render_with_node_signal_observer(
                            &mut pcm,
                            Some(&mut |_, _, _, frames: &[Frame]| {
                                max_slice = max_slice.max(frames.len())
                            }),
                        )
                        .unwrap();
                    let receipt = playback.take_native_parameter_application().unwrap();
                    assert_eq!(receipt.operation, operation);
                    (pcm.map(|f| f.map(f32::to_bits)), receipt, max_slice)
                };
                let (actual, receipt, width) = render(&mut block);
                let (expected, oracle_receipt, scalar_width) = render(&mut scalar);
                assert_eq!(actual, expected, "{device:?} {target:?}");
                assert_eq!(receipt, oracle_receipt);
                assert_eq!(scalar_width, 1);
                assert!(width > 1);
            }
        }
    }
}

#[test]
fn parallel_wave_executes_return_buses_behind_512_frame_pdc() {
    use crate::wave_executor::{SerialWaveExecutor, WaveClockWindow, WaveExecutor};
    use hex_lattice::NativeRuntimeChain;
    use hex_lattice_contract::{DeviceContractError, DeviceTypeId};
    use hex_project::{Command, Created};

    struct CountingWaveExecutor {
        inner: SerialWaveExecutor,
        waves: usize,
        tasks: usize,
    }
    impl WaveExecutor for CountingWaveExecutor {
        fn worker_count(&self) -> usize {
            2
        }
        fn prepare_clock(&mut self) -> Option<&mut WaveClockWindow> {
            self.inner.prepare_clock()
        }
        fn push_task(
            &mut self,
            audio: &[Frame],
            spec: crate::wave_executor::WaveSlotSpec<'_>,
        ) -> Result<usize, NativeRuntimeChain> {
            self.tasks += 1;
            self.inner.push_task(audio, spec)
        }
        fn execute_staged(&mut self) {
            self.waves += 1;
            self.inner.execute_staged();
        }
        fn reclaim_task(
            &mut self,
            slot: usize,
            audio_out: &mut [Frame],
        ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
            self.inner.reclaim_task(slot, audio_out)
        }
        fn finish_wave(&mut self) {
            self.inner.finish_wave();
        }
    }

    // Track 0 has two 6 ms lookahead limiters (>= 512 frames of PDC latency,
    // matching a VST3 bridge at 256-frame quantum) and feeds 4 independent
    // Return buses, placing all 4 Return chains in a single topological wave
    // at `input_arrival_frames >= 512 > 256`.
    let mut f = fixture(&[&[]], 2048);
    let limiter_6ms = hex_lattice_contract::NativeDeviceMetadata::patch_parameter(
        &hex_devices::limiter::DEFINITION,
        &hex_lattice_contract::NativeDeviceMetadata::default_state(
            &hex_devices::limiter::DEFINITION,
        )
        .unwrap(),
        hex_devices::limiter::parameter::LOOKAHEAD,
        hex_lattice_contract::ParameterValue::Choice(2),
    )
    .unwrap();
    for _ in 0..2 {
        f.editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: f.tracks[0],
                before: None,
                state: limiter_6ms.clone(),
            }))
            .unwrap();
    }
    for r in 0..4 {
        let Created::ReturnTrack(ret) = f
            .editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: format!("r{r}"),
            }))
            .unwrap()
        else {
            panic!("return track");
        };
        f.editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track: f.tracks[0],
                return_track: ret,
                gain: 0.25,
            }))
            .unwrap();
        f.editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: ret,
                    before: None,
                    state: crate::default_native_device_state(DeviceTypeId::from_static("hex.eq"))
                        .unwrap(),
                },
            ))
            .unwrap();
    }
    let revision = Arc::new(
        PreparedRevision::prepare(
            f.editor.project(),
            &f.media,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut parallel = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut scalar = SessionPlayback::new(revision).unwrap();
    scalar.scratch.resident_sources.clear();
    for runtime in [&mut parallel, &mut scalar] {
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
    }
    // Verify the Return devices sit behind >= 512 frames of arrival latency.
    let comp = parallel.compensation.as_ref().unwrap();
    assert_eq!(comp.graph.returns.len(), 4);
    let mut max_arrival = 0u32;
    for ret in &comp.graph.returns {
        let arrival = comp.graph.plan.nodes()[ret.devices[0]].input_arrival_frames;
        assert!(arrival >= 512, "expected arrival >= 512, got {arrival}");
        max_arrival = max_arrival.max(arrival);
    }

    let mut wave = CountingWaveExecutor {
        inner: SerialWaveExecutor::default(),
        waves: 0,
        tasks: 0,
    };
    let mut warmup_a = vec![[0.0; 2]; max_arrival as usize + 64];
    let mut warmup_b = warmup_a.clone();
    parallel
        .render_with_wave_executor(&mut warmup_a, &mut wave)
        .unwrap();
    scalar.render(&mut warmup_b).unwrap();
    assert_eq!(warmup_a, warmup_b);
    assert!(parallel.can_block_compensated_route(256));

    wave.waves = 0;
    wave.tasks = 0;
    let mut block_a = [[0.0; 2]; 256];
    let mut block_b = [[0.0; 2]; 256];
    parallel
        .render_with_wave_executor(&mut block_a, &mut wave)
        .unwrap();
    scalar.render(&mut block_b).unwrap();
    assert_eq!(block_a, block_b);
    assert!(
        wave.waves >= 1 && wave.tasks >= 4,
        "4 return buses behind 512-frame PDC must execute in a parallel wave (waves={}, tasks={})",
        wave.waves,
        wave.tasks
    );
}

#[test]
fn block_compensated_route_handles_active_audio_release_and_scalar_automation() {
    use crate::{
        BorrowedMediaPage, BorrowedScalarPage, ScalarAutomationBinding, ScalarFileIdentity,
        ScalarProjectionIdentity, ScalarSourceKey, ScalarSourceMetadata, ScalarSourceTarget,
    };
    use hex_devices::utility::parameter;
    use hex_lattice_contract::{DeviceAutomationTarget, DeviceTypeId};
    use hex_project::{Command, Created};
    use sha2::{Digest, Sha256};

    // Part A: Active clip-cut `audio_release` fade stays in block mode and matches scalar.
    {
        let mut f = fixture(&[&[16], &[]], 2048);
        let Created::Scene(scene) = f
            .editor
            .execute(Command::from(hex_project::ClipCommand::AddScene {
                name: "session".into(),
            }))
            .unwrap()
        else {
            panic!("scene");
        };
        let asset = f.editor.project().track(f.tracks[0]).unwrap().clips()[0].asset();
        f.editor
            .execute(Command::from(
                hex_project::ClipCommand::CreateSessionAudioClip {
                    track: f.tracks[0],
                    scene,
                    name: "clip".into(),
                    asset,
                    source_start: 0,
                    source_end: 2048,
                },
            ))
            .unwrap();
        let revision = crate::signal_graph::tests::prepare(&f).unwrap();
        let mut block = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        let mut scalar = SessionPlayback::new(revision).unwrap();
        scalar.scratch.resident_sources.clear();
        for runtime in [&mut block, &mut scalar] {
            runtime.apply(SessionPlaybackCommand::Play).unwrap();
            runtime
                .apply(SessionPlaybackCommand::LaunchScene {
                    scene,
                    quantization: LaunchQuantization::Immediate,
                })
                .unwrap();
        }
        let mut warm_a = [[0.0; 2]; 128];
        let mut warm_b = [[0.0; 2]; 128];
        block.render(&mut warm_a).unwrap();
        scalar.render(&mut warm_b).unwrap();
        assert_eq!(warm_a, warm_b);
        for runtime in [&mut block, &mut scalar] {
            runtime
                .apply(SessionPlaybackCommand::StopTrack {
                    track: f.tracks[0],
                    quantization: LaunchQuantization::Immediate,
                })
                .unwrap();
        }
        // Advance 1 frame so the due stop transition installs `route.audio_release`.
        let mut trig_a = [[0.0; 2]; 1];
        let mut trig_b = [[0.0; 2]; 1];
        block.render(&mut trig_a).unwrap();
        scalar.render(&mut trig_b).unwrap();
        assert_eq!(trig_a, trig_b);
        assert!(block.route_state.routes[0].audio_release.is_some());
        assert!(
            block.can_block_compensated_route(256),
            "active audio_release fade must stay eligible for block compensated routing"
        );

        let mut max_slice = 0usize;
        let mut out_a = [[0.0; 2]; 256];
        let mut out_b = [[0.0; 2]; 256];
        block
            .render_with_node_signal_observer(
                &mut out_a,
                Some(&mut |_, _, _, frames: &[Frame]| max_slice = max_slice.max(frames.len())),
            )
            .unwrap();
        scalar.render(&mut out_b).unwrap();
        assert_eq!(out_a, out_b);
        assert!(max_slice > 1, "expected block slice > 1, got {max_slice}");
        assert!(
            block.route_state.routes[0].audio_release.is_none(),
            "expired audio_release must be pruned after block render"
        );
    }

    // Part B: Recorded scalar automation stays in block mode and matches scalar.
    {
        struct ScalarPages {
            key: ScalarSourceKey,
            values: Vec<f32>,
            coverage: Vec<u64>,
        }
        impl MediaPages for ScalarPages {
            fn page(&mut self, _: crate::StreamSourceKey, _: u64) -> Option<BorrowedMediaPage<'_>> {
                None
            }
            fn request_page(&mut self, _: crate::StreamSourceKey, _: u64) {}
            fn scalar_page(
                &mut self,
                key: ScalarSourceKey,
                page_index: u64,
            ) -> Option<BorrowedScalarPage<'_>> {
                (key == self.key && page_index == 0).then_some(BorrowedScalarPage {
                    key,
                    page_index,
                    values: &self.values,
                    coverage: &self.coverage,
                })
            }
            fn request_scalar_page(&mut self, _: ScalarSourceKey, _: u64) {}
        }

        let mut f = fixture(&[&[], &[]], 4096);
        f.editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: f.tracks[0],
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.limiter"))
                    .unwrap(),
            }))
            .unwrap();
        let Created::Device(util) = f
            .editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: f.tracks[0],
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.utility"))
                    .unwrap(),
            }))
            .unwrap()
        else {
            panic!("utility device");
        };
        let target = DeviceAutomationTarget::Parameter(parameter::GAIN);
        let mut hash = Sha256::new();
        hex_project::visit_automation_projection_identity(
            f.editor.project().tempo_map(),
            &mut |bytes| hash.update(bytes),
        );
        let key = ScalarSourceKey::new(7, 1, 1).unwrap();
        let source = ScalarSourceMetadata::new(
            key,
            ScalarSourceTarget::Device {
                device: util,
                target,
            },
            48_000,
            0,
            4096,
            ScalarProjectionIdentity {
                version: hex_project::AUTOMATION_PROJECTION_VERSION,
                fingerprint: hash.finalize().into(),
            },
            ScalarFileIdentity {
                format_version: 2,
                file_bytes: 100,
                terminal_chain: [1; 32],
            },
        )
        .unwrap();
        let revision = Arc::new(
            PreparedRevision::prepare_with_scalar_automation(
                f.editor.project(),
                &f.media,
                Arc::new(crate::SineTable::new()),
                None,
                ScalarAutomationBinding {
                    device: util,
                    target,
                    source,
                },
            )
            .unwrap(),
        );
        let mut values = vec![0.5f32; 4096];
        for (i, v) in values.iter_mut().enumerate() {
            *v = (i as f32 / 4096.0).clamp(0.1, 0.9);
        }
        let coverage = vec![u64::MAX; 4096 / 64];
        let mut pages_a = ScalarPages {
            key,
            values: values.clone(),
            coverage: coverage.clone(),
        };
        let mut pages_b = ScalarPages {
            key,
            values,
            coverage,
        };
        let mut block = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        let mut scalar = SessionPlayback::new(revision).unwrap();
        scalar.scratch.resident_sources.clear();
        for runtime in [&mut block, &mut scalar] {
            runtime.apply(SessionPlaybackCommand::Play).unwrap();
        }
        let latency = block
            .compensation
            .as_ref()
            .unwrap()
            .graph
            .plan
            .max_latency_frames() as usize;
        let mut warm_a = vec![[0.0; 2]; latency + 32];
        let mut warm_b = warm_a.clone();
        block.render_with_pages(&mut warm_a, &mut pages_a).unwrap();
        scalar.render_with_pages(&mut warm_b, &mut pages_b).unwrap();
        assert_eq!(warm_a, warm_b);
        assert!(block.can_block_compensated_route(256));

        let mut max_slice = 0usize;
        let mut out_a = [[0.0; 2]; 256];
        let mut out_b = [[0.0; 2]; 256];
        block
            .render_with_pages_and_node_signal_observer(
                &mut out_a,
                &mut pages_a,
                Some(&mut |_, _, _, frames: &[Frame]| max_slice = max_slice.max(frames.len())),
            )
            .unwrap();
        scalar.render_with_pages(&mut out_b, &mut pages_b).unwrap();
        assert_eq!(out_a, out_b);
        assert!(
            max_slice > 1,
            "recorded scalar automation must stay in block mode (got max_slice={max_slice})"
        );
    }
}

#[test]
fn in_place_resident_tracks_and_zero_delay_static_sends_match_scalar_bit_for_bit() {
    use hex_lattice_contract::DeviceTypeId;
    use hex_project::{Command, Created};

    // Track 0 has a lookahead limiter (establishing PDC); track 1 has no latency,
    // so track 0's send edge to Return 0 is zero-delay (fused static send path)
    // while track 1's send edge is delayed (non-zero PDC delay path).
    let mut f = fixture(&[&[], &[]], 4096);
    f.editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: f.tracks[0],
            before: None,
            state: crate::default_native_device_state(DeviceTypeId::from_static("hex.limiter"))
                .unwrap(),
        }))
        .unwrap();
    let Created::ReturnTrack(ret) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "send-bus".into(),
        }))
        .unwrap()
    else {
        panic!("return track");
    };
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: f.tracks[0],
            return_track: ret,
            gain: 0.4,
        }))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: f.tracks[1],
            return_track: ret,
            gain: 0.35,
        }))
        .unwrap();
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: ret,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.eq"))
                    .unwrap(),
            },
        ))
        .unwrap();

    let revision = Arc::new(
        PreparedRevision::prepare(
            f.editor.project(),
            &f.media,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut block = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut scalar = SessionPlayback::new(revision).unwrap();
    scalar.scratch.resident_sources.clear();
    for runtime in [&mut block, &mut scalar] {
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
    }

    let latency = block
        .compensation
        .as_ref()
        .unwrap()
        .graph
        .plan
        .max_latency_frames() as usize;
    assert!(latency > 0, "limiter must establish positive PDC latency");
    // Outside a render transaction, fused send/main delay-add paths must still
    // reject inactive transactions rather than bypassing transaction guards.
    {
        let comp = block.compensation.as_mut().unwrap();
        let send0 = comp.graph.tracks[0].sends[0].edge;
        let send1 = comp.graph.tracks[1].sends[0].edge;
        let sample = [[0.25_f32, -0.25_f32]];
        let mut out = [[0.0_f32; 2]];
        assert!(
            comp.edge_scaled_add_block(send0, &sample, 0.5, &mut out)
                .is_err()
        );
        assert!(
            comp.edge_scaled_add_block(send1, &sample, 0.5, &mut out)
                .is_err()
        );
        assert!(comp.edge_add_block(send0, &sample, &mut out).is_err());
    }

    let mut warm_a = vec![[0.0; 2]; latency + 64];
    let mut warm_b = warm_a.clone();
    block.render(&mut warm_a).unwrap();
    scalar.render(&mut warm_b).unwrap();
    assert_eq!(warm_a, warm_b);
    assert!(block.can_block_compensated_route(256));

    // Exercise mixed block sizes through the preallocated RenderScratch,
    // in-place resident track buffer, and fused zero-delay static send path.
    for size in [17usize, 64, 128, 256, 33, 256] {
        let mut out_a = vec![[0.0; 2]; size];
        let mut out_b = vec![[0.0; 2]; size];
        let mut max_slice = 0usize;
        block
            .render_with_node_signal_observer(
                &mut out_a,
                Some(&mut |_, _, _, frames: &[Frame]| max_slice = max_slice.max(frames.len())),
            )
            .unwrap();
        scalar.render(&mut out_b).unwrap();
        assert_eq!(
            out_a
                .iter()
                .map(|f| f.map(f32::to_bits))
                .collect::<Vec<_>>(),
            out_b
                .iter()
                .map(|f| f.map(f32::to_bits))
                .collect::<Vec<_>>(),
            "block size {size} must match scalar bit-for-bit"
        );
        assert!(max_slice > 1, "expected block slice > 1 for size {size}");
        assert!(
            block.render_scratch.is_some(),
            "render_scratch must remain restored after every block"
        );
    }
}

#[test]
fn streamed_tracks_batch_in_per_frame_compensated_fallback_without_per_frame_page_lookups() {
    use crate::{
        BorrowedMediaPage, MediaPages, STREAM_PAGE_FRAMES, StreamSourceKey, StreamedSourceMetadata,
        compile::PreparedAudioSource,
    };
    use hex_lattice_contract::DeviceTypeId;
    use hex_project::{Command, Created, Editor, Project};
    use std::collections::BTreeMap;

    struct CountingPages {
        pages: BTreeMap<StreamSourceKey, Vec<Frame>>,
        page_calls: usize,
        prefetch_calls: usize,
    }
    impl MediaPages for CountingPages {
        fn page(&mut self, key: StreamSourceKey, index: u64) -> Option<BorrowedMediaPage<'_>> {
            self.page_calls += 1;
            let samples = self.pages.get(&key)?;
            let start = usize::try_from(index)
                .ok()?
                .checked_mul(STREAM_PAGE_FRAMES)?;
            (start < samples.len()).then(|| BorrowedMediaPage {
                page_index: index,
                frames: &samples[start..(start + STREAM_PAGE_FRAMES).min(samples.len())],
            })
        }
        fn request_page(&mut self, _: StreamSourceKey, _: u64) {}
        fn prefetch_page(&mut self, _: StreamSourceKey, _: u64) {
            self.prefetch_calls += 1;
        }
    }

    let rate = 48_000_u32;
    let clip_len = STREAM_PAGE_FRAMES + 512;
    let mut editor = Editor::new(Project::new(rate).unwrap(), 8).unwrap();
    let mut sources = BTreeMap::new();
    let mut page_data = BTreeMap::new();
    for track_idx in 0..2_u64 {
        let Created::Imported { asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: format!("stream-{track_idx}"),
                path: format!("stream-{track_idx}.wav").into(),
                sample_rate: rate,
                frames: clip_len as u64,
            }))
            .unwrap()
        else {
            panic!("import");
        };
        let key = StreamSourceKey::new(1, asset);
        let metadata = StreamedSourceMetadata::new(
            key,
            rate,
            rate,
            clip_len as u64,
            clip_len as u64,
            hex_project::IDENTITY_CONVERSION,
            [track_idx as u8 + 1; 32],
        )
        .unwrap();
        sources.insert(asset, PreparedAudioSource::Streamed(Arc::new(metadata)));
        let pcm: Vec<Frame> = (0..clip_len)
            .map(|i| {
                let s = (((i as f32) * 0.03 + track_idx as f32).sin()) * 0.25;
                [s, -s * 0.5]
            })
            .collect();
        page_data.insert(key, pcm);
    }
    // Insert a latency-bearing Main limiter so startup pre-roll runs through the
    // per-frame compensated fallback (`prepare_resident_sources`).
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.limiter"))
                    .unwrap(),
            },
        ))
        .unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare_with_prepared_audio_sources(
            editor.project(),
            &sources,
            1,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut batched = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut scalar = SessionPlayback::new(revision).unwrap();
    scalar.scratch.resident_sources.clear();
    batched.apply(SessionPlaybackCommand::Play).unwrap();
    scalar.apply(SessionPlaybackCommand::Play).unwrap();
    assert!(
        !batched.can_block_compensated_route(256),
        "startup pre-roll must exercise the per-frame compensated path"
    );

    let mut batched_pages = CountingPages {
        pages: page_data.clone(),
        page_calls: 0,
        prefetch_calls: 0,
    };
    let mut scalar_pages = CountingPages {
        pages: page_data,
        page_calls: 0,
        prefetch_calls: 0,
    };
    let mut out_batched = [[0.0_f32; 2]; 256];
    let mut out_scalar = [[0.0_f32; 2]; 256];
    batched
        .render_with_pages(&mut out_batched, &mut batched_pages)
        .unwrap();
    for frame in out_scalar.chunks_mut(1) {
        scalar.render_with_pages(frame, &mut scalar_pages).unwrap();
    }
    for (a, b) in out_batched.iter().zip(&out_scalar) {
        assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits));
    }
    // Two tracks across a single 256-frame window must perform ~1 lookup per track,
    // not 256 per-frame lookups per track (512).
    assert!(
        batched_pages.page_calls <= 8,
        "expected batched streamed page lookups <= 8, got {}",
        batched_pages.page_calls
    );
    assert!(
        batched_pages.prefetch_calls <= 8,
        "expected batched streamed prefetch calls <= 8, got {}",
        batched_pages.prefetch_calls
    );
    assert!(scalar_pages.page_calls >= 256);
}

#[test]
fn muted_streamed_track_with_active_fader_smoothing_reports_stream_demand() {
    use crate::{
        STREAM_PAGE_FRAMES, StreamResourceKey, StreamSourceKey, StreamedSourceMetadata,
        compile::PreparedAudioSource,
    };
    use hex_project::{Command, Created, Editor, Project};
    use std::collections::BTreeMap;

    let rate = 48_000_u32;
    let clip_len = STREAM_PAGE_FRAMES as u64;
    let mut editor = Editor::new(Project::new(rate).unwrap(), 4).unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "muted-smoothing".into(),
            path: "muted.wav".into(),
            sample_rate: rate,
            frames: clip_len,
        }))
        .unwrap()
    else {
        panic!("import");
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::Mute {
            track,
            muted: true,
        }))
        .unwrap();
    let key = StreamSourceKey::new(1, asset);
    let metadata = StreamedSourceMetadata::new(
        key,
        rate,
        rate,
        clip_len,
        clip_len,
        hex_project::IDENTITY_CONVERSION,
        [9; 32],
    )
    .unwrap();
    let sources = BTreeMap::from([(asset, PreparedAudioSource::Streamed(Arc::new(metadata)))]);
    let revision = Arc::new(
        PreparedRevision::prepare_with_prepared_audio_sources(
            editor.project(),
            &sources,
            1,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut playback = SessionPlayback::new(revision).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();

    // Settled muted track with no devices or active fader demands no stream pages.
    let mut settled = Vec::new();
    playback
        .visit_ordinary_stream_chunk(256, None, &mut |extent| {
            settled.push(extent);
            Ok(())
        })
        .unwrap();
    assert!(settled.is_empty());

    // While the track fader is smoothing (e.g. fading out to mute), inline rendering
    // still reads raw audio, so stream demand must report its page extent.
    playback.route_state.track_faders[0] =
        crate::session_playback::track_fader::TrackFader::new([1.0; 2]);
    playback.route_state.track_faders[0].retarget([0.0; 2], rate);
    assert!(playback.route_state.track_faders[0].active());
    let mut smoothing = Vec::new();
    playback
        .visit_ordinary_stream_chunk(256, None, &mut |extent| {
            smoothing.push(extent);
            Ok(())
        })
        .unwrap();
    assert!(
        smoothing
            .iter()
            .any(|extent| extent.source == StreamResourceKey::Audio(key)),
        "active fader smoothing on a muted streamed track must report stream demand"
    );
}

#[test]
fn block_compensated_route_handles_track_and_return_audio_feeds_with_parallel_waves() {
    use crate::wave_executor::{SerialWaveExecutor, WaveClockWindow, WaveExecutor};
    use hex_lattice::NativeRuntimeChain;
    use hex_lattice_contract::DeviceContractError;
    use hex_project::{Command, Created, RoutingOwner, TrackSelectionIds};

    struct CountingWaveExecutor {
        inner: SerialWaveExecutor,
        waves: usize,
        tasks: usize,
    }
    impl WaveExecutor for CountingWaveExecutor {
        fn worker_count(&self) -> usize {
            4
        }
        fn prepare_clock(&mut self) -> Option<&mut WaveClockWindow> {
            self.inner.prepare_clock()
        }
        fn push_task(
            &mut self,
            audio: &[Frame],
            spec: crate::wave_executor::WaveSlotSpec<'_>,
        ) -> Result<usize, NativeRuntimeChain> {
            self.tasks += 1;
            self.inner.push_task(audio, spec)
        }
        fn execute_staged(&mut self) {
            self.waves += 1;
            self.inner.execute_staged();
        }
        fn reclaim_task(
            &mut self,
            slot: usize,
            audio_out: &mut [Frame],
        ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
            self.inner.reclaim_task(slot, audio_out)
        }
        fn finish_wave(&mut self) {
            self.inner.finish_wave();
        }
    }

    // 6 audio tracks with mixed PDC latencies (including 2 extra Wave 0 tracks
    // with devices so Wave 0 stages >= 4 parallel tasks) plus chained
    // Track -> Track and Return -> Track audio feeds and a Group bus.
    let mut f = fixture(&[&[19], &[7], &[0], &[11], &[0], &[5], &[3], &[2]], 512);
    for (idx, audio) in f.media.values_mut().enumerate() {
        let freq = 0.04 + idx as f32 * 0.017;
        let samples = (0..512)
            .map(|i| {
                let phase = i as f32 * freq;
                [phase.sin() * 0.15, (phase * 1.13).cos() * -0.12]
            })
            .collect();
        *audio = crate::Audio::new(48_000, samples).unwrap();
    }
    // Group tracks 0 and 1.
    let Created::Track(group) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[f.tracks[0], f.tracks[1]]).unwrap(),
            name: "grp".into(),
        }))
        .unwrap()
    else {
        panic!("expected group");
    };
    // Add two Return buses with PDC latency: R0 feeds R1 and also audio-feeds Track 4.
    let Created::ReturnTrack(ret0) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "r0".into(),
        }))
        .unwrap()
    else {
        panic!("expected return 0");
    };
    let Created::ReturnTrack(ret1) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "r1".into(),
        }))
        .unwrap()
    else {
        panic!("expected return 1");
    };
    for (ret, delay) in [(ret0, 13), (ret1, 3)] {
        f.editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: ret,
                    before: None,
                    state: crate::signal_graph::tests::state(delay).unwrap(),
                },
            ))
            .unwrap();
    }
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: crate::signal_graph::tests::state(7).unwrap(),
            },
        ))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: f.tracks[1],
            return_track: ret0,
            gain: 0.5,
        }))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetReturnFeed {
            source: ret0,
            destination: ret1,
            gain: 0.35,
        }))
        .unwrap();
    // Chained Track -> Track audio feeds: Track 0 -> Track 2 -> Track 3, plus Return 0 -> Track 4.
    for (source, destination, gain) in [
        (RoutingOwner::Track(f.tracks[0]), f.tracks[2], 0.6),
        (RoutingOwner::Track(f.tracks[2]), f.tracks[3], 0.5),
        (RoutingOwner::Return(ret0), f.tracks[4], 0.4),
    ] {
        f.editor
            .execute(Command::from(hex_project::RoutingCommand::SetAudioFeed {
                source,
                destination,
                gain,
            }))
            .unwrap();
    }
    let revision = crate::signal_graph::tests::prepare(&f).unwrap();
    let mut block_serial = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut block_parallel = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut scalar = SessionPlayback::new(revision).unwrap();
    scalar.scratch.resident_sources.clear();

    // Verify pre-roll passthrough classifier excludes feed receivers even when groups exist.
    block_serial.apply(SessionPlaybackCommand::Play).unwrap();
    let mut routes = [ResidentRoute::Scalar; MAX_TRACKS];
    block_serial.classify_resident_passthrough_tracks(
        &[true; MAX_TRACKS],
        None,
        false,
        &mut routes,
    );
    for (i, track) in block_serial
        .revision
        .arrangement()
        .tracks()
        .iter()
        .enumerate()
    {
        let id = track.canonical_track_id().unwrap();
        if id == f.tracks[2] || id == f.tracks[3] || id == f.tracks[4] || id == group {
            assert!(
                routes[i] == ResidentRoute::Scalar,
                "receiver {id:?} must not passthrough"
            );
        }
    }

    for size in [17, 64, 128] {
        for runtime in [&mut block_serial, &mut block_parallel, &mut scalar] {
            runtime.apply(SessionPlaybackCommand::Stop).unwrap();
            runtime.apply(SessionPlaybackCommand::Play).unwrap();
        }
        let mut exec = CountingWaveExecutor {
            inner: SerialWaveExecutor::default(),
            waves: 0,
            tasks: 0,
        };
        let mut out_serial = [[0.0_f32; 2]; 384];
        let mut out_parallel = [[0.0_f32; 2]; 384];
        let mut out_scalar = [[0.0_f32; 2]; 384];
        for chunk in out_serial.chunks_mut(size) {
            block_serial.render(chunk).unwrap();
        }
        for chunk in out_parallel.chunks_mut(size) {
            block_parallel
                .render_with_wave_executor(chunk, &mut exec)
                .unwrap();
        }
        for frame in out_scalar.chunks_mut(1) {
            scalar.render(frame).unwrap();
        }
        assert!(
            block_serial.can_block_compensated_route(64),
            "audio_feeds graph must stay on block compensated routing after pre-roll"
        );
        assert!(
            exec.waves > 0 && exec.tasks >= 4,
            "audio_feeds graph must dispatch parallel waves (waves={}, tasks={})",
            exec.waves,
            exec.tasks
        );
        assert!(
            out_scalar.iter().any(|frame| frame[0].abs() > 0.05),
            "fixture must produce non-silent audio"
        );
        for (i, ((s, p), e)) in out_serial
            .iter()
            .zip(&out_parallel)
            .zip(&out_scalar)
            .enumerate()
        {
            assert_eq!(
                s.map(f32::to_bits),
                e.map(f32::to_bits),
                "serial block mismatch at frame {i} (size={size})"
            );
            assert_eq!(
                p.map(f32::to_bits),
                e.map(f32::to_bits),
                "parallel block mismatch at frame {i} (size={size})"
            );
        }
    }
}

#[test]
fn block_compensated_route_handles_custom_track_outputs_bit_exact_with_capture() {
    use crate::session_playback::capture::{OutputCapture, OutputCaptureId};
    use hex_project::{Command, Created, RoutingOwner, TrackOutputDestination};

    let mut f = fixture(&[&[13], &[5], &[9], &[], &[]], 512);
    for (idx, audio) in f.media.values_mut().enumerate() {
        let freq = 0.05 + idx as f32 * 0.023;
        let samples = (0..512)
            .map(|i| {
                let phase = i as f32 * freq;
                [phase.sin() * 0.18, (phase * 0.87).cos() * -0.14]
            })
            .collect();
        *audio = crate::Audio::new(48_000, samples).unwrap();
    }
    let Created::ReturnTrack(ret0) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "r0".into(),
        }))
        .unwrap()
    else {
        panic!("expected return 0");
    };
    let Created::ReturnTrack(ret1) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "r1".into(),
        }))
        .unwrap()
    else {
        panic!("expected return 1");
    };
    for (ret, delay) in [(ret0, 7), (ret1, 4)] {
        f.editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: ret,
                    before: None,
                    state: crate::signal_graph::tests::state(delay).unwrap(),
                },
            ))
            .unwrap();
    }
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: crate::signal_graph::tests::state(6).unwrap(),
            },
        ))
        .unwrap();
    // Track 0 -> Track 1 (TrackOutput::Track)
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetTrackOutput {
            track: f.tracks[0],
            destination: TrackOutputDestination::Track(f.tracks[1]),
        }))
        .unwrap();
    // Track 2 -> Return 0 (TrackOutput::Return, first writer to ret0) + send to ret0
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetTrackOutput {
            track: f.tracks[2],
            destination: TrackOutputDestination::Return(ret0),
        }))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: f.tracks[2],
            return_track: ret0,
            gain: 0.25,
        }))
        .unwrap();
    // Track 3 -> SendsOnly + send to ret1 + audio_feed to Track 4
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetTrackOutput {
            track: f.tracks[3],
            destination: TrackOutputDestination::SendsOnly,
        }))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: f.tracks[3],
            return_track: ret1,
            gain: 0.7,
        }))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetAudioFeed {
            source: RoutingOwner::Track(f.tracks[3]),
            destination: f.tracks[4],
            gain: 0.45,
        }))
        .unwrap();

    let revision = crate::signal_graph::tests::prepare(&f).unwrap();
    let mut block = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut scalar = SessionPlayback::new(revision).unwrap();
    scalar.scratch.resident_sources.clear();

    let capture_ids = [
        OutputCaptureId::Track(f.tracks[0]),
        OutputCaptureId::Track(f.tracks[1]),
        OutputCaptureId::Track(f.tracks[2]),
        OutputCaptureId::Track(f.tracks[3]),
        OutputCaptureId::Track(f.tracks[4]),
        OutputCaptureId::Return(ret0),
        OutputCaptureId::Return(ret1),
    ];

    for size in [13, 64, 128] {
        for runtime in [&mut block, &mut scalar] {
            runtime.apply(SessionPlaybackCommand::Stop).unwrap();
            runtime.apply(SessionPlaybackCommand::Play).unwrap();
        }
        let block_plan = block.output_capture_plan(&capture_ids, size).unwrap();
        let scalar_plan = scalar.output_capture_plan(&capture_ids, 1).unwrap();
        let total = 256;
        let mut out_block = vec![[0.0_f32; 2]; total];
        let mut out_scalar = vec![[0.0_f32; 2]; total];
        let mut cap_block = vec![vec![[0.0_f32; 2]; total]; capture_ids.len()];
        let mut cap_scalar = vec![vec![[0.0_f32; 2]; total]; capture_ids.len()];

        let mut offset = 0;
        while offset < total {
            let chunk = size.min(total - offset);
            let mut bufs: Vec<Vec<Frame>> = vec![vec![[0.0; 2]; chunk]; capture_ids.len()];
            {
                let mut slices: Vec<&mut [Frame]> =
                    bufs.iter_mut().map(|v| v.as_mut_slice()).collect();
                let mut cap = OutputCapture::new(&block_plan, &mut slices);
                block
                    .render_with_capture(&mut out_block[offset..offset + chunk], &mut cap)
                    .unwrap();
                assert_eq!(cap.valid_frames(), chunk);
            }
            for (dst, src) in cap_block.iter_mut().zip(&bufs) {
                dst[offset..offset + chunk].copy_from_slice(src);
            }
            offset += chunk;
        }
        for i in 0..total {
            let mut bufs: Vec<[Frame; 1]> = vec![[[0.0; 2]]; capture_ids.len()];
            {
                let mut slices: Vec<&mut [Frame]> =
                    bufs.iter_mut().map(|v| v.as_mut_slice()).collect();
                let mut cap = OutputCapture::new(&scalar_plan, &mut slices);
                scalar
                    .render_with_capture(&mut out_scalar[i..i + 1], &mut cap)
                    .unwrap();
                assert_eq!(cap.valid_frames(), 1);
            }
            for (dst, src) in cap_scalar.iter_mut().zip(&bufs) {
                dst[i] = src[0];
            }
        }
        assert!(
            block.can_block_compensated_route(64),
            "custom TrackOutput graph must stay on block compensated routing after pre-roll"
        );
        assert!(out_scalar.iter().any(|frame| frame[0].abs() > 0.05));
        for i in 0..total {
            assert_eq!(
                out_block[i].map(f32::to_bits),
                out_scalar[i].map(f32::to_bits),
                "main mismatch at frame {i} (size={size})"
            );
            for (c, id) in capture_ids.iter().enumerate() {
                assert_eq!(
                    cap_block[c][i].map(f32::to_bits),
                    cap_scalar[c][i].map(f32::to_bits),
                    "capture {id:?} mismatch at frame {i} (size={size})"
                );
            }
        }
    }
}
