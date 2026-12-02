//! Frame-relative expression for time selection and ripple edits.
use crate::{
    BeatTime, Invalid, MidiNote, MidiNoteOccurrence, MidiSourcePlayback, NoteExpressionPoint,
    TempoMap,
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
