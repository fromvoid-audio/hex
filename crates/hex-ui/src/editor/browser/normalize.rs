//! Destructive normalization is restricted to browser files, outside project history.
use super::*;
use gpui::{PromptButton, PromptLevel};

impl EditorView {
    pub(in crate::editor) fn confirm_sample_normalization(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let detail = theme::text(format!(
            "{}\n\nthis replaces the original file at full peak. other projects may use it. this cannot be undone.",
            hex_session::service::text::verbatim(path.display())
        ));
        let answer = window.prompt(
            PromptLevel::Warning,
            &theme::text("normalize sample on disk?"),
            Some(&detail),
            &[
                PromptButton::cancel(theme::text("cancel")),
                PromptButton::new(theme::text("normalize")),
            ],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update(cx, |view, cx| view.normalize_sample(path, cx));
            }
        })
        .detach();
    }

    fn normalize_sample(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.browser.file_transfer_pending
            || self.browser.collecting_samples
            || self.persistence.opening_project
        {
            self.error = Some("finish the current file operation before normalizing".into());
            cx.notify();
            return;
        }
        let files = self.protected_browser_files();
        self.browser.file_transfer_pending = true;
        self.cancel_browser_sample_playback();
        self.status = "normalizing sample…".into();
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    hex_library::file_move::check_unreferenced_file(&path, files.paths())?;
                    hex_session::service::normalize_sample_file(&path)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.browser.file_transfer_pending = false;
                match result {
                    Ok(true) => {
                        view.refresh_browser_tree(cx);
                        view.status = "normalized sample on disk".into();
                    }
                    Ok(false) => {
                        view.status = "sample unchanged · silent or already at full peak".into()
                    }
                    Err(error) => {
                        view.status = "sample unchanged".into();
                        view.error = Some(format!("could not normalize sample · {error}").into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
