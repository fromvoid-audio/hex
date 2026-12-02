//! Canonical Capture MIDI command planning for free-time, timeline, and Session targets.

use super::{
    CaptureMidiPlan, CaptureTarget, CapturedNoteBatch, CapturedPhrase, CapturedPhraseNote,
    MIN_NOTE_DURATION_SEC,
    overdub::build_overdub_or_place_command,
    tempo::{
        bar_length_beats, estimate_tempo_bpm, musical_bar_count, project_is_empty,
        seconds_to_beat_raw,
    },
};
use hex_project::{
    BeatTime, Command, MAX_NOTE_EXPRESSION_POINTS, MidiExpressiveNoteInsert, MidiNoteInsert,
    NoteExpression, NoteExpressionPoint, Project, Tempo, TempoMap, TrackId,
};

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

    let empty_project = project_is_empty(project)
        && project.tempo_map().points().len() == 1
        && project.meter_map().points().len() == 1;
    if !phrase.was_playing || matches!(target, CaptureTarget::Session { .. }) {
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
        let detected_tempo_bpm = if empty_project && !phrase.was_playing {
            let onsets_sec: Vec<_> = phrase
                .notes
                .iter()
                .map(|n| (n.start_ns - t0_ns) as f64 / 1e9)
                .collect();
            estimate_tempo_bpm(&onsets_sec)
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

        let last_end_sec = phrase
            .notes
            .iter()
            .map(|n| n.end_ns.saturating_sub(t0_ns) as f64 / 1_000_000_000.0)
            .fold(0.0_f64, f64::max);
        let phrase_beats = last_end_sec * effective_bpm / 60.0;
        let bar_len = bar_length_beats(project, clip_start);
        let bar_beats = bar_len.raw() as f64 / BeatTime::ONE.raw() as f64;
        // Bar rounding can shorten a release just beyond the bar line,
        // but it must never pull a new onset back onto the preceding tick.
        let last_ns = phrase
            .notes
            .iter()
            .map(|n| n.start_ns)
            .max()
            .unwrap_or(t0_ns);
        let last_tick = seconds_to_beat_raw((last_ns - t0_ns) as f64 / 1e9, effective_bpm);
        let onset_bar = (last_tick / bar_len.raw()).saturating_add(1);
        if onset_bar > super::tempo::MAX_CAPTURE_BARS {
            return Err("captured midi onsets exceed the 64-bar clip limit");
        }
        let bars = musical_bar_count(phrase_beats, bar_beats).max(onset_bar);
        let clip_length_raw = bar_len
            .raw()
            .checked_mul(bars)
            .filter(|len| *len > 0)
            .ok_or("captured midi clip length overflow")?;
        let clip_length = BeatTime::from_raw(clip_length_raw);

        let batch = build_free_time_notes(&phrase.notes, t0_ns, effective_bpm, clip_length_raw)?;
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
            .frame_to_beat(note.end_frame.max(note.start_frame.saturating_add(1)))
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

fn build_free_time_notes(
    notes: &[CapturedPhraseNote],
    t0_ns: u64,
    bpm: f64,
    clip_length_raw: u64,
) -> Result<CapturedNoteBatch, &'static str> {
    let any_expr = notes.iter().any(note_has_expression);
    let min_dur_raw = seconds_to_beat_raw(MIN_NOTE_DURATION_SEC, bpm).max(1);

    if !any_expr {
        let mut out = Vec::new();
        out.try_reserve_exact(notes.len())
            .map_err(|_| "could not reserve captured midi notes")?;
        for n in notes {
            let start_sec = n.start_ns.saturating_sub(t0_ns) as f64 / 1_000_000_000.0;
            let end_sec = n.end_ns.saturating_sub(t0_ns) as f64 / 1_000_000_000.0;
            let start_raw =
                seconds_to_beat_raw(start_sec, bpm).min(clip_length_raw.saturating_sub(1));
            let end_raw = seconds_to_beat_raw(end_sec, bpm)
                .max(start_raw.saturating_add(min_dur_raw))
                .min(clip_length_raw);
            let dur_raw = end_raw.saturating_sub(start_raw).max(1);
            out.push(MidiNoteInsert {
                active: true,
                start: BeatTime::from_raw(start_raw),
                duration: BeatTime::from_raw(dur_raw),
                pitch: n.pitch,
                channel: n.channel,
                velocity: n.velocity,
            });
        }
        return Ok(CapturedNoteBatch::Plain(out));
    }

    let mut out = Vec::new();
    out.try_reserve_exact(notes.len())
        .map_err(|_| "could not reserve captured midi notes")?;
    for n in notes {
        let start_sec = n.start_ns.saturating_sub(t0_ns) as f64 / 1_000_000_000.0;
        let end_sec = n.end_ns.saturating_sub(t0_ns) as f64 / 1_000_000_000.0;
        let start_raw = seconds_to_beat_raw(start_sec, bpm).min(clip_length_raw.saturating_sub(1));
        let end_raw = seconds_to_beat_raw(end_sec, bpm)
            .max(start_raw.saturating_add(min_dur_raw))
            .min(clip_length_raw);
        let dur_raw = end_raw.saturating_sub(start_raw).max(1);
        let points = build_expr_points(n, dur_raw, |ts| {
            let dt = ts.saturating_sub(n.start_ns) as f64 / 1_000_000_000.0;
            Ok(seconds_to_beat_raw(dt, bpm))
        })?;
        out.push(MidiExpressiveNoteInsert {
            active: true,
            start: BeatTime::from_raw(start_raw),
            duration: BeatTime::from_raw(dur_raw),
            pitch: n.pitch,
            channel: n.channel,
            velocity: n.velocity,
            expression: n.expression,
            expression_points: points,
        });
    }
    Ok(CapturedNoteBatch::Expressive(out))
}

fn build_timeline_notes(
    tempo: &TempoMap,
    projected: &[(BeatTime, BeatTime, &CapturedPhraseNote)],
    clip_start_raw: u64,
    clip_end_raw: u64,
) -> Result<CapturedNoteBatch, &'static str> {
    let any_expr = projected.iter().any(|(_, _, n)| note_has_expression(n));
    let clip_len_raw = clip_end_raw.saturating_sub(clip_start_raw).max(1);

    if !any_expr {
        let mut out = Vec::new();
        out.try_reserve_exact(projected.len())
            .map_err(|_| "could not reserve captured midi notes")?;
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
            out.push(MidiNoteInsert {
                active: true,
                start: BeatTime::from_raw(rel_start),
                duration: BeatTime::from_raw(rel_end.saturating_sub(rel_start).max(1)),
                pitch: n.pitch,
                channel: n.channel,
                velocity: n.velocity,
            });
        }
        return Ok(CapturedNoteBatch::Plain(out));
    }

    let mut out = Vec::new();
    out.try_reserve_exact(projected.len())
        .map_err(|_| "could not reserve captured midi notes")?;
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
        let note_span_ns = n.end_ns.saturating_sub(n.start_ns).max(1);
        // Across tempo changes a fraction of elapsed time is not the
        // same fraction of the note's beat length.
        let crosses_tempo = tempo.points().partition_point(|p| p.beat() <= start_b)
            < tempo.points().partition_point(|p| p.beat() < end_b);
        let points = build_expr_points(n, dur_raw, |ts| {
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
        })?;
        out.push(MidiExpressiveNoteInsert {
            active: true,
            start: BeatTime::from_raw(rel_start),
            duration: BeatTime::from_raw(dur_raw),
            pitch: n.pitch,
            channel: n.channel,
            velocity: n.velocity,
            expression: n.expression,
            expression_points: points,
        });
    }
    Ok(CapturedNoteBatch::Expressive(out))
}

fn build_expr_points(
    note: &CapturedPhraseNote,
    dur_raw: u64,
    offset_fn: impl Fn(u64) -> Result<u64, &'static str>,
) -> Result<Vec<NoteExpressionPoint>, &'static str> {
    let mut points: Vec<NoteExpressionPoint> = Vec::new();
    for &(ts, expr) in &note.expression_samples {
        let offset = BeatTime::from_raw(offset_fn(ts)?.min(dur_raw));
        let pt = NoteExpressionPoint {
            offset,
            pitch_offset_cents: expr.pitch_offset_cents,
            timbre: expr.timbre,
            pressure: expr.pressure,
        };
        if let Some(last) = points.last_mut()
            && last.offset == offset
        {
            *last = pt;
            continue;
        }
        if points.len() < MAX_NOTE_EXPRESSION_POINTS {
            points.push(pt);
        }
    }
    Ok(points)
}

pub(super) fn place_clip_command(
    track: TrackId,
    start: BeatTime,
    length: BeatTime,
    batch: CapturedNoteBatch,
) -> Command {
    match batch {
        CapturedNoteBatch::Plain(notes) => Command::PlaceMidiClipWithNotes {
            track,
            start,
            length,
            notes,
        },
        CapturedNoteBatch::Expressive(notes) => Command::PlaceMidiClipWithExpressiveNotes {
            track,
            start,
            length,
            notes,
        },
    }
}
