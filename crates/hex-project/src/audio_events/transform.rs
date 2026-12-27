//! A transformed read owns a finite clip, with independent playback timing.
//! Prepare the complete candidate before replacing any sibling events.
use super::*;
use crate::{
    AudioDomainClock, AudioViewResizeOperation as Resize, TrimEdge, audio_edit, audio_event_group,
};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioEventTransform {
    /// Extend each read by one original cycle.
    LoopSelection {
        events: Vec<u64>,
    },
    /// Capture the interval, including silence, as one repeating read.
    LoopRange {
        start: u64,
        end: u64,
    },
    Loop {
        event: u64,
        start: u64,
        end: u64,
    },
    Stretch {
        event: u64,
        start: u64,
        end: u64,
    },
    /// Advance the source cursor in playback frames under a fixed gate.
    Slide {
        events: Vec<u64>,
        ticks: i64,
    },
}

impl AudioEventTransform {
    pub fn targets(&self, event: AudioEvent) -> bool {
        match self {
            Self::LoopSelection { events } | Self::Slide { events, .. } => {
                events.contains(&event.id)
            }
            Self::LoopRange { start, .. } => event.start == *start,
            Self::Loop { event: id, .. } | Self::Stretch { event: id, .. } => *id == event.id,
        }
    }
}

pub(crate) fn prepare(
    project: &Project,
    original: &Clip,
    operation: &AudioEventTransform,
) -> Result<Clip, Invalid> {
    use AudioEventTransform as Transform;
    let before = original.audio_event_root();
    let frame = |at| before.root_frame_at(at, project.tempo_map());
    let grouped;
    let grouped_id;
    let (source, ids): (&Clip, &[u64]) = match operation {
        &Transform::LoopRange { start, end } => {
            grouped = audio_event_group::prepare(project, original.id(), start, end)?;
            let target = if grouped.audio_event_root().domain.clock != before.domain.clock {
                frame(start)?
            } else {
                start
            };
            let event = grouped
                .audio_events()
                .events
                .into_iter()
                .find(|e| e.start == target)
                .ok_or(Invalid("audio loop range is missing"))?;
            grouped_id = event.id;
            (&grouped, std::slice::from_ref(&grouped_id))
        }
        Transform::LoopSelection { events } | Transform::Slide { events, .. } => (original, events),
        Transform::Loop { event, .. } | Transform::Stretch { event, .. } => {
            (original, std::slice::from_ref(event))
        }
    };
    let mut edit = source.audio_event_root();
    let mut events = source.editable_audio_events()?;
    let selected = events
        .selected_events(ids)?
        .into_iter()
        .map(|event| event.id)
        .collect::<BTreeSet<_>>();
    processing::promote_sources(project, source, &mut edit, &mut events)?;
    let mut changed = Vec::with_capacity(selected.len());
    let mut previous_end = 0;
    for index in 0..events.events.len() {
        let mut item = events.events[index];
        if !selected.contains(&item.id) {
            continue;
        }
        let source_index = events
            .sources
            .iter()
            .position(|root| root.id == item.source)
            .ok_or(Invalid("audio event source is missing"))?;
        let root = &events.sources[source_index];
        let child = transform_read(project, &before, root, &mut item, operation)?;
        if item.start < previous_end {
            return Err(Invalid("selected audio event loops would overlap"));
        }
        previous_end = item.end;
        project.restore_retained_audio_root(
            root.id,
            child.retained_snapshot(),
            Arc::clone(&root.tempo),
        )?;
        events.install_source(index, source_index, child)?;
        item.source = events.events[index].source;
        changed.push(item);
    }
    if previous_end > edit.domain.clock.length() {
        crate::audio_event_timeline::extend_timeline(
            &mut edit,
            &mut events,
            0,
            previous_end,
            audio_edit::MAX_AUDIO_DOMAIN_FRAMES,
        )?;
    }
    events.events.retain(|e| !selected.contains(&e.id));
    for event in &changed {
        events.carve(event.start, event.end)?;
    }
    events.events.extend(changed);
    events.events.sort_unstable_by_key(|e| e.start);
    events.validate(edit.domain.clock.length())?;
    audio_event_group::finish_candidate(project, original, edit, events)
}

fn transform_read(
    project: &Project,
    before: &AudioClipEdit,
    root: &RetainedAudioRoot,
    item: &mut AudioEvent,
    operation: &AudioEventTransform,
) -> Result<Clip, Invalid> {
    use AudioEventTransform as Transform;
    let frame = |at| before.root_frame_at(at, project.tempo_map());
    let tempo = &*root.tempo;
    // Slip the underlying source before gating it. Cropping here would
    // discard readable audio beyond the current event's trailing edge.
    let sliding = matches!(operation, Transform::Slide { .. });
    let mut child = if sliding {
        root.clip.clone()
    } else {
        crop_read(root, *item)?
    };
    let asset_frames = project
        .asset(child.asset())
        .ok_or(Invalid("audio event media is missing"))?
        .playback_frames();
    let (start, end) = match *operation {
        Transform::Loop { start, end, .. } | Transform::Stretch { start, end, .. } => {
            (frame(start)?, frame(end)?)
        }
        Transform::LoopSelection { .. } | Transform::LoopRange { .. } => {
            let period = if child.repeats() && matches!(operation, Transform::LoopSelection { .. })
            {
                let (_, _, left, right) = child.audio_event_root().projected_domain(tempo)?;
                right
                    .checked_sub(left)
                    .filter(|n| *n > 0)
                    .ok_or(Invalid("invalid audio loop period"))?
            } else {
                item.length()
            };
            (
                item.start,
                item.end
                    .checked_add(period)
                    .ok_or(Invalid("audio loop end overflow"))?,
            )
        }
        Transform::Slide { .. } => (item.start, item.end),
    };
    if start >= end || (item.start != start && item.end != end) {
        return Err(Invalid("resize one edge of an audio event at a time"));
    }
    let length = end - start;
    child = resize_read(child, tempo, asset_frames, *item, start, length, operation)?;
    let expected = if sliding {
        root.clip.duration()
    } else {
        length
    };
    if child.duration() != expected {
        return Err(Invalid(
            "event timing does not resolve to the requested length",
        ));
    }
    if !sliding {
        if let Some(fade) = item.fade {
            item.fade = fade.reanchor_to_corners(0, length)?;
        }
        item.source_start = 0;
    }
    item.start = start;
    item.end = end;
    Ok(child)
}

fn resize_read(
    mut child: Clip,
    tempo: &crate::TempoMap,
    asset_frames: u64,
    item: AudioEvent,
    start: u64,
    length: u64,
    operation: &AudioEventTransform,
) -> Result<Clip, Invalid> {
    if let AudioEventTransform::Slide { ticks, .. } = *operation {
        let ticks = if matches!(
            child.audio_event_root().domain.clock,
            AudioDomainClock::Beats(_)
        ) {
            let from = child.start();
            let to = from
                .checked_add_signed(ticks)
                .ok_or(Invalid("audio slide precedes its musical source"))?;
            i64::try_from(
                i128::from(tempo.frame_to_beat(to)?.raw())
                    - i128::from(tempo.frame_to_beat(from)?.raw()),
            )
            .map_err(|_| Invalid("audio event slide overflow"))?
        } else {
            ticks
        };
        child = audio_edit::preview_audio_view_resize(
            &child,
            tempo,
            asset_frames,
            Resize::Slide { ticks },
        )?;
    } else {
        let (edge, project_frame) = if start != item.start {
            // Leave room for a left extension even when the child starts at zero.
            let extra = item.start.saturating_sub(start);
            if child.start() < extra {
                audio_edit::move_clip(&mut child, extra, tempo)?;
            }
            let position = child
                .start()
                .checked_add(item.length())
                .and_then(|n| n.checked_sub(length))
                .ok_or(Invalid("audio event start overflow"))?;
            (TrimEdge::Left, position)
        } else {
            (
                TrimEdge::Right,
                child
                    .start()
                    .checked_add(length)
                    .ok_or(Invalid("audio event end overflow"))?,
            )
        };
        child = if matches!(operation, AudioEventTransform::Stretch { .. }) {
            audio_edit::preview_audio_clip_stretch(
                &child,
                edge,
                project_frame,
                tempo,
                asset_frames,
            )?
        } else {
            let resize = match edge {
                TrimEdge::Left => Resize::RepeatOuterStart { project_frame },
                TrimEdge::Right => Resize::RepeatOuterEnd { project_frame },
            };
            audio_edit::preview_audio_view_resize(&child, tempo, asset_frames, resize)?
        };
    }
    Ok(child)
}

fn crop_read(root: &RetainedAudioRoot, event: AudioEvent) -> Result<Clip, Invalid> {
    let mut clip = root.clip.clone();
    if event.source_start == 0 && event.length() == clip.duration() {
        return Ok(clip);
    }
    if clip.edit.is_none() {
        clip.edit = Some(Arc::new(clip.audio_event_root()));
    }
    let start = clip
        .start()
        .checked_add(event.source_start)
        .ok_or(Invalid("audio read start overflow"))?;
    let end = start
        .checked_add(event.length())
        .ok_or(Invalid("audio read end overflow"))?;
    if event.source_start > 0 {
        clip = audio_edit::trim_view(&clip, TrimEdge::Left, start, &root.tempo)?;
    }
    if clip.duration() != event.length() {
        clip = audio_edit::trim_view(&clip, TrimEdge::Right, end, &root.tempo)?;
    }
    Ok(clip)
}
