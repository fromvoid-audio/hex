//! Non-destructive consolidation of an audio-event range into one `AudioEvent`.
//!
//! Contiguous, fade-free slices from the same source with matching activation
//! and gain coalesce directly without introducing a retained wrapper, keeping
//! musical/warped clocks live. Any general span (multiple non-contiguous events,
//! silence gaps, mixed gains/fades/activation, or mixed sources) wraps the
//! selected range in a validated `RetainedAudioRoot` so the outer clip stays
//! in place on its track while the selected range becomes one `AudioEvent`.
use crate::{
    AudioClipEdit, AudioClipFadeClock, AudioClipTiming, AudioDomainClock, AudioEvent, AudioEvents,
    Clip, ClipFade, ClipGain, ClipId, Invalid, MAX_AUDIO_EVENTS, Project, RetainedAudioRoot,
    audio_edit::{MAX_AUDIO_DOMAIN_FRAMES, project_clip, validate_clip},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Prepare the canonical clip after consolidating `[start, end)` into one event.
pub(crate) fn prepare(
    project: &Project,
    clip: ClipId,
    start: u64,
    end: u64,
) -> Result<Clip, Invalid> {
    let original = project
        .editable_audio_clip(clip)
        .ok_or(Invalid("clip no longer exists"))?;
    let mut edit = original.audio_event_root();
    let length = edit.domain.clock.length();
    if start >= end || end > length {
        return Err(Invalid("invalid audio event group range"));
    }
    let events = original.editable_audio_events()?;
    let intersecting: Vec<AudioEvent> = events
        .events
        .iter()
        .copied()
        .filter(|event| event.start < end && start < event.end)
        .collect();
    let Some(&first) = intersecting.first() else {
        return Err(Invalid("selected range contains no audio events"));
    };
    if intersecting.len() == 1 && first.start == start && first.end == end {
        return Ok(original.clone());
    }
    if let Some(merged) = try_coalesce_contiguous(&events, &intersecting, start, end, length)? {
        return finish_candidate(project, original, edit, merged);
    }
    if matches!(edit.domain.clock, AudioDomainClock::Beats(_)) {
        return prepare_musical_group(project, original, &edit, &events, start, end);
    }
    if !matches!(edit.timing, AudioClipTiming::Frames)
        || edit.processing_projection.is_some()
        || edit.domain.warp_enabled
    {
        return Err(Invalid(
            "grouping non-contiguous audio events requires a frame or unplaced musical clip",
        ));
    }
    let span = end
        .checked_sub(start)
        .filter(|span| *span > 0 && *span <= MAX_AUDIO_DOMAIN_FRAMES)
        .ok_or(Invalid(
            "grouped audio event exceeds bounded preparation length",
        ))?;

    let mut next = events;
    if next.sources.is_empty() {
        promote_direct_frame_root(project, original, &mut edit, &mut next)?;
    }

    let sub_clip = isolated_events(project, original, &next, next.copy_range(start, end), span)?;

    let new_source_id = next
        .sources
        .iter()
        .map(|root| root.id)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or(Invalid("retained audio source identity exhausted"))?;
    let new_root = project.restore_retained_audio_root(
        new_source_id,
        sub_clip.retained_snapshot(),
        Arc::clone(&project.tempo_map),
    )?;

    next.carve(start, end)?;
    let new_event_id = next.id()?;
    next.events.push(AudioEvent {
        active: true,
        gain: ClipGain::UNITY,
        source: new_source_id,
        id: new_event_id,
        start,
        end,
        source_start: 0,
        fade: None,
    });
    next.events.sort_by_key(|event| event.start);

    let used_sources: BTreeSet<u64> = next.events.iter().map(|event| event.source).collect();
    next.sources.retain(|root| used_sources.contains(&root.id));
    if next.sources.len() >= MAX_AUDIO_EVENTS {
        return Err(Invalid("grouped audio source limit reached"));
    }
    next.sources
        .try_reserve(1)
        .map_err(|_| Invalid("could not reserve grouped audio roots"))?;
    next.sources.push(new_root);
    next.validate(length)?;

    finish_candidate(project, original, edit, next)
}

/// Retain the source clocks and read offsets, dropping the container's own envelope.
pub(crate) fn isolated_events(
    project: &Project,
    original: &Clip,
    next: &AudioEvents,
    mut sub_events: Vec<AudioEvent>,
    span: u64,
) -> Result<Clip, Invalid> {
    if sub_events.is_empty() {
        return Err(Invalid("selected range contains no audio events"));
    }
    let mut sub_sources = Vec::new();
    let mut remap = BTreeMap::new();
    for event in &mut sub_events {
        let mapped = if let Some(&id) = remap.get(&event.source) {
            id
        } else {
            let source = next
                .retained_source(event.source)
                .ok_or(Invalid("audio event source is missing"))?;
            if sub_sources.len() == MAX_AUDIO_EVENTS {
                return Err(Invalid("grouped audio source limit reached"));
            }
            let id = sub_sources.len() as u64 + 1;
            let mut retained = source.clone();
            retained.id = id;
            sub_sources
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve grouped audio roots"))?;
            sub_sources.push(retained);
            remap.insert(event.source, id);
            id
        };
        event.source = mapped;
    }
    for (index, event) in sub_events.iter_mut().enumerate() {
        event.id = index as u64 + 1;
    }

    let anchor_clip = sub_sources
        .first()
        .map(|root| &root.clip)
        .unwrap_or(original);
    let anchor_asset = project
        .asset(anchor_clip.asset())
        .ok_or(Invalid("grouped audio media missing"))?;
    let mut sub_clip = anchor_clip.clone();
    sub_clip.id = original.id();
    sub_clip.active = true;
    sub_clip.start = 0;
    sub_clip.duration = span;
    sub_clip.source_offset = 0;
    sub_clip.source_length = anchor_asset.playback_frames();
    sub_clip.source_phase = 0;
    sub_clip.looping = false;
    sub_clip.gain = ClipGain::UNITY;
    sub_clip.fade = ClipFade::neutral(span)?;
    let mut sub_edit = AudioClipEdit::capture(&sub_clip);
    Arc::make_mut(&mut sub_edit.domain).events = Some(Arc::new(AudioEvents {
        sources: sub_sources,
        warp_sources: Vec::new(),
        next_id: sub_events.len() as u64 + 1,
        events: sub_events,
    }));
    sub_clip.edit = Some(Arc::new(sub_edit));

    Ok(sub_clip)
}

fn try_coalesce_contiguous(
    events: &AudioEvents,
    intersecting: &[AudioEvent],
    start: u64,
    end: u64,
    length: u64,
) -> Result<Option<AudioEvents>, Invalid> {
    let Some(&first) = intersecting.first() else {
        return Ok(None);
    };
    let Some(&last) = intersecting.last() else {
        return Ok(None);
    };
    if first.start > start || last.end < end {
        return Ok(None);
    }
    let first_offset = start
        .checked_sub(first.start)
        .ok_or(Invalid("audio event coalesce start underflow"))?;
    let first_source_start = first
        .source_start
        .checked_add(first_offset)
        .ok_or(Invalid("audio event coalesce source overflow"))?;
    if first.fade.is_some() {
        return Ok(None);
    }
    for pair in intersecting.windows(2) {
        let left = pair[0];
        let right = pair[1];
        if left.end != right.start
            || left.source != right.source
            || left.active != right.active
            || left.gain != right.gain
            || right.fade.is_some()
            || left.source_start.checked_add(left.length()) != Some(right.source_start)
        {
            return Ok(None);
        }
    }
    let mut next = events.clone();
    next.carve(start, end)?;
    let id = next.id()?;
    next.events.push(AudioEvent {
        active: first.active,
        gain: first.gain,
        source: first.source,
        id,
        start,
        end,
        source_start: first_source_start,
        fade: None,
    });
    next.events.sort_by_key(|event| event.start);
    next.validate(length)?;
    Ok(Some(next))
}

impl Clip {
    /// Independent sample roots use finite frame coordinates. Never reinterpret
    /// musical positions as frames or freeze a live warp to the current tempo.
    pub fn supports_event_sample_replacement(&self) -> bool {
        self.audio_edit().is_none_or(|edit| {
            matches!(edit.timing, AudioClipTiming::Frames)
                && matches!(edit.domain.clock, AudioDomainClock::Frames(_))
                && edit.processing_projection.is_none()
                && !edit.domain.warp_enabled
        })
    }
}

/// Keep sibling reads independent even when several slices share one source.
/// A short one-shot ends early, leaving silence until the next event.
pub(crate) fn replace_sample(
    project: &Project,
    original: &Clip,
    target: crate::AudioEventSampleTarget,
    asset: crate::AssetId,
    frames: u64,
) -> Result<Clip, Invalid> {
    if !original.supports_event_sample_replacement() {
        return Err(Invalid(
            "sample replacement requires frame-based audio events",
        ));
    }
    let mut edit = original.audio_event_root();
    let mut next = original.editable_audio_events()?;
    if next.sources.is_empty() {
        promote_direct_frame_root(project, original, &mut edit, &mut next)?;
    }
    let source = next
        .sources
        .iter()
        .map(|root| root.id)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or(Invalid("retained audio source identity exhausted"))?;
    match target {
        crate::AudioEventSampleTarget::Replace(id) => {
            let event = next
                .events
                .iter_mut()
                .find(|event| event.id == id)
                .ok_or(Invalid("selected audio event is missing"))?;
            let length = event.length().min(frames);
            event.end = event.start + length;
            event.source_start = 0;
            event.source = source;
            event.fade = event
                .fade
                .map(|fade| fade.reanchor(0, length))
                .transpose()?;
        }
        crate::AudioEventSampleTarget::Place { start } => {
            let limit = original
                .audio_event_placement_limit()
                .ok_or(Invalid("clip does not support free event placement"))?;
            let lead = if start < 0 { start.unsigned_abs() } else { 0 };
            let start = start.max(0) as u64;
            let end = start
                .checked_add(frames)
                .ok_or(Invalid("sample event end overflow"))?;
            crate::audio_event_timeline::extend_timeline(&mut edit, &mut next, lead, end, limit)?;
            next.carve(start, end)?;
            if next.events.len() >= MAX_AUDIO_EVENTS {
                return Err(Invalid("audio event limit reached"));
            }
            let id = next.id()?;
            let index = next.events.partition_point(|event| event.start < start);
            next.events.insert(
                index,
                AudioEvent {
                    active: true,
                    gain: ClipGain::UNITY,
                    source,
                    id,
                    start,
                    end,
                    source_start: 0,
                    fade: None,
                },
            );
        }
    }
    let used: BTreeSet<_> = next.events.iter().map(|event| event.source).collect();
    next.sources.retain(|root| used.contains(&root.id));
    let mut sample = original.clone();
    sample.asset = asset;
    sample.active = true;
    sample.start = 0;
    sample.duration = frames;
    sample.source_offset = 0;
    sample.source_length = frames;
    sample.source_phase = 0;
    sample.looping = false;
    sample.edit = None;
    sample.gain = ClipGain::UNITY;
    sample.fade = ClipFade::neutral(frames)?;
    next.sources.push(project.restore_retained_audio_root(
        source,
        sample.retained_snapshot(),
        Arc::clone(&project.tempo_map),
    )?);
    finish_candidate(project, original, edit, next)
}

pub(crate) fn promote_direct_frame_root(
    project: &Project,
    original: &Clip,
    edit: &mut AudioClipEdit,
    events: &mut AudioEvents,
) -> Result<(), Invalid> {
    let length = edit.domain.clock.length();
    let domain = &edit.domain;
    let plain = domain.pitch_cents == 0
        && domain.source_gain.is_empty()
        && !domain.looping
        && domain.source_phase == 0;
    let max_source_end = events
        .events
        .iter()
        .try_fold(0u64, |acc, event| {
            event
                .source_start
                .checked_add(event.length())
                .map(|end| acc.max(end))
        })
        .ok_or(Invalid("audio event source end overflow"))?;
    let mut root_clip = original.clone();
    root_clip.id = original.id();
    root_clip.active = true;
    root_clip.start = 0;
    root_clip.gain = ClipGain::UNITY;
    if plain && max_source_end <= domain.source_length {
        let base_length = length.min(domain.source_length).max(max_source_end).max(1);
        root_clip.edit = None;
        root_clip.duration = base_length;
        root_clip.source_offset = domain.source_offset;
        root_clip.source_length = domain.source_length;
        root_clip.looping = false;
        root_clip.source_phase = 0;
        root_clip.fade = ClipFade::neutral(base_length)?;
    } else {
        let mut base_edit = edit.clone();
        base_edit.view_start = 0;
        base_edit.view_end = length;
        base_edit.placement = None;
        base_edit.content_view = None;
        base_edit.repeat_period = None;
        base_edit.loop_range = None;
        base_edit.repeat_lead_in = None;
        base_edit.processing_projection = None;
        base_edit.placement_start_offset = 0;
        base_edit.placement_end_offset = 0;
        let base_domain = Arc::make_mut(&mut base_edit.domain);
        base_domain.events = None;
        base_domain.fade = ClipFade::neutral(length)?;
        base_domain.fade_clock = AudioClipFadeClock::Outer;
        base_domain.fade_start = 0;
        base_domain.fade_projection = None;
        root_clip.duration = length;
        root_clip.source_offset = domain.source_offset;
        root_clip.source_length = domain.source_length;
        root_clip.looping = domain.looping;
        root_clip.source_phase = domain.source_phase;
        root_clip.fade = ClipFade::neutral(length)?;
        root_clip.edit = Some(Arc::new(base_edit));
        let outer_domain = Arc::make_mut(&mut edit.domain);
        outer_domain.pitch_cents = 0;
        outer_domain.source_gain.clear();
        outer_domain.looping = false;
        outer_domain.source_phase = 0;
    }
    let root = project.restore_retained_audio_root(
        1,
        root_clip.retained_snapshot(),
        Arc::clone(&project.tempo_map),
    )?;
    events.sources = vec![root];
    for event in &mut events.events {
        event.source = 1;
    }
    Ok(())
}

fn prepare_musical_group(
    project: &Project,
    original: &Clip,
    edit: &AudioClipEdit,
    events: &AudioEvents,
    start: u64,
    end: u64,
) -> Result<Clip, Invalid> {
    if edit.placement.is_some()
        || edit.content_view.is_some()
        || edit.processing_projection.is_some()
        || !edit.domain.fade.is_neutral()
    {
        return Err(Invalid(
            "grouping non-contiguous audio events on a warped looped or reversed clip is unsupported",
        ));
    }
    let tempo = project.tempo_map();
    let (_, total_frames, view_start_frame, view_end_frame) = edit.projected_domain(tempo)?;
    if total_frames == 0 || total_frames > MAX_AUDIO_DOMAIN_FRAMES {
        return Err(Invalid(
            "grouped audio event exceeds bounded preparation length",
        ));
    }
    let group_start_frame = edit.root_frame_at(start, tempo)?;
    let group_end_frame = edit.root_frame_at(end, tempo)?;
    let group_span_frames = group_end_frame
        .checked_sub(group_start_frame)
        .filter(|span| *span > 0)
        .ok_or(Invalid("audio selection has no placed sample span"))?;

    let mut remaining = events.clone();
    remaining.carve(start, end)?;

    let mut sub_musical_events = events.clone();
    let length_beats = edit.domain.clock.length();
    if start > 0 {
        sub_musical_events.carve(0, start)?;
    }
    if end < length_beats {
        sub_musical_events.carve(end, length_beats)?;
    }

    let make_musical_root = |id: u64,
                             view_start: u64,
                             view_end: u64,
                             duration: u64,
                             root_events: AudioEvents|
     -> Result<RetainedAudioRoot, Invalid> {
        let mut child_edit = edit.clone();
        child_edit.view_start = view_start;
        child_edit.view_end = view_end;
        if matches!(child_edit.timing, AudioClipTiming::Musical(_)) {
            let start_raw = edit
                .processing_origin()?
                .checked_add(i128::from(view_start))
                .and_then(|value| u64::try_from(value).ok())
                .ok_or(Invalid("grouped musical clip start overflow"))?;
            child_edit.timing = AudioClipTiming::Musical(crate::BeatTime::from_raw(start_raw));
        }
        let child_domain = Arc::make_mut(&mut child_edit.domain);
        child_domain.events = Some(Arc::new(root_events));
        child_domain.fade = ClipFade::neutral(total_frames)?;
        child_domain.fade_clock = AudioClipFadeClock::LegacyRoot;
        child_domain.fade_start = 0;
        child_domain.fade_projection = Some(crate::AudioFadeProjection {
            tempo: edit.processing_tempo(tempo).clone(),
            origin_beat_raw: edit.processing_origin()?,
            local_start_raw: 0,
        });
        let mut child = original.clone();
        child.id = original.id();
        child.active = true;
        child.start = 0;
        child.duration = duration;
        child.gain = ClipGain::UNITY;
        child.fade = ClipFade::neutral(duration)?;
        child.edit = Some(Arc::new(child_edit));
        project_clip(&mut child, tempo)?;
        if child.duration() != duration {
            return Err(Invalid("grouped audio duration differs from its source"));
        }
        project.restore_retained_audio_root(
            id,
            child.retained_snapshot(),
            Arc::clone(&project.tempo_map),
        )
    };

    let mut sources = Vec::new();
    let mut out_events = Vec::new();
    let mut next_id = 1u64;

    if !remaining.events.is_empty() {
        let full_root = make_musical_root(1, 0, length_beats, total_frames, remaining.clone())?;
        sources
            .try_reserve(1)
            .map_err(|_| Invalid("could not reserve grouped audio roots"))?;
        sources.push(full_root);
        for event in &remaining.events {
            let a = edit.root_frame_at(event.start, tempo)?;
            let b = edit.root_frame_at(event.end, tempo)?;
            if a >= b {
                continue;
            }
            if out_events.len() >= MAX_AUDIO_EVENTS {
                return Err(Invalid("grouped audio event limit reached"));
            }
            out_events
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve grouped audio events"))?;
            out_events.push(AudioEvent {
                active: true,
                gain: ClipGain::UNITY,
                source: 1,
                id: next_id,
                start: a,
                end: b,
                source_start: a,
                fade: None,
            });
            next_id = next_id
                .checked_add(1)
                .ok_or(Invalid("audio event identity exhausted"))?;
        }
    }

    let sub_source_id = sources.len() as u64 + 1;
    let sub_root = make_musical_root(
        sub_source_id,
        start,
        end,
        group_span_frames,
        sub_musical_events,
    )?;
    sources
        .try_reserve(1)
        .map_err(|_| Invalid("could not reserve grouped audio roots"))?;
    sources.push(sub_root);
    if out_events.len() >= MAX_AUDIO_EVENTS {
        return Err(Invalid("grouped audio event limit reached"));
    }
    out_events
        .try_reserve(1)
        .map_err(|_| Invalid("could not reserve grouped audio events"))?;
    out_events.push(AudioEvent {
        active: true,
        gain: ClipGain::UNITY,
        source: sub_source_id,
        id: next_id,
        start: group_start_frame,
        end: group_end_frame,
        source_start: 0,
        fade: None,
    });
    next_id = next_id
        .checked_add(1)
        .ok_or(Invalid("audio event identity exhausted"))?;
    out_events.sort_by_key(|event| event.start);

    let asset = project
        .asset(original.asset())
        .ok_or(Invalid("grouped audio media missing"))?;
    let mut candidate = original.clone();
    candidate.source_offset = 0;
    candidate.source_length = asset.playback_frames();
    candidate.source_phase = 0;
    candidate.looping = false;
    let mut outer_edit = AudioClipEdit::capture(&candidate);
    outer_edit.view_start = view_start_frame;
    outer_edit.view_end = view_end_frame;
    let outer_domain = Arc::make_mut(&mut outer_edit.domain);
    outer_domain.clock = AudioDomainClock::Frames(total_frames);
    outer_domain.events = Some(Arc::new(AudioEvents {
        sources,
        warp_sources: Vec::new(),
        next_id,
        events: out_events,
    }));
    candidate.edit = Some(Arc::new(outer_edit));
    project_clip(&mut candidate, tempo)?;
    validate_clip(project, &candidate)?;
    if (candidate.start(), candidate.duration()) != (original.start(), original.duration()) {
        return Err(Invalid("grouped audio event must not move its clip window"));
    }
    Ok(candidate)
}

pub(crate) fn finish_candidate(
    project: &Project,
    original: &Clip,
    mut edit: AudioClipEdit,
    next: AudioEvents,
) -> Result<Clip, Invalid> {
    Arc::make_mut(&mut edit.domain).events = Some(Arc::new(next));
    let mut candidate = original.clone();
    candidate.looping = edit.domain.looping;
    candidate.source_phase = edit.domain.source_phase;
    candidate.edit = Some(Arc::new(edit));
    project_clip(&mut candidate, project.tempo_map())?;
    validate_clip(project, &candidate)?;
    if (candidate.start(), candidate.duration()) != (original.start(), original.duration()) {
        return Err(Invalid("grouped audio event must not move its clip window"));
    }
    Ok(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AudioEventEdit, AudioEventFade, AudioViewResizeOperation, BeatTime, ClipCommand, Command,
        Created, Editor, WarpMode,
    };

    fn imported(frames: u64) -> (Editor, ClipId) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(ClipCommand::ImportAudioTrack {
                name: "test".into(),
                path: "test.wav".into(),
                sample_rate: 48_000,
                frames,
            }))
            .unwrap()
        else {
            panic!("fixture")
        };
        (editor, clip)
    }

    #[test]
    fn normalized_read_bakes_the_event_level_once_and_keeps_shared_media_intact() {
        let (mut editor, clip) = imported(96_000);
        let command = |operation| Command::from(ClipCommand::EditAudioEvents { clip, operation });
        editor
            .execute(command(AudioEventEdit::Split { at: 24000 }))
            .unwrap();
        editor
            .execute(command(AudioEventEdit::SetGain {
                event: 1,
                gain: ClipGain::new(-6000).unwrap(),
            }))
            .unwrap();
        let before = editor.project().clone();
        let original = before.clip(clip).unwrap().asset();
        let isolated = before.isolated_normalization_event(clip, 1).unwrap();
        assert_eq!(isolated.duration(), 24_000);
        assert_eq!(isolated.audio_events().events[0].gain, ClipGain::UNITY);
        editor
            .execute(
                ClipCommand::CommitNormalizedAudio(vec![crate::NormalizedSample {
                    target: crate::NormalizeTarget {
                        clip,
                        event: Some(1),
                    },
                    path: "normalized.wav".into(),
                    frames: 24000,
                }])
                .into(),
            )
            .unwrap();
        let asset = editor
            .project()
            .assets()
            .find(|a| a.id() != original)
            .unwrap()
            .id();
        let after = editor.project().clip(clip).unwrap().audio_events();
        let [first, second] = after.events.as_slice() else {
            panic!("both reads")
        };
        assert_eq!(first.gain, ClipGain::UNITY);
        assert_eq!(
            after.retained_source(first.source).unwrap().clip.asset(),
            asset
        );
        assert_eq!(
            after.retained_source(second.source).unwrap().clip.asset(),
            original
        );
        assert_eq!(
            (second.start, second.end, second.source_start),
            (24_000, 96_000, 24_000)
        );
        assert_eq!(
            editor.project().asset(original).unwrap().path(),
            std::path::Path::new("test.wav")
        );
        let normalized = editor.project().clone();
        assert!(editor.undo());
        // Undo preserves the allocator high-water mark to avoid reusing IDs.
        let mut expected = before;
        expected.next_id = normalized.next_id;
        assert_eq!(editor.project(), &expected);
        assert!(editor.redo());
        assert_eq!(editor.project(), &normalized);
    }

    #[test]
    fn reverse_fork_preserves_warp_and_fade_without_touching_siblings() {
        for warped in [false, true] {
            let (mut editor, clip) = imported(96_000);
            if warped {
                let settings = editor
                    .project()
                    .audio_warp_settings_for_enable(clip)
                    .unwrap();
                editor
                    .execute(
                        ClipCommand::SetAudioClipWarp {
                            clip,
                            settings: Some(settings),
                        }
                        .into(),
                    )
                    .unwrap();
            }
            let command =
                |operation| Command::from(ClipCommand::EditAudioEvents { clip, operation });
            let unit = if warped { BeatTime::ONE.raw() } else { 24_000 };
            editor
                .execute(command(AudioEventEdit::Split { at: unit }))
                .unwrap();
            let shape = ClipFade::new(unit, 0, unit / 4, unit / 8).unwrap();
            editor
                .execute(command(AudioEventEdit::SetFade {
                    event: 1,
                    fade: Some(AudioEventFade::new(0, shape).unwrap()),
                }))
                .unwrap();
            let before = editor.project().clone();
            for ids in [vec![], vec![1, 1], vec![2, 99]] {
                assert!(
                    editor
                        .execute(command(AudioEventEdit::Reverse { events: ids }))
                        .is_err()
                );
                assert_eq!(editor.project(), &before);
            }
            let reverse = AudioEventEdit::Reverse { events: vec![1] };
            let preview = before.preview_audio_event_edit(clip, &reverse).unwrap();
            editor.execute(command(reverse.clone())).unwrap();
            let reversed = editor.project().clip(clip).unwrap();
            assert_eq!(preview.clip(), reversed);
            assert!(preview.waveform_destination(1).is_none());
            let events = reversed.audio_events();
            let a = events.events[0];
            let b = events.events[1];
            assert_eq!(
                (
                    a.start,
                    a.end,
                    a.source_start,
                    b.start,
                    b.end,
                    b.source_start
                ),
                (0, 24_000, 72_000, 24_000, 96_000, 24_000)
            );
            let fade = a.fade.unwrap();
            assert_eq!(
                (
                    fade.source_start(),
                    fade.shape().fade_in(),
                    fade.shape().fade_out()
                ),
                (72_000, 6_000, 3_000)
            );
            let child = events
                .retained_source(a.source)
                .unwrap()
                .clip
                .audio_event_root();
            assert_eq!(child.domain.warp_enabled, warped);
            assert!(child.content_view.is_some_and(|view| view.window.reversed));
            let sibling = events.retained_source(b.source).unwrap();
            assert!(sibling.clip.audio_event_root().content_view.is_none());
            editor.execute(command(reverse)).unwrap();
            // Reversing the isolated read again keeps its ID. Its old
            // waveform must still be excluded from forward peak mappings.
            let twice = editor.project().clip(clip).unwrap().audio_events();
            let preview = editor
                .project()
                .preview_audio_event_edit(clip, &AudioEventEdit::Reverse { events: vec![1, 2] })
                .unwrap();
            assert!(preview.waveform_destination(1).is_none());
            assert!(preview.waveform_destination(2).is_none());
            assert_eq!(twice.events[0].source_start, 0);
            assert_eq!(twice.events[0].fade.unwrap().shape(), fade.shape());
            assert_eq!(twice.retained_source(b.source), Some(sibling));
            assert!(
                twice
                    .retained_source(twice.events[0].source)
                    .unwrap()
                    .clip
                    .audio_event_root()
                    .content_view
                    .is_none()
            );
        }
    }

    #[test]
    fn event_processing_isolates_frame_and_warped_splits_and_retains_history() {
        for warped in [false, true] {
            let (mut editor, clip) = imported(96_000);
            if warped {
                let settings = editor
                    .project()
                    .audio_warp_settings_for_enable(clip)
                    .unwrap();
                editor
                    .execute(
                        ClipCommand::SetAudioClipWarp {
                            clip,
                            settings: Some(settings),
                        }
                        .into(),
                    )
                    .unwrap();
            }
            let command =
                |operation| Command::from(ClipCommand::EditAudioEvents { clip, operation });
            let at = if warped { BeatTime::ONE.raw() } else { 24_000 };
            editor
                .execute(command(AudioEventEdit::Split { at }))
                .unwrap();
            let before = editor.project().clone();
            editor
                .execute(command(AudioEventEdit::SetPitch {
                    path: vec![1],
                    cents: 700,
                }))
                .unwrap();
            let next = editor.project().clip(clip).unwrap().audio_events();
            let [first, second] = next.events.as_slice() else {
                panic!("expected two events")
            };
            assert_eq!(
                (first.end, second.start, second.end),
                (24_000, 24_000, 96_000)
            );
            assert_ne!(first.source, second.source);
            let sibling = next.retained_source(second.source).unwrap();
            assert_eq!(sibling.clip.audio_event_root().domain.pitch_cents, 0);
            let source = next.retained_source(first.source).unwrap();
            assert_eq!(source.clip.audio_event_root().domain.pitch_cents, 700);
            assert_eq!(source.clip.audio_event_root().domain.warp_enabled, warped);
            assert!(editor.undo());
            assert_eq!(editor.project(), &before);
            assert!(editor.redo());
            for mode in [
                Some(WarpMode::Complex),
                None,
                Some(WarpMode::Tones { grain_ms: 37 }),
            ] {
                editor
                    .execute(command(AudioEventEdit::SetWarpMode {
                        path: vec![1],
                        mode,
                    }))
                    .unwrap();
                let events = editor.project().clip(clip).unwrap().audio_events();
                assert_eq!(events.retained_source(second.source), Some(sibling));
                let edited = events
                    .retained_source(first.source)
                    .unwrap()
                    .clip
                    .audio_event_root();
                assert_eq!(edited.domain.warp_enabled, mode.is_some());
                if let Some(mode) = mode {
                    assert_eq!(edited.domain.warp.as_ref().unwrap().mode, mode);
                }
                assert_eq!(
                    Project::from_snapshot(editor.project().snapshot()).unwrap(),
                    *editor.project()
                );
            }
        }
    }

    #[test]
    fn group_range_coalesces_contiguous_split_slices_without_wrapping() {
        let (mut editor, clip) = imported(100);
        for at in [30, 70] {
            editor
                .execute(Command::from(ClipCommand::EditAudioEvents {
                    clip,
                    operation: AudioEventEdit::Split { at },
                }))
                .unwrap();
        }
        assert_eq!(
            editor
                .project()
                .clip(clip)
                .unwrap()
                .audio_events()
                .events
                .len(),
            3
        );
        let before = editor.project().clone();
        editor
            .execute(Command::from(ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::GroupRange { start: 0, end: 100 },
            }))
            .unwrap();
        let grouped = editor.project().clip(clip).unwrap();
        let events = grouped.audio_events();
        assert_eq!(editor.project().tracks()[0].clips().len(), 1);
        assert_eq!(events.events.len(), 1);
        assert!(events.sources.is_empty());
        assert_eq!((events.events[0].start, events.events[0].end), (0, 100));
        assert_eq!(events.events[0].source_start, 0);
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
    }

    #[test]
    fn group_range_consolidates_gapped_faded_gained_events_into_one_retained_event() {
        let (mut editor, clip) = imported(120);
        for op in [
            AudioEventEdit::Split { at: 40 },
            AudioEventEdit::Split { at: 80 },
            AudioEventEdit::Delete { start: 40, end: 60 },
            AudioEventEdit::SetGain {
                event: 1,
                gain: ClipGain::new(-6_000).unwrap(),
            },
            AudioEventEdit::SetFade {
                event: 3,
                fade: Some(AudioEventFade::new(80, ClipFade::new(40, 0, 10, 0).unwrap()).unwrap()),
            },
        ] {
            editor
                .execute(Command::from(ClipCommand::EditAudioEvents {
                    clip,
                    operation: op,
                }))
                .unwrap();
        }
        let before = editor.project().clone();
        editor
            .execute(Command::from(ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::GroupRange { start: 0, end: 120 },
            }))
            .unwrap();
        let after = editor.project().clone();
        assert_eq!(after.tracks()[0].clips().len(), 1);
        let grouped = after.clip(clip).unwrap();
        assert_eq!((grouped.start(), grouped.duration()), (0, 120));
        let events = grouped.audio_events();
        assert_eq!(events.events.len(), 1);
        assert_eq!(events.sources.len(), 1);
        assert_eq!((events.events[0].start, events.events[0].end), (0, 120));
        let inner = events.retained_source(events.events[0].source).unwrap();
        let inner_events = inner.clip.audio_events();
        assert_eq!(inner_events.events.len(), 3);
        assert_eq!(inner_events.events[0].gain, ClipGain::new(-6_000).unwrap());
        assert!(inner_events.events[2].fade.is_some());
        editor
            .execute(
                ClipCommand::EditAudioEvents {
                    clip,
                    operation: AudioEventEdit::SetPitch {
                        path: vec![events.events[0].id, inner_events.events[0].id],
                        cents: -300,
                    },
                }
                .into(),
            )
            .unwrap();
        let outer = editor.project().clip(clip).unwrap().audio_events();
        let nested = outer.sources[0].clip.audio_events();
        let pitch = |event: AudioEvent| {
            nested
                .retained_source(event.source)
                .unwrap()
                .clip
                .audio_event_root()
                .domain
                .pitch_cents
        };
        assert_eq!(pitch(nested.events[0]), -300);
        assert_eq!(pitch(nested.events[1]), 0);
        assert!(editor.undo());
        assert_eq!(Project::from_snapshot(after.snapshot()).unwrap(), after);
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
        assert!(editor.redo());
        assert_eq!(editor.project(), &after);
    }

    #[test]
    fn group_range_preserves_untouched_outer_events_and_works_on_looped_clips() {
        let (mut editor, clip) = imported(120);
        editor
            .execute(Command::from(ClipCommand::ResizeAudioClipView {
                clip,
                operation: AudioViewResizeOperation::ScopeRange {
                    start: 20,
                    end: 100,
                    looping: true,
                },
            }))
            .unwrap();
        for op in [
            AudioEventEdit::Split { at: 30 },
            AudioEventEdit::Split { at: 60 },
            AudioEventEdit::Split { at: 90 },
            AudioEventEdit::Delete { start: 60, end: 70 },
        ] {
            editor
                .execute(Command::from(ClipCommand::EditAudioEvents {
                    clip,
                    operation: op,
                }))
                .unwrap();
        }
        editor
            .execute(Command::from(ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::GroupRange { start: 30, end: 90 },
            }))
            .unwrap();
        let grouped = editor.project().clip(clip).unwrap();
        let root = grouped.audio_event_root();
        assert_eq!((root.view_start, root.view_end), (20, 100));
        assert!(
            root.placement
                .is_some_and(|p| p.mode == crate::AudioViewMode::Repeat)
        );
        let events = grouped.editable_audio_events().unwrap();
        let spans: Vec<_> = events.events.iter().map(|e| (e.start, e.end)).collect();
        assert_eq!(spans, [(0, 30), (30, 90), (90, 120)]);
        assert_eq!(
            Project::from_snapshot(editor.project().snapshot()).unwrap(),
            *editor.project()
        );
    }

    #[test]
    fn group_range_handles_warped_clips_and_refuses_empty_spans() {
        let (mut editor, clip) = imported(96_000);
        let settings = crate::default_audio_warp(
            editor.project().clip(clip).unwrap(),
            editor.project().tempo_map(),
            WarpMode::RePitch,
        )
        .unwrap();
        editor
            .execute(Command::from(ClipCommand::SetAudioClipWarp {
                clip,
                settings: Some(settings),
            }))
            .unwrap();
        let beat = BeatTime::ONE.raw();
        for op in [
            AudioEventEdit::Split { at: beat },
            AudioEventEdit::Split { at: 2 * beat },
            AudioEventEdit::Delete {
                start: beat,
                end: beat + beat / 2,
            },
        ] {
            editor
                .execute(Command::from(ClipCommand::EditAudioEvents {
                    clip,
                    operation: op,
                }))
                .unwrap();
        }
        assert!(
            editor
                .execute(Command::from(ClipCommand::EditAudioEvents {
                    clip,
                    operation: AudioEventEdit::GroupRange {
                        start: beat,
                        end: beat + beat / 2,
                    },
                }))
                .is_err()
        );
        let before = editor.project().clone();
        // Sub-range grouping on a warped clip preserves untouched outer events.
        editor
            .execute(Command::from(ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::GroupRange {
                    start: beat / 2,
                    end: 3 * beat,
                },
            }))
            .unwrap();
        let sub_grouped = editor.project().clip(clip).unwrap();
        assert_eq!(sub_grouped.audio_events().events.len(), 3);
        assert_eq!(sub_grouped.duration(), 96_000);
        assert_eq!(
            Project::from_snapshot(editor.project().snapshot()).unwrap(),
            *editor.project()
        );
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
        editor
            .execute(Command::from(ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::GroupRange {
                    start: 0,
                    end: 4 * beat,
                },
            }))
            .unwrap();
        let grouped = editor.project().clip(clip).unwrap();
        assert_eq!(grouped.audio_events().events.len(), 1);
        assert_eq!(grouped.duration(), 96_000);
        assert_eq!(
            Project::from_snapshot(editor.project().snapshot()).unwrap(),
            *editor.project()
        );
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
    }
}
