//! Control-only immutable program continuation before revision publication.
//! The predecessor is borrowed; only a unique candidate is changed. A worker
//! observation permits pruning but grants no graph or final Main authority.
use super::*;
use hex_lattice::{PreparedProcessorFactory, PreparedRuntimeInstance};
use hex_lattice_contract::ForeignProcessorBinding as Binding;
use std::num::NonZeroU64;

/// Original-worker pickup state or a separately witnessed stopped source fence.
/// Empty is an observed unprogrammed pickup or zero pickup prefix; it alone
/// does not prove that the callback has no unfinished keyed quantum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ForeignProgramFrontier {
    #[default]
    Unknown,
    Empty,
    Program(NonZeroU64),
    /// The exact compatible predecessor remains installed under a held stopped
    /// source fence. The caller must establish that `open_quantum` is the only
    /// other program any callback can still need. `worker_empty` records an
    /// actual empty worker receipt, not an inference from the stopped state.
    Stopped {
        open_quantum: Option<NonZeroU64>,
        worker_empty: bool,
    },
}

/// Read-only compiled status of one hosted VST3 device inside a
/// [`PreparedRevision`]'s Arrangement graph. Exposes only scalar identity
/// facts on control and grants no DSP, worker, endpoint, or publication custody.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompiledVst3DeviceState {
    /// Compiled with a live hosted foreign processor binding.
    Foreign(Binding),
    /// Compiled as an explicitly powered-off hosted effect placeholder.
    PoweredOff,
    /// Compiled as an unavailable or degraded pass-through placeholder.
    Unavailable,
}

impl PreparedRevision {
    /// The last hosted effect can supply the exact delay at the track fader.
    /// The callback must still verify the live instance and its dry history.
    pub fn retiring_track_input(&self, effect: hex_project::DeviceId) -> Option<(TrackId, u32)> {
        self.arrangement.tracks().iter().find_map(|track| {
            let node = track.device_chain.last()?;
            if node.device_id != effect.value()
                || node.device_type != hex_lattice_contract::VST3_DEVICE_TYPE_ID
                || track.instrument_position >= track.device_chain.len()
            {
                return None;
            }
            let Some(PreparedProcessorFactory::Foreign(facts)) = &node.definition else {
                return None;
            };
            facts.binding()?;
            let frames = facts.total_latency_frames();
            (frames > 0 && frames <= hex_lattice::MAX_MAIN_PASS_DELAY_FRAMES)
                .then_some((track.canonical_track_id()?, frames))
        })
    }

    /// Find a native stage that can leave a track without retiming any
    /// downstream effect. The live chain must still prove its actual fade,
    /// each surviving configuration and history before the edit can commit.
    pub fn zero_latency_removal_track(&self, effect: hex_project::DeviceId) -> Option<TrackId> {
        self.arrangement.tracks().iter().find_map(|track| {
            let node = track
                .device_chain
                .iter()
                .find(|node| node.device_id == effect.value())?;
            if matches!(
                node.device_type,
                hex_lattice_contract::VST3_DEVICE_TYPE_ID
                    | hex_lattice_contract::CLAP_DEVICE_TYPE_ID
            ) || node.algorithmic_latency_frames() != Some(0)
            {
                return None;
            }
            match &node.definition {
                Some(PreparedProcessorFactory::Legacy(factory))
                    if factory.supports_smoothed_bypass() => {}
                Some(PreparedProcessorFactory::Owned(factory))
                    if factory.supports_smoothed_bypass() => {}
                None => {}
                _ => return None,
            }
            track.canonical_track_id()
        })
    }

    /// Look up the compiled state of one hosted VST3 device in the prepared
    /// Arrangement by chain owner, instrument slot flag, and device ID.
    pub fn compiled_vst3_device_state(
        &self,
        owner: crate::ProcessorChainOwner,
        is_instrument: bool,
        device_id: u64,
    ) -> Option<CompiledVst3DeviceState> {
        let node = match owner {
            crate::ProcessorChainOwner::Track(track_id) => {
                let track = self.arrangement.tracks().iter().find(|track| {
                    track.canonical_track_id().map(TrackId::value) == Some(track_id)
                })?;
                if is_instrument {
                    track
                        .foreign_instrument
                        .as_ref()
                        .filter(|node| node.device_id == device_id)
                } else {
                    track
                        .device_chain
                        .iter()
                        .find(|node| node.device_id == device_id)
                }
            }
            crate::ProcessorChainOwner::Return(return_id) => {
                if is_instrument {
                    return None;
                }
                self.arrangement
                    .return_buses
                    .iter()
                    .find(|bus| bus.id.value() == return_id)?
                    .device_chain
                    .iter()
                    .find(|node| node.device_id == device_id)
            }
            crate::ProcessorChainOwner::Main => {
                if is_instrument {
                    return None;
                }
                self.arrangement
                    .main_device_chain
                    .iter()
                    .find(|node| node.device_id == device_id)
            }
            crate::ProcessorChainOwner::Source(_) => return None,
        }?;
        if node.device_type != hex_lattice_contract::VST3_DEVICE_TYPE_ID {
            return None;
        }
        match &node.definition {
            Some(PreparedProcessorFactory::Foreign(facts)) => {
                facts.binding().map(CompiledVst3DeviceState::Foreign)
            }
            Some(PreparedProcessorFactory::PoweredOff) => Some(CompiledVst3DeviceState::PoweredOff),
            None => Some(CompiledVst3DeviceState::Unavailable),
            Some(PreparedProcessorFactory::Legacy(_) | PreparedProcessorFactory::Owned(_)) => None,
        }
    }

    /// Count live VST3 `Foreign` processor bindings across the prepared
    /// Arrangement (track instruments and effect chains, return buses, main
    /// chain, and source effects).
    pub fn arrangement_vst3_binding_count(&self) -> usize {
        nodes(&self.arrangement)
            .chain(
                self.arrangement
                    .source_effects
                    .iter()
                    .flat_map(|stage| stage.instances.iter()),
            )
            .filter(|node| {
                node.device_type == hex_lattice_contract::VST3_DEVICE_TYPE_ID
                    && matches!(
                        &node.definition,
                        Some(PreparedProcessorFactory::Foreign(facts)) if facts.binding().is_some()
                    )
            })
            .count()
    }

    pub(crate) fn effect_curve_program(
        &self,
        identity: hex_lattice::ProcessorInstanceIdentity,
    ) -> Option<&hex_lattice::foreign::PreparedForeignAutomation> {
        nodes(&self.arrangement)
            .find(|node| {
                node.owner == identity.owner()
                    && node.device_id == identity.device_id()
                    && node.device_type == hex_lattice_contract::VST3_DEVICE_TYPE_ID
            })?
            .automation
            .foreign()
    }

    /// Whether the Arrangement can advance a retained worker's program key.
    pub fn has_arrangement_foreign_programs(&self) -> bool {
        nodes(&self.arrangement).any(|node| node.automation.foreign().is_some())
    }

    /// For each opted-in effect use its own input arrival to bound the
    /// retained clocks still in the copied compensation ring.
    pub(crate) fn proves_delayed_effect_clocks(
        &self,
        previous: &Self,
        history: Option<&crate::compensation::CompensationRuntime>,
        old_clock: NonZeroU64,
        new_clock: NonZeroU64,
        carries_clock: bool,
    ) -> bool {
        nodes(&self.arrangement).all(|node| {
            let Some(current) = node
                .automation
                .foreign()
                .filter(|program| program.effect_clock_splices())
            else {
                return true;
            };
            if self.authored_clock_epoch != new_clock
                || previous.authored_clock_epoch != old_clock
                || (old_clock != new_clock && !carries_clock)
            {
                return false;
            }
            let view = current.borrow();
            let Some(actual) = nodes(&previous.arrangement)
                .filter_map(|node| node.automation.foreign().map(|program| program.borrow()))
                .find(|program| program.binding == view.binding)
            else {
                return false;
            };
            if old_clock != new_clock && !view.retains_program_from(actual, actual.revision) {
                return false;
            }
            let Some(stage) = self
                .arrangement
                .signal_graph
                .as_ref()
                .and_then(|graph| graph.processor_latency(node.device_id, None))
            else {
                return false;
            };
            history
                .and_then(|history| history.oldest_pending_stage_clock(stage.upstream_frames))
                .is_none_or(|oldest| current.covers_effect_clock_range(oldest, new_clock))
        })
    }

    /// Whether an unchanged original binding has exhausted its bounded
    /// predecessor history. This is a control-side hint only: matching
    /// installation, a stopped fence and the open quantum must be established
    /// independently before pruning any program.
    pub fn needs_foreign_history_pruning_from(&self, previous: &Self) -> bool {
        nodes(&self.arrangement)
            .filter_map(|node| node.automation.foreign())
            .any(|program| {
                let binding = program.borrow().binding;
                nodes(&previous.arrangement)
                    .filter_map(|old| old.automation.foreign())
                    .any(|old| {
                        old.borrow().binding == binding
                            && old.storage_owners().count()
                                > hex_lattice::foreign::MAX_RETAINED_FOREIGN_PROGRAMS
                    })
            })
    }

    /// Preserve programs needed to finish the original worker's open quantum.
    /// Call before sharing/publication, using the actual preceding revision.
    /// Worker pickup values must come from that exact worker. Unknown/Empty
    /// conservatively retain bounded history; only an actual empty receipt can
    /// admit a matching first programme. Stopped requires the caller to hold
    /// the exact source fence through publication and independently validate
    /// the open quantum. This grants no source, worker, fence or publication
    /// authority. Failure consumes
    /// only this unpublished candidate.
    pub fn with_foreign_program_history_from(
        self,
        previous: &Self,
        received: impl FnMut(Binding) -> ForeignProgramFrontier,
    ) -> Result<Self, Invalid> {
        self.try_with_foreign_program_history_from(previous, received)?
            .ok_or(Invalid("foreign program chain requires fresh compilation"))
    }

    /// Apply the same history checks as [`Self::with_foreign_program_history_from`].
    /// An incremental candidate may share immutable chains with the canonical
    /// graph while a newer preview owns the worker history. Return `None` if
    /// a chain is shared or carries an older program so the caller can prepare
    /// a fresh candidate against the live predecessor. Invalid bindings, ambiguous
    /// revisions and unusable worker receipts remain errors.
    pub fn try_with_foreign_program_history_from(
        mut self,
        previous: &Self,
        mut received: impl FnMut(Binding) -> ForeignProgramFrontier,
    ) -> Result<Option<Self>, Invalid> {
        if !self.foreign_automation.is_empty() || !previous.foreign_automation.is_empty() {
            return Err(Invalid("legacy foreign program history is unsupported"));
        }
        self.authored_clock_epoch = if self
            .session()
            .timing()
            .same_map(previous.session().timing())
        {
            previous.authored_clock_epoch
        } else {
            previous
                .authored_clock_epoch
                .checked_add(1)
                .ok_or(Invalid("authored arrangement clock exhausted"))?
        };
        if self.has_arrangement_foreign_programs()
            && !self.arrangement.retain_foreign_programs(
                &previous.arrangement,
                [previous.authored_clock_epoch, self.authored_clock_epoch],
                &mut received,
            )?
        {
            return Ok(None);
        }
        Ok(Some(self))
    }
}

fn nodes(project: &PlaybackProject) -> impl Iterator<Item = &PreparedRuntimeInstance> {
    project
        .tracks
        .iter()
        .flat_map(|track| {
            track
                .foreign_instrument
                .iter()
                .chain(track.device_chain.iter())
        })
        .chain(
            project
                .return_buses
                .iter()
                .flat_map(|bus| bus.device_chain.iter()),
        )
        .chain(project.main_device_chain.iter())
}

fn node_shares_unchanged_foreign_program(
    node: &PreparedRuntimeInstance,
    previous: &PlaybackProject,
    clocks: [NonZeroU64; 2],
) -> Result<bool, Invalid> {
    if clocks[0] != clocks[1] {
        return Ok(false);
    }
    let Some(program) = node.automation.foreign() else {
        return Ok(false);
    };
    let binding = program.borrow().binding;
    let Some(PreparedProcessorFactory::Foreign(facts)) = &node.definition else {
        return Err(Invalid("foreign program candidate source differs"));
    };
    if facts.binding() != Some(binding) {
        return Err(Invalid("foreign program candidate source differs"));
    }
    let mut old = nodes(previous).filter(|old| {
        matches!(old.definition,
            Some(PreparedProcessorFactory::Foreign(old_facts)) if old_facts.binding() == Some(binding)
        )
    });
    let Some(old_node) = old.next() else {
        return Ok(false);
    };
    if old.next().is_some()
        || node.owner != old_node.owner
        || node.device_id != old_node.device_id
        || node.device_type != old_node.device_type
        || node.sample_rate != old_node.sample_rate
        || !matches!((&node.definition, &old_node.definition),
            (Some(PreparedProcessorFactory::Foreign(a)), Some(PreparedProcessorFactory::Foreign(b)))
                if a == b && a.binding() == Some(binding))
    {
        return Err(Invalid("foreign program predecessor source differs"));
    }
    let Some(old_program) = old_node.automation.foreign() else {
        return Ok(false);
    };
    if !program.shares_storage_with(old_program) {
        return Ok(false);
    }
    if !facts.is_instrument_profile() && !program.covers_effect_clock_range(clocks[1], clocks[1]) {
        return Ok(false);
    }
    Ok(true)
}

fn retain_node(
    node: &mut PreparedRuntimeInstance,
    previous: &PlaybackProject,
    clocks: [NonZeroU64; 2],
    received: &mut dyn FnMut(Binding) -> ForeignProgramFrontier,
) -> Result<bool, Invalid> {
    if node_shares_unchanged_foreign_program(node, previous, clocks)? {
        return Ok(true);
    }
    let Some(program) = node.automation.foreign() else {
        return Ok(true);
    };
    let binding = program.borrow().binding;
    let effect = matches!(node.definition, Some(PreparedProcessorFactory::Foreign(facts))
        if !facts.is_instrument_profile());
    if !matches!(node.definition, Some(PreparedProcessorFactory::Foreign(facts))
        if facts.binding() == Some(binding))
    {
        return Err(Invalid("foreign program candidate source differs"));
    }
    let mut old = nodes(previous).filter(|old| {
        matches!(old.definition,
            Some(PreparedProcessorFactory::Foreign(facts)) if facts.binding() == Some(binding)
        )
    });
    let Some(old_node) = old.next() else {
        if effect {
            node.automation
                .bind_foreign_effect_clock_on_control(clocks[1], false);
        }
        return Ok(true);
    };
    if old.next().is_some()
        || node.owner != old_node.owner
        || node.device_id != old_node.device_id
        || node.device_type != old_node.device_type
        || node.sample_rate != old_node.sample_rate
        || !matches!((&node.definition, &old_node.definition),
            (Some(PreparedProcessorFactory::Foreign(a)), Some(PreparedProcessorFactory::Foreign(b)))
                if a == b && a.binding() == Some(binding))
    {
        return Err(Invalid("foreign program predecessor source differs"));
    }
    // Changing a native stage can rebuild the chain while copying its VST3
    // program from the canonical graph. A preview may already have advanced
    // that same worker. Recompile instead of submitting a revision backwards.
    if old_node
        .automation
        .foreign()
        .is_some_and(|old| program.borrow().revision < old.borrow().revision)
    {
        return Ok(false);
    }
    if effect {
        let clock_splices = old_node
            .automation
            .foreign()
            .is_some_and(|old| clocks[0] != clocks[1] || old.effect_clock_splices());
        node.automation
            .bind_foreign_effect_clock_on_control(clocks[1], clock_splices);
    }
    let frontier = received(binding);
    if old_node.automation.foreign().is_none() {
        return if matches!(
            frontier,
            ForeignProgramFrontier::Empty
                | ForeignProgramFrontier::Stopped {
                    open_quantum: None,
                    worker_empty: true,
                }
        ) {
            Ok(true)
        } else {
            Err(Invalid(
                "first foreign program requires an observed empty worker frontier",
            ))
        };
    }
    let result = match frontier {
        ForeignProgramFrontier::Stopped { .. }
            if node
                .automation
                .foreign()
                .is_some_and(|program| program.effect_clock_splices()) =>
        {
            node.automation
                .retain_foreign_history_on_control(&old_node.automation, None)
        }
        ForeignProgramFrontier::Stopped { open_quantum, .. } => {
            let required = open_quantum.as_slice();
            node.automation
                .retain_selected_foreign_history_on_control(&old_node.automation, required)
        }
        ForeignProgramFrontier::Program(key) => node
            .automation
            .retain_foreign_history_on_control(&old_node.automation, Some(key)),
        ForeignProgramFrontier::Unknown | ForeignProgramFrontier::Empty => node
            .automation
            .retain_foreign_history_on_control(&old_node.automation, None),
    };
    result.map_err(|_| Invalid("foreign program history or frontier exceeds its contract"))?;
    if node.automation.foreign().is_some_and(|program| {
        program.effect_clock_splices() && !program.effect_clock_splice_fits()
    }) {
        return Err(Invalid(
            "vst3 effect tempo edit exceeds the open automation block",
        ));
    }
    Ok(true)
}

pub(crate) fn retain_project(
    project: &mut PlaybackProject,
    previous: &PlaybackProject,
    clocks: [NonZeroU64; 2],
    received: &mut dyn FnMut(Binding) -> ForeignProgramFrontier,
) -> Result<bool, Invalid> {
    if project.sample_rate != previous.sample_rate {
        return Err(Invalid("foreign program predecessor sample rate differs"));
    }
    for track in &mut project.tracks {
        if let Some(instrument) = &mut track.foreign_instrument
            && !retain_node(instrument, previous, clocks, received)?
        {
            return Ok(false);
        }
    }
    for chain in project
        .tracks
        .iter_mut()
        .map(|track| &mut track.device_chain)
        .chain(
            project
                .return_buses
                .iter_mut()
                .map(|bus| &mut bus.device_chain),
        )
        .chain(std::iter::once(&mut project.main_device_chain))
    {
        if !chain.iter().any(|node| node.automation.foreign().is_some()) {
            continue;
        }
        let mut all_shared_unchanged = true;
        for node in chain.iter() {
            if node.automation.foreign().is_some()
                && !node_shares_unchanged_foreign_program(node, previous, clocks)?
            {
                all_shared_unchanged = false;
                break;
            }
        }
        if all_shared_unchanged {
            continue;
        }
        let Some(nodes) = Arc::get_mut(chain) else {
            return Ok(false);
        };
        for node in nodes {
            if !retain_node(node, previous, clocks, received)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
