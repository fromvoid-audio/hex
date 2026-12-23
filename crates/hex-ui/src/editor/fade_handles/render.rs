//! Fade handle preview queries, hit testing, and element rendering.
use super::*;

impl EditorView {
    pub(super) fn displayed_fade_drag(&self) -> Option<&FadeDrag> {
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
    pub(in crate::editor) fn fade_preview(&self, clip: ClipId) -> Option<ClipFade> {
        let drag = self.displayed_fade_drag()?;
        if !drag.moved || drag.preview_clip.is_some() {
            return None;
        }
        if drag.clip.id() == clip {
            return (drag.preview != drag.original).then_some(drag.preview);
        }
        let fade_edit = drag.fade_edit?;
        if !drag.targets.contains(&clip) {
            return None;
        }
        let state = self.state.as_ref()?;
        let target = state.project.clip(clip)?;
        fade_edit
            .apply_to_clip(target, state.project.tempo_map())
            .ok()
            .filter(|next| *next != target.retained_fade())
    }
    pub(in crate::editor) fn fade_trim_preview(&self, clip: ClipId) -> Option<&Clip> {
        self.displayed_fade_drag()
            .filter(|drag| drag.clip.id() == clip && drag.moved)
            .and_then(|drag| drag.preview_clip.as_ref())
    }
    pub(in crate::editor) fn fade_curve_active(&self, clip: ClipId) -> bool {
        self.displayed_fade_drag().is_some_and(|d| {
            d.clip.id() == clip
                || (d.moved
                    && d.preview_clip.is_none()
                    && d.fade_edit.is_some()
                    && d.targets.contains(&clip))
        })
    }

    pub(in crate::editor) fn is_fade_clip_hovered(&self, track: TrackId, clip: ClipId) -> bool {
        self.interaction.hovered_fade_clip == Some((self.project_generation, clip))
            || self
                .interaction
                .hovered_fade_handle
                .and_then(|hover| hover.in_track(self.project_generation, track))
                .is_some_and(|(hovered_clip, _)| hovered_clip == clip)
    }

    pub(super) fn fade_controls(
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
        if !active && self.track_height(track) <= crate::editor::track_layout::HEADER_ONLY_HEIGHT {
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
        if !visible_width.is_finite() || (!active && !fade_controls_fit(visible_width, lane.height))
        {
            return None;
        }
        // Hover and held `f` share these local controls, so the hovered clip
        // shows only the corner-anchored ramps actually visible on this clip.
        let project = &self.state.as_ref()?.project;
        let tempo = project.tempo_map();
        let controls = if let Some(preview_fade) = preview {
            preview_fade.reanchor_to_corners(clip.duration()).ok()?
        } else {
            clip.visible_corner_fade(tempo).ok()?
        };
        let reanchors = clip.audio_edit().is_some()
            || fade.offset() != 0
            || fade.span() != clip.duration()
            || fade.in_start() != 0
            || fade.out_end_offset() != 0;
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
        let pixel_width = visible_width.max(3.0);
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
            let inset = (4.0_f32).min(pixel_width / 2.0);
            let knot_x = fraction * pixel_width;
            let target_x = knot_x.clamp(inset, pixel_width - inset);
            let name_height = crate::editor::clip_name::CLIP_NAME_HEIGHT;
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
                gpui::point(target_x, center_y),
                knot_x - target_x,
                knot_offset_y,
            ));
        }
        let top_knot = |side| {
            positions.iter().find_map(|&(handle, point, offset, _)| {
                (handle == side).then_some(point.x + offset)
            })
        };
        if let (Some(left), Some(right)) = (top_knot(Handle::InTop), top_knot(Handle::OutTop)) {
            let targets = top_targets(left, right, pixel_width, controls);
            for (handle, point, offset, _) in &mut positions {
                let target = match handle {
                    Handle::InTop => targets[0],
                    Handle::OutTop => targets[1],
                    _ => continue,
                };
                (point.x, *offset) = target;
            }
        }
        Some(FadeControls {
            lane,
            local_fade: controls,
            reanchors,
            top_size: top_size(pixel_width),
            positions,
        })
    }
    pub(in crate::editor) fn fade_handle_hit(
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
        controls.positions.iter().any(|(_, point, _, _)| {
            let center_x = left + point.x;
            let center_y = controls.lane.top + point.y * controls.lane.height;
            // Account for the clip's one-pixel border without reserving its body.
            (x - center_x).abs() <= 5.0 && (y - center_y).abs() <= 5.0
        })
    }
    pub(in crate::editor) fn fade_handles(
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
        // Keep the captured control above nearby curve and floor controls.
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
                targets: Default::default(),
                fade_edit: None,
            };
            let size = match handle {
                Handle::InTop | Handle::OutTop => controls.top_size,
                _ => 8.0,
            };
            handles.push(
                div()
                    .id((handle.name(), clip_id.value()))
                    .debug_selector(move || selector.clone())
                    .absolute()
                    .left(px(position.x))
                    .ml(px(-size / 2.0))
                    .w(px(size))
                    .h(px(size))
                    .top(relative(position.y))
                    .mt(px(-size / 2.0))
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
                                shortcut!(" · ", opt, "-drag for vertical · double click to reset")
                            }
                            Handle::OutBottom if local_fade.out_floor() > 0 => {
                                shortcut!(" · ", opt, "-drag for vertical · double click to reset")
                            }
                            Handle::InBottom | Handle::OutBottom => {
                                shortcut!(" · ", opt, "-drag for vertical")
                            }
                            _ => "",
                        };
                        cx.new(|_| crate::editor::waveform::ClipTooltip {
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
                                && view.focus_fade_handle_clip(track, clip_id, window, cx)
                            {
                                let targets: std::sync::Arc<[ClipId]> =
                                    view.multi_fade_targets(clip_id).into();
                                let double_click = event.click_count >= 2;
                                let reset = double_click
                                    .then(|| double_click_fade(drag.original, handle))
                                    .flatten();
                                let multi_reset_edit = (double_click && !targets.is_empty())
                                    .then(|| {
                                        fade_edit_for_drag(handle, drag.original, None, false, true)
                                    })
                                    .flatten()
                                    .filter(|edit| view.multi_fade_changes_any(&targets, *edit));
                                let precision = FadeDragPrecision::new(
                                    f64::from(f32::from(event.position.x)),
                                    f64::from(f32::from(event.position.y)),
                                );
                                if reset.is_some() || multi_reset_edit.is_some() {
                                    let preview = reset.unwrap_or(drag.original);
                                    let fade_edit = multi_reset_edit.or_else(|| {
                                        fade_edit_for_drag(handle, preview, None, false, true)
                                    });
                                    view.interaction.active_fade_drag = Some(FadeDrag {
                                        pointer: event.position,
                                        precision,
                                        preview,
                                        moved: true,
                                        targets,
                                        fade_edit,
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
                                        targets,
                                        fade_edit: None,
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
