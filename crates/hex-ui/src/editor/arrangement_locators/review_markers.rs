//! Project review bookmarks placed with `L` at the play point.
//! Keep the latest pointer edit visible until its ordered worker acknowledgement.
//! Tapping `L` places a bookmark at the current play point (audible playhead while
//! playing, or play-start position when stopped); clicking a bookmark jumps to it;
//! holding `L` enables click-to-remove and horizontal drag-to-move.
use super::*;
use gpui::{KeyDownEvent, KeyUpEvent, Modifiers};
use std::sync::atomic::Ordering::Relaxed;

const HOLD_DELAY: std::time::Duration = std::time::Duration::from_millis(200);

#[derive(Default)]
pub(super) enum ReviewMarkerKey {
    #[default]
    Up,
    /// Dropping the pending key cancels its timer, including on focus loss.
    Pending {
        captured_frame: u64,
        generation: u64,
        _timer: gpui::Task<()>,
    },
    PlacedOnDown,
    Editing(Option<ReviewDrag>),
    ForwardedToMidi,
}

pub(super) struct ReviewDrag {
    frame: u64,
    pointer: gpui::Point<gpui::Pixels>,
    preview: u64,
    moved: bool,
    // Preserve the unsnapped frame for modifier changes without pointer motion.
    candidate: Option<(u64, Viewport, f32)>,
    landmarks: crate::editor::drag::Landmarks,
    target_revision: Option<u64>,
}

impl ReviewDrag {
    fn update(&mut self, point: gpui::Point<gpui::Pixels>, viewport: Viewport, width: f32) {
        let dx = f32::from(point.x - self.pointer.x);
        let dy = f32::from(point.y - self.pointer.y);
        self.moved |= dx.abs().max(dy.abs()) >= DRAG_THRESHOLD;
        self.candidate = None;
        if self.moved
            && dx.abs() >= 0.5
            && width.is_finite()
            && width > 0.0
            && dx.is_finite()
            && let Some(end) = viewport.end().and_then(|end| end.checked_sub(1))
            && end >= viewport.start
        {
            let frame = (self.frame as f64
                + f64::from(dx) * viewport.length as f64 / f64::from(width))
            .round()
            .clamp(viewport.start as f64, end as f64) as u64;
            self.candidate = Some((frame, viewport, width));
        }
    }

    fn snap(&mut self, view: &EditorView, modifiers: Modifiers) {
        self.landmarks.matched = None;
        self.preview = self.frame;
        let Some((frame, viewport, width)) = self.candidate else {
            return;
        };
        let Some(state) = &view.state else { return };
        let grid = view.timeline_nav.snap_grid;
        if modifiers.secondary() || grid.is_off() {
            self.preview = frame;
            return;
        }
        if modifiers.shift {
            if self.target_revision != Some(state.revision) {
                self.landmarks.targets = view.alignment_targets(&[]);
                self.target_revision = Some(state.revision);
            }
            self.landmarks.matched = self
                .landmarks
                .nearest(frame, viewport, width)
                .filter(|&(target, _)| viewport.end().is_some_and(|end| target < end));
        }
        let target = self
            .landmarks
            .matched
            .map(|t| t.0)
            .or_else(|| grid.snap_frame(&state.project, frame, viewport, width));
        if let Some(target) = target
            && target >= viewport.start
            && viewport.end().is_some_and(|end| target < end)
            && target <= hex_project::MAX_SPARSE_AUDIO_TIMELINE_FRAMES
        {
            self.preview = target;
        }
    }

    fn commit(self, frames: &mut std::collections::BTreeSet<u64>, allow_delete: bool) {
        if self.moved {
            // A collision or a drag back to the origin never deletes either bookmark.
            if !frames.contains(&self.preview) && frames.remove(&self.frame) {
                frames.insert(self.preview);
            }
        } else if allow_delete {
            frames.remove(&self.frame);
        }
    }
}

impl Locators {
    pub(in crate::editor) fn review_alignment_guide(&self) -> Option<(u64, &'static str)> {
        let ReviewMarkerKey::Editing(Some(drag)) = &self.review_key else {
            return None;
        };
        drag.landmarks
            .matched
            .filter(|target| target.0 == drag.preview)
    }

    pub(in crate::editor) fn cancel_review_gesture(&mut self) -> bool {
        matches!(
            self.review_key,
            ReviewMarkerKey::Pending { .. } | ReviewMarkerKey::Editing(_)
        ) && self.clear_review_key()
    }

    pub(super) fn take_review_key(&mut self) -> ReviewMarkerKey {
        // The line hit strip disappears on exit and cannot send a hover leave.
        if matches!(self.review_hover, Some((_, "line"))) {
            self.review_hover = None;
        }
        std::mem::take(&mut self.review_key)
    }
}

impl EditorView {
    pub(super) fn edit_markers(&mut self, edit: impl FnOnce(&mut std::collections::BTreeSet<u64>)) {
        let markers = &mut self.timeline_nav.locators;
        let mut next = markers.review_frames.clone();
        edit(&mut next);
        if next == markers.review_frames {
            return;
        }
        let command = hex_project::SectionCommand::SetReviewMarkers(next.iter().copied().collect());
        let prior = std::mem::replace(&mut markers.review_frames, next);
        let receipt = markers
            .marker_receipt
            .replace(super::Receipt::new(self.project_generation));
        if !self.enqueue(super::Request::Edit(super::Command::from(command))) {
            let markers = &mut self.timeline_nav.locators;
            markers.review_frames = prior;
            markers.marker_receipt = receipt;
        }
    }

    fn review_marker_play_point(&self) -> u64 {
        if self
            .audio_status()
            .is_some_and(|status| status.playing.load(Relaxed))
        {
            self.audible_cursor_position()
        } else {
            self.playback_start_frame()
        }
    }

    pub(in crate::editor) fn review_marker_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.key == "escape"
            && event.keystroke.modifiers == Modifiers::default()
            && self.timeline_nav.locators.cancel_review_gesture()
        {
            cx.notify();
            return true;
        }
        if event.keystroke.key != "l" || event.keystroke.modifiers != Modifiers::default() {
            return false;
        }
        match self.timeline_nav.locators.review_key {
            ReviewMarkerKey::ForwardedToMidi if !self.recording.computer_keyboard.enabled => {
                self.timeline_nav.locators.review_key = ReviewMarkerKey::Up;
            }
            ReviewMarkerKey::ForwardedToMidi => return false,
            ReviewMarkerKey::Up => {}
            _ => return true,
        }
        if event.is_held
            || self.mode != EditorMode::Arrangement
            || self.state.is_none()
            || self.selection_delete_blocked()
        {
            return false;
        }
        let contexts = window.context_stack();
        if !contexts.iter().any(|c| c.contains("hex_editor"))
            || contexts.iter().any(|c| {
                c.contains("hex_text_input")
                    || c.contains("hex_text_editing")
                    || c.contains("hex_browser_search")
                    || c.contains("hex_changelog")
            })
        {
            return false;
        }
        if self.recording.computer_keyboard.accepts_key("l")
            && !self.pointer_hits_review_handle(window.mouse_position())
        {
            self.timeline_nav.locators.review_key = ReviewMarkerKey::ForwardedToMidi;
            return false;
        }
        let frame = self.review_marker_play_point();
        if self.timeline_nav.locators.review_frames.is_empty() {
            self.edit_markers(|frames| {
                frames.insert(frame);
            });
            self.timeline_nav.locators.review_key = ReviewMarkerKey::PlacedOnDown;
            cx.notify();
        } else {
            let timer = cx.spawn(async move |view, cx| {
                cx.background_executor().timer(HOLD_DELAY).await;
                let _ = view.update(cx, |view, cx| {
                    if let ReviewMarkerKey::Pending { generation, .. } =
                        view.timeline_nav.locators.review_key
                        && view.project_generation == generation
                        && view.mode == EditorMode::Arrangement
                        && !view.selection_delete_blocked()
                    {
                        view.timeline_nav.locators.review_key = ReviewMarkerKey::Editing(None);
                        cx.notify();
                    }
                });
            });
            self.timeline_nav.locators.review_key = ReviewMarkerKey::Pending {
                captured_frame: frame,
                generation: self.project_generation,
                _timer: timer,
            };
        }
        true
    }

    pub(in crate::editor) fn review_marker_key_up(
        &mut self,
        event: &KeyUpEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.key != "l" {
            return false;
        }
        let prior = self.timeline_nav.locators.take_review_key();
        match prior {
            ReviewMarkerKey::Pending {
                captured_frame,
                generation,
                ..
            } => {
                if generation == self.project_generation
                    && self.mode == EditorMode::Arrangement
                    && self.state.is_some()
                    && !self.selection_delete_blocked()
                {
                    self.edit_markers(|frames| {
                        frames.insert(captured_frame);
                    });
                }
                cx.notify();
                true
            }
            ReviewMarkerKey::PlacedOnDown => true,
            ReviewMarkerKey::Editing(drag) => {
                if let Some(drag) = drag {
                    self.edit_markers(|frames| drag.commit(frames, false));
                }
                cx.notify();
                true
            }
            ReviewMarkerKey::Up | ReviewMarkerKey::ForwardedToMidi => false,
        }
    }

    pub(in crate::editor) fn refresh_review_snap(&mut self, modifiers: Modifiers) -> bool {
        let ReviewMarkerKey::Editing(press) = &mut self.timeline_nav.locators.review_key else {
            return false;
        };
        let Some(mut drag) = press.take() else {
            return false;
        };
        drag.snap(self, modifiers);
        self.timeline_nav.locators.review_key = ReviewMarkerKey::Editing(Some(drag));
        true
    }

    fn review_pointer_layer(
        &self,
        viewport: Viewport,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let entity = cx.entity();
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let width = f32::from(bounds.size.width);
                let moving = entity.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if !phase.capture() {
                        return;
                    }
                    moving.update(cx, |view, cx| {
                        let ReviewMarkerKey::Editing(Some(drag)) =
                            &mut view.timeline_nav.locators.review_key
                        else {
                            return;
                        };
                        if event.pressed_button == Some(MouseButton::Left) {
                            drag.update(event.position, viewport, width);
                            view.refresh_review_snap(event.modifiers);
                        } else {
                            view.timeline_nav.locators.review_key = ReviewMarkerKey::Editing(None);
                        }
                        cx.notify();
                        cx.stop_propagation();
                    });
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if !phase.capture() || event.button != MouseButton::Left {
                        return;
                    }
                    entity.update(cx, |view, cx| {
                        let markers = &mut view.timeline_nav.locators;
                        if let ReviewMarkerKey::Editing(press) = &mut markers.review_key
                            && let Some(mut drag) = press.take()
                        {
                            drag.update(event.position, viewport, width);
                            drag.snap(view, event.modifiers);
                            view.edit_markers(|frames| drag.commit(frames, true));
                            cx.notify();
                            cx.stop_propagation();
                        }
                    });
                });
            },
        )
        .absolute()
        .inset_0()
    }

    fn jump_to_review_marker(&mut self, generation: u64, frame: u64, window: &mut Window) -> bool {
        if self.project_generation != generation
            || self.mode != EditorMode::Arrangement
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || !self.timeline_nav.locators.review_frames.contains(&frame)
        {
            return false;
        }
        self.place_locator_play_start(frame);
        self.focus.focus(window);
        if self
            .audio_status()
            .is_some_and(|status| status.playing.load(Acquire))
        {
            self.launch_locator(frame);
        }
        true
    }

    pub(in crate::editor) fn pointer_hits_review_handle(
        &self,
        point: gpui::Point<gpui::Pixels>,
    ) -> bool {
        self.timeline_nav
            .locators
            .review_handle_bounds
            .iter()
            .any(|bounds| bounds.contains(&point))
    }

    pub(in crate::editor) fn review_marker_layer(
        &mut self,
        viewport: Viewport,
        cx: &Context<Self>,
    ) -> Option<Div> {
        self.timeline_nav.locators.review_handle_bounds.clear();
        let mut frames = self
            .timeline_nav
            .locators
            .review_frames
            .range(viewport.start..viewport.end()?)
            .peekable();
        frames.peek()?;
        let active_theme = theme::ActiveTheme::get(cx);
        let editing = matches!(
            self.timeline_nav.locators.review_key,
            ReviewMarkerKey::Editing(_)
        );
        let drag = match &self.timeline_nav.locators.review_key {
            ReviewMarkerKey::Editing(drag) => drag.as_ref(),
            _ => None,
        };
        let displayed = |frame| {
            drag.filter(|d| d.frame == frame)
                .map_or(frame, |d| d.preview)
        };
        let hovered = self
            .timeline_nav
            .locators
            .review_hover
            .map(|(frame, _)| frame)
            .filter(|frame| self.timeline_nav.locators.review_frames.contains(frame));
        let active = drag.map(|d| d.frame).or(hovered);
        let highlighted = |frame| editing && active.is_none_or(|target| target == frame);
        let color_for = |frame| {
            let role = if editing && drag.is_none() && hovered == Some(frame) {
                theme::PaletteRole::Error
            } else {
                theme::PaletteRole::WarmAccent
            };
            rgb(theme::color_in(active_theme, role))
        };
        let generation = self.project_generation;
        let entity = cx.entity();
        let hover = |frame, part: &'static str| {
            cx.listener(move |view, over: &bool, _, cx| {
                let current = &mut view.timeline_nav.locators.review_hover;
                if *over {
                    *current = Some((frame, part));
                } else if *current == Some((frame, part)) {
                    *current = None;
                } else {
                    return;
                }
                if matches!(
                    view.timeline_nav.locators.review_key,
                    ReviewMarkerKey::Editing(_)
                ) {
                    cx.notify();
                }
            })
        };
        let press = |frame| {
            cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                let markers = &mut view.timeline_nav.locators;
                if generation == view.project_generation
                    && markers.review_frames.contains(&frame)
                    && let ReviewMarkerKey::Editing(drag) = &mut markers.review_key
                {
                    *drag = Some(ReviewDrag {
                        frame,
                        preview: frame,
                        pointer: event.position,
                        moved: false,
                        candidate: None,
                        landmarks: Default::default(),
                        target_revision: None,
                    });
                    cx.notify();
                }
                cx.stop_propagation();
            })
        };
        let handle = |frame, top: bool| {
            let color = color_for(frame);
            let fill = if highlighted(frame) {
                color
            } else {
                rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Background,
                ))
            };
            let edge = if top {
                "review-marker-top"
            } else {
                "review-marker-bottom"
            };
            let tooltip_text = if editing {
                "click to remove bookmark · drag to move"
            } else {
                "click to jump · right-click to save a note · hold l to move or remove"
            };
            div()
                .id((edge, frame))
                .on_hover(hover(frame, edge))
                .debug_selector(move || format!("{edge}-{frame}"))
                .absolute()
                .left(relative(position(displayed(frame), viewport)))
                .ml(px(-6.0))
                .when(top, |el| el.top_0())
                .when(!top, |el| el.bottom_0())
                .size(px(13.0))
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .cursor_pointer()
                .child(
                    div()
                        .debug_selector(move || format!("{edge}-fill-{frame}"))
                        .w(px(7.0))
                        .h(px(8.0))
                        .when(top, |el| el.rounded_b(px(2.0)))
                        .when(!top, |el| el.rounded_t(px(2.0)))
                        .border_1()
                        .border_color(color)
                        .bg(fill),
                )
                .tooltip(move |_, cx| {
                    cx.new(|_| crate::editor::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: tooltip_text.into(),
                    })
                    .into()
                })
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |v, _, w, cx| {
                        if generation == v.project_generation
                            && v.timeline_nav.locators.review_frames.contains(&frame)
                        {
                            v.begin_review(frame, w, cx);
                        }
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_down(MouseButton::Left, press(frame))
                .when(!editing, |el| {
                    el.on_click(
                        cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                            if event.standard_click()
                                && view.jump_to_review_marker(generation, frame, window)
                            {
                                cx.notify();
                            }
                            cx.stop_propagation();
                        }),
                    )
                })
        };
        let lines = frames.clone().map(|&frame| {
            div()
                .absolute()
                .left(relative(position(displayed(frame), viewport)))
                .top_0()
                .bottom_0()
                .w(px(1.0))
                .bg(color_for(frame))
                .opacity(if highlighted(frame) { 0.95 } else { 0.55 })
        });
        let edit_line = |frame| {
            div()
                .id(("review-marker-line", frame))
                .debug_selector(move || format!("review-marker-line-{frame}"))
                .absolute()
                .left(relative(position(displayed(frame), viewport)))
                .ml(px(-4.0))
                .top(px(13.0))
                .bottom(px(13.0))
                .w(px(9.0))
                .occlude()
                .cursor_pointer()
                .on_hover(hover(frame, "line"))
                .on_mouse_down(MouseButton::Left, press(frame))
        };
        let mut interactive = Vec::new();
        for &frame in frames {
            interactive.push(handle(frame, true));
            interactive.push(handle(frame, false));
            if editing {
                interactive.push(edit_line(frame));
            }
        }
        let handles = div()
            .absolute()
            .inset_0()
            .children(interactive)
            .on_children_prepainted(move |bounds, _, cx| {
                entity.update(cx, |view, _| {
                    view.timeline_nav.locators.review_handle_bounds = bounds
                });
            });
        Some(
            div()
                .absolute()
                .inset_0()
                .right(px(self.track_header_width()))
                .overflow_hidden()
                .children(lines)
                .children([handles])
                .when(editing, |el| {
                    el.child(self.review_pointer_layer(viewport, cx))
                }),
        )
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor) fn test_review_marker_key(visual: &mut gpui::VisualTestContext, down: bool) {
    let keystroke = gpui::Keystroke::parse("l").unwrap();
    if down {
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke,
            is_held: false,
        });
    } else {
        visual.simulate_event(gpui::KeyUpEvent { keystroke });
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor) fn test_tap_review_marker_key(visual: &mut gpui::VisualTestContext) {
    test_review_marker_key(visual, true);
    test_review_marker_key(visual, false);
    visual.run_until_parked();
}
