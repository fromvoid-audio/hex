//! Generic installed `.hexdevice` instrument adapter and zero-allocation mutable runtime.

mod events;
mod runtime;

use super::shared::*;
use super::*;
use runtime::InstalledInstrumentRuntime;

/// Generic `NativeInstrumentDefinition` backed by an installed `.hexdevice`
/// instrument package (e.g. `hex.pkg.sine`).
pub struct InstalledPackageInstrument {
    shared: SharedPackageDefinition,
}

impl InstalledPackageInstrument {
    /// Load an admitted instrument package `.dylib` on control. Never call on Play.
    pub fn load_on_control(
        dylib_path: &Path,
        publisher_id: impl Into<String>,
        package_sha256: [u8; 32],
    ) -> Result<Self, DeviceContractError> {
        let shared = SharedPackageDefinition::load(
            dylib_path,
            publisher_id.into(),
            package_sha256,
            DEVICE_KIND_INSTRUMENT,
        )?;
        Ok(Self { shared })
    }

    pub fn capabilities(&self) -> u64 {
        self.shared.descriptor.capabilities
    }

    pub fn package_identity(&self) -> &PackageIdentityEnvelope {
        &self.shared.identity
    }

    pub fn parameter_names(&self) -> &[String] {
        &self.shared.parameter_names
    }

    pub fn active_module_leases(&self) -> usize {
        self.shared.module.active_lease_count()
    }
}

impl NativeDeviceMetadata for InstalledPackageInstrument {
    fn type_id(&self) -> DeviceTypeId {
        self.shared.type_id
    }

    fn state_version(&self) -> u32 {
        self.shared.descriptor.state_version
    }

    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }

    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::STEREO_INSTRUMENT_PORTS
    }

    fn parameter_enabled(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        self.shared.parameter_enabled(state, parameter)
    }

    fn descriptors_for_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<Vec<ParameterDescriptor>, DeviceContractError> {
        let _ = self.shared.validate_and_decode(state)?;
        Ok(self.shared.parameters.clone())
    }

    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        self.shared.default_state()
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let _ = self.shared.validate_and_decode(state)?;
        Ok(state.clone())
    }

    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        self.shared.read_parameter(state, parameter)
    }

    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        self.shared.patch_parameter(state, parameter, value)
    }
}

const STANDARD: usize = PACKAGE_ABI_MAX_PARAMS as usize;
const WIDE: usize = hex_lattice_contract::package_abi::PACKAGE_ABI_WIDE_PARAMS as usize;
const _: () = assert!(PACKAGE_ABI_MAX_PARAMS == PACKAGE_ABI_MAX_PARAM_EVENTS);

impl NativeInstrumentDefinition for InstalledPackageInstrument {
    fn supports_asset_resources(&self) -> bool {
        (self.shared.descriptor.capabilities & CAP_BORROWED_RESOURCES) != 0
    }

    fn resource_factory_inline_bound(&self) -> Option<usize> {
        self.supports_asset_resources()
            .then_some(if self.shared.parameters.len() > STANDARD {
                std::mem::size_of::<PreparedInstalledInstrumentFactory<WIDE>>()
            } else {
                std::mem::size_of::<PreparedInstalledInstrumentFactory<STANDARD>>()
            })
    }

    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        if self.shared.parameters.len() > STANDARD {
            self.prepare_bank::<WIDE>(state, context)
        } else {
            self.prepare_bank::<STANDARD>(state, context)
        }
    }
}

impl InstalledPackageInstrument {
    // Keep the original inline footprint for ordinary instruments, including
    // prepared resource factories. A wide bank reserves a complete sample.
    fn prepare_bank<const N: usize>(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        if self.shared.parameters.len() > N {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        let (params, raw_state) = self.shared.validate_and_decode(state)?;
        if !state.asset_references().is_empty() && !self.supports_asset_resources() {
            return Err(DeviceContractError::AssetResourcesUnavailable);
        }
        context.validate_for(state)?;
        let mut sorted_params = self.shared.parameters.clone();
        sorted_params.sort_by_key(|desc| desc.id);
        let mut base_values = [0.0f32; N];
        let mut sorted_values = params;
        sorted_values.sort_unstable_by_key(|&(id, _)| id);
        for (slot, (_, value)) in base_values.iter_mut().zip(sorted_values) {
            *slot = value;
        }
        // Precompute exact per-MIDI-note detune cents from the host TuningTable on control
        // so the audio callback performs zero transcendental tuning math.
        let mut note_detune_cents = [0.0f32; 128];
        let freqs = context.tuning.frequencies();
        for (pitch, slot) in note_detune_cents.iter_mut().enumerate() {
            let standard_hz = 440.0 * 2.0_f64.powf((pitch as f64 - 69.0) / 12.0);
            let tuned_hz = freqs[pitch];
            let cents = if tuned_hz.is_finite() && tuned_hz > 0.0 {
                (1200.0 * (tuned_hz / standard_hz).log2()) as f32
            } else {
                0.0
            };
            *slot = if cents.abs() < 1e-4 { 0.0 } else { cents };
        }
        let mut initial_raw_state = [0u8; PACKAGE_ABI_MAX_STATE_BYTES as usize];
        if raw_state.len() > initial_raw_state.len() {
            return Err(DeviceContractError::MalformedState);
        }
        let initial_raw_state_len = raw_state.len();
        initial_raw_state[..initial_raw_state_len].copy_from_slice(raw_state);
        if (self.shared.descriptor.capabilities & CAP_STATE_PERSISTENCE) != 0
            && initial_raw_state_len > 0
        {
            let mut probe = self
                .shared
                .module
                .create_instance(context.sample_rate)
                .map_err(|_| DeviceContractError::RuntimeAllocation)?;
            probe
                .set_state(&initial_raw_state[..initial_raw_state_len])
                .map_err(|_| DeviceContractError::MalformedState)?;
        }
        let mut param_descriptors = [ParameterDescriptor {
            id: ParameterId::from_static(1),
            label: ParameterLabel::from_static("param"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        }; N];
        let param_count = sorted_params.len();
        param_descriptors[..param_count].copy_from_slice(&sorted_params);
        Ok(Box::new(PreparedInstalledInstrument {
            module: self.shared.module.clone(),
            descriptor: self.shared.descriptor,
            sample_rate: context.sample_rate,
            initial_raw_state,
            initial_raw_state_len,
            parameters: param_descriptors,
            param_count,
            base_values,
            note_detune_cents,
            required_resource_count: state.asset_references().len(),
        }))
    }
}

struct PreparedInstalledInstrument<const N: usize> {
    module: PackageModule,
    descriptor: AbiDescriptor,
    sample_rate: u32,
    initial_raw_state: [u8; PACKAGE_ABI_MAX_STATE_BYTES as usize],
    initial_raw_state_len: usize,
    parameters: [ParameterDescriptor; N],
    param_count: usize,
    base_values: [f32; N],
    note_detune_cents: [f32; 128],
    required_resource_count: usize,
}

impl<const N: usize> PreparedNativeInstrument for PreparedInstalledInstrument<N> {
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.descriptor.reported_latency_frames)
    }

    fn prepare_note(
        &self,
        _pitch: u8,
        _velocity: u8,
    ) -> Result<PreparedAnalyticNote, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }

    fn prepare_mutable_runtime(
        &self,
    ) -> Result<Option<Box<dyn PreparedMutableInstrumentRuntime>>, DeviceContractError> {
        Ok(Some(Box::new(PreparedInstalledInstrumentFactory {
            module: self.module.clone(),
            descriptor: self.descriptor,
            sample_rate: self.sample_rate,
            initial_raw_state: self.initial_raw_state,
            initial_raw_state_len: self.initial_raw_state_len,
            parameters: self.parameters,
            param_count: self.param_count,
            base_values: self.base_values,
            note_detune_cents: self.note_detune_cents,
            required_resource_count: self.required_resource_count,
        })))
    }
}

/// Inline-only immutable factory for installed instrument packages (`#3002`).
/// Owns zero variable heap buffers; holds only its `PackageModule` generation
/// lease and fixed-size state/parameter metadata.
struct PreparedInstalledInstrumentFactory<const N: usize> {
    module: PackageModule,
    descriptor: AbiDescriptor,
    sample_rate: u32,
    initial_raw_state: [u8; PACKAGE_ABI_MAX_STATE_BYTES as usize],
    initial_raw_state_len: usize,
    parameters: [ParameterDescriptor; N],
    param_count: usize,
    base_values: [f32; N],
    note_detune_cents: [f32; 128],
    required_resource_count: usize,
}

impl<const N: usize> PreparedMutableInstrumentRuntime for PreparedInstalledInstrumentFactory<N> {
    fn resource_factory_inline_bytes(&self) -> Option<usize> {
        ((self.descriptor.capabilities & CAP_BORROWED_RESOURCES) != 0)
            .then_some(std::mem::size_of::<Self>())
    }

    fn parameter_automation_descriptors(&self) -> &[ParameterDescriptor] {
        if (self.descriptor.capabilities & CAP_PARAMETER_EVENTS) != 0 {
            &self.parameters[..self.param_count]
        } else {
            &[]
        }
    }

    fn supports_note_pressure(&self) -> bool {
        (self.descriptor.capabilities & CAP_NOTE_EXPRESSION) != 0
    }

    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.descriptor.reported_latency_frames)
    }

    fn runtime_version(&self) -> u32 {
        self.descriptor.abi_version
    }

    fn declared_twin_bytes(&self) -> usize {
        std::mem::size_of::<InstalledInstrumentRuntime<N>>()
    }

    fn max_events_per_block(&self) -> usize {
        PACKAGE_ABI_MAX_NOTE_EVENTS as usize
    }

    fn max_active_occurrences(&self) -> usize {
        MAX_PACKAGE_VOICES
    }

    fn max_release_tail_frames(&self) -> u64 {
        u64::from(self.descriptor.tail_frames)
    }

    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        let mut instance = self.module.create_instance(self.sample_rate).ok();
        let mut faulted = instance.is_none();
        if let Some(inst) = instance.as_mut() {
            // Control-thread initialization: apply persisted state blob once at
            // creation time; real-time processing/reset/copy_history never call
            // control-side `get_state` or `set_state`.
            if (self.descriptor.capabilities & CAP_STATE_PERSISTENCE) != 0
                && self.initial_raw_state_len > 0
                && inst
                    .set_state(&self.initial_raw_state[..self.initial_raw_state_len])
                    .is_err()
            {
                instance = None;
                faulted = true;
            }
        }
        Box::new(InstalledInstrumentRuntime::new(
            runtime::InstrumentRuntimeInit {
                instance,
                faulted,
                capabilities: self.descriptor.capabilities,
                max_release_tail_frames: u64::from(self.descriptor.tail_frames),
                required_resource_count: self.required_resource_count,
                param_count: self.param_count,
                param_descriptors: self.parameters,
                base_values: self.base_values,
                note_detune_cents: self.note_detune_cents,
            },
        ))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
