//! A callback-owned index of confirmed MIDI events. Allocate and retire on
//! control. A speculative render borrows an immutable window on the index.
//! Playback in a different block partition never consumes or rewinds a cursor.
use super::{AcceptedMidiNote, MidiCaptureEvent, MidiCaptureSource};
use crate::{Invalid, SessionClockAnchor};
use hex_project::{
    BeatTime, MAX_NOTE_EXPRESSION_POINTS, NoteExpression, NoteExpressionPoint, ResolvedInputGrid,
    TempoMap,
};
use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

mod overdub;
pub use overdub::{MAX_PASSES, OverdubLoop};
/// The exact saved clip and launch whose source a recording may update.
pub type OverdubTarget = (hex_project::ClipId, crate::SessionMidiOrigin);

/// Upper bound for concurrent replay gates. The active instrument can have
/// a lower capacity, and physical keys also use native instrument voices.
pub const MAX_REPLAY_VOICES: usize = crate::live_keyboard_runtime::VOICES;

/// A sticky warning about replay demand, independent of capture admission.
/// A render can be retried, so this never counts speculative attempts as notes.
#[derive(Clone, Default)]
pub struct VoicePressure(Arc<AtomicBool>);
impl VoicePressure {
    pub fn exceeded(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// The capture contract permits 16,384 onsets and 320 concurrently held gates.
pub const MAX_GATES: usize = 16_384;
const MAX_HELD: usize = 320;
const CAPACITY: Invalid = Invalid("console midi replay capacity reached");
const CLOCK: Invalid = Invalid("console midi replay clock is invalid");

struct Held {
    source: MidiCaptureSource,
    occurrence: u64,
    index: usize,
    clamped: bool,
}
struct Note {
    frame: u64,
    raw: u64,
    snapped: u64,
    duration: Option<u64>,
    pitch: u8,
    velocity: u8,
    channel: u8,
    point_count: usize,
}

/// One recording. The input grid and clock are captured at preparation and
/// cannot be affected by an edit between the last note and the first repeat.
pub struct Replay {
    overdub: Option<overdub::Index>,
    pressure: VoicePressure,
    tempo: TempoMap,
    minimum_gate: u64,
    anchor: Option<SessionClockAnchor>,
    grid: ResolvedInputGrid,
    notes: Vec<Note>,
    held: Vec<Held>,
    points: Box<[[NoteExpressionPoint; MAX_NOTE_EXPRESSION_POINTS]]>,
    previous: Option<(u64, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gate<'a> {
    /// Index in this recording only. The instrument allocates its own voice.
    pub index: usize,
    /// Half-open offsets from the loop start, in raw musical beats.
    pub start: u64,
    pub end: u64,
    pub pitch: u8,
    pub velocity: u8,
    pub channel: u8,
    /// Offsets are relative to the onset, and retain simultaneous controllers.
    pub points: &'a [NoteExpressionPoint],
}

#[derive(Clone, Copy)]
pub struct Window<'a> {
    replay: &'a Replay,
    first_gate: usize,
    past_last_gate: usize,
    start: u64,
    last: u64,
    end: u64,
    edge: u64,
}

/// A single, immutable scheduling decision borrowed by a render attempt.
/// Times are absolute performance positions. A queued Stop may cut a repeat.
#[derive(Clone, Copy)]
pub struct Scheduled<'a> {
    pub serial: u64,
    pub replay: &'a Replay,
    pub start_beat: u64,
    pub launch_frame: u64,
    pub launch_beat: u64,
    pub stop_frame: u64,
}

impl<'a> Scheduled<'a> {
    pub fn window(self) -> Result<Window<'a>, Invalid> {
        self.window_at(self.launch_frame)
    }

    /// The first attack that can reach a paired print after its cut. Use the
    /// quantized gate and the destination tempo, just as the first replay does.
    pub fn first_attack_frame(self) -> Result<Option<u64>, Invalid> {
        let Some(gate) = self.window()?.attacks(0..self.period()?).next() else {
            return Ok(None);
        };
        let beat = self.launch_beat.checked_add(gate.start).ok_or(CLOCK)?;
        let frame = self.replay.frame(beat)?;
        Ok((frame < self.stop_frame).then_some(frame))
    }
}

impl Replay {
    /// Clone this handle during preparation, before transferring the tape.
    pub fn voice_pressure(&self) -> VoicePressure {
        self.pressure.clone()
    }

    pub(crate) fn report_voice_pressure(&self) {
        self.pressure.0.store(true, Ordering::Release);
    }
    /// Reserve one fixed slice per note, so simultaneous MPE gestures never
    /// compete for a queue slot needed by an unrelated release.
    pub fn prepare(
        tempo: TempoMap,
        anchor: Option<SessionClockAnchor>,
        grid: ResolvedInputGrid,
    ) -> Result<Self, Invalid> {
        let mut notes = Vec::new();
        notes.try_reserve_exact(MAX_GATES).map_err(|_| CAPACITY)?;
        let mut held = Vec::new();
        held.try_reserve_exact(MAX_HELD).map_err(|_| CAPACITY)?;
        let mut points = Vec::new();
        points.try_reserve_exact(MAX_GATES).map_err(|_| CAPACITY)?;
        points.resize(
            MAX_GATES,
            [NoteExpressionPoint {
                offset: BeatTime::ZERO,
                pitch_offset_cents: 0,
                timbre: 0,
                pressure: 0,
            }; MAX_NOTE_EXPRESSION_POINTS],
        );
        Ok(Self {
            overdub: None,
            pressure: VoicePressure::default(),
            minimum_gate: crate::midi_template::minimum_recorded_gate(&tempo)?,
            tempo,
            anchor,
            grid,
            notes,
            held,
            points: points.into_boxed_slice(),
            previous: None,
        })
    }

    fn beat(&self, frame: u64) -> Result<u64, Invalid> {
        let raw = self.tempo.frame_to_beat(frame).map_err(|_| CLOCK)?.raw();
        let Some(a) = self.anchor else { return Ok(raw) };
        u64::try_from(i128::from(raw) + i128::from(a.old_beat.raw()) - i128::from(a.new_beat.raw()))
            .map_err(|_| CLOCK)
    }

    fn frame(&self, raw: u64) -> Result<u64, Invalid> {
        let base = match self.anchor {
            None => raw,
            Some(a) => u64::try_from(
                i128::from(raw) + i128::from(a.new_beat.raw()) - i128::from(a.old_beat.raw()),
            )
            .map_err(|_| CLOCK)?,
        };
        self.tempo
            .beat_to_frame(BeatTime::from_raw(base))
            .map_err(|_| CLOCK)
    }

    /// Append the same delivered and compensated event forwarded to the editor.
    /// The caller identifies a preroll onset clamped to the first audible frame.
    /// At most MAX_HELD active identities are searched, regardless of take length.
    pub fn record(
        &mut self,
        accepted: AcceptedMidiNote,
        frame: u64,
        clamped: bool,
    ) -> Result<(), Invalid> {
        let AcceptedMidiNote {
            source,
            occurrence_id,
            performance_frame,
            event,
        } = accepted;
        if occurrence_id == 0
            || self
                .previous
                .is_some_and(|(perf, content)| performance_frame < perf || frame < content)
        {
            return Err(CLOCK);
        }
        let channel = match source {
            MidiCaptureSource::Computer {
                key, press_token, ..
            } if key < 17 && press_token != 0 => 0,
            MidiCaptureSource::Hardware { channel, .. } if channel < 16 => channel,
            _ => return Err(Invalid("invalid console midi input identity")),
        };
        let held = self
            .held
            .iter()
            .position(|gate| gate.source == source && gate.occurrence == occurrence_id);
        let raw = self.beat(frame)?;
        match event {
            MidiCaptureEvent::On { pitch, velocity } => {
                if held.is_some() || pitch > 127 || !(1..=127).contains(&velocity) {
                    return Err(Invalid("invalid or repeated console midi onset"));
                }
                if self.notes.len() == MAX_GATES || self.held.len() == MAX_HELD {
                    return Err(CAPACITY);
                }
                let (raw, snapped) = if let Some(index) = &self.overdub {
                    index.onset(self, frame, raw)?
                } else {
                    let snapped = self
                        .grid
                        .snap_beat(&self.tempo, BeatTime::from_raw(raw))
                        .map_err(|_| CLOCK)?
                        .raw();
                    if self.notes.last().is_some_and(|note| note.snapped > snapped) {
                        return Err(CLOCK);
                    }
                    (raw, snapped)
                };
                let note = Note {
                    frame,
                    raw,
                    snapped,
                    duration: None,
                    pitch,
                    velocity,
                    channel,
                    point_count: 0,
                };
                if let Some(layers) = &self.overdub {
                    let (end, edge) = layers.projection(self, &note, None)?;
                    if let Some(index) = &mut self.overdub {
                        index.insert(&self.notes, snapped);
                        index.coverage.append(pitch, snapped, end, edge);
                    }
                }
                self.held.push(Held {
                    source,
                    occurrence: occurrence_id,
                    index: self.notes.len(),
                    clamped,
                });
                self.notes.push(note);
            }
            MidiCaptureEvent::Off => {
                // Off for a pre-held or already released voice is not an edit.
                if let Some(i) = held {
                    let gate = &self.held[i];
                    let note = &self.notes[gate.index];
                    let end = if frame == note.frame && !gate.clamped {
                        self.beat(frame.checked_add(1).ok_or(CLOCK)?)?
                    } else {
                        raw
                    };
                    let end = if self.overdub.is_some() {
                        end.max(note.raw)
                    } else {
                        end
                    };
                    let duration = Some(end.checked_sub(note.raw).ok_or(CLOCK)?);
                    if let Some(layers) = &self.overdub {
                        let (end, _) = layers.projection(self, note, duration)?;
                        if let Some(index) = &mut self.overdub {
                            index.coverage.close(note.pitch, gate.index, end);
                        }
                    }
                    self.notes[gate.index].duration = duration;
                    self.held.swap_remove(i);
                }
            }
            event => {
                if !matches!(source, MidiCaptureSource::Hardware { .. }) {
                    return Err(Invalid(
                        "console per-note expression requires hardware input",
                    ));
                }
                if let Some(i) = held {
                    let index = self.held[i].index;
                    let raw = if self.overdub.is_some() {
                        raw.max(self.notes[index].raw)
                    } else {
                        raw
                    };
                    self.expression(index, raw, event)?;
                }
            }
        }
        self.previous = Some((performance_frame, frame));
        Ok(())
    }

    fn expression(
        &mut self,
        index: usize,
        raw: u64,
        event: MidiCaptureEvent,
    ) -> Result<(), Invalid> {
        let note = &mut self.notes[index];
        let row = &mut self.points[index];
        let offset = BeatTime::from_raw(raw.checked_sub(note.raw).ok_or(CLOCK)?);
        let prev = &row[..note.point_count];
        let value = |p: &NoteExpressionPoint| NoteExpression {
            pitch_offset_cents: p.pitch_offset_cents,
            timbre: p.timbre,
            pressure: p.pressure,
        };
        let mut state = prev.last().map(value).unwrap_or_default();
        match event {
            MidiCaptureEvent::PitchBend { cents } => state.pitch_offset_cents = cents,
            MidiCaptureEvent::Pressure { value } => state.pressure = value,
            MidiCaptureEvent::Timbre { value } => state.timbre = value,
            _ => return Err(Invalid("expected a per-note expression event")),
        }
        state
            .validate()
            .map_err(|_| Invalid("invalid console midi expression"))?;
        let mut n = note.point_count;
        // Match the editor's last-value-wins timestamp and plateau policy.
        if prev.last().is_some_and(|p| p.offset == offset) {
            n -= 1;
        } else if let [.., a, b, c] = prev
            && value(a) == value(b)
            && value(b) == value(c)
        {
            row[n - 2] = row[n - 1];
            n -= 1;
        }
        let point = row.get_mut(n).ok_or(CAPACITY)?;
        *point = NoteExpressionPoint {
            offset,
            pitch_offset_cents: state.pitch_offset_cents,
            pressure: state.pressure,
            timbre: state.timbre,
        };
        note.point_count = n + 1;
        Ok(())
    }

    /// A queued end can be withdrawn or moved. Never edit the original onsets
    /// or close a held note just because the renderer examined a candidate end.
    pub fn window(
        &self,
        start: BeatTime,
        end: BeatTime,
        end_frame: u64,
    ) -> Result<Window<'_>, Invalid> {
        let first = self.frame(start.raw())?;
        if self.overdub.is_some()
            || end <= start
            || self.frame(end.raw())? != end_frame
            || first >= end_frame
        {
            return Err(CLOCK);
        }
        let last = self
            .beat(end_frame.checked_sub(1).ok_or(CLOCK)?)?
            .min(end.raw().saturating_sub(self.minimum_gate))
            .max(start.raw());
        // Filter by compensated input time before snapping. A held key
        // belongs only to its attack cell, even across a rounded grid edge.
        // Leave indices absolute so active voices keep their identities.
        let first_gate = if self.notes.first().is_some_and(|n| n.frame < first) {
            self.notes.partition_point(|n| n.frame < first)
        } else {
            0
        };
        let past_last_gate = if self.notes.last().is_some_and(|n| n.frame >= end_frame) {
            self.notes.partition_point(|n| n.frame < end_frame)
        } else {
            self.notes.len()
        };
        Ok(Window {
            replay: self,
            first_gate,
            past_last_gate,
            start: start.raw(),
            last,
            end: end.raw(),
            edge: end_frame,
        })
    }
}

/// Include the confirmed start among input grid landmarks, even if a
/// shorter launch interval places it between two grid lines. Keep the
/// later landmark on a tie. With input quantization off, raw equals snapped.
pub fn cell_onset(raw: u64, snapped: u64, start: u64, latest: u64) -> u64 {
    if raw.saturating_sub(start) < raw.abs_diff(snapped) {
        start
    } else {
        snapped.min(latest).max(start)
    }
}

impl<'a> Window<'a> {
    fn onset(&self, note: &Note) -> u64 {
        cell_onset(note.raw, note.snapped, self.start, self.last) - self.start
    }
    pub fn gate(&self, index: usize) -> Option<Gate<'a>> {
        if let Some(layers) = &self.replay.overdub {
            return layers.gate(self.replay, index, self.edge, &mut 0);
        }
        if !(self.first_gate..self.past_last_gate).contains(&index) {
            return None;
        }
        let note = self.replay.notes.get(index)?;
        if note.raw >= self.end || note.duration == Some(0) {
            return None;
        }
        let start = self.onset(note);
        let end = self.end - self.start;
        let raw = note
            .duration
            .unwrap_or_else(|| self.end.saturating_sub(note.raw));
        // The loop can start at any tempo or sub-frame phase, even when
        // the input used the final sample of this cell.
        let duration = raw.min(self.end - note.raw).max(self.replay.minimum_gate);
        let end = end.min(start.saturating_add(duration));
        self.replay.gate_span(index, start, end)
    }

    /// Half-open beat lookup costs two binary searches plus the matching gates.
    /// Repeating a query has no effect on future reads or live keyboard input.
    pub fn attacks(self, range: Range<u64>) -> impl Iterator<Item = Gate<'a>> {
        let ordered = self.replay.overdub.as_ref().map(|o| o.order.as_slice());
        let index = move |n: usize| ordered.map_or(n, |ids| usize::from(ids[n]));
        let find = |at| match ordered {
            Some(ids) => ids.partition_point(|&id| {
                self.replay.notes[usize::from(id)]
                    .snapped
                    .clamp(self.start, self.last)
                    - self.start
                    < at
            }),
            None => {
                self.first_gate
                    + self.replay.notes[self.first_gate..self.past_last_gate]
                        .partition_point(|note| self.onset(note) < at)
            }
        };
        let mut shadows = [0u16; 128];
        (find(range.start)..find(range.end)).filter_map(move |n| {
            let id = index(n);
            if let Some(layers) = &self.replay.overdub {
                let key = usize::from(self.replay.notes[id].pitch);
                layers.gate(self.replay, id, self.edge, &mut shadows[key])
            } else {
                self.gate(id)
            }
        })
    }
}
impl Replay {
    fn gate_span(&self, index: usize, start: u64, end: u64) -> Option<Gate<'_>> {
        if end <= start {
            return None;
        }
        let note = self.notes.get(index)?;
        let points = &self.points[index][..note.point_count];
        let count = points.partition_point(|p| p.offset.raw() <= end - start);
        Some(Gate {
            index,
            start,
            end,
            pitch: note.pitch,
            velocity: note.velocity,
            channel: note.channel,
            points: &points[..count],
        })
    }
}
#[cfg(test)]
mod tests;
