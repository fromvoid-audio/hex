//! Preflight handoff planning for prepared VST3 generators across graph edits,
//! replacements, tempo cuts, and held-instrument retirements.
use super::super::{MAX_TRACKS, PreparedRevision, RouteOwner, SessionPlaybackError};
use super::gate_reconcile::{reconcile_held_gates, retime_held_gates};
use super::{ForeignArrangement, FrameContext, Handoff, HeldInstrumentCut, INCOMPATIBLE_HANDOFF};
use crate::Track;
use hex_project::TrackId;

fn unchanged_instrument(
    old: &hex_lattice::PreparedRuntimeInstance,
    next: &hex_lattice::PreparedRuntimeInstance,
) -> bool {
    let (Some(state), Some(binding), Ok(identity)) = (
        old.configuration.as_deref(),
        old.foreign_processor()
            .and_then(|processor| processor.binding()),
        crate::ProcessorInstanceIdentity::new(old.owner, old.device_id),
    ) else {
        return false;
    };
    hex_lattice::ForeignConfigurationContinuation::new(identity, binding, state, state)
        .is_ok_and(|exact| exact.matches_instrument(old, next))
}

impl Handoff {
    /// Native history can reset without restarting an unchanged generator.
    /// Arrangement edits rebuild immutable inventories. The route and gate
    /// planners validate their contents before this clock check. Ordinary
    /// restarts also require the same signal plan, including all delays.
    pub(in crate::session_playback) fn retains_instrument_clocks(
        &self,
        old: &PreparedRevision,
        new: &PreparedRevision,
        allow_changed_plan: bool,
    ) -> bool {
        use std::sync::Arc;
        if !allow_changed_plan
            && !old
                .arrangement()
                .signal_graph
                .as_ref()
                .zip(new.arrangement().signal_graph.as_ref())
                .is_some_and(|(a, b)| Arc::ptr_eq(a, b) || a.compatible(b))
        {
            return false;
        }
        let old = old.arrangement().tracks();
        let new = new.arrangement().tracks();
        if old.len() != new.len() {
            return false;
        }
        for (index, (a, b)) in old.iter().zip(new).enumerate() {
            if a.canonical_track_id() != b.canonical_track_id()
                || a.source_id != b.source_id
                || a.source_receiver_index != b.source_receiver_index
            {
                return false;
            }
            match (&a.foreign_instrument, &b.foreign_instrument) {
                (None, None) => {}
                (Some(a), Some(b))
                    if self.old_indices.get(index) == Some(&Some(index))
                        && unchanged_instrument(a, b) => {}
                _ => return false,
            }
        }
        true
    }
}

fn direct_replacement_predecessor<'a>(
    track: TrackId,
    index: usize,
    tracks: &[Track],
    old_tracks: &'a [Track],
) -> Option<&'a Track> {
    let (next, old) = tracks.get(index).zip(
        old_tracks
            .iter()
            .find(|old| old.canonical_track_id() == Some(track)),
    )?;
    let source = old.source_id()?;
    ((old.instrument_slot_enabled() || old.foreign_instrument.is_some())
        && next.instrument_id.is_some()
        && (next.instrument_id != old.instrument_id || old.foreign_instrument.is_none())
        && old.midi_source_index.is_none()
        && next.midi_source_index.is_none()
        && next.source_id() == Some(source)
        && old.receives_source_audio()
        && next.receives_source_audio()
        && [old_tracks, tracks].into_iter().all(|members| {
            members
                .iter()
                .filter(|member| member.source_id() == Some(source))
                .take(2)
                .count()
                == 1
        }))
    .then_some(old)
}

pub(in crate::session_playback) struct HandoffPlanRequest<'a, 'c> {
    pub(in crate::session_playback) revisions: [&'a PreparedRevision; 2],
    pub(in crate::session_playback) cut: FrameContext,
    pub(in crate::session_playback) fresh: Option<TrackId>,
    pub(in crate::session_playback) baked_restart: bool,
    pub(in crate::session_playback) may_offer_device_cut: bool,
    pub(in crate::session_playback) hosted_cut: HeldInstrumentCut,
    pub(in crate::session_playback) held_removal: Option<TrackId>,
    pub(in crate::session_playback) hosted_move:
        Option<super::super::hosted_instrument_move::HostedTrackCut>,
    pub(in crate::session_playback) loops: [Option<hex_project::LoopRegion>; 2],
    pub(in crate::session_playback) tempo_cut: Option<(u64, u64)>,
    pub(in crate::session_playback) parameter_continuation:
        Option<&'a hex_lattice::ForeignConfigurationContinuation<'c>>,
}

impl ForeignArrangement {
    pub(in crate::session_playback) fn plan_handoff_into(
        &mut self,
        old: &Self,
        request: HandoffPlanRequest<'_, '_>,
        plan: &mut Handoff,
    ) -> Result<(), SessionPlaybackError> {
        let HandoffPlanRequest {
            revisions: [revision, old_revision],
            cut,
            fresh,
            baked_restart,
            may_offer_device_cut,
            hosted_cut,
            held_removal,
            hosted_move,
            loops,
            tempo_cut,
            parameter_continuation,
        } = request;
        let tracks = revision.arrangement().tracks();
        let old_tracks = old_revision.arrangement().tracks();
        plan.reset(
            hosted_move.map(|movement| movement.destination),
            tempo_cut.is_some(),
        );
        let mut retained = [false; MAX_TRACKS];
        let mut held_edit_needs_cut = false;
        let mut displaced_index = hosted_move.map(|movement| {
            // The paired cut has already proved both bindings and faded the
            // old route. Its returned graph releases the old worker's gates.
            plan.retired_instruments[movement.source] = true;
            movement.source
        });
        for (index, candidate) in self.generators.iter_mut().enumerate() {
            let Some(candidate) = candidate else { continue };
            if hosted_move.is_some_and(|movement| movement.destination == index) {
                continue;
            }
            let matched = matching_donor(&old.generators, index, |old| {
                old.track == candidate.track && old.processor == candidate.processor
            });
            let node = tracks
                .get(index)
                .and_then(|track| track.foreign_instrument.as_ref())
                .ok_or(INCOMPATIBLE_HANDOFF)?;
            if node.owner != crate::ProcessorChainOwner::Track(candidate.track.value()) {
                return Err(INCOMPATIBLE_HANDOFF);
            }
            let Some((old_index, donor)) = matched else {
                if baked_restart {
                    // A fresh worker can enter at the fenced cursor. A binding
                    // already in use must match exactly to inherit its gates.
                    if let Some(binding) = candidate.processor.binding()
                        && old
                            .generators
                            .iter()
                            .flatten()
                            .any(|generator| generator.processor.binding() == Some(binding))
                    {
                        return Err(INCOMPATIBLE_HANDOFF);
                    }
                    continue;
                }
                let replacement = (!held_edit_needs_cut
                    && displaced_index.is_none()
                    && fresh.is_none()
                    && tempo_cut.is_none()
                    && (may_offer_device_cut || hosted_cut == HeldInstrumentCut::Confirmed))
                    .then(|| {
                        direct_replacement_predecessor(candidate.track, index, tracks, old_tracks)
                    })
                    .flatten();
                if hosted_cut != HeldInstrumentCut::Unsupported
                    && replacement.is_some_and(|track| track.foreign_instrument.is_some())
                    && let Some(next_binding) = candidate.processor.binding()
                    && let Some(index) =
                        old.generators.iter().enumerate().find_map(|(index, old)| {
                            let old = old.as_ref()?;
                            let binding = old.processor.binding()?;
                            let ledger = &old.committed;
                            let route_ok = if ledger.has_held_notes() {
                                ledger.route == Some(RouteOwner::Arrangement)
                            } else {
                                matches!(
                                    ledger.route,
                                    Some(RouteOwner::Arrangement | RouteOwner::Silence) | None
                                )
                            };
                            (old.track == candidate.track
                                && next_binding.root == binding.root
                                && next_binding.instance != binding.instance
                                && route_ok
                                && !ledger.live.held()
                                && !ledger.hardware.held())
                            .then_some(index)
                        })
                {
                    displaced_index = Some(index);
                    held_edit_needs_cut = cut.playing;
                    if hosted_cut == HeldInstrumentCut::Confirmed && !cut.playing {
                        plan.retired_instruments[index] = true;
                    }
                    continue;
                }
                if cut.playing && (tempo_cut.is_some() || fresh != Some(candidate.track)) {
                    let insert_on_existing_empty_track = !held_edit_needs_cut
                        && displaced_index.is_none()
                        && fresh.is_none()
                        && tempo_cut.is_none()
                        && tracks.get(index).is_some_and(|next| {
                            next.midi_source_index.is_none()
                                && next.receives_source_audio()
                                && next.source_id().is_some_and(|source| {
                                    tracks
                                        .iter()
                                        .filter(|member| member.source_id() == Some(source))
                                        .take(2)
                                        .count()
                                        == 1
                                })
                                && old_tracks
                                    .iter()
                                    .find(|old| old.canonical_track_id() == Some(candidate.track))
                                    .is_some_and(|old| {
                                        old.instrument_id.is_none()
                                            && old.source_id().is_none()
                                            && old.midi_source_index.is_none()
                                    })
                        });
                    if !may_offer_device_cut
                        || (!insert_on_existing_empty_track
                            && !replacement.is_some_and(|track| {
                                track.instrument_enabled() && track.foreign_instrument.is_none()
                            }))
                    {
                        return Err(INCOMPATIBLE_HANDOFF);
                    }
                    // No generator or ledger transfers here. The audio owner
                    // can offer a cut and repeat the proof at its silent hold.
                    held_edit_needs_cut = true;
                }
                continue;
            };
            *plan
                .old_indices
                .get_mut(index)
                .ok_or(SessionPlaybackError::RevisionTrackMismatch)? = Some(old_index);
            *retained
                .get_mut(old_index)
                .ok_or(SessionPlaybackError::RevisionTrackMismatch)? = true;
            let ledger = &donor.committed;
            if ledger.loop_pass.is_some() && (cut.playing || ledger.has_any_held_notes()) {
                plan.requires_clock_continuity = true;
                let arrangement_or_silent = matches!(
                    ledger.route,
                    Some(RouteOwner::Arrangement | RouteOwner::Silence)
                );
                let unautomated =
                    !candidate.has_authored_automation && !donor.has_authored_automation;
                // An Arrangement (or silent) gate keeps its performance-frame
                // deadline at the same cursor. A future wrap releases it
                // through the normal renderer. Without an authored program, a
                // changed loop does not affect the worker's parameter-origin
                // budget.
                plan.keeps_unautomated_loop_clock &= arrangement_or_silent && unautomated;
                // These held gates are timed against the canonical first pass.
                // Keep their IDs and deadlines on the original worker. An
                // unautomated generator does not restrict automated generators
                // in the same project, and enabled loops already behind the
                // linear first-pass cursor cannot wrap before or after the cut.
                let inactive_linear_loop = loops
                    .into_iter()
                    .flatten()
                    .all(|region| !region.enabled() || cut.arrangement >= region.end());
                let active_first_pass_loop = loops
                    .into_iter()
                    .flatten()
                    .all(|region| !region.enabled() || cut.arrangement < region.end())
                    && crate::foreign_automation::QuantumProfile::keeps_instrument_epoch(
                        candidate.processor.quantum_frames(),
                        loops[0],
                        loops[1],
                    );
                plan.keeps_first_pass_loop_clock &= if unautomated {
                    arrangement_or_silent
                } else {
                    cut.loop_pass == 0
                        && cut.performance == cut.arrangement
                        && arrangement_or_silent
                        && !ledger.live.held()
                        && !ledger.hardware.held()
                        && candidate.has_authored_automation
                        && (inactive_linear_loop || active_first_pass_loop)
                };
            }
            if !ledger.cut
                && !node.bypassed
                && let Some(RouteOwner::Session { clip, .. }) = ledger.route
                && ledger.has_held_notes()
            {
                let muted =
                    tempo_cut.is_none()
                        && (revision.midi_clip_inactive(donor.track, clip)
                            || ledger.notes.iter().filter(|note| !note.note_off_sent).all(
                                |note| {
                                    revision.midi_note_inactive(
                                        note.signature.key().clip,
                                        note.signature.key().note,
                                    )
                                },
                            ));
                let old = old_tracks
                    .get(old_index)
                    .and_then(|track| track.foreign_instrument.as_ref())
                    .ok_or(INCOMPATIBLE_HANDOFF)?;
                // A mixer edit does not need a state-change authorization. Match
                // both slots against the donor's exact state and worker. The
                // route planner still validates the held clip and its timing.
                if !muted
                    && !unchanged_instrument(old, node)
                    && parameter_continuation
                        .is_none_or(|proof| !proof.matches_instrument(old, node))
                {
                    return Err(INCOMPATIBLE_HANDOFF);
                }
                if candidate.has_authored_automation || donor.has_authored_automation {
                    let next = node;
                    let (old_program, next_program) = old
                        .automation
                        .foreign()
                        .zip(next.automation.foreign())
                        .ok_or(INCOMPATIBLE_HANDOFF)?;
                    if !ledger.authored_quantum.retains_open_programs(
                        ledger.quantum_offset,
                        next_program.borrow(),
                        old_program.borrow(),
                    ) {
                        return Err(INCOMPATIBLE_HANDOFF);
                    }
                }
                if muted {
                    let notes = &mut candidate.scratch.notes;
                    notes.clear();
                    notes.extend_from_slice(&ledger.notes);
                    let mut changed = false;
                    for note in notes.iter_mut() {
                        if !note.note_off_sent && note.gate_end_frame > cut.performance {
                            note.gate_end_frame = cut.performance;
                            note.quiet_deadline_frame = cut.performance;
                            changed = true;
                        }
                    }
                    if changed {
                        *plan
                            .reconciled_gates
                            .get_mut(index)
                            .ok_or(SessionPlaybackError::RevisionTrackMismatch)? = true;
                    }
                } else {
                    plan.held_session_for_old[old_index] = true;
                }
            }
            if let Some((arrangement, pass)) = tempo_cut {
                let prepared_track = tracks
                    .get(index)
                    .ok_or(SessionPlaybackError::RevisionTrackMismatch)?;
                let next_program = prepared_track
                    .foreign_instrument
                    .as_ref()
                    .and_then(|node| node.automation.foreign())
                    .map(hex_lattice::foreign::PreparedForeignAutomation::borrow);
                let old_program = old_tracks
                    .get(old_index)
                    .and_then(|track| track.foreign_instrument.as_ref())
                    .and_then(|node| node.automation.foreign())
                    .map(hex_lattice::foreign::PreparedForeignAutomation::borrow);
                match (next_program, old_program) {
                    (Some(next), Some(old)) => {
                        ledger
                            .authored_quantum
                            .preflight(ledger.quantum_offset, next, old)?;
                    }
                    (None, None) => {}
                    _ => return Err(INCOMPATIBLE_HANDOFF),
                }
                let notes = &mut candidate.scratch.notes;
                notes.clear();
                notes.extend_from_slice(&ledger.notes);
                if !ledger.cut
                    && ledger.route == Some(RouteOwner::Arrangement)
                    && ledger.loop_pass == Some(pass)
                {
                    retime_held_gates(prepared_track, candidate.track, notes, &cut, arrangement)?;
                }
            } else if !ledger.cut
                && ledger.route == Some(RouteOwner::Arrangement)
                && ledger.loop_pass == Some(cut.loop_pass)
            {
                let track = tracks
                    .get(index)
                    .ok_or(SessionPlaybackError::RevisionTrackMismatch)?;
                let notes = &mut candidate.scratch.notes;
                notes.clear();
                notes.extend_from_slice(&ledger.notes);
                if reconcile_held_gates(track, donor.track, node.bypassed, notes, &cut)? {
                    *plan
                        .reconciled_gates
                        .get_mut(index)
                        .ok_or(SessionPlaybackError::RevisionTrackMismatch)? = true;
                }
            }
        }
        for (index, generator) in old.generators.iter().enumerate() {
            if let Some(generator) = generator
                && !retained.get(index).copied().unwrap_or(false)
                && displaced_index != Some(index)
            {
                if baked_restart {
                    // The returned graph still owns the displaced worker.
                    // Its control-side retirement releases the worker's gates.
                    plan.retired_instruments[index] = generator.processor.binding().is_some();
                    continue;
                }
                if generator.committed.loop_pass.is_none()
                    || (!cut.playing && !generator.committed.has_any_held_notes())
                {
                    continue;
                }
                let ledger = &generator.committed;
                let route_ok = if ledger.has_held_notes() {
                    ledger.route == Some(RouteOwner::Arrangement)
                } else {
                    matches!(
                        ledger.route,
                        Some(RouteOwner::Arrangement | RouteOwner::Silence) | None
                    )
                };
                // Preflight may predict the cut, but final transfer also
                // requires the outgoing fader and alignment history to be silent.
                if hosted_cut == HeldInstrumentCut::FadedTrack(generator.track)
                    && old.can_retire_direct_move(index)
                    && generator.processor.binding().is_some()
                {
                    plan.retired_instruments[index] = true;
                    continue;
                }
                if held_removal == Some(generator.track)
                    && displaced_index.is_none()
                    && !held_edit_needs_cut
                    && route_ok
                    && !ledger.live.held()
                    && !ledger.hardware.held()
                    && generator.processor.binding().is_some()
                {
                    match hosted_cut {
                        HeldInstrumentCut::Offer if cut.playing => {
                            held_edit_needs_cut = true;
                            continue;
                        }
                        HeldInstrumentCut::Confirmed if !cut.playing => {
                            plan.retired_instruments[index] = true;
                            continue;
                        }
                        _ => {}
                    }
                }
                return Err(INCOMPATIBLE_HANDOFF);
            }
        }
        if held_edit_needs_cut {
            return Err(SessionPlaybackError::DeviceInsertNeedsConfirmation);
        }
        Ok(())
    }
}

fn matching_donor<T>(
    slots: &[Option<T>],
    preferred: usize,
    mut matches: impl FnMut(&T) -> bool,
) -> Option<(usize, &T)> {
    // Stable track order is common on both stream preflight and commit.
    if let Some(Some(donor)) = slots.get(preferred)
        && matches(donor)
    {
        return Some((preferred, donor));
    }
    slots.iter().enumerate().find_map(|(index, slot)| {
        let donor = slot.as_ref()?;
        (index != preferred && matches(donor)).then_some((index, donor))
    })
}

#[test]
fn unchanged_generators_need_one_probe_each() {
    let slots = std::array::from_fn::<_, 64, _>(|index| Some((index, index + 1)));
    let mut probes = 0;
    for (index, slot) in slots.iter().enumerate() {
        let candidate = slot.as_ref().unwrap();
        assert_eq!(
            matching_donor(&slots, index, |old| {
                probes += 1;
                old == candidate
            }),
            Some((index, candidate))
        );
    }
    assert_eq!(probes, slots.len());
}

#[test]
fn moved_generators_require_the_exact_track_and_processor() {
    let slots = [Some((1, 2)), None, Some((3, 4))];
    for index in [0, 1, 2, 3] {
        assert_eq!(
            matching_donor(&slots, index, |old| *old == (3, 4)),
            Some((2, &(3, 4)))
        );
        assert_eq!(matching_donor(&slots, index, |old| *old == (1, 4)), None);
    }
}
