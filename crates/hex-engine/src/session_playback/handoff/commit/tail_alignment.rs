//! Pre-commit detached-tail group-path custody, candidate origin journaling,
//! compensated Main/Return alignment verification, and planning-only demand
//! stream enumeration.
use super::super::*;

pub(super) struct TailAlignmentInput<'a> {
    pub(super) clock_transfer: u8,
    pub(super) timing_changed: bool,
    pub(super) old_loop: Option<hex_project::LoopRegion>,
    pub(super) new_loop: Option<hex_project::LoopRegion>,
    pub(super) arrangement_cut: u64,
    pub(super) candidate_anchor: Option<SessionClockAnchor>,
    pub(super) arrangement_cut_pass: u64,
    pub(super) visible_state_changed: bool,
    pub(super) active_tail_groups: &'a [bool; SESSION_TAIL_GROUP_CAPACITY],
    pub(super) old_track_tail_slots: &'a [Option<usize>; MAX_TRACKS],
    pub(super) old_track_mutable_tail_slots: &'a [Option<usize>; MAX_TRACKS],
    pub(super) return_tail_plan: &'a ReturnEffectTailPlan,
}

pub(super) enum TailAlignmentOutcome {
    /// Planning-only demand window populated; caller returns early without
    /// mutating either playback runtime.
    DemandOnly,
    /// Alignment and custody checks succeeded; proceed to `commit_transfer`.
    Commit { route_new_tail_sends: bool },
}

impl SessionPlayback {
    /// Verify detached-tail group paths, journal candidate group origins,
    /// verify compensated Main/Return tail alignment, and populate planning
    /// `HandoffDemand` when requested. Refuses before any runtime commit.
    #[inline(never)]
    pub(super) fn validate_detached_tails_and_demand(
        &mut self,
        previous: &Self,
        input: TailAlignmentInput<'_>,
        groups: &mut Option<crate::audio_candidate::groups::Transfer<'_>>,
        demand: Option<&mut super::super::super::stream_demand::HandoffDemand<'_>>,
    ) -> Result<TailAlignmentOutcome, SessionPlaybackError> {
        let TailAlignmentInput {
            clock_transfer,
            timing_changed,
            old_loop,
            new_loop,
            arrangement_cut,
            candidate_anchor,
            arrangement_cut_pass,
            visible_state_changed,
            active_tail_groups,
            old_track_tail_slots,
            old_track_mutable_tail_slots,
            return_tail_plan,
        } = input;

        // Detached tails already contain their old track processing and fader.
        // Group routing can safely adopt them only when their complete default
        // path remains present. Refuse before transferring owners otherwise;
        // the predecessor can drain and retry without losing its tail.
        let old_graph = previous.revision.arrangement().signal_graph.as_deref();
        let new_graph = self.revision.arrangement().signal_graph.as_deref();
        let has_detached = self.scratch.releases.iter().any(|release| {
            release.location.track_index() >= self.route_state.routes.len()
                || release.location.tail_group().is_some()
        }) || old_track_tail_slots.iter().any(Option::is_some)
            || active_tail_groups.iter().any(|active| *active);
        if has_detached
            && (old_graph.is_some_and(|graph| graph.has_group_outputs())
                || new_graph.is_some_and(|graph| graph.has_group_outputs()))
        {
            let (Some(old), Some(new)) = (old_graph, new_graph) else {
                return Err(SessionPlaybackError::GroupTailRoutingBusy);
            };
            // Release banks may contain many voices on one track. Validate
            // the bounded ancestor/device path once per source owner.
            let mut checked = [None; MAX_TRACKS];
            let mut compatible = |id| {
                let Some(index) = old.track_index(id) else {
                    return false;
                };
                if previous
                    .route_state
                    .routes
                    .get(index)
                    .is_none_or(|route| route.id != id)
                {
                    return false;
                }
                let Some(slot) = checked.get_mut(index) else {
                    return false;
                };
                if let Some(result) = *slot {
                    return result;
                }
                let result = old.same_tail_path(
                    new,
                    previous.revision.arrangement(),
                    self.revision.arrangement(),
                    id,
                );
                *slot = Some(result);
                result
            };
            if self.scratch.releases.iter().any(|release| {
                (release.location.track_index() >= self.route_state.routes.len()
                    || release.location.tail_group().is_some())
                    && !compatible(release.track_id)
            }) || old_track_tail_slots
                .iter()
                .enumerate()
                .any(|(index, slot)| {
                    slot.is_some()
                        && previous
                            .route_state
                            .routes
                            .get(index)
                            .is_none_or(|route| !compatible(route.id))
                })
                || active_tail_groups.iter().enumerate().any(|(slot, active)| {
                    *active && previous.tails.track_ids[slot].is_none_or(|id| !compatible(id))
                })
            {
                return Err(SessionPlaybackError::GroupTailRoutingBusy);
            }
        }
        if let Some(groups) = groups.as_mut() {
            // Closed chain owners and compensation swaps use the same actual
            // origin journal. Analytic/instrument fanout remains unsupported.
            if !self.analytic_state.context_lease_plan.is_empty()
                || previous.mutable_instruments.iter().any(Option::is_some)
                || previous
                    .tails
                    .mutable_instruments
                    .iter()
                    .any(Option::is_some)
                || previous
                    .analytic_state
                    .retained_contexts
                    .iter()
                    .any(Option::is_some)
            {
                return Err(SessionPlaybackError::DeviceRuntime);
            }
            use crate::audio_candidate::groups::Location as L;
            return_tail_plan.plan_candidate_origins(
                groups,
                &previous.return_effect_tails,
                &previous.return_chains,
                &previous.main_chain,
            )?;
            if clock_transfer == 2 {
                let old = previous
                    .compensation
                    .as_ref()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                let graph = self
                    .revision
                    .arrangement()
                    .signal_graph
                    .as_ref()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                groups.plan_compensation_swap(old, self.compensation.as_ref(), graph)?;
            }
            for slot in 0..previous.tails.groups.len() {
                if active_tail_groups.get(slot).copied().unwrap_or(false)
                    && previous.tails.groups[slot].is_some()
                {
                    let chain = previous.tails.groups[slot]
                        .as_ref()
                        .ok_or(SessionPlaybackError::DeviceRuntime)?;
                    groups.plan(L::TailChain(slot), L::TailChain(slot), chain)?;
                }
            }
            for (index, slot) in old_track_tail_slots.iter().copied().enumerate() {
                if let Some(slot) = slot {
                    let chain = previous
                        .device_chains
                        .get(index)
                        .ok_or(SessionPlaybackError::DeviceRuntime)?;
                    groups.plan(L::TrackChain(index), L::TailChain(slot), chain)?;
                }
            }
        }
        // Pure inputs only: refuse before any commit, so the live path can
        // restart instead of leaving the old graph applied.
        // Flat tails enter Main directly, so their old suffix must already be
        // aligned there. Grouped tails enter the old track's fader output and
        // traverse its group path. They can use that path only when its whole
        // signal graph and the copied compensation history are unchanged.
        // Group-path and ancestor custody were checked above.
        let has_new_track_tail = old_track_tail_slots.iter().any(Option::is_some);
        let needs_prior_tail_proof = previous.tails.output_active.iter().any(|&active| active)
            || active_tail_groups.iter().enumerate().any(|(slot, active)| {
                *active
                    && previous
                        .tails
                        .route_sends
                        .get(slot)
                        .copied()
                        .unwrap_or(false)
            });
        let unchanged_grouped = needs_prior_tail_proof
            && !timing_changed
            && old_loop == new_loop
            && old_graph.zip(new_graph).is_some_and(|(old, new)| {
                new.has_group_outputs()
                    && old == new
                    && clock_transfer == 1
                    && self.compensation.is_some()
                    && previous.compensation.is_some()
            });
        let proven_prior_tails = unchanged_grouped
            && active_tail_groups.iter().enumerate().all(|(slot, active)| {
                !*active
                    || previous
                        .tails
                        .proven_grouped
                        .get(slot)
                        .copied()
                        .unwrap_or(false)
            });
        let detached_tails_aligned = !has_new_track_tail
            || match (
                previous.revision.arrangement().signal_graph.as_deref(),
                self.revision.arrangement().signal_graph.as_deref(),
            ) {
                (Some(old), Some(new)) => {
                    !timing_changed
                        && old_loop == new_loop
                        && old.main_input_arrival() == new.main_input_arrival()
                        && if new.has_group_outputs() {
                            old == new
                                && clock_transfer == 1
                                && self.compensation.is_some()
                                && previous.compensation.is_some()
                        } else {
                            old_track_tail_slots
                                .iter()
                                .enumerate()
                                .all(|(index, slot)| {
                                    slot.is_none()
                                        || old.detached_suffix_reaches_main_aligned(index)
                                })
                        }
                }
                _ => false,
            };
        // A flat, zero-arrival pre-Main graph gives a retained Return tail
        // the same clock as the Main input. The old tail is mixed directly
        // into Main, so it must not have any downstream Return or track feeds.
        let return_tails_aligned = || {
            !timing_changed
                && old_loop == new_loop
                && previous
                    .compensation
                    .as_ref()
                    .is_some_and(|runtime| runtime.delays.history_ready())
                && self.revision.arrangement().main_latency_frames()
                    == previous.revision.arrangement().main_latency_frames()
                && old_graph.zip(new_graph).is_some_and(|(old, new)| {
                    direct_return_tail_graph(old) && direct_return_tail_graph(new)
                })
        };
        if (self.revision.arrangement().main_latency_frames() > 0
            || previous.revision.arrangement().main_latency_frames() > 0)
            && (old_track_mutable_tail_slots.iter().any(Option::is_some)
                || !detached_tails_aligned
                || (needs_prior_tail_proof && !proven_prior_tails)
                || ((return_tail_plan.captures_bus()
                    || previous
                        .return_effect_tails
                        .slots()
                        .iter()
                        .flatten()
                        .any(|tail| tail.output_active && tail.return_id().is_some()))
                    && !return_tails_aligned()))
        {
            return Err(SessionPlaybackError::Arrangement(COMPENSATED_TAILS_CHANGED));
        }
        let route_new_tail_sends = has_new_track_tail
            && detached_tails_aligned
            && new_graph.is_some_and(|graph| graph.has_group_outputs())
            && (self.revision.arrangement().main_latency_frames() > 0
                || previous.revision.arrangement().main_latency_frames() > 0);
        if let Some(demand) = demand {
            let generation = if visible_state_changed {
                previous.route_state.generation.wrapping_add(1)
            } else {
                previous.route_state.generation
            };
            demand.window = Some(
                self.visit_stream_chunk_with_history(
                    demand.ordinary,
                    super::super::super::stream_demand::StreamChunkQuery {
                        routes: &self.scratch.routes,
                        pending_scene_follow: self
                            .retained_scene_follow(previous.route_state.pending_scene_follow),
                        anchor: candidate_anchor,
                        performance_frame: previous.clocks.performance_frame,
                        arrangement_frame: arrangement_cut,
                        route_generation: generation,
                        loop_pass: arrangement_cut_pass,
                        playing: demand.playing.unwrap_or(previous.clocks.playing),
                        maximum_frames: demand.maximum_frames,
                    },
                    &mut demand.visit,
                    if clock_transfer == 0 {
                        super::super::super::stream_demand::ScalarOriginHistory::Empty
                    } else {
                        super::super::super::stream_demand::ScalarOriginHistory::Current(previous)
                    },
                )
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?,
            );
            return Ok(TailAlignmentOutcome::DemandOnly);
        }
        Ok(TailAlignmentOutcome::Commit {
            route_new_tail_sends,
        })
    }
}
