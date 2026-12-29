//! Audio clip scope bar in the event editor's retained-root viewport.
//! Window input capture ends independently of the existing clip-loop receipt.
use super::*;
use crate::editor::audio_event_editor::editor_bounds;
use crate::editor::{musical_time::SnapGrid, signed_frame_viewport::SignedFrameViewport};
use gpui::{Bounds, Context, Div, MouseButton, Pixels, canvas, div, prelude::*, px, relative};
use hex_project::AudioClipEdit;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Handle {
    Start,
    End,
    Body,
}

impl Handle {
    fn index(self) -> usize {
        match self {
            Self::Start => 0,
            Self::End => 1,
            Self::Body => 2,
        }
    }
    fn cursor(self, held: bool) -> gpui::CursorStyle {
        match self {
            Self::Start => gpui::CursorStyle::ResizeLeft,
            Self::End => gpui::CursorStyle::ResizeRight,
            Self::Body if held => gpui::CursorStyle::ClosedHand,
            Self::Body => gpui::CursorStyle::OpenHand,
        }
    }
}

#[derive(Clone)]
pub(super) struct Gesture {
    generation: u64,
    revision: u64,
    clip: ClipId,
    root: AudioClipEdit,
    clip_start: u64,
    viewport: SignedFrameViewport,
    bounds: Bounds<Pixels>,
    handle: Handle,
    down_x: f32,
    preview: (u64, u64),
    looping: bool,
    grid: SnapGrid,
}
impl EditorView {
    pub(in crate::editor) fn reconcile_audio_loop(&mut self) {
        if self
            .audio_detail
            .clip_loop
            .audio_gesture
            .as_ref()
            .is_some_and(|g| {
                g.generation != self.project_generation
                    || self.detail_clip_id() != Some(g.clip)
                    || self.state.as_ref().is_none_or(|s| {
                        s.revision != g.revision || s.project.clip(g.clip).is_none()
                    })
                    || g.grid != self.audio_loop_grid()
                    || self.audio_detail.event.source_view
            })
        {
            self.cancel_audio_loop_gesture();
        }
    }
    pub(in crate::editor) fn cancel_audio_loop_gesture(&mut self) -> bool {
        self.cancel_clip_slide() | self.audio_detail.clip_loop.audio_gesture.take().is_some()
    }
    fn capture_audio_loop(
        &self,
        gesture: &Gesture,
        window: &mut gpui::Window,
        cx: &Context<Self>,
    ) -> bool {
        let generation = gesture.generation;
        let revision = gesture.revision;
        let clip = gesture.clip;
        let handle = gesture.handle;
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            handle.cursor(true),
            move |event, window, cx| {
                let moved = event.downcast_ref::<gpui::MouseMoveEvent>();
                let released = event
                    .downcast_ref::<gpui::MouseUpEvent>()
                    .filter(|e| e.button == MouseButton::Left);
                let Some(position) = moved
                    .map(|e| e.position)
                    .or_else(|| released.map(|e| e.position))
                else {
                    return;
                };
                let _ = owner.update(cx, |view, cx| {
                    if !view
                        .audio_detail
                        .clip_loop
                        .audio_gesture
                        .as_ref()
                        .is_some_and(|g| {
                            g.generation == generation
                                && g.revision == revision
                                && g.clip == clip
                                && g.handle == handle
                        })
                    {
                        return;
                    }
                    let changed = if !view.audio_detail.clip_view_open
                        || view.device_panel.active
                        || view.audio_detail.event.source_view
                        || !view.audio_detail.focus.is_focused(window)
                        || !f32::from(position.x).is_finite()
                        || !f32::from(position.y).is_finite()
                    {
                        view.cancel_audio_loop_gesture()
                    } else {
                        let platform = moved
                            .map(|e| e.modifiers.secondary())
                            .or_else(|| released.map(|e| e.modifiers.secondary()))
                            .unwrap_or(false);
                        let changed = view.audio_loop_update(f32::from(position.x), platform);
                        if released.is_some()
                            && let Some(g) = view.audio_detail.clip_loop.audio_gesture.take()
                            && g.preview != g.root.loop_bounds()
                        {
                            view.commit_audio_clip_loop(
                                g.clip,
                                AudioViewResizeOperation::ScopeRange {
                                    start: g.preview.0,
                                    end: g.preview.1,
                                    looping: g.looping,
                                },
                            );
                        }
                        changed
                    };
                    if changed || released.is_some() {
                        cx.notify();
                    }
                });
            },
            move |_, cx| {
                let _ = cancelled.update(cx, |view, cx| {
                    if view
                        .audio_detail
                        .clip_loop
                        .audio_gesture
                        .as_ref()
                        .is_some_and(|g| {
                            g.generation == generation
                                && g.revision == revision
                                && g.clip == clip
                                && g.handle == handle
                        })
                    {
                        view.cancel_audio_loop_gesture();
                        cx.notify();
                    }
                });
            },
            cx,
        )
    }
    fn audio_loop_update(&mut self, x: f32, platform: bool) -> bool {
        let Some(mut g) = self.audio_detail.clip_loop.audio_gesture.take() else {
            return false;
        };
        let Some(state) = &self.state else {
            return true;
        };
        if !x.is_finite()
            || self.project_generation != g.generation
            || state.revision != g.revision
            || self.detail_clip_id() != Some(g.clip)
            || self.edit_pending()
            || self.audio_detail.clip_loop.audio_bounds != Some(g.bounds)
            || self.event_frame_window(&g.root) != g.viewport
            || g.grid != self.audio_loop_grid()
        {
            return true;
        }
        let previous = g.preview;
        let (loop_start, loop_end) = g.root.loop_bounds();
        if (x - g.down_x).abs() >= 3.0 {
            let tempo = state.project.tempo_map();
            let clip = state.project.clip(g.clip);
            let play_start = if g.looping && g.handle == Handle::End {
                clip.and_then(|clip| hex_project::AudioViewProjection::new(clip, tempo).ok())
                    .and_then(|projection| projection.play_start_position().ok().flatten())
            } else {
                None
            };
            let horizon = g
                .root
                .root_frame_at(g.root.domain.clock.length(), tempo)
                .ok();
            let width = f32::from(g.bounds.size.width);
            if let Some(horizon) = horizon {
                let offset =
                    (f64::from(x - g.down_x) / f64::from(width) * g.viewport.length as f64).round();
                let Ok(edge) = g.root.root_frame_at(
                    match g.handle {
                        Handle::Start | Handle::Body => loop_start,
                        Handle::End => loop_end,
                    },
                    tempo,
                ) else {
                    self.audio_detail.clip_loop.audio_gesture = Some(g);
                    return false;
                };
                let raw = (i128::from(edge)
                    + offset.clamp(-(u64::MAX as f64), u64::MAX as f64) as i128)
                    .clamp(0, i128::from(horizon)) as u64;
                let absolute = i128::from(g.clip_start) + i128::from(raw);
                let snapped = self
                    .event_project_window(&g.root)
                    .and_then(|window| {
                        g.grid.with_platform_modifier(platform).snap_signed_frame(
                            &state.project,
                            absolute,
                            window,
                            width,
                        )
                    })
                    .map_or(raw, |frame| {
                        (frame - i128::from(g.clip_start)).clamp(0, i128::from(horizon)) as u64
                    });
                if let Ok(position) = g.root.root_position_at(snapped, tempo) {
                    match g.handle {
                        Handle::Start => g.preview.0 = position.min(loop_end - 1),
                        Handle::End => {
                            let min_end = if g.looping {
                                loop_start.max(play_start.unwrap_or(0)) + 1
                            } else {
                                loop_start + 1
                            };
                            g.preview.1 = position.clamp(
                                min_end.min(g.root.domain.clock.length()),
                                g.root.domain.clock.length(),
                            );
                        }
                        Handle::Body => {
                            let length = loop_end - loop_start;
                            let max_start = g.root.domain.clock.length().saturating_sub(length);
                            let start = position.min(max_start);
                            g.preview = (start, start + length);
                        }
                    }
                }
            }
        } else {
            g.preview = (loop_start, loop_end);
        }
        let changed = g.preview != previous;
        self.audio_detail.clip_loop.audio_gesture = Some(g);
        changed
    }
    pub(in crate::editor) fn held_audio_looping_scope_end(&self, clip: ClipId) -> Option<u64> {
        let state = self.state.as_ref()?;
        self.audio_detail
            .clip_loop
            .audio_gesture
            .as_ref()
            .filter(|g| {
                g.clip == clip
                    && g.generation == self.project_generation
                    && g.revision == state.revision
                    && g.looping
            })
            .map(|g| g.preview.1)
    }
    pub(in crate::editor) fn audio_scope_preview_active(
        &self,
        clip: ClipId,
        state: &super::super::ViewState,
    ) -> bool {
        self.pending_clip_loop_audio(clip).is_some()
            || self
                .audio_detail
                .clip_loop
                .audio_gesture
                .as_ref()
                .is_some_and(|g| {
                    g.clip == clip
                        && g.generation == self.project_generation
                        && g.revision == state.revision
                        && g.preview != g.root.loop_bounds()
                })
            || (self.detail_clip_id() == Some(clip)
                && (self.held_audio_play_start_position().is_some()
                    || self.held_audio_clip_end_position().is_some()))
            || self
                .audio_detail
                .clip_controls
                .play_start_preview_clip(self, clip)
                .is_some()
    }
    /// Arrangement geometry and peaks share the detail editor's held and
    /// released scope/start/end edit through its ordinary receipt.
    pub(in crate::editor) fn audio_scope_display_clip<'a>(
        &'a self,
        clip: &'a Clip,
        state: &super::super::ViewState,
    ) -> std::borrow::Cow<'a, Clip> {
        if let Some(g) = self
            .audio_detail
            .clip_loop
            .audio_gesture
            .as_ref()
            .filter(|g| {
                g.clip == clip.id()
                    && g.generation == self.project_generation
                    && g.revision == state.revision
                    && g.preview != g.root.loop_bounds()
            })
            && let Some(asset) = state.project.asset(clip.asset())
            && let Ok(preview) = hex_project::preview_audio_view_resize(
                clip,
                state.project.tempo_map(),
                asset.playback_frames(),
                self.audio_scope_operation(g.clip, g.preview.0, g.preview.1, g.looping),
            )
        {
            return std::borrow::Cow::Owned(preview);
        }
        if self.detail_clip_id() == Some(clip.id())
            && let Some(position) = self.held_audio_play_start_position()
            && let Some(asset) = state.project.asset(clip.asset())
            && let Ok(preview) = hex_project::preview_audio_view_resize(
                clip,
                state.project.tempo_map(),
                asset.playback_frames(),
                AudioViewResizeOperation::PlayStart { position },
            )
        {
            return std::borrow::Cow::Owned(preview);
        }
        if self.detail_clip_id() == Some(clip.id())
            && let Some(position) = self.held_audio_clip_end_position()
            && let Some(asset) = state.project.asset(clip.asset())
            && let Ok(preview) = hex_project::preview_audio_view_resize(
                clip,
                state.project.tempo_map(),
                asset.playback_frames(),
                AudioViewResizeOperation::ClipEnd { position },
            )
        {
            return std::borrow::Cow::Owned(preview);
        }
        if let Some(preview) = self
            .audio_detail
            .clip_controls
            .play_start_preview_clip(self, clip.id())
        {
            return std::borrow::Cow::Borrowed(preview);
        }
        std::borrow::Cow::Borrowed(self.pending_clip_loop_audio(clip.id()).unwrap_or(clip))
    }
    pub(super) fn displayed_audio_scope(&self, clip: &Clip, revision: u64) -> (u64, u64) {
        self.audio_detail
            .clip_loop
            .audio_gesture
            .as_ref()
            .filter(|g| {
                g.generation == self.project_generation
                    && g.revision == revision
                    && g.clip == clip.id()
            })
            .map(|g| g.preview)
            .unwrap_or_else(|| {
                let shown = self.pending_clip_loop_audio(clip.id()).unwrap_or(clip);
                shown
                    .audio_edit()
                    .map_or((0, shown.duration()), AudioClipEdit::loop_bounds)
            })
    }

    pub(in crate::editor) fn audio_loop_ruler(
        &mut self,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let state = self.state.as_ref()?;
        let clip = self
            .detail_clip_id()
            .and_then(|id| state.project.clip(id))?;
        let id = clip.id();
        let generation = self.project_generation;
        let revision = state.revision;
        let root = clip.audio_event_root();
        let viewport = self.event_frame_window(&root);
        if self
            .audio_detail
            .clip_loop
            .audio_gesture
            .as_ref()
            .is_some_and(|g| {
                g.generation != self.project_generation
                    || g.revision != state.revision
                    || g.clip != id
            })
        {
            self.audio_detail.clip_loop.audio_gesture = None;
        }
        let pending = self.pending_clip_loop_audio(id).map(Clip::audio_event_root);
        let root_loop = root.loop_bounds();
        let (start, end) = self.displayed_audio_scope(clip, revision);
        let display = pending.as_ref().unwrap_or(&root);
        let looping = display.placement.map_or(display.domain.looping, |p| {
            p.mode == hex_project::AudioViewMode::Repeat
        });
        let refusal = hex_project::preview_view_resize(
            clip,
            state.project.tempo_map(),
            AudioViewResizeOperation::ScopeRange {
                start: root_loop.0,
                end: root_loop.1,
                looping,
            },
        )
        .err()
        .map(|e| e.to_string());
        let editable = refusal.is_none();
        let first = root
            .root_frame_at(editor_bounds(&root).0, state.project.tempo_map())
            .ok();
        let position = |value| {
            root.root_frame_at(value, state.project.tempo_map())
                .ok()
                .zip(first)
                .and_then(|(frame, first)| {
                    viewport
                        .shifted(i128::from(first))?
                        .fraction(i128::from(frame))
                })
        };
        let (a, b) = (position(start), position(end));
        let active_theme = crate::theme::ActiveTheme::get(cx);
        let mut ruler = crate::editor::timeline_strip::loop_surface(active_theme)
            .id("audio-loop-ruler")
            .debug_selector(|| "audio-loop-ruler".into())
            .w_full()
            .track_focus(&self.audio_detail.focus)
            .when(editable && root.content_view.is_none(), |ruler| {
                ruler.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                        view.open_clip_scope_menu(
                            id,
                            generation,
                            revision,
                            event.position,
                            window,
                            cx,
                        );
                    }),
                )
            })
            .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
                if !hovered && view.audio_detail.clip_loop.clear_audio_hover() {
                    cx.notify();
                }
            }));
        let description = refusal.unwrap_or_else(|| {
            format!(
                shortcut!(
                    "clip scope · looping {} · drag scope bar or its ends · right-click to follow · [/] sets start/end · w/l uses time selection · hold ",
                    cmd,
                    " to invert snap"
                ),
                if looping { "on" } else { "off" }
            )
        });
        ruler = ruler.tooltip(move |_, cx| {
            cx.new(|_| crate::editor::transport::MiniTooltip {
                kind: crate::tooltips::Kind::control("scope bar"),
                description: description.clone().into(),
            })
            .into()
        });
        if let (Some(a), Some(b)) = (a, b) {
            let body_start = a.clamp(0.0, 1.0);
            let body_end = b.clamp(0.0, 1.0);
            let layout = scope_hit_layout(
                self.audio_detail
                    .clip_loop
                    .audio_bounds
                    .map(|b| f32::from(b.size.width)),
                body_start,
                body_end,
                (0.0..=1.0).contains(&a),
                (0.0..=1.0).contains(&b),
            );
            let bar_hovered = self.audio_detail.clip_loop.audio_gesture.is_some()
                || (editable
                    && !self.has_blocking_overlay()
                    && !window.is_pointer_dragging()
                    && self.audio_detail.clip_loop.audio_hovered()
                    && self
                        .audio_detail
                        .clip_loop
                        .audio_bounds
                        .is_some_and(|bounds| {
                            audio_scope_hit(
                                bounds,
                                body_start,
                                body_end,
                                a,
                                b,
                                layout,
                                window.mouse_position(),
                            )
                        }));
            if self.audio_detail.clip_loop.audio_gesture.is_none() && !bar_hovered {
                self.audio_detail.clip_loop.clear_audio_hover();
            }
            ruler = ruler.children(crate::editor::timeline_strip::loop_range(
                active_theme,
                a,
                b,
                looping,
                bar_hovered,
                self.clip_follows_scope(id),
                crate::editor::timeline_strip::ScopeMarkers::Audio,
            ));
            let order = if layout.prioritize_body {
                // Too narrow to distinguish edges from a body drag: give the body hit priority.
                [
                    (Handle::Start, a, "audio-loop-start"),
                    (Handle::End, b, "audio-loop-end"),
                    (Handle::Body, body_start, "audio-scope-body"),
                ]
            } else {
                // Keep a centered body lane exposed while giving both edges independent hit targets.
                [
                    (Handle::Body, body_start, "audio-scope-body"),
                    (Handle::Start, a, "audio-loop-start"),
                    (Handle::End, b, "audio-loop-end"),
                ]
            };
            for (handle, at, selector) in order {
                if !editable
                    || !(0.0..=1.0).contains(&at)
                    || (handle == Handle::Body && body_start >= body_end)
                {
                    continue;
                }
                ruler = ruler.child(
                    div()
                        .id(selector)
                        .debug_selector(move || selector.into())
                        .absolute()
                        .left(relative(at as f32))
                        .top_0()
                        .h_full()
                        .when(handle == Handle::Body, |target| {
                            target.w(relative((body_end - body_start) as f32))
                        })
                        .when(handle != Handle::Body, |target| {
                            target.w(px(layout.edge_width))
                        })
                        .when(handle == Handle::End, |target| {
                            target.ml(px(-layout.edge_width))
                        })
                        .cursor(handle.cursor(false))
                        .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
                            if view
                                .audio_detail
                                .clip_loop
                                .set_audio_hover(handle.index(), *hovered)
                            {
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                                if !f32::from(event.position.x).is_finite()
                                    || !f32::from(event.position.y).is_finite()
                                    || !view.audio_detail.clip_view_open
                                    || view.device_panel.active
                                    || view.audio_detail.event.source_view
                                    || view.edit_pending()
                                    || view.audio_detail.clip_loop.pending.is_some()
                                    || view.audio_detail.clip_loop.audio_gesture.is_some()
                                    || view.audio_detail.event.gesture.is_some()
                                {
                                    return;
                                }
                                let Some(state) = &view.state else {
                                    return;
                                };
                                if state.revision != revision
                                    || view.project_generation != generation
                                {
                                    return;
                                }
                                let Some(clip) = state
                                    .project
                                    .clip(id)
                                    .filter(|_| view.detail_clip_id() == Some(id))
                                else {
                                    return;
                                };
                                let Some(bounds) =
                                    view.audio_detail.clip_loop.audio_bounds.filter(|b| {
                                        f32::from(b.size.width).is_finite()
                                            && f32::from(b.size.width) > 0.0
                                    })
                                else {
                                    return;
                                };
                                let root = clip.audio_event_root();
                                let gesture = Gesture {
                                    generation: view.project_generation,
                                    revision: state.revision,
                                    clip: id,
                                    preview: root.loop_bounds(),
                                    viewport: view.event_frame_window(&root),
                                    root,
                                    clip_start: clip.start(),
                                    bounds,
                                    handle,
                                    down_x: f32::from(event.position.x),
                                    looping,
                                    grid: view.audio_loop_grid(),
                                };
                                if !view.capture_audio_loop(&gesture, window, cx) {
                                    return;
                                }
                                view.audio_detail.clip_loop.audio_gesture = Some(gesture);
                                view.audio_detail.focus.focus(window);
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ),
                );
            }
        }
        let entity = cx.entity();
        Some(
            ruler.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        entity.update(cx, |view, cx| {
                            let old = view.audio_detail.clip_loop.audio_bounds;
                            let changed = old.is_some_and(|old| old != bounds);
                            let width_changed = old.is_none_or(|old| {
                                (f32::from(old.size.width) - f32::from(bounds.size.width)).abs()
                                    > 0.5
                            });
                            view.audio_detail.clip_loop.audio_bounds = Some(bounds);
                            if changed {
                                view.cancel_audio_loop_gesture();
                            }
                            if width_changed {
                                cx.notify();
                            }
                        });
                        // Canonical context is reconciled by clip_detail_view;
                        // only witness this existing held geometry during paint.
                        let view = entity.read(cx);
                        if view.audio_detail.clip_view_open
                            && !view.device_panel.active
                            && !view.audio_detail.event.source_view
                            && view.audio_detail.focus.is_focused(window)
                            && let Some(g) = view.audio_detail.clip_loop.audio_gesture.as_ref()
                            && g.bounds == bounds
                            && g.generation == view.project_generation
                            && view
                                .state
                                .as_ref()
                                .is_some_and(|s| s.revision == g.revision)
                        {
                            window.renew_pointer_capture(entity.entity_id(), g.handle.cursor(true));
                        }
                    },
                )
                .absolute()
                .inset_0(),
            ),
        )
    }
}

const AUDIO_SCOPE_EDGE_MAX_WIDTH: f32 = 7.0;
const AUDIO_SCOPE_EDGE_MIN_WIDTH: f32 = 3.0;
const AUDIO_SCOPE_BODY_MIN_WIDTH: f32 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct ScopeHitLayout {
    edge_width: f32,
    prioritize_body: bool,
}

fn scope_hit_layout(
    ruler_width: Option<f32>,
    body_start: f64,
    body_end: f64,
    has_start: bool,
    has_end: bool,
) -> ScopeHitLayout {
    let has_body = body_start < body_end;
    let edge_count = usize::from(has_start) + usize::from(has_end);
    if !has_body || edge_count == 0 {
        return ScopeHitLayout {
            edge_width: AUDIO_SCOPE_EDGE_MAX_WIDTH,
            prioritize_body: false,
        };
    }
    let Some(ruler_width) = ruler_width.filter(|w| w.is_finite() && *w > 0.0) else {
        return ScopeHitLayout {
            edge_width: AUDIO_SCOPE_EDGE_MAX_WIDTH,
            prioritize_body: false,
        };
    };
    let visible_width = ((body_end - body_start) as f32) * ruler_width;
    let min_split_width =
        (edge_count as f32) * AUDIO_SCOPE_EDGE_MIN_WIDTH + AUDIO_SCOPE_BODY_MIN_WIDTH;
    if visible_width < min_split_width {
        ScopeHitLayout {
            edge_width: visible_width.clamp(0.0, AUDIO_SCOPE_EDGE_MAX_WIDTH),
            prioritize_body: true,
        }
    } else {
        let edge_width = ((visible_width - AUDIO_SCOPE_BODY_MIN_WIDTH) / (edge_count as f32))
            .clamp(AUDIO_SCOPE_EDGE_MIN_WIDTH, AUDIO_SCOPE_EDGE_MAX_WIDTH);
        ScopeHitLayout {
            edge_width,
            prioritize_body: false,
        }
    }
}

fn audio_scope_hit(
    bounds: Bounds<Pixels>,
    body_start: f64,
    body_end: f64,
    a: f64,
    b: f64,
    layout: ScopeHitLayout,
    position: gpui::Point<Pixels>,
) -> bool {
    if !bounds.contains(&position) {
        return false;
    }
    let left = f32::from(bounds.origin.x);
    let width = f32::from(bounds.size.width);
    let x = f32::from(position.x);
    if !left.is_finite() || !width.is_finite() || width <= 0.0 || !x.is_finite() {
        return false;
    }
    let contains_x = |min_x: f32, max_x: f32| x >= min_x - 0.5 && x <= max_x + 0.5;
    if body_start < body_end
        && contains_x(
            left + width * body_start as f32,
            left + width * body_end as f32,
        )
    {
        return true;
    }
    if (0.0..=1.0).contains(&a) {
        let edge_left = left + width * a as f32;
        if contains_x(edge_left, edge_left + layout.edge_width) {
            return true;
        }
    }
    if (0.0..=1.0).contains(&b) {
        let edge_right = left + width * b as f32;
        if contains_x(edge_right - layout.edge_width, edge_right) {
            return true;
        }
    }
    false
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "audio_loop_capture_tests.rs"]
mod capture_tests;
