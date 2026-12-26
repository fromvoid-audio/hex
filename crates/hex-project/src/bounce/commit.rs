//! Atomic adoption of planned bounce outputs into project history.
use super::*;
use std::collections::BTreeSet;

pub(crate) fn commit(
    project: &mut Project,
    target: BounceTarget,
    in_place: bool,
    adoption: crate::BounceAdoption,
    files: Vec<BounceFile>,
) -> Result<Created, Invalid> {
    project.validate_bounce_adoption(&target, in_place, adoption)?;
    if let BounceTarget::ConsoleScene {
        section, before, ..
    } = &target
    {
        let plan = project.plan_arrangement_bounce(&target, in_place)?;
        let mut paths = BTreeSet::new();
        if files.len() != plan.len()
            || plan.iter().zip(&files).any(|(item, file)| {
                file.track != item.track
                    || file.source != item.source
                    || file.start != item.start
                    || file.frames != item.end - item.start
                    || !paths.insert(&file.path)
            })
        {
            return Err(Invalid("scene playback media differs from plan"));
        }
        return crate::session::scene_capture::publish_timeline(project, *section, *before, files);
    }
    if let BounceTarget::AudioGroup { clips, range } = &target {
        if !in_place {
            return Err(Invalid("audio grouping replaces its selected clips"));
        }
        return crate::clip_consolidate::render::commit(project, clips, range.as_ref(), files);
    }
    if let BounceTarget::Consolidate { clips, range } = &target {
        if !in_place {
            return Err(Invalid("consolidate replaces its selected clips in place"));
        }
        return crate::clip_consolidate::render::commit_consolidate(
            project,
            clips,
            range.as_ref(),
            files,
        );
    }
    let target = match target {
        BounceTarget::MergedTracks(ids) => {
            let (merged, group) = project.with_merged_tracks(&ids)?;
            *project = merged;
            BounceTarget::Track(group)
        }
        target => target,
    };
    let plan = project.plan_arrangement_bounce(&target, in_place)?;
    commit_planned(project, target, in_place, adoption, files, plan)
}

/// Adopt one already validated, current-project plan into a private candidate.
/// The caller owns atomic commit and must discard the candidate on refusal.
pub(super) fn commit_planned(
    project: &mut Project,
    target: BounceTarget,
    in_place: bool,
    adoption: crate::BounceAdoption,
    files: Vec<BounceFile>,
    plan: Vec<BounceTrack>,
) -> Result<Created, Invalid> {
    if files.len() != plan.len() {
        return Err(Invalid("bounce output count changed"));
    }
    let mut paths = std::collections::BTreeSet::new();
    for file in &files {
        if !paths.insert(&file.path) {
            return Err(Invalid("bounce outputs must have distinct media paths"));
        }
    }
    let placements = match adoption {
        BounceAdoption::Drop(drop) => Some(drop_placements(project, &plan, drop)?),
        BounceAdoption::NewTracks | BounceAdoption::NewTracksMutingSources => None,
    };
    let mut first = None;
    let mut last = None;
    let print_mixers = match &target {
        BounceTarget::MergeInto { source, target } => project
            .plan_merge_into_bounce(source, *target)?
            .prints_mixers(),
        _ => false,
    };
    let merged_target_clips: BTreeSet<ClipId> = if target.is_merge_into() {
        plan.iter()
            .filter(|item| item.source == BounceSource::Arrangement)
            .flat_map(|item| item.clips.iter().copied())
            .collect()
    } else {
        BTreeSet::new()
    };
    let (whole_track_ids, clear_only_clips) = if target.is_whole_track() {
        whole_track_adoption_targets(project, &target, &plan)
    } else {
        (Vec::new(), Vec::new())
    };
    for clip in clear_only_clips {
        project.apply(if project.midi_clip(clip).is_some() {
            Command::from(crate::MidiCommand::RemoveMidiClip(clip))
        } else {
            Command::from(crate::ClipCommand::RemoveClip(clip))
        })?;
    }
    for (index, (item, file)) in plan.into_iter().zip(files).enumerate() {
        if file.source != item.source
            || file.track != item.track
            || file.start != item.start
            || file.frames == 0
            || file.frames > MAX_ARRANGEMENT_BOUNCE_FRAMES
            || file.start.checked_add(file.frames).is_none()
            || match target {
                BounceTarget::Range(_)
                | BounceTarget::MergedRange { .. }
                | BounceTarget::PasteClipboard {
                    source: BouncePasteSource::Range(_),
                    ..
                } => file.frames != item.end - item.start,
                BounceTarget::Clips(_)
                | BounceTarget::Track(_)
                | BounceTarget::Tracks(_)
                | BounceTarget::MergeInto { .. }
                | BounceTarget::PasteClipboard {
                    source: BouncePasteSource::Clips(_),
                    ..
                } => file.frames < item.end - item.start,
                BounceTarget::AudioGroup { .. }
                | BounceTarget::ConsoleScene { .. }
                | BounceTarget::Consolidate { .. }
                | BounceTarget::MergedTracks(_) => true,
            }
        {
            return Err(Invalid("bounce output differs from captured interval"));
        }
        if matches!(item.source, BounceSource::Console { .. }) {
            let matches_target = match &target {
                BounceTarget::Track(id) => *id == item.track,
                BounceTarget::Tracks(ids) => ids.contains(&item.track),
                BounceTarget::MergeInto { target: id, .. } => *id == item.track,
                _ => false,
            };
            if !in_place || !matches_target {
                return Err(Invalid(
                    "console bounce requires complete in-place track intent",
                ));
            }
            let clip = console::adopt(project, &item, file)?;
            first.get_or_insert(clip);
            last = Some(clip);
            continue;
        }
        let original = project
            .track(item.track)
            .ok_or(Invalid("bounce track changed"))?
            .clone();
        if in_place && target.includes_tails() && !target.is_merge_into() {
            let output_end = file
                .start
                .checked_add(file.frames)
                .ok_or(Invalid("bounce end overflows"))?;
            let overlaps = original.clips().iter().any(|c| {
                !item.clips.contains(&c.id())
                    && c.start() < output_end
                    && c.start()
                        .checked_add(c.duration())
                        .is_none_or(|end| end > file.start)
            }) || original.midi_clips().iter().any(|c| {
                !item.clips.contains(&c.id())
                    && midi_frames(project, c)
                        .map_or(true, |(s, e)| s < output_end && e > file.start)
            });
            if overlaps {
                return Err(Invalid(
                    "bounce tail overlaps unselected material · use b to bounce to a new track",
                ));
            }
        }
        let span = item.end - item.start;
        let (destination, start) = if matches!(target, BounceTarget::PasteClipboard { .. }) {
            let track = item.track;
            let start = item.start;
            project.apply(Command::from(
                crate::AutomationCommand::WithLockedAutomation(Box::new(Command::from(
                    crate::ClipCommand::DeleteTimeRange {
                        range: TimeRange::new(vec![track], start, start + span)?,
                    },
                ))),
            ))?;
            (track, start)
        } else if let Some(placements) = &placements {
            let (track, start) = placements[index];
            project.apply(Command::from(
                crate::AutomationCommand::WithLockedAutomation(Box::new(Command::from(
                    crate::ClipCommand::DeleteTimeRange {
                        range: TimeRange::new(vec![track], start, start + span)?,
                    },
                ))),
            ))?;
            (track, start)
        } else if in_place && original.is_group() {
            (collapse_group_in_place(project, item.track)?, file.start)
        } else if in_place {
            match &target {
                BounceTarget::Clips(_)
                | BounceTarget::Track(_)
                | BounceTarget::Tracks(_)
                | BounceTarget::MergeInto { .. } => {
                    for clip in &item.clips {
                        project.apply(if project.midi_clip(*clip).is_some() {
                            Command::from(crate::MidiCommand::RemoveMidiClip(*clip))
                        } else {
                            Command::from(crate::ClipCommand::RemoveClip(*clip))
                        })?;
                    }
                }
                BounceTarget::Range(_) => {
                    project.apply(Command::from(
                        crate::AutomationCommand::WithLockedAutomation(Box::new(Command::from(
                            crate::ClipCommand::DeleteTimeRange {
                                range: TimeRange::new(vec![item.track], item.start, item.end)?,
                            },
                        ))),
                    ))?;
                }
                BounceTarget::AudioGroup { .. }
                | BounceTarget::ConsoleScene { .. }
                | BounceTarget::Consolidate { .. }
                | BounceTarget::MergedRange { .. }
                | BounceTarget::MergedTracks(_)
                | BounceTarget::PasteClipboard { .. } => {
                    return Err(Invalid("special bounce cannot be adopted in place"));
                }
            }
            if !target.is_whole_track() && !target.is_merge_into() {
                if project
                    .track(item.track)
                    .is_some_and(|owner| owner.instrument().is_some())
                {
                    project.apply(Command::from(crate::DeviceCommand::RemoveInstrument {
                        track: item.track,
                    }))?;
                }
                let owner = project
                    .tracks
                    .iter_mut()
                    .find(|t| t.id == item.track)
                    .ok_or(Invalid("bounce track changed"))?;
                owner.devices.clear();
                owner.out_device_count = 0;
                owner.instrument = None;
                owner.instrument_position = None;
                owner.midi_processors.clear();
            }
            (item.track, file.start)
        } else if matches!(target, BounceTarget::MergedRange { .. }) {
            let selection = crate::TrackSelectionIds::new(&[item.track])?;
            let destination = project.track_destination_after_selection(&selection)?;
            let index = project.track_hierarchy()?.insertion(destination)?;
            let mut track = crate::edit::new_track(
                project,
                "bounce".into(),
                crate::TrackKind::Ordinary,
                destination.parent_group,
            )?;
            track.gain = 1.0;
            let id = track.id();
            project.tracks.insert(index, track);
            (id, file.start)
        } else {
            let name = bounce_track_name(original.name());
            let index = if original.is_group() {
                let selection = crate::TrackSelectionIds::new(&[item.track])?;
                let destination = project.track_destination_after_selection(&selection)?;
                project.track_hierarchy()?.insertion(destination)?
            } else {
                project
                    .tracks
                    .iter()
                    .position(|track| track.id == item.track)
                    .ok_or(Invalid("bounce track changed"))?
                    + 1
            };
            // A sibling follows the source subtree, even at the end of a
            // group where the next row would belong to a different bus.
            let mut owner = crate::edit::new_track(
                project,
                name,
                crate::TrackKind::Ordinary,
                original.parent_group(),
            )?;
            owner.color = original.color;
            owner.gain = original.gain;
            owner.balance = original.balance;
            owner.gain_lane = original.gain_lane.clone();
            owner.balance_lane = original.balance_lane.clone();
            owner.mute_lane = original.mute_lane.clone();
            owner.send_lanes = original.send_lanes.clone();
            owner.sends = original.sends.clone();
            owner.output_destination = original.output_destination;
            owner.muted = original.muted;
            owner.soloed = original.soloed;
            owner.solo_locked = original.solo_locked;
            let id = owner.id();
            project.tracks.insert(index, owner);
            (id, file.start)
        };
        // Place directly at the intended visible duration so a non-in-place clip
        // bounce with a release tail (`file.frames > span`) never overwrites
        // clips past `start + span`, while the full rendered tail stays in the
        // registered asset for later right-edge extension.
        let visible_frames = if !in_place
            && matches!(
                target,
                BounceTarget::Clips(_) | BounceTarget::PasteClipboard { .. }
            ) {
            span
        } else {
            file.frames
        };
        project
            .track(destination)
            .ok_or(Invalid("track no longer exists"))?;
        crate::conversion::validate_conversion_metadata(
            file.frames,
            project.sample_rate(),
            file.frames,
            project.sample_rate(),
            crate::IDENTITY_CONVERSION,
        )?;
        let asset = project.add_prepared_asset(
            file.path,
            project.sample_rate(),
            file.frames,
            file.frames,
            crate::IDENTITY_CONVERSION,
        )?;
        let clip_label = if matches!(target, BounceTarget::MergedRange { .. }) {
            "bounce".to_owned()
        } else {
            bounce_clip_name(original.name())
        };
        let Created::Clip(clip) = project.apply(Command::from(crate::ClipCommand::PlaceClip {
            track: destination,
            asset,
            start,
            duration: visible_frames,
            source_offset: 0,
            source_length: visible_frames,
            looping: false,
        }))?
        else {
            return Err(Invalid("bounce output was not adopted"));
        };
        crate::clip_name::rename(project, clip, clip_label)?;
        first.get_or_insert(clip);
        last = Some(clip);
    }
    // Same canonical deactivation as contextual `c`/`0`, but always inactive:
    // a toggle could reactivate material that was already partly muted.
    if adoption == BounceAdoption::NewTracksMutingSources {
        match &target {
            BounceTarget::Clips(clips) => {
                project.apply(Command::from(crate::ClipCommand::EditClips {
                    clips: clips.clone(),
                    edit: crate::ClipEdit::Active { active: false },
                }))?
            }
            BounceTarget::Range(range) => {
                if let Some(group) = group_range_owner(project, range) {
                    project.add_group_output_mute(
                        group,
                        crate::GroupOutputMuteRange::new(range.start(), range.end())?,
                    )?;
                    Created::None
                } else {
                    project.apply(Command::from(crate::ClipCommand::SetTimeRangeActive {
                        range: range.clone(),
                        active: false,
                    }))?
                }
            }
            BounceTarget::MergedRange {
                range,
                expand_groups,
            } => {
                let expanded = project.merged_bounce_tracks(range, *expand_groups)?;
                let ordinary: Vec<TrackId> = expanded
                    .tracks()
                    .iter()
                    .copied()
                    .filter(|&id| project.track(id).is_some_and(|track| !track.is_group()))
                    .collect();
                if ordinary.is_empty() {
                    Created::None
                } else {
                    project.apply(Command::from(crate::ClipCommand::SetTimeRangeActive {
                        range: TimeRange::new(ordinary, expanded.start(), expanded.end())?,
                        active: false,
                    }))?
                }
            }
            BounceTarget::Track(_)
            | BounceTarget::Tracks(_)
            | BounceTarget::MergedTracks(_)
            | BounceTarget::AudioGroup { .. }
            | BounceTarget::ConsoleScene { .. }
            | BounceTarget::Consolidate { .. }
            | BounceTarget::MergeInto { .. }
            | BounceTarget::PasteClipboard { .. } => {
                return Err(Invalid("bounce and mute target changed"));
            }
        };
    }
    if target.is_whole_track() {
        // Clear non-receiver contributors before receivers so when both a
        // receiver and all of its shared-source peers are bounced together,
        // the receiver sees no remaining peers and drops its instrument too.
        for receivers_pass in [false, true] {
            for &track in &whole_track_ids {
                let Some(owner) = project.track(track) else {
                    continue;
                };
                if owner.is_group() || owner.receives_source_audio() != receivers_pass {
                    continue;
                }
                clear_baked_ordinary_track_devices(project, track)?;
            }
        }
    }
    if let BounceTarget::MergeInto {
        source,
        target: dest,
    } = &target
    {
        clear_baked_ordinary_track_devices(project, *dest)?;
        if print_mixers {
            // These stages are already in every printed destination file.
            // Keep the downstream group, sends and their automation live.
            let owner = project.track_mut(*dest)?;
            owner.gain = 1.0;
            owner.balance = 0.0;
            owner.muted = false;
            owner.gain_lane = Default::default();
            owner.balance_lane = Default::default();
            owner.mute_lane = Default::default();
        }
        match source {
            BounceMergeSource::Clips { clips, .. } => {
                let external_clips: Vec<ClipId> = clips
                    .iter()
                    .copied()
                    .filter(|id| !merged_target_clips.contains(id))
                    .collect();
                if !external_clips.is_empty() {
                    project.apply(Command::from(crate::ClipCommand::EditClips {
                        clips: external_clips,
                        edit: crate::ClipEdit::Active { active: false },
                    }))?;
                }
            }
            BounceMergeSource::Range {
                range,
                expand_groups,
                ..
            } => {
                let expanded = project.merged_bounce_tracks(range, *expand_groups)?;
                let ordinary: Vec<TrackId> = expanded
                    .tracks()
                    .iter()
                    .copied()
                    .filter(|&id| {
                        id != *dest && project.track(id).is_some_and(|track| !track.is_group())
                    })
                    .collect();
                if !ordinary.is_empty() {
                    project.apply(Command::from(crate::ClipCommand::SetTimeRangeActive {
                        range: TimeRange::new(ordinary, expanded.start(), expanded.end())?,
                        active: false,
                    }))?;
                }
            }
        }
    }
    let mut gain_units = 0_usize;
    for track in project.tracks() {
        gain_units = gain_units
            .checked_add(track.gain_lane.units()?)
            .ok_or(Invalid("gain lane count overflow"))?;
        if gain_units > crate::MAX_GAIN_POINTS {
            return Err(Invalid("project gain lane limit reached"));
        }
    }
    if project.mixer_automation_point_count()? > crate::MAX_MIXER_AUTOMATION_POINTS {
        return Err(Invalid("project mixer automation point limit reached"));
    }
    match (first, last) {
        (Some(first), Some(last)) if target.is_paste_clipboard() && first == last => {
            Ok(Created::Clip(first))
        }
        (Some(first), Some(last)) => Ok(Created::Clips { first, last }),
        (None, None) if target.is_whole_track() && in_place && !whole_track_ids.is_empty() => {
            Ok(Created::None)
        }
        _ => Err(Invalid("bounce produced no clips")),
    }
}

/// Selected ordinary tracks whose devices/freeze clear on whole-track adoption,
/// plus deactivated Arrangement clips on tracks without an Arrangement bounce.
fn whole_track_adoption_targets(
    project: &Project,
    target: &BounceTarget,
    plan: &[BounceTrack],
) -> (Vec<TrackId>, Vec<ClipId>) {
    let selected_ids: &[TrackId] = match target {
        BounceTarget::Track(id) => std::slice::from_ref(id),
        BounceTarget::Tracks(ids) => ids,
        _ => return (Vec::new(), Vec::new()),
    };
    let selected: std::collections::BTreeSet<_> = selected_ids.iter().copied().collect();
    let planned: std::collections::BTreeSet<_> = plan.iter().map(|item| item.track).collect();
    let planned_arrangement: std::collections::BTreeSet<_> = plan
        .iter()
        .filter(|item| item.source == BounceSource::Arrangement)
        .map(|item| item.track)
        .collect();
    let mut tracks = Vec::new();
    let mut clear_only_clips = Vec::new();
    for track in project.tracks() {
        let id = track.id();
        if !selected.contains(&id)
            || plan::has_selected_ancestor(project, &selected, track.parent_group())
            || track.is_group()
        {
            continue;
        }
        let has_clips = plan::has_arrangement_clips(track);
        if planned.contains(&id) || has_clips {
            tracks.push(id);
            if has_clips && !planned_arrangement.contains(&id) {
                clear_only_clips.extend(track.clips().iter().map(crate::Clip::id));
                clear_only_clips.extend(track.midi_clips().iter().map(crate::MidiClip::id));
            }
        }
    }
    (tracks, clear_only_clips)
}

fn clear_baked_ordinary_track_devices(
    project: &mut Project,
    track: TrackId,
) -> Result<(), Invalid> {
    // The adopted Arrangement clip now owns the sound. Keeping the old
    // freeze would hide subsequent edits to this flattened track.
    project.track_mut(track)?.frozen = None;
    let retain = project.track(track).is_some_and(|owner| {
        owner.retained_source_path()
            || owner.source_id().is_some_and(|source| {
                owner.receives_source_audio()
                    && project
                        .tracks()
                        .iter()
                        .any(|peer| peer.id() != track && peer.source_id() == Some(source))
            })
    });
    if retain {
        project.track_mut(track)?.retained_source_path = true;
    } else {
        if project
            .track(track)
            .is_some_and(|owner| owner.instrument().is_some())
        {
            project.apply(Command::from(crate::DeviceCommand::RemoveInstrument {
                track,
            }))?;
        }
        let owner = project
            .tracks
            .iter_mut()
            .find(|t| t.id == track)
            .ok_or(Invalid("bounce track changed"))?;
        owner.devices.clear();
        owner.out_device_count = 0;
        owner.instrument = None;
        owner.instrument_position = None;
        owner.midi_processors.clear();
    }
    Ok(())
}

fn bounce_track_name(source: &str) -> String {
    const SUFFIX: &str = " bounce";
    let end = source.floor_char_boundary(crate::MAX_NAME_BYTES - SUFFIX.len());
    format!("{}{SUFFIX}", &source[..end])
}

/// Human-readable clip label for bounced audio, keeping the collision-safe WAV
/// filename nonce on disk out of the Arrangement clip header.
fn bounce_clip_name(source: &str) -> String {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return "bounce".to_owned();
    }
    let end = trimmed.floor_char_boundary(crate::MAX_NAME_BYTES);
    let bounded = trimmed[..end].trim();
    if bounded.is_empty() {
        "bounce".to_owned()
    } else {
        bounded.to_owned()
    }
}

fn collapse_group_in_place(project: &mut Project, group: TrackId) -> Result<TrackId, Invalid> {
    let members = project.group_bounce_tracks(group)?;
    let (_, children) = members
        .split_first()
        .ok_or(Invalid("bounce group is missing"))?;
    let children: Vec<_> = children.iter().map(crate::Track::id).collect();
    project.remove_track_rows(&children)?;
    if project
        .track(group)
        .is_some_and(|owner| owner.instrument().is_some())
    {
        project.apply(Command::from(crate::DeviceCommand::RemoveInstrument {
            track: group,
        }))?;
    }
    // The bounced clip carries post-device/pre-mixer PCM. Convert the group
    // row in place into an ordinary track so its identity, position, parent
    // group, mixer, automation and sends stay live while retiring its printed
    // devices and baked group output mutes.
    let owner = project.track_mut(group)?;
    owner.kind = crate::TrackKind::Ordinary;
    owner.devices.clear();
    owner.out_device_count = 0;
    owner.group_output_mutes = Default::default();
    owner.retained_source_path = false;
    owner.group_track_limit = None;
    Ok(group)
}

/// Resolve each output's destination track and start from the anchor's drop.
/// Track order and frames shift by the anchor's own offset; any destination
/// outside the track list, or overlapping a bounced source, refuses.
pub(super) fn drop_placements(
    project: &Project,
    plan: &[BounceTrack],
    drop: BounceDrop,
) -> Result<Vec<(TrackId, u64)>, Invalid> {
    let index_of = |id| project.tracks().iter().position(|t| t.id() == id);
    let interval = |id| -> Result<Option<(u64, u64)>, Invalid> {
        if let Some(clip) = project.clip(id) {
            return Ok(Some((clip.start(), clip.start() + clip.duration())));
        }
        project
            .midi_clip(id)
            .map(|clip| midi_frames(project, clip))
            .transpose()
    };
    let anchor = plan
        .iter()
        .find(|item| item.clips.contains(&drop.anchor))
        .ok_or(Invalid("bounce drop anchor is not a dragged clip"))?;
    let (anchor_start, _) =
        interval(drop.anchor)?.ok_or(Invalid("bounce drop anchor no longer exists"))?;
    let destination = match drop.position {
        crate::ClipGroupPosition::Audio(frame) => frame,
        crate::ClipGroupPosition::Midi(beat) => project.tempo_map().beat_to_frame(beat)?,
    };
    let track_shift = index_of(drop.track)
        .zip(index_of(anchor.track))
        .map(|(to, from)| to as i128 - from as i128)
        .ok_or(Invalid("bounce drop track no longer exists"))?;
    let frame_shift = i128::from(destination) - i128::from(anchor_start);
    let mut sources = Vec::new();
    for item in plan {
        for id in &item.clips {
            if let Some(range) = interval(*id)? {
                sources.push((item.track, range));
            }
        }
    }
    plan.iter()
        .map(|item| {
            let track = index_of(item.track)
                .and_then(|i| usize::try_from(i as i128 + track_shift).ok())
                .and_then(|i| project.tracks().get(i))
                .filter(|t| t.kind() == crate::TrackKind::Ordinary)
                .ok_or(Invalid("bounce drop lands outside the ordinary tracks"))?
                .id();
            let start = u64::try_from(i128::from(item.start) + frame_shift)
                .map_err(|_| Invalid("bounce drop starts before the arrangement"))?;
            let end = start
                .checked_add(item.end - item.start)
                .ok_or(Invalid("bounce drop end overflows"))?;
            if sources
                .iter()
                .any(|(owner, (s, e))| *owner == track && *s < end && *e > start)
            {
                return Err(Invalid(
                    "bounce drop would overwrite its own source · drop elsewhere",
                ));
            }
            Ok((track, start))
        })
        .collect()
}
