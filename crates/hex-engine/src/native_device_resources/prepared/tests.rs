use super::*;
use crate::{
    Audio, AudioStorageLedgerReservation, PreparedRevision, SessionPlayback,
    SessionPlaybackCommand, SineTable,
};
use hex_lattice_contract::{DeviceAssetKey, DeviceAssetReference};
use hex_project::{BeatTime, Command, Created, Editor};
use std::{collections::BTreeMap, sync::Arc};

#[test]
fn paused_native_sampler_keeps_its_resident_source_lease() {
    use crate::live_keyboard_runtime::ComputerKeyboardInput;
    use crate::playback::{Playback, PlaybackCommand};
    use hex_lattice_contract::DeviceTypeId;

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::ImportDeviceAsset {
                path: "monitor-source.wav".into(),
                sample_rate: 48_000,
                frames: 512,
            },
        ))
        .unwrap()
    else {
        panic!("asset")
    };
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "sampler".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: crate::native_device_resources::current_sampler_fixture::one_shot_state(
                    512, asset,
                )
                .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("sampler track")
    };
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: crate::default_native_device_state_for_class(
                crate::NativeDeviceClass::Effect,
                DeviceTypeId::from_static("hex.limiter"),
            )
            .unwrap(),
        }))
        .unwrap();
    let cancel = AtomicBool::new(false);
    let mut store = ResidentDeviceAssets::default();
    store
        .insert_on_control(
            (
                asset,
                crate::OwnedAudioSource::try_resident(48_000, vec![[0.25, -0.125]; 512])
                    .ok()
                    .unwrap(),
            ),
            0,
            AudioStorageLedgerReservation {
                data_rows: 256,
                handle_rows: 64,
                root_rows: 32,
                max_retained_bytes: 20_000_000,
                max_construction_peak_bytes: 20_000_000,
            },
            512,
            &cancel,
            || Ok::<_, ResourcePreparationError>(()),
        )
        .unwrap();
    let resources =
        PreparedDeviceResources::prepare_on_control(&store, editor.project(), 20_000_000, &cancel)
            .unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare_with_device_resources(
            editor.project(),
            &BTreeMap::new(),
            crate::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(SineTable::new()),
                previous_session: None,
                transforms: &crate::audio_transform::AudioTransformPreparation::default(),
                resources: &resources,
                max_scan_frames: 4096,
                cancel: &cancel,
            },
        )
        .unwrap(),
    );
    let latency = revision.arrangement().main_latency_frames() as usize;
    assert!(latency > 0);
    assert!(
        Playback::paused_source_monitor_allowance_on_control(&revision, Some(&resources)).unwrap()
            > 0
    );
    let mut playback =
        Playback::try_from_prepared_with_device_resources(revision, &resources).unwrap();
    let lease_id = {
        let mut leases = playback.device_resource_leases();
        let id = leases.next().unwrap().id;
        assert!(leases.next().is_none());
        id
    };
    let keys = Arc::new(ComputerKeyboardInput::default());
    playback
        .prepare_computer_keyboard(editor.project(), track, Arc::clone(&keys))
        .unwrap();
    playback
        .prepare_resident_paused_source_monitor(Some(&resources))
        .unwrap();
    playback.apply(PlaybackCommand::Play);
    playback.render(&mut [[0.0; 2]; 4]).unwrap();
    playback.apply(PlaybackCommand::Pause);
    keys.set_key(0, Some((60, 100, 1))).unwrap();
    let mut output = vec![[0.0; 2]; latency + 64];
    playback.render(&mut output).unwrap();
    assert!(output[..latency].iter().all(|frame| *frame == [0.0; 2]));
    assert!(
        output[latency..]
            .iter()
            .any(|frame| frame[0] > 0.0 && frame[1] < 0.0)
    );
    assert_eq!(playback.position(), 4);
    playback.apply(PlaybackCommand::Stop);
    assert!(
        playback
            .device_resource_leases()
            .map(|lease| lease.id)
            .eq([lease_id])
    );
}

#[test]
fn registered_sampler_mixes_original_pcm_with_sine_and_same_asset_project_rate_audio() {
    // Match the existing bounded production seek-worker stack, including debug-build temporaries.
    let run = registered_sampler_mixes_original_pcm_with_sine_and_same_asset_project_rate_audio_on_control;
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(run)
        .unwrap()
        .join()
        .unwrap();
}
#[test]
fn registered_sampler_mixes_streamed_clips_without_losing_ordinary_resource_scope() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| registered_sampler_fixture(true, false))
        .unwrap()
        .join()
        .unwrap();
}
#[test]
fn shared_sampler_has_one_receiver_resource_configuration_and_ordinary_fallback() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| registered_sampler_fixture(false, true))
        .unwrap()
        .join()
        .unwrap();
}
fn registered_sampler_mixes_original_pcm_with_sine_and_same_asset_project_rate_audio_on_control() {
    registered_sampler_fixture(false, false);
}
fn registered_sampler_fixture(streamed: bool, shared: bool) {
    let cancel = AtomicBool::new(false);
    let mut editor = Editor::new(Project::new(16000).unwrap(), 16).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::ImportDeviceAsset {
                path: "source.wav".into(),
                sample_rate: 8000,
                frames: 4,
            },
        ))
        .unwrap()
    else {
        panic!("asset")
    };
    let registry = hex_devices::native_instrument_registry().unwrap();
    let sine_state = hex_project::test_instrument_state().unwrap();
    let mut sampler_state =
        hex_devices::sampler::state::SamplerState::for_source_frames(4).unwrap();
    sampler_state.mode = hex_devices::sampler::state::AuthoredMode::OneShot {
        gate: hex_devices::sampler::GateMode::Trigger,
    };
    sampler_state.envelope = hex_devices::sampler::Envelope {
        attack_seconds: 0.0,
        decay_seconds: 0.0,
        sustain: 1.0,
        release_seconds: 0.0,
    };
    let sampler_state = sampler_state
        .to_native()
        .unwrap()
        .with_asset_references(vec![DeviceAssetReference {
            slot: DeviceAssetSlot::new(1).unwrap(),
            asset: DeviceAssetKey::new(asset.value()).unwrap(),
        }])
        .unwrap();
    for (name, state) in [("sampler", sampler_state), ("sine", sine_state.clone())] {
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("midi track")
        };
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument { track, state },
            ))
            .unwrap();
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::ONE,
            }))
            .unwrap()
        else {
            panic!("midi clip")
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 60,
                channel: 0,
                velocity: 127,
            }))
            .unwrap();
    }
    let Created::Track(audio_track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "audio".into(),
        }))
        .unwrap()
    else {
        panic!("audio track")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track: audio_track,
            asset,
            start: 0,
            duration: 8,
            source_offset: 0,
            source_length: 8,
            looping: false,
        }))
        .unwrap();
    let shared_contributor = shared.then(|| {
        let receiver = editor.project().tracks()[0].id();
        let source = editor
            .project()
            .track(receiver)
            .unwrap()
            .source_id()
            .unwrap();
        let Created::Track(contributor) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "shared contributor".into(),
            }))
            .unwrap()
        else {
            panic!("contributor")
        };
        editor
            .execute(Command::from(
                hex_project::LinkedSourceEdit::BindTrackSource {
                    track: contributor,
                    source: Some(source),
                },
            ))
            .unwrap();
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track: contributor,
                start: BeatTime::ZERO,
                length: BeatTime::ONE,
            }))
            .unwrap()
        else {
            panic!("contributor clip")
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 64,
                channel: 0,
                velocity: 127,
            }))
            .unwrap();
        contributor
    });
    let limits = AudioStorageLedgerReservation {
        data_rows: 256,
        handle_rows: 64,
        root_rows: 32,
        max_retained_bytes: 20_000_000,
        max_construction_peak_bytes: 20_000_000,
    };
    let original = vec![[0.125, -0.25], [0.5, 0.0], [-0.125, 0.25], [0.0, 0.0]];
    let mut store = ResidentDeviceAssets::default();
    store
        .insert_on_control(
            (
                asset,
                crate::OwnedAudioSource::try_resident(8000, original)
                    .ok()
                    .unwrap(),
            ),
            0,
            limits,
            4,
            &cancel,
            || Ok::<_, ResourcePreparationError>(()),
        )
        .unwrap();
    let resources =
        PreparedDeviceResources::prepare_on_control(&store, editor.project(), 20_000_000, &cancel)
            .unwrap();
    let derivative = [
        [0.125, -0.25],
        [0.3125, -0.125],
        [0.5, 0.0],
        [0.1875, 0.125],
        [-0.125, 0.25],
        [-0.0625, 0.125],
        [0.0, 0.0],
        [0.0, 0.0],
    ];
    let media = BTreeMap::from([(asset, Audio::new(16000, derivative.to_vec()).unwrap())]);
    let table = Arc::new(SineTable::new());
    let transforms = crate::audio_transform::AudioTransformPreparation::default();
    let prepare = |scope: &PreparedDeviceResources, work| {
        PreparedRevision::prepare_with_device_resources(
            editor.project(),
            &media,
            crate::PreparedDeviceResourcesInputs {
                sine_table: Arc::clone(&table),
                previous_session: None,
                transforms: &transforms,
                resources: scope,
                max_scan_frames: work,
                cancel: &cancel,
            },
        )
    };
    assert!(
        prepare(&resources, 7).is_err(),
        "one deduplicated two-scan factory requires 8 source frames"
    );
    assert_eq!(
        resources
            .compiler_scan_work_on_control(editor.project())
            .unwrap(),
        8
    );
    let revision = Arc::new(prepare(&resources, 8).unwrap());
    // Bypassed configured instruments also prepare once (2 * frames) across
    // Arrangement and Session instead of twice.
    {
        let mut bypassed = Editor::new(editor.project().clone(), 16).unwrap();
        let device = bypassed.project().tracks()[0].instrument().unwrap().id();
        bypassed
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device,
                bypassed: true,
            }))
            .unwrap();
        let bypassed_resources = PreparedDeviceResources::prepare_on_control(
            &store,
            bypassed.project(),
            20_000_000,
            &cancel,
        )
        .unwrap();
        assert_eq!(
            bypassed_resources
                .compiler_scan_work_on_control(bypassed.project())
                .unwrap(),
            8
        );
        assert!(
            PreparedRevision::prepare_with_device_resources(
                bypassed.project(),
                &media,
                crate::PreparedDeviceResourcesInputs {
                    sine_table: Arc::clone(&table),
                    previous_session: None,
                    transforms: &transforms,
                    resources: &bypassed_resources,
                    max_scan_frames: 7,
                    cancel: &cancel
                }
            )
            .is_err(),
            "bypassed deduplicated two-scan factory requires 8 source frames"
        );
        assert!(
            PreparedRevision::prepare_with_device_resources(
                bypassed.project(),
                &media,
                crate::PreparedDeviceResourcesInputs {
                    sine_table: Arc::clone(&table),
                    previous_session: None,
                    transforms: &transforms,
                    resources: &bypassed_resources,
                    max_scan_frames: 8,
                    cancel: &cancel
                }
            )
            .is_ok()
        );
    }
    assert!(matches!(
        crate::PausedTrackMonitor::resident_runtime_allowance_on_control(
            &revision,
            &resources,
            audio_track,
        ),
        Err(crate::SessionPlaybackError::InvalidCommand)
    ));
    if let Some(contributor) = shared_contributor {
        let receiver = editor.project().tracks()[0].id();
        let source = editor
            .project()
            .track(receiver)
            .unwrap()
            .source_id()
            .unwrap();
        assert_eq!(resources.configurations.len(), 1);
        assert_eq!(resources.configurations[0].track, receiver);
        assert!(resources.lease_on_control(receiver).unwrap().is_some());
        assert!(resources.lease_on_control(contributor).unwrap().is_none());
        assert!(revision.source_routing().has_shared_sources());
        assert_eq!(
            revision.source_routing().receiver(contributor),
            Some(receiver)
        );
        let playback =
            SessionPlayback::new_with_device_resources(Arc::clone(&revision), &resources).unwrap();
        assert_eq!(playback.device_resource_leases().count(), 1);
        let private = ControlSamplerSources::prepare_on_control(
            &store,
            editor.project(),
            20_000_000,
            8,
            &cancel,
        )
        .unwrap();
        assert!(private.has_track(receiver));
        assert!(!private.has_track(contributor));
        // The same singleton sampler qualifies for CURRENT; binding the extra
        // contributor declines only that closed constructor, while the ordinary
        // resource-backed revision above has already succeeded.
        let mut closed = Editor::new(editor.project().clone(), 16).unwrap();
        let unrelated = closed
            .project()
            .tracks()
            .iter()
            .filter(|track| track.id() != receiver && track.id() != contributor)
            .map(|track| track.id())
            .collect::<Vec<_>>();
        for track in unrelated {
            closed
                .execute(Command::from(hex_project::TrackCommand::RemoveTrack(track)))
                .unwrap();
        }
        assert!(matches!(
            super::super::current_sampler::validate_project(closed.project()),
            Err(AudioStorageError::UnsupportedGraph)
        ));
        closed
            .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
                contributor,
            )))
            .unwrap();
        assert_eq!(
            super::super::current_sampler::validate_project(closed.project()),
            Ok(true)
        );
        editor
            .execute(Command::from(
                hex_project::LinkedSourceEdit::SetNativeSourceReceiver {
                    source,
                    track: Some(contributor),
                },
            ))
            .unwrap();
        assert!(resources.validate_project(editor.project()).is_err());
        let moved = PreparedDeviceResources::prepare_on_control(
            &store,
            editor.project(),
            20_000_000,
            &cancel,
        )
        .unwrap();
        assert_eq!(moved.configurations.len(), 1);
        assert_eq!(moved.configurations[0].track, contributor);
        assert!(moved.lease_on_control(receiver).unwrap().is_none());
        assert!(moved.lease_on_control(contributor).unwrap().is_some());
        editor
            .execute(Command::from(
                hex_project::LinkedSourceEdit::SetNativeSourceReceiver {
                    source,
                    track: None,
                },
            ))
            .unwrap();
        let silent = PreparedDeviceResources::prepare_on_control(
            &store,
            editor.project(),
            20_000_000,
            &cancel,
        )
        .unwrap();
        assert!(silent.configurations.is_empty());
        return;
    }
    assert!(
        SessionPlayback::new(Arc::clone(&revision)).is_err(),
        "resource-free constructor cannot omit custody"
    );
    let foreign =
        PreparedDeviceResources::prepare_on_control(&store, editor.project(), 20_000_000, &cancel)
            .unwrap();
    assert!(SessionPlayback::new_with_device_resources(Arc::clone(&revision), &foreign).is_err());
    if streamed {
        let generation = 17;
        let key = crate::StreamSourceKey::new(generation, asset);
        let canonical = editor.project().asset(asset).unwrap();
        let metadata = Arc::new(
            crate::StreamedSourceMetadata::new(
                key,
                canonical.source_sample_rate(),
                editor.project().sample_rate(),
                canonical.source_frames(),
                canonical.playback_frames(),
                canonical.conversion_version(),
                [0x17; 32],
            )
            .unwrap(),
        );
        let mixed = BTreeMap::from([(
            asset,
            crate::compile::PreparedAudioSource::Streamed(metadata),
        )]);
        let prepare = |generation, scan| {
            PreparedRevision::prepare_with_prepared_audio_sources_and_device_resources(
                editor.project(),
                &mixed,
                generation,
                crate::PreparedDeviceResourcesInputs {
                    sine_table: Arc::clone(&table),
                    previous_session: None,
                    transforms: &transforms,
                    resources: &resources,
                    max_scan_frames: scan,
                    cancel: &cancel,
                },
            )
        };
        assert!(
            prepare(0, 8).is_err(),
            "zero generation refuses even before source lookup"
        );
        assert!(
            prepare(generation + 1, 8).is_err(),
            "foreign stream generation refuses"
        );
        assert!(
            prepare(generation, 7).is_err(),
            "ordinary factory work bound still applies"
        );
        let mixed = Arc::new(prepare(generation, 8).unwrap());
        assert!(mixed.contains_streamed_sources());
        assert!(mixed.requires_device_resources());
        assert!(SessionPlayback::new(Arc::clone(&mixed)).is_err());
        assert!(SessionPlayback::new_with_device_resources(Arc::clone(&mixed), &foreign).is_err());
        struct Pages<'a> {
            key: crate::StreamSourceKey,
            frames: &'a [crate::Frame],
        }
        impl crate::MediaPages for Pages<'_> {
            fn page(
                &mut self,
                key: crate::StreamSourceKey,
                index: u64,
            ) -> Option<crate::BorrowedMediaPage<'_>> {
                (key == self.key && index == 0).then_some(crate::BorrowedMediaPage {
                    page_index: index,
                    frames: self.frames,
                })
            }
            fn request_page(&mut self, _: crate::StreamSourceKey, _: u64) {
                panic!("fixture page is ready")
            }
        }
        let mut pages = Pages {
            key,
            frames: &derivative,
        };
        let mut expected = crate::playback::Playback::try_from_prepared_with_device_resources(
            Arc::clone(&revision),
            &resources,
        )
        .unwrap();
        let mut actual =
            crate::playback::Playback::try_from_prepared_with_device_resources(mixed, &resources)
                .unwrap();
        let context = crate::AudioSourceContext {
            project_generation: 11,
            editor_revision: 29,
        };
        let action = crate::PlaybackAction::Transport(crate::PlaybackCommand::PlayFrom(0));
        let prepare_action = |runtime: &mut crate::playback::Playback| {
            runtime
                .stream_playback(context)
                .prepare_stream_action(action)
                .unwrap()
        };
        let wrong_context = crate::AudioSourceContext {
            editor_revision: 30,
            ..context
        };
        let prepared = prepare_action(&mut actual);
        let mut wrong = actual.stream_playback(wrong_context);
        assert!(
            wrong
                .visit_prepared_stream_action(&prepared, 8, &mut |_| Ok(()))
                .is_err()
        );
        assert!(wrong.commit_stream_action(prepared).is_err());
        assert!(!actual.playing());
        let prepared = prepare_action(&mut actual);
        assert!(
            expected
                .stream_playback(context)
                .commit_stream_action(prepared)
                .is_err()
        );
        assert!(!actual.playing());
        assert!(!expected.playing());
        // Demand preflight borrows the real ordinary predecessor and full native
        // successor. It does not inherit routes, move graph custody or play.
        let (window, report) = actual
            .stream_playback(context)
            .preview_stream_handoff_with_report(
                &mut expected.stream_playback(context),
                8,
                Some(true),
                &mut |extent| {
                    assert_eq!(extent.source, key.into());
                    Ok(())
                },
            )
            .unwrap();
        assert!(!report.running_audio_restart());
        assert_eq!(window.frames, 8);
        assert!(!actual.playing());
        assert!(!expected.playing());
        let prepared = prepare_action(&mut actual);
        let mut extents = Vec::new();
        let window = actual
            .stream_playback(context)
            .visit_prepared_stream_action(&prepared, 8, &mut |extent| {
                extents.push(extent);
                Ok(())
            })
            .unwrap();
        assert_eq!(window.frames, 8);
        assert!(!extents.is_empty());
        assert!(extents.iter().all(|extent| extent.source == key.into()));
        actual
            .stream_playback(context)
            .commit_stream_action(prepared)
            .unwrap();
        assert!(actual.playing());
        for runtime in [&mut expected, &mut actual] {
            runtime
                .try_apply_action(crate::PlaybackAction::Transport(
                    crate::PlaybackCommand::Play,
                ))
                .unwrap();
        }
        for frames in [1, 3, 4, 17] {
            let mut resident = vec![[0.0; 2]; frames];
            let mut streamed = vec![[0.0; 2]; frames];
            expected.render(&mut resident).unwrap();
            actual
                .stream_playback(context)
                .render_with_pages_and_signal_observers(&mut streamed, &mut pages, None, None)
                .unwrap();
            assert_eq!(
                streamed, resident,
                "original-rate sampler, vector and converted clip share the ordinary render kernel"
            );
        }
        // Interactive held-note starts use the same original-rate sampler
        // resources and page admission. No private scope or prefix replay.
        for destination in [3, 8_000] {
            let action =
                crate::PlaybackAction::Transport(crate::PlaybackCommand::PlayFrom(destination));
            let plan = actual
                .stream_playback(context)
                .prepare_stream_action(action)
                .unwrap();
            actual
                .stream_playback(context)
                .visit_prepared_stream_action(&plan, 8, &mut |_| Ok(()))
                .unwrap();
            actual
                .stream_playback(context)
                .commit_stream_action(plan)
                .unwrap();
            expected.try_apply_action(action).unwrap();
            let mut resident = [[0.0; 2]; 8];
            let mut streamed = resident;
            expected.render(&mut resident).unwrap();
            actual
                .stream_playback(context)
                .render_with_pages_and_signal_observers(&mut streamed, &mut pages, None, None)
                .unwrap();
            assert_eq!(streamed, resident);
            assert_eq!(actual.position(), destination + 8);
        }
        // Resource custody is independent of page readiness. The ordinary book must
        // admit/retire the scoped graph without treating file extent as resident PCM.
        let mut book = DeviceResourcePublication::reserve_on_control(limits, 8, 8).unwrap();
        let actual = match book.publish_on_control(actual, Ok::<_, ()>) {
            Ok(runtime) => runtime,
            Err(DeviceResourcePublishError::Resources { reason, .. }) => {
                panic!("mixed resource admission: {reason:?}")
            }
            Err(DeviceResourcePublishError::Publication(())) => panic!("unexpected queue refusal"),
        };
        assert_eq!(book.outstanding_leases(), 1);
        let registered = [book.admission_on_control()];
        let phase = DeviceResourcePhase {
            registered: &registered,
            stores: &[],
            selections: &[],
            outbound: &[],
            legacy: &[],
            checked_runtime_bytes: 0,
            construction_bytes: 0,
        };
        assert_eq!(
            inspect_device_resource_union(&phase, &phase, limits)
                .unwrap()
                .retained_frames,
            4,
            "the registered mixed graph retains only the four original sampler PCM frames"
        );
        assert!(book.retire_on_control(Box::new(actual)).is_ok());
        assert_eq!(book.outstanding_leases(), 0);
        return;
    }

    assert!(
        PreparedDeviceResources::prepare_on_control(
            &store,
            editor.project(),
            resources.metadata_bytes().unwrap() - 1,
            &cancel
        )
        .is_err()
    );
    {
        // Current/staged configuration handles, active runtime anchors and prospective anchors
        // share one actual original bank. Separate clip PCM remains a conservative allowance.
        let track = editor.project().tracks()[0].id();
        let factory = revision
            .session()
            .mutable_instrument_factory(track)
            .unwrap();
        let bound = resources.factory_inline_bound(track).unwrap();
        assert_eq!(
            resource_factory_storage_bytes(factory, bound).unwrap(),
            std::mem::size_of_val(factory)
        );
        let proof = revision.session().mutable_history_retarget(track).unwrap();
        let proof_bytes = std::mem::size_of_val(proof);
        assert_eq!(
            resources.compiler_construction_allowance_bytes().unwrap(),
            std::mem::size_of_val(factory) * 2 + proof_bytes,
            "both factory copies and the actual proof overlap before compilation finishes"
        );
        assert_eq!(
            revision.session().resource_factory_inline_bytes().unwrap(),
            std::mem::size_of_val(factory) + proof_bytes
        );
        for declared in [
            None,
            Some(std::mem::size_of::<FactoryDeclaration<'_>>() + 1),
        ] {
            let bad = FactoryDeclaration {
                original: factory,
                declared,
            };
            assert_eq!(
                resource_factory_storage_bytes(&bad, usize::MAX),
                Err(AudioStorageError::UnknownStorage)
            );
        }
        assert!(resource_factory_storage_bytes(factory, bound - 1).is_err());
        let mut book = DeviceResourcePublication::reserve_on_control(limits, 8, 8).unwrap();
        let first = crate::playback::Playback::try_from_prepared_with_device_resources(
            Arc::clone(&revision),
            &resources,
        )
        .unwrap();
        let first = match book.publish_on_control(first, Ok::<_, ()>) {
            Ok(first) => first,
            Err(DeviceResourcePublishError::Resources { reason, .. }) => {
                panic!("initial publication: {reason:?}")
            }
            Err(DeviceResourcePublishError::Publication(())) => panic!("unexpected queue refusal"),
        };
        let next_revision = Arc::new(prepare(&foreign, 24).unwrap());
        let next = crate::playback::Playback::try_from_prepared_with_device_resources(
            Arc::clone(&next_revision),
            &foreign,
        )
        .unwrap();
        let refused = book.publish_admitted_on_control(next, |candidate, prospective| {
            let sets = [&resources, &foreign];
            let revisions = [revision.as_ref(), next_revision.as_ref()];
            let registered = [
                DeviceResourceAdmission::new(&sets, &[]).with_prepared_revisions(&revisions),
                prospective,
            ];
            let stores = [&store];
            let phase = DeviceResourcePhase {
                registered: &registered,
                stores: &stores,
                selections: &[],
                outbound: &[],
                legacy: &[],
                checked_runtime_bytes: 0,
                construction_bytes: 0,
            };
            let inventory = inspect_device_resource_union(&phase, &phase, limits).unwrap();
            // Two graphs share the same eight-frame derivative; the original is distinct.
            assert_eq!(inventory.retained_frames, 4 + 8);
            assert_eq!(inventory.construction_frames, 4 + 8);
            let too_small = AudioStorageLedgerReservation {
                max_retained_bytes: inventory.retained.retained_bytes - 1,
                ..limits
            };
            assert!(inspect_device_resource_union(&phase, &phase, too_small).is_err());
            Err::<(), _>(candidate)
        });
        let DeviceResourcePublishError::Publication(next) = refused.err().unwrap() else {
            panic!("resource preparation failed before full union admission")
        };
        assert!(Arc::ptr_eq(
            next.prepared_revision().unwrap(),
            &next_revision
        ));
        assert_eq!(
            book.outstanding_leases(),
            1,
            "refusal issues no prospective obligation"
        );
        // An unavailable-output/seek worker owns its exact unpublished candidate and a captured
        // resource set, until replacement/publication or actual worker-side retirement.
        let captured = foreign.capture_on_control(20_000_000).unwrap();
        let sets = [&resources, &foreign];
        let revisions = [revision.as_ref()];
        let registered = [
            DeviceResourceAdmission::new(&sets, &[]).with_prepared_revisions(&revisions),
            book.admission_on_control(),
            DeviceResourceAdmission::unpublished_on_control(&next, Some(&captured)),
        ];
        let stores = [&store];
        let phase = DeviceResourcePhase {
            registered: &registered,
            stores: &stores,
            selections: &[],
            outbound: &[],
            legacy: &[],
            checked_runtime_bytes: 0,
            construction_bytes: 0,
        };
        assert_eq!(
            inspect_device_resource_union(&phase, &phase, limits)
                .unwrap()
                .retained_frames,
            4 + 8
        );
        drop(next);
        assert!(book.retire_on_control(Box::new(first)).is_ok());
        assert_eq!(book.outstanding_leases(), 0);
    }
    let source_weak = Arc::downgrade(store.assets[0].1.owner.arc());
    drop(foreign);
    {
        let runtime =
            SessionPlayback::prepare_interactive_arrangement_preroll_with_device_resources(
                Arc::clone(&revision),
                &resources,
                3,
                3,
                true,
                &cancel,
            )
            .unwrap();
        let mut sought =
            crate::playback::Playback::from_interactive_arrangement_preroll(runtime).unwrap();
        assert_eq!(sought.position(), 3);
        let mut sought_pcm = [[0.0; 2]; 3];
        sought.render(&mut sought_pcm).unwrap();
        let sine = registry
            .prepare_instrument(
                &sine_state,
                &DevicePreparationContext {
                    sample_rate: 16000,
                    tuning: &hex_lattice::TuningTable::default(),
                    resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
                },
            )
            .unwrap()
            .prepare_note(60, 127)
            .unwrap();
        // Interactive Play-from starts the mutable sampler empty at the
        // destination. The analytic sine and the frame-anchored audio clip
        // keep their authored position; no prefix history is replayed.
        for (age, actual) in sought_pcm.into_iter().enumerate() {
            let sampler = derivative[age];
            let sine = sine.sample(age as u64 + 3, 8000, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            let audio = derivative[age + 3];
            for lane in 0..2 {
                assert!((actual[lane] - (sampler[lane] + sine[lane] + audio[lane])).abs() < 1e-6);
            }
        }
        // No prefix replays, so the replay work budget does not bind.
        let beyond_budget =
            SessionPlayback::prepare_interactive_arrangement_preroll_with_device_resources(
                Arc::clone(&revision),
                &resources,
                3,
                2,
                true,
                &cancel,
            )
            .unwrap();
        assert_eq!(beyond_budget.arrangement_frame(), 3);
    }
    let mut playback =
        SessionPlayback::new_with_device_resources(Arc::clone(&revision), &resources).unwrap();
    {
        let mut keyboard = crate::playback::Playback::try_from_prepared_with_device_resources(
            Arc::clone(&revision),
            &resources,
        )
        .unwrap();
        let input = Arc::new(crate::live_keyboard_runtime::ComputerKeyboardInput::default());
        input.set_key(0, Some((60, 127, 1))).unwrap();
        keyboard
            .prepare_computer_keyboard(editor.project(), editor.project().tracks()[0].id(), input)
            .unwrap();
        let mut monitored = [[0.0; 2]; 8];
        keyboard.render(&mut monitored).unwrap();
        assert_eq!(
            monitored, derivative,
            "stopped keyboard borrows the same original-rate source, without Arrangement clips"
        );
    }
    let sine = registry
        .prepare_instrument(
            &sine_state,
            &DevicePreparationContext {
                sample_rate: 16000,
                tuning: &hex_lattice::TuningTable::default(),
                resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
            },
        )
        .unwrap()
        .prepare_note(60, 127)
        .unwrap();
    drop(resources);
    drop(store);
    assert!(
        source_weak.upgrade().is_some(),
        "actual mutable runtime retains its original bank"
    );
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut output = [[0.0; 2]; 12];
    playback.render(&mut output).unwrap();
    for (frame, actual) in output.iter().enumerate() {
        let sample = derivative.get(frame).copied().unwrap_or([0.0; 2]);
        let sine = sine.sample(frame as u64, 8000, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        for lane in 0..2 {
            assert!(
                (actual[lane] - (sample[lane] + sine[lane] + sample[lane])).abs() < 1e-6,
                "frame {frame} lane {lane}: {}",
                actual[lane]
            );
        }
    }
    drop(playback);
    assert!(
        source_weak.upgrade().is_none(),
        "last runtime source owner is destroyed on control"
    );
    cancel.store(true, Ordering::Relaxed);
    assert!(
        PreparedDeviceResources::prepare_on_control(
            &ResidentDeviceAssets::default(),
            editor.project(),
            20_000_000,
            &cancel
        )
        .is_err()
    );
}

/// Preserve a real registered factory's runtime law while injecting an unknown/mismatched
/// immutable-storage declaration at the actual resource-admission validation boundary.
struct FactoryDeclaration<'a> {
    original: &'a dyn hex_lattice::PreparedMutableInstrumentRuntime,
    declared: Option<usize>,
}
impl hex_lattice::PreparedMutableInstrumentRuntime for FactoryDeclaration<'_> {
    fn resource_factory_inline_bytes(&self) -> Option<usize> {
        self.declared
    }
    fn runtime_version(&self) -> u32 {
        self.original.runtime_version()
    }
    fn declared_twin_bytes(&self) -> usize {
        self.original.declared_twin_bytes()
    }
    fn max_events_per_block(&self) -> usize {
        self.original.max_events_per_block()
    }
    fn max_active_occurrences(&self) -> usize {
        self.original.max_active_occurrences()
    }
    fn max_release_tail_frames(&self) -> u64 {
        self.original.max_release_tail_frames()
    }
    fn create_runtime(&self) -> Box<dyn hex_lattice::MutableInstrumentRuntime> {
        self.original.create_runtime()
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self.original.as_any()
    }
}

fn pcm_playback(audio: Audio) -> crate::playback::Playback {
    let clip = crate::Clip::new(audio, 0, 4, false).unwrap();
    let track = crate::Track::new(vec![clip], 1.0, false).unwrap();
    crate::playback::Playback::new(crate::Project::new(48_000, vec![track]).unwrap())
}
fn pcm_limits() -> AudioStorageLedgerReservation {
    AudioStorageLedgerReservation {
        data_rows: 256,
        handle_rows: 256,
        root_rows: 64,
        max_retained_bytes: 2_000_000,
        max_construction_peak_bytes: 2_000_000,
    }
}

#[test]
fn duplicated_sampler_admits_independent_configurations_over_one_pcm_source() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::ImportDeviceAsset {
                path: "duplicate-source.wav".into(),
                sample_rate: 48_000,
                frames: 512,
            },
        ))
        .unwrap()
    else {
        panic!("asset");
    };
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "sampler".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: super::super::current_sampler_fixture::one_shot_state(512, asset).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("sampler track");
    };
    let cancel = AtomicBool::new(false);
    let limits = pcm_limits();
    let mut store = ResidentDeviceAssets::default();
    store
        .insert_on_control(
            (
                asset,
                crate::OwnedAudioSource::try_resident(48_000, vec![[0.25, -0.125]; 512])
                    .ok()
                    .unwrap(),
            ),
            0,
            limits,
            512,
            &cancel,
            || Ok::<_, ResourcePreparationError>(()),
        )
        .unwrap();
    let prepare = |project: &Project| {
        PreparedDeviceResources::prepare_on_control(
            &store,
            project,
            limits.max_retained_bytes,
            &cancel,
        )
        .unwrap()
    };
    let original = prepare(editor.project());
    let Created::Tracks { first: copy, .. } = editor
        .execute(Command::from(hex_project::TrackCommand::DuplicateTracks {
            tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
            without_clips: false,
        }))
        .unwrap()
    else {
        panic!("duplicated track");
    };
    let duplicated = prepare(editor.project());
    let captured = duplicated
        .capture_on_control(limits.max_retained_bytes)
        .unwrap();
    let sets = [&original, &duplicated, &captured];
    let registered = [DeviceResourceAdmission::new(&sets[..2], &[])];
    let phase = DeviceResourcePhase {
        stores: &[&store],
        registered: &registered,
        selections: &[],
        outbound: &[],
        legacy: &[],
        checked_runtime_bytes: 0,
        construction_bytes: 0,
    };
    let uncaptured = inspect_device_resource_union(&phase, &phase, limits).unwrap();
    let registered = [DeviceResourceAdmission::new(&sets, &[])];
    let phase = DeviceResourcePhase {
        registered: &registered,
        ..phase
    };
    let inventory = inspect_device_resource_union(&phase, &phase, limits).unwrap();
    assert_eq!(inventory.retained_frames, 512);
    assert_eq!(inventory.construction_frames, 512);
    assert_eq!(
        inventory.retained.unresolved_handles,
        uncaptured.retained.unresolved_handles + 2
    );
    for resources in [&duplicated, &captured] {
        let original = resources.lease_on_control(track).unwrap().unwrap();
        let copied = resources.lease_on_control(copy).unwrap().unwrap();
        assert_eq!(
            original.resources().get(0).unwrap().pcm.frame(0),
            Some([0.25, -0.125])
        );
        assert_eq!(
            copied.resources().get(0).unwrap().pcm.frame(0),
            Some([0.25, -0.125])
        );
    }
}

fn pcm_inventory(registered: &[DeviceResourceAdmission<'_>], originals: &[&Audio]) -> u64 {
    let phase = DeviceResourcePhase {
        stores: &[],
        registered,
        selections: &[],
        outbound: &[],
        legacy: originals,
        checked_runtime_bytes: 0,
        construction_bytes: 0,
    };
    let inventory = inspect_device_resource_union(&phase, &phase, pcm_limits()).unwrap();
    assert_eq!(inventory.retained_frames, inventory.construction_frames);
    inventory.retained_frames
}
#[test]
fn pcm_union_counts_capacity_once_across_original_and_unpublished_aliases() {
    let mut frames = Vec::with_capacity(37);
    frames.resize(4, [0.25; 2]);
    let audio = Audio::new(48_000, frames).unwrap();
    let capacity = audio.pcm_capacity_frames() as u64;
    let candidate = pcm_playback(audio.clone());
    let views = [DeviceResourceAdmission::unpublished_on_control(
        &candidate, None,
    )];
    assert_eq!(pcm_inventory(&views, &[&audio, &audio]), capacity);
    // Content equality never deduplicates an independently allocated buffer.
    let distinct = Audio::new(48_000, audio.frames().to_vec()).unwrap();
    assert_eq!(
        pcm_inventory(&views, &[&audio, &distinct]),
        capacity + distinct.pcm_capacity_frames() as u64
    );
}

#[test]
fn paused_monitor_retains_deduplicated_pcm_and_budget_through_owner_destruction() {
    use crate::{PausedMonitorAdmissionError, PausedTrackMonitor, playback::Playback};

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "monitor.wav".into(),
            sample_rate: 48_000,
            frames: 4,
        }))
        .unwrap()
    else {
        panic!("audio track")
    };
    let cancel = AtomicBool::new(false);
    let resources = PreparedDeviceResources::prepare_on_control(
        &ResidentDeviceAssets::default(),
        editor.project(),
        4096,
        &cancel,
    )
    .unwrap();
    let media = BTreeMap::from([(asset, Audio::new(48_000, vec![[0.25; 2]; 4]).unwrap())]);
    let revision = Arc::new(
        PreparedRevision::prepare_with_device_resources(
            editor.project(),
            &media,
            crate::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(SineTable::new()),
                previous_session: None,
                transforms: &crate::audio_transform::AudioTransformPreparation::default(),
                resources: &resources,
                max_scan_frames: 0,
                cancel: &cancel,
            },
        )
        .unwrap(),
    );
    let graph =
        Playback::try_from_prepared_with_device_resources(Arc::clone(&revision), &resources)
            .unwrap();
    let frames = graph.resident_pcm_capacity_frames().unwrap();
    assert!(frames >= 4);
    let pcm = graph
        .resident_pcm_sources()
        .next()
        .unwrap()
        .downgrade_data();
    let graph_view = DeviceResourceAdmission::unpublished_on_control(&graph, Some(&resources));
    let inspect = |registered: &[DeviceResourceAdmission<'_>], limits| {
        let phase = DeviceResourcePhase {
            stores: &[],
            registered,
            selections: &[],
            outbound: &[],
            legacy: &[],
            checked_runtime_bytes: 0,
            construction_bytes: 0,
        };
        inspect_device_resource_union(&phase, &phase, limits)
    };
    const PREPARED_METADATA: usize = 1024;
    let refused = PausedTrackMonitor::prepare_admitted_resident_on_control(
        Arc::clone(&revision),
        &resources,
        track,
        PREPARED_METADATA,
        |monitor_view| inspect(&[graph_view, monitor_view], pcm_limits()).map(|_| ()),
    );
    assert!(matches!(
        refused,
        Err(PausedMonitorAdmissionError::Admission(_))
    ));
    let limits = AudioStorageLedgerReservation {
        max_retained_bytes: 256 * 1024 * 1024,
        max_construction_peak_bytes: 256 * 1024 * 1024,
        ..pcm_limits()
    };
    let before = inspect(&[graph_view], limits).unwrap();
    let runtime =
        PausedTrackMonitor::resident_runtime_allowance_on_control(&revision, &resources, track)
            .unwrap();
    let (monitor, hold) = PausedTrackMonitor::prepare_admitted_resident_on_control(
        revision,
        &resources,
        track,
        PREPARED_METADATA,
        |monitor_view| {
            let both = inspect(&[graph_view, monitor_view], limits)?;
            assert_eq!(both.retained_frames, frames);
            assert!(
                both.retained.data_bytes
                    >= before.retained.data_bytes + runtime + PREPARED_METADATA
            );
            Ok::<_, ResourcePreparationError>(())
        },
    )
    .unwrap();
    drop(graph);
    drop(media);
    drop(resources);
    let view = DeviceResourceAdmission::default().with_paused_monitor(&hold);
    assert!(!hold.released_on_control());
    assert_eq!(inspect(&[view], limits).unwrap().retained_frames, frames);
    drop(monitor);
    assert!(hold.released_on_control());
    // The inventory stays conservative until its holder actually releases it.
    assert_eq!(inspect(&[view], limits).unwrap().retained_frames, frames);
    assert!(pcm.upgrade().is_some());
    drop(hold);
    assert_eq!(inspect(&[], limits).unwrap().retained_frames, 0);
    assert!(pcm.upgrade().is_none());
}

#[test]
fn pcm_publication_refusal_retirement_and_output_custody_keep_exact_backing_union() {
    let audio = Audio::new(48_000, vec![[0.25; 2]; 4]).unwrap();
    let other = Audio::new(48_000, vec![[0.5; 2]; 4]).unwrap();
    let mut book = DeviceResourcePublication::reserve_on_control(pcm_limits(), 8, 2).unwrap();
    let accept = |result| match result {
        Ok(playback) => playback,
        Err(_) => panic!("publication refused"),
    };
    let first = accept(book.publish_on_control(pcm_playback(audio.clone()), Ok::<_, ()>));
    let second = accept(book.publish_on_control(pcm_playback(audio.clone()), Ok::<_, ()>));
    assert_eq!(pcm_inventory(&[book.admission_on_control()], &[&audio]), 4);
    // Full graph-record capacity refuses before invoking the enqueue closure.
    assert!(matches!(
        book.publish_on_control(pcm_playback(other.clone()), |_| -> Result<(), ()> {
            panic!("enqueue called at capacity")
        }),
        Err(DeviceResourcePublishError::Resources { .. })
    ));
    assert!(
        book.retire_on_control(Box::new(pcm_playback(other.clone())))
            .is_err()
    );
    assert_eq!(book.unreturned_graphs_on_control(), 2);
    assert!(book.retire_on_control(Box::new(first)).is_ok());
    assert_eq!(pcm_inventory(&[book.admission_on_control()], &[]), 4);
    let refused = book.publish_on_control(pcm_playback(other.clone()), Err::<(), _>);
    let Err(DeviceResourcePublishError::Publication(returned)) = refused else {
        panic!("queue refusal")
    };
    assert_eq!(book.unreturned_graphs_on_control(), 1);
    assert_eq!(pcm_inventory(&[book.admission_on_control()], &[]), 4);
    // Retry the exact returned owner; the refused capture committed no record.
    let third = accept(book.publish_on_control(returned, Ok::<_, ()>));
    assert_eq!(pcm_inventory(&[book.admission_on_control()], &[]), 8);
    assert!(book.retire_on_control(Box::new(second)).is_ok());
    assert_eq!(pcm_inventory(&[book.admission_on_control()], &[]), 4);
    assert!(book.retire_on_control(Box::new(third)).is_ok());
    assert_eq!(pcm_inventory(&[book.admission_on_control()], &[]), 0);
}

#[test]
fn pcm_retired_output_book_retains_backing_until_control_releases_custody() {
    let audio = Audio::new(48_000, vec![[0.25; 2]; 4]).unwrap();
    let weak = audio.downgrade_data();
    let mut book = DeviceResourcePublication::reserve_on_control(pcm_limits(), 8, 2).unwrap();
    let graph = match book.publish_on_control(pcm_playback(audio), Ok::<_, ()>) {
        Ok(graph) => graph,
        Err(_) => panic!("publication"),
    };
    // Shutdown can destroy the output graph before exclusive fresh-output custody.
    // Its detached book still accounts for and retains the old PCM on control.
    drop(graph);
    assert!(weak.upgrade().is_some());
    assert_eq!(pcm_inventory(&[book.admission_on_control()], &[]), 4);
    drop(book);
    assert!(weak.upgrade().is_none());
}

#[test]
fn native_source_program_bytes_remain_charged_through_refusal_and_matching_retirement() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            let registry = hex_devices::native_instrument_registry().unwrap();
            let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
            let Created::Track(track) = editor
                .execute(Command::from(
                    hex_project::TrackCommand::InsertTrackWithDevice {
                        name: "program custody".into(),
                        before_track: None,
                        slot: hex_project::TrackDeviceSlot::Instrument,
                        state: registry
                            .default_state(hex_devices::operator_state::OPERATOR_TYPE_ID)
                            .unwrap(),
                    },
                ))
                .unwrap()
            else {
                panic!("track")
            };
            let device = editor
                .project()
                .track(track)
                .unwrap()
                .instrument()
                .unwrap()
                .id();
            let plain = editor.project().clone();
            editor
                .execute(Command::from(
                    hex_project::AutomationCommand::ReplaceDeviceAutomation {
                        device,
                        parameter: hex_devices::operator_state::parameter::oscillator_level(1),
                        points: vec![hex_project::AutomationPoint {
                            beat: BeatTime::ZERO,
                            value: hex_project::AutomationValue::new(0.75).unwrap(),
                            outgoing: hex_project::AutomationInterpolation::Linear,
                        }],
                    },
                ))
                .unwrap();
            let cancel = AtomicBool::new(false);
            let store = ResidentDeviceAssets::default();
            let resources = PreparedDeviceResources::prepare_on_control(
                &store,
                editor.project(),
                20_000_000,
                &cancel,
            )
            .unwrap();
            let prepare = |project: &Project| {
                Arc::new(
                    PreparedRevision::prepare_with_device_resources(
                        project,
                        &BTreeMap::new(),
                        crate::PreparedDeviceResourcesInputs {
                            sine_table: Arc::new(SineTable::new()),
                            previous_session: None,
                            transforms: &crate::audio_transform::AudioTransformPreparation::default(
                            ),
                            resources: &resources,
                            max_scan_frames: resources
                                .compiler_scan_work_on_control(project)
                                .unwrap(),
                            cancel: &cancel,
                        },
                    )
                    .unwrap(),
                )
            };
            let plain = prepare(&plain);
            let automated = prepare(editor.project());
            let bytes = automated.session().instrument_automation_storage_bytes();
            assert!(bytes > 0);
            let graph = |revision: &Arc<PreparedRevision>| {
                crate::playback::Playback::try_from_prepared_with_device_resources(
                    Arc::clone(revision),
                    &resources,
                )
                .unwrap()
            };
            let plain_graph = graph(&plain);
            let curve_graph = graph(&automated);
            let base_bytes = plain_graph
                .resource_control_metadata_bytes_on_control()
                .unwrap();
            assert_eq!(
                curve_graph
                    .resource_control_metadata_bytes_on_control()
                    .unwrap(),
                base_bytes + bytes
            );
            let mut book =
                DeviceResourcePublication::reserve_on_control(pcm_limits(), 8, 3).unwrap();
            let empty = book.inspect(None).unwrap().data_bytes;
            let accept = |result| match result {
                Ok(graph) => graph,
                Err(_) => panic!("publication"),
            };
            let plain_graph = accept(book.publish_on_control(plain_graph, Ok::<_, ()>));
            let curve_graph = accept(book.publish_on_control(curve_graph, Ok::<_, ()>));
            let held = book.inspect(None).unwrap().data_bytes;
            assert_eq!(held - empty, base_bytes * 2 + bytes);
            let refused = book.publish_on_control(graph(&automated), Err::<(), _>);
            let Err(DeviceResourcePublishError::Publication(returned)) = refused else {
                panic!("queue refusal")
            };
            assert_eq!(book.inspect(None).unwrap().data_bytes, held);
            assert!(book.retire_on_control(Box::new(returned)).is_err());
            assert_eq!(book.inspect(None).unwrap().data_bytes, held);
            assert!(book.retire_on_control(Box::new(plain_graph)).is_ok());
            assert_eq!(
                book.inspect(None).unwrap().data_bytes - empty,
                base_bytes + bytes
            );
            assert!(book.retire_on_control(Box::new(curve_graph)).is_ok());
            assert_eq!(book.inspect(None).unwrap().data_bytes, empty);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn ordinary_registered_sampler_delivers_saved_gain_in_arrangement_and_session() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| ordinary_sampler_gain_on_control(false))
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn ordinary_registered_sampler_delivers_saved_host_output_trim() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| ordinary_sampler_gain_on_control(true))
        .unwrap()
        .join()
        .unwrap();
}

fn ordinary_sampler_gain_on_control(host_output: bool) {
    use crate::{LaunchQuantization, PlaybackAction, PlaybackCommand};
    use hex_devices::modulation::lfo;
    use hex_devices::sampler::{catalog::GAIN, state::TYPE_ID};
    use hex_lattice_contract::HostGain;
    use hex_project::{
        DeviceAutomationTarget, DeviceModulation, DeviceModulationRoute, ModulationAmount,
        ModulationDestination, ModulationOutputId, ModulationRange, ModulationRouteId,
        ModulationSourceId, Modulator,
    };

    const RATE: u32 = 48_000;
    let pcm = [
        [0.125, -0.25],
        [0.25, -0.125],
        [0.375, 0.125],
        [0.5, 0.25],
        [0.625, -0.125],
        [0.75, -0.25],
        [0.875, 0.25],
        [1.0, 0.125],
    ];
    let cancel = AtomicBool::new(false);
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 16).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::ImportDeviceAsset {
                path: "source.wav".into(),
                sample_rate: RATE,
                frames: pcm.len() as u64,
            },
        ))
        .unwrap()
    else {
        panic!("asset");
    };
    let mut authored =
        hex_devices::sampler::state::SamplerState::for_source_frames(pcm.len()).unwrap();
    authored.mode = hex_devices::sampler::state::AuthoredMode::OneShot {
        gate: hex_devices::sampler::GateMode::Trigger,
    };
    authored.gain = if host_output { 0.5 } else { 0.0 };
    let base_trim = if host_output { -3_000 } else { 0 };
    let original = authored
        .to_native()
        .unwrap()
        .with_output_gain_millidb(base_trim)
        .unwrap()
        .with_asset_references(vec![DeviceAssetReference {
            slot: DeviceAssetSlot::new(1).unwrap(),
            asset: DeviceAssetKey::new(asset.value()).unwrap(),
        }])
        .unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "sampler".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: original.clone(),
            },
        ))
        .unwrap()
    else {
        panic!("track");
    };
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let Created::Clip(arrangement) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("arrangement clip");
    };
    let Created::Scene(scene) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "a".into(),
        }))
        .unwrap()
    else {
        panic!("scene");
    };
    let Created::SessionClip(session) = editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "session".into(),
                source_length: BeatTime::ONE,
            },
        ))
        .unwrap()
    else {
        panic!("session clip");
    };
    for clip in [arrangement, session] {
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 60,
                channel: 0,
                velocity: 127,
            }))
            .unwrap();
    }
    assert_eq!(
        super::super::current_sampler::validate_project(editor.project()),
        Ok(true)
    );

    let mut store = ResidentDeviceAssets::default();
    store
        .insert_on_control(
            (
                asset,
                crate::OwnedAudioSource::try_resident(RATE, pcm.to_vec())
                    .ok()
                    .unwrap(),
            ),
            0,
            AudioStorageLedgerReservation {
                data_rows: 256,
                handle_rows: 64,
                root_rows: 32,
                max_retained_bytes: 20_000_000,
                max_construction_peak_bytes: 20_000_000,
            },
            pcm.len() as u64,
            &cancel,
            || Ok::<_, ResourcePreparationError>(()),
        )
        .unwrap();
    let resources =
        PreparedDeviceResources::prepare_on_control(&store, editor.project(), 20_000_000, &cancel)
            .unwrap();
    let table = Arc::new(SineTable::new());
    let prepare = |project: &Project| {
        PreparedRevision::prepare_with_device_resources(
            project,
            &BTreeMap::new(),
            crate::PreparedDeviceResourcesInputs {
                sine_table: Arc::clone(&table),
                previous_session: None,
                transforms: &crate::audio_transform::AudioTransformPreparation::default(),
                resources: &resources,
                max_scan_frames: 8 * pcm.len() as u64,
                cancel: &cancel,
            },
        )
        .map(Arc::new)
    };
    let next = editor.project().next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    let slot = Modulator {
        input_track: None,
        scale: Default::default(),
        id: source,
        enabled: true,
        color: Default::default(),
        state: lfo::Settings {
            rate: lfo::Rate::Hertz(12_000.0),
            phase: 0.0,
            waveform: lfo::Waveform::Square,
            ..Default::default()
        }
        .encode()
        .unwrap(),
    };
    let edit = |target, amount| {
        Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
            device,
            modulation: DeviceModulation::new(
                vec![slot.clone()],
                vec![DeviceModulationRoute {
                    id: ModulationRouteId::new(next + 1).unwrap(),
                    source,
                    output: ModulationOutputId::MAIN,
                    destination: ModulationDestination::Device {
                        device_type: TYPE_ID,
                        target,
                        vst3_class: None,
                    },
                    amount: ModulationAmount::new(amount).unwrap(),
                    range: ModulationRange::default(),
                    enabled: true,
                }],
            )
            .unwrap(),
        })
    };
    let (target, first_depth, second_depth) = if host_output {
        (
            DeviceAutomationTarget::HostOutputGain,
            6.0 / 84.0,
            12.0 / 84.0,
        )
    } else {
        (DeviceAutomationTarget::Parameter(GAIN), 0.125, 0.25)
    };
    let (_, first) = editor
        .execute_prepared(edit(target, first_depth), prepare)
        .unwrap();
    assert_eq!(
        super::super::current_sampler::validate_project(editor.project()),
        Err(AudioStorageError::UnsupportedGraph),
    );
    let (_, second) = editor
        .execute_prepared(edit(target, second_depth), prepare)
        .unwrap();
    let stable = editor.project().clone();
    assert!(
        editor
            .execute_prepared(
                edit(
                    DeviceAutomationTarget::Parameter(
                        hex_lattice_contract::ParameterId::from_static(19)
                    ),
                    0.25,
                ),
                prepare
            )
            .is_err()
    );
    assert_eq!(*editor.project(), stable);
    assert_eq!(stable.device(device).unwrap().state(), &original);
    assert!(first.session().instrument_modulation(track).is_some());

    let mut previous = crate::playback::Playback::try_from_prepared_with_device_resources(
        Arc::clone(&first),
        &resources,
    )
    .unwrap();
    let mut current =
        crate::playback::Playback::try_from_prepared_with_device_resources(second, &resources)
            .unwrap();
    previous
        .try_apply_action(PlaybackAction::Transport(PlaybackCommand::Play))
        .unwrap();
    let mut actual = [[0.0; 2]; 8];
    previous.render(&mut actual[..3]).unwrap();
    current.try_inherit_runtime_from(&mut previous).unwrap();
    current.render(&mut actual[3..]).unwrap();
    let expected_frame = |index: usize, new_depth: bool| {
        let positive = index % 4 < 2;
        let gain = if host_output {
            let depth = if new_depth { 12_000 } else { 6_000 };
            let millidb = base_trim + if positive { depth } else { -depth };
            0.5 * HostGain::from_millidb(millidb).unwrap().linear()
        } else if !positive {
            0.0
        } else if new_depth {
            1.0
        } else {
            0.5
        };
        pcm[index].map(|sample| sample * gain)
    };
    assert_eq!(
        actual,
        std::array::from_fn(|index| expected_frame(index, index >= 3))
    );

    let mut console = SessionPlayback::new_with_device_resources(first, &resources).unwrap();
    console
        .apply(SessionPlaybackCommand::LaunchClip {
            clip: session,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    console.apply(SessionPlaybackCommand::Play).unwrap();
    console.render(&mut actual[..1]).unwrap();
    console.render(&mut actual[1..]).unwrap();
    assert_eq!(
        actual,
        std::array::from_fn(|index| expected_frame(index, false))
    );
    assert_eq!(console.device_resource_leases().count(), 1);

    let offline_sources = ControlSamplerSources::prepare_on_control(
        &store,
        &stable,
        20_000_000,
        8 * pcm.len() as u64,
        &cancel,
    )
    .unwrap();
    let offline = Arc::new(
        PreparedRevision::prepare_control_sampler_export(
            &stable,
            &BTreeMap::new(),
            table,
            &crate::audio_transform::AudioTransformPreparation::default(),
            &offline_sources,
        )
        .unwrap(),
    );
    let mut offline =
        SessionPlayback::new_control_sampler_export(offline, &offline_sources).unwrap();
    offline.apply(SessionPlaybackCommand::Play).unwrap();
    offline
        .render_control_sampler_export(&mut actual, &offline_sources)
        .unwrap();
    assert_eq!(
        actual,
        std::array::from_fn(|index| expected_frame(index, true))
    );
}

#[test]
fn repitch_requirement_owner_is_counted_in_native_admission() {
    use crate::audio_transform::StreamedRepitchRequirement;
    use hex_project::{WarpMode, default_audio_warp};

    let mut editor = Editor::new(Project::new(16_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "clip".into(),
            path: "clip.wav".into(),
            sample_rate: 16_000,
            frames: 8_000,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    let warp = default_audio_warp(
        editor.project().clip(clip).unwrap(),
        editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(warp),
        }))
        .unwrap();
    let raw = crate::StreamedSourceMetadata::new(
        crate::StreamSourceKey::new(1, asset),
        16_000,
        16_000,
        8_000,
        8_000,
        hex_project::IDENTITY_CONVERSION,
        [1; 32],
    )
    .unwrap();
    let requirement = StreamedRepitchRequirement::new(
        &raw,
        editor.project().clip(clip).unwrap().audio_edit().unwrap(),
        editor.project().tempo_map(),
        &AtomicBool::new(false),
    )
    .unwrap();
    let requirements =
        crate::audio_transform::StreamedRepitchRequirements::new(vec![requirement.clone()])
            .unwrap();
    let registered = [DeviceResourceAdmission::default().with_repitch_requirements(&requirements)];
    let phase = DeviceResourcePhase {
        stores: &[],
        registered: &registered,
        selections: &[],
        outbound: &[],
        legacy: &[],
        checked_runtime_bytes: 0,
        construction_bytes: 0,
    };
    let empty = DeviceResourcePhase {
        registered: &[],
        ..phase
    };
    let baseline = inspect_device_resource_union(&empty, &empty, pcm_limits()).unwrap();
    let actual = inspect_device_resource_union(&phase, &phase, pcm_limits()).unwrap();
    let one = actual.retained.retained_bytes;
    let empty_bytes = baseline.retained.retained_bytes;
    let map_bytes = requirement.retained_bytes().unwrap();
    assert!(one > empty_bytes + map_bytes);

    // Repeating the same actual owner does not create another allocation.
    let repeated = [
        DeviceResourceAdmission::default().with_repitch_requirements(&requirements),
        DeviceResourceAdmission::default().with_repitch_requirements(&requirements),
    ];
    let repeated_phase = DeviceResourcePhase {
        registered: &repeated,
        ..empty
    };
    assert_eq!(
        inspect_device_resource_union(&repeated_phase, &repeated_phase, pcm_limits())
            .unwrap()
            .retained
            .retained_bytes,
        one
    );

    // A second vector has its own backing, but its cloned handle shares the map.
    let shared = requirements.clone();
    let shared_views = [
        DeviceResourceAdmission::default().with_repitch_requirements(&requirements),
        DeviceResourceAdmission::default().with_repitch_requirements(&shared),
    ];
    let shared_phase = DeviceResourcePhase {
        registered: &shared_views,
        ..empty
    };
    let shared_bytes = inspect_device_resource_union(&shared_phase, &shared_phase, pcm_limits())
        .unwrap()
        .retained
        .retained_bytes;
    assert_eq!(shared_bytes, one + (one - empty_bytes - map_bytes));

    // Equal geometry rebuilt as another map is a separate actual owner.
    let separate_requirement = StreamedRepitchRequirement::new(
        &raw,
        editor.project().clip(clip).unwrap().audio_edit().unwrap(),
        editor.project().tempo_map(),
        &AtomicBool::new(false),
    )
    .unwrap();
    let separate_map_bytes = separate_requirement.retained_bytes().unwrap();
    let separate =
        crate::audio_transform::StreamedRepitchRequirements::new(vec![separate_requirement])
            .unwrap();
    let separate_views = [
        DeviceResourceAdmission::default().with_repitch_requirements(&requirements),
        DeviceResourceAdmission::default().with_repitch_requirements(&separate),
    ];
    let separate_phase = DeviceResourcePhase {
        registered: &separate_views,
        ..empty
    };
    assert_eq!(
        inspect_device_resource_union(&separate_phase, &separate_phase, pcm_limits())
            .unwrap()
            .retained
            .retained_bytes,
        shared_bytes + separate_map_bytes
    );

    let mut too_small = pcm_limits();
    too_small.max_retained_bytes = one - 1;
    assert!(inspect_device_resource_union(&phase, &phase, too_small).is_err());
    let construction = DeviceResourcePhase {
        construction_bytes: 128,
        ..phase
    };
    // Identical owner borrows must still account for construction growth,
    // including when the retained allowance exceeds the peak allowance.
    let shared = inspect_device_resource_union(&construction, &construction, pcm_limits()).unwrap();
    let equivalent = DeviceResourcePhase { ..construction };
    let separate = inspect_device_resource_union(&construction, &equivalent, pcm_limits()).unwrap();
    assert_eq!(shared.retained, separate.retained);
    assert_eq!(shared.construction, separate.construction);
    assert_eq!(shared.construction_frames, separate.construction_frames);
    let peak_limit = AudioStorageLedgerReservation {
        max_construction_peak_bytes: shared.construction.construction_peak_bytes - 1,
        ..pcm_limits()
    };
    assert!(inspect_device_resource_union(&construction, &construction, peak_limit).is_err());
    let peak = inspect_device_resource_union(&phase, &construction, pcm_limits())
        .unwrap()
        .construction
        .construction_peak_bytes;
    let mut insufficient_peak = pcm_limits();
    insufficient_peak.max_construction_peak_bytes = peak - 1;
    assert!(inspect_device_resource_union(&phase, &construction, insufficient_peak).is_err());
}
