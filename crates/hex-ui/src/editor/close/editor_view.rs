use super::super::EditorView;
use super::{
    CloseSafety, PreflightState, QUIT_SHUTDOWN_BOUND, quit_confirmed, quit_refused,
    requires_close_confirmation,
};
use crate::theme;
use gpui::{AppContext, Context, PromptButton, PromptLevel, Window};
use hex_engine::AudioSourceContext;
use hex_session::service::{PluginEditorCloseAdmission, Request, SaveCorrelation};
use std::sync::Arc;
use std::time::Duration;

impl EditorView {
    fn release_automation_close(&mut self, cx: &Context<Self>) {
        let update = self.persistence.automation_close_preflight.update.take();
        self.persistence.automation_close_preflight.state = PreflightState::Idle;
        self.persistence.automation_close_preflight.vst3 = None;
        if let Some(id) = update {
            self.cancel_update(id, cx);
        }
    }

    pub(in crate::editor) fn begin_update_automation_close(
        &mut self,
        id: u64,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if self.persistence.automation_close_preflight.frozen() {
            return Err("another close decision is pending");
        }
        let deadline = std::time::Instant::now()
            .checked_add(Duration::from_secs(5))
            .ok_or("automation safety deadline unavailable")?;
        self.persistence.automation_close_preflight.update = Some(id);
        self.persistence.automation_close_preflight.window = Some(window.window_handle());
        self.persistence.automation_close_preflight.state = PreflightState::Draining {
            quit: false,
            deadline,
        };
        if self.persistence.opening_project {
            let _ = self.cancel_project_open();
        }
        self.wake_poll();
        cx.notify();
        Ok(())
    }
    pub(in crate::editor) fn request_window_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.begin_automation_close(false, window, cx);
        false
    }

    pub(in crate::editor) fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_automation_close(true, window, cx);
    }

    fn begin_automation_close(&mut self, quit: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.persistence.service_disconnected || self.service.startup_failure().is_some() {
            self.handle_service_disconnected(cx);
            if self.persistence.close_prompt_open {
                if quit {
                    quit_refused(cx);
                }
                return;
            }
            if self.state.is_none() {
                self.cancel_browser_sample_playback();
                self.stop();
                if quit {
                    self.shutdown_service_for_quit(cx);
                } else {
                    let _ = self.shutdown_editor_workers(QUIT_SHUTDOWN_BOUND);
                }
                window.remove_window();
                if quit {
                    quit_confirmed(cx);
                }
                return;
            }
            self.show_disconnected_close_prompt(window, cx, quit);
            return;
        }
        if self.persistence.automation_close_preflight.frozen() {
            let quit_already_pending = matches!(
                self.persistence.automation_close_preflight.state,
                PreflightState::Draining { quit: true, .. }
                    | PreflightState::Waiting { quit: true, .. }
                    | PreflightState::Ready { quit: true, .. }
                    | PreflightState::Dispatching { quit: true, .. }
                    | PreflightState::Saving { quit: true, .. }
                    | PreflightState::Held { quit: true, .. }
            );
            if quit && !quit_already_pending {
                quit_refused(cx);
            }
            return;
        }
        if self.update_blocks_close()
            || super::super::device_panel::source_naming(self)
            || self.recording.gain.blocks_edits()
            || self.recording.gain.has_deferred_takes()
            || self.midi_editor.recorder.blocks_edits()
            || self.recording.audio.blocks_edits()
            || self.recording.native_automation.has_deferred_or_busy()
            || self.recording.take_recovery.unresolved()
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.project_open.busy()
            || self.persistence.pending_open_path.is_some()
        {
            self.error =
                Some("finish pending work or recover the automation take before closing".into());
            cx.notify();
            if quit {
                quit_refused(cx);
            }
            return;
        }
        if self.refused_vst3_preview().is_some() {
            self.refuse_close_for_vst3_preview(quit, cx);
            return;
        }
        if !self.prepare_theme_window_close(window, cx) {
            if quit {
                quit_refused(cx);
            }
            return;
        }
        let _ = super::super::device_panel::finalize_controls(self, cx);
        self.finalize_device_gesture_for_close();
        if let Err(reason) = self.finalize_tuning_gesture() {
            self.error = Some(reason.into());
        }
        let Some(deadline) = std::time::Instant::now().checked_add(Duration::from_secs(5)) else {
            self.error = Some("close safety deadline unavailable".into());
            if quit {
                quit_refused(cx);
            }
            return;
        };
        self.persistence.automation_close_preflight.window = Some(window.window_handle());
        self.persistence.automation_close_preflight.state =
            PreflightState::Draining { quit, deadline };
        if self.persistence.opening_project {
            let _ = self.cancel_project_open();
        }
        self.wake_poll();
        cx.notify();
    }

    fn submit_automation_close_query(
        &mut self,
        quit: bool,
        deadline: std::time::Instant,
        cx: &mut Context<Self>,
    ) {
        let Some(revision) = self.state.as_ref().map(|state| state.revision) else {
            self.release_automation_close(cx);
            self.error = Some("project is still loading".into());
            if quit {
                quit_refused(cx);
            }
            cx.notify();
            return;
        };
        let Ok(request) = self.recording.native_automation.reserve_request() else {
            self.release_automation_close(cx);
            self.error = Some("automation request limit reached".into());
            if quit {
                quit_refused(cx);
            }
            cx.notify();
            return;
        };
        self.persistence.automation_close_preflight.state = PreflightState::Waiting {
            request,
            quit,
            generation: self.project_generation,
            revision,
            deadline,
        };
        let attempt = self
            .persistence
            .automation_close_preflight
            .vst3
            .get_or_insert_with(Arc::default);
        match self
            .service
            .submit(hex_session::service::Request::PreparePluginEditorClose {
                request_id: request,
                context: AudioSourceContext {
                    project_generation: self.project_generation,
                    editor_revision: revision,
                },
                attempt: Arc::downgrade(attempt),
            }) {
            Ok(()) => {
                self.wake_poll();
            }
            Err(hex_session::service::SubmitError::Closed(_)) => {
                let is_update = self.persistence.automation_close_preflight.update.is_some();
                let handle = self.persistence.automation_close_preflight.window;
                self.release_automation_close(cx);
                self.handle_service_disconnected(cx);
                if is_update {
                    if self.error.is_none() {
                        self.error = Some("project worker stopped · update cancelled".into());
                    }
                    if quit {
                        quit_refused(cx);
                    }
                } else if let Some(handle) = handle {
                    let editor = cx.entity();
                    cx.spawn(async move |_, cx| {
                        let updated = cx.update_window(handle, move |_, window, cx| {
                            editor.update(cx, |view, cx| {
                                view.begin_automation_close(quit, window, cx);
                            });
                        });
                        if updated.is_err() && quit {
                            let _ = cx.update(|cx| quit_refused(cx));
                        }
                    })
                    .detach();
                } else if quit {
                    quit_refused(cx);
                }
            }
            Err(_) => {
                self.release_automation_close(cx);
                self.error = Some("automation safety check unavailable · close cancelled".into());
                if quit {
                    quit_refused(cx);
                }
            }
        }
        cx.notify();
    }

    pub(in crate::editor) fn observe_automation_close(
        &mut self,
        event: &hex_session::service::Event,
    ) {
        // Continue through the normal final safety check only for our
        // exact, durable save. A format warning can still lead to Save As.
        if let PreflightState::Saving { quit, correlation } =
            self.persistence.automation_close_preflight.state
            && event.save_complete
            && event.save_correlation == Some(correlation)
            && !event.save_confirmation_required
            && event.error.is_none()
            && !event.state.unsaved
            && event.state.revision == correlation.revision
        {
            self.persistence.automation_close_preflight.state = PreflightState::Ready {
                request: correlation.request_id,
                quit,
                generation: correlation.project_generation,
                revision: correlation.revision,
                safety: CloseSafety::Safe {
                    admitted_edits: false,
                },
            };
        }
        let Some(completion) = event.device_automation_take_complete.as_ref() else {
            return;
        };
        use hex_session::service::{
            DeviceAutomationTakeProgress as Progress, RetiringEditorCloseBlocker,
        };
        let safety = match (&event.error, &completion.progress) {
            (
                None,
                Progress::ClosePluginEditor(PluginEditorCloseAdmission::Held { admitted_edits }),
            ) => CloseSafety::Safe {
                admitted_edits: *admitted_edits,
            },
            (None, Progress::ClosePluginEditor(PluginEditorCloseAdmission::Pending)) => {
                CloseSafety::EditorTransferring
            }
            (None, Progress::ClosePluginEditor(PluginEditorCloseAdmission::Refused)) => {
                CloseSafety::EditorAdmissionRefused
            }
            (None, Progress::CloseRetiringEditor(RetiringEditorCloseBlocker::Transferring)) => {
                CloseSafety::EditorTransferring
            }
            (None, Progress::CloseRetiringEditor(RetiringEditorCloseBlocker::Unresolved)) => {
                CloseSafety::EditorUnresolved
            }
            _ => CloseSafety::AutomationBlocked,
        };
        self.persistence.automation_close_preflight.observe(
            completion.request_id,
            safety,
            self.project_generation,
            event.state.revision,
        );
        self.persistence.project_open.observe_preflight(
            completion.request_id,
            safety,
            self.project_generation,
            event.state.revision,
        );
    }

    fn refuse_close_for_vst3_preview(&mut self, quit: bool, cx: &mut Context<Self>) {
        self.error = Some(
            "close cancelled · press esc to cancel the refused vst3 edit, then save again".into(),
        );
        if quit {
            quit_refused(cx);
        }
        cx.notify();
    }

    pub(in crate::editor) fn tick_automation_close(&mut self, cx: &mut Context<Self>) -> bool {
        if let PreflightState::Draining { quit, .. } =
            self.persistence.automation_close_preflight.state
            && self.refused_vst3_preview().is_some()
        {
            self.release_automation_close(cx);
            self.refuse_close_for_vst3_preview(quit, cx);
            return true;
        }
        if let PreflightState::Draining { quit, deadline }
        | PreflightState::Waiting { quit, deadline, .. } =
            self.persistence.automation_close_preflight.state
            && std::time::Instant::now() >= deadline
        {
            self.release_automation_close(cx);
            self.error = Some("close safety check timed out · close cancelled".into());
            if quit {
                quit_refused(cx);
            }
            return true;
        }
        if let PreflightState::Draining { quit, deadline } =
            self.persistence.automation_close_preflight.state
            && self.pending_requests.is_empty()
            && self.worker_requests_pending == 0
            && !self.device_gesture_pending()
            && !self.recording.native_automation.has_deferred_or_busy()
            && !self.recording.gain.has_deferred_takes()
            && !self.recording.take_recovery.unresolved()
            && self.settings.tuning.client.snapshot().is_none()
        {
            self.submit_automation_close_query(quit, deadline, cx);
            return true;
        }
        if let PreflightState::Ready {
            request,
            quit,
            generation,
            revision,
            safety,
        } = self.persistence.automation_close_preflight.state
        {
            let Some(handle) = self.persistence.automation_close_preflight.window else {
                self.release_automation_close(cx);
                if quit {
                    quit_refused(cx);
                }
                self.error = Some("close window unavailable · close cancelled".into());
                return true;
            };
            self.persistence.automation_close_preflight.state = PreflightState::Dispatching {
                request,
                quit,
                generation,
                revision,
                safety,
            };
            let editor = cx.entity();
            let error_editor = editor.clone();
            cx.spawn(async move |_, cx| {
                if cx
                    .update_window(handle, move |_, window, cx| {
                        editor.update(cx, |view, cx| {
                            view.finish_automation_close(request, window, cx)
                        });
                    })
                    .is_err()
                {
                    let _ = cx.update(|cx| {
                        error_editor.update(cx, |view, cx| {
                            view.release_automation_close(cx);
                            view.error = Some("close window unavailable · close cancelled".into());
                            cx.notify();
                        });
                        if quit {
                            quit_refused(cx);
                        }
                    });
                }
            })
            .detach();
            return true;
        }
        if self.cancel_inactive_close_save(cx) {
            return true;
        }
        if let PreflightState::Held { quit, .. } = self.persistence.automation_close_preflight.state
            && !self.persistence.close_prompt_open
            && !self.update_preparing()
        {
            self.release_automation_close(cx);
            if quit {
                quit_refused(cx);
            }
        }
        false
    }

    pub(in crate::editor) fn automation_close_disconnected(
        &mut self,
        cx: &mut Context<Self>,
    ) -> bool {
        let quit = match self.persistence.automation_close_preflight.state {
            PreflightState::Draining { quit, .. }
            | PreflightState::Waiting { quit, .. }
            | PreflightState::Ready { quit, .. }
            | PreflightState::Dispatching { quit, .. }
            | PreflightState::Saving { quit, .. }
            | PreflightState::Held { quit, .. } => quit,
            PreflightState::Idle => return false,
        };
        self.release_automation_close(cx);
        self.error = Some("project worker stopped · close cancelled".into());
        if quit {
            quit_refused(cx);
        }
        true
    }

    fn finish_automation_close(
        &mut self,
        request: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let PreflightState::Dispatching {
            request: current,
            quit,
            generation,
            revision,
            safety,
        } = self.persistence.automation_close_preflight.state
        else {
            return;
        };
        if current != request {
            return;
        }
        let valid = matches!(safety, CloseSafety::Safe { .. })
            && self
                .persistence
                .automation_close_preflight
                .native_hold_valid()
            && self.project_generation == generation
            && self
                .state
                .as_ref()
                .is_some_and(|state| state.revision == revision)
            && self.pending_requests.is_empty()
            && self.worker_requests_pending == 0
            && !self.any_recording_blocks_edits()
            && !self.recording.gain.has_deferred_takes()
            && !self.recording.take_recovery.unresolved()
            && !self.device_gesture_pending();
        if !valid {
            self.release_automation_close(cx);
            if matches!(safety, CloseSafety::AutomationBlocked | CloseSafety::Stale) {
                self.probe_failed_plugin_automation();
            }
            let reason = match safety {
                CloseSafety::EditorUnresolved => {
                    "original vst3 editor changes need recovery · close cancelled"
                }
                CloseSafety::EditorAdmissionRefused | CloseSafety::Safe { .. } => {
                    "vst3 editor or project changed · close cancelled"
                }
                _ => "automation take needs recovery or pending work changed · close cancelled",
            };
            self.error = Some(reason.into());
            if quit {
                quit_refused(cx);
            }
            cx.notify();
            return;
        }
        self.persistence.automation_close_preflight.state = PreflightState::Held {
            quit,
            context: AudioSourceContext {
                project_generation: generation,
                editor_revision: revision,
            },
            admitted_edits: matches!(
                safety,
                CloseSafety::Safe {
                    admitted_edits: true
                }
            ),
        };
        if self.persistence.automation_close_preflight.update.is_some() {
            self.reconcile_update_ready(window, cx);
            cx.notify();
            return;
        }
        if self.requires_close_confirmation(cx)
            || self
                .persistence
                .automation_close_preflight
                .admitted_vst3_edits()
        {
            self.show_close_prompt(window, cx, quit, request);
        } else if self.prepare_update_quit(false, cx) {
            // Keep the admission freeze until update preparation succeeds or fails.
        } else {
            self.cancel_browser_sample_playback();
            self.stop();
            if quit {
                self.shutdown_service_for_quit(cx);
            } else {
                let _ = self.shutdown_editor_workers(QUIT_SHUTDOWN_BOUND);
            }
            window.remove_window();
            if quit {
                quit_confirmed(cx);
            }
        }
    }

    /// Stop and join editor-held `hex-audio` and `hex-session` auxiliary workers
    /// (rolling history, take writers, audio input setup, waveform overrange)
    /// within `timeout`.
    pub(in crate::editor) fn shutdown_editor_workers(&mut self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now().checked_add(timeout);
        let remaining = || {
            deadline
                .and_then(|d| d.checked_duration_since(std::time::Instant::now()))
                .unwrap_or(Duration::ZERO)
        };
        if let Some(audio) = self.audio.as_mut() {
            audio.control.stop_rolling_recording();
            audio.control.stop_sample_recording();
        }
        let mut ok = true;
        ok &= self.device_panel.sample_recorder.shutdown(remaining());
        ok &= self.recording.audio.shutdown(remaining());
        ok &= self
            .timeline_caches
            .waveform_geometry_cache
            .shutdown_overrange(remaining());
        ok &= self
            .audio_detail
            .waveform_geometry_cache
            .shutdown_overrange(remaining());
        ok
    }

    /// Join the auxiliary audio/waveform workers and the session/export workers
    /// within [`QUIT_SHUTDOWN_BOUND`] before a confirmed quit. A timeout is logged
    /// and quitting continues; the workers stay signalled.
    pub(in crate::editor) fn shutdown_service_for_quit(&mut self, cx: &mut Context<Self>) {
        let deadline = std::time::Instant::now().checked_add(QUIT_SHUTDOWN_BOUND);
        let remaining = || {
            deadline
                .and_then(|d| d.checked_duration_since(std::time::Instant::now()))
                .unwrap_or(Duration::ZERO)
        };
        if !self.shutdown_editor_workers(remaining()) {
            let error = "editor background workers did not stop within quit timeout";
            eprintln!("hex: {error}");
            if let Some(unavailable) =
                crate::diagnostics::record_state(cx, "quit shutdown incomplete", Some(error))
            {
                eprintln!("{unavailable}");
            }
        }
        if let Err(error) = self.service.shutdown(remaining()) {
            let error = error.to_string();
            eprintln!("hex: {error}");
            if let Some(unavailable) =
                crate::diagnostics::record_state(cx, "quit shutdown incomplete", Some(&error))
            {
                eprintln!("{unavailable}");
            }
        }
    }

    fn requires_close_confirmation(&self, cx: &Context<Self>) -> bool {
        requires_close_confirmation(
            self.state.as_ref().is_some_and(|state| state.unsaved),
            self.worker_requests_pending,
            self.pending_requests.len(),
            self.interaction.duplicate_intent.is_pending(),
            self.persistence.opening_project,
            self.persistence.export_pending,
            self.device_gesture_pending()
                || self.device_panel.pending_plugin_effect.is_some()
                || self.device_panel.has_pending_draft(cx)
                || self.settings.tuning.client.snapshot().is_some(),
        )
    }

    fn finalize_device_gesture_for_close(&mut self) {
        if self.device_panel.gesture.has_pending_terminal() {
            return;
        }
        if self.device_panel.gesture.snapshot().is_some() {
            match self.device_panel.gesture.finish_current() {
                Ok(()) => {
                    self.pump_device_gesture();
                }
                Err(error) => {
                    self.error = Some(error.into());
                }
            }
        }
    }

    fn show_disconnected_close_prompt(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        quit: bool,
    ) {
        self.invalidate_prepared_seek();
        self.persistence.close_prompt_open = true;
        let answer = window.prompt(
            PromptLevel::Warning,
            &crate::theme::text("close hex without project worker?"),
            Some(&crate::theme::text(
                "the project worker stopped. unsaved changes cannot be saved.",
            )),
            &[
                PromptButton::cancel(crate::theme::text("cancel")),
                PromptButton::new(crate::theme::text("close")),
            ],
            cx,
        );
        let handle = window.window_handle();
        let editor = cx.entity();
        let error_editor = editor.clone();
        cx.spawn(async move |_, cx| {
            let confirmed = answer.await.ok() == Some(1);
            if let Err(error) = cx.update_window(handle, move |_, window, cx| {
                editor.update(cx, |view, cx| {
                    view.persistence.close_prompt_open = false;
                    if confirmed {
                        view.cancel_plugin_effect();
                        view.cancel_browser_sample_playback();
                        if let Some(control) = &view.persistence.export_control {
                            control.cancel();
                        }
                        view.stop();
                        if quit {
                            view.shutdown_service_for_quit(cx);
                        } else {
                            let _ = view.shutdown_editor_workers(QUIT_SHUTDOWN_BOUND);
                        }
                    } else {
                        if quit {
                            quit_refused(cx);
                        }
                        cx.notify();
                    }
                });
                drop(editor);
                if confirmed {
                    window.remove_window();
                    if quit {
                        quit_confirmed(cx);
                    }
                }
            }) {
                eprintln!("hex: could not handle disconnected close prompt: {error}");
                let _ = cx.update(|cx| {
                    error_editor.update(cx, |view, _| {
                        view.persistence.close_prompt_open = false;
                    });
                    if quit {
                        quit_refused(cx);
                    }
                });
            }
        })
        .detach();
    }

    pub(in crate::editor) fn cancel_inactive_close_save(&mut self, cx: &mut Context<Self>) -> bool {
        // A cancelled picker or failed save has no continuation. Release
        // the close hold so a later independent save cannot close the window.
        if let PreflightState::Saving { quit, .. } =
            self.persistence.automation_close_preflight.state
            && !self.persistence.saving_project
            && !self.persistence.save_dialog_open
        {
            self.release_automation_close(cx);
            if quit {
                quit_refused(cx);
            }
            return true;
        }
        false
    }

    pub(in crate::editor) fn submit_project_save(&mut self, request: Request) -> bool {
        let PreflightState::Saving { correlation, .. } =
            self.persistence.automation_close_preflight.state
        else {
            return self.enqueue_device_barrier(request);
        };
        if !self
            .persistence
            .automation_close_preflight
            .native_hold_valid()
            || self.project_generation != correlation.project_generation
            || self
                .state
                .as_ref()
                .is_none_or(|state| state.revision != correlation.revision)
            || self.worker_requests_pending != 0
            || !self.pending_requests.is_empty()
            || self.device_gesture_pending()
            || self.any_recording_blocks_edits()
        {
            self.error = Some("project changed · save and close cancelled".into());
            return false;
        }
        if self
            .service
            .submit_correlated_save(request, correlation)
            .is_err()
        {
            self.error = Some("could not start save · close cancelled".into());
            return false;
        }
        self.worker_submitted();
        true
    }

    fn show_close_prompt(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        quit: bool,
        request: u64,
    ) {
        self.invalidate_prepared_seek();
        self.persistence.close_prompt_open = true;
        let plugin_edits = self
            .persistence
            .automation_close_preflight
            .admitted_vst3_edits();
        let can_save = plugin_edits || self.state.as_ref().is_some_and(|state| state.unsaved);
        let buttons = [
            PromptButton::new(theme::text("save")),
            PromptButton::cancel(theme::text("cancel")),
            PromptButton::new(theme::text("discard")),
        ];
        let first = usize::from(!can_save);
        let title = if can_save {
            "save changes before closing?"
        } else {
            "discard pending work?"
        };
        let detail = if self.persistence.export_pending {
            "discarding pending work may interrupt the export."
        } else if plugin_edits {
            "vst3 editor changes may be unsaved."
        } else {
            "discarding changes will lose unsaved work."
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &theme::text(title),
            Some(&theme::text(detail)),
            &buttons[first..],
            cx,
        );
        // The window can retain its bootstrap handle type after replace_root.
        // Update the editor entity directly instead of downcasting that
        // handle, otherwise the dialog opens but its answer is never consumed.
        let handle = window.window_handle();
        // Keep the prompt's editor alive until its answer is handled. Closing
        // the confirmed window must not depend on a weak entity update succeeding.
        let editor = cx.entity();
        let error_editor = editor.clone();
        cx.spawn(async move |_, cx| {
            let choice = answer.await.ok().map(|index| index + first);
            if let Err(error) = cx.update_window(handle, move |_, window, cx| {
                let (discard, preparing_update) = editor.update(cx, |view, cx| {
                    view.persistence.close_prompt_open = false;
                    let held = view
                        .state
                        .as_ref()
                        .map(|state| AudioSourceContext {
                            project_generation: view.project_generation,
                            editor_revision: state.revision,
                        })
                        .filter(|context| {
                            view.persistence
                                .automation_close_preflight
                                .held_for(*context)
                        });
                    if choice == Some(0)
                        && let Some(context) = held
                    {
                        view.persistence.automation_close_preflight.state =
                            PreflightState::Saving {
                                quit,
                                correlation: SaveCorrelation {
                                    request_id: request,
                                    project_generation: context.project_generation,
                                    revision: context.editor_revision,
                                },
                            };
                        view.save_project(cx);
                        view.cancel_inactive_close_save(cx);
                        view.wake_poll();
                        cx.notify();
                        return (false, false);
                    }
                    let discard = choice == Some(2) && held.is_some();
                    if discard {
                        if view.update_armed() {
                            return (true, view.prepare_update_quit(true, cx));
                        }
                        view.cancel_plugin_effect();
                        view.cancel_browser_sample_playback();
                        if let Some(control) = &view.persistence.export_control {
                            control.cancel();
                        }
                        view.stop();
                        if quit {
                            view.shutdown_service_for_quit(cx);
                        } else {
                            let _ = view.shutdown_editor_workers(QUIT_SHUTDOWN_BOUND);
                        }
                    } else {
                        view.release_automation_close(cx);
                        if quit {
                            quit_refused(cx);
                        }
                        if matches!(choice, Some(0 | 2)) {
                            view.error =
                                Some("vst3 editor or project changed · close cancelled".into());
                        }
                        cx.notify();
                    }
                    (discard, false)
                });
                // Release the prompt's extra handle inside this app update,
                // so removing the last window also flushes editor/Service drops.
                drop(editor);
                if discard && !preparing_update {
                    window.remove_window();
                    if quit {
                        quit_confirmed(cx);
                    }
                }
            }) {
                // A window that was already removed needs no second close.
                // Other lifecycle failures must be observable during diagnosis.
                eprintln!("hex: could not handle close prompt: {error}");
                let _ = cx.update(|cx| {
                    error_editor.update(cx, |view, cx| view.release_automation_close(cx));
                    if quit {
                        quit_refused(cx);
                    }
                });
            }
        })
        .detach();
    }
}
