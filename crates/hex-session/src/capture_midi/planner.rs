//! Canonical Capture MIDI command planning for free-time, timeline, and Session targets.

use super::{
    CaptureMidiPlan, CaptureTarget, CapturedNoteBatch, CapturedPhrase, CapturedPhraseNote,
    MIN_NOTE_DURATION_NS,
    overdub::{
        build_overdub_or_place_command, place_clip_command, place_clip_with_source_window_command,
        reserve_notes,
    },
    tempo::{
        bar_length_beats, capture_length, estimate_from_onsets, project_is_empty,
        seconds_to_beat_raw,
    },
};
use hex_project::{
    BeatTime, Command, MidiExpressiveNoteInsert, MidiNoteInsert, NoteExpression,
    NoteExpressionPoint, Project, Tempo, TempoMap,
};

fn validate_phrase(
    phrase: &CapturedPhrase,
    timeline: bool,
    sample_rate: u32,
) -> Result<(), &'static str> {
    if timeline && phrase.sample_rate != sample_rate {
        return Err("captured midi timeline sample rate changed");
    }
    // Each retained note and expression sample required its own input event.
    const LIMIT: &str = "captured midi exceeds the history limit";
    let mut remaining = super::MAX_CAPTURE_EVENTS
        .checked_sub(phrase.notes.len())
        .ok_or(LIMIT)?;
    for note in &phrase.notes {
        if note.start_ns > phrase.latest_event_ns
            || note.end_ns <= note.start_ns
            || (timeline && note.end_frame <= note.start_frame)
            || note.pitch > 127
            || note.channel > 15
            || !(1..=127).contains(&note.velocity)
        {
            return Err("invalid captured midi note");
        }
        note.expression.validate().map_err(|e| e.0)?;
        // The per-note point limit applies after equal offsets are merged.
        remaining = remaining
            .checked_sub(note.expression_samples.len())
            .ok_or(LIMIT)?;
        let mut previous = note.start_ns;
        for &(ts, expr) in &note.expression_samples {
            if ts < previous || ts > note.end_ns || ts > phrase.latest_event_ns {
                return Err("invalid captured expression time");
            }
            expr.validate().map_err(|e| e.0)?;
            previous = ts;
        }
    }
    Ok(())
}

/// Build the canonical Capture MIDI command plan for `phrase` against `project`.
pub fn build_capture_midi(
    project: &Project,
    phrase: &CapturedPhrase,
    target: CaptureTarget,
) -> Result<CaptureMidiPlan, &'static str> {
    if phrase.notes.is_empty() {
        return Err("no recent midi notes to capture");
    }
    let track = project
        .track(phrase.track)
        .filter(|t| !t.is_group())
        .ok_or("capture midi track no longer exists")?;
    if track.instrument().is_none() {
        return Err("capture midi requires an instrument on the target track");
    }

    let timeline = phrase.was_playing && matches!(target, CaptureTarget::Arrangement { .. });
    validate_phrase(phrase, timeline, project.sample_rate())?;
    if !timeline {
        // A clip-free document may already have an authored timeline.
        let empty_project = !phrase.was_playing
            && project.tempo_map().points().len() == 1
            && project.tempo_map().tempo_at(BeatTime::ZERO) == Tempo::DEFAULT
            && project.meter_map().points().len() == 1
            && project.meter_map().meter_at(BeatTime::ZERO) == hex_project::Meter::COMMON_TIME
            && project.loop_region().is_none()
            && project.arrangement_locators().is_empty()
            && project.arrangement_sections().is_empty()
            && project_is_empty(project)
            && !project.tracks().iter().any(|t| t.is_frozen())
            && !project.has_gain_automation()
            && !project.has_mixer_automation()
            && !project.has_device_automation();
        let clip_start = match target {
            CaptureTarget::Arrangement { cursor_frame, .. } if !empty_project => {
                let cursor = project
                    .tempo_map()
                    .frame_to_beat(cursor_frame)
                    .map_err(|e| e.0)?;
                project
                    .meter_map()
                    .position(cursor)
                    .map_err(|e| e.0)?
                    .bar_start()
            }
            _ => BeatTime::ZERO,
        };
        let current_bpm = f64::from(project.tempo_map().tempo_at(clip_start).micro_bpm()) / 1e6;
        let t0_ns = phrase
            .notes
            .iter()
            .map(|n| n.start_ns)
            .min()
            .ok_or("no recent midi notes to capture")?;
        let detected_tempo_bpm = if empty_project {
            estimate_from_onsets(
                phrase
                    .notes
                    .iter()
                    .map(|n| (n.start_ns - t0_ns) as f64 / 1e9),
            )
        } else {
            None
        };
        let effective_bpm = detected_tempo_bpm.unwrap_or(current_bpm);
        let tempo_cmd = detected_tempo_bpm.and_then(|bpm| {
            let micro = (bpm * 1_000_000.0).round() as u32;
            Tempo::new(micro)
                .ok()
                .map(|tempo| Command::from(hex_project::TrackCommand::SetProjectTempo { tempo }))
        });

        let arrangement = matches!(target, CaptureTarget::Arrangement { .. });
        let map = project.tempo_map();
        let anchor = if arrangement && map.points().len() > 1 {
            Some(map.beat_to_frame(clip_start).map_err(|e| e.0)?)
        } else {
            None
        };
        let tick_at = |ns: u64| {
            let elapsed = ns.saturating_sub(t0_ns);
            if elapsed == 0 {
                return Ok(0);
            }
            let Some(anchor) = anchor else {
                return Ok(seconds_to_beat_raw(elapsed as f64 / 1e9, effective_bpm));
            };
            let frames = crate::capture_history::elapsed_frames(elapsed, map.sample_rate());
            let frame = u64::try_from(u128::from(anchor) + frames)
                .map_err(|_| "captured midi time overflow")?;
            map.frame_to_beat(frame)
                .map(|b| b.raw().saturating_sub(clip_start.raw()))
                .map_err(|e| e.0)
        };
        // Onsets and changes during a sounding note need a tick inside
        // the clip. A release or final expression endpoint may sit on its
        // exclusive end. Preserve the minimum gate of late onsets too.
        let mut last_inside = t0_ns;
        let mut required_end = t0_ns;
        let mut last_end = t0_ns;
        for note in &phrase.notes {
            last_inside = last_inside.max(note.start_ns);
            required_end = required_end.max(note.start_ns.saturating_add(MIN_NOTE_DURATION_NS));
            last_end = last_end.max(note.end_ns);
            let mut previous = note.expression;
            for &(ts, value) in &note.expression_samples {
                if value != previous {
                    if ts < note.end_ns {
                        last_inside = last_inside.max(ts);
                    } else {
                        required_end = required_end.max(ts);
                    }
                    previous = value;
                }
            }
        }
        let last_required_tick =
            tick_at(last_inside)?.max(tick_at(required_end)?.saturating_sub(1));
        let (bars, clip_length_raw) = capture_length(
            project,
            clip_start,
            arrangement,
            last_required_tick,
            tick_at(last_end)?,
        )?;
        let clip_length = BeatTime::from_raw(clip_length_raw);
        let batch = build_free_time_notes(&phrase.notes, tick_at, clip_length_raw)?;
        let note_count = phrase.notes.len();

        return match target {
            CaptureTarget::Session { scene } => Ok(CaptureMidiPlan::Session {
                track: phrase.track,
                scene,
                tempo_command: tempo_cmd.map(Box::new),
                source_length: clip_length,
                notes: batch,
                detected_tempo_bpm,
                note_count,
                bar_count: bars,
            }),
            CaptureTarget::Arrangement { overdub, .. } => {
                let clip_end_raw = clip_start
                    .raw()
                    .checked_add(clip_length_raw)
                    .ok_or("captured midi clip end overflow")?;

                let clip_cmd = if overdub && !empty_project {
                    build_overdub_or_place_command(
                        project,
                        phrase.track,
                        clip_start,
                        clip_end_raw,
                        batch,
                    )?
                } else {
                    place_clip_command(phrase.track, clip_start, clip_length, batch)
                };

                let mut commands = Vec::new();
                if let Some(cmd) = tempo_cmd {
                    commands.push(cmd);
                }
                commands.push(clip_cmd);

                let start_playback = empty_project;
                if empty_project {
                    let effective_tempo = detected_tempo_bpm
                        .and_then(|bpm| Tempo::new((bpm * 1_000_000.0).round() as u32).ok())
                        .unwrap_or_else(|| project.tempo_map().tempo_at(BeatTime::ZERO));
                    if let Ok(tempo_map) =
                        TempoMap::constant(project.sample_rate(), effective_tempo)
                        && let Ok(loop_end_frame) = tempo_map.beat_to_frame(clip_length)
                        && loop_end_frame > 0
                    {
                        commands.push(Command::from(hex_project::TrackCommand::SetLoopRegion {
                            start: 0,
                            end: loop_end_frame,
                            enabled: true,
                        }));
                    }
                }

                Ok(CaptureMidiPlan::Arrangement {
                    track: phrase.track,
                    commands,
                    detected_tempo_bpm,
                    start_playback,
                    note_count,
                    bar_count: bars,
                })
            }
        };
    }

    // Playing Arrangement capture: unwrap continuous chronological history across
    // loop passes so passes never overdub or land in future bars, quantize the
    // visible clip to the latest bar behind the playhead, and preserve earlier
    // history before `source_start` for left-edge extension.
    let CaptureTarget::Arrangement { overdub, .. } = target else {
        return Err("unsupported capture target");
    };
    let tempo_map = project.tempo_map();
    let unwrapped = unwrap_timeline_notes(project, phrase)?;
    let latest_onset_raw = unwrapped
        .iter()
        .map(|n| n.unwrapped_start)
        .max()
        .and_then(|v| u64::try_from(v).ok())
        .ok_or("captured midi start cannot be projected")?;

    let first_pos = project
        .meter_map()
        .position(BeatTime::from_raw(latest_onset_raw))
        .map_err(|_| "captured midi start cannot be mapped to bar")?;
    let clip_start = first_pos.bar_start();
    let clip_start_i128 = i128::from(clip_start.raw());

    let mut last_inside = latest_onset_raw;
    let mut required_end = latest_onset_raw;
    let mut last_end = latest_onset_raw.saturating_add(1);
    for u in &unwrapped {
        if u.unwrapped_end <= clip_start_i128 {
            continue;
        }
        let end_raw = u64::try_from(u.unwrapped_end)
            .map_err(|_| "captured midi note end cannot be projected")?;
        last_end = last_end.max(end_raw);
        if u.unwrapped_start >= clip_start_i128 {
            let start_raw = u.unwrapped_start as u64;
            last_inside = last_inside.max(start_raw);
            let dur_raw = end_raw.saturating_sub(start_raw).max(1);
            let note_span_ns = u.note.end_ns.saturating_sub(u.note.start_ns).max(1);
            let mut previous = u.note.expression;
            for &(ts, value) in &u.note.expression_samples {
                if value != previous {
                    if ts < u.note.end_ns {
                        let offset = timeline_sample_offset(
                            tempo_map,
                            u.raw_start,
                            u.raw_end,
                            u.note,
                            dur_raw,
                            note_span_ns,
                            ts,
                        )?;
                        last_inside = last_inside.max(start_raw.saturating_add(offset));
                    } else {
                        required_end = required_end.max(end_raw);
                    }
                    previous = value;
                }
            }
        }
    }
    let last_required = last_inside.max(required_end.saturating_sub(1));
    let (clip_end_raw, bar_count) =
        resolve_timeline_clip_end(project, clip_start, first_pos, last_required, last_end)?;
    let clip_length_raw = clip_end_raw
        .checked_sub(clip_start.raw())
        .filter(|d| *d > 0)
        .ok_or("captured midi clip has no positive length")?;
    let clip_length = BeatTime::from_raw(clip_length_raw);

    let visible_count = unwrapped
        .iter()
        .filter(|u| u.unwrapped_start >= clip_start_i128)
        .count();
    let has_overlap = overdub
        && track.midi_clips().iter().any(|c| {
            c.start()
                .raw()
                .checked_add(c.length().raw())
                .is_some_and(|c_end| c.start().raw() < clip_end_raw && c_end > clip_start.raw())
        });

    let clip_cmd = if has_overlap {
        let visible: Vec<_> = unwrapped
            .iter()
            .filter(|u| u.unwrapped_start >= clip_start_i128)
            .copied()
            .collect();
        let batch = build_timeline_notes(tempo_map, &visible, clip_start_i128, clip_length_raw)?;
        build_overdub_or_place_command(project, phrase.track, clip_start, clip_end_raw, batch)?
    } else {
        let min_beat = unwrapped
            .iter()
            .map(|u| u.unwrapped_start)
            .min()
            .unwrap_or(clip_start_i128)
            .min(clip_start_i128);
        let source_origin = timeline_source_origin(project, min_beat)?;
        let source_start_raw = u64::try_from(clip_start_i128 - source_origin)
            .map_err(|_| "captured midi source start overflow")?;
        let source_length_raw = u64::try_from(i128::from(clip_end_raw) - source_origin)
            .map_err(|_| "captured midi source length overflow")?;
        let batch = build_timeline_notes(tempo_map, &unwrapped, source_origin, source_length_raw)?;
        if source_start_raw == 0 && source_length_raw == clip_length_raw {
            place_clip_command(phrase.track, clip_start, clip_length, batch)
        } else {
            place_clip_with_source_window_command(
                phrase.track,
                clip_start,
                clip_length,
                BeatTime::from_raw(source_length_raw),
                BeatTime::from_raw(source_start_raw),
                batch,
            )
        }
    };

    Ok(CaptureMidiPlan::Arrangement {
        track: phrase.track,
        commands: vec![clip_cmd],
        detected_tempo_bpm: None,
        start_playback: false,
        note_count: visible_count,
        bar_count,
    })
}

#[derive(Clone, Copy)]
struct UnwrappedTimelineNote<'a> {
    raw_start: BeatTime,
    raw_end: BeatTime,
    unwrapped_start: i128,
    unwrapped_end: i128,
    note: &'a CapturedPhraseNote,
}

fn unwrap_timeline_notes<'a>(
    project: &Project,
    phrase: &'a CapturedPhrase,
) -> Result<Vec<UnwrappedTimelineNote<'a>>, &'static str> {
    let tempo_map = project.tempo_map();
    let mut order: Vec<usize> = (0..phrase.notes.len()).collect();
    if !phrase
        .notes
        .windows(2)
        .all(|pair| pair[0].start_ns <= pair[1].start_ns)
    {
        order.sort_by_key(|&idx| (phrase.notes[idx].start_ns, idx));
    }

    let loop_geom = project.loop_region().and_then(|region| {
        let start_frame = region.start();
        let end_frame = region.end();
        let len_frames = end_frame.checked_sub(start_frame).filter(|&l| l > 0)?;
        let start_beat = tempo_map.frame_to_beat(start_frame).ok()?;
        let end_beat = tempo_map.frame_to_beat(end_frame).ok()?;
        let len_beats = end_beat
            .raw()
            .checked_sub(start_beat.raw())
            .filter(|&l| l > 0)?;
        Some((start_frame, end_frame, len_frames, len_beats))
    });
    let base_tol =
        u128::from(phrase.sample_rate) * u128::from(super::MAX_INTERPOLATION_NS) / 1_000_000_000;
    let tolerance = loop_geom.map_or(base_tol, |(_, _, len_frames, _)| {
        base_tol.min(u128::from(len_frames / 3).max(1))
    });

    let mut out = Vec::new();
    out.try_reserve_exact(order.len())
        .map_err(|_| "could not reserve captured midi notes")?;

    let last_note = &phrase.notes[*order.last().ok_or("no recent midi notes to capture")?];
    let project_note = |note: &'a CapturedPhraseNote,
                        pass_shift_raw: i128|
     -> Result<UnwrappedTimelineNote<'a>, &'static str> {
        let raw_start = tempo_map
            .frame_to_beat(note.start_frame)
            .map_err(|_| "captured midi note start cannot be projected")?;
        let raw_end = tempo_map
            .frame_to_beat(note.end_frame)
            .map_err(|_| "captured midi note end cannot be projected")?;
        let end_raw = raw_end.raw().max(raw_start.raw().saturating_add(1));
        let dur_raw = end_raw.saturating_sub(raw_start.raw()).max(1);
        let unwrapped_start = i128::from(raw_start.raw())
            .checked_sub(pass_shift_raw)
            .ok_or("captured midi beat underflow")?;
        let unwrapped_end = unwrapped_start
            .checked_add(i128::from(dur_raw))
            .ok_or("captured midi beat overflow")?;
        Ok(UnwrappedTimelineNote {
            raw_start,
            raw_end: BeatTime::from_raw(end_raw),
            unwrapped_start,
            unwrapped_end,
            note,
        })
    };

    let mut pass_shift_raw = 0_i128;
    out.push(project_note(last_note, 0)?);
    let mut next_note = last_note;

    for &idx in order[..order.len() - 1].iter().rev() {
        let prev_note = &phrase.notes[idx];
        let dt_ns = next_note.start_ns.saturating_sub(prev_note.start_ns);
        let dt_frames = crate::capture_history::elapsed_frames(dt_ns, phrase.sample_rate);
        let dt_frames_i128 =
            i128::try_from(dt_frames).map_err(|_| "captured midi time overflow")?;
        let signed_frame_diff =
            i128::from(next_note.start_frame) - i128::from(prev_note.start_frame);

        if signed_frame_diff.abs_diff(dt_frames_i128) <= tolerance {
            // Same continuous linear pass.
        } else if let Some((loop_start, loop_end, loop_len_frames, loop_len_beats)) = loop_geom
            && prev_note.start_frame < loop_end
            && next_note.start_frame >= loop_start
        {
            let diff = dt_frames_i128 - signed_frame_diff;
            let len_f = i128::from(loop_len_frames);
            let wraps = if diff > 0 {
                (diff + len_f / 2) / len_f
            } else {
                0
            };
            let matches_wrap = wraps >= 1
                && wraps
                    .checked_mul(len_f)
                    .and_then(|w| w.checked_add(signed_frame_diff))
                    .is_some_and(|expected| expected.abs_diff(dt_frames_i128) <= tolerance);
            if !matches_wrap {
                break;
            }
            let shift_delta = wraps
                .checked_mul(i128::from(loop_len_beats))
                .ok_or("captured midi loop shift overflow")?;
            pass_shift_raw = pass_shift_raw
                .checked_add(shift_delta)
                .ok_or("captured midi loop shift overflow")?;
        } else {
            // Discontinuous seek or transport restart outside a loop wrap.
            break;
        }

        out.push(project_note(prev_note, pass_shift_raw)?);
        next_note = prev_note;
    }

    out.reverse();
    Ok(out)
}

fn within_tail_tolerance(last_end: u64, boundary: u64, next_bar_len: u64) -> bool {
    last_end <= boundary
        || u128::from(last_end.saturating_sub(boundary)) * 100 <= u128::from(next_bar_len) * 18
}

fn resolve_timeline_clip_end(
    project: &Project,
    clip_start: BeatTime,
    first_pos: hex_project::MeterPosition,
    last_required: u64,
    last_end: u64,
) -> Result<(u64, u64), &'static str> {
    let meter_map = project.meter_map();
    let bar1_end = first_pos
        .bar_end()
        .map(BeatTime::raw)
        .unwrap_or(last_end)
        .max(clip_start.raw().saturating_add(1));
    if last_required < bar1_end {
        let next_bar_len = meter_map
            .position(BeatTime::from_raw(bar1_end))
            .ok()
            .and_then(|pos| pos.bar_end().map(|end| end.raw().saturating_sub(bar1_end)))
            .filter(|&len| len > 0)
            .unwrap_or_else(|| bar_length_beats(project, BeatTime::from_raw(bar1_end)).raw());
        if within_tail_tolerance(last_end, bar1_end, next_bar_len) {
            return Ok((bar1_end, 1));
        }
    }

    let last_pos = meter_map
        .position(BeatTime::from_raw(last_end.saturating_sub(1)))
        .map_err(|_| "captured midi end cannot be mapped to bar")?;
    let last_bar_start = last_pos.bar_start().raw();
    let last_bar_end = last_pos
        .bar_end()
        .map(BeatTime::raw)
        .unwrap_or(last_end)
        .max(last_end);
    let last_bar_len = last_bar_end.saturating_sub(last_bar_start).max(1);
    if last_bar_start > clip_start.raw()
        && last_required < last_bar_start
        && within_tail_tolerance(last_end, last_bar_start, last_bar_len)
    {
        return Ok((last_bar_start, last_pos.bar() - first_pos.bar()));
    }
    Ok((last_bar_end, last_pos.bar() - first_pos.bar() + 1))
}

fn timeline_source_origin(project: &Project, min_beat: i128) -> Result<i128, &'static str> {
    if min_beat >= 0 {
        let pos = project
            .meter_map()
            .position(BeatTime::from_raw(min_beat as u64))
            .map_err(|_| "captured midi source start cannot be mapped to bar")?;
        return Ok(i128::from(pos.bar_start().raw()));
    }
    let bar_raw = i128::from(bar_length_beats(project, BeatTime::ZERO).raw().max(1));
    Ok(min_beat.div_euclid(bar_raw) * bar_raw)
}

fn note_has_expression(note: &CapturedPhraseNote) -> bool {
    note.expression != NoteExpression::default() || !note.expression_samples.is_empty()
}

fn push_note(
    out: &mut CapturedNoteBatch,
    n: &CapturedPhraseNote,
    start: u64,
    duration: u64,
    points: impl FnOnce() -> Result<Vec<NoteExpressionPoint>, &'static str>,
) -> Result<(), &'static str> {
    let start = BeatTime::from_raw(start);
    let duration = BeatTime::from_raw(duration);
    match out {
        CapturedNoteBatch::Plain(notes) => notes.push(MidiNoteInsert {
            active: true,
            start,
            duration,
            pitch: n.pitch,
            channel: n.channel,
            velocity: n.velocity,
        }),
        CapturedNoteBatch::Expressive(notes) => notes.push(MidiExpressiveNoteInsert {
            active: true,
            start,
            duration,
            pitch: n.pitch,
            channel: n.channel,
            velocity: n.velocity,
            expression: n.expression,
            expression_points: if n.expression_samples.is_empty() {
                Vec::new()
            } else {
                points()?
            },
        }),
    }
    Ok(())
}

fn build_free_time_notes(
    notes: &[CapturedPhraseNote],
    tick_at: impl Fn(u64) -> Result<u64, &'static str>,
    clip_length_raw: u64,
) -> Result<CapturedNoteBatch, &'static str> {
    let any_expr = notes.iter().any(note_has_expression);
    let mut out = reserve_notes(notes.len(), any_expr)?;
    for n in notes {
        let start = tick_at(n.start_ns)?.min(clip_length_raw - 1);
        let end = tick_at(
            n.end_ns
                .max(n.start_ns.saturating_add(MIN_NOTE_DURATION_NS)),
        )?
        .min(clip_length_raw);
        let duration = end.saturating_sub(start).max(1);
        push_note(&mut out, n, start, duration, || {
            build_expr_points(n, duration, |ts| Ok(tick_at(ts)?.saturating_sub(start)))
        })?;
    }
    Ok(out)
}

fn build_timeline_notes(
    tempo: &TempoMap,
    projected: &[UnwrappedTimelineNote<'_>],
    origin: i128,
    length_raw: u64,
) -> Result<CapturedNoteBatch, &'static str> {
    let any_expr = projected.iter().any(|u| note_has_expression(u.note));
    let span_raw = length_raw.max(1);

    let mut out = reserve_notes(projected.len(), any_expr)?;
    for u in projected {
        let rel_start = u64::try_from((u.unwrapped_start - origin).max(0))
            .map_err(|_| "captured midi note start overflow")?
            .min(span_raw.saturating_sub(1));
        let rel_end = u64::try_from((u.unwrapped_end - origin).max(0))
            .map_err(|_| "captured midi note end overflow")?
            .max(rel_start.saturating_add(1))
            .min(span_raw);
        let dur_raw = rel_end.saturating_sub(rel_start).max(1);
        push_note(&mut out, u.note, rel_start, dur_raw, || {
            timeline_expression(tempo, u.raw_start, u.raw_end, u.note, dur_raw)
        })?;
    }
    Ok(out)
}

fn timeline_sample_offset(
    tempo: &TempoMap,
    start_b: BeatTime,
    end_b: BeatTime,
    n: &CapturedPhraseNote,
    dur_raw: u64,
    note_span_ns: u64,
    ts: u64,
) -> Result<u64, &'static str> {
    // Across tempo changes a fraction of elapsed time is not the
    // same fraction of the note's beat length.
    let crosses_tempo = tempo.points().partition_point(|p| p.beat() <= start_b)
        < tempo.points().partition_point(|p| p.beat() < end_b);
    let elapsed = ts.saturating_sub(n.start_ns).min(note_span_ns);
    if !crosses_tempo {
        let frac = elapsed as f64 / note_span_ns as f64;
        return Ok((frac * dur_raw as f64).round() as u64);
    }
    let frames = n.end_frame.saturating_sub(n.start_frame);
    let delta = (u128::from(frames) * u128::from(elapsed) + u128::from(note_span_ns / 2))
        / u128::from(note_span_ns);
    tempo
        .frame_to_beat(n.start_frame + delta as u64)
        .map(|beat| beat.raw().saturating_sub(start_b.raw()))
        .map_err(|e| e.0)
}

fn timeline_expression(
    tempo: &TempoMap,
    start_b: BeatTime,
    end_b: BeatTime,
    n: &CapturedPhraseNote,
    dur_raw: u64,
) -> Result<Vec<NoteExpressionPoint>, &'static str> {
    let note_span_ns = n.end_ns.saturating_sub(n.start_ns).max(1);
    build_expr_points(n, dur_raw, |ts| {
        timeline_sample_offset(tempo, start_b, end_b, n, dur_raw, note_span_ns, ts)
    })
}

fn build_expr_points(
    note: &CapturedPhraseNote,
    dur_raw: u64,
    offset_fn: impl Fn(u64) -> Result<u64, &'static str>,
) -> Result<Vec<NoteExpressionPoint>, &'static str> {
    let samples = note
        .expression_samples
        .iter()
        .map(|&(ts, expr)| Ok((offset_fn(ts)?, expr)));
    crate::capture_history::expression_points(dur_raw, samples)
}
