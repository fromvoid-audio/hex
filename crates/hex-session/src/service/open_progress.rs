//! Lock-free control-side progress and cancellation tracking for `Request::Open*`
//! and `Request::NewWithAudioMode` on the session worker.
//!
//! Uses atomic token ordering (`cancel_up_to >= token`) paired with a Dekker-
//! synchronized `active_cancel` flag so cancellations requested before the worker
//! dequeues an open request are never lost, and a cancelled open can never
//! spuriously cancel a later open request.
use super::client::WakeHook;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering},
};

/// Error and status message returned when an in-flight project open is cancelled.
pub const PROJECT_OPEN_CANCELLED: &str = "project open cancelled";

/// High-level stage of an active project open on the session worker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum ProjectOpenStage {
    #[default]
    Idle = 0,
    Reading = 1,
    VerifyingMedia = 2,
    PreparingAudio = 3,
}

impl ProjectOpenStage {
    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Reading,
            2 => Self::VerifyingMedia,
            3 => Self::PreparingAudio,
            _ => Self::Idle,
        }
    }
}

/// Wait-free snapshot of an in-flight project open for UI status display.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProjectOpenProgress {
    pub active: bool,
    pub stage: ProjectOpenStage,
    pub completed_files: u32,
    pub total_files: u32,
    /// Completion percentage (`0..=100`) of the media file currently being verified.
    pub file_percent: u8,
    pub cancellation_requested: bool,
}

pub(crate) struct ProjectOpenTracker {
    next_token: AtomicU64,
    latest_submitted: AtomicU64,
    latest_completed: AtomicU64,
    cancel_up_to: AtomicU64,
    active_cancel: AtomicBool,
    active: AtomicBool,
    stage: AtomicU8,
    completed_files: AtomicU32,
    total_files: AtomicU32,
    file_percent: AtomicU8,
    wake_hook: WakeHook,
}

impl ProjectOpenTracker {
    pub(super) fn new(wake_hook: WakeHook) -> Self {
        Self {
            next_token: AtomicU64::new(1),
            latest_submitted: AtomicU64::new(0),
            latest_completed: AtomicU64::new(0),
            cancel_up_to: AtomicU64::new(0),
            active_cancel: AtomicBool::new(false),
            active: AtomicBool::new(false),
            stage: AtomicU8::new(ProjectOpenStage::Idle as u8),
            completed_files: AtomicU32::new(0),
            total_files: AtomicU32::new(0),
            file_percent: AtomicU8::new(0),
            wake_hook,
        }
    }

    pub(super) fn reserve_token(&self) -> u64 {
        self.next_token.fetch_add(1, Ordering::AcqRel)
    }

    pub(super) fn record_submitted(&self, token: u64) {
        self.latest_submitted.fetch_max(token, Ordering::AcqRel);
    }

    /// Request cancellation of the latest submitted or currently running project
    /// open. Returns `true` when an open was marked for cancellation.
    pub(super) fn request_cancel(&self) -> bool {
        let latest = self.latest_submitted.load(Ordering::Acquire);
        let active = self.active.load(Ordering::Acquire);
        if latest == 0 || (latest <= self.latest_completed.load(Ordering::Acquire) && !active) {
            return false;
        }
        let prev = self.cancel_up_to.fetch_max(latest, Ordering::SeqCst);
        self.active_cancel.store(true, Ordering::SeqCst);
        let signalled = prev < latest || active || self.active.load(Ordering::Acquire);
        if signalled {
            self.wake_hook.wake();
        }
        signalled
    }

    /// Unconditionally interrupt any active or queued open during service shutdown.
    pub(super) fn cancel_for_shutdown(&self) {
        let latest = self.latest_submitted.load(Ordering::Acquire);
        if latest > 0 {
            self.cancel_up_to.fetch_max(latest, Ordering::SeqCst);
        }
        self.active_cancel.store(true, Ordering::SeqCst);
        self.wake_hook.wake();
    }

    /// Begin tracking an admitted open request. Returns `Err("project open cancelled")`
    /// immediately if cancellation was already requested for `token` or shutdown began.
    pub(super) fn begin(
        self: &Arc<Self>,
        token: Option<u64>,
        shutdown: &AtomicBool,
    ) -> Result<ProjectOpenGuard, &'static str> {
        let token = token.unwrap_or_else(|| {
            let generated = self.reserve_token();
            self.record_submitted(generated);
            generated
        });
        // Dekker ordering with `request_cancel`: clear `active_cancel` first,
        // then observe `cancel_up_to` and `shutdown`.
        self.active_cancel.store(false, Ordering::SeqCst);
        if self.cancel_up_to.load(Ordering::SeqCst) >= token || shutdown.load(Ordering::Acquire) {
            self.active_cancel.store(true, Ordering::SeqCst);
            self.latest_completed.fetch_max(token, Ordering::Release);
            return Err(PROJECT_OPEN_CANCELLED);
        }
        self.stage
            .store(ProjectOpenStage::Reading as u8, Ordering::Release);
        self.completed_files.store(0, Ordering::Release);
        self.total_files.store(0, Ordering::Release);
        self.file_percent.store(0, Ordering::Release);
        self.active.store(true, Ordering::Release);
        self.wake_hook.wake();
        Ok(ProjectOpenGuard {
            tracker: Arc::clone(self),
            token,
        })
    }

    pub(super) fn snapshot(&self) -> ProjectOpenProgress {
        let active = self.active.load(Ordering::Acquire);
        if !active {
            return ProjectOpenProgress::default();
        }
        ProjectOpenProgress {
            active: true,
            stage: ProjectOpenStage::from_u8(self.stage.load(Ordering::Acquire)),
            completed_files: self.completed_files.load(Ordering::Acquire),
            total_files: self.total_files.load(Ordering::Acquire),
            file_percent: self.file_percent.load(Ordering::Acquire),
            cancellation_requested: self.active_cancel.load(Ordering::Acquire),
        }
    }
}

pub(crate) struct ProjectOpenGuard {
    tracker: Arc<ProjectOpenTracker>,
    token: u64,
}

impl ProjectOpenGuard {
    pub(crate) fn is_cancelled(&self, shutdown: &AtomicBool) -> bool {
        shutdown.load(Ordering::Acquire)
            || self.tracker.active_cancel.load(Ordering::Acquire)
            || self.tracker.cancel_up_to.load(Ordering::Acquire) >= self.token
    }

    pub(crate) fn cancel_flag(&self) -> &AtomicBool {
        &self.tracker.active_cancel
    }

    pub(crate) fn set_stage(&self, stage: ProjectOpenStage) {
        let next = stage as u8;
        if self.tracker.stage.swap(next, Ordering::AcqRel) != next {
            self.tracker.wake_hook.wake();
        }
    }

    pub(crate) fn begin_media_verification(&self, total_files: usize) {
        let total = u32::try_from(total_files).unwrap_or(u32::MAX);
        self.tracker.total_files.store(total, Ordering::Release);
        self.tracker.completed_files.store(0, Ordering::Release);
        self.tracker.file_percent.store(0, Ordering::Release);
        self.tracker
            .stage
            .store(ProjectOpenStage::VerifyingMedia as u8, Ordering::Release);
        self.tracker.wake_hook.wake();
    }

    pub(crate) fn set_file_progress(&self, completed_files: usize, done: usize, total: usize) {
        let completed = u32::try_from(completed_files).unwrap_or(u32::MAX);
        let percent = if total == 0 {
            0
        } else {
            ((u128::from(done as u64) * 100) / u128::from(total as u64)).min(100) as u8
        };
        let prev_completed = self
            .tracker
            .completed_files
            .swap(completed, Ordering::AcqRel);
        let prev_percent = self.tracker.file_percent.swap(percent, Ordering::AcqRel);
        if prev_completed != completed || prev_percent != percent {
            self.tracker.wake_hook.wake();
        }
    }

    pub(crate) fn record_completed_file(&self) {
        self.tracker.completed_files.fetch_add(1, Ordering::AcqRel);
        self.tracker.file_percent.store(0, Ordering::Release);
        self.tracker.wake_hook.wake();
    }

    pub(crate) fn set_active_file_percent(&self, percent: u8) {
        let clamped = percent.min(100);
        if self.tracker.file_percent.swap(clamped, Ordering::AcqRel) != clamped {
            self.tracker.wake_hook.wake();
        }
    }
}

impl Drop for ProjectOpenGuard {
    fn drop(&mut self) {
        self.tracker.active.store(false, Ordering::Release);
        self.tracker
            .latest_completed
            .fetch_max(self.token, Ordering::Release);
        self.tracker
            .stage
            .store(ProjectOpenStage::Idle as u8, Ordering::Release);
        self.tracker.completed_files.store(0, Ordering::Release);
        self.tracker.total_files.store(0, Ordering::Release);
        self.tracker.file_percent.store(0, Ordering::Release);
        self.tracker.wake_hook.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::{Event, Request, Service};
    use std::path::PathBuf;
    use std::sync::{
        Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::{Duration, Instant};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(1);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "hex-open-progress-{label}-{}-{id}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn next_event(service: &Service) -> Event {
        let start = Instant::now();
        loop {
            match service.try_event() {
                Ok(event) => return event,
                Err(std::sync::mpsc::TryRecvError::Empty)
                    if start.elapsed() < Duration::from_secs(3) =>
                {
                    std::thread::yield_now();
                }
                Err(error) => panic!("service event unavailable: {error}"),
            }
        }
    }

    #[test]
    fn tracker_reports_stages_per_file_progress_and_resets_on_drop() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let wake_hook = WakeHook::default();
        let wakes_cb = Arc::clone(&wakes);
        wake_hook.set(Some(Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::Relaxed);
        })));
        let tracker = Arc::new(ProjectOpenTracker::new(wake_hook));
        let shutdown = AtomicBool::new(false);

        assert_eq!(tracker.snapshot(), ProjectOpenProgress::default());

        let token = tracker.reserve_token();
        tracker.record_submitted(token);
        {
            let guard = tracker.begin(Some(token), &shutdown).expect("begin");
            assert_eq!(
                tracker.snapshot(),
                ProjectOpenProgress {
                    active: true,
                    stage: ProjectOpenStage::Reading,
                    completed_files: 0,
                    total_files: 0,
                    file_percent: 0,
                    cancellation_requested: false,
                }
            );

            guard.begin_media_verification(100);
            guard.set_file_progress(3, 50, 100);
            assert_eq!(
                tracker.snapshot(),
                ProjectOpenProgress {
                    active: true,
                    stage: ProjectOpenStage::VerifyingMedia,
                    completed_files: 3,
                    total_files: 100,
                    file_percent: 50,
                    cancellation_requested: false,
                }
            );

            // Clamps over-100% progress and handles zero total safely.
            guard.set_file_progress(3, 200, 100);
            assert_eq!(tracker.snapshot().file_percent, 100);
            guard.set_file_progress(3, 10, 0);
            assert_eq!(tracker.snapshot().file_percent, 0);

            guard.set_active_file_percent(75);
            assert_eq!(tracker.snapshot().file_percent, 75);
            guard.set_active_file_percent(150);
            assert_eq!(tracker.snapshot().file_percent, 100);

            guard.record_completed_file();
            assert_eq!(tracker.snapshot().completed_files, 4);
            assert_eq!(tracker.snapshot().file_percent, 0);

            guard.set_stage(ProjectOpenStage::PreparingAudio);
            assert_eq!(tracker.snapshot().stage, ProjectOpenStage::PreparingAudio);
        }

        assert_eq!(tracker.snapshot(), ProjectOpenProgress::default());
        assert!(wakes.load(Ordering::Relaxed) >= 5);
    }

    #[test]
    fn cancel_before_begin_rejects_that_open_without_affecting_subsequent_open() {
        let tracker = Arc::new(ProjectOpenTracker::new(WakeHook::default()));
        let shutdown = AtomicBool::new(false);

        // No open submitted yet -> request_cancel is a no-op.
        assert!(!tracker.request_cancel());

        let first = tracker.reserve_token();
        tracker.record_submitted(first);
        assert!(tracker.request_cancel());
        assert_eq!(
            tracker.begin(Some(first), &shutdown).err(),
            Some("project open cancelled")
        );

        // Subsequent open must NOT be cancelled by the earlier cancel request.
        let second = tracker.reserve_token();
        tracker.record_submitted(second);
        let guard = tracker.begin(Some(second), &shutdown).expect("second open");
        assert!(!guard.is_cancelled(&shutdown));
        assert!(!tracker.snapshot().cancellation_requested);

        // Mid-open cancel flips both guard and snapshot immediately.
        assert!(tracker.request_cancel());
        assert!(guard.is_cancelled(&shutdown));
        assert!(guard.cancel_flag().load(Ordering::Acquire));
        assert!(tracker.snapshot().cancellation_requested);
        drop(guard);

        // Third open after mid-open cancel also runs cleanly, and cancelling
        // after it completes is a no-op.
        let third = tracker.reserve_token();
        tracker.record_submitted(third);
        let guard = tracker.begin(Some(third), &shutdown).expect("third open");
        assert!(!guard.is_cancelled(&shutdown));
        drop(guard);
        assert!(!tracker.request_cancel());
    }

    #[test]
    fn service_reports_media_verification_progress_cancels_in_flight_open_and_allows_retry() {
        let dir = TempDir::new("service");
        let wav_a = dir.0.join("stem_a.wav");
        let wav_b = dir.0.join("stem_b.wav");
        crate::write_mono_pcm16_wav(&wav_a, 48_000, 2048);
        crate::write_mono_pcm16_wav(&wav_b, 48_000, 2048);
        let project_path = dir.0.join("two-stems.hex");

        // Build and save a two-asset project fixture.
        {
            let mut author = Service::new(48_000, 16, 4_000_000).expect("author service");
            let _ = next_event(&author);
            for path in [&wav_a, &wav_b] {
                author
                    .submit(Request::Import(path.clone()))
                    .expect("submit import");
                let imported = next_event(&author);
                assert!(
                    imported.error.is_none(),
                    "import failed: {:?}",
                    imported.error
                );
            }
            author
                .submit(Request::SaveNew(project_path.clone()))
                .expect("submit save");
            let saved = next_event(&author);
            assert!(saved.save_complete && saved.error.is_none());
            let _ = author.shutdown(Duration::from_secs(2));
        }

        // Open on a fresh service with an existing project track so we can verify
        // that a cancelled open preserves the current project intact.
        let mut service = Service::new(48_000, 16, 4_000_000).expect("open service");
        let _ = next_event(&service);
        service
            .submit(Request::Edit(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack {
                    name: "retained".into(),
                },
            )))
            .expect("add retained track");
        let prior = next_event(&service);
        let prior_revision = prior.state.revision;
        let prior_project = Arc::clone(&prior.state.project);

        let tracker = Arc::clone(&service.open_progress);
        let pause_on_verify = Arc::new(AtomicBool::new(true));
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let observed = Arc::new(Mutex::new(Vec::<ProjectOpenProgress>::new()));

        let pause_cb = Arc::clone(&pause_on_verify);
        let entered_cb = Arc::clone(&entered);
        let release_cb = Arc::clone(&release);
        let observed_cb = Arc::clone(&observed);
        let tracker_cb = Arc::clone(&tracker);
        service.set_wake_callback(Some(Arc::new(move || {
            let snap = tracker_cb.snapshot();
            if snap.active {
                observed_cb.lock().expect("observed lock").push(snap);
            }
            if snap.active
                && snap.stage == ProjectOpenStage::VerifyingMedia
                && pause_cb.swap(false, Ordering::AcqRel)
            {
                {
                    let (lock, cvar) = &*entered_cb;
                    *lock.lock().expect("entered lock") = true;
                    cvar.notify_all();
                }
                let (lock, cvar) = &*release_cb;
                let guard = lock.lock().expect("release lock");
                let _ = cvar
                    .wait_timeout_while(guard, Duration::from_secs(2), |released| !*released)
                    .expect("release wait");
            }
        })));

        // Phase 1: submit Open, pause worker at VerifyingMedia, inspect progress, cancel.
        service
            .submit(Request::Open(project_path.clone()))
            .expect("submit first open");
        {
            let (lock, cvar) = &*entered;
            let guard = lock.lock().expect("entered wait lock");
            let (guard, _) = cvar
                .wait_timeout_while(guard, Duration::from_secs(2), |ready| !*ready)
                .expect("entered wait");
            assert!(*guard, "worker never entered media verification");
        }

        let in_flight = service.project_open_progress();
        assert!(in_flight.active);
        assert_eq!(in_flight.stage, ProjectOpenStage::VerifyingMedia);
        assert_eq!(in_flight.total_files, 2);
        assert!(!in_flight.cancellation_requested);

        assert!(service.cancel_project_open());
        assert!(service.project_open_progress().cancellation_requested);

        {
            let (lock, cvar) = &*release;
            *lock.lock().expect("release notify lock") = true;
            cvar.notify_all();
        }

        let cancelled = next_event(&service);
        assert!(cancelled.open_complete);
        assert!(!cancelled.project_replaced);
        assert_eq!(cancelled.error.as_deref(), Some("project open cancelled"));
        assert_eq!(cancelled.state.revision, prior_revision);
        assert_eq!(cancelled.state.project.as_ref(), prior_project.as_ref());
        assert_eq!(
            service.project_open_progress(),
            ProjectOpenProgress::default()
        );
        assert!(!service.cancel_project_open());

        // Phase 2: retry Open without cancellation and verify full stage progression.
        observed.lock().expect("clear observed").clear();
        service
            .submit(Request::Open(project_path))
            .expect("submit retry open");
        let opened = next_event(&service);
        assert!(opened.open_complete);
        assert!(opened.project_replaced);
        assert!(
            opened.error.is_none(),
            "retry open failed: {:?}",
            opened.error
        );
        assert_eq!(
            service.project_open_progress(),
            ProjectOpenProgress::default()
        );
        assert!(!service.cancel_project_open());

        let stages = observed.lock().expect("read observed");
        assert!(
            stages.iter().any(|p| p.stage == ProjectOpenStage::Reading),
            "expected Reading stage in {stages:?}"
        );
        assert!(
            stages
                .iter()
                .any(|p| p.stage == ProjectOpenStage::VerifyingMedia && p.total_files == 2),
            "expected VerifyingMedia(total=2) in {stages:?}"
        );
        assert!(
            stages
                .iter()
                .any(|p| { p.stage == ProjectOpenStage::VerifyingMedia && p.completed_files == 2 }),
            "expected completed_files == 2 in {stages:?}"
        );
        assert!(
            stages
                .iter()
                .any(|p| p.stage == ProjectOpenStage::PreparingAudio),
            "expected PreparingAudio stage in {stages:?}"
        );

        let _ = service.shutdown(Duration::from_secs(2));
    }
}
