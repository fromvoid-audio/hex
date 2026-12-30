//! Return/Main/track detached effect and mutable tail budgeting, final chain validation, and sampler rebinding.
use super::super::super::*;
use super::super::compensation_plan::CompensationPlan;
use super::route_and_suppression::RouteAndSuppressionPlan;
use super::timing_and_continuity::TimingAndContinuityPlan;

mod details;

pub(super) struct TailBudgetInput<'a, 'c> {
    pub(super) comp: &'a CompensationPlan,
    pub(super) confirmed_insert: bool,
    pub(super) continuous_insert: bool,
    pub(super) main_pass_cut: Option<hex_lattice::NativeRemovalTransition>,
    pub(super) tail_policy: DeviceEditTailPolicy,
    pub(super) cut_tails: bool,
    pub(super) first_compensation: bool,
    pub(super) relocate: bool,
    pub(super) hosted_effect_move:
        Option<super::super::super::super::hosted_track_effect_move::HostedEffectCut>,
    pub(super) hosted_reorder: Option<(usize, FreshHistory)>,
    pub(super) source_transfer: Option<&'a crate::source_effect_stage::SourceEffectTransfer>,
    pub(super) continuation: Option<&'a hex_lattice::ForeignConfigurationContinuation<'c>>,
    pub(super) clock_transfer: u8,
}

pub(in super::super) struct TailBudgetPlan {
    pub(in super::super) tail_cuts: TailCuts,
    pub(in super::super) clock_transfer: u8,
    pub(in super::super) active_tail_groups: [bool; SESSION_TAIL_GROUP_CAPACITY],
    pub(in super::super) receiver_power_off_slots: [Option<u16>; MAX_TRACKS],
    pub(in super::super) old_track_tail_slots: [Option<usize>; MAX_TRACKS],
    pub(in super::super) track_insert_transitions:
        [Option<hex_lattice::NativeInsertTransition>; MAX_TRACKS],
    pub(in super::super) completed_foreign_suffixes: [Option<usize>; MAX_TRACKS],
    pub(in super::super) cut_track_suffixes: [Option<usize>; MAX_TRACKS],
    pub(in super::super) old_track_mutable_tail_slots: [Option<usize>; MAX_TRACKS],
    pub(in super::super) cut_mutable_gateoffs: [bool; MAX_TRACKS],
    pub(in super::super) power_off_mutable: [bool; MAX_TRACKS],
    pub(in super::super) power_off_through_receiver: [bool; MAX_TRACKS],
    pub(in super::super) retain_mutable_sends: [bool; MAX_TRACKS],
    pub(in super::super) old_track_tail_metadata:
        [Option<(usize, Option<hex_lattice::StereoMatrix>)>; MAX_TRACKS],
    pub(in super::super) old_track_tail_output_active: [bool; MAX_TRACKS],
    pub(in super::super) return_tail_plan: ReturnEffectTailPlan,
    pub(in super::super) reorder_cut: Option<usize>,
}

impl TailBudgetPlan {
    pub(in super::super) fn empty() -> Self {
        Self {
            clock_transfer: 0,
            active_tail_groups: [false; SESSION_TAIL_GROUP_CAPACITY],
            receiver_power_off_slots: [None; MAX_TRACKS],
            old_track_tail_slots: [None; MAX_TRACKS],
            track_insert_transitions: [None; MAX_TRACKS],
            completed_foreign_suffixes: [None; MAX_TRACKS],
            cut_track_suffixes: [None; MAX_TRACKS],
            old_track_mutable_tail_slots: [None; MAX_TRACKS],
            cut_mutable_gateoffs: [false; MAX_TRACKS],
            power_off_mutable: [false; MAX_TRACKS],
            power_off_through_receiver: [false; MAX_TRACKS],
            retain_mutable_sends: [false; MAX_TRACKS],
            old_track_tail_metadata: [None; MAX_TRACKS],
            old_track_tail_output_active: [false; MAX_TRACKS],
            tail_cuts: TailCuts::default(),
            return_tail_plan: ReturnEffectTailPlan::empty(),
            reorder_cut: None,
        }
    }
}

impl SessionPlayback {
    /// Delay from this track's fader, or from Main's input when the track is
    /// gone, to the audible output of the current graph.
    fn frames_to_output(&self, track: Option<TrackId>) -> u32 {
        let arrangement = self.revision.arrangement();
        let Some(graph) = arrangement.signal_graph.as_ref() else {
            return arrangement.main_latency_frames();
        };
        let arrival = track
            .and_then(|id| graph.track_index(id))
            .and_then(|index| graph.track_output_arrival(index))
            .unwrap_or_else(|| graph.main_input_arrival());
        arrangement.main_latency_frames().saturating_sub(arrival)
    }

    #[inline(never)]
    pub(super) fn plan_tail_budgets_and_chains_into(
        &mut self,
        previous: &Self,
        timing: &TimingAndContinuityPlan,
        routes: &RouteAndSuppressionPlan,
        input: TailBudgetInput<'_, '_>,
        out: &mut TailBudgetPlan,
    ) -> Result<(), SessionPlaybackError> {
        let TailBudgetInput {
            comp,
            confirmed_insert,
            continuous_insert,
            main_pass_cut,
            tail_policy,
            cut_tails,
            first_compensation,
            relocate,
            hosted_effect_move,
            hosted_reorder,
            source_transfer,
            continuation,
            mut clock_transfer,
        } = input;
        let ends_verified_group_history = |index| comp.ends_verified_group_history(index);
        let analytic_owner_matches = &timing.analytic_owner_matches;
        let reenabled_release_receivers = &timing.reenabled_release_receivers;
        let track_map = &routes.track_map;
        let powered_off_receivers = &routes.powered_off_receivers;
        let faded_chain_track = routes.faded_chain_track;
        let active_tail_groups = &mut out.active_tail_groups;
        let receiver_power_off_slots = &mut out.receiver_power_off_slots;
        out.tail_cuts = TailCuts::default();
        let reserved_tail_voices = if cut_tails {
            // Detached owners retire with the predecessor.
            for (slot, track) in previous.tails.track_ids.iter().enumerate() {
                if previous.tails.output_active[slot]
                    || previous.tails.mutable_instruments[slot].is_some()
                {
                    out.tail_cuts.add(previous.frames_to_output(*track));
                }
            }
            self.scratch
                .releases
                .retain(|release| release.location.tail_group().is_none());
            active_tail_groups.fill(false);
            receiver_power_off_slots.fill(None);
            self.scratch.releases.len()
        } else {
            self.plan_active_tail_groups_into(
                previous,
                reenabled_release_receivers,
                track_map,
                active_tail_groups,
                receiver_power_off_slots,
            )?
        };

        let old_track_tail_slots = &mut out.old_track_tail_slots;
        old_track_tail_slots.fill(None);
        let track_insert_transitions = &mut out.track_insert_transitions;
        track_insert_transitions.fill(None);
        let completed_foreign_suffixes = &mut out.completed_foreign_suffixes;
        completed_foreign_suffixes.fill(None);
        let cut_track_suffixes = &mut out.cut_track_suffixes;
        cut_track_suffixes.fill(None);
        let old_track_mutable_tail_slots = &mut out.old_track_mutable_tail_slots;
        old_track_mutable_tail_slots.fill(None);
        let cut_mutable_gateoffs = &mut out.cut_mutable_gateoffs;
        cut_mutable_gateoffs.fill(false);
        let power_off_mutable = &mut out.power_off_mutable;
        power_off_mutable.fill(false);
        let power_off_through_receiver = &mut out.power_off_through_receiver;
        power_off_through_receiver.fill(false);
        let retain_mutable_sends = &mut out.retain_mutable_sends;
        retain_mutable_sends.fill(false);
        let old_track_tail_metadata = &mut out.old_track_tail_metadata;
        old_track_tail_metadata.fill(None);
        let old_track_tail_output_active = &mut out.old_track_tail_output_active;
        old_track_tail_output_active.fill(false);
        let mut tail_processor_count = 0_usize;
        let mut tail_runtime_bytes = 0_usize;
        // The existing retained-tail pool is shared by Track, Return and Main.
        // Current processors keep their constructor/admission allowance; the
        // complete current+retained owners are separately charged below.
        let mut suffix_entry_count = 0_usize;
        let sample_rate = self.revision.arrangement().sample_rate();
        let old_main = &previous.revision.arrangement().main_device_chain;
        let new_main = &self.revision.arrangement().main_device_chain;
        let return_tail_plan = &mut out.return_tail_plan;
        let mut tail_budget = crate::session_playback::return_effect_tails::ReturnTailBudget {
            processor_count: &mut tail_processor_count,
            runtime_bytes: &mut tail_runtime_bytes,
            entry_count: &mut suffix_entry_count,
        };
        ReturnEffectTailPlan::preflight_into(
            crate::session_playback::return_effect_tails::ReturnTailPreflightContext {
                old_buses: previous.revision.arrangement().return_buses(),
                old_chains: &previous.return_chains,
                old_tails: &previous.return_effect_tails,
                new_buses: self.revision.arrangement().return_buses(),
                new_chains: &self.return_chains,
                sample_rate,
                continuation,
                tail_policy,
            },
            &mut tail_budget,
            return_tail_plan,
            |chain, start| validate_foreign_tail_sources(self, chain, start),
        )?;
        return_tail_plan.preflight_main(
            crate::session_playback::return_effect_tails::MainTailPreflightContext {
                old: &previous.main_chain,
                current: &self.main_chain,
                pre_main_arrival: previous
                    .revision
                    .arrangement()
                    .signal_graph
                    .as_ref()
                    .map_or(0, |graph| graph.main_latency()),
                sample_rate,
                continuation,
                // The passive cut or exact approved restart ended this worker's
                // contribution. Off retains its authored ID, so the generic
                // same-ID policy would otherwise preserve its incompatible tail.
                tail_policy: if matches!(new_main.as_ref(), [off]
                        if off.bypassed && off.definition.as_ref().is_some_and(|factory| factory.is_powered_off()))
                    && (main_pass_cut.is_some()
                        || (confirmed_insert
                            && self
                                .main_chain
                                .main_pass_removal_from(&previous.main_chain)
                                .is_some()))
                {
                    DeviceEditTailPolicy::Cut
                } else {
                    tail_policy.for_chain(old_main, new_main)
                },
            },
            &mut tail_budget,
            |chain, start| validate_foreign_tail_sources(self, chain, start),
        )?;
        if clock_transfer == 2
            && self.compensation.is_none()
            && self
                .revision
                .arrangement()
                .signal_graph
                .as_ref()
                .is_some_and(|graph| !graph.needs_runtime())
            && !return_tail_plan.requires_main_clock(&previous.return_effect_tails)?
        {
            // Rebind preflight proved identical pre-Main routing/delays. This
            // candidate needs no routed/latency runtime and retains no live
            // Main suffix, so the donor's extended clock has no remaining
            // consumer. Leave its actual owner with the returning donor; do
            // not keep that constructor (and its native sources) alive forever.
            clock_transfer = 0;
        }
        // Live replacement can leave the incompatible original suffix with a
        // preflighted tail owner. Validate only the histories actually carried
        // into the candidate; an unchanged incompatible prefix still refuses.
        if !return_tail_plan.can_inherit_main(&self.main_chain, &previous.main_chain) {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        return_tail_plan.validate_main(&self.return_effect_tails, &previous.main_chain)?;
        for (slot, active) in active_tail_groups.iter().copied().enumerate() {
            if !active {
                continue;
            }
            let chain = previous
                .tails
                .groups
                .get(slot)
                .and_then(Option::as_ref)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let suffix_start = previous
                .tails
                .suffix_starts
                .get(slot)
                .copied()
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let suffix_entries = validate_tail_suffix(chain, suffix_start, sample_rate)?;
            suffix_entry_count = suffix_entry_count
                .checked_add(suffix_entries)
                .ok_or(SessionPlaybackError::ReleaseBankFull)?;
            if suffix_entry_count > MAX_RETAINED_SUFFIX_ENTRIES {
                return Err(SessionPlaybackError::ReleaseBankFull);
            }
            tail_processor_count = tail_processor_count
                .checked_add(chain.stateful_count())
                .ok_or(SessionPlaybackError::ReleaseBankFull)?;
            tail_runtime_bytes = tail_runtime_bytes
                .checked_add(chain.declared_pair_bytes())
                .ok_or(SessionPlaybackError::ReleaseBankFull)?;
            if let Some(tail) = previous
                .tails
                .mutable_instruments
                .get(slot)
                .and_then(Option::as_ref)
                .filter(|tail| !tail.committed_is_quiescent())
            {
                tail_processor_count = tail_processor_count
                    .checked_add(1 + tail.runtime.midi_processor_count())
                    .ok_or(SessionPlaybackError::ReleaseBankFull)?;
                tail_runtime_bytes = tail_runtime_bytes
                    .checked_add(tail.runtime.declared_pair_bytes())
                    .ok_or(SessionPlaybackError::ReleaseBankFull)?;
            }
            if tail_processor_count > hex_lattice::MAX_STATEFUL_PROCESSORS
                || tail_runtime_bytes > hex_lattice::processor_pair_limit_bytes()
            {
                return Err(SessionPlaybackError::ReleaseBankFull);
            }
        }
        for release in &mut self.scratch.releases {
            if release.location.tail_group().is_some() {
                continue;
            }
            let source_effects_continue = source_transfer.is_some_and(|transfer| {
                release.source_origin.is_some_and(|origin| {
                    self.source_effects
                        .has_continued_source(transfer, origin.source)
                })
            });
            let audio_plan = shared_sources::plan_release_audio_owner(
                release,
                previous,
                self.revision.as_ref(),
                analytic_owner_matches,
                source_effects_continue,
            )?;
            let Some(old_index) = audio_plan.old_receiver else {
                continue;
            };
            // The source receiver owns Power Off, including voices from other
            // MIDI contributors. Previously detached suffixes were skipped above.
            if powered_off_receivers[old_index] {
                let cut = release.sample_frame(previous.clocks.performance_frame)?;
                release.voice.power_off_at(cut, sample_rate);
                release
                    .voice
                    .detach(&previous.analytic_state.analytic_continuations);
                release.continuation = None;
                release.inline_tuning_owned = false;
            }
            if let Some(current) = audio_plan.current_receiver {
                release.location = ReleaseLocation::new(current, None)?;
                continue;
            }
            if cut_tails {
                out.tail_cuts
                    .add(previous.frames_to_output(Some(release.track_id)));
                release.location = ReleaseLocation::new(usize::MAX, None)?;
                continue;
            }
            let Some(old_chain) = previous.device_chains.get(old_index) else {
                return Err(SessionPlaybackError::DeviceRuntime);
            };
            let old_track = previous
                .revision
                .arrangement()
                .tracks()
                .get(old_index)
                .ok_or(SessionPlaybackError::UnknownTrack)?;
            let suffix_start =
                tail_runtime_suffix_start(old_chain, old_track.instrument_position())?;
            if release.source_origin.is_none() && !old_track.instrument_suffix_needs_tail() {
                continue;
            }
            let already_assigned = old_track_tail_slots
                .get(old_index)
                .copied()
                .flatten()
                .is_some();
            let Some(slot) = old_track_tail_slots
                .get(old_index)
                .copied()
                .flatten()
                .or_else(|| {
                    (0..self.tails.groups.len()).find(|slot| {
                        self.tails.groups.get(*slot).is_some_and(Option::is_none)
                            && !active_tail_groups.get(*slot).copied().unwrap_or(true)
                            && !old_track_tail_slots.contains(&Some(*slot))
                    })
                })
            else {
                return Err(SessionPlaybackError::ReleaseBankFull);
            };
            if let Some(old_slot) = old_track_tail_slots.get_mut(old_index) {
                *old_slot = Some(slot);
            } else {
                return Err(SessionPlaybackError::ReleaseBankFull);
            }
            if let Some(metadata) = old_track_tail_metadata.get_mut(old_index) {
                *metadata = Some((suffix_start, old_track.instrument_suffix_matrix()));
            } else {
                return Err(SessionPlaybackError::ReleaseBankFull);
            }
            if let Some(active) = old_track_tail_output_active.get_mut(old_index) {
                *active = !old_chain.committed_range_is_quiescent(suffix_start..old_chain.len());
            } else {
                return Err(SessionPlaybackError::DeviceRuntime);
            }
            if !already_assigned {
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
                if tail_processor_count > hex_lattice::MAX_STATEFUL_PROCESSORS
                    || tail_runtime_bytes > hex_lattice::processor_pair_limit_bytes()
                    || suffix_entry_count > MAX_RETAINED_SUFFIX_ENTRIES
                {
                    return Err(SessionPlaybackError::ReleaseBankFull);
                }
            }
            let group = u16::try_from(slot).map_err(|_| SessionPlaybackError::ReleaseBankFull)?;
            release.location = ReleaseLocation::new(usize::MAX, Some(group))?;
        }
        if cut_tails {
            let receivers = self.route_state.routes.len();
            self.scratch
                .releases
                .retain(|release| release.location.track_index() < receivers);
        }

        let mut reorder_cut = hosted_reorder.map(|(index, _)| index);
        // A source can be silent while its committed effect suffix still has
        // delayed or recursive output. Retain a detached old suffix even when
        // no MIDI release owner is available to carry it. Track gain, balance,
        // mute and solo only change the output mix: an otherwise compatible
        // chain inherits history under those new controls, without capturing
        // duplicate tails or consuming the finite retirement bank.
        for old_index in 0..previous.route_state.routes.len() {
            // The donor's fade already ended its contribution. The fresh
            // receiver must never inherit or render a detached donor tail.
            if hosted_effect_move.is_some_and(|movement| old_index == movement.source)
                || reorder_cut == Some(old_index)
                || ends_verified_group_history(old_index)
            {
                continue;
            }
            let old_route = previous
                .route_state
                .routes
                .get(old_index)
                .ok_or(SessionPlaybackError::UnknownTrack)?;
            if faded_chain_track == Some(old_route.id) {
                continue;
            }
            if old_track_tail_slots
                .get(old_index)
                .copied()
                .flatten()
                .is_some()
            {
                continue;
            }
            let old_track = previous
                .revision
                .arrangement()
                .tracks()
                .get(old_index)
                .ok_or(SessionPlaybackError::UnknownTrack)?;
            let old_chain = previous
                .device_chains
                .get(old_index)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let suffix_start =
                tail_runtime_suffix_start(old_chain, old_track.instrument_position())?;
            *old_track_tail_output_active
                .get_mut(old_index)
                .ok_or(SessionPlaybackError::DeviceRuntime)? =
                !old_chain.committed_range_is_quiescent(suffix_start..old_chain.len());
            let candidate_index = routes.candidate_index(old_index);
            let detached = candidate_index.is_none_or(|candidate_index| {
                let Some(candidate_track) =
                    self.revision.arrangement().tracks().get(candidate_index)
                else {
                    return true;
                };
                let Some(candidate_chain) = self.device_chains.get(candidate_index) else {
                    return true;
                };
                let candidate_suffix_start = candidate_track.instrument_position();
                let staged_reorder = self
                    .device_transitions
                    .native_removal
                    .and_then(|pending| pending.reordered_track(previous))
                    == Some(old_route.id)
                    && candidate_chain.is_exact_native_reorder_from(old_chain);
                if staged_reorder {
                    reorder_cut = Some(old_index);
                }
                let exact_chain_configuration = old_chain.len() == candidate_chain.len()
                    && configuration_matches_continuation(
                        old_chain,
                        candidate_chain,
                        0..old_chain.len(),
                        continuation,
                    );
                // An append can leave the old chain processing at the same
                // origin, including an active hosted endpoint. Keep its
                // history on the current path instead of also asking it to
                // render a detached tail. Delay/clock admission is separate.
                let native_zero_latency_append = !relocate
                    && candidate_chain.len() == old_chain.len() + 1
                    && candidate_track.device_chain.len() == candidate_chain.len()
                    && candidate_track.device_chain.last().is_some_and(|node| {
                        node.foreign_processor().is_none()
                            && node.algorithmic_latency_frames() == Some(0)
                    });
                let retained_prefix_extension = old_chain.len() < candidate_chain.len()
                    && (first_compensation || native_zero_latency_append)
                    && configuration_matches_continuation(
                        old_chain,
                        candidate_chain,
                        0..old_chain.len(),
                        continuation,
                    );
                let retargetable_effect_configuration = !exact_chain_configuration
                    && old_chain.len() == candidate_chain.len()
                    && old_track.instrument_position() == candidate_suffix_start
                    && old_chain
                        .configuration_matches_range(candidate_chain, 0..candidate_suffix_start)
                    && candidate_chain.can_retarget_parameters_from_range(
                        old_chain,
                        candidate_suffix_start..old_chain.len(),
                    );
                let same_instrument_placement = old_track.instrument_position()
                    == candidate_suffix_start
                    && old_track.instrument_suffix_matrix()
                        == candidate_track.instrument_suffix_matrix();
                let moved_receiver = self
                    .device_transitions
                    .native_removal
                    .and_then(|pending| pending.track_move())
                    .is_some_and(|movement| movement.destination == candidate_index)
                    || hosted_effect_move
                        .is_some_and(|movement| movement.destination == candidate_index);
                // Pause freezes the timeline, but a monitored chain still owns
                // its plug-in endpoints. Prove the same single-stage insert
                // before trying to detach a tail that would reuse an endpoint.
                let monitored_insert = !previous.clocks.playing
                    && self.handoff_policy.require_continuous_insert
                    && tail_policy == DeviceEditTailPolicy::Preserve;
                let transition = ((continuous_insert || monitored_insert)
                    && !moved_receiver
                    && !relocate
                    && same_instrument_placement
                    && candidate_track.device_chain.len() == candidate_chain.len())
                .then(|| candidate_chain.native_insert_transition_from(old_chain, continuation))
                .flatten();
                if let Some(slot) = track_insert_transitions.get_mut(old_index) {
                    *slot = transition;
                }
                !same_instrument_placement
                    || !(staged_reorder
                        || exact_chain_configuration
                        || retargetable_effect_configuration
                        || retained_prefix_extension
                        || transition.is_some())
            });
            if !detached {
                continue;
            }
            if old_chain.committed_range_is_quiescent(suffix_start..old_chain.len()) {
                // An already drained suffix needs no tail. Leave its foreign
                // endpoints for retirement and inherit compatible native stages.
                if old_chain
                    .storage_view()
                    .entries()
                    .skip(suffix_start)
                    .any(|entry| entry.foreign_processor().is_some())
                    && validate_foreign_tail_sources(self, old_chain, suffix_start).is_ok()
                {
                    *completed_foreign_suffixes
                        .get_mut(old_index)
                        .ok_or(SessionPlaybackError::DeviceRuntime)? = Some(suffix_start);
                }
                continue;
            }
            let candidate_track =
                candidate_index.and_then(|index| self.revision.arrangement().tracks().get(index));
            let cut_obsolete = match candidate_track {
                _ if cut_tails => true,
                Some(candidate)
                    if tail_policy == DeviceEditTailPolicy::Cut
                        && old_track.instrument_id != candidate.instrument_id =>
                {
                    true
                }
                Some(candidate) => tail_policy
                    .for_chain(&old_track.device_chain, &candidate.device_chain)
                    .cut_obsolete_tail()?,
                None => false,
            };
            if cut_obsolete {
                if cut_tails {
                    out.tail_cuts
                        .add(previous.frames_to_output(Some(old_route.id)));
                }
                // The confirmed cut (or silent fenced cut) may discard residual
                // output from a changed track chain. Keep any matching prefix
                // and exclude a diverged suffix whose foreign bindings are
                // retired with the donor rather than reused in the candidate.
                let mut cut_start = suffix_start;
                if let Some(candidate_chain) =
                    candidate_index.and_then(|index| self.device_chains.get(index))
                {
                    while cut_start < old_chain.len()
                        && cut_start < candidate_chain.len()
                        && old_chain
                            .configuration_matches_range(candidate_chain, cut_start..cut_start + 1)
                    {
                        cut_start += 1;
                    }
                }
                if cut_start < old_chain.len()
                    && old_chain
                        .storage_view()
                        .entries()
                        .skip(cut_start)
                        .any(|entry| entry.foreign_processor().is_some())
                    && validate_foreign_tail_sources(self, old_chain, cut_start).is_ok()
                {
                    *cut_track_suffixes
                        .get_mut(old_index)
                        .ok_or(SessionPlaybackError::DeviceRuntime)? = Some(cut_start);
                }
                continue;
            }
            let Some(slot) = (0..self.tails.groups.len()).find(|slot| {
                self.tails.groups.get(*slot).is_some_and(Option::is_none)
                    && self
                        .tails
                        .mutable_instruments
                        .get(*slot)
                        .is_some_and(Option::is_none)
                    && !active_tail_groups.get(*slot).copied().unwrap_or(true)
                    && !old_track_tail_slots.contains(&Some(*slot))
                    && !old_track_mutable_tail_slots.contains(&Some(*slot))
            }) else {
                return Err(SessionPlaybackError::ReleaseBankFull);
            };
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
            if tail_processor_count > hex_lattice::MAX_STATEFUL_PROCESSORS
                || tail_runtime_bytes > hex_lattice::processor_pair_limit_bytes()
                || suffix_entry_count > MAX_RETAINED_SUFFIX_ENTRIES
            {
                return Err(SessionPlaybackError::ReleaseBankFull);
            }
            *old_track_tail_slots
                .get_mut(old_index)
                .ok_or(SessionPlaybackError::DeviceRuntime)? = Some(slot);
            *old_track_tail_metadata
                .get_mut(old_index)
                .ok_or(SessionPlaybackError::DeviceRuntime)? =
                Some((suffix_start, old_track.instrument_suffix_matrix()));
            *old_track_tail_output_active
                .get_mut(old_index)
                .ok_or(SessionPlaybackError::DeviceRuntime)? = true;
        }

        self.plan_mutable_tails_and_validate_into(
            previous,
            timing,
            routes,
            TailBudgetInput {
                comp,
                confirmed_insert,
                continuous_insert,
                main_pass_cut,
                tail_policy,
                cut_tails,
                first_compensation,
                relocate,
                hosted_effect_move,
                hosted_reorder,
                source_transfer,
                continuation,
                clock_transfer,
            },
            details::TailBudgetCounters {
                reserved_tail_voices,
                tail_processor_count,
                tail_runtime_bytes,
                suffix_entry_count,
                reorder_cut,
                clock_transfer,
            },
            out,
        )
    }
}
