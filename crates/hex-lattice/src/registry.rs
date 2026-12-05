//! Validated immutable native device registry for lookup, state validation and preparation.
use crate::{
    DevicePreparationContext, NativeDeviceDefinition, PreparedNativeDevice,
    PreparedNativeProcessor, PreparedRuntimeDevice, ProcessorInstanceIdentity, StereoMatrix,
    parameter_automation,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, MAX_NATIVE_DEVICE_TYPES, NativeDeviceMetadata,
    NativeDeviceState,
};

/// Registry-validated canonical instance state bound to the registry borrow
/// that validated it. Carries no PCM or resource ownership; callers still pass
/// the exact [`DevicePreparationContext`] when preparing the runtime device.
pub struct PreparedInstanceState<'a> {
    identity: ProcessorInstanceIdentity,
    state: NativeDeviceState,
    definition: &'a dyn NativeDeviceDefinition,
}

impl<'a> PreparedInstanceState<'a> {
    pub fn identity(&self) -> ProcessorInstanceIdentity {
        self.identity
    }

    pub fn state(&self) -> &NativeDeviceState {
        &self.state
    }

    pub fn into_state(self) -> NativeDeviceState {
        self.state
    }

    pub fn definition(&self) -> &'a dyn NativeDeviceDefinition {
        self.definition
    }
}

/// Borrowed immutable device registry. Duplicate type IDs are rejected at
/// construction so resolution remains a bounded linear scan over built-ins.
#[derive(Clone, Copy)]
pub struct NativeDeviceRegistry<'a> {
    definitions: &'a [&'a dyn NativeDeviceDefinition],
}
impl<'a> NativeDeviceRegistry<'a> {
    pub fn new(
        definitions: &'a [&'a dyn NativeDeviceDefinition],
    ) -> Result<Self, DeviceContractError> {
        if definitions.len() > MAX_NATIVE_DEVICE_TYPES {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        for (index, definition) in definitions.iter().enumerate() {
            NativeDeviceMetadata::type_id(*definition).validate()?;
            if definition.display_name().is_some_and(|name| {
                name.is_empty()
                    || name.len() > 128
                    || name.trim() != name
                    || name
                        .chars()
                        .any(|character| character.is_control() || character.is_uppercase())
            }) {
                return Err(DeviceContractError::InvalidDescriptor);
            }
            if definition.state_version() == 0 {
                return Err(DeviceContractError::InvalidStateVersion);
            }
            if definitions[..index].iter().any(|prior| {
                NativeDeviceMetadata::type_id(*prior) == NativeDeviceMetadata::type_id(*definition)
            }) {
                return Err(DeviceContractError::DuplicateDeviceType);
            }
            hex_lattice_contract::validate_parameter_descriptors(definition.descriptors())?;
        }
        Ok(Self { definitions })
    }
    pub fn definition(&self, type_id: DeviceTypeId) -> Option<&'a dyn NativeDeviceDefinition> {
        self.definitions
            .iter()
            .copied()
            .find(|definition| NativeDeviceMetadata::type_id(*definition) == type_id)
    }
    pub fn definitions(&self) -> &'a [&'a dyn NativeDeviceDefinition] {
        self.definitions
    }
    pub fn default_state(
        &self,
        type_id: DeviceTypeId,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let definition = self
            .definition(type_id)
            .ok_or(DeviceContractError::WrongDeviceType)?;
        let state = definition.default_state()?;
        self.validate_current(
            definition,
            definition
                .migrate_state(&state)?
                .with_host_metadata_from(&state)?,
        )
    }
    pub fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let definition = self
            .definition(state.type_id())
            .ok_or(DeviceContractError::WrongDeviceType)?;
        self.validate_current(
            definition,
            definition
                .migrate_state(state)?
                .with_host_metadata_from(state)?,
        )
    }
    /// Read an exact hosted effect route from the selected runtime definition.
    pub fn retained_foreign_effect_identity(
        &self,
        identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<ProcessorInstanceIdentity, DeviceContractError> {
        context.validate_for(state)?;
        self.definition(state.type_id())
            .ok_or(DeviceContractError::WrongDeviceType)?
            .retained_foreign_effect_identity(identity, state, context)
    }

    /// Validate instance-bound runtime state without changing canonical state.
    pub fn prepare_instance_state(
        &self,
        identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        Ok(self
            .prepare_instance_state_for_runtime(identity, state, context)?
            .state)
    }

    /// Validate instance-bound runtime state once and return a sealed token
    /// that can be passed directly to [`Self::prepare_runtime_from_prepared`]
    /// without repeating state migration, re-encoding, or descriptor checks.
    pub fn prepare_instance_state_for_runtime(
        &self,
        identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<PreparedInstanceState<'a>, DeviceContractError> {
        state.require_asset_free_processing()?;
        context.validate_for(state)?;
        let definition = self
            .definition(state.type_id())
            .ok_or(DeviceContractError::WrongDeviceType)?;
        let state = self.validate_current(
            definition,
            definition
                .prepare_instance_state(identity, state, context)?
                .with_host_metadata_from(state)?,
        )?;
        Ok(PreparedInstanceState {
            identity,
            state,
            definition,
        })
    }
    pub fn patch_parameters(
        &self,
        state: &NativeDeviceState,
        snapshot: &hex_lattice_contract::DeviceParameterSnapshot,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let definition = self
            .definition(state.type_id())
            .ok_or(DeviceContractError::WrongDeviceType)?;
        let current = self.validate_current(
            definition,
            definition
                .migrate_state(state)?
                .with_host_metadata_from(state)?,
        )?;
        hex_lattice_contract::validate_parameter_snapshot_for_write(
            definition, &current, snapshot,
        )?;
        let patched = definition.patch_parameters(&current, snapshot)?;
        self.validate_current(
            definition,
            definition
                .migrate_state(&patched)?
                .with_host_metadata_from(state)?,
        )
    }

    pub fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: hex_lattice_contract::ParameterId,
        value: hex_lattice_contract::ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let definition = self
            .definition(state.type_id())
            .ok_or(DeviceContractError::WrongDeviceType)?;
        let current = self.validate_current(
            definition,
            definition
                .migrate_state(state)?
                .with_host_metadata_from(state)?,
        )?;
        hex_lattice_contract::validate_parameter_write(definition, &current, parameter, value)?;
        let patched = definition.patch_parameter(&current, parameter, value)?;
        self.validate_current(
            definition,
            definition
                .migrate_state(&patched)?
                .with_host_metadata_from(state)?,
        )
    }
    pub fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        state.require_asset_free_processing()?;
        let definition = self
            .definition(state.type_id())
            .ok_or(DeviceContractError::WrongDeviceType)?;
        let current = self.validate_current(
            definition,
            definition
                .migrate_state(state)?
                .with_host_metadata_from(state)?,
        )?;
        definition.prepare_matrix(&current)
    }
    pub fn prepare_processor(
        &self,
        state: &NativeDeviceState,
        context: &crate::DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn PreparedNativeProcessor>>, DeviceContractError> {
        state.require_asset_free_processing()?;
        context.validate_for(state)?;
        let definition = self
            .definition(state.type_id())
            .ok_or(DeviceContractError::WrongDeviceType)?;
        let current = self.validate_current(
            definition,
            definition
                .migrate_state(state)?
                .with_host_metadata_from(state)?,
        )?;
        definition.prepare_processor(&current, context)
    }
    pub fn prepare_device(
        &self,
        state: &NativeDeviceState,
        context: &crate::DevicePreparationContext<'_>,
    ) -> Result<PreparedNativeDevice, DeviceContractError> {
        state.require_asset_free_processing()?;
        context.validate_for(state)?;
        let definition = self
            .definition(state.type_id())
            .ok_or(DeviceContractError::WrongDeviceType)?;
        let current = self.validate_current(
            definition,
            definition
                .migrate_state(state)?
                .with_host_metadata_from(state)?,
        )?;
        Ok(PreparedNativeDevice {
            matrix: definition.prepare_effect_matrix(&current)?,
            processor: definition.prepare_processor(&current, context)?,
        })
    }
    pub fn prepare_runtime_device(
        &self,
        state: &NativeDeviceState,
        context: &crate::DevicePreparationContext<'_>,
    ) -> Result<PreparedRuntimeDevice, DeviceContractError> {
        self.prepare_runtime_device_for(None, state, context)
    }
    /// Prepare an actual canonical instance; codec and resource validation are
    /// identical to class-only preparation. Instance-bound factories can
    /// select their exact control-prepared facts without a type/state cache.
    pub fn prepare_runtime_instance(
        &self,
        identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &crate::DevicePreparationContext<'_>,
    ) -> Result<PreparedRuntimeDevice, DeviceContractError> {
        self.prepare_runtime_device_for(Some(identity), state, context)
    }
    pub fn prepare_runtime_instance_with_automation(
        &self,
        identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        parameters: &[hex_lattice_contract::ParameterId],
    ) -> Result<PreparedRuntimeDevice, DeviceContractError> {
        if parameters.is_empty() {
            return self.prepare_runtime_instance(identity, state, context);
        }
        if parameters.len() > parameter_automation::MAX_AUTOMATION_LANES
            || parameters.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        state.require_asset_free_processing()?;
        context.validate_for(state)?;
        let definition = self
            .definition(state.type_id())
            .ok_or(DeviceContractError::WrongDeviceType)?;
        let current = self.validate_current(
            definition,
            definition
                .migrate_state(state)?
                .with_host_metadata_from(state)?,
        )?;
        for &parameter in parameters {
            parameter.validate()?;
            if !definition.supports_parameter_automation(&current, parameter)?
                || !hex_lattice_contract::validated_parameter_semantics(
                    definition, &current, parameter,
                )?
                .is_some_and(|semantics| {
                    semantics.access == hex_lattice_contract::ParameterAccess::ReadWrite
                        && semantics.automation
                            == hex_lattice_contract::ParameterAutomation::DeviceArrangementEnvelope
                })
            {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
        }
        let result = definition
            .prepare_automated_runtime_instance(identity, &current, context, parameters)?;
        if !result.matrix.is_identity()
            || result.processor.as_ref().is_none_or(|factory| {
                parameters
                    .iter()
                    .any(|id| !factory.supports_parameter_automation(*id))
            })
        {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        Ok(result)
    }

    /// Prepare a runtime device directly from a registry-validated
    /// [`PreparedInstanceState`], avoiding duplicate state migration,
    /// re-encoding, and descriptor validation.
    pub fn prepare_runtime_from_prepared(
        &self,
        prepared: &PreparedInstanceState<'a>,
        context: &DevicePreparationContext<'_>,
        parameters: &[hex_lattice_contract::ParameterId],
    ) -> Result<PreparedRuntimeDevice, DeviceContractError> {
        let registered = self
            .definition(prepared.state.type_id())
            .ok_or(DeviceContractError::WrongDeviceType)?;
        if !std::ptr::eq(
            registered as *const dyn NativeDeviceDefinition as *const (),
            prepared.definition as *const dyn NativeDeviceDefinition as *const (),
        ) {
            return Err(DeviceContractError::WrongDeviceType);
        }
        context.validate_for(&prepared.state)?;
        let definition = prepared.definition;
        let current = &prepared.state;
        if parameters.is_empty() {
            return Ok(PreparedRuntimeDevice {
                matrix: definition.prepare_effect_matrix(current)?,
                processor: definition.prepare_instance_runtime_factory(
                    prepared.identity,
                    current,
                    context,
                )?,
            });
        }
        if parameters.len() > parameter_automation::MAX_AUTOMATION_LANES
            || parameters.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        for &parameter in parameters {
            parameter.validate()?;
            if !definition.supports_parameter_automation(current, parameter)?
                || !hex_lattice_contract::validated_parameter_semantics(
                    definition, current, parameter,
                )?
                .is_some_and(|semantics| {
                    semantics.access == hex_lattice_contract::ParameterAccess::ReadWrite
                        && semantics.automation
                            == hex_lattice_contract::ParameterAutomation::DeviceArrangementEnvelope
                })
            {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
        }
        let result = definition.prepare_automated_runtime_instance(
            prepared.identity,
            current,
            context,
            parameters,
        )?;
        if !result.matrix.is_identity()
            || result.processor.as_ref().is_none_or(|factory| {
                parameters
                    .iter()
                    .any(|id| !factory.supports_parameter_automation(*id))
            })
        {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        Ok(result)
    }
    fn prepare_runtime_device_for(
        &self,
        identity: Option<ProcessorInstanceIdentity>,
        state: &NativeDeviceState,
        context: &crate::DevicePreparationContext<'_>,
    ) -> Result<PreparedRuntimeDevice, DeviceContractError> {
        state.require_asset_free_processing()?;
        context.validate_for(state)?;
        let definition = self
            .definition(state.type_id())
            .ok_or(DeviceContractError::WrongDeviceType)?;
        let current = match identity {
            Some(identity) => self.prepare_instance_state(identity, state, context)?,
            None => self.migrate_state(state)?,
        };
        Ok(PreparedRuntimeDevice {
            matrix: definition.prepare_effect_matrix(&current)?,
            processor: match identity {
                Some(identity) => {
                    definition.prepare_instance_runtime_factory(identity, &current, context)?
                }
                None => definition.prepare_runtime_factory(&current, context)?,
            },
        })
    }
    fn validate_current(
        &self,
        definition: &'a dyn NativeDeviceDefinition,
        state: NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        state.type_id().validate()?;
        if state.type_id() != definition.type_id() {
            return Err(DeviceContractError::WrongDeviceType);
        }
        if state.state_version() != definition.state_version() {
            return Err(DeviceContractError::UnsupportedStateVersion);
        }
        // Validate the complete state-owned descriptor set once at this
        // boundary. Parameter values are checked when read, patched, or
        // presented; eagerly reading every value here would repeatedly decode
        // large device states (for example, once per Operator control).
        if let Some(static_descriptors) = definition.static_descriptors_for_state(&state)? {
            if !static_descriptors.is_empty()
                && !std::ptr::eq(static_descriptors, definition.descriptors())
            {
                hex_lattice_contract::validate_parameter_descriptors(static_descriptors)?;
            }
            return Ok(state);
        }
        hex_lattice_contract::validated_state_descriptors(definition, &state)?;
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_registry_rejects_unknown_device_lookup() {
        let registry = NativeDeviceRegistry::new(&[]).unwrap();
        let unknown = DeviceTypeId::new("hex.test.unknown").unwrap();
        assert!(registry.definition(unknown).is_none());
        assert!(registry.definitions().is_empty());
    }

    #[test]
    fn registry_static_descriptor_hook_reuses_registered_descriptors_and_rejects_malformed() {
        use hex_lattice_contract::{
            NativeDeviceMetadata, ParameterDescriptor, ParameterId, ParameterKind,
            ParameterPresentation, ParameterValue,
        };
        const VALID: &[ParameterDescriptor] = &[ParameterDescriptor {
            id: ParameterId::from_static(1),
            label: hex_lattice_contract::ParameterLabel::from_static("gain"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.5),
            presentation: ParameterPresentation::Linear,
        }];
        const INVALID_OTHER: &[ParameterDescriptor] = &[ParameterDescriptor {
            id: ParameterId::from_static(1),
            label: hex_lattice_contract::ParameterLabel::from_static("BadLabel"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        }];
        struct HookDevice;
        impl NativeDeviceMetadata for HookDevice {
            fn type_id(&self) -> DeviceTypeId {
                DeviceTypeId::from_static("hex.test.registry-static-hook")
            }
            fn state_version(&self) -> u32 {
                1
            }
            fn descriptors(&self) -> &'static [ParameterDescriptor] {
                VALID
            }
            fn static_descriptors_for_state(
                &self,
                state: &NativeDeviceState,
            ) -> Result<Option<&'static [ParameterDescriptor]>, DeviceContractError> {
                match state.payload() {
                    [0] => Ok(Some(self.descriptors())),
                    [1] => Ok(Some(&[])),
                    [2] => Ok(Some(INVALID_OTHER)),
                    [3] => Err(DeviceContractError::MalformedState),
                    _ => Ok(None),
                }
            }
            fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
                NativeDeviceState::new(self.type_id(), 1, vec![0])
            }
            fn migrate_state(
                &self,
                state: &NativeDeviceState,
            ) -> Result<NativeDeviceState, DeviceContractError> {
                Ok(state.clone())
            }
            fn read_parameter(
                &self,
                _: &NativeDeviceState,
                _: ParameterId,
            ) -> Result<ParameterValue, DeviceContractError> {
                Ok(ParameterValue::Float(0.5))
            }
            fn patch_parameter(
                &self,
                state: &NativeDeviceState,
                _: ParameterId,
                _: ParameterValue,
            ) -> Result<NativeDeviceState, DeviceContractError> {
                Ok(state.clone())
            }
        }
        impl NativeDeviceDefinition for HookDevice {
            fn prepare_matrix(
                &self,
                _: &NativeDeviceState,
            ) -> Result<StereoMatrix, DeviceContractError> {
                Ok(StereoMatrix::identity())
            }
        }
        static DEF: HookDevice = HookDevice;
        let defs: [&dyn NativeDeviceDefinition; 1] = [&DEF];
        let registry = NativeDeviceRegistry::new(&defs).unwrap();
        let tid = DEF.type_id();
        assert!(
            registry
                .migrate_state(&NativeDeviceState::new(tid, 1, vec![0]).unwrap())
                .is_ok()
        );
        assert!(
            registry
                .migrate_state(&NativeDeviceState::new(tid, 1, vec![1]).unwrap())
                .is_ok()
        );
        assert_eq!(
            registry.migrate_state(&NativeDeviceState::new(tid, 1, vec![2]).unwrap()),
            Err(DeviceContractError::InvalidDescriptor)
        );
        assert_eq!(
            registry.migrate_state(&NativeDeviceState::new(tid, 1, vec![3]).unwrap()),
            Err(DeviceContractError::MalformedState)
        );
    }

    #[test]
    fn prepared_instance_state_prepares_once_and_refuses_foreign_registry_or_bad_params() {
        use hex_lattice_contract::{
            NativeDeviceMetadata, ParameterDescriptor, ParameterId, ParameterKind,
            ParameterPresentation, ParameterValue,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        const DESCRIPTORS: &[ParameterDescriptor] = &[ParameterDescriptor {
            id: ParameterId::from_static(1),
            label: hex_lattice_contract::ParameterLabel::from_static("gain"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.5),
            presentation: ParameterPresentation::Linear,
        }];
        struct CountingDevice(AtomicUsize);
        impl NativeDeviceMetadata for CountingDevice {
            fn type_id(&self) -> DeviceTypeId {
                DeviceTypeId::from_static("hex.test.counting-prepare-once")
            }
            fn state_version(&self) -> u32 {
                1
            }
            fn descriptors(&self) -> &'static [ParameterDescriptor] {
                DESCRIPTORS
            }
            fn static_descriptors_for_state(
                &self,
                _: &NativeDeviceState,
            ) -> Result<Option<&'static [ParameterDescriptor]>, DeviceContractError> {
                Ok(Some(DESCRIPTORS))
            }
            fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
                NativeDeviceState::new(self.type_id(), 1, vec![0])
            }
            fn migrate_state(
                &self,
                state: &NativeDeviceState,
            ) -> Result<NativeDeviceState, DeviceContractError> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Ok(state.clone())
            }
            fn read_parameter(
                &self,
                _: &NativeDeviceState,
                _: ParameterId,
            ) -> Result<ParameterValue, DeviceContractError> {
                Ok(ParameterValue::Float(0.5))
            }
            fn patch_parameter(
                &self,
                state: &NativeDeviceState,
                _: ParameterId,
                _: ParameterValue,
            ) -> Result<NativeDeviceState, DeviceContractError> {
                Ok(state.clone())
            }
        }
        impl NativeDeviceDefinition for CountingDevice {
            fn prepare_matrix(
                &self,
                _: &NativeDeviceState,
            ) -> Result<StereoMatrix, DeviceContractError> {
                Ok(StereoMatrix::identity())
            }
        }

        let dev_a = CountingDevice(AtomicUsize::new(0));
        let dev_b = CountingDevice(AtomicUsize::new(0));
        let defs_a: [&dyn NativeDeviceDefinition; 1] = [&dev_a];
        let defs_b: [&dyn NativeDeviceDefinition; 1] = [&dev_b];
        let reg_a = NativeDeviceRegistry::new(&defs_a).unwrap();
        let reg_b = NativeDeviceRegistry::new(&defs_b).unwrap();
        let identity = ProcessorInstanceIdentity::new(crate::ProcessorChainOwner::Main, 7).unwrap();
        let state = NativeDeviceState::new(dev_a.type_id(), 1, vec![0]).unwrap();
        let context = DevicePreparationContext {
            sample_rate: 48_000,
            resources: &crate::EMPTY_DEVICE_RESOURCES,
            tuning: crate::TuningTable::neutral(),
        };

        let prepared = reg_a
            .prepare_instance_state_for_runtime(identity, &state, &context)
            .unwrap();
        assert_eq!(dev_a.0.load(Ordering::Relaxed), 1);
        assert_eq!(prepared.identity(), identity);
        assert_eq!(prepared.state(), &state);

        // Runtime creation from the sealed token must not invoke prepare_instance_state/migrate_state again.
        let runtime = reg_a
            .prepare_runtime_from_prepared(&prepared, &context, &[])
            .unwrap();
        assert!(runtime.matrix.is_identity());
        assert_eq!(dev_a.0.load(Ordering::Relaxed), 1);

        // Cross-registry use must be refused.
        assert_eq!(
            reg_b
                .prepare_runtime_from_prepared(&prepared, &context, &[])
                .err(),
            Some(DeviceContractError::WrongDeviceType)
        );

        // Unsorted / duplicate or unsupported parameter lists must be rejected identically.
        let p1 = ParameterId::from_static(1);
        assert_eq!(
            reg_a
                .prepare_runtime_from_prepared(&prepared, &context, &[p1, p1])
                .err(),
            Some(DeviceContractError::InvalidDescriptor)
        );
        assert_eq!(
            reg_a
                .prepare_runtime_from_prepared(&prepared, &context, &[p1])
                .err(),
            Some(DeviceContractError::UnsupportedProcessingClass)
        );
        assert_eq!(dev_a.0.load(Ordering::Relaxed), 1);
    }
}
