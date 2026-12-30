//! Pre-Main delay-history transfer mode planning, relocation gating, and loop/tempo anchor resolution.
use super::super::*;
use super::preflight::PreflightPlan;
use crate::Track;

mod main_delay;
use main_delay::MainPassDelayPlanInput;

/// Only an empty destination whose input already existed can start with
/// the new instrument. The graph checks both routings and the delay banks.
fn empty_recording_destination(
    graph: &crate::signal_graph::SignalGraph,
    source: TrackId,
    old: &[Track],
    new: &[Track],
) -> Option<TrackId> {
    if old.len() != new.len() {
        return None;
    }
    let index = graph.track_index(source)?;
    let [feed] = graph.tracks[index].audio_feeds.as_slice() else {
        return None;
    };
    let destination = graph.tracks[feed.target].id?;
    [old.get(feed.target)?, new.get(feed.target)?]
        .into_iter()
        .all(|track| {
            track.canonical_track_id() == Some(destination)
                && track.source_id().is_none()
                && track.instrument_id.is_none()
                && track.clips.is_empty()
        })
        .then_some(destination)
}

pub(super) struct CompensationInput<'a, 'd> {
    pub(super) has_groups: bool,
    pub(super) demand: Option<&'a super::super::super::stream_demand::HandoffDemand<'d>>,
    pub(super) restart: Restart,
    pub(super) source_transfer: Option<&'a crate::source_effect_stage::SourceEffectTransfer>,
    pub(super) anchor: Option<&'a PreparedTempoAnchor>,
}

pub(super) struct CompensationPlan {
    pub(super) donor_epoch_matches: bool,
    pub(super) first_compensation: bool,
    pub(super) fresh_history: Option<FreshHistory>,
    pub(super) group_route_track: Option<TrackId>,
    pub(super) verified_flat_group_faders: Option<(usize, usize)>,
    pub(super) planned_transfer: Option<u8>,
    pub(super) relocate: bool,
    pub(super) restart_return_prefixes: [Option<usize>; hex_project::MAX_RETURN_TRACKS],
    pub(super) compatible_instrument_loop_edit: bool,
    pub(super) running_restart: bool,
    pub(super) keep_chase_history: bool,
    pub(super) preserve_restart_clock: bool,
    pub(super) keep_foreign_gates: bool,
    pub(super) carried_cut: Option<(u64, u64)>,
    pub(super) paused_cursor: Option<u64>,
    pub(super) running_relocate: bool,
}

impl CompensationPlan {
    pub(super) fn ends_verified_group_history(&self, index: usize) -> bool {
        self.verified_flat_group_faders
            .is_some_and(|(outgoing, incoming)| index == outgoing || index == incoming)
    }
}

impl SessionPlayback {
    #[inline(never)]
    pub(super) fn plan_compensation(
        &mut self,
        previous: &Self,
        preflight: &PreflightPlan,
        foreign_handoff: &foreign_arrangement::Handoff,
        input: CompensationInput<'_, '_>,
        main_pass_delay_out: &mut Option<hex_lattice::MainPassDelay>,
    ) -> Result<CompensationPlan, SessionPlaybackError> {
        let CompensationInput {
            has_groups,
            demand,
            restart,
            source_transfer,
            anchor,
        } = input;
        let &PreflightPlan {
            confirmed_insert,
            force_restart,
            continuous_insert,
            main_pass_cut,
            return_pass_latency,
            track_pass_index,
            keeps_pass_clock,
            tail_policy,
            fresh,
            old_loop_region,
            new_loop_region,
            same_base_timing,
            hosted_move,
            hosted_effect_move,
            hosted_reorder,
            ..
        } = preflight;
        // 0: no pre-Main delay history to copy; 1: copy into the larger fresh
        // history; 2: carry the actual larger donor plan/rings, explicitly bound
        // to the candidate's immutable typed pre-Main map; 3: copy only stamps
        // after removing one proven zero-delay send. A trailing Main stage
        // can change the output latency with no pre-Main delay to copy.
        // Its approved cut can still use the usual processor-history plan.
        let mapped_main_clock = same_base_timing && new_loop_region == old_loop_region;
        if confirmed_insert
            && (previous.clocks.playing
                || !mapped_main_clock
                || previous.periodic_tempo()
                    != self.periodic_tempo_at(previous.clocks.arrangement_frame)
                || previous
                    .route_state
                    .routes
                    .iter()
                    .any(|route| route.pending.is_some()))
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        let old_output_latency = previous.main_output_latency_frames();
        let new_main_latency = self.graph_output_latency_frames();
        let compensation_pair = self
            .compensation
            .as_ref()
            .zip(previous.compensation.as_ref());
        // A loop toggle changes future wraps, not the queued Main samples.
        // Keep the retained output delay and the upstream rings together
        // when an ordinary edit leaves the signal graph intact.
        let same_retained_graph = previous.device_transitions.main_pass_delay.is_some()
            && same_base_timing
            && !force_restart
            && !continuous_insert
            && compensation_pair.is_some_and(|(new, old)| new.graph == old.graph);
        let fits_retained_floor = previous.device_transitions.main_pass_delay.is_some()
            && !force_restart
            && mapped_main_clock
            && new_main_latency <= old_output_latency;
        if continuous_insert
            && (force_restart
                || !mapped_main_clock
                || (!keeps_pass_clock
                    && !fits_retained_floor
                    && new_main_latency != previous.graph_output_latency_frames()))
        {
            return Err(SessionPlaybackError::DeviceInsertNeedsConfirmation);
        }
        let needed_floor = old_output_latency.saturating_sub(new_main_latency);
        if let Some(removed) = track_pass_index {
            // Snapshot the survivors at the actual cut, after the outgoing
            // fade. Never prime with silence if the alignment proof fails.
            *main_pass_delay_out = None;
            if demand.is_none()
                && !previous.compensation.as_ref().is_some_and(|signal| {
                    signal.write_committed_resident_main_sum(
                        previous.revision.arrangement().tracks().len(),
                        Some(removed),
                        needed_floor,
                        main_pass_delay_out,
                    )
                })
            {
                return Err(SessionPlaybackError::DeviceInsertNeedsConfirmation);
            }
        } else if return_pass_latency.is_some()
            || main_pass_cut.is_some()
            || previous.device_transitions.main_pass_delay.is_some()
        {
            self.plan_main_pass_delay_into(
                previous,
                MainPassDelayPlanInput {
                    return_pass_latency,
                    main_pass_cut,
                    confirmed_insert,
                    force_restart,
                    continuous_insert,
                    mapped_main_clock: mapped_main_clock || same_retained_graph,
                    demand_is_none: demand.is_none(),
                    old_output_latency,
                    new_main_latency,
                    needed_floor,
                },
                main_pass_delay_out,
            )?;
        } else {
            *main_pass_delay_out = None;
        }
        if !self.device_cut_keeps_effect_clocks(previous, tail_policy) {
            return Err(SessionPlaybackError::LatencyLayoutChanged);
        }
        // Stream preflight projects the cursor to the end of the fade, but
        // the delay history still ends at the last rendered frame. The held
        // cut and commit each validate again against the actual cursor.
        let donor_frame = demand.map_or(previous.clocks.performance_frame, |preview| {
            preview.donor_performance_frame
        });
        let donor_epoch_matches = previous.compensation.as_ref().is_none_or(|old| {
            old.delays.latest_stamp().is_none_or(|stamp| {
                !stamp.transport_is_running
                    || stamp.performance_frame.checked_add(1) == Some(donor_frame)
            })
        });
        // First upstream lookahead introduces a new empty delay epoch. There
        // must be no old compensation PCM, retained tails or shifted DSP
        // output to consume while its origin stamps fill. Source/instrument
        // history still passes through the complete planner below; Pause is
        // neither a reset nor a substitute for these proofs.
        let first_compensation = self.handoff_policy.candidate_admission_open
            && mapped_main_clock
            && previous.compensation.is_none()
            && self.compensation.as_ref().is_some_and(|candidate| {
                previous
                    .revision
                    .arrangement()
                    .signal_graph
                    .as_ref()
                    .is_some_and(|old| {
                        let graph = &candidate.graph;
                        graph.can_start_compensation_from(old)
                            && previous.device_chains.len() == old.tracks.len()
                            && previous.return_chains.len() == old.returns.len()
                            && graph
                                .tracks
                                .iter()
                                .zip(&old.tracks)
                                .zip(&previous.device_chains)
                                .all(|((new, old_track), chain)| {
                                    graph.can_start_chain_from(
                                        &new.devices,
                                        old,
                                        &old_track.devices,
                                        chain,
                                    )
                                })
                            && graph
                                .returns
                                .iter()
                                .zip(&old.returns)
                                .zip(&previous.return_chains)
                                .all(|((new, old_bus), chain)| {
                                    graph.can_start_chain_from(
                                        &new.devices,
                                        old,
                                        &old_bus.devices,
                                        chain,
                                    )
                                })
                            && graph.can_start_chain_from(
                                &graph.main_devices,
                                old,
                                &old.main_devices,
                                &previous.main_chain,
                            )
                    })
            })
            && !previous.tails.output_active.iter().any(|active| *active)
            && !previous
                .return_effect_tails
                .slots()
                .iter()
                .flatten()
                .any(|tail| tail.output_active);
        // None: the delay layout cannot carry the moved clock (refused below
        // unless a paused donor takes the reset at its cursor).
        // A track with no source qualifies for the cold history check even
        // when another track has a hosted generator. The gate handoff above
        // still uses its separate fresh-generator admission check.
        let history_track = if previous.clocks.playing {
            let old = previous.revision.arrangement().tracks();
            let new = self.revision.arrangement().tracks();
            cold_added_track(new, old)
                .or_else(|| cold_added_track(old, new))
                .map(FreshHistory::ColdTrack)
                .or_else(|| {
                    fresh.map(|source| {
                        let destination = compensation_pair.and_then(|(candidate, _)| {
                            empty_recording_destination(&candidate.graph, source, old, new)
                        });
                        match destination {
                            Some(destination) => FreshHistory::RoutedInstrument {
                                source,
                                destination,
                            },
                            None => FreshHistory::Track(source),
                        }
                    })
                })
                .or_else(|| {
                    (old.len() < new.len()
                        && same_base_timing
                        && old_loop_region == new_loop_region)
                        .then(|| {
                            // The new source has no history before this handoff.
                            // A looped cursor cannot prove age; its ready donor
                            // must retain the complete matching stamp horizon.
                            let ended_by = if old_loop_region.is_none() {
                                self.compensation
                                    .as_ref()
                                    .zip(previous.compensation.as_ref())
                                    .filter(|(_, old)| old.delays.history_ready())
                                    .and_then(|(candidate, old)| {
                                        previous.clocks.arrangement_frame.checked_sub(u64::from(
                                            candidate.horizon().max(old.horizon()),
                                        ))
                                    })
                            } else {
                                None
                            };
                            let clock_ready = ended_by.is_some()
                                || (old_loop_region.is_some()
                                    && self
                                        .compensation
                                        .as_ref()
                                        .zip(previous.compensation.as_ref())
                                        .is_some_and(|(candidate, old)| {
                                            old.delays.history_ready()
                                                && candidate.horizon() == old.horizon()
                                        }));
                            // Foreign handoff proves surviving processor bindings
                            // and clocks. The retained graph separately checks that
                            // any added inserts belong to the new isolated track.
                            fresh_added_audio_track(
                                new,
                                old,
                                previous.clocks.arrangement_frame,
                                ended_by,
                                clock_ready,
                                false,
                            )
                        })
                        .flatten()
                })
        } else {
            None
        };
        let removed_return = compensation_pair
            .and_then(|(candidate, old)| old.graph.added_isolated_return_from(&candidate.graph));
        // A retained Return tail owns audible output outside the current graph,
        // including when its original Return is removed. The tail retains that
        // Return's capture identity and routes directly to Main. Removal requires
        // the same proven flat clock and silent isolated graph; reset is forbidden.
        if removed_return.is_some()
            && previous
                .return_effect_tails
                .slots()
                .iter()
                .flatten()
                .any(|tail| tail.output_active)
        {
            let safe = !force_restart
                && previous.clocks.playing
                && same_base_timing
                && old_loop_region == new_loop_region
                && previous.periodic_tempo()
                    == self.periodic_tempo_at(previous.clocks.arrangement_frame)
                && donor_epoch_matches
                && previous
                    .compensation
                    .as_ref()
                    .is_some_and(|runtime| runtime.delays.history_ready())
                && self.revision.arrangement().main_latency_frames()
                    == previous.revision.arrangement().main_latency_frames()
                && previous
                    .return_effect_tails
                    .slots()
                    .iter()
                    .flatten()
                    .filter(|tail| tail.output_active)
                    .all(|tail| tail.return_id().is_some())
                && compensation_pair.is_some_and(|(candidate, old)| {
                    direct_return_tail_graph(&candidate.graph)
                        && direct_return_tail_graph(&old.graph)
                });
            if !safe {
                return Err(SessionPlaybackError::LatencyLayoutChanged);
            }
        }
        let preview_fader_cut = demand.is_some()
            && self.device_transitions.native_removal.is_some()
            && compensation_pair.is_some_and(|(new, old)| new.can_preview_fader_cut(old));
        let fresh_history = compensation_pair.and_then(|(candidate, old)| {
            if let Some((_, history)) = hosted_reorder {
                return Some(history);
            }
            if let Some((bus, device)) = self
                .device_transitions
                .native_removal
                .and_then(|pending| pending.return_power_on())
                .filter(|&(bus, device)| {
                    continuous_insert
                        && restart == Restart::None
                        && !has_groups
                        && demand.as_ref().is_none_or(|demand| demand.ordinary)
                        && self.same_pass_hosted_return_power_on_from(previous, demand.is_some())
                            == Some((bus, device))
                })
            {
                return Some(FreshHistory::ChangedReturn {
                    bus,
                    device,
                    cut_predecessor_pcm: demand.is_some(),
                });
            }
            let staged_track = self
                .device_transitions
                .native_removal
                .and_then(|removal| removal.staged_track_id(previous));
            history_track
                // A Session-only audio track has no Arrangement clips, but
                // its staged fader still owns audible compensation history.
                .filter(|history| {
                    !matches!(history, FreshHistory::ColdTrack(id) if staged_track == Some(*id))
                })
                .or_else(|| {
                    if !previous.clocks.playing
                        || !same_base_timing
                        || self.revision.arrangement().tracks().len()
                            >= previous.revision.arrangement().tracks().len()
                        || old_loop_region != new_loop_region
                        || !old.delays.history_ready()
                        // The Arrangement cursor wraps, so it cannot prove
                        // history age inside a loop. A ready donor with the
                        // same horizon carries the loop-stamped history instead.
                        || if old_loop_region.is_some() {
                            candidate.horizon() != old.horizon()
                        } else {
                            previous.clocks.arrangement_frame
                                < u64::from(candidate.horizon().max(old.horizon()))
                        }
                    {
                        return None;
                    }
                    // Surviving hosted endpoints must stay identical across the
                    // removal; the retained graph and foreign handoff proofs
                    // independently check every stage's input clock and worker.
                    if self
                        .foreign_runtime_bindings()
                        .any(|binding| binding.is_none())
                        || !self
                            .foreign_runtime_bindings()
                            .eq(previous.foreign_runtime_bindings_except_instrument(staged_track))
                    {
                        return None;
                    }
                    // The staged plan has matched the single departing track.
                    // Streaming publication proves both windows before it starts
                    // the fade. The gate above requires silence before copying.
                    if let Some(track) = staged_track {
                        return (self.revision.arrangement().tracks().len() + 1
                            == previous.revision.arrangement().tracks().len())
                            .then_some(FreshHistory::RemovedTrack { track, staged: true });
                    }
                    fresh_added_audio_track(
                        previous.revision.arrangement().tracks(),
                        self.revision.arrangement().tracks(),
                        previous.clocks.arrangement_frame,
                        None,
                        true,
                        true,
                    )
                })
                .or_else(|| {
                    let approved_cut = confirmed_insert && !force_restart;
                    (candidate.graph.has_one_more_node_than(&old.graph)
                        || old.graph.has_one_more_node_than(&candidate.graph))
                    .then(|| single_track_latency_edit(self, previous, approved_cut))
                    .flatten()
                    .map(|(track, device)| FreshHistory::ChangedTrack {
                        track,
                        device,
                        second_device: None,
                        cut_predecessor_pcm: approved_cut,
                    })
                })
                .or_else(|| {
                    candidate
                        .graph
                        .added_isolated_return_from(&old.graph)
                        .or(removed_return)
                        .map(FreshHistory::Return)
                })
                .filter(|_| !preview_fader_cut && !candidate.can_copy_from(old, None))
        });
        let group_route_track = if continuous_insert
            && !force_restart
            && mapped_main_clock
            && previous.periodic_tempo()
                == self.periodic_tempo_at(previous.clocks.arrangement_frame)
            && donor_epoch_matches
        {
            self.device_transitions
                .native_removal
                .and_then(|pending| pending.group_reroute_track(previous))
                .filter(|&track| {
                    compensation_pair.is_some_and(|(candidate, old)| {
                        candidate.can_copy_group_route_history_from(old, track)
                    })
                })
        } else {
            None
        };
        let verified_flat_group_faders = self
            .device_transitions
            .native_removal
            .and_then(|pending| pending.verified_flat_group_faders(previous));
        let removed_send_clock = !force_restart
            && previous.clocks.playing
            && mapped_main_clock
            && previous.periodic_tempo()
                == self.periodic_tempo_at(previous.clocks.arrangement_frame)
            && donor_epoch_matches
            && self.revision.arrangement().main_latency_frames()
                == previous.revision.arrangement().main_latency_frames()
            && compensation_pair.is_some_and(|(candidate, old)| {
                old.delays.history_ready()
                    && direct_return_tail_graph(&candidate.graph)
                    && direct_return_tail_graph(&old.graph)
                    && candidate.removed_send_clock_from(old).is_some_and(|bus| {
                        previous
                            .return_effect_tails
                            .slots()
                            .iter()
                            .flatten()
                            .any(|tail| tail.output_active && tail.return_id() == Some(bus))
                    })
            });
        let planned_transfer = match (&self.compensation, &previous.compensation) {
            (None, Some(_)) | (Some(_), Some(_)) | (Some(_), None) if keeps_pass_clock => Some(0),
            (Some(_), None) | (Some(_), Some(_)) if fits_retained_floor && !same_retained_graph => {
                Some(0)
            }
            (Some(_), Some(_)) if hosted_move.is_some() || hosted_effect_move.is_some() => {
                Some(HOSTED_MOVE_HISTORY_TRANSFER)
            }
            (Some(_), Some(_)) if group_route_track.is_some() => Some(GROUP_ROUTE_HISTORY_TRANSFER),
            (Some(_), Some(_)) if removed_send_clock => Some(3_u8),
            (Some(candidate), Some(old))
                if (mapped_main_clock || candidate.graph.compatible(&old.graph))
                    && donor_epoch_matches
                    && (preview_fader_cut || candidate.can_copy_from(old, fresh_history)) =>
            {
                Some(1_u8)
            }
            (_, Some(old))
                if mapped_main_clock
                    && donor_epoch_matches
                    && self
                        .revision
                        .arrangement()
                        .signal_graph
                        .as_ref()
                        .is_some_and(|graph| {
                            old.can_rebind_graph(graph)
                                && Arc::ptr_eq(
                                    &old.graph,
                                    previous
                                        .revision
                                        .arrangement()
                                        .signal_graph
                                        .as_ref()
                                        .unwrap_or(graph),
                                )
                                && old.storage_bytes_with_graph(graph).is_some_and(|bytes| {
                                    bytes <= crate::compensation::MAX_COMPENSATION_BYTES
                                })
                        }) =>
            {
                Some(2)
            }
            (None, None) => Some(0),
            (Some(_), None) if first_compensation => Some(0),
            (Some(candidate), None)
                if mapped_main_clock
                    && previous
                        .revision
                        .arrangement()
                        .signal_graph
                        .as_ref()
                        .is_some_and(|graph| candidate.graph.pre_main_compatible(graph)) =>
            {
                Some(0)
            }
            _ if self.revision.arrangement().main_latency_frames() == 0
                && previous.revision.arrangement().main_latency_frames() == 0 =>
            {
                Some(0)
            }
            _ if previous.clocks.playing
                || previous.clocks.performance_frame != 0
                || previous.clocks.arrangement_frame != 0 =>
            {
                None
            }
            _ => Some(0),
        };
        // Paused away from the origin with a delay layout that cannot carry the
        // moved clock: the delay rings and processor histories are frozen.
        // Apply the interactive seek law at the kept cursor (device chains,
        // tails, compensation and mutable voices start empty) instead of
        // refusing every later revision until Stop.
        //
        // Private sampler scopes never reach this as a live edit (Pulse
        // #3792). A `resource_scope` revision comes only from
        // `ControlSamplerSources` (offline export and non-resident service
        // snapshots). Every ordinary interactive constructor refuses it, and
        // the resident desktop sampler carries only `device_resource_scope`.
        // Only the CURRENT console runtime accepts it, and that runtime
        // refuses every live handoff before planning. Its closed-stream
        // demand preview may still plan here, so the exclusion keeps that
        // preview a refusal like its commit.
        let relocate = (planned_transfer.is_none() || force_restart)
            && !self.handoff_policy.current_sampler_console
            && !self.revision.requires_control_sampler_sources();
        if let Some(movement) = hosted_effect_move
            && demand.is_none()
            && !compensation_pair.is_some_and(|(next, old)| {
                next.can_transfer_hosted_effect_clock_from(
                    old,
                    movement.source,
                    movement.destination,
                    movement.clock,
                )
            })
        {
            return Err(SessionPlaybackError::LatencyLayoutChanged);
        }
        if let Some(movement) = hosted_move
            && demand.is_none()
        {
            let (next, old) = self
                .compensation
                .as_mut()
                .zip(previous.compensation.as_ref())
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            // Prepare only the unpublished clock before changing the donor.
            next.copy_hosted_move_from(old, movement.request.donor, movement.request.receiver)
                .map_err(|_| SessionPlaybackError::LatencyLayoutChanged)?;
        }
        self.finalize_compensation_plan(
            previous,
            preflight,
            foreign_handoff,
            CompensationInput {
                has_groups,
                demand,
                restart,
                source_transfer,
                anchor,
            },
            main_delay::CompensationFinalizeState {
                donor_epoch_matches,
                first_compensation,
                fresh_history,
                group_route_track,
                verified_flat_group_faders,
                planned_transfer,
                relocate,
                mapped_main_clock,
            },
        )
    }
}
