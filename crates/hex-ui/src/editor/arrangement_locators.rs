//! Arrangement locator projection, hit targets, and revision-bound pointer input.
//! Only visible markers are painted. A released move retains its final position
//! until its own ordered worker terminal replaces it with canonical state.
//! Accepted adds paint immediately at the requested frame. Matched committed
//! views supply identities before the ordered terminal installs canonical state.
use super::{
    EditorMode, EditorView, ViewState, browser_input,
    pending_edit::{Disposition, Receipt},
    viewport::Viewport,
};
use crate::theme;
use gpui::{
    Context, Div, Entity, FocusHandle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Subscription, Window, canvas, div, prelude::*, px, relative, rgb,
};
use hex_project::{ArrangementLocatorAppearance, Command, LocatorId, Project};
use hex_session::service::{Event, Request};
use std::sync::{Arc, Weak, atomic::Ordering::Acquire};

const HEIGHT: f32 = 18.0;
const DRAG_THRESHOLD: f32 = 3.0;

#[derive(Clone, Copy)]
struct Source {
    generation: u64,
    revision: u64,
    id: LocatorId,
}

impl Source {
    fn current(self, view: &EditorView) -> bool {
        self.generation == view.project_generation
            && view.mode == EditorMode::Arrangement
            // A scene edit still being applied shows frames the project does not have yet.
            && view.pending_section_layout().is_none()
            && view.locator_state().is_some_and(|state| {
                self.revision == state.revision
                    && state.project.arrangement_locator(self.id).is_some()
            })
    }
}

struct Drag {
    source: Source,
    viewport: Viewport,
    width: f32,
    pointer: gpui::Point<gpui::Pixels>,
    frame: u64,
    preview: u64,
    moved: bool,
    play_on_release: bool,
}

struct Pending {
    receipt: Receipt,
    id: LocatorId,
    frame: u64,
}

struct PendingAdd {
    receipt: Receipt,
    frame: u64,
}

impl PendingAdd {
    fn matches(&self, request: &Request) -> bool {
        let Request::Edit(command) = request else {
            return false;
        };
        self.receipt.is_queued()
            && matches!(
                command.as_section(),
                Some(hex_project::SectionCommand::AddArrangementLocator { frame })
                    if *frame == self.frame
            )
    }
}

struct NameEdit {
    source: Source,
    input: Entity<hex_widgets::TextInput>,
    _blur: Subscription,
}

pub(super) struct Locators {
    focus: FocusHandle,
    selected: Option<(u64, LocatorId)>,
    delete_after_cancel: Option<Source>,
    review_frames: std::collections::BTreeSet<u64>,
    marker_receipt: Option<Receipt>,
    saved_markers: Vec<u64>,
    review_handle_bounds: Vec<gpui::Bounds<gpui::Pixels>>,
    main_handle_bounds: Vec<gpui::Bounds<gpui::Pixels>>,
    review_key: review_markers::ReviewMarkerKey,
    review_hover: Option<(u64, &'static str)>,
    cache: Option<(Weak<Project>, Vec<ArrangementLocatorAppearance>)>,
    drag: Option<Drag>,
    pending: Option<Pending>,
    adds: Vec<PendingAdd>,
    committed: Option<Arc<ViewState>>,
    name: Option<NameEdit>,
    review: Option<reviews::Draft>,
    promotion: Option<reviews::Promotion>,
}

impl Locators {
    pub(super) fn new(cx: &mut Context<EditorView>) -> Self {
        Self {
            focus: cx.focus_handle(),
            selected: None,
            delete_after_cancel: None,
            review_frames: Default::default(),
            marker_receipt: None,
            saved_markers: Vec::new(),
            review_handle_bounds: Vec::new(),
            main_handle_bounds: Vec::new(),
            review_key: review_markers::ReviewMarkerKey::default(),
            review_hover: None,
            cache: None,
            drag: None,
            pending: None,
            adds: Vec::new(),
            committed: None,
            name: None,
            review: None,
            promotion: None,
        }
    }

    pub(in crate::editor) fn clear_review_key(&mut self) -> bool {
        !matches!(self.take_review_key(), review_markers::ReviewMarkerKey::Up)
    }

    pub(super) fn cancel_drag(&mut self) -> bool {
        self.drag.take().is_some()
    }

    pub(super) fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub(super) fn clear_selected(&mut self) {
        self.selected = None;
    }

    pub(super) fn naming(&self) -> bool {
        self.name.is_some() || self.review.is_some()
    }

    fn visible(&self, viewport: Viewport) -> &[ArrangementLocatorAppearance] {
        let Some((_, rows)) = &self.cache else {
            return &[];
        };
        let Some(end) = viewport.end() else {
            return &[];
        };
        let first = rows.partition_point(|locator| locator.frame < viewport.start);
        let last = rows.partition_point(|locator| locator.frame < end);
        &rows[first..last]
    }

    fn preview_frame(&self, id: LocatorId, frame: u64) -> u64 {
        if let Some(drag) = &self.drag
            && drag.source.id == id
        {
            return drag.preview;
        }
        self.pending
            .as_ref()
            .filter(|pending| pending.id == id)
            .map_or(frame, |pending| pending.frame)
    }

    pub(super) fn matches(&self, request: &Request) -> bool {
        let Request::Edit(command) = request else {
            return false;
        };
        self.marker_receipt.as_ref().is_some_and(|receipt| receipt.is_queued()
            && matches!(command.as_section(), Some(hex_project::SectionCommand::SetReviewMarkers(frames))
                if frames.iter().eq(self.review_frames.iter())))
        || self.promotion.as_ref().is_some_and(|p| p.matches(command))
            || self.pending.as_ref().is_some_and(|pending| {
                pending.receipt.is_queued()
                    && matches!(
                        command.as_section(),
                        Some(hex_project::SectionCommand::MoveArrangementLocator { locator, frame })
                            if *locator == pending.id && *frame == pending.frame
                    )
            })
    }

    pub(super) fn submitted(&mut self, pending_requests: usize) {
        if let Some(receipt) = &mut self.marker_receipt {
            receipt.submitted(pending_requests);
        }
        if let Some(p) = &mut self.promotion {
            p.receipt.submitted(pending_requests);
        }
        if let Some(pending) = &mut self.pending {
            pending.receipt.submitted(pending_requests);
        }
    }

    pub(super) fn refuse(&mut self) -> bool {
        let markers = self.marker_receipt.take().is_some();
        if markers {
            self.review_frames = self.saved_markers.iter().copied().collect();
        }
        markers | self.pending.take().is_some() | self.promotion.take().is_some()
    }

    pub(super) fn queued_add_frame(&self, request: &Request) -> Option<u64> {
        self.adds
            .iter()
            .find(|add| add.matches(request))
            .map(|add| add.frame)
    }

    pub(super) fn add_submitted(&mut self, frame: u64, pending_requests: usize) {
        if let Some(add) = self.adds.iter_mut().find(|add| add.frame == frame) {
            add.receipt.submitted(pending_requests);
        }
    }

    pub(super) fn refuse_add(&mut self, frame: u64) -> bool {
        let before = self.adds.len();
        self.adds.retain(|add| add.frame != frame);
        self.adds.len() != before
    }

    pub(super) fn clear_adds(&mut self) -> bool {
        let adds = !std::mem::take(&mut self.adds).is_empty();
        self.committed.take().is_some() || adds
    }

    fn visible_adds(&self, viewport: Viewport) -> impl Iterator<Item = u64> + '_ {
        let end = viewport.end();
        self.adds.iter().map(|add| add.frame).filter(move |frame| {
            *frame >= viewport.start
                && end.is_some_and(|end| *frame < end)
                && self.cache.as_ref().is_none_or(|(_, rows)| {
                    rows.binary_search_by_key(frame, |locator| locator.frame)
                        .is_err()
                })
        })
    }

    pub(super) fn observe(&mut self, generation: u64, event: &Event) {
        self.observe_promotion(generation, event);
        let frames = event.state.project.review_markers();
        let changed = self.saved_markers != frames;
        if changed {
            self.saved_markers = frames.to_vec();
        }
        let finished = self.marker_receipt.as_mut().is_some_and(|receipt| {
            receipt.observe(
                generation,
                event.project_replaced,
                event.request_complete && !event.plugin_parameter_observation,
            ) != Disposition::Waiting
        });
        if finished || event.project_replaced {
            self.marker_receipt = None;
        }
        if self.marker_receipt.is_none() && (changed || finished || event.project_replaced) {
            self.review_frames = frames.iter().copied().collect();
        }
        if self.pending.as_mut().is_some_and(|pending| {
            pending.receipt.observe(
                generation,
                event.project_replaced,
                event.request_complete && !event.plugin_parameter_observation,
            ) != Disposition::Waiting
        }) {
            self.pending = None;
        }
        self.adds.retain_mut(|add| {
            add.receipt.observe(
                generation,
                event.project_replaced,
                event.request_complete && !event.plugin_parameter_observation,
            ) == Disposition::Waiting
        });
        if event.project_replaced
            || self
                .committed
                .as_ref()
                .is_some_and(|view| event.state.revision >= view.revision)
        {
            self.committed = None;
        }
        if event.project_replaced {
            self.review_handle_bounds.clear();
            self.review_hover = None;
            self.review_key = review_markers::ReviewMarkerKey::Up;
            self.selected = None;
            self.delete_after_cancel = None;
            self.drag = None;
            self.name = None;
            self.review = None;
            self.cache = None;
        }
    }
}

fn position(frame: u64, viewport: Viewport) -> f32 {
    (frame.saturating_sub(viewport.start) as f64 / viewport.length.max(1) as f64) as f32
}

mod actions;
mod render;
mod review_markers;
mod reviews;

#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
