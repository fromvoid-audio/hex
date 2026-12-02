//! Canonical Capture MIDI command planning for free-time, timeline, and Session targets.

use super::{
    CaptureMidiPlan, CaptureTarget, CapturedNoteBatch, CapturedPhrase, CapturedPhraseNote,
    MIN_NOTE_DURATION_NS,
    overdub::{build_overdub_or_place_command, place_clip_command, reserve_notes},
    tempo::{capture_length, estimate_from_onsets, project_is_empty, seconds_to_beat_raw},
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
                .map(|tempo| Command::SetProjectTempo { tempo })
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
        let last_start = phrase
            .notes
            .iter()
            .map(|n| n.start_ns)
            .max()
            .unwrap_or(t0_ns);
        let last_end = phrase.notes.iter().map(|n| n.end_ns).max().unwrap_or(t0_ns);
        // A late onset can round to the bar's final audio frame. Retain
        // its minimum gate before allowing a short tail to be trimmed.
        // A release may spill past a bar, but moving a bend or pressure
        // change back to the bar seam changes the recorded performance.
        let last_change = phrase
            .notes
            .iter()
            .filter_map(|n| {
                let samples = &n.expression_samples;
                let &(first, initial) = samples.first()?;
                samples
                    .windows(2)
                    .rfind(|pair| pair[0].1 != pair[1].1)
                    .map(|pair| pair[1].0)
                    .or((initial != n.expression).then_some(first))
            })
            .max()
            .unwrap_or(t0_ns);
        let minimum_end = tick_at(
            last_start
                .saturating_add(MIN_NOTE_DURATION_NS)
                .max(last_change),
        )?;
        let last_required_tick = tick_at(last_start)?.max(minimum_end.saturating_sub(1));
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
                        commands.push(Command::SetLoopRegion {
                            start: 0,
                            end: loop_end_frame,
                            enabled: true,
                        });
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

    // Playing Arrangement capture: project onto exact played timeline beats with bar-aligned clip bounds.
    let CaptureTarget::Arrangement { overdub, .. } = target else {
        return Err("unsupported capture target");
    };
    let tempo_map = project.tempo_map();
    let mut projected: Vec<(BeatTime, BeatTime, &CapturedPhraseNote)> = Vec::new();
    projected
        .try_reserve_exact(phrase.notes.len())
        .map_err(|_| "could not reserve captured midi notes")?;
    let mut min_beat_raw = u64::MAX;
    let mut max_beat_raw = 0_u64;
    for note in &phrase.notes {
        let start_beat = tempo_map
            .frame_to_beat(note.start_frame)
            .map_err(|_| "captured midi note start cannot be projected")?;
        let end_beat = tempo_map
            .frame_to_beat(note.end_frame)
            .map_err(|_| "captured midi note end cannot be projected")?;
        let end_raw = end_beat.raw().max(start_beat.raw().saturating_add(1));
        min_beat_raw = min_beat_raw.min(start_beat.raw());
        max_beat_raw = max_beat_raw.max(end_raw);
        projected.push((start_beat, BeatTime::from_raw(end_raw), note));
    }

    let first_pos = project
        .meter_map()
        .position(BeatTime::from_raw(min_beat_raw))
        .map_err(|_| "captured midi start cannot be mapped to bar")?;
    let clip_start = first_pos.bar_start();

    let last_pos = project
        .meter_map()
        .position(BeatTime::from_raw(max_beat_raw.saturating_sub(1)))
        .map_err(|_| "captured midi end cannot be mapped to bar")?;
    let clip_end_raw = last_pos
        .bar_end()
        .map(BeatTime::raw)
        .unwrap_or(max_beat_raw)
        .max(max_beat_raw);
    let clip_length_raw = clip_end_raw
        .checked_sub(clip_start.raw())
        .filter(|d| *d > 0)
        .ok_or("captured midi clip has no positive length")?;
    let clip_length = BeatTime::from_raw(clip_length_raw);

    let bar_count = last_pos.bar() - first_pos.bar() + 1;
    let batch = build_timeline_notes(tempo_map, &projected, clip_start.raw(), clip_end_raw)?;
    let note_count = projected.len();

    let clip_cmd = if overdub {
        build_overdub_or_place_command(project, phrase.track, clip_start, clip_end_raw, batch)?
    } else {
        place_clip_command(phrase.track, clip_start, clip_length, batch)
    };

    Ok(CaptureMidiPlan::Arrangement {
        track: phrase.track,
        commands: vec![clip_cmd],
        detected_tempo_bpm: None,
        start_playback: false,
        note_count,
        bar_count,
    })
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
    projected: &[(BeatTime, BeatTime, &CapturedPhraseNote)],
    clip_start_raw: u64,
    clip_end_raw: u64,
) -> Result<CapturedNoteBatch, &'static str> {
    let any_expr = projected.iter().any(|(_, _, n)| note_has_expression(n));
    let clip_len_raw = clip_end_raw.saturating_sub(clip_start_raw).max(1);

    let mut out = reserve_notes(projected.len(), any_expr)?;
    for &(start_b, end_b, n) in projected {
        let rel_start = start_b
            .raw()
            .saturating_sub(clip_start_raw)
            .min(clip_len_raw.saturating_sub(1));
        let rel_end = end_b
            .raw()
            .saturating_sub(clip_start_raw)
            .max(rel_start.saturating_add(1))
            .min(clip_len_raw);
        let dur_raw = rel_end.saturating_sub(rel_start).max(1);
        push_note(&mut out, n, rel_start, dur_raw, || {
            timeline_expression(tempo, start_b, end_b, n, dur_raw)
        })?;
    }
    Ok(out)
}

fn timeline_expression(
    tempo: &TempoMap,
    start_b: BeatTime,
    end_b: BeatTime,
    n: &CapturedPhraseNote,
    dur_raw: u64,
) -> Result<Vec<NoteExpressionPoint>, &'static str> {
    let note_span_ns = n.end_ns.saturating_sub(n.start_ns).max(1);
    // Across tempo changes a fraction of elapsed time is not the
    // same fraction of the note's beat length.
    let crosses_tempo = tempo.points().partition_point(|p| p.beat() <= start_b)
        < tempo.points().partition_point(|p| p.beat() < end_b);
    build_expr_points(n, dur_raw, |ts| {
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
