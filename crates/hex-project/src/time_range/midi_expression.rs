//! Frame-relative expression for time selection and ripple edits.
use crate::{
    BeatTime, Invalid, MidiClip, MidiExpressionLane, MidiLaneKind, MidiLanePoint, MidiNote,
    MidiNoteOccurrence, MidiSourcePlayback, NoteExpressionPoint, TempoMap,
};
use std::ops::RangeInclusive;

#[derive(Debug, Clone)]
pub(super) struct FrameCurve(Vec<(u64, NoteExpressionPoint)>);

impl FrameCurve {
    pub(super) fn capture(
        tempo: &TempoMap,
        note: &MidiNote,
        playback: MidiSourcePlayback,
        occurrence: MidiNoteOccurrence,
        onset: u64,
        frames: RangeInclusive<u64>,
    ) -> Result<Self, Invalid> {
        let projected = crate::midi::materialize_note_expression(
            note,
            playback,
            occurrence.timeline_start(),
            occurrence.gate_duration(),
        )?;
        let mut points = Vec::new();
        super::reserve(&mut points, projected.len())?;
        for point in projected {
            let beat = BeatTime::from_raw(onset + point.offset.raw());
            let frame = tempo.beat_to_frame(beat)?;
            if frames.contains(&frame) {
                points.push((frame - frames.start(), point));
            }
        }
        Ok(Self(points))
    }

    pub(super) fn paste(
        &self,
        tempo: &TempoMap,
        start: u64,
        end: u64,
        onset: BeatTime,
    ) -> Result<Vec<NoteExpressionPoint>, Invalid> {
        let mut points: Vec<NoteExpressionPoint> = Vec::new();
        let retained = self.0.partition_point(|(frame, _)| *frame <= end - start);
        super::reserve(&mut points, retained)?;
        for &(frame, mut point) in &self.0[..retained] {
            let beat = tempo.frame_to_beat(start + frame)?;
            point.offset = BeatTime::from_raw(beat.raw() - onset.raw());
            // When frame quantization merges offsets, the last value wins.
            if let Some(last) = points.last_mut()
                && last.offset == point.offset
            {
                *last = point;
            } else {
                points.push(point);
            }
        }
        Ok(points)
    }
}

#[derive(Debug, Clone)]
struct FrameLane {
    kind: MidiLaneKind,
    points: Vec<(u64, MidiLanePoint)>,
}

#[derive(Debug, Clone)]
pub(super) struct FrameLanes(Vec<FrameLane>);

impl FrameLanes {
    pub(super) fn capture(
        clip: &MidiClip,
        tempo: &TempoMap,
        start: u64,
        end: u64,
    ) -> Result<Self, Invalid> {
        let mut lanes = Vec::new();
        if clip.expression_lanes().is_empty() {
            return Ok(Self(lanes));
        }
        let origin = clip.start().raw();
        let limit = origin + clip.length().raw();
        let bound = |frame| -> Result<u64, Invalid> {
            Ok(tempo
                .beat_lower_bound_for_frame(frame)?
                .clamp(u128::from(origin), u128::from(limit)) as u64)
        };
        let left = bound(start)?;
        // Interior frame cuts are half-open. At the actual clip end an
        // authored tick can round up to the boundary. Keep it on the last frame.
        let right = if tempo.beat_to_frame(BeatTime::from_raw(limit))? == end {
            limit
        } else {
            bound(end)?
        };
        if left >= right {
            return Ok(Self(lanes));
        }
        for lane in crate::midi::retained_lanes(clip, left - origin, right - origin)? {
            let mut points = Vec::new();
            super::reserve(&mut points, lane.points.len())?;
            for point in lane.points {
                let frame = tempo
                    .beat_to_frame(BeatTime::from_raw(left + point.beat.raw()))?
                    .min(end - 1);
                points.push((frame - start, point));
            }
            lanes.push(FrameLane {
                kind: lane.kind,
                points,
            });
        }
        Ok(Self(lanes))
    }

    pub(super) fn paste(
        &self,
        tempo: &TempoMap,
        start: u64,
        end: u64,
        origin: BeatTime,
    ) -> Result<Vec<MidiExpressionLane>, Invalid> {
        let mut lanes = Vec::new();
        for lane in &self.0 {
            let count = lane
                .points
                .partition_point(|(frame, _)| *frame < end - start);
            if count == 0 {
                continue;
            }
            let mut points = Vec::new();
            super::reserve(&mut points, count)?;
            for &(frame, mut point) in &lane.points[..count] {
                let beat = tempo.frame_to_beat(start + frame)?;
                point.beat = BeatTime::from_raw(beat.raw() - origin.raw());
                points.push(point);
            }
            // Quantized ties keep the latest value independently per channel.
            points.sort_by_key(|p| (p.beat, p.channel));
            points.dedup_by(|next, previous| {
                if next.beat == previous.beat && next.channel == previous.channel {
                    *previous = *next;
                    true
                } else {
                    false
                }
            });
            lanes.push(MidiExpressionLane {
                kind: lane.kind,
                points,
            });
        }
        Ok(lanes)
    }
}
