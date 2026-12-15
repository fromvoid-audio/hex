//! Inspect one bounded snapshot at a time. Only an explicit native prompt
//! authorizes publishing that snapshot. No project or track command is issued.
use super::EditorView;
use crate::theme;
use gpui::{AppContext, Context, PromptButton, PromptLevel, Window};
use hex_session::package_ingress::{InstallOutcome, PendingDeviceInstall, select_installed};
use std::path::PathBuf;

impl EditorView {
    pub(super) fn install_device_packages(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.browser.installing_packages {
            self.error = Some("device installation already in progress".into());
            cx.notify();
            return;
        }
        let Some(root) = self.browser.data_directory().map(|dir| dir.join("devices")) else {
            self.error = Some("device library unavailable".into());
            cx.notify();
            return;
        };
        self.browser.installing_packages = true;
        self.error = None;
        self.status = "checking device packages".into();
        cx.notify();
        let handle = window.window_handle();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let mut results = Vec::new();
            let mut errors = Vec::new();
            for path in paths {
                let name = hex_session::service::text::verbatim(
                    path.file_name().unwrap_or_default().to_string_lossy(),
                );
                let inspected = executor
                    .spawn(async move { PendingDeviceInstall::inspect(&path) })
                    .await;
                let pending = match inspected {
                    Ok(pending) => pending,
                    Err(error) => {
                        errors.push(format!("{name} · {error}"));
                        continue;
                    }
                };
                let (major, minor, patch) = pending.version();
                let detail = theme::text(format!(
                    "{} {}.{}.{} contains native code that can run with your permissions. verify this key independently before installing. installing selects this version for future launches, even if it is older. restart to switch an active device.\n\npublisher  {}\npublic key  {}",
                    pending.type_id(), major, minor, patch, pending.publisher(), pending.public_key()
                ));
                let Ok(answer) = cx.update_window(handle, |_, window, cx| {
                    window.prompt(
                        PromptLevel::Warning,
                        &theme::text("install this device?"),
                        Some(&detail),
                        &[PromptButton::cancel(theme::text("cancel")), PromptButton::new(theme::text("install"))],
                        cx,
                    )
                }) else { break };
                if answer.await.ok() != Some(1) {
                    results.push(format!("{name} · canceled"));
                    continue;
                }
                let destination = root.clone();
                let outcome = executor.spawn(async move {
                    let outcome = pending.install_approved(&destination).map_err(|error| error.to_string())?;
                    let (record, status) = match outcome {
                        InstallOutcome::Installed(record) => (record, "installed"),
                        InstallOutcome::AlreadyInstalled(record) => (record, "already installed"),
                    };
                    if record.quarantined {
                        return Ok("quarantined");
                    }
                    let activation = select_installed(&destination, &record)
                        .map_err(|error| format!("{status} · unavailable · {error}"))?;
                    Ok::<_, String>(match activation {
                        hex_session::package_ingress::Activation::Active => status,
                        hex_session::package_ingress::Activation::RestartRequired => "version selected · restart hex",
                    })
                }).await;
                match outcome {
                    Ok(status) => results.push(format!("{name} · {status}")),
                    Err(error) => errors.push(format!("{name} · {error}")),
                }
            }
            let _ = this.update(cx, |view, cx| {
                view.browser.installing_packages = false;
                view.browser.invalidate_device_catalog();
                view.device_panel.invalidate_device_catalogs();
                view.status = if results.is_empty() {
                    "device installation failed".into()
                } else {
                    results.join(" · ")
                };
                view.error = (!errors.is_empty()).then(|| errors.join(" · ").into());
                cx.notify();
            });
        }).detach();
    }
}
