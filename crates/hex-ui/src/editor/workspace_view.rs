//! Workspace panel composition and navigation preserve local control ownership.
use super::{EditorMode, EditorView};
use crate::theme;
use gpui::{Context, Div, KeyDownEvent, Modifiers, MouseUpEvent, Window, div, prelude::*, px, rgb};
use hex_widgets::{SplitterAxis, SplitterHandleConfig, SplitterInput};

pub(super) const PANEL_GUTTER: f32 = 3.0;

/// The gap itself owns input when its adjacent panel supports resizing.
fn panel_gutter(splitter: Option<(&'static str, SplitterInput<EditorView>)>) -> Div {
    div()
        .h(px(PANEL_GUTTER))
        .flex_shrink_0()
        .children(splitter.map(|(id, input)| {
            input
                .handle(
                    id.into(),
                    SplitterHandleConfig::thin(
                        SplitterAxis::Vertical,
                        theme::workspace_gutter_fill(),
                    ),
                )
                .h_full()
        }))
}

impl EditorView {
    /// Horizontal space reserved before frame zero alongside the editable lane.
    pub(super) fn timeline_leading_buffer_width(&self) -> f32 {
        match self.mode {
            EditorMode::Arrangement => super::arrangement::LEADING_BUFFER_WIDTH,
            EditorMode::Session => 0.0,
        }
    }

    /// Actual main-panel content width, after the browser, gutter and surround.
    pub(super) fn workspace_body_width(&self, window: &Window) -> f32 {
        (f32::from(window.bounds().size.width)
            - self.browser_content_width(window)
            - PANEL_GUTTER
            - 2.0 * hex_widgets::PANEL_FRAME_INSET)
            .max(0.0)
    }

    pub(super) fn workspace_panel_chrome(&self) -> f32 {
        let frame_and_gap = 2.0 * hex_widgets::PANEL_FRAME_INSET + PANEL_GUTTER;
        frame_and_gap
            * if self.audio_detail.clip_view_open {
                2.0
            } else {
                1.0
            }
    }

    pub(super) fn render_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        clip_view: Div,
    ) -> Div {
        let chrome = self.project_spectrum_chrome(window, cx);
        let content = self.project_spectrum_panel(window, chrome, cx);
        let console = self.mode == EditorMode::Session;
        let main = if console {
            self.session_grid(window, cx)
        } else {
            self.arrangement(window, cx)
        };
        let main = hex_widgets::panel_frame(theme::workspace_panel_style(), main)
            .debug_selector(|| "workspace-main-panel".into())
            .flex_1()
            .min_h_0();
        let clip_view = if self.audio_detail.clip_view_open {
            hex_widgets::panel_frame(theme::workspace_panel_style(), clip_view)
                .debug_selector(|| "workspace-editor-panel".into())
                .flex_shrink_0()
        } else {
            clip_view
        };
        let spectrum_gutter = panel_gutter(
            self.project_spectrum_full_plot_visible(window, chrome)
                .then(|| {
                    (
                        "project-spectrum-resize",
                        self.project_spectrum_splitter_input(cx),
                    )
                }),
        );
        let detail_gutter = self.audio_detail.clip_view_open.then(|| {
            panel_gutter(
                (!self.device_panel.active)
                    .then(|| ("clip-detail-resize", self.clip_detail_splitter_input(cx))),
            )
        });
        let workspace_content = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .child(main)
            .children(detail_gutter)
            .child(clip_view)
            .child(self.mixer_strip(cx, console))
            .child(self.routing_controls(cx));
        let lower_row = div()
            .flex_1()
            .min_h_0()
            .flex()
            .child(
                self.browser_view(window, cx)
                    .debug_selector(|| "resize-browser-hit-region".to_owned())
                    .capture_any_mouse_up(cx.listener(|view, event: &MouseUpEvent, window, cx| {
                        if view.finish_trim_pointer_release(event, true, window, cx) {
                            cx.stop_active_drag(window);
                            cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
                            cx.stop_propagation();
                        }
                    })),
            )
            .child(self.browser_outer_resize_gutter(window, cx))
            .child(workspace_content);
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(theme::workspace_gutter_fill()))
            .child(content)
            .child(spectrum_gutter)
            .child(lower_row)
    }

    pub(super) fn workspace_view_name(&self) -> &'static str {
        match self.mode {
            EditorMode::Arrangement => "arrange view",
            EditorMode::Session => "console view",
        }
    }

    /// Bubbling, never capture/global: children retain local traversal and text input.
    pub(super) fn workspace_tab(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let reverse = event.keystroke.modifiers
            == Modifiers {
                shift: true,
                ..Modifiers::default()
            };
        if event.keystroke.key != "tab"
            || (event.keystroke.modifiers != Modifiers::default() && !reverse)
            || event.is_held
            || !(self.focus.is_focused(window) || self.track_header_focused(window))
            || self.track_name.is_editing()
            || self.clip_name_edit.is_some()
            || self.has_blocking_overlay()
            || self.project_tempo_editing(cx)
            || self.gain_numeric_editing(cx)
            || self.gain_lane.pointer_is_active()
            || self.clip_numeric_editing(cx)
            || self.persistence.close_prompt_open
            || self.persistence.opening_project
            || self.persistence.project_open.busy()
            || self.persistence.pending_open_path.is_some()
            || self.persistence.export_dialog_open
            || self.persistence.save_dialog_open
            || self.device_panel.preset_dialog_open
            || self.track_resize_active()
            || self.track_reorder_active()
            || self.interaction.arrangement_pan.is_some()
            || self.interaction.pointer_down.is_some()
            || self.device_panel.project_spectrum.resize_is_active()
            || self.audio_detail.detail_resize.is_active()
            || self.session_grid.mixer_resize.is_active()
            || self.device_panel.navigation.is_active()
            || self.clip_paint_held()
            || self.focal_brush_held()
            || self.interaction.active_clip_drag.is_some()
            || self.browser.active_audio_drag.is_some()
            || self.device_panel.active_native_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
            || self.interaction.time_selection_gesture.is_some()
            || self.interaction.time_range_move_gesture.is_some()
            || self.interaction.loop_rail_gesture.is_some()
            || self.locked_play_start_drag_active()
            || self.scrub_active()
        {
            return false;
        }
        if reverse {
            return super::device_panel::focus_source_picker_from_workspace(self, window)
                || super::device_panel::focus_source_manager_from_workspace(self, window);
        }
        self.set_mode(match self.mode {
            EditorMode::Arrangement => EditorMode::Session,
            EditorMode::Session => EditorMode::Arrangement,
        });
        // A focused track header leaves the tree when Console mounts.
        self.focus.focus(window);
        cx.notify();
        true
    }
}
