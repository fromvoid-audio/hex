//! Canonical overlay classification, recording edit-blocking guards, and
//! non-strict overlay dismissal for [`EditorView`].
use super::*;

/// Canonical foreground overlay/popover currently open over the editor workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum ActiveOverlayKind {
    ContextMenu,
    ProjectSearch,
    CommandPalette,
    ExportDialog,
    UndoHistory,
    SilencePreview,
    TrackIoMenu,
    SendMenu,
    ControllerInput,
    ThemeSettings,
    TuningSettings,
    Changelog,
    CpuProfiler,
    IssueReport,
    MissingMedia,
    DevicePicker,
    SourceNaming,
    DeviceInsertConfirmation,
    FocalBrushPicker,
    MarkTypeEditor,
    TrackTagPicker,
    UpdatePreparing,
    ProjectLoading,
}

impl EditorView {
    // The relink panel owns input while the same open request waits for the user.
    pub(super) fn project_loading(&self) -> bool {
        self.persistence.opening_project && self.settings.missing_media.is_none()
    }

    /// Single source of truth for any active modal or popover overlay covering
    /// the workspace, including `self.tracks.io.menu`.
    pub(in crate::editor) fn active_overlay_kind(&self) -> Option<ActiveOverlayKind> {
        if self.project_loading() {
            Some(ActiveOverlayKind::ProjectLoading)
        } else if self.project_search.is_some() {
            Some(ActiveOverlayKind::ProjectSearch)
        } else if self.command_palette.is_some() {
            Some(ActiveOverlayKind::CommandPalette)
        } else if self.export_modal.is_some() {
            Some(ActiveOverlayKind::ExportDialog)
        } else if self.undo_history.is_some() {
            Some(ActiveOverlayKind::UndoHistory)
        } else if self.settings.silence_removal.preview.is_some() {
            Some(ActiveOverlayKind::SilencePreview)
        } else if self.interaction.context_menu.is_some() {
            Some(ActiveOverlayKind::ContextMenu)
        } else if self.tracks.io.menu.is_some() {
            Some(ActiveOverlayKind::TrackIoMenu)
        } else if self.mode == EditorMode::Arrangement
            && self.session_grid.send_menu_track.is_some()
        {
            Some(ActiveOverlayKind::SendMenu)
        } else if self.controller_input_is_open() {
            Some(ActiveOverlayKind::ControllerInput)
        } else if self.settings.theme.open {
            Some(ActiveOverlayKind::ThemeSettings)
        } else if self.settings.tuning.open {
            Some(ActiveOverlayKind::TuningSettings)
        } else if self.settings.changelog.is_open() {
            Some(ActiveOverlayKind::Changelog)
        } else if self.diagnostics.cpu_profiler.is_open() {
            Some(ActiveOverlayKind::CpuProfiler)
        } else if self.settings.issue_report.is_open() {
            Some(ActiveOverlayKind::IssueReport)
        } else if self.settings.missing_media.is_some() {
            Some(ActiveOverlayKind::MissingMedia)
        } else if device_panel::picker_is_open(self) {
            Some(ActiveOverlayKind::DevicePicker)
        } else if device_panel::source_naming(self) {
            Some(ActiveOverlayKind::SourceNaming)
        } else if self.device_panel.insert_confirmation.is_some() {
            Some(ActiveOverlayKind::DeviceInsertConfirmation)
        } else if self.interaction.focal_delete.is_picker_open() {
            Some(ActiveOverlayKind::FocalBrushPicker)
        } else if self.tag_picker_open() {
            Some(ActiveOverlayKind::TrackTagPicker)
        } else if self.is_focal_mark_editor_open() {
            Some(ActiveOverlayKind::MarkTypeEditor)
        } else if self.update_preparing() {
            Some(ActiveOverlayKind::UpdatePreparing)
        } else {
            None
        }
    }

    pub(in crate::editor) fn has_blocking_overlay(&self) -> bool {
        self.active_overlay_kind().is_some()
    }

    /// Single source of truth for whether any active recording (audio, MIDI,
    /// track gain, or native automation) blocks destructive edits, document
    /// replacement, update-save, or device A/B comparison.
    pub(in crate::editor) fn any_recording_blocks_edits(&self) -> bool {
        self.recording.audio.blocks_edits()
            || self.midi_editor.recorder.blocks_edits()
            || self.recording.gain.blocks_edits()
            || self.recording.native_automation.has_deferred_or_busy()
    }

    /// Hard modals that must be resolved before global workspace/panel actions
    /// may open sibling panels, toggle the browser, or steal focus.
    pub(in crate::editor) fn has_strict_blocking_modal(&self) -> bool {
        self.project_loading()
            || self.project_search.is_some()
            || self.command_palette.is_some()
            || self.export_modal.is_some()
            || self.settings.silence_removal.preview.is_some()
            || self.device_panel.insert_confirmation.is_some()
            || self.settings.missing_media.is_some()
            || self.persistence.close_prompt_open
            || self.update_preparing()
    }

    /// Close sibling non-strict overlays before focusing browser search or
    /// opening another non-strict panel so lower z-order panels never steal focus
    /// behind a higher overlay.
    pub(in crate::editor) fn close_non_strict_overlays(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tag_picker_open() {
            self.close_tag_picker(window, cx);
        }
        if self.is_focal_mark_editor_open() {
            self.close_mark_type_editor(window, cx);
        }
        if self.undo_history.is_some() {
            self.close_undo_history(window, cx);
        }
        if self.settings.changelog.is_open() {
            self.close_changelog(window, cx);
        }
        if self.settings.issue_report.is_open() {
            self.close_issue_report(window, cx);
        }
        if self.diagnostics.cpu_profiler.is_open() {
            self.close_cpu_profiler(window, cx);
        }
        if self.settings.tuning.open {
            self.close_tuning(window, cx);
        }
        if self.settings.theme.open {
            self.cancel_theme_settings(window, cx);
        }
        if device_panel::picker_is_open(self) {
            device_panel::close_picker(self, window, cx);
        }
        if device_panel::source_naming(self) {
            device_panel::cancel_source_name(self, window, cx);
        }
        if self.interaction.context_menu.is_some() {
            self.dismiss_context_menu(window, cx);
        }
        if self.controller_input_is_open() {
            self.close_controller_input_menu(window, cx);
        }
        self.cancel_focal_transient();
        if self.session_grid.send_menu_track.take().is_some() {
            device_panel::retire_removed_send_controls(self, cx);
        }
        self.tracks.io.menu = None;
    }

    /// Modal operations retain project selections but must not delete them.
    pub(in crate::editor) fn selection_delete_blocked(&self) -> bool {
        self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.device_panel.preset_dialog_open
            || self.has_blocking_overlay()
    }
}
