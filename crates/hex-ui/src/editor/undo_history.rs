//! Toggleable Undo History drawer (`cmd+alt+z` / `Edit → undo history…`) displaying
//! committed Undo and Redo entries and jumping through the canonical guarded Undo/Redo queue.
use super::*;
use crate::theme::{self, PaletteRole};
use gpui::{Context, Div, FocusHandle, ScrollHandle, Window, div, prelude::*, px, rgb};
use hex_session::service::Request as SessionRequest;

const DRAWER_WIDTH: f32 = 320.0;
const MAX_HISTORY_JUMP_STEPS: usize = 128;

pub(super) struct Drawer {
    focus: FocusHandle,
    previous: Option<FocusHandle>,
    scroll: ScrollHandle,
    selected: usize,
}

/// Convert a clicked/selected history row into the signed step delta relative
/// to the active state (`row == undo_len`).
/// - Row `0` represents the initial project state (`-undo_len` steps).
/// - Rows `1..=undo_len` represent committed Undo entries.
/// - Rows `(undo_len + 1)..=(undo_len + redo_len)` represent Redo entries.
pub(super) fn jump_delta(undo_len: usize, row_index: usize) -> isize {
    row_index as isize - undo_len as isize
}

impl EditorView {
    pub(super) fn sync_application_menus(&self, cx: &mut Context<Self>) {
        menus::install_with_history(
            cx,
            self.settings.recent_projects.projects.paths(),
            self.history_summary.next_undo(),
            self.history_summary.next_redo(),
        );
    }

    pub(super) fn toggle_undo_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.undo_history.is_some() {
            self.close_undo_history(window, cx);
        } else {
            self.open_undo_history(window, cx);
        }
    }

    pub(super) fn open_undo_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_strict_blocking_modal() {
            return;
        }
        if self.undo_history.is_some() {
            return;
        }
        self.close_non_strict_overlays(window, cx);
        let focus = cx.focus_handle();
        let previous = window.focused(cx);
        focus.focus(window);
        let current_row = self.history_summary.undo.len();
        self.undo_history = Some(Drawer {
            focus,
            previous,
            scroll: ScrollHandle::new(),
            selected: current_row,
        });
        cx.notify();
    }

    pub(super) fn close_undo_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(drawer) = self.undo_history.take() {
            if let Some(previous) = drawer.previous {
                previous.focus(window);
            } else {
                self.focus.focus(window);
            }
            cx.notify();
        }
    }

    pub(super) fn jump_to_history_row(
        &mut self,
        row_index: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.any_recording_blocks_edits() {
            self.status = "stop recording before jumping history".into();
            cx.notify();
            return;
        }
        let undo_len = self.history_summary.undo.len();
        let total_rows = 1 + undo_len + self.history_summary.redo.len();
        if row_index >= total_rows {
            return;
        }
        let delta = jump_delta(undo_len, row_index);
        if delta == 0 {
            return;
        }
        let steps = delta.unsigned_abs().min(MAX_HISTORY_JUMP_STEPS);
        let is_redo = delta > 0;
        let mut queued = 0usize;
        for _ in 0..steps {
            let request = if is_redo {
                SessionRequest::Redo
            } else {
                SessionRequest::Undo
            };
            if self.enqueue(request) {
                queued += 1;
            } else {
                break;
            }
        }
        if queued > 0 {
            if let Some(drawer) = &mut self.undo_history {
                drawer.selected = row_index;
            }
            self.status = if is_redo {
                format!(
                    "redoing {queued} step{}",
                    if queued == 1 { "" } else { "s" }
                )
            } else {
                format!(
                    "undoing {queued} step{}",
                    if queued == 1 { "" } else { "s" }
                )
            };
        }
        cx.notify();
    }

    pub(super) fn undo_history_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let drawer = self.undo_history.as_ref()?;
        let active = theme::ActiveTheme::get(cx);
        let control = theme::control_style(active);
        let summary = &self.history_summary;
        let undo_len = summary.undo.len();
        let redo_len = summary.redo.len();
        let total_rows = 1 + undo_len + redo_len;
        let selected_row = drawer.selected.min(total_rows.saturating_sub(1));

        let mut list = div()
            .id("undo-history-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&drawer.scroll)
            .flex()
            .flex_col()
            .gap(px(2.0));

        for row_idx in 0..total_rows {
            let is_current = row_idx == undo_len;
            let is_redo = row_idx > undo_len;
            let is_selected = row_idx == selected_row;
            let (prefix, label, badge) = if row_idx == 0 {
                (
                    "0".to_string(),
                    "initial project state".to_string(),
                    if is_current { Some("current") } else { None },
                )
            } else if row_idx <= undo_len {
                (
                    format!("{row_idx}"),
                    summary.undo[row_idx - 1].clone(),
                    if is_current { Some("current") } else { None },
                )
            } else {
                (
                    format!("{row_idx}"),
                    summary.redo[row_idx - undo_len - 1].clone(),
                    Some("redo"),
                )
            };

            let row_bg = if is_current {
                Some(control.accent)
            } else if is_selected {
                Some(active.color(PaletteRole::Surface))
            } else {
                None
            };
            let text_color = if is_current {
                control.accent_text
            } else if is_redo {
                active.color(PaletteRole::Muted)
            } else {
                active.color(PaletteRole::Text)
            };
            let secondary_color = if is_current {
                control.accent_text
            } else {
                active.color(PaletteRole::Muted)
            };

            let mut row = div()
                .id(("undo-history-row", row_idx))
                .debug_selector(move || format!("undo-history-row-{row_idx}"))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2()
                .py(px(5.0))
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .cursor_pointer()
                .when_some(row_bg, |el, bg| el.bg(rgb(bg)))
                .when(is_selected && !is_current, |el| {
                    el.border_1()
                        .border_color(rgb(active.color(PaletteRole::Border)))
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .flex_shrink_0()
                                .w(px(22.0))
                                .text_size(px(10.0))
                                .text_color(rgb(secondary_color))
                                .child(theme::text(prefix)),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(rgb(text_color))
                                .child(theme::text(label)),
                        ),
                );
            if let Some(badge) = badge {
                row = row.child(
                    div()
                        .flex_shrink_0()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                        .border_1()
                        .border_color(rgb(if is_current {
                            control.accent_text
                        } else {
                            active.color(PaletteRole::Border)
                        }))
                        .text_size(px(9.5))
                        .text_color(rgb(secondary_color))
                        .child(theme::text(badge)),
                );
            }
            list = list.child(row.on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                view.jump_to_history_row(row_idx, window, cx);
            })));
        }

        let summary_text = if undo_len == 0 && redo_len == 0 {
            "no edits yet".to_string()
        } else {
            format!("{undo_len} undo · {redo_len} redo")
        };

        let panel = div()
            .id("undo-history-drawer")
            .debug_selector(|| "undo-history-drawer".into())
            .on_click(|_, _, cx| cx.stop_propagation())
            .w(px(DRAWER_WIDTH))
            .h_full()
            .p_3()
            .gap_2()
            .flex()
            .flex_col()
            .bg(rgb(active.color(PaletteRole::Raised)))
            .border_l_1()
            .border_color(rgb(active.color(PaletteRole::Border)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(rgb(active.color(PaletteRole::Text)))
                                    .child(theme::text("undo history")),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(rgb(active.color(PaletteRole::Muted)))
                                    .child(theme::text(summary_text)),
                            ),
                    )
                    .child(
                        div()
                            .id("undo-history-close")
                            .px_2()
                            .py(px(3.0))
                            .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                            .cursor_pointer()
                            .bg(rgb(active.color(PaletteRole::Surface)))
                            .text_size(px(11.0))
                            .text_color(rgb(active.color(PaletteRole::Text)))
                            .child(theme::text("close"))
                            .on_click(cx.listener(|view, _, window, cx| {
                                cx.stop_propagation();
                                view.close_undo_history(window, cx);
                            })),
                    ),
            )
            .child(list)
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(rgb(active.color(PaletteRole::Muted)))
                    .child(theme::text("click step or ↑ ↓ enter · esc close")),
            );

        Some(
            div()
                .modal_mouse()
                .id("undo-history-backdrop")
                .track_focus(&drawer.focus)
                .key_context("hex_undo_history")
                .absolute()
                .top(px(header::WINDOW_CONTROL_HEIGHT))
                .left_0()
                .right_0()
                .bottom_0()
                .flex()
                .justify_end()
                .bg(theme::modal_backdrop(active))
                .on_click(cx.listener(|view, _, window, cx| {
                    view.close_undo_history(window, cx);
                }))
                .capture_key_down(cx.listener(
                    move |view, event: &gpui::KeyDownEvent, window, cx| {
                        let Some(drawer) = view.undo_history.as_mut() else {
                            return;
                        };
                        let total =
                            1 + view.history_summary.undo.len() + view.history_summary.redo.len();
                        match event.keystroke.key.as_str() {
                            "escape" => {
                                view.close_undo_history(window, cx);
                            }
                            "up" if total > 0 => {
                                drawer.selected =
                                    drawer.selected.checked_sub(1).unwrap_or(total - 1);
                                cx.notify();
                            }
                            "down" if total > 0 => {
                                drawer.selected = (drawer.selected + 1) % total;
                                cx.notify();
                            }
                            "enter" => {
                                let row = drawer.selected;
                                view.jump_to_history_row(row, window, cx);
                            }
                            _ => return,
                        }
                        cx.stop_propagation();
                        window.prevent_default();
                    },
                ))
                .child(panel),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_delta_maps_rows_to_undo_current_and_redo_steps() {
        // 3 undo entries: row 0 = initial (-3), row 1 (-2), row 2 (-1), row 3 = current (0), row 4 = redo (+1)
        assert_eq!(jump_delta(3, 0), -3);
        assert_eq!(jump_delta(3, 1), -2);
        assert_eq!(jump_delta(3, 2), -1);
        assert_eq!(jump_delta(3, 3), 0);
        assert_eq!(jump_delta(3, 4), 1);
        assert_eq!(jump_delta(3, 5), 2);
        assert_eq!(jump_delta(0, 0), 0);
        assert_eq!(jump_delta(0, 2), 2);
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod ui_tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use std::sync::Arc;

    #[gpui::test]
    fn undo_history_drawer_lists_edits_and_jumps_back_and_forth(cx: &mut TestAppContext) {
        cx.update(keybindings::bind_editor_keys);
        let (handle, editor) = super::super::clip_drag_ui_test::editor_window(
            cx,
            hex_project::Project::new(48_000).unwrap(),
            Arc::default(),
        );
        let visual = &mut VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        visual.update(|window, cx| editor.read(cx).focus.focus(window));

        // Commit two tracks so history has 2 distinct entries.
        editor.update(visual, |view, _| {
            assert!(
                view.enqueue(SessionRequest::Edit(hex_project::Command::from(
                    hex_project::TrackCommand::AddTrack {
                        name: "drums".into(),
                    },
                )))
            );
            assert!(
                view.enqueue(SessionRequest::Edit(hex_project::Command::from(
                    hex_project::TrackCommand::AddTrack {
                        name: "bass".into(),
                    },
                )))
            );
        });
        super::super::loop_selection_ui_test::pump(&editor, visual);

        editor.read_with(visual, |view, _| {
            assert_eq!(view.history_summary.undo.len(), 2);
            assert!(view.history_summary.redo.is_empty());
            assert!(view.history_summary.next_undo().is_some());
        });

        // Open Undo History via cmd-alt-z.
        visual.simulate_keystrokes("cmd-alt-z");
        visual.run_until_parked();
        assert!(visual.debug_bounds("undo-history-drawer").is_some());
        assert!(visual.debug_bounds("undo-history-row-0").is_some());
        assert!(visual.debug_bounds("undo-history-row-1").is_some());
        assert!(visual.debug_bounds("undo-history-row-2").is_some());

        // Click row 0 ("initial project state") to jump back 2 steps.
        let row0 = visual.debug_bounds("undo-history-row-0").unwrap().center();
        visual.simulate_click(row0, Modifiers::default());
        super::super::loop_selection_ui_test::pump(&editor, visual);

        editor.read_with(visual, |view, _| {
            assert!(view.history_summary.undo.is_empty());
            assert_eq!(view.history_summary.redo.len(), 2);
            assert!(view.history_summary.next_redo().is_some());
        });

        // Click row 1 to redo 1 step.
        let row1 = visual.debug_bounds("undo-history-row-1").unwrap().center();
        visual.simulate_click(row1, Modifiers::default());
        super::super::loop_selection_ui_test::pump(&editor, visual);

        editor.read_with(visual, |view, _| {
            assert_eq!(view.history_summary.undo.len(), 1);
            assert_eq!(view.history_summary.redo.len(), 1);
        });

        // Escape closes drawer cleanly.
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        assert!(visual.debug_bounds("undo-history-drawer").is_none());
    }
}
