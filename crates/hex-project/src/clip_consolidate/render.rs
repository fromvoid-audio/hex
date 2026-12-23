//! Explicit bounded render intent for groups whose outer processing cannot be
//! distributed through leaf events. Canonical planning/adoption performs no I/O;
//! Session owns the existing render/media transaction. Saved clip/asset formats
//! are unchanged and retained roots never become recursive.
use crate::{
    BounceFile, BounceTarget, BounceTrack, ClipId, Command, Created, Invalid, Project, TimeRange,
};
use std::collections::BTreeSet;
mod repeats;
use repeats::Consolidation;

impl Project {
    /// Resolve the legacy explicit rendered-group intent. Interactive grouping
    /// uses the canonical non-destructive edit path so its sources remain editable.
    /// This pure query never changes IDs.
    pub fn audio_group_render_target(
        &self,
        command: &Command,
    ) -> Result<Option<BounceTarget>, Invalid> {
        let (clips, range) = match command.as_clip() {
            Some(crate::ClipCommand::GroupClips(ids)) => (ids.clone(), None),
            Some(
                crate::ClipCommand::GroupTimeRange(range)
                | crate::ClipCommand::GroupTimeRangeOrCreate(range),
            ) => {
                range.validate_canonical_subset(self)?;
                let ids = self
                    .tracks()
                    .iter()
                    .filter(|t| range.tracks().contains(&t.id()))
                    .flat_map(|t| t.clips())
                    .filter(|c| {
                        c.start() < range.end()
                            && c.start()
                                .checked_add(c.duration())
                                .is_some_and(|end| end > range.start())
                    })
                    .map(|c| c.id())
                    .collect();
                (ids, Some(range.clone()))
            }
            _ => return Ok(None),
        };
        let requires_render = clips.iter().filter_map(|id| self.clip(*id)).any(|c| {
            c.has_retained_audio_roots()
                && c.audio_edit().is_some_and(|edit| {
                    edit.content_view.is_some()
                        || edit.placement.is_some()
                        || c.gain() != crate::ClipGain::UNITY
                        || !edit.domain.fade.is_neutral()
                })
        });
        if !requires_render {
            return Ok(None);
        }
        // An exact one-clip time selection already is one clip; preserve its
        // editable root rather than rendering an otherwise no-op grouping.
        if let (Some(range), [id]) = (&range, clips.as_slice())
            && let Some(c) = self.clip(*id)
            && range.tracks().len() == 1
            && c.start() == range.start()
            && c.duration() == range.end() - range.start()
        {
            return Ok(None);
        }
        plan(self, &clips, range.as_ref())?;
        Ok(Some(BounceTarget::AudioGroup { clips, range }))
    }
}

pub(crate) fn plan(
    project: &Project,
    clips: &[ClipId],
    range: Option<&TimeRange>,
) -> Result<BounceTrack, Invalid> {
    let minimum = if range.is_some() { 1 } else { 2 };
    if clips.len() < minimum || clips.len() > crate::MAX_CLIPS {
        return Err(Invalid("select at least two audio clips to group"));
    }
    let ids: BTreeSet<_> = clips.iter().copied().collect();
    if ids.len() != clips.len() {
        return Err(Invalid("clip grouping contains duplicate ids"));
    }
    let first = project
        .clip(clips[0])
        .ok_or(Invalid("selected audio clip no longer exists"))?;
    // Rendering a processed group cannot retain muted constituent sources.
    // Refuse rather than replace editable inactive material with silence.
    for id in clips {
        let clip = project
            .clip(*id)
            .ok_or(Invalid("selected audio clip no longer exists"))?;
        let events = clip.audio_events();
        if events.events.iter().any(|event| !event.active)
            || events.sources.iter().any(|source| {
                source
                    .clip
                    .audio_events()
                    .events
                    .iter()
                    .any(|event| !event.active)
            })
        {
            return Err(Invalid(
                "processed audio grouping cannot retain inactive events; keep the clips separate",
            ));
        }
    }
    let owner = project
        .tracks()
        .iter()
        .find(|t| t.clips().iter().any(|c| c.id() == first.id()))
        .ok_or(Invalid("selected audio track no longer exists"))?;
    let mut start = u64::MAX;
    let mut end = 0;
    for id in clips {
        let c = owner
            .clips()
            .iter()
            .find(|c| c.id() == *id)
            .ok_or(Invalid("group audio clips from one track"))?;
        if c.active() != first.active() {
            return Err(Invalid("grouped clips must have the same activation state"));
        }
        start = start.min(c.start());
        end = end.max(
            c.start()
                .checked_add(c.duration())
                .ok_or(Invalid("grouped audio end overflow"))?,
        );
    }
    if let Some(range) = range {
        range.validate_canonical_subset(project)?;
        if range.tracks() != [owner.id()] {
            return Err(Invalid(
                "rendered audio grouping supports one selected track",
            ));
        }
        start = range.start();
        end = range.end();
        if clips.iter().any(|id| {
            project.clip(*id).is_none_or(|c| {
                c.start() >= end
                    || c.start()
                        .checked_add(c.duration())
                        .is_none_or(|last| last <= start)
            })
        }) {
            return Err(Invalid("grouping selection no longer intersects its range"));
        }
    }
    if end
        .checked_sub(start)
        .is_none_or(|n| n == 0 || n > crate::MAX_ARRANGEMENT_BOUNCE_FRAMES)
    {
        return Err(Invalid(
            "audio grouping exceeds its finite render frame budget",
        ));
    }
    if owner.clips().iter().any(|c| {
        !ids.contains(&c.id())
            && c.start() < end
            && c.start()
                .checked_add(c.duration())
                .is_none_or(|last| last > start)
    }) {
        return Err(Invalid("unselected clips occupy the audio grouping span"));
    }
    if track_has_midi_in_span(project, owner, start, end)? {
        return Err(Invalid("audio and midi cannot share one grouped clip"));
    }
    Ok(BounceTrack {
        source: crate::BounceSource::Arrangement,
        track: owner.id(),
        start,
        end,
        clips: clips.to_vec(),
    })
}

fn track_has_midi_in_span(
    project: &Project,
    owner: &crate::Track,
    start: u64,
    end: u64,
) -> Result<bool, Invalid> {
    for c in owner.midi_clips() {
        let a = project.tempo_map().beat_to_frame(c.start())?;
        let b = project
            .tempo_map()
            .beat_to_frame(crate::BeatTime::from_raw(
                c.start()
                    .raw()
                    .checked_add(c.length().raw())
                    .ok_or(Invalid("midi clip end overflow"))?,
            ))?;
        if a < end && b > start {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Return only the WAV renders required by the selection. A fully
/// instanced selection commits with no new media.
pub(crate) fn plan_consolidate(
    project: &Project,
    clips: &[ClipId],
    range: Option<&TimeRange>,
) -> Result<Vec<BounceTrack>, Invalid> {
    Ok(consolidation_steps(project, clips, range)?
        .into_iter()
        .filter_map(|step| match step {
            Consolidation::Retain(..) => None,
            Consolidation::Render { item, .. } => Some(item),
        })
        .collect())
}

fn consolidation_steps(
    project: &Project,
    clips: &[ClipId],
    range: Option<&TimeRange>,
) -> Result<Vec<Consolidation>, Invalid> {
    if clips.is_empty() || clips.len() > crate::MAX_CLIPS {
        return Err(Invalid("select at least one audio clip to consolidate"));
    }
    let ids: BTreeSet<_> = clips.iter().copied().collect();
    if ids.len() != clips.len() {
        return Err(Invalid("consolidation selection contains duplicate ids"));
    }
    if let Some(range) = range {
        range.validate_canonical_subset(project)?;
        let start = range.start();
        let end = range.end();
        let range_tracks: BTreeSet<_> = range.tracks().iter().copied().collect();
        let mut planned = Vec::new();
        let mut matched = 0usize;
        for track in project.tracks() {
            if !range_tracks.contains(&track.id()) {
                continue;
            }
            let intersecting: Vec<_> = track
                .clips()
                .iter()
                .filter(|c| {
                    c.start() < end
                        && c.start()
                            .checked_add(c.duration())
                            .is_some_and(|last| last > start)
                })
                .collect();
            if intersecting.is_empty() {
                continue;
            }
            if track.is_frozen() {
                return Err(Invalid("unfreeze track before consolidating clips"));
            }
            if track_has_midi_in_span(project, track, start, end)? {
                return Err(Invalid(
                    "audio and midi cannot share one clip; select one kind",
                ));
            }
            for clip in &intersecting {
                if !ids.contains(&clip.id()) {
                    return Err(Invalid(
                        "consolidation range changed since selection was captured",
                    ));
                }
                matched += 1;
            }
            planned.push(Consolidation::plan(
                project,
                track.id(),
                start,
                end,
                intersecting,
            )?);
        }
        if matched != ids.len() || planned.is_empty() {
            return Err(Invalid(
                "consolidation selection no longer matches its range",
            ));
        }
        return Ok(planned);
    }

    let mut planned = Vec::new();
    let mut found = 0usize;
    for track in project.tracks() {
        let mut track_clips = Vec::new();
        let mut start = u64::MAX;
        let mut end = 0u64;
        for c in track.clips() {
            if ids.contains(&c.id()) {
                found += 1;
                start = start.min(c.start());
                end = end.max(
                    c.start()
                        .checked_add(c.duration())
                        .ok_or(Invalid("consolidated audio end overflow"))?,
                );
                track_clips.push(c);
            }
        }
        if track_clips.is_empty() {
            continue;
        }
        if track.is_frozen() {
            return Err(Invalid("unfreeze track before consolidating clips"));
        }
        if track.clips().iter().any(|c| {
            !ids.contains(&c.id())
                && c.start() < end
                && c.start()
                    .checked_add(c.duration())
                    .is_none_or(|last| last > start)
        }) {
            return Err(Invalid("unselected clips occupy the consolidation span"));
        }
        if track_has_midi_in_span(project, track, start, end)? {
            return Err(Invalid(
                "audio and midi cannot share one clip; select one kind",
            ));
        }
        planned.push(Consolidation::plan(
            project,
            track.id(),
            start,
            end,
            track_clips,
        )?);
    }
    if found != ids.len() || planned.is_empty() {
        return Err(Invalid("selected audio clip no longer exists"));
    }
    Ok(planned)
}

fn adopt_rendered_clip(
    project: &mut Project,
    item: BounceTrack,
    clear_through: Option<u64>,
    file: BounceFile,
    active: bool,
    mismatch_error: &'static str,
) -> Result<ClipId, Invalid> {
    if file.source != crate::BounceSource::Arrangement
        || file.track != item.track
        || file.start != item.start
        || file.frames != item.end - item.start
    {
        return Err(Invalid(mismatch_error));
    }
    let original = item
        .clips
        .iter()
        .filter_map(|id| project.clip(*id))
        .min_by_key(|c| (c.start(), c.id()))
        .ok_or(Invalid("audio consolidation source missing"))?
        .clone();
    if let Some(end) = clear_through {
        crate::clip_group::clear_rendered_range(project, item.track, item.start, end)?;
    } else {
        for id in item.clips {
            project.apply(Command::from(crate::ClipCommand::RemoveClip(id)))?;
        }
    }
    let Created::Imported { clip, .. } =
        project.apply(Command::from(crate::ClipCommand::ImportPreparedAudioClip {
            track: item.track,
            start: item.start,
            path: file.path,
            source_sample_rate: project.sample_rate(),
            source_frames: file.frames,
            playback_frames: file.frames,
            conversion_version: crate::IDENTITY_CONVERSION,
        }))?
    else {
        return Err(Invalid("rendered audio clip was not adopted"));
    };
    let result = project.clip_mut(clip)?;
    result.active = active;
    result.name = original.name;
    result.flavor = original.flavor;
    Ok(clip)
}

pub(crate) fn commit_consolidate(
    project: &mut Project,
    clips: &[ClipId],
    range: Option<&TimeRange>,
    files: Vec<BounceFile>,
) -> Result<Created, Invalid> {
    let plan = consolidation_steps(project, clips, range)?;
    if files.len()
        != plan
            .iter()
            .filter(|s| matches!(s, Consolidation::Render { .. }))
            .count()
    {
        return Err(Invalid("consolidation output count changed"));
    }
    let mut paths = BTreeSet::new();
    for file in &files {
        if !paths.insert(&file.path) {
            return Err(Invalid(
                "consolidation outputs must have distinct media paths",
            ));
        }
    }
    let mut first_clip = None;
    let mut last_clip = None;
    let mut files = files.into_iter();
    for step in plan {
        let clip = match step {
            Consolidation::Retain(track, clip) => {
                crate::clip_group::clear_rendered_range(
                    project,
                    track,
                    clip.start(),
                    clip.start() + clip.duration(),
                )?;
                let Created::Clip(id) = crate::clip_group::place_one(
                    project,
                    track,
                    crate::ClipGroupContent::Audio(clip),
                    true,
                )?
                else {
                    return Err(Invalid("audio loop was not adopted"));
                };
                id
            }
            Consolidation::Render {
                item,
                placement_end,
            } => {
                let file = files
                    .next()
                    .ok_or(Invalid("consolidation output missing"))?;
                let duration = placement_end - item.start;
                let active = item
                    .clips
                    .iter()
                    .filter_map(|id| project.clip(*id))
                    .any(crate::Clip::active);
                let repeat = item.end != placement_end;
                let id = adopt_rendered_clip(
                    project,
                    item,
                    range.map(|_| placement_end),
                    file,
                    active,
                    "consolidated render differs from its captured audio span",
                )?;
                if repeat {
                    let result = project.clip_mut(id)?;
                    result.duration = duration;
                    result.looping = true;
                    result.fade = crate::ClipFade::neutral(duration)?;
                }
                id
            }
        };
        first_clip.get_or_insert(clip);
        last_clip = Some(clip);
    }
    match (first_clip, last_clip) {
        (Some(first), Some(last)) if first == last => Ok(Created::Clip(first)),
        (Some(first), Some(last)) => Ok(Created::Clips { first, last }),
        _ => Err(Invalid("consolidated render was not adopted")),
    }
}

pub(crate) fn commit(
    project: &mut Project,
    clips: &[ClipId],
    range: Option<&TimeRange>,
    files: Vec<BounceFile>,
) -> Result<Created, Invalid> {
    let item = plan(project, clips, range)?;
    let [file] = files.as_slice() else {
        return Err(Invalid("audio grouping requires one rendered output"));
    };
    let active = item
        .clips
        .iter()
        .filter_map(|id| project.clip(*id))
        .min_by_key(|c| (c.start(), c.id()))
        .ok_or(Invalid("audio grouping source missing"))?
        .active;
    let clear_through = range.map(|_| item.end);
    let clip = adopt_rendered_clip(
        project,
        item,
        clear_through,
        file.clone(),
        active,
        "grouped render differs from its captured audio span",
    )?;
    Ok(Created::Clip(clip))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BeatTime, BounceAdoption, BounceSource, ClipCommand, Command, Created, Editor,
        IDENTITY_CONVERSION, MidiCommand, TrackCommand,
    };

    fn audio_clip(editor: &mut Editor, track: crate::TrackId, start: u64, duration: u64) -> ClipId {
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(ClipCommand::ImportPreparedAudioClip {
                track,
                start,
                path: format!("src-{start}-{duration}.wav").into(),
                source_sample_rate: 48_000,
                source_frames: duration,
                playback_frames: duration,
                conversion_version: IDENTITY_CONVERSION,
            }))
            .unwrap()
        else {
            panic!("imported audio clip")
        };
        clip
    }

    #[test]
    fn consolidate_long_repeats_reuses_audio_and_preserves_partial_range() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(TrackCommand::AddTrack {
                name: "loop".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let first = audio_clip(&mut editor, track, 0, 100);
        let asset = editor.project().clip(first).unwrap().asset();
        let end = crate::MAX_ARRANGEMENT_BOUNCE_FRAMES + 100;
        editor
            .execute(Command::from(ClipCommand::ResizeAudioClipView {
                clip: first,
                operation: crate::AudioViewResizeOperation::RepeatOuterEnd { project_frame: end },
            }))
            .unwrap();
        let Created::Clip(second) = editor
            .execute(Command::from(ClipCommand::DuplicateClip(first)))
            .unwrap()
        else {
            panic!("copy")
        };
        for range in [
            None,
            Some(TimeRange::new(vec![track], 1_525, 2 * end - 1_517).unwrap()),
        ] {
            let (start, stop) = range
                .as_ref()
                .map_or((0, 2 * end), |r| (r.start(), r.end()));
            let target = BounceTarget::Consolidate {
                clips: vec![second, first],
                range,
            };
            assert!(
                editor
                    .project()
                    .plan_arrangement_bounce(&target, true)
                    .unwrap()
                    .is_empty()
            );
            let Created::Clip(id) = editor
                .execute(Command::from(ClipCommand::CommitArrangementBounce {
                    target,
                    in_place: true,
                    adoption: BounceAdoption::NewTracks,
                    files: vec![],
                }))
                .unwrap()
            else {
                panic!("consolidated")
            };
            let merged = editor.project().clip(id).unwrap();
            assert_eq!(merged.asset(), asset);
            assert!(merged.repeats());
            assert_eq!((merged.start(), merged.duration()), (start, stop - start));
            let view =
                crate::AudioViewProjection::new(merged, editor.project().tempo_map()).unwrap();
            assert_eq!(view.repeat_period(), 100);
            assert_eq!(
                view.occurrence(0).unwrap().root_start,
                start % view.repeat_period()
            );
            assert_eq!(
                editor.project().track(track).unwrap().clips().len(),
                if start == 0 { 1 } else { 3 }
            );
            assert!(editor.undo());
        }
        // The file list only covers tracks which need a render.
        let Created::Track(other) = editor
            .execute(Command::from(TrackCommand::AddTrack {
                name: "other".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let single = audio_clip(&mut editor, other, 0, 123);
        let target = BounceTarget::Consolidate {
            clips: vec![first, second, single],
            range: None,
        };
        let plan = editor
            .project()
            .plan_arrangement_bounce(&target, true)
            .unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].track, other);
        let Created::Clips {
            first: retained,
            last: rendered,
        } = editor
            .execute(Command::from(ClipCommand::CommitArrangementBounce {
                target,
                in_place: true,
                adoption: BounceAdoption::NewTracks,
                files: vec![BounceFile {
                    source: BounceSource::Arrangement,
                    track: other,
                    start: 0,
                    frames: 123,
                    path: "rendered.wav".into(),
                }],
            }))
            .unwrap()
        else {
            panic!("mixed consolidation")
        };
        assert_eq!(editor.project().clip(retained).unwrap().asset(), asset);
        assert_ne!(editor.project().clip(rendered).unwrap().asset(), asset);
    }

    #[test]
    fn consolidate_plans_and_commits_single_multi_range_and_rejects_invalid() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(t1) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "a".into() }))
            .unwrap()
        else {
            panic!("t1")
        };
        let Created::Track(t2) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "b".into() }))
            .unwrap()
        else {
            panic!("t2")
        };
        let a = audio_clip(&mut editor, t1, 0, 100);
        let b = audio_clip(&mut editor, t1, 150, 100);
        let c = audio_clip(&mut editor, t1, 300, 100);
        let d = audio_clip(&mut editor, t2, 0, 200);

        // Non-in-place, empty, duplicate, and unselected gap overlap are rejected.
        assert!(
            editor
                .project()
                .plan_arrangement_bounce(
                    &BounceTarget::Consolidate {
                        clips: vec![a],
                        range: None,
                    },
                    false,
                )
                .is_err()
        );
        assert!(
            editor
                .project()
                .plan_arrangement_bounce(
                    &BounceTarget::Consolidate {
                        clips: Vec::new(),
                        range: None,
                    },
                    true,
                )
                .is_err()
        );
        assert!(
            editor
                .project()
                .plan_arrangement_bounce(
                    &BounceTarget::Consolidate {
                        clips: vec![a, a],
                        range: None,
                    },
                    true,
                )
                .is_err()
        );
        assert!(
            editor
                .project()
                .plan_arrangement_bounce(
                    &BounceTarget::Consolidate {
                        clips: vec![a, c],
                        range: None,
                    },
                    true,
                )
                .is_err()
        );

        // Single-clip consolidation succeeds and replaces in place.
        let single_target = BounceTarget::Consolidate {
            clips: vec![a],
            range: None,
        };
        let single_plan = editor
            .project()
            .plan_arrangement_bounce(&single_target, true)
            .unwrap();
        assert_eq!(single_plan.len(), 1);
        assert_eq!((single_plan[0].start, single_plan[0].end), (0, 100));

        // Mixed active + inactive clips on one track consolidate into one active clip.
        editor
            .execute(Command::from(ClipCommand::SetClipActive {
                clip: b,
                active: false,
            }))
            .unwrap();
        let multi_target = BounceTarget::Consolidate {
            clips: vec![a, b, d],
            range: None,
        };
        let multi_plan = editor
            .project()
            .plan_arrangement_bounce(&multi_target, true)
            .unwrap();
        assert_eq!(multi_plan.len(), 2);
        assert_eq!(
            (multi_plan[0].track, multi_plan[0].start, multi_plan[0].end),
            (t1, 0, 250)
        );
        assert_eq!(
            (multi_plan[1].track, multi_plan[1].start, multi_plan[1].end),
            (t2, 0, 200)
        );
        let created = editor
            .execute(Command::from(ClipCommand::CommitArrangementBounce {
                target: multi_target,
                in_place: true,
                adoption: BounceAdoption::NewTracks,
                files: vec![
                    BounceFile {
                        source: BounceSource::Arrangement,
                        track: t1,
                        start: 0,
                        frames: 250,
                        path: "consolidate-t1.wav".into(),
                    },
                    BounceFile {
                        source: BounceSource::Arrangement,
                        track: t2,
                        start: 0,
                        frames: 200,
                        path: "consolidate-t2.wav".into(),
                    },
                ],
            }))
            .unwrap();
        assert!(matches!(created, Created::Clips { .. }));
        let t1_clips = editor.project().track(t1).unwrap().clips();
        assert_eq!(t1_clips.len(), 2);
        let consolidated_t1 = t1_clips.iter().find(|clip| clip.start() == 0).unwrap();
        let consolidated_t1_id = consolidated_t1.id();
        assert_eq!(consolidated_t1.duration(), 250);
        assert!(consolidated_t1.active());
        assert!(!consolidated_t1.has_retained_audio_roots());
        assert!(editor.project().clip(a).is_none());
        assert!(editor.project().clip(b).is_none());
        assert!(editor.project().clip(c).is_some());

        // Mixed audio + MIDI overlap on the same track is rejected.
        editor
            .execute(Command::from(MidiCommand::PlaceMidiClip {
                track: t1,
                start: BeatTime::ZERO,
                length: BeatTime::ONE,
            }))
            .unwrap();
        let range = TimeRange::new(vec![t1], 0, 250).unwrap();
        assert!(
            editor
                .project()
                .plan_arrangement_bounce(
                    &BounceTarget::Consolidate {
                        clips: vec![consolidated_t1_id],
                        range: Some(range),
                    },
                    true,
                )
                .is_err()
        );
    }
}
