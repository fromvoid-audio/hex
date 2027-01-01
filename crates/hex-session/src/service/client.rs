//! Client-facing `Service` handle, request submission, shutdown and export job wiring.
use super::*;

mod submission;

#[cfg(test)]
pub(super) use submission::try_submit;

#[cfg(test)]
pub(super) type ExportTestHook = Arc<std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>>;

/// Optional control-side wake callback notified whenever the session worker
/// (or its export/seek lanes) enqueues an `Event` or status observation.
/// Never invoked from the audio callback.
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Default)]
pub(super) struct WakeHook {
    installed: Arc<AtomicBool>,
    callback: Arc<std::sync::Mutex<Option<WakeCallback>>>,
}

impl WakeHook {
    pub(super) fn set(&self, callback: Option<WakeCallback>) {
        let mut slot = self
            .callback
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.installed.store(callback.is_some(), Ordering::Release);
        *slot = callback;
    }

    pub(super) fn wake(&self) {
        if !self.installed.load(Ordering::Acquire) {
            return;
        }
        let callback = self
            .callback
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(callback) = callback {
            callback();
        }
    }
}

/// UI-owned endpoints. `shutdown` stops and joins the session worker, which
/// joins the export worker it owns; dropping calls it with a short bound.
pub struct Service {
    #[cfg(test)]
    pub(super) export_test_hook: ExportTestHook,
    /// `None` after shutdown, which disconnects an idle blocking worker.
    pub(super) requests: Option<request_cancellation::Sender>,
    pub(super) clip_audition: Arc<clip_audition::Mailbox>,
    pub(super) events: diagnostics::EventReceiver,
    pub(super) wake_hook: WakeHook,
    pub(super) track_switch_views: track_switch_views::Receiver,
    pub(super) arrangement_edit_views: arrangement_edit_views::Receiver,
    pub(super) diagnostics: Arc<diagnostics::Hooks>,
    pub(super) export_events: Receiver<ExportEvent>,
    pub(super) export_recovery: Arc<crate::ExportRecoveryJournal>,
    pub(super) export_drain_signal: Arc<WakeSignal>,
    pub(super) outcome_drain_signal: Arc<WakeSignal>,
    pub(super) worker_wake_signal: Arc<WakeSignal>,
    pub(super) worker_exited: Arc<WakeSignal>,
    pub(super) export_busy: Arc<AtomicBool>,
    pub(super) automation_locked: Arc<AtomicBool>,
    pub(super) auto_color_group_tracks: Arc<AtomicBool>,
    pub(super) open_progress: Arc<open_progress::ProjectOpenTracker>,
    pub(super) shutdown: Arc<AtomicBool>,
    pub(super) arrangement_seek: Option<ArrangementSeekWorker>,
    pub(super) resident_seek_results: Option<Receiver<ResidentArrangementSeekResult>>,
    pub(super) resident_seek_count: AtomicUsize,
    pub(super) recovery_slot: Option<PathBuf>,
    /// Exclusive per-instance ownership of `recovery_slot` (Pulse #3948).
    /// `Drop` stops the worker before fields drop, so the slot is released only
    /// after checkpointing ends (or the bounded shutdown detached the worker).
    pub(super) _recovery_claim: Option<hex_storage::UntitledSlotClaim>,
    pub(super) startup_failure: Arc<std::sync::OnceLock<String>>,
    /// `None` once joined; kept after a timed-out shutdown for a later retry.
    pub(super) worker: Option<JoinHandle<()>>,
}

impl Drop for Service {
    fn drop(&mut self) {
        // Bounded: an uncancellable job past the bound stays detached rather
        // than blocking the dropping thread. Quit paths call `shutdown` first.
        let _ = self.shutdown(DROP_SHUTDOWN_BOUND);
        // Persist any unconsumed recovery-bearing export terminal sitting in
        // `export_events` before dropping the receiver on application exit.
        while let Ok(event) = self.export_events.try_recv() {
            self.export_recovery.record_event(&event);
        }
    }
}

/// Ordinary controlled range renderer: path, revision, start, frames, signal,
/// format, control and publication. Tests substitute it to observe worker custody.
pub(super) type Exporter = Arc<
    dyn Fn(
            &Path,
            &Arc<PreparedRevision>,
            u64,
            u64,
            hex_export::ExportSignal,
            hex_export::ExportFormat,
            &hex_export::ExportControl,
            &hex_export::Publication,
        ) -> Result<ExportReport, ExportFailure>
        + Send
        + Sync,
>;

pub(super) fn canonical_exporter() -> Exporter {
    Arc::new(
        |path, prepared, start, frames, signal, format, control, publication| {
            hex_export::render_prepared_with_policy(hex_export::ExportJobSpec {
                path,
                revision: Arc::clone(prepared),
                resources: None,
                start,
                frames,
                signal,
                format,
                control,
                publication,
            })
            .map_err(ExportFailure::from)
        },
    )
}

pub(super) struct ExportJob {
    pub(super) job_id: u64,
    pub(super) project_copy: Option<project_exports::ProjectCopy>,
    pub(super) streamed: Option<streamed_export::StreamedExportJob>,
    pub(super) foreign: Option<Box<dyn OfflineBounceSource>>,
    pub(super) sources: Option<hex_engine::native_device_resources::ControlSamplerSources>,
    pub(super) resources: Option<hex_engine::native_device_resources::PreparedDeviceResources>,
    pub(super) revision: u64,
    pub(super) path: PathBuf,
    pub(super) prepared: Arc<PreparedRevision>,
    pub(super) frames: u64,
    pub(super) controlled: Option<ControlledExport>,
}

pub(super) enum ExportWork {
    Render(ExportJob),
}

/// Configuration for starting a configured [`Service`] worker pair.
pub(super) struct ServiceStartConfig {
    pub(super) sample_rate: u32,
    pub(super) history_capacity: usize,
    pub(super) max_resident_frames: u64,
    pub(super) recovery: Option<PathBuf>,
    pub(super) default_template: Option<PathBuf>,
    pub(super) exporter: Exporter,
    pub(super) audio: Option<Box<dyn WorkerAudioSink>>,
    pub(super) native: Option<crate::ResidentNativeReservation>,
    pub(super) overview_budget: crate::source_overview::OverviewBudget,
}

impl Service {
    /// Configure fresh catalog creation without filesystem work. Accepted FIFO
    /// requests retain their captured directory; explicit saved/copied state
    /// never receives it. Unconfigured services use provider factory settings.
    pub fn set_device_defaults_directory(&mut self, root: PathBuf) -> Result<(), String> {
        preset::validate_default_root(&root)?;
        self.requests
            .as_mut()
            .ok_or("session worker is closed")?
            .set_device_defaults_directory(root);
        Ok(())
    }
    /// Snapshot the application preference with future submissions only.
    pub fn set_default_track_template(
        &mut self,
        template: Option<Arc<hex_project::TrackTemplate>>,
    ) -> Result<(), String> {
        self.requests
            .as_mut()
            .ok_or("session worker is closed")?
            .track_template = template;
        Ok(())
    }

    pub fn new(
        sample_rate: u32,
        history_capacity: usize,
        max_resident_frames: u64,
    ) -> Result<Self, ServiceError> {
        Self::with_exporter_and_recovery(
            sample_rate,
            history_capacity,
            max_resident_frames,
            None,
            canonical_exporter(),
        )
    }

    /// All journal I/O, including directory creation, stays on the worker.
    pub fn with_recovery(
        sample_rate: u32,
        history_capacity: usize,
        max_resident_frames: u64,
        untitled_path: PathBuf,
    ) -> Result<Self, ServiceError> {
        Self::with_exporter_and_recovery(
            sample_rate,
            history_capacity,
            max_resident_frames,
            Some(untitled_path),
            canonical_exporter(),
        )
    }

    /// Start a session service bound to an explicit default-template path
    /// (typically isolated in tests so `$HOME` templates stay untouched).
    pub fn with_default_template(
        sample_rate: u32,
        history_capacity: usize,
        max_resident_frames: u64,
        default_template_path: PathBuf,
    ) -> Result<Self, ServiceError> {
        Self::start_configured_in_overview_domain(ServiceStartConfig {
            sample_rate,
            history_capacity,
            max_resident_frames,
            recovery: None,
            default_template: Some(default_template_path),
            exporter: canonical_exporter(),
            audio: None,
            native: None,
            overview_budget: crate::source_overview::OverviewBudget::standard()
                .map_err(ServiceError::Session)?,
        })
    }

    #[cfg(test)]
    pub(super) fn with_exporter(
        sample_rate: u32,
        history_capacity: usize,
        max_resident_frames: u64,
        exporter: Exporter,
    ) -> Result<Self, ServiceError> {
        Self::with_exporter_and_recovery(
            sample_rate,
            history_capacity,
            max_resident_frames,
            None,
            exporter,
        )
    }

    /// Compose the desktop audio adapter without opening a device on the caller.
    /// The adapter supplies the initial project rate without waiting for device
    /// opening. Delayed results use its existing polling contract; failed output
    /// setup retains canonical editing/saving in offline mode.
    pub fn with_audio_sink(
        history_capacity: usize,
        max_resident_frames: u64,
        recovery: Option<PathBuf>,
        audio: Box<dyn WorkerAudioSink>,
    ) -> Result<Self, ServiceError> {
        Self::start_with_audio(
            48_000,
            history_capacity,
            max_resident_frames,
            recovery,
            canonical_exporter(),
            Some(audio),
        )
    }

    pub fn with_audio_sink_and_native_reservation(
        history_capacity: usize,
        max_resident_frames: u64,
        recovery: Option<PathBuf>,
        audio: Box<dyn WorkerAudioSink>,
        native: crate::ResidentNativeReservation,
    ) -> Result<Self, ServiceError> {
        Self::start_configured(
            48_000,
            history_capacity,
            max_resident_frames,
            recovery,
            canonical_exporter(),
            Some(audio),
            Some(native),
        )
    }

    /// Desktop composition with an untitled slot this instance exclusively
    /// owns; the service keeps the claim until it is dropped (Pulse #3948).
    pub fn with_audio_sink_and_claimed_recovery(
        history_capacity: usize,
        max_resident_frames: u64,
        recovery: hex_storage::UntitledSlotClaim,
        audio: Box<dyn WorkerAudioSink>,
        native: crate::ResidentNativeReservation,
    ) -> Result<Self, ServiceError> {
        let mut service = Self::start_configured_in_overview_domain(ServiceStartConfig {
            sample_rate: 48_000,
            history_capacity,
            max_resident_frames,
            recovery: Some(recovery.path().to_path_buf()),
            default_template: worker::default_template_path().ok(),
            exporter: canonical_exporter(),
            audio: Some(audio),
            native: Some(native),
            overview_budget: crate::source_overview::OverviewBudget::standard()
                .map_err(ServiceError::Session)?,
        })?;
        service._recovery_claim = Some(recovery);
        Ok(service)
    }

    pub(super) fn with_exporter_and_recovery(
        sample_rate: u32,
        history_capacity: usize,
        max_resident_frames: u64,
        recovery: Option<PathBuf>,
        exporter: Exporter,
    ) -> Result<Self, ServiceError> {
        Self::start_with_audio(
            sample_rate,
            history_capacity,
            max_resident_frames,
            recovery,
            exporter,
            None,
        )
    }

    pub fn with_native_reservation(
        sample_rate: u32,
        history_capacity: usize,
        max_resident_frames: u64,
        reservation: crate::ResidentNativeReservation,
    ) -> Result<Self, ServiceError> {
        Self::start_configured(
            sample_rate,
            history_capacity,
            max_resident_frames,
            None,
            canonical_exporter(),
            None,
            Some(reservation),
        )
    }

    pub(super) fn start_with_audio(
        sample_rate: u32,
        history_capacity: usize,
        max_resident_frames: u64,
        recovery: Option<PathBuf>,
        exporter: Exporter,
        audio: Option<Box<dyn WorkerAudioSink>>,
    ) -> Result<Self, ServiceError> {
        Self::start_configured(
            sample_rate,
            history_capacity,
            max_resident_frames,
            recovery,
            exporter,
            audio,
            None,
        )
    }

    pub(super) fn start_configured(
        sample_rate: u32,
        history_capacity: usize,
        max_resident_frames: u64,
        recovery: Option<PathBuf>,
        exporter: Exporter,
        audio: Option<Box<dyn WorkerAudioSink>>,
        native: Option<crate::ResidentNativeReservation>,
    ) -> Result<Self, ServiceError> {
        Self::start_configured_in_overview_domain(ServiceStartConfig {
            sample_rate,
            history_capacity,
            max_resident_frames,
            recovery,
            default_template: None,
            exporter,
            audio,
            native,
            overview_budget: crate::source_overview::OverviewBudget::standard()
                .map_err(ServiceError::Session)?,
        })
    }

    pub(super) fn start_configured_in_overview_domain(
        config: ServiceStartConfig,
    ) -> Result<Self, ServiceError> {
        let ServiceStartConfig {
            sample_rate,
            history_capacity,
            max_resident_frames,
            recovery,
            default_template,
            exporter,
            audio,
            native,
            overview_budget,
        } = config;
        let recovery_slot = recovery.clone();
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_wake_signal = Arc::new(WakeSignal::default());
        let session = if audio.is_none() {
            Some(
                Session::new_with_overview_budget(
                    sample_rate,
                    history_capacity,
                    max_resident_frames,
                    overview_budget.clone(),
                )
                .and_then(|session| match native {
                    Some(reservation) => session.with_native_reservation(reservation),
                    None => Ok(session),
                })
                .map_err(ServiceError::Session)?
                .with_shutdown(Arc::clone(&shutdown))
                .with_wake_signal(Arc::clone(&worker_wake_signal)),
            )
        } else {
            None
        };
        let wake_hook = WakeHook::default();
        let open_progress = Arc::new(open_progress::ProjectOpenTracker::new(wake_hook.clone()));
        let worker_open_progress = Arc::clone(&open_progress);
        let arrangement_seek = ArrangementSeekWorker::new().map_err(ServiceError::Worker)?;
        let (seek_results_tx, seek_results_rx) = mpsc::sync_channel(REQUEST_CAPACITY);
        let (arrangement_seek, resident_seek) = if audio
            .as_ref()
            .is_some_and(|sink| sink.resident_publication_enabled())
        {
            (
                None,
                Some(
                    resident_seek::Lane::new(arrangement_seek, seek_results_tx)
                        .with_wake(wake_hook.clone()),
                ),
            )
        } else {
            (Some(arrangement_seek), None)
        };
        let (request_tx, request_rx) = mpsc::sync_channel(REQUEST_CAPACITY);
        let diagnostics = Arc::new(diagnostics::Hooks::default());
        let worker_diagnostics = Arc::clone(&diagnostics);
        let document_intent = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let worker_document_intent = Arc::clone(&document_intent);
        let waiting_switches = postponed_save::WaitingSwitches::default();
        let worker_waiting_switches = waiting_switches.clone();
        let (event_tx, event_rx) = mpsc::sync_channel(EVENT_CAPACITY);
        let (track_switch_view_tx, track_switch_views) = track_switch_views::channel();
        let track_switch_view_tx = track_switch_view_tx.with_wake(wake_hook.clone());
        let (arrangement_edit_view_tx, arrangement_edit_views) = arrangement_edit_views::channel();
        let arrangement_edit_view_tx = arrangement_edit_view_tx.with_wake(wake_hook.clone());
        let (export_work_tx, export_work_rx) = mpsc::sync_channel(1);
        let (export_event_tx, export_event_rx) = mpsc::sync_channel(EXPORT_EVENT_CAPACITY);
        let actor_export_events = export_event_tx.clone();
        let (finished_tx, finished_rx) = mpsc::sync_channel(1);
        let export_busy = Arc::new(AtomicBool::new(false));
        let automation_locked = Arc::new(AtomicBool::new(false));
        let worker_automation_locked = Arc::clone(&automation_locked);
        let auto_color_group_tracks = Arc::new(AtomicBool::new(false));
        let worker_auto_color_group_tracks = Arc::clone(&auto_color_group_tracks);
        #[cfg(test)]
        let export_test_hook = Arc::new(std::sync::Mutex::new(None));
        #[cfg(test)]
        let worker_test_hook = Arc::clone(&export_test_hook);
        let export_shutdown = Arc::clone(&shutdown);
        let export_wake_hook = wake_hook.clone();
        let export_drain_signal = Arc::new(WakeSignal::default());
        let worker_export_drain = Arc::clone(&export_drain_signal);
        let outcome_drain_signal = Arc::new(WakeSignal::default());
        let worker_outcome_drain = Arc::clone(&outcome_drain_signal);
        let worker_wake = Arc::clone(&worker_wake_signal);
        let worker_session_wake = Arc::clone(&worker_wake_signal);
        let worker_exited = Arc::new(WakeSignal::default());
        let worker_exit_notify = Arc::clone(&worker_exited);
        let export_recovery = crate::ExportRecoveryJournal::new(
            recovery_slot
                .as_deref()
                .and_then(crate::ExportRecoveryJournal::default_path_for_recovery_slot),
        );
        let worker_export_recovery = Arc::clone(&export_recovery);
        let export_worker = thread::Builder::new()
            .name("hex-export".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                run_export_worker_with_recovery(ExportWorkerConfig {
                    work: export_work_rx,
                    events: export_event_tx,
                    exporter,
                    finished: finished_tx,
                    shutdown: export_shutdown,
                    wake_hook: export_wake_hook,
                    drain_signal: worker_export_drain,
                    recovery: Some(worker_export_recovery),
                    #[cfg(test)]
                    test_hook: worker_test_hook,
                })
            })
            .map_err(ServiceError::Worker)?;
        let worker_shutdown = Arc::clone(&shutdown);
        let startup_failure = Arc::new(std::sync::OnceLock::new());
        let worker_startup_failure = Arc::clone(&startup_failure);
        let events_closed = Arc::new(AtomicBool::new(false));
        let worker_events_closed = Arc::clone(&events_closed);
        let worker_wake_hook = wake_hook.clone();
        let clip_audition = Arc::new(clip_audition::Mailbox::default());
        let worker_clip_audition = Arc::clone(&clip_audition);
        let worker = thread::Builder::new()
            .name("hex-session".into())
            // Structural stopped publications reuse the bounded preroll constructor.
            .stack_size(crate::arrangement_seek::SEEK_WORKER_STACK_BYTES)
            .spawn(move || {
                struct ExitNotify(Arc<WakeSignal>);
                impl Drop for ExitNotify {
                    fn drop(&mut self) {
                        self.0.notify();
                    }
                }
                let _exit_notify = ExitNotify(worker_exit_notify);
                // Establish export-worker custody before fallible session startup,
                // so an early return still closes and joins that worker.
                let export_lane = ExportLane::new(export_work_tx, finished_rx, export_worker);
                let mut events = WorkerEvents::new_with_diagnostics(
                    event_tx,
                    Arc::clone(&worker_shutdown),
                    audio,
                    worker_diagnostics,
                )
                .with_events_closed(worker_events_closed)
                .with_wake_signals(worker_outcome_drain, worker_wake)
                .with_waiting_switches(worker_waiting_switches)
                .with_wake_hook(worker_wake_hook);
                let session = match session {
                    Some(session) => session,
                    None => {
                        let (rate, error) = match events.initialize() {
                            Ok(rate) => (rate, None),
                            Err(error) => (48_000, Some(error)),
                        };
                        let session = match Session::new_with_audio_mode_in_overview_domain(
                            rate,
                            history_capacity,
                            max_resident_frames,
                            DocumentAudioMode::Resident,
                            events.ordinary_source_reservation(),
                            overview_budget.clone(),
                        ) {
                            Ok(session) => session,
                            Err(error) => {
                                let _ = worker_startup_failure
                                    .set(format!("project session could not start: {error}"));
                                return;
                            }
                        };
                        if let Some(error) = error {
                            events.startup_failed(error);
                        }
                        let session = match native {
                            Some(limits) => match session.with_native_reservation(limits) {
                                Ok(session) => session,
                                Err(reason) => {
                                    events.startup_failed(format!(
                                        "native resident reservation unavailable: {reason}"
                                    ));
                                    match Session::new_with_audio_mode_in_overview_domain(
                                        rate,
                                        history_capacity,
                                        max_resident_frames,
                                        DocumentAudioMode::Resident,
                                        events.ordinary_source_reservation(),
                                        overview_budget.clone(),
                                    ) {
                                        Ok(session) => session,
                                        Err(error) => {
                                            let _ = worker_startup_failure.set(format!(
                                                "project session could not start: {error}"
                                            ));
                                            return;
                                        }
                                    }
                                }
                            },
                            None => session,
                        };
                        let session = match project_rate::new_following_interface(
                            session,
                            history_capacity,
                        ) {
                            Ok(session) => session,
                            Err(error) => {
                                let _ = worker_startup_failure
                                    .set(format!("project session could not start: {error}"));
                                return;
                            }
                        };
                        session
                            .with_shutdown(worker_shutdown)
                            .with_wake_signal(worker_session_wake)
                    }
                };
                run_worker(WorkerInit {
                    session,
                    history_capacity,
                    requests: request_rx,
                    document_intent: worker_document_intent,
                    events,
                    export_lane,
                    export_events: actor_export_events,
                    recovery,
                    default_template,
                    resident_seek,
                    track_switch_views: track_switch_view_tx,
                    arrangement_edit_views: arrangement_edit_view_tx,
                    clip_audition: worker_clip_audition,
                    automation_locked: worker_automation_locked,
                    auto_color_group_tracks: worker_auto_color_group_tracks,
                    open_progress: worker_open_progress,
                })
            })
            .map_err(ServiceError::Worker)?;
        Ok(Self {
            #[cfg(test)]
            export_test_hook,
            requests: Some(
                request_cancellation::Sender::new(request_tx, document_intent)
                    .with_open_progress(Arc::clone(&open_progress))
                    .with_waiting_switches(waiting_switches)
                    .with_wake_signal(Arc::clone(&worker_wake_signal)),
            ),
            clip_audition,
            diagnostics: Arc::clone(&diagnostics),
            events: diagnostics::EventReceiver::with_closed(
                event_rx,
                diagnostics,
                events_closed,
                Arc::clone(&outcome_drain_signal),
            ),
            wake_hook,
            track_switch_views,
            arrangement_edit_views,
            export_events: export_event_rx,
            export_recovery,
            export_drain_signal,
            outcome_drain_signal,
            worker_wake_signal,
            worker_exited,
            export_busy,
            automation_locked,
            auto_color_group_tracks,
            open_progress,
            shutdown,
            arrangement_seek,
            resident_seek_results: Some(seek_results_rx),
            resident_seek_count: AtomicUsize::new(0),
            recovery_slot,
            _recovery_claim: None,
            startup_failure,
            worker: Some(worker),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_starts_and_shuts_down_cleanly() {
        let mut service = Service::new(48_000, 4, 0).expect("service");
        let initial = service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .expect("initial event");
        assert_eq!(initial.state.revision, 0);
        service
            .shutdown(std::time::Duration::from_secs(2))
            .expect("clean shutdown");
    }
}
