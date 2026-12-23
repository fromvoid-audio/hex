//! Fast non-SDK unit tests for `candidate_custody::eligible::native_sources`.
use super::*;

fn root() -> Custody {
    super::super::tests::configured(64 * 1024 * 1024)
}

fn source_reservation() -> NativeSourceDataReservation {
    NativeSourceDataReservation {
        max_retained_data_bytes: 4 * 1024 * 1024,
        max_construction_peak_data_bytes: 24 * 1024 * 1024,
    }
}

#[test]
fn native_preparation_cells_require_finite_pool_reservations() {
    let small = super::super::tests::configured(1024);
    assert!(
        small
            .configure_native_sources(1, source_reservation())
            .is_err()
    );
    assert!(!lock(&small.bank).sources.occupied());
    let root = root();
    assert!(
        root.configure_native_sources(0, source_reservation())
            .is_err()
    );
    assert!(
        root.configure_native_sources(MAX_SOURCES + 1, source_reservation())
            .is_err()
    );
    let before = root.actual_control_backing_bytes().unwrap();
    root.configure_native_sources(2, source_reservation())
        .unwrap();
    let expected = 2 * (std::mem::size_of::<Slot>() + std::mem::size_of::<Execution>());
    assert_eq!(root.actual_control_backing_bytes(), Some(before + expected));
    let usage = root.usage().unwrap();
    assert_eq!(
        usage.retained_data_reservation,
        before + expected + 2 * source_reservation().max_retained_data_bytes
    );
    assert_eq!(
        usage.construction_peak_data_reservation,
        before + expected + 2 * source_reservation().max_construction_peak_data_bytes
    );
    assert!(
        root.configure_native_sources(2, source_reservation())
            .is_err()
    );
    assert!(root.complete());
}

#[test]
fn native_pool_refuses_invalid_and_overflowing_allowances_without_installing_cells() {
    let root = root();
    let before = root.usage();
    for limits in [
        NativeSourceDataReservation {
            max_retained_data_bytes: 0,
            ..source_reservation()
        },
        NativeSourceDataReservation {
            max_construction_peak_data_bytes: 1,
            ..source_reservation()
        },
        NativeSourceDataReservation {
            max_retained_data_bytes: usize::MAX,
            max_construction_peak_data_bytes: usize::MAX,
        },
        NativeSourceDataReservation {
            max_construction_peak_data_bytes: usize::MAX,
            ..source_reservation()
        },
    ] {
        assert!(root.configure_native_sources(2, limits).is_err());
        assert!(lock(&root.bank).sources.slots.is_empty());
        assert_eq!(root.usage(), before);
    }
}

#[test]
fn vacant_native_pool_peak_reservation_blocks_unrelated_domain_admission() {
    let baseline = root();
    let admitted = baseline
        .register_domain(super::super::tests::pair())
        .ok()
        .expect("unreserved baseline must admit the same stream constructor");
    assert!(baseline.retire_domain(admitted));
    for _ in 0..4 {
        baseline.advance_on_control(false);
    }
    assert!(baseline.recover_domain(admitted).is_some());
    let root = root();
    let metadata = root.actual_control_backing_bytes().unwrap();
    let cells = std::mem::size_of::<Slot>() + std::mem::size_of::<Execution>();
    let limits = NativeSourceDataReservation {
        max_construction_peak_data_bytes: 64 * 1024 * 1024 - metadata - cells - 1,
        ..source_reservation()
    };
    root.configure_native_sources(1, limits).unwrap();
    let held = root.usage();
    let domain = super::super::tests::pair();
    let refusal = root.register_domain(domain).unwrap_err();
    let original = refusal.domain.0.catalog_lease().unwrap();
    assert!(refusal.domain.1.matches_catalog(&original));
    drop(original);
    assert!(
        refusal
            .domain
            .0
            .shutdown(refusal.domain.1)
            .unwrap()
            .accounting_complete
    );
    assert_eq!(root.usage(), held);
    assert_eq!(root.usage().unwrap().occupied_domains, 0);
}

#[test]
fn native_source_controls_refuse_the_retiring_original_root() {
    let outer = CandidateRoot::new(2).unwrap();
    outer
        .configure_domains(AudioCandidateDomainReservation {
            max_retained_data_bytes: 64 * 1024 * 1024,
            max_construction_peak_data_bytes: 64 * 1024 * 1024,
        })
        .unwrap();
    outer.announce_retirement();
    assert!(
        outer
            .configure_native_source_preparation(1, source_reservation())
            .is_err(),
        "retiring Root must not create a new native source pool"
    );
    assert!(
        outer
            .with_native_effect_definition::<()>(&[], |_| panic!("retiring Root must not compile"))
            .is_err()
    );
}

#[test]
fn native_pool_reserves_handles_before_allocating_and_keeps_them_while_vacant() {
    let per_source = resources::PoolResources::new(1).unwrap();
    assert_eq!(per_source.per_source.shared_groups, 12);
    assert_eq!(per_source.per_source.shared_handle_bound, 35);
    assert_eq!(
        per_source.per_source.source.inventory_node_lifetime_bound,
        4
    );
    assert_eq!(per_source.per_source.source.ipc_handle_bound, 6);
    assert_eq!(per_source.per_source.source.native_child_lifetime_bound, 1);
    // One audio worker, plus the live CLAP helper's stderr drain.
    assert_eq!(per_source.per_source.joining_thread_lifetime_bound, 2);
    for fits in [false, true] {
        let outer = CandidateRoot::new(2).unwrap();
        let root = &outer.0.eligible;
        // Same closed publication bank, but no native output carriers: this
        // fixture tests capacity admission, never native publication authority.
        root.configure_publications(
            outer.root_id(),
            AudioCandidatePublicationReservation {
                runtime_slots: 2,
                archive_slots: 2,
                member_rows: 64,
                transfer_rows: 64,
                receipt_rows: 2,
                data_rows: 4096,
                handle_rows: 2 * 5 + 28 + 2 * per_source.shared_handles - usize::from(!fits),
                max_retained_data_bytes: 64 * 1024 * 1024,
                max_construction_peak_data_bytes: 64 * 1024 * 1024,
            },
            std::mem::size_of::<Inner>(),
        )
        .unwrap();
        let mut result = None;
        let configure = || {
            result = Some(root.configure_native_sources(2, source_reservation()));
        };
        #[cfg(feature = "allocation-probe")]
        {
            let measured = allocation_counter::measure(configure);
            if !fits {
                assert_eq!((measured.count_total, measured.count_current), (0, 0));
                assert_eq!((measured.bytes_total, measured.bytes_current), (0, 0));
            }
        }
        #[cfg(not(feature = "allocation-probe"))]
        {
            let mut configure = configure;
            configure();
        }
        let result = result.unwrap();
        if fits {
            result.unwrap();
            let bank = lock(&root.bank);
            assert_eq!(
                bank.sources.reserved_shared_handles(),
                2 * per_source.shared_handles
            );
            assert_eq!(publication::remaining_handle_reservation(&bank), Some(0));
            assert!(!bank.sources.occupied());
        } else {
            assert_eq!(
                result,
                Err(crate::prepared::NativeControlError::failed(
                    "native preparation resource reservation exceeded"
                ))
            );
            assert!(lock(&root.bank).sources.slots.is_empty());
            assert!(root.work.try_lock().unwrap().sources.cells.is_empty());
        }
        assert!(root.complete());
    }
}

#[test]
fn endpoint_return_reservation_orders_decisions_without_delaying_return_requests() {
    let signal = EndpointSignal::new();
    let mut fence = signal.reserve().unwrap();
    assert!(signal.reserve().is_none());
    std::thread::scope(|scope| {
        scope.spawn(|| signal.request_return()).join().unwrap();
    });
    assert!(!fence.is_live());
    assert!(!fence.try_order_before_return());
    drop(fence);
    assert!(signal.load(Ordering::Acquire));
    assert!(signal.reserve().is_none());

    let signal = EndpointSignal::new();
    let mut fence = signal.reserve().unwrap();
    assert!(fence.try_order_before_return());
    assert!(!fence.try_order_before_return());
    signal.request_return();
    assert!(!fence.is_live());
    drop(fence);
    assert!(signal.load(Ordering::Acquire));
    assert!(signal.reserve().is_none());
}

#[test]
fn retired_native_source_cells_respect_custody_and_reclaim_across_repeated_cycles() {
    let outer = CandidateRoot::new(2).unwrap();
    let root = &outer.0.eligible;
    let capacity = 4;
    let per_source = resources::PoolResources::new(1).unwrap();
    root.configure_publications(
        outer.root_id(),
        AudioCandidatePublicationReservation {
            runtime_slots: 2,
            archive_slots: 2,
            member_rows: 64,
            transfer_rows: 64,
            receipt_rows: 2,
            data_rows: 4096,
            handle_rows: 2 * 5 + 28 + capacity * per_source.shared_handles,
            max_retained_data_bytes: 256 * 1024 * 1024,
            max_construction_peak_data_bytes: 256 * 1024 * 1024,
        },
        std::mem::size_of::<Inner>(),
    )
    .unwrap();
    outer
        .configure_native_source_preparation(capacity, source_reservation())
        .unwrap();
    assert!(outer.has_vacant_native_source_slots(capacity));
    assert!(!outer.has_vacant_native_source_slots(capacity + 1));

    // Simulate 3x pool capacity sequential add -> retire -> hold -> release ->
    // recover cycles to prove Root cells never leak and always enforce active
    // tail/endpoint/retiring-edit custody before returning a cell to Vacant.
    for cycle in 1..=(capacity * 3) {
        let device_id = cycle as u64;
        let identity =
            ProcessorInstanceIdentity::new(hex_engine::ProcessorChainOwner::Main, device_id)
                .unwrap();
        let signal = Arc::new(EndpointSignal::new());
        signal.runtime_required.store(true, Ordering::Release);
        let (slot_index, binding) = {
            let mut bank = lock(&root.bank);
            let index = bank
                .sources
                .slots
                .iter()
                .position(|slot| slot.phase == Phase::Vacant)
                .expect("vacant cell must be available after prior reclamation");
            let epoch = bank.sources.next_epoch;
            bank.sources.next_epoch += 1;
            let binding = Binding {
                root: bank.root,
                instance: device_id,
                graph: cycle as u64,
                epoch,
            };
            let slot = &mut bank.sources.slots[index];
            slot.binding = Some(binding);
            slot.identity = Some(identity);
            slot.phase = Phase::Reserved;
            slot.endpoint_loaned = true;
            slot.endpoint_return = Some(Arc::clone(&signal));
            slot.retiring_edit_reserved = true;
            root.retiring_edit_alive[index].store(true, Ordering::Release);
            (index, binding)
        };
        assert!(!outer.has_vacant_native_source_slots(capacity));
        assert!(outer.has_vacant_native_source_slots(capacity - 1));

        // Retirement signals the slot, but runtime_required (active tail) keeps
        // endpoint return deferred and prevents premature recovery.
        assert!(outer.retire_native_source_preparation(binding));
        assert!(!signal.load(Ordering::Acquire));
        assert!(outer.recover_native_source_preparation(binding).is_none());

        // Ending runtime_required lets Root's control pump request endpoint
        // return, while endpoint_loaned and retiring_edit_reserved still hold
        // custody and block recovery.
        signal.runtime_required.store(false, Ordering::Release);
        root.advance_on_control(false);
        assert!(signal.load(Ordering::Acquire));
        assert!(outer.recover_native_source_preparation(binding).is_none());

        // Once the callback returns the endpoint and the retiring-edit lease
        // finishes, disposal reaches Complete and recovery vacates the cell.
        {
            let mut work = root.work.try_lock().unwrap();
            let mut bank = lock(&root.bank);
            let slot = &mut bank.sources.slots[slot_index];
            slot.endpoint_loaned = false;
            slot.retiring_edit_reserved = false;
            root.retiring_edit_alive[slot_index].store(false, Ordering::Release);
            slot.phase = Phase::Complete;
            work.sources.cells[slot_index].disposal = Some(PreparationDisposal::NoInstance);
        }
        let returned = outer
            .recover_native_source_preparation(binding)
            .expect("completed retired cell must recover");
        assert_eq!(returned.binding, binding);
        assert!(outer.recover_native_source_preparation(binding).is_none());
        assert!(outer.has_vacant_native_source_slots(capacity));
    }

    assert!(!lock(&root.bank).sources.occupied());
    assert!(root.complete());
}

#[test]
fn retire_displaced_instrument_on_control_marks_only_accepted_referenced_instruments() {
    use hex_lattice::foreign::PreparedForeignProcessor;

    let mut bank = Bank::default();
    bank.slots.resize_with(3, Slot::vacant);
    let instrument_binding = Binding {
        root: 1,
        instance: 10,
        graph: 1,
        epoch: 1,
    };
    let effect_binding = Binding {
        root: 1,
        instance: 11,
        graph: 1,
        epoch: 2,
    };
    let unreferenced_binding = Binding {
        root: 1,
        instance: 12,
        graph: 1,
        epoch: 3,
    };
    let identity = |instance| {
        ProcessorInstanceIdentity::new(hex_engine::ProcessorChainOwner::Track(1), instance).unwrap()
    };
    let slot = &mut bank.slots[0];
    slot.binding = Some(instrument_binding);
    slot.identity = Some(identity(instrument_binding.instance));
    slot.phase = Phase::Accepted;
    slot.processor = Some(
        PreparedForeignProcessor::new(256, 0, 512)
            .unwrap()
            .with_binding(instrument_binding)
            .unwrap()
            .with_instrument_profile(),
    );
    let slot = &mut bank.slots[1];
    slot.binding = Some(effect_binding);
    slot.identity = Some(identity(effect_binding.instance));
    slot.phase = Phase::Accepted;
    slot.processor = Some(
        PreparedForeignProcessor::new(256, 0, 512)
            .unwrap()
            .with_binding(effect_binding)
            .unwrap(),
    );
    let slot = &mut bank.slots[2];
    slot.binding = Some(unreferenced_binding);
    slot.identity = Some(identity(unreferenced_binding.instance));
    slot.phase = Phase::Accepted;
    slot.processor = Some(
        PreparedForeignProcessor::new(256, 0, 512)
            .unwrap()
            .with_binding(unreferenced_binding)
            .unwrap()
            .with_instrument_profile(),
    );

    let mut refs = References::default();
    refs.insert(0).unwrap();
    refs.insert(1).unwrap();

    // Unreferenced or non-instrument slots are ignored.
    bank.retire_displaced_instrument_on_control(effect_binding, &refs);
    bank.retire_displaced_instrument_on_control(unreferenced_binding, &refs);
    assert!(!bank.slots[1].retiring && !bank.slots[1].release_instrument_gates);
    assert!(!bank.slots[2].retiring && !bank.slots[2].release_instrument_gates);

    // Accepted referenced instrument slot is marked for gate release and retirement.
    bank.retire_displaced_instrument_on_control(instrument_binding, &refs);
    assert!(bank.slots[0].retiring);
    assert!(bank.slots[0].release_instrument_gates);
}

#[test]
fn canonical_state_override_validates_restore_identity_and_accounts_bytes() {
    use super::custody::validate_canonical_state_input;
    use crate::plugin_effects::NativeEffectStorage;
    use crate::plugin_worker::NativeWorkerStorage;

    let identity = hex_plugin_state::Identity {
        class: hex_plugin_state::ClassId::new([7; 16]).unwrap(),
        binary: hex_plugin_state::BinaryIdentity {
            executable_sha256: [1; 32],
            info_sha256: [2; 32],
        },
    };
    let other_identity = hex_plugin_state::Identity {
        class: hex_plugin_state::ClassId::new([8; 16]).unwrap(),
        ..identity
    };
    let canonical = hex_plugin_state::encode(hex_plugin_state::State {
        identity,
        component: Some(b"canonical"),
        controller: None,
    })
    .unwrap();
    let wrong_class = hex_plugin_state::encode(hex_plugin_state::State {
        identity: other_identity,
        component: Some(b"other"),
        controller: None,
    })
    .unwrap();

    // No override requires zero extra payload bytes.
    assert_eq!(
        validate_canonical_state_input(None, false, identity).unwrap(),
        0
    );
    // An override without a live restore payload is refused.
    assert_eq!(
        validate_canonical_state_input(Some(&canonical), false, identity)
            .unwrap_err()
            .to_string(),
        "native canonical state requires a restore state"
    );
    // An override for a different VST3 class/binary identity is refused.
    assert!(validate_canonical_state_input(Some(&wrong_class), true, identity).is_err());
    // A matching asset-free canonical override succeeds and reports its exact byte size.
    assert_eq!(
        validate_canonical_state_input(Some(&canonical), true, identity).unwrap(),
        canonical.payload().len()
    );

    // NativeEffectStorage accounts for distinct canonical payload bytes and guards overflow.
    let worker = NativeWorkerStorage {
        data_bytes: 100,
        shared_groups: 2,
        shared_handle_bound: 2,
        ipc_handle_bound: 2,
        native_child_lifetime_bound: 1,
        joining_thread_lifetime_bound: 1,
    };
    let aliased = NativeEffectStorage {
        worker,
        dry_data_bytes: 16,
        source_metadata_data_bytes: 32,
        canonical_state_data_bytes: 0,
        state_alias_handles: 1,
    };
    assert_eq!(aliased.data_bytes(), Some(148));
    let distinct = NativeEffectStorage {
        canonical_state_data_bytes: canonical.payload().len(),
        ..aliased
    };
    assert_eq!(distinct.data_bytes(), Some(148 + canonical.payload().len()));
    let overflow = NativeEffectStorage {
        canonical_state_data_bytes: usize::MAX,
        ..aliased
    };
    assert_eq!(overflow.data_bytes(), None);
}

#[test]
#[ignore = "requires installed stereo CLAP effect and live helper"]
fn installed_clap_root() {
    use hex_plugin_host::clap::{InstalledClapSource, inspect_clap_bundle};
    use std::path::PathBuf;
    let path = PathBuf::from(std::env::var_os("HEX_TEST_CLAP_BUNDLE").unwrap());
    let helper =
        PathBuf::from(std::env::var_os("HEX_TEST_CLAP_TOOLS").unwrap()).join("hex-clap-live");
    let id = std::env::var("HEX_TEST_CLAP_ID").unwrap();
    let bundle = inspect_clap_bundle(&path).unwrap();
    let source = || InstalledClapSource {
        helper: &helper,
        bundle: &bundle,
        plugin_id: &id,
    };
    let identity =
        ProcessorInstanceIdentity::new(hex_lattice::ProcessorChainOwner::Track(1), 2).unwrap();
    let limits = crate::plugin_effects::Hosting::source_data_reservation().unwrap();
    let root = super::super::tests::configured(limits.max_construction_peak_data_bytes * 2);
    root.configure_native_sources(1, limits).unwrap();
    let (binding, state) = root
        .prepare_clap_source(identity, 1, source(), 48000, 128, None)
        .unwrap();
    assert!(
        root.prepare_clap_source(identity, 2, source(), 48000, 128, None)
            .is_err()
    );
    assert_eq!(binding.instance, 2);
    assert_eq!(state.type_id(), hex_plugin_state::clap::TYPE_ID);
    let endpoint = root.loan_native_endpoint(binding).unwrap();
    assert!(root.loan_native_endpoint(binding).is_err());
    root.with_native_effect_definition(&[binding], |d| {
        d.with_candidate_effects(|_| Ok(()))
            .map_err(|e| e.to_string())
    })
    .unwrap();
    {
        let work = lock(&root.work);
        let bank = lock(&root.bank);
        let inventory = bank.sources.inventory(&work.sources, None).unwrap();
        assert_eq!(
            (inventory.workers, inventory.children, inventory.ipc),
            (2, 1, 3)
        );
    }
    assert!(root.quiesce_native_source(binding, 2).is_err());
    assert!(root.ingest_native_endpoint(endpoint).is_ok());
    let advance = || root.advance_native_sources(&mut lock(&root.work).sources, false);
    advance();
    let previous = binding;
    let binding = root.quiesce_native_source(previous, 2).unwrap();
    assert!(binding.epoch > previous.epoch);
    assert!(root.loan_native_endpoint(previous).is_err());
    let endpoint = root.loan_native_endpoint(binding).unwrap();
    assert!(root.retire_native_source(binding));
    advance();
    assert!(matches!(
        root.native_source_progress(binding),
        Some(NativeSourcePreparationProgress::Retiring)
    ));
    assert!(root.ingest_native_endpoint(endpoint).is_ok());
    advance();
    assert!(matches!(
        root.native_source_progress(binding),
        Some(NativeSourcePreparationProgress::Complete)
    ));
    let report = root.recover_native_source(binding).unwrap();
    assert!(matches!(report.disposal,PreparationDisposal::Reaped(r) if r.status.success()));
    assert!(root.native_source_progress(binding).is_none());
    let canonical = hex_plugin_state::clap::encode(hex_plugin_state::clap::ClapState {
        identity: source().identity().unwrap(),
        state: Some(b"stale project bytes"),
    })
    .unwrap();
    let (fresh, restored) = root
        .prepare_clap_source(
            identity,
            2,
            source(),
            48000,
            128,
            Some(crate::plugin_effects::ClapRestore {
                canonical: &canonical,
                live: Some(&state),
            }),
        )
        .unwrap();
    assert!(
        restored.processing_eq(&canonical),
        "live capture must retain project identity"
    );
    assert_ne!(fresh.epoch, binding.epoch);
    assert!(!root.retire_native_source(binding));
    assert!(root.retire_native_source(fresh));
    advance();
    assert!(root.recover_native_source(fresh).is_some());
    assert!(root.complete());
}
