use hex_project::{AudioEventEdit, Command, Created, Editor, Project};
#[test]
fn events_roundtrip_and_strict_complete_overlay_rejects_loss_and_bad_references() {
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "audio.wav".into(),
            sample_rate: 48000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 30 },
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Move {
                event: 1,
                start: 50,
            },
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::RenameClip {
            clip,
            name: "edited audio".into(),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTrackColor {
            track: editor.project().tracks()[0].id(),
            color: hex_project::ElementColor::Cyan,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFlavor {
            clip,
            flavor: hex_project::ClipFlavor::Accent,
        }))
        .unwrap();
    let bytes = hex_storage::encode(editor.project()).unwrap();
    assert_eq!(hex_storage::decode(&bytes).unwrap(), *editor.project());
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["version"], hex_storage::CURRENT_SCHEMA_VERSION);
    for mutate in 0..4 {
        let mut bad = value.clone();
        match mutate {
            0 => {
                bad["audio_event_state"] = serde_json::json!([]);
            }
            1 => {
                bad["audio_event_state"][0]["clip"] = 999999.into();
            }
            2 => {
                bad["audio_event_state"][0]["events"][0]["source_start"] = u64::MAX.into();
            }
            _ => {
                bad["audio_event_state"][0]["unexpected"] = true.into();
            }
        }
        assert!(hex_storage::decode(&serde_json::to_vec(&bad).unwrap()).is_err());
    }
    let original = String::from_utf8(bytes).unwrap();
    let duplicate = format!("{{\"audio_event_state\":[],{}", &original[1..]);
    assert!(hex_storage::decode(duplicate.as_bytes()).is_err());
}

/// Dense per-clip event inventories survive encode/decode exactly. Documents
/// above the former 8 MiB reader limit are covered once, through save, replace,
/// recovery and journal, by `tests/provenance.rs`.
#[test]
fn dense_event_serialization_roundtrips_without_loss() {
    let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "audio.wav".into(),
            sample_rate: 48000,
            frames: 2048,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    let mut root = editor.project().clip(clip).unwrap().audio_event_root();
    std::sync::Arc::make_mut(&mut root.domain).events =
        Some(std::sync::Arc::new(hex_project::AudioEvents {
            warp_sources: Vec::new(),
            sources: Vec::new(),
            next_id: 1025,
            events: (0..1024)
                .map(|i| hex_project::AudioEvent {
                    active: true,
                    gain: hex_project::ClipGain::UNITY,
                    source: 0,
                    id: i + 1,
                    start: i * 2,
                    end: i * 2 + 1,
                    source_start: i * 2,
                    fade: None,
                })
                .collect(),
        }));
    let mut snapshot = editor.project().snapshot();
    let hex_project::TrackContentSnapshot::Hybrid { audio_clips, .. } =
        &mut snapshot.tracks[0].content
    else {
        panic!("hybrid")
    };
    let mut template = audio_clips[0].clone();
    template.edit = Some(root);
    *audio_clips = (0..16)
        .map(|i| {
            let mut clip = template.clone();
            clip.id = 1000 + i;
            clip.start = i * 2048;
            clip
        })
        .collect();
    snapshot.next_id = 2000;
    let project = Project::from_snapshot(snapshot).unwrap();
    let bytes = hex_storage::encode(&project).unwrap();
    assert_eq!(hex_storage::decode(&bytes).unwrap(), project);
}

#[test]
fn edited_events_warp_and_frozen_frame_placement_roundtrip_without_losing_source() {
    use hex_project::{Tempo, WarpMode, default_audio_warp};
    for (rate, bpm) in [
        (44_100, 123_456_789),
        (48_000, 97_333_331),
        (96_000, 177_777_779),
    ] {
        let mut editor = Editor::new(Project::new(rate).unwrap(), 32).unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
                tempo: Tempo::new(bpm).unwrap(),
            }))
            .unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "edited".into(),
                path: "original.wav".into(),
                sample_rate: rate,
                frames: 997,
            }))
            .unwrap()
        else {
            panic!("fixture")
        };
        editor
            .execute(Command::from(hex_project::ClipCommand::SetClipFades {
                clip,
                fade_in: 13,
                fade_out: 17,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Split { at: 137 },
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Move { event: 2, start: 0 },
            }))
            .unwrap();
        let track = editor.project().tracks()[0].id();
        editor
            .execute(Command::from(hex_project::ClipCommand::MoveClip {
                clip,
                track,
                start: 4003,
            }))
            .unwrap();
        let before = editor.project().clip(clip).unwrap().clone();
        let settings =
            default_audio_warp(&before, editor.project().tempo_map(), WarpMode::RePitch).unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
                clip,
                settings: Some(settings),
            }))
            .unwrap();
        let warped = editor.project().clip(clip).unwrap();
        let events = warped.audio_events();
        assert_eq!(events.next_id, before.audio_events().next_id);
        let edit = warped.audio_edit().unwrap();
        for (event, old) in events.events.iter().zip(before.audio_events().events) {
            assert_eq!(event.id, old.id);
            assert_eq!(
                edit.root_frame_at(event.source_start, editor.project().tempo_map())
                    .unwrap(),
                old.source_start
            );
        }
        let bytes = hex_storage::encode(editor.project()).unwrap();
        assert_eq!(hex_storage::decode(&bytes).unwrap(), *editor.project());
        editor
            .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
                clip,
                settings: None,
            }))
            .unwrap();
        let musical = editor.project().clip(clip).unwrap().clone();
        editor
            .execute(Command::from(
                hex_project::ClipCommand::SetAudioClipMusical {
                    clip,
                    enabled: false,
                },
            ))
            .unwrap();
        let frozen = editor.project().clip(clip).unwrap().clone();
        assert!(frozen.audio_edit().unwrap().live_musical_start().is_none());
        assert_eq!(frozen.audio_events(), events);
        assert!(editor.undo());
        assert_eq!(editor.project().clip(clip).unwrap(), &musical);
        assert!(editor.redo());
        assert_eq!(editor.project().clip(clip).unwrap(), &frozen);
        editor
            .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
                tempo: Tempo::new(180_000_000).unwrap(),
            }))
            .unwrap();
        let bytes = hex_storage::encode(editor.project()).unwrap();
        let reopened = hex_storage::decode(&bytes).unwrap();
        assert_eq!(reopened, *editor.project());
        assert_eq!(reopened.clip(clip).unwrap().audio_events(), events);
        assert_eq!(reopened.clip(clip).unwrap().duration(), before.duration());
    }
}

#[test]
fn non_affine_event_clock_refusal_is_atomic_and_global_tempo_recovers_without_undoing_edits() {
    use hex_project::{BeatTime, Tempo, WarpMode, default_audio_warp};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "original.wav".into(),
            sample_rate: 48_000,
            frames: 997,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 137 },
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Move { event: 2, start: 0 },
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::from_raw(BeatTime::ONE.raw() / 100),
            tempo: Tempo::new(60_000_000).unwrap(),
        }))
        .unwrap();
    let before = editor.project().clone();
    assert!(
        default_audio_warp(
            before.clip(clip).unwrap(),
            before.tempo_map(),
            WarpMode::RePitch
        )
        .unwrap_err()
        .to_string()
        .contains("unequal tempo segments")
    );
    assert_eq!(editor.project(), &before);
    let events = before.clip(clip).unwrap().audio_events();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
            tempo: Tempo::new(120_000_000).unwrap(),
        }))
        .unwrap();
    let settings = default_audio_warp(
        editor.project().clip(clip).unwrap(),
        editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        }))
        .unwrap();
    assert_eq!(
        editor.project().clip(clip).unwrap().audio_events().next_id,
        events.next_id
    );
    assert_eq!(
        hex_storage::decode(&hex_storage::encode(editor.project()).unwrap()).unwrap(),
        *editor.project()
    );
}

#[test]
fn freely_placed_events_roundtrip_with_and_without_a_source_loop() {
    for (looping, directed) in [(false, false), (true, false), (false, true)] {
        roundtrip_placed_events(looping, directed);
    }
}

fn roundtrip_placed_events(looping: bool, directed: bool) {
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "audio.wav".into(),
            sample_rate: 48000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    if looping {
        editor
            .execute(Command::from(hex_project::ClipCommand::SetClipLooping {
                clip,
                looping,
            }))
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::ClipCommand::SetClipSourcePhase { clip, phase: 65 },
            ))
            .unwrap();
    }
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 40 },
        }))
        .unwrap();
    if directed {
        editor
            .execute(Command::from(
                hex_project::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: hex_project::AudioViewResizeOperation::CycleRange {
                        start: 0,
                        end: 80,
                        looping: true,
                    },
                },
            ))
            .unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
                clip,
            ])))
            .unwrap();
    }
    for operation in [
        AudioEventEdit::Place {
            event: 2,
            start: 130,
        },
        AudioEventEdit::Place {
            event: 1,
            start: -25,
        },
    ] {
        editor
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation,
            }))
            .unwrap();
    }
    let project = editor.project();
    let placed = project.clip(clip).unwrap();
    assert_eq!(
        (placed.looping(), placed.source_phase()),
        (looping, if looping { 65 } else { 0 })
    );
    let edit = placed.audio_edit().unwrap();
    assert_eq!(edit.view_start, 25);
    // The reversed 80-frame view does not truncate the second event.
    // Its full 60 frames move to 130, then shift by the 25-frame lead.
    assert_eq!(edit.domain.clock.length(), 215);
    let events = placed.audio_events();
    let [first, second] = events.events.as_slice() else {
        panic!("expected both split events");
    };
    assert_eq!((first.start, first.end), (0, 40));
    assert_eq!((second.start, second.end), (155, 215));
    let saved = hex_storage::encode(project).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(value["version"], hex_storage::CURRENT_SCHEMA_VERSION);
    assert_eq!(
        hex_storage::decode(&saved).unwrap().snapshot(),
        project.snapshot()
    );
}

#[test]
fn musical_event_source_schema_preserves_cropped_and_nested_event_spans() {
    use hex_project::{BeatTime, TrimEdge, WarpMode};
    let old =
        hex_storage::decode(include_bytes!("../fixtures/warp-resampler/schema64.json")).unwrap();
    assert!(
        old.tracks()
            .iter()
            .flat_map(|track| track.clips())
            .all(|clip| {
                clip.audio_event_root()
                    .domain
                    .musical_event_source
                    .is_none()
            })
    );
    assert!(
        hex_storage::schema_version_for(&old) < hex_storage::MUSICAL_EVENT_SOURCE_SCHEMA_VERSION
    );

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported { clip, track, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "audio.wav".into(),
            sample_rate: 48_000,
            frames: 24_000,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::MoveClip {
            clip,
            track,
            start: 24_000,
        }))
        .unwrap();
    let settings = hex_project::default_audio_warp(
        editor.project().clip(clip).unwrap(),
        editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: TrimEdge::Left,
            frame: 27_000,
        }))
        .unwrap();
    let before = editor.project().clone();
    let original = before.clip(clip).unwrap();
    let root = original.audio_event_root();
    let event = original
        .editable_audio_events()
        .unwrap()
        .events
        .into_iter()
        .find(|event| event.start == root.view_start)
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Place {
                event: event.id,
                start: -(BeatTime::ONE.raw() as i64),
            },
        }))
        .unwrap();
    let left = editor.project().clone();
    let candidate = left.clip(clip).unwrap();
    assert_eq!(
        (candidate.start(), candidate.duration()),
        (original.start(), original.duration())
    );
    assert_eq!(
        candidate
            .audio_event_root()
            .domain
            .musical_event_source
            .unwrap()
            .zero_in_destination,
        BeatTime::ONE.raw()
    );
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Place {
                event: event.id,
                start: (3 * BeatTime::ONE.raw()) as i64,
            },
        }))
        .unwrap();
    let both = editor.project().clone();
    assert!(editor.undo());
    assert_eq!(editor.project(), &left);
    assert!(editor.redo());
    assert_eq!(editor.project(), &both);

    for nested in [false, true] {
        if nested {
            let Created::Clip(copy) = editor
                .execute(Command::from(hex_project::ClipCommand::DuplicateClip(clip)))
                .unwrap()
            else {
                panic!("duplicate")
            };
            editor
                .execute(Command::from(hex_project::ClipCommand::GroupClips(vec![
                    clip, copy,
                ])))
                .unwrap();
        }
        let bytes = hex_storage::encode(editor.project()).unwrap();
        assert_eq!(
            hex_storage::schema_version_for(editor.project()),
            hex_storage::MUSICAL_EVENT_SOURCE_SCHEMA_VERSION
        );
        assert_eq!(hex_storage::decode(&bytes).unwrap(), *editor.project());
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        for mutation in 0..4 {
            let mut malformed = value.clone();
            match mutation {
                0 => malformed["version"] = hex_storage::SIDECHAIN_SCHEMA_VERSION.into(),
                1 => malformed["musical_event_sources"][0]["length_raw"] = u64::MAX.into(),
                2 => malformed["musical_event_sources"][0]["path"][0] = u64::MAX.into(),
                _ => {
                    let row = malformed["musical_event_sources"][0].clone();
                    malformed["musical_event_sources"]
                        .as_array_mut()
                        .unwrap()
                        .push(row);
                }
            }
            assert!(hex_storage::decode(&serde_json::to_vec(&malformed).unwrap()).is_err());
        }
        assert_tagged_round_trip(editor.project(), track);
    }
}

#[test]
fn extended_frame_roots_require_schema71_and_refuse_malformed_extents() {
    use hex_project::{MAX_AUDIO_DOMAIN_FRAMES, MAX_SPARSE_AUDIO_TIMELINE_FRAMES};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, track, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "audio.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "ordinary".into(),
            path: "ordinary.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap();
    let historical = hex_storage::encode(editor.project()).unwrap();
    assert_eq!(hex_storage::decode(&historical).unwrap(), *editor.project());
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Place {
                event: 1,
                start: MAX_AUDIO_DOMAIN_FRAMES as i64 + 100,
            },
        }))
        .unwrap();
    let bytes = hex_storage::encode(editor.project()).unwrap();
    assert_eq!(hex_storage::decode(&bytes).unwrap(), *editor.project());
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        value["version"],
        hex_storage::EXTENDED_FRAME_EVENTS_SCHEMA_VERSION
    );
    let tagged = assert_tagged_round_trip(editor.project(), track);
    let mut tagged: serde_json::Value = serde_json::from_slice(&tagged).unwrap();
    tagged["extended_frame_geometry"][clip.value().to_string()]["length"] =
        (MAX_SPARSE_AUDIO_TIMELINE_FRAMES + 1).into();
    assert!(hex_storage::decode(&serde_json::to_vec(&tagged).unwrap()).is_err());

    let mut mislabeled = value.clone();
    mislabeled["version"] = hex_storage::SIDECHAIN_SCHEMA_VERSION.into();
    mislabeled
        .as_object_mut()
        .unwrap()
        .remove("musical_event_sources");
    assert!(hex_storage::decode(&serde_json::to_vec(&mislabeled).unwrap()).is_err());
    let mut missing = value.clone();
    missing["extended_frame_geometry"]
        .as_object_mut()
        .unwrap()
        .remove(&clip.value().to_string());
    assert!(hex_storage::decode(&serde_json::to_vec(&missing).unwrap()).is_err());
    let mut malformed = value;
    let extent = &mut malformed["extended_frame_geometry"][clip.value().to_string()]["length"];
    assert!(extent.as_u64().unwrap() > MAX_AUDIO_DOMAIN_FRAMES);
    *extent = (MAX_SPARSE_AUDIO_TIMELINE_FRAMES + 1).into();
    assert!(hex_storage::decode(&serde_json::to_vec(&malformed).unwrap()).is_err());
}

fn assert_tagged_round_trip(project: &Project, track: hex_project::TrackId) -> Vec<u8> {
    let mut editor = Editor::new(project.clone(), 4).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTrackTags {
            track,
            tags: vec![hex_project::TrackTag::new("events").unwrap()],
        }))
        .unwrap();
    let tagged = editor.project();
    let bytes = hex_storage::encode(tagged).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["version"], hex_storage::TRACK_TAGS_SCHEMA_VERSION);
    assert_eq!(hex_storage::decode(&bytes).unwrap(), *tagged);
    bytes
}

#[test]
fn leading_musical_once_requires_its_saved_format_and_round_trips_complete_state() {
    use hex_project::{AudioViewProjection, BeatTime, Tempo, TrimEdge};

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, track, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "cropped".into(),
            path: "cropped.wav".into(),
            sample_rate: 48_000,
            frames: 192_000,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetAudioClipMusical {
                clip,
                enabled: true,
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::from_raw(2 * BeatTime::ONE.raw()),
            tempo: Tempo::new(160_000_000).unwrap(),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::MoveClip {
            clip,
            track,
            start: 24_000,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: TrimEdge::Left,
            frame: 84_000,
        }))
        .unwrap();
    let historical = assert_tagged_round_trip(editor.project(), track);
    let mut historical: serde_json::Value = serde_json::from_slice(&historical).unwrap();
    let cropped = editor.project().clone();
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: TrimEdge::Left,
            frame: 12_000,
        }))
        .unwrap();
    let project = editor.project().clone();
    assert!(editor.undo());
    assert_eq!(editor.project(), &cropped);
    assert!(editor.redo());
    assert_eq!(editor.project(), &project);
    let leading = project.clip(clip).unwrap();
    let bytes = hex_storage::encode(&project).unwrap();
    let reopened = hex_storage::decode(&bytes).unwrap();
    assert_eq!(reopened, project);
    let mut document: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        document["version"],
        hex_storage::LEADING_AUDIO_ONCE_SCHEMA_VERSION
    );
    let expected = AudioViewProjection::new(leading, project.tempo_map())
        .unwrap()
        .occurrence(0)
        .unwrap();
    assert_eq!(
        AudioViewProjection::new(reopened.clip(clip).unwrap(), reopened.tempo_map())
            .unwrap()
            .occurrence(0)
            .unwrap(),
        expected
    );

    let mut history = Editor::new(reopened, 8).unwrap();
    history
        .execute(Command::from(hex_project::ClipCommand::MoveClip {
            clip,
            track,
            start: 18_000,
        }))
        .unwrap();
    let moved = history.project().snapshot();
    assert!(history.undo());
    assert_eq!(history.project(), &project);
    assert!(history.redo());
    assert_eq!(history.project().snapshot(), moved);

    // The same geometry is unsupported by an older header, even if it
    // supplies the otherwise mandatory track-tag assignments.
    document["track_tags"] = historical["track_tags"].clone();
    historical["version"] = hex_storage::LEADING_AUDIO_ONCE_SCHEMA_VERSION.into();
    assert!(hex_storage::decode(&serde_json::to_vec(&historical).unwrap()).is_err());
    document["version"] = hex_storage::TRACK_TAGS_SCHEMA_VERSION.into();
    assert!(hex_storage::decode(&serde_json::to_vec(&document).unwrap()).is_err());
    document["version"] = hex_storage::LEADING_AUDIO_ONCE_SCHEMA_VERSION.into();
    assert!(hex_storage::decode(&serde_json::to_vec(&document).unwrap()).is_ok());
    let text = serde_json::to_string(&document).unwrap();
    let leading_marker = "\"once_with_lead\":{\"ticks\":";
    assert_eq!(text.matches(leading_marker).count(), 1);
    let start = text.find(leading_marker).unwrap() + leading_marker.len();
    let end = start + text[start..].find('}').unwrap();
    for invalid in ["0", "18446744073709551615", "1,\"extra\":true"] {
        let mut malformed = text.clone();
        malformed.replace_range(start..end, invalid);
        assert!(hex_storage::decode(malformed.as_bytes()).is_err());
    }
}

#[test]
fn silent_left_prefix_keeps_complete_state_through_history_and_current_storage() {
    for (once, author_after_cycle) in [(false, false), (true, false), (true, true)] {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Imported { track, clip, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "prefix".into(),
                path: "prefix.wav".into(),
                sample_rate: 48_000,
                frames: 128,
            }))
            .unwrap()
        else {
            panic!("import")
        };
        editor
            .execute(Command::from(hex_project::ClipCommand::MoveClip {
                clip,
                track,
                start: 4000,
            }))
            .unwrap();
        let fade = hex_project::ClipFade::new(128, 0, 13, 17).unwrap();
        if !author_after_cycle {
            editor
                .execute(Command::from(
                    hex_project::ClipCommand::SetClipFadeEnvelope { clip, fade },
                ))
                .unwrap();
        }
        if once {
            editor
                .execute(Command::from(
                    hex_project::ClipCommand::ResizeAudioClipView {
                        clip,
                        operation: hex_project::AudioViewResizeOperation::CycleRange {
                            start: 0,
                            end: 96,
                            looping: false,
                        },
                    },
                ))
                .unwrap();
        }
        if author_after_cycle {
            editor
                .execute(Command::from(
                    hex_project::ClipCommand::SetClipFadeEnvelope { clip, fade },
                ))
                .unwrap();
        }
        let before = editor.project().clone();
        editor
            .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge: hex_project::TrimEdge::Left,
                frame: 3500,
            }))
            .unwrap();
        let changed = editor.project().clone();
        let bytes = hex_storage::encode(&changed).unwrap();
        let reopened = hex_storage::decode(&bytes).unwrap();
        assert_eq!(reopened, changed);
        let placed = reopened.clip(clip).unwrap();
        assert_eq!(placed.start(), 3500);
        assert_eq!(placed.audio_events().events[0].start, 500);
        let domain = &placed.audio_edit().unwrap().domain;
        if once && !author_after_cycle {
            // Creating the read cycle captured the existing fade into its source.
            assert_eq!(
                domain.fade_clock,
                hex_project::AudioClipFadeClock::LegacyRoot
            );
            assert_eq!(domain.fade_start, 500);
            assert_eq!(domain.fade, fade);
        } else {
            let projected = placed
                .projected_outer_fade(reopened.tempo_map())
                .unwrap()
                .unwrap();
            let expected = hex_project::ClipFade::new(placed.duration(), 0, 13, 17).unwrap();
            assert_eq!(domain.fade_start, 0);
            assert_eq!(projected.frame_playback_envelope().unwrap(), expected);
        }
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
        assert!(editor.redo());
        assert_eq!(editor.project(), &changed);
    }
}
