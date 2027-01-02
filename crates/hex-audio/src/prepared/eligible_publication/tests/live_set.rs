//! Record and change rows against an independently timed, known stereo mix.
use super::*;
use crate::native_callback_owner::{NativeRetirement, reserve_native};
use hex_devices::utility::{UTILITY_DEFINITION, parameter::INVERT_LEFT};
use hex_engine::{
    LaunchQuantization, SessionPlaybackCommand, compile::PreparedAudioSource,
    native_device_resources::PreparedDeviceResources,
};
use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
use hex_project::{ClipCommand, Created, Editor, Project, SceneId, TrackCommand, TrackId};
use std::collections::{BTreeMap, BTreeSet};

struct Set {
    wav: stream_fixture::Wav,
    source: hex_stream::SourceDefinition,
    project: Project,
    scenes: [SceneId; 2],
    backing: BTreeSet<TrackId>,
    keys: TrackId,
    print: TrackId,
    monitor: TrackId,
    sources: BTreeMap<hex_project::AssetId, PreparedAudioSource>,
    resources: PreparedDeviceResources,
}

fn native_keys(editor: &mut Editor) -> TrackId {
    let Created::Track(keys) = editor
        .execute(
            TrackCommand::InsertTrackWithDevice {
                name: "keys".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("keys")
    };
    keys
}

fn mix(rate: u32, instrument: impl FnOnce(&mut Editor) -> TrackId) -> Set {
    let mut editor = Editor::new(Project::new(rate).unwrap(), 1).unwrap();
    let scenes = ["low", "high"].map(|name| {
        let Created::Scene(scene) = editor
            .execute(ClipCommand::AddScene { name: name.into() }.into())
            .unwrap()
        else {
            panic!("scene")
        };
        scene
    });
    let wav = stream_fixture::Wav::with_rate_and_samples(4096, rate, |_| 2048);
    let mut sources = BTreeMap::new();
    let mut stream = None;
    let mut backing = Vec::new();
    for index in 0..21 {
        let frames = if index == 0 { 4096 } else { 8192 };
        let Created::Imported { asset, track, .. } = editor
            .execute(
                ClipCommand::ImportAudioTrack {
                    name: format!("bed {index}"),
                    path: format!("bed-{index}.wav").into(),
                    sample_rate: rate,
                    frames,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("bed")
        };
        backing.push(track);
        let source = if index == 0 {
            let file = wav.definition_at_rate(asset, 11, rate);
            let meta = file.metadata.clone();
            stream = Some(file);
            PreparedAudioSource::Streamed(Arc::new(meta))
        } else {
            let mut pcm = vec![[1. / 256., 1. / 512.]; 8192];
            pcm[4096..].fill([1. / 512., 1. / 256.]);
            PreparedAudioSource::Resident(hex_engine::Audio::new(rate, pcm).unwrap())
        };
        sources.insert(asset, source);
        for scene in scenes {
            let start = if index > 0 && scene == scenes[1] {
                4096
            } else {
                0
            };
            editor
                .execute(
                    ClipCommand::CreateSessionAudioClip {
                        track,
                        scene,
                        name: format!("loop {index}"),
                        asset,
                        source_start: start,
                        source_end: start + 4096,
                    }
                    .into(),
                )
                .unwrap();
        }
    }
    for (tracks, gain) in [(&backing[1..11], 0.5), (&backing[11..], 0.25)] {
        let Created::Track(track) = editor
            .execute(
                TrackCommand::GroupTracks {
                    tracks: hex_project::TrackSelectionIds::new(tracks).unwrap(),
                    name: "section".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("group")
        };
        editor
            .execute(TrackCommand::Gain { track, gain }.into())
            .unwrap();
    }
    let keys = instrument(&mut editor);
    let [print, monitor] = ["print", "input"].map(|name| {
        let Created::Track(track) = editor
            .execute(TrackCommand::AddTrack { name: name.into() }.into())
            .unwrap()
        else {
            panic!("track")
        };
        track
    });
    editor
        .execute(
            hex_project::RoutingCommand::AssignTrackAudioInput {
                destination: print,
                source: Some(hex_project::RoutingOwner::Track(keys)),
            }
            .into(),
        )
        .unwrap();
    for (track, gain) in [(monitor, 0.25), (backing[0], 0.5)] {
        let Created::ReturnTrack(return_track) = editor
            .execute(
                TrackCommand::AddReturnTrackWithGain {
                    name: "room".into(),
                    gain,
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
                    return_track,
                    gain: 0.5,
                }
                .into(),
            )
            .unwrap();
    }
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
    let project = editor.project().clone();
    assert_eq!(project.tracks().len(), 26);
    let cancel = AtomicBool::new(false);
    let resources = PreparedDeviceResources::prepare_on_control(
        &Default::default(),
        &project,
        1_000_000,
        &cancel,
    )
    .unwrap();
    Set {
        wav,
        source: stream.unwrap(),
        project,
        scenes,
        backing: backing.into_iter().collect(),
        keys,
        print,
        monitor,
        sources,
        resources,
    }
}
// At 120 beats per minute there are exactly 16 grid lines per second.
// Compute from the absolute index; a 44.1 kHz cell spans 2756.25 frames.
fn line(rate: u32, index: u64) -> u64 {
    (u64::from(rate) * index + 8) / 16
}

fn bed(high: bool) -> Frame {
    let common = 1.25 / 16.;
    let [a, b] = if high {
        [1. / 512., 1. / 256.]
    } else {
        [1. / 256., 1. / 512.]
    };
    [-(common + 7.5 * a), common + 7.5 * b]
}

fn reference(rate: u32, active: u64, frame: u64) -> Frame {
    // Ten lanes at half gain and ten at quarter gain alternate stereo levels.
    // The verified file has a half-gain send into a half-gain return.
    // The input has a second half-gain send into a quarter-gain return.
    let [mut left, mut right] = bed(active % 2 == 1);
    // Session replacement preserves the previous clip's short declick tail.
    // It never duplicates the live input or the whole preceding loop.
    if active >= 2 {
        let duration = (u64::from(rate) * 128 + 24_000) / 48_000;
        let age = frame - line(rate, active);
        let release = duration.saturating_sub(age) as f32 / duration as f32;
        let prior = bed(active.is_multiple_of(2));
        left += prior[0] * release;
        right += prior[1] * release;
    }
    if active == 0 {
        [left, right]
    } else {
        [left - 1.125 / 32., right + 1.125 / 64.]
    }
}

mod deadline;
use deadline::{Timer, report};

use crate::input_capture::{SceneInput, SceneInterface};
use crate::midi_recording::{Receipt, Target};
use hex_engine::midi_capture::{
    MidiCaptureBinding, MidiCaptureEvent, MidiCaptureRoute, replay::Replay,
};

fn arm(
    control: &mut Control,
    input: &hex_live_input::ComputerKeyboardInput,
    project: &Project,
    [keys, print, monitor]: [TrackId; 3],
    scene: SceneId,
    rate: u32,
) -> (SceneInterface, SceneInput) {
    use hex_engine::OutputCaptureId::Track;
    let origin = control.status.recording_source().unwrap();
    let target = Target {
        capture: MidiCaptureBinding {
            take_id: 1,
            track: keys,
            device: project.track(keys).unwrap().instrument().unwrap().id(),
            sample_rate: rate,
            output_epoch: input.output_epoch_on_control().unwrap(),
            keys: input.begin_ordered_keys_on_control().unwrap(),
            hardware: None,
            first_frame: control.status.performance_frame.load(Acquire),
            end_frame: u64::from(rate),
            loop_region: None,
            route: MidiCaptureRoute::SessionCell { clock_anchor: None },
        },
        project_generation: origin.context.project_generation,
        canonical_revision: origin.context.editor_revision,
        audio_revision: origin.audio_revision,
        output_identity: origin.output_identity,
        transport_epoch: control.status.transport_epoch.load(Acquire),
    };
    let mut reader = control
        .sample_recording
        .start_bound_input(origin, Track(print), &[(Track(keys), 1.)])
        .unwrap();
    let replay = Replay::prepare(
        hex_project::TempoMap::constant(rate, hex_project::Tempo::DEFAULT).unwrap(),
        None,
        hex_project::ResolvedInputGrid::off(),
    )
    .unwrap();
    let (interface, stream) = SceneInterface::prepare(rate);
    reader.monitor_scene_input(monitor.value(), stream).unwrap();
    let cells = control
        .sample_recording
        .prepare_scene(
            scene.value(),
            LaunchQuantization::ThirtySecond,
            target.transport_epoch,
            Some((target, replay)),
            &mut reader,
            &[monitor.value()],
        )
        .unwrap();
    assert_eq!(cells.len(), 3);
    control.midi_recording.begin(target).unwrap();
    interface.start(reader)
}

fn verify_take(control: &mut Control, rate: u32, on: u64, off: u64, pitch: u8, printed: &[Frame]) {
    let receipts: Vec<_> = std::iter::from_fn(|| control.midi_recording.try_receipt()).collect();
    let [
        Receipt::Armed { clock: start, .. },
        Receipt::Note {
            note: first,
            content_frame: a,
            ..
        },
        Receipt::Note {
            note: last,
            content_frame: b,
            ..
        },
        Receipt::Finished {
            clock: Some(end), ..
        },
    ] = receipts.as_slice()
    else {
        panic!("unmatched take: {receipts:?}")
    };
    assert_eq!(start.performance_frame, line(rate, 1));
    assert_eq!(end.performance_frame, line(rate, 5));
    assert_eq!((*a, *b), (on, off));
    assert_eq!(
        first.event,
        MidiCaptureEvent::On {
            pitch,
            velocity: 120
        }
    );
    assert!(matches!(last.event, MidiCaptureEvent::Off));
    assert_eq!(printed.len() as u64, line(rate, 5) - line(rate, 1));
    let offset = (on - line(rate, 1)) as usize;
    assert!(printed[..offset].iter().flatten().all(|v| *v == 0.));
    assert!(
        printed[offset..offset + 64]
            .iter()
            .flatten()
            .any(|v| v.abs() > 0.001)
    );
    assert!(
        printed[printed.len() - 128..]
            .iter()
            .flatten()
            .all(|v| v.abs() < 1e-6)
    );
}

fn play(rate: u32, quantum: usize, changes: u64) -> usize {
    play_mix(rate, quantum, changes, false)
}

fn play_mix(rate: u32, quantum: usize, changes: u64, paced: bool) -> usize {
    let mut consumer = paced.then(|| deadline::Consumer::new(rate, quantum));
    let _serial = serial();
    let Set {
        wav: _file,
        source,
        project,
        scenes,
        backing,
        keys,
        print,
        monitor,
        sources,
        resources,
    } = mix(rate, native_keys);
    let ready =
        hex_engine::PreparedRevision::prepare_with_prepared_audio_sources_and_device_resources(
            &project,
            &sources,
            11,
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(hex_devices::SineTable::new()),
                previous_session: None,
                transforms: &Default::default(),
                resources: &resources,
                max_scan_frames: 100_000,
                cancel: &AtomicBool::new(false),
            },
        )
        .unwrap();
    let mut graph =
        Playback::try_from_prepared_with_device_resources(Arc::new(ready), &resources).unwrap();

    let (mut control, callback) = channel(rate).unwrap();
    let (mut data, errors, terminals) = reserve_native(callback, Arc::clone(&control.status));
    let mut retirement = NativeRetirement::new(terminals, control.native_candidate_root());
    control.enable_native_custody().unwrap();
    control
        .configure_device_resource_publication_on_control(ordinary::resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 32 * 1024 * 1024,
                max_construction_peak_data_bytes: 32 * 1024 * 1024,
            },
            3,
            4096,
        )
        .unwrap();
    let token = control
        .begin_audio_candidate_domain_preparation(
            hex_stream::StreamConfig::with_pool_pages(4),
            vec![source],
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .unwrap();
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while control
        .poll_audio_candidate_domain_preparation(token)
        .unwrap()
        != crate::AudioCandidateDomainPreparationProgress::Ready
    {
        assert!(Instant::now() < deadline, "catalog readiness");
        std::thread::yield_now();
    }
    let input = Arc::new(
        control
            .new_computer_keyboard_input_on_control()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    graph
        .prepare_computer_keyboard(&project, keys, Arc::clone(&input))
        .unwrap();
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 3,
    };
    control
        .publish_with_admission_and_source_on_control(
            graph,
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("mixed publication"));
    control.command(PlaybackCommand::Play).unwrap();
    let mut block = [[0.; 2]; 128];
    let out = &mut block[..quantum];
    while !control.status.playing.load(Acquire) {
        ordinary::measured_render(&mut data, out);
        assert!(Instant::now() < deadline, "playback did not start");
        std::thread::yield_now();
    }
    let mut at = quantum as u64;
    assert_eq!(control.status.performance_frame.load(Acquire), at);
    let (mut interface, mut take) = arm(
        &mut control,
        &input,
        &project,
        [keys, print, monitor],
        scenes[1],
        rate,
    );
    // The device is two 256-frame packets ahead so the monitor can prime.
    interface.submit(at, 256);
    interface.submit(at + 256, 256);
    let mut printed = vec![[0.; 2]; (line(rate, 5) - line(rate, 1)) as usize];
    let mut copied = 0;
    let mut released = false;
    let mut ended = false;
    let mut punch = BTreeSet::new();
    let on = (line(rate, 1) + 1).div_ceil(quantum as u64) * quantum as u64;
    let off = on + quantum as u64 * 2;
    let mut seen = BTreeSet::new();
    let mut samples = Vec::with_capacity(line(rate, changes) as usize / quantum + 1);
    let reserved = observed_usage(&control);
    assert_eq!(reserved.occupied_domains, 1);
    let mut peak_routes = 0;
    let mut output_peak = 0;
    for index in 1..=changes {
        if index == 5 {
            control
                .sample_recording
                .queue_console(LaunchQuantization::ThirtySecond)
                .unwrap();
        }
        let scene = scenes[index as usize % 2];
        let ticket = control
            .action_with_ticket(hex_engine::PlaybackAction::Session(
                SessionPlaybackCommand::LaunchScene {
                    scene,
                    quantization: LaunchQuantization::ThirtySecond,
                },
            ))
            .unwrap();
        let boundary = line(rate, index);
        seen.clear();
        while at <= boundary {
            if at == on {
                input.set_key(0, Some((67, 120, 1))).unwrap();
            }
            if at == off {
                input.set_key(0, None).unwrap();
            }
            let clock = interface.clock(at);
            if let Some(c) = &mut consumer {
                c.next();
            }
            let mut timer = Timer::begin(at);
            let counts = allocation_counter::measure(|| {
                data.owner_mut().unwrap().run(|callback, _| {
                    callback.begin_block();
                    timer.begun = timer.start.elapsed().as_nanos();
                    callback.render(out).unwrap();
                    timer.rendered = timer.start.elapsed().as_nanos();
                    callback.set_sample_recording_output_clock(Some(clock));
                    callback.finish_sample_recording(true);
                    callback.finish_midi_recording_quantum(true);
                })
            });
            if let Some(c) = &mut consumer {
                c.delivered(timer.start);
            }
            samples.push(timer.finish());
            assert_eq!(
                (
                    counts.count_total,
                    counts.count_current,
                    counts.bytes_total,
                    counts.bytes_current
                ),
                (0, 0, 0, 0)
            );
            if !ended {
                if !released {
                    interface.submit(at + 512, quantum);
                }
                output_peak = output_peak.max(take.output.queued_packets());
                if let Some(frames) = take.poll_on_worker().expect("aligned input") {
                    assert_eq!(frames, printed.len() as u64);
                    ended = true;
                }
                if !released && take.confirmed_frames() == printed.len() as u64 {
                    SceneInterface::finish(&take);
                    released = true;
                }
                let lane = take.output.console.as_ref().unwrap();
                let available = lane.available() as usize;
                if available > copied {
                    assert!(lane.copy_confirmed(copied as u64, &mut printed[copied..available]));
                    copied = available;
                }
            }
            let mut routes = 0;
            let result = control.drain_session_route_transitions(|e| {
                routes += 1;
                let event = e.transition;
                if [keys, print, monitor].contains(&event.track) {
                    assert_eq!(event.performance_frame, line(rate, 1));
                    assert!(punch.insert(event.track));
                    return;
                }
                assert_eq!(event.scene, Some(scene));
                assert_eq!(event.performance_frame, boundary);
                assert!(seen.insert(event.track), "duplicate route at {boundary}");
            });
            assert!(!result.overflowed);
            peak_routes = peak_routes.max(routes);
            for (offset, actual) in out.iter().enumerate() {
                let frame = at + offset as u64;
                let active = if frame < boundary { index - 1 } else { index };
                let mut expected = reference(rate, active, frame);
                if let Some(elapsed) = frame.checked_sub(line(rate, 1)) {
                    // Auto passes the keyboard through the print before the
                    // cut. The recorded print replaces that monitored input
                    // on the first frame of the loop.
                    let period = line(rate, 5) - line(rate, 1);
                    let source = printed[(elapsed % period) as usize];
                    let voices = 2.;
                    expected[0] -= source[0] * voices;
                    expected[1] += source[1] * voices;
                }
                for channel in 0..2 {
                    assert!(
                        (actual[channel] - expected[channel]).abs() < 1e-6,
                        "{rate}/{quantum} frame {frame}, boundary {boundary}: {actual:?} vs {expected:?}"
                    );
                }
            }
            at += quantum as u64;
            let position = control.status.performance_frame.load(Acquire);
            if let Some(c) = &mut consumer {
                c.observe(position == at);
            }
            assert_eq!(position, at);
        }
        assert_eq!(seen, backing, "lost a track at {boundary}");
        assert_eq!(control.status.consumed_command.load(Acquire), ticket);
        assert_eq!(control.status.rejected_action(), None);
        control.reclaim();
    }
    assert_eq!(control.status.stream_starved_callbacks.load(Acquire), 0);
    let after = observed_usage(&control);
    assert_eq!(
        after.retained_data_reservation,
        reserved.retained_data_reservation
    );
    assert_eq!(
        after.construction_peak_data_reservation,
        reserved.construction_peak_data_reservation
    );
    assert!(ended);
    assert_eq!(copied, printed.len());
    let mut physical = vec![[0.; 2]; copied];
    assert!(take.output.scene_inputs[0].copy_confirmed(0, &mut physical));
    assert!(physical.iter().all(|&pair| pair == [1. / 32., 1. / 64.]));
    assert_eq!(punch, BTreeSet::from([keys, print, monitor]));
    let backlog = control.midi_recording.backlog();
    let capacity = take.output.writer_packet_capacity();
    assert!((1..=backlog.capacity).contains(&backlog.peak));
    assert!((1..=capacity).contains(&output_peak));
    eprintln!(
        "live_queue rate={rate} midi_peak={} midi_capacity={} output_peak={output_peak} output_capacity={capacity}",
        backlog.peak, backlog.capacity
    );
    verify_take(&mut control, rate, on, off, 67, &printed);
    assert_eq!(peak_routes, backing.len() + 3);
    let misses = if let Some(c) = consumer {
        c.report(0)
    } else {
        report(rate, quantum, changes, samples)
    };
    control.stop();
    assert!(control.retire_audio_candidate_domain(token));
    control.request_shutdown();
    let deadline = Instant::now() + std::time::Duration::from_secs(3);
    loop {
        ordinary::measured_render(&mut data, out);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(token) {
            assert!(report.worker_joined && report.accounting_complete);
            eprintln!(
                "live_storage rate={rate} routes_peak={peak_routes} starved_callbacks=0 pages={} page_bytes={} retained_bytes={} construction_bytes={}",
                report.page_buffers,
                report.page_bytes,
                after.retained_data_reservation,
                after.construction_peak_data_reservation
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "verified source retirement did not finish"
        );
        std::thread::yield_now();
    }
    drop((data, errors, control));
    finish(&mut retirement);
    misses
}

#[test]
fn live_set_routes_44100() {
    play(44_100, 128, 10);
}
#[test]
fn live_set_routes_48000() {
    play(48_000, 64, 10);
}

#[test]
#[ignore = "extended optimized live set profile"]
fn live_set_thousand_scenes() {
    deadline::qualify(play);
}

#[test]
#[ignore = "optimized continuous output timing with live scene changes"]
fn live_paced_native() {
    deadline::qualify_continuous(|rate, quantum, changes| play_mix(rate, quantum, changes, true));
}

crate::include_vst3_sdk_tests! {
    mod hosted;
}
