//! Per-track/return/Main chain compatibility, detached tail budgeting, storage accounting, and fast-reset planning.
use super::super::*;
use super::compensation_plan::CompensationPlan;
use super::preflight::PreflightPlan;
use super::scratch::HandoffScratch;
use super::tail_alignment::{TailAlignmentInput, TailAlignmentOutcome};

mod mutable_chase;
mod route_and_suppression;
mod tail_budget;
mod timing_and_continuity;

pub(super) use mutable_chase::MutableChasePlan;
pub(super) use route_and_suppression::RouteAndSuppressionPlan;
pub(super) use tail_budget::TailBudgetPlan;
pub(super) use timing_and_continuity::TimingAndContinuityPlan;

use route_and_suppression::RouteAndSuppressionInput;
use tail_budget::TailBudgetInput;
use timing_and_continuity::TimingAndContinuityInput;

// Most live edits retain track order. Only reuse a slot after checking its
// unique track ID. Insertions, removals and reorders still resolve by identity.
pub(super) fn matching_route(routes: &[TrackRoute], index: usize, id: TrackId) -> Option<usize> {
    if routes.get(index).is_some_and(|route| route.id == id) {
        Some(index)
    } else {
        routes.iter().position(|route| route.id == id)
    }
}

pub(super) struct ChainPlanInput<'a, 'g, 'd, 'c> {
    pub(super) groups: Option<crate::audio_candidate::groups::Transfer<'g>>,
    pub(super) demand: Option<&'a mut super::super::super::stream_demand::HandoffDemand<'d>>,
    pub(super) live: bool,
    pub(super) source_transfer: Option<&'a crate::source_effect_stage::SourceEffectTransfer>,
    pub(super) continuation: Option<&'a hex_lattice::ForeignConfigurationContinuation<'c>>,
}

pub(super) struct CommitTransferMeta {
    pub(super) clock_transfer: u8,
    pub(super) capture_epoch: u64,
    pub(super) previous_capture_epoch: u64,
    pub(super) inherited_floor: Option<BeatTime>,
    pub(super) visible_state_changed: bool,
    pub(super) route_new_tail_sends: bool,
    pub(super) authored_clock_epoch: std::num::NonZeroU64,
    pub(super) hosted_effect_move:
        Option<super::super::super::hosted_track_effect_move::HostedEffectCut>,
    pub(super) midi_layout_changed: bool,
}

impl SessionPlayback {
    #[inline(never)]
    pub(super) fn plan_chains_and_tails(
        &mut self,
        previous: &mut Self,
        preflight: &PreflightPlan,
        comp: &CompensationPlan,
        scratch: &mut HandoffScratch,
        input: ChainPlanInput<'_, '_, '_, '_>,
    ) -> Result<SessionHandoffReport, SessionPlaybackError> {
        let ChainPlanInput {
            mut groups,
            demand,
            live,
            source_transfer,
            continuation,
        } = input;
        if self.can_fast_reset_handoff(previous, preflight, comp) {
            let has_groups = groups.is_some();
            return self.execute_fast_reset_handoff(
                previous,
                preflight,
                &scratch.foreign_handoff,
                comp,
                has_groups,
                demand,
            );
        }
        let &PreflightPlan {
            confirmed_insert,
            continuous_insert,
            main_pass_cut,
            tail_policy,
            same_base_timing,
            authored_clock_epoch,
            hosted_effect_move,
            hosted_reorder,
            midi_layout_changed,
            ..
        } = preflight;
        let &CompensationPlan {
            first_compensation,
            planned_transfer,
            relocate,
            compatible_instrument_loop_edit,
            carried_cut,
            ..
        } = comp;
        let clock_transfer = planned_transfer.ok_or(SessionPlaybackError::LatencyLayoutChanged)?;
        let capture_epoch = self
            .capture_gain
            .capture_epoch
            .checked_add(1)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        let previous_capture_epoch = previous
            .capture_gain
            .capture_epoch
            .checked_add(1)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;

        self.plan_timing_and_continuity_into(
            previous,
            TimingAndContinuityInput {
                same_base_timing,
                live,
                compatible_instrument_loop_edit,
                carried_cut,
                foreign_handoff: &scratch.foreign_handoff,
            },
            &mut scratch.timing,
        )?;
        self.plan_mutable_chase_and_keyboard_into(
            previous,
            &mut scratch.timing,
            midi_layout_changed,
            &mut scratch.chase,
        )?;
        self.plan_routes_and_suppressions_into(
            previous,
            &scratch.timing,
            &scratch.chase,
            RouteAndSuppressionInput {
                confirmed_insert,
                continuous_insert,
                midi_layout_changed,
                foreign_handoff: &scratch.foreign_handoff,
            },
            &mut scratch.drop_analytic_suppressions,
            &mut scratch.routes,
        )?;
        self.plan_tail_budgets_and_chains_into(
            previous,
            &scratch.timing,
            &scratch.routes,
            TailBudgetInput {
                comp,
                confirmed_insert,
                continuous_insert,
                main_pass_cut,
                tail_policy,
                first_compensation,
                relocate,
                hosted_effect_move,
                hosted_reorder,
                source_transfer,
                continuation,
                clock_transfer,
            },
            &mut scratch.tails,
        )?;

        let old_loop = scratch.timing.old_loop;
        let new_loop = scratch.timing.new_loop;
        let old_beat = scratch.timing.old_beat;
        let timing_changed = scratch.timing.timing_changed;
        let arrangement_cut = scratch.timing.arrangement_cut;
        let arrangement_cut_pass = scratch.timing.arrangement_cut_pass;
        let candidate_floor = scratch.timing.candidate_floor;
        let source_changed = scratch.routes.source_changed;
        let clock_transfer = scratch.tails.clock_transfer;

        // MIDI lifecycle planning follows root owners; local audio cell ownership
        // remains independent and is restored before publication.
        for index in 0..self.scratch.routes.len() {
            if self.revision.arrangement().tracks()[index]
                .midi_source_index
                .is_none()
            {
                continue;
            }
            let id = self.scratch.routes[index].id;
            let Some(old) = previous
                .route_state
                .routes
                .iter()
                .find(|route| route.id == id)
                .copied()
            else {
                continue;
            };
            let valid_clip = |clip| {
                crate::session_inventory::EffectiveSessionMidi::new(
                    self.revision.session(),
                    self.midi_admission.as_ref(),
                )
                .midi_clip(clip)
                .is_some_and(|clip| clip.track == id)
                    || self
                        .revision
                        .session()
                        .audio_clip(clip)
                        .is_some_and(|clip| clip.track == id)
            };
            self.scratch.routes[index].owner = match old.owner {
                RouteOwner::Session { clip, .. } | RouteOwner::SessionAudio { clip, .. }
                    if !valid_clip(clip) =>
                {
                    RouteOwner::Silence
                }
                owner => owner,
            };
            self.scratch.routes[index].pending =
                old.pending.filter(|pending| match pending.target {
                    RouteTarget::Session(clip) => valid_clip(clip),
                    _ => true,
                });
        }
        if scratch.foreign_handoff.has_held_session() {
            scratch
                .foreign_handoff
                .validate_held_session_sources(previous, self)?;
        }
        self.preflight_shared_context_leases(previous)?;

        let inherited_floor = if source_changed {
            Some(old_beat)
        } else {
            candidate_floor
        };
        let visible_state_changed = self.scratch.routes != previous.route_state.routes
            || previous.clocks.performance_frame != self.clocks.performance_frame
            || timing_changed;
        let route_new_tail_sends = match self.validate_detached_tails_and_demand(
            previous,
            TailAlignmentInput {
                clock_transfer,
                timing_changed,
                old_loop,
                new_loop,
                arrangement_cut,
                arrangement_cut_pass,
                visible_state_changed,
                active_tail_groups: &scratch.tails.active_tail_groups,
                old_track_tail_slots: &scratch.tails.old_track_tail_slots,
                old_track_mutable_tail_slots: &scratch.tails.old_track_mutable_tail_slots,
                return_tail_plan: &scratch.tails.return_tail_plan,
            },
            &mut groups,
            demand,
        )? {
            TailAlignmentOutcome::DemandOnly => return Ok(scratch.routes.report),
            TailAlignmentOutcome::Commit {
                route_new_tail_sends,
            } => route_new_tail_sends,
        };

        let meta = CommitTransferMeta {
            clock_transfer,
            capture_epoch,
            previous_capture_epoch,
            inherited_floor,
            visible_state_changed,
            route_new_tail_sends,
            authored_clock_epoch,
            hosted_effect_move,
            midi_layout_changed,
        };
        self.commit_transfer(previous, comp, meta, scratch, groups)
    }
}
