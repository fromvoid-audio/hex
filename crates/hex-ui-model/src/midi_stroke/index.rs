//! Baseline note interval indexing and bounded lowest-ID overlap lookup.

use super::{BaselineNote, Cell, MAX_BASELINE_PROBES, MidiStroke, StrokeError};
use hex_project::NoteId;
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Interval {
    pub(super) id: NoteId,
    pub(super) start: u64,
    pub(super) end: u64,
    pub(super) pitch: u8,
}

pub(super) struct BaselineIndex {
    pub(super) intervals: Vec<Interval>,
    pub(super) prefix_max_end: Vec<u64>,
    pub(super) pitch_ranges: [(usize, usize); 128],
}

pub(super) fn build_interval_index(
    baseline: &[BaselineNote],
    clip_length: u64,
    prefix: u64,
) -> Result<BaselineIndex, StrokeError> {
    let mut intervals = Vec::new();
    intervals
        .try_reserve_exact(baseline.len())
        .map_err(|_| StrokeError::Allocation)?;
    let mut ids = HashSet::new();
    ids.try_reserve(baseline.len())
        .map_err(|_| StrokeError::Allocation)?;
    for note in baseline {
        if !ids.insert(note.id) {
            return Err(StrokeError::InvalidBaseline);
        }
        if note.pitch > 127
            || note.channel > 15
            || !(1..=127).contains(&note.velocity)
            || note.duration == 0
        {
            return Err(StrokeError::InvalidBaseline);
        }
        let end = note
            .start
            .checked_add(note.duration)
            .filter(|end| *end <= clip_length)
            .ok_or(StrokeError::InvalidBaseline)?;
        intervals.push(Interval {
            id: note.id,
            // The caller has reserved prefix headroom for the entire source.
            start: note.start + prefix,
            end: end + prefix,
            pitch: note.pitch,
        });
    }
    intervals.sort_unstable_by_key(|item| (item.pitch, item.start, item.id));
    let mut prefix_max_end = Vec::new();
    prefix_max_end
        .try_reserve_exact(intervals.len())
        .map_err(|_| StrokeError::Allocation)?;
    let mut pitch_ranges = [(0, 0); 128];
    let mut cursor = 0;
    while cursor < intervals.len() {
        let pitch = intervals[cursor].pitch;
        let start = cursor;
        let mut max_end = 0;
        while cursor < intervals.len() && intervals[cursor].pitch == pitch {
            max_end = max_end.max(intervals[cursor].end);
            prefix_max_end.push(max_end);
            cursor += 1;
        }
        pitch_ranges[usize::from(pitch)] = (start, cursor);
    }
    Ok(BaselineIndex {
        intervals,
        prefix_max_end,
        pitch_ranges,
    })
}

impl MidiStroke {
    pub(super) fn baseline_note_has_pitch(&self, id: NoteId, pitch: u8) -> bool {
        let (start, stop) = self.pitch_ranges[usize::from(pitch)];
        self.intervals[start..stop].iter().any(|note| note.id == id)
    }

    pub(super) fn step_start(&self, cell: Cell, onset: u64) -> Option<NoteId> {
        let (start, stop) = self.pitch_ranges[usize::from(cell.pitch)];
        let range = &self.intervals[start..stop];
        let first = range.partition_point(|note| note.start < onset);
        range
            .get(first)
            .filter(|note| note.start - onset < self.step)
            .map(|note| note.id)
    }

    pub(super) fn baseline_hit(
        &mut self,
        cell: Cell,
        onset: u64,
    ) -> Result<Option<NoteId>, StrokeError> {
        if let Some(cached) = self.baseline_cache.get(&cell) {
            return Ok(*cached);
        }
        if cell == self.initial_cell
            && let Some(id) = self.down_hit
        {
            return Ok(Some(id));
        }
        let end = onset.saturating_add(self.step).min(self.authoring_length);
        let (start, stop) = self.pitch_ranges[usize::from(cell.pitch)];
        let range = &self.intervals[start..stop];
        let before_end = range.partition_point(|item| item.start < end) + start;
        let mut best = None;
        let mut index = before_end;
        while index > start {
            index -= 1;
            if self.prefix_max_end[index] <= onset {
                break;
            }
            self.baseline_probes = self
                .baseline_probes
                .checked_add(1)
                .ok_or(StrokeError::TooMuchBaselineWork)?;
            if self.baseline_probes > MAX_BASELINE_PROBES {
                return self.cancel_with(StrokeError::TooMuchBaselineWork);
            }
            let item = self.intervals[index];
            if item.end > onset && item.start < end && best.is_none_or(|id| item.id < id) {
                best = Some(item.id);
            }
        }
        self.baseline_cache
            .try_reserve(1)
            .map_err(|_| StrokeError::Allocation)?;
        self.baseline_cache.insert(cell, best);
        Ok(best)
    }
}
