//! Arrangement fade controls send the latest envelope to the playback worker.
//! Release commits that same edit once through the ordinary receipt.
use super::{EditorView, ViewState, drag::LaneBounds, viewport::Viewport};
use crate::theme;
use gpui::{
    Context, Div, MouseButton, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point, Window,
    canvas, div, point, prelude::*, px, relative, rgba,
};
use hex_project::{
    Clip, ClipCommand, ClipFade, ClipFadeEdit, ClipId, Command, FadeCurveLaw, Track, TrackId,
    TrimEdge,
};
use hex_session::service::{GainEdit, Request};
use std::rc::Rc;

#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor) mod paint_probe;

mod render;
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
    top_size: f32,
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

pub(super) fn top_size(width: f32) -> f32 {
    (width / 2.0).min(8.0)
}

// Keep each tip centered until the hit boxes meet. Then split the pair
// around their midpoint, with the squares facing inwards. A full-span pair
// shares one boundary even though its sample positions differ by one frame.
pub(super) fn top_targets(left: f32, right: f32, width: f32, fade: ClipFade) -> [(f32, f32); 2] {
    let size = top_size(width);
    let half = size / 2.0;
    let center = |x: f32| x.clamp(half, width - half);
    let gap = center(right) - center(left);
    let touching = fade.fade_in() >= fade.span().saturating_sub(fade.fade_out());
    if gap >= size && !touching {
        return [
            (center(left), left - center(left)),
            (center(right), right - center(right)),
        ];
    }
    let seam = ((left + right) / 2.0).clamp(size, width - size);
    let offset = if touching { half } else { (size - gap) / 2.0 };
    [(seam - half, offset), (seam + half, -offset)]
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
    targets: std::sync::Arc<[ClipId]>,
    fade_edit: Option<ClipFadeEdit>,
}

impl FadeDrag {
    fn edit(&self) -> GainEdit {
        if !self.targets.is_empty()
            && self.trim_frame.is_none()
            && let Some(edit) = self.fade_edit
        {
            return GainEdit::SelectionFade {
                clips: self.targets.clone(),
                edit,
            };
        }
        let clip = self.clip.id();
        match (self.handle, self.trim_frame) {
            (Handle::InBottom | Handle::OutBottom, Some(frame)) => GainEdit::FadeTrim {
                clip,
                frame,
                edge: if self.handle == Handle::InBottom {
                    TrimEdge::Left
                } else {
                    TrimEdge::Right
                },
            },
            _ => GainEdit::Fade {
                clip,
                fade: self.preview,
            },
        }
    }

    pub(super) fn affects_track(&self, track: &Track) -> bool {
        self.track == track.id()
            || (self.fade_edit.is_some()
                && !self.targets.is_empty()
                && track.clips().iter().any(|c| self.targets.contains(&c.id())))
    }
}

pub(super) fn fade_edit_for_drag(
    handle: Handle,
    preview: ClipFade,
    trim_frame: Option<u64>,
    vertical_unlocked: bool,
    double_click: bool,
) -> Option<ClipFadeEdit> {
    if trim_frame.is_some() {
        return None;
    }
    if double_click {
        return Some(match handle {
            Handle::InTop => ClipFadeEdit::ResetIn,
            Handle::OutTop => ClipFadeEdit::ResetOut,
            Handle::InCurve => ClipFadeEdit::InCurve {
                curve: 0,
                position: 500,
                law: FadeCurveLaw::Linear,
            },
            Handle::OutCurve => ClipFadeEdit::OutCurve {
                curve: 0,
                position: 500,
                law: FadeCurveLaw::Linear,
            },
            Handle::InBottom => ClipFadeEdit::InFloor { floor: 0 },
            Handle::OutBottom => ClipFadeEdit::OutFloor { floor: 0 },
        });
    }
    match handle {
        Handle::InTop => Some(ClipFadeEdit::FadeIn {
            frames: preview.fade_in(),
        }),
        Handle::OutTop => Some(ClipFadeEdit::FadeOut {
            frames: preview.fade_out(),
        }),
        Handle::InCurve => Some(ClipFadeEdit::InCurve {
            curve: preview.in_curve(),
            position: preview.in_position(),
            law: preview.curve_laws()[0],
        }),
        Handle::OutCurve => Some(ClipFadeEdit::OutCurve {
            curve: preview.out_curve(),
            position: preview.out_position(),
            law: preview.curve_laws()[1],
        }),
        Handle::InBottom => vertical_unlocked.then_some(ClipFadeEdit::InFloor {
            floor: preview.in_floor(),
        }),
        Handle::OutBottom => vertical_unlocked.then_some(ClipFadeEdit::OutFloor {
            floor: preview.out_floor(),
        }),
    }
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
                            event.modifiers.secondary(),
                            event.modifiers.shift,
                            event.modifiers.alt,
                        )
                    })
                    .or_else(|| {
                        released.map(|event| {
                            (
                                event.position,
                                event.modifiers.secondary(),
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
            || self.has_blocking_overlay()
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
            && !self.is_clip_locked_by_bounce(drag.clip.id())
            && self.interaction.clip_paint_gesture.is_none()
            && self.interaction.active_clip_drag.is_none()
            && self.interaction.active_trim_drag.is_none()
            && self.midi_editor.active_trim_drag.is_none()
            && !self.persistence.save_dialog_open
            && !self.persistence.export_dialog_open
            && !self.has_blocking_overlay()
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
                        && self.arrangement_body_contains_y(y)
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
    /// Return the active, unlocked audio clip IDs in the current multi-clip
    /// selection when `anchor` is part of a multi-clip selection; returns empty
    /// for single-clip edits.
    pub(super) fn multi_fade_targets(&self, anchor: ClipId) -> Vec<ClipId> {
        if !self.clip_is_selected(anchor) || self.selected_clip_count() <= 1 {
            return Vec::new();
        }
        let Some(state) = self.state.as_ref() else {
            return Vec::new();
        };
        let targets: Vec<ClipId> = self
            .selected_clip_ids()
            .into_iter()
            .filter(|id| {
                !self.is_clip_locked_by_bounce(*id)
                    && state
                        .project
                        .clip(*id)
                        .is_some_and(|clip| self.displayed_clip_active(*id, clip.active()))
            })
            .collect();
        if targets.len() > 1 && targets.contains(&anchor) {
            targets
        } else {
            Vec::new()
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
            let next_edit =
                fade_edit_for_drag(drag.handle, next, trim_frame, drag.vertical_unlocked, false);
            if drag.preview != next
                || drag.preview_clip != preview_clip
                || drag.fade_edit != next_edit
            {
                drag.preview = next;
                drag.preview_clip = preview_clip;
                drag.fade_edit = next_edit;
                let edit = drag.moved.then(|| drag.edit());
                self.set_held_gain_audition(edit);
                cx.notify();
            }
        }
    }
    pub(super) fn multi_fade_changes_any(&self, targets: &[ClipId], edit: ClipFadeEdit) -> bool {
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let tempo = state.project.tempo_map();
        targets.iter().any(|id| {
            state.project.clip(*id).is_some_and(|clip| {
                edit.apply_to_clip(clip, tempo)
                    .is_ok_and(|next| next != clip.retained_fade())
            })
        })
    }
    pub(super) fn finish_fade_gesture(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(drag) = self.interaction.active_fade_drag.take() else {
            return;
        };
        let edit = drag.edit();
        let primary_changed = drag.preview != drag.original
            || drag
                .preview_clip
                .as_ref()
                .is_some_and(|clip| clip != drag.clip.as_ref());
        let any_changed = primary_changed
            || matches!(&edit, GainEdit::SelectionFade {clips,edit} if self.multi_fade_changes_any(clips,*edit));
        if self.focus.is_focused(window)
            && self.fade_drag_current(&drag)
            && drag.moved
            && any_changed
        {
            let command = edit.command();
            self.finish_gain_audition();
            self.interaction.pending_fade = Some(PendingFade {
                receipt: super::pending_edit::Receipt::new(self.project_generation),
                command: command.clone(),
                drag,
            });
            if !self.enqueue(Request::Edit(command)) {
                self.retire_pending_fade();
            }
        } else {
            self.set_held_gain_audition(None);
        }
        cx.notify();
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
    pub(super) fn affects_track(&self, track: &Track) -> bool {
        self.drag.affects_track(track)
    }
    fn source_current(&self, view: &EditorView) -> bool {
        self.drag.generation == view.project_generation
            && view.state.as_ref().is_some_and(|s| {
                s.project.clip(self.drag.clip.id()) == Some(self.drag.clip.as_ref())
                    && self
                        .drag
                        .targets
                        .iter()
                        .all(|id| s.project.clip(*id).is_some())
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
                (
                    Some(ClipCommand::EditClips { clips, edit }),
                    ClipCommand::EditClips { clips: c, edit: e },
                ) => (clips, edit) == (c, e),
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
        let removed = self.interaction.pending_fade.take().is_some();
        if removed {
            self.service.retire_arrangement_gain_audition();
        }
        removed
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
