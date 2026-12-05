//! Voice continuation, mutable prefix/release remapping, and arrangement cut projection.

mod arrangement_handoff;
pub(super) mod prefix;
mod remap;
mod session_handoff;

use super::*;

pub(super) use arrangement_handoff::{
    ArrangementInstrumentHandoff, handoff_arrangement_instrument_changes,
};
pub(super) use prefix::{
    ArrangementQueryCut, Restart, mutable_prefix_restoration, mutable_prefix_shortening,
    mutable_session_clip_matches,
};
pub(crate) use remap::MIDI_SOURCE_LAYOUT_CHANGED;
pub(super) use remap::{
    RemapCandidate, candidate_arrangement_cut, cut_arrangement_voices_for_remap,
    inline_tuning_owner_matches, map_arrangement_cut, remap_release_gate, restartable,
    retune_inline_release,
};
pub(super) use session_handoff::{
    SessionMidiRouteHandoff, add_or_extend_suppression, arrangement_only_proofs,
    arrangement_voices_finish_before_loop_edit_wrap, handoff_session_midi_route_changes,
    is_suppressed, mutable_key_has_live_proof, mutable_proof_deadline, source_powered_off,
};
