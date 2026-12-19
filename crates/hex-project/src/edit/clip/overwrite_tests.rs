//! Regression tests for clip-limit preservation during audio overwrites.
use crate::edit::{Command, Created, insert_track_before};
use crate::{Clip, ClipFade, MAX_CLIPS, Project};
use std::path::PathBuf;

#[test]
fn audio_overwrite_clip_limit_failure_preserves_candidate_exactly() {
    let mut project = Project::new(48_000).expect("project");
    let target = insert_track_before(&mut project, "target".into(), None).expect("target");
    let source = insert_track_before(&mut project, "source".into(), None).expect("source");
    let asset = project
        .add_prepared_asset(PathBuf::from("fixture.wav"), 48_000, 128, 128, 0)
        .expect("asset");
    let _victim = match project
        .apply(Command::from(crate::ClipCommand::PlaceClip {
            track: target,
            asset,
            start: 0,
            duration: 4_000,
            source_offset: 0,
            source_length: 10,
            looping: true,
        }))
        .expect("victim")
    {
        Created::Clip(clip) => clip,
        other => panic!("unexpected victim: {other:?}"),
    };
    let incoming = match project
        .apply(Command::from(crate::ClipCommand::PlaceClip {
            track: source,
            asset,
            start: 0,
            duration: 2,
            source_offset: 20,
            source_length: 2,
            looping: false,
        }))
        .expect("incoming")
    {
        Created::Clip(clip) => clip,
        other => panic!("unexpected incoming: {other:?}"),
    };
    let filler_count = MAX_CLIPS - 2;
    project
        .audio_clips_mut(target)
        .expect("target content")
        .try_reserve_exact(filler_count)
        .expect("filler capacity");
    for index in 0..filler_count {
        let id = crate::ClipId(project.allocate_id().expect("filler id"));
        let start = 5_000 + (index as u64 * 2);
        project
            .audio_clips_mut(target)
            .expect("target content")
            .push(Clip {
                active: true,
                name: "clip".into(),
                flavor: crate::ClipFlavor::default(),
                id,
                asset,
                start,
                duration: 1,
                source_offset: 0,
                source_length: 1,
                looping: false,
                source_phase: 0,
                fade: ClipFade::neutral(1).expect("neutral fade"),
                gain: crate::ClipGain::UNITY,
                edit: None,
            });
    }
    let before = project.clone();
    assert!(
        project
            .apply(Command::from(crate::ClipCommand::MoveClipWithOverwrite {
                clip: incoming,
                track: target,
                start: 2_000,
            }))
            .is_err()
    );
    assert_eq!(project, before);
}

#[test]
fn prepared_audio_overwrite_can_replace_fully_covered_clip_at_clip_limit() {
    let mut project = Project::new(48_000).expect("project");
    let target = insert_track_before(&mut project, "target".into(), None).expect("target");
    let asset = project
        .add_prepared_asset(PathBuf::from("fixture.wav"), 48_000, 128, 128, 0)
        .expect("asset");
    let victim = match project
        .apply(Command::from(crate::ClipCommand::PlaceClip {
            track: target,
            asset,
            start: 0,
            duration: 4,
            source_offset: 0,
            source_length: 4,
            looping: false,
        }))
        .expect("victim")
    {
        Created::Clip(clip) => clip,
        other => panic!("unexpected victim: {other:?}"),
    };
    let filler_count = MAX_CLIPS - 1;
    project
        .audio_clips_mut(target)
        .expect("target content")
        .try_reserve_exact(filler_count)
        .expect("filler capacity");
    for index in 0..filler_count {
        let id = crate::ClipId(project.allocate_id().expect("filler id"));
        let start = 1_000 + (index as u64 * 2);
        project
            .audio_clips_mut(target)
            .expect("target content")
            .push(Clip {
                active: true,
                name: "clip".into(),
                flavor: crate::ClipFlavor::default(),
                id,
                asset,
                start,
                duration: 1,
                source_offset: 0,
                source_length: 1,
                looping: false,
                source_phase: 0,
                fade: ClipFade::neutral(1).expect("neutral fade"),
                gain: crate::ClipGain::UNITY,
                edit: None,
            });
    }
    assert_eq!(
        project.track(target).expect("target").clips().len(),
        MAX_CLIPS
    );
    let created = project
        .apply(Command::from(
            crate::ClipCommand::ImportPreparedAudioClipWithOverwrite {
                track: target,
                start: 0,
                path: PathBuf::from("replacement.wav"),
                source_sample_rate: 48_000,
                source_frames: 4,
                playback_frames: 4,
                conversion_version: 0,
            },
        ))
        .expect("full-cover replacement at the clip limit");
    let Created::Imported { clip, .. } = created else {
        panic!("expected imported clip, got {created:?}");
    };
    let clips = project.track(target).expect("target").clips();
    assert_eq!(clips.len(), MAX_CLIPS);
    assert!(!clips.iter().any(|candidate| candidate.id() == victim));
    assert!(clips.iter().any(|candidate| candidate.id() == clip));
}
