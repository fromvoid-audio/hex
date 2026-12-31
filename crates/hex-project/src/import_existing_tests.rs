use crate::{
    AssetId, AudioImportWarp, Command, Created, Editor, ExistingAudioPlacement, Invalid,
    OriginalSourceFacts, Project, SceneId, SessionCellContent, TrackId,
};
use std::path::PathBuf;

fn new_import(track: TrackId, start: u64, path: &str, frames: u64, overwrite: bool) -> Command {
    let path = PathBuf::from(path);
    if overwrite {
        Command::from(crate::ClipCommand::ImportPreparedAudioClipWithOverwrite {
            track,
            start,
            path,
            source_sample_rate: 48_000,
            source_frames: frames,
            playback_frames: frames,
            conversion_version: 0,
        })
    } else {
        Command::from(crate::ClipCommand::ImportPreparedAudioClip {
            track,
            start,
            path,
            source_sample_rate: 48_000,
            source_frames: frames,
            playback_frames: frames,
            conversion_version: 0,
        })
    }
}

fn reuse(asset: AssetId, placement: ExistingAudioPlacement) -> Command {
    Command::from(crate::ClipCommand::ImportExistingAudio { asset, placement })
}

/// One track holding one imported 100-frame clip of `existing.wav`.
fn fixture() -> (Editor, TrackId, AssetId) {
    let mut editor = Editor::new(Project::new(48_000).expect("project"), 16).expect("editor");
    let Created::Track(track) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "audio".into(),
        }))
        .expect("track")
    else {
        panic!("expected a track");
    };
    let Created::Imported { asset, .. } = editor
        .execute(new_import(track, 0, "existing.wav", 100, false))
        .expect("first import")
    else {
        panic!("expected an import");
    };
    (editor, track, asset)
}

fn imports(
    editor: &mut Editor,
    commands: Vec<Command>,
    warp: AudioImportWarp,
) -> Result<Vec<Created>, Invalid> {
    editor
        .execute_audio_imports_with_warp_prepared(commands, warp, |_, _| Ok::<_, Invalid>(()))
        .map(|(created, ())| created)
}

/// Undo keeps the identity allocator's high-water mark by design; compare
/// everything else exactly.
fn content(project: &Project) -> Project {
    let mut project = project.clone();
    project.next_id = 0;
    project
}

fn imported(created: &Created) -> (TrackId, AssetId, crate::ClipId) {
    match created {
        Created::Imported { track, asset, clip } => (*track, *asset, *clip),
        other => panic!("expected an import, got {other:?}"),
    }
}

#[test]
fn mixed_batch_reuses_existing_asset_as_one_undo_step_with_exact_undo_redo() {
    let (mut editor, track, asset) = fixture();
    let before = editor.project().clone();
    let created = imports(
        &mut editor,
        vec![
            reuse(
                asset,
                ExistingAudioPlacement::Clip {
                    track,
                    start: 200,
                    overwrite: false,
                },
            ),
            new_import(track, 300, "Drums/Kick.02.WAV", 50, false),
            reuse(
                asset,
                ExistingAudioPlacement::NewTrack {
                    name: "reused".into(),
                    before_track: None,
                    start: 10,
                },
            ),
        ],
        AudioImportWarp::Off,
    )
    .expect("mixed batch");
    let after = editor.project().clone();
    assert_eq!(created.len(), 3);
    let (first_track, first_asset, first_clip) = imported(&created[0]);
    let (_, new_asset, new_clip) = imported(&created[1]);
    let (new_track, third_asset, third_clip) = imported(&created[2]);
    assert_eq!(after.clip_name(first_clip), Some("existing"));
    assert_eq!(after.clip_name(new_clip), Some("Kick.02"));
    assert_eq!(after.clip_name(third_clip), Some("existing"));
    assert_eq!((first_track, first_asset), (track, asset));
    assert_eq!(third_asset, asset);
    assert_ne!(new_asset, asset);
    // Only the new member added an asset.
    assert_eq!(after.assets().count(), before.assets().count() + 1);
    let clip = after.clip(first_clip).expect("reused clip");
    assert_eq!(
        (
            clip.asset(),
            clip.start(),
            clip.duration(),
            clip.source_length()
        ),
        (asset, 200, 100, 100)
    );
    let clip = after.clip(third_clip).expect("reused new-track clip");
    assert_eq!((clip.asset(), clip.start()), (asset, 10));
    assert_eq!(after.tracks().last().map(|t| t.id()), Some(new_track));

    assert!(editor.undo());
    assert_eq!(content(editor.project()), content(&before));
    assert!(editor.redo());
    assert_eq!(editor.project(), &after);
    // Snapshot reopen preserves the reused references without a new format.
    let reopened = Project::from_snapshot(after.snapshot()).expect("reopen");
    assert_eq!(reopened, after);
}

#[test]
fn reused_overwrite_and_warp_match_new_asset_imports() {
    for warp in [AudioImportWarp::Off, AudioImportWarp::Beats] {
        let (mut reused, track, asset) = fixture();
        let (mut fresh, _, _) = fixture();
        let placement = ExistingAudioPlacement::Clip {
            track,
            start: 40,
            overwrite: true,
        };
        imports(&mut reused, vec![reuse(asset, placement)], warp).expect("reused overwrite");
        imports(
            &mut fresh,
            vec![new_import(track, 40, "existing.wav", 100, true)],
            warp,
        )
        .expect("fresh overwrite");
        let shape = |project: &Project| {
            project.tracks()[0]
                .clips()
                .iter()
                .map(|clip| {
                    (
                        clip.start(),
                        clip.duration(),
                        clip.source_offset(),
                        clip.audio_edit().is_some_and(|e| e.domain.warp_enabled),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(shape(reused.project()), shape(fresh.project()));
        assert_eq!(reused.project().assets().count(), 1);
        assert_eq!(fresh.project().assets().count(), 2);
    }
}

#[test]
fn console_member_places_existing_asset_without_a_new_asset() {
    let (mut editor, track, asset) = fixture();
    let Created::Scene(scene) = editor
        .execute(Command::from(crate::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .expect("scene")
    else {
        panic!("expected a scene");
    };
    let before = editor.project().clone();
    let session = |scene: SceneId| {
        reuse(
            asset,
            ExistingAudioPlacement::Session {
                track,
                scene,
                name: "cell".into(),
                source_start: 0,
                source_end: 100,
            },
        )
    };
    assert!(
        imports(&mut editor, vec![session(scene)], AudioImportWarp::Beats).is_err(),
        "console imports stay unwarped"
    );
    assert_eq!(editor.project(), &before);
    editor
        .execute_audio_imports_with_track_gain_prepared(
            vec![session(scene)],
            AudioImportWarp::Off,
            Some(0.25),
            |_, _| Ok::<_, Invalid>(()),
        )
        .expect("console import");
    assert_eq!(
        editor.project().track(track).expect("console track").gain(),
        before.track(track).expect("original track").gain()
    );
    assert_eq!(editor.project().assets().count(), 1);
    assert!(matches!(
        editor.project().session_cell(track, scene),
        Some(SessionCellContent::Audio(clip)) if clip.asset() == asset
    ));
    assert!(editor.undo());
    assert_eq!(content(editor.project()), content(&before));
}

#[test]
fn single_command_reuse_matches_batch_placement() {
    let (mut editor, track, asset) = fixture();
    let created = editor
        .execute(reuse(
            asset,
            ExistingAudioPlacement::Clip {
                track,
                start: 500,
                overwrite: false,
            },
        ))
        .expect("single reuse");
    let (_, reused, clip) = imported(&created);
    assert_eq!(reused, asset);
    assert_eq!(editor.project().assets().count(), 1);
    assert_eq!(editor.project().clip(clip).map(|c| c.start()), Some(500));
}

#[test]
fn missing_offline_and_device_assets_are_refused_atomically() {
    let (editor, track, asset) = fixture();
    let placement = ExistingAudioPlacement::Clip {
        track,
        start: 200,
        overwrite: false,
    };
    let batch = |asset: AssetId| {
        vec![
            new_import(track, 400, "new.wav", 10, false),
            reuse(asset, placement.clone()),
        ]
    };
    let refuse = |project: Project, asset: AssetId| {
        assert!(project.existing_import_frames(asset).is_err());
        let mut editor = Editor::new(project, 8).expect("editor");
        let before = editor.project().clone();
        assert!(imports(&mut editor, batch(asset), AudioImportWarp::Off).is_err());
        assert!(editor.execute(reuse(asset, placement.clone())).is_err());
        assert_eq!(editor.project(), &before);
        assert!(!editor.can_undo());
    };

    assert_eq!(
        editor.project().existing_import_frames(asset).ok(),
        Some(100)
    );
    refuse(editor.project().clone(), AssetId(u64::MAX));

    let offline = editor
        .project()
        .clone()
        .with_offline_assets([asset])
        .expect("offline");
    refuse(offline, asset);

    // An otherwise unused device-original source isolates the import refusal
    // from the clip-derivative validation that runs on every candidate.
    let mut device = editor.project().clone();
    let source = device
        .add_prepared_asset(PathBuf::from("device.wav"), 48_000, 64, 64, 0)
        .expect("device asset");
    device
        .assets
        .get_mut(&source)
        .expect("device asset")
        .original_source =
        Some(OriginalSourceFacts::new(OriginalSourceFacts::LAW_VERSION, [7; 32]).expect("facts"));
    refuse(device, source);
}

#[test]
fn captured_gain_applies_only_to_new_import_tracks_and_undoes_atomically() {
    let (mut editor, track, asset) = fixture();
    editor
        .execute(Command::from(crate::TrackCommand::Gain {
            track,
            gain: 0.8,
        }))
        .expect("existing gain");
    let before = editor.project().clone();
    let commands = vec![
        Command::from(crate::ClipCommand::ImportPreparedAudioTrackAt {
            name: "fresh".into(),
            before_track: None,
            start: 0,
            path: PathBuf::from("fresh.wav"),
            source_sample_rate: 48_000,
            source_frames: 50,
            playback_frames: 50,
            conversion_version: 0,
        }),
        reuse(
            asset,
            ExistingAudioPlacement::NewTrack {
                name: "reused".into(),
                before_track: None,
                start: 0,
            },
        ),
        new_import(track, 200, "another.wav", 50, false),
    ];
    let (created, ()) = editor
        .execute_audio_imports_with_track_gain_prepared(
            commands,
            AudioImportWarp::Off,
            Some(0.25),
            |candidate, results| {
                for result in &results[..2] {
                    let (new_track, _, _) = imported(result);
                    assert_eq!(candidate.track(new_track).expect("new track").gain(), 0.25);
                }
                Ok::<_, Invalid>(())
            },
        )
        .expect("batch");
    assert_eq!(
        editor
            .project()
            .track(track)
            .expect("existing track")
            .gain(),
        0.8
    );
    for result in &created[..2] {
        assert_eq!(
            editor
                .project()
                .track(imported(result).0)
                .expect("new track")
                .gain(),
            0.25
        );
    }
    let after = editor.project().clone();
    assert!(editor.undo());
    assert_eq!(content(editor.project()), content(&before));
    assert!(editor.redo());
    assert_eq!(editor.project(), &after);
}

#[test]
fn captured_gain_refusal_preserves_project_and_redo() {
    let (mut editor, track, asset) = fixture();
    editor
        .execute(Command::from(crate::TrackCommand::Gain {
            track,
            gain: 0.8,
        }))
        .expect("gain");
    assert!(editor.undo());
    let before = editor.project().clone();
    let command = || {
        reuse(
            asset,
            ExistingAudioPlacement::NewTrack {
                name: "reused".into(),
                before_track: None,
                start: 0,
            },
        )
    };
    for gain in [f32::NAN, f32::INFINITY, -0.1, 2.1] {
        assert!(
            editor
                .execute_audio_imports_with_track_gain_prepared(
                    vec![command()],
                    AudioImportWarp::Off,
                    Some(gain),
                    |_, _| Ok::<_, Invalid>(()),
                )
                .is_err()
        );
        assert_eq!(editor.project(), &before);
        assert!(editor.can_redo());
    }
    assert!(
        editor
            .execute_audio_imports_with_track_gain_prepared(
                vec![command()],
                AudioImportWarp::Off,
                Some(0.25),
                |_, _| Err::<(), _>(Invalid("refused")),
            )
            .is_err()
    );
    assert_eq!(editor.project(), &before);
    assert!(editor.can_redo());
    assert!(
        editor
            .execute_audio_imports_with_track_gain_prepared(
                vec![
                    command(),
                    Command::from(crate::TrackCommand::Gain { track, gain: 0.5 })
                ],
                AudioImportWarp::Off,
                Some(0.25),
                |_, _| Ok::<_, Invalid>(()),
            )
            .is_err()
    );
    assert_eq!(editor.project(), &before);
    assert!(editor.can_redo());
}

#[test]
fn progressive_import_preserves_separate_edits_and_refused_parts_do_not_consume_history() {
    let (mut editor, track, _) = fixture();
    let part = |editor: &mut Editor, start, reject| {
        editor.execute_grouped_audio_imports_prepared(
            vec![new_import(track, start, "part.wav", 10, false)],
            AudioImportWarp::Off,
            None,
            Some(42),
            0,
            |_, _| {
                if reject {
                    Err(Invalid("refused"))
                } else {
                    Ok(())
                }
            },
        )
    };
    part(&mut editor, 100, false).unwrap();
    assert!(part(&mut editor, 110, true).is_err());
    part(&mut editor, 110, false).unwrap();
    editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "separate".into(),
        }))
        .unwrap();
    part(&mut editor, 120, false).unwrap();
    assert!(editor.undo());
    assert_eq!(editor.project().tracks().len(), 2);
    assert!(editor.undo());
    assert_eq!(editor.project().tracks()[0].clips().len(), 3);
    assert!(editor.undo());
    assert_eq!(editor.project().tracks()[0].clips().len(), 1);
    assert!(editor.redo());
    assert_eq!(editor.project().tracks()[0].clips().len(), 3);
}

#[test]
fn edits_during_new_track_import_undo_before_the_whole_drop() {
    let (mut editor, original, _) = fixture();
    let part = |editor: &mut Editor, name: &str, refuse: bool| {
        editor.execute_grouped_audio_imports_prepared(
            vec![Command::from(
                crate::ClipCommand::ImportPreparedAudioTrackAt {
                    name: name.into(),
                    before_track: Some(original),
                    start: 17,
                    path: name.into(),
                    source_sample_rate: 48_000,
                    source_frames: 50,
                    playback_frames: 50,
                    conversion_version: 0,
                },
            )],
            AudioImportWarp::Off,
            None,
            Some(99),
            0,
            |_, _| {
                if refuse {
                    Err(Invalid("refused"))
                } else {
                    Ok(())
                }
            },
        )
    };
    part(&mut editor, "one", false).unwrap();
    editor
        .execute(Command::from(crate::TrackCommand::ToggleMute(original)))
        .unwrap();
    editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "other".into(),
        }))
        .unwrap();
    assert!(part(&mut editor, "not installed", true).is_err());
    let (added, ()) = part(&mut editor, "two", false).unwrap();
    let Created::Imported { track, clip, .. } = added[0] else {
        panic!("import result")
    };
    assert!(editor.undo()); // independently added track
    assert_eq!(editor.project().tracks().len(), 3);
    assert!(editor.project().track(original).unwrap().muted());
    assert_eq!(editor.project().track(track).unwrap().clips()[0].id(), clip);
    assert!(editor.undo()); // mute
    assert!(!editor.project().track(original).unwrap().muted());
    assert_eq!(editor.project().tracks().len(), 3);
    assert!(editor.undo()); // whole import
    assert_eq!(editor.project().tracks().len(), 1);
    assert!(part(&mut editor, "late", false).is_err());
    assert!(editor.redo());
    assert_eq!(editor.project().tracks().len(), 3);
    assert!(editor.redo());
    assert!(editor.project().track(original).unwrap().muted());
    assert!(editor.redo());
    assert_eq!(editor.project().tracks().len(), 4);
}

#[test]
fn relocating_document_media_is_isolated_and_keeps_offline_status() {
    let empty = crate::Project::new(48_000).unwrap();
    let mut editor = crate::Editor::new(empty.clone(), 8).unwrap();
    let crate::Created::Asset(id) = editor
        .execute(crate::Command::from(crate::ClipCommand::AddAsset {
            path: "old.wav".into(),
            sample_rate: 48_000,
            frames: 64,
        }))
        .unwrap()
    else {
        panic!("asset")
    };
    let project = editor.project().clone().with_offline_assets([id]).unwrap();
    let image = project
        .clone()
        .with_asset_paths([(id, "new.wav".into())])
        .unwrap();
    assert!(image.asset_offline(id));
    assert_eq!(
        image.asset(id).unwrap().path(),
        std::path::Path::new("new.wav")
    );
    assert_eq!(
        project.asset(id).unwrap().path(),
        std::path::Path::new("old.wav")
    );
    assert!(empty.with_asset_paths([(id, "new.wav".into())]).is_err());
    assert!(project.with_asset_paths([(id, "".into())]).is_err());
}

#[test]
fn missing_arrangement_audio_cannot_become_a_console_source() {
    let (mut editor, track, asset) = fixture();
    let source = editor.project().track(track).unwrap().clips()[0].id();
    let Created::Scene(scene) = editor
        .execute(Command::from(crate::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    let offline = editor
        .project()
        .clone()
        .with_offline_assets([asset])
        .unwrap();
    let mut editor = Editor::new(offline.clone(), 8).unwrap();
    for command in [
        Command::from(crate::ClipCommand::CreateSessionAudioClip {
            track,
            scene,
            name: "clip".into(),
            asset,
            source_start: 0,
            source_end: 100,
        }),
        Command::from(crate::ClipCommand::CopyArrangementAudioClipToSession { source, scene }),
    ] {
        assert!(editor.execute(command).is_err());
        assert_eq!(editor.project(), &offline);
        assert!(!editor.can_undo());
    }
}

#[test]
fn importable_assets_follow_placement_rules_for_both_device_variants() {
    use hex_lattice_contract::{DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot};

    let (editor, track, online) = fixture();
    let mut project = editor.project().clone();
    let [offline, active, inactive] = ["offline.wav", "active.wav", "inactive.wav"].map(|name| {
        project
            .add_prepared_asset(name.into(), 48_000, 32, 32, 0)
            .unwrap()
    });
    project
        .add_prepared_original_asset(
            "original.wav".into(),
            48_000,
            32,
            32,
            0,
            OriginalSourceFacts::new(OriginalSourceFacts::LAW_VERSION, [1; 32]).unwrap(),
        )
        .unwrap();
    let state = |asset: AssetId| {
        crate::test_instrument_state()
            .unwrap()
            .with_asset_references(vec![DeviceAssetReference {
                slot: DeviceAssetSlot::new(1).unwrap(),
                asset: DeviceAssetKey::new(asset.value()).unwrap(),
            }])
            .unwrap()
    };
    let mut editor = Editor::new(project, 1).unwrap();
    editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: state(active),
        }))
        .unwrap();
    let mut snapshot = editor.project().snapshot();
    snapshot.tracks[0].devices[0].comparison = Some(crate::DeviceComparison::new(
        crate::DeviceVariant::A,
        state(inactive),
    ));
    let project = Project::from_snapshot(snapshot)
        .unwrap()
        .with_offline_assets([offline])
        .unwrap();
    let listed: Vec<_> = project
        .importable_assets()
        .map(|asset| asset.id())
        .collect();
    assert_eq!(listed, [online]);
    for asset in project.assets() {
        assert_eq!(
            listed.contains(&asset.id()),
            project.existing_import_frames(asset.id()).is_ok()
        );
    }
}

#[test]
fn replace_clip_asset_preserves_edits_other_uses_and_history() {
    use crate::ClipCommand;
    let (mut editor, track, original) = fixture();
    let clip = editor.project().track(track).unwrap().clips()[0].id();
    editor
        .execute(reuse(
            original,
            ExistingAudioPlacement::Clip {
                track,
                start: 100,
                overwrite: false,
            },
        ))
        .unwrap();
    let (_, replacement, _) = imported(
        &editor
            .execute(new_import(track, 200, "new.wav", 150, false))
            .unwrap(),
    );
    editor
        .execute(
            ClipCommand::SetAudioClipGain {
                clip,
                millidb: -3000,
            }
            .into(),
        )
        .unwrap();
    editor
        .execute(
            ClipCommand::SetClipFades {
                clip,
                fade_in: 10,
                fade_out: 20,
            }
            .into(),
        )
        .unwrap();
    editor
        .execute(ClipCommand::SetAudioClipPitch { clip, cents: 100 }.into())
        .unwrap();
    let before = editor.project().clone();
    let command = Command::from(ClipCommand::ReplaceAudioClipAsset {
        clip,
        event: None,
        expected_asset: original,
        asset: replacement,
    });
    let revision = editor.history_revision();
    let preview = editor.stage_preview(command.clone()).unwrap();
    assert_eq!(editor.project(), &before);
    assert_eq!(editor.history_revision(), revision);
    let mut expected = before.clone();
    expected.clip_mut(clip).unwrap().asset = replacement;
    assert_eq!(*preview, expected);
    editor.execute(command).unwrap();
    assert_eq!(editor.project(), &expected);
    assert_eq!(
        Project::from_snapshot(expected.snapshot()).unwrap(),
        expected
    );
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    assert!(editor.redo());
    assert_eq!(editor.project(), &expected);
}

#[test]
fn replace_clip_asset_refuses_stale_short_and_linked_sources_atomically() {
    use crate::ClipCommand;
    let (mut editor, track, original) = fixture();
    let clip = editor.project().track(track).unwrap().clips()[0].id();
    let (_, short, _) = imported(
        &editor
            .execute(new_import(track, 300, "short.wav", 99, false))
            .unwrap(),
    );
    let (_, other, _) = imported(
        &editor
            .execute(new_import(track, 400, "other.wav", 100, false))
            .unwrap(),
    );
    let swap = |expected_asset, asset| {
        Command::from(ClipCommand::ReplaceAudioClipAsset {
            clip,
            event: None,
            expected_asset,
            asset,
        })
    };
    editor
        .execute(ClipCommand::DuplicateAliasClips(vec![clip]).into())
        .unwrap();
    let linked = editor.project().clone();
    assert!(editor.execute(swap(original, other)).is_err());
    assert_eq!(editor.project(), &linked);
    assert!(editor.undo());
    let before = editor.project().clone();
    for command in [
        swap(short, other),
        swap(original, short),
        swap(original, AssetId(u64::MAX)),
        swap(original, original),
    ] {
        assert!(editor.execute(command).is_err());
        assert_eq!(editor.project(), &before);
        assert!(editor.can_redo());
    }
}

#[test]
fn converted_replacement_stages_and_commits_one_asset_without_creating_a_clip() {
    let (mut editor, track, expected_asset) = fixture();
    let before = editor.project().clone();
    let clip = before.track(track).unwrap().clips()[0].id();
    let import = |frames| {
        Command::from(crate::ClipCommand::ImportAudioClipReplacement {
            clip,
            event: None,
            expected_asset,
            path: "replacement.wav".into(),
            source_sample_rate: 24_000,
            source_frames: frames,
            playback_frames: frames * 2,
            conversion_version: crate::SINC_CONVERSION_V2,
        })
    };
    let revision = editor.history_revision();
    let preview = editor.stage_preview(import(64)).unwrap();
    assert_eq!(preview.track(track).unwrap().clips().len(), 1);
    let asset = preview.clip(clip).unwrap().asset();
    assert_ne!(asset, expected_asset);
    assert_eq!(preview.assets().count(), before.assets().count() + 1);
    assert!(editor.execute(import(49)).is_err());
    assert_eq!(editor.project(), &before);
    assert_eq!(editor.history_revision(), revision);
    assert_eq!(editor.execute(import(64)).unwrap(), Created::Asset(asset));
    assert_eq!(editor.project(), preview.as_ref());
    assert!(editor.undo());
    let mut undone = editor.project().snapshot();
    undone.next_id = before.snapshot().next_id;
    assert_eq!(undone, before.snapshot());
    assert!(editor.redo());
    assert_eq!(editor.project(), preview.as_ref());
}

#[test]
fn replace_selected_event_preserves_sibling_and_history() {
    use crate::{AudioEventEdit, ClipCommand};
    let (mut editor, track, original) = fixture();
    let clip = editor.project().track(track).unwrap().clips()[0].id();
    editor
        .execute(
            ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Split { at: 40 },
            }
            .into(),
        )
        .unwrap();
    let event = editor.project().clip(clip).unwrap().audio_events().events[1].id;
    for frames in [150, 25] {
        let before = editor.project().clone();
        let command = Command::from(ClipCommand::ImportAudioClipReplacement {
            clip,
            event: Some(crate::AudioEventSampleTarget::Replace(event)),
            expected_asset: original,
            path: "kick.wav".into(),
            source_sample_rate: before.sample_rate(),
            source_frames: frames,
            playback_frames: frames,
            conversion_version: crate::IDENTITY_CONVERSION,
        });
        let preview = editor.stage_preview(command.clone()).unwrap();
        assert_eq!(editor.project(), &before);
        let Created::Asset(asset) = editor.execute(command).unwrap() else {
            panic!()
        };
        assert_eq!(editor.project(), preview.as_ref());
        let next = editor.project().clip(clip).unwrap().audio_events();
        let [first, second] = next.events.as_slice() else {
            panic!()
        };
        assert_eq!(
            next.retained_source(first.source).unwrap().clip.asset(),
            original
        );
        assert_eq!(
            next.retained_source(second.source).unwrap().clip.asset(),
            asset
        );
        assert_eq!(
            (
                first.end,
                second.start,
                second.source_start,
                second.length()
            ),
            (40, 40, 0, frames.min(60))
        );
        assert_eq!(
            Project::from_snapshot(preview.snapshot()).unwrap(),
            *preview
        );
        assert!(editor.undo());
        let mut undone = editor.project().snapshot();
        assert_eq!(undone.next_id, preview.snapshot().next_id);
        undone.next_id = before.snapshot().next_id;
        assert_eq!(undone, before.snapshot());
    }
}

#[test]
fn sample_drop_carves_only_its_span_and_imports_one_independent_root() {
    let (mut editor, track, expected_asset) = fixture();
    let before = editor.project().clone();
    let original = &before.track(track).unwrap().clips()[0];
    let clip = original.id();
    let drop = Command::from(crate::ClipCommand::ImportAudioClipReplacement {
        clip,
        event: Some(crate::AudioEventSampleTarget::Place { start: 30 }),
        expected_asset,
        path: "dropped.wav".into(),
        source_sample_rate: 24_000,
        source_frames: 10,
        playback_frames: 20,
        conversion_version: crate::SINC_CONVERSION_V2,
    });
    let candidate = editor.stage_preview(drop.clone()).unwrap();
    assert_eq!(editor.project(), &before);
    let Created::Asset(asset) = editor.execute(drop).unwrap() else {
        panic!("missing imported asset")
    };
    let placed = editor.project().clip(clip).unwrap();
    let events = placed.audio_events();
    assert_eq!(
        events
            .events
            .iter()
            .map(|e| (
                e.start,
                e.end,
                e.source_start,
                events.retained_source(e.source).unwrap().clip.asset()
            ))
            .collect::<Vec<_>>(),
        [
            (0, 30, 0, expected_asset),
            (30, 50, 0, asset),
            (50, 100, 50, expected_asset)
        ]
    );
    assert_eq!((placed.start(), placed.duration()), (0, 100));
    assert_eq!(editor.project().track(track).unwrap().clips().len(), 1);
    assert_eq!(editor.project(), candidate.as_ref());
    assert!(editor.undo());
    assert_eq!(editor.project().clip(clip), Some(original));
    assert!(editor.project().asset(asset).is_none());
    assert!(editor.redo());
    assert_eq!(editor.project(), candidate.as_ref());
}

#[test]
fn sample_drop_extends_the_event_timeline_without_moving_a_looped_clip() {
    use crate::{AudioEventSampleTarget, AudioViewResizeOperation, ClipCommand};
    let (mut editor, track, asset) = fixture();
    let clip = editor.project().track(track).unwrap().clips()[0].id();
    editor
        .execute(Command::from(ClipCommand::ResizeAudioClipView {
            clip,
            operation: AudioViewResizeOperation::ScopeRange {
                start: 20,
                end: 90,
                looping: true,
            },
        }))
        .unwrap();
    let before = editor.project().clone();
    let old = before.clip(clip).unwrap();
    let request = |start| {
        Command::from(ClipCommand::ReplaceAudioClipAsset {
            clip,
            event: Some(AudioEventSampleTarget::Place { start }),
            expected_asset: asset,
            asset,
        })
    };
    for start in [i64::MAX, i64::MIN] {
        assert!(editor.execute(request(start)).is_err());
        assert_eq!(editor.project(), &before);
    }
    editor.execute(request(-110)).unwrap();
    editor.execute(request(250)).unwrap();
    let placed = editor.project().clip(clip).unwrap();
    let root = placed.audio_event_root();
    assert_eq!((root.view_start, root.view_end), (130, 200));
    assert_eq!(
        (placed.start(), placed.duration()),
        (old.start(), old.duration())
    );
    assert_eq!(root.placement, old.audio_event_root().placement);
    assert_eq!(root.domain.clock.length(), 350);
    let list = placed.audio_events();
    assert_eq!(
        list.events
            .iter()
            .map(|e| (e.start, e.end))
            .collect::<Vec<_>>(),
        [(0, 100), (110, 210), (250, 350)]
    );
    assert_eq!(editor.project().assets().count(), 1);
    assert_eq!(
        Project::from_snapshot(editor.project().snapshot()).unwrap(),
        *editor.project()
    );
}

#[test]
fn group_import_creates_an_ordinary_child_in_one_warp_and_history_transaction() {
    let (mut editor, track, asset) = fixture();
    let Created::Track(group) = editor
        .execute(
            crate::TrackCommand::GroupTracks {
                tracks: crate::TrackSelectionIds::new(&[track]).unwrap(),
                name: "kit".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("group")
    };
    let before = content(editor.project());
    for command in [
        new_import(group, 512, "01_hat.wav", 100, true),
        reuse(
            asset,
            ExistingAudioPlacement::Clip {
                track: group,
                start: 512,
                overwrite: true,
            },
        ),
    ] {
        let (created, ()) = editor
            .execute_audio_imports_with_track_gain_prepared(
                vec![command.with_auto_group_color(true)],
                AudioImportWarp::Beats,
                Some(0.45),
                |_, _| Ok::<_, Invalid>(()),
            )
            .unwrap();
        let (child, _, id) = imported(&created[0]);
        let row = editor.project().track(child).unwrap();
        assert_eq!(row.parent_group(), Some(group));
        assert_eq!(row.gain(), 0.45);
        assert_eq!(row.color(), editor.project().track(group).unwrap().color());
        assert_eq!(row.clips()[0].id(), id);
        assert_eq!(row.clips()[0].start(), 512);
        assert!(editor.project().track(group).unwrap().clips().is_empty());
        let after = content(editor.project());
        assert!(editor.undo());
        assert_eq!(content(editor.project()), before);
        assert!(editor.redo());
        assert_eq!(content(editor.project()), after);
        assert!(editor.undo());
    }
    assert!(
        imports(
            &mut editor,
            vec![new_import(group, u64::MAX, "bad.wav", 100, true)],
            AudioImportWarp::Off
        )
        .is_err()
    );
    assert_eq!(content(editor.project()), before);
}
