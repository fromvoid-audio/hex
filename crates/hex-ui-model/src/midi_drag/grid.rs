//! Piano-roll grid snapping, creation sizing, and quantization helpers.
use hex_project::BeatTime;

const FREE_GATE_RAW: u64 = BeatTime::ONE.raw() / 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MidiGrid {
    Quarter,
    Eighth,
    #[default]
    Sixteenth,
    ThirtySecond,
    Off,
}

impl MidiGrid {
    pub const fn next(self) -> Self {
        match self {
            Self::Quarter => Self::Eighth,
            Self::Eighth => Self::Sixteenth,
            Self::Sixteenth => Self::ThirtySecond,
            Self::ThirtySecond => Self::Off,
            Self::Off => Self::Quarter,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Quarter => "1/4",
            Self::Eighth => "1/8",
            Self::Sixteenth => "1/16",
            Self::ThirtySecond => "1/32",
            Self::Off => "off",
        }
    }

    pub const fn step_raw(self) -> Option<u64> {
        let beat = BeatTime::ONE.raw();
        match self {
            Self::Quarter => Some(beat),
            Self::Eighth => Some(beat / 2),
            Self::Sixteenth => Some(beat / 4),
            Self::ThirtySecond => Some(beat / 8),
            Self::Off => None,
        }
    }

    pub const fn movement_step(self) -> u64 {
        match self.step_raw() {
            Some(step) => step,
            None => FREE_GATE_RAW,
        }
    }

    pub const fn minimum_gate(self) -> u64 {
        match self.step_raw() {
            Some(step) => step,
            None => 1,
        }
    }
}

pub const fn effective_grid(grid: MidiGrid, invert_snap: bool) -> MidiGrid {
    if !invert_snap {
        return grid;
    }
    match grid {
        MidiGrid::Off => MidiGrid::Sixteenth,
        _ => MidiGrid::Off,
    }
}

/// Whether `position` sits directly on a grid line `origin + k * step`.
pub fn is_on_grid(position: u64, grid: MidiGrid, origin: u64) -> bool {
    let Some(step) = grid.step_raw() else {
        return false;
    };
    (i128::from(position) - i128::from(origin)).rem_euclid(i128::from(step)) == 0
}

/// Whether moving from `previous` to `current` hits or crosses any grid line
/// `origin + k * step` (excluding remaining motionless at `previous`).
pub fn hit_grid_line(previous: i128, current: i128, step: u64, origin: u64) -> bool {
    if step == 0 || current == previous {
        return false;
    }
    let s = i128::from(step);
    let o = i128::from(origin);
    let p = previous - o;
    let c = current - o;
    if c > p {
        let next_grid = (p.div_euclid(s) + 1).saturating_mul(s);
        c >= next_grid
    } else {
        let prev_grid = if p.rem_euclid(s) == 0 {
            p.saturating_sub(s)
        } else {
            p.div_euclid(s).saturating_mul(s)
        };
        c <= prev_grid
    }
}

/// A dragged note edge or off-grid note moves freely while between grid lines,
/// latches to the grid as soon as it hits or crosses a grid line, and
/// temporarily moves freely again while the snap modifier (Command) is held.
/// When the grid is off, Command temporarily snaps to 1/16.
pub const fn note_end_grid(grid: MidiGrid, snap_modifier: bool, snapped_to_grid: bool) -> MidiGrid {
    match (grid, snap_modifier, snapped_to_grid) {
        (MidiGrid::Off, false, _) => MidiGrid::Off,
        (MidiGrid::Off, true, _) => MidiGrid::Sixteenth,
        (_, true, _) => MidiGrid::Off,
        (grid, false, true) => grid,
        (_, false, false) => MidiGrid::Off,
    }
}

/// Advances a note drag/resize grid latch from `last_raw` to `current_raw` and
/// returns the active grid for this update.
pub fn advance_grid_latch(
    last_raw: &mut i128,
    snapped_to_grid: &mut bool,
    current_raw: i128,
    grid: MidiGrid,
    grid_origin: u64,
    snap_modifier: bool,
) -> MidiGrid {
    if let Some(step) = grid.step_raw()
        && !*snapped_to_grid
        && hit_grid_line(*last_raw, current_raw, step, grid_origin)
    {
        *snapped_to_grid = true;
    }
    *last_raw = current_raw;
    note_end_grid(grid, snap_modifier, *snapped_to_grid)
}

pub const fn default_gate_raw(remaining: u64, grid: MidiGrid) -> u64 {
    let desired = match grid.step_raw() {
        Some(step) => step,
        None => FREE_GATE_RAW,
    };
    if remaining < desired {
        remaining
    } else {
        desired
    }
}

pub fn first_grid_at_or_after(min: u64, step: u64, origin: u64) -> Option<u64> {
    if step == 0 {
        return None;
    }
    let origin = i128::from(origin);
    let step = i128::from(step);
    let diff = i128::from(min) - origin;
    let index = -(-diff).div_euclid(step);
    u64::try_from(origin.checked_add(index.checked_mul(step)?)?).ok()
}

pub fn last_grid_at_or_before(max: u64, step: u64, origin: u64) -> Option<u64> {
    if step == 0 {
        return None;
    }
    let origin = i128::from(origin);
    let step = i128::from(step);
    let diff = i128::from(max) - origin;
    let index = diff.div_euclid(step);
    u64::try_from(origin.checked_add(index.checked_mul(step)?)?).ok()
}

pub fn snap_signed_aligned(raw: i128, grid: MidiGrid, origin: u64) -> i128 {
    let Some(step) = grid.step_raw() else {
        return raw;
    };
    let origin = i128::from(origin);
    let step = i128::from(step.max(1));
    let diff = raw.saturating_sub(origin);
    let quotient = diff.div_euclid(step);
    let remainder = diff.rem_euclid(step);
    let snapped_index = quotient.saturating_add(i128::from(remainder >= step - remainder));
    origin.saturating_add(snapped_index.saturating_mul(step))
}

pub fn snap_raw_aligned(raw: u64, grid: MidiGrid, origin: u64) -> u64 {
    let Some(step) = grid.step_raw() else {
        return raw;
    };
    let snapped = snap_signed_aligned(i128::from(raw), grid, origin);
    let min = first_grid_at_or_after(0, step, origin).unwrap_or(0);
    let max = last_grid_at_or_before(u64::MAX, step, origin).unwrap_or(u64::MAX);
    if min <= max {
        snapped.clamp(i128::from(min), i128::from(max)) as u64
    } else {
        snapped.clamp(0, i128::from(u64::MAX)) as u64
    }
}

pub fn snap_raw(raw: u64, grid: MidiGrid) -> u64 {
    snap_raw_aligned(raw, grid, 0)
}

/// Creation starts at the grid line at or before the pointer. Move/resize
/// deltas retain their existing nearest-grid policy.
pub fn creation_start_aligned(raw: u64, grid: MidiGrid, origin: u64) -> u64 {
    let Some(step) = grid.step_raw() else {
        return raw;
    };
    last_grid_at_or_before(raw, step, origin).unwrap_or(0)
}

pub fn creation_start(raw: u64, grid: MidiGrid) -> u64 {
    creation_start_aligned(raw, grid, 0)
}

/// Free creation starts one logical pixel wide. The prepared playback minimum
/// prevents a positive beat duration rounding to zero audio frames at deep zoom.
pub fn creation_gate(
    remaining: u64,
    grid: MidiGrid,
    span: u64,
    width: f32,
    minimum: u64,
) -> Option<u64> {
    if remaining == 0 || minimum == 0 || !width.is_finite() || width <= 0.0 || span == 0 {
        return None;
    }
    let desired = if grid.step_raw().is_some() {
        default_gate_raw(remaining, grid)
    } else {
        ((span as f64 / f64::from(width)).ceil() as u64)
            .max(1)
            .max(minimum)
    };
    let duration = desired.min(remaining);
    (duration >= minimum).then_some(duration)
}
