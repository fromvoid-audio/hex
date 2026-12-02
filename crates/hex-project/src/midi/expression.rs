//! MIDI expression lane types, per-note MPE expression, and validation bounds.

use crate::{BeatTime, Invalid};

/// Maximum expression points across all CC/pitch-bend lanes in one MIDI source.
pub const MAX_MIDI_EXPRESSION_POINTS: usize = 4_096;
/// Maximum distinct CC/pitch-bend lanes in one MIDI source.
pub const MAX_MIDI_CC_LANES: usize = 16;
/// Maximum time-varying per-note expression points on one MIDI note.
pub const MAX_NOTE_EXPRESSION_POINTS: usize = 64;
/// Minimum per-note MPE pitch offset in cents (-48 semitones).
pub const MIN_NOTE_PITCH_OFFSET_CENTS: i16 = -4_800;
/// Maximum per-note MPE pitch offset in cents (+48 semitones).
pub const MAX_NOTE_PITCH_OFFSET_CENTS: i16 = 4_800;

/// Target controller or pitch-bend lane authored inside a MIDI clip source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MidiLaneKind {
    /// Standard MIDI 1.0 Control Change (`0..=127`, e.g. CC1 Mod Wheel, CC11 Expression, CC64 Sustain, CC74 Timbre).
    ControlChange(u8),
    /// Channel 14-bit Pitch Bend (`-8192..=8191`).
    PitchBend,
}

impl MidiLaneKind {
    pub fn validate(self) -> Result<(), Invalid> {
        match self {
            Self::ControlChange(cc) if cc > 127 => {
                Err(Invalid("midi cc lane number must be 0..127"))
            }
            _ => Ok(()),
        }
    }

    pub fn validate_value(self, value: i16) -> Result<(), Invalid> {
        match self {
            Self::ControlChange(_) if !(0..=127).contains(&value) => {
                Err(Invalid("midi cc value must be 0..127"))
            }
            Self::PitchBend if !(-8192..=8191).contains(&value) => {
                Err(Invalid("midi pitch bend value must be -8192..8191"))
            }
            _ => Ok(()),
        }
    }
}

/// One authored MIDI CC or Pitch Bend point in source-local beat coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiLanePoint {
    pub beat: BeatTime,
    pub channel: u8,
    pub value: i16,
}

/// One canonically sorted clip-local MIDI CC or Pitch Bend lane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiExpressionLane {
    pub kind: MidiLaneKind,
    pub points: Vec<MidiLanePoint>,
}

/// Static per-note MPE expression authored on a [`MidiNote`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoteExpression {
    /// Per-note pitch offset in cents (`-4800..=4800`, 0 = concert/unbent pitch).
    pub pitch_offset_cents: i16,
    /// Per-note timbre / slide (`0..=127`, CC74).
    pub timbre: u8,
    /// Per-note pressure / aftertouch (`0..=127`).
    pub pressure: u8,
}

impl NoteExpression {
    pub const fn is_default(self) -> bool {
        self.pitch_offset_cents == 0 && self.timbre == 0 && self.pressure == 0
    }

    pub fn validate(self) -> Result<(), Invalid> {
        if !(MIN_NOTE_PITCH_OFFSET_CENTS..=MAX_NOTE_PITCH_OFFSET_CENTS)
            .contains(&self.pitch_offset_cents)
        {
            return Err(Invalid(
                "note pitch offset must be within -4800..=4800 cents",
            ));
        }
        if self.timbre > 127 {
            return Err(Invalid("note timbre must be 0..127"));
        }
        if self.pressure > 127 {
            return Err(Invalid("note pressure must be 0..127"));
        }
        Ok(())
    }
}

/// Time-varying per-note MPE expression point at a note-relative beat offset (`0..=duration`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteExpressionPoint {
    pub offset: BeatTime,
    pub pitch_offset_cents: i16,
    pub timbre: u8,
    pub pressure: u8,
}

impl NoteExpressionPoint {
    pub fn validate(self, note_duration: BeatTime) -> Result<(), Invalid> {
        if self.offset > note_duration {
            return Err(Invalid(
                "note expression point offset exceeds note duration",
            ));
        }
        NoteExpression {
            pitch_offset_cents: self.pitch_offset_cents,
            timbre: self.timbre,
            pressure: self.pressure,
        }
        .validate()
    }
}

pub(crate) fn validate_lane_points(
    kind: MidiLaneKind,
    points: &[MidiLanePoint],
    source_length: BeatTime,
) -> Result<(), Invalid> {
    kind.validate()?;
    if points.len() > MAX_MIDI_EXPRESSION_POINTS {
        return Err(Invalid("midi expression lane exceeds point limit"));
    }
    let mut prev: Option<(u64, u8)> = None;
    for point in points {
        if point.channel > 15 {
            return Err(Invalid("midi expression channel must be 0..15"));
        }
        if point.beat >= source_length {
            return Err(Invalid("midi expression point exceeds clip source length"));
        }
        kind.validate_value(point.value)?;
        let key = (point.beat.raw(), point.channel);
        if let Some(previous) = prev
            && key <= previous
        {
            return Err(Invalid(
                "midi expression lane points must be strictly ordered by (beat, channel)",
            ));
        }
        prev = Some(key);
    }
    Ok(())
}

pub(crate) fn validate_expression_lanes(
    lanes: &[MidiExpressionLane],
    source_length: BeatTime,
) -> Result<(), Invalid> {
    if lanes.len() > MAX_MIDI_CC_LANES {
        return Err(Invalid("midi source exceeds expression lane limit"));
    }
    let mut total_points = 0usize;
    let mut prev_kind: Option<MidiLaneKind> = None;
    for lane in lanes {
        if lane.points.is_empty() {
            return Err(Invalid("midi expression lane must not be empty"));
        }
        if let Some(previous) = prev_kind
            && lane.kind <= previous
        {
            return Err(Invalid(
                "midi expression lanes must be unique and canonically ordered",
            ));
        }
        validate_lane_points(lane.kind, &lane.points, source_length)?;
        total_points = total_points
            .checked_add(lane.points.len())
            .filter(|&count| count <= MAX_MIDI_EXPRESSION_POINTS)
            .ok_or(Invalid("midi source exceeds total expression point limit"))?;
        prev_kind = Some(lane.kind);
    }
    Ok(())
}

pub(crate) fn validate_note_expression_points(
    points: &[NoteExpressionPoint],
    note_duration: BeatTime,
) -> Result<(), Invalid> {
    if points.len() > MAX_NOTE_EXPRESSION_POINTS {
        return Err(Invalid("note expression curve exceeds point limit"));
    }
    let mut prev_offset: Option<u64> = None;
    for point in points {
        point.validate(note_duration)?;
        let raw = point.offset.raw();
        if let Some(previous) = prev_offset
            && raw <= previous
        {
            return Err(Invalid(
                "note expression points must be strictly ascending by offset",
            ));
        }
        prev_offset = Some(raw);
    }
    Ok(())
}

pub(super) fn materialize_expression_lanes(
    lanes: &[MidiExpressionLane],
    projected: crate::MidiSourcePlayback,
) -> Result<Vec<MidiExpressionLane>, Invalid> {
    let length = projected.arrangement_duration();
    let mut materialized = Vec::new();
    let mut total_points = 0usize;
    for lane in lanes {
        let mut points = Vec::new();
        for point in &lane.points {
            let plan = projected.note_occurrences(point.beat, BeatTime::from_raw(1))?;
            let count = plan.count();
            if count > (MAX_MIDI_EXPRESSION_POINTS - total_points) as u64 {
                return Err(Invalid("midi split expression point limit reached"));
            }
            total_points += count as usize;
            points
                .try_reserve(count as usize)
                .map_err(|_| Invalid("could not reserve midi split expression points"))?;
            points.extend(plan.iter().map(|occurrence| MidiLanePoint {
                beat: occurrence.timeline_start(),
                ..*point
            }));
        }
        if !points.is_empty() {
            points.sort_by_key(|p| (p.beat.raw(), p.channel));
            points.dedup_by_key(|p| (p.beat.raw(), p.channel));
            materialized.push(MidiExpressionLane {
                kind: lane.kind,
                points,
            });
        }
    }
    validate_expression_lanes(&materialized, length)?;
    Ok(materialized)
}

pub(crate) fn materialize_note_expression(
    note: &super::MidiNote,
    playback: crate::MidiSourcePlayback,
    start: BeatTime,
    duration: BeatTime,
) -> Result<Vec<NoteExpressionPoint>, Invalid> {
    let mut retained = note.expression_points();
    if retained.is_empty() {
        return Ok(Vec::new());
    }
    // The first authored tick is at the far edge of a reversed gate.
    let reversed = playback.playback_reversed();
    let first = if reversed {
        BeatTime::from_raw(start.raw() + duration.raw() - 1)
    } else {
        start
    };
    let lead_trim = playback
        .source_phase_at_elapsed(first)
        .and_then(|phase| phase.raw().checked_sub(note.start.raw()))
        .ok_or(Invalid("retained midi gate has no source phase"))?;
    if lead_trim != 0 {
        retained = &retained[retained.partition_point(|p| p.offset.raw() < lead_trim)..];
    }
    if duration < note.duration {
        let end = retained.partition_point(|p| p.offset.raw() - lead_trim <= duration.raw());
        retained = &retained[..end];
    }
    let mut points = Vec::new();
    points
        .try_reserve_exact(retained.len())
        .map_err(|_| Invalid("could not reserve split note expression"))?;
    points.extend_from_slice(retained);
    if lead_trim != 0 {
        for point in &mut points {
            point.offset = BeatTime::from_raw(point.offset.raw() - lead_trim);
        }
    }
    if reversed {
        // Expression offsets include both endpoints of a gate.
        points.reverse();
        for point in &mut points {
            point.offset = BeatTime::from_raw(duration.raw() - point.offset.raw());
        }
    }
    Ok(points)
}

/// Project only the retained interval so discarded repeats do not use the point budget.
pub(crate) fn retained_lanes(
    original: &super::MidiClip,
    left: u64,
    right: u64,
) -> Result<Vec<MidiExpressionLane>, Invalid> {
    if original.expression_lanes().is_empty() {
        return Ok(Vec::new());
    }
    let length = right
        .checked_sub(left)
        .filter(|n| *n > 0 && right <= original.length.raw())
        .ok_or(Invalid("invalid midi expression range"))?;
    let projected = original
        .source()
        .playback_for_duration(BeatTime::from_raw(length))?;
    let projected = if let Some(window) = original.content_view {
        projected.with_content_window(window.cropped(left..right)?)?
    } else {
        let offset = original
            .playback_offset
            .raw()
            .checked_add(left)
            .ok_or(Invalid("midi retained source offset overflow"))?;
        projected.with_playback_offset(BeatTime::from_raw(offset))?
    };
    materialize_expression_lanes(original.expression_lanes(), projected)
}
