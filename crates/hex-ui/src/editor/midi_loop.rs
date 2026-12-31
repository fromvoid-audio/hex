//! Clip-local scope-bar view. Shares the source ruler's single immutable
//! capture/preview/edit owner; no transport, source-growth or Arrangement loop API.
//! Disabled loops retain editable bounds. Edge drags preserve the opposite edge;
//! body drags preserve length and may carry Play Start to the new beginning.
use super::*;

fn x_at(start: i128, span: u64, bounds: CanvasBounds, beat: u64) -> Option<f32> {
    let offset = i128::from(beat).checked_sub(start)?;
    (span > 0 && offset >= 0 && offset <= i128::from(span))
        .then(|| bounds.x + (offset as f64 / span as f64) as f32 * bounds.width)
}
fn interval(
    start: i128,
    span: u64,
    bounds: CanvasBounds,
    values: SourceValues,
) -> Option<(f32, f32)> {
    let end = start.checked_add(i128::from(span))?;
    let first = i128::from(values.loop_start).max(start);
    let last = i128::from(values.loop_end).min(end);
    if first >= last {
        return None;
    }
    Some((
        x_at(start, span, bounds, u64::try_from(first).ok()?)?,
        x_at(start, span, bounds, u64::try_from(last).ok()?)?,
    ))
}
fn hit_range(
    start: i128,
    span: u64,
    bounds: CanvasBounds,
    values: SourceValues,
    x: f32,
) -> Option<Handle> {
    if !x.is_finite() || !bounds.is_valid() || span == 0 {
        return None;
    }
    let first = x_at(start, span, bounds, values.loop_start).filter(|at| (x - at).abs() <= 6.0);
    let last = x_at(start, span, bounds, values.loop_end).filter(|at| (x - at).abs() <= 6.0);
    match (first, last) {
        (Some(a), Some(b)) => Some(if x <= a / 2.0 + b / 2.0 {
            Handle::LoopStart
        } else {
            Handle::LoopEnd
        }),
        (Some(_), None) => Some(Handle::LoopStart),
        (None, Some(_)) => Some(Handle::LoopEnd),
        _ => interval(start, span, bounds, values)
            .filter(|(first, last)| x >= *first && x <= *last)
            .map(|_| Handle::LoopBody),
    }
}
fn hit(context: Context, x: f32) -> Option<Handle> {
    hit_range(
        context.start,
        context.span,
        context.bounds,
        context.values,
        x,
    )
}
fn beat_text(raw: u64) -> String {
    let beats = raw as f64 / hex_project::BeatTime::ONE.raw() as f64;
    // One-tick loops are valid; never display a positive duration as zero.
    if raw > 0 && beats < 0.0001 {
        return format!("{beats:.2e}");
    }
    let mut text = format!("{beats:.4}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    text
}
impl EditorView {
    fn midi_displayed_loop_values(&self) -> Option<SourceValues> {
        self.midi_editor
            .ruler
            .gesture
            .map(|gesture| gesture.preview)
            .or_else(|| {
                self.detail_clip_id()
                    .and_then(|id| self.pending_clip_loop_midi(id))
            })
            .or_else(|| {
                let state = self.state.as_ref()?;
                let id = self.detail_clip_id()?;
                SourceValues::for_clip(&state.project, id)
            })
    }
    fn midi_loop_bar_hit_at(&self, position: gpui::Point<gpui::Pixels>) -> bool {
        let Some(values) = self.midi_displayed_loop_values() else {
            return false;
        };
        let Some(bounds) = self.midi_editor.ruler.loop_bounds else {
            return false;
        };
        bounds.contains(&position)
            && hit_range(
                self.midi_editor.piano_beat_start,
                self.midi_editor.piano_beat_span.raw(),
                bounds_of(bounds),
                values,
                f32::from(position.x),
            )
            .is_some()
    }
    pub(super) fn midi_loop_ruler(
        &mut self,
        window: &gpui::Window,
        key_width: f32,
        cx: &mut ViewContext<Self>,
    ) -> Div {
        let placeholder = CanvasBounds {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        };
        let rendered = self.midi_ruler_context(placeholder);
        let Some(values) = self.midi_displayed_loop_values() else {
            return div();
        };
        let start = self.midi_editor.piano_beat_start;
        let span = self.midi_editor.piano_beat_span.raw();
        let active = self
            .midi_editor
            .ruler
            .gesture
            .filter(|gesture| !matches!(gesture.handle, Handle::Start | Handle::ClipEnd));
        let label = format!(
            "{}–{}b · {}b",
            beat_text(values.loop_start),
            beat_text(values.loop_end),
            beat_text(values.loop_end - values.loop_start)
        );
        let identification = format!(
            "scope bar · looping {} · {}",
            if values.looping {
                "on"
            } else {
                "off; markers retained"
            },
            label
        );
        let description = format!(
            shortcut!(
                "clip scope · looping {} · {} · drag either end or move scope bar · right-click to follow · [/] sets start/end · hold ",
                cmd,
                " to invert snapping"
            ),
            if values.looping {
                "on"
            } else {
                "off; markers retained"
            },
            label
        );
        let active_theme = theme::ActiveTheme::get(cx);
        let color = active_theme.color(if values.looping {
            theme::PaletteRole::Primary
        } else {
            theme::PaletteRole::Muted
        });
        let bar_hovered = active.is_some()
            || (self.midi_editor.ruler.loop_hovered
                && !self.has_blocking_overlay()
                && !window.is_pointer_dragging()
                && self.midi_loop_bar_hit_at(window.mouse_position()));
        if active.is_none() && !bar_hovered {
            self.midi_editor.ruler.loop_hovered = false;
        }
        let entity = cx.entity();
        let brace = super::super::timeline_strip::loop_surface(active_theme)
            .id("midi-loop-ruler")
            .debug_selector(|| "midi-loop-ruler".into())
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    if let Some(context) = rendered
                        && view
                            .state
                            .as_ref()
                            .and_then(|s| s.project.midi_clip(context.clip))
                            .is_none_or(|clip| clip.content_view().is_none())
                    {
                        view.open_clip_scope_menu(
                            context.clip,
                            context.generation,
                            context.revision,
                            event.position,
                            window,
                            cx,
                        );
                    }
                }),
            )
            .h_full()
            .flex_1()
            .min_w_0()
            .on_hover(cx.listener(|view, is_hovered: &bool, window, cx| {
                let hovered = *is_hovered
                    && !view.has_blocking_overlay()
                    && !window.is_pointer_dragging()
                    && view.midi_loop_bar_hit_at(window.mouse_position());
                if view.midi_editor.ruler.loop_hovered != hovered {
                    view.midi_editor.ruler.loop_hovered = hovered;
                    cx.notify();
                }
            }))
            .children(super::super::timeline_strip::loop_range(
                active_theme,
                ((i128::from(values.loop_start) - start) as f64) / span.max(1) as f64,
                ((i128::from(values.loop_end) - start) as f64) / span.max(1) as f64,
                values.looping,
                bar_hovered,
                self.detail_clip_id()
                    .is_some_and(|clip| self.clip_follows_scope(clip)),
                crate::editor::timeline_strip::ScopeMarkers::Midi,
            ))
            .track_focus(&self.midi_editor.focus)
            .key_context("hex_midi")
            .child(
                div()
                    .absolute()
                    .right(px(3.0))
                    .top_0()
                    .max_w(px(240.0))
                    .truncate()
                    .text_size(px(8.0))
                    .text_color(rgb(color))
                    .child(theme::text(label)),
            )
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
                    move |bounds, hitbox, window, cx| {
                        entity.update(cx, |view, _| {
                            view.midi_editor.ruler.loop_bounds = Some(bounds);
                        });
                        let b = bounds_of(bounds);
                        if !b.is_valid() || span == 0 {
                            return;
                        }
                        let target = active.map(|gesture| gesture.handle).or_else(|| {
                            hitbox
                                .is_hovered(window)
                                .then(|| {
                                    rendered.and_then(|context| {
                                        hit(
                                            Context {
                                                bounds: b,
                                                ..context
                                            },
                                            f32::from(window.mouse_position().x),
                                        )
                                    })
                                })
                                .flatten()
                        });
                        if let Some(target) = target {
                            window.set_cursor_style(
                                match target {
                                    Handle::LoopBody => {
                                        if active.is_some() {
                                            gpui::CursorStyle::ClosedHand
                                        } else {
                                            gpui::CursorStyle::OpenHand
                                        }
                                    }
                                    Handle::LoopStart => gpui::CursorStyle::ResizeLeft,
                                    _ => gpui::CursorStyle::ResizeRight,
                                },
                                &hitbox,
                            );
                        }
                        let hover_entity = entity.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if !phase.capture() {
                                return;
                            }
                            let over_bar = event.pressed_button.is_none()
                                && !window.is_pointer_dragging()
                                && hitbox.is_hovered(window)
                                && hit_range(start, span, b, values, f32::from(event.position.x))
                                    .is_some();
                            hover_entity.update(cx, |view, cx| {
                                if event.pressed_button == Some(MouseButton::Left)
                                    && view.midi_editor.ruler.held()
                                {
                                    return;
                                }
                                let hovered = over_bar && !view.has_blocking_overlay();
                                if view.midi_editor.ruler.loop_hovered != hovered {
                                    view.midi_editor.ruler.loop_hovered = hovered;
                                    cx.notify();
                                }
                            });
                        });
                        entity
                            .read(cx)
                            .renew_midi_ruler_capture(b, entity.entity_id(), window);
                        let down_entity = entity.clone();
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                            if !phase.bubble()
                                || event.button != MouseButton::Left
                                || !bounds.contains(&event.position)
                            {
                                return;
                            }
                            down_entity.update(cx, |view, cx| {
                                if let Some(context) = rendered.map(|context| Context {
                                    bounds: b,
                                    ..context
                                }) && let Some(handle) =
                                    hit(context, f32::from(event.position.x))
                                    && view.begin_midi_ruler(
                                        context,
                                        f32::from(event.position.x),
                                        handle,
                                        window,
                                        cx,
                                    )
                                {
                                    view.midi_editor.focus.focus(window);
                                    cx.notify();
                                    cx.stop_propagation();
                                }
                            });
                        });
                        let wheel_entity = entity.clone();
                        window.on_mouse_event(move |event: &ScrollWheelEvent, phase, _, cx| {
                            if !phase.capture() || !bounds.contains(&event.position) {
                                return;
                            }
                            let delta = -f32::from(event.physical_delta().pixel_delta(px(80.0)).y);
                            wheel_entity.update(cx, |view, cx| {
                                if view.zoom_piano_wheel_at(
                                    [b.x, b.y, b.width, b.height],
                                    f32::from(event.position.x),
                                    delta,
                                ) {
                                    cx.notify();
                                }
                            });
                            cx.stop_propagation();
                        });
                    },
                )
                .size_full(),
            );
        div()
            .h(px(super::super::timeline_strip::LOOP_HEIGHT))
            .flex_shrink_0()
            .flex()
            .child(
                div()
                    .w(px(key_width))
                    .h_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        crate::editor::clip_chrome::loop_toggle(
                            "midi-loop-ruler-toggle",
                            values.looping,
                            rendered.is_none(),
                            cx.listener(move |view, _, window, cx| {
                                if let Some(context) = rendered {
                                    view.cancel_midi_note_gesture();
                                    view.edit_midi_source(
                                        context.clip,
                                        context.revision,
                                        context.generation,
                                        midi_source_controls::SourceField::Looping,
                                        1,
                                    );
                                    view.midi_editor.focus.focus(window);
                                    cx.notify();
                                }
                            }),
                        )
                        .tooltip(move |_, cx| {
                            cx.new(|_| super::super::transport::MiniTooltip {
                                kind: crate::tooltips::Kind::control(identification.clone()),
                                description: description.clone().into(),
                            })
                            .into()
                        }),
                    ),
            )
            .children([brace])
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;
    #[test]
    fn numeric_feedback_distinguishes_zero_and_the_smallest_positive_loop() {
        assert_eq!(beat_text(0), "0");
        assert!(beat_text(1).parse::<f64>().unwrap() > 0.0);
        assert_eq!(beat_text(hex_project::BeatTime::ONE.raw()), "1");
        assert_eq!(beat_text(hex_project::BeatTime::ONE.raw() / 4), "0.25");
    }
    #[test]
    fn loop_hits_keep_clipped_edges_honest_and_tiny_endpoints_accessible() {
        let beat = hex_project::BeatTime::ONE.raw();
        let base = super::super::geometry::test_context();
        let c = Context {
            values: SourceValues {
                loop_start: beat,
                loop_end: 3 * beat,
                ..base.values
            },
            ..base
        };
        assert_eq!(hit(c, 200.0), Some(Handle::LoopStart));
        assert_eq!(hit(c, 400.0), Some(Handle::LoopEnd));
        assert_eq!(hit(c, 300.0), Some(Handle::LoopBody));
        assert_eq!(hit(c, 100.0), None);
        let clipped = Context {
            start: i128::from(2 * beat),
            span: 2 * beat,
            ..c
        };
        assert_eq!(hit(clipped, 101.0), Some(Handle::LoopBody));
        let tiny = Context {
            values: SourceValues {
                loop_start: beat,
                loop_end: beat + 1,
                ..base.values
            },
            ..base
        };
        assert_eq!(hit(tiny, 198.0), Some(Handle::LoopStart));
        assert_eq!(hit(tiny, 202.0), Some(Handle::LoopEnd));
        assert!(hit(c, f32::NAN).is_none());
    }
}
