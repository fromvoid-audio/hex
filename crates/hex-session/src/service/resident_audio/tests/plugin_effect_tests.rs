//! Canonical request/admission tests only. This sink deliberately cannot admit
//! VST3 state; actual helper/endpoint/PCM qualification belongs to the native consumer.
use super::*;

fn reservation() -> crate::ResidentNativeReservation {
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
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
    }
}
fn receive(service: &Service) -> Event {
    service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap()
}
fn insertion(state: &ViewState) -> PluginEffectInsertion {
    PluginEffectInsertion {
        context: hex_engine::AudioSourceContext {
            project_generation: 0,
            editor_revision: state.revision,
        },
        selection: PluginEffectSelection {
            module: PathBuf::from("/original-fixture.vst3"),
            executable: "Contents/MacOS/fixture".into(),
            cid: [1; 16],
            executable_sha256: "1".repeat(64),
            info_sha256: "2".repeat(64),
        }
        .into(),
        destination: PluginEffectDestination::Main,
        before: None,
        track_device_name: None,
        control: Arc::new(PluginEffectControl::default()),
    }
}
fn service() -> (Service, Arc<Observed>, Event) {
    let observed = Arc::new(Observed::default());
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        1024,
        None,
        Box::new(OfflineSink {
            observed: Arc::clone(&observed),
            pending: None,
        }),
        reservation(),
    )
    .unwrap();
    let initial = receive(&service);
    assert!(initial.error.as_ref().unwrap().contains("fixture offline"));
    (service, observed, initial)
}

#[test]
fn pending_plugin_request_is_not_a_terminal_and_cancel_wakes_without_native_readiness() {
    let (service, observed, initial) = service();
    let request = insertion(&initial.state);
    service
        .submit(Request::InsertPluginEffect(request.clone()))
        .unwrap();
    let pending = receive(&service);
    assert!(pending.request_complete);
    assert!(pending.plugin_effect_complete.is_empty());
    assert_eq!(pending.state.project, initial.state.project);
    assert_eq!(observed.plugin_preparations.load(Ordering::Acquire), 1);

    // Reusing the same request cannot retire the original preparation.
    service
        .submit(Request::InsertPluginEffect(request.clone()))
        .unwrap();
    let duplicate = receive(&service);
    assert!(duplicate.error.unwrap().contains("already submitted"));
    assert!(duplicate.plugin_effect_complete.is_empty());
    assert!(observed.plugin_terminals.lock().unwrap().is_empty());

    assert!(request.control.cancel());
    let cancelled = receive(&service);
    assert!(!cancelled.request_complete);
    assert_eq!(cancelled.plugin_effect_complete.len(), 1);
    assert!(!cancelled.plugin_effect_complete[0].accepted);
    assert!(Arc::ptr_eq(
        &cancelled.plugin_effect_complete[0].control,
        &request.control
    ));
    assert_eq!(cancelled.state.project, initial.state.project);
    assert!(!cancelled.state.can_undo);
    assert_eq!(observed.plugin_preparations.load(Ordering::Acquire), 1);
    let terminals = observed.plugin_terminals.lock().unwrap();
    assert_eq!(terminals.len(), 1);
    assert!(Arc::ptr_eq(&terminals[0].0, &request.control));
    assert!(!terminals[0].1);
    assert!(!request.control.cancel());
    assert!(request.control.is_cancelled());
}

#[test]
fn canonical_edit_invalidates_pending_plugin_in_the_same_event_without_retargeting() {
    let (service, observed, initial) = service();
    let request = insertion(&initial.state);
    service
        .submit(Request::InsertPluginEffect(request.clone()))
        .unwrap();
    receive(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "next".into(),
            },
        )))
        .unwrap();
    let edited = receive(&service);
    assert!(edited.error.is_none(), "{:?}", edited.error);
    assert!(edited.request_complete);
    assert_eq!(edited.state.revision, initial.state.revision + 1);
    assert_eq!(edited.state.project.tracks().len(), 1);
    assert!(edited.state.project.main_devices().is_empty());
    assert_eq!(edited.plugin_effect_complete.len(), 1);
    assert!(!edited.plugin_effect_complete[0].accepted);
    assert!(Arc::ptr_eq(
        &edited.plugin_effect_complete[0].control,
        &request.control
    ));
    assert_eq!(observed.plugin_preparations.load(Ordering::Acquire), 1);
    service.submit(Request::Undo).unwrap();
    let undone = receive(&service);
    assert!(undone.error.is_none(), "{:?}", undone.error);
    assert!(undone.state.project.tracks().is_empty());
    assert!(!undone.state.can_undo);
}

#[test]
fn native_ready_continuation_refuses_wrong_provider_without_history_or_fifo_completion() {
    let (service, observed, initial) = service();
    let request = insertion(&initial.state);
    service
        .submit(Request::InsertPluginEffect(request.clone()))
        .unwrap();
    receive(&service);
    observed.plugin_ready.store(true, Ordering::Release);
    let refused = receive(&service);
    assert!(!refused.request_complete);
    assert!(refused.error.unwrap().contains("different device provider"));
    assert_eq!(refused.plugin_effect_complete.len(), 1);
    assert!(!refused.plugin_effect_complete[0].accepted);
    assert!(Arc::ptr_eq(
        &refused.plugin_effect_complete[0].control,
        &request.control
    ));
    assert_eq!(refused.state.project, initial.state.project);
    assert!(!refused.state.can_undo);
    assert_eq!(observed.plugin_preparations.load(Ordering::Acquire), 2);
    assert_eq!(observed.plugin_terminals.lock().unwrap().len(), 1);
}

#[test]
fn invalid_plugin_metadata_and_stale_context_never_reach_native_preparation() {
    let (service, observed, initial) = service();
    for case in 0..6 {
        let mut request = insertion(&initial.state);
        let crate::service::PluginSourceSelection::Vst3(selection) = &mut request.selection else {
            panic!("vst3 fixture")
        };
        match case {
            0 => request.context.project_generation += 1,
            1 => selection.module = "/original\0fixture.vst3".into(),
            2 => selection.executable = "../other".into(),
            3 => selection.executable_sha256 = "A".repeat(64),
            4 => selection.cid = [0; 16],
            _ => {
                assert!(request.control.cancel());
            }
        }
        service
            .submit(Request::InsertPluginEffect(request.clone()))
            .unwrap();
        let refused = receive(&service);
        assert!(refused.request_complete);
        assert!(refused.error.is_some());
        assert_eq!(refused.plugin_effect_complete.len(), 1);
        assert!(!refused.plugin_effect_complete[0].accepted);
        assert!(Arc::ptr_eq(
            &refused.plugin_effect_complete[0].control,
            &request.control
        ));
        assert_eq!(refused.state.project, initial.state.project);
        assert!(!refused.state.can_undo);
    }
    assert_eq!(observed.plugin_preparations.load(Ordering::Acquire), 0);
    assert!(observed.plugin_terminals.lock().unwrap().is_empty());
}

#[test]
fn cancelling_pad_preparation_never_installs_a_placeholder_track() {
    let (service, observed, _) = service();
    let state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        hex_lattice_contract::DRUM_RACK_TYPE_ID,
    )
    .unwrap();
    let key = hex_engine::drum_rack_drop::full_grid(&state)
        .unwrap()
        .remove(0);
    service
        .submit(Request::Edit(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "kit".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state,
            }
            .into(),
        ))
        .unwrap();
    let kit = receive(&service);
    let project = &kit.state.project;
    let mut request = insertion(&kit.state);
    request.destination = PluginEffectDestination::NewDrumPad {
        rack: project.tracks()[0].id(),
        receive_note: key.receive_note,
        play_note: key.play_note,
        track_identity: project.next_identity(),
    };
    let control = Arc::clone(&request.control);
    service
        .submit(Request::InsertPluginEffect(request))
        .unwrap();
    let pending = receive(&service);
    assert_eq!(observed.plugin_preparations.load(Ordering::Acquire), 1);
    assert!(pending.plugin_effect_complete.is_empty());
    assert_eq!(pending.state.project, kit.state.project);
    assert!(control.cancel());
    let cancelled = receive(&service);
    assert_eq!(cancelled.plugin_effect_complete.len(), 1);
    assert!(!cancelled.plugin_effect_complete[0].accepted);
    assert_eq!(cancelled.state.project, kit.state.project);
    assert_eq!(cancelled.state.revision, kit.state.revision);
}

#[test]
fn stale_vst3_drop_placement_never_starts_native_preparation() {
    let (service, observed, _) = service();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "target".into(),
            },
        )))
        .unwrap();
    let original = receive(&service);
    let track = original.state.project.tracks()[0].id();
    let request = insertion(&original.state);
    let fresh = original.state.project.next_identity();
    for (track_identity, gain) in [(fresh + 1, 0.25), (fresh, f32::NAN)] {
        let mut request = request.clone();
        request.control = Arc::new(PluginEffectControl::default());
        request.destination = PluginEffectDestination::NewTrack {
            before_track: Some(track),
            slot: hex_project::TrackDeviceSlot::Instrument,
            gain,
            track_identity,
        };
        service
            .submit(Request::InsertPluginEffect(request))
            .unwrap();
        let refused = receive(&service);
        assert_eq!(
            refused.error.as_deref(),
            Some("vst3 track insertion target is no longer available"),
        );
        assert_eq!(refused.state.project, original.state.project);
        assert_eq!(refused.state.revision, original.state.revision);
        assert!(!refused.plugin_effect_complete[0].accepted);
    }
    assert_eq!(observed.plugin_preparations.load(Ordering::Acquire), 0);
}

#[test]
fn plugin_transaction_cancel_race_is_resolved_at_final_publication_admission() {
    // Exercise the owning transaction gate with the existing real builtin compiler.
    // This is deliberately not proof of VST3 compilation or native source admission.
    for cancel_before in [true, false] {
        let observed = Arc::new(Observed::default());
        let mut sink = OfflineSink {
            observed: Arc::clone(&observed),
            pending: None,
        };
        let mut session = Session::new(48_000, 16, 1024)
            .unwrap()
            .with_native_reservation(reservation())
            .unwrap();
        let before = session.project().snapshot();
        let control = Arc::new(PluginEffectControl::default());
        if cancel_before {
            *observed.cancel_at_admission.lock().unwrap() = Some(Arc::clone(&control));
        } else {
            *observed.cancel_after_admission.lock().unwrap() = Some(Arc::clone(&control));
        }
        let result = session.plugin_effect_resident_snapshot(
            Command::from(hex_project::TrackCommand::AddTrack {
                name: "transaction".into(),
            }),
            Arc::clone(&control),
            hex_engine::AudioSourceContext {
                project_generation: 0,
                editor_revision: 1,
            },
            &mut sink,
            sampler_export::Admission::default(),
            None,
        );
        if cancel_before {
            assert!(
                result
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("cancelled before admission")
            );
            assert_eq!(session.project().snapshot(), before);
            assert!(!session.editor.can_undo());
            assert!(observed.accepted.lock().unwrap().is_empty());
        } else {
            assert!(result.is_ok());
            assert_eq!(session.project().tracks().len(), 1);
            assert!(session.editor.can_undo());
            assert_eq!(observed.accepted.lock().unwrap().len(), 1);
            assert!(!control.cancel());
        }
    }
}

#[test]
fn accepted_eq_write_survives_pending_vst3_failure_or_cancel() {
    let gain = hex_lattice_contract::ParameterId::from_static(202);
    for cancel in [false, true] {
        let (service, observed, _) = service();
        let eq = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Effect,
            hex_lattice_contract::DeviceTypeId::from_static("hex.eq"),
        )
        .unwrap();
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: eq.clone(),
                },
            )))
            .unwrap();
        let before = receive(&service);
        assert!(before.error.is_none(), "{:?}", before.error);
        let device = before.state.project.main_devices()[0].id();

        let request = insertion(&before.state);
        service
            .submit(Request::InsertPluginEffect(request.clone()))
            .unwrap();
        assert!(receive(&service).plugin_effect_complete.is_empty());

        service
            .submit(Request::SetDeviceParameter {
                device,
                parameter: gain,
                value: hex_lattice_contract::ParameterValue::Float(0.5),
            })
            .unwrap();
        let changed = receive(&service);
        assert!(changed.error.is_none(), "{:?}", changed.error);
        assert_eq!(changed.state.revision, before.state.revision + 1);
        assert_ne!(changed.state.project.main_devices()[0].state(), &eq);
        assert!(
            changed.plugin_effect_complete.is_empty(),
            "the accepted EQ edit cancelled the pending insertion"
        );
        assert!(observed.plugin_terminals.lock().unwrap().is_empty());

        if cancel {
            assert!(request.control.cancel());
        } else {
            observed.plugin_ready.store(true, Ordering::Release);
        }
        let finished = receive(&service);
        assert_eq!(finished.state.project, changed.state.project);
        assert_eq!(finished.plugin_effect_complete.len(), 1);
        assert!(!finished.plugin_effect_complete[0].accepted);
        assert!(Arc::ptr_eq(
            &finished.plugin_effect_complete[0].control,
            &request.control
        ));
        if !cancel {
            assert!(
                finished
                    .error
                    .unwrap()
                    .contains("different device provider")
            );
        }
        assert_eq!(
            observed.plugin_preparations.load(Ordering::Acquire),
            if cancel { 1 } else { 2 }
        );

        service.submit(Request::Undo).unwrap();
        let undone = receive(&service);
        assert!(undone.error.is_none(), "{:?}", undone.error);
        assert_eq!(undone.state.project.main_devices()[0].state(), &eq);
    }
}

#[test]
fn ready_vst3_preparation_waits_for_the_independent_eq_gesture_terminal() {
    use crate::device_gesture::{
        GestureKey, GestureRequest, GestureTarget, ParameterId, ParameterValue,
    };

    for cancelled in [false, true] {
        let (service, observed, _) = service();
        let eq = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Effect,
            hex_lattice_contract::DeviceTypeId::from_static("hex.eq"),
        )
        .unwrap();
        let submit = |request| {
            service.submit(request).unwrap();
            receive(&service)
        };
        let before = submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: eq.clone(),
            },
        )));
        assert!(before.error.is_none(), "{:?}", before.error);
        let device = before.state.project.main_devices()[0].id();
        let plugin = insertion(&before.state);
        let preparing = submit(Request::InsertPluginEffect(plugin.clone()));
        assert!(preparing.error.is_none(), "{:?}", preparing.error);
        assert!(preparing.plugin_effect_complete.is_empty());
        let key = GestureKey {
            generation: 0,
            token: 1,
        };
        let value = ParameterValue::Float(0.5);
        let begin = submit(Request::device_gesture(GestureRequest::Begin {
            key,
            target: GestureTarget::DeviceParameter {
                device,
                parameter: ParameterId::from_static(202),
            },
        }));
        assert!(begin.gesture_ack.unwrap().accepted);
        assert!(
            begin.plugin_effect_complete.is_empty(),
            "beginning the independent EQ gesture cancelled preparation"
        );
        let changed = submit(Request::device_gesture(GestureRequest::Change {
            key,
            sequence: 1,
            value,
        }));
        assert!(changed.gesture_ack.unwrap().accepted);
        assert_eq!(changed.state.project, before.state.project);
        assert!(changed.plugin_effect_complete.is_empty());

        observed.plugin_ready.store(true, Ordering::Release);
        let during = submit(Request::QueryDeviceAutomationCloseSafety { request_id: 3 });
        assert!(during.device_automation_take_complete.is_some());
        assert_eq!(during.active_device_gesture.unwrap().key, key);
        assert!(during.plugin_effect_complete.is_empty());
        assert_eq!(observed.plugin_preparations.load(Ordering::Acquire), 1);

        let terminal = submit(Request::device_gesture(if cancelled {
            GestureRequest::Cancel { key }
        } else {
            GestureRequest::Commit {
                key,
                sequence: 2,
                manual_edit: true,
                value,
            }
        }));
        assert!(terminal.gesture_ack.unwrap().accepted);
        assert!(terminal.active_device_gesture.is_none());
        assert!(terminal.plugin_effect_complete.is_empty());
        assert_eq!(
            terminal.state.revision,
            before.state.revision + u64::from(!cancelled)
        );
        assert_eq!(
            terminal.state.project.main_devices()[0].state() == &eq,
            cancelled
        );
        let plugin_terminal = receive(&service);
        assert!(
            plugin_terminal
                .error
                .unwrap()
                .contains("different device provider")
        );
        assert_eq!(plugin_terminal.plugin_effect_complete.len(), 1);
        assert!(!plugin_terminal.plugin_effect_complete[0].accepted);
        assert_eq!(plugin_terminal.state.project, terminal.state.project);
    }
}

#[test]
fn refused_vst3_undo_preserves_solo_and_the_next_switch_reaches_audio() {
    let (service, observed, _) = service();
    let submit = |request| {
        service.submit(request).unwrap();
        receive(&service)
    };
    let added = submit(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "hosted".into(),
        },
    )));
    let track = added.state.project.tracks()[0].id();
    let inserted = submit(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_lattice_contract::NativeDeviceState::new(
                hex_lattice_contract::VST3_DEVICE_TYPE_ID,
                1,
                vec![1, 2, 3, 4],
            )
            .unwrap(),
        },
    )));
    assert!(inserted.error.is_none(), "{:?}", inserted.error);
    *observed.incremental_vst3_reuse.lock().unwrap() = Some(Ok(true));
    let solo = || {
        Request::Edit(Command::from(hex_project::TrackCommand::ToggleSolo {
            track,
            exclusive: true,
        }))
    };
    let on = submit(solo());
    assert!(on.state.project.tracks()[0].soloed());
    observed
        .refuse_source_confirmation
        .store(true, Ordering::Release);
    for request in [Request::Undo, solo()] {
        let refused = submit(request);
        assert!(
            refused
                .error
                .as_deref()
                .is_some_and(|e| e.contains("fixture callback refused")),
            "{:?}",
            refused.error
        );
        assert_eq!(refused.state.revision, on.state.revision);
        assert_eq!(refused.state.project, on.state.project);
    }
    observed
        .refuse_source_confirmation
        .store(false, Ordering::Release);
    let undone = submit(Request::Undo);
    assert_eq!(undone.state.project, inserted.state.project);
    let switched = submit(solo());
    assert!(switched.error.is_none(), "{:?}", switched.error);
    assert!(switched.state.project.tracks()[0].soloed());

    // A second page miss must fail without consuming Undo or spinning.
    let before = observed.source_confirmations.load(Ordering::Acquire);
    observed.source_page_misses.store(2, Ordering::Release);
    let refused = submit(Request::Undo);
    assert!(
        refused
            .error
            .as_deref()
            .is_some_and(|error| error.contains("fixture source pages unavailable")),
        "{:?}",
        refused.error
    );
    assert!(
        refused
            .error
            .as_deref()
            .is_some_and(|error| error.contains("try again with playback paused")),
        "{:?}",
        refused.error
    );
    assert_eq!(refused.state.revision, switched.state.revision);
    assert_eq!(refused.state.project, switched.state.project);
    assert_eq!(
        observed.source_confirmations.load(Ordering::Acquire),
        before + 2
    );

    // One missed page, then an exact receipt on the same output. A single
    // Redo must restore Solo and no revision may be committed twice.
    observed.source_page_misses.store(1, Ordering::Release);
    *observed.next_submission.lock().unwrap() = Some((8, 100));
    let recovered = submit(Request::Undo);
    assert!(recovered.error.is_none(), "{:?}", recovered.error);
    assert_eq!(
        observed.source_confirmations.load(Ordering::Acquire),
        before + 4
    );
    assert!(matches!(
        observed.publications.lock().unwrap().last(),
        Some((
            _,
            ResidentPublicationPolicy::InheritRuntimeAt(ResidentRuntimeLoop {
                output_identity: 8,
                audio_revision: 9,
                ..
            })
        ))
    ));
    assert_eq!(recovered.state.revision, switched.state.revision + 1);
    assert_eq!(recovered.state.project, inserted.state.project);
    let redo = submit(Request::Redo);
    assert!(redo.error.is_none(), "{:?}", redo.error);
    assert_eq!(redo.state.project, switched.state.project);
}

#[test]
fn vst3_solo_and_mute_reuse_incremental_fast_path_and_respect_host_fallback_and_reopen_gate() {
    let (service, observed, _) = service();
    let submit = |request: Request| {
        service.submit(request).unwrap();
        receive(&service)
    };
    let added_a = submit(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "vst3".into(),
        },
    )));
    assert!(added_a.error.is_none(), "{:?}", added_a.error);
    let track_a = added_a.state.project.tracks()[0].id();
    let added_b = submit(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "other".into(),
        },
    )));
    assert!(added_b.error.is_none(), "{:?}", added_b.error);
    let track_b = added_b.state.project.tracks()[1].id();
    let vst3_state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::VST3_DEVICE_TYPE_ID,
        1,
        vec![1, 2, 3, 4],
    )
    .unwrap();
    let inserted = submit(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track: track_a,
            before: None,
            state: vst3_state,
        },
    )));
    assert!(inserted.error.is_none(), "{:?}", inserted.error);
    let vst3_device = inserted.state.project.tracks()[0].devices()[0].id();

    // When the host confirms its VST3 bindings remain healthy and live, solo
    // and mute edits take the incremental fast-path without invoking
    // `prepare_resident_effects` (full hosted effect compilation).
    *observed.incremental_vst3_reuse.lock().unwrap() = Some(Ok(true));
    let before_compiles = observed.effect_compilations.load(Ordering::Acquire);
    for command in [
        Command::from(hex_project::TrackCommand::IsolateSoloTracks {
            tracks: hex_project::TrackSelectionIds::new(&[track_b]).unwrap(),
        }),
        Command::from(hex_project::TrackCommand::ToggleSolo {
            track: track_b,
            exclusive: false,
        }),
        Command::from(hex_project::TrackCommand::ToggleMute(track_a)),
    ] {
        let event = submit(Request::Edit(command));
        assert!(event.error.is_none(), "{:?}", event.error);
    }
    assert_eq!(
        observed.effect_compilations.load(Ordering::Acquire),
        before_compiles,
        "solo/mute with healthy VST3 devices must skip full prepare_resident_effects"
    );

    // When the host reports it cannot reuse (e.g. degraded/unmatched VST3),
    // solo falls back cleanly to full hosted effect compilation.
    *observed.incremental_vst3_reuse.lock().unwrap() = Some(Ok(false));
    let fallback = submit(Request::Edit(Command::from(
        hex_project::TrackCommand::ToggleSolo {
            track: track_a,
            exclusive: true,
        },
    )));
    assert!(fallback.error.is_none(), "{:?}", fallback.error);
    assert_eq!(
        observed.effect_compilations.load(Ordering::Acquire),
        before_compiles + 1,
        "Ok(false) must fall back to full prepare_resident_effects"
    );

    // When the host refuses due to a pending VST3 reopen, the edit must fail
    // immediately without falling back to full compilation.
    *observed.incremental_vst3_reuse.lock().unwrap() =
        Some(Err("vst3 state restoration is pending".into()));
    let refused = submit(Request::Edit(Command::from(
        hex_project::TrackCommand::ToggleMute(track_a),
    )));
    assert!(
        refused
            .error
            .as_deref()
            .is_some_and(|error| error.contains("vst3 state restoration is pending")),
        "expected reopen refusal, got {:?}",
        refused.error
    );
    assert_eq!(
        observed.effect_compilations.load(Ordering::Acquire),
        before_compiles + 1
    );

    // Editing the VST3 device itself still runs full compilation even when
    // incremental reuse is enabled.
    *observed.incremental_vst3_reuse.lock().unwrap() = Some(Ok(true));
    let bypassed = submit(Request::Edit(Command::from(
        hex_project::DeviceCommand::ToggleDeviceBypass {
            device: vst3_device,
        },
    )));
    assert!(bypassed.error.is_none(), "{:?}", bypassed.error);
    assert_eq!(
        observed.effect_compilations.load(Ordering::Acquire),
        before_compiles + 2
    );
}

#[test]
fn eq_creation_and_native_gesture_previews_and_commits_reuse_incremental_path_with_vst3() {
    use crate::device_gesture::{
        EqNodeCreationSnapshot, GestureKey, GestureRequest, GestureTarget,
    };
    use hex_devices::eq::{Node, NodeId};
    use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};

    let (service, observed, _) = service();
    let submit = |request: Request| {
        service.submit(request).unwrap();
        receive(&service)
    };
    let added = submit(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack { name: "mix".into() },
    )));
    assert!(added.error.is_none(), "{:?}", added.error);
    let track = added.state.project.tracks()[0].id();

    // Insert a VST3 effect, a native EQ, and a native Utility on the SAME track.
    let vst3_state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::VST3_DEVICE_TYPE_ID,
        1,
        vec![1, 2, 3, 4],
    )
    .unwrap();
    let ins_vst3 = submit(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: vst3_state,
        },
    )));
    assert!(ins_vst3.error.is_none(), "{:?}", ins_vst3.error);
    let ins_eq = submit(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_devices::eq::EQ_DEFINITION.default_state().unwrap(),
        },
    )));
    assert!(ins_eq.error.is_none(), "{:?}", ins_eq.error);
    let eq_device = ins_eq.state.project.tracks()[0].devices()[1].id();
    let ins_util = submit(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_devices::utility::UTILITY_DEFINITION
                .default_state()
                .unwrap(),
        },
    )));
    assert!(ins_util.error.is_none(), "{:?}", ins_util.error);
    let util_device = ins_util.state.project.tracks()[0].devices()[2].id();
    let generation = 0;

    *observed.incremental_vst3_reuse.lock().unwrap() = Some(Ok(true));
    let before_compiles = observed.effect_compilations.load(Ordering::Acquire);

    // 1. EQ node creation drag (BeginEqCreation -> multiple ChangeEqCreation steps
    //    where preview.is_some() -> CommitEqCreation) must skip full compilation.
    let next_id = ins_util.state.project.next_identity();
    let variant = ins_util
        .state
        .project
        .device(eq_device)
        .unwrap()
        .active_variant();
    let make_snap = |freq: f32, gain: f32| {
        let node = Node::new(NodeId::new(next_id).unwrap(), freq, gain, 0).unwrap();
        EqNodeCreationSnapshot::new(node, variant, next_id).unwrap()
    };
    let eq_key = GestureKey {
        generation,
        token: 1,
    };
    let begin_eq = submit(Request::device_gesture(GestureRequest::BeginEqCreation {
        key: eq_key,
        device: eq_device,
        snapshot: make_snap(500.0, 0.0),
    }));
    assert!(begin_eq.gesture_ack.unwrap().accepted);
    for (seq, (freq, gain)) in [(1, (650.0, 2.0)), (2, (820.0, 4.0)), (3, (1000.0, 3.0))] {
        let step = submit(Request::device_gesture(GestureRequest::ChangeEqCreation {
            key: eq_key,
            sequence: seq,
            snapshot: make_snap(freq, gain),
        }));
        assert!(step.error.is_none(), "{:?}", step.error);
        assert!(step.gesture_ack.unwrap().accepted);
    }
    let commit_eq = submit(Request::device_gesture(GestureRequest::CommitEqCreation {
        key: eq_key,
        sequence: 4,
        snapshot: make_snap(1000.0, 3.0),
    }));
    assert!(commit_eq.error.is_none(), "{:?}", commit_eq.error);
    assert!(commit_eq.gesture_ack.unwrap().accepted);

    // 2. Non-transient native parameter drag (Utility gain: Begin -> multiple
    //    Change previews -> Commit) on the same track must also skip full compilation.
    use crate::service::diagnostics::{DiagnosticObserver, DiagnosticStage};
    let outcomes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = Arc::clone(&outcomes);
    service
        .set_diagnostic_observer(Arc::new(DiagnosticObserver::new(move |event| {
            if matches!(event.stage, DiagnosticStage::OutcomeReady { .. }) {
                recorded.lock().unwrap().push(event.details.clone());
            }
        })))
        .unwrap();
    let util_key = GestureKey {
        generation,
        token: 2,
    };
    let begin_util = submit(Request::device_gesture(GestureRequest::Begin {
        key: util_key,
        target: GestureTarget::DeviceParameter {
            device: util_device,
            parameter: hex_devices::utility::parameter::GAIN,
        },
    }));
    assert!(begin_util.gesture_ack.unwrap().accepted);
    for (seq, gain) in [(1, 0.8_f32), (2, 0.6_f32), (3, 0.5_f32)] {
        let step = submit(Request::device_gesture(GestureRequest::Change {
            key: util_key,
            sequence: seq,
            value: ParameterValue::Float(gain),
        }));
        assert!(step.error.is_none(), "{:?}", step.error);
        assert!(step.gesture_ack.unwrap().accepted);
    }
    let commit_util = submit(Request::device_gesture(GestureRequest::Commit {
        key: util_key,
        sequence: 4,
        value: ParameterValue::Float(0.5),
        manual_edit: true,
    }));
    assert!(commit_util.error.is_none(), "{:?}", commit_util.error);
    assert!(commit_util.gesture_ack.unwrap().accepted);

    assert_eq!(
        observed.effect_compilations.load(Ordering::Acquire),
        before_compiles,
        "EQ creation and native device gesture previews/commits alongside healthy VST3 must skip full prepare_resident_effects"
    );

    let key = GestureKey {
        generation,
        token: 4,
    };
    let begin = submit(Request::device_gesture(GestureRequest::Begin {
        key,
        target: GestureTarget::TrackGain { track },
    }));
    assert!(begin.gesture_ack.unwrap().accepted);
    for sequence in 1..=3 {
        let step = submit(Request::device_gesture(GestureRequest::Change {
            key,
            sequence,
            value: ParameterValue::Float(0.1 * sequence as f32),
        }));
        assert!(step.gesture_ack.unwrap().accepted);
    }
    let end = submit(Request::device_gesture(GestureRequest::Commit {
        key,
        sequence: 4,
        value: ParameterValue::Float(0.3),
        manual_edit: true,
    }));
    assert!(end.gesture_ack.unwrap().accepted);
    {
        let records = outcomes.lock().unwrap();
        let changes: Vec<_> = records
            .iter()
            .filter(|row| row.contains("gesture_phase=Change "))
            .collect();
        assert_eq!(changes.len(), 6);
        let commits: Vec<_> = records
            .iter()
            .filter(|row| row.contains("gesture_phase=Commit "))
            .collect();
        assert_eq!(commits.len(), 2);
        for row in changes.into_iter().chain(commits) {
            assert!(row.contains("gesture_incremental=true"), "{row}");
            for name in [
                "gesture_edit_us=",
                "gesture_prepare_us=",
                "gesture_publish_us=",
                "gesture_view_us=",
            ] {
                let value = row
                    .split_whitespace()
                    .find_map(|field| field.strip_prefix(name));
                assert!(value.is_some_and(|v| v.parse::<u64>().is_ok()), "{row}");
            }
        }
    }

    // 3. When the host reports it cannot reuse (Ok(false)), a native gesture
    //    commit falls back cleanly to full hosted effect compilation.
    *observed.incremental_vst3_reuse.lock().unwrap() = Some(Ok(false));
    let fallback_key = GestureKey {
        generation,
        token: 5,
    };
    let begin_fb = submit(Request::device_gesture(GestureRequest::Begin {
        key: fallback_key,
        target: GestureTarget::DeviceParameter {
            device: util_device,
            parameter: hex_devices::utility::parameter::GAIN,
        },
    }));
    assert!(begin_fb.gesture_ack.unwrap().accepted);
    let commit_fb = submit(Request::device_gesture(GestureRequest::Commit {
        key: fallback_key,
        sequence: 1,
        value: ParameterValue::Float(0.25),
        manual_edit: true,
    }));
    assert!(commit_fb.error.is_none(), "{:?}", commit_fb.error);
    assert!(commit_fb.gesture_ack.unwrap().accepted);
    assert!(
        outcomes
            .lock()
            .unwrap()
            .iter()
            .any(|row| row.contains("gesture_phase=Commit ")
                && row.contains("gesture_incremental=false"))
    );
    assert_eq!(
        observed.effect_compilations.load(Ordering::Acquire),
        before_compiles + 1,
        "Ok(false) must fall back to full prepare_resident_effects"
    );
}

#[test]
fn ab_comparison_switches_reuse_incremental_path_with_vst3_and_respect_fallback_and_reopen_gate() {
    use hex_lattice_contract::NativeDeviceMetadata;
    use hex_project::{DeviceComparisonAction as Action, DeviceVariant as Slot};

    let (service, observed, _) = service();
    let submit = |request: Request| {
        service.submit(request).unwrap();
        receive(&service)
    };
    let added = submit(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack { name: "mix".into() },
    )));
    assert!(added.error.is_none(), "{:?}", added.error);
    let track = added.state.project.tracks()[0].id();

    let vst3_state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::VST3_DEVICE_TYPE_ID,
        1,
        vec![1, 2, 3, 4],
    )
    .unwrap();
    let ins_vst3 = submit(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: vst3_state,
        },
    )));
    assert!(ins_vst3.error.is_none(), "{:?}", ins_vst3.error);
    let ins_eq = submit(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_devices::eq::EQ_DEFINITION.default_state().unwrap(),
        },
    )));
    assert!(ins_eq.error.is_none(), "{:?}", ins_eq.error);
    let eq_device = ins_eq.state.project.tracks()[0].devices()[1].id();
    let ins_main = submit(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertMainDevice {
            before: None,
            state: hex_devices::utility::UTILITY_DEFINITION
                .default_state()
                .unwrap(),
        },
    )));
    assert!(ins_main.error.is_none(), "{:?}", ins_main.error);
    let main_util = ins_main.state.project.main_devices()[0].id();

    let make_owner = |state: &crate::service::ViewState, device: hex_project::DeviceId| {
        crate::service::preset::Owner {
            project_generation: 0,
            revision: state.revision,
            device,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id: state.project.device(device).unwrap().state().type_id(),
        }
    };

    // Switch track EQ to B (metadata-only) and edit B so A and B differ audibly.
    let to_b = submit(Request::CompareDevice {
        owner: make_owner(&ins_main.state, eq_device),
        expected: Slot::A,
        action: Action::Switch,
    });
    assert!(to_b.error.is_none(), "{:?}", to_b.error);
    let mut eq_b =
        hex_devices::eq::EqState::decode(to_b.state.project.device(eq_device).unwrap().state())
            .unwrap();
    eq_b.add(
        hex_devices::eq::Node::new(hex_devices::eq::NodeId::new(1).unwrap(), 1000.0, 4.5, 0)
            .unwrap(),
    )
    .unwrap();
    let edited_eq = submit(Request::Edit(Command::from(
        hex_project::DeviceCommand::ReplaceDeviceState {
            device: eq_device,
            state: eq_b.encode().unwrap(),
        },
    )));
    assert!(edited_eq.error.is_none(), "{:?}", edited_eq.error);

    // Switch Main Utility to B and edit B so A and B differ audibly too.
    let main_to_b = submit(Request::CompareDevice {
        owner: make_owner(&edited_eq.state, main_util),
        expected: Slot::A,
        action: Action::Switch,
    });
    assert!(main_to_b.error.is_none(), "{:?}", main_to_b.error);
    let main_b_state = hex_engine::patch_native_device_parameter_for_class(
        hex_engine::NativeDeviceClass::Effect,
        main_to_b.state.project.device(main_util).unwrap().state(),
        hex_devices::utility::parameter::GAIN,
        hex_lattice_contract::ParameterValue::Float(0.5),
    )
    .unwrap();
    let edited_main = submit(Request::Edit(Command::from(
        hex_project::DeviceCommand::ReplaceDeviceState {
            device: main_util,
            state: main_b_state,
        },
    )));
    assert!(edited_main.error.is_none(), "{:?}", edited_main.error);

    // 1. Audible A/B switches on both track EQ (alongside a VST3) and Main
    //    Utility must hit the incremental path and skip full prepare_resident_effects.
    *observed.incremental_vst3_reuse.lock().unwrap() = Some(Ok(true));
    let before_compiles = observed.effect_compilations.load(Ordering::Acquire);
    let eq_a = submit(Request::CompareDevice {
        owner: make_owner(&edited_main.state, eq_device),
        expected: Slot::B,
        action: Action::Switch,
    });
    assert!(eq_a.error.is_none(), "{:?}", eq_a.error);
    assert_eq!(
        eq_a.state
            .project
            .device(eq_device)
            .unwrap()
            .active_variant(),
        Slot::A
    );
    let eq_b_again = submit(Request::CompareDevice {
        owner: make_owner(&eq_a.state, eq_device),
        expected: Slot::A,
        action: Action::Switch,
    });
    assert!(eq_b_again.error.is_none(), "{:?}", eq_b_again.error);
    assert_eq!(
        eq_b_again
            .state
            .project
            .device(eq_device)
            .unwrap()
            .active_variant(),
        Slot::B
    );
    let main_a = submit(Request::CompareDevice {
        owner: make_owner(&eq_b_again.state, main_util),
        expected: Slot::B,
        action: Action::Switch,
    });
    assert!(main_a.error.is_none(), "{:?}", main_a.error);
    assert_eq!(
        main_a
            .state
            .project
            .device(main_util)
            .unwrap()
            .active_variant(),
        Slot::A
    );
    let copied = submit(Request::CompareDevice {
        owner: make_owner(&main_a.state, main_util),
        expected: Slot::A,
        action: Action::CopyFrom(Slot::A),
    });
    assert!(copied.error.is_none(), "{:?}", copied.error);
    assert_eq!(
        observed.effect_compilations.load(Ordering::Acquire),
        before_compiles,
        "audible A/B switches and copies alongside healthy VST3 must skip full prepare_resident_effects"
    );

    // 2. When host reports Ok(false), an audible A/B switch falls back cleanly
    //    to full prepare_resident_effects.
    *observed.incremental_vst3_reuse.lock().unwrap() = Some(Ok(false));
    let fallback = submit(Request::CompareDevice {
        owner: make_owner(&copied.state, eq_device),
        expected: Slot::B,
        action: Action::Switch,
    });
    assert!(fallback.error.is_none(), "{:?}", fallback.error);
    assert_eq!(
        observed.effect_compilations.load(Ordering::Acquire),
        before_compiles + 1,
        "Ok(false) must fall back to full prepare_resident_effects"
    );

    // 3. When host refuses with a pending VST3 reopen error, the audible A/B
    //    switch fails cleanly without falling back or mutating project state.
    *observed.incremental_vst3_reuse.lock().unwrap() =
        Some(Err("vst3 state restoration is pending".into()));
    let refused = submit(Request::CompareDevice {
        owner: make_owner(&fallback.state, eq_device),
        expected: Slot::A,
        action: Action::Switch,
    });
    assert!(
        refused
            .error
            .as_deref()
            .is_some_and(|error| error.contains("vst3 state restoration is pending")),
        "expected reopen refusal, got {:?}",
        refused.error
    );
    assert_eq!(refused.state.project, fallback.state.project);
    assert_eq!(
        observed.effect_compilations.load(Ordering::Acquire),
        before_compiles + 1
    );
}

/// A deterministic host with sixteen frames of latency and a short render quantum.
pub(super) struct SceneProcessor {
    owner: hex_engine::ProcessorChainOwner,
    device: u64,
    rendered: usize,
    observed: Arc<Observed>,
}

impl SceneProcessor {
    pub(super) fn prepare_for(
        input: ResidentEffectPreparation<'_>,
        observed: &Arc<Observed>,
    ) -> Result<Option<Box<dyn OfflineBounceSource>>, String> {
        if !observed.enable_scene_processor.load(Ordering::Acquire) {
            return Err("private processor unavailable".into());
        }
        assert!(
            !input
                .project
                .loop_region()
                .is_some_and(|region| region.enabled())
        );
        let mut processor = None;
        input.visit_plugin_devices(|destination, device, _| {
            processor = Some(Self {
                owner: destination.owner(),
                device,
                rendered: 0,
                observed: Arc::clone(observed),
            });
            Ok(())
        })?;
        Ok(processor.map(|p| Box::new(p) as Box<dyn OfflineBounceSource>))
    }
}
impl OfflineBounceSource for SceneProcessor {
    fn retained_data_bytes(&self) -> usize {
        0
    }
    fn finalize_on_control(
        &mut self,
        _: &PreparedRevision,
        _: &hex_export::ExportControl,
    ) -> Result<(), String> {
        Ok(())
    }
    fn prepare(
        &self,
        prepare: &mut dyn FnMut(
            &hex_engine::AudioCandidateEffects<'_, '_>,
        ) -> Result<PreparedRevision, hex_engine::Invalid>,
    ) -> Result<PreparedRevision, String> {
        hex_engine::AudioCandidateEffects::with_test_foreign_effect_program(
            self.owner,
            self.device,
            hex_lattice_contract::ForeignProcessorBinding {
                root: 2,
                instance: self.device,
                graph: 2,
                epoch: 1,
            },
            std::num::NonZeroU64::MIN,
            7,
            prepare,
        )
        .map_err(|e| e.to_string())
    }
}
impl hex_export::ForeignBounceRenderer for SceneProcessor {
    fn max_block_frames(&self) -> usize {
        13
    }
    fn render_block(
        &mut self,
        playback: &mut hex_engine::SessionPlayback,
        block: &mut [hex_engine::Frame],
        pages: Option<&mut dyn hex_engine::MediaPages>,
        _: &hex_export::ExportControl,
    ) -> Result<(), hex_export::ExportError> {
        assert!(playback.playing());
        assert!(pages.is_none());
        assert!(block.len() <= self.max_block_frames());
        for frame in block {
            *frame = if self.rendered == 16 {
                [0.125, -0.0625]
            } else {
                [0.; 2]
            };
            self.rendered += 1;
        }
        Ok(())
    }
    fn finish(&mut self, _: &hex_export::ExportControl) -> Result<(), hex_export::ExportError> {
        self.observed
            .scene_frames
            .store(self.rendered, Ordering::Release);
        Ok(())
    }
}

#[test]
fn metronome_scene_renders_hosted_audio_privately_without_publication() {
    use crate::service::MetronomeScene;
    let (service, observed, _) = service();
    let edit = |command| {
        service.submit(Request::Edit(command)).unwrap();
        let event = receive(&service);
        assert!(event.error.is_none(), "{:?}", event.error);
        event.state
    };
    let added = edit(
        hex_project::TrackCommand::AddTrack {
            name: "beat".into(),
        }
        .into(),
    );
    let track = added.project.tracks()[0].id();
    service
        .submit(Request::EditArrangementSection {
            project_generation: 0,
            revision: added.revision,
            command: hex_project::SectionCommand::AddArrangementSection {
                name: "beat".into(),
                start: hex_project::BeatTime::ONE,
                end: hex_project::BeatTime::from_quarters(2).unwrap(),
                color: hex_project::ElementColor::Blue,
            }
            .into(),
        })
        .unwrap();
    let section_event = receive(&service);
    assert!(section_event.error.is_none(), "{:?}", section_event.error);
    edit(
        hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 512,
            enabled: true,
        }
        .into(),
    );
    let scene = edit(hex_project::ClipCommand::AddScene { name: "row".into() }.into())
        .project
        .scenes()[0]
        .id();
    let midi = edit(
        hex_project::MidiCommand::AddMidiTrack {
            name: "row notes".into(),
        }
        .into(),
    )
    .project
    .tracks()
    .last()
    .unwrap()
    .id();
    edit(
        hex_project::ClipCommand::CreateSessionMidiClip {
            track: midi,
            scene,
            name: "one beat".into(),
            source_length: hex_project::BeatTime::ONE,
        }
        .into(),
    );
    let before = edit(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_lattice_contract::NativeDeviceState::new(
                hex_lattice_contract::VST3_DEVICE_TYPE_ID,
                1,
                vec![1, 2, 3, 4],
            )
            .unwrap(),
        }
        .into(),
    );
    let section = before.project.arrangement_sections()[0].id();
    let publications = observed.publications.lock().unwrap().len();
    let capture = |source, cancelled| {
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        service
            .submit(Request::RenderMetronomeScene {
                project_generation: 0,
                revision: before.revision,
                source,
                cancel: Arc::new(AtomicBool::new(cancelled)),
                reply,
            })
            .unwrap();
        let audio = result.recv_timeout(crate::test_wait::HANG_BOUND).unwrap();
        let after = receive(&service);
        assert_eq!(before.revision, after.state.revision);
        assert_eq!(before.project.snapshot(), after.state.project.snapshot());
        assert_eq!(publications, observed.publications.lock().unwrap().len());
        audio
    };
    let arrangement = MetronomeScene::Arrangement(section);
    assert!(capture(arrangement, true).is_err());
    let refusal = capture(arrangement, false).unwrap_err();
    assert!(
        refusal.contains("private processor unavailable"),
        "{refusal}"
    );
    observed
        .enable_scene_processor
        .store(true, Ordering::Release);
    for source in [arrangement, MetronomeScene::Console(scene)] {
        let audio = capture(source, false).unwrap();
        assert_eq!(audio.sample(0), [0.125, -0.0625]);
        let frames = before
            .project
            .shared_tempo_map()
            .beat_to_frame(hex_project::BeatTime::ONE)
            .unwrap();
        assert_eq!(
            observed.scene_frames.swap(0, Ordering::AcqRel),
            frames as usize + 16
        );
    }
}
