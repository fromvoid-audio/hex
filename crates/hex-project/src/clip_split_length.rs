//! Cuts that would leave pieces below the minimum clip length.
//!
//! Direct splits and range activation discard short pieces in the same edit.
//! When none would be long enough, preserve that original clip.
use crate::clip_length::TOO_SHORT;
use crate::{ClipCommand, ClipId, Command, Created, Invalid, MidiCommand, Project};

impl Command {
    fn can_drop_short_pieces(&self) -> bool {
        let command = self.unwrap_auto_group_color().unwrap_locked();
        matches!(
            command.as_clip(),
            Some(
                ClipCommand::SplitClip { .. }
                    | ClipCommand::SplitWithAutoFade { .. }
                    | ClipCommand::SplitTracksAtFrame { .. }
                    | ClipCommand::SplitTimeRange { .. }
                    | ClipCommand::SetTimeRangeActive { .. }
            )
        ) || matches!(command.as_midi(), Some(MidiCommand::SplitMidiClip { .. }))
    }
}

impl Project {
    /// Check a direct editor request, or return the edit to run in its place.
    pub fn resolve_clip_edit_length(&self, command: &Command) -> Result<Option<Command>, Invalid> {
        match self.validate_clip_edit_length(command) {
            Err(error) if error == TOO_SHORT && command.can_drop_short_pieces() => Ok(Some(
                ClipCommand::SplitWithoutShortPieces(Box::new(command.clone())).into(),
            )),
            result => result.map(|()| None),
        }
    }
}

pub(crate) fn apply(project: &mut Project, split: Command) -> Result<Created, Invalid> {
    if !split.can_drop_short_pieces() {
        return Err(Invalid(
            "only a split or range activation can remove short pieces",
        ));
    }
    let activation = matches!(
        split.unwrap_auto_group_color().unwrap_locked().as_clip(),
        Some(ClipCommand::SetTimeRangeActive { .. })
    );
    let mut candidate = project.clone();
    candidate.apply(split)?;
    let tempo = project.tempo_map();
    let mut cut = false;
    for (old, new) in project.tracks.iter().zip(&mut candidate.tracks) {
        if old.ptr_eq(new) {
            continue;
        }
        cut |= remove_short_pieces(
            old.clips(),
            &mut new.content.audio_clips,
            |clip| clip.id,
            |clip, id| clip.id = id,
            |clip| {
                let end = clip
                    .start()
                    .checked_add(clip.duration())
                    .ok_or(Invalid("clip end overflow"))?;
                tempo.keep_frame_fragment(clip.start(), end, 0)
            },
        )?;
        cut |= remove_short_pieces(
            old.midi_clips(),
            &mut new.content.midi_clips,
            |clip| clip.id,
            |clip, id| clip.id = id,
            |clip| tempo.keep_midi_piece(clip.start(), clip.length()),
        )?;
    }
    if !cut {
        if !activation {
            return Err(TOO_SHORT);
        }
        // A whole clip or a group mute can still have changed on another row.
        if candidate.tracks() == project.tracks() {
            return Ok(Created::None);
        }
    }
    *project = candidate;
    Ok(Created::None)
}

/// Splitting puts new pieces directly after the piece that keeps the clip's
/// identity. Return whether any clip was really cut.
fn remove_short_pieces<C: Clone>(
    old: &[C],
    clips: &mut Vec<C>,
    id: impl Fn(&C) -> ClipId,
    set_id: impl Fn(&mut C, ClipId),
    long_enough: impl Fn(&C) -> Result<bool, Invalid>,
) -> Result<bool, Invalid> {
    let mut kept = Vec::new();
    kept.try_reserve_exact(clips.len())
        .map_err(|_| Invalid("could not reserve split clips"))?;
    let mut pieces = std::mem::take(clips).into_iter().peekable();
    let mut cut = false;
    for (index, original) in old.iter().enumerate() {
        let next = old.get(index + 1).map(&id);
        let first = kept.len();
        let mut count = 0_usize;
        while let Some(mut piece) = pieces.next_if(|piece| Some(id(piece)) != next) {
            count += 1;
            // An intact clip may have changed its active flag, including an
            // imported one-shot shorter than the minimum legal cut.
            let intact = count == 1 && pieces.peek().map(&id) == next;
            if intact || long_enough(&piece)? {
                // The first survivor stays the same clip, so selection holds.
                if kept.len() == first {
                    set_id(&mut piece, id(original));
                }
                kept.push(piece);
            }
        }
        if kept.len() == first {
            kept.push(original.clone());
        } else if count > 1 {
            cut = true;
        }
    }
    *clips = kept;
    Ok(cut)
}
