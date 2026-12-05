//! Editor recovery intent for a retained take or a user-selected finished file.
//! Session verifies content, owns writer custody and performs canonical adoption.
use super::EditorView;
use gpui::{Context, PathPromptOptions};
use hex_session::service::{
    AutomationRecoveryFileIdentity, DeviceAutomationTakeAction as Action,
    DeviceAutomationTakeProgress as Progress, DeviceAutomationTakeScope as Scope, Event, Request,
    automation_draft::{DraftProvenance, DraftTarget, DraftTerminal, RecoveryCopyReceipt},
};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const MAX_EVENTS: u64 = hex_project::MAX_DEVICE_AUTOMATION_POINTS as u64;

#[derive(Default)]
pub(super) struct Recovery {
    phase: Phase,
    request: Option<u64>,
    saved: Option<ReadyApplication>,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Discover {
        until: Instant,
    },
    NeedsCopy(Scope),
    Choosing {
        scope: Scope,
        picker: u64,
    },
    Preparing {
        scope: Scope,
        destination: PathBuf,
    },
    Copying {
        scope: Scope,
        destination: PathBuf,
    },
    Verifying {
        scope: Scope,
        destination: PathBuf,
    },
    Verified {
        scope: Scope,
        copy: Verified,
    },
    Keeping {
        scope: Scope,
        copy: Verified,
    },
    ChoosingFile {
        picker: u64,
    },
    InspectingFile {
        path: PathBuf,
    },
    Applying(ReadyApplication),
}

struct ReadyApplication {
    path: PathBuf,
    target: DraftTarget,
    provenance: DraftProvenance,
    identity: AutomationRecoveryFileIdentity,
}

#[derive(Debug, PartialEq, Eq)]
enum Resolution {
    Kept(Box<Scope>),
    Selected,
    Applied,
}

struct Verified {
    path: PathBuf,
    receipt: RecoveryCopyReceipt,
}

impl Phase {
    fn unresolved(&self) -> bool {
        !matches!(
            self,
            Self::Idle
                | Self::Discover { .. }
                | Self::ChoosingFile { .. }
                | Self::InspectingFile { .. }
        )
    }

    fn is_work(&self) -> bool {
        matches!(
            self,
            Self::Discover { .. }
                | Self::Preparing { .. }
                | Self::Copying { .. }
                | Self::Verifying { .. }
                | Self::Keeping { .. }
                | Self::InspectingFile { .. }
                | Self::Applying(_)
        )
    }

    fn retry_choice(self) -> Self {
        match self {
            Self::Preparing { scope, .. }
            | Self::Copying { scope, .. }
            | Self::Verifying { scope, .. } => Self::NeedsCopy(scope),
            Self::Keeping { scope, .. } => Self::NeedsCopy(scope),
            _ => Self::Idle,
        }
    }
}

impl Recovery {
    pub(super) fn unresolved(&self) -> bool {
        self.phase.unresolved()
    }

    pub(super) fn polling(&self) -> bool {
        self.request.is_some() || self.phase.is_work()
    }

    fn matches_request(&self, id: u64) -> bool {
        self.request == Some(id)
    }

    fn matches_picker(&self, scope: Scope, picker: u64) -> bool {
        matches!(self.phase, Phase::Choosing { scope: selected, picker: id }
            if selected == scope && id == picker)
    }

    fn finish_picker(&mut self, scope: Scope, picker: u64, destination: Option<PathBuf>) {
        if !self.matches_picker(scope, picker) {
            return;
        }
        self.phase = match destination {
            Some(destination) if scope.target.native().is_some() => {
                Phase::Preparing { scope, destination }
            }
            Some(destination) => Phase::Copying { scope, destination },
            None => Phase::NeedsCopy(scope),
        };
    }

    fn retry_choice(&mut self, phase: Phase) -> Phase {
        match phase {
            Phase::Applying(selected) => {
                self.saved = Some(selected);
                Phase::Idle
            }
            phase => phase.retry_choice(),
        }
    }

    fn retry_current(&mut self) {
        let phase = std::mem::take(&mut self.phase);
        self.phase = self.retry_choice(phase);
    }

    fn settle(&mut self, id: u64, progress: &Progress) -> Option<Resolution> {
        if !self.matches_request(id) {
            return None;
        }
        self.request = None;
        let mut resolution = None;
        self.phase = match (std::mem::take(&mut self.phase), progress) {
            (Phase::Discover { .. }, Progress::FailedPluginCustody { scope, .. }) => {
                Phase::NeedsCopy(**scope)
            }
            (phase @ Phase::Discover { .. }, Progress::FailedPluginPending) => phase,
            (Phase::Preparing { scope, destination }, Progress::Retained(_)) => {
                Phase::Copying { scope, destination }
            }
            (Phase::Copying { scope, destination }, Progress::Pending) => {
                Phase::Verifying { scope, destination }
            }
            (phase @ (Phase::Preparing { .. } | Phase::Verifying { .. }), Progress::Pending) => {
                phase
            }
            (Phase::Verifying { scope, destination }, Progress::VerifiedCopy { path, receipt })
                if destination == *path =>
            {
                Phase::Verified {
                    scope,
                    copy: Verified {
                        path: path.clone(),
                        receipt: *receipt,
                    },
                }
            }
            (Phase::Keeping { scope, copy }, Progress::CopyKept(path)) if copy.path == *path => {
                self.saved = (copy.receipt.events() != 0
                    && matches!(copy.receipt.terminal(), DraftTerminal::Finished(_)))
                .then_some(ReadyApplication {
                    path: copy.path,
                    target: scope.target.draft_target(),
                    provenance: scope.stamp,
                    identity: AutomationRecoveryFileIdentity::Copy(copy.receipt),
                });
                resolution = Some(Resolution::Kept(Box::new(scope)));
                Phase::Idle
            }
            (Phase::InspectingFile { path }, Progress::SealedFile(selected))
                if path == selected.path =>
            {
                self.saved = Some(ReadyApplication {
                    path,
                    target: selected.target,
                    provenance: selected.provenance,
                    identity: AutomationRecoveryFileIdentity::Sealed(selected.identity),
                });
                resolution = Some(Resolution::Selected);
                Phase::Idle
            }
            (Phase::Applying(_), Progress::Committed) => {
                resolution = Some(Resolution::Applied);
                Phase::Idle
            }
            (phase, _) => self.retry_choice(phase),
        };
        resolution
    }
}

impl EditorView {
    pub(super) fn automation_recovery_status(&self) -> Option<(&'static str, bool)> {
        match &self.recording.take_recovery.phase {
            Phase::Idle if self.retained_native_recovery_scope().is_some() => {
                Some(("save automation recovery copy", true))
            }
            Phase::Idle if self.saved_automation_take_available() => {
                Some(("apply recovered automation", true))
            }
            Phase::NeedsCopy(_) => Some(("save automation recovery copy", true)),
            Phase::Verified { .. } => Some(("keep automation recovery copy", true)),
            Phase::Choosing { .. } => Some(("choose a location for the recovery copy", false)),
            Phase::Preparing { .. } | Phase::Copying { .. } | Phase::Verifying { .. } => {
                Some(("saving automation recovery copy", false))
            }
            Phase::Keeping { .. } => Some(("checking automation recovery copy", false)),
            Phase::ChoosingFile { .. } | Phase::InspectingFile { .. } => {
                Some(("reading automation recovery file", false))
            }
            Phase::Applying(_) => Some(("applying recovered automation", false)),
            Phase::Idle | Phase::Discover { .. } => None,
        }
    }

    fn saved_automation_take_available(&self) -> bool {
        self.recording.take_recovery.saved.is_some()
            && self.state.is_some()
            && !self.recording.native_automation.busy()
            && !self.device_gesture_pending()
    }

    pub(super) fn start_automation_recovery(&mut self, cx: &mut Context<Self>) {
        if self.persistence.automation_close_preflight.frozen() || self.update_preparing() {
            return;
        }
        let phase = std::mem::take(&mut self.recording.take_recovery.phase);
        if matches!(phase, Phase::Idle)
            && self.saved_automation_take_available()
            && let Some(selected) = self.recording.take_recovery.saved.take()
        {
            self.recording.take_recovery.phase = Phase::Applying(selected);
            self.wake_poll();
            cx.notify();
            return;
        }
        let scope = match phase {
            Phase::Idle => self.retained_native_recovery_scope(),
            Phase::NeedsCopy(scope) => Some(scope),
            Phase::Verified { scope, copy } => {
                self.recording.take_recovery.phase = Phase::Keeping { scope, copy };
                self.wake_poll();
                cx.notify();
                return;
            }
            phase => {
                self.recording.take_recovery.phase = phase;
                None
            }
        };
        let Some(scope) = scope else { return };
        let Ok(picker) = self.recording.native_automation.reserve_request() else {
            self.recording.take_recovery.phase = Phase::NeedsCopy(scope);
            self.error = Some("automation request limit reached".into());
            cx.notify();
            return;
        };
        self.recording.take_recovery.phase = Phase::Choosing { scope, picker };
        let fallback = self
            .state
            .as_ref()
            .and_then(|state| state.document_path.as_deref())
            .and_then(Path::parent)
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        self.with_project_picker_directory(cx, move |view, directory, cx| {
            if !view.recording.take_recovery.matches_picker(scope, picker) {
                return;
            }
            let prompt = cx.prompt_for_new_path(
                &directory.unwrap_or(fallback),
                Some("automation-recovery.hex-automation-draft"),
            );
            cx.spawn(async move |this, cx| {
                let result = prompt.await;
                let _ = this.update(cx, |view, cx| {
                    if !view.recording.take_recovery.matches_picker(scope, picker) {
                        return;
                    }
                    let destination = match result {
                        Ok(Ok(destination))
                            if !view.persistence.automation_close_preflight.frozen() =>
                        {
                            destination
                        }
                        Ok(Err(error)) => {
                            view.error = Some(error.to_string().into());
                            None
                        }
                        _ => None,
                    };
                    view.recording
                        .take_recovery
                        .finish_picker(scope, picker, destination);
                    view.wake_poll();
                    cx.notify();
                });
            })
            .detach();
        });
    }

    pub(super) fn open_automation_recovery_file(&mut self, cx: &mut Context<Self>) {
        if self.persistence.automation_close_preflight.frozen()
            || self.update_preparing()
            || self.persistence.project_open.busy()
            || self.persistence.save_dialog_open
            || self.persistence.close_prompt_open
            || self.recording.native_automation.busy()
            || self.device_gesture_pending()
            || !matches!(self.recording.take_recovery.phase, Phase::Idle)
        {
            self.error = Some("finish the current action before opening a recovery take".into());
            cx.notify();
            return;
        }
        let Ok(picker) = self.recording.native_automation.reserve_request() else {
            self.error = Some("automation request limit reached".into());
            cx.notify();
            return;
        };
        self.recording.take_recovery.phase = Phase::ChoosingFile { picker };
        let directory = hex_session::service::automation_draft::default_directory().ok();
        let response = cx.prompt_for_paths_with_directory(
            PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("open automation recovery file".into()),
            },
            directory.as_deref(),
        );
        cx.spawn(async move |this, cx| {
            let result = response.await;
            let _ = this.update(cx, |view, cx| {
                if !matches!(view.recording.take_recovery.phase, Phase::ChoosingFile { picker: id } if id == picker) {
                    return;
                }
                view.recording.take_recovery.phase = match result {
                    Ok(Ok(Some(paths))) if !view.persistence.automation_close_preflight.frozen() => {
                        if let [path] = paths.as_slice() {
                            // An explicit new file replaces the former choice,
                            // even if inspection later refuses its contents.
                            view.recording.take_recovery.saved = None;
                            Phase::InspectingFile { path: path.clone() }
                        } else {
                            view.error = Some("select one automation recovery file".into());
                            Phase::Idle
                        }
                    }
                    Ok(Err(error)) => {
                        view.error = Some(error.to_string().into());
                        Phase::Idle
                    }
                    _ => Phase::Idle,
                };
                view.wake_poll();
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    pub(super) fn probe_failed_plugin_automation(&mut self) {
        if self.recording.take_recovery.request.is_none()
            && matches!(self.recording.take_recovery.phase, Phase::Idle)
            && !self.recording.native_automation.busy()
            && let Some(until) = Instant::now().checked_add(Duration::from_secs(5))
        {
            self.recording.take_recovery.phase = Phase::Discover { until };
            self.wake_poll();
        }
    }

    pub(super) fn tick_automation_take_recovery(&mut self) -> bool {
        if matches!(
            self.recording.take_recovery.phase,
            Phase::Discover { until } if Instant::now() >= until
        ) {
            self.recording.take_recovery.phase = Phase::Idle;
            self.recording.take_recovery.request = None;
            return true;
        }
        if self.persistence.automation_close_preflight.frozen()
            || self.recording.take_recovery.request.is_some()
            || !self.recording.take_recovery.phase.is_work()
        {
            return false;
        }
        let Ok(request_id) = self.recording.native_automation.reserve_request() else {
            self.error = Some("automation request limit reached".into());
            self.recording.take_recovery.retry_current();
            return true;
        };
        let take = |scope, action| Request::DeviceAutomationTake {
            request_id,
            scope,
            action,
        };
        let request = match &self.recording.take_recovery.phase {
            Phase::Discover { .. } => Request::QueryFailedPluginAutomation { request_id },
            Phase::Preparing { scope, .. } => take(*scope, Action::PrepareNativeRecovery),
            Phase::Copying { scope, destination } if scope.target.native().is_some() => {
                let Some(continuation) = self.native_recovery_continuation(*scope) else {
                    self.error = Some("retained automation take changed".into());
                    self.recording.take_recovery.phase = Phase::Idle;
                    return true;
                };
                take(
                    *scope,
                    Action::CopyNativeRecovery {
                        destination: destination.clone(),
                        max_events: MAX_EVENTS,
                        continuation,
                    },
                )
            }
            Phase::Copying { scope, destination } => take(
                *scope,
                Action::CopyFailedPlugin {
                    destination: destination.clone(),
                    max_events: MAX_EVENTS,
                },
            ),
            Phase::Verifying { scope, .. } => take(*scope, Action::PollFailedCopy),
            Phase::Keeping { scope, copy } if scope.target.native().is_some() => take(
                *scope,
                Action::KeepNativeRecoveryCopy {
                    path: copy.path.clone(),
                    receipt: copy.receipt,
                    max_events: MAX_EVENTS,
                },
            ),
            Phase::Keeping { scope, copy } => take(
                *scope,
                Action::KeepFailedPluginCopy {
                    path: copy.path.clone(),
                    receipt: copy.receipt,
                    max_events: MAX_EVENTS,
                },
            ),
            Phase::InspectingFile { path } => Request::InspectSealedAutomationRecovery {
                request_id,
                path: path.clone(),
            },
            Phase::Applying(selected) => {
                let Some(state) = self.state.as_ref() else {
                    self.recording.take_recovery.retry_current();
                    return true;
                };
                Request::RecoverDeviceAutomationTake {
                    request_id,
                    context: hex_engine::AudioSourceContext {
                        project_generation: self.project_generation,
                        editor_revision: state.revision,
                    },
                    target: selected.target,
                    expected: selected.provenance,
                    path: selected.path.clone(),
                    identity: selected.identity,
                }
            }
            _ => return false,
        };
        self.recording.take_recovery.request = Some(request_id);
        if !self.enqueue(request) && self.recording.take_recovery.matches_request(request_id) {
            self.recording.take_recovery.request = None;
            self.recording.take_recovery.retry_current();
        }
        true
    }

    pub(super) fn automation_take_recovery_not_submitted(
        &mut self,
        request: &Request,
        closed: bool,
    ) {
        let (Request::DeviceAutomationTake { request_id, .. }
        | Request::QueryFailedPluginAutomation { request_id }
        | Request::RecoverDeviceAutomationTake { request_id, .. }
        | Request::InspectSealedAutomationRecovery { request_id, .. }) = request
        else {
            return;
        };
        if self.recording.take_recovery.matches_request(*request_id) {
            self.recording.take_recovery.request = None;
            if closed {
                self.recording.take_recovery.retry_current();
            }
        }
    }

    pub(super) fn observe_automation_take_recovery(&mut self, event: &Event) {
        let Some(completion) = event.device_automation_take_complete.as_ref() else {
            return;
        };
        match self
            .recording
            .take_recovery
            .settle(completion.request_id, &completion.progress)
        {
            Some(Resolution::Kept(scope)) => {
                self.release_native_recovery(*scope);
                self.error = None;
                self.status = "automation recovery copy kept".into();
            }
            Some(Resolution::Selected) => {
                self.error = None;
                if let Some(selected) = self.recording.take_recovery.saved.as_ref() {
                    self.status = format!(
                        "automation recovery file selected · {}",
                        hex_session::service::text::verbatim(selected.path.display())
                    );
                }
            }
            Some(Resolution::Applied) => {
                self.error = None;
                self.status = "recovered automation applied".into();
            }
            None => {}
        }
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod test_fixture;

#[cfg(all(
    test,
    feature = "ui-test-support",
    target_os = "macos",
    target_arch = "aarch64"
))]
mod test_fixture;

#[cfg(all(test, feature = "ui-test-support"))]
mod tests;

#[cfg(all(test, not(feature = "ui-test-support")))]
mod unit_tests {
    use super::test_fixture::plugin_scope;
    use super::*;

    #[test]
    fn only_the_ordered_plugin_query_selects_the_original_scope() {
        let scope = plugin_scope();
        let mut flow = Recovery {
            phase: Phase::Discover {
                until: Instant::now() + Duration::from_secs(1),
            },
            request: Some(1),
            saved: None,
        };
        let found = Progress::FailedPluginCustody {
            scope: Box::new(scope),
            path: "original".into(),
        };
        assert_eq!(flow.settle(0, &found), None);
        assert!(!flow.unresolved());
        assert_eq!(flow.settle(1, &found), None);
        assert!(flow.unresolved());
        assert!(matches!(flow.phase, Phase::NeedsCopy(selected) if selected == scope));
    }
}
