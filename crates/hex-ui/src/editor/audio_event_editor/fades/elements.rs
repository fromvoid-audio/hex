//! Audio event fade handle visual element builders and pointer bindings.
use super::*;

impl EditorView {
    pub(in super::super) fn event_fade_elements(
        &self,
        root: &AudioClipEdit,
        event: AudioEvent,
        event_frames: Range<u64>,
        visible: Range<u64>,
        viewport_length: u64,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let Some(state) = self.state.as_ref() else {
            return Vec::new();
        };
        let clip_active = self
            .detail_clip_id()
            .and_then(|id| {
                state
                    .project
                    .clip(id)
                    .map(|clip| self.displayed_clip_active(id, clip.active()))
            })
            .unwrap_or(true);
        let held = clip_active && self.audio_detail.event.fade_key_held;
        let captured = clip_active
            .then(|| {
                self.audio_detail
                    .event
                    .gesture
                    .as_ref()
                    .and_then(|g| match g.kind {
                        Kind::Fade(f) => Some(f.identity()),
                        _ => None,
                    })
                    .or_else(|| {
                        self.audio_detail
                            .event
                            .pending
                            .as_ref()
                            .filter(|p| Some(p.owner) == self.audio_detail.event.owner)
                            .and_then(|p| p.fade_handle)
                    })
            })
            .flatten();
        let active = captured.is_some_and(|(id, _)| id == event.id);
        let hovered = clip_active
            && (self.audio_detail.event.fade_hover == Some(event.id)
                || self
                    .audio_detail
                    .event
                    .fade_handle_hover
                    .is_some_and(|(id, _)| id == event.id));
        if !held && !active && !hovered && event.fade.is_none_or(|fade| fade.shape().is_neutral()) {
            return Vec::new();
        }
        let Some(geometry) = projected_fade(root, event, state.project.tempo_map()) else {
            return Vec::new();
        };
        let visible_start = visible.start;
        let visible_end = visible.end;
        let width = self.audio_detail.event.bounds.map_or(96.0, |bounds| {
            f32::from(bounds.size.width) * (visible_end - visible_start) as f32
                / viewport_length.max(1) as f32
        });
        let projected = event
            .fade
            .filter(|fade| !fade.shape().is_neutral())
            .map(|_| geometry);
        let controls = geometry.shape();
        let origin = geometry.source_start();
        let event_id = event.id;
        let mut elements = Vec::new();
        // Shade uses adaptive gain-spaced breakpoints inside each fade ramp so
        // short curved fades on long events stay smooth without painting a
        // full-width line across neutral fade-free events.
        if let Some(projected) = projected {
            let samples = event_fade_samples(
                root,
                event,
                projected,
                visible.clone(),
                state.project.tempo_map(),
            );
            if samples.len() >= 2 {
                let stroke_width = if active || hovered || held { 1.25 } else { 1.0 };
                elements.push(
                    div()
                        .debug_selector(move || format!("audio-event-fade-shade-{event_id}"))
                        .child(
                            canvas(
                                |_, _, _| (),
                                move |b, _, window, cx| {
                                    let mut path = PathBuilder::stroke(px(stroke_width));
                                    let mut shade = PathBuilder::fill();
                                    if let Some(&(first_x, _)) = samples.first() {
                                        shade.move_to(point(
                                            b.left() + b.size.width * first_x,
                                            b.top(),
                                        ));
                                    }
                                    for (index, &(x, gain)) in samples.iter().enumerate() {
                                        let p = point(
                                            b.left() + b.size.width * x,
                                            b.top() + b.size.height * (1.0 - gain),
                                        );
                                        shade.line_to(p);
                                        if index == 0 {
                                            path.move_to(p);
                                        } else {
                                            path.line_to(p);
                                        }
                                    }
                                    if let Some(&(last_x, _)) = samples.last() {
                                        shade.line_to(point(
                                            b.left() + b.size.width * last_x,
                                            b.top(),
                                        ));
                                    }
                                    shade.close();
                                    if let Ok(shade) = shade.build() {
                                        window.paint_path(shade, rgba(theme::CLIP_FADE_SHADE));
                                    }
                                    if let Ok(path) = path.build() {
                                        window.paint_path(
                                            path,
                                            rgb(theme::color_in(cx, theme::PaletteRole::Primary)),
                                        );
                                    }
                                },
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .absolute()
                        .top(px(CONTENT_TOP))
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .into_any_element(),
                );
            }
        }
        if !clip_active {
            return elements;
        }
        let Some(bounds) = self.audio_detail.event.bounds else {
            return elements;
        };
        let height = f32::from(bounds.size.height) - 28.0;
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 16.0 {
            return elements;
        }
        let Some((source_start, source_end)) =
            source_window(root, event, state.project.tempo_map())
        else {
            return elements;
        };
        // The event has a one-pixel border. Fit hit boxes to its inner width,
        // even when a short event is zoomed out.
        let inner_width = (width - 2.0).max(0.0);
        let size = inner_width.min(8.0);
        if size == 0.0 {
            return elements;
        }
        let inset = size / 2.0;
        let tempo = state.project.tempo_map();
        let placed = fade_handles::knots(controls).map(|(handle, (position, subframe), gain)| {
            let source = origin.checked_add(position)?;
            let (displayed_source, frame) = match handle {
                Handle::InBottom => (source_start, event_frames.start),
                Handle::OutBottom => (source_end - 1, event_frames.end - 1),
                Handle::InTop if controls.fade_in() == 0 || source < source_start => {
                    (source_start, event_frames.start)
                }
                Handle::OutTop if controls.fade_out() == 0 || source >= source_end => {
                    (source_end - 1, event_frames.end - 1)
                }
                Handle::InTop if source >= source_end => (source_end - 1, event_frames.end - 1),
                Handle::OutTop if source < source_start => (source_start, event_frames.start),
                _ => {
                    if source < source_start
                        || source >= source_end
                        || matches!(handle, Handle::InCurve) && controls.fade_in() < 3
                        || matches!(handle, Handle::OutCurve) && controls.fade_out() < 3
                    {
                        return None;
                    }
                    let frame = destination_frame(root, event, tempo, source, subframe)?;
                    (
                        source,
                        frame.clamp(event_frames.start, event_frames.end - 1),
                    )
                }
            };
            if !visible.contains(&frame) {
                return None;
            }
            let knot_x = ((frame - visible_start) as f32
                / (visible_end - visible_start).saturating_sub(1).max(1) as f32)
                * inner_width;
            // Keep the side wall free for starting a time selection. The
            // pointer offset still refers to the exact fade endpoint.
            let margin = if matches!(handle, Handle::InBottom | Handle::OutBottom) && !held {
                inset + (inner_width / 2.0 - size).clamp(0.0, 4.0)
            } else {
                inset
            };
            let x = knot_x.clamp(margin, inner_width - margin);
            let adjustment = i128::from(displayed_source) - i128::from(source);
            Some((handle, x, knot_x - x, gain, adjustment))
        });
        let [in_top, _, _, out_top, _, _] = placed;
        let tops = in_top.zip(out_top).map(
            |((_, left, left_offset, ..), (_, right, right_offset, ..))| {
                fade_handles::top_targets(
                    left + left_offset,
                    right + right_offset,
                    inner_width,
                    controls,
                )
            },
        );
        let narrow = width < 16.0 || controls.span() == 1;
        for (handle, x, knot_offset_x, gain, source_adjustment) in placed.into_iter().flatten() {
            let ((x, knot_offset_x), size) = match (handle, tops) {
                (Handle::InTop, Some([target, _])) | (Handle::OutTop, Some([_, target])) => {
                    (target, fade_handles::top_size(inner_width))
                }
                _ => ((x, knot_offset_x), size),
            };
            let inset = size / 2.0;
            let bottom_body_height = (height - CONTENT_TOP - 2.0).max(8.0);
            let bottom_knot_y = CONTENT_TOP + bottom_body_height * (1.0 - gain.clamp(0.0, 1.0));
            let bottom_min_y = (CONTENT_TOP + inset).min(height - inset - 2.0);
            let bottom_max_y = height - inset - 2.0;
            let (y, knot_offset_y) = match handle {
                Handle::InTop | Handle::OutTop => (20.0, -4.0),
                Handle::InBottom if gain > 0.0 => {
                    let target = bottom_knot_y.clamp(bottom_min_y, bottom_max_y);
                    (target, bottom_knot_y - target)
                }
                Handle::OutBottom if gain > 0.0 => {
                    let target = bottom_knot_y.clamp(bottom_min_y, bottom_max_y);
                    (target, bottom_knot_y - target)
                }
                Handle::InBottom => (bottom_max_y, 4.0),
                Handle::OutBottom if narrow => (height - inset - 10.0, 4.0),
                Handle::OutBottom => (bottom_max_y, 4.0),
                _ => (16.0 + (height - 16.0) * (1.0 - gain).clamp(0.1, 0.9), 0.0),
            };
            let y = y.clamp(inset, height - inset - 2.0);
            let selector = format!("audio-event-{}-{}", handle.name(), event.id);
            let paint_state = if captured == Some((event.id, handle)) {
                theme::FadeHandleState::Active
            } else if captured.is_none()
                && self.audio_detail.event.fade_handle_hover == Some((event.id, handle))
            {
                theme::FadeHandleState::Hover
            } else {
                theme::FadeHandleState::Idle
            };
            let owner = self.audio_detail.event.owner;
            let revision = self.audio_detail.event.revision;
            elements.push(
                div()
                    .id((handle.name(), event.id))
                    .debug_selector(move || selector.clone())
                    .absolute()
                    .left(px(x - inset))
                    .top(px(y - inset))
                    .w(px(size))
                    .h(px(size))
                    .children([fade_handles::handle_shape(
                        handle,
                        knot_offset_x,
                        knot_offset_y,
                        paint_state,
                    )])
                    .cursor(gpui::CursorStyle::Arrow)
                    .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
                        let state = &mut view.audio_detail.event;
                        if state.owner != owner || state.revision != revision {
                            return;
                        }
                        if *hovered && state.gesture.is_some() {
                            return;
                        }
                        let target = (event.id, handle);
                        let next = if *hovered {
                            Some(target)
                        } else {
                            state.fade_handle_hover.filter(|current| *current != target)
                        };
                        if next != state.fade_handle_hover {
                            state.fade_handle_hover = next;
                            cx.notify();
                        }
                    }))
                    .tooltip(move |_, cx| {
                        let reset_hint = match handle {
                            Handle::InCurve if controls.ramp_is_curved(false) => {
                                " · double click to straighten"
                            }
                            Handle::OutCurve if controls.ramp_is_curved(true) => {
                                " · double click to straighten"
                            }
                            Handle::InTop if controls.fade_in() > 0 || controls.in_floor() > 0 => {
                                " · double click to reset"
                            }
                            Handle::OutTop
                                if controls.fade_out() > 0 || controls.out_floor() > 0 =>
                            {
                                " · double click to reset"
                            }
                            Handle::InBottom if controls.in_floor() > 0 => {
                                shortcut!(" · ", opt, "-drag for vertical · double click to reset")
                            }
                            Handle::OutBottom if controls.out_floor() > 0 => {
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
                                "{}{} · shift for fine",
                                handle.name().replace('-', " "),
                                reset_hint,
                            ),
                        })
                        .into()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, e: &gpui::MouseDownEvent, window, cx| {
                            if !v.edit_pending()
                                && v.event_context_current()
                                && v.audio_detail.event.gesture.is_none()
                                && f32::from(e.position.x).is_finite()
                                && f32::from(e.position.y).is_finite()
                            {
                                v.audio_detail.focus.focus(window);
                                v.advance_audio_event_selection_intent();
                                v.audio_detail.event.selected = Some(event.id);
                                v.audio_detail.event.range = None;
                                if e.click_count >= 2 {
                                    if let Some(fade) = event.fade
                                        && let Some(next_shape) =
                                            fade_handles::double_click_fade(fade.shape(), handle)
                                    {
                                        let next_fade = (!next_shape.is_neutral())
                                            .then(|| {
                                                AudioEventFade::new(fade.source_start(), next_shape)
                                                    .ok()
                                            })
                                            .flatten();
                                        v.audio_detail.event.fade_hover = None;
                                        v.audio_detail.event.fade_handle_hover = None;
                                        v.event_commit(AudioEventEdit::SetFade {
                                            event: event.id,
                                            fade: next_fade,
                                        });
                                    }
                                } else if let Some((_, root, _)) = v.event_context()
                                    && let Some(anchor) = v.fade_pointer_source_frame(
                                        &root,
                                        event,
                                        f32::from(e.position.x),
                                    )
                                {
                                    let fade = FadeGesture {
                                        event,
                                        handle,
                                        original: controls,
                                        source_frame_start: origin,
                                        precision: fade_handles::FadeDragPrecision::new(
                                            anchor,
                                            f64::from(f32::from(e.position.y)),
                                        ),
                                        vertical_unlocked: e.modifiers.alt
                                            && matches!(
                                                handle,
                                                Handle::InBottom | Handle::OutBottom
                                            ),
                                        vertical_dy: 0.0,
                                        source_adjustment,
                                        origin_y: f32::from(e.position.y),
                                        last_y: f32::from(e.position.y),
                                    };
                                    if !v.capture_audio_event_pointer(Kind::Fade(fade), window, cx)
                                    {
                                        return;
                                    }
                                    v.audio_detail.event.fade_hover = None;
                                    v.audio_detail.event.fade_handle_hover = None;
                                    v.audio_detail.event.gesture = Some(Gesture {
                                        anchor: 0,
                                        pointer_x: f32::from(e.position.x),
                                        origin_x: f32::from(e.position.x),
                                        moved: false,
                                        kind: Kind::Fade(fade),
                                        placement: None,
                                        operation: None,
                                    });
                                }
                                cx.notify();
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .into_any_element(),
            );
        }
        elements
    }
}
