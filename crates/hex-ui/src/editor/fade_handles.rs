//! Hover and momentary Arrangement fade controls. Pointer previews never compile audio or
//! mutate history; release submits one validated canonical envelope command.
use super::{EditorView, ViewState, drag::LaneBounds, viewport::Viewport};
use crate::theme;
use gpui::{
    Context, Div, MouseButton, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point, Window,
    canvas, div, point, prelude::*, px, relative, rgba,
};
use hex_project::{Clip, ClipCommand, ClipFade, ClipId, Command, TrackId, TrimEdge};
use hex_session::service::Request;
use std::rc::Rc;

#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor) mod paint_probe;

#[cfg(all(test, feature = "ui-test-support"))]
use super::fade_handle_geometry::curve_handle_gain;
pub(super) use super::fade_handle_geometry::{
    FadeDragPrecision, Handle, double_click_fade, edited_bottom_floor, edited_fade, knots,
};

// Two 8 px endpoints plus an 8 px gap in each dimension. The body starts
// below the title; use post-zoom logical pixels so the threshold is DPI independent.
const MIN_FADE_CONTROL_EXTENT: f32 = 24.0;

fn fade_controls_fit(width: f32, height: f32) -> bool {
    width.is_finite()
        && height.is_finite()
        && width >= MIN_FADE_CONTROL_EXTENT
        && height - super::clip_name::CLIP_NAME_HEIGHT >= MIN_FADE_CONTROL_EXTENT
}

struct FadeControls {
    lane: LaneBounds,
    local_fade: ClipFade,
    reanchors: bool,
    positions: Vec<(Handle, Point<f32>, f32, f32)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Hover {
    generation: u64,
    track: TrackId,
    clip: ClipId,
    handle: Handle,
}
impl Hover {
    pub(super) fn in_track(self, generation: u64, track: TrackId) -> Option<(ClipId, Handle)> {
        (self.generation == generation && self.track == track).then_some((self.clip, self.handle))
    }
}

fn marker_vertices(
    bounds: gpui::Bounds<Pixels>,
    handle: Handle,
    knot_offset_x: f32,
    knot_offset_y: f32,
) -> [(f32, f32); 4] {
    let center = bounds.center();
    let (x, y) = (f32::from(center.x), f32::from(center.y));
    let half_extent = |extent: Pixels| (f32::from(extent) / 2.0 - 0.75).max(0.0) / 2.0;
    let half_width = half_extent(bounds.size.width);
    let half_height = half_extent(bounds.size.height);
    // Keep the outer half of the 1 px outline inside the target.
    let room_x = (f32::from(bounds.size.width) / 2.0 - half_width - 0.5).max(0.0);
    let room_y = (f32::from(bounds.size.height) / 2.0 - half_height - 0.5).max(0.0);
    let (x, y) = match handle {
        Handle::InTop | Handle::OutTop => (x + knot_offset_x.clamp(-room_x, room_x), y - room_y),
        Handle::InBottom | Handle::OutBottom => (
            x + knot_offset_x.clamp(-room_x, room_x),
            y + knot_offset_y.clamp(-room_y, room_y),
        ),
        Handle::InCurve | Handle::OutCurve => (x, y),
    };
    let (left, right) = (x - half_width, x + half_width);
    let (top, bottom) = (y - half_height, y + half_height);
    if handle.curve_side().is_some() {
        [(x, top), (right, y), (x, bottom), (left, y)]
    } else {
        [(left, top), (right, top), (right, bottom), (left, bottom)]
    }
}

// Endpoints follow the waveform edge inside the larger pointer target.
pub(super) fn handle_shape(
    handle: Handle,
    knot_offset_x: f32,
    knot_offset_y: f32,
    state: theme::FadeHandleState,
) -> impl gpui::IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let style = theme::fade_handle_style(cx, state);
            let vertices = marker_vertices(bounds, handle, knot_offset_x, knot_offset_y);
            for fill in [true, false] {
                let mut path = if fill {
                    PathBuilder::fill()
                } else {
                    PathBuilder::stroke(px(1.0))
                };
                for (index, (x, y)) in vertices.into_iter().enumerate() {
                    if index == 0 {
                        path.move_to(point(px(x), px(y)));
                    } else {
                        path.line_to(point(px(x), px(y)));
                    }
                }
                path.close();
                if let Ok(path) = path.build() {
                    #[cfg(all(test, feature = "ui-test-support"))]
                    paint_probe::record(bounds, style);
                    window.paint_path(path, rgba(if fill { style.fill } else { style.stroke }));
                }
            }
        },
    )
    .absolute()
    .inset_0()
}

#[derive(Clone)]
pub(super) struct FadeDrag {
    generation: u64,
    revision: u64,
    pub(super) track: TrackId,
    clip: Rc<Clip>,
    viewport: Viewport,
    lane: LaneBounds,
    handle: Handle,
    pointer: Point<Pixels>,
    precision: FadeDragPrecision,
    vertical_unlocked: bool,
    vertical_dy: f64,
    original: ClipFade,
    pub(super) preview: ClipFade,
    moved: bool,
    preview_clip: Option<Clip>,
    trim_frame: Option<u64>,
    snap_grid: super::musical_time::SnapGrid,
}

impl EditorView {
    fn active_clip_fade_captured(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
            && self
                .interaction
                .active_fade_drag
                .as_ref()
                .is_some_and(|drag| self.fade_drag_current(drag))
    }

    fn capture_clip_fade_pointer(&self, window: &mut Window, cx: &Context<Self>) -> bool {
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            gpui::CursorStyle::Arrow,
            move |event, window, cx| {
                let moved = event.downcast_ref::<MouseMoveEvent>();
                let released = event
                    .downcast_ref::<MouseUpEvent>()
                    .filter(|event| event.button == MouseButton::Left);
                let Some((position, snap_modifier, fine, unlock_vertical)) = moved
                    .map(|event| {
                        (
                            event.position,
                            event.modifiers.platform,
                            event.modifiers.shift,
                            event.modifiers.alt,
                        )
                    })
                    .or_else(|| {
                        released.map(|event| {
                            (
                                event.position,
                                event.modifiers.platform,
                                event.modifiers.shift,
                                event.modifiers.alt,
                            )
                        })
                    })
                else {
                    return;
                };
                let _ = owner.update(cx, |view, cx| {
                    if !view.focus.is_focused(window) {
                        view.cancel_fade_gesture(cx);
                        return;
                    }
                    if view.interaction.active_fade_drag.is_none() {
                        return;
                    }
                    view.update_fade_gesture(position, snap_modifier, fine, unlock_vertical, cx);
                    if released.is_some() {
                        view.finish_fade_gesture(window, cx);
                    }
                });
            },
            move |window, cx| {
                let _ = cancelled.update(cx, |view, cx| {
                    let removed = view.interaction.active_fade_drag.take().is_some();
                    let lost_focus =
                        !view.focus.is_focused(window) && view.interaction.fade_key_held;
                    if lost_focus {
                        view.interaction.fade_key_held = false;
                    }
                    if removed || lost_focus {
                        cx.notify();
                    }
                });
            },
            cx,
        )
    }

    // Renew the active Arrangement clip fade pointer lease each paint while held.
    pub(super) fn fade_pointer_events(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let entity = cx.entity();
        gpui::canvas(
            |_, _, _| (),
            move |_, _, window, cx| {
                if entity.read(cx).active_clip_fade_captured(window) {
                    window.renew_pointer_capture(entity.entity_id(), gpui::CursorStyle::Arrow);
                }
            },
        )
        .absolute()
        .inset_0()
    }
    pub(super) fn fade_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.tracks.automation_view.enabled
            && self.mode == super::EditorMode::Arrangement
            && self.focus.is_focused(window)
        {
            return false;
        }
        if self.audio_detail.focus.is_focused(window) {
            return self.event_fade_key_down(event, window, cx);
        }
        if event.keystroke.key == "escape"
            && let Some(drag) = self.interaction.active_fade_drag.take()
        {
            if self
                .interaction
                .hovered_fade_handle
                .is_some_and(|hover| hover.clip == drag.clip.id())
            {
                let pos = window.mouse_position();
                if !self.fade_handle_hit(
                    drag.track,
                    drag.clip.as_ref(),
                    f32::from(pos.x),
                    f32::from(pos.y),
                    drag.viewport,
                ) {
                    self.interaction.hovered_fade_handle = None;
                }
            }
            let owner = cx.entity_id();
            let entity = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                if entity
                    .read_with(cx, |view, _| !view.active_clip_fade_captured(window))
                    .unwrap_or(true)
                {
                    window.cancel_pointer_capture_for(owner, cx);
                }
            });
            cx.stop_propagation();
            cx.notify();
            return true;
        }
        if event.keystroke.key != "f"
            || event.keystroke.modifiers.modified()
            || !self.focus.is_focused(window)
            || self.mode != super::EditorMode::Arrangement
            || self.recording.computer_keyboard.enabled
            || self.settings.theme.open
            || self.settings.tuning.open
            || self.interaction.context_menu.is_some()
            || self.gain_numeric_editing(cx)
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
        {
            return false;
        }
        if !event.is_held && !self.interaction.fade_key_held {
            self.interaction.fade_key_held = true;
            cx.notify();
        }
        cx.stop_propagation();
        true
    }
    pub(super) fn cancel_fade_gesture(&mut self, cx: &mut Context<Self>) {
        let removed = self.interaction.active_fade_drag.take().is_some();
        let changed = self.interaction.fade_key_held || removed;
        self.interaction.fade_key_held = false;
        if changed {
            cx.notify();
        }
    }
    fn fade_drag_current(&self, drag: &FadeDrag) -> bool {
        self.mode == super::EditorMode::Arrangement
            && self.drag_available()
            && self.interaction.clip_paint_gesture.is_none()
            && self.interaction.active_clip_drag.is_none()
            && self.interaction.active_trim_drag.is_none()
            && self.midi_editor.active_trim_drag.is_none()
            && !self.persistence.save_dialog_open
            && !self.persistence.export_dialog_open
            && !self.settings.theme.open
            && !self.settings.tuning.open
            && self.interaction.context_menu.is_none()
            && self.state.as_ref().is_some_and(|state| {
                self.project_generation == drag.generation
                    && state.revision == drag.revision
                    && self.timeline_caches.drag_lanes.contains_key(&drag.track)
                    && state.project.clip(drag.clip.id()) == Some(drag.clip.as_ref())
                    && self.displayed_clip_active(drag.clip.id(), drag.clip.active())
            })
    }
    /// Hover follows the same title/body boundary as the waveform surface.
    /// Held and admitted fade display is owned separately by the gesture below.
    pub(super) fn update_fade_hover(
        &mut self,
        track: TrackId,
        clip: ClipId,
        generation: u64,
        pointer_y: Option<f32>,
    ) -> bool {
        if pointer_y.is_some() && generation != self.project_generation {
            return false;
        }
        let target = (generation, clip);
        let over_body = self.track_height(track) > super::track_layout::HEADER_ONLY_HEIGHT
            && self.timeline_caches.drag_lane_epochs.get(&track)
                == Some(&self.timeline_caches.drag_layout_generation)
            && pointer_y
                .zip(self.timeline_caches.drag_lanes.get(&track))
                .is_some_and(|(y, lane)| {
                    let body_top = lane.top + super::clip_name::CLIP_NAME_HEIGHT;
                    let bottom = lane.top + lane.height;
                    [y, lane.top, lane.height, body_top, bottom]
                        .into_iter()
                        .all(f32::is_finite)
                        && lane.height > super::clip_name::CLIP_NAME_HEIGHT
                        && y >= body_top
                        && y < bottom
                });
        let next = if over_body {
            Some(target)
        } else if self.interaction.hovered_fade_clip == Some(target) {
            None
        } else {
            self.interaction.hovered_fade_clip
        };
        if self.interaction.hovered_fade_clip == next {
            return false;
        }
        self.interaction.hovered_fade_clip = next;
        true
    }

    pub(super) fn reconcile_fade_gesture(&mut self) {
        if self.interaction.hovered_fade_handle.is_some_and(|hover| {
            hover.generation != self.project_generation
                || self.mode != super::EditorMode::Arrangement
                || self
                    .state
                    .as_ref()
                    .is_none_or(|s| s.project.clip(hover.clip).is_none())
        }) {
            self.interaction.hovered_fade_handle = None;
        }
        if self
            .interaction
            .hovered_fade_clip
            .is_some_and(|(generation, clip)| {
                generation != self.project_generation
                    || self.mode != super::EditorMode::Arrangement
                    || self
                        .state
                        .as_ref()
                        .is_none_or(|state| state.project.clip(clip).is_none())
            })
        {
            self.interaction.hovered_fade_clip = None;
        }
        if self
            .interaction
            .active_fade_drag
            .as_ref()
            .is_some_and(|drag| !self.fade_drag_current(drag))
        {
            self.interaction.active_fade_drag = None;
        }
    }
    pub(super) fn update_fade_gesture(
        &mut self,
        position: Point<Pixels>,
        snap_modifier: bool,
        fine: bool,
        unlock_vertical: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.interaction.active_fade_drag.as_ref() else {
            return;
        };
        if !self.fade_drag_current(drag) {
            self.interaction.active_fade_drag = None;
            cx.notify();
            return;
        }
        let raw_dx = f32::from(position.x - drag.pointer.x);
        let raw_dy = f32::from(position.y - drag.pointer.y);
        if !raw_dx.is_finite() || !raw_dy.is_finite() || drag.lane.width <= 0.0 {
            return;
        }
        let prev_dy = drag.precision.delta().1;
        let mut next_precision = drag.precision;
        let Some((dx, dy)) = next_precision.update(
            f64::from(f32::from(position.x)),
            f64::from(f32::from(position.y)),
            fine,
        ) else {
            return;
        };
        let step_dy = dy - prev_dy;
        let body_height =
            f64::from((drag.lane.height - super::clip_name::CLIP_NAME_HEIGHT).max(8.0));
        let frame_delta = dx / f64::from(drag.lane.width) * drag.viewport.length as f64;
        let frames = frame_delta.round() as i128;
        let bend = (dy * 2002.0 / body_height).round().clamp(-2000.0, 2000.0) as i16;
        let lower_edge = match drag.handle {
            Handle::InBottom => Some(hex_project::TrimEdge::Left),
            Handle::OutBottom => Some(hex_project::TrimEdge::Right),
            _ => None,
        };
        let mut next_vertical_unlocked = drag.vertical_unlocked;
        let mut next_vertical_dy = drag.vertical_dy;
        let (next, preview_clip, trim_frame) = if let Some(edge) = lower_edge {
            if unlock_vertical || next_vertical_unlocked {
                next_vertical_unlocked = true;
                if unlock_vertical && step_dy.is_finite() {
                    next_vertical_dy += step_dy;
                }
                let floor_delta = (-next_vertical_dy * 1000.0 / body_height)
                    .round()
                    .clamp(-1000.0, 1000.0) as i16;
                let Some(next) = edited_bottom_floor(drag.original, drag.handle, floor_delta)
                else {
                    return;
                };
                (next, None, None)
            } else {
                let Some(state) = self.state.as_ref() else {
                    return;
                };
                let Some(asset) = state.project.asset(drag.clip.asset()) else {
                    return;
                };
                // Delta is measured from the actual lower knot, including authored
                // inward offsets. Zero horizontal displacement is a true no-op.
                if frames == 0 {
                    (drag.original, None, None)
                } else {
                    let endpoint = match edge {
                        TrimEdge::Left => drag.clip.start() + drag.original.in_start(),
                        TrimEdge::Right => {
                            drag.clip.start() + drag.clip.duration()
                                - drag.original.out_end_offset()
                        }
                    };
                    let frame = i128::from(endpoint)
                        .saturating_add(frames)
                        .clamp(0, i128::from(u64::MAX)) as u64;
                    // Lower knots resize freely by default. Command opts into the
                    // configured grid; Off uses the ordinary modifier's adaptive grid.
                    let grid = if snap_modifier {
                        match drag.snap_grid {
                            grid if grid.is_off() => grid.toggled(),
                            grid => grid,
                        }
                    } else {
                        super::musical_time::SnapGrid::Off
                    };
                    let Some(frame) =
                        grid.snap_frame(&state.project, frame, drag.viewport, drag.lane.width)
                    else {
                        return;
                    };
                    match drag.clip.preview_fade_edge_trim(
                        edge,
                        frame,
                        asset.playback_frames(),
                        state.project.tempo_map(),
                    ) {
                        Ok(clip) if clip == *drag.clip => (drag.original, None, None),
                        Ok(clip) => (clip.retained_fade(), Some(clip), Some(frame)),
                        Err(_) => (drag.original, None, None),
                    }
                }
            }
        } else {
            let delta = if matches!(drag.handle, Handle::InCurve | Handle::OutCurve) {
                let Some(end) = drag
                    .clip
                    .start()
                    .checked_add(drag.clip.duration())
                    .zip(drag.viewport.end())
                else {
                    return;
                };
                let visible = end
                    .0
                    .min(end.1)
                    .saturating_sub(drag.clip.start().max(drag.viewport.start))
                    .max(1);
                let width =
                    (drag.lane.width * (visible as f32 / drag.viewport.length as f32)).max(3.0);
                dx * visible.saturating_sub(1).max(1) as f64 / f64::from(width)
            } else {
                frame_delta
            };
            let Some(next) = edited_fade(drag.original, drag.handle, delta, bend) else {
                return;
            };
            (next, None, None)
        };
        if let Some(drag) = self.interaction.active_fade_drag.as_mut() {
            drag.precision = next_precision;
            drag.vertical_unlocked = next_vertical_unlocked;
            drag.vertical_dy = next_vertical_dy;
            drag.moved |= raw_dx.abs() >= 1.0 || raw_dy.abs() >= 1.0;
            drag.trim_frame = trim_frame;
            if drag.preview != next || drag.preview_clip != preview_clip {
                drag.preview = next;
                drag.preview_clip = preview_clip;
                cx.notify();
            }
        }
    }
    pub(super) fn finish_fade_gesture(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(drag) = self.interaction.active_fade_drag.take() else {
            return;
        };
        if self.focus.is_focused(window)
            && self.fade_drag_current(&drag)
            && drag.moved
            && (drag.preview != drag.original
                || drag
                    .preview_clip
                    .as_ref()
                    .is_some_and(|clip| clip != drag.clip.as_ref()))
        {
            let command = match (drag.handle, drag.trim_frame) {
                (Handle::InBottom | Handle::OutBottom, Some(frame)) => {
                    Command::from(hex_project::ClipCommand::TrimClipFadeEdge {
                        clip: drag.clip.id(),
                        edge: if drag.handle == Handle::InBottom {
                            TrimEdge::Left
                        } else {
                            TrimEdge::Right
                        },
                        frame,
                    })
                }
                _ => Command::from(hex_project::ClipCommand::SetClipFadeEnvelope {
                    clip: drag.clip.id(),
                    fade: drag.preview,
                }),
            };
            self.interaction.pending_fade = Some(PendingFade {
                receipt: super::pending_edit::Receipt::new(self.project_generation),
                command: command.clone(),
                drag,
            });
            if !self.enqueue(Request::Edit(command)) {
                self.retire_pending_fade();
            }
        }
        cx.notify();
    }
    fn displayed_fade_drag(&self) -> Option<&FadeDrag> {
        self.interaction
            .active_fade_drag
            .as_ref()
            .filter(|d| self.fade_drag_current(d))
            .or_else(|| {
                self.interaction
                    .pending_fade
                    .as_ref()
                    .filter(|p| p.source_current(self))
                    .map(|p| &p.drag)
            })
    }
    pub(super) fn fade_preview(&self, clip: ClipId) -> Option<ClipFade> {
        self.displayed_fade_drag()
            .filter(|drag| {
                drag.clip.id() == clip
                    && drag.moved
                    && drag.preview != drag.original
                    && drag.preview_clip.is_none()
            })
            .map(|drag| drag.preview)
    }
    pub(super) fn fade_trim_preview(&self, clip: ClipId) -> Option<&Clip> {
        self.displayed_fade_drag()
            .filter(|drag| drag.clip.id() == clip && drag.moved)
            .and_then(|drag| drag.preview_clip.as_ref())
    }
    pub(super) fn fade_curve_active(&self, clip: ClipId) -> bool {
        self.displayed_fade_drag()
            .is_some_and(|d| d.clip.id() == clip)
    }

    pub(super) fn is_fade_clip_hovered(&self, track: TrackId, clip: ClipId) -> bool {
        self.interaction.hovered_fade_clip == Some((self.project_generation, clip))
            || self
                .interaction
                .hovered_fade_handle
                .and_then(|hover| hover.in_track(self.project_generation, track))
                .is_some_and(|(hovered_clip, _)| hovered_clip == clip)
    }

    fn fade_controls(
        &self,
        track: TrackId,
        clip: &Clip,
        visible: (u64, u64),
        viewport: Viewport,
    ) -> Option<FadeControls> {
        // An admitted gesture keeps its display through sizing changes; its
        // captured lane and viewport continue to own pointer conversion.
        if !self.displayed_clip_active(clip.id(), clip.active()) {
            return None;
        }
        let preview = self.fade_preview(clip.id());
        let active = self.fade_curve_active(clip.id());
        if !active && self.track_height(track) <= super::track_layout::HEADER_ONLY_HEIGHT {
            return None;
        }
        // Held `f` reveals every clip; otherwise only the hovered clip/handle
        // (or the one whose gesture is still displayed) shows its controls.
        if !self.interaction.fade_key_held
            && !active
            && !self.is_fade_clip_hovered(track, clip.id())
        {
            return None;
        }
        let fade = preview.unwrap_or(clip.retained_fade());
        let lane = self.timeline_caches.drag_lanes.get(&track).copied()?;
        if !lane.width.is_finite()
            || lane.width <= 0.0
            || !lane.height.is_finite()
            || lane.height <= 0.0
            || viewport.length == 0
            || visible.0 >= visible.1
        {
            return None;
        }
        let visible_width = lane.width * ((visible.1 - visible.0) as f32 / viewport.length as f32);
        if !active && !fade_controls_fit(visible_width, lane.height) {
            return None;
        }
        // Hover and held `f` share these local controls, so the hovered clip
        // shows exactly the corner-anchored handle set that `f` shows.
        let controls = fade.reanchor_to_corners(clip.duration()).ok()?;
        let reanchors = clip.audio_edit().is_some()
            || fade.offset() != 0
            || fade.span() != clip.duration()
            || fade.in_start() != 0
            || fade.out_end_offset() != 0;
        let project = &self.state.as_ref()?.project;
        let tempo = project.tempo_map();
        let outer = if let Some(fade) =
            preview.filter(|_| project.arrangement_fade_edit_uses_outer(clip))
        {
            Some(clip.projected_outer_fade_preview(tempo, fade).ok()?)
        } else {
            clip.projected_outer_fade(tempo).ok()?
        };
        let clip_last = clip
            .start()
            .checked_add(clip.duration().saturating_sub(1))?;
        let use_outer = outer.is_some() && fade == controls;
        let mut positions = Vec::with_capacity(6);
        for (handle, (domain_frame, subframe), gain) in knots(controls) {
            if matches!(handle, Handle::InCurve) && controls.fade_in() < 3
                || matches!(handle, Handle::OutCurve) && controls.fade_out() < 3
            {
                continue;
            }
            let project_frame = match handle {
                Handle::InBottom => clip.start(),
                Handle::OutBottom => clip_last,
                _ => match outer.as_ref().filter(|_| use_outer) {
                    Some(projection) => projection
                        .frame_at_domain_position(domain_frame)
                        .ok()
                        .flatten()
                        .map(|frame| frame.clamp(clip.start(), clip_last))
                        .unwrap_or(clip.start().saturating_add(domain_frame).min(clip_last)),
                    None => clip.start().checked_add(domain_frame)?.min(clip_last),
                },
            };
            // Subtract integer origins before casting to preserve nearby knots
            // near the high end of the timeline.
            let relative =
                (i128::from(project_frame) - i128::from(visible.0)) as f64 + subframe.max(0.0);
            if !relative.is_finite() || relative < 0.0 || relative >= (visible.1 - visible.0) as f64
            {
                continue;
            }
            let fraction =
                (relative / (visible.1 - visible.0).saturating_sub(1).max(1) as f64) as f32;
            let pixel_width =
                (lane.width * ((visible.1 - visible.0) as f32 / viewport.length as f32)).max(3.0);
            if !pixel_width.is_finite() {
                continue;
            }
            let inset = (4.0_f32).min(pixel_width / 2.0);
            let knot_x = fraction * pixel_width;
            let target_x = knot_x.clamp(inset, pixel_width - inset);
            let name_height = super::clip_name::CLIP_NAME_HEIGHT;
            let body_height = (lane.height - name_height).max(8.0);
            let vertical_inset = (4.0 / body_height).min(0.5);
            let curve_y = (name_height
                + body_height * (1.0 - gain).clamp(vertical_inset, 1.0 - vertical_inset))
                / lane.height.max(1.0);
            let bottom_knot_y = name_height + body_height * (1.0 - gain.clamp(0.0, 1.0));
            let min_y = name_height + 4.0;
            let max_y = lane.height - 4.0;
            let bottom_target_y = bottom_knot_y.clamp(min_y.min(max_y), max_y);
            let (center_y, knot_offset_y) = match handle {
                Handle::InTop | Handle::OutTop => ((name_height + 4.0) / lane.height, -4.0),
                Handle::InBottom | Handle::OutBottom => (
                    bottom_target_y / lane.height,
                    bottom_knot_y - bottom_target_y,
                ),
                Handle::InCurve | Handle::OutCurve => (curve_y, 0.0),
            };
            positions.push((
                handle,
                gpui::point(target_x / pixel_width, center_y),
                knot_x - target_x,
                knot_offset_y,
            ));
        }
        Some(FadeControls {
            lane,
            local_fade: controls,
            reanchors,
            positions,
        })
    }
    pub(super) fn fade_handle_hit(
        &self,
        track: TrackId,
        clip: &Clip,
        x: f32,
        y: f32,
        viewport: Viewport,
    ) -> bool {
        let Some(end) = clip.start().checked_add(clip.duration()) else {
            return false;
        };
        let Some(viewport_end) = viewport.end() else {
            return false;
        };
        let visible = (clip.start().max(viewport.start), end.min(viewport_end));
        let Some(controls) = self.fade_controls(track, clip, visible, viewport) else {
            return false;
        };
        let left = controls.lane.left
            + controls.lane.width
                * ((visible.0 - viewport.start) as f64 / viewport.length as f64) as f32;
        let width = (controls.lane.width
            * ((visible.1 - visible.0) as f32 / viewport.length as f32))
            .max(3.0);
        controls.positions.iter().any(|(_, point, _, _)| {
            let center_x = left + point.x * width;
            let center_y = controls.lane.top + point.y * controls.lane.height;
            // Account for the clip's one-pixel border without reserving its body.
            (x - center_x).abs() <= 5.0 && (y - center_y).abs() <= 5.0
        })
    }
    pub(super) fn fade_handles(
        &self,
        state: &ViewState,
        track: TrackId,
        clip: &Clip,
        visible: (u64, u64),
        viewport: Viewport,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::Stateful<Div>> {
        let Some(mut controls) = self.fade_controls(track, clip, visible, viewport) else {
            return Vec::new();
        };
        let lane = controls.lane;
        let local_fade = controls.local_fade;
        let reanchors = controls.reanchors;
        let original_clip = Rc::new(clip.clone());
        let mut handles = Vec::new();
        // Pushed ramps can share one painted top knot. Keep the captured handle
        // above its idle peer through the same pending receipt, without moving
        // either hit target or changing their stable element identities.
        if let Some(drag) = self
            .displayed_fade_drag()
            .filter(|drag| drag.clip.id() == clip.id())
            && let Some(index) = controls
                .positions
                .iter()
                .position(|(handle, _, _, _)| *handle == drag.handle)
        {
            let captured = controls.positions.remove(index);
            controls.positions.push(captured);
        }
        for (handle, position, knot_offset_x, knot_offset_y) in controls.positions {
            let clip_id = clip.id();
            let hover = Hover {
                generation: self.project_generation,
                track,
                clip: clip_id,
                handle,
            };
            let display = self.displayed_fade_drag();
            let paint_state =
                if display.is_some_and(|drag| drag.clip.id() == clip_id && drag.handle == handle) {
                    theme::FadeHandleState::Active
                } else if display.is_none() && self.interaction.hovered_fade_handle == Some(hover) {
                    theme::FadeHandleState::Hover
                } else {
                    theme::FadeHandleState::Idle
                };
            let selector = format!("{}-{}", handle.name(), clip_id.value());
            let drag = FadeDrag {
                generation: self.project_generation,
                revision: state.revision,
                track,
                clip: Rc::clone(&original_clip),
                viewport,
                lane,
                handle,
                pointer: gpui::point(px(0.0), px(0.0)),
                precision: FadeDragPrecision::new(0.0, 0.0),
                vertical_unlocked: false,
                vertical_dy: 0.0,
                original: local_fade,
                preview: local_fade,
                moved: false,
                preview_clip: None,
                trim_frame: None,
                snap_grid: self.timeline_nav.snap_grid,
            };
            handles.push(
                div()
                    .id((handle.name(), clip_id.value()))
                    .debug_selector(move || selector.clone())
                    .absolute()
                    .left(relative(position.x))
                    .ml(px(-4.0))
                    .w(px(8.0))
                    .h(px(8.0))
                    .top(relative(position.y))
                    .mt(px(-4.0))
                    .children([handle_shape(
                        handle,
                        knot_offset_x,
                        knot_offset_y,
                        paint_state,
                    )])
                    .cursor(gpui::CursorStyle::Arrow)
                    .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
                        if hover.generation != view.project_generation {
                            return;
                        }
                        let next = if *hovered {
                            Some(hover)
                        } else {
                            view.interaction
                                .hovered_fade_handle
                                .filter(|current| *current != hover)
                        };
                        if next != view.interaction.hovered_fade_handle {
                            view.interaction.hovered_fade_handle = next;
                            cx.notify();
                        }
                    }))
                    .tooltip(move |_, cx| {
                        let reset_hint = match handle {
                            Handle::InCurve if local_fade.ramp_is_curved(false) => {
                                " · double click to straighten"
                            }
                            Handle::OutCurve if local_fade.ramp_is_curved(true) => {
                                " · double click to straighten"
                            }
                            Handle::InTop
                                if local_fade.fade_in() > 0 || local_fade.in_floor() > 0 =>
                            {
                                " · double click to reset"
                            }
                            Handle::OutTop
                                if local_fade.fade_out() > 0 || local_fade.out_floor() > 0 =>
                            {
                                " · double click to reset"
                            }
                            Handle::InBottom if local_fade.in_floor() > 0 => {
                                " · opt-drag for vertical · double click to reset"
                            }
                            Handle::OutBottom if local_fade.out_floor() > 0 => {
                                " · opt-drag for vertical · double click to reset"
                            }
                            Handle::InBottom | Handle::OutBottom => " · opt-drag for vertical",
                            _ => "",
                        };
                        cx.new(|_| super::waveform::ClipTooltip {
                            kind: crate::tooltips::Kind::control(handle.name().replace('-', " ")),
                            name: format!(
                                "{}{}{} · shift for fine · hold f to show all fade handles",
                                handle.name().replace('-', " "),
                                reset_hint,
                                if reanchors {
                                    " · editing fits fades to this clip"
                                } else {
                                    ""
                                }
                            ),
                        })
                        .into()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                            if view.fade_drag_current(&drag)
                                && view.interaction.active_fade_drag.is_none()
                                && view.set_selected_clip(track, clip_id, window, cx)
                            {
                                let reset = (event.click_count >= 2)
                                    .then(|| double_click_fade(drag.original, handle))
                                    .flatten();
                                let precision = FadeDragPrecision::new(
                                    f64::from(f32::from(event.position.x)),
                                    f64::from(f32::from(event.position.y)),
                                );
                                if let Some(preview) = reset {
                                    view.interaction.active_fade_drag = Some(FadeDrag {
                                        pointer: event.position,
                                        precision,
                                        preview,
                                        moved: true,
                                        ..drag.clone()
                                    });
                                    view.finish_fade_gesture(window, cx);
                                } else if view.capture_clip_fade_pointer(window, cx) {
                                    view.interaction.active_fade_drag = Some(FadeDrag {
                                        pointer: event.position,
                                        precision,
                                        vertical_unlocked: event.modifiers.alt
                                            && matches!(
                                                handle,
                                                Handle::InBottom | Handle::OutBottom
                                            ),
                                        vertical_dy: 0.0,
                                        preview: drag.original,
                                        moved: false,
                                        ..drag.clone()
                                    });
                                    cx.notify();
                                }
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .on_click(|_, _, cx| cx.stop_propagation()),
            );
        }
        handles
    }
}

// Released input transfers its immutable preview to the ordinary request receipt.
// Canonical state and this exact terminal retire it in one synchronous receive.
pub(super) struct PendingFade {
    receipt: super::pending_edit::Receipt,
    command: Command,
    drag: FadeDrag,
}
impl PendingFade {
    pub(super) fn track(&self) -> TrackId {
        self.drag.track
    }
    fn source_current(&self, view: &EditorView) -> bool {
        self.drag.generation == view.project_generation
            && view.state.as_ref().is_some_and(|s| {
                s.project.clip(self.drag.clip.id()) == Some(self.drag.clip.as_ref())
            })
    }
    fn matches(&self, request: &Request) -> bool {
        let Request::Edit(Command::Clip(right)) = request else {
            return false;
        };
        self.receipt.is_queued()
            && match (self.command.as_clip(), right.as_ref()) {
                (
                    Some(ClipCommand::SetClipFadeEnvelope { clip, fade }),
                    ClipCommand::SetClipFadeEnvelope { clip: c, fade: f },
                ) => (clip, fade) == (c, f),
                (
                    Some(ClipCommand::TrimClipFadeEdge { clip, edge, frame }),
                    ClipCommand::TrimClipFadeEdge {
                        clip: c,
                        edge: e,
                        frame: f,
                    },
                ) => (clip, edge, frame) == (c, e, f),
                _ => false,
            }
    }
}
impl EditorView {
    pub(super) fn pending_fade_matches(&self, request: &Request) -> bool {
        self.interaction
            .pending_fade
            .as_ref()
            .is_some_and(|p| p.matches(request))
    }
    pub(super) fn fade_submitted(&mut self) {
        if let Some(p) = &mut self.interaction.pending_fade {
            p.receipt.submitted(self.worker_requests_pending);
        }
    }
    pub(super) fn fade_request_complete(&mut self, event: &hex_session::service::Event) {
        if let Some(p) = &mut self.interaction.pending_fade
            && p.receipt.observe(
                self.project_generation,
                event.project_replaced,
                event.request_complete,
            ) != super::pending_edit::Disposition::Waiting
        {
            self.retire_pending_fade();
        }
    }
    pub(super) fn retire_pending_fade(&mut self) -> bool {
        self.interaction.pending_fade.take().is_some()
    }
    pub(super) fn retire_abandoned_fade(&mut self) -> bool {
        let abandoned = self.interaction.pending_fade.as_ref().is_some_and(|p| {
            !p.source_current(self)
                || (p.receipt.is_queued() && !self.queued_requests().any(|r| p.matches(r)))
        });
        abandoned && self.retire_pending_fade()
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;
    #[test]
    fn endpoint_outline_touches_each_corner_inside_its_drag_target() {
        let bounds =
            gpui::Bounds::from_corners(point(px(10.0), px(20.0)), point(px(18.0), px(28.0)));
        for (handle, offset_x, offset_y, corner, vertex) in [
            (Handle::InTop, -4.0, -4.0, (10.5, 20.5), 0),
            (Handle::OutTop, 4.0, -4.0, (17.5, 20.5), 1),
            (Handle::InBottom, -4.0, 4.0, (10.5, 27.5), 3),
            (Handle::OutBottom, 4.0, 4.0, (17.5, 27.5), 2),
        ] {
            assert_eq!(
                marker_vertices(bounds, handle, offset_x, offset_y)[vertex],
                corner
            );
        }
        let [left, right, ..] = marker_vertices(bounds, Handle::InTop, 0.0, -4.0);
        assert_eq!(
            (left.0 + right.0) / 2.0,
            14.0,
            "interior knot stays centered"
        );
        // Lifted interior bottom handle centers vertically inside its hit box.
        let [top_left, _, bottom_right, _] = marker_vertices(bounds, Handle::InBottom, -4.0, 0.0);
        assert_eq!(
            (top_left.1 + bottom_right.1) / 2.0,
            24.0,
            "lifted bottom handle stays vertically centered on its curve knot"
        );
    }

    #[test]
    fn fade_control_geometry_requires_room_in_both_dimensions() {
        let height = super::super::clip_name::CLIP_NAME_HEIGHT + MIN_FADE_CONTROL_EXTENT;
        assert!(!fade_controls_fit(MIN_FADE_CONTROL_EXTENT - 0.01, height));
        assert!(!fade_controls_fit(MIN_FADE_CONTROL_EXTENT, height - 0.01));
        assert!(fade_controls_fit(MIN_FADE_CONTROL_EXTENT, height));
        assert!(!fade_controls_fit(f32::NAN, height));
        assert!(!fade_controls_fit(MIN_FADE_CONTROL_EXTENT, f32::INFINITY));
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "fade_handles_ui_test.rs"]
mod ui_tests;
