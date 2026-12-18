//! Build the sorted Shift targets once per drag, on first use. Internal
//! automation and waveform detail should never compete with visible edges.
use super::ClipDrag;
use crate::editor::EditorView;
use std::collections::HashSet;

impl EditorView {
    pub(in crate::editor) fn set_clip_alignment(&self, drag: &ClipDrag, shift: bool) -> bool {
        let mut group = drag.group.borrow_mut();
        let changed = group.landmarks.enabled != shift;
        group.landmarks.enabled = shift;
        if !shift || drag.snap_grid.is_off() || group.landmarks.targets.is_some() {
            return changed;
        }
        group.landmarks.targets = self.alignment_targets(&group.ids);
        changed
    }

    pub(in crate::editor) fn alignment_targets(
        &self,
        excluded: &[hex_project::ClipId],
    ) -> Option<Vec<(u64, &'static str)>> {
        let project = &self.state.as_ref()?.project;
        let moving = excluded.iter().copied().collect::<HashSet<_>>();
        let mut targets = project
            .arrangement_locators()
            .iter()
            .map(|l| (l.frame(), "locator"))
            .collect::<Vec<_>>();
        let visible = |id| !moving.contains(&id) && self.arrangement_clip_visible(id);
        for track in project.tracks().iter().filter(|t| {
            self.timeline_caches.drag_lanes.contains_key(&t.id())
                && self.arrangement_track_visible(t.id())
        }) {
            for clip in track.clips().iter().filter(|clip| visible(clip.id())) {
                if let Some(end) = clip.start().checked_add(clip.duration()) {
                    targets.extend([(clip.start(), "clip start"), (end, "clip end")]);
                }
            }
            for clip in track.midi_clips().iter().filter(|clip| visible(clip.id())) {
                let Some(end) = clip.start().raw().checked_add(clip.length().raw()) else {
                    continue;
                };
                let map = project.tempo_map();
                if let (Ok(start), Ok(end)) = (
                    map.beat_to_frame(clip.start()),
                    map.beat_to_frame(hex_project::BeatTime::from_raw(end)),
                ) {
                    targets.extend([(start, "clip start"), (end, "clip end")]);
                }
            }
        }
        // Keep locators first when a clip shares their position.
        targets.sort_by_key(|target| target.0);
        targets.dedup_by_key(|target| target.0);
        Some(targets)
    }
}
