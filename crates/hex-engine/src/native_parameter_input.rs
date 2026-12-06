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

/// Borrowed host I/O, transient input, external automation, sidechain key, and
/// signal observer passed to native effect chain stage execution.
pub(crate) struct StageIo<'a, 'b, 'c> {
    pub(crate) input: Option<&'a mut Processing>,
    pub(crate) external: Option<&'a dyn hex_lattice::NativeExternalAutomationSet>,
    pub(crate) foreign: &'a mut dyn ForeignProcessors,
    pub(crate) key: Option<&'a [Frame]>,
    pub(crate) observer: &'a mut Option<&'b mut NodeSignalObserver<'c>>,
}

impl<'a, 'b, 'c> StageIo<'a, 'b, 'c> {
    pub(crate) fn reborrow(&mut self) -> StageIo<'_, 'b, 'c> {
        StageIo {
            input: self.input.as_deref_mut(),
            external: self.external,
            foreign: &mut *self.foreign,
            key: self.key,
            observer: &mut *self.observer,
        }
    }

    pub(crate) fn with_key<'k>(&'k mut self, key: Option<&'k [Frame]>) -> StageIo<'k, 'b, 'c> {
        StageIo {
            input: self.input.as_deref_mut(),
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
    if let Some(input) = input {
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
    if let Some(key) = key {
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
    pub(crate) fn target_owner(&self) -> hex_lattice::ProcessorChainOwner {
        match self.payload {
            ProcessingPayload::Recording(input) => input.identity.owner(),
            ProcessingPayload::LivePreview(batch) => batch.identity.owner(),
        }
    }

    /// Input only for the current receiving instrument, never its MIDI
    /// contributors or a retained release processor.
    pub(crate) fn for_source(
        &self,
        source: Option<hex_project::SourceId>,
        device: Option<hex_project::DeviceId>,
    ) -> Option<NativeTransientInput> {
        let ProcessingPayload::Recording(input) = self.payload else {
            return None;
        };
        let hex_lattice::ProcessorChainOwner::Source(owner) = input.identity.owner() else {
            return None;
        };
        (source.is_some_and(|source| source.value() == owner)
            && device.is_some_and(|device| device.value() == input.identity.device_id()))
        .then_some(input)
    }

    /// A successful source processor application precedes the full downstream
    /// compensation delay. The callback owner still confirms final delivery.
    pub(crate) fn source_applied(
        &mut self,
        arrangement_frame: u64,
        loop_pass: u64,
        performance_frame: u64,
    ) -> Result<(), Invalid> {
        let ProcessingPayload::Recording(input) = self.payload else {
            return Ok(());
        };
        if performance_frame < self.performance_start {
            return Err(Invalid("native instrument input processing clock differs"));
        }
        self.applied.get_or_insert(NativeParameterApplication {
            identity: input.identity,
            operation: input.operation,
            arrangement_frame,
            loop_pass,
            performance_frame,
            remaining_latency_frames: self.final_arrival,
        });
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
        let input = match self.payload {
            ProcessingPayload::Recording(input) => input,
            ProcessingPayload::LivePreview(batch) => {
                return dispatch_stage(chain, range, frames, timing, None, Some(&batch), io)
                    .map_err(|_| Invalid("live parameter preview processing failed"));
            }
        };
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
        let result = dispatch_stage(chain, range, frames, timing, transient.as_mut(), None, io);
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
