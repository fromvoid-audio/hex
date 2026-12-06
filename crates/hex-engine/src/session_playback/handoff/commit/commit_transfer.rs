//! Irreversible candidate handoff commit: ownership transfers, DSP/delay history adoption, and state cutover.
use super::super::*;
use super::chain_and_tail_plan::CommitTransferMeta;
use super::compensation_plan::CompensationPlan;
use super::scratch::HandoffScratch;

mod stages;

#[inline(never)]
fn adopt_main_pass_delay(
    dst: &mut Option<hex_lattice::MainPassDelay>,
    src: &mut Option<hex_lattice::MainPassDelay>,
) {
    if src.is_none() {
        *dst = None;
    } else {
        std::mem::swap(dst, src);
        *src = None;
    }
}

impl SessionPlayback {
    #[inline(never)]
    pub(super) fn commit_transfer(
        &mut self,
        previous: &mut Self,
        comp: &CompensationPlan,
        meta: CommitTransferMeta,
        scratch: &mut HandoffScratch,
        groups: Option<crate::audio_candidate::groups::Transfer<'_>>,
    ) -> Result<SessionHandoffReport, SessionPlaybackError> {
        let &CompensationPlan { carried_cut, .. } = comp;
        let CommitTransferMeta {
            clock_transfer,
            capture_epoch,
            previous_capture_epoch,
            inherited_floor,
            visible_state_changed,
            route_new_tail_sends,
            authored_clock_epoch,
            hosted_effect_move,
            midi_layout_changed,
        } = meta;
        let arrangement_loop_cut = scratch.timing.arrangement_loop_cut;
        let arrangement_cut = scratch.timing.arrangement_cut;
        let arrangement_cut_pass = scratch.timing.arrangement_cut_pass;
        let reenabled_release_receivers = &scratch.timing.reenabled_release_receivers;
        let mutable_continuity_new_for_old = &scratch.timing.mutable_continuity_new_for_old;
        let mutable_retarget_new_for_old = &scratch.timing.mutable_retarget_new_for_old;
        let preserved_loop_gates = &mut scratch.timing.preserved_loop_gates;
        let harmonic_import_old = &scratch.timing.harmonic_import_old;
        let analytic_import_new_for_old = &scratch.timing.analytic_import_new_for_old;
        let active_tail_groups = &scratch.tails.active_tail_groups;
        let old_track_tail_slots = &scratch.tails.old_track_tail_slots;
        let old_track_mutable_tail_slots = &scratch.tails.old_track_mutable_tail_slots;
        let return_tail_plan = &scratch.tails.return_tail_plan;
        let old_clock = previous.timing_view();
        // All capacity/timing planning is complete. Runtime inheritance below
        // may partially mutate candidate state before returning an error, so it
        // permanently consumes this candidate's single admission opportunity.
        self.handoff_policy.candidate_admission_open = false;

        for (slot, receiver) in reenabled_release_receivers.iter().copied().enumerate() {
            if let Some(index) = receiver {
                let tail = previous.tails.mutable_instruments[slot]
                    .as_ref()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                self.mutable_instruments[index]
                    .as_mut()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?
                    .inherit_from(&tail.runtime)
                    .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
            }
        }
        for (old_index, new_index) in analytic_import_new_for_old.iter().copied().enumerate() {
            if new_index == usize::MAX {
                continue;
            }
            if harmonic_import_old[old_index] {
                let target = self
                    .mutable_instruments
                    .get_mut(new_index)
                    .and_then(Option::as_mut)
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                super::super::super::harmonic_import::adopt(
                    previous,
                    old_index,
                    &mut self.spans,
                    target,
                )?;
            } else {
                if !Self::analytic_import_plan(
                    previous,
                    old_index,
                    &self.revision,
                    new_index,
                    &old_clock,
                    &mut self.spans,
                    &mut self.analytic_state.analytic_import,
                )? {
                    return Err(SessionPlaybackError::DeviceRuntime);
                }
                let plan = &self.analytic_state.analytic_import;
                self.mutable_instruments
                    .get_mut(new_index)
                    .and_then(Option::as_mut)
                    .ok_or(SessionPlaybackError::DeviceRuntime)?
                    .import_analytic(&plan.seeds[..plan.len], &plan.proofs[..plan.len])
                    .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
            }
        }
        for (old_index, new_index) in mutable_continuity_new_for_old.iter().copied().enumerate() {
            if new_index == usize::MAX {
                continue;
            }
            // Earlier stages only planned scratch state; these exact donor
            // ledgers, routes, revision and admitted envelopes are still intact.
            let loop_plan = if arrangement_loop_cut
                && previous.clocks.playing
                && carried_cut.is_none()
                && arrangement_cut == previous.clocks.arrangement_frame
                && arrangement_cut_pass == previous.clocks.arrangement_loop_pass
            {
                loop_gate_continuation::plan(previous, self, old_index, new_index)
            } else {
                None
            };
            let old_runtime = previous
                .mutable_instruments
                .get(old_index)
                .and_then(Option::as_ref)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let new_runtime = self
                .mutable_instruments
                .get_mut(new_index)
                .and_then(Option::as_mut)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            new_runtime
                .inherit_from(old_runtime)
                .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
            if let Some(plan) = loop_plan {
                plan.apply(new_runtime);
                preserved_loop_gates[old_index] = true;
            }
        }
        for (old_index, new_index) in mutable_retarget_new_for_old.iter().copied().enumerate() {
            if new_index == usize::MAX {
                continue;
            }
            let old_runtime = previous
                .mutable_instruments
                .get(old_index)
                .and_then(Option::as_ref)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let new_route = self
                .route_state
                .routes
                .get(new_index)
                .ok_or(SessionPlaybackError::UnknownTrack)?;
            let proof = self
                .revision
                .session()
                .mutable_history_retarget(new_route.id)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let new_runtime = self
                .mutable_instruments
                .get_mut(new_index)
                .and_then(Option::as_mut)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            new_runtime
                .retarget_from(old_runtime, proof)
                .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
        }

        // Actual retained owners, including unused prefix Vec capacity and both
        // transactional twins, must fit the existing complete runtime budget.
        let mut retained_bytes = return_tail_plan
            .retained_storage_bytes(
                &previous.return_effect_tails,
                &previous.return_chains,
                &previous.main_chain,
            )
            .ok_or(SessionPlaybackError::ReleaseBankFull)?;
        for (slot, active) in active_tail_groups.iter().copied().enumerate() {
            if active {
                if let Some(chain) = &previous.tails.groups[slot] {
                    retained_bytes = retained_bytes
                        .checked_add(
                            chain
                                .accounted_storage_bytes()
                                .ok_or(SessionPlaybackError::ReleaseBankFull)?,
                        )
                        .ok_or(SessionPlaybackError::ReleaseBankFull)?;
                }
                if let Some(tail) = &previous.tails.mutable_instruments[slot] {
                    retained_bytes = retained_bytes
                        .checked_add(
                            tail.runtime
                                .accounted_storage_bytes()
                                .ok_or(SessionPlaybackError::ReleaseBankFull)?,
                        )
                        .ok_or(SessionPlaybackError::ReleaseBankFull)?;
                }
            }
        }
        for (index, slot) in old_track_tail_slots.iter().enumerate() {
            if slot.is_some() {
                retained_bytes = retained_bytes
                    .checked_add(
                        previous.device_chains[index]
                            .accounted_storage_bytes()
                            .ok_or(SessionPlaybackError::ReleaseBankFull)?,
                    )
                    .ok_or(SessionPlaybackError::ReleaseBankFull)?;
            }
        }
        for (index, slot) in old_track_mutable_tail_slots.iter().enumerate() {
            if slot.is_some()
                && let Some(runtime) = &previous.mutable_instruments[index]
            {
                retained_bytes = retained_bytes
                    .checked_add(
                        runtime
                            .accounted_storage_bytes()
                            .ok_or(SessionPlaybackError::ReleaseBankFull)?,
                    )
                    .ok_or(SessionPlaybackError::ReleaseBankFull)?;
            }
        }
        // A zero-current-latency candidate can acquire the donor's larger
        // clock owner. Charge the actual post-handoff owner before any moves;
        // the zero-plan graph was already charged by the candidate inventory.
        let current_clock_bytes = self
            .compensation
            .as_ref()
            .map_or_else(
                || {
                    self.revision
                        .arrangement()
                        .signal_graph
                        .as_ref()
                        .map_or(Some(0), |graph| graph.table_bytes())
                },
                |runtime| runtime.storage_bytes(),
            )
            .ok_or(SessionPlaybackError::ReleaseBankFull)?;
        let adopted_clock_bytes = if clock_transfer == 2 {
            previous
                .compensation
                .as_ref()
                .and_then(|runtime| {
                    self.revision
                        .arrangement()
                        .signal_graph
                        .as_ref()
                        .and_then(|graph| runtime.storage_bytes_with_graph(graph))
                })
                .ok_or(SessionPlaybackError::ReleaseBankFull)?
        } else {
            current_clock_bytes
        };
        if self
            .accounted_runtime_storage_bytes()
            .and_then(|bytes| bytes.checked_sub(current_clock_bytes))
            .and_then(|bytes| bytes.checked_add(adopted_clock_bytes))
            .and_then(|bytes| bytes.checked_add(retained_bytes))
            .and_then(|bytes| bytes.checked_add(std::mem::size_of::<ReturnEffectTailPlan>()))
            .is_none_or(|bytes| bytes > MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES)
        {
            return Err(SessionPlaybackError::ReleaseBankFull);
        }
        // Stage shared-context leases before moving any owner. The Return plan
        // validates every destination below; owner moves then use only these
        // prevalidated private indices.
        self.stage_shared_context_leases(previous)?;
        return_tail_plan.validate_commit(
            &self.return_effect_tails,
            &previous.return_effect_tails,
            &previous.return_chains,
            previous.revision.arrangement().return_buses(),
        )?;
        // Capture THEN-current committed targets before any owned transfer.
        // These donor buffers are inactive staging while attached; an earlier
        // successful capture changes no audio/history/ownership if a later one
        // refuses. Existing detached tails keep their already-frozen values.
        for (old_index, slot) in old_track_mutable_tail_slots.iter().enumerate() {
            if slot.is_some() {
                previous
                    .mutable_instruments
                    .get_mut(old_index)
                    .and_then(Option::as_mut)
                    .ok_or(SessionPlaybackError::MutableInstrumentRuntime)?
                    .capture_tail_parameters()
                    .map_err(|error| error.render_error())?;
            }
        }
        self.commit_transfer_owned_histories(
            previous,
            comp,
            CommitTransferMeta {
                clock_transfer,
                capture_epoch,
                previous_capture_epoch,
                inherited_floor,
                visible_state_changed,
                route_new_tail_sends,
                authored_clock_epoch,
                hosted_effect_move,
                midi_layout_changed,
            },
            scratch,
            groups,
        )
    }
}
