//! Mutable-instrument tail reservation and candidate history-copy validation for `TailBudgetPlan`.

use super::*;

pub(super) struct TailBudgetCounters {
    pub(super) reserved_tail_voices: usize,
    pub(super) tail_processor_count: usize,
    pub(super) tail_runtime_bytes: usize,
    pub(super) suffix_entry_count: usize,
    pub(super) reorder_cut: Option<usize>,
    pub(super) clock_transfer: u8,
}

impl SessionPlayback {
    #[inline(never)]
    pub(super) fn plan_mutable_tails_and_validate_into(
        &mut self,
        previous: &Self,
        timing: &TimingAndContinuityPlan,
        routes: &RouteAndSuppressionPlan,
        input: TailBudgetInput<'_, '_>,
        counters: TailBudgetCounters,
        out: &mut TailBudgetPlan,
    ) -> Result<(), SessionPlaybackError> {
        let TailBudgetInput {
            hosted_reorder,
            source_transfer,
            cut_tails,
            first_compensation,
            ..
        } = input;
        let TailBudgetCounters {
            mut reserved_tail_voices,
            mut tail_processor_count,
            mut tail_runtime_bytes,
            mut suffix_entry_count,
            reorder_cut,
            clock_transfer,
        } = counters;
        let arrangement_cut = timing.arrangement_cut;
        let analytic_new_for_old = &timing.analytic_new_for_old;
        let analytic_owner_matches = &timing.analytic_owner_matches;
        let instrument_move = timing.instrument_move;
        let mutable_continuity_new_for_old = &timing.mutable_continuity_new_for_old;
        let mutable_retarget_new_for_old = &timing.mutable_retarget_new_for_old;
        let analytic_import_new_for_old = &timing.analytic_import_new_for_old;
        let midi_route_changed = &routes.midi_route_changed;
        let track_map = &routes.track_map;
        let arrangement_instrument_changed = &routes.arrangement_instrument_changed;
        let powered_off_receivers = &routes.powered_off_receivers;
        let faded_chain_track = routes.faded_chain_track;
        let active_tail_groups = &mut out.active_tail_groups;
        let receiver_power_off_slots = &mut out.receiver_power_off_slots;
        let old_track_tail_slots = &mut out.old_track_tail_slots;
        let completed_foreign_suffixes = &mut out.completed_foreign_suffixes;
        let cut_track_suffixes = &mut out.cut_track_suffixes;
        let old_track_mutable_tail_slots = &mut out.old_track_mutable_tail_slots;
        let cut_mutable_gateoffs = &mut out.cut_mutable_gateoffs;
        let power_off_mutable = &mut out.power_off_mutable;
        let power_off_through_receiver = &mut out.power_off_through_receiver;
        let retain_mutable_sends = &mut out.retain_mutable_sends;
        let old_track_tail_metadata = &mut out.old_track_tail_metadata;
        let old_track_tail_output_active = &mut out.old_track_tail_output_active;
        let return_tail_plan = &mut out.return_tail_plan;
        let sample_rate = self.revision.arrangement().sample_rate();
        // Mutable occurrences keep their original absolute performance-frame
        // deadlines. Reserve one old chain/suffix group for each nonquiescent
        // active runtime before moving any owner out of `previous`.
        for old_index in 0..previous.route_state.routes.len() {
            if mutable_continuity_new_for_old
                .get(old_index)
                .is_some_and(|new_index| *new_index != usize::MAX)
                || mutable_retarget_new_for_old
                    .get(old_index)
                    .is_some_and(|new_index| *new_index != usize::MAX)
            {
                continue;
            }
            let old_route = previous
                .route_state
                .routes
                .get(old_index)
                .ok_or(SessionPlaybackError::UnknownTrack)?;
            if faded_chain_track == Some(old_route.id) {
                // The faded direct route ends at this cut. Its mutable owner
                // belongs to the returned predecessor, outside the tail bank.
                continue;
            }
            let Some(runtime) = previous
                .mutable_instruments
                .get(old_index)
                .and_then(Option::as_ref)
                .filter(|runtime| !runtime.committed_is_quiescent())
            else {
                continue;
            };
            if cut_tails {
                out.tail_cuts
                    .add(previous.frames_to_output(Some(old_route.id)));
                continue;
            }
            let old_track = previous
                .revision
                .arrangement()
                .tracks()
                .get(old_index)
                .ok_or(SessionPlaybackError::UnknownTrack)?;
            let candidate_track = routes
                .candidate_index(old_index)
                .and_then(|new_index| self.revision.arrangement().tracks().get(new_index));
            let candidate_enabled =
                candidate_track.is_some_and(|track| track.instrument_slot_enabled());
            let old_chain = previous
                .device_chains
                .get(old_index)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let receiver = track_map[old_index];
            let uncompensated_power = powered_off_receivers[old_index]
                && self.compensation.is_none()
                && previous.compensation.is_none();
            let source_stage = previous.source_effects.has_chain(old_index);
            let next_source_stage = self.source_effects.has_chain(receiver);
            let static_chain = uncompensated_power
                && self
                    .device_chains
                    .get(receiver)
                    .is_some_and(|chain| chain.static_processing_matches(old_chain));
            let routed_fade = uncompensated_power
                && (!static_chain || source_stage || next_source_stage)
                && old_track_tail_slots[old_index].is_none()
                && candidate_track.is_some_and(|track| {
                    track.receives_source_audio()
                        && track.instrument_position() == old_track.instrument_position()
                })
                && self.device_chains.get(receiver).is_some_and(|chain| {
                    chain.len() == old_chain.len()
                        && chain.configuration_matches_range(old_chain, 0..chain.len())
                        && chain.can_inherit_from(old_chain)
                })
                && source_stage == next_source_stage
                && (!source_stage
                    || (old_track.instrument_output_gain == 1.0
                        && source_transfer.is_some_and(|transfer| {
                            old_track.source_id().is_some_and(|source| {
                                self.source_effects.has_continued_source(transfer, source)
                            })
                        })));
            let power_off = routed_fade
                || (uncompensated_power && static_chain && !source_stage && !next_source_stage);
            if uncompensated_power && !power_off {
                return Err(SessionPlaybackError::DetachedReceiverHistoryUnavailable);
            }
            power_off_mutable[old_index] = power_off;
            power_off_through_receiver[old_index] = routed_fade;
            if let Some(cutoff) = cut_mutable_gateoffs.get_mut(old_index) {
                *cutoff = !candidate_enabled && !power_off;
            } else {
                return Err(SessionPlaybackError::ReleaseBankFull);
            }
            if !routed_fade
                && !old_track.sends().is_empty()
                && candidate_track.is_some_and(|track| {
                    track.instrument_bypassed && track.instrument_id == old_track.instrument_id
                })
            {
                let old_sends = crate::mutable_instrument::DetachedSourceSends::from_track(
                    old_track,
                    previous.revision.arrangement().return_buses(),
                );
                let candidate_sends = candidate_track.and_then(|track| {
                    crate::mutable_instrument::DetachedSourceSends::from_track(
                        track,
                        self.revision.arrangement().return_buses(),
                    )
                });
                if self.compensation.is_some()
                    || previous.compensation.is_some()
                    || old_sends.is_none()
                    || old_sends != candidate_sends
                    || old_track.has_gain_automation()
                    || previous.route_state.track_faders[old_index].active()
                    || previous.revision.gain_recording_track() == Some(old_route.id)
                    || !old_chain.static_processing_matches(old_chain)
                {
                    return Err(SessionPlaybackError::DetachedReceiverHistoryUnavailable);
                }
                retain_mutable_sends[old_index] = true;
            }
            let suffix_start =
                tail_runtime_suffix_start(old_chain, old_track.instrument_position())?;
            if !routed_fade {
                *old_track_tail_output_active
                    .get_mut(old_index)
                    .ok_or(SessionPlaybackError::DeviceRuntime)? =
                    !old_chain.committed_range_is_quiescent(suffix_start..old_chain.len());
            }
            let existing_slot = old_track_tail_slots.get(old_index).copied().flatten();
            let slot = existing_slot.or_else(|| {
                (0..self.tails.groups.len()).find(|slot| {
                    self.tails.groups.get(*slot).is_some_and(Option::is_none)
                        && self
                            .tails
                            .mutable_instruments
                            .get(*slot)
                            .is_some_and(Option::is_none)
                        && !active_tail_groups.get(*slot).copied().unwrap_or(true)
                        && !old_track_tail_slots.contains(&Some(*slot))
                        && !old_track_mutable_tail_slots.contains(&Some(*slot))
                })
            });
            let Some(slot) = slot else {
                return Err(SessionPlaybackError::ReleaseBankFull);
            };
            if self
                .tails
                .mutable_instruments
                .get(slot)
                .is_none_or(Option::is_some)
                || self.tails.groups.get(slot).is_none_or(Option::is_some)
            {
                return Err(SessionPlaybackError::ReleaseBankFull);
            }
            if routed_fade {
                receiver_power_off_slots[receiver] =
                    Some(u16::try_from(slot).map_err(|_| SessionPlaybackError::ReleaseBankFull)?);
            } else if old_track_tail_slots[old_index].is_none() {
                old_track_tail_slots[old_index] = Some(slot);
                old_track_tail_metadata[old_index] =
                    Some((suffix_start, old_track.instrument_suffix_matrix()));
                let suffix_entries = validate_tail_suffix(old_chain, suffix_start, sample_rate)?;
                suffix_entry_count = suffix_entry_count
                    .checked_add(suffix_entries)
                    .ok_or(SessionPlaybackError::ReleaseBankFull)?;
                tail_processor_count = tail_processor_count
                    .checked_add(old_chain.stateful_count())
                    .ok_or(SessionPlaybackError::ReleaseBankFull)?;
                tail_runtime_bytes = tail_runtime_bytes
                    .checked_add(old_chain.declared_pair_bytes())
                    .ok_or(SessionPlaybackError::ReleaseBankFull)?;
            }
            tail_processor_count = tail_processor_count
                .checked_add(1 + runtime.midi_processor_count())
                .ok_or(SessionPlaybackError::ReleaseBankFull)?;
            tail_runtime_bytes = tail_runtime_bytes
                .checked_add(runtime.declared_pair_bytes())
                .ok_or(SessionPlaybackError::ReleaseBankFull)?;
            reserved_tail_voices = reserved_tail_voices
                .checked_add(runtime.max_active_occurrences())
                .ok_or(SessionPlaybackError::ReleaseBankFull)?;
            if tail_processor_count > hex_lattice::MAX_STATEFUL_PROCESSORS
                || tail_runtime_bytes > hex_lattice::processor_pair_limit_bytes()
                || suffix_entry_count > MAX_RETAINED_SUFFIX_ENTRIES
                || reserved_tail_voices > self.route_state.release_capacity
            {
                return Err(SessionPlaybackError::ReleaseBankFull);
            }
            runtime
                .preflight_tail_parameters()
                .map_err(|error| error.render_error())?;
            old_track_mutable_tail_slots[old_index] = Some(slot);
        }
        self.scratch.releases.sort_unstable_by_key(|entry| {
            (
                entry.location.track_index(),
                entry.location.tail_group(),
                entry.order,
            )
        });

        return_tail_plan.validate_retained_foreign_sources(
            &previous.return_effect_tails,
            &previous.return_chains,
            &previous.main_chain,
            |chain, start| validate_foreign_tail_sources(self, chain, start),
        )?;
        for (slot, active) in active_tail_groups.iter().copied().enumerate() {
            if active {
                let chain = previous
                    .tails
                    .groups
                    .get(slot)
                    .and_then(Option::as_ref)
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                let start = previous
                    .tails
                    .suffix_starts
                    .get(slot)
                    .copied()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                validate_foreign_tail_sources(self, chain, start)?;
            }
        }
        for (index, slot) in old_track_tail_slots.iter().enumerate() {
            if slot.is_some() {
                let chain = previous
                    .device_chains
                    .get(index)
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                let start = old_track_tail_metadata
                    .get(index)
                    .copied()
                    .flatten()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?
                    .0;
                validate_foreign_tail_sources(self, chain, start)?;
            }
        }

        // Check every candidate history copy against the final tail-retention
        // plan before any runtime owner is moved or mutated.
        for (old_index, _) in previous.route_state.routes.iter().enumerate() {
            // The proved hosted reorder starts both stages fresh. Its dry
            // sibling still goes through the ordinary inheritance check.
            if hosted_reorder.is_some_and(|(index, _)| index == old_index) {
                continue;
            }
            let Some(new_index) = routes.candidate_index(old_index) else {
                continue;
            };
            let candidate = self
                .device_chains
                .get(new_index)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let old = previous
                .device_chains
                .get(old_index)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let excluded_old_range = if old_track_tail_slots
                .get(old_index)
                .copied()
                .flatten()
                .is_some()
            {
                let track = previous
                    .revision
                    .arrangement()
                    .tracks()
                    .get(old_index)
                    .ok_or(SessionPlaybackError::UnknownTrack)?;
                let suffix_start = track.instrument_position();
                if suffix_start > old.len() {
                    return Err(SessionPlaybackError::DeviceRuntime);
                }
                Some(suffix_start..old.len())
            } else if let Some(start) = cut_track_suffixes.get(old_index).copied().flatten() {
                if start > old.len() {
                    return Err(SessionPlaybackError::DeviceRuntime);
                }
                Some(start..old.len())
            } else {
                None
            };
            let can_inherit =
                if let Some(start) = completed_foreign_suffixes.get(old_index).copied().flatten() {
                    candidate.can_inherit_with_completed_foreign_range(old, start..old.len())
                } else {
                    excluded_old_range.map_or_else(
                        || candidate.can_inherit_from(old),
                        |range| candidate.can_inherit_from_excluding_old_range(old, range),
                    )
                };
            if !can_inherit {
                // An effect whose own delay changed cannot carry its history
                // into the first delay. Name the layout, so the live owner
                // restarts instead of leaving audio on the old revision.
                return Err(if first_compensation {
                    SessionPlaybackError::LatencyLayoutChanged
                } else {
                    SessionPlaybackError::DeviceRuntime
                });
            }
        }

        if let Some(movement) = self
            .device_transitions
            .native_removal
            .and_then(|pending| pending.track_move())
            && self.direct_audio_track_move_from(previous) != Some(movement)
        {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        if let Some(movement) = instrument_move
            && self.direct_instrument_move_from(previous) != Some(movement)
        {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        self.scratch.releases.retain(|release| {
            !previous
                .route_state
                .routes
                .iter()
                .enumerate()
                .any(|(old_index, _)| {
                    analytic_import_new_for_old[old_index] != usize::MAX
                        && super::super::harmonic_import::imports_release(
                            previous, old_index, release,
                        )
                })
        });
        // These copies are private scratch. Every provider refusal precedes any
        // source/runtime mutation; bank samplers remain immutable and interned.
        for release in &mut self.scratch.releases {
            retune_inline_release(
                previous,
                &self.revision,
                &self.scratch.routes,
                arrangement_cut,
                release,
            )?;
            if !release.voice.sampler().is_current() {
                continue;
            }
            let source = release.voice.sampler().context_id().and_then(|id| {
                previous
                    .revision
                    .arrangement()
                    .shared_contexts()
                    .index_for_id(id)
            });
            let old_route = previous
                .route_state
                .routes
                .iter()
                .position(|route| route.id == release.track_id);
            let still_owned = old_route.is_some_and(|index| {
                track_map[index] != usize::MAX
                    && (!midi_route_changed[index] || release.continuation.is_some())
                    && !arrangement_instrument_changed[index]
                    && source.is_some_and(|index| analytic_owner_matches[usize::from(index)])
            });
            if still_owned {
                if let Some(target_index) =
                    source.and_then(|index| analytic_new_for_old[usize::from(index)])
                {
                    let target = self
                        .revision
                        .arrangement()
                        .shared_contexts()
                        .owner(target_index)
                        .ok_or(SessionPlaybackError::SharedAnalyticContext)?;
                    release.voice.set_sampler(
                        release
                            .voice
                            .sampler()
                            .rebind(target_index, target)
                            .map_err(|_| SessionPlaybackError::SharedAnalyticContext)?,
                    );
                }
            } else {
                release
                    .voice
                    .detach(&previous.analytic_state.analytic_continuations);
            }
        }
        out.clock_transfer = clock_transfer;
        out.reorder_cut = reorder_cut;
        Ok(())
    }
}
