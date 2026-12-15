//! Generic installed `.hexdevice` instrument adapter and zero-allocation mutable runtime.

mod events;
mod runtime;

use super::shared::*;
use super::*;
use hex_lattice_contract::package_abi::{
    AbiPressureRoute, CAP_INSTRUMENT_PREPARE, CAP_INSTRUMENT_PRESSURE, CAP_INSTRUMENT_TUNING,
    CAP_RESOURCE_PREPARE, CAP_RESOURCE_TAIL, CAP_VOICE_IDENTITIES,
};
use hex_lattice_contract::{ParameterModulation, ParameterSemantics};
use runtime::InstalledInstrumentRuntime;

#[derive(Clone, Copy)]
struct VoiceLimits {
    event_limit: usize,
    capacity: usize,
    steals_releasing: bool,
}

/// No metadata storage for existing packages. Opt-in instruments pin the
/// ordered identities and shape, never an address or an owning PCM handle.
#[derive(Clone, Copy)]
struct Bindings<const R: usize> {
    entries: [AbiResourceDescriptor; R],
    len: usize,
}

impl<const R: usize> Bindings<R> {
    fn matches(&self, resources: &dyn DeviceResources) -> bool {
        R == 0
            || (self.len == resources.len()
                && self.entries[..self.len]
                    .iter()
                    .enumerate()
                    .all(|(index, expected)| {
                        borrowed_view(resources, index).is_ok_and(|view| view.meta == *expected)
                    }))
    }
}

/// Generic `NativeInstrumentDefinition` backed by an installed `.hexdevice`
/// instrument package (e.g. `hex.pkg.sine`).
pub struct InstalledPackageInstrument {
    prepared_editor: bool,
    static_grants: Vec<(ParameterId, ParameterSemantics)>,
    controls: Option<&'static dyn hex_lattice::InstrumentControlModel>,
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
        Ok(Self {
            shared,
            prepared_editor: false,
            static_grants: Vec::new(),
            controls: None,
        })
    }

    /// Bind state-independent sample-rate targets only. The stock bank must
    /// match in full and any extra package controls must be setup-only.
    /// This does not project asset or zone state onto a different provider.
    pub fn with_static_modulation(
        mut self,
        model: &dyn NativeInstrumentDefinition,
    ) -> Result<Self, DeviceContractError> {
        let bank = model.descriptors();
        if self.controls.is_some()
            || !self.static_grants.is_empty()
            || self.capabilities() & CAP_PARAMETER_EVENTS == 0
            || !self.shared.parameters.starts_with(bank)
            || self.shared.parameters[bank.len()..]
                .iter()
                .any(|d| !self.shared.setup.contains(&d.id))
        {
            return Ok(self);
        }
        let base = model.default_state()?;
        for d in bank {
            if let Some(grant) = model.parameter_semantics_for_state(&base, d.id)?
                && grant.modulation == ParameterModulation::SampleRate
                && !self.shared.setup.contains(&d.id)
            {
                self.static_grants.push((d.id, grant));
            }
        }
        Ok(self)
    }

    fn static_grant(&self, parameter: ParameterId) -> Option<ParameterSemantics> {
        self.static_grants
            .iter()
            .find(|(id, _)| *id == parameter)
            .map(|(_, grant)| *grant)
    }

    /// Bind only an exact fixed bank, including authored initial values.
    /// Setup-only instruments carry the whole bank to the external processor.
    pub fn with_control_model(
        mut self,
        model: &'static dyn hex_lattice::InstrumentControlModel,
    ) -> Result<Self, DeviceContractError> {
        if !self.static_grants.is_empty() {
            return Ok(self);
        }
        if let Some(bank) = model.preparation_bank()? {
            let required = CAP_STATE_PERSISTENCE | CAP_INSTRUMENT_PREPARE | CAP_RESOURCE_PREPARE;
            if self.capabilities() & required == required
                && bank == self.shared.parameters
                && self.shared.default_raw_state.is_empty()
                && self
                    .shared
                    .parameters
                    .iter()
                    .filter(|d| !self.shared.setup.contains(&d.id))
                    .map(|d| d.id)
                    .eq(model.descriptors().iter().map(|d| d.id))
            {
                self.controls = Some(model);
                self.prepared_editor = true;
            }
            return Ok(self);
        }
        let base = model.default_state()?;
        let mut descriptors = model.descriptors_for_state(&base)?;
        let defaults = model.control_values(&base)?;
        if descriptors.len() != defaults.len() {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        for (descriptor, value) in descriptors.iter_mut().zip(defaults) {
            descriptor.default = value;
        }
        if descriptors == self.shared.parameters
            && self.capabilities() & CAP_INSTRUMENT_PREPARE != 0
        {
            self.controls = Some(model);
        }
        Ok(self)
    }

    /// Replace the opaque setup of a stateful instrument on control. The
    /// module validates its own bytes before resource binding and publication.
    pub fn with_preparation_state(
        &self,
        original: &NativeDeviceState,
        setup: &[u8],
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let required = CAP_STATE_PERSISTENCE | CAP_INSTRUMENT_PREPARE;
        if self.capabilities() & required != required {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        let (params, _) = self.shared.validate_and_decode(original)?;
        let payload = encode_param_wrapped_state(&self.shared.identity, &params, setup)?;
        NativeDeviceState::new(self.shared.type_id, self.state_version(), payload)?
            .with_host_metadata_from(original)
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

    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<Option<ParameterSemantics>, DeviceContractError> {
        if let Some(model) = self.controls {
            return model.parameter_semantics_for_state(&self.editor_state(state)?, parameter);
        }
        if self.static_grants.is_empty() {
            return Ok(None);
        }
        self.shared.validate_and_decode(state)?;
        Ok(self.static_grant(parameter))
    }

    fn parameter_enabled(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        if let Some(model) = self.controls {
            return model.parameter_enabled(&self.editor_state(state)?, parameter);
        }
        self.shared.parameter_enabled(state, parameter)
    }

    fn descriptors_for_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<Vec<ParameterDescriptor>, DeviceContractError> {
        if let Some(model) = self.controls.filter(|_| self.prepared_editor) {
            return model.descriptors_for_state(&self.editor_state(state)?);
        }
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
        if let Some(model) = self.controls {
            let edited = model.patch_parameter(&self.editor_state(state)?, parameter, value)?;
            return self.apply_editor_state(state, &edited);
        }
        self.shared.patch_parameter(state, parameter, value)
    }
}

const STANDARD: usize = PACKAGE_ABI_MAX_PARAMS as usize;
const WIDE: usize = hex_lattice_contract::package_abi::PACKAGE_ABI_WIDE_PARAMS as usize;
const _: () = assert!(PACKAGE_ABI_MAX_PARAMS == PACKAGE_ABI_MAX_PARAM_EVENTS);

// Keep resource factories inline. Apply setup values once on control and
// keep them out of the runtime automation descriptors.
#[derive(Clone, Copy)]
struct InitialState {
    // Pack the bank after the opaque bytes. Together they already fit in
    // the project envelope, so mixed setups need no extra factory storage.
    bytes: [u8; PACKAGE_ABI_MAX_STATE_BYTES as usize],
    raw_len: u16,
    count: u16,
}

impl InitialState {
    fn new(raw: &[u8], params: &[(u32, f32)]) -> Result<Self, DeviceContractError> {
        let mut bytes = [0; PACKAGE_ABI_MAX_STATE_BYTES as usize];
        let (setup, bank) = bytes
            .split_at_mut_checked(raw.len())
            .ok_or(DeviceContractError::StateTooLarge)?;
        setup.copy_from_slice(raw);
        if params.len() > WIDE || params.len() > bank.len() / 4 {
            return Err(DeviceContractError::StateTooLarge);
        }
        for (dst, (_, value)) in bank.chunks_exact_mut(4).zip(params) {
            dst.copy_from_slice(&value.to_le_bytes());
        }
        Ok(Self {
            bytes,
            raw_len: raw.len() as u16,
            count: params.len() as u16,
        })
    }

    fn apply(
        &self,
        instance: &mut PackageInstance,
        descriptor: &AbiDescriptor,
        tuning: &hex_lattice::TuningTable,
        pressure: Option<&AbiPressureRoute>,
    ) -> Result<u32, AbiStatus> {
        if descriptor.capabilities & CAP_INSTRUMENT_TUNING != 0 {
            instance.prepare_tuning(tuning.frequencies())?;
        }
        if let Some(route) = pressure {
            instance.prepare_pressure(route)?;
        }
        let (setup, bank) = self.bytes.split_at(usize::from(self.raw_len));
        if !setup.is_empty() {
            instance.set_state(setup)?;
        }
        if self.count == 0 {
            return Ok(descriptor.tail_frames);
        }
        let mut values = [0.; WIDE];
        let values = &mut values[..usize::from(self.count)];
        for (dst, bytes) in values.iter_mut().zip(bank.chunks_exact(4)) {
            *dst = f32::from_le_bytes(bytes.try_into().map_err(|_| AbiStatus::InvalidArg)?);
        }
        instance.prepare_instrument(values, descriptor.reported_latency_frames)
    }
}

impl NativeInstrumentDefinition for InstalledPackageInstrument {
    fn supports_modulation_bank(&self, state: &NativeDeviceState) -> bool {
        let required =
            CAP_PARAMETER_EVENTS | hex_lattice_contract::package_abi::CAP_INSTRUMENT_HISTORY;
        self.capabilities() & required == required
            && if let Some(model) = self.controls {
                self.editor_state(state)
                    .is_ok_and(|view| model.supports_modulation_bank(&view))
            } else {
                !self.static_grants.is_empty() && self.shared.validate_and_decode(state).is_ok()
            }
    }

    fn supports_pressure_mapping(&self) -> bool {
        self.capabilities() & CAP_INSTRUMENT_PRESSURE != 0
            && self
                .controls
                .is_some_and(|model| model.supports_pressure_mapping())
    }

    fn supports_per_note_pitch(&self) -> bool {
        self.capabilities()
            & (CAP_NOTE_EXPRESSION | hex_lattice_contract::package_abi::CAP_NOTE_PITCH_TIMBRE)
            != 0
    }

    fn editor_type(&self) -> DeviceTypeId {
        self.controls
            .map_or(self.shared.type_id, |model| model.type_id())
    }

    fn editor_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let Some(model) = self.controls else {
            return self.migrate_state(state);
        };
        let (params, setup) = self.shared.validate_and_decode(state)?;
        if self.prepared_editor {
            let projected = if setup.is_empty() {
                model.default_state()?
            } else {
                let (version, payload) = setup
                    .split_first_chunk::<4>()
                    .ok_or(DeviceContractError::MalformedState)?;
                NativeDeviceState::new(
                    model.type_id(),
                    u32::from_le_bytes(*version),
                    payload.to_vec(),
                )?
            };
            let projected = projected
                .with_asset_references(state.asset_references().to_vec())?
                .with_input_gain_millidb(state.input_gain_millidb())?
                .with_output_gain_millidb(state.output_gain_millidb())?;
            model.static_descriptors_for_state(&projected)?;
            return Ok(projected);
        }
        let mut projected = model.default_state()?;
        for (desc, (_, raw)) in self.shared.parameters.iter().zip(params) {
            let value = param_value_from_f32(*desc, raw);
            if value != desc.default {
                projected = model.patch_parameter(&projected, desc.id, value)?;
            }
        }
        Ok(projected)
    }

    fn apply_editor_state(
        &self,
        original: &NativeDeviceState,
        edited: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let Some(model) = self.controls else {
            return self
                .migrate_state(edited)?
                .with_host_metadata_from(original);
        };
        let (mut params, raw) = self.shared.validate_and_decode(original)?;
        let values = model.control_values(edited)?;
        if values.len() != params.len() {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        for ((desc, (_, slot)), value) in self.shared.parameters.iter().zip(&mut params).zip(values)
        {
            *slot = param_value_to_f32(*desc, value)?;
        }
        let mut setup = Vec::new();
        let raw = if self.prepared_editor {
            let default = model.default_state()?;
            if edited.payload() != default.payload()
                || edited.state_version() != default.state_version()
            {
                setup.extend_from_slice(&edited.state_version().to_le_bytes());
                setup.extend_from_slice(edited.payload());
            }
            setup.as_slice()
        } else {
            raw
        };
        let payload = encode_param_wrapped_state(&self.shared.identity, &params, raw)?;
        let result = NativeDeviceState::new(self.shared.type_id, self.state_version(), payload)?
            .with_host_metadata_from(original)?;
        if self.prepared_editor && result.asset_references() != edited.asset_references() {
            result.with_asset_references(edited.asset_references().to_vec())
        } else {
            Ok(result)
        }
    }

    fn supports_asset_resources(&self) -> bool {
        (self.shared.descriptor.capabilities & CAP_BORROWED_RESOURCES) != 0
    }

    fn resource_factory_inline_bound(&self) -> Option<usize> {
        self.supports_asset_resources().then(|| {
            if self.capabilities() & CAP_RESOURCE_PREPARE != 0 {
                self.factory_size::<MAX_DEVICE_ASSET_REFERENCES>()
            } else {
                self.factory_size::<0>()
            }
        })
    }

    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        if self.capabilities() & CAP_RESOURCE_PREPARE != 0 {
            self.prepare_bound::<MAX_DEVICE_ASSET_REFERENCES>(state, context)
        } else {
            self.prepare_bound::<0>(state, context)
        }
    }
}

impl InstalledPackageInstrument {
    fn factory_size<const R: usize>(&self) -> usize {
        if self.shared.parameters.len() > STANDARD {
            std::mem::size_of::<PreparedInstalledInstrumentFactory<WIDE, R>>()
        } else {
            std::mem::size_of::<PreparedInstalledInstrumentFactory<STANDARD, R>>()
        }
    }

    fn prepare_bound<const R: usize>(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        if self.shared.parameters.len() > STANDARD {
            self.prepare_bank::<WIDE, R>(state, context)
        } else {
            self.prepare_bank::<STANDARD, R>(state, context)
        }
    }

    // Keep the original inline footprint for ordinary instruments, including
    // prepared resource factories. A wide bank reserves a complete sample.
    fn prepare_bank<const N: usize, const R: usize>(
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
        let mut descriptor = self.shared.descriptor;
        if descriptor.capabilities & CAP_STATE_PERSISTENCE == 0 && !raw_state.is_empty() {
            return Err(DeviceContractError::MalformedState);
        }
        let bank = if descriptor.capabilities & CAP_INSTRUMENT_PREPARE != 0 {
            params.as_slice()
        } else {
            &[]
        };
        let initial = InitialState::new(raw_state, bank)?;
        let mut voices = VoiceLimits {
            event_limit: PACKAGE_ABI_MAX_NOTE_EVENTS as usize,
            capacity: MAX_PACKAGE_VOICES,
            steals_releasing: false,
        };
        let mut bindings = Bindings::<R> {
            entries: [AbiResourceDescriptor::empty(); R],
            len: state.asset_references().len(),
        };
        if descriptor.capabilities
            & (CAP_INSTRUMENT_PREPARE
                | CAP_RESOURCE_PREPARE
                | CAP_INSTRUMENT_TUNING
                | CAP_VOICE_IDENTITIES)
            != 0
            || !raw_state.is_empty()
        {
            let mut probe = self
                .shared
                .module
                .create_instance(context.sample_rate)
                .map_err(|_| DeviceContractError::RuntimeAllocation)?;
            descriptor.tail_frames = initial
                .apply(&mut probe, &descriptor, context.tuning, None)
                .map_err(|_| DeviceContractError::MalformedState)?;
            if R != 0 {
                with_resource_views(context.resources, |views| {
                    if views.len() != bindings.len || views.len() > R {
                        return Err(AbiStatus::InvalidArg);
                    }
                    for (dst, view) in bindings.entries.iter_mut().zip(views) {
                        *dst = view.meta;
                    }
                    probe.prepare_resources(views)
                })
                .map_err(|_| DeviceContractError::AssetResourcesUnavailable)?;
                if descriptor.capabilities & CAP_RESOURCE_TAIL != 0 {
                    descriptor.tail_frames = probe
                        .prepare_instrument(&[], descriptor.reported_latency_frames)
                        .map_err(|_| DeviceContractError::MalformedState)?;
                }
            }
            if descriptor.capabilities & CAP_VOICE_IDENTITIES != 0 {
                let status = probe
                    .voice_status()
                    .map_err(|_| DeviceContractError::InvalidDescriptor)?;
                if status.count != 0 {
                    return Err(DeviceContractError::InvalidDescriptor);
                }
                voices = VoiceLimits {
                    event_limit: probe
                        .event_limit()
                        .map_err(|_| DeviceContractError::InvalidDescriptor)?,
                    capacity: status.capacity as usize,
                    steals_releasing: status.steals_releasing != 0,
                };
            }
        }
        let mut live: Vec<_> = self
            .shared
            .parameters
            .iter()
            .copied()
            .zip(params)
            .filter(|(desc, _)| !self.shared.setup.contains(&desc.id))
            .collect();
        live.sort_unstable_by_key(|(desc, _)| desc.id);
        let mut base_values = [0.; N];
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
        // Resolve grants once on control. Both twins use the same live slots,
        // without decoding package state or consulting a registry on render.
        let controls = self
            .controls
            .filter(|_| descriptor.capabilities & CAP_PARAMETER_EVENTS != 0)
            .map(|model| self.editor_state(state).map(|view| (model, view)))
            .transpose()?;
        let mut modulation = [None; N];
        let param_count = live.len();
        for (i, (desc, (_, value))) in live.into_iter().enumerate() {
            modulation[i] = if let Some((model, view)) = &controls {
                model
                    .parameter_semantics_for_state(view, desc.id)?
                    .filter(|s| s.modulation == ParameterModulation::SampleRate)
            } else {
                self.static_grant(desc.id)
            };
            param_descriptors[i] = desc;
            base_values[i] = value;
        }
        Ok(Box::new(PreparedInstalledInstrument {
            voices,
            module: self.shared.module.clone(),
            descriptor,
            sample_rate: context.sample_rate,
            initial,
            parameters: param_descriptors,
            modulation,
            param_count,
            base_values,
            tuning: *context.tuning,
            bindings,
        }))
    }
}

struct PreparedInstalledInstrument<const N: usize, const R: usize> {
    module: PackageModule,
    descriptor: AbiDescriptor,
    sample_rate: u32,
    initial: InitialState,
    voices: VoiceLimits,
    parameters: [ParameterDescriptor; N],
    modulation: [Option<ParameterSemantics>; N],
    param_count: usize,
    base_values: [f32; N],
    tuning: hex_lattice::TuningTable,
    bindings: Bindings<R>,
}

impl<const N: usize, const R: usize> PreparedNativeInstrument
    for PreparedInstalledInstrument<N, R>
{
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
        Ok(Some(self.factory(None)))
    }

    fn prepare_mutable_note_pressure(
        &self,
        source: hex_lattice_contract::ModulationSourceId,
        route: Option<hex_lattice::PreparedPressureRoute>,
    ) -> Result<Box<dyn PreparedMutableInstrumentRuntime>, DeviceContractError> {
        if self.descriptor.capabilities & CAP_INSTRUMENT_PRESSURE == 0 {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        let mut request = AbiPressureRoute {
            source: source.value(),
            ..Default::default()
        };
        if let Some(route) = route {
            let slot = self.parameters[..self.param_count]
                .iter()
                .position(|d| *d == route.descriptor())
                .filter(|&i| self.modulation[i] == Some(route.semantics()))
                .ok_or(DeviceContractError::UnsupportedProcessingClass)?;
            request.parameter = self.parameters[slot].id.value();
            (request.amount, request.range) = route.amount_and_range();
        }
        Ok(self.factory(Some(request)))
    }
}

impl<const N: usize, const R: usize> PreparedInstalledInstrument<N, R> {
    fn factory(
        &self,
        pressure: Option<AbiPressureRoute>,
    ) -> Box<PreparedInstalledInstrumentFactory<N, R>> {
        Box::new(PreparedInstalledInstrumentFactory {
            pressure,
            module: self.module.clone(),
            descriptor: self.descriptor,
            sample_rate: self.sample_rate,
            initial: self.initial,
            voices: self.voices,
            parameters: self.parameters,
            modulation: self.modulation,
            param_count: self.param_count,
            base_values: self.base_values,
            tuning: self.tuning,
            bindings: self.bindings,
        })
    }
}

/// Inline-only immutable factory for installed instrument packages (`#3002`).
/// Owns zero variable heap buffers; holds only its `PackageModule` generation
/// lease and fixed-size state/parameter metadata.
struct PreparedInstalledInstrumentFactory<const N: usize, const R: usize> {
    pressure: Option<AbiPressureRoute>,
    module: PackageModule,
    descriptor: AbiDescriptor,
    sample_rate: u32,
    initial: InitialState,
    voices: VoiceLimits,
    parameters: [ParameterDescriptor; N],
    modulation: [Option<ParameterSemantics>; N],
    param_count: usize,
    base_values: [f32; N],
    tuning: hex_lattice::TuningTable,
    bindings: Bindings<R>,
}

impl<const N: usize, const R: usize> PreparedMutableInstrumentRuntime
    for PreparedInstalledInstrumentFactory<N, R>
{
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

    fn parameter_modulation_semantics(&self, parameter: ParameterId) -> Option<ParameterSemantics> {
        let index = self
            .parameter_automation_descriptors()
            .binary_search_by_key(&parameter, |desc| desc.id)
            .ok()?;
        self.modulation[index]
    }

    fn supports_note_pressure(&self) -> bool {
        self.pressure.is_some() || (self.descriptor.capabilities & CAP_NOTE_EXPRESSION) != 0
    }

    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.descriptor.reported_latency_frames)
    }

    fn runtime_version(&self) -> u32 {
        self.descriptor.abi_version
    }

    fn declared_twin_bytes(&self) -> usize {
        InstalledInstrumentRuntime::<N, R>::storage_bytes(
            self.descriptor.capabilities,
            self.voices.event_limit,
        )
    }

    fn max_events_per_block(&self) -> usize {
        self.voices.event_limit
    }

    fn supports_occurrence_gain(&self) -> bool {
        self.descriptor.capabilities & hex_lattice_contract::package_abi::CAP_OCCURRENCE_GAINS != 0
    }

    fn supports_active_occurrence_ids(&self) -> bool {
        self.descriptor.capabilities & CAP_VOICE_IDENTITIES != 0
    }

    fn max_active_occurrences(&self) -> usize {
        self.voices.capacity
    }

    fn steals_releasing_voices(&self) -> bool {
        self.voices.steals_releasing
    }

    fn max_release_tail_frames(&self) -> u64 {
        u64::from(self.descriptor.tail_frames)
    }

    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        self.runtime(
            self.create_instance(&hex_lattice::EMPTY_DEVICE_RESOURCES)
                .ok(),
        )
    }

    fn create_runtime_with_resources(
        &self,
        resources: &dyn DeviceResources,
    ) -> Result<Box<dyn MutableInstrumentRuntime>, NativeInstrumentRuntimeError> {
        Ok(self.runtime(Some(self.create_instance(resources)?)))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl<const N: usize, const R: usize> PreparedInstalledInstrumentFactory<N, R> {
    fn create_instance(
        &self,
        resources: &dyn DeviceResources,
    ) -> Result<PackageInstance, NativeInstrumentRuntimeError> {
        if !self.bindings.matches(resources) {
            return Err(NativeInstrumentRuntimeError::ResourceUnavailable);
        }
        let mut instance = self
            .module
            .create_instance(self.sample_rate)
            .map_err(|_| NativeInstrumentRuntimeError::RuntimeBudgetExceeded)?;
        let mut tail = self
            .initial
            .apply(
                &mut instance,
                &self.descriptor,
                &self.tuning,
                self.pressure.as_ref(),
            )
            .map_err(|_| NativeInstrumentRuntimeError::InvalidEventBatch)?;
        if R != 0 {
            with_resource_views(resources, |views| instance.prepare_resources(views))
                .map_err(|_| NativeInstrumentRuntimeError::ResourceUnavailable)?;
            if self.descriptor.capabilities & CAP_RESOURCE_TAIL != 0 {
                tail = instance
                    .prepare_instrument(&[], self.descriptor.reported_latency_frames)
                    .map_err(|_| NativeInstrumentRuntimeError::RuntimeBudgetExceeded)?;
            }
        }
        if tail != self.descriptor.tail_frames {
            return Err(NativeInstrumentRuntimeError::RuntimeBudgetExceeded);
        }
        Ok(instance)
    }

    // Runtime construction is on control. Older modules expect note-on
    // offsets relative to equal temperament, with no callback logarithms.
    fn note_detune_cents(&self) -> [f32; 128] {
        if self.descriptor.capabilities & CAP_INSTRUMENT_TUNING != 0 || self.tuning.is_neutral() {
            return [0.; 128];
        }
        std::array::from_fn(|pitch| {
            let standard_hz = 440.0 * 2.0_f64.powf((pitch as f64 - 69.0) / 12.0);
            let cents = (1200.0 * (self.tuning.frequencies()[pitch] / standard_hz).log2()) as f32;
            if cents.abs() < 1e-4 { 0.0 } else { cents }
        })
    }

    fn runtime(&self, instance: Option<PackageInstance>) -> Box<dyn MutableInstrumentRuntime> {
        let faulted = instance.is_none();
        Box::new(InstalledInstrumentRuntime::new(
            runtime::InstrumentRuntimeInit {
                instance,
                faulted,
                capabilities: self.descriptor.capabilities,
                pressure_enabled: self.pressure.is_some(),
                event_limit: self.voices.event_limit,
                voice_limit: self.voices.capacity,
                max_release_tail_frames: u64::from(self.descriptor.tail_frames),
                bindings: self.bindings,
                param_count: self.param_count,
                param_descriptors: self.parameters,
                modulation: self.modulation,
                base_values: self.base_values,
                note_detune_cents: self.note_detune_cents(),
            },
        ))
    }
}
