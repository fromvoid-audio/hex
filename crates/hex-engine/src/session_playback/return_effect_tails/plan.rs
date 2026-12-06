//! Preflight, commit validation, and capture operations for `ReturnEffectTailPlan`.

use super::*;

pub(in super::super) struct ReturnTailBudget<'a> {
    pub(in super::super) processor_count: &'a mut usize,
    pub(in super::super) runtime_bytes: &'a mut usize,
    pub(in super::super) entry_count: &'a mut usize,
}

/// Borrowed revision and policy context for return-bus tail preflight.
pub(in super::super) struct ReturnTailPreflightContext<'a> {
    pub(in super::super) old_buses: &'a [ReturnBus],
    pub(in super::super) old_chains: &'a [NativeRuntimeChain],
    pub(in super::super) old_tails: &'a ReturnEffectTailBank,
    pub(in super::super) new_buses: &'a [ReturnBus],
    pub(in super::super) new_chains: &'a [NativeRuntimeChain],
    pub(in super::super) sample_rate: u32,
    pub(in super::super) continuation:
        Option<&'a hex_lattice::ForeignConfigurationContinuation<'a>>,
    pub(in super::super) tail_policy: DeviceEditTailPolicy,
}

/// Borrowed main-chain inputs for main-bus tail preflight.
pub(in super::super) struct MainTailPreflightContext<'a> {
    pub(in super::super) old: &'a NativeRuntimeChain,
    pub(in super::super) current: &'a NativeRuntimeChain,
    pub(in super::super) pre_main_arrival: u32,
    pub(in super::super) sample_rate: u32,
    pub(in super::super) continuation:
        Option<&'a hex_lattice::ForeignConfigurationContinuation<'a>>,
    pub(in super::super) tail_policy: DeviceEditTailPolicy,
}

impl ReturnEffectTailPlan {
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn preflight(
        old_buses: &[ReturnBus],
        old_chains: &[NativeRuntimeChain],
        old_tails: &ReturnEffectTailBank,
        new_buses: &[ReturnBus],
        new_chains: &[NativeRuntimeChain],
        sample_rate: u32,
        processor_count: &mut usize,
        runtime_bytes: &mut usize,
        entry_count: &mut usize,
        continuation: Option<&hex_lattice::ForeignConfigurationContinuation<'_>>,
        tail_policy: DeviceEditTailPolicy,
    ) -> Result<Self, SessionPlaybackError> {
        let mut plan = Self::empty();
        Self::preflight_into(
            ReturnTailPreflightContext {
                old_buses,
                old_chains,
                old_tails,
                new_buses,
                new_chains,
                sample_rate,
                continuation,
                tail_policy,
            },
            &mut ReturnTailBudget {
                processor_count,
                runtime_bytes,
                entry_count,
            },
            &mut plan,
            |_, _| Ok(()),
        )?;
        Ok(plan)
    }

    pub(in super::super) fn preflight_into(
        ctx: ReturnTailPreflightContext<'_>,
        budget: &mut ReturnTailBudget<'_>,
        plan: &mut Self,
        mut validate_cut_foreign: impl FnMut(
            &NativeRuntimeChain,
            usize,
        ) -> Result<(), SessionPlaybackError>,
    ) -> Result<(), SessionPlaybackError> {
        let ReturnTailPreflightContext {
            old_buses,
            old_chains,
            old_tails,
            new_buses,
            new_chains,
            sample_rate,
            continuation,
            tail_policy,
        } = ctx;
        let ReturnTailBudget {
            processor_count,
            runtime_bytes,
            entry_count,
        } = budget;
        if old_buses.len() > MAX_RETURN_TRACKS
            || new_buses.len() > MAX_RETURN_TRACKS
            || old_chains.len() != old_buses.len()
            || new_chains.len() != new_buses.len()
        {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        plan.reset();
        let mut occupied = [false; RETURN_EFFECT_TAIL_CAPACITY];

        for (source_slot, tail) in old_tails.slots().iter().enumerate() {
            let Some(tail) = tail.as_ref().filter(|tail| tail.output_active) else {
                continue;
            };
            if tail.chain.committed_range_is_quiescent(0..tail.chain.len()) {
                continue;
            }
            let target_slot = occupied
                .iter()
                .position(|occupied| !occupied)
                .ok_or(SessionPlaybackError::ReleaseBankFull)?;
            occupied[target_slot] = true;
            plan.carry[source_slot] = Some((source_slot, target_slot));
            reserve_chain(
                &tail.chain,
                tail.active_start(),
                tail.return_id().is_none(),
                sample_rate,
                processor_count,
                runtime_bytes,
                entry_count,
            )?;
        }

        for (old_index, old_bus) in old_buses.iter().enumerate() {
            let old_chain = old_chains
                .get(old_index)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let new_index = new_buses.iter().position(|bus| bus.id == old_bus.id);
            if let DeviceEditTailPolicy::PoweredOffReturn(identity) = tail_policy
                && identity.owner() == hex_lattice::ProcessorChainOwner::Return(old_bus.id.value())
            {
                // The original now has its temporary removal bypass, so the
                // preflighted cut cannot be reclassified on that mutated chain.
                let exact = new_index.is_some_and(|index| {
                    let ([old], [off]) = (
                        old_bus.device_chain.as_ref(),
                        new_buses[index].device_chain.as_ref(),
                    ) else {
                        return false;
                    };
                    old.owner == identity.owner()
                        && off.owner == identity.owner()
                        && old.device_id == identity.device_id()
                        && off.device_id == identity.device_id()
                        && off.bypassed
                        && off
                            .definition
                            .as_ref()
                            .is_some_and(|factory| factory.is_powered_off())
                });
                if !exact {
                    return Err(SessionPlaybackError::DeviceRuntime);
                }
                // The original chain stays with the returned donor.
                continue;
            }
            if new_index.is_none() && tail_policy == DeviceEditTailPolicy::FadedReturn(old_bus.id) {
                // The old post-DSP output is already inaudible at the cut.
                // Leave the original chain with the returned donor.
                continue;
            }
            let inherits_current_bus = if let Some(new_index) = new_index {
                let new_chain = new_chains
                    .get(new_index)
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                let same_topology = old_chain.len() == new_chain.len();
                let same_configuration = same_topology
                    && super::super::handoff::configuration_matches_continuation(
                        old_chain,
                        new_chain,
                        0..old_chain.len(),
                        continuation,
                    );
                let retargetable_configuration = !same_configuration
                    && same_topology
                    && new_chain.can_retarget_parameters_from_range(old_chain, 0..old_chain.len());
                let history = if (same_configuration || retargetable_configuration)
                    && new_chain.can_inherit_from(old_chain)
                {
                    Some(ReturnBusHistory::Inherit)
                } else if tail_policy == DeviceEditTailPolicy::RequireConfirmation {
                    // The caller has proved continuous graph timing. Keep the
                    // original Return stages on one route around the insertion.
                    new_chain
                        .native_insert_transition_from(old_chain, continuation)
                        .map(ReturnBusHistory::SmoothInsert)
                } else {
                    None
                };
                if let Some(history) = history {
                    plan.bus_history[new_index] = history;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if inherits_current_bus {
                continue;
            }
            let no_outgoing_tail = old_bus.muted
                || old_bus.gain == 0.0
                || old_chain.committed_range_is_quiescent(0..old_chain.len());
            if let Some(index) = new_index {
                match tail_policy.for_chain(&old_bus.device_chain, &new_buses[index].device_chain) {
                    DeviceEditTailPolicy::Cut => {
                        // A muted Return still renders its devices. Retain
                        // compatible survivors before ruling out a detached tail.
                        let new_chain = new_chains
                            .get(index)
                            .ok_or(SessionPlaybackError::DeviceRuntime)?;
                        if new_chain.can_inherit_from(old_chain) {
                            plan.bus_history[index] = ReturnBusHistory::Inherit;
                        } else {
                            let mut start = 0;
                            while start < old_chain.len().min(new_chain.len())
                                && (super::super::handoff::configuration_matches_continuation(
                                    old_chain,
                                    new_chain,
                                    start..start + 1,
                                    continuation,
                                ) || new_chain.can_retarget_parameters_from_range(
                                    old_chain,
                                    start..start + 1,
                                ))
                            {
                                start += 1;
                            }
                            if start < old_chain.len()
                                && new_chain.can_inherit_from_excluding_old_range(
                                    old_chain,
                                    start..old_chain.len(),
                                )
                                && old_chain
                                    .storage_view()
                                    .entries()
                                    .skip(start)
                                    .any(|entry| entry.foreign_processor().is_some())
                                && validate_cut_foreign(old_chain, start).is_ok()
                            {
                                plan.bus_history[index] = ReturnBusHistory::InheritExcluding(start);
                            } else if !no_outgoing_tail {
                                return Err(SessionPlaybackError::DeviceRuntime);
                            }
                        }
                        continue;
                    }
                    policy if !no_outgoing_tail => {
                        policy.cut_obsolete_tail()?;
                    }
                    _ => {}
                }
            }
            if no_outgoing_tail {
                continue;
            }

            let target_slot = occupied
                .iter()
                .position(|occupied| !occupied)
                .ok_or(SessionPlaybackError::ReleaseBankFull)?;
            occupied[target_slot] = true;
            let capture = plan
                .capture
                .get_mut(old_index)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            *capture = Some((old_index, target_slot));
            reserve_chain(
                old_chain,
                0,
                false,
                sample_rate,
                processor_count,
                runtime_bytes,
                entry_count,
            )?;
        }

        Ok(())
    }

    pub(in super::super) fn preflight_main(
        &mut self,
        ctx: MainTailPreflightContext<'_>,
        budget: &mut ReturnTailBudget<'_>,
        mut validate_cut_foreign: impl FnMut(
            &NativeRuntimeChain,
            usize,
        ) -> Result<(), SessionPlaybackError>,
    ) -> Result<(), SessionPlaybackError> {
        let MainTailPreflightContext {
            old,
            current,
            pre_main_arrival,
            sample_rate,
            continuation,
            tail_policy,
        } = ctx;
        let ReturnTailBudget {
            processor_count,
            runtime_bytes,
            entry_count,
        } = budget;
        if tail_policy == DeviceEditTailPolicy::RequireConfirmation {
            self.main_insert_transition = current.native_insert_transition_from(old, continuation);
            if self.main_insert_transition.is_some() {
                return Ok(());
            }
        }
        let mut start = 0;
        let mut arrival = pre_main_arrival;
        while start < old.len().min(current.len())
            && (super::super::handoff::configuration_matches_continuation(
                old,
                current,
                start..start + 1,
                continuation,
            ) || current.can_retarget_parameters_from_range(old, start..start + 1))
        {
            arrival = arrival
                .checked_add(
                    old.algorithmic_latency_frames_for_entry(start)
                        .map_err(|_| SessionPlaybackError::DeviceRuntime)?
                        .ok_or(SessionPlaybackError::DeviceRuntime)?,
                )
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            start += 1;
        }
        if start == old.len() {
            return Ok(());
        }
        if !current.can_inherit_from_excluding_old_range(old, start..old.len()) {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        if old.committed_range_is_quiescent(start..old.len()) {
            // The original runtime has observed actual completion. A changed
            // endpoint may start fresh without copying that incompatible quiet
            // suffix or reserving a tail that will never produce more output.
            self.main_quiet_suffix = Some(start);
            return Ok(());
        }
        if tail_policy.cut_obsolete_tail()? {
            // Leave the suffix with the retiring graph. Keep any matching
            // prefix and exclude a diverged suffix whose foreign bindings are
            // retired with the donor rather than reused in the candidate.
            if old
                .storage_view()
                .entries()
                .skip(start)
                .any(|entry| entry.foreign_processor().is_some())
                && validate_cut_foreign(old, start).is_ok()
            {
                self.main_cut_suffix = Some(start);
            }
            return Ok(());
        }
        let target = (0..RETURN_EFFECT_TAIL_CAPACITY)
            .find(|slot| {
                !self
                    .carry
                    .iter()
                    .flatten()
                    .any(|(_, target)| target == slot)
                    && !self
                        .capture
                        .iter()
                        .flatten()
                        .any(|(_, target)| target == slot)
            })
            .ok_or(SessionPlaybackError::ReleaseBankFull)?;
        // Retain and charge the complete actual owner, including its inactive
        // prefix backing, although only the detached suffix is processed.
        reserve_chain(
            old,
            start,
            true,
            sample_rate,
            processor_count,
            runtime_bytes,
            entry_count,
        )?;
        self.main_capture = Some((target, start, arrival));
        Ok(())
    }
    pub(in super::super) fn main_excluded(&self, old_len: usize) -> std::ops::Range<usize> {
        self.main_capture
            .map(|(_, start, _)| start)
            .or(self.main_cut_suffix)
            .or(self.main_quiet_suffix)
            .map_or(0..0, |start| start..old_len)
    }
    pub(in super::super) fn can_inherit_main(
        &self,
        current: &NativeRuntimeChain,
        old: &NativeRuntimeChain,
    ) -> bool {
        if self.main_quiet_suffix.is_some() {
            current.can_inherit_with_completed_foreign_range(old, self.main_excluded(old.len()))
        } else {
            current.can_inherit_from_excluding_old_range(old, self.main_excluded(old.len()))
        }
    }

    pub(in super::super) fn transfer_main_history(
        &self,
        current: &mut NativeRuntimeChain,
        old: &mut NativeRuntimeChain,
    ) -> Result<(), SessionPlaybackError> {
        if let Some(transition) = self.main_insert_transition {
            current.transfer_history_with_native_insert_from(old, transition);
        } else if let Some(start) = self.main_cut_suffix {
            current
                .transfer_history_excluding_old_range(old, start..old.len())
                .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
        } else if let Some(start) = self.main_quiet_suffix {
            current
                .transfer_history_with_completed_foreign_range(old, start..old.len())
                .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
        } else {
            current.transfer_history_from(old);
        }
        Ok(())
    }
    pub(in super::super) fn validate_main(
        &self,
        bank: &ReturnEffectTailBank,
        old: &NativeRuntimeChain,
    ) -> Result<(), SessionPlaybackError> {
        if let Some((target, start, _)) = self.main_capture
            && (start >= old.len() || !bank.slots.get(target).is_some_and(Option::is_none))
        {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        Ok(())
    }
    pub(in super::super) fn capture_main(
        &self,
        bank: &mut ReturnEffectTailBank,
        current: &mut NativeRuntimeChain,
        old: &mut NativeRuntimeChain,
    ) -> Result<(), SessionPlaybackError> {
        self.validate_main(bank, old)?;
        if let Some((target, start, arrival)) = self.main_capture {
            current
                .transfer_history_excluding_old_range(old, start..old.len())
                .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
            old.begin_output_tail();
            let chain = std::mem::replace(old, NativeRuntimeChain::empty());
            bank.slots[target] = Some(ReturnEffectTail {
                chain,
                destination: TailDestination::Main {
                    suffix_start: start,
                    input_arrival: arrival,
                },
                matrix: None,
                gain: 1.0,
                muted: false,
                output_active: true,
                output_scratch: true,
            });
        }
        Ok(())
    }

    pub(in super::super) fn retained_storage_bytes(
        &self,
        old: &ReturnEffectTailBank,
        returns: &[NativeRuntimeChain],
        main: &NativeRuntimeChain,
    ) -> Option<usize> {
        let mut bytes = 0_usize;
        for (source, _) in self.carry.iter().flatten() {
            bytes = bytes.checked_add(
                old.slots
                    .get(*source)?
                    .as_ref()?
                    .chain
                    .accounted_storage_bytes()?,
            )?;
        }
        for (source, _) in self.capture.iter().flatten() {
            bytes = bytes.checked_add(returns.get(*source)?.accounted_storage_bytes()?)?;
        }
        if self.main_capture.is_some() {
            bytes = bytes.checked_add(main.accounted_storage_bytes()?)?;
        }
        Some(bytes)
    }
    pub(in super::super) fn captures_bus(&self) -> bool {
        self.capture.iter().any(Option::is_some)
    }
    pub(in super::super) fn transfer_bus_history(
        &self,
        index: usize,
        current: &mut NativeRuntimeChain,
        old: &mut NativeRuntimeChain,
    ) -> Result<(), SessionPlaybackError> {
        match self.bus_history.get(index) {
            Some(ReturnBusHistory::Inherit) => current.transfer_history_from(old),
            Some(ReturnBusHistory::InheritExcluding(start)) => {
                current
                    .transfer_history_excluding_old_range(old, *start..old.len())
                    .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
            }
            Some(ReturnBusHistory::SmoothInsert(transition)) => {
                current.transfer_history_with_native_insert_from(old, *transition);
            }
            Some(ReturnBusHistory::Fresh) | None => {}
        }
        Ok(())
    }

    /// Validate every source and destination together before the owner commit
    /// starts. This keeps an invariant error from partially moving the bank.
    pub(in super::super) fn validate_commit(
        &self,
        candidate: &ReturnEffectTailBank,
        previous: &ReturnEffectTailBank,
        previous_chains: &[NativeRuntimeChain],
        previous_buses: &[ReturnBus],
    ) -> Result<(), SessionPlaybackError> {
        for (source, target) in self.carry.iter().flatten().copied() {
            let (Some(Some(_)), Some(None)) =
                (previous.slots.get(source), candidate.slots.get(target))
            else {
                return Err(SessionPlaybackError::DeviceRuntime);
            };
        }
        for (source, target) in self.capture.iter().flatten().copied() {
            if previous_buses.get(source).is_none()
                || previous_chains.get(source).is_none()
                || !candidate.slots.get(target).is_some_and(Option::is_none)
            {
                return Err(SessionPlaybackError::DeviceRuntime);
            }
        }
        Ok(())
    }

    pub(in super::super) fn apply_carry(
        &self,
        candidate: &mut ReturnEffectTailBank,
        previous: &mut ReturnEffectTailBank,
    ) -> Result<(), SessionPlaybackError> {
        for (source, target) in self.carry.iter().flatten().copied() {
            let (Some(Some(_)), Some(None)) =
                (previous.slots.get(source), candidate.slots.get(target))
            else {
                return Err(SessionPlaybackError::DeviceRuntime);
            };
        }
        for (source, target) in self.carry.iter().flatten().copied() {
            let (Some(candidate_slot), Some(previous_slot)) = (
                candidate.slots.get_mut(target),
                previous.slots.get_mut(source),
            ) else {
                return Err(SessionPlaybackError::DeviceRuntime);
            };
            if candidate_slot.is_some() || previous_slot.is_none() {
                return Err(SessionPlaybackError::DeviceRuntime);
            }
            std::mem::swap(candidate_slot, previous_slot);
        }
        Ok(())
    }

    pub(in super::super) fn capture_buses(
        &self,
        candidate: &mut ReturnEffectTailBank,
        previous_chains: &mut [NativeRuntimeChain],
        previous_buses: &[ReturnBus],
    ) -> Result<(), SessionPlaybackError> {
        for (source, target) in self.capture.iter().flatten().copied() {
            if previous_buses.get(source).is_none()
                || previous_chains.get(source).is_none()
                || !candidate.slots.get(target).is_some_and(Option::is_none)
            {
                return Err(SessionPlaybackError::DeviceRuntime);
            }
        }
        for (old_index, target) in self.capture.iter().enumerate() {
            let Some((planned_index, target_slot)) = *target else {
                continue;
            };
            if planned_index != old_index {
                return Err(SessionPlaybackError::DeviceRuntime);
            }
            let bus = previous_buses
                .get(old_index)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let chain = previous_chains
                .get_mut(old_index)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let slot = candidate
                .slots
                .get_mut(target_slot)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            if slot.is_some() {
                return Err(SessionPlaybackError::DeviceRuntime);
            }
            let owned = std::mem::replace(chain, NativeRuntimeChain::empty());
            *slot = Some(ReturnEffectTail::new(owned, bus));
        }
        Ok(())
    }
}

fn reserve_chain(
    chain: &NativeRuntimeChain,
    active_start: usize,
    allow_unbounded_foreign: bool,
    sample_rate: u32,
    processor_count: &mut usize,
    runtime_bytes: &mut usize,
    entry_count: &mut usize,
) -> Result<(), SessionPlaybackError> {
    let active = active_start..chain.len();
    if !allow_unbounded_foreign && chain.range_has_unbounded_foreign_tail(active.clone()) {
        return Err(SessionPlaybackError::DeviceRuntime);
    }
    match chain
        .zero_input_drain_for_range(active)
        // The active range is validated by this caller; `None` therefore means
        // its serial finite declarations overflowed their aggregate bound.
        .ok_or(SessionPlaybackError::ReleaseBankFull)?
    {
        OutputTail::Finite { max_tail_frames } => {
            let horizon = u64::from(sample_rate)
                .checked_mul(MAX_FINITE_EFFECT_TAIL_SECONDS)
                .ok_or(SessionPlaybackError::ReleaseBankFull)?;
            if max_tail_frames > horizon {
                return Err(SessionPlaybackError::ReleaseBankFull);
            }
        }
        // The fixed tail bank retains this owner until Stop/seek or a proven
        // drain. A full bank refuses a later handoff without discarding it.
        OutputTail::Unbounded => {}
    }
    *processor_count = processor_count
        .checked_add(chain.stateful_count())
        .ok_or(SessionPlaybackError::ReleaseBankFull)?;
    *runtime_bytes = runtime_bytes
        .checked_add(chain.declared_pair_bytes())
        .ok_or(SessionPlaybackError::ReleaseBankFull)?;
    *entry_count = entry_count
        .checked_add(chain.len())
        .ok_or(SessionPlaybackError::ReleaseBankFull)?;
    if *processor_count > hex_lattice::MAX_STATEFUL_PROCESSORS
        || *runtime_bytes > 2 * hex_lattice::MAX_PROCESSOR_BANK_RUNTIME_BYTES
        || *entry_count > super::super::MAX_RETAINED_SUFFIX_ENTRIES
    {
        return Err(SessionPlaybackError::ReleaseBankFull);
    }
    Ok(())
}
