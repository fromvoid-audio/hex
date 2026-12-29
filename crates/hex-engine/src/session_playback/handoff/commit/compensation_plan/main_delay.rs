//! Main-pass delay planning and restart/relocation finalization for `CompensationPlan`.

use super::*;

pub(super) struct CompensationFinalizeState {
    pub(super) donor_epoch_matches: bool,
    pub(super) first_compensation: bool,
    pub(super) fresh_history: Option<FreshHistory>,
    pub(super) group_route_track: Option<TrackId>,
    pub(super) verified_flat_group_faders: Option<(usize, usize)>,
    pub(super) planned_transfer: Option<u8>,
    pub(super) relocate: bool,
    pub(super) mapped_main_clock: bool,
}

pub(super) struct MainPassDelayPlanInput {
    pub(super) return_pass_latency: Option<u32>,
    pub(super) main_pass_cut: Option<hex_lattice::NativeRemovalTransition>,
    pub(super) confirmed_insert: bool,
    pub(super) force_restart: bool,
    pub(super) continuous_insert: bool,
    pub(super) mapped_main_clock: bool,
    pub(super) demand_is_none: bool,
    pub(super) old_output_latency: u32,
    pub(super) new_main_latency: u32,
    pub(super) needed_floor: u32,
}

impl SessionPlayback {
    #[inline(never)]
    pub(super) fn plan_main_pass_delay_into(
        &self,
        previous: &Self,
        input: MainPassDelayPlanInput,
        out: &mut Option<hex_lattice::MainPassDelay>,
    ) -> Result<(), SessionPlaybackError> {
        let MainPassDelayPlanInput {
            return_pass_latency,
            main_pass_cut,
            confirmed_insert,
            force_restart,
            continuous_insert,
            mapped_main_clock,
            demand_is_none,
            old_output_latency,
            new_main_latency,
            needed_floor,
        } = input;
        if let Some(latency) = return_pass_latency {
            if demand_is_none {
                if !previous.write_committed_return_main_pass(latency, out) {
                    return Err(SessionPlaybackError::DeviceRuntime);
                }
            } else {
                *out = None;
            }
            return Ok(());
        }
        if let Some(transition) = main_pass_cut {
            if !demand_is_none {
                *out = None;
                return Ok(());
            }
            let foreign_frames = transition
                .foreign_main_pass()
                .map(|(_, frames)| frames)
                .or_else(|| transition.foreign_return_pass_frames())
                .or_else(|| transition.foreign_track_pass().map(|(_, frames)| frames));
            if let Some(frames) = foreign_frames {
                if let Some(staged) =
                    self.device_transitions
                        .main_pass_delay
                        .as_ref()
                        .filter(|delay| {
                            delay.latency_frames() == needed_floor
                                || (previous.device_transitions.main_pass_delay.is_none()
                                    && delay.latency_frames() == frames)
                        })
                {
                    if staged.latency_frames() == needed_floor {
                        staged.copy_into(out);
                    } else {
                        let extra = needed_floor.saturating_sub(staged.latency_frames()) as usize;
                        if !staged.extend_into(extra, out) {
                            return Err(SessionPlaybackError::DeviceRuntime);
                        }
                    }
                } else if let Some(existing) = previous.device_transitions.main_pass_delay.as_ref()
                {
                    let extra = needed_floor.saturating_sub(existing.latency_frames()) as usize;
                    if !existing.extend_into(extra, out) {
                        return Err(SessionPlaybackError::DeviceRuntime);
                    }
                } else if !hex_lattice::MainPassDelay::zeroed_into(out, needed_floor as usize) {
                    return Err(SessionPlaybackError::DeviceRuntime);
                }
            } else if previous.device_transitions.main_pass_delay.is_none()
                && previous
                    .main_chain
                    .write_settled_main_pass_delay(transition, out)
                && out
                    .as_ref()
                    .is_some_and(|settled| settled.latency_frames() == needed_floor)
            {
                return Ok(());
            } else if let Some(existing) = previous.device_transitions.main_pass_delay.as_ref() {
                let extra = needed_floor.saturating_sub(existing.latency_frames()) as usize;
                if !existing.extend_into(extra, out) {
                    return Err(SessionPlaybackError::DeviceRuntime);
                }
            } else if !hex_lattice::MainPassDelay::zeroed_into(out, needed_floor as usize) {
                return Err(SessionPlaybackError::DeviceRuntime);
            }
            return Ok(());
        }
        if let Some(delay) = previous.device_transitions.main_pass_delay.as_ref() {
            if confirmed_insert {
                *out = None;
                return Ok(());
            }
            if !force_restart && mapped_main_clock && new_main_latency <= old_output_latency {
                if needed_floor == 0 {
                    *out = None;
                    return Ok(());
                }
                if needed_floor == delay.latency_frames() {
                    delay.copy_into(out);
                } else if needed_floor < delay.latency_frames() {
                    if !delay.shrink_into(needed_floor as usize, out) {
                        return Err(SessionPlaybackError::DeviceRuntime);
                    }
                } else {
                    let extra = (needed_floor - delay.latency_frames()) as usize;
                    if !delay.extend_into(extra, out) {
                        return Err(SessionPlaybackError::DeviceRuntime);
                    }
                }
                return Ok(());
            }
            *out = None;
            return Err(if continuous_insert {
                SessionPlaybackError::DeviceInsertNeedsConfirmation
            } else {
                SessionPlaybackError::LatencyLayoutChanged
            });
        }
        *out = None;
        Ok(())
    }

    #[inline(never)]
    pub(super) fn finalize_compensation_plan(
        &mut self,
        previous: &Self,
        preflight: &PreflightPlan,
        foreign_handoff: &foreign_arrangement::Handoff,
        input: CompensationInput<'_, '_>,
        state: CompensationFinalizeState,
    ) -> Result<CompensationPlan, SessionPlaybackError> {
        let CompensationInput {
            has_groups,
            restart,
            source_transfer,
            anchor,
            ..
        } = input;
        let &PreflightPlan {
            confirmed_insert,
            force_restart,
            continuous_insert,
            tail_policy,
            old_loop_region,
            new_loop_region,
            same_base_timing,
            authored_clock_epoch,
            tempo_cut,
            ..
        } = preflight;
        let CompensationFinalizeState {
            donor_epoch_matches,
            first_compensation,
            fresh_history,
            group_route_track,
            verified_flat_group_faders,
            planned_transfer,
            relocate,
            mapped_main_clock,
        } = state;
        if continuous_insert && relocate {
            return Err(SessionPlaybackError::DeviceInsertNeedsConfirmation);
        }
        // An ordinary reset cannot transfer a detached Return tail. A fenced
        // bounce has already baked that audio into the successor, and a
        // confirmed insert cut has already faded the predecessor (including its
        // detached Return tails) to silence.
        if relocate
            && restart != Restart::Baked
            && !confirmed_insert
            && previous
                .return_effect_tails
                .slots()
                .iter()
                .flatten()
                .any(|tail| tail.output_active && tail.return_id().is_some())
        {
            return Err(SessionPlaybackError::LatencyLayoutChanged);
        }
        // A reset cannot carry residual output from a changed Return. A
        // confirmed cut has already faded the predecessor to silence and may
        // keep a prefix with the same input clock, or cut the obsolete chain
        // (leaving `device_cut_keeps_effect_clocks` to verify surviving foreign
        // input clocks without detaching a live tail).
        let mut restart_return_prefixes = [None; hex_project::MAX_RETURN_TRACKS];
        if relocate && restart != Restart::Baked {
            let old_buses = previous.revision.arrangement().return_buses();
            let new_buses = self.revision.arrangement().return_buses();
            for (index, bus) in old_buses.iter().enumerate() {
                let old = previous
                    .return_chains
                    .get(index)
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                let successor = new_buses
                    .iter()
                    .zip(&self.return_chains)
                    .enumerate()
                    .find(|(_, (new_bus, _))| new_bus.id == bus.id);
                if confirmed_insert
                    && !has_groups
                    && !self.revision.contains_streamed_sources()
                    && !previous.revision.contains_streamed_sources()
                    && donor_epoch_matches
                    && let Some((new_index, _)) = successor
                    && self.retains_return_prefix_at_latency_cut(previous, index, new_index)
                {
                    *restart_return_prefixes
                        .get_mut(new_index)
                        .ok_or(SessionPlaybackError::DeviceRuntime)? = Some(index);
                    continue;
                }
                if bus.muted || bus.gain == 0.0 || old.committed_range_is_quiescent(0..old.len()) {
                    continue;
                }
                let can_relocate = successor.is_some_and(|(_, (new_bus, new))| {
                    (old.len() == new.len()
                        && old.configuration_matches_range(new, 0..old.len())
                        && new.can_inherit_from(old))
                        || (tail_policy.for_chain(&bus.device_chain, &new_bus.device_chain)
                            == DeviceEditTailPolicy::Cut
                            && (validate_foreign_tail_sources(self, old, 0).is_ok()
                                || (confirmed_insert && new.can_inherit_from(old))
                                || {
                                    let mut start = 0;
                                    while start < old.len().min(new.len())
                                        && old.configuration_matches_range(new, start..start + 1)
                                    {
                                        start += 1;
                                    }
                                    start > 0
                                        && start < old.len()
                                        && new.can_inherit_from_excluding_old_range(
                                            old,
                                            start..old.len(),
                                        )
                                        && validate_foreign_tail_sources(self, old, start).is_ok()
                                }))
                });
                if !can_relocate {
                    return Err(SessionPlaybackError::LatencyLayoutChanged);
                }
            }
        }
        // A restart discards compensation history and cannot take custody of
        // a proven retained foreign tail. Keep the predecessor alive instead.
        if relocate
            && previous
                .tails
                .proven_grouped
                .iter()
                .enumerate()
                .any(|(slot, proven)| {
                    *proven
                        && (previous
                            .tails
                            .output_active
                            .get(slot)
                            .copied()
                            .unwrap_or(false)
                            || previous.route_state.releases.iter().any(|release| {
                                release
                                    .location
                                    .tail_group()
                                    .is_some_and(|group| usize::from(group) == slot)
                            }))
                })
        {
            return Err(SessionPlaybackError::Arrangement(COMPENSATED_TAILS_CHANGED));
        }
        // A loop edit may carry a source effect only through the continuous
        // handoff. Its committed history belongs to the donor's running clock.
        if relocate && source_transfer.is_some() && new_loop_region != old_loop_region {
            return Err(SessionPlaybackError::LatencyLayoutChanged);
        }
        let same_periodic_timing =
            previous.periodic_tempo() == self.periodic_tempo_at(previous.clocks.arrangement_frame);
        // A confirmed effect insert can rebuild downstream delays without
        // relocating the launched clip. The generator and its gate deadlines
        // must stay on the original clock. Both reset and continuous planners
        // validate the effective Session source before committing anything.
        if foreign_handoff.has_held_session()
            && ((relocate && !(confirmed_insert && mapped_main_clock))
                || !same_base_timing
                || !same_periodic_timing
                || old_loop_region != new_loop_region)
        {
            return Err(foreign_arrangement::INCOMPATIBLE_HANDOFF);
        }
        // The planner anchors any changed periodic tempo at the current
        // performance beat. Arrangement gates stay on their validated frame
        // deadlines because the base map and both frame cursors are retained.
        let compatible_instrument_loop_edit = same_base_timing
            && new_loop_region != old_loop_region
            && foreign_handoff.keeps_loop_clock;
        // A fresh compensation epoch can start at the same running cursor
        // when the timing map and loop are unchanged.
        let running_restart =
            relocate && previous.clocks.playing && mapped_main_clock && same_periodic_timing;
        // A paused fenced device edit whose compensation layout relocates can
        // keep the exact paused cursor and surviving foreign instrument gates
        // when timing and loop scope are unchanged.
        let paused_preserved_foreign_edit = relocate
            && !previous.clocks.playing
            && self.handoff_policy.require_continuous_insert
            && foreign_handoff.requires_clock_continuity
            && !force_restart
            && source_transfer.is_none()
            && mapped_main_clock
            && same_base_timing
            && same_periodic_timing
            && old_loop_region == new_loop_region;
        let preserve_restart_clock =
            running_restart || (relocate && confirmed_insert) || paused_preserved_foreign_edit;
        // A confirmed device insert cut rebuilds local delay history at the
        // unchanged performance/arrangement cursor without altering any
        // surviving instrument's generator clock (`input_arrival_frames == 0`).
        // The foreign plan has already matched the exact instrument workers
        // and checked held gates at the cut; preserve their ledgers while the
        // new delay fills. The existing running hosted-suffix restart also
        // preserves the worker clock. An active removed effect still needs the
        // tail planner.
        let baked_foreign_clock = restart == Restart::Baked
            && running_restart
            && same_base_timing
            && old_loop_region == new_loop_region;
        // The retry after a refused native history transfer must preserve the
        // same generator ledger in stream demand and at the actual cut.
        let retained_restart = force_restart
            && foreign_handoff.requires_clock_continuity
            && ((matches!(restart, Restart::Ordinary | Restart::MidiChase) && running_restart)
                || (confirmed_insert && mapped_main_clock && same_periodic_timing))
            && foreign_handoff.retains_instrument_clocks(
                &previous.revision,
                &self.revision,
                // Pasting rebuilds the arrangement even when the instrument
                // voices and their clocks are unchanged. Only the matching
                // output and transport epoch can authorize that live onset.
                confirmed_insert || self.aux_routers.browser_audition.pending_track().is_some(),
            );
        let keep_foreign_gates = foreign_handoff.requires_clock_continuity
            && (baked_foreign_clock
                || retained_restart
                || !force_restart
                    && source_transfer.is_none()
                    && (confirmed_insert
                        || paused_preserved_foreign_edit
                        || running_restart
                            && self
                                .revision
                                .arrangement()
                                .tracks()
                                .iter()
                                .zip(previous.revision.arrangement().tracks())
                                .any(|(new, old)| {
                                    new.canonical_track_id() == old.canonical_track_id()
                                        && (appended_foreign_effect(
                                            &new.device_chain,
                                            &old.device_chain,
                                        )
                                        .is_some()
                                            || appended_foreign_effect(
                                                &old.device_chain,
                                                &new.device_chain,
                                            )
                                            .is_some_and(|removed| removed.bypassed))
                                })));
        let carried_cut =
            tempo_cut.filter(|_| planned_transfer == Some(1) && fresh_history.is_none());
        if anchor.is_some() && carried_cut.is_none() {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        let preserves_effect_origins = planned_transfer == Some(1)
            && matches!(
                fresh_history,
                None | Some(
                    FreshHistory::Track(_)
                        | FreshHistory::RoutedInstrument { .. }
                        | FreshHistory::AudioBatch { .. }
                        | FreshHistory::ColdTrack(_)
                        | FreshHistory::RemovedTrack { .. }
                )
            );
        if !self.revision.proves_delayed_effect_clocks(
            &previous.revision,
            preserves_effect_origins
                .then_some(previous.compensation.as_ref())
                .flatten()
                .map(|runtime| &runtime.delays),
            previous.clocks.authored_epoch,
            authored_clock_epoch,
            carried_cut.is_some(),
        ) {
            return Err(SessionPlaybackError::Arrangement(
                "vst3 effect tempo clock differs from the retained playback source",
            ));
        }
        if foreign_handoff.requires_clock_continuity
            && ((force_restart && !baked_foreign_clock && !retained_restart)
                || (relocate && !keep_foreign_gates)
                || (!compatible_instrument_loop_edit
                    && carried_cut.is_none()
                    && (!mapped_main_clock || !same_periodic_timing)))
        {
            return Err(foreign_arrangement::INCOMPATIBLE_HANDOFF);
        }
        // A paused cursor keeps its Arrangement beat across an edited base
        // tempo map, like the running handoff below (Pulse #4118).
        let paused_cursor = if relocate
            && !previous.clocks.playing
            && !confirmed_insert
            && !paused_preserved_foreign_edit
        {
            Some(
                if self
                    .revision
                    .session()
                    .timing()
                    .same_map(previous.revision.session().timing())
                {
                    previous.clocks.arrangement_frame
                } else {
                    candidate_arrangement_cut(
                        previous,
                        &base_timing_for(
                            self.revision.session(),
                            self.periodic_tempo_at(previous.clocks.arrangement_frame),
                        ),
                        self.loop_region(),
                    )?
                    .0
                },
            )
        } else {
            None
        };
        // A changed timing map or loop relocates a fresh audio epoch to the
        // musically equivalent frame as a Play-from.
        let running_relocate = relocate && previous.clocks.playing && !running_restart;

        Ok(CompensationPlan {
            donor_epoch_matches,
            first_compensation,
            fresh_history,
            group_route_track,
            verified_flat_group_faders,
            planned_transfer,
            relocate,
            restart_return_prefixes,
            compatible_instrument_loop_edit,
            running_restart,
            // A new oscillator does not invalidate already rendered audio
            // queued on the same timeline and signal graph.
            keep_chase_history: restart == Restart::MidiChase
                && running_restart
                && same_base_timing
                && old_loop_region == new_loop_region
                && planned_transfer == Some(1)
                && fresh_history.is_none()
                && self
                    .compensation
                    .as_ref()
                    .zip(previous.compensation.as_ref())
                    .is_some_and(|(new, old)| new.graph.compatible(&old.graph)),
            preserve_restart_clock,
            keep_foreign_gates,
            carried_cut,
            paused_cursor,
            running_relocate,
        })
    }
}
