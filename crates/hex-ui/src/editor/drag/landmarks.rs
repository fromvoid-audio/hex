//! Sorted snap targets shared by clip and bookmark drags.
use super::super::viewport::Viewport;
use super::{
    geometry::ClipSnapEdge,
    logic::{ClipDrag, ClipDropDestination, preview_for},
};
const CAPTURE_PX: f64 = 2.0;

#[derive(Default, Debug)]
pub(in crate::editor) struct Landmarks {
    pub(super) enabled: bool,
    pub(in crate::editor) targets: Option<Vec<(u64, &'static str)>>,
    pub(in crate::editor) matched: Option<(u64, &'static str)>,
}

impl Landmarks {
    pub(in crate::editor) fn nearest(
        &self,
        frame: u64,
        viewport: Viewport,
        width: f32,
    ) -> Option<(u64, &'static str)> {
        if !width.is_finite() || width <= 0. || viewport.length == 0 {
            return None;
        }
        let targets = self.targets.as_deref()?;
        let end = viewport.end()?;
        let i = targets.partition_point(|&(f, _)| f < frame);
        let index = [i.checked_sub(1), Some(i)]
            .into_iter()
            .flatten()
            .filter(|&j| {
                targets
                    .get(j)
                    .is_some_and(|t| (viewport.start..=end).contains(&t.0))
            })
            .min_by_key(|&j| targets[j].0.abs_diff(frame))?;
        let target = targets[index];
        let distance = target.0.abs_diff(frame);
        if distance as f64 * f64::from(width) > CAPTURE_PX * viewport.length as f64 {
            return None;
        }
        // Leave most of the gap available to the grid even at low zoom.
        let neighbor = if frame < target.0 {
            index.checked_sub(1).and_then(|j| targets.get(j))
        } else {
            targets.get(index + 1)
        };
        if neighbor.is_some_and(|next| distance > target.0.abs_diff(next.0) / 5) {
            return None;
        }
        Some(target)
    }
}

impl ClipDrag {
    fn alignment_enabled(&self) -> bool {
        self.group.borrow().landmarks.enabled
            && !self.snap_grid.is_off()
            && !self.snap_modifier.get()
            && self.effective_revision() == self.revision
    }

    pub(super) fn aligned_frame(&self, frame: u64, width: f32) -> Option<u64> {
        if !self.alignment_enabled() {
            return None;
        }
        let viewport = self.viewport();
        let mut group = self.group.borrow_mut();
        let target = group.landmarks.nearest(frame, viewport, width)?;
        group.landmarks.matched = Some(target);
        Some(target.0)
    }

    pub(in crate::editor) fn alignment_guide(
        &self,
        project: &hex_project::Project,
    ) -> Option<(u64, &'static str)> {
        if !self.alignment_enabled() {
            return None;
        }
        let preview = match self.destination.get()? {
            ClipDropDestination::ExistingTrack(track) => {
                self.preview.get().filter(|p| p.target_track == track)?
            }
            ClipDropDestination::NewTrack { position, .. } => {
                preview_for(project, self.source_track, position)?
            }
        };
        let frame = match self.snap_edge.get()? {
            ClipSnapEdge::Leading => preview.start_frame,
            ClipSnapEdge::Trailing => preview.end_frame,
        };
        self.group
            .borrow()
            .landmarks
            .matched
            .filter(|target| target.0 == frame)
    }
}
