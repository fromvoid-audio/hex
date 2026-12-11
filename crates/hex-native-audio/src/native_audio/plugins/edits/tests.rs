use super::*;

#[test]
fn sequenced_candidate_reuse_allows_effects_and_stopped_enabled_unlaned_instruments() {
    // Effects retain existing sequenced continuation eligibility regardless of transport/lanes.
    assert!(allows_sequenced_candidate_reuse(
        false,
        false,
        Some(false),
        false
    ));
    assert!(allows_sequenced_candidate_reuse(
        false,
        true,
        Some(false),
        true
    ));
    // Stopped, enabled, unlaned instruments reuse their existing worker instead of cold spawning.
    assert!(allows_sequenced_candidate_reuse(
        true,
        false,
        Some(false),
        false
    ));
    // Playing, bypassed, missing, or authored-lane instruments remain excluded.
    assert!(!allows_sequenced_candidate_reuse(
        true,
        true,
        Some(false),
        false
    ));
    assert!(!allows_sequenced_candidate_reuse(
        true,
        false,
        Some(true),
        false
    ));
    assert!(!allows_sequenced_candidate_reuse(true, false, None, false));
    assert!(!allows_sequenced_candidate_reuse(
        true,
        false,
        Some(false),
        true
    ));
}

#[test]
fn approved_captured_state_reuse_keeps_unchanged_effects_and_blocks_changed_or_unaccepted() {
    // Unchanged accepted VST3 effect whose canonical state came from an
    // earlier sequenced capture must reuse its worker on unrelated edits.
    assert!(allows_approved_captured_state_reuse(
        false, true, false, true, true
    ));
    // Unaccepted staged source cannot reuse via unchanged-predecessor rule.
    assert!(!allows_approved_captured_state_reuse(
        false, true, false, true, false
    ));
    // Changed or reintroduced effect must not bypass sequenced/fresh guards.
    assert!(!allows_approved_captured_state_reuse(
        false, true, false, false, true
    ));
    // Existing instrument, non-edit compile, and restored canonical paths stay enabled.
    assert!(allows_approved_captured_state_reuse(
        true, true, false, false, false
    ));
    assert!(allows_approved_captured_state_reuse(
        false, false, false, false, false
    ));
    assert!(allows_approved_captured_state_reuse(
        false, true, true, false, false
    ));
}

#[test]
fn source_reuse_requires_the_same_dense_reservation_independently_of_sparse_coverage() {
    let class = [1; 16];
    let ordinary = AuthoredSelection::from_targets([(0, Some(class)), (7, Some(class))])
        .unwrap()
        .unwrap();
    let selected = AuthoredSelection::from_targets_and_dense([(7, Some(class))], Some((0, class)))
        .unwrap()
        .unwrap();
    let same_dense = AuthoredSelection::from_targets_and_dense([], Some((0, class)))
        .unwrap()
        .unwrap();
    let changed_dense = AuthoredSelection::from_targets_and_dense([], Some((7, class)))
        .unwrap()
        .unwrap();
    assert!(source_covers_selection(Some(&ordinary), None));
    assert!(!source_covers_selection(Some(&ordinary), Some(&same_dense)));
    assert!(!source_covers_selection(Some(&selected), None));
    assert!(source_covers_selection(Some(&selected), Some(&same_dense)));
    assert!(!source_covers_selection(
        Some(&selected),
        Some(&changed_dense)
    ));
}

#[test]
fn retains_instrument_worker_preserves_paused_live_override_commits_only_for_instruments() {
    // Paused live-override commit on an instrument retains its exact worker
    // instead of respawning the helper and flashing the VST editor window.
    assert!(retains_instrument_worker(true, false, false, true));
    // Playing and stopped-restore instrument paths stay retained.
    assert!(retains_instrument_worker(true, true, false, false));
    assert!(retains_instrument_worker(true, false, true, false));
    // Ordinary stopped instrument edits without a live-override commit do not retain.
    assert!(!retains_instrument_worker(true, false, false, false));
    // Effects never use instrument retention.
    assert!(!retains_instrument_worker(false, true, true, true));
}

#[test]
fn skips_predecessor_edit_source_forces_fresh_worker_on_upstream_topology_change_only() {
    // Removing or inserting an upstream device forces a fresh worker instead of
    // reusing the predecessor's binding on a shifted input clock.
    assert!(skips_predecessor_edit_source(
        false, true, false, false, false
    ));
    // Once the fresh worker is prepared for this edit context, a confirmed
    // retry reuses that exact worker rather than spawning a duplicate.
    assert!(!skips_predecessor_edit_source(
        false, true, false, false, true
    ));
    // Trailing, bypass-only, or unrelated edits keep the predecessor worker.
    assert!(!skips_predecessor_edit_source(
        false, false, false, false, false
    ));
    // Reintroduced and non-retained state changes still skip predecessors.
    assert!(skips_predecessor_edit_source(
        true, false, false, false, false
    ));
    assert!(skips_predecessor_edit_source(
        false, false, true, false, false
    ));
    assert!(!skips_predecessor_edit_source(
        false, false, true, true, false
    ));
}

#[test]
fn upstream_topology_and_pending_insert_guards_cover_ready_plugin_inserts() {
    // Both ordinary edits and a ready hosted VST3 insertion evaluate upstream
    // topology changes for surviving downstream VST3 effects; unrelated
    // non-edit compiles (e.g. project open or transport) do not.
    assert!(evaluates_upstream_topology_change(true, false));
    assert!(evaluates_upstream_topology_change(false, true));
    assert!(evaluates_upstream_topology_change(true, true));
    assert!(!evaluates_upstream_topology_change(false, false));

    // Companion downstream re-preparation for the exact ready insertion
    // context is allowed while self.pending holds that insertion; ordinary
    // edits or mismatched pending insertions remain blocked.
    assert!(!blocks_edit_source_for_pending_insert(false, true, false));
    assert!(!blocks_edit_source_for_pending_insert(false, false, false));
    assert!(!blocks_edit_source_for_pending_insert(true, false, true));
    assert!(blocks_edit_source_for_pending_insert(true, true, true));
    assert!(blocks_edit_source_for_pending_insert(true, true, false));
    assert!(blocks_edit_source_for_pending_insert(true, false, false));
}

#[test]
fn lane_only_effect_edits_retain_worker_and_extend_targets_only_when_timing_and_topology_hold() {
    // Lane-only VST3 effect edits with equal destination, processor state, and
    // timing budget retain the existing worker instead of respawning and
    // detaching/reopening any open VST3 editor window.
    assert!(retains_lane_edit_worker(false, true, true, true));
    // Incompatible loop/tempo timing, cross-track moves, or state changes
    // still require a fresh effect worker.
    assert!(!retains_lane_edit_worker(false, true, true, false));
    assert!(!retains_lane_edit_worker(false, false, true, true));
    assert!(!retains_lane_edit_worker(false, true, false, true));
    // Instruments keep their existing lane-only retention in either timing state.
    assert!(retains_lane_edit_worker(true, true, true, true));
    assert!(retains_lane_edit_worker(true, true, true, false));
    assert!(!retains_lane_edit_worker(true, false, true, true));
    assert!(!retains_lane_edit_worker(true, true, false, true));

    // In-place authored target extension applies to both effects and instruments
    // during ordinary edits when dense modulation, upstream topology, and effect
    // timing remain compatible.
    let effect_lane_edit = ExtendEditTargetsCheck {
        is_instrument: false,
        preparing_edit: true,
        fresh_source: false,
        powering_on: false,
        same_dense_parameter: true,
        upstream_topology_changed: false,
        preserves_timing: true,
    };
    assert!(should_extend_edit_targets(effect_lane_edit));
    assert!(should_extend_edit_targets(ExtendEditTargetsCheck {
        is_instrument: true,
        preserves_timing: false,
        ..effect_lane_edit
    }));
    // Non-edit compiles, explicit fresh/power-on preparations, dense modulation
    // changes, upstream topology changes, and incompatible effect timing skip
    // in-place extension because a fresh worker will be prepared instead.
    assert!(!should_extend_edit_targets(ExtendEditTargetsCheck {
        preparing_edit: false,
        ..effect_lane_edit
    }));
    assert!(!should_extend_edit_targets(ExtendEditTargetsCheck {
        fresh_source: true,
        ..effect_lane_edit
    }));
    assert!(!should_extend_edit_targets(ExtendEditTargetsCheck {
        powering_on: true,
        ..effect_lane_edit
    }));
    assert!(!should_extend_edit_targets(ExtendEditTargetsCheck {
        same_dense_parameter: false,
        ..effect_lane_edit
    }));
    assert!(!should_extend_edit_targets(ExtendEditTargetsCheck {
        upstream_topology_changed: true,
        ..effect_lane_edit
    }));
    assert!(!should_extend_edit_targets(ExtendEditTargetsCheck {
        preserves_timing: false,
        ..effect_lane_edit
    }));
}

#[test]
fn preserves_predecessor_live_state_applies_only_to_unchanged_canonical_chain_edits() {
    // Reorder, cross-track move, section move, or upstream topology edit with a
    // healthy predecessor matching the unchanged canonical state carries live state.
    assert!(preserves_predecessor_live_state(
        true, true, true, false, false
    ));
    // Explicit authored state changes (preset load, A/B compare, undo of commit)
    // must restore the new authored state rather than capturing the predecessor.
    assert!(!preserves_predecessor_live_state(
        true, false, true, false, false
    ));
    // Degraded or replay-unconfirmed predecessors cannot supply live state.
    assert!(!preserves_predecessor_live_state(
        false, true, true, false, false
    ));
    // Predecessors whose canonical state no longer matches cannot supply live state.
    assert!(!preserves_predecessor_live_state(
        true, true, false, false, false
    ));
    // Explicit reload and power-on transitions always restore canonical state.
    assert!(!preserves_predecessor_live_state(
        true, true, true, true, false
    ));
    assert!(!preserves_predecessor_live_state(
        true, true, true, false, true
    ));
}

#[test]
fn select_edit_restore_states_retains_canonical_override_only_when_live_state_diverged() {
    let identity = hex_plugin_state::Identity {
        class: hex_plugin_state::ClassId::new([9; 16]).unwrap(),
        binary: hex_plugin_state::BinaryIdentity {
            executable_sha256: [3; 32],
            info_sha256: [4; 32],
        },
    };
    let canonical = hex_plugin_state::encode(hex_plugin_state::State {
        identity,
        component: Some(b"initial"),
        controller: Some(b"ui-0"),
    })
    .unwrap();
    let edited = hex_plugin_state::encode(hex_plugin_state::State {
        identity,
        component: Some(b"edited-in-gui"),
        controller: Some(b"ui-1"),
    })
    .unwrap();

    // Diverged live state restores the edited bytes in the helper while keeping
    // the unchanged canonical project state for host configuration/save matching.
    let (restore, canonical_override) =
        select_edit_restore_states(&canonical, Some(edited.clone()));
    assert_eq!(restore, edited);
    assert_eq!(canonical_override, Some(canonical.clone()));

    // Equal live state avoids allocating a distinct canonical override.
    let (restore, canonical_override) =
        select_edit_restore_states(&canonical, Some(canonical.clone()));
    assert_eq!(restore, canonical);
    assert_eq!(canonical_override, None);

    // Absent live capture falls back to the canonical state directly.
    let (restore, canonical_override) = select_edit_restore_states(&canonical, None);
    assert_eq!(restore, canonical);
    assert_eq!(canonical_override, None);
}
