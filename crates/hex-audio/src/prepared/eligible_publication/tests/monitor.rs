//! A real file page, scene cut and a concurrently monitored input. This
//! measures the physical callback bridge with a synthetic mono interface.
use super::*;
use crate::native_callback_owner::{NativeRetirement, reserve_native};
use crate::spectrum_worker::{SpectrumTargetId, spawn_native_spectrum_worker};
use hex_devices::utility::{UTILITY_DEFINITION, parameter::INVERT_LEFT};
use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
use hex_project::{ClipCommand, Created, Editor, TrackCommand};

// Keep adjacent samples and callback starts distinct around a scene cut.
fn signal(frame: usize, level: f32) -> f32 {
    level * ((frame % 127 + 1) as f32 / 128.)
}

#[test]
fn streamed_scene_keeps_monitored_input_through_return_and_main_with_passive_meters() {
    let _serial = serial();
    let dry = run(0.0, Incident::None);
    let live = run(0.25, Incident::None);
    assert_eq!(dry.len(), live.len());
    assert!(dry[2700][0] < 0. && dry[3100][0] > 0.);
    for (i, (a, b)) in dry.iter().zip(&live).enumerate() {
        // Direct plus a half-level send into a quarter-level return.
        // The Main processor inverts only the left channel.
        let contribution = signal(i, 0.25) * 1.125;
        let expected = [a[0] - contribution, a[1] + contribution];
        assert!(
            (b[0] - expected[0]).abs() < 1e-6 && (b[1] - expected[1]).abs() < 1e-6,
            "monitor offset {i}, dry {a:?}, result {b:?}, expected {expected:?}"
        );
    }
}

#[cfg(feature = "stream-test-support")]
#[test]
fn a_late_scene_keeps_the_playing_route_and_monitor_on_the_recording_clock() {
    let _serial = serial();
    let dry = run(0., Incident::Late);
    let live = run(0.25, Incident::Late);
    assert_eq!(dry.len(), live.len());
    for (i, (a, b)) in dry.iter().zip(&live).enumerate() {
        let contribution = signal(i, 0.25) * 1.125;
        assert!(
            a == &dry[0] && a[0] < 0. && a[1] > 0.,
            "backing dropped at {i}: {a:?}"
        );
        assert!(
            (b[0] - a[0] + contribution).abs() < 1e-6 && (b[1] - a[1] - contribution).abs() < 1e-6,
            "monitor offset {i}, dry {a:?}, result {b:?}"
        );
    }
}

#[derive(PartialEq, Eq)]
enum Incident {
    None,
    Late,
    Disconnect,
}

const DISCONNECT: usize = 45;

#[test]
fn input_failure_at_a_scene_cut_removes_only_the_monitored_signal() {
    let _serial = serial();
    let dry = run(0., Incident::None);
    let live = run(0.25, Incident::Disconnect);
    let cut = DISCONNECT * 64;
    assert_ne!(dry[cut - 1], live[cut - 1]);
    assert_eq!(&dry[cut..], &live[cut..]);
    assert!(dry[cut][0] < 0. && dry[3100][0] > 0.);
}

fn run(level: f32, incident: Incident) -> Vec<Frame> {
    let late = incident == Incident::Late;
    let disconnect = incident == Incident::Disconnect;
    use crate::prepared::input_monitor::MonitorStatus;
    let frames = if late { 16_384 } else { 4096 };
    let answer = if late { 12_288 } else { 3200 };
    let mut editor = Editor::new(readiness::project_with_frames(frames), 16).unwrap();
    let backing = editor.project().tracks()[0].id();
    let asset = editor.project().assets().next().unwrap().id();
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
                name: "answer".into(),
                asset,
                source_start: answer,
                source_end: frames,
            }
            .into(),
        )
        .unwrap();
    let Created::Track(track) = editor
        .execute(
            TrackCommand::AddTrack {
                name: "input".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("track")
    };
    if late {
        // This cell is already resident on the active page. It must not
        // change its route independently of its unavailable scene mate.
        editor
            .execute(
                ClipCommand::CreateSessionAudioClip {
                    track,
                    scene,
                    name: "warm".into(),
                    asset,
                    source_start: 0,
                    source_end: 4096,
                }
                .into(),
            )
            .unwrap();
    }
    let Created::ReturnTrack(bus) = editor
        .execute(
            TrackCommand::AddReturnTrackWithGain {
                name: "room".into(),
                gain: 0.25,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("return")
    };
    editor
        .execute(
            TrackCommand::SetReturnSend {
                track,
                return_track: bus,
                gain: 0.5,
            }
            .into(),
        )
        .unwrap();
    let state = UTILITY_DEFINITION
        .patch_parameter(
            &UTILITY_DEFINITION.default_state().unwrap(),
            INVERT_LEFT,
            ParameterValue::Bool(true),
        )
        .unwrap();
    editor
        .execute(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            }
            .into(),
        )
        .unwrap();
    let project = editor.project();
    let wav = stream_fixture::Wav::with_samples(frames as u32, |i| {
        if u64::from(i) < answer { 4096 } else { -4096 }
    });
    let definition = wav.definition(asset, 11);
    let metadata = definition.metadata.clone();
    let graph = ordinary::compile(project, metadata.clone(), &Default::default());
    let (capture, reader, reaper) = spawn_native_spectrum_worker(SpectrumStamp {
        target: SpectrumTargetId(0),
        generation: 0,
        sample_rate_hz: 48_000,
        applied_revision: 0,
    })
    .unwrap();
    let (mut control, callback) = channel_with_spectrum(48_000, Some(capture)).unwrap();
    let (mut data, errors, terminals) = reserve_native(callback, Arc::clone(&control.status));
    let mut retirement = NativeRetirement::new(terminals, control.native_candidate_root());
    control.enable_native_custody().unwrap();
    control
        .configure_device_resource_publication_on_control(ordinary::resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            3,
            4096,
        )
        .unwrap();
    let config = hex_stream::StreamConfig::with_pool_pages(4);
    let reservation = hex_stream::StreamReadinessReservation {
        extents_per_role: 3,
    };
    #[cfg(feature = "stream-test-support")]
    let mut held = None;
    let domain = match late {
        #[cfg(feature = "stream-test-support")]
        true => {
            let (gate, entered, release) =
                hex_stream::test_support::PageGate::new(hex_stream::PageKey {
                    source: metadata.key(),
                    page_index: 3,
                });
            held = Some((entered, release));
            control.begin_audio_candidate_domain_preparation_with_gate(
                config,
                vec![definition],
                reservation,
                gate,
            )
        }
        _ => {
            control.begin_audio_candidate_domain_preparation(config, vec![definition], reservation)
        }
    }
    .unwrap();
    let deadline = Instant::now() + std::time::Duration::from_secs(3);
    while control
        .poll_audio_candidate_domain_preparation(domain)
        .unwrap()
        != crate::AudioCandidateDomainPreparationProgress::Ready
    {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let revision = control
        .publish_with_admission_and_source_on_control(
            graph,
            PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 3,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("publish stream"));
    control.command(PlaybackCommand::Play).unwrap();
    let mut output = [[0.; 2]; 64];
    while !control.status.playing.load(Acquire) {
        ordinary::measured_render(&mut data, &mut output);
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(control.status.performance_frame.load(Acquire), 64);
    let source = control.status.recording_source().unwrap();
    let mut clock = control.sample_recording.start_bound(source).unwrap();
    assert!(clock.ready());
    let (mut input, stream) = crate::input_capture::test_monitor_source();
    let priming: [f32; 512] = std::array::from_fn(|frame| signal(frame, level));
    assert_eq!(input.submit(&priming), 2);
    assert!(
        control
            .input_monitor
            .publish(stream, source, hex_engine::OutputCaptureId::Track(track))
            .is_ok()
    );
    let launch = hex_engine::SessionPlaybackCommand::LaunchScene {
        scene,
        quantization: hex_engine::LaunchQuantization::ThirtySecond,
    };
    let ticket = control
        .action_with_ticket(if late && level > 0. {
            hex_engine::PlaybackAction::LaunchAndPlay(launch)
        } else {
            hex_engine::PlaybackAction::Session(launch)
        })
        .unwrap();
    let mut heard = Vec::new();
    for i in 0..52 {
        #[cfg(feature = "stream-test-support")]
        if i == 38
            && let Some((entered, _)) = &held
        {
            entered
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("incoming page was never requested");
            assert_eq!(
                control.status.stream_scheduled_command.load(Acquire),
                ticket
            );
        }
        if disconnect && i == DISCONNECT as u64 {
            input.disconnect();
        }
        if i == 8 {
            control
                .status
                .project_spectrum
                .select(&[track.value()], 7, revision, 48_000)
                .unwrap();
        }
        if i == 49 {
            control.status.project_spectrum.clear().unwrap();
        }
        ordinary::measured_render(&mut data, &mut output);
        let counts = allocation_counter::measure(|| {
            data.owner_mut()
                .unwrap()
                .run(|callback, _| callback.finish_sample_recording(true));
        });
        assert_eq!((counts.count_total, counts.count_current), (0, 0));
        let mut timed = 0;
        assert_eq!(
            clock.drain_with_output_clock(|frames, _, _, timing, _| {
                assert_eq!(frames, 64);
                for span in timing {
                    assert_eq!(span.timeline_start, 64 * (i + 1) + timed);
                    timed += span.take_end - span.take_start;
                }
            }),
            None
        );
        assert_eq!(timed, 64, "recording clock lost at block {i}");
        assert_eq!(
            control.input_monitor.status(),
            if disconnect && i >= DISCONNECT as u64 {
                MonitorStatus::InputEnded
            } else {
                MonitorStatus::Running
            },
            "block {i}"
        );
        assert_eq!(control.status.performance_frame.load(Acquire), 64 * (i + 2));
        heard.extend_from_slice(&output);
        let next: [f32; 64] =
            std::array::from_fn(|frame| signal(512 + i as usize * 64 + frame, level));
        if !disconnect || i < DISCONNECT as u64 {
            assert_eq!(input.submit(&next), 1);
        }
    }
    assert_eq!(control.status.consumed_command.load(Acquire), ticket);
    if late {
        assert_eq!(control.status.stream_activated_command.load(Acquire), 0);
        assert_eq!(
            control.status.stream_invalidated_schedule.load(Acquire),
            ticket
        );
        assert_eq!(control.status.stream_starved_callbacks.load(Acquire), 0);
        assert_eq!(
            control.status.rejected_action(),
            Some((
                ticket,
                hex_engine::PlaybackActionRejection::StreamPagesNotReady
            ))
        );
    } else {
        assert_eq!(control.status.rejected_action(), None);
    }
    let mut cut = false;
    let drain = control.drain_session_route_transitions(|e| {
        assert!(
            !late,
            "partial scene activation on {:?}",
            e.transition.track
        );
        cut |= e.transition.track == backing
            && e.transition.scene == Some(scene)
            && e.transition.performance_frame == 3000;
    });
    assert_eq!(cut, !late);
    assert!(!drain.overflowed);
    #[cfg(feature = "stream-test-support")]
    if level > 0.
        && let Some((_, release)) = held.take()
    {
        release.send(()).unwrap();
    }
    control.sample_recording.stop();
    ordinary::measured_render(&mut data, &mut output);
    assert_eq!(
        clock.drain(|_, _, _| panic!("late recording packet")),
        Some(crate::sample_recording::End::Stopped)
    );
    control.reclaim();
    // Withdraw the edit after its source was prepared. The old graph and
    // input must survive the refused replacement without a second prime.
    let fence = control
        .request_live_arrangement_edit_fence(7, revision)
        .unwrap();
    for _ in 0..2 {
        if !disconnect {
            assert_eq!(input.submit(&[level; 64]), 1);
        }
        ordinary::measured_render(&mut data, &mut output);
    }
    assert_eq!(control.arrangement_edit_playing(fence), Some(true));
    let mut candidate = ordinary::compile(project, metadata, &Default::default());
    assert!(candidate.request_live_restart());
    let rejected = control
        .publish_with_admission_and_source_on_control(
            candidate,
            PublicationPolicy::InheritUnderArrangement(fence),
            hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 4,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control.release_stopped_edit_fence(fence);
    if !disconnect {
        assert_eq!(input.submit(&[level; 64]), 1);
    }
    ordinary::measured_render(&mut data, &mut output);
    assert_eq!(
        control.status.rejected_revision().map(|(id, _)| id),
        Some(rejected)
    );
    assert_eq!(control.status.recording_source(), Some(source));
    assert_eq!(
        control.input_monitor.status(),
        if disconnect {
            MonitorStatus::InputEnded
        } else {
            MonitorStatus::Running
        }
    );
    assert_eq!(control.status.performance_frame.load(Acquire), 64 * 57);
    assert!(output.iter().all(|frame| frame[0] != 0.0));
    if late {
        let drain = control.drain_session_route_transitions(|_| panic!("stale scene activated"));
        assert!(!drain.overflowed);
        assert_eq!(control.status.stream_activated_command.load(Acquire), 0);
    }
    control.input_monitor.stop();
    control.stop();
    if late {
        ordinary::measured_render(&mut data, &mut output);
        assert!(!control.status.playing.load(Acquire));
        #[cfg(feature = "stream-test-support")]
        if let Some((_, release)) = held {
            release.send(()).unwrap();
        }
    }
    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    loop {
        ordinary::measured_render(&mut data, &mut output);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    drop((data, errors, control, reader));
    finish(&mut retirement);
    reaper.shutdown_and_join().unwrap();
    heard
}
