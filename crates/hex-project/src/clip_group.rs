//! One bounded whole-selection move, using canonical projection and overwrite.
use crate::{BeatTime, Clip, ClipId, Created, Invalid, MAX_CLIPS, MidiClip, Project, TrackId};
use std::collections::BTreeSet;

/// The picked clip's single snapped destination. Other members share its delta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipGroupPosition {
    Audio(u64),
    Midi(BeatTime),
}
/// Metadata-only projected member; source data and stable identities are retained.
#[derive(Clone, Debug)]
pub enum ClipGroupContent {
    Audio(Clip),
    Midi(MidiClip),
}
#[derive(Clone, Debug)]
pub struct ClipGroupPreview {
    pub track: TrackId,
    pub content: ClipGroupContent,
}
impl ClipGroupPreview {
    pub fn id(&self) -> ClipId {
        match &self.content {
            ClipGroupContent::Audio(c) => c.id(),
            ClipGroupContent::Midi(c) => c.id(),
        }
    }
}

/// One prepared incoming placement uses the same complete final-row plan as a
/// group. Fresh material receives its identity only after final-count admission;
/// a move/resize excludes its old identity without exposing an intermediate edit.
pub(crate) fn place_one(
    project: &mut Project,
    track: TrackId,
    content: ClipGroupContent,
    fresh: bool,
) -> Result<Created, Invalid> {
    let member = ClipGroupPreview { track, content };
    let selected = if fresh {
        BTreeSet::new()
    } else {
        BTreeSet::from([member.id()])
    };
    let mut incoming = Vec::new();
    incoming
        .try_reserve_exact(1)
        .map_err(|_| Invalid("could not reserve incoming placement"))?;
    incoming.push(member);
    let placement = batch::apply(project, incoming, &selected, fresh)?;
    match (fresh, placement.created) {
        (true, Created::Clips { first, last }) if first == last => Ok(Created::Clip(first)),
        (false, Created::None) => Ok(Created::None),
        _ => Err(Invalid(
            "single placement returned an invalid identity range",
        )),
    }
}

/// Admit a complete clipboard/rectangle replacement against final row counts.
/// Cuts include empty rectangle cells; ordinary clip paste supplies no cuts.
pub(crate) fn place_batch(
    project: &mut Project,
    incoming: Vec<ClipGroupPreview>,
    cuts: &[(TrackId, u64, u64)],
) -> Result<Created, Invalid> {
    place_batch_with_fades(project, incoming, cuts, &[], None)
}

/// Replace exact placements with independent clipboard copies. An empty
/// clipboard row still removes its targets. Never cut an unselected neighbor.
pub(crate) fn replace_selected(
    project: &mut Project,
    incoming: Vec<ClipGroupPreview>,
    selected: &BTreeSet<ClipId>,
) -> Result<Created, Invalid> {
    Ok(batch::apply_with_cuts(
        project,
        incoming,
        batch::Mode::ReplaceSelected(selected),
        &[],
        &[],
    )?
    .created)
}

/// Destination cuts are overwrites, one rectangle per track. Source clears
/// preserve surrounding material even when both rectangles share a track.
pub(crate) fn place_batch_with_fades(
    project: &mut Project,
    incoming: Vec<ClipGroupPreview>,
    targets: &[(TrackId, u64, u64)],
    clears: &[(TrackId, u64, u64)],
    fade_frames: Option<u64>,
) -> Result<Created, Invalid> {
    Ok(batch::apply_with_cuts(
        project,
        incoming,
        batch::Mode::Copy { fade_frames },
        targets,
        clears,
    )?
    .created)
}

/// Clear the audio span covered by a render while preserving the original
/// fade clock of the surrounding fragments. Track automation stays in place.
pub(crate) fn clear_rendered_range(
    project: &mut Project,
    track: TrackId,
    start: u64,
    end: u64,
) -> Result<(), Invalid> {
    batch::apply_with_cuts(
        project,
        Vec::new(),
        batch::Mode::ReplaceRenderedRange,
        &[],
        &[(track, start, end)],
    )?;
    Ok(())
}

/// Linked placements keep their source payload. A drag also protects every original.
pub(crate) fn place_linked_copy(
    project: &mut Project,
    incoming: Vec<ClipGroupPreview>,
    protect_originals: bool,
) -> Result<Created, Invalid> {
    let protected = if protect_originals {
        incoming.iter().map(ClipGroupPreview::id).collect()
    } else {
        BTreeSet::new()
    };
    let mode = batch::Mode::LinkedCopy(&protected);
    let placement = batch::apply_with_cuts(project, incoming, mode, &[], &[])?;
    if placement.overwrote {
        validate_replacement(project)?;
    } else {
        // Projection checks the endpoints and the batch reserves fresh IDs.
        // Explicit alias commands validate the shared roots and playback in staging.
        project.validate_track_hierarchy()?;
    }
    Ok(placement.created)
}

/// Cold validation happens before staging reconciles links. A complete
/// overwrite can already have removed a linked placement from the rows.
pub(crate) fn validate_replacement(project: &mut Project) -> Result<(), Invalid> {
    crate::clip_alias_commands::prune(project);
    project.validate_in_place()?;
    Ok(())
}

/// Scalar/source edits retain collection order and never run overwrite work.
/// A prepared extent change uses the same final-row admission as a move.
pub(crate) fn replace_audio(project: &mut Project, incoming: Clip) -> Result<Created, Invalid> {
    let id = incoming.id();
    if project.clip(id).is_none() {
        *project.editable_audio_clip_mut(id)? = incoming;
        return Ok(Created::None);
    }
    let old = project
        .clip(incoming.id())
        .ok_or(Invalid("audio clip no longer exists"))?;
    if (old.start(), old.duration()) == (incoming.start(), incoming.duration()) {
        *project.clip_mut(id)? = incoming;
        return Ok(Created::None);
    }
    let track = project
        .tracks()
        .iter()
        .find(|t| t.clips().iter().any(|c| c.id() == incoming.id()))
        .map(|t| t.id())
        .ok_or(Invalid("audio clip track missing"))?;
    place_one(project, track, ClipGroupContent::Audio(incoming), false)
}

pub(crate) fn replace_midi(project: &mut Project, incoming: MidiClip) -> Result<Created, Invalid> {
    let track = project
        .tracks()
        .iter()
        .find(|t| t.midi_clips().iter().any(|c| c.id() == incoming.id()))
        .map(|t| t.id())
        .ok_or(Invalid("midi clip track missing"))?;
    let old = project
        .midi_clip(incoming.id())
        .ok_or(Invalid("midi clip no longer exists"))?;
    if (old.start(), old.length()) == (incoming.start(), incoming.length()) {
        let target = project
            .midi_clips_mut(incoming.id())?
            .iter_mut()
            .find(|c| c.id() == incoming.id())
            .ok_or(Invalid("midi clip no longer exists"))?;
        *target = incoming;
        return Ok(Created::None);
    }
    place_one(project, track, ClipGroupContent::Midi(incoming), false)
}
struct GroupMove {
    projected: Vec<ClipGroupPreview>,
    selected: BTreeSet<ClipId>,
    unchanged: bool,
}

struct NewTracksGroupPlan {
    source_track_count: usize,
    members: Vec<(usize, ClipGroupContent)>,
    selected: BTreeSet<ClipId>,
}

struct GroupDelta {
    requested_delta: i128,
    delta: i128,
    beat_delta: Option<i128>,
}

fn resolve_group_delta(
    project: &Project,
    origin: ClipGroupPosition,
    position: ClipGroupPosition,
    first_audio: Option<u64>,
    first_midi: Option<BeatTime>,
) -> Result<GroupDelta, Invalid> {
    let (original_anchor, destination_anchor, beat_delta) = match (origin, position) {
        (ClipGroupPosition::Audio(from), ClipGroupPosition::Audio(to)) => (from, to, None),
        (ClipGroupPosition::Midi(from), ClipGroupPosition::Midi(to)) => {
            let beats = first_midi
                .filter(|_| first_audio.is_none())
                .map(|earliest| midi_beat_delta(from, to, earliest));
            (
                project.tempo_map().beat_to_frame(from)?,
                project.tempo_map().beat_to_frame(to)?,
                beats,
            )
        }
        (_, ClipGroupPosition::Audio(_)) => return Err(Invalid("audio anchor is stale")),
        (_, ClipGroupPosition::Midi(_)) => return Err(Invalid("midi anchor is stale")),
    };
    // Beat-to-frame is monotonic. Only the earliest MIDI onset can limit
    // the shared frame delta of a mixed selection.
    let mut earliest = first_audio.unwrap_or(original_anchor);
    if let Some(beat) = first_midi {
        earliest = earliest.min(project.tempo_map().beat_to_frame(beat)?);
    }
    let requested_delta = i128::from(destination_anchor) - i128::from(original_anchor);
    let delta = requested_delta.max(-i128::from(earliest));
    Ok(GroupDelta {
        requested_delta,
        delta,
        beat_delta,
    })
}

fn project_audio_member(project: &Project, clip: &Clip, delta: i128) -> Result<Clip, Invalid> {
    let start = translated(clip.start(), delta)?;
    let projected = clip.moved_to(start, project.tempo_map())?;
    projected
        .start()
        .checked_add(projected.duration())
        .ok_or(Invalid("group audio end overflow"))?;
    Ok(projected)
}

fn project_midi_member(
    project: &Project,
    clip: &MidiClip,
    anchor: ClipId,
    position: ClipGroupPosition,
    deltas: &GroupDelta,
) -> Result<MidiClip, Invalid> {
    let start = match deltas.beat_delta {
        Some(beat_delta) => shifted_beat(clip.start(), beat_delta)?,
        None => midi_start(
            project,
            clip.start(),
            translated(
                project.tempo_map().beat_to_frame(clip.start())?,
                deltas.delta,
            )?,
            deltas.delta,
            deltas.requested_delta,
            clip.id() == anchor,
            position,
        )?,
    };
    let end = BeatTime::from_raw(
        start
            .raw()
            .checked_add(clip.length().raw())
            .ok_or(Invalid("midi group end overflow"))?,
    );
    crate::midi::validate_clip(start, clip.length())?;
    // A canonical positive beat extent may be smaller than one integer frame.
    // Retain it just as single-clip movement does; projection still refuses
    // an unrepresentable endpoint.
    project.tempo_map().beat_to_frame(end)?;
    let mut projected = clip.clone();
    projected.start = start;
    Ok(projected)
}

impl Project {
    /// Validate the complete group before returning any preview. All ordinary
    /// tracks are hybrid; vertical movement preserves their relative indices.
    pub fn preview_clip_group_move(
        &self,
        ids: &[ClipId],
        anchor: ClipId,
        target: TrackId,
        position: ClipGroupPosition,
    ) -> Result<Vec<ClipGroupPreview>, Invalid> {
        Ok(self
            .plan_group_move(ids, anchor, target, position)?
            .projected)
    }

    fn plan_group_move(
        &self,
        ids: &[ClipId],
        anchor: ClipId,
        target: TrackId,
        position: ClipGroupPosition,
    ) -> Result<GroupMove, Invalid> {
        if ids.is_empty() || ids.len() > MAX_CLIPS {
            return Err(Invalid("clip group exceeds project limits"));
        }
        let selected = ids.iter().copied().collect::<BTreeSet<_>>();
        if selected.len() != ids.len() || !selected.contains(&anchor) {
            return Err(Invalid("clip group contains duplicate ids or no anchor"));
        }
        let mut source = None;
        let mut first_audio: Option<u64> = None;
        let mut first_midi: Option<BeatTime> = None;
        for (index, row) in self.tracks().iter().enumerate() {
            for clip in row.clips().iter().filter(|c| selected.contains(&c.id())) {
                first_audio = Some(first_audio.unwrap_or(clip.start()).min(clip.start()));
                if clip.id() == anchor {
                    source = Some((index, ClipGroupPosition::Audio(clip.start())));
                }
            }
            for clip in row
                .midi_clips()
                .iter()
                .filter(|c| selected.contains(&c.id()))
            {
                first_midi = Some(first_midi.unwrap_or(clip.start()).min(clip.start()));
                if clip.id() == anchor {
                    source = Some((index, ClipGroupPosition::Midi(clip.start())));
                }
            }
        }
        let (source_index, origin) = source.ok_or(Invalid("clip group anchor no longer exists"))?;
        let target_index = self
            .tracks()
            .iter()
            .position(|t| t.id() == target)
            .ok_or(Invalid("clip group target no longer exists"))?;
        let deltas = resolve_group_delta(self, origin, position, first_audio, first_midi)?;
        let mut unchanged = target_index == source_index;
        let mut result = Vec::new();
        result
            .try_reserve_exact(ids.len())
            .map_err(|_| Invalid("could not reserve clip group preview"))?;
        for (index, track) in self.tracks().iter().enumerate() {
            let destination = index as i128 + target_index as i128 - source_index as i128;
            let destination_track = || {
                usize::try_from(destination)
                    .ok()
                    .and_then(|i| self.tracks().get(i))
                    .map(|t| t.id())
                    .ok_or(Invalid("whole clip group does not fit destination tracks"))
            };
            for clip in track.clips().iter().filter(|c| selected.contains(&c.id())) {
                let projected = project_audio_member(self, clip, deltas.delta)?;
                unchanged = unchanged && projected == *clip;
                result.push(ClipGroupPreview {
                    track: destination_track()?,
                    content: ClipGroupContent::Audio(projected),
                });
            }
            for clip in track
                .midi_clips()
                .iter()
                .filter(|c| selected.contains(&c.id()))
            {
                let projected = project_midi_member(self, clip, anchor, position, &deltas)?;
                unchanged &= projected.start == clip.start();
                result.push(ClipGroupPreview {
                    track: destination_track()?,
                    content: ClipGroupContent::Midi(projected),
                });
            }
        }
        if result.len() != ids.len() {
            return Err(Invalid("selected arrangement clip no longer exists"));
        }
        Ok(GroupMove {
            projected: result,
            selected,
            unchanged,
        })
    }

    fn plan_group_move_to_new_tracks(
        &self,
        ids: &[ClipId],
        anchor: ClipId,
        before_track: Option<TrackId>,
        position: ClipGroupPosition,
        initial_gain: Option<f32>,
    ) -> Result<NewTracksGroupPlan, Invalid> {
        if ids.is_empty() || ids.len() > MAX_CLIPS {
            return Err(Invalid("clip group exceeds project limits"));
        }
        let selected = ids.iter().copied().collect::<BTreeSet<_>>();
        if selected.len() != ids.len() || !selected.contains(&anchor) {
            return Err(Invalid("clip group contains duplicate ids or no anchor"));
        }
        if initial_gain.is_some_and(|value| !value.is_finite() || !(0.0..=2.0).contains(&value)) {
            return Err(Invalid("gain must be finite and within 0..2"));
        }
        if before_track.is_some_and(|track| self.track(track).is_none()) {
            return Err(Invalid("track insertion anchor no longer exists"));
        }
        let mut source_tracks = Vec::new();
        let mut origin = None;
        let mut first_audio: Option<u64> = None;
        let mut first_midi: Option<BeatTime> = None;
        for (index, row) in self.tracks().iter().enumerate() {
            let mut row_has_selected = false;
            for clip in row.clips().iter().filter(|c| selected.contains(&c.id())) {
                row_has_selected = true;
                first_audio = Some(first_audio.unwrap_or(clip.start()).min(clip.start()));
                if clip.id() == anchor {
                    origin = Some(ClipGroupPosition::Audio(clip.start()));
                }
            }
            for clip in row
                .midi_clips()
                .iter()
                .filter(|c| selected.contains(&c.id()))
            {
                row_has_selected = true;
                first_midi = Some(first_midi.unwrap_or(clip.start()).min(clip.start()));
                if clip.id() == anchor {
                    origin = Some(ClipGroupPosition::Midi(clip.start()));
                }
            }
            if row_has_selected {
                source_tracks.push(index);
            }
        }
        let origin = origin.ok_or(Invalid("clip group anchor no longer exists"))?;
        let target_count = self
            .tracks()
            .len()
            .checked_add(source_tracks.len())
            .ok_or(Invalid("track limit reached"))?;
        if target_count > crate::MAX_TRACKS {
            return Err(Invalid("track limit reached"));
        }
        let deltas = resolve_group_delta(self, origin, position, first_audio, first_midi)?;
        let mut members = Vec::new();
        members
            .try_reserve_exact(ids.len())
            .map_err(|_| Invalid("could not reserve clip group preview"))?;
        for (slot, &track_index) in source_tracks.iter().enumerate() {
            let track = &self.tracks()[track_index];
            for clip in track.clips().iter().filter(|c| selected.contains(&c.id())) {
                let projected = project_audio_member(self, clip, deltas.delta)?;
                members.push((slot, ClipGroupContent::Audio(projected)));
            }
            for clip in track
                .midi_clips()
                .iter()
                .filter(|c| selected.contains(&c.id()))
            {
                let projected = project_midi_member(self, clip, anchor, position, &deltas)?;
                members.push((slot, ClipGroupContent::Midi(projected)));
            }
        }
        if members.len() != ids.len() {
            return Err(Invalid("selected arrangement clip no longer exists"));
        }
        Ok(NewTracksGroupPlan {
            source_track_count: source_tracks.len(),
            members,
            selected,
        })
    }
}
pub(super) fn translated(frame: u64, delta: i128) -> Result<u64, Invalid> {
    u64::try_from(i128::from(frame) + delta)
        .map_err(|_| Invalid("whole clip group exceeds timeline bounds"))
}

/// The requested anchor beat delta, clamped at beat zero for `earliest`.
pub(super) fn midi_beat_delta(anchor: BeatTime, destination: BeatTime, earliest: BeatTime) -> i128 {
    (i128::from(destination.raw()) - i128::from(anchor.raw())).max(-i128::from(earliest.raw()))
}

pub(super) fn shifted_beat(beat: BeatTime, delta: i128) -> Result<BeatTime, Invalid> {
    u64::try_from(i128::from(beat.raw()) + delta)
        .map(BeatTime::from_raw)
        .map_err(|_| Invalid("whole clip group exceeds timeline bounds"))
}

pub(super) fn midi_start(
    project: &Project,
    original: BeatTime,
    frame: u64,
    delta: i128,
    requested: i128,
    anchor: bool,
    position: ClipGroupPosition,
) -> Result<BeatTime, Invalid> {
    if anchor && delta == requested {
        let ClipGroupPosition::Midi(beat) = position else {
            return Err(Invalid("midi anchor kind changed"));
        };
        Ok(beat)
    } else if delta == 0 {
        Ok(original)
    } else {
        project.tempo_map().frame_to_beat(frame)
    }
}

pub(crate) fn apply(
    project: &mut Project,
    ids: Vec<ClipId>,
    anchor: ClipId,
    track: TrackId,
    position: ClipGroupPosition,
    copy: bool,
) -> Result<Created, Invalid> {
    let GroupMove {
        projected: planned,
        selected,
        unchanged,
    } = project.plan_group_move(&ids, anchor, track, position)?;
    if unchanged {
        return Ok(Created::None);
    }
    if !copy {
        for member in &planned {
            if let ClipGroupContent::Audio(clip) = &member.content {
                crate::audio_edit::validate_clip(project, clip)?;
            }
        }
    }
    let placement = batch::apply(project, planned, &selected, copy)?;
    if copy || placement.overwrote {
        validate_replacement(project)?;
    } else {
        // Projection checked placement bounds and preserved IDs and sources.
        // Staging checks occupancy and retained roots on the changed rows.
        project.validate_track_hierarchy()?;
    }
    Ok(placement.created)
}

pub(crate) struct InsertedGroupTracks {
    pub(crate) tracks: Vec<TrackId>,
    pub(crate) planned: Vec<ClipGroupPreview>,
    pub(crate) selected: BTreeSet<ClipId>,
}

/// Insert one new hybrid track per distinct source track in `ids`, preserving
/// canonical top-to-bottom track order, and return the resolved placements.
pub(crate) fn insert_new_tracks_for_group(
    project: &mut Project,
    ids: &[ClipId],
    anchor: ClipId,
    before_track: Option<TrackId>,
    position: ClipGroupPosition,
    initial_gain: Option<f32>,
    validate_moved_audio: bool,
) -> Result<InsertedGroupTracks, Invalid> {
    let NewTracksGroupPlan {
        source_track_count,
        members,
        selected,
    } = project.plan_group_move_to_new_tracks(ids, anchor, before_track, position, initial_gain)?;
    if validate_moved_audio {
        for (_, content) in &members {
            if let ClipGroupContent::Audio(clip) = content {
                crate::audio_edit::validate_clip(project, clip)?;
            }
        }
    }
    let base_count = project.tracks().len();
    let mut tracks = Vec::new();
    tracks
        .try_reserve_exact(source_track_count)
        .map_err(|_| Invalid("could not reserve destination tracks"))?;
    for offset in 0..source_track_count {
        let name = format!("track {}", base_count + offset + 1);
        let id =
            crate::edit::insert_track_before_with_gain(project, name, before_track, initial_gain)?;
        tracks.push(id);
    }
    let mut planned = Vec::new();
    planned
        .try_reserve_exact(members.len())
        .map_err(|_| Invalid("could not reserve clip group placements"))?;
    for (slot, content) in members {
        planned.push(ClipGroupPreview {
            track: tracks[slot],
            content,
        });
    }
    Ok(InsertedGroupTracks {
        tracks,
        planned,
        selected,
    })
}

pub(crate) fn apply_to_new_tracks(
    project: &mut Project,
    ids: Vec<ClipId>,
    anchor: ClipId,
    before_track: Option<TrackId>,
    position: ClipGroupPosition,
    copy: bool,
    initial_gain: Option<f32>,
) -> Result<Created, Invalid> {
    let InsertedGroupTracks {
        tracks,
        planned,
        selected,
    } = insert_new_tracks_for_group(
        project,
        &ids,
        anchor,
        before_track,
        position,
        initial_gain,
        !copy,
    )?;
    let placement = batch::apply(project, planned, &selected, copy)?;
    if copy || placement.overwrote {
        validate_replacement(project)?;
    } else {
        project.validate_track_hierarchy()?;
    }
    if copy {
        Ok(placement.created)
    } else {
        match tracks.as_slice() {
            [only] => Ok(Created::Track(*only)),
            [first, .., last] => Ok(Created::Tracks {
                first: *first,
                last: *last,
            }),
            [] => Err(Invalid("clip group must include at least one track")),
        }
    }
}

#[cfg(test)]
#[path = "clip_group_tests.rs"]
mod tests;

#[path = "clip_group_repeat.rs"]
mod repeat;
pub use repeat::RepeatEdge;
pub(crate) use repeat::duplicate_loops;

#[path = "clip_group_batch.rs"]
mod batch;
