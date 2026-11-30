//! Per-track/return/Main chain compatibility, detached tail budgeting, storage accounting, and fast-reset planning.
use super::super::*;
use super::compensation_plan::CompensationPlan;
use super::preflight::PreflightPlan;
use super::tail_alignment::{TailAlignmentInput, TailAlignmentOutcome};

mod mutable_chase;
mod route_and_suppression;
mod tail_budget;
mod timing_and_continuity;

use route_and_suppression::RouteAndSuppressionInput;
use tail_budget::TailBudgetInput;
use timing_and_continuity::TimingAndContinuityInput;

pub(super) struct ChainPlanInput<'a, 'g, 'd, 'c> {
    pub(super) groups: Option<crate::audio_candidate::groups::Transfer<'g>>,
    pub(super) demand: Option<&'a mut super::super::super::stream_demand::HandoffDemand<'d>>,
    pub(super) live: bool,
    pub(super) source_transfer: Option<&'a crate::source_effect_stage::SourceEffectTransfer>,
    pub(super) continuation: Option<&'a hex_lattice::ForeignConfigurationContinuation<'c>>,
}

pub(super) struct CommitTransferPlan {
    pub(super) clock_transfer: u8,
    pub(super) capture_epoch: u64,
    pub(super) previous_capture_epoch: u64,
    pub(super) old_loop: Option<hex_project::LoopRegion>,
    pub(super) new_loop: Option<hex_project::LoopRegion>,
    pub(super) old_floor: Option<crate::midi_compile::InteractiveOnsetFloor>,
    pub(super) arrangement_loop_cut: bool,
    pub(super) timing_changed: bool,
    pub(super) arrangement_cut: u64,
    pub(super) arrangement_cut_pass: u64,
    pub(super) cut_arrangement_mutable_gates: bool,
    pub(super) reenabled_release_receivers: [Option<usize>; SESSION_TAIL_GROUP_CAPACITY],
    pub(super) mutable_continuity_new_for_old: [usize; MAX_TRACKS],
    pub(super) mutable_retarget_new_for_old: [usize; MAX_TRACKS],
    pub(super) preserved_loop_gates: [bool; MAX_TRACKS],
    pub(super) candidate_anchor: Option<SessionClockAnchor>,
    pub(super) harmonic_import_old: [bool; MAX_TRACKS],
    pub(super) analytic_import_new_for_old: [usize; MAX_TRACKS],
    pub(super) pending_shared_chase: Option<PendingSharedChase>,
    pub(super) pending_shared_live: Option<PendingSharedLive>,
    pub(super) candidate_route_floors: [Option<BeatTime>; MAX_TRACKS],
    pub(super) report: SessionHandoffReport,
    pub(super) next_order: u64,
    pub(super) active_tail_groups: [bool; SESSION_TAIL_GROUP_CAPACITY],
    pub(super) receiver_power_off_slots: [Option<u16>; MAX_TRACKS],
    pub(super) old_track_tail_slots: [Option<usize>; MAX_TRACKS],
    pub(super) track_insert_transitions: [Option<hex_lattice::NativeInsertTransition>; MAX_TRACKS],
    pub(super) completed_foreign_suffixes: [Option<usize>; MAX_TRACKS],
    pub(super) cut_track_suffixes: [Option<usize>; MAX_TRACKS],
    pub(super) old_track_mutable_tail_slots: [Option<usize>; MAX_TRACKS],
    pub(super) cut_mutable_gateoffs: [bool; MAX_TRACKS],
    pub(super) power_off_mutable: [bool; MAX_TRACKS],
    pub(super) power_off_through_receiver: [bool; MAX_TRACKS],
    pub(super) retain_mutable_sends: [bool; MAX_TRACKS],
    pub(super) old_track_tail_metadata:
        [Option<(usize, Option<hex_lattice::StereoMatrix>)>; MAX_TRACKS],
    pub(super) old_track_tail_output_active: [bool; MAX_TRACKS],
    pub(super) return_tail_plan: ReturnEffectTailPlan,
    pub(super) reorder_cut: Option<usize>,
    pub(super) inherited_floor: Option<BeatTime>,
    pub(super) visible_state_changed: bool,
    pub(super) route_new_tail_sends: bool,
    pub(super) authored_clock_epoch: std::num::NonZeroU64,
    pub(super) hosted_effect_move:
        Option<super::super::super::hosted_track_effect_move::HostedEffectCut>,
    pub(super) midi_layout_changed: bool,
    pub(super) foreign_handoff: foreign_arrangement::Handoff,
}

impl SessionPlayback {
    pub(super) fn plan_chains_and_tails(
        &mut self,
        previous: &mut Self,
        preflight: PreflightPlan,
        comp: CompensationPlan,
        input: ChainPlanInput<'_, '_, '_, '_>,
    ) -> Result<SessionHandoffReport, SessionPlaybackError> {
        let ChainPlanInput {
            mut groups,
            demand,
            live,
            source_transfer,
            continuation,
        } = input;
        if self.can_fast_reset_handoff(previous, &preflight, &comp) {
            let has_groups = groups.is_some();
            return self.execute_fast_reset_handoff(previous, preflight, &comp, has_groups, demand);
        }
        let PreflightPlan {
            confirmed_insert,
            continuous_insert,
            main_pass_cut,
            tail_policy,
            same_base_timing,
            authored_clock_epoch,
            hosted_effect_move,
            hosted_reorder,
            foreign_handoff,
            midi_layout_changed,
            ..
        } = preflight;
        let CompensationPlan {
            first_compensation,
            planned_transfer,
            relocate,
            compatible_instrument_loop_edit,
            carried_cut,
            ..
        } = comp;
        let clock_transfer = planned_transfer.ok_or(SessionPlaybackError::LatencyLayoutChanged)?;
        let capture_epoch = self
            .capture_epoch
            .checked_add(1)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        let previous_capture_epoch = previous
            .capture_epoch
            .checked_add(1)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;

        let mut timing = self.plan_timing_and_continuity(
            previous,
            TimingAndContinuityInput {
                same_base_timing,
                live,
                compatible_instrument_loop_edit,
                carried_cut,
                foreign_handoff: &foreign_handoff,
            },
        )?;
        let chase =
            self.plan_mutable_chase_and_keyboard(previous, &mut timing, midi_layout_changed)?;
        let routes = self.plan_routes_and_suppressions(
            previous,
            &timing,
            &chase,
            RouteAndSuppressionInput {
                confirmed_insert,
                continuous_insert,
                midi_layout_changed,
                foreign_handoff: &foreign_handoff,
            },
        )?;
        let tails = self.plan_tail_budgets_and_chains(
            previous,
            &timing,
            &routes,
            TailBudgetInput {
                comp: &comp,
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
        )?;

        let timing_and_continuity::TimingAndContinuityPlan {
            old_loop,
            new_loop,
            old_floor,
            old_beat,
            arrangement_loop_cut,
            timing_changed,
            arrangement_cut,
            arrangement_cut_pass,
            cut_arrangement_mutable_gates,
            reenabled_release_receivers,
            mutable_continuity_new_for_old,
            mutable_retarget_new_for_old,
            preserved_loop_gates,
            candidate_anchor,
            candidate_floor,
            harmonic_import_old,
            analytic_import_new_for_old,
            ..
        } = timing;
        let mutable_chase::MutableChasePlan {
            pending_shared_chase,
            pending_shared_live,
            ..
        } = chase;
        let route_and_suppression::RouteAndSuppressionPlan {
            candidate_route_floors,
            report,
            source_changed,
            next_order,
            ..
        } = routes;
        let tail_budget::TailBudgetPlan {
            clock_transfer,
            active_tail_groups,
            receiver_power_off_slots,
            old_track_tail_slots,
            track_insert_transitions,
            completed_foreign_suffixes,
            cut_track_suffixes,
            old_track_mutable_tail_slots,
            cut_mutable_gateoffs,
            power_off_mutable,
            power_off_through_receiver,
            retain_mutable_sends,
            old_track_tail_metadata,
            old_track_tail_output_active,
            return_tail_plan,
            reorder_cut,
        } = tails;

        // MIDI lifecycle planning follows root owners; local audio cell ownership
        // remains independent and is restored before publication.
        for index in 0..self.route_scratch.len() {
            if self.revision.arrangement().tracks()[index]
                .midi_source_index
                .is_none()
            {
                continue;
            }
            let id = self.route_scratch[index].id;
            let Some(old) = previous.routes.iter().find(|route| route.id == id).copied() else {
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
            self.route_scratch[index].owner = match old.owner {
                RouteOwner::Session { clip, .. } | RouteOwner::SessionAudio { clip, .. }
                    if !valid_clip(clip) =>
                {
                    RouteOwner::Silence
                }
                owner => owner,
            };
            self.route_scratch[index].pending =
                old.pending.filter(|pending| match pending.target {
                    RouteTarget::Session(clip) => valid_clip(clip),
                    _ => true,
                });
        }
        if foreign_handoff.has_held_session() {
            foreign_handoff.validate_held_session_sources(previous, self)?;
        }
        self.preflight_shared_context_leases(previous)?;

        let inherited_floor = if source_changed {
            Some(old_beat)
        } else {
            candidate_floor
        };
        let visible_state_changed = self.route_scratch != previous.routes
            || previous.performance_frame != self.performance_frame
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
                active_tail_groups: &active_tail_groups,
                old_track_tail_slots: &old_track_tail_slots,
                old_track_mutable_tail_slots: &old_track_mutable_tail_slots,
                return_tail_plan: &return_tail_plan,
            },
            &mut groups,
            demand,
        )? {
            TailAlignmentOutcome::DemandOnly => return Ok(report),
            TailAlignmentOutcome::Commit {
                route_new_tail_sends,
            } => route_new_tail_sends,
        };

        let plan = CommitTransferPlan {
            clock_transfer,
            capture_epoch,
            previous_capture_epoch,
            old_loop,
            new_loop,
            old_floor,
            arrangement_loop_cut,
            timing_changed,
            arrangement_cut,
            arrangement_cut_pass,
            cut_arrangement_mutable_gates,
            reenabled_release_receivers,
            mutable_continuity_new_for_old,
            mutable_retarget_new_for_old,
            preserved_loop_gates,
            candidate_anchor,
            harmonic_import_old,
            analytic_import_new_for_old,
            pending_shared_chase,
            pending_shared_live,
            candidate_route_floors,
            report,
            next_order,
            active_tail_groups,
            receiver_power_off_slots,
            old_track_tail_slots,
            track_insert_transitions,
            completed_foreign_suffixes,
            cut_track_suffixes,
            old_track_mutable_tail_slots,
            cut_mutable_gateoffs,
            power_off_mutable,
            power_off_through_receiver,
            retain_mutable_sends,
            old_track_tail_metadata,
            old_track_tail_output_active,
            return_tail_plan,
            reorder_cut,
            inherited_floor,
            visible_state_changed,
            route_new_tail_sends,
            authored_clock_epoch,
            hosted_effect_move,
            midi_layout_changed,
            foreign_handoff,
        };
        self.commit_transfer(previous, comp, plan, groups)
    }
}
