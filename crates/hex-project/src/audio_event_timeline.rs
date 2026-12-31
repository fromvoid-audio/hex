//! Signed audio event placement with a retained source read.
//!
//! A grouped container's events read independently retained roots by finite
//! output frame, so its frame clock is only a placement extent. Placing an event
//! past the end grows that clock; placing it before the origin shifts every
//! event, the clip window and the container fade start later by the same lead,
//! so project time, PCM and the visible window are unchanged.
//!
//! A plain one-shot can use a grouped retained source. Raw frame source
//! loops and unwarped processing keep their source clock: source samples at a
//! fixed input coordinate do not depend on the destination extent. Finite and
//! directed frame views translate their crop coordinates with the events;
//! their duration, direction and cycle phase remain fixed. Musical roots with
//! a direct read retain a source span at the original processing origin, even
//! when the destination grows beyond a finite or repeating scope. One-shot
//! frame roots have a separate sparse horizon. Other transform roots keep the
//! dense processing cap.
use crate::{
    AudioClipEdit, AudioClipFadeClock, AudioClipTiming, AudioDomainClock, AudioEventEdit,
    AudioEvents, BeatTime, Clip, ClipFade, ClipGain, ClipId, Invalid, MusicalEventSource, Project,
    audio_edit::{MAX_AUDIO_DOMAIN_FRAMES, MAX_SPARSE_AUDIO_TIMELINE_FRAMES, project_clip},
};
use std::sync::Arc;

/// Prepare the exact canonical candidate without touching the live project.
pub(crate) fn prepare(
    project: &Project,
    clip: ClipId,
    operation: &AudioEventEdit,
) -> Result<Clip, Invalid> {
    let original = project
        .editable_audio_clip(clip)
        .ok_or(Invalid("clip no longer exists"))?;
    let edit = original.audio_event_root();
    let events = original.editable_audio_events()?;
    let direct_bounds = if edit.placement.is_some()
        || !events.sources.is_empty()
        || edit.domain.musical_event_source.is_some()
    {
        (0, edit.domain.clock.length())
    } else {
        (edit.view_start, edit.view_end)
    };
    if let AudioEventEdit::Duplicate { event, start } = *operation {
        let source = events
            .events
            .iter()
            .find(|item| item.id == event)
            .ok_or(Invalid("audio event no longer exists"))?;
        if u64::try_from(start).is_ok_and(|start| {
            start >= direct_bounds.0
                && start
                    .checked_add(source.length())
                    .is_some_and(|end| end <= direct_bounds.1)
        }) {
            let next = events.edited(operation.clone(), edit.domain.clock.length())?;
            return finish_candidate(project, original, edit, next);
        }
    }
    if let AudioEventEdit::DuplicateRange {
        start,
        end,
        destination,
    } = *operation
    {
        let length = edit.domain.clock.length();
        if start >= end || end > length {
            return Err(Invalid("invalid audio event duplicate range"));
        }
        if !events
            .events
            .iter()
            .any(|event| event.start < end && start < event.end)
        {
            return Err(Invalid("selected range contains no audio events"));
        }
        let span = end - start;
        if u64::try_from(destination).is_ok_and(|dest| {
            dest >= direct_bounds.0
                && dest
                    .checked_add(span)
                    .is_some_and(|dest_end| dest_end <= direct_bounds.1)
        }) {
            let next = events.edited(operation.clone(), length)?;
            return finish_candidate(project, original, edit, next);
        }
    }
    let length = edit.domain.clock.length();
    let (old_start, span, start) = match *operation {
        AudioEventEdit::PlaceSelection {
            events: ref ids,
            delta,
            ..
        } => {
            let items = events.selected_events(ids)?;
            let first = items
                .first()
                .ok_or(Invalid("empty audio event selection"))?
                .start;
            let end = items
                .last()
                .ok_or(Invalid("empty audio event selection"))?
                .end;
            let start = i64::try_from(i128::from(first) + i128::from(delta))
                .map_err(|_| Invalid("audio event placement overflow"))?;
            if first
                .checked_add_signed(delta)
                .is_some_and(|pos| pos >= direct_bounds.0)
                && end
                    .checked_add_signed(delta)
                    .is_some_and(|pos| pos <= direct_bounds.1)
            {
                let next = events.edited(operation.clone(), length)?;
                return finish_candidate(project, original, edit, next);
            }
            (first, end - first, start)
        }
        AudioEventEdit::Place { event, start } | AudioEventEdit::Duplicate { event, start } => {
            let moved = events
                .events
                .iter()
                .find(|e| e.id == event)
                .ok_or(Invalid("audio event no longer exists"))?;
            (moved.start, moved.length(), start)
        }
        AudioEventEdit::PlaceRange {
            start,
            end,
            destination,
            ..
        }
        | AudioEventEdit::DuplicateRange {
            start,
            end,
            destination,
        } if start < end && end <= length => (start, end - start, destination),
        _ => return Err(Invalid("invalid audio event placement range")),
    };
    if !matches!(
        operation,
        AudioEventEdit::Duplicate { .. } | AudioEventEdit::DuplicateRange { .. }
    ) && i128::from(start) == i128::from(old_start)
    {
        return Ok(original.clone());
    }
    let (mut edit, mut events) = placement_timeline(project, original, edit, events)?;
    let lead = if start < 0 { start.unsigned_abs() } else { 0 };
    // Linked peers share events but keep independent view and loop origins.
    if lead > 0 && project.clip_alias(clip).is_some() {
        return Err(Invalid(
            "audio event placement cannot shift a linked source origin",
        ));
    }
    let destination = u64::try_from(i128::from(start) + i128::from(lead))
        .map_err(|_| Invalid("audio event placement overflow"))?;
    let end = destination
        .checked_add(span)
        .ok_or(Invalid("audio event placement overflow"))?;
    let limit = if edit.plain_frame_event_root() && project.clip_alias(clip).is_none() {
        MAX_SPARSE_AUDIO_TIMELINE_FRAMES
    } else {
        MAX_AUDIO_DOMAIN_FRAMES
    };
    let timeline = extend_timeline(&mut edit, &mut events, lead, end, limit)?;
    let mut next = match *operation {
        // Extending to the left shifts all members and their destinations
        // equally, so the signed translation is invariant under rebasing.
        AudioEventEdit::PlaceSelection { .. } => events.edited(operation.clone(), timeline)?,
        AudioEventEdit::Place { event, .. } => events.edited(
            AudioEventEdit::Move {
                event,
                start: destination,
            },
            timeline,
        )?,
        AudioEventEdit::Duplicate { event, .. } => events.edited(
            AudioEventEdit::Duplicate {
                event,
                start: i64::try_from(destination)
                    .map_err(|_| Invalid("audio event duplicate destination overflow"))?,
            },
            timeline,
        )?,
        AudioEventEdit::DuplicateRange { .. } => events.edited(
            AudioEventEdit::DuplicateRange {
                start: old_start + lead,
                end: old_start + lead + span,
                destination: i64::try_from(destination)
                    .map_err(|_| Invalid("audio event duplicate destination overflow"))?,
            },
            timeline,
        )?,
        _ => events.place_range(
            old_start + lead,
            old_start + lead + span,
            destination,
            timeline,
        )?,
    };
    if let AudioEventEdit::PlaceRange {
        fade_ms: Some(ms), ..
    } = *operation
    {
        next.fade_new_edges(&events, &edit, project.tempo_map(), ms, |at| {
            if (destination..end).contains(&at) {
                old_start + lead + (at - destination)
            } else {
                at
            }
        })?;
    }
    finish_candidate(project, original, edit, next)
}

/// Shift all retained reads together without carving the visible crop.
pub(crate) fn prepend_slide_silence(
    clip: &Clip,
    edit: &mut AudioClipEdit,
    lead: u64,
) -> Result<(), Invalid> {
    let mut events = clip.audio_events();
    match edit.domain.clock {
        AudioDomainClock::Frames(_) => check_timeline(edit)?,
        AudioDomainClock::Beats(_) if !events.sources.is_empty() => {
            return Err(Invalid("musical slide needs a direct source"));
        }
        _ => {}
    }
    extend_timeline(edit, &mut events, lead, 0, MAX_AUDIO_DOMAIN_FRAMES)?;
    Arc::make_mut(&mut edit.domain).events = Some(Arc::new(events));
    Ok(())
}

pub(crate) fn extend_timeline(
    edit: &mut AudioClipEdit,
    events: &mut AudioEvents,
    lead: u64,
    end: u64,
    limit: u64,
) -> Result<u64, Invalid> {
    let length = edit.domain.clock.length();
    let musical = matches!(edit.domain.clock, AudioDomainClock::Beats(_));
    let timeline = length
        .checked_add(lead)
        .map(|shifted| shifted.max(end))
        .filter(|timeline| musical || *timeline <= limit)
        .ok_or(Invalid(
            "audio event placement exceeds its bounded timeline",
        ))?;
    if lead > 0 {
        for event in &mut events.events {
            event.start += lead;
            event.end += lead;
        }
        edit.view_start += lead;
        edit.view_end += lead;
        if let Some((ls, le)) = edit.loop_range.as_mut() {
            *ls += lead;
            *le += lead;
        }
        if let Some(content) = edit.content_view.as_mut() {
            content.base_view_start += lead;
            content.base_view_end += lead;
        }
    }
    if musical
        && lead > 0
        && let Some(projection) = &mut edit.processing_projection
    {
        Arc::make_mut(projection).origin_beat_raw -= i128::from(lead);
    }
    let domain = Arc::make_mut(&mut edit.domain);
    if domain.fade_clock == AudioClipFadeClock::LegacyRoot {
        domain.fade_start += lead;
        if let Some(fade) = &mut domain.fade_projection {
            fade.local_start_raw += lead;
        }
    }
    if musical {
        let source = domain
            .musical_event_source
            .get_or_insert(MusicalEventSource {
                zero_in_destination: 0,
                length: BeatTime::from_raw(length),
            });
        source.zero_in_destination += lead;
        domain.clock = AudioDomainClock::Beats(BeatTime::from_raw(timeline));
    } else {
        if lead != 0 && domain.grouped_gain_frames().is_some() {
            for point in &mut domain.source_gain {
                point.frame = point
                    .frame
                    .checked_add(lead)
                    .ok_or(Invalid("group gain frame overflow"))?;
            }
        }
        domain.clock = AudioDomainClock::Frames(timeline);
    }
    Ok(timeline)
}

fn finish_candidate(
    project: &Project,
    original: &Clip,
    mut edit: AudioClipEdit,
    next: AudioEvents,
) -> Result<Clip, Invalid> {
    Arc::make_mut(&mut edit.domain).events = Some(Arc::new(next));
    let mut candidate = original.clone();
    candidate.edit = Some(Arc::new(edit));
    project_clip(&mut candidate, project.tempo_map())?;
    let asset = project
        .asset(candidate.asset())
        .ok_or(Invalid("audio event source missing"))?;
    candidate
        .audio_edit()
        .ok_or(Invalid("audio domain missing"))?
        .validate(&candidate, project.tempo_map(), asset.playback_frames())?;
    if (candidate.start(), candidate.duration()) != (original.start(), original.duration()) {
        return Err(Invalid(
            "audio event placement must not move its clip window",
        ));
    }
    Ok(candidate)
}

// The editable (view-carved) events keep their original source clock.
fn placement_timeline(
    project: &Project,
    clip: &Clip,
    mut edit: AudioClipEdit,
    mut events: AudioEvents,
) -> Result<(AudioClipEdit, AudioEvents), Invalid> {
    if matches!(edit.domain.clock, AudioDomainClock::Beats(_)) {
        if edit.content_view.is_some()
            || !events.sources.is_empty()
            || project.clip_alias(clip.id()).is_some()
        {
            return Err(Invalid(
                "musical event placement needs an unlinked direct root",
            ));
        }
        return Ok((edit, events));
    }
    check_timeline(&edit)?;
    if !events.sources.is_empty()
        || edit.domain.looping
        || edit.domain.pitch_cents != 0
        || !edit.domain.source_gain.is_empty()
        || edit.placement.is_some()
        || edit.content_view.is_some()
    {
        return Ok((edit, events));
    }
    let domain = &edit.domain;
    let length = domain.clock.length();
    let mut root = clip.clone();
    root.active = true;
    root.edit = None;
    root.duration = length;
    root.source_offset = domain.source_offset;
    root.source_length = domain.source_length;
    root.looping = false;
    root.source_phase = 0;
    root.gain = ClipGain::UNITY;
    root.fade = ClipFade::neutral(length)?;
    let root = project.restore_retained_audio_root(
        1,
        root.retained_snapshot(),
        Arc::clone(&project.tempo_map),
    )?;
    events.sources = vec![root];
    for event in &mut events.events {
        event.source = 1;
    }
    Arc::make_mut(&mut edit.domain).events = Some(Arc::new(events.clone()));
    Ok((edit, events))
}

// Shared admission for canonical writes, whole-clip previews and navigation.
fn check_timeline(edit: &AudioClipEdit) -> Result<(), Invalid> {
    if !matches!(edit.domain.clock, AudioDomainClock::Frames(_))
        || !matches!(edit.timing, AudioClipTiming::Frames)
        || edit.processing_projection.is_some()
        || edit.domain.warp_enabled
    {
        return Err(Invalid(
            "free audio event placement needs an unwarped frame clip",
        ));
    }
    Ok(())
}
impl Clip {
    /// Maximum proved frame extent for free event placement in the editor. Navigation may
    /// reveal this finite space without allocating or extending the source.
    pub fn audio_event_placement_limit(&self) -> Option<u64> {
        let root = self.audio_event_root();
        check_timeline(&root).ok()?;
        if root.domain.clock.length() > MAX_AUDIO_DOMAIN_FRAMES
            && !root.accepts_projected_extent(root.domain.clock.length(), self)
        {
            return None;
        }
        Some(if root.frame_event_root_shape() {
            MAX_SPARSE_AUDIO_TIMELINE_FRAMES
        } else {
            MAX_AUDIO_DOMAIN_FRAMES
        })
    }
}

#[cfg(test)]
#[path = "audio_event_timeline_tests.rs"]
mod tests;
