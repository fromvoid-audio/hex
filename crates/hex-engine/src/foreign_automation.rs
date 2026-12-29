//! Control-prepared Arrangement curves for a foreign PCM parameter queue.
//! The host supplies exact-source SDK facts and proves the origin-run limit
//! before admission. This owner neither loads a plug-in nor publishes a graph.
pub(crate) mod storage;
use crate::Invalid;
use hex_lattice::foreign::{ForeignCurve, ForeignKnot as Knot};
use hex_lattice::{
    NativeInstrumentClock, foreign::ForeignModulationSamples, foreign::ForeignNote,
    foreign::ForeignProcessorNode, foreign::ForeignProcessors,
};
use hex_lattice_contract::{
    DeviceAutomationTarget, ForeignParameterPoint, MAX_FOREIGN_AUTOMATION_TARGETS as MAX_TARGETS,
    MAX_FOREIGN_PARAMETER_POINTS as MAX_POINTS,
};
use hex_lattice_contract::{DeviceContractError, ForeignProcessorBinding};
use hex_project::{AutomationInterpolation, AutomationPoint, DeviceAutomation, TempoMap};

pub(crate) mod candidate;
mod touch;

const MAX_QUANTUM_FRAMES: u16 = 256;
const AUTOMATION_POINT_LIMIT: Invalid =
    Invalid("vst3 automation exceeds the per-quantum point limit");

pub use hex_lattice::foreign::ForeignParameterCapability as ParameterCapability;

/// One physical processing quantum's admitted extent. A run ends at an SDK
/// slice cut, a missing origin or any origin that does not advance by one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuantumProfile {
    pub frames: u16,
    pub max_runs: u16,
    // A normal Arrangement traversal is interrupted only by a loop wrap.
    // SDK slices and gaps in an advancing Arrangement clock do not revisit
    // its cuts. Hard transport jumps can still use the checked physical queue.
    max_traversals: u16,
}

impl QuantumProfile {
    /// Use when no Arrangement clock or loop geometry constrains the origins.
    pub const fn arbitrary(frames: u16, max_runs: u16) -> Self {
        Self {
            frames,
            max_runs,
            max_traversals: max_runs,
        }
    }

    /// Start with one run, allow the seven SDK timing cuts, and bound loop
    /// wraps by their minimum spacing.
    pub(crate) fn arrangement(frames: u16, region: Option<hex_project::LoopRegion>) -> Self {
        Self::arrangement_with_loop(frames, region.filter(|region| region.enabled()))
    }

    fn arrangement_with_loop(frames: u16, region: Option<hex_project::LoopRegion>) -> Self {
        let wraps = region.map_or(0, |region| {
            u64::from(frames.saturating_sub(1)).div_ceil(region.end() - region.start())
        });
        Self {
            frames,
            max_runs: (8 + wraps).min(u64::from(frames)) as u16,
            max_traversals: (1 + wraps).min(u64::from(frames)) as u16,
        }
    }

    /// Reserve one wrap even when the loop is disabled. This permits the
    /// compatible instrument loop edits described by `keeps_instrument_epoch`.
    pub fn for_arrangement_instrument(
        frames: u16,
        region: Option<hex_project::LoopRegion>,
    ) -> Self {
        Self::arrangement(frames, region).with_one_wrap()
    }

    fn with_one_wrap(mut self) -> Self {
        self.max_runs = self.max_runs.max(self.frames.min(9));
        self.max_traversals = self.max_traversals.max(self.frames.min(2));
        self
    }

    /// The unchanged marker's wrap budget covers toggles in both directions.
    /// Another range can also replace any marker when both fill a quantum and
    /// one quantum cannot contain a wrap of each. Delayed audio can hold a
    /// wrap to the old start. From there the new end must be at least a
    /// quantum ahead, or already passed so that it never wraps. A disabled
    /// range meets the same bound, because enabling it keeps the worker.
    /// Clearing the loop leaves at most the old marker's one held wrap.
    ///
    /// This compares two adjacent markers. Older markers matter only when
    /// several loop edits land within one quantum. The queue then still
    /// checks its actual points against the fixed limit.
    ///
    /// Keeping the worker matters beyond its own state: a fresh one detaches
    /// the whole old chain as a tail, which is refused while another hosted
    /// effect in that chain keeps its worker.
    pub fn keeps_effect_epoch(
        frames: Option<u16>,
        before: Option<hex_project::LoopRegion>,
        after: Option<hex_project::LoopRegion>,
    ) -> bool {
        if before == after {
            return true;
        }
        if before.zip(after).is_some_and(|(before, after)| {
            before.start() == after.start() && before.end() == after.end()
        }) {
            return true;
        }
        let Some(frames) = frames.filter(|frames| *frames != 0).map(u64::from) else {
            return false;
        };
        let fills_quantum =
            |region: hex_project::LoopRegion| region.end() - region.start() >= frames;
        before.is_none_or(fills_quantum)
            && after.is_none_or(fills_quantum)
            && before.zip(after).is_none_or(|(before, after)| {
                after
                    .end()
                    .checked_sub(before.start())
                    .is_none_or(|distance| distance == 0 || distance >= frames)
            })
    }

    fn point_bounds(self, interior: usize) -> (usize, usize) {
        let endpoints = 2 * usize::from(self.max_runs);
        let bound = |traversals| {
            usize::from(self.frames).min(endpoints + interior * usize::from(traversals))
        };
        (bound(self.max_traversals), bound(self.max_runs))
    }

    /// Each active range must fit the worker's one-wrap reservation. The
    /// instrument receives undelayed Arrangement origins, so live handoff
    /// can check any wrap already staged in the open quantum at the real cut.
    pub fn keeps_instrument_epoch(
        frames: u16,
        before: Option<hex_project::LoopRegion>,
        after: Option<hex_project::LoopRegion>,
    ) -> bool {
        before == after
            || [before, after].into_iter().all(|region| {
                region.is_none_or(|region| {
                    !region.enabled() || region.end() - region.start() >= u64::from(frames)
                })
            })
    }
}

#[derive(Debug, PartialEq)]
pub struct Program {
    lanes: Vec<Lane>,
    profile: QuantumProfile,
    point_budget: usize,
    shared_peak: bool,
}

#[derive(Debug, PartialEq)]
struct Lane {
    id: u32,
    knots: Vec<Knot>,
    previewable: bool,
    overlay: Option<touch::Overlay>,
}

/// An engine-owned program paired to the graph's original worker epoch.
#[derive(Debug)]
pub struct BoundProgram {
    program: Program,
    binding: ForeignProcessorBinding,
    sample_rate: u32,
    revision: std::num::NonZeroU64,
}

impl BoundProgram {
    /// The graph owner supplies its proven origin-run bound. Source facts
    /// supply the class, rate, quantum extent and admissible SDK parameter
    /// IDs and a fresh source-issued revision when the program changes.
    pub fn prepare(
        lanes: &[DeviceAutomation],
        source: hex_lattice::foreign::ForeignAutomationSource<'_>,
        tempo: &TempoMap,
        max_runs: u16,
    ) -> Result<Option<Self>, Invalid> {
        if !source.binding.is_valid() {
            return Err(Invalid("invalid foreign automation source binding"));
        }
        if source.sample_rate != tempo.sample_rate() {
            return Err(Invalid("foreign automation source and tempo rates differ"));
        }
        let revision = source.revision;
        Ok(Program::prepare_source(
            lanes,
            source,
            tempo,
            QuantumProfile::arbitrary(source.quantum_frames, max_runs),
        )?
        .map(|program| Self {
            program,
            binding: source.binding,
            sample_rate: source.sample_rate,
            revision,
        }))
    }

    pub fn borrow(&self) -> hex_lattice::foreign::ForeignAutomation<'_> {
        hex_lattice::foreign::ForeignAutomation::new(self.binding, self.revision, &self.program)
    }
}

/// Immutable revision-owned programs. Callback lookup borrows the original
/// backing and requires the exact prepared endpoint binding.
#[derive(Default)]
pub(crate) struct Programs(Vec<BoundProgram>);

impl Programs {
    pub(crate) fn prepare(
        mut programs: Vec<BoundProgram>,
        arrangement: &crate::Project,
        reserved_bytes: usize,
    ) -> Result<Self, Invalid> {
        if programs.len() > hex_lattice::MAX_STATEFUL_PROCESSORS {
            return Err(Invalid("foreign automation program count exceeds capacity"));
        }
        programs.sort_unstable_by_key(|program| program.binding);
        if programs
            .windows(2)
            .any(|pair| pair[0].binding == pair[1].binding)
        {
            return Err(Invalid("duplicate foreign automation source binding"));
        }
        let mut bytes = programs
            .capacity()
            .checked_mul(std::mem::size_of::<BoundProgram>())
            .ok_or(Invalid("foreign automation storage size overflow"))?;
        for program in &programs {
            let mut nodes = arrangement
                .tracks
                .iter()
                .flat_map(|track| track.device_chain.iter())
                .chain(
                    arrangement
                        .return_buses
                        .iter()
                        .flat_map(|bus| bus.device_chain.iter()),
                )
                .chain(arrangement.main_device_chain.iter())
                .filter(|node| {
                    node.automation.foreign().is_none()
                        && node.sample_rate == program.sample_rate
                        && node.device_id == program.binding.instance
                        && matches!(
                            node.definition,
                            Some(hex_lattice::PreparedProcessorFactory::Foreign(facts))
                                if facts.binding() == Some(program.binding)
                                    && facts.quantum_frames() == program.program.profile.frames
                        )
                });
            if nodes.next().is_none() || nodes.next().is_some() {
                return Err(Invalid(
                    "foreign automation source differs from the prepared graph",
                ));
            }
            bytes = bytes
                .checked_add(
                    program
                        .program
                        .backing_bytes()
                        .ok_or(Invalid("foreign automation storage size overflow"))?,
                )
                .ok_or(Invalid("foreign automation storage size overflow"))?;
        }
        if bytes > reserved_bytes {
            return Err(Invalid("foreign automation storage exceeds reservation"));
        }
        Ok(Self(programs))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn admits_loop(&self, region: Option<hex_project::LoopRegion>) -> bool {
        self.0.iter().all(|bound| {
            let profile = bound.program.profile;
            QuantumProfile::arrangement(profile.frames, region).max_runs <= profile.max_runs
        })
    }

    pub(crate) fn visit_storage<'a>(
        &'a self,
        ledger: &mut crate::AudioRootStorageLedger<'a>,
    ) -> Result<(), crate::AudioStorageError> {
        Self::visit_program_storage(&self.0, ledger)
    }

    pub(crate) fn visit_program_storage<'a>(
        programs: &'a Vec<BoundProgram>,
        ledger: &mut crate::AudioRootStorageLedger<'a>,
    ) -> Result<(), crate::AudioStorageError> {
        if programs.capacity() != 0 {
            ledger.vec(programs)?;
        }
        for bound in programs {
            ledger.vec(&bound.program.lanes)?;
            for lane in &bound.program.lanes {
                ledger.vec(&lane.knots)?;
            }
        }
        Ok(())
    }

    fn for_binding(
        &self,
        binding: ForeignProcessorBinding,
    ) -> Option<hex_lattice::foreign::ForeignAutomation<'_>> {
        let index = self
            .0
            .binary_search_by_key(&binding, |program| program.binding)
            .ok()?;
        Some(self.0[index].borrow())
    }

    fn attach<'a>(
        &'a self,
        node: ForeignProcessorNode<'a>,
    ) -> Result<ForeignProcessorNode<'a>, DeviceContractError> {
        let automation = node
            .prepared
            .binding()
            .and_then(|binding| self.for_binding(binding));
        if automation.is_some() && node.automation.is_some() {
            return Err(DeviceContractError::ForeignProcessingUnavailable);
        }
        Ok(ForeignProcessorNode {
            automation: automation.or(node.automation),
            ..node
        })
    }
}

/// Supply a revision's programs at the existing foreign render boundary.
/// Retained tails from a different source epoch do not match this table.
pub(crate) struct WithPrograms<'a> {
    pub(crate) programs: &'a Programs,
    pub(crate) inner: &'a mut dyn ForeignProcessors,
}

impl ForeignProcessors for WithPrograms<'_> {
    fn returns_post_trim(&self, node: ForeignProcessorNode<'_>) -> bool {
        self.inner.returns_post_trim(node)
    }

    fn process_segment(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.inner
            .process_segment(self.programs.attach(node)?, offset, frames, clock)
    }

    fn process_segment_with_parameters(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        parameters: &[ForeignParameterPoint],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.inner.process_segment_with_parameters(
            self.programs.attach(node)?,
            offset,
            frames,
            parameters,
            clock,
        )
    }

    fn process_segment_with_notes(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        parameters: &[ForeignParameterPoint],
        notes: &[ForeignNote],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.inner.process_segment_with_notes(
            self.programs.attach(node)?,
            offset,
            frames,
            parameters,
            notes,
            clock,
        )
    }

    fn process_segment_with_sidechain(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        sidechain: &[[f32; 2]],
        parameters: &[ForeignParameterPoint],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.inner.process_segment_with_sidechain(
            self.programs.attach(node)?,
            offset,
            frames,
            sidechain,
            parameters,
            clock,
        )
    }

    fn process_segment_with_modulation(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        lane: ForeignModulationSamples<'_>,
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.inner.process_segment_with_modulation(
            self.programs.attach(node)?,
            offset,
            frames,
            lane,
            clock,
        )
    }

    fn process_segment_with_modulations(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        lanes: &[ForeignModulationSamples<'_>],
        notes: &[ForeignNote],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.inner.process_segment_with_modulations(
            self.programs.attach(node)?,
            offset,
            frames,
            lanes,
            notes,
            clock,
        )
    }

    fn drain_output_notes(
        &mut self,
        node: ForeignProcessorNode<'_>,
        out: &mut hex_lattice::foreign::ForeignOutputEvents,
    ) -> Result<usize, DeviceContractError> {
        self.inner.drain_output_notes(node, out)
    }

    fn read_auxiliary_output(
        &mut self,
        node: ForeignProcessorNode<'_>,
        bus_index: usize,
        frame_offset: usize,
        dst: &mut [[f32; 2]],
    ) -> Result<bool, DeviceContractError> {
        self.inner
            .read_auxiliary_output(node, bus_index, frame_offset, dst)
    }

    fn committed_tail_is_drained(&self, node: ForeignProcessorNode<'_>) -> bool {
        self.inner.committed_tail_is_drained(node)
    }

    fn reject_callback(&mut self) {
        self.inner.reject_callback();
    }
}

mod program;
mod sparse;
pub(crate) use program::prepare_knots;
use program::{knot_reservation, touch_point_bounds};
#[cfg(test)]
mod tests;
