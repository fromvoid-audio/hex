//! Unsupported scalar offline capture refuses before resolving any file.
use super::*;
use hex_project::{Command, Created, Editor, Project};

#[test]
fn pitched_and_raw_file_pages_match_resident_and_validate_source_identity() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(pitched_and_raw_file_pages_case)
        .unwrap()
        .join()
        .unwrap();
}

fn pitched_and_raw_file_pages_case() {
    use hex_engine::native_device_resources::{PreparedDeviceResources, ResidentDeviceAssets};
    use std::collections::BTreeMap;
    const FRAMES: usize = 8192;
    let cancelled = AtomicBool::new(false);
    let dir = crate::test_temp::TestTempDir::new("hex-pitch-export");
    let path = dir.join("source.wav");
    let other_path = dir.join("other.wav");
    let pcm: Vec<_> = (0..FRAMES)
        .map(|n| {
            let sample = ((n as f32) * 0.071).sin() * 0.2;
            [sample, -sample]
        })
        .collect();
    for (target, scale) in [(&path, 1.0), (&other_path, 0.5)] {
        let mut offset = 0;
        hex_export::write_float_wav_new(target, 48_000, FRAMES as u64, &cancelled, |output| {
            let end = offset + output.len();
            for (dst, src) in output.iter_mut().zip(&pcm[offset..end]) {
                *dst = src.map(|x| x * scale);
            }
            offset += output.len();
            Ok(())
        })
        .unwrap();
    }
    let limits = hex_media::VerifiedWavReaderLimits::new(
        hex_media::WavReaderLimits::new(1 << 20, 65_536, 128, 4096),
        1 << 20,
    );
    let file = VerifiedAudioFile::inspect(path.clone(), 48_000, limits, || false).unwrap();
    let other = VerifiedAudioFile::inspect(other_path, 48_000, limits, || false).unwrap();
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: path.clone(),
            sample_rate: 48_000,
            frames: FRAMES as u64,
        }))
        .unwrap()
    else {
        panic!("audio fixture")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    let Created::Clip(pitched_clip) = editor
        .execute(Command::from(hex_project::ClipCommand::DuplicateClip(clip)))
        .unwrap()
    else {
        panic!("duplicate fixture")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
            clip: pitched_clip,
            cents: 700,
        }))
        .unwrap();
    let raw = file.source_metadata(asset, 7).unwrap();
    let pitched = raw
        .with_plain_pitch(700, hex_project::WarpResampler::V2)
        .unwrap();
    let sources = BTreeMap::from([(
        asset,
        hex_engine::compile::PreparedAudioSource::Streamed(Arc::new(raw.clone())),
    )]);
    let catalog = BTreeMap::from([(pitched.key(), Arc::new(pitched.clone()))]);
    let resources = PreparedDeviceResources::prepare_on_control(
        &ResidentDeviceAssets::default(),
        editor.project(),
        1 << 20,
        &cancelled,
    )
    .unwrap();
    let transforms = hex_engine::audio_transform::AudioTransformPreparation::default();
    let revision = Arc::new(
        hex_engine::PreparedRevision::prepare_with_prepared_pitch_sources_and_device_resources(
            editor.project(),
            hex_engine::PreparedPitchSources {
                sources: &sources,
                pitched: &catalog,
                expected_generation: 7,
            },
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(hex_devices::SineTable::new()),
                previous_session: None,
                transforms: &transforms,
                resources: &resources,
                max_scan_frames: 0,
                cancel: &cancelled,
            },
        )
        .unwrap(),
    );
    let resident = BTreeMap::from([(asset, hex_engine::Audio::new(48_000, pcm).unwrap())]);
    let oracle = Arc::new(
        hex_engine::PreparedRevision::prepare_with_device_resources(
            editor.project(),
            &resident,
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(hex_devices::SineTable::new()),
                previous_session: None,
                transforms: &transforms,
                resources: &resources,
                max_scan_frames: 0,
                cancel: &cancelled,
            },
        )
        .unwrap(),
    );
    let config = StreamConfig::with_pool_pages(4);
    assert!(
        VerifiedPages::capture_files(
            &revision,
            |_| Ok(&file),
            &[],
            DerivedCapture::Captured(&[]),
            Some(&path),
            config,
            &cancelled
        )
        .is_err()
    );
    assert!(
        VerifiedPages::capture_files(
            &revision,
            |key| if key.pitch().is_some() {
                Ok(&other)
            } else {
                Ok(&file)
            },
            &[],
            DerivedCapture::Captured(&[]),
            None,
            config,
            &cancelled
        )
        .is_err()
    );
    // Even byte-identical WAVs have distinct captured paths. A later clip
    // using the same compiled key must agree with the first binding.
    let twin_path = dir.join("same-bytes.wav");
    std::fs::copy(&path, &twin_path).unwrap();
    let twin = VerifiedAudioFile::inspect(twin_path, 48_000, limits, || false).unwrap();
    let mut repeated = Editor::new(editor.project().clone(), 1).unwrap();
    repeated
        .execute(Command::from(hex_project::ClipCommand::DuplicateClip(
            pitched_clip,
        )))
        .unwrap();
    let repeated =
        hex_engine::PreparedRevision::prepare_with_prepared_pitch_sources_and_device_resources(
            repeated.project(),
            hex_engine::PreparedPitchSources {
                sources: &sources,
                pitched: &catalog,
                expected_generation: 7,
            },
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(hex_devices::SineTable::new()),
                previous_session: None,
                transforms: &transforms,
                resources: &resources,
                max_scan_frames: 0,
                cancel: &cancelled,
            },
        )
        .unwrap();
    let mut saw_pitch = false;
    assert!(matches!(
        VerifiedPages::capture_files(
            &repeated,
            |key| {
                if key == pitched.key() && std::mem::replace(&mut saw_pitch, true) {
                    Ok(&twin)
                } else {
                    Ok(&file)
                }
            },
            &[],
            DerivedCapture::Captured(&[]),
            None,
            config,
            &cancelled
        ),
        Err(ExportError::Invalid("conflicting compiled export source"))
    ));
    let mut pages = VerifiedPages::capture_files(
        &revision,
        |_| Ok(&file),
        &[],
        DerivedCapture::Captured(&[]),
        None,
        config,
        &cancelled,
    )
    .unwrap();
    assert_eq!(pages.files.len(), 2);
    assert!(pages.files.capacity() < config.max_sources);
    assert!(pages.definitions.as_ref().unwrap().capacity() < config.max_sources);

    for start in [0, FRAMES as u64] {
        let mut actual =
            SessionPlayback::new_with_device_resources(Arc::clone(&revision), &resources).unwrap();
        let mut expected =
            SessionPlayback::new_with_device_resources(Arc::clone(&oracle), &resources).unwrap();
        for playback in [&mut actual, &mut expected] {
            playback
                .apply(hex_engine::SessionPlaybackCommand::Seek(start))
                .unwrap();
            playback
                .apply(hex_engine::SessionPlaybackCommand::Play)
                .unwrap();
        }
        let mut out = [[0.0; 2]; 193];
        let mut reference = [[0.0; 2]; 193];
        assert_eq!(
            hex_engine::PreparedPrerollPages::prepare_chunk(
                &mut pages,
                &actual,
                out.len(),
                &cancelled
            )
            .unwrap(),
            out.len()
        );
        actual.render_with_pages(&mut out, &mut pages).unwrap();
        hex_engine::PreparedPrerollPages::complete_chunk(&mut pages).unwrap();
        expected.render(&mut reference).unwrap();
        assert!(reference.iter().flatten().any(|sample| sample.abs() > 0.01));
        for (actual, expected) in out.iter().flatten().zip(reference.iter().flatten()) {
            assert!((actual - expected).abs() <= 1e-5, "{actual} != {expected}");
        }
    }
    pages.finish_pages(&cancelled).unwrap();
    let mut repitch_editor = Editor::new(editor.project().clone(), 8).unwrap();
    let warp = hex_project::default_audio_warp(
        repitch_editor.project().clip(clip).unwrap(),
        repitch_editor.project().tempo_map(),
        hex_project::WarpMode::RePitch,
    )
    .unwrap();
    repitch_editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(warp),
        }))
        .unwrap();
    let requirement = hex_engine::audio_transform::StreamedRepitchRequirement::new(
        &raw,
        repitch_editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap(),
        repitch_editor.project().tempo_map(),
        &cancelled,
    )
    .unwrap();
    let derived = requirement.metadata_for(&raw).unwrap();
    let mut derived_catalog = catalog.clone();
    derived_catalog.insert(derived.key(), Arc::new(derived.clone()));
    let repitched =
        hex_engine::PreparedRevision::prepare_with_prepared_pitch_sources_and_device_resources(
            repitch_editor.project(),
            hex_engine::PreparedPitchSources {
                sources: &sources,
                pitched: &derived_catalog,
                expected_generation: 7,
            },
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(hex_devices::SineTable::new()),
                previous_session: None,
                transforms: &transforms,
                resources: &resources,
                max_scan_frames: 0,
                cancel: &cancelled,
            },
        )
        .unwrap();
    let requirements = [requirement];
    assert!(
        VerifiedPages::capture_files(
            &repitched,
            |_| Ok(&file),
            &[],
            DerivedCapture::Captured(&[]),
            None,
            config,
            &cancelled
        )
        .is_err()
    );
    assert!(
        VerifiedPages::capture_files(
            &repitched,
            |_| Ok(&other),
            &requirements,
            DerivedCapture::Captured(&[]),
            None,
            config,
            &cancelled
        )
        .is_err()
    );
    let mut changed = Editor::new(repitch_editor.project().clone(), 8).unwrap();
    changed
        .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
            tempo: hex_project::Tempo::new(180_000_000).unwrap(),
        }))
        .unwrap();
    let changed_requirement = hex_engine::audio_transform::StreamedRepitchRequirement::new(
        &raw,
        changed.project().clip(clip).unwrap().audio_edit().unwrap(),
        changed.project().tempo_map(),
        &cancelled,
    )
    .unwrap();
    assert!(
        VerifiedPages::capture_files(
            &repitched,
            |_| Ok(&file),
            &[changed_requirement],
            DerivedCapture::Captured(&[]),
            None,
            config,
            &cancelled
        )
        .is_err()
    );
    let mut no_map_budget = config;
    no_map_budget.max_kernel_table_bytes = 0;
    assert!(
        VerifiedPages::capture_files(
            &repitched,
            |_| Ok(&file),
            &requirements,
            DerivedCapture::Captured(&[]),
            None,
            no_map_budget,
            &cancelled
        )
        .is_err()
    );
    let repitch_pages = VerifiedPages::capture_files(
        &repitched,
        |_| Ok(&file),
        &requirements,
        DerivedCapture::Captured(&[]),
        None,
        config,
        &cancelled,
    )
    .unwrap();
    assert!(
        repitch_pages
            .definitions
            .as_ref()
            .unwrap()
            .iter()
            .any(|definition| definition.key == derived.key())
    );
    #[cfg(unix)]
    assert!(file.has_unchanged_source_stamp());
    #[cfg(unix)]
    {
        assert!(file.shares_captured_source_stamp(&file.clone()));
        let independent = VerifiedAudioFile::inspect(
            path.clone(),
            file.project_rate(),
            file.reader_limits(),
            || false,
        )
        .unwrap();
        assert_eq!(independent, file);
        assert!(!file.shares_captured_source_stamp(&independent));
    }
    assert!(pages.finish_fresh_seek(&cancelled).is_ok());
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    let mut changed = std::fs::read(&path).unwrap();
    *changed.last_mut().unwrap() ^= 1;
    let replacement = path.with_extension("replacement");
    std::fs::write(&replacement, changed).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    std::fs::rename(replacement, &path).unwrap();
    assert!(!file.has_unchanged_source_stamp());
    assert!(pages.finish_fresh_seek(&cancelled).is_err());
    assert!(pages.finish_pages(&cancelled).is_err());
    // A verified variant sharing the same asset and path cannot vouch for
    // another binding with a different captured fingerprint.
    let replacement = VerifiedAudioFile::inspect(path, 48_000, limits, || false).unwrap();
    pages.files = vec![(raw.key(), replacement), (pitched.key(), file)];
    assert!(pages.finish_fresh_seek(&cancelled).is_err());
    assert!(pages.finish_pages(&cancelled).is_err());
    cancelled.store(true, std::sync::atomic::Ordering::Release);
    assert!(matches!(
        pages.finish_pages(&cancelled),
        Err(ExportError::Cancelled)
    ));
}

#[test]
fn scalar_offline_capture_refuses_before_source_resolution() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "parameter".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state(hex_engine::DeviceTypeId::from_static(
                "hex.utility",
            ))
            .unwrap(),
        }))
        .unwrap()
    else {
        panic!("device")
    };
    let source = hex_engine::ScalarSourceMetadata::new(
        hex_engine::ScalarSourceKey::new(1, 1, 1).unwrap(),
        hex_engine::ScalarSourceTarget::Device {
            device,
            target: hex_project::DeviceAutomationTarget::HostInputGain,
        },
        48_000,
        0,
        4,
        hex_engine::ScalarProjectionIdentity {
            version: hex_project::AUTOMATION_PROJECTION_VERSION,
            fingerprint: hex_storage::automation_draft::automation_projection_fingerprint(
                editor.project().tempo_map(),
            ),
        },
        hex_engine::ScalarFileIdentity {
            format_version: 2,
            file_bytes: 100,
            terminal_chain: [1; 32],
        },
    )
    .unwrap();
    let prepared = hex_engine::PreparedRevision::prepare_with_scalar_automation(
        editor.project(),
        &std::collections::BTreeMap::new(),
        Arc::new(hex_devices::SineTable::new()),
        None,
        hex_engine::ScalarAutomationBinding {
            device,
            target: hex_project::DeviceAutomationTarget::HostInputGain,
            source,
        },
    )
    .unwrap();
    let reads = std::cell::Cell::new(0);
    let result = VerifiedPages::capture_files(
        &prepared,
        |_| {
            reads.set(reads.get() + 1);
            Err(ExportError::Invalid("unexpected source resolution"))
        },
        &[],
        DerivedCapture::Captured(&[]),
        None,
        StreamConfig::with_pool_pages(3),
        &AtomicBool::new(false),
    );
    assert_eq!(reads.get(), 0);
    match result {
        Err(ExportError::Invalid(reason)) => {
            assert_eq!(reason, "offline scalar source capture is not prepared")
        }
        _ => panic!("scalar capture must refuse explicitly"),
    }
}

#[test]
fn history_seek_replays_verified_pages_and_effect_history() {
    run_history_seek(None);
}

#[test]
fn granular_history_seek_replays_tones_pages_and_effect_history() {
    run_history_seek(Some(hex_project::WarpMode::Tones { grain_ms: 32 }));
}
#[test]
fn granular_history_seek_replays_texture_pages_and_effect_history() {
    run_history_seek(Some(hex_project::WarpMode::Texture {
        grain_ms: 32,
        fluctuation: 35,
        seed: 42,
    }));
}

fn run_history_seek(mode: Option<hex_project::WarpMode>) {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || history_seek_case(mode))
        .unwrap()
        .join()
        .unwrap();
}

fn history_seek_case(mode: Option<hex_project::WarpMode>) {
    use hex_engine::native_device_resources::{PreparedDeviceResources, ResidentDeviceAssets};
    use hex_session::arrangement_seek::{ArrangementSeekMode, ArrangementSeekSpec};
    use hex_session::device_gesture::{ParameterId, ParameterValue};
    use std::collections::BTreeMap;
    let cancelled = AtomicBool::new(false);
    let path = crate::test_temp::TestTempFile::new("hex-history-pages", ".wav");
    let frames = 32_768;
    let pcm = vec![[0.25, -0.125]; frames];
    let mut offset = 0;
    hex_export::write_float_wav_new(&path, 48_000, frames as u64, &cancelled, |output| {
        output.copy_from_slice(&pcm[offset..offset + output.len()]);
        offset += output.len();
        Ok(())
    })
    .unwrap();
    let file = VerifiedAudioFile::inspect(
        path.to_path_buf(),
        48_000,
        hex_media::VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(1 << 20, 65_536, 128, 4096),
            1 << 20,
        ),
        || false,
    )
    .unwrap();
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported { track, clip, asset } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "verified".into(),
            path: path.clone(),
            sample_rate: 48_000,
            frames: frames as u64,
        }))
        .unwrap()
    else {
        panic!("audio import")
    };
    let filter = hex_engine::default_native_device_state(hex_engine::DeviceTypeId::from_static(
        "hex.utility",
    ))
    .unwrap();
    let filter = hex_engine::patch_native_device_parameter(
        &filter,
        ParameterId::new(11).unwrap(),
        ParameterValue::Bool(true),
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: filter.clone(),
        }))
        .unwrap();
    let Created::ReturnTrack(return_track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "tail".into(),
        }))
        .unwrap()
    else {
        panic!("return")
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track,
                before: None,
                state: filter,
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track,
            return_track,
            gain: 0.5,
        }))
        .unwrap();
    let instrument = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
    )
    .unwrap();
    let instrument = hex_engine::patch_native_device_parameter_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        &instrument,
        ParameterId::new(78).unwrap(),
        ParameterValue::Float(0.3),
    )
    .unwrap();
    let Created::Track(midi) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "feedback".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: instrument,
            },
        ))
        .unwrap()
    else {
        panic!("instrument track")
    };
    let Created::Clip(midi_clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: midi,
            start: hex_project::BeatTime::ZERO,
            length: hex_project::BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("midi clip")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: midi_clip,
            start: hex_project::BeatTime::ZERO,
            duration: hex_project::BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    if let Some(mode) = mode {
        editor
            .execute(Command::from(hex_project::ClipCommand::SetClipFades {
                clip,
                fade_in: 0,
                fade_out: 0,
            }))
            .unwrap();
        let warp = hex_project::default_audio_warp(
            editor.project().clip(clip).unwrap(),
            editor.project().tempo_map(),
            mode,
        )
        .unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
                clip,
                settings: Some(warp),
            }))
            .unwrap();
    }
    let project = editor.project();
    let resources = PreparedDeviceResources::prepare_on_control(
        &ResidentDeviceAssets::default(),
        project,
        1 << 20,
        &cancelled,
    )
    .unwrap();
    let sources = BTreeMap::from([(
        asset,
        hex_engine::compile::PreparedAudioSource::Streamed(Arc::new(
            file.source_metadata(asset, 1).unwrap(),
        )),
    )]);
    let raw = file.source_metadata(asset, 1).unwrap();
    let granular_requirements = if mode.is_some() {
        vec![
            hex_engine::audio_transform::StreamedGranularRequirement::new(
                &raw,
                project.clip(clip).unwrap().audio_edit().unwrap(),
                project.tempo_map(),
                &cancelled,
            )
            .unwrap(),
        ]
    } else {
        Vec::new()
    };
    let derived = granular_requirements
        .iter()
        .map(|requirement| {
            let metadata = requirement.metadata_for(&raw).unwrap();
            (metadata.key(), Arc::new(metadata))
        })
        .collect();
    let revision = Arc::new(
        hex_engine::PreparedRevision::prepare_with_prepared_pitch_sources_and_device_resources(
            project,
            hex_engine::PreparedPitchSources {
                sources: &sources,
                pitched: &derived,
                expected_generation: 1,
            },
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(hex_devices::SineTable::new()),
                previous_session: None,
                transforms: &hex_engine::audio_transform::AudioTransformPreparation::default(),
                resources: &resources,
                max_scan_frames: 0,
                cancel: &cancelled,
            },
        )
        .unwrap(),
    );
    let resident = BTreeMap::from([(asset, hex_engine::Audio::new(48_000, pcm).unwrap())]);
    let oracle_revision = Arc::new(
        hex_engine::PreparedRevision::prepare_with_device_resources(
            project,
            &resident,
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(hex_devices::SineTable::new()),
                previous_session: None,
                transforms: &hex_engine::audio_transform::AudioTransformPreparation::default(),
                resources: &resources,
                max_scan_frames: 0,
                cancel: &cancelled,
            },
        )
        .unwrap(),
    );
    for section in [
        None,
        Some(hex_project::LoopRegion::new(512, 4096, true).unwrap()),
    ] {
        let mut on_pcm = None;
        for note_chase in [hex_engine::NoteChase::On, hex_engine::NoteChase::Off] {
            let mut oracle = if let Some(region) = section {
                SessionPlayback::prepare_section_arrangement_preroll_with_note_chase(
                    Arc::clone(&oracle_revision), Some(&resources), region, 0, note_chase, &cancelled,
                )
            } else {
                SessionPlayback::prepare_interactive_arrangement_preroll_with_device_resources_and_note_chase(
                    Arc::clone(&oracle_revision), &resources, 512, 0, true, note_chase, &cancelled,
                )
            }.unwrap();
            let mut expected = [[0.0; 2]; 193];
            oracle.render(&mut expected).unwrap();
            let spec = ArrangementSeekSpec {
                note_chase,
                mode: section.map_or(
                    ArrangementSeekMode::Interactive,
                    ArrangementSeekMode::SectionLoop,
                ),
                generation: 7,
                revision: 17,
                prepared_revision: Arc::clone(&revision),
                destination_frame: 512,
                work_budget_frames: 0,
                start_playing: true,
            };
            let mut actual = prepare_file_seek_runtime(
                &spec,
                &resources,
                hex_engine::AudioSourceContext {
                    project_generation: 7,
                    editor_revision: 17,
                },
                |_| Ok(&file),
                &[],
                &granular_requirements,
                &cancelled,
            )
            .unwrap();
            let mut pages = VerifiedPages::capture_files(
                &revision,
                |_| Ok(&file),
                &[],
                DerivedCapture::Captured(&granular_requirements),
                None,
                StreamConfig::with_pool_pages(3),
                &cancelled,
            )
            .unwrap();
            let count = hex_engine::PreparedPrerollPages::prepare_chunk(
                &mut pages, &actual, 193, &cancelled,
            )
            .unwrap();
            assert_eq!(count, 193);
            let mut rendered = [[0.0; 2]; 193];
            actual.render_with_pages(&mut rendered, &mut pages).unwrap();
            hex_engine::PreparedPrerollPages::complete_chunk(&mut pages).unwrap();
            pages.finish_pages(&cancelled).unwrap();
            assert_eq!(
                rendered, expected,
                "ordinary page seek policy={note_chase:?}, section={section:?}"
            );
            if note_chase == hex_engine::NoteChase::On {
                on_pcm = Some(rendered);
            } else {
                assert_ne!(
                    on_pcm.unwrap(),
                    rendered,
                    "held Operator note makes the policy observable"
                );
            }
        }
    }
    for (destination, playing) in [(512, true), (24_004, false)] {
        let mut oracle =
            SessionPlayback::new_with_device_resources(Arc::clone(&oracle_revision), &resources)
                .unwrap();
        oracle
            .apply(hex_engine::SessionPlaybackCommand::Play)
            .unwrap();
        for chunk in vec![[0.0; 2]; destination].chunks_mut(127) {
            oracle.render(chunk).unwrap();
        }
        let mut expected = [[0.0; 2]; 193];
        oracle.render(&mut expected).unwrap();
        let spec = ArrangementSeekSpec {
            note_chase: hex_engine::NoteChase::On,
            mode: ArrangementSeekMode::HistoryPreservingInteractive,
            generation: 7,
            revision: 17,
            prepared_revision: Arc::clone(&revision),
            destination_frame: destination as u64,
            work_budget_frames: destination as u64,
            start_playing: playing,
        };
        let mut actual = prepare_file_seek_runtime(
            &spec,
            &resources,
            hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 17,
            },
            |_| Ok(&file),
            &[],
            &granular_requirements,
            &cancelled,
        )
        .unwrap();
        if !playing {
            actual
                .apply(hex_engine::SessionPlaybackCommand::Play)
                .unwrap();
        }
        let mut pages = VerifiedPages::capture_files(
            &revision,
            |_| Ok(&file),
            &[],
            DerivedCapture::Captured(&granular_requirements),
            None,
            StreamConfig::with_pool_pages(3),
            &cancelled,
        )
        .unwrap();
        let mut rendered = [[0.0; 2]; 193];
        let count =
            hex_engine::PreparedPrerollPages::prepare_chunk(&mut pages, &actual, 193, &cancelled)
                .unwrap();
        assert_eq!(count, 193);
        actual.render_with_pages(&mut rendered, &mut pages).unwrap();
        hex_engine::PreparedPrerollPages::complete_chunk(&mut pages).unwrap();
        pages.finish_pages(&cancelled).unwrap();
        assert_eq!(
            rendered, expected,
            "page-replayed feedback and Track/Return history at {destination}"
        );
    }

    let spec = ArrangementSeekSpec {
        note_chase: hex_engine::NoteChase::On,
        mode: ArrangementSeekMode::HistoryPreservingInteractive,
        generation: 7,
        revision: 17,
        prepared_revision: Arc::clone(&revision),
        destination_frame: 512,
        work_budget_frames: 512,
        start_playing: true,
    };
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 17,
    };
    let resolutions = std::cell::Cell::new(0);
    let contradictory = ArrangementSeekSpec {
        note_chase: hex_engine::NoteChase::Off,
        ..spec.clone()
    };
    assert!(
        prepare_file_seek_runtime(
            &contradictory,
            &resources,
            context,
            |_| {
                resolutions.set(resolutions.get() + 1);
                Ok(&file)
            },
            &[],
            &[],
            &cancelled,
        )
        .is_err()
    );
    assert_eq!(
        resolutions.get(),
        0,
        "contradictory history policy refuses before resolving files"
    );
    assert!(
        prepare_file_seek_runtime(
            &spec,
            &resources,
            hex_engine::AudioSourceContext {
                project_generation: 8,
                ..context
            },
            |_| {
                resolutions.set(resolutions.get() + 1);
                Ok(&file)
            },
            &[],
            &[],
            &cancelled
        )
        .is_err()
    );
    assert_eq!(resolutions.get(), 0);
    assert!(matches!(
        prepare_file_seek_runtime(
            &spec,
            &resources,
            context,
            |_| Ok(&file),
            &[],
            &[],
            &AtomicBool::new(true)
        ),
        Err(hex_engine::ArrangementPrerollError::Cancelled)
    ));
    assert!(
        prepare_file_seek_runtime(
            &spec,
            &resources,
            context,
            |_| Err(ExportError::Invalid("fixture binding unavailable")),
            &[],
            &[],
            &cancelled
        )
        .is_err()
    );
    // Captured facts never refresh after mutation. Refusal returns no candidate,
    // and the private page owner joins during control-side error unwinding.
    std::fs::write(&path, b"changed fixture").unwrap();
    assert!(
        prepare_file_seek_runtime(
            &spec,
            &resources,
            context,
            |_| Ok(&file),
            &[],
            &[],
            &cancelled
        )
        .is_err()
    );
    if mode.is_some() {
        std::fs::remove_file(&path).unwrap();
        let mut quoted = VerifiedPages::capture_files(
            &revision,
            |_| Ok(&file),
            &[],
            DerivedCapture::Captured(&granular_requirements),
            None,
            StreamConfig::initial(),
            &cancelled,
        )
        .unwrap();
        let bytes = quoted.storage_bytes().unwrap();
        assert!(
            bytes > 32 * 1024 * 1024
                && bytes < crate::audio_policy::GranularPolicy::initial().max_construction_bytes
        );
        assert!(
            quoted.ensure_runtime(&cancelled, 1).is_err(),
            "only runtime construction may discover missing source I/O"
        );
    }
}

#[test]
fn multi_source_streamed_export_reclaims_full_pool_without_capacity_exhausted() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(multi_source_streamed_export_case)
        .unwrap()
        .join()
        .unwrap();
}

fn multi_source_streamed_export_case() {
    use hex_engine::native_device_resources::{PreparedDeviceResources, ResidentDeviceAssets};
    use std::collections::BTreeMap;

    const TRACKS: usize = 4;
    const FRAMES: usize = hex_engine::STREAM_PAGE_FRAMES * 4;
    let cancelled = AtomicBool::new(false);
    let dir = crate::test_temp::TestTempDir::new("hex-multi-source-full-pool");
    let limits = hex_media::VerifiedWavReaderLimits::new(
        hex_media::WavReaderLimits::new(16 << 20, 65_536, 128, 4096),
        16 << 20,
    );

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut files = BTreeMap::new();
    let mut sources = BTreeMap::new();

    for track_idx in 0..TRACKS {
        let path = dir.join(format!("track-{track_idx}.wav"));
        let amp = 0.1 * (track_idx as f32 + 1.0);
        let mut offset = 0;
        hex_export::write_float_wav_new(&path, 48_000, FRAMES as u64, &cancelled, |output| {
            for (i, frame) in output.iter_mut().enumerate() {
                let sample = ((offset + i) as f32 * 0.01 * (track_idx as f32 + 1.0)).sin() * amp;
                *frame = [sample, -sample];
            }
            offset += output.len();
            Ok(())
        })
        .unwrap();
        let file = VerifiedAudioFile::inspect(path.clone(), 48_000, limits, || false).unwrap();
        let Created::Imported { clip, asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: format!("track {track_idx}"),
                path,
                sample_rate: 48_000,
                frames: FRAMES as u64,
            }))
            .unwrap()
        else {
            panic!("audio fixture")
        };
        editor
            .execute(Command::from(hex_project::ClipCommand::SetClipFades {
                clip,
                fade_in: 0,
                fade_out: 0,
            }))
            .unwrap();
        let raw = file.source_metadata(asset, 9).unwrap();
        sources.insert(
            asset,
            hex_engine::compile::PreparedAudioSource::Streamed(Arc::new(raw)),
        );
        files.insert(asset, file);
    }

    let resources = PreparedDeviceResources::prepare_on_control(
        &ResidentDeviceAssets::default(),
        editor.project(),
        1 << 20,
        &cancelled,
    )
    .unwrap();
    let transforms = hex_engine::audio_transform::AudioTransformPreparation::default();
    let revision = Arc::new(
        hex_engine::PreparedRevision::prepare_with_prepared_pitch_sources_and_device_resources(
            editor.project(),
            hex_engine::PreparedPitchSources {
                sources: &sources,
                pitched: &BTreeMap::new(),
                expected_generation: 9,
            },
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(hex_devices::SineTable::new()),
                previous_session: None,
                transforms: &transforms,
                resources: &resources,
                max_scan_frames: 0,
                cancel: &cancelled,
            },
        )
        .unwrap(),
    );
    // Pool of 10 buffers (cache_capacity = 9 >= TRACKS + 2): fills on page 2
    // so every subsequent page crossing demands 4 missing pages at once with a
    // full cache. Without bounded eviction/admission, the worker immediately
    // emits `StreamFailureKind::CapacityExhausted`.
    let mut pages = VerifiedPages::capture_files(
        &revision,
        |key| {
            files
                .get(&key.asset())
                .ok_or(ExportError::Invalid("missing fixture file"))
        },
        &[],
        DerivedCapture::Captured(&[]),
        None,
        StreamConfig::with_pool_pages(10),
        &cancelled,
    )
    .unwrap();

    let mut playback =
        SessionPlayback::new_with_device_resources(Arc::clone(&revision), &resources).unwrap();
    playback
        .apply(hex_engine::SessionPlaybackCommand::Play)
        .unwrap();
    let mut out = [[0.0; 2]; 1024];
    let mut rendered = 0;
    let mut non_zero = false;
    while rendered < FRAMES {
        let remaining = (FRAMES - rendered).min(out.len());
        let chunk = hex_engine::PreparedPrerollPages::prepare_chunk(
            &mut pages, &playback, remaining, &cancelled,
        )
        .expect("multi-track streamed export must not exhaust fixed pool resources");
        assert!(chunk > 0);
        playback
            .render_with_pages(&mut out[..chunk], &mut pages)
            .unwrap();
        hex_engine::PreparedPrerollPages::complete_chunk(&mut pages).unwrap();
        if out[..chunk]
            .iter()
            .flatten()
            .any(|sample| sample.abs() > 0.01)
        {
            non_zero = true;
        }
        rendered += chunk;
    }
    assert!(non_zero);
    pages.finish_pages(&cancelled).unwrap();
}
