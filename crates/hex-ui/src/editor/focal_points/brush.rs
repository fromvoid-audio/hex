//! Captured Arrangement track-mark brush strokes with receipt-backed released display.
//!
//! While mark brush mode (`'`) is active in Arrangement view:
//! - Dragging across one or more track lanes paints `[start, end)` with the active
//!   brush (snapped to the Arrangement grid, or freehand with Cmd/platform).
//! - Clicking empty lane space paints a single grid cell (or 1 beat when snap is off).
//! - Clicking an existing mark of the same brush type erases it; clicking a mark of a
//!   different brush type repaints it with the active brush.
//! - Holding Alt/Option while clicking or dragging erases marks.
//!
//! Released strokes keep their frozen preview alive under [`Receipt`] custody until
//! the matching FIFO worker terminal arrives (or the request is refused), preventing
//! release flicker.
use super::{FocalRangeTarget, focal_hover_color};
use crate::editor::pending_edit::{Disposition, Receipt};
use crate::editor::{EditorView, ViewState, musical_time::SnapGrid, viewport::Viewport};
use crate::theme;
use gpui::{
    AnyElement, Context, CursorStyle, Hsla, MouseButton, Window, div, prelude::*, px, relative, rgb,
};
use hex_project::{BeatTime, Command, FocalMarkTarget, FocalRange, MarkTypeId, Project, TrackId};
use hex_session::service::{Event, Request};
use std::sync::Arc;

const DRAG_THRESHOLD_PX: f64 = 3.0;

#[derive(Clone, Debug, PartialEq, Eq)]
enum SubmittedBrushCommand {
    Paint {
        tracks: Vec<TrackId>,
        start: BeatTime,
        end: BeatTime,
        mark_type: FocalMarkTarget,
    },
    Erase {
        track: TrackId,
        start: BeatTime,
        end: BeatTime,
    },
}

impl SubmittedBrushCommand {
    fn matches(&self, request: &Request) -> bool {
        match (self, request) {
            (
                Self::Paint {
                    tracks,
                    start,
                    end,
                    mark_type,
                },
                Request::Edit(cmd),
            ) => matches!(
                cmd.as_track(),
                Some(hex_project::TrackCommand::ToggleTrackFocalRange {
                    tracks: req_tracks,
                    start: req_start,
                    end: req_end,
                    mark_type: req_mark_type,
                }) if tracks == req_tracks
                    && start == req_start
                    && end == req_end
                    && mark_type == req_mark_type
            ),
            (Self::Erase { track, start, end }, Request::Edit(cmd)) => matches!(
                cmd.as_track(),
                Some(hex_project::TrackCommand::RemoveTrackFocalRange {
                    track: req_track,
                    start: req_start,
                    end: req_end,
                }) if track == req_track && start == req_start && end == req_end
            ),
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum BrushPreview {
    Paint {
        tracks: Vec<TrackId>,
        start: BeatTime,
        end: BeatTime,
        mark_type: FocalMarkTarget,
    },
    Erase {
        tracks: Vec<TrackId>,
        start: BeatTime,
        end: BeatTime,
    },
}

pub(super) struct FocalBrushStroke {
    anchor_x: f32,
    anchor_y: f32,
    anchor_track: TrackId,
    end_track: TrackId,
    anchor_beat: BeatTime,
    end_beat: BeatTime,
    cell_start: BeatTime,
    cell_end: BeatTime,
    hit_range: Option<FocalRangeTarget>,
    mark_type: FocalMarkTarget,
    accent: u32,
    label: String,
    erase: bool,
    moved: bool,
    generation: u64,
    revision: u64,
    viewport: Viewport,
    snap: SnapGrid,
    source: Arc<ViewState>,
    // None owns held pointer input; Some owns immutable released display only.
    receipt: Option<Receipt>,
    submitted: Option<SubmittedBrushCommand>,
}

impl FocalBrushStroke {
    fn stamp(&self) -> (u64, u64, TrackId, BeatTime) {
        (
            self.generation,
            self.revision,
            self.anchor_track,
            self.anchor_beat,
        )
    }

    pub(super) fn has_receipt(&self) -> bool {
        self.receipt.is_some()
    }
}

fn tracks_between(project: &Project, anchor: TrackId, end: TrackId) -> Vec<TrackId> {
    let tracks = project.tracks();
    let Some(a) = tracks.iter().position(|t| t.id() == anchor) else {
        return Vec::new();
    };
    let Some(b) = tracks.iter().position(|t| t.id() == end) else {
        return vec![anchor];
    };
    let (first, last) = if a <= b { (a, b) } else { (b, a) };
    tracks[first..=last].iter().map(|t| t.id()).collect()
}

fn mark_target_matches_type(
    target: FocalMarkTarget,
    mark_type: MarkTypeId,
    project: &Project,
) -> bool {
    match target {
        FocalMarkTarget::Existing(id) => id == mark_type,
        FocalMarkTarget::Starter(index) => project
            .mark_types()
            .get(index)
            .is_some_and(|mt| mt.id() == mark_type),
    }
}

fn track_overlaps_span(
    project: &Project,
    track_id: TrackId,
    start: BeatTime,
    end: BeatTime,
) -> bool {
    project.track(track_id).is_some_and(|track| {
        track
            .focal_ranges()
            .iter()
            .any(|range| range.end() > start && range.start() < end)
    })
}

fn resolve_brush_preview(stroke: &FocalBrushStroke) -> Option<BrushPreview> {
    let project = &stroke.source.project;
    if !stroke.moved {
        if let Some(target) = stroke.hit_range {
            let same_type =
                mark_target_matches_type(stroke.mark_type, target.range.mark_type(), project);
            if stroke.erase || same_type {
                return Some(BrushPreview::Erase {
                    tracks: vec![target.track],
                    start: target.range.start(),
                    end: target.range.end(),
                });
            }
            return Some(BrushPreview::Paint {
                tracks: vec![target.track],
                start: target.range.start(),
                end: target.range.end(),
                mark_type: stroke.mark_type,
            });
        }
        if stroke.erase {
            return None;
        }
        return Some(BrushPreview::Paint {
            tracks: vec![stroke.anchor_track],
            start: stroke.cell_start,
            end: stroke.cell_end,
            mark_type: stroke.mark_type,
        });
    }

    let tracks = tracks_between(project, stroke.anchor_track, stroke.end_track);
    if tracks.is_empty() {
        return None;
    }
    let (start, end) = if stroke.anchor_beat != stroke.end_beat {
        (
            stroke.anchor_beat.min(stroke.end_beat),
            stroke.anchor_beat.max(stroke.end_beat),
        )
    } else {
        (stroke.cell_start, stroke.cell_end)
    };
    if start >= end {
        return None;
    }
    if stroke.erase {
        let hit_tracks: Vec<TrackId> = tracks
            .into_iter()
            .filter(|&id| track_overlaps_span(project, id, start, end))
            .collect();
        if hit_tracks.is_empty() {
            return None;
        }
        Some(BrushPreview::Erase {
            tracks: hit_tracks,
            start,
            end,
        })
    } else {
        Some(BrushPreview::Paint {
            tracks,
            start,
            end,
            mark_type: stroke.mark_type,
        })
    }
}

impl EditorView {
    pub(in crate::editor) fn focal_brush_held(&self) -> bool {
        self.interaction
            .focal_delete
            .brush_stroke
            .as_ref()
            .is_some_and(|stroke| stroke.receipt.is_none())
    }

    fn focal_brush_available(&self) -> bool {
        self.is_mark_brush_mode()
            && self.interaction.clip_name_edit.is_none()
            && !self.timeline_nav.sections.naming()
            && !self.tracks.name.is_editing()
            && !self.edit_pending()
            && self.interaction.context_menu.is_none()
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open
            && !self.persistence.save_dialog_open
            && !self.persistence.export_dialog_open
            && self.interaction.active_clip_drag.is_none()
            && self.browser.active_audio_drag.is_none()
            && self.device_panel.active_native_drag.is_none()
            && self.interaction.active_trim_drag.is_none()
            && self.interaction.active_fade_drag.is_none()
            && self.midi_editor.active_trim_drag.is_none()
            && self
                .interaction
                .focal_delete
                .brush_stroke
                .as_ref()
                .is_none_or(|stroke| stroke.receipt.is_none())
    }

    fn focal_brush_is_current(&self, stroke: &FocalBrushStroke) -> bool {
        self.focal_brush_available()
            && self.state.as_ref().is_some_and(|state| {
                stroke.generation == self.project_generation
                    && stroke.revision == state.revision
                    && stroke.viewport == self.visible_viewport(state.timeline_frames)
                    && stroke.snap == self.timeline_nav.snap_grid
                    && state.project.track(stroke.anchor_track).is_some()
            })
    }

    pub(in crate::editor) fn begin_focal_brush(
        &mut self,
        x: f32,
        y: f32,
        modifiers: gpui::Modifiers,
        theme: impl theme::ThemeSource,
    ) -> bool {
        if !x.is_finite() || !y.is_finite() || !self.focal_brush_available() {
            return false;
        }
        let Some((track, lane)) = self.visible_lane_at(x, y) else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        let Some(frame) = crate::editor::seek::pointer_to_frame(x, lane.left, lane.width, viewport)
        else {
            return false;
        };
        let grid = self
            .timeline_nav
            .snap_grid
            .with_platform_modifier(modifiers.platform);
        let tempo = state.project.tempo_map();
        let Some(nearest) = tempo
            .frame_to_beat(frame)
            .ok()
            .and_then(|beat| grid.snap_beat(&state.project, beat, viewport, lane.width))
        else {
            return false;
        };
        let Ok(nearest_frame) = tempo.beat_to_frame(nearest) else {
            return false;
        };
        let cell_start = if nearest_frame > frame {
            let Some(left) =
                grid.adjacent_beat(&state.project, nearest, viewport, lane.width, false)
            else {
                return false;
            };
            left
        } else {
            nearest
        };
        let cell_end = if grid.is_off() {
            cell_start
                .raw()
                .checked_add(BeatTime::ONE.raw())
                .map(BeatTime::from_raw)
        } else {
            grid.adjacent_beat(&state.project, cell_start, viewport, lane.width, true)
        };
        let Some(cell_end) = cell_end.filter(|end| *end > cell_start) else {
            return false;
        };
        let hit_range = self.hit_test_focal_range(x, y);
        let (mark_type, accent, label) = self.active_brush_visual(theme);

        self.interaction.focal_delete.brush_stroke = Some(FocalBrushStroke {
            anchor_x: x,
            anchor_y: y,
            anchor_track: track,
            end_track: track,
            anchor_beat: nearest,
            end_beat: nearest,
            cell_start,
            cell_end,
            hit_range,
            mark_type,
            accent,
            label,
            erase: modifiers.alt,
            moved: false,
            generation: self.project_generation,
            revision: state.revision,
            viewport,
            snap: self.timeline_nav.snap_grid,
            source: Arc::clone(state),
            receipt: None,
            submitted: None,
        });
        self.interaction.focal_delete.consumed_mouse_down = true;
        self.interaction.focal_delete.hovered = None;
        self.interaction.pointer_down = None;
        self.interaction.suppress_cursor_click = true;
        self.cancel_time_selection_gesture();
        true
    }

    /// Native pointer capture owns held drag input only; cancelling capture never
    /// retires an already-submitted receipt.
    pub(in crate::editor) fn capture_focal_brush(
        &self,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> bool {
        let Some(held) = self
            .interaction
            .focal_delete
            .brush_stroke
            .as_ref()
            .filter(|stroke| stroke.receipt.is_none())
        else {
            return false;
        };
        let stamp = held.stamp();
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            CursorStyle::Crosshair,
            move |event, window, cx| {
                let moved = event.downcast_ref::<gpui::MouseMoveEvent>();
                let released = event
                    .downcast_ref::<gpui::MouseUpEvent>()
                    .filter(|e| e.button == MouseButton::Left);
                let Some((position, modifiers)) = moved
                    .map(|e| (e.position, e.modifiers))
                    .or_else(|| released.map(|e| (e.position, e.modifiers)))
                else {
                    return;
                };
                let _ = owner.update(cx, |view, cx| {
                    if !view
                        .interaction
                        .focal_delete
                        .brush_stroke
                        .as_ref()
                        .is_some_and(|stroke| stroke.receipt.is_none() && stroke.stamp() == stamp)
                    {
                        return;
                    }
                    let changed = if !view.focus.is_focused(window) {
                        view.cancel_focal_brush()
                    } else if released.is_some() {
                        view.finish_focal_brush(
                            f32::from(position.x),
                            f32::from(position.y),
                            modifiers,
                        )
                    } else {
                        view.update_focal_brush(
                            f32::from(position.x),
                            f32::from(position.y),
                            modifiers,
                        )
                    };
                    if changed {
                        cx.notify();
                    }
                });
            },
            move |_, cx| {
                let _ = cancelled.update(cx, |view, cx| {
                    if view
                        .interaction
                        .focal_delete
                        .brush_stroke
                        .as_ref()
                        .is_some_and(|stroke| stroke.receipt.is_none() && stroke.stamp() == stamp)
                        && view.cancel_focal_brush()
                    {
                        cx.notify();
                    }
                });
            },
            cx,
        )
    }

    pub(in crate::editor) fn update_focal_brush(
        &mut self,
        x: f32,
        y: f32,
        modifiers: gpui::Modifiers,
    ) -> bool {
        if !self.focal_brush_held() {
            return false;
        }
        let Some(stroke) = self.interaction.focal_delete.brush_stroke.as_ref() else {
            return false;
        };
        if !x.is_finite() || !y.is_finite() || !self.focal_brush_is_current(stroke) {
            return self.cancel_focal_brush();
        }
        let Some((track, lane)) = self.visible_lane_near_y(y) else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return self.cancel_focal_brush();
        };
        let viewport = stroke.viewport;
        let Some(frame) = crate::editor::seek::pointer_to_frame(x, lane.left, lane.width, viewport)
        else {
            return false;
        };
        let grid = self
            .timeline_nav
            .snap_grid
            .with_platform_modifier(modifiers.platform);
        let Some(nearest) = state
            .project
            .tempo_map()
            .frame_to_beat(frame)
            .ok()
            .and_then(|beat| grid.snap_beat(&state.project, beat, viewport, lane.width))
        else {
            return false;
        };
        let Some(stroke) = self.interaction.focal_delete.brush_stroke.as_mut() else {
            return false;
        };
        let pointer_delta = f64::from(x - stroke.anchor_x).hypot(f64::from(y - stroke.anchor_y));
        let next_moved = stroke.moved
            || pointer_delta >= DRAG_THRESHOLD_PX
            || track != stroke.anchor_track
            || nearest != stroke.anchor_beat;
        let next_erase = modifiers.alt;
        if stroke.moved == next_moved
            && stroke.end_track == track
            && stroke.end_beat == nearest
            && stroke.erase == next_erase
        {
            return false;
        }
        stroke.moved = next_moved;
        stroke.end_track = track;
        stroke.end_beat = nearest;
        stroke.erase = next_erase;
        true
    }

    pub(in crate::editor) fn finish_focal_brush(
        &mut self,
        x: f32,
        y: f32,
        modifiers: gpui::Modifiers,
    ) -> bool {
        if !self.focal_brush_held() {
            return false;
        }
        self.update_focal_brush(x, y, modifiers);
        let Some(mut stroke) = self.interaction.focal_delete.brush_stroke.take() else {
            self.interaction.focal_delete.consumed_mouse_down = false;
            return true;
        };
        self.interaction.focal_delete.consumed_mouse_down = false;
        self.interaction.suppress_cursor_click = true;
        if !self.focal_brush_is_current(&stroke) {
            return true;
        }
        let Some(preview) = resolve_brush_preview(&stroke) else {
            return true;
        };
        match preview {
            BrushPreview::Paint {
                tracks,
                start,
                end,
                mark_type,
            } => {
                self.remember_active_mark_target(mark_type);
                let submitted = SubmittedBrushCommand::Paint {
                    tracks: tracks.clone(),
                    start,
                    end,
                    mark_type,
                };
                stroke.receipt = Some(Receipt::new(stroke.generation));
                stroke.submitted = Some(submitted);
                self.interaction.focal_delete.brush_stroke = Some(stroke);
                self.enqueue(Request::Edit(Command::from(
                    hex_project::TrackCommand::ToggleTrackFocalRange {
                        tracks,
                        start,
                        end,
                        mark_type,
                    },
                )));
            }
            BrushPreview::Erase { tracks, start, end } => {
                if let Some(&last_track) = tracks.last() {
                    let submitted = SubmittedBrushCommand::Erase {
                        track: last_track,
                        start,
                        end,
                    };
                    stroke.receipt = Some(Receipt::new(stroke.generation));
                    stroke.submitted = Some(submitted);
                    self.interaction.focal_delete.brush_stroke = Some(stroke);
                    for track in tracks {
                        self.enqueue(Request::Edit(Command::from(
                            hex_project::TrackCommand::RemoveTrackFocalRange { track, start, end },
                        )));
                    }
                }
            }
        }
        true
    }

    pub(in crate::editor) fn cancel_focal_brush(&mut self) -> bool {
        if !self.focal_brush_held() {
            return false;
        }
        self.interaction.focal_delete.consumed_mouse_down = false;
        self.interaction.focal_delete.brush_stroke.take().is_some()
    }

    pub(in crate::editor) fn pending_focal_brush_matches(&self, request: &Request) -> bool {
        self.interaction
            .focal_delete
            .brush_stroke
            .as_ref()
            .is_some_and(|stroke| {
                stroke.receipt.as_ref().is_some_and(Receipt::is_queued)
                    && stroke
                        .submitted
                        .as_ref()
                        .is_some_and(|submitted| submitted.matches(request))
            })
    }

    pub(in crate::editor) fn focal_brush_submitted(&mut self) {
        if let Some(receipt) = self
            .interaction
            .focal_delete
            .brush_stroke
            .as_mut()
            .and_then(|stroke| stroke.receipt.as_mut())
        {
            receipt.submitted(self.worker_requests_pending);
        }
    }

    pub(in crate::editor) fn retire_pending_focal_brush(&mut self) -> bool {
        if self
            .interaction
            .focal_delete
            .brush_stroke
            .as_ref()
            .is_none_or(|stroke| stroke.receipt.is_none())
        {
            return false;
        }
        self.interaction.focal_delete.brush_stroke.take().is_some()
    }

    pub(in crate::editor) fn focal_brush_request_complete(&mut self, event: &Event) {
        if event.project_replaced {
            self.cancel_focal_brush();
        }
        let disposition = self
            .interaction
            .focal_delete
            .brush_stroke
            .as_mut()
            .and_then(|stroke| stroke.receipt.as_mut())
            .map_or(Disposition::Waiting, |receipt| {
                receipt.observe(
                    self.project_generation,
                    event.project_replaced,
                    event.request_complete,
                )
            });
        if disposition != Disposition::Waiting {
            self.retire_pending_focal_brush();
        }
    }

    /// True when a released erase receipt covers `range` on `track`, so the lane
    /// overlay hides the stale canonical range until the worker ACK lands.
    pub(super) fn focal_brush_pending_erases_range(
        &self,
        track: TrackId,
        range: FocalRange,
    ) -> bool {
        let Some(stroke) = self
            .interaction
            .focal_delete
            .brush_stroke
            .as_ref()
            .filter(|stroke| stroke.has_receipt())
        else {
            return false;
        };
        let Some(BrushPreview::Erase { tracks, start, end }) = resolve_brush_preview(stroke) else {
            return false;
        };
        tracks.contains(&track) && start <= range.start() && range.end() <= end
    }

    /// Live brush preview overlay for `track` during held drags and released
    /// receipt custody.
    pub(in crate::editor) fn focal_brush_preview_overlay(
        &self,
        track: TrackId,
        viewport: Viewport,
        scale_factor: f32,
        theme: impl theme::ThemeSource,
    ) -> Option<AnyElement> {
        let active_theme = theme.active_theme();
        let stroke = self.interaction.focal_delete.brush_stroke.as_ref()?;
        if stroke.receipt.is_none() && !self.focal_brush_is_current(stroke) {
            return None;
        }
        let preview = resolve_brush_preview(stroke)?;
        let (tracks, start, end, is_erase) = match preview {
            BrushPreview::Paint {
                tracks, start, end, ..
            } => (tracks, start, end, false),
            BrushPreview::Erase { tracks, start, end } => (tracks, start, end, true),
        };
        if !tracks.contains(&track) || viewport.length == 0 {
            return None;
        }
        // A released erase hides the erased canonical range directly instead of
        // drawing a highlight box while waiting for the ACK.
        if is_erase && stroke.receipt.is_some() {
            return None;
        }
        let viewport_end = viewport.end()?;
        let tempo = stroke.source.project.tempo_map();
        let start_frame = tempo.beat_to_frame(start).ok()?;
        let end_frame = tempo.beat_to_frame(end).ok()?;
        let visible_start = start_frame.max(viewport.start);
        let visible_end = end_frame.min(viewport_end);
        if visible_start >= visible_end {
            return None;
        }
        let left_frac = (visible_start - viewport.start) as f32 / viewport.length as f32;
        let width_frac = (visible_end - visible_start) as f32 / viewport.length as f32;
        let hairline = 1.0 / scale_factor.max(1.0);
        let label_bg = theme::color_in(active_theme, theme::PaletteRole::Background);

        if is_erase {
            let accent =
                focal_hover_color(theme::color_in(active_theme, theme::PaletteRole::Secondary));
            return Some(
                div()
                    .debug_selector(move || format!("focal-brush-erase-preview-{}", track.value()))
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(relative(left_frac))
                    .w(relative(width_frac))
                    .overflow_hidden()
                    .bg(Hsla::from(rgb(accent)).alpha(0.18))
                    .border_1()
                    .border_color(Hsla::from(rgb(accent)).alpha(0.9))
                    .into_any_element(),
            );
        }

        let accent = stroke.accent;
        let label = (!stroke.label.is_empty() && width_frac >= 0.02).then(|| stroke.label.clone());
        Some(
            div()
                .debug_selector(move || format!("focal-brush-preview-{}", track.value()))
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(left_frac))
                .w(relative(width_frac))
                .overflow_hidden()
                .bg(Hsla::from(rgb(accent)).alpha(0.28))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(2.5))
                        .bg(rgb(accent)),
                )
                .child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(px(1.5))
                        .bg(Hsla::from(rgb(accent)).alpha(0.75)),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(px(hairline.max(1.5)))
                        .bg(Hsla::from(rgb(accent)).alpha(0.85)),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .w(px(hairline.max(1.5)))
                        .bg(Hsla::from(rgb(accent)).alpha(0.85)),
                )
                .when_some(label, |el, name| {
                    el.child(
                        div()
                            .absolute()
                            .top(px(4.0))
                            .left(px(4.0))
                            .max_w(relative(0.92))
                            .px(px(4.0))
                            .py(px(1.0))
                            .rounded(px(2.0))
                            .bg(Hsla::from(rgb(label_bg)).alpha(0.68))
                            .text_size(px(9.0))
                            .line_height(px(11.0))
                            .text_color(rgb(accent))
                            .line_clamp(1)
                            .text_ellipsis()
                            .child(theme::text(name)),
                    )
                })
                .into_any_element(),
        )
    }
}
