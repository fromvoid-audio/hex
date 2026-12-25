//! Control-side pairing of the accepted, delivered event stream. A take owns its
//! bounded notes until its caller observes the exact canonical commit terminal.
use super::{
    MAX_MIDI_TAKE_NOTES, RecordedExpressionSample, RecordedMidiNote, RecordedNoteExpression,
};
use hex_engine::midi_capture::{
    AcceptedMidiNote, MidiCaptureClock, MidiCaptureEvent, MidiCaptureSource,
    advance_midi_capture_clock, compensate_midi_capture_frame,
};

const MAX_HELD: usize = 320;
const _: () = assert!(MAX_MIDI_TAKE_NOTES <= u16::MAX as usize);
struct Held {
    onset: u16,
    source: MidiCaptureSource,
    occurrence: u64,
    start_pass: u64,
    clamped_onset: bool,
    note: RecordedMidiNote,
    current_expression: hex_project::NoteExpression,
    expression_points: Vec<RecordedExpressionSample>,
}
/// Mutable assembly on control only. An error leaves the captured prefix owned
/// here; `salvage` turns that prefix into a take that ends early.
pub struct MidiTake(Box<MidiTakeState>);

struct MidiTakeState {
    first: u64,
    end: u64,
    loop_region: Option<(u64, u64)>,
    origin: MidiCaptureClock,
    latency_frames: u64,
    previous: Option<(u64, u64, u64)>,
    held: Vec<Held>,
    notes: Vec<RecordedMidiNote>,
    expressions: Vec<RecordedNoteExpression>,
    onset_order: Vec<u16>,
    onsets: usize,
    finished: Option<u64>,
    faulted: bool,
}
impl MidiTake {
    pub fn new(first: u64, end: u64, origin: MidiCaptureClock) -> Result<Self, &'static str> {
        Self::new_with_latency_and_loop(first, end, origin, 0, None)
    }
    /// Bind raw delivered clocks to the graph latency reported at Arm.
    pub fn new_with_latency(
        first: u64,
        end: u64,
        origin: MidiCaptureClock,
        latency_frames: u32,
    ) -> Result<Self, &'static str> {
        Self::new_with_latency_and_loop(first, end, origin, latency_frames, None)
    }
    /// Bind raw delivered clocks to the graph latency and optional enabled
    /// Arrangement loop interval `(loop_start_frame, loop_end_frame)` reported at Arm.
    pub fn new_with_latency_and_loop(
        first: u64,
        end: u64,
        origin: MidiCaptureClock,
        latency_frames: u32,
        loop_region: Option<(u64, u64)>,
    ) -> Result<Self, &'static str> {
        if first >= end {
            return Err("midi take starts outside its clip");
        }
        if let Some((loop_start, loop_end)) = loop_region {
            if loop_start >= loop_end || origin.content_frame >= loop_end {
                return Err("midi take starts outside its loop region");
            }
        } else if origin.content_frame < first || origin.content_frame >= end {
            return Err("midi take starts outside its clip");
        }
        end.checked_add(u64::from(latency_frames))
            .ok_or("midi take latency exceeds frame range")?;
        let mut notes = Vec::new();
        notes
            .try_reserve_exact(MAX_MIDI_TAKE_NOTES)
            .map_err(|_| "could not reserve midi take notes")?;
        let mut expressions = Vec::new();
        expressions
            .try_reserve_exact(MAX_MIDI_TAKE_NOTES)
            .map_err(|_| "could not reserve midi take expression storage")?;
        let mut onset_order = Vec::new();
        onset_order
            .try_reserve_exact(MAX_MIDI_TAKE_NOTES)
            .map_err(|_| "could not reserve midi take onset order")?;
        let mut held = Vec::new();
        held.try_reserve_exact(MAX_HELD)
            .map_err(|_| "could not reserve midi take gates")?;
        Ok(Self(Box::new(MidiTakeState {
            first,
            end,
            loop_region,
            origin,
            latency_frames: u64::from(latency_frames),
            previous: None,
            held,
            notes,
            expressions,
            onset_order,
            onsets: 0,
            finished: None,
            faulted: false,
        })))
    }
    pub fn push(
        &mut self,
        event: AcceptedMidiNote,
        content_frame: u64,
    ) -> Result<(), &'static str> {
        if self.0.finished.is_some() || self.0.faulted {
            return Err("midi take is no longer recording");
        }
        let result = self.0.push_inner(event, content_frame);
        if result.is_err() {
            self.0.faulted = true;
        }
        result
    }
    /// Close gates at the last confirmed delivered boundary. This never uses a
    /// reset transport position or wall clock. Repeated finish preserves notes.
    pub fn finish(&mut self, clock: MidiCaptureClock) -> Result<u64, &'static str> {
        let result = self.0.finish_inner(clock);
        if result.is_err() {
            self.0.faulted = true;
        }
        result
    }
    /// Borrow captured spans without consuming them; only a successful commit
    /// acknowledgment authorizes the editor to retire this take.
    pub fn notes(&self) -> &[RecordedMidiNote] {
        &self.0.notes
    }
    /// Borrow currently held (not-yet-released) notes for live recording preview.
    /// Each note's `start_frame` is latency-compensated; callers render its live
    /// right edge at the current playhead frame (`>= start_frame`).
    pub fn held_notes(&self) -> impl Iterator<Item = RecordedMidiNote> + '_ {
        self.0.held.iter().map(|entry| entry.note)
    }
    /// Project held gates on the same compensated loop pass as delivery.
    /// Outside a loop, use the visible cursor. Stale observations cannot
    /// rewind the last confirmed event.
    pub fn held_notes_at(
        &self,
        cursor: u64,
        performance: Option<u64>,
    ) -> impl Iterator<Item = RecordedMidiNote> + '_ {
        self.0.held_notes_at(cursor, performance)
    }
    /// Take origin frame bound when capture armed.
    pub fn first_frame(&self) -> u64 {
        self.0.first
    }
    /// Borrow captured per-note expression index-aligned with `notes()`.
    pub fn note_expressions(&self) -> &[RecordedNoteExpression] {
        &self.0.expressions
    }
    /// Transfer the completed spans to immutable commit storage without
    /// cloning the per-note curves. Return the entire take on failure.
    pub fn finish_for_commit(
        mut self,
        clock: MidiCaptureClock,
    ) -> Result<super::CompletedMidiTake, (Self, &'static str)> {
        let stop_frame = match self.finish(clock) {
            Ok(frame) => frame,
            Err(reason) => return Err((self, reason)),
        };
        // Content order drives previews and validation. After a wrap, a
        // later author can precede an older one in that order.
        let author_order = if self.0.onset_order.is_sorted() {
            None
        } else {
            let mut indices = Vec::new();
            if indices.try_reserve_exact(self.0.onsets).is_err() {
                return Err((self, "could not reserve midi loop author order"));
            }
            indices.resize(self.0.onsets, u16::MAX);
            for (index, &onset) in self.0.onset_order.iter().enumerate() {
                indices[usize::from(onset)] = index as u16;
            }
            // Preroll can omit collapsed gates, leaving gaps in onset IDs.
            indices.retain(|&i| i != u16::MAX);
            Some(super::MidiAuthorOrder(indices))
        };
        let state = *self.0;
        let expressions = if state
            .expressions
            .iter()
            .all(RecordedNoteExpression::is_empty)
        {
            Vec::new()
        } else {
            state.expressions
        };
        Ok(super::CompletedMidiTake {
            stop_frame,
            notes: state.notes,
            author_order,
            expressions,
        })
    }
    /// Keep what an interrupted take delivered. The take ends at `clock`, the
    /// last delivered boundary, or after its last event when that is unknown or
    /// does not fit. Returns None when no note survives.
    pub fn salvage(mut self, clock: Option<MidiCaptureClock>) -> Option<super::CompletedMidiTake> {
        for clock in [clock, self.0.end_of_events()].into_iter().flatten() {
            self.0.faulted = false;
            match self.finish_for_commit(clock) {
                Ok(completed) => return (!completed.notes.is_empty()).then_some(completed),
                Err((take, _)) => self = take,
            }
        }
        None
    }
    pub fn complete(&self) -> bool {
        self.0.finished.is_some() && !self.0.faulted
    }
    pub fn interrupt(&mut self) {
        self.0.faulted = true;
    }
}

impl MidiTakeState {
    /// The raw delivery clock one frame after the last accepted event.
    fn end_of_events(&self) -> Option<MidiCaptureClock> {
        let performance_frame = self.previous?.2.checked_add(1)?;
        let (content_frame, loop_pass) = advance_midi_capture_clock(
            self.origin.content_frame,
            self.origin.loop_pass,
            performance_frame.checked_sub(self.origin.performance_frame)?,
            self.loop_region,
        )?;
        Some(MidiCaptureClock {
            content_frame,
            performance_frame,
            loop_pass,
        })
    }
    fn position_at(&self, performance_frame: u64) -> Result<(u64, u64), &'static str> {
        let elapsed = performance_frame
            .checked_sub(self.origin.performance_frame)
            .ok_or("midi take performance clock moved backwards")?;
        let (raw_frame, raw_pass) = advance_midi_capture_clock(
            self.origin.content_frame,
            self.origin.loop_pass,
            elapsed,
            self.loop_region,
        )
        .ok_or("midi take delivery clock is invalid")?;
        compensate_midi_capture_frame(
            raw_frame,
            raw_pass,
            self.latency_frames,
            self.first,
            self.loop_region,
        )
        .ok_or("midi take delivery clock is invalid")
    }

    fn can_clamp_preroll(&self, frame: u64, pass: u64) -> bool {
        self.latency_frames != 0 && frame == self.first && (self.loop_region.is_none() || pass == 0)
    }

    fn push_inner(&mut self, event: AcceptedMidiNote, frame: u64) -> Result<(), &'static str> {
        let (expected_frame, expected_pass) = self.position_at(event.performance_frame)?;
        if expected_frame != frame
            || (self.loop_region.is_none() && (frame < self.first || frame >= self.end))
            || self
                .previous
                .is_some_and(|(prev_pass, prev_frame, prev_perf)| {
                    (expected_pass, frame) < (prev_pass, prev_frame)
                        || event.performance_frame < prev_perf
                })
        {
            return Err("midi take delivery clock is invalid");
        }
        let channel = match event.source {
            MidiCaptureSource::Computer {
                key, press_token, ..
            } if key < 17 && press_token != 0 => 0,
            MidiCaptureSource::Hardware { channel, .. } if channel < 16 => channel,
            _ => return Err("midi take input identity is invalid"),
        };
        if event.occurrence_id == 0 {
            return Err("midi take note identity is invalid");
        }
        let held = self
            .held
            .iter()
            .position(|held| held.source == event.source && held.occurrence == event.occurrence_id);
        // Wrapped holds close at the previous pass end. Later controller
        // events cannot contribute to that gate, even at the same cursor.
        let expression_owner =
            held.filter(|&i| self.held[i].start_pass == expected_pass && frame < self.end);
        match event.event {
            MidiCaptureEvent::On { pitch, velocity } => {
                if frame < self.first || frame >= self.end {
                    self.previous = Some((expected_pass, frame, event.performance_frame));
                    return Ok(());
                }
                if pitch > 127 || !(1..=127).contains(&velocity) || held.is_some() {
                    return Err("midi take onset is invalid or repeated");
                }
                if self.onsets == MAX_MIDI_TAKE_NOTES || self.held.len() == MAX_HELD {
                    return Err("midi take capacity reached");
                }
                // On the initial frame, only preroll maps the next delivery
                // tick onto the same audible frame and pass.
                let clamped_onset = self.can_clamp_preroll(frame, expected_pass)
                    && event
                        .performance_frame
                        .checked_add(1)
                        .is_some_and(|next| self.position_at(next) == Ok((frame, expected_pass)));
                self.held.push(Held {
                    onset: self.onsets as u16,
                    clamped_onset,
                    source: event.source,
                    occurrence: event.occurrence_id,
                    start_pass: expected_pass,
                    note: RecordedMidiNote {
                        start_frame: frame,
                        end_frame: frame,
                        pitch,
                        channel,
                        velocity,
                    },
                    current_expression: hex_project::NoteExpression::default(),
                    expression_points: Vec::new(),
                });
                self.onsets += 1;
            }
            MidiCaptureEvent::Off => {
                // Releases of voices already held before Arm are audible but are
                // deliberately absent from this take's onset set.
                if let Some(index) = held {
                    let wrapped_hold = self
                        .loop_region
                        .filter(|_| expected_pass > self.held[index].start_pass)
                        .map(|(_, loop_end)| loop_end.min(self.end));
                    let mut close_frame = wrapped_hold.unwrap_or_else(|| frame.min(self.end));
                    let start = self.held[index].note.start_frame;
                    if close_frame < start {
                        return Err("midi take release precedes its onset");
                    }
                    // A matched onset and release can share a delivery frame.
                    // Accepted onsets are strictly inside the take and pass,
                    // so a one-frame gate fits. Keep omitting pairs collapsed
                    // onto the first frame by preroll compensation.
                    if close_frame == start && !self.held[index].clamped_onset {
                        close_frame += 1;
                    }
                    let held = self.held.swap_remove(index);
                    self.close_gate(held, close_frame);
                }
            }
            MidiCaptureEvent::PitchBend { cents } => {
                if !matches!(event.source, MidiCaptureSource::Hardware { .. })
                    || !(hex_project::MIN_NOTE_PITCH_OFFSET_CENTS
                        ..=hex_project::MAX_NOTE_PITCH_OFFSET_CENTS)
                        .contains(&cents)
                {
                    return Err("midi take per-note pitch bend is invalid");
                }
                if let Some(index) = expression_owner {
                    let entry = &mut self.held[index];
                    entry.current_expression.pitch_offset_cents = cents;
                    push_expression_sample(entry, frame)?;
                }
            }
            MidiCaptureEvent::Timbre { value } => {
                if !matches!(event.source, MidiCaptureSource::Hardware { .. }) || value > 127 {
                    return Err("midi take per-note timbre is invalid");
                }
                if let Some(index) = expression_owner {
                    let entry = &mut self.held[index];
                    entry.current_expression.timbre = value;
                    push_expression_sample(entry, frame)?;
                }
            }
            MidiCaptureEvent::Pressure { value } => {
                if !matches!(event.source, MidiCaptureSource::Hardware { .. }) || value > 127 {
                    return Err("midi take per-note pressure is invalid");
                }
                if let Some(index) = expression_owner {
                    let entry = &mut self.held[index];
                    entry.current_expression.pressure = value;
                    push_expression_sample(entry, frame)?;
                }
            }
        }
        self.previous = Some((expected_pass, frame, event.performance_frame));
        Ok(())
    }
    fn finish_inner(&mut self, clock: MidiCaptureClock) -> Result<u64, &'static str> {
        if self.faulted {
            return Err("interrupted midi take must be retained or discarded");
        }
        if let Some(frame) = self.finished {
            return Ok(frame);
        }
        let elapsed = clock
            .performance_frame
            .checked_sub(self.origin.performance_frame)
            .ok_or("midi take end clock moved backwards")?;
        let Some((expected_raw, expected_raw_pass)) = advance_midi_capture_clock(
            self.origin.content_frame,
            self.origin.loop_pass,
            elapsed,
            self.loop_region,
        ) else {
            return Err("midi take end is not a delivered boundary");
        };
        if expected_raw != clock.content_frame
            || expected_raw_pass != clock.loop_pass
            || (self.loop_region.is_none()
                && clock.content_frame > self.end.saturating_add(self.latency_frames))
        {
            return Err("midi take end is not a delivered boundary");
        }
        let Some((compensated_end, final_pass)) = compensate_midi_capture_frame(
            clock.content_frame,
            clock.loop_pass,
            self.latency_frames,
            self.first,
            self.loop_region,
        ) else {
            return Err("midi take end is not a delivered boundary");
        };
        // Compare delivery cursors before limiting note gates to the clip.
        if self
            .previous
            .is_some_and(|(prev_pass, prev_frame, prev_perf)| {
                (final_pass, compensated_end) < (prev_pass, prev_frame)
                    || ((final_pass, compensated_end) == (prev_pass, prev_frame)
                        && !self.can_clamp_preroll(prev_frame, prev_pass))
                    || clock.performance_frame <= prev_perf
            })
        {
            return Err("midi take end is not a delivered boundary");
        }
        let corrected_end = compensated_end.clamp(self.first, self.end);
        // Arm and stop may each lag the raw transport by a loop pass.
        // Only a wrap in the audible clock requires the earlier pass end.
        let stop_frame = if let Some((_, loop_end)) = self.loop_region {
            let (_, first_pass) = self.position_at(self.origin.performance_frame)?;
            if final_pass > first_pass {
                corrected_end.max(loop_end.min(self.end))
            } else {
                corrected_end
            }
        } else {
            corrected_end
        };
        for held in std::mem::take(&mut self.held) {
            let end_frame = self
                .loop_region
                .filter(|_| final_pass > held.start_pass)
                .map_or(corrected_end, |(_, loop_end)| loop_end.min(self.end));
            self.close_gate(held, end_frame);
        }
        order_take(
            &mut self.notes,
            &mut self.expressions,
            &mut self.onset_order,
        )?;
        self.finished = Some(stop_frame);
        Ok(stop_frame)
    }
    /// Publish a complete row to the three preallocated, index-aligned buffers.
    fn close_gate(&mut self, held: Held, end_frame: u64) {
        let mut note = held.note;
        if end_frame <= note.start_frame {
            return;
        }
        note.end_frame = end_frame;
        let expression =
            finalize_held_expression(note.start_frame, end_frame, held.expression_points);
        self.notes.push(note);
        self.expressions.push(expression);
        self.onset_order.push(held.onset);
    }

    fn held_notes_at(
        &self,
        cursor: u64,
        performance: Option<u64>,
    ) -> impl Iterator<Item = RecordedMidiNote> + '_ {
        let position = self.loop_region.and_then(|_| {
            let observed = performance
                .filter(|&perf| self.previous.is_none_or(|(_, _, last)| perf >= last))
                .and_then(|perf| self.position_at(perf).ok());
            observed.or_else(|| {
                self.previous
                    .map(|(pass, frame, _)| (cursor.max(frame), pass))
            })
        });
        self.held.iter().map(move |entry| {
            let end = match (self.loop_region, position) {
                (Some((_, end)), Some((_, pass))) if pass > entry.start_pass => end,
                (_, Some((frame, _))) => frame,
                _ => cursor,
            };
            RecordedMidiNote {
                end_frame: end
                    .min(self.end)
                    .max(entry.note.start_frame.saturating_add(1)),
                ..entry.note
            }
        })
    }
}

/// Preserve onset order at equal starts while keeping each expression
/// attached to its note. Ordered takes need no additional storage.
fn order_take(
    notes: &mut [RecordedMidiNote],
    expressions: &mut [RecordedNoteExpression],
    onsets: &mut [u16],
) -> Result<(), &'static str> {
    debug_assert_eq!(notes.len(), expressions.len());
    debug_assert_eq!(notes.len(), onsets.len());
    let keys = notes
        .iter()
        .zip(onsets.iter())
        .map(|(n, &onset)| (n.start_frame, onset));
    if keys.clone().is_sorted() {
        return Ok(());
    }
    let mut order = Vec::new();
    order
        .try_reserve_exact(notes.len())
        .map_err(|_| "could not reserve midi take ordering")?;
    order.extend(
        keys.enumerate()
            .map(|(i, (frame, onset))| (frame, onset, i as u16)),
    );
    order.sort_unstable();
    // Each destination points to its original source. Rotate all three slices
    // along a cycle, marking each completed destination as fixed.
    for start in 0..order.len() {
        let mut dest = start;
        while usize::from(order[dest].2) != start {
            let src = usize::from(order[dest].2);
            notes.swap(dest, src);
            expressions.swap(dest, src);
            onsets.swap(dest, src);
            order[dest].2 = dest as u16;
            dest = src;
        }
        order[dest].2 = dest as u16;
    }
    Ok(())
}

fn push_expression_sample(held: &mut Held, sample_frame: u64) -> Result<(), &'static str> {
    let sample = RecordedExpressionSample {
        frame: sample_frame,
        pitch_offset_cents: held.current_expression.pitch_offset_cents,
        timbre: held.current_expression.timbre,
        pressure: held.current_expression.pressure,
    };
    if let Some(last) = held.expression_points.last_mut() {
        if sample_frame < last.frame {
            return Err("midi take expression timestamp moved backwards");
        }
        if sample_frame == last.frame {
            *last = sample;
            return Ok(());
        }
    }
    crate::capture_history::compact_expression_plateau(
        &mut held.expression_points,
        RecordedExpressionSample::expression,
    );
    if held.expression_points.len() >= hex_project::MAX_NOTE_EXPRESSION_POINTS {
        return Err("midi take expression point limit reached");
    }
    held.expression_points
        .try_reserve(1)
        .map_err(|_| "could not reserve midi take expression sample")?;
    held.expression_points.push(sample);
    Ok(())
}

fn finalize_held_expression(
    start_frame: u64,
    end_frame: u64,
    mut points: Vec<RecordedExpressionSample>,
) -> RecordedNoteExpression {
    points.retain(|p| p.frame >= start_frame && p.frame <= end_frame);
    let initial = points
        .first()
        .filter(|p| p.frame == start_frame)
        .map(RecordedExpressionSample::expression)
        .unwrap_or_default();
    RecordedNoteExpression { initial, points }
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn ordered_notes_and_expression_match_a_stable_paired_sort() {
        for size in [0, 1, 9, MAX_MIDI_TAKE_NOTES] {
            let mut notes = vec![];
            let mut expressions = vec![];
            for i in 0..size {
                let start_frame = (i * 1901 % 127) as u64;
                notes.push(RecordedMidiNote {
                    start_frame,
                    end_frame: start_frame + i as u64 + 1,
                    pitch: 60,
                    channel: 0,
                    velocity: 90,
                });
                expressions.push(RecordedNoteExpression {
                    initial: hex_project::NoteExpression {
                        pressure: (i % 128) as u8,
                        ..Default::default()
                    },
                    points: vec![],
                });
            }
            let mut expected: Vec<_> = notes
                .iter()
                .copied()
                .zip(expressions.iter().cloned())
                .collect();
            expected.sort_by_key(|(note, _)| note.start_frame);
            let mut onsets: Vec<_> = (0..size as u16).collect();
            for _ in 0..2 {
                order_take(&mut notes, &mut expressions, &mut onsets).unwrap();
                assert!(
                    notes
                        .iter()
                        .zip(&expressions)
                        .eq(expected.iter().map(|(n, e)| (n, e)))
                );
            }
        }
    }

    fn hardware_origin() -> (MidiCaptureSource, MidiCaptureClock) {
        let input = hex_live_input::ComputerKeyboardInput::default()
            .with_live_notes()
            .unwrap()
            .with_recording_support()
            .unwrap();
        let source = MidiCaptureSource::Hardware {
            activation: input
                .live_notes()
                .unwrap()
                .current_activation_on_control()
                .unwrap(),
            channel: 2,
        };
        let origin = MidiCaptureClock {
            content_frame: 0,
            performance_frame: 0,
            loop_pass: 0,
        };
        (source, origin)
    }

    #[test]
    fn arm_and_stop_straddling_latency_use_the_same_audible_pass_clock() {
        let (source, origin) = hardware_origin();
        // The raw cursor wraps before stop in the first case. In the
        // second it wrapped before arm, but the audible cursor wraps later.
        for (arm, pass, onset, frame, elapsed, expected) in
            [(0, 0, 90, 80, 105, 95), (5, 1, 0, 95, 15, 100)]
        {
            let origin = MidiCaptureClock {
                content_frame: arm,
                loop_pass: pass,
                ..origin
            };
            let mut take =
                MidiTake::new_with_latency_and_loop(0, 100, origin, 10, Some((0, 100))).unwrap();
            take.push(
                AcceptedMidiNote {
                    source,
                    occurrence_id: 1,
                    performance_frame: onset,
                    event: MidiCaptureEvent::On {
                        pitch: 60,
                        velocity: 99,
                    },
                },
                frame,
            )
            .unwrap();
            let stop = MidiCaptureClock {
                content_frame: (arm + elapsed) % 100,
                performance_frame: elapsed,
                loop_pass: 1,
            };
            assert_eq!(take.finish(stop), Ok(expected));
            assert_eq!(take.notes()[0].end_frame, expected);
        }
    }

    #[test]
    fn compensated_downbeat_ties_survive_on_the_initial_and_later_passes() {
        let (source, origin) = hardware_origin();
        let mut take =
            MidiTake::new_with_latency_and_loop(0, 100, origin, 10, Some((0, 100))).unwrap();
        for (occurrence_id, start, end) in [(1, 5, 5), (2, 9, 10), (3, 10, 10), (4, 110, 110)] {
            for event in [
                MidiCaptureEvent::On {
                    pitch: 60 + occurrence_id as u8,
                    velocity: 100,
                },
                MidiCaptureEvent::Off,
            ] {
                take.push(
                    AcceptedMidiNote {
                        source,
                        occurrence_id,
                        performance_frame: if matches!(event, MidiCaptureEvent::Off) {
                            end
                        } else {
                            start
                        },
                        event,
                    },
                    0,
                )
                .unwrap();
            }
        }
        let stop = MidiCaptureClock {
            content_frame: 11,
            performance_frame: 111,
            loop_pass: 1,
        };
        assert_eq!(take.finish(stop), Ok(100));
        assert_eq!(take.notes().len(), 2);
        for (note, pitch) in take.notes().iter().zip([63, 64]) {
            assert_eq!(note.pitch, pitch);
            assert_eq!((note.start_frame, note.end_frame), (0, 1));
        }
    }

    #[test]
    fn loop_retrigger_keeps_priority_when_the_older_gate_closes_last() {
        let (source, origin) = hardware_origin();
        let mut take =
            MidiTake::new_with_latency_and_loop(0, 100, origin, 0, Some((0, 100))).unwrap();
        for (occurrence_id, performance_frame, event) in [
            (
                1,
                10,
                MidiCaptureEvent::On {
                    pitch: 60,
                    velocity: 80,
                },
            ),
            (
                2,
                110,
                MidiCaptureEvent::On {
                    pitch: 60,
                    velocity: 100,
                },
            ),
            (2, 110, MidiCaptureEvent::Pressure { value: 50 }),
            (2, 120, MidiCaptureEvent::Off),
        ] {
            take.push(
                AcceptedMidiNote {
                    source,
                    occurrence_id,
                    performance_frame,
                    event,
                },
                performance_frame % 100,
            )
            .unwrap();
        }
        let payload = take
            .finish_for_commit(MidiCaptureClock {
                content_frame: 30,
                performance_frame: 130,
                loop_pass: 1,
            })
            .ok()
            .unwrap();
        assert_eq!(payload.notes.len(), 2);
        assert_eq!(payload.notes[0].end_frame, 100);
        assert_eq!(payload.notes[1].end_frame, 20);
        assert_eq!(payload.notes[1].velocity, 100);
        assert_eq!(payload.expressions[1].initial.pressure, 50);
    }

    #[test]
    fn late_delivery_cannot_invalidate_an_already_finished_take() {
        let (source, origin) = hardware_origin();
        let mut take = MidiTake::new(0, 100, origin).unwrap();
        let event = AcceptedMidiNote {
            source,
            occurrence_id: 1,
            performance_frame: 10,
            event: MidiCaptureEvent::On {
                pitch: 60,
                velocity: 100,
            },
        };
        take.push(event, 10).unwrap();
        let stop = MidiCaptureClock {
            content_frame: 50,
            performance_frame: 50,
            ..origin
        };
        assert_eq!(take.finish(stop), Ok(50));
        let late = AcceptedMidiNote {
            performance_frame: 60,
            event: MidiCaptureEvent::Off,
            ..event
        };
        assert!(take.push(late, 60).is_err());
        assert!(take.complete());
        assert_eq!(take.finish(stop), Ok(50));
        let committed = take
            .finish_for_commit(stop)
            .map_err(|(_, reason)| reason)
            .unwrap();
        assert_eq!(committed.notes.len(), 1);
        assert_eq!(committed.notes[0].end_frame, 50);
    }

    #[test]
    fn tied_release_on_the_final_frame_keeps_the_take_and_expression() {
        let (source, origin) = hardware_origin();
        let mut take = MidiTake::new(0, 100, origin).unwrap();
        let mut push = |occurrence_id, frame, event| {
            take.push(
                AcceptedMidiNote {
                    source,
                    occurrence_id,
                    performance_frame: frame,
                    event,
                },
                frame,
            )
            .unwrap()
        };
        push(
            1,
            5,
            MidiCaptureEvent::On {
                pitch: 60,
                velocity: 99,
            },
        );
        push(1, 40, MidiCaptureEvent::Off);
        push(
            2,
            99,
            MidiCaptureEvent::On {
                pitch: 62,
                velocity: 88,
            },
        );
        push(2, 99, MidiCaptureEvent::Pressure { value: 76 });
        push(2, 99, MidiCaptureEvent::Off);
        let stop = MidiCaptureClock {
            content_frame: 100,
            performance_frame: 100,
            ..origin
        };
        assert_eq!(take.finish(stop).unwrap(), 100);
        let notes = take.notes();
        assert_eq!(notes.len(), 2);
        assert_eq!((notes[0].start_frame, notes[0].end_frame), (5, 40));
        assert_eq!((notes[1].start_frame, notes[1].end_frame), (99, 100));
        assert_eq!(take.note_expressions()[1].initial.pressure, 76);
    }

    #[test]
    fn repeated_pressure_retains_both_plateau_ends_and_simultaneous_changes() {
        let (source, origin) = hardware_origin();
        let mut take = MidiTake::new(0, 1000, origin).unwrap();
        let mut push = |time, event| {
            take.push(
                AcceptedMidiNote {
                    source,
                    occurrence_id: 1,
                    performance_frame: time,
                    event,
                },
                time,
            )
            .unwrap()
        };
        push(
            0,
            MidiCaptureEvent::On {
                pitch: 60,
                velocity: 100,
            },
        );
        for time in 0..=500 {
            push(time, MidiCaptureEvent::Pressure { value: 80 });
        }
        push(500, MidiCaptureEvent::Timbre { value: 42 });
        push(600, MidiCaptureEvent::Off);
        let expr = &take.note_expressions()[0];
        assert_eq!(expr.initial.pressure, 80);
        assert_eq!(
            expr.points
                .iter()
                .map(|p| (p.frame, p.timbre))
                .collect::<Vec<_>>(),
            [(0, 0), (499, 0), (500, 42)]
        );
    }

    #[test]
    fn stop_after_clip_end_checks_the_unclipped_delivery_cursor() {
        let (source, origin) = hardware_origin();
        for stop in [1200, 1201] {
            let mut take =
                MidiTake::new_with_latency_and_loop(0, 1000, origin, 0, Some((0, 2000))).unwrap();
            for (time, event) in [
                (
                    800,
                    MidiCaptureEvent::On {
                        pitch: 60,
                        velocity: 100,
                    },
                ),
                (1200, MidiCaptureEvent::Off),
            ] {
                take.push(
                    AcceptedMidiNote {
                        source,
                        occurrence_id: 1,
                        performance_frame: time,
                        event,
                    },
                    time,
                )
                .unwrap();
            }
            let end = take.finish(MidiCaptureClock {
                content_frame: stop,
                performance_frame: stop,
                loop_pass: 0,
            });
            if stop == 1200 {
                assert!(end.is_err());
                let (retained, _) = take.finish_for_commit(origin).err().unwrap();
                assert_eq!(retained.notes().len(), 1);
            } else {
                assert_eq!(end.unwrap(), 1000);
                assert_eq!(take.notes()[0].end_frame, 1000);
                assert!(take.complete());
                let payload = take.finish_for_commit(origin).ok().unwrap();
                assert_eq!(payload.notes.len(), 1);
                assert!(payload.expressions.is_empty());
            }
        }
    }

    #[test]
    fn later_bends_stay_late_and_a_wrapped_gate_ignores_the_next_pass() {
        let (source, origin) = hardware_origin();
        let mut take =
            MidiTake::new_with_latency_and_loop(0, 1000, origin, 0, Some((0, 1000))).unwrap();
        for (time, event) in [
            (
                800,
                MidiCaptureEvent::On {
                    pitch: 60,
                    velocity: 100,
                },
            ),
            (900, MidiCaptureEvent::PitchBend { cents: 300 }),
            (1100, MidiCaptureEvent::Pressure { value: 80 }),
            (1200, MidiCaptureEvent::Off),
        ] {
            take.push(
                AcceptedMidiNote {
                    source,
                    occurrence_id: 1,
                    performance_frame: time,
                    event,
                },
                time % 1000,
            )
            .unwrap();
        }
        take.finish(MidiCaptureClock {
            content_frame: 201,
            performance_frame: 1201,
            loop_pass: 1,
        })
        .unwrap();
        assert_eq!(take.notes()[0].end_frame, 1000);
        let expr = &take.note_expressions()[0];
        assert!(expr.initial.is_default());
        assert_eq!(expr.points.len(), 1);
        assert_eq!(expr.points[0].frame, 900);
        assert_eq!(expr.points[0].pitch_offset_cents, 300);
        let curve = expr.points.as_ptr();
        let expressions = take.finish_for_commit(origin).ok().unwrap().expressions;
        let shared: std::sync::Arc<[RecordedNoteExpression]> = expressions.into();
        assert_eq!(curve, shared[0].points.as_ptr());
    }

    #[test]
    fn held_notes_exposes_live_notes_before_release_and_moves_to_notes_on_release() {
        let input = hex_live_input::ComputerKeyboardInput::with_output_activation(
            std::sync::Arc::new(Default::default()),
        )
        .unwrap()
        .with_recording_support()
        .unwrap();
        let source = MidiCaptureSource::Computer {
            activation: input.begin_ordered_keys_on_control().unwrap(),
            key: 0,
            press_token: 1,
        };
        let origin = MidiCaptureClock {
            content_frame: 4_800,
            performance_frame: 100,
            loop_pass: 0,
        };
        let mut take = MidiTake::new(4_800, 96_000, origin).unwrap();
        assert_eq!(take.first_frame(), 4_800);
        assert_eq!(take.held_notes().count(), 0);

        take.push(
            AcceptedMidiNote {
                source,
                occurrence_id: 1,
                performance_frame: 100 + 240,
                event: MidiCaptureEvent::On {
                    pitch: 60,
                    velocity: 100,
                },
            },
            4_800 + 240,
        )
        .unwrap();

        let held: Vec<_> = take.held_notes().collect();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].pitch, 60);
        assert_eq!(held[0].start_frame, 4_800 + 240);
        assert!(take.notes().is_empty());

        take.push(
            AcceptedMidiNote {
                source,
                occurrence_id: 1,
                performance_frame: 100 + 1_240,
                event: MidiCaptureEvent::Off,
            },
            4_800 + 1_240,
        )
        .unwrap();

        assert_eq!(take.held_notes().count(), 0);
        assert_eq!(take.notes().len(), 1);
        assert_eq!(take.notes()[0].pitch, 60);
        assert_eq!(take.notes()[0].start_frame, 4_800 + 240);
        assert_eq!(take.notes()[0].end_frame, 4_800 + 1_240);
    }
}
