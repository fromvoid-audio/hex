//! Workspace panel composition and navigation preserve local control ownership.
use super::{EditorMode, EditorView};
use crate::theme;
use gpui::{Context, Div, KeyDownEvent, Modifiers, Window, div, prelude::*, px, rgb};
use hex_widgets::{SplitterAxis, SplitterHandleConfig, SplitterInput};

pub(super) const PANEL_GUTTER: f32 = 3.0;

/// The gap itself owns input when its adjacent panel supports resizing.
fn panel_gutter(
    theme: impl theme::ThemeSource,
    splitter: Option<(&'static str, SplitterInput<EditorView>)>,
) -> Div {
    let gutter_fill = theme::workspace_gutter_fill(theme);
    div()
        .h(px(PANEL_GUTTER))
        .flex_shrink_0()
        .children(splitter.map(|(id, input)| {
            input
                .handle(
                    id.into(),
                    SplitterHandleConfig::thin(SplitterAxis::Vertical, gutter_fill),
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

    pub(super) fn render_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let spectrum = self.device_panel.project_spectrum.visible.then(|| {
            let chrome = self.project_spectrum_chrome(window, cx);
            let content = self.project_spectrum_panel(window, chrome, cx);
            let splitter = self
                .project_spectrum_full_plot_visible(window, chrome)
                .then(|| {
                    (
                        "project-spectrum-resize",
                        self.project_spectrum_splitter_input(cx),
                    )
                });
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .child(content)
                .child(panel_gutter(active_theme, splitter))
        });
        let main = self.surfaces.timeline.clone();
        let detail_plan = self.surfaces.detail_plan(cx);
        let clip_view = if detail_plan.open && detail_plan.device_panel_active {
            self.surfaces.device_panel.clone().into_any_element()
        } else {
            self.surfaces.clip_detail.clone().into_any_element()
        };
        let detail_gutter = self.audio_detail.clip_view_open.then(|| {
            panel_gutter(
                active_theme,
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
            .child(self.routing_controls(cx));
        let lower_row = div()
            .flex_1()
            .min_h_0()
            .flex()
            .children([self.surfaces.browser.clone()])
            .child(self.browser_outer_resize_gutter(window, cx))
            .child(workspace_content);
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(theme::workspace_gutter_fill(active_theme)))
            .children(spectrum)
            .child(lower_row)
    }

    pub(super) fn workspace_view_name(&self) -> &'static str {
        match self.mode {
            EditorMode::Arrangement => "arrange view",
            EditorMode::Session => "console view",
        }
    }

    // A numeric control keeps focus after a drag so it can still receive arrow keys.
    // Plain Tab can leave it once the pointer and any text draft have been released.
    fn idle_numeric_focus(&self, window: &Window, cx: &gpui::App) -> bool {
        let contexts = window.context_stack();
        contexts
            .iter()
            .any(|context| context.contains("hex_numeric_control"))
            && !contexts.iter().any(|context| {
                context.contains("hex_text_editing") || context.contains("hex_text_input")
            })
            && !window.is_pointer_dragging()
            && !self.tracks.gain_controls.has_pending_draft(cx)
            && !self.device_panel.has_pending_draft(cx)
    }

    /// Bubbling, never capture/global: children retain local traversal and text input.
    pub(super) fn workspace_tab(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.key != "tab" || event.is_held {
            return false;
        }
        let carrying = self.interaction.active_clip_drag.is_some()
            || self.session_grid.active_clip_drag.is_some()
            || self.browser.active_audio_drag.is_some();
        let switching_drag = carrying && cx.has_active_drag();
        if event.keystroke.modifiers != Modifiers::default()
            || (carrying && (!switching_drag || self.any_drag_bounce_active()))
            || !(switching_drag
                || self.focus.is_focused(window)
                || self.track_header_focused(window)
                || self.idle_numeric_focus(window, cx))
            || self.tracks.name.is_editing()
            || self.interaction.clip_name_edit.is_some()
            || self.has_blocking_overlay()
            || self.project_tempo_editing(cx)
            || self.gain_numeric_editing(cx)
            || self.tracks.gain_lane.pointer_is_active()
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
            || self.device_panel.out_section.is_resizing()
            || self.device_panel.navigation.is_active()
            || self.clip_paint_held()
            || self.focal_brush_held()
            || self.interaction.gain_brush.held()
            || self.device_panel.active_native_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
            || self.interaction.time_selection_gesture.is_some()
            || (self.interaction.time_range_move_gesture.is_some() && self.any_drag_bounce_active())
            || self.interaction.loop_rail_gesture.is_some()
            || self.locked_play_start_drag_active()
            || self.scrub_active()
        {
            return false;
        }
        self.switch_workspace();
        // The focused header or numeric control may unmount when switching views.
        self.focus.focus(window);
        cx.notify();
        true
    }

    fn switch_workspace(&mut self) {
        // The GPUI payload outlives the old surface. Retain the source and
        // viewport, but never reuse a drop target from the unmounted view.
        let sample = self.browser.active_audio_drag.take();
        if let Some(drag) = &sample {
            drag.preview.set(None);
            drag.destination.set(None);
            drag.insertion_line_y.set(None);
            drag.lane_hovered.set(false);
            drag.last_pointer.set(None);
            self.device_panel.sampler_load.header_insertion_line_y = None;
        }
        if let Some(drag) = &self.interaction.active_clip_drag {
            drag.group.borrow_mut().invalidate();
            drag.preview.set(None);
            drag.destination.set(None);
            drag.insertion_line_y.set(None);
            drag.lane_hovered.set(false);
            drag.last_pointer.set(None);
        }
        self.session_grid.clip_drag_preview = None;
        let mut range = self.interaction.time_range_move_gesture.take();
        if let Some(gesture) = &mut range {
            gesture.clear_workspace_preview();
        }
        let next = match self.mode {
            EditorMode::Arrangement => EditorMode::Session,
            EditorMode::Session => EditorMode::Arrangement,
        };
        if sample.is_some()
            || range.is_some()
            || self.interaction.active_clip_drag.is_some()
            || self.session_grid.active_clip_drag.is_some()
            || self.timeline_nav.sections.scene_drag_identity().is_some()
        {
            self.set_mode(next);
        } else {
            self.set_mode_revealing_track(next);
        }
        self.interaction.time_range_move_gesture = range;
        self.browser.active_audio_drag = sample;
        if self.interaction.active_clip_drag.is_some() {
            self.sync_held_clip_move_audition();
        }
    }

    /// Explicit navigation keeps the current track in sight. Search, drag and
    /// other jumps set their own destinations through `set_mode`.
    pub(super) fn set_mode_revealing_track(&mut self, mode: EditorMode) {
        if self.mode != mode {
            self.set_mode(mode);
            self.tracks.layout.pending_reveal_track = self.selected_track;
        }
    }
}
