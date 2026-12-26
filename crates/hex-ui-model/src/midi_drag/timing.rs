//! How far a freely dragged note starts from the grid.
use super::grid::{MidiGrid, snap_signed_aligned};

/// The gap between a dragged note's start and its nearest grid line, in source ticks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimingOffset {
    pub start: i128,
    pub line: i128,
    /// Size of the gap as a fraction of one grid step, at most one half.
    pub fraction: f32,
}

impl TimingOffset {
    /// `None` when the start sits on a line. With the grid off, 1/16 is the reference.
    pub(crate) fn measure(start: i128, grid: MidiGrid, origin: u64) -> Option<Self> {
        let grid = match grid {
            MidiGrid::Off => MidiGrid::Sixteenth,
            grid => grid,
        };
        let line = snap_signed_aligned(start, grid, origin);
        (start != line).then(|| Self {
            start,
            line,
            fraction: ((start - line).unsigned_abs() as f64 / grid.movement_step() as f64) as f32,
        })
    }
}
