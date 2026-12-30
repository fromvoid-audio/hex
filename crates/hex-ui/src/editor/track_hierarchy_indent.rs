//! Revision-keyed view projection for group-header indentation.
use hex_project::{ElementColor, Project, TrackId};
use std::collections::BTreeMap;

/// Colored fill width of each ancestor-colour rail in a grouped track header.
pub(super) const RAIL_FILL_WIDTH: f32 = 4.0;

/// Width of the vertical dark border separating an ancestor rail from the
/// nested group or child track header beside it.
pub(super) const RAIL_BORDER_WIDTH: f32 = 1.0;

/// Total width of each visible ancestor-colour rail column in a grouped track
/// header (`RAIL_FILL_WIDTH` + `RAIL_BORDER_WIDTH`).
pub(super) const RAIL_WIDTH: f32 = RAIL_FILL_WIDTH + RAIL_BORDER_WIDTH;

/// Cache canonical hierarchy depths by project identity and revision. The
/// project inventory is validated preorder, so the bounded ancestor stack
/// needs no whole-project scan for each visible header.
#[derive(Default)]
pub(super) struct HierarchyIndent {
    stamp: Option<(u64, u64)>,
    max_depth: usize,
    ancestors: BTreeMap<TrackId, Vec<(TrackId, ElementColor)>>,
}

impl HierarchyIndent {
    pub(super) fn reconcile(&mut self, generation: u64, revision: u64, project: &Project) {
        if self.stamp == Some((generation, revision)) {
            return;
        }
        self.ancestors.clear();
        self.max_depth = 0;
        let mut ancestors = Vec::with_capacity(hex_project::MAX_GROUP_DEPTH);
        for track in project.tracks() {
            while ancestors.last().map(|(id, _)| *id) != track.parent_group()
                && !ancestors.is_empty()
            {
                ancestors.pop();
            }
            self.max_depth = self.max_depth.max(ancestors.len());
            self.ancestors.insert(track.id(), ancestors.clone());
            if track.is_group() && ancestors.len() < hex_project::MAX_GROUP_DEPTH {
                ancestors.push((track.id(), track.color()));
            }
        }
        self.stamp = Some((generation, revision));
    }
    // Reserve the same rows for each ancestor across pages and folded views.
    // The 27px header needs 14px for the label and 4px for the track strip.
    pub(super) fn console_band_height(&self) -> f32 {
        ((9 / self.max_depth.max(1)) as f32).min(RAIL_WIDTH)
    }

    pub(super) fn pixels(&self, track: TrackId) -> f32 {
        self.ancestors(track).len() as f32 * RAIL_WIDTH
    }
    pub(super) fn ancestors(&self, track: TrackId) -> &[(TrackId, ElementColor)] {
        self.ancestors.get(&track).map_or(&[], Vec::as_slice)
    }
}
