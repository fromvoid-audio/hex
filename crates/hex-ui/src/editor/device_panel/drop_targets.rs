//! Device chain drop-target geometry, selection listeners, and drag/drop edits.
use super::*;

mod effect_bus_drop;
mod geometry;
pub(super) use geometry::native_frame_width;
mod render;
mod selection;
#[cfg(test)]
mod tests;
mod track_drop;

pub(super) use render::with_device_drag;

pub(in crate::editor) use geometry::{
    DeviceCardDropCandidates, DeviceCardDropGeometry, DeviceCardDropHit, device_card_width,
    device_move_would_be_noop_in_section, is_track_vst3_replacement_leaf, replace_pad_bounds,
    resolve_device_card_drop_target, sample_insertion_marker, with_replace_pad,
};
pub(in crate::editor) use render::{
    device_drag_title, insertion_gap_in_section, render_device_card_target,
    render_device_end_target, select_insertion_in_section,
};
pub(in crate::editor) use selection::{
    chain_ids, device_selection_listener, duplicate_device_action_in_section, project_owner,
    section_chain_ids,
};
