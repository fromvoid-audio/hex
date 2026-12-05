//! Unit tests for candidate runtime preparation custody.
use super::*;
fn root() -> CandidateRoot {
    let root = CandidateRoot::new(2).unwrap();
    root.0
        .eligible
        .configure_publications(
            root.root_id(),
            AudioCandidatePublicationReservation {
                runtime_slots: 2,
                archive_slots: 2,
                member_rows: 4096,
                transfer_rows: 4096,
                receipt_rows: 2,
                data_rows: 4096,
                handle_rows: 4096,
                max_retained_data_bytes: 64 * 1024 * 1024,
                max_construction_peak_data_bytes: 64 * 1024 * 1024,
            },
            std::mem::size_of::<Inner>(),
        )
        .unwrap();
    root
}
fn reservation() -> AudioCandidatePreparationReservation {
    AudioCandidatePreparationReservation {
        source_capacity: 1,
        member_rows: 1024,
        transfer_rows: 1024,
        handle_rows: 512,
        storage: hex_engine::AudioStorageReservation {
            allocation_items: 256,
            handle_obligations: 512,
            max_prepared_data_bytes: 16 * 1024 * 1024,
            max_construction_data_bytes: 16 * 1024 * 1024,
            caller_retained_bytes: 0,
            caller_construction_bytes: 0,
        },
    }
}
fn project() -> (
    hex_project::Project,
    hex_project::AssetId,
    hex_engine::Audio,
) {
    use hex_project::{Command, Created, Editor, Project};
    let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "audio".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::default_instrument_state().expect("fixture instrument state"),
            },
        ))
        .unwrap()
    else {
        panic!("track");
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::RemoveInstrument { track },
        ))
        .unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "audio.wav".into(),
            sample_rate: 48000,
            frames: 8,
        }))
        .unwrap()
    else {
        panic!("asset");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track,
            asset,
            start: 0,
            duration: 8,
            source_offset: 0,
            source_length: 8,
            looping: false,
        }))
        .unwrap();
    (
        editor.project().clone(),
        asset,
        hex_engine::Audio::new(48000, vec![[0.25; 2]; 8]).unwrap(),
    )
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn native_pool_allowances_are_not_available_to_runtime_preparation() {
    let baseline = root();
    let base = &baseline.0.eligible;
    let token = base
        .reserve_runtime_preparation(reservation(), Vec::new())
        .unwrap_or_else(|refusal| panic!("baseline preparation: {}", refusal.reason));
    assert!(base.cancel_runtime_preparation(token));
    for _ in 0..4 {
        base.advance_on_control(false);
    }

    let original = root();
    let custody = &original.0.eligible;
    custody
        .configure_native_sources(
            1,
            crate::NativeSourceDataReservation {
                max_retained_data_bytes: 4 * 1024 * 1024,
                max_construction_peak_data_bytes: 48 * 1024 * 1024,
            },
        )
        .unwrap();
    let held = custody.usage();
    let refusal = custody
        .reserve_runtime_preparation(reservation(), Vec::new())
        .unwrap_err();
    assert_eq!(refusal.reason, "candidate preparation reservation exceeded");
    assert_eq!(custody.usage(), held);
    let bank = lock(&custody.bank);
    assert!(
        bank.publication
            .slots
            .iter()
            .all(|slot| slot.phase == Phase::Vacant)
    );
    assert!(bank.publication.archives.iter().all(|occupied| !occupied));
}
#[test]
fn reserved_slot_incarnation_survives_actual_preparation_close_and_normal_cleanup() {
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    let root = root();
    let custody = &root.0.eligible;
    let token = custody
        .reserve_runtime_preparation(reservation(), Vec::new())
        .ok()
        .unwrap();
    let held = lock(&custody.bank).publication.retained_bytes().unwrap();
    assert!(held >= reservation().storage.max_prepared_data_bytes);
    assert!(
        custody
            .reserve_runtime_preparation(reservation(), Vec::new())
            .is_err()
    );
    let (project, asset, audio) = project();
    assert!(
        custody
            .with_runtime_preparation(
                AudioCandidatePreparationToken {
                    incarnation: token.incarnation + 1,
                    ..token
                },
                |_| panic!("stale closure ran")
            )
            .is_err()
    );
    assert_eq!(
        custody
            .with_runtime_preparation(token, |cell| {
                cell.copy_resident_source_on_control(asset, &audio)?;
                cell.prepare_on_control(
                    &project,
                    11,
                    hex_engine::AudioSourceContext {
                        project_generation: 2,
                        editor_revision: 8,
                    },
                )?;
                custody.close(); // closure wins after constructing the actual owner
                Ok(())
            })
            .unwrap(),
        AudioCandidatePreparationProgress::Retiring
    );
    {
        let bank = lock(&custody.bank);
        assert_eq!(
            bank.publication.slots[token.slot].incarnation,
            token.incarnation
        );
        assert_eq!(bank.publication.slots[token.slot].phase, Phase::Reserved);
        assert_eq!(bank.publication.retained_bytes(), Some(held));
    }
    std::thread::scope(|scope| {
        scope
            .spawn(|| custody.advance_publications_on_control(&root, false))
            .join()
            .unwrap();
    });
    assert!(custody.complete());
    assert_eq!(lock(&custody.bank).publication.retained_bytes(), Some(0));
    assert!(lock(&custody.work).publication.preparations[token.slot].is_none());
    assert!(custody.with_runtime_preparation(token, |_| Ok(())).is_err());
}
#[test]
fn cancellation_and_pressure_preserve_slot_until_partial_sources_and_wrappers_are_destroyed() {
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    let root = root();
    let custody = &root.0.eligible;
    let mut excessive = reservation();
    excessive.storage.max_prepared_data_bytes = usize::MAX;
    excessive.storage.max_construction_data_bytes = usize::MAX;
    assert!(
        custody
            .reserve_runtime_preparation(excessive, Vec::new())
            .is_err()
    );
    assert_eq!(lock(&custody.bank).publication.occupied(), Some(0));
    let token = custody
        .reserve_runtime_preparation(reservation(), Vec::new())
        .ok()
        .unwrap();
    let (_, asset, audio) = project();
    assert_eq!(
        custody
            .with_runtime_preparation(token, |cell| cell
                .copy_resident_source_on_control(asset, &audio))
            .unwrap(),
        AudioCandidatePreparationProgress::Collecting
    );
    assert!(custody.cancel_runtime_preparation(token));
    assert_eq!(lock(&custody.bank).publication.occupied(), Some(1));
    assert_eq!(
        custody
            .with_runtime_preparation(token, |_| panic!("cancelled closure ran"))
            .unwrap(),
        AudioCandidatePreparationProgress::Retiring
    );
    custody.advance_publications_on_control(&root, false);
    assert_eq!(lock(&custody.bank).publication.occupied(), Some(0));
    let reused = custody
        .reserve_runtime_preparation(reservation(), Vec::new())
        .ok()
        .unwrap();
    assert_eq!(reused.slot, token.slot);
    assert!(reused.incarnation > token.incarnation);
    assert!(!custody.cancel_runtime_preparation(token));
    assert!(custody.cancel_runtime_preparation(reused));
    custody.advance_publications_on_control(&root, false);
    assert!(custody.complete());
}
#[test]
fn actual_preparation_refusal_remains_distinct_from_retiring_until_cleanup() {
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    let root = root();
    let custody = &root.0.eligible;
    let token = custody
        .reserve_runtime_preparation(reservation(), Vec::new())
        .ok()
        .unwrap();
    let (project, asset, audio) = project();
    let result = custody
        .with_runtime_preparation(token, |cell| {
            cell.copy_resident_source_on_control(asset, &audio)?;
            // An invalid source generation is a real constructor refusal, not
            // asynchronous Busy or a successful no-install publication.
            cell.prepare_on_control(
                &project,
                0,
                hex_engine::AudioSourceContext {
                    project_generation: 2,
                    editor_revision: 8,
                },
            )
        })
        .unwrap();
    assert_eq!(
        result,
        AudioCandidatePreparationProgress::Refused("candidate preparation refused")
    );
    assert!(lock(&custody.bank).publication.slots[token.slot].preparation_retiring);
    assert_eq!(
        custody
            .with_runtime_preparation(token, |_| panic!("refused preparation retried"))
            .unwrap(),
        result
    );
    assert_eq!(lock(&custody.bank).publication.occupied(), Some(1));
    custody.advance_publications_on_control(&root, false);
    assert!(custody.complete());
}
#[test]
fn graph_reservation_precedes_source_start_and_one_shot_binding_holds_pair_until_cleanup() {
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    let root = root();
    let custody = &root.0.eligible;
    let graph = custody
        .reserve_runtime_preparation(reservation(), Vec::new())
        .ok()
        .unwrap();
    let domain = custody
        .begin_preparation(
            hex_stream::StreamConfig::with_pool_pages(4),
            Vec::new(),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 2,
            },
        )
        .ok()
        .unwrap();
    let wanted = Vec::from([domain]);
    let ptr = wanted.as_ptr();
    let cap = wanted.capacity();
    // Wrong incarnation refuses before association/counter changes.
    let refused = custody
        .bind_runtime_preparation_domains(
            AudioCandidatePreparationToken {
                incarnation: graph.incarnation + 1,
                ..graph
            },
            wanted,
        )
        .err()
        .unwrap();
    assert_eq!(
        (refused.domains.as_ptr(), refused.domains.capacity()),
        (ptr, cap)
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let pages = loop {
        let (progress, pages) = custody.poll_preparation(domain).unwrap();
        if progress == AudioCandidateDomainPreparationProgress::Ready {
            break pages.unwrap();
        }
        assert!(pages.is_none());
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    };
    custody
        .bind_runtime_preparation_domains(graph, refused.domains)
        .ok()
        .unwrap();
    assert_eq!(lock(&custody.bank).domains[domain.slot].uses, 1);
    assert!(
        custody
            .bind_runtime_preparation_domains(graph, Vec::from([domain]))
            .is_err()
    );
    assert!(custody.retire_domain(domain));
    assert!(custody.ingest_pages(pages).is_ok());
    custody.advance_on_control(false);
    assert_eq!(
        lock(&custody.bank).domains[domain.slot].phase,
        Phase::Accepted
    );
    assert!(custody.cancel_runtime_preparation(graph));
    custody.advance_publications_on_control(&root, false);
    assert_eq!(lock(&custody.bank).domains[domain.slot].uses, 0);
    let report = loop {
        custody.advance_on_control(false);
        if let Some(report) = custody.recover_domain(domain) {
            break report;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    };
    assert!(report.accounting_complete);
    assert!(custody.complete());
}
#[test]
fn partial_construction_unwind_keeps_actual_cell_charge_and_first_payload_without_retry() {
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    use std::sync::atomic::AtomicUsize;
    struct Payload(Arc<AtomicUsize>);
    impl Drop for Payload {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let root = root();
    let custody = &root.0.eligible;
    let token = custody
        .reserve_runtime_preparation(reservation(), Vec::new())
        .ok()
        .unwrap();
    let (_, asset, audio) = project();
    let drops = Arc::new(AtomicUsize::new(0));
    let payload = drops.clone();
    assert!(matches!(
        custody
            .with_runtime_preparation(token, |cell| {
                cell.copy_resident_source_on_control(asset, &audio)?;
                std::panic::panic_any(Payload(payload));
            })
            .unwrap(),
        AudioCandidatePreparationProgress::Refused(_)
    ));
    let held = lock(&custody.bank).publication.retained_bytes().unwrap();
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    for _ in 0..2 {
        custody.advance_publications_on_control(&root, true);
    }
    assert_eq!(lock(&custody.bank).publication.retained_bytes(), Some(held));
    assert_eq!(
        lock(&custody.bank).publication.slots[token.slot].phase,
        Phase::Failed
    );
    assert!(
        lock(&custody.work).publication.preparations[token.slot]
            .as_ref()
            .unwrap()
            .cell
            .is_some()
    );
    assert!(
        custody
            .with_runtime_preparation(token, |_| panic!("failed closure retried"))
            .is_err()
    );
    assert_eq!(drops.load(Ordering::SeqCst), 0);
}
