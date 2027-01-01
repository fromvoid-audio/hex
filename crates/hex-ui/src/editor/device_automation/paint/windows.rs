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
    view.tracks.automation_view.devices.group.begin_frame();
    if !view.tracks.automation_view.enabled || view.tracks.automation_view.devices.extra.is_empty()
    {
        return;
    }
    let Some(state) = view.arrangement_rows_state() else {
        return;
    };
    let viewport = view.tracks.scroll.list.viewport_bounds();
    if f32::from(viewport.size.height) <= 0.0 {
        return;
    }
    let mask_top = f32::from(viewport.origin.y);
    let mask_bottom = f32::from(viewport.bottom());
    let item_count = view.tracks.scroll.list.item_count();
    let updates = collect_visible_lane_windows(
        item_count,
        mask_top,
        mask_bottom,
        |row| {
            let track_index = view.arrangement_list_track_index(row)?;
            let track_id = state.project.tracks().get(track_index)?.id();
            let owner = Owner::Track(track_id);
            let count = view
                .tracks
                .automation_view
                .devices
                .extra
                .iter()
                .filter(|entry| entry.target.owner == owner)
                .count();
            (count > 0).then(|| (owner, count, view.track_body_height(track_id)))
        },
        |row| {
            view.tracks
                .scroll
                .list
                .bounds_for_item(row)
                .map(|bounds| f32::from(bounds.origin.y))
        },
    );
    for (owner, visible) in updates {
        let _ = store_visible_window(
            &mut view.tracks.automation_view.devices.windows,
            owner,
            visible,
        );
    }
}

fn collect_visible_lane_windows(
    item_count: usize,
    mask_top: f32,
    mask_bottom: f32,
    mut row_lane_info: impl FnMut(usize) -> Option<(Owner, usize, f32)>,
    mut row_top: impl FnMut(usize) -> Option<f32>,
) -> Vec<(Owner, std::ops::Range<usize>)> {
    let mut updates = Vec::new();
    for row in 0..item_count {
        let Some((owner, count, body_height)) = row_lane_info(row) else {
            continue;
        };
        let Some(item_top) = row_top(row) else {
            continue;
        };
        let lanes_top = item_top + body_height;
        updates.push((
            owner,
            visible_lane_window(lanes_top, mask_top, mask_bottom, count),
        ));
    }
    updates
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_window_reconciliation_indexes_list_by_visible_row_not_raw_project_track_index() {
        // Simulate 4 project tracks where raw indices 0, 1, 2 are hidden (e.g., collapsed
        // group children / focus-hidden) and only raw project track index 3 is visible at
        // list row 0 with 3 extra automation lanes.
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 4).unwrap();
        let hex_project::Created::Track(track_id) = editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack { name: "t".into() },
            ))
            .unwrap()
        else {
            panic!("expected track");
        };
        let visible_track = Owner::Track(track_id);
        let visible_rows = [3usize]; // visible list row 0 -> project track index 3
        let list_tops = [0.0_f32]; // GPUI List only has bounds for row 0

        let updates = collect_visible_lane_windows(
            visible_rows.len(),
            0.0,
            400.0,
            |row| (visible_rows[row] == 3).then_some((visible_track, 3, 64.0)),
            |row| list_tops.get(row).copied(),
        );
        assert_eq!(updates, vec![(visible_track, 0..3)]);

        // Storing the same reconciled window again must not report a change (no repaint spin).
        let mut windows = Vec::new();
        assert!(store_visible_window(&mut windows, visible_track, 0..3));
        assert!(!store_visible_window(&mut windows, visible_track, 0..3));
    }
}
