//! Session-local review bookmarks placed with `L` at the play point.
//! Placing or removing bookmarks never issues project edits or interrupts playback.
//! Tapping `L` places a bookmark at the current play point (audible playhead while
//! playing, or play-start position when stopped); clicking a bookmark jumps to it;
//! holding `L` and clicking a bookmark (its top/bottom handle or vertical line)
//! removes it without placing a new bookmark on key release.
use super::*;
use gpui::{KeyDownEvent, KeyUpEvent, Modifiers};
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum ReviewMarkerKey {
    #[default]
    Up,
    /// `L` was pressed while bookmarks already existed; `captured_frame` is the
    /// exact play point at key-down so tapping `L` places accurately while
    /// holding `L` + clicking a bookmark removes it without dropping a new one.
    Held {
        captured_frame: u64,
        generation: u64,
    },
    /// `L` placed the first bookmark immediately on key-down (when no bookmarks
    /// existed to remove); releasing `L` performs no additional placement.
    PlacedOnDown,
    /// At least one bookmark was removed while holding `L`; releasing `L`
    /// places nothing, and continuing to hold `L` allows removing more.
    UsedForRemoval,
    /// Computer keyboard MIDI mode consumed `L` as a musical key.
    ForwardedToMidi,
}

impl EditorView {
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

    pub(super) fn review_marker_remove_active(&self) -> bool {
        matches!(
            self.timeline_nav.locators.review_key,
            ReviewMarkerKey::Held { .. } | ReviewMarkerKey::UsedForRemoval
        )
    }

    pub(in crate::editor) fn review_marker_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.review_marker_remove_active()
            && event.keystroke.key == "escape"
            && event.keystroke.modifiers == Modifiers::default()
        {
            self.timeline_nav.locators.review_key = ReviewMarkerKey::Up;
            cx.notify();
            return true;
        }
        if event.keystroke.key != "l" || event.keystroke.modifiers != Modifiers::default() {
            return false;
        }
        if self.timeline_nav.locators.review_key == ReviewMarkerKey::ForwardedToMidi
            && !self.recording.computer_keyboard.enabled
        {
            self.timeline_nav.locators.review_key = ReviewMarkerKey::Up;
        }
        if self.timeline_nav.locators.review_key != ReviewMarkerKey::Up {
            return self.timeline_nav.locators.review_key != ReviewMarkerKey::ForwardedToMidi;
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
            self.timeline_nav.locators.review_frames.insert(frame);
            self.timeline_nav.locators.review_key = ReviewMarkerKey::PlacedOnDown;
            cx.notify();
        } else {
            self.timeline_nav.locators.review_key = ReviewMarkerKey::Held {
                captured_frame: frame,
                generation: self.project_generation,
            };
            cx.notify();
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
        let prior = std::mem::take(&mut self.timeline_nav.locators.review_key);
        match prior {
            ReviewMarkerKey::Held {
                captured_frame,
                generation,
            } => {
                if generation == self.project_generation
                    && self.mode == EditorMode::Arrangement
                    && self.state.is_some()
                    && !self.selection_delete_blocked()
                {
                    self.timeline_nav
                        .locators
                        .review_frames
                        .insert(captured_frame);
                }
                cx.notify();
                true
            }
            ReviewMarkerKey::PlacedOnDown | ReviewMarkerKey::UsedForRemoval => {
                cx.notify();
                true
            }
            ReviewMarkerKey::Up | ReviewMarkerKey::ForwardedToMidi => false,
        }
    }

    fn remove_review_marker(&mut self, generation: u64, frame: u64) -> bool {
        if self.project_generation != generation || !self.review_marker_remove_active() {
            return false;
        }
        self.timeline_nav.locators.review_key = ReviewMarkerKey::UsedForRemoval;
        self.timeline_nav.locators.review_frames.remove(&frame)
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
        let remove_mode = self.review_marker_remove_active();
        let color = rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::WarmAccent,
        ));
        let fill = if remove_mode {
            color
        } else {
            rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Background,
            ))
        };
        let generation = self.project_generation;
        let entity = cx.entity();
        let handle = |frame, top: bool| {
            let edge = if top {
                "review-marker-top"
            } else {
                "review-marker-bottom"
            };
            let tooltip_text = if remove_mode {
                "click to remove bookmark"
            } else {
                "click to jump · right-click to save a note · hold l + click to remove"
            };
            div()
                .id((edge, frame))
                .debug_selector(move || format!("{edge}-{frame}"))
                .absolute()
                .left(relative(position(frame, viewport)))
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
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, _, cx| {
                        if view.remove_review_marker(generation, frame) {
                            cx.notify();
                        }
                        cx.stop_propagation();
                    }),
                )
                .on_click(
                    cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                        if event.standard_click()
                            && !view.review_marker_remove_active()
                            && view.jump_to_review_marker(generation, frame, window)
                        {
                            cx.notify();
                        }
                        cx.stop_propagation();
                    }),
                )
        };
        let line_opacity = if remove_mode { 0.85 } else { 0.55 };
        let lines = frames.clone().map(|&frame| {
            div()
                .absolute()
                .left(relative(position(frame, viewport)))
                .top_0()
                .bottom_0()
                .w(px(1.0))
                .bg(color)
                .opacity(line_opacity)
        });
        let remove_line = |frame| {
            div()
                .id(("review-marker-line", frame))
                .debug_selector(move || format!("review-marker-line-{frame}"))
                .absolute()
                .left(relative(position(frame, viewport)))
                .ml(px(-4.0))
                .top(px(13.0))
                .bottom(px(13.0))
                .w(px(9.0))
                .occlude()
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, _, cx| {
                        if view.remove_review_marker(generation, frame) {
                            cx.notify();
                        }
                        cx.stop_propagation();
                    }),
                )
        };
        let mut interactive = Vec::new();
        for &frame in frames {
            interactive.push(handle(frame, true));
            interactive.push(handle(frame, false));
            if remove_mode {
                interactive.push(remove_line(frame));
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
                .children([handles]),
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
