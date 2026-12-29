//! Fresh closed-constructor inventory. Later real tail moves retain the
//! original constructor's reservation and actual origin anchors.
use super::*;
use crate::{
    AudioRootStorageLedger, AudioStorageError,
    audio_storage::{Location, Owner},
};
mod modulation;
impl SessionPlayback {
    #[cfg(test)]
    pub(crate) fn test_main_chain(&self) -> &hex_lattice::NativeRuntimeChain {
        &self.main_chain
    }
    pub(crate) fn visit_fresh_candidate_storage<'a>(
        &'a self,
        l: &mut AudioRootStorageLedger<'a>,
    ) -> Result<(), AudioStorageError> {
        let Self {
            live_input:
                LiveInputState {
                    live_expression,
                    computer_keyboard,
                    paused_source_monitor,
                    defer_paused_source_monitor: _,
                    current_sampler_keyboards,
                    current_sampler_keyboard_epoch: _,
                    current_sampler_keyboard_revoked: _,
                },
            capture_gain: _,
            native_input:
                NativeInputState {
                    native_parameter_state,
                    live_native_input: _,
                },
            compensation,
            telemetry:
                TelemetryState {
                    device_metering: _,
                    render_work: _, // inline scalar timing scratch, charged by size_of::<Self>()
                    meter_cells,
                },
            revision,
            aux_routers:
                AuxRoutingState {
                    processor_midi_router,
                    multi_output_router,
                    browser_audition: _,
                    stream_miss_fades: _,
                },
            midi_admission,
            clocks: _, // inline transport/clock state, charged by size_of::<Self>()
            route_state:
                RouteState {
                    routes,
                    transitions: route_transitions,
                    track_faders: _,
                    pending_shared_chase: _, // inline and charged by size_of::<Self>()
                    pending_scene_follow: _,
                    recall: _,
                    pending_shared_live: _,
                    source_voice_envelopes: _,
                    releases,
                    release_capacity: _,
                    release_order: _,
                    suppressions,
                    generation: _,
                },
            scratch:
                TransactionScratch {
                    live_gain: _,
                    mixer_recording: _,
                    routes: route_scratch,
                    pending_scene_follow: _,
                    recall: _,
                    track_faders: _,
                    returns: return_scratch,
                    resident_sources: resident_source_scratch,
                    current_route_cut: current_route_cut_scratch,
                    releases: release_scratch,
                    analytic_continuations: analytic_continuation_scratch,
                    release_order: _,
                    suppressions: suppression_scratch,
                    return_fade: _,
                },
            source_effects,
            device_chains,
            return_chains,
            main_chain,
            render_scratch,
            return_effect_tails,
            mutable_instruments,
            foreign_arrangement,
            tails:
                DetachedTailBank {
                    groups: tail_groups,
                    track_ids: _,
                    route_sends: _,
                    has_route_sends: _,
                    proven_grouped: _,
                    mutable_instruments: tail_mutable_instruments,
                    receiver_power_off_slots: _,
                    mixes: tail_mixes,
                    suffix_starts: tail_suffix_starts,
                    suffix_matrices: tail_suffix_matrices,
                    output_active: _,
                    output_scratch: _,
                    group_limit: _,
                },
            analytic_state:
                AnalyticContinuationState {
                    mutable_onsets,
                    mutable_events,
                    retained_contexts,
                    context_lease_plan,
                    analytic_continuations,
                    analytic_import,
                },
            spans,
            handoff_policy:
                HandoffPolicyState {
                    handoff_scratch,
                    transient_loop: _,
                    recording_loop_source: _,
                    recording_effect_insert: _,
                    monitor_source_releases: _,
                    ringing_effects: _,
                    stopped_input: _,
                    linear_arrangement_export,
                    current_sampler_console: _,
                    candidate_admission_open,
                    restart_diagnostic: _,
                    require_continuous_insert: _,
                    hosted_move: _,
                    foreign_continuation,
                    live_restart: _,
                },
            device_transitions:
                DeviceTransitionState {
                    native_removal,
                    main_pass_delay,
                    return_fade: _,
                    jump_crossfade,
                },
            daw_modulation,
        } = self;
        // The closed owner has no source effect lease or backing quote yet.
        if native_removal.is_some()
            || daw_modulation.is_some()
            || main_pass_delay.is_some()
            || jump_crossfade.is_some()
            || !source_effects.is_empty()
            || !foreign_arrangement.is_empty()
            || processor_midi_router.is_some()
            || multi_output_router.is_some()
            || midi_admission.is_some()
            || live_expression.is_some()
            || computer_keyboard.is_some()
            || paused_source_monitor.is_some()
            || *linear_arrangement_export
            || !candidate_admission_open
            || foreign_continuation.is_some()
            || mutable_instruments.iter().flatten().any(|r| {
                revision.resource_scope.is_none()
                    || !r.is_concrete_current_sampler()
                    || r.has_midi_processor()
            })
            || tail_groups.iter().any(Option::is_some)
            || tail_mutable_instruments.iter().any(Option::is_some)
            || retained_contexts.iter().any(Option::is_some)
            || analytic_continuations.iter().any(Option::is_some)
            || analytic_continuation_scratch.iter().any(Option::is_some)
            || !context_lease_plan.is_empty()
            || !releases.is_empty()
            || !release_scratch.is_empty()
            || !mutable_events.is_empty()
            || !suppressions.is_empty()
            || !suppression_scratch.is_empty()
            || !spans.is_empty()
            || !mutable_onsets.candidate_storage_empty()
        {
            return Err(AudioStorageError::UnsupportedGraph);
        }
        // Ordinary scalar preparation has not acquired this closed constructor's
        // source obligations. It must use ordinary publication with exact catalogs.
        if native_parameter_state
            .as_deref()
            .is_some_and(|state| state.scalar.is_some())
            || revision.scalar_automation.is_some()
        {
            return Err(AudioStorageError::UnsupportedGraph);
        }
        if native_parameter_state.is_some() != revision.native_parameter_input_target().is_some() {
            return Err(AudioStorageError::SourceMismatch);
        }
        if let Some(state) = native_parameter_state.as_deref() {
            if !state.is_empty() {
                return Err(AudioStorageError::UnsupportedGraph);
            }
            l.bytes(
                Owner::exclusive(state),
                Location("native-parameter-input-state", 0),
                Self::native_parameter_input_state_bytes(),
            )?;
        }
        l.existing_shared(
            revision,
            Owner::exclusive(revision),
            Location("session-revision", 0),
        )?;
        l.bytes(
            Owner::exclusive(spans.as_ref()),
            Location("session-midi-span-buffer", 0),
            std::mem::size_of::<MidiSpanBuffer>(),
        )?;
        if let Some(scratch) = handoff_scratch.as_ref() {
            l.bytes(
                Owner::exclusive(scratch.as_ref()),
                Location("session-handoff-scratch", 0),
                std::mem::size_of::<handoff::HandoffScratch>(),
            )?;
        }
        l.bytes(
            Owner::exclusive(route_transitions.as_ref()),
            Location("session-route-transition-log", 0),
            std::mem::size_of::<route_transitions::RouteTransitionLog>(),
        )?;
        if let Some(scratch) = render_scratch.as_ref() {
            l.bytes(
                Owner::exclusive(scratch.as_ref()),
                Location("session-render-scratch", 0),
                std::mem::size_of::<RenderScratch>(),
            )?;
            l.vec(&scratch.grouped_tail)?;
        }
        l.vec(routes)?;
        l.vec(route_scratch)?;
        l.vec(device_chains)?;
        l.vec(return_chains)?;
        l.vec(return_scratch)?;
        l.vec(resident_source_scratch)?;
        l.vec(meter_cells)?;
        return_effect_tails.visit_empty_candidate_storage(l)?;
        l.vec(mutable_instruments)?;
        for (index, runtime) in mutable_instruments.iter().enumerate() {
            if let Some(runtime) = runtime {
                if revision
                    .arrangement()
                    .tracks()
                    .get(index)
                    .is_none_or(|t| t.instrument_id != runtime.expression_identity)
                {
                    return Err(AudioStorageError::SourceMismatch);
                }
                runtime.visit_current_sampler_storage(l)?;
            }
        }
        l.vec(current_sampler_keyboards)?;
        if !current_sampler_keyboards.is_empty() && revision.resource_scope.is_none() {
            return Err(AudioStorageError::UnsupportedGraph);
        }
        for keyboard in current_sampler_keyboards {
            keyboard.visit_current_sampler_storage(l)?;
        }
        l.vec(mutable_events)?;
        l.vec(current_route_cut_scratch)?;
        if current_route_cut_scratch.iter().any(Option::is_some) {
            return Err(AudioStorageError::SourceMismatch);
        }
        l.vec(tail_groups)?;
        l.vec(tail_mutable_instruments)?;
        l.vec(tail_mixes)?;
        l.vec(tail_suffix_starts)?;
        l.vec(tail_suffix_matrices)?;
        l.vec(releases)?;
        l.vec(release_scratch)?;
        l.vec(retained_contexts)?;
        l.vec(context_lease_plan)?;
        l.vec(analytic_continuations)?;
        l.vec(analytic_continuation_scratch)?;
        l.vec(suppressions)?;
        l.vec(suppression_scratch)?;
        analytic_import.visit_candidate_storage(l)?;
        let tracks = revision.arrangement().tracks();
        if tracks.len() != device_chains.len() {
            return Err(AudioStorageError::SourceMismatch);
        }
        for (chain, track) in device_chains.iter().zip(tracks) {
            chain_storage(chain, &track.device_chain, l)?;
        }
        if return_chains.len() != revision.arrangement().return_buses.len() {
            return Err(AudioStorageError::SourceMismatch);
        }
        for (chain, bus) in return_chains
            .iter()
            .zip(&revision.arrangement().return_buses)
        {
            chain_storage(chain, &bus.device_chain, l)?;
        }
        if let Some(compensation) = compensation {
            let graph = revision
                .arrangement()
                .signal_graph
                .as_ref()
                .ok_or(AudioStorageError::SourceMismatch)?;
            compensation.visit_fresh_candidate_storage(graph, l)?;
        }
        chain_storage(main_chain, &revision.arrangement().main_device_chain, l)?;
        Ok(())
    }
}
fn chain_storage<'a>(
    chain: &'a hex_lattice::NativeRuntimeChain,
    prepared: &'a [hex_lattice::PreparedRuntimeInstance],
    l: &mut AudioRootStorageLedger<'a>,
) -> Result<(), AudioStorageError> {
    let view = chain.storage_view();
    l.bytes(
        Owner::exclusive(chain),
        Location("runtime-entries", 0),
        view.entry_capacity_bytes()
            .ok_or(AudioStorageError::Overflow)?,
    )?;
    if view.entries().count() != prepared.len() {
        return Err(AudioStorageError::SourceMismatch);
    }
    for (index, (entry, prepared)) in view.entries().zip(prepared).enumerate() {
        if let Some(program) = entry.automation().foreign() {
            let expected = prepared
                .automation
                .foreign()
                .ok_or(AudioStorageError::SourceMismatch)?;
            crate::foreign_automation::storage::runtime(program, expected, l)?;
        }
        let (ids, lanes, points) = entry.automation().storage_vectors();
        l.vec(ids)?;
        l.vec(lanes)?;
        l.vec(points)?;
        l.vec(entry.automation().touch_storage())?;
        let foreign = match &prepared.definition {
            Some(hex_lattice::PreparedProcessorFactory::Foreign(facts)) => Some(*facts),
            _ => None,
        };
        let powered_off = prepared
            .definition
            .as_ref()
            .is_some_and(hex_lattice::PreparedProcessorFactory::is_powered_off);
        if (foreign.is_none()
            && !powered_off
            && !crate::native_effect_storage::is_closed_type(prepared.device_type))
            || entry.is_powered_off() != powered_off
            || entry.foreign_processor() != foreign
            || !entry.matches_prepared_runtime_storage(prepared)
        {
            return Err(AudioStorageError::UnsupportedGraph);
        }
        modulation::visit(&entry, prepared, chain, index, l)?;
        if let Some(reverb) = entry.owned_runtime::<hex_devices::reverb::ReverbRuntime>() {
            let storage = reverb
                .control_storage()
                .ok_or(AudioStorageError::UnknownStorage)?;
            l.bytes(
                Owner::exclusive(chain),
                Location("runtime-primary", index),
                storage.inline_bytes,
            )?;
            for (heap_bytes, ring_tag) in [
                (storage.committed_heap_bytes, "reverb-primary-ring"),
                (storage.scratch_heap_bytes, "reverb-scratch-ring"),
            ] {
                for (ring, bytes) in heap_bytes.into_iter().enumerate() {
                    let key = index
                        .checked_mul(hex_devices::reverb::RUNTIME_HEAP_ALLOCATIONS)
                        .and_then(|n| n.checked_add(ring))
                        .ok_or(AudioStorageError::Overflow)?;
                    l.bytes(Owner::exclusive(chain), Location(ring_tag, key), bytes)?;
                }
            }
        } else {
            match (
                crate::native_effect_storage::pair_bytes(&entry)?,
                prepared.definition.is_some(),
            ) {
                (None, true) if foreign.is_some() || powered_off => {}
                (Some((primary, scratch)), true) if foreign.is_none() => {
                    l.bytes(
                        Owner::exclusive(chain),
                        Location("runtime-primary", index),
                        primary,
                    )?;
                    l.bytes(
                        Owner::exclusive(chain),
                        Location("runtime-scratch", index),
                        scratch,
                    )?;
                }
                (None, false) => {}
                _ => return Err(AudioStorageError::UnknownStorage),
            }
        }
        // These allocations belong to the host, outside the provider payload.
        // Borrowing their actual Vecs observes capacity without moving custody.
        for frames in entry.reserved_dry_storage().into_iter().flatten() {
            l.vec(frames)?;
        }
        l.existing_shared(
            &prepared.meter,
            Owner::exclusive(chain),
            Location("runtime-meter", index),
        )?;
        let state = prepared
            .configuration
            .as_ref()
            .ok_or(AudioStorageError::UnknownStorage)?;
        l.existing_shared(
            state,
            Owner::exclusive(chain),
            Location("runtime-configuration", index),
        )?;
    }
    Ok(())
}
