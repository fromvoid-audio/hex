use super::*;

#[test]
fn resident_sink_opens_and_publishes_audible_retained_receiver() {
    let files = sampler_export::tests::Files::new(false);
    let path = files.source().with_file_name("retained.hex");
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
    let hex_project::Created::Track(receiver) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "receiver".into(),
        }))
        .unwrap()
    else {
        panic!("receiver")
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: receiver,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap();
    let source = editor
        .project()
        .track(receiver)
        .unwrap()
        .source_id()
        .unwrap();
    let hex_project::Created::Track(peer) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "peer".into(),
        }))
        .unwrap()
    else {
        panic!("peer")
    };
    editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track: peer,
                source: Some(source),
            },
        ))
        .unwrap();
    let hex_project::Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: peer,
            start: hex_project::BeatTime::ZERO,
            length: hex_project::BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: hex_project::BeatTime::ZERO,
            duration: hex_project::BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    let mut snapshot = editor.project().snapshot();
    snapshot.retained_source_paths.push(receiver.value());
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let original = hex_storage::encode(&project).unwrap();
    std::fs::write(&path, &original).unwrap();

    let observed = Arc::new(Observed::default());
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        8_000_000,
        None,
        Box::new(OfflineSink {
            observed: Arc::clone(&observed),
            pending: None,
        }),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: retained,
                max_construction_peak_bytes: retained
                    + hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
            },
            max_scan_frames: 8_000_000,
        },
    )
    .unwrap();
    sampler_export::tests::event(&service);
    observed
        .render_for_switch_test
        .store(true, Ordering::Release);
    service.submit(Request::Open(path.clone())).unwrap();
    let opened = sampler_export::tests::event(&service);
    assert!(opened.error.is_none(), "{:?}", opened.error);
    let (project, _) = project.with_shared_sources_on_groups();
    assert_eq!(opened.state.project.snapshot(), project.snapshot());
    assert_eq!(std::fs::read(path).unwrap(), original);
    assert!(
        observed
            .switch_peaks
            .lock()
            .unwrap()
            .iter()
            .any(|(_, peak)| *peak > 0.0)
    );
}

struct StreamedOpenSink {
    inner: OfflineSink,
    reservation: SourcePlanReservation,
}

impl WorkerAudioSink for StreamedOpenSink {
    fn resident_publication_enabled(&self) -> bool {
        true
    }
    fn resident_admission(&self) -> [DeviceResourceAdmission<'_>; 3] {
        self.inner.resident_admission()
    }
    fn native_sampler_hold(&self) -> NativeSamplerReservationHold {
        self.inner.native_sampler_hold()
    }
    fn ordinary_source_reservation(&self) -> Option<SourcePlanReservation> {
        Some(self.reservation)
    }
    fn initialize(&mut self, shutdown: &AtomicBool) -> Result<u32, String> {
        self.inner.initialize(shutdown)
    }
    fn canonical_changed(&mut self, source: Arc<CanonicalAudioSourceSnapshot>) {
        self.inner.canonical_changed(source);
    }
    fn poll(&mut self) {
        self.inner.poll();
    }
    fn close(&mut self) {
        self.inner.close();
    }
    fn prepare_resident_file_metadata(
        &mut self,
        input: crate::service::audio_sink::ResidentFileInput<'_>,
    ) -> Result<Option<crate::service::audio_sink::ResidentFileMetadata>, String> {
        if input.files.is_empty() {
            return Ok(None);
        }
        let mut sources = std::collections::BTreeMap::new();
        for (id, file) in input.files {
            sources.insert(
                *id,
                Arc::new(
                    file.source_metadata(*id, input.semantic_source_epoch)
                        .map_err(|e| e.to_string())?,
                ),
            );
        }
        crate::service::audio_sink::ResidentFileMetadata::new(input.semantic_source_epoch, sources)
            .map(Some)
    }
    fn publish_resident_transition(
        &mut self,
        request: crate::service::ResidentPublicationRequest<'_>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
        self.inner.publish_resident(request, admit)
    }
}

fn streamed_open_service(max_resident_frames: u64) -> Service {
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 4;
    let reservation = SourcePlanReservation {
        reader: hex_media::VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(
                crate::MAX_STREAMED_FILE_BYTES,
                crate::MAX_STREAMED_SOURCE_FRAMES,
                4_096,
                4_096,
            ),
            1024 * 1024,
        ),
        max_retained_sources: 32,
        max_path_bytes: 1024 * 1024,
        max_manifest_bytes: 4 * 1024 * 1024,
    }
    .validate()
    .unwrap();
    Service::with_audio_sink_and_native_reservation(
        16,
        max_resident_frames,
        None,
        Box::new(StreamedOpenSink {
            inner: OfflineSink {
                observed: Arc::new(Observed::default()),
                pending: None,
            },
            reservation,
        }),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 1024,
                handle_rows: 128,
                root_rows: 128,
                max_retained_bytes: retained,
                max_construction_peak_bytes: retained
                    + hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
            },
            max_scan_frames: 8_000_000,
        },
    )
    .unwrap()
}

#[test]
fn open_prepares_older_effect_automation_without_rewriting_the_document() {
    use hex_devices::utility::{UTILITY_TYPE_ID, parameter};
    use hex_project::{
        AutomationCommand, AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime,
        DeviceCommand, Editor, Project,
    };

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    // Utility v1 ends after the first 19 bytes of the current settings.
    let current = hex_engine::default_native_device_state(UTILITY_TYPE_ID).unwrap();
    let state = hex_lattice_contract::NativeDeviceState::new(
        UTILITY_TYPE_ID,
        1,
        current.payload()[..19].to_vec(),
    )
    .unwrap()
    .with_output_gain_db(-3.)
    .unwrap();
    let hex_project::Created::Device(device) = editor
        .execute(Command::from(DeviceCommand::InsertMainDevice {
            before: None,
            state,
        }))
        .unwrap()
    else {
        panic!("main effect")
    };
    editor
        .execute(Command::from(AutomationCommand::ReplaceDeviceAutomation {
            device,
            parameter: parameter::GAIN,
            points: vec![AutomationPoint {
                beat: BeatTime::ZERO,
                value: AutomationValue::new(0.5).unwrap(),
                outgoing: AutomationInterpolation::Step,
            }],
        }))
        .unwrap();

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("older-effect.hex");
    let original = hex_storage::encode(editor.project()).unwrap();
    std::fs::write(&path, &original).unwrap();
    let service = streamed_open_service(8_000_000);
    sampler_export::tests::event(&service);
    service.submit(Request::Open(path.clone())).unwrap();
    let opened = sampler_export::tests::event(&service);
    assert!(opened.error.is_none(), "{:?}", opened.error);
    assert!(opened.open_complete && opened.project_replaced);
    assert_eq!(opened.state.project.as_ref(), editor.project());
    assert_eq!(std::fs::read(path).unwrap(), original);
}

fn write_pcm16_wav(path: &std::path::Path, rate: u32, frames: usize) {
    let data = u32::try_from(frames * 4).unwrap();
    let mut bytes = Vec::with_capacity(44 + data as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&rate.to_le_bytes());
    bytes.extend_from_slice(&(rate * 4).to_le_bytes());
    bytes.extend_from_slice(&4_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data.to_le_bytes());
    for i in 0..frames {
        let sample = ((i as i32 * 97) % 16_384) as i16;
        bytes.extend_from_slice(&sample.to_le_bytes());
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn opening_another_project_with_resampled_predecessor_spills_instead_of_frame_limit() {
    let files = sampler_export::tests::Files::new(false);
    let dir = files.source().parent().unwrap();
    // 44.1 kHz -> 48 kHz keeps both 441 source frames and 480 playback frames
    // (921 total resident frames). Only the 480 playback frames appear in the
    // active snapshot's kept phase; the 441 source frames appear in peak/construction.
    let resampled_a = dir.join("track_a_44k.wav");
    write_pcm16_wav(&resampled_a, 44_100, 441);
    let plain_b = dir.join("track_b_48k.wav");
    write_pcm16_wav(&plain_b, 48_000, 600);

    // Save Project B (600 plain 48 kHz frames) cleanly on a separate session.
    let project_b_path = dir.join("project_b.hex");
    {
        let mut s = Session::new(48_000, 8, 10_000).unwrap();
        let decoded = hex_media::decode_wav_file(
            &plain_b,
            hex_media::Limits::new(IMPORT_FILE_LIMIT, IMPORT_FRAME_LIMIT),
        )
        .unwrap();
        let prepared = PreparedImport::at_rate(
            decoded,
            48_000,
            hex_media::ResampleLimits {
                max_source_frames: IMPORT_FRAME_LIMIT,
                max_output_frames: IMPORT_FRAME_LIMIT,
            },
        )
        .unwrap();
        s.import(prepared).unwrap();
        hex_storage::save_new(&project_b_path, s.project()).unwrap();
    }

    // Cap at 1_200 frames: Project A uses 921 resident frames (441 source + 480 playback).
    // Without construction_frames in replacement_frame_allowance, 1_200 - 480 = 720 >= 600
    // would decode Project B resident and fail with "resident audio frame limit reached"
    // at 921 + 600 = 1_521 > 1_200.
    let service = streamed_open_service(1_200);
    let _ = sampler_export::tests::event(&service);
    service.submit(Request::Import(resampled_a)).unwrap();
    let imported = sampler_export::tests::event(&service);
    assert!(imported.error.is_none(), "{:?}", imported.error);

    service.submit(Request::Open(project_b_path)).unwrap();
    let opened = sampler_export::tests::event(&service);
    assert!(
        opened.error.is_none(),
        "opening another project must spill plain media instead of failing: {:?}",
        opened.error
    );
    assert!(opened.project_replaced);
    assert_eq!(opened.state.project.tracks().len(), 1);
}

#[test]
fn opening_another_project_with_transformed_and_plain_clips_spills_plain_assets() {
    let files = sampler_export::tests::Files::new(false);
    let dir = files.source().parent().unwrap();
    let wav_a = dir.join("predecessor_48k.wav");
    write_pcm16_wav(&wav_a, 48_000, 600);
    let wav_b_plain = dir.join("b_plain_48k.wav");
    write_pcm16_wav(&wav_b_plain, 48_000, 400);
    let wav_b_rev = dir.join("b_rev_48k.wav");
    write_pcm16_wav(&wav_b_rev, 48_000, 300);

    // Build Project B: one plain 400-frame clip + one reversed 300-frame clip
    // (the reversed clip allocates an additional 300-frame derived buffer on compile).
    let project_b_path = dir.join("project_b_mixed.hex");
    {
        let mut s = Session::new(48_000, 8, 10_000).unwrap();
        for wav in [&wav_b_plain, &wav_b_rev] {
            let decoded = hex_media::decode_wav_file(
                wav,
                hex_media::Limits::new(IMPORT_FILE_LIMIT, IMPORT_FRAME_LIMIT),
            )
            .unwrap();
            let prepared = PreparedImport::at_rate(
                decoded,
                48_000,
                hex_media::ResampleLimits {
                    max_source_frames: IMPORT_FRAME_LIMIT,
                    max_output_frames: IMPORT_FRAME_LIMIT,
                },
            )
            .unwrap();
            s.import(prepared).unwrap();
        }
        let warp_clip = s.project().tracks()[1].clips()[0].id();
        let warp = hex_project::default_audio_warp(
            s.project().clip(warp_clip).unwrap(),
            s.project().tempo_map(),
            hex_project::WarpMode::Beats {
                preserve: hex_project::BeatsPreserve::Transients,
                tail: hex_project::BeatsTail::Forward,
                decay: 100,
            },
        )
        .unwrap();
        s.command(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip: warp_clip,
            settings: Some(warp),
        }))
        .unwrap();
        s.command(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
            clip: warp_clip,
            cents: 200,
        }))
        .unwrap();
        hex_storage::save_new(&project_b_path, s.project()).unwrap();
    }

    // Cap at 1_400 frames: Project A holds 600 frames.
    // Raw assets of Project B are 400 + 300 = 700 (600 + 700 = 1_300 <= 1_400),
    // but compiling the Beats-warped pitched clip adds 300 derived frames (1_600 > 1_400).
    // Spilling the plain 400-frame asset leaves 600 + 300 + 300 = 1_200 <= 1_400.
    let service = streamed_open_service(1_400);
    let _ = sampler_export::tests::event(&service);
    service.submit(Request::Import(wav_a)).unwrap();
    let imported = sampler_export::tests::event(&service);
    assert!(imported.error.is_none(), "{:?}", imported.error);

    service.submit(Request::Open(project_b_path)).unwrap();
    let opened = sampler_export::tests::event(&service);
    assert!(
        opened.error.is_none(),
        "opening mixed project must spill plain assets for transform headroom: {:?}",
        opened.error
    );
    assert!(opened.project_replaced);
    assert_eq!(opened.state.project.tracks().len(), 2);
}
