//! Irreversible candidate handoff commit: ownership transfers, DSP/delay history adoption, and state cutover.
use super::super::*;
use super::chain_and_tail_plan::CommitTransferMeta;
use super::compensation_plan::CompensationPlan;
use super::scratch::HandoffScratch;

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
        let ends_verified_group_history = |index| comp.ends_verified_group_history(index);
        let &CompensationPlan {
            fresh_history,
            group_route_track,
            verified_flat_group_faders,
            carried_cut,
            ..
        } = comp;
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
        let old_loop = scratch.timing.old_loop;
        let new_loop = scratch.timing.new_loop;
        let old_floor = scratch.timing.old_floor;
        let arrangement_loop_cut = scratch.timing.arrangement_loop_cut;
        let timing_changed = scratch.timing.timing_changed;
        let arrangement_cut = scratch.timing.arrangement_cut;
        let arrangement_cut_pass = scratch.timing.arrangement_cut_pass;
        let cut_arrangement_mutable_gates = scratch.timing.cut_arrangement_mutable_gates;
        let reenabled_release_receivers = &scratch.timing.reenabled_release_receivers;
        let mutable_continuity_new_for_old = &scratch.timing.mutable_continuity_new_for_old;
        let mutable_retarget_new_for_old = &scratch.timing.mutable_retarget_new_for_old;
        let preserved_loop_gates = &mut scratch.timing.preserved_loop_gates;
        let candidate_anchor = scratch.timing.candidate_anchor;
        let harmonic_import_old = &scratch.timing.harmonic_import_old;
        let analytic_import_new_for_old = &scratch.timing.analytic_import_new_for_old;
        let pending_shared_chase = scratch.chase.pending_shared_chase;
        let pending_shared_live = scratch.chase.pending_shared_live;
        let candidate_route_floors = &scratch.routes.candidate_route_floors;
        let next_order = scratch.routes.next_order;
        let active_tail_groups = &scratch.tails.active_tail_groups;
        let receiver_power_off_slots = &scratch.tails.receiver_power_off_slots;
        let old_track_tail_slots = &scratch.tails.old_track_tail_slots;
        let track_insert_transitions = &scratch.tails.track_insert_transitions;
        let completed_foreign_suffixes = &scratch.tails.completed_foreign_suffixes;
        let cut_track_suffixes = &scratch.tails.cut_track_suffixes;
        let old_track_mutable_tail_slots = &scratch.tails.old_track_mutable_tail_slots;
        let cut_mutable_gateoffs = &scratch.tails.cut_mutable_gateoffs;
        let power_off_mutable = &scratch.tails.power_off_mutable;
        let power_off_through_receiver = &scratch.tails.power_off_through_receiver;
        let retain_mutable_sends = &scratch.tails.retain_mutable_sends;
        let old_track_tail_metadata = &scratch.tails.old_track_tail_metadata;
        let old_track_tail_output_active = &scratch.tails.old_track_tail_output_active;
        let return_tail_plan = &scratch.tails.return_tail_plan;
        let reorder_cut = scratch.tails.reorder_cut;
        let foreign_handoff = &scratch.foreign_handoff;
        let retained = &mut scratch.retained;
        let retained_live = &mut scratch.retained_live;
        let old_clock = previous.timing_view();
        let sample_rate = self.revision.arrangement().sample_rate();
        let old_graph = previous.revision.arrangement().signal_graph.as_deref();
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
        // All admission/storage and source-lease checks precede destructive
        // owned-history transfers. The donor remains audibly untouched on refusal.
        for (new_index, bus) in self
            .revision
            .arrangement()
            .return_buses()
            .iter()
            .enumerate()
        {
            let Some(old_index) = previous
                .revision
                .arrangement()
                .return_buses()
                .iter()
                .position(|old_bus| old_bus.id == bus.id)
            else {
                continue;
            };
            if let (Some(candidate), Some(old)) = (
                self.return_chains.get_mut(new_index),
                previous.return_chains.get_mut(old_index),
            ) {
                return_tail_plan.transfer_bus_history(new_index, candidate, old)?;
            }
        }
        let faded_instrument_track = self
            .device_transitions
            .native_removal
            .and_then(|pending| pending.faded_instrument_track(previous));
        for (old_index, _) in previous.route_state.routes.iter().enumerate() {
            // These staged cuts end the predecessor DSP. Keep its history
            // with the old graph for control-side retirement.
            if ends_verified_group_history(old_index) || reorder_cut == Some(old_index) {
                continue;
            }
            let old_route =
                effective_midi_route(&previous.revision, &previous.route_state.routes, old_index)?;
            if faded_instrument_track == Some(old_route.id) {
                continue;
            }
            if let Some(new_index) = self
                .route_state
                .routes
                .iter()
                .position(|new_route| new_route.id == old_route.id)
                && let (Some(candidate), Some(old)) = (
                    self.device_chains.get_mut(new_index),
                    previous.device_chains.get_mut(old_index),
                )
            {
                let excluded_old_range = if old_track_tail_slots
                    .get(old_index)
                    .copied()
                    .flatten()
                    .is_some()
                {
                    let old_track = previous
                        .revision
                        .arrangement()
                        .tracks()
                        .get(old_index)
                        .ok_or(SessionPlaybackError::UnknownTrack)?;
                    let suffix_start =
                        tail_runtime_suffix_start(old, old_track.instrument_position())?;
                    Some(suffix_start..old.len())
                } else if let Some(start) = cut_track_suffixes.get(old_index).copied().flatten() {
                    let suffix_start = tail_runtime_suffix_start(old, start)?;
                    Some(suffix_start..old.len())
                } else {
                    None
                };
                if let Some(range) = excluded_old_range {
                    candidate
                        .transfer_history_excluding_old_range(old, range)
                        .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
                } else if let Some(start) =
                    completed_foreign_suffixes.get(old_index).copied().flatten()
                {
                    candidate
                        .transfer_history_with_completed_foreign_range(old, start..old.len())
                        .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
                } else if let Some(transition) =
                    track_insert_transitions.get(old_index).copied().flatten()
                {
                    candidate.transfer_history_with_native_insert_from(old, transition);
                } else {
                    candidate.transfer_history_from(old);
                }
            }
        }
        if let Some(movement) = hosted_effect_move {
            let (new_clock, old_clock) = self
                .compensation
                .as_mut()
                .zip(previous.compensation.as_ref())
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            new_clock
                .transfer_hosted_effect_clock_from(
                    old_clock,
                    movement.source,
                    movement.destination,
                    movement.clock,
                )
                .map_err(|_| SessionPlaybackError::LatencyLayoutChanged)?;
        }
        // The bypassed track saw no instrument signal. Its ordinary history
        // transfer above cannot supply the detached suffix's committed state.
        for (slot, receiver) in reenabled_release_receivers.iter().copied().enumerate() {
            if let Some(index) = receiver {
                let tail = previous.tails.groups[slot]
                    .as_mut()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                self.device_chains[index].transfer_history_from(tail);
            }
        }
        return_tail_plan.apply_carry(
            &mut self.return_effect_tails,
            &mut previous.return_effect_tails,
        )?;
        return_tail_plan.capture_buses(
            &mut self.return_effect_tails,
            &mut previous.return_chains,
            previous.revision.arrangement().return_buses(),
        )?;
        return_tail_plan.capture_main(
            &mut self.return_effect_tails,
            &mut self.main_chain,
            &mut previous.main_chain,
        )?;
        for slot in 0..previous.tails.groups.len() {
            if active_tail_groups.get(slot).copied().unwrap_or(false)
                && previous.tails.groups[slot].is_some()
                && let (Some(candidate), Some(previous_group)) = (
                    self.tails.groups.get_mut(slot),
                    previous.tails.groups.get_mut(slot),
                )
            {
                std::mem::swap(candidate, previous_group);
                self.tails.track_ids[slot] = previous.tails.track_ids[slot];
                self.tails.route_sends[slot] = previous.tails.route_sends[slot];
                self.tails.has_route_sends |= self.tails.route_sends[slot];
                self.tails.proven_grouped[slot] = previous.tails.proven_grouped[slot];
                if let (Some(candidate_active), Some(previous_active)) = (
                    self.tails.output_active.get_mut(slot),
                    previous.tails.output_active.get(slot).copied(),
                ) {
                    *candidate_active = previous_active;
                }
                if let (Some(candidate_scratch), Some(previous_scratch)) = (
                    self.tails.output_scratch.get_mut(slot),
                    previous.tails.output_active.get(slot).copied(),
                ) {
                    *candidate_scratch = previous_scratch;
                }
                if let (Some(candidate_mix), Some(previous_mix)) = (
                    self.tails.mixes.get_mut(slot),
                    previous.tails.mixes.get(slot).copied(),
                ) {
                    *candidate_mix = previous_mix;
                }
                if let (Some(candidate_start), Some(previous_start)) = (
                    self.tails.suffix_starts.get_mut(slot),
                    previous.tails.suffix_starts.get(slot).copied(),
                ) {
                    *candidate_start = previous_start;
                }
                if let (Some(candidate_matrix), Some(previous_matrix)) = (
                    self.tails.suffix_matrices.get_mut(slot),
                    previous.tails.suffix_matrices.get(slot).copied(),
                ) {
                    *candidate_matrix = previous_matrix;
                }
                if previous
                    .tails
                    .mutable_instruments
                    .get(slot)
                    .and_then(Option::as_ref)
                    .is_some_and(|tail| !tail.committed_is_quiescent())
                    && let (Some(candidate), Some(previous_tail)) = (
                        self.tails.mutable_instruments.get_mut(slot),
                        previous.tails.mutable_instruments.get_mut(slot),
                    )
                {
                    std::mem::swap(candidate, previous_tail);
                }
            }
        }
        for (old_index, slot) in old_track_tail_slots.iter().copied().enumerate() {
            if let Some(slot) = slot
                && let (Some(candidate), Some(old_chain)) = (
                    self.tails.groups.get_mut(slot),
                    previous.device_chains.get_mut(old_index),
                )
                && candidate.is_none()
            {
                let suffix_start = old_track_tail_metadata
                    .get(old_index)
                    .copied()
                    .flatten()
                    .map(|(start, _)| start);
                self.tails.proven_grouped[slot] = route_new_tail_sends
                    && suffix_start.is_some_and(|start| {
                        start < old_chain.len()
                            && old_chain
                                .storage_view()
                                .entries()
                                .skip(start)
                                .all(|entry| entry.foreign_processor().is_some())
                    })
                    && !self.scratch.releases.iter().any(|release| {
                        release
                            .location
                            .tail_group()
                            .is_some_and(|group| usize::from(group) == slot)
                    });
                old_chain.begin_output_tail();
                *candidate = Some(std::mem::replace(
                    old_chain,
                    hex_lattice::NativeRuntimeChain::empty(),
                ));
                self.tails.track_ids[slot] = previous
                    .route_state
                    .routes
                    .get(old_index)
                    .map(|route| route.id);
                self.tails.route_sends[slot] = route_new_tail_sends
                    && old_graph
                        .and_then(|graph| graph.tracks.get(old_index))
                        .is_some_and(|track| {
                            !track.sends.is_empty() || !track.audio_feeds.is_empty()
                        });
                self.tails.has_route_sends |= self.tails.route_sends[slot];
                if let (Some(active), Some(prepared_active)) = (
                    self.tails.output_active.get_mut(slot),
                    old_track_tail_output_active.get(old_index).copied(),
                ) {
                    *active = prepared_active;
                    if let Some(scratch) = self.tails.output_scratch.get_mut(slot) {
                        *scratch = prepared_active;
                    }
                }
                if let (Some(tail_mix), Some(old_track)) = (
                    self.tails.mixes.get_mut(slot),
                    previous.revision.arrangement().tracks().get(old_index),
                ) {
                    *tail_mix = gain_recording::detached_mix(
                        previous,
                        old_track,
                        old_index,
                        previous.clocks.arrangement_frame,
                    );
                }
                if let (Some(start), Some((suffix_start, _))) = (
                    self.tails.suffix_starts.get_mut(slot),
                    old_track_tail_metadata.get(old_index).copied().flatten(),
                ) {
                    *start = suffix_start;
                }
                if let (Some(matrix), Some((_, suffix_matrix))) = (
                    self.tails.suffix_matrices.get_mut(slot),
                    old_track_tail_metadata.get(old_index).copied().flatten(),
                ) {
                    *matrix = suffix_matrix;
                }
            }
        }
        for (old_index, slot) in old_track_mutable_tail_slots.iter().copied().enumerate() {
            let Some(slot) = slot else {
                continue;
            };
            let track_id = previous
                .route_state
                .routes
                .get(old_index)
                .map(|route| route.id);
            if let (Some(candidate), Some(track_id)) =
                (self.tails.mutable_instruments.get_mut(slot), track_id)
                && candidate.is_none()
                && let Some(mut old_runtime) = previous
                    .mutable_instruments
                    .get_mut(old_index)
                    .and_then(Option::take)
            {
                if cut_mutable_gateoffs
                    .get(old_index)
                    .copied()
                    .unwrap_or(false)
                {
                    old_runtime.cut_gate_deadlines_at(previous.clocks.performance_frame);
                }
                let sends = if retain_mutable_sends[old_index] {
                    let arrangement = previous.revision.arrangement();
                    let track = arrangement
                        .tracks()
                        .get(old_index)
                        .ok_or(SessionPlaybackError::UnknownTrack)?;
                    crate::mutable_instrument::DetachedSourceSends::from_track(
                        track,
                        arrangement.return_buses(),
                    )
                    .ok_or(SessionPlaybackError::DeviceRuntime)?
                } else {
                    Default::default()
                };
                let mut tail = MutableInstrumentTail::new(
                    track_id,
                    old_runtime,
                    sends,
                    power_off_mutable[old_index].then_some(sample_rate),
                );
                if power_off_through_receiver[old_index] {
                    let track = &previous.revision.arrangement().tracks()[old_index];
                    tail = tail.with_power_off_receiver(track.instrument_output_gain);
                    // The existing group bank reserves this slot. No downstream
                    // DSP is moved out of the active receiver.
                    self.tails.groups[slot] = Some(hex_lattice::NativeRuntimeChain::empty());
                }
                *candidate = Some(tail);
            }
        }
        self.tails
            .receiver_power_off_slots
            .copy_from_slice(receiver_power_off_slots);
        for (index, route) in self.scratch.routes.iter().enumerate() {
            let old_index = previous
                .route_state
                .routes
                .get(index)
                .filter(|old| old.id == route.id)
                .map(|_| index)
                .or_else(|| {
                    previous
                        .route_state
                        .routes
                        .iter()
                        .position(|old| old.id == route.id)
                });
            if let Some(old_index) = old_index {
                if let Some((outgoing, incoming)) = verified_flat_group_faders
                    && (old_index == outgoing || old_index == incoming)
                {
                    let arrangement = self.revision.arrangement();
                    let fader = &mut self.route_state.track_faders[index];
                    let gain = arrangement.tracks()[index].mix().channel_gain();
                    if old_index == incoming {
                        // Fade the new post-device output once. The leaf fader
                        // is upstream of the Group's DSP on entry.
                        fader.follow([0.0; 2]);
                        fader.retarget(gain, arrangement.sample_rate());
                    } else {
                        // The old output is no longer the route's final fader.
                        fader.follow(gain);
                    }
                    continue;
                }
                self.route_state.track_faders[index] = previous.route_state.track_faders[old_index];
                let old_track = &previous.revision.arrangement().tracks()[old_index];
                let track = &self.revision.arrangement().tracks()[index];
                let rate = self.revision.arrangement().sample_rate();
                let ordinary_track = old_track.source_id.is_none() && track.source_id.is_none();
                if track.mix().muted() {
                    self.route_state.track_faders[index].clear_mute();
                } else if previous.clocks.playing && ordinary_track {
                    if old_track.mix().muted() {
                        // Ramp newly unmuted tracks smoothly from silence over 5 ms.
                        self.route_state.track_faders[index].begin_unmute(rate);
                    } else {
                        self.route_state.track_faders[index].cancel_mute(rate);
                    }
                } else {
                    self.route_state.track_faders[index].clear_mute();
                }
                if !track.has_gain_automation() {
                    let gain = track.mix().channel_gain();
                    if self
                        .device_transitions
                        .native_removal
                        .is_some_and(|pending| pending.faded_track(previous, route.id))
                    {
                        self.route_state.track_faders[index].cancel_removal(gain, rate);
                    } else {
                        self.route_state.track_faders[index].retarget(gain, rate);
                    }
                } else if previous.clocks.playing
                    && self
                        .revision
                        .gain_recording_track()
                        .is_none_or(|recording| track.canonical_track_id() != Some(recording))
                    && (!old_track.has_gain_automation()
                        || old_track.gain_envelope != track.gain_envelope
                        || old_track.mix().channel_gain() != track.mix().channel_gain())
                {
                    self.route_state.track_faders[index].begin_automation_handoff(rate);
                }
            }
        }
        std::mem::swap(&mut self.route_state.routes, &mut self.scratch.routes);
        self.analytic_state
            .analytic_continuations
            .copy_from_slice(&self.scratch.analytic_continuations);
        std::mem::swap(&mut self.route_state.releases, &mut self.scratch.releases);
        self.route_state.release_order = next_order;
        self.scratch.release_order = next_order;
        std::mem::swap(
            &mut self.route_state.suppressions,
            &mut self.scratch.suppressions,
        );
        self.clocks.performance_frame = previous.clocks.performance_frame;
        self.route_state.pending_scene_follow =
            previous.route_state.pending_scene_follow.filter(|follow| {
                matches!(
                    self.revision
                        .session()
                        .scene_follow_action(follow.source_scene),
                    Some(hex_project::SceneFollowAction::NextScene { .. })
                ) && self
                    .revision
                    .session()
                    .scene_cell_range(follow.next_scene)
                    .is_some()
            });
        self.clocks.arrangement_frame = arrangement_cut;
        self.clocks.arrangement_loop_pass = arrangement_cut_pass;
        self.clocks.interactive_start_frame = previous.clocks.interactive_start_frame;
        self.clocks.interactive_onset_floor = old_floor;
        self.route_state.pending_shared_chase = pending_shared_chase;
        self.route_state.pending_shared_live = pending_shared_live;
        self.clocks.playing = previous.clocks.playing;
        // Streamed voices continuing the same source position keep their
        // page-miss fade across the replacement (`crate::stream_miss_fade`).
        self.aux_routers.stream_miss_fades = previous.aux_routers.stream_miss_fades;
        // Preparing the first live input can activate a stopped candidate
        // before this donor has ever monitored. Preserve that admission as
        // well as existing release intent when a later edit removes the input.
        self.handoff_policy.monitor_source_releases |=
            previous.handoff_policy.monitor_source_releases;
        if previous.stopped_input_has_history() {
            self.handoff_policy.stopped_input = previous.handoff_policy.stopped_input;
        }
        self.capture_gain.capture_epoch = capture_epoch;
        previous.capture_gain.capture_epoch = previous_capture_epoch;
        self.clocks.authored_epoch = authored_clock_epoch;
        self.clocks.anchor = candidate_anchor;
        self.clocks.historical_floor = inherited_floor;
        self.clocks
            .route_historical_floors
            .copy_from_slice(candidate_route_floors);
        self.route_state.generation = if visible_state_changed {
            previous.route_state.generation.wrapping_add(1)
        } else {
            previous.route_state.generation
        };
        if clock_transfer == GROUP_ROUTE_HISTORY_TRANSFER {
            let (candidate, old) = self
                .compensation
                .as_mut()
                .zip(previous.compensation.as_ref())
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            candidate
                .copy_group_route_history_from(
                    old,
                    group_route_track.ok_or(SessionPlaybackError::DeviceRuntime)?,
                )
                .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
        } else if clock_transfer == 3 {
            if let (Some(candidate), Some(old)) = (&mut self.compensation, &previous.compensation) {
                candidate
                    .copy_removed_send_clock_from(old)
                    .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
            }
        } else if clock_transfer == 1 {
            if let (Some(candidate), Some(old)) = (&mut self.compensation, &previous.compensation) {
                candidate
                    .copy_from(old, fresh_history)
                    .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
            }
        } else if clock_transfer == 2 {
            self.swap_compensation_owner(previous)?;
        }

        // All refusal checks precede these scalar ledger cuts. Keep each old
        // runtime/DSP owner, including tails from earlier publications; release
        // only proofs whose exact clip has become inactive in the candidate.
        let mute_changes = shared_sources::contributor_mute_changes(previous, self);
        let revision = &self.revision;
        let disconnected = shared_sources::disconnected_contributors(&previous.revision, revision);
        // Ordinary onset suppressions cannot shorten a held gate. Check for
        // admitted cuts once instead of searching the whole list for each proof.
        let has_gate_cutoffs = self
            .route_state
            .suppressions
            .iter()
            .any(|entry| entry.gate_cutoff_frame().is_some());
        let release_live_input = previous
            .live_input
            .computer_keyboard
            .as_ref()
            .filter(|keyboard| keyboard.is_source_input())
            .and_then(|old| {
                let preserved = self
                    .live_input
                    .computer_keyboard
                    .as_ref()
                    .is_some_and(|new| {
                        new.requests_preservation_from(old) && new.can_preserve_from(old)
                    });
                (!preserved).then(|| old.source_input_id()).flatten()
            });
        for runtime in self.mutable_instruments.iter_mut().flatten().chain(
            self.tails
                .mutable_instruments
                .iter_mut()
                .flatten()
                .filter(|tail| !tail.is_powering_off())
                .map(|tail| &mut tail.runtime),
        ) {
            if let Some(input) = release_live_input {
                runtime.request_live_input_release(input);
            }
            retained.fill(None);
            retained_live.fill(None);
            for (index, change) in mute_changes.iter().enumerate() {
                if let Some((track, muted)) = change
                    && runtime.retarget_authored_contributor(
                        *track,
                        *muted,
                        revision.arrangement().sample_rate(),
                    )
                    && *muted
                {
                    retained[index] = Some(*track);
                }
                if let Some((track, muted)) = change
                    && release_live_input.is_none()
                    && runtime.retarget_live_contributor(
                        *track,
                        *muted,
                        revision.arrangement().sample_rate(),
                    )
                    && *muted
                {
                    retained_live[index] = Some(*track);
                }
            }
            shared_sources::release_disconnected_contributors(
                runtime,
                &disconnected,
                retained,
                retained_live,
                previous.clocks.performance_frame,
            );
            runtime.reconcile_gate_deadlines_at(previous.clocks.performance_frame, |signature| {
                let key = signature.key();
                let arrangement_key = || {
                    previous
                        .route_state
                        .routes
                        .iter()
                        .position(|route| route.id == key.track)
                        .is_some_and(|index| {
                            effective_midi_route(
                                &previous.revision,
                                &previous.route_state.routes,
                                index,
                            )
                            .is_ok_and(|route| route.owner == RouteOwner::Arrangement)
                        })
                };
                if revision.midi_clip_inactive(key.track, key.clip)
                    || revision.midi_note_inactive(key.clip, key.note)
                    || (cut_arrangement_mutable_gates
                        && arrangement_key()
                        && !previous
                            .route_state
                            .routes
                            .iter()
                            .position(|route| route.id == key.track)
                            .is_some_and(|index| preserved_loop_gates[index]))
                    || (!timing_changed
                        && old_loop == new_loop
                        && !midi_layout_changed
                        && key.loop_pass == previous.clocks.arrangement_loop_pass
                        && arrangement_key()
                        && previous
                            .revision
                            .retained_midi_prefix_end(revision, key)
                            .is_some_and(|(end_beat, end)| {
                                end <= previous.clocks.arrangement_frame
                                    && signature.details().1 > end_beat
                            }))
                {
                    return Some(previous.clocks.performance_frame);
                }
                if !has_gate_cutoffs {
                    return None;
                }
                let (onset, old_gate, pitch, channel, velocity) = signature.details();
                self.route_state
                    .suppressions
                    .iter()
                    .filter_map(|entry| {
                        let cutoff = entry.gate_cutoff_frame()?;
                        let candidate = entry.mutable_signature()?;
                        let (new_onset, new_gate, new_pitch, new_channel, new_velocity) =
                            candidate.details();
                        (candidate.key() == key
                            && (new_onset, new_pitch, new_channel, new_velocity)
                                == (onset, pitch, channel, velocity)
                            && new_gate < old_gate)
                            .then_some(cutoff)
                    })
                    .min()
            });
        }
        if let Some(groups) = groups {
            groups.commit();
        }
        return_tail_plan.transfer_main_history(&mut self.main_chain, &mut previous.main_chain)?;
        self.foreign_arrangement.inherit_handoff(
            &mut previous.foreign_arrangement,
            foreign_handoff,
            true,
        );
        // A cancelled fade may still be ramping back up during an unrelated
        // graph install. Match the stable bus ID and keep the same feed path.
        if self.compensation.is_none() {
            self.device_transitions.return_fade =
                previous.device_transitions.return_fade.filter(|fade| {
                    let current = self.revision.arrangement();
                    let old = previous.revision.arrangement();
                    let same_feeds = if old.return_feed_plan.is_empty() {
                        current.return_feed_plan.is_empty()
                    } else {
                        current
                            .return_buses()
                            .iter()
                            .map(|bus| bus.id)
                            .eq(old.return_buses().iter().map(|bus| bus.id))
                            && current
                                .return_feed_plan
                                .edges()
                                .eq(old.return_feed_plan.edges())
                    };
                    same_feeds && current.return_buses().iter().any(|bus| bus.id == fade.id)
                });
        }
        adopt_main_pass_delay(
            &mut self.device_transitions.main_pass_delay,
            &mut scratch.main_pass_delay,
        );
        self.refresh_detached_tail_group_limit();
        self.device_transitions.native_removal = None;
        self.handoff_policy.hosted_move = None;
        Ok(scratch.routes.report)
    }
}
