//! Separate the selected span from the audio that actually needs rendering.
//! Recheck the same source and placement proof during adoption.
use crate::{
    AudioDomainClock, AudioViewResizeOperation, BounceTrack, Clip, ClipFade, Invalid, Project,
    TrackId,
};
use std::sync::Arc;

pub(super) enum Consolidation {
    Retain(TrackId, Clip),
    Render {
        item: BounceTrack,
        placement_end: u64,
    },
}

impl Consolidation {
    pub(super) fn plan(
        project: &Project,
        track: TrackId,
        start: u64,
        placement_end: u64,
        mut clips: Vec<&Clip>,
    ) -> Result<Self, Invalid> {
        let mut end = placement_end;
        clips.sort_by_key(|clip| clip.start());
        let first = *clips.first().ok_or(Invalid("empty audio consolidation"))?;
        let mut cursor = first.start();
        let contiguous = clips.iter().all(|clip| {
            let adjacent = cursor == clip.start();
            let Some(stop) = clip.start().checked_add(clip.duration()) else {
                return false;
            };
            cursor = stop;
            adjacent && clip.asset() == first.asset() && clip.active() == first.active()
        });
        if contiguous && first.start() <= start && cursor >= end {
            if let Some(full) = continuous(project, &clips, first, cursor) {
                let fragment = if first.start() == start && cursor == end {
                    full
                } else {
                    let mut fragment = crate::edit::retained_audio_fragment(
                        &full,
                        start,
                        end,
                        full.id(),
                        project.tempo_map(),
                    )?;
                    if full.audio_edit().is_none() && !full.fade().is_neutral() {
                        let offset = full
                            .fade()
                            .offset()
                            .checked_add(start - full.start())
                            .ok_or(Invalid("audio fade offset overflow"))?;
                        fragment.fade = full.fade().with_offset(offset, end - start)?;
                    }
                    fragment
                };
                return Ok(Self::Retain(track, fragment));
            }
            // Identical frame-clock copies may restart processing or a fade
            // every cycle. Render one complete pass, including those edges.
            if clips.len() > 1
                && first.duration() < end - start
                && first
                    .audio_edit()
                    .is_none_or(|edit| matches!(edit.domain.clock, AudioDomainClock::Frames(_)))
                && clips.iter().skip(1).all(|c| {
                    let mut copy = first.clone();
                    copy.start = c.start();
                    same_audio(copy, c)
                })
            {
                end = start + first.duration();
            }
        }
        if end
            .checked_sub(start)
            .is_none_or(|n| n == 0 || n > crate::MAX_ARRANGEMENT_BOUNCE_FRAMES)
        {
            return Err(Invalid(
                "audio consolidation exceeds its finite render frame budget",
            ));
        }
        Ok(Self::Render {
            item: BounceTrack {
                source: crate::BounceSource::Arrangement,
                track,
                start,
                end,
                clips: clips.iter().map(|c| c.id()).collect(),
            },
            placement_end,
        })
    }
}

/// Compare independent placements without their names, colors or IDs.
/// A neutral fade's stored span and elapsed offset do not affect playback.
fn same_audio(mut candidate: Clip, original: &Clip) -> bool {
    candidate.id = original.id;
    candidate.name = Arc::clone(&original.name);
    candidate.flavor = original.flavor;
    if candidate.fade.is_neutral() && original.fade.is_neutral() {
        candidate.fade = original.fade;
    }
    if let (Some(edit), Some(other)) = (&mut candidate.edit, original.audio_edit())
        && edit.domain.fade.is_neutral()
        && other.domain.fade.is_neutral()
        && edit.domain.fade != other.domain.fade
    {
        Arc::make_mut(&mut Arc::make_mut(edit).domain).fade = other.domain.fade;
    }
    candidate == *original
}

/// Prove continuity against the actual split geometry, including the
/// source cursor, tempo projection, gain, direction and processing root.
fn continuous(project: &Project, clips: &[&Clip], first: &Clip, end: u64) -> Option<Clip> {
    if clips.len() == 1 {
        return first.repeats().then(|| first.clone());
    }
    if clips
        .iter()
        .all(|c| c.audio_edit().is_none() && c.fade().is_neutral())
    {
        let mut merged = first.clone();
        let period = first.source_length();
        if period != 0
            && clips.iter().all(|c| {
                c.gain() == first.gain()
                    && c.source_offset() == first.source_offset()
                    && c.source_length() == period
                    && (c.looping() || c.duration() <= period)
                    && (u128::from(first.source_phase()) + u128::from(c.start() - first.start()))
                        % u128::from(period)
                        == u128::from(c.source_phase())
            })
        {
            merged.duration = end - first.start();
            merged.looping = true;
            merged.fade = ClipFade::neutral(merged.duration).ok()?;
            return Some(merged);
        }
    }
    if !first.repeats() {
        return None;
    }
    let merged = crate::preview_audio_view_resize(
        first,
        project.tempo_map(),
        project.asset(first.asset())?.playback_frames(),
        AudioViewResizeOperation::OuterEnd { project_frame: end },
    )
    .ok()?;
    if merged.start() != first.start() || merged.duration() != end - first.start() {
        return None;
    }
    for clip in clips {
        let piece = crate::edit::retained_audio_fragment(
            &merged,
            clip.start(),
            clip.start() + clip.duration(),
            clip.id(),
            project.tempo_map(),
        )
        .ok()?;
        if !same_audio(piece, clip) {
            return None;
        }
    }
    Some(merged)
}
