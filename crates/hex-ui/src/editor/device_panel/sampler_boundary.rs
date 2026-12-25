//! Pointer movement auditions the validated draft. Release transfers the value to the existing
//! sampler parameter serial or the selected pad’s rack edit barrier; input cancellation never cancels an admitted edit.
//! The Window lease owns only the held handle, independently of that serial.
use super::*;
use hex_engine::SamplerParameter;

pub(super) fn handle(
    theme: impl theme::ThemeSource,
    start: bool,
    fraction: f64,
    bottom: f32,
    enabled: bool,
) -> Div {
    let selector = if start {
        "sampler-source-start-handle"
    } else {
        "sampler-source-end-handle"
    };
    let tab_selector = if start {
        "sampler-start-tab"
    } else {
        "sampler-end-tab"
    };
    let ink = theme::color_in(theme, theme::PaletteRole::Primary);
    hex_widgets::region_edge_handle(
        selector,
        fraction,
        bottom,
        hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX * 2.0,
        enabled,
    )
    .child(
        div()
            .debug_selector(move || tab_selector.into())
            .absolute()
            .top_0()
            .left(px(hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX - 3.0))
            .w(px(6.0))
            .h(px(10.0))
            .bg(rgb(ink)),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditTarget {
    Direct(crate::editor::sampler_parameter::Target),
    DirectSlice(hex_session::service::SamplerParameterOwner, DeviceId),
    DirectLoopBody(hex_session::service::SamplerParameterOwner, DeviceId),
    Pad(drum_panel::Target, SamplerParameter),
}

impl EditTarget {
    fn current(self, view: &EditorView) -> bool {
        match self {
            Self::Direct(t) => t.current(view),
            Self::DirectSlice(owner, device) | Self::DirectLoopBody(owner, device) => {
                SourceTarget::resolve(view, owner, device).is_some()
            }
            Self::Pad(t, _) => t.sampler(view).is_some(),
        }
    }
    fn submit(self, view: &mut EditorView, value: f64, frame: bool, cx: &mut Context<EditorView>) {
        match self {
            Self::Direct(t) if frame => view.submit_sampler_boundary(t, value as u64),
            Self::Direct(t) => view.submit_sampler_parameter(t, value),
            Self::DirectSlice(_, _) | Self::DirectLoopBody(_, _) => {}
            Self::Pad(t, p) => t.submit(view, p, value, cx),
        }
    }
}

pub(super) fn reset_parameter(
    view: &mut EditorView,
    source: SourceTarget,
    parameter: SamplerParameter,
    cx: &mut Context<EditorView>,
) {
    if view.device_control_pending() || !source.current(view) {
        return;
    }
    let Some(state) = view.state.as_ref() else {
        return;
    };
    let device_state = match source.destination {
        Destination::Direct(_, id) => state.project.device(id).map(|d| d.state()),
        Destination::Pad(t) => t.sampler(view),
    };
    let default_val = match parameter {
        SamplerParameter::StartFrame => 0.0,
        SamplerParameter::EndFrame => source.frames as f64,
        SamplerParameter::LoopStartFrame => device_state
            .and_then(|d| {
                hex_engine::sampler_parameter_value_on_control(SamplerParameter::StartFrame, d).ok()
            })
            .unwrap_or(0.0),
        SamplerParameter::LoopEndFrame => device_state
            .and_then(|d| {
                hex_engine::sampler_parameter_value_on_control(SamplerParameter::EndFrame, d).ok()
            })
            .unwrap_or(source.frames as f64),
        SamplerParameter::LoopCrossfadeMs => 0.0,
        _ => parameter.default_value(),
    };
    match source.destination {
        Destination::Direct(owner, device) => {
            let target = crate::editor::sampler_parameter::Target::new(
                source.generation,
                state.revision,
                owner,
                device,
                parameter,
            );
            if parameter.is_source_frame() {
                view.submit_sampler_boundary(target, default_val.round().max(0.0) as u64);
            } else {
                view.submit_sampler_parameter(target, default_val);
            }
        }
        Destination::Pad(pad) => pad.submit(view, parameter, default_val, cx),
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
    view_range: ViewRange,
    original: f64,
    value: f64,
    last_x: f32,
    effective_x: f32,
    fine: bool,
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
    LoopBody {
        original_start: u64,
        original_end: u64,
        current_start: u64,
        current_end: u64,
        min_start: u64,
        max_end: u64,
        anchor_x: f32,
    },
    Crossfade {
        anchor_x: f32,
        original_ms: f64,
        max_ms: f64,
        reverse: bool,
    },
    Envelope(super::envelope::Drag),
}

impl Draft {
    fn cursor(&self) -> gpui::CursorStyle {
        match self {
            Self::Envelope(drag) if drag.vertical() => gpui::CursorStyle::ResizeRow,
            Self::LoopBody { .. } => gpui::CursorStyle::ClosedHand,
            _ => gpui::CursorStyle::ResizeColumn,
        }
    }
}

pub(in crate::editor) fn cancel(view: &mut EditorView) -> bool {
    if view.device_panel.sampler_cursor.boundary.take().is_some() {
        view.service.audition_sampler_edit(None);
        return true;
    }
    false
}

pub(super) fn reconcile(view: &mut EditorView) {
    if view
        .device_panel
        .sampler_cursor
        .boundary
        .as_ref()
        .is_some_and(|g| {
            !g.source.current(view) || !g.target.current(view) || view.device_control_pending()
        })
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
    let dest = Destination::Direct(owner, device);
    if let Some((start, end)) = loop_body_preview(view, dest) {
        if parameter == SamplerParameter::LoopStartFrame {
            return Some(start as f64);
        }
        if parameter == SamplerParameter::LoopEndFrame {
            return Some(end as f64);
        }
    }
    preview_for(view, dest)
        .filter(|(p, _)| *p == parameter)
        .map(|(_, value)| value)
}

pub(super) fn loop_body_preview(view: &EditorView, destination: Destination) -> Option<(u64, u64)> {
    view.device_panel
        .sampler_cursor
        .boundary
        .as_ref()
        .filter(|g| g.source.destination == destination && g.target.current(view))
        .and_then(|g| match g.draft {
            Draft::LoopBody {
                current_start,
                current_end,
                ..
            } => Some((current_start, current_end)),
            _ => None,
        })
}

pub(super) fn drag_readout(view: &EditorView, destination: Destination) -> Option<String> {
    let g = view
        .device_panel
        .sampler_cursor
        .boundary
        .as_ref()
        .filter(|g| g.source.destination == destination && g.target.current(view))?;
    let rate = f64::from(g.source.rate.max(1));
    let fine_tag = if g.fine { " · fine" } else { "" };
    let body = match &g.draft {
        Draft::Frame(_) => {
            let frame = g.value.round().max(0.0) as u64;
            format!(
                "{} · {frame} frames · {:.3} s",
                g.parameter.label(),
                frame as f64 / rate
            )
        }
        Draft::Slice { index, .. } => {
            let frame = g.value.round().max(0.0) as u64;
            format!(
                "slice {} · {frame} frames · {:.3} s",
                index + 1,
                frame as f64 / rate
            )
        }
        Draft::LoopBody {
            current_start,
            current_end,
            ..
        } => {
            let len_s = current_end.saturating_sub(*current_start) as f64 / rate;
            format!("loop · {current_start}..{current_end} · {len_s:.3} s")
        }
        Draft::Crossfade { .. } => {
            format!("crossfade · {:.2} ms", g.value)
        }
        Draft::Envelope(_) => {
            if g.parameter == SamplerParameter::PitchEnvSemitones {
                format!("pitch · {:+.2} st", g.value)
            } else if matches!(
                g.parameter,
                SamplerParameter::SustainPercent | SamplerParameter::FilterSustainPercent
            ) {
                format!("sustain · {:.1}%", g.value)
            } else if g.value >= 1000.0 {
                format!("{} · {:.2} s", g.parameter.label(), g.value / 1000.0)
            } else {
                format!("{} · {:.1} ms", g.parameter.label(), g.value)
            }
        }
    };
    Some(format!("{body}{fine_tag}"))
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
                && !matches!(g.draft, Draft::Slice { .. } | Draft::LoopBody { .. })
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
    view_range: ViewRange,
    x: f32,
    width: f32,
) -> Option<usize> {
    if frames == 0 || width <= 0.0 || starts.len() <= 1 {
        return None;
    }
    let mut best: Option<(usize, f32)> = None;
    for (index, &frame) in starts.iter().enumerate().skip(1) {
        let raw = frame as f64 / frames as f64;
        if raw < view_range.start || raw > view_range.end() {
            continue;
        }
        let marker_x = view_range.source_to_view(raw) as f32 * width;
        let dist = (x - marker_x).abs();
        if dist <= hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX
            && best.is_none_or(|(_, best_dist)| dist < best_dist)
        {
            best = Some((index, dist));
        }
    }
    best.map(|(index, _)| index)
}

/// Snap a frame index to the lowest-energy / zero-crossing peak bucket within
/// ±64 frames using only the peak-only `OriginalSourceOverview`.
pub(super) fn snap_to_zero_crossing(
    overview: &hex_session::OriginalSourceOverview,
    frame: u64,
    min_frame: u64,
    max_frame: u64,
) -> u64 {
    let total = overview.source_frames();
    if total == 0 || min_frame >= max_frame {
        return frame.clamp(min_frame, max_frame);
    }
    let clamped = frame.clamp(min_frame, max_frame);
    let step = (total / 4096).max(1);
    let radius = 64u64.saturating_mul(step);
    let lo = clamped.saturating_sub(radius).max(min_frame);
    let hi = clamped
        .saturating_add(radius)
        .min(max_frame)
        .min(total.saturating_sub(1));
    if lo > hi {
        return clamped;
    }
    let mut best_frame = clamped;
    let mut best_score = (u8::MAX, f32::INFINITY, u64::MAX);
    for candidate in (lo..=hi).step_by(step as usize) {
        let Some(single) = overview.peaks_for_frames(candidate, (candidate + step).min(total))
        else {
            continue;
        };
        let pair_start = candidate.saturating_sub(step);
        let pair_end = (candidate + step).min(total);
        let pair = overview
            .peaks_for_frames(pair_start, pair_end)
            .unwrap_or(single);
        let pair_min = pair[0].min.min(pair[1].min);
        let pair_max = pair[0].max.max(pair[1].max);
        let straddles_zero = u8::from(!(pair_min <= 0.0 && pair_max >= 0.0));
        let single_min = single[0].min.min(single[1].min);
        let single_max = single[0].max.max(single[1].max);
        let mag = single_min.abs().min(single_max.abs());
        let dist = candidate.abs_diff(clamped);
        let score = (straddles_zero, mag, dist);
        if score.0 < best_score.0
            || (score.0 == best_score.0
                && (score.1 + 1e-4 < best_score.1
                    || ((score.1 - best_score.1).abs() <= 1e-4 && score.2 < best_score.2)))
        {
            best_score = score;
            best_frame = candidate;
        }
    }
    best_frame
}

pub(super) fn begin(
    view: &mut EditorView,
    source: SourceTarget,
    bounds: Bounds<Pixels>,
    event: &gpui::MouseDownEvent,
    view_range: ViewRange,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) -> bool {
    let position = event.position;
    let click_count = event.click_count;
    if view.device_control_pending()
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
    let in_loop_lane = position.y >= bounds.bottom() - px(LOOP_LANE)
        && parameter_at(SamplerParameter::LoopEnabled).is_some();
    // Keep coincident trim and loop edges independently reachable.
    let (left, right) = if in_loop_lane {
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
    let Some(full_span) = hex_widgets::RegionSpan::from_frames(start, end, source.frames) else {
        return false;
    };
    let x = f32::from(position.x - bounds.left());
    let width = f32::from(bounds.size.width);
    let view_start_frac = view_range.source_to_view(full_span.start());
    let view_end_frac = view_range.source_to_view(full_span.end());
    let region_start = parameter_at(SamplerParameter::StartFrame).unwrap_or(0.0);
    let region_end = parameter_at(SamplerParameter::EndFrame).unwrap_or(source.frames as f64);
    let in_xfade_strip = in_loop_lane && position.y >= bounds.bottom() - px(6.5);
    let xfade_hit = if in_loop_lane
        && parameter_at(SamplerParameter::LoopEnabled) == Some(1.0)
        && let Some(fade_ms) = parameter_at(SamplerParameter::LoopCrossfadeMs)
    {
        let reverse = parameter_at(SamplerParameter::Reverse) == Some(1.0);
        let rate = f64::from(source.rate.max(1));
        let fade = super::seam_range(
            region_start..region_end,
            start..end,
            fade_ms * rate / 1000.0,
            reverse,
        );
        let handle_frame = if reverse { fade.end } else { fade.start };
        let handle_view = view_range.source_to_view(handle_frame / source.frames as f64);
        let handle_x = handle_view as f32 * width;
        if (x - handle_x).abs() <= hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX + 2.0 {
            let available = if reverse {
                (region_end - end).min(end - start)
            } else {
                (start - region_start).min(end - start)
            }
            .max(0.0);
            let max_ms =
                (available * 1000.0 / rate).min(SamplerParameter::LoopCrossfadeMs.bounds().1);
            Some((fade_ms, max_ms, reverse))
        } else {
            None
        }
    } else {
        None
    };
    let begin_crossfade = |view: &mut EditorView,
                           (fade_ms, max_ms, reverse): (f64, f64, bool),
                           window: &mut Window,
                           cx: &mut Context<EditorView>|
     -> bool {
        if click_count >= 2 {
            reset_parameter(view, source, SamplerParameter::LoopCrossfadeMs, cx);
            return true;
        }
        let Some(state) = view.state.as_ref() else {
            return false;
        };
        let target = match source.destination {
            Destination::Direct(owner, id) => {
                EditTarget::Direct(crate::editor::sampler_parameter::Target::new(
                    source.generation,
                    state.revision,
                    owner,
                    id,
                    SamplerParameter::LoopCrossfadeMs,
                ))
            }
            Destination::Pad(pad) => EditTarget::Pad(pad, SamplerParameter::LoopCrossfadeMs),
        };
        capture(
            view,
            Gesture {
                source,
                target,
                parameter: SamplerParameter::LoopCrossfadeMs,
                bounds,
                view_range,
                original: fade_ms,
                value: fade_ms,
                last_x: f32::from(position.x),
                effective_x: f32::from(position.x),
                fine: false,
                invalid: false,
                set_error: false,
                draft: Draft::Crossfade {
                    anchor_x: f32::from(position.x),
                    original_ms: fade_ms,
                    max_ms,
                    reverse,
                },
            },
            window,
            cx,
        )
    };
    // Bottom 6.5 px of the loop lane prioritizes the crossfade handle even at 0 ms.
    if in_xfade_strip && let Some(hit) = xfade_hit {
        return begin_crossfade(view, hit, window, cx);
    }
    let hit_edge = {
        let start_dist = (x - view_start_frac as f32 * width).abs();
        let end_dist = (x - view_end_frac as f32 * width).abs();
        let tol = hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX;
        let start_ok = (-0.05..=1.05).contains(&view_start_frac) && start_dist <= tol;
        let end_ok = (-0.05..=1.05).contains(&view_end_frac) && end_dist <= tol;
        match (start_ok, end_ok) {
            (true, true) => {
                if start_dist <= end_dist {
                    Some(hex_widgets::RegionEdge::Start)
                } else {
                    Some(hex_widgets::RegionEdge::End)
                }
            }
            (true, false) => Some(hex_widgets::RegionEdge::Start),
            (false, true) => Some(hex_widgets::RegionEdge::End),
            (false, false) => None,
        }
    };
    if let Some(edge) = hit_edge {
        let (parameter, value, original_view_fraction) = match edge {
            hex_widgets::RegionEdge::Start => (left, start, view_start_frac),
            hex_widgets::RegionEdge::End => (right, end, view_end_frac),
        };
        if click_count >= 2 {
            reset_parameter(view, source, parameter, cx);
            return true;
        }
        let Some(draft) = hex_widgets::RegionDragDraft::begin(
            (),
            edge,
            f32::from(position.x),
            original_view_fraction,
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
                view_range,
                original: value,
                value,
                last_x: f32::from(position.x),
                effective_x: f32::from(position.x),
                fine: false,
                invalid: false,
                set_error: false,
                draft: Draft::Frame(draft),
            },
            window,
            cx,
        );
    }
    // In the loop lane: check direct crossfade handle first, then loop-band body drag.
    if in_loop_lane {
        if let Some(hit) = xfade_hit {
            return begin_crossfade(view, hit, window, cx);
        }
        // Dragging inside the loop band body shifts loop_start and loop_end together.
        if let Destination::Direct(owner, device_id) = source.destination {
            let loop_start_px = view_start_frac as f32 * width;
            let loop_end_px = view_end_frac as f32 * width;
            if x > loop_start_px && x < loop_end_px {
                let original_start = start.round().max(0.0) as u64;
                let original_end = end.round().max(0.0) as u64;
                let min_start = region_start.round().max(0.0) as u64;
                let max_end = region_end.round().max(0.0) as u64;
                return capture(
                    view,
                    Gesture {
                        source,
                        target: EditTarget::DirectLoopBody(owner, device_id),
                        parameter: SamplerParameter::LoopStartFrame,
                        bounds,
                        view_range,
                        original: original_start as f64,
                        value: original_start as f64,
                        last_x: f32::from(position.x),
                        effective_x: f32::from(position.x),
                        fine: false,
                        invalid: false,
                        set_error: false,
                        draft: Draft::LoopBody {
                            original_start,
                            original_end,
                            current_start: original_start,
                            current_end: original_end,
                            min_start,
                            max_end,
                            anchor_x: f32::from(position.x),
                        },
                    },
                    window,
                    cx,
                );
            }
        }
    }
    if let Destination::Direct(owner, device_id) = source.destination
        && let Ok(Some((_, starts))) = hex_engine::sampler_slices_on_control(device)
        && let Some(index) = hit_test_slice_marker(&starts, source.frames, view_range, x, width)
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
        let original_view_fraction =
            view_range.source_to_view(current as f64 / source.frames as f64);
        let Some(draft) = hex_widgets::RegionDragDraft::begin(
            (),
            hex_widgets::RegionEdge::Start,
            f32::from(position.x),
            original_view_fraction,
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
                view_range,
                original: current as f64,
                value: current as f64,
                last_x: f32::from(position.x),
                effective_x: f32::from(position.x),
                fine: false,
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
    if view.device_control_pending()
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
            view_range: ViewRange::default(),
            original: value,
            value,
            last_x: 0.0,
            effective_x: 0.0,
            fine: false,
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
                    release(view, bounds, event.position, event.modifiers.shift, cx);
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
        && !view.device_control_pending()
    {
        window.renew_pointer_capture(owner, g.draft.cursor());
    }
}

fn update(
    view: &mut EditorView,
    bounds: Bounds<Pixels>,
    position: gpui::Point<Pixels>,
    fine: bool,
) -> bool {
    let Some(mut gesture) = view.device_panel.sampler_cursor.boundary.take() else {
        return false;
    };
    if gesture.bounds != bounds
        || !gesture.source.current(view)
        || !gesture.target.current(view)
        || view.device_control_pending()
    {
        view.error = Some("sampler boundary changed · drag canceled".into());
        return true;
    }
    let width = f32::from(bounds.size.width);
    let raw_x = f32::from(position.x);
    if !f32::from(position.y).is_finite() || !raw_x.is_finite() {
        view.error = Some("sampler boundary geometry is unavailable".into());
        return true;
    }
    let dx = raw_x - gesture.last_x;
    gesture.last_x = raw_x;
    gesture.effective_x += if fine { dx * 0.1 } else { dx };
    gesture.fine = fine;
    let effective_x = gesture.effective_x;
    let view_range = gesture.view_range;
    let snap_zero = view.device_panel.sampler_cursor.snap_zero;
    let maybe_snap = |view: &EditorView, frame: u64, min_f: u64, max_f: u64| -> u64 {
        if !snap_zero {
            return frame;
        }
        view.state
            .as_ref()
            .and_then(|s| s.project.asset(gesture.source.asset))
            .and_then(|asset| view.sampler_source_overview(asset))
            .map_or(frame, |overview| {
                snap_to_zero_crossing(overview, frame, min_f, max_f)
            })
    };
    let draft = match &mut gesture.draft {
        Draft::Envelope(drag) => {
            if let Some(value) = drag.advance(position, fine) {
                gesture.value = value;
                view.device_panel.sampler_cursor.boundary = Some(gesture);
            }
            return true;
        }
        Draft::LoopBody {
            original_start,
            original_end,
            current_start,
            current_end,
            min_start,
            max_end,
            anchor_x,
        } => {
            let delta_px = effective_x - *anchor_x;
            if delta_px.abs() >= hex_widgets::REGION_DRAG_DEADZONE_PX || fine {
                let len = original_end.saturating_sub(*original_start);
                let visible_frames = view_range.span * gesture.source.frames as f64;
                let delta_frames =
                    (f64::from(delta_px) / f64::from(width) * visible_frames).round() as i64;
                let max_start = max_end.saturating_sub(len);
                let next_start = (*original_start as i64 + delta_frames)
                    .clamp(*min_start as i64, max_start as i64)
                    as u64;
                *current_start = next_start;
                *current_end = next_start.saturating_add(len).min(*max_end);
                gesture.value = *current_start as f64;
            }
            view.device_panel.sampler_cursor.boundary = Some(gesture);
            return true;
        }
        Draft::Crossfade {
            anchor_x,
            original_ms,
            max_ms,
            reverse,
        } => {
            let delta_px = effective_x - *anchor_x;
            let rate = f64::from(gesture.source.rate.max(1));
            let visible_frames = view_range.span * gesture.source.frames as f64;
            let dir = if *reverse { 1.0 } else { -1.0 };
            let delta_ms =
                dir * (f64::from(delta_px) / f64::from(width)) * visible_frames * 1000.0 / rate;
            gesture.value = (*original_ms + delta_ms).clamp(0.0, *max_ms);
            view.device_panel.sampler_cursor.boundary = Some(gesture);
            return true;
        }
        Draft::Slice {
            min_frame,
            max_frame,
            draft,
            ..
        } => {
            let view_fraction = match draft.update((), effective_x, width) {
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
            let source_fraction = view_range.view_to_source(view_fraction);
            let raw_frame = ((source_fraction * gesture.source.frames as f64).round() as u64)
                .min(gesture.source.frames);
            let clamped = maybe_snap(
                view,
                raw_frame.clamp(*min_frame, *max_frame),
                *min_frame,
                *max_frame,
            );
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
    let view_fraction = match draft.update((), effective_x, width) {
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
    let source_fraction = view_range.view_to_source(view_fraction);
    let raw_frame = ((source_fraction * gesture.source.frames as f64).round() as u64)
        .min(gesture.source.frames);
    let device_state = match gesture.source.destination {
        Destination::Direct(_, id) => view
            .state
            .as_ref()
            .and_then(|s| s.project.device(id))
            .map(|d| d.state()),
        Destination::Pad(t) => t.sampler(view),
    };
    let (clamped, min_legal, max_legal) = clamp_boundary_frame_with_bounds(
        gesture.parameter,
        raw_frame,
        gesture.source.frames,
        device_state,
    );
    let frame = maybe_snap(view, clamped, min_legal, max_legal);
    let validation = match gesture.target {
        EditTarget::Direct(t) => view.validate_sampler_boundary(t, frame),
        EditTarget::DirectSlice(_, _) | EditTarget::DirectLoopBody(_, _) => Ok(()),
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
fn clamp_boundary_frame_with_bounds(
    parameter: SamplerParameter,
    frame: u64,
    total_frames: u64,
    device: Option<&NativeDeviceState>,
) -> (u64, u64, u64) {
    let Some(device) = device else {
        return (frame, 0, total_frames);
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
    let (min_f, max_f) = match parameter {
        SamplerParameter::StartFrame => {
            let max_end = end.saturating_sub(1);
            let max_loop = if loop_on {
                loop_start.unwrap_or(max_end)
            } else {
                max_end
            };
            (0, max_end.min(max_loop))
        }
        SamplerParameter::EndFrame => {
            let min_start = start.saturating_add(1).min(total_frames);
            let min_loop = if loop_on {
                loop_end.unwrap_or(min_start)
            } else {
                min_start
            };
            (min_start.max(min_loop), total_frames)
        }
        SamplerParameter::LoopStartFrame => {
            let max_end = loop_end.unwrap_or(end).saturating_sub(1);
            (start.min(max_end), max_end)
        }
        SamplerParameter::LoopEndFrame => {
            let min_start = loop_start.unwrap_or(start).saturating_add(1).min(end);
            (min_start, end)
        }
        _ => (0, total_frames),
    };
    (frame.clamp(min_f, max_f), min_f, max_f)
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
    let updated = update(view, bounds, event.position, event.modifiers.shift);
    if let Some(gesture) = view
        .device_panel
        .sampler_cursor
        .boundary
        .as_ref()
        .filter(|g| !g.invalid && g.value != g.original)
    {
        use hex_session::service::SamplerDrag;
        let (device, pad) = match gesture.source.destination {
            Destination::Direct(_, device) => (device, None),
            Destination::Pad(target) => (target.device, Some(target.pad)),
        };
        let edit = match gesture.draft {
            Draft::LoopBody {
                current_start,
                current_end,
                ..
            } => SamplerDrag::LoopRegion {
                start: current_start,
                end: current_end,
            },
            Draft::Slice { index, .. } => SamplerDrag::Slice {
                index,
                frame: gesture.value as usize,
            },
            _ => SamplerDrag::parameter(pad, gesture.parameter, gesture.value),
        };
        view.audition_sampler_drag(device, edit);
    } else {
        view.service.audition_sampler_edit(None);
    }
    updated
}

pub(super) fn release(
    view: &mut EditorView,
    bounds: Bounds<Pixels>,
    position: gpui::Point<Pixels>,
    fine: bool,
    cx: &mut Context<EditorView>,
) -> bool {
    if !update(view, bounds, position, fine) {
        return false;
    }
    if let Some(gesture) = view.device_panel.sampler_cursor.boundary.take() {
        match gesture.draft {
            Draft::Envelope(_) | Draft::Crossfade { .. } => {
                if gesture.value != gesture.original {
                    gesture.target.submit(view, gesture.value, false, cx);
                }
            }
            Draft::LoopBody {
                original_start,
                current_start,
                current_end,
                ..
            } => {
                if current_start != original_start
                    && let EditTarget::DirectLoopBody(owner, device) = gesture.target
                {
                    view.submit_sampler_loop_region(owner, device, current_start, current_end);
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
    view.finish_sampler_drag();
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
            if !enabled || view.device_control_pending() {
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

pub(super) fn chop_action(
    view: &EditorView,
    source: SourceTarget,
    cx: &Context<EditorView>,
) -> Option<gpui::Stateful<Div>> {
    let Destination::Direct(owner, id) = source.destination else {
        return None;
    };
    let pending = view.sampler_detection(id).map(|(serial, _)| serial);
    let (selector, label, description) = if pending.is_some() {
        (
            "sampler-slice-cancel",
            "cancel",
            "cancel transient detection",
        )
    } else {
        (
            "sampler-slice-detect",
            "chop",
            "replace slice markers with detected transients in the trimmed region",
        )
    };
    let enabled = pending.is_some() || !view.device_control_pending();
    Some(
        hex_widgets::action(theme::text(label), theme::action_style(cx))
            .id(selector)
            .debug_selector(move || selector.into())
            .px(px(4.))
            .h(px(RULER_HEIGHT))
            .when(!enabled, |b| b.opacity(0.4).cursor_default())
            .tooltip(move |_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: theme::text(description),
                })
                .into()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    if !enabled || !source.current(view) {
                        return;
                    }
                    if let Some(serial) = pending {
                        if let Some((_, cancel)) = view
                            .sampler_detection(id)
                            .filter(|(current, _)| *current == serial)
                        {
                            cancel.store(true, std::sync::atomic::Ordering::Release);
                        }
                    } else {
                        view.submit_sampler_slice_edit(
                            owner,
                            id,
                            hex_session::service::SamplerSliceAction::Detect,
                        );
                    }
                    view.focus.focus(window);
                    cx.notify();
                }),
            ),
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
        && !view.device_control_pending();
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
    let enabled = direct.is_some() && selected.is_some() && !view.device_control_pending();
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
