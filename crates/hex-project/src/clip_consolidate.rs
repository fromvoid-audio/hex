//! Non-destructive, atomic same-track clip grouping. Compatible repeats retain
//! one pattern. Other windows use the canonical MIDI playback law.
//! Refuse unselected occupancy in the outer span so grouping never overwrites it.
//!
//! Activation policy: the grouped container is always active, and each
//! source's deactivation moves into its material (inactive MIDI notes, inactive
//! audio events). Grouping therefore never makes a deactivated clip audible, and
//! the container stays editable as one active clip. The container takes its name
//! and flavor from the earliest selected clip.
use crate::{
    BeatTime, ClipId, Created, Invalid, MAX_CLIPS, MidiClip, MidiClipGain, MidiClipVolume,
    MidiClipVolumePoint, MidiSource, NoteId, Project, midi_note_capacity,
};
use std::{collections::BTreeSet, sync::Arc};
pub(crate) mod render;

/// Intent captured with an Arrangement time selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeRangeGrouping {
    Existing,
    CreateIfEmpty,
    Repeat,
    LoopDuplicate { extend: bool },
}

// RepeatOuterEnd replaces overlapping placements. Only the continuation of
// the selected loop may be consumed, never a neighbour or crossfade partner.
fn continuation_end(project: &Project, range: &crate::TimeRange) -> Result<u64, Invalid> {
    let [track] = range.tracks() else {
        return Err(Invalid("select one audio lane to regroup a loop"));
    };
    let row = project
        .track(*track)
        .ok_or(Invalid("selected track no longer exists"))?;
    let tail = row
        .clips()
        .iter()
        .find(|c| {
            c.start() < range.end()
                && c.start().saturating_add(c.duration()) > range.end()
                && c.repeats()
        })
        .ok_or(Invalid("end the selection inside a continuing audio loop"))?;
    let end = tail
        .start()
        .checked_add(tail.duration())
        .ok_or(Invalid("loop end overflow"))?;
    let project_start = project.tempo_map().frame_to_beat(range.start())?;
    let project_end = project.tempo_map().frame_to_beat(end)?;
    if row.clips().iter().any(|c| {
        c.id() != tail.id()
            && c.start() < end
            && c.start().saturating_add(c.duration()) > range.end()
    }) || row.midi_clips().iter().any(|c| {
        c.start() < project_end
            && c.start().raw().saturating_add(c.length().raw()) > project_start.raw()
    }) {
        return Err(Invalid("another clip overlaps the loop"));
    }
    Ok(end)
}

pub(crate) fn apply(project: &mut Project, ids: Vec<ClipId>) -> Result<Created, Invalid> {
    group(project, ids, None, false)
}

/// A time selection supplies the container bounds before source materialization,
/// so audio events, MIDI occurrences and volume points retain their song timing.
fn group(
    project: &mut Project,
    ids: Vec<ClipId>,
    range: Option<&crate::TimeRange>,
    fresh_cycle: bool,
) -> Result<Created, Invalid> {
    if ids.is_empty() || ids.len() > MAX_CLIPS {
        return Err(Invalid("invalid clip grouping selection count"));
    }
    let selected: BTreeSet<_> = ids.iter().copied().collect();
    if selected.len() != ids.len() {
        return Err(Invalid("clip grouping contains duplicate ids"));
    }
    let mut owner = None;
    let mut found = 0;
    let mut audio = false;
    let mut midi = false;
    for track in project.tracks() {
        let a = track
            .clips()
            .iter()
            .filter(|c| selected.contains(&c.id()))
            .count();
        let m = track
            .midi_clips()
            .iter()
            .filter(|c| selected.contains(&c.id()))
            .count();
        if a + m != 0 {
            if owner.is_some() {
                return Err(Invalid(
                    "grouping clips across tracks would change routing; select one track",
                ));
            }
            owner = Some(track.id());
            found += a + m;
            audio |= a != 0;
            midi |= m != 0;
        }
    }
    if found != ids.len() {
        return Err(Invalid("selected arrangement clip no longer exists"));
    }
    if audio && midi {
        return Err(Invalid(
            "audio and midi cannot share one clip; select one kind",
        ));
    }
    let track = owner.ok_or(Invalid("selected track no longer exists"))?;
    if audio {
        return self::audio(project, track, &selected, range);
    }
    let row = project
        .track(track)
        .ok_or(Invalid("selected track no longer exists"))?;
    let mut clips: Vec<_> = row
        .midi_clips()
        .iter()
        .filter(|c| selected.contains(&c.id()))
        .collect();
    clips.sort_by_key(|c| (c.start(), c.id()));
    let start = match range {
        Some(range) => project.tempo_map().frame_to_beat(range.start())?.raw(),
        None => clips
            .first()
            .ok_or(Invalid("no midi clips selected"))?
            .start()
            .raw(),
    };
    let end = clips.iter().try_fold(start, |end, c| {
        c.start()
            .raw()
            .checked_add(c.length().raw())
            .map(|n| end.max(n))
            .ok_or(Invalid("grouped midi end overflow"))
    })?;
    let end = match range {
        Some(range) => project.tempo_map().frame_to_beat(range.end())?.raw(),
        None => end,
    };
    let length = BeatTime::from_raw(
        end.checked_sub(start)
            .ok_or(Invalid("grouped midi bounds reversed"))?,
    );
    crate::midi::validate_clip(BeatTime::from_raw(start), length)?;
    // A selected cycle may cut through the old pattern. Materialize just
    // the selected occurrences instead of retaining the longer loop brace.
    let pattern = if fresh_cycle {
        None
    } else {
        repeated_pattern(&clips, start, end)?
    };
    let count = if let Some(pattern) = &pattern {
        pattern.notes().len()
    } else {
        expansion_count(&clips)?
    };
    // Shared notes remain in the project budget until their last placement
    // is consumed, including peers on other tracks or in the Console.
    let retained_sources: BTreeSet<_> = project
        .aliases
        .members
        .iter()
        .filter_map(|(clip, source)| (!selected.contains(clip)).then_some(*source))
        .collect();
    let mut removed_sources = BTreeSet::new();
    let removed: usize = clips
        .iter()
        .filter(|clip| {
            project.clip_alias(clip.id()).is_none_or(|source| {
                !retained_sources.contains(&source) && removed_sources.insert(source)
            })
        })
        .map(|clip| clip.notes().len())
        .sum();
    if crate::midi::note_count(project)
        .checked_sub(removed)
        .and_then(|n| n.checked_add(count))
        .is_none_or(|n| n > midi_note_capacity())
    {
        return Err(Invalid("midi note limit reached"));
    }
    let mut merged = match pattern {
        Some(pattern) => pattern,
        None => midi_span(clips, start, length, count)?,
    };
    merged.id = project.assign_midi_clip_ids(&mut Arc::make_mut(&mut merged.source).notes)?;
    // Preserve unrelated material exactly; the canonical occupancy validator
    // refuses a new container spanning any nonselected clip, including audio.
    let row = project.track_mut(track)?;
    row.content
        .midi_clips
        .retain(|c| !selected.contains(&c.id()));
    let result = merged.id;
    project.track_mut(track)?.content.midi_clips.push(merged);
    validate_grouped_placements(project)?;
    Ok(Created::Clip(result))
}

fn expansion_count(clips: &[&MidiClip]) -> Result<usize, Invalid> {
    clips.iter().try_fold(0usize, |count, c| {
        count
            .checked_add(crate::midi::overwrite_occurrence_count(c)?)
            .filter(|n| *n <= midi_note_capacity())
            .ok_or(Invalid("grouped midi note expansion exceeds project limit"))
    })
}

/// Copies and split tails have fresh note IDs. Compare the authored data in
/// playback order, including expression and velocity, without cloning it.
fn same_pattern(a: &MidiClip, b: &MidiClip) -> bool {
    if a.active() != b.active() || a.volume() != b.volume() {
        return false;
    }
    if Arc::ptr_eq(&a.source, &b.source) {
        return true;
    }
    a.source_length() == b.source_length()
        && a.source_start() == b.source_start()
        && a.loop_start() == b.loop_start()
        && a.loop_end() == b.loop_end()
        && a.one_shot_boundary() == b.one_shot_boundary()
        && a.pattern_mode() == b.pattern_mode()
        && a.generator() == b.generator()
        && a.pattern_lengths() == b.pattern_lengths()
        && a.expression_lanes() == b.expression_lanes()
        && a.notes().len() == b.notes().len()
        && a.notes().iter().zip(b.notes()).all(|(x, y)| {
            x.start() == y.start()
                && x.duration() == y.duration()
                && x.active() == y.active()
                && x.pitch() == y.pitch()
                && x.channel() == y.channel()
                && x.velocity() == y.velocity()
                && x.expression() == y.expression()
                && x.expression_points() == y.expression_points()
        })
}

/// Extend a loop only across a gapless selection. A selection that restarts
/// the same finite cut can instead repeat that cut as its own pattern.
fn repeated_pattern(
    clips: &[&MidiClip],
    start: u64,
    end: u64,
) -> Result<Option<MidiClip>, Invalid> {
    let Some(&first) = clips.first() else {
        return Ok(None);
    };
    if !first.looping() && clips.len() == 1 {
        return Ok(None);
    }
    let mut cursor = start;
    for &clip in clips {
        if clip.start().raw() != cursor || !same_pattern(first, clip) {
            return Ok(None);
        }
        // Every placement end was checked when computing the outer bounds.
        cursor += clip.length().raw();
    }
    if cursor != end {
        return Ok(None);
    }
    let length = BeatTime::from_raw(end - start);
    if let Some(merged) = continuous_loop(clips, first, end, length)? {
        return Ok(Some(merged));
    }
    // Identical finite copies can also restart a partial loop or a one-shot.
    // Materialize just one placement so its cuts and automation repeat exactly.
    if clips.iter().all(|c| {
        c.looping() == first.looping()
            && c.length() == first.length()
            && c.playback_offset() == first.playback_offset()
            && c.content_view() == first.content_view()
    }) {
        let count = expansion_count(&[first])?;
        let mut merged = midi_span(vec![first], start, first.length(), count)?;
        merged.looping = true;
        merged.length = length;
        return Ok(Some(merged));
    }
    Ok(None)
}

/// In forward source time an intro can occur only once. After the intro,
/// offsets differing by whole periods are equivalent. A reversed selection
/// reads the low end of its source window from the last placement.
fn continuous_loop(
    clips: &[&MidiClip],
    first: &MidiClip,
    end: u64,
    length: BeatTime,
) -> Result<Option<MidiClip>, Invalid> {
    let Some(template) = clips.iter().find(|c| c.looping()) else {
        return Ok(None);
    };
    let reversed = first.source_playback()?.playback_reversed();
    let base = if reversed {
        clips.last().copied().unwrap_or(first)
    } else {
        first
    };
    let offset = base.source_playback()?.playback_offset().raw();
    let period = template.loop_end().raw() - template.loop_start().raw();
    let initial_end = template.loop_end().raw() - template.source_start().raw();
    let intro = if template.source_start() == template.loop_start() {
        0
    } else {
        initial_end
    };
    for clip in clips {
        let play = clip.source_playback()?;
        let actual = play.playback_offset().raw();
        if play.playback_reversed() != reversed
            || (!clip.looping() && actual + clip.length().raw() > initial_end)
        {
            return Ok(None);
        }
        let elapsed = if reversed {
            end - clip.start().raw() - clip.length().raw()
        } else {
            clip.start().raw() - first.start().raw()
        };
        let expected = offset
            .checked_add(elapsed)
            .ok_or(Invalid("grouped midi window overflow"))?;
        if actual != expected
            && (actual.min(expected) < intro || !actual.abs_diff(expected).is_multiple_of(period))
        {
            return Ok(None);
        }
    }
    let mut merged = first.clone();
    merged.source = Arc::clone(&template.source);
    merged.length = length;
    merged.playback_offset = BeatTime::from_raw(offset);
    merged.content_view = if reversed {
        let limit = offset
            .checked_add(length.raw())
            .ok_or(Invalid("grouped midi window overflow"))?;
        Some(crate::ContentWindow::new(offset, limit, true)?)
    } else {
        None
    };
    merged.source_playback()?;
    if !merged.active {
        merged.active = true;
        let source = Arc::make_mut(&mut merged.source);
        source.expression_lanes.clear();
        for note in &mut source.notes {
            note.active = false;
        }
    }
    Ok(Some(merged))
}

/// Selected clips arrive in non-overlapping song order. Points within each
/// lane can therefore be appended without sorting the combined timeline.
/// Materialize a finite MIDI span for grouping or a scene playback cell.
pub(crate) fn midi_span(
    clips: Vec<&MidiClip>,
    start: u64,
    length: BeatTime,
    count: usize,
) -> Result<MidiClip, Invalid> {
    let first = clips.first().ok_or(Invalid("no midi clips selected"))?;
    for clip in &clips {
        clip.require_baked()?;
    }
    // Use the largest scalar, keeping each scaled curve within its 0..=4 domain.
    let merged_gain = clips
        .iter()
        .map(|clip| clip.volume().clip_gain())
        .max_by_key(|gain| gain.millidb())
        .ok_or(Invalid("no midi clips selected"))?;
    let lanes = grouped_lanes(&clips, start)?;
    let mut notes = Vec::new();
    notes
        .try_reserve_exact(count)
        .map_err(|_| Invalid("could not reserve grouped midi notes"))?;
    let mut points = Vec::new();
    let has_volume = clips
        .iter()
        .any(|clip| !clip.volume().points().is_empty() || clip.volume().clip_gain() != merged_gain);
    for clip in &clips {
        let offset = clip
            .start()
            .raw()
            .checked_sub(start)
            .ok_or(Invalid("grouped midi placement precedes selection"))?;
        let playback = clip.source_playback()?;
        for note in clip.notes() {
            for occurrence in playback
                .note_occurrences(note.start(), note.duration())?
                .iter()
            {
                notes.push(crate::MidiNote {
                    id: NoteId(0),
                    active: note.active() && clip.active(),
                    start: BeatTime::from_raw(
                        offset
                            .checked_add(occurrence.timeline_start().raw())
                            .ok_or(Invalid("grouped note start overflow"))?,
                    ),
                    duration: occurrence.gate_duration(),
                    expression_points: crate::midi::materialize_note_expression(
                        note,
                        playback,
                        occurrence.timeline_start(),
                        occurrence.gate_duration(),
                    )?,
                    ..*note
                });
            }
        }
        // Implicit unity must stay implicit: ordinary MIDI preparation does
        // not require automation support when no source authored a curve.
        if !has_volume {
            continue;
        }
        let curve = clip
            .volume()
            .materialized(playback, BeatTime::ZERO, clip.length())?;
        let mut local = curve.points().to_vec();
        if local.is_empty() {
            local.extend([
                MidiClipVolumePoint::linear(BeatTime::ZERO, MidiClipGain::UNITY),
                MidiClipVolumePoint::linear(clip.length(), MidiClipGain::UNITY),
            ]);
        }
        let scale = f64::from(clip.volume().clip_gain().linear()) / f64::from(merged_gain.linear());
        let last = local.len() - 1;
        for (index, mut point) in local.into_iter().enumerate() {
            point.incoming = MidiClipGain::new(point.incoming.linear() * scale)?;
            point.value = MidiClipGain::new(point.value.linear() * scale)?;
            // The right side of the source's exclusive end is inaudible.
            if index == last {
                point.value = point.incoming;
            }
            point.beat = BeatTime::from_raw(
                offset
                    .checked_add(point.beat.raw())
                    .ok_or(Invalid("grouped volume point overflow"))?,
            );
            if let Some(previous) = points.last_mut() {
                let previous: &mut MidiClipVolumePoint = previous;
                if previous.beat == point.beat {
                    previous.value = point.value;
                    continue;
                }
                // Hold the outgoing level across silence and jump at the next start.
                if index == 0 {
                    point.incoming = previous.value;
                }
            }
            if points.len() == crate::MAX_MIDI_VOLUME_POINTS_PER_CLIP {
                return Err(Invalid("grouped clip volume point limit reached"));
            }
            points.push(point);
        }
    }
    // Existing sources have disjoint authored pitches, but loop seams may
    // retrigger. They are clipped by the playback owner before concatenation.
    notes.sort_by_key(|n| (n.start(), n.pitch(), n.channel()));
    let mut merged = MidiClip {
        content_view: None,
        active: true,
        playback_offset: BeatTime::ZERO,
        name: first.name().into(),
        flavor: first.flavor(),
        id: ClipId(0),
        start: BeatTime::from_raw(start),
        length,
        volume: MidiClipVolume::new(points, length)?.with_clip_gain(merged_gain),
        source: Arc::new(MidiSource::defaults(length)),
    };
    let source = Arc::make_mut(&mut merged.source);
    source.notes = notes;
    source.expression_lanes = lanes;
    Ok(merged)
}

fn grouped_lanes(
    clips: &[&MidiClip],
    start: u64,
) -> Result<Vec<crate::MidiExpressionLane>, Invalid> {
    let mut lanes: Vec<crate::MidiExpressionLane> = Vec::new();
    let mut remaining = crate::MAX_MIDI_EXPRESSION_POINTS;
    for clip in clips.iter().filter(|clip| clip.active()) {
        for mut lane in crate::midi::retained_lanes(clip, 0, clip.length().raw())? {
            remaining = remaining
                .checked_sub(lane.points.len())
                .ok_or(Invalid("grouped midi expression point limit reached"))?;
            let offset = clip
                .start()
                .raw()
                .checked_sub(start)
                .ok_or(Invalid("grouped midi placement precedes selection"))?;
            for point in &mut lane.points {
                point.beat = BeatTime::from_raw(offset + point.beat.raw());
            }
            match lanes.binary_search_by_key(&lane.kind, |item| item.kind) {
                Ok(index) => {
                    let points = &mut lanes[index].points;
                    points
                        .try_reserve(lane.points.len())
                        .map_err(|_| Invalid("could not reserve grouped midi expression points"))?;
                    points.append(&mut lane.points);
                }
                Err(index) => {
                    if lanes.len() == crate::MAX_MIDI_CC_LANES {
                        return Err(Invalid("grouped midi expression lane limit reached"));
                    }
                    lanes.insert(index, lane);
                }
            }
        }
    }
    Ok(lanes)
}

fn audio(
    project: &mut Project,
    track: crate::TrackId,
    selected: &BTreeSet<ClipId>,
    range: Option<&crate::TimeRange>,
) -> Result<Created, Invalid> {
    use crate::{
        AudioClipEdit, AudioEvent, AudioEvents, ClipFade, ClipGain, MAX_AUDIO_EVENTS,
        RetainedAudioRoot,
    };
    let row = project
        .track(track)
        .ok_or(Invalid("selected track no longer exists"))?;
    let mut clips: Vec<_> = row
        .clips()
        .iter()
        .filter(|c| selected.contains(&c.id()))
        .collect();
    clips.sort_by_key(|c| (c.start(), c.id()));
    let first = clips.first().ok_or(Invalid("no audio clips selected"))?;
    // Short exterior pieces stay in the source domain. Only the visible
    // window follows the time selection, so either edge can be restored.
    let start = range.map_or(first.start(), |r| r.start().min(first.start()));
    let end = clips.iter().try_fold(start, |end, clip| {
        clip.start()
            .checked_add(clip.duration())
            .map(|n| end.max(n))
            .ok_or(Invalid("grouped audio end overflow"))
    })?;
    let end = range.map_or(end, |r| r.end().max(end));
    let duration = end
        .checked_sub(start)
        .ok_or(Invalid("grouped audio bounds reversed"))?;
    if duration > crate::MAX_AUDIO_DOMAIN_FRAMES {
        return Err(Invalid("grouped audio exceeds bounded preparation length"));
    }
    // Retained source events still have disjoint, replacement semantics.
    // Top-level crossfades must not be silently flattened into that program.
    let mut previous_end = start;
    for clip in &clips {
        let first = clip.start().max(start);
        let last = clip
            .start()
            .checked_add(clip.duration())
            .ok_or(Invalid("grouped audio end overflow"))?
            .min(end);
        if first < last {
            if first < previous_end {
                return Err(Invalid(
                    "grouping overlapping audio crossfades is unsupported; keep the clips separate",
                ));
            }
            previous_end = last;
        }
    }
    let mut sources = Vec::new();
    let mut events = Vec::new();
    let tempo = Arc::clone(&project.tempo_map);
    for clip in &clips {
        let offset = clip.start() - start;
        let neutral_group = clip.has_retained_audio_roots()
            && clip.audio_edit().is_some_and(|edit| {
                edit.content_view.is_none()
                    && edit.placement.is_none()
                    && clip.gain() == ClipGain::UNITY
                    && edit.domain.fade.is_neutral()
            });
        if neutral_group {
            let edit = clip
                .audio_edit()
                .ok_or(Invalid("grouped audio root missing"))?;
            let sequence = edit
                .domain
                .events
                .as_ref()
                .ok_or(Invalid("grouped audio events missing"))?;
            let mut remap = std::collections::BTreeMap::new();
            for root in &sequence.sources {
                if sources.len() == MAX_AUDIO_EVENTS {
                    return Err(Invalid("grouped audio source limit reached"));
                }
                let id = sources.len() as u64 + 1;
                let mut retained = root.clone();
                retained.id = id;
                sources
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve grouped audio roots"))?;
                sources.push(retained);
                remap.insert(root.id, id);
            }
            for event in &sequence.events {
                let a = event.start.max(edit.view_start);
                let b = event.end.min(edit.view_end);
                if a >= b {
                    continue;
                }
                let source = *remap
                    .get(&event.source)
                    .ok_or(Invalid("grouped audio contains an unsupported self source"))?;
                if events.len() == MAX_AUDIO_EVENTS {
                    return Err(Invalid("grouped audio event limit reached"));
                }
                events
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve grouped audio events"))?;
                events.push(AudioEvent {
                    active: event.active && clip.active(),
                    gain: event.gain,
                    fade: event.fade,
                    source,
                    id: events.len() as u64 + 1,
                    start: offset + a - edit.view_start,
                    end: offset + b - edit.view_start,
                    source_start: event
                        .source_start
                        .checked_add(a - event.start)
                        .ok_or(Invalid("grouped audio source overflow"))?,
                });
            }
        } else {
            let mut retain = |fragment: crate::Clip| -> Result<(), Invalid> {
                let offset = fragment.start() - start;
                let length = fragment.duration();
                if sources.len() == MAX_AUDIO_EVENTS {
                    return Err(Invalid("grouped audio source limit reached"));
                }
                let id = sources.len() as u64 + 1;
                sources
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve grouped audio roots"))?;
                sources.push(RetainedAudioRoot {
                    id,
                    clip: fragment,
                    tempo: Arc::clone(&tempo),
                });
                if events.len() == MAX_AUDIO_EVENTS {
                    return Err(Invalid("grouped audio event limit reached"));
                }
                events
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve grouped audio events"))?;
                events.push(AudioEvent {
                    active: clip.active(),
                    gain: crate::ClipGain::UNITY,
                    fade: None,
                    source: id,
                    id: events.len() as u64 + 1,
                    start: offset,
                    end: offset + length,
                    source_start: 0,
                });
                Ok(())
            };
            if clip
                .audio_edit()
                .is_some_and(|edit| edit.repeat_period.is_some())
            {
                // Retained roots cannot encode a silent repeat period. Keep each
                // audible pass as a one-shot and leave the gaps between events empty.
                let projection = crate::AudioViewProjection::new(clip, &tempo)?;
                for index in 0..projection.occurrence_count() {
                    let pass = projection.occurrence(index)?;
                    retain(crate::preview_clip_fragment_with_tempo(
                        clip,
                        pass.destination_start,
                        pass.destination_end,
                        pass.destination_start,
                        &tempo,
                    )?)?;
                }
            } else {
                retain((*clip).clone())?;
            }
        }
        if events.len() > MAX_AUDIO_EVENTS {
            return Err(Invalid("grouped audio event limit reached"));
        }
    }
    let mut merged = (*first).clone();
    merged.active = true;
    merged.start = start;
    merged.duration = duration;
    merged.source_offset = 0;
    merged.source_length = project
        .asset(merged.asset())
        .ok_or(Invalid("grouped audio media missing"))?
        .playback_frames();
    merged.source_phase = 0;
    merged.looping = false;
    merged.gain = ClipGain::UNITY;
    merged.fade = ClipFade::neutral(duration)?;
    let mut edit = AudioClipEdit::capture(&merged);
    Arc::make_mut(&mut edit.domain).events = Some(Arc::new(AudioEvents {
        warp_sources: Vec::new(),
        next_id: events.len() as u64 + 1,
        events,
        sources,
    }));
    merged.edit = Some(Arc::new(edit));
    if let Some(range) = range
        && (start != range.start() || end != range.end())
    {
        merged = crate::preview_clip_fragment_with_tempo(
            &merged,
            range.start(),
            range.end(),
            range.start(),
            &tempo,
        )?;
    }
    merged.id = ClipId(project.allocate_id()?);
    let result = merged.id;
    let row = project.track_mut(track)?;
    row.content
        .audio_clips
        .retain(|c| !selected.contains(&c.id()));
    row.content.audio_clips.push(merged);
    validate_grouped_placements(project)?;
    Ok(Created::Clip(result))
}

fn validate_grouped_placements(project: &mut Project) -> Result<(), Invalid> {
    // The retained audio roots own content, while alias membership names live
    // placements. Reconcile the consumed IDs before validating the snapshot.
    crate::clip_alias_commands::prune(project);
    project.validate_in_place()?;
    Ok(())
}

pub(crate) fn event_range(
    project: &mut Project,
    clip: ClipId,
    start: u64,
    end: u64,
) -> Result<Created, Invalid> {
    let original = project
        .clip(clip)
        .ok_or(Invalid("audio clip no longer exists"))?
        .clone();
    let root = original.audio_event_root();
    if root.content_view.is_some() {
        return Err(Invalid(
            "group source events before reversing their clip; directed range grouping is unsupported",
        ));
    }
    if root.placement.is_some() || start >= end || start < root.view_start || end > root.view_end {
        return Err(Invalid(
            "select one positive audio span inside a single placed occurrence",
        ));
    }
    if !original
        .audio_events()
        .events
        .iter()
        .any(|event| event.start < end && start < event.end)
    {
        return Err(Invalid("selected range contains no audio events"));
    }
    if start == root.view_start && end == root.view_end {
        return Err(Invalid("selected audio is already one clip"));
    }
    let visible = root.root_frame_at(root.view_start, project.tempo_map())?;
    let first = original
        .start()
        .checked_add(
            root.root_frame_at(start, project.tempo_map())?
                .checked_sub(visible)
                .ok_or(Invalid("audio selection precedes its view"))?,
        )
        .ok_or(Invalid("audio selection start overflow"))?;
    let last = original
        .start()
        .checked_add(
            root.root_frame_at(end, project.tempo_map())?
                .checked_sub(visible)
                .ok_or(Invalid("audio selection precedes its view"))?,
        )
        .ok_or(Invalid("audio selection end overflow"))?;
    let outer_end = original
        .start()
        .checked_add(original.duration())
        .ok_or(Invalid("audio clip end overflow"))?;
    if first >= last || last > outer_end {
        return Err(Invalid("audio selection has no placed sample span"));
    }
    let track = project
        .tracks()
        .iter()
        .find(|t| t.clips().iter().any(|c| c.id() == clip))
        .map(|t| t.id())
        .ok_or(Invalid("audio clip track missing"))?;
    let mut fragments = Vec::new();
    for (a, b) in [(original.start(), first), (first, last), (last, outer_end)] {
        if a == b {
            continue;
        }
        let mut fragment =
            crate::preview_clip_fragment_with_tempo(&original, a, b, a, project.tempo_map())?;
        if a != original.start() || a == first {
            fragment.id = ClipId(project.allocate_id()?);
        }
        if fragment.edit.is_none() {
            fragment.edit = Some(Arc::new(crate::AudioClipEdit::capture(&fragment)));
        }
        fragments.push(fragment);
    }
    let result = fragments
        .iter()
        .find(|c| c.start() == first)
        .map(|c| c.id())
        .ok_or(Invalid("grouped audio selection missing"))?;
    let row = project.track_mut(track)?;
    row.content.audio_clips.retain(|c| c.id() != clip);
    row.content.audio_clips.extend(fragments);
    project.validate_in_place()?;
    Ok(Created::Clip(result))
}

/// One Shift+D displacement at the current right edge of a placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopStep {
    Audio { clip: ClipId, frames: u64 },
    Midi { clip: ClipId, length: BeatTime },
}

impl LoopStep {
    pub fn clip(self) -> ClipId {
        match self {
            Self::Audio { clip, .. } | Self::Midi { clip, .. } => clip,
        }
    }
}

impl Project {
    /// Resolve one additional cycle per clip, ordered by selection ID.
    pub fn loop_steps(&self, clips: &[ClipId]) -> Result<Vec<LoopStep>, Invalid> {
        if let [clip] = clips {
            return self.next_loop_step(*clip).map(|step| vec![step]);
        }
        let selected = crate::clip_selection_edit::selection_ids(clips)?;
        let mut steps = Vec::new();
        steps
            .try_reserve_exact(selected.len())
            .map_err(|_| Invalid("could not reserve loop steps"))?;
        for track in self.tracks() {
            for clip in track.clips().iter().filter(|c| selected.contains(&c.id())) {
                steps.push(self.audio_loop_step(clip)?);
            }
            for clip in track
                .midi_clips()
                .iter()
                .filter(|c| selected.contains(&c.id()))
            {
                steps.push(Self::midi_loop_step(clip));
            }
        }
        if steps.len() != selected.len() {
            return Err(Invalid("selected arrangement clip no longer exists"));
        }
        steps.sort_unstable_by_key(|step| step.clip());
        Ok(steps)
    }

    pub fn loop_step(&self, clip: ClipId) -> Option<LoopStep> {
        self.next_loop_step(clip).ok()
    }

    fn next_loop_step(&self, clip: ClipId) -> Result<LoopStep, Invalid> {
        if let Some(audio) = self.clip(clip) {
            return self.audio_loop_step(audio);
        }
        self.midi_clip(clip)
            .map(Self::midi_loop_step)
            .ok_or(Invalid("selected arrangement clip no longer exists"))
    }

    fn midi_loop_step(clip: &MidiClip) -> LoopStep {
        // RepeatOuterEnd captures the visible span of a source-end one-shot.
        let length = if !clip.looping()
            && clip.one_shot_boundary() == crate::MidiOneShotBoundary::SourceEnd
        {
            clip.length()
        } else {
            BeatTime::from_raw(clip.loop_end().raw() - clip.loop_start().raw())
        };
        LoopStep::Midi {
            clip: clip.id(),
            length,
        }
    }

    fn audio_loop_step(&self, clip: &crate::Clip) -> Result<LoopStep, Invalid> {
        // Use the same cycle and destination clock as the Arrangement. A beat
        // after a tempo change may span a different number of frames.
        let tempo = self.tempo_map();
        let next = if let Some(repeats) = clip.repeat_cycles(tempo)? {
            let elapsed = repeats.cycles().elapsed_with_next_repeat();
            u64::try_from(repeats.frame_at_elapsed(elapsed)?)
                .map_err(|_| Invalid("audio repeat exceeds timeline"))?
        } else {
            let view = crate::AudioViewProjection::new(clip, tempo)?;
            let elapsed = view
                .elapsed_at_frame(view.outer_frame_bounds().1)?
                .checked_add(view.repeat_period())
                .ok_or(Invalid("audio repeat exceeds timeline"))?;
            view.frame_at_elapsed(elapsed)?
        };
        let frames = next
            .checked_sub(clip.start())
            .and_then(|length| length.checked_sub(clip.duration()))
            .filter(|n| *n > 0)
            .ok_or(Invalid("audio repeat needs at least one frame"))?;
        Ok(LoopStep::Audio {
            clip: clip.id(),
            frames,
        })
    }

    pub fn duplicate_as_loop(&self, step: LoopStep) -> Result<crate::Command, Invalid> {
        match step {
            LoopStep::Audio { clip, frames } => {
                let audio = self.clip(clip).ok_or(Invalid("missing loop clip"))?;
                let project_frame = audio
                    .start()
                    .checked_add(audio.duration())
                    .and_then(|end| end.checked_add(frames))
                    .ok_or(Invalid("audio loop end overflow"))?;
                Ok(crate::Command::from(
                    crate::ClipCommand::ResizeAudioClipView {
                        clip,
                        operation: crate::AudioViewResizeOperation::RepeatOuterEnd {
                            project_frame,
                        },
                    },
                ))
            }
            LoopStep::Midi { clip, length } => {
                let midi = self.midi_clip(clip).ok_or(Invalid("missing loop clip"))?;
                let beat = midi
                    .start()
                    .raw()
                    .checked_add(midi.length().raw())
                    .and_then(|end| end.checked_add(length.raw()))
                    .map(BeatTime::from_raw)
                    .ok_or(Invalid("midi loop end overflow"))?;
                Ok(crate::Command::from(
                    crate::MidiCommand::ResizeMidiClipView {
                        clip,
                        operation: crate::MidiViewResizeOperation::RepeatOuterEnd { beat },
                    },
                ))
            }
        }
    }
}

/// Fresh groups have a zero-based source ending at the selection end.
/// Set the brace before extending so the prefix plays exactly once.
fn set_loop_after_intro(
    project: &mut Project,
    clip: ClipId,
    frame: u64,
    beat: BeatTime,
) -> Result<(), Invalid> {
    let command = if let Some(audio) = project.clip(clip) {
        crate::Command::from(crate::ClipCommand::ResizeAudioClipView {
            clip,
            operation: crate::AudioViewResizeOperation::ScopeRange {
                start: frame
                    .checked_sub(audio.start())
                    .ok_or(Invalid("invalid audio loop start"))?,
                end: audio.duration(),
                looping: true,
            },
        })
    } else {
        let midi = project
            .midi_clip(clip)
            .ok_or(Invalid("missing midi loop"))?;
        crate::Command::from(crate::MidiCommand::ResizeMidiClipView {
            clip,
            operation: crate::MidiViewResizeOperation::ScopeRange {
                start: BeatTime::from_raw(
                    beat.raw()
                        .checked_sub(midi.start().raw())
                        .ok_or(Invalid("invalid midi loop start"))?,
                ),
                end: midi.length(),
                looping: true,
            },
        })
    };
    project.apply(command)?;
    Ok(())
}

/// Use the ordinary split owners so retained source windows, processing and MIDI
/// gates follow the same law as explicit cuts. Each populated row spans the full
/// selection, including empty margins. Publish only after every row groups.
pub(crate) fn time_range(
    project: &mut Project,
    range: &crate::TimeRange,
    mode: TimeRangeGrouping,
) -> Result<Created, Invalid> {
    range.validate_canonical_subset(project)?;
    let repeat_end = (mode == TimeRangeGrouping::Repeat)
        .then(|| continuation_end(project, range))
        .transpose()?;
    let tempo = project.tempo_map();
    let left = tempo.frame_to_beat(range.start())?;
    let right = tempo.frame_to_beat(range.end())?;
    let mut candidate = project.clone();
    let mut result = None;
    let duplicate = matches!(mode, TimeRangeGrouping::LoopDuplicate { .. });
    // Only ordinary grouping can retain a short exterior piece under the
    // group's edges. Explicit loop operations need their original cuts.
    let ordinary_group = matches!(
        mode,
        TimeRangeGrouping::Existing | TimeRangeGrouping::CreateIfEmpty
    );
    let keep_short_edges = ordinary_group && range.end() >= tempo.minimum_clip_end_frame(left)?;
    let mut loops = Vec::new();
    for track in range.tracks() {
        if matches!(mode, TimeRangeGrouping::LoopDuplicate { extend: true }) {
            let row = candidate
                .track(*track)
                .ok_or(Invalid("selected track no longer exists"))?;
            // A fresh group starts at source zero, possibly with a one-shot
            // lead-in before the selected cycle. Match its brace in that clock.
            let audio = row.clips().iter().find(|c| {
                c.repeats()
                    && (c.start() == range.start()
                        || (c.start() < range.start()
                            && c.audio_edit().is_some_and(|edit| {
                                edit.loop_bounds()
                                    == (range.start() - c.start(), range.end() - c.start())
                            })))
                    && c.start().saturating_add(c.duration()) >= range.end()
            });
            let midi = row.midi_clips().iter().find(|c| {
                c.looping()
                    && (c.start() == left
                        || (c.start() < left
                            && c.loop_start().raw() == left.raw() - c.start().raw()
                            && c.loop_end().raw() == right.raw() - c.start().raw()))
                    && c.start().raw().saturating_add(c.length().raw()) >= right.raw()
            });
            if let Some(id) = audio.map(|c| c.id()).or_else(|| midi.map(|c| c.id())) {
                loops.push(id);
                result = Some(Created::Clip(id));
            }
            continue;
        }
        let mut audio_start = range.start();
        let mut audio_end = range.end();
        // Only a selection contained in a single loop inherits its prefix.
        // Leave the left edge intact so notes crossing it keep their gates.
        let mut lead_in = false;
        for (frame, beat) in [(range.start(), left), (range.end(), right)] {
            let row = candidate
                .track(*track)
                .ok_or(Invalid("selected track no longer exists"))?;
            let mut cuts = Vec::new();
            for clip in row.clips() {
                let end = clip
                    .start()
                    .checked_add(clip.duration())
                    .ok_or(Invalid("clip end overflow"))?;
                if clip.start() < frame && frame < end {
                    // A duration rounded before placement can land one frame
                    // beyond a rounded grid line. Keep that outside frame with
                    // the clip, without changing MIDI or explicit loop bounds.
                    if ordinary_group {
                        if frame == range.start() && frame - clip.start() == 1 {
                            audio_start = clip.start();
                            continue;
                        }
                        if frame == range.end() && end - frame == 1 {
                            audio_end = end;
                            continue;
                        }
                    }
                    if keep_short_edges {
                        let (a, b) = if frame == range.start() {
                            (clip.start(), frame)
                        } else {
                            (frame, end)
                        };
                        if !tempo.keep_frame_fragment(a, b, clip.duration())? {
                            continue;
                        }
                    }
                    if duplicate && frame == range.start() && clip.repeats() && end >= range.end() {
                        lead_in = true;
                        continue;
                    }
                    cuts.push(crate::Command::from(crate::ClipCommand::SplitClip {
                        clip: clip.id(),
                        frame,
                    }));
                }
            }
            for clip in row.midi_clips() {
                let end = clip
                    .start()
                    .raw()
                    .checked_add(clip.length().raw())
                    .ok_or(Invalid("midi clip end overflow"))?;
                if clip.start() < beat && beat.raw() < end {
                    if duplicate && frame == range.start() && clip.looping() && end >= right.raw() {
                        lead_in = true;
                        continue;
                    }
                    cuts.push(crate::Command::from(crate::MidiCommand::SplitMidiClip {
                        clip: clip.id(),
                        beat,
                    }));
                }
            }
            for cut in cuts {
                candidate.apply(cut)?;
            }
        }
        let row = candidate
            .track(*track)
            .ok_or(Invalid("selected track no longer exists"))?;
        let adjusted;
        let range = if audio_start != range.start() || audio_end != range.end() {
            adjusted = crate::TimeRange::new(vec![*track], audio_start, audio_end)?;
            &adjusted
        } else {
            range
        };
        let mut ids = Vec::new();
        for clip in row.clips() {
            if clip.start().saturating_add(clip.duration()) > range.start()
                && clip.start() < range.end()
            {
                ids.push(clip.id());
            }
        }
        for clip in row.midi_clips() {
            if clip.start().raw().saturating_add(clip.length().raw()) > left.raw()
                && clip.start() < right
            {
                ids.push(clip.id());
            }
        }
        match ids.as_slice() {
            [] => continue,
            [_] if lead_in => {
                let Created::Clip(id) = group(&mut candidate, ids, None, true)? else {
                    return Err(Invalid("missing grouped clip"));
                };
                set_loop_after_intro(&mut candidate, id, range.start(), left)?;
                result = Some(Created::Clip(id));
            }
            _ if lead_in => return Err(Invalid("another clip overlaps the loop")),
            // An exact single-clip selection already has the requested bounds.
            // Preserve its source representation, including directed/processed groups.
            [id] if ordinary_group
                && (row.clips().iter().any(|clip| {
                    clip.id() == *id
                        && clip.start() == range.start()
                        && clip.duration() == range.end() - range.start()
                }) || row.midi_clips().iter().any(|clip| {
                    clip.id() == *id
                        && clip.start() == left
                        && clip.length().raw() == right.raw() - left.raw()
                })) =>
            {
                result = Some(Created::Clip(*id));
            }
            _ => result = Some(group(&mut candidate, ids, Some(range), duplicate)?),
        }
        if duplicate && let Some(Created::Clip(id)) = &result {
            loops.push(*id);
        }
    }
    if result.is_none()
        && matches!(
            mode,
            TimeRangeGrouping::CreateIfEmpty | TimeRangeGrouping::LoopDuplicate { extend: false }
        )
    {
        let length = BeatTime::from_raw(right.raw() - left.raw());
        // Reuse the ordinary blank MIDI clip on hybrid lanes. Validate its
        // actual beat-to-frame projection before allowing placement to cut any
        // adjacent content, even when frame/beat conversion rounds an edge.
        let start = project.tempo_map().beat_to_frame(left)?;
        let end = project.tempo_map().beat_to_frame(right)?;
        for &track in range.tracks() {
            let row = project
                .track(track)
                .ok_or(Invalid("selected track no longer exists"))?;
            if row.is_group() {
                continue;
            }
            if row.clips().iter().any(|clip| {
                clip.start() < end && clip.start().saturating_add(clip.duration()) > start
            }) || row.midi_clips().iter().any(|clip| {
                clip.start() < right
                    && clip.start().raw().saturating_add(clip.length().raw()) > left.raw()
            }) {
                return Err(Invalid("selected time range overlaps a clip"));
            }
            result = Some(candidate.apply(crate::Command::from(
                crate::MidiCommand::PlaceMidiClip {
                    track,
                    start: left,
                    length,
                },
            ))?);
            if duplicate && let Some(Created::Clip(id)) = &result {
                loops.push(*id);
            }
        }
    }
    for id in loops {
        let step = if candidate.clip(id).is_some() {
            LoopStep::Audio {
                clip: id,
                frames: range.duration(),
            }
        } else {
            let ticks = right
                .raw()
                .checked_sub(left.raw())
                .filter(|n| *n > 0)
                .ok_or(Invalid("select a longer midi range"))?;
            LoopStep::Midi {
                clip: id,
                length: BeatTime::from_raw(ticks),
            }
        };
        candidate.apply(candidate.duplicate_as_loop(step)?)?;
    }
    let result = result.ok_or(Invalid("selected time range contains no clips"))?;
    if let Some(project_frame) = repeat_end {
        let Created::Clip(clip) = result else {
            return Err(Invalid("select audio to regroup a loop"));
        };
        crate::audio_edit::resize_view(
            &mut candidate,
            clip,
            crate::AudioViewResizeOperation::RepeatOuterEnd { project_frame },
        )?;
    }
    *project = candidate;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BeatTime, Command, Editor};

    #[test]
    fn repeat_step_uses_one_musical_cycle_at_the_current_right_edge() {
        use crate::{ClipCommand, Tempo, TrackCommand, WarpMode};
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(ClipCommand::ImportAudioTrack {
                name: "beat".into(),
                path: "beat.wav".into(),
                sample_rate: 48_000,
                frames: 24_000,
            }))
            .unwrap()
        else {
            panic!("imported beat")
        };
        let project = editor.project();
        let settings = crate::default_audio_warp(
            project.clip(clip).unwrap(),
            project.tempo_map(),
            WarpMode::RePitch,
        )
        .unwrap();
        editor
            .execute(Command::from(ClipCommand::SetAudioClipWarp {
                clip,
                settings: Some(settings),
            }))
            .unwrap();
        editor
            .execute(Command::from(TrackCommand::SetTempoPoint {
                beat: BeatTime::ONE,
                tempo: Tempo::new(60_000_000).unwrap(),
            }))
            .unwrap();
        for end in [72_000, 120_000] {
            let project = editor.project();
            let step = project.loop_step(clip).unwrap();
            assert_eq!(
                step,
                LoopStep::Audio {
                    clip,
                    frames: 48_000
                }
            );
            editor
                .execute(project.duplicate_as_loop(step).unwrap())
                .unwrap();
            assert_eq!(editor.project().clip(clip).unwrap().duration(), end);
        }
    }

    #[test]
    fn group_rejects_empty_duplicate_and_unknown_selections() {
        let mut project = Project::new(48_000).unwrap();
        assert!(apply(&mut project, Vec::new()).is_err());
        assert!(apply(&mut project, vec![ClipId(1), ClipId(1)]).is_err());
        assert!(apply(&mut project, vec![ClipId(999)]).is_err());
    }

    #[test]
    fn regroup_requires_a_continuing_loop_and_preserves_history_on_refusal() {
        use crate::{ClipCommand, TimeRange};
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { clip, track, .. } = editor
            .execute(Command::from(ClipCommand::ImportAudioTrack {
                name: "test".into(),
                path: "test.wav".into(),
                sample_rate: 48_000,
                frames: 48_000,
            }))
            .unwrap()
        else {
            panic!("import");
        };
        let regroup = |end| {
            Command::from(ClipCommand::RegroupAudioLoop(
                TimeRange::new(vec![track], 0, end).unwrap(),
            ))
        };
        let before = editor.project().clone();
        assert!(editor.execute(regroup(24_000)).is_err());
        assert_eq!(editor.project(), &before);
        editor
            .execute(Command::from(ClipCommand::SetClipLooping {
                clip,
                looping: true,
            }))
            .unwrap();
        assert!(editor.execute(regroup(48_000)).is_err());
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
    }

    #[test]
    fn grouping_two_same_track_midi_clips_spans_their_outer_range() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "m".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(a) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(2).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip a")
        };
        let Created::Clip(b) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::from_quarters(4).unwrap(),
                length: BeatTime::from_quarters(2).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip b")
        };
        let Created::Clip(grouped) = editor
            .execute(Command::from(crate::ClipCommand::GroupClips(vec![a, b])))
            .unwrap()
        else {
            panic!("grouped clip")
        };
        let clip = editor.project().midi_clip(grouped).unwrap();
        assert_eq!(clip.start(), BeatTime::ZERO);
        assert_eq!(clip.length(), BeatTime::from_quarters(6).unwrap());
    }
}
