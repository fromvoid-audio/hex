//! Real host resource-lease lifetime, zero-allocation callback probe, and
//! control-side reclamation test for the bounded wavetable source (#3481).
use super::*;
use hex_devices::wavetable::{
    PreparedWavetableSource, WavetableError, WavetableInterpolation, WavetableLimits,
    WavetableOscillatorSettings,
};
use hex_engine::native_device_resources::{
    ResidentDeviceAssets, ResourcePreparationError, control_drop_probe,
};
use hex_engine::{AudioStorageLedgerReservation, OwnedAudioSource};
use hex_lattice::BorrowedDeviceResources;
use hex_lattice_contract::DeviceAssetSlot;
use hex_project::{Command, Created, Editor, Project};
use std::f64::consts::TAU;
use std::sync::atomic::AtomicBool;

fn ledger() -> AudioStorageLedgerReservation {
    AudioStorageLedgerReservation {
        data_rows: 128,
        handle_rows: 32,
        root_rows: 16,
        max_retained_bytes: 8_000_000,
        max_construction_peak_bytes: 8_000_000,
    }
}

fn stereo_wavetable(frame_size: usize, harmonic_a: usize, harmonic_b: usize) -> Vec<[f32; 2]> {
    let mut pcm = Vec::with_capacity(frame_size * 2);
    for h in [harmonic_a, harmonic_b] {
        for i in 0..frame_size {
            let phase = TAU * (h as f64) * (i as f64) / (frame_size as f64);
            pcm.push([phase.sin() as f32, (phase + 0.5).sin() as f32]);
        }
    }
    pcm
}

#[test]
fn resident_wavetable_source_renders_with_zero_callback_allocations_and_control_reclamation() {
    let control_thread = std::thread::current().id();
    let (_observer, dropped) = control_drop_probe::observe(control_thread);
    let cancel = AtomicBool::new(false);
    let slot = DeviceAssetSlot::new(1).unwrap();
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Asset(asset_a) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::ImportDeviceAsset {
                path: "wavetable-a.wav".into(),
                sample_rate: 48_000,
                frames: 512,
            },
        ))
        .unwrap()
    else {
        panic!("asset a")
    };
    let Created::Asset(asset_b) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::ImportDeviceAsset {
                path: "wavetable-b.wav".into(),
                sample_rate: 48_000,
                frames: 512,
            },
        ))
        .unwrap()
    else {
        panic!("asset b")
    };

    let mut store = ResidentDeviceAssets::default();
    store
        .insert_on_control(
            (
                asset_a,
                OwnedAudioSource::try_resident(48_000, stereo_wavetable(256, 1, 3))
                    .ok()
                    .unwrap(),
            ),
            0,
            ledger(),
            4_096,
            &cancel,
            || Ok::<_, ResourcePreparationError>(()),
        )
        .unwrap();
    store
        .insert_on_control(
            (
                asset_b,
                OwnedAudioSource::try_resident(48_000, stereo_wavetable(256, 2, 5))
                    .ok()
                    .unwrap(),
            ),
            0,
            ledger(),
            4_096,
            &cancel,
            || Ok::<_, ResourcePreparationError>(()),
        )
        .unwrap();

    let view_a = store
        .resource_view(slot, asset_a)
        .expect("wavetable lease A");
    let prepared_a =
        PreparedWavetableSource::prepare_on_control(view_a, 256, WavetableLimits::DEFAULT).unwrap();
    let mut osc = prepared_a
        .oscillator(WavetableOscillatorSettings {
            output_sample_rate: 48_000,
            frequency_hz: 440.0,
            table_position: 0.25,
            initial_phase: 0.0,
            gain: 0.8,
            interpolation: WavetableInterpolation::CubicHermite,
        })
        .unwrap();

    let resources_a = BorrowedDeviceResources(std::slice::from_ref(&view_a));
    let mut out = [[0.0_f32; 2]; 128];

    // Measured callback scope: rendering + frequency & morph updates must perform
    // zero allocations and zero frees (both total and signed-net == 0).
    let info = measure(|| {
        osc.render_block(&resources_a, &mut out).unwrap();
        osc.set_table_position(0.75).unwrap();
        osc.set_frequency_hz(660.0).unwrap();
        osc.render_block(&resources_a, &mut out).unwrap();
    });
    assert_eq!(info.count_total, 0, "callback allocated: {info:?}");
    assert_eq!(info.bytes_total, 0, "callback allocated bytes: {info:?}");
    assert_eq!(info.count_current, 0, "callback net count: {info:?}");
    assert_eq!(info.bytes_current, 0, "callback net bytes: {info:?}");
    assert!(out.iter().flatten().all(|s| s.is_finite()));
    assert!(out.iter().flatten().any(|s| s.abs() > 0.05));

    // Presenting a different host asset (different content identity) at the same slot
    // refuses cleanly with exact silence and preserves the oscillator's phase.
    let view_b = store
        .resource_view(slot, asset_b)
        .expect("wavetable lease B");
    let resources_b = BorrowedDeviceResources(std::slice::from_ref(&view_b));
    let phase_before = osc.phase();
    let info_refusal = measure(|| {
        assert_eq!(
            osc.render_block(&resources_b, &mut out),
            Err(WavetableError::SourceUnavailable)
        );
    });
    assert_eq!(info_refusal.count_total, 0);
    assert_eq!(info_refusal.count_current, 0);
    assert!(out.iter().flatten().all(|&s| s == 0.0));
    assert_eq!(osc.phase(), phase_before);

    // No resident bank was dropped during callback rendering.
    assert!(dropped.try_recv().is_err());

    // Dropping the control-side store reclaims both resident banks on the control thread.
    drop(store);
    assert_eq!(dropped.try_recv().unwrap(), control_thread);
    assert_eq!(dropped.try_recv().unwrap(), control_thread);
}

#[test]
fn registered_wavetable_instrument_playback_zero_alloc_reclamation_and_storage_migration() {
    check_bound_render(false);
}

#[test]
fn smoothed_browser_sample_reopens_and_renders_without_callback_allocations() {
    check_bound_render(true);
}

fn check_bound_render(browser_sample: bool) {
    use hex_devices::wavetable::{WAVETABLE_TYPE_ID, WavetableState};
    use hex_engine::audio_transform::AudioTransformPreparation;
    use hex_engine::native_device_resources::PreparedDeviceResources;
    use hex_engine::{PreparedRevision, SessionPlayback, SessionPlaybackCommand};
    use hex_lattice_contract::{DeviceAssetKey, DeviceAssetReference};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let control_thread = std::thread::current().id();
    let (_observer, dropped) = control_drop_probe::observe(control_thread);
    let cancel = AtomicBool::new(false);

    // Reopen the current project before adding the leased source.
    let prior_project = Project::new(48_000).unwrap();
    assert_eq!(
        hex_storage::schema_version_for(&prior_project),
        hex_storage::CURRENT_SCHEMA_VERSION
    );
    let prior_bytes = hex_storage::encode(&prior_project).unwrap();
    let migrated_prior = hex_storage::decode(&prior_bytes).unwrap();

    let mut editor = Editor::new(migrated_prior, 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "wavetable".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let Created::Asset(asset) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::ImportDeviceAsset {
                path: "wt-inst.wav".into(),
                sample_rate: 48_000,
                frames: 512,
            },
        ))
        .unwrap()
    else {
        panic!("asset");
    };
    let slot = DeviceAssetSlot::new(1).unwrap();
    let state = WavetableState {
        source: hex_devices::wavetable::WavetableSource::Asset(slot),
        frame_size: 256,
        table_position: 0.5,
        gain: 0.9,
        attack_seconds: 0.0,
        release_seconds: 0.005,
        interpolation: WavetableInterpolation::CubicHermite,
        mix: Default::default(),
        voice_limit: 8,
    }
    .to_native_with_asset(DeviceAssetReference {
        slot,
        asset: DeviceAssetKey::new(asset.value()).unwrap(),
    })
    .unwrap();
    let state = if browser_sample {
        WavetableState::sample_template(&state, slot, 512).unwrap()
    } else {
        state
    };
    insert_playable_clip(&mut editor, track, &state);
    // 2. Save and reopen via hex-storage; verify exact type, payload, and asset reference.
    let saved_bytes = hex_storage::encode(editor.project()).unwrap();
    let reopened = hex_storage::decode(&saved_bytes).unwrap();
    let reopened_state = reopened.track(track).unwrap().instrument().unwrap().state();
    assert_eq!(reopened_state.type_id(), WAVETABLE_TYPE_ID);
    assert_eq!(reopened_state, &state);

    // 3. Admit resident wavetable asset and prepare ordinary SessionPlayback on control.
    let mut store = ResidentDeviceAssets::default();
    store
        .insert_on_control(
            (
                asset,
                OwnedAudioSource::try_resident(48_000, stereo_wavetable(256, 1, 3))
                    .ok()
                    .unwrap(),
            ),
            0,
            ledger(),
            4_096,
            &cancel,
            || Ok::<_, ResourcePreparationError>(()),
        )
        .unwrap();
    let resources =
        PreparedDeviceResources::prepare_on_control(&store, &reopened, 1_000_000, &cancel).unwrap();
    let scan_frames = resources.compiler_scan_work_on_control(&reopened).unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare_with_device_resources(
            &reopened,
            &BTreeMap::new(),
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(hex_devices::SineTable::new()),
                previous_session: None,
                transforms: &AudioTransformPreparation::default(),
                resources: &resources,
                max_scan_frames: scan_frames.max(1),
                cancel: &cancel,
            },
        )
        .unwrap(),
    );
    let mut playback = SessionPlayback::new_with_device_resources(revision, &resources).unwrap();
    let mut out = [[0.0_f32; 2]; 128];

    // 4. Measured callback Play + render + Stop + Seek + Play + render + Stop:
    //    strictly zero total & net allocs/bytes.
    let info = measure(|| {
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        playback.render(&mut out).unwrap();
        playback.apply(SessionPlaybackCommand::Stop).unwrap();
        playback.apply(SessionPlaybackCommand::Seek(0)).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        playback.render(&mut out).unwrap();
        playback.apply(SessionPlaybackCommand::Stop).unwrap();
    });
    assert_eq!(info.count_total, 0, "callback allocated: {info:?}");
    assert_eq!(info.bytes_total, 0, "callback bytes: {info:?}");
    assert_eq!(info.count_current, 0, "callback net count: {info:?}");
    assert_eq!(info.bytes_current, 0, "callback net bytes: {info:?}");
    assert!(out.iter().flatten().all(|s| s.is_finite()));
    assert!(out.iter().flatten().any(|s| s.abs() > 0.1));

    // 5. No resident bank dropped during callback; dropping on control reclaims strictly on control.
    assert!(dropped.try_recv().is_err());
    drop(playback);
    drop(resources);
    drop(store);
    assert_eq!(dropped.try_recv().unwrap(), control_thread);
}

fn insert_playable_clip(editor: &mut Editor, track: TrackId, state: &NativeDeviceState) {
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: state.clone(),
            },
        ))
        .unwrap();
    assert!(editor.undo());
    assert!(
        editor
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .is_none()
    );
    assert!(editor.redo());
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_raw(1_u64 << 32),
        }))
        .unwrap()
    else {
        panic!("clip");
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_raw(1_u64 << 30),
            pitch: 69,
            channel: 0,
            velocity: 127,
        }))
        .unwrap();
}

#[test]
fn factory_wavetable_reopens_and_renders_without_media_or_callback_allocations() {
    check_factory_render(
        hex_devices::wavetable::WAVETABLE_DEFINITION
            .default_state()
            .unwrap(),
    );
}

#[test]
fn stereo_wavetable_mix_reopens_and_renders_without_callback_allocations() {
    use hex_devices::wavetable::{
        A_AMOUNT, A_WARP, B_BANK, B_FINE, B_LEVEL, F1_DRIVE, F1_MODE, F2_MODE, ROUTING, SUB_LEVEL,
        WAVETABLE_DEFINITION as synth,
    };
    let mut state = synth.default_state().unwrap();
    for (id, choice) in [
        (A_WARP, 1),
        (hex_devices::wavetable::UNISON, 1),
        (hex_devices::wavetable::STACK_COUNT, 6),
        (hex_devices::wavetable::VOICE_MODE, 1),
        (hex_devices::wavetable::ROUTES[0][0], 4),
        (hex_devices::wavetable::ROUTES[0][1], 5),
        (B_BANK, 6),
        (F1_MODE, 1),
        (F2_MODE, 2),
        (ROUTING, 2),
    ] {
        state = synth
            .patch_parameter(
                &state,
                id,
                hex_lattice_contract::ParameterValue::Choice(choice),
            )
            .unwrap();
    }
    for (id, v) in [
        (A_AMOUNT, 0.3),
        (F1_DRIVE, 0.3),
        (hex_devices::wavetable::ROUTES[0][2], 0.5),
        (hex_devices::wavetable::SCAN_DEPTH, 0.8),
        (hex_devices::wavetable::FILTER_DEPTH, -0.75),
        (B_LEVEL, 0.65),
        (B_FINE, -11.),
        (SUB_LEVEL, 0.4),
    ] {
        state = synth
            .patch_parameter(&state, id, hex_lattice_contract::ParameterValue::Float(v))
            .unwrap();
    }
    check_factory_render(state);
}

fn check_factory_render(state: NativeDeviceState) {
    use hex_engine::SessionPlayback;
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "factory".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    insert_playable_clip(&mut editor, track, &state);
    let reopened = hex_storage::decode(&hex_storage::encode(editor.project()).unwrap()).unwrap();
    assert_eq!(
        reopened.track(track).unwrap().instrument().unwrap().state(),
        &state
    );
    let revision = PreparedRevision::prepare(
        &reopened,
        &BTreeMap::new(),
        Arc::new(SineTable::new()),
        None,
    )
    .unwrap();
    let mut playback = SessionPlayback::new(Arc::new(revision)).unwrap();
    let mut out = [[0.; 2]; 512];
    let info = measure(|| {
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        playback.render(&mut out).unwrap();
        playback.apply(SessionPlaybackCommand::Stop).unwrap();
    });
    assert_eq!(
        (
            info.count_total,
            info.count_current,
            info.bytes_total,
            info.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert!(out.iter().flatten().all(|v| v.is_finite()));
    assert!(out.iter().flatten().any(|v| v.abs() > 0.1));
}
