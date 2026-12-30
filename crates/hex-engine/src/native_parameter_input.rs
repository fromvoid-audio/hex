//! Borrowed native input processing and speculative content-origin observations.
//! The audio owner fences requests and confirms final sink delivery. These Copy
//! observations never acknowledge a value merely because a command was queued.
use crate::{Frame, Invalid, NodeSignalObserver, PostNodeIdentity};
use hex_lattice::{
    NativeInstrumentClock, NativeRuntimeChain, NativeTransientInput, NativeTransientOperation,
    NativeTransientProcessing, ProcessorInstanceIdentity, foreign::ForeignProcessors,
};
use hex_lattice_contract::DeviceAutomationTarget;

/// Per-stage timing clocks and latency arrivals for native effect processing.
#[derive(Clone, Copy)]
pub(crate) struct StageTiming<'a> {
    pub(crate) offset: usize,
    pub(crate) clock: Option<&'a dyn NativeInstrumentClock>,
    pub(crate) output_clock: Option<&'a dyn NativeInstrumentClock>,
    pub(crate) input_arrival: u32,
    pub(crate) output_arrival: u32,
}

impl<'a> StageTiming<'a> {
    pub(crate) const fn zero_latency(
        offset: usize,
        clock: Option<&'a dyn NativeInstrumentClock>,
    ) -> Self {
        Self {
            offset,
            clock,
            output_clock: clock,
            input_arrival: 0,
            output_arrival: 0,
        }
    }
}

/// Control lanes stay separate from the processor's auxiliary port.
#[derive(Clone, Copy, Default)]
pub(crate) struct StageKeys<'a> {
    pub(crate) sidechain: Option<&'a [Frame]>,
    pub(crate) modulation: hex_lattice::ModulationInputs<'a>,
}

impl StageKeys<'_> {
    pub(crate) fn window(&self, range: std::ops::Range<usize>) -> Result<StageKeys<'_>, Invalid> {
        Ok(StageKeys {
            sidechain: self.sidechain.map(|frames| &frames[range.clone()]),
            modulation: self
                .modulation
                .window(range)
                .map_err(|_| Invalid("invalid modulation input window"))?,
        })
    }
}

/// Borrowed host I/O, transient input, external automation, stage keys, and
/// signal observer passed to native effect chain stage execution.
pub(crate) struct StageIo<'a, 'b, 'c> {
    pub(crate) input: Option<ProcessingRef<'a>>,
    pub(crate) external: Option<&'a dyn hex_lattice::NativeExternalAutomationSet>,
    pub(crate) foreign: &'a mut dyn ForeignProcessors,
    pub(crate) key: Option<StageKeys<'a>>,
    pub(crate) observer: &'a mut Option<&'b mut NodeSignalObserver<'c>>,
}

impl<'a, 'b, 'c> StageIo<'a, 'b, 'c> {
    pub(crate) fn reborrow(&mut self) -> StageIo<'_, 'b, 'c> {
        StageIo {
            input: self.input.as_mut().map(ProcessingRef::reborrow),
            external: self.external,
            foreign: &mut *self.foreign,
            key: self.key,
            observer: &mut *self.observer,
        }
    }

    pub(crate) fn with_key<'k>(&'k mut self, key: Option<StageKeys<'k>>) -> StageIo<'k, 'b, 'c> {
        StageIo {
            input: self.input.as_mut().map(ProcessingRef::reborrow),
            external: self.external,
            foreign: &mut *self.foreign,
            key,
            observer: &mut *self.observer,
        }
    }
}

/// Shared input transaction with an optional fully materialized scalar window.
pub(crate) fn process_range_with_external(
    chain: &mut NativeRuntimeChain,
    range: std::ops::Range<usize>,
    frames: &mut [Frame],
    timing: StageTiming<'_>,
    io: StageIo<'_, '_, '_>,
) -> Result<(), Invalid> {
    process_range_with_key(chain, range, frames, timing, StageIo { key: None, ..io })
}

pub(crate) fn process_range_with_key(
    chain: &mut NativeRuntimeChain,
    range: std::ops::Range<usize>,
    frames: &mut [Frame],
    timing: StageTiming<'_>,
    io: StageIo<'_, '_, '_>,
) -> Result<(), Invalid> {
    let StageIo {
        input,
        external,
        foreign,
        key,
        observer,
    } = io;
    if let Some(mut input) = input {
        input.process_with_external(
            chain,
            range,
            frames,
            timing,
            StageIo {
                input: None,
                external,
                foreign,
                key,
                observer,
            },
        )
    } else {
        dispatch_stage(
            chain,
            range,
            frames,
            timing,
            None,
            None,
            StageIo {
                input: None,
                external,
                foreign,
                key,
                observer,
            },
        )
        .map_err(|_| Invalid("native effect processing failed"))
    }
}

fn dispatch_stage(
    chain: &mut NativeRuntimeChain,
    range: std::ops::Range<usize>,
    frames: &mut [Frame],
    timing: StageTiming<'_>,
    transient: Option<&mut NativeTransientProcessing>,
    transient_batch: Option<&hex_lattice::NativeTransientBatch>,
    io: StageIo<'_, '_, '_>,
) -> Result<(), hex_lattice_contract::DeviceContractError> {
    let StageTiming {
        offset,
        clock,
        output_clock,
        ..
    } = timing;
    let StageIo {
        external,
        foreign,
        key,
        observer,
        ..
    } = io;
    let mut observe = |owner, device, kind, phase, offset, frames: &[Frame]| {
        if let Some(observer) = observer.as_mut() {
            observer.observe_signal(
                PostNodeIdentity::new(owner, device, kind),
                phase,
                offset,
                frames,
            );
        }
    };
    let keys = key.unwrap_or_default();
    if let Some(key) = keys.sidechain {
        if range.len() != 1 {
            return Err(hex_lattice_contract::DeviceContractError::InvalidDescriptor);
        }
        let count = frames.len();
        let block = hex_lattice::StereoAuxiliaryBlock::new(frames, Some(key), &mut [], count)
            .map_err(|_| hex_lattice_contract::DeviceContractError::InvalidDescriptor)?;
        chain.process_auxiliary_stage_with_context(
            range.start,
            block,
            hex_lattice::StageProcessContext::new(offset, clock, output_clock)
                .with_modulation_inputs(keys.modulation)
                .with_foreign(foreign)
                .with_transient(transient)
                .with_transient_batch(transient_batch)
                .with_external(external),
            &mut observe,
        )
    } else {
        chain.process_range_tapped_with_context(
            range,
            frames,
            hex_lattice::StageProcessContext::new(offset, clock, output_clock)
                .with_modulation_inputs(keys.modulation)
                .with_foreign(foreign)
                .with_transient(transient)
                .with_transient_batch(transient_batch)
                .with_external(external),
            &mut observe,
        )
    }
}

/// First successful target application in a complete engine render transaction.
/// `performance_frame` is the actual processing counter, independent of the
/// delayed musical content origin. Delivery remains the output owner's concern.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeParameterApplication {
    pub identity: ProcessorInstanceIdentity,
    pub operation: NativeTransientOperation,
    pub arrangement_frame: u64,
    pub loop_pass: u64,
    pub performance_frame: u64,
    pub remaining_latency_frames: u32,
}

/// Immutable control-side normalization for one armed native target.
/// The capture owner must fence the same project, output and transport
/// revision before passing a delivery-confirmed application here.
pub struct NativeParameterCapture {
    target: crate::NativeParameterInputTarget,
    mapping: Option<(
        hex_lattice_contract::ParameterDescriptor,
        hex_lattice_contract::ParameterNormalization,
    )>,
}

impl NativeParameterCapture {
    pub fn prepare(
        project: &hex_project::Project,
        target: crate::NativeParameterInputTarget,
    ) -> Result<Self, Invalid> {
        if crate::native_parameter_input_target(project, target.device(), target.target())?
            != target
        {
            return Err(Invalid("native capture target owner or type changed"));
        }
        let mapping = if let Some(id) = target.target().provider_parameter() {
            let device = project
                .device(target.device())
                .ok_or(Invalid("native capture target no longer exists"))?;
            let view = crate::native_device_view_for_class(target.device_class(), device.state())?;
            let parameter = view
                .parameters
                .iter()
                .find(|parameter| parameter.descriptor.id == id)
                .ok_or(Invalid(
                    "native capture parameter descriptor is unavailable",
                ))?;
            let normalization = parameter
                .semantics
                .ok_or(Invalid(
                    "native capture parameter normalization is unavailable",
                ))?
                .normalization;
            Some((parameter.descriptor, normalization))
        } else {
            None
        };
        Ok(Self { target, mapping })
    }

    /// Normalize the delivered manual target, preserving the provider's
    /// smoothing for replay. None is the delivered restoration operation.
    pub fn value(
        &self,
        application: NativeParameterApplication,
    ) -> Result<Option<hex_project::AutomationValue>, Invalid> {
        use hex_lattice::NativeTransientValue;

        if application.identity != self.target.identity()
            || application.operation.target() != self.target.target()
        {
            return Err(Invalid(
                "native capture application targets another control",
            ));
        }
        let normalized = match application.operation {
            NativeTransientOperation::Clear(_) => return Ok(None),
            NativeTransientOperation::Set(NativeTransientValue::Parameter { value, .. }) => {
                let (descriptor, normalization) = self.mapping.ok_or(Invalid(
                    "native capture parameter normalization is unavailable",
                ))?;
                normalization
                    .normalize(descriptor, value)
                    .map_err(|_| Invalid("delivered native capture value is invalid"))?
            }
            NativeTransientOperation::Set(
                NativeTransientValue::HostInputGain(gain)
                | NativeTransientValue::HostOutputGain(gain),
            ) => gain.normalized(),
            NativeTransientOperation::Set(NativeTransientValue::HostBypass(bypassed)) => {
                if bypassed { 1.0 } else { 0.0 }
            }
        };
        Ok(Some(hex_project::AutomationValue::new(normalized)?))
    }
}

/// Maximum concurrent live native device/instrument parameter overrides held
/// inline without heap allocation on the audio thread.
pub const MAX_CONCURRENT_NATIVE_OVERRIDES: usize = 32;

/// Fixed-capacity inline Copy table for concurrent native Touch/Latch/Write
/// parameter overrides across arbitrary Tracks, Returns, Main, and Sources.
#[derive(Clone, Copy)]
pub(crate) struct MultiProcessing {
    inputs: [Option<NativeTransientInput>; MAX_CONCURRENT_NATIVE_OVERRIDES],
    pub(crate) applied: [Option<NativeParameterApplication>; MAX_CONCURRENT_NATIVE_OVERRIDES],
    len: u8,
    performance_start: u64,
    final_arrival: u32,
}

impl MultiProcessing {
    pub(crate) fn new(
        inputs: [Option<NativeTransientInput>; MAX_CONCURRENT_NATIVE_OVERRIDES],
        len: u8,
        performance_start: u64,
        final_arrival: u32,
    ) -> Self {
        Self {
            inputs,
            applied: [None; MAX_CONCURRENT_NATIVE_OVERRIDES],
            len,
            performance_start,
            final_arrival,
        }
    }

    /// Swap the inputs inside a block. The first `applied` entries keep their
    /// place: gestures come first and do not change while rendering.
    pub(crate) fn replace_inputs(
        &mut self,
        inputs: [Option<NativeTransientInput>; MAX_CONCURRENT_NATIVE_OVERRIDES],
        len: u8,
    ) {
        let changed = inputs.iter().zip(&self.inputs).map(|(new, old)| new != old);
        for (applied, changed) in self.applied.iter_mut().zip(changed) {
            if changed {
                *applied = None;
            }
        }
        self.inputs = inputs;
        self.len = len;
    }

    pub(crate) fn active_slice(&self) -> &[Option<NativeTransientInput>] {
        &self.inputs[..usize::from(self.len).min(MAX_CONCURRENT_NATIVE_OVERRIDES)]
    }

    pub(crate) fn targets_owner(&self, owner: hex_lattice::ProcessorChainOwner) -> bool {
        self.active_slice()
            .iter()
            .flatten()
            .any(|input| input.identity.owner() == owner)
    }

    pub(crate) fn targets_any_source(&self) -> bool {
        self.active_slice().iter().flatten().any(|input| {
            matches!(
                input.identity.owner(),
                hex_lattice::ProcessorChainOwner::Source(_)
            )
        })
    }

    pub(crate) fn for_source(
        &self,
        source: Option<hex_project::SourceId>,
        device: Option<hex_project::DeviceId>,
    ) -> Option<NativeTransientInput> {
        self.for_source_device_id(source, device.map(hex_project::DeviceId::value))
    }

    pub(crate) fn for_source_device_id(
        &self,
        source: Option<hex_project::SourceId>,
        device_id: Option<u64>,
    ) -> Option<NativeTransientInput> {
        self.active_slice().iter().flatten().copied().find(|input| {
            let hex_lattice::ProcessorChainOwner::Source(owner) = input.identity.owner() else {
                return false;
            };
            source.is_some_and(|source| source.value() == owner)
                && device_id.is_some_and(|id| id == input.identity.device_id())
        })
    }

    pub(crate) fn for_track_device(
        &self,
        track: hex_project::TrackId,
        device: std::num::NonZeroU64,
    ) -> Option<NativeTransientInput> {
        self.active_slice().iter().flatten().copied().find(|input| {
            input.identity.owner() == hex_lattice::ProcessorChainOwner::Track(track.value())
                && input.identity.device_id() == device.get()
        })
    }

    pub(crate) fn track_device_applied(
        &mut self,
        track: hex_project::TrackId,
        device: std::num::NonZeroU64,
        arrangement_frame: u64,
        loop_pass: u64,
        performance_frame: u64,
    ) -> Result<(), Invalid> {
        if performance_frame < self.performance_start {
            return Err(Invalid(
                "native midi processor input processing clock differs",
            ));
        }
        let len = usize::from(self.len).min(MAX_CONCURRENT_NATIVE_OVERRIDES);
        for idx in 0..len {
            if let Some(input) = self.inputs[idx]
                && input.identity.owner() == hex_lattice::ProcessorChainOwner::Track(track.value())
                && input.identity.device_id() == device.get()
            {
                self.applied[idx].get_or_insert(NativeParameterApplication {
                    identity: input.identity,
                    operation: input.operation,
                    arrangement_frame,
                    loop_pass,
                    performance_frame,
                    remaining_latency_frames: self.final_arrival,
                });
            }
        }
        Ok(())
    }

    pub(crate) fn source_applied(
        &mut self,
        arrangement_frame: u64,
        loop_pass: u64,
        performance_frame: u64,
    ) -> Result<(), Invalid> {
        if performance_frame < self.performance_start {
            return Err(Invalid("native instrument input processing clock differs"));
        }
        let len = usize::from(self.len).min(MAX_CONCURRENT_NATIVE_OVERRIDES);
        for idx in 0..len {
            if let Some(input) = self.inputs[idx]
                && matches!(
                    input.identity.owner(),
                    hex_lattice::ProcessorChainOwner::Source(_)
                )
            {
                self.applied[idx].get_or_insert(NativeParameterApplication {
                    identity: input.identity,
                    operation: input.operation,
                    arrangement_frame,
                    loop_pass,
                    performance_frame,
                    remaining_latency_frames: self.final_arrival,
                });
            }
        }
        Ok(())
    }

    pub(crate) fn process_with_external(
        &mut self,
        chain: &mut NativeRuntimeChain,
        range: std::ops::Range<usize>,
        frames: &mut [Frame],
        timing: StageTiming<'_>,
        mut io: StageIo<'_, '_, '_>,
    ) -> Result<(), Invalid> {
        let performance_frame = self
            .performance_start
            .checked_add(
                u64::try_from(timing.offset)
                    .map_err(|_| Invalid("native input frame offset overflow"))?,
            )
            .ok_or(Invalid("native input processing clock overflow"))?;
        let len = usize::from(self.len).min(MAX_CONCURRENT_NATIVE_OVERRIDES);
        for stage_idx in range {
            let Some(entry_identity) = chain.entry_identity(stage_idx) else {
                return Err(Invalid(
                    "native parameter input stage index is out of bounds",
                ));
            };
            let mut single_slot: Option<(usize, NativeTransientInput)> = None;
            let mut batch = hex_lattice::NativeTransientBatch::empty(entry_identity);
            let mut batch_slots = [0usize; hex_lattice::MAX_TRANSIENT_BATCH];
            let mut batch_count = 0usize;
            for slot_idx in 0..len {
                let Some(input) = self.inputs[slot_idx] else {
                    continue;
                };
                if input.identity != entry_identity {
                    continue;
                }
                if input.operation.target() == DeviceAutomationTarget::HostOutputGain
                    && single_slot.is_none()
                {
                    single_slot = Some((slot_idx, input));
                } else if batch.try_push(input.operation).is_ok() {
                    batch_slots[batch_count] = slot_idx;
                    batch_count += 1;
                }
            }
            // If only one non-HostOutputGain operation targets this stage, route it
            // through `NativeTransientProcessing` so HostBypass and provider smoothing
            // match the single-slot recording path exactly.
            if single_slot.is_none() && batch_count == 1 {
                let slot_idx = batch_slots[0];
                if let Some(input) = self.inputs[slot_idx] {
                    single_slot = Some((slot_idx, input));
                    batch = hex_lattice::NativeTransientBatch::empty(entry_identity);
                    batch_count = 0;
                }
            }
            let input_stamp = timing.clock.and_then(|origin| {
                Some((
                    origin.arrangement_frame_at_offset(0)?,
                    origin.loop_pass_at_offset(0)?,
                ))
            });
            let output_stamp = timing.output_clock.and_then(|origin| {
                Some((
                    origin.arrangement_frame_at_offset(0)?,
                    origin.loop_pass_at_offset(0)?,
                ))
            });
            let mut transient = single_slot.and_then(|(_, input)| {
                let stamp = if input.operation.target() == DeviceAutomationTarget::HostOutputGain {
                    output_stamp
                } else {
                    input_stamp
                };
                stamp.map(|_| NativeTransientProcessing::new(input))
            });
            let active_batch = (batch_count > 0 && input_stamp.is_some()).then_some(&batch);
            let result = dispatch_stage(
                chain,
                stage_idx..stage_idx + 1,
                frames,
                timing,
                transient.as_mut(),
                active_batch,
                io.reborrow(),
            );
            if result.is_err() {
                self.applied = [None; MAX_CONCURRENT_NATIVE_OVERRIDES];
                return Err(Invalid("native parameter input processing failed"));
            }
            if let Some((slot_idx, input)) = single_slot
                && self.applied[slot_idx].is_none()
                && let Some(application) = transient.and_then(|ctx| ctx.applied)
            {
                let (stamp, arrival) =
                    if input.operation.target() == DeviceAutomationTarget::HostOutputGain {
                        (output_stamp, timing.output_arrival)
                    } else {
                        (input_stamp, timing.input_arrival)
                    };
                if let Some((arrangement_frame, loop_pass)) = stamp {
                    let remaining = self
                        .final_arrival
                        .checked_sub(arrival)
                        .ok_or(Invalid("native input stage exceeds final arrival"))?;
                    self.applied[slot_idx] = Some(NativeParameterApplication {
                        identity: application.identity,
                        operation: application.operation,
                        arrangement_frame,
                        loop_pass,
                        performance_frame,
                        remaining_latency_frames: remaining,
                    });
                }
            }
            if active_batch.is_some()
                && let Some((arrangement_frame, loop_pass)) = input_stamp
            {
                let remaining = self
                    .final_arrival
                    .checked_sub(timing.input_arrival)
                    .ok_or(Invalid("native input stage exceeds final arrival"))?;
                for &slot_idx in &batch_slots[..batch_count] {
                    if self.applied[slot_idx].is_none()
                        && let Some(input) = self.inputs[slot_idx]
                    {
                        self.applied[slot_idx] = Some(NativeParameterApplication {
                            identity: input.identity,
                            operation: input.operation,
                            arrangement_frame,
                            loop_pass,
                            performance_frame,
                            remaining_latency_frames: remaining,
                        });
                    }
                }
            }
        }
        Ok(())
    }
}

/// Borrowed reference to either a compact single-slot [`Processing`] request
/// or a multi-slot [`MultiProcessing`] table, keeping [`Processing`] small.
pub(crate) enum ProcessingRef<'a> {
    Single(&'a mut Processing),
    Multi(&'a mut MultiProcessing),
}

#[derive(Clone, Copy)]
pub(crate) struct InstrumentInput {
    pub(crate) first: NativeTransientInput,
    pub(crate) second: Option<NativeTransientOperation>,
}

impl ProcessingRef<'_> {
    pub(crate) fn reborrow(&mut self) -> ProcessingRef<'_> {
        match self {
            Self::Single(p) => ProcessingRef::Single(p),
            Self::Multi(p) => ProcessingRef::Multi(p),
        }
    }

    pub(crate) fn for_source(
        &self,
        source: Option<hex_project::SourceId>,
        device: Option<hex_project::DeviceId>,
    ) -> Option<InstrumentInput> {
        if let Self::Single(p) = self
            && let ProcessingPayload::LivePreview(batch) = &p.payload
            && batch.len() == 2
        {
            if source.map(|s| hex_lattice::ProcessorChainOwner::Source(s.value()))
                != Some(batch.identity.owner())
                || device.map(hex_project::DeviceId::value) != Some(batch.identity.device_id())
            {
                return None;
            }
            return Some(InstrumentInput {
                first: NativeTransientInput {
                    identity: batch.identity,
                    operation: batch.get(0)?,
                },
                second: batch.get(1),
            });
        }
        let first = match self {
            Self::Single(p) => p.for_source(source, device),
            Self::Multi(p) => p.for_source(source, device),
        }?;
        Some(InstrumentInput {
            first,
            second: None,
        })
    }

    pub(crate) fn for_source_device_id(
        &self,
        source: Option<hex_project::SourceId>,
        device_id: Option<u64>,
    ) -> Option<NativeTransientInput> {
        match self {
            Self::Single(p) => p.for_source_device_id(source, device_id),
            Self::Multi(p) => p.for_source_device_id(source, device_id),
        }
    }

    pub(crate) fn for_track_device(
        &self,
        track: hex_project::TrackId,
        device: std::num::NonZeroU64,
    ) -> Option<NativeTransientInput> {
        match self {
            Self::Single(p) => p.for_track_device(track, device),
            Self::Multi(p) => p.for_track_device(track, device),
        }
    }

    pub(crate) fn track_device_applied(
        &mut self,
        track: hex_project::TrackId,
        device: std::num::NonZeroU64,
        arrangement_frame: u64,
        loop_pass: u64,
        performance_frame: u64,
    ) -> Result<(), Invalid> {
        match self {
            Self::Single(p) => p.track_device_applied(
                track,
                device,
                arrangement_frame,
                loop_pass,
                performance_frame,
            ),
            Self::Multi(p) => p.track_device_applied(
                track,
                device,
                arrangement_frame,
                loop_pass,
                performance_frame,
            ),
        }
    }

    pub(crate) fn source_applied(
        &mut self,
        arrangement_frame: u64,
        loop_pass: u64,
        performance_frame: u64,
    ) -> Result<(), Invalid> {
        match self {
            Self::Single(p) => p.source_applied(arrangement_frame, loop_pass, performance_frame),
            Self::Multi(p) => p.source_applied(arrangement_frame, loop_pass, performance_frame),
        }
    }

    pub(crate) fn process_with_external(
        &mut self,
        chain: &mut NativeRuntimeChain,
        range: std::ops::Range<usize>,
        frames: &mut [Frame],
        timing: StageTiming<'_>,
        io: StageIo<'_, '_, '_>,
    ) -> Result<(), Invalid> {
        match self {
            Self::Single(p) => p.process_with_external(chain, range, frames, timing, io),
            Self::Multi(p) => p.process_with_external(chain, range, frames, timing, io),
        }
    }
}

#[derive(Clone, Copy)]
enum ProcessingPayload {
    Recording(NativeTransientInput),
    LivePreview(hex_lattice::NativeTransientBatch),
}

/// One inline request, borrowed by the current chains only. Frozen tails never
/// receive this context. Discard the observation on any later render refusal.
#[derive(Clone, Copy)]
pub(crate) struct Processing {
    payload: ProcessingPayload,
    performance_start: u64,
    final_arrival: u32,
    pub(crate) applied: Option<NativeParameterApplication>,
}
impl Processing {
    pub(crate) fn new(
        input: NativeTransientInput,
        performance_start: u64,
        final_arrival: u32,
    ) -> Self {
        Self {
            payload: ProcessingPayload::Recording(input),
            performance_start,
            final_arrival,
            applied: None,
        }
    }

    pub(crate) fn new_live_preview(batch: hex_lattice::NativeTransientBatch) -> Self {
        Self {
            payload: ProcessingPayload::LivePreview(batch),
            performance_start: 0,
            final_arrival: 0,
            applied: None,
        }
    }

    #[inline]
    pub(crate) fn targets_owner(&self, owner: hex_lattice::ProcessorChainOwner) -> bool {
        match &self.payload {
            ProcessingPayload::Recording(input) => input.identity.owner() == owner,
            ProcessingPayload::LivePreview(batch) => batch.identity.owner() == owner,
        }
    }

    #[inline]
    pub(crate) fn targets_any_source(&self) -> bool {
        match &self.payload {
            ProcessingPayload::Recording(input) => {
                matches!(
                    input.identity.owner(),
                    hex_lattice::ProcessorChainOwner::Source(_)
                )
            }
            ProcessingPayload::LivePreview(batch) => {
                matches!(
                    batch.identity.owner(),
                    hex_lattice::ProcessorChainOwner::Source(_)
                )
            }
        }
    }

    /// Input only for the current receiving instrument, never its MIDI
    /// contributors or a retained release processor.
    pub(crate) fn for_source(
        &self,
        source: Option<hex_project::SourceId>,
        device: Option<hex_project::DeviceId>,
    ) -> Option<NativeTransientInput> {
        self.for_source_device_id(source, device.map(hex_project::DeviceId::value))
    }

    pub(crate) fn for_source_device_id(
        &self,
        source: Option<hex_project::SourceId>,
        device_id: Option<u64>,
    ) -> Option<NativeTransientInput> {
        let input = match self.payload {
            ProcessingPayload::Recording(input) => input,
            ProcessingPayload::LivePreview(batch) => {
                if batch.len() != 1 {
                    return None;
                }
                let operation = batch.get(0)?;
                NativeTransientInput {
                    identity: batch.identity,
                    operation,
                }
            }
        };
        let hex_lattice::ProcessorChainOwner::Source(owner) = input.identity.owner() else {
            return None;
        };
        (source.is_some_and(|source| source.value() == owner)
            && device_id.is_some_and(|id| id == input.identity.device_id()))
        .then_some(input)
    }

    pub(crate) fn for_track_device(
        &self,
        track: hex_project::TrackId,
        device: std::num::NonZeroU64,
    ) -> Option<NativeTransientInput> {
        let ProcessingPayload::Recording(input) = self.payload else {
            return None;
        };
        (input.identity.owner() == hex_lattice::ProcessorChainOwner::Track(track.value())
            && input.identity.device_id() == device.get())
        .then_some(input)
    }

    pub(crate) fn track_device_applied(
        &mut self,
        track: hex_project::TrackId,
        device: std::num::NonZeroU64,
        arrangement_frame: u64,
        loop_pass: u64,
        performance_frame: u64,
    ) -> Result<(), Invalid> {
        if performance_frame < self.performance_start {
            return Err(Invalid(
                "native midi processor input processing clock differs",
            ));
        }
        if let ProcessingPayload::Recording(input) = self.payload
            && input.identity.owner() == hex_lattice::ProcessorChainOwner::Track(track.value())
            && input.identity.device_id() == device.get()
        {
            self.applied.get_or_insert(NativeParameterApplication {
                identity: input.identity,
                operation: input.operation,
                arrangement_frame,
                loop_pass,
                performance_frame,
                remaining_latency_frames: self.final_arrival,
            });
        }
        Ok(())
    }

    /// A successful source processor application precedes the full downstream
    /// compensation delay. The callback owner still confirms final delivery.
    pub(crate) fn source_applied(
        &mut self,
        arrangement_frame: u64,
        loop_pass: u64,
        performance_frame: u64,
    ) -> Result<(), Invalid> {
        if performance_frame < self.performance_start {
            return Err(Invalid("native instrument input processing clock differs"));
        }
        if let ProcessingPayload::Recording(input) = self.payload {
            self.applied.get_or_insert(NativeParameterApplication {
                identity: input.identity,
                operation: input.operation,
                arrangement_frame,
                loop_pass,
                performance_frame,
                remaining_latency_frames: self.final_arrival,
            });
        }
        Ok(())
    }

    /// Different device arrivals require separate calls. Missing origins defer
    /// both Set and Clear for recording; live preview batches apply in both
    /// playing and paused/monitoring states without fabricating receipts.
    pub(crate) fn process_with_external(
        &mut self,
        chain: &mut NativeRuntimeChain,
        range: std::ops::Range<usize>,
        frames: &mut [Frame],
        timing: StageTiming<'_>,
        io: StageIo<'_, '_, '_>,
    ) -> Result<(), Invalid> {
        match self.payload {
            ProcessingPayload::LivePreview(batch) => {
                dispatch_stage(chain, range, frames, timing, None, Some(&batch), io)
                    .map_err(|_| Invalid("live parameter preview processing failed"))
            }
            ProcessingPayload::Recording(input) => {
                let (origin, arrival) =
                    if input.operation.target() == DeviceAutomationTarget::HostOutputGain {
                        (timing.output_clock, timing.output_arrival)
                    } else {
                        (timing.clock, timing.input_arrival)
                    };
                let stamp = origin.and_then(|origin| {
                    Some((
                        origin.arrangement_frame_at_offset(0)?,
                        origin.loop_pass_at_offset(0)?,
                    ))
                });
                let mut transient = stamp.map(|_| NativeTransientProcessing::new(input));
                let performance_frame = self
                    .performance_start
                    .checked_add(
                        u64::try_from(timing.offset)
                            .map_err(|_| Invalid("native input frame offset overflow"))?,
                    )
                    .ok_or(Invalid("native input processing clock overflow"))?;
                let remaining = self
                    .final_arrival
                    .checked_sub(arrival)
                    .ok_or(Invalid("native input stage exceeds final arrival"))?;
                let result =
                    dispatch_stage(chain, range, frames, timing, transient.as_mut(), None, io);
                if result.is_err() {
                    self.applied = None;
                    return Err(Invalid("native parameter input processing failed"));
                }
                if self.applied.is_none()
                    && let Some(application) = transient.and_then(|context| context.applied)
                    && let Some((arrangement_frame, loop_pass)) = stamp
                {
                    self.applied = Some(NativeParameterApplication {
                        identity: application.identity,
                        operation: application.operation,
                        arrangement_frame,
                        loop_pass,
                        performance_frame,
                        remaining_latency_frames: remaining,
                    });
                }
                Ok(())
            }
        }
    }
}
