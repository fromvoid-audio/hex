//! Sorted snap targets shared by held clip preview and release.
use super::super::viewport::Viewport;
use super::{
    geometry::ClipSnapEdge,
    logic::{ClipDrag, ClipDropDestination, preview_for},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
const CAPTURE_PX: f64 = 4.0;

#[derive(Default, Debug)]
pub(super) struct Landmarks {
    frames: Vec<u64>,
    pub(super) cancel: Arc<AtomicBool>,
}

impl Drop for Landmarks {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Landmarks {
    pub(super) fn extend(&mut self, frames: impl IntoIterator<Item = u64>) {
        self.frames.extend(frames);
        self.frames.sort_unstable();
        self.frames.dedup();
    }

    fn nearest(&self, frame: u64, viewport: Viewport, width: f32) -> Option<u64> {
        if !width.is_finite() || width <= 0. || viewport.length == 0 {
            return None;
        }
        let end = viewport.end()?;
        let i = self.frames.partition_point(|f| *f < frame);
        self.frames
            .get(i.saturating_sub(1)..i.saturating_add(1).min(self.frames.len()))?
            .iter()
            .copied()
            .filter(|f| (viewport.start..=end).contains(f))
            .min_by_key(|f| f.abs_diff(frame))
            .filter(|f| {
                f.abs_diff(frame) as f64 * f64::from(width) <= CAPTURE_PX * viewport.length as f64
            })
    }
}

impl ClipDrag {
    fn alignment_enabled(&self) -> bool {
        !self.snap_grid.is_off()
            && !self.snap_modifier.get()
            && self.effective_revision() == self.revision
    }

    pub(super) fn aligned_frame(&self, frame: u64, width: f32) -> Option<u64> {
        if !self.alignment_enabled() {
            return None;
        }
        self.group
            .borrow()
            .landmarks
            .nearest(frame, self.viewport(), width)
    }

    pub(in crate::editor) fn alignment_guide(&self, project: &hex_project::Project) -> Option<u64> {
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
            .frames
            .binary_search(&frame)
            .ok()
            .map(|_| frame)
    }
}
