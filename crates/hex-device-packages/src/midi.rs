//! Installed MIDI processors use the ordinary transactional MIDI pair.
//! Preparation probes the declared budgets on control, then each runtime
//! must reproduce the same declaration before either twin can be admitted.
use super::{shared::SharedPackageDefinition, *};
use hex_device_abi::{MidiCall, MidiEvents, MidiQuery};
use hex_lattice::midi_processor::{
    MidiProcessorOutput, MutableMidiProcessorRuntime, NativeMidiProcessorError as Error,
    PreparedNativeMidiProcessor,
};
use hex_lattice_contract::{
    ParameterAccess, ParameterAutomation, ParameterChangeImpact, ParameterModulation,
    ParameterNormalization, ParameterSemantics, ParameterSmoothing, ParameterStepping,
    package_abi::*,
};
mod runtime;
use runtime::Runtime;

pub struct InstalledPackageMidiProcessor {
    shared: SharedPackageDefinition,
}

impl InstalledPackageMidiProcessor {
    /// Load an admitted MIDI processor package `.dylib` on control. Never call on Play.
    pub fn load_on_control(
        dylib_path: &Path,
        publisher_id: impl Into<String>,
        package_sha256: [u8; 32],
    ) -> Result<Self, DeviceContractError> {
        let shared = SharedPackageDefinition::load(
            dylib_path,
            publisher_id.into(),
            package_sha256,
            DEVICE_KIND_MIDI_PROCESSOR,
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

impl NativeDeviceMetadata for InstalledPackageMidiProcessor {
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
        hex_lattice_contract::MIDI_EFFECT_PORTS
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
        self.shared.validate_and_decode(state)?;
        Ok(self.shared.parameters.clone())
    }

    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<Option<ParameterSemantics>, DeviceContractError> {
        self.shared.validate_and_decode(state)?;
        let d = self
            .shared
            .parameters
            .iter()
            .find(|d| d.id == parameter)
            .ok_or(DeviceContractError::UnknownParameter)?;
        if self.shared.setup.contains(&parameter) {
            return Ok(None);
        }
        let (normalization, stepping) = match d.kind {
            ParameterKind::Bool => (ParameterNormalization::Discrete, ParameterStepping::Boolean),
            ParameterKind::Choice { .. } => {
                (ParameterNormalization::Discrete, ParameterStepping::Choice)
            }
            ParameterKind::Float { .. } => (
                if d.presentation == ParameterPresentation::Logarithmic {
                    ParameterNormalization::PositiveLogarithmic
                } else {
                    ParameterNormalization::Linear
                },
                ParameterStepping::Continuous,
            ),
        };
        Ok(Some(ParameterSemantics {
            access: ParameterAccess::ReadWrite,
            normalization,
            stepping,
            automation: ParameterAutomation::DeviceArrangementEnvelope,
            modulation: ParameterModulation::Unsupported,
            smoothing: ParameterSmoothing::None,
            change_impact: ParameterChangeImpact::ValueOnly,
        }))
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        self.shared.default_state()
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        self.shared.validate_and_decode(state)?;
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

struct Factory {
    module: PackageModule,
    rate: u32,
    request: AbiMidiRequest,
    limits: AbiMidiReply,
}

impl NativeMidiProcessorDefinition for InstalledPackageMidiProcessor {
    fn prepare_midi_processor(
        &self,
        state: &NativeDeviceState,
        sample_rate: u32,
    ) -> Result<Box<dyn PreparedNativeMidiProcessor>, DeviceContractError> {
        let (values, _) = self.shared.validate_and_decode(state)?;
        let mut request = AbiMidiRequest::new(MIDI_PREPARE);
        request.parameter_count = values.len() as u32;
        for (out, (_, value)) in request.parameters.iter_mut().zip(values) {
            *out = value;
        }
        let module = &self.shared.module;
        let mut probe = module
            .create_instance(sample_rate)
            .map_err(|_| DeviceContractError::RuntimeAllocation)?;
        let limits = probe
            .midi_write(&request, MidiCall::default())
            .map_err(|_| DeviceContractError::MalformedState)?;
        if [
            limits.runtime_version,
            limits.twin_bytes,
            limits.max_input,
            limits.max_output,
            limits.max_active,
            limits.max_work,
        ]
        .contains(&0)
            || limits.max_input as usize > MIDI_MAX_EVENTS
            || limits.max_output as usize > MIDI_MAX_EVENTS
            || limits.twin_bytes as usize > usize::MAX - std::mem::size_of::<Runtime>()
        {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        Ok(Box::new(Factory {
            module: module.clone(),
            rate: sample_rate,
            request,
            limits,
        }))
    }
}

impl PreparedNativeMidiProcessor for Factory {
    fn runtime_version(&self) -> u32 {
        self.limits.runtime_version
    }
    fn declared_twin_bytes(&self) -> usize {
        std::mem::size_of::<Runtime>() + self.limits.twin_bytes as usize
    }
    fn max_input_events_per_block(&self) -> usize {
        self.limits.max_input as usize
    }
    fn max_output_events_per_block(&self) -> usize {
        self.limits.max_output as usize
    }
    fn max_active_occurrences(&self) -> usize {
        self.limits.max_active as usize
    }
    fn max_work_units_per_block(&self) -> usize {
        self.limits.max_work as usize
    }
    fn create_runtime(&self) -> Result<Box<dyn MutableMidiProcessorRuntime>, Error> {
        let mut instance = self
            .module
            .create_instance(self.rate)
            .map_err(|_| Error::RuntimeCreationFailed)?;
        if instance
            .midi_write(&self.request, MidiCall::default())
            .map_err(|_| Error::RuntimeCreationFailed)?
            != self.limits
        {
            return Err(Error::IncompatibleTwins);
        }
        Ok(Box::new(Runtime::new(instance, self.limits)))
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
