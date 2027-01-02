use super::*;
use hex_lattice_contract::{
    DeviceAutomationTarget, DeviceTypeId, MAX_VST3_DEVICE_STATE_BYTES, NativeDeviceState,
};
use hex_project::{
    AudioEventEdit, AudioViewResizeOperation, AutomationInterpolation, AutomationPoint,
    AutomationValue, BeatTime, ClipFade, Command, Created, Editor, FadeCurveLaw,
    MAX_AUDIO_DOMAIN_FRAMES, Project, TrackTag,
};
use serde_json::Value;
use std::time::Instant;

/// Build a rich project exercising 9 post-112 features simultaneously:
/// 1. s_curve_fades (schema 113)
/// 2. arrangement_locators (schema 114)
/// 3. coincident_automation (schema 115)
/// 4. long_reverse (schema 116)
/// 5. long_pitch (schema 117)
/// 6. silent_repeat (schema 118)
/// 7. outer_clip_fades (schema 122)
/// 8. scoped_musical_events (schema 123)
/// 9. event_warp_sources (schema 124)
/// 10. large_vst3_state (schema 125)
///
/// Plus post-63 features: track_tags, etc.
fn build_rich_multi_feature_project() -> Project {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 64).unwrap();
    let beat = BeatTime::ONE.raw();

    // Feature 1: arrangement_locators (114)
    let Created::ArrangementLocator(loc) = editor
        .execute(Command::from(
            hex_project::SectionCommand::AddArrangementLocator { frame: 48_000 },
        ))
        .unwrap()
    else {
        panic!("expected locator");
    };
    editor
        .execute(Command::from(
            hex_project::SectionCommand::RenameArrangementLocator {
                locator: loc,
                name: Some("Chorus".into()),
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::SectionCommand::AddArrangementLocator { frame: 96_000 },
        ))
        .unwrap();

    // Track 1: scoped musical event (123) + outer S-curve fade (113 + 122)
    let Created::Imported {
        track: t1,
        clip: c_scoped,
        asset: short_asset,
    } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "vocals".into(),
            path: "vocals.wav".into(),
            sample_rate: 48_000,
            frames: 96_000,
        }))
        .unwrap()
    else {
        panic!("expected imported clip");
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTrackTags {
            track: t1,
            tags: vec![TrackTag::new("lead").unwrap()],
        }))
        .unwrap();
    for command in [
        Command::from(hex_project::ClipCommand::SetAudioClipMusical {
            clip: c_scoped,
            enabled: true,
        }),
        Command::from(hex_project::ClipCommand::ResizeAudioClipView {
            clip: c_scoped,
            operation: AudioViewResizeOperation::CycleRange {
                start: beat,
                end: 3 * beat,
                looping: true,
            },
        }),
        Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: c_scoped,
            operation: AudioEventEdit::Place {
                event: 1,
                start: -(beat as i64),
            },
        }),
    ] {
        editor.execute(command).unwrap();
    }
    let row = editor.project().clip(c_scoped).unwrap();
    let fade = ClipFade::new(row.duration(), 0, 12_000, 12_000)
        .unwrap()
        .with_curve_laws([FadeCurveLaw::SmoothStep, FadeCurveLaw::Linear]);
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetClipFadeEnvelope {
                clip: c_scoped,
                fade,
            },
        ))
        .unwrap();

    // Track 1b: event_warp_sources (124)
    let Created::Imported { clip: c_warp, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "guitar".into(),
            path: "guitar.wav".into(),
            sample_rate: 48_000,
            frames: 96_000,
        }))
        .unwrap()
    else {
        panic!("expected warp clip");
    };
    let mut warp = editor
        .project()
        .audio_warp_settings_for_enable(c_warp)
        .unwrap();
    warp.insert_marker(24_000).unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip: c_warp,
            settings: Some(warp.clone()),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: c_warp,
            operation: AudioEventEdit::Split { at: 2 * beat },
        }))
        .unwrap();
    warp.move_marker(24_000, BeatTime::from_raw(beat + beat / 4))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: c_warp,
            operation: AudioEventEdit::SetRetainedWarp {
                event: 1,
                settings: warp,
            },
        }))
        .unwrap();

    // Feature: silent_repeat (118) on a second clip on track 1
    let Created::Clip(c_repeat) = editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track: t1,
            asset: short_asset,
            start: 600_000,
            duration: 24_000,
            source_offset: 0,
            source_length: 24_000,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("expected repeat clip");
    };
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip: c_repeat,
                operation: AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 660_000,
                },
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip: c_repeat,
                operation: AudioViewResizeOperation::CycleEnd {
                    project_frame: 630_000,
                },
            },
        ))
        .unwrap();

    // Feature: long_reverse (116) on track 2
    let long_frames = MAX_AUDIO_DOMAIN_FRAMES + 48_000;
    let Created::Imported {
        track: t2,
        clip: c_rev,
        asset: long_asset,
    } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "stem-rev".into(),
            path: "long.wav".into(),
            sample_rate: 48_000,
            frames: long_frames,
        }))
        .unwrap()
    else {
        panic!("expected long clip");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip: c_rev,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            c_rev,
        ])))
        .unwrap();

    // Feature: long_pitch (117) on track 3
    let Created::Track(t3) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "stem-pitch".into(),
        }))
        .unwrap()
    else {
        panic!("expected track");
    };
    let Created::Clip(c_pitch) = editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track: t3,
            asset: long_asset,
            start: 0,
            duration: long_frames,
            source_offset: 0,
            source_length: long_frames,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("expected long pitch clip");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip: c_pitch,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
            clip: c_pitch,
            cents: 200,
        }))
        .unwrap();

    // Feature: coincident_automation (115) on a device on track 2
    let Created::Device(dev) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: t2,
            before: None,
            state: NativeDeviceState::new(
                DeviceTypeId::from_static("hex.utility"),
                1,
                vec![1, 2, 3],
            )
            .unwrap(),
        }))
        .unwrap()
    else {
        panic!("expected device");
    };
    let p_out = AutomationPoint {
        beat: BeatTime::ONE,
        value: AutomationValue::new(0.25).unwrap(),
        outgoing: AutomationInterpolation::Linear,
    };
    let p_in = AutomationPoint {
        beat: BeatTime::ONE,
        value: AutomationValue::new(0.85).unwrap(),
        outgoing: AutomationInterpolation::Step,
    };
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                device: dev,
                target: DeviceAutomationTarget::HostInputGain,
                points: vec![p_in, p_out],
            },
        ))
        .unwrap();

    // Feature: large_vst3_state (125) on track 3 (just above 512 KiB threshold)
    let vst3_payload = vec![0x5Au8; MAX_VST3_DEVICE_STATE_BYTES + 4096];
    let vst3_state = NativeDeviceState::new(hex_plugin_state::TYPE_ID, 1, vst3_payload).unwrap();
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: t3,
            before: None,
            state: vst3_state,
        }))
        .unwrap();

    // Add realistic arrangement density (16 tracks x 32 notes = 512 MIDI notes)
    for idx in 0..16 {
        let Created::Track(t) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: format!("synth {idx}"),
            }))
            .unwrap()
        else {
            panic!("expected synth track");
        };
        let Created::Clip(mc) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track: t,
                start: BeatTime::from_raw(idx * 4 * beat),
                length: BeatTime::from_raw(16 * beat),
            }))
            .unwrap()
        else {
            panic!("expected midi clip");
        };
        for step in 0..32 {
            editor
                .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                    clip: mc,
                    start: BeatTime::from_raw(step * (beat / 2)),
                    duration: BeatTime::from_raw(beat / 4),
                    pitch: 48 + ((step % 24) as u8),
                    channel: 0,
                    velocity: 100,
                }))
                .unwrap();
        }
    }

    let project = editor.project().clone();
    assert!(
        post_112_feature_count(&project) >= 6,
        "expected >= 6 post-112 features, got {} ({:?})",
        post_112_feature_count(&project),
        capabilities_for(&project)
    );
    project
}

#[test]
fn supported_capabilities_table_is_strictly_sorted_and_unique() {
    for pair in SUPPORTED_CAPABILITIES.windows(2) {
        assert!(
            pair[0] < pair[1],
            "SUPPORTED_CAPABILITIES out of order: {} >= {}",
            pair[0],
            pair[1]
        );
    }
}

#[test]
fn unified_schema126_round_trips_rich_multi_feature_project_losslessly() {
    let project = build_rich_multi_feature_project();
    assert_eq!(
        crate::schema_version_for(&project),
        CAPABILITY_MANIFEST_SCHEMA_VERSION
    );

    let encoded = crate::encode(&project).unwrap();
    let json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["format"], "hex-project");
    assert_eq!(json["version"], CAPABILITY_MANIFEST_SCHEMA_VERSION);
    let caps: Vec<&str> = json["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(caps, crate::capabilities_for(&project));
    assert!(caps.contains(&"arrangement_locators"));
    assert!(caps.contains(&"coincident_automation"));
    assert!(caps.contains(&"event_warp_sources"));
    assert!(caps.contains(&"large_vst3_state"));
    assert!(caps.contains(&"long_pitch"));
    assert!(caps.contains(&"long_reverse"));
    assert!(caps.contains(&"s_curve_fades"));
    assert!(caps.contains(&"silent_repeat"));

    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(decoded.snapshot(), project.snapshot());
    assert_eq!(decoded, project);
    assert_eq!(crate::encode(&decoded).unwrap(), encoded);
}

#[test]
fn explicit_encode_capability_manifest_round_trips_empty_and_simple_projects() {
    let empty = Project::new(48_000).unwrap();
    assert_eq!(
        crate::schema_version_for(&empty),
        crate::CURRENT_SCHEMA_VERSION
    );
    let encoded = crate::encode_capability_manifest(&empty).unwrap();
    let json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], CAPABILITY_MANIFEST_SCHEMA_VERSION);
    assert_eq!(json["capabilities"], serde_json::json!([]));
    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(decoded, empty);
}

#[test]
fn schema126_rejects_unknown_unsorted_duplicate_mismatched_capabilities_and_unknown_fields() {
    let project = build_rich_multi_feature_project();
    let encoded = crate::encode(&project).unwrap();
    let base: Value = serde_json::from_slice(&encoded).unwrap();

    // 1. Unknown future capability -> explicit newer-capability refusal
    let mut future_cap = base.clone();
    future_cap["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(Value::String("zz_future_capability_v9".into()));
    let err = crate::decode(&serde_json::to_vec(&future_cap).unwrap()).unwrap_err();
    assert!(
        err.to_string().contains("newer hex capability"),
        "unexpected error: {err}"
    );

    // 2. Unsorted capabilities
    let mut unsorted = base.clone();
    unsorted["capabilities"].as_array_mut().unwrap().reverse();
    assert!(crate::decode(&serde_json::to_vec(&unsorted).unwrap()).is_err());

    // 3. Duplicate capability
    let mut dup = base.clone();
    let first = dup["capabilities"][0].clone();
    dup["capabilities"].as_array_mut().unwrap().insert(0, first);
    assert!(crate::decode(&serde_json::to_vec(&dup).unwrap()).is_err());

    // 4. Missing required capability (manifest disagrees with body)
    let mut missing = base.clone();
    missing["capabilities"].as_array_mut().unwrap().pop();
    assert!(crate::decode(&serde_json::to_vec(&missing).unwrap()).is_err());

    // 5. Extra unused supported capability (manifest disagrees with body)
    let mut extra = base.clone();
    let arr = extra["capabilities"].as_array_mut().unwrap();
    arr.push(Value::String("sinc_v2".into()));
    arr.sort_by(|a, b| a.as_str().unwrap().cmp(b.as_str().unwrap()));
    assert!(crate::decode(&serde_json::to_vec(&extra).unwrap()).is_err());

    // 6. Unknown top-level field
    let mut unknown_field = base;
    unknown_field["unexpected"] = Value::Bool(true);
    assert!(crate::decode(&serde_json::to_vec(&unknown_field).unwrap()).is_err());
}

#[test]
fn overwrite_consent_tracks_schema126_upgrade_and_preserves_original_bytes() {
    let dir = crate::test_temp::TempDir::new("hex-schema126-consent");

    // Start with a historical schema 114 (single post-112 feature) file on disk
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    editor
        .execute(Command::from(
            hex_project::SectionCommand::AddArrangementLocator { frame: 48_000 },
        ))
        .unwrap();
    let old_project = editor.project().clone();
    // Default saves with any post-112 feature now target schema 126 directly.
    assert_eq!(
        crate::schema_version_for(&old_project),
        CAPABILITY_MANIFEST_SCHEMA_VERSION
    );

    let path = dir.join("song.hex");
    let legacy_bytes = crate::encode_stacked_legacy(&old_project).unwrap();
    std::fs::write(&path, &legacy_bytes).unwrap();
    let original_bytes = std::fs::read(&path).unwrap();
    let (loaded_old, old_token) = crate::load_with_token(&path).unwrap();
    assert_eq!(loaded_old, old_project);

    // Re-saving an existing schema 114 file as schema 126 requires explicit upgrade confirmation
    assert!(old_token.requires_schema_upgrade_for(&old_project));
    assert!(old_token.requires_save_confirmation(&old_project).unwrap());

    // Upgrading to schema 126 requires explicit confirmation and preserves original bytes
    let rich = build_rich_multi_feature_project();
    assert!(old_token.requires_schema_upgrade_for(&rich));
    assert!(old_token.requires_save_confirmation(&rich).unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), original_bytes);

    // Save As under a new file publishes schema 126 cleanly
    let v126_path = dir.join("song-v126.hex");
    crate::save_new(&v126_path, &rich).unwrap();
    let (reopened, v126_token) = crate::load_with_token(&v126_path).unwrap();
    assert_eq!(reopened, rich);
    // Re-saving schema 126 with same capabilities needs no confirmation
    assert!(!v126_token.requires_schema_upgrade_for(&reopened));
    assert!(!v126_token.requires_save_confirmation(&reopened).unwrap());

    // Adding a new capability (sample_rate_mode) to an existing schema 126 file requires confirmation
    let mut richer_snapshot = reopened.snapshot();
    richer_snapshot.sample_rate_mode = hex_project::SampleRateMode::FollowInterface;
    let richer = Project::from_snapshot(richer_snapshot).unwrap();
    assert!(crate::capabilities_for(&richer).contains(&"sample_rate_mode"));
    assert!(v126_token.requires_schema_upgrade_for(&richer));

    // Original file remains byte-for-byte untouched
    assert_eq!(std::fs::read(&path).unwrap(), original_bytes);
}

#[test]
fn stacked_legacy_and_schema126_decode_to_identical_project() {
    let project = build_rich_multi_feature_project();
    let stacked_bytes = crate::encode_stacked_legacy(&project).unwrap();
    let unified_bytes = crate::encode(&project).unwrap();

    let stacked_json: Value = serde_json::from_slice(&stacked_bytes).unwrap();
    let unified_json: Value = serde_json::from_slice(&unified_bytes).unwrap();
    assert_eq!(
        stacked_json["version"],
        crate::LARGE_VST3_STATE_SCHEMA_VERSION
    );
    assert_eq!(unified_json["version"], CAPABILITY_MANIFEST_SCHEMA_VERSION);

    let from_stacked = crate::decode(&stacked_bytes).unwrap();
    let from_unified = crate::decode(&unified_bytes).unwrap();
    assert_eq!(from_stacked, project);
    assert_eq!(from_unified, project);
    assert_eq!(from_stacked, from_unified);
}

#[test]
fn single_post_112_feature_defaults_directly_to_schema126_and_matches_legacy() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    editor
        .execute(Command::from(
            hex_project::SectionCommand::AddArrangementLocator { frame: 48_000 },
        ))
        .unwrap();
    let project = editor.project().clone();
    assert_eq!(post_112_feature_count(&project), 1);
    assert_eq!(
        crate::schema_version_for(&project),
        CAPABILITY_MANIFEST_SCHEMA_VERSION
    );
    let unified = crate::encode(&project).unwrap();
    let json: Value = serde_json::from_slice(&unified).unwrap();
    assert_eq!(json["version"], CAPABILITY_MANIFEST_SCHEMA_VERSION);
    assert_eq!(
        json["capabilities"],
        serde_json::json!(["arrangement_locators"])
    );
    assert_eq!(crate::decode(&unified).unwrap(), project);

    let legacy = crate::encode_stacked_legacy(&project).unwrap();
    let legacy_json: Value = serde_json::from_slice(&legacy).unwrap();
    assert_eq!(
        legacy_json["version"],
        crate::ARRANGEMENT_LOCATOR_SCHEMA_VERSION
    );
    assert_eq!(crate::decode(&legacy).unwrap(), project);
}

#[test]
fn schema127_round_trips_clip_cc_pitch_bend_and_per_note_mpe_expression() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "mpe synth".into(),
        }))
        .unwrap()
    else {
        panic!("expected midi track");
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap()
    else {
        panic!("expected midi clip");
    };
    let Created::Note(note) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(2).unwrap(),
            pitch: 64,
            channel: 2,
            velocity: 110,
        }))
        .unwrap()
    else {
        panic!("expected midi note");
    };
    editor
        .execute(Command::from(
            hex_project::MidiCommand::SetMidiExpressionLane {
                clip,
                kind: hex_project::MidiLaneKind::ControlChange(74),
                points: vec![hex_project::MidiLanePoint {
                    beat: BeatTime::ONE,
                    channel: 0,
                    value: 96,
                }],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::MidiCommand::SetMidiExpressionLane {
                clip,
                kind: hex_project::MidiLaneKind::PitchBend,
                points: vec![hex_project::MidiLanePoint {
                    beat: BeatTime::ZERO,
                    channel: 0,
                    value: -2048,
                }],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::MidiCommand::SetMidiNoteExpression {
                clip,
                note,
                expression: hex_project::NoteExpression {
                    pitch_offset_cents: -150,
                    timbre: 80,
                    pressure: 64,
                },
                points: vec![hex_project::NoteExpressionPoint {
                    offset: BeatTime::ONE,
                    pitch_offset_cents: 120,
                    timbre: 112,
                    pressure: 90,
                }],
            },
        ))
        .unwrap();

    let project = editor.project();
    assert_eq!(
        crate::schema_version_for(project),
        crate::MIDI_EXPRESSION_SCHEMA_VERSION
    );
    let bytes = crate::encode(project).unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["version"], crate::MIDI_EXPRESSION_SCHEMA_VERSION);
    assert!(
        json["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "midi_expression")
    );

    let decoded = crate::decode(&bytes).unwrap();
    assert_eq!(decoded, *project);

    // Downgrading the version header to 126 must be refused cleanly.
    let mut downgraded = json;
    downgraded["version"] = serde_json::json!(CAPABILITY_MANIFEST_SCHEMA_VERSION);
    let downgraded_bytes = serde_json::to_vec(&downgraded).unwrap();
    assert!(crate::decode(&downgraded_bytes).is_err());
}

#[test]
#[ignore = "release benchmark comparing schema 126 vs stacked schemas 113..=125"]
fn benchmark_schema126_vs_stacked_legacy() {
    let project = build_rich_multi_feature_project();
    let feature_count = post_112_feature_count(&project);
    let iterations = 40u32;

    // Warm up
    let stacked_bytes = crate::encode_stacked_legacy(&project).unwrap();
    let unified_bytes = crate::encode(&project).unwrap();
    assert_eq!(crate::decode(&stacked_bytes).unwrap(), project);
    assert_eq!(crate::decode(&unified_bytes).unwrap(), project);

    let t0 = Instant::now();
    for _ in 0..iterations {
        let bytes = crate::encode_stacked_legacy(&project).unwrap();
        std::hint::black_box(bytes);
    }
    let stacked_encode = t0.elapsed();

    let t1 = Instant::now();
    for _ in 0..iterations {
        let bytes = crate::encode(&project).unwrap();
        std::hint::black_box(bytes);
    }
    let unified_encode = t1.elapsed();

    let t2 = Instant::now();
    for _ in 0..iterations {
        let decoded = crate::decode(&stacked_bytes).unwrap();
        std::hint::black_box(decoded);
    }
    let stacked_decode = t2.elapsed();

    let t3 = Instant::now();
    for _ in 0..iterations {
        let decoded = crate::decode(&unified_bytes).unwrap();
        std::hint::black_box(decoded);
    }
    let unified_decode = t3.elapsed();

    let enc_speedup = stacked_encode.as_secs_f64() / unified_encode.as_secs_f64();
    let dec_speedup = stacked_decode.as_secs_f64() / unified_decode.as_secs_f64();

    eprintln!(
        "=== Schema 126 vs Stacked 113..=125 ({feature_count} post-112 features, {iterations} iters) ==="
    );
    eprintln!(
        "bytes:   stacked={} B, unified={} B ({:.2}x smaller)",
        stacked_bytes.len(),
        unified_bytes.len(),
        stacked_bytes.len() as f64 / unified_bytes.len() as f64
    );
    eprintln!(
        "encode:  stacked={:?} ({:.2} ms/iter), unified={:?} ({:.2} ms/iter) => {:.2}x faster",
        stacked_encode,
        stacked_encode.as_secs_f64() * 1000.0 / f64::from(iterations),
        unified_encode,
        unified_encode.as_secs_f64() * 1000.0 / f64::from(iterations),
        enc_speedup
    );
    eprintln!(
        "decode:  stacked={:?} ({:.2} ms/iter), unified={:?} ({:.2} ms/iter) => {:.2}x faster",
        stacked_decode,
        stacked_decode.as_secs_f64() * 1000.0 / f64::from(iterations),
        unified_decode,
        unified_decode.as_secs_f64() * 1000.0 / f64::from(iterations),
        dec_speedup
    );
    assert!(
        enc_speedup > 3.0,
        "expected >3x encode speedup, got {enc_speedup:.2}x"
    );
    assert!(
        dec_speedup > 3.0,
        "expected >3x decode speedup, got {dec_speedup:.2}x"
    );
}

#[test]
#[ignore = "memory footprint probe for stacked legacy schemas 113..=125"]
fn bench_memory_stacked_legacy() {
    let project = build_rich_multi_feature_project();
    for _ in 0..40 {
        let bytes = crate::encode_stacked_legacy(&project).unwrap();
        let decoded = crate::decode(&bytes).unwrap();
        std::hint::black_box(decoded);
    }
}

#[test]
fn schema128_round_trip_and_older_schema_refusal() {
    use hex_project::{CurveTension, MixerAutomationPoint, MixerLaneTarget};

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "pad".into(),
        }))
        .unwrap()
    else {
        panic!("expected track");
    };
    let Created::ReturnTrack(ret) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "verb".into(),
        }))
        .unwrap()
    else {
        panic!("expected return");
    };
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: NativeDeviceState::new(DeviceTypeId::new("hex.utility").unwrap(), 1, vec![])
                .unwrap(),
        }))
        .unwrap()
    else {
        panic!("expected device");
    };
    let curve = AutomationInterpolation::Curve(CurveTension::from_millis(650).unwrap());
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target: DeviceAutomationTarget::HostOutputGain,
                points: vec![
                    AutomationPoint {
                        beat: BeatTime::ZERO,
                        value: AutomationValue::new(0.1).unwrap(),
                        outgoing: curve,
                    },
                    AutomationPoint {
                        beat: BeatTime::from_quarters(4).unwrap(),
                        value: AutomationValue::new(0.9).unwrap(),
                        outgoing: AutomationInterpolation::Linear,
                    },
                ],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SetTrackMixerAutomation {
                track,
                target: MixerLaneTarget::Balance,
                points: vec![
                    MixerAutomationPoint {
                        beat: BeatTime::ZERO,
                        value: -0.75,
                        outgoing: curve,
                    },
                    MixerAutomationPoint {
                        beat: BeatTime::from_quarters(4).unwrap(),
                        value: 0.75,
                        outgoing: AutomationInterpolation::Step,
                    },
                ],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SetTrackMixerAutomation {
                track,
                target: MixerLaneTarget::Mute,
                points: vec![
                    MixerAutomationPoint {
                        beat: BeatTime::ZERO,
                        value: 0.0,
                        outgoing: AutomationInterpolation::Step,
                    },
                    MixerAutomationPoint {
                        beat: BeatTime::from_quarters(2).unwrap(),
                        value: 1.0,
                        outgoing: AutomationInterpolation::Step,
                    },
                ],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SetTrackMixerAutomation {
                track,
                target: MixerLaneTarget::Send(ret),
                points: vec![
                    MixerAutomationPoint {
                        beat: BeatTime::ZERO,
                        value: 0.0,
                        outgoing: AutomationInterpolation::Linear,
                    },
                    MixerAutomationPoint {
                        beat: BeatTime::from_quarters(4).unwrap(),
                        value: 0.8,
                        outgoing: AutomationInterpolation::Step,
                    },
                ],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::FreezeTrack {
            track,
            path: "frozen/pad.wav".into(),
            start: 0,
            duration: 96_000,
            frames: 96_000,
        }))
        .unwrap();

    let project = editor.project();
    assert_eq!(
        crate::schema_version_for(project),
        crate::AUTOMATION_CURVES_AND_FREEZE_SCHEMA_VERSION
    );
    let encoded = crate::encode(project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        json["version"],
        crate::AUTOMATION_CURVES_AND_FREEZE_SCHEMA_VERSION
    );
    let caps = json["capabilities"].as_array().unwrap();
    assert!(caps.iter().any(|c| c == "automation_curves_and_freeze"));

    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(&decoded, project);

    // Schema 127 must explicitly refuse schema 128 capability payloads.
    json["version"] = serde_json::json!(crate::MIDI_EXPRESSION_SCHEMA_VERSION);
    let downgraded = serde_json::to_vec(&json).unwrap();
    assert!(crate::decode(&downgraded).is_err());
}

#[test]
fn schema129_track_io_routing_round_trips_and_rejects_downgrade() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(source) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "src".into(),
        }))
        .unwrap()
    else {
        panic!("source track");
    };
    let Created::Track(bus) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "bus".into(),
        }))
        .unwrap()
    else {
        panic!("bus track");
    };
    editor
        .execute(Command::from(hex_project::RoutingCommand::SetTrackOutput {
            track: source,
            destination: hex_project::TrackOutputDestination::Track(bus),
        }))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::RoutingCommand::SetTrackInputMonitoring {
                track: bus,
                mode: hex_project::InputMonitoring::In,
            },
        ))
        .unwrap();

    let project = editor.project();
    assert_eq!(
        crate::schema_version_for(project),
        crate::TRACK_IO_ROUTING_SCHEMA_VERSION
    );
    let encoded = crate::encode(project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::TRACK_IO_ROUTING_SCHEMA_VERSION);
    let caps = json["capabilities"].as_array().unwrap();
    assert!(caps.iter().any(|c| c == "track_io_routing"));

    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(&decoded, project);
    assert_eq!(
        decoded.track(source).unwrap().output_destination(),
        hex_project::TrackOutputDestination::Track(bus)
    );
    assert_eq!(
        decoded.track(bus).unwrap().input_monitoring(),
        hex_project::InputMonitoring::In
    );

    // Schema 128 must refuse schema 129 capability / track_io payloads cleanly.
    json["version"] = serde_json::json!(crate::AUTOMATION_CURVES_AND_FREEZE_SCHEMA_VERSION);
    let downgraded = serde_json::to_vec(&json).unwrap();
    assert!(crate::decode(&downgraded).is_err());
}

#[test]
fn schema_130_round_trips_scene_follow_actions_and_refuses_older_schema_downgrade() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Scene(s1) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "intro".into(),
        }))
        .unwrap()
    else {
        panic!("scene 1");
    };
    let Created::Scene(s2) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "verse".into(),
        }))
        .unwrap()
    else {
        panic!("scene 2");
    };
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetSceneFollowAction {
                scene: s1,
                action: hex_project::SceneFollowAction::NextScene { after_bars: 2 },
            },
        ))
        .unwrap();

    let project = editor.project();
    assert_eq!(
        crate::schema_version_for(project),
        crate::SESSION_FOLLOW_ACTION_SCHEMA_VERSION
    );
    let encoded = crate::encode(project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::SESSION_FOLLOW_ACTION_SCHEMA_VERSION);
    let caps = json["capabilities"].as_array().unwrap();
    assert!(caps.iter().any(|c| c == "session_follow_action"));

    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(&decoded, project);
    assert_eq!(
        decoded.scenes()[0].follow_action(),
        hex_project::SceneFollowAction::NextScene { after_bars: 2 }
    );
    assert_eq!(
        decoded.scenes()[1].follow_action(),
        hex_project::SceneFollowAction::None
    );

    // Schema 129 must refuse schema 130 capability / scene_follow_actions payloads cleanly.
    json["version"] = serde_json::json!(crate::TRACK_IO_ROUTING_SCHEMA_VERSION);
    let downgraded = serde_json::to_vec(&json).unwrap();
    assert!(crate::decode(&downgraded).is_err());
    let _ = s2;
}

#[test]
fn schema_131_round_trips_linked_scene_placements_migrates_legacy_and_refuses_downgrade() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Scene(chorus) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "chorus".into(),
        }))
        .unwrap()
    else {
        panic!("scene");
    };
    editor
        .execute(Command::from(
            hex_project::SectionCommand::AddArrangementSection {
                name: "intro".into(),
                color: hex_project::ElementColor::Gray,
                start: hex_project::BeatTime::ZERO,
                end: hex_project::BeatTime::from_quarters(8).unwrap(),
            },
        ))
        .unwrap();
    // Save historical project without linked scenes -> stays below schema 131 and decodes with linked_scene = None.
    let historical_bytes = crate::encode(editor.project()).unwrap();
    let historical_version = crate::schema_version_for(editor.project());
    assert!(historical_version < crate::LINKED_SCENE_PLACEMENTS_SCHEMA_VERSION);
    let migrated = crate::decode(&historical_bytes).unwrap();
    assert_eq!(migrated.arrangement_sections()[0].linked_scene(), None);

    // Add two linked placements of `chorus`.
    let Created::ArrangementSection(first) = editor
        .execute(Command::from(
            hex_project::SectionCommand::PlaceLinkedScene {
                scene: chorus,
                start: hex_project::BeatTime::from_quarters(8).unwrap(),
                end: hex_project::BeatTime::from_quarters(16).unwrap(),
                color: hex_project::ElementColor::Blue,
            },
        ))
        .unwrap()
    else {
        panic!("first linked");
    };
    let Created::ArrangementSection(second) = editor
        .execute(Command::from(
            hex_project::SectionCommand::PlaceLinkedScene {
                scene: chorus,
                start: hex_project::BeatTime::from_quarters(24).unwrap(),
                end: hex_project::BeatTime::from_quarters(32).unwrap(),
                color: hex_project::ElementColor::Rose,
            },
        ))
        .unwrap()
    else {
        panic!("second linked");
    };

    let project = editor.project();
    assert_eq!(
        crate::schema_version_for(project),
        crate::LINKED_SCENE_PLACEMENTS_SCHEMA_VERSION
    );
    let encoded = crate::encode(project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        json["version"],
        crate::LINKED_SCENE_PLACEMENTS_SCHEMA_VERSION
    );
    assert!(
        json["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "linked_scene_placements")
    );

    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(&decoded, project);
    assert_eq!(
        decoded.arrangement_section(first).unwrap().linked_scene(),
        Some(chorus)
    );
    assert_eq!(
        decoded.arrangement_section(second).unwrap().linked_scene(),
        Some(chorus)
    );

    // Overwriting historical file requires explicit schema-upgrade consent; original bytes stay untouched.
    let dir = crate::test_temp::TempDir::new("hex-schema131");
    let old_path = dir.join("legacy.hex");
    std::fs::write(&old_path, &historical_bytes).unwrap();
    let (loaded_old, old_token) = crate::load_with_token(&old_path).unwrap();
    assert_eq!(loaded_old.arrangement_sections()[0].linked_scene(), None);
    assert!(old_token.requires_schema_upgrade_for(project));
    assert!(old_token.requires_save_confirmation(project).unwrap());
    assert_eq!(std::fs::read(&old_path).unwrap(), historical_bytes);
    drop(dir);

    // Schema 130 must refuse schema 131 capability / linked_scene_id payloads cleanly.
    let mut downgraded = json.clone();
    downgraded["version"] = serde_json::json!(crate::SESSION_FOLLOW_ACTION_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());

    // Dangling linked_scene_id must be rejected cleanly on decode.
    json["project"]["arrangement_sections"][1]["linked_scene_id"] = serde_json::json!(99_999);
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn unified_schema_feature_table_is_sorted_complete_and_blocks_legacy_encoders() {
    // 1. SCHEMA_FEATURES is strictly sorted and matches SUPPORTED_CAPABILITIES 1:1.
    let table_caps: Vec<&str> = super::SCHEMA_FEATURES
        .iter()
        .map(|feature| feature.capability)
        .collect();
    assert_eq!(table_caps.as_slice(), super::SUPPORTED_CAPABILITIES);
    assert!(table_caps.windows(2).all(|pair| pair[0] < pair[1]));

    // 2. M9 MIDI expression refuses encode_schema22 and encode_schema20.
    let mut midi_editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = midi_editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "mpe".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let Created::Clip(clip) = midi_editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: hex_project::BeatTime::ZERO,
            length: hex_project::BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap()
    else {
        panic!("midi clip");
    };
    midi_editor
        .execute(Command::from(
            hex_project::MidiCommand::SetMidiExpressionLane {
                clip,
                kind: hex_project::MidiLaneKind::ControlChange(1),
                points: vec![hex_project::MidiLanePoint {
                    beat: hex_project::BeatTime::ZERO,
                    channel: 0,
                    value: 96,
                }],
            },
        ))
        .unwrap();
    assert!(crate::encode_schema22(midi_editor.project()).is_err());
    assert!(crate::encode_schema20(midi_editor.project()).is_err());

    // 3. M9 automation curves / track freeze refuse encode_schema22 and encode_schema20.
    let mut freeze_editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(ftrack) = freeze_editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "frozen".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    freeze_editor
        .execute(Command::from(hex_project::TrackCommand::FreezeTrack {
            track: ftrack,
            path: "frozen.wav".into(),
            start: 0,
            duration: 128,
            frames: 128,
        }))
        .unwrap();
    assert!(crate::encode_schema22(freeze_editor.project()).is_err());
    assert!(crate::encode_schema20(freeze_editor.project()).is_err());

    // 4. M9 track I/O routing refuses encode_schema22 and encode_schema20.
    let mut io_editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(iotrack) = io_editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "io".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    io_editor
        .execute(Command::from(
            hex_project::RoutingCommand::SetTrackInputMonitoring {
                track: iotrack,
                mode: hex_project::InputMonitoring::In,
            },
        ))
        .unwrap();
    assert!(crate::encode_schema22(io_editor.project()).is_err());
    assert!(crate::encode_schema20(io_editor.project()).is_err());

    // 5. Post-112 multi-feature projects refuse encode_schema22 and encode_schema20.
    let rich = build_rich_multi_feature_project();
    assert!(crate::encode_schema22(&rich).is_err());
    assert!(crate::encode_schema20(&rich).is_err());

    // 6. Top-level decode_impl size guard applies across legacy (schema 20/22/63) AND manifest schemas.
    let plain = Project::new(48_000).unwrap();
    for bytes in [
        crate::encode_schema20(&plain).unwrap(),
        crate::encode_schema22(&plain).unwrap(),
        crate::encode(&plain).unwrap(),
        crate::encode_capability_manifest(&plain).unwrap(),
    ] {
        let too_small = bytes.len() - 1;
        assert!(matches!(
            crate::decode_impl_within(&bytes, false, too_small),
            Err(StorageError::Invalid(
                "project exceeds the document size limit"
            ))
        ));
    }
}

#[test]
fn schema_132_round_trips_track_midi_processors_migrates_legacy_and_refuses_downgrade() {
    let pitch_type = hex_lattice_contract::DeviceTypeId::from_static("hex.midi.pitch");
    let pitch_state =
        hex_lattice_contract::NativeDeviceState::new(pitch_type, 1, vec![7, 24, 84, 2]).unwrap();

    // Legacy schema 63 project opens cleanly with no MIDI processor.
    let mut legacy_editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(legacy_track) = legacy_editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "legacy".into(),
        }))
        .unwrap()
    else {
        panic!("legacy track");
    };
    let legacy_bytes = crate::encode(legacy_editor.project()).unwrap();
    assert_eq!(
        crate::schema_version_for(legacy_editor.project()),
        crate::CURRENT_SCHEMA_VERSION
    );
    let migrated = crate::decode(&legacy_bytes).unwrap();
    assert!(
        migrated
            .track(legacy_track)
            .unwrap()
            .midi_processor()
            .is_none()
    );

    // Schema 132 project with track MIDI processor + bypass + instrument round-trips completely.
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "pitch-track".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let Created::Device(proc_id) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMidiProcessor {
                track,
                state: pitch_state.clone(),
            },
        ))
        .unwrap()
    else {
        panic!("midi processor");
    };
    editor
        .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
            device: proc_id,
            bypassed: true,
        }))
        .unwrap();

    let project = editor.project();
    assert_eq!(
        crate::schema_version_for(project),
        crate::MIDI_PROCESSOR_SCHEMA_VERSION
    );
    let encoded = crate::encode(project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::MIDI_PROCESSOR_SCHEMA_VERSION);
    let caps = json["capabilities"].as_array().unwrap();
    assert!(caps.iter().any(|c| c == "midi_processor"));

    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(&decoded, project);
    let decoded_proc = decoded.track(track).unwrap().midi_processor().unwrap();
    assert_eq!(decoded_proc.id(), proc_id);
    assert_eq!(decoded_proc.state(), &pitch_state);
    assert!(decoded_proc.bypassed());

    // Schema 131 must refuse schema 132 capability / track_midi_processors payloads cleanly.
    json["version"] = serde_json::json!(crate::LINKED_SCENE_PLACEMENTS_SCHEMA_VERSION);
    let downgraded = serde_json::to_vec(&json).unwrap();
    assert!(crate::decode(&downgraded).is_err());

    // Schema newer than NEWEST_SCHEMA_VERSION is refused as newer.
    json["version"] = serde_json::json!(crate::NEWEST_SCHEMA_VERSION + 1);
    let newer = serde_json::to_vec(&json).unwrap();
    assert!(crate::decode(&newer).is_err());
}

#[test]
fn schema_133_round_trips_device_output_routes_preserves_schema_132_and_refuses_downgrade() {
    use hex_project::{Command, Created, DeviceOutputDestination, Editor, TrackDeviceSlot};

    // A Schema 132 project without device_output_routes stays at Schema 132 on save and opens cleanly.
    let mut legacy_editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(inst_track) = legacy_editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "drums".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("instrument track");
    };
    let Created::Track(kick_track) = legacy_editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "kick".into(),
        }))
        .unwrap()
    else {
        panic!("kick track");
    };
    let Created::ReturnTrack(room_return) = legacy_editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "room".into(),
        }))
        .unwrap()
    else {
        panic!("room return");
    };
    let legacy_bytes = crate::encode(legacy_editor.project()).unwrap();
    assert!(
        crate::schema_version_for(legacy_editor.project())
            < crate::DEVICE_OUTPUT_ROUTES_SCHEMA_VERSION
    );
    assert_eq!(
        crate::decode(&legacy_bytes).unwrap(),
        *legacy_editor.project()
    );

    // Adding canonical multi-output routes promotes to Schema 133 with `device_output_routes`.
    let device = legacy_editor
        .project()
        .track(inst_track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    legacy_editor
        .execute(Command::from(
            hex_project::RoutingCommand::SetDeviceOutputRoute {
                device,
                bus_index: 1,
                destination: Some(DeviceOutputDestination::Track(kick_track)),
            },
        ))
        .unwrap();
    legacy_editor
        .execute(Command::from(
            hex_project::RoutingCommand::SetDeviceOutputRoute {
                device,
                bus_index: 3,
                destination: Some(DeviceOutputDestination::Return(room_return)),
            },
        ))
        .unwrap();
    legacy_editor
        .execute(Command::from(
            hex_project::RoutingCommand::SetDeviceOutputRoute {
                device,
                bus_index: 0,
                destination: Some(DeviceOutputDestination::Main),
            },
        ))
        .unwrap();

    let project = legacy_editor.project();
    assert_eq!(
        crate::schema_version_for(project),
        crate::DEVICE_OUTPUT_ROUTES_SCHEMA_VERSION
    );
    let encoded = crate::encode(project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::DEVICE_OUTPUT_ROUTES_SCHEMA_VERSION);
    let caps = json["capabilities"].as_array().unwrap();
    assert!(caps.iter().any(|c| c == "device_output_routes"));

    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(&decoded, project);
    assert_eq!(decoded.device_output_routes().len(), 3);
    assert_eq!(decoded.device_output_routes()[0].bus_index, 0);
    assert_eq!(
        decoded.device_output_routes()[1].destination,
        DeviceOutputDestination::Track(kick_track)
    );
    assert_eq!(
        decoded.device_output_routes()[2].destination,
        DeviceOutputDestination::Return(room_return)
    );

    // Schema 132 must refuse device_output_routes capability/payloads cleanly.
    let mut downgraded = json.clone();
    downgraded["version"] = serde_json::json!(crate::MIDI_PROCESSOR_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());

    // Malformed out-of-range bus_index is refused cleanly.
    let mut malformed = json.clone();
    malformed["project"]["device_output_routes"][0]["bus_index"] =
        serde_json::json!(hex_project::MAX_DEVICE_OUTPUT_BUSES);
    assert!(crate::decode(&serde_json::to_vec(&malformed).unwrap()).is_err());

    // Schema newer than NEWEST_SCHEMA_VERSION is refused as newer.
    json["version"] = serde_json::json!(crate::NEWEST_SCHEMA_VERSION + 1);
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn schema_134_round_trips_auto_first_section_migrates_legacy_and_refuses_downgrade() {
    use hex_project::{AutoFirstSection, BeatTime, Command, Created, Editor, Project};

    // Armed empty project promotes to schema 134 and round-trips faithfully.
    let armed = Project::new(48_000)
        .unwrap()
        .with_auto_first_section()
        .unwrap();
    assert_eq!(
        crate::schema_version_for(&armed),
        crate::AUTO_FIRST_SECTION_SCHEMA_VERSION
    );
    let armed_bytes = crate::encode(&armed).unwrap();
    assert_eq!(crate::decode(&armed_bytes).unwrap(), armed);

    // Adding a clip creates active section 1, which also round-trips on schema 134.
    let mut editor = Editor::new(armed, 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "lead".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(5).unwrap(),
        }))
        .unwrap();
    let active = editor.project().clone();
    let auto_id = active.arrangement_sections()[0].id();
    assert_eq!(
        active.auto_first_section(),
        AutoFirstSection::Active(auto_id)
    );

    let encoded = crate::encode(&active).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::AUTO_FIRST_SECTION_SCHEMA_VERSION);
    assert!(
        json["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cap| cap == "auto_first_section")
    );
    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(decoded, active);

    // Reopened project continues auto-sizing when clips grow.
    let mut reopened = Editor::new(decoded, 8).unwrap();
    reopened
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::from_quarters(8).unwrap(),
            length: BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap();
    assert_eq!(
        reopened.project().arrangement_sections()[0].end(),
        BeatTime::from_quarters(12).unwrap()
    );

    // Schema 133 must refuse auto_first_section payloads cleanly.
    let mut downgraded = json.clone();
    downgraded["version"] = serde_json::json!(crate::DEVICE_OUTPUT_ROUTES_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());

    // Newer schemas beyond NEWEST_SCHEMA_VERSION are refused.
    json["version"] = serde_json::json!(crate::NEWEST_SCHEMA_VERSION + 1);
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());

    // Historical projects without auto_first_section migrate as Manual.
    let legacy = Project::new(48_000).unwrap();
    let legacy_bytes = crate::encode(&legacy).unwrap();
    assert_eq!(
        crate::decode(&legacy_bytes).unwrap().auto_first_section(),
        AutoFirstSection::Manual
    );
}

#[test]
fn schema_135_migrates_legacy_untyped_focal_ranges_and_refuses_downgrade() {
    use hex_project::{BeatTime, Command, Created, Editor, ElementColor, FocalRange, Project};

    // Build a valid schema-135 historical document with untyped track_focal_ranges.
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let Created::MarkType(mt) = editor
        .execute(Command::from(hex_project::TrackCommand::AddMarkType {
            name: "foundation".into(),
            color: ElementColor::Orange,
        }))
        .unwrap()
    else {
        panic!("mark type");
    };
    editor
        .execute(Command::from(
            hex_project::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![track],
                start: BeatTime::from_quarters(4).unwrap(),
                end: BeatTime::from_quarters(12).unwrap(),
                mark_type: hex_project::FocalMarkTarget::Existing(mt),
            },
        ))
        .unwrap();

    // Synthesize an exact historical schema 135 JSON payload from a manifest base.
    let encoded_137 = crate::encode(editor.project()).unwrap();
    let mut legacy_135: Value = serde_json::from_slice(&encoded_137).unwrap();
    legacy_135["version"] = serde_json::json!(crate::TRACK_FOCAL_RANGES_SCHEMA_VERSION);
    legacy_135["capabilities"] = serde_json::json!(["track_focal_ranges"]);
    legacy_135["project"]
        .as_object_mut()
        .unwrap()
        .remove("mark_types");
    for entry in legacy_135["project"]["track_focal_ranges"]
        .as_array_mut()
        .unwrap()
    {
        for range in entry["ranges"].as_array_mut().unwrap() {
            range.as_object_mut().unwrap().remove("mark_type");
        }
    }

    let migrated = crate::decode(&serde_json::to_vec(&legacy_135).unwrap()).unwrap();
    assert_eq!(migrated.mark_types().len(), 1);
    let focus = &migrated.mark_types()[0];
    assert_eq!(focus.name(), "focus");
    assert_eq!(focus.color(), ElementColor::Amber);
    assert_eq!(
        migrated.track(track).unwrap().focal_ranges(),
        &[FocalRange::new(
            BeatTime::from_quarters(4).unwrap(),
            BeatTime::from_quarters(12).unwrap(),
            focus.id(),
        )
        .unwrap()]
    );

    // Schema 134 must refuse track_focal_ranges payloads cleanly.
    let mut downgraded = legacy_135.clone();
    downgraded["version"] = serde_json::json!(crate::AUTO_FIRST_SECTION_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());

    // Historical projects without focal ranges migrate cleanly with empty mark types & ranges.
    let mut legacy_editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(legacy_track) = legacy_editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "bass".into(),
        }))
        .unwrap()
    else {
        panic!("legacy track");
    };
    let legacy_bytes = crate::encode(legacy_editor.project()).unwrap();
    let reopened = crate::decode(&legacy_bytes).unwrap();
    assert!(reopened.mark_types().is_empty());
    assert!(
        reopened
            .track(legacy_track)
            .unwrap()
            .focal_ranges()
            .is_empty()
    );
}

#[test]
fn schema149_builtin_mute_roundtrips_without_a_catalog_and_refuses_downgrade() {
    use hex_project::{
        BeatTime, Command, Created, Editor, FocalMarkTarget, MarkTypeId, TrackCommand,
    };
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(TrackCommand::AddTrack {
            name: "lead".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(Command::from(TrackCommand::ToggleTrackFocalRange {
            tracks: vec![track],
            start: BeatTime::ZERO,
            end: BeatTime::ONE,
            mark_type: FocalMarkTarget::Existing(MarkTypeId::MUTE),
        }))
        .unwrap();
    editor
        .execute(Command::from(TrackCommand::AddReturnTrack {
            name: "fx".into(),
        }))
        .unwrap();
    let encoded = crate::encode(editor.project()).unwrap();
    assert_eq!(crate::decode(&encoded).unwrap(), *editor.project());
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::TRACK_MUTE_MARKS_SCHEMA_VERSION);
    json["version"] = serde_json::json!(148);
    json["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v != "track_mute_marks");
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn schema_137_round_trips_track_mark_types_refuses_downgrade_and_rejects_malformed() {
    use hex_project::{
        BeatTime, Command, Created, Editor, ElementColor, FocalMarkTarget, FocalRange, Project,
    };

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "lead".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let Created::MarkType(foundation) = editor
        .execute(Command::from(hex_project::TrackCommand::AddMarkType {
            name: "foundation".into(),
            color: ElementColor::Orange,
        }))
        .unwrap()
    else {
        panic!("foundation");
    };
    let Created::MarkType(motion) = editor
        .execute(Command::from(hex_project::TrackCommand::AddMarkType {
            name: "motion".into(),
            color: ElementColor::Green,
        }))
        .unwrap()
    else {
        panic!("motion");
    };

    // Mark types without any ranges still require schema 137 (`track_mark_types`).
    assert_eq!(
        crate::schema_version_for(editor.project()),
        crate::TRACK_MARK_TYPES_SCHEMA_VERSION
    );
    let types_only = crate::encode(editor.project()).unwrap();
    let types_only_json: Value = serde_json::from_slice(&types_only).unwrap();
    assert_eq!(
        types_only_json["version"],
        crate::TRACK_MARK_TYPES_SCHEMA_VERSION
    );
    assert_eq!(
        types_only_json["capabilities"],
        serde_json::json!(["track_mark_types"])
    );
    assert_eq!(crate::decode(&types_only).unwrap(), *editor.project());

    // Paint adjacent ranges of different mark types.
    editor
        .execute(Command::from(
            hex_project::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![track],
                start: BeatTime::from_quarters(0).unwrap(),
                end: BeatTime::from_quarters(4).unwrap(),
                mark_type: FocalMarkTarget::Existing(foundation),
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![track],
                start: BeatTime::from_quarters(4).unwrap(),
                end: BeatTime::from_quarters(8).unwrap(),
                mark_type: FocalMarkTarget::Existing(motion),
            },
        ))
        .unwrap();

    let project = editor.project().clone();
    let encoded = crate::encode(&project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::TRACK_MARK_TYPES_SCHEMA_VERSION);
    let caps = json["capabilities"].as_array().unwrap();
    assert!(caps.iter().any(|cap| cap == "track_mark_types"));
    assert!(caps.iter().any(|cap| cap == "track_focal_ranges"));

    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(decoded, project);
    assert_eq!(
        decoded.track(track).unwrap().focal_ranges(),
        &[
            FocalRange::new(
                BeatTime::from_quarters(0).unwrap(),
                BeatTime::from_quarters(4).unwrap(),
                foundation,
            )
            .unwrap(),
            FocalRange::new(
                BeatTime::from_quarters(4).unwrap(),
                BeatTime::from_quarters(8).unwrap(),
                motion,
            )
            .unwrap(),
        ]
    );

    // Schema 136 must refuse schema-137 track_mark_types payloads cleanly.
    let mut downgraded = json.clone();
    downgraded["version"] = serde_json::json!(crate::FADE_ENDPOINT_FLOORS_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());

    // Schema 137 rejects focal ranges missing mark_type.
    let mut missing_type = json.clone();
    missing_type["project"]["track_focal_ranges"][0]["ranges"][0]
        .as_object_mut()
        .unwrap()
        .remove("mark_type");
    assert!(crate::decode(&serde_json::to_vec(&missing_type).unwrap()).is_err());

    // Schema 137 rejects focal ranges referencing an unknown mark_type ID.
    let mut unknown_type = json.clone();
    unknown_type["project"]["track_focal_ranges"][0]["ranges"][0]["mark_type"] =
        serde_json::json!(999_999);
    assert!(crate::decode(&serde_json::to_vec(&unknown_type).unwrap()).is_err());

    // Newer schemas beyond newest are refused.
    json["version"] = serde_json::json!(crate::NEWEST_SCHEMA_VERSION + 1);
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn schema_136_round_trips_fade_endpoint_floors_migrates_legacy_and_refuses_downgrade() {
    use hex_project::{ClipFade, Command, Created, Editor, Project};
    use std::path::PathBuf;

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "guitar".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let Created::Asset(asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: PathBuf::from("guitar.wav"),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("asset");
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track,
            asset,
            start: 0,
            duration: 48_000,
            source_offset: 0,
            source_length: 48_000,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("clip");
    };
    let lifted = ClipFade::new(48_000, 0, 8_000, 12_000)
        .unwrap()
        .with_endpoint_floors(350, 725)
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetClipFadeEnvelope { clip, fade: lifted },
        ))
        .unwrap();
    let project = editor.project().clone();
    assert_eq!(
        crate::schema_version_for(&project),
        crate::FADE_ENDPOINT_FLOORS_SCHEMA_VERSION
    );

    let encoded = crate::encode(&project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::FADE_ENDPOINT_FLOORS_SCHEMA_VERSION);
    assert!(
        json["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cap| cap == "fade_endpoint_floors")
    );
    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(decoded, project);
    assert_eq!(
        decoded.clip(clip).unwrap().fade().endpoint_floors(),
        [350, 725]
    );

    // Schema 135 must refuse fade_endpoint_floors payloads cleanly (with or without capability).
    let mut downgraded = json.clone();
    downgraded["version"] = serde_json::json!(crate::TRACK_FOCAL_RANGES_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());
    downgraded["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|cap| cap != "fade_endpoint_floors");
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());

    // Newer schemas beyond NEWEST_SCHEMA_VERSION are refused.
    json["version"] = serde_json::json!(crate::NEWEST_SCHEMA_VERSION + 1);
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());

    // Projects without lifted floors stay compatible with earlier schemas and reopen with [0, 0].
    let mut legacy = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(legacy_track) = legacy
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "vox".into(),
        }))
        .unwrap()
    else {
        panic!("legacy track");
    };
    let Created::Asset(legacy_asset) = legacy
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: PathBuf::from("vox.wav"),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("legacy asset");
    };
    let Created::Clip(legacy_clip) = legacy
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track: legacy_track,
            asset: legacy_asset,
            start: 0,
            duration: 48_000,
            source_offset: 0,
            source_length: 48_000,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("legacy clip");
    };
    legacy
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip: legacy_clip,
            fade_in: 4_000,
            fade_out: 4_000,
        }))
        .unwrap();
    assert!(
        crate::schema_version_for(legacy.project()) < crate::FADE_ENDPOINT_FLOORS_SCHEMA_VERSION
    );
    let legacy_bytes = crate::encode(legacy.project()).unwrap();
    let reopened = crate::decode(&legacy_bytes).unwrap();
    assert_eq!(
        reopened.clip(legacy_clip).unwrap().fade().endpoint_floors(),
        [0, 0]
    );
}

fn note_snapshot_editor() -> Editor {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "keys".into(),
        }))
        .unwrap()
    else {
        panic!("midi track");
    };
    let state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.operator"),
        1,
        vec![],
    )
    .unwrap();
    let Created::Device(instrument) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument { track, state },
        ))
        .unwrap()
    else {
        panic!("instrument");
    };
    let source_id = hex_project::ModulationSourceId::new(editor.project().next_identity()).unwrap();
    let mut payload = Vec::new();
    payload.extend_from_slice(&25_000u32.to_le_bytes()); // glide_micros = 25 ms
    payload.push(1u8); // 1 note snapshot
    payload.push(60u8); // C3
    payload.extend_from_slice(&16_384i16.to_le_bytes()); // channel 1 offset
    for _ in 1..8 {
        payload.extend_from_slice(&0i16.to_le_bytes());
    }
    let mod_state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::modulator::NOTE_SNAPSHOTS,
        1,
        payload,
    )
    .unwrap();
    let modulation = hex_project::DeviceModulation::new(
        vec![hex_project::Modulator {
            input_track: None,
            scale: Default::default(),
            id: source_id,
            color: hex_project::ElementColor::TRACK_CHOICES[0],
            enabled: true,
            state: mod_state,
        }],
        Vec::new(),
    )
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device: instrument,
                modulation,
            },
        ))
        .unwrap();

    editor
}

#[test]
fn full_keyboard_requires_schema_191_only_beyond_the_legacy_limit() {
    let dir = crate::test_temp::TempDir::new("note-keyboard");
    let original = dir.join("sparse.hex");
    let expanded = dir.join("full.hex");
    let mut editor = note_snapshot_editor();
    crate::save_new(&original, editor.project()).unwrap();
    let (legacy, token) = crate::load_with_token(&original).unwrap();
    let instrument = legacy.devices().next().unwrap();
    let mut sources = instrument.modulation().sources().to_vec();
    let mut payload = 25_000u32.to_le_bytes().to_vec();
    payload.push(128);
    for pitch in 0u8..=127 {
        payload.push(pitch);
        for offset in 0i16..8 {
            payload.extend_from_slice(&(i16::from(pitch) * 8 + offset).to_le_bytes());
        }
    }
    sources[0].state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::modulator::NOTE_SNAPSHOTS,
        2,
        payload,
    )
    .unwrap();
    editor
        .execute(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device: instrument.id(),
                modulation: hex_project::DeviceModulation::new(sources, vec![]).unwrap(),
            }
            .into(),
        )
        .unwrap();
    let full = editor.project().clone();
    assert_eq!(crate::schema_version_for(&full), 191);
    assert!(token.requires_schema_upgrade_for(&full));
    assert!(editor.undo());
    assert_eq!(editor.project(), &legacy);
    assert!(editor.redo());
    assert_eq!(editor.project(), &full);
    crate::save_new(&expanded, editor.project()).unwrap();
    assert_eq!(crate::load(&expanded).unwrap(), full);
    assert_eq!(crate::load(&original).unwrap(), legacy);

    let mut json: Value = serde_json::from_slice(&std::fs::read(expanded).unwrap()).unwrap();
    let caps = json["capabilities"].as_array_mut().unwrap();
    assert!(caps.iter().any(|c| c == "full_note_snapshots"));
    caps.retain(|c| c != "full_note_snapshots");
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
    json["version"] = serde_json::json!(190);
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn schema_138_round_trips_note_snapshots_modulator_and_refuses_downgrade() {
    let editor = note_snapshot_editor();
    let project = editor.project().clone();
    assert_eq!(
        crate::schema_version_for(&project),
        crate::NOTE_SNAPSHOTS_MODULATOR_SCHEMA_VERSION
    );
    let encoded = crate::encode(&project).unwrap();
    let json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        json["version"],
        crate::NOTE_SNAPSHOTS_MODULATOR_SCHEMA_VERSION
    );
    let caps = json["capabilities"].as_array().unwrap();
    assert!(caps.iter().any(|cap| cap == "note_snapshots_modulator"));

    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(decoded, project);

    // Schema 137 must refuse schema-138 note_snapshots_modulator cleanly.
    let mut downgraded = json.clone();
    downgraded["version"] = serde_json::json!(crate::TRACK_MARK_TYPES_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());
}

#[test]
fn schema_139_round_trips_clap_opaque_state_undo_redo_future_version_and_refuses_downgrade() {
    use hex_plugin_state::clap::{
        ClapBinaryIdentity, ClapIdentity, ClapState, encode as encode_clap,
    };

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "clap fx".into(),
        }))
        .unwrap()
    else {
        panic!("audio track");
    };
    let identity = ClapIdentity {
        plugin_id: "org.hex.controlled.offline-gain",
        profile: "clap-stereo-effect-v1",
        binary: ClapBinaryIdentity {
            executable_sha256: [0x33; 32],
            info_sha256: [0x44; 32],
        },
    };
    let initial_state = encode_clap(ClapState {
        identity: identity.clone(),
        state: Some(b"initial-clap-chunk"),
    })
    .unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: initial_state.clone(),
        }))
        .unwrap()
    else {
        panic!("clap device");
    };

    // Update state and verify Undo/Redo preserves exact opaque bytes.
    let updated_state = encode_clap(ClapState {
        identity: identity.clone(),
        state: Some(b"updated-clap-chunk-v1"),
    })
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device,
                state: updated_state.clone(),
            },
        ))
        .unwrap();
    assert_eq!(
        editor.project().device(device).unwrap().state(),
        &updated_state
    );
    assert!(editor.undo());
    assert_eq!(
        editor.project().device(device).unwrap().state(),
        &initial_state
    );
    assert!(editor.redo());
    assert_eq!(
        editor.project().device(device).unwrap().state(),
        &updated_state
    );

    // Unknown future state version stays intact through save/reopen without reconstruction.
    let future_state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::CLAP_DEVICE_TYPE_ID,
        2,
        vec![0xde, 0xad, 0xbe, 0xef],
    )
    .unwrap();
    let Created::Device(future_device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: future_state.clone(),
        }))
        .unwrap()
    else {
        panic!("future clap device");
    };

    let project = editor.project().clone();
    assert_eq!(
        crate::schema_version_for(&project),
        crate::CLAP_DEVICE_STATE_SCHEMA_VERSION
    );
    let encoded = crate::encode(&project).unwrap();
    let json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::CLAP_DEVICE_STATE_SCHEMA_VERSION);
    let caps = json["capabilities"].as_array().unwrap();
    assert!(caps.iter().any(|cap| cap == "clap_device_state"));

    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(decoded, project);
    assert_eq!(decoded.device(device).unwrap().state(), &updated_state);
    assert_eq!(
        decoded.device(future_device).unwrap().state(),
        &future_state
    );

    // Schema 138 must refuse schema-139 clap_device_state payloads cleanly.
    let mut downgraded = json.clone();
    downgraded["version"] = serde_json::json!(crate::NOTE_SNAPSHOTS_MODULATOR_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());
}

#[test]
fn schema_140_round_trips_device_bypass_automation_and_refuses_downgrade() {
    use hex_lattice_contract::{DeviceAutomationTarget, DeviceTypeId, NativeDeviceState};
    use hex_project::{AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime};

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "bypass track".into(),
        }))
        .unwrap()
    else {
        panic!("midi track");
    };
    let Created::Device(instrument) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: NativeDeviceState::new(
                    DeviceTypeId::from_static("hex.instrument.subtractive"),
                    1,
                    vec![],
                )
                .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("instrument");
    };
    let Created::Device(midi_proc) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMidiProcessor {
                track,
                state: NativeDeviceState::new(
                    DeviceTypeId::from_static("hex.midi.pitch"),
                    1,
                    vec![],
                )
                .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("midi processor");
    };
    let Created::Device(effect) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: NativeDeviceState::new(DeviceTypeId::from_static("hex.utility"), 1, vec![])
                .unwrap(),
        }))
        .unwrap()
    else {
        panic!("effect");
    };
    // Without HostBypass automation, project stays below schema 140.
    assert!(
        crate::schema_version_for(editor.project())
            < crate::DEVICE_BYPASS_AUTOMATION_SCHEMA_VERSION
    );

    let points = vec![
        AutomationPoint {
            beat: BeatTime::ZERO,
            value: AutomationValue::new(0.0).unwrap(),
            outgoing: AutomationInterpolation::Step,
        },
        AutomationPoint {
            beat: BeatTime::from_quarters(2).unwrap(),
            value: AutomationValue::new(1.0).unwrap(),
            outgoing: AutomationInterpolation::Step,
        },
    ];
    for device in [instrument, midi_proc, effect] {
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device,
                    target: DeviceAutomationTarget::HostBypass,
                    points: points.clone(),
                },
            ))
            .unwrap();
    }

    let project = editor.project().clone();
    assert_eq!(
        crate::schema_version_for(&project),
        crate::DEVICE_BYPASS_AUTOMATION_SCHEMA_VERSION
    );
    let encoded = crate::encode(&project).unwrap();
    let json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        json["version"],
        crate::DEVICE_BYPASS_AUTOMATION_SCHEMA_VERSION
    );
    let caps = json["capabilities"].as_array().unwrap();
    assert!(caps.iter().any(|cap| cap == "device_bypass_automation"));

    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(decoded, project);

    // Schema 139 must refuse device_bypass_automation payloads cleanly.
    let mut downgraded = json.clone();
    downgraded["version"] = serde_json::json!(crate::CLAP_DEVICE_STATE_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());

    // Newer schema than NEWEST_SCHEMA_VERSION is refused.
    let mut future = json;
    future["version"] = serde_json::json!(crate::NEWEST_SCHEMA_VERSION + 1);
    assert!(crate::decode(&serde_json::to_vec(&future).unwrap()).is_err());
}

#[test]
fn schema_141_round_trips_project_target_gain_and_migrates_older_projects() {
    let historical_bytes =
        include_bytes!("../../../tests/fixtures/track-name-origin/schema62.json");
    let migrated = crate::decode(historical_bytes).unwrap();
    assert_eq!(migrated.target_gain_db(), None);
    assert!(crate::schema_version_for(&migrated) < crate::TARGET_GAIN_SCHEMA_VERSION);

    let mut editor = Editor::new(migrated, 8).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTargetGain {
            target_db: Some(-6.0),
        }))
        .unwrap();
    let project = editor.project().clone();
    assert_eq!(
        crate::schema_version_for(&project),
        crate::TARGET_GAIN_SCHEMA_VERSION
    );
    let encoded = crate::encode(&project).unwrap();
    let json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        json["version"],
        serde_json::json!(crate::TARGET_GAIN_SCHEMA_VERSION)
    );
    assert!(
        json["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cap| cap == "project_target_gain")
    );
    assert_eq!(json["project"]["target_gain_db"], serde_json::json!(-6.0));
    assert_eq!(crate::decode(&encoded).unwrap(), project);

    // Schema 140 must refuse target_gain_db cleanly.
    let mut downgraded = json.clone();
    downgraded["version"] = serde_json::json!(crate::DEVICE_BYPASS_AUTOMATION_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());

    // Malformed / out-of-range target gains are rejected without data corruption.
    for invalid in [
        serde_json::json!(1.0),
        serde_json::json!(-61.0),
        serde_json::json!("loud"),
    ] {
        let mut malformed = json.clone();
        malformed["project"]["target_gain_db"] = invalid;
        assert!(crate::decode(&serde_json::to_vec(&malformed).unwrap()).is_err());
    }

    // Legacy encoders refuse projects carrying a target gain.
    assert!(crate::encode_schema22(&project).is_err());
    assert!(crate::encode_schema20(&project).is_err());

    // Clearing target gain returns the project below schema 141.
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTargetGain {
            target_db: None,
        }))
        .unwrap();
    assert!(crate::schema_version_for(editor.project()) < crate::TARGET_GAIN_SCHEMA_VERSION);
}

#[test]
fn schema_142_round_trips_device_chain_out_sections_and_migrates_older_projects() {
    let historical_bytes =
        include_bytes!("../../../tests/fixtures/track-name-origin/schema62.json");
    let migrated = crate::decode(historical_bytes).unwrap();
    assert!(!migrated.has_out_section_devices());
    assert!(crate::schema_version_for(&migrated) < crate::DEVICE_CHAIN_OUT_SECTION_SCHEMA_VERSION);

    let mut editor = Editor::new(migrated, 16).unwrap();
    let track = editor.project().tracks()[0].id();
    let Created::ReturnTrack(ret) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "verb".into(),
        }))
        .unwrap()
    else {
        panic!("expected return track");
    };
    let fx = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::new("hex.utility").unwrap(),
        1,
        b"out".to_vec(),
    )
    .unwrap();
    for owner in [
        hex_project::DeviceChainOwner::Track(track),
        hex_project::DeviceChainOwner::Return(ret),
        hex_project::DeviceChainOwner::Main,
    ] {
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertDeviceInSection {
                    owner,
                    section: hex_project::DeviceChainSection::Out,
                    before: None,
                    state: fx.clone(),
                },
            ))
            .unwrap();
    }
    let project = editor.project().clone();
    assert_eq!(
        crate::schema_version_for(&project),
        crate::DEVICE_CHAIN_OUT_SECTION_SCHEMA_VERSION
    );
    let encoded = crate::encode(&project).unwrap();
    let json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        json["version"],
        serde_json::json!(crate::DEVICE_CHAIN_OUT_SECTION_SCHEMA_VERSION)
    );
    assert!(
        json["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cap| cap == "device_chain_out_section")
    );
    assert_eq!(
        json["project"]["device_chain_out_sections"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(crate::decode(&encoded).unwrap(), project);

    // Schema 141 must refuse device_chain_out_sections cleanly.
    let mut downgraded = json.clone();
    downgraded["version"] = serde_json::json!(crate::TARGET_GAIN_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());

    // Malformed count exceeding devices length is rejected.
    let mut malformed = json.clone();
    malformed["project"]["device_chain_out_sections"][0]["count"] = serde_json::json!(99);
    assert!(crate::decode(&serde_json::to_vec(&malformed).unwrap()).is_err());

    // Legacy encoders refuse projects carrying out-section devices.
    assert!(crate::encode_schema22(&project).is_err());
    assert!(crate::encode_schema20(&project).is_err());

    // Removing all out-section devices drops back below schema 142.
    let out_ids: Vec<_> = project
        .track(track)
        .unwrap()
        .out_devices()
        .iter()
        .chain(
            project
                .return_tracks()
                .iter()
                .find(|r| r.id() == ret)
                .unwrap()
                .out_devices(),
        )
        .chain(project.main_section_devices(hex_project::DeviceChainSection::Out))
        .map(|d| d.id())
        .collect();
    for id in out_ids {
        editor
            .execute(Command::from(hex_project::DeviceCommand::RemoveDevice(id)))
            .unwrap();
    }
    assert!(
        crate::schema_version_for(editor.project())
            < crate::DEVICE_CHAIN_OUT_SECTION_SCHEMA_VERSION
    );
}

#[test]
fn schema143_group_track_limit_round_trips_and_refuses_downgrade_or_invalid_entries() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(t1) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "kick".into(),
        }))
        .unwrap()
    else {
        panic!("t1");
    };
    let Created::Track(t2) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "snare".into(),
        }))
        .unwrap()
    else {
        panic!("t2");
    };
    let Created::Track(group) = editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[t1, t2]).unwrap(),
            name: "drums".into(),
        }))
        .unwrap()
    else {
        panic!("group");
    };

    // Without any group track limit, projects remain below schema 143 and migrate cleanly.
    let without_limit = editor.project().clone();
    assert!(crate::schema_version_for(&without_limit) < crate::GROUP_TRACK_LIMIT_SCHEMA_VERSION);
    let older_bytes = crate::encode(&without_limit).unwrap();
    let migrated = crate::decode(&older_bytes).unwrap();
    assert_eq!(migrated.track(group).unwrap().group_track_limit(), None);

    editor
        .execute(Command::from(
            hex_project::TrackCommand::SetGroupTrackLimit {
                track: group,
                limit: Some(8),
            },
        ))
        .unwrap();
    let project = editor.project().clone();
    assert_eq!(
        crate::schema_version_for(&project),
        crate::GROUP_TRACK_LIMIT_SCHEMA_VERSION
    );
    let encoded = crate::encode(&project).unwrap();
    let json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        json["version"],
        serde_json::json!(crate::GROUP_TRACK_LIMIT_SCHEMA_VERSION)
    );
    assert!(
        json["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cap| cap == "group_track_limit")
    );
    assert_eq!(
        json["project"]["group_track_limits"],
        serde_json::json!([{ "track": group.value(), "limit": 8 }])
    );
    assert_eq!(crate::decode(&encoded).unwrap(), project);

    // Schema 142 must refuse group_track_limits cleanly.
    let mut downgraded = json.clone();
    downgraded["version"] = serde_json::json!(crate::DEVICE_CHAIN_OUT_SECTION_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());

    // Malformed limits (0, >999, non-group track, missing track) are rejected.
    for entry in [
        serde_json::json!({ "track": group.value(), "limit": 0 }),
        serde_json::json!({
            "track": group.value(),
            "limit": hex_project::MAX_GROUP_TRACK_LIMIT + 1
        }),
        serde_json::json!({ "track": t1.value(), "limit": 4 }),
        serde_json::json!({ "track": 999, "limit": 4 }),
    ] {
        let mut malformed = json.clone();
        malformed["project"]["group_track_limits"] = Value::Array(vec![entry]);
        assert!(crate::decode(&serde_json::to_vec(&malformed).unwrap()).is_err());
    }

    // Legacy encoders refuse projects carrying group track limits.
    assert!(crate::encode_schema22(&project).is_err());
    assert!(crate::encode_schema20(&project).is_err());

    // Clearing the limit drops back below schema 143.
    editor
        .execute(Command::from(
            hex_project::TrackCommand::SetGroupTrackLimit {
                track: group,
                limit: None,
            },
        ))
        .unwrap();
    assert!(crate::schema_version_for(editor.project()) < crate::GROUP_TRACK_LIMIT_SCHEMA_VERSION);
}

#[test]
fn schema_144_round_trips_audio_clip_loop_range_and_repeat_lead_in_and_migrates_older_projects() {
    let historical_bytes =
        include_bytes!("../../../tests/fixtures/track-name-origin/schema62.json");
    let migrated = crate::decode(historical_bytes).unwrap();
    assert!(crate::schema_version_for(&migrated) < crate::AUDIO_CLIP_LOOP_LEAD_IN_SCHEMA_VERSION);

    let mut editor = Editor::new(migrated, 16).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "drum".into(),
            path: "drum.wav".into(),
            sample_rate: 48_000,
            frames: 8_000,
        }))
        .unwrap()
    else {
        panic!("expected imported audio clip");
    };
    assert!(
        crate::schema_version_for(editor.project()) < crate::AUDIO_CLIP_LOOP_LEAD_IN_SCHEMA_VERSION
    );

    // 1. Unlooped clip with retained loop_range requires schema 144.
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: hex_project::AudioViewResizeOperation::ScopeRange {
                    start: 2_000,
                    end: 6_000,
                    looping: false,
                },
            },
        ))
        .unwrap();
    let unlooped = editor.project().clone();
    assert_eq!(
        unlooped
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .loop_range,
        Some((2_000, 6_000))
    );
    assert_eq!(
        crate::schema_version_for(&unlooped),
        crate::AUDIO_CLIP_LOOP_LEAD_IN_SCHEMA_VERSION
    );
    let encoded_unlooped = crate::encode(&unlooped).unwrap();
    let json_unlooped: Value = serde_json::from_slice(&encoded_unlooped).unwrap();
    assert_eq!(
        json_unlooped["version"],
        serde_json::json!(crate::AUDIO_CLIP_LOOP_LEAD_IN_SCHEMA_VERSION)
    );
    assert!(
        json_unlooped["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cap| cap == "audio_clip_loop_lead_in")
    );
    assert_eq!(crate::decode(&encoded_unlooped).unwrap(), unlooped);

    // Schema 143 must refuse retained loop_range cleanly.
    let mut downgraded = json_unlooped.clone();
    downgraded["version"] = serde_json::json!(crate::GROUP_TRACK_LIMIT_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());

    // Newer than NEWEST_SCHEMA_VERSION is refused.
    let mut future = json_unlooped.clone();
    future["version"] = serde_json::json!(crate::NEWEST_SCHEMA_VERSION + 1);
    assert!(crate::decode(&serde_json::to_vec(&future).unwrap()).is_err());

    // Legacy encoders refuse projects carrying loop_range.
    assert!(crate::encode_schema22(&unlooped).is_err());
    assert!(crate::encode_schema20(&unlooped).is_err());

    // 2. Looped clip with repeat_lead_in (play_start < loop_start) requires schema 144.
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipLooping {
            clip,
            looping: true,
        }))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: hex_project::AudioViewResizeOperation::PlayStart { position: 500 },
            },
        ))
        .unwrap();
    let lead_in = editor.project().clone();
    let lead_edit = lead_in.clip(clip).unwrap().audio_edit().unwrap();
    assert_eq!(lead_edit.loop_range, None);
    assert_eq!(lead_edit.repeat_lead_in, Some(1_500));
    assert_eq!(
        crate::schema_version_for(&lead_in),
        crate::AUDIO_CLIP_LOOP_LEAD_IN_SCHEMA_VERSION
    );
    let encoded_lead = crate::encode(&lead_in).unwrap();
    let json_lead: Value = serde_json::from_slice(&encoded_lead).unwrap();
    assert_eq!(
        json_lead["version"],
        serde_json::json!(crate::AUDIO_CLIP_LOOP_LEAD_IN_SCHEMA_VERSION)
    );
    assert_eq!(crate::decode(&encoded_lead).unwrap(), lead_in);

    // Schema 143 must refuse repeat_lead_in cleanly even if capability header is stripped.
    let mut downgraded_lead = json_lead.clone();
    downgraded_lead["version"] = serde_json::json!(crate::GROUP_TRACK_LIMIT_SCHEMA_VERSION);
    downgraded_lead["capabilities"] = serde_json::json!([]);
    assert!(crate::decode(&serde_json::to_vec(&downgraded_lead).unwrap()).is_err());

    // Moving play_start inside the loop clears repeat_lead_in and drops back below schema 144.
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: hex_project::AudioViewResizeOperation::PlayStart { position: 2_000 },
            },
        ))
        .unwrap();
    assert_eq!(
        editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .repeat_lead_in,
        None
    );
    assert!(
        crate::schema_version_for(editor.project()) < crate::AUDIO_CLIP_LOOP_LEAD_IN_SCHEMA_VERSION
    );
}

#[test]
fn schema145_solo_lock_roundtrip_migration_and_downgrade_refusal() {
    // Historical schema 144 fixture without solo_locked_tracks migrates cleanly.
    let empty = Project::new(48_000).unwrap();
    let mut legacy_doc: Value =
        serde_json::from_slice(&crate::encode_capability_manifest(&empty).unwrap()).unwrap();
    legacy_doc["version"] = serde_json::json!(crate::AUDIO_CLIP_LOOP_LEAD_IN_SCHEMA_VERSION);
    let migrated = crate::decode(&serde_json::to_vec(&legacy_doc).unwrap()).unwrap();
    assert!(!migrated.has_solo_locked_tracks());
    assert!(crate::schema_version_for(&migrated) < crate::SOLO_LOCK_SCHEMA_VERSION);

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(sub) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "sub".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let Created::Track(foundation) = editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[sub]).unwrap(),
            name: "foundation".into(),
        }))
        .unwrap()
    else {
        panic!("group");
    };
    assert!(crate::schema_version_for(editor.project()) < crate::SOLO_LOCK_SCHEMA_VERSION);

    // Enabling locked solo upgrades saved schema to 145 with `solo_lock`.
    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSoloLock {
            track: foundation,
        }))
        .unwrap();
    assert_eq!(
        crate::schema_version_for(editor.project()),
        crate::SOLO_LOCK_SCHEMA_VERSION
    );
    let encoded = crate::encode(editor.project()).unwrap();
    let doc: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        doc["version"],
        serde_json::json!(crate::SOLO_LOCK_SCHEMA_VERSION)
    );
    assert!(
        doc["capabilities"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("solo_lock"))
    );
    let decoded = crate::decode(&encoded).unwrap();
    assert!(decoded.track(foundation).unwrap().solo_locked());
    assert!(!decoded.track(sub).unwrap().solo_locked());

    // Schema 144 must refuse solo_locked_tracks cleanly even if capability header is stripped.
    let mut downgraded = doc.clone();
    downgraded["version"] = serde_json::json!(crate::AUDIO_CLIP_LOOP_LEAD_IN_SCHEMA_VERSION);
    downgraded["capabilities"] = serde_json::json!([]);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());

    // Unlocking drops back below schema 145.
    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSoloLock {
            track: foundation,
        }))
        .unwrap();
    assert!(crate::schema_version_for(editor.project()) < crate::SOLO_LOCK_SCHEMA_VERSION);
}

#[test]
fn schema146_processing_bypass_roundtrip_migration_and_downgrade_refusal() {
    // Historical schema 145 fixture without processing_bypass fields migrates cleanly.
    let empty = Project::new(48_000).unwrap();
    let mut legacy_doc: Value =
        serde_json::from_slice(&crate::encode_capability_manifest(&empty).unwrap()).unwrap();
    legacy_doc["version"] = serde_json::json!(crate::SOLO_LOCK_SCHEMA_VERSION);
    let migrated = crate::decode(&serde_json::to_vec(&legacy_doc).unwrap()).unwrap();
    assert!(!migrated.has_processing_bypass());
    assert!(crate::schema_version_for(&migrated) < crate::PROCESSING_BYPASS_SCHEMA_VERSION);

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(lead) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "lead".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let Created::Track(pad) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "pad".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    assert!(crate::schema_version_for(editor.project()) < crate::PROCESSING_BYPASS_SCHEMA_VERSION);

    // Enabling track processing bypass upgrades saved schema to 146 with `processing_bypass`.
    editor
        .execute(Command::from(
            hex_project::TrackCommand::ToggleProcessingBypass { track: lead },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::TrackCommand::ToggleMainProcessingBypass,
        ))
        .unwrap();
    assert_eq!(
        crate::schema_version_for(editor.project()),
        crate::PROCESSING_BYPASS_SCHEMA_VERSION
    );
    let encoded = crate::encode(editor.project()).unwrap();
    let doc: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        doc["version"],
        serde_json::json!(crate::PROCESSING_BYPASS_SCHEMA_VERSION)
    );
    assert!(
        doc["capabilities"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("processing_bypass"))
    );
    let decoded = crate::decode(&encoded).unwrap();
    assert!(decoded.track(lead).unwrap().processing_bypassed());
    assert!(!decoded.track(pad).unwrap().processing_bypassed());
    assert!(decoded.main_processing_bypassed());

    // Schema 145 must refuse processing_bypass fields cleanly even if capability header is stripped.
    let mut downgraded = doc.clone();
    downgraded["version"] = serde_json::json!(crate::SOLO_LOCK_SCHEMA_VERSION);
    downgraded["capabilities"] = serde_json::json!([]);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());

    // Disabling both track and Main bypass drops saved schema back below 146.
    editor
        .execute(Command::from(
            hex_project::TrackCommand::ToggleProcessingBypass { track: lead },
        ))
        .unwrap();
    assert_eq!(
        crate::schema_version_for(editor.project()),
        crate::PROCESSING_BYPASS_SCHEMA_VERSION
    );
    editor
        .execute(Command::from(
            hex_project::TrackCommand::ToggleMainProcessingBypass,
        ))
        .unwrap();
    assert!(crate::schema_version_for(editor.project()) < crate::PROCESSING_BYPASS_SCHEMA_VERSION);
}

#[test]
fn schema148_fingerprints_roundtrip_and_reject_downgrading_the_wire_field() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let hex_project::Created::Asset(asset) = editor
        .execute(
            hex_project::ClipCommand::AddAsset {
                path: "samples/take.wav".into(),
                sample_rate: 48_000,
                frames: 10,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("asset")
    };
    editor
        .execute(hex_project::TrackCommand::ToggleMainMono.into())
        .unwrap();
    let previous = crate::encode(editor.project()).unwrap();
    let migrated = crate::decode(&previous).unwrap();
    assert!(migrated.main_mono());
    assert_eq!(migrated.asset(asset).unwrap().source_fingerprint(), None);

    let fingerprint = hex_project::AssetFingerprint::new(64, [37; 32]).unwrap();
    let project = migrated
        .with_asset_fingerprints([(asset, fingerprint)])
        .unwrap();
    let bytes = crate::encode(&project).unwrap();
    assert_eq!(
        crate::schema_version_for(&project),
        crate::ASSET_FINGERPRINT_SCHEMA_VERSION
    );
    assert_eq!(crate::decode(&bytes).unwrap(), project);
    let mut malformed: Value = serde_json::from_slice(&bytes).unwrap();
    malformed["project"]["assets"][0]["source_fingerprint"]["byte_len"] = serde_json::json!(0);
    assert!(crate::decode(&serde_json::to_vec(&malformed).unwrap()).is_err());

    let mut downgraded: Value = serde_json::from_slice(&bytes).unwrap();
    downgraded["version"] = serde_json::json!(crate::MAIN_MONO_SCHEMA_VERSION);
    downgraded["capabilities"] = serde_json::json!(["main_mono"]);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());
    downgraded["version"] = serde_json::json!(crate::ASSET_FINGERPRINT_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());
}

#[test]
fn schema147_main_mono_roundtrip_migration_and_downgrade_refusal() {
    // Historical schema 146 fixture without main_mono migrates cleanly as stereo.
    let empty = Project::new(48_000).unwrap();
    let mut legacy_doc: Value =
        serde_json::from_slice(&crate::encode_capability_manifest(&empty).unwrap()).unwrap();
    legacy_doc["version"] = serde_json::json!(crate::PROCESSING_BYPASS_SCHEMA_VERSION);
    let migrated = crate::decode(&serde_json::to_vec(&legacy_doc).unwrap()).unwrap();
    assert!(!migrated.main_mono());
    assert!(crate::schema_version_for(&migrated) < crate::MAIN_MONO_SCHEMA_VERSION);

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    assert!(crate::schema_version_for(editor.project()) < crate::MAIN_MONO_SCHEMA_VERSION);

    // Enabling Main mono upgrades saved schema to 147 with `main_mono`.
    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleMainMono))
        .unwrap();
    assert_eq!(
        crate::schema_version_for(editor.project()),
        crate::MAIN_MONO_SCHEMA_VERSION
    );
    let encoded = crate::encode(editor.project()).unwrap();
    let doc: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        doc["version"],
        serde_json::json!(crate::MAIN_MONO_SCHEMA_VERSION)
    );
    assert!(
        doc["capabilities"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("main_mono"))
    );
    let decoded = crate::decode(&encoded).unwrap();
    assert!(decoded.main_mono());

    // Schema 146 must refuse main_mono cleanly even if capability header is stripped.
    let mut downgraded = doc.clone();
    downgraded["version"] = serde_json::json!(crate::PROCESSING_BYPASS_SCHEMA_VERSION);
    downgraded["capabilities"] = serde_json::json!([]);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());

    // Disabling Main mono drops saved schema back below 147.
    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleMainMono))
        .unwrap();
    assert!(crate::schema_version_for(editor.project()) < crate::MAIN_MONO_SCHEMA_VERSION);
}

#[test]
fn schema159_automation_modes_roundtrip_migration_and_downgrade_refusal() {
    use hex_project::{AutomationCommand, AutomationMode, AutomationModeOwner, TrackCommand};

    // Historical schema 158 fixture without automation_modes migrates cleanly with every owner in Read.
    let empty = Project::new(48_000).unwrap();
    let mut legacy_doc: Value =
        serde_json::from_slice(&crate::encode_capability_manifest(&empty).unwrap()).unwrap();
    legacy_doc["version"] = serde_json::json!(crate::SAMPLER_V4_SCHEMA_VERSION);
    let migrated = crate::decode(&serde_json::to_vec(&legacy_doc).unwrap()).unwrap();
    assert_eq!(migrated.main_automation_mode(), AutomationMode::Read);
    assert!(!migrated.has_non_default_automation_modes());
    assert!(crate::schema_version_for(&migrated) < crate::AUTOMATION_MODES_SCHEMA_VERSION);

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "lead".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let Created::ReturnTrack(ret) = editor
        .execute(Command::from(TrackCommand::AddReturnTrack {
            name: "verb".into(),
        }))
        .unwrap()
    else {
        panic!("return");
    };
    assert!(crate::schema_version_for(editor.project()) < crate::AUTOMATION_MODES_SCHEMA_VERSION);

    // Setting non-Read automation modes upgrades saved schema to 159 with `automation_modes`.
    editor
        .execute(Command::from(AutomationCommand::SetAutomationModes {
            changes: vec![
                (AutomationModeOwner::Track(track), AutomationMode::Latch),
                (AutomationModeOwner::Return(ret), AutomationMode::Touch),
                (AutomationModeOwner::Main, AutomationMode::Write),
            ],
        }))
        .unwrap();
    assert_eq!(
        crate::schema_version_for(editor.project()),
        crate::AUTOMATION_MODES_SCHEMA_VERSION
    );
    let encoded = crate::encode(editor.project()).unwrap();
    let doc: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        doc["version"],
        serde_json::json!(crate::AUTOMATION_MODES_SCHEMA_VERSION)
    );
    assert!(
        doc["capabilities"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("automation_modes"))
    );
    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(
        decoded.automation_mode(AutomationModeOwner::Track(track)),
        Some(AutomationMode::Latch)
    );
    assert_eq!(
        decoded.automation_mode(AutomationModeOwner::Return(ret)),
        Some(AutomationMode::Touch)
    );
    assert_eq!(decoded.main_automation_mode(), AutomationMode::Write);

    // Schema 158 must refuse automation_modes even if capability header is stripped.
    let mut downgraded = doc.clone();
    downgraded["version"] = serde_json::json!(crate::SAMPLER_V4_SCHEMA_VERSION);
    downgraded["capabilities"] = serde_json::json!([]);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());

    // Malformed: explicit `read` entry or unknown mode key must be refused.
    let mut with_read = doc.clone();
    with_read["project"]["automation_modes"][0]["mode"] = serde_json::json!("read");
    assert!(crate::decode(&serde_json::to_vec(&with_read).unwrap()).is_err());

    let mut with_unknown = doc;
    with_unknown["project"]["automation_modes"][0]["mode"] = serde_json::json!("trim");
    assert!(crate::decode(&serde_json::to_vec(&with_unknown).unwrap()).is_err());

    // Returning all owners to Read drops saved schema back below 159.
    editor
        .execute(Command::from(AutomationCommand::SetAutomationModes {
            changes: vec![
                (AutomationModeOwner::Track(track), AutomationMode::Read),
                (AutomationModeOwner::Return(ret), AutomationMode::Read),
                (AutomationModeOwner::Main, AutomationMode::Read),
            ],
        }))
        .unwrap();
    assert!(crate::schema_version_for(editor.project()) < crate::AUTOMATION_MODES_SCHEMA_VERSION);
}

#[test]
fn capability_manifest_version_registry_covers_exact_inclusive_range() {
    assert!(!crate::is_capability_manifest_schema(
        crate::CAPABILITY_MANIFEST_SCHEMA_VERSION - 1
    ));
    for version in crate::CAPABILITY_MANIFEST_SCHEMA_VERSION..=crate::NEWEST_SCHEMA_VERSION {
        assert!(
            crate::is_capability_manifest_schema(version),
            "version {version} must belong to the capability-manifest range"
        );
    }
    assert!(!crate::is_capability_manifest_schema(
        crate::NEWEST_SCHEMA_VERSION + 1
    ));
}

#[test]
fn capability_manifest_dtos_reject_oversized_sequences_during_deserialization() {
    let empty = Project::new(48_000).unwrap();
    let base: Value =
        serde_json::from_slice(&crate::encode_capability_manifest(&empty).unwrap()).unwrap();

    let check_bounded = |field: &str, item: Value, limit: usize| {
        let mut doc = base.clone();
        doc["version"] = serde_json::json!(crate::NEWEST_SCHEMA_VERSION);
        let mut array = Vec::with_capacity(limit + 2);
        for _ in 0..=limit {
            array.push(item.clone());
        }
        // A malformed item after `limit + 1` proves SeqAccess stopped at `limit + 1`
        // rather than greedily deserializing the entire array into an unbounded Vec.
        array.push(serde_json::json!("malformed_sentinel_past_limit"));
        doc["project"][field] = Value::Array(array);
        let bytes = serde_json::to_vec(&doc).unwrap();
        let err = crate::decode(&bytes).unwrap_err();
        let msg = format!("{err:?}");
        assert!(
            msg.contains("project inventory limit exceeded"),
            "field `{field}` must fail at bounded SeqAccess limit, got: {msg}"
        );
    };

    check_bounded(
        "mark_types",
        serde_json::json!({ "id": 1, "name": "m", "color": "cyan" }),
        hex_project::MAX_MARK_TYPES,
    );
    check_bounded(
        "track_focal_ranges",
        serde_json::json!({ "track": 1, "ranges": [] }),
        hex_project::MAX_TRACKS,
    );
    check_bounded(
        "group_track_limits",
        serde_json::json!({ "track": 1, "limit": 8 }),
        hex_project::MAX_TRACKS,
    );
    check_bounded(
        "solo_locked_tracks",
        serde_json::json!(1),
        hex_project::MAX_TRACKS,
    );
    check_bounded(
        "processing_bypassed_tracks",
        serde_json::json!(1),
        hex_project::MAX_TRACKS,
    );
    check_bounded(
        "automation_modes",
        serde_json::json!({ "owner": { "kind": "track", "id": 1 }, "mode": "latch" }),
        hex_project::MAX_AUTOMATION_MODE_ENTRIES,
    );
    check_bounded(
        "scene_follow_actions",
        serde_json::json!({ "scene": 1, "after_bars": 4 }),
        hex_project::MAX_SCENES,
    );
    check_bounded(
        "clip_follow_actions",
        serde_json::json!({ "clip": 1, "passes": 4 }),
        hex_project::MAX_SESSION_CELLS,
    );
    check_bounded(
        "console_pads",
        serde_json::json!({
            "port": 1, "port_name": "", "channel": 0,
            "control": { "note": 1 }, "action": "stop_all"
        }),
        hex_project::MAX_CONSOLE_PADS,
    );
    check_bounded(
        "scene_recalls",
        serde_json::json!({ "scene": 1, "values": [] }),
        hex_project::MAX_SCENES,
    );
    check_bounded(
        "scene_lead_ins",
        serde_json::json!({ "scene": 1, "clip": 2 }),
        hex_project::MAX_SCENES,
    );
    let mut midi_proc_editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(midi_track) = midi_proc_editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "midi".into(),
        }))
        .unwrap()
    else {
        panic!("midi track");
    };
    midi_proc_editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMidiProcessor {
                track: midi_track,
                state: NativeDeviceState::new(
                    DeviceTypeId::from_static("hex.midi.pitch"),
                    1,
                    vec![],
                )
                .unwrap(),
            },
        ))
        .unwrap();
    let midi_proc_doc: Value = serde_json::from_slice(
        &crate::encode_capability_manifest(midi_proc_editor.project()).unwrap(),
    )
    .unwrap();
    let midi_proc_item = midi_proc_doc["project"]["track_midi_processors"][0].clone();
    check_bounded(
        "track_midi_processors",
        midi_proc_item,
        hex_project::MAX_TRACKS * hex_project::MAX_MIDI_PROCESSORS_PER_TRACK,
    );

    // Also verify nested TrackFocalRangesDto.ranges stops at MAX_FOCAL_RANGES_PER_TRACK + 1.
    let mut nested = base;
    nested["version"] = serde_json::json!(crate::NEWEST_SCHEMA_VERSION);
    let mut ranges = Vec::with_capacity(hex_project::MAX_FOCAL_RANGES_PER_TRACK + 2);
    for i in 0..=hex_project::MAX_FOCAL_RANGES_PER_TRACK {
        let s = (i as u64) * 2;
        ranges.push(serde_json::json!({ "start_raw": s, "end_raw": s + 1 }));
    }
    ranges.push(serde_json::json!("malformed_sentinel_past_limit"));
    nested["project"]["track_focal_ranges"] = serde_json::json!([{ "track": 1, "ranges": ranges }]);
    let err = crate::decode(&serde_json::to_vec(&nested).unwrap()).unwrap_err();
    let msg = format!("{err:?}");
    assert!(
        msg.contains("project inventory limit exceeded"),
        "nested TrackFocalRangesDto.ranges must fail at bounded SeqAccess limit, got: {msg}"
    );
}

#[test]
#[ignore = "memory footprint probe for unified schema 126"]
fn bench_memory_unified_schema126() {
    let project = build_rich_multi_feature_project();
    for _ in 0..40 {
        let bytes = crate::encode(&project).unwrap();
        let decoded = crate::decode(&bytes).unwrap();
        std::hint::black_box(decoded);
    }
}

#[test]
fn schema150_return_tap_migrates_roundtrips_and_rejects_downgrade() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "fx".into(),
        }))
        .unwrap();
    let id = editor.project().return_tracks()[0].id();
    let old = crate::encode(editor.project()).unwrap();
    assert!(!crate::decode(&old).unwrap().return_tracks()[0].pre_fader());
    editor
        .execute(Command::from(
            hex_project::TrackCommand::SetReturnPreFader {
                return_track: id,
                pre_fader: true,
            },
        ))
        .unwrap();
    let bytes = crate::encode(editor.project()).unwrap();
    assert_eq!(
        crate::decode(&bytes).unwrap().snapshot(),
        editor.project().snapshot()
    );
    let mut doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["version"], 150);
    doc["version"] = serde_json::json!(149);
    doc["capabilities"] = serde_json::json!([]);
    assert!(crate::decode(&serde_json::to_vec(&doc).unwrap()).is_err());
    assert!(editor.undo());
    assert_eq!(crate::encode(editor.project()).unwrap(), old);
    assert!(editor.redo());
    assert_eq!(crate::encode(editor.project()).unwrap(), bytes);
}

#[test]
fn pad_channel_schema_preserves_routing_and_requires_upgrade_consent() {
    use hex_project::{RoutingCommand, TrackCommand, TrackDeviceSlot, TrackOutputDestination};
    let mut editor = Editor::new(Project::new(48000).unwrap(), 12).unwrap();
    let mut add = |name: &str, ty| {
        let Created::Track(track) = editor
            .execute(
                TrackCommand::InsertTrackWithDevice {
                    name: name.into(),
                    before_track: None,
                    slot: TrackDeviceSlot::Instrument,
                    state: NativeDeviceState::new(ty, 1, vec![1]).unwrap(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("track")
        };
        track
    };
    let rack = add("kit", hex_lattice_contract::DRUM_RACK_TYPE_ID);
    let pad = add("hat", DeviceTypeId::from_static("hex.test.sine"));
    editor
        .execute(
            RoutingCommand::SetMidiSource {
                destination: pad,
                source: Some(rack),
            }
            .into(),
        )
        .unwrap();
    editor
        .execute(
            RoutingCommand::SetTrackOutput {
                track: pad,
                destination: TrackOutputDestination::Track(rack),
            }
            .into(),
        )
        .unwrap();
    let dir = crate::test_temp::TempDir::new("pad-channel");
    let path = dir.join("old.hex");
    crate::save_new(&path, editor.project()).unwrap();
    let original = std::fs::read(&path).unwrap();
    let (old, token) = crate::load_with_token(&path).unwrap();
    assert_eq!(&old, editor.project());
    assert!(!token.requires_schema_upgrade_for(&old));
    let mut wire: Value = serde_json::from_slice(&original).unwrap();
    wire["version"] = 192.into();
    let features = wire["capabilities"].as_array_mut().unwrap();
    features.push("drum_pad_channels".into());
    features.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    wire["project"]["tracks"][1]["kind"] =
        serde_json::json!({"drum_pad":{"receive_note":42,"play_note":60}});
    let new =
        crate::decode(&serde_json::to_vec(&wire).unwrap()).expect("read a routed pad channel");
    assert_ne!(new, old);
    assert!(token.requires_schema_upgrade_for(&new));
    let copy = dir.join("kit.hex");
    crate::save_new(&copy, &new).unwrap();
    assert_eq!(crate::load(&copy).unwrap(), new);
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let mut saved: Value = serde_json::from_slice(&std::fs::read(copy).unwrap()).unwrap();
    assert_eq!(saved["version"], 192);
    assert_eq!(
        saved["project"]["tracks"][1]["kind"],
        wire["project"]["tracks"][1]["kind"]
    );
    saved["version"] = 191.into();
    saved["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v != "drum_pad_channels");
    assert!(crate::decode(&serde_json::to_vec(&saved).unwrap()).is_err());
}

#[test]
fn schema151_large_drum_rack_is_gated_and_roundtrips() {
    // Storage treats provider payloads as opaque. The lattice codec tests
    // cover the corresponding real nested states and asset bindings.
    use hex_lattice_contract::{
        DRUM_RACK_TYPE_ID, MAX_DRUM_RACK_STATE_BYTES, MAX_NATIVE_DEVICE_STATE_BYTES,
    };
    assert!(
        NativeDeviceState::new(DRUM_RACK_TYPE_ID, 2, vec![0; MAX_DRUM_RACK_STATE_BYTES + 1])
            .is_err()
    );
    for (version, bytes) in [
        (2, MAX_NATIVE_DEVICE_STATE_BYTES),
        (2, MAX_NATIVE_DEVICE_STATE_BYTES + 1),
        (3, 256),
        (4, 256),
        (5, 256),
    ] {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "kit".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: NativeDeviceState::new(DRUM_RACK_TYPE_ID, version, vec![123; bytes])
                        .unwrap(),
                },
            ))
            .unwrap();
        let data = crate::encode(editor.project()).unwrap();
        let reopened = crate::decode(&data).unwrap();
        assert_eq!(reopened.snapshot(), editor.project().snapshot());
        assert_eq!(crate::encode(&reopened).unwrap(), data);
        let mut doc: Value = serde_json::from_slice(&data).unwrap();
        if bytes == MAX_NATIVE_DEVICE_STATE_BYTES {
            assert_ne!(doc["version"], 151);
        } else {
            let expected = if version == 5 { 157 } else { version + 149 };
            assert_eq!(doc["version"], expected);
            doc["version"] = serde_json::json!(expected - 1);
            doc["capabilities"] = serde_json::json!([]);
            assert!(crate::decode(&serde_json::to_vec(&doc).unwrap()).is_err());
        }
    }
}

#[test]
fn schema166_review_markers_migrate_round_trip_and_reject_invalid_frames() {
    let original = build_rich_multi_feature_project();
    let mut prior: Value = serde_json::from_slice(&crate::encode(&original).unwrap()).unwrap();
    prior["version"] = 165.into();
    let decode = |doc: &Value| crate::decode(&serde_json::to_vec(doc).unwrap());
    let migrated = decode(&prior).unwrap();
    assert_eq!(migrated, original);
    assert!(migrated.review_markers().is_empty());
    let mut editor = Editor::new(migrated, 8).unwrap();
    editor
        .execute(hex_project::SectionCommand::SetReviewMarkers(vec![0, 24000, 96000]).into())
        .unwrap();
    let bytes = crate::encode(editor.project()).unwrap();
    let mut doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["version"], 166);
    assert_eq!(
        decode(&doc).unwrap().snapshot(),
        editor.project().snapshot()
    );
    for markers in [
        vec![],
        vec![1, 1],
        vec![2, 1],
        vec![u64::MAX],
        vec![0; hex_project::MAX_ARRANGEMENT_LOCATORS + 1],
    ] {
        let mut bad = doc.clone();
        bad["project"]["review_markers"] = serde_json::json!(markers);
        assert!(decode(&bad).is_err());
    }
    doc["version"] = 165.into();
    assert!(decode(&doc).is_err());
}

#[test]
fn schema154_preserves_locator_names_and_gates_review_content() {
    let original = build_rich_multi_feature_project();
    let mut prior: Value = serde_json::from_slice(&crate::encode(&original).unwrap()).unwrap();
    prior["version"] = 153.into();
    let decode_doc = |v: &Value| crate::decode(&serde_json::to_vec(v).unwrap());
    assert!(
        prior["project"]["arrangement_locators"][0]
            .get("review")
            .is_none()
    );
    let migrated = decode_doc(&prior).unwrap();
    assert_eq!(migrated, original);
    let mut editor = Editor::new(migrated, 8).unwrap();
    let loc = &editor.project().arrangement_locators()[0];
    let edit = hex_project::SectionCommand::SetLocatorReview {
        frame: loc.frame(),
        expected: Some(loc.id()),
        review: Some(hex_project::LocatorReview {
            text: "check “s” sound".into(),
            resolved: true,
        }),
    };
    editor.execute(edit.into()).unwrap();
    let p = editor.project();
    assert_eq!(p.arrangement_locators()[0].name(), Some("Chorus"));
    assert_eq!(crate::schema_version_for(p), 154);
    let bytes = crate::encode(p).unwrap();
    assert_eq!(crate::decode(&bytes).unwrap(), *p);
    let mut json: Value = serde_json::from_slice(&bytes).unwrap();
    json["version"] = 153.into();
    assert!(decode_doc(&json).is_err());
    json["version"] = 154.into();
    for malformed in [
        serde_json::json!({"text":"x"}),
        serde_json::json!({"text":" ","resolved":false}),
        serde_json::json!({"text":"a".repeat(513),"resolved":true}),
        Value::Null,
    ] {
        json["project"]["arrangement_locators"][0]["review"] = malformed;
        assert!(decode_doc(&json).is_err());
    }
}

#[test]
fn schema155_round_trips_independent_track_sounds_and_refuses_downgrade() {
    use hex_project::{DeviceCommand as D, DeviceVariant as V};
    let mut editor = Editor::new(build_rich_multi_feature_project(), 8).unwrap();
    let loc = &editor.project().arrangement_locators()[0];
    editor
        .execute(
            hex_project::SectionCommand::SetLocatorReview {
                frame: loc.frame(),
                expected: Some(loc.id()),
                review: Some(hex_project::LocatorReview {
                    text: "intro".into(),
                    resolved: false,
                }),
            }
            .into(),
        )
        .unwrap();
    let Created::Track(track) = editor
        .execute(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "lead".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!()
    };
    let prior = crate::encode(editor.project()).unwrap();
    assert_eq!(crate::schema_version_for(editor.project()), 154);
    let migrated = crate::decode(&prior).unwrap();
    assert_eq!(&migrated, editor.project());
    assert!(migrated.track_sounds().is_empty());
    let device = migrated.track(track).unwrap().instrument().unwrap().id();
    for slot in [V::A, V::B] {
        editor
            .execute(
                D::CaptureTrackSound {
                    track,
                    slot,
                    overwrite: false,
                }
                .into(),
            )
            .unwrap();
        editor
            .execute(D::ToggleDeviceBypass { device }.into())
            .unwrap();
    }
    let bytes = crate::encode(editor.project()).unwrap();
    assert_eq!(crate::schema_version_for(editor.project()), 155);
    assert_eq!(&crate::decode(&bytes).unwrap(), editor.project());
    let mut json: Value = serde_json::from_slice(&bytes).unwrap();
    let bad = |v: &Value| assert!(crate::decode(&serde_json::to_vec(v).unwrap()).is_err());
    json["version"] = 154.into();
    bad(&json);
    json["version"] = 155.into();
    json["project"]["track_sounds"][1]["slot_b"] = false.into();
    bad(&json);
    json["project"]["track_sounds"][1]["slot_b"] = true.into();
    json["project"]["track_sounds"][0]["unit"]["schema"] = 99.into();
    bad(&json);
}

#[test]
fn schema156_preserves_section_alternatives_and_migrates_unrelated_console_scenes() {
    use hex_project::{ClipCommand as C, DeviceCommand as D, SectionCommand as S};
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "lead".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!()
    };
    editor
        .execute(
            D::CaptureTrackSound {
                track,
                slot: hex_project::DeviceVariant::A,
                overwrite: false,
            }
            .into(),
        )
        .unwrap();
    editor
        .execute(
            C::AddScene {
                name: "original".into(),
            }
            .into(),
        )
        .unwrap();
    let Created::ArrangementSection(section) = editor
        .execute(
            S::AddArrangementSection {
                name: "drop".into(),
                start: BeatTime::ZERO,
                end: BeatTime::ONE,
                color: hex_project::ElementColor::Amber,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!()
    };
    editor
        .execute(
            hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::ONE,
            }
            .into(),
        )
        .unwrap();
    let before = editor.project().clone();
    assert_eq!(crate::schema_version_for(&before), 155);
    assert_eq!(
        crate::decode(&crate::encode(&before).unwrap()).unwrap(),
        before
    );
    assert!(before.scenes()[0].alternative_origin().is_none());
    let Created::Scene(scene) = editor
        .execute(C::CaptureSectionAlternative(section).into())
        .unwrap()
    else {
        panic!()
    };
    let p = editor.project();
    let bytes = crate::encode(p).unwrap();
    assert_eq!(crate::schema_version_for(p), 156);
    assert_eq!(crate::decode(&bytes).unwrap(), *p);
    assert_eq!(p.scenes()[1].alternative_origin(), Some(section));
    let hex_project::SessionCellContent::Midi(copy) = p.session_cell(track, scene).unwrap() else {
        panic!()
    };
    assert_ne!(copy.id(), p.track(track).unwrap().midi_clips()[0].id());
    let mut doc: Value = serde_json::from_slice(&bytes).unwrap();
    doc["version"] = 155.into();
    assert!(crate::decode(&serde_json::to_vec(&doc).unwrap()).is_err());
    doc["version"] = 156.into();
    for invalid in [Value::Null, 0.into(), scene.value().into()] {
        doc["project"]["session"]["scenes"][1]["alternative_origin"] = invalid;
        assert!(crate::decode(&serde_json::to_vec(&doc).unwrap()).is_err());
    }
    editor
        .execute(S::RemoveArrangementSection(section).into())
        .unwrap();
    assert!(editor.project().session_cell(track, scene).is_some());
    assert_eq!(
        crate::decode(&crate::encode(editor.project()).unwrap()).unwrap(),
        *editor.project()
    );
    assert!(editor.undo());
    assert!(editor.undo());
    assert!(editor.project().session_cell(track, scene).is_none());
}

#[test]
fn schema158_preserves_sampler_v4_and_keeps_v2_v3_on_older_schemas() {
    const SAMPLER: DeviceTypeId = DeviceTypeId::from_static("hex.instrument.sampler");
    let make_project_with_sampler_version = |version: u32| {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let state = NativeDeviceState::new(SAMPLER, version, vec![1, 2, 3, 4]).unwrap();
        editor
            .execute(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "sampler".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state,
                }
                .into(),
            )
            .unwrap();
        editor.project().clone()
    };

    // v2 sampler stays on CURRENT_SCHEMA_VERSION (63).
    let p_v2 = make_project_with_sampler_version(2);
    assert_eq!(
        crate::schema_version_for(&p_v2),
        crate::CURRENT_SCHEMA_VERSION
    );
    assert_eq!(crate::decode(&crate::encode(&p_v2).unwrap()).unwrap(), p_v2);

    // v3 sampler stays on DEVICE_STATE_SCHEMA_VERSION (67), never bumped to 158.
    let p_v3 = make_project_with_sampler_version(3);
    assert_eq!(
        crate::schema_version_for(&p_v3),
        crate::DEVICE_STATE_SCHEMA_VERSION
    );
    assert_eq!(crate::decode(&crate::encode(&p_v3).unwrap()).unwrap(), p_v3);

    // v4 sampler writes schema 158 with `sampler_v4` capability and round-trips losslessly.
    let p_v4 = make_project_with_sampler_version(4);
    assert_eq!(
        crate::schema_version_for(&p_v4),
        crate::SAMPLER_V4_SCHEMA_VERSION
    );
    let encoded = crate::encode(&p_v4).unwrap();
    let json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::SAMPLER_V4_SCHEMA_VERSION);
    assert!(
        json["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "sampler_v4")
    );
    assert_eq!(crate::decode(&encoded).unwrap(), p_v4);

    let p_v5 = make_project_with_sampler_version(5);
    assert_eq!(crate::schema_version_for(&p_v5), 171);
    let bytes = crate::encode(&p_v5).unwrap();
    assert_eq!(crate::decode(&bytes).unwrap(), p_v5);
    let mut older: Value = serde_json::from_slice(&bytes).unwrap();
    older["version"] = serde_json::json!(170);
    assert!(crate::decode(&serde_json::to_vec(&older).unwrap()).is_err());
    let p_v6 = make_project_with_sampler_version(6);
    assert_eq!(crate::schema_version_for(&p_v6), 172);
    let bytes = crate::encode(&p_v6).unwrap();
    assert_eq!(crate::decode(&bytes).unwrap(), p_v6);
    let mut older: Value = serde_json::from_slice(&bytes).unwrap();
    older["version"] = serde_json::json!(171);
    assert!(crate::decode(&serde_json::to_vec(&older).unwrap()).is_err());
    // Downgrading schema 158 to 157 while carrying a v4 sampler state is refused.
    let mut downgraded = json;
    downgraded["version"] = serde_json::json!(crate::DRUM_PAD_EFFECTS_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());
}

#[test]
fn schema160_reference_track_round_trips_migrates_159_and_refuses_downgrade() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    // Baseline schema 159 fixture (automation mode only, no reference track)
    // stays at schema 159 and decodes with `reference_track == None`.
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SetAutomationMode {
                owner: hex_project::AutomationModeOwner::Main,
                mode: hex_project::AutomationMode::Latch,
            },
        ))
        .unwrap();
    assert_eq!(
        crate::schema_version_for(editor.project()),
        crate::AUTOMATION_MODES_SCHEMA_VERSION
    );
    let schema159_bytes = crate::encode(editor.project()).unwrap();
    let migrated = crate::decode(&schema159_bytes).unwrap();
    assert_eq!(&migrated, editor.project());
    assert!(migrated.reference_track().is_none());

    // Loading a reference track with 4 cue/loop slots, gain trim, and active
    // slot promotes to schema 160 (`reference_track` capability).
    editor
        .execute(Command::from(
            hex_project::TrackCommand::SetReferenceTrackWithAsset(Box::new(
                hex_project::ReferenceTrackAssetImport {
                    path: "references/master_ref.wav".into(),
                    name: "master ref".into(),
                    source_sample_rate: 48_000,
                    source_frames: 480_000,
                    playback_frames: 480_000,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                    source_fingerprint: None,
                    original_source: None,
                },
            )),
        ))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetReferenceGain {
            gain_millidb: -3_500,
        }))
        .unwrap();
    for index in 0..4_u8 {
        let start_frame = u64::from(index) * 96_000;
        editor
            .execute(Command::from(hex_project::TrackCommand::SetReferenceSlot {
                index,
                slot: Some(hex_project::ReferenceSlot {
                    start_frame,
                    end_frame: Some(start_frame + 48_000),
                    loop_enabled: index % 2 == 0,
                    label: format!("cue {}", index + 1),
                }),
            }))
            .unwrap();
    }
    editor
        .execute(Command::from(
            hex_project::TrackCommand::SetReferenceActiveSlot { slot: Some(1) },
        ))
        .unwrap();

    let project = editor.project();
    assert_eq!(
        crate::schema_version_for(project),
        crate::REFERENCE_TRACK_SCHEMA_VERSION
    );
    let encoded = crate::encode(project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::REFERENCE_TRACK_SCHEMA_VERSION);
    assert!(
        json["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "reference_track")
    );
    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(&decoded, project);
    assert_eq!(decoded.reference_track(), project.reference_track());

    // Downgrading schema 160 to 159 while carrying reference_track must fail.
    json["version"] = serde_json::json!(crate::AUTOMATION_MODES_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());

    // Missing asset reference inside reference_track must fail cleanly.
    json["version"] = serde_json::json!(crate::REFERENCE_TRACK_SCHEMA_VERSION);
    json["project"]["reference_track"]["asset"] = serde_json::json!(999_999);
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn schema_161_extended_device_modulation_roundtrip_and_version_gate() {
    use hex_lattice_contract::{
        DeviceAutomationTarget, DeviceTypeId, NativeDeviceState, ParameterId,
    };
    use hex_project::{
        Command, Created, DeviceCommand, DeviceModulation, DeviceModulationRoute, Editor,
        ElementColor, ModulationAmount, ModulationDestination, ModulationOutputId, ModulationRange,
        ModulationRouteId, ModulationSourceId, Modulator,
    };

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "sub".into(),
        }))
        .unwrap()
    else {
        panic!("expected track");
    };
    let sub_state = NativeDeviceState::new(
        DeviceTypeId::from_static("hex.instrument.subtractive"),
        1,
        vec![0, 0, 0, 0],
    )
    .unwrap();
    let Created::Device(sub_id) = editor
        .execute(Command::from(DeviceCommand::InsertInstrument {
            track,
            state: sub_state,
        }))
        .unwrap()
    else {
        panic!("expected instrument device");
    };

    // Without modulation, schema stays below 161.
    assert!(
        crate::schema_version_for(editor.project())
            < crate::EXTENDED_DEVICE_MODULATION_SCHEMA_VERSION
    );

    let macro_mod = NativeDeviceState::new(
        hex_lattice_contract::modulator::MACRO_VALUE,
        1,
        vec![0, 0, 0, 0],
    )
    .unwrap();
    let next = editor.project().next_identity();
    let mod_id = ModulationSourceId::new(next).unwrap();
    let sub_modulation = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: mod_id,
            color: ElementColor::default(),
            enabled: true,
            state: macro_mod.clone(),
        }],
        vec![DeviceModulationRoute {
            id: ModulationRouteId::new(next + 1).unwrap(),
            source: mod_id,
            output: ModulationOutputId::MAIN,
            destination: ModulationDestination::Device {
                device_type: DeviceTypeId::from_static("hex.instrument.subtractive"),
                target: DeviceAutomationTarget::Parameter(ParameterId::from_static(9)),
                vst3_class: None,
            },
            amount: ModulationAmount::new(0.5).unwrap(),
            range: ModulationRange::default(),
            enabled: true,
        }],
    )
    .unwrap();
    editor
        .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
            device: sub_id,
            modulation: sub_modulation,
        }))
        .unwrap();

    // Also add a modulated MIDI processor on the same track.
    let pitch_state = NativeDeviceState::new(
        DeviceTypeId::from_static("hex.midi.pitch"),
        1,
        vec![0, 0, 0, 0],
    )
    .unwrap();
    let Created::Device(midi_id) = editor
        .execute(Command::from(DeviceCommand::InsertMidiProcessor {
            track,
            state: pitch_state,
        }))
        .unwrap()
    else {
        panic!("expected midi processor");
    };
    let next = editor.project().next_identity();
    let midi_mod_id = ModulationSourceId::new(next).unwrap();
    let midi_modulation = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: midi_mod_id,
            color: ElementColor::default(),
            enabled: true,
            state: macro_mod,
        }],
        vec![DeviceModulationRoute {
            id: ModulationRouteId::new(next + 1).unwrap(),
            source: midi_mod_id,
            output: ModulationOutputId::MAIN,
            destination: ModulationDestination::Device {
                device_type: DeviceTypeId::from_static("hex.midi.pitch"),
                target: DeviceAutomationTarget::Parameter(ParameterId::from_static(1)),
                vst3_class: None,
            },
            amount: ModulationAmount::new(0.25).unwrap(),
            range: ModulationRange::default(),
            enabled: true,
        }],
    )
    .unwrap();
    editor
        .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
            device: midi_id,
            modulation: midi_modulation,
        }))
        .unwrap();

    let project = editor.project();
    assert_eq!(
        crate::schema_version_for(project),
        crate::EXTENDED_DEVICE_MODULATION_SCHEMA_VERSION
    );
    let encoded = crate::encode(project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        json["version"],
        crate::EXTENDED_DEVICE_MODULATION_SCHEMA_VERSION
    );
    assert!(
        json["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "extended_device_modulation")
    );
    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(&decoded, project);

    // Downgrading schema 161 to 160 while declaring extended_device_modulation must refuse.
    json["version"] = serde_json::json!(crate::REFERENCE_TRACK_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());

    // A non-unity source level must never masquerade as an older project.
    let bank = project.device(sub_id).unwrap().modulation();
    let mut sources = bank.sources().to_vec();
    sources[0].scale = hex_project::ModulationScale::new(0.375).unwrap();
    let modulation = DeviceModulation::new(sources, bank.routes().to_vec()).unwrap();
    editor
        .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
            device: sub_id,
            modulation,
        }))
        .unwrap();
    let scaled = crate::encode(editor.project()).unwrap();
    let mut wire: Value = serde_json::from_slice(&scaled).unwrap();
    assert_eq!(wire["version"], crate::MODULATION_SCALE_SCHEMA_VERSION);
    let dir = crate::test_temp::TempDir::new("source-scale-upgrade");
    let path = dir.join("song.hex");
    std::fs::write(&path, &encoded).unwrap();
    let (unchanged, token) = crate::load_with_token(&path).unwrap();
    assert!(!token.requires_schema_upgrade_for(&unchanged));
    assert!(token.requires_save_confirmation(editor.project()).unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), encoded);
    assert_eq!(&crate::decode(&scaled).unwrap(), editor.project());
    wire["version"] = crate::DRUM_PAD_CHANNELS_SCHEMA_VERSION.into();
    assert!(crate::decode(&serde_json::to_vec(&wire).unwrap()).is_err());
    assert!(editor.undo());
    assert_eq!(crate::encode(editor.project()).unwrap(), encoded);
    assert!(editor.redo());
    assert_eq!(crate::encode(editor.project()).unwrap(), scaled);
}

#[test]
fn schema_162_daw_wide_modulation_roundtrip_and_version_gate() {
    use hex_lattice_contract::{
        DeviceAutomationTarget, DeviceTypeId, NativeDeviceState, ParameterId,
    };
    use hex_project::{
        Command, Created, DeviceCommand, DeviceModulation, DeviceModulationRoute, Editor,
        ElementColor, MixerModulationTarget, ModulationAmount, ModulationDestination,
        ModulationOutputId, ModulationRange, ModulationRouteId, ModulationSourceId, Modulator,
        TrackCommand,
    };

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track_a) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "lead".into(),
        }))
        .unwrap()
    else {
        panic!("expected track a");
    };
    let Created::ReturnTrack(ret_a) = editor
        .execute(Command::from(TrackCommand::AddReturnTrack {
            name: "verb".into(),
        }))
        .unwrap()
    else {
        panic!("expected return track");
    };
    let fx_type = DeviceTypeId::from_static("hex.utility");
    let fx_state = NativeDeviceState::new(fx_type, 1, vec![0; 4]).unwrap();
    let Created::Device(dev_a) = editor
        .execute(Command::from(DeviceCommand::InsertDevice {
            track: track_a,
            before: None,
            state: fx_state.clone(),
        }))
        .unwrap()
    else {
        panic!("expected dev_a");
    };
    let Created::Device(dev_b) = editor
        .execute(Command::from(DeviceCommand::InsertDevice {
            track: track_a,
            before: None,
            state: fx_state,
        }))
        .unwrap()
    else {
        panic!("expected dev_b");
    };

    assert!(
        crate::schema_version_for(editor.project()) < crate::DAW_WIDE_MODULATION_SCHEMA_VERSION
    );

    let next = editor.project().next_identity();
    let source_id = ModulationSourceId::new(next).unwrap();
    let macro_state =
        NativeDeviceState::new(hex_lattice_contract::modulator::MACRO_VALUE, 1, vec![0; 4])
            .unwrap();
    let mk = |offset: u64, destination| DeviceModulationRoute {
        id: ModulationRouteId::new(next + offset).unwrap(),
        source: source_id,
        output: ModulationOutputId::MAIN,
        destination,
        amount: ModulationAmount::new(0.5).unwrap(),
        range: ModulationRange::default(),
        enabled: true,
    };
    let modulation = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: source_id,
            color: ElementColor::default(),
            enabled: true,
            state: macro_state,
        }],
        vec![
            mk(
                1,
                ModulationDestination::PeerDevice {
                    device: dev_b,
                    device_type: fx_type,
                    target: DeviceAutomationTarget::Parameter(ParameterId::from_static(1)),
                    vst3_class: None,
                },
            ),
            mk(
                2,
                ModulationDestination::Mixer(MixerModulationTarget::TrackGain(track_a)),
            ),
            mk(
                3,
                ModulationDestination::Mixer(MixerModulationTarget::TrackPan(track_a)),
            ),
            mk(
                4,
                ModulationDestination::Mixer(MixerModulationTarget::TrackSend {
                    track: track_a,
                    return_track: ret_a,
                }),
            ),
            mk(
                5,
                ModulationDestination::Mixer(MixerModulationTarget::ReturnGain(ret_a)),
            ),
            mk(
                6,
                ModulationDestination::Mixer(MixerModulationTarget::ReturnPan(ret_a)),
            ),
            mk(
                7,
                ModulationDestination::Mixer(MixerModulationTarget::MainGain),
            ),
        ],
    )
    .unwrap();
    editor
        .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
            device: dev_a,
            modulation,
        }))
        .unwrap();

    let project = editor.project();
    assert_eq!(
        crate::schema_version_for(project),
        crate::DAW_WIDE_MODULATION_SCHEMA_VERSION
    );
    let encoded = crate::encode(project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::DAW_WIDE_MODULATION_SCHEMA_VERSION);
    assert!(
        json["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "daw_wide_modulation")
    );
    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(&decoded, project);

    let bank = project.device(dev_a).unwrap().modulation();
    let mut routes = bank.routes().to_vec();
    let gain = ModulationAmount::gain_depth(0.125).unwrap();
    routes[2].amount = gain;
    assert!(DeviceModulation::new(bank.sources().to_vec(), routes.clone()).is_err());
    routes[2] = bank.routes()[2];
    routes[0].range.end = gain;
    assert!(DeviceModulation::new(bank.sources().to_vec(), routes.clone()).is_err());
    routes[0].range = ModulationRange::default();
    routes[0].amount = gain;
    routes[1].amount = gain;
    let modulation = DeviceModulation::new(bank.sources().to_vec(), routes).unwrap();
    editor
        .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
            device: dev_a,
            modulation,
        }))
        .unwrap();
    let revised = crate::encode(editor.project()).unwrap();
    assert_eq!(&crate::decode(&revised).unwrap(), editor.project());
    let mut older: Value = serde_json::from_slice(&revised).unwrap();
    assert_eq!(older["version"], crate::GAIN_MODULATION_SCHEMA_VERSION);
    older["version"] = crate::METRONOME_SETTINGS_SCHEMA_VERSION.into();
    assert!(crate::decode(&serde_json::to_vec(&older).unwrap()).is_err());
    assert!(editor.undo());
    assert_eq!(crate::encode(editor.project()).unwrap(), encoded);
    assert!(editor.redo());
    assert_eq!(crate::encode(editor.project()).unwrap(), revised);

    // Downgrading schema 162 to 161 while carrying daw_wide_modulation must refuse cleanly.
    json["version"] = serde_json::json!(crate::EXTENDED_DEVICE_MODULATION_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn schema_163_round_trips_midi_processor_chains_and_refuses_downgrade() {
    let pitch_type = hex_lattice_contract::DeviceTypeId::from_static("hex.midi.pitch");
    let pitch_a =
        hex_lattice_contract::NativeDeviceState::new(pitch_type, 1, vec![7, 0, 127, 0]).unwrap();
    let pitch_b =
        hex_lattice_contract::NativeDeviceState::new(pitch_type, 1, vec![5, 0, 127, 0]).unwrap();

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "chain-track".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let Created::Device(p1) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMidiProcessor {
                track,
                state: pitch_a.clone(),
            },
        ))
        .unwrap()
    else {
        panic!("p1");
    };
    // Single MIDI processor stays on Schema 132 without midi_processor_chain capability.
    assert_eq!(
        crate::schema_version_for(editor.project()),
        crate::MIDI_PROCESSOR_SCHEMA_VERSION
    );

    let Created::Device(p2) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMidiProcessor {
                track,
                state: pitch_b.clone(),
            },
        ))
        .unwrap()
    else {
        panic!("p2");
    };
    let project = editor.project();
    assert_eq!(
        crate::schema_version_for(project),
        crate::MIDI_PROCESSOR_CHAIN_SCHEMA_VERSION
    );
    let encoded = crate::encode(project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::MIDI_PROCESSOR_CHAIN_SCHEMA_VERSION);
    let caps = json["capabilities"].as_array().unwrap();
    assert!(caps.iter().any(|c| c == "midi_processor"));
    assert!(caps.iter().any(|c| c == "midi_processor_chain"));

    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(&decoded, project);
    let chain = decoded.track(track).unwrap().midi_processors();
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[0].id(), p1);
    assert_eq!(chain[0].state(), &pitch_a);
    assert_eq!(chain[1].id(), p2);
    assert_eq!(chain[1].state(), &pitch_b);

    // Downgrading schema 163 to 162 while carrying a multi-stage chain must refuse cleanly.
    json["version"] = serde_json::json!(crate::DAW_WIDE_MODULATION_SCHEMA_VERSION);
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());

    // Even stripping the capability on schema 162 must still refuse via Dto gate.
    json["capabilities"] = serde_json::json!(["midi_processor"]);
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn grouped_silent_repeat_fragments_round_trip() {
    let project = build_rich_multi_feature_project();
    let track = project
        .tracks()
        .iter()
        .find(|row| {
            row.clips().iter().any(|clip| {
                clip.start() == 600_000
                    && clip
                        .audio_edit()
                        .is_some_and(|edit| edit.repeat_period.is_some())
            })
        })
        .unwrap()
        .id();
    let mut editor = Editor::new(project, 8).unwrap();
    let range = hex_project::TimeRange::new(vec![track], 625_000, 661_000).unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::GroupTimeRange(
            range,
        )))
        .unwrap();
    let encoded = crate::encode(editor.project()).unwrap();
    assert_eq!(
        crate::decode(&encoded).unwrap().snapshot(),
        editor.project().snapshot()
    );
    let clip = editor
        .project()
        .tracks()
        .iter()
        .flat_map(|t| t.clips())
        .find(|c| c.has_retained_audio_roots())
        .unwrap()
        .id();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetAudioClipSourceGain {
                clip,
                points: vec![hex_project::SourceGainPoint {
                    frame: 0,
                    gain_q16: 32768,
                }],
            },
        ))
        .unwrap();
    let encoded = crate::encode(editor.project()).unwrap();
    assert_eq!(
        crate::decode(&encoded).unwrap().snapshot(),
        editor.project().snapshot()
    );
    let mut doc: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(doc["version"], 169);
    doc["version"] = 168.into();
    assert!(crate::decode(&serde_json::to_vec(&doc).unwrap()).is_err());
}

#[test]
fn schema_164_pattern_lengths_migrate_save_reopen_and_reject_malformed_rows() {
    use hex_project::{ClipCommand, MidiCommand};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(MidiCommand::AddMidiTrack { name: "kit".into() }.into())
        .unwrap()
    else {
        panic!("track")
    };
    let length = BeatTime::from_quarters(4).unwrap();
    let Created::Clip(arrange) = editor
        .execute(
            MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("arrangement")
    };
    let Created::Scene(scene) = editor
        .execute(
            ClipCommand::AddScene {
                name: "verse".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("scene")
    };
    let Created::SessionClip(session) = editor
        .execute(
            ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "beat".into(),
                source_length: length,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("session")
    };
    editor
        .execute(
            MidiCommand::AddMidiNote {
                clip: arrange,
                start: BeatTime::ZERO,
                duration: BeatTime::from_raw(BeatTime::ONE.raw() / 4),
                pitch: 36,
                channel: 0,
                velocity: 91,
            }
            .into(),
        )
        .unwrap();
    // Exercise the preceding wire format with a real multi-stage chain.
    for offset in [7, 5] {
        let state = NativeDeviceState::new(
            DeviceTypeId::from_static("hex.midi.pitch"),
            1,
            vec![offset, 0, 127, 0],
        )
        .unwrap();
        editor
            .execute(hex_project::DeviceCommand::InsertMidiProcessor { track, state }.into())
            .unwrap();
    }
    let dir = crate::test_temp::TempDir::new("hex-pattern-lengths");
    let old = dir.join("old.hex");
    assert_eq!(crate::schema_version_for(editor.project()), 163);
    crate::save_new(&old, editor.project()).unwrap();
    let original = std::fs::read(&old).unwrap();
    let (legacy, token) = crate::load_with_token(&old).unwrap();
    assert_eq!(&legacy, editor.project());
    assert!(
        legacy
            .midi_source(arrange)
            .unwrap()
            .pattern_lengths()
            .is_empty()
    );
    let mut editor = Editor::new(legacy, 16).unwrap();
    for (clip, pitch, trigs) in [(session, 36, 7), (arrange, 42, 8), (arrange, 36, 2)] {
        editor
            .execute(
                MidiCommand::SetMidiPatternLength {
                    clip,
                    pitch,
                    trigs,
                    remove: vec![],
                    insert: vec![],
                }
                .into(),
            )
            .unwrap();
        assert_eq!(crate::schema_version_for(editor.project()), 164);
    }
    assert!(token.requires_save_confirmation(editor.project()).unwrap());
    let new = dir.join("pattern.hex");
    crate::save_new(&new, editor.project()).unwrap();
    let (reopened, token) = crate::load_with_token(&new).unwrap();
    assert_eq!(&reopened, editor.project());
    assert!(!token.requires_save_confirmation(&reopened).unwrap());
    assert_eq!(
        reopened.midi_source(session).unwrap().pattern_lengths(),
        &[(36, 7)]
    );
    assert_eq!(
        reopened.midi_source(arrange).unwrap().pattern_lengths(),
        &[(36, 2), (42, 8)]
    );
    assert_eq!(std::fs::read(&old).unwrap(), original);
    verify_pattern_mode_migration(&reopened, arrange, session, &new);
    let bytes = crate::encode(&reopened).unwrap();
    let mut json: Value = serde_json::from_slice(&bytes).unwrap();
    json["version"] = 163.into();
    json["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v != "midi_pattern_lengths");
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
    let wire = String::from_utf8(bytes).unwrap();
    for bad in [
        "[]",
        "[[36,0]]",
        "[[128,4]]",
        "[[36,4097]]",
        "[[36,4],[36,8]]",
        "[[42,8],[36,2]]",
    ] {
        let malformed = wire.replace("[[36,2],[42,8]]", bad);
        assert_ne!(malformed, wire);
        assert!(crate::decode(malformed.as_bytes()).is_err(), "{bad}");
    }
}

fn verify_pattern_mode_migration(
    legacy: &Project,
    arrange: hex_project::ClipId,
    session: hex_project::ClipId,
    path: &std::path::Path,
) {
    use hex_project::MidiCommand;
    let original = std::fs::read(path).unwrap();
    let (project, token) = crate::load_with_token(path).unwrap();
    assert_eq!(&project, legacy);
    for clip in [arrange, session] {
        assert!(!project.midi_source(clip).unwrap().pattern_mode());
    }
    let mut editor = Editor::new(project, 8).unwrap();
    for (chosen, other) in [(arrange, session), (session, arrange)] {
        let mode = |enabled| {
            Command::from(MidiCommand::SetMidiPatternMode {
                clip: chosen,
                enabled,
            })
        };
        editor.execute(mode(true)).unwrap();
        assert_eq!(crate::schema_version_for(editor.project()), 165);
        assert!(token.requires_save_confirmation(editor.project()).unwrap());
        let target = path.with_file_name(format!("mode-{}.hex", chosen.value()));
        crate::save_new(&target, editor.project()).unwrap();
        let (saved, saved_token) = crate::load_with_token(&target).unwrap();
        assert_eq!(&saved, editor.project());
        assert!(!saved_token.requires_save_confirmation(&saved).unwrap());
        assert!(saved.midi_source(chosen).unwrap().pattern_mode());
        assert!(!saved.midi_source(other).unwrap().pattern_mode());
        let bytes = crate::encode(&saved).unwrap();
        let mut json: Value = serde_json::from_slice(&bytes).unwrap();
        json["version"] = 164.into();
        json["capabilities"]
            .as_array_mut()
            .unwrap()
            .retain(|v| v != "midi_pattern_mode");
        assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
        let wire = String::from_utf8(bytes).unwrap();
        for bad in ["false", "null", "1"] {
            let malformed = wire.replace(
                r#""pattern_mode":true"#,
                &format!(r#""pattern_mode":{bad}"#),
            );
            assert_ne!(malformed, wire);
            assert!(crate::decode(malformed.as_bytes()).is_err());
        }
        editor.execute(mode(false)).unwrap();
        assert_eq!(editor.project(), legacy);
        assert!(editor.undo());
        assert_eq!(editor.project(), &saved);
        assert!(editor.redo());
        assert_eq!(editor.project(), legacy);
    }
    assert_eq!(std::fs::read(path).unwrap(), original);
}

#[test]
fn schema167_clip_colors_round_trip_and_require_the_new_reader() {
    use hex_project::{ClipCommand, ClipFlavor};
    let mut editor = Editor::new(build_rich_multi_feature_project(), 8).unwrap();
    let clip = editor.project().tracks()[0].clips()[0].id();
    let set = |flavor| Command::from(ClipCommand::SetClipFlavor { clip, flavor });
    editor.execute(set(ClipFlavor::Accent)).unwrap();
    editor
        .execute(hex_project::SectionCommand::SetReviewMarkers(vec![0]).into())
        .unwrap();
    let old = crate::encode(editor.project()).unwrap();
    let prior: Value = serde_json::from_slice(&old).unwrap();
    assert_eq!(prior["version"], 166);
    let mut editor = Editor::new(crate::decode(&old).unwrap(), 8).unwrap();
    assert_eq!(editor.project().clip_flavor(clip), Some(ClipFlavor::Accent));
    editor.execute(set(ClipFlavor::Rgb([7, 136, 255]))).unwrap();
    let bytes = crate::encode(editor.project()).unwrap();
    let mut doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["version"], 167);
    assert_eq!(
        crate::decode(&bytes).unwrap().snapshot(),
        editor.project().snapshot()
    );
    let mut invalid = doc.clone();
    let color = &mut invalid["project"]["tracks"][0]["audio_clips"][0]["flavor"]["rgb"];
    assert_eq!(*color, serde_json::json!([7, 136, 255]));
    *color = serde_json::json!([256, 0, 0]);
    assert!(crate::decode(&serde_json::to_vec(&invalid).unwrap()).is_err());
    let mut undeclared = doc.clone();
    undeclared["capabilities"] = prior["capabilities"].clone();
    assert!(crate::decode(&serde_json::to_vec(&undeclared).unwrap()).is_err());
    doc["version"] = 166.into();
    doc["capabilities"] = prior["capabilities"].clone();
    assert!(crate::decode(&serde_json::to_vec(&doc).unwrap()).is_err());
    assert!(editor.undo());
    assert_eq!(crate::encode(editor.project()).unwrap(), old);
    assert!(editor.redo());
    assert_eq!(crate::encode(editor.project()).unwrap(), bytes);
}

#[test]
fn schema168_tag_palette_and_single_assignments_survive_history_and_reopen() {
    use hex_project::{ClipCommand, ClipFlavor, ElementColor, TrackCommand, TrackTag};
    let mut editor = Editor::new(build_rich_multi_feature_project(), 8).unwrap();
    let track = editor.project().tracks()[0].id();
    let clip = editor.project().tracks()[0].clips()[0].id();
    editor
        .execute(
            ClipCommand::SetClipFlavor {
                clip,
                flavor: ClipFlavor::Rgb([7, 136, 255]),
            }
            .into(),
        )
        .unwrap();
    let bass = TrackTag::new("bass").unwrap();
    let vox = TrackTag::new("vox").unwrap();
    editor
        .execute(
            TrackCommand::SetTrackTags {
                track,
                tags: vec![bass.clone()],
            }
            .into(),
        )
        .unwrap();
    let old = crate::encode(editor.project()).unwrap();
    let prior: Value = serde_json::from_slice(&old).unwrap();
    assert_eq!(prior["version"], 167);
    let mut editor = Editor::new(crate::decode(&old).unwrap(), 8).unwrap();
    assert_eq!(
        editor.project().track(track).unwrap().tags().first(),
        Some(&bass)
    );
    editor
        .execute(
            TrackCommand::AssignTrackTag {
                track,
                tag: vox.clone(),
                color: ElementColor::Rose,
            }
            .into(),
        )
        .unwrap();
    let bytes = crate::encode(editor.project()).unwrap();
    let mut doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["version"], 168);
    let restored = crate::decode(&bytes).unwrap();
    assert_eq!(restored.snapshot(), editor.project().snapshot());
    assert_eq!(restored.track(track).unwrap().tags().first(), Some(&vox));
    assert_eq!(restored.tag_colors().get(&vox), Some(&ElementColor::Rose));
    let mut bad = doc.clone();
    bad["project"]["tag_colors"][0][1] = "unknown".into();
    assert!(crate::decode(&serde_json::to_vec(&bad).unwrap()).is_err());
    let mut bad = doc.clone();
    bad["project"]["tag_colors"][0][0] = " VOX ".into();
    assert!(crate::decode(&serde_json::to_vec(&bad).unwrap()).is_err());
    doc["version"] = 167.into();
    doc["capabilities"] = prior["capabilities"].clone();
    assert!(crate::decode(&serde_json::to_vec(&doc).unwrap()).is_err());
    assert!(editor.undo());
    assert_eq!(crate::encode(editor.project()).unwrap(), old);
    assert!(editor.redo());
    assert_eq!(crate::encode(editor.project()).unwrap(), bytes);
    editor
        .execute(
            TrackCommand::SetTrackTags {
                track,
                tags: vec![bass.clone()],
            }
            .into(),
        )
        .unwrap();
    let cleared = crate::decode(&crate::encode(editor.project()).unwrap()).unwrap();
    assert_eq!(cleared.track(track).unwrap().tags().first(), Some(&bass));
    assert_eq!(cleared.tag_colors().get(&vox), Some(&ElementColor::Rose));
}

#[test]
fn timed_console_scene_round_trip_keeps_crossings_gaps_and_track_content() {
    use hex_project::{ClipCommand, ElementColor, MidiCommand, SectionCommand};
    let mut e = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Imported { track, .. } = e
        .execute(
            ClipCommand::ImportAudioTrack {
                name: "audio".into(),
                path: "scene.wav".into(),
                sample_rate: 48000,
                frames: 48000,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!()
    };
    let beat = |n| BeatTime::from_quarters(n).unwrap();
    let Created::ArrangementSection(section) = e
        .execute(
            SectionCommand::AddArrangementSection {
                name: "verse".into(),
                color: ElementColor::Amber,
                start: beat(1),
                end: beat(9),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!()
    };
    for n in [3, 6] {
        e.execute(
            MidiCommand::PlaceMidiClip {
                track,
                start: beat(n),
                length: beat(1),
            }
            .into(),
        )
        .unwrap();
    }
    let old = e.project().clone();
    assert_eq!(crate::decode(&crate::encode(&old).unwrap()).unwrap(), old);
    let (candidate, scene) = old.with_captured_scene(section, None).unwrap();
    let bytes = crate::encode(&candidate).unwrap();
    let reopened = crate::decode(&bytes).unwrap();
    assert_eq!(reopened, candidate);
    assert_eq!(crate::schema_version_for(&reopened), 170);
    let timeline = reopened
        .scenes()
        .iter()
        .find(|s| s.id() == scene)
        .unwrap()
        .timeline()
        .unwrap();
    let lane = timeline.lane(track).unwrap();
    assert_eq!(timeline.color(), ElementColor::Amber);
    assert_eq!(lane.audio_clips().len(), 1);
    let audio = &lane.audio_clips()[0];
    assert_eq!(
        (audio.start(), audio.source_offset(), audio.duration()),
        (0, 24000, 24000)
    );
    assert_eq!(
        lane.midi_clips()
            .iter()
            .map(|c| c.start())
            .collect::<Vec<_>>(),
        [beat(2), beat(5)]
    );
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    for (pointer, value) in [
        ("/version", 169.into()),
        ("/project/session/scenes/0/timeline/frames", 0.into()),
        ("/project/session/scenes/0/timeline/lanes/0/track", 0.into()),
    ] {
        let mut bad = doc.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(crate::decode(&serde_json::to_vec(&bad).unwrap()).is_err());
    }
    assert_eq!(
        reopened
            .console_scene_copy_end(scene, BeatTime::ZERO)
            .unwrap(),
        beat(8)
    );
    assert_eq!(e.project(), &old);
}

#[test]
fn scaled_automation_preserves_dense_lanes_and_requires_the_new_reader() {
    let mut editor = Editor::new(Project::new(44_100).unwrap(), 8).unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("device")
    };
    let before = editor.project().clone();
    let points = (0..1_025)
        .map(|i| AutomationPoint {
            beat: BeatTime::from_raw(i),
            value: AutomationValue::new((i % 2) as f32).unwrap(),
            outgoing: AutomationInterpolation::Step,
        })
        .collect();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter: hex_lattice_contract::ParameterId::from_static(1),
                points,
            },
        ))
        .unwrap();
    let expected = editor.project().clone();
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    assert!(editor.redo());
    assert_eq!(editor.project(), &expected);
    let dir = crate::test_temp::TempDir::new("scaled-automation");
    let old = dir.join("old.hex");
    crate::save_new(&old, &before).unwrap();
    let (migrated, token) = crate::load_with_token(&old).unwrap();
    assert_eq!(migrated, before);
    assert!(!token.requires_schema_upgrade_for(&before));
    assert!(token.requires_schema_upgrade_for(&expected));
    let path = dir.join("large.hex");
    crate::save_new(&path, &expected).unwrap();
    assert_eq!(crate::load(&path).unwrap(), expected);
    let bytes = std::fs::read(path).unwrap();
    let mut json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["version"], 177);
    json["version"] = 176.into();
    json["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v != "device_automation_capacity");
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn schema_178_round_trips_latch_and_opens_older_projects_on_touch() {
    use hex_project::AutomationWriteStyle::{Latch, Touch};

    let historical_bytes =
        include_bytes!("../../../tests/fixtures/track-name-origin/schema62.json");
    let migrated = crate::decode(historical_bytes).unwrap();
    assert_eq!(migrated.automation_write_style(), Touch);
    let older_schema = crate::schema_version_for(&migrated);
    assert!(older_schema < crate::AUTOMATION_WRITE_STYLE_SCHEMA_VERSION);

    let dir = crate::test_temp::TempDir::new("automation-write-style");
    let old = dir.join("old.hex");
    crate::save_new(&old, &migrated).unwrap();
    let (_, token) = crate::load_with_token(&old).unwrap();
    assert!(!token.requires_schema_upgrade_for(&migrated));

    let mut editor = Editor::new(migrated, 8).unwrap();
    editor.set_automation_write_style(Latch);
    let latch = editor.project().clone();
    assert!(token.requires_schema_upgrade_for(&latch));
    let path = dir.join("latch.hex");
    crate::save_new(&path, &latch).unwrap();
    assert_eq!(crate::load(&path).unwrap(), latch);

    let json: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(json["version"], 178);
    assert_eq!(json["project"]["automation_write_style"], "latch");

    let mut older = json.clone();
    older["version"] = 177.into();
    older["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v != "automation_write_style");
    assert!(crate::decode(&serde_json::to_vec(&older).unwrap()).is_err());
    let mut malformed = json;
    malformed["project"]["automation_write_style"] = "hold".into();
    assert!(crate::decode(&serde_json::to_vec(&malformed).unwrap()).is_err());
    assert!(crate::encode_schema22(&latch).is_err());

    // Going back to touch keeps the file readable by older builds.
    editor.set_automation_write_style(Touch);
    assert_eq!(crate::schema_version_for(editor.project()), older_schema);
}

#[test]
fn schema179_group_instrument_round_trips_and_refuses_a_downgrade() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "keys".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Track(group) = editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
            name: "layers".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    assert!(crate::schema_version_for(editor.project()) < crate::GROUP_INSTRUMENT_SCHEMA_VERSION);
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: group,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap();
    let project = editor.project().clone();
    let encoded = crate::encode(&project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::GROUP_INSTRUMENT_SCHEMA_VERSION);
    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(decoded, project);
    assert_eq!(decoded.group_instrument_owner(track), Some(group));

    json["version"] = (crate::GROUP_INSTRUMENT_SCHEMA_VERSION - 1).into();
    json["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|capability| capability != "group_instrument");
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn schema180_group_device_automation_round_trips_and_refuses_a_downgrade() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "keys".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Track(group) = editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
            name: "layers".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    let Created::Device(device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: group,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("instrument")
    };
    assert!(
        crate::schema_version_for(editor.project()) < crate::GROUP_DEVICE_AUTOMATION_SCHEMA_VERSION
    );
    let target = hex_lattice_contract::DeviceAutomationTarget::HostOutputGain;
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceGroupDeviceAutomation {
                track,
                device,
                target,
                points: vec![AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(0.75).unwrap(),
                    outgoing: AutomationInterpolation::Linear,
                }],
            },
        ))
        .unwrap();
    let project = editor.project().clone();
    let encoded = crate::encode(&project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        json["version"],
        crate::GROUP_DEVICE_AUTOMATION_SCHEMA_VERSION
    );
    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(decoded, project);
    let lane = decoded.track(track).unwrap();
    assert!(lane.group_device_lane(device, target).is_some());

    json["version"] = (crate::GROUP_DEVICE_AUTOMATION_SCHEMA_VERSION - 1).into();
    json["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|capability| capability != "group_device_automation");
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn schema182_clip_follow_actions_round_trip_and_refuse_a_downgrade() {
    use hex_project::{ClipCommand, ClipFollowAction, ClipFollowTarget};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let add_track = hex_project::MidiCommand::AddMidiTrack {
        name: "keys".into(),
    };
    let Created::Track(track) = editor.execute(Command::from(add_track)).unwrap() else {
        panic!("track")
    };
    let clips = ["intro", "verse"].map(|name| {
        let add_scene = ClipCommand::AddScene { name: name.into() };
        let Created::Scene(scene) = editor.execute(Command::from(add_scene)).unwrap() else {
            panic!("scene")
        };
        let create = ClipCommand::CreateSessionMidiClip {
            track,
            scene,
            name: name.into(),
            source_length: BeatTime::from_quarters(4).unwrap(),
        };
        let Created::SessionClip(clip) = editor.execute(Command::from(create)).unwrap() else {
            panic!("clip")
        };
        clip
    });
    assert!(crate::schema_version_for(editor.project()) < crate::CLIP_FOLLOW_ACTION_SCHEMA_VERSION);
    for (clip, passes, target) in [
        (clips[0], 2, ClipFollowTarget::Next),
        (clips[1], 4, ClipFollowTarget::Clip(clips[0])),
    ] {
        let action = Some(ClipFollowAction::new(passes, target).unwrap());
        let set = ClipCommand::SetClipFollowAction { clip, action };
        editor.execute(Command::from(set)).unwrap();
    }
    let project = editor.project();
    let encoded = crate::encode(project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::CLIP_FOLLOW_ACTION_SCHEMA_VERSION);
    assert_eq!(&crate::decode(&encoded).unwrap(), project);

    json["version"] = (crate::CLIP_FOLLOW_ACTION_SCHEMA_VERSION - 1).into();
    json["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|capability| capability != "clip_follow_action");
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn schema183_random_pools_round_trip_and_refuse_a_downgrade() {
    use hex_project::{ClipCommand, ClipFollowAction, ClipFollowTarget};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let add_track = hex_project::MidiCommand::AddMidiTrack {
        name: "drums".into(),
    };
    let Created::Track(track) = editor.execute(Command::from(add_track)).unwrap() else {
        panic!("track")
    };
    for repeat in [true, false] {
        let add_scene = ClipCommand::AddScene { name: "one".into() };
        let Created::Scene(scene) = editor.execute(Command::from(add_scene)).unwrap() else {
            panic!("scene")
        };
        let create = ClipCommand::CreateSessionMidiClip {
            track,
            scene,
            name: "beat".into(),
            source_length: BeatTime::from_quarters(4).unwrap(),
        };
        let Created::SessionClip(clip) = editor.execute(Command::from(create)).unwrap() else {
            panic!("clip")
        };
        let action = Some(ClipFollowAction::new(2, ClipFollowTarget::Pool { repeat }).unwrap());
        let set = ClipCommand::SetClipFollowAction { clip, action };
        editor.execute(Command::from(set)).unwrap();
    }
    let project = editor.project();
    let encoded = crate::encode(project).unwrap();
    let json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::CLIP_FOLLOW_POOL_SCHEMA_VERSION);
    assert_eq!(&crate::decode(&encoded).unwrap(), project);

    let mut both = json.clone();
    both["project"]["clip_follow_actions"][0]["target"] = 1.into();
    let error = crate::decode(&serde_json::to_vec(&both).unwrap()).unwrap_err();
    assert!(
        error.to_string().contains("both a clip and a pool"),
        "{error}"
    );

    let mut older = json;
    older["version"] = (crate::CLIP_FOLLOW_POOL_SCHEMA_VERSION - 1).into();
    let capabilities = older["capabilities"].as_array_mut().unwrap();
    capabilities.retain(|capability| capability != "clip_follow_pool");
    assert!(crate::decode(&serde_json::to_vec(&older).unwrap()).is_err());
}

#[test]
fn schema184_scene_lead_ins_round_trip_and_refuse_a_downgrade() {
    use hex_project::ClipCommand;
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut run = |command: Command| editor.execute(command).unwrap();
    let add_track = hex_project::TrackCommand::AddTrack { name: "fx".into() };
    let Created::Track(track) = run(Command::from(add_track)) else {
        panic!("track")
    };
    let add_asset = ClipCommand::AddAsset {
        path: "riser.wav".into(),
        sample_rate: 48_000,
        frames: 480,
    };
    let Created::Asset(asset) = run(Command::from(add_asset)) else {
        panic!("asset")
    };
    let [first, second] = ["intro", "drop"].map(|name| {
        let add_scene = ClipCommand::AddScene { name: name.into() };
        let Created::Scene(scene) = run(Command::from(add_scene)) else {
            panic!("scene")
        };
        scene
    });
    let create = ClipCommand::CreateSessionAudioClip {
        track,
        scene: first,
        name: "riser".into(),
        asset,
        source_start: 0,
        source_end: 480,
    };
    let Created::SessionClip(clip) = run(Command::from(create)) else {
        panic!("clip")
    };
    run(Command::from(ClipCommand::SetSessionAudioClipLoop {
        clip,
        loop_range: None,
    }));
    run(Command::from(ClipCommand::SetSceneLeadIn {
        scene: second,
        clip: Some(clip),
    }));
    let project = editor.project();
    let encoded = crate::encode(project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::SCENE_LEAD_IN_SCHEMA_VERSION);
    assert_eq!(&crate::decode(&encoded).unwrap(), project);

    json["version"] = (crate::SCENE_LEAD_IN_SCHEMA_VERSION - 1).into();
    let capabilities = json["capabilities"].as_array_mut().unwrap();
    capabilities.retain(|capability| capability != "scene_lead_in");
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn schema185_console_pads_round_trip_and_refuse_a_downgrade() {
    use hex_project::{ClipCommand, ConsolePad, ConsolePadAction as Action, ConsolePadControl};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let add_scene = ClipCommand::AddScene {
        name: "drop".into(),
    };
    let Created::Scene(scene) = editor.execute(Command::from(add_scene)).unwrap() else {
        panic!("scene")
    };
    let pads = [
        (ConsolePadControl::Note(36), Action::LaunchScene(scene)),
        (ConsolePadControl::Note(37), Action::LaunchSelected),
        (ConsolePadControl::Controller(20), Action::StopAll),
        (ConsolePadControl::Controller(21), Action::CancelQueued),
    ];
    for (control, action) in pads {
        let pad = ConsolePad {
            port: 7,
            port_name: "pads".into(),
            channel: 9,
            control,
            action,
        };
        let set = ClipCommand::SetConsolePad(pad);
        editor.execute(Command::from(set)).unwrap();
    }
    let project = editor.project();
    let encoded = crate::encode(project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::CONSOLE_PADS_SCHEMA_VERSION);
    assert_eq!(&crate::decode(&encoded).unwrap(), project);

    json["version"] = (crate::CONSOLE_PADS_SCHEMA_VERSION - 1).into();
    let capabilities = json["capabilities"].as_array_mut().unwrap();
    capabilities.retain(|capability| capability != "console_pads");
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn schema186_scene_values_round_trip_and_refuse_a_downgrade() {
    use hex_project::{ClipCommand, SceneRecallTarget as Target, SceneRecallValue};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut run = |command: Command| editor.execute(command).unwrap();
    let add_track = hex_project::TrackCommand::AddTrack {
        name: "lead".into(),
    };
    let Created::Track(track) = run(Command::from(add_track)) else {
        panic!("track")
    };
    let add_return = hex_project::TrackCommand::AddReturnTrack {
        name: "room".into(),
    };
    let Created::ReturnTrack(to) = run(Command::from(add_return)) else {
        panic!("return")
    };
    let add_device = hex_project::DeviceCommand::InsertDevice {
        track,
        before: None,
        state: NativeDeviceState::new(DeviceTypeId::new("hex.utility").unwrap(), 1, vec![])
            .unwrap(),
    };
    let Created::Device(device) = run(Command::from(add_device)) else {
        panic!("device")
    };
    let add_scene = ClipCommand::AddScene {
        name: "drop".into(),
    };
    let Created::Scene(scene) = run(Command::from(add_scene)) else {
        panic!("scene")
    };
    let targets = [
        Target::Gain(track),
        Target::Balance(track),
        Target::Mute(track),
        Target::Send(track, to),
        Target::Device(
            device,
            DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(1)),
        ),
        Target::Device(device, DeviceAutomationTarget::HostInputGain),
        Target::Device(device, DeviceAutomationTarget::HostOutputGain),
        Target::Device(device, DeviceAutomationTarget::HostBypass),
    ];
    let values = targets.map(|target| SceneRecallValue { target, value: 0.7 });
    run(Command::from(ClipCommand::SetSceneRecall {
        scene,
        values: values.into(),
        morph_bars: 0,
    }));
    let project = editor.project();
    let encoded = crate::encode(project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::SCENE_RECALL_SCHEMA_VERSION);
    assert_eq!(&crate::decode(&encoded).unwrap(), project);

    json["version"] = (crate::SCENE_RECALL_SCHEMA_VERSION - 1).into();
    let capabilities = json["capabilities"].as_array_mut().unwrap();
    capabilities.retain(|capability| capability != "scene_recall");
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());

    // Schema 187 adds the bars the values take to arrive.
    editor
        .execute(Command::from(ClipCommand::SetSceneRecall {
            scene,
            values: values.into(),
            morph_bars: 4,
        }))
        .unwrap();
    let project = editor.project();
    let encoded = crate::encode(project).unwrap();
    let mut json: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(json["version"], crate::SCENE_MORPH_SCHEMA_VERSION);
    assert_eq!(&crate::decode(&encoded).unwrap(), project);
    json["version"] = (crate::SCENE_MORPH_SCHEMA_VERSION - 1).into();
    let capabilities = json["capabilities"].as_array_mut().unwrap();
    capabilities.retain(|capability| capability != "scene_morph");
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn metronome_settings_round_trip_and_reject_invalid_or_undeclared_data() {
    use hex_project::{MetronomePattern, MetronomeSettings, MetronomeSound};
    let project = Project::new(48_000).unwrap();
    let original = encode(&project).unwrap();
    let mut editor = hex_project::Editor::new(project, 16).unwrap();
    assert!(
        editor
            .set_metronome_settings(MetronomeSettings::new(MetronomeSound::Custom, 60))
            .is_err()
    );
    assert_eq!(encode(editor.project()).unwrap(), original);
    for (sound, volume) in [
        (MetronomeSound::Wood, 0),
        (MetronomeSound::Click, 100),
        (MetronomeSound::KickHat, 400),
        (MetronomeSound::LowHigh, 85),
        (
            MetronomeSound::Pattern(MetronomePattern::new(4, 9, 0x9111, 0x0044)),
            210,
        ),
    ] {
        let settings = MetronomeSettings::new(sound, volume);
        assert!(editor.set_metronome_settings(settings).unwrap());
        let bytes = encode(editor.project()).unwrap();
        let restored = crate::decode(&bytes).unwrap();
        assert_eq!(restored.metronome_settings(), settings);
        assert_eq!(encode(&restored).unwrap(), bytes);
        let wire: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(wire["version"], crate::METRONOME_SETTINGS_SCHEMA_VERSION);
        assert!(
            wire["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|name| name == "metronome_settings")
        );
    }
    let wire: Value = serde_json::from_slice(&encode(editor.project()).unwrap()).unwrap();
    let reject = |wire: &Value| assert!(crate::decode(&serde_json::to_vec(wire).unwrap()).is_err());
    let mut older = wire.clone();
    older["version"] = (crate::METRONOME_SETTINGS_SCHEMA_VERSION - 1).into();
    older["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|name| name != "metronome_settings");
    reject(&older);
    for (path, value) in [
        ("/volume_percent", serde_json::json!(401)),
        ("/sound/pattern/bars", serde_json::json!(0)),
        ("/sound/pattern/steps", serde_json::json!(17)),
        ("/sound", serde_json::json!("custom")),
    ] {
        let mut bad = wire.clone();
        *bad["project"]["metronome_settings"]
            .pointer_mut(path)
            .unwrap() = value;
        reject(&bad);
    }
    assert!(
        editor
            .set_metronome_settings(MetronomeSettings::default())
            .unwrap()
    );
    assert_eq!(encode(editor.project()).unwrap(), original);
}

#[test]
fn metronome_print_round_trips_stereo_timing_and_refuses_bad_data() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let project = Project::new(48_000).unwrap();
    let mut json: Value = serde_json::from_slice(&encode(&project).unwrap()).unwrap();
    let original = json.clone();
    json["version"] = 188.into();
    let capabilities = json["capabilities"].as_array_mut().unwrap();
    capabilities.push("scene_metronome".into());
    capabilities.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    // A one-beat print at 8 kHz, with its own tempo change halfway through.
    let mut bytes = vec![0; 6_000 * 8];
    bytes[..4].copy_from_slice(&0.125_f32.to_le_bytes());
    bytes[4..8].copy_from_slice(&(-0.25_f32).to_le_bytes());
    bytes[2_000 * 8..2_000 * 8 + 4].copy_from_slice(&0.5_f32.to_le_bytes());
    json["project"]["scene_metronome"] = serde_json::json!({
        "name": "backbeat", "selected": true, "sample_rate": 8000,
        "start_raw": 0, "end_raw": BeatTime::ONE.raw(),
        "tempo_points": [
            {"beat_raw": 0, "micro_bpm": 120000000},
            {"beat_raw": BeatTime::ONE.raw() / 2, "micro_bpm": 60000000}
        ],
        "stereo_f32_le": STANDARD.encode(&bytes),
    });
    let decode_json = |value: &Value| crate::decode(&serde_json::to_vec(value).unwrap());
    let restored = decode_json(&json).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&encode(&restored).unwrap()).unwrap(),
        json
    );
    assert_eq!(decode_json(&original).unwrap(), project);
    let mut older = json.clone();
    older["version"] = 187.into();
    older["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v != "scene_metronome");
    assert!(decode_json(&older).is_err());
    let mut missing = json.clone();
    missing["project"]
        .as_object_mut()
        .unwrap()
        .remove("scene_metronome");
    assert!(decode_json(&missing).is_err());
    bytes[..4].copy_from_slice(&f32::NAN.to_le_bytes());
    for (field, invalid) in [
        ("start_raw", BeatTime::ONE.raw().into()),
        ("end_raw", (BeatTime::ONE.raw() * 1_000).into()),
        ("sample_rate", 0.into()),
        ("tempo_points", serde_json::json!([])),
        ("name", "".into()),
        ("stereo_f32_le", "not a recording".into()),
        (
            "stereo_f32_le",
            STANDARD.encode(&bytes[..bytes.len() - 1]).into(),
        ),
        ("stereo_f32_le", STANDARD.encode(&bytes).into()),
        (
            "stereo_f32_le",
            STANDARD.encode(vec![0; bytes.len()]).into(),
        ),
    ] {
        let mut malformed = json.clone();
        malformed["project"]["scene_metronome"][field] = invalid;
        assert!(decode_json(&malformed).is_err(), "{field}");
    }
}

#[test]
fn metronome_print_upgrades_only_its_own_file_and_tracks_no_history_steps() {
    use hex_project::{MetronomePrint, SceneMetronome, TrackCommand};
    use std::sync::Arc;
    let historical = include_bytes!("../../../tests/fixtures/track-name-origin/schema62.json");
    let dir = crate::test_temp::TempDir::new("printed-metronome");
    let old = dir.join("old.hex");
    std::fs::write(&old, historical).unwrap();
    let (original, token) = crate::load_with_token(&old).unwrap();
    assert!(original.scene_metronome().is_none());
    let mut editor = Editor::new(original, 8).unwrap();
    editor
        .execute(
            TrackCommand::AddTrack {
                name: "spare".into(),
            }
            .into(),
        )
        .unwrap();
    assert!(editor.undo());
    let history = editor.history_descriptions();
    let revision = editor.history_revision();
    let map = editor.project().tempo_map().clone();
    let start = BeatTime::ONE;
    let end = BeatTime::from_quarters(2).unwrap();
    let count = MetronomePrint::frame_count(&map, start, end).unwrap();
    let print = Arc::new(MetronomePrint::new(vec![[0.25, -0.5]; count], map, start, end).unwrap());
    let scene = SceneMetronome::new("backbeat", Arc::clone(&print), true).unwrap();
    assert!(editor.set_scene_metronome(scene.clone()));
    assert!(!editor.set_scene_metronome(scene.clone()));
    assert_eq!(editor.history_descriptions(), history);
    assert_eq!(editor.history_revision(), revision);
    assert!(editor.redo());
    assert!(Arc::ptr_eq(
        editor.project().scene_metronome().unwrap().print(),
        &print
    ));
    assert!(editor.undo());
    assert_eq!(editor.project().scene_metronome(), Some(&scene));
    assert_eq!(
        Project::from_snapshot(editor.project().snapshot()).unwrap(),
        *editor.project()
    );
    assert!(token.requires_schema_upgrade_for(editor.project()));
    assert!(crate::encode_schema22(editor.project()).is_err());
    let selected = dir.join("selected.hex");
    crate::save_new(&selected, editor.project()).unwrap();
    let saved = crate::load(&selected).unwrap();
    assert_eq!(&saved, editor.project());
    assert!(editor.set_scene_metronome(scene.with_selected(false)));
    let alternate = dir.join("alternate.hex");
    crate::save_new(&alternate, editor.project()).unwrap();
    assert_eq!(
        crate::load(&alternate).unwrap().scene_metronome(),
        Some(&scene.with_selected(false))
    );
    assert_eq!(
        crate::load(&selected).unwrap().scene_metronome(),
        Some(&scene)
    );
    assert_eq!(std::fs::read(old).unwrap(), historical);
}

#[test]
fn groove_pool_preserves_named_performances_and_rejects_malformed_entries() {
    let source = Project::new(48000).unwrap();
    let mut json: Value = serde_json::from_slice(&encode(&source).unwrap()).unwrap();
    let old = json.clone();
    json["version"] = 189.into();
    let caps = json["capabilities"].as_array_mut().unwrap();
    caps.push("groove_pool".into());
    caps.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    json["project"]["groove_pool"] = serde_json::json!([
        {"name":"push", "cycle": BeatTime::ONE.raw(), "hits":[[0,104],[1200000056_u64,63]],"base":16,"quantize":15,"timing":90,"accent":32,"random":0},
        {"name":"hats", "cycle": BeatTime::ONE.raw()*2, "hits":[[8,110]],"base":8,"quantize":0,"timing":100,"accent":100,"random":12}
    ]);
    let decode_json = |j: &Value| crate::decode(&serde_json::to_vec(j).unwrap());
    let saved = decode_json(&json).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&encode(&saved).unwrap()).unwrap(),
        json
    );
    assert_eq!(decode_json(&old).unwrap(), source);
    let mut downgrade = json.clone();
    downgrade["version"] = 188.into();
    downgrade["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v != "groove_pool");
    assert!(decode_json(&downgrade).is_err());
    let mut missing = json.clone();
    missing["project"]
        .as_object_mut()
        .unwrap()
        .remove("groove_pool");
    assert!(decode_json(&missing).is_err());
    for (field, invalid) in [
        ("hits", serde_json::json!([])),
        ("hits", serde_json::json!([[0, 1], [0, 2]])),
        ("hits", serde_json::json!([[0, 128]])),
        ("hits", serde_json::json!([[0, 0]])),
        ("hits", serde_json::json!([[BeatTime::ONE.raw(), 24]])),
        ("cycle", 0.into()),
        ("name", "".into()),
        ("name", "hats".into()),
        ("base", 3.into()),
        ("timing", 101.into()),
        ("quantize", 101.into()),
        ("accent", 101.into()),
        ("random", 101.into()),
    ] {
        let mut malformed = json.clone();
        malformed["project"]["groove_pool"][0][field] = invalid;
        assert!(decode_json(&malformed).is_err(), "{field}");
    }
}

#[test]
fn groove_pool_upgrades_only_a_saved_copy_and_newer_edits_do_not_change_it() {
    use hex_project::{Groove, GrooveEdit, TrackCommand};
    let historical = include_bytes!("../../../tests/fixtures/track-name-origin/schema62.json");
    let dir = crate::test_temp::TempDir::new("performance-grooves");
    let old = dir.join("old.hex");
    std::fs::write(&old, historical).unwrap();
    let (original, token) = crate::load_with_token(&old).unwrap();
    assert!(original.grooves().is_empty());
    let mut editor = Editor::new(original, 8).unwrap();
    let pattern = Groove {
        name: "late".into(),
        cycle: BeatTime::ONE,
        hits: vec![(BeatTime::from_raw(101), 92)].into(),
        settings: Default::default(),
    };
    editor
        .execute(TrackCommand::EditGroove(GrooveEdit::Add(pattern.clone())).into())
        .unwrap();
    assert!(token.requires_schema_upgrade_for(editor.project()));
    assert!(crate::encode_schema22(editor.project()).is_err());
    let saved = dir.join("rhythm.hex");
    crate::save_new(&saved, editor.project()).unwrap();
    let recalled = crate::load(&saved).unwrap();
    assert_eq!(&recalled, editor.project());
    editor
        .execute(TrackCommand::EditGroove(GrooveEdit::Remove(pattern)).into())
        .unwrap();
    assert!(editor.project().grooves().is_empty());
    assert_eq!(crate::load(&saved).unwrap(), recalled);
    assert_eq!(std::fs::read(old).unwrap(), historical);
}

#[test]
fn groove_links_save_reopen_and_validate_every_reference() {
    use hex_project::{ClipCommand, Groove, GrooveEdit, TrackCommand};
    let mut e = Editor::new(Project::new(48000).unwrap(), 6).unwrap();
    let Created::Imported { clip, .. } = e
        .execute(
            ClipCommand::ImportAudioTrack {
                name: "events".into(),
                path: "unavailable.wav".into(),
                sample_rate: 48000,
                frames: 24000,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("import")
    };
    let g = Groove {
        name: "late".into(),
        cycle: BeatTime::ONE,
        hits: vec![(BeatTime::from_raw(320000), 97)].into(),
        settings: Default::default(),
    };
    e.execute(TrackCommand::EditGroove(GrooveEdit::Add(g.clone())).into())
        .unwrap();
    let older = encode(e.project()).unwrap();
    assert!(!crate::decode(&older).unwrap().has_groove_links());
    e.execute(
        TrackCommand::EditGroove(GrooveEdit::Assign {
            groove: Some(g.clone()),
            clips: vec![clip],
        })
        .into(),
    )
    .unwrap();
    let bytes = encode(e.project()).unwrap();
    let restored = crate::decode(&bytes).unwrap();
    assert_eq!(&restored, e.project());
    assert_eq!(restored.groove_for_clip(clip), Some(&g));
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["version"], 190);
    let id = clip.value();
    let mut invalid = json.clone();
    for pairs in [
        serde_json::json!([]),
        serde_json::json!([[id, 0], [id, 0]]),
        serde_json::json!([[id, 1]]),
        serde_json::json!([[999999, 0]]),
    ] {
        invalid["project"]["groove_links"] = pairs;
        assert!(crate::decode(&serde_json::to_vec(&invalid).unwrap()).is_err());
    }
    let mut old = json;
    old["version"] = 189.into();
    old["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v != "groove_links");
    assert!(crate::decode(&serde_json::to_vec(&old).unwrap()).is_err());
}

#[test]
fn schema_196_preserves_per_source_audio_inputs_only_when_routed() {
    use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};
    use hex_project::{
        Command, Created, DeviceCommand, DeviceModulation, ModulationSourceId, Modulator,
        TrackCommand,
    };
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(TrackCommand::AddTrack { name: "key".into() }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Device(device) = editor
        .execute(Command::from(DeviceCommand::InsertMainDevice {
            before: None,
            state: NativeDeviceState::new(DeviceTypeId::from_static("hex.utility"), 1, vec![])
                .unwrap(),
        }))
        .unwrap()
    else {
        panic!("main effect")
    };
    let id = editor.project().next_identity();
    let set = |editor: &mut Editor, input_track| {
        let sources = (0..2)
            .map(|i| Modulator {
                id: ModulationSourceId::new(id + i).unwrap(),
                color: Default::default(),
                scale: Default::default(),
                enabled: true,
                input_track: if i == 0 { input_track } else { None },
                state: NativeDeviceState::new(
                    DeviceTypeId::from_static("hex.modulator.audio-rate"),
                    1,
                    vec![],
                )
                .unwrap(),
            })
            .collect();
        editor
            .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: DeviceModulation::new(sources, vec![]).unwrap(),
            }))
            .unwrap();
    };
    set(&mut editor, None);
    let local = crate::encode(editor.project()).unwrap();
    assert!(crate::schema_version_for(editor.project()) < 196);
    assert!(
        !std::str::from_utf8(&local)
            .unwrap()
            .contains("\"input_track\"")
    );
    set(&mut editor, Some(track));
    let bytes = crate::encode(editor.project()).unwrap();
    let mut wire: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(wire["version"], 196);
    assert_eq!(&crate::decode(&bytes).unwrap(), editor.project());
    assert_eq!(
        std::str::from_utf8(&bytes)
            .unwrap()
            .matches("\"input_track\"")
            .count(),
        1
    );
    wire["version"] = crate::GAIN_MODULATION_SCHEMA_VERSION.into();
    assert!(crate::decode(&serde_json::to_vec(&wire).unwrap()).is_err());
    assert!(editor.undo());
    assert_eq!(crate::encode(editor.project()).unwrap(), local);
    assert!(editor.redo());
    assert_eq!(crate::encode(editor.project()).unwrap(), bytes);
}

#[test]
fn midi_generators_migrate_reopen_and_reject_malformed_parameters() {
    use hex_project::generator::{Control, Generator, Kind};
    use hex_project::{ClipCommand, MidiCommand};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(MidiCommand::AddMidiTrack { name: "kit".into() }.into())
        .unwrap()
    else {
        panic!("track")
    };
    let length = BeatTime::from_quarters(4).unwrap();
    let Created::Clip(arrange) = editor
        .execute(
            MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("arrangement")
    };
    let Created::Scene(scene) = editor
        .execute(
            ClipCommand::AddScene {
                name: "verse".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("scene")
    };
    let Created::SessionClip(session) = editor
        .execute(
            ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "beat".into(),
                source_length: length,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("session")
    };
    editor
        .execute(
            MidiCommand::AddMidiNote {
                clip: arrange,
                start: BeatTime::ZERO,
                duration: BeatTime::from_raw(BeatTime::ONE.raw() / 4),
                pitch: 36,
                channel: 0,
                velocity: 91,
            }
            .into(),
        )
        .unwrap();

    let dir = crate::test_temp::TempDir::new("hex-midi-generators");
    let old = dir.join("old.hex");
    crate::save_new(&old, editor.project()).unwrap();
    let original = std::fs::read(&old).unwrap();
    let (legacy, token) = crate::load_with_token(&old).unwrap();
    let mut editor = Editor::new(legacy, 16).unwrap();
    for (clip, kind) in [(arrange, Kind::Rail), (session, Kind::Drift)] {
        assert!(
            editor
                .project()
                .midi_source(clip)
                .unwrap()
                .generator()
                .is_none()
        );
        let mut generator = Generator::new(kind);
        generator
            .set(Control::Root, 57, Some(BeatTime::ONE))
            .unwrap();
        editor
            .execute(
                MidiCommand::SetMidiGenerator {
                    clip,
                    generator: Some(generator),
                }
                .into(),
            )
            .unwrap();
        assert_eq!(crate::schema_version_for(editor.project()), 202);
    }
    assert!(token.requires_save_confirmation(editor.project()).unwrap());
    let new = dir.join("live.hex");
    crate::save_new(&new, editor.project()).unwrap();
    let reopened = crate::load_with_token(&new).unwrap().0;
    assert_eq!(&reopened, editor.project());
    assert_eq!(std::fs::read(&old).unwrap(), original);
    let bytes = crate::encode(&reopened).unwrap();
    let mut json: Value = serde_json::from_slice(&bytes).unwrap();
    json["version"] = 201.into();
    json["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v != "midi_generators");
    assert!(crate::decode(&serde_json::to_vec(&json).unwrap()).is_err());
    let wire = String::from_utf8(bytes).unwrap();
    for (field, bad) in [
        (r#""division":16"#, r#""division":0"#),
        (r#""gate":70"#, r#""gate":200"#),
        (r#""kind":"rail""#, r#""kind":"unknown""#),
    ] {
        let malformed = wire.replace(field, bad);
        assert_ne!(malformed, wire);
        assert!(crate::decode(malformed.as_bytes()).is_err());
    }
    editor
        .execute(MidiCommand::BakeMidiGenerator { clip: session }.into())
        .unwrap();
    assert!(
        !editor
            .project()
            .midi_source(session)
            .unwrap()
            .notes()
            .is_empty()
    );
    let mut expected = reopened.snapshot();
    expected.next_id = editor.project().next_identity();
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), expected);
}
