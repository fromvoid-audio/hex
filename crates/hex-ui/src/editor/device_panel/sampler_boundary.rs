//! Original-frame and envelope pointer drafts. Release transfers the value to the existing
//! sampler parameter serial; input cancellation never cancels an admitted edit.
//! The Window lease owns only the held handle, independently of that serial.
use super::*;
use hex_engine::SamplerParameter;

pub(super) fn handle(start: bool, fraction: f64, enabled: bool) -> Div {
    let selector = if start {
        "sampler-source-start-handle"
    } else {
        "sampler-source-end-handle"
    };
    hex_widgets::region_edge_handle(
        selector,
        fraction,
        RULER_HEIGHT,
        hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX * 2.0,
        enabled,
    )
}

pub(super) struct Gesture {
    source: SourceTarget,
    target: crate::editor::sampler_parameter::Target,
    parameter: SamplerParameter,
    bounds: Bounds<Pixels>,
    original: f64,
    value: f64,
    invalid: bool,
    draft: Draft,
}

enum Draft {
    Frame(hex_widgets::RegionDragDraft<()>),
    Envelope(super::envelope::Drag),
}

impl Draft {
    fn cursor(&self) -> gpui::CursorStyle {
        match self {
            Self::Envelope(drag) if drag.vertical() => gpui::CursorStyle::ResizeRow,
            _ => gpui::CursorStyle::ResizeColumn,
        }
    }
}

pub(in crate::editor) fn cancel(view: &mut EditorView) -> bool {
    view.device_panel.sampler_cursor.boundary.take().is_some()
}

pub(super) fn reconcile(view: &mut EditorView) {
    if view
        .device_panel
        .sampler_cursor
        .boundary
        .as_ref()
        .is_some_and(|g| !g.source.current(view) || !g.target.current(view) || view.edit_pending())
    {
        cancel(view);
    }
}

pub(in crate::editor) fn preview(
    view: &EditorView,
    owner: hex_session::service::SamplerParameterOwner,
    device: DeviceId,
    parameter: SamplerParameter,
) -> Option<f64> {
    view.device_panel
        .sampler_cursor
        .boundary
        .as_ref()
        .filter(|g| {
            g.source.owner == owner
                && g.source.device == device
                && g.parameter == parameter
                && g.target.current(view)
        })
        .map(|g| g.value)
}

pub(super) fn begin(
    view: &mut EditorView,
    source: SourceTarget,
    bounds: Bounds<Pixels>,
    position: gpui::Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) -> bool {
    if view.edit_pending()
        || !source.current(view)
        || ![
            bounds.left(),
            bounds.top(),
            bounds.size.width,
            bounds.size.height,
            position.x,
            position.y,
        ]
        .into_iter()
        .all(|n| f32::from(n).is_finite())
        || bounds.size.width <= px(0.0)
        || bounds.size.height <= px(0.0)
    {
        return false;
    }
    let Some(device) = view.state.as_ref().and_then(|state| match source.owner {
        hex_session::service::SamplerParameterOwner::Track(track) => {
            state.project.track(track)?.instrument()
        }
        hex_session::service::SamplerParameterOwner::Source(source) => {
            Some(state.project.native_source(source)?.instrument())
        }
    }) else {
        return false;
    };
    let parameter_at =
        |parameter| hex_engine::sampler_parameter_value_on_control(parameter, device.state()).ok();
    // Keep coincident trim and loop edges independently reachable.
    let (left, right) = if position.y >= bounds.bottom() - px(LOOP_LANE)
        && parameter_at(SamplerParameter::LoopEnabled).is_some()
    {
        (
            SamplerParameter::LoopStartFrame,
            SamplerParameter::LoopEndFrame,
        )
    } else {
        (SamplerParameter::StartFrame, SamplerParameter::EndFrame)
    };
    let (Some(start), Some(end)) = (parameter_at(left), parameter_at(right)) else {
        return false;
    };
    let Some(span) = hex_widgets::RegionSpan::from_frames(start, end, source.frames) else {
        return false;
    };
    let x = f32::from(position.x - bounds.left());
    let width = f32::from(bounds.size.width);
    let Some(edge) = hex_widgets::hit_test_region_edge(
        span,
        x,
        width,
        hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX,
    ) else {
        return false;
    };
    let (parameter, value, original_fraction) = match edge {
        hex_widgets::RegionEdge::Start => (left, start, span.start()),
        hex_widgets::RegionEdge::End => (right, end, span.end()),
    };
    let Some(draft) = hex_widgets::RegionDragDraft::begin(
        (),
        edge,
        f32::from(position.x),
        original_fraction,
        hex_widgets::REGION_DRAG_DEADZONE_PX,
    ) else {
        return false;
    };
    let Some(target) = view.sampler_boundary_target(source.owner, source.device, parameter) else {
        return true;
    };
    capture(
        view,
        Gesture {
            source,
            target,
            parameter,
            bounds,
            original: value,
            value,
            invalid: false,
            draft: Draft::Frame(draft),
        },
        window,
        cx,
    )
}

pub(super) fn begin_envelope(
    view: &mut EditorView,
    source: SourceTarget,
    bounds: Bounds<Pixels>,
    drag: super::envelope::Drag,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    if view.edit_pending()
        || !source.current(view)
        || view.tracks.gain_lane.draft.is_some()
        || view.tracks.gain_lane.numeric_draft_active()
    {
        return;
    }
    let Some(state) = &view.state else { return };
    let parameter = drag.parameter;
    let target = crate::editor::sampler_parameter::Target::new(
        source.generation,
        state.revision,
        source.owner,
        source.device,
        parameter,
    );
    let value = drag.original;
    capture(
        view,
        Gesture {
            source,
            target,
            parameter,
            bounds,
            original: value,
            value,
            invalid: false,
            draft: Draft::Envelope(drag),
        },
        window,
        cx,
    );
}

fn capture(
    view: &mut EditorView,
    gesture: Gesture,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) -> bool {
    let Gesture {
        source,
        target,
        bounds,
        ..
    } = gesture;
    let owner = cx.entity().downgrade();
    let cancelled = owner.clone();
    if !window.capture_pointer(
        cx.entity_id(),
        MouseButton::Left,
        gesture.draft.cursor(),
        move |event, window, cx| {
            let moved = event.downcast_ref::<gpui::MouseMoveEvent>();
            let released = event
                .downcast_ref::<gpui::MouseUpEvent>()
                .filter(|e| e.button == MouseButton::Left);
            if moved.is_none() && released.is_none() {
                return;
            }
            let _ = owner.update(cx, |view, cx| {
                if !owns(view, source, target) {
                    return;
                }
                if !view.audio_detail.clip_view_open
                    || !view.device_panel.active
                    || !view.focus.is_focused(window)
                {
                    cancel(view);
                } else if let Some(event) = moved {
                    move_pointer(view, bounds, event, cx);
                } else if let Some(event) = released {
                    release(view, bounds, event.position, cx);
                }
                cx.notify();
            });
        },
        move |_, cx| {
            let _ = cancelled.update(cx, |view, cx| {
                if owns(view, source, target) {
                    cancel(view);
                    cx.notify();
                }
            });
        },
        cx,
    ) {
        // The handle was hit, but another owner retained input. Do not stamp a
        // cursor or construct a draft after refused admission.
        return true;
    }
    view.device_panel.sampler_cursor.boundary = Some(gesture);
    cx.notify();
    true
}

fn owns(
    view: &EditorView,
    source: SourceTarget,
    target: crate::editor::sampler_parameter::Target,
) -> bool {
    view.device_panel
        .sampler_cursor
        .boundary
        .as_ref()
        .is_some_and(|g| g.source == source && g.target == target)
}

/// Read-only witness: geometry/source changes retire the input lease after draw.
pub(super) fn renew(
    view: &EditorView,
    bounds: Bounds<Pixels>,
    owner: gpui::EntityId,
    window: &mut Window,
) {
    if view.audio_detail.clip_view_open
        && view.device_panel.active
        && view.focus.is_focused(window)
        && let Some(g) = view.device_panel.sampler_cursor.boundary.as_ref()
        && g.bounds == bounds
        && g.source.current(view)
        && g.target.current(view)
        && !view.edit_pending()
    {
        window.renew_pointer_capture(owner, g.draft.cursor());
    }
}

fn update(view: &mut EditorView, bounds: Bounds<Pixels>, position: gpui::Point<Pixels>) -> bool {
    let Some(mut gesture) = view.device_panel.sampler_cursor.boundary.take() else {
        return false;
    };
    if gesture.bounds != bounds
        || !gesture.source.current(view)
        || !gesture.target.current(view)
        || view.edit_pending()
    {
        view.error = Some("sampler boundary changed · drag canceled".into());
        return true;
    }
    let width = f32::from(bounds.size.width);
    if !f32::from(position.y).is_finite() {
        view.error = Some("sampler boundary geometry is unavailable".into());
        return true;
    }
    let draft = match &mut gesture.draft {
        Draft::Envelope(drag) => {
            if let Some(value) = drag.value(position) {
                gesture.value = value;
                view.device_panel.sampler_cursor.boundary = Some(gesture);
            }
            return true;
        }
        Draft::Frame(draft) => draft,
    };
    let fraction = match draft.update((), f32::from(position.x), width) {
        Ok(hex_widgets::RegionDragUpdate::WithinDeadzone) => {
            view.device_panel.sampler_cursor.boundary = Some(gesture);
            return true;
        }
        Ok(hex_widgets::RegionDragUpdate::Moved(fraction)) => fraction,
        Err(_) => {
            view.error = Some("sampler boundary geometry is unavailable".into());
            return true;
        }
    };
    let frame =
        ((fraction * gesture.source.frames as f64).round() as u64).min(gesture.source.frames);
    match view.validate_sampler_boundary(gesture.target, frame) {
        Ok(()) => {
            gesture.value = frame as f64;
            gesture.invalid = false;
        }
        Err(error) => {
            gesture.invalid = true;
            view.error = Some(error.to_string().into());
        }
    }
    view.device_panel.sampler_cursor.boundary = Some(gesture);
    true
}

pub(super) fn move_pointer(
    view: &mut EditorView,
    bounds: Bounds<Pixels>,
    event: &gpui::MouseMoveEvent,
    _: &mut Context<EditorView>,
) -> bool {
    if view.device_panel.sampler_cursor.boundary.is_none() {
        return false;
    }
    if event.pressed_button != Some(MouseButton::Left) {
        return cancel(view);
    }
    update(view, bounds, event.position)
}

pub(super) fn release(
    view: &mut EditorView,
    bounds: Bounds<Pixels>,
    position: gpui::Point<Pixels>,
    _: &mut Context<EditorView>,
) -> bool {
    if !update(view, bounds, position) {
        return false;
    }
    if let Some(gesture) = view.device_panel.sampler_cursor.boundary.take() {
        if matches!(gesture.draft, Draft::Envelope(_)) {
            if gesture.value != gesture.original {
                view.submit_sampler_parameter(gesture.target, gesture.value);
            }
        } else if !gesture.invalid && gesture.value != gesture.original {
            view.submit_sampler_boundary(gesture.target, gesture.value as u64);
        } else if !gesture.invalid {
            view.device_panel.sampler_cursor.cursor = Some((gesture.source, gesture.value as u64));
        }
    }
    true
}

pub(super) fn cursor_action(
    view: &EditorView,
    parameter: SamplerParameter,
    cx: &mut Context<EditorView>,
) -> gpui::Stateful<Div> {
    let start = parameter == SamplerParameter::StartFrame;
    let enabled = view
        .device_panel
        .sampler_cursor
        .cursor
        .is_some_and(|(target, _)| target.current(view));
    let selector = if start {
        "sampler-start-at-cursor"
    } else {
        "sampler-end-at-cursor"
    };
    hex_widgets::action(
        theme::text(if start { "[←" } else { "→]" }),
        theme::action_style(&*cx),
    )
    .id(selector)
    .debug_selector(move || selector.into())
    .w(px(24.0))
    .h(px(RULER_HEIGHT))
    .when(!enabled, |button| button.cursor_default().opacity(0.4))
    .tooltip(move |_, cx| {
        cx.new(|_| crate::editor::transport::MiniTooltip {
            kind: crate::tooltips::Kind::Identification,
            description: theme::text(if start {
                "set sample start at cursor"
            } else {
                "set sample end at cursor"
            }),
        })
        .into()
    })
    .on_mouse_down(
        MouseButton::Left,
        cx.listener(move |view, _, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
            if !enabled || view.edit_pending() {
                return;
            }
            if enabled
                && let Some((source, frame)) = view
                    .device_panel
                    .sampler_cursor
                    .cursor
                    .filter(|(source, _)| source.current(view))
                && let Some(target) =
                    view.sampler_boundary_target(source.owner, source.device, parameter)
            {
                view.submit_sampler_boundary(target, frame);
            }
            view.focus.focus(window);
            cx.notify();
        }),
    )
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "sampler_boundary_tests.rs"]
mod tests;
