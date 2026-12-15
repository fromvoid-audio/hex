//! Control-side definition and prepared factory for the bounded two-branch MIDI Rack.

use super::{
    DESCRIPTORS, MIDI_RACK_BRANCH_COUNT, MIDI_RACK_MAX_ACTIVE_OCCURRENCES,
    MIDI_RACK_MAX_BRANCH_ACTIVE_OCCURRENCES, MIDI_RACK_MAX_DEPTH, MIDI_RACK_MAX_INPUT_EVENTS,
    MIDI_RACK_MAX_OUTPUT_EVENTS, MIDI_RACK_MAX_WORK_UNITS, MIDI_RACK_RUNTIME_VERSION,
    MIDI_RACK_STATE_VERSION, MIDI_RACK_TYPE_ID, MidiRackSpec, PARAM_MIDI_RACK_BRANCH_1_BYPASS,
    PARAM_MIDI_RACK_BRANCH_2_BYPASS,
    runtime::{EMPTY_BRANCH_MAP, MidiRackRuntime},
};
use crate::{
    NativeInstrumentEvent, midi_processor::GENERATED_OCCURRENCE_ID_BASE,
    midi_processor::MutableMidiProcessorRuntime, midi_processor::NativeMidiProcessorDefinition,
    midi_processor::NativeMidiProcessorError, midi_processor::NativeMidiProcessorRegistry,
    midi_processor::PreparedNativeMidiProcessor,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterValue,
};
use std::{any::Any, num::NonZeroU64};

/// Control-side definition for the bounded two-branch MIDI Rack wrapping the
/// existing `NativeMidiProcessorRegistry`.
pub struct MidiRackDefinition<'a> {
    children: NativeMidiProcessorRegistry<'a>,
}

impl<'a> MidiRackDefinition<'a> {
    pub fn new(children: NativeMidiProcessorRegistry<'a>) -> Result<Self, DeviceContractError> {
        if children.definition(MIDI_RACK_TYPE_ID).is_some() {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        Ok(Self { children })
    }

    fn migrate_spec_at_depth(
        &self,
        spec: &mut MidiRackSpec,
        depth: usize,
    ) -> Result<(), DeviceContractError> {
        if depth == 0 || depth > MIDI_RACK_MAX_DEPTH {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        for branch in &mut spec.branches {
            if let Some(child) = &branch.state {
                if child.type_id() == MIDI_RACK_TYPE_ID {
                    if depth >= MIDI_RACK_MAX_DEPTH {
                        return Err(DeviceContractError::UnsupportedProcessingClass);
                    }
                    let mut nested = MidiRackSpec::decode_state_raw(child)?;
                    self.migrate_spec_at_depth(&mut nested, depth + 1)?;
                    branch.state = Some(nested.encode_state()?.with_host_metadata_from(child)?);
                } else {
                    branch.state = Some(self.children.migrate_state(child)?);
                }
            }
        }
        Ok(())
    }

    fn prepare_spec_at_depth(
        &self,
        spec: &MidiRackSpec,
        sample_rate: u32,
        depth: usize,
        max_active_occurrences: usize,
    ) -> Result<PreparedMidiRack, DeviceContractError> {
        if depth == 0 || depth > MIDI_RACK_MAX_DEPTH {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        let branch_active_cap = max_active_occurrences / MIDI_RACK_BRANCH_COUNT;
        let mut prepared_branches: [Option<Box<dyn PreparedNativeMidiProcessor>>;
            MIDI_RACK_BRANCH_COUNT] = [None, None];
        for (i, branch) in spec.branches.iter().enumerate() {
            if let Some(child_state) = &branch.state {
                let child: Box<dyn PreparedNativeMidiProcessor> =
                    if child_state.type_id() == MIDI_RACK_TYPE_ID {
                        if depth >= MIDI_RACK_MAX_DEPTH {
                            return Err(DeviceContractError::UnsupportedProcessingClass);
                        }
                        let nested = MidiRackSpec::decode_state_raw(child_state)?;
                        Box::new(self.prepare_spec_at_depth(
                            &nested,
                            sample_rate,
                            depth + 1,
                            branch_active_cap,
                        )?)
                    } else {
                        self.children
                            .prepare_midi_processor(child_state, sample_rate)?
                    };
                prepared_branches[i] = Some(child);
            }
        }
        PreparedMidiRack::with_caps(
            spec.rack_id,
            [spec.branches[0].branch_id, spec.branches[1].branch_id],
            [spec.branches[0].bypassed, spec.branches[1].bypassed],
            prepared_branches,
            MidiRackCaps {
                max_active_occurrences,
                ..MidiRackCaps::default()
            },
        )
    }
}

const MIDI_RACK_BYPASS_SEMANTICS: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        access: hex_lattice_contract::ParameterAccess::ReadWrite,
        normalization: hex_lattice_contract::ParameterNormalization::Discrete,
        stepping: hex_lattice_contract::ParameterStepping::Boolean,
        automation: hex_lattice_contract::ParameterAutomation::DeviceArrangementEnvelope,
        modulation: hex_lattice_contract::ParameterModulation::SampleRate,
        smoothing: hex_lattice_contract::ParameterSmoothing::None,
        change_impact: hex_lattice_contract::ParameterChangeImpact::ValueOnly,
    };

impl NativeDeviceMetadata for MidiRackDefinition<'_> {
    fn type_id(&self) -> DeviceTypeId {
        MIDI_RACK_TYPE_ID
    }

    fn display_name(&self) -> Option<&'static str> {
        Some("midi rack")
    }

    fn state_version(&self) -> u32 {
        MIDI_RACK_STATE_VERSION
    }

    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &DESCRIPTORS
    }

    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<Option<hex_lattice_contract::ParameterSemantics>, DeviceContractError> {
        MidiRackSpec::decode_state(state)?;
        match parameter {
            PARAM_MIDI_RACK_BRANCH_1_BYPASS | PARAM_MIDI_RACK_BRANCH_2_BYPASS => {
                Ok(Some(MIDI_RACK_BYPASS_SEMANTICS))
            }
            _ => Err(DeviceContractError::UnknownParameter),
        }
    }

    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::MIDI_EFFECT_PORTS
    }

    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        MidiRackSpec::default().encode_state()
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut spec = MidiRackSpec::decode_state(state)?;
        self.migrate_spec_at_depth(&mut spec, 1)?;
        spec.encode_state()?.with_host_metadata_from(state)
    }

    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        let spec = MidiRackSpec::decode_state(state)?;
        match parameter {
            PARAM_MIDI_RACK_BRANCH_1_BYPASS => Ok(ParameterValue::Bool(spec.branches[0].bypassed)),
            PARAM_MIDI_RACK_BRANCH_2_BYPASS => Ok(ParameterValue::Bool(spec.branches[1].bypassed)),
            _ => Err(DeviceContractError::UnknownParameter),
        }
    }

    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut spec = MidiRackSpec::decode_state(state)?;
        match (parameter, value) {
            (PARAM_MIDI_RACK_BRANCH_1_BYPASS, ParameterValue::Bool(b)) => {
                spec.branches[0].bypassed = b;
            }
            (PARAM_MIDI_RACK_BRANCH_2_BYPASS, ParameterValue::Bool(b)) => {
                spec.branches[1].bypassed = b;
            }
            (PARAM_MIDI_RACK_BRANCH_1_BYPASS | PARAM_MIDI_RACK_BRANCH_2_BYPASS, _) => {
                return Err(DeviceContractError::InvalidParameterValue);
            }
            _ => return Err(DeviceContractError::UnknownParameter),
        }
        spec.encode_state()?.with_host_metadata_from(state)
    }
}

impl NativeMidiProcessorDefinition for MidiRackDefinition<'_> {
    fn prepare_midi_processor(
        &self,
        state: &NativeDeviceState,
        sample_rate: u32,
    ) -> Result<Box<dyn PreparedNativeMidiProcessor>, DeviceContractError> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let spec = MidiRackSpec::decode_state(state)?;
        let prepared =
            self.prepare_spec_at_depth(&spec, sample_rate, 1, MIDI_RACK_MAX_ACTIVE_OCCURRENCES)?;
        Ok(Box::new(prepared))
    }
}

/// Per-block runtime capacity ceilings for [`PreparedMidiRack::with_caps`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MidiRackCaps {
    pub max_input_events: usize,
    pub max_output_events: usize,
    pub max_active_occurrences: usize,
    pub max_work_units: usize,
}

impl Default for MidiRackCaps {
    fn default() -> Self {
        Self {
            max_input_events: MIDI_RACK_MAX_INPUT_EVENTS,
            max_output_events: MIDI_RACK_MAX_OUTPUT_EVENTS,
            max_active_occurrences: MIDI_RACK_MAX_ACTIVE_OCCURRENCES,
            max_work_units: MIDI_RACK_MAX_WORK_UNITS,
        }
    }
}

/// Control-prepared immutable factory for a bounded two-branch MIDI Rack.
pub struct PreparedMidiRack {
    rack_id: NonZeroU64,
    branch_ids: [NonZeroU64; MIDI_RACK_BRANCH_COUNT],
    branch_bypassed: [bool; MIDI_RACK_BRANCH_COUNT],
    branches: [Option<Box<dyn PreparedNativeMidiProcessor>>; MIDI_RACK_BRANCH_COUNT],
    max_input_events: usize,
    max_output_events: usize,
    max_active_occurrences: usize,
    max_work_units: usize,
    declared_twin_bytes: usize,
}

impl PreparedMidiRack {
    pub fn new(
        rack_id: NonZeroU64,
        branch_ids: [NonZeroU64; MIDI_RACK_BRANCH_COUNT],
        branch_bypassed: [bool; MIDI_RACK_BRANCH_COUNT],
        branches: [Option<Box<dyn PreparedNativeMidiProcessor>>; MIDI_RACK_BRANCH_COUNT],
    ) -> Result<Self, DeviceContractError> {
        Self::with_caps(
            rack_id,
            branch_ids,
            branch_bypassed,
            branches,
            MidiRackCaps::default(),
        )
    }

    pub fn with_caps(
        rack_id: NonZeroU64,
        branch_ids: [NonZeroU64; MIDI_RACK_BRANCH_COUNT],
        branch_bypassed: [bool; MIDI_RACK_BRANCH_COUNT],
        branches: [Option<Box<dyn PreparedNativeMidiProcessor>>; MIDI_RACK_BRANCH_COUNT],
        caps: MidiRackCaps,
    ) -> Result<Self, DeviceContractError> {
        if branch_ids[0] == branch_ids[1] {
            return Err(DeviceContractError::InvalidId);
        }
        if caps.max_input_events == 0
            || caps.max_output_events == 0
            || !(MIDI_RACK_BRANCH_COUNT..=MIDI_RACK_MAX_ACTIVE_OCCURRENCES)
                .contains(&caps.max_active_occurrences)
            || caps.max_work_units == 0
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let mut declared_twin_bytes = std::mem::size_of::<MidiRackRuntime>();
        for branch in branches.iter().flatten() {
            declared_twin_bytes = declared_twin_bytes
                .checked_add(branch.declared_twin_bytes())
                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
        }
        Ok(Self {
            rack_id,
            branch_ids,
            branch_bypassed,
            branches,
            max_input_events: caps.max_input_events,
            max_output_events: caps.max_output_events,
            max_active_occurrences: caps.max_active_occurrences,
            max_work_units: caps.max_work_units,
            declared_twin_bytes,
        })
    }
}

impl PreparedNativeMidiProcessor for PreparedMidiRack {
    fn runtime_version(&self) -> u32 {
        MIDI_RACK_RUNTIME_VERSION
    }

    fn declared_twin_bytes(&self) -> usize {
        self.declared_twin_bytes
    }

    fn parameter_automation_descriptors(&self) -> &[ParameterDescriptor] {
        &DESCRIPTORS
    }

    fn parameter_modulation_semantics(
        &self,
        parameter: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        matches!(
            parameter,
            PARAM_MIDI_RACK_BRANCH_1_BYPASS | PARAM_MIDI_RACK_BRANCH_2_BYPASS
        )
        .then_some(MIDI_RACK_BYPASS_SEMANTICS)
    }

    fn max_input_events_per_block(&self) -> usize {
        self.max_input_events
    }

    fn max_output_events_per_block(&self) -> usize {
        self.max_output_events
    }

    fn max_active_occurrences(&self) -> usize {
        self.max_active_occurrences
    }

    fn max_work_units_per_block(&self) -> usize {
        self.max_work_units
    }

    fn create_runtime(
        &self,
    ) -> Result<Box<dyn MutableMidiProcessorRuntime>, NativeMidiProcessorError> {
        let default_event = NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        };
        let max_branch_active = self.max_active_occurrences / MIDI_RACK_BRANCH_COUNT;
        let mut branch_runtimes = [
            self.branches[0]
                .as_deref()
                .map(|b| b.create_runtime())
                .transpose()?,
            self.branches[1]
                .as_deref()
                .map(|b| b.create_runtime())
                .transpose()?,
        ];
        let mut branch_enforces_active_cap = [true; MIDI_RACK_BRANCH_COUNT];
        for b in 0..MIDI_RACK_BRANCH_COUNT {
            if let Some(rt) = branch_runtimes[b].as_deref_mut() {
                let narrowed = rt.narrow_active_occurrence_ceiling(max_branch_active);
                let declared_fits = self.branches[b]
                    .as_deref()
                    .is_some_and(|p| p.max_active_occurrences() <= max_branch_active);
                branch_enforces_active_cap[b] = narrowed || declared_fits;
            }
        }
        Ok(Box::new(MidiRackRuntime {
            rack_id: self.rack_id,
            branch_ids: self.branch_ids,
            branch_bypassed: self.branch_bypassed,
            max_input_events: self.max_input_events,
            max_output_events: self.max_output_events,
            max_active_occurrences: self.max_active_occurrences,
            max_branch_active,
            max_work_units: self.max_work_units,
            branch_runtimes,
            branch_enforces_active_cap,
            active_inputs: [0; MIDI_RACK_MAX_ACTIVE_OCCURRENCES],
            active_input_len: 0,
            branch_routed_inputs: [[0; MIDI_RACK_MAX_ACTIVE_OCCURRENCES]; MIDI_RACK_BRANCH_COUNT],
            branch_routed_len: [0; MIDI_RACK_BRANCH_COUNT],
            branch_out_map: [[EMPTY_BRANCH_MAP; MIDI_RACK_MAX_BRANCH_ACTIVE_OCCURRENCES];
                MIDI_RACK_BRANCH_COUNT],
            branch_out_len: [0; MIDI_RACK_BRANCH_COUNT],
            next_rack_id: GENERATED_OCCURRENCE_ID_BASE,
            branch_in_scratch: [default_event; MIDI_RACK_MAX_INPUT_EVENTS],
            branch_out_scratch: [default_event; MIDI_RACK_MAX_OUTPUT_EVENTS],
            merged_scratch: [default_event; MIDI_RACK_MAX_OUTPUT_EVENTS],
        }))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
