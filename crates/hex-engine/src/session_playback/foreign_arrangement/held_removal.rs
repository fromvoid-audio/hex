//! The ordinary or eligible held-cut path may retire one direct hosted
//! instrument when it is removed or replaced with a native instrument.
use super::super::{SessionPlayback, device_move::same_clip};
use hex_project::TrackId;

/// Prove that exactly one track's unshared hosted instrument is removed or
/// replaced with a native instrument before relaxing the outgoing gate check.
/// The exact old gate and binding still belong to `ForeignArrangement`, and
/// control disposal releases gates on that retired binding before worker drop.
pub(in crate::session_playback) fn candidate(
    next: &SessionPlayback,
    previous: &SessionPlayback,
) -> Option<TrackId> {
    let before = previous.revision.arrangement();
    let after = next.revision.arrangement();
    if ![previous, next].into_iter().all(|playback| {
        playback.revision.gain_recording_track().is_none()
            && playback.revision.native_parameter_input_target().is_none()
            && playback
                .route_state
                .routes
                .iter()
                .all(|route| route.pending.is_none())
    }) {
        return None;
    }
    if before.tracks().len() != after.tracks().len() {
        return previous.direct_hosted_removal(next.removed_track_index(previous)?);
    }
    let mut removed = None;
    for (index, (old, new)) in before.tracks().iter().zip(after.tracks()).enumerate() {
        let id = old.canonical_track_id()?;
        if new.canonical_track_id() != Some(id) {
            return None;
        }
        let removing_hosted = old.instrument_id.is_some()
            && old.foreign_instrument.is_some()
            && old.source_id.is_some()
            && old.source_receiver_index == Some(index)
            && old.receives_source_audio()
            && new.foreign_instrument.is_none();
        if !removing_hosted {
            continue;
        }
        let unshared_source = before
            .tracks()
            .iter()
            .filter(|track| track.source_id == old.source_id)
            .take(2)
            .count()
            == 1;
        if removed.is_some()
            || !unshared_source
            || old.clips.len() != new.clips.len()
            || !old
                .clips
                .iter()
                .zip(&new.clips)
                .all(|(a, b)| same_clip(a, b))
            || previous.source_effects.has_chain(index)
            || next.source_effects.has_chain(index)
            || old.midi_source_index.is_some()
            || new.midi_source_index.is_some()
        {
            return None;
        }
        removed = Some(id);
    }
    removed
}
