//! Editor intent for one explicitly selected local update. The desktop owns
//! helper custody; the editor owns save and ordinary close decisions.
use super::EditorView;
use crate::{UpdateAction, UpdateCommand, UpdateReady, UpdateStatus};
use gpui::{Context, Window};
use hex_engine::AudioSourceContext;
use hex_session::service::{Request, SaveCorrelation};

#[derive(Default)]
pub(super) struct State {
    next_id: u64,
    phase: Phase,
    ready: Option<UpdateReady>,
    save_under_close_hold: Option<SaveCorrelation>,
    available: bool,
    reported_result: bool,
    pub(super) focus: Option<gpui::FocusHandle>,
}

#[derive(Clone, Copy, Default)]
enum Phase {
    #[default]
    Idle,
    Selecting {
        id: u64,
        action: UpdateAction,
    },
    Armed {
        id: u64,
    },
    Saving {
        id: u64,
        correlation: Option<SaveCorrelation>,
    },
    Preparing {
        id: u64,
        saved: Option<SaveCorrelation>,
        discard: bool,
        generation: u64,
        revision: u64,
    },
}

impl EditorView {
    pub(super) fn select_update(&mut self, action: UpdateAction, cx: &mut Context<Self>) {
        if !matches!(self.persistence.update_flow.phase, Phase::Idle) {
            self.error = Some("finish the current update action".into());
            return;
        }
        let Some(client) = cx.try_global::<crate::UpdateClient>().cloned() else {
            self.error = Some("local updates are unavailable in this build".into());
            return;
        };
        let Some(id) = self.persistence.update_flow.next_id.checked_add(1) else {
            self.error = Some("update request limit reached".into());
            return;
        };
        self.persistence.update_flow.next_id = id;
        if client.send(UpdateCommand::Select(id)).is_err() {
            self.error = Some("update worker is unavailable".into());
            return;
        }
        self.persistence.update_flow.phase = Phase::Selecting { id, action };
        self.status = "checking update".into();
        self.error = None;
        cx.notify();
    }

    pub(super) fn cancel_update(&mut self, id: u64, cx: &Context<Self>) {
        self.persistence
            .automation_close_preflight
            .cancel_update(id, !self.persistence.close_prompt_open);
        if let Some(client) = cx.try_global::<crate::UpdateClient>() {
            let _ = client.send(UpdateCommand::Cancel(id));
        }
        self.persistence.update_flow.ready.take();
        self.persistence.update_flow.save_under_close_hold = None;
        self.persistence.update_flow.phase = Phase::Idle;
        // An OS termination waiting on this preparation does not quit.
        super::close::quit_refused(cx);
    }

    pub(super) fn cancel_requested_update(&mut self, cx: &mut Context<Self>) {
        let id = match self.persistence.update_flow.phase {
            Phase::Idle => return,
            Phase::Selecting { id, .. }
            | Phase::Armed { id }
            | Phase::Saving { id, .. }
            | Phase::Preparing { id, .. } => id,
        };
        self.cancel_update(id, cx);
        self.status = "update cancelled".into();
        cx.notify();
    }

    pub(super) fn cancel_update_on_disconnect(&mut self, cx: &mut Context<Self>) -> bool {
        let id = match self.persistence.update_flow.phase {
            Phase::Idle => return false,
            Phase::Selecting { id, .. }
            | Phase::Armed { id }
            | Phase::Saving { id, .. }
            | Phase::Preparing { id, .. } => id,
        };
        self.cancel_update(id, cx);
        if self.error.is_none() {
            self.error = Some("project worker stopped · update cancelled".into());
        }
        true
    }

    pub(super) fn update_armed(&self) -> bool {
        matches!(self.persistence.update_flow.phase, Phase::Armed { .. })
    }

    pub(super) fn update_label(&self) -> Option<&'static str> {
        match self.persistence.update_flow.phase {
            Phase::Idle if self.persistence.update_flow.available => Some("update available"),
            Phase::Selecting { .. } => Some("checking update"),
            Phase::Armed { .. } => Some("update on quit"),
            Phase::Saving { .. } => Some("saving for update"),
            Phase::Preparing { .. } => Some("preparing update"),
            Phase::Idle => None,
        }
    }

    pub(super) fn update_blocks_close(&self) -> bool {
        matches!(
            self.persistence.update_flow.phase,
            Phase::Selecting { .. } | Phase::Saving { .. } | Phase::Preparing { .. }
        )
    }

    pub(super) fn update_preparing(&self) -> bool {
        matches!(self.persistence.update_flow.phase, Phase::Preparing { .. })
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn set_test_update_preparing(&mut self) {
        let revision = self.state.as_ref().map_or(0, |s| s.revision);
        self.persistence.update_flow.phase = Phase::Preparing {
            id: 99,
            saved: None,
            discard: false,
            generation: self.project_generation,
            revision,
        };
    }

    pub(super) fn prepare_update_quit(&mut self, discard: bool, cx: &mut Context<Self>) -> bool {
        let Phase::Armed { id } = self.persistence.update_flow.phase else {
            return false;
        };
        self.begin_update_prepare(id, None, discard, cx);
        true
    }

    fn begin_update_prepare(
        &mut self,
        id: u64,
        saved: Option<SaveCorrelation>,
        discard: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(revision) = self.state.as_ref().map(|state| state.revision) else {
            self.cancel_update(id, cx);
            self.error = Some("project is still loading".into());
            return;
        };
        let action = if saved.is_some() {
            UpdateAction::SaveAndRestart
        } else {
            UpdateAction::InstallOnQuit
        };
        let sent = cx
            .try_global::<crate::UpdateClient>()
            .is_some_and(|client| client.send(UpdateCommand::Prepare { id, action }).is_ok());
        if sent {
            self.persistence.update_flow.phase = Phase::Preparing {
                id,
                saved,
                discard,
                generation: self.project_generation,
                revision,
            };
            self.status = "preparing update".into();
        } else {
            self.cancel_update(id, cx);
            self.error = Some("update worker is unavailable".into());
        }
        cx.notify();
    }

    /// Correlate the existing save/Save As/format-confirmation path when it is
    /// part of the current update intent. Existing pending edits must settle
    /// first, so no untagged queued save can be mistaken for this one.
    pub(super) fn submit_update_save(&mut self, request: &Request) -> Option<bool> {
        let Phase::Saving {
            id,
            correlation: None,
        } = self.persistence.update_flow.phase
        else {
            return None;
        };
        if !matches!(
            request,
            Request::SaveCurrent
                | Request::SaveNew(_)
                | Request::CollectSamples(_)
                | Request::SaveVersion(_)
                | Request::SaveProjectAs { .. }
                | Request::SaveCurrentWithFormatUpgrade { .. }
        ) {
            return None;
        }
        if self.worker_requests_pending != 0
            || !self.pending_requests.is_empty()
            || self.device_gesture_pending()
            || self.any_recording_blocks_edits()
            || self.persistence.export_pending
            || self.persistence.project_open.busy()
            || self.persistence.pending_open_path.is_some()
            || self.persistence.close_prompt_open
            || self.interaction.duplicate_intent.is_pending()
            || self.device_panel.pending_plugin_effect.is_some()
            || self.settings.tuning.client.snapshot().is_some()
        {
            self.error = Some("finish pending edits before saving and restarting".into());
            return Some(false);
        }
        let Some(state) = self.state.as_ref() else {
            self.error = Some("project is still loading".into());
            return Some(false);
        };
        let correlation = SaveCorrelation {
            request_id: id,
            project_generation: self.project_generation,
            revision: state.revision,
        };
        let request = match request {
            Request::SaveCurrent => Request::SaveCurrent,
            Request::CollectSamples(path) => Request::CollectSamples(path.clone()),
            Request::SaveVersion(path) => Request::SaveVersion(path.clone()),
            Request::SaveNew(path) => Request::SaveNew(path.clone()),
            Request::SaveProjectAs {
                path,
                extension_added,
                include_bpm,
            } => Request::SaveProjectAs {
                include_bpm: *include_bpm,
                path: path.clone(),
                extension_added: *extension_added,
            },
            Request::SaveCurrentWithFormatUpgrade {
                project_generation,
                path,
            } => Request::SaveCurrentWithFormatUpgrade {
                project_generation: *project_generation,
                path: path.clone(),
            },
            _ => return None,
        };
        match self.service.submit_correlated_save(request, correlation) {
            Ok(()) => {
                self.worker_submitted();
                self.persistence.update_flow.phase = Phase::Saving {
                    id,
                    correlation: Some(correlation),
                };
                Some(true)
            }
            Err(_) => {
                self.error = Some("could not start update save".into());
                Some(false)
            }
        }
    }

    pub(super) fn update_save_terminal(
        &mut self,
        correlation: Option<SaveCorrelation>,
        success: bool,
        confirmation_required: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(expected) = self.persistence.update_flow.save_under_close_hold
            && correlation == Some(expected)
        {
            self.persistence.update_flow.save_under_close_hold = None;
            let context = AudioSourceContext {
                project_generation: expected.project_generation,
                editor_revision: expected.revision,
            };
            if success
                && self
                    .persistence
                    .automation_close_preflight
                    .update_safe(expected.request_id, context)
            {
                self.persistence
                    .automation_close_preflight
                    .mark_vst3_edits_saved();
            } else {
                self.cancel_update(expected.request_id, cx);
                self.error = Some("vst3 state save did not complete · update cancelled".into());
            }
            return;
        }
        let Phase::Saving {
            id,
            correlation: Some(expected),
        } = self.persistence.update_flow.phase
        else {
            return;
        };
        if correlation != Some(expected) {
            return;
        }
        if confirmation_required && self.persistence.save_dialog_open {
            self.persistence.update_flow.phase = Phase::Saving {
                id,
                correlation: None,
            };
            return;
        }
        if success
            && self.project_generation == expected.project_generation
            && self.state.as_ref().is_some_and(|state| {
                state.revision == expected.revision
                    && !state.unsaved
                    && state.document_path.is_some()
            })
        {
            self.begin_update_prepare(id, Some(expected), false, cx);
        } else {
            self.cancel_update(id, cx);
            if self.error.is_none() {
                self.error = Some("save did not complete · update cancelled".into());
            }
        }
    }

    pub(super) fn poll_update(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(client) = cx.try_global::<crate::UpdateClient>().cloned() else {
            return false;
        };
        if let Some(ready) = client.take_ready() {
            if matches!(self.persistence.update_flow.phase, Phase::Preparing { id, .. } if id == ready.id)
            {
                self.persistence.update_flow.ready = Some(ready);
            } else {
                drop(ready);
            }
            return true;
        }
        if matches!(self.persistence.update_flow.phase, Phase::Idle) {
            if !self.persistence.update_flow.reported_result
                && let UpdateStatus::PreviousResult { message, failed } = client.status()
            {
                if failed {
                    self.error = Some(message.into());
                } else {
                    self.status = message.into();
                }
                self.persistence.update_flow.reported_result =
                    client.send(UpdateCommand::DismissResult).is_ok();
                return true;
            }
            let available = client.status() == UpdateStatus::Available;
            if self.persistence.update_flow.available != available {
                self.persistence.update_flow.available = available;
                return true;
            }
        }
        match (&self.persistence.update_flow.phase, client.status()) {
            (Phase::Selecting { id, action }, UpdateStatus::Selected(selected))
                if *id == selected =>
            {
                let (id, action) = (*id, *action);
                match action {
                    UpdateAction::InstallOnQuit => {
                        self.persistence.update_flow.phase = Phase::Armed { id };
                        self.status = "update selected · install on quit".into();
                    }
                    UpdateAction::SaveAndRestart => {
                        self.persistence.update_flow.phase = Phase::Saving {
                            id,
                            correlation: None,
                        };
                        self.save_project(cx);
                        if !self.persistence.saving_project && !self.persistence.save_dialog_open {
                            self.cancel_update(id, cx);
                        }
                    }
                }
                true
            }
            (
                Phase::Saving {
                    id,
                    correlation: None,
                },
                _,
            ) if !self.persistence.saving_project && !self.persistence.save_dialog_open => {
                let id = *id;
                self.cancel_update(id, cx);
                true
            }
            (
                Phase::Selecting { id, .. } | Phase::Preparing { id, .. },
                UpdateStatus::Failed(failed, error),
            ) if *id == failed || failed == 0 => {
                let id = *id;
                self.cancel_update(id, cx);
                self.error = Some(error.to_lowercase().into());
                true
            }
            _ => false,
        }
    }

    pub(super) fn reconcile_update_ready(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .persistence
            .automation_close_preflight
            .awaiting_update()
            || self.persistence.update_flow.save_under_close_hold.is_some()
        {
            return;
        }
        let Some(ready) = self.persistence.update_flow.ready.take() else {
            return;
        };
        cx.defer_in(window, move |view, window, cx| {
            let Phase::Preparing {
                id,
                saved,
                discard,
                generation,
                revision,
            } = view.persistence.update_flow.phase
            else {
                return;
            };
            if ready.id != id {
                return;
            }
            let no_pending = !super::close::requires_close_confirmation(
                false,
                view.worker_requests_pending,
                view.pending_requests.len(),
                view.interaction.duplicate_intent.is_pending(),
                view.persistence.opening_project,
                view.persistence.export_pending,
                view.device_gesture_pending()
                    || view.device_panel.pending_plugin_effect.is_some()
                    || view.device_panel.has_pending_draft(cx)
                    || view.settings.tuning.client.snapshot().is_some(),
            ) && !view.persistence.project_open.busy()
                && view.persistence.pending_open_path.is_none()
                && !view.persistence.save_dialog_open
                && !view.persistence.close_prompt_open
                && !view
                    .persistence
                    .automation_close_preflight
                    .blocks_update_approval()
                && !window.is_pointer_dragging()
                && !view.any_recording_blocks_edits()
                && !view.recording.take_recovery.unresolved();
            let same_document = view.project_generation == generation
                && view
                    .state
                    .as_ref()
                    .is_some_and(|state| state.revision == revision);
            let state_valid = same_document
                && match saved {
                    Some(saved) => {
                        view.project_generation == saved.project_generation
                            && view.state.as_ref().is_some_and(|state| {
                                state.revision == saved.revision
                                    && !state.unsaved
                                    && state.document_path.is_some()
                            })
                    }
                    None => discard || view.state.as_ref().is_some_and(|state| !state.unsaved),
                };
            if !no_pending || !state_valid {
                drop(ready);
                view.cancel_update(id, cx);
                view.error = Some("project changed · update cancelled".into());
                cx.notify();
                return;
            }
            if !view.prepare_theme_window_close(window, cx) {
                drop(ready);
                view.cancel_update(id, cx);
                view.error = Some("settings change in progress · update cancelled".into());
                cx.notify();
                return;
            }
            let context = AudioSourceContext {
                project_generation: generation,
                editor_revision: revision,
            };
            if !view
                .persistence
                .automation_close_preflight
                .update_safe(id, context)
            {
                view.persistence.update_flow.ready = Some(ready);
                if let Err(reason) = view.begin_update_automation_close(id, window, cx) {
                    view.cancel_update(id, cx);
                    view.error = Some(reason.into());
                    cx.notify();
                }
                return;
            }
            if !discard
                && view
                    .persistence
                    .automation_close_preflight
                    .admitted_vst3_edits()
            {
                // Save and Restart may have captured state before a late SDK
                // callback. Save through the existing projector again while
                // this source's admission holds are still in force.
                if let Some(correlation) = saved
                    && view
                        .service
                        .submit_correlated_save(Request::SaveCurrent, correlation)
                        .is_ok()
                {
                    view.worker_submitted();
                    view.persistence.saving_project = true;
                    view.persistence.update_flow.save_under_close_hold = Some(correlation);
                    view.persistence.update_flow.ready = Some(ready);
                    view.wake_poll();
                } else {
                    drop(ready);
                    view.cancel_update(id, cx);
                    view.error = Some("vst3 editor changes need a save · update cancelled".into());
                }
                cx.notify();
                return;
            }
            view.cancel_browser_sample_playback();
            view.stop();
            match ready.approval.approve() {
                Ok(()) => {
                    view.shutdown_service_for_quit(cx);
                    window.remove_window();
                    super::close::quit_confirmed(cx);
                }
                Err(error) => {
                    view.cancel_update(id, cx);
                    view.error = Some(error.to_lowercase().into());
                    cx.notify();
                }
            }
        });
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use gpui::{AnyWindowHandle, AppContext, Empty, Entity, TestAppContext};
    use hex_session::service::Service;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::{Duration, Instant};

    struct Approval(Arc<AtomicBool>);
    impl crate::UpdateApproval for Approval {
        fn approve(self: Box<Self>) -> Result<(), String> {
            self.0.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    struct Refusal;
    impl crate::UpdateApproval for Refusal {
        fn approve(self: Box<Self>) -> Result<(), String> {
            Err("fixture helper refused".into())
        }
    }

    #[gpui::test]
    fn cancelled_blocked_and_refused_updates_release_custody_freeze(cx: &mut TestAppContext) {
        for (blocked_custody, helper_refused) in [(false, false), (true, false), (false, true)] {
            let service = Service::new(48_000, 32, 8_000_000).unwrap();
            let deadline = crate::test_wait::hang_deadline();
            let event = loop {
                if let Ok(event) = service.try_event() {
                    break event;
                }
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            };
            let approved = Arc::new(AtomicBool::new(false));
            let visual = cx.add_window(|_, _| Empty);
            let handle: AnyWindowHandle = *visual;
            let editor = cx
                .update_window(handle, |_, window, cx| {
                    let editor = window.replace_root(cx, |window, cx| {
                        EditorView::new(window, cx, service, Err("offline fixture".into()))
                    });
                    editor.update(cx, |view, _| {
                        view.receive(event);
                    });
                    editor
                })
                .unwrap();
            while editor.read_with(cx, |view, _| view.worker_requests_pending > 0) {
                editor.update(cx, |view, cx| {
                    view.tick(cx);
                });
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            cx.update_window(handle, |_, window, cx| {
                editor.update(cx, |view, cx| {
                    let revision = view.state.as_ref().unwrap().revision;
                    view.persistence.update_flow.phase = Phase::Preparing {
                        id: 7,
                        saved: None,
                        discard: true,
                        generation: view.project_generation,
                        revision,
                    };
                    view.persistence.update_flow.ready = Some(UpdateReady {
                        id: 7,
                        approval: if helper_refused {
                            Box::new(Refusal)
                        } else {
                            Box::new(Approval(approved.clone()))
                        },
                    });
                    view.reconcile_update_ready(window, cx);
                    cx.defer_in(window, move |view, _, cx| {
                        assert!(view.persistence.automation_close_preflight.frozen());
                        if blocked_custody || helper_refused {
                            view.tick_automation_close(cx);
                        } else {
                            view.cancel_requested_update(cx);
                            assert!(!view.persistence.automation_close_preflight.frozen());
                        }
                    });
                });
            })
            .unwrap();
            cx.run_until_parked();
            if blocked_custody || helper_refused {
                let mut event = loop {
                    if let Ok(event) = editor.read_with(cx, |view, _| view.service.try_event()) {
                        break event;
                    }
                    assert!(Instant::now() < deadline);
                    std::thread::yield_now();
                };
                // Use the real ordered response and its request/revision identity;
                // the Session owner separately covers each blocked custody state.
                if blocked_custody {
                    event
                        .device_automation_take_complete
                        .as_mut()
                        .unwrap()
                        .progress =
                        hex_session::service::DeviceAutomationTakeProgress::CloseBlocked;
                }
                editor.update(cx, |view, cx| {
                    view.receive(event);
                    view.tick_automation_close(cx);
                });
                cx.run_until_parked();
            }
            assert!(!approved.load(Ordering::SeqCst));
            assert!(editor.read_with(cx, |view, _| matches!(
                view.persistence.update_flow.phase,
                Phase::Idle
            )));
            assert!(editor.read_with(cx, |view, _| {
                !view.persistence.automation_close_preflight.frozen()
            }));
            assert!(editor.read_with(cx, |view, _| view.persistence.update_flow.ready.is_none()));
            assert_eq!(cx.windows().len(), 1);
            cx.update_window(handle, |_, window, _| window.remove_window())
                .unwrap();
        }
    }

    #[gpui::test]
    fn changed_project_refuses_ready_helper_without_approval(cx: &mut TestAppContext) {
        let service = Service::new(48_000, 32, 8_000_000).unwrap();
        let deadline = crate::test_wait::hang_deadline();
        loop {
            if let Ok(event) = service.try_event() {
                assert!(event.error.is_none());
                break;
            }
            assert!(Instant::now() < deadline, "session fixture did not start");
            std::thread::yield_now();
        }
        let _temp_file = crate::test_temp::TestTempFile::new("hex-update-ui-save", "hex");
        let path = _temp_file.path().to_path_buf();
        service.submit(Request::SaveNew(path.clone())).unwrap();
        let state = loop {
            if let Ok(event) = service.try_event() {
                assert!(event.save_complete && event.error.is_none());
                break event.state;
            }
            assert!(Instant::now() < deadline, "session fixture did not save");
            std::thread::yield_now();
        };
        assert!(!state.unsaved && state.document_path.is_some());
        let approved = Arc::new(AtomicBool::new(false));
        let visual = cx.add_window(|_, _| Empty);
        let handle: AnyWindowHandle = *visual;
        let marker = approved.clone();
        let editor: Entity<EditorView> = cx
            .update_window(handle, |_, window, cx| {
                let editor = window.replace_root(cx, |window, cx| {
                    EditorView::new(window, cx, service, Err("offline fixture".into()))
                });
                editor.update(cx, |view, cx| {
                    view.state = Some(state);
                    let actual = view.state.as_ref().unwrap().revision;
                    view.persistence.update_flow.phase = Phase::Preparing {
                        id: 1,
                        saved: Some(SaveCorrelation {
                            request_id: 1,
                            project_generation: view.project_generation,
                            revision: actual + 1,
                        }),
                        discard: false,
                        generation: view.project_generation,
                        revision: actual,
                    };
                    view.persistence.update_flow.ready = Some(UpdateReady {
                        id: 1,
                        approval: Box::new(Approval(marker)),
                    });
                    view.reconcile_update_ready(window, cx);
                });
                editor
            })
            .unwrap();
        cx.run_until_parked();
        assert!(!approved.load(Ordering::SeqCst));
        assert!(editor.read_with(cx, |view, _| matches!(
            view.persistence.update_flow.phase,
            Phase::Idle
        )));
        let marker = approved.clone();
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |view, cx| {
                let revision = view.state.as_ref().unwrap().revision;
                view.persistence.update_flow.phase = Phase::Preparing {
                    id: 2,
                    saved: Some(SaveCorrelation {
                        request_id: 2,
                        project_generation: view.project_generation,
                        revision,
                    }),
                    discard: false,
                    generation: view.project_generation,
                    revision,
                };
                view.mark_theme_save_pending_for_update_test();
                view.persistence.update_flow.ready = Some(UpdateReady {
                    id: 2,
                    approval: Box::new(Approval(marker)),
                });
                view.reconcile_update_ready(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert!(
            !approved.load(Ordering::SeqCst),
            "pending theme save must not approve shutdown"
        );
        assert!(editor.read_with(cx, |view, _| matches!(
            view.persistence.update_flow.phase,
            Phase::Idle
        )));
    }

    #[gpui::test]
    fn save_restart_waits_for_its_save_and_ready_helper(cx: &mut TestAppContext) {
        let service = Service::new(48_000, 32, 8_000_000).unwrap();
        let deadline = crate::test_wait::hang_deadline();
        while service.try_event().is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "save_restart_waits_for_its_save_and_ready_helper: hang guard expired"
            );
            std::thread::yield_now();
        }
        let _temp_file = crate::test_temp::TestTempFile::new("hex-update-ui-success", "hex");
        let path = _temp_file.path().to_path_buf();
        service.submit(Request::SaveNew(path.clone())).unwrap();
        let state = loop {
            if let Ok(event) = service.try_event() {
                assert!(event.save_complete && event.error.is_none());
                break event.state;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "save_restart_waits_for_its_save_and_ready_helper: hang guard expired"
            );
            std::thread::yield_now();
        };
        let (client, worker) = crate::update_channel();
        cx.update(|cx| crate::install_update_client(cx, client));
        let visual = cx.add_window(|_, _| Empty);
        let handle: AnyWindowHandle = *visual;
        let editor: Entity<EditorView> = cx
            .update_window(handle, |_, window, cx| {
                let editor = window.replace_root(cx, |window, cx| {
                    EditorView::new(window, cx, service, Err("offline fixture".into()))
                });
                editor.update(cx, |view, cx| {
                    view.state = Some(state);
                    view.select_update(UpdateAction::SaveAndRestart, cx);
                });
                editor
            })
            .unwrap();
        assert_eq!(
            worker.commands.try_recv().unwrap(),
            UpdateCommand::Select(1)
        );
        worker.publish(UpdateStatus::Selected(1));
        let command = loop {
            editor.update(cx, |view, cx| {
                view.tick(cx);
            });
            if let Ok(command) = worker.commands.try_recv() {
                break command;
            }
            assert!(
                Instant::now() < deadline,
                "save did not reach update preparation"
            );
            std::thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(
            command,
            UpdateCommand::Prepare {
                id: 1,
                action: UpdateAction::SaveAndRestart
            }
        );
        let approved = Arc::new(AtomicBool::new(false));
        assert!(!approved.load(Ordering::SeqCst));
        worker
            .deliver(UpdateReady {
                id: 1,
                approval: Box::new(Approval(approved.clone())),
            })
            .unwrap_or_else(|_| panic!("fixture delivery"));
        worker.publish(UpdateStatus::Ready(1));
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |view, cx| {
                view.tick(cx);
                view.reconcile_update_ready(window, cx);
            });
        })
        .unwrap();
        assert!(
            !approved.load(Ordering::SeqCst),
            "helper approval waits for custody read"
        );
        cx.run_until_parked();
        editor.update(cx, |view, cx| {
            view.tick_automation_close(cx);
        });
        let mut event = loop {
            if let Ok(event) = editor.read_with(cx, |view, _| view.service.try_event()) {
                break event;
            }
            assert!(Instant::now() < deadline, "close hold observation missing");
            std::thread::yield_now();
        };
        // Drive the real close and save paths. The signed Desktop fixture
        // verifies the native producer data at the Session boundary.
        event
            .device_automation_take_complete
            .as_mut()
            .unwrap()
            .progress = hex_session::service::DeviceAutomationTakeProgress::ClosePluginEditor(
            hex_session::service::PluginEditorCloseAdmission::Held {
                admitted_edits: true,
            },
        );
        editor.update(cx, |view, cx| {
            view.receive(event);
            view.tick_automation_close(cx);
        });
        cx.run_until_parked();
        assert!(editor.read_with(cx, |view, _| {
            view.persistence.update_flow.save_under_close_hold.is_some()
        }));
        assert!(!approved.load(Ordering::SeqCst));
        while !approved.load(Ordering::SeqCst) {
            cx.update_window(handle, |_, window, cx| {
                editor.update(cx, |view, cx| {
                    view.tick(cx);
                    view.reconcile_update_ready(window, cx);
                });
            })
            .unwrap();
            cx.run_until_parked();
            assert!(
                Instant::now() < deadline,
                "update custody read did not settle"
            );
            std::thread::yield_now();
        }
        assert!(approved.load(Ordering::SeqCst));
    }

    #[gpui::test]
    fn disconnect_during_update_preparing_and_preflight_cancels_update_without_closing_window(
        cx: &mut TestAppContext,
    ) {
        let (client, worker) = crate::update_channel();
        cx.update(|cx| crate::install_update_client(cx, client));

        // 1. H17: disconnect while update_flow is in Phase::Preparing cancels update cleanly.
        let service = Service::new(48_000, 32, 8_000_000).unwrap();
        let deadline = crate::test_wait::hang_deadline();
        let initial_state = loop {
            if let Ok(event) = service.try_event() {
                break event.state;
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        };
        let visual = cx.add_window(|_, _| Empty);
        let handle: AnyWindowHandle = *visual;
        let editor: Entity<EditorView> = cx
            .update_window(handle, |_, window, cx| {
                let editor = window.replace_root(cx, |window, cx| {
                    EditorView::new(window, cx, service, Err("offline fixture".into()))
                });
                editor.update(cx, |view, _| {
                    view.state = Some(initial_state);
                    view.persistence.update_flow.phase = Phase::Preparing {
                        id: 7,
                        saved: None,
                        discard: false,
                        generation: view.project_generation,
                        revision: 0,
                    };
                    let _ = view.service.shutdown(Duration::from_secs(1));
                });
                editor
            })
            .unwrap();
        editor.update(cx, |view, cx| {
            assert!(view.update_preparing());
            assert!(view.handle_service_disconnected(cx));
            assert!(!view.update_preparing());
            assert!(!view.update_blocks_close());
            assert!(matches!(view.persistence.update_flow.phase, Phase::Idle));
        });
        assert_eq!(
            worker.commands.try_recv().unwrap(),
            UpdateCommand::Cancel(7)
        );
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        assert_eq!(cx.windows().len(), 1);
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();

        // 2. H16: SubmitError::Closed during update automation preflight cancels the
        //    update without triggering begin_automation_close or a close prompt.
        let service2 = Service::new(48_000, 32, 8_000_000).unwrap();
        let initial_state2 = loop {
            if let Ok(event) = service2.try_event() {
                break event.state;
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        };
        let visual2 = cx.add_window(|_, _| Empty);
        let handle2: AnyWindowHandle = *visual2;
        let editor2: Entity<EditorView> = cx
            .update_window(handle2, |_, window, cx| {
                let editor = window.replace_root(cx, |window, cx| {
                    EditorView::new(window, cx, service2, Err("offline fixture".into()))
                });
                editor.update(cx, |view, cx| {
                    view.state = Some(initial_state2);
                    view.persistence.update_flow.phase = Phase::Preparing {
                        id: 9,
                        saved: None,
                        discard: false,
                        generation: view.project_generation,
                        revision: 0,
                    };
                    view.begin_update_automation_close(9, window, cx).unwrap();
                    let _ = view.service.shutdown(Duration::from_secs(1));
                });
                editor
            })
            .unwrap();
        editor2.update(cx, |view, cx| {
            view.tick_automation_close(cx);
        });
        cx.run_until_parked();
        assert_eq!(
            worker.commands.try_recv().unwrap(),
            UpdateCommand::Cancel(9)
        );
        assert!(
            !cx.has_pending_prompt(),
            "update preflight disconnect must not prompt to close the window"
        );
        assert_eq!(
            cx.windows().len(),
            1,
            "update preflight disconnect must not close the window"
        );
        assert!(editor2.read_with(cx, |view, _| matches!(
            view.persistence.update_flow.phase,
            Phase::Idle
        )));
        assert_eq!(
            editor2.read_with(cx, |view, _| view.error.as_deref().map(str::to_owned)),
            Some("project worker stopped · update cancelled".to_owned()),
            "update preflight disconnect must surface the disconnect error banner"
        );
        cx.update_window(handle2, |_, window, _| window.remove_window())
            .unwrap();
    }
}
