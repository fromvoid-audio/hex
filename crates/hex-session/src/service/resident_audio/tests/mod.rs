mod bounce_tests;
mod consecutive;
mod export_tests;
mod fence_tests;
mod import_reuse_tests;
mod modulation_edit_tests;
mod native_automation_recording;
mod overdub;
mod plugin_effect_tests;
mod retained_open_tests;
mod source_binding_tests;
mod stopped_foreign_history;
mod verified_replacement_tests;
use super::*;
use std::sync::{Mutex, atomic::AtomicUsize};
use std::time::Duration;

// The private-export fixture's 20M budget intentionally excludes full
// interactive release/handoff banks. Resident callers use the same finite
// runtime reservation as the other interactive service fixtures.
fn interactive_sampler_session(files: &sampler_export::tests::Files) -> Session {
    let (mut session, export) = sampler_export::tests::direct_sampler(files);
    drop(export);
    let storage = &mut session.native_reservation.as_mut().unwrap().storage;
    storage.max_retained_bytes = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES
        .checked_mul(2)
        .unwrap();
    storage.max_construction_peak_bytes = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES
        .checked_mul(3)
        .unwrap();
    session
}

struct HeldPreview {
    entered: std::sync::mpsc::SyncSender<u64>,
    resume: std::sync::mpsc::Receiver<()>,
}

#[derive(Default)]
struct Observed {
    enable_scene_processor: AtomicBool,
    scene_frames: AtomicUsize,
    hold_next_device_preview: Mutex<Option<HeldPreview>>,
    pending_switch_polls: Mutex<Option<(u64, usize)>>,
    retained_observation_polls: AtomicUsize,
    accepted: Mutex<Vec<(u64, thread::ThreadId)>>,
    next_submission: Mutex<Option<(u64, u64)>>,
    refuse: AtomicBool,
    refuse_native_source: AtomicBool,
    refuse_source_confirmation: AtomicBool,
    source_page_misses: AtomicUsize,
    source_confirmations: AtomicUsize,
    closed: AtomicUsize,
    seek_attempts: AtomicUsize,
    publications: Mutex<Vec<(ResidentPublicationMetadata, ResidentPublicationPolicy)>>,
    native_parameter_input: Mutex<Option<hex_engine::NativeParameterInputTarget>>,
    native_capture_playing: AtomicBool,
    keyboard_peak: Mutex<f32>,
    render_for_switch_test: AtomicBool,
    switch_peaks: Mutex<Vec<(u64, f32)>>,
    keyboard_publications: AtomicUsize,
    effect_compilations: AtomicUsize,
    incremental_vst3_reuse: Mutex<Option<Result<bool, String>>>,
    reloaded_devices: Mutex<Vec<Option<u64>>>,
    plugin_preparations: AtomicUsize,
    plugin_ready: AtomicBool,
    plugin_terminals: Mutex<Vec<(Arc<PluginEffectControl>, bool)>>,
    cancel_at_admission: Mutex<Option<Arc<PluginEffectControl>>>,
    cancel_after_admission: Mutex<Option<Arc<PluginEffectControl>>>,
    readiness: Mutex<Option<ResidentPublicationReadiness>>,
    auto_output_identity: std::sync::atomic::AtomicU64,
    next_audio_revision: std::sync::atomic::AtomicU64,
}
struct OfflineSink {
    observed: Arc<Observed>,
    pending: Option<(
        Playback,
        PreparedDeviceResources,
        Arc<hex_engine::PreparedPlaybackObservation>,
    )>,
}
impl WorkerAudioSink for OfflineSink {
    fn prepare_offline_bounce(
        &mut self,
        input: ResidentEffectPreparation<'_>,
        _: &hex_export::ExportControl,
    ) -> Result<Option<Box<dyn OfflineBounceSource>>, String> {
        plugin_effect_tests::SceneProcessor::prepare_for(input, &self.observed)
    }

    fn prepare_plugin_effect(
        &mut self,
        _input: PluginEffectPreparation<'_>,
    ) -> Result<PluginEffectPreparationState, String> {
        self.observed
            .plugin_preparations
            .fetch_add(1, Ordering::Release);
        if self.observed.plugin_ready.load(Ordering::Acquire) {
            // Deliberately wrong provider: the worker must refuse rather than admit it.
            hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Effect,
                hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
            )
            .map(PluginEffectPreparationState::Ready)
            .map_err(|e| e.to_string())
        } else {
            Ok(PluginEffectPreparationState::Preparing)
        }
    }
    fn plugin_effect_ready(&self) -> bool {
        self.observed.plugin_ready.load(Ordering::Acquire)
    }
    fn finish_plugin_effect(&mut self, control: &Arc<PluginEffectControl>, accepted: bool) {
        self.observed
            .plugin_terminals
            .lock()
            .unwrap()
            .push((Arc::clone(control), accepted));
    }
    fn prepare_resident_effects(
        &mut self,
        input: ResidentEffectPreparation<'_>,
        prepare: &mut dyn FnMut(
            &hex_engine::AudioCandidateEffects<'_, '_>,
        ) -> Result<PreparedRevision, hex_engine::Invalid>,
    ) -> Result<Option<PreparedRevision>, String> {
        // Real registered compiler/resource tests now traverse the same
        // borrowed host-facts hook. This fixture supplies builtins only;
        // native instance/endpoint admission remains a desktop test.
        let revision = self
            .observed
            .effect_compilations
            .fetch_add(1, Ordering::Release) as u64
            + 1;
        self.observed
            .reloaded_devices
            .lock()
            .unwrap()
            .push(input.reload_plugin_device());
        if let Some((owner, device_id)) = input.project.tracks().iter().find_map(|track| {
            track
                .devices()
                .iter()
                .find(|device| {
                    device.state().type_id() == hex_lattice_contract::VST3_DEVICE_TYPE_ID
                })
                .map(|device| {
                    (
                        hex_engine::ProcessorChainOwner::Track(track.id().value()),
                        device.id().value(),
                    )
                })
        }) {
            return hex_engine::AudioCandidateEffects::with_test_foreign_effect_program(
                owner,
                device_id,
                hex_lattice_contract::ForeignProcessorBinding {
                    root: 1,
                    instance: device_id,
                    graph: 1,
                    epoch: 1,
                },
                std::num::NonZeroU64::new(revision).unwrap(),
                7,
                prepare,
            )
            .map(Some)
            .map_err(|error| error.to_string());
        }
        hex_engine::AudioCandidateEffects::with_host_definitions(&[], prepare)
            .map(Some)
            .map_err(|error| error.to_string())
    }
    fn can_reuse_resident_effects_for_incremental(
        &mut self,
        _input: ResidentEffectPreparation<'_>,
        _current: &PreparedRevision,
    ) -> Result<bool, String> {
        self.observed
            .incremental_vst3_reuse
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(Ok(false))
    }
    fn resident_publication_enabled(&self) -> bool {
        true
    }
    fn resident_publication_readiness(&mut self) -> ResidentPublicationReadiness {
        let readiness = self
            .observed
            .readiness
            .lock()
            .unwrap()
            .unwrap_or(ResidentPublicationReadiness::NoOutput);
        if let ResidentPublicationReadiness::Applied { submission, .. } = readiness
            && let Some((revision, remaining)) =
                self.observed.pending_switch_polls.lock().unwrap().as_mut()
            && submission
                .source_context
                .is_some_and(|context| context.editor_revision == *revision)
            && *remaining > 0
        {
            *remaining -= 1;
            return ResidentPublicationReadiness::Pending {
                submission,
                applied_revision: submission.audio_revision - 1,
                publication_in_flight: true,
            };
        }
        readiness
    }
    fn resident_observation_available(&mut self) -> bool {
        self.observed
            .retained_observation_polls
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |remaining| {
                remaining.checked_sub(1)
            })
            .is_err()
    }
    fn source_page_retry_predecessor(
        &mut self,
        failed: ResidentGraphSubmission,
    ) -> Option<ResidentRuntimeLoop> {
        (failed.output_identity == 8).then_some(ResidentRuntimeLoop {
            output_identity: 8,
            audio_revision: 9,
            source_context: Some(failed.context),
            source_origin: ResidentSourceOrigin::CanonicalCandidate,
            section_loop: None,
        })
    }
    fn confirm_source_effect_publication(
        &mut self,
        context: hex_engine::AudioSourceContext,
        acceptance: ResidentPublicationAcceptance,
    ) -> Result<(), String> {
        self.observed
            .source_confirmations
            .fetch_add(1, Ordering::AcqRel);
        match acceptance {
            ResidentPublicationAcceptance::OfflineRetained => Ok(()),
            ResidentPublicationAcceptance::Submitted {
                output_identity: 7,
                audio_revision,
            } => {
                assert_eq!(audio_revision, context.editor_revision);
                Err("fixture callback refused source edit".into())
            }
            ResidentPublicationAcceptance::Submitted {
                output_identity: 8, ..
            } => {
                if self
                    .observed
                    .source_page_misses
                    .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
                    .is_ok()
                {
                    Err("fixture source pages unavailable".into())
                } else {
                    Ok(())
                }
            }
            _ => panic!("unexpected fixture source receipt"),
        }
    }
    fn resident_admission(&self) -> [DeviceResourceAdmission<'_>; 3] {
        [
            self.pending.as_ref().map_or(
                DeviceResourceAdmission::default(),
                |(playback, resources, _)| {
                    DeviceResourceAdmission::unpublished_on_control(playback, Some(resources))
                },
            ),
            DeviceResourceAdmission::default(),
            DeviceResourceAdmission::default(),
        ]
    }
    fn publish_resident(
        &mut self,
        request: crate::service::ResidentPublicationRequest<'_>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
        let crate::service::ResidentPublicationRequest {
            mut playback,
            resources,
            observation,
            metadata,
            policy,
            metadata_limit,
            ..
        } = request;
        assert_eq!(
            playback.native_parameter_input_target(),
            observation.native_parameter_input_target(),
        );
        if self
            .observed
            .retained_observation_polls
            .load(Ordering::Acquire)
            != 0
        {
            return Err(Box::new(ResidentPublicationRefusal {
                kind: ResidentPublicationFailure::Other,
                playback,
                error: "audio observation retirement is waiting for capacity".into(),
            }));
        }
        if metadata.device_preview.is_some()
            && self
                .observed
                .pending_switch_polls
                .lock()
                .unwrap()
                .is_some_and(|(revision, remaining)| {
                    revision == metadata.context.editor_revision && remaining > 0
                })
        {
            return Err(Box::new(ResidentPublicationRefusal {
                kind: ResidentPublicationFailure::Other,
                playback,
                error: "playback publication already pending".into(),
            }));
        }
        if metadata.device_preview.is_some()
            && let Some(gate) = self
                .observed
                .hold_next_device_preview
                .lock()
                .unwrap()
                .take()
        {
            gate.entered.send(metadata.context.editor_revision).unwrap();
            gate.resume
                .recv_timeout(crate::test_wait::HANG_BOUND)
                .unwrap();
        }
        if matches!(policy, ResidentPublicationPolicy::FreshIfUnchanged(_)) {
            self.observed.seek_attempts.fetch_add(1, Ordering::Release);
            return Err(Box::new(ResidentPublicationRefusal {
                kind: crate::service::ResidentPublicationFailure::Other,
                playback,
                error: "fixture has no fresh output".into(),
            }));
        }
        let result = (|| {
            let resources = resources
                .ok_or("missing resources")?
                .capture_on_control(metadata_limit)
                .map_err(|error| format!("{error:?}"))?;
            let candidate =
                DeviceResourceAdmission::unpublished_on_control(&playback, Some(&resources));
            let old = self.resident_admission();
            if let Some(control) = self.observed.cancel_at_admission.lock().unwrap().take() {
                assert!(control.cancel());
            }
            admit(&[candidate, old[0]])?;
            if let Some(control) = self.observed.cancel_after_admission.lock().unwrap().take() {
                assert!(
                    !control.cancel(),
                    "accepted admission must win over a late cancellation"
                );
            }
            if self.observed.refuse.load(Ordering::Acquire) {
                return Err("fixture publication refused".into());
            }
            Ok(resources)
        })();
        match result {
            Ok(resources) => {
                if self.observed.source_page_misses.load(Ordering::Acquire) > 0 {
                    return Ok(ResidentPublicationAcceptance::Submitted {
                        output_identity: 8,
                        audio_revision: self.observed.source_confirmations.load(Ordering::Acquire)
                            as u64
                            + 10,
                    });
                }
                if self
                    .observed
                    .refuse_source_confirmation
                    .load(Ordering::Acquire)
                {
                    return Ok(ResidentPublicationAcceptance::Submitted {
                        output_identity: 7,
                        audio_revision: metadata.context.editor_revision,
                    });
                }
                if playback.computer_keyboard_tuning_hint().is_some() {
                    self.observed
                        .keyboard_publications
                        .fetch_add(1, Ordering::Release);
                    let mut pcm = [[0.0; 2]; 32];
                    playback.render(&mut pcm).unwrap();
                    *self.observed.keyboard_peak.lock().unwrap() = pcm
                        .iter()
                        .flatten()
                        .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
                }
                if self.observed.render_for_switch_test.load(Ordering::Acquire) {
                    playback.apply(hex_engine::playback::PlaybackCommand::Play);
                    let mut pcm = [[0.0; 2]; 256];
                    playback.render(&mut pcm).unwrap();
                    let peak = pcm
                        .iter()
                        .flatten()
                        .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
                    self.observed
                        .switch_peaks
                        .lock()
                        .unwrap()
                        .push((metadata.context.editor_revision, peak));
                }
                self.observed
                    .publications
                    .lock()
                    .unwrap()
                    .push((metadata, policy));
                *self.observed.native_parameter_input.lock().unwrap() =
                    observation.native_parameter_input_target();
                self.pending = Some((playback, resources, observation));
                self.observed
                    .accepted
                    .lock()
                    .unwrap()
                    .push((metadata.context.editor_revision, thread::current().id()));
                Ok(match self.observed.next_submission.lock().unwrap().take() {
                    Some((output_identity, audio_revision)) => {
                        ResidentPublicationAcceptance::Submitted {
                            output_identity,
                            audio_revision,
                        }
                    }
                    None => {
                        let output_identity =
                            self.observed.auto_output_identity.load(Ordering::Acquire);
                        if output_identity != 0 {
                            let audio_revision = self
                                .observed
                                .next_audio_revision
                                .fetch_add(1, Ordering::AcqRel)
                                + 1;
                            *self.observed.readiness.lock().unwrap() =
                                Some(ResidentPublicationReadiness::Applied {
                                    submission: ResidentRuntimeLoop {
                                        source_origin: ResidentSourceOrigin::Unknown,
                                        output_identity,
                                        audio_revision,
                                        source_context: Some(metadata.context),
                                        section_loop: None,
                                    },
                                    publication_in_flight: false,
                                });
                            ResidentPublicationAcceptance::Submitted {
                                output_identity,
                                audio_revision,
                            }
                        } else {
                            ResidentPublicationAcceptance::OfflineRetained
                        }
                    }
                })
            }
            Err(error) => Err(Box::new(ResidentPublicationRefusal {
                kind: if self.observed.refuse_native_source.load(Ordering::Acquire) {
                    crate::service::ResidentPublicationFailure::NativeSourceUnavailable
                } else {
                    crate::service::ResidentPublicationFailure::Other
                },
                playback,
                error,
            })),
        }
    }
    fn device_automation_source(
        &mut self,
        context: hex_engine::AudioSourceContext,
        requested: DeviceCaptureTarget,
        unarmed_native_submission: Option<ResidentGraphSubmission>,
    ) -> Result<Option<DeviceAutomationSource>, String> {
        let publications = self.observed.publications.lock().unwrap();
        if !self.observed.native_capture_playing.load(Ordering::Acquire)
            || publications
                .last()
                .is_none_or(|(metadata, _)| metadata.context != context)
        {
            return Ok(None);
        }
        let audio_revision = publications.len() as u64;
        let output_identity = 7;
        let armed_match = self
            .observed
            .native_parameter_input
            .lock()
            .unwrap()
            .filter(|target| Some(*target) == requested.native());
        let target = armed_match.or_else(|| {
            let native = requested.native()?;
            let expected = ResidentGraphSubmission {
                context,
                audio_revision,
                output_identity,
            };
            (unarmed_native_submission == Some(expected)).then_some(native)
        });
        Ok(target.map(|target| DeviceAutomationSource {
            target: target.into(),
            sample_rate: 48_000,
            output_identity,
            audio_revision,
            transport_epoch: 3,
            section_loop: None,
        }))
    }
    fn native_sampler_hold(&self) -> NativeSamplerReservationHold {
        let bytes = self
            .pending
            .as_ref()
            .map_or(0, |(_, _, view)| view.retained_bytes_on_control().unwrap());
        NativeSamplerReservationHold {
            retained_bytes: bytes,
            construction_bytes: bytes,
            ..NativeSamplerReservationHold::default()
        }
    }
    fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
        Err("fixture offline".into())
    }
    fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {}
    fn poll(&mut self) {}
    fn close(&mut self) {
        self.pending = None;
        self.observed.closed.fetch_add(1, Ordering::Release);
    }
}

pub(in crate::service) fn fixture_sink() -> Box<dyn WorkerAudioSink> {
    Box::new(OfflineSink {
        observed: Arc::new(Observed::default()),
        pending: None,
    })
}

#[test]
fn held_checkpoint_allows_ordered_resident_mute_audio() {
    check_held_checkpoint_mute(false, false);
}

#[test]
fn paired_preview_preserves_switch_audio_and_ordered_recovery() {
    check_held_checkpoint_mute(true, false);
    check_held_checkpoint_mute(true, true);
}

fn check_held_checkpoint_mute(with_pair: bool, conflict: bool) {
    use crate::device_gesture::{
        GestureKey, GestureRequest, GestureTarget, ParameterPairValue, ParameterValue,
    };
    use std::time::Instant;
    let files = sampler_export::tests::Files::new(false);
    let path = files.source();
    let samples = vec![12000_i16; 4096];
    let data = (samples.len() * 2) as u32;
    let mut bytes = b"RIFF".to_vec();
    bytes.extend_from_slice(&(36 + data).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&48_000_u32.to_le_bytes());
    bytes.extend_from_slice(&96_000_u32.to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(path, bytes).unwrap();
    let journal = path.parent().unwrap().join("untitled.hex-journal");
    let observed = Arc::new(Observed::default());
    if with_pair {
        observed.auto_output_identity.store(1, Ordering::Release);
    }
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES
        .checked_mul(2)
        .unwrap();
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        8_000_000,
        Some(journal.clone()),
        Box::new(OfflineSink {
            observed: Arc::clone(&observed),
            pending: None,
        }),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: retained,
                max_construction_peak_bytes: retained
                    .checked_add(hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES)
                    .unwrap(),
            },
            max_scan_frames: 8_000_000,
        },
    )
    .unwrap();
    let next = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    };
    next();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "track".into(),
            },
        )))
        .unwrap();
    let track = next().state.project.tracks()[0].id();
    service
        .submit(Request::ImportToTrack {
            path: path.to_path_buf(),
            track,
            start: 0,
        })
        .unwrap();
    assert!(next().error.is_none());
    let key = GestureKey {
        generation: 0,
        token: 1,
    };
    if with_pair {
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: hex_devices::eq::test_support::banded_state(),
                },
            )))
            .unwrap();
        let inserted = next();
        assert!(inserted.error.is_none(), "{:?}", inserted.error);
        let until = Instant::now() + crate::test_wait::HANG_BOUND;
        while hex_storage::load_journal(&journal).ok().as_ref()
            != Some(inserted.state.project.as_ref())
        {
            assert!(Instant::now() < until, "setup journal did not settle");
            thread::yield_now();
        }
        let device = inserted.state.project.track(track).unwrap().devices()[0].id();
        service
            .submit(Request::device_gesture(GestureRequest::Begin {
                key,
                target: GestureTarget::DeviceParameterPair {
                    device,
                    first: hex_devices::eq::test_support::frequency(0, 3),
                    second: hex_devices::eq::test_support::gain(0, 3),
                },
            }))
            .unwrap();
        assert!(next().gesture_ack.unwrap().accepted);
    } else {
        let until = Instant::now() + crate::test_wait::HANG_BOUND;
        while hex_storage::load_journal(&journal).is_err() {
            assert!(Instant::now() < until, "setup journal did not settle");
            thread::yield_now();
        }
    }
    observed
        .render_for_switch_test
        .store(true, Ordering::Release);
    let (entered_tx, entered) = std::sync::mpsc::sync_channel(1);
    let (release, release_rx) = std::sync::mpsc::sync_channel(1);
    super::super::recovery::install_checkpoint_gate(journal.clone(), entered_tx, release_rx);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleMute(track),
        )))
        .unwrap();
    entered.recv_timeout(Duration::from_millis(500)).unwrap();
    let first = service.try_track_switch_view().unwrap();
    let first_terminal = next();
    assert_eq!(first_terminal.state.revision, first.revision);
    assert!(
        first_terminal
            .gesture_ack
            .as_ref()
            .is_none_or(|ack| ack.accepted && ack.sequence == 0)
    );
    if conflict {
        std::fs::write(&journal, b"foreign journal").unwrap();
    }
    if with_pair {
        service
            .submit(Request::device_gesture(GestureRequest::ChangePair {
                key,
                sequence: 1,
                value: ParameterPairValue {
                    first: ParameterValue::Float(850.0),
                    second: ParameterValue::Float(3.0),
                },
            }))
            .unwrap();
        let change = next();
        assert_eq!(change.state.revision, first.revision);
        let ack = change.gesture_ack.unwrap();
        assert!(ack.accepted && ack.key == key && ack.sequence == 1);
    }
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleMute(track),
        )))
        .unwrap();
    let second_terminal = next();
    let second = service
        .try_track_switch_view()
        .expect("second mute must commit before checkpoint release");
    let until = Instant::now() + Duration::from_millis(300);
    let peaks = loop {
        let peaks = observed.switch_peaks.lock().unwrap().clone();
        if peaks
            .iter()
            .any(|(revision, _)| *revision == second.revision)
            || Instant::now() >= until
        {
            break peaks;
        }
        std::thread::yield_now();
    };
    let preview_published = observed
        .publications
        .lock()
        .unwrap()
        .iter()
        .any(|(metadata, _)| {
            metadata.device_preview.is_some_and(|preview| {
                preview.key == key
                    && preview.sequence == 1
                    && preview.canonical_revision == first.revision
            })
        });
    release.send(()).unwrap();
    assert!(
        !with_pair || preview_published,
        "paired preview must reach audio before checkpoint release"
    );
    let muted = peaks
        .iter()
        .find(|(revision, _)| *revision == first.revision)
        .expect("first prepared audio")
        .1;
    let unmuted = peaks
        .iter()
        .find(|(revision, _)| *revision == second.revision)
        .expect("second prepared audio")
        .1;
    assert_eq!(muted, 0.0);
    assert!(
        unmuted > 0.01,
        "unmuted prepared graph must render audible signal, got {unmuted}"
    );
    assert_eq!(second.previous_revision, first.revision);
    assert!(
        first
            .tracks
            .iter()
            .any(|row| row.track == track && row.muted)
    );
    assert!(
        second
            .tracks
            .iter()
            .any(|row| row.track == track && !row.muted)
    );
    assert_eq!(second_terminal.state.revision, second.revision);
    if conflict {
        let failure = next();
        assert!(!failure.request_complete && failure.recovery_failure.is_some());
        assert_eq!(std::fs::read(&journal).unwrap(), b"foreign journal");
    } else {
        assert!(first_terminal.error.is_none() && second_terminal.error.is_none());
        let until = Instant::now() + crate::test_wait::HANG_BOUND;
        while hex_storage::load_journal(&journal).ok().as_ref()
            != Some(second_terminal.state.project.as_ref())
        {
            assert!(Instant::now() < until, "coalesced journal did not finish");
            thread::yield_now();
        }
    }
}

#[test]
fn library_load_uses_admitted_source_transaction_and_preserves_owner_on_refusal() {
    let files = sampler_export::tests::Files::new(false);
    let directory = files.source().parent().unwrap().join("library");
    let observed = Arc::new(Observed::default());
    let mut sink = OfflineSink {
        observed: Arc::clone(&observed),
        pending: None,
    };
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES
        .checked_mul(2)
        .unwrap();
    let mut session = Session::new(8000, 16, 8192)
        .unwrap()
        .with_native_reservation(crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: retained,
                max_construction_peak_bytes: retained
                    .checked_add(hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES)
                    .unwrap(),
            },
            max_scan_frames: 8192,
        })
        .unwrap();
    let Created::Track(track) = session
        .command(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "sampler".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let decoded = decode_wav_file(files.source(), Limits::new(1024, 1024)).unwrap();
    let (state, source_slot) =
        hex_engine::native_device_resources::sampler_import_template_on_control(
            decoded.audio().frames().len(),
        )
        .unwrap();
    let (_, mut snapshot) = session
        .import_resident_sampler(
            decoded,
            &AtomicBool::new(false),
            crate::native_assets::NativeAssetDestination::NewInstrument {
                destination: hex_project::InstrumentLoadDestination::Track {
                    track,
                    placement: hex_project::InstrumentLoadPlacement::First,
                },
                state,
                source_slot,
            },
            ResidentSinkContext {
                context: hex_engine::AudioSourceContext {
                    project_generation: 0,
                    editor_revision: 1,
                },
                sink: &mut sink,
                admission: sampler_export::Admission::default(),
            },
            None,
        )
        .unwrap();
    let mut tuned = session.project().tuning().scale();
    tuned.set_reference(69, 880.0, 0).unwrap();
    hex_storage::tuning_library::save(&directory, 1, "double", tuned).unwrap();
    let before = session.project().clone();
    let accepted = observed.accepted.lock().unwrap().len();
    for refused in [true, false] {
        observed.refuse.store(refused, Ordering::Release);
        let (result, prepared) = super::super::run_tuning_library_operation_in_using(
            &mut session,
            TuningLibraryContext {
                request_generation: 0,
                request_revision: 1,
                current_generation: 0,
                current_revision: 1,
                operation_id: 1,
            },
            TuningLibraryOperation::Load { slot: 1 },
            &directory,
            |session, command| {
                let (_, next) = session.command_resident_snapshot(
                    command,
                    hex_engine::AudioSourceContext {
                        project_generation: 0,
                        editor_revision: 2,
                    },
                    &mut sink,
                    sampler_export::Admission::default(),
                    Some(&snapshot),
                )?;
                let prepared = Arc::clone(&next.prepared);
                snapshot = next;
                Ok(prepared)
            },
        );
        assert_eq!(result.error.is_some(), refused);
        assert_eq!(prepared.is_none(), refused);
        if refused {
            assert_eq!(session.project(), &before);
            assert_eq!(observed.accepted.lock().unwrap().len(), accepted);
        } else {
            assert_eq!(session.project().tuning().scale(), tuned);
            assert_eq!(
                session.project().track(track).unwrap().instrument(),
                before.track(track).unwrap().instrument()
            );
            assert_eq!(observed.accepted.lock().unwrap().len(), accepted + 1);
            assert!(session.can_undo());
        }
    }
}

#[test]
fn native_automation_arm_and_disarm_publish_without_editing_canonical_history() {
    let observed = Arc::new(Observed::default());
    let runtime = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES;
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        1024,
        None,
        Box::new(OfflineSink {
            observed: Arc::clone(&observed),
            pending: None,
        }),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: 2 * runtime,
                max_construction_peak_bytes: 3 * runtime,
            },
            max_scan_frames: 1024,
        },
    )
    .unwrap();
    let receive = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    };
    receive();
    let state = hex_engine::default_native_device_state(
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
    let added = receive();
    assert!(added.error.is_none(), "{:?}", added.error);
    let Some(Created::Device(device)) = added.created else {
        panic!("main effect");
    };
    let target = hex_lattice_contract::DeviceAutomationTarget::HostOutputGain;
    let prepare = |revision, target| {
        service
            .submit(Request::ArmNativeParameterRecording {
                project_generation: 0,
                revision,
                target,
            })
            .unwrap();
        receive()
    };
    let rev = added.state.revision;
    let count = observed.publications.lock().unwrap().len();
    assert!(prepare(rev + 1, Some((device, target))).error.is_some());
    assert_eq!(observed.publications.lock().unwrap().len(), count);
    let armed = prepare(rev, Some((device, target)));
    assert!(armed.error.is_none(), "{:?}", armed.error);
    let metadata = observed.publications.lock().unwrap().last().unwrap().0;
    let exact =
        hex_engine::native_parameter_input_target(&armed.state.project, device, target).unwrap();
    assert_eq!(
        *observed.native_parameter_input.lock().unwrap(),
        Some(exact)
    );
    assert_eq!(metadata.context.editor_revision, rev);
    assert!(metadata.gain_recording_track.is_none());
    let disarmed = prepare(rev, None);
    assert!(disarmed.error.is_none(), "{:?}", disarmed.error);
    assert!(observed.native_parameter_input.lock().unwrap().is_none());
    for result in [armed, disarmed] {
        assert_eq!(result.state.project, added.state.project);
        assert_eq!(result.state.revision, rev);
        assert_eq!(result.state.can_undo, added.state.can_undo);
    }
}

#[test]
fn range_copy_reports_source_refusal_only_before_commit() {
    let observed = Arc::new(Observed::default());
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        4096,
        None,
        Box::new(OfflineSink {
            observed: Arc::clone(&observed),
            pending: None,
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
            max_scan_frames: 4096,
        },
    )
    .unwrap();
    let receive = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    };
    receive();
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "track".into(),
            },
        )))
        .unwrap();
    let added = receive();
    let track = added.state.project.tracks()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: hex_project::BeatTime::ZERO,
                length: hex_project::BeatTime::from_raw(4 << 32),
            },
        )))
        .unwrap();
    let before = receive();
    assert!(before.error.is_none());
    let copy = || {
        Request::Edit(Command::from(hex_project::ClipCommand::CopyTimeRangeTo {
            range: hex_project::TimeRange::new(vec![track], 0, 96_000).unwrap(),
            track,
            frame: 96_000,
        }))
    };
    observed.refuse.store(true, Ordering::Release);
    service.submit(copy()).unwrap();
    let unrelated = receive();
    assert!(unrelated.error.is_some());
    assert_eq!(unrelated.resident_edit_source_unavailable, None);
    assert_eq!(unrelated.state.revision, before.state.revision);
    observed.refuse_native_source.store(true, Ordering::Release);
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "other".into(),
            },
        )))
        .unwrap();
    let other_edit = receive();
    assert!(other_edit.error.is_some());
    assert_eq!(other_edit.resident_edit_source_unavailable, None);
    assert_eq!(other_edit.state.revision, before.state.revision);
    service.submit(copy()).unwrap();
    let refused = receive();
    assert!(refused.error.is_some());
    assert_eq!(
        refused.resident_edit_source_unavailable,
        Some(hex_engine::AudioSourceContext {
            project_generation: 0,
            editor_revision: before.state.revision,
        })
    );
    assert_eq!(refused.state.revision, before.state.revision);
    assert_eq!(refused.state.project, before.state.project);
    assert_eq!(refused.state.can_undo, before.state.can_undo);
    observed.refuse.store(false, Ordering::Release);
    observed
        .refuse_native_source
        .store(false, Ordering::Release);
    service.submit(copy()).unwrap();
    let committed = receive();
    assert!(committed.error.is_none(), "{:?}", committed.error);
    assert_eq!(committed.resident_edit_source_unavailable, None);
    assert_eq!(committed.state.revision, before.state.revision + 1);
    service.submit(Request::Undo).unwrap();
    let undone = receive();
    assert!(undone.error.is_none(), "{:?}", undone.error);
    assert_eq!(undone.resident_edit_source_unavailable, None);
    assert_eq!(
        undone
            .state
            .project
            .track(track)
            .unwrap()
            .midi_clips()
            .len(),
        1
    );
    // Both trims must pass the 1/128 edit floor to exercise sink refusal.
    let directory = crate::service::service_tests::TestDir::new();
    let path = directory.0.join("trim.wav");
    std::fs::write(
        &path,
        crate::service::service_tests::wav_mono(&[4096; 4096]),
    )
    .unwrap();
    service.submit(Request::Import(path)).unwrap();
    let imported = receive();
    assert!(imported.error.is_none(), "{:?}", imported.error);
    let clip = imported
        .state
        .project
        .tracks()
        .iter()
        .flat_map(|track| track.clips())
        .next()
        .unwrap()
        .id();
    for operation in [
        hex_project::AudioViewResizeOperation::PlayStart { position: 2 },
        hex_project::AudioViewResizeOperation::OuterEnd {
            project_frame: 2048,
        },
    ] {
        let edit = || {
            Request::Edit(Command::from(
                hex_project::ClipCommand::ResizeAudioClipView { clip, operation },
            ))
        };
        observed.refuse.store(true, Ordering::Release);
        observed.refuse_native_source.store(true, Ordering::Release);
        service.submit(edit()).unwrap();
        let refused = receive();
        assert!(refused.error.is_some());
        assert_eq!(refused.state.project, imported.state.project);
        assert_eq!(
            refused.resident_edit_source_unavailable,
            Some(hex_engine::AudioSourceContext {
                project_generation: 0,
                editor_revision: refused.state.revision,
            })
        );
        observed.refuse.store(false, Ordering::Release);
        observed
            .refuse_native_source
            .store(false, Ordering::Release);
        service.submit(edit()).unwrap();
        let committed = receive();
        assert!(committed.error.is_none(), "{:?}", committed.error);
        assert_ne!(committed.state.project, imported.state.project);
        assert_eq!(committed.state.revision, refused.state.revision + 1);
        service.submit(Request::Undo).unwrap();
        let undone = receive();
        assert!(undone.error.is_none(), "{:?}", undone.error);
        assert_eq!(undone.state.project, imported.state.project);
    }
}

#[test]
fn project_sample_placement_publishes_or_refuses_before_commit() {
    let observed = Arc::new(Observed::default());
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        1024,
        None,
        Box::new(OfflineSink {
            observed: Arc::clone(&observed),
            pending: None,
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
    let receive = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    };
    receive();
    let files = sampler_export::tests::Files::new(false);
    service
        .submit(Request::Import(files.source().to_owned()))
        .unwrap();
    let imported = receive();
    assert!(imported.error.is_none(), "{:?}", imported.error);
    let track = imported.state.project.tracks()[0].id();
    let asset = imported.state.project.assets().next().unwrap().id();
    let request = |revision| Request::InsertProjectSample {
        project_generation: 0,
        revision,
        asset,
        destination: crate::import_batch::AudioBatchDestination::Track { track, start: 32 },
        new_track_gain: None,
        warp: hex_project::AudioImportWarp::Off,
        audition_timing: Some(hex_engine::playback::BrowserAuditionTiming {
            live_paste: None,
            output_identity: 7,
            grid: hex_project::ResolvedInputGrid::off(),
            transport_epoch: 0,
        }),
    };
    let accepted_before = observed.accepted.lock().unwrap().len();
    service.submit(request(imported.state.revision)).unwrap();
    let placed = receive();
    assert!(placed.error.is_none(), "{:?}", placed.error);
    assert_eq!(placed.state.project.assets().count(), 1);
    assert_eq!(observed.accepted.lock().unwrap().len(), accepted_before + 1);
    observed.refuse.store(true, Ordering::Release);
    service.submit(request(placed.state.revision)).unwrap();
    let refused = receive();
    assert!(
        refused
            .error
            .as_deref()
            .is_some_and(|reason| reason.contains("fixture publication refused"))
    );
    assert_eq!(refused.state.project, placed.state.project);
    assert_eq!(refused.state.revision, placed.state.revision);
    assert_eq!(observed.accepted.lock().unwrap().len(), accepted_before + 1);
}

// Exercise the real default-stack canonical worker: factories and Playback are constructed
// there, never in an enlarged fixture thread or UI event. Final publication refusal must
// preserve the prior authoring/history state while the old private pending owner survives.
fn offline_service() -> (Service, Arc<Observed>) {
    let observed = Arc::new(Observed::default());
    // One old pending owner and one candidate use the existing graph ceiling, as the
    // production policy does per runtime role. This fixture's former 20 MB reservation could
    // not reserve the existing 3 MiB keyboard allowance; no production limit is changed.
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES
        .checked_mul(2)
        .unwrap();
    let peak = retained
        .checked_add(hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES)
        .unwrap();
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        1024,
        None,
        Box::new(OfflineSink {
            observed: observed.clone(),
            pending: None,
        }),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: retained,
                max_construction_peak_bytes: peak,
            },
            max_scan_frames: 1024,
        },
    )
    .unwrap();
    (service, observed)
}

#[test]
fn default_worker_prepares_private_resident_graph_and_refuses_before_commit() {
    let (service, observed) = offline_service();
    let receive = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    };
    let initial = receive();
    assert!(initial.error.as_ref().unwrap().contains("fixture offline"));
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "ordinary".into(),
            },
        )))
        .unwrap();
    let added = receive();
    assert!(added.error.is_none(), "{:?}", added.error);
    assert!(observed.effect_compilations.load(Ordering::Acquire) > 0);
    assert!(added.playback.is_none());
    let track = added.state.project.tracks()[0].id();
    // Keep an ordinary native voice alongside the sampler. The sampler owns
    // the keyboard, expression and publication checks below.
    let state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        hex_devices::TEST_INSTRUMENT_TYPE_ID,
    )
    .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertInstrument { track, state },
        )))
        .unwrap();
    let installed = receive();
    assert!(installed.error.is_none(), "{:?}", installed.error);
    assert!(installed.playback.is_none());
    let files = sampler_export::tests::Files::new(false);
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "sampler".into(),
            },
        )))
        .unwrap();
    let sampler_track = receive();
    assert!(sampler_track.error.is_none(), "{:?}", sampler_track.error);
    let sampler_track_id = sampler_track.state.project.tracks().last().unwrap().id();
    service
        .submit(Request::LoadFirstSampler {
            request_id: 1,
            project_generation: 0,
            revision: sampler_track.state.revision,
            target: crate::service::SamplerLoadTarget::Track {
                track: sampler_track_id,
                slot: SamplerLoadSlot::New(hex_project::InstrumentLoadPlacement::First),
            },
            path: files.source().to_owned(),
            cancel: Arc::new(AtomicBool::new(false)),
        })
        .unwrap();
    let loaded = receive();
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    assert!(loaded.playback.is_none());
    let input = Arc::new(hex_live_input::ComputerKeyboardInput::default());
    input.set_key(0, Some((60, 127, 1))).unwrap();
    service
        .submit(Request::PrepareComputerKeyboard {
            project_generation: 0,
            revision: loaded.state.revision,
            request_id: 51,
            track: sampler_track_id,
            input: Arc::clone(&input),
        })
        .unwrap();
    let keyboard = receive();
    assert!(keyboard.error.is_none(), "{:?}", keyboard.error);
    assert_eq!(keyboard.computer_keyboard_complete, Some(51));
    assert!(keyboard.live_expression_complete.is_none());
    assert!(keyboard.playback.is_none());
    assert!(
        *observed.keyboard_peak.lock().unwrap() > 0.0,
        "ordinary shared keyboard input renders real original sampler PCM while paused"
    );
    assert_eq!(
        observed
            .publications
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .0
            .computer_keyboard_request,
        Some(51)
    );
    // The same physical client survives transient graph preparation and ordinary edits.
    let audition = Arc::new(hex_engine::tuning_audition::TuningAuditionInput::new(0));
    audition.set_key(0, Some((67, 100, 2))).unwrap();
    service
        .submit(Request::PrepareTuningAudition {
            revision: loaded.state.revision,
            input: Arc::clone(&audition),
        })
        .unwrap();
    let audition_ready = receive();
    assert!(audition_ready.error.is_none(), "{:?}", audition_ready.error);
    assert!(audition_ready.tuning_audition_complete.is_some());
    let sampler_device = loaded
        .state
        .project
        .track(sampler_track_id)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let expression = Arc::new(hex_engine::live_expression::LiveExpressionInput::new(
        0,
        sampler_track_id,
        sampler_device,
    ));
    service
        .submit(Request::PrepareLiveExpression {
            revision: loaded.state.revision,
            input: Arc::clone(&expression),
        })
        .unwrap();
    let expression_ready = receive();
    assert!(
        expression_ready.error.is_none(),
        "{:?}",
        expression_ready.error
    );
    assert!(expression_ready.live_expression_complete.is_some());
    service
        .submit(Request::ArmGainRecording {
            project_generation: 0,
            revision: loaded.state.revision,
            track: sampler_track_id,
        })
        .unwrap();
    let armed = receive();
    assert!(armed.error.is_none(), "{:?}", armed.error);
    assert_eq!(
        observed
            .publications
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .0
            .gain_recording_track,
        Some(sampler_track_id)
    );
    service
        .submit(Request::RestorePlayback { generation: 9 })
        .unwrap();
    let restore = receive();
    assert!(restore.error.is_none(), "{:?}", restore.error);
    assert_eq!(restore.restore_complete, Some(9));
    assert!(restore.playback.is_none());
    assert_eq!(observed.keyboard_publications.load(Ordering::Acquire), 5);
    assert!(!input.is_cancelled());
    assert!(!audition.is_cancelled());
    assert!(!expression.is_cancelled());
    input.cancel();
    audition.cancel();
    expression.cancel();
    // A new keyboard client must not be refused because unrelated old monitor clients
    // were terminally canceled. Only this request's required input is strict.
    let prior = observed.keyboard_publications.load(Ordering::Acquire);
    let controller = || {
        Arc::new(
            hex_live_input::ComputerKeyboardInput::with_output_activation(Arc::default())
                .unwrap()
                .with_live_notes()
                .unwrap(),
        )
    };
    let next_input = controller();
    service
        .submit(Request::PrepareComputerKeyboard {
            project_generation: 0,
            revision: loaded.state.revision,
            request_id: 53,
            track: sampler_track_id,
            input: Arc::clone(&next_input),
        })
        .unwrap();
    let reselected = receive();
    assert!(reselected.error.is_none(), "{:?}", reselected.error);
    assert!(!next_input.is_cancelled());
    assert_eq!(reselected.computer_keyboard_complete, Some(53));
    let paired = reselected
        .live_expression_complete
        .expect("the hardware keyboard install must also bind expression");
    assert_eq!(
        (paired.track, paired.instrument),
        (sampler_track_id, sampler_device)
    );
    assert!(!paired.is_cancelled());
    assert_eq!(
        observed.keyboard_publications.load(Ordering::Acquire),
        prior + 1
    );
    // The UI can retire the note input before its expression lease.
    // Switching to Sine must keep notes usable and drop unsupported expression.
    next_input.cancel();
    let notes_only = controller();
    service
        .submit(Request::PrepareComputerKeyboard {
            project_generation: 0,
            revision: loaded.state.revision,
            request_id: 55,
            track,
            input: Arc::clone(&notes_only),
        })
        .unwrap();
    let switched = receive();
    assert!(switched.error.is_none(), "{:?}", switched.error);
    assert_eq!(switched.computer_keyboard_complete, Some(55));
    assert!(switched.live_expression_complete.is_none());
    assert!(paired.is_cancelled());
    assert!(!notes_only.is_cancelled());
    notes_only.cancel();

    service.submit(Request::RestoreStoppedPlayback).unwrap();
    let restored = receive();
    assert!(restored.error.is_none(), "{:?}", restored.error);
    assert!(restored.stopped_playback_restore_complete);
    let publications = observed.publications.lock().unwrap();
    let (metadata, policy) = publications.last().unwrap();
    assert!(metadata.stopped_restore);
    assert!(matches!(
        policy,
        ResidentPublicationPolicy::InstallFreshRuntime
    ));
    drop(publications);
    let accepted_before_seek = observed.accepted.lock().unwrap().len();
    let seek = ResidentArrangementSeekIntent {
        note_chase: hex_engine::NoteChase::On,
        history: crate::service::ResidentSeekHistory::Fresh,
        request_id: 1,
        project_generation: 0,
        project_revision: loaded.state.revision,
        destination_frame: 129,
        start_playing: true,
        section: None,
        locator_quantization: None,
        fence: ResidentFreshRuntimeFence {
            output_identity: 1,
            active_audio_revision: 1,
            route_generation: 0,
            admitted_command_ticket: 0,
            output_fault_epoch: 0,
            consumed_stop_generation: 0,
        },
        device_preview: None,
        tuning_preview: None,
        cancelled: Arc::new(AtomicBool::new(false)),
    };
    service
        .submit_resident_arrangement_seek(seek.clone())
        .unwrap();
    let submitted = receive();
    assert!(submitted.error.is_none(), "{:?}", submitted.error);
    assert!(
        service.try_arrangement_seek_result().is_none(),
        "native owners cannot escape through legacy result getter"
    );
    let result = wait_for_seek(&service);
    assert_eq!(result.request_id, 1);
    assert_eq!(result.project_revision, loaded.state.revision);
    assert!(
        result
            .result
            .unwrap_err()
            .contains("fixture has no fresh output")
    );
    assert_eq!(
        observed.seek_attempts.load(Ordering::Acquire),
        1,
        "same-source preroll completed on existing seek worker before final fresh-output refusal"
    );
    assert_eq!(
        observed.accepted.lock().unwrap().len(),
        accepted_before_seek
    );
    service
        .submit_resident_arrangement_seek(ResidentArrangementSeekIntent {
            request_id: 2,
            project_revision: loaded.state.revision + 1,
            ..seek
        })
        .unwrap();
    let stale = receive();
    assert!(stale.error.is_some());
    assert!(
        wait_for_seek(&service)
            .result
            .unwrap_err()
            .contains("target changed")
    );
    assert!(
        loaded
            .state
            .project
            .track(sampler_track_id)
            .unwrap()
            .instrument()
            .is_some()
    );
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "audio after sampler".into(),
            },
        )))
        .unwrap();
    let installed = receive();
    assert!(installed.error.is_none(), "{:?}", installed.error);
    assert!(installed.playback.is_none());
    for (request, expected) in [
        (Request::Undo, &loaded.state.project),
        (Request::Redo, &installed.state.project),
    ] {
        service.submit(request).unwrap();
        let history = receive();
        assert!(history.error.is_none(), "{:?}", history.error);
        // Editor preserves the allocator high-water mark across Undo; compare restored
        // authored objects and stable identities rather than that monotonic allocator.
        assert_eq!(history.state.project.tracks(), expected.tracks());
        assert_eq!(
            history.state.project.assets().collect::<Vec<_>>(),
            expected.assets().collect::<Vec<_>>()
        );
        assert!(history.playback.is_none());
    }
    let device = loaded
        .state
        .project
        .track(sampler_track_id)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    for request in [
        Request::Edit(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
            device,
            bypassed: true,
        })),
        Request::ReplaceNativeDevice {
            device,
            class: hex_engine::NativeDeviceClass::Instrument,
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
                "hex.test.sine",
            )),
        },
        Request::Edit(Command::from(
            hex_project::DeviceCommand::RemoveInstrument {
                track: sampler_track_id,
            },
        )),
    ] {
        service.submit(request).unwrap();
        let edited = receive();
        assert!(edited.error.is_none(), "{:?}", edited.error);
        service.submit(Request::Undo).unwrap();
        let undone = receive();
        assert!(undone.error.is_none(), "{:?}", undone.error);
        assert_eq!(undone.state.project, installed.state.project);
    }
    let current_revision = || observed.accepted.lock().unwrap().last().unwrap().0;
    service
        .submit(Request::SamplerEdit(SamplerEdit::Parameter(
            SamplerParameterEdit {
                request_id: 2,
                project_generation: 0,
                revision: current_revision(),
                owner: SamplerParameterOwner::Track(sampler_track_id),
                device,
                parameter: hex_engine::SamplerParameter::Gain,
                value: 0.5,
                cancel: Arc::new(AtomicBool::new(false)),
            },
        )))
        .unwrap();
    let gain = receive();
    assert!(gain.error.is_none(), "{:?}", gain.error);
    assert_eq!(gain.sampler_edit_complete, Some(2));
    assert_eq!(
        hex_engine::sampler_parameter_value_on_control(
            hex_engine::SamplerParameter::Gain,
            gain.state.project.device(device).unwrap().state()
        )
        .unwrap(),
        0.5
    );
    service.submit(Request::Undo).unwrap();
    let reset = receive();
    assert!(reset.error.is_none(), "{:?}", reset.error);
    service
        .submit(Request::SamplerEdit(SamplerEdit::Replacement(Box::new(
            SamplerReplacementEdit {
                request_id: 3,
                project_generation: 0,
                revision: reset.state.revision,
                owner: hex_project::InstrumentAssetOwner::Track(sampler_track_id),
                device,
                expected_state: reset.state.project.device(device).unwrap().state().clone(),
                path: files.source().to_owned(),
                cancel: Arc::new(AtomicBool::new(false)),
            },
        ))))
        .unwrap();
    let replaced = receive();
    assert!(replaced.error.is_none(), "{:?}", replaced.error);
    assert_eq!(replaced.sampler_edit_complete, Some(3));
    assert_eq!(
        replaced
            .state
            .project
            .track(sampler_track_id)
            .unwrap()
            .instrument()
            .unwrap()
            .id(),
        device
    );
    service
        .submit(Request::SamplerEdit(SamplerEdit::History(
            SamplerHistoryEdit {
                request_id: 4,
                project_generation: 0,
                revision: replaced.state.revision,
                redo: false,
                cancel: Arc::new(AtomicBool::new(false)),
            },
        )))
        .unwrap();
    let restored = receive();
    assert!(restored.error.is_none(), "{:?}", restored.error);
    assert_eq!(
        restored.state.project.tracks(),
        installed.state.project.tracks()
    );
    service
        .submit(Request::Import(files.source().to_owned()))
        .unwrap();
    let imported = receive();
    assert!(imported.error.is_none(), "{:?}", imported.error);
    assert_eq!(
        imported.state.project.tracks().len(),
        installed.state.project.tracks().len() + 1
    );
    assert_eq!(
        imported
            .state
            .project
            .track(sampler_track_id)
            .unwrap()
            .instrument()
            .unwrap()
            .id(),
        device
    );
    assert!(imported.playback.is_none());
    service.submit(Request::Undo).unwrap();
    let undo_import = receive();
    assert!(undo_import.error.is_none(), "{:?}", undo_import.error);
    assert_eq!(
        undo_import.state.project.tracks(),
        installed.state.project.tracks()
    );
    service.submit(Request::Redo).unwrap();
    let installed = receive();
    assert!(installed.error.is_none(), "{:?}", installed.error);
    assert_eq!(installed.state.project, imported.state.project);
    let retained_input = Arc::new(hex_live_input::ComputerKeyboardInput::default());
    retained_input.set_key(0, Some((60, 127, 3))).unwrap();
    service
        .submit(Request::PrepareComputerKeyboard {
            project_generation: 0,
            revision: installed.state.revision,
            request_id: 52,
            track: sampler_track_id,
            input: Arc::clone(&retained_input),
        })
        .unwrap();
    assert!(receive().error.is_none());
    observed.refuse.store(true, Ordering::Release);
    service
        .submit(Request::PrepareComputerKeyboard {
            project_generation: 0,
            revision: installed.state.revision,
            request_id: 54,
            track: sampler_track_id,
            input: Arc::clone(&retained_input),
        })
        .unwrap();
    let refused_keyboard = receive();
    assert!(refused_keyboard.error.is_some());
    assert!(refused_keyboard.live_expression_complete.is_none());
    assert!(
        !retained_input.is_cancelled(),
        "failed reprepare cannot cancel an accepted physical client"
    );
    observed.refuse.store(false, Ordering::Release);
    let before = observed.keyboard_publications.load(Ordering::Acquire);
    for muted in [true, false] {
        service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::Mute {
                    track: sampler_track_id,
                    muted,
                },
            )))
            .unwrap();
        let changed = receive();
        assert!(changed.error.is_none(), "{:?}", changed.error);
        assert_eq!(
            changed
                .state
                .project
                .track(sampler_track_id)
                .unwrap()
                .muted(),
            muted
        );
        assert!(!retained_input.is_cancelled());
    }
    assert_eq!(
        observed.keyboard_publications.load(Ordering::Acquire),
        before + 2
    );
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::Mute {
                track: sampler_track_id,
                muted: false,
            },
        )))
        .unwrap();
    let no_change = receive();
    assert!(no_change.error.is_none(), "{:?}", no_change.error);
    assert_eq!(no_change.state.project, installed.state.project);
    assert_eq!(no_change.state.revision, installed.state.revision + 2);
    observed.refuse.store(true, Ordering::Release);
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::RemoveInstrument {
                track: sampler_track_id,
            },
        )))
        .unwrap();
    let refused_remove = receive();
    assert!(refused_remove.error.is_some());
    assert_eq!(refused_remove.state.project, no_change.state.project);
    assert!(
        !retained_input.is_cancelled(),
        "refused candidate cannot retire an installed input"
    );
    observed.refuse.store(false, Ordering::Release);
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::SetDeviceBypass {
                device,
                bypassed: true,
            },
        )))
        .unwrap();
    let bypassed = receive();
    assert!(bypassed.error.is_none(), "{:?}", bypassed.error);
    assert!(
        retained_input.is_cancelled(),
        "accepted invalid source retires its input without blocking the edit"
    );
    service.submit(Request::Undo).unwrap();
    let restored_source = receive();
    assert!(restored_source.error.is_none());
    assert_eq!(restored_source.state.project, no_change.state.project);
    service
        .submit(Request::Export(files.output().to_owned()))
        .unwrap();
    let queued_export = receive();
    assert!(queued_export.error.is_none(), "{:?}", queued_export.error);
    let exported = service
        .export_events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap();
    assert!(exported.result.is_ok(), "{:?}", exported.result);
    assert!(files.output().exists());
    let accepted = observed.accepted.lock().unwrap().len();
    let before_refusal_revision = observed.accepted.lock().unwrap().last().unwrap().0;
    observed.refuse.store(true, Ordering::Release);
    service
        .submit(Request::Import(files.source().to_owned()))
        .unwrap();
    let refused = receive();
    assert!(
        refused
            .error
            .as_ref()
            .unwrap()
            .contains("fixture publication refused")
    );
    assert_eq!(refused.state.project, installed.state.project);
    assert_eq!(refused.state.revision, before_refusal_revision);
    assert_eq!(observed.accepted.lock().unwrap().len(), accepted);
    assert!(
        observed
            .accepted
            .lock()
            .unwrap()
            .iter()
            .all(|(_, worker)| *worker != thread::current().id())
    );
    drop(service);
}

#[test]
fn section_seek_publication_uses_actual_loop_metadata_allowance() {
    thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            use hex_project::{BeatTime, Created, Editor, Tempo};
            let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
            editor
                .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
                    beat: BeatTime::ZERO,
                    tempo: Tempo::new(123_000_000).unwrap(),
                }))
                .unwrap();
            let Created::Track(track) = editor
                .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                    name: "keys".into(),
                }))
                .unwrap()
            else {
                panic!("track")
            };
            let Created::Scene(scene) = editor
                .execute(Command::from(hex_project::ClipCommand::AddScene {
                    name: "source".into(),
                }))
                .unwrap()
            else {
                panic!("scene")
            };
            let Created::SessionClip(clip) = editor
                .execute(Command::from(
                    hex_project::ClipCommand::CreateSessionMidiClip {
                        track,
                        scene,
                        name: "notes".into(),
                        source_length: BeatTime::from_quarters(1024).unwrap(),
                    },
                ))
                .unwrap()
            else {
                panic!("clip")
            };
            // Enough independently authored metadata to exceed incidental slack
            // in the old canonical-loop runtime quote, while density stays tiny.
            for note in 0..512 {
                editor
                    .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                        clip,
                        start: BeatTime::from_quarters(note * 2).unwrap(),
                        duration: BeatTime::ONE,
                        pitch: 60,
                        channel: 0,
                        velocity: 100,
                    }))
                    .unwrap();
            }
            let bytes = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 3;
            let session = Session::from_prepared(editor.project().clone(), 8, 1024, Vec::new())
                .unwrap()
                .with_native_reservation(crate::ResidentNativeReservation {
                    storage: hex_engine::AudioStorageLedgerReservation {
                        data_rows: 512,
                        handle_rows: 64,
                        root_rows: 64,
                        max_retained_bytes: bytes,
                        max_construction_peak_bytes: bytes,
                    },
                    max_scan_frames: 1024,
                })
                .unwrap();
            let observed = Arc::new(Observed::default());
            let mut sink = OfflineSink {
                observed: Arc::clone(&observed),
                pending: None,
            };
            let context = hex_engine::AudioSourceContext {
                project_generation: 0,
                editor_revision: 1,
            };
            let mut current = session
                .publish_resident_snapshot(
                    context,
                    &mut sink,
                    sampler_export::Admission::default(),
                    None,
                )
                .unwrap();
            let captured = Snapshot {
                source_origin: current.source_origin,
                prepared_context: current.prepared_context,
                submission: None,
                first_submission: None,
                loop_predecessor: None,
                recording_delay: None,
                file_sources: current.file_sources.clone(),
                prepared: Arc::clone(&current.prepared),
                continues: None,
                resources: current.resources.capture_on_control(bytes).unwrap(),
                inputs: current.inputs.clone(),
            };
            let region = hex_project::LoopRegion::new(0, 23_415, true).unwrap();
            let runtime = hex_engine::SessionPlayback::prepare_section_arrangement_preroll(
                Arc::clone(&captured.prepared),
                Some(&captured.resources),
                region,
                0,
                &AtomicBool::new(false),
            )
            .unwrap();
            let playback = Playback::from_interactive_arrangement_preroll(runtime).unwrap();
            assert!(
                playback
                    .accounted_session_runtime_bytes_on_control()
                    .unwrap()
                    > runtime_allowance(&captured.prepared, Default::default()).unwrap(),
                "fixture must catch canonical quote reuse"
            );
            let accepted = session
                .publish_resident_seek(
                    &captured,
                    session.project(),
                    &mut current,
                    playback,
                    ResidentPublishContext {
                        sink: &mut sink,
                        admission: sampler_export::Admission::default(),
                        metadata: ResidentPublicationMetadata {
                            source_origin: crate::service::ResidentSourceOrigin::Unknown,
                            clip_preview: None,
                            context,
                            device_preview: None,
                            tuning_preview: None,
                            seek_request: Some(1),
                            stopped_restore: false,
                            computer_keyboard_request: None,
                            gain_recording_track: None,
                            requires_preroll: false,
                        },
                        policy: ResidentPublicationPolicy::QuantizedSeekWhenReady {
                            fence: ResidentFreshRuntimeFence {
                                output_identity: 1,
                                active_audio_revision: 1,
                                route_generation: 0,
                                admitted_command_ticket: 0,
                                output_fault_epoch: 0,
                                consumed_stop_generation: 0,
                            },
                            quantization: hex_engine::LaunchQuantization::Quarter,
                        },
                    },
                    &AtomicBool::new(false),
                )
                .unwrap();
            assert!(matches!(
                accepted,
                ResidentPublicationAcceptance::OfflineRetained
            ));
            assert_eq!(
                sink.pending.as_ref().unwrap().0.section_loop(),
                Some(region)
            );
            assert!(session.project().loop_region().is_none());
            assert_eq!(observed.accepted.lock().unwrap().len(), 2);
        })
        .unwrap()
        .join()
        .unwrap();
}

fn session_with_paused_instrument(
    rate: u32,
    state: hex_lattice_contract::NativeDeviceState,
) -> (Session, hex_project::TrackId) {
    let capacity = 3 * hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES;
    let mut session = Session::new(rate, 8, 1024)
        .unwrap()
        .with_native_reservation(crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: capacity,
                max_construction_peak_bytes: capacity,
            },
            max_scan_frames: 1024,
        })
        .unwrap();
    let Created::Track(track) = session
        .command(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "keys".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state,
            },
        ))
        .unwrap()
    else {
        panic!("track");
    };
    session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Effect,
                hex_lattice_contract::DeviceTypeId::from_static("hex.limiter"),
            )
            .unwrap(),
        }))
        .unwrap();
    (session, track)
}

#[test]
fn resident_publication_charges_large_pause_graph_separately() {
    use hex_devices::delay;
    use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
    let state = hex_project::test_instrument_state().unwrap();
    let (mut session, track) = session_with_paused_instrument(44_100, state);
    // Below 64 bpm, live Delay still needs the full 16-second history.
    // Keep one graph below 192 MiB and the two independent graphs above it.
    session
        .command(Command::from(hex_project::TrackCommand::SetProjectTempo {
            tempo: hex_project::Tempo::new(60_000_000).unwrap(),
        }))
        .unwrap();
    let delay = delay::DEFINITION
        .patch_parameter(
            &delay::DEFINITION.default_state().unwrap(),
            delay::FREEZE,
            ParameterValue::Bool(true),
        )
        .unwrap();
    for _ in 0..9 {
        session
            .command(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: delay.clone(),
            }))
            .unwrap();
    }
    let mut sink = OfflineSink {
        observed: Arc::new(Observed::default()),
        pending: None,
    };
    let context = hex_engine::AudioSourceContext {
        project_generation: 0,
        editor_revision: 12,
    };
    let storage = &mut session.native_reservation.as_mut().unwrap().storage;
    let original = *storage;
    storage.max_retained_bytes = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES;
    assert!(matches!(
        session.publish_resident_snapshot(
            context,
            &mut sink,
            sampler_export::Admission::default(),
            None
        ),
        Err(SessionError::NativeResource(
            hex_engine::native_device_resources::ResourcePreparationError::Storage(
                hex_engine::AudioStorageError::ReservationExceeded
            )
        ))
    ));
    assert!(sink.pending.is_none());
    session.native_reservation.as_mut().unwrap().storage = original;
    let current = session
        .publish_resident_snapshot(
            context,
            &mut sink,
            sampler_export::Admission::default(),
            None,
        )
        .unwrap();
    let bytes = sink
        .pending
        .as_ref()
        .unwrap()
        .0
        .accounted_session_runtime_bytes_on_control()
        .unwrap();
    assert!(
        bytes > hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
        "{bytes}"
    );
    assert!(
        bytes
            <= runtime_allowance(
                &current.prepared,
                current.inputs.allowance(&current).unwrap()
            )
            .unwrap()
    );
}

#[test]
fn resident_keyboard_publication_admits_and_replaces_the_paused_route() {
    use hex_engine::playback::PlaybackCommand;
    use hex_lattice_contract::{DeviceTypeId, ParameterId, ParameterValue};
    use hex_live_input::ComputerKeyboardInput;

    let class = hex_engine::NativeDeviceClass::Instrument;
    let state = hex_engine::default_native_device_state_for_class(
        class,
        DeviceTypeId::from_static("hex.instrument.operator"),
    )
    .unwrap();
    let state = hex_engine::patch_native_device_parameter_for_class(
        class,
        &state,
        ParameterId::from_static(20_001),
        ParameterValue::Bool(true),
    )
    .unwrap();

    let (session, track) = session_with_paused_instrument(48_000, state);
    let mut sink = OfflineSink {
        observed: Arc::new(Observed::default()),
        pending: None,
    };
    let context = hex_engine::AudioSourceContext {
        project_generation: 0,
        editor_revision: 2,
    };
    let mut current = session
        .publish_resident_snapshot(
            context,
            &mut sink,
            sampler_export::Admission::default(),
            None,
        )
        .unwrap();
    let quote = Playback::paused_source_monitor_allowance_on_control(
        &current.prepared,
        Some(&current.resources),
    )
    .unwrap();
    assert!(current.prepared.has_arrangement_mutable_instruments());
    assert!(quote > 0);
    let original = sink
        .pending
        .as_ref()
        .unwrap()
        .0
        .accounted_session_runtime_bytes_on_control()
        .unwrap();
    assert!(current.inputs.keyboard.is_none());
    let ordinary_graph = Playback::try_from_prepared_with_device_resources(
        Arc::clone(&current.prepared),
        &current.resources,
    )
    .unwrap();
    let added = original
        - ordinary_graph
            .accounted_session_runtime_bytes_on_control()
            .unwrap();
    assert!(
        (1..=quote).contains(&added),
        "the initial publication charges its private route"
    );
    let latency = current.prepared.arrangement().main_latency_frames() as usize;
    assert!(latency > 0);

    let first = Arc::new(ComputerKeyboardInput::default());
    let next = Arc::new(ComputerKeyboardInput::default());
    for (request_id, input) in [(1, &first), (2, &next)] {
        let metadata = ResidentPublicationMetadata {
            computer_keyboard_request: Some(request_id),
            ..canonical_metadata(&current, context)
        };
        let mut selected = current.inputs.clone();
        selected.keyboard = Some((track, Arc::clone(input)));
        session
            .publish_resident_runtime_inputs(
                &mut current,
                ResidentPublishContext {
                    sink: &mut sink,
                    admission: sampler_export::Admission::default(),
                    metadata,
                    policy: ResidentPublicationPolicy::InheritRuntime,
                },
                selected,
                Some(RequiredInput::Keyboard),
            )
            .unwrap();
        assert_eq!(current.inputs.version, request_id);
        let playback = &mut sink.pending.as_mut().unwrap().0;
        assert!(
            playback
                .accounted_session_runtime_bytes_on_control()
                .unwrap()
                > original
        );
        playback.apply(PlaybackCommand::Play);
        playback.render(&mut [[0.0; 2]; 4]).unwrap();
        playback.apply(PlaybackCommand::Pause);
        let mut output = vec![[0.0; 2]; latency + 128];
        playback.render(&mut output).unwrap();
        assert!(output.iter().all(|frame| *frame == [0.0; 2]));
        input.set_key(0, Some((60, 100, request_id))).unwrap();
        playback.render(&mut output).unwrap();
        assert!(output[..latency].iter().all(|frame| *frame == [0.0; 2]));
        assert!(output[latency..].iter().any(|frame| *frame != [0.0; 2]));
        assert_eq!(playback.position(), 4);
    }
    assert!(first.is_cancelled());
    assert!(!next.is_cancelled());
}

#[test]
fn captured_seek_refuses_a_later_accepted_input_selection_at_the_same_project_revision() {
    let observed = Arc::new(Observed::default());
    let mut sink = OfflineSink {
        observed: Arc::clone(&observed),
        pending: None,
    };
    let bytes = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES
        .checked_mul(3)
        .unwrap();
    let mut session = Session::new(48_000, 8, 1024)
        .unwrap()
        .with_native_reservation(crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: bytes,
                max_construction_peak_bytes: bytes,
            },
            max_scan_frames: 1024,
        })
        .unwrap();
    let Created::Track(track) = session
        .command(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "keys".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("track")
    };
    let context = hex_engine::AudioSourceContext {
        project_generation: 0,
        editor_revision: 1,
    };
    let mut current = session
        .publish_resident_snapshot(
            context,
            &mut sink,
            sampler_export::Admission::default(),
            None,
        )
        .unwrap();
    let (results, receiver) = mpsc::sync_channel(4);
    let mut lane = resident_seek::Lane::new(ArrangementSeekWorker::new().unwrap(), results);
    let intent = ResidentArrangementSeekIntent {
        note_chase: hex_engine::NoteChase::On,
        history: crate::service::ResidentSeekHistory::Fresh,
        request_id: 1,
        project_generation: 0,
        project_revision: 1,
        destination_frame: 129,
        start_playing: true,
        section: None,
        locator_quantization: None,
        fence: ResidentFreshRuntimeFence {
            output_identity: 1,
            active_audio_revision: 1,
            route_generation: 0,
            admitted_command_ticket: 0,
            output_fault_epoch: 0,
            consumed_stop_generation: 0,
        },
        device_preview: None,
        tuning_preview: None,
        cancelled: Arc::new(AtomicBool::new(false)),
    };
    lane.submit(
        intent,
        &session,
        &current,
        &sink,
        sampler_export::Admission::default(),
        context,
    )
    .unwrap();
    // Canonical control deliberately does not drive the result until after accepting the
    // new physical selection. No scheduler timing or worker-idle inference establishes this cut.
    let input = Arc::new(hex_live_input::ComputerKeyboardInput::default());
    input.set_key(0, Some((60, 100, 1))).unwrap();
    let mut selected = current.inputs.clone();
    selected.keyboard = Some((track, Arc::clone(&input)));
    let metadata = ResidentPublicationMetadata {
        source_origin: crate::service::ResidentSourceOrigin::Unknown,
        clip_preview: None,
        context,
        device_preview: None,
        tuning_preview: None,
        seek_request: None,
        stopped_restore: false,
        computer_keyboard_request: Some(2),
        gain_recording_track: None,
        requires_preroll: false,
    };
    session
        .publish_resident_runtime_inputs(
            &mut current,
            ResidentPublishContext {
                sink: &mut sink,
                admission: sampler_export::Admission {
                    seeks: Some(&lane),
                    ..Default::default()
                },
                metadata,
                policy: ResidentPublicationPolicy::InheritRuntime,
            },
            selected,
            Some(RequiredInput::Keyboard),
        )
        .unwrap();
    assert_eq!(current.inputs.version, 1);
    let deadline = std::time::Instant::now() + crate::test_wait::HANG_BOUND;
    let result = loop {
        lane.drive(
            &session,
            Some(&mut current),
            Some(&mut sink),
            sampler_export::Admission::default(),
            context,
        );
        if let Ok(result) = receiver.try_recv() {
            break result;
        }
        assert!(std::time::Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    };
    assert!(result.result.unwrap_err().contains("seek target changed"));
    assert_eq!(
        observed.seek_attempts.load(Ordering::Acquire),
        0,
        "stale result never reaches output admission"
    );
    assert!(!input.is_cancelled());
    assert_eq!(current.inputs.version, 1);
    // Likewise a worker result from a previously accepted preview cannot replace a newer
    // accepted preview, even while canonical project revision and physical input are equal.
    let mut current = Some(current);
    let mut preview = None;
    let draft = crate::device_gesture::GestureSnapshot {
        track_gains: None,
        touched_parameters: crate::device_gesture::TouchedParameters::default(),
        manual_edit: false,
        key: crate::device_gesture::GestureKey {
            generation: 0,
            token: 1,
        },
        target: crate::device_gesture::GestureTarget::TrackGain { track },
        sequence: 1,
        value: crate::device_gesture::ParameterValue::Float(0.5),
        secondary_value: None,
        parameters: None,
        creation: None,
        plugin_value: None,
    };
    resident_preview::device_operation(
        &mut session,
        crate::device_gesture::GesturePreparation::Preview(draft),
        context,
        resident_preview::PreviewTarget {
            current: &mut current,
            preview: &mut preview,
            sink: &mut sink,
            admission: sampler_export::Admission::default(),
        },
    )
    .unwrap();
    let identity = preview.as_ref().unwrap().device_identity().unwrap();
    let intent = ResidentArrangementSeekIntent {
        note_chase: hex_engine::NoteChase::On,
        history: crate::service::ResidentSeekHistory::Fresh,
        request_id: 2,
        project_generation: 0,
        project_revision: 1,
        destination_frame: 129,
        start_playing: true,
        section: None,
        locator_quantization: None,
        fence: ResidentFreshRuntimeFence {
            output_identity: 1,
            active_audio_revision: 1,
            route_generation: 0,
            admitted_command_ticket: 0,
            output_fault_epoch: 0,
            consumed_stop_generation: 0,
        },
        device_preview: Some(identity),
        tuning_preview: None,
        cancelled: Arc::new(AtomicBool::new(false)),
    };
    lane.submit(
        intent,
        &session,
        current.as_ref().unwrap(),
        &sink,
        sampler_export::Admission {
            preview: preview.as_ref(),
            ..Default::default()
        },
        context,
    )
    .unwrap();
    resident_preview::device_operation(
        &mut session,
        crate::device_gesture::GesturePreparation::Preview(
            crate::device_gesture::GestureSnapshot {
                sequence: 2,
                value: crate::device_gesture::ParameterValue::Float(0.25),
                ..draft
            },
        ),
        context,
        resident_preview::PreviewTarget {
            current: &mut current,
            preview: &mut preview,
            sink: &mut sink,
            admission: sampler_export::Admission {
                seeks: Some(&lane),
                ..Default::default()
            },
        },
    )
    .unwrap();
    let deadline = std::time::Instant::now() + crate::test_wait::HANG_BOUND;
    let result = loop {
        lane.drive(
            &session,
            current.as_mut(),
            Some(&mut sink),
            sampler_export::Admission {
                preview: preview.as_ref(),
                ..Default::default()
            },
            context,
        );
        if let Ok(result) = receiver.try_recv() {
            break result;
        }
        assert!(std::time::Instant::now() < deadline);
        crate::test_wait::pause();
    };
    assert!(result.result.unwrap_err().contains("seek target changed"));
    assert_eq!(observed.seek_attempts.load(Ordering::Acquire), 0);
    assert_eq!(
        preview
            .as_ref()
            .unwrap()
            .device_identity()
            .unwrap()
            .sequence,
        2
    );
    assert_eq!(current.as_ref().unwrap().inputs.version, 1);
    assert!(!input.is_cancelled());
    drop(lane); // The existing worker joins before its exact captured anchors retire.
}

fn wait_for_seek(service: &Service) -> ResidentArrangementSeekResult {
    let deadline = std::time::Instant::now() + crate::test_wait::HANG_BOUND;
    loop {
        if let Some(result) = service.try_resident_arrangement_seek_result() {
            return result;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "native scalar seek result did not arrive"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn locator_checkpoint_keeps_seek_preparation_and_terminals_ordered() {
    for (stale, cancelled, conflict, shutdown) in [
        (false, false, false, false),
        (true, false, false, false),
        (false, true, false, false),
        (false, false, true, false),
        (false, false, false, true),
    ] {
        check_locator_checkpoint_seek(stale, cancelled, conflict, shutdown);
    }
}

fn check_locator_checkpoint_seek(stale: bool, cancelled: bool, conflict: bool, shutdown: bool) {
    let files = sampler_export::tests::Files::new(false);
    let journal = files
        .source()
        .parent()
        .unwrap()
        .join("locator-seek.hex-journal");
    let observed = Arc::new(Observed::default());
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
    let mut service = Service::with_audio_sink_and_native_reservation(
        16,
        8_000_000,
        Some(journal.clone()),
        Box::new(OfflineSink {
            observed: Arc::clone(&observed),
            pending: None,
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
            max_scan_frames: 8_000_000,
        },
    )
    .unwrap();
    let next = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    };
    next();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "source".into(),
            },
        )))
        .unwrap();
    let added = next();
    assert!(added.error.is_none());
    let until = std::time::Instant::now() + crate::test_wait::HANG_BOUND;
    while hex_storage::load_journal(&journal).ok().as_ref() != Some(added.state.project.as_ref()) {
        assert!(
            std::time::Instant::now() < until,
            "setup journal did not settle"
        );
        thread::yield_now();
    }
    let (entered_tx, entered) = mpsc::sync_channel(1);
    let (release, release_rx) = mpsc::sync_channel(1);
    super::super::recovery::install_checkpoint_gate(journal.clone(), entered_tx, release_rx);
    service
        .submit(Request::Edit(Command::from(
            hex_project::SectionCommand::AddArrangementLocator { frame: 129 },
        )))
        .unwrap();
    entered.recv_timeout(Duration::from_millis(500)).unwrap();
    let view = service.try_arrangement_edit_view().unwrap();
    let state = view.state.upgrade().unwrap();
    let locator = state.project.arrangement_locators().first().unwrap();
    assert_eq!(locator.frame(), 129);
    let first = next();
    assert!(matches!(first.created, Some(Created::ArrangementLocator(id)) if id == locator.id()));
    assert_eq!(first.state.revision, state.revision);
    if conflict {
        std::fs::write(&journal, b"another writer's journal").unwrap();
    }
    service
        .submit_resident_arrangement_seek(ResidentArrangementSeekIntent {
            note_chase: hex_engine::NoteChase::On,
            history: ResidentSeekHistory::Fresh,
            request_id: 1,
            project_generation: view.project_generation,
            project_revision: state.revision + u64::from(stale),
            destination_frame: locator.frame(),
            start_playing: true,
            section: None,
            locator_quantization: None,
            fence: ResidentFreshRuntimeFence {
                output_identity: 1,
                active_audio_revision: 1,
                route_generation: 0,
                admitted_command_ticket: 0,
                output_fault_epoch: 0,
                consumed_stop_generation: 0,
            },
            device_preview: None,
            tuning_preview: None,
            cancelled: Arc::new(AtomicBool::new(cancelled)),
        })
        .unwrap();
    let second = next();
    assert_eq!(second.state.revision, state.revision);
    assert!(second.created.is_none());
    assert_eq!(second.error.is_some(), stale || cancelled);
    let deadline = std::time::Instant::now() + Duration::from_millis(250);
    let result = loop {
        if let Some(result) = service.try_resident_arrangement_seek_result() {
            break Some(result);
        }
        if std::time::Instant::now() >= deadline {
            break None;
        }
        thread::yield_now();
    };
    if !stale && !cancelled && !conflict && !shutdown {
        service
            .submit(Request::NewWithAudioMode {
                mode: DocumentAudioMode::Resident,
                reservation: None,
            })
            .unwrap();
        assert!(
            service.try_event().is_err(),
            "NewProject must fence held checkpoint"
        );
    }
    if shutdown {
        assert!(service.shutdown(Duration::from_millis(20)).is_err());
        release.send(()).unwrap();
        service.shutdown(crate::test_wait::HANG_BOUND).unwrap();
        assert_eq!(hex_storage::load_journal(&journal).unwrap(), *state.project);
        assert!(result.is_some(), "seek result must precede shutdown");
        return;
    }
    release.send(()).unwrap();
    let result = result.expect("seek should finish preparation while checkpoint is held");
    assert_eq!(result.request_id, 1);
    assert_eq!(result.project_generation, view.project_generation);
    assert_eq!(result.project_revision, state.revision + u64::from(stale));
    let error = result.result.unwrap_err();
    if stale || cancelled {
        assert!(error.contains("target changed or was cancelled"), "{error}");
        assert_eq!(observed.seek_attempts.load(Ordering::Acquire), 0);
    } else {
        assert!(error.contains("fixture has no fresh output"), "{error}");
        assert_eq!(observed.seek_attempts.load(Ordering::Acquire), 1);
    }
    if conflict {
        let failure = next();
        assert!(!failure.request_complete && failure.recovery_failure.is_some());
        assert_eq!(
            std::fs::read(&journal).unwrap(),
            b"another writer's journal"
        );
    } else if !stale && !cancelled {
        let replacement = next();
        assert!(replacement.project_replaced);
        assert!(replacement.state.project.arrangement_locators().is_empty());
        assert_eq!(hex_storage::load_journal(&journal).unwrap(), *state.project);
    }
}

#[test]
fn switch_rebase_reports_refusal_replacement_and_cancellation_without_a_new_preview() {
    let observed = Arc::new(Observed::default());
    let mut audio = OfflineSink {
        observed: Arc::clone(&observed),
        pending: None,
    };
    let source = ResidentGraphSubmission {
        context: hex_engine::AudioSourceContext {
            project_generation: 1,
            editor_revision: 5,
        },
        output_identity: 4,
        audio_revision: 9,
    };
    let submission = ResidentRuntimeLoop {
        source_origin: ResidentSourceOrigin::Unknown,
        output_identity: source.output_identity,
        audio_revision: source.audio_revision,
        source_context: Some(source.context),
        section_loop: None,
    };
    for (readiness, cancelled, reason) in [
        (
            ResidentPublicationReadiness::Refused {
                submission,
                applied_revision: 8,
                publication_in_flight: false,
            },
            false,
            "track switch publication refused",
        ),
        (
            ResidentPublicationReadiness::Pending {
                submission: ResidentRuntimeLoop {
                    output_identity: 5,
                    ..submission
                },
                applied_revision: 8,
                publication_in_flight: true,
            },
            false,
            "audio output changed",
        ),
        (
            ResidentPublicationReadiness::Applied {
                submission,
                publication_in_flight: false,
            },
            true,
            "source changed",
        ),
    ] {
        *observed.readiness.lock().unwrap() = Some(readiness);
        let wake = crate::service::WakeSignal::default();
        let error = crate::service::publication_wait::wait_for_switch_rebase(
            &mut audio,
            source,
            &wake,
            || cancelled,
        )
        .unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
    }
    assert!(observed.publications.lock().unwrap().is_empty());
}

fn resident_eq_drag(
    state: hex_lattice_contract::NativeDeviceState,
) -> (Service, Arc<Observed>, Event) {
    let observed = Arc::new(Observed::default());
    observed.auto_output_identity.store(1, Ordering::Release);
    let sink = OfflineSink {
        observed: Arc::clone(&observed),
        pending: None,
    };
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        1024,
        None,
        Box::new(sink),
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
    let next = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .expect("service event")
    };
    let _initial = next();

    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "eq track".into(),
            },
        )))
        .unwrap();
    let track_event = next();
    let track = track_event.state.project.tracks()[0].id();

    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            },
        )))
        .unwrap();
    let dev_event = next();
    (service, observed, dev_event)
}

#[test]
fn pending_solo_preserves_eq_creation_until_its_final_drag_position() {
    check_eq_release_after_solo(false);
}

#[test]
fn eq_release_after_solo_waits_for_retained_observations() {
    check_eq_release_after_solo(true);
}

#[test]
fn repeated_solo_waits_for_retained_observations() {
    let (service, observed, initial) =
        resident_eq_drag(hex_devices::eq::EqState::default().encode().unwrap());
    let track = initial.state.project.tracks()[0].id();
    for soloed in [true, false, true, false] {
        // The editor still holds the audible views of the previous presses.
        observed
            .retained_observation_polls
            .store(2, Ordering::Release);
        service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::IsolateSoloTracks {
                    tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
                },
            )))
            .unwrap();
        let event = service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap();
        assert!(event.error.is_none(), "{:?}", event.error);
        assert_eq!(event.state.project.track(track).unwrap().soloed(), soloed);
    }
}

fn check_eq_release_after_solo(release_immediately: bool) {
    use crate::device_gesture::{EqNodeCreationSnapshot, GestureKey, GestureRequest};
    use hex_devices::eq::{Node, NodeId};

    let (service, observed, initial) =
        resident_eq_drag(hex_devices::eq::EqState::default().encode().unwrap());
    let track = initial.state.project.tracks()[0].id();
    let entry = &initial.state.project.tracks()[0].devices()[0];
    let device = entry.id();
    let next_id = initial.state.project.next_identity();
    let key = GestureKey {
        generation: 0,
        token: 1,
    };
    let snapshot = |frequency| {
        let node = Node::new(NodeId::new(next_id).unwrap(), frequency, 3.0, 0).unwrap();
        EqNodeCreationSnapshot::new(node, entry.active_variant(), next_id).unwrap()
    };
    let submit = |request| {
        service.submit(request).unwrap();
        let event = service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap();
        assert!(event.error.is_none(), "{:?}", event.error);
        let ack = event.gesture_ack.as_ref().expect("held EQ creation");
        assert_eq!(ack.key, key);
        assert!(ack.accepted, "{:?}", ack.reason);
        event
    };
    submit(Request::device_gesture(GestureRequest::BeginEqCreation {
        key,
        device,
        snapshot: snapshot(500.0),
    }));
    let drag = submit(Request::device_gesture(GestureRequest::ChangeEqCreation {
        key,
        sequence: 1,
        snapshot: snapshot(750.0),
    }));
    *observed.pending_switch_polls.lock().unwrap() = Some((drag.state.revision + 1, 2));
    let solo = submit(Request::Edit(Command::from(
        hex_project::TrackCommand::ToggleSolo {
            track,
            exclusive: true,
        },
    )));
    assert!(solo.state.project.track(track).unwrap().soloed());
    assert_eq!(
        solo.state.project.device(device).unwrap().state(),
        entry.state()
    );
    assert_eq!(
        solo.device_preview.unwrap().identity.canonical_revision,
        solo.state.revision
    );
    if release_immediately {
        // The editor still holds the old audible view, the switch and its rebased preview.
        observed
            .retained_observation_polls
            .store(2, Ordering::Release);
    } else {
        submit(Request::device_gesture(GestureRequest::ChangeEqCreation {
            key,
            sequence: 2,
            snapshot: snapshot(1200.0),
        }));
    }
    let release = submit(Request::device_gesture(GestureRequest::CommitEqCreation {
        key,
        sequence: if release_immediately { 2 } else { 3 },
        snapshot: snapshot(1200.0),
    }));
    assert!(release.state.project.track(track).unwrap().soloed());
    let eq = hex_devices::eq::EqState::from_editor(
        release.state.project.device(device).unwrap().state(),
    )
    .unwrap();
    assert_eq!(
        eq.node(NodeId::new(next_id).unwrap()).unwrap().frequency_hz,
        1200.0
    );
    assert_eq!(release.state.revision, solo.state.revision + 1);
    assert!(release.device_preview.is_none());
    let history = |request| {
        service.submit(request).unwrap();
        let event = service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap();
        assert!(event.error.is_none(), "{:?}", event.error);
        assert!(event.state.project.track(track).unwrap().soloed());
        event
    };
    let undo = history(Request::Undo);
    assert_eq!(
        undo.state.project.device(device).unwrap().state(),
        entry.state()
    );
    let redo = history(Request::Redo);
    assert_eq!(
        redo.state.project.device(device).unwrap().state(),
        release.state.project.device(device).unwrap().state()
    );
}

#[test]
fn resident_paired_drag_skips_unchanged_publications_handles_retry_lost_output_and_interleaved_solo_mute()
 {
    use crate::device_gesture::{
        GestureClient, GestureRequest, ParameterPairValue, ParameterValue,
    };

    let (mut service, observed, dev_event) =
        resident_eq_drag(hex_devices::eq::test_support::banded_state());
    let next = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    };
    let track = dev_event.state.project.tracks()[0].id();
    let device = dev_event.state.project.tracks()[0].devices()[0].id();
    let original_state = dev_event
        .state
        .project
        .device(device)
        .unwrap()
        .state()
        .clone();
    let first = hex_devices::eq::test_support::frequency(0, 3);
    let second = hex_devices::eq::test_support::gain(0, 3);
    let initial_pair = ParameterPairValue {
        first: hex_engine::native_device_parameter(&original_state, first).unwrap(),
        second: hex_engine::native_device_parameter(&original_state, second).unwrap(),
    };
    let pair_a = ParameterPairValue {
        first: ParameterValue::Float(635.8688),
        second: ParameterValue::Float(-9.05508),
    };
    let pair_b = ParameterPairValue {
        first: ParameterValue::Float(1_400.0),
        second: ParameterValue::Float(4.5),
    };

    let mut client = GestureClient::default();
    let key = client
        .begin_pair(0, device, first, second, initial_pair)
        .unwrap();
    let begin_req = client.next_request().unwrap();
    client.mark_submitted();
    service.submit(Request::device_gesture(begin_req)).unwrap();
    let begin_ev = next();
    assert!(begin_ev.gesture_ack.as_ref().unwrap().accepted);
    assert!(client.acknowledge(begin_ev.gesture_ack.as_ref().unwrap()));

    let pubs_before = observed.publications.lock().unwrap().len();
    let preps_before = observed.effect_compilations.load(Ordering::Acquire);

    // First ChangePair prepares and publishes exactly once.
    client.change_pair(pair_a).unwrap();
    let first_change = client.next_request().unwrap();
    client.mark_submitted();
    service
        .submit(Request::device_gesture(first_change))
        .unwrap();
    let first_ev = next();
    assert!(first_ev.gesture_ack.as_ref().unwrap().accepted);
    assert!(client.acknowledge(first_ev.gesture_ack.as_ref().unwrap()));
    assert_eq!(observed.publications.lock().unwrap().len(), pubs_before + 1);
    assert_eq!(
        observed.effect_compilations.load(Ordering::Acquire),
        preps_before + 1
    );

    // Client burst of identical pointer samples queues zero requests and zero publications.
    for _ in 0..15 {
        client.change_pair(pair_a).unwrap();
        assert_eq!(client.next_request(), None);
    }
    assert_eq!(observed.publications.lock().unwrap().len(), pubs_before + 1);
    assert_eq!(
        observed.effect_compilations.load(Ordering::Acquire),
        preps_before + 1
    );

    // Direct worker duplicate ChangePair burst also produces zero preparations/publications.
    for seq in 2..=6 {
        service
            .submit(Request::device_gesture(GestureRequest::ChangePair {
                key,
                sequence: seq,
                value: pair_a,
            }))
            .unwrap();
        let dup_ev = next();
        let ack = dup_ev.gesture_ack.as_ref().unwrap();
        assert!(ack.accepted);
        assert_eq!(ack.sequence, seq);
        assert_eq!(
            dup_ev.device_preview.as_ref().unwrap().identity.sequence,
            1,
            "unchanged worker skip preserves the actual published audio preview identity"
        );
    }
    assert_eq!(observed.publications.lock().unwrap().len(), pubs_before + 1);
    assert_eq!(
        observed.effect_compilations.load(Ordering::Acquire),
        preps_before + 1
    );

    // Interleave unchanged-value drag samples with Solo and Mute: no queued preview backlog.
    for _ in 0..10 {
        client.change_pair(pair_a).unwrap();
        assert_eq!(client.next_request(), None);
    }
    let (entered, preview_revision) = std::sync::mpsc::sync_channel(1);
    let (resume, release) = std::sync::mpsc::sync_channel(1);
    *observed.hold_next_device_preview.lock().unwrap() = Some(HeldPreview {
        entered,
        resume: release,
    });
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleSolo {
                track,
                exclusive: true,
            },
        )))
        .unwrap();
    let revision = preview_revision
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap();
    let committed_view = service.try_track_switch_view();
    let terminal_pending = matches!(
        service.try_event(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    );
    resume.send(()).unwrap();
    let committed_view = committed_view.expect("committed switch precedes the rebuilt preview");
    assert_eq!(committed_view.revision, revision);
    assert!(
        committed_view
            .tracks
            .iter()
            .any(|item| item.track == track && item.soloed)
    );
    assert!(terminal_pending);
    let solo_ev = next();
    assert_eq!(solo_ev.state.revision, revision);
    assert!(solo_ev.error.is_none());
    assert!(solo_ev.state.project.track(track).unwrap().soloed());
    assert!(solo_ev.device_preview.is_some());
    assert_eq!(
        solo_ev
            .device_preview
            .as_ref()
            .unwrap()
            .identity
            .canonical_revision,
        solo_ev.state.revision
    );

    for _ in 0..10 {
        client.change_pair(pair_a).unwrap();
        assert_eq!(client.next_request(), None);
    }
    // The output accepts the canonical switch, then holds its publication
    // reservation for two control polls before it can admit the rebased EQ.
    *observed.pending_switch_polls.lock().unwrap() = Some((solo_ev.state.revision + 1, 2));
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleMute(track),
        )))
        .unwrap();
    let mute_ev = next();
    assert!(mute_ev.error.is_none());
    assert!(mute_ev.state.project.track(track).unwrap().muted());
    let ack = mute_ev.gesture_ack.as_ref().expect("rebased EQ gesture");
    assert!(
        ack.accepted,
        "paired EQ was cancelled by its own pending switch: {:?}",
        ack.reason
    );
    assert!(mute_ev.device_preview.is_some());

    // After Solo/Mute rebase, an unchanged direct ChangePair at the rebased revision still skips.
    let pubs_after_switches = observed.publications.lock().unwrap().len();
    let preps_after_switches = observed.effect_compilations.load(Ordering::Acquire);
    service
        .submit(Request::device_gesture(GestureRequest::ChangePair {
            key,
            sequence: 7,
            value: pair_a,
        }))
        .unwrap();
    let post_rebase_dup = next();
    assert!(post_rebase_dup.gesture_ack.as_ref().unwrap().accepted);
    assert_eq!(
        observed.publications.lock().unwrap().len(),
        pubs_after_switches
    );
    assert_eq!(
        observed.effect_compilations.load(Ordering::Acquire),
        preps_after_switches
    );

    // Refused callback readiness forces retry preparation and publication for the same pair.
    *observed.readiness.lock().unwrap() = Some(ResidentPublicationReadiness::Refused {
        submission: ResidentRuntimeLoop {
            source_origin: ResidentSourceOrigin::Unknown,
            output_identity: 1,
            audio_revision: 999,
            source_context: Some(hex_engine::AudioSourceContext {
                project_generation: 0,
                editor_revision: mute_ev.state.revision,
            }),
            section_loop: None,
        },
        applied_revision: 1,
        publication_in_flight: false,
    });
    service
        .submit(Request::device_gesture(GestureRequest::ChangePair {
            key,
            sequence: 8,
            value: pair_a,
        }))
        .unwrap();
    let retry_ev = next();
    assert!(retry_ev.gesture_ack.as_ref().unwrap().accepted);
    assert_eq!(
        observed.publications.lock().unwrap().len(),
        pubs_after_switches + 1
    );
    assert_eq!(
        observed.effect_compilations.load(Ordering::Acquire),
        preps_after_switches + 1
    );

    // Lost/replaced audio output forces preparation and publication onto the new output.
    observed.auto_output_identity.store(2, Ordering::Release);
    *observed.readiness.lock().unwrap() = Some(ResidentPublicationReadiness::Idle {
        output_identity: 2,
        applied_revision: 0,
        publication_in_flight: false,
    });
    service
        .submit(Request::device_gesture(GestureRequest::ChangePair {
            key,
            sequence: 9,
            value: pair_a,
        }))
        .unwrap();
    let new_output_ev = next();
    assert!(new_output_ev.gesture_ack.as_ref().unwrap().accepted);
    assert_eq!(
        observed.publications.lock().unwrap().len(),
        pubs_after_switches + 2
    );
    assert_eq!(
        observed.effect_compilations.load(Ordering::Acquire),
        preps_after_switches + 2
    );

    // Changed value prepares/publishes and CommitPair settles canonical state & Undo/Redo.
    service
        .submit(Request::device_gesture(GestureRequest::ChangePair {
            key,
            sequence: 10,
            value: pair_b,
        }))
        .unwrap();
    let changed_ev = next();
    assert!(changed_ev.gesture_ack.as_ref().unwrap().accepted);
    assert_eq!(
        observed.publications.lock().unwrap().len(),
        pubs_after_switches + 3
    );

    service
        .submit(Request::device_gesture(GestureRequest::CommitPair {
            key,
            sequence: 11,
            manual_edit: true,
            value: pair_b,
        }))
        .unwrap();
    let commit_ev = next();
    assert!(commit_ev.gesture_ack.as_ref().unwrap().accepted);
    let committed_state = commit_ev.state.project.device(device).unwrap().state();
    assert_eq!(
        hex_engine::native_device_parameter(committed_state, first).unwrap(),
        pair_b.first
    );
    assert_eq!(
        hex_engine::native_device_parameter(committed_state, second).unwrap(),
        pair_b.second
    );

    service.submit(Request::Undo).unwrap();
    let undo_ev = next();
    assert_eq!(
        undo_ev.state.project.device(device).unwrap().state(),
        &original_state
    );
    service.submit(Request::Redo).unwrap();
    let redo_ev = next();
    assert_eq!(
        hex_engine::native_device_parameter(
            redo_ev.state.project.device(device).unwrap().state(),
            first,
        )
        .unwrap(),
        pair_b.first
    );

    service.shutdown(crate::test_wait::HANG_BOUND).unwrap();
}

#[test]
fn eq_live_parameter_preview_avoids_graph_swaps_commits_once_cancels_cleanly_and_falls_back() {
    use crate::device_gesture::{
        DeviceParameterSnapshot, EqNodeCreationSnapshot, GestureKey, GestureMachine,
        GestureRequest, GestureTarget, ParameterPairValue, ParameterValue, TouchedParameters,
    };
    use hex_devices::eq::{EqState, Node, NodeId, NodeParameter};
    use hex_project::Created;

    #[derive(Default)]
    struct LivePreviewSink {
        publications: usize,
        live_sets: Vec<hex_engine::NativeTransientBatch>,
        live_clears: usize,
        active_live: Option<GestureKey>,
        next_revision: u64,
    }

    impl WorkerAudioSink for LivePreviewSink {
        fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
            Ok(48_000)
        }
        fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {}
        fn poll(&mut self) {}
        fn close(&mut self) {}
        fn set_live_parameter_preview(
            &mut self,
            _context: hex_engine::AudioSourceContext,
            key: GestureKey,
            batch: hex_engine::NativeTransientBatch,
        ) -> bool {
            self.active_live = Some(key);
            self.live_sets.push(batch);
            true
        }
        fn clear_live_parameter_preview(
            &mut self,
            _context: hex_engine::AudioSourceContext,
            key: GestureKey,
        ) -> bool {
            if self.active_live == Some(key) {
                self.active_live = None;
                self.live_clears += 1;
                true
            } else {
                false
            }
        }
        fn has_live_parameter_preview(&self, key: GestureKey) -> bool {
            self.active_live == Some(key)
        }
        fn publish_resident(
            &mut self,
            _request: ResidentPublicationRequest<'_>,
            _admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
        ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
            self.publications += 1;
            self.next_revision += 1;
            self.active_live = None;
            Ok(ResidentPublicationAcceptance::Submitted {
                output_identity: 1,
                audio_revision: self.next_revision,
            })
        }
    }

    let capacity = 3 * hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES;
    let mut session = Session::new(48_000, 32, 8_000_000)
        .unwrap()
        .with_native_reservation(crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: capacity,
                max_construction_peak_bytes: capacity,
            },
            max_scan_frames: 1024,
        })
        .unwrap();
    let Created::Track(track) = session
        .command(Command::from(hex_project::TrackCommand::AddTrack {
            name: "eq".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let mut eq_state = EqState::default();
    let bell_id = NodeId::new(1).unwrap();
    eq_state.nodes = vec![Node::new(bell_id, 1_000.0, 0.0, 0).unwrap()];
    // Add 9 more nodes so we can construct an oversized (>16 params) snapshot too.
    for raw in 2..=10 {
        eq_state
            .nodes
            .push(Node::new(NodeId::new(raw).unwrap(), 200.0 * raw as f32, 0.0, 0).unwrap());
    }
    eq_state.next_node_id = 11;
    let Created::Device(device) = session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: eq_state.encode().unwrap(),
        }))
        .unwrap()
    else {
        panic!("eq");
    };

    let mut sink = LivePreviewSink::default();
    let mut context = hex_engine::AudioSourceContext {
        project_generation: 0,
        editor_revision: 1,
    };
    let current = session
        .restore_resident_snapshot(
            context,
            &mut sink,
            sampler_export::Admission::default(),
            None,
        )
        .unwrap();
    let mut current = Some(current);
    let mut preview = None;
    let mut machine = GestureMachine::default();
    sink.publications = 0;

    let freq = bell_id.parameter(NodeParameter::Frequency).unwrap();
    let gain = bell_id.parameter(NodeParameter::Gain).unwrap();

    // 1. Continuous EQ pair drag uses zero-swap live preview; Cancel restores with 0 graph swaps.
    let key1 = GestureKey {
        generation: 0,
        token: 1,
    };
    let canonical_before = session.project().snapshot();
    for request in [
        GestureRequest::Begin {
            key: key1,
            target: GestureTarget::DeviceParameterPair {
                device,
                first: freq,
                second: gain,
            },
        },
        GestureRequest::ChangePair {
            key: key1,
            sequence: 1,
            value: ParameterPairValue {
                first: ParameterValue::Float(1_800.0),
                second: ParameterValue::Float(4.5),
            },
        },
        GestureRequest::ChangePair {
            key: key1,
            sequence: 2,
            value: ParameterPairValue {
                first: ParameterValue::Float(2_600.0),
                second: ParameterValue::Float(7.5),
            },
        },
        GestureRequest::Cancel { key: key1 },
    ] {
        let outcome = machine.handle_prepared(&mut session, request, None, 0, |s, op| {
            resident_preview::device_operation(
                s,
                op,
                context,
                resident_preview::PreviewTarget {
                    current: &mut current,
                    preview: &mut preview,
                    sink: &mut sink,
                    admission: sampler_export::Admission::default(),
                },
            )
        });
        assert!(outcome.ack.accepted, "failed: {:?}", outcome.ack.reason);
        assert!(outcome.playback.is_none());
    }
    assert_eq!(
        sink.publications, 0,
        "drag + cancel must perform 0 graph swaps"
    );
    assert_eq!(sink.live_sets.len(), 2);
    assert_eq!(sink.live_clears, 1);
    assert_eq!(session.project().snapshot(), canonical_before);

    // 2. Drag -> Commit performs 0 swaps on Change and exactly 1 swap + 1 Undo on Commit.
    let key2 = GestureKey {
        generation: 0,
        token: 2,
    };
    for request in [
        GestureRequest::Begin {
            key: key2,
            target: GestureTarget::DeviceParameterPair {
                device,
                first: freq,
                second: gain,
            },
        },
        GestureRequest::ChangePair {
            key: key2,
            sequence: 1,
            value: ParameterPairValue {
                first: ParameterValue::Float(2_200.0),
                second: ParameterValue::Float(6.0),
            },
        },
    ] {
        let outcome = machine.handle_prepared(&mut session, request, None, 0, |s, op| {
            resident_preview::device_operation(
                s,
                op,
                context,
                resident_preview::PreviewTarget {
                    current: &mut current,
                    preview: &mut preview,
                    sink: &mut sink,
                    admission: sampler_export::Admission::default(),
                },
            )
        });
        assert!(outcome.ack.accepted, "{:?}", outcome.ack.reason);
    }
    assert_eq!(sink.publications, 0);
    let commit = machine.handle_prepared(
        &mut session,
        GestureRequest::CommitPair {
            key: key2,
            sequence: 2,
            value: ParameterPairValue {
                first: ParameterValue::Float(2_400.0),
                second: ParameterValue::Float(8.0),
            },
            manual_edit: true,
        },
        None,
        0,
        |s, op| {
            resident_preview::device_operation(
                s,
                op,
                context,
                resident_preview::PreviewTarget {
                    current: &mut current,
                    preview: &mut preview,
                    sink: &mut sink,
                    admission: sampler_export::Admission::default(),
                },
            )
        },
    );
    assert!(commit.ack.accepted, "{:?}", commit.ack.reason);
    assert!(commit.canonical_changed);
    assert_eq!(sink.publications, 1, "Commit must publish exactly 1 graph");
    context.editor_revision += 1;
    let committed_eq = EqState::decode(session.project().device(device).unwrap().state()).unwrap();
    assert!((committed_eq.node(bell_id).unwrap().frequency_hz - 2_400.0).abs() < 1e-3);
    assert!((committed_eq.node(bell_id).unwrap().gain_db - 8.0).abs() < 1e-3);
    // Single Undo reverts cleanly to pre-drag canonical state.
    assert!(session.undo());
    assert_eq!(session.project().snapshot(), canonical_before);
    // Refresh canonical snapshot after Undo.
    context.editor_revision += 1;
    current = Some(
        session
            .restore_resident_snapshot(
                context,
                &mut sink,
                sampler_export::Admission::default(),
                current.as_ref(),
            )
            .unwrap(),
    );
    sink.publications = 0;

    // 3. Bounded EQ group snapshot (<= 16 params) uses live preview with 0 graph swaps.
    let key3 = GestureKey {
        generation: 0,
        token: 3,
    };
    let n3 = NodeId::new(3).unwrap();
    let initial_snap = DeviceParameterSnapshot::new(&[
        (freq, ParameterValue::Float(1_000.0)),
        (gain, ParameterValue::Float(0.0)),
        (
            n3.parameter(NodeParameter::Frequency).unwrap(),
            ParameterValue::Float(600.0),
        ),
        (
            n3.parameter(NodeParameter::Gain).unwrap(),
            ParameterValue::Float(0.0),
        ),
    ])
    .unwrap();
    let moved_snap = DeviceParameterSnapshot::new(&[
        (freq, ParameterValue::Float(1_400.0)),
        (gain, ParameterValue::Float(3.0)),
        (
            n3.parameter(NodeParameter::Frequency).unwrap(),
            ParameterValue::Float(800.0),
        ),
        (
            n3.parameter(NodeParameter::Gain).unwrap(),
            ParameterValue::Float(3.0),
        ),
    ])
    .unwrap();
    for request in [
        GestureRequest::BeginSnapshot {
            key: key3,
            device,
            snapshot: initial_snap,
        },
        GestureRequest::ChangeSnapshot {
            touched_parameters: TouchedParameters::default(),
            key: key3,
            sequence: 1,
            snapshot: moved_snap,
        },
        GestureRequest::Cancel { key: key3 },
    ] {
        let outcome = machine.handle_prepared(&mut session, request, None, 0, |s, op| {
            resident_preview::device_operation(
                s,
                op,
                context,
                resident_preview::PreviewTarget {
                    current: &mut current,
                    preview: &mut preview,
                    sink: &mut sink,
                    admission: sampler_export::Admission::default(),
                },
            )
        });
        assert!(outcome.ack.accepted, "{:?}", outcome.ack.reason);
    }
    assert_eq!(
        sink.publications, 0,
        "bounded snapshot drag + cancel must use 0 graph swaps"
    );

    // 4. Unsupported/structural edits fall back cleanly to prepared preview (`publish_resident`):
    //    (a) Channel MODE switch, (b) Oversized >16-param snapshot, (c) EQ node creation.
    let key4 = GestureKey {
        generation: 0,
        token: 4,
    };
    for request in [
        GestureRequest::Begin {
            key: key4,
            target: GestureTarget::DeviceParameter {
                device,
                parameter: hex_devices::eq::MODE,
            },
        },
        GestureRequest::Change {
            key: key4,
            sequence: 1,
            value: ParameterValue::Choice(1),
        },
        GestureRequest::Cancel { key: key4 },
    ] {
        let outcome = machine.handle_prepared(&mut session, request, None, 0, |s, op| {
            resident_preview::device_operation(
                s,
                op,
                context,
                resident_preview::PreviewTarget {
                    current: &mut current,
                    preview: &mut preview,
                    sink: &mut sink,
                    admission: sampler_export::Admission::default(),
                },
            )
        });
        assert!(outcome.ack.accepted, "{:?}", outcome.ack.reason);
    }
    assert!(
        sink.publications >= 2,
        "EQ channel MODE switch must fall back to prepared preview + restore"
    );

    sink.publications = 0;
    let key5 = GestureKey {
        generation: 0,
        token: 5,
    };
    let oversized_entries: Vec<_> = (1..=9)
        .flat_map(|raw| {
            let id = NodeId::new(raw).unwrap();
            [
                (
                    id.parameter(NodeParameter::Frequency).unwrap(),
                    ParameterValue::Float(200.0 * raw as f32),
                ),
                (
                    id.parameter(NodeParameter::Gain).unwrap(),
                    ParameterValue::Float(1.0),
                ),
            ]
        })
        .collect();
    let oversized = DeviceParameterSnapshot::new(&oversized_entries).unwrap();
    for request in [
        GestureRequest::BeginSnapshot {
            key: key5,
            device,
            snapshot: oversized,
        },
        GestureRequest::ChangeSnapshot {
            touched_parameters: TouchedParameters::default(),
            key: key5,
            sequence: 1,
            snapshot: oversized,
        },
        GestureRequest::Cancel { key: key5 },
    ] {
        let outcome = machine.handle_prepared(&mut session, request, None, 0, |s, op| {
            resident_preview::device_operation(
                s,
                op,
                context,
                resident_preview::PreviewTarget {
                    current: &mut current,
                    preview: &mut preview,
                    sink: &mut sink,
                    admission: sampler_export::Admission::default(),
                },
            )
        });
        assert!(outcome.ack.accepted, "{:?}", outcome.ack.reason);
    }
    assert!(
        sink.publications >= 2,
        ">16-param snapshot must fall back to prepared preview"
    );

    sink.publications = 0;
    let key6 = GestureKey {
        generation: 0,
        token: 6,
    };
    let created_node = Node::new(NodeId::new(11).unwrap(), 3_000.0, 0.0, 0).unwrap();
    let creation = EqNodeCreationSnapshot::new(
        created_node,
        session.project().device(device).unwrap().active_variant(),
        session.project().next_identity(),
    )
    .unwrap();
    for request in [
        GestureRequest::BeginEqCreation {
            key: key6,
            device,
            snapshot: creation,
        },
        GestureRequest::ChangeEqCreation {
            key: key6,
            sequence: 1,
            snapshot: creation,
        },
        GestureRequest::Cancel { key: key6 },
    ] {
        let outcome = machine.handle_prepared(&mut session, request, None, 0, |s, op| {
            resident_preview::device_operation(
                s,
                op,
                context,
                resident_preview::PreviewTarget {
                    current: &mut current,
                    preview: &mut preview,
                    sink: &mut sink,
                    admission: sampler_export::Admission::default(),
                },
            )
        });
        assert!(outcome.ack.accepted, "{:?}", outcome.ack.reason);
    }
    assert!(
        sink.publications >= 2,
        "EqNodeCreation must fall back to prepared preview"
    );
}

#[test]
fn reload_plugin_request_recompiles_canonical_state_for_single_device_only() {
    let observed = Arc::new(Observed::default());
    observed.auto_output_identity.store(1, Ordering::Release);
    let sink = Box::new(OfflineSink {
        observed: Arc::clone(&observed),
        pending: None,
    });
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
    let mut service = Service::with_audio_sink_and_native_reservation(
        16,
        1024,
        None,
        sink,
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
    let next = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .expect("service event")
    };
    let _boot = next();

    // Create a track with one VST3 effect and one built-in utility device.
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack { name: "vst".into() },
        )))
        .unwrap();
    let track = next().state.project.tracks()[0].id();
    let vst3_state = hex_plugin_state::encode(hex_plugin_state::State {
        identity: hex_plugin_state::Identity {
            class: hex_plugin_state::ClassId::new([0x42; 16]).unwrap(),
            binary: hex_plugin_state::BinaryIdentity {
                executable_sha256: [1; 32],
                info_sha256: [2; 32],
            },
        },
        component: Some(b"vst3-component"),
        controller: Some(b"vst3-controller"),
    })
    .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: vst3_state.clone(),
            },
        )))
        .unwrap();
    let inserted = next();
    assert!(inserted.error.is_none(), "{:?}", inserted.error);
    let vst3_device = inserted.state.project.track(track).unwrap().devices()[0].id();
    let utility_state = hex_engine::default_native_device_state(
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: utility_state,
            },
        )))
        .unwrap();
    let after_utility = next();
    assert!(after_utility.error.is_none(), "{:?}", after_utility.error);
    let utility_device = after_utility.state.project.track(track).unwrap().devices()[1].id();
    let revision_before = after_utility.state.revision;

    // Wrong generation and non-VST3 device targets are refused cleanly.
    service
        .submit(Request::ReloadPlugin {
            project_generation: 99,
            device: vst3_device,
        })
        .unwrap();
    assert!(next().error.is_some());
    service
        .submit(Request::ReloadPlugin {
            project_generation: 0,
            device: utility_device,
        })
        .unwrap();
    assert!(next().error.is_some());

    // Valid ReloadPlugin targets only that single VST3 device, preserves
    // canonical revision and Undo history, and publishes via InheritRuntime.
    observed.reloaded_devices.lock().unwrap().clear();
    service
        .submit(Request::ReloadPlugin {
            project_generation: 0,
            device: vst3_device,
        })
        .unwrap();
    let reloaded = next();
    assert!(reloaded.error.is_none(), "{:?}", reloaded.error);
    assert_eq!(reloaded.status.as_deref(), Some("vst3 plugin reloaded"));
    assert_eq!(reloaded.state.revision, revision_before);
    assert_eq!(
        reloaded.state.project.device(vst3_device).unwrap().state(),
        &vst3_state
    );
    assert_eq!(
        *observed.reloaded_devices.lock().unwrap(),
        vec![Some(vst3_device.value())]
    );
    let (_, policy) = *observed.publications.lock().unwrap().last().unwrap();
    assert!(matches!(policy, ResidentPublicationPolicy::InheritRuntime));

    // Bypassed / powered-off VST3 refuses reload cleanly.
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::ToggleDeviceBypass {
                device: vst3_device,
            },
        )))
        .unwrap();
    let bypassed = next();
    assert!(bypassed.error.is_none(), "{:?}", bypassed.error);
    assert!(
        bypassed
            .state
            .project
            .device(vst3_device)
            .unwrap()
            .bypassed()
    );
    service
        .submit(Request::ReloadPlugin {
            project_generation: 0,
            device: vst3_device,
        })
        .unwrap();
    assert!(next().error.is_some());

    service.shutdown(crate::test_wait::HANG_BOUND).unwrap();
}
