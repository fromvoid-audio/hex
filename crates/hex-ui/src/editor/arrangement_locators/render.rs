//! Arrangement locator editing, pointer drag, and strip rendering.
use super::*;

impl EditorView {
    pub(in crate::editor) fn delete_locator(&mut self, window: &Window) -> bool {
        if self.mode != EditorMode::Arrangement
            || !self.timeline_nav.locators.focus.is_focused(window)
        {
            return false;
        }
        let Some((generation, id)) = self.timeline_nav.locators.selected else {
            return true;
        };
        let Some(state) = self
            .state
            .as_ref()
            .filter(|_| generation == self.project_generation)
        else {
            return true;
        };
        let Some(locator) = state.project.arrangement_locator(id) else {
            return true;
        };
        let source = Source {
            generation,
            revision: state.revision,
            id,
        };
        self.timeline_nav.locators.drag = None;
        if self.locator_launch_queued(locator.frame()) {
            self.timeline_nav.locators.delete_after_cancel = Some(source);
            self.invalidate_prepared_seek();
            self.wake_poll();
        } else if self.locator_edit_available() {
            self.remove_locator(id);
        }
        true
    }

    // Cancellation is conditional on the published revision. Let the audio
    // acknowledgement release the publication slot before submitting Delete.
    pub(in crate::editor) fn tick_locator_delete(&mut self) -> bool {
        let Some(source) = self.timeline_nav.locators.delete_after_cancel else {
            return false;
        };
        if !source.current(self) {
            self.timeline_nav.locators.delete_after_cancel = None;
            return true;
        }
        if self.audio_pub.prepared_seek.is_some() || !self.locator_edit_available() {
            return false;
        }
        self.timeline_nav.locators.delete_after_cancel = None;
        self.remove_locator(source.id);
        true
    }

    fn remove_locator(&mut self, id: LocatorId) {
        if self.enqueue(Request::Edit(Command::from(
            hex_project::SectionCommand::RemoveArrangementLocator(id),
        ))) && self.timeline_nav.locators.selected == Some((self.project_generation, id))
        {
            self.timeline_nav.locators.selected = None;
        }
    }

    pub(in crate::editor) fn rename_selected_locator(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.mode != EditorMode::Arrangement
            || !self.timeline_nav.locators.focus.is_focused(window)
        {
            return false;
        }
        if let Some((generation, id)) = self.timeline_nav.locators.selected
            && let Some(state) = self.locator_state()
        {
            self.begin_locator_name(
                Source {
                    generation,
                    revision: state.revision,
                    id,
                },
                window,
                cx,
            );
        }
        true
    }

    pub(super) fn begin_locator_name(
        &mut self,
        source: Source,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !source.current(self) || !self.locator_committed_action_available() {
            return;
        }
        let Some(locator) = self
            .locator_state()
            .and_then(|state| state.project.arrangement_locator(source.id))
        else {
            return;
        };
        let input = cx.new(|cx| browser_input::name(locator.name().unwrap_or_default().into(), cx));
        let focus = input.read(cx).focus_handle().clone();
        let blur = cx.on_blur(&focus, window, |view, _, cx| {
            view.commit_locator_name(cx);
        });
        self.timeline_nav.locators.name = Some(NameEdit {
            source,
            input,
            _blur: blur,
        });
        focus.focus(window);
        cx.notify();
    }

    pub(super) fn commit_locator_name(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(edit) = self.timeline_nav.locators.name.take() else {
            return true;
        };
        let accepted = if edit.source.current(self) {
            let text = edit.input.read(cx).text().to_owned();
            self.enqueue(Request::Edit(Command::from(
                hex_project::SectionCommand::RenameArrangementLocator {
                    locator: edit.source.id,
                    name: (!text.trim().is_empty()).then_some(text),
                },
            )))
        } else {
            true
        };
        if !accepted {
            self.timeline_nav.locators.name = Some(edit);
        }
        cx.notify();
        accepted
    }

    pub(in crate::editor) fn finalize_locator_name_for_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.timeline_nav.locators.review.is_some() {
            return self.commit_review(cx);
        }
        let Some(edit) = &self.timeline_nav.locators.name else {
            return true;
        };
        let name = edit.input.read(cx).text();
        if self.edit_pending()
            || !edit.source.current(self)
            || name.len() > hex_project::MAX_NAME_BYTES
            || name.chars().any(char::is_control)
        {
            self.error = Some("finish or cancel the locator name before opening a project".into());
            return false;
        }
        self.finish_locator_name(true, window, cx);
        self.timeline_nav.locators.name.is_none()
    }

    pub(in crate::editor) fn finish_locator_name(
        &mut self,
        commit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.timeline_nav.locators.review.is_some() {
            if commit && !self.commit_review(cx) {
                return true;
            }
            self.timeline_nav.locators.review = None;
            self.timeline_nav.locators.focus.focus(window);
            cx.notify();
            return true;
        }
        if self.timeline_nav.locators.name.is_none() {
            return false;
        }
        if commit {
            if !self.commit_locator_name(cx) {
                return true;
            }
        } else {
            self.timeline_nav.locators.name = None;
        }
        self.timeline_nav.locators.focus.focus(window);
        cx.notify();
        true
    }

    pub(super) fn update_locator_drag(&mut self, pointer: gpui::Point<gpui::Pixels>, invert: bool) {
        let Some(drag) = &self.timeline_nav.locators.drag else {
            return;
        };
        if !drag.source.current(self)
            || !f32::from(pointer.x).is_finite()
            || !f32::from(pointer.y).is_finite()
        {
            self.timeline_nav.locators.drag = None;
            return;
        }
        let delta = f32::from(pointer.x - drag.pointer.x);
        let vertical = f32::from(pointer.y - drag.pointer.y).abs();
        let moved = drag.moved || delta.abs() >= DRAG_THRESHOLD;
        let mut preview = drag.frame;
        if moved && let Some(state) = &self.state {
            let candidate = (drag.frame as f64
                + f64::from(delta / drag.width) * drag.viewport.length as f64)
                .round()
                .clamp(
                    drag.viewport.start as f64,
                    drag.viewport.end().unwrap_or(drag.frame).saturating_sub(1) as f64,
                ) as u64;
            if let Some(frame) = self
                .timeline_nav
                .snap_grid
                .with_platform_modifier(invert)
                .snap_frame(&state.project, candidate, drag.viewport, drag.width)
                && frame >= drag.viewport.start
                && drag.viewport.end().is_some_and(|end| frame < end)
                && frame <= hex_project::MAX_SPARSE_AUDIO_TIMELINE_FRAMES
                && !state
                    .project
                    .arrangement_locators()
                    .iter()
                    .any(|locator| locator.id() != drag.source.id && locator.frame() == frame)
            {
                preview = frame;
            }
        }
        if let Some(drag) = &mut self.timeline_nav.locators.drag {
            drag.moved = moved;
            drag.play_on_release &= vertical < DRAG_THRESHOLD;
            drag.preview = preview;
        }
    }

    pub(super) fn finish_locator_drag(&mut self) {
        let Some(drag) = self.timeline_nav.locators.drag.take() else {
            return;
        };
        if !drag.source.current(self)
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
        {
            return;
        }
        if !drag.moved {
            if drag.play_on_release {
                self.launch_visible_locator(drag.frame);
            }
        } else if self.timeline_nav.locators.committed.is_some() {
            self.status = "locator playback is waiting for the current edit".into();
        } else if drag.preview != drag.frame && self.locator_edit_available() {
            self.timeline_nav.locators.pending = Some(Pending {
                receipt: Receipt::new(drag.source.generation),
                id: drag.source.id,
                frame: drag.preview,
            });
            if !self.enqueue(Request::Edit(Command::from(
                hex_project::SectionCommand::MoveArrangementLocator {
                    locator: drag.source.id,
                    frame: drag.preview,
                },
            ))) {
                self.timeline_nav.locators.refuse();
            }
        }
    }

    fn launch_visible_locator(&mut self, frame: u64) {
        if self.timeline_nav.locators.committed.is_some() {
            let playing = self
                .audio_status()
                .is_some_and(|status| status.playing.load(Acquire));
            if let Some(source) = self.locator_play_source() {
                let quantization = self.session_grid.quantization;
                if playing && quantization != hex_engine::LaunchQuantization::Immediate {
                    self.request_committed_locator_seek(frame, source, Some(quantization));
                } else {
                    self.queue_applied_source_play(frame, source, true);
                }
                return;
            }
            self.status = "locator playback is waiting for the current edit".into();
            return;
        }
        self.launch_locator(frame);
    }

    pub(in crate::editor) fn pointer_hits_main_locator(
        &self,
        point: gpui::Point<gpui::Pixels>,
    ) -> bool {
        self.timeline_nav
            .locators
            .main_handle_bounds
            .iter()
            .any(|bounds| bounds.contains(&point))
    }

    /// The main lane captures pointer presses before buttons get a chance to
    /// consume them. Exclude only the actual painted handles from scene edits.
    pub(in crate::editor) fn main_locator_handles(
        &mut self,
        viewport: Viewport,
        cx: &Context<Self>,
    ) -> Option<Div> {
        self.timeline_nav.locators.main_handle_bounds.clear();
        let sections = &self.timeline_nav.sections;
        if sections.previewing_edit()
            || sections.pending()
            || sections.naming()
            || self.main_track_height() < crate::editor::clip_name::CLIP_NAME_HEIGHT + 20.0
        {
            return None;
        }
        let revision = self.locator_state()?.revision;
        let markers = self.timeline_nav.locators.visible(viewport);
        let theme = theme::ActiveTheme::get(cx);
        let entity = cx.entity();
        let mut handles = markers
            .iter()
            .filter(|row| row.color.is_some())
            .map(|row| {
                let source = Source {
                    generation: self.project_generation,
                    revision,
                    id: row.id,
                };
                let frame = row.frame;
                let preview = self.timeline_nav.locators.preview_frame(row.id, frame);
                let name = row.name.clone();
                let id = row.id.value();
                div()
                    .id(("locator-main-play", id))
                    .debug_selector(move || format!("locator-main-play-{id}"))
                    .absolute()
                    .left(relative(position(preview, viewport)))
                    .bottom_0()
                    // Let the hit target straddle the line, with the glyph starting on it.
                    .ml(px(-4.0))
                    .pl(px(4.0))
                    .size(px(15.0))
                    .flex()
                    .items_end()
                    .text_size(px(10.0))
                    .line_height(px(12.0))
                    .cursor(self.arrangement_tool_pointer_cursor(gpui::CursorStyle::PointingHand))
                    .child(crate::editor::arrangement_seek::launch_triangle(
                        self.locator_launch_queued(frame),
                        "queued-main-locator-launch",
                        Some((
                            self.locator_color(row, preview, theme),
                            "main-locator-play-outline",
                        )),
                    ))
                    .tooltip(move |_, cx| {
                        cx.new(|_| crate::editor::transport::MiniTooltip {
                            kind: crate::tooltips::Kind::Identification,
                            description: format!("play from {name}").into(),
                        })
                        .into()
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        if source.current(view)
                            && view.locator_controls_available()
                            && !view.persistence.opening_project
                            && !view.persistence.close_prompt_open
                            && !view.timeline_nav.sections.held()
                            && !view.timeline_nav.sections.pending()
                        {
                            view.focus.focus(window);
                            view.launch_visible_locator(frame);
                            cx.notify();
                        }
                    }))
            })
            .peekable();
        handles.peek()?;
        Some(
            div()
                .absolute()
                .inset_0()
                .overflow_hidden()
                .children(handles)
                .on_children_prepainted(move |bounds, _, cx| {
                    entity.update(cx, |view, _| {
                        view.timeline_nav.locators.main_handle_bounds = bounds
                    });
                }),
        )
    }

    pub(super) fn launch_locator(&mut self, frame: u64) {
        let quantization = self.session_grid.quantization;
        if quantization != hex_engine::LaunchQuantization::Immediate
            && self
                .audio_status()
                .is_some_and(|status| status.playing.load(Acquire))
        {
            self.request_quantized_locator_launch(frame, quantization);
            return;
        }
        if let Some(source) = self.normal_start_source() {
            // An immediate marker click can jump an already-playing transport.
            self.queue_applied_source_play(frame, source, true);
        } else {
            self.queue_normal_play(frame);
        }
    }

    pub(in crate::editor) fn locator_lines(
        &self,
        viewport: Viewport,
        header_width: f32,
        prefix: &'static str,
        theme: impl theme::ThemeSource,
    ) -> Div {
        let active_theme = theme.active_theme();
        let line = |frame, color| {
            div()
                .absolute()
                .left(relative(position(frame, viewport)))
                .top_0()
                .bottom_0()
                .w(px(1.0))
                .bg(rgb(color))
                .opacity(0.55)
        };
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .right(px(header_width))
            .children(
                self.timeline_nav
                    .locators
                    .visible(viewport)
                    .iter()
                    .map(|row| {
                        let frame = self.timeline_nav.locators.preview_frame(row.id, row.frame);
                        let id = row.id.value();
                        line(frame, self.locator_color(row, frame, active_theme))
                            .id((prefix, id))
                            .debug_selector(move || format!("{prefix}-{id}"))
                    }),
            )
            .children(
                self.timeline_nav
                    .locators
                    .visible_adds(viewport)
                    .map(|frame| {
                        line(frame, self.locator_color_at_frame(frame, active_theme))
                            .id(("pending-locator-line", frame))
                            .debug_selector(move || format!("{prefix}-pending-{frame}"))
                    }),
            )
    }

    pub(in crate::editor) fn locator_strip(
        &self,
        state: &ViewState,
        viewport: Viewport,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if let Some(strip) = self.review_strip(cx) {
            return Some(strip);
        }
        let active_theme = theme::ActiveTheme::get(cx);
        if state.project.arrangement_locators().is_empty()
            && self.timeline_nav.locators.adds.is_empty()
        {
            return None;
        }
        let entity = cx.entity();
        let pointer = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                entity.update(cx, |view, _| {
                    view.timeline_caches.locator_strip_bounds =
                        Some(crate::editor::drag::LaneBounds {
                            left: f32::from(bounds.origin.x),
                            width: f32::from(bounds.size.width),
                            top: f32::from(bounds.origin.y),
                            height: f32::from(bounds.size.height),
                        });
                    view.timeline_caches.locator_strip_epoch =
                        view.timeline_caches.drag_layout_generation;
                });
                let down = entity.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if !phase.bubble()
                        || event.button != MouseButton::Left
                        || event.modifiers.alt
                        || (cfg!(target_os = "macos") && event.modifiers.control)
                        || !crate::editor::arrangement::bounds_or_leading_buffer_contains(
                            bounds,
                            event.position,
                        )
                    {
                        return;
                    }
                    let started = down.update(cx, |view, cx| {
                        if view.pointer_hits_review_handle(event.position) {
                            return false;
                        }
                        if view.begin_locator_strip_time_selection_gesture(
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                            bounds,
                            event.modifiers.secondary(),
                            event.modifiers.shift,
                        ) {
                            view.focus.focus(window);
                            view.focus_detail_context(window, cx);
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    });
                    if started {
                        cx.stop_propagation();
                    }
                });
                let moving = entity.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if !phase.capture() {
                        return;
                    }
                    let handled = moving.update(cx, |view, cx| {
                        if view.timeline_nav.locators.drag.is_some() {
                            if event.pressed_button == Some(MouseButton::Left)
                                && view.timeline_nav.locators.focus.is_focused(window)
                            {
                                view.update_locator_drag(
                                    event.position,
                                    event.modifiers.secondary(),
                                );
                            } else {
                                view.timeline_nav.locators.drag = None;
                            }
                            cx.notify();
                            return true;
                        }
                        let hover_changed = if event.pressed_button.is_none()
                            && crate::editor::arrangement::bounds_or_leading_buffer_contains(
                                bounds,
                                event.position,
                            ) {
                            view.update_timeline_cursor_hover(
                                crate::editor::edit_cursor::TimelineHoverSurface::LocatorStrip,
                                event.position,
                                bounds,
                                event.modifiers.secondary(),
                            )
                        } else {
                            view.clear_timeline_cursor_hover(Some(
                                crate::editor::edit_cursor::TimelineHoverSurface::LocatorStrip,
                            ))
                        };
                        if hover_changed {
                            cx.notify();
                        }
                        false
                    });
                    if handled {
                        cx.stop_propagation();
                    }
                });
                let releasing = entity.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if !phase.capture() || event.button != MouseButton::Left {
                        return;
                    }
                    let handled = releasing.update(cx, |view, cx| {
                        if view.timeline_nav.locators.drag.is_none() {
                            return false;
                        }
                        if view.timeline_nav.locators.focus.is_focused(window) {
                            view.update_locator_drag(event.position, event.modifiers.secondary());
                            view.finish_locator_drag();
                        } else {
                            view.timeline_nav.locators.drag = None;
                        }
                        cx.notify();
                        true
                    });
                    if handled {
                        cx.stop_propagation();
                    }
                });
            },
        )
        .absolute()
        .inset_0();
        let markers = self.timeline_nav.locators.visible(viewport);
        let lane = div()
            .id("arrangement-locator-strip")
            .relative()
            .h_full()
            .overflow_hidden()
            .cursor(self.arrangement_tool_pointer_cursor(gpui::CursorStyle::IBeam))
            .debug_selector(|| "arrangement-locator-strip".into())
            .track_focus(&self.timeline_nav.locators.focus)
            .tooltip(|_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Help,
                    description: shortcut!(
                        "click to place cursor · drag to select time across all tracks · hold ",
                        cmd,
                        " to invert snap"
                    )
                    .into(),
                })
                .into()
            })
            .children([pointer])
            .children(self.timeline_cursor_hover_overlay(
                crate::editor::edit_cursor::TimelineHoverSurface::LocatorStrip,
                viewport,
                active_theme,
            ));
        let lane = lane
            .children(
                self.timeline_nav
                    .locators
                    .visible_adds(viewport)
                    .map(|frame| {
                        div()
                            .id(("pending-locator-play", frame))
                            .debug_selector(move || format!("locator-play-pending-{frame}"))
                            .absolute()
                            .left(relative(position(frame, viewport)))
                            .top_0()
                            .w(px(12.0))
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(10.0))
                            .text_color(rgb(self.locator_color_at_frame(frame, active_theme)))
                            .child(theme::text("▶"))
                    }),
            )
            .children(markers.iter().enumerate().map(|(index, row)| {
                let source = Source {
                    generation: self.project_generation,
                    revision: state.revision,
                    id: row.id,
                };
                let frame = self.timeline_nav.locators.preview_frame(row.id, row.frame);
                let original = row.frame;
                let id = row.id.value();
                let x = position(frame, viewport);
                let next = markers
                    .get(index + 1)
                    .map_or(1.0, |next| position(next.frame, viewport));
                let available = ((next - x) * width - 13.0).clamp(0.0, 160.0);
                let selected =
                    self.timeline_nav.locators.selected == Some((source.generation, source.id));
                let name_edit = self
                    .timeline_nav
                    .locators
                    .name
                    .as_ref()
                    .filter(|edit| edit.source.id == row.id && edit.source.current(self));
                let locators = state.project.arrangement_locators();
                let note = locators
                    .binary_search_by_key(&original, |l| l.frame())
                    .ok()
                    .and_then(|i| locators[i].review());
                let label = if let Some(edit) = name_edit {
                    let input_width = width.min(140.0);
                    let input_left = ((1.0 - x) * width - input_width).min(12.0);
                    div()
                        .absolute()
                        .left(px(input_left))
                        .key_context("hex_clip_name")
                        .w(px(input_width))
                        .child(edit.input.clone())
                        .into_any_element()
                } else {
                    div()
                        .id(("locator-name", id))
                        .debug_selector(move || format!("locator-name-{id}"))
                        .max_w(px(available))
                        .truncate()
                        .cursor(self.arrangement_tool_pointer_cursor(gpui::CursorStyle::Arrow))
                        .child(match note {
                            None => theme::text(&row.name),
                            Some(r) => theme::text(format!(
                                "{} {} · {}",
                                if r.resolved { "[x]" } else { "[ ]" },
                                r.text,
                                row.name
                            )),
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                                if view.arrangement_range_override_held() {
                                    return;
                                }
                                if source.current(view) {
                                    view.timeline_nav.locators.selected =
                                        Some((source.generation, source.id));
                                    view.timeline_nav.locators.focus.focus(window);
                                    if event.click_count >= 2 {
                                        view.begin_locator_name(source, window, cx);
                                    }
                                    cx.notify();
                                }
                                cx.stop_propagation();
                            }),
                        )
                        .into_any_element()
                };
                div()
                    .absolute()
                    .left(relative(x))
                    .top_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .text_size(px(10.0))
                    .id(("locator-flag", id))
                    .text_color(rgb(self.locator_color(row, frame, active_theme)))
                    .when(selected, |el| {
                        el.bg(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Secondary,
                        )))
                        .text_color(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::OnSecondary,
                        )))
                    })
                    .when(!selected, |el| {
                        el.hover(move |style| {
                            style
                                .bg(rgb(theme::color_in(
                                    active_theme,
                                    theme::PaletteRole::Hover,
                                )))
                                .text_color(rgb(theme::color_in(
                                    active_theme,
                                    theme::PaletteRole::Text,
                                )))
                        })
                    })
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |v, _, w, cx| {
                            if source.current(v) {
                                v.begin_review(original, w, cx);
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div()
                            .id(("locator-play", id))
                            .debug_selector(move || format!("locator-play-{id}"))
                            .w(px(12.0))
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor(
                                self.arrangement_tool_pointer_cursor(
                                    gpui::CursorStyle::PointingHand,
                                ),
                            )
                            .child(crate::editor::arrangement_seek::launch_triangle(
                                self.locator_launch_queued(original),
                                "queued-locator-launch",
                                None,
                            ))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                                    if view.arrangement_range_override_held() {
                                        return;
                                    }
                                    if source.current(view)
                                        && width.is_finite()
                                        && width > 0.0
                                        && !view.persistence.opening_project
                                        && !view.persistence.close_prompt_open
                                        && view.timeline_nav.locators.pending.is_none()
                                        && !view.timeline_nav.locators.naming()
                                        && view.timeline_nav.locators.promotion.is_none()
                                    {
                                        view.clear_timeline_cursor_hover(None);
                                        view.timeline_nav.locators.selected =
                                            Some((source.generation, source.id));
                                        view.timeline_nav.locators.focus.focus(window);
                                        view.timeline_nav.locators.drag = Some(Drag {
                                            source,
                                            viewport,
                                            width,
                                            pointer: event.position,
                                            frame: original,
                                            preview: original,
                                            moved: false,
                                            play_on_release: event.click_count == 2,
                                        });
                                        cx.notify();
                                    }
                                    cx.stop_propagation();
                                }),
                            ),
                    )
                    .children([label])
            }));
        Some(
            div()
                .h(px(HEIGHT))
                .flex_shrink_0()
                .pr(px(self.track_header_width()))
                .child(lane),
        )
    }
}
