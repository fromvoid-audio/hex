mod committed_copy;
use super::EditorView;
use crate::theme;
pub(super) use committed_copy::CommittedCopy;
use gpui::{AppContext, Context, PromptButton, PromptLevel, Window};
use hex_session::service::{BuildTarget, Request};
use std::path::{Path, PathBuf};

#[cfg(all(test, feature = "ui-test-support"))]
mod ui_tests;

/// A format overwrite decision belongs to one selected document. It grants no
/// permission to replace a different project or bypass the worker's file token.
pub(super) struct FormatUpgradeIntent {
    generation: u64,
    path: PathBuf,
}

fn upgraded_project_name(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("untitled");
    format!("{stem}-upgraded.hex")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SaveAdmission {
    Current,
    ChoosePath,
    AlreadySaving,
    Reject(&'static str),
}

fn save_admission(
    has_document: bool,
    saving: bool,
    dialog_open: bool,
    editor_blocked: bool,
) -> SaveAdmission {
    if editor_blocked {
        SaveAdmission::Reject("finish the current dialog before saving")
    } else if saving {
        SaveAdmission::AlreadySaving
    } else if dialog_open {
        SaveAdmission::Reject("save dialog already open")
    } else if has_document {
        SaveAdmission::Current
    } else {
        SaveAdmission::ChoosePath
    }
}

/// Final Save As target, or a display message. Storage owns the filename
/// limit for the recovery files it keeps beside the project; its message
/// marks the chosen name verbatim.
fn prepare_save_path(mut path: PathBuf) -> Result<PathBuf, String> {
    if path.extension().is_none() {
        path.set_extension("hex");
    }
    if path.as_os_str().len() > hex_session::service::project_name::MAX_PROJECT_PATH_BYTES {
        return Err("project path exceeds the 4096-byte limit".into());
    }
    hex_session::service::project_name::check(&path).map_err(|error| error.to_string())?;
    Ok(path)
}

enum SavePicker {
    Collect,
    Version,
    SaveAs,
    Copy(committed_copy::Intent),
}

impl EditorView {
    fn build_target(&self, chosen: Option<PathBuf>) -> BuildTarget {
        BuildTarget {
            chosen,
            include_bpm: self.include_project_bpm(),
        }
    }

    pub(super) fn save_project(&mut self, cx: &mut Context<Self>) {
        if self.offer_committed_copy() {
            cx.notify();
            return;
        }
        if !super::device_panel::finalize_controls(self, cx) {
            return;
        }
        if self.state.is_none() {
            self.error = Some("project is still loading".into());
            return;
        }
        match self.save_admission() {
            SaveAdmission::Current if self.persistence.document_format_upgrade_required => {
                self.queue_save_confirmation();
                cx.notify();
            }
            SaveAdmission::Current => {
                if self.submit_project_save(Request::SaveVersion(self.build_target(None))) {
                    self.persistence.saving_project = true;
                    self.status = "saving project".into();
                    self.error = None;
                }
            }
            SaveAdmission::ChoosePath => self.choose_save_path(SavePicker::Version, cx),
            SaveAdmission::AlreadySaving => {
                self.status = "saving project".into();
            }
            SaveAdmission::Reject(message) => self.error = Some(message.into()),
        }
    }

    pub(super) fn collect_samples(&mut self, cx: &mut Context<Self>) {
        if !super::device_panel::finalize_controls(self, cx) {
            return;
        }
        if self.state.is_none() {
            self.error = Some("project is still loading".into());
            return;
        }
        match self.save_admission() {
            SaveAdmission::Current => self.start_collection(None),
            SaveAdmission::ChoosePath => self.choose_save_path(SavePicker::Collect, cx),
            SaveAdmission::AlreadySaving => self.status = "saving project".into(),
            SaveAdmission::Reject(message) => self.error = Some(message.into()),
        }
    }

    fn start_collection(&mut self, path: Option<PathBuf>) {
        if self.submit_project_save(Request::CollectSamples(self.build_target(path))) {
            self.persistence.saving_project = true;
            self.status = "collecting samples".into();
            self.error = None;
        }
    }

    fn default_template_dialog_blocked(&self) -> bool {
        self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.saving_project
            || self.persistence.save_dialog_open
            || self.persistence.project_open.busy()
            || self.persistence.pending_open_path.is_some()
    }

    pub(super) fn save_as_default_template(&mut self, cx: &mut Context<Self>) {
        if !super::device_panel::finalize_controls(self, cx) {
            return;
        }
        if self.state.is_none() {
            self.error = Some("project is still loading".into());
            return;
        }
        if self.default_template_dialog_blocked() {
            self.error =
                Some("finish the current dialog before saving the default template".into());
            return;
        }
        if self.any_recording_blocks_edits() {
            self.error = Some("finish recording before saving the default template".into());
            return;
        }
        if self.enqueue_device_barrier(Request::SaveDefaultTemplate) {
            self.status = "saving default template".into();
            self.error = None;
        }
    }

    pub(super) fn reset_default_template(&mut self, cx: &mut Context<Self>) {
        if !super::device_panel::finalize_controls(self, cx) {
            return;
        }
        if self.default_template_dialog_blocked() {
            self.error =
                Some("finish the current dialog before resetting the default template".into());
            return;
        }
        if self.any_recording_blocks_edits() {
            self.error = Some("finish recording before resetting the default template".into());
            return;
        }
        if self.enqueue(Request::ResetDefaultTemplate) {
            self.status = "resetting default template".into();
            self.error = None;
        }
    }

    pub(super) fn queue_save_confirmation(&mut self) {
        if let Some(path) = self
            .state
            .as_ref()
            .and_then(|state| state.document_path.clone())
        {
            self.persistence.save_dialog_open = true;
            self.persistence.document_format_upgrade_required = true;
            self.persistence.format_upgrade_prompt = Some(FormatUpgradeIntent {
                generation: self.project_generation,
                path,
            });
        }
    }

    pub(super) fn reconcile_format_upgrade_prompt(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(intent) = self.persistence.format_upgrade_prompt.take() else {
            return;
        };
        cx.defer_in(window, move |view, window, cx| {
            view.show_format_upgrade_prompt(intent, window, cx);
        });
    }

    fn show_format_upgrade_prompt(
        &mut self,
        intent: FormatUpgradeIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.project_generation != intent.generation
            || self
                .state
                .as_ref()
                .and_then(|state| state.document_path.as_ref())
                != Some(&intent.path)
        {
            self.persistence.save_dialog_open = false;
            self.cancel_open_after_save();
            self.cancel_inactive_close_save(cx);
            self.error = Some("project changed · format upgrade cancelled".into());
            cx.notify();
            return;
        }
        let title = theme::text("save for newer hex versions?");
        let detail = theme::text(
            "older hex versions may not support this saved format or document size. overwriting will prevent those versions from opening this file. save as a new or versioned name to preserve the original.",
        );
        let answer = window.prompt(
            PromptLevel::Warning,
            &title,
            Some(&detail),
            &[
                PromptButton::new(theme::text("save as…")),
                PromptButton::cancel(theme::text("cancel")),
                PromptButton::new(theme::text("overwrite original")),
            ],
            cx,
        );
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let answer = answer.await.ok();
            let _ = cx.update_window(handle, |_, window, cx| {
                let _ = this.update(cx, |view, cx| {
                    view.persistence.save_dialog_open = false;
                    if window.focused(cx).is_none() {
                        view.focus.focus(window);
                    }
                    let current = view.project_generation == intent.generation
                        && view
                            .state
                            .as_ref()
                            .and_then(|state| state.document_path.as_ref())
                            == Some(&intent.path);
                    if !current {
                        view.cancel_open_after_save();
                        view.cancel_inactive_close_save(cx);
                        view.error = Some("project changed · format upgrade cancelled".into());
                    } else {
                        match answer {
                            Some(0) => view.save_as_dialog(cx),
                            Some(2) => {
                                if super::device_panel::finalize_controls(view, cx)
                                    && view.submit_project_save(
                                        Request::SaveCurrentWithFormatUpgrade {
                                            project_generation: intent.generation,
                                            path: intent.path,
                                        },
                                    )
                                {
                                    view.persistence.saving_project = true;
                                    view.status = "saving project".into();
                                    view.error = None;
                                }
                            }
                            _ => view.status = "save cancelled".into(),
                        }
                        if !view.persistence.saving_project && !view.persistence.save_dialog_open {
                            view.cancel_open_after_save();
                            view.cancel_inactive_close_save(cx);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(super) fn save_as_dialog(&mut self, cx: &mut Context<Self>) {
        if self.offer_committed_copy() {
            cx.notify();
            return;
        }
        if !super::device_panel::finalize_controls(self, cx) {
            return;
        }
        if self.state.is_none() {
            self.error = Some("project is still loading".into());
            return;
        }
        match self.save_admission() {
            SaveAdmission::Current | SaveAdmission::ChoosePath => {}
            SaveAdmission::AlreadySaving => {
                self.status = "saving project".into();
                return;
            }
            SaveAdmission::Reject(message) => {
                self.error = Some(message.into());
                return;
            }
        }

        self.choose_save_path(SavePicker::SaveAs, cx);
    }

    fn choose_save_path(&mut self, picker: SavePicker, cx: &mut Context<Self>) {
        let fallback_directory = self
            .state
            .as_ref()
            .and_then(|state| state.document_path.as_deref())
            .and_then(Path::parent)
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let suggested_name = if matches!(picker, SavePicker::Copy(_)) {
            Some("committed copy.hex".into())
        } else if self.persistence.document_format_upgrade_required {
            self.state
                .as_ref()
                .and_then(|state| state.document_path.as_deref())
                .map(upgraded_project_name)
        } else {
            None
        };
        self.persistence.save_dialog_open = true;
        let generation = self.project_generation;
        self.with_project_picker_directory(cx, move |view, directory, cx| {
            if !view.persistence.save_dialog_open {
                return;
            }
            if view.project_generation != generation {
                view.persistence.save_dialog_open = false;
                cx.notify();
                return;
            }
            let directory = directory.unwrap_or(fallback_directory);
            let response = cx.prompt_for_new_path(
                &directory,
                Some(suggested_name.as_deref().unwrap_or("untitled.hex")),
            );
            cx.spawn(async move |this, cx| {
                let picked = response.await;
                let _ = this.update(cx, |view, cx| {
                    view.persistence.save_dialog_open = false;
                    if view.project_generation != generation {
                        cx.notify();
                        return;
                    }
                    match picked {
                        Ok(Ok(Some(path))) => {
                            if let SavePicker::Copy(intent) = picker {
                                view.submit_committed_copy(intent, path);
                            } else if super::device_panel::finalize_controls(view, cx) {
                                view.begin_save_new(path, picker);
                            }
                        }
                        Ok(Err(error)) => {
                            view.error = Some(
                                hex_session::service::text::lowercase_outside_verbatim(
                                    &error.to_string(),
                                )
                                .into(),
                            )
                        }
                        _ => {}
                    }
                    if !view.persistence.saving_project {
                        view.cancel_open_after_save();
                        view.cancel_inactive_close_save(cx);
                    }
                    cx.notify();
                });
            })
            .detach();
        });
    }

    fn save_admission(&self) -> SaveAdmission {
        save_admission(
            self.state
                .as_ref()
                .and_then(|state| state.document_path.as_ref())
                .is_some(),
            self.persistence.saving_project || self.persistence.committed_copy.pending(),
            self.persistence.save_dialog_open,
            self.persistence.close_prompt_open
                || self.persistence.opening_project
                || (self.persistence.project_open.busy()
                    && !self.persistence.project_open.permits_save())
                || self.persistence.pending_open_path.is_some(),
        )
    }

    fn begin_save_new(&mut self, path: PathBuf, picker: SavePicker) {
        // The OS replace prompt confirmed only the exact chosen path. Pass
        // `extension_added` to the session worker so the existence/collision
        // check runs off the UI thread atomically with save admission.
        let extension_added = path.extension().is_none();
        let path = match prepare_save_path(path) {
            Ok(path) => path,
            Err(message) => {
                self.error = Some(message.into());
                return;
            }
        };
        if matches!(picker, SavePicker::Collect) {
            return self.start_collection(Some(path));
        }
        let request = if matches!(picker, SavePicker::Version) {
            Request::SaveVersion(self.build_target(Some(path)))
        } else {
            Request::SaveProjectAs {
                path,
                extension_added,
                include_bpm: self.include_project_bpm(),
            }
        };
        if self.submit_project_save(request) {
            self.persistence.saving_project = true;
            self.status = "saving project as".into();
            self.error = None;
        }
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::{SaveAdmission, prepare_save_path, save_admission};
    use std::path::PathBuf;

    #[test]
    fn save_uses_current_path_or_requests_save_as() {
        assert_eq!(
            save_admission(true, false, false, false),
            SaveAdmission::Current
        );
        assert_eq!(
            save_admission(false, false, false, false),
            SaveAdmission::ChoosePath
        );
    }

    #[test]
    fn active_dialog_save_or_project_operation_blocks_reentry() {
        assert_eq!(
            save_admission(true, true, false, false),
            SaveAdmission::AlreadySaving
        );
        assert_eq!(
            save_admission(false, false, true, false),
            SaveAdmission::Reject("save dialog already open")
        );
        assert_eq!(
            save_admission(false, false, false, true),
            SaveAdmission::Reject("finish the current dialog before saving")
        );
        // Cancelling the native prompt clears its only admission flag.
        assert_eq!(
            save_admission(false, false, false, false),
            SaveAdmission::ChoosePath
        );
    }

    #[test]
    fn save_path_adds_extension_only_when_missing_and_checks_final_length() {
        assert_eq!(
            prepare_save_path(PathBuf::from("take")),
            Ok(PathBuf::from("take.hex"))
        );
        assert_eq!(
            prepare_save_path(PathBuf::from("Take.project")),
            Ok(PathBuf::from("Take.project"))
        );
        let too_long = PathBuf::from(format!("{}.hex", "x".repeat(4_096)));
        assert_eq!(
            prepare_save_path(too_long),
            Err("project path exceeds the 4096-byte limit".into())
        );
        // 80 CJK characters fit one component but not the journal lock beside it.
        let name = format!("Take {}.hex", "界".repeat(80));
        let message = prepare_save_path(PathBuf::from(&name)).expect_err("long name");
        let shown = crate::theme::text(&message);
        assert!(shown.contains(&name), "{shown}");
        assert!(shown.contains("choose a name of at most"), "{shown}");
    }

    #[test]
    fn save_as_collision_message_preserves_mixed_case_filename_through_theme_text() {
        let raw = format!(
            "{} already exists · choose it by name to replace it",
            hex_session::service::text::verbatim("MySong.hex")
        );
        assert_eq!(
            crate::theme::text(&raw).as_ref(),
            "MySong.hex already exists · choose it by name to replace it"
        );
    }
}
