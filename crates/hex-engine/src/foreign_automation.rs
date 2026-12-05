//! Control-prepared Arrangement curves for a foreign PCM parameter queue.
//! The host supplies exact-source SDK facts and proves the origin-run limit
//! before admission. This owner neither loads a plug-in nor publishes a graph.
pub(crate) mod storage;
use crate::Invalid;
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
    /// A new full-quantum range can also start from an unmarked linear graph or
    /// replace a disabled marker with an earlier, nonoverlapping range.
    /// Successive admitted replacements move the range left, so a wrap into
    /// any older range starts at or beyond the new end. No second traversal
    /// can arrive from that origin. Short and overlapping replacements still
    /// need a new epoch because delayed origins may contain an earlier wrap.
    pub fn keeps_effect_epoch(
        frames: Option<u16>,
        before: Option<hex_project::LoopRegion>,
        after: Option<hex_project::LoopRegion>,
    ) -> bool {
        if before == after {
            return true;
        }
        let Some(after) = after else {
            return false;
        };
        if before
            .is_some_and(|before| before.start() == after.start() && before.end() == after.end())
        {
            return true;
        }
        let Some(frames) = frames.filter(|frames| *frames != 0).map(u64::from) else {
            return false;
        };
        after.enabled()
            && after.end() - after.start() >= frames
            && before.is_none_or(|before| {
                !before.enabled()
                    && before.end() - before.start() >= frames
                    && after.end() <= before.start()
            })
    }

    fn point_bounds(self, interior: usize) -> (usize, usize) {
        let endpoints = 2 * usize::from(self.max_runs);
        let bound = |traversals| {
            usize::from(self.frames).min(endpoints + interior * usize::from(traversals))
        };
        (bound(self.max_traversals), bound(self.max_runs))
    }

    /// With a shared origin of zero and at least one quantum between that
    /// origin and any loop end, even several edits inside a partial quantum
    /// cannot introduce a second wrap. Other loop changes need a fresh epoch.
    pub fn keeps_instrument_epoch(
        frames: u16,
        before: Option<hex_project::LoopRegion>,
        after: Option<hex_project::LoopRegion>,
    ) -> bool {
        before == after
            || [before, after].into_iter().all(|region| {
                region.is_none_or(|region| {
                    !region.enabled() || (region.start() == 0 && region.end() >= u64::from(frames))
                })
            })
    }
}

#[derive(Debug)]
pub struct Program {
    lanes: Vec<Lane>,
    profile: QuantumProfile,
    point_budget: usize,
}

#[derive(Debug)]
struct Lane {
    id: u32,
    knots: Vec<Knot>,
    overlay: Option<touch::Overlay>,
}

#[derive(Clone, Copy, Debug)]
struct Knot {
    frame: u64,
    value: f64,
    linear: bool,
    tension_millis: i16,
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

impl Program {
    fn prepare_arrangement_source(
        lanes: &[DeviceAutomation],
        source: hex_lattice::foreign::ForeignAutomationSource<'_>,
        tempo: &TempoMap,
        region: Option<hex_project::LoopRegion>,
        instrument: bool,
    ) -> Result<Option<Self>, Invalid> {
        let frames = source.quantum_frames;
        if instrument {
            let profile = QuantumProfile::for_arrangement_instrument(frames, region);
            return Self::prepare_source(lanes, source, tempo, profile);
        }
        if region.is_none_or(|region| !region.enabled()) {
            // Disabling retains delayed old loop origins. Enabling a loop may
            // add a wrap while the original worker still has a partial quantum.
            let retained = QuantumProfile::arrangement_with_loop(frames, region).with_one_wrap();
            match Self::prepare_source(lanes, source, tempo, retained) {
                // A project already saved with its loop disabled can contain
                // denser automation than an enabled loop could have admitted.
                Err(AUTOMATION_POINT_LIMIT) => {}
                result => return result,
            }
        }
        Self::prepare_source(
            lanes,
            source,
            tempo,
            QuantumProfile::arrangement(frames, region),
        )
    }

    fn prepare_source(
        lanes: &[DeviceAutomation],
        source: hex_lattice::foreign::ForeignAutomationSource<'_>,
        tempo: &TempoMap,
        profile: QuantumProfile,
    ) -> Result<Option<Self>, Invalid> {
        if source.unpersisted_parameters.len() > MAX_TARGETS
            || source
                .unpersisted_parameters
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
            || source.parameters.len() > MAX_TARGETS
            || source
                .parameters
                .windows(2)
                .any(|pair| pair[0].id >= pair[1].id)
            || source.unpersisted_parameters.iter().any(|&raw_id| {
                source
                    .parameters
                    .binary_search_by_key(&raw_id, |parameter| parameter.id)
                    .is_err()
            })
        {
            return Err(Invalid(
                "invalid foreign automation unpersisted parameter set",
            ));
        }
        if source.dense_parameters.is_empty() {
            return Self::prepare_with_unpersisted(
                lanes,
                source.class,
                source.parameters,
                source.unpersisted_parameters,
                tempo,
                profile,
            );
        }
        if source.dense_parameters.len() > hex_lattice::foreign::MAX_FOREIGN_MODULATION_TARGETS
            || source
                .dense_parameters
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
            || source.dense_parameters.iter().any(|&raw_id| {
                !source
                    .parameters
                    .iter()
                    .any(|parameter| parameter.id == raw_id && parameter.steps == 0)
                    || lanes.iter().any(|lane| {
                        lane.is_reading()
                            && lane.target == (DeviceAutomationTarget::Vst3 { parameter: raw_id })
                    })
            })
        {
            return Err(Invalid(
                "dense vst3 modulation conflicts with the authored queue",
            ));
        }
        // Dense lanes already supply their raw IDs at every sample. Other
        // metadata keeps its original sparse authored or static-base path.
        let mut sparse = [ParameterCapability {
            id: 0,
            steps: 0,
            normalized_base_bits: 0,
        }; MAX_TARGETS];
        let mut count = 0;
        for &parameter in source.parameters.iter().filter(|parameter| {
            source
                .dense_parameters
                .binary_search(&parameter.id)
                .is_err()
        }) {
            sparse[count] = parameter;
            count += 1;
        }
        let mut sparse_unpersisted = [0u32; MAX_TARGETS];
        let mut unpersisted_count = 0;
        for &raw_id in source
            .unpersisted_parameters
            .iter()
            .filter(|&&raw_id| source.dense_parameters.binary_search(&raw_id).is_err())
        {
            sparse_unpersisted[unpersisted_count] = raw_id;
            unpersisted_count += 1;
        }
        Self::prepare_with_unpersisted(
            lanes,
            source.class,
            &sparse[..count],
            &sparse_unpersisted[..unpersisted_count],
            tempo,
            profile,
        )
    }

    /// Compile authored read and exact canonical bases for the armed source.
    /// Parameters outside authored read receive constant SDK bases; stepped
    /// authored parameters use quantized holds. Every point shares the same
    /// physical quantum budget and origin-run admission.
    pub fn prepare(
        lanes: &[DeviceAutomation],
        class: [u8; 16],
        capabilities: &[ParameterCapability],
        tempo: &TempoMap,
        profile: QuantumProfile,
    ) -> Result<Option<Self>, Invalid> {
        Self::prepare_with_unpersisted(lanes, class, capabilities, &[], tempo, profile)
    }

    fn prepare_with_unpersisted(
        lanes: &[DeviceAutomation],
        class: [u8; 16],
        capabilities: &[ParameterCapability],
        unpersisted: &[u32],
        tempo: &TempoMap,
        profile: QuantumProfile,
    ) -> Result<Option<Self>, Invalid> {
        if class == [0; 16]
            || profile.frames == 0
            || profile.frames > MAX_QUANTUM_FRAMES
            || profile.max_runs == 0
            || profile.max_runs > profile.frames
            || profile.max_traversals == 0
            || profile.max_traversals > profile.max_runs
            || capabilities.windows(2).any(|pair| pair[0].id >= pair[1].id)
            || capabilities.iter().any(|parameter| {
                let value = f64::from_bits(parameter.normalized_base_bits);
                !value.is_finite() || !(0.0..=1.0).contains(&value)
            })
        {
            return Err(Invalid("invalid foreign automation admission profile"));
        }
        hex_project::validate_device_automation(lanes).map_err(|error| Invalid(error.0))?;
        let authored = lanes.iter().filter_map(|lane| match lane.target {
            DeviceAutomationTarget::Vst3 { parameter } if lane.is_reading() => {
                Some((parameter, lane))
            }
            _ => None,
        });
        for (id, lane) in authored.clone() {
            if lane.vst3_class != Some(class) {
                return Err(Invalid("foreign automation differs from the loaded class"));
            }
            if capabilities
                .binary_search_by_key(&id, |parameter| parameter.id)
                .is_err()
            {
                return Err(Invalid("foreign automation parameter is unavailable"));
            }
        }
        if capabilities.is_empty() {
            return Ok(None);
        }
        if capabilities.len() > MAX_TARGETS {
            return Err(Invalid("vst3 automation exceeds the armed parameter limit"));
        }
        let mut prepared = Vec::new();
        prepared
            .try_reserve_exact(capabilities.len())
            .map_err(|_| Invalid("could not reserve foreign automation lanes"))?;
        let mut arrangement_budget = 0;
        let mut physical_budget = 0;
        for parameter in capabilities {
            let id = parameter.id;
            let authored_lane = authored
                .clone()
                .find_map(|(candidate, lane)| (candidate == id).then_some(lane));
            let has_authored_points = authored_lane.is_some_and(|lane| !lane.points.is_empty());
            let has_touch = authored_lane.is_some_and(|lane| !lane.touch.is_empty());
            if !has_authored_points && !has_touch && unpersisted.binary_search(&id).is_ok() {
                continue;
            }
            let knots = if let Some(lane) = authored_lane.filter(|lane| !lane.points.is_empty()) {
                prepare_knots(&lane.points, parameter.steps, tempo)?
            } else {
                let mut knots = Vec::new();
                knots
                    .try_reserve_exact(1)
                    .map_err(|_| Invalid("could not reserve foreign canonical base"))?;
                knots.push(Knot {
                    frame: 0,
                    value: f64::from_bits(parameter.normalized_base_bits),
                    linear: false,
                    tension_millis: 0,
                });
                knots
            };
            let overlay = authored_lane
                .map(|lane| touch::Overlay::prepare(&lane.touch, &knots, parameter.steps, tempo))
                .transpose()?
                .flatten();
            let (arrangement_points, physical_points) = if let Some(overlay) = &overlay {
                overlay.point_bounds(profile)
            } else if knots.len() == 1 {
                // The SDK retains a constant value across slices and origin runs.
                (1, 1)
            } else {
                authored_point_bounds(&knots, profile)
            };
            arrangement_budget += arrangement_points;
            physical_budget += physical_points;
            if arrangement_budget > MAX_POINTS {
                return Err(AUTOMATION_POINT_LIMIT);
            }
            prepared.push(Lane { id, knots, overlay });
        }
        Ok(Some(Self {
            lanes: prepared,
            profile,
            // A seek can splice another origin into a partially staged quantum.
            // Check the actual output against the entire fixed queue in that
            // case. The PCM caller stages the queue and discards it on failure.
            point_budget: physical_budget.min(MAX_POINTS),
        }))
    }

    pub fn point_budget(&self) -> usize {
        self.point_budget
    }

    /// Retained lane, knot and touch-overlay allocation bytes. The outer owner accounts for
    /// its own inline or boxed storage separately.
    pub fn backing_bytes(&self) -> Option<usize> {
        self.lanes.iter().try_fold(
            self.lanes
                .capacity()
                .checked_mul(std::mem::size_of::<Lane>())?,
            |size, lane| {
                size.checked_add(
                    lane.knots
                        .capacity()
                        .checked_mul(std::mem::size_of::<Knot>())?,
                )?
                .checked_add(
                    lane.overlay
                        .as_ref()
                        .map_or(Some(0), touch::Overlay::backing_bytes)?,
                )
            },
        )
    }

    /// Fill caller-owned storage in physical frame order. The SDK interpolates
    /// between points for one parameter. Points on both sides of each adjacent
    /// discontinuity prevent an unintended ramp. Missing origins emit nothing.
    /// A missing span requires an SDK slice cut before chasing again. Constant
    /// lanes need only one value at the first valid origin: the SDK retains it
    /// across slices, wraps and missing spans within this physical quantum.
    pub fn render_quantum(
        &self,
        origins: &[Option<u64>],
        slice_cuts: &[u16],
        output: &mut [ForeignParameterPoint],
    ) -> Result<usize, Invalid> {
        if origins.len() != usize::from(self.profile.frames)
            || output.len() < self.point_budget
            || slice_cuts.windows(2).any(|pair| pair[0] >= pair[1])
            || slice_cuts.first() == Some(&0)
            || slice_cuts
                .last()
                .is_some_and(|&cut| cut >= self.profile.frames)
        {
            return Err(Invalid(
                "foreign automation quantum differs from its admission",
            ));
        }

        let mut run_count = 0;
        for (index, origin) in origins.iter().enumerate() {
            if origin.is_none() {
                continue;
            }
            let cut = slice_cuts.binary_search(&(index as u16)).is_ok();
            if index > 0 && origins[index - 1].is_none() && !cut {
                return Err(Invalid(
                    "foreign automation origin resumed without a slice cut",
                ));
            }
            if cut || index == 0 || !continuous(origins[index - 1], *origin) {
                run_count += 1;
            }
        }
        if run_count > self.profile.max_runs {
            return Err(Invalid("foreign automation origin runs exceed admission"));
        }

        let output = &mut output[..self.point_budget];
        let first_origin = origins.iter().position(Option::is_some);
        let mut count = 0;
        let mut start = 0;
        while start < origins.len() {
            let Some(origin) = origins[start] else {
                start += 1;
                continue;
            };
            let mut end = start + 1;
            while end < origins.len()
                && continuous(origins[end - 1], origins[end])
                && slice_cuts.binary_search(&(end as u16)).is_err()
            {
                end += 1;
            }
            for lane in &self.lanes {
                if let [knot] = lane.knots.as_slice()
                    && lane.overlay.is_none()
                {
                    if first_origin == Some(start) {
                        lane.emit(start, knot.value, output, &mut count)?;
                    }
                } else {
                    lane.render_run(start, end, origin, output, &mut count)?;
                }
            }
            start = end;
        }
        output[..count].sort_unstable_by_key(|point| (point.frame, point.id));
        Ok(count)
    }
}

impl hex_lattice::foreign::ForeignAutomationProgram for Program {
    fn quantum_point_budget(&self) -> Option<usize> {
        Some(self.point_budget())
    }

    fn render_quantum(
        &self,
        origins: &[Option<u64>],
        slice_cuts: &[u16],
        output: &mut [ForeignParameterPoint],
    ) -> Result<usize, hex_lattice_contract::DeviceContractError> {
        self.render_quantum(origins, slice_cuts, output)
            .map_err(|_| hex_lattice_contract::DeviceContractError::ForeignProcessingFailed)
    }
}

fn continuous(previous: Option<u64>, next: Option<u64>) -> bool {
    previous
        .and_then(|frame| frame.checked_add(1))
        .is_some_and(|frame| Some(frame) == next)
}

fn knot_reservation(points: &[AutomationPoint], tempo: &TempoMap) -> Option<usize> {
    points.windows(2).try_fold(points.len(), |count, pair| {
        if pair[0].outgoing == AutomationInterpolation::Step || pair[0].beat == pair[1].beat {
            return Some(count);
        }
        let markers = tempo.points();
        let start = markers.partition_point(|marker| marker.beat() <= pair[0].beat);
        let end = markers.partition_point(|marker| marker.beat() < pair[1].beat);
        count.checked_add(end.checked_sub(start)?)
    })
}

fn prepare_knots(
    points: &[AutomationPoint],
    steps: u32,
    tempo: &TempoMap,
) -> Result<Vec<Knot>, Invalid> {
    let mut knots = Vec::<Knot>::new();
    let capacity = if steps == 0 {
        knot_reservation(points, tempo).ok_or(Invalid("foreign automation knot count overflow"))?
    } else {
        points.len()
    };
    knots
        .try_reserve_exact(capacity)
        .map_err(|_| Invalid("could not reserve foreign automation knots"))?;
    let mut push = |beat, value, linear, tension_millis, coincident: bool| -> Result<(), Invalid> {
        let frame = tempo
            .beat_to_frame(beat)
            .map_err(|error| Invalid(error.0))?;
        let knot = Knot {
            frame,
            value,
            linear,
            tension_millis,
        };
        if let Some(last) = knots
            .last_mut()
            .filter(|last| last.frame == frame && !coincident)
        {
            *last = knot;
        } else {
            knots.push(knot);
        }
        Ok(())
    };
    for (index, point) in points.iter().enumerate() {
        let value = f64::from(point.value.get());
        let next = points.get(index + 1);
        let continuous_seg = steps == 0
            && point.outgoing != AutomationInterpolation::Step
            && next.is_some_and(|next| next.beat > point.beat);
        let value = if steps == 0 {
            value
        } else {
            let steps = f64::from(steps);
            (value * steps).round() / steps
        };
        let coincident = index > 0 && points[index - 1].beat == point.beat;
        let markers = tempo.points();
        let split_markers = if continuous_seg && let Some(next) = next {
            let first = markers.partition_point(|marker| marker.beat() <= point.beat);
            let end = markers.partition_point(|marker| marker.beat() < next.beat);
            &markers[first..end]
        } else {
            &[]
        };
        // If no tempo markers split this segment, preserve exact curve tension on
        // the single frame span; across tempo changes, sample curve values at each
        // tempo marker and connect piecewise linearly.
        let tension = if split_markers.is_empty() {
            point.outgoing.curve_tension_millis()
        } else {
            0
        };
        push(point.beat, value, continuous_seg, tension, coincident)?;
        if continuous_seg && let Some(next) = next {
            for marker in split_markers {
                let fraction = (marker.beat().raw() - point.beat.raw()) as f64
                    / (next.beat.raw() - point.beat.raw()) as f64;
                let marker_value =
                    point
                        .outgoing
                        .interpolate(value, f64::from(next.value.get()), fraction);
                push(marker.beat(), marker_value, true, 0, false)?;
            }
        }
    }
    Ok(knots)
}

fn authored_point_bounds(knots: &[Knot], profile: QuantumProfile) -> (usize, usize) {
    // Two endpoints per run (also needed across adjacent origin jumps).
    // An interior corner costs one point, plus one for the old value just
    // before a step. A sliding window bounds those costs for any run.
    let cost = |index: usize| 1 + usize::from(step_before(knots, index).is_some());
    let mut first = 0;
    let mut window = 0;
    let mut most_interior = 0;
    for (index, knot) in knots.iter().enumerate() {
        window += cost(index);
        while knot.frame - knots[first].frame >= u64::from(profile.frames) {
            window -= cost(first);
            first += 1;
        }
        most_interior = most_interior.max(window);
    }
    profile.point_bounds(most_interior)
}

fn step_before(knots: &[Knot], index: usize) -> Option<f64> {
    let previous = knots.get(index.checked_sub(1)?)?;
    (!previous.linear && previous.value != knots[index].value).then_some(previous.value)
}

fn touch_point_bounds(
    frames: impl Iterator<Item = u64> + Clone,
    profile: QuantumProfile,
) -> (usize, usize) {
    // Each SDK/origin run has two endpoint points. Every interior cut adds
    // at most two more. Splitting a traversal into SDK runs does not repeat
    // the cuts; a wrap can revisit them. Bound each traversal using one
    // sliding window as wide as the physical quantum.
    let mut first = frames.clone().peekable();
    let mut window = 0usize;
    let mut most_knots = 0;
    for frame in frames {
        window += 1;
        while first
            .peek()
            .is_some_and(|&start| frame - start >= u64::from(profile.frames))
        {
            first.next();
            window -= 1;
        }
        most_knots = most_knots.max(window);
    }
    profile.point_bounds(2 * most_knots)
}

impl Lane {
    fn render_run(
        &self,
        start: usize,
        end: usize,
        origin: u64,
        output: &mut [ForeignParameterPoint],
        count: &mut usize,
    ) -> Result<(), Invalid> {
        if let Some(overlay) = self.overlay.as_ref() {
            return overlay.render_run(self, start, end, origin, output, count);
        }
        let last = origin
            .checked_add((end - start - 1) as u64)
            .ok_or(Invalid("foreign automation origin exceeds frame range"))?;
        let mut next = self.knots.partition_point(|knot| knot.frame <= origin);
        self.emit(start, self.value(origin, next), output, count)?;
        let mut emitted = start;
        while let Some(knot) = self.knots.get(next).filter(|knot| knot.frame <= last) {
            let offset = start + (knot.frame - origin) as usize;
            let paired = self
                .knots
                .get(next + 1)
                .filter(|outgoing| outgoing.frame == knot.frame);
            let previous = if paired.is_some() {
                // VST3 queues cannot hold two values at one offset. Preserve the
                // incoming ramp to the sample immediately before the jump.
                Some(self.value(knot.frame - 1, next))
            } else {
                step_before(&self.knots, next)
            };
            if let Some(previous) = previous
                && offset - 1 > emitted
            {
                self.emit(offset - 1, previous, output, count)?;
            }
            self.emit(offset, paired.unwrap_or(knot).value, output, count)?;
            next += usize::from(paired.is_some());
            emitted = offset;
            next += 1;
        }
        if emitted < end - 1 {
            self.emit(end - 1, self.value(last, next), output, count)?;
        }
        Ok(())
    }

    fn value(&self, frame: u64, next: usize) -> f64 {
        if next == 0 {
            return self.knots[0].value;
        }
        let left = self.knots[next - 1];
        if !left.linear {
            return left.value;
        }
        let Some(right) = self.knots.get(next) else {
            return left.value;
        };
        let fraction = (frame - left.frame) as f64 / (right.frame - left.frame) as f64;
        let shaped = hex_lattice::curve_shape(fraction, left.tension_millis);
        (left.value + (right.value - left.value) * shaped).clamp(0.0, 1.0)
    }

    fn emit(
        &self,
        offset: usize,
        normalized: f64,
        output: &mut [ForeignParameterPoint],
        count: &mut usize,
    ) -> Result<(), Invalid> {
        let slot = output
            .get_mut(*count)
            .ok_or(Invalid("foreign automation output exceeds admission"))?;
        *slot = ForeignParameterPoint {
            frame: offset as u16,
            id: self.id,
            normalized,
        };
        *count += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
