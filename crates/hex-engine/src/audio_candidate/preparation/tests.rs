//! Boundary tests for `AudioCandidatePreparation` and `AudioCandidateEffects`.

use super::super::*;
use super::{AudioCandidateEffects, AudioCandidatePreparation};
use hex_project::Project;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn reservation() -> crate::AudioStorageReservation {
    crate::AudioStorageReservation {
        allocation_items: 256,
        handle_obligations: 4096,
        max_prepared_data_bytes: 64 * 1024 * 1024,
        max_construction_data_bytes: 64 * 1024 * 1024,
        caller_retained_bytes: 0,
        caller_construction_bytes: 0,
    }
}

fn collected() -> Option<(Project, AudioCandidatePreparation)> {
    if !crate::audio_storage_constructor_layout_supported() {
        return None;
    }
    let project = crate::audio_preparation::candidate_test_project();
    let asset = project.assets().next().unwrap().id();
    let audio = crate::Audio::new(48000, vec![[0.25; 2]; 8]).unwrap();
    let original = audio.frames().as_ptr();
    let mut cell = AudioCandidatePreparation::try_new_on_control(1, reservation()).unwrap();
    cell.copy_resident_source_on_control(asset, &audio).unwrap();
    let crate::audio_only_inputs::SourceKind::Resident(copy) = &cell.sources[0].1.kind else {
        panic!("resident");
    };
    assert_ne!(copy.frames().as_ptr(), original);
    assert_eq!(copy.frames(), audio.frames());
    Some((project, cell))
}

#[test]
fn repitch_collection_matches_raw_and_preserves_owners_through_bank_transfer() {
    if !crate::audio_storage_constructor_layout_supported() {
        return;
    }
    let project = crate::audio_preparation::candidate_test_project();
    let asset = project.assets().next().unwrap();
    let raw = crate::StreamedSourceMetadata::new(
        crate::StreamSourceKey::new(11, asset.id()),
        asset.source_sample_rate(),
        project.sample_rate(),
        asset.source_frames(),
        asset.playback_frames(),
        asset.conversion_version(),
        [7; 32],
    )
    .unwrap();
    let frames = raw.playback_frames();
    let map = hex_warp::TimeMap::new(
        vec![hex_warp::MapSegment {
            output_start: 0,
            output_end: frames * 2,
            source_start_q32: 0,
            source_end_q32: i128::from(frames) << 32,
        }],
        (frames * 2) as usize,
    )
    .unwrap();
    let repitch = raw.with_repitch(&map, hex_warp::Resampler::V2).unwrap();
    let other = crate::StreamedSourceMetadata::new(
        raw.key(),
        raw.source_rate(),
        raw.project_rate(),
        raw.source_frames(),
        raw.playback_frames(),
        raw.conversion_version(),
        [8; 32],
    )
    .unwrap()
    .with_repitch(&map, hex_warp::Resampler::V2)
    .unwrap();
    let mut cell = AudioCandidatePreparation::try_new_on_control(3, reservation()).unwrap();
    assert_eq!(
        cell.add_repitch_streamed_source_on_control(repitch.clone()),
        Err(AudioStorageError::SourceMismatch)
    );
    assert_eq!(
        cell.add_streamed_source_on_control(repitch.clone()),
        Err(AudioStorageError::SourceMismatch)
    );
    assert_eq!(
        cell.add_pitched_streamed_source_on_control(repitch.clone()),
        Err(AudioStorageError::SourceMismatch)
    );
    cell.add_streamed_source_on_control(raw.clone()).unwrap();
    let handle = cell.sources[0].1.handle;
    assert_eq!(
        cell.add_repitch_streamed_source_on_control(other),
        Err(AudioStorageError::SourceMismatch)
    );
    assert_eq!(cell.sources[0].1.handle, handle);
    cell.add_repitch_streamed_source_on_control(repitch.clone())
        .unwrap();
    let handles: Vec<_> = cell.sources.iter().map(|(_, owner)| owner.handle).collect();
    assert_eq!(
        cell.add_repitch_streamed_source_on_control(repitch.clone()),
        Err(AudioStorageError::DuplicateAsset)
    );
    assert_eq!(
        cell.sources
            .iter()
            .map(|(_, owner)| owner.handle)
            .collect::<Vec<_>>(),
        handles
    );
    let context = crate::AudioSourceContext {
        project_generation: 2,
        editor_revision: 8,
    };
    assert_eq!(
        cell.prepare_on_control(&project, 0, context),
        Err(AudioStorageError::SourceMismatch)
    );
    let bank = cell.bank.as_ref().unwrap();
    assert!(bank.pitched_source_token(repitch.key()).is_err());
    let token = bank.repitch_source_token(repitch.key()).unwrap();
    assert_eq!(
        bank.source_view(&token).unwrap().streamed_metadata(),
        Some(&repitch)
    );
    assert_eq!(
        bank.source_view(&bank.source_token(asset.id()).unwrap())
            .unwrap()
            .streamed_metadata(),
        Some(&raw)
    );
    cell.prepare_on_control(&project, 11, context).unwrap();
    cell.cleanup_on_control().unwrap();
}

#[test]
fn pitched_stream_collection_refuses_invalid_sources_and_transfers_bank() {
    if !crate::audio_storage_constructor_layout_supported() {
        return;
    }
    let project = crate::audio_preparation::candidate_test_project();
    let asset = project.assets().next().unwrap();
    let raw = crate::StreamedSourceMetadata::new(
        crate::StreamSourceKey::new(11, asset.id()),
        asset.source_sample_rate(),
        project.sample_rate(),
        asset.source_frames(),
        asset.playback_frames(),
        asset.conversion_version(),
        [7; 32],
    )
    .unwrap();
    let up = raw
        .with_plain_pitch(700, hex_project::WarpResampler::V2)
        .unwrap();
    let down = raw
        .with_plain_pitch(-300, hex_project::WarpResampler::V2)
        .unwrap();
    let mut cell = AudioCandidatePreparation::try_new_on_control(3, reservation()).unwrap();
    assert_eq!(
        cell.add_pitched_streamed_source_on_control(up.clone()),
        Err(AudioStorageError::SourceMismatch)
    );
    assert_eq!(
        cell.add_streamed_source_on_control(up.clone()),
        Err(AudioStorageError::SourceMismatch)
    );
    cell.add_streamed_source_on_control(raw.clone()).unwrap();
    let foreign = crate::StreamedSourceMetadata::new(
        raw.key(),
        raw.source_rate(),
        raw.project_rate(),
        raw.source_frames(),
        raw.playback_frames(),
        raw.conversion_version(),
        [8; 32],
    )
    .unwrap()
    .with_plain_pitch(700, hex_project::WarpResampler::V2)
    .unwrap();
    assert_eq!(
        cell.add_pitched_streamed_source_on_control(foreign),
        Err(AudioStorageError::SourceMismatch)
    );
    cell.add_pitched_streamed_source_on_control(up.clone())
        .unwrap();
    assert_eq!(
        cell.add_pitched_streamed_source_on_control(up.clone()),
        Err(AudioStorageError::DuplicateAsset)
    );
    cell.add_pitched_streamed_source_on_control(down.clone())
        .unwrap();
    let handles: Vec<_> = cell.sources.iter().map(|(_, s)| s.handle).collect();
    assert_eq!(
        cell.add_pitched_streamed_source_on_control(up.clone()),
        Err(AudioStorageError::Capacity)
    );
    assert_eq!(
        cell.sources
            .iter()
            .map(|(_, s)| s.handle)
            .collect::<Vec<_>>(),
        handles
    );
    let context = crate::AudioSourceContext {
        project_generation: 2,
        editor_revision: 8,
    };
    assert_eq!(
        cell.prepare_on_control(&project, 0, context),
        Err(AudioStorageError::SourceMismatch)
    );
    let bank = cell.bank.as_ref().unwrap();
    for metadata in [&up, &down] {
        let token = bank.pitched_source_token(metadata.key()).unwrap();
        assert_eq!(
            bank.source_view(&token).unwrap().streamed_metadata(),
            Some(metadata)
        );
    }
    cell.prepare_on_control(&project, 11, context).unwrap();
    cell.cleanup_on_control().unwrap();
}

#[test]
fn armed_native_state_box_is_quoted_and_observed_once_in_closed_custody() {
    use hex_lattice_contract::{DeviceAutomationTarget, NativeDeviceMetadata};
    use hex_project::{Command, Created, Editor};
    let mut editor = Editor::new(crate::audio_preparation::candidate_test_project(), 8).unwrap();
    let track = editor.project().tracks()[0].id();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_devices::utility::UTILITY_DEFINITION
                .default_state()
                .unwrap(),
        }))
        .unwrap()
    else {
        panic!("native device fixture")
    };
    let project = editor.project();
    let asset = project.assets().next().unwrap().id();
    let input = crate::native_parameter_input_target(
        project,
        device,
        DeviceAutomationTarget::HostInputGain,
    )
    .unwrap();
    let registry = hex_devices::native_registry().unwrap();
    let effects = AudioCandidateEffects::new(&registry);
    let context = crate::AudioSourceContext {
        project_generation: 2,
        editor_revision: 8,
    };
    let prepare = |armed| {
        let quote = if armed {
            effects
                .quote_with_native_parameter_input(project, 1, input)
                .unwrap()
        } else {
            effects.quote(project, 1).unwrap()
        };
        let limits = quote.storage_reservation(65536).unwrap();
        let mut cell = AudioCandidatePreparation::try_new_on_control(1, limits).unwrap();
        cell.copy_resident_source_on_control(
            asset,
            &crate::Audio::new(48000, vec![[0.25; 2]; 8]).unwrap(),
        )
        .unwrap();
        if armed {
            effects
                .prepare_with_native_parameter_input(&mut cell, project, 11, context, None, input)
                .unwrap();
        } else {
            effects
                .prepare(&mut cell, project, 11, context, None)
                .unwrap();
        }
        let summary = cell
            .owner_on_control()
            .unwrap()
            .seal_constructor_on_control(crate::AudioStorageLedgerReservation {
                data_rows: quote.data_rows,
                handle_rows: quote.handle_rows,
                root_rows: 1,
                max_retained_bytes: limits.max_prepared_data_bytes,
                max_construction_peak_bytes: limits.max_construction_data_bytes,
            })
            .unwrap();
        assert!(summary.data.data_allocations <= quote.data_rows);
        assert!(summary.data.retained_bytes <= limits.max_prepared_data_bytes);
        cell.cleanup_on_control().unwrap();
        (quote, summary)
    };
    // Host arming adds no provider/curve vector: its sole new DATA backing
    // is the control-created runtime state and the corresponding ledger row.
    let (plain_quote, plain) = prepare(false);
    let (armed_quote, armed) = prepare(true);
    let bytes = crate::SessionPlayback::native_parameter_input_state_bytes();
    assert_eq!(armed_quote.data_rows, plain_quote.data_rows + 1);
    assert_eq!(
        armed_quote.metadata_data_bytes,
        plain_quote.metadata_data_bytes + bytes
    );
    assert_eq!(armed.data.data_allocations, plain.data.data_allocations + 1);
    assert_eq!(armed.data.data_bytes, plain.data.data_bytes + bytes);
}

#[test]
fn persistent_collection_refusal_retry_and_original_owner_cleanup_are_control_side() {
    let Some((project, mut cell)) = collected() else {
        return;
    };
    let pointer = cell.sources.as_ptr();
    let capacity = cell.sources.capacity();
    let context = crate::AudioSourceContext {
        project_generation: 2,
        editor_revision: 8,
    };
    assert_eq!(
        cell.prepare_on_control(&project, 0, context),
        Err(AudioStorageError::SourceMismatch)
    );
    assert_eq!(
        (
            cell.bank.as_ref().unwrap().sources.as_ptr(),
            cell.bank.as_ref().unwrap().sources.capacity()
        ),
        (pointer, capacity)
    );
    cell.prepare_on_control(&project, 11, context).unwrap();
    assert!(cell.bank.is_none() && cell.custody.is_none() && cell.token.is_none());
    let observed = Arc::new(std::sync::Mutex::new(None));
    let result = observed.clone();
    let owner = cell.owner.as_mut().unwrap();
    let runtime = owner.inner.runtime.as_deref().unwrap() as *const RuntimeOwner as usize;
    owner.inner.runtime.as_mut().unwrap().probe =
        Some(RuntimeDropProbe(Some(Box::new(move || {
            *result.lock().unwrap() = Some((runtime, std::thread::current().id()));
        }))));
    let caller = std::thread::current().id();
    let cell = std::thread::spawn(move || {
        cell.cleanup_on_control().unwrap();
        cell.cleanup_on_control().unwrap();
        cell
    })
    .join()
    .unwrap();
    let (_, cleanup_thread) = observed.lock().unwrap().unwrap();
    assert_ne!(cleanup_thread, caller);
    assert_eq!(*observed.lock().unwrap(), Some((runtime, cleanup_thread)));
    assert!(
        cell.complete && cell.owner.is_none() && cell.custody.is_none() && cell.draft.is_none()
    );
    assert_eq!(cell.sources.capacity(), 0);
    assert!(!cell.failed_incomplete());
}

#[test]
fn collection_and_completed_owner_cancel_clean_but_failed_runtime_is_retained_once() {
    let Some((_, mut partial)) = collected() else {
        return;
    };
    partial.cleanup_on_control().unwrap();
    assert!(partial.complete && partial.custody.is_none() && partial.draft.is_none());
    let Some((project, mut cell)) = collected() else {
        return;
    };
    cell.prepare_on_control(
        &project,
        11,
        crate::AudioSourceContext {
            project_generation: 0,
            editor_revision: 0,
        },
    )
    .unwrap();
    struct Payload(Arc<AtomicUsize>);
    impl Drop for Payload {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let payload = drops.clone();
    cell.owner
        .as_mut()
        .unwrap()
        .inner
        .runtime
        .as_mut()
        .unwrap()
        .probe = Some(RuntimeDropProbe(Some(Box::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        std::panic::panic_any(Payload(payload));
    }))));
    assert!(cell.cleanup_on_control().is_err());
    assert!(cell.owner.is_some() && cell.draft.is_some() && cell.failed_incomplete());
    assert_eq!(
        (calls.load(Ordering::SeqCst), drops.load(Ordering::SeqCst)),
        (1, 0)
    );
    assert!(cell.cleanup_on_control().is_err());
    assert_eq!(
        (calls.load(Ordering::SeqCst), drops.load(Ordering::SeqCst)),
        (1, 0)
    );
    drop(cell); // Explicit fixture teardown; failed production cells stay rooted.
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn original_leaf_copy_keeps_original_rate_and_rebinds_catalog_to_actual_new_bank() {
    use crate::native_device_resources::{
        DeviceResourceCatalog, OriginalResourceSource, ResourceCatalogReservation,
    };
    use hex_lattice_contract::{DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot};
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(16000).unwrap(), 8).unwrap();
    let hex_project::Created::Asset(asset) = editor
        .execute(hex_project::Command::from(
            hex_project::DeviceCommand::ImportDeviceAsset {
                path: "original.wav".into(),
                sample_rate: 8000,
                frames: 4,
            },
        ))
        .unwrap()
    else {
        panic!("asset")
    };
    let input_limits = crate::AudioStorageReservation {
        allocation_items: 16,
        handle_obligations: 8,
        max_prepared_data_bytes: 1_000_000,
        max_construction_data_bytes: 2_000_000,
        caller_retained_bytes: 0,
        caller_construction_bytes: 0,
    };
    let pcm = vec![[0.125, -0.25], [0.5, 0.0], [-0.125, 0.25], [0.0, 0.0]];
    let original = OwnedAudioInputs::try_new(
        vec![(
            asset,
            crate::OwnedAudioSource::try_resident(8000, pcm)
                .ok()
                .unwrap(),
        )],
        input_limits,
    )
    .ok()
    .unwrap();
    let original_token = original.source_token(asset).unwrap();
    let leaf = original.source_view(&original_token).unwrap();
    let original_pointer = leaf.resident_frames().unwrap().as_ptr();
    let mut cell = AudioCandidatePreparation::try_new_on_control(1, input_limits).unwrap();
    cell.copy_original_source_on_control(asset, leaf).unwrap();
    OwnedAudioInputs::try_new_in_place(&mut cell.sources, input_limits, &mut cell.bank).unwrap();
    let copied = cell.bank.as_ref().unwrap();
    let view = copied
        .source_view(&copied.source_token(asset).unwrap())
        .unwrap();
    assert_eq!(view.sample_rate(), 8000);
    assert_eq!(view.resident_frames().unwrap().len(), 4);
    assert_ne!(view.resident_frames().unwrap().as_ptr(), original_pointer);
    assert_eq!(
        view.resident_frames().unwrap(),
        original
            .source_view(&original_token)
            .unwrap()
            .resident_frames()
            .unwrap()
    );
    let catalog = DeviceResourceCatalog::prepare_inputs_on_control(
        copied,
        &[OriginalResourceSource {
            asset,
            sample_rate: 8000,
            frames: 4,
        }],
        ResourceCatalogReservation {
            metadata_bytes: 65536,
            hash_frames: 4,
        },
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    let state = hex_devices::sampler::state::SamplerState::for_source_frames(4)
        .unwrap()
        .to_native()
        .unwrap()
        .with_asset_references(vec![DeviceAssetReference {
            slot: DeviceAssetSlot::new(1).unwrap(),
            asset: DeviceAssetKey::new(asset.value()).unwrap(),
        }])
        .unwrap();
    let scope = catalog.prepare_scope_on_control(&state, 65536).unwrap();
    assert!(catalog.resources_from_inputs(&original, &scope).is_err());
    let resources = catalog.resources_from_inputs(copied, &scope).unwrap();
    let observed = hex_lattice::DeviceResources::get(&resources, 0).unwrap();
    assert_eq!(observed.sample_rate, 8000);
    assert_eq!(observed.pcm.frame(0), Some([0.125, -0.25]));
}
