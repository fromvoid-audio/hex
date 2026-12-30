//! Source-owned kernel continuity, separate from track-local effect history.
use super::*;

/// A compensated or typed route can retain upstream frames independently of
/// its current source. Until that route can carry the bypass transition, keep
/// the applied graph rather than reset its delay and chase a held note.
mod analysis;
use analysis::analytic_source_has_precut;
pub(super) use analysis::{
    analytic_import_sources_match, completed_unchanged_source, contributor_mute_changes,
    disconnected_contributors, pending_unchanged_source_start, plan_release_audio_owner,
    release_disconnected_contributors, shared_analytic_bypass_changed, track_has_analytic_source,
};

pub(super) fn compensated_long_source_bypass(
    candidate: &SessionPlayback,
    previous: &SessionPlayback,
) -> bool {
    if !previous.clocks.playing
        || (candidate.compensation.is_none() && previous.compensation.is_none())
    {
        return false;
    }
    let limit = u64::from(candidate.revision.arrangement().sample_rate().div_ceil(200));
    previous
        .mutable_instruments
        .iter()
        .enumerate()
        .any(|(index, runtime)| {
            let Some(runtime) = runtime.as_ref().filter(|runtime| {
                runtime.max_release_tail_frames() > limit && !runtime.committed_is_quiescent()
            }) else {
                return false;
            };
            let Some(device) = runtime.expression_identity else {
                return false;
            };
            let Some(old) = previous.revision.arrangement().tracks().get(index) else {
                return false;
            };
            if old.instrument_bypassed || old.instrument_id != Some(device) {
                return false;
            }
            candidate
                .revision
                .arrangement()
                .tracks()
                .iter()
                .any(|track| {
                    track.canonical_track_id() == old.canonical_track_id()
                        && track.instrument_id == Some(device)
                        && track.instrument_bypassed
                })
        })
}

/// Give the existing Power Off cut sole custody until it becomes silent.
pub(super) fn power_off_fade_blocks_reenable(
    revision: &PreparedRevision,
    previous: &SessionPlayback,
) -> bool {
    previous
        .tails
        .mutable_instruments
        .iter()
        .flatten()
        .any(|tail| {
            tail.is_powering_off()
                && !tail.committed_is_quiescent()
                && tail.runtime.expression_identity.is_some_and(|device| {
                    revision.arrangement().tracks().iter().any(|track| {
                        track.instrument_slot_enabled() && track.instrument_id == Some(device)
                    })
                })
        })
}

/// A short, already-releasing source must finish before another kernel for
/// the same device is admitted. The callback can retry while the old graph
/// renders; held live inputs and long releases retain the existing policy.
pub(super) fn short_source_release_blocks_reenable(
    revision: &PreparedRevision,
    previous: &SessionPlayback,
) -> bool {
    let limit = u64::from(revision.arrangement().sample_rate().div_ceil(200));
    revision.arrangement().tracks().iter().any(|track| {
        track.receives_source_audio()
            && track.instrument_slot_enabled()
            && track.instrument_id.is_some_and(|device| {
                previous
                    .tails
                    .mutable_instruments
                    .iter()
                    .flatten()
                    .any(|tail| {
                        !tail.is_powering_off()
                            && tail.runtime.expression_identity == Some(device)
                            && tail.runtime.max_release_tail_frames() <= limit
                            && !tail.runtime.has_committed_live_occurrences()
                            && tail.runtime.proofs().all(|note| {
                                note.note_off_sent
                                    || note.gate_end_frame <= previous.clocks.performance_frame
                            })
                            && !tail.runtime.committed_is_quiescent()
                    })
            })
    })
}

/// Plan a return from a detached release to the same receiver. Copying
/// the committed kernel and its ledger admits future onsets immediately;
/// the old tail stays in the retiring graph and cannot render a second copy.
/// Live releases require committed NoteOffs; source inheritance retains their
/// generations, IDs, allocator and render-age deadlines beside the same DSP pair.
pub(super) fn reenabled_release_receivers_into(
    candidate: &SessionPlayback,
    previous: &SessionPlayback,
    timing_changed: bool,
    receivers: &mut [Option<usize>; SESSION_TAIL_GROUP_CAPACITY],
) -> Result<(), SessionPlaybackError> {
    receivers.fill(None);
    let tracks = candidate.revision.arrangement().tracks();
    let short_limit = u64::from(candidate.revision.arrangement().sample_rate().div_ceil(200));
    for (slot, tail) in previous.tails.mutable_instruments.iter().enumerate() {
        let Some(tail) = tail.as_ref().filter(|tail| {
            !tail.is_powering_off()
                && (!tail.committed_is_quiescent() || tail.runtime.has_committed_live_occurrences())
        }) else {
            continue;
        };
        let Some(device) = tail.runtime.expression_identity else {
            continue;
        };
        let Some((index, track)) = tracks.iter().enumerate().find(|(_, track)| {
            track.receives_source_audio()
                && track.instrument_slot_enabled()
                && track.instrument_id == Some(device)
        }) else {
            continue;
        };
        let old_index = previous
            .route_state
            .routes
            .iter()
            .position(|route| route.id == tail.track_id);
        let same_receiver = track.canonical_track_id() == Some(tail.track_id)
            && old_index.is_some_and(|old_index| {
                let old = &previous.revision.arrangement().tracks()[old_index];
                old.receives_source_audio()
                    && old.instrument_bypassed
                    && old.instrument_id == Some(device)
                    && old.instrument_state == track.instrument_state
                    && old.source_id() == track.source_id()
                    && old.mix() == track.mix()
                    && old.instrument_position() == track.instrument_position()
                    && source_release_chain_matches(
                        track,
                        &candidate.device_chains[index],
                        &previous.device_chains[old_index],
                    )
                    && !previous.route_state.track_faders[old_index].active()
            });
        // Retain the exact ordered suffix and post-fader sends. A detached
        // source cannot stand in for compensation and typed route histories.
        let no_compensation = candidate.compensation.is_none() && previous.compensation.is_none();
        let same_sends = crate::mutable_instrument::DetachedSourceSends::from_track(
            track,
            candidate.revision.arrangement().return_buses(),
        ) == Some(tail.sends);
        let detached_chain = previous.tails.groups[slot].as_ref();
        let same_processing_path = no_compensation
            && same_sends
            && !track.has_gain_automation()
            && candidate.revision.gain_recording_track() != Some(tail.track_id)
            && previous.revision.gain_recording_track() != Some(tail.track_id)
            && track.instrument_output_gain == 1.0
            && previous.tails.mixes[slot] == track.mix()
            && previous.tails.suffix_matrices[slot] == track.instrument_suffix_matrix()
            && tail_runtime_suffix_start(
                &candidate.device_chains[index],
                track.instrument_position(),
            )
            .is_ok_and(|start| previous.tails.suffix_starts[slot] == start)
            && detached_chain.is_some_and(|chain| {
                source_release_chain_matches(track, &candidate.device_chains[index], chain)
            })
            && !previous.tails.output_active[slot]
            && !previous
                .route_state
                .releases
                .iter()
                .any(|release| release.location.tail_group().map(usize::from) == Some(slot));
        let long_release = tail.runtime.max_release_tail_frames() > short_limit;
        let released = long_release
            && tail.runtime.committed_live_gates_released()
            && tail.runtime.proofs().all(|note| {
                note.note_off_sent || note.gate_end_frame <= previous.clocks.performance_frame
            });
        if timing_changed
            || !previous.clocks.playing
            || !same_receiver
            || !same_processing_path
            || !released
            || receivers.contains(&Some(index))
            || candidate.mutable_instruments[index]
                .as_ref()
                .is_none_or(|runtime| !runtime.can_inherit_from(&tail.runtime))
        {
            if long_release
                && !timing_changed
                && previous.clocks.playing
                && track.canonical_track_id() == Some(tail.track_id)
                && old_index.is_some_and(|old_index| {
                    let old = &previous.revision.arrangement().tracks()[old_index];
                    old.instrument_bypassed && old.instrument_id == Some(device)
                })
                && (!no_compensation
                    || !tail.sends.is_empty()
                    || !track.sends().is_empty()
                    || detached_chain.is_some_and(|chain| chain.stateful_count() != 0))
            {
                return Err(SessionPlaybackError::DetachedReceiverHistoryUnavailable);
            }
            return Err(SessionPlaybackError::MutableInstrumentActive);
        }
        receivers[slot] = Some(index);
    }
    Ok(())
}

fn source_release_chain_matches(
    track: &crate::Track,
    candidate: &hex_lattice::NativeRuntimeChain,
    previous: &hex_lattice::NativeRuntimeChain,
) -> bool {
    candidate.static_processing_matches(previous)
        // With no prefix or independent audio, this chain sees only the
        // retained source. Its detached copy owns the live signal history.
        || (track.instrument_position() == 0
            && track.clips.is_empty()
            && candidate.detached_source_history_matches(previous))
}

pub(super) struct SharedSourceHandoff {
    pub(super) new_for_old: [usize; MAX_TRACKS],
    pub(super) retarget_for_old: [usize; MAX_TRACKS],
}
impl SharedSourceHandoff {
    pub(super) fn empty() -> Self {
        Self {
            new_for_old: [usize::MAX; MAX_TRACKS],
            retarget_for_old: [usize::MAX; MAX_TRACKS],
        }
    }

    pub(super) fn reset(&mut self) {
        self.new_for_old.fill(usize::MAX);
        self.retarget_for_old.fill(usize::MAX);
    }

    pub(super) fn handles_old(&self, index: usize) -> bool {
        self.new_for_old
            .get(index)
            .is_some_and(|index| *index != usize::MAX)
            || self
                .retarget_for_old
                .get(index)
                .is_some_and(|index| *index != usize::MAX)
    }
    pub(super) fn handles_new(&self, index: usize) -> bool {
        self.new_for_old.contains(&index) || self.retarget_for_old.contains(&index)
    }
}

pub(super) struct SharedSourcePrepareInput<'a> {
    pub(super) revision: &'a PreparedRevision,
    pub(super) runtimes: &'a [Option<MutableInstrumentTrackRuntime>],
    pub(super) routes: &'a [TrackRoute],
    pub(super) admission: Option<&'a crate::session_inventory::PreparedSessionMidiAdmission>,
    pub(super) source_voice_envelopes: &'a [u16; MAX_TRACKS],
    pub(super) looping: bool,
    pub(super) previous: &'a SessionPlayback,
    pub(super) timing_changed: bool,
    pub(super) arrangement_tempo_remap: bool,
    pub(super) arrangement_loop_continuity: bool,
    pub(super) retiring_source: Option<usize>,
}

impl SharedSourceHandoff {
    pub(super) fn prepare_into(
        input: SharedSourcePrepareInput<'_>,
        spans: &mut MidiSpanBuffer,
        plan: &mut Self,
    ) -> Result<(), SessionPlaybackError> {
        let SharedSourcePrepareInput {
            revision,
            runtimes,
            routes,
            admission,
            source_voice_envelopes,
            looping,
            previous,
            timing_changed,
            arrangement_tempo_remap,
            arrangement_loop_continuity,
            retiring_source,
        } = input;
        plan.reset();
        let old_routing = previous.revision.source_routing();
        let new_routing = revision.source_routing();
        for (old_index, old_runtime) in previous.mutable_instruments.iter().enumerate() {
            // An admitted direct instrument move leaves its faded runtime
            // with the predecessor. The destination already owns a fresh one.
            if retiring_source == Some(old_index) {
                continue;
            }
            let Some(old_runtime) = old_runtime else {
                continue;
            };
            let Some(source) = old_routing.source(old_index) else {
                continue;
            };
            let Some(new_index) = revision
                .arrangement()
                .tracks()
                .iter()
                .enumerate()
                .find(|(index, track)| {
                    new_routing.source(*index) == Some(source) && track.receives_source_audio()
                })
                .map(|(index, _)| index)
            else {
                continue;
            };
            if !old_runtime.is_source_owner()
                && !old_routing.is_shared(old_index)
                && !new_routing.is_shared(new_index)
            {
                continue;
            }
            let shared = old_routing.is_shared(old_index) || new_routing.is_shared(new_index);
            let Some(new_runtime) = runtimes.get(new_index).and_then(Option::as_ref) else {
                let same_device = old_runtime.expression_identity.is_some()
                    && old_runtime.expression_identity
                        == revision.arrangement().tracks()[new_index].instrument_id;
                let held_input =
                    previous
                        .live_input
                        .computer_keyboard
                        .as_ref()
                        .is_some_and(|keyboard| {
                            keyboard.has_mutable_source_input_voices()
                                && previous
                                    .route_state
                                    .routes
                                    .iter()
                                    .position(|route| route.id == keyboard.track())
                                    .and_then(|index| old_routing.source(index))
                                    == Some(source)
                        });
                let precut_analytic = same_device
                    && analytic_source_has_precut(revision, admission, previous, new_index, spans)?;
                if (shared || same_device || old_runtime.has_committed_live_occurrences())
                    && revision.arrangement().tracks()[new_index].instrument_slot_enabled()
                    && (!old_runtime.committed_is_quiescent() || held_input || precut_analytic)
                {
                    return Err(SessionPlaybackError::SourceHistoryUnavailable);
                }
                continue;
            };
            // An edited base map cuts every held Arrangement gate at the cut
            // (Pulse #4117). A first-pass loop proof instead preserves their
            // canonical deadlines before either wrap. Other owners refuse.
            let retimed = (arrangement_tempo_remap || arrangement_loop_continuity)
                && super::arrangement_only_proofs(previous, old_runtime)
                && routes
                    .get(new_index)
                    .is_some_and(|route| route.owner == RouteOwner::Arrangement);
            let new_receiver = routes[new_index].id;
            // A new original can replace a sample in place. Moving the
            // instrument must still prove ownership of its existing sample.
            let in_place_replacement = previous
                .route_state
                .routes
                .get(old_index)
                .is_some_and(|route| route.id == new_receiver)
                && new_runtime.replaces_sampler_original(old_runtime);
            let exact = (!timing_changed || retimed)
                && previous
                    .revision
                    .retained_source_configuration_matches(revision, source)
                && new_runtime.midi_processor_matches(old_runtime)
                && !in_place_replacement;
            let tuning_continuity = previous
                .revision
                .arrangement()
                .shared_contexts()
                .tuning_identity()
                == revision.arrangement().shared_contexts().tuning_identity()
                || previous.revision.tuning_family() == revision.tuning_family();
            // Exact history uses the separate inheritance preflight below;
            // a retarget proof cannot affect that choice.
            let retarget = !exact
                && !timing_changed
                && tuning_continuity
                && previous
                    .revision
                    .retained_source_identity_matches(revision, source)
                && revision
                    .session()
                    .mutable_history_retarget(new_receiver)
                    .is_some_and(|proof| new_runtime.can_retarget_from(old_runtime, proof));
            if !exact && !retarget {
                let same_device = old_runtime.expression_identity.is_some()
                    && old_runtime.expression_identity == new_runtime.expression_identity;
                if ((shared || same_device) && !old_runtime.committed_is_quiescent())
                    || old_runtime.has_committed_live_occurrences()
                {
                    return Err(SessionPlaybackError::SourceHistoryUnavailable);
                }
                continue;
            }
            if exact && !new_runtime.can_inherit_from(old_runtime) {
                return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                    "shared source runtime or original resources are incompatible",
                ));
            }
            let live = old_runtime.transition_live_count(false);
            let authored_proofs = old_runtime.transition_proofs(false).len();
            if shared && (live != 0 || authored_proofs != 0) {
                let authored_envelope = new_routing.contributors(new_index).iter().try_fold(
                    0usize,
                    |sum, &index| {
                        let index = usize::from(index);
                        let combined = source_voice_envelopes
                            .get(index)
                            .ok_or(SessionPlaybackError::RevisionTrackMismatch)?;
                        let owner = effective_midi_route(revision, routes, index)?.owner;
                        let envelope = if !looping && matches!(owner, RouteOwner::Arrangement) {
                            new_routing.arrangement_voice_envelope(index)
                        } else {
                            usize::from(*combined)
                        };
                        sum.checked_add(envelope)
                            .ok_or(SessionPlaybackError::ArithmeticOverflow)
                    },
                )?;
                let authored = authored_proofs.saturating_add(authored_envelope);
                let authored_overflow = authored
                    > new_runtime
                        .max_active_occurrences()
                        .min(new_runtime.transition_proof_capacity())
                    || authored.saturating_mul(2).saturating_add(3)
                        > new_runtime.max_events_per_block();
                if authored_overflow
                    || live
                        > new_runtime
                            .live_voice_capacity_for_proofs(authored_proofs, authored_envelope)
                {
                    // An unchanged Arrangement has already admitted these
                    // voices. Prove that case with a bounded number of
                    // copy-on-write source identities rather than double
                    // charging its currently sounding notes as future notes.
                    const MAX_UNCHANGED_CONTRIBUTORS: usize = 16;
                    const MAX_UNCHANGED_CLIPS: usize = 16;
                    let old_contributors = old_routing.contributors(old_index);
                    let new_contributors = new_routing.contributors(new_index);
                    let unchanged = exact
                        && !timing_changed
                        && !looping
                        && previous.loop_region().is_none()
                        && new_contributors.len() <= MAX_UNCHANGED_CONTRIBUTORS
                        && old_contributors.len() == new_contributors.len()
                        && new_contributors.iter().all(|&contributor| {
                            let index = usize::from(contributor);
                            let Some(track) = revision.arrangement().tracks().get(index) else { return false };
                            let Some(id) = track.canonical_track_id() else { return false };
                            let Some(old_index) = previous.route_state.routes.iter().position(|route| route.id == id) else { return false };
                            let Some(old_track) = previous.revision.arrangement().tracks().get(old_index) else { return false };
                            let old_route = effective_midi_route(&previous.revision, &previous.route_state.routes, old_index);
                            let new_route = effective_midi_route(revision, routes, index);
                            old_routing.source(old_index) == Some(source)
                                && old_routing.contributes(old_index)
                                && (!track.source_input_enabled() || old_track.source_input_enabled())
                                && matches!(old_route, Ok(route) if route.owner == RouteOwner::Arrangement && route.pending.is_none())
                                && matches!(new_route, Ok(route) if route.owner == RouteOwner::Arrangement && route.pending.is_none())
                                && previous.revision.bounded_active_arrangement_sources_match(revision, id, MAX_UNCHANGED_CLIPS)
                        });
                    if !unchanged {
                        return Err(SessionPlaybackError::SharedSourceVoiceCapacity);
                    }
                }
            }
            // Authored content is validated occurrence by occurrence by the
            // common handoff planner, including canonical new-note/prefix
            // evidence. Source continuity alone never authorizes a note chase.
            // Incoming pre-cut occurrences are not chased: the source collector
            // admits only future onsets. Existing source kernels and unrelated
            // held contributors keep their dispatched proofs.
            if exact {
                plan.new_for_old[old_index] = new_index;
            } else {
                plan.retarget_for_old[old_index] = new_index;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
