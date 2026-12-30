//! Single-track latency edit and fresh-track classification helpers for handoff compensation.

use super::*;

pub(in super::super) fn fresh_unconnected_track(
    candidate: &[Track],
    previous: &[Track],
) -> Option<TrackId> {
    // A duplicated instrument has a new source and no predecessor rings.
    // Only its own MIDI and native inserts may travel with it. The signal
    // graph still proves route isolation, arrival times and retained history.
    if previous.len().checked_add(1) == Some(candidate.len()) {
        let index = previous
            .iter()
            .zip(candidate)
            .position(|(old, new)| old.canonical_track_id() != new.canonical_track_id())
            .unwrap_or(previous.len());
        let added = &candidate[index];
        if let (Some(id), Some(source)) = (added.canonical_track_id(), added.source_id)
            && added.instrument_id.is_some()
            && added.source_receiver_index == Some(index)
            && added.midi_source_index.is_none()
            && added.clips.is_empty()
            && !added.device_chain.iter().any(|device| {
                matches!(
                    device.definition,
                    Some(hex_lattice::PreparedProcessorFactory::Foreign(_))
                )
            })
            && !previous
                .iter()
                .any(|old| old.canonical_track_id() == Some(id) || old.source_id == Some(source))
            && candidate
                .iter()
                .filter(|track| track.source_id == Some(source))
                .count()
                == 1
            && previous[index..]
                .iter()
                .zip(&candidate[index + 1..])
                .all(|(old, new)| old.canonical_track_id() == new.canonical_track_id())
        {
            return Some(id);
        }
    }
    let unconnected = |track: &Track| {
        track.clips.is_empty() && track.device_chain.is_empty() && track.midi_source_index.is_none()
    };
    let mut fresh = None;
    for (index, track) in candidate
        .iter()
        .enumerate()
        .filter(|(_, track)| unconnected(track))
    {
        let Some(id) = track.canonical_track_id() else {
            continue;
        };
        if track.source_id.is_some()
            && (track.foreign_instrument.is_none() || track.source_receiver_index != Some(index))
        {
            continue;
        }
        let same_id = |old: &&Track| old.canonical_track_id() == Some(id);
        let old = previous
            .get(index)
            .filter(same_id)
            .or_else(|| previous.iter().find(same_id));
        let added =
            old.is_none() && (track.instrument_id.is_none() || track.foreign_instrument.is_some());
        let populated = track.foreign_instrument.is_some()
            && old.is_some_and(|old| {
                old.instrument_id.is_none() && old.source_id.is_none() && unconnected(old)
            });
        if (added || populated) && fresh.replace(id).is_some() {
            return None;
        }
    }
    fresh
}

/// A track absent from the other revision with no authored or live source.
/// The compensation graph separately proves isolated routing and silent rings.
pub(in super::super) fn cold_added_track(
    candidate: &[Track],
    previous: &[Track],
) -> Option<TrackId> {
    if candidate.len().checked_sub(1) != Some(previous.len()) {
        return None;
    }
    let id = fresh_unconnected_track(candidate, previous)?;
    let track = candidate
        .iter()
        .find(|track| track.canonical_track_id() == Some(id))?;
    (track.instrument_id.is_none()
        && track.source_id.is_none()
        && !previous
            .iter()
            .any(|track| track.canonical_track_id() == Some(id)))
    .then_some(id)
}

/// Newly inserted audio tracks can start from empty edges at the handoff
/// when the clock is ready. The graph independently
/// checks routing, retained edge identities, alignment and silent delay rings.
pub(in super::super) fn fresh_added_audio_track(
    candidate: &[Track],
    previous: &[Track],
    frame: u64,
    ended_by: Option<u64>,
    allow_any_clip: bool,
    removing: bool,
) -> Option<FreshHistory> {
    if candidate.len() <= previous.len() {
        return None;
    }
    let mut retained = previous.iter();
    let mut next_retained = retained.next();
    let mut first: Option<TrackId> = None;
    for track in candidate {
        let id = track.canonical_track_id()?;
        if next_retained.is_some_and(|old| old.canonical_track_id() == Some(id)) {
            next_retained = retained.next();
            continue;
        }
        // A single new audio track may bring its own insert chain. Removals
        // must still drain existing processors, and a batch proves only PCM.
        if track.clips.is_empty()
            || (!track.device_chain.is_empty()
                && (removing || candidate.len() - previous.len() != 1))
            || track.instrument_id.is_some()
            || track.source_id.is_some()
            || track.midi_source_index.is_some()
            || !(allow_any_clip
                || crate::clip_index::all_start_after(&track.clip_index, track.clips.len(), frame)
                || ended_by.is_some_and(|end| {
                    crate::clip_index::all_end_by(&track.clip_index, track.clips.len(), end)
                }))
        {
            return None;
        }
        first = Some(first.map_or(id, |old| old.min(id)));
    }
    if next_retained.is_some() {
        return None;
    }
    let first = first?;
    if candidate.len() - previous.len() == 1 {
        return Some(if removing {
            FreshHistory::RemovedTrack {
                track: first,
                staged: false,
            }
        } else {
            FreshHistory::Track(first)
        });
    }
    // The ordered subsequence proof above excluded only the new tracks.
    // Never let an interleaved old ID disappear from the history proof.
    previous
        .iter()
        .all(|track| track.canonical_track_id().is_some_and(|id| id < first))
        .then_some(FreshHistory::AudioBatch { first, removing })
}

/// Exactly one resident audio track gains or loses its only native latency processor.
/// Unchanged native Arrangement instruments use the ordinary voice handoff.
/// Graph preflight proves equal maximum latency and retained route timing.
/// A continuous edit needs silent rings and, on a shared route, a quiet old
/// device. An approved cut may retire the old device before it feeds the buses.
pub(in super::super) fn single_track_latency_edit(
    candidate: &SessionPlayback,
    previous: &SessionPlayback,
    approved_cut: bool,
) -> Option<(TrackId, u64)> {
    if !(previous.clocks.playing || approved_cut)
        || candidate.revision.contains_streamed_sources()
        || previous.revision.contains_streamed_sources()
        || candidate.loop_region().is_some()
        || previous.loop_region().is_some()
        || !candidate.source_effects.is_empty()
        || !previous.source_effects.is_empty()
        // A live audition still owns source timing. Its retained grid alone
        // has no effect on a handoff after both voices have settled.
        || !previous.aux_routers.browser_audition.voices.is_empty()
        || [candidate, previous].iter().any(|runtime| {
            runtime.revision.gain_recording_track().is_some()
                || runtime.revision.native_parameter_input_target().is_some()
        })
        || previous.live_input.computer_keyboard.is_some()
        || !previous.live_input.current_sampler_keyboards.is_empty()
        || previous.handoff_policy.monitor_source_releases
        || !previous.route_state.releases.is_empty()
        || !previous.foreign_arrangement.is_empty()
        || !candidate
            .revision
            .arrangement()
            .main_device_chain
            .is_empty()
        || !previous.revision.arrangement().main_device_chain.is_empty()
        || previous.tails.groups.iter().any(Option::is_some)
        || previous.tails.output_active.iter().any(|active| *active)
        || previous
            .return_effect_tails
            .slots()
            .iter()
            .flatten()
            .any(|tail| tail.output_active)
        || previous.route_state.routes.iter().any(|route| {
            route.owner != RouteOwner::Arrangement
                || route.pending.is_some()
                || route.audio_release.is_some()
        })
    {
        return None;
    }
    let old = previous.revision.arrangement().tracks();
    let new = candidate.revision.arrangement().tracks();
    if old.len() != new.len() {
        return None;
    }
    let old_graph = &previous.compensation.as_ref()?.graph;
    // Bound state comparisons on the callback even for many native devices.
    const MAX_STATE_COMPARE_BYTES: usize = 4096;
    let mut compared_bytes = 0_usize;
    let mut same_state =
        |a: Option<&hex_lattice_contract::NativeDeviceState>,
         b: Option<&hex_lattice_contract::NativeDeviceState>| {
            match (a, b) {
                (Some(a), Some(b)) => {
                    if !a.asset_references().is_empty() || !b.asset_references().is_empty() {
                        return false;
                    }
                    if !a.shares_payload_storage_with(b) {
                        compared_bytes =
                            compared_bytes.saturating_add(a.payload().len().max(b.payload().len()));
                    }
                    compared_bytes <= MAX_STATE_COMPARE_BYTES && a == b
                }
                (None, None) => true,
                _ => false,
            }
        };
    let mut changed = None;
    for (index, (before, after)) in old.iter().zip(new).enumerate() {
        let id = before.canonical_track_id()?;
        if after.canonical_track_id() != Some(id)
            || before.mix != after.mix
            || before.source_mix != after.source_mix
            || before.gain_envelope.is_some()
            || after.gain_envelope.is_some()
            || before.instrument_id != after.instrument_id
            || before.instrument_position != after.instrument_position
            || before.source_id != after.source_id
            || before.source_receiver_index != after.source_receiver_index
            || before.source_input_enabled != after.source_input_enabled
            || before.source_audio_receiver != after.source_audio_receiver
            || before.midi_source_index != after.midi_source_index
            || before.instrument_bypassed != after.instrument_bypassed
            || before.tuning_identity != after.tuning_identity
            || !same_state(
                before.instrument_state.as_ref(),
                after.instrument_state.as_ref(),
            )
            || [before, after].iter().any(|track| {
                track.foreign_instrument.is_some()
                    || track.device_chain.iter().any(|device| {
                        matches!(
                            device.definition,
                            Some(hex_lattice::PreparedProcessorFactory::Foreign(_))
                        )
                    })
            })
        {
            return None;
        }
        if before.device_chain.len() == after.device_chain.len()
            && before
                .device_chain
                .iter()
                .zip(after.device_chain.iter())
                .all(|(a, b)| {
                    a.device_id == b.device_id
                        && a.device_type == b.device_type
                        && a.bypassed == b.bypassed
                        && a.matrix == b.matrix
                        && same_state(a.configuration.as_deref(), b.configuration.as_deref())
                        && a.automation.is_empty()
                        && b.automation.is_empty()
                        && a.modulation.is_none()
                        && b.modulation.is_none()
                })
        {
            continue;
        }
        let device = match (before.device_chain.as_ref(), after.device_chain.as_ref()) {
            ([], [device]) | ([device], []) => device,
            _ => return None,
        };
        let shared_route = !before.sends().is_empty()
            || matches!(
                old_graph.tracks.get(index)?.output,
                TrackOutput::Group { .. }
                    | TrackOutput::Track { .. }
                    | TrackOutput::Return { .. }
                    | TrackOutput::SendsOnly
            );
        if changed.is_some()
            || before.sends() != after.sends()
            || (!approved_cut
                && shared_route
                && !previous
                    .device_chains
                    .get(index)
                    .is_some_and(|chain| chain.committed_range_is_quiescent(0..chain.len())))
            || before.instrument_id.is_some()
            || before.source_id.is_some()
            || before.midi_source_index.is_some()
            || device.bypassed
            || !device.automation.is_empty()
            || device.modulation.is_some()
            || device
                .configuration
                .as_ref()
                .is_some_and(|state| !state.asset_references().is_empty())
            || device
                .algorithmic_latency_frames()
                .is_none_or(|frames| frames == 0)
            || !matches!(
                device.definition,
                Some(
                    hex_lattice::PreparedProcessorFactory::Legacy(_)
                        | hex_lattice::PreparedProcessorFactory::Owned(_)
                )
            )
        {
            return None;
        }
        changed = Some((id, device.device_id));
    }
    changed
}

pub(crate) const COMPENSATED_TIMING_CHANGED: &str = "compensated timing changed";
pub(crate) const COMPENSATED_TAILS_CHANGED: &str =
    "compensated processor tails cannot carry this chain change";
