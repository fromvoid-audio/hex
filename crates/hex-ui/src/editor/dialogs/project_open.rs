//! One captured New/Open destination across preparation, confirmation and a canonical save.
use super::super::EditorView;
use super::super::close::CloseSafety;
use crate::theme;
use gpui::{AppContext, Context, PromptButton, PromptLevel, Window};
use hex_engine::AudioSourceContext;
use hex_session::DocumentAudioMode;
use hex_session::service::PluginEditorCloseAttempt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone)]
enum Destination {
    New,
    Open(PathBuf),
}

#[derive(Clone)]
struct Intent {
    destination: Destination,
    mode: DocumentAudioMode,
    generation: u64,
    revision: u64,
    serial: u64,
}

impl Intent {
    fn action_label(&self) -> &'static str {
        match self.destination {
            Destination::New => "new project",
            Destination::Open(_) => "open",
        }
    }
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Picker {
        generation: u64,
        serial: u64,
    },
    PreparingNew {
        mode: DocumentAudioMode,
        generation: u64,
        serial: u64,
    },
    Preflighting {
        intent: Intent,
        request: u64,
        deadline: Instant,
    },
    PreflightRetry {
        intent: Intent,
        deadline: Instant,
    },
    PreflightReady {
        intent: Intent,
        safety: CloseSafety,
    },
    Confirming(Intent),
    Saving(Intent),
}

#[derive(Default)]
pub(in crate::editor) struct State {
    phase: Phase,
    serial: u64,
    vst3: Option<Arc<PluginEditorCloseAttempt>>,
}

impl State {
    pub(in crate::editor) fn busy(&self) -> bool {
        !matches!(self.phase, Phase::Idle)
    }
    pub(in crate::editor) fn waiting(&self) -> bool {
        matches!(
            self.phase,
            Phase::Preflighting { .. }
                | Phase::PreflightRetry { .. }
                | Phase::PreflightReady { .. }
        )
    }
    pub(in crate::editor) fn permits_save(&self) -> bool {
        matches!(self.phase, Phase::Saving(_))
    }
    fn native_hold_valid(&self) -> bool {
        self.vst3.as_ref().is_some_and(|owner| owner.is_valid())
    }
    fn clear_hold(&mut self) {
        self.vst3 = None;
    }
    fn next(&mut self) -> Option<u64> {
        self.serial = self.serial.checked_add(1)?;
        Some(self.serial)
    }
    pub(in crate::editor) fn observe_preflight(
        &mut self,
        request_id: u64,
        safety: CloseSafety,
        observed_generation: u64,
        observed_revision: u64,
    ) {
        let Phase::Preflighting {
            request, deadline, ..
        } = self.phase
        else {
            return;
        };
        if request_id != request {
            return;
        }
        let Phase::Preflighting { intent, .. } = std::mem::take(&mut self.phase) else {
            return;
        };
        let safety =
            if observed_generation == intent.generation && observed_revision == intent.revision {
                safety
            } else {
                CloseSafety::Stale
            };
        self.phase = if safety == CloseSafety::EditorTransferring {
            Phase::PreflightRetry { intent, deadline }
        } else {
            Phase::PreflightReady { intent, safety }
        };
    }
}

impl EditorView {
    fn next_open_serial(&mut self) -> Option<u64> {
        let serial = self.persistence.project_open.next();
        if serial.is_none() {
            self.cancel_open_after_save();
            self.error = Some("project request identity limit reached".into());
        }
        serial
    }

    pub(in crate::editor) fn start_open_picker(&mut self) -> Option<(u64, u64)> {
        if self.console_pass_blocks_replacement() {
            return None;
        }
        if self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.saving_project
            || self.persistence.save_dialog_open
            || self.any_recording_blocks_edits()
            || self.persistence.project_open.busy()
            || self.persistence.pending_open_path.is_some()
        {
            self.error =
                Some("finish the current project action before opening another project".into());
            return None;
        }
        let serial = self.next_open_serial()?;
        let generation = self.project_generation;
        self.persistence.project_open.phase = Phase::Picker { generation, serial };
        Some((generation, serial))
    }

    pub(in crate::editor) fn open_picker_is_current(&self, generation: u64, serial: u64) -> bool {
        self.project_generation == generation
            && matches!(self.persistence.project_open.phase,
            Phase::Picker { generation: active_generation, serial: active_serial }
                if active_generation == generation && active_serial == serial)
    }

    pub(in crate::editor) fn finish_open_picker(&mut self, generation: u64, serial: u64) -> bool {
        let matches = matches!(self.persistence.project_open.phase, Phase::Picker { generation: active_generation, serial: active_serial } if active_generation == generation && active_serial == serial);
        if !matches {
            return false;
        }
        self.persistence.project_open.phase = Phase::Idle;
        if self.project_generation != generation {
            self.status = "open cancelled because project changed".into();
            return false;
        }
        true
    }

    pub(in crate::editor) fn queue_new_project(&mut self, mode: DocumentAudioMode) {
        let Some(serial) = self.next_open_serial() else {
            return;
        };
        self.cancel_duplicate_chain();
        self.persistence.project_open.phase = Phase::PreparingNew {
            mode,
            generation: self.project_generation,
            serial,
        };
        self.status = "preparing new project".into();
        self.error = None;
    }

    /// A refused admitted edit/finalization cannot be followed by a new-document
    /// prompt that would silently leave that work behind.
    pub(in crate::editor) fn cancel_new_preparation(&mut self) -> bool {
        if !matches!(
            self.persistence.project_open.phase,
            Phase::PreparingNew { .. }
        ) {
            return false;
        }
        self.cancel_open_after_save();
        self.status = "new project cancelled".into();
        true
    }

    fn submit_project_open_preflight(
        &mut self,
        intent: Intent,
        deadline: Instant,
        cx: &mut Context<Self>,
    ) {
        let Ok(request) = self.recording.native_automation.reserve_request() else {
            self.cancel_open_after_save();
            self.error = Some("automation request limit reached".into());
            cx.notify();
            return;
        };
        let attempt = self
            .persistence
            .project_open
            .vst3
            .get_or_insert_with(Arc::default);
        let context = AudioSourceContext {
            project_generation: intent.generation,
            editor_revision: intent.revision,
        };
        match self
            .service
            .submit(hex_session::service::Request::PreparePluginEditorClose {
                request_id: request,
                context,
                attempt: Arc::downgrade(attempt),
            }) {
            Ok(()) => {}
            Err(hex_session::service::SubmitError::Closed(_)) => {
                let label = intent.action_label();
                self.cancel_open_after_save();
                self.handle_service_disconnected(cx);
                self.error = Some(format!("project worker stopped · {label} cancelled").into());
                cx.notify();
                return;
            }
            Err(_) => {
                let label = intent.action_label();
                self.cancel_open_after_save();
                self.error =
                    Some(format!("project safety check unavailable · {label} cancelled").into());
                cx.notify();
                return;
            }
        }
        self.persistence.project_open.phase = Phase::Preflighting {
            intent,
            request,
            deadline,
        };
        self.wake_poll();
        cx.notify();
    }

    pub(in crate::editor) fn tick_project_open(&mut self, cx: &mut Context<Self>) -> bool {
        match &self.persistence.project_open.phase {
            Phase::Preflighting {
                intent, deadline, ..
            }
            | Phase::PreflightRetry { intent, deadline }
                if Instant::now() >= *deadline =>
            {
                let label = intent.action_label();
                self.cancel_open_after_save();
                self.error =
                    Some(format!("project safety check timed out · {label} cancelled").into());
                return true;
            }
            Phase::PreflightRetry { .. }
                if self.worker_requests_pending == 0
                    && self.pending_requests.is_empty()
                    && !self.device_gesture_pending() =>
            {
                if let Phase::PreflightRetry { intent, deadline } =
                    std::mem::take(&mut self.persistence.project_open.phase)
                {
                    self.submit_project_open_preflight(intent, deadline, cx);
                    return true;
                }
            }
            Phase::PreflightReady { .. } => return true,
            _ => {}
        }
        false
    }

    pub(in crate::editor) fn reconcile_project_open(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        // Preferences and the first worker snapshot can arrive in either order. Consume
        // the launch intent once, even if a manual action or an edit won the race.
        if let Some(state) = &self.state
            && std::mem::take(&mut self.settings.recent_projects.startup_pending)
            && self.persistence.project_open.serial == 0
            && self.persistence.pending_open_path.is_none()
            && self.project_generation == 0
            && state.document_path.is_none()
            && !state.unsaved
            && !state.can_undo
            && !state.can_redo
            && !self.edit_pending()
            && !self.persistence.automation_close_preflight.frozen()
            && let Some(path) = self.settings.recent_projects.projects.paths().first()
        {
            self.choose_project(path.clone(), DocumentAudioMode::Resident);
        }
        if matches!(
            self.persistence.project_open.phase,
            Phase::PreflightReady { .. }
        ) {
            let Phase::PreflightReady { intent, safety } =
                std::mem::take(&mut self.persistence.project_open.phase)
            else {
                return;
            };
            let valid = matches!(safety, CloseSafety::Safe { .. })
                && self.persistence.project_open.native_hold_valid()
                && self.project_generation == intent.generation
                && self
                    .state
                    .as_ref()
                    .is_some_and(|state| state.revision == intent.revision)
                && self.pending_requests.is_empty()
                && self.worker_requests_pending == 0
                && !self.recording.native_automation.has_deferred_or_busy()
                && !self.recording.gain.has_deferred_takes()
                && !self.recording.take_recovery.unresolved()
                && !self.device_gesture_pending();
            if !valid {
                let label = intent.action_label();
                self.cancel_open_after_save();
                if matches!(safety, CloseSafety::AutomationBlocked | CloseSafety::Stale) {
                    self.probe_failed_plugin_automation();
                }
                let reason = match safety {
                    CloseSafety::EditorUnresolved => {
                        format!("original vst3 editor changes need recovery · {label} cancelled")
                    }
                    CloseSafety::EditorAdmissionRefused | CloseSafety::Safe { .. } => {
                        format!("vst3 editor or project changed · {label} cancelled")
                    }
                    _ => format!(
                        "automation take needs recovery or pending work changed · {label} cancelled"
                    ),
                };
                self.error = Some(reason.into());
                cx.notify();
                return;
            }
            let admitted_vst3_edits = matches!(
                safety,
                CloseSafety::Safe {
                    admitted_edits: true
                }
            );
            self.persistence.project_open.phase = Phase::Confirming(intent.clone());
            cx.defer_in(window, move |view, window, cx| {
                view.confirm_selected_open(intent, admitted_vst3_edits, window, cx)
            });
            return;
        }
        let queued_new = match self.persistence.project_open.phase {
            Phase::PreparingNew {
                mode,
                generation,
                serial,
            } => Some((mode, generation, serial)),
            _ => None,
        };
        if (self.persistence.project_open.busy() && queued_new.is_none())
            || (queued_new.is_none() && self.persistence.pending_open_path.is_none())
            || self.worker_requests_pending != 0
            || !self.pending_requests.is_empty()
            || self.device_gesture_pending()
            || self.settings.tuning.client.has_pending_requests()
            || self.persistence.saving_project
            || self.persistence.save_dialog_open
            || self.persistence.close_prompt_open
            || self.persistence.automation_close_preflight.frozen()
        {
            return;
        }
        let Some(revision) = self.state.as_ref().map(|state| state.revision) else {
            return;
        };
        let intent = if let Some((mode, generation, serial)) = queued_new {
            if generation != self.project_generation {
                self.cancel_open_after_save();
                self.status = "new project cancelled because project changed".into();
                return;
            }
            Intent {
                destination: Destination::New,
                mode,
                generation,
                revision,
                serial,
            }
        } else {
            let Some(path) = self.persistence.pending_open_path.take() else {
                return;
            };
            let Some(serial) = self.next_open_serial() else {
                cx.notify();
                return;
            };
            Intent {
                destination: Destination::Open(path),
                mode: self
                    .persistence
                    .pending_open_mode
                    .take()
                    .unwrap_or(DocumentAudioMode::Resident),
                generation: self.project_generation,
                revision,
                serial,
            }
        };
        let Some(deadline) = Instant::now().checked_add(Duration::from_secs(5)) else {
            self.cancel_open_after_save();
            self.error = Some("project safety deadline unavailable".into());
            cx.notify();
            return;
        };
        self.submit_project_open_preflight(intent, deadline, cx);
    }

    fn begin_selected_project(&mut self, intent: Intent, cx: &mut Context<Self>) {
        self.persistence.project_open.clear_hold();
        match intent.destination {
            Destination::New => self.begin_new_project(intent.mode),
            Destination::Open(path) => self.begin_open(path, intent.mode, cx),
        }
    }

    fn current_open_intent(&self, intent: &Intent) -> bool {
        self.project_generation == intent.generation
            && matches!(&self.persistence.project_open.phase,
            Phase::Confirming(active) | Phase::Saving(active) if active.serial == intent.serial)
    }

    fn confirm_selected_open(
        &mut self,
        intent: Intent,
        admitted_vst3_edits: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.current_open_intent(&intent) {
            return;
        }
        if !self.persistence.project_open.native_hold_valid()
            || self
                .state
                .as_ref()
                .is_none_or(|state| state.revision != intent.revision)
        {
            self.cancel_open_after_save();
            self.error = Some(
                format!(
                    "vst3 editor or project changed · {} cancelled",
                    intent.action_label()
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let dirty = self.state.as_ref().is_some_and(|state| state.unsaved)
            || admitted_vst3_edits
            || self.persistence.export_pending
            || self.device_panel.pending_plugin_effect.is_some()
            || self.settings.tuning.client.snapshot().is_some();
        if !dirty {
            self.persistence.project_open.phase = Phase::Idle;
            self.begin_selected_project(intent, cx);
            cx.notify();
            return;
        }
        let (title, detail) = match &intent.destination {
            Destination::New => (
                "save changes before creating a new project?",
                if admitted_vst3_edits {
                    "vst3 editor changes may be unsaved. save keeps the current project before creating a new one."
                } else {
                    "save keeps the current project before creating a new one. don't save discards unsaved changes after the new project is prepared."
                },
            ),
            Destination::Open(_) => (
                "save changes before opening another project?",
                if admitted_vst3_edits {
                    "vst3 editor changes may be unsaved. save keeps the current project before opening the selected file."
                } else {
                    "save keeps the current project before opening the selected file. don't save discards unsaved changes only after the selected file loads successfully."
                },
            ),
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &theme::text(title),
            Some(&theme::text(detail)),
            &[
                PromptButton::new(theme::text("save")),
                PromptButton::new(theme::text("don't save")),
                PromptButton::cancel(theme::text("cancel")),
            ],
            cx,
        );
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let answer = answer.await.ok();
            let _ = cx.update_window(handle, |_, window, cx| {
                let _ = this.update(cx, |view, cx| {
                    if !view.current_open_intent(&intent) {
                        return;
                    }
                    if window.focused(cx).is_none() {
                        view.focus.focus(window);
                    }
                    if !view.persistence.project_open.native_hold_valid()
                        || view
                            .state
                            .as_ref()
                            .is_none_or(|state| state.revision != intent.revision)
                    {
                        view.cancel_open_after_save();
                        view.error = Some(
                            format!(
                                "vst3 editor or project changed · {} cancelled",
                                intent.action_label()
                            )
                            .into(),
                        );
                    } else {
                        match answer {
                            Some(0) => {
                                view.persistence.project_open.phase = Phase::Saving(intent);
                                view.save_project(cx);
                                if !view.persistence.saving_project
                                    && !view.persistence.save_dialog_open
                                {
                                    view.cancel_open_after_save();
                                }
                            }
                            Some(1) => {
                                view.persistence.project_open.phase = Phase::Idle;
                                view.begin_selected_project(intent, cx);
                            }
                            _ => {
                                view.cancel_open_after_save();
                                view.status = format!("{} cancelled", intent.action_label());
                            }
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(in crate::editor) fn cancel_open_after_save(&mut self) {
        self.persistence.project_open.phase = Phase::Idle;
        self.persistence.project_open.clear_hold();
        self.persistence.pending_open_path = None;
        self.persistence.pending_open_mode = None;
    }

    pub(in crate::editor) fn complete_open_save(
        &mut self,
        succeeded: bool,
        revision: u64,
        cx: &mut Context<Self>,
    ) {
        let Phase::Saving(intent) = &self.persistence.project_open.phase else {
            return;
        };
        let hold_ok = self
            .persistence
            .project_open
            .vst3
            .as_ref()
            .is_none_or(|owner| owner.is_valid());
        let current = succeeded
            && hold_ok
            && self.project_generation == intent.generation
            && self.state.as_ref().is_some_and(|state| {
                !state.unsaved && state.revision == revision && state.document_path.is_some()
            });
        let intent = intent.clone();
        self.cancel_open_after_save();
        if current {
            self.begin_selected_project(intent, cx);
        } else if succeeded {
            self.error = Some(
                format!(
                    "project changed after saving · {} cancelled",
                    intent.action_label()
                )
                .into(),
            );
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use hex_project::{Command, Created, Editor, Project};
    use hex_session::{
        device_gesture::{GestureAck, GesturePhase, GestureTarget, ParameterValue},
        service::Request,
    };
    use std::sync::Arc;

    #[gpui::test]
    fn format_upgrade_refused_device_terminal_retires_save_before_open_intent(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut project = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Track(track) = project
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "unsaved track".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let (handle, editor) = crate::editor::clip_drag_ui_test::editor_window(
            cx,
            project.project().clone(),
            Arc::default(),
        );
        editor.update(cx, |view, _| {
            let state = view.state.as_ref().unwrap();
            let revision = state.revision;
            view.state = Some(Arc::new(hex_session::service::ViewState {
                canonical_audio_source: state.canonical_audio_source.clone(),
                comparison_audio: state.comparison_audio.clone(),
                project: Arc::clone(&state.project),
                waveforms: state.waveforms.clone(),
                source_overviews: state.source_overviews.clone(),
                audio_clip_waveforms: state.audio_clip_waveforms.clone(),
                midi_preview: Arc::clone(&state.midi_preview),
                gain_preview: state.gain_preview.clone(),
                timeline_frames: state.timeline_frames,
                can_undo: state.can_undo,
                can_redo: state.can_redo,
                revision,
                unsaved: true,
                document_path: Some(PathBuf::from("original.hex")),
            }));
            view.persistence.project_open.phase = Phase::Saving(Intent {
                destination: Destination::Open(PathBuf::from("selected-next.hex")),
                mode: DocumentAudioMode::Resident,
                generation: view.project_generation,
                revision,
                serial: 1,
            });
            let key = view
                .device_panel
                .gesture
                .begin(
                    view.project_generation,
                    GestureTarget::TrackGain { track },
                    ParameterValue::Float(1.0),
                )
                .unwrap();
            assert!(view.pump_device_gesture());
            assert!(view.acknowledge_device_gesture(&GestureAck {
                key,
                phase: GesturePhase::Begin,
                sequence: 0,
                accepted: true,
                preview_retained: false,
                source_lost: false,
                reason: None,
            }));
            let accepted = view.device_panel.gesture.snapshot().unwrap();
            assert!(
                view.enqueue_device_barrier(Request::SaveCurrentWithFormatUpgrade {
                    project_generation: view.project_generation,
                    path: PathBuf::from("original.hex"),
                })
            );
            view.persistence.saving_project = true;
            assert!(view.device_panel.gesture.next_request().is_none());
            let (phase, sequence) = view.device_panel.gesture.terminal().unwrap();
            assert_eq!(phase, GesturePhase::Commit);
            assert!(view.persistence.project_open.permits_save());
            assert!(matches!(
                view.device_panel.gesture_barriers.front(),
                Some(Request::SaveCurrentWithFormatUpgrade { .. })
            ));
            assert!(view.acknowledge_device_gesture_with_snapshot(
                &GestureAck {
                    key,
                    phase: GesturePhase::Commit,
                    sequence,
                    accepted: false,
                    preview_retained: true,
                    source_lost: false,
                    reason: Some("audio publication queue full".into()),
                },
                Some(accepted)
            ));
            assert!(!view.persistence.saving_project);
            assert!(
                !view.persistence.project_open.busy(),
                "a later save must not open the abandoned selection"
            );
            assert!(view.device_panel.gesture_barriers.is_empty());
            assert!(view.pending_requests.is_empty());
            assert!(view.state.as_ref().unwrap().unsaved);
        });
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
    }

    fn clean_service_window(
        cx: &mut gpui::TestAppContext,
    ) -> (gpui::AnyWindowHandle, gpui::Entity<EditorView>) {
        let service =
            hex_session::service::Service::new(48_000, 32, 8_000_000).expect("disposable service");
        let deadline = crate::test_wait::hang_deadline();
        let initial = loop {
            match service.try_event() {
                Ok(event) => break event,
                Err(std::sync::mpsc::TryRecvError::Empty) if Instant::now() < deadline => {
                    std::thread::yield_now();
                }
                Err(error) => panic!("initial service event unavailable: {error}"),
            }
        };
        let bootstrap = cx.add_window(|_, _| gpui::Empty);
        let handle = *bootstrap;
        let editor = cx
            .update_window(handle, |_, window, cx| {
                let editor = window.replace_root(cx, |window, cx| {
                    EditorView::new(window, cx, service, Err("test offline output".into()))
                });
                editor.update(cx, |view, cx| {
                    view.receive(initial);
                    cx.notify();
                });
                editor
            })
            .expect("clean editor window");
        while editor.read_with(cx, |view, _| view.worker_requests_pending > 0) {
            let deadline = crate::test_wait::hang_deadline();
            let event = loop {
                match editor.read_with(cx, |view, _| view.service.try_event()) {
                    Ok(event) => break event,
                    Err(std::sync::mpsc::TryRecvError::Empty) if Instant::now() < deadline => {
                        std::thread::yield_now();
                    }
                    Err(error) => panic!("sync event unavailable: {error}"),
                }
            };
            editor.update(cx, |view, cx| {
                view.receive(event);
                cx.notify();
            });
        }
        (handle, editor)
    }

    fn next_preflight_event(
        editor: &gpui::Entity<EditorView>,
        cx: &mut gpui::TestAppContext,
        request_id: u64,
    ) -> hex_session::service::Event {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            match editor.read_with(cx, |view, _| view.service.try_event()) {
                Ok(event)
                    if event
                        .device_automation_take_complete
                        .as_ref()
                        .is_some_and(|completion| completion.request_id == request_id) =>
                {
                    return event;
                }
                Ok(_) => {}
                Err(std::sync::mpsc::TryRecvError::Empty)
                    if std::time::Instant::now() < deadline =>
                {
                    std::thread::yield_now();
                }
                Err(error) => panic!("project worker event unavailable: {error}"),
            }
        }
    }

    #[gpui::test]
    fn clean_project_new_and_open_run_vst3_preflight_and_prompt_when_admitted_edits(
        cx: &mut gpui::TestAppContext,
    ) {
        use hex_session::service::{DeviceAutomationTakeProgress, PluginEditorCloseAdmission};

        let (handle, editor) = clean_service_window(cx);
        let visual = gpui::VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let generation = editor.read_with(cx, |view, _| {
            assert!(!view.state.as_ref().unwrap().unsaved);
            view.project_generation
        });

        for open_path in [None, Some(PathBuf::from("selected-next.hex"))] {
            editor.update(cx, |view, cx| {
                if let Some(path) = open_path.clone() {
                    view.persistence.pending_open_path = Some(path);
                } else {
                    view.queue_new_project(DocumentAudioMode::Resident);
                }
                cx.notify();
            });
            visual.run_until_parked();

            let (request_id, weak_hold) = editor.read_with(cx, |view, _| {
                let Phase::Preflighting { request, .. } = view.persistence.project_open.phase
                else {
                    panic!("expected project_open to submit PreparePluginEditorClose preflight");
                };
                let hold = Arc::downgrade(view.persistence.project_open.vst3.as_ref().unwrap());
                (request, hold)
            });

            let mut event = next_preflight_event(&editor, cx, request_id);
            let completion = event.device_automation_take_complete.as_mut().unwrap();
            assert_eq!(completion.request_id, request_id);
            completion.progress =
                DeviceAutomationTakeProgress::ClosePluginEditor(PluginEditorCloseAdmission::Held {
                    admitted_edits: true,
                });

            editor.update(cx, |view, cx| {
                view.receive(event);
                cx.notify();
            });
            visual.run_until_parked();

            assert!(
                cx.has_pending_prompt(),
                "admitted VST3 editor edits must trigger confirmation even on a clean project"
            );
            assert!(weak_hold.upgrade().is_some());
            cx.simulate_prompt_answer("cancel");
            visual.run_until_parked();

            assert!(weak_hold.upgrade().is_none());
            editor.read_with(cx, |view, _| {
                assert_eq!(view.project_generation, generation);
                assert!(!view.persistence.project_open.busy());
                assert!(!view.persistence.opening_project);
            });
        }

        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
    }

    #[gpui::test]
    fn new_project_cancels_and_releases_hold_when_preflight_reports_unresolved_editor(
        cx: &mut gpui::TestAppContext,
    ) {
        use hex_session::service::{DeviceAutomationTakeProgress, RetiringEditorCloseBlocker};

        let (handle, editor) = clean_service_window(cx);
        let visual = gpui::VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();

        editor.update(cx, |view, cx| {
            view.queue_new_project(DocumentAudioMode::Resident);
            cx.notify();
        });
        visual.run_until_parked();

        let (request_id, weak_hold) = editor.read_with(cx, |view, _| {
            let Phase::Preflighting { request, .. } = view.persistence.project_open.phase else {
                panic!("expected Preflighting phase");
            };
            (
                request,
                Arc::downgrade(view.persistence.project_open.vst3.as_ref().unwrap()),
            )
        });

        let mut event = next_preflight_event(&editor, cx, request_id);
        let completion = event.device_automation_take_complete.as_mut().unwrap();
        assert_eq!(completion.request_id, request_id);
        completion.progress = DeviceAutomationTakeProgress::CloseRetiringEditor(
            RetiringEditorCloseBlocker::Unresolved,
        );

        editor.update(cx, |view, cx| {
            view.receive(event);
            cx.notify();
        });
        visual.run_until_parked();

        assert!(!cx.has_pending_prompt());
        assert!(weak_hold.upgrade().is_none());
        editor.read_with(cx, |view, _| {
            assert!(!view.persistence.project_open.busy());
            assert_eq!(
                view.error.as_deref(),
                Some("original vst3 editor changes need recovery · new project cancelled")
            );
        });

        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
    }
}
