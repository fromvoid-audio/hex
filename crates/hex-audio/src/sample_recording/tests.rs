use super::*;
use crate::{device::finish_host_chunk, prepared};
use hex_devices::SineTable;
use hex_engine::{Audio, PlaybackCommand, PreparedRevision, playback::Playback};
use hex_project::{Command, Created, Editor, Project};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};

fn two_tracks() -> (Playback, [OutputCaptureId; 2]) {
    tracks_with_timing(false)
}

fn tracks_with_timing(timing: bool) -> (Playback, [OutputCaptureId; 2]) {
    tracks_with_mix(timing, |_, _| {})
}

fn tracks_with_mix(
    timing: bool,
    configure: impl FnOnce(&mut Editor, &[OutputCaptureId]),
) -> (Playback, [OutputCaptureId; 2]) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut tracks = Vec::new();
    let mut media = BTreeMap::new();
    for (name, value) in [("left", [0.25, 0.0]), ("right", [0.0, -0.5])] {
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: name.into(),
                path: format!("{name}.wav").into(),
                sample_rate: 48_000,
                frames: 512,
            }))
            .unwrap()
        else {
            panic!("expected imported track");
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::Gain {
                track,
                gain: 1.0,
            }))
            .unwrap();
        tracks.push(Track(track));
        media.insert(asset, Audio::new(48_000, vec![value; 512]).unwrap());
    }
    configure(&mut editor, &tracks);
    if timing {
        editor
            .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
                tempo: hex_project::Tempo::new(120_000_000).unwrap(),
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
                beat: hex_project::BeatTime::from_raw(1 << 24), // frame 94
                tempo: hex_project::Tempo::new(60_000_000).unwrap(),
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 32,
                end: 160,
                enabled: true,
            }))
            .unwrap();
    }
    let prepared =
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap();
    (
        Playback::try_from_prepared_with_session(Arc::new(prepared)).unwrap(),
        tracks.try_into().unwrap(),
    )
}

fn deliver(callback: &mut prepared::Callback, channels: usize) -> bool {
    deliver_with_output_clock(callback, channels, None)
}

fn deliver_with_output_clock(
    callback: &mut prepared::Callback,
    channels: usize,
    clock: Option<OutputClock>,
) -> bool {
    deliver_output(callback, channels, clock, &mut [[0.0; 2]; 64])
}

fn deliver_output(
    callback: &mut prepared::Callback,
    channels: usize,
    clock: Option<OutputClock>,
    pcm: &mut [Frame; 64],
) -> bool {
    let mut device = [0.0; 128];
    let mut render = || {
        callback.begin_block();
        let rendered = callback.render(pcm);
        assert!(rendered.is_ok(), "{rendered:?}");
        callback.set_sample_recording_output_clock(clock);
        finish_host_chunk(
            callback,
            &mut device,
            pcm,
            channels,
            &rendered,
            0,
            Instant::now(),
        )
    };
    #[cfg(feature = "allocation-probe")]
    {
        let mut result = false;
        let measured = allocation_counter::measure(|| result = render());
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0)
        );
        result
    }
    #[cfg(not(feature = "allocation-probe"))]
    render()
}

#[test]
fn confirmed_output_clock_follows_timing_and_is_cleared_when_packets_recycle() {
    let (graph, outputs) = tracks_with_timing(true);
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
    control
        .publish_with_policy_and_context_generation(
            graph,
            prepared::PublicationPolicy::InstallFreshRuntime,
            7,
        )
        .unwrap();
    let mut reader = control.sample_recording.start(7, &outputs, false).unwrap();
    assert!(reader.ready());
    control.command(PlaybackCommand::Play).unwrap();
    let playback = cpal::StreamInstant::new(10, 123);
    let packets = reader.writer_packet_capacity();
    for offset in 0..packets {
        assert!(deliver_with_output_clock(
            &mut callback,
            2,
            Some(OutputClock {
                playback,
                offset_frames: (offset * 64) as u32,
                graph_latency_frames: Some(0),
                origin: crate::sample_recording::OutputClockOrigin::Unknown,
            })
        ));
    }
    let mut seen = 0;
    reader.drain_with_output_clock(|frames, _, _, timing, clock| {
        assert_eq!(frames, 64);
        assert_eq!(
            clock,
            Some(OutputClock {
                playback,
                offset_frames: (seen * 64) as u32,
                graph_latency_frames: Some(0),
                origin: crate::sample_recording::OutputClockOrigin::Unknown,
            })
        );
        assert!(!timing.is_empty());
        seen += 1;
    });
    assert_eq!(seen, packets);

    // The next capture reuses a packet that previously held a timestamp.
    assert!(deliver(&mut callback, 2));
    reader.drain_with_output_clock(|_, _, _, _, clock| {
        assert_eq!(clock, None);
    });

    // A timestamp staged for a refused output must never be published.
    assert!(!deliver_with_output_clock(
        &mut callback,
        0,
        Some(OutputClock {
            playback,
            offset_frames: 0,
            graph_latency_frames: Some(0),
            origin: crate::sample_recording::OutputClockOrigin::Unknown,
        })
    ));
    let mut rejected = 0;
    let end = reader.drain_with_output_clock(|_, _, _, _, _| rejected += 1);
    assert_eq!(rejected, 0);
    assert_eq!(end, Some(End::OutputFailed));
}

#[test]
fn output_clock_index_keeps_confirmed_packets_gaps_and_terminal() {
    let (graph, outputs) = tracks_with_timing(true);
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
    control
        .publish_with_policy_and_context_generation(
            graph,
            prepared::PublicationPolicy::InstallFreshRuntime,
            7,
        )
        .unwrap();
    let mut reader = control.sample_recording.start(7, &outputs, false).unwrap();
    let mut index = OutputClockIndex::new(&reader);
    assert!(reader.ready());
    let playback = cpal::StreamInstant::new(10, 0);
    assert!(deliver_with_output_clock(
        &mut callback,
        2,
        Some(OutputClock {
            playback,
            offset_frames: 0,
            graph_latency_frames: Some(0),
            origin: crate::sample_recording::OutputClockOrigin::Unknown,
        }),
    )); // stopped: the packet is an explicit timeline gap
    control.command(PlaybackCommand::Play).unwrap();
    let packets = reader.writer_packet_capacity();
    for number in 1..=packets {
        assert!(deliver_with_output_clock(
            &mut callback,
            2,
            Some(OutputClock {
                playback,
                offset_frames: (number * 64) as u32,
                graph_latency_frames: Some(0),
                origin: crate::sample_recording::OutputClockOrigin::Unknown,
            }),
        ));
        assert_eq!(index.poll(&mut reader).unwrap(), None);
    }
    assert_eq!(index.sample_rate(), 48_000);
    assert_eq!(index.len(), packets + 1);
    assert!(index.packet(0).unwrap().timing.is_empty());
    assert!(!index.packet(1).unwrap().timing.is_empty());
    let confirmed = index.packet(1).unwrap();
    let span = confirmed.timing[0];
    let window = crate::input_capture::OutputWindow::from_recorded(
        confirmed.clock,
        confirmed.frames as usize,
        span,
    )
    .unwrap();
    let mapped = crate::input_capture::timeline_overlap(
        crate::input_capture::SharedClock,
        48_000,
        index.sample_rate(),
        crate::input_capture::InputTiming {
            take_start: 0,
            frames: 64,
            captured_at: playback,
            offset_frames: 64,
        },
        window,
    )
    .unwrap()
    .unwrap();
    assert_eq!(mapped.take_start, span.take_start);
    assert_eq!(mapped.timeline_start, span.timeline_start);
    assert_eq!(u64::from(mapped.frames), span.take_end - span.take_start);
    assert_eq!(
        index.packet(packets).unwrap().clock.offset_frames,
        (packets * 64) as u32
    );
    assert!(index.packet(packets + 1).is_none());
    control.sample_recording.stop();
    assert!(deliver(&mut callback, 2));
    assert_eq!(index.poll(&mut reader).unwrap(), Some(End::Stopped));
    assert_eq!(index.poll(&mut reader).unwrap(), Some(End::Stopped));
    let take = crate::input_capture::InputTake {
        path: PathBuf::new(),
        input_device: format!("{}:test-input", cpal::default_host().id())
            .parse()
            .unwrap(),
        input_config: crate::input_capture::InputConfig {
            sample_rate: 48_000,
            channels: 1,
        },
        sample_rate: 48_000,
        frames: 128,
        preroll_frames: 0,
        timing: vec![crate::input_capture::InputTiming {
            take_start: 0,
            frames: 128,
            captured_at: playback,
            offset_frames: 64,
        }]
        .into(),
        end: crate::input_capture::InputTakeEnd::Stopped,
        open_error: None,
    };
    assert_eq!(
        crate::input_capture::align_complete_take(crate::input_capture::SharedClock, &take, &index),
        Ok(crate::input_capture::CandidatePlacement {
            source_offset: 0,
            timeline_start: span.timeline_start,
            frames: 128
        })
    );
}

struct Directory(PathBuf);
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn routed_take_records_the_active_arrangement_or_console_owner_without_main_bleed() {
    use hex_project::{ClipCommand, RoutingCommand, RoutingOwner, TrackCommand};
    for (console, multiple) in [(false, false), (true, false), (false, true)] {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
        let mut media = BTreeMap::new();
        let mut tracks = Vec::new();
        for (name, value) in [("source", [0.25, 0.]), ("other", [0., -0.5])] {
            let Created::Imported { track, asset, .. } = editor
                .execute(
                    ClipCommand::ImportAudioTrack {
                        name: name.into(),
                        path: format!("{name}.wav").into(),
                        sample_rate: 48000,
                        frames: 4096,
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!("import")
            };
            editor
                .execute(TrackCommand::Gain { track, gain: 1.0 }.into())
                .unwrap();
            tracks.push((track, asset));
            media.insert(asset, Audio::new(48000, vec![value; 4096]).unwrap());
        }
        let source = tracks[0].0;
        let Created::Track(destination) = editor
            .execute(
                TrackCommand::AddTrack {
                    name: "print".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("print")
        };
        editor
            .execute(
                RoutingCommand::AssignTrackAudioInput {
                    destination,
                    source: Some(RoutingOwner::Track(source)),
                }
                .into(),
            )
            .unwrap();
        let Created::Scene(scene) = editor
            .execute(
                ClipCommand::AddScene {
                    name: "alternate".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("scene")
        };
        let Created::SessionClip(clip) = editor
            .execute(
                ClipCommand::CreateSessionAudioClip {
                    track: source,
                    scene,
                    name: "alternate".into(),
                    asset: tracks[1].1,
                    source_start: 0,
                    source_end: 4096,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("clip")
        };
        let revision =
            PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
                .unwrap();
        let graph = Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap();
        let (mut control, mut callback) = prepared::channel(48000).unwrap();
        control
            .configure_device_resource_publication_on_control(
                hex_engine::AudioStorageLedgerReservation {
                    data_rows: 512,
                    handle_rows: 256,
                    root_rows: 128,
                    max_retained_bytes: 32_000_000,
                    max_construction_peak_bytes: 32_000_000,
                },
            )
            .unwrap();
        control
            .publish_with_admission_and_source_on_control(
                graph,
                prepared::PublicationPolicy::InstallFreshRuntime,
                hex_engine::AudioSourceContext {
                    project_generation: 7,
                    editor_revision: 11,
                },
                |_| Ok::<_, ()>(()),
            )
            .unwrap();
        control.command(PlaybackCommand::Play).unwrap();
        if console {
            control
                .session_command_with_ticket(hex_engine::SessionPlaybackCommand::LaunchClip {
                    clip,
                    quantization: hex_engine::LaunchQuantization::Immediate,
                })
                .unwrap();
        }
        for _ in 0..8 {
            assert!(deliver(&mut callback, 2));
        }
        let applied = control.status.recording_source().unwrap();
        let inputs = if multiple {
            vec![(Track(tracks[1].0), 0.25), (Track(source), 0.5)]
        } else {
            vec![(Track(source), 1.0)]
        };
        let reader = control
            .sample_recording
            .start_bound_input(applied, Track(destination), &inputs)
            .unwrap();
        assert_eq!(reader.source_binding(), Some(applied));
        assert!(reader.ready());
        assert!(deliver(&mut callback, 2));
        control.sample_recording.stop();
        assert!(deliver(&mut callback, 2));
        let path = Directory(crate::test_temp::unique_path("hex-internal-input"));
        let batch = write_takes(reader, &path.0).unwrap();
        assert_eq!(batch.end, End::Stopped);
        assert!(batch.write_error.is_none());
        let [take] = batch.takes.as_slice() else {
            panic!("one stereo take")
        };
        assert_eq!(take.source, Source::Track(destination.value()));
        assert_eq!(take.timing[0].timeline_start, 512);
        let wav =
            hex_media::decode_wav_file(&take.path, hex_media::Limits::new(8192, 512)).unwrap();
        let expected = if multiple {
            [0.125, -0.125]
        } else if console {
            [0.0, -0.5]
        } else {
            [0.25, 0.0]
        };
        assert_eq!(wav.audio().frames(), &[expected; 64]);
    }
}

#[test]
fn confirmed_pcm_writes_each_armed_source_as_a_separate_take() {
    let path = Directory(crate::test_temp::unique_path("hex-sample-takes"));
    let (graph, outputs) = two_tracks();
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
    control
        .publish_with_policy_and_context_generation(
            graph,
            prepared::PublicationPolicy::InstallFreshRuntime,
            7,
        )
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let reader = control.sample_recording.start(7, &outputs, false).unwrap();
    let audition = control.sample_preview.request().unwrap();
    control
        .sample_preview
        .publish_loop(audition, Audio::new(48_000, vec![[0.125; 2]; 3]).unwrap())
        .unwrap();
    let state = reader.state.clone();
    let worker_path = path.0.clone();
    let mut worker = spawn_take_writer(reader, move || Ok(worker_path), "tracks".into()).unwrap();
    assert!(worker.waveform().is_none());
    let deadline = Instant::now() + Duration::from_millis(500);
    while state.load(Acquire) == PENDING {
        assert!(Instant::now() < deadline, "take writer did not prepare");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(deliver(&mut callback, 2));
    assert_eq!(
        control.sample_preview.snapshot().phase,
        crate::sample_preview::Phase::Playing
    );
    assert!(deliver(&mut callback, 2));
    let live = loop {
        if let Some(live) = worker.waveform().filter(|wave| wave.frames() == 128) {
            break live;
        }
        assert!(
            Instant::now() < deadline,
            "confirmed take is missing its waveform"
        );
        std::thread::yield_now();
    };
    assert_eq!(live.extrema(0..128), Some([-0.5, 0.0]));
    assert!(!deliver(&mut callback, 0));
    assert!(worker.shutdown(Duration::from_millis(500)));
    let batch = worker.try_recv().unwrap().unwrap();
    assert_eq!(
        worker.preview_source(),
        batch.takes.last().map(|take| take.source)
    );
    assert_eq!(batch.end, End::OutputFailed);
    assert!(batch.write_error.is_none());
    assert_eq!(batch.takes.len(), 2);
    for (take, value) in batch.takes.iter().zip([[0.25, 0.0], [0.0, -0.5]]) {
        assert_eq!(take.frames, 128);
        let wav =
            hex_media::decode_wav_file(&take.path, hex_media::Limits::new(8192, 512)).unwrap();
        assert_eq!(wav.sample_rate(), 48_000);
        assert_eq!(wav.audio().frames(), &[value; 128]);
    }
}

#[test]
fn overflow_preserves_a_full_prefix_and_stop_stays_available_before_first_chunk() {
    let (mut control, mut callback) = channel(48_000);
    let mut reader = control.start(1, &[], true).unwrap();
    assert!(reader.ready());
    assert_eq!(control.phase(), Some(Phase::Preparing));
    let packets = reader.writer_packet_capacity();
    for _ in 0..packets {
        callback.begin(1);
        let (layout, stage) = callback.observation().unwrap();
        stage.observe(layout, ProjectSignal::Master, 0, &[[0.5; 2]]);
        callback.finish(true);
    }
    assert_eq!(control.phase(), Some(Phase::Capturing));
    callback.begin(1);
    assert_eq!(control.phase(), Some(Phase::Finishing));
    let mut confirmed = 0;
    assert_eq!(
        reader.drain(|frames, _, pcm| {
            confirmed += frames;
            assert_eq!(Reader::source_frames(pcm, frames, 0), Some(&[[0.5; 2]][..]));
        }),
        Some(End::Backpressure)
    );
    assert_eq!(confirmed, packets);
    let mut next = control.start(1, &[], true).unwrap();
    control.stop();
    assert!(!next.ready());
    callback.begin(1);
    assert_eq!(
        next.drain(|_, _, _| panic!("stopped take contains PCM")),
        Some(End::Stopped)
    );
}

#[test]
fn source_replacement_ends_the_take_before_replacement_audio() {
    let (graph, outputs) = two_tracks();
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
    control
        .publish_with_policy_and_context_generation(
            graph,
            prepared::PublicationPolicy::InstallFreshRuntime,
            7,
        )
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let mut reader = control.sample_recording.start(7, &outputs, true).unwrap();
    assert!(reader.ready());
    assert!(deliver(&mut callback, 2));
    let (replacement, _) = two_tracks();
    control
        .publish_with_policy_and_context_generation(
            replacement,
            prepared::PublicationPolicy::InstallFreshRuntime,
            8,
        )
        .unwrap();
    assert!(deliver(&mut callback, 2));
    let mut confirmed = 0;
    assert_eq!(
        reader.drain(|frames, _, _| confirmed += frames),
        Some(End::SourceChanged)
    );
    assert_eq!(confirmed, 64);
}

#[test]
fn confirmed_timing_splits_at_tempo_changes_loop_wraps_and_stops() {
    let (graph, outputs) = tracks_with_timing(true);
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
    control
        .publish_with_policy_and_context_generation(
            graph,
            prepared::PublicationPolicy::InstallFreshRuntime,
            7,
        )
        .unwrap();
    let mut reader = control.sample_recording.start(7, &outputs, false).unwrap();
    assert!(reader.ready());
    assert!(deliver(&mut callback, 2)); // stopped PCM, no beat
    control.command(PlaybackCommand::Play).unwrap();
    for _ in 0..3 {
        assert!(deliver(&mut callback, 2));
    }
    control.command(PlaybackCommand::Stop).unwrap();
    // The transport still runs for the existing 128-frame declick, then
    // delivers a stopped callback without a clock.
    for _ in 0..3 {
        assert!(deliver(&mut callback, 2));
    }
    let mut cursor = 0;
    let mut timing = Vec::new();
    reader.drain_with_timing(|frames, _, _, packet| {
        for span in packet {
            super::timing::append(
                &mut timing,
                TimingSpan {
                    take_start: cursor + span.take_start,
                    take_end: cursor + span.take_end,
                    ..*span
                },
                super::timing::MAX_SPANS,
            );
        }
        cursor += frames as u64;
    });
    assert_eq!(cursor, 448);
    assert_eq!(
        timing
            .iter()
            .map(|span| (span.take_start, span.take_end, span.timeline_start))
            .collect::<Vec<_>>(),
        [
            (64, 158, 0),
            (158, 224, 94),
            (224, 286, 32),
            (286, 352, 94),
            (352, 384, 32)
        ]
    );
    assert_eq!(timing[0].frame_at_beat(0), Some(64));
    assert_eq!(timing[1].frame_at_beat(1 << 24), Some(158));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn full_disk_mid_packet_preserves_the_common_recorded_prefix() {
    let parent = Directory(crate::test_temp::unique_path("hex-sample-full-disk"));
    std::fs::create_dir(&parent.0).unwrap();
    let project_path = parent.0.join("project.hex");
    let media_path = parent.0.join("original.wav");
    std::fs::write(&project_path, b"original project").unwrap();
    std::fs::write(&media_path, b"original media").unwrap();
    let (_, outputs) = two_tracks();
    let (mut control, mut callback) = channel(48_000);
    let reader = control.start(1, &outputs, false).unwrap();
    let state = reader.state.clone();
    let destination = parent.0.join("new-takes");
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        takes::write_fault::arm();
        let _ = result_tx.send(write_takes(reader, &destination));
    });
    let deadline = Instant::now() + Duration::from_millis(500);
    while state.load(Acquire) == PENDING {
        assert!(Instant::now() < deadline, "take writer did not prepare");
        std::thread::yield_now();
    }
    for _ in 0..2 {
        callback.begin(64);
        let (layout, stage) = callback.observation().unwrap();
        for (output, value) in outputs.iter().zip([[0.25, 0.0], [0.0, -0.5]]) {
            let OutputCaptureId::Track(id) = output else {
                panic!("expected track")
            };
            stage.observe(layout, ProjectSignal::Track(id.value()), 0, &[value; 64]);
        }
        stage.observe(layout, ProjectSignal::Master, 0, &[[0.0; 2]; 64]);
        callback.finish(true);
    }
    let result = match result_rx.recv_timeout(Duration::from_millis(500)) {
        Ok(result) => result,
        Err(error) => {
            control.stop();
            callback.begin(0);
            worker.join().unwrap();
            panic!("recording worker did not report the write failure: {error}");
        }
    };
    worker.join().unwrap();
    let batch = result.unwrap();
    assert_eq!(batch.end, End::StorageFailed);
    assert_eq!(
        batch.write_error.unwrap().raw_os_error(),
        Some(rustix::io::Errno::NOSPC.raw_os_error())
    );
    assert_eq!(batch.takes.len(), 2);
    for (take, value) in batch.takes.iter().zip([[0.25, 0.0], [0.0, -0.5]]) {
        assert_eq!(take.frames, 64);
        assert!(
            take.path.with_extension("hextake").is_file(),
            "the confirmed track prefix has no recovery record"
        );
        let wav =
            hex_media::decode_wav_file(&take.path, hex_media::Limits::new(8192, 512)).unwrap();
        assert_eq!(wav.audio().frames(), &[value; 64]);
        assert_eq!(std::fs::metadata(&take.path).unwrap().len(), 44 + 64 * 8);
    }
    assert_eq!(std::fs::read(project_path).unwrap(), b"original project");
    assert_eq!(std::fs::read(media_path).unwrap(), b"original media");
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn persistent_full_disk_header_or_sync_failure_preserves_existing_project_and_recovery_dir() {
    for mode in [
        takes::write_fault::Mode::PacketThenHeaderEnospc,
        takes::write_fault::Mode::PacketThenSyncEnospc,
    ] {
        let parent = Directory(crate::test_temp::unique_path("hex-sample-persist-enospc"));
        std::fs::create_dir(&parent.0).unwrap();
        let project_path = parent.0.join("project.hex");
        let media_path = parent.0.join("original.wav");
        let prior_take = parent.0.join("earlier-take.wav");
        std::fs::write(&project_path, b"original project").unwrap();
        std::fs::write(&media_path, b"original media").unwrap();
        std::fs::write(&prior_take, b"earlier good take").unwrap();
        let (_, outputs) = two_tracks();
        let (mut control, mut callback) = channel(48_000);
        let reader = control.start(1, &outputs, false).unwrap();
        let state = reader.state.clone();
        let destination = parent.0.join("new-takes");
        let dest_for_worker = destination.clone();
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            takes::write_fault::arm_mode(mode);
            let _ = result_tx.send(write_takes(reader, &dest_for_worker));
        });
        let deadline = Instant::now() + Duration::from_millis(500);
        while state.load(Acquire) == PENDING {
            assert!(Instant::now() < deadline, "take writer did not prepare");
            std::thread::yield_now();
        }
        for _ in 0..2 {
            callback.begin(64);
            let (layout, stage) = callback.observation().unwrap();
            for (output, value) in outputs.iter().zip([[0.25, 0.0], [0.0, -0.5]]) {
                let OutputCaptureId::Track(id) = output else {
                    panic!("expected track")
                };
                stage.observe(layout, ProjectSignal::Track(id.value()), 0, &[value; 64]);
            }
            stage.observe(layout, ProjectSignal::Master, 0, &[[0.0; 2]; 64]);
            callback.finish(true);
        }
        let result = result_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("recording worker must finish on persistent ENOSPC");
        worker.join().unwrap();
        let err = result.expect_err("persistent finalization ENOSPC must propagate error");
        assert_eq!(
            err.raw_os_error(),
            Some(rustix::io::Errno::NOSPC.raw_os_error())
        );
        // Earlier project, media, and prior takes are completely untouched; new directory stays for recovery.
        let OutputCaptureId::Track(first) = outputs[0] else {
            panic!("expected track")
        };
        let first_path = destination.join(format!("track-{}.wav", first.value()));
        assert!(
            first_path.with_extension("hextake").is_file(),
            "a failed close must identify the take on reopen"
        );
        let incomplete = recovery::inspect(&first_path.with_extension("hextake")).unwrap();
        assert_eq!(
            (incomplete.track, incomplete.frames),
            (Some(first.value()), 64)
        );
        let copy = destination.join("recovered.wav");
        incomplete.recover_to(&copy).unwrap();
        assert!(incomplete.recover_to(&copy).is_err());
        let wav = hex_media::decode_wav_file(&copy, hex_media::Limits::new(8192, 512)).unwrap();
        assert_eq!(wav.audio().frames(), &[[0.25, 0.0]; 64]);
        let original = std::fs::read(&first_path).unwrap();
        let (recovered, report) =
            hex_media::recover_wav_file(&first_path, hex_media::Limits::new(8192, 512)).unwrap();
        assert_eq!(
            report.is_some(),
            mode == takes::write_fault::Mode::PacketThenHeaderEnospc
        );
        assert_eq!(recovered.audio().frames(), &[[0.25, 0.0]; 64]);
        assert_eq!(std::fs::read(&first_path).unwrap(), original);
        let OutputCaptureId::Track(second) = outputs[1] else {
            panic!("expected track")
        };
        let path = destination.join(format!("track-{}.wav", second.value()));
        let wav = hex_media::decode_wav_file(&path, hex_media::Limits::new(8192, 512)).unwrap();
        assert_eq!(wav.audio().frames(), &[[0.0, -0.5]; 64]);
        let incomplete = recovery::inspect(&path.with_extension("hextake")).unwrap();
        assert_eq!(
            (incomplete.track, incomplete.frames),
            (Some(second.value()), 64)
        );
        assert_eq!(std::fs::metadata(path).unwrap().len(), 44 + 64 * 8);
        assert!(destination.is_dir());
        assert_eq!(std::fs::read(&project_path).unwrap(), b"original project");
        assert_eq!(std::fs::read(&media_path).unwrap(), b"original media");
        assert_eq!(std::fs::read(&prior_take).unwrap(), b"earlier good take");
    }
}

#[test]
fn bound_recording_publishes_timing_without_pcm_only_after_output_acceptance() {
    let source = prepared::AppliedAudioSource {
        context: hex_engine::AudioSourceContext {
            project_generation: 1,
            editor_revision: 2,
        },
        audio_revision: 3,
        output_identity: 4,
    };
    let project = Project::new(48_000).unwrap();
    let map = hex_engine::PreparedTempoMap::prepare(project.tempo_map().clone(), 48_000).unwrap();
    for accepted in [false, true] {
        let (mut control, mut callback) = channel(48_000);
        let mut reader = control.start_bound(source).unwrap();
        assert!(reader.sources().is_empty());
        assert!(reader.ready());
        callback.begin(16);
        let (layout, stage) = callback.observation().unwrap();
        assert!(layout.timing_only);
        stage.observe_timing(0, 50, 16, &map);
        let clock = OutputClock {
            playback: cpal::StreamInstant::new(5, 0),
            offset_frames: 0,
            graph_latency_frames: Some(3),
            origin: OutputClockOrigin::Unknown,
        };
        callback.set_output_clock(Some(clock));
        callback.finish(accepted);
        let mut packets = 0;
        let end = reader.drain_with_output_clock(|frames, sources, pcm, timing, actual_clock| {
            packets += 1;
            assert_eq!(frames, 16);
            assert!(sources.is_empty() && pcm.is_empty());
            assert_eq!(actual_clock, Some(clock));
            assert_eq!(timing.len(), 1);
            assert_eq!(
                (
                    timing[0].take_start,
                    timing[0].take_end,
                    timing[0].timeline_start
                ),
                (0, 16, 50)
            );
        });
        assert_eq!(packets, usize::from(accepted));
        assert_eq!(
            end,
            if accepted {
                None
            } else {
                Some(End::OutputFailed)
            }
        );
    }
}

#[test]
fn timing_only_recording_keeps_live_input_out_of_capture() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "input".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let revision = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut playback = Playback::try_from_prepared_with_session(revision).unwrap();
    playback.apply(PlaybackCommand::Play);
    let source = prepared::AppliedAudioSource {
        context: hex_engine::AudioSourceContext {
            project_generation: 1,
            editor_revision: 2,
        },
        audio_revision: 3,
        output_identity: 4,
    };
    let (mut control, mut callback) = channel(48_000);
    let mut reader = control.start_bound(source).unwrap();
    assert!(reader.ready());
    callback.begin(64);
    let (layout, stage) = callback.observation().unwrap();
    let stage = std::cell::RefCell::new(stage);
    let mut timing = |offset, start, frames, map: &hex_engine::PreparedTempoMap| {
        stage
            .borrow_mut()
            .observe_timing(offset, start, frames, map)
    };
    let mut observe = |signal, offset, frames: &[Frame]| {
        stage.borrow_mut().observe(layout, signal, offset, frames)
    };
    let mut tap = hex_engine::ProjectOutputTap::timing_only(&mut timing, &mut observe);
    let mut output = [[0.0; 2]; 64];
    playback
        .render_with_live_track_audio(
            &mut output,
            hex_engine::LiveTrackAudioInput {
                track,
                input: &[[0.25, -0.5]; 64],
            },
            None,
            None,
            Some(&mut tap),
            &mut hex_lattice::foreign::RefuseForeign,
        )
        .unwrap();
    assert!(output.iter().any(|frame| *frame != [0.0; 2]));
    callback.finish(true);
    let mut packets = 0;
    assert_eq!(
        reader.drain_with_output_clock(|frames, sources, pcm, spans, _| {
            packets += 1;
            assert_eq!(frames, 64);
            assert!(sources.is_empty() && pcm.is_empty());
            assert_eq!(
                (
                    spans[0].take_start,
                    spans[0].take_end,
                    spans[0].timeline_start
                ),
                (0, 64, 0)
            );
        }),
        None
    );
    assert_eq!(packets, 1);
}

#[test]
fn silent_insert_hold_does_not_excuse_missing_or_overlapping_project_audio() {
    for prefix in [6, 8] {
        let (mut control, mut callback) = channel(44_100);
        let mut reader = control.start(1, &[], true).unwrap();
        assert!(reader.ready());
        callback.begin(16);
        let (layout, stage) = callback.observation().unwrap();
        stage.observe(layout, ProjectSignal::Master, 0, &[[0.25; 2]; 8][..prefix]);
        callback.observe_insert_hold(7, 16);
        callback.finish(true);
        assert_eq!(
            reader.drain(|_, _, _| panic!("invalid audio reached the writer")),
            Some(End::InvalidBlock)
        );
    }
}

#[test]
fn unavailable_timing_observer_cannot_publish_a_bound_packet() {
    let source = prepared::AppliedAudioSource {
        context: hex_engine::AudioSourceContext {
            project_generation: 1,
            editor_revision: 2,
        },
        audio_revision: 3,
        output_identity: 4,
    };
    let (mut control, mut callback) = channel(48_000);
    let mut reader = control.start_bound(source).unwrap();
    assert!(reader.ready());
    callback.begin(16);
    let (layout, stage) = callback.observation().unwrap();
    stage.observe(layout, ProjectSignal::Unavailable, 0, &[]);
    callback.finish(true);
    let mut packets = 0;
    assert_eq!(
        reader.drain(|_, _, _| packets += 1),
        Some(End::InvalidBlock)
    );
    assert_eq!(packets, 0);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn draining_stopped_audio_still_reports_a_failed_final_write() {
    let dir = Directory(crate::test_temp::unique_path("hex-sample-stop-enospc"));
    let (_, outputs) = two_tracks();
    let (mut control, mut callback) = channel(48_000);
    let reader = control.start(1, &outputs, false).unwrap();
    assert!(reader.ready());
    for _ in 0..2 {
        callback.begin(64);
        let (layout, stage) = callback.observation().unwrap();
        stage.observe(layout, ProjectSignal::Master, 0, &[[0.0; 2]; 64]);
        callback.finish(true);
    }
    control.stop();
    callback.begin(0);
    takes::write_fault::arm();
    let batch = write_takes(reader, &dir.0).unwrap();
    assert_eq!(batch.end, End::StorageFailed);
    assert!(batch.write_error.is_some());
    assert_eq!(batch.takes.len(), 2);
    for take in batch.takes {
        let wav =
            hex_media::decode_wav_file(&take.path, hex_media::Limits::new(8192, 512)).unwrap();
        assert_eq!(wav.audio().frames().len(), 64);
    }
}

#[test]
fn planar_packet_bounds_and_stereo_wav_bits_are_exact() {
    let mut packet = [[0.0; 2]; FRAMES + 1];
    packet[FRAMES] = [-0.0, f32::from_bits(1)];
    assert!(Reader::source_frames(&packet, FRAMES + 1, 0).is_none());
    assert!(Reader::source_frames(&packet, 2, 1).is_none());
    assert!(Reader::source_frames(&packet, 1, usize::MAX).is_none());
    let samples = Reader::source_frames(&packet, 1, 1).unwrap();
    let mut scratch = [0xff; 16];
    assert_eq!(
        takes::encode_frames(samples, &mut scratch),
        &[0, 0, 0, 128, 1, 0, 0, 0]
    );
    assert_eq!(&scratch[8..], &[0xff; 8]);
}

#[test]
fn quarter_second_without_a_writer_keeps_the_exact_routed_prefix() {
    for rate in [44_100, 48_000, 96_000] {
        for quantum in [32, 64, 128, 256] {
            let (mut control, mut callback) = channel(rate);
            let mut reader = control.start(1, &[], true).unwrap();
            assert!(reader.ready());
            assert!(reader.writer_reserve_frames() >= (rate as usize).div_ceil(4));
            let blocks = rate.div_ceil(4 * quantum) as usize;
            let block = quantum as usize;
            for i in 0..blocks {
                callback.begin(block);
                let (layout, stage) = callback.observation().expect("within the writer reserve");
                stage.observe(
                    layout,
                    ProjectSignal::Master,
                    0,
                    &[[i as f32; 2]; FRAMES][..block],
                );
                callback.finish(true);
            }
            let mut count = 0;
            assert_eq!(
                reader.drain(|n, _, pcm| {
                    assert_eq!(n, block);
                    let samples = Reader::source_frames(pcm, n, 0).unwrap();
                    assert!(samples.iter().all(|v| *v == [count as f32; 2]));
                    count += 1;
                }),
                None
            );
            assert_eq!(count, blocks);
            control.stop();
            callback.begin(block);
            assert_eq!(
                reader.drain(|_, _, _| panic!("extra packet")),
                Some(End::Stopped)
            );
        }
    }
}

#[test]
fn very_wide_capture_reports_its_shorter_reserve_without_exceeding_the_byte_budget() {
    let rate = hex_lattice_contract::MAX_DEVICE_SAMPLE_RATE;
    let layers = hex_engine::MAX_OUTPUT_CAPTURES + 1;
    let packets = writer_packets(rate, layers);
    assert!(packets >= 32);
    assert!(packets * packet_bytes(layers) <= WRITER_BYTES);
    assert!(packets < writer_packets(rate, 1));
    assert!((packets + 1) * packet_bytes(layers) > WRITER_BYTES);
}

#[test]
fn console_audio_repeats_through_the_same_track_group_and_send_as_a_clip() {
    use hex_engine::{LaunchQuantization as Grid, SessionPlaybackCommand as Cmd};
    use hex_project::TrackCommand as Mix;
    for (main, muted, solo_other) in [
        (0.25, false, false),
        (0.0, false, false),
        (1.0, true, false),
        (1.0, false, true),
    ] {
        let (graph, [_, Track(track)]) = tracks_with_mix(false, |editor, ids| {
            let [Track(other), Track(track)] = *ids else {
                panic!("tracks")
            };
            let Created::Track(group) = editor
                .execute(
                    Mix::GroupTracks {
                        tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
                        name: "bus".into(),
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
                Mix::Gain { track, gain: 0.5 },
                Mix::Balance {
                    track,
                    balance: -0.5,
                },
                Mix::Gain {
                    track: group,
                    gain: 0.75,
                },
                Mix::SetReturnSend {
                    track,
                    return_track,
                    gain: 0.5,
                },
                Mix::MasterGain { gain: main },
                Mix::Mute { track, muted },
            ] {
                editor.execute(command.into()).unwrap();
            }
            if solo_other {
                editor
                    .execute(
                        Mix::ToggleSolo {
                            track: other,
                            exclusive: true,
                        }
                        .into(),
                    )
                    .unwrap();
            }
        }) else {
            panic!("destination")
        };
        let (mut control, mut callback) = prepared::channel(48_000).unwrap();
        control
            .publish_with_policy_and_context_generation(
                graph,
                prepared::PublicationPolicy::InstallFreshRuntime,
                7,
            )
            .map_err(|_| "publish")
            .unwrap();
        control.command(PlaybackCommand::Play).unwrap();
        let mut reference = [[0.0; 2]; 64];
        assert!(deliver(&mut callback, 2));
        assert!(deliver_output(&mut callback, 2, None, &mut reference));
        if main == 0.0 {
            assert_eq!(reference, [[0.0; 2]; 64]);
        }
        if main > 0.0 && !muted && !solo_other {
            assert_ne!(reference[32][1], 0.0);
        }
        control
            .session_command_with_ticket(Cmd::StopTrack {
                track,
                quantization: Grid::Immediate,
            })
            .unwrap();
        assert!(deliver(&mut callback, 2));
        assert!(deliver(&mut callback, 2));
        let mut reader = control.sample_recording.start(7, &[], true).unwrap();
        control
            .sample_recording
            .arm_console(
                track.value(),
                1,
                7,
                control.status.transport_epoch.load(Acquire),
                None,
                Some(&mut reader),
            )
            .unwrap();
        assert!(reader.ready());
        assert!(deliver(&mut callback, 2));
        reader
            .console
            .as_ref()
            .unwrap()
            .write(0, &[[0.0, -0.5]; 64]);
        control
            .sample_recording
            .queue_console(Grid::Immediate)
            .unwrap();
        let mut replay = [[0.0; 2]; 64];
        assert!(deliver_output(&mut callback, 2, None, &mut replay));
        assert_eq!(
            replay, reference,
            "main {main} muted {muted} solo {solo_other}"
        );
    }
}
