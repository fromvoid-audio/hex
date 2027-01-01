//! Retained sampler bindings remain reversible at the resident publication boundary.
use super::*;

fn context(revision: u64) -> hex_engine::AudioSourceContext {
    hex_engine::AudioSourceContext {
        project_generation: 0,
        editor_revision: revision,
    }
}

fn command(
    session: &mut Session,
    snapshot: &Snapshot,
    sink: &mut OfflineSink,
    command: Command,
    revision: u64,
) -> (Created, Snapshot) {
    session
        .command_resident_snapshot(
            command,
            context(revision),
            sink,
            sampler_export::Admission::default(),
            Some(snapshot),
        )
        .unwrap()
}

fn history(
    session: &mut Session,
    snapshot: &Snapshot,
    sink: &mut OfflineSink,
    redo: bool,
    revision: u64,
) -> Snapshot {
    session
        .history_resident_snapshot(
            redo,
            context(revision),
            sink,
            sampler_export::Admission::default(),
            Some(snapshot),
        )
        .unwrap()
        .expect("history transition")
}

fn prepare(session: &Session, sink: &mut OfflineSink) -> Snapshot {
    session
        .resident_seek_inputs(sampler_export::Admission::default(), None, None)
        .unwrap()
        .prepare_for_session(session.project(), session, sink, context(0))
        .unwrap()
}

#[test]
fn rebased_resident_publication_does_not_claim_the_old_preparation_origin() {
    let files = sampler_export::tests::Files::new(false);
    let session = interactive_sampler_session(&files);
    let observed = Arc::new(Observed::default());
    let mut sink = OfflineSink {
        observed: Arc::clone(&observed),
        pending: None,
    };
    let mut snapshot = session
        .publish_resident_snapshot(
            context(0),
            &mut sink,
            sampler_export::Admission::default(),
            None,
        )
        .unwrap();
    assert_eq!(
        observed
            .publications
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .0
            .source_origin,
        ResidentSourceOrigin::CanonicalCandidate
    );
    let inputs = session
        .resident_seek_inputs(sampler_export::Admission::default(), None, None)
        .unwrap();
    inputs
        .publish(&mut snapshot, session.project(), &mut sink, context(1))
        .unwrap();
    assert_eq!(
        observed
            .publications
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .0
            .source_origin,
        ResidentSourceOrigin::Unknown
    );
}

#[test]
fn submitted_snapshots_match_only_their_actual_applied_output_and_revision() {
    let files = sampler_export::tests::Files::new(false);
    let session = interactive_sampler_session(&files);
    let observed = Arc::new(Observed::default());
    let mut sink = OfflineSink {
        observed: Arc::clone(&observed),
        pending: None,
    };
    let offline = session
        .publish_resident_snapshot(
            context(0),
            &mut sink,
            sampler_export::Admission::default(),
            None,
        )
        .unwrap();
    assert!(offline.submission.is_none());
    *observed.next_submission.lock().unwrap() = Some((7, 11));
    let first = session
        .publish_resident_snapshot(
            context(0),
            &mut sink,
            sampler_export::Admission::default(),
            None,
        )
        .unwrap();
    *observed.next_submission.lock().unwrap() = Some((7, 12));
    let second = session
        .publish_resident_snapshot(
            context(0),
            &mut sink,
            sampler_export::Admission::default(),
            None,
        )
        .unwrap();
    let applied = |output_identity, audio_revision, source_context, publication_in_flight| {
        ResidentPublicationReadiness::Applied {
            submission: ResidentRuntimeLoop {
                output_identity,
                audio_revision,
                source_context,
                source_origin: ResidentSourceOrigin::CanonicalCandidate,
                section_loop: None,
            },
            publication_in_flight,
        }
    };
    let exact = applied(7, 11, Some(context(0)), false);
    let ResidentPublicationReadiness::Applied { submission, .. } = exact else {
        panic!("applied fixture")
    };
    for readiness in [
        ResidentPublicationReadiness::Pending {
            submission,
            applied_revision: 11,
            publication_in_flight: true,
        },
        ResidentPublicationReadiness::Refused {
            submission,
            applied_revision: 10,
            publication_in_flight: false,
        },
    ] {
        assert!(!first.submission.unwrap().matches_applied(readiness));
    }
    assert!(first.submission.unwrap().matches_applied(exact));
    assert!(!second.submission.unwrap().matches_applied(exact));
    assert!(
        !first
            .submission
            .unwrap()
            .matches_applied(applied(8, 11, Some(context(0)), false))
    );
    assert!(
        !first
            .submission
            .unwrap()
            .matches_applied(applied(7, 11, Some(context(1)), false))
    );
    assert!(
        !first
            .submission
            .unwrap()
            .matches_applied(applied(7, 11, Some(context(0)), true))
    );
    assert!(
        !first
            .submission
            .unwrap()
            .matches_applied(ResidentPublicationReadiness::NoOutput)
    );
    observed.refuse.store(true, Ordering::Release);
    let inputs = session
        .resident_seek_inputs(sampler_export::Admission::default(), None, None)
        .unwrap();
    let mut snapshot = first;
    assert!(
        inputs
            .publish(&mut snapshot, session.project(), &mut sink, context(0))
            .is_err()
    );
    assert!(snapshot.submission.unwrap().matches_applied(exact));
    observed.refuse.store(false, Ordering::Release);
    *observed.next_submission.lock().unwrap() = Some((7, 13));
    inputs
        .publish(&mut snapshot, session.project(), &mut sink, context(1))
        .unwrap();
    assert!(
        snapshot.submission.is_none(),
        "a rebased context cannot identify the original preparation"
    );
    *observed.next_submission.lock().unwrap() = Some((0, 14));
    inputs
        .publish(&mut snapshot, session.project(), &mut sink, context(0))
        .unwrap();
    assert!(
        snapshot.submission.is_none(),
        "zero output identity is not a submitted source"
    );
    *observed.next_submission.lock().unwrap() = Some((7, 15));
    inputs
        .publish(&mut snapshot, session.project(), &mut sink, context(0))
        .unwrap();
    assert_eq!(snapshot.submission.unwrap().audio_revision, 15);
    inputs
        .publish(&mut snapshot, session.project(), &mut sink, context(0))
        .unwrap();
    assert!(
        snapshot.submission.is_none(),
        "offline custody is not an installed source"
    );
}

fn render(snapshot: &Snapshot) -> Vec<hex_engine::Frame> {
    let mut playback = super::super::playback_with_loop(snapshot, None).unwrap();
    playback
        .try_apply_action(hex_engine::PlaybackAction::Transport(
            hex_engine::PlaybackCommand::Play,
        ))
        .unwrap();
    let mut frames = vec![[0.0; 2]; 12];
    playback.render(&mut frames).unwrap();
    frames
}

fn assert_binding(
    session: &Session,
    track: hex_project::TrackId,
    source_id: hex_project::SourceId,
    device_id: hex_project::DeviceId,
    local_effect: hex_project::DeviceId,
    bound: bool,
) {
    let project = session.project();
    let source = project.native_source(source_id);
    if bound {
        let source = source.expect("retained source");
        let track = project.track(track).unwrap();
        assert_eq!(track.source_id(), Some(source_id));
        assert_eq!(track.instrument().unwrap().id(), device_id);
        assert_eq!(source.instrument().id(), device_id);
    } else {
        assert!(project.track(track).unwrap().source_id().is_none());
        assert!(project.track(track).unwrap().instrument().is_none());
    }
    let track_view = project.track(track).unwrap();
    assert!(
        track_view
            .devices()
            .iter()
            .any(|device| device.id() == local_effect)
    );
    if let Some(source) = source {
        assert_eq!(
            source
                .devices()
                .map(|device| device.id())
                .collect::<Vec<_>>(),
            vec![device_id],
            "track-local effects must not enter the retained source"
        );
    }
}

fn prepare_sampler_note(session: &mut Session, sink: &mut OfflineSink) -> Snapshot {
    use hex_project::{BeatTime, MidiCommand};
    let track = session.project().tracks()[0].id();
    let current = prepare(session, sink);
    let (Created::Clip(clip), current) = command(
        session,
        &current,
        sink,
        Command::from(MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        }),
        1,
    ) else {
        panic!("expected MIDI clip")
    };
    let (_, current) = command(
        session,
        &current,
        sink,
        Command::from(MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 127,
        }),
        2,
    );
    current
}

#[test]
fn retained_sampler_unlink_delete_rebind_undo_redo_preserves_resident_pcm() {
    let files = sampler_export::tests::Files::new(false);
    let mut session = interactive_sampler_session(&files);
    let observed = Arc::new(Observed::default());
    let mut sink = OfflineSink {
        observed: Arc::clone(&observed),
        pending: None,
    };
    let mut snapshot = prepare_sampler_note(&mut session, &mut sink);
    let track = session.project().tracks()[0].id();
    let source_id = session.project().track(track).unwrap().source_id().unwrap();
    let device_id = session
        .project()
        .native_source(source_id)
        .unwrap()
        .instrument()
        .id();
    let source_state = session
        .project()
        .native_source(source_id)
        .unwrap()
        .instrument()
        .state()
        .clone();

    let effect_state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap();
    let (created, next) = command(
        &mut session,
        &snapshot,
        &mut sink,
        Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: effect_state,
        }),
        3,
    );
    let Created::Device(local_effect) = created else {
        panic!("track-local effect")
    };
    snapshot = next;
    let baseline = render(&snapshot);
    assert!(baseline.iter().flatten().any(|sample| *sample != 0.0));
    assert_binding(&session, track, source_id, device_id, local_effect, true);

    let project_before_refusal = session.project().clone();
    let can_undo_before_refusal = session.can_undo();
    observed.refuse.store(true, Ordering::Release);
    assert!(
        session
            .command_resident_snapshot(
                Command::from(hex_project::LinkedSourceEdit::BindTrackSource {
                    track,
                    source: None,
                }),
                context(4),
                &mut sink,
                sampler_export::Admission::default(),
                Some(&snapshot),
            )
            .is_err()
    );
    observed.refuse.store(false, Ordering::Release);
    assert_eq!(session.project(), &project_before_refusal);
    assert_eq!(session.can_undo(), can_undo_before_refusal);
    assert_eq!(render(&snapshot), baseline);

    let (_, next) = command(
        &mut session,
        &snapshot,
        &mut sink,
        Command::from(hex_project::LinkedSourceEdit::BindTrackSource {
            track,
            source: None,
        }),
        5,
    );
    snapshot = next;
    assert_binding(&session, track, source_id, device_id, local_effect, false);
    assert!(
        render(&snapshot)
            .iter()
            .flatten()
            .all(|sample| *sample == 0.0)
    );

    snapshot = history(&mut session, &snapshot, &mut sink, false, 6);
    assert_binding(&session, track, source_id, device_id, local_effect, true);
    assert_eq!(render(&snapshot), baseline);
    snapshot = history(&mut session, &snapshot, &mut sink, true, 7);
    assert_binding(&session, track, source_id, device_id, local_effect, false);

    let (_, next) = command(
        &mut session,
        &snapshot,
        &mut sink,
        Command::from(hex_project::LinkedSourceEdit::RemoveNativeSource(source_id)),
        8,
    );
    snapshot = next;
    assert!(session.project().native_source(source_id).is_none());
    snapshot = history(&mut session, &snapshot, &mut sink, false, 9);
    assert_eq!(
        session
            .project()
            .native_source(source_id)
            .unwrap()
            .instrument()
            .state(),
        &source_state
    );
    assert_binding(&session, track, source_id, device_id, local_effect, false);
    snapshot = history(&mut session, &snapshot, &mut sink, true, 10);
    assert!(session.project().native_source(source_id).is_none());
    snapshot = history(&mut session, &snapshot, &mut sink, false, 11);

    let (_, next) = command(
        &mut session,
        &snapshot,
        &mut sink,
        Command::from(hex_project::LinkedSourceEdit::BindTrackSource {
            track,
            source: Some(source_id),
        }),
        12,
    );
    snapshot = next;
    assert_binding(&session, track, source_id, device_id, local_effect, true);
    assert_eq!(render(&snapshot), baseline);
    snapshot = history(&mut session, &snapshot, &mut sink, false, 13);
    assert_binding(&session, track, source_id, device_id, local_effect, false);
    snapshot = history(&mut session, &snapshot, &mut sink, true, 14);
    assert_binding(&session, track, source_id, device_id, local_effect, true);
    assert_eq!(render(&snapshot), baseline);

    let (_, next) = command(
        &mut session,
        &snapshot,
        &mut sink,
        Command::from(hex_project::TrackCommand::RemoveTrack(track)),
        15,
    );
    snapshot = next;
    assert!(session.project().track(track).is_none());
    let retained = session.project().native_source(source_id).unwrap();
    assert_eq!(retained.instrument().id(), device_id);
    assert_eq!(retained.instrument().state(), &source_state);
    snapshot = history(&mut session, &snapshot, &mut sink, false, 16);
    assert_binding(&session, track, source_id, device_id, local_effect, true);
    assert_eq!(render(&snapshot), baseline);
}

#[test]
fn source_effect_binding_commits_only_after_its_terminal_and_survives_history() {
    let observed = Arc::new(Observed::default());
    let mut sink = OfflineSink {
        observed: Arc::clone(&observed),
        pending: None,
    };
    let bytes = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 3;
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
        .command(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "receiver".into(),
        }))
        .unwrap()
    else {
        panic!("receiver")
    };
    let Created::NativeSource(source) = session
        .command(Command::from(
            hex_project::LinkedSourceEdit::CreateNativeSource {
                name: "shared".into(),
                devices: vec![hex_project::test_instrument_state().unwrap()],
                instrument_index: 0,
            },
        ))
        .unwrap()
    else {
        panic!("source")
    };
    let parent = session
        .project()
        .native_source(source)
        .unwrap()
        .instrument()
        .id();
    let Created::Device(child) = session
        .command(Command::from(
            hex_project::DeviceCommand::InsertNestedDevice {
                parent,
                state: hex_engine::default_native_device_state_for_class(
                    hex_engine::NativeDeviceClass::Effect,
                    hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                )
                .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("child")
    };
    let before = session.project().snapshot();
    let original = prepare(&session, &mut sink);
    let bind = || {
        Command::from(hex_project::LinkedSourceEdit::BindTrackSource {
            track,
            source: Some(source),
        })
    };

    observed
        .refuse_source_confirmation
        .store(true, Ordering::Release);
    let rejected = session.command_resident_snapshot(
        bind(),
        context(1),
        &mut sink,
        sampler_export::Admission::default(),
        Some(&original),
    );
    assert!(
        matches!(rejected, Err(SessionError::NativeAudio(message)) if message == "fixture callback refused source edit")
    );
    assert_eq!(session.project().snapshot(), before);
    assert_eq!(observed.source_confirmations.load(Ordering::Acquire), 1);

    observed
        .refuse_source_confirmation
        .store(false, Ordering::Release);
    let (_, active) = command(&mut session, &original, &mut sink, bind(), 2);
    let bound = session.project().snapshot();
    assert_eq!(
        session.project().native_source(source).unwrap().receiver(),
        Some(track)
    );
    assert_eq!(
        session
            .project()
            .native_source(source)
            .unwrap()
            .post_instrument_effects()[0]
            .id(),
        child
    );
    let undone = history(&mut session, &active, &mut sink, false, 3);
    assert_eq!(session.project().snapshot(), before);
    let rebound = history(&mut session, &undone, &mut sink, true, 4);
    assert_eq!(session.project().snapshot(), bound);
    assert_eq!(observed.source_confirmations.load(Ordering::Acquire), 4);

    use hex_project::{
        DeviceAutomationTarget, DeviceModulation, DeviceModulationRoute, ModulationAmount,
        ModulationDestination, ModulationOutputId, ModulationRange, ModulationRouteId,
        ModulationSourceId, Modulator,
    };
    let next = session.project().next_identity();
    let modulator = ModulationSourceId::new(next).unwrap();
    let bank = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: modulator,
            color: Default::default(),
            enabled: true,
            state: hex_devices::modulation::lfo::Settings::default()
                .encode()
                .unwrap(),
        }],
        vec![DeviceModulationRoute {
            id: ModulationRouteId::new(next + 1).unwrap(),
            source: modulator,
            output: ModulationOutputId::MAIN,
            destination: ModulationDestination::Device {
                device_type: session.project().device(child).unwrap().state().type_id(),
                target: DeviceAutomationTarget::HostOutputGain,
                vst3_class: None,
            },
            amount: ModulationAmount::new(0.05).unwrap(),
            range: ModulationRange::default(),
            enabled: true,
        }],
    )
    .unwrap();
    let edit = || {
        Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
            device: child,
            modulation: bank.clone(),
        })
    };
    observed
        .refuse_source_confirmation
        .store(true, Ordering::Release);
    let rejected = session.command_resident_snapshot(
        edit(),
        context(5),
        &mut sink,
        sampler_export::Admission::default(),
        Some(&rebound),
    );
    assert!(matches!(rejected, Err(SessionError::NativeAudio(message))
        if message == "fixture callback refused source edit"));
    assert_eq!(session.project().snapshot(), bound);

    observed
        .refuse_source_confirmation
        .store(false, Ordering::Release);
    let (_, edited) = command(&mut session, &rebound, &mut sink, edit(), 6);
    assert_eq!(session.project().device(child).unwrap().modulation(), &bank);
    let _ = history(&mut session, &edited, &mut sink, false, 7);
    let mut expected = bound;
    expected.next_id = next + 2;
    assert_eq!(session.project().snapshot(), expected);
    assert_eq!(observed.source_confirmations.load(Ordering::Acquire), 7);
}

#[test]
fn resident_worker_loads_and_replaces_unassigned_sampler_originals() {
    let observed = Arc::new(Observed::default());
    let bytes = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES;
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        1024,
        None,
        Box::new(OfflineSink {
            observed,
            pending: None,
        }),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: bytes * 2,
                max_construction_peak_bytes: bytes * 3,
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
    let empty = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.sampler"),
    )
    .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::LinkedSourceEdit::CreateNativeSource {
                name: "unassigned".into(),
                devices: vec![empty],
                instrument_index: 0,
            },
        )))
        .unwrap();
    let created = receive();
    assert!(created.error.is_none(), "{:?}", created.error);
    let Some(Created::NativeSource(source)) = created.created else {
        panic!("source")
    };
    let device = created
        .state
        .project
        .native_source(source)
        .unwrap()
        .instrument()
        .id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::LinkedSourceEdit::CreateNativeSource {
                name: "other".into(),
                devices: vec![
                    created
                        .state
                        .project
                        .device(device)
                        .unwrap()
                        .state()
                        .clone(),
                ],
                instrument_index: 0,
            },
        )))
        .unwrap();
    let other_event = receive();
    let Some(Created::NativeSource(other)) = other_event.created else {
        panic!("other source")
    };
    let other_device = other_event
        .state
        .project
        .native_source(other)
        .unwrap()
        .instrument()
        .id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::LinkedSourceEdit::RemoveNativeSource(other),
        )))
        .unwrap();
    let created = receive();
    assert!(created.error.is_none(), "{:?}", created.error);
    let files = sampler_export::tests::Files::new(false);
    let request = |state: &ViewState, id, cancel| {
        Request::SamplerEdit(SamplerEdit::Replacement(Box::new(SamplerReplacementEdit {
            request_id: id,
            project_generation: 0,
            revision: state.revision,
            owner: hex_project::InstrumentAssetOwner::Source(source),
            device,
            expected_state: state.project.device(device).unwrap().state().clone(),
            path: files.source().to_owned(),
            cancel: Arc::new(AtomicBool::new(cancel)),
        })))
    };
    service.submit(request(&created.state, 1, true)).unwrap();
    let cancelled = receive();
    assert!(cancelled.error.is_some());
    assert_eq!(cancelled.sampler_edit_complete, Some(1));
    assert_eq!(cancelled.state.project, created.state.project);
    for case in 0..5 {
        let mut bad = request(&created.state, 10 + case, false);
        if let Request::SamplerEdit(SamplerEdit::Replacement(edit)) = &mut bad {
            match case {
                0 => edit.revision = edit.revision.saturating_add(1),
                1 => {
                    edit.expected_state = edit
                        .expected_state
                        .clone()
                        .with_input_gain_millidb(1000)
                        .unwrap()
                }
                2 => edit.path = files.source().with_extension("missing"),
                3 => edit.device = other_device,
                _ => edit.owner = hex_project::InstrumentAssetOwner::Source(other),
            }
        }
        service.submit(bad).unwrap();
        let refused = receive();
        assert!(refused.error.is_some(), "case {case}");
        assert_eq!(refused.sampler_edit_complete, Some(10 + case));
        assert_eq!(refused.state.project, created.state.project);
    }
    service.submit(request(&created.state, 2, false)).unwrap();
    let first = receive();
    assert!(first.error.is_none(), "{:?}", first.error);
    assert_eq!(first.sampler_edit_complete, Some(2));
    assert_eq!(first.state.project.source_contributors(source).count(), 0);
    assert_eq!(
        first
            .state
            .project
            .native_source(source)
            .unwrap()
            .instrument()
            .id(),
        device
    );
    assert_eq!(first.state.project.assets().count(), 1);
    service.submit(request(&first.state, 3, false)).unwrap();
    let second = receive();
    assert!(second.error.is_none(), "{:?}", second.error);
    assert_eq!(second.sampler_edit_complete, Some(3));
    assert_eq!(second.state.project.assets().count(), 2);
    service.submit(Request::Undo).unwrap();
    let undone = receive();
    assert!(undone.error.is_none(), "{:?}", undone.error);
    assert_eq!(
        undone.state.project.device(device).unwrap().state(),
        first.state.project.device(device).unwrap().state()
    );
    service.submit(Request::Undo).unwrap();
    let empty_again = receive();
    assert!(empty_again.error.is_none(), "{:?}", empty_again.error);
    assert!(hex_engine::is_empty_sampler_state_on_control(
        empty_again.state.project.device(device).unwrap().state()
    ));
    service.submit(Request::Redo).unwrap();
    let first_again = receive();
    assert!(first_again.error.is_none(), "{:?}", first_again.error);
    assert_eq!(
        first_again.state.project.device(device).unwrap().state(),
        first.state.project.device(device).unwrap().state()
    );
    service.submit(Request::Redo).unwrap();
    let redone = receive();
    assert!(redone.error.is_none(), "{:?}", redone.error);
    assert_eq!(
        redone.state.project.device(device).unwrap().state(),
        second.state.project.device(device).unwrap().state()
    );
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "assigned".into(),
            },
        )))
        .unwrap();
    let track_event = receive();
    let Some(Created::Track(track)) = track_event.created else {
        panic!("track")
    };
    service
        .submit(Request::Edit(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track,
                source: Some(source),
            },
        )))
        .unwrap();
    let assigned = receive();
    assert!(assigned.error.is_none(), "{:?}", assigned.error);
    service.submit(request(&assigned.state, 20, false)).unwrap();
    let refused = receive();
    assert!(refused.error.is_some());
    assert_eq!(refused.sampler_edit_complete, Some(20));
    assert_eq!(refused.state.project, assigned.state.project);
}

#[test]
fn preview_runtime_publication_updates_only_the_audible_snapshot() {
    use crate::service::resident_preview::{Identity, Preview};
    let files = sampler_export::tests::Files::new(false);
    let session = interactive_sampler_session(&files);
    let observed = Arc::new(Observed::default());
    let mut sink = OfflineSink {
        observed: Arc::clone(&observed),
        pending: None,
    };
    *observed.next_submission.lock().unwrap() = Some((7, 11));
    let canonical = session
        .publish_resident_snapshot(
            context(0),
            &mut sink,
            sampler_export::Admission::default(),
            None,
        )
        .unwrap();
    let original = canonical.submission.unwrap();
    let overlay = prepare(&session, &mut sink);
    let identity = Identity::Tuning(crate::service::TuningPreviewIdentity {
        project_generation: 0,
        canonical_revision: 0,
        sequence: 1,
        key: crate::tuning_gesture::TuningGestureKey {
            generation: 0,
            token: 1,
        },
    });
    let mut current = Some(canonical);
    let mut preview = Some(Preview {
        project: Arc::new(session.project().clone()),
        snapshot: overlay,
        identity,
    });
    let metadata = canonical_metadata(current.as_ref().unwrap(), context(0));
    *observed.next_submission.lock().unwrap() = Some((7, 12));
    crate::service::resident_preview::publish_inputs(
        &session,
        crate::service::resident_preview::PreviewTarget {
            current: &mut current,
            preview: &mut preview,
            sink: &mut sink,
            admission: sampler_export::Admission::default(),
        },
        metadata,
        ResidentPublicationPolicy::InheritRuntime,
        RuntimeInputs::default(),
        None,
    )
    .unwrap();
    assert_eq!(current.as_ref().unwrap().submission, Some(original));
    assert_eq!(
        preview
            .as_ref()
            .unwrap()
            .snapshot
            .submission
            .unwrap()
            .audio_revision,
        12
    );
    observed.refuse.store(true, Ordering::Release);
    assert!(
        crate::service::resident_preview::publish_inputs(
            &session,
            crate::service::resident_preview::PreviewTarget {
                current: &mut current,
                preview: &mut preview,
                sink: &mut sink,
                admission: sampler_export::Admission::default(),
            },
            metadata,
            ResidentPublicationPolicy::InheritRuntime,
            RuntimeInputs::default(),
            None,
        )
        .is_err()
    );
    assert_eq!(current.as_ref().unwrap().submission, Some(original));
    assert_eq!(
        preview
            .as_ref()
            .unwrap()
            .snapshot
            .submission
            .unwrap()
            .audio_revision,
        12
    );
    observed.refuse.store(false, Ordering::Release);
    *observed.next_submission.lock().unwrap() = Some((7, 13));
    session
        .publish_resident_runtime_inputs(
            current.as_mut().unwrap(),
            ResidentPublishContext {
                sink: &mut sink,
                admission: sampler_export::Admission::default(),
                metadata,
                policy: ResidentPublicationPolicy::InheritRuntime,
            },
            RuntimeInputs::default(),
            None,
        )
        .unwrap();
    assert_eq!(
        current.as_ref().unwrap().submission.unwrap().audio_revision,
        13
    );
}

#[test]
fn seek_publication_never_attributes_a_different_prepared_graph_to_current() {
    let files = sampler_export::tests::Files::new(false);
    let session = interactive_sampler_session(&files);
    let observed = Arc::new(Observed::default());
    let mut sink = OfflineSink {
        observed: Arc::clone(&observed),
        pending: None,
    };
    *observed.next_submission.lock().unwrap() = Some((7, 11));
    let mut current = session
        .publish_resident_snapshot(
            context(0),
            &mut sink,
            sampler_export::Admission::default(),
            None,
        )
        .unwrap();
    let different = prepare(&session, &mut sink);
    assert!(!Arc::ptr_eq(&current.prepared, &different.prepared));
    let playback = playback_with_loop(&different, None).unwrap();
    *observed.next_submission.lock().unwrap() = Some((7, 12));
    session
        .publish_resident_seek(
            &different,
            session.project(),
            &mut current,
            playback,
            ResidentPublishContext {
                sink: &mut sink,
                admission: sampler_export::Admission::default(),
                metadata: canonical_metadata(&different, context(0)),
                policy: ResidentPublicationPolicy::InheritRuntime,
            },
            &AtomicBool::new(false),
        )
        .unwrap();
    assert!(current.submission.is_none());
    let same = Snapshot {
        source_origin: current.source_origin,
        prepared_context: current.prepared_context,
        submission: None,
        first_submission: None,
        loop_predecessor: None,
        recording_delay: None,
        prepared: Arc::clone(&current.prepared),
        continues: None,
        resources: current.resources.capture_on_control(usize::MAX).unwrap(),
        inputs: current.inputs.clone(),
        file_sources: current.file_sources.clone(),
    };
    let playback = playback_with_loop(&same, None).unwrap();
    *observed.next_submission.lock().unwrap() = Some((7, 13));
    session
        .publish_resident_seek(
            &same,
            session.project(),
            &mut current,
            playback,
            ResidentPublishContext {
                sink: &mut sink,
                admission: sampler_export::Admission::default(),
                metadata: canonical_metadata(&same, context(0)),
                policy: ResidentPublicationPolicy::InheritRuntime,
            },
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(current.submission.unwrap().audio_revision, 13);
}

fn sample_service() -> Service {
    sample_service_with_recovery(None)
}

fn sample_service_with_recovery(recovery: Option<std::path::PathBuf>) -> Service {
    let observed = Arc::new(Observed::default());
    let bytes = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES;
    Service::with_audio_sink_and_native_reservation(
        16,
        1 << 20,
        recovery,
        Box::new(OfflineSink {
            observed,
            pending: None,
        }),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: bytes * 2,
                max_construction_peak_bytes: bytes * 3,
            },
            max_scan_frames: 4096,
        },
    )
    .unwrap()
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
#[test]
#[ignore = "requires locally built signed sampler"]
fn signed_sampler_preserves_identity_and_exact_slices() {
    use crate::package_ingress::{InstallOutcome, PendingDeviceInstall, activate_installed};
    use crate::service::sampler_parameter::clear_sampler_state;
    use hex_devices::device_view::*;
    use hex_lattice_contract::{
        DeviceAssetKey, DeviceAssetReference, DeviceTypeId, NativeDeviceMetadata,
    };
    let kit = std::path::PathBuf::from(std::env::var_os("HEX_TEST_INSTRUMENTS").unwrap());
    let root = crate::test_temp::TempDir::new("signed-sampler");
    let InstallOutcome::Installed(record) =
        PendingDeviceInstall::inspect(&kit.join("sampler.hexdevice"))
            .unwrap()
            .install_approved(root.path())
            .unwrap()
    else {
        panic!("fresh library")
    };
    activate_installed(root.path(), &record).unwrap();
    let id = DeviceTypeId::new(&record.type_id).unwrap();
    let registry = hex_devices::native_instrument_registry().unwrap();
    let definition = registry.definition(id).unwrap();
    assert_eq!(
        definition.editor_type(),
        hex_devices::sampler::state::TYPE_ID
    );
    let empty = definition
        .default_state()
        .unwrap()
        .with_output_gain_millidb(-3000)
        .unwrap();
    assert!(is_empty_sampler_state_on_control(&empty));
    assert!(definition.descriptors_for_state(&empty).unwrap().is_empty());
    let (state, slot) = sampler_replacement_template_on_control(&empty, 44100).unwrap();
    let binding = DeviceAssetReference {
        slot,
        asset: DeviceAssetKey::new(9).unwrap(),
    };
    let loaded = state.with_asset_references(vec![binding]).unwrap();
    let trimmed =
        patch_sampler_parameter_on_control(SamplerParameter::StartFrame, &loaded, 31.).unwrap();
    let slice = patch_sampler_parameter_on_control(SamplerParameter::Mode, &trimmed, 2.).unwrap();
    let edited =
        patch_sampler_slices_on_control(SamplerSliceEdit::Add { frame: 12347 }, &slice).unwrap();
    assert_eq!(edited.type_id(), id);
    assert_eq!(edited.output_gain_millidb(), -3000);
    assert_eq!(
        definition.descriptors_for_state(&edited).unwrap(),
        hex_devices::sampler::catalog::DEFINITION.descriptors()
    );
    assert_eq!(edited.asset_references(), &[binding]);
    assert_eq!(
        sampler_slices_on_control(&edited).unwrap().unwrap().1,
        [31, 12347]
    );
    assert!(is_sampler_configuration_history_on_control(&slice, &edited).unwrap());
    let (next, _) = sampler_replacement_template_on_control(&edited, 800).unwrap();
    assert_eq!(next.type_id(), id);
    assert_eq!(sampler_slices_on_control(&next).unwrap().unwrap().1, [0]);
    assert_eq!(clear_sampler_state(&next).unwrap(), empty);
    exercise_sample_binding(id, None);
}

#[cfg(target_os = "macos")]
#[test]
fn resident_package_instrument_binds_and_replaces_a_sample() {
    use hex_lattice_contract::{DeviceTypeId, NativeDeviceMetadata};
    let files = sampler_export::tests::Files::new(true);
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../third_party/hex-device-abi-qual");
    let lib = files.source().with_file_name("resource.dylib");
    assert!(
        std::process::Command::new("clang")
            .arg("-dynamiclib")
            .arg("-I")
            .arg(source.join("include"))
            .arg(source.join("fixtures/resource_player_v1.c"))
            .arg("-o")
            .arg(&lib)
            .status()
            .unwrap()
            .success()
    );
    let definition = hex_device_packages::InstalledPackageInstrument::load_on_control(
        &lib,
        "hex.factory",
        [0x43; 32],
    )
    .unwrap();
    let id = definition.type_id();
    assert_eq!(id, DeviceTypeId::from_static("hex.pkg.resource_player"));
    let quiet = definition
        .patch_parameter(
            &definition.default_state().unwrap(),
            hex_lattice_contract::ParameterId::from_static(1),
            hex_lattice_contract::ParameterValue::Float(0.25),
        )
        .unwrap();
    hex_devices::publish_instrument_on_control(
        definition,
        hex_devices::InstalledPresentation {
            name: "player".into(),
            panel: None,
            presets: vec![("quiet".into(), quiet.clone())],
        },
    )
    .unwrap();
    exercise_sample_binding(id, Some(quiet));
}

#[test]
fn wavetable_browser_audio_replaces_and_reopens() {
    exercise_sample_binding(hex_devices::wavetable::WAVETABLE_TYPE_ID, None);
}

fn exercise_sample_binding(
    id: hex_lattice_contract::DeviceTypeId,
    preset: Option<hex_lattice_contract::NativeDeviceState>,
) {
    use crate::service::{SamplerLoadSlot, SamplerLoadTarget};
    let files = sampler_export::tests::Files::new(true);
    let other = sampler_export::tests::Files::new(false);
    if id == hex_devices::wavetable::WAVETABLE_TYPE_ID {
        for (file, n) in [(&files, 23usize), (&other, 31)] {
            let mut wav = std::fs::read(file.source()).unwrap();
            let samples = wav[44..].to_vec();
            wav.truncate(44);
            wav.extend(samples.repeat(n));
            let size = wav.len() as u32;
            wav[4..8].copy_from_slice(&(size - 8).to_le_bytes());
            wav[40..44].copy_from_slice(&(size - 44).to_le_bytes());
            std::fs::write(file.source(), wav).unwrap();
        }
    }
    let service = sample_service();
    let run = |request| {
        service.submit(request).unwrap();
        let event = sampler_export::tests::event(&service);
        assert!(event.error.is_none(), "{:?}", event.error);
        event
    };
    let initial = sampler_export::tests::event(&service);
    let generation = initial
        .state
        .canonical_audio_source
        .as_ref()
        .unwrap()
        .context()
        .project_generation;
    let added = run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "player".into(),
        },
    )));
    let track = added.state.project.tracks()[0].id();
    let inserted = run(Request::AddNativeDevice {
        track,
        class: hex_engine::NativeDeviceClass::Instrument,
        type_id: Box::new(id),
        before: None,
    });
    let load = |before: &crate::service::Event, request_id, path| {
        let instrument = before
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .unwrap();
        Request::LoadFirstSampler {
            request_id,
            project_generation: generation,
            revision: before.state.revision,
            target: SamplerLoadTarget::Track {
                track,
                slot: SamplerLoadSlot::Existing {
                    device: instrument.id(),
                    expected_state: instrument.state().clone(),
                },
            },
            path,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    };
    let first = run(load(&inserted, 1, files.source().to_owned()));
    if id == hex_devices::wavetable::WAVETABLE_TYPE_ID {
        let short = sampler_export::tests::Files::new(false);
        service
            .submit(load(&first, 2, short.source().to_owned()))
            .unwrap();
        let refused = sampler_export::tests::event(&service);
        assert!(
            refused
                .error
                .as_deref()
                .is_some_and(|e| e.contains("64 to 524288"))
        );
        assert_eq!(refused.state.project, first.state.project);
        assert_eq!(refused.state.revision, first.state.revision);
    }
    let second = run(load(&first, 3, other.source().to_owned()));
    let binding = |event: &crate::service::Event| {
        let project = &event.state.project;
        let instrument = project.track(track).unwrap().instrument().unwrap();
        let [reference] = instrument.state().asset_references() else {
            panic!("one sample")
        };
        assert_eq!(reference.slot.value(), 1);
        project
            .assets()
            .find(|asset| asset.id().value() == reference.asset.value())
            .unwrap()
            .path()
            .to_owned()
    };
    let instrument = first
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap();
    let mut additional = instrument.state().asset_references()[0];
    additional.slot = hex_lattice_contract::DeviceAssetSlot::new(2).unwrap();
    let multi = instrument
        .state()
        .clone()
        .with_asset_references(vec![instrument.state().asset_references()[0], additional])
        .unwrap();
    assert!(SamplerLoadSlot::device_sample_slot(&multi).is_none());
    assert_eq!(binding(&first), files.source());
    assert_eq!(binding(&second), other.source());
    assert_eq!(binding(&run(Request::Undo)), files.source());
    let redone = run(Request::Redo);
    assert_eq!(binding(&redone), other.source());
    if id == hex_devices::wavetable::WAVETABLE_TYPE_ID {
        let target = redone
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .unwrap();
        let owner = crate::service::preset::Owner {
            project_generation: generation,
            revision: redone.state.revision,
            device: target.id(),
            class: hex_engine::NativeDeviceClass::Instrument,
            type_id: id,
        };
        let recalled = run(Request::LoadPackagePreset { owner, index: 0 });
        assert_eq!(binding(&recalled), other.source());
        let next = recalled.state.project.device(target.id()).unwrap().state();
        assert_ne!(next.payload(), target.state().payload());
        assert_eq!(
            run(Request::Undo)
                .state
                .project
                .device(target.id())
                .unwrap()
                .state(),
            target.state()
        );
        assert_eq!(
            run(Request::Redo)
                .state
                .project
                .device(target.id())
                .unwrap()
                .state(),
            next
        );
    }
    if let Some(quiet) = preset {
        let owner = crate::service::preset::Owner {
            project_generation: generation,
            revision: redone.state.revision,
            device: redone
                .state
                .project
                .track(track)
                .unwrap()
                .instrument()
                .unwrap()
                .id(),
            class: hex_engine::NativeDeviceClass::Instrument,
            type_id: id,
        };
        let recalled = run(Request::LoadPackagePreset { owner, index: 0 });
        assert_eq!(binding(&recalled), other.source());
        assert_eq!(
            recalled
                .state
                .project
                .device(owner.device)
                .unwrap()
                .state()
                .payload(),
            quiet.payload()
        );
    }
    let path = files.source().with_file_name("player.hex");
    run(Request::SaveNew(path.clone()));
    let reopened = run(Request::Open(path));
    assert_eq!(binding(&reopened), other.source());
    let state = reopened
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .state();
    assert_eq!(state.type_id(), id);
    if hex_devices::device_previews::is_sampler(id) {
        assert!(
            hex_engine::sampler_parameter_value_on_control(
                hex_engine::SamplerParameter::EndFrame,
                state
            )
            .unwrap()
                > 0.
        );
    }
}

#[test]
fn resident_worker_opens_missing_sampler_offline_and_relinks_with_undo_redo() {
    let service = sample_service();
    let receive = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    };
    let run = |request| {
        service.submit(request).unwrap();
        let event = receive();
        assert!(event.error.is_none(), "{:?}", event.error);
        event
    };
    let initial = receive();
    let dir = std::env::temp_dir().join(format!(
        "hex-resident-sampler-relink-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let sample = dir.join("lead.wav");
    hex_export::write_float_wav_new(&sample, 48_000, 256, &AtomicBool::new(false), |buf| {
        for (i, frame) in buf.iter_mut().enumerate() {
            let v = (i as f32 * 0.05).sin() * 0.5;
            *frame = [v, -v];
        }
        Ok(())
    })
    .unwrap();
    let loaded = run(Request::LoadFirstSampler {
        request_id: 1,
        project_generation: initial
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .context()
            .project_generation,
        revision: initial.state.revision,
        target: crate::service::SamplerLoadTarget::NewTrack { before_track: None },
        path: sample.clone(),
        cancel: Arc::new(AtomicBool::new(false)),
    });
    let asset = loaded.state.project.assets().next().unwrap().id();
    let saved = dir.join("song.hex");
    run(Request::SaveNew(saved.clone()));

    let moved = dir.join("moved/lead.wav");
    std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
    std::fs::rename(&sample, &moved).unwrap();

    // Open offline on resident sink, relink in place, then Undo / Redo / relink copy.
    let opened = run(Request::Open(saved.clone()));
    assert!(opened.state.project.asset_offline(asset));

    let relinked = run(Request::RelinkMedia(BTreeMap::from([(
        asset,
        moved.clone(),
    )])));
    assert!(!relinked.state.project.asset_offline(asset));
    assert_eq!(relinked.state.project.asset(asset).unwrap().path(), moved);

    let undone = run(Request::Undo);
    assert!(undone.state.project.asset_offline(asset));
    assert_eq!(undone.state.project.asset(asset).unwrap().path(), sample);

    let redone = run(Request::Redo);
    assert!(!redone.state.project.asset_offline(asset));
    assert_eq!(redone.state.project.asset(asset).unwrap().path(), moved);

    run(Request::Undo);
    let copy = dir.join("copy/lead.wav");
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::fs::copy(&moved, &copy).unwrap();
    let relinked_copy = run(Request::RelinkMedia(BTreeMap::from([(
        asset,
        copy.clone(),
    )])));
    assert!(!relinked_copy.state.project.asset_offline(asset));
    assert_eq!(
        relinked_copy.state.project.asset(asset).unwrap().path(),
        copy
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resident_sampler_slice_edit_add_move_remove_and_undo_roundtrip() {
    let dir = std::env::temp_dir().join(format!("hex-slice-edit-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sample = dir.join("break.wav");
    let mut index = 0;
    hex_export::write_float_wav_new(&sample, 48_000, 48_000, &AtomicBool::new(false), |buf| {
        for frame in buf.iter_mut() {
            let phase = index % 12000;
            *frame = [(1.0 - phase as f32 / 64.).max(0.); 2];
            index += 1;
        }
        Ok(())
    })
    .unwrap();

    let observed = Arc::new(Observed::default());
    let bytes = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES;
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        1 << 20,
        None,
        Box::new(OfflineSink {
            observed,
            pending: None,
        }),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: bytes * 2,
                max_construction_peak_bytes: bytes * 3,
            },
            max_scan_frames: 100_000,
        },
    )
    .unwrap();
    let receive = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    };
    let initial = receive();
    let run = |request: Request| {
        service.submit(request).unwrap();
        let event = receive();
        assert!(event.error.is_none(), "unexpected error: {:?}", event.error);
        event
    };
    let generation = initial
        .state
        .canonical_audio_source
        .as_ref()
        .unwrap()
        .context()
        .project_generation;
    let loaded = run(Request::LoadFirstSampler {
        request_id: 1,
        project_generation: generation,
        revision: initial.state.revision,
        target: crate::service::SamplerLoadTarget::NewTrack { before_track: None },
        path: sample,
        cancel: Arc::new(AtomicBool::new(false)),
    });
    let track = loaded.state.project.tracks()[0].id();
    let device = loaded.state.project.tracks()[0].instrument().unwrap().id();

    let sliced = run(Request::SamplerEdit(SamplerEdit::Parameter(
        SamplerParameterEdit {
            request_id: 2,
            project_generation: generation,
            revision: loaded.state.revision,
            owner: SamplerParameterOwner::Track(track),
            device,
            parameter: hex_engine::SamplerParameter::Mode,
            value: 2.0,
            cancel: Arc::new(AtomicBool::new(false)),
        },
    )));
    let added = run(Request::SamplerEdit(SamplerEdit::Slice(
        crate::service::SamplerSliceEditRequest {
            request_id: 3,
            project_generation: generation,
            revision: sliced.state.revision,
            owner: SamplerParameterOwner::Track(track),
            device,
            edit: hex_engine::SamplerSliceEdit::Add { frame: 400 }.into(),
            cancel: Arc::new(AtomicBool::new(false)),
        },
    )));
    assert_eq!(
        hex_engine::sampler_slices_on_control(added.state.project.device(device).unwrap().state())
            .unwrap()
            .unwrap()
            .1,
        vec![0, 400]
    );
    let moved = run(Request::SamplerEdit(SamplerEdit::Slice(
        crate::service::SamplerSliceEditRequest {
            request_id: 4,
            project_generation: generation,
            revision: added.state.revision,
            owner: SamplerParameterOwner::Track(track),
            device,
            edit: hex_engine::SamplerSliceEdit::Move {
                index: 1,
                frame: 600,
            }
            .into(),
            cancel: Arc::new(AtomicBool::new(false)),
        },
    )));
    assert_eq!(
        hex_engine::sampler_slices_on_control(moved.state.project.device(device).unwrap().state())
            .unwrap()
            .unwrap()
            .1,
        vec![0, 600]
    );
    let undone = run(Request::Undo);
    assert_eq!(
        hex_engine::sampler_slices_on_control(undone.state.project.device(device).unwrap().state())
            .unwrap()
            .unwrap()
            .1,
        vec![0, 400]
    );
    let removed = run(Request::SamplerEdit(SamplerEdit::Slice(
        crate::service::SamplerSliceEditRequest {
            request_id: 5,
            project_generation: generation,
            revision: undone.state.revision,
            owner: SamplerParameterOwner::Track(track),
            device,
            edit: hex_engine::SamplerSliceEdit::Remove { index: 1 }.into(),
            cancel: Arc::new(AtomicBool::new(false)),
        },
    )));
    assert_eq!(
        hex_engine::sampler_slices_on_control(
            removed.state.project.device(device).unwrap().state()
        )
        .unwrap()
        .unwrap()
        .1,
        vec![0]
    );
    let detect = |revision, cancelled| {
        Request::SamplerEdit(SamplerEdit::Slice(
            crate::service::SamplerSliceEditRequest {
                request_id: 6,
                project_generation: generation,
                revision,
                owner: SamplerParameterOwner::Track(track),
                device,
                edit: crate::service::SamplerSliceAction::Detect,
                cancel: Arc::new(AtomicBool::new(cancelled)),
            },
        ))
    };
    for request in [
        detect(removed.state.revision, true),
        detect(sliced.state.revision, false),
    ] {
        service.submit(request).unwrap();
        let refused = receive();
        assert!(refused.error.is_some());
        assert_eq!(removed.state.revision, refused.state.revision);
    }
    let chopped = run(detect(removed.state.revision, false));
    let (_, starts) = hex_engine::sampler_slices_on_control(
        chopped.state.project.device(device).unwrap().state(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(starts.len(), 4);
    for (i, start) in starts.iter().enumerate() {
        assert!(start.abs_diff(i * 12_000) < 600, "{starts:?}");
    }
    let restored = run(Request::Undo);
    assert_eq!(
        restored.state.project.device(device).unwrap().state(),
        removed.state.project.device(device).unwrap().state()
    );
    let redone = run(Request::Redo);
    assert_eq!(
        redone.state.project.device(device).unwrap().state(),
        chopped.state.project.device(device).unwrap().state()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resident_sampler_loop_region_shift_and_clear_round_trip_with_undo() {
    let dir = std::env::temp_dir().join(format!(
        "hex-sampler-loop-clear-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let sample = dir.join("loop.wav");
    hex_export::write_float_wav_new(&sample, 48_000, 1000, &AtomicBool::new(false), |buf| {
        for frame in buf.iter_mut() {
            *frame = [0.25, -0.25];
        }
        Ok(())
    })
    .unwrap();

    let observed = Arc::new(Observed::default());
    let bytes = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES;
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        1 << 20,
        None,
        Box::new(OfflineSink {
            observed,
            pending: None,
        }),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: bytes * 2,
                max_construction_peak_bytes: bytes * 3,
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
    let initial = receive();
    let run = |request: Request| {
        service.submit(request).unwrap();
        let event = receive();
        assert!(event.error.is_none(), "unexpected error: {:?}", event.error);
        event
    };
    let generation = initial
        .state
        .canonical_audio_source
        .as_ref()
        .unwrap()
        .context()
        .project_generation;
    let loaded = run(Request::LoadFirstSampler {
        request_id: 1,
        project_generation: generation,
        revision: initial.state.revision,
        target: crate::service::SamplerLoadTarget::NewTrack { before_track: None },
        path: sample,
        cancel: Arc::new(AtomicBool::new(false)),
    });
    let track = loaded.state.project.tracks()[0].id();
    let device = loaded.state.project.tracks()[0].instrument().unwrap().id();
    let owner = SamplerParameterOwner::Track(track);

    let classic = run(Request::SamplerEdit(SamplerEdit::Parameter(
        SamplerParameterEdit {
            request_id: 2,
            project_generation: generation,
            revision: loaded.state.revision,
            owner,
            device,
            parameter: hex_engine::SamplerParameter::Mode,
            value: 0.0,
            cancel: Arc::new(AtomicBool::new(false)),
        },
    )));
    let looped = run(Request::SamplerEdit(SamplerEdit::Parameter(
        SamplerParameterEdit {
            request_id: 3,
            project_generation: generation,
            revision: classic.state.revision,
            owner,
            device,
            parameter: hex_engine::SamplerParameter::LoopEnabled,
            value: 1.0,
            cancel: Arc::new(AtomicBool::new(false)),
        },
    )));
    let region_a = run(Request::SamplerEdit(SamplerEdit::LoopRegion(
        crate::service::SamplerLoopRegionEdit {
            request_id: 4,
            project_generation: generation,
            revision: looped.state.revision,
            owner,
            device,
            loop_start: 100,
            loop_end: 300,
            cancel: Arc::new(AtomicBool::new(false)),
        },
    )));
    let read_loop = |event: &crate::service::Event| {
        let state = event.state.project.device(device).unwrap().state();
        (
            hex_engine::sampler_parameter_value_on_control(
                hex_engine::SamplerParameter::LoopStartFrame,
                state,
            )
            .unwrap(),
            hex_engine::sampler_parameter_value_on_control(
                hex_engine::SamplerParameter::LoopEndFrame,
                state,
            )
            .unwrap(),
        )
    };
    assert_eq!(read_loop(&region_a), (100.0, 300.0));

    // Disjoint right shift (100..300 -> 500..700) succeeds atomically.
    let shifted_right = run(Request::SamplerEdit(SamplerEdit::LoopRegion(
        crate::service::SamplerLoopRegionEdit {
            request_id: 5,
            project_generation: generation,
            revision: region_a.state.revision,
            owner,
            device,
            loop_start: 500,
            loop_end: 700,
            cancel: Arc::new(AtomicBool::new(false)),
        },
    )));
    assert_eq!(read_loop(&shifted_right), (500.0, 700.0));

    // Disjoint left shift (500..700 -> 50..250) succeeds atomically and Undo restores 500..700 in one step.
    let shifted_left = run(Request::SamplerEdit(SamplerEdit::LoopRegion(
        crate::service::SamplerLoopRegionEdit {
            request_id: 6,
            project_generation: generation,
            revision: shifted_right.state.revision,
            owner,
            device,
            loop_start: 50,
            loop_end: 250,
            cancel: Arc::new(AtomicBool::new(false)),
        },
    )));
    assert_eq!(read_loop(&shifted_left), (50.0, 250.0));
    let undone_shift = run(Request::Undo);
    assert_eq!(read_loop(&undone_shift), (500.0, 700.0));

    // Clear resets Sampler to empty state and Undo restores the loaded sample & loop bounds.
    let cleared = run(Request::SamplerEdit(SamplerEdit::Clear(
        crate::service::SamplerClearEdit {
            request_id: 7,
            project_generation: generation,
            revision: undone_shift.state.revision,
            owner,
            device,
            cancel: Arc::new(AtomicBool::new(false)),
        },
    )));
    assert!(hex_engine::is_empty_sampler_state_on_control(
        cleared.state.project.device(device).unwrap().state()
    ));
    let restored = run(Request::Undo);
    assert!(!hex_engine::is_empty_sampler_state_on_control(
        restored.state.project.device(device).unwrap().state()
    ));
    assert_eq!(read_loop(&restored), (500.0, 700.0));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn paired_eq_automation_commits_with_resident_sampler_as_one_undo_step() {
    use hex_devices::eq::{EqState, Node, NodeId, NodeParameter};
    use hex_project::{
        AutomationCommand, AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime,
    };
    let files = sampler_export::tests::Files::new(false);
    let service = sample_service();
    let receive = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    };
    let run = |request| {
        service.submit(request).unwrap();
        let event = receive();
        assert!(event.error.is_none(), "{:?}", event.error);
        event
    };
    let initial = receive();
    let project_generation = initial
        .state
        .canonical_audio_source
        .as_ref()
        .unwrap()
        .context()
        .project_generation;
    let loaded = run(Request::LoadFirstSampler {
        request_id: 1,
        project_generation,
        revision: initial.state.revision,
        target: crate::service::SamplerLoadTarget::NewTrack { before_track: None },
        path: files.source().to_owned(),
        cancel: Arc::new(AtomicBool::new(false)),
    });
    let track = loaded.state.project.tracks()[0].id();
    let mut eq = EqState::default();
    let id = NodeId::new(1).unwrap();
    eq.add(Node::new(id, 120.0, 0.0, 0).unwrap()).unwrap();
    let inserted = run(Request::Edit(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: eq.encode().unwrap(),
        }
        .into(),
    ));
    let Some(Created::Device(device)) = inserted.created else {
        panic!("eq")
    };
    let automation_commands = [NodeParameter::Frequency, NodeParameter::Gain]
        .into_iter()
        .map(|field| {
            AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target: hex_lattice_contract::DeviceAutomationTarget::Parameter(
                    id.parameter(field).unwrap(),
                ),
                points: vec![AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(0.5).unwrap(),
                    outgoing: AutomationInterpolation::Linear,
                }],
            }
            .into()
        })
        .collect();
    let pass = crate::automation_pass::AutomationPassCommit {
        automation_commands,
        mode_downgrade: None,
    };
    let lane_count =
        |project: &hex_project::Project| project.device(device).unwrap().automation().len();
    for (generation, revision) in [
        (project_generation, loaded.state.revision),
        (project_generation + 1, inserted.state.revision),
    ] {
        service
            .submit(Request::CommitAutomationPass {
                project_generation: generation,
                revision,
                pass: pass.clone(),
            })
            .unwrap();
        let refused = receive();
        assert_eq!(refused.state.revision, inserted.state.revision);
        assert_eq!(lane_count(&refused.state.project), 0);
        assert!(
            refused
                .error
                .as_deref()
                .is_some_and(|error| error.contains("project changed")),
            "stale automation must be visibly refused: {:?}",
            refused.error
        );
    }
    let committed = run(Request::CommitAutomationPass {
        project_generation,
        revision: inserted.state.revision,
        pass,
    });
    assert_eq!(lane_count(&committed.state.project), 2);
    assert_eq!(lane_count(&run(Request::Undo).state.project), 0);
    assert_eq!(lane_count(&run(Request::Redo).state.project), 2);
}

#[test]
fn sampler_sync_and_grains_undo_redo_and_reopen_keep_the_original_binding() {
    use hex_engine::SamplerParameter::*;
    for (parameter, value) in [(SyncBeats, 3.5), (GrainEnabled, 1.)] {
        assert_playback_roundtrip(parameter, value);
    }
}
fn assert_playback_roundtrip(parameter: hex_engine::SamplerParameter, value: f64) {
    use crate::service::{SamplerEdit, SamplerParameterEdit, SamplerParameterOwner};
    use sampler_export::tests::{Files, event};
    let files = Files::new(true);
    let saved = files.source().with_file_name("sync.hex");
    let service = sample_service();
    let initial = event(&service);
    let project_generation = initial
        .state
        .canonical_audio_source
        .as_ref()
        .unwrap()
        .context()
        .project_generation;
    service
        .submit(Request::LoadFirstSampler {
            request_id: 9,
            project_generation,
            revision: initial.state.revision,
            target: crate::service::SamplerLoadTarget::NewTrack { before_track: None },
            path: files.source().to_owned(),
            cancel: Arc::new(AtomicBool::new(false)),
        })
        .unwrap();
    let loaded = event(&service);
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    let track = loaded.state.project.tracks()[0].id();
    let device = loaded.state.project.tracks()[0].instrument().unwrap().id();
    let state = |e: &Event| {
        assert!(e.error.is_none(), "{:?}", e.error);
        e.state.project.device(device).unwrap().state().clone()
    };
    let original = state(&loaded);
    service
        .submit(Request::SamplerEdit(SamplerEdit::Parameter(
            SamplerParameterEdit {
                request_id: 10,
                project_generation,
                revision: loaded.state.revision,
                owner: SamplerParameterOwner::Track(track),
                device,
                parameter,
                value,
                cancel: Arc::new(AtomicBool::new(false)),
            },
        )))
        .unwrap();
    let synced = state(&event(&service));
    assert_eq!(
        hex_engine::sampler_parameter_value_on_control(parameter, &synced).unwrap(),
        value
    );
    assert_eq!(synced.asset_references(), original.asset_references());
    service.submit(Request::Undo).unwrap();
    assert_eq!(state(&event(&service)), original);
    service.submit(Request::Redo).unwrap();
    assert_eq!(state(&event(&service)), synced);
    service.submit(Request::SaveNew(saved.clone())).unwrap();
    assert!(event(&service).error.is_none());
    service.submit(Request::Open(saved)).unwrap();
    assert_eq!(state(&event(&service)), synced);
}

fn audition_sampler_original(
    session: &Session,
    current: &Snapshot,
    sink: &mut OfflineSink,
    incoming: &sampler_export::tests::Files,
) -> resident_preview::Preview {
    let track = &session.project().tracks()[0];
    let target = clip_audition::Target::Sampler(SamplerFileAudition {
        context: context(2),
        owner: hex_project::InstrumentAssetOwner::Track(track.id()),
        device: track.instrument().unwrap().id(),
        path: incoming.source().to_owned(),
    });
    let identity = resident_preview::Identity::Clip(target.clone());
    let (project, snapshot) = session
        .prepare_resident_preview(
            target.edit(),
            identity.clone(),
            ResidentSinkContext {
                context: context(2),
                sink,
                admission: Default::default(),
            },
            current,
            None,
            None,
        )
        .unwrap();
    resident_preview::Preview {
        project,
        snapshot,
        identity,
    }
}

#[test]
fn sampler_browser_preview_prepares_a_new_original_without_committing_it() {
    let files = sampler_export::tests::Files::new(false);
    let incoming = sampler_export::tests::Files::new(true);
    let mut session = interactive_sampler_session(&files);
    let mut sink = OfflineSink {
        observed: Arc::default(),
        pending: None,
    };
    let current = prepare_sampler_note(&mut session, &mut sink);
    let before = session.project().snapshot();
    let track = &session.project().tracks()[0];
    let device = track.instrument().unwrap();
    let next = session.project().peek_next_asset_id().unwrap();
    let resident_preview::Preview {
        project,
        snapshot: preview,
        ..
    } = audition_sampler_original(&session, &current, &mut sink, &incoming);
    assert_eq!(
        preview.source_origin,
        ResidentSourceOrigin::ClipSamplePreview
    );
    assert_eq!(
        project
            .device(device.id())
            .unwrap()
            .state()
            .asset_references()[0]
            .asset
            .value(),
        next.value()
    );
    // The mono original and stereo choice share a left channel. Rendering
    // after staging has ended also exercises the prepared resource lifetime.
    assert_eq!(render(&preview)[0], [0.125, -0.25]);
    assert_eq!(render(&current)[0], [0.125, 0.125]);
    assert_eq!(session.project().snapshot(), before);
    assert!(session.native_source(next).is_none());
}

#[test]
fn sampler_browser_preview_commit_keeps_a_sounding_note_and_rereads_changed_files() {
    use hex_engine::{PlaybackAction, PlaybackCommand};
    for changed in [false, true] {
        let files = sampler_export::tests::Files::new(false);
        let incoming = sampler_export::tests::Files::new(true);
        let mut session = interactive_sampler_session(&files);
        let mut sink = OfflineSink {
            observed: Arc::default(),
            pending: None,
        };
        let current = prepare_sampler_note(&mut session, &mut sink);
        let track = &session.project().tracks()[0];
        let owner = hex_project::InstrumentAssetOwner::Track(track.id());
        let device = track.instrument().unwrap().id();
        let preview = audition_sampler_original(&session, &current, &mut sink, &incoming);
        let reference = render(&preview.snapshot);
        let mut running = super::super::playback_with_loop(&preview.snapshot, None).unwrap();
        running
            .try_apply_action(PlaybackAction::Transport(PlaybackCommand::Play))
            .unwrap();
        let mut frame = [[0.0; 2]; 1];
        running.render(&mut frame).unwrap();
        assert_eq!(frame[0], [0.125, -0.25]);
        if changed {
            std::fs::copy(files.source(), incoming.source()).unwrap();
        }
        let edit = SamplerEdit::Replacement(Box::new(SamplerReplacementEdit {
            request_id: 3,
            project_generation: 0,
            revision: 2,
            owner,
            device,
            expected_state: session.project().device(device).unwrap().state().clone(),
            path: incoming.source().to_owned(),
            cancel: Arc::new(AtomicBool::new(false)),
        }));
        let (_, committed) = session
            .sampler_resident_edit(
                edit,
                context(3),
                &mut sink,
                sampler_export::Admission {
                    preview: Some(&preview),
                    ..Default::default()
                },
                Some(&current),
            )
            .unwrap()
            .unwrap();
        let mut loaded = super::super::playback_with_loop(&committed, None).unwrap();
        loaded.try_inherit_runtime_from(&mut running).unwrap();
        if changed {
            assert_eq!(render(&committed)[0], [0.125, 0.125]);
        } else {
            assert_eq!(
                loaded.restart_diagnostic(),
                None,
                "committing an unchanged audition restarted playback"
            );
            drop(running);
            drop(preview);
            // The project runs at twice the source rate. Compare every
            // interpolated frame with the uninterrupted render.
            let mut rest = [[0.0; 2]; 11];
            loaded.render(&mut rest).unwrap();
            assert_eq!(rest, reference[1..]);
            check_edits_after_sampler_commit(&mut session, &mut sink, committed, loaded);
        }
    }
}

fn check_edits_after_sampler_commit(
    session: &mut Session,
    sink: &mut OfflineSink,
    mut current: Snapshot,
    mut running: Playback,
) {
    use hex_project::{BeatTime, MidiCommand, TrackCommand};
    let receiver = &session.project().tracks()[0];
    let track = receiver.id();
    let note = receiver.midi_clips()[0].notes()[0].id();
    let edits = [
        Command::from(MidiCommand::UpdateMidiNote {
            note,
            start: BeatTime::from_ratio(1, 4).unwrap(),
            duration: BeatTime::from_ratio(1, 2).unwrap(),
            pitch: 60,
            channel: 0,
            velocity: 127,
        }),
        Command::from(TrackCommand::Gain { track, gain: 0.25 }),
        Command::from(TrackCommand::ToggleSolo {
            track,
            exclusive: true,
        }),
    ];
    for (revision, edit) in (4..).zip(edits) {
        let (_, updated) = command(session, &current, sink, edit, revision);
        let mut next = super::super::playback_with_loop(&updated, None).unwrap();
        next.try_inherit_runtime_from(&mut running).unwrap();
        assert_eq!(next.restart_diagnostic(), None, "edit {revision}");
        next.render(&mut [[0.0; 2]; 16]).unwrap();
        running = next;
        current = updated;
    }
    assert!(session.project().track(track).unwrap().soloed());
    // The moved attack should sound at the new level on the same transport.
    let mut minimum = 0.0_f32;
    for _ in 0..256 {
        let mut block = [[0.0; 2]; 16];
        running.render(&mut block).unwrap();
        for frame in block {
            minimum = minimum.min(frame[1]);
        }
    }
    assert!(
        (minimum + 0.0625).abs() < 1e-5,
        "attack after Solo {minimum}"
    );
}

#[test]
fn saved_sampler_clip_reimports_with_its_source_and_recovers_earlier_library_items() {
    use crate::service::{TrackClipboardAction, saved_project_tracks};
    use sampler_export::tests::{Files, event};
    let files = Files::new(true);
    let directory = crate::test_temp::TempDir::new("clip-roundtrip");
    let service =
        sample_service_with_recovery(Some(directory.path().join("recovery/untitled.hex-journal")));
    let initial = event(&service);
    let project_generation = initial
        .state
        .canonical_audio_source
        .as_ref()
        .unwrap()
        .context()
        .project_generation;
    let run = |request| {
        service.submit(request).unwrap();
        let reply = event(&service);
        assert!(reply.error.is_none(), "{:?}", reply.error);
        reply
    };
    let loaded = run(Request::LoadFirstSampler {
        request_id: 9,
        project_generation,
        revision: initial.state.revision,
        target: crate::service::SamplerLoadTarget::NewTrack { before_track: None },
        path: files.source().to_owned(),
        cancel: Arc::new(AtomicBool::new(false)),
    });
    let track = loaded.state.project.tracks()[0].id();
    let placed = run(Request::Edit(Command::from(
        hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: hex_project::BeatTime::ZERO,
            length: hex_project::BeatTime::ONE,
        },
    )));
    let clip = placed.state.project.tracks()[0].midi_clips()[0].id();
    let original = run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiNote {
            clip,
            start: hex_project::BeatTime::ZERO,
            duration: hex_project::BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 80,
        },
    )));
    run(Request::SaveLibraryItem {
        project_generation,
        revision: original.state.revision,
        track,
        clip: Some(clip),
        directory: directory.path().to_owned(),
        control: Default::default(),
    });
    let path = std::fs::read_dir(directory.path())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|ext| ext == "hexclip"))
        .unwrap();
    assert!(!directory.path().join("samples").exists());
    let original_bytes = std::fs::read(files.source()).unwrap();
    std::fs::remove_file(files.source()).unwrap();
    let (saved, _) = hex_storage::library_item::load_with_token(&path).unwrap();
    assert!(saved.assets().next().unwrap().original_source().is_some());
    let source = saved_project_tracks(path)
        .unwrap()
        .remove(0)
        .at_library_drop(None, hex_project::BeatTime::ONE);
    let inserted = run(Request::TrackClipboard {
        project_generation,
        revision: original.state.revision,
        action: TrackClipboardAction::Import {
            source,
            before: Some(track),
        },
    });
    let tracks = inserted.state.project.tracks();
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[1].id(), track);
    assert_eq!(
        tracks[0].midi_clips()[0].start(),
        hex_project::BeatTime::ONE
    );
    assert!(tracks[0].instrument().is_some());
    assert_eq!(
        run(Request::Undo).state.project.tracks(),
        original.state.project.tracks()
    );
    assert_eq!(run(Request::Redo).state.project.tracks(), tracks);

    // Earlier files saved only the collected sample's byte fingerprint.
    let mut image = saved.snapshot();
    image.assets[0].original_source = None;
    let legacy = directory.path().join("legacy.hexclip");
    let project = hex_project::Project::from_snapshot(image).unwrap();
    std::fs::create_dir(directory.path().join("samples")).unwrap();
    std::fs::write(
        directory
            .path()
            .join(project.assets().next().unwrap().path()),
        original_bytes,
    )
    .unwrap();
    let mut bytes = b"HEXCLP01".to_vec();
    bytes.extend(project.sample_rate().to_le_bytes());
    bytes.extend(0_u32.to_le_bytes());
    bytes.extend(hex_storage::encode(&project).unwrap());
    std::fs::write(&legacy, bytes).unwrap();
    let destination = sample_service();
    let before = event(&destination);
    let source = saved_project_tracks(legacy).unwrap().remove(0);
    let import = || Request::TrackClipboard {
        project_generation: before
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .context()
            .project_generation,
        revision: before.state.revision,
        action: TrackClipboardAction::Import {
            source: source.clone(),
            before: None,
        },
    };
    let sample = directory
        .path()
        .join(project.assets().next().unwrap().path());
    let original = std::fs::read(&sample).unwrap();
    let mut changed = original.clone();
    *changed.last_mut().unwrap() ^= 1;
    std::fs::write(&sample, changed).unwrap();
    destination.submit(import()).unwrap();
    let refused = event(&destination);
    assert!(
        refused
            .error
            .as_deref()
            .is_some_and(|s| s.contains("could not be verified"))
    );
    assert_eq!(refused.state.revision, before.state.revision);
    assert!(refused.state.project.tracks().is_empty());
    std::fs::write(&sample, original).unwrap();
    destination.submit(import()).unwrap();
    let restored = event(&destination);
    assert!(restored.error.is_none(), "{:?}", restored.error);
    assert_eq!(restored.state.project.tracks()[0].midi_clips().len(), 1);
    let restored_image = directory.path().join("recovered.hex");
    destination
        .submit(Request::SaveNew(restored_image.clone()))
        .unwrap();
    let saved = event(&destination);
    assert!(saved.error.is_none(), "{:?}", saved.error);
    destination.submit(Request::Open(restored_image)).unwrap();
    let reopened = event(&destination);
    assert!(reopened.error.is_none(), "{:?}", reopened.error);
    assert!(
        reopened
            .state
            .project
            .assets()
            .next()
            .unwrap()
            .original_source()
            .is_some()
    );
}
