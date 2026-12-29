//! Additive single-owner effect transactions; legacy providers remain unchanged.
use crate::{
    DeviceMeter, NativeInstrumentClock, NativeProcessorAudition, OutputTail,
    PreparedNativeProcessor, PreparedProcessorInstance, ProcessorAuditionSelection,
    ProcessorChainOwner, StereoFrame, StereoMatrix,
};
use hex_lattice_contract::{DeviceContractError, DeviceTypeId, NativeDeviceState};
use std::{any::Any, sync::Arc};

/// Maximum per-history dry reservation, in stereo frames. The pair is charged
/// to the same aggregate native runtime budgets before construction.
pub const MAX_RESERVED_BYPASS_FRAMES: u32 = 4096;

/// Control-prepared owned transaction factory, independent of the legacy twin
/// factory. Construction is fallible and finishes before audio publication.
pub trait PreparedOwnedProcessorRuntime: Send + Sync {
    /// Optional control-side sizing hint before quoting a fresh factory.
    /// The host must reprepare if the clock can fall below this tempo.
    /// Without a hint, providers must cover the unrestricted clock range.
    fn set_minimum_tempo_micro_bpm(&mut self, _minimum: u32) {}

    /// Opt in to independent Drum Rack twins with exact history transfer.
    /// Report factory allocations outside the Arc payload, excluding the
    /// process-wide module lease. No external ports or resource dependencies.
    fn pad_factory_heap_bytes(&self) -> Option<usize> {
        None
    }

    /// Opt into latency-aligned host bypass with an independently reserved
    /// dry history pair. The exact configured delay must equal algorithmic
    /// latency and lie in 1..=MAX_RESERVED_BYPASS_FRAMES. Processing/automation,
    /// detector and finite-tail semantics must remain valid while processing.
    /// No source/resource custody transfers; all default providers refuse.
    fn reserved_bypass_latency_frames(&self) -> Option<u32> {
        None
    }
    /// Opt in when the host can smoothly mix dry and processed output during
    /// bypass changes while continuing this owner's existing signal history.
    fn supports_smoothed_bypass(&self) -> bool {
        false
    }
    /// Opt into authored power-off for a smoothed zero-latency effect or an
    /// effect with reserved aligned bypass. Once the off ramp commits, the
    /// host resets the runtime and skips its transactions. Reserved dry
    /// history continues through Off and supplies output until fresh wet
    /// samples reach the same output clock. Reset must be bounded,
    /// allocation-free and preserve parameter admissions. Cold power-on adds
    /// only a half-millisecond de-click after that dry lead.
    fn supports_power_off(&self) -> bool {
        false
    }
    fn parameter_automation_descriptor(
        &self,
        _parameter: hex_lattice_contract::ParameterId,
    ) -> Option<hex_lattice_contract::ParameterDescriptor> {
        None
    }
    fn supports_parameter_automation(&self, _parameter: hex_lattice_contract::ParameterId) -> bool {
        false
    }
    /// Prepared, state-aware opt-in to sample-rate modulation delivery.
    fn parameter_modulation_semantics(
        &self,
        _parameter: hex_lattice_contract::ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        None
    }
    fn runtime_version(&self) -> u32;
    /// Entire owner plus both histories, all buffers and reserved capacities.
    /// Shared prepared configuration is accounted by its separate control owner.
    fn declared_pair_bytes(&self) -> usize;
    fn create_runtime(&self) -> Result<Box<dyn OwnedProcessorRuntime>, DeviceContractError>;
    fn output_tail(&self) -> OutputTail;
    fn algorithmic_latency_frames(&self) -> Option<u32>;
    /// Control-side frequency response preview capability, when actually supported.
    fn frequency_response_at_hz(&self, _frequency_hz: f32) -> Option<[f32; 2]> {
        None
    }
}

/// One exclusive owner of committed and speculative effect history. No method
/// after construction allocates, blocks, performs I/O or destroys an owned
/// resource. A transaction may span arbitrarily many/large borrowed segments;
/// providers must not impose a hidden callback-size or write-journal limit.
///
/// Ordinary processing is infallible after admission, including an absent
/// musical clock. Automation delivery may refuse invalid borrowed values or
/// derived controls through the existing host transaction; missing origin is
/// an explicit immutable-base fallback, never an error.
/// Host render failure invokes rollback after all earlier speculative segments.
pub trait OwnedProcessorRuntime: Any + Send {
    /// Optional per-segment input, owned and charged by the effect. The host
    /// fills it after the track's MIDI processors and before processing audio.
    fn note_input(&mut self) -> Option<&mut crate::EffectNoteInput> {
        None
    }
    /// Owned-transaction counterpart of the borrowed native auxiliary entry.
    /// The provider honors the supplied bypass/automation semantics and never
    /// retains any borrowed input; unsupported providers refuse explicitly.
    /// Processing advances speculative history between `begin_block` and
    /// commit or rollback, just like the other owned processing entries.
    fn process_block_with_auxiliary(
        &mut self,
        _block: crate::StereoAuxiliaryBlock<'_>,
        _clock: Option<&dyn NativeInstrumentClock>,
        _automation: Option<&dyn crate::NativeParameterAutomation>,
        _bypassed: bool,
        _resources: &dyn crate::DeviceResources,
    ) -> Result<(), DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn supports_parameter_automation(&self, _parameter: hex_lattice_contract::ParameterId) -> bool {
        false
    }
    /// Whether this live runtime can accept an ungranted live transient override
    /// for `parameter` without requiring a compile-time automation lane grant.
    fn supports_live_transient_parameter(
        &self,
        parameter: hex_lattice_contract::ParameterId,
    ) -> bool {
        self.supports_parameter_automation(parameter)
    }
    /// Validate a live transient `value` for `parameter` against the runtime's
    /// active configuration and canonical descriptor bounds without allocating
    /// or mutating state.
    fn validate_live_transient_parameter(
        &self,
        _parameter: hex_lattice_contract::ParameterId,
        _value: hex_lattice_contract::ParameterValue,
    ) -> Result<(), DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn process_block_with_automation(
        &mut self,
        _frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        _automation: &dyn crate::NativeParameterAutomation,
        _resources: &dyn crate::DeviceResources,
    ) -> Result<(), DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn process_bypassed_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        automation: &dyn crate::NativeParameterAutomation,
        resources: &dyn crate::DeviceResources,
    ) -> Result<(), DeviceContractError> {
        const CHUNK_FRAMES: usize = 256;
        let mut scratch = [[0.0_f32; 2]; CHUNK_FRAMES];
        let mut offset = 0_usize;
        for chunk in frames.chunks(CHUNK_FRAMES) {
            let buf = &mut scratch[..chunk.len()];
            buf.copy_from_slice(chunk);
            if offset == 0 {
                self.process_block_with_automation(buf, clock, automation, resources)?;
            } else {
                let shifted = clock.map(|clock| crate::OffsetClock { clock, offset });
                let values = crate::OffsetAutomation {
                    values: automation,
                    offset,
                };
                self.process_block_with_automation(
                    buf,
                    shifted
                        .as_ref()
                        .map(|clock| clock as &dyn NativeInstrumentClock),
                    &values,
                    resources,
                )?;
            }
            offset += chunk.len();
        }
        Ok(())
    }
    fn fixed_storage_pair_bytes(&self) -> Option<usize>;
    /// Reopening must abandon prior speculative work, preserving committed PCM.
    fn begin_block(&mut self);
    fn process_block(
        &mut self,
        frames: &mut [StereoFrame],
        _resources: &dyn crate::DeviceResources,
    );
    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        _resources: &dyn crate::DeviceResources,
    ) {
        self.process_block(frames, _resources);
    }
    /// Preserve audible dry samples while advancing the same private history.
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _resources: &dyn crate::DeviceResources,
    ) {
        const CHUNK_FRAMES: usize = 256;
        let mut scratch = [[0.0_f32; 2]; CHUNK_FRAMES];
        let mut offset = 0_usize;
        for chunk in frames.chunks(CHUNK_FRAMES) {
            let buf = &mut scratch[..chunk.len()];
            buf.copy_from_slice(chunk);
            if offset == 0 {
                self.process_block_with_clock(buf, clock, _resources);
            } else {
                let shifted = clock.map(|clock| crate::OffsetClock { clock, offset });
                self.process_block_with_clock(
                    buf,
                    shifted
                        .as_ref()
                        .map(|clock| clock as &dyn NativeInstrumentClock),
                    _resources,
                );
            }
            offset += chunk.len();
        }
    }
    fn commit_block(&mut self);
    fn rollback_block(&mut self);
    /// Opt into single-pass direct-commit mode for offline rendering where
    /// transactional rollback is never invoked. Returns `true` when the
    /// runtime handles direct-commit mode and can safely skip per-block
    /// `begin_block()` / `commit_block()` synchronization while keeping
    /// `committed_is_quiescent()` and `take_dynamics_meter()` accurate.
    /// Passing `false` flushes live state back into the committed history so
    /// ordinary transactional rendering and inheritance can resume.
    /// Default returns `false` so non-participating runtimes continue
    /// receiving ordinary transactional begin/commit calls.
    fn set_direct_commit(&mut self, _enabled: bool) -> bool {
        false
    }
    fn reset(&mut self);
    /// One-way notification after validated ownership moves into a residual
    /// output bank. A provider may release a freeze/sustain so removal cannot
    /// leave an endlessly sounding effect. It must preserve existing history,
    /// remain allocation-free and never change persisted authoring state.
    fn begin_output_tail(&mut self) {}
    fn committed_is_quiescent(&self) -> bool;
    fn speculative_is_quiescent(&self) -> bool;
    /// Explicit live-copy authorization. False preserves the old applied graph;
    /// a stopped transport alone does not move callback ownership to control.
    fn can_inherit_from(&self, _previous: &dyn OwnedProcessorRuntime) -> bool {
        false
    }
    fn inherit_from(&mut self, _previous: &dyn OwnedProcessorRuntime) {}
    /// Whether a pristine, empty successor can copy only time-varying control
    /// state from the donor while the donor retains all signal history. This is
    /// a non-mutating preflight; unsupported providers return false.
    fn can_fork_timing_without_signal_history_from(
        &self,
        _previous: &dyn OwnedProcessorRuntime,
    ) -> bool {
        false
    }
    /// After the exact preflight succeeds, seed only the successor's scalar
    /// timing/control state. Preserve the donor and leave all successor signal
    /// history empty. No allocation, deallocation or blocking is permitted.
    /// Return false without mutation if the preconditions no longer hold.
    fn fork_timing_without_signal_history_from(
        &mut self,
        _previous: &dyn OwnedProcessorRuntime,
    ) -> bool {
        false
    }
    /// Explicitly authorize complementary input splitting between the old
    /// and pristine new owners. A timing fork alone does not establish this
    /// signal law. Providers that report dynamics meters must refuse until
    /// those readings have a defined combined-signal contract. Unsupported or
    /// not-yet-validated providers return false.
    fn can_split_tail_input_from(&self, _previous: &dyn OwnedProcessorRuntime) -> bool {
        false
    }
    /// Commit-phase alternative when the host exclusively owns a retiring
    /// donor. It follows the same preflight as inherit_from. Providers may swap
    /// preallocated histories instead of copying them; the donor must not be
    /// rendered afterward. All allocations stay owned by these two objects and
    /// retire through the existing host path. No method may free storage here.
    fn transfer_history_from(&mut self, previous: &mut dyn OwnedProcessorRuntime) {
        self.inherit_from(previous);
    }
    /// Optional private mutable downcast for a provider's ownership transfer.
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        None
    }
    fn can_retarget_parameters_from(&self, _previous: &dyn OwnedProcessorRuntime) -> bool {
        false
    }
    /// Owned counterpart of `NativeProcessorRuntime::supports_manual_host_matrix_retarget`.
    fn supports_manual_host_matrix_retarget(&self) -> bool {
        false
    }
    /// Owned counterpart of `NativeProcessorRuntime::can_retarget_source_host_matrix_from`.
    fn can_retarget_source_host_matrix_from(&self, _previous: &dyn OwnedProcessorRuntime) -> bool {
        false
    }
    /// Owned counterpart of `NativeProcessorRuntime::can_retarget_source_parameters_from`.
    fn can_retarget_source_parameters_from(&self, _previous: &dyn OwnedProcessorRuntime) -> bool {
        false
    }
    /// Owned counterpart of `NativeProcessorRuntime::permits_memoryless_modulation_handoff`.
    fn permits_memoryless_modulation_handoff(&self) -> bool {
        false
    }
    /// Owned counterpart of `NativeProcessorRuntime::permits_memoryless_parameter_retarget`.
    fn permits_memoryless_parameter_retarget(&self) -> bool {
        false
    }
    /// Owned counterpart of `NativeProcessorRuntime::supports_detached_source_rejoin`.
    fn supports_detached_source_rejoin(&self) -> bool {
        false
    }
    /// Owned counterpart of `NativeProcessorRuntime::transition_busy_from`
    /// (Pulse #4178), evaluated against the previous COMMITTED history only.
    fn transition_busy_from(&self, _previous: &dyn OwnedProcessorRuntime) -> bool {
        false
    }
    /// Owned counterpart of `NativeProcessorRuntime::settle_idle_transitions`
    /// (Pulse #4558): settle the COMMITTED history (and any speculative copy).
    /// The default resets, like the native default.
    fn settle_idle_transitions(&mut self) {
        self.reset();
    }
    /// Optional selector capability must update both histories atomically.
    fn transient_audition(&mut self) -> Option<&mut dyn NativeProcessorAudition> {
        None
    }
    fn transient_audition_requested_selection(&self) -> Option<ProcessorAuditionSelection> {
        None
    }
    fn as_any(&self) -> &dyn Any;
    /// Drain committed provider telemetry only; never expose speculative work.
    /// This callback-side operation is bounded, allocation-free and infallible.
    fn take_dynamics_meter(&mut self) -> Option<crate::DynamicsMeter> {
        None
    }
    /// Drain once on commit, discarding readings when metering is inactive.
    /// Must be bounded, allocation-free and independent of audible history.
    fn publish_meters(&mut self, meter: Option<&DeviceMeter>) {
        if let (Some(reading), Some(meter)) = (self.take_dynamics_meter(), meter) {
            meter.observe_dynamics(reading);
        }
    }
}

/// One prepared processing selection. PoweredOff owns no DSP or source.
/// Legacy byte declarations remain per twin; the general interface always
/// reports checked TOTAL owner bytes.
#[derive(Clone)]
pub enum PreparedProcessorFactory {
    Legacy(Arc<dyn PreparedNativeProcessor>),
    Owned(Arc<dyn PreparedOwnedProcessorRuntime>),
    /// Borrowed staged graph capability; never an owned rollbackable DSP facade.
    Foreign(crate::foreign::PreparedForeignProcessor),
    /// An explicitly disabled Main hosted effect. No processor or source is
    /// constructed; its saved configuration remains graph metadata only.
    PoweredOff,
}
impl PreparedProcessorFactory {
    pub fn is_powered_off(&self) -> bool {
        matches!(self, Self::PoweredOff)
    }

    pub fn parameter_automation_descriptor(
        &self,
        parameter: hex_lattice_contract::ParameterId,
    ) -> Option<hex_lattice_contract::ParameterDescriptor> {
        match self {
            Self::Legacy(v) => v.parameter_automation_descriptor(parameter),
            Self::Owned(v) => v.parameter_automation_descriptor(parameter),
            Self::Foreign(_) | Self::PoweredOff => None,
        }
    }
    pub fn supports_parameter_automation(
        &self,
        parameter: hex_lattice_contract::ParameterId,
    ) -> bool {
        match self {
            Self::Legacy(value) => value.supports_parameter_automation(parameter),
            Self::Owned(value) => value.supports_parameter_automation(parameter),
            Self::Foreign(_) | Self::PoweredOff => false,
        }
    }
    pub fn parameter_modulation_semantics(
        &self,
        parameter: hex_lattice_contract::ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        match self {
            Self::Legacy(value) => value.parameter_modulation_semantics(parameter),
            Self::Owned(value) => value.parameter_modulation_semantics(parameter),
            Self::Foreign(_) | Self::PoweredOff => None,
        }
    }
    /// Outer allocation only. A definition's control-storage bound must also
    /// cover any objects the native factory itself retains.
    pub fn native_factory_arc_bytes(&self) -> Option<usize> {
        use std::alloc::Layout;
        let payload = match self {
            Self::Legacy(factory) => Layout::for_value(factory.as_ref()),
            Self::Owned(factory) => Layout::for_value(factory.as_ref()),
            Self::Foreign(_) | Self::PoweredOff => return None,
        };
        Some(
            Layout::new::<[usize; 2]>()
                .extend(payload)
                .ok()?
                .0
                .pad_to_align()
                .size(),
        )
    }

    pub fn runtime_version(&self) -> u32 {
        match self {
            Self::Legacy(v) => v.runtime_version(),
            Self::Owned(v) => v.runtime_version(),
            Self::Foreign(_) | Self::PoweredOff => 1,
        }
    }
    /// Provider pair plus any explicitly reserved host dry pair. Inline host
    /// history is charged in the entry itself. Compiler, bank and retained-tail
    /// budgets all consume this one quote; providers still declare private DSP
    /// storage independently for their actual runtime construction check.
    pub fn declared_pair_bytes(&self) -> Option<usize> {
        let provider = match self {
            Self::Legacy(v) => v.declared_runtime_bytes().checked_mul(2),
            Self::Owned(v) => Some(v.declared_pair_bytes()),
            Self::Foreign(_) | Self::PoweredOff => Some(0), // no DSP storage in this factory
        }?;
        let dry = match self.reserved_bypass_frames().ok()? {
            Some(frames) => usize::try_from(frames)
                .ok()?
                .checked_mul(std::mem::size_of::<StereoFrame>())?
                .checked_mul(2)?,
            None => 0,
        };
        provider.checked_add(dry)
    }
    pub(crate) fn reserved_bypass_frames(&self) -> Result<Option<u32>, DeviceContractError> {
        let Self::Owned(value) = self else {
            return Ok(None);
        };
        let Some(frames) = value.reserved_bypass_latency_frames() else {
            return Ok(None);
        };
        if !(1..=MAX_RESERVED_BYPASS_FRAMES).contains(&frames)
            || value.algorithmic_latency_frames() != Some(frames)
        {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        Ok(Some(frames))
    }
    pub fn output_tail(&self) -> OutputTail {
        match self {
            Self::Legacy(v) => v.output_tail(),
            Self::Owned(v) => v.output_tail(),
            Self::Foreign(value) => value.output_tail(),
            Self::PoweredOff => OutputTail::Finite { max_tail_frames: 0 },
        }
    }
    pub fn algorithmic_latency_frames(&self) -> Option<u32> {
        match self {
            Self::Legacy(v) => v.algorithmic_latency_frames(),
            Self::Owned(v) => v.algorithmic_latency_frames(),
            Self::Foreign(v) => Some(v.total_latency_frames()),
            Self::PoweredOff => Some(0),
        }
    }
    pub(crate) fn supports_latency_aligned_bypass(&self) -> bool {
        matches!(self, Self::Legacy(value) if value.supports_latency_aligned_bypass())
            || self
                .reserved_bypass_frames()
                .is_ok_and(|frames| frames.is_some())
    }

    /// Control-side frequency response preview capability, when actually supported.
    pub fn frequency_response_at_hz(&self, hz: f32) -> Option<[f32; 2]> {
        match self {
            Self::Legacy(v) => v.frequency_response_at_hz(hz),
            Self::Owned(v) => v.frequency_response_at_hz(hz),
            Self::Foreign(_) | Self::PoweredOff => None,
        }
    }
}

/// General prepared instance. The old literal type and constructor remain valid
/// and convert once on control; there is no positional factory sidecar.
#[derive(Clone)]
pub struct PreparedRuntimeInstance {
    pub modulation: Option<crate::PreparedModulationState>,
    pub automation: crate::PreparedParameterAutomation,
    pub meter: Arc<DeviceMeter>,
    pub owner: ProcessorChainOwner,
    pub device_id: u64,
    pub device_type: DeviceTypeId,
    pub matrix: StereoMatrix,
    pub bypassed: bool,
    pub sample_rate: u32,
    pub configuration: Option<Arc<NativeDeviceState>>,
    pub definition: Option<PreparedProcessorFactory>,
}
impl PreparedRuntimeInstance {
    /// Processing facts for this prepared instance, without endpoint custody.
    pub fn foreign_processor(&self) -> Option<crate::foreign::PreparedForeignProcessor> {
        match self.definition {
            Some(PreparedProcessorFactory::Foreign(processor)) => Some(processor),
            _ => None,
        }
    }

    pub fn algorithmic_latency_frames(&self) -> Option<u32> {
        if self.bypassed
            && self.definition.as_ref().is_none_or(|factory| {
                !matches!(factory, PreparedProcessorFactory::Foreign(_))
                    && !factory.supports_latency_aligned_bypass()
            })
        {
            Some(0)
        } else {
            self.definition.as_ref().map_or(
                Some(0),
                PreparedProcessorFactory::algorithmic_latency_frames,
            )
        }
    }
}
impl From<PreparedProcessorInstance> for PreparedRuntimeInstance {
    fn from(value: PreparedProcessorInstance) -> Self {
        Self {
            modulation: None,
            automation: Default::default(),
            meter: value.meter,
            owner: value.owner,
            device_id: value.device_id,
            device_type: value.device_type,
            matrix: value.matrix,
            bypassed: value.bypassed,
            sample_rate: value.sample_rate,
            configuration: value.configuration,
            definition: value.definition.map(PreparedProcessorFactory::Legacy),
        }
    }
}
/// General registry result; the legacy preparation result remains unchanged.
pub struct PreparedRuntimeDevice {
    pub matrix: StereoMatrix,
    pub processor: Option<PreparedProcessorFactory>,
}

impl PreparedProcessorFactory {
    pub fn legacy(&self) -> Option<&Arc<dyn PreparedNativeProcessor>> {
        match self {
            Self::Legacy(value) => Some(value),
            Self::Owned(_) | Self::Foreign(_) | Self::PoweredOff => None,
        }
    }
    pub fn is_owned(&self) -> bool {
        matches!(self, Self::Owned(_))
    }
}
impl std::fmt::Debug for PreparedRuntimeInstance {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedRuntimeInstance")
            .field("owner", &self.owner)
            .field("device_id", &self.device_id)
            .field("device_type", &self.device_type)
            .field("matrix", &self.matrix)
            .field("bypassed", &self.bypassed)
            .field("sample_rate", &self.sample_rate)
            .field("stateful", &self.definition.is_some())
            .field(
                "owned",
                &self
                    .definition
                    .as_ref()
                    .is_some_and(PreparedProcessorFactory::is_owned),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct ReservationQuote {
        frames: Option<u32>,
        latency: Option<u32>,
    }
    impl PreparedOwnedProcessorRuntime for ReservationQuote {
        fn reserved_bypass_latency_frames(&self) -> Option<u32> {
            self.frames
        }
        fn algorithmic_latency_frames(&self) -> Option<u32> {
            self.latency
        }
        fn runtime_version(&self) -> u32 {
            1
        }
        fn declared_pair_bytes(&self) -> usize {
            17
        }
        fn output_tail(&self) -> OutputTail {
            OutputTail::Finite { max_tail_frames: 0 }
        }
        fn create_runtime(&self) -> Result<Box<dyn OwnedProcessorRuntime>, DeviceContractError> {
            Ok(Box::new(EmptyHistory))
        }
    }
    #[test]
    fn reserved_bypass_quote_refuses_unbounded_or_mismatched_latency() {
        for (frames, latency) in [
            (Some(0), Some(0)),
            (
                Some(MAX_RESERVED_BYPASS_FRAMES + 1),
                Some(MAX_RESERVED_BYPASS_FRAMES + 1),
            ),
            (Some(12), None),
            (Some(12), Some(13)),
        ] {
            let factory =
                PreparedProcessorFactory::Owned(Arc::new(ReservationQuote { frames, latency }));
            assert!(factory.declared_pair_bytes().is_none());
            assert!(!factory.supports_latency_aligned_bypass());
        }
        for frames in [1, 16, 17, MAX_RESERVED_BYPASS_FRAMES] {
            let factory = PreparedProcessorFactory::Owned(Arc::new(ReservationQuote {
                frames: Some(frames),
                latency: Some(frames),
            }));
            assert_eq!(
                factory.declared_pair_bytes(),
                Some(17 + 2 * frames as usize * std::mem::size_of::<StereoFrame>())
            );
            assert!(factory.supports_latency_aligned_bypass());
        }
        let default = PreparedProcessorFactory::Owned(Arc::new(ReservationQuote {
            frames: None,
            latency: Some(100),
        }));
        assert_eq!(default.declared_pair_bytes(), Some(17));
        assert!(!default.supports_latency_aligned_bypass());
    }

    // An actually empty provider history isolates host dry custody from the
    // provider's own quiescence and layout decisions.
    struct EmptyHistory;
    impl OwnedProcessorRuntime for EmptyHistory {
        fn fixed_storage_pair_bytes(&self) -> Option<usize> {
            Some(0)
        }
        fn begin_block(&mut self) {}
        fn process_block(&mut self, _: &mut [StereoFrame], _: &dyn crate::DeviceResources) {}
        fn commit_block(&mut self) {}
        fn rollback_block(&mut self) {}
        fn reset(&mut self) {}
        fn committed_is_quiescent(&self) -> bool {
            true
        }
        fn speculative_is_quiescent(&self) -> bool {
            true
        }
        fn can_inherit_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
            old.as_any().is::<Self>()
        }
        fn can_retarget_parameters_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
            self.can_inherit_from(old)
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }
    #[test]
    fn changed_dry_layout_waits_for_its_donor_and_clears_a_reused_candidate() {
        let make = |frames: u32, bypassed| {
            let kind = DeviceTypeId::from_static("test.reserved.bypass");
            crate::NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
                modulation: None,
                automation: Default::default(),
                meter: Default::default(),
                owner: ProcessorChainOwner::Track(1),
                device_id: 1,
                device_type: kind,
                matrix: StereoMatrix::identity(),
                bypassed,
                sample_rate: 48_000,
                configuration: Some(Arc::new(
                    NativeDeviceState::new(kind, 1, frames.to_le_bytes().to_vec()).unwrap(),
                )),
                definition: Some(PreparedProcessorFactory::Owned(Arc::new(
                    ReservationQuote {
                        frames: Some(frames),
                        latency: Some(frames),
                    },
                ))),
            }])
            .unwrap()
        };
        let mut old = make(12, true);
        old.begin_block();
        old.process_block(&mut [[0.5; 2]; 1]).unwrap();
        old.commit_block();
        let mut next = make(24, true);
        next.begin_block();
        next.process_block(&mut [[0.75; 2]; 32]).unwrap();
        next.commit_block();
        assert!(!next.can_inherit_from(&old));
        assert!(!next.can_retarget_parameters_from_range(&old, 0..1));
        old.reset();
        assert!(next.can_inherit_from(&old));
        assert!(next.can_retarget_parameters_from_range(&old, 0..1));
        next.transfer_history_from(&mut old);
        let mut silence = [[0.0; 2]; 48];
        next.begin_block();
        next.process_block(&mut silence).unwrap();
        next.commit_block();
        assert_eq!(
            silence, [[0.0; 2]; 48],
            "fresh layout must not replay the candidate's former dry input"
        );
    }

    struct Clock;
    impl NativeInstrumentClock for Clock {
        fn beat_at_offset(&self, offset: usize) -> Option<u64> {
            Some(100 + offset as u64)
        }
        fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
            Some(200 + offset as u64)
        }
        fn arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
            Some(offset as u64 % 2)
        }
        fn loop_pass_at_offset(&self, offset: usize) -> Option<u64> {
            Some(offset as u64 / 2)
        }
        fn transport_is_running(&self) -> Option<bool> {
            Some(false)
        }
    }
    #[derive(Default)]
    struct Probe {
        observed: Vec<[Option<u64>; 4]>,
        running: Vec<Option<bool>>,
    }
    impl OwnedProcessorRuntime for Probe {
        fn fixed_storage_pair_bytes(&self) -> Option<usize> {
            None
        }
        fn begin_block(&mut self) {}
        fn process_block(
            &mut self,
            _frames: &mut [StereoFrame],
            _resources: &dyn crate::DeviceResources,
        ) {
        }
        fn process_block_with_clock(
            &mut self,
            frames: &mut [StereoFrame],
            clock: Option<&dyn NativeInstrumentClock>,
            _resources: &dyn crate::DeviceResources,
        ) {
            // Test-only observation allocation; this provider is never admitted.
            for (offset, frame) in frames.iter_mut().enumerate() {
                self.observed.push([
                    clock.and_then(|c| c.beat_at_offset(offset)),
                    clock.and_then(|c| c.performance_frame_at_offset(offset)),
                    clock.and_then(|c| c.arrangement_frame_at_offset(offset)),
                    clock.and_then(|c| c.loop_pass_at_offset(offset)),
                ]);
                self.running
                    .push(clock.and_then(NativeInstrumentClock::transport_is_running));
                *frame = [99.0; 2];
            }
        }
        fn commit_block(&mut self) {}
        fn rollback_block(&mut self) {}
        fn reset(&mut self) {}
        fn committed_is_quiescent(&self) -> bool {
            true
        }
        fn speculative_is_quiescent(&self) -> bool {
            true
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }
    #[test]
    fn default_owned_auxiliary_entry_refuses_without_touching_audio() {
        let mut probe = Probe::default();
        let mut main = [[0.25, -0.5]; 2];
        let key = [[0.5; 2]; 2];
        let mut silence = [[7.0; 2]; 2];
        let block =
            crate::StereoAuxiliaryBlock::new(&mut main, Some(&key), &mut silence, 2).unwrap();
        assert!(matches!(
            probe.process_block_with_auxiliary(
                block,
                None,
                None,
                false,
                &crate::EMPTY_DEVICE_RESOURCES
            ),
            Err(DeviceContractError::UnsupportedProcessingClass)
        ));
        assert_eq!(main, [[0.25, -0.5]; 2]);
        assert_eq!(silence, [[7.0; 2]; 2]);
    }

    #[test]
    fn default_owned_bypass_preserves_dry_and_every_shifted_clock_observation() {
        let mut probe = Probe::default();
        let mut frames = [[0.25, -0.5]; 5];
        probe.process_bypassed_block_with_clock(
            &mut frames,
            Some(&Clock),
            &crate::EMPTY_DEVICE_RESOURCES,
        );
        for (offset, observed) in probe.observed.iter().enumerate() {
            assert_eq!(
                *observed,
                [
                    Some(100 + offset as u64),
                    Some(200 + offset as u64),
                    Some(offset as u64 % 2),
                    Some(offset as u64 / 2)
                ]
            );
        }
        assert_eq!(probe.running, [Some(false); 5]);
        assert_eq!(frames, [[0.25, -0.5]; 5]);
        probe.process_bypassed_block_with_clock(&mut frames, None, &crate::EMPTY_DEVICE_RESOURCES);
        assert_eq!(probe.observed[5..], [[None; 4]; 5]);
        assert_eq!(probe.running[5..], [None; 5]);
        assert_eq!(frames, [[0.25, -0.5]; 5]);
    }

    fn memoryless_retarget_gain_descriptor() -> hex_lattice_contract::ParameterDescriptor {
        hex_lattice_contract::ParameterDescriptor {
            id: hex_lattice_contract::ParameterId::from_static(1),
            label: hex_lattice_contract::ParameterLabel::from_static("gain"),
            kind: hex_lattice_contract::ParameterKind::Float {
                min: 0.0,
                max: 2.0,
                unit: None,
            },
            default: hex_lattice_contract::ParameterValue::Float(1.0),
            presentation: hex_lattice_contract::ParameterPresentation::Linear,
        }
    }

    struct MemorylessRetargetFactory {
        allow: bool,
        latency: u32,
    }
    struct MemorylessRetargetRuntime {
        allow: bool,
    }
    impl PreparedOwnedProcessorRuntime for MemorylessRetargetFactory {
        fn runtime_version(&self) -> u32 {
            1
        }
        fn declared_pair_bytes(&self) -> usize {
            std::mem::size_of::<MemorylessRetargetRuntime>() * 2
        }
        fn algorithmic_latency_frames(&self) -> Option<u32> {
            Some(self.latency)
        }
        fn output_tail(&self) -> OutputTail {
            OutputTail::Unbounded
        }
        fn parameter_automation_descriptor(
            &self,
            parameter: hex_lattice_contract::ParameterId,
        ) -> Option<hex_lattice_contract::ParameterDescriptor> {
            (parameter == hex_lattice_contract::ParameterId::from_static(1))
                .then(memoryless_retarget_gain_descriptor)
        }
        fn supports_parameter_automation(
            &self,
            parameter: hex_lattice_contract::ParameterId,
        ) -> bool {
            parameter == hex_lattice_contract::ParameterId::from_static(1)
        }
        fn create_runtime(&self) -> Result<Box<dyn OwnedProcessorRuntime>, DeviceContractError> {
            Ok(Box::new(MemorylessRetargetRuntime { allow: self.allow }))
        }
    }
    impl OwnedProcessorRuntime for MemorylessRetargetRuntime {
        fn supports_parameter_automation(
            &self,
            parameter: hex_lattice_contract::ParameterId,
        ) -> bool {
            parameter == hex_lattice_contract::ParameterId::from_static(1)
        }
        fn process_block_with_automation(
            &mut self,
            _: &mut [StereoFrame],
            _: Option<&dyn NativeInstrumentClock>,
            _: &dyn crate::NativeParameterAutomation,
            _: &dyn crate::DeviceResources,
        ) -> Result<(), DeviceContractError> {
            Ok(())
        }
        fn fixed_storage_pair_bytes(&self) -> Option<usize> {
            Some(std::mem::size_of::<Self>() * 2)
        }
        fn begin_block(&mut self) {}
        fn process_block(&mut self, _: &mut [StereoFrame], _: &dyn crate::DeviceResources) {}
        fn commit_block(&mut self) {}
        fn rollback_block(&mut self) {}
        fn reset(&mut self) {}
        fn committed_is_quiescent(&self) -> bool {
            true
        }
        fn speculative_is_quiescent(&self) -> bool {
            true
        }
        fn permits_memoryless_parameter_retarget(&self) -> bool {
            self.allow
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    #[test]
    fn memoryless_to_stateful_parameter_retarget_requires_opt_in_and_preserves_mute_silence() {
        let kind = DeviceTypeId::from_static("test.memoryless.retarget");
        let make = |definition: Option<PreparedProcessorFactory>,
                    matrix: StereoMatrix,
                    bypassed: bool,
                    rate: u32,
                    tag: u8| {
            crate::NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
                modulation: None,
                automation: Default::default(),
                meter: Default::default(),
                owner: ProcessorChainOwner::Track(1),
                device_id: 7,
                device_type: kind,
                matrix,
                bypassed,
                sample_rate: rate,
                configuration: Some(Arc::new(
                    NativeDeviceState::new(kind, 1, vec![tag]).unwrap(),
                )),
                definition,
            }])
            .unwrap()
        };
        let zero = StereoMatrix::new([[0.0, 0.0], [0.0, 0.0]]).unwrap();
        let mem_muted = make(None, zero, false, 48_000, 0);
        let mem_unity = make(None, StereoMatrix::identity(), false, 48_000, 1);
        let opted_in = make(
            Some(PreparedProcessorFactory::Owned(Arc::new(
                MemorylessRetargetFactory {
                    allow: true,
                    latency: 0,
                },
            ))),
            StereoMatrix::identity(),
            false,
            48_000,
            2,
        );
        let opted_out = make(
            Some(PreparedProcessorFactory::Owned(Arc::new(
                MemorylessRetargetFactory {
                    allow: false,
                    latency: 0,
                },
            ))),
            StereoMatrix::identity(),
            false,
            48_000,
            3,
        );
        let latent = make(
            Some(PreparedProcessorFactory::Owned(Arc::new(
                MemorylessRetargetFactory {
                    allow: true,
                    latency: 4,
                },
            ))),
            StereoMatrix::identity(),
            false,
            48_000,
            4,
        );
        let bypassed = make(
            Some(PreparedProcessorFactory::Owned(Arc::new(
                MemorylessRetargetFactory {
                    allow: true,
                    latency: 0,
                },
            ))),
            StereoMatrix::identity(),
            true,
            48_000,
            5,
        );
        let wrong_rate = make(
            Some(PreparedProcessorFactory::Owned(Arc::new(
                MemorylessRetargetFactory {
                    allow: true,
                    latency: 0,
                },
            ))),
            StereoMatrix::identity(),
            false,
            44_100,
            6,
        );

        assert!(opted_in.can_retarget_parameters_from_range(&mem_unity, 0..1));
        assert!(mem_unity.can_retarget_parameters_from_range(&opted_in, 0..1));
        assert!(opted_in.can_retarget_parameters_from_range(&mem_muted, 0..1));
        assert!(mem_muted.can_retarget_parameters_from_range(&opted_in, 0..1));
        assert!(!opted_out.can_retarget_parameters_from_range(&mem_unity, 0..1));
        assert!(!mem_unity.can_retarget_parameters_from_range(&opted_out, 0..1));
        assert!(!latent.can_retarget_parameters_from_range(&mem_unity, 0..1));
        assert!(!bypassed.can_retarget_parameters_from_range(&mem_unity, 0..1));
        assert!(!wrong_rate.can_retarget_parameters_from_range(&mem_unity, 0..1));

        // Transitioning from stateful (identity host matrix) back to muted
        // memoryless (zero host matrix) must not falsely ramp out of silence.
        let mut old = opted_in;
        let mut next = mem_muted;
        next.transfer_history_from(&mut old);
        let mut frames = [[0.5, -0.5]; 16];
        next.begin_block();
        next.process_block(&mut frames).unwrap();
        next.commit_block();
        assert_eq!(frames, [[0.0, 0.0]; 16]);
    }

    #[test]
    fn memoryless_to_stateful_parameter_retarget_allows_automated_opt_in_providers() {
        use hex_lattice_contract::{
            ParameterAutomation, ParameterChangeImpact, ParameterModulation,
            ParameterNormalization, ParameterSemantics, ParameterSmoothing, ParameterStepping,
        };

        let kind = DeviceTypeId::from_static("test.memoryless.retarget.auto");
        let descriptor = memoryless_retarget_gain_descriptor();
        let semantics = ParameterSemantics {
            access: hex_lattice_contract::ParameterAccess::ReadWrite,
            normalization: ParameterNormalization::Linear,
            stepping: ParameterStepping::Continuous,
            automation: ParameterAutomation::DeviceArrangementEnvelope,
            modulation: ParameterModulation::Unsupported,
            smoothing: ParameterSmoothing::None,
            change_impact: ParameterChangeImpact::ValueOnly,
        };
        let automated = crate::PreparedParameterAutomation::new(
            vec![crate::ParameterAutomationLane {
                descriptor,
                semantics,
                points: 0..1,
            }],
            vec![crate::ParameterAutomationPoint {
                beat_raw: 0,
                normalized: 0.5,
                step: false,
                curve_tension_millis: 0,
            }],
        )
        .unwrap();

        let make = |definition: Option<PreparedProcessorFactory>,
                    automation: crate::PreparedParameterAutomation,
                    tag: u8| {
            crate::NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
                modulation: None,
                automation,
                meter: Default::default(),
                owner: ProcessorChainOwner::Track(1),
                device_id: 9,
                device_type: kind,
                matrix: StereoMatrix::identity(),
                bypassed: false,
                sample_rate: 48_000,
                configuration: Some(Arc::new(
                    NativeDeviceState::new(kind, 1, vec![tag]).unwrap(),
                )),
                definition,
            }])
            .unwrap()
        };

        let mem = make(None, Default::default(), 0);
        let opted_in_auto = make(
            Some(PreparedProcessorFactory::Owned(Arc::new(
                MemorylessRetargetFactory {
                    allow: true,
                    latency: 0,
                },
            ))),
            automated.clone(),
            1,
        );
        let opted_out_auto = make(
            Some(PreparedProcessorFactory::Owned(Arc::new(
                MemorylessRetargetFactory {
                    allow: false,
                    latency: 0,
                },
            ))),
            automated,
            2,
        );

        assert!(opted_in_auto.can_retarget_parameters_from_range(&mem, 0..1));
        assert!(mem.can_retarget_parameters_from_range(&opted_in_auto, 0..1));
        assert!(!opted_out_auto.can_retarget_parameters_from_range(&mem, 0..1));
        assert!(!mem.can_retarget_parameters_from_range(&opted_out_auto, 0..1));
    }
}
