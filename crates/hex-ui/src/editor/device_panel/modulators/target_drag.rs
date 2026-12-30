//! Pointer capture and released depth display for modulation assignments.
//! The project owns routes. A held pointer edits a local depth; one bank
//! replacement on release takes display custody through its worker receipt.
use super::{
    DEFAULT_MAPPING_DEPTH, DevicePanelOwner, Edit, MappingOutput, MappingTarget, ModulationAmount,
    apply,
};
use crate::editor::{
    EditorMode, EditorView,
    pending_edit::{Disposition, Receipt},
};
use gpui::{
    Context, CursorStyle, Div, FocusHandle, InteractiveElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Stateful, Styled, Window, canvas,
};
use hex_project::{
    DeviceAutomationTarget, DeviceId, DeviceModulation, DeviceModulationRoute, ModulationRouteId,
};
use hex_session::service::{Event, Request};

const CURSOR: CursorStyle = CursorStyle::ResizeUpDown;
const DRAG_THRESHOLD: f32 = 4.0;
const PIXELS_PER_UNIT: f32 = 100.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Target {
    pub(super) device: DeviceId,
    pub(super) source: MappingOutput,
    pub(super) mapping: MappingTarget,
}

#[derive(Clone, Copy)]
struct Origin {
    target: Target,
    revision: u64,
    generation: u64,
    owner: Option<DevicePanelOwner>,
    mode: EditorMode,
}

impl Origin {
    fn current(self, view: &EditorView) -> bool {
        let panel_required = !matches!(self.target.mapping, MappingTarget::Mixer(_));
        (!panel_required || (view.audio_detail.clip_view_open && view.device_panel.active))
            && self.generation == view.project_generation
            && (!panel_required || self.owner == view.device_panel.owner)
            && self.mode == view.mode
            && view.device_panel.mapping_source == Some((self.target.device, self.target.source))
            && match self.target.mapping {
                MappingTarget::Vst3(target) => super::vst3_parameters::mapping_target_is_current(
                    view,
                    self.target.device,
                    target,
                ),
                _ => true,
            }
            && view
                .state
                .as_ref()
                .is_some_and(|state| state.revision == self.revision)
    }
}

struct Gesture {
    origin: Origin,
    route: Option<ModulationRouteId>,
    start: Point<Pixels>,
    start_depth: f32,
    depth: f32,
    dragged: bool,
    focus: Option<FocusHandle>,
}

#[derive(Clone, Copy)]
pub(super) struct Depth {
    pub(super) generation: u64,
    pub(super) revision: u64,
    pub(super) device: DeviceId,
    pub(super) route: Option<ModulationRouteId>,
    pub(super) amount: f32,
}

impl Depth {
    fn current(self, view: &EditorView) -> bool {
        view.project_generation == self.generation
            && view
                .state
                .as_ref()
                .is_some_and(|s| s.revision == self.revision)
    }
}

struct Pending {
    target: Option<Target>,
    depth: Depth,
    bank: DeviceModulation,
    receipt: Receipt,
}

impl Pending {
    fn matches(&self, request: &Request) -> bool {
        self.receipt.is_queued()
            && matches!(
                request,
                Request::ReplaceDeviceModulation {
                    project_generation,
                    revision,
                    device,
                    modulation,
                } if *project_generation == self.depth.generation
                    && *revision == self.depth.revision
                    && *device == self.depth.device
                    && modulation == &self.bank
            )
    }
}

#[derive(Default)]
pub(in crate::editor::device_panel) struct State {
    gesture: Option<Gesture>,
    field: Option<Depth>,
    pending: Option<Pending>,
}

impl State {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor::device_panel) fn pending_bank_for_test(
        &self,
    ) -> Option<&DeviceModulation> {
        self.pending.as_ref().map(|pending| &pending.bank)
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor::device_panel) fn is_active_for_test(&self) -> bool {
        self.gesture.is_some()
    }

    fn displayed_depth(&self, view: &EditorView, target: Target) -> Option<f32> {
        self.gesture
            .as_ref()
            .filter(|g| g.origin.target == target && g.origin.current(view) && g.dragged)
            .map(|g| g.depth)
            .or_else(|| {
                self.pending
                    .as_ref()
                    .filter(|p| p.target == Some(target))
                    .map(|p| p.depth.amount)
            })
    }
}

/// Only the visual amount changes. Keep the audible source, range, and
/// other routes intact, including while the worker owns the released edit.
pub(super) fn preview(
    view: &EditorView,
    device: DeviceId,
) -> Option<(ModulationRouteId, ModulationAmount)> {
    let state = &view.device_panel.modulation_target_drag;
    let (route, amount) = if let Some(g) = &state.gesture {
        if !g.dragged || g.origin.target.device != device || !g.origin.current(view) {
            return None;
        }
        (g.route?, g.depth)
    } else {
        let depth = state.pending.as_ref().map(|p| p.depth).or(state.field)?;
        if depth.device != device || !depth.current(view) {
            return None;
        }
        (depth.route?, depth.amount)
    };
    let original = view
        .state
        .as_ref()?
        .project
        .device(device)?
        .modulation()
        .routes()
        .iter()
        .find(|r| r.id == route)?;
    Some((route, super::depth_for_route(original, amount).ok()?))
}

/// A first assignment has no route ID in the audible bank yet. Use the same
/// authoring rules as release, then the exact bank held by the pending receipt.
pub(super) fn new_route(
    view: &EditorView,
    device: DeviceId,
    target: DeviceAutomationTarget,
) -> Option<DeviceModulationRoute> {
    let state = &view.device_panel.modulation_target_drag;
    let matches = |t: Target| {
        t.device == device
            && match t.mapping {
                MappingTarget::Device(id) => target == DeviceAutomationTarget::Parameter(id),
                MappingTarget::Vst3(row) => {
                    target
                        == DeviceAutomationTarget::Vst3 {
                            parameter: row.parameter,
                        }
                }
                _ => false,
            }
    };
    if let Some(g) = &state.gesture {
        let t = g.origin.target;
        if g.route.is_some() || !g.dragged || !matches(t) || !g.origin.current(view) {
            return None;
        }
        let project = &view.state.as_ref()?.project;
        return super::mapping_route(
            project,
            project.device(device)?,
            t.source,
            t.mapping,
            g.depth,
        )
        .ok();
    }
    let pending = state.pending.as_ref()?;
    if pending.depth.route.is_some() || !pending.depth.current(view) || !matches(pending.target?) {
        return None;
    }
    pending.bank.routes().last().copied()
}

pub(super) fn field_event(
    view: &mut EditorView,
    depth: Depth,
    phase: hex_widgets::NumericEventPhase,
    changed: bool,
) {
    use hex_widgets::NumericEventPhase as Phase;
    if !depth.current(view) {
        return;
    }
    let state = &mut view.device_panel.modulation_target_drag;
    match phase {
        Phase::Change => state.field = Some(depth),
        Phase::Cancel | Phase::Commit => {
            state.field = None;
            if phase == Phase::Commit
                && changed
                && let Some(id) = depth.route
            {
                commit(view, depth, None, Edit::SetDepth(id, depth.amount));
            }
        }
        Phase::Begin => {}
    }
}

pub(super) fn displayed_depth(
    view: &EditorView,
    target: Target,
    route: Option<&DeviceModulationRoute>,
) -> Option<f32> {
    view.device_panel
        .modulation_target_drag
        .displayed_depth(view, target)
        .or_else(|| {
            route.map(|route| {
                super::display_route(*route, preview(view, target.device))
                    .amount
                    .get()
            })
        })
}

pub(super) fn attach(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    control: Stateful<Div>,
    target: Target,
    route: Option<&DeviceModulationRoute>,
    revision: u64,
) -> Stateful<Div> {
    let origin = Origin {
        target,
        revision,
        generation: view.project_generation,
        owner: view.device_panel.owner,
        mode: view.mode,
    };
    let route = route.map(|route| (route.id, route.amount.get()));
    let entity = cx.entity();
    control
        .cursor(CURSOR)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                begin(view, event, window, cx, origin, route);
            }),
        )
        .child(
            canvas(
                |_, _, _| (),
                move |_, _, window, cx| {
                    let view = entity.read(cx);
                    if view
                        .device_panel
                        .modulation_target_drag
                        .gesture
                        .as_ref()
                        .is_some_and(|g| {
                            g.origin.target == target
                                && g.origin.current(view)
                                && g.focus == window.focused(cx)
                        })
                    {
                        window.renew_pointer_capture(entity.entity_id(), CURSOR);
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
}

fn begin(
    view: &mut EditorView,
    event: &MouseDownEvent,
    window: &mut Window,
    cx: &mut Context<EditorView>,
    origin: Origin,
    route: Option<(ModulationRouteId, f32)>,
) {
    if !f32::from(event.position.x).is_finite()
        || !f32::from(event.position.y).is_finite()
        || !origin.current(view)
        || view.device_control_pending()
        || view.device_panel.modulation_target_drag.gesture.is_some()
        || view.device_panel.modulation_target_drag.pending.is_some()
    {
        return;
    }
    let entity = cx.entity().downgrade();
    let cancelled = entity.clone();
    if !window.capture_pointer(
        cx.entity_id(),
        MouseButton::Left,
        CURSOR,
        move |input, window, cx| {
            let released = input
                .downcast_ref::<MouseUpEvent>()
                .filter(|event| event.button == MouseButton::Left);
            let position = input
                .downcast_ref::<MouseMoveEvent>()
                .map(|event| event.position)
                .or_else(|| released.map(|event| event.position));
            if let Some(position) = position {
                let _ = entity.update(cx, |view, cx| {
                    update(view, window, cx, position, released.is_some());
                    cx.notify();
                });
            }
        },
        move |_, cx| {
            let _ = cancelled.update(cx, |view, cx| {
                if view.cancel_modulation_target_drag() {
                    cx.notify();
                }
            });
        },
        cx,
    ) {
        return;
    }
    let start_depth = route.map_or(0.0, |(_, depth)| depth);
    view.device_panel.modulation_target_drag.gesture = Some(Gesture {
        origin,
        route: route.map(|(id, _)| id),
        start: event.position,
        start_depth,
        depth: start_depth,
        dragged: false,
        focus: window.focused(cx),
    });
    cx.notify();
}

fn update(
    view: &mut EditorView,
    window: &Window,
    cx: &Context<EditorView>,
    position: Point<Pixels>,
    released: bool,
) {
    let Some(mut gesture) = view.device_panel.modulation_target_drag.gesture.take() else {
        return;
    };
    let delta = f32::from(gesture.start.y - position.y);
    let sideways = f32::from(gesture.start.x - position.x).abs();
    if !gesture.origin.current(view)
        || gesture.focus != window.focused(cx)
        || !delta.is_finite()
        || !sideways.is_finite()
    {
        return;
    }
    gesture.dragged |= delta.abs() >= DRAG_THRESHOLD;
    if gesture.dragged {
        gesture.depth = (gesture.start_depth + delta / PIXELS_PER_UNIT).clamp(-1.0, 1.0);
    }
    if !released {
        view.device_panel.modulation_target_drag.gesture = Some(gesture);
        return;
    }
    let origin = gesture.origin;
    let target = origin.target;
    let (edit, depth) = match gesture.route {
        Some(id) if gesture.depth != gesture.start_depth => {
            (Edit::SetDepth(id, gesture.depth), gesture.depth)
        }
        Some(_) => return,
        None if !gesture.dragged && sideways >= DRAG_THRESHOLD => return,
        None => {
            let depth = if gesture.dragged {
                gesture.depth
            } else {
                DEFAULT_MAPPING_DEPTH
            };
            (Edit::Map(target.source, target.mapping, depth), depth)
        }
    };
    commit(
        view,
        Depth {
            generation: origin.generation,
            revision: origin.revision,
            device: target.device,
            route: gesture.route,
            amount: depth,
        },
        Some(target),
        edit,
    );
}

fn commit(view: &mut EditorView, depth: Depth, target: Option<Target>, edit: Edit) {
    if view.device_panel.modulation_target_drag.pending.is_some() {
        return;
    }
    let Some(state) = view.state.as_ref() else {
        return;
    };
    let bank = match apply(&state.project, depth.device, edit) {
        Ok(bank) => bank,
        Err(error) => {
            view.error = Some(error.0.into());
            return;
        }
    };
    view.device_panel.modulation_target_drag.pending = Some(Pending {
        target,
        depth,
        bank: bank.clone(),
        receipt: Receipt::new(depth.generation),
    });
    if !view.enqueue(Request::ReplaceDeviceModulation {
        project_generation: depth.generation,
        revision: depth.revision,
        device: depth.device,
        modulation: bank,
    }) {
        view.retire_pending_modulation_depth();
    }
}

impl EditorView {
    pub(in crate::editor) fn cancel_modulation_target_drag(&mut self) -> bool {
        // The numeric field owns its own pointer capture and cancellation.
        self.device_panel
            .modulation_target_drag
            .gesture
            .take()
            .is_some()
    }

    pub(in crate::editor) fn pending_modulation_depth_matches(&self, request: &Request) -> bool {
        self.device_panel
            .modulation_target_drag
            .pending
            .as_ref()
            .is_some_and(|p| p.matches(request))
    }

    pub(in crate::editor) fn modulation_depth_submitted(&mut self) {
        if let Some(pending) = &mut self.device_panel.modulation_target_drag.pending {
            pending.receipt.submitted(self.worker_requests_pending);
        }
    }

    pub(in crate::editor) fn retire_pending_modulation_depth(&mut self) -> bool {
        self.device_panel
            .modulation_target_drag
            .pending
            .take()
            .is_some()
    }

    pub(in crate::editor) fn retire_abandoned_modulation_depth(&mut self) -> bool {
        if self
            .device_panel
            .modulation_target_drag
            .pending
            .as_ref()
            .is_some_and(|pending| {
                pending.receipt.is_queued()
                    && !self
                        .queued_requests()
                        .any(|request| pending.matches(request))
            })
        {
            return self.retire_pending_modulation_depth();
        }
        false
    }

    pub(in crate::editor) fn modulation_depth_complete(&mut self, event: &Event) {
        if self
            .device_panel
            .modulation_target_drag
            .pending
            .as_mut()
            .is_some_and(|p| {
                p.receipt.observe(
                    self.project_generation,
                    event.project_replaced,
                    event.request_complete,
                ) != Disposition::Waiting
            })
        {
            self.retire_pending_modulation_depth();
        }
    }
}
