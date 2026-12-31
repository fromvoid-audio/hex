//! Independent, transient cameras in output-root and original-media frame clocks.
//! Navigation reveals blank space without changing edit bounds or project history.
use super::*;
use gpui::{Context, MouseButton, MouseMoveEvent, MouseUpEvent, ScrollWheelEvent, Window, px};

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Pan {
    owner: (ClipId, u64),
    revision: u64,
    source: bool,
    bounds: Bounds<Pixels>,
    origin: f32,
    viewport: SignedFrameViewport,
    minimum: i128,
    maximum: i128,
}

impl State {
    /// Manual cameras use offsets from editor bounds. Preserve their absolute
    /// output-root frames when the same retained root gains or loses placement
    /// metadata, including Undo/Redo. A replacement root has its own clock.
    pub(super) fn install_frame_space(&mut self, root: &AudioClipEdit, bounds: (u64, u64)) {
        let retained = self.frame_domain.as_ref().is_some_and(|prior| {
            std::sync::Arc::ptr_eq(prior, &root.domain) || prior.as_ref() == root.domain.as_ref()
        });
        if !retained {
            self.canonical_start = None;
            self.start_grip = None;
        }
        if retained && let Some((first, _)) = self.frame_bounds {
            let rebase = |view: Viewport, negative: u64| {
                let start = i128::from(first) + i128::from(view.start)
                    - i128::from(negative)
                    - i128::from(bounds.0);
                (
                    Viewport {
                        start: u64::try_from(start.max(0)).unwrap_or(u64::MAX),
                        length: view.length,
                    },
                    u64::try_from((-start).max(0)).unwrap_or(u64::MAX),
                )
            };
            if let Some(view) = self.viewport {
                let (view, negative) = rebase(view, self.negative_pan);
                self.viewport = Some(view);
                self.negative_pan = negative;
            }
            if let Some(Some(view)) = self.fit_back {
                let (view, negative) = rebase(view, self.fit_back_negative);
                self.fit_back = Some(Some(view));
                self.fit_back_negative = negative;
            }
        }
        self.frame_bounds = Some(bounds);
        self.frame_domain = Some(root.domain.clone());
    }
}

impl EditorView {
    pub(in crate::editor) fn sync_audio_navigation(&mut self) {
        let Some((clip_id, root, revision)) = self.event_context() else {
            return;
        };
        let owner = (clip_id, self.project_generation);
        let opening = self.audio_detail.event.owner != Some(owner);
        if opening {
            let clipboard = self.audio_detail.event.clipboard.take();
            let pending = self.audio_detail.event.pending.take();
            let source_view = self.audio_detail.event.source_view;
            self.audio_detail.event = State {
                owner: Some(owner),
                revision,
                cursor: loop_fit_bounds(&root)
                    .unwrap_or_else(|| editor_bounds(&root))
                    .0,
                clipboard,
                pending,
                source_view,
                ..State::default()
            };
        }
        let remember_coordinates = self.audio_detail.event.revision != revision
            || self.audio_detail.event.frame_clip.is_none();
        if self.audio_detail.event.revision != revision
            && let Some(state) = self.state.as_ref()
            && let Some(current) = state.project.editable_audio_clip(clip_id)
            && let Some(previous) = self.audio_detail.event.frame_clip.as_ref()
            && let Some(shift) = current.audio_event_coordinate_shift_from(previous)
            && shift != 0
        {
            let previous_root = previous.audio_event_root();
            // Keep the same frame of the scope at the same screen position.
            // A placed musical clip's camera starts at root zero, while its
            // scope moves within that root during a signed rebase.
            let tempo = state.project.tempo_map();
            let scope_offset = |edit: &AudioClipEdit| {
                let scope = edit.root_frame_at(edit.view_start, tempo).ok()?;
                let origin = edit.root_frame_at(editor_bounds(edit).0, tempo).ok()?;
                Some(i128::from(scope) - i128::from(origin))
            };
            let camera_delta = scope_offset(&root)
                .zip(scope_offset(&previous_root))
                .map_or(0, |(next, before)| next - before);
            let state = &mut self.audio_detail.event;
            let translate_camera = |view: &mut Viewport, negative: &mut u64| {
                let start = i128::from(view.start) - i128::from(*negative) + camera_delta;
                view.start = u64::try_from(start.max(0)).unwrap_or(u64::MAX);
                *negative = u64::try_from((-start).max(0)).unwrap_or(u64::MAX);
            };
            if let Some(view) = state.viewport.as_mut() {
                translate_camera(view, &mut state.negative_pan);
            }
            if let Some(Some(view)) = state.fit_back.as_mut() {
                translate_camera(view, &mut state.fit_back_negative);
            }
            let length = root.domain.clock.length();
            let shifted = |position: u64| {
                (i128::from(position) + i128::from(shift)).clamp(0, i128::from(length)) as u64
            };
            state.cursor = shifted(state.cursor);
            state.range = state.range.and_then(|(a, b)| {
                let (a, b) = (shifted(a), shifted(b));
                (a < b).then_some((a, b))
            });
            state.canonical_start = state.canonical_start.and_then(|(raw, _)| {
                let raw = shifted(raw);
                root.root_frame_at(raw, tempo)
                    .ok()
                    .map(|frame| (raw, frame))
            });
            state.start_grip = state
                .start_grip
                .map(|(raw, offset, length)| (shifted(raw), offset, length));
        }
        if (self.audio_detail.event.revision != revision
            || self.audio_detail.event.frame_bounds.is_none())
            && let Some(tempo) = self.state.as_ref().map(|s| s.project.tempo_map())
        {
            let (first, end) = editor_bounds(&root);
            if let (Ok(first), Ok(end)) = (
                root.root_frame_at(first, tempo),
                root.root_frame_at(end, tempo),
            ) {
                self.audio_detail
                    .event
                    .install_frame_space(&root, (first, end));
                let current = self.state.as_ref().and_then(|s| {
                    let clip = s.project.editable_audio_clip(clip_id)?;
                    let position = hex_project::AudioViewProjection::new(clip, tempo)
                        .ok()?
                        .play_start_position()
                        .ok()??;
                    Some((position, root.root_frame_at(position, tempo).ok()?))
                });
                let window = self.event_frame_window(&root);
                let old_start = self.audio_detail.event.canonical_start;
                if current != old_start
                    && let (Some((_, old_frame)), Some((position, frame))) = (old_start, current)
                    && window
                        .shifted(i128::from(first))
                        .is_some_and(|view| view.contains(i128::from(old_frame)))
                {
                    let local = i128::from(frame) - i128::from(first);
                    let start = if let Some((_, offset, length)) = self
                        .audio_detail
                        .event
                        .start_grip
                        .filter(|(point, _, _)| *point == position)
                    {
                        let offset = (u128::from(offset) * u128::from(window.length)
                            / u128::from(length.max(1)))
                        .min(u128::from(u64::MAX)) as u64;
                        local - i128::from(offset)
                    } else if local < window.start {
                        local
                    } else if window.end().is_some_and(|end| local > end) {
                        local - i128::from(window.length)
                    } else {
                        window.start
                    };
                    self.store_event_camera(SignedFrameViewport {
                        start,
                        length: window.length,
                    });
                }
                self.audio_detail.event.canonical_start = current;
            }
        }
        if self.audio_detail.event.revision != revision {
            let (first, last) = content_bounds(&root);
            let state = &mut self.audio_detail.event;
            state.gesture = None;
            state.cursor = state.cursor.clamp(first, last);
            // Retained-root selections survive moving loop bounds.
            state.range = state.range.and_then(|(a, b)| {
                let a = a.max(first);
                let b = b.min(last);
                (a < b).then_some((a, b))
            });
            state.revision = revision;
        }
        if opening && let Some(range) = loop_fit_bounds(&root) {
            self.fit_audio_interval(range, false);
        }
        if remember_coordinates {
            self.audio_detail.event.frame_clip = self
                .state
                .as_ref()
                .and_then(|state| state.project.editable_audio_clip(clip_id))
                .cloned();
        }
    }

    pub(super) fn event_navigation_limit(&self, root: &AudioClipEdit) -> u64 {
        let Some(state) = self.state.as_ref() else {
            return 0;
        };
        let frame = |p| root.root_frame_at(p, state.project.tempo_map()).ok();
        let Some(first) = frame(editor_bounds(root).0) else {
            return 0;
        };
        let placement = self
            .detail_clip_id()
            .and_then(|id| state.project.editable_audio_clip(id))
            .map_or(0, |c| c.start());
        (u64::MAX - first).min(u64::MAX - placement)
    }

    fn source_extent(&self) -> u64 {
        self.state
            .as_ref()
            .and_then(|s| {
                s.project
                    .editable_audio_clip(self.detail_clip_id()?)
                    .and_then(|c| s.project.asset(c.asset()))
            })
            .map_or(0, |a| a.playback_frames())
    }
    pub(in crate::editor) fn audio_source_viewport(&self) -> SignedFrameViewport {
        self.audio_detail
            .event
            .source_viewport
            .unwrap_or_else(|| Viewport::fit(self.source_extent()).into())
    }
    fn audio_navigation(&self) -> Option<(SignedFrameViewport, i128, i128, i128)> {
        if !self.event_context_current() {
            return None;
        }
        if self.audio_detail.event.source_view {
            let clip = self
                .state
                .as_ref()?
                .project
                .editable_audio_clip(self.detail_clip_id()?)?;
            Some((
                self.audio_source_viewport(),
                -i128::from(u64::MAX),
                i128::from(u64::MAX),
                i128::from(clip.source_offset().saturating_add(clip.source_phase())),
            ))
        } else {
            let (_, root, _) = self.event_context()?;
            let tempo = self.state.as_ref()?.project.tempo_map();
            let first = root.root_frame_at(editor_bounds(&root).0, tempo).ok()?;
            let cursor = i128::from(
                root.root_frame_at(self.audio_detail.event.cursor, tempo)
                    .ok()?,
            ) - i128::from(first);
            Some((
                self.event_frame_window(&root),
                -i128::from(u64::MAX),
                i128::from(self.event_navigation_limit(&root)),
                cursor,
            ))
        }
    }
    fn set_audio_navigation(&mut self, viewport: SignedFrameViewport) {
        if self.audio_detail.event.source_view {
            self.audio_detail.event.source_viewport = Some(viewport);
        } else {
            self.store_event_camera(viewport);
        }
    }
    pub(in crate::editor) fn begin_audio_pan(
        &mut self,
        source: bool,
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.audio_navigation_idle() || self.audio_detail.event.source_view != source {
            return false;
        }
        let Some(bounds) = (if source {
            self.audio_detail.event.source_bounds
        } else {
            self.audio_detail.event.bounds
        }) else {
            return false;
        };
        let width = f32::from(bounds.size.width);
        let origin = f32::from(position.x);
        if !bounds.contains(&position) || !width.is_finite() || width <= 0.0 || !origin.is_finite()
        {
            return false;
        }
        let Some((viewport, minimum, maximum, _)) = self.audio_navigation() else {
            return false;
        };
        let Some(owner) = self.audio_detail.event.owner else {
            return false;
        };
        let pan = Pan {
            owner,
            revision: self.audio_detail.event.revision,
            source,
            bounds,
            origin,
            viewport,
            minimum,
            maximum,
        };
        let entity = cx.entity().downgrade();
        let cancelled = entity.clone();
        if !window.capture_pointer(
            cx.entity_id(),
            MouseButton::Middle,
            gpui::CursorStyle::ClosedHand,
            move |event, window, cx| {
                let moved = event.downcast_ref::<MouseMoveEvent>();
                let released = event
                    .downcast_ref::<MouseUpEvent>()
                    .filter(|e| e.button == MouseButton::Middle);
                let Some(position) = moved
                    .map(|e| e.position)
                    .or_else(|| released.map(|e| e.position))
                else {
                    return;
                };
                let _ = entity.update(cx, |view, cx| {
                    if view.audio_detail.event.pan != Some(pan) {
                        return;
                    }
                    if !view.audio_detail.clip_view_open
                        || view.device_panel.active
                        || !view.audio_detail.focus.is_focused(window)
                        || view.audio_detail.event.owner != Some(pan.owner)
                        || view.audio_detail.event.revision != pan.revision
                        || view.audio_detail.event.source_view != pan.source
                        || !view.event_context_current()
                    {
                        view.audio_detail.event.pan = None;
                    } else {
                        let x = f32::from(position.x);
                        if x.is_finite() {
                            let delta = (-(f64::from(x) - f64::from(pan.origin))
                                * pan.viewport.length as f64
                                / f64::from(pan.bounds.size.width))
                            .round() as i128;
                            if let Some(next) = pan.viewport.pan(pan.minimum, pan.maximum, delta) {
                                view.set_audio_navigation(next);
                            }
                        }
                        if released.is_some() || !x.is_finite() {
                            view.audio_detail.event.pan = None;
                        }
                    }
                    cx.notify();
                });
            },
            move |_, cx| {
                let _ = cancelled.update(cx, |view, cx| {
                    if view.audio_detail.event.pan == Some(pan) {
                        view.audio_detail.event.pan = None;
                        cx.notify();
                    }
                });
            },
            cx,
        ) {
            return false;
        }
        self.audio_detail.focus.focus(window);
        self.audio_detail.event.pan = Some(pan);
        true
    }

    pub(in crate::editor) fn renew_audio_pan(
        &self,
        source: bool,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        owner: gpui::EntityId,
    ) {
        if let Some(pan) = self.audio_detail.event.pan
            && pan.source == source
            && pan.bounds == bounds
            && self.audio_detail.event.owner == Some(pan.owner)
            && self.audio_detail.event.revision == pan.revision
            && self.audio_detail.clip_view_open
            && !self.device_panel.active
            && self.audio_detail.focus.is_focused(window)
            && self.audio_detail.event.source_view == source
            && self.event_context_current()
        {
            window.renew_pointer_capture(owner, gpui::CursorStyle::ClosedHand);
        }
    }

    pub(super) fn audio_navigation_idle(&self) -> bool {
        self.audio_detail.event.pan.is_none()
            && !self.clip_loop_held()
            && !self.edit_pending()
            && self.audio_detail.event.pending.is_none()
            && self.audio_detail.event.gesture.is_none()
            && self.interaction.context_menu.is_none()
    }
    pub(in crate::editor) fn event_zoom(&mut self, inward: bool) {
        if !self.audio_navigation_idle() {
            return;
        }
        if let Some((viewport, minimum, maximum, cursor)) = self.audio_navigation()
            && let Some(viewport) = viewport.zoom(minimum, maximum, cursor, inward, false)
        {
            self.set_audio_navigation(viewport);
        }
    }
    pub(in crate::editor) fn event_pan(&mut self, right: bool) {
        if !self.audio_navigation_idle() {
            return;
        }
        if let Some((viewport, minimum, maximum, _)) = self.audio_navigation() {
            let delta = i128::from((viewport.length / 2).max(1)) * if right { 1 } else { -1 };
            if let Some(viewport) = viewport.pan(minimum, maximum, delta) {
                self.set_audio_navigation(viewport);
            }
        }
    }
    pub(in crate::editor) fn audio_fit_all(&mut self) {
        if !self.audio_navigation_idle() {
            return;
        }
        if self.audio_detail.event.source_view {
            self.audio_detail.event.source_viewport = None;
        } else {
            self.audio_detail.event.viewport = None;
            self.audio_detail.event.negative_pan = 0;
            if let Some((_, root, _)) = self.event_context() {
                let range = loop_fit_bounds(&root).unwrap_or_else(|| content_bounds(&root));
                if range != editor_bounds(&root) {
                    self.fit_audio_interval(range, false);
                }
            }
        }
    }

    pub(in crate::editor) fn fit_selected_audio_clip(&mut self) {
        self.sync_audio_navigation();
        if self.audio_detail.event.source_view {
            if self.event_context_current() && self.audio_navigation_idle() {
                self.fit_audio_source(false);
            }
        } else {
            self.audio_fit_all();
        }
    }

    pub(super) fn source_fit(&mut self, back: bool) -> bool {
        if !self.event_context_current() || !self.audio_navigation_idle() {
            return false;
        }
        if back {
            let Some(prior) = self.audio_detail.event.source_fit_back.take() else {
                return false;
            };
            self.audio_detail.event.source_viewport = prior;
        } else {
            return self.fit_audio_source(true);
        }
        true
    }

    fn fit_audio_source(&mut self, remember: bool) -> bool {
        let Some(clip) = self
            .state
            .as_ref()
            .and_then(|s| s.project.editable_audio_clip(self.detail_clip_id()?))
        else {
            return false;
        };
        let Some(end) = clip.source_offset().checked_add(clip.source_length()) else {
            return false;
        };
        let Some(next) =
            super::super::zoom_fit::interval(clip.source_offset(), end, self.source_extent(), 1)
        else {
            return false;
        };
        let next = SignedFrameViewport::from(next);
        if next == self.audio_source_viewport() {
            return false;
        }
        if remember {
            self.audio_detail.event.source_fit_back = Some(self.audio_detail.event.source_viewport);
        }
        self.audio_detail.event.source_viewport = Some(next);
        true
    }
    pub(in crate::editor) fn audio_navigation_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        source: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> bool {
        if source != self.audio_detail.event.source_view
            || !self.audio_navigation_idle()
            || cx.has_active_drag()
            || window.is_pointer_dragging()
        {
            return false;
        }
        let Some(bounds) = (if source {
            self.audio_detail.event.source_bounds
        } else {
            self.audio_detail.event.bounds
        }) else {
            return false;
        };
        let width = f32::from(bounds.size.width);
        if !bounds.contains(&event.position) || !width.is_finite() || width <= 0.0 {
            return false;
        }
        let delta = event.physical_delta().pixel_delta(px(80.0));
        let (dx, dy) = (f32::from(delta.x), -f32::from(delta.y));
        if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
            return false;
        }
        let Some((mut viewport, minimum, maximum, _)) = self.audio_navigation() else {
            return false;
        };
        let fraction =
            ((f32::from(event.position.x) - f32::from(bounds.left())) / width).clamp(0.0, 1.0);
        let Some(anchor) = viewport
            .start
            .checked_add((viewport.length as f64 * f64::from(fraction)) as i128)
        else {
            return false;
        };
        let wheel = if source {
            &mut self.audio_detail.event.source_wheel
        } else {
            &mut self.audio_detail.event.wheel
        };
        *wheel = (*wheel + dy.clamp(-320.0, 320.0)).clamp(-320.0, 320.0);
        for _ in 0..4 {
            if wheel.abs() < 80.0 {
                break;
            }
            let inward = *wheel < 0.0;
            if let Some(next) = viewport.zoom(minimum, maximum, anchor, inward, true) {
                viewport = next;
            }
            *wheel += if inward { 80.0 } else { -80.0 };
        }
        let Some(viewport) = viewport.pan(
            minimum,
            maximum,
            (-f64::from(dx).clamp(-f64::from(width), f64::from(width)) * viewport.length as f64
                / f64::from(width))
            .round() as i128,
        ) else {
            return false;
        };
        self.set_audio_navigation(viewport);
        true
    }
}
