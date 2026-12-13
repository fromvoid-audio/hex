//! Atomic Arrangement audio clip silence removal.
//!
//! Replaces each targeted Arrangement audio clip with zero or more disjoint,
//! strictly ordered sub-intervals sliced through the canonical fade-preserving
//! clip splitter. No audio decoding or threshold scanning lives in `hex-project`;
//! callers pass validated absolute timeline keep-ranges computed off-thread.
use crate::{ClipId, Created, Invalid, MAX_CLIPS, Project};
use std::collections::{BTreeMap, BTreeSet};

/// Absolute half-open timeline intervals `[start, end)` to keep for one
/// Arrangement audio clip. An empty `keep` list deletes the clip completely;
/// a single interval matching the full clip leaves it unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipSilencePlan {
    pub clip: ClipId,
    pub keep: Vec<(u64, u64)>,
}

pub(crate) fn apply(
    project: &mut Project,
    plans: Vec<ClipSilencePlan>,
    fade_ms: Option<u16>,
) -> Result<Created, Invalid> {
    if plans.is_empty() || plans.len() > MAX_CLIPS {
        return Err(Invalid(
            "remove silence requires a bounded arrangement audio clip selection",
        ));
    }

    let fade = fade_ms
        .map(|ms| crate::clip_fade_split::milliseconds_to_frames(ms, project.sample_rate()))
        .transpose()?;
    let mut unique_ids = BTreeSet::new();
    let mut plan_map = BTreeMap::new();
    for plan in plans {
        if !unique_ids.insert(plan.clip) {
            return Err(Invalid("remove silence selection contains duplicate clips"));
        }
        plan_map.insert(plan.clip, plan.keep);
    }

    let total_existing_clips: usize = project
        .tracks
        .iter()
        .map(|track| track.clips().len() + track.midi_clips().len())
        .sum();

    let mut found = 0usize;
    let mut removed_count = 0usize;
    let mut added_count = 0usize;
    let mut any_change = false;
    let mut affected_tracks = Vec::new();

    for (track_index, track) in project.tracks.iter().enumerate() {
        let mut track_touched = false;
        for clip in track.clips() {
            let Some(keep) = plan_map.get(&clip.id) else {
                continue;
            };
            found += 1;
            let clip_start = clip.start;
            let clip_end = clip
                .start
                .checked_add(clip.duration)
                .ok_or(Invalid("audio clip timeline end overflow"))?;

            if keep.len() > MAX_CLIPS {
                return Err(Invalid("clip limit reached"));
            }
            let mut prev_end: Option<u64> = None;
            for &(start, end) in keep {
                if start >= end || start < clip_start || end > clip_end {
                    return Err(Invalid(
                        "remove silence interval must be contained within the clip",
                    ));
                }
                if prev_end.is_some_and(|prev| start <= prev) {
                    return Err(Invalid(
                        "remove silence intervals must be strictly ordered and disjoint",
                    ));
                }
                prev_end = Some(end);
            }

            let unchanged = keep.len() == 1 && keep[0] == (clip_start, clip_end);
            if !unchanged {
                any_change = true;
                track_touched = true;
                if keep.is_empty() {
                    removed_count += 1;
                } else {
                    added_count = added_count
                        .checked_add(keep.len() - 1)
                        .ok_or(Invalid("clip count overflow"))?;
                }
            }
        }
        if track_touched {
            affected_tracks.push(track_index);
        }
    }

    if found != plan_map.len() {
        return Err(Invalid("selected arrangement audio clip no longer exists"));
    }

    let final_total = total_existing_clips
        .checked_sub(removed_count)
        .and_then(|base| base.checked_add(added_count))
        .ok_or(Invalid("clip count overflow"))?;
    if final_total > MAX_CLIPS {
        return Err(Invalid("clip limit reached"));
    }

    if !any_change {
        return Ok(Created::None);
    }

    let tempo = project.tempo_map().clone();
    let mut candidate = project.clone();

    for track_index in affected_tracks {
        let original_clips = candidate.tracks[track_index].clips().to_vec();
        let mut next_clips = Vec::new();
        let estimated_len = original_clips
            .iter()
            .map(|clip| plan_map.get(&clip.id).map_or(1, Vec::len))
            .sum();
        next_clips
            .try_reserve_exact(estimated_len)
            .map_err(|_| Invalid("could not reserve clip storage"))?;

        for original in &original_clips {
            let Some(keep) = plan_map.get(&original.id) else {
                next_clips.push(original.clone());
                continue;
            };
            let clip_start = original.start;
            let clip_end = original
                .start
                .checked_add(original.duration)
                .ok_or(Invalid("audio clip timeline end overflow"))?;
            if keep.is_empty() {
                continue;
            }
            if keep.len() == 1 && keep[0] == (clip_start, clip_end) {
                next_clips.push(original.clone());
                continue;
            }
            for (index, &(seg_start, seg_end)) in keep.iter().enumerate() {
                let target_id = if index == 0 {
                    original.id
                } else {
                    ClipId(candidate.allocate_id()?)
                };
                let mut part = if seg_start > clip_start {
                    crate::clip_fade_split::split(original, seg_start, target_id, &tempo)?.1
                } else {
                    let mut copy = original.clone();
                    copy.id = target_id;
                    copy
                };
                if seg_end < clip_end {
                    part = crate::clip_fade_split::split(&part, seg_end, target_id, &tempo)?.0;
                }
                if let Some(frames) = fade {
                    part = crate::clip_fade_split::fade_cut_edges(
                        part,
                        seg_start > clip_start,
                        seg_end < clip_end,
                        frames,
                        &tempo,
                    )?;
                }
                next_clips.push(part);
            }
        }

        let track_id = candidate.tracks[track_index].id;
        *candidate.audio_clips_mut(track_id)? = next_clips;
    }

    crate::clip_alias_commands::prune(&mut candidate);
    candidate.validate_track_hierarchy()?;
    *project = candidate;
    Ok(Created::None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipCommand, Command, Editor, TrackCommand, TrackId};
    use std::path::PathBuf;

    fn audio_fixture() -> (Editor, TrackId, crate::AssetId) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(TrackCommand::AddTrack {
                name: "audio".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Asset(asset) = editor
            .execute(Command::from(ClipCommand::AddAsset {
                path: PathBuf::from("stem.wav"),
                sample_rate: 48_000,
                frames: 480_000,
            }))
            .unwrap()
        else {
            panic!("asset")
        };
        (editor, track, asset)
    }

    #[test]
    fn removes_silent_clips_splits_audible_segments_and_roundtrips_undo_redo() {
        let (mut editor, track, asset) = audio_fixture();
        let Created::Clip(silent_clip) = editor
            .execute(Command::from(ClipCommand::PlaceClip {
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
            panic!("clip")
        };
        let Created::Clip(gapped_clip) = editor
            .execute(Command::from(ClipCommand::PlaceClip {
                track,
                asset,
                start: 48_000,
                duration: 96_000,
                source_offset: 48_000,
                source_length: 96_000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        let Created::Clip(untouched_clip) = editor
            .execute(Command::from(ClipCommand::PlaceClip {
                track,
                asset,
                start: 144_000,
                duration: 24_000,
                source_offset: 144_000,
                source_length: 24_000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("clip")
        };

        let before = editor.project().snapshot();
        editor
            .execute(Command::from(ClipCommand::RemoveClipSilence {
                fade_ms: None,
                clips: vec![
                    ClipSilencePlan {
                        clip: silent_clip,
                        keep: vec![],
                    },
                    ClipSilencePlan {
                        clip: gapped_clip,
                        keep: vec![(52_000, 80_000), (110_000, 140_000)],
                    },
                    ClipSilencePlan {
                        clip: untouched_clip,
                        keep: vec![(144_000, 168_000)],
                    },
                ],
            }))
            .unwrap();

        let clips = editor.project().track(track).unwrap().clips();
        assert_eq!(clips.len(), 3);
        assert_eq!(clips[0].id(), gapped_clip);
        assert_eq!(clips[0].start(), 52_000);
        assert_eq!(clips[0].duration(), 28_000);
        assert_eq!(clips[0].source_offset(), 52_000);
        assert_eq!(clips[0].source_length(), 28_000);

        assert_ne!(clips[1].id(), gapped_clip);
        assert_eq!(clips[1].start(), 110_000);
        assert_eq!(clips[1].duration(), 30_000);
        assert_eq!(clips[1].source_offset(), 110_000);
        assert_eq!(clips[1].source_length(), 30_000);

        assert_eq!(clips[2].id(), untouched_clip);
        assert_eq!(clips[2].start(), 144_000);
        assert_eq!(clips[2].duration(), 24_000);

        let after = editor.project().snapshot();
        assert_eq!(
            Project::from_snapshot(after.clone()).unwrap(),
            *editor.project()
        );

        assert!(editor.undo());
        let mut undone = editor.project().snapshot();
        assert!(undone.next_id >= before.next_id);
        undone.next_id = before.next_id;
        assert_eq!(undone, before);
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), after);
    }

    #[test]
    fn new_fades_share_short_segments_and_leave_uncut_edges_untouched() {
        let (mut editor, track, asset) = audio_fixture();
        let Created::Clip(clip) = editor
            .execute(Command::from(ClipCommand::PlaceClip {
                track,
                asset,
                start: 0,
                duration: 4800,
                source_offset: 0,
                source_length: 4800,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        let command = |ms| {
            Command::from(ClipCommand::RemoveClipSilence {
                clips: vec![ClipSilencePlan {
                    clip,
                    keep: vec![(0, 1200), (1500, 1600), (3200, 4800)],
                }],
                fade_ms: Some(ms),
            })
        };
        let before = editor.project().snapshot();
        for invalid in [0, 101] {
            assert!(editor.execute(command(invalid)).is_err());
            assert_eq!(editor.project().snapshot(), before);
        }
        editor.execute(command(10)).unwrap();
        let clips = editor.project().track(track).unwrap().clips();
        let edges: Vec<_> = clips
            .iter()
            .map(|clip| {
                let fade = clip
                    .visible_corner_fade(editor.project().tempo_map())
                    .unwrap();
                (fade.fade_in(), fade.fade_out())
            })
            .collect();
        assert_eq!(edges, [(0, 480), (50, 50), (480, 0)]);
        let after = editor.project().snapshot();
        assert_eq!(
            Project::from_snapshot(after.clone()).unwrap(),
            *editor.project()
        );
        assert!(editor.undo());
        assert_eq!(editor.project().track(track).unwrap().clips().len(), 1);
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), after);
    }

    #[test]
    fn preserves_looped_reversed_and_alias_invariants() {
        let (mut editor, track, asset) = audio_fixture();
        let Created::Clip(clip) = editor
            .execute(Command::from(ClipCommand::PlaceClip {
                track,
                asset,
                start: 10_000,
                duration: 80_000,
                source_offset: 0,
                source_length: 40_000,
                looping: true,
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        editor
            .execute(Command::from(ClipCommand::ReverseClips(vec![clip])))
            .unwrap();
        let Created::Clips { first: alias, .. } = editor
            .execute(Command::from(ClipCommand::DuplicateAliasClips(vec![clip])))
            .unwrap()
        else {
            panic!("alias")
        };
        assert!(editor.project().clip_alias(clip).is_some());
        assert!(editor.project().clip_alias(alias).is_some());

        editor
            .execute(Command::from(ClipCommand::RemoveClipSilence {
                fade_ms: None,
                clips: vec![
                    ClipSilencePlan {
                        clip,
                        keep: vec![(20_000, 40_000), (60_000, 80_000)],
                    },
                    ClipSilencePlan {
                        clip: alias,
                        keep: vec![],
                    },
                ],
            }))
            .unwrap();

        let project = editor.project();
        let clips = project.track(track).unwrap().clips();
        assert_eq!(clips.len(), 2);
        assert_eq!((clips[0].start(), clips[0].duration()), (20_000, 20_000));
        assert_eq!((clips[1].start(), clips[1].duration()), (60_000, 20_000));
        assert!(project.clip_alias(alias).is_none());
        assert_eq!(
            Project::from_snapshot(project.snapshot()).unwrap(),
            *project
        );
    }

    #[test]
    fn rejects_malformed_plans_without_mutating_project() {
        let (mut editor, track, asset) = audio_fixture();
        let Created::Clip(clip) = editor
            .execute(Command::from(ClipCommand::PlaceClip {
                track,
                asset,
                start: 10_000,
                duration: 20_000,
                source_offset: 0,
                source_length: 20_000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        let before = editor.project().snapshot();

        let invalid_cases = vec![
            // Empty selection
            vec![],
            // Duplicate clip ID
            vec![
                ClipSilencePlan { clip, keep: vec![] },
                ClipSilencePlan { clip, keep: vec![] },
            ],
            // Missing clip ID
            vec![ClipSilencePlan {
                clip: ClipId(999_999),
                keep: vec![],
            }],
            // Inverted or empty range
            vec![ClipSilencePlan {
                clip,
                keep: vec![(15_000, 15_000)],
            }],
            // Out of bounds
            vec![ClipSilencePlan {
                clip,
                keep: vec![(9_999, 20_000)],
            }],
            vec![ClipSilencePlan {
                clip,
                keep: vec![(15_000, 30_001)],
            }],
            // Touching / overlapping / unsorted ranges
            vec![ClipSilencePlan {
                clip,
                keep: vec![(10_000, 15_000), (15_000, 20_000)],
            }],
            vec![ClipSilencePlan {
                clip,
                keep: vec![(20_000, 25_000), (10_000, 15_000)],
            }],
        ];

        for plans in invalid_cases {
            assert!(
                editor
                    .execute(Command::from(ClipCommand::RemoveClipSilence {
                        fade_ms: None,
                        clips: plans,
                    }))
                    .is_err()
            );
            assert_eq!(editor.project().snapshot(), before);
        }
    }

    #[test]
    fn enforces_max_clips_limit_before_mutation() {
        let (mut editor, track, asset) = audio_fixture();
        let Created::Clip(clip) = editor
            .execute(Command::from(ClipCommand::PlaceClip {
                track,
                asset,
                start: 0,
                duration: 480_000,
                source_offset: 0,
                source_length: 480_000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        let before = editor.project().snapshot();
        let too_many = (0..=MAX_CLIPS)
            .map(|i| {
                let s = (i as u64) * 2;
                (s, s + 1)
            })
            .collect();
        let err = editor
            .execute(Command::from(ClipCommand::RemoveClipSilence {
                fade_ms: None,
                clips: vec![ClipSilencePlan {
                    clip,
                    keep: too_many,
                }],
            }))
            .unwrap_err();
        assert_eq!(err, Invalid("clip limit reached"));
        assert_eq!(editor.project().snapshot(), before);
    }
}
