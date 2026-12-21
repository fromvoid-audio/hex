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
                return Ok(Self::Retain(
                    track,
                    fragment(project.tempo_map(), &full, start, end)?,
                ));
            }
            // Identical frame-clock copies may restart processing or a fade
            // every cycle. Render one complete pass, including those edges.
            // A consolidated copy already owns the complete section program.
            if first.audio_sections().is_none()
                && clips.len() > 1
                && first.duration() < end - start
                && first.duration() <= crate::MAX_ARRANGEMENT_BOUNCE_FRAMES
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
            } else if let Some(merged) = sections(project, &clips, start, end)? {
                return Ok(Self::Retain(track, merged));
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
    // A copy retains the complete processing clock, event order and fades.
    // Compare the underlying pass independently of its outer repeat count.
    if first.audio_sections().is_some() {
        let domain = &first.audio_edit()?.domain;
        let period = domain.clock.length();
        if !clips.iter().all(|clip| {
            clip.duration().is_multiple_of(period)
                && clip.audio_sections().is_some()
                && clip.audio_edit().is_some_and(|edit| &edit.domain == domain)
        }) {
            return None;
        }
        let mut merged = first.clone();
        merged.duration = end - merged.start;
        merged.fade = ClipFade::neutral(merged.duration).ok()?;
        Arc::make_mut(merged.edit.as_mut()?).placement = Some(crate::AudioViewPlacement {
            mode: crate::AudioViewMode::Repeat,
            outer_length: AudioDomainClock::Frames(merged.duration),
            cycle_phase: 0,
        });
        return Some(merged);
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

/// Keep each authored pass (including its captured processing clock and fade)
/// as an independent read of the original media. Virtual cycles stay inside
/// the pass. There is no event or audio buffer per virtual occurrence.
fn sections(
    project: &Project,
    clips: &[&Clip],
    start: u64,
    end: u64,
) -> Result<Option<Clip>, Invalid> {
    use crate::{AudioClipEdit, AudioEvent, AudioEvents, ClipGain, RetainedAudioRoot};
    let first = clips[0];
    if clips.len() < 2 {
        return Ok(None);
    }
    let mut sources = Vec::new();
    let mut events = Vec::new();
    let mut append =
        |clip: &Clip, tempo: &Arc<crate::TempoMap>, position: u64| -> Result<(), Invalid> {
            let a = position.max(start);
            let b = position
                .checked_add(clip.duration())
                .ok_or(Invalid("audio section end overflow"))?
                .min(end);
            if a >= b {
                return Ok(());
            }
            if sources.len() >= crate::MAX_AUDIO_SECTIONS {
                return Err(Invalid(
                    "audio section metadata exceeds project storage capacity",
                ));
            }
            let id = sources.len() as u64 + 1;
            let part = fragment(
                tempo,
                clip,
                clip.start() + (a - position),
                clip.start() + (b - position),
            )?;
            sources
                .try_reserve(1)
                .map_err(|_| Invalid("audio section allocation failed"))?;
            events
                .try_reserve(1)
                .map_err(|_| Invalid("audio event allocation failed"))?;
            sources.push(RetainedAudioRoot {
                id,
                clip: part,
                tempo: Arc::clone(tempo),
            });
            events.push(AudioEvent {
                id,
                source: id,
                start: a - start,
                end: b - start,
                source_start: 0,
                active: clip.active(),
                gain: ClipGain::UNITY,
                fade: None,
            });
            Ok(())
        };
    let tempo = project.shared_tempo_map();
    for clip in clips {
        if clip.source_offset() != first.source_offset()
            || clip.source_length() != first.source_length()
        {
            return Ok(None);
        }
        if let Some(parts) = clip.audio_section_placements() {
            // This iterator describes one pass only. A different program
            // cannot be appended by silently dropping its later passes.
            if clip.repeats() {
                return Ok(None);
            }
            for (position, part) in parts {
                if part.clip.active() != clip.active()
                    || part.clip.source_offset() != first.source_offset()
                    || part.clip.source_length() != first.source_length()
                {
                    return Ok(None);
                }
                append(&part.clip, &part.tempo, position)?;
            }
        } else if clip.has_retained_audio_roots()
            || clip
                .audio_edit()
                .is_some_and(|edit| edit.repeat_period.is_some())
        {
            return Ok(None);
        } else {
            append(clip, &tempo, clip.start())?;
        }
    }
    let mut merged = first.clone();
    merged.start = start;
    merged.duration = end - start;
    merged.looping = false;
    merged.source_phase = 0;
    merged.gain = ClipGain::UNITY;
    merged.fade = ClipFade::neutral(merged.duration)?;
    let mut edit = AudioClipEdit::capture(&merged);
    Arc::make_mut(&mut edit.domain).events = Some(Arc::new(AudioEvents {
        next_id: events.len() as u64 + 1,
        events,
        sources,
        warp_sources: Vec::new(),
    }));
    merged.edit = Some(Arc::new(edit));
    Ok(merged.audio_sections().is_some().then_some(merged))
}

fn fragment(tempo: &crate::TempoMap, clip: &Clip, start: u64, end: u64) -> Result<Clip, Invalid> {
    if clip.start() == start && clip.duration() == end - start {
        return Ok(clip.clone());
    }
    let mut fragment = crate::edit::retained_audio_fragment(clip, start, end, clip.id(), tempo)?;
    if clip.audio_edit().is_none() && !clip.fade().is_neutral() {
        let offset = clip
            .fade()
            .offset()
            .checked_add(start - clip.start())
            .ok_or(Invalid("audio fade offset overflow"))?;
        fragment.fade = clip.fade().with_offset(offset, end - start)?;
    }
    Ok(fragment)
}
