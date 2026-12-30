//! Authored activation and atomic time-span fragmentation. This owner changes
//! project metadata only; preparation/publication and audio voices stay outside.
//! MIDI fragments retain the source law through elapsed windows. Crossing gates
//! retrigger with their remaining duration; envelope/phase continuity is not promised.
use crate::{
    BeatTime, ClipId, Created, Invalid, MAX_CLIPS, MidiClip, Project, SessionCellContent,
    TimeRange, TrackContent, TrackSelectionIds, midi_note_capacity,
};
use std::collections::BTreeSet;

/// Clip domain targeted by `ClipCommand::ClearMutedClips`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClearMutedClipsScope {
    /// Remove deactivated Arrangement audio and MIDI clips on the targeted tracks.
    Arrangement,
    /// Remove deactivated Console (Session) audio and MIDI clip cells on the targeted tracks.
    /// Active Session clips and explicit Stop markers are preserved.
    Session,
}

fn session_cell_is_muted_clip(content: &SessionCellContent) -> bool {
    match content {
        SessionCellContent::Audio(clip) => !clip.active(),
        SessionCellContent::Midi(clip) => !clip.active(),
        SessionCellContent::Stop => false,
    }
}

impl Project {
    /// Authored activation of an exact Arrangement or Session clip identity.
    /// Missing/retired identities have no fallback to their track or source.
    pub fn clip_active(&self, id: ClipId) -> Option<bool> {
        for track in self.tracks() {
            if let Some(clip) = track.clips().iter().find(|clip| clip.id() == id) {
                return Some(clip.active());
            }
            if let Some(clip) = track.midi_clips().iter().find(|clip| clip.id() == id) {
                return Some(clip.active());
            }
        }
        self.session_cells()
            .iter()
            .find_map(|cell| match cell.content() {
                SessionCellContent::Audio(clip) if clip.id() == id => Some(clip.active()),
                SessionCellContent::Midi(clip) if clip.id() == id => Some(clip.active()),
                _ => None,
            })
    }
    /// Query the same half-open selected spans as `SetTimeRangeActive`. Track
    /// membership/order and MIDI frame-to-beat cuts are validated canonically.
    /// None means no intersecting clips (and no overlapping group output mutes
    /// in a mixed selection); Some(true) means at least one active clip or
    /// unmuted group-only selection; Some(false) means every intersecting clip
    /// or group output mute is inactive. Selection does not change project
    /// state or enumerate repeated note occurrences.
    pub fn time_range_has_active_clips(&self, range: &TimeRange) -> Result<Option<bool>, Invalid> {
        let mut found = None;
        self.visit_range_activation(range, |_, active| {
            found = Some(found.unwrap_or(false) || active);
        })?;
        Ok(found)
    }

    /// Count deactivated (muted) clips in `scope` across `tracks`, expanding
    /// any selected group track to its descendant subtree. Rejects stale or
    /// missing track identities.
    pub fn muted_clip_count(
        &self,
        tracks: &TrackSelectionIds,
        scope: ClearMutedClipsScope,
    ) -> Result<usize, Invalid> {
        let flags = self.track_hierarchy()?.selected_subtrees(tracks)?;
        match scope {
            ClearMutedClipsScope::Arrangement => Ok(self
                .tracks()
                .iter()
                .enumerate()
                .filter(|(index, _)| flags[*index])
                .map(|(_, track)| {
                    track.clips().iter().filter(|clip| !clip.active()).count()
                        + track
                            .midi_clips()
                            .iter()
                            .filter(|clip| !clip.active())
                            .count()
                })
                .sum()),
            ClearMutedClipsScope::Session => {
                let targets: BTreeSet<_> = self
                    .tracks()
                    .iter()
                    .enumerate()
                    .filter_map(|(index, track)| flags[index].then_some(track.id()))
                    .collect();
                Ok(self
                    .session_cells()
                    .iter()
                    .filter(|cell| {
                        targets.contains(&cell.track())
                            && session_cell_is_muted_clip(cell.content())
                    })
                    .count())
            }
        }
    }

    fn visit_range_activation(
        &self,
        range: &TimeRange,
        mut visit: impl FnMut(usize, bool),
    ) -> Result<(BeatTime, BeatTime), Invalid> {
        let indices = range.validate_canonical_subset(self)?;
        let group_only =
            !indices.is_empty() && indices.iter().all(|&index| self.tracks()[index].is_group());
        let (left, right) = activation_beats(self.tempo_map(), range)?;
        for index in indices {
            let track = &self.tracks()[index];
            if track.is_group() {
                let has_muted = track
                    .group_output_mutes()
                    .iter()
                    .any(|mute| mute.start() < range.end() && range.start() < mute.end());
                let fully_muted = track
                    .group_output_mutes()
                    .iter()
                    .any(|mute| mute.start() <= range.start() && range.end() <= mute.end());
                if has_muted {
                    visit(index, false);
                }
                if group_only && !fully_muted {
                    visit(index, true);
                }
                continue;
            }
            for clip in track.clips() {
                let end = clip
                    .start()
                    .checked_add(clip.duration())
                    .ok_or(Invalid("clip end overflow"))?;
                if clip.start() < range.end() && range.start() < end {
                    visit(index, clip.active());
                }
            }
            for clip in track.midi_clips() {
                let end = clip
                    .start()
                    .raw()
                    .checked_add(clip.length().raw())
                    .ok_or(Invalid("midi clip end overflow"))?;
                if clip.start() < right && left.raw() < end {
                    visit(index, clip.active());
                }
            }
        }
        Ok((left, right))
    }
}

// Fragment edges are projected once from selected project frames. Unlike
// onset-cell overwrite bounds, these are exact editable placement boundaries.
fn activation_beats(
    tempo: &crate::TempoMap,
    range: &TimeRange,
) -> Result<(BeatTime, BeatTime), Invalid> {
    Ok((
        tempo.frame_to_beat(range.start())?,
        tempo.frame_to_beat(range.end())?,
    ))
}

pub(crate) fn set(project: &mut Project, id: ClipId, active: bool) -> Result<Created, Invalid> {
    for track in &mut project.tracks {
        if let Some(clip) = track.audio_clip_mut(id) {
            clip.active = active;
            return Ok(Created::None);
        }
        if let Some(clip) = track.midi_clip_mut(id) {
            clip.active = active;
            return Ok(Created::None);
        }
    }
    for cell in &mut project.session.cells {
        match &mut cell.content {
            SessionCellContent::Audio(clip) if clip.id() == id => {
                clip.body_mut().active = active;
                return Ok(Created::None);
            }
            SessionCellContent::Midi(clip) if clip.id == id => {
                clip.active = active;
                return Ok(Created::None);
            }
            _ => (),
        }
    }
    Err(Invalid("clip no longer exists"))
}
fn clone_midi(project: &mut Project, clip: &MidiClip) -> Result<MidiClip, Invalid> {
    let mut copy = clip.clone();
    (copy.id, copy.source) = project.copy_midi_source(&clip.source)?;
    Ok(copy)
}
fn charge(clips: &mut usize, notes: &mut usize, more_notes: usize) -> Result<(), Invalid> {
    *clips = clips
        .checked_add(1)
        .filter(|count| *count <= MAX_CLIPS)
        .ok_or(Invalid("clip limit reached"))?;
    *notes = notes
        .checked_add(more_notes)
        .filter(|count| *count <= midi_note_capacity())
        .ok_or(Invalid("midi note limit reached"))?;
    Ok(())
}
pub(crate) fn set_range(
    project: &mut Project,
    range: &TimeRange,
    active: bool,
) -> Result<Created, Invalid> {
    let mut changed = [false; crate::MAX_TRACKS];
    let (left_beat, right_beat) = project.visit_range_activation(range, |index, old| {
        changed[index] |= old != active;
    })?;
    if !changed.contains(&true) {
        return Ok(Created::None);
    }
    let mut candidate = project.clone();
    let mut clips = candidate
        .tracks()
        .iter()
        .map(|track| track.clips().len() + track.midi_clips().len())
        .sum::<usize>()
        + candidate
            .session_cells()
            .iter()
            .filter(|cell| !matches!(cell.content(), SessionCellContent::Stop))
            .count();
    let mut notes = crate::midi::note_count(&candidate);
    for (index, &changed) in changed[..project.tracks.len()].iter().enumerate() {
        if !changed {
            continue;
        }
        if project.tracks[index].is_group() {
            let group = project.tracks[index].id();
            let interval = crate::GroupOutputMuteRange::new(range.start(), range.end())?;
            if active {
                candidate.remove_group_output_mute(group, interval)?;
            } else {
                candidate.add_group_output_mute(group, interval)?;
            }
            continue;
        }
        let original = &project.tracks[index].content;
        let audio_count = original.audio_clips.len();
        let midi_count = original.midi_clips.len();
        // Each edge can cut at most two crossfading audio clips or one MIDI clip.

        let mut audio = Vec::new();
        let mut midi = Vec::new();
        audio
            .try_reserve_exact((audio_count + 2 * audio_count.min(2)).min(MAX_CLIPS))
            .map_err(|_| Invalid("could not reserve activation audio fragments"))?;
        midi.try_reserve_exact((midi_count + 2 * midi_count.min(1)).min(MAX_CLIPS))
            .map_err(|_| Invalid("could not reserve activation midi fragments"))?;
        for clip in &original.audio_clips {
            let end = clip
                .start
                .checked_add(clip.duration)
                .ok_or(Invalid("clip end overflow"))?;
            let left = range.start().max(clip.start);
            let right = range.end().min(end);
            if left >= right || clip.active == active {
                audio.push(clip.clone());
                continue;
            }
            let mut middle = clip.clone();
            if left > middle.start {
                charge(&mut clips, &mut notes, 0)?;
                let id = ClipId(candidate.allocate_id()?);
                let (before, after) =
                    crate::edit::split_clip_at_tempo(&middle, left, id, candidate.tempo_map())?;
                audio.push(before);
                middle = after;
            }
            if right < end {
                charge(&mut clips, &mut notes, 0)?;
                let id = ClipId(candidate.allocate_id()?);
                let (mut selected, after) =
                    crate::edit::split_clip_at_tempo(&middle, right, id, candidate.tempo_map())?;
                selected.active = active;
                audio.push(selected);
                audio.push(after);
            } else {
                middle.active = active;
                audio.push(middle);
            }
        }
        for clip in &original.midi_clips {
            let start = clip.start.raw();
            let end = start
                .checked_add(clip.length.raw())
                .ok_or(Invalid("midi clip end overflow"))?;
            let left = left_beat.raw().max(start);
            let right = right_beat.raw().min(end);
            if left >= right || clip.active == active {
                midi.push(clip.clone());
                continue;
            }
            if left == start && right == end {
                let mut selected = clip.clone();
                selected.active = active;
                midi.push(selected);
                continue;
            }
            let boundaries = [start, left, right, end];
            let mut first_fragment = true;
            for pair in boundaries.windows(2) {
                let [from, to] = [pair[0], pair[1]];
                if from == to {
                    continue;
                }
                let mut fragment = if first_fragment {
                    first_fragment = false;
                    clip.clone()
                } else {
                    charge(&mut clips, &mut notes, clip.notes().len())?;
                    clone_midi(&mut candidate, clip)?
                };
                fragment.start = BeatTime::from_raw(from);
                fragment.length = BeatTime::from_raw(to - from);
                if let Some(window) = clip.content_view {
                    fragment.content_view = Some(window.cropped(from - start..to - start)?);
                } else {
                    fragment.playback_offset = BeatTime::from_raw(
                        clip.playback_offset
                            .raw()
                            .checked_add(from - start)
                            .ok_or(Invalid("midi playback window offset overflow"))?,
                    );
                }
                if from >= left && to <= right {
                    fragment.active = active;
                }
                fragment.source_playback()?;
                midi.push(fragment);
            }
        }
        candidate.tracks[index].content = crate::TrackContent {
            audio_clips: audio,
            midi_clips: midi,
        }
        .into();
    }
    // Every split allocates an identity. Without splits only active flags changed.
    if candidate.next_identity() != project.next_identity() {
        candidate.validate_in_place()?;
    }
    *project = candidate;
    Ok(Created::None)
}

pub(crate) fn clear_muted_clips(
    project: &mut Project,
    tracks: &TrackSelectionIds,
    scope: ClearMutedClipsScope,
) -> Result<Created, Invalid> {
    let flags = project.track_hierarchy()?.selected_subtrees(tracks)?;
    match scope {
        ClearMutedClipsScope::Arrangement => {
            for (index, track) in project.tracks.iter_mut().enumerate() {
                if !flags[index] {
                    continue;
                }
                let has_muted = track.clips().iter().any(|clip| !clip.active())
                    || track.midi_clips().iter().any(|clip| !clip.active());
                if !has_muted {
                    continue;
                }
                // Copy only survivors. History may still own the complete original row.
                track.content = TrackContent {
                    audio_clips: track
                        .clips()
                        .iter()
                        .filter(|clip| clip.active())
                        .cloned()
                        .collect(),
                    midi_clips: track
                        .midi_clips()
                        .iter()
                        .filter(|clip| clip.active())
                        .cloned()
                        .collect(),
                }
                .into();
            }
        }
        ClearMutedClipsScope::Session => {
            let targets: BTreeSet<_> = project
                .tracks()
                .iter()
                .enumerate()
                .filter_map(|(index, track)| flags[index].then_some(track.id()))
                .collect();
            let has_muted = project.session.cells.iter().any(|cell| {
                targets.contains(&cell.track) && session_cell_is_muted_clip(&cell.content)
            });
            if has_muted {
                project.session.cells.retain(|cell| {
                    !(targets.contains(&cell.track) && session_cell_is_muted_clip(&cell.content))
                });
            }
        }
    }
    Ok(Created::None)
}

#[cfg(test)]
mod tests;
