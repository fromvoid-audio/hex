//! A stalled callback fence parks its section edit without stalling the worker
//! (#4544): unrelated requests run, later mutations wait in order, and the edit
//! completes or refuses exactly as the former synchronous poll did.
use super::*;
use std::time::Instant;

/// Answers the stopped Arrangement fence only after `remaining` polls;
/// `usize::MAX` models a callback that never runs.
struct StalledFence {
    rejected: bool,
    attempted: bool,
    inner: OfflineSink,
    remaining: Arc<AtomicUsize>,
    begun: Arc<AtomicUsize>,
    cancelled: Arc<AtomicUsize>,
}
impl WorkerAudioSink for StalledFence {
    fn resident_publication_enabled(&self) -> bool {
        true
    }
    fn resident_admission(&self) -> [DeviceResourceAdmission<'_>; 3] {
        self.inner.resident_admission()
    }
    fn native_sampler_hold(&self) -> NativeSamplerReservationHold {
        self.inner.native_sampler_hold()
    }
    fn initialize(&mut self, s: &AtomicBool) -> Result<u32, String> {
        self.inner.initialize(s)
    }
    fn canonical_changed(&mut self, s: Arc<CanonicalAudioSourceSnapshot>) {
        self.inner.canonical_changed(s);
    }
    fn poll(&mut self) {
        self.inner.poll();
    }
    fn close(&mut self) {
        self.inner.close();
    }
    fn begin_section_edit(
        &mut self,
        _: hex_engine::AudioSourceContext,
        _: bool,
    ) -> Result<(), String> {
        if self.rejected {
            return Err("arrangement audio is not current or publication is pending".into());
        }
        self.begun.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
    fn begin_recoverable_section_edit(
        &mut self,
        context: hex_engine::AudioSourceContext,
    ) -> Result<(), String> {
        if !self.rejected {
            return self.begin_section_edit(context, true);
        }
        // The rejected predecessor becomes terminal between admission and dispatch.
        if !std::mem::replace(&mut self.attempted, true) {
            return Err("publication pending".into());
        }
        Ok(())
    }
    fn section_edit_ready(&mut self) -> Option<Result<ArrangementEditPosition, String>> {
        let remaining = self.remaining.load(Ordering::Acquire);
        if remaining == usize::MAX {
            return None;
        }
        if remaining > 0 {
            self.remaining.store(remaining - 1, Ordering::Release);
            return None;
        }
        Some(ArrangementEditPosition::from_frames(0, self.rejected, None))
    }
    fn cancel_section_edit(&mut self) {
        self.cancelled.fetch_add(1, Ordering::AcqRel);
    }
    fn publish_resident(
        &mut self,
        request: crate::service::ResidentPublicationRequest<'_>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
        self.inner.publish_resident(request, admit)
    }
}

struct Fixture {
    service: Service,
    remaining: Arc<AtomicUsize>,
    begun: Arc<AtomicUsize>,
    cancelled: Arc<AtomicUsize>,
    section: hex_project::SectionId,
    device: hex_project::DeviceId,
    revision: u64,
    preset: std::path::PathBuf,
    _files: sampler_export::tests::Files,
}
impl Fixture {
    fn new() -> Self {
        Self::with_rejection(false)
    }
    fn with_rejection(rejected: bool) -> Self {
        let files = sampler_export::tests::Files::new(true);
        let root = files.source().parent().unwrap().to_owned();
        let remaining = Arc::new(AtomicUsize::new(0));
        let begun = Arc::new(AtomicUsize::new(0));
        let cancelled = Arc::new(AtomicUsize::new(0));
        let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
        let service = Service::with_audio_sink_and_native_reservation(
            16,
            2_000_000,
            Some(root.join("recovery/untitled.hex-journal")),
            Box::new(StalledFence {
                rejected,
                attempted: false,
                inner: OfflineSink {
                    observed: Arc::default(),
                    pending: None,
                },
                remaining: remaining.clone(),
                begun: begun.clone(),
                cancelled: cancelled.clone(),
            }),
            crate::ResidentNativeReservation {
                storage: hex_engine::AudioStorageLedgerReservation {
                    data_rows: 512,
                    handle_rows: 128,
                    root_rows: 128,
                    max_retained_bytes: retained,
                    max_construction_peak_bytes: retained
                        + hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
                },
                max_scan_frames: 2_000_000,
            },
        )
        .unwrap();
        let receive = || {
            service
                .events
                .recv_timeout(crate::test_wait::HANG_BOUND)
                .unwrap()
        };
        let _ = receive();
        service
            .submit(Request::Import(files.source().to_owned()))
            .unwrap();
        let imported = receive();
        assert!(imported.error.is_none(), "{:?}", imported.error);
        let track = imported.state.project.tracks()[0].id();
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: hex_engine::default_native_device_state_for_class(
                        hex_engine::NativeDeviceClass::Effect,
                        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                    )
                    .unwrap(),
                },
            )))
            .unwrap();
        let inserted = receive();
        assert!(inserted.error.is_none(), "{:?}", inserted.error);
        let device = inserted.state.project.tracks()[0].devices()[0].id();
        // Marker-only section edits take no lease: clear any auto-created first
        // section before adding the explicit [0..4] fixture section.
        let mut section_revision = inserted.state.revision;
        if let Some(auto) = inserted.state.project.arrangement_sections().first() {
            service
                .submit(Request::EditArrangementSection {
                    project_generation: 0,
                    revision: section_revision,
                    command: Command::from(hex_project::SectionCommand::RemoveArrangementSection(
                        auto.id(),
                    )),
                })
                .unwrap();
            let removed = receive();
            assert!(removed.error.is_none(), "{:?}", removed.error);
            section_revision = removed.state.revision;
        }
        service
            .submit(Request::EditArrangementSection {
                project_generation: 0,
                revision: section_revision,
                command: Command::from(hex_project::SectionCommand::AddArrangementSection {
                    name: "verse".into(),
                    color: hex_project::ElementColor::Rose,
                    start: hex_project::BeatTime::ZERO,
                    end: hex_project::BeatTime::from_quarters(4).unwrap(),
                }),
            })
            .unwrap();
        let added = receive();
        assert!(added.error.is_none(), "{:?}", added.error);
        let Some(Created::ArrangementSection(section)) = added.created else {
            panic!("section")
        };
        assert_eq!(begun.load(Ordering::Acquire), 0);
        Self {
            service,
            remaining,
            begun,
            cancelled,
            section,
            device,
            revision: added.state.revision,
            preset: root.join("unrelated.hex-preset"),
            _files: files,
        }
    }
    fn receive(&self) -> Event {
        self.service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    }
    /// A structural section edit (which fences), an unrelated device query
    /// and a later project mutation, submitted back to back.
    fn submit_edit_query_and_mutation(&self) {
        self.service
            .submit(Request::EditArrangementSection {
                project_generation: 0,
                revision: self.revision,
                command: Command::from(hex_project::SectionCommand::DuplicateArrangementSection(
                    self.section,
                )),
            })
            .unwrap();
        self.service
            .submit(Request::SaveDevicePreset {
                owner: preset::Owner {
                    project_generation: 0,
                    revision: self.revision,
                    device: self.device,
                    class: hex_engine::NativeDeviceClass::Effect,
                    type_id: hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                },
                path: self.preset.clone(),
            })
            .unwrap();
        self.service
            .submit(Request::Edit(Command::from(
                hex_project::ClipCommand::AddScene {
                    name: "later".into(),
                },
            )))
            .unwrap();
    }
}

#[test]
fn stalled_fence_serves_an_unrelated_query_and_refuses_after_the_bound() {
    let fixture = Fixture::new();
    fixture.remaining.store(usize::MAX, Ordering::Release);
    let started = Instant::now();
    fixture.submit_edit_query_and_mutation();
    // The query can finish before or after the real deadline if this worker
    // is descheduled. Both events must preserve the original revision.
    let first = fixture.receive();
    let second = fixture.receive();
    let (query, edit) = if first.error.is_none() {
        (first, second)
    } else {
        (second, first)
    };
    assert!(query.error.is_none(), "{:?}", query.error);
    assert!(fixture.preset.exists());
    assert_eq!(query.state.revision, fixture.revision);
    assert_eq!(fixture.begun.load(Ordering::Acquire), 1);
    assert_eq!(
        edit.error.as_deref(),
        Some("audio output did not acknowledge the arrangement edit; try again")
    );
    assert!(started.elapsed() >= Duration::from_millis(100));
    assert_eq!(edit.state.revision, fixture.revision);
    assert_eq!(fixture.cancelled.load(Ordering::Acquire), 1);
    // The held mutation runs only after the lease resolved.
    let later = fixture.receive();
    assert!(later.error.is_none(), "{:?}", later.error);
    assert_eq!(later.state.revision, fixture.revision + 1);
    let scenes = later.state.project.scenes();
    assert_eq!(scenes.len(), query.state.project.scenes().len() + 1);
    assert_eq!(scenes.last().unwrap().name(), "later");
}

#[test]
fn late_fence_answer_completes_or_refuses_before_later_mutations() {
    let fixture = Fixture::new();
    // The callback answers after a few worker polls.
    fixture.remaining.store(5, Ordering::Release);
    fixture
        .service
        .submit(Request::EditArrangementSection {
            project_generation: 0,
            revision: fixture.revision,
            command: Command::from(hex_project::SectionCommand::DuplicateArrangementSection(
                fixture.section,
            )),
        })
        .unwrap();
    let edit = fixture.receive();
    let completed = edit.error.is_none();
    if completed {
        assert_eq!(edit.state.revision, fixture.revision + 1);
        assert_eq!(edit.state.project.arrangement_sections().len(), 2);
    } else {
        assert_eq!(
            edit.error.as_deref(),
            Some("audio output did not acknowledge the arrangement edit; try again")
        );
        assert_eq!(edit.state.revision, fixture.revision);
        assert_eq!(fixture.cancelled.load(Ordering::Acquire), 1);
    }
    assert_eq!(fixture.begun.load(Ordering::Acquire), 1, "begun once");
    fixture
        .service
        .submit(Request::Edit(Command::from(
            hex_project::ClipCommand::AddScene {
                name: "later".into(),
            },
        )))
        .unwrap();
    let later = fixture.receive();
    assert!(later.error.is_none(), "{:?}", later.error);
    assert_eq!(
        later.state.revision,
        fixture.revision + u64::from(completed) + 1
    );
    assert_eq!(
        later.state.project.arrangement_sections().len(),
        if completed { 2 } else { 1 }
    );
}

/// #4568: parked time is its own phase; the dispatched section phases stay
/// within `worker_us`, which starts only when the parked edit dispatches.
#[test]
fn parked_wait_is_reported_apart_from_the_dispatched_section_phases() {
    use crate::service::diagnostics::{DiagnosticObserver, DiagnosticStage};
    let fixture = Fixture::new();
    let outcomes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = Arc::clone(&outcomes);
    fixture
        .service
        .set_diagnostic_observer(Arc::new(DiagnosticObserver::new(move |event| {
            if matches!(event.stage, DiagnosticStage::OutcomeReady { .. }) {
                observed.lock().unwrap().push(event.details.clone());
            }
        })))
        .unwrap();
    // The callback answers after enough worker polls for a measurable park.
    fixture.remaining.store(20, Ordering::Release);
    fixture
        .service
        .submit(Request::EditArrangementSection {
            project_generation: 0,
            revision: fixture.revision,
            command: Command::from(hex_project::SectionCommand::DuplicateArrangementSection(
                fixture.section,
            )),
        })
        .unwrap();
    let edit = fixture.receive();
    let completed = edit.error.is_none();
    if !completed {
        assert_eq!(
            edit.error.as_deref(),
            Some("audio output did not acknowledge the arrangement edit; try again")
        );
    }
    let details = outcomes
        .lock()
        .unwrap()
        .iter()
        .rfind(|details| details.contains("section_fence_us="))
        .cloned()
        .expect("section outcome");
    let field = |name: &str| -> u64 {
        details
            .split_whitespace()
            .find_map(|field| field.strip_prefix(name)?.strip_prefix('=')?.parse().ok())
            .unwrap_or_else(|| panic!("{name} missing from {details:?}"))
    };
    let parked = field("section_parked_us");
    let worker = field("worker_us");
    assert_eq!(field("section_view_us"), field("section_view_ns") / 1_000);
    if completed {
        assert!(
            field("section_view_ns") > 0,
            "view construction is measured: {details}"
        );
    } else {
        assert_eq!(
            field("section_view_ns"),
            0,
            "refusal has no view: {details}"
        );
    }
    let dispatched: u64 = [
        "section_fence_us",
        "section_edit_us",
        "section_prepare_us",
        "section_publish_us",
        "section_finish_us",
        "section_view_us",
    ]
    .iter()
    .map(|name| field(name))
    .sum();
    assert!(parked > 0, "parked wait is observable: {details}");
    assert!(
        dispatched <= worker,
        "phases {dispatched} within worker {worker}: {details}"
    );
    // A marker-only edit does not need a lease, so even a valid timeout above
    // cannot remove coverage of successful view-construction diagnostics.
    outcomes.lock().unwrap().clear();
    fixture
        .service
        .submit(Request::EditArrangementSection {
            project_generation: 0,
            revision: edit.state.revision,
            command: Command::from(hex_project::SectionCommand::AddArrangementSection {
                name: "marker".into(),
                color: hex_project::ElementColor::Rose,
                start: hex_project::BeatTime::from_quarters(8).unwrap(),
                end: hex_project::BeatTime::from_quarters(12).unwrap(),
            }),
        })
        .unwrap();
    let marker = fixture.receive();
    assert!(marker.error.is_none(), "{:?}", marker.error);
    let marker_details = outcomes
        .lock()
        .unwrap()
        .last()
        .cloned()
        .expect("marker outcome");
    let marker_view = marker_details
        .split_whitespace()
        .find_map(|field| field.strip_prefix("section_view_ns=")?.parse::<u64>().ok())
        .expect("marker view timing");
    assert!(
        marker_view > 0,
        "view construction is measured: {marker_details}"
    );
    outcomes.lock().unwrap().clear();
    fixture
        .service
        .submit(Request::EditArrangementSection {
            project_generation: 0,
            revision: marker.state.revision,
            command: Command::from(hex_project::SectionCommand::AddArrangementSection {
                name: "invalid".into(),
                color: hex_project::ElementColor::Rose,
                start: hex_project::BeatTime::ZERO,
                end: hex_project::BeatTime::ZERO,
            }),
        })
        .unwrap();
    let refused = fixture.receive();
    assert!(refused.error.is_some());
    let details = outcomes
        .lock()
        .unwrap()
        .last()
        .cloned()
        .expect("refused outcome");
    assert!(
        details
            .split_whitespace()
            .any(|field| field == "section_view_ns=0"),
        "{details}"
    );
}

#[test]
fn solo_and_mute_report_their_own_resident_transition_phases() {
    use crate::service::diagnostics::{DiagnosticObserver, DiagnosticStage};
    let fixture = Fixture::new();
    let (send, outcomes) = std::sync::mpsc::channel();
    fixture
        .service
        .set_diagnostic_observer(Arc::new(DiagnosticObserver::new(move |event| {
            if matches!(event.stage, DiagnosticStage::OutcomeReady { .. }) {
                send.send((event.request.unwrap().operation, event.details.clone()))
                    .unwrap();
            }
        })))
        .unwrap();
    fixture
        .service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "switch target".into(),
            },
        )))
        .unwrap();
    let added = fixture.receive();
    assert!(added.error.is_none());
    let track = added.state.project.tracks().last().unwrap().id();
    let (_, details) = outcomes.try_recv().unwrap();
    assert!(!details.contains("track_switch_prepare_us="));
    for (command, operation) in [
        (
            Command::from(hex_project::TrackCommand::ToggleSolo {
                track,
                exclusive: true,
            }),
            "toggle_solo",
        ),
        (
            Command::from(hex_project::TrackCommand::ToggleMute(track)),
            "toggle_mute",
        ),
    ] {
        fixture.service.submit(Request::Edit(command)).unwrap();
        let event = fixture.receive();
        assert!(event.error.is_none(), "{:?}", event.error);
        let (observed, details) = outcomes.try_recv().unwrap();
        assert_eq!(observed, Some(operation));
        for name in [
            "track_switch_prepare_us=",
            "track_switch_publish_us=",
            "track_switch_confirm_us=",
            "track_switch_view_us=",
        ] {
            assert!(
                details.split_whitespace().any(|field| field
                    .strip_prefix(name)
                    .is_some_and(|v| v.parse::<u64>().is_ok())),
                "{name} missing from {details}"
            );
        }
        assert!(
            details.contains("track_switch_incremental=true"),
            "{details}"
        );
        assert!(!details.contains("section_prepare_us="));
    }
}

struct PendingStoppedRestoreSink {
    inner: OfflineSink,
    ready: Arc<AtomicBool>,
    cancelled: Arc<AtomicUsize>,
    reopening: bool,
}

impl WorkerAudioSink for PendingStoppedRestoreSink {
    fn resident_publication_enabled(&self) -> bool {
        true
    }
    fn resident_admission(&self) -> [DeviceResourceAdmission<'_>; 3] {
        self.inner.resident_admission()
    }
    fn native_sampler_hold(&self) -> NativeSamplerReservationHold {
        self.inner.native_sampler_hold()
    }
    fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
        Ok(48_000)
    }
    fn canonical_changed(&mut self, s: Arc<CanonicalAudioSourceSnapshot>) {
        self.inner.canonical_changed(s);
    }
    fn poll(&mut self) {
        self.inner.poll();
    }
    fn close(&mut self) {
        self.inner.close();
    }
    fn prepare_stopped_playback_restore(
        &mut self,
        _: hex_engine::AudioSourceContext,
    ) -> Result<Option<bool>, String> {
        Ok(Some(self.ready.load(Ordering::Acquire)))
    }
    fn plugin_state_restore_pending(&self, _: hex_engine::AudioSourceContext) -> bool {
        self.reopening
    }
    fn stopped_playback_restore_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }
    fn cancel_stopped_playback_restore(&mut self) {
        self.cancelled.fetch_add(1, Ordering::AcqRel);
    }
    fn publish_resident(
        &mut self,
        request: crate::service::ResidentPublicationRequest<'_>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
        self.inner.publish_resident(request, admit)
    }
}

fn pending_stopped_restore_service(sink: PendingStoppedRestoreSink) -> Service {
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
    Service::with_audio_sink_and_native_reservation(
        16,
        2_000_000,
        None,
        Box::new(sink),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 128,
                root_rows: 128,
                max_retained_bytes: retained,
                max_construction_peak_bytes: retained
                    + hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
            },
            max_scan_frames: 2_000_000,
        },
    )
    .unwrap()
}

#[test]
fn stopped_restore_yields_to_pending_plugin_reopen() {
    let cancelled = Arc::new(AtomicUsize::new(0));
    let service = pending_stopped_restore_service(PendingStoppedRestoreSink {
        inner: OfflineSink {
            observed: Arc::default(),
            pending: None,
        },
        ready: Arc::default(),
        cancelled: Arc::clone(&cancelled),
        reopening: true,
    });
    let receive = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .expect("worker event")
    };
    let initial = receive();
    assert!(initial.error.is_none());
    service.submit(Request::RestoreStoppedPlayback).unwrap();
    let terminal = receive();
    assert!(terminal.error.is_none(), "{:?}", terminal.error);
    assert!(terminal.stopped_playback_restore_complete);
    assert!(terminal.stopped_playback_restore_cancelled);
    assert_eq!(terminal.state.revision, initial.state.revision);
    assert_eq!(cancelled.load(Ordering::Acquire), 0);
}

#[test]
fn pending_stopped_restore_refuses_gesture_begin_and_finishes_cleanly() {
    let observed = Arc::new(Observed::default());
    let ready = Arc::new(AtomicBool::new(false));
    let cancelled = Arc::new(AtomicUsize::new(0));
    let sink = PendingStoppedRestoreSink {
        inner: OfflineSink {
            observed: Arc::clone(&observed),
            pending: None,
        },
        ready: Arc::clone(&ready),
        cancelled: Arc::clone(&cancelled),
        reopening: false,
    };
    let service = pending_stopped_restore_service(sink);
    let receive = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .expect("worker event")
    };
    let initial = receive();
    assert!(initial.error.is_none(), "{:?}", initial.error);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "track".into(),
            },
        )))
        .unwrap();
    let added = receive();
    assert!(added.error.is_none(), "{:?}", added.error);
    let track = added.state.project.tracks()[0].id();

    service.submit(Request::RestoreStoppedPlayback).unwrap();
    let pending = receive();
    assert!(pending.error.is_none());
    assert_eq!(
        pending.status.as_deref(),
        Some("restoring stopped playback")
    );
    assert!(!pending.stopped_playback_restore_complete);
    assert!(!pending.stopped_playback_restore_cancelled);

    let key = crate::device_gesture::GestureKey {
        generation: 0,
        token: 1,
    };
    service
        .submit(Request::device_gesture(
            crate::device_gesture::GestureRequest::Begin {
                key,
                target: crate::device_gesture::GestureTarget::TrackGain { track },
            },
        ))
        .unwrap();
    let refused_device = receive();
    assert!(!refused_device.stopped_playback_restore_complete);
    assert!(!refused_device.stopped_playback_restore_cancelled);
    assert_eq!(cancelled.load(Ordering::Acquire), 0);
    let ack = refused_device.gesture_ack.expect("gesture ack");
    assert!(!ack.accepted);
    assert_eq!(ack.reason.as_deref(), Some("restoring stopped playback"));

    let tuning_key = crate::tuning_gesture::TuningGestureKey {
        generation: 0,
        token: 1,
    };
    service
        .submit(Request::TuningGesture(
            crate::tuning_gesture::TuningGestureRequest::Begin { key: tuning_key },
        ))
        .unwrap();
    let refused_tuning = receive();
    assert!(!refused_tuning.stopped_playback_restore_complete);
    assert!(!refused_tuning.stopped_playback_restore_cancelled);
    assert_eq!(cancelled.load(Ordering::Acquire), 0);
    let tuning_ack = refused_tuning.tuning_gesture_ack.expect("tuning ack");
    assert!(!tuning_ack.accepted);
    assert_eq!(
        tuning_ack.reason.as_deref(),
        Some("restoring stopped playback")
    );

    ready.store(true, Ordering::Release);
    let restored = receive();
    assert!(restored.error.is_none(), "{:?}", restored.error);
    assert!(
        restored.status.is_none(),
        "late completion must not put the editor back in restoring"
    );
    assert!(restored.stopped_playback_restore_complete);
    assert!(!restored.stopped_playback_restore_cancelled);
    assert_eq!(cancelled.load(Ordering::Acquire), 0);
    let publications = observed.publications.lock().unwrap();
    assert!(publications.last().is_some_and(|(m, _)| m.stopped_restore));
}

#[test]
fn cancelled_pending_stopped_restore_reports_cancellation_without_error() {
    let observed = Arc::new(Observed::default());
    let ready = Arc::new(AtomicBool::new(false));
    let cancelled = Arc::new(AtomicUsize::new(0));
    let sink = PendingStoppedRestoreSink {
        inner: OfflineSink {
            observed: Arc::clone(&observed),
            pending: None,
        },
        ready,
        cancelled: Arc::clone(&cancelled),
        reopening: false,
    };
    let service = pending_stopped_restore_service(sink);
    let receive = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .expect("worker event")
    };
    let initial = receive();
    assert!(initial.error.is_none(), "{:?}", initial.error);

    service.submit(Request::RestoreStoppedPlayback).unwrap();
    let pending = receive();
    assert!(pending.error.is_none());
    assert!(!pending.stopped_playback_restore_complete);
    assert!(!pending.stopped_playback_restore_cancelled);

    // An intervening canonical edit changes the revision and cancels the
    // pending stopped restore without emitting a restore publication.
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "extra".into(),
            },
        )))
        .unwrap();
    let edited = receive();
    assert!(edited.error.is_none(), "{:?}", edited.error);
    assert!(edited.stopped_playback_restore_complete);
    assert!(edited.stopped_playback_restore_cancelled);
    assert_eq!(cancelled.load(Ordering::Acquire), 1);
}

#[test]
fn undo_during_active_gesture_after_section_edit_succeeds_without_fence_conflict() {
    use crate::device_gesture::{GestureKey, GestureRequest, GestureTarget, ParameterValue};
    use hex_project::{BeatTime, Created};

    let observed = Arc::new(Observed::default());
    let begun = Arc::new(AtomicUsize::new(0));
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
    let sink = StalledFence {
        rejected: false,
        attempted: false,
        inner: OfflineSink {
            observed: Arc::clone(&observed),
            pending: None,
        },
        remaining: Arc::new(AtomicUsize::new(0)),
        begun: Arc::clone(&begun),
        cancelled: Arc::new(AtomicUsize::new(0)),
    };
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        2_000_000,
        None,
        Box::new(sink),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 128,
                root_rows: 128,
                max_retained_bytes: retained,
                max_construction_peak_bytes: retained
                    + hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
            },
            max_scan_frames: 2_000_000,
        },
    )
    .unwrap();
    let receive = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .expect("worker event")
    };
    let _ = receive();

    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "track".into(),
            },
        )))
        .unwrap();
    let added = receive();
    let track = added.state.project.tracks()[0].id();

    // Add a section and duplicate it so the top of Undo requires stopped section publication.
    service
        .submit(Request::EditArrangementSection {
            project_generation: 0,
            revision: added.state.revision,
            command: Command::from(hex_project::SectionCommand::AddArrangementSection {
                name: "verse".into(),
                color: hex_project::ElementColor::Rose,
                start: BeatTime::ZERO,
                end: BeatTime::from_quarters(4).unwrap(),
            }),
        })
        .unwrap();
    let sec_ev = receive();
    let Some(Created::ArrangementSection(section)) = sec_ev.created else {
        panic!("expected section");
    };
    service
        .submit(Request::EditArrangementSection {
            project_generation: 0,
            revision: sec_ev.state.revision,
            command: Command::from(hex_project::SectionCommand::DuplicateArrangementSection(
                section,
            )),
        })
        .unwrap();
    let dup_ev = receive();
    assert!(dup_ev.error.is_none(), "{:?}", dup_ev.error);

    // Begin + change a device gesture while the top of Undo is that stopped section edit.
    let key = GestureKey {
        generation: 0,
        token: 1,
    };
    service
        .submit(Request::device_gesture(GestureRequest::Begin {
            key,
            target: GestureTarget::TrackGain { track },
        }))
        .unwrap();
    assert!(receive().gesture_ack.unwrap().accepted);
    service
        .submit(Request::device_gesture(GestureRequest::Change {
            key,
            sequence: 1,
            value: ParameterValue::Float(0.4),
        }))
        .unwrap();
    assert!(receive().gesture_ack.unwrap().accepted);

    // Undo commits the gesture and undoes the gesture cleanly without acquiring a conflicting stopped fence.
    service.submit(Request::Undo).unwrap();
    let undone = receive();
    assert!(
        undone.error.is_none(),
        "Undo during active gesture after section edit must not self-conflict: {:?}",
        undone.error
    );
    assert!((undone.state.project.track(track).unwrap().gain() - 1.0).abs() < 1e-6);
    assert_eq!(
        undone.state.project.arrangement_sections().len(),
        dup_ev.state.project.arrangement_sections().len()
    );
}

#[test]
fn resident_recording_prepare_helpers_preserve_sibling_recording_targets() {
    use hex_lattice_contract::{DeviceAutomationTarget, DeviceTypeId};

    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
    let mut session = Session::new(48_000, 16, 8_000_000)
        .unwrap()
        .with_native_reservation(crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 128,
                root_rows: 128,
                max_retained_bytes: retained,
                max_construction_peak_bytes: retained
                    + hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
            },
            max_scan_frames: 2_000_000,
        })
        .unwrap();
    let Created::Track(track) = session
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "track".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let state =
        hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.utility")).unwrap();
    let Created::Device(device) = session
        .editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state,
        }))
        .unwrap()
    else {
        panic!("utility");
    };
    let param_target = hex_engine::native_parameter_input_target(
        session.project(),
        device,
        DeviceAutomationTarget::HostInputGain,
    )
    .unwrap();
    let context = hex_engine::AudioSourceContext {
        project_generation: 0,
        editor_revision: 1,
    };
    let observed = Arc::new(Observed::default());
    let mut sink = OfflineSink {
        observed,
        pending: None,
    };
    let admission = crate::service::sampler_export::Admission::default();
    let base = session
        .publish_resident_snapshot(context, &mut sink, admission, None)
        .unwrap();

    // 1. Arm gain recording, then arm native parameter recording -> must preserve gain_recording_track.
    let with_gain = session
        .prepare_resident_gain_recording(track, context, &mut sink, admission, &base)
        .unwrap();
    assert_eq!(with_gain.prepared.gain_recording_track(), Some(track));

    let with_both = session
        .prepare_resident_native_parameter_recording(
            Some(param_target),
            context,
            &mut sink,
            admission,
            &with_gain,
        )
        .unwrap();
    assert_eq!(with_both.prepared.gain_recording_track(), Some(track));
    assert_eq!(
        with_both.prepared.native_parameter_input_target(),
        Some(param_target)
    );

    // Re-preparing gain recording preserves native_parameter_input_target.
    let rearmed_gain = session
        .prepare_resident_gain_recording(track, context, &mut sink, admission, &with_both)
        .unwrap();
    assert_eq!(rearmed_gain.prepared.gain_recording_track(), Some(track));
    assert_eq!(
        rearmed_gain.prepared.native_parameter_input_target(),
        Some(param_target)
    );
}

#[test]
fn live_scene_delete_recovers_when_predecessor_rejects_after_admission() {
    let fixture = Fixture::with_rejection(true);
    fixture
        .service
        .submit(Request::EditArrangementSection {
            project_generation: 0,
            revision: fixture.revision,
            command: Command::from(hex_project::SectionCommand::DeleteArrangementSection(
                fixture.section,
            )),
        })
        .unwrap();
    let result = fixture.receive();
    assert!(result.error.is_none(), "{:?}", result.error);
    assert!(
        result
            .state
            .project
            .arrangement_sections()
            .iter()
            .all(|section| section.id() != fixture.section)
    );
}
