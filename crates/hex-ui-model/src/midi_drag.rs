//! Piano-roll note gesture geometry and immutable preview state.
mod geometry;
mod gesture;
mod grid;
mod timing;

pub use geometry::{
    HitKind, beat_at_point, hit_kind, pitch_at_point, point_is_inside, selected_hit_kind,
    signed_beat_at_point,
};
pub use gesture::{
    GestureContext, GestureKind, GestureStart, NoteGesture, NotePreview, begin, is_current,
    is_noop, release_is_inside, update, update_with_modifier,
};
pub use grid::{
    MidiGrid, advance_grid_latch, creation_gate, creation_start, creation_start_aligned,
    default_gate_raw, effective_grid, first_grid_at_or_after, hit_grid_line, is_on_grid,
    last_grid_at_or_before, note_end_grid, snap_raw, snap_raw_aligned, snap_signed_aligned,
};
pub use timing::TimingOffset;

#[cfg(test)]
mod creation_geometry_tests;
#[cfg(test)]
mod tests;
