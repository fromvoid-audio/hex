use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioViewResizeOperation {
    /// Slip the first read cursor in the retained root clock. The arrangement
    /// gate and both cycle markers stay fixed; finite reads leave a silent tail
    /// when the new cursor reaches the cycle end before the outer gate ends.
    /// Aligned frame-clock directed repeats retain their finite read window.
    /// A live musical request that rounds to an empty first read resolves to
    /// the last complete destination-frame quantum in the retained cycle.
    PlayStart {
        position: u64,
    },
    /// Select a processing-root cycle while keeping the arrangement gate.
    CycleRange {
        start: u64,
        end: u64,
        looping: bool,
    },
    /// Set the scope to the selected processing-root cycle. A clip that stays
    /// in Repeat keeps its arrangement gate; other scope edits align the gate
    /// with the new range.
    /// Scope movement is independent of the first read cursor. Keep an
    /// existing play start inside the new scope, otherwise use the scope start.
    /// Frozen processing keeps its original source clock and exact gate frames.
    /// Positions use this clip's AudioDomainClock (frames or raw BeatTime).
    /// Source processing, hidden events and original media remain retained.
    ScopeRange {
        start: u64,
        end: u64,
        looping: bool,
    },
    /// Resize the outer span while preserving an existing Once/Repeat mode.
    OuterEnd {
        project_frame: u64,
    },
    /// Explicit corner gesture: enable Repeat and resize in one transaction.
    RepeatOuterEnd {
        project_frame: u64,
    },
    CycleEnd {
        project_frame: u64,
    },
}

/// Copy-only scalar preview, including the resolved first root cursor. Directed
/// metadata updates stay private to this owner. Canonical commands recompute the
/// operation against current state; a GUI cannot submit a validated replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioViewResize {
    pub view_start: u64,
    pub view_end: u64,
    pub reference_start_raw: Option<i128>,
    pub placement: AudioViewPlacement,
    pub(super) repeat_period: Option<u64>,
    pub frame_start: u64,
    pub frame_end: u64,
    /// Resolved first root cursor for PlayStart; other operations return None.
    pub play_start_position: Option<u64>,
    // Owner-only metadata update; the GUI cannot submit this preview as an edit.
    pub(super) content_override: Option<AudioContentView>,
    // Owner-only destination start when the cycle markers move the gate.
    pub(super) outer_start: Option<u64>,
}

// A live phase changes the processing origin. The final source tick under
// the old origin can round to an empty intro at the fixed destination clock.
// Resolve only that unreadable case to a complete destination-frame quantum.
fn readable_musical_start(
    tempo: &TempoMap,
    start: i128,
    view: std::ops::Range<u64>,
    position: u64,
) -> Result<u64, Invalid> {
    let remaining = view
        .end
        .checked_sub(position)
        .filter(|length| *length > 0)
        .ok_or(Invalid("play start must be inside the retained cycle"))?;
    let end = start
        .checked_add(i128::from(remaining))
        .ok_or(Invalid("play start boundary overflow"))?;
    let first_frame = audio_projection_frame(tempo, start)?;
    if audio_projection_frame(tempo, end)? != first_frame {
        return Ok(position);
    }
    let next_frame = first_frame
        .checked_add(1)
        .ok_or(Invalid("play start frame overflow"))?;
    let quantum = audio_projection_beat(tempo, next_frame)?
        .checked_sub(start)
        .and_then(|length| u64::try_from(length).ok())
        .filter(|length| *length > 0)
        .ok_or(Invalid("play start frame has no positive beat quantum"))?;
    Ok(position.min(view.end.saturating_sub(quantum).max(view.start)))
}

// A frozen read retains its original processing clock even when the gate and
// first read move independently. Rebuild its carrier around the same root and
// derive the outer length from the exact requested destination endpoints.
fn frozen_gate_carrier(
    edit: &AudioClipEdit,
    tempo: &TempoMap,
    view_start: u64,
    placement: &mut AudioViewPlacement,
    gate: (u64, u64),
) -> Result<(i128, i128), Invalid> {
    let reference = edit
        .processing_origin()?
        .checked_add(i128::from(view_start))
        .and_then(|value| value.checked_add(i128::from(placement.cycle_phase)))
        .ok_or(Invalid("frozen audio carrier reference overflow"))?;
    let first = audio_projection_frame(tempo, reference)?;
    let displacement = i128::from(gate.0)
        .checked_sub(first)
        .ok_or(Invalid("frozen audio gate displacement overflow"))?;
    let end = audio_projection_beat(
        tempo,
        i128::from(gate.1)
            .checked_sub(displacement)
            .ok_or(Invalid("frozen audio gate end overflow"))?,
    )?;
    let length = end
        .checked_sub(reference)
        .and_then(|length| u64::try_from(length).ok())
        .filter(|length| *length > 0)
        .ok_or(Invalid("frozen audio gate must have a positive span"))?;
    placement.outer_length = AudioDomainClock::Beats(BeatTime::from_raw(length));
    Ok((reference, displacement))
}

pub fn preview_view_resize(
    clip: &Clip,
    tempo: &TempoMap,
    operation: AudioViewResizeOperation,
) -> Result<AudioViewResize, Invalid> {
    if clip
        .audio_edit()
        .is_some_and(|edit| edit.repeat_period.is_some())
        && !matches!(
            operation,
            AudioViewResizeOperation::CycleEnd { .. }
                | AudioViewResizeOperation::OuterEnd { .. }
                | AudioViewResizeOperation::RepeatOuterEnd { .. }
        )
    {
        return Err(Invalid("this edit cannot yet modify a silent repeat gap"));
    }
    if clip.audio_edit().is_some_and(|edit| {
        edit.placement
            .is_some_and(|placement| placement.mode.leading_ticks() != 0)
    }) {
        return Err(Invalid(
            "audio scope markers are read-only on a leading one-shot",
        ));
    }
    if clip
        .audio_edit()
        .is_some_and(|edit| edit.processing_projection.is_some())
    {
        return Err(Invalid(
            "outer audio view edits after section reorder require an unsupported processing rebase; undo the reorder first",
        ));
    }
    AudioViewProjection::new(clip, tempo)?;
    let displacement = clip
        .audio_edit()
        .map_or(Ok(0), |edit| edit.destination_displacement(clip))?;
    let tempo = clip
        .audio_edit()
        .map_or(tempo, |edit| edit.effective_tempo(tempo));
    let (clock, view_start, mut view_end, reference_start_raw, old) = clip.audio_edit().map_or(
        (
            AudioDomainClock::Frames(clip.duration),
            0,
            clip.duration,
            None,
            None,
        ),
        |edit| {
            (
                edit.domain.clock,
                edit.view_start,
                edit.view_end,
                edit.reference_start_raw(),
                edit.placement,
            )
        },
    );
    let start = reference_start_raw.unwrap_or(i128::from(clip.start));
    if let AudioViewResizeOperation::PlayStart { position } = operation {
        if let Some(content) = clip.audio_edit().and_then(|edit| edit.content_view) {
            return directed_start::preview(clip, position, content);
        }
        if position < view_start || position >= view_end {
            return Err(Invalid("play start must be inside the retained cycle"));
        }
        let position = if matches!(clock, AudioDomainClock::Beats(_))
            && clip
                .audio_edit()
                .is_some_and(|edit| matches!(edit.timing, AudioClipTiming::Musical(_)))
        {
            readable_musical_start(tempo, start, view_start..view_end, position)?
        } else {
            position
        };
        let outer_length = old.map_or(
            match clock {
                AudioDomainClock::Frames(_) => AudioDomainClock::Frames(view_end - view_start),
                AudioDomainClock::Beats(_) => {
                    AudioDomainClock::Beats(BeatTime::from_raw(view_end - view_start))
                }
            },
            |p| p.outer_length,
        );
        let mut placement = AudioViewPlacement {
            mode: old.map_or(
                if clip.looping() {
                    AudioViewMode::Repeat
                } else {
                    AudioViewMode::Once
                },
                |p| p.mode,
            ),
            outer_length,
            cycle_phase: position - view_start,
        };
        let mut reference_start_raw = reference_start_raw;
        let mut start = start;
        let mut displacement = displacement;
        if let Some(edit) = clip.audio_edit()
            && matches!(edit.timing, AudioClipTiming::Frozen { .. })
        {
            let end = clip
                .start()
                .checked_add(clip.duration())
                .ok_or(Invalid("frozen play start end overflow"))?;
            let (reference, moved) =
                frozen_gate_carrier(edit, tempo, view_start, &mut placement, (clip.start(), end))?;
            reference_start_raw = Some(reference);
            displacement = moved;
            start = reference;
        }
        let projected = AudioViewProjection::from_parts(
            clip,
            tempo,
            clock,
            view_start..view_end,
            start,
            Some(placement),
            displacement,
        )?;
        let (frame_start, frame_end) = projected.outer_frame_bounds();
        return Ok(AudioViewResize {
            view_start,
            view_end,
            reference_start_raw,
            placement,
            repeat_period: None,
            frame_start,
            frame_end,
            play_start_position: Some(position),
            content_override: None,
            outer_start: None,
        });
    }
    if let AudioViewResizeOperation::CycleRange {
        start: first,
        end: last,
        looping,
    }
    | AudioViewResizeOperation::ScopeRange {
        start: first,
        end: last,
        looping,
    } = operation
    {
        if first >= last || last > clock.length() {
            return Err(Invalid(
                "clip scope must be a positive interval inside its retained root",
            ));
        }
        let length_clock = |n| match clock {
            AudioDomainClock::Frames(_) => AudioDomainClock::Frames(n),
            AudioDomainClock::Beats(_) => AudioDomainClock::Beats(BeatTime::from_raw(n)),
        };
        let unchanged_range = (first, last) == (view_start, view_end);
        let aligns_scope = matches!(operation, AudioViewResizeOperation::ScopeRange { .. });
        let was_looping = old.map_or(clip.looping(), |p| p.mode == AudioViewMode::Repeat);
        let moves_gate = aligns_scope && !unchanged_range && !(was_looping && looping);
        let old_phase = old.map_or(0, |p| p.cycle_phase);
        let phase = if !aligns_scope {
            if unchanged_range {
                old_phase % (last - first)
            } else {
                0
            }
        } else if unchanged_range {
            if looping {
                old_phase % (last - first)
            } else {
                old_phase
            }
        } else {
            view_start
                .checked_add(old_phase)
                .filter(|cursor| (first..last).contains(cursor))
                .map_or(0, |cursor| cursor - first)
        };
        // For an active repeat, only the cycle and read phase change.
        let shift = if moves_gate {
            i128::from(first) - i128::from(view_start)
        } else {
            0
        };
        let start = start
            .checked_add(shift)
            .ok_or(Invalid("clip scope placement overflow"))?;
        let mut reference_start_raw = reference_start_raw.map(|_| start);
        let mut placement = AudioViewPlacement {
            mode: if looping {
                AudioViewMode::Repeat
            } else {
                AudioViewMode::Once
            },
            outer_length: if moves_gate {
                length_clock(last - first)
            } else {
                old.map_or(length_clock(view_end - view_start), |p| p.outer_length)
            },
            cycle_phase: phase,
        };
        let projected = AudioViewProjection::from_parts(
            clip,
            tempo,
            clock,
            first..last,
            start,
            Some(placement),
            displacement,
        )?;
        let (frame_start, frame_end) = projected.outer_frame_bounds();
        if aligns_scope
            && !unchanged_range
            && let Some(edit) = clip.audio_edit()
            && matches!(edit.timing, AudioClipTiming::Frozen { .. })
        {
            let (reference, _) =
                frozen_gate_carrier(edit, tempo, first, &mut placement, (frame_start, frame_end))?;
            reference_start_raw = Some(reference);
        }

        return Ok(AudioViewResize {
            view_start: first,
            view_end: last,
            reference_start_raw,
            placement,
            repeat_period: None,
            frame_start,
            frame_end,
            play_start_position: None,
            content_override: None,
            outer_start: moves_gate.then_some(frame_start),
        });
    }
    let project_frame = match operation {
        AudioViewResizeOperation::OuterEnd { project_frame }
        | AudioViewResizeOperation::RepeatOuterEnd { project_frame }
        | AudioViewResizeOperation::CycleEnd { project_frame } => project_frame,
        AudioViewResizeOperation::CycleRange { .. }
        | AudioViewResizeOperation::ScopeRange { .. }
        | AudioViewResizeOperation::PlayStart { .. } => {
            return Err(Invalid("clip-local audio operation was not resolved"));
        }
    };
    let position = if reference_start_raw.is_some() {
        audio_projection_beat(tempo, i128::from(project_frame) - displacement)?
    } else {
        i128::from(project_frame)
    };
    let delta = position - start;
    let length_clock = |n| match clock {
        AudioDomainClock::Frames(_) => AudioDomainClock::Frames(n),
        AudioDomainClock::Beats(_) => AudioDomainClock::Beats(BeatTime::from_raw(n)),
    };
    let mut placement = old.unwrap_or(AudioViewPlacement {
        mode: AudioViewMode::Repeat,
        outer_length: length_clock(view_end - view_start),
        cycle_phase: 0,
    });
    let mut repeat_period = clip.audio_edit().and_then(|edit| edit.repeat_period);
    match operation {
        AudioViewResizeOperation::CycleRange { .. }
        | AudioViewResizeOperation::ScopeRange { .. }
        | AudioViewResizeOperation::PlayStart { .. } => {
            return Err(Invalid("clip-local audio operation was not resolved"));
        }
        AudioViewResizeOperation::OuterEnd { .. }
        | AudioViewResizeOperation::RepeatOuterEnd { .. } => {
            let length = u64::try_from(delta)
                .ok()
                .filter(|n| *n > 0)
                .ok_or(Invalid("loop outer end must follow clip start"))?;
            placement.outer_length = length_clock(length);
            if matches!(operation, AudioViewResizeOperation::RepeatOuterEnd { .. }) {
                // A corner drag is explicit activation. Ordinary outer edits
                // preserve a Once cursor, including an exhausted silent tail.
                placement.mode = AudioViewMode::Repeat;
                placement.cycle_phase %= repeat_period.unwrap_or(view_end - view_start);
            }
        }
        AudioViewResizeOperation::CycleEnd { .. } => {
            if old.is_none() {
                return Err(Invalid("first repeat boundary requires a captured cycle"));
            }
            if placement.mode == AudioViewMode::Repeat && delta <= 0 {
                return Err(Invalid("repeat boundary must follow clip start"));
            }
            let cycle = u64::try_from(delta + i128::from(placement.cycle_phase))
                .ok()
                .filter(|n| *n > 0)
                .ok_or(Invalid("audio cycle end must follow selected start"))?;
            let requested_end = view_start
                .checked_add(cycle)
                .ok_or(Invalid("audio cycle exceeds its retained root"))?;
            if requested_end > clock.length() {
                if !matches!(clock, AudioDomainClock::Frames(_))
                    || placement.mode != AudioViewMode::Repeat
                {
                    return Err(Invalid(
                        "silent repeat gaps require a forward frame-clock repeat",
                    ));
                }
                if delta >= i128::from(placement.outer_length.length()) {
                    return Err(Invalid("repeat boundary must remain inside the clip"));
                }
                view_end = clock.length();
                repeat_period = Some(cycle);
            } else {
                view_end = requested_end;
                repeat_period = None;
            }
            if placement.mode == AudioViewMode::Repeat {
                placement.cycle_phase %= cycle;
            }
        }
    }
    let projected = AudioViewProjection::from_parts_with_period(
        clip,
        tempo,
        projection::ProjectionParts {
            clock,
            view: view_start..view_end,
            start: reference_start_raw.unwrap_or(i128::from(clip.start)),
            placement: Some(placement),
            displacement,
            repeat_period,
        },
    )?;
    let (frame_start, frame_end) = projected.outer_frame_bounds();
    Ok(AudioViewResize {
        view_start,
        view_end,
        reference_start_raw,
        placement,
        repeat_period,
        frame_start,
        frame_end,
        play_start_position: None,
        content_override: None,
        outer_start: None,
    })
}

pub(in super::super) fn trim_placement(
    clip: &Clip,
    edge: TrimEdge,
    frame: u64,
    tempo: &TempoMap,
) -> Result<Clip, Invalid> {
    if clip
        .audio_edit()
        .is_some_and(|edit| edit.repeat_period.is_some())
    {
        return Err(Invalid("trimming a silent repeat gap is not yet supported"));
    }
    let edit = clip
        .audio_edit()
        .ok_or(Invalid("audio placement has no root"))?;
    let mut placement = edit.placement.ok_or(Invalid("audio placement missing"))?;
    AudioViewProjection::new(clip, tempo)?;
    let old_start = edit.reference_start_raw().unwrap_or(i128::from(clip.start));
    let position = if edit.reference_start_raw().is_some() {
        edit.reference_beat_at_destination(clip, frame, tempo)?
    } else {
        i128::from(frame)
    };
    let old_end = old_start
        .checked_add(i128::from(placement.outer_length.length()))
        .ok_or(Invalid("audio outer end overflow"))?;
    let first_read = old_start + i128::from(placement.mode.leading_ticks());
    let mut view_start = edit.view_start;
    let (new_start, new_length) = match edge {
        TrimEdge::Right => (
            old_start,
            position
                .checked_sub(old_start)
                .filter(|n| *n > i128::from(placement.mode.leading_ticks()))
                .ok_or(Invalid("audio trim must retain positive length"))?,
        ),
        TrimEdge::Left => {
            let length = old_end
                .checked_sub(position)
                .filter(|n| *n > 0)
                .ok_or(Invalid("audio trim must retain positive length"))?;
            let phase = i128::from(placement.cycle_phase) + position - first_read;
            let cycle = edit.view_end - edit.view_start;
            placement.cycle_phase = if placement.mode == AudioViewMode::Repeat {
                phase.rem_euclid(i128::from(cycle)) as u64
            } else if placement.mode.leading_ticks() > 0 && position < first_read {
                let lead = u64::try_from(first_read - position)
                    .map_err(|_| Invalid("audio trim lead exceeds range"))?;
                placement.mode = AudioViewMode::OnceWithLead(lead);
                placement.cycle_phase
            } else {
                placement.mode = AudioViewMode::Once;
                if phase < 0 && matches!(edit.domain.clock, AudioDomainClock::Beats(_)) {
                    view_start = u64::try_from(i128::from(view_start) + phase)
                        .map_err(|_| Invalid("once trim precedes its processing root"))?;
                    0
                } else {
                    u64::try_from(phase)
                        .map_err(|_| Invalid("once trim consumed offset exceeds range"))?
                }
            };
            (position, length)
        }
    };
    let new_length =
        u64::try_from(new_length).map_err(|_| Invalid("audio trim length exceeds range"))?;
    placement.outer_length = match edit.domain.clock {
        AudioDomainClock::Frames(_) => AudioDomainClock::Frames(new_length),
        AudioDomainClock::Beats(_) => AudioDomainClock::Beats(BeatTime::from_raw(new_length)),
    };
    let mut result = clip.clone();
    let next = result
        .audio_edit_mut()
        .ok_or(Invalid("audio placement has no root"))?;
    next.view_start = view_start;
    next.placement = Some(placement);
    if edit.reference_start_raw().is_some() {
        next.set_reference_start_raw(Some(new_start))?;
        if matches!(edit.timing, AudioClipTiming::Frozen { .. }) && matches!(edge, TrimEdge::Left) {
            result.start = frame;
        }
    } else {
        result.start =
            u64::try_from(new_start).map_err(|_| Invalid("audio trim precedes project"))?;
    }
    super::commands::project_clip(&mut result, tempo)?;
    Ok(result)
}

/// Materialize a checked metadata preview for the existing trim display owner.
/// The scalar query remains allocation-free; this wrapper may detach only the
/// small edit metadata. It shares the retained root and never prepares audio.
/// Canonical edits still submit an operation and recompute against current state.
pub fn preview_audio_view_resize(
    clip: &Clip,
    tempo: &TempoMap,
    asset_playback_frames: u64,
    operation: AudioViewResizeOperation,
) -> Result<Clip, Invalid> {
    let next = preview_view_resize(clip, tempo, operation)?;
    let unchanged_start = matches!(operation, AudioViewResizeOperation::PlayStart { .. })
        && if let Some(content) = next.content_override {
            clip.audio_edit().and_then(|edit| edit.content_view) == Some(content)
        } else {
            clip.audio_edit()
                .and_then(|edit| edit.placement)
                .map_or(0, |p| p.cycle_phase)
                == next.placement.cycle_phase
        };
    let preview = materialize_view_resize(clip, tempo, asset_playback_frames, next)?;
    if unchanged_start {
        return Ok(clip.clone());
    }
    match operation {
        AudioViewResizeOperation::OuterEnd { .. }
        | AudioViewResizeOperation::RepeatOuterEnd { .. } => {
            preview.with_resized_instance_fade(clip, tempo)
        }
        _ => Ok(preview),
    }
}

fn materialize_view_resize(
    original: &Clip,
    tempo: &TempoMap,
    asset_playback_frames: u64,
    next: AudioViewResize,
) -> Result<Clip, Invalid> {
    let mut clip = original.clone();
    let mut edit = clip
        .edit
        .clone()
        .unwrap_or_else(|| Arc::new(AudioClipEdit::capture(&clip)));
    if let Some(start) = next.outer_start {
        // Frame clocks and frozen displacement read the clip's own start.
        clip.start = start;
    }
    let value = Arc::make_mut(&mut edit);
    value.view_start = next.view_start;
    value.view_end = next.view_end;
    value.set_reference_start_raw(next.reference_start_raw)?;
    value.placement = Some(next.placement);
    value.repeat_period = next.repeat_period;
    if let Some(content) = next.content_override {
        value.content_view = Some(content);
    } else {
        value.rebase_content()?;
    }
    clip.edit = Some(edit);
    super::commands::project_clip(&mut clip, tempo)?;
    clip.audio_edit()
        .ok_or(Invalid("audio domain missing"))?
        .validate(&clip, tempo, asset_playback_frames)?;
    Ok(clip)
}

pub(crate) fn resize_view(
    project: &mut crate::Project,
    id: crate::ClipId,
    operation: AudioViewResizeOperation,
) -> Result<crate::Created, Invalid> {
    let original = project.clip(id).ok_or(Invalid("audio clip is missing"))?;
    // Only the operation is admitted. Recompute all scalars from current state.
    let asset = project
        .asset(original.asset())
        .ok_or(Invalid("audio media missing"))?;
    let clip = preview_audio_view_resize(
        original,
        project.tempo_map(),
        asset.playback_frames(),
        operation,
    )?;
    crate::clip_group::replace_audio(project, clip)
}
