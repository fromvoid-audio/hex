//! Event processing uses the same fixed-frame container and independent source
//! clocks as Group Clips. The outer event keeps its identity and envelope.
use super::*;
use crate::{AudioDomainClock, ClipFade, ClipGain, WarpMode, audio_edit, audio_event_group};

pub(super) fn prepare(
    project: &Project,
    original: &Clip,
    operation: AudioEventEdit,
) -> Result<Clip, Invalid> {
    let path = match &operation {
        AudioEventEdit::SetPitch { path, .. } | AudioEventEdit::SetWarpMode { path, .. } => path,
        _ => return Err(Invalid("expected an event processing edit")),
    };
    if path.len() > crate::MAX_RETAINED_AUDIO_DEPTH + 1 {
        return Err(Invalid("event processing path exceeds nesting limit"));
    }
    prepare_path(project, original, path, &operation)
}

fn prepare_path(
    project: &Project,
    original: &Clip,
    path: &[u64],
    operation: &AudioEventEdit,
) -> Result<Clip, Invalid> {
    let (&event, remaining) = path
        .split_first()
        .ok_or(Invalid("missing event processing target"))?;
    let mut edit = original.audio_event_root();
    let mut events = original.editable_audio_events()?;
    let index = events
        .events
        .iter()
        .position(|item| item.id == event)
        .ok_or(Invalid("audio event no longer exists"))?;
    promote_sources(project, original, &mut edit, &mut events)?;
    let source = events.events[index].source;
    let source_index = events
        .sources
        .iter()
        .position(|root| root.id == source)
        .ok_or(Invalid("missing audio event source"))?;
    let root = &events.sources[source_index];
    let clip = if remaining.is_empty() {
        process_source(root, operation)?
    } else {
        // A retained child keeps its processing tempo even after the song changes.
        let mut context = project.clone();
        context.tempo_map = root.tempo.clone();
        prepare_path(&context, &root.clip, remaining, operation)?
    };
    if clip == root.clip {
        return Ok(original.clone());
    }
    if clip.duration() != root.clip.duration() {
        return Err(Invalid("event processing changed the source duration"));
    }
    project.restore_retained_audio_root(root.id, clip.retained_snapshot(), root.tempo.clone())?;
    events.install_source(index, source_index, clip)?;
    audio_event_group::finish_candidate(project, original, edit, events)
}

fn process_source(root: &RetainedAudioRoot, operation: &AudioEventEdit) -> Result<Clip, Invalid> {
    let mut clip = root.clip.clone();
    if clip.has_retained_audio_roots() {
        return Err(Invalid(
            "select an individual source inside this event to change processing",
        ));
    }
    let mut inner = clip.audio_event_root();
    match *operation {
        AudioEventEdit::SetPitch { cents, .. } => {
            let domain = Arc::make_mut(&mut inner.domain);
            if domain.warp_enabled
                && let Some(warp) = &mut domain.warp
                && warp.mode == WarpMode::RePitch
            {
                warp.mode = audio_edit::DEFAULT_WARP_MODE;
            }
            domain.pitch_cents = cents;
        }
        AudioEventEdit::SetWarpMode { mode, .. } => {
            if let Some(mode) = mode {
                inner.anchor(clip.start(), &root.tempo)?;
                let domain = Arc::make_mut(&mut inner.domain);
                if let Some(warp) = &mut domain.warp {
                    warp.mode = mode;
                } else {
                    domain.warp = Some(crate::default_audio_warp(&clip, &root.tempo, mode)?);
                }
            }
            Arc::make_mut(&mut inner.domain).warp_enabled = mode.is_some();
        }
        _ => return Err(Invalid("expected an event processing edit")),
    }
    if inner == root.clip.audio_event_root() {
        return Ok(clip);
    }
    clip.edit = Some(Arc::new(inner));
    audio_edit::project_clip(&mut clip, &root.tempo)?;
    Ok(clip)
}

fn promote_musical(
    project: &Project,
    original: &Clip,
    edit: &mut AudioClipEdit,
    events: &mut AudioEvents,
) -> Result<(), Invalid> {
    if edit.placement.is_some()
        || edit.content_view.is_some()
        || edit.processing_projection.is_some()
        || edit.domain.musical_event_source.is_some()
    {
        return Err(Invalid(
            "event processing requires an unplaced musical source",
        ));
    }
    let tempo = project.tempo_map();
    let (_, frames, start, end) = edit.projected_domain(tempo)?;
    let position = |at| edit.root_frame_at(at, tempo);
    let mut child = original.clone();
    child.active = true;
    child.gain = ClipGain::UNITY;
    let mut inner = edit.clone();
    inner.view_start = 0;
    inner.view_end = inner.domain.clock.length();
    if inner.live_musical_start().is_some() {
        inner.timing = crate::AudioClipTiming::Musical(crate::BeatTime::from_raw(
            u64::try_from(edit.processing_origin()?)
                .map_err(|_| Invalid("negative event source origin"))?,
        ));
    }
    let domain = Arc::make_mut(&mut inner.domain);
    domain.events = None;
    child.edit = Some(Arc::new(inner));
    audio_edit::project_clip(&mut child, tempo)?;
    if child.duration() != frames {
        return Err(Invalid("event source duration changed"));
    }
    let mut ids = std::collections::BTreeMap::new();
    for item in &mut events.events {
        let id = if let Some(id) = ids.get(&item.source) {
            *id
        } else {
            let id = events.sources.len() as u64 + 1;
            let mut source = child.clone();
            if item.source != 0 {
                let markers = events
                    .warp_sources
                    .iter()
                    .find(|fork| fork.id == item.source)
                    .ok_or(Invalid("missing event markers"))?;
                let inner = source
                    .audio_edit_mut()
                    .ok_or(Invalid("missing event domain"))?;
                Arc::make_mut(&mut inner.domain)
                    .warp
                    .as_mut()
                    .ok_or(Invalid("missing warp map"))?
                    .markers = markers.markers.to_vec();
            }
            events.sources.push(project.restore_retained_audio_root(
                id,
                source.retained_snapshot(),
                project.tempo_map.clone(),
            )?);
            ids.insert(item.source, id);
            id
        };
        item.source = id;
        let source_end = position(
            item.source_start
                .checked_add(item.length())
                .ok_or(Invalid("event source overflow"))?,
        )?;
        item.start = position(item.start)?;
        item.end = position(item.end)?;
        item.source_start = position(item.source_start)?;
        if item.source_start.checked_add(item.length()) != Some(source_end) {
            return Err(Invalid("event timing crosses unequal tempo segments"));
        }
        item.fade = item.fade.map(|fade| fade.reproject(position)).transpose()?;
    }
    events.warp_sources.clear();
    *edit = AudioClipEdit::capture(original);
    edit.view_start = start;
    edit.view_end = end;
    let domain = Arc::make_mut(&mut edit.domain);
    domain.clock = AudioDomainClock::Frames(frames);
    domain.looping = false;
    domain.source_phase = 0;
    domain.fade = ClipFade::neutral(frames)?;
    Ok(())
}

pub(crate) fn promote_sources(
    project: &Project,
    original: &Clip,
    edit: &mut AudioClipEdit,
    events: &mut AudioEvents,
) -> Result<(), Invalid> {
    if events.sources.is_empty() {
        match edit.domain.clock {
            AudioDomainClock::Frames(_) => {
                audio_event_group::promote_direct_frame_root(project, original, edit, events)?
            }
            AudioDomainClock::Beats(_) => promote_musical(project, original, edit, events)?,
        }
    }
    Ok(())
}

/// Reverse finite reads independently. A time range additionally reflects
/// their destinations, including any silence, around the range midpoint.
pub(crate) fn prepare_reverse(
    project: &Project,
    original: &Clip,
    operation: &AudioEventEdit,
) -> Result<Clip, Invalid> {
    use std::collections::{BTreeMap, BTreeSet};
    let mut edit = original.audio_event_root();
    let mut events = original.editable_audio_events()?;
    let (selected, mirror) = match operation {
        AudioEventEdit::Reverse { events: ids } => (events.selected_events(ids)?, None),
        &AudioEventEdit::ReverseRange { start, end } => {
            events = events.edited(
                AudioEventEdit::SplitRange { start, end },
                edit.domain.clock.length(),
            )?;
            let selected = events
                .events
                .iter()
                .copied()
                .filter(|e| e.start >= start && e.end <= end)
                .collect();
            let tempo = project.tempo_map();
            (
                selected,
                Some((
                    edit.root_frame_at(start, tempo)?,
                    edit.root_frame_at(end, tempo)?,
                )),
            )
        }
        _ => return Err(Invalid("expected an audio event reversal")),
    };
    if selected.is_empty() {
        return Err(Invalid("select audio events to reverse"));
    }
    let ids = selected.into_iter().map(|e| e.id).collect::<BTreeSet<_>>();
    promote_sources(project, original, &mut edit, &mut events)?;
    // Fork each shared source at most once. Neighbours may still need the old direction.
    let mut reads = BTreeMap::<u64, Vec<usize>>::new();
    let mut unchanged = BTreeSet::new();
    for (index, event) in events.events.iter().enumerate() {
        if ids.contains(&event.id) {
            reads.entry(event.source).or_default().push(index);
        } else {
            unchanged.insert(event.source);
        }
    }
    for (source, indices) in reads {
        let source_index = events
            .sources
            .iter()
            .position(|root| root.id == source)
            .ok_or(Invalid("missing audio event source"))?;
        let root = &events.sources[source_index];
        let mut clip = root.clip.clone();
        crate::clip_reverse::reverse_audio(&mut clip, false)?;
        let duration = clip.duration();
        project.restore_retained_audio_root(
            root.id,
            clip.retained_snapshot(),
            Arc::clone(&root.tempo),
        )?;
        let target = if unchanged.contains(&source) {
            let Some(&first) = indices.first() else {
                continue;
            };
            events.install_source(first, source_index, clip)?;
            events.events[first].source
        } else {
            events.sources[source_index].clip = clip;
            source
        };
        for index in indices {
            let item = &mut events.events[index];
            let length = item.length();
            let offset = duration
                .checked_sub(item.source_start)
                .and_then(|n| n.checked_sub(length))
                .ok_or(Invalid("reversed event exceeds its source"))?;
            if let Some(fade) = item.fade {
                item.fade = fade
                    .fit_to_corners(item.source_start, length)?
                    .map(|fade| AudioEventFade::new(offset, fade.shape()))
                    .transpose()?;
            }
            item.source_start = offset;
            item.source = target;
            if let Some((start, end)) = mirror {
                item.start = start
                    .checked_add(
                        end.checked_sub(item.end)
                            .ok_or(Invalid("invalid event reversal range"))?,
                    )
                    .ok_or(Invalid("event reversal position overflow"))?;
                item.end = item
                    .start
                    .checked_add(length)
                    .ok_or(Invalid("event reversal end overflow"))?;
            }
        }
    }
    if mirror.is_some() {
        events.events.sort_unstable_by_key(|event| event.start);
    }
    audio_event_group::finish_candidate(project, original, edit, events)
}
