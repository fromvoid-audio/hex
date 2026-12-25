//! Sparse, bounded parametric EQ with stable authored node identities.
//! Editing and the codec run on control; the runtime owns bounded, control-allocated DSP histories.
use hex_lattice::{
    NativeDeviceDefinition, OutputTail, OwnedProcessorRuntime, ProcessorAuditionSelection,
    StereoFrame, StereoMatrix,
};
#[cfg(test)]
use hex_lattice::{
    NativeProcessorAudition, PreparedOwnedProcessorRuntime, PreparedProcessorFactory,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE,
    MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};
use std::any::Any as StdAny;
use std::sync::Arc;

pub mod eq8;
mod runtime;
mod state;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub use runtime::{EQ_RUNTIME_BYTES, EqRuntime, PreparedEq};
pub use state::{AutomationLane, AutomationPoint, EqState, Node, NodeId, NodeKind, NodeParameter};

pub const EQ_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.eq");
impl EqState {
    /// Resolve editor data through the registered provider. Keep the original
    /// package as the expected state for history and gesture comparisons.
    pub fn from_editor(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        if state.type_id() == EQ_TYPE_ID {
            return Self::decode(state);
        }
        Self::decode(&crate::device_previews::effect_preview_state(state)?)
    }

    /// Encode a topology change against the exact source generation.
    pub fn encode_for(
        &self,
        original: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let edited = self.encode()?;
        if original.type_id() == EQ_TYPE_ID {
            return edited.with_host_metadata_from(original);
        }
        if crate::effect_panel_type(original.type_id()) != EQ_TYPE_ID {
            return Err(DeviceContractError::WrongDeviceType);
        }
        crate::native_registry()?
            .definition(original.type_id())
            .ok_or(DeviceContractError::WrongDeviceType)?
            .apply_editor_state(original, &edited)
    }
}

pub const MAX_NODES: usize = 64;
pub const MAX_LANES: usize = 64;
pub const MAX_POINTS: usize = 160;
pub const EQ_STATE_VERSION: u32 = 1;
pub const MODE: ParameterId = ParameterId::from_static(201);
pub const OUTPUT_GAIN: ParameterId = ParameterId::from_static(202);
const MIN_HZ: f32 = 20.0;
const MAX_HZ: f32 = 20_000.0;
const MAX_GAIN_DB: f32 = 24.0;
const MIN_Q: f32 = 0.1;
const MAX_Q: f32 = 18.0;
const MAX_OUTPUT_GAIN: f32 = 16.0;
const MODE_DESCRIPTOR: ParameterDescriptor = ParameterDescriptor {
    id: MODE,
    label: hex_lattice_contract::ParameterLabel::from_static("channel mode"),
    kind: ParameterKind::Choice {
        labels: &["stereo", "left/right", "mid/side"],
    },
    default: ParameterValue::Choice(0),
    presentation: ParameterPresentation::Linear,
};
const OUTPUT_GAIN_DESCRIPTOR: ParameterDescriptor = ParameterDescriptor {
    id: OUTPUT_GAIN,
    label: hex_lattice_contract::ParameterLabel::from_static("output gain"),
    kind: ParameterKind::Float {
        min: 0.0,
        max: MAX_OUTPUT_GAIN,
        unit: Some("linear"),
    },
    default: ParameterValue::Float(1.0),
    presentation: ParameterPresentation::LinearAmplitudeDecibels,
};
static DESCRIPTORS: [ParameterDescriptor; 2] = [MODE_DESCRIPTOR, OUTPUT_GAIN_DESCRIPTOR];
const OUTPUT_GAIN_SEMANTICS: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        modulation: hex_lattice_contract::ParameterModulation::SampleRate,
        smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
        ..crate::parameter_binding::SCALAR_ENVELOPE
    };
/// Routing follows every sample; a change of mode fades instead of clicking.
const MODE_SEMANTICS: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        normalization: hex_lattice_contract::ParameterNormalization::Discrete,
        stepping: hex_lattice_contract::ParameterStepping::Choice,
        ..OUTPUT_GAIN_SEMANTICS
    };
const KINDS: &[&str] = &[
    "bell",
    "low shelf",
    "high shelf",
    "low cut",
    "high cut",
    "notch",
];
const SLOPES: &[&str] = &["12 db/oct", "24 db/oct", "36 db/oct", "48 db/oct"];
const BANKS: &[&str] = &["stereo", "left", "right", "mid", "side"];

pub(super) fn node_parameter_semantics(
    field: NodeParameter,
    legacy_shelf: bool,
) -> hex_lattice_contract::ParameterSemantics {
    use hex_lattice_contract::{
        ParameterAccess as A, ParameterAutomation as E, ParameterChangeImpact as I,
        ParameterModulation as M, ParameterNormalization as N, ParameterSemantics,
        ParameterSmoothing as S, ParameterStepping as T,
    };
    let unsupported = legacy_shelf
        && matches!(
            field,
            NodeParameter::Kind | NodeParameter::Gain | NodeParameter::Q
        );
    let (normalization, stepping) = match field {
        NodeParameter::Frequency | NodeParameter::Q => (N::PositiveLogarithmic, T::Continuous),
        NodeParameter::Gain => (N::Linear, T::Continuous),
        NodeParameter::Enabled => (N::Discrete, T::Boolean),
        _ => (N::Discrete, T::Choice),
    };
    ParameterSemantics {
        access: A::ReadWrite,
        normalization,
        stepping,
        automation: if unsupported {
            E::Unsupported
        } else {
            E::DeviceArrangementEnvelope
        },
        modulation: if unsupported {
            M::Unsupported
        } else {
            M::SampleRate
        },
        smoothing: S::DeviceManaged,
        change_impact: I::ValueOnly,
    }
}

pub struct EqDefinition;
pub static EQ_DEFINITION: EqDefinition = EqDefinition;

impl NativeDeviceMetadata for EqDefinition {
    fn type_id(&self) -> DeviceTypeId {
        EQ_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("eq")
    }
    fn state_version(&self) -> u32 {
        EQ_STATE_VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &DESCRIPTORS
    }
    fn descriptors_for_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<Vec<ParameterDescriptor>, DeviceContractError> {
        let settings = EqState::decode(state)?;
        let mut result = self.descriptors().to_vec();
        for node in settings.nodes {
            for field in NodeParameter::ALL {
                result.push(descriptor(node.id, field)?);
            }
        }
        Ok(result)
    }
    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<hex_lattice_contract::ParameterSemantics>, DeviceContractError> {
        let settings = EqState::decode(state)?;
        if id == OUTPUT_GAIN {
            return Ok(Some(OUTPUT_GAIN_SEMANTICS));
        }
        if id == MODE {
            return Ok(Some(MODE_SEMANTICS));
        }
        let (node, field) = NodeId::from_parameter(id)?;
        let node = settings.node(node)?;
        Ok(Some(node_parameter_semantics(field, node.legacy_shelf)))
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        EqState::default().encode()
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        EqState::decode(state)?.encode()
    }
    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        let settings = EqState::decode(state)?;
        if id == MODE {
            return Ok(ParameterValue::Choice(settings.mode as u32));
        }
        if id == OUTPUT_GAIN {
            return Ok(ParameterValue::Float(settings.output_gain));
        }
        let (node, field) = NodeId::from_parameter(id)?;
        Ok(settings.node(node)?.value(field))
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut settings = EqState::decode(state)?;
        if id == MODE {
            MODE_DESCRIPTOR.validate(value)?;
            let ParameterValue::Choice(v) = value else {
                return Err(DeviceContractError::InvalidParameterValue);
            };
            settings.mode = v as u8;
        } else if id == OUTPUT_GAIN {
            OUTPUT_GAIN_DESCRIPTOR.validate(value)?;
            let ParameterValue::Float(v) = value else {
                return Err(DeviceContractError::InvalidParameterValue);
            };
            settings.output_gain = v;
        } else {
            let (node, field) = NodeId::from_parameter(id)?;
            descriptor(node, field)?.validate(value)?;
            settings.node_mut(node)?.set(field, value)?;
        }
        settings.encode()
    }
    fn parameter_enabled(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        let settings = EqState::decode(state)?;
        if id == MODE || id == OUTPUT_GAIN {
            return Ok(true);
        }
        let (node, field) = NodeId::from_parameter(id)?;
        let node = settings.node(node)?;
        Ok(match field {
            NodeParameter::Gain => matches!(
                node.kind,
                NodeKind::Bell | NodeKind::LowShelf | NodeKind::HighShelf
            ),
            NodeParameter::Slope => matches!(node.kind, NodeKind::LowCut | NodeKind::HighCut),
            _ => true,
        })
    }
}
impl EqDefinition {
    /// Prepare the exact sparse EQ used by the closed native chain constructor.
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedEq, DeviceContractError> {
        state.require_asset_free_processing()?;
        PreparedEq::prepare(EqState::decode(state)?, sample_rate, parameters)
    }

    /// Temporary codec and decoded state storage during closed chain preparation.
    pub const fn preparation_overlap_bytes_bound() -> usize {
        state::ENCODE_BUFFER_CAPACITY
            + MAX_NODES * std::mem::size_of::<Node>()
            + MAX_LANES * std::mem::size_of::<AutomationLane>()
            + MAX_POINTS * std::mem::size_of::<AutomationPoint>()
    }

    /// Control-only exact-grant component preparation. The returned processor
    /// uses the existing native checkpoint/runtime custody; no resource ownership
    /// transfers. Standard registry admission uses the same exact-grant component.
    /// Known node fields, mode and output gain are accepted. Mode uses one
    /// preallocated outgoing fade with latest-target coalescence; legacy-shelf
    /// kind/gain/q remain unsupported. Grants are sorted, unique and bounded by
    /// the neutral descriptor limit. No authored state or curves are rewritten.
    pub fn prepare_automation_component(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<Arc<dyn hex_lattice::PreparedOwnedProcessorRuntime>, DeviceContractError> {
        state.require_asset_free_processing()?;
        Ok(Arc::new(runtime::PreparedEq::automated(
            EqState::decode(state)?,
            sample_rate,
            parameters,
        )?))
    }
}
impl NativeDeviceDefinition for EqDefinition {
    fn supports_transient_audition(&self) -> bool {
        true
    }

    fn source_effect_factory_bytes(&self) -> Option<usize> {
        Some(runtime::PreparedEq::source_factory_bytes_bound())
    }
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        let settings = EqState::decode(state)?;
        if parameter == MODE || parameter == OUTPUT_GAIN {
            return Ok(true);
        }
        let Ok((id, field)) = NodeId::from_parameter(parameter) else {
            return Ok(false);
        };
        let Ok(node) = settings.node(id) else {
            return Ok(false);
        };
        Ok(!node.legacy_shelf
            || !matches!(
                field,
                NodeParameter::Kind | NodeParameter::Gain | NodeParameter::Q
            ))
    }
    fn prepare_automated_runtime_instance(
        &self,
        _identity: hex_lattice::ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<hex_lattice::PreparedRuntimeDevice, DeviceContractError> {
        Ok(hex_lattice::PreparedRuntimeDevice {
            matrix: StereoMatrix::identity(),
            processor: Some(hex_lattice::PreparedProcessorFactory::Owned(
                Self::prepare_automation_component(state, context.sample_rate, parameters)?,
            )),
        })
    }

    fn prepare_matrix(&self, _: &NativeDeviceState) -> Result<StereoMatrix, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_effect_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        let _ = EqState::decode(state)?;
        Ok(StereoMatrix::identity())
    }
    fn prepare_processor(
        &self,
        state: &NativeDeviceState,
        _context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn hex_lattice::PreparedNativeProcessor>>, DeviceContractError> {
        let _ = EqState::decode(state)?;
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Option<hex_lattice::PreparedProcessorFactory>, DeviceContractError> {
        Ok(Some(hex_lattice::PreparedProcessorFactory::Owned(
            Arc::new(runtime::PreparedEq::new(
                EqState::decode(state)?,
                context.sample_rate,
            )?),
        )))
    }
}

pub fn descriptor(
    node: NodeId,
    field: NodeParameter,
) -> Result<ParameterDescriptor, DeviceContractError> {
    let (label, kind, default, presentation) = match field {
        NodeParameter::Enabled => (
            "enabled",
            ParameterKind::Bool,
            ParameterValue::Bool(true),
            ParameterPresentation::Linear,
        ),
        NodeParameter::Kind => (
            "shape",
            ParameterKind::Choice { labels: KINDS },
            ParameterValue::Choice(0),
            ParameterPresentation::Linear,
        ),
        NodeParameter::Frequency => (
            "frequency",
            ParameterKind::Float {
                min: MIN_HZ,
                max: MAX_HZ,
                unit: Some("hz"),
            },
            ParameterValue::Float(1000.0),
            ParameterPresentation::Logarithmic,
        ),
        NodeParameter::Gain => (
            "gain",
            ParameterKind::Float {
                min: -MAX_GAIN_DB,
                max: MAX_GAIN_DB,
                unit: Some("db"),
            },
            ParameterValue::Float(0.0),
            ParameterPresentation::Linear,
        ),
        NodeParameter::Q => (
            "q",
            ParameterKind::Float {
                min: MIN_Q,
                max: MAX_Q,
                unit: None,
            },
            ParameterValue::Float(std::f32::consts::FRAC_1_SQRT_2),
            ParameterPresentation::Logarithmic,
        ),
        NodeParameter::Slope => (
            "slope",
            ParameterKind::Choice { labels: SLOPES },
            ParameterValue::Choice(0),
            ParameterPresentation::Linear,
        ),
        NodeParameter::Bank => (
            "channel",
            ParameterKind::Choice { labels: BANKS },
            ParameterValue::Choice(0),
            ParameterPresentation::Linear,
        ),
    };
    Ok(ParameterDescriptor {
        id: node.parameter(field)?,
        label: hex_lattice_contract::ParameterLabel::from_static(label),
        kind,
        default,
        presentation,
    })
}

#[cfg(test)]
mod mode_fade_tests;
#[cfg(test)]
mod steady_state_digest_tests;
#[cfg(test)]
mod tests;
