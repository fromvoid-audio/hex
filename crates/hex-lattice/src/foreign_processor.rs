//! Borrowed, fallible foreign graph processing, separate from rollbackable DSP.
//! The host retains actual source/endpoint/worker custody and performs final
//! host-format acceptance. A scalar declaration or state equality grants none.
mod events;
pub use events::*;

use crate::ProcessorChainOwner;
#[cfg(test)]
use crate::{NativeInstrumentClock, StereoFrame};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, ForeignParameterPoint, ForeignProcessorBinding,
    NativeDeviceState,
};
use std::{alloc::Layout, num::NonZeroU64, sync::Arc};

/// Control-validated facts for a copied foreign endpoint. No runtime factory,
/// native pointer or resource owner lives here. The host must bind these facts
/// and the node's exact current configuration to its actual admitted source,
/// output root, graph and transport epoch before exposing a borrowed endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreparedForeignProcessor {
    quantum: u16,
    processor_latency: u32,
    bridge_latency: u32,
    total_latency: u32,
    binding: Option<ForeignProcessorBinding>,
    output_tail: crate::OutputTail,
    instrument_profile: bool,
}
impl PreparedForeignProcessor {
    pub fn new(
        quantum: u16,
        processor_latency: u32,
        bridge_latency: u32,
    ) -> Result<Self, DeviceContractError> {
        if quantum == 0 || bridge_latency == 0 {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let total_latency = processor_latency
            .checked_add(bridge_latency)
            .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
        Ok(Self {
            quantum,
            processor_latency,
            bridge_latency,
            total_latency,
            binding: None,
            output_tail: crate::OutputTail::Unbounded,
            instrument_profile: false,
        })
    }
    /// Retain the exact existing source/endpoint binding in immutable graph
    /// facts. Native providers derive this from their actual prepared lease.
    /// The value itself grants no source or graph admission authority.
    pub fn with_binding(
        mut self,
        binding: ForeignProcessorBinding,
    ) -> Result<Self, DeviceContractError> {
        if !binding.is_valid() {
            return Err(DeviceContractError::InvalidId);
        }
        self.binding = Some(binding);
        Ok(self)
    }
    /// Source-validated residual bound, excluding the fixed latency above.
    /// This declaration alone cannot establish runtime quiescence or native
    /// custody. Hosts must still match the actual source and accepted drain.
    pub fn with_output_tail(mut self, tail: crate::OutputTail) -> Self {
        self.output_tail = tail;
        self
    }
    pub fn output_tail(self) -> crate::OutputTail {
        self.output_tail
    }
    /// Declare the zero-audio-input configuration used for instrument
    /// workers. The host still owns the actual source binding.
    pub fn with_instrument_profile(mut self) -> Self {
        self.instrument_profile = true;
        self
    }
    pub fn is_instrument_profile(self) -> bool {
        self.instrument_profile
    }
    pub fn binding(self) -> Option<ForeignProcessorBinding> {
        self.binding
    }
    pub fn quantum_frames(self) -> u16 {
        self.quantum
    }
    pub fn processor_latency_frames(self) -> u32 {
        self.processor_latency
    }
    pub fn bridge_latency_frames(self) -> u32 {
        self.bridge_latency
    }
    pub fn total_latency_frames(self) -> u32 {
        self.total_latency
    }
}

/// One SDK parameter observed on the exact selected source. Zero steps means
/// continuous. Raw parameter ID zero is valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForeignParameterCapability {
    pub id: u32,
    pub steps: u32,
    /// Exact restored SDK base as finite normalized f64 bits. This is the
    /// canonical value, independent of subsequent authored/manual DSP input.
    pub normalized_base_bits: u64,
}

/// Control-only authored capabilities from the original worker's preparation.
/// This view owns no worker, endpoint or authority to publish a graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForeignAutomationSource<'a> {
    pub binding: ForeignProcessorBinding,
    /// Unique immutable program revision issued by this original source owner.
    pub revision: NonZeroU64,
    pub class: [u8; 16],
    pub sample_rate: u32,
    pub quantum_frames: u16,
    /// Strictly increasing raw continuous parameter IDs with reserved dense
    /// modulation lanes (up to `MAX_FOREIGN_MODULATION_TARGETS`).
    pub dense_parameters: &'a [u32],
    /// Strictly increasing raw parameter IDs observed not to round-trip through
    /// the plug-in's `getState`/`setState` chunks. Active reading automation
    /// lanes still drive these IDs, while unlaned static-base overrides are
    /// omitted so live manual edits are not snapped back to a reset default.
    pub unpersisted_parameters: &'a [u32],
    /// Strictly increasing raw parameter IDs.
    pub parameters: &'a [ForeignParameterCapability],
}

impl ForeignAutomationSource<'_> {
    /// Primary reserved dense modulation parameter when present.
    pub fn dense_parameter(&self) -> Option<u32> {
        self.dense_parameters.first().copied()
    }
}

/// Frame-domain corner of an authored SDK automation curve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ForeignKnot {
    pub frame: u64,
    pub value: f64,
    pub linear: bool,
    pub tension_millis: i16,
}

/// A control-validated replacement range within an immutable SDK program.
/// The audio thread only borrows it while building the current parameter queue.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ForeignCurve {
    parameter: u32,
    first: usize,
    count: usize,
    knots: [ForeignKnot; 8],
}

impl ForeignCurve {
    pub fn between(parameter: u32, old: &[ForeignKnot], new: &[ForeignKnot]) -> Option<Self> {
        if old.len() != new.len()
            || new.is_empty()
            || new.windows(2).any(|p| p[0].frame > p[1].frame)
            || new.iter().any(|k| {
                !(0.0..=1.0).contains(&k.value) || !(-1000..=1000).contains(&k.tension_millis)
            })
        {
            return None;
        }
        let mut differences = old
            .iter()
            .zip(new)
            .enumerate()
            .filter_map(|(i, (a, b))| (a != b).then_some(i));
        let first = differences.next().unwrap_or(0);
        let last = differences.next_back().unwrap_or(first);
        let count = last - first + 1;
        let mut knots = [new[first]; 8];
        knots.get_mut(..count)?.copy_from_slice(&new[first..=last]);
        Some(Self {
            parameter,
            first,
            count,
            knots,
        })
    }

    pub fn parameter(&self) -> u32 {
        self.parameter
    }

    /// Check the two joins before indexing a borrowed program. The interior
    /// was validated on control, even if a caller supplies a different lane.
    pub fn fits(&self, base: &[ForeignKnot]) -> bool {
        let end = self.first + self.count;
        end <= base.len()
            && (self.first == 0 || base[self.first - 1].frame <= self.knots[0].frame)
            && base
                .get(end)
                .is_none_or(|next| self.knots[self.count - 1].frame <= next.frame)
    }

    pub fn replacements(&self) -> (usize, &[ForeignKnot]) {
        (self.first, &self.knots[..self.count])
    }
}

/// An immutable, control-prepared program that fills bounded storage for a
/// complete physical foreign processing quantum. This call borrows the program
/// and must perform no allocation, waiting or I/O.
pub trait ForeignAutomationProgram: Sync + std::any::Any {
    /// Control only. An independently compiled program must prove exact curve
    /// equality before it can stand in for the original during a tuning edit.
    fn same_curves_on_control(&self, _other: &dyn std::any::Any) -> bool {
        false
    }

    /// Bound for any admitted region of the quantum. Used by the graph
    /// owner before a clock splice combines independently compiled programs.
    fn quantum_point_budget(&self) -> Option<usize> {
        None
    }

    /// Control only. Refuse edits outside the original queue admission.
    fn prepare_curve(&self, _parameter: u32, _knots: &[ForeignKnot]) -> Option<ForeignCurve> {
        None
    }

    fn render_curve(
        &self,
        _curve: &ForeignCurve,
        _origins: &[Option<u64>],
        _cuts: &[u16],
        _output: &mut [ForeignParameterPoint],
    ) -> Result<usize, DeviceContractError> {
        Err(DeviceContractError::ForeignProcessingFailed)
    }

    fn render_quantum(
        &self,
        origins: &[Option<u64>],
        slice_cuts: &[u16],
        output: &mut [ForeignParameterPoint],
    ) -> Result<usize, DeviceContractError>;
}

/// A graph's prepared automation for one exact foreign endpoint. The graph
/// owner must admit the program and reserve a unique revision for it within
/// the binding's lifetime. Equal scalar bindings alone grant no SDK capability.
#[derive(Clone, Copy)]
pub struct ForeignAutomation<'a> {
    pub binding: ForeignProcessorBinding,
    pub revision: std::num::NonZeroU64,
    pub program: &'a dyn ForeignAutomationProgram,
    retained: &'a [Option<RetainedProgram>],
    preview: Option<&'a ForeignCurve>,
    /// Frame-coordinate identity for an explicitly admitted authored clock splice.
    /// Ordinary edits on the same Arrangement clock keep the same identity.
    pub authored_clock_epoch: Option<NonZeroU64>,
}

impl<'a> ForeignAutomation<'a> {
    /// Borrow one current program without retained versions.
    pub fn new(
        binding: ForeignProcessorBinding,
        revision: NonZeroU64,
        program: &'a dyn ForeignAutomationProgram,
    ) -> Self {
        Self {
            binding,
            revision,
            program,
            retained: &[],
            preview: None,
            authored_clock_epoch: None,
        }
    }

    fn program_at(self, revision: NonZeroU64) -> Option<&'a dyn ForeignAutomationProgram> {
        if revision == self.revision {
            Some(self.program)
        } else {
            self.retained
                .iter()
                .flatten()
                .find(|entry| entry.revision == revision)
                .map(|entry| entry.program.as_ref() as &dyn ForeignAutomationProgram)
        }
    }

    pub fn contains_revision(self, revision: NonZeroU64) -> bool {
        self.program_at(revision).is_some()
    }

    /// Both borrowed views resolve this key to the same immutable program on
    /// the same worker. Scalar revision equality does not prove custody.
    pub fn retains_program_from(self, previous: Self, revision: NonZeroU64) -> bool {
        self.binding == previous.binding
            && self
                .program_at(revision)
                .zip(previous.program_at(revision))
                .is_some_and(|(next, old)| std::ptr::eq(next, old))
    }

    /// Resolve a complete quantum without cloning or releasing an owner.
    pub fn render_revision(
        self,
        revision: NonZeroU64,
        origins: &[Option<u64>],
        cuts: &[u16],
        output: &mut [ForeignParameterPoint],
    ) -> Result<usize, DeviceContractError> {
        if revision == self.revision
            && let Some(curve) = self.preview
        {
            return self.program.render_curve(curve, origins, cuts, output);
        }
        self.program_at(revision)
            .ok_or(DeviceContractError::ForeignProcessingFailed)?
            .render_quantum(origins, cuts, output)
    }
}

/// Maximum historical programs retained beside a graph's current version.
/// A full set refuses on control; publication progress must permit pruning
/// before further versions can be admitted. This grants no native custody.
pub const MAX_RETAINED_FOREIGN_PROGRAMS: usize = 8;

#[derive(Clone)]
struct RetainedProgram {
    revision: NonZeroU64,
    clock_epoch: Option<NonZeroU64>,
    program: Arc<dyn ForeignAutomationProgram + Send>,
    bytes: usize,
}

/// Immutable graph data. Prepared and runtime entries share the allocation
/// on control. The callback borrows it without acquiring or releasing custody.
#[derive(Clone)]
pub struct PreparedForeignAutomation {
    binding: ForeignProcessorBinding,
    revision: NonZeroU64,
    clock_epoch: Option<NonZeroU64>,
    clock_splices: bool,
    program: Arc<dyn ForeignAutomationProgram + Send>,
    // Only the runtime copy changes. The Arc and retained programs stay immutable.
    preview: Option<ForeignCurve>,
    program_bytes: usize,
    storage_bytes: usize,
    retained: [Option<RetainedProgram>; MAX_RETAINED_FOREIGN_PROGRAMS],
}

impl PreparedForeignAutomation {
    /// The compiler supplies actual retained backing bytes beyond the inline
    /// program payload. Include both in the existing chain storage budget.
    pub fn new<P: ForeignAutomationProgram + Send + 'static>(
        binding: ForeignProcessorBinding,
        revision: NonZeroU64,
        program: P,
        backing_bytes: usize,
    ) -> Result<Self, DeviceContractError> {
        if !binding.is_valid() {
            return Err(DeviceContractError::InvalidId);
        }
        let layout = Layout::new::<[usize; 2]>()
            .extend(Layout::new::<P>())
            .map_err(|_| DeviceContractError::RuntimeBudgetExceeded)?
            .0
            .pad_to_align();
        let storage_bytes = layout
            .size()
            .checked_add(backing_bytes)
            .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
        Ok(Self {
            binding,
            revision,
            clock_epoch: None,
            clock_splices: false,
            program: Arc::new(program),
            preview: None,
            program_bytes: storage_bytes,
            storage_bytes,
            retained: std::array::from_fn(|_| None),
        })
    }

    /// Retain immutable versions from the exact previous binding. Call only
    /// while constructing a new graph on control. Keys may alias only the
    /// same actual allocation. Refusal leaves this owner unchanged. Retained
    /// fields use fixed inline storage; all Arc releases remain on control.
    pub fn retain_previous_on_control(
        &mut self,
        previous: &Self,
    ) -> Result<(), DeviceContractError> {
        self.retain_previous_since_on_control(previous, None)
    }

    /// Carry a source-monotonic history from its known received frontier.
    /// The caller must obtain `received` from the exact original worker, not
    /// from a current compiler key or a queued candidate. The received quantum
    /// may still be unfinished: retain that revision and every newer one.
    /// Native admission and observation validation remain the host's job.
    /// No existing graph is modified, and refusal leaves this owner unchanged.
    pub fn retain_received_on_control(
        &mut self,
        previous: &Self,
        received: NonZeroU64,
    ) -> Result<(), DeviceContractError> {
        if self.revision <= previous.revision
            || !previous.borrow().contains_revision(received)
            || previous
                .retained
                .iter()
                .flatten()
                .any(|entry| entry.revision >= previous.revision)
            || self
                .retained
                .iter()
                .flatten()
                .any(|entry| entry.revision >= self.revision)
        {
            return Err(DeviceContractError::ForeignProcessingFailed);
        }
        self.retain_previous_since_on_control(previous, Some(received))
    }

    /// Keep the predecessor's current program and precisely the additional
    /// predecessor revisions selected by the caller. The caller must establish
    /// that no omitted revision can be needed by any callback or graph; keys
    /// alone are not a source, installation, or quiescence witness. A refusal
    /// leaves both owners unchanged, including their actual allocations.
    pub fn retain_selected_on_control(
        &mut self,
        previous: &Self,
        required: &[NonZeroU64],
    ) -> Result<(), DeviceContractError> {
        if self.binding != previous.binding
            || self.revision <= previous.revision
            || required.len() > MAX_RETAINED_FOREIGN_PROGRAMS
            || required
                .iter()
                .any(|key| !previous.borrow().contains_revision(*key))
            || previous
                .retained
                .iter()
                .flatten()
                .any(|entry| entry.revision >= previous.revision)
            || self
                .retained
                .iter()
                .flatten()
                .any(|entry| entry.revision >= self.revision)
        {
            return Err(DeviceContractError::ForeignProcessingFailed);
        }
        let mut candidate = self.clone();
        let mut filtered = previous.clone();
        for owner in [&mut candidate, &mut filtered] {
            for slot in &mut owner.retained {
                if slot.as_ref().is_some_and(|entry| {
                    entry.revision != previous.revision && !required.contains(&entry.revision)
                }) {
                    let bytes = slot.as_ref().map_or(0, |entry| entry.bytes);
                    owner.storage_bytes = owner
                        .storage_bytes
                        .checked_sub(bytes)
                        .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
                    *slot = None;
                }
            }
        }
        candidate.retain_previous_on_control(&filtered)?;
        *self = candidate;
        Ok(())
    }

    fn retain_previous_since_on_control(
        &mut self,
        previous: &Self,
        received: Option<NonZeroU64>,
    ) -> Result<(), DeviceContractError> {
        if self.binding != previous.binding {
            return Err(DeviceContractError::ForeignProcessingFailed);
        }
        let mut candidate = self.clone();
        for slot in &mut candidate.retained {
            if slot
                .as_ref()
                .is_some_and(|entry| received.is_some_and(|received| entry.revision < received))
            {
                let bytes = slot.as_ref().map_or(0, |entry| entry.bytes);
                candidate.storage_bytes = candidate
                    .storage_bytes
                    .checked_sub(bytes)
                    .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
                *slot = None;
            }
        }
        let versions = std::iter::once((
            previous.revision,
            previous.clock_epoch,
            &previous.program,
            previous.program_bytes,
        ))
        .chain(previous.retained.iter().flatten().map(|entry| {
            (
                entry.revision,
                entry.clock_epoch,
                &entry.program,
                entry.bytes,
            )
        }));
        for (revision, clock_epoch, program, bytes) in versions {
            if received.is_some_and(|received| revision < received) {
                continue;
            }
            let existing = if revision == candidate.revision {
                Some((
                    candidate.clock_epoch,
                    &candidate.program,
                    candidate.program_bytes,
                ))
            } else {
                candidate
                    .retained
                    .iter()
                    .flatten()
                    .find(|entry| entry.revision == revision)
                    .map(|entry| (entry.clock_epoch, &entry.program, entry.bytes))
            };
            if let Some((existing_clock, existing, existing_bytes)) = existing {
                if existing_clock != clock_epoch
                    || !Arc::ptr_eq(existing, program)
                    || existing_bytes != bytes
                {
                    return Err(DeviceContractError::ForeignProcessingFailed);
                }
                continue;
            }
            let slot = candidate
                .retained
                .iter_mut()
                .find(|entry| entry.is_none())
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            candidate.storage_bytes = candidate
                .storage_bytes
                .checked_add(bytes)
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
            *slot = Some(RetainedProgram {
                revision,
                clock_epoch,
                program: Arc::clone(program),
                bytes,
            });
        }
        *self = candidate;
        Ok(())
    }

    /// Every actual owning field and its immutable allocation declaration.
    /// Inline retained slots are already included in the runtime entry stride.
    pub fn storage_owners(
        &self,
    ) -> impl Iterator<Item = (&Arc<dyn ForeignAutomationProgram + Send>, usize)> {
        std::iter::once((&self.program, self.program_bytes)).chain(
            self.retained
                .iter()
                .flatten()
                .map(|entry| (&entry.program, entry.bytes)),
        )
    }

    /// Bounded correspondence of graph views on one source. One view must
    /// own the other's exact current program, either current or retained.
    /// Revision numbers alone never establish this cross-revision relation.
    pub(crate) fn shares_current_program_history_with(&self, other: &Self) -> bool {
        fn contains(
            owner: &PreparedForeignAutomation,
            current: &PreparedForeignAutomation,
        ) -> bool {
            (owner.revision == current.revision
                && owner.program_bytes == current.program_bytes
                && Arc::ptr_eq(&owner.program, &current.program))
                || owner.retained.iter().flatten().any(|entry| {
                    entry.revision == current.revision
                        && entry.bytes == current.program_bytes
                        && Arc::ptr_eq(&entry.program, &current.program)
                })
        }
        self.binding == other.binding && (contains(self, other) || contains(other, self))
    }

    /// Compare current content only. Clock epochs and retained programs belong
    /// to the separate worker history check, which runs after compilation.
    pub(crate) fn same_curves_on_control(&self, other: &Self) -> bool {
        self.binding == other.binding
            && self.preview == other.preview
            && (self.revision == other.revision
                || self.program.same_curves_on_control(other.program.as_ref()))
    }

    /// Exact handle correspondence between prepared and runtime copies.
    pub fn shares_storage_with(&self, other: &Self) -> bool {
        self.binding == other.binding
            && self.revision == other.revision
            && self.clock_epoch == other.clock_epoch
            && self.clock_splices == other.clock_splices
            && self.program_bytes == other.program_bytes
            && Arc::ptr_eq(&self.program, &other.program)
            && self
                .retained
                .iter()
                .zip(&other.retained)
                .all(|(a, b)| match (a, b) {
                    (None, None) => true,
                    (Some(a), Some(b)) => {
                        a.revision == b.revision
                            && a.clock_epoch == b.clock_epoch
                            && a.bytes == b.bytes
                            && Arc::ptr_eq(&a.program, &b.program)
                    }
                    _ => false,
                })
    }

    pub fn storage_bytes(&self) -> usize {
        self.storage_bytes
    }

    /// Bind the unpublished current effect program to its Arrangement clock.
    /// Earlier versions preserve the exact clock under which they compiled.
    pub fn bind_effect_clock_on_control(&mut self, epoch: NonZeroU64, clock_splices: bool) {
        self.clock_epoch = Some(epoch);
        self.clock_splices = clock_splices;
    }

    pub fn effect_clock_splices(&self) -> bool {
        self.clock_splices
    }

    /// Admit the greatest possible sparse queue across all retained clock
    /// regions. A region can finish an earlier same-clock version so charge
    /// the largest such program on each clock once.
    pub fn effect_clock_splice_fits(&self) -> bool {
        use hex_lattice_contract::{MAX_FOREIGN_PARAMETER_POINTS, MAX_FOREIGN_TIMING_CHANGES};
        let mut clocks = [(None, 0usize); MAX_FOREIGN_TIMING_CHANGES + 1];
        let programs = std::iter::once((self.clock_epoch, self.program.as_ref())).chain(
            self.retained
                .iter()
                .flatten()
                .map(|old| (old.clock_epoch, old.program.as_ref())),
        );
        for (epoch, program) in programs {
            let Some(epoch) = epoch else {
                return false;
            };
            let Some(points) = program.quantum_point_budget() else {
                return false;
            };
            let Some(slot) = clocks
                .iter_mut()
                .find(|(key, _)| key.is_none() || *key == Some(epoch))
            else {
                return false;
            };
            *slot = (Some(epoch), slot.1.max(points));
        }
        clocks
            .into_iter()
            .fold(0usize, |total, (_, points)| total.saturating_add(points))
            <= MAX_FOREIGN_PARAMETER_POINTS
    }

    /// Prove a complete range still has compiled programs before accepting
    /// a graph that can read delayed frames from those clocks.
    pub fn covers_effect_clock_range(&self, oldest: NonZeroU64, newest: NonZeroU64) -> bool {
        newest.get().checked_sub(oldest.get()).is_some_and(|span| {
            span <= MAX_RETAINED_FOREIGN_PROGRAMS as u64
                && (oldest.get()..=newest.get()).all(|epoch| {
                    self.clock_epoch.is_some_and(|clock| clock.get() == epoch)
                        || self.retained.iter().flatten().any(|program| {
                            program
                                .clock_epoch
                                .is_some_and(|clock| clock.get() == epoch)
                        })
                })
        })
    }

    /// Resolve the effect input's delayed clock without moving an owner.
    /// A worker that has never crossed a retained clock keeps its existing
    /// current-program behaviour, including initial warm-up and legacy clocks.
    pub(crate) fn borrow_for_effect_clock(
        &self,
        epoch: Option<NonZeroU64>,
    ) -> Result<ForeignAutomation<'_>, DeviceContractError> {
        let mut view = self.borrow();
        view.authored_clock_epoch = self.clock_epoch;
        if let Some(epoch) = epoch
            && self.clock_splices
            && Some(epoch) != self.clock_epoch
        {
            let program = self
                .retained
                .iter()
                .flatten()
                .filter(|entry| entry.clock_epoch == Some(epoch))
                .max_by_key(|entry| entry.revision)
                .ok_or(DeviceContractError::ForeignProcessingFailed)?;
            view.preview = None;
            view.revision = program.revision;
            view.program = program.program.as_ref();
            view.authored_clock_epoch = Some(epoch);
        }
        Ok(view)
    }

    pub(crate) fn exchange_preview(&mut self, curve: Option<ForeignCurve>) -> Option<ForeignCurve> {
        std::mem::replace(&mut self.preview, curve)
    }

    pub fn borrow(&self) -> ForeignAutomation<'_> {
        ForeignAutomation {
            binding: self.binding,
            revision: self.revision,
            program: self.program.as_ref(),
            retained: &self.retained,
            preview: self.preview.as_ref(),
            authored_clock_epoch: None,
        }
    }
}

impl PartialEq for PreparedForeignAutomation {
    fn eq(&self, other: &Self) -> bool {
        // The compiler keeps one immutable program revision per worker
        // binding. Independently prepared graphs may own equal programs.
        self.binding == other.binding && self.revision == other.revision
    }
}

impl std::fmt::Debug for PreparedForeignAutomation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedForeignAutomation")
            .field("binding", &self.binding)
            .field("revision", &self.revision)
            .field("storage_bytes", &self.storage_bytes)
            .finish_non_exhaustive()
    }
}

/// One invocation of an existing graph node. Configuration borrows the actual
/// prepared state; providers do not invent a second source-ID/state namespace.
/// Equality is a matching fence, never native custody or publication authority.
#[derive(Clone, Copy)]
pub struct ForeignProcessorNode<'a> {
    pub owner: ProcessorChainOwner,
    pub device_id: u64,
    pub device_type: DeviceTypeId,
    pub sample_rate: u32,
    pub configuration: &'a NativeDeviceState,
    pub prepared: PreparedForeignProcessor,
    /// Borrowed authored input for this segment. An endpoint without
    /// authored support must refuse the segment before staging any work.
    pub automation: Option<ForeignAutomation<'a>>,
    pub bypassed: bool,
    /// Cached finite host input trim. Segments contain the original untrimmed
    /// signal so the host can preserve aligned dry history. Apply this gain to
    /// the copied wet input, including while bypassed. Output trim is applied
    /// by the chain unless the endpoint declares post-trim output.
    pub input_gain: f32,
    /// Host output trim for endpoints that explicitly return post-trim PCM.
    /// Legacy borrowed endpoints continue to return pre-trim PCM.
    pub output_gain: f32,
}

#[cfg(test)]
mod tests;
