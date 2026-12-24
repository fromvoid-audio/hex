//! Control-side pruning preserves the worker's unfinished version and newer graphs.
use super::*;

const BINDING: ForeignProcessorBinding = ForeignProcessorBinding {
    root: 1,
    instance: 2,
    graph: 3,
    epoch: 4,
};

struct Value(f64);
impl ForeignAutomationProgram for Value {
    fn render_quantum(
        &self,
        _: &[Option<u64>],
        _: &[u16],
        output: &mut [ForeignParameterPoint],
    ) -> Result<usize, DeviceContractError> {
        output[0] = ForeignParameterPoint {
            id: 0,
            frame: 0,
            normalized: self.0,
        };
        Ok(1)
    }
}

fn key(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}
fn program(value: u64) -> PreparedForeignAutomation {
    PreparedForeignAutomation::new(BINDING, key(value), Value(value as f64 / 1000.0), 0).unwrap()
}
fn assert_value(program: &PreparedForeignAutomation, revision: u64) {
    let mut points = [ForeignParameterPoint::default(); 1];
    assert_eq!(
        program
            .borrow()
            .render_revision(key(revision), &[Some(0)], &[], &mut points),
        Ok(1)
    );
    assert_eq!(points[0].normalized, revision as f64 / 1000.0);
}

#[test]
fn selected_history_preserves_old_quantum_and_immediate_predecessor_across_many_edits() {
    let mut previous = program(1);
    let initial = previous.clone();
    let bytes = previous.storage_bytes();
    for revision in 2..=64 {
        let original = previous.clone();
        let mut next = program(revision);
        next.retain_selected_on_control(&previous, &[key(1)])
            .unwrap();
        assert!(previous.shares_storage_with(&original));
        assert!(next.shares_current_program_history_with(&previous));
        assert!(next.shares_current_program_history_with(&initial));
        assert_value(&next, 1);
        assert_value(&next, revision - 1);
        assert_value(&next, revision);
        assert!(next.storage_owners().count() <= 3);
        assert_eq!(next.storage_bytes(), next.storage_owners().count() * bytes);
        if revision > 3 {
            assert!(!next.borrow().contains_revision(key(revision - 2)));
        }
        previous = next;
    }
}

#[test]
fn selective_history_refuses_unknown_source_alias_and_capacity_without_mutation() {
    let mut previous = program(1);
    for revision in 2..=9 {
        let mut next = program(revision);
        next.retain_previous_on_control(&previous).unwrap();
        previous = next;
    }
    let mut cases = vec![(program(10), vec![key(10)]), (program(9), vec![key(1)])];
    let mut wrong_source = program(10);
    wrong_source.binding.epoch += 1;
    cases.push((wrong_source, vec![key(1)]));
    let mut conflict = program(10);
    conflict.retain_previous_on_control(&program(1)).unwrap();
    cases.push((conflict, vec![key(1)]));
    cases.push((program(10), (1..=8).map(key).collect()));
    for (mut candidate, required) in cases {
        let original = candidate.clone();
        assert!(
            candidate
                .retain_selected_on_control(&previous, &required)
                .is_err()
        );
        assert!(candidate.shares_storage_with(&original));
        assert_eq!(candidate.storage_bytes(), original.storage_bytes());
    }
    assert_value(&previous, 1);
    assert_value(&previous, 9);
}

#[test]
fn selective_history_keeps_only_requested_keys_and_predecessor() {
    let mut previous = program(1);
    for revision in 2..=9 {
        let mut next = program(revision);
        next.retain_previous_on_control(&previous).unwrap();
        previous = next;
    }
    let original = previous.clone();
    let mut candidate = program(10);
    candidate.retain_previous_on_control(&program(2)).unwrap();
    candidate
        .retain_selected_on_control(&previous, &[key(1), key(5)])
        .unwrap();
    for revision in [1, 5, 9, 10] {
        assert_value(&candidate, revision);
    }
    for revision in [2, 3, 4, 6, 7, 8] {
        assert!(!candidate.borrow().contains_revision(key(revision)));
    }
    assert_eq!(candidate.storage_owners().count(), 4);
    assert!(previous.shares_storage_with(&original));

    let mut successor = program(11);
    successor
        .retain_selected_on_control(&candidate, &[])
        .unwrap();
    assert_value(&successor, 10);
    assert_eq!(successor.storage_owners().count(), 2);
    assert!(!successor.borrow().contains_revision(key(1)));
}

#[test]
fn received_frontier_advances_without_losing_unfinished_or_newer_versions() {
    let mut previous = program(1);
    let bytes = previous.storage_bytes();
    for revision in 2u64..=64 {
        // Model receipt lagging behind two prepared revisions. Numeric gaps
        // from unused source reservations do not alter the frontier rule.
        let received = revision.saturating_sub(3).max(1);
        let original = previous.clone();
        let mut next = program(revision);
        next.retain_received_on_control(&previous, key(received))
            .unwrap();
        assert!(previous.shares_storage_with(&original));
        let count = usize::try_from(revision - received + 1).unwrap();
        assert_eq!(next.storage_owners().count(), count);
        assert_eq!(next.storage_bytes(), count * bytes);
        for retained in received..=revision {
            assert_value(&next, retained);
        }
        if received > 1 {
            assert!(!next.borrow().contains_revision(key(received - 1)));
            assert_value(&original, received - 1);
        }
        previous = next;
    }
    let mut skipped = program(100);
    skipped
        .retain_received_on_control(&previous, key(64))
        .unwrap();
    assert_eq!(skipped.storage_owners().count(), 2);
    assert_value(&skipped, 64);
    assert_value(&skipped, 100);
}

#[test]
fn no_progress_or_invalid_frontier_refuses_without_changing_candidate() {
    let mut previous = program(1);
    for revision in 2..=9 {
        let mut next = program(revision);
        next.retain_previous_on_control(&previous).unwrap();
        previous = next;
    }
    for (revision, received, other_source) in [
        (10, 1, false),  // All eight historical slots remain required.
        (10, 10, false), // Queued/current compiler keys are not receipt evidence.
        (9, 9, false),   // A reused key cannot identify different contents.
        (8, 8, false),   // Source revisions cannot move backwards.
        (10, 9, true),
    ] {
        let mut candidate = program(revision);
        if other_source {
            candidate.binding.epoch += 1;
        }
        let original = candidate.clone();
        assert!(
            candidate
                .retain_received_on_control(&previous, key(received))
                .is_err()
        );
        assert!(candidate.shares_storage_with(&original));
        assert_eq!(candidate.storage_bytes(), original.storage_bytes());
        assert_value(&candidate, revision);
    }
    let mut next = program(10);
    next.retain_received_on_control(&previous, key(2)).unwrap();
    assert_eq!(next.storage_owners().count(), 9);
    assert_value(&next, 2);
    assert_value(&previous, 1);
}

#[test]
fn pruning_existing_candidate_is_atomic_and_keeps_allocation_keys_exact() {
    let mut old = program(1);
    for revision in 2..=8 {
        let mut next = program(revision);
        next.retain_previous_on_control(&old).unwrap();
        old = next;
    }
    let mut candidate = program(20);
    candidate.retain_previous_on_control(&old).unwrap();
    let mut previous = program(17);
    for revision in 18..=19 {
        let mut next = program(revision);
        next.retain_previous_on_control(&previous).unwrap();
        previous = next;
    }
    candidate
        .retain_received_on_control(&previous, key(17))
        .unwrap();
    assert_eq!(candidate.storage_owners().count(), 4);
    assert_eq!(
        candidate.storage_bytes(),
        candidate.storage_owners().map(|(_, bytes)| bytes).sum()
    );
    assert_eq!(old.storage_owners().count(), 8);
    assert_value(&old, 1);
    assert_value(&candidate, 17);
    let mut conflicting = program(21);
    conflicting
        .retain_previous_on_control(&program(17))
        .unwrap();
    let original = conflicting.clone();
    assert!(
        conflicting
            .retain_received_on_control(&previous, key(17))
            .is_err()
    );
    assert!(conflicting.shares_storage_with(&original));
    // A nonmonotonic history assembled through the generic API is not a
    // source-issued chain and cannot justify dropping older programs.
    let mut malformed = program(5);
    malformed.retain_previous_on_control(&program(6)).unwrap();
    let mut next = program(7);
    assert!(next.retain_received_on_control(&malformed, key(5)).is_err());
    assert_eq!(next.storage_owners().count(), 1);
}

#[test]
fn chain_matching_recognizes_exact_retained_programs_without_relaxing_source_or_state() {
    for owner in [
        ProcessorChainOwner::Track(1),
        ProcessorChainOwner::Return(2),
        ProcessorChainOwner::Main,
    ] {
        let old_program = program(1);
        let mut current = program(2);
        current.retain_previous_on_control(&old_program).unwrap();
        let make = |program| {
            let mut entry = declaration(owner, false);
            entry.definition = Some(PreparedProcessorFactory::Foreign(
                PreparedForeignProcessor::new(8, 3, 16)
                    .unwrap()
                    .with_binding(BINDING)
                    .unwrap(),
            ));
            entry.automation = crate::PreparedParameterAutomation::for_foreign(program);
            entry
        };
        let old_entry = make(old_program.clone());
        let new_entry = make(current.clone());
        let previous = NativeRuntimeChain::new_prepared(vec![old_entry]).unwrap();
        let candidate = NativeRuntimeChain::new_prepared(vec![new_entry.clone()]).unwrap();
        assert!(candidate.configuration_matches_range(&previous, 0..1));
        assert!(previous.configuration_matches_range(&candidate, 0..1));
        assert!(candidate.can_inherit_from(&previous));
        for fault in 0..7 {
            let mut entry = new_entry.clone();
            match fault {
                0 => entry.automation = crate::PreparedParameterAutomation::for_foreign(program(2)),
                1 => {
                    let mut wrong_owner = program(3);
                    wrong_owner.retain_previous_on_control(&program(1)).unwrap();
                    entry.automation = crate::PreparedParameterAutomation::for_foreign(wrong_owner);
                }
                2 => {
                    entry.definition = Some(PreparedProcessorFactory::Foreign(
                        PreparedForeignProcessor::new(8, 3, 16)
                            .unwrap()
                            .with_binding(ForeignProcessorBinding {
                                epoch: 5,
                                ..BINDING
                            })
                            .unwrap(),
                    ))
                }
                3 => {
                    entry.definition = Some(PreparedProcessorFactory::Foreign(
                        PreparedForeignProcessor::new(16, 3, 16)
                            .unwrap()
                            .with_binding(BINDING)
                            .unwrap(),
                    ))
                }
                4 => {
                    entry.configuration =
                        Some(Arc::new(NativeDeviceState::new(TYPE, 1, vec![9]).unwrap()))
                }
                5 => entry
                    .automation
                    .prepare_external_host(
                        hex_lattice_contract::DeviceAutomationTarget::HostInputGain,
                    )
                    .unwrap(),
                _ => entry.device_id += 1,
            }
            let prepared = NativeRuntimeChain::new_prepared(vec![entry]);
            if fault == 2 {
                assert!(matches!(
                    prepared,
                    Err(DeviceContractError::ForeignProcessingUnavailable)
                ));
                continue;
            }
            if fault == 5 {
                assert!(matches!(
                    prepared,
                    Err(DeviceContractError::UnsupportedProcessingClass)
                ));
                continue;
            }
            let refused = prepared.unwrap();
            assert!(
                !refused.configuration_matches_range(&previous, 0..1),
                "fault {fault}"
            );
            assert!(
                !previous.configuration_matches_range(&refused, 0..1),
                "fault {fault}"
            );
        }
    }
}

#[test]
fn authored_effect_continuation_requires_exact_forward_program_and_state_owners() {
    use crate::{ForeignConfigurationContinuation, ProcessorInstanceIdentity};

    for owner in [
        ProcessorChainOwner::Track(1),
        ProcessorChainOwner::Return(2),
        ProcessorChainOwner::Main,
    ] {
        let identity = ProcessorInstanceIdentity::new(owner, BINDING.instance).unwrap();
        let before = state();
        let after = Arc::new(
            NativeDeviceState::new(TYPE, 1, vec![4, 5, 6])
                .unwrap()
                .with_host_metadata_from(&before)
                .unwrap(),
        );
        let proof =
            ForeignConfigurationContinuation::new(identity, BINDING, &before, &after).unwrap();
        let make = |state, program| {
            let mut entry = declaration(owner, false);
            entry.device_id = BINDING.instance;
            entry.configuration = Some(state);
            entry.definition = Some(PreparedProcessorFactory::Foreign(
                PreparedForeignProcessor::new(8, 3, 16)
                    .unwrap()
                    .with_binding(BINDING)
                    .unwrap(),
            ));
            entry.automation = crate::PreparedParameterAutomation::for_foreign(program);
            NativeRuntimeChain::new_prepared(vec![entry]).unwrap()
        };
        let old_program = program(2);
        let mut next_program = program(3);
        next_program
            .retain_previous_on_control(&old_program)
            .unwrap();
        let old = make(Arc::clone(&before), old_program.clone());
        let continued = make(Arc::clone(&after), next_program);
        assert!(!old.configuration_matches_range(&continued, 0..1));
        assert!(old.configuration_matches_range_with_foreign_continuation(
            &continued,
            0..1,
            &proof
        ));

        let mut wrong_program = program(3);
        wrong_program
            .retain_previous_on_control(&program(2))
            .unwrap();
        let refused = make(Arc::clone(&after), wrong_program);
        assert!(!old.configuration_matches_range_with_foreign_continuation(&refused, 0..1, &proof));
        let mut donor_program = program(2);
        let backwards = program(1);
        donor_program
            .retain_previous_on_control(&backwards)
            .unwrap();
        let donor = make(Arc::clone(&before), donor_program);
        let refused = make(Arc::clone(&after), backwards);
        assert!(
            !donor.configuration_matches_range_with_foreign_continuation(&refused, 0..1, &proof)
        );
    }
}

#[test]
fn delayed_effect_programs_resolve_by_exact_clock_and_reserve_the_joined_queue() {
    struct Bounded(usize);
    impl ForeignAutomationProgram for Bounded {
        fn quantum_point_budget(&self) -> Option<usize> {
            Some(self.0)
        }
        fn render_quantum(
            &self,
            _: &[Option<u64>],
            _: &[u16],
            _: &mut [ForeignParameterPoint],
        ) -> Result<usize, DeviceContractError> {
            Ok(0)
        }
    }
    let compile = |revision, clock, points| {
        let mut prepared =
            PreparedForeignAutomation::new(BINDING, key(revision), Bounded(points), 0).unwrap();
        prepared.bind_effect_clock_on_control(key(clock), revision > 1);
        prepared
    };
    let opening = compile(1, 1, 52);
    let mut replacement = compile(2, 1, 38);
    replacement.retain_previous_on_control(&opening).unwrap();
    let mut next = compile(3, 2, 70);
    next.retain_previous_on_control(&replacement).unwrap();
    assert!(next.effect_clock_splice_fits());
    assert!(next.covers_effect_clock_range(key(1), key(2)));
    let old = next.borrow_for_effect_clock(Some(key(1))).unwrap();
    assert_eq!(old.revision, key(2));
    assert_eq!(old.authored_clock_epoch, Some(key(1)));
    assert!(old.retains_program_from(opening.borrow(), key(1)));
    let current = next.borrow_for_effect_clock(Some(key(2))).unwrap();
    assert_eq!(current.revision, key(3));
    assert_eq!(current.authored_clock_epoch, Some(key(2)));
    assert!(next.borrow_for_effect_clock(Some(key(3))).is_err());

    // The first two clocks reserve max(52, 38) + 70 points.
    let third = hex_lattice_contract::MAX_FOREIGN_PARAMETER_POINTS - 122 + 1;
    let mut too_dense = compile(4, 3, third);
    too_dense.retain_previous_on_control(&next).unwrap();
    assert!(!too_dense.effect_clock_splice_fits());
    // A received program on the later clock proves both earlier versions
    // have cleared this particular effect's delayed input and worker queue.
    let mut drained = compile(4, 3, third);
    drained.retain_received_on_control(&next, key(3)).unwrap();
    assert!(drained.effect_clock_splice_fits());
    assert!(drained.covers_effect_clock_range(key(2), key(3)));
    assert!(!drained.covers_effect_clock_range(key(1), key(3)));
    assert!(drained.borrow_for_effect_clock(Some(key(1))).is_err());
}
