//! Device chain drop-target geometry, selection listeners, and drag/drop edits.
use super::*;

mod effect_bus_drop;
mod geometry;
mod render;
mod selection;
#[cfg(test)]
mod tests;
mod track_drop;

pub(in crate::editor) use geometry::{
    DeviceCardDropCandidates, DeviceCardDropGeometry, DeviceCardDropHit, device_card_width,
    device_move_would_be_noop, is_track_vst3_replacement_leaf, replace_pad_bounds,
    resolve_device_card_drop_target, sample_insertion_marker, with_replace_pad,
};
pub(in crate::editor) use render::{
    device_drag_title, insertion_gap, render_device_card_target, render_device_end_target,
    select_insertion,
};
pub(in crate::editor) use selection::{
    chain_ids, device_selection_listener, duplicate_device_action, project_owner,
};
