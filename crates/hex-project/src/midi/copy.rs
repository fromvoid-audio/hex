//! Independent MIDI payloads and their contiguous placement/note identities.
use crate::{
    ClipId, Invalid, MidiContent, MidiExpressionLane, MidiNote, MidiSource, NoteId, Project,
};
use std::sync::Arc;

fn copy_points<T: Copy>(points: &[T]) -> Result<Vec<T>, Invalid> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(points.len())
        .map_err(|_| Invalid("could not reserve copied midi expression"))?;
    copy.extend_from_slice(points);
    Ok(copy)
}

impl MidiSource {
    /// Batch placement assigns identities after preparing every source.
    pub(crate) fn private_copy(&self) -> Result<Self, Invalid> {
        let mut notes = Vec::new();
        notes
            .try_reserve_exact(self.notes.len())
            .map_err(|_| Invalid("could not reserve copied midi notes"))?;
        for note in &self.notes {
            notes.push(MidiNote {
                expression_points: copy_points(note.expression_points())?,
                ..*note
            });
        }
        let mut expression_lanes = Vec::new();
        expression_lanes
            .try_reserve_exact(self.expression_lanes.len())
            .map_err(|_| Invalid("could not reserve copied midi lanes"))?;
        for lane in &self.expression_lanes {
            expression_lanes.push(MidiExpressionLane {
                kind: lane.kind,
                points: copy_points(&lane.points)?,
            });
        }
        Ok(Self {
            generator: self.generator.clone(),
            pattern_lengths: self.pattern_lengths.clone(),
            content: Arc::new(MidiContent {
                source_length: self.source_length,
                notes,
                expression_lanes,
            }),
            ..*self
        })
    }
}

impl Project {
    pub(crate) fn assign_midi_clip_ids(
        &mut self,
        notes: &mut [MidiNote],
    ) -> Result<ClipId, Invalid> {
        let (first, last) = self.allocate_id_range(1 + notes.len())?;
        for (note, id) in notes.iter_mut().zip(first + 1..=last) {
            note.id = NoteId(id);
        }
        Ok(ClipId(first))
    }

    pub(crate) fn copy_midi_source(
        &mut self,
        original: &MidiSource,
    ) -> Result<(ClipId, Arc<MidiSource>), Invalid> {
        let mut source = original.private_copy()?;
        let id = self.assign_midi_clip_ids(&mut source.notes)?;
        Ok((id, Arc::new(source)))
    }
}
