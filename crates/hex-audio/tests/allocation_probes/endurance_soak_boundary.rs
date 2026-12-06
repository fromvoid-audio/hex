//! Fast (`< 1s`) deterministic boundary regression test for the M32 (#3721)
//! integrated mixed-workload endurance soak contract:
//! mixed streamed + resident audio + MIDI/instruments + native devices +
//! `AudioWorkerPool` + gain/mute/solo + loop/scene/tempo + Undo/Redo +
//! live source replacement + controlled faults + off-callback retirement.

use hex_audio::{
    AudioCandidateDomainReservation, AudioWorkerPool,
    prepared::{AdmittedPublishError, FreshRuntimeCancellationResult, PublicationPolicy},
    worker_fixture,
};
use hex_devices::SineTable;
use hex_engine::{
    Audio, AudioSourceContext, AudioStorageLedgerReservation, Frame, LaunchQuantization,
    PreparedRevision, STREAM_PAGE_FRAMES, SessionPlayback, SessionPlaybackCommand, StreamSourceKey,
    StreamedSourceMetadata,
    audio_transform::AudioTransformPreparation,
    compile::PreparedAudioSource,
    native_device_resources::{PreparedDeviceResources, ResidentDeviceAssets},
    playback::{Playback, PlaybackCommand, PlaybackHandoffRejection},
};
use hex_lattice_contract::NativeDeviceMetadata;
use hex_media::{VerifiedWavReader, VerifiedWavReaderLimits, WavReaderLimits};
use hex_project::{AssetId, BeatTime, Command, Created, Editor, Project, Tempo};
use hex_stream::{SourceDefinition, StreamConfig, StreamReadinessReservation, StreamRuntime};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Acquire},
    },
    thread,
    time::{Duration, Instant},
};

const RATE: u32 = 48_000;
const BLOCK: usize = 128;
const STREAM_FRAMES: usize = STREAM_PAGE_FRAMES * 2; // 8_192 frames
const LOOP_END: u64 = 1_024;
const PROJECT_GEN: u64 = 19;
const STREAM_GEN_A: u64 = 201;
const STREAM_GEN_B: u64 = 202;
const BUDGET_BYTES: usize = 64 * 1024 * 1024;

fn write_wav(path: &Path, frames: usize, amp_l: i16, amp_r: i16) {
    let data_bytes = u32::try_from(frames * 4).expect("wav byte count");
    let mut wav = Vec::with_capacity(44 + frames * 4);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&RATE.to_le_bytes());
    wav.extend_from_slice(&(RATE * 4).to_le_bytes());
    wav.extend_from_slice(&4_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for n in 0..frames {
        let sign = if (n / 16) % 2 == 0 { 1 } else { -1 };
        wav.extend_from_slice(&(amp_l * sign).to_le_bytes());
        wav.extend_from_slice(&(amp_r * sign).to_le_bytes());
    }
    fs::write(path, wav).expect("write wav fixture");
}

fn measured_render(backend: &mut worker_fixture::HeadlessBackend, out: &mut [Frame]) {
    let mut res = Ok(());
    let counts = allocation_counter::measure(|| {
        res = backend.render(out);
    });
    assert!(res.is_ok(), "callback render failed: {res:?}");
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current,
        ),
        (0, 0, 0, 0),
        "callback must perform zero allocations and zero frees"
    );
    assert!(
        out.iter().flatten().all(|sample| sample.is_finite()),
        "callback output must remain finite"
    );
}

fn prepare_mixed(
    project: &Project,
    sources: &BTreeMap<AssetId, PreparedAudioSource>,
    stream_gen: u64,
    sine_table: &Arc<SineTable>,
    store: &ResidentDeviceAssets,
    previous: Option<&PreparedRevision>,
) -> (Arc<PreparedRevision>, Playback) {
    let cancel = AtomicBool::new(false);
    let resources =
        PreparedDeviceResources::prepare_on_control(store, project, BUDGET_BYTES, &cancel)
            .expect("prepare device resources");
    let revision = Arc::new(
        PreparedRevision::prepare_with_prepared_audio_sources_and_device_resources(
            project,
            sources,
            stream_gen,
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::clone(sine_table),
                previous_session: previous.map(|rev| rev.session().as_ref()),
                transforms: &AudioTransformPreparation::default(),
                resources: &resources,
                max_scan_frames: BUDGET_BYTES as u64,
                cancel: &cancel,
            },
        )
        .expect("prepare mixed revision"),
    );
    let playback =
        Playback::try_from_prepared_with_device_resources(Arc::clone(&revision), &resources)
            .expect("build playback from prepared revision");
    (revision, playback)
}

#[test]
fn endurance_soak_boundary_mixed_lifecycle_zero_alloc_and_zero_leak() {
    let _serial = worker_fixture::serial_output();

    let wav_a0 = crate::common::TestTempFile::new("hex-soak-a0", "wav");
    let wav_a1 = crate::common::TestTempFile::new("hex-soak-a1", "wav");
    let wav_b0 = crate::common::TestTempFile::new("hex-soak-b0", "wav");
    let wav_b1 = crate::common::TestTempFile::new("hex-soak-b1", "wav");
    write_wav(wav_a0.path(), STREAM_FRAMES, 2400, -1800);
    write_wav(wav_a1.path(), STREAM_FRAMES, 1600, 2200);
    write_wav(wav_b0.path(), STREAM_FRAMES, 3200, -2600);
    write_wav(wav_b1.path(), STREAM_FRAMES, 2000, 2800);

    let limits = VerifiedWavReaderLimits::new(
        WavReaderLimits::new(2 * 1024 * 1024, STREAM_FRAMES as u64, 128, 8192),
        2 * 1024 * 1024,
    );

    let mut editor = Editor::new(Project::new(RATE).expect("project"), 64).expect("editor");
    let Created::Scene(scene_a) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "boundary scene".into(),
        }))
        .expect("scene")
    else {
        panic!("expected scene");
    };

    // 2 streamed audio tracks with native effects
    let mut streamed_tracks = Vec::new();
    let mut defs_a = Vec::new();
    let mut defs_b = Vec::new();
    let mut sources_a = BTreeMap::new();
    let mut sources_b = BTreeMap::new();
    for (idx, (path_a, path_b)) in [
        (wav_a0.path(), wav_b0.path()),
        (wav_a1.path(), wav_b1.path()),
    ]
    .into_iter()
    .enumerate()
    {
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: format!("stream {idx}"),
                path: path_a.to_path_buf(),
                sample_rate: RATE,
                frames: STREAM_FRAMES as u64,
            }))
            .expect("import streamed track")
        else {
            panic!("expected imported streamed track");
        };
        for state in [
            hex_devices::utility::UTILITY_DEFINITION
                .default_state()
                .expect("utility"),
            hex_devices::filter::DEFINITION
                .default_state()
                .expect("filter"),
        ] {
            editor
                .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state,
                }))
                .expect("insert effect");
        }
        let fp_a = *VerifiedWavReader::open(path_a, limits)
            .expect("open wav a")
            .fingerprint();
        let meta_a = StreamedSourceMetadata::new(
            StreamSourceKey::new(STREAM_GEN_A, asset),
            RATE,
            RATE,
            STREAM_FRAMES as u64,
            STREAM_FRAMES as u64,
            hex_project::IDENTITY_CONVERSION,
            fp_a,
        )
        .expect("meta a");
        defs_a.push(SourceDefinition::new(
            path_a.to_path_buf(),
            meta_a.clone(),
            limits,
        ));
        sources_a.insert(asset, PreparedAudioSource::Streamed(Arc::new(meta_a)));

        let fp_b = *VerifiedWavReader::open(path_b, limits)
            .expect("open wav b")
            .fingerprint();
        let meta_b = StreamedSourceMetadata::new(
            StreamSourceKey::new(STREAM_GEN_B, asset),
            RATE,
            RATE,
            STREAM_FRAMES as u64,
            STREAM_FRAMES as u64,
            hex_project::IDENTITY_CONVERSION,
            fp_b,
        )
        .expect("meta b");
        defs_b.push(SourceDefinition::new(
            path_b.to_path_buf(),
            meta_b.clone(),
            limits,
        ));
        sources_b.insert(asset, PreparedAudioSource::Streamed(Arc::new(meta_b)));
        streamed_tracks.push(track);
    }

    // 2 resident audio tracks with EQ8 + Saturator
    let mut resident_tracks = Vec::new();
    for idx in 0..2usize {
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: format!("resident {idx}"),
                    path: format!("memory/res-{idx}.wav").into(),
                    source_sample_rate: RATE,
                    source_frames: STREAM_FRAMES as u64,
                    playback_frames: STREAM_FRAMES as u64,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .expect("import resident track")
        else {
            panic!("expected imported resident track");
        };
        let frames: Vec<Frame> = (0..STREAM_FRAMES)
            .map(|n| {
                let phase = n as f32 * (0.02 + idx as f32 * 0.005);
                [phase.sin() * 0.08, (phase * 1.1).cos() * 0.08]
            })
            .collect();
        let audio = Audio::new(RATE, frames).expect("resident audio");
        sources_a.insert(asset, PreparedAudioSource::Resident(audio.clone()));
        sources_b.insert(asset, PreparedAudioSource::Resident(audio));

        let effect = if idx == 0 {
            hex_devices::eq8::EQ8_DEFINITION
                .default_state()
                .expect("eq8")
        } else {
            hex_devices::saturator::SATURATOR_DEFINITION
                .default_state()
                .expect("saturator")
        };
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: effect,
            }))
            .expect("insert resident effect");
        resident_tracks.push(track);
    }

    // 2 MIDI / instrument tracks with Arrangement + Session clips and Compressor
    let mut midi_tracks = Vec::new();
    for idx in 0..2usize {
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: format!("midi {idx}"),
            }))
            .expect("add midi track")
        else {
            panic!("expected midi track");
        };
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: hex_project::default_instrument_state().expect("instrument"),
                },
            ))
            .expect("insert instrument");
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: hex_devices::compressor::COMPRESSOR_DEFINITION
                    .default_state()
                    .expect("compressor"),
            }))
            .expect("insert midi effect");
        let Created::Clip(arr_clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(2).expect("2 beats"),
            }))
            .expect("place midi clip")
        else {
            panic!("expected midi clip");
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip: arr_clip,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(2).expect("2 beats"),
                pitch: 60 + (idx as u8) * 7,
                channel: 0,
                velocity: 80,
            }))
            .expect("add arrangement note");
        let Created::SessionClip(sess_clip) = editor
            .execute(Command::from(
                hex_project::ClipCommand::CreateSessionMidiClip {
                    track,
                    scene: scene_a,
                    name: format!("sess {idx}"),
                    source_length: BeatTime::from_quarters(2).expect("2 beats"),
                },
            ))
            .expect("create session clip")
        else {
            panic!("expected session clip");
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip: sess_clip,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(2).expect("2 beats"),
                pitch: 64 + (idx as u8) * 5,
                channel: 0,
                velocity: 75,
            }))
            .expect("add session note");
        midi_tracks.push(track);
    }

    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: LOOP_END,
            enabled: true,
        }))
        .expect("set loop region");

    let sine_table = Arc::new(SineTable::new());
    let store = ResidentDeviceAssets::default();

    // Open headless worker fixture WITH AudioWorkerPool (2 workers)
    let mut cfg_a = StreamConfig::with_pool_pages(16);
    cfg_a.source_scratch_frames = 8192;
    let mut stream_a = StreamRuntime::new(cfg_a, defs_a).expect("stream runtime a");
    stream_a
        .wait_until_ready(Duration::from_secs(5))
        .expect("stream a ready");
    let pair_a = stream_a.split().ok().expect("split stream a");

    let mut cfg_b = StreamConfig::with_pool_pages(16);
    cfg_b.source_scratch_frames = 8192;
    let mut stream_b = StreamRuntime::new(cfg_b, defs_b).expect("stream runtime b");
    stream_b
        .wait_until_ready(Duration::from_secs(5))
        .expect("stream b ready");
    let pair_b = stream_b.split().ok().expect("split stream b");

    let (mut output, mut backend) =
        worker_fixture::open_after_retirement_with_worker_pool(RATE, false, 2)
            .expect("open headless worker with pool");

    let control = output.publication.control().expect("control");
    control
        .configure_device_resource_publication_on_control(AudioStorageLedgerReservation {
            data_rows: 2048,
            handle_rows: 2048,
            root_rows: 128,
            max_retained_bytes: BUDGET_BYTES,
            max_construction_peak_bytes: BUDGET_BYTES,
        })
        .expect("configure device resources");
    control
        .configure_ordinary_streaming_on_control(
            AudioCandidateDomainReservation {
                max_retained_data_bytes: BUDGET_BYTES,
                max_construction_peak_data_bytes: BUDGET_BYTES,
            },
            8,
            256 * 1024,
        )
        .expect("configure streaming");

    let domain_a = control
        .register_audio_candidate_domain_with_readiness(
            pair_a,
            StreamReadinessReservation {
                extents_per_role: 8,
            },
        )
        .unwrap_or_else(|err| panic!("register domain a: {}", err.reason));
    let mut block = [[0.0_f32; 2]; BLOCK];
    measured_render(&mut backend, &mut block);

    let domain_b = control
        .register_audio_candidate_domain_with_readiness(
            pair_b,
            StreamReadinessReservation {
                extents_per_role: 8,
            },
        )
        .unwrap_or_else(|err| panic!("register domain b: {}", err.reason));
    measured_render(&mut backend, &mut block);

    let mut ed_rev = 1_u64;
    let (mut cur_rev, init_pb) = prepare_mixed(
        editor.project(),
        &sources_a,
        STREAM_GEN_A,
        &sine_table,
        &store,
        None,
    );
    let mut expected_rev = control
        .publish_with_admission_and_source_on_control(
            init_pb,
            PublicationPolicy::InheritRuntime,
            AudioSourceContext {
                project_generation: PROJECT_GEN,
                editor_revision: ed_rev,
            },
            |_| Ok::<_, ()>(()),
        )
        .expect("initial publish");

    let mut client = output.take_client().expect("client");
    client.command(PlaybackCommand::Play).expect("play");

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        measured_render(&mut backend, &mut block);
        let status = client.status().expect("status");
        if status.applied_revision.load(Acquire) == expected_rev
            && status.performance_frame.load(Acquire) > 0
        {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for readiness");
        thread::yield_now();
    }

    // Exercise loop wrap (LOOP_END = 1024 -> 10 blocks of 128 wraps past 1024)
    let mut heard_audio = false;
    for _ in 0..10 {
        measured_render(&mut backend, &mut block);
        heard_audio |= block.iter().flatten().any(|s| s.abs() > 1.0e-5);
    }
    assert!(heard_audio, "initial mixed workload must emit audible PCM");

    // Helper closure-style wait for a newly published revision
    let mut publish_and_wait = |editor: &Editor,
                                sources: &BTreeMap<AssetId, PreparedAudioSource>,
                                stream_gen: u64,
                                prev: &Arc<PreparedRevision>,
                                ed_rev: &mut u64|
     -> Arc<PreparedRevision> {
        *ed_rev += 1;
        let (next_rev, pb) = prepare_mixed(
            editor.project(),
            sources,
            stream_gen,
            &sine_table,
            &store,
            Some(prev),
        );
        let control = output.publication.control().expect("control");
        expected_rev = control
            .publish_with_admission_and_source_on_control(
                pb,
                PublicationPolicy::InheritRuntime,
                AudioSourceContext {
                    project_generation: PROJECT_GEN,
                    editor_revision: *ed_rev,
                },
                |_| Ok::<_, ()>(()),
            )
            .expect("publish candidate");
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            measured_render(&mut backend, &mut block);
            if output
                .publication
                .control()
                .expect("control")
                .status
                .applied_revision
                .load(Acquire)
                == expected_rev
            {
                break;
            }
            assert!(
                Instant::now() < wait_deadline,
                "timed out applying revision {expected_rev}"
            );
            thread::yield_now();
        }
        let control = output.publication.control().expect("control");
        control.reclaim();
        assert_eq!(control.unreturned_resident_graphs_on_control(), Some(1));
        next_rev
    };

    // 1. Gain + Mute + Solo edits
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTrackGains {
            gains: vec![(streamed_tracks[0], 0.7), (midi_tracks[0], 0.8)],
        }))
        .expect("gain edit");
    editor
        .execute(Command::from(hex_project::TrackCommand::Mute {
            track: resident_tracks[0],
            muted: true,
        }))
        .expect("mute edit");
    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: streamed_tracks[0],
            exclusive: false,
        }))
        .expect("solo on");
    cur_rev = publish_and_wait(&editor, &sources_a, STREAM_GEN_A, &cur_rev, &mut ed_rev);

    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: streamed_tracks[0],
            exclusive: false,
        }))
        .expect("solo off");
    cur_rev = publish_and_wait(&editor, &sources_a, STREAM_GEN_A, &cur_rev, &mut ed_rev);

    // 2. Scene launch + Tempo change + Undo + Redo
    client
        .session_command_with_ticket(SessionPlaybackCommand::LaunchScene {
            scene: scene_a,
            quantization: LaunchQuantization::Immediate,
        })
        .expect("launch scene");
    editor
        .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
            tempo: Tempo::new(135_000_000).expect("tempo"),
        }))
        .expect("tempo edit");
    cur_rev = publish_and_wait(&editor, &sources_a, STREAM_GEN_A, &cur_rev, &mut ed_rev);

    assert!(editor.undo(), "undo tempo edit");
    cur_rev = publish_and_wait(&editor, &sources_a, STREAM_GEN_A, &cur_rev, &mut ed_rev);

    assert!(editor.redo(), "redo tempo edit");
    cur_rev = publish_and_wait(&editor, &sources_a, STREAM_GEN_A, &cur_rev, &mut ed_rev);

    // 3. Live source replacement (domain A -> domain B) + off-callback retirement of domain A
    cur_rev = publish_and_wait(&editor, &sources_b, STREAM_GEN_B, &cur_rev, &mut ed_rev);
    {
        let control = output.publication.control().expect("control");
        assert!(control.retire_audio_candidate_domain(domain_a));
    }
    let retire_deadline = Instant::now() + Duration::from_secs(5);
    let report_a = loop {
        measured_render(&mut backend, &mut block);
        let control = output.publication.control().expect("control");
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain_a) {
            break report;
        }
        assert!(
            Instant::now() < retire_deadline,
            "domain_a retirement timed out"
        );
        thread::yield_now();
    };
    assert!(report_a.worker_joined && report_a.accounting_complete);
    assert_eq!(
        report_a.queued_pages_reclaimed
            + report_a.held_return_pages_reclaimed
            + report_a.worker_pages_reclaimed,
        report_a.page_buffers
    );

    // 4. Controlled fault injection: admission refusal, cancelled conditional, wrong generation
    {
        let (_, refused_pb) = prepare_mixed(
            editor.project(),
            &sources_b,
            STREAM_GEN_B,
            &sine_table,
            &store,
            Some(&cur_rev),
        );
        let control = output.publication.control().expect("control");
        assert!(matches!(
            control.publish_with_admission_and_source_on_control(
                refused_pb,
                PublicationPolicy::InheritRuntime,
                AudioSourceContext {
                    project_generation: PROJECT_GEN,
                    editor_revision: ed_rev + 1,
                },
                |_| Err::<(), _>("fault admission refusal"),
            ),
            Err(AdmittedPublishError::Admission { .. })
        ));
        assert_eq!(control.unreturned_resident_graphs_on_control(), Some(1));

        let fence = control
            .capture_fresh_runtime_fence()
            .expect("fresh runtime fence");
        let (_, cancelled_pb) = prepare_mixed(
            editor.project(),
            &sources_b,
            STREAM_GEN_B,
            &sine_table,
            &store,
            Some(&cur_rev),
        );
        let cancelled = control
            .publish_with_admission_and_source_on_control(
                cancelled_pb,
                PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
                AudioSourceContext {
                    project_generation: PROJECT_GEN,
                    editor_revision: ed_rev + 1,
                },
                |_| Ok::<_, ()>(()),
            )
            .expect("cancelled candidate");
        assert_eq!(
            control.cancel_fresh_runtime_publication(cancelled),
            FreshRuntimeCancellationResult::Cancelled
        );
        measured_render(&mut backend, &mut block);
        assert_eq!(
            client
                .status()
                .expect("status")
                .applied_revision
                .load(Acquire),
            expected_rev
        );
        assert_eq!(
            client.status().expect("status").rejected_revision(),
            Some((cancelled, PlaybackHandoffRejection::FreshRuntimeCancelled))
        );
        control.reclaim();
        assert_eq!(control.unreturned_resident_graphs_on_control(), Some(1));

        let (_, wrong_gen_pb) = prepare_mixed(
            editor.project(),
            &sources_b,
            STREAM_GEN_B,
            &sine_table,
            &store,
            Some(&cur_rev),
        );
        let wrong_rev = control
            .publish_with_admission_and_source_on_control(
                wrong_gen_pb,
                PublicationPolicy::InheritRuntime,
                AudioSourceContext {
                    project_generation: PROJECT_GEN + 50,
                    editor_revision: ed_rev + 1,
                },
                |_| Ok::<_, ()>(()),
            )
            .expect("wrong gen candidate");
        measured_render(&mut backend, &mut block);
        assert_eq!(
            client
                .status()
                .expect("status")
                .applied_revision
                .load(Acquire),
            expected_rev
        );
        assert_eq!(
            client.status().expect("status").rejected_revision(),
            Some((wrong_rev, PlaybackHandoffRejection::RuntimeFenceChanged))
        );
        control.reclaim();
        assert_eq!(control.unreturned_resident_graphs_on_control(), Some(1));
    }

    // 5. Clean shutdown & exact 1-to-1 reclamation of domain B and active graph
    let control = output.publication.control().expect("control");
    assert!(control.retire_audio_candidate_domain(domain_b));
    control.request_shutdown();
    let shutdown_deadline = Instant::now() + Duration::from_secs(5);
    let report_b = loop {
        measured_render(&mut backend, &mut block);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain_b)
            && control.unreturned_resident_graphs_on_control() == Some(0)
        {
            break report;
        }
        assert!(Instant::now() < shutdown_deadline, "shutdown timed out");
        thread::yield_now();
    };
    assert!(report_b.worker_joined && report_b.accounting_complete);
    assert_eq!(
        report_b.queued_pages_reclaimed
            + report_b.held_return_pages_reclaimed
            + report_b.worker_pages_reclaimed,
        report_b.page_buffers
    );
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(0));

    client.close();
    backend.close();
    output.publication.close();
    drop(output);

    // 6. Deterministic serial vs parallel (AudioWorkerPool) bit-exact PCM verification
    let mut resident_only_editor =
        Editor::new(Project::new(RATE).expect("project"), 16).expect("editor");
    let mut media = BTreeMap::new();
    for idx in 0..4usize {
        let Created::Imported { track, asset, .. } = resident_only_editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: format!("parity audio {idx}"),
                    path: format!("memory/parity-{idx}.wav").into(),
                    source_sample_rate: RATE,
                    source_frames: 2_048,
                    playback_frames: 2_048,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .expect("import parity audio")
        else {
            panic!("expected imported audio");
        };
        let frames: Vec<Frame> = (0..2_048)
            .map(|n| {
                let p = n as f32 * (0.017 + idx as f32 * 0.004);
                [p.sin() * 0.08, (p * 1.07).cos() * 0.08]
            })
            .collect();
        media.insert(asset, Audio::new(RATE, frames).expect("audio"));
        resident_only_editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: hex_devices::eq8::EQ8_DEFINITION
                    .default_state()
                    .expect("eq8"),
            }))
            .expect("insert eq8");
    }
    for idx in 0..4usize {
        let Created::Track(track) = resident_only_editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: format!("parity midi {idx}"),
            }))
            .expect("midi track")
        else {
            panic!("expected midi track");
        };
        resident_only_editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: hex_project::default_instrument_state().expect("inst"),
                },
            ))
            .expect("insert inst");
        let Created::Clip(clip) = resident_only_editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::ONE,
            }))
            .expect("midi clip")
        else {
            panic!("expected midi clip");
        };
        resident_only_editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 48 + idx as u8 * 7,
                channel: 0,
                velocity: 75,
            }))
            .expect("midi note");
    }
    let rev = Arc::new(
        PreparedRevision::prepare(resident_only_editor.project(), &media, sine_table, None)
            .expect("prepare parity rev"),
    );
    let mut serial = SessionPlayback::new(Arc::clone(&rev)).expect("serial");
    let mut parallel = SessionPlayback::new(rev).expect("parallel");
    let mut pool = AudioWorkerPool::new(2, RATE).expect("worker pool");
    serial.apply(SessionPlaybackCommand::Play).expect("play");
    parallel.apply(SessionPlaybackCommand::Play).expect("play");

    let mut serial_out = [[0.0_f32; 2]; BLOCK];
    let mut parallel_out = [[0.0_f32; 2]; BLOCK];
    let mut peak = 0.0_f32;
    for _ in 0..4 {
        serial.render(&mut serial_out).expect("serial render");
        parallel
            .render_with_wave_executor(&mut parallel_out, &mut pool)
            .expect("parallel render");
        for (s, p) in serial_out.iter().zip(parallel_out.iter()) {
            assert!(s[0].is_finite() && s[1].is_finite());
            assert_eq!(
                [s[0].to_bits(), s[1].to_bits()],
                [p[0].to_bits(), p[1].to_bits()],
                "serial vs parallel PCM must match bit-for-bit"
            );
            peak = peak.max(s[0].abs()).max(s[1].abs());
        }
    }
    assert!(peak > 1.0e-5, "parity mixed output must be audible");
}
