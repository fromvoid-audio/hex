//! Ordered canonical edits prepare changed native instances before publication.
//! Poll only existing Root work/returns; the audio callback never waits. Later
//! FIFO requests retain their ordinary completion order. An accepted document
//! intent or shutdown cancels preparation without consuming another request.
use super::*;
use hex_audio::prepared::{AppliedAudioSource, PublicationControl};
use hex_session::service::RequestCancellation;

mod authored;
mod control;
mod lifecycle;
mod live_capture;
mod moves;
mod prepare;
#[cfg(test)]
mod tests;

pub(super) use control::{
    CanonicalBasesRequest, ExtendEditTargetsCheck, NATIVE_CONTROL_BUSY_TIMEOUT,
    allows_approved_captured_state_reuse, allows_sequenced_candidate_reuse, armed_selection,
    blocks_edit_source_for_pending_insert, canonical_bases, captured_state_approved,
    check_busy_deadline, check_cancel, evaluates_upstream_topology_change, original_state,
    poll_control, poll_control_fast, poll_control_nonblocking, preserves_predecessor_live_state,
    requested_selection, retains_instrument_worker, retains_lane_edit_worker,
    select_edit_restore_states, should_extend_edit_targets, skips_predecessor_edit_source,
    source_covers_selection, source_metadata,
};
pub(super) use prepare::{EditDeviceTarget, PrepareEditSourceOptions};
