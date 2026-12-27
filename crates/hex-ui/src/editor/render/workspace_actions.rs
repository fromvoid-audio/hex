//! Root action handlers for browser, naming, settings, transport, MIDI mode, and project lifecycle.

use super::super::{
    CancelDragOrStop, CloseWindow, CollectSamples, EditorView, ImportAudio, NewProject,
    NewStreamingProject, OpenAutomationRecovery, OpenProject, OpenRecentProject,
    OpenRelinkedProject, OpenStreamingProject, QuantizeArrangementClip, QuantizeMidiNotes,
    RecoverKeptSession, RecoverPreviousSave, RecoverSavedProject, RecoverUntitledProject, Redo,
    ResetDefaultTemplate, SaveAsDefaultTemplate, SaveAsProject, SaveProject, SelectAllMidiNotes,
    Stop, ToggleMetronome, ToggleMidiDrawMode, TogglePlay, ToggleRecord, Undo,
};
use crate::diagnostics::ActionTraceContext as _;
use gpui::{Context, prelude::*};
use hex_session::service::Request as SessionRequest;

impl EditorView {
    pub(super) fn attach_workspace_actions(root: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        root.on_action(
            cx.trace(|_, _: &super::super::ToggleFullscreen, window, _| {
                window.toggle_fullscreen();
            }),
        )
        .capture_action(
            cx.trace(|view, _: &super::super::SearchProject, window, cx| {
                view.open_project_search(window, cx);
                cx.stop_propagation();
            }),
        )
        .capture_action(
            cx.trace(|view, _: &super::super::OpenCommandPalette, window, cx| {
                view.open_command_palette(window, cx);
                cx.stop_propagation();
            }),
        )
        .capture_action(
            cx.trace(|view, _: &super::super::ToggleUndoHistory, window, cx| {
                view.toggle_undo_history(window, cx);
                cx.stop_propagation();
            }),
        )
        .capture_action(
            cx.trace(|view, _: &super::super::SearchBrowser, window, cx| {
                if view.has_strict_blocking_modal() {
                    cx.stop_propagation();
                    return;
                }
                view.search_browser(window, cx);
                cx.stop_propagation();
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::OpenDeviceChain, window, cx| {
                if !view.has_blocking_overlay() {
                    view.open_device_chain(window, cx);
                }
            }),
        )
        .capture_action(
            cx.trace(|view, _: &super::super::ApplyClipFades, window, cx| {
                if !view.has_blocking_overlay() {
                    view.apply_clip_fades(window, cx);
                    cx.notify();
                }
                cx.stop_propagation();
            }),
        )
        .capture_action(
            cx.trace(|view, _: &super::super::CreateSelectionFades, window, cx| {
                if view.has_blocking_overlay() {
                    cx.stop_propagation();
                    return;
                }
                view.create_selection_fades(window, cx);
                cx.notify();
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::SelectPreviousReturn, window, cx| {
                view.select_adjacent_console_return(false, window, cx);
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::SelectNextReturn, window, cx| {
                view.select_adjacent_console_return(true, window, cx);
            }),
        )
        .on_action(cx.trace(|view, _: &super::super::RenameTrack, window, cx| {
            view.begin_track_name(window, cx);
        }))
        .on_action(
            cx.trace(|view, _: &super::super::CommitTrackName, window, cx| {
                view.finish_track_name(true, window, cx);
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::CancelTrackName, window, cx| {
                view.finish_track_name(false, window, cx);
            }),
        )
        .on_action(cx.trace(|view, _: &super::super::RenameClip, window, cx| {
            if !view.rename_selected_locator(window, cx)
                && !view.section_name_begin(window, cx)
                && !view.track_header_focused(window)
            {
                view.begin_clip_name(window, cx);
            }
        }))
        .on_action(
            cx.trace(|view, _: &super::super::CommitClipName, window, cx| {
                if !view.finish_locator_name(true, window, cx)
                    && !view.section_name_finish(true, window, cx)
                {
                    view.finish_clip_name(true, window, cx);
                }
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::CancelClipName, window, cx| {
                if !view.finish_locator_name(false, window, cx)
                    && !view.section_name_finish(false, window, cx)
                {
                    view.finish_clip_name(false, window, cx);
                }
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::ToggleTrackPerformance, _, cx| {
                view.toggle_track_performance();
                cx.notify();
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::ToggleTrackLatency, _, cx| {
                view.diagnostics.show_track_latency = !view.diagnostics.show_track_latency;
                cx.notify();
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::ToggleBrowser, window, cx| {
                if view.has_blocking_overlay() {
                    return;
                }
                view.toggle_browser(window, cx);
            }),
        )
        .on_action(cx.trace(
            |view, _: &super::super::changelog::OpenChangelog, window, cx| {
                if view.has_strict_blocking_modal() {
                    return;
                }
                view.open_changelog(window, cx);
            },
        ))
        .on_action(cx.trace(
            |view, _: &super::super::changelog::CloseChangelog, window, cx| {
                view.close_changelog(window, cx);
            },
        ))
        .on_action(cx.trace(
            |view, _: &super::super::cpu_profiler::CloseCpuProfiler, window, cx| {
                view.close_cpu_profiler(window, cx);
            },
        ))
        .on_action(cx.trace(
            |view, _: &super::super::issue_report::OpenIssueReport, window, cx| {
                if view.has_strict_blocking_modal() {
                    return;
                }
                view.open_issue_report(window, cx);
            },
        ))
        .on_action(cx.trace(
            |view, _: &super::super::issue_report::CloseIssueReport, window, cx| {
                view.close_issue_report(window, cx);
            },
        ))
        .on_action(cx.trace(
            |view, _: &super::super::issue_report::SubmitIssueReport, _, cx| {
                view.submit_issue_report(cx);
            },
        ))
        .on_action(cx.trace(|view, _: &super::super::OpenTuning, window, cx| {
            if view.has_strict_blocking_modal() {
                return;
            }
            view.open_tuning(window, cx);
        }))
        .on_action(cx.trace(|view, _: &super::super::CloseTuning, window, cx| {
            view.close_tuning(window, cx);
        }))
        .on_action(
            cx.trace(|view, _: &super::super::CommitTuningName, window, cx| {
                view.commit_tuning_name(window, cx);
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::CancelTuningName, window, cx| {
                view.cancel_tuning_name(window, cx);
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::OpenSettings, window, cx| {
                if view.has_strict_blocking_modal() {
                    return;
                }
                view.open_theme_settings(window, cx);
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::BrowserPrevious, window, cx| {
                view.browser_previous(window, cx);
            }),
        )
        .on_action(cx.trace(|view, _: &super::super::BrowserNext, window, cx| {
            view.browser_next(window, cx);
        }))
        .on_action(
            cx.trace(|view, _: &super::super::BrowserRandomSample, window, cx| {
                view.browser_random_sample(window, cx);
            }),
        )
        .on_action(cx.trace(
            |view, _: &super::super::BrowserRandomSampleInContext, window, cx| {
                view.browser_random_sample_in_context(window, cx);
            },
        ))
        .on_action(cx.trace(
            |view, _: &super::super::BrowserPreviewSelected, window, cx| {
                view.browser_preview_selected(window, cx);
            },
        ))
        .on_action(cx.trace(
            |view, _: &super::super::BrowserCollapseFolder, window, cx| {
                view.browser_collapse_folder(window, cx);
            },
        ))
        .on_action(
            cx.trace(|view, _: &super::super::BrowserActivate, window, cx| {
                view.browser_activate(window, cx);
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::BrowserEscape, window, cx| {
                if view.cancel_trim_gesture(cx)
                    | view.cancel_track_resize(cx)
                    | view.cancel_track_reorder()
                    | view.cancel_locked_play_start_drag()
                    | view.cancel_held_console_clip_drag()
                {
                    cx.stop_active_drag(window);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if view.cancel_active_browser_audio_drag() {
                    cx.stop_active_drag(window);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if view.interaction.active_fade_drag.take().is_some() {
                    cx.stop_propagation();
                    cx.notify();
                } else if view.device_panel.active_native_drag.is_some() {
                    cx.stop_active_drag(window);
                    view.cancel_active_native_device_drag();
                    cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
                    cx.stop_propagation();
                    cx.notify();
                } else {
                    view.browser_escape(window, cx);
                }
            }),
        )
        .on_action(cx.trace(
            |view, action: &super::super::ThemeSettingsEscape, window, cx| {
                super::super::theme_settings::handle_escape_action(view, action, window, cx);
            },
        ))
        .capture_action(
            cx.trace(|view, _: &hex_widgets::NumericEscape, window, cx| {
                if view.settings.theme.open {
                    if !view.has_active_settings_numeric_control(cx) {
                        view.cancel_theme_settings(window, cx);
                        cx.stop_propagation();
                    }
                } else if view.cancel_gain_draft(cx) {
                    view.focus.focus(window);
                    cx.stop_propagation();
                    cx.notify();
                }
            }),
        )
        .on_action(
            cx.trace(|view, _: &hex_widgets::NumericEscape, window, cx| {
                // Reached only when the focused NumericControl was idle and propagated Escape.
                if view.settings.theme.open {
                    view.cancel_theme_settings(window, cx);
                    cx.stop_propagation();
                } else if view.settings.tuning.open {
                    view.close_tuning(window, cx);
                    cx.stop_propagation();
                } else {
                    view.handle_cancel_drag_or_stop(window, cx);
                }
            }),
        )
        .on_action(cx.trace(|view, _: &TogglePlay, window, cx| {
            view.toggle_play_with_clip_cursor(view.focused_clip_editor_play_start(window));
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &ToggleRecord, _, cx| {
            if !view.has_blocking_overlay() {
                view.toggle_normal_record();
                cx.notify();
            }
        }))
        .on_action(cx.trace(|view, _: &CloseWindow, window, cx| {
            if view.request_window_close(window, cx) {
                window.remove_window();
            }
        }))
        .on_action(cx.trace(|view, _: &ToggleMetronome, _, cx| {
            view.toggle_metronome();
            cx.notify();
        }))
        .on_action(cx.trace(|view, stop: &Stop, window, cx| {
            cx.stop_active_drag(window);
            view.interaction.pointer_down = None;
            view.retire_active_clip_drag();
            view.cancel_active_browser_audio_drag();
            view.cancel_active_native_device_drag();
            view.cancel_arrangement_pan();
            view.cancel_track_reorder();
            view.device_panel.navigation.cancel();
            view.cancel_modulation_target_drag();
            if stop.return_to_beginning {
                view.stop_at_beginning();
            } else {
                view.stop_from_transport();
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &CancelDragOrStop, window, cx| {
            view.handle_cancel_drag_or_stop(window, cx);
        }))
        .on_action(cx.trace(|view, _: &SelectAllMidiNotes, _, cx| {
            view.select_all_midi_notes();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &QuantizeArrangementClip, window, cx| {
            if view.focus.is_focused(window) && view.mode == super::super::EditorMode::Arrangement {
                view.quantize_arrangement_clip();
                cx.notify();
            } else {
                cx.propagate();
            }
        }))
        .on_action(cx.trace(|view, _: &QuantizeMidiNotes, window, cx| {
            if view.midi_editor.focus.is_focused(window) {
                view.quantize_midi_notes();
                cx.notify();
            } else {
                cx.propagate();
            }
        }))
        .on_action(cx.trace(|view, _: &ToggleMidiDrawMode, _, cx| {
            view.midi_editor.draw_mode = !view.midi_editor.draw_mode;
            view.cancel_midi_note_gesture();
            view.midi_editor.group_gesture = None;
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &ImportAudio, _, cx| view.import_dialog(cx)))
        .on_action(cx.trace(|view, _: &NewProject, window, cx| {
            view.new_project(hex_session::DocumentAudioMode::Resident, window, cx);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &NewStreamingProject, window, cx| {
            view.new_project(
                hex_session::DocumentAudioMode::VerifiedStreaming,
                window,
                cx,
            );
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &OpenProject, window, cx| {
            view.open_dialog(hex_session::DocumentAudioMode::Resident, window, cx)
        }))
        .on_action(cx.trace(|view, _: &OpenStreamingProject, window, cx| {
            view.open_dialog(
                hex_session::DocumentAudioMode::VerifiedStreaming,
                window,
                cx,
            )
        }))
        .on_action(cx.trace(|view, _: &OpenRelinkedProject, window, cx| {
            view.project_recovery_dialog(
                super::super::project_recovery::OpenKind::Relink,
                window,
                cx,
            )
        }))
        .on_action(cx.trace(|view, _: &RecoverUntitledProject, window, cx| {
            view.project_recovery_dialog(
                super::super::project_recovery::OpenKind::Untitled,
                window,
                cx,
            )
        }))
        .on_action(cx.trace(|view, _: &RecoverSavedProject, window, cx| {
            view.project_recovery_dialog(
                super::super::project_recovery::OpenKind::SavedEdits,
                window,
                cx,
            )
        }))
        .on_action(cx.trace(|view, _: &OpenAutomationRecovery, _, cx| {
            view.open_automation_recovery_file(cx)
        }))
        .on_action(cx.trace(|view, _: &RecoverKeptSession, window, cx| {
            view.project_recovery_dialog(super::super::project_recovery::OpenKind::Kept, window, cx)
        }))
        .on_action(cx.trace(|view, _: &RecoverPreviousSave, window, cx| {
            view.project_recovery_dialog(
                super::super::project_recovery::OpenKind::PreviousSave,
                window,
                cx,
            )
        }))
        .on_action(cx.trace(|view, action: &OpenRecentProject, _, cx| {
            if super::super::device_panel::finalize_controls(view, cx) {
                view.open_recent_project(action);
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &SaveProject, _, cx| {
            view.save_project(cx);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &CollectSamples, _, cx| {
            view.collect_samples(cx);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &SaveAsProject, _, cx| {
            view.save_as_dialog(cx);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &SaveAsDefaultTemplate, _, cx| {
            view.save_as_default_template(cx);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &ResetDefaultTemplate, _, cx| {
            view.reset_default_template(cx);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &Undo, _, cx| {
            view.history_action(SessionRequest::Undo, cx);
        }))
        .on_action(cx.trace(|view, _: &Redo, _, cx| {
            view.history_action(SessionRequest::Redo, cx);
        }))
    }

    fn handle_cancel_drag_or_stop(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if self.timeline_nav.locators.cancel_review_gesture()
            || self.cancel_focal_for_escape(window, cx)
        {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.cancel_modulation_target_drag() {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.device_panel.pending_plugin_effect.is_some() {
            self.cancel_plugin_effect();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.cancel_eq_creation() {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.cancel_project_open() {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.cancel_bounce() {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        self.cancel_duplicate_chain();
        let send_menu_closed = self.session_grid.send_menu_track.take().is_some();
        if send_menu_closed {
            super::super::device_panel::retire_removed_send_controls(self, cx);
        }
        let track_io_closed = self.tracks.io.clear_menu();
        if super::super::device_panel::cancel_sampler_boundary(self)
            | self.cancel_clip_curve_drag()
            | self.cancel_audio_loop_gesture()
            | self.cancel_loop_rail_gesture()
            | self.clear_scope_selection()
            | self.cancel_locked_play_start_drag()
            | self.timeline_nav.locators.cancel_drag()
            | self.project_spectrum_splitter_event(
                hex_widgets::SplitterEvent::Cancel(hex_widgets::SplitterCancel::Escape),
                window,
                cx,
            )
            | self.clip_detail_splitter_event(
                hex_widgets::SplitterEvent::Cancel(hex_widgets::SplitterCancel::Escape),
                window,
                cx,
            )
            | self.console_mixer_splitter_event(
                hex_widgets::SplitterEvent::Cancel(hex_widgets::SplitterCancel::Escape),
                window,
                cx,
            )
            | self.device_panel.out_section.cancel_resize()
            | self.cancel_trim_gesture(cx)
            | self.cancel_track_resize(cx)
            | self.cancel_track_reorder()
            | track_io_closed
            | send_menu_closed
        {
            if track_io_closed {
                self.focus.focus(window);
            }
            cx.stop_active_drag(window);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.cancel_held_console_clip_drag() {
            cx.stop_active_drag(window);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.cancel_active_browser_audio_drag() {
            cx.stop_active_drag(window);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.interaction.active_fade_drag.take().is_some() {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.cancel_audio_batch(cx) {
            cx.stop_propagation();
            return;
        }
        self.cancel_scrub();
        let gain_canceled = self.cancel_gain_draft(cx);
        if self.midi_editor.focus.is_focused(window) {
            self.cancel_midi_audition();
        }
        let midi_canceled = self.cancel_midi_note_gesture();
        let time_selection_canceled = self.cancel_time_selection_gesture()
            | self.cancel_clip_paint()
            | self.cancel_section_pointer();
        let selection_cleared = if !midi_canceled && self.midi_editor.focus.is_focused(window) {
            self.midi_editor.selection.clear() | self.clear_midi_time_selection()
        } else {
            false
        };
        let drag_stopped = cx.stop_active_drag(window);
        let device_drag_stopped = self.cancel_active_native_device_drag();
        let pan_canceled = self.cancel_arrangement_pan() | self.device_panel.navigation.cancel();
        let merge_hold_canceled = self.cancel_merge_bounce_hold(false);
        if drag_stopped {
            self.retire_active_clip_drag();
        }
        if !gain_canceled
            && !midi_canceled
            && !selection_cleared
            && !time_selection_canceled
            && !drag_stopped
            && !device_drag_stopped
            && !pan_canceled
            && !merge_hold_canceled
            && !self.exit_comparison()
            && !self.exit_transition()
            && !self.cancel_refused_parameter_preview()
        {
            self.stop_from_escape();
        }
        cx.notify();
    }
}
