use super::*;
use crate::input_capture::test_monitor_source;
use crate::sample_recording::{OutputClock, OutputClockIndex, OutputClockOrigin};
use hex_engine::{MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES, PausedTrackMonitor};
use hex_project::{Command, Created, Editor, Project};
use std::collections::BTreeMap;

mod keyboard;
mod mixer_switch;
mod recording_insert;

fn paused_fixture() -> (Arc<hex_engine::PreparedRevision>, hex_project::TrackId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "input".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let revision = hex_engine::PreparedRevision::prepare(
        editor.project(),
        &BTreeMap::new(),
        Arc::new(hex_devices::SineTable::new()),
        None,
    )
    .unwrap();
    (Arc::new(revision), track)
}

fn publish_monitor_graph(control: &mut Control, revision: Arc<hex_engine::PreparedRevision>) {
    control
        .publish_unaccounted_pcm_obligation(
            Playback::try_from_prepared_with_session(revision).unwrap(),
            PublicationPolicy::InstallFreshRuntime,
            7,
            true,
            false,
            Some(hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 3,
            }),
        )
        .unwrap();
}

fn render_monitor_block(callback: &mut Callback) -> [Frame; 64] {
    let mut output = [[1.0; 2]; 64];
    let mut render = || {
        callback.begin_block();
        callback.render(&mut output).unwrap();
    };
    #[cfg(feature = "allocation-probe")]
    {
        let counts = allocation_counter::measure(&mut render);
        assert_eq!(
            (
                counts.count_total,
                counts.bytes_total,
                counts.count_current,
                counts.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    #[cfg(not(feature = "allocation-probe"))]
    render();
    output
}

#[test]
fn paused_source_render_preserves_callback_allocation_budget() {
    check_paused_source_allocation(hex_project::test_instrument_state().unwrap(), None);
}

#[test]
fn paused_source_reverb_preserves_callback_allocation_budget() {
    use hex_engine::NativeDeviceClass;
    use hex_lattice_contract::DeviceTypeId;

    let effect = hex_engine::default_native_device_state_for_class(
        NativeDeviceClass::Effect,
        DeviceTypeId::from_static("hex.reverb"),
    )
    .unwrap();
    check_paused_source_allocation(hex_project::test_instrument_state().unwrap(), Some(effect));
}

#[test]
fn paused_mutable_source_render_preserves_callback_allocation_budget() {
    use hex_engine::NativeDeviceClass;
    use hex_lattice_contract::{DeviceTypeId, ParameterId, ParameterValue};

    let class = NativeDeviceClass::Instrument;
    let state = hex_engine::default_native_device_state_for_class(
        class,
        DeviceTypeId::from_static("hex.instrument.operator"),
    )
    .unwrap();
    let state = hex_engine::patch_native_device_parameter_for_class(
        class,
        &state,
        ParameterId::from_static(20_001),
        ParameterValue::Bool(true),
    )
    .unwrap();
    check_paused_source_allocation(state, None);
}

fn check_paused_source_allocation(
    state: hex_lattice_contract::NativeDeviceState,
    source_effect: Option<hex_lattice_contract::NativeDeviceState>,
) {
    use hex_engine::NativeDeviceClass;
    use hex_lattice_contract::DeviceTypeId;
    use hex_live_input::ComputerKeyboardInput;
    use hex_project::BeatTime;

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "keyboard".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument { track, state },
        ))
        .unwrap();
    if let Some(state) = source_effect {
        let source = editor.project().track(track).unwrap().source_id().unwrap();
        let parent = editor
            .project()
            .native_source(source)
            .unwrap()
            .instrument()
            .id();
        editor
            .execute(Command::from(
                hex_project::LinkedSourceEdit::BindTrackSource {
                    track,
                    source: None,
                },
            ))
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertNestedDevice { parent, state },
            ))
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::LinkedSourceEdit::BindTrackSource {
                    track,
                    source: Some(source),
                },
            ))
            .unwrap();
    }
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state_for_class(
                NativeDeviceClass::Effect,
                DeviceTypeId::from_static("hex.limiter"),
            )
            .unwrap(),
        }))
        .unwrap();
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::from_ratio(1, 64).unwrap(),
            length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("MIDI clip");
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 55,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    let revision = Arc::new(
        hex_engine::PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let latency = revision.arrangement().main_latency_frames() as usize;
    assert_ne!(latency, 0);
    let input = Arc::new(ComputerKeyboardInput::default());
    let mut playback = Playback::try_from_prepared_with_session(revision).unwrap();
    playback
        .prepare_resident_paused_source_monitor(None)
        .unwrap();

    let render = |playback: &mut Playback, output: &mut [Frame], stop| {
        let mut render = || {
            if stop {
                playback.apply(hex_engine::PlaybackCommand::Stop);
            }
            for block in output.chunks_mut(257) {
                playback.render(block).unwrap();
            }
        };
        #[cfg(feature = "allocation-probe")]
        {
            let counts = allocation_counter::measure(&mut render);
            assert_eq!(
                (
                    counts.count_total,
                    counts.bytes_total,
                    counts.count_current,
                    counts.bytes_current,
                ),
                (0, 0, 0, 0)
            );
        }
        #[cfg(not(feature = "allocation-probe"))]
        render();
    };
    playback.apply(hex_engine::PlaybackCommand::Play);
    playback.render(&mut [[0.0; 2]; 1024]).unwrap();
    playback.apply(hex_engine::PlaybackCommand::Pause);
    let mut authored = vec![[0.0; 2]; latency + 257];
    render(&mut playback, &mut authored, false);
    assert!(authored[..latency].iter().all(|frame| *frame == [0.0; 2]));
    assert!(authored[latency..].iter().any(|frame| *frame != [0.0; 2]));
    assert_eq!(playback.position(), 1024);
    render(&mut playback, &mut authored, true);
    assert!(authored.iter().all(|frame| *frame == [0.0; 2]));

    playback
        .prepare_computer_keyboard(editor.project(), track, Arc::clone(&input))
        .unwrap();
    playback.apply(hex_engine::PlaybackCommand::Play);
    playback.render(&mut [[0.0; 2]; 4]).unwrap();
    playback.apply(hex_engine::PlaybackCommand::Pause);
    let frozen = playback.position();
    let mut pressed = vec![[0.0; 2]; latency + 257];
    input.set_key(0, Some((60, 100, 1))).unwrap();
    render(&mut playback, &mut pressed, false);
    assert!(pressed[..latency].iter().all(|frame| *frame == [0.0; 2]));
    assert!(pressed[latency..].iter().any(|frame| *frame != [0.0; 2]));
    let mut released = vec![[0.0; 2]; latency + 257];
    input.set_key(0, None).unwrap();
    render(&mut playback, &mut released, false);
    assert!(released[latency..].iter().any(|frame| *frame != [0.0; 2]));
    assert_eq!(playback.position(), frozen);
}

#[test]
fn paused_monitor_accepts_the_exact_accounted_resident_graph() {
    check_accounted_paused_monitor(false);
}

#[test]
fn inheriting_graph_edit_keeps_the_old_monitor_tail_and_stops_feeding_it() {
    check_accounted_paused_monitor(true);
}

fn check_accounted_paused_monitor(edit: bool) {
    use super::candidate_tests::{anchored, finish, serial};
    use hex_engine::native_device_resources::{PreparedDeviceResources, ResidentDeviceAssets};
    use hex_engine::{AudioStorageLedgerReservation, NativeDeviceClass, SessionPlaybackError};
    use hex_lattice_contract::DeviceTypeId;

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "input".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let limiter = hex_engine::default_native_device_state_for_class(
        NativeDeviceClass::Effect,
        DeviceTypeId::from_static("hex.limiter"),
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: limiter,
        }))
        .unwrap();
    let project = editor.project();
    let assets = ResidentDeviceAssets::default();
    let cancel = AtomicBool::new(false);
    let resources =
        PreparedDeviceResources::prepare_on_control(&assets, project, 4096, &cancel).unwrap();
    let unrelated =
        PreparedDeviceResources::prepare_on_control(&assets, project, 4096, &cancel).unwrap();
    let revision = Arc::new(
        hex_engine::PreparedRevision::prepare_with_device_resources(
            project,
            &BTreeMap::new(),
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(hex_devices::SineTable::new()),
                previous_session: None,
                transforms: &hex_engine::audio_transform::AudioTransformPreparation::default(),
                resources: &resources,
                max_scan_frames: 0,
                cancel: &cancel,
            },
        )
        .unwrap(),
    );
    let latency = revision.arrangement().main_latency_frames() as usize;
    assert!((1..1024).contains(&latency));
    let allowance =
        PausedTrackMonitor::resident_runtime_allowance_on_control(&revision, &resources, track)
            .unwrap();
    assert!(matches!(
        PausedTrackMonitor::prepare_resident_on_control(
            Arc::clone(&revision),
            &unrelated,
            track,
            allowance,
        ),
        Err(SessionPlaybackError::InvalidCommand)
    ));
    assert!(matches!(
        PausedTrackMonitor::prepare_resident_on_control(
            Arc::clone(&revision),
            &resources,
            track,
            allowance - 1,
        ),
        Err(SessionPlaybackError::Allocation)
    ));
    let (monitor, hold) = PausedTrackMonitor::prepare_admitted_resident_on_control(
        Arc::clone(&revision),
        &resources,
        track,
        4096,
        |view| {
            use hex_engine::native_device_resources::{
                DeviceResourcePhase, inspect_device_resource_union,
            };
            let phase = DeviceResourcePhase {
                stores: &[],
                registered: &[view],
                selections: &[],
                outbound: &[],
                legacy: &[],
                checked_runtime_bytes: 0,
                construction_bytes: 0,
            };
            inspect_device_resource_union(
                &phase,
                &phase,
                AudioStorageLedgerReservation {
                    data_rows: 512,
                    handle_rows: 256,
                    root_rows: 128,
                    max_retained_bytes: 256 * 1024 * 1024,
                    max_construction_peak_bytes: 256 * 1024 * 1024,
                },
            )
            .map(|_| ())
        },
    )
    .unwrap();
    let playback =
        Playback::try_from_prepared_with_device_resources(Arc::clone(&revision), &resources)
            .unwrap();
    let successor = edit
        .then(|| Playback::try_from_prepared_with_device_resources(revision, &resources).unwrap());
    drop(resources);

    let _serial = serial();
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(AudioStorageLedgerReservation {
            data_rows: 512,
            handle_rows: 256,
            root_rows: 128,
            max_retained_bytes: 20_000_000,
            max_construction_peak_bytes: 20_000_000,
        })
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            2,
            4096,
        )
        .unwrap();
    let revision = control
        .publish_with_admission_and_source_on_control(
            playback,
            PublicationPolicy::InstallFreshRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 3,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    data.owner_mut().unwrap().run(|callback, _| {
        callback.begin_block();
        callback.render(&mut [[0.0; 2]; 64]).unwrap();
        assert!(
            callback
                .custody
                .active()
                .is_some_and(ActivePublication::streaming_enabled),
            "the ordinary source workspace must be attached as on desktop",
        );
    });
    let source = control.status.recording_source().unwrap();
    assert_eq!(source.audio_revision, revision);
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(1));
    let epoch = control.status.transport_epoch.load(Acquire);
    let (mut input, stream) = test_monitor_source();
    assert_eq!(input.submit(&[0.25; 1024]), 4);
    let original = &*stream as *const _;
    assert!(
        control
            .input_monitor
            .publish_paused(stream, monitor, source, epoch)
            .is_ok()
    );

    let mut render_block = || {
        let mut block = [[0.0; 2]; 64];
        data.owner_mut().unwrap().run(|callback, _| {
            block = render_monitor_block(callback);
        });
        block
    };
    let output: Vec<_> = (0..16).flat_map(|_| render_block()).collect();
    assert!(output[..latency].iter().all(|frame| *frame == [0.0; 2]));
    assert!(
        output[latency..]
            .iter()
            .all(|frame| frame[0] > 0.0 && frame[1] > 0.0)
    );
    assert_eq!(control.status.position.load(Acquire), 0);
    assert!(!control.status.playing.load(Acquire));
    assert_eq!(control.outstanding_device_resource_leases(), 0);
    assert_eq!(input.submit(&[0.75; 512]), 2);
    let successor_revision = if let Some(successor) = successor {
        Some(
            control
                .publish_with_admission_and_source_on_control(
                    successor,
                    PublicationPolicy::InheritRuntime,
                    hex_engine::AudioSourceContext {
                        project_generation: 7,
                        editor_revision: 4,
                    },
                    |_| Ok::<_, ()>(()),
                )
                .unwrap(),
        )
    } else {
        control.input_monitor.release_paused();
        None
    };
    let tail: Vec<_> = (0..(latency.div_ceil(64) + 2))
        .flat_map(|_| render_block())
        .collect();
    if let Some(successor_revision) = successor_revision {
        assert_eq!(
            control.status.recording_source().unwrap().audio_revision,
            successor_revision
        );
    }
    assert!(tail[..latency].iter().all(|frame| *frame == output[1023]));
    assert!(tail[latency..].iter().all(|frame| *frame == [0.0; 2]));
    assert_eq!(control.status.position.load(Acquire), 0);
    assert!(!control.status.playing.load(Acquire));
    assert_eq!(
        control.input_monitor.status(),
        input_monitor::MonitorStatus::Stopped
    );
    assert_eq!(render_block(), [[0.0; 2]; 64]);
    assert!(
        !hold.released_on_control(),
        "a callback return is not destruction"
    );
    assert_eq!(
        original,
        &*control.input_monitor.reclaim().unwrap() as *const _
    );
    assert!(hold.released_on_control());
    control.request_shutdown();
    assert_eq!(render_block(), [[0.0; 2]; 64]);
    control.reclaim();
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(0));
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
}

#[test]
fn paused_input_uses_the_resident_callback_and_retires_at_discontinuities() {
    use input_monitor::MonitorStatus;

    for (command, hard_stop, terminal) in [
        (Some(PlaybackCommand::Stop), false, MonitorStatus::Stopped),
        (
            Some(PlaybackCommand::Seek(0)),
            false,
            MonitorStatus::Stopped,
        ),
        (Some(PlaybackCommand::Play), false, MonitorStatus::Stopped),
        (None, false, MonitorStatus::SourceChanged),
        (None, true, MonitorStatus::Stopped),
    ] {
        let (revision, track) = paused_fixture();
        let (mut control, mut callback) = channel(48_000).unwrap();
        publish_monitor_graph(&mut control, Arc::clone(&revision));
        callback.begin_block();
        let source = control.status.recording_source().unwrap();
        let epoch = control.status.transport_epoch.load(Acquire);
        let monitor = PausedTrackMonitor::prepare_on_control(
            Arc::clone(&revision),
            track,
            MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
        )
        .unwrap();
        let (mut input, stream) = test_monitor_source();
        let original = &*stream as *const _;
        assert!(
            control
                .input_monitor
                .publish_paused(stream, monitor, source, epoch)
                .is_ok()
        );

        assert_eq!(render_monitor_block(&mut callback), [[0.0; 2]; 64]);
        assert_eq!(control.input_monitor.status(), MonitorStatus::Priming);
        assert_eq!(input.submit(&[0.25; 512]), 2);
        let audible = render_monitor_block(&mut callback);
        assert!(audible.iter().all(|frame| frame[0] > 0.0 && frame[1] > 0.0));
        assert_eq!(control.input_monitor.status(), MonitorStatus::Running);
        assert_eq!(control.status.position.load(Acquire), 0);
        assert!(!control.status.playing.load(Acquire));

        control.input_monitor.release_paused();
        if hard_stop {
            control.input_monitor.stop();
            control.input_monitor.release_paused();
        } else if let Some(command) = command {
            control.command(command).unwrap();
        } else {
            // Same project context and prepared allocation, different applied
            // publication. The cursor and prepared pointer alone cannot decide.
            publish_monitor_graph(&mut control, revision);
        }
        assert_eq!(render_monitor_block(&mut callback), [[0.0; 2]; 64]);
        assert_eq!(
            control.input_monitor.status(),
            terminal,
            "monitor terminal for {command:?}, hard stop {hard_stop}"
        );
        assert_eq!(
            control.status.playing.load(Acquire),
            matches!(command, Some(PlaybackCommand::Play))
        );
        assert_eq!(render_monitor_block(&mut callback), [[0.0; 2]; 64]);
        assert_eq!(
            original,
            &*control.input_monitor.reclaim().unwrap() as *const _
        );
    }
}

#[test]
fn paused_input_refuses_the_wrong_prepared_graph_even_with_matching_source_id() {
    let (installed, installed_track) = paused_fixture();
    let (other, track) = paused_fixture();
    let (mut control, mut callback) = channel(48_000).unwrap();
    publish_monitor_graph(&mut control, Arc::clone(&installed));
    callback.begin_block();
    let source = control.status.recording_source().unwrap();
    let epoch = control.status.transport_epoch.load(Acquire);
    let monitor =
        PausedTrackMonitor::prepare_on_control(other, track, MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES)
            .unwrap();
    let (mut input, stream) = test_monitor_source();
    assert_eq!(input.submit(&[0.25; 512]), 2);
    assert!(
        control
            .input_monitor
            .publish_paused(stream, monitor, source, epoch)
            .is_ok()
    );
    let reserved = PausedTrackMonitor::prepare_on_control(
        installed,
        installed_track,
        MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
    )
    .unwrap();
    let (mut replacement_input, replacement_stream) = test_monitor_source();
    let original = &*replacement_stream as *const _;
    let Err(refusal) =
        control
            .input_monitor
            .publish_paused(replacement_stream, reserved, source, epoch)
    else {
        panic!("paused monitor slot must remain occupied")
    };
    assert_eq!(original, &*refusal.stream as *const _);

    assert_eq!(render_monitor_block(&mut callback), [[0.0; 2]; 64]);
    assert_eq!(
        control.input_monitor.status(),
        input_monitor::MonitorStatus::Unsupported
    );
    assert!(!control.status.render_fault.load(Acquire));
    assert_eq!(render_monitor_block(&mut callback), [[0.0; 2]; 64]);
    assert!(control.input_monitor.reclaim().is_some());
    assert_eq!(replacement_input.submit(&[0.25; 512]), 2);
    assert!(
        control
            .input_monitor
            .publish_paused(refusal.stream, refusal.monitor, source, epoch)
            .is_ok()
    );
    let audible = render_monitor_block(&mut callback);
    assert!(audible.iter().all(|frame| frame[0] > 0.0 && frame[1] > 0.0));
}

#[test]
fn monitor_renders_during_bound_recording_and_returns_owner_on_stop() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "input".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let revision = Arc::new(
        hex_engine::PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let playback = Playback::try_from_prepared_with_session(revision).unwrap();
    let (mut control, mut callback) = channel(48_000).unwrap();
    control
        .publish_unaccounted_pcm_obligation(
            playback,
            PublicationPolicy::InstallFreshRuntime,
            7,
            true,
            false,
            Some(hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 3,
            }),
        )
        .unwrap();
    callback.begin_block();
    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    let source = callback.recording_source().unwrap();
    let mut reader = control.sample_recording.start_bound(source).unwrap();
    let mut index = OutputClockIndex::new(&reader);
    assert!(reader.ready());
    let (mut input, stream) = test_monitor_source();
    assert_eq!(input.submit(&[0.25; 512]), 2);
    let original = &*stream as *const _;
    assert!(
        control
            .input_monitor
            .publish(stream, source, hex_engine::OutputCaptureId::Track(track))
            .is_ok()
    );
    let mut output = [[0.0; 2]; 64];
    #[cfg(feature = "allocation-probe")]
    let counts = allocation_counter::measure(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
        callback.set_sample_recording_output_clock(Some(OutputClock {
            playback: cpal::StreamInstant::new(10, 0),
            offset_frames: 0,
            graph_latency_frames: None,
            origin: OutputClockOrigin::Unknown,
        }));
        callback.finish_sample_recording(true);
    });
    #[cfg(not(feature = "allocation-probe"))]
    {
        callback.begin_block();
        callback.render(&mut output).unwrap();
        callback.set_sample_recording_output_clock(Some(OutputClock {
            playback: cpal::StreamInstant::new(10, 0),
            offset_frames: 0,
            graph_latency_frames: None,
            origin: OutputClockOrigin::Unknown,
        }));
        callback.finish_sample_recording(true);
    }
    #[cfg(feature = "allocation-probe")]
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert!(output.iter().any(|frame| *frame != [0.0; 2]));
    assert_eq!(
        control.input_monitor.status(),
        input_monitor::MonitorStatus::Running
    );
    assert_eq!(index.poll(&mut reader), Ok(None));
    assert_eq!(index.len(), 1);
    assert!(reader.sources().is_empty());
    control.input_monitor.stop();
    #[cfg(feature = "allocation-probe")]
    {
        let counts = allocation_counter::measure(|| callback.begin_block());
        assert_eq!(
            (
                counts.count_total,
                counts.bytes_total,
                counts.count_current,
                counts.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    #[cfg(not(feature = "allocation-probe"))]
    callback.begin_block();
    assert_eq!(
        control.input_monitor.status(),
        input_monitor::MonitorStatus::Stopped
    );
    let returned = control.input_monitor.reclaim().unwrap();
    assert_eq!(original, &*returned as *const _);
    output.fill([1.0; 2]);
    callback.render(&mut output).unwrap();
    assert!(output.iter().all(|frame| *frame == [0.0; 2]));
    assert_eq!(input.submit(&[0.25; 64]), 1);
    callback.set_sample_recording_output_clock(Some(OutputClock {
        playback: cpal::StreamInstant::new(10, 0),
        offset_frames: 64,
        graph_latency_frames: None,
        origin: OutputClockOrigin::Unknown,
    }));
    callback.finish_sample_recording(true);
    assert_eq!(index.poll(&mut reader), Ok(None));
    assert_eq!(index.len(), 2);
}

#[test]
fn pcm_capture_refuses_monitor_without_interrupting_the_take() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "input".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let revision = Arc::new(
        hex_engine::PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let (mut control, mut callback) = channel(48_000).unwrap();
    control
        .publish_unaccounted_pcm_obligation(
            Playback::try_from_prepared_with_session(revision).unwrap(),
            PublicationPolicy::InstallFreshRuntime,
            7,
            true,
            false,
            Some(hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 3,
            }),
        )
        .unwrap();
    callback.begin_block();
    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    let source = callback.recording_source().unwrap();
    let mut reader = control.sample_recording.start(7, &[], true).unwrap();
    assert!(reader.ready());
    let (mut input, stream) = test_monitor_source();
    input.submit(&[0.25; 512]);
    assert!(
        control
            .input_monitor
            .publish(stream, source, hex_engine::OutputCaptureId::Track(track))
            .is_ok()
    );
    callback.begin_block();
    let mut output = [[1.0; 2]; 64];
    callback.render(&mut output).unwrap();
    callback.finish_sample_recording(true);
    assert!(output.iter().all(|frame| *frame == [0.0; 2]));
    assert_eq!(
        control.input_monitor.status(),
        input_monitor::MonitorStatus::Unsupported
    );
    callback.begin_block();
    assert!(control.input_monitor.reclaim().is_some());
    assert_eq!(input.submit(&[0.25; 64]), 1);
    let mut frames = 0;
    assert!(reader.drain(|count, _, _| frames += count).is_none());
    assert_eq!(frames, 64);
}

#[test]
fn priming_and_refusal_preserve_existing_audible_playback() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "audio.wav".into(),
            sample_rate: 48_000,
            frames: 1024,
        }))
        .unwrap()
    else {
        panic!("imported audio")
    };
    let audio = hex_engine::Audio::new(48_000, vec![[0.5, -0.25]; 1024]).unwrap();
    let revision = Arc::new(
        hex_engine::PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::from([(asset, audio)]),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut pair = Vec::new();
    for _ in 0..2 {
        let (mut control, mut callback) = channel(48_000).unwrap();
        control
            .publish_unaccounted_pcm_obligation(
                Playback::try_from_prepared_with_session(Arc::clone(&revision)).unwrap(),
                PublicationPolicy::InstallFreshRuntime,
                7,
                true,
                false,
                Some(hex_engine::AudioSourceContext {
                    project_generation: 7,
                    editor_revision: 3,
                }),
            )
            .unwrap();
        callback.begin_block();
        control.command(PlaybackCommand::Play).unwrap();
        callback.begin_block();
        pair.push((control, callback));
    }
    let [
        (reference_control, reference),
        (monitored_control, monitored),
    ] = &mut pair[..]
    else {
        panic!("pair")
    };
    let _ = reference_control;
    let source = monitored.recording_source().unwrap();
    let (mut input, stream) = test_monitor_source();
    assert!(
        monitored_control
            .input_monitor
            .publish(stream, source, hex_engine::OutputCaptureId::Track(track))
            .is_ok()
    );
    monitored.begin_block();
    let mut expected = [[0.0; 2]; 64];
    let mut actual = [[0.0; 2]; 64];
    reference.render(&mut expected).unwrap();
    monitored.render(&mut actual).unwrap();
    assert!(expected.iter().any(|frame| *frame != [0.0; 2]));
    assert_eq!(actual, expected);
    assert_eq!(
        monitored_control.input_monitor.status(),
        input_monitor::MonitorStatus::Priming
    );
    input.submit(&[0.25; 512]);
    let reader = monitored_control
        .sample_recording
        .start(7, &[], true)
        .unwrap();
    assert!(reader.ready());
    reference.begin_block();
    monitored.begin_block();
    reference.render(&mut expected).unwrap();
    monitored.render(&mut actual).unwrap();
    assert_eq!(actual, expected);
    assert_eq!(
        monitored_control.input_monitor.status(),
        input_monitor::MonitorStatus::Unsupported
    );
}

#[test]
fn paused_input_monitor_feeds_isolated_track_rolling_recorder_at_zero_callback_allocations() {
    use crate::rolling_recorder::{RollingHistory, RollingSource};

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(monitored_track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "input".into(),
        }))
        .unwrap()
    else {
        panic!("monitored_track")
    };
    let Created::Track(silent_track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "other".into(),
        }))
        .unwrap()
    else {
        panic!("silent_track")
    };
    let revision = Arc::new(
        hex_engine::PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );

    let (mut control, mut callback) = channel(48_000).unwrap();
    publish_monitor_graph(&mut control, Arc::clone(&revision));
    let _ = render_monitor_block(&mut callback);
    let source = callback.recording_source().unwrap();
    let epoch = control.status.transport_epoch.load(Acquire);
    let monitor = PausedTrackMonitor::prepare_on_control(
        Arc::clone(&revision),
        monitored_track,
        MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
    )
    .unwrap();
    let (mut input, stream) = test_monitor_source();
    assert_eq!(input.submit(&[0.25; 1024]), 4);
    assert!(
        control
            .input_monitor
            .publish_paused(stream, monitor, source, epoch)
            .is_ok()
    );

    let mut reader = control
        .rolling_recorder
        .start(7, RollingSource::Track(monitored_track.value()))
        .unwrap();
    let mut history = RollingHistory::new(48_000, 2).unwrap();

    let render_confirmed = |callback: &mut Callback| {
        let mut output = [[0.0; 2]; 64];
        let mut run = || {
            callback.begin_block();
            callback.render(&mut output).unwrap();
            callback.finish_rolling_recorder(true);
        };
        #[cfg(feature = "allocation-probe")]
        {
            let counts = allocation_counter::measure(&mut run);
            assert_eq!(
                (
                    counts.count_total,
                    counts.bytes_total,
                    counts.count_current,
                    counts.bytes_current
                ),
                (0, 0, 0, 0)
            );
        }
        #[cfg(not(feature = "allocation-probe"))]
        run();
        output
    };

    // Monitored track isolated in paused mode: rolling history receives the
    // exact monitored track signal without dropping blocks.
    let monitored_out = render_confirmed(&mut callback);
    assert!(monitored_out.iter().flatten().any(|s| *s != 0.0));
    history.drain(&mut reader);
    let snap = history.snapshot();
    assert_eq!(snap.source, RollingSource::Track(monitored_track.value()));
    assert_eq!(snap.frames.as_slice(), &monitored_out[..]);
    assert_eq!(reader.dropped_blocks(), 0);

    // Switching isolation to an unmonitored track during paused monitoring
    // records clean silence without dropping blocks.
    control
        .rolling_recorder
        .set_source(7, RollingSource::Track(silent_track.value()))
        .unwrap();
    let _ = render_confirmed(&mut callback);
    history.drain(&mut reader);
    let silent_snap = history.snapshot();
    assert_eq!(
        silent_snap.source,
        RollingSource::Track(silent_track.value())
    );
    assert_eq!(silent_snap.frames.as_slice(), &[[0.0; 2]; 64][..]);
    assert_eq!(reader.dropped_blocks(), 0);

    control.rolling_recorder.stop();
    let _ = render_confirmed(&mut callback);
    control.rolling_recorder.reclaim();
    assert!(!control.rolling_recorder.is_active());
}

#[test]
fn bound_take_and_monitor_follow_only_confirmed_loop_switches() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "input".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let mut prepare = |enabled| {
        editor
            .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 32,
                end: 96,
                enabled,
            }))
            .unwrap();
        Arc::new(
            hex_engine::PreparedRevision::prepare(
                editor.project(),
                &BTreeMap::new(),
                Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap(),
        )
    };
    let (mut control, mut callback) = channel(48_000).unwrap();
    let mut previous = prepare(false);
    publish_monitor_graph(&mut control, previous.clone());
    callback.begin_block();
    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    let epoch = control.status.transport_epoch.load(Acquire);
    let source = callback.recording_source().unwrap();
    let mut reader = control.sample_recording.start_bound(source).unwrap();
    let observer = reader.bound_source().unwrap();
    let mut index = OutputClockIndex::new(&reader);
    assert!(reader.ready());
    let (mut input, stream) = test_monitor_source();
    assert_eq!(input.submit(&[0.25; 512]), 2);
    assert!(
        control
            .input_monitor
            .publish(stream, source, hex_engine::OutputCaptureId::Track(track))
            .is_ok()
    );
    let render = |callback: &mut Callback, offset_frames| {
        let output = render_monitor_block(callback);
        callback.set_sample_recording_output_clock(Some(OutputClock {
            playback: cpal::StreamInstant::new(10, 0),
            offset_frames,
            graph_latency_frames: None,
            origin: OutputClockOrigin::Unknown,
        }));
        callback.finish_sample_recording(true);
        output
    };
    assert!(
        render(&mut callback, 0)
            .iter()
            .any(|frame| *frame != [0.0; 2])
    );
    assert_eq!(index.poll(&mut reader), Ok(None));
    for (enabled, offset, position) in [(true, 64, 64), (false, 128, 128), (true, 192, 192)] {
        let before = callback.recording_source().unwrap();
        let context = hex_engine::AudioSourceContext {
            editor_revision: before.context.editor_revision + 1,
            ..before.context
        };
        let revision = prepare(enabled);
        let mut next = Playback::try_from_prepared_with_session(revision.clone()).unwrap();
        let stale = offset == 192;
        next.mark_recording_loop_toggle_on_control(
            &previous,
            hex_engine::playback::RecordingLoopSource {
                context: before.context,
                audio_revision: before.audio_revision,
                output_identity: before.output_identity + u64::from(stale),
            },
            context,
        );
        let audio_revision = control
            .publish_unaccounted_pcm_obligation(
                next,
                PublicationPolicy::InheritRuntime,
                7,
                true,
                false,
                Some(context),
            )
            .unwrap();
        assert_eq!(reader.source_binding(), Some(before));
        let output = render(&mut callback, offset);
        let installed = AppliedAudioSource {
            context,
            audio_revision,
            ..before
        };
        assert_eq!(callback.recording_source(), Some(installed));
        assert_eq!(control.status.transport_epoch.load(Acquire), epoch);
        assert_eq!(control.status.position.load(Acquire), position);
        if stale {
            assert_eq!(
                index.poll(&mut reader),
                Ok(Some(crate::sample_recording::End::SourceChanged))
            );
            assert_eq!(index.source_binding(), Some(before));
            assert_eq!(observer.current(), Some(before));
            assert_eq!(
                control.input_monitor.status(),
                input_monitor::MonitorStatus::SourceChanged
            );
        } else {
            assert_eq!(index.poll(&mut reader), Ok(None));
            assert_eq!(reader.source_binding(), Some(installed));
            assert_eq!(observer.current(), Some(installed));
            assert_eq!(index.source_binding(), Some(installed));
            assert_eq!(
                control.input_monitor.status(),
                input_monitor::MonitorStatus::Running
            );
            assert!(output.iter().any(|frame| *frame != [0.0; 2]));
        }
        control.reclaim();
        previous = revision;
    }
    assert_eq!(index.len(), 3);
}
