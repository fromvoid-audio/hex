//! Test-support synthetic VST3 host fixtures on `AudioCandidateEffects` for boundary tests.

use super::AudioCandidateEffects;

impl<'a, 'definitions> AudioCandidateEffects<'a, 'definitions> {
    /// Test-only helper that exposes one synthetic VST3 effect binding with a
    /// single automated parameter revision for `hex-session` boundary tests.
    pub fn with_test_foreign_effect_program<T>(
        owner: hex_lattice::ProcessorChainOwner,
        device_id: u64,
        binding: hex_lattice_contract::ForeignProcessorBinding,
        revision: std::num::NonZeroU64,
        parameter_id: u32,
        prepare: impl FnOnce(&AudioCandidateEffects<'_, '_>) -> Result<T, crate::Invalid>,
    ) -> Result<T, crate::Invalid> {
        use hex_lattice::{
            DevicePreparationContext, NativeDeviceDefinition, PreparedProcessorFactory,
            ProcessorInstanceIdentity, StereoMatrix, foreign::ForeignAutomationSource,
            foreign::ForeignParameterCapability, foreign::PreparedForeignProcessor,
        };
        use hex_lattice_contract::{
            DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
            ParameterDescriptor, ParameterId, ParameterValue, VST3_DEVICE_TYPE_ID,
        };

        struct Fixture {
            identity: ProcessorInstanceIdentity,
            binding: hex_lattice_contract::ForeignProcessorBinding,
            revision: std::num::NonZeroU64,
            params: [ForeignParameterCapability; 1],
        }
        impl NativeDeviceMetadata for Fixture {
            fn type_id(&self) -> DeviceTypeId {
                VST3_DEVICE_TYPE_ID
            }
            fn state_version(&self) -> u32 {
                1
            }
            fn descriptors(&self) -> &'static [ParameterDescriptor] {
                &[]
            }
            fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
                NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![1])
            }
            fn migrate_state(
                &self,
                state: &NativeDeviceState,
            ) -> Result<NativeDeviceState, DeviceContractError> {
                if state.type_id() == VST3_DEVICE_TYPE_ID && !state.payload().is_empty() {
                    Ok(state.clone())
                } else {
                    Err(DeviceContractError::MalformedState)
                }
            }
            fn read_parameter(
                &self,
                _state: &NativeDeviceState,
                _id: ParameterId,
            ) -> Result<ParameterValue, DeviceContractError> {
                Err(DeviceContractError::UnknownParameter)
            }
            fn patch_parameter(
                &self,
                _state: &NativeDeviceState,
                _id: ParameterId,
                _value: ParameterValue,
            ) -> Result<NativeDeviceState, DeviceContractError> {
                Err(DeviceContractError::UnknownParameter)
            }
        }
        impl NativeDeviceDefinition for Fixture {
            fn prepare_matrix(
                &self,
                _state: &NativeDeviceState,
            ) -> Result<StereoMatrix, DeviceContractError> {
                Ok(StereoMatrix::identity())
            }
            fn prepare_instance_runtime_factory(
                &self,
                identity: ProcessorInstanceIdentity,
                _state: &NativeDeviceState,
                _context: &DevicePreparationContext<'_>,
            ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
                if identity != self.identity {
                    return Ok(None);
                }
                let foreign =
                    PreparedForeignProcessor::new(16, 0, 16)?.with_binding(self.binding)?;
                Ok(Some(PreparedProcessorFactory::Foreign(foreign)))
            }
            fn foreign_automation_source(
                &self,
                identity: ProcessorInstanceIdentity,
                _state: &NativeDeviceState,
                context: &DevicePreparationContext<'_>,
            ) -> Result<Option<ForeignAutomationSource<'_>>, DeviceContractError> {
                if identity != self.identity {
                    return Ok(None);
                }
                Ok(Some(ForeignAutomationSource {
                    binding: self.binding,
                    revision: self.revision,
                    class: [0x42; 16],
                    sample_rate: context.sample_rate,
                    quantum_frames: 16,
                    dense_parameters: &[],
                    unpersisted_parameters: &[],
                    parameters: &self.params,
                }))
            }
        }

        let fixture = Fixture {
            identity: ProcessorInstanceIdentity::new(owner, device_id)
                .map_err(|_| crate::Invalid("invalid processor instance identity"))?,
            binding,
            revision,
            params: [ForeignParameterCapability {
                id: parameter_id,
                steps: 0,
                normalized_base_bits: 0.5_f64.to_bits(),
            }],
        };
        Self::with_host_definitions(&[&fixture], prepare)
    }

    /// Test-only helper that exposes multiple synthetic VST3/CLAP instrument and
    /// effect bindings (each with one automated parameter revision) for
    /// `hex-session` boundary tests.
    pub fn with_test_foreign_devices<T>(
        devices: &[(
            hex_lattice::ProcessorChainOwner,
            u64,
            bool,
            hex_lattice_contract::DeviceTypeId,
            hex_lattice_contract::ForeignProcessorBinding,
        )],
        revision: std::num::NonZeroU64,
        parameter_id: u32,
        prepare: impl FnOnce(&AudioCandidateEffects<'_, '_>) -> Result<T, crate::Invalid>,
    ) -> Result<T, crate::Invalid> {
        use hex_lattice::{
            DevicePreparationContext, NativeDeviceDefinition, PreparedProcessorFactory,
            ProcessorInstanceIdentity, StereoMatrix, foreign::ForeignAutomationSource,
            foreign::ForeignParameterCapability, foreign::PreparedForeignProcessor,
        };
        use hex_lattice_contract::{
            DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
            ParameterDescriptor, ParameterId, ParameterValue, VST3_DEVICE_TYPE_ID,
        };

        struct Entry {
            identity: ProcessorInstanceIdentity,
            is_instrument: bool,
            binding: hex_lattice_contract::ForeignProcessorBinding,
        }
        struct Fixture {
            format: DeviceTypeId,
            entries: Vec<Entry>,
            revision: std::num::NonZeroU64,
            params: [ForeignParameterCapability; 1],
        }
        impl NativeDeviceMetadata for Fixture {
            fn type_id(&self) -> DeviceTypeId {
                self.format
            }
            fn state_version(&self) -> u32 {
                1
            }
            fn descriptors(&self) -> &'static [ParameterDescriptor] {
                &[]
            }
            fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
                NativeDeviceState::new(self.format, 1, vec![1])
            }
            fn migrate_state(
                &self,
                state: &NativeDeviceState,
            ) -> Result<NativeDeviceState, DeviceContractError> {
                if state.type_id() == self.format && !state.payload().is_empty() {
                    Ok(state.clone())
                } else {
                    Err(DeviceContractError::MalformedState)
                }
            }
            fn read_parameter(
                &self,
                _state: &NativeDeviceState,
                _id: ParameterId,
            ) -> Result<ParameterValue, DeviceContractError> {
                Err(DeviceContractError::UnknownParameter)
            }
            fn patch_parameter(
                &self,
                _state: &NativeDeviceState,
                _id: ParameterId,
                _value: ParameterValue,
            ) -> Result<NativeDeviceState, DeviceContractError> {
                Err(DeviceContractError::UnknownParameter)
            }
        }
        impl NativeDeviceDefinition for Fixture {
            fn prepare_matrix(
                &self,
                _state: &NativeDeviceState,
            ) -> Result<StereoMatrix, DeviceContractError> {
                Ok(StereoMatrix::identity())
            }
            fn prepare_instance_runtime_factory(
                &self,
                identity: ProcessorInstanceIdentity,
                _state: &NativeDeviceState,
                _context: &DevicePreparationContext<'_>,
            ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
                let Some(entry) = self.entries.iter().find(|entry| entry.identity == identity)
                else {
                    return Ok(None);
                };
                let mut foreign =
                    PreparedForeignProcessor::new(16, 0, 16)?.with_binding(entry.binding)?;
                if entry.is_instrument {
                    foreign = foreign.with_instrument_profile();
                }
                Ok(Some(PreparedProcessorFactory::Foreign(foreign)))
            }
            fn foreign_automation_source(
                &self,
                identity: ProcessorInstanceIdentity,
                _state: &NativeDeviceState,
                context: &DevicePreparationContext<'_>,
            ) -> Result<Option<ForeignAutomationSource<'_>>, DeviceContractError> {
                let Some(entry) = self.entries.iter().find(|entry| entry.identity == identity)
                else {
                    return Ok(None);
                };
                Ok(Some(ForeignAutomationSource {
                    binding: entry.binding,
                    revision: self.revision,
                    class: [0x42; 16],
                    sample_rate: context.sample_rate,
                    quantum_frames: 16,
                    dense_parameters: &[],
                    unpersisted_parameters: &[],
                    parameters: &self.params,
                }))
            }
        }

        let fixture = |format| Fixture {
            format,
            entries: Vec::new(),
            revision,
            params: [ForeignParameterCapability {
                id: parameter_id,
                steps: 0,
                normalized_base_bits: 0.5_f64.to_bits(),
            }],
        };
        let mut vst3 = fixture(VST3_DEVICE_TYPE_ID);
        let mut clap = fixture(hex_lattice_contract::CLAP_DEVICE_TYPE_ID);
        for &(owner, device_id, is_instrument, format, binding) in devices {
            let host = match format {
                VST3_DEVICE_TYPE_ID => &mut vst3,
                hex_lattice_contract::CLAP_DEVICE_TYPE_ID => &mut clap,
                _ => return Err(crate::Invalid("unknown test plug-in format")),
            };
            host.entries.push(Entry {
                identity: ProcessorInstanceIdentity::new(owner, device_id)
                    .map_err(|_| crate::Invalid("invalid processor instance identity"))?,
                is_instrument,
                binding,
            });
        }
        Self::with_host_definitions(&[&vst3, &clap], prepare)
    }

    /// Test-only workers that output a constant signal and never drain.
    pub fn test_sounding_foreign_processors() -> impl hex_lattice::foreign::ForeignProcessors {
        struct Sounding;
        impl hex_lattice::foreign::ForeignProcessors for Sounding {
            fn process_segment(
                &mut self,
                _: hex_lattice::foreign::ForeignProcessorNode<'_>,
                _: usize,
                frames: &mut [[f32; 2]],
                _: Option<&dyn hex_lattice::NativeInstrumentClock>,
            ) -> Result<(), hex_lattice_contract::DeviceContractError> {
                frames.fill([0.25; 2]);
                Ok(())
            }
            fn committed_tail_is_drained(
                &self,
                _: hex_lattice::foreign::ForeignProcessorNode<'_>,
            ) -> bool {
                false
            }
            fn reject_callback(&mut self) {
                panic!("valid fixture must render");
            }
        }
        Sounding
    }
}
