//! Control-worker consent preserves the older file until an explicit save.
use super::*;
use std::{fs, sync::atomic::AtomicU64};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Files(PathBuf);
impl Files {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "hex-format-upgrade-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn next(service: &Service) -> Event {
    service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap()
}
fn request(service: &Service, request: Request) -> Event {
    service.submit(request).unwrap();
    next(service)
}

fn load_confirmed_upgrade(
    path: &std::path::Path,
    expected: &hex_project::Project,
) -> hex_project::Project {
    let bytes = fs::read(path).unwrap();
    let document: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        document["version"],
        hex_storage::ASSET_FINGERPRINT_SCHEMA_VERSION
    );
    assert!(
        document["capabilities"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("asset_fingerprints"))
    );
    let fingerprints = expected
        .assets()
        .map(|asset| {
            let path = asset.path();
            let length = fs::metadata(path).unwrap().len();
            (
                asset.id(),
                hex_media::source_file_fingerprint(path, length, || false).unwrap(),
            )
        })
        .collect::<Vec<_>>();
    let loaded = hex_storage::load(path).unwrap();
    assert_eq!(
        loaded,
        expected
            .clone()
            .with_asset_fingerprints(fingerprints)
            .unwrap()
    );
    loaded
}

#[test]
fn shared_source_opens_on_a_group_and_leaves_the_original_file_alone() {
    let files = Files::new();
    let path = files.0.join("retained.hex");
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next(&service);
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(32_000).unwrap(), 8).unwrap();
    let hex_project::Created::Track(track) = editor
        .execute(hex_project::Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "receiver".into(),
            },
        ))
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(hex_project::Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap();
    let source = editor.project().track(track).unwrap().source_id().unwrap();
    let hex_project::Created::Track(peer) = editor
        .execute(hex_project::Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "peer".into(),
            },
        ))
        .unwrap()
    else {
        panic!("peer")
    };
    editor
        .execute(hex_project::Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track: peer,
                source: Some(source),
            },
        ))
        .unwrap();
    let hex_project::Created::Clip(peer_clip) = editor
        .execute(hex_project::Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track: peer,
                start: hex_project::BeatTime::ZERO,
                length: hex_project::BeatTime::ONE,
            },
        ))
        .unwrap()
    else {
        panic!("peer clip")
    };
    editor
        .execute(hex_project::Command::from(
            hex_project::MidiCommand::AddMidiNote {
                clip: peer_clip,
                start: hex_project::BeatTime::ZERO,
                duration: hex_project::BeatTime::ONE,
                pitch: 60,
                channel: 0,
                velocity: 100,
            },
        ))
        .unwrap();
    let media = files.0.join("printed.wav");
    ramp_wav(&media, 3_200);
    let original_media = fs::read(&media).unwrap();
    let hex_project::Created::Asset(asset) = editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::AddAsset {
                path: media.clone(),
                sample_rate: 32_000,
                frames: 3_200,
            },
        ))
        .unwrap()
    else {
        panic!("asset")
    };
    editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::PlaceClip {
                track,
                asset,
                start: 0,
                duration: 3_200,
                source_offset: 0,
                source_length: 3_200,
                looping: false,
            },
        ))
        .unwrap();
    let mut snapshot = editor.project().snapshot();
    snapshot.retained_source_paths.push(track.value());
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let original = hex_storage::encode(&project).unwrap();
    fs::write(&path, &original).unwrap();
    let mut opened = request(&service, Request::Open(path.clone()));
    assert!(opened.error.is_none(), "{:?}", opened.error);
    let (project, _) = project.with_shared_sources_on_groups();
    assert!(project.track(track).unwrap().is_group());
    assert_eq!(project.group_instrument_owner(peer), Some(track));
    assert_eq!(opened.state.project.snapshot(), project.snapshot());
    assert!(
        opened
            .status
            .as_deref()
            .is_some_and(|status| status.contains("shared instruments moved onto groups")),
        "{:?}",
        opened.status
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    let mut playback = opened.playback.take().expect("opened playback");
    playback.apply(hex_engine::PlaybackCommand::Play);
    let mut rendered = [[0.0; 2]; 128];
    playback.render(&mut rendered).unwrap();
    assert!(rendered.iter().flatten().any(|sample| *sample != 0.0));
    let mut muted = request(
        &service,
        Request::Edit(hex_project::Command::from(
            hex_project::TrackCommand::Mute {
                track: peer,
                muted: true,
            },
        )),
    );
    assert!(muted.error.is_none(), "{:?}", muted.error);
    let mut without_peer = muted.playback.take().expect("muted playback");
    without_peer.apply(hex_engine::PlaybackCommand::Play);
    let mut printed_only = [[0.0; 2]; 128];
    without_peer.render(&mut printed_only).unwrap();
    assert_ne!(
        rendered, printed_only,
        "the linked peer must contribute audio"
    );
    assert!(printed_only.iter().flatten().any(|sample| *sample != 0.0));
    let restored = request(&service, Request::Undo);
    assert!(restored.error.is_none(), "{:?}", restored.error);
    assert_eq!(restored.state.project.snapshot(), project.snapshot());
    let renamed = request(
        &service,
        Request::Edit(hex_project::Command::from(
            hex_project::TrackCommand::RenameTrack {
                track,
                name: "renamed".into(),
            },
        )),
    );
    assert!(renamed.error.is_none(), "{:?}", renamed.error);
    let changed = renamed.state.project.snapshot();
    let undone = request(&service, Request::Undo);
    assert!(undone.error.is_none(), "{:?}", undone.error);
    assert_eq!(undone.state.project.snapshot(), project.snapshot());
    let redone = request(&service, Request::Redo);
    assert!(redone.error.is_none(), "{:?}", redone.error);
    assert_eq!(redone.state.project.snapshot(), changed);
    let saved_path = files.0.join("retained-copy.hex");
    let failed = request(
        &service,
        Request::SaveNew(files.0.join("missing").join("copy.hex")),
    );
    assert!(failed.error.is_some());
    assert_eq!(failed.state.project.snapshot(), changed);
    assert_eq!(fs::read(&path).unwrap(), original);
    let saved = request(&service, Request::SaveNew(saved_path.clone()));
    assert!(saved.error.is_none(), "{:?}", saved.error);
    assert_eq!(fs::read(&path).unwrap(), original);
    let malformed_path = files.0.join("malformed.hex");
    fs::write(&malformed_path, b"not a project").unwrap();
    let malformed = request(&service, Request::Open(malformed_path.clone()));
    assert!(malformed.error.is_some());
    assert_eq!(malformed.state.project.snapshot(), changed);
    assert_eq!(fs::read(malformed_path).unwrap(), b"not a project");
    let reopened = request(&service, Request::Open(saved_path));
    assert!(reopened.error.is_none(), "{:?}", reopened.error);
    assert_eq!(reopened.state.project.snapshot(), changed);
    assert_eq!(fs::read(media).unwrap(), original_media);
}

#[test]
fn format_upgrade_requires_document_bound_consent_and_preserves_original_on_save_as_failure() {
    let files = Files::new();
    let path = files.0.join("old.hex");
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    let _initial = next(&service);
    let baseline = hex_project::Project::new(48_000).unwrap();
    let mut old: serde_json::Value =
        serde_json::from_slice(&hex_storage::encode(&baseline).unwrap()).unwrap();
    // This empty schema36 fixture predates clip activation, sections, one-shot
    // boundaries and horizontal fade coordinates. Strip later-schema inventories
    // explicitly; historical readers must keep rejecting unknown fields.
    assert_eq!(
        old.as_object_mut().unwrap().remove("clip_activation"),
        Some(serde_json::json!([]))
    );
    assert_eq!(
        old.as_object_mut()
            .unwrap()
            .remove("midi_one_shot_boundaries"),
        Some(serde_json::json!([]))
    );
    assert_eq!(
        old.as_object_mut().unwrap().remove("fade_curve_positions"),
        Some(serde_json::json!([]))
    );
    assert_eq!(
        old.as_object_mut().unwrap().remove("content_views"),
        Some(serde_json::json!([]))
    );
    assert_eq!(
        old.as_object_mut().unwrap().remove("grouped_audio"),
        Some(serde_json::json!([]))
    );
    assert_eq!(
        old.as_object_mut().unwrap().remove("audio_event_fades"),
        Some(serde_json::json!([]))
    );
    // Schema44 adds required hierarchy rows; this fixture has no tracks.
    assert_eq!(
        old.as_object_mut().unwrap().remove("track_hierarchy"),
        Some(serde_json::json!([]))
    );
    assert_eq!(
        old.as_object_mut().unwrap().remove("native_sources"),
        Some(serde_json::json!([]))
    );
    assert_eq!(
        old.as_object_mut().unwrap().remove("track_source_bindings"),
        Some(serde_json::json!([]))
    );
    assert_eq!(
        old.as_object_mut().unwrap().remove("session_audio_cycles"),
        Some(serde_json::json!([]))
    );
    assert_eq!(
        old.as_object_mut().unwrap().remove("device_automation"),
        Some(serde_json::json!([]))
    );
    for key in [
        "alias_sources",
        "alias_members",
        "host_automation",
        "inactive_midi_notes",
        "inactive_audio_events",
        "nested_audio",
        "audio_event_gains",
        "midi_clip_gains",
        "automatic_track_names",
    ] {
        assert_eq!(
            old.as_object_mut().unwrap().remove(key),
            Some(serde_json::json!([]))
        );
    }
    old["version"] = 36.into();
    old.as_object_mut().unwrap().remove("arrangement_sections");
    let original = serde_json::to_vec(&old).unwrap();
    fs::write(&path, &original).unwrap();

    let opened = request(&service, Request::Open(path.clone()));
    assert!(opened.error.is_none(), "{:?}", opened.error);
    assert!(opened.document_format_upgrade_required);
    assert_eq!(fs::read(&path).unwrap(), original);
    let refused = request(&service, Request::SaveCurrent);
    assert!(refused.save_complete && refused.error.is_some());
    assert!(refused.document_format_upgrade_required);
    assert!(refused.save_confirmation_required);
    assert_eq!(fs::read(&path).unwrap(), original);

    let wrong_document = request(
        &service,
        Request::SaveCurrentWithFormatUpgrade {
            project_generation: 1,
            path: files.0.join("different.hex"),
        },
    );
    assert!(wrong_document.error.is_some());
    let stale = request(
        &service,
        Request::SaveCurrentWithFormatUpgrade {
            project_generation: 0,
            path: path.clone(),
        },
    );
    assert!(stale.error.is_some());
    let failed_save_as = request(&service, Request::SaveNew(path.clone()));
    assert!(failed_save_as.error.is_some());
    assert!(failed_save_as.document_format_upgrade_required);
    assert_eq!(fs::read(&path).unwrap(), original);

    let saved = request(
        &service,
        Request::SaveCurrentWithFormatUpgrade {
            project_generation: 1,
            path: path.clone(),
        },
    );
    assert!(saved.error.is_none(), "{:?}", saved.error);
    assert!(!saved.document_format_upgrade_required);
    assert_eq!(hex_storage::load(&path).unwrap(), *opened.state.project);
    assert_eq!(
        hex_storage::load_recovery(&path).unwrap().project,
        *opened.state.project
    );
    let current = request(&service, Request::SaveCurrent);
    assert!(current.error.is_none());
    assert!(!current.document_format_upgrade_required);

    // Opening another copy does not reuse the preceding document's consent.
    let second = files.0.join("other-old.hex");
    fs::write(&second, &original).unwrap();
    assert!(
        request(&service, Request::Open(second.clone()))
            .error
            .is_none()
    );
    let copy = files.0.join("other-upgraded.hex");
    let save_as = request(&service, Request::SaveNew(copy.clone()));
    assert!(save_as.error.is_none(), "{:?}", save_as.error);
    assert!(!save_as.document_format_upgrade_required);
    assert_eq!(fs::read(second).unwrap(), original);
    assert_eq!(hex_storage::load(copy).unwrap(), *save_as.state.project);
}

#[test]
fn growing_current_document_requires_consent_only_when_crossing_older_reader_limit() {
    use hex_project::{BeatTime, TrackContentSnapshot};
    // The consent flow, not the byte count, is this boundary's contract: the
    // service's older-reader ceiling sits just above the original document, so
    // duplicating its clips crosses it. hex-storage's provenance tests own the
    // real 8 MiB LEGACY_READER_DOCUMENT_BYTES threshold.
    fn large_request(service: &Service, request: Request) -> Event {
        service.submit(request).unwrap();
        next(service)
    }
    let files = Files::new();
    let path = files.0.join("growing.hex");
    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "midi".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        }))
        .unwrap();
    let mut snapshot = editor.project().snapshot();
    let TrackContentSnapshot::Hybrid {
        midi_clips: clips, ..
    } = &mut snapshot.tracks[0].content
    else {
        panic!("midi")
    };
    let seed = clips[0].clone();
    *clips = (0..64)
        .map(|index| {
            let mut clip = seed.clone();
            clip.id = index + 10;
            clip.name = "n".repeat(hex_project::MAX_NAME_BYTES);
            clip.start_raw = index * BeatTime::ONE.raw();
            clip
        })
        .collect();
    snapshot.next_id = 74;
    let small = Project::from_snapshot(snapshot).unwrap();
    hex_storage::save_new(&path, &small).unwrap();
    let original = fs::read(&path).unwrap();
    let limit = original.len() + 1024;
    assert!(limit < hex_storage::LEGACY_READER_DOCUMENT_BYTES);
    let service = Service::new(48_000, 4, 8_000_000).unwrap();
    service.diagnostics.set_legacy_reader_limit(limit as u64);
    next(&service);
    let opened = large_request(&service, Request::Open(path.clone()));
    assert!(opened.error.is_none(), "{:?}", opened.error);
    assert!(!opened.document_format_upgrade_required);
    let grown = large_request(
        &service,
        Request::DuplicateClips {
            project_generation: 1,
            revision: opened.state.revision,
            clips: opened.state.project.tracks()[0]
                .midi_clips()
                .iter()
                .map(|clip| clip.id())
                .collect(),
        },
    );
    assert!(grown.error.is_none(), "{:?}", grown.error);
    assert!(hex_storage::encode(&grown.state.project).unwrap().len() > limit);
    let refused = large_request(&service, Request::SaveCurrent);
    assert!(refused.save_complete && refused.save_confirmation_required);
    assert!(refused.error.is_some());
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(!hex_storage::recovery_path(&path).unwrap().exists());
    let stale = large_request(
        &service,
        Request::SaveCurrentWithFormatUpgrade {
            project_generation: 0,
            path: path.clone(),
        },
    );
    assert!(stale.error.is_some() && !stale.save_confirmation_required);
    assert_eq!(fs::read(&path).unwrap(), original);
    // Failed Save As leaves both the original and its outstanding compatibility
    // decision intact. Explicit consent still uses the original exact-byte token.
    let failed = large_request(&service, Request::SaveNew(path.clone()));
    assert!(failed.error.is_some() && !failed.save_confirmation_required);
    assert_eq!(fs::read(&path).unwrap(), original);
    let saved = large_request(
        &service,
        Request::SaveCurrentWithFormatUpgrade {
            project_generation: 1,
            path: path.clone(),
        },
    );
    assert!(saved.error.is_none(), "{:?}", saved.error);
    assert!(!saved.save_confirmation_required);
    assert_eq!(hex_storage::load(&path).unwrap(), *grown.state.project);
    assert_eq!(hex_storage::load_recovery(&path).unwrap().project, small);
    let again = large_request(&service, Request::SaveCurrent);
    assert!(again.error.is_none() && !again.save_confirmation_required);
    let copy = files.0.join("large-copy.hex");
    let copied = large_request(&service, Request::SaveNew(copy.clone()));
    assert!(copied.error.is_none(), "{:?}", copied.error);
    assert_eq!(hex_storage::load(copy).unwrap(), *grown.state.project);
}

#[test]
fn schema60_and_schema61_save_require_consent_or_save_as_for_current_schema() {
    for version in [60, 61] {
        let files = Files::new();
        let path = files.0.join(format!("schema{version}.hex"));
        let service = Service::new(48_000, 16, 8_000_000).unwrap();
        let _initial = next(&service);
        let baseline = hex_project::Project::new(48_000).unwrap();
        let mut prior: serde_json::Value =
            serde_json::from_slice(&hex_storage::encode(&baseline).unwrap()).unwrap();
        // Empty prior formats omit fields introduced by later schemas.
        assert_eq!(
            prior.as_object_mut().unwrap().remove("midi_clip_gains"),
            Some(serde_json::json!([]))
        );
        assert_eq!(
            prior
                .as_object_mut()
                .unwrap()
                .remove("automatic_track_names"),
            Some(serde_json::json!([]))
        );
        if version == 60 {
            assert_eq!(
                prior.as_object_mut().unwrap().remove("audio_event_gains"),
                Some(serde_json::json!([]))
            );
        }
        prior["version"] = version.into();
        let original = serde_json::to_vec(&prior).unwrap();
        fs::write(&path, &original).unwrap();
        let opened = request(&service, Request::Open(path.clone()));
        assert!(opened.error.is_none(), "{:?}", opened.error);
        assert!(opened.document_format_upgrade_required);
        assert_eq!(fs::read(&path).unwrap(), original);
        let refused = request(&service, Request::SaveCurrent);
        assert!(refused.save_confirmation_required && refused.error.is_some());
        assert_eq!(fs::read(&path).unwrap(), original);
        let copy = files.0.join("upgraded.hex");
        let saved = request(&service, Request::SaveNew(copy.clone()));
        assert!(saved.error.is_none(), "{:?}", saved.error);
        assert!(!saved.document_format_upgrade_required);
        assert_eq!(fs::read(&path).unwrap(), original);
        let upgraded: serde_json::Value = serde_json::from_slice(&fs::read(copy).unwrap()).unwrap();
        assert_eq!(upgraded["version"], hex_storage::CURRENT_SCHEMA_VERSION);
    }
}

/// A 32 kHz mono ramp, so sinc v1 and v2 produce different project PCM.
fn ramp_wav(path: &Path, frames: u32) {
    let rate = 32_000_u32;
    let mut bytes = Vec::from(*b"RIFF");
    bytes.extend_from_slice(&(36 + frames * 2).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&rate.to_le_bytes());
    bytes.extend_from_slice(&(rate * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(frames * 2).to_le_bytes());
    for index in 0..frames {
        bytes.extend_from_slice(&((index % 64) as i16 * 400 - 12_800).to_le_bytes());
    }
    fs::write(path, bytes).unwrap();
}

/// A schema64 project whose only asset carries sinc v2 conversion metadata.
fn sinc_v2_project(files: &Files) -> PathBuf {
    let media = files.0.join("ramp.wav");
    ramp_wav(&media, 3_200);
    let decoded =
        hex_media::decode_wav_file(&media, hex_media::Limits::new(1 << 20, 8_000)).unwrap();
    let prepared = crate::PreparedImport::for_conversion(
        decoded,
        48_000,
        ResampleLimits {
            max_source_frames: 8_000,
            max_output_frames: 8_000,
        },
        hex_project::SINC_CONVERSION_V2,
    )
    .unwrap();
    let mut session = crate::Session::from_loaded(
        hex_project::Project::new(48_000).unwrap(),
        16,
        100_000,
        Vec::new(),
    )
    .unwrap();
    session.import_prepared_revision(prepared, None).unwrap();
    let path = files.0.join("v2.hex");
    let bytes = hex_storage::encode(session.project()).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["version"], hex_storage::SINC_V2_SCHEMA_VERSION);
    fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn sinc_v2_project_opens_resident_and_streamed_and_saves_without_consent() {
    let files = Files::new();
    let path = sinc_v2_project(&files);
    let original = fs::read(&path).unwrap();
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next(&service);
    // Reconstruction compares the derived conversion version with the saved
    // asset, so a successful open proves the media was converted with v2.
    let opened = request(&service, Request::Open(path.clone()));
    assert!(opened.error.is_none(), "{:?}", opened.error);
    assert!(!opened.document_format_upgrade_required);
    let asset = opened.state.project.assets().next().unwrap();
    assert_eq!(asset.conversion_version(), hex_project::SINC_CONVERSION_V2);
    let saved = request(&service, Request::SaveCurrent);
    assert!(saved.error.is_none(), "{:?}", saved.error);
    assert!(!saved.save_confirmation_required);
    assert_eq!(fs::read(&path).unwrap(), original);

    let media = files.0.join("ramp.wav");
    let source_bytes = fs::read(&media).unwrap();
    let converted = opened.state.project.at_sample_rate(96_000).unwrap();
    let converted_path = files.0.join("converted.hex");
    fs::write(&converted_path, hex_storage::encode(&converted).unwrap()).unwrap();
    for (stream_path, project_rate) in [(path.clone(), 48_000), (converted_path, 96_000)] {
        let streamed = request(
            &service,
            Request::OpenWithAudioMode {
                source: ProjectSource::Saved(stream_path),
                relinks: BTreeMap::new(),
                mode: DocumentAudioMode::VerifiedStreaming,
                reservation: Some(SourcePlanReservation {
                    reader: hex_media::VerifiedWavReaderLimits {
                        reader: hex_media::WavReaderLimits {
                            max_file_bytes: 64 * 1024 * 1024,
                            max_source_frames: 8_000_000,
                            max_header_count: 32,
                            max_window_frames: 4096,
                        },
                        max_manifest_bytes: 1024 * 1024,
                    },
                    max_retained_sources: 4,
                    max_path_bytes: 1024 * 1024,
                    max_manifest_bytes: 4 * 1024 * 1024,
                }),
            },
        );
        // Verified pages select the kernel by the saved version, so v2 streams.
        assert!(streamed.error.is_none(), "{:?}", streamed.error);
        let crate::AudioSourceBinding::VerifiedFile(source) = streamed
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .sources()
            .values()
            .next()
            .unwrap()
        else {
            panic!("verified binding expected")
        };
        assert_eq!(source.conversion_version(), hex_project::SINC_CONVERSION_V2);
        assert_eq!(source.project_rate(), project_rate);
        assert_eq!(source.playback_frames(), u64::from(project_rate) / 10);
    }
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(fs::read(&media).unwrap(), source_bytes);
}

#[test]
fn silent_repeat_gap_requires_format_upgrade_consent_before_overwrite() {
    let files = Files::new();
    let path = sinc_v2_project(&files);
    let original = fs::read(&path).unwrap();
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next(&service);
    let opened = request(&service, Request::Open(path.clone()));
    assert!(opened.error.is_none(), "{:?}", opened.error);
    let clip = opened.state.project.tracks()[0].clips()[0].id();
    for operation in [
        hex_project::AudioViewResizeOperation::RepeatOuterEnd {
            project_frame: 12_000,
        },
        hex_project::AudioViewResizeOperation::CycleEnd {
            project_frame: 6_000,
        },
    ] {
        let event = request(
            &service,
            Request::Edit(Command::from(
                hex_project::ClipCommand::ResizeAudioClipView { clip, operation },
            )),
        );
        assert!(event.error.is_none(), "{:?}", event.error);
    }
    let refused = request(&service, Request::SaveCurrent);
    assert!(refused.save_complete && refused.error.is_some());
    assert!(refused.save_confirmation_required);
    assert_eq!(fs::read(&path).unwrap(), original);
    let saved = request(
        &service,
        Request::SaveCurrentWithFormatUpgrade {
            project_generation: 1,
            path: path.clone(),
        },
    );
    assert!(saved.error.is_none(), "{:?}", saved.error);
    let written = fs::read(&path).unwrap();
    let document: serde_json::Value = serde_json::from_slice(&written).unwrap();
    assert!(
        document["capabilities"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("silent_repeat"))
    );
    load_confirmed_upgrade(&path, &saved.state.project);
}

#[test]
fn importing_v2_media_into_a_schema63_file_requires_overwrite_consent() {
    let files = Files::new();
    let path = files.0.join("old.hex");
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    let _initial = next(&service);
    let baseline = hex_project::Project::new(48_000).unwrap();
    let original = hex_storage::encode(&baseline).unwrap();
    let header: serde_json::Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(header["version"], 63);
    fs::write(&path, &original).unwrap();
    let opened = request(&service, Request::Open(path.clone()));
    assert!(opened.error.is_none(), "{:?}", opened.error);
    assert!(!opened.document_format_upgrade_required);

    let media = files.0.join("ramp.wav");
    ramp_wav(&media, 3_200);
    let imported = request(&service, Request::Import(media));
    assert!(imported.error.is_none(), "{:?}", imported.error);
    let asset = imported.state.project.assets().next().unwrap();
    assert_eq!(asset.conversion_version(), hex_project::SINC_CONVERSION_V2);

    // Overwriting the schema63 file would lock out older readers.
    let refused = request(&service, Request::SaveCurrent);
    assert!(refused.save_complete && refused.error.is_some());
    assert!(refused.save_confirmation_required);
    assert_eq!(fs::read(&path).unwrap(), original);

    let saved = request(
        &service,
        Request::SaveCurrentWithFormatUpgrade {
            project_generation: 1,
            path: path.clone(),
        },
    );
    assert!(saved.error.is_none(), "{:?}", saved.error);
    load_confirmed_upgrade(&path, &saved.state.project);
    let again = request(&service, Request::SaveCurrent);
    assert!(again.error.is_none() && !again.save_confirmation_required);
}

#[test]
fn pitching_a_clip_in_a_schema64_file_requires_overwrite_consent() {
    let files = Files::new();
    let path = sinc_v2_project(&files);
    let original = fs::read(&path).unwrap();
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next(&service);
    let opened = request(&service, Request::Open(path.clone()));
    assert!(opened.error.is_none(), "{:?}", opened.error);
    let clip = opened.state.project.tracks()[0].clips()[0].id();
    let pitched = request(
        &service,
        Request::Edit(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
            clip,
            cents: 700,
        })),
    );
    assert!(pitched.error.is_none(), "{:?}", pitched.error);
    assert_eq!(
        hex_storage::schema_version_for(&pitched.state.project),
        hex_storage::WARP_RESAMPLER_SCHEMA_VERSION
    );

    // New pitch renders with the v2 warp resampler, which needs schema65.
    let refused = request(&service, Request::SaveCurrent);
    assert!(refused.save_complete && refused.error.is_some());
    assert!(refused.save_confirmation_required);
    assert_eq!(fs::read(&path).unwrap(), original);

    let saved = request(
        &service,
        Request::SaveCurrentWithFormatUpgrade {
            project_generation: 1,
            path: path.clone(),
        },
    );
    assert!(saved.error.is_none(), "{:?}", saved.error);
    let loaded = load_confirmed_upgrade(&path, &saved.state.project);
    let edit = loaded.clip(clip).unwrap().audio_edit().unwrap();
    assert_eq!(edit.domain.warp_resampler, hex_project::WarpResampler::V2);
    let again = request(&service, Request::SaveCurrent);
    assert!(again.error.is_none() && !again.save_confirmation_required);
}

#[test]
fn reversing_a_musical_clip_in_a_schema64_file_requires_overwrite_consent() {
    let files = Files::new();
    let path = sinc_v2_project(&files);
    let original = fs::read(&path).unwrap();
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next(&service);
    let opened = request(&service, Request::Open(path.clone()));
    assert!(opened.error.is_none(), "{:?}", opened.error);
    let clip = opened.state.project.tracks()[0].clips()[0].id();
    let musical = request(
        &service,
        Request::Edit(Command::from(
            hex_project::ClipCommand::SetAudioClipMusical {
                clip,
                enabled: true,
            },
        )),
    );
    assert!(musical.error.is_none(), "{:?}", musical.error);
    let reversed = request(
        &service,
        Request::Edit(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            clip,
        ]))),
    );
    assert!(reversed.error.is_none(), "{:?}", reversed.error);
    assert_eq!(
        hex_storage::schema_version_for(&reversed.state.project),
        hex_storage::CONTENT_VIEW_RESAMPLER_SCHEMA_VERSION
    );

    // A new musical directed view reads with v2, which needs schema66.
    let refused = request(&service, Request::SaveCurrent);
    assert!(refused.save_complete && refused.error.is_some());
    assert!(refused.save_confirmation_required);
    assert_eq!(fs::read(&path).unwrap(), original);

    let saved = request(
        &service,
        Request::SaveCurrentWithFormatUpgrade {
            project_generation: 1,
            path: path.clone(),
        },
    );
    assert!(saved.error.is_none(), "{:?}", saved.error);
    let loaded = load_confirmed_upgrade(&path, &saved.state.project);
    let view = loaded
        .clip(clip)
        .unwrap()
        .audio_edit()
        .unwrap()
        .content_view
        .unwrap();
    assert_eq!(view.read_resampler, hex_project::WarpResampler::V2);
    let again = request(&service, Request::SaveCurrent);
    assert!(again.error.is_none() && !again.save_confirmation_required);
}

#[test]
fn sample_rate_apply_preserves_document_history_and_refuses_failed_media_preparation() {
    use hex_project::SampleRateMode;

    let files = Files::new();
    let path = sinc_v2_project(&files);
    let media = files.0.join("ramp.wav");
    let original_project = fs::read(&path).unwrap();
    let original_media = fs::read(&media).unwrap();
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next(&service);
    let opened = request(&service, Request::Open(path.clone()));
    assert!(opened.error.is_none(), "{:?}", opened.error);
    let edited = request(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "extra".into(),
        })),
    );
    let apply = |event: &Event| Request::ChangeProjectSampleRate {
        project_generation: event
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .context()
            .project_generation,
        revision: event.state.revision,
        choice: ProjectSampleRate::Fixed(96_000),
    };
    let stale = request(&service, apply(&opened));
    assert!(stale.error.is_some());
    assert_eq!(stale.state.project, edited.state.project);

    fs::remove_file(&media).unwrap();
    let refused = request(&service, apply(&edited));
    assert!(refused.error.is_some());
    assert_eq!(refused.state.revision, edited.state.revision);
    assert_eq!(refused.state.project, edited.state.project);
    assert_eq!(refused.state.can_undo, edited.state.can_undo);
    fs::write(&media, &original_media).unwrap();

    let applied = request(&service, apply(&edited));
    assert!(applied.error.is_none(), "{:?}", applied.error);
    assert_eq!(applied.state.project.sample_rate(), 96_000);
    assert_eq!(
        applied.state.project.sample_rate_mode(),
        SampleRateMode::Fixed
    );
    assert_eq!(applied.state.document_path, edited.state.document_path);
    assert_eq!(fs::read(&path).unwrap(), original_project);

    let undone = request(&service, Request::Undo);
    assert!(undone.error.is_none(), "{:?}", undone.error);
    assert_eq!(undone.state.project, edited.state.project);
    let prior = request(&service, Request::Undo);
    assert!(prior.error.is_none(), "{:?}", prior.error);
    assert_eq!(prior.state.project.tracks().len(), 1);
    let _ = request(&service, Request::Redo);
    let redone = request(&service, Request::Redo);
    assert!(redone.error.is_none(), "{:?}", redone.error);
    assert_eq!(redone.state.project, applied.state.project);
    let saved = request(&service, Request::SaveCurrent);
    assert!(saved.error.is_none(), "{:?}", saved.error);
    let reopened = request(&service, Request::Open(path));
    assert!(reopened.error.is_none(), "{:?}", reopened.error);
    assert_eq!(reopened.state.project, applied.state.project);
    assert_eq!(fs::read(media).unwrap(), original_media);
}

#[test]
fn metronome_preference_preserves_history_and_needs_consent_to_upgrade_an_older_file() {
    use hex_project::{MetronomeSettings, MetronomeSound};
    let files = Files::new();
    let path = files.0.join("beat.hex");
    let original = hex_storage::encode(&hex_project::Project::new(48_000).unwrap()).unwrap();
    fs::write(&path, &original).unwrap();
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next(&service);
    let initial = request(&service, Request::Open(path.clone()));
    assert!(initial.error.is_none(), "{:?}", initial.error);
    assert_eq!(
        initial.state.project.metronome_settings(),
        MetronomeSettings::default()
    );
    let set = |sound| Request::SetMetronomeSettings {
        project_generation: 1,
        settings: MetronomeSettings::new(sound, 275),
    };
    let invalid = request(&service, set(MetronomeSound::Custom));
    assert!(invalid.error.is_some() && !invalid.state.unsaved);
    let added = request(
        &service,
        Request::Edit(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "drums".into(),
            },
        )),
    );
    assert!(added.error.is_none());
    let undone = request(&service, Request::Undo);
    let changed = request(&service, set(MetronomeSound::LowHigh));
    assert!(changed.error.is_none() && changed.state.unsaved);
    assert_eq!(changed.state.revision, undone.state.revision);
    assert!(changed.state.can_redo && !changed.state.can_undo);
    let expected = MetronomeSettings::new(MetronomeSound::LowHigh, 275);
    let redone = request(&service, Request::Redo);
    assert_eq!(redone.state.project.metronome_settings(), expected);
    assert_eq!(redone.state.project.tracks().len(), 1);
    let refused = request(&service, Request::SaveCurrent);
    assert!(refused.save_confirmation_required, "{:?}", refused.error);
    assert_eq!(fs::read(&path).unwrap(), original);
    let saved = request(
        &service,
        Request::SaveCurrentWithFormatUpgrade {
            project_generation: 1,
            path: path.clone(),
        },
    );
    assert!(saved.error.is_none(), "{:?}", saved.error);
    assert!(
        !request(&service, set(MetronomeSound::LowHigh))
            .state
            .unsaved
    );
    let opened = request(&service, Request::Open(path));
    assert!(opened.error.is_none());
    assert_eq!(opened.state.project.metronome_settings(), expected);
    let stale = request(&service, set(MetronomeSound::Click));
    assert!(stale.error.is_some() && !stale.state.unsaved);
    assert_eq!(stale.state.project.metronome_settings(), expected);
}

#[test]
fn each_project_keeps_its_own_automation_write_style_without_touching_history() {
    use hex_project::AutomationWriteStyle::{Latch, Touch};

    let files = Files::new();
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next(&service);
    let mut generation = 0;
    let set = |generation, style| Request::SetAutomationWriteStyle {
        project_generation: generation,
        style,
    };
    let added = request(
        &service,
        Request::Edit(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "drums".into(),
            },
        )),
    );
    let undone = request(&service, Request::Undo);
    assert!(added.error.is_none() && undone.error.is_none());

    let latched = request(&service, set(generation, Latch));
    assert!(latched.error.is_none(), "{:?}", latched.error);
    assert!(latched.state.unsaved);
    assert_eq!(latched.state.revision, undone.state.revision);
    assert!(!latched.state.can_undo && latched.state.can_redo);
    let redone = request(&service, Request::Redo);
    assert!(redone.error.is_none(), "{:?}", redone.error);
    assert_eq!(redone.state.project.tracks().len(), 1);
    assert_eq!(redone.state.project.automation_write_style(), Latch);

    let latch_path = files.0.join("latch.hex");
    let saved = request(&service, Request::SaveNew(latch_path.clone()));
    assert!(saved.error.is_none(), "{:?}", saved.error);
    assert!(!saved.state.unsaved);
    let same = request(&service, set(generation, Latch));
    assert!(
        !same.state.unsaved,
        "an unchanged style dirtied the project"
    );

    let touched = request(&service, set(generation, Touch));
    assert!(touched.state.unsaved);
    let touch_path = files.0.join("touch.hex");
    let saved = request(&service, Request::SaveNew(touch_path.clone()));
    assert!(saved.error.is_none(), "{:?}", saved.error);

    for (path, style) in [(latch_path, Latch), (touch_path, Touch)] {
        let opened = request(&service, Request::Open(path));
        assert!(opened.error.is_none(), "{:?}", opened.error);
        assert_eq!(opened.state.project.automation_write_style(), style);
        generation += 1;
    }
    // A click that raced a project change belongs to the project it was made in.
    let stale = request(&service, set(generation - 1, Latch));
    assert!(stale.error.is_some());
    assert_eq!(stale.state.project.automation_write_style(), Touch);
}

/// An EQ8 as an older project holds it, with an automated frequency.
fn eq8_project() -> (hex_project::Project, hex_project::DeviceId) {
    use hex_project::{Command, Created, DeviceCommand, Editor, Project, TrackCommand};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(TrackCommand::AddTrack {
            name: "bass".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let state = hex_devices::eq::eq8::Eq8State::default().encode().unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(DeviceCommand::InsertDevice {
            track,
            before: None,
            state,
        }))
        .unwrap()
    else {
        panic!("device")
    };
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device,
                // The frequency of the second band.
                parameter: hex_lattice_contract::ParameterId::from_static(8),
                points: vec![hex_project::AutomationPoint {
                    beat: hex_project::BeatTime::ZERO,
                    value: hex_project::AutomationValue::new(0.25).unwrap(),
                    outgoing: hex_project::AutomationInterpolation::Linear,
                }],
            },
        ))
        .unwrap();
    (editor.project().clone(), device)
}

#[test]
fn an_older_project_with_eq8_opens_with_eq_and_keeps_its_file() {
    let files = Files::new();
    let path = files.0.join("older.hex");
    let (project, device) = eq8_project();
    let original = hex_storage::encode(&project).unwrap();
    fs::write(&path, &original).unwrap();
    let service = Service::new(48_000, 32, 0).unwrap();
    next(&service);

    let opened = request(&service, Request::Open(path.clone()));
    assert!(opened.error.is_none(), "{:?}", opened.error);
    assert_eq!(
        opened.status.as_deref(),
        Some("project opened · eq8 opened as eq")
    );
    let eq = opened.state.project.device(device).unwrap();
    assert_eq!(eq.state().type_id(), hex_devices::eq::EQ_TYPE_ID);
    assert_eq!(eq.automation().len(), 1);
    assert_eq!(fs::read(&path).unwrap(), original);

    let converted = opened.state.project.clone();
    let removed = request(
        &service,
        Request::Edit(hex_project::Command::from(
            hex_project::DeviceCommand::RemoveDevice(device),
        )),
    );
    assert!(removed.error.is_none(), "{:?}", removed.error);
    let undone = request(&service, Request::Undo);
    assert_eq!(
        undone.state.project.device(device),
        converted.device(device)
    );
    let redone = request(&service, Request::Redo);
    assert!(redone.state.project.device(device).is_none());

    let tracks = saved_track::saved_project_tracks(path).unwrap();
    let command = tracks[0]
        .command(
            &hex_project::Project::new(48_000).unwrap(),
            None,
            None,
            None,
            || false,
        )
        .unwrap();
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
    editor.execute(command).unwrap();
    assert!(
        editor
            .project()
            .devices()
            .any(|device| device.state().type_id() == hex_devices::eq::EQ_TYPE_ID)
    );
}

/// A song as an older Hex saved it, with a device that Hex no longer has.
#[test]
fn an_older_project_with_a_removed_device_opens_without_it_and_keeps_its_file() {
    use hex_project::{Command, Created, DeviceCommand, Editor, Project, TrackCommand};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(TrackCommand::AddTrack {
            name: "keys".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.multisample"),
        1,
        vec![1, 2, 3],
    )
    .unwrap();
    editor
        .execute(Command::from(DeviceCommand::InsertInstrument {
            track,
            state,
        }))
        .unwrap();
    let files = Files::new();
    let path = files.0.join("older_b1.hex");
    let original = hex_storage::encode(editor.project()).unwrap();
    fs::write(&path, &original).unwrap();
    hex_storage::project_name::record_build_start(&path, std::time::SystemTime::now());
    let service = Service::new(48_000, 32, 0).unwrap();
    next(&service);

    let opened = request(&service, Request::Open(path.clone()));
    assert!(opened.error.is_none(), "{:?}", opened.error);
    assert_eq!(
        opened.status.as_deref(),
        Some("project opened · multisample removed from keys · no longer part of hex")
    );
    let row = opened.state.project.track(track).unwrap();
    assert!(row.instrument().is_none());
    assert_eq!(fs::read(&path).unwrap(), original);

    let tracks = crate::service::saved_track::saved_project_tracks(path.clone()).unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(fs::read(&path).unwrap(), original);

    let edit = request(
        &service,
        Request::Edit(TrackCommand::Gain { track, gain: 0.75 }.into()),
    );
    assert!(edit.error.is_none());
    for save in [
        Request::SaveVersion(BuildTarget {
            chosen: None,
            include_bpm: false,
        }),
        Request::SaveCurrent,
    ] {
        let refused = request(&service, save);
        assert!(refused.save_complete && refused.save_confirmation_required);
        assert!(refused.error.as_deref().unwrap().contains("removed"));
        assert!(refused.state.unsaved);
        assert_eq!(fs::read(&path).unwrap(), original);
    }
    assert!(opened.document_format_upgrade_required);

    let copy = files.0.join("copy.hex");
    let saved = request(&service, Request::SaveNew(copy.clone()));
    assert!(saved.error.is_none(), "{:?}", saved.error);
    assert!(!saved.document_format_upgrade_required);
    assert!(request(&service, Request::SaveCurrent).error.is_none());
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(
        hex_storage::load(&copy)
            .unwrap()
            .track(track)
            .unwrap()
            .instrument()
            .is_none()
    );

    let reopened = request(&service, Request::Open(path.clone()));
    assert!(reopened.document_format_upgrade_required);
    let overwrite = |project_generation| Request::SaveCurrentWithFormatUpgrade {
        project_generation,
        path: path.clone(),
    };
    let generation = |event: &Event| {
        event
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .context()
            .project_generation
    };
    assert!(
        request(&service, overwrite(generation(&opened)))
            .error
            .is_some()
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    let saved = request(&service, overwrite(generation(&reopened)));
    assert!(saved.error.is_none(), "{:?}", saved.error);
    assert!(!saved.document_format_upgrade_required);
    assert!(
        hex_storage::load(&path)
            .unwrap()
            .track(track)
            .unwrap()
            .instrument()
            .is_none()
    );
    assert_eq!(
        hex_storage::load_recovery(&path).unwrap().project,
        *editor.project()
    );
    assert!(request(&service, Request::SaveCurrent).error.is_none());
}

#[test]
fn the_oldest_projects_open_without_the_sine_they_played_implicitly() {
    let original =
        include_bytes!("../../../hex-storage/tests/fixtures/early/schema1-oracle13-89674b36.json");
    let files = Files::new();
    let path = files.0.join("oldest.hex");
    fs::write(&path, original).unwrap();
    let service = Service::new(48_000, 32, 0).unwrap();
    next(&service);

    let opened = request(&service, Request::Open(path.clone()));
    assert!(opened.error.is_none(), "{:?}", opened.error);
    let status = opened.status.as_deref().unwrap();
    assert!(status.contains("sine removed from"), "{status}");
    let tracks = opened.state.project.tracks();
    assert!(!tracks.is_empty());
    assert!(tracks.iter().all(|track| track.instrument().is_none()));
    assert_eq!(fs::read(&path).unwrap(), original);
}
