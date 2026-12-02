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
