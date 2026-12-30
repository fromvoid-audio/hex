//! The clip that plays right before a console scene, resolved on control.
use hex_project::{ClipId, Project, SceneId, SessionCellContent, TrackId};

/// A clip that can play now, on a track that its scene leaves alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreparedLeadIn {
    pub(crate) track: TrackId,
    pub(crate) clip: ClipId,
    pub(crate) length: LeadInLength,
}

/// How long the clip plays, on its own clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeadInLength {
    Beats(u64),
    Frames(u64),
}

pub(crate) fn prepare(project: &Project, scene: SceneId) -> Option<PreparedLeadIn> {
    let (track, clip, content) = project.playable_lead_in(scene)?;
    let length = match content {
        SessionCellContent::Midi(clip) => {
            let source = clip.source();
            let end = source.effective_end().raw();
            let start = source
                .source_start()
                .raw()
                .checked_add(clip.playback_offset().raw())?;
            LeadInLength::Beats(end.checked_sub(start)?)
        }
        SessionCellContent::Audio(clip) => LeadInLength::Frames(clip.placement().map_or(
            clip.source_end().checked_sub(clip.source_start())?,
            hex_project::Clip::duration,
        )),
        SessionCellContent::Stop => return None,
    };
    let empty = matches!(length, LeadInLength::Beats(0) | LeadInLength::Frames(0));
    (!empty).then_some(PreparedLeadIn {
        track,
        clip,
        length,
    })
}
