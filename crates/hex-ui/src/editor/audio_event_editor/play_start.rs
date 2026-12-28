//! Saved playback-start input uses the event editor's existing Window lease and
//! the clip-loop owner's ordinary edit receipt. It never seeks transport.
use super::*;
use crate::theme;
use gpui::{
    Context, Div, MouseButton, MouseDownEvent, PathBuilder, Window, canvas, div, point, prelude::*,
    px, relative, rgb,
};

impl EditorView {
    pub(in crate::editor) fn audio_start_cursor(&self) -> Option<u64> {
        let event = &self.audio_detail.event;
        if event.source_view
            || !self.event_context_current()
            || event.pending.is_some()
            || event.gesture.is_some()
            || self.audio_pub.recovery.generation().is_some()
        {
            return None;
        }
        Some(event.cursor)
    }

    pub(super) fn editable_audio_start_cursor(&self) -> Option<u64> {
        let position = self.audio_start_cursor()?;
        let anchor = self.audio_play_start_position()?;
        // A drag may clamp to a playable edge. The menu promises the exact cursor.
        (position != anchor && self.resolve_audio_play_start(anchor, position)? == position)
            .then_some(position)
    }

    pub(in crate::editor) fn held_audio_clip_end_position(&self) -> Option<u64> {
        let gesture = self.audio_detail.event.gesture.as_ref()?;
        if !self.event_context_current() {
            return None;
        }
        match gesture.kind {
            Kind::ClipEnd { position } => Some(position),
            _ => None,
        }
    }
    pub(super) fn audio_clip_end_position(&self) -> Option<(u64, bool)> {
        if let Some(Kind::ClipEnd { position }) =
            self.audio_detail.event.gesture.as_ref().map(|g| g.kind)
        {
            return Some((position, true));
        }
        let state = self.state.as_ref()?;
        let id = self.detail_clip_id()?;
        if let Some(loop_end) = self.held_audio_looping_scope_end(id) {
            return Some((loop_end, false));
        }
        let clip = self
            .pending_clip_loop_audio(id)
            .or_else(|| state.project.clip(id))?;
        let root = clip.audio_event_root();
        let position = root.clip_end_position();
        let looping = root.is_view_looping(clip.looping());
        let editable = !looping
            && root.content_view.is_none()
            && hex_project::preview_view_resize(
                clip,
                state.project.tempo_map(),
                hex_project::AudioViewResizeOperation::ClipEnd { position },
            )
            .is_ok();
        Some((position, editable))
    }
    pub(super) fn audio_clip_end_at_pointer(
        &self,
        root: &AudioClipEdit,
        gesture: &Gesture,
        x: f32,
        platform: bool,
    ) -> Option<u64> {
        let state = self.state.as_ref()?;
        let tempo = state.project.tempo_map();
        let width = f64::from(f32::from(self.audio_detail.event.bounds?.size.width));
        if !x.is_finite() || !width.is_finite() || width <= 0.0 {
            return None;
        }
        let play_start = self.audio_play_start_position()?;
        let first_pos = play_start.checked_add(1)?;
        let clock_len = root.domain.clock.length();
        if first_pos > clock_len {
            return None;
        }
        let anchor = root.root_frame_at(gesture.anchor, tempo).ok()?;
        let first_frame = root.root_frame_at(play_start, tempo).ok()?.checked_add(1)?;
        let end_frame = root.root_frame_at(clock_len, tempo).ok()?;
        if first_frame > end_frame {
            return None;
        }
        let viewport = self.event_viewport(root);
        let delta = ((f64::from(x) - f64::from(gesture.origin_x)) * viewport.length as f64 / width)
            .clamp(-(u64::MAX as f64), u64::MAX as f64)
            .round() as i128;
        let frame = u64::try_from(
            (i128::from(anchor) + delta).clamp(i128::from(first_frame), i128::from(end_frame)),
        )
        .ok()?;
        let raw = root
            .root_position_at(frame, tempo)
            .ok()?
            .clamp(first_pos, clock_len);
        let position = self
            .event_snap_position(raw, platform)
            .unwrap_or(raw)
            .clamp(first_pos, clock_len);
        let source = state.project.clip(self.detail_clip_id()?)?;
        let resolved = hex_project::preview_view_resize(
            source,
            tempo,
            hex_project::AudioViewResizeOperation::ClipEnd { position },
        )
        .ok()?;
        Some(resolved.view_end)
    }
    pub(super) fn begin_audio_clip_end(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !f32::from(event.position.x).is_finite()
            || !f32::from(event.position.y).is_finite()
            || self.interaction.time_selection_key_held
            || self.audio_detail.event.source_view
            || !self.event_context_current()
            || self.edit_pending()
            || self.audio_detail.clip_loop.has_pending()
            || self.audio_detail.event.pending.is_some()
            || self.audio_detail.event.gesture.is_some()
            || cx.has_active_drag()
        {
            return;
        }
        let Some((clip, _, _)) = self.event_context() else {
            return;
        };
        let Some((position, true)) = self.audio_clip_end_position() else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(source) = state.project.clip(clip) else {
            return;
        };
        if let Err(error) = hex_project::preview_view_resize(
            source,
            state.project.tempo_map(),
            hex_project::AudioViewResizeOperation::ClipEnd { position },
        ) {
            self.error = Some(error.0.into());
            cx.notify();
            return;
        }
        let kind = Kind::ClipEnd { position };
        if !self.capture_audio_event_pointer(kind, window, cx) {
            return;
        }
        self.audio_detail.focus.focus(window);
        self.audio_detail.event.gesture = Some(Gesture {
            anchor: position,
            pointer_x: f32::from(event.position.x),
            origin_x: f32::from(event.position.x),
            moved: false,
            kind,
            placement: None,
            operation: None,
        });
        cx.notify();
    }
    pub(in crate::editor) fn held_audio_play_start_position(&self) -> Option<u64> {
        let gesture = self.audio_detail.event.gesture.as_ref()?;
        if !self.event_context_current() {
            return None;
        }
        match gesture.kind {
            Kind::PlayStart { position, .. } => Some(position),
            _ => None,
        }
    }
    pub(super) fn audio_play_start_position(&self) -> Option<u64> {
        if let Some(Kind::PlayStart { position, .. }) =
            self.audio_detail.event.gesture.as_ref().map(|g| g.kind)
        {
            return Some(position);
        }
        let state = self.state.as_ref()?;
        let id = self.detail_clip_id()?;
        let clip = self
            .audio_detail
            .clip_controls
            .play_start_preview_clip(self, id)
            .or_else(|| self.pending_clip_loop_audio(id))
            .or_else(|| state.project.clip(id))?;
        hex_project::AudioViewProjection::new(clip, state.project.tempo_map())
            .ok()?
            .play_start_position()
            .ok()
            .flatten()
    }
    pub(super) fn audio_play_start_at_pointer(
        &self,
        root: &AudioClipEdit,
        gesture: &Gesture,
        x: f32,
        platform: bool,
    ) -> Option<u64> {
        let state = self.state.as_ref()?;
        let tempo = state.project.tempo_map();
        let width = f64::from(f32::from(self.audio_detail.event.bounds?.size.width));
        if !x.is_finite() || !width.is_finite() || width <= 0.0 {
            return None;
        }
        let anchor = root.root_frame_at(gesture.anchor, tempo).ok()?;
        let first = root.root_frame_at(0, tempo).ok()?;
        let end = root.root_frame_at(root.view_end, tempo).ok()?;
        let last_frame = end.checked_sub(1).filter(|frame| *frame >= first)?;
        let viewport = self.event_viewport(root);
        let delta = ((f64::from(x) - f64::from(gesture.origin_x)) * viewport.length as f64 / width)
            .clamp(-(u64::MAX as f64), u64::MAX as f64)
            .round() as i128;
        let frame = u64::try_from(
            (i128::from(anchor) + delta).clamp(i128::from(first), i128::from(last_frame)),
        )
        .ok()?;
        let last = root.view_end.checked_sub(1)?;
        // Pointer coordinates are frames. A final raw beat tick can already
        // project past the last sample, so snapping must share this frame cap.
        let last = root
            .root_position_at(last_frame, tempo)
            .ok()?
            .clamp(0, last);
        let raw = root.root_position_at(frame, tempo).ok()?.clamp(0, last);
        let position = if raw >= content_bounds(root).0 {
            self.event_snap_position(raw, platform)
                .unwrap_or(raw)
                .clamp(0, last)
        } else {
            raw
        };
        self.resolve_audio_play_start(gesture.anchor, position)
    }

    fn resolve_audio_play_start(&self, anchor: u64, position: u64) -> Option<u64> {
        let state = self.state.as_ref()?;
        let tempo = state.project.tempo_map();
        // The live musical phase can change its processing clock. Reuse the
        // owner's scalar resolution for held, pending and canonical markers.
        let source = state.project.clip(self.detail_clip_id()?)?;
        let preview = |position| {
            hex_project::preview_view_resize(
                source,
                tempo,
                hex_project::AudioViewResizeOperation::PlayStart { position },
            )
            .ok()
        };
        let resolved = preview(position)?;
        let original_end = source.start().checked_add(source.duration())?;
        if resolved.frame_end == original_end {
            return resolved.play_start_position;
        }
        let minimum_end = tempo
            .minimum_clip_end_frame(tempo.frame_to_beat(source.start()).ok()?)
            .ok()?;
        if resolved.frame_end >= minimum_end {
            return resolved.play_start_position;
        }
        // Unlooped slips shorten the placement. Search only for an overshoot:
        // the last legal root tick depends on the projected tempo and rounding.
        // An intact short import can keep its existing start.
        if original_end < minimum_end {
            return Some(anchor);
        }
        let mut valid = anchor;
        let mut invalid = position;
        while invalid.saturating_sub(valid) > 1 {
            let mid = u64::midpoint(valid, invalid);
            if preview(mid)?.frame_end >= minimum_end {
                valid = mid;
            } else {
                invalid = mid;
            }
        }
        preview(valid)?.play_start_position
    }
    pub(super) fn begin_audio_play_start(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !f32::from(event.position.x).is_finite()
            || !f32::from(event.position.y).is_finite()
            || self.interaction.time_selection_key_held
            || self.audio_detail.event.source_view
            || !self.event_context_current()
            || self.edit_pending()
            || self.audio_pub.recovery.generation().is_some()
            || self.audio_detail.event.pending.is_some()
            || self.audio_detail.event.gesture.is_some()
            || cx.has_active_drag()
        {
            return;
        }
        let Some((clip, _, _)) = self.event_context() else {
            return;
        };
        let Some(position) = self.audio_play_start_position() else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(source) = state.project.clip(clip) else {
            return;
        };
        if let Err(error) = hex_project::preview_view_resize(
            source,
            state.project.tempo_map(),
            hex_project::AudioViewResizeOperation::PlayStart { position },
        ) {
            self.error = Some(error.0.into());
            cx.notify();
            return;
        }
        let kind = Kind::PlayStart {
            position,
            recovery_attempted: false,
        };
        if !self.capture_audio_event_pointer(kind, window, cx) {
            return;
        }
        self.audio_detail.focus.focus(window);
        self.audio_detail.event.gesture = Some(Gesture {
            anchor: position,
            pointer_x: f32::from(event.position.x),
            origin_x: f32::from(event.position.x),
            moved: false,
            kind,
            placement: None,
            operation: None,
        });
        cx.notify();
    }
}

/// Camera held by the admitted edit's ordinary receipt. Creating a Once
/// placement may expose more root frames; live musical timing can also move the
/// grabbed point in that frame clock. Preserve its visible offset at accepted
/// installation, using the terminal project's projection rather than old frames.
#[derive(Clone, Copy)]
pub(in crate::editor) struct Camera {
    prior: Option<Viewport>,
    prior_negative: u64,
    root: SignedFrameViewport,
    bounds: (u64, u64),
    position: u64,
    offset: u64,
}
impl EditorView {
    pub(in crate::editor) fn audio_play_start_camera(
        &self,
        clip: ClipId,
        position: u64,
    ) -> Option<Camera> {
        let (owner, root, _) = self.event_context()?;
        if owner != clip || !self.event_context_current() {
            return None;
        }
        let tempo = self.state.as_ref()?.project.tempo_map();
        let first = root.root_frame_at(editor_bounds(&root).0, tempo).ok()?;
        let end = root.root_frame_at(editor_bounds(&root).1, tempo).ok()?;
        let viewport = self.event_root_window(&root)?;
        Some(Camera {
            prior: self.audio_detail.event.viewport,
            prior_negative: self.audio_detail.event.negative_pan,
            root: viewport,
            bounds: (first, end),
            position,
            offset: u64::try_from(
                (i128::from(root.root_frame_at(position, tempo).ok()?) - viewport.start).max(0),
            )
            .ok()?,
        })
    }
    /// Called only with the exact terminal's canonical project inside receive.
    pub(in crate::editor) fn install_audio_play_start_camera(
        &mut self,
        clip: ClipId,
        generation: u64,
        camera: Camera,
        project: &hex_project::Project,
    ) {
        if generation != self.project_generation
            || self.audio_detail.event.owner != Some((clip, generation))
        {
            return;
        }
        let Some(source) = project.clip(clip) else {
            return;
        };
        let accepted_position = hex_project::AudioViewProjection::new(source, project.tempo_map())
            .ok()
            .and_then(|projection| projection.play_start_position().ok().flatten());
        if accepted_position != Some(camera.position) {
            return;
        }
        let root = source.audio_event_root();
        let Ok(first) = root.root_frame_at(editor_bounds(&root).0, project.tempo_map()) else {
            return;
        };
        let Ok(end) = root.root_frame_at(editor_bounds(&root).1, project.tempo_map()) else {
            return;
        };
        let Ok(frame) = root.root_frame_at(camera.position, project.tempo_map()) else {
            return;
        };
        let start = i128::from(frame) - i128::from(camera.offset) - i128::from(first);
        self.audio_detail
            .event
            .install_frame_space(&root, (first, end));
        self.audio_detail.event.viewport = if camera.prior.is_none()
            && camera.bounds == (first, end)
            && i128::from(frame) - i128::from(camera.offset) == camera.root.start
        {
            None
        } else {
            Some(Viewport {
                start: u64::try_from(start.max(0)).unwrap_or(u64::MAX),
                length: camera.root.length,
            })
        };
        self.audio_detail.event.negative_pan = if self.audio_detail.event.viewport.is_none() {
            camera.prior_negative
        } else {
            u64::try_from((-start).max(0)).unwrap_or(u64::MAX)
        };
        self.audio_detail.event.canonical_start = Some((camera.position, frame));
        self.audio_detail.event.start_grip =
            Some((camera.position, camera.offset, camera.root.length));
    }
}

impl EditorView {
    /// The marker follows the canonical root-clock query. Only the small arrow
    /// is a drag target; the ruler below it still paints time selections.
    pub(super) fn audio_play_start_marker(
        &self,
        root: &AudioClipEdit,
        viewport: SignedFrameViewport,
        origin_shift: i64,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let state = self.state.as_ref()?;
        let clip = state.project.clip(self.detail_clip_id()?)?;
        let position = self.audio_play_start_position()?;
        let display_position =
            u64::try_from(i128::from(position) + i128::from(origin_shift)).ok()?;
        let frame = root
            .root_frame_at(display_position, state.project.tempo_map())
            .ok()?;
        if !viewport.contains(i128::from(frame)) {
            return None;
        }
        let fraction = viewport.fraction(i128::from(frame))? as f32;
        let editable = hex_project::preview_view_resize(
            clip,
            state.project.tempo_map(),
            hex_project::AudioViewResizeOperation::PlayStart { position },
        )
        .is_ok();
        let active = self
            .audio_detail
            .event
            .gesture
            .as_ref()
            .is_some_and(|g| matches!(g.kind, Kind::PlayStart { .. }));
        let selection_mode = self.interaction.time_selection_key_held;
        let inward = self
            .audio_detail
            .event
            .bounds
            .is_some_and(|bounds| f32::from(bounds.size.width) * (1.0 - fraction) < 10.0);
        let handle_left = if inward { -10.0 } else { -3.0 };
        let hovered = editable
            && !selection_mode
            && !window.is_pointer_dragging()
            && self.audio_detail.event.bounds.is_some_and(|bounds| {
                let x = bounds.left() + bounds.size.width * fraction;
                let pointer = window.mouse_position();
                pointer.x >= x + px(handle_left)
                    && pointer.x <= x + px(handle_left + 13.0)
                    && pointer.y >= bounds.top()
                    && pointer.y <= bounds.top() + px(12.0)
            });
        let color = theme::color_in(
            cx,
            if active || hovered {
                theme::PaletteRole::Primary
            } else {
                theme::PaletteRole::Text
            },
        );
        let selector = if editable {
            "audio-play-start-handle"
        } else {
            "audio-play-start-readonly"
        };
        let handle = div()
            .id(selector)
            .debug_selector(move || selector.into())
            .absolute()
            .left(px(handle_left))
            .top_0()
            .w(px(13.0))
            .h(px(12.0))
            .cursor(if selection_mode {
                gpui::CursorStyle::IBeam
            } else if editable {
                gpui::CursorStyle::ResizeLeftRight
            } else {
                gpui::CursorStyle::Arrow
            })
            .on_hover(cx.listener(|_, _, _, cx| cx.notify()))
            .tooltip(move |_, cx| {
                cx.new(|_| super::super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::control("play start"),
                    description: if editable {
                        shortcut!(
                            "drag saved playback start · hold 2 to select time · ",
                            cmd,
                            " inverts snap · escape cancels"
                        )
                    } else {
                        "play start is read-only for this audio view"
                    }
                    .into(),
                })
                .into()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event, window, cx| {
                    if view.interaction.time_selection_key_held {
                        return;
                    }
                    if editable {
                        view.begin_audio_play_start(event, window, cx);
                    }
                    cx.stop_propagation();
                }),
            );
        let arrow = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let x = bounds.left();
                let y = bounds.top();
                let mut arrow = PathBuilder::fill();
                arrow.move_to(point(x, y));
                arrow.line_to(point(x + px(7.0), y + px(4.0)));
                arrow.line_to(point(x, y + px(8.0)));
                arrow.close();
                if let Ok(path) = arrow.build() {
                    window.paint_path(path, rgb(color));
                }
            },
        )
        .absolute()
        .top(px(2.0))
        .left(px(if inward { -7.0 } else { 0.0 }))
        .w(px(7.0))
        .h(px(8.0));
        Some(
            div()
                .debug_selector(|| "audio-play-start-marker".into())
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(fraction))
                .w(px(1.0))
                .bg(rgb(color))
                .children([handle])
                .children([arrow]),
        )
    }

    /// Clip-end marker (`◀`) in the audio event editor. Active and draggable
    /// when unlooped; dimmed and read-only at single-cycle `loop_end` when
    /// looping.
    pub(super) fn audio_clip_end_marker(
        &self,
        root: &AudioClipEdit,
        viewport: SignedFrameViewport,
        origin_shift: i64,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let state = self.state.as_ref()?;
        let (position, editable) = self.audio_clip_end_position()?;
        let display_position =
            u64::try_from(i128::from(position) + i128::from(origin_shift)).ok()?;
        let frame = root
            .root_frame_at(display_position, state.project.tempo_map())
            .ok()?;
        if !viewport.contains(i128::from(frame)) {
            return None;
        }
        let fraction = viewport.fraction(i128::from(frame))? as f32;
        let active = self
            .audio_detail
            .event
            .gesture
            .as_ref()
            .is_some_and(|g| matches!(g.kind, Kind::ClipEnd { .. }));
        let selection_mode = self.interaction.time_selection_key_held;
        let outward = self
            .audio_detail
            .event
            .bounds
            .is_some_and(|bounds| f32::from(bounds.size.width) * fraction < 10.0);
        let handle_left = if outward { -3.0 } else { -10.0 };
        let hovered = editable
            && !selection_mode
            && !window.is_pointer_dragging()
            && self.audio_detail.event.bounds.is_some_and(|bounds| {
                let x = bounds.left() + bounds.size.width * fraction;
                let pointer = window.mouse_position();
                pointer.x >= x + px(handle_left)
                    && pointer.x <= x + px(handle_left + 13.0)
                    && pointer.y >= bounds.top()
                    && pointer.y <= bounds.top() + px(12.0)
            });
        let color = theme::color_in(
            cx,
            if !editable {
                theme::PaletteRole::Muted
            } else if active || hovered {
                theme::PaletteRole::Primary
            } else {
                theme::PaletteRole::Text
            },
        );
        let selector = if editable {
            "audio-clip-end-handle"
        } else {
            "audio-clip-end-readonly"
        };
        let handle = div()
            .id(selector)
            .debug_selector(move || selector.into())
            .absolute()
            .left(px(handle_left))
            .top_0()
            .w(px(13.0))
            .h(px(12.0))
            .cursor(if selection_mode {
                gpui::CursorStyle::IBeam
            } else if editable {
                gpui::CursorStyle::ResizeLeftRight
            } else {
                gpui::CursorStyle::Arrow
            })
            .on_hover(cx.listener(|_, _, _, cx| cx.notify()))
            .tooltip(move |_, cx| {
                cx.new(|_| super::super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::control("clip end"),
                    description: if editable {
                        shortcut!(
                            "drag clip end · hold 2 to select time · ",
                            cmd,
                            " inverts snap · escape cancels"
                        )
                    } else {
                        "clip end follows loop end while looping"
                    }
                    .into(),
                })
                .into()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event, window, cx| {
                    if view.interaction.time_selection_key_held {
                        return;
                    }
                    if editable {
                        view.begin_audio_clip_end(event, window, cx);
                    }
                    cx.stop_propagation();
                }),
            );
        let arrow = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let x = bounds.left();
                let y = bounds.top();
                let mut arrow = PathBuilder::fill();
                arrow.move_to(point(x + px(7.0), y));
                arrow.line_to(point(x, y + px(4.0)));
                arrow.line_to(point(x + px(7.0), y + px(8.0)));
                arrow.close();
                if let Ok(path) = arrow.build() {
                    window.paint_path(path, rgb(color));
                }
            },
        )
        .absolute()
        .top(px(2.0))
        .left(px(if outward { 0.0 } else { -7.0 }))
        .w(px(7.0))
        .h(px(8.0));
        Some(
            div()
                .debug_selector(|| "audio-clip-end-marker".into())
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(fraction))
                .w(px(1.0))
                .bg(rgb(color))
                .children([handle])
                .children([arrow]),
        )
    }
}
