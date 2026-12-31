//! Stroke coordinate mapping, locked/melodic cell traversal, and bounded
//! integer interpolation helpers.

use super::{Action, Brush, Cell, MAX_STROKE_CELLS, MidiStroke, StrokeError, StrokePoint};
use crate::midi_drag::creation_gate;
use hex_project::MidiNoteInsert;

impl MidiStroke {
    pub(super) fn point_cell(&self, point: StrokePoint) -> Result<Cell, StrokeError> {
        let delta = i128::from(point.beat_raw) - i128::from(self.anchor);
        let step = i128::from(self.step);
        let index = if self.context.effective_grid.step_raw().is_some() {
            // Every snapped painted onset belongs to the cell at the pointer's
            // left. In particular releasing inside the initial cell adds no
            // second note. The explicit off-grid stroke lattice stays nearest.
            delta.div_euclid(step)
        } else {
            let magnitude = delta.unsigned_abs();
            let divisor = u128::from(self.step);
            let quotient = magnitude / divisor;
            let remainder = magnitude % divisor;
            let rounded = quotient + u128::from(remainder.saturating_mul(2) >= divisor);
            let signed = i128::try_from(rounded).map_err(|_| StrokeError::TooManyCells)?;
            if delta < 0 { -signed } else { signed }
        };
        let min_index = ceil_div(-i128::from(self.anchor), step);
        let max_index =
            (i128::from(self.authoring_length - 1) - i128::from(self.anchor)).div_euclid(step);
        let clamped = index.clamp(min_index, max_index);
        let time = i64::try_from(clamped).map_err(|_| StrokeError::TooManyCells)?;
        Ok(Cell {
            time,
            pitch: if self.context.pitch_locked {
                self.down_pitch
            } else {
                point.pitch
            },
        })
    }

    pub(super) fn update_locked(&mut self, next_time: i64) -> Result<(), StrokeError> {
        let previous = self.last_cell.time;
        if previous == next_time {
            return Ok(());
        }
        let distance = previous.abs_diff(next_time);
        self.add_traversal(usize::try_from(distance).map_err(|_| StrokeError::TooManyCells)?)?;
        let pitch = self.down_pitch;
        let low = next_time.min(0);
        let high = next_time.max(0);
        let previous_len = self.active.len();
        self.active
            .retain(|cell, _| cell.pitch == pitch && cell.time >= low && cell.time <= high);
        if self.active.len() != previous_len {
            self.mark_preview_changed()?;
        }

        let previous_abs = previous.unsigned_abs();
        let next_abs = next_time.unsigned_abs();
        let should_add = next_time != 0
            && (previous == 0
                || previous.signum() != next_time.signum()
                || next_abs > previous_abs);
        if should_add {
            let first = if previous != 0 && previous.signum() == next_time.signum() {
                i64::try_from(
                    previous_abs
                        .checked_add(1)
                        .ok_or(StrokeError::TooManyCells)?,
                )
                .map_err(|_| StrokeError::TooManyCells)?
            } else {
                1
            };
            let last = i64::try_from(next_abs).map_err(|_| StrokeError::TooManyCells)?;
            for magnitude in first..=last {
                let time = if next_time < 0 { -magnitude } else { magnitude };
                self.add_cell(Cell { time, pitch })?;
            }
        }
        Ok(())
    }

    pub(super) fn update_melodic(&mut self, next: Cell) -> Result<(), StrokeError> {
        if self.last_cell == next {
            return Ok(());
        }
        let dx = (i128::from(next.time) - i128::from(self.last_cell.time)).unsigned_abs();
        let dy = u128::from(next.pitch.abs_diff(self.last_cell.pitch));
        let major = dx.max(dy);
        self.add_traversal(usize::try_from(major).map_err(|_| StrokeError::TooManyCells)?)?;
        if dx >= dy {
            for step in 0..=dx {
                let time = interpolate_i64(self.last_cell.time, next.time, step, dx)?;
                let pitch = interpolate_u8(self.last_cell.pitch, next.pitch, step, dx)?;
                self.add_cell(Cell { time, pitch })?;
            }
        } else {
            for step in 0..=dy {
                let time = interpolate_i64(self.last_cell.time, next.time, step, dy)?;
                let pitch = interpolate_u8(self.last_cell.pitch, next.pitch, step, dy)?;
                self.add_cell(Cell { time, pitch })?;
            }
        }
        Ok(())
    }

    pub(super) fn add_cell(&mut self, cell: Cell) -> Result<(), StrokeError> {
        if self.active.contains_key(&cell) {
            return Ok(());
        }
        if self.active.len() >= MAX_STROKE_CELLS {
            return self.cancel_with(StrokeError::TooManyCells);
        }
        let Some(onset) = self.cell_onset(cell.time) else {
            return Ok(());
        };
        let hit = match self.brush {
            Brush::Draw => self.baseline_hit(cell, onset)?,
            Brush::EraseSteps => {
                let Some(id) = self.step_start(cell, onset) else {
                    return Ok(());
                };
                Some(id)
            }
            Brush::FillSteps => {
                if self.baseline_hit(cell, onset)?.is_some() {
                    return Ok(());
                }
                None
            }
        };
        let Some(existing) = hit else {
            let remaining = self.authoring_length - onset;
            let Some(duration) = creation_gate(
                remaining,
                self.context.effective_grid,
                self.context.view_span,
                self.context.bounds.width,
                self.context.minimum_gate,
            ) else {
                return self.cancel_with(StrokeError::InvalidPoint);
            };
            let note = MidiNoteInsert {
                active: true,
                start: hex_project::BeatTime::from_raw(onset),
                duration: hex_project::BeatTime::from_raw(duration),
                pitch: cell.pitch,
                channel: 0,
                velocity: 100,
            };
            self.active
                .try_reserve(1)
                .map_err(|_| StrokeError::Allocation)?;
            self.active.insert(cell, Action::Insert(note));
            self.last_inserted = Some((note.pitch, note.velocity));
            self.mark_preview_changed()?;
            return Ok(());
        };
        self.active
            .try_reserve(1)
            .map_err(|_| StrokeError::Allocation)?;
        self.active.insert(cell, Action::Remove(existing));
        self.mark_preview_changed()?;
        Ok(())
    }

    fn cell_onset(&self, time: i64) -> Option<u64> {
        let raw = i128::from(self.anchor) + i128::from(time) * i128::from(self.step);
        let onset = u64::try_from(raw).ok()?;
        (onset < self.authoring_length).then_some(onset)
    }

    fn add_traversal(&mut self, count: usize) -> Result<(), StrokeError> {
        self.traversed = self
            .traversed
            .checked_add(count)
            .ok_or(StrokeError::TooManyCells)?;
        if self.traversed > MAX_STROKE_CELLS {
            return self.cancel_with(StrokeError::TooManyCells);
        }
        Ok(())
    }
}

pub(super) fn validate_point(point: StrokePoint, clip_length: u64) -> Result<(), StrokeError> {
    if point.beat_raw >= clip_length || point.pitch > 127 {
        Err(StrokeError::InvalidPoint)
    } else {
        Ok(())
    }
}

fn ceil_div(value: i128, divisor: i128) -> i128 {
    -(-value).div_euclid(divisor)
}

fn interpolate_i64(start: i64, end: i64, step: u128, total: u128) -> Result<i64, StrokeError> {
    if total == 0 {
        return Ok(end);
    }
    let delta = i128::from(end) - i128::from(start);
    let magnitude = delta.unsigned_abs();
    let numerator = magnitude
        .checked_mul(step)
        .ok_or(StrokeError::TooManyCells)?;
    let rounded = numerator
        .checked_add(total / 2)
        .ok_or(StrokeError::TooManyCells)?
        / total;
    let rounded = i128::try_from(rounded).map_err(|_| StrokeError::TooManyCells)?;
    i64::try_from(i128::from(start) + if delta < 0 { -rounded } else { rounded })
        .map_err(|_| StrokeError::TooManyCells)
}

fn interpolate_u8(start: u8, end: u8, step: u128, total: u128) -> Result<u8, StrokeError> {
    interpolate_i64(i64::from(start), i64::from(end), step, total)
        .and_then(|value| u8::try_from(value).map_err(|_| StrokeError::InvalidPoint))
}
