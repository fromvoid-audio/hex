//! Handoff descriptor, held-session source validation, and ledger inheritance
//! across prepared VST3 generator graph transitions.
#[cfg(test)]
use super::super::PreparedRevision;
use super::super::{
    MAX_TRACKS, RouteOwner, SessionPlayback, SessionPlaybackError, effective_midi_route,
};
use super::ForeignArrangement;
#[cfg(test)]
use super::FrameContext;
use crate::session_inventory::EffectiveSessionMidi;
#[cfg(test)]
use hex_project::TrackId;
use std::sync::Arc;

/// Maps retained generators and identifies deadlines staged in candidate scratch.
/// No borrowed or owned endpoint crosses this boundary.
pub(in crate::session_playback) struct Handoff {
    pub(super) old_indices: [Option<usize>; MAX_TRACKS],
    pub(super) held_session_for_old: [bool; MAX_TRACKS],
    pub(super) reconciled_gates: [bool; MAX_TRACKS],
    pub(super) retired_instruments: [bool; MAX_TRACKS],
    fresh_move_receiver: Option<usize>,
    retimed_cursor: bool,
    pub(in crate::session_playback) requires_clock_continuity: bool,
    pub(in crate::session_playback) keeps_first_pass_loop_clock: bool,
    pub(in crate::session_playback) keeps_unautomated_loop_clock: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::session_playback) enum HeldInstrumentCut {
    Unsupported,
    FadedTrack(hex_project::TrackId),
    Offer,
    Confirmed,
}

pub(in crate::session_playback) const INCOMPATIBLE_HANDOFF: SessionPlaybackError =
    SessionPlaybackError::MutableInstrumentDiagnostic(
        "vst3 instrument graph change requires stopped playback and released notes",
    );

impl Handoff {
    pub(in crate::session_playback) fn empty() -> Self {
        Self {
            old_indices: [None; MAX_TRACKS],
            held_session_for_old: [false; MAX_TRACKS],
            reconciled_gates: [false; MAX_TRACKS],
            retired_instruments: [false; MAX_TRACKS],
            fresh_move_receiver: None,
            retimed_cursor: false,
            requires_clock_continuity: false,
            keeps_first_pass_loop_clock: true,
            keeps_unautomated_loop_clock: true,
        }
    }

    pub(in crate::session_playback) fn reset(
        &mut self,
        fresh_move_receiver: Option<usize>,
        retimed_cursor: bool,
    ) {
        self.old_indices.fill(None);
        self.held_session_for_old.fill(false);
        self.reconciled_gates.fill(false);
        self.retired_instruments.fill(false);
        self.fresh_move_receiver = fresh_move_receiver;
        self.retimed_cursor = retimed_cursor;
        self.requires_clock_continuity = false;
        self.keeps_first_pass_loop_clock = true;
        self.keeps_unautomated_loop_clock = true;
    }

    pub(in crate::session_playback) fn carries_held_session_from(&self, old_index: usize) -> bool {
        self.held_session_for_old[old_index]
    }

    pub(in crate::session_playback) fn has_held_session(&self) -> bool {
        self.held_session_for_old.contains(&true)
    }

    /// Check the effective route after all candidate route ownership is staged.
    /// With the same clock, origin, and complete MIDI source, the donor's gate
    /// identity and deadline remain valid at the candidate's first frame.
    pub(in crate::session_playback) fn validate_held_session_sources(
        &self,
        previous: &SessionPlayback,
        candidate: &SessionPlayback,
    ) -> Result<(), SessionPlaybackError> {
        let old_midi = EffectiveSessionMidi::new(
            previous.revision.session(),
            previous.midi_admission.as_ref(),
        );
        let new_midi = EffectiveSessionMidi::new(
            candidate.revision.session(),
            candidate.midi_admission.as_ref(),
        );
        for (new_index, old_index) in self.old_indices.iter().copied().enumerate() {
            let Some(old_index) = old_index.filter(|&index| self.carries_held_session_from(index))
            else {
                continue;
            };
            let old =
                effective_midi_route(&previous.revision, &previous.route_state.routes, old_index)?;
            let new =
                effective_midi_route(&candidate.revision, &candidate.scratch.routes, new_index)?;
            let RouteOwner::Session { clip, .. } = old.owner else {
                return Err(INCOMPATIBLE_HANDOFF);
            };
            let held_owner = previous.foreign_arrangement.generators[old_index]
                .as_ref()
                .and_then(|generator| generator.committed.route);
            if old.id != new.id
                || held_owner != Some(old.owner)
                || old.owner != new.owner
                || old.current_incarnation != new.current_incarnation
                || old.current_first_frame != new.current_first_frame
                || !old_midi
                    .midi_clip_for_track(clip, old.id)
                    .zip(new_midi.midi_clip_for_track(clip, new.id))
                    .is_some_and(|(old, new)| {
                        old.source_content_matches(&new)
                            && old.instrument_retarget_compatible(&new)
                            && new.instrument_enabled()
                    })
            {
                return Err(INCOMPATIBLE_HANDOFF);
            }
        }
        Ok(())
    }
}

impl ForeignArrangement {
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)] // Transport retiming and parameter continuation have distinct proofs.
    pub(in crate::session_playback) fn plan_handoff(
        &mut self,
        old: &Self,
        revisions: [&PreparedRevision; 2],
        cut: FrameContext,
        fresh: Option<TrackId>,
        may_offer_device_cut: bool,
        hosted_cut: HeldInstrumentCut,
        held_removal: Option<TrackId>,
        hosted_move: Option<super::super::hosted_instrument_move::HostedTrackCut>,
        loops: [Option<hex_project::LoopRegion>; 2],
        tempo_cut: Option<(u64, u64)>,
        parameter_continuation: Option<&hex_lattice::ForeignConfigurationContinuation<'_>>,
    ) -> Result<Handoff, SessionPlaybackError> {
        let mut plan = Handoff::empty();
        self.plan_handoff_into(
            old,
            super::HandoffPlanRequest {
                revisions,
                cut,
                fresh,
                baked_restart: false,
                may_offer_device_cut,
                hosted_cut,
                held_removal,
                hosted_move,
                loops,
                tempo_cut,
                parameter_continuation,
            },
            &mut plan,
        )?;
        Ok(plan)
    }

    /// Commit only after the graph preflight. Both graphs keep their reserved
    /// buffers, and the host retains the exact worker on its existing binding.
    pub(in crate::session_playback) fn inherit_handoff(
        &mut self,
        old: &mut Self,
        plan: &Handoff,
        keep_clock: bool,
    ) {
        for (generator, retired) in old.generators.iter_mut().zip(plan.retired_instruments) {
            if let Some(generator) = generator {
                generator.retires_on_return = retired;
            }
        }
        if let Some(receiver) = plan.fresh_move_receiver
            && let Some(generator) = self.generators.get_mut(receiver).and_then(Option::as_mut)
        {
            // This receiver enters an already running Arrangement. Its empty
            // ledger admits new onsets without chasing spans across the cut.
            generator.committed.route = Some(RouteOwner::Arrangement);
        }
        let same_keyboard = self
            .keyboard
            .as_ref()
            .zip(old.keyboard.as_ref())
            .is_some_and(|(next, previous)| {
                next.track == previous.track && Arc::ptr_eq(&next.root, &previous.root)
            });
        for (index, (candidate, old_index)) in self
            .generators
            .iter_mut()
            .zip(plan.old_indices.iter().copied())
            .enumerate()
        {
            if let Some((candidate, donor)) = candidate.as_mut().zip(
                old_index
                    .and_then(|index| old.generators.get_mut(index))
                    .and_then(Option::as_mut),
            ) {
                if keep_clock {
                    std::mem::swap(&mut candidate.committed, &mut donor.committed);
                    if plan.retimed_cursor {
                        std::mem::swap(
                            &mut candidate.committed.notes,
                            &mut candidate.scratch.notes,
                        );
                        candidate.committed.retimed_cursor = true;
                    } else if plan.reconciled_gates.get(index).copied().unwrap_or(false) {
                        std::mem::swap(
                            &mut candidate.committed.notes,
                            &mut candidate.scratch.notes,
                        );
                        candidate.committed.reconciled_gates = true;
                    }
                    if !same_keyboard {
                        candidate.committed.live.disconnect();
                        candidate.committed.hardware.disconnect();
                    }
                } else {
                    // Restart arrangement history while retaining worker note IDs.
                    candidate.committed.next_id = donor.committed.next_id;
                    candidate.committed.quantum_offset = donor.committed.quantum_offset;
                    candidate.committed.authored_quantum = donor.committed.authored_quantum;
                    // The retained worker still owns monitor notes even when the
                    // arrangement clock restarts. Preserve them to release safely.
                    candidate.committed.live = donor.committed.live;
                    candidate.committed.hardware = donor.committed.hardware;
                    if !same_keyboard {
                        candidate.committed.live.disconnect();
                        candidate.committed.hardware.disconnect();
                    }
                }
            }
        }
    }
}
