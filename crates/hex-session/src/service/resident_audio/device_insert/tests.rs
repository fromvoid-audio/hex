use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicU8, AtomicU64},
};

mod return_removal;

const PENDING: u8 = 0;
const INSTALLED: u8 = 1;
const CANCELLED: u8 = 2;
const REFUSED: u8 = 3;
const EXPIRED: u8 = 4;
const OUTPUT_CLOSED: u8 = 5;
const SOURCE_CHANGED: u8 = 6;
const LATENCY_CHANGED: u8 = 7;

#[derive(Debug)]
struct FixtureReceipt {
    recording_effect_insert: bool,
    submission: ResidentGraphSubmission,
    state: AtomicU8,
    deadline: Instant,
}

impl DeviceInsertAudioReceipt for Arc<FixtureReceipt> {
    fn submission(&self) -> ResidentGraphSubmission {
        self.submission
    }

    fn state(&self) -> DeviceInsertAudioState {
        if Instant::now() >= self.deadline {
            let _ =
                self.state
                    .compare_exchange(PENDING, EXPIRED, Ordering::AcqRel, Ordering::Acquire);
        }
        match self.state.load(Ordering::Acquire) {
            PENDING => DeviceInsertAudioState::Pending,
            INSTALLED => DeviceInsertAudioState::Installed,
            CANCELLED => DeviceInsertAudioState::Cancelled,
            EXPIRED => DeviceInsertAudioState::Expired,
            OUTPUT_CLOSED => DeviceInsertAudioState::OutputClosed,
            SOURCE_CHANGED => DeviceInsertAudioState::Refused(
                hex_engine::PlaybackHandoffRejection::RuntimeFenceChanged,
            ),
            REFUSED => DeviceInsertAudioState::Refused(
                hex_engine::PlaybackHandoffRejection::DeviceInsertNeedsConfirmation,
            ),
            LATENCY_CHANGED => DeviceInsertAudioState::Refused(
                hex_engine::PlaybackHandoffRejection::LatencyLayoutChanged,
            ),
            _ => panic!("unknown fixture receipt state"),
        }
    }

    fn cancel(&self) -> bool {
        self.state
            .compare_exchange(PENDING, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

#[derive(Default)]
struct Fixture {
    active: Option<ResidentRuntimeLoop>,
    candidate: Option<Arc<FixtureReceipt>>,
    offer_deadline: Option<Instant>,
    revision: u64,
    pending_parameters: Option<PluginParameterResult>,
    pending_conversion: Option<PluginParameterConversionResult>,
    provide_stopped_power_fence: bool,
    observed_power_on: Vec<Option<ResidentPowerOn>>,
    pending_publication: bool,
    pending_observed: Option<std::sync::mpsc::SyncSender<()>>,
    no_output: bool,
    playing: bool,
    recording: bool,
}

impl WorkerAudioSink for Arc<Mutex<Fixture>> {
    fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
        Ok(48_000)
    }

    fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {}
    fn close(&mut self) {}
    fn poll(&mut self) {}

    fn resident_publication_enabled(&self) -> bool {
        true
    }

    fn bound_recording_active(&mut self) -> bool {
        self.lock().unwrap().recording
    }

    fn resident_playing(&mut self) -> bool {
        self.lock().unwrap().playing
    }

    fn prepare_resident_effects(
        &mut self,
        input: ResidentEffectPreparation<'_>,
        prepare: &mut dyn FnMut(
            &hex_engine::AudioCandidateEffects<'_, '_>,
        ) -> Result<PreparedRevision, hex_engine::Invalid>,
    ) -> Result<Option<PreparedRevision>, String> {
        self.lock()
            .unwrap()
            .observed_power_on
            .push(input.power_on());
        let mut plugin_devices = Vec::new();
        let _ = input.visit_plugin_devices(|dest, device_id, state| {
            let is_instrument = matches!(
                dest,
                crate::service::PluginEffectDestination::Instrument(_)
                    | crate::service::PluginEffectDestination::ReplaceInstrument { .. }
            );
            plugin_devices.push((
                dest.owner(),
                device_id,
                is_instrument,
                state.type_id(),
                hex_lattice_contract::ForeignProcessorBinding {
                    root: 1,
                    instance: device_id,
                    graph: input.context().editor_revision.max(1),
                    epoch: 1,
                },
            ));
            Ok(())
        });
        if !plugin_devices.is_empty() {
            hex_engine::AudioCandidateEffects::with_test_foreign_devices(
                &plugin_devices,
                std::num::NonZeroU64::new(1).unwrap(),
                0,
                prepare,
            )
            .map(Some)
            .map_err(|error| error.to_string())
        } else {
            hex_engine::AudioCandidateEffects::with_host_definitions(&[], prepare)
                .map(Some)
                .map_err(|error| error.to_string())
        }
    }

    fn stopped_resident_power_fence(
        &mut self,
        context: hex_engine::AudioSourceContext,
        _: u64,
    ) -> Result<Option<ResidentFreshRuntimeFence>, String> {
        let fixture = self.lock().unwrap();
        if !fixture.provide_stopped_power_fence {
            return Ok(None);
        }
        let active = fixture
            .active
            .filter(|active| active.source_context == Some(context));
        Ok(active.map(|active| ResidentFreshRuntimeFence {
            output_identity: active.output_identity,
            active_audio_revision: active.audio_revision,
            route_generation: 0,
            admitted_command_ticket: 0,
            output_fault_epoch: 0,
            consumed_stop_generation: 1,
        }))
    }

    fn stopped_resident_return_power_on_fence(
        &mut self,
        context: hex_engine::AudioSourceContext,
        _: hex_engine::ProcessorChainOwner,
        _: u64,
    ) -> Result<Option<ResidentFreshRuntimeFence>, String> {
        self.stopped_resident_power_fence(context, 0)
    }

    fn confirms_device_inserts(&self) -> bool {
        true
    }

    fn resident_publication_readiness(&mut self) -> ResidentPublicationReadiness {
        let fixture = self.lock().unwrap();
        if fixture.no_output {
            return ResidentPublicationReadiness::NoOutput;
        }
        fixture
            .active
            .map_or(ResidentPublicationReadiness::NoOutput, |submission| {
                if fixture.pending_publication {
                    if let Some(observed) = &fixture.pending_observed {
                        let _ = observed.try_send(());
                    }
                    ResidentPublicationReadiness::Pending {
                        submission,
                        applied_revision: submission.audio_revision.saturating_sub(1),
                        publication_in_flight: true,
                    }
                } else {
                    ResidentPublicationReadiness::Applied {
                        submission,
                        publication_in_flight: false,
                    }
                }
            })
    }

    fn device_insert_receipt(
        &mut self,
        submission: ResidentGraphSubmission,
    ) -> Option<Box<dyn DeviceInsertAudioReceipt>> {
        let fixture = self.lock().unwrap();
        let receipt = fixture.candidate.as_ref()?;
        (receipt.submission == submission).then(|| Box::new(Arc::clone(receipt)) as Box<_>)
    }

    fn offer_device_insert_consent(
        &mut self,
        submission: ResidentGraphSubmission,
    ) -> Option<Instant> {
        let fixture = self.lock().unwrap();
        let receipt = fixture.candidate.as_ref()?;
        let deadline = fixture.offer_deadline?;
        (receipt.submission == submission
            && receipt.state.load(Ordering::Acquire) == REFUSED
            && Instant::now() < deadline)
            .then_some(deadline)
    }

    fn resident_runtime_loop(
        &mut self,
        _: hex_engine::AudioSourceContext,
    ) -> Result<Option<ResidentRuntimeLoop>, String> {
        let fixture = self.lock().unwrap();
        if fixture.no_output {
            return Ok(None);
        }
        if fixture.pending_publication {
            return Err("playback publication already pending".into());
        }
        Ok(fixture.active)
    }

    fn publish_resident_transition(
        &mut self,
        request: crate::service::ResidentPublicationRequest<'_>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
        let crate::service::ResidentPublicationRequest {
            playback,
            resources,
            metadata,
            policy,
            metadata_limit,
            inputs,
            ..
        } = request;
        let result = (|| {
            let captured = resources
                .ok_or("missing fixture resources")?
                .capture_on_control(metadata_limit)
                .map_err(|error| format!("{error:?}"))?;
            admit(&[DeviceResourceAdmission::unpublished_on_control(
                &playback,
                Some(&captured),
            )])
        })();
        if let Err(error) = result {
            return Err(Box::new(ResidentPublicationRefusal {
                kind: ResidentPublicationFailure::Other,
                playback,
                error,
            }));
        }
        if let ResidentPublicationPolicy::DeviceInsert {
            confirmation: Some(refused),
            ..
        } = policy
            && self.offer_device_insert_consent(refused).is_none()
        {
            return Err(Box::new(ResidentPublicationRefusal {
                kind: ResidentPublicationFailure::Other,
                playback,
                error: "device insert confirmation is no longer current".into(),
            }));
        }
        let mut fixture = self.lock().unwrap();
        if fixture.no_output && !matches!(policy, ResidentPublicationPolicy::DeviceInsert { .. }) {
            return Ok(ResidentPublicationAcceptance::OfflineRetained);
        }
        fixture.revision += 1;
        let observation = ResidentRuntimeLoop {
            output_identity: 51,
            audio_revision: fixture.revision,
            source_context: Some(metadata.context),
            source_origin: metadata.source_origin,
            section_loop: None,
        };
        if let ResidentPublicationPolicy::DeviceInsert { predecessor, .. } = policy {
            assert_eq!(Some(predecessor), fixture.active);
            let receipt = Arc::new(FixtureReceipt {
                recording_effect_insert: playback.recording_effect_insert(),
                submission: ResidentGraphSubmission {
                    output_identity: observation.output_identity,
                    audio_revision: observation.audio_revision,
                    context: metadata.context,
                },
                state: AtomicU8::new(PENDING),
                deadline: Instant::now() + Duration::from_millis(250),
            });
            if let Some(control) = inputs.device_insert_control {
                control.bind_device_insert_receipt(Box::new(Arc::clone(&receipt)));
            }
            fixture.candidate = Some(receipt);
        } else {
            fixture.active = Some(observation);
        }
        Ok(ResidentPublicationAcceptance::Submitted {
            output_identity: observation.output_identity,
            audio_revision: observation.audio_revision,
        })
    }

    fn plugin_parameters_ready(&self) -> bool {
        self.lock().unwrap().pending_parameters.is_some()
    }

    fn take_plugin_parameters(&mut self) -> Option<PluginParameterResult> {
        self.lock().unwrap().pending_parameters.take()
    }

    fn plugin_parameter_conversion_ready(&self) -> bool {
        self.lock().unwrap().pending_conversion.is_some()
    }

    fn take_plugin_parameter_conversion(&mut self) -> Option<PluginParameterConversionResult> {
        self.lock().unwrap().pending_conversion.take()
    }
}

fn service() -> (Service, Arc<Mutex<Fixture>>, Event) {
    let fixture = Arc::new(Mutex::new(Fixture::default()));
    let max = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES;
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        1024,
        None,
        Box::new(Arc::clone(&fixture)),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: max * 2,
                max_construction_peak_bytes: max * 3,
            },
            max_scan_frames: 1024,
        },
    )
    .unwrap();
    let initial = receive(&service);
    (service, fixture, initial)
}

fn receive(service: &Service) -> Event {
    let event = service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap();
    assert!(event.error.is_none(), "{:?}", event.error);
    event
}

fn install_candidate(service: &Service, fixture: &Mutex<Fixture>) -> Event {
    let submission = {
        let mut fixture = fixture.lock().unwrap();
        let receipt = fixture.candidate.as_ref().unwrap();
        assert_eq!(receipt.state.swap(INSTALLED, Ordering::AcqRel), PENDING);
        let submission = receipt.submission;
        fixture.active = Some(ResidentRuntimeLoop {
            output_identity: submission.output_identity,
            audio_revision: submission.audio_revision,
            source_context: Some(submission.context),
            source_origin: ResidentSourceOrigin::CanonicalCandidate,
            section_loop: None,
        });
        submission
    };
    let installed = receive(service);
    assert!(installed.request_complete);
    assert_eq!(
        installed.device_insert_complete,
        Some(DeviceInsertCompletion {
            submission,
            outcome: DeviceInsertOutcome::Installed
        })
    );
    installed
}

fn insert_utility(service: &Service) -> Event {
    let state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            },
        )))
        .unwrap();
    let pending = receive(service);
    assert!(!pending.request_complete);
    assert!(pending.state.project.main_devices().is_empty());
    assert!(!pending.state.can_undo);
    pending
}

fn offer_insert(service: &Service, fixture: &Mutex<Fixture>) -> DeviceInsertConfirmation {
    insert_utility(service);
    let refused = {
        let mut fixture = fixture.lock().unwrap();
        fixture.offer_deadline = Some(Instant::now() + Duration::from_secs(30));
        fixture.candidate.clone().unwrap()
    };
    refused.state.store(REFUSED, Ordering::Release);
    let offered = receive(service);
    assert!(!offered.request_complete);
    assert!(offered.device_insert_complete.is_none());
    assert!(offered.state.project.main_devices().is_empty());
    assert!(!offered.state.can_undo);
    let offer = offered.device_insert_confirmation.unwrap();
    assert_eq!(offer.submission(), refused.submission);
    offer
}

struct SavedFile(PathBuf);

impl SavedFile {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "hex-device-insert-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for SavedFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn builtin_browser_proposal_cancel_fences_the_callback_and_completes_exactly_once() {
    let (service, fixture, initial) = service();
    let initial_runtime = fixture.lock().unwrap().active;
    let insert = |control| Request::DropBrowserDeviceOnArrangement {
        project_generation: 0,
        revision: initial.state.revision,
        source: crate::service::ArrangementDeviceSource::Catalog {
            class: hex_engine::NativeDeviceClass::Instrument,
            type_id: hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.operator"),
        },
        destination: ArrangementDeviceDestination::NewTrack { before_track: None },
        new_track_gain: None,
        control: Some(control),
    };
    let control = Arc::new(PluginEffectControl::default());
    service.submit(insert(Arc::clone(&control))).unwrap();
    let staged = receive(&service);
    assert!(staged.error.is_none(), "{:?}", staged.error);
    assert!(!staged.request_complete);
    assert!(staged.device_insert_proposal_complete.is_none());
    assert_eq!(staged.state.project, initial.state.project);
    let exact = fixture.lock().unwrap().candidate.clone().unwrap();
    assert!(control.cancel());
    // The callback tries immediately after Cancel, before Session polling.
    assert!(
        exact
            .state
            .compare_exchange(PENDING, INSTALLED, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    );
    let refused = receive(&service);
    let terminal = refused.device_insert_proposal_complete.unwrap();
    assert!(Arc::ptr_eq(&terminal.control, &control));
    assert!(!terminal.accepted);
    assert_eq!(
        refused.device_insert_complete.unwrap().outcome,
        DeviceInsertOutcome::Cancelled
    );
    assert_eq!(refused.state.project, initial.state.project);
    assert_eq!(fixture.lock().unwrap().active, initial_runtime);

    service.submit(insert(control)).unwrap();
    let replayed = service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap();
    assert!(replayed.error.unwrap().contains("already submitted"));
    assert!(replayed.device_insert_proposal_complete.is_none());
    assert_eq!(replayed.state.project, initial.state.project);

    let committed = Arc::new(PluginEffectControl::default());
    service.submit(insert(Arc::clone(&committed))).unwrap();
    assert!(!receive(&service).request_complete);
    let receipt = fixture.lock().unwrap().candidate.clone().unwrap();
    assert_eq!(
        receipt
            .state
            .compare_exchange(PENDING, INSTALLED, Ordering::AcqRel, Ordering::Acquire),
        Ok(PENDING)
    );
    assert!(!committed.cancel());
    let accepted = receive(&service);
    let terminal = accepted.device_insert_proposal_complete.unwrap();
    assert!(Arc::ptr_eq(&terminal.control, &committed));
    assert!(terminal.accepted);
    assert_eq!(
        accepted.device_insert_complete.unwrap().submission,
        receipt.submission
    );
    assert_eq!(
        accepted.state.project.tracks().len(),
        initial.state.project.tracks().len() + 1
    );
}

#[test]
fn catalog_proposal_keeps_selection_and_the_exact_terminal_for_each_entry_point() {
    use hex_engine::NativeDeviceClass;
    use hex_lattice_contract::DeviceTypeId;

    enum Inbox {
        BrowserEnter,
        Bus,
        TrackRail,
        TrackPicker,
        ReplaceInstrument,
    }
    for inbox in [
        Inbox::BrowserEnter,
        Inbox::Bus,
        Inbox::TrackRail,
        Inbox::TrackPicker,
        Inbox::ReplaceInstrument,
    ] {
        let (service, fixture, _) = service();
        service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::AddTrack {
                    name: "existing".into(),
                },
            )))
            .unwrap();
        let mut original = receive(&service);
        let track = original.state.project.tracks()[0].id();
        let prior_instrument = if matches!(inbox, Inbox::ReplaceInstrument) {
            let state = hex_engine::default_native_device_state_for_class(
                NativeDeviceClass::Instrument,
                DeviceTypeId::from_static("hex.test.sine"),
            )
            .unwrap();
            service
                .submit(Request::Edit(Command::from(
                    hex_project::DeviceCommand::InsertInstrument { track, state },
                )))
                .unwrap();
            let seeded = receive(&service);
            assert!(!seeded.request_complete && seeded.error.is_none());
            original = install_candidate(&service, &fixture);
            assert!(
                original.request_complete && original.error.is_none(),
                "{:?}",
                original.error
            );
            Some(
                original
                    .state
                    .project
                    .track(track)
                    .unwrap()
                    .instrument()
                    .unwrap()
                    .id(),
            )
        } else {
            None
        };
        let original_runtime = fixture.lock().unwrap().active;
        let insert = |control| match inbox {
            Inbox::BrowserEnter => Request::InsertBrowserInstrumentTrack {
                project_generation: 0,
                revision: original.state.revision,
                class: NativeDeviceClass::Instrument,
                type_id: DeviceTypeId::from_static("hex.instrument.operator"),
                new_track_gain: Some(0.5),
                control: Some(control),
            },
            Inbox::Bus => Request::InsertEffectBusDevice {
                project_generation: 0,
                revision: original.state.revision,
                destination: EffectBusDestination::Main,
                class: NativeDeviceClass::Effect,
                type_id: DeviceTypeId::from_static("hex.utility"),
                before: None,
                control: Some(control),
            },
            Inbox::TrackRail => Request::DropNativeDevice {
                project_generation: 0,
                revision: original.state.revision,
                source: NativeDeviceDropSource::Browser {
                    class: NativeDeviceClass::Effect,
                    type_id: DeviceTypeId::from_static("hex.utility"),
                },
                track,
                before: None,
                replace: None,
                control: Some(control),
            },
            Inbox::TrackPicker | Inbox::ReplaceInstrument => {
                let (placement, class, type_id) = match prior_instrument {
                    Some(device) => (
                        TrackCatalogPlacement::ReplaceInstrument(device),
                        NativeDeviceClass::Instrument,
                        DeviceTypeId::from_static("hex.instrument.operator"),
                    ),
                    None => (
                        TrackCatalogPlacement::Insert { before: None },
                        NativeDeviceClass::Effect,
                        DeviceTypeId::from_static("hex.utility"),
                    ),
                };
                Request::LoadTrackCatalogDevice {
                    project_generation: 0,
                    revision: original.state.revision,
                    track,
                    class,
                    type_id,
                    placement,
                    control,
                }
            }
        };
        if matches!(inbox, Inbox::TrackPicker | Inbox::ReplaceInstrument) {
            let control = Arc::new(PluginEffectControl::default());
            let mut stale = insert(Arc::clone(&control));
            if let Request::LoadTrackCatalogDevice { revision, .. } = &mut stale {
                *revision += 1;
            }
            service.submit(stale).unwrap();
            let refused = service
                .events
                .recv_timeout(crate::test_wait::HANG_BOUND)
                .unwrap();
            assert!(
                refused.request_complete
                    && refused.error.as_ref().unwrap().contains("project changed")
            );
            assert_eq!(refused.state.project, original.state.project);
            let completion = refused.device_insert_proposal_complete.unwrap();
            assert!(!completion.accepted && Arc::ptr_eq(&completion.control, &control));
        }
        for cancel in [true, false] {
            let control = Arc::new(PluginEffectControl::default());
            service.submit(insert(Arc::clone(&control))).unwrap();
            let staged = receive(&service);
            assert!(!staged.request_complete);
            assert!(staged.created.is_none() && staged.device_insert_proposal_complete.is_none());
            assert_eq!(staged.state.project, original.state.project);
            let receipt = fixture.lock().unwrap().candidate.clone().unwrap();
            if cancel {
                assert!(control.cancel());
                assert_eq!(receipt.state(), DeviceInsertAudioState::Cancelled);
            } else {
                assert_eq!(
                    receipt.state.compare_exchange(
                        PENDING,
                        INSTALLED,
                        Ordering::AcqRel,
                        Ordering::Acquire
                    ),
                    Ok(PENDING)
                );
                assert!(!control.cancel());
            }
            let terminal = receive(&service);
            let proposal = terminal.device_insert_proposal_complete.unwrap();
            assert!(Arc::ptr_eq(&proposal.control, &control));
            assert_eq!(proposal.accepted, !cancel);
            assert_eq!(
                terminal.device_insert_complete.unwrap().submission,
                receipt.submission
            );
            if cancel {
                assert_eq!(terminal.state.project, original.state.project);
                assert_eq!(fixture.lock().unwrap().active, original_runtime);
            } else {
                match inbox {
                    Inbox::BrowserEnter => {
                        let Created::Track(id) = terminal.created.unwrap() else {
                            panic!("created track")
                        };
                        assert_eq!(terminal.state.project.track(id).unwrap().gain(), 0.5);
                    }
                    Inbox::Bus => {
                        assert_eq!(terminal.state.project.main_devices().len(), 1);
                        assert!(matches!(terminal.created, Some(Created::Device(_))));
                    }
                    Inbox::TrackRail => {
                        assert_eq!(
                            terminal.state.project.track(track).unwrap().devices().len(),
                            1
                        );
                        assert!(terminal.created.is_none());
                    }
                    Inbox::TrackPicker => {
                        let track = terminal.state.project.track(track).unwrap();
                        assert_eq!(track.devices().len(), 1);
                        assert_eq!(
                            terminal.created,
                            Some(Created::Device(track.devices()[0].id()))
                        );
                    }
                    Inbox::ReplaceInstrument => {
                        let device = terminal
                            .state
                            .project
                            .track(track)
                            .unwrap()
                            .instrument()
                            .unwrap();
                        assert_eq!(Some(device.id()), prior_instrument);
                        assert_eq!(
                            device.state().type_id(),
                            DeviceTypeId::from_static("hex.instrument.operator")
                        );
                        assert!(terminal.created.is_none());
                    }
                }
            }
        }
    }
}

#[test]
fn browser_device_insertions_wait_for_the_exact_install_receipt() {
    let (service, fixture, _) = service();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "audio".into(),
            },
        )))
        .unwrap();
    let original = receive(&service);
    let track = original.state.project.tracks()[0].id();
    let class = hex_engine::NativeDeviceClass::Effect;
    let type_id = hex_lattice_contract::DeviceTypeId::from_static("hex.eq");

    let drop_on_track = |revision| Request::DropNativeDevice {
        project_generation: 0,
        revision,
        source: NativeDeviceDropSource::Browser { class, type_id },
        track,
        before: None,
        replace: None,
        control: None,
    };
    service
        .submit(drop_on_track(original.state.revision))
        .unwrap();
    let staged = receive(&service);
    assert!(!staged.request_complete);
    assert_eq!(staged.state.project, original.state.project);
    assert_eq!(staged.state.revision, original.state.revision);

    let (candidate, predecessor) = {
        let fixture = fixture.lock().unwrap();
        (fixture.candidate.clone().unwrap(), fixture.active)
    };
    assert!(candidate.recording_effect_insert);
    candidate.state.store(REFUSED, Ordering::Release);
    let refused = service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap();
    assert!(refused.request_complete);
    assert!(refused.error.is_some());
    assert_eq!(refused.state.project, original.state.project);
    assert_eq!(refused.state.revision, original.state.revision);
    assert_eq!(fixture.lock().unwrap().active, predecessor);

    let mut installed = refused;
    let requests = [
        drop_on_track(original.state.revision),
        Request::AddNativeDevice {
            track,
            class,
            type_id: Box::new(type_id),
            before: None,
        },
        Request::DropBrowserDeviceOnArrangement {
            project_generation: 0,
            revision: original.state.revision + 2,
            source: crate::service::ArrangementDeviceSource::Catalog { class, type_id },
            destination: ArrangementDeviceDestination::NewTrack { before_track: None },
            new_track_gain: None,
            control: None,
        },
    ];
    for (index, request) in requests.into_iter().enumerate() {
        service.submit(request).unwrap();
        let staged = receive(&service);
        assert!(!staged.request_complete);
        assert_eq!(staged.state.project, installed.state.project);
        assert_eq!(staged.state.revision, installed.state.revision);

        let submission = {
            let mut fixture = fixture.lock().unwrap();
            let receipt = fixture.candidate.as_ref().unwrap();
            let submission = receipt.submission;
            assert_eq!(
                receipt.state.compare_exchange(
                    PENDING,
                    INSTALLED,
                    Ordering::AcqRel,
                    Ordering::Acquire
                ),
                Ok(PENDING)
            );
            fixture.active = Some(ResidentRuntimeLoop {
                output_identity: submission.output_identity,
                audio_revision: submission.audio_revision,
                source_context: Some(submission.context),
                source_origin: ResidentSourceOrigin::CanonicalCandidate,
                section_loop: None,
            });
            submission
        };
        let prior = installed;
        installed = receive(&service);
        assert!(installed.request_complete);
        assert_eq!(installed.state.revision, prior.state.revision + 1);
        assert_eq!(
            installed.device_insert_complete,
            Some(DeviceInsertCompletion {
                submission,
                outcome: DeviceInsertOutcome::Installed
            })
        );
        if index == 2 {
            assert!(
                installed.created.is_none(),
                "arrangement drop keeps track focus"
            );
            let new_track = installed.state.project.tracks().last().unwrap();
            assert_eq!(new_track.devices()[0].state().type_id(), type_id);
        } else {
            assert_eq!(
                installed
                    .state
                    .project
                    .track(track)
                    .unwrap()
                    .devices()
                    .len(),
                index + 1
            );
        }
    }
}

#[test]
fn native_moves_wait_for_the_exact_audio_receipt_and_preserve_noops() {
    let (service, fixture, _) = service();
    let run = |request| {
        service.submit(request).unwrap();
        receive(&service)
    };
    let add_track = |name: &str| {
        let Created::Track(track) = run(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack { name: name.into() },
        )))
        .created
        .unwrap() else {
            panic!("track");
        };
        track
    };
    let source = add_track("source");
    let destination = add_track("destination");
    let class = hex_engine::NativeDeviceClass::Effect;
    let type_id = hex_lattice_contract::DeviceTypeId::from_static("hex.utility");
    let add = || {
        assert!(
            !run(Request::AddNativeDevice {
                track: source,
                class,
                type_id: Box::new(type_id),
                before: None,
            })
            .request_complete
        );
        install_candidate(&service, &fixture)
    };
    add();
    let original = add().state;
    let devices = original.project.track(source).unwrap().devices();
    let first = devices[0].id();
    let second = devices[1].id();
    let reorder = |before| Request::ReorderDevices {
        project_generation: 0,
        revision: original.revision,
        owner: hex_project::DeviceChainOwner::Track(source),
        selected: hex_project::DeviceSelectionIds::new(&[first]).unwrap(),
        before,
    };
    let pending = run(reorder(None));
    assert!(!pending.request_complete);
    assert_eq!(pending.state.project, original.project);
    let predecessor = {
        let mut fixture = fixture.lock().unwrap();
        fixture.offer_deadline = Some(Instant::now() + Duration::from_secs(3));
        fixture
            .candidate
            .as_ref()
            .unwrap()
            .state
            .store(REFUSED, Ordering::Release);
        fixture.active
    };
    let offer = receive(&service).device_insert_confirmation.unwrap();
    assert!(offer.cancel());
    let cancelled = receive(&service);
    assert_eq!(
        cancelled.device_insert_complete.unwrap().outcome,
        DeviceInsertOutcome::Cancelled
    );
    assert_eq!(cancelled.state.revision, original.revision);
    assert_eq!(cancelled.state.project, original.project);
    assert_eq!(fixture.lock().unwrap().active, predecessor);

    let unchanged = run(reorder(Some(second)));
    assert!(unchanged.request_complete);
    assert_eq!(unchanged.state.revision, original.revision);
    assert_eq!(unchanged.state.project, original.project);
    assert_eq!(fixture.lock().unwrap().active, predecessor);

    let pending = run(Request::MoveTrackDevices {
        project_generation: 0,
        revision: original.revision,
        source,
        selected: hex_project::DeviceSelectionIds::new(&[second, first]).unwrap(),
        destination,
    });
    assert!(!pending.request_complete);
    assert_eq!(pending.state.project, original.project);
    let moved = install_candidate(&service, &fixture).state;
    assert_eq!(moved.project.track(destination).unwrap().devices(), devices);
    assert_eq!(moved.revision, original.revision + 1);
    assert_eq!(run(Request::Undo).state.project, original.project);
    assert_eq!(run(Request::Redo).state.project, moved.project);

    let pending = run(Request::DropNativeDevice {
        project_generation: 0,
        revision: moved.revision + 2,
        source: NativeDeviceDropSource::Existing {
            device: first,
            class,
            type_id,
        },
        track: source,
        before: None,
        replace: None,
        control: None,
    });
    assert!(!pending.request_complete);
    assert_eq!(pending.state.project, moved.project);
    let dropped = install_candidate(&service, &fixture);
    assert!(dropped.created.is_none());
    assert_eq!(
        dropped.state.project.track(source).unwrap().devices(),
        &devices[..1]
    );
    assert_eq!(run(Request::Undo).state.project, moved.project);
}

#[test]
fn playing_removal_history_restores_tracks_only_after_confirmation() {
    let (service, fixture, _) = service();
    let run = |request| {
        service.submit(request).unwrap();
        receive(&service)
    };
    let keys = run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiTrack {
            name: "keys".into(),
        },
    )));
    let instrument = run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertInstrument {
            track: keys.state.project.tracks()[0].id(),
            state: NativeDeviceState::new(hex_lattice_contract::VST3_DEVICE_TYPE_ID, 1, vec![1])
                .unwrap(),
        },
    )));
    assert!(!instrument.request_complete);
    install_candidate(&service, &fixture);
    let added = run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "removed".into(),
        },
    )));
    let Some(Created::Track(track)) = added.created else {
        panic!("track")
    };
    let adding = run(Request::AddNativeDevice {
        track,
        class: hex_engine::NativeDeviceClass::Effect,
        type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
            "hex.limiter",
        )),
        before: None,
    });
    assert!(!adding.request_complete);
    let before = install_candidate(&service, &fixture);
    fixture.lock().unwrap().playing = true;
    let removing = run(Request::Edit(Command::from(
        hex_project::TrackCommand::RemoveTracks(vec![track]),
    )));
    assert!(!removing.request_complete);
    let removed = install_candidate(&service, &fixture);
    assert!(removed.state.project.track(track).is_none());
    let predecessor = fixture.lock().unwrap().active;
    let undo = || {
        let pending = run(Request::Undo);
        assert!(!pending.request_complete, "Undo bypassed the graph receipt");
        assert_eq!(pending.state.project, removed.state.project);
        let mut guard = fixture.lock().unwrap();
        guard.offer_deadline = Some(Instant::now() + Duration::from_secs(3));
        guard
            .candidate
            .as_ref()
            .unwrap()
            .state
            .store(REFUSED, Ordering::Release);
        drop(guard);
        let offer = receive(&service).device_insert_confirmation.unwrap();
        assert_eq!(offer.operation(), GraphEditOperation::RestoreTrack);
        offer
    };
    assert!(undo().cancel());
    let cancelled = receive(&service);
    assert_eq!(cancelled.state.revision, removed.state.revision);
    assert_eq!(cancelled.state.project, removed.state.project);
    assert!(!cancelled.state.can_redo);
    assert_eq!(fixture.lock().unwrap().active, predecessor);
    let restored = confirm_and_install(&service, &fixture, &undo());
    assert_eq!(restored.state.project, before.state.project);
    assert!(restored.state.can_redo);
    let pending = run(Request::Redo);
    assert!(!pending.request_complete);
    assert_eq!(pending.state.project, before.state.project);
    assert_eq!(
        install_candidate(&service, &fixture).state.project,
        removed.state.project
    );
}

#[test]
fn playing_removal_history_waits_for_main_effect_restoration() {
    let (service, fixture, _) = service();
    insert_utility(&service);
    let before = install_candidate(&service, &fixture);
    let device = before.state.project.main_devices()[0].id();
    fixture.lock().unwrap().playing = true;
    let apply = |request| {
        service.submit(request).unwrap();
        let pending = receive(&service);
        assert!(
            !pending.request_complete,
            "premature completion {:?}",
            pending.status
        );
        install_candidate(&service, &fixture)
    };
    let removed = apply(Request::Edit(Command::from(
        hex_project::DeviceCommand::RemoveDevice(device),
    )));
    assert!(removed.state.project.main_devices().is_empty());
    assert_eq!(apply(Request::Undo).state.project, before.state.project);
    assert_eq!(apply(Request::Redo).state.project, removed.state.project);
}

#[test]
fn recording_effect_power_and_removal_wait_for_the_bound_output() {
    use hex_project::DeviceCommand;
    let (service, fixture, _) = service();
    insert_utility(&service);
    let initial = install_candidate(&service, &fixture);
    let device = initial.state.project.main_devices()[0].id();
    {
        let mut state = fixture.lock().unwrap();
        state.playing = true;
        state.recording = true;
    }
    let stage = |command: DeviceCommand, before: &Event| {
        service.submit(Request::Edit(command.into())).unwrap();
        let pending = receive(&service);
        assert!(
            !pending.request_complete,
            "the document changed before the recording output accepted the edit"
        );
        assert_eq!(pending.state.project, before.state.project);
        assert_eq!(pending.state.revision, before.state.revision);
        let candidate = fixture.lock().unwrap().candidate.clone().unwrap();
        assert!(candidate.recording_effect_insert);
        candidate
    };
    let failed = stage(DeviceCommand::ToggleDeviceBypass { device }, &initial);
    failed.state.store(REFUSED, Ordering::Release);
    let refused = service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap();
    assert!(refused.request_complete && refused.error.is_some());
    assert_eq!(refused.state.project, initial.state.project);
    assert_eq!(refused.state.revision, initial.state.revision);
    assert!(refused.device_insert_confirmation.is_none());

    stage(
        DeviceCommand::SetDevicesBypass {
            devices: vec![device],
            bypassed: true,
        },
        &refused,
    );
    let off = install_candidate(&service, &fixture);
    assert!(off.state.project.device(device).unwrap().bypassed());
    stage(
        DeviceCommand::SetDeviceBypass {
            device,
            bypassed: false,
        },
        &off,
    );
    let on = install_candidate(&service, &fixture);
    assert_eq!(on.state.project, initial.state.project);
    stage(
        DeviceCommand::RemoveDevices {
            owner: hex_project::DeviceChainOwner::Main,
            selected: hex_project::DeviceSelectionIds::new(&[device]).unwrap(),
        },
        &on,
    );
    let removed = install_candidate(&service, &fixture);
    assert!(removed.state.project.device(device).is_none());
    assert_eq!(removed.state.revision, initial.state.revision + 3);
}

#[test]
fn playing_utility_removal_history_waits_for_each_install() {
    let (service, fixture, _) = service();
    let run = |request| {
        service.submit(request).unwrap();
        receive(&service)
    };
    let Some(Created::Track(track)) = run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "source".into(),
        },
    )))
    .created
    else {
        panic!("track")
    };
    fixture.lock().unwrap().playing = true;
    let apply = |request| {
        let pending = run(request);
        assert!(
            !pending.request_complete,
            "premature completion {:?}",
            pending.status
        );
        install_candidate(&service, &fixture)
    };
    let inserted = apply(Request::AddNativeDevice {
        track,
        class: hex_engine::NativeDeviceClass::Effect,
        type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
            "hex.utility",
        )),
        before: None,
    });
    let device = inserted.state.project.track(track).unwrap().devices()[0].id();
    assert!(apply(Request::Undo).state.project.device(device).is_none());
    assert_eq!(apply(Request::Redo).state.project, inserted.state.project);
    let removed = apply(Request::Edit(Command::from(
        hex_project::DeviceCommand::RemoveDevice(device),
    )));
    assert!(removed.state.project.device(device).is_none());
    assert_eq!(apply(Request::Undo).state.project, inserted.state.project);
    assert_eq!(apply(Request::Redo).state.project, removed.state.project);
}

#[test]
fn native_move_history_waits_for_each_exact_install_and_can_retry_after_cancel() {
    for layout in [
        NativeMoveLayout::Delay,
        NativeMoveLayout::UtilityDelay,
        NativeMoveLayout::Sine,
        NativeMoveLayout::Vector,
        NativeMoveLayout::Sampler,
    ] {
        assert_native_move_history(layout);
    }
}

enum NativeMoveLayout {
    Delay,
    UtilityDelay,
    Sine,
    Vector,
    Sampler,
}

fn assert_native_move_history(layout: NativeMoveLayout) {
    let (service, fixture, _) = service();
    let run = |request| {
        service.submit(request).unwrap();
        receive(&service)
    };
    let add_track = |name: &str| {
        let added = run(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack { name: name.into() },
        )));
        let Created::Track(track) = added.created.unwrap() else {
            panic!("track");
        };
        (track, added.state.revision)
    };
    let (source, _) = add_track("source");
    let (destination, setup_revision) = add_track("destination");
    if matches!(layout, NativeMoveLayout::UtilityDelay) {
        assert!(
            !run(Request::AddNativeDevice {
                track: destination,
                class: hex_engine::NativeDeviceClass::Effect,
                type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
                    "hex.utility"
                )),
                before: None,
            })
            .request_complete
        );
        install_candidate(&service, &fixture);
    }
    let (class, type_id) = match layout {
        NativeMoveLayout::Sine => (hex_engine::NativeDeviceClass::Instrument, "hex.test.sine"),
        NativeMoveLayout::Vector => (
            hex_engine::NativeDeviceClass::Instrument,
            "hex.instrument.operator",
        ),
        NativeMoveLayout::Sampler => (
            hex_engine::NativeDeviceClass::Instrument,
            "hex.instrument.sampler",
        ),
        NativeMoveLayout::Delay | NativeMoveLayout::UtilityDelay => {
            (hex_engine::NativeDeviceClass::Effect, "hex.delay")
        }
    };
    let files = matches!(layout, NativeMoveLayout::Sampler)
        .then(|| crate::service::sampler_export::tests::Files::new(false));
    let original = if let Some(files) = files.as_ref() {
        let loaded = run(Request::LoadFirstSampler {
            request_id: 1,
            project_generation: 0,
            revision: setup_revision,
            target: crate::service::SamplerLoadTarget::Track {
                track: source,
                slot: crate::service::SamplerLoadSlot::New(
                    hex_project::InstrumentLoadPlacement::First,
                ),
            },
            path: files.source().to_owned(),
            cancel: Arc::new(AtomicBool::new(false)),
        });
        assert!(loaded.request_complete);
        loaded.state
    } else {
        assert!(
            !run(Request::AddNativeDevice {
                track: source,
                class,
                type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(type_id)),
                before: None,
            })
            .request_complete
        );
        install_candidate(&service, &fixture).state
    };
    let moved_device = |project: &hex_project::Project, track| {
        let track = project.track(track).unwrap();
        if class == hex_engine::NativeDeviceClass::Instrument {
            track.instrument().unwrap().id()
        } else {
            track.devices().last().unwrap().id()
        }
    };
    let device = moved_device(&original.project, source);
    assert!(
        !run(Request::MoveTrackDevices {
            project_generation: 0,
            revision: original.revision,
            source,
            selected: hex_project::DeviceSelectionIds::new(&[device]).unwrap(),
            destination,
        })
        .request_complete
    );
    let moved = install_candidate(&service, &fixture).state;
    assert_eq!(moved_device(&moved.project, destination), device);

    let pending = run(Request::Undo);
    assert!(!pending.request_complete);
    assert_eq!(pending.state.project, moved.project);
    assert_eq!(pending.state.revision, moved.revision);
    {
        let fixture = fixture.lock().unwrap();
        let receipt = fixture.candidate.as_ref().unwrap();
        assert_eq!(receipt.state.swap(CANCELLED, Ordering::AcqRel), PENDING);
    }
    let cancelled = service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap();
    assert!(cancelled.request_complete);
    assert_eq!(
        cancelled.error.as_deref(),
        Some("device edit cancelled before installation")
    );
    assert_eq!(
        cancelled.device_insert_complete.unwrap().outcome,
        DeviceInsertOutcome::Cancelled
    );
    assert_eq!(cancelled.state.project, moved.project);
    assert_eq!(cancelled.state.revision, moved.revision);
    assert!(cancelled.state.can_undo);
    assert!(!cancelled.state.can_redo);

    let pending = run(Request::Undo);
    assert!(!pending.request_complete);
    assert_eq!(pending.state.project, moved.project);
    let undone = install_candidate(&service, &fixture).state;
    assert_eq!(undone.project, original.project);
    assert_eq!(undone.revision, moved.revision + 1);
    assert!(undone.can_redo);

    let pending = run(Request::Redo);
    assert!(!pending.request_complete);
    assert_eq!(pending.state.project, original.project);
    let redone = install_candidate(&service, &fixture).state;
    assert_eq!(redone.project, moved.project);
    assert_eq!(redone.revision, undone.revision + 1);
    assert!(!redone.can_redo);

    let mut compound = hex_project::Editor::new(original.project.as_ref().clone(), 4).unwrap();
    compound
        .execute_many_prepared(
            vec![
                Command::from(hex_project::DeviceCommand::MoveTrackDevices {
                    source,
                    destination,
                    selected: hex_project::DeviceSelectionIds::new(&[device]).unwrap(),
                }),
                Command::from(hex_project::TrackCommand::Gain {
                    track: destination,
                    gain: 0.5,
                }),
            ],
            |_, _| Ok::<_, hex_project::Invalid>(()),
        )
        .unwrap();
    let compound_project = compound.project().clone();
    assert!(
        move_history::stage(&mut compound, false, false)
            .unwrap()
            .is_none()
    );
    assert!(
        native_effect_history::stage(&mut compound, false)
            .unwrap()
            .is_none()
    );
    assert_eq!(compound.project(), &compound_project);
    assert!(compound.can_undo());
    assert!(!compound.can_redo());
}

#[test]
fn cancelled_resident_paste_keeps_the_clipboard_for_one_confirmed_history_step() {
    use crate::service::DeviceClipboardAction;
    use hex_project::{DeviceChainOwner, DeviceSelectionIds};

    let (service, fixture, _) = service();
    let run = |request| {
        service.submit(request).unwrap();
        receive(&service)
    };
    insert_utility(&service);
    let original = install_candidate(&service, &fixture).state;
    let owner = DeviceChainOwner::Main;
    let device = &original.project.main_devices()[0];
    let clipboard = |action| Request::DeviceClipboard {
        project_generation: 0,
        revision: original.revision,
        action,
    };
    run(clipboard(DeviceClipboardAction::Copy {
        owner,
        selected: DeviceSelectionIds::new(&[device.id()]).unwrap(),
    }));
    let paste = || {
        clipboard(DeviceClipboardAction::Paste {
            owner,
            before: None,
        })
    };
    let pending = run(paste());
    assert!(!pending.request_complete);
    assert_eq!(pending.state.project, original.project);
    {
        let mut fixture = fixture.lock().unwrap();
        fixture.offer_deadline = Some(Instant::now() + Duration::from_secs(3));
        fixture
            .candidate
            .as_ref()
            .unwrap()
            .state
            .store(REFUSED, Ordering::Release);
    }
    let offer = receive(&service).device_insert_confirmation.unwrap();
    assert!(offer.cancel());
    let cancelled = receive(&service);
    assert_eq!(
        cancelled.device_insert_complete.unwrap().outcome,
        DeviceInsertOutcome::Cancelled
    );
    assert_eq!(cancelled.state.project, original.project);
    assert_eq!(cancelled.state.revision, original.revision);

    assert!(!run(paste()).request_complete);
    let pasted = install_candidate(&service, &fixture).state;
    assert_eq!(pasted.revision, original.revision + 1);
    let [retained, duplicate] = pasted.project.main_devices() else {
        panic!("original and pasted devices");
    };
    assert_eq!(retained, device);
    assert_ne!(duplicate.id(), device.id());
    assert_eq!(duplicate.state(), device.state());
    let undone = run(Request::Undo).state;
    assert_eq!(undone.project.main_devices(), std::slice::from_ref(device));
    assert!(undone.can_redo);
    assert_eq!(run(Request::Redo).state.project, pasted.project);
}

#[test]
fn native_insert_is_saved_and_undone_only_after_its_install_receipt() {
    let (service, fixture, initial) = service();
    let pending = insert_utility(&service);
    assert_eq!(pending.state.revision, initial.state.revision);

    let files = SavedFile::new();
    let path = files.0.join("session.hex");
    service.submit(Request::SaveNew(path.clone())).unwrap();
    assert!(receive(&service).save_complete);

    let mut fixture = fixture.lock().unwrap();
    let receipt = fixture.candidate.clone().unwrap();
    let submission = receipt.submission;
    assert_ne!(
        submission.audio_revision,
        fixture.active.unwrap().audio_revision
    );
    assert_eq!(
        receipt
            .state
            .compare_exchange(PENDING, INSTALLED, Ordering::AcqRel, Ordering::Acquire),
        Ok(PENDING)
    );
    fixture.active = Some(ResidentRuntimeLoop {
        output_identity: submission.output_identity,
        audio_revision: submission.audio_revision,
        source_context: Some(submission.context),
        source_origin: ResidentSourceOrigin::CanonicalCandidate,
        section_loop: None,
    });
    drop(fixture);

    let installed = receive(&service);
    assert!(installed.request_complete && installed.state.can_undo && installed.state.unsaved);
    assert_eq!(
        installed.device_insert_complete,
        Some(DeviceInsertCompletion {
            submission,
            outcome: DeviceInsertOutcome::Installed,
        }),
    );
    assert_eq!(installed.state.revision, initial.state.revision + 1);
    assert_eq!(installed.state.project.main_devices().len(), 1);
    assert!(hex_storage::load(&path).unwrap().main_devices().is_empty());

    service.submit(Request::SaveCurrent).unwrap();
    assert!(receive(&service).save_complete);
    assert_eq!(hex_storage::load(&path).unwrap().main_devices().len(), 1);

    service.submit(Request::Undo).unwrap();
    let undone = receive(&service);
    assert!(!undone.state.can_undo && undone.state.can_redo);
    assert!(undone.state.project.main_devices().is_empty());
    service.submit(Request::Redo).unwrap();
    assert_eq!(receive(&service).state.project, installed.state.project);
}

#[test]
fn latency_refusal_ends_pending_insert_and_explains_how_to_retry() {
    let (service, fixture, initial) = service();
    insert_utility(&service);
    let candidate = fixture.lock().unwrap().candidate.clone().unwrap();
    candidate.state.store(LATENCY_CHANGED, Ordering::Release);
    let terminal = service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap();
    assert!(terminal.request_complete);
    assert_eq!(terminal.state.revision, initial.state.revision);
    assert_eq!(terminal.state.project, initial.state.project);
    assert!(!terminal.state.can_undo);
    assert_eq!(terminal.status.as_deref(), Some("device not inserted"));
    assert_eq!(
        terminal.error.as_deref(),
        Some("cannot change latency live · stop playback and retry")
    );
    assert_eq!(
        terminal.device_insert_complete.unwrap().outcome,
        DeviceInsertOutcome::Refused(hex_engine::PlaybackHandoffRejection::LatencyLayoutChanged)
    );
}

#[test]
fn refusal_and_expiry_keep_the_predecessor_and_leave_no_undo() {
    let (service, fixture, initial) = service();
    for refusal in [true, false] {
        insert_utility(&service);
        let (predecessor, candidate) = {
            let fixture = fixture.lock().unwrap();
            (fixture.active, fixture.candidate.clone().unwrap())
        };
        if refusal {
            candidate.state.store(REFUSED, Ordering::Release);
        }
        let terminal = service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap();
        assert!(terminal.request_complete && terminal.error.is_some());
        assert_eq!(
            terminal.device_insert_complete,
            Some(DeviceInsertCompletion {
                submission: candidate.submission,
                outcome: if refusal {
                    DeviceInsertOutcome::ConfirmationRequired
                } else {
                    DeviceInsertOutcome::Expired
                },
            }),
        );
        assert_eq!(terminal.state.revision, initial.state.revision);
        assert_eq!(terminal.state.project, initial.state.project);
        assert!(!terminal.state.can_undo);
        assert_eq!(fixture.lock().unwrap().active, predecessor);
        if !refusal {
            assert_eq!(
                candidate.state.compare_exchange(
                    PENDING,
                    INSTALLED,
                    Ordering::AcqRel,
                    Ordering::Acquire
                ),
                Err(EXPIRED),
            );
        }
    }
}

#[test]
fn confirmed_device_insert_commits_only_the_second_exact_receipt() {
    let (service, fixture, initial) = service();
    use crate::service::diagnostics::{DiagnosticObserver, DiagnosticStage};
    let (send, outcomes) = std::sync::mpsc::channel();
    service
        .set_diagnostic_observer(Arc::new(DiagnosticObserver::new(move |event| {
            if matches!(event.stage, DiagnosticStage::OutcomeReady { .. }) {
                send.send(event.details.clone()).unwrap();
            }
        })))
        .unwrap();
    let offer = offer_insert(&service, &fixture);
    let staged = outcomes.try_recv().unwrap();
    let offered = outcomes.try_recv().unwrap();
    for field in ["device_prepare_us=", "device_publish_us="] {
        assert!(
            staged.split_whitespace().any(|token| token
                .strip_prefix(field)
                .is_some_and(|v| v.parse::<u64>().is_ok())),
            "{field} missing from {staged}"
        );
        assert!(!offered.contains(field));
    }
    for line in [&staged, &offered] {
        assert!(
            line.contains(&format!(
                "device_revision={}",
                offer.submission().audio_revision
            )),
            "{line}"
        );
    }
    assert!(offered.contains("device_confirmation=true"));
    let files = SavedFile::new();
    let path = files.0.join("session.hex");
    service.submit(Request::SaveNew(path.clone())).unwrap();
    let saved = receive(&service);
    assert!(saved.save_complete && !saved.state.can_undo);
    assert!(hex_storage::load(&path).unwrap().main_devices().is_empty());
    assert!(offer.proceed());
    assert!(!offer.cancel());

    let deadline = Instant::now() + crate::test_wait::HANG_BOUND;
    let submission = loop {
        let mut fixture = fixture.lock().unwrap();
        let candidate = fixture.candidate.as_ref().unwrap();
        if candidate.submission != offer.submission() {
            assert!(!candidate.recording_effect_insert);
            let submission = candidate.submission;
            assert_eq!(submission.context, offer.submission().context);
            assert_eq!(
                submission.output_identity,
                offer.submission().output_identity
            );
            assert_eq!(
                candidate.state.compare_exchange(
                    PENDING,
                    INSTALLED,
                    Ordering::AcqRel,
                    Ordering::Acquire
                ),
                Ok(PENDING)
            );
            fixture.active = Some(ResidentRuntimeLoop {
                output_identity: submission.output_identity,
                audio_revision: submission.audio_revision,
                source_context: Some(submission.context),
                source_origin: ResidentSourceOrigin::CanonicalCandidate,
                section_loop: None,
            });
            break submission;
        }
        drop(fixture);
        assert!(
            Instant::now() < deadline,
            "confirmed candidate was not submitted"
        );
        thread::sleep(Duration::from_millis(1));
    };
    let committed = receive(&service);
    let terminal = outcomes.try_iter().last().unwrap();
    assert!(terminal.contains("device_outcome=Installed"), "{terminal}");
    assert!(terminal.contains(&format!("device_revision={}", submission.audio_revision)));
    assert!(!terminal.contains("device_prepare_us="));
    assert_eq!(
        committed.device_insert_complete,
        Some(DeviceInsertCompletion {
            submission,
            outcome: DeviceInsertOutcome::Installed
        }),
    );
    assert_eq!(committed.state.revision, initial.state.revision + 1);
    assert!(committed.request_complete && committed.state.can_undo);
    assert_eq!(committed.state.project.main_devices().len(), 1);
    service.submit(Request::Undo).unwrap();
    assert!(receive(&service).state.project.main_devices().is_empty());
}

#[test]
fn cancelled_or_stale_consent_leaves_audio_and_history_at_the_predecessor() {
    let (service, fixture, initial) = service();
    for stale in [false, true] {
        let offer = offer_insert(&service, &fixture);
        let predecessor = fixture.lock().unwrap().active;
        let outcome = if stale {
            fixture.lock().unwrap().offer_deadline = None;
            assert!(offer.proceed());
            DeviceInsertOutcome::Refused(hex_engine::PlaybackHandoffRejection::RuntimeFenceChanged)
        } else {
            assert!(offer.cancel());
            assert!(!offer.proceed());
            DeviceInsertOutcome::Cancelled
        };
        let terminal = service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap();
        assert_eq!(
            terminal.device_insert_complete,
            Some(DeviceInsertCompletion {
                submission: offer.submission(),
                outcome,
            })
        );
        assert!(terminal.request_complete && !terminal.state.can_undo);
        assert_eq!(terminal.state.revision, initial.state.revision);
        assert_eq!(terminal.state.project, initial.state.project);
        assert_eq!(fixture.lock().unwrap().active, predecessor);
    }
}

fn confirm_and_install(
    service: &Service,
    fixture: &Mutex<Fixture>,
    offer: &DeviceInsertConfirmation,
) -> Event {
    assert!(offer.is_pending());
    assert!(offer.proceed());
    let deadline = Instant::now() + crate::test_wait::HANG_BOUND;
    let submission = loop {
        let mut fixture = fixture.lock().unwrap();
        let candidate = fixture.candidate.as_ref().unwrap();
        if candidate.submission != offer.submission() {
            let submission = candidate.submission;
            assert_eq!(
                candidate.state.compare_exchange(
                    PENDING,
                    INSTALLED,
                    Ordering::AcqRel,
                    Ordering::Acquire
                ),
                Ok(PENDING)
            );
            fixture.active = Some(ResidentRuntimeLoop {
                output_identity: submission.output_identity,
                audio_revision: submission.audio_revision,
                source_context: Some(submission.context),
                source_origin: ResidentSourceOrigin::CanonicalCandidate,
                section_loop: None,
            });
            break submission;
        }
        drop(fixture);
        assert!(
            Instant::now() < deadline,
            "confirmed candidate was not submitted"
        );
        thread::sleep(Duration::from_millis(1));
    };
    let committed = receive(service);
    assert_eq!(
        committed.device_insert_complete,
        Some(DeviceInsertCompletion {
            submission,
            outcome: DeviceInsertOutcome::Installed,
        })
    );
    committed
}

#[test]
fn read_only_observations_do_not_cancel_pending_or_confirmed_device_insert() {
    let (service, fixture, _) = service();
    let stage_utility = || {
        let state = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Effect,
            hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
        )
        .unwrap();
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state,
                },
            )))
            .unwrap();
        let pending = receive(&service);
        assert!(!pending.request_complete);
        pending
    };
    stage_utility();
    let baseline = install_candidate(&service, &fixture).state;
    let existing_device = baseline.project.main_devices()[0].id();
    let sample_query = |revision, request_id| PluginParameterQuery {
        context: hex_engine::AudioSourceContext {
            project_generation: 0,
            editor_revision: revision,
        },
        device: existing_device,
        output_identity: 51,
        request_id,
        page_first: Some(0),
    };
    let sample_conversion = |revision, request_id| PluginParameterConversionQuery {
        context: hex_engine::AudioSourceContext {
            project_generation: 0,
            editor_revision: revision,
        },
        device: existing_device,
        output_identity: 51,
        request_id,
        source: hex_lattice_contract::ForeignProcessorBinding {
            root: 1,
            instance: 1,
            graph: 1,
            epoch: 1,
        },
        parameter: 7,
        operation: PluginParameterConversion::Format(0.5),
    };

    // Part A: Periodic VST3 parameter queries, their continuations, and other
    // read-only observations arriving while awaiting confirmation must not
    // cancel the offer.
    stage_utility();
    let refused = {
        let mut fixture = fixture.lock().unwrap();
        fixture.offer_deadline = Some(Instant::now() + Duration::from_secs(30));
        fixture.candidate.clone().unwrap()
    };
    refused.state.store(REFUSED, Ordering::Release);
    let offer = receive(&service).device_insert_confirmation.unwrap();

    let query = sample_query(baseline.revision, 1);
    service
        .submit(Request::QueryPluginParameters(query))
        .unwrap();
    let observed = receive(&service);
    assert!(observed.plugin_parameter_observation);
    assert_eq!(observed.plugin_parameters.unwrap().query, query);
    assert!(offer.is_pending());

    let async_query = sample_query(baseline.revision, 2);
    fixture.lock().unwrap().pending_parameters = Some(PluginParameterResult {
        query: async_query,
        source: None,
        total: 0,
        descriptor_signature: None,
        rows: Ok(Vec::new()),
    });
    let continued = receive(&service);
    assert!(continued.plugin_parameter_observation);
    assert_eq!(continued.plugin_parameters.unwrap().query, async_query);
    assert!(offer.is_pending());

    let conversion = sample_conversion(baseline.revision, 3);
    service
        .submit(Request::QueryPluginParameterConversion(conversion.clone()))
        .unwrap();
    let observed = receive(&service);
    assert!(observed.plugin_parameter_observation);
    assert_eq!(
        observed.plugin_parameter_conversion.unwrap().query,
        conversion
    );
    assert!(offer.is_pending());

    let async_conversion = sample_conversion(baseline.revision, 4);
    fixture.lock().unwrap().pending_conversion = Some(PluginParameterConversionResult {
        query: async_conversion.clone(),
        value: Ok(PluginParameterConvertedValue {
            normalized: 0.5,
            display: Some("0.5".into()),
        }),
    });
    let continued = receive(&service);
    assert!(continued.plugin_parameter_observation);
    assert_eq!(
        continued.plugin_parameter_conversion.unwrap().query,
        async_conversion
    );
    assert!(offer.is_pending());

    service
        .submit(Request::QueryFailedPluginAutomation { request_id: 5 })
        .unwrap();
    let automation = receive(&service);
    assert!(automation.plugin_parameter_observation);
    let completion = automation.device_automation_take_complete.unwrap();
    assert_eq!(completion.request_id, 5);
    assert_eq!(
        completion.progress,
        DeviceAutomationTakeProgress::FailedPluginUnavailable
    );
    assert_eq!(automation.state.revision, baseline.revision);
    assert!(offer.is_pending());

    let committed = confirm_and_install(&service, &fixture, &offer);
    assert_eq!(committed.state.project.main_devices().len(), 2);

    // Part B: A read-only query arriving before audio refuses for confirmation
    // must be served immediately rather than parked in device_insert_deferred
    // (which would cancel the confirmation as soon as it is offered).
    stage_utility();
    let pre_offer_query = sample_query(committed.state.revision, 6);
    service
        .submit(Request::QueryPluginParameters(pre_offer_query))
        .unwrap();
    let observed = receive(&service);
    assert!(observed.plugin_parameter_observation);
    assert_eq!(observed.plugin_parameters.unwrap().query, pre_offer_query);

    let refused = {
        let mut fixture = fixture.lock().unwrap();
        fixture.offer_deadline = Some(Instant::now() + Duration::from_secs(30));
        fixture.candidate.clone().unwrap()
    };
    refused.state.store(REFUSED, Ordering::Release);
    let offered = receive(&service);
    let offer = offered.device_insert_confirmation.unwrap();
    let committed = confirm_and_install(&service, &fixture, &offer);
    assert_eq!(committed.state.project.main_devices().len(), 3);

    // Part C: A competing mutating edit still cancels an unanswered
    // confirmation offer and then executes in FIFO order.
    stage_utility();
    let refused = {
        let mut fixture = fixture.lock().unwrap();
        fixture.offer_deadline = Some(Instant::now() + Duration::from_secs(30));
        fixture.candidate.clone().unwrap()
    };
    refused.state.store(REFUSED, Ordering::Release);
    let offer = receive(&service).device_insert_confirmation.unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "after".into(),
            },
        )))
        .unwrap();
    let cancelled = receive(&service);
    assert_eq!(
        cancelled.device_insert_complete,
        Some(DeviceInsertCompletion {
            submission: offer.submission(),
            outcome: DeviceInsertOutcome::Cancelled,
        })
    );
    assert!(!offer.is_pending());
    let added = receive(&service);
    assert!(added.request_complete);
    assert_eq!(added.state.project.tracks().len(), 1);
    assert_eq!(added.state.project.tracks()[0].name(), "after");
}

#[test]
fn undo_of_powered_off_main_and_return_vst3_routes_through_power_on_preparation() {
    let vst3 = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::VST3_DEVICE_TYPE_ID,
        1,
        vec![9],
    )
    .unwrap();

    for on_return in [false, true] {
        let (service, fixture, _) = service();
        let device = if on_return {
            service
                .submit(Request::Edit(Command::from(
                    hex_project::TrackCommand::AddReturnTrack { name: "fx".into() },
                )))
                .unwrap();
            let bus = match receive(&service).created {
                Some(Created::ReturnTrack(bus)) => bus,
                other => panic!("expected return track, got {other:?}"),
            };
            service
                .submit(Request::Edit(Command::from(
                    hex_project::DeviceCommand::InsertReturnDevice {
                        return_track: bus,
                        before: None,
                        state: vst3.clone(),
                    },
                )))
                .unwrap();
            let event = receive(&service);
            let event = if event.request_complete {
                event
            } else {
                install_candidate(&service, &fixture)
            };
            match event.created {
                Some(Created::Device(device)) => device,
                other => panic!("expected return device, got {other:?}"),
            }
        } else {
            service
                .submit(Request::Edit(Command::from(
                    hex_project::DeviceCommand::InsertMainDevice {
                        before: None,
                        state: vst3.clone(),
                    },
                )))
                .unwrap();
            let event = receive(&service);
            let event = if event.request_complete {
                event
            } else {
                install_candidate(&service, &fixture)
            };
            match event.created {
                Some(Created::Device(device)) => device,
                other => panic!("expected main device, got {other:?}"),
            }
        };

        fixture.lock().unwrap().provide_stopped_power_fence = true;

        // Power off the sole Main/Return VST3.
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::SetDeviceBypass {
                    device,
                    bypassed: true,
                },
            )))
            .unwrap();
        let off = receive(&service);
        let off = if off.request_complete {
            off
        } else {
            install_candidate(&service, &fixture)
        };
        assert!(off.error.is_none(), "{:?}", off.error);
        assert!(off.state.project.device(device).unwrap().bypassed());

        fixture.lock().unwrap().observed_power_on.clear();

        // Undo the power-off: must route through staged power-on preparation
        // with an explicit ResidentPowerOn intent, never falling through with
        // power_on: None.
        service.submit(Request::Undo).unwrap();
        let pending = receive(&service);
        assert!(
            !pending.request_complete,
            "Undo power-on must stage via DeviceInsert receipt"
        );
        let undone = install_candidate(&service, &fixture);
        assert!(undone.error.is_none(), "{:?}", undone.error);
        assert!(!undone.state.project.device(device).unwrap().bypassed());
        let power_ons = fixture.lock().unwrap().observed_power_on.clone();
        assert!(
            power_ons
                .iter()
                .flatten()
                .any(|intent| intent.device() == device.value()),
            "on_return={on_return}: Undo of powered-off VST3 must supply ResidentPowerOn, got {power_ons:?}"
        );
    }
}

#[test]
fn save_requests_defer_during_pending_device_insert_while_a_gesture_is_active() {
    use crate::device_gesture::{GestureKey, GestureRequest, GestureTarget};
    use crate::service::audio_sink::WorkerEvents;

    // Unit-level contract: all four Save* variants defer when a gesture is active,
    // and still serve immediately when no gesture is active.
    let save_requests = [
        Request::SaveCurrent,
        Request::SaveNew(std::path::PathBuf::from("new.hex")),
        Request::SaveProjectAs {
            include_bpm: false,
            path: std::path::PathBuf::from("as.hex"),
            extension_added: false,
        },
        Request::SaveCurrentWithFormatUpgrade {
            project_generation: 0,
            path: std::path::PathBuf::from("cur.hex"),
        },
    ];
    for request in &save_requests {
        assert!(
            WorkerEvents::served_during_device_insert(request, false),
            "save without active gesture must remain servable"
        );
        assert!(
            !WorkerEvents::served_during_device_insert(request, true),
            "save with active gesture must defer behind pending_device_insert"
        );
    }

    // End-to-end regression: SaveCurrent arriving while pending_device_insert is
    // pending AND a device_gesture is active must defer behind the staged edit,
    // never committing the gesture underneath it (no ProjectCommitFailed desync).
    let (service, fixture, _initial) = service();
    let utility = hex_engine::default_native_device_state(
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: utility.clone(),
            },
        )))
        .unwrap();
    let first_pending = receive(&service);
    assert!(!first_pending.request_complete);
    let inserted = install_candidate(&service, &fixture);
    let Some(Created::Device(first_device)) = inserted.created else {
        panic!("expected first utility device");
    };

    // Save once so SaveCurrent has a backing file path.
    let temp_dir = crate::test_temp::TempDir::new("hex-save-during-insert");
    let save_path = temp_dir.join("project.hex");
    service.submit(Request::SaveNew(save_path.clone())).unwrap();
    let saved_initial = receive(&service);
    assert!(saved_initial.save_complete);

    // Start an active parameter gesture on first_device (uncommitted!).
    let gain_param = hex_lattice_contract::ParameterId::from_static(1);
    let key = GestureKey {
        generation: 0,
        token: 1,
    };
    service
        .submit(Request::device_gesture(GestureRequest::Begin {
            key,
            target: GestureTarget::DeviceParameter {
                device: first_device,
                parameter: gain_param,
            },
        }))
        .unwrap();
    let began = receive(&service);
    assert!(began.gesture_ack.as_ref().is_some_and(|ack| ack.accepted));

    let edited_gain = hex_lattice_contract::ParameterValue::Float(6.0);
    service
        .submit(Request::device_gesture(GestureRequest::Change {
            key,
            sequence: 1,
            value: edited_gain,
        }))
        .unwrap();
    let changed = receive(&service);
    assert!(changed.gesture_ack.as_ref().is_some_and(|ack| ack.accepted));

    // Real Resident audio reports Unknown source_origin for in-place parameter
    // gestures (e.g. VST3 or non-graph-replacing previews), allowing a staged
    // Request::Edit to begin while device_gesture remains active.
    if let Some(active) = fixture.lock().unwrap().active.as_mut() {
        active.source_origin = ResidentSourceOrigin::Unknown;
    }

    // Stage a second device insert while the device_gesture is STILL active.
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: utility,
            },
        )))
        .unwrap();
    let pending_insert = receive(&service);
    assert!(!pending_insert.request_complete);
    assert_eq!(pending_insert.state.project.main_devices().len(), 1);

    // Trigger SaveCurrent while pending_device_insert is STILL awaiting audio!
    service.submit(Request::SaveCurrent).unwrap();
    std::thread::sleep(Duration::from_millis(30));
    assert!(
        service.events.try_recv().is_err(),
        "SaveCurrent must stay deferred while pending_device_insert and device_gesture are active"
    );

    // Now the audio callback installs the staged device insert: must commit
    // with DeviceInsertOutcome::Installed (never ProjectCommitFailed!).
    let committed = install_candidate(&service, &fixture);
    assert_eq!(
        committed
            .device_insert_complete
            .as_ref()
            .map(|completion| completion.outcome),
        Some(DeviceInsertOutcome::Installed)
    );
    assert_eq!(committed.state.project.main_devices().len(), 2);

    // Immediately after commit, the deferred SaveCurrent finalizes the active
    // gesture and saves the consistent project containing BOTH edits.
    let saved = receive(&service);
    assert!(saved.save_complete);
    assert_eq!(saved.state.project.main_devices().len(), 2);
    let loaded = hex_storage::load(&save_path).unwrap();
    assert_eq!(loaded.main_devices().len(), 2);
    let saved_gain = hex_engine::native_device_parameter(
        loaded.device(first_device).unwrap().state(),
        gain_param,
    )
    .unwrap();
    assert_eq!(saved_gain, edited_gain);
}

fn hosted_state() -> hex_lattice_contract::NativeDeviceState {
    hex_plugin_state::encode(hex_plugin_state::State {
        identity: hex_plugin_state::Identity {
            class: hex_plugin_state::ClassId::new([0x33; 16]).unwrap(),
            binary: hex_plugin_state::BinaryIdentity {
                executable_sha256: [0x44; 32],
                info_sha256: [0x55; 32],
            },
        },
        component: Some(b"vst3"),
        controller: None,
    })
    .unwrap()
}

#[test]
fn short_fragment_cleanup_keeps_hosted_range_staging() {
    use hex_project::{
        BeatTime, ClipCommand, Created, DeviceCommand, Editor, MidiCommand, TimeRange, TrackCommand,
    };
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(
            TrackCommand::AddTrack {
                name: "keys".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(
            DeviceCommand::InsertInstrument {
                track,
                state: hosted_state(),
            }
            .into(),
        )
        .unwrap();
    editor
        .execute(
            MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::ONE,
            }
            .into(),
        )
        .unwrap();
    let command = Command::from(ClipCommand::SetTimeRangeActive {
        range: TimeRange::new(vec![track], 1, 12_000).unwrap(),
        active: false,
    });
    let project = editor.project();
    let resolved = project
        .resolve_clip_edit_length(&command)
        .unwrap()
        .expect("tiny leading cut");
    for edit in [&command, &resolved] {
        assert!(matches!(
            staged_resident_operation(project, edit, false),
            Some(Operation::HostedClipRange)
        ));
    }
}

#[test]
fn hosted_membership_operation_detects_same_id_vst3_native_replacement() {
    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let hex_project::Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "track".into(),
        }))
        .unwrap()
    else {
        panic!("expected track");
    };
    let vst3 = hosted_state();
    let hex_project::Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: vst3,
        }))
        .unwrap()
    else {
        panic!("expected vst3 device");
    };
    let with_vst3 = editor.project().clone();
    let native_utility = hex_engine::default_native_device_state(
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device,
                state: native_utility,
            },
        ))
        .unwrap();
    let with_native = editor.project().clone();
    assert_eq!(
        hosted_membership_operation(&with_vst3, &with_native),
        Some(GraphEditOperation::RemoveDevice)
    );
    assert_eq!(
        hosted_membership_operation(&with_native, &with_vst3),
        Some(GraphEditOperation::InsertDevice)
    );
}

#[test]
fn verified_streaming_with_vst3_supports_edit_compare_gesture_and_replacement_undo_redo() {
    #[derive(Debug)]
    struct InstalledReceipt(ResidentGraphSubmission);
    impl DeviceInsertAudioReceipt for InstalledReceipt {
        fn submission(&self) -> ResidentGraphSubmission {
            self.0
        }
        fn state(&self) -> DeviceInsertAudioState {
            DeviceInsertAudioState::Installed
        }
        fn cancel(&self) -> bool {
            false
        }
    }

    struct VerifiedVst3Sink {
        next_revision: u64,
        prepare_verified_calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl WorkerAudioSink for VerifiedVst3Sink {
        fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
            Ok(48_000)
        }
        fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {}
        fn poll(&mut self) {}
        fn close(&mut self) {}
        fn resident_publication_enabled(&self) -> bool {
            true
        }
        fn publish_resident(
            &mut self,
            _request: crate::service::ResidentPublicationRequest<'_>,
            _admit: &mut dyn FnMut(
                &[hex_engine::native_device_resources::DeviceResourceAdmission<'_>],
            ) -> Result<(), String>,
        ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
            self.next_revision += 1;
            Ok(ResidentPublicationAcceptance::Submitted {
                output_identity: 1,
                audio_revision: self.next_revision,
            })
        }
        fn confirms_verified_device_inserts(&self) -> bool {
            true
        }
        fn begin_verified_graph_edit(
            &mut self,
            attempt: VerifiedGraphEditAttempt,
        ) -> Result<(), String> {
            self.next_revision += 1;
            let submission = ResidentGraphSubmission {
                output_identity: 1,
                audio_revision: self.next_revision,
                context: attempt.source().context(),
            };
            attempt.submitted(Box::new(InstalledReceipt(submission)));
            Ok(())
        }
        fn prepare_verified_effects(
            &mut self,
            _input: ResidentEffectPreparation<'_>,
            _attempt: Option<&VerifiedGraphEditAttempt>,
            prepare: &mut dyn FnMut(
                &hex_engine::AudioCandidateEffects<'_, '_>,
            ) -> Result<PreparedRevision, hex_engine::Invalid>,
        ) -> Result<PreparedRevision, String> {
            self.prepare_verified_calls.fetch_add(1, Ordering::AcqRel);
            hex_engine::AudioCandidateEffects::with_test_foreign_effect_program(
                hex_engine::ProcessorChainOwner::Main,
                u64::MAX,
                hex_lattice_contract::ForeignProcessorBinding {
                    root: 1,
                    instance: 1,
                    graph: 1,
                    epoch: 1,
                },
                std::num::NonZeroU64::new(1).unwrap(),
                0,
                prepare,
            )
            .map_err(|error| error.to_string())
        }
    }

    let prepare_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
    let service = Service::with_audio_sink_and_native_reservation(
        32,
        1_000_000,
        None,
        Box::new(VerifiedVst3Sink {
            next_revision: 0,
            prepare_verified_calls: Arc::clone(&prepare_calls),
        }),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: retained,
                max_construction_peak_bytes: retained
                    + hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
            },
            max_scan_frames: 1024,
        },
    )
    .unwrap();
    let _ = receive(&service);

    // Switch to VerifiedStreaming mode.
    service
        .submit(Request::NewWithAudioMode {
            reservation: Some(crate::SourcePlanReservation {
                reader: hex_media::VerifiedWavReaderLimits {
                    reader: hex_media::WavReaderLimits {
                        max_file_bytes: 64 * 1024 * 1024,
                        max_source_frames: 8_000_000,
                        max_header_count: 32,
                        max_window_frames: 4096,
                    },
                    max_manifest_bytes: 1024 * 1024,
                },
                max_retained_sources: 64,
                max_path_bytes: 1024 * 1024,
                max_manifest_bytes: 4 * 1024 * 1024,
            }),
            mode: DocumentAudioMode::VerifiedStreaming,
        })
        .unwrap();
    let mode_event = receive(&service);
    assert_eq!(
        mode_event
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .audio_mode(),
        DocumentAudioMode::VerifiedStreaming
    );
    let project_generation = mode_event
        .state
        .canonical_audio_source
        .as_ref()
        .unwrap()
        .context()
        .project_generation;

    let run = |request: Request| -> Event {
        service.submit(request).unwrap();
        let mut last = receive(&service);
        while !last.request_complete {
            last = receive(&service);
        }
        assert!(last.error.is_none(), "unexpected error: {:?}", last.error);
        last
    };

    let added = run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "vst3 track".into(),
        },
    )));
    let track = added.state.project.tracks()[0].id();
    let vst3_state = hex_plugin_state::encode(hex_plugin_state::State {
        identity: hex_plugin_state::Identity {
            class: hex_plugin_state::ClassId::new([0x33; 16]).unwrap(),
            binary: hex_plugin_state::BinaryIdentity {
                executable_sha256: [0x44; 32],
                info_sha256: [0x55; 32],
            },
        },
        component: Some(b"vst3"),
        controller: None,
    })
    .unwrap();
    let inserted_vst3 = run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: vst3_state,
        },
    )));
    let vst3_device = inserted_vst3.state.project.track(track).unwrap().devices()[0].id();
    let inserted_native = run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state(
                hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
            )
            .unwrap(),
        },
    )));
    let native_device = inserted_native
        .state
        .project
        .track(track)
        .unwrap()
        .devices()[1]
        .id();
    assert!(prepare_calls.load(Ordering::Acquire) > 0);

    // 1. Request::Edit paths (bypass, track gain, mute, add track) succeed in VerifiedStreaming + VST3.
    let bypassed = run(Request::Edit(Command::from(
        hex_project::DeviceCommand::ToggleDeviceBypass {
            device: vst3_device,
        },
    )));
    assert!(
        bypassed
            .state
            .project
            .device(vst3_device)
            .unwrap()
            .bypassed()
    );
    let unbypassed = run(Request::Edit(Command::from(
        hex_project::DeviceCommand::SetDeviceBypass {
            device: vst3_device,
            bypassed: false,
        },
    )));
    assert!(
        !unbypassed
            .state
            .project
            .device(vst3_device)
            .unwrap()
            .bypassed()
    );
    let gained = run(Request::Edit(Command::from(
        hex_project::TrackCommand::Gain { track, gain: 0.75 },
    )));
    assert!((gained.state.project.track(track).unwrap().gain() - 0.75).abs() < 1e-6);
    let muted = run(Request::Edit(Command::from(
        hex_project::TrackCommand::ToggleMute(track),
    )));
    assert!(muted.state.project.track(track).unwrap().muted());
    let extra = run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "second".into(),
        },
    )));
    assert_eq!(extra.state.project.tracks().len(), 2);

    // 2. Request::DeviceGesture (native device parameter + track gain + barrier finalize) succeeds.
    let gain_param = hex_lattice_contract::ParameterId::from_static(1);
    let edited_gain = hex_lattice_contract::ParameterValue::Float(6.0);
    let key = crate::device_gesture::GestureKey {
        generation: project_generation,
        token: 1,
    };
    let begin = run(Request::device_gesture(
        crate::device_gesture::GestureRequest::Begin {
            key,
            target: crate::device_gesture::GestureTarget::DeviceParameter {
                device: native_device,
                parameter: gain_param,
            },
        },
    ));
    assert!(begin.gesture_ack.as_ref().unwrap().accepted);
    let change = run(Request::device_gesture(
        crate::device_gesture::GestureRequest::Change {
            key,
            sequence: 1,
            value: edited_gain,
        },
    ));
    assert!(
        change.gesture_ack.as_ref().unwrap().accepted,
        "{:?}",
        change.gesture_ack
    );
    let commit = run(Request::device_gesture(
        crate::device_gesture::GestureRequest::Commit {
            key,
            sequence: 2,
            value: edited_gain,
            manual_edit: false,
        },
    ));
    assert!(commit.gesture_ack.as_ref().unwrap().accepted);
    assert_eq!(
        hex_engine::native_device_parameter(
            commit.state.project.device(native_device).unwrap().state(),
            gain_param,
        )
        .unwrap(),
        edited_gain
    );

    // Also exercise gesture rebase (ToggleMute) + finalization barrier (Undo -> finish_verified).
    let key2 = crate::device_gesture::GestureKey {
        generation: project_generation,
        token: 2,
    };
    let _ = run(Request::device_gesture(
        crate::device_gesture::GestureRequest::Begin {
            key: key2,
            target: crate::device_gesture::GestureTarget::TrackGain { track },
        },
    ));
    let _ = run(Request::device_gesture(
        crate::device_gesture::GestureRequest::Change {
            key: key2,
            sequence: 1,
            value: hex_lattice_contract::ParameterValue::Float(0.5),
        },
    ));
    let rebased = run(Request::Edit(Command::from(
        hex_project::TrackCommand::ToggleMute(track),
    )));
    assert!(rebased.active_device_gesture.is_some());
    let undone_gesture = run(Request::Undo);
    assert!(undone_gesture.active_device_gesture.is_none());
    let finalized = run(Request::Redo);
    assert!((finalized.state.project.track(track).unwrap().gain() - 0.5).abs() < 1e-6);

    // 3. Request::CompareDevice (Switch to B, edit B, audible Switch back to A) succeeds.
    let copied_ab = run(Request::CompareDevice {
        owner: crate::service::preset::Owner {
            project_generation,
            revision: finalized.state.revision,
            device: native_device,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id: hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
        },
        expected: hex_project::DeviceVariant::A,
        action: hex_project::DeviceComparisonAction::Switch,
    });
    assert_eq!(copied_ab.error, None);
    let patched_for_ab = run(Request::SetDeviceParameter {
        device: native_device,
        parameter: gain_param,
        value: hex_lattice_contract::ParameterValue::Float(12.0),
    });
    let switched_ab = run(Request::CompareDevice {
        owner: crate::service::preset::Owner {
            project_generation,
            revision: patched_for_ab.state.revision,
            device: native_device,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id: hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
        },
        expected: hex_project::DeviceVariant::B,
        action: hex_project::DeviceComparisonAction::Switch,
    });
    assert_eq!(
        hex_engine::native_device_parameter(
            switched_ab
                .state
                .project
                .device(native_device)
                .unwrap()
                .state(),
            gain_param,
        )
        .unwrap(),
        edited_gain
    );

    // 4. Ordinary Undo/Redo in VerifiedStreaming + VST3 succeeds.
    let undone_ab = run(Request::Undo);
    assert_eq!(
        hex_engine::native_device_parameter(
            undone_ab
                .state
                .project
                .device(native_device)
                .unwrap()
                .state(),
            gain_param,
        )
        .unwrap(),
        hex_lattice_contract::ParameterValue::Float(12.0)
    );
    let redone_ab = run(Request::Redo);
    assert_eq!(
        hex_engine::native_device_parameter(
            redone_ab
                .state
                .project
                .device(native_device)
                .unwrap()
                .state(),
            gain_param,
        )
        .unwrap(),
        edited_gain
    );

    // 5. Replacing the VST3 effect with a native effect via ReplaceNativeDevice (same DeviceId)
    //    and pressing Undo/Redo succeeds in VerifiedStreaming mode!
    let replaced = run(Request::ReplaceNativeDevice {
        device: vst3_device,
        class: hex_engine::NativeDeviceClass::Effect,
        type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
            "hex.utility",
        )),
    });
    assert_eq!(
        replaced
            .state
            .project
            .device(vst3_device)
            .unwrap()
            .state()
            .type_id(),
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility")
    );
    let undone_replace = run(Request::Undo);
    assert_eq!(
        undone_replace
            .state
            .project
            .device(vst3_device)
            .unwrap()
            .state()
            .type_id(),
        hex_lattice_contract::DeviceTypeId::from_static("hex.vst3")
    );
    let redone_replace = run(Request::Redo);
    assert_eq!(
        redone_replace
            .state
            .project
            .device(vst3_device)
            .unwrap()
            .state()
            .type_id(),
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility")
    );
}

#[test]
fn resident_track_switches_wait_for_the_prior_audio_publication_in_fifo_order() {
    let (service, fixture, _) = service();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack { name: "mix".into() },
        )))
        .unwrap();
    let added = receive(&service);
    let track = added.state.project.tracks()[0].id();
    let (observed, polls) = std::sync::mpsc::sync_channel(1);
    let previous = {
        let mut audio = fixture.lock().unwrap();
        audio.pending_publication = true;
        audio.pending_observed = Some(observed);
        audio.active.unwrap()
    };
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleSolo {
                track,
                exclusive: true,
            },
        )))
        .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleMute(track),
        )))
        .unwrap();
    // The audio owner keeps the predecessor pending through admission and a
    // subsequent poll. Only the test releases it, independent of callback cadence.
    let waiting = (0..2).all(|_| polls.recv_timeout(Duration::from_millis(200)).is_ok());
    let early_terminal = service.try_event();
    let early_display = service.try_track_switch_view();
    let mut audio = fixture.lock().unwrap();
    let before_release = audio.active;
    audio.pending_publication = false;
    drop(audio);
    assert!(
        waiting && early_terminal.is_err() && early_display.is_err(),
        "switches must stay queued until the pending audio publication is installed"
    );
    assert_eq!(before_release, Some(previous));
    let solo = receive(&service);
    let mute = receive(&service);
    assert_eq!(solo.state.revision, added.state.revision + 1);
    assert_eq!(mute.state.revision, solo.state.revision + 1);
    let first = solo.state.project.track(track).unwrap();
    let second = mute.state.project.track(track).unwrap();
    assert!(first.soloed() && !first.muted());
    assert!(second.soloed() && second.muted());
    let applied = fixture.lock().unwrap().active.unwrap();
    assert_eq!(applied.audio_revision, previous.audio_revision + 2);
    assert_eq!(
        applied.source_context.unwrap().editor_revision,
        mute.state.revision
    );
}

#[test]
fn resident_device_graph_edits_and_history_defer_while_publication_is_pending() {
    use crate::service::worker::defers_behind_resident_publication;
    use hex_lattice_contract::DeviceTypeId;
    use hex_project::{DeviceChainOwner, DeviceSelectionIds};

    let utility = DeviceTypeId::from_static("hex.utility");
    let utility_state = hex_engine::default_native_device_state(utility).unwrap();

    // End-to-end: AddNativeDevice, InsertMainDevice, and Undo wait while
    // readiness is Pending instead of failing with "playback publication already pending".
    let (service, fixture, _) = service();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "track".into(),
            },
        )))
        .unwrap();
    let added = receive(&service);
    let track_id = added.state.project.tracks()[0].id();

    fixture.lock().unwrap().pending_publication = true;
    service
        .submit(Request::AddNativeDevice {
            track: track_id,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id: Box::new(utility),
            before: None,
        })
        .unwrap();
    std::thread::sleep(Duration::from_millis(15));
    assert!(
        service.events.try_recv().is_err(),
        "AddNativeDevice must defer while resident publication is Pending"
    );
    fixture.lock().unwrap().pending_publication = false;
    let pending = receive(&service);
    assert!(pending.error.is_none(), "{:?}", pending.error);
    assert!(!pending.request_complete);
    let installed = install_candidate(&service, &fixture);
    assert_eq!(
        installed
            .state
            .project
            .track(track_id)
            .unwrap()
            .devices()
            .len(),
        1
    );
    let device = installed.state.project.track(track_id).unwrap().devices()[0].id();
    let selected = DeviceSelectionIds::new(&[device]).unwrap();

    // Predicate covers all staged resident device-graph requests and Undo/Redo.
    for deferred in [
        Request::AddNativeDevice {
            track: track_id,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id: Box::new(utility),
            before: None,
        },
        Request::InsertEffectBusDevice {
            project_generation: 0,
            revision: 0,
            destination: crate::service::EffectBusDestination::Main,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id: utility,
            before: None,
            control: None,
        },
        Request::InsertBrowserInstrumentTrack {
            project_generation: 0,
            revision: 0,
            class: hex_engine::NativeDeviceClass::Instrument,
            type_id: DeviceTypeId::from_static("hex.test.sine"),
            new_track_gain: None,
            control: None,
        },
        Request::ReplaceNativeDevice {
            device,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id: Box::new(utility),
        },
        Request::MoveTrackDevices {
            project_generation: 0,
            revision: 0,
            source: track_id,
            selected: selected.clone(),
            destination: track_id,
        },
        Request::ReorderDevices {
            project_generation: 0,
            revision: 0,
            owner: DeviceChainOwner::Track(track_id),
            selected: selected.clone(),
            before: None,
        },
        Request::DeviceClipboard {
            project_generation: 0,
            revision: 0,
            action: DeviceClipboardAction::Cut {
                owner: DeviceChainOwner::Track(track_id),
                selected: selected.clone(),
            },
        },
        Request::DeviceClipboard {
            project_generation: 0,
            revision: 0,
            action: DeviceClipboardAction::Paste {
                owner: DeviceChainOwner::Main,
                before: None,
            },
        },
        Request::DeviceClipboard {
            project_generation: 0,
            revision: 0,
            action: DeviceClipboardAction::Duplicate {
                source: DeviceChainOwner::Track(track_id),
                selected: selected.clone(),
                destination: DeviceChainOwner::Main,
                before: None,
            },
        },
        Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: utility_state.clone(),
            },
        )),
        Request::Edit(Command::from(hex_project::DeviceCommand::RemoveDevice(
            device,
        ))),
        Request::Undo,
        Request::Redo,
        Request::RestorePlayback { generation: 1 },
        Request::RepublishPausedPlayback,
    ] {
        assert!(
            defers_behind_resident_publication(&deferred),
            "expected request to defer behind pending resident publication: {deferred:?}"
        );
    }
    assert!(!defers_behind_resident_publication(
        &Request::DeviceClipboard {
            project_generation: 0,
            revision: 0,
            action: DeviceClipboardAction::Copy {
                owner: DeviceChainOwner::Track(track_id),
                selected,
            },
        }
    ));

    // Staged Edit (InsertMainDevice) also defers while Pending and commits once Applied.
    fixture.lock().unwrap().pending_publication = true;
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: utility_state,
            },
        )))
        .unwrap();
    std::thread::sleep(Duration::from_millis(15));
    assert!(
        service.events.try_recv().is_err(),
        "InsertMainDevice must defer while resident publication is Pending"
    );
    fixture.lock().unwrap().pending_publication = false;
    let pending_main = receive(&service);
    assert!(pending_main.error.is_none(), "{:?}", pending_main.error);
    assert!(!pending_main.request_complete);
    let installed_main = install_candidate(&service, &fixture);
    assert_eq!(installed_main.state.project.main_devices().len(), 1);

    // Undo also defers cleanly while Pending instead of failing.
    fixture.lock().unwrap().pending_publication = true;
    service.submit(Request::Undo).unwrap();
    std::thread::sleep(Duration::from_millis(15));
    assert!(
        service.events.try_recv().is_err(),
        "Undo must defer while resident publication is Pending"
    );
    fixture.lock().unwrap().pending_publication = false;
    let undone = receive(&service);
    assert!(undone.error.is_none(), "{:?}", undone.error);
    assert!(undone.state.project.main_devices().is_empty());
}

#[test]
fn resident_no_output_allows_native_inserts_and_main_vst3_bypass_offline() {
    use hex_lattice_contract::DeviceTypeId;

    let (service, fixture, _) = service();
    fixture.lock().unwrap().no_output = true;
    fixture.lock().unwrap().active = None;

    let utility = DeviceTypeId::from_static("hex.utility");
    let utility_state = hex_engine::default_native_device_state(utility).unwrap();
    let sine = DeviceTypeId::from_static("hex.test.sine");
    let sine_state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        sine,
    )
    .unwrap();
    let vst3_state = hex_plugin_state::encode(hex_plugin_state::State {
        identity: hex_plugin_state::Identity {
            class: hex_plugin_state::ClassId::new([0x66; 16]).unwrap(),
            binary: hex_plugin_state::BinaryIdentity {
                executable_sha256: [0x77; 32],
                info_sha256: [0x88; 32],
            },
        },
        component: Some(b"main vst3"),
        controller: None,
    })
    .unwrap();

    // End-to-end offline inserts + sole Main VST3 bypass under NoOutput.
    let run_offline = |request: Request| -> Event {
        service.submit(request).unwrap();
        let event = receive(&service);
        assert!(
            event.request_complete,
            "NoOutput edit must commit synchronously offline"
        );
        assert!(
            event.error.is_none(),
            "unexpected NoOutput error: {:?}",
            event.error
        );
        event
    };

    let e = run_offline(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "audio".into(),
        },
    )));
    let track = e.state.project.tracks()[0].id();
    let e = run_offline(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiTrack {
            name: "midi".into(),
        },
    )));
    let midi = e.state.project.tracks()[1].id();
    let e = run_offline(Request::Edit(Command::from(
        hex_project::TrackCommand::AddReturnTrack {
            name: "return".into(),
        },
    )));
    let bus = e.state.project.return_tracks()[0].id();

    // Direct predicate checks under NoOutput.
    {
        let mut sink = Arc::clone(&fixture);
        for command in [
            Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: utility_state.clone(),
            }),
            Command::from(hex_project::DeviceCommand::InsertInstrument {
                track: midi,
                state: sine_state.clone(),
            }),
            Command::from(hex_project::DeviceCommand::LoadInstrument {
                track: midi,
                replacing: None,
                state: sine_state.clone(),
                device_name: "sine".into(),
            }),
            Command::from(hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: utility_state.clone(),
            }),
            Command::from(hex_project::DeviceCommand::InsertReturnDevice {
                return_track: bus,
                before: None,
                state: utility_state.clone(),
            }),
            Command::from(hex_project::TrackCommand::InsertDefaultTrackWithDevice {
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Effect,
                state: utility_state.clone(),
                device_name: "utility".into(),
            }),
        ] {
            assert!(
                !should_stage_resident_graph_edit(&e.state.project, &command, &mut sink),
                "NoOutput must not stage {command:?}"
            );
        }
    }

    let e = run_offline(Request::AddNativeDevice {
        track,
        class: hex_engine::NativeDeviceClass::Effect,
        type_id: Box::new(utility),
        before: None,
    });
    assert_eq!(e.state.project.track(track).unwrap().devices().len(), 1);

    let e = run_offline(Request::LoadTrackCatalogDevice {
        project_generation: 0,
        revision: e.state.revision,
        track,
        class: hex_engine::NativeDeviceClass::Effect,
        type_id: utility,
        placement: crate::service::TrackCatalogPlacement::Insert { before: None },
        control: Arc::new(PluginEffectControl::default()),
    });
    assert_eq!(e.state.project.track(track).unwrap().devices().len(), 2);

    let e = run_offline(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertInstrument {
            track: midi,
            state: sine_state,
        },
    )));
    assert!(e.state.project.track(midi).unwrap().instrument().is_some());

    let e = run_offline(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertReturnDevice {
            return_track: bus,
            before: None,
            state: utility_state.clone(),
        },
    )));
    assert_eq!(e.state.project.return_tracks()[0].devices().len(), 1);

    // Insert sole enabled Main VST3 offline, then toggle its bypass offline
    // (must NOT fail with "running power off is unavailable for this source").
    let e = run_offline(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertMainDevice {
            before: None,
            state: vst3_state,
        },
    )));
    let main_vst3 = e.state.project.main_devices()[0].id();
    assert!(!e.state.project.device(main_vst3).unwrap().bypassed());
    assert!(!stages_main_power_off(
        &e.state.project,
        &Command::from(hex_project::DeviceCommand::ToggleDeviceBypass { device: main_vst3 }),
        &mut Arc::clone(&fixture),
    ));
    let bypassed = run_offline(Request::Edit(Command::from(
        hex_project::DeviceCommand::ToggleDeviceBypass { device: main_vst3 },
    )));
    assert!(bypassed.state.project.device(main_vst3).unwrap().bypassed());

    // InsertEffectBusDevice on Main also succeeds offline under NoOutput.
    let e = run_offline(Request::InsertEffectBusDevice {
        project_generation: 0,
        revision: bypassed.state.revision,
        destination: crate::service::EffectBusDestination::Main,
        class: hex_engine::NativeDeviceClass::Effect,
        type_id: utility,
        before: None,
        control: None,
    });
    assert_eq!(e.state.project.main_devices().len(), 2);
}

#[test]
fn vst3_arrangement_workflow_covers_seamless_consent_cancel_undo_save_reopen_and_bounce() {
    use hex_project::BeatTime;

    let (service, fixture, _initial) = service();
    let inst_state = hex_plugin_state::encode(hex_plugin_state::State {
        identity: hex_plugin_state::Identity {
            class: hex_plugin_state::ClassId::new([0x11; 16]).unwrap(),
            binary: hex_plugin_state::BinaryIdentity {
                executable_sha256: [0x22; 32],
                info_sha256: [0x33; 32],
            },
        },
        component: Some(b"keys-component-v1"),
        controller: Some(b"keys-controller-v1"),
    })
    .unwrap();
    let fx_state = hex_plugin_state::encode(hex_plugin_state::State {
        identity: hex_plugin_state::Identity {
            class: hex_plugin_state::ClassId::new([0x44; 16]).unwrap(),
            binary: hex_plugin_state::BinaryIdentity {
                executable_sha256: [0x55; 32],
                info_sha256: [0x66; 32],
            },
        },
        component: Some(b"effect-component-v1"),
        controller: Some(b"effect-controller-v1"),
    })
    .unwrap();

    // 1. Create MIDI track + clip + note in the Arrangement.
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "vst3-keys".into(),
            },
        )))
        .unwrap();
    let added = receive(&service);
    let track = added.state.project.tracks()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            },
        )))
        .unwrap();
    let clip_evt = receive(&service);
    let clip = clip_evt.state.project.track(track).unwrap().midi_clips()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(2).unwrap(),
                pitch: 60,
                channel: 0,
                velocity: 100,
            },
        )))
        .unwrap();
    let note_evt = receive(&service);
    assert!(note_evt.request_complete && note_evt.error.is_none());

    // 2. Seamless VST3 instrument insert: waits for exact install receipt before committing.
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: inst_state.clone(),
            },
        )))
        .unwrap();
    let inst_pending = receive(&service);
    assert!(!inst_pending.request_complete);
    assert!(
        inst_pending
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .is_none()
    );
    let inst_submission = {
        let mut guard = fixture.lock().unwrap();
        let candidate = guard.candidate.as_ref().unwrap();
        let submission = candidate.submission;
        assert_eq!(
            candidate.state.compare_exchange(
                PENDING,
                INSTALLED,
                Ordering::AcqRel,
                Ordering::Acquire
            ),
            Ok(PENDING)
        );
        guard.active = Some(ResidentRuntimeLoop {
            output_identity: submission.output_identity,
            audio_revision: submission.audio_revision,
            source_context: Some(submission.context),
            source_origin: ResidentSourceOrigin::CanonicalCandidate,
            section_loop: None,
        });
        submission
    };
    let inst_done = receive(&service);
    assert_eq!(
        inst_done.device_insert_complete,
        Some(DeviceInsertCompletion {
            submission: inst_submission,
            outcome: DeviceInsertOutcome::Installed,
        })
    );
    assert!(
        inst_done
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .is_some()
    );
    let before_fx_revision = inst_done.state.revision;
    let before_fx_active = fixture.lock().unwrap().active;

    // 3. Confirmation-required VST3 effect insert on same track -> Cancel preserves predecessor.
    let offer_fx = |service: &Service, fixture: &Mutex<Fixture>| -> DeviceInsertConfirmation {
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: fx_state.clone(),
                },
            )))
            .unwrap();
        let pending = receive(service);
        assert!(!pending.request_complete);
        let refused = {
            let mut guard = fixture.lock().unwrap();
            guard.offer_deadline = Some(Instant::now() + Duration::from_secs(30));
            guard.candidate.clone().unwrap()
        };
        refused.state.store(REFUSED, Ordering::Release);
        let offered = receive(service);
        assert!(!offered.request_complete);
        assert!(offered.device_insert_complete.is_none());
        let offer = offered
            .device_insert_confirmation
            .expect("expected confirmation offer for interrupting VST3 effect insert");
        assert_eq!(offer.submission(), refused.submission);
        offer
    };

    let cancel_offer = offer_fx(&service, &fixture);
    // While pending consent, saving persists only the already-installed instrument (no active unconfirmed FX).
    let files = SavedFile::new();
    let pending_path = files.0.join("pending.hex");
    service
        .submit(Request::SaveNew(pending_path.clone()))
        .unwrap();
    let pending_save = receive(&service);
    assert!(pending_save.save_complete);
    let pending_loaded = hex_storage::load(&pending_path).unwrap();
    assert!(pending_loaded.track(track).unwrap().instrument().is_some());
    assert!(pending_loaded.track(track).unwrap().devices().is_empty());

    assert!(cancel_offer.cancel());
    let cancelled = receive(&service);
    assert_eq!(
        cancelled.device_insert_complete,
        Some(DeviceInsertCompletion {
            submission: cancel_offer.submission(),
            outcome: DeviceInsertOutcome::Cancelled,
        })
    );
    assert_eq!(cancelled.state.revision, before_fx_revision);
    assert!(
        cancelled
            .state
            .project
            .track(track)
            .unwrap()
            .devices()
            .is_empty()
    );
    assert_eq!(fixture.lock().unwrap().active, before_fx_active);

    // 4. Confirmation-required VST3 effect insert -> Proceed installs exact graph and commits once.
    let proceed_offer = offer_fx(&service, &fixture);
    let installed_fx = confirm_and_install(&service, &fixture, &proceed_offer);
    assert!(installed_fx.request_complete && installed_fx.state.can_undo);
    let live_track = installed_fx.state.project.track(track).unwrap();
    assert_eq!(live_track.instrument().unwrap().state(), &inst_state);
    assert_eq!(live_track.devices().len(), 1);
    assert_eq!(live_track.devices()[0].state(), &fx_state);
    let live_active_after_fx = fixture.lock().unwrap().active;

    // 5. Save/reopen round-trip preserves exact VST3 instrument + effect states; Undo/Redo matches.
    let saved_path = files.0.join("arrangement-vst3.hex");
    service
        .submit(Request::SaveNew(saved_path.clone()))
        .unwrap();
    let saved = receive(&service);
    assert!(saved.save_complete && saved.error.is_none());
    let reopened = hex_storage::load(&saved_path).unwrap();
    let reopened_track = reopened.track(track).unwrap();
    assert_eq!(reopened_track.instrument().unwrap().state(), &inst_state);
    assert_eq!(reopened_track.devices().len(), 1);
    assert_eq!(reopened_track.devices()[0].state(), &fx_state);

    // 6. Selected-range stereo bounce from the reopened snapshot produces audible stereo PCM
    //    without mutating or stealing the live service graph or active output loop.
    struct IndependentForeignBounce {
        frames: usize,
        finished: bool,
    }
    impl hex_export::ForeignBounceRenderer for IndependentForeignBounce {
        fn max_block_frames(&self) -> usize {
            16
        }
        fn render_block(
            &mut self,
            _playback: &mut hex_engine::SessionPlayback,
            output: &mut [hex_engine::Frame],
            _pages: Option<&mut dyn hex_engine::MediaPages>,
            _control: &hex_export::ExportControl,
        ) -> Result<(), hex_export::ExportError> {
            for frame in output {
                self.frames += 1;
                *frame = [0.25, -0.25];
            }
            Ok(())
        }
        fn finish(
            &mut self,
            _control: &hex_export::ExportControl,
        ) -> Result<(), hex_export::ExportError> {
            self.finished = true;
            Ok(())
        }
    }
    let bounce_inst_id = reopened_track.instrument().unwrap().id().value();
    let bounce_fx_id = reopened_track.devices()[0].id().value();
    let bounce_owner = crate::service::PluginEffectDestination::Track(track).owner();
    let bounce_devices = [
        (
            bounce_owner,
            bounce_inst_id,
            true,
            hex_lattice_contract::VST3_DEVICE_TYPE_ID,
            hex_lattice_contract::ForeignProcessorBinding {
                root: 2,
                instance: bounce_inst_id,
                graph: 1,
                epoch: 1,
            },
        ),
        (
            bounce_owner,
            bounce_fx_id,
            false,
            hex_lattice_contract::VST3_DEVICE_TYPE_ID,
            hex_lattice_contract::ForeignProcessorBinding {
                root: 2,
                instance: bounce_fx_id,
                graph: 1,
                epoch: 1,
            },
        ),
    ];
    let bounce_revision = Arc::new(
        hex_engine::AudioCandidateEffects::with_test_foreign_devices(
            &bounce_devices,
            std::num::NonZeroU64::new(1).unwrap(),
            0,
            |effects| {
                effects.prepare_semantic_revision(
                    &reopened,
                    &std::collections::BTreeMap::new(),
                    Arc::new(hex_devices::SineTable::new()),
                    None,
                    &hex_engine::audio_transform::AudioTransformPreparation::default(),
                )
            },
        )
        .unwrap(),
    );
    let bounce_wav = files.0.join("selected-range.wav");
    let mut bounce_renderer = IndependentForeignBounce {
        frames: 0,
        finished: false,
    };
    let report = hex_export::render_linear_main_with_foreign(
        hex_export::ForeignLinearExportSpec {
            path: &bounce_wav,
            revision: bounce_revision,
            resources: None,
            start: 0,
            frames: 32,
            format: hex_export::ExportFormat::Float32,
            control: &hex_export::ExportControl::default(),
            publication: &hex_export::Publication::CreateNew,
        },
        None,
        &mut bounce_renderer,
    )
    .unwrap();
    assert!(bounce_renderer.finished);
    assert_eq!(report.frames, 32);
    let wav_bytes = std::fs::read(&bounce_wav).unwrap();
    let rendered_frames: Vec<[f32; 2]> = wav_bytes[hex_export::FLOAT32_WAV_HEADER_BYTES as usize..]
        .chunks_exact(8)
        .map(|chunk| {
            [
                f32::from_le_bytes(chunk[0..4].try_into().unwrap()),
                f32::from_le_bytes(chunk[4..8].try_into().unwrap()),
            ]
        })
        .collect();
    assert_eq!(rendered_frames, vec![[0.25, -0.25]; 32]);
    // Live service graph and active output remain completely intact after offline bounce.
    assert_eq!(fixture.lock().unwrap().active, live_active_after_fx);

    // Undo/Redo on the live service stages and confirms exact graph installation for the VST3 effect edit.
    service.submit(Request::Undo).unwrap();
    let undo_pending = receive(&service);
    assert!(!undo_pending.request_complete);
    let undone = install_candidate(&service, &fixture);
    assert!(
        undone
            .state
            .project
            .track(track)
            .unwrap()
            .devices()
            .is_empty()
    );
    assert!(
        undone
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .is_some()
    );
    service.submit(Request::Redo).unwrap();
    let redo_pending = receive(&service);
    assert!(!redo_pending.request_complete);
    let redone = install_candidate(&service, &fixture);
    assert_eq!(
        redone.state.project.track(track).unwrap().devices().len(),
        1
    );
    assert_eq!(
        redone.state.project.track(track).unwrap().devices()[0].state(),
        &fx_state
    );
}

#[test]
fn multi_device_vst3_removal_undo_and_redo_stage_with_device_insert_receipt() {
    use hex_lattice_contract::VST3_DEVICE_TYPE_ID;
    use hex_project::{DeviceChainOwner, DeviceSelectionIds};

    let (service, fixture, _initial) = service();
    let inst_state = NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![1]).unwrap();
    let fx_state = NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![2]).unwrap();

    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "vst3-multi".into(),
            },
        )))
        .unwrap();
    let added = receive(&service);
    let track = added.state.project.tracks()[0].id();

    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: inst_state.clone(),
            },
        )))
        .unwrap();
    assert!(!receive(&service).request_complete);
    let with_inst = install_candidate(&service, &fixture);
    let inst_id = with_inst
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();

    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: fx_state.clone(),
            },
        )))
        .unwrap();
    assert!(!receive(&service).request_complete);
    let with_both = install_candidate(&service, &fixture);
    let fx_id = with_both.state.project.track(track).unwrap().devices()[0].id();

    // Remove instrument + effect together as one multi-device Command::RemoveDevices edit.
    let selected = DeviceSelectionIds::new(&[inst_id, fx_id]).unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::RemoveDevices {
                owner: DeviceChainOwner::Track(track),
                selected,
            },
        )))
        .unwrap();
    let remove_pending = receive(&service);
    assert!(
        !remove_pending.request_complete,
        "multi-device removal must wait for exact audio install"
    );
    let removed = install_candidate(&service, &fixture);
    assert!(
        removed
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .is_none()
    );
    assert!(
        removed
            .state
            .project
            .track(track)
            .unwrap()
            .devices()
            .is_empty()
    );

    let offer_current = |service: &Service, fixture: &Mutex<Fixture>| -> DeviceInsertConfirmation {
        let refused = {
            let mut guard = fixture.lock().unwrap();
            guard.offer_deadline = Some(Instant::now() + Duration::from_secs(30));
            guard.candidate.clone().unwrap()
        };
        refused.state.store(REFUSED, Ordering::Release);
        let offered = receive(service);
        assert!(!offered.request_complete);
        assert!(offered.device_insert_complete.is_none());
        let offer = offered
            .device_insert_confirmation
            .expect("expected confirmation offer for multi-device VST3 history");
        assert_eq!(offer.submission(), refused.submission);
        offer
    };

    // Undo must stage through ResidentPublicationPolicy::DeviceInsert (not unstaged history),
    // waiting for confirmed audio installation before restoring both VST3s in canonical state.
    service.submit(Request::Undo).unwrap();
    let undo_pending = receive(&service);
    assert!(
        !undo_pending.request_complete,
        "undoing multi-device VST3 removal must wait for DeviceInsert audio confirmation"
    );
    assert!(
        undo_pending
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .is_none(),
        "canonical state must stay at predecessor until audio confirms multi-device VST3 restore"
    );
    let undo_offer = offer_current(&service, &fixture);
    assert_eq!(undo_offer.operation(), GraphEditOperation::InsertDevice);
    let undone = confirm_and_install(&service, &fixture, &undo_offer);
    assert_eq!(
        undone
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .state(),
        &inst_state
    );
    assert_eq!(
        undone.state.project.track(track).unwrap().devices()[0].state(),
        &fx_state
    );

    // Redo must also stage through ResidentPublicationPolicy::DeviceInsert.
    service.submit(Request::Redo).unwrap();
    let redo_pending = receive(&service);
    assert!(
        !redo_pending.request_complete,
        "redoing multi-device VST3 removal must wait for DeviceInsert audio confirmation"
    );
    let redo_offer = offer_current(&service, &fixture);
    assert_eq!(redo_offer.operation(), GraphEditOperation::RemoveDevice);
    let redone = confirm_and_install(&service, &fixture, &redo_offer);
    assert!(
        redone
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .is_none()
    );
    assert!(
        redone
            .state
            .project
            .track(track)
            .unwrap()
            .devices()
            .is_empty()
    );
}

mod track_routes;

#[test]
fn nesting_an_existing_effect_waits_for_the_exact_audio_receipt() {
    let (service, fixture, _) = service();
    let insert = |name| {
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: hex_engine::default_native_device_state(
                        hex_lattice_contract::DeviceTypeId::from_static(name),
                    )
                    .unwrap(),
                },
            )))
            .unwrap();
        assert!(!receive(&service).request_complete);
        install_candidate(&service, &fixture).state
    };
    insert("hex.saturator");
    let original = insert("hex.eq");
    let parent = original.project.main_devices()[0].id();
    let device = original.project.main_devices()[1].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::ReparentDevice {
                device,
                parent: Some(parent),
            },
        )))
        .unwrap();
    let pending = receive(&service);
    assert!(!pending.request_complete);
    assert_eq!(pending.state.project, original.project);
    let installed = install_candidate(&service, &fixture);
    assert_eq!(
        installed.state.project.device(device).unwrap().parent(),
        Some(parent)
    );
}

#[test]
fn grouping_hosted_effects_keeps_their_ids_and_waits_for_install() {
    let (service, fixture, _) = service();
    service
        .submit(Request::Edit(
            hex_project::MidiCommand::AddMidiTrack { name: "fx".into() }.into(),
        ))
        .unwrap();
    let track = receive(&service).state.project.tracks()[0].id();
    let mut ids = Vec::new();
    for format in [
        hex_lattice_contract::VST3_DEVICE_TYPE_ID,
        hex_lattice_contract::CLAP_DEVICE_TYPE_ID,
    ] {
        let state = NativeDeviceState::new(format, 1, vec![2]).unwrap();
        service
            .submit(Request::Edit(
                hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state,
                }
                .into(),
            ))
            .unwrap();
        let pending = receive(&service);
        assert!(!pending.request_complete, "{:?}", pending.error);
        let installed = install_candidate(&service, &fixture);
        ids.push(
            installed
                .state
                .project
                .track(track)
                .unwrap()
                .devices()
                .last()
                .unwrap()
                .id(),
        );
    }
    service
        .submit(Request::Edit(
            hex_project::DeviceCommand::GroupDevices {
                selected: hex_project::DeviceSelectionIds::new(&ids).unwrap(),
                state: hex_devices::container::group_state().unwrap(),
            }
            .into(),
        ))
        .unwrap();
    let pending = receive(&service);
    assert!(!pending.request_complete, "{:?}", pending.error);
    let before = pending.state.project.track(track).unwrap().devices();
    assert_eq!(before.len(), 2);
    let installed = install_candidate(&service, &fixture);
    let after = installed.state.project.track(track).unwrap().devices();
    assert_eq!(after.len(), 3);
    assert_eq!(after[0].state().type_id(), hex_devices::container::TYPE_ID);
    for (old, new) in before.iter().zip(&after[1..]) {
        assert_eq!(old.id(), new.id());
        assert_eq!(old.state(), new.state());
        assert_eq!(new.parent(), Some(after[0].id()));
    }
}
