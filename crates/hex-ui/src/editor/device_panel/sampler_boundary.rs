//! Original-frame and envelope pointer drafts. Release transfers the value to the existing
//! sampler parameter serial or the selected pad’s rack edit barrier; input cancellation never cancels an admitted edit.
//! The Window lease owns only the held handle, independently of that serial.
use super::*;
use hex_engine::SamplerParameter;

pub(super) fn handle(start: bool, fraction: f64, bottom: f32, enabled: bool) -> Div {
    let selector = if start {
        "sampler-source-start-handle"
    } else {
        "sampler-source-end-handle"
    };
    hex_widgets::region_edge_handle(
        selector,
        fraction,
        bottom,
        hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX * 2.0,
        enabled,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditTarget {
    Direct(crate::editor::sampler_parameter::Target),
    DirectSlice(hex_session::service::SamplerParameterOwner, DeviceId),
    Pad(drum_panel::Target, SamplerParameter),
}

impl EditTarget {
    fn current(self, view: &EditorView) -> bool {
        match self {
            Self::Direct(t) => t.current(view),
            Self::DirectSlice(owner, device) => {
                SourceTarget::resolve(view, owner, device).is_some()
            }
            Self::Pad(t, _) => t.sampler(view).is_some(),
        }
    }
    fn submit(self, view: &mut EditorView, value: f64, frame: bool, cx: &mut Context<EditorView>) {
        match self {
            Self::Direct(t) if frame => view.submit_sampler_boundary(t, value as u64),
            Self::Direct(t) => view.submit_sampler_parameter(t, value),
            Self::DirectSlice(_, _) => {}
            Self::Pad(t, p) => t.submit(view, p, value, cx),
        }
    }
}

impl SourceTarget {
    fn frame_target(self, view: &mut EditorView, p: SamplerParameter) -> Option<EditTarget> {
        match self.destination {
            Destination::Direct(owner, device) => view
                .sampler_boundary_target(owner, device, p)
                .map(EditTarget::Direct),
            Destination::Pad(t) => Some(EditTarget::Pad(t, p)),
        }
    }
}

pub(super) struct Gesture {
    source: SourceTarget,
    target: EditTarget,
    parameter: SamplerParameter,
    bounds: Bounds<Pixels>,
    original: f64,
    value: f64,
    invalid: bool,
    set_error: bool,
    draft: Draft,
}

enum Draft {
    Frame(hex_widgets::RegionDragDraft<()>),
    Slice {
        index: usize,
        min_frame: u64,
        max_frame: u64,
        draft: hex_widgets::RegionDragDraft<()>,
    },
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
    preview_for(view, Destination::Direct(owner, device))
        .filter(|(p, _)| *p == parameter)
        .map(|(_, value)| value)
}

pub(super) fn preview_for(
    view: &EditorView,
    destination: Destination,
) -> Option<(SamplerParameter, f64)> {
    view.device_panel
        .sampler_cursor
        .boundary
        .as_ref()
        .filter(|g| {
            g.source.destination == destination
                && g.target.current(view)
                && !matches!(g.draft, Draft::Slice { .. })
        })
        .map(|g| (g.parameter, g.value))
}

pub(in crate::editor) fn slice_preview(
    view: &EditorView,
    owner: hex_session::service::SamplerParameterOwner,
    device: DeviceId,
) -> Option<(usize, usize)> {
    view.device_panel
        .sampler_cursor
        .boundary
        .as_ref()
        .filter(|g| {
            g.source.destination == Destination::Direct(owner, device) && g.target.current(view)
        })
        .and_then(|g| match g.draft {
            Draft::Slice { index, .. } => Some((index, g.value.round().max(0.0) as usize)),
            _ => None,
        })
}

pub(super) fn hit_test_slice_marker(
    starts: &[usize],
    frames: u64,
    x: f32,
    width: f32,
) -> Option<usize> {
    if frames == 0 || width <= 0.0 || starts.len() <= 1 {
        return None;
    }
    let mut best: Option<(usize, f32)> = None;
    for (index, &frame) in starts.iter().enumerate().skip(1) {
        let marker_x = (frame as f64 / frames as f64) as f32 * width;
        let dist = (x - marker_x).abs();
        if dist <= hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX
            && best.is_none_or(|(_, best_dist)| dist < best_dist)
        {
            best = Some((index, dist));
        }
    }
    best.map(|(index, _)| index)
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
    let Some(device) = (match source.destination {
        Destination::Direct(_, id) => view
            .state
            .as_ref()
            .and_then(|s| s.project.device(id))
            .map(|d| d.state()),
        Destination::Pad(t) => t.sampler(view),
    }) else {
        return false;
    };
    let parameter_at = |p| hex_engine::sampler_parameter_value_on_control(p, device).ok();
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
    if let Some(edge) =
        hex_widgets::hit_test_region_edge(span, x, width, hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX)
    {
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
        let Some(target) = source.frame_target(view, parameter) else {
            return true;
        };
        return capture(
            view,
            Gesture {
                source,
                target,
                parameter,
                bounds,
                original: value,
                value,
                invalid: false,
                set_error: false,
                draft: Draft::Frame(draft),
            },
            window,
            cx,
        );
    }
    if let Destination::Direct(owner, device_id) = source.destination
        && let Ok(Some((_, starts))) = hex_engine::sampler_slices_on_control(device)
        && let Some(index) = hit_test_slice_marker(&starts, source.frames, x, width)
    {
        let current = starts[index] as u64;
        let min_frame = (starts[index - 1] as u64).saturating_add(1);
        let next = starts
            .get(index + 1)
            .copied()
            .unwrap_or(end.round().max(0.0) as usize) as u64;
        let max_frame = next.saturating_sub(1);
        view.device_panel.sampler_cursor.selected_slice = Some((source, index));
        if min_frame > max_frame {
            return true;
        }
        let original_fraction = current as f64 / source.frames as f64;
        let Some(draft) = hex_widgets::RegionDragDraft::begin(
            (),
            hex_widgets::RegionEdge::Start,
            f32::from(position.x),
            original_fraction,
            hex_widgets::REGION_DRAG_DEADZONE_PX,
        ) else {
            return false;
        };
        return capture(
            view,
            Gesture {
                source,
                target: EditTarget::DirectSlice(owner, device_id),
                parameter: SamplerParameter::SliceBaseNote,
                bounds,
                original: current as f64,
                value: current as f64,
                invalid: false,
                set_error: false,
                draft: Draft::Slice {
                    index,
                    min_frame,
                    max_frame,
                    draft,
                },
            },
            window,
            cx,
        );
    }
    false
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
    let target = match source.destination {
        Destination::Direct(owner, device) => {
            EditTarget::Direct(crate::editor::sampler_parameter::Target::new(
                source.generation,
                state.revision,
                owner,
                device,
                parameter,
            ))
        }
        Destination::Pad(t) => EditTarget::Pad(t, parameter),
    };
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
            set_error: false,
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

fn owns(view: &EditorView, source: SourceTarget, target: EditTarget) -> bool {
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
        Draft::Slice {
            min_frame,
            max_frame,
            draft,
            ..
        } => {
            let fraction = match draft.update((), f32::from(position.x), width) {
                Ok(hex_widgets::RegionDragUpdate::WithinDeadzone) => {
                    view.device_panel.sampler_cursor.boundary = Some(gesture);
                    return true;
                }
                Ok(hex_widgets::RegionDragUpdate::Moved(fraction)) => fraction,
                Err(_) => {
                    view.error = Some("sampler slice geometry is unavailable".into());
                    return true;
                }
            };
            let raw_frame = ((fraction * gesture.source.frames as f64).round() as u64)
                .min(gesture.source.frames);
            let clamped = raw_frame.clamp(*min_frame, *max_frame);
            gesture.value = clamped as f64;
            gesture.invalid = false;
            if gesture.set_error {
                view.error = None;
                gesture.set_error = false;
            }
            view.device_panel.sampler_cursor.boundary = Some(gesture);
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
    let raw_frame =
        ((fraction * gesture.source.frames as f64).round() as u64).min(gesture.source.frames);
    let device_state = match gesture.source.destination {
        Destination::Direct(_, id) => view
            .state
            .as_ref()
            .and_then(|s| s.project.device(id))
            .map(|d| d.state()),
        Destination::Pad(t) => t.sampler(view),
    };
    let frame = clamp_boundary_frame(
        gesture.parameter,
        raw_frame,
        gesture.source.frames,
        device_state,
    );
    let validation = match gesture.target {
        EditTarget::Direct(t) => view.validate_sampler_boundary(t, frame),
        EditTarget::DirectSlice(_, _) => Ok(()),
        EditTarget::Pad(t, p) => t
            .sampler(view)
            .ok_or(hex_engine::Invalid("pad sampler changed"))
            .and_then(|child| {
                hex_engine::patch_sampler_parameter_on_control(p, child, frame as f64).map(|_| ())
            }),
    };
    match validation {
        Ok(()) => {
            gesture.value = frame as f64;
            gesture.invalid = false;
            if gesture.set_error {
                view.error = None;
                gesture.set_error = false;
            }
        }
        Err(error) => {
            gesture.invalid = true;
            gesture.set_error = true;
            view.error = Some(error.to_string().into());
        }
    }
    view.device_panel.sampler_cursor.boundary = Some(gesture);
    true
}

/// Clamp a dragged waveform boundary frame to its legal inclusive domain against
/// the current canonical opposite boundary so drags stop cleanly at adjacent
/// edges instead of erroring or discarding on release.
fn clamp_boundary_frame(
    parameter: SamplerParameter,
    frame: u64,
    total_frames: u64,
    device: Option<&NativeDeviceState>,
) -> u64 {
    let Some(device) = device else {
        return frame;
    };
    let read_u64 = |p| {
        hex_engine::sampler_parameter_value_on_control(p, device)
            .ok()
            .map(|v| v.round().clamp(0.0, total_frames as f64) as u64)
    };
    let start = read_u64(SamplerParameter::StartFrame).unwrap_or(0);
    let end = read_u64(SamplerParameter::EndFrame).unwrap_or(total_frames);
    let loop_on = read_u64(SamplerParameter::LoopEnabled) == Some(1);
    let loop_start = read_u64(SamplerParameter::LoopStartFrame);
    let loop_end = read_u64(SamplerParameter::LoopEndFrame);
    match parameter {
        SamplerParameter::StartFrame => {
            let max_end = end.saturating_sub(1);
            let max_loop = if loop_on {
                loop_start.unwrap_or(max_end)
            } else {
                max_end
            };
            frame.min(max_end.min(max_loop))
        }
        SamplerParameter::EndFrame => {
            let min_start = start.saturating_add(1).min(total_frames);
            let min_loop = if loop_on {
                loop_end.unwrap_or(min_start)
            } else {
                min_start
            };
            frame.clamp(min_start.max(min_loop), total_frames)
        }
        SamplerParameter::LoopStartFrame => {
            let max_end = loop_end.unwrap_or(end).saturating_sub(1);
            frame.clamp(start.min(max_end), max_end)
        }
        SamplerParameter::LoopEndFrame => {
            let min_start = loop_start.unwrap_or(start).saturating_add(1).min(end);
            frame.clamp(min_start, end)
        }
        _ => frame,
    }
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
    cx: &mut Context<EditorView>,
) -> bool {
    if !update(view, bounds, position) {
        return false;
    }
    if let Some(gesture) = view.device_panel.sampler_cursor.boundary.take() {
        match gesture.draft {
            Draft::Envelope(_) => {
                if gesture.value != gesture.original {
                    gesture.target.submit(view, gesture.value, false, cx);
                }
            }
            Draft::Slice { index, .. } => {
                if !gesture.invalid
                    && gesture.value != gesture.original
                    && let EditTarget::DirectSlice(owner, device) = gesture.target
                {
                    view.submit_sampler_slice_edit(
                        owner,
                        device,
                        hex_engine::SamplerSliceEdit::Move {
                            index,
                            frame: gesture.value.round().max(0.0) as usize,
                        },
                    );
                }
            }
            Draft::Frame(_) => {
                if !gesture.invalid && gesture.value != gesture.original {
                    gesture.target.submit(view, gesture.value, true, cx);
                } else if !gesture.invalid {
                    view.device_panel.sampler_cursor.cursor =
                        Some((gesture.source, gesture.value as u64));
                }
            }
        }
    }
    true
}

pub(super) fn cursor_action(
    view: &EditorView,
    parameter: SamplerParameter,
    cx: &Context<EditorView>,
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
        theme::action_style(cx),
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
                && let Some(target) = source.frame_target(view, parameter)
            {
                target.submit(view, frame as f64, true, cx);
            }
            view.focus.focus(window);
            cx.notify();
        }),
    )
}

pub(super) fn slice_add_action(
    view: &EditorView,
    source: SourceTarget,
    starts: &[usize],
    region_start: usize,
    region_end: usize,
    cx: &Context<EditorView>,
) -> gpui::Stateful<Div> {
    let direct = match source.destination {
        Destination::Direct(owner, device) => Some((owner, device)),
        Destination::Pad(_) => None,
    };
    let cursor_frame = view
        .device_panel
        .sampler_cursor
        .cursor
        .filter(|(target, _)| *target == source)
        .map(|(_, frame)| frame as usize)
        .filter(|&frame| {
            frame > region_start && frame < region_end && starts.binary_search(&frame).is_err()
        });
    let fallback_frame = starts
        .iter()
        .enumerate()
        .filter_map(|(i, &start)| {
            let end = starts.get(i + 1).copied().unwrap_or(region_end);
            (end > start + 1).then_some((end - start, start + (end - start) / 2))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, mid)| mid);
    let candidate = cursor_frame.or(fallback_frame);
    let enabled = direct.is_some()
        && candidate.is_some()
        && starts.len() < hex_devices::sampler::MAX_SLICES
        && !view.edit_pending();
    hex_widgets::action(theme::text("+slice"), theme::action_style(cx))
        .id("sampler-slice-add")
        .debug_selector(|| "sampler-slice-add".into())
        .px(px(4.0))
        .h(px(RULER_HEIGHT))
        .when(!enabled, |button| button.cursor_default().opacity(0.4))
        .tooltip(|_, cx| {
            cx.new(|_| crate::editor::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: theme::text("add slice at cursor or largest slice midpoint"),
            })
            .into()
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, _, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                if enabled
                    && let Some((owner, device)) = direct
                    && let Some(frame) = candidate
                {
                    view.submit_sampler_slice_edit(
                        owner,
                        device,
                        hex_engine::SamplerSliceEdit::Add { frame },
                    );
                }
                view.focus.focus(window);
                cx.notify();
            }),
        )
}

pub(super) fn slice_remove_action(
    view: &EditorView,
    source: SourceTarget,
    starts_len: usize,
    cx: &Context<EditorView>,
) -> gpui::Stateful<Div> {
    let direct = match source.destination {
        Destination::Direct(owner, device) => Some((owner, device)),
        Destination::Pad(_) => None,
    };
    let selected = view
        .device_panel
        .sampler_cursor
        .selected_slice
        .filter(|(target, index)| *target == source && *index > 0 && *index < starts_len)
        .map(|(_, index)| index)
        .or_else(|| (starts_len > 1).then_some(starts_len - 1));
    let enabled = direct.is_some() && selected.is_some() && !view.edit_pending();
    hex_widgets::action(theme::text("-slice"), theme::action_style(cx))
        .id("sampler-slice-remove")
        .debug_selector(|| "sampler-slice-remove".into())
        .px(px(4.0))
        .h(px(RULER_HEIGHT))
        .when(!enabled, |button| button.cursor_default().opacity(0.4))
        .tooltip(|_, cx| {
            cx.new(|_| crate::editor::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: theme::text("remove selected slice marker"),
            })
            .into()
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, _, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                if enabled
                    && let Some((owner, device)) = direct
                    && let Some(index) = selected
                {
                    view.device_panel.sampler_cursor.selected_slice = None;
                    view.submit_sampler_slice_edit(
                        owner,
                        device,
                        hex_engine::SamplerSliceEdit::Remove { index },
                    );
                }
                view.focus.focus(window);
                cx.notify();
            }),
        )
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "sampler_boundary_tests.rs"]
mod tests;
