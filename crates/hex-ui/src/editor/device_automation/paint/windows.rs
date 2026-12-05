//! Visible-lane viewport windowing and reconciliation for device automation lanes.
use super::super::*;

pub(in super::super) fn visible_lane_window(
    top: f32,
    mask_top: f32,
    mask_bottom: f32,
    count: usize,
) -> std::ops::Range<usize> {
    if count == 0 || !top.is_finite() || !mask_top.is_finite() || !mask_bottom.is_finite() {
        return 0..0;
    }
    let first = ((mask_top - top) / LANE_HEIGHT).floor().max(0.0) as usize;
    let end = ((mask_bottom - top) / LANE_HEIGHT).ceil().max(0.0) as usize;
    first.saturating_sub(1).min(count)..end.saturating_add(1).min(count)
}

/// Reconcile visible automation lane windows before GPUI's `List` borrows `track_scroll.list`.
pub(in crate::editor) fn reconcile_visible_windows(view: &mut EditorView) {
    if !view.tracks.automation_view.enabled || view.tracks.automation_view.devices.extra.is_empty()
    {
        return;
    }
    let Some(state) = view.state.as_ref() else {
        return;
    };
    let viewport = view.tracks.scroll.list.viewport_bounds();
    if f32::from(viewport.size.height) <= 0.0 {
        return;
    }
    let mask_top = f32::from(viewport.origin.y);
    let mask_bottom = f32::from(viewport.bottom());
    let mut updates = Vec::new();
    for (track_index, track) in state.project.tracks().iter().enumerate() {
        let track_id = track.id();
        let owner = Owner::Track(track_id);
        let count = view
            .tracks
            .automation_view
            .devices
            .extra
            .iter()
            .filter(|entry| entry.target.owner == owner)
            .count();
        if count == 0 {
            continue;
        }
        let Some(item_bounds) = view.tracks.scroll.list.bounds_for_item(track_index) else {
            continue;
        };
        let lanes_top = f32::from(item_bounds.origin.y) + view.track_body_height(track_id);
        updates.push((
            owner,
            visible_lane_window(lanes_top, mask_top, mask_bottom, count),
        ));
    }
    for (owner, visible) in updates {
        let _ = store_visible_window(
            &mut view.tracks.automation_view.devices.windows,
            owner,
            visible,
        );
    }
}

pub(super) fn store_visible_window(
    windows: &mut Vec<(Owner, std::ops::Range<usize>)>,
    owner: Owner,
    visible: std::ops::Range<usize>,
) -> bool {
    if let Some((_, old)) = windows.iter_mut().find(|(key, _)| *key == owner) {
        if *old != visible {
            *old = visible;
            return true;
        }
        false
    } else {
        windows.push((owner, visible));
        true
    }
}
