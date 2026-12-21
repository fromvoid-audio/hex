//! Note pairing, sustain pedal (CC 64) resolution, and per-note expression tracking.

use super::{
    CaptureMidiEvent, CaptureMidiEventKind, CaptureTransportClock, CapturedPhraseNote,
    MIN_NOTE_DURATION_NS, PHRASE_GAP_NS,
};
use hex_project::{MAX_NOTE_EXPRESSION_POINTS, NoteExpression, midi_note_capacity};

struct PendingCaptureNote {
    onset: usize,
    start_ns: u64,
    start_frame: u64,
    pitch: u8,
    channel: u8,
    velocity: u8,
    key_released: bool,
    expression: NoteExpression,
    expression_samples: Vec<(u64, NoteExpression)>,
}

pub(super) fn pair_phrase_notes<'a>(
    events: impl Iterator<Item = &'a CaptureMidiEvent>,
    mut sustain_down: [bool; 16],
    was_playing: bool,
    close_ns: u64,
    now_transport: CaptureTransportClock,
    sample_rate: u32,
) -> Vec<CapturedPhraseNote> {
    let to_frames = |ns| {
        u64::try_from(crate::capture_history::elapsed_frames(ns, sample_rate)).unwrap_or(u64::MAX)
    };
    let min_dur_frames = to_frames(MIN_NOTE_DURATION_NS).max(1);
    // Repeated keys replace the prior note, so each channel holds at most
    // 128 entries. No independent polyphony cap may drop recorded onsets.
    let mut channels: [Vec<PendingCaptureNote>; 16] = Default::default();
    let mut keyboard = Vec::new();
    let mut completed = Vec::new();

    let finalize_note = |pending: PendingCaptureNote,
                         end_ns: u64,
                         clock: CaptureTransportClock,
                         out: &mut Vec<(usize, CapturedPhraseNote)>| {
        if out.len() >= midi_note_capacity() {
            return;
        }
        let end_ns = end_ns.max(pending.start_ns.saturating_add(MIN_NOTE_DURATION_NS));
        let end_frame = if was_playing {
            // A forward seek or multiple loop passes can leave the cursor
            // ahead of the onset despite a discontinuity. Keep frame timing
            // within the interpolation window and elapsed timing outside it.
            let elapsed_ns = end_ns.saturating_sub(pending.start_ns);
            let elapsed_frames = to_frames(elapsed_ns);
            let expected_end = pending.start_frame.saturating_add(elapsed_frames);
            let tolerance = u64::from(sample_rate) * super::MAX_INTERPOLATION_NS / 1_000_000_000;
            let inferred = if clock.playing
                && (clock.sample_rate == 0 || clock.sample_rate == sample_rate)
                && clock.arrangement_frame > pending.start_frame
                && clock.arrangement_frame.abs_diff(expected_end) <= tolerance
            {
                clock.arrangement_frame
            } else {
                expected_end
            };
            inferred.max(pending.start_frame.saturating_add(min_dur_frames))
        } else {
            pending.start_frame.saturating_add(min_dur_frames)
        };
        let note = CapturedPhraseNote {
            start_ns: pending.start_ns,
            end_ns,
            start_frame: pending.start_frame,
            end_frame,
            pitch: pending.pitch,
            channel: pending.channel,
            velocity: pending.velocity,
            expression: pending
                .expression_samples
                .first()
                .filter(|(ts, _)| *ts <= pending.start_ns)
                .map(|(_, expr)| *expr)
                .unwrap_or_default(),
            expression_samples: pending.expression_samples,
        };
        out.push((pending.onset, note));
    };

    let mut last_release_ns = None;
    for (onset, &ev) in events.enumerate() {
        let completed_before = completed.len();
        match ev.kind {
            CaptureMidiEventKind::NoteOff { pitch, .. }
            | CaptureMidiEventKind::NoteOn {
                pitch, velocity: 0, ..
            }
            | CaptureMidiEventKind::ComputerKey { pitch, velocity: 0 } => {
                let (active, sustained) = match ev.kind {
                    CaptureMidiEventKind::NoteOn { channel, .. }
                    | CaptureMidiEventKind::NoteOff { channel, .. } => (
                        &mut channels[usize::from(channel)],
                        sustain_down[usize::from(channel)],
                    ),
                    _ => (&mut keyboard, false),
                };
                if let Some(pos) = active
                    .iter()
                    .position(|n| n.pitch == pitch && !n.key_released)
                {
                    if sustained {
                        active[pos].key_released = true;
                    } else {
                        let done = active.swap_remove(pos);
                        finalize_note(done, ev.timestamp_ns, ev.transport, &mut completed);
                    }
                }
            }
            CaptureMidiEventKind::NoteOn {
                pitch, velocity, ..
            }
            | CaptureMidiEventKind::ComputerKey { pitch, velocity } => {
                if !was_playing
                    && last_release_ns
                        .is_some_and(|end| ev.timestamp_ns.saturating_sub(end) >= PHRASE_GAP_NS)
                    && keyboard.is_empty()
                    && channels.iter().all(Vec::is_empty)
                {
                    completed.clear();
                    last_release_ns = None;
                }
                let (active, channel) = match ev.kind {
                    CaptureMidiEventKind::NoteOn { channel, .. } => {
                        (&mut channels[usize::from(channel)], channel)
                    }
                    _ => (&mut keyboard, 0),
                };
                // Close any previous still-active note on the same channel+pitch.
                if let Some(pos) = active.iter().position(|n| n.pitch == pitch) {
                    let old = active.swap_remove(pos);
                    finalize_note(old, ev.timestamp_ns, ev.transport, &mut completed);
                }
                active.push(PendingCaptureNote {
                    onset,
                    start_ns: ev.timestamp_ns,
                    start_frame: ev.transport.arrangement_frame,
                    pitch,
                    channel,
                    velocity,
                    key_released: false,
                    expression: NoteExpression::default(),
                    expression_samples: Vec::new(),
                });
            }
            CaptureMidiEventKind::Sustain { channel, down } => {
                let active = &mut channels[usize::from(channel)];
                sustain_down[usize::from(channel)] = down;
                if !down {
                    let mut i = 0;
                    while i < active.len() {
                        if active[i].key_released {
                            let done = active.swap_remove(i);
                            finalize_note(done, ev.timestamp_ns, ev.transport, &mut completed);
                        } else {
                            i += 1;
                        }
                    }
                }
            }
            CaptureMidiEventKind::PolyPressure {
                channel,
                pitch,
                value,
            } => {
                let active = &mut channels[usize::from(channel)];
                if let Some(note) = active.iter_mut().find(|n| n.pitch == pitch) {
                    note.expression.pressure = value;
                    push_expr_sample(note, ev.timestamp_ns);
                }
            }
            CaptureMidiEventKind::NotePitchBend {
                channel,
                pitch,
                cents,
            } => {
                let active = &mut channels[usize::from(channel)];
                if let Some(note) = active.iter_mut().find(|n| n.pitch == pitch) {
                    note.expression.pitch_offset_cents = cents;
                    push_expr_sample(note, ev.timestamp_ns);
                }
            }
            CaptureMidiEventKind::NoteTimbre {
                channel,
                pitch,
                value,
            } => {
                let active = &mut channels[usize::from(channel)];
                if let Some(note) = active.iter_mut().find(|n| n.pitch == pitch) {
                    note.expression.timbre = value;
                    push_expr_sample(note, ev.timestamp_ns);
                }
            }
            CaptureMidiEventKind::AllNotesOff => {
                sustain_down.fill(false);
                for pending in channels.iter_mut().flat_map(|notes| notes.drain(..)) {
                    finalize_note(pending, ev.timestamp_ns, ev.transport, &mut completed);
                }
            }
        }
        // Use the physical release time, before minimum note-length padding.
        if completed.len() > completed_before {
            last_release_ns = Some(ev.timestamp_ns);
        }
    }

    // Close any notes still held down when Capture MIDI was pressed.
    for pending in channels.into_iter().flatten().chain(keyboard) {
        finalize_note(pending, close_ns, now_transport, &mut completed);
    }

    // Later onsets win same-pitch collisions across channels.
    completed.sort_unstable_by_key(|(onset, note)| (note.start_ns, note.pitch, *onset));
    completed.into_iter().map(|(_, note)| note).collect()
}

fn push_expr_sample(note: &mut PendingCaptureNote, timestamp_ns: u64) {
    if let Some(last) = note.expression_samples.last_mut()
        && timestamp_ns <= last.0
    {
        last.1 = note.expression;
        return;
    }
    let samples = &mut note.expression_samples;
    crate::capture_history::compact_expression_plateau(samples, |(_, expression)| *expression);
    if samples.len() == MAX_NOTE_EXPRESSION_POINTS {
        // Keep both endpoints and drop the interior sample best approximated
        // by its neighbors. Consider the new endpoint before removing anything.
        let next = (timestamp_ns, note.expression);
        let mut best = (f64::INFINITY, u64::MAX);
        let mut remove = 1;
        for i in 1..samples.len() {
            let (t0, a) = samples[i - 1];
            let (t, b) = samples[i];
            let (t1, c) = samples.get(i + 1).copied().unwrap_or(next);
            let fraction = (t - t0) as f64 / (t1 - t0) as f64;
            let error = |a: f64, b: f64, c: f64| (a + (c - a) * fraction - b).abs();
            // Compare pitch in cents and controller values in MIDI steps.
            let deviation = error(
                a.pitch_offset_cents.into(),
                b.pitch_offset_cents.into(),
                c.pitch_offset_cents.into(),
            )
            .max(error(
                a.pressure.into(),
                b.pressure.into(),
                c.pressure.into(),
            ))
            .max(error(a.timbre.into(), b.timbre.into(), c.timbre.into()));
            let score = (deviation, t1 - t0);
            if score < best {
                best = score;
                remove = i;
            }
        }
        samples.remove(remove);
    }
    samples.push((timestamp_ns, note.expression));
}
