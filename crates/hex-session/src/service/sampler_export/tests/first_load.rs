use super::*;
pub(super) fn authored(s: &Service) -> (hex_project::TrackId, Event) {
    event(s);
    let Some(Created::Track(track)) = edit(
        s,
        Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "target".into(),
        }),
    )
    .created
    else {
        panic!("track")
    };
    let Some(Created::Clip(clip)) = edit(
        s,
        Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: hex_project::BeatTime::ZERO,
            length: hex_project::BeatTime::ONE,
        }),
    )
    .created
    else {
        panic!("clip")
    };
    let before = edit(
        s,
        Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: hex_project::BeatTime::ZERO,
            duration: hex_project::BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 127,
        }),
    );
    (track, before)
}
pub(super) fn request(before: &Event, track: hex_project::TrackId, path: PathBuf) -> Request {
    Request::LoadFirstSampler {
        request_id: 9,
        project_generation: before
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .context()
            .project_generation,
        revision: before.state.revision,
        target: crate::service::SamplerLoadTarget::Track {
            track,
            slot: SamplerLoadSlot::New(hex_project::InstrumentLoadPlacement::First),
        },
        path,
        cancel: Arc::new(AtomicBool::new(false)),
    }
}
fn insert_empty(s: &Service, track: hex_project::TrackId) -> Event {
    s.submit(Request::AddNativeDevice {
        track,
        class: hex_engine::NativeDeviceClass::Instrument,
        type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
            "hex.instrument.sampler",
        )),
        before: None,
    })
    .unwrap();
    let inserted = event(s);
    assert!(inserted.error.is_none(), "{:?}", inserted.error);
    let device = inserted
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap();
    assert!(hex_engine::is_empty_sampler_state_on_control(
        device.state()
    ));
    assert_eq!(inserted.state.project.assets().count(), 0);
    inserted
}
fn empty_request(before: &Event, track: hex_project::TrackId, path: PathBuf) -> Request {
    let mut request = request(before, track, path);
    let device = before
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap();
    if let Request::LoadFirstSampler {
        target: crate::service::SamplerLoadTarget::Track { slot, .. },
        ..
    } = &mut request
    {
        *slot = SamplerLoadSlot::Existing {
            device: device.id(),
            expected_state: device.state().clone(),
        };
    }
    request
}
#[test]
fn catalog_sampler_ordinary_insert_history_save_reopen_and_fill_preserve_device_identity() {
    let files = Files::new(true);
    let service = Service::with_native_reservation(16000, 16, 1024, reservation()).unwrap();
    let (track, before) = authored(&service);
    let inserted = insert_empty(&service, track);
    let device = inserted
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .clone();
    assert!(inserted.playback.is_some());
    service.submit(Request::Undo).unwrap();
    let undone = event(&service);
    assert!(undone.error.is_none(), "{:?}", undone.error);
    assert_eq!(undone.state.project.tracks(), before.state.project.tracks());
    assert_eq!(undone.state.project.assets().count(), 0);
    service.submit(Request::Redo).unwrap();
    let redone = event(&service);
    assert!(redone.error.is_none(), "{:?}", redone.error);
    assert_eq!(redone.state.project, inserted.state.project);
    let saved = files.source.with_file_name("empty.hex");
    service.submit(Request::SaveNew(saved.clone())).unwrap();
    let saved_event = event(&service);
    assert!(saved_event.save_complete && saved_event.error.is_none());
    assert_eq!(
        hex_storage::load(&saved)
            .unwrap()
            .track(track)
            .unwrap()
            .instrument(),
        Some(&device)
    );
    service.submit(Request::Open(saved)).unwrap();
    let reopened = event(&service);
    assert!(
        reopened.open_complete && reopened.error.is_none(),
        "{:?}",
        reopened.error
    );
    assert_eq!(
        reopened.state.project.track(track).unwrap().instrument(),
        Some(&device)
    );
    assert!(reopened.state.project.assets().next().is_none());
    service
        .submit(empty_request(&reopened, track, files.source.clone()))
        .unwrap();
    let loaded = event(&service);
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    let filled = loaded
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap();
    assert_eq!(filled.id(), device.id());
    assert_eq!(filled.state().type_id(), device.state().type_id());
    assert_eq!(filled.state().asset_references().len(), 1);
    assert_eq!(loaded.state.project.assets().count(), 1);
    assert!(
        hex_engine::sampler_parameter_value_on_control(
            hex_engine::SamplerParameter::EndFrame,
            filled.state()
        )
        .is_ok()
    );
}
#[test]
fn empty_sampler_load_refuses_stale_cancelled_bad_source_and_wrong_device_without_mutation() {
    for case in [
        "cancel", "revision", "device", "state", "missing", "corrupt",
    ] {
        let files = Files::new(false);
        let service = Service::with_native_reservation(16000, 16, 1024, reservation()).unwrap();
        let (track, _) = authored(&service);
        let before = insert_empty(&service, track);
        let mut load = empty_request(&before, track, files.source.clone());
        if let Request::LoadFirstSampler {
            revision,
            target: crate::service::SamplerLoadTarget::Track { slot, .. },
            cancel,
            path,
            ..
        } = &mut load
        {
            match case {
                "cancel" => cancel.store(true, Ordering::Release),
                "revision" => *revision += 1,
                "device" => {
                    let mut model =
                        hex_project::Editor::new((*before.state.project).clone(), 1).unwrap();
                    let Created::Device(other) = model
                        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                            track,
                            before: None,
                            state: hex_engine::default_native_device_state(
                                hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                            )
                            .unwrap(),
                        }))
                        .unwrap()
                    else {
                        panic!("effect")
                    };
                    if let SamplerLoadSlot::Existing { device, .. } = slot {
                        *device = other
                    }
                }
                "state" => {
                    if let SamplerLoadSlot::Existing { expected_state, .. } = slot {
                        *expected_state = hex_project::default_instrument_state().unwrap();
                    }
                }
                "missing" => *path = path.with_file_name("missing.wav"),
                "corrupt" => fs::write(path, b"invalid wav").unwrap(),
                _ => unreachable!(),
            }
        }
        service.submit(load).unwrap();
        let refused = event(&service);
        assert!(refused.error.is_some(), "{case}");
        assert_eq!(refused.state.project, before.state.project, "{case}");
        assert_eq!(refused.state.revision, before.state.revision);
        assert_eq!(
            (refused.state.can_undo, refused.state.can_redo),
            (before.state.can_undo, before.state.can_redo)
        );
    }
}
#[test]
fn first_load_worker_commits_one_source_and_binding_and_exports_original_pcm() {
    for stereo in [false, true] {
        let files = Files::new(stereo);
        let service = Service::with_native_reservation(16000, 16, 1024, reservation()).unwrap();
        let (track, before) = authored(&service);
        service
            .submit(request(&before, track, files.source.clone()))
            .unwrap();
        let loaded = event(&service);
        assert!(loaded.error.is_none(), "{:?}", loaded.error);
        assert_eq!(loaded.state.revision, before.state.revision + 1);
        let completion = loaded.sampler_load_complete.unwrap();
        assert_eq!((completion.request_id, completion.track), (9, Some(track)));
        let Some(Created::Asset(asset)) = loaded.created else {
            panic!("asset")
        };
        assert_eq!(loaded.state.project.assets().count(), 1);
        let state = loaded
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .state();
        assert_eq!(state.asset_references()[0].asset.value(), asset.value());
        let sampler = hex_devices::sampler::state::SamplerState::from_native(state).unwrap();
        assert_eq!(
            sampler.mode,
            hex_devices::sampler::state::AuthoredMode::OneShot {
                gate: hex_devices::sampler::GateMode::Trigger,
            }
        );
        assert_eq!(sampler.envelope.release_seconds, 0.05);
        assert!(loaded.playback.is_none());
        assert!(
            loaded
                .state
                .canonical_audio_source
                .as_ref()
                .unwrap()
                .sources()
                .is_empty()
        );
        // A rapid duplicate still carries the old revision. It cannot leave a
        // second source, change the captured target, or create another undo step.
        service
            .submit(request(&before, track, files.source.clone()))
            .unwrap();
        let duplicate = event(&service);
        assert!(duplicate.error.is_some());
        assert_eq!(duplicate.state.revision, loaded.state.revision);
        assert_eq!(
            duplicate.state.project.snapshot(),
            loaded.state.project.snapshot()
        );
        fs::remove_file(&files.source).unwrap();
        service
            .submit(Request::ExportRange {
                path: files.output.clone(),
                start: 0,
                frames: Some(12),
                signal: hex_session_export_signal(),
                control: Default::default(),
                format: hex_export::ExportFormat::Pcm16,
                publication: ExportPublication::CreateNew,
                options: hex_export::ExportOptions::default(),
            })
            .unwrap();
        assert!(event(&service).error.is_none());
        let complete = export_event(&service);
        assert!(complete.result.is_ok(), "{:?}", complete.result);
        let bytes = fs::read(&files.output).unwrap();
        let pcm = bytes[44..]
            .chunks_exact(4)
            .map(|f| {
                [
                    i16::from_le_bytes([f[0], f[1]]),
                    i16::from_le_bytes([f[2], f[3]]),
                ]
            })
            .collect::<Vec<_>>();
        let left = [4096, 10240, 16384, 6144, -4096, -2048, 0, 0, 0, 0, 0, 0];
        let right = if stereo {
            [-8192, -4096, 0, 4096, 8192, 4096, 0, 0, 0, 0, 0, 0]
        } else {
            left
        };
        assert_pcm_near(
            &pcm,
            &left
                .into_iter()
                .zip(right)
                .map(|(l, r)| [l, r])
                .collect::<Vec<_>>(),
            "first load pcm",
        );
    }
}
fn hex_session_export_signal() -> ExportSignal {
    ExportSignal::Main
}
#[test]
fn first_load_refusals_preserve_canonical_history_sources_and_original_target() {
    for case in [
        "cancel",
        "generation",
        "revision",
        "occupied",
        "missing",
        "corrupt",
        "oversize",
        "capacity",
    ] {
        let files = Files::new(false);
        let service = Service::with_native_reservation(
            16000,
            16,
            if case == "capacity" { 3 } else { 1024 },
            reservation(),
        )
        .unwrap();
        let (track, mut before) = authored(&service);
        if case == "occupied" {
            before = edit(
                &service,
                Command::from(hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: hex_project::default_instrument_state().unwrap(),
                }),
            );
        }
        let mut path = files.source.clone();
        if case == "missing" {
            path = path.with_file_name("missing.wav");
        }
        if case == "corrupt" {
            fs::write(&path, b"invalid wav").unwrap();
        }
        if case == "oversize" {
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_len(u64::try_from(IMPORT_FILE_LIMIT + 1).unwrap())
                .unwrap();
        }
        let mut load = request(&before, track, path);
        if let Request::LoadFirstSampler {
            project_generation,
            revision,
            cancel,
            ..
        } = &mut load
        {
            if case == "cancel" {
                cancel.store(true, Ordering::Release);
            }
            if case == "generation" {
                *project_generation += 1;
            }
            if case == "revision" {
                *revision += 1;
            }
        }
        service.submit(load).unwrap();
        let refused = event(&service);
        assert!(refused.error.is_some(), "{case}");
        assert_eq!(refused.sampler_load_complete.unwrap().request_id, 9);
        assert_eq!(
            refused.state.project.snapshot(),
            before.state.project.snapshot(),
            "{case}"
        );
        assert_eq!(refused.state.revision, before.state.revision, "{case}");
        assert_eq!(
            (refused.state.can_undo, refused.state.can_redo),
            (before.state.can_undo, before.state.can_redo),
            "{case}"
        );
    }
}

#[test]
fn first_load_save_projects_actual_original_catalog_without_history_or_owner_escape() {
    let mono = [
        126, 31, 236, 78, 247, 231, 248, 213, 2, 55, 14, 76, 198, 151, 192, 55, 230, 94, 138, 21,
        200, 118, 132, 213, 113, 69, 163, 43, 23, 252, 230, 61,
    ];
    let stereo_digest = [
        37, 182, 86, 33, 141, 194, 149, 144, 249, 172, 95, 152, 63, 100, 83, 174, 58, 120, 112,
        231, 74, 206, 50, 3, 45, 58, 172, 97, 20, 192, 131, 8,
    ];
    for stereo in [false, true] {
        let files = Files::new(stereo);
        let unassigned = Files::new(false);
        let saved = files.source.with_file_name("sampler.hex");
        let service = Service::with_native_reservation(16000, 16, 1024, reservation()).unwrap();
        let (track, before) = authored(&service);
        service
            .submit(request(&before, track, files.source.clone()))
            .unwrap();
        let loaded = event(&service);
        assert!(loaded.error.is_none());
        let Some(Created::Asset(first)) = loaded.created else {
            panic!("first asset")
        };
        service
            .submit(Request::ImportDeviceAsset {
                path: unassigned.source.clone(),
                cancel: Arc::new(AtomicBool::new(false)),
            })
            .unwrap();
        let before = event(&service);
        assert!(before.error.is_none(), "{:?}", before.error);
        assert_eq!(before.state.project.assets().count(), 2);
        assert!(
            before
                .state
                .project
                .assets()
                .all(|a| a.original_source().is_none())
        );
        for save in [Request::SaveNew(saved.clone()), Request::SaveCurrent] {
            service.submit(save).unwrap();
            let result = event(&service);
            assert!(
                result.save_complete && result.error.is_none(),
                "{:?}",
                result.error
            );
            assert_eq!(
                result.state.project.snapshot(),
                before.state.project.snapshot()
            );
            assert_eq!(result.state.revision, before.state.revision);
            assert_eq!(
                (result.state.can_undo, result.state.can_redo),
                (before.state.can_undo, before.state.can_redo)
            );
            assert!(!result.state.unsaved);
            assert_eq!(result.state.document_path.as_ref(), Some(&saved));
            assert!(result.playback.is_none());
            assert!(
                result
                    .state
                    .canonical_audio_source
                    .as_ref()
                    .unwrap()
                    .sources()
                    .is_empty()
            );
            let project = hex_storage::load(&saved).unwrap();
            assert_eq!(project.tuning(), before.state.project.tuning());
            assert_eq!(
                project.track(track).unwrap().instrument().unwrap().state(),
                before
                    .state
                    .project
                    .track(track)
                    .unwrap()
                    .instrument()
                    .unwrap()
                    .state()
            );
            assert_eq!(project.assets().count(), 1);
            let asset = project.asset(first).unwrap();
            let facts = asset.original_source().expect("assigned original");
            assert_eq!(facts.law_version(), 1);
            assert_eq!(
                facts.content_digest(),
                if stereo { stereo_digest } else { mono }
            );
            assert_eq!(
                (asset.source_sample_rate(), asset.source_frames()),
                (8000, 4)
            );
        }
        // Retain the ordinary conflict-checked save law with a private sampler.
        fs::write(&saved, b"external writer").unwrap();
        service.submit(Request::SaveCurrent).unwrap();
        let conflict = event(&service);
        assert!(conflict.save_complete && conflict.error.is_some());
        assert_eq!(
            conflict.state.project.snapshot(),
            before.state.project.snapshot()
        );
        assert_eq!(conflict.state.document_path.as_ref(), Some(&saved));
        assert_eq!(fs::read(&saved).unwrap(), b"external writer");
    }
}

#[test]
fn new_sampler_drop_replaces_the_captured_instrument_and_reopens() {
    let files = Files::new(false);
    let service = Service::with_native_reservation(16000, 16, 1024, reservation()).unwrap();
    let (track, _) = authored(&service);
    edit(
        &service,
        Command::from(hex_project::DeviceCommand::InsertInstrument {
            track,
            state: hex_project::default_instrument_state().unwrap(),
        }),
    );
    let before = edit(
        &service,
        Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state(
                hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
            )
            .unwrap(),
        }),
    );
    let instrument = before
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let mut load = request(&before, track, files.source.clone());
    if let Request::LoadFirstSampler {
        target: crate::service::SamplerLoadTarget::Track { slot, .. },
        ..
    } = &mut load
    {
        *slot = SamplerLoadSlot::New(hex_project::InstrumentLoadPlacement::Replace(instrument));
    }
    service.submit(load).unwrap();
    let loaded = event(&service);
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    assert_eq!(loaded.state.revision, before.state.revision + 1);
    let target = loaded.state.project.track(track).unwrap();
    assert_eq!(
        target.devices(),
        before.state.project.track(track).unwrap().devices()
    );
    assert_eq!(target.instrument_position(), Some(0));
    let sampler = target.instrument().unwrap();
    assert_eq!(sampler.id(), instrument);
    assert_eq!(
        sampler.state().type_id().as_str(),
        Ok("hex.instrument.sampler")
    );
    assert_eq!(sampler.state().asset_references().len(), 1);
    assert_eq!(loaded.state.project.assets().count(), 1);
    // A late duplicate still names the pre-import revision.
    let mut stale = request(&before, track, files.source.clone());
    if let Request::LoadFirstSampler {
        target: crate::service::SamplerLoadTarget::Track { slot, .. },
        ..
    } = &mut stale
    {
        *slot = SamplerLoadSlot::New(hex_project::InstrumentLoadPlacement::Replace(instrument));
    }
    service.submit(stale).unwrap();
    let refused = event(&service);
    assert!(refused.error.is_some());
    assert_eq!(refused.state.project, loaded.state.project);
    let saved = files.source.with_file_name("dropped-sampler.hex");
    service.submit(Request::SaveNew(saved.clone())).unwrap();
    let saved_event = event(&service);
    assert!(
        saved_event.save_complete && saved_event.error.is_none(),
        "{:?}",
        saved_event.error
    );
    service.submit(Request::Open(saved)).unwrap();
    let reopened = event(&service);
    assert!(
        reopened.open_complete && reopened.error.is_none(),
        "{:?}",
        reopened.error
    );
    assert_eq!(
        reopened.state.project.track(track),
        loaded.state.project.track(track)
    );
    assert_eq!(reopened.state.project.assets().count(), 1);
}

#[test]
fn sampler_track_drop_refuses_bad_source_then_saves_and_reopens() {
    use crate::service::SamplerLoadTarget;

    let files = Files::new(false);
    let service = Service::with_native_reservation(16000, 16, 1024, reservation()).unwrap();
    let (anchor, before) = authored(&service);
    let drop_before = |path| {
        let mut load = request(&before, anchor, path);
        let Request::LoadFirstSampler { target, .. } = &mut load else {
            unreachable!();
        };
        *target = SamplerLoadTarget::NewTrack {
            before_track: Some(anchor),
        };
        load
    };
    service
        .submit(drop_before(files.source.with_file_name("missing.wav")))
        .unwrap();
    let refused = event(&service);
    assert!(refused.error.is_some());
    assert_eq!(refused.state.revision, before.state.revision);
    assert_eq!(refused.state.project, before.state.project);
    assert!(refused.created.is_none());
    assert_eq!(refused.sampler_load_complete.unwrap().track, None);

    service.submit(drop_before(files.source.clone())).unwrap();
    let loaded = event(&service);
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    assert_eq!(loaded.state.revision, before.state.revision + 1);
    let [inserted, original] = loaded.state.project.tracks() else {
        panic!("expected exactly one new track");
    };
    assert_eq!(Some(original), before.state.project.track(anchor));
    let sampler = inserted.instrument().unwrap().state();
    let Some(Created::Asset(asset)) = loaded.created else {
        panic!("expected the imported source identity");
    };
    assert_eq!(sampler.asset_references()[0].asset.value(), asset.value());

    let saved = files.source.with_file_name("sampler-track.hex");
    service.submit(Request::SaveNew(saved.clone())).unwrap();
    let saved_event = event(&service);
    assert!(
        saved_event.save_complete && saved_event.error.is_none(),
        "{:?}",
        saved_event.error
    );
    let stored = hex_storage::load(&saved).unwrap();
    assert_eq!(stored.tracks(), loaded.state.project.tracks());
    assert_eq!(stored.assets().count(), 1);
    let original = stored.asset(asset).unwrap();
    assert_eq!(original.path(), files.source);
    assert!(original.original_source().is_some());
    service.submit(Request::Open(saved)).unwrap();
    let reopened = event(&service);
    assert!(
        reopened.open_complete && reopened.error.is_none(),
        "{:?}",
        reopened.error
    );
    assert_eq!(reopened.state.project.as_ref(), &stored);
}

#[test]
fn drum_rack_sample_load_refuses_legacy_sampler_only_export_without_mutation() {
    let files = Files::new(true);
    let service = Service::with_native_reservation(16000, 16, 1024, reservation()).unwrap();
    let (track, _) = authored(&service);
    service
        .submit(Request::AddNativeDevice {
            track,
            class: hex_engine::NativeDeviceClass::Instrument,
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
                "hex.rack.drum",
            )),
            before: None,
        })
        .unwrap();
    let before = event(&service);
    assert!(before.error.is_none(), "{:?}", before.error);
    let device = before
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap();
    let mut load = request(&before, track, files.source.clone());
    let Request::LoadFirstSampler {
        target: crate::service::SamplerLoadTarget::Track { slot, .. },
        ..
    } = &mut load
    else {
        panic!("track target")
    };
    *slot = SamplerLoadSlot::DrumPad {
        device: device.id(),
        expected_state: Box::new(device.state().clone()),
        pad: std::num::NonZeroU64::MIN,
    };
    service.submit(load).unwrap();
    let loaded = event(&service);
    assert!(
        loaded
            .error
            .as_deref()
            .is_some_and(|e| e.contains("resident device resources")),
        "{:?}",
        loaded.error
    );
    assert_eq!(loaded.state.project, before.state.project);
}

#[test]
fn break_slices_validate_pcm_and_reopen_with_timed_triggers() {
    use hex_devices::sampler::state::{AuthoredMode, SamplerState};
    let files = Files::new(false);
    let path = files.source.with_file_name("break.wav");
    let write = |level: f32| {
        let mut frame = 0usize;
        hex_export::write_float_wav_new(&path, 48000, 48000, &AtomicBool::new(false), |block| {
            for pair in block {
                let phase = frame % 12000;
                *pair = if phase < 64 {
                    [level * (1. - phase as f32 / 64.); 2]
                } else {
                    [0.; 2]
                };
                frame += 1;
            }
            Ok(())
        })
        .unwrap();
    };
    write(0.7);
    let mut budget = reservation();
    budget.max_scan_frames = 200000;
    budget.storage.max_retained_bytes = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
    budget.storage.max_construction_peak_bytes =
        hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 3;
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        500000,
        None,
        crate::service::resident_audio::tests::fixture_sink(),
        budget,
    )
    .unwrap();
    event(&service);
    service.submit(Request::Import(path.clone())).unwrap();
    let before = event(&service);
    assert!(before.error.is_none(), "{:?}", before.error);
    let source = &before.state.project.tracks()[0];
    let clip = source.clips()[0].id();
    let load = || Request::LoadFirstSampler {
        request_id: 1,
        project_generation: 0,
        revision: before.state.revision,
        target: crate::service::SamplerLoadTarget::Slices { clip },
        path: path.clone(),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let mut looped = hex_project::Editor::new((*before.state.project).clone(), 1).unwrap();
    looped
        .execute(
            hex_project::ClipCommand::SetClipLooping {
                clip,
                looping: true,
            }
            .into(),
        )
        .unwrap();
    assert!(
        crate::service::protocol::validate_sampler_load_target(
            looped.project(),
            &crate::service::SamplerLoadTarget::Slices { clip }
        )
        .is_err()
    );
    let mut stale = load();
    if let Request::LoadFirstSampler { revision, .. } = &mut stale {
        *revision += 1;
    }
    service.submit(stale).unwrap();
    let rejected = event(&service);
    assert!(rejected.error.is_some());
    assert_eq!(rejected.state.project, before.state.project);
    // Muted clip is explicitly refused by slice target validation.
    let mut muted = hex_project::Editor::new((*before.state.project).clone(), 1).unwrap();
    muted
        .execute(
            hex_project::ClipCommand::SetClipActive {
                clip,
                active: false,
            }
            .into(),
        )
        .unwrap();
    assert!(
        crate::service::protocol::validate_sampler_load_target(
            muted.project(),
            &crate::service::SamplerLoadTarget::Slices { clip }
        )
        .is_err()
    );
    // Slicing reads directly from in-memory resident audio without touching disk.
    let backup = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    service.submit(load()).unwrap();
    let loaded = event(&service);
    fs::write(&path, &backup).unwrap();
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    let p = &loaded.state.project;
    assert_eq!(&p.tracks()[0], source);
    let track = &p.tracks()[1];
    let state = track.instrument().unwrap().state();
    let sampler = SamplerState::from_native(state).unwrap();
    assert!(sampler.v4.choke_self);
    assert!(sampler.v4.fade_in_ms >= 1.0);
    assert!(sampler.v4.fade_out_ms >= 2.0);
    let AuthoredMode::Slice {
        starts, base_note, ..
    } = sampler.mode
    else {
        panic!("slice mode")
    };
    let midi = &track.midi_clips()[0];
    assert_eq!(starts.len(), 4, "{starts:?}");
    assert_eq!(starts.len(), midi.notes().len());
    for (i, (note, offset)) in midi.notes().iter().zip(&starts).enumerate() {
        assert_eq!(note.pitch(), base_note + i as u8);
        assert!(offset.abs_diff(12000 * i) < 400);
        assert!(
            p.tempo_map()
                .beat_to_frame(note.start())
                .unwrap()
                .abs_diff(*offset as u64)
                <= 1
        );
    }
    service.submit(Request::Undo).unwrap();
    let undone = event(&service);
    assert!(undone.error.is_none(), "{:?}", undone.error);
    assert_eq!(undone.state.project.tracks(), before.state.project.tracks());
    assert_eq!(undone.state.project.assets().count(), 1);
    service.submit(Request::Redo).unwrap();
    assert_eq!(event(&service).state.project, *p);
    let saved = path.with_file_name("sliced.hex");
    service.submit(Request::SaveNew(saved.clone())).unwrap();
    let saved_event = event(&service);
    assert!(saved_event.save_complete, "{:?}", saved_event.error);
    service.submit(Request::Open(saved)).unwrap();
    let reopened = event(&service);
    assert!(reopened.open_complete, "{:?}", reopened.error);
    assert_eq!(reopened.state.project.tracks(), p.tracks());
    assert_eq!(reopened.state.project.assets().count(), 2);
}

#[test]
fn slice_supports_non_project_rate_over_128_transients_and_session_clips() {
    use hex_devices::sampler::state::{AuthoredMode, SamplerState};
    let dir = crate::test_temp::TempDir::new("hex-slice-upgraded");
    // 44.1 kHz WAV imported into a 48 kHz project, containing 140 sharp impulses
    // (exceeding MAX_SLICES = 128) spaced every 2000 frames (~45 ms).
    let path = dir.join("dense-44k.wav");
    let sr = 44_100_u32;
    let count = 140_usize;
    let spacing = 2_000_usize;
    let total = count * spacing;
    let mut frame = 0_usize;
    hex_export::write_float_wav_new(&path, sr, total as u64, &AtomicBool::new(false), |block| {
        for pair in block {
            let phase = frame % spacing;
            let amp = if phase < 64 {
                0.85 * (1.0 - phase as f32 / 64.0)
            } else {
                0.0
            };
            *pair = [amp, amp];
            frame += 1;
        }
        Ok(())
    })
    .unwrap();
    let mut budget = reservation();
    budget.max_scan_frames = 600_000;
    budget.storage.max_retained_bytes = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 4;
    budget.storage.max_construction_peak_bytes =
        hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 6;
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        2_500_000,
        None,
        crate::service::resident_audio::tests::fixture_sink(),
        budget,
    )
    .unwrap();
    event(&service);
    service.submit(Request::Import(path.clone())).unwrap();
    let imported = event(&service);
    assert!(imported.error.is_none(), "{:?}", imported.error);
    let clip = imported.state.project.tracks()[0].clips()[0].id();

    // Slicing a 44.1 kHz clip with >128 transients in a 48 kHz project caps cleanly to 128 slices.
    service
        .submit(Request::LoadFirstSampler {
            request_id: 2,
            project_generation: 0,
            revision: imported.state.revision,
            target: crate::service::SamplerLoadTarget::Slices { clip },
            path: path.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
        })
        .unwrap();
    let sliced = event(&service);
    assert!(sliced.error.is_none(), "{:?}", sliced.error);
    let track = &sliced.state.project.tracks()[1];
    let sampler = SamplerState::from_native(track.instrument().unwrap().state()).unwrap();
    let AuthoredMode::Slice { starts, .. } = sampler.mode else {
        panic!("expected slice mode");
    };
    assert_eq!(starts.len(), hex_devices::sampler::MAX_SLICES);
    assert!(starts.windows(2).all(|w| w[0] < w[1]));
    assert!(sampler.v4.choke_self);

    // Session audio clip slicing also succeeds.
    let audio_track = sliced.state.project.tracks()[0].id();
    let scene = sliced.state.project.scenes()[0].id();
    let arr_clip = &sliced.state.project.tracks()[0].clips()[0];
    let asset = arr_clip.asset();
    let pb_len = arr_clip.duration();
    service
        .submit(Request::Edit(Command::from(
            hex_project::ClipCommand::CreateSessionAudioClip {
                track: audio_track,
                scene,
                name: "session slice".into(),
                asset,
                source_start: 0,
                source_end: pb_len,
            },
        )))
        .unwrap();
    let placed = event(&service);
    assert!(placed.error.is_none(), "{:?}", placed.error);
    let hex_project::SessionCellContent::Audio(session_clip) = placed
        .state
        .project
        .session_cell(audio_track, scene)
        .unwrap()
    else {
        panic!("expected session audio clip");
    };
    let session_clip_id = session_clip.id();
    service
        .submit(Request::LoadFirstSampler {
            request_id: 3,
            project_generation: 0,
            revision: placed.state.revision,
            target: crate::service::SamplerLoadTarget::Slices {
                clip: session_clip_id,
            },
            path,
            cancel: Arc::new(AtomicBool::new(false)),
        })
        .unwrap();
    let session_sliced = event(&service);
    assert!(session_sliced.error.is_none(), "{:?}", session_sliced.error);
    let session_track = session_sliced.state.project.tracks().last().unwrap();
    let session_sampler =
        SamplerState::from_native(session_track.instrument().unwrap().state()).unwrap();
    assert!(matches!(session_sampler.mode, AuthoredMode::Slice { .. }));
}
