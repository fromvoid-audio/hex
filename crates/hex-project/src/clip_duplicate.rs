//! Whole-selection duplication beside the canonical group placement owner.
//!
//! The earliest selected start lands at the latest selected end. Groups with
//! only live beat placements translate in exact beats. Groups containing
//! frame-based, frozen or retained processing keep the existing
//! frame-displacement and warped-audio move policy, rounding the shared end
//! outward so quantization cannot overwrite a selected original. Gaps do not overwrite.
use crate::{
    BeatTime, ClipGroupContent, ClipGroupPosition, ClipGroupPreview, ClipId, Created, Invalid,
    MAX_CLIPS, Project,
};
use std::collections::BTreeSet;

pub(crate) fn apply(project: &mut Project, ids: Vec<ClipId>) -> Result<Created, Invalid> {
    apply_mode(project, ids, false)
}
pub(crate) fn apply_alias(project: &mut Project, ids: Vec<ClipId>) -> Result<Created, Invalid> {
    apply_mode(project, ids, true)
}
pub(crate) fn apply_alias_at(
    project: &mut Project,
    ids: Vec<ClipId>,
    anchor: ClipId,
    track: crate::TrackId,
    position: ClipGroupPosition,
) -> Result<Created, Invalid> {
    let incoming = project.preview_clip_group_move(&ids, anchor, track, position)?;
    place_incoming(project, incoming, true, true)
}

pub(crate) fn apply_alias_to_new_tracks(
    project: &mut Project,
    ids: Vec<ClipId>,
    anchor: ClipId,
    before_track: Option<crate::TrackId>,
    position: ClipGroupPosition,
    initial_gain: Option<f32>,
) -> Result<Created, Invalid> {
    let inserted = crate::clip_group::insert_new_tracks_for_group(
        project,
        &ids,
        anchor,
        before_track,
        position,
        initial_gain,
        false,
    )?;
    place_incoming(project, inserted.planned, true, true)
}
fn apply_mode(project: &mut Project, ids: Vec<ClipId>, alias: bool) -> Result<Created, Invalid> {
    if ids.is_empty() || ids.len() > MAX_CLIPS {
        return Err(Invalid("clip duplication exceeds project limits"));
    }
    let selected = ids.iter().copied().collect::<BTreeSet<_>>();
    if selected.len() != ids.len() {
        return Err(Invalid("clip duplication contains duplicate ids"));
    }
    let mut found = 0;
    let mut frame_anchor = None;
    let mut frame_start = u64::MAX;
    let mut frame_end = 0;
    let mut beat_start = u64::MAX;
    let mut beat_end = 0;
    for track in project.tracks() {
        for clip in track.clips().iter().filter(|c| selected.contains(&c.id())) {
            found += 1;
            // Inverting each rounded destination frame loses the fractional
            // beat remainder. Repeated duplicates would accumulate that error.
            if let Some(edit) = clip.audio_edit()
                && edit.processing_projection.is_none()
                && let Some(start) = edit.live_musical_start()
            {
                let length = edit
                    .placement
                    .map_or(edit.view_end - edit.view_start, |p| p.outer_length.length());
                beat_start = beat_start.min(start.raw());
                beat_end = beat_end.max(
                    start
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("duplicate audio beat end overflow"))?,
                );
            } else {
                frame_anchor.get_or_insert((clip.id(), track.id(), clip.start()));
            }
            frame_start = frame_start.min(clip.start());
            frame_end = frame_end.max(
                clip.start()
                    .checked_add(clip.duration())
                    .ok_or(Invalid("duplicate audio end overflow"))?,
            );
        }
        for clip in track
            .midi_clips()
            .iter()
            .filter(|c| selected.contains(&c.id()))
        {
            found += 1;
            beat_start = beat_start.min(clip.start().raw());
            beat_end = beat_end.max(
                clip.start()
                    .raw()
                    .checked_add(clip.length().raw())
                    .ok_or(Invalid("duplicate midi end overflow"))?,
            );
        }
    }
    if found != ids.len() {
        return Err(Invalid("selected arrangement clip no longer exists"));
    }
    let incoming = if let Some((anchor, track, start)) = frame_anchor {
        for row in project.tracks() {
            for clip in row
                .midi_clips()
                .iter()
                .filter(|c| selected.contains(&c.id()))
            {
                frame_start = frame_start.min(project.tempo_map().beat_to_frame(clip.start())?);
                let end = BeatTime::from_raw(
                    clip.start()
                        .raw()
                        .checked_add(clip.length().raw())
                        .ok_or(Invalid("duplicate midi end overflow"))?,
                );
                let mut end_frame = project.tempo_map().beat_to_frame(end)?;
                if project.tempo_map().frame_to_beat(end_frame)? < end {
                    end_frame = end_frame
                        .checked_add(1)
                        .ok_or(Invalid("duplicate midi end frame overflow"))?;
                }
                frame_end = frame_end.max(end_frame);
            }
        }
        let span = frame_end
            .checked_sub(frame_start)
            .filter(|span| *span > 0)
            .ok_or(Invalid("duplicate selection has no positive extent"))?;
        let destination = start
            .checked_add(span)
            .ok_or(Invalid("duplicate destination overflow"))?;
        project.preview_clip_group_move(
            &ids,
            anchor,
            track,
            ClipGroupPosition::Audio(destination),
        )?
    } else {
        let span = beat_end
            .checked_sub(beat_start)
            .filter(|span| *span > 0)
            .ok_or(Invalid("duplicate selection has no positive beat extent"))?;
        let mut incoming = Vec::new();
        incoming
            .try_reserve_exact(ids.len())
            .map_err(|_| Invalid("could not reserve duplicate clip metadata"))?;
        for track in project.tracks() {
            for clip in track.clips().iter().filter(|c| selected.contains(&c.id())) {
                let mut copy = clip.clone();
                let edit = copy
                    .audio_edit_mut()
                    .ok_or(Invalid("musical audio edit missing"))?;
                let start = edit
                    .live_musical_start()
                    .ok_or(Invalid("musical audio start missing"))?;
                edit.timing = crate::AudioClipTiming::Musical(crate::clip_group::shifted_beat(
                    start,
                    i128::from(span),
                )?);
                crate::audio_edit::project_clip(&mut copy, project.tempo_map())?;
                incoming.push(ClipGroupPreview {
                    track: track.id(),
                    content: ClipGroupContent::Audio(copy),
                });
            }
            for clip in track
                .midi_clips()
                .iter()
                .filter(|c| selected.contains(&c.id()))
            {
                let start = BeatTime::from_raw(
                    clip.start()
                        .raw()
                        .checked_add(span)
                        .ok_or(Invalid("duplicate midi start overflow"))?,
                );
                crate::midi::validate_clip(start, clip.length())?;
                let end = BeatTime::from_raw(
                    start
                        .raw()
                        .checked_add(clip.length().raw())
                        .ok_or(Invalid("duplicate midi end overflow"))?,
                );
                project.tempo_map().beat_to_frame(end)?;
                let mut copy = clip.clone();
                copy.start = start;
                incoming.push(ClipGroupPreview {
                    track: track.id(),
                    content: ClipGroupContent::Midi(copy),
                });
            }
        }
        incoming
    };
    place_incoming(project, incoming, alias, false)
}

fn place_incoming(
    project: &mut Project,
    mut incoming: Vec<ClipGroupPreview>,
    alias: bool,
    protect_originals: bool,
) -> Result<Created, Invalid> {
    if alias {
        for member in &mut incoming {
            crate::clip_alias_commands::prepare_link(project, member)?;
        }
        return crate::clip_group::place_linked_copy(project, incoming, protect_originals);
    }
    let created = crate::clip_group::place_batch(project, incoming, &[])?;
    crate::clip_group::validate_replacement(project)?;
    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Editor};

    #[test]
    fn apply_rejects_empty_and_duplicate_selections() {
        let mut project = Project::new(48_000).unwrap();
        assert!(apply(&mut project, Vec::new()).is_err());
        assert!(apply(&mut project, vec![ClipId(1), ClipId(1)]).is_err());
    }

    #[test]
    fn musical_audio_and_midi_duplicate_at_the_same_exact_beat() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "pulse".into(),
                path: "pulse.wav".into(),
                sample_rate: 48_000,
                frames: 24_000,
            }))
            .unwrap()
        else {
            panic!("import")
        };
        let warp = crate::default_audio_warp(
            editor.project().clip(clip).unwrap(),
            editor.project().tempo_map(),
            crate::WarpMode::RePitch,
        )
        .unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::SetAudioClipWarp {
                clip,
                settings: Some(warp),
            }))
            .unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "notes".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(notes) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::ONE,
            }))
            .unwrap()
        else {
            panic!("notes")
        };
        editor
            .execute(Command::from(crate::TrackCommand::SetProjectTempo {
                tempo: crate::Tempo::new(140_000_000).unwrap(),
            }))
            .unwrap();
        let mut before = editor.project().snapshot();
        editor
            .execute(Command::from(crate::ClipCommand::DuplicateClips(vec![
                clip, notes,
            ])))
            .unwrap();
        let tracks = editor.project().tracks();
        assert_eq!(
            tracks[0].clips()[1]
                .audio_edit()
                .unwrap()
                .live_musical_start(),
            Some(BeatTime::ONE)
        );
        assert_eq!(tracks[1].midi_clips()[1].start(), BeatTime::ONE);
        let after = editor.project().snapshot();
        assert!(editor.undo());
        before.next_id = after.next_id; // Undo never recycles allocated clip IDs.
        assert_eq!(editor.project().snapshot(), before);
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), after);
    }

    #[test]
    fn duplicating_midi_clip_places_copy_at_original_end() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "m".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(original) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::from_quarters(1).unwrap(),
                length: BeatTime::from_quarters(3).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        let Created::Clips { first: copy_id, .. } = editor
            .execute(Command::from(crate::ClipCommand::DuplicateClips(vec![
                original,
            ])))
            .unwrap()
        else {
            panic!("copies")
        };
        let copy = editor.project().midi_clip(copy_id).unwrap();
        assert_eq!(copy.start(), BeatTime::from_quarters(4).unwrap());
        assert_eq!(copy.length(), BeatTime::from_quarters(3).unwrap());
    }
}
