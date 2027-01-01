//! Root `Render` implementation for `EditorView`, delegating edit helpers,
//! status bar chrome, pointer/key handlers, and action wiring to sibling submodules.

mod edit_actions;
mod pointer_events;
mod precision;
mod status_bar;
mod timeline_actions;
mod workspace_actions;

pub(super) use pointer_events::{
    SoloShortcut, classify_solo_keystroke, is_reference_audition_keystroke,
    mute_key_blocked_by_context, reference_audition_key_blocked_by_context,
    solo_key_blocked_by_context,
};

#[cfg(all(test, feature = "ui-test-support"))]
pub(super) use status_bar::DISK_OVERLOAD_WIDTH;

use super::EditorView;
use crate::theme;
use gpui::{Context, MouseButton, Window, div, prelude::*, rgb};

impl EditorView {
    pub(super) fn reconcile_device_panel_owner(&mut self, cx: &mut Context<Self>) {
        let initial_hovered_meter = self.surfaces.device_panel.read(cx).state.hovered_meter;
        let mut hovered_meter = initial_hovered_meter;
        super::device_panel::reconcile_owner(self, &mut hovered_meter, cx);
        if hovered_meter != initial_hovered_meter {
            self.surfaces.device_panel.update(cx, |surface, _| {
                surface.state.hovered_meter = hovered_meter;
            });
        }
    }
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !cx.has_active_drag() {
            self.interaction.external_audio_hover = None;
            self.browser.saved_clip = None;
        }
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        self.refresh_sibling_overlay_flag();
        let target_rem = gpui::px(self.settings.ui_scale.active_rem_size_px());
        if window.rem_size() != target_rem {
            window.set_rem_size(target_rem);
        }
        self.audio_pub.playback_subviews.begin_editor_render();
        let frame_timing_start = super::frame_timing::enabled().then(std::time::Instant::now);
        self.wake_poll_if_busy();
        self.reconcile_update_ready(window, cx);
        #[cfg(all(test, feature = "ui-test-support"))]
        let _navigation_timer =
            super::navigation_metrics::Timer::start(super::navigation_metrics::Stage::Editor);
        self.reconcile_momentary_zoom(window);
        self.reconcile_zoom_fit();
        self.sync_hardware_step_context(window);
        self.restore_sampler_parameter_focus(window);
        self.reconcile_project_open(window, cx);
        self.reconcile_format_upgrade_prompt(window, cx);
        self.reconcile_committed_copy_prompt(window, cx);
        self.reconcile_leftover_recovery(window, cx);
        self.reconcile_truncated_import_offer(window, cx);
        self.reconcile_track_resize(window, cx);
        self.reconcile_console_mixer_resize(window, cx);
        self.reconcile_track_reorder(window);
        super::browser_input::restyle(&self.browser.search, cx);
        if let Some(input) = &self.settings.tuning.name {
            super::browser_input::restyle(input, cx);
        }
        self.reconcile_clip_name(window, cx);
        self.reconcile_sections(window, cx);
        self.reconcile_focal_marks(window, cx);
        self.reconcile_arrangement_focus();
        if let Some(state) = &self.state {
            self.timeline_nav.track_hierarchy_indent.reconcile(
                self.project_generation,
                state.revision,
                &state.project,
            );
        }

        self.sync_tuning(cx);
        self.tick_tuning_midi_activity();
        self.reconcile_clip_selection();
        self.reconcile_detail_context();
        self.restore_proposed_plugin_focus(window);
        self.restore_device_confirmation_focus(window, cx);
        self.reconcile_track_name(window, cx);
        self.reconcile_fade_gesture();
        self.reconcile_clip_gain();
        self.reconcile_gain_audition();
        if self.tracks.automation_view.devices.audition_held
            && !self.tracks.automation_view.devices.point_draft_active()
        {
            self.tracks.automation_view.devices.audition_held = false;
            self.service.audition_arrangement_automation(None);
        }
        self.reconcile_replacement(window, cx);
        if self.audio_detail.clip_view_open
            && self.tracks.gain_lane.track.is_some()
            && !self.tracks.automation_view.enabled
        {
            self.cancel_gain_draft(cx);
            self.tracks.gain_lane.track = None;
        }
        if !self.tracks.automation_view.enabled
            && let Some(state) = self.state.as_ref()
            && let Some(track) = self.selected_track
        {
            self.tracks.gain_lane.change_owner(track, &state.project);
        }
        self.timeline_caches.clip_content_cache.reconcile(
            self.project_generation,
            self.state.as_ref(),
            cx,
        );
        self.timeline_caches.track_header_cache.reconcile(
            self.project_generation,
            self.state.as_ref(),
            cx,
        );
        // Resolve against the same completed layout as the pointer hit test,
        // before retiring its lane bounds for the next prepaint.
        let active_theme = theme::ActiveTheme::get(cx);
        let library_preview = self.library_clip_preview(active_theme, window.scale_factor());
        self.timeline_caches.drag_layout_generation =
            self.timeline_caches.drag_layout_generation.wrapping_add(1);
        let detail_plan = self.reconcile_clip_detail_layout(window, cx);
        self.surfaces.sync_detail_plan(detail_plan, cx);
        if detail_plan.open && detail_plan.device_panel_active {
            self.reconcile_device_panel_owner(cx);
        }
        self.reconcile_device_action_menu(window, cx);
        super::device_automation::reconcile_visible_windows(self);
        let workspace = self.render_workspace(window, cx);
        let device_confirmation_active = self.reconcile_device_insert_confirmation(window, cx);
        let update_preparing_focus = self.update_preparing().then(|| {
            let focus = self
                .persistence
                .update_flow
                .focus
                .get_or_insert_with(|| cx.focus_handle())
                .clone();
            if !focus.is_focused(window) {
                focus.focus(window);
            }
            focus
        });
        let key_context = if self.update_preparing() {
            "hex_update_preparing"
        } else if self.interaction.metronome_pattern.is_open() {
            "hex_metronome_pattern hex_text_editing"
        } else if self.midi_editor.groove.panel.is_some() {
            "hex_groove_pool hex_text_editing"
        } else if self.variation.is_some() {
            "hex_variations"
        } else if self.project_search.is_some() {
            "hex_project_search hex_text_editing"
        } else if self.command_palette.is_some() {
            "hex_command_palette hex_text_editing"
        } else if self.export_modal.is_some() {
            "hex_export_dialog"
        } else if self.undo_history.is_some() {
            "hex_undo_history"
        } else if self.settings.silence_removal.preview.is_some() {
            "hex_silence_preview"
        } else if device_confirmation_active {
            "hex_device_confirmation"
        } else if super::device_panel::picker_is_open(self) {
            "hex_device_picker_root"
        } else if self.settings.missing_media.is_some() {
            "hex_missing_media"
        } else if self.settings.changelog.is_open() {
            "hex_changelog"
        } else if self.settings.issue_report.is_open() {
            "hex_issue_report"
        } else if self.tracks.name.is_editing() {
            "hex_track_name hex_text_editing"
        } else if self.interaction.clip_name_edit.is_some()
            || self.timeline_nav.sections.naming()
            || self.timeline_nav.locators.naming()
        {
            "hex_clip_name hex_text_editing"
        } else if self.browser_inline_text_focused(window, cx) {
            "hex_browser_inline_edit hex_text_editing"
        } else if self.settings.tuning.open {
            "hex_tuning"
        } else if self.diagnostics.cpu_profiler.is_open() {
            "hex_cpu_profiler"
        } else if self.settings.theme.open {
            "hex_theme_settings"
        } else if self.tag_picker_open() {
            "hex_track_tags hex_text_editing"
        } else if self.is_focal_mark_editor_open() {
            "hex_mark_editor"
        } else if self.controller_input_is_open() {
            "hex_controller_input"
        } else if self.interaction.context_menu.is_some() {
            "hex_context_menu"
        } else if self.tracks.io.menu.is_some_and(|menu| {
            menu.generation == self.project_generation
                && (self.mode != super::EditorMode::Session
                    || self.surfaces.timeline.read(cx).state.mixer_show_io)
                && self
                    .state
                    .as_ref()
                    .is_some_and(|state| state.project.track(menu.track).is_some())
        }) {
            "hex_track_io_menu"
        } else if self.mode == super::EditorMode::Arrangement
            && self.session_grid.send_menu_track.is_some()
        {
            "hex_send_menu"
        } else if self.project_tempo_editing(cx) {
            "hex_project_tempo_editor hex_text_editing"
        } else if self.gain_numeric_editing(cx) || self.clip_numeric_editing(cx) {
            "hex_gain_numeric_editor"
        } else if self.mode == super::EditorMode::Arrangement
            && self.tracks.automation_view.enabled
            && self.focus.is_focused(window)
        {
            "hex_editor hex_arrangement_automation"
        } else if self.mode == super::EditorMode::Arrangement
            && self.tracks.automation_view.enabled
            && self.track_header_focused(window)
        {
            "hex_editor hex_automation_track_header"
        } else {
            self.browser_key_context(window, cx)
        };
        let mut key_context = gpui::KeyContext::parse(key_context).unwrap_or_default();
        if key_context.contains("hex_editor")
            && self.mode == super::EditorMode::Arrangement
            && self.focus.is_focused(window)
            && self.selected().is_some()
        {
            key_context.add("hex_arrangement_clip_selection");
        }
        if !self.update_preparing() {
            if self.has_arrangement_sections()
                && !self.midi_editor.focus.is_focused(window)
                && !self.audio_detail.focus.is_focused(window)
            {
                key_context.add("hex_arrangement_sections");
            }
            if self.interaction.focal_delete.is_picker_open() {
                key_context.add("hex_mark_menu");
            }
        }
        let root = div()
            // Pointer presses leave the idle poll cadence before any handler runs.
            .capture_any_mouse_down(cx.listener(|view, _, _, _| view.wake_poll()))
            // The keymap drops the hardware-repeat flag. Only physical
            // presses may toggle a mark or start a sample import.
            .when(key_context.contains("hex_browser"), |root| {
                root.on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                    let key = &event.keystroke;
                    if view.browser_rating_key(event, window, cx)
                        || view.browser_copy_key(event, window, cx)
                    {
                        cx.stop_propagation();
                        return;
                    }
                    if key.key == "c" && !key.modifiers.modified() {
                        if !event.is_held {
                            view.mark_browser_sample(true, window, cx);
                        }
                        cx.stop_propagation();
                    } else if key.key == "v"
                        && !key.modifiers.modified()
                        && view.marked_browser_sample_focused(window)
                    {
                        if !event.is_held && view.paste_in_place(window, cx) {
                            cx.notify();
                        }
                        cx.stop_propagation();
                    }
                }))
                .on_key_down(|event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "enter" && !event.keystroke.modifiers.modified() {
                        if !event.is_held
                            && let Some(focus) = window.focused(cx)
                        {
                            focus.dispatch_action(&super::BrowserActivate, window, cx);
                        }
                        cx.stop_propagation();
                    }
                })
            })
            .when(crate::diagnostics::actions_enabled(cx), |root| {
                root.capture_any_mouse_down(|event, _, cx| {
                    crate::diagnostics::record_pointer(
                        cx,
                        "pointer_down",
                        event.button,
                        event.position,
                        event.modifiers,
                    )
                })
                .capture_any_mouse_up(|event, _, cx| {
                    crate::diagnostics::record_pointer(
                        cx,
                        "pointer_up",
                        event.button,
                        event.position,
                        event.modifiers,
                    )
                })
            })
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(active_theme.color(theme::PaletteRole::Background)))
            .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
            .font_family(theme::FONT_FAMILY)
            .child(self.fade_pointer_events(cx))
            .child(self.project_spectrum_pointer_events(cx))
            .child(self.clip_detail_pointer_events(cx))
            .child(self.console_mixer_pointer_events(cx))
            .track_focus(&self.focus)
            .key_context(key_context);
        let root = Self::attach_root_pointer_and_key_handlers(root, cx);
        let root = Self::attach_workspace_actions(root, cx);
        let root = Self::attach_timeline_actions(root, cx);
        let root = root
            .children([self.surfaces.transport.clone()])
            .child(workspace)
            .child(self.status_bar(cx))
            .children(self.transition_control(cx))
            .children(self.comparison_control(cx))
            .children(self.import_progress_panel(cx))
            .children(self.return_send_menu_overlay(window, cx))
            .children(self.track_io_menu_overlay(window, cx))
            .children(self.floating_browser_audio_drag_ghost(active_theme, window.scale_factor()))
            .children(library_preview)
            .children(self.floating_clip_drag_ghost(active_theme, window.scale_factor()))
            .children(self.precision_label(window, cx))
            .children(self.context_menu_overlay(window, cx))
            .children(self.focal_mark_menu_overlay(window, cx))
            .children(self.focal_mark_editor_overlay(cx))
            .children(self.tag_picker_overlay(cx))
            .children(self.controller_input_overlay(cx))
            .children(super::theme_settings::overlay(self, cx))
            .children(self.tuning_overlay(cx))
            .children(self.changelog_overlay(cx))
            .children(self.cpu_profiler_overlay(cx))
            .children(self.issue_report_overlay(cx))
            .children(self.missing_media_overlay(window, cx))
            .children({
                let picker = super::device_panel::picker_overlay(self, window, cx);
                // VST editors float in separate processes, above every in-window layer.
                window.set_modal_panel_level(
                    picker.is_some()
                        || device_confirmation_active
                        || self.project_search.is_some()
                        || self.command_palette.is_some()
                        || self.midi_editor.groove.panel.is_some()
                        || self.interaction.metronome_pattern.is_open()
                        || self.export_modal.is_some()
                        || self.settings.silence_removal.preview.is_some(),
                );
                picker
            })
            .children(super::device_panel::curve_overlay(self, window, cx))
            .children(self.project_search_overlay(cx))
            .children(self.command_palette_overlay(cx))
            .children(self.export_dialog_overlay(cx))
            .children(self.undo_history_overlay(cx))
            .children(self.silence_preview_overlay(window, cx))
            .children(self.variation_overlay(window, cx))
            .children(self.metronome_pattern_overlay(window, cx))
            .children(self.groove_pool_overlay(window, cx))
            .children(self.device_insert_confirmation_overlay(window, cx))
            .when(self.project_loading(), |root| {
                let detail = self.persistence.open_progress.map_or_else(
                    || "editing paused".into(),
                    super::dialogs::project_open_detail,
                );
                root.child(
                    div()
                        .modal_mouse()
                        .debug_selector(|| "project-loading".into())
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(active_theme.modal_backdrop())
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_2()
                                .px_6()
                                .py_4()
                                .rounded_md()
                                .border_1()
                                .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                                .bg(rgb(active_theme.color(theme::PaletteRole::Raised)))
                                .child(theme::text("loading project"))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(
                                            active_theme.color(theme::PaletteRole::Muted)
                                        ))
                                        .child(theme::text(detail)),
                                ),
                        ),
                )
            })
            .when_some(update_preparing_focus, |root, update_focus| {
                root.child(
                    div()
                        .modal_mouse()
                        .id("update-preparing-overlay")
                        .track_focus(&update_focus)
                        .key_context("hex_update_preparing")
                        .on_key_down(|_, _, cx| cx.stop_propagation())
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(rgb(active_theme.color(theme::PaletteRole::Background)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(theme::text("preparing update"))
                                .child(
                                    div()
                                        .id("cancel-update-preparation")
                                        .cursor_pointer()
                                        .child(theme::text("cancel"))
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.cancel_requested_update(cx);
                                            view.focus.focus(window);
                                        })),
                                ),
                        ),
                )
            });
        super::frame_timing::wrap(root, frame_timing_start)
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext};

    #[gpui::test]
    fn project_loading_blocks_editor_until_escape(cx: &mut TestAppContext) {
        let (handle, entity, _keep_alive) = crate::editor::gain_lane::tests::native::window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let control = visual.debug_bounds("gain-point-value-value").unwrap();
        entity.update(&mut visual, |view, cx| {
            view.browser.open = false;
            view.persistence.opening_project = true;
            view.pending_requests
                .push_back(crate::editor::Request::Open("test.hex".into()));
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("project-loading").is_some());
        visual.simulate_mouse_down(control.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(control.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_keystrokes("secondary-f secondary-,");
        visual.run_until_parked();
        entity.update(&mut visual, |view, cx| {
            assert!(!view.gain_numeric_editing(cx));
            assert!(!view.browser.open);
            assert!(!view.settings.theme.open);
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        assert!(visual.debug_bounds("project-loading").is_none());
        entity.update(&mut visual, |view, _| {
            assert_eq!(view.status, "project open cancelled");
        });
    }

    #[gpui::test]
    fn redo_cancels_gain_draft_without_submitting_history(cx: &mut TestAppContext) {
        let (handle, entity, _) = crate::editor::gain_lane::tests::native::window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let bounds = visual.debug_bounds("gain-point-value-value").unwrap();
        visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_keystrokes("secondary-a");
        visual.simulate_input("invalid");
        visual.run_until_parked();
        visual.simulate_keystrokes("secondary-shift-z");
        visual.run_until_parked();
        entity.update(&mut visual, |view, cx| {
            assert!(view.tracks.gain_lane.draft.is_none());
            assert!(!view.gain_numeric_editing(cx));
            assert_eq!(view.worker_requests_pending, 0);
        });
    }

    #[gpui::test]
    fn update_preparing_and_non_strict_modal_isolation(cx: &mut TestAppContext) {
        let (handle, entity, _keep_alive) = crate::editor::gain_lane::tests::native::window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();

        // H13: update-preparing-overlay isolates editor and global shortcuts.
        entity.update(&mut visual, |view, cx| {
            view.browser.open = false;
            view.set_test_update_preparing();
            cx.notify();
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("t");
        visual.simulate_keystrokes("secondary-,");
        visual.simulate_keystrokes("secondary-f");
        visual.run_until_parked();
        entity.update(&mut visual, |view, cx| {
            assert!(view.update_preparing());
            assert_eq!(view.worker_requests_pending, 0);
            assert!(!view.settings.theme.open);
            assert!(!view.browser.open);
            view.cancel_requested_update(cx);
        });
        visual.run_until_parked();

        // M16: cmd-f closes cpu_profiler, and cmd-, closes changelog when opening settings.
        entity.update_in(&mut visual, |view, window, cx| {
            view.open_cpu_profiler(window, cx);
            assert!(view.diagnostics.cpu_profiler.is_open());
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("secondary-f");
        visual.run_until_parked();
        entity.update_in(&mut visual, |view, window, cx| {
            assert!(!view.diagnostics.cpu_profiler.is_open());
            view.open_changelog(window, cx);
            assert!(view.settings.changelog.is_open());
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("secondary-,");
        visual.run_until_parked();
        entity.update(&mut visual, |view, _| {
            assert!(!view.settings.changelog.is_open());
            assert!(view.settings.theme.open);
        });

        // M17: focal_mark_menu_overlay triggers has_foreground_overlay().
        entity.update_in(&mut visual, |view, window, cx| {
            view.cancel_theme_settings(window, cx);
            assert!(!view.has_foreground_overlay());
            view.interaction.focal_delete.key_hold =
                Some(crate::editor::focal_points::FocalKeyHold {
                    anchor: gpui::point(gpui::px(0.0), gpui::px(0.0)),
                    picker_open: true,
                    highlighted: 0,
                    committed: false,
                    generation: 1,
                    _hold_task: None,
                });
            assert!(view.has_foreground_overlay());
        });
    }
}
