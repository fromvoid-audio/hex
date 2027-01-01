//! A shared time selection across the visible Arrangement automation rows.
//! Geometry is collected during layout/paint, edits use stable project identities.
use super::*;
use crate::editor::viewport::Viewport;
use crate::theme;
use gpui::{Bounds, Window, point, px, rgb, size};
use hex_project::{GainPoint, TrackId};
use std::cell::RefCell;

mod edit;
mod gesture;
use edit::{Curve, PendingGroup};
use gesture::Drag;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::editor) enum Lane {
    Device(Target),
    Volume(TrackId),
}

#[derive(Clone, Debug)]
pub(in crate::editor) struct Span {
    lanes: Vec<Lane>,
    start: BeatTime,
    end: BeatTime,
}

impl Span {
    fn contains(&self, beat: BeatTime) -> bool {
        self.start <= beat && beat < self.end
    }

    fn duration(&self) -> u64 {
        self.end.raw() - self.start.raw()
    }

    fn at(&self, start: BeatTime) -> Option<Self> {
        Some(Self {
            start,
            end: BeatTime::from_raw(start.raw().checked_add(self.duration())?),
            lanes: self.lanes.clone(),
        })
    }

    pub(super) fn current(&self, project: &Project, generation: u64) -> bool {
        self.lanes.iter().all(|lane| match lane {
            Lane::Device(t) => t.current(project, generation).is_some(),
            Lane::Volume(id) => project.track(*id).is_some(),
        })
    }

    pub(super) fn zoom(&self) -> (BeatTime, BeatTime, Option<TrackId>) {
        let track = match self.lanes.first() {
            Some(Lane::Volume(id)) => Some(*id),
            Some(Lane::Device(Target {
                owner: Owner::Track(id),
                ..
            })) => Some(*id),
            _ => None,
        };
        (self.start, self.end, track)
    }
}

#[derive(Default)]
pub(in crate::editor) struct Group {
    rows: RefCell<Vec<(Lane, f32, f32)>>,
    pub(in crate::editor) span: Option<Span>,
    pub(super) drag: Option<Drag>,
    pub(super) pending: Option<PendingGroup>,
    pub(super) clipboard: Option<edit::CopyBuffer>,
}

impl Group {
    pub(in crate::editor) fn multiple(&self) -> bool {
        self.span.as_ref().is_some_and(|span| span.lanes.len() > 1)
    }

    pub(in crate::editor) fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub(super) fn begin_frame(&mut self) {
        self.rows.get_mut().clear();
    }

    pub(in crate::editor) fn register(&self, lane: Lane, bounds: Bounds<Pixels>) {
        if bounds.size.height > px(0.) && bounds.size.width > px(0.) {
            self.rows
                .borrow_mut()
                .push((lane, bounds.top().into(), bounds.bottom().into()));
        }
    }

    /// Recompute from the press on every move, so reversing direction shrinks
    /// the selection. A preview and a row can address the same envelope.
    pub(in crate::editor) fn select(
        &mut self,
        anchor: Lane,
        y: f32,
        to: f32,
        start: BeatTime,
        end: BeatTime,
    ) -> bool {
        let mut lanes = vec![anchor];
        for &(lane, top, bottom) in self.rows.get_mut().iter() {
            if top <= y.max(to) && bottom > y.min(to) && !lanes.contains(&lane) {
                lanes.push(lane);
            }
        }
        let multiple = lanes.len() > 1;
        self.span = (multiple || matches!(anchor, Lane::Volume(_))).then_some(Span {
            lanes,
            start: start.min(end),
            end: start.max(end),
        });
        multiple
    }

    pub(in crate::editor) fn range(&self, lane: Lane) -> Option<(BeatTime, BeatTime)> {
        let span = self.span.as_ref()?;
        span.lanes.contains(&lane).then_some((span.start, span.end))
    }

    pub(super) fn device_points(
        &self,
        matches: impl Fn(Target) -> bool,
    ) -> Option<&[AutomationPoint]> {
        self.preview().iter().find_map(|curve| match curve {
            Curve::Device(target, points) if matches(*target) => Some(points.as_slice()),
            _ => None,
        })
    }

    pub(in crate::editor) fn volume_points(&self, track: TrackId) -> Option<&[GainPoint]> {
        self.preview().iter().find_map(|curve| match curve {
            Curve::Volume(id, points) if *id == track => Some(points.as_slice()),
            _ => None,
        })
    }

    fn preview(&self) -> &[Curve] {
        self.drag
            .as_ref()
            .map(|drag| drag.preview.as_slice())
            .or_else(|| {
                self.pending
                    .as_ref()
                    .map(|pending| pending.curves.as_slice())
            })
            .unwrap_or_default()
    }
}

pub(in crate::editor) fn paint_band(
    bounds: Bounds<Pixels>,
    left: f32,
    right: f32,
    theme: theme::ActiveTheme,
    window: &mut Window,
) {
    let x = left.max(bounds.left().into());
    let end = right.min(bounds.right().into());
    if end > x {
        let color = gpui::Hsla::from(rgb(theme::time_selection_fill(theme)))
            .opacity(theme::TIME_SELECTION_OPACITY);
        window.paint_quad(gpui::fill(
            Bounds::new(
                point(px(x), bounds.top()),
                size(px(end - x), bounds.size.height),
            ),
            color,
        ));
    }
}
