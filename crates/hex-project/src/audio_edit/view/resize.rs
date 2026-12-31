use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioViewResizeOperation {
    /// Advance the source by signed domain units under a fixed Arrangement gate.
    Slide {
        ticks: i64,
    },
    /// Slip the first read cursor in the retained root clock while keeping the
    /// Arrangement clip start fixed.
    /// - When unlooped: moves `view_start` to `position` inside `[0, view_end)`,
    ///   keeps `view_end` (`clip_end`) and any retained `loop_range` fixed, and
    ///   updates `outer_length` to `view_end - position`.
    /// - When looped: keeps the arrangement gate and both cycle markers fixed,
    ///   allowing `position` anywhere in `[0, view_end)` (including a lead-in
    ///   before `view_start` via `repeat_lead_in`).
    ///
    /// Aligned frame-clock directed repeats retain their finite read window.
    /// A live musical request that rounds to an empty first read resolves to
    /// the last complete destination-frame quantum.
    PlayStart {
        position: u64,
    },
    /// Move an unlooped forward clip's end marker without moving Arrangement
    /// `start`, `play_start`, or the retained loop brace. Sets `view_end` to
    /// `position` inside `(play_start, clock.length()]` and updates
    /// `outer_length` to `position - play_start`.
    ClipEnd {
        position: u64,
    },
    /// Select a processing-root cycle while keeping the arrangement gate.
    CycleRange {
        start: u64,
        end: u64,
        looping: bool,
    },
    /// Set the clip editor's loop brace (`[start, end)`) and looping flag.
    /// Arrangement `start` and `outer_length` always stay fixed, and an
    /// existing `play_start` stays fixed whenever `< end` (creating a lead-in
    /// when `looping` is on and `play_start < start`). When unlooped, edits
    /// update only the dimmed retained `loop_range`.
    /// Frozen processing keeps its original source clock and exact gate frames.
    /// Positions use this clip's AudioDomainClock (frames or raw BeatTime).
    /// Source processing, hidden events and original media remain retained.
    ScopeRange {
        start: u64,
        end: u64,
        looping: bool,
    },
    /// Activate a forward scope and start at its beginning, even if its
    /// boundaries did not move. Retain the outer gate as for `ScopeRange`.
    FollowScope {
        start: u64,
        end: u64,
    },
    /// Resize the outer span while preserving an existing Once/Repeat mode.
    OuterEnd {
        project_frame: u64,
    },
    /// Explicit corner gesture: enable Repeat and resize in one transaction.
    RepeatOuterStart {
        project_frame: u64,
    },
    /// Capture or retain the repeat cycle and move the right edge.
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
    // Owner-only retained dimmed loop brace when unlooped.
    pub(super) loop_range: Option<(u64, u64)>,
    // Owner-only positive ticks before `view_start` when a Repeat begins early.
    pub(super) repeat_lead_in: Option<u64>,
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
    play_start: u64,
    placement: &mut AudioViewPlacement,
    gate: (u64, u64),
) -> Result<(i128, i128), Invalid> {
    let reference = edit
        .processing_origin()?
        .checked_add(i128::from(play_start))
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
                | AudioViewResizeOperation::RepeatOuterStart { .. }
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
    AudioViewProjection::new(clip, tempo)?;
    // A section move translates the old processing clock to the current
    // onset. Resolve the pointer in that same clock, including when a first
    // repeat is being created from a retained crop.
    let retained = clip
        .audio_edit()
        .filter(|edit| edit.processing_projection.is_some());
    let (tempo, displacement, reference_start_raw) = if let Some(edit) = retained {
        let clock = edit.processing_tempo(tempo);
        let reference = edit.reference_for_processing_origin(edit.processing_origin()?)?;
        let shift = i128::from(clip.start)
            .checked_sub(audio_projection_frame(clock, reference)?)
            .ok_or(Invalid("retained audio displacement overflow"))?;
        (clock, shift, Some(reference))
    } else if let Some(edit) = clip.audio_edit() {
        (
            edit.effective_tempo(tempo),
            edit.destination_displacement(clip)?,
            edit.reference_start_raw(),
        )
    } else {
        (tempo, 0, None)
    };
    let (clock, view_start, mut view_end, old) = clip.audio_edit().map_or(
        (
            AudioDomainClock::Frames(clip.duration),
            0,
            clip.duration,
            None,
        ),
        |edit| {
            (
                edit.domain.clock,
                edit.view_start,
                edit.view_end,
                edit.placement,
            )
        },
    );
    let start = reference_start_raw.unwrap_or(i128::from(clip.start));
    let length_clock = |n| match clock {
        AudioDomainClock::Frames(_) => AudioDomainClock::Frames(n),
        AudioDomainClock::Beats(_) => AudioDomainClock::Beats(BeatTime::from_raw(n)),
    };
    let old_lead_in = clip
        .audio_edit()
        .and_then(|edit| edit.repeat_lead_in)
        .unwrap_or(0);
    let old_loop = clip
        .audio_edit()
        .map_or((view_start, view_end), AudioClipEdit::loop_bounds);
    let was_looping = old.map_or(clip.looping(), |p| p.mode == AudioViewMode::Repeat);
    if let AudioViewResizeOperation::PlayStart { position } = operation {
        if let Some(content) = clip.audio_edit().and_then(|edit| edit.content_view) {
            return directed_start::preview(clip, position, content);
        }
        if position >= view_end {
            return Err(Invalid("play start must precede clip end"));
        }
        let position = if retained.is_none()
            && matches!(clock, AudioDomainClock::Beats(_))
            && clip
                .audio_edit()
                .is_some_and(|edit| matches!(edit.timing, AudioClipTiming::Musical(_)))
        {
            readable_musical_start(tempo, start, 0..view_end, position)?
        } else {
            position
        };
        let (new_view_start, outer_length, cycle_phase, repeat_lead_in, loop_range) = if was_looping
        {
            let outer_length = old.map_or(length_clock(view_end - view_start), |p| p.outer_length);
            let (cycle_phase, repeat_lead_in) = if position < view_start {
                (0, Some(view_start - position))
            } else {
                (position - view_start, None)
            };
            (view_start, outer_length, cycle_phase, repeat_lead_in, None)
        } else {
            let loop_range = (old_loop != (position, view_end)).then_some(old_loop);
            (
                position,
                length_clock(view_end - position),
                0,
                None,
                loop_range,
            )
        };
        let mut placement = AudioViewPlacement {
            mode: if was_looping {
                AudioViewMode::Repeat
            } else {
                AudioViewMode::Once
            },
            outer_length,
            cycle_phase,
        };
        let mut reference_start_raw = reference_start_raw;
        let mut start = start;
        let mut displacement = displacement;
        if let Some(edit) = clip.audio_edit()
            && (retained.is_some() || matches!(edit.timing, AudioClipTiming::Frozen { .. }))
        {
            if was_looping {
                let end = clip
                    .start()
                    .checked_add(clip.duration())
                    .ok_or(Invalid("frozen play start end overflow"))?;
                let (reference, moved) = frozen_gate_carrier(
                    edit,
                    tempo,
                    position,
                    &mut placement,
                    (clip.start(), end),
                )?;
                reference_start_raw = Some(reference);
                displacement = moved;
                start = reference;
            } else {
                let reference = edit
                    .processing_origin()?
                    .checked_add(i128::from(position))
                    .ok_or(Invalid("frozen play start reference overflow"))?;
                let first = audio_projection_frame(tempo, reference)?;
                displacement = i128::from(clip.start())
                    .checked_sub(first)
                    .ok_or(Invalid("frozen play start displacement overflow"))?;
                reference_start_raw = Some(reference);
                start = reference;
            }
        }
        let projected = AudioViewProjection::from_parts_with_period(
            clip,
            tempo,
            projection::ProjectionParts {
                clock,
                view: new_view_start..view_end,
                start,
                placement: Some(placement),
                displacement,
                repeat_period: None,
                lead_in: repeat_lead_in.unwrap_or(0),
            },
        )?;
        let (frame_start, frame_end) = projected.outer_frame_bounds();
        return Ok(AudioViewResize {
            view_start: new_view_start,
            view_end,
            reference_start_raw,
            placement,
            repeat_period: None,
            frame_start,
            frame_end,
            play_start_position: Some(position),
            content_override: None,
            outer_start: None,
            loop_range,
            repeat_lead_in,
        });
    }
    if let AudioViewResizeOperation::ClipEnd { position } = operation {
        if was_looping
            || clip
                .audio_edit()
                .is_some_and(|edit| edit.content_view.is_some())
        {
            return Err(Invalid(
                "clip end is only editable on forward unlooped audio clips",
            ));
        }
        let play_start = if old_lead_in > 0 {
            view_start
                .checked_sub(old_lead_in)
                .ok_or(Invalid("audio play start precedes root"))?
        } else {
            view_start
                .checked_add(old.map_or(0, |p| p.cycle_phase))
                .ok_or(Invalid("audio play start overflow"))?
        };
        if position <= play_start || position > clock.length() {
            return Err(Invalid(
                "clip end must follow play start inside its retained root",
            ));
        }
        let loop_range = (old_loop != (play_start, position)).then_some(old_loop);
        let placement = AudioViewPlacement {
            mode: AudioViewMode::Once,
            outer_length: length_clock(position - play_start),
            cycle_phase: 0,
        };
        let projected = AudioViewProjection::from_parts(
            clip,
            tempo,
            clock,
            play_start..position,
            start,
            Some(placement),
            displacement,
        )?;
        let (frame_start, frame_end) = projected.outer_frame_bounds();
        return Ok(AudioViewResize {
            view_start: play_start,
            view_end: position,
            reference_start_raw,
            placement,
            repeat_period: None,
            frame_start,
            frame_end,
            play_start_position: None,
            content_override: None,
            outer_start: None,
            loop_range,
            repeat_lead_in: None,
        });
    }
    if let AudioViewResizeOperation::CycleRange {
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
        let unchanged_range = (first, last) == (view_start, view_end);
        let old_phase = old.map_or(0, |p| p.cycle_phase);
        let phase = if unchanged_range {
            old_phase % (last - first)
        } else {
            0
        };
        let placement = AudioViewPlacement {
            mode: if looping {
                AudioViewMode::Repeat
            } else {
                AudioViewMode::Once
            },
            outer_length: old.map_or(length_clock(view_end - view_start), |p| p.outer_length),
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
            outer_start: None,
            loop_range: None,
            repeat_lead_in: None,
        });
    }
    let scope = match operation {
        AudioViewResizeOperation::ScopeRange {
            start,
            end,
            looping,
        } => Some((start, end, looping)),
        AudioViewResizeOperation::FollowScope { start, end } => {
            if clip
                .audio_edit()
                .is_some_and(|edit| edit.content_view.is_some())
            {
                return Err(Invalid("follow scope requires a forward audio clip"));
            }
            Some((start, end, true))
        }
        _ => None,
    };
    if let Some((first, last, looping)) = scope {
        if first >= last || last > clock.length() {
            return Err(Invalid(
                "clip scope must be a positive interval inside its retained root",
            ));
        }
        let old_phase = old.map_or(0, |p| p.cycle_phase);
        let play_start = if matches!(operation, AudioViewResizeOperation::FollowScope { .. }) {
            first
        } else if old_lead_in > 0 {
            view_start
                .checked_sub(old_lead_in)
                .ok_or(Invalid("audio play start precedes root"))?
        } else {
            view_start
                .checked_add(old_phase)
                .ok_or(Invalid("audio play start overflow"))?
        };
        if !looping {
            let (new_view_start, new_view_end, new_phase) = if was_looping {
                if old_lead_in > 0 {
                    (play_start, view_end, 0)
                } else {
                    (view_start, view_end, old_phase)
                }
            } else {
                (view_start, view_end, old_phase)
            };
            let loop_range =
                ((first, last) != (new_view_start, new_view_end)).then_some((first, last));
            let placement = AudioViewPlacement {
                mode: AudioViewMode::Once,
                outer_length: old.map_or(length_clock(new_view_end - new_view_start), |p| {
                    p.outer_length
                }),
                cycle_phase: new_phase,
            };
            let projected = AudioViewProjection::from_parts(
                clip,
                tempo,
                clock,
                new_view_start..new_view_end,
                start,
                Some(placement),
                displacement,
            )?;
            let (frame_start, frame_end) = projected.outer_frame_bounds();
            return Ok(AudioViewResize {
                view_start: new_view_start,
                view_end: new_view_end,
                reference_start_raw,
                placement,
                repeat_period: None,
                frame_start,
                frame_end,
                play_start_position: None,
                content_override: None,
                outer_start: None,
                loop_range,
                repeat_lead_in: None,
            });
        }
        // An independent Play Start before the scope creates a lead-in.
        // Follow always starts at phase zero.
        let (resolved_play_start, cycle_phase, repeat_lead_in) = if play_start < first {
            (play_start, 0, Some(first - play_start))
        } else if play_start < last {
            (play_start, play_start - first, None)
        } else {
            (first, 0, None)
        };
        let mut reference_start_raw = reference_start_raw;
        let mut start = start;
        let mut displacement = displacement;
        let mut placement = AudioViewPlacement {
            mode: AudioViewMode::Repeat,
            outer_length: old.map_or(length_clock(view_end - view_start), |p| p.outer_length),
            cycle_phase,
        };
        if let Some(edit) = clip.audio_edit()
            && (retained.is_some() || matches!(edit.timing, AudioClipTiming::Frozen { .. }))
        {
            let end = clip
                .start()
                .checked_add(clip.duration())
                .ok_or(Invalid("frozen loop scope end overflow"))?;
            let (reference, moved) = frozen_gate_carrier(
                edit,
                tempo,
                resolved_play_start,
                &mut placement,
                (clip.start(), end),
            )?;
            reference_start_raw = Some(reference);
            displacement = moved;
            start = reference;
        }
        let projected = AudioViewProjection::from_parts_with_period(
            clip,
            tempo,
            projection::ProjectionParts {
                clock,
                view: first..last,
                start,
                placement: Some(placement),
                displacement,
                repeat_period: None,
                lead_in: repeat_lead_in.unwrap_or(0),
            },
        )?;
        let (frame_start, frame_end) = projected.outer_frame_bounds();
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
            outer_start: None,
            loop_range: None,
            repeat_lead_in,
        });
    }
    let project_frame = match operation {
        AudioViewResizeOperation::OuterEnd { project_frame }
        | AudioViewResizeOperation::RepeatOuterStart { project_frame }
        | AudioViewResizeOperation::RepeatOuterEnd { project_frame }
        | AudioViewResizeOperation::CycleEnd { project_frame } => project_frame,
        AudioViewResizeOperation::CycleRange { .. }
        | AudioViewResizeOperation::ScopeRange { .. }
        | AudioViewResizeOperation::FollowScope { .. }
        | AudioViewResizeOperation::Slide { .. }
        | AudioViewResizeOperation::PlayStart { .. }
        | AudioViewResizeOperation::ClipEnd { .. } => {
            return Err(Invalid("clip-local audio operation was not resolved"));
        }
    };
    let position = if reference_start_raw.is_some() {
        audio_projection_beat(tempo, i128::from(project_frame) - displacement)?
    } else {
        i128::from(project_frame)
    };
    let delta = position - start;
    let mut outer_start = None;
    let mut reference_start_raw = reference_start_raw;
    let mut placement = old.unwrap_or(AudioViewPlacement {
        mode: AudioViewMode::Repeat,
        outer_length: length_clock(view_end - view_start),
        cycle_phase: 0,
    });
    let mut repeat_period = clip.audio_edit().and_then(|edit| edit.repeat_period);
    let mut repeat_lead_in = clip.audio_edit().and_then(|edit| edit.repeat_lead_in);
    let mut loop_range = clip.audio_edit().and_then(|edit| edit.loop_range);
    match operation {
        AudioViewResizeOperation::CycleRange { .. }
        | AudioViewResizeOperation::ScopeRange { .. }
        | AudioViewResizeOperation::FollowScope { .. }
        | AudioViewResizeOperation::Slide { .. }
        | AudioViewResizeOperation::PlayStart { .. }
        | AudioViewResizeOperation::ClipEnd { .. } => {
            return Err(Invalid("clip-local audio operation was not resolved"));
        }
        AudioViewResizeOperation::RepeatOuterStart { project_frame } => {
            let length = u64::try_from(i128::from(placement.outer_length.length()) - delta)
                .ok()
                .filter(|n| *n > 0)
                .ok_or(Invalid("loop outer start must precede clip end"))?;
            placement.outer_length = length_clock(length);
            placement.mode = AudioViewMode::Repeat;
            loop_range = None;
            outer_start = Some(project_frame);
            reference_start_raw = reference_start_raw.map(|_| position);

            // Preserve the read at every retained timeline position. A reversed
            // finite window already reads from the fixed right edge.
            let reversed = clip
                .audio_edit()
                .and_then(|edit| edit.content_view)
                .is_some_and(|view| view.window.reversed);
            let phase = repeat_lead_in
                .map_or(i128::from(placement.cycle_phase), |lead| -i128::from(lead))
                + if reversed { 0 } else { delta };
            if repeat_lead_in.is_some() && phase < 0 {
                repeat_lead_in = Some(
                    u64::try_from(-phase).map_err(|_| Invalid("audio loop lead-in overflow"))?,
                );
            } else {
                repeat_lead_in = None;
                let cycle = repeat_period.unwrap_or(view_end - view_start);
                placement.cycle_phase = phase.rem_euclid(i128::from(cycle)) as u64;
            }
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
                loop_range = None;
                if repeat_lead_in.is_none() {
                    placement.cycle_phase %= repeat_period.unwrap_or(view_end - view_start);
                }
            }
        }
        AudioViewResizeOperation::CycleEnd { .. } => {
            if old.is_none() {
                return Err(Invalid("first repeat boundary requires a captured cycle"));
            }
            if placement.mode == AudioViewMode::Repeat && delta <= 0 {
                return Err(Invalid("repeat boundary must follow clip start"));
            }
            let signed_phase = if let Some(lead) = repeat_lead_in {
                -i128::from(lead)
            } else {
                i128::from(placement.cycle_phase)
            };
            let cycle = u64::try_from(delta + signed_phase)
                .ok()
                .filter(|n| *n > 0)
                .ok_or(Invalid("audio cycle end must follow selected start"))?;
            let requested_end = view_start
                .checked_add(cycle)
                .ok_or(Invalid("audio cycle exceeds its retained root"))?;
            if requested_end > clock.length() {
                if !matches!(clock, AudioDomainClock::Frames(_))
                    || placement.mode != AudioViewMode::Repeat
                    || repeat_lead_in.is_some()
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
            if placement.mode == AudioViewMode::Repeat && repeat_lead_in.is_none() {
                placement.cycle_phase %= cycle;
            }
            if placement.mode == AudioViewMode::Repeat || loop_range == Some((view_start, view_end))
            {
                loop_range = None;
            }
            if repeat_lead_in.is_some_and(|lead| lead > view_start) {
                repeat_lead_in = None;
            }
        }
    }
    let projected = AudioViewProjection::from_parts_with_period(
        clip,
        tempo,
        projection::ProjectionParts {
            clock,
            view: view_start..view_end,
            start: reference_start_raw.unwrap_or(i128::from(outer_start.unwrap_or(clip.start))),
            placement: Some(placement),
            displacement,
            repeat_period,
            lead_in: repeat_lead_in.unwrap_or(0),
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
        outer_start,
        loop_range,
        repeat_lead_in,
    })
}

pub(in super::super) fn trim_placement(
    clip: &Clip,
    edge: TrimEdge,
    frame: u64,
    tempo: &TempoMap,
) -> Result<Clip, Invalid> {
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
    let mut repeat_lead_in = edit.repeat_lead_in;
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
            let signed_start = if let Some(lead) = repeat_lead_in {
                -i128::from(lead)
            } else {
                i128::from(placement.cycle_phase)
            };
            let phase = signed_start + position - first_read;
            let cycle = edit
                .repeat_period
                .unwrap_or(edit.view_end - edit.view_start);
            placement.cycle_phase = if placement.mode == AudioViewMode::Repeat {
                if phase < 0
                    && edit.repeat_period.is_none()
                    && let Ok(lead) = u64::try_from(-phase)
                    && lead <= view_start
                {
                    repeat_lead_in = Some(lead);
                    0
                } else {
                    repeat_lead_in = None;
                    phase.rem_euclid(i128::from(cycle)) as u64
                }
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
    // A fragment ending before the next attack is a single read with
    // a possible silent tail. Once also represents a fully exhausted read.
    if let Some(period) = edit.repeat_period
        && new_length <= period - placement.cycle_phase
    {
        placement.mode = AudioViewMode::Once;
        next.repeat_period = None;
    }
    next.view_start = view_start;
    next.repeat_lead_in = repeat_lead_in;
    if next.loop_range == Some((next.view_start, next.view_end)) {
        next.loop_range = None;
    }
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
    if let AudioViewResizeOperation::Slide { ticks } = operation {
        let mut preview = slide(clip, tempo, asset_playback_frames, ticks)?;
        if (preview.start(), preview.duration()) != (clip.start(), clip.duration()) {
            return Err(Invalid("slide would change the audio clip bounds"));
        }
        // A clip-sized fade can still belong to the source clock, e.g. after
        // enabling musical timing. Keep it at the gate across slides and wraps.
        let fade = clip.retained_fade();
        if !fade.is_neutral() && clip.projected_outer_fade(tempo)?.is_none() {
            if fade.span() == clip.duration() && fade.offset() == 0 {
                preview = preview.with_authored_outer_fade(tempo, fade)?;
            } else if clip.audio_edit().is_none()
                && let Some(edit) = preview.audio_edit_mut()
            {
                // A plain split can retain a partial frame envelope. Preserve its age.
                let domain = Arc::make_mut(&mut edit.domain);
                domain.fade = fade;
                domain.fade_clock = crate::AudioClipFadeClock::Outer;
                domain.fade_start = 0;
            }
        }
        if let Some(edit) = preview.audio_edit() {
            edit.validate(&preview, tempo, asset_playback_frames)?;
        }
        return Ok(preview);
    }
    let recovered = match operation {
        AudioViewResizeOperation::OuterEnd { project_frame } => {
            super::commands::recover_pitch_tail(clip, project_frame, tempo)?
        }
        _ => None,
    };
    let clip = recovered.as_ref().unwrap_or(clip);
    let next = preview_view_resize(clip, tempo, operation)?;
    let unchanged_start = matches!(operation, AudioViewResizeOperation::PlayStart { .. })
        && if let Some(content) = next.content_override {
            clip.audio_edit().and_then(|edit| edit.content_view) == Some(content)
        } else {
            let old_play_start = AudioViewProjection::new(clip, tempo)
                .ok()
                .and_then(|p| p.play_start_position().ok().flatten());
            old_play_start == next.play_start_position
                && clip.audio_edit().and_then(|e| e.repeat_lead_in) == next.repeat_lead_in
                && clip.audio_edit().map_or(0, |e| e.view_start) == next.view_start
                && clip.audio_edit().map_or(clip.duration(), |e| e.view_end) == next.view_end
                && clip
                    .audio_edit()
                    .and_then(|e| e.placement)
                    .map_or(0, |p| p.cycle_phase)
                    == next.placement.cycle_phase
        };
    let preview = materialize_view_resize(clip, tempo, asset_playback_frames, next)?;
    if unchanged_start {
        return Ok(clip.clone());
    }
    match operation {
        AudioViewResizeOperation::OuterEnd { .. }
        | AudioViewResizeOperation::RepeatOuterStart { .. }
        | AudioViewResizeOperation::RepeatOuterEnd { .. } => {
            preview.with_resized_instance_fade(clip, tempo)
        }
        _ => Ok(preview),
    }
}

// A slide can create a silent prefix, so it needs the materialized preview
// boundary rather than the allocation-free scalar marker query.
fn slide(clip: &Clip, tempo: &TempoMap, frames: u64, ticks: i64) -> Result<Clip, Invalid> {
    let edit = clip.audio_event_root();
    let placement = edit.placement;
    let phase = placement.map_or(0, |p| p.cycle_phase);
    let lead = placement.map_or(0, |p| p.mode.leading_ticks());
    let cursor = i128::from(edit.view_start) + i128::from(phase)
        - i128::from(lead)
        - i128::from(edit.repeat_lead_in.unwrap_or(0))
        + i128::from(ticks);
    if clip.repeats() {
        let start = i128::from(edit.view_start);
        let period = i128::from(edit.view_end) - start;
        if period <= 0 {
            return Err(Invalid("invalid audio loop length"));
        }
        let position = (start + (cursor - start).rem_euclid(period)) as u64;
        return preview_audio_view_resize(
            clip,
            tempo,
            frames,
            AudioViewResizeOperation::PlayStart { position },
        );
    }
    if edit.content_view.is_some() || edit.processing_projection.is_some() {
        return Err(Invalid("cannot slide this retained audio view"));
    }
    let mut result = clip.clone();
    let length = placement.map_or_else(
        || match edit.domain.clock {
            AudioDomainClock::Frames(_) => AudioDomainClock::Frames(clip.duration()),
            AudioDomainClock::Beats(_) => {
                AudioDomainClock::Beats(BeatTime::from_raw(edit.view_end - edit.view_start))
            }
        },
        |p| p.outer_length,
    );
    let mut next = edit;
    if cursor < 0 {
        crate::audio_event_timeline::prepend_slide_silence(clip, &mut next, (-cursor) as u64)?;
    }
    let position =
        u64::try_from(cursor.max(0)).map_err(|_| Invalid("audio slide exceeds range"))?;
    let markers = next.loop_bounds();
    next.view_start = next.view_start.min(position);
    next.loop_range = (markers != (next.view_start, next.view_end)).then_some(markers);
    next.placement = Some(AudioViewPlacement {
        mode: AudioViewMode::Once,
        outer_length: length,
        cycle_phase: position - next.view_start,
    });
    result.edit = Some(Arc::new(next));
    super::commands::project_clip(&mut result, tempo)?;
    Ok(result)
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
    value.loop_range = next.loop_range;
    value.repeat_lead_in = next.repeat_lead_in;
    value.placement = Some(next.placement);
    value.repeat_period = next.repeat_period;
    if let Some(content) = next.content_override {
        value.content_view = Some(content);
    } else {
        value.rebase_content()?;
    }
    if value.processing_projection.is_some() {
        // The scalar reference belongs to the old clock. Only the live
        // gate moves in the project tempo map. Recover the old root origin
        // after changing the phase, including a wrap past the first cycle.
        let reference = next
            .reference_start_raw
            .ok_or(Invalid("retained audio needs a reference"))?;
        let origin = reference
            .checked_sub(value.reference_for_processing_origin(0)?)
            .ok_or(Invalid("retained audio origin overflow"))?;
        if let Some(projection) = &mut value.processing_projection
            && projection.origin_beat_raw != origin
        {
            Arc::make_mut(projection).origin_beat_raw = origin;
        }
        if next.frame_start != original.start {
            value.timing = AudioClipTiming::Musical(tempo.frame_to_beat(next.frame_start)?);
        }
        value.retain_frame_bounds(next.frame_start, next.frame_end, tempo)?;
    } else {
        value.set_reference_start_raw(next.reference_start_raw)?;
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
    let original = project
        .editable_audio_clip(id)
        .ok_or(Invalid("audio clip is missing"))?;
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
