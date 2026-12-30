//! Song-wide insertion, removal and copy-insertion planned from one original state.
//! Growth adds empty time, shrink/delete removes a half-open interval and closes
//! time, and duplicate inserts a copy after its source. Leading-edge resize keeps
//! marker start fixed and changes the prefix; trailing-edge resize changes the
//! suffix. No operation stretches samples. Musical loop bounds and stopped cursor
//! retain their beat positions, as for reorder. Empty time holds the preceding
//! tempo/meter/gain until the original right-hand state resumes. Every fragment
//! retains original processing/source custody and one Editor transaction owns
//! publication/history or complete refusal.

use super::*;

mod clips;
mod gain_lane;
mod maps;
mod operations;
mod preview;

pub(super) use self::clips::{
    FrameSplice, assign_note_ids, resolve_midi_slice, transform_audio, transform_midi,
};
pub(super) use self::gain_lane::transform_gain_lane;
pub(super) use self::maps::{seam, transformed_loop};
pub(super) use self::operations::{
    copy_section, delete, delete_time, duplicate, duplicate_at, duplicate_colored, resize,
    resize_isolated,
};
pub use self::preview::SectionSplicePreview;
pub(super) use self::preview::{
    preview_delete, preview_delete_time, preview_duplicate, preview_duplicate_at,
    preview_duplicate_in, preview_isolated, preview_resize, preview_resize_parts,
};

#[derive(Clone, Copy)]
pub(super) enum Transform {
    Insert {
        at: BeatTime,
        end: BeatTime,
        length: u64,
    },
    Delete {
        start: BeatTime,
        end: BeatTime,
    },
    Duplicate {
        start: BeatTime,
        end: BeatTime,
    },
}

impl Transform {
    fn start(self) -> BeatTime {
        match self {
            Self::Insert { at, .. } => at,
            Self::Delete { start, .. } | Self::Duplicate { start, .. } => start,
        }
    }

    fn end(self) -> BeatTime {
        match self {
            Self::Insert { end, .. } => end,
            Self::Delete { end, .. } | Self::Duplicate { end, .. } => end,
        }
    }

    fn length(self) -> u64 {
        match self {
            Self::Insert { length, .. } => length,
            _ => self.end().raw() - self.start().raw(),
        }
    }

    fn map_position(self, beat: BeatTime) -> Result<BeatTime, Invalid> {
        let b = beat.raw();
        let s = self.start().raw();
        let e = self.end().raw();
        let len = self.length();
        let mapped = match self {
            Self::Insert { .. } if b >= s => b
                .checked_add(len)
                .ok_or(Invalid("section insertion position overflow"))?,
            Self::Insert { .. } => b,
            Self::Delete { .. } if b >= e => b
                .checked_sub(len)
                .ok_or(Invalid("section deletion position underflow"))?,
            Self::Delete { .. } if b > s => s,
            Self::Delete { .. } => b,
            Self::Duplicate { .. } if b >= e => b
                .checked_add(len)
                .ok_or(Invalid("section duplication position overflow"))?,
            Self::Duplicate { .. } => b,
        };
        Ok(BeatTime::from_raw(mapped))
    }

    fn frame_map(self, frame: u64, start: u64, end: u64) -> Result<Option<u64>, Invalid> {
        let len = end
            .checked_sub(start)
            .filter(|length| *length > 0)
            .ok_or(Invalid(
                "section interval must contain at least one audio frame",
            ))?;
        match self {
            Self::Insert { .. } if frame >= start => Ok(Some(
                frame
                    .checked_add(len)
                    .ok_or(Invalid("section insertion frame overflow"))?,
            )),
            Self::Insert { .. } => Ok(Some(frame)),
            Self::Delete { .. } if start <= frame && frame < end => Ok(None),
            Self::Delete { .. } if frame >= end => Ok(Some(
                frame
                    .checked_sub(len)
                    .ok_or(Invalid("section deletion frame underflow"))?,
            )),
            Self::Delete { .. } => Ok(Some(frame)),
            Self::Duplicate { .. } if frame >= end => Ok(Some(
                frame
                    .checked_add(len)
                    .ok_or(Invalid("section duplication frame overflow"))?,
            )),
            Self::Duplicate { .. } => Ok(Some(frame)),
        }
    }
}

#[derive(Clone)]
enum TransformPurpose {
    Delete(SectionId),
    DeleteRange { start: BeatTime, end: BeatTime },
    Resize(SectionId, BeatTime, BeatTime),
    Duplicate(SectionId, ArrangementSection),
}

fn section_index(project: &Project, id: SectionId) -> Result<usize, Invalid> {
    project
        .arrangement_sections
        .iter()
        .position(|section| section.id == id)
        .ok_or(Invalid("arrangement section no longer exists"))
}
