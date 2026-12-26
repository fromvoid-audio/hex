//! Kiln splits a stereo signal into three interacting saturation cells.
//! Native state stores one little-endian f32 per binding in ID order.
//! V2 appends the three band mutes (0 or 1) to the 42 v1 controls. Decode
//! v1 in memory with no mutes. Choice indices must be integral and in range.

use crate::parameter_binding::Binding;
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeProcessorRuntime, OutputTail,
    PreparedNativeProcessor, PreparedProcessorFactory, PreparedRuntimeDevice,
    ProcessorInstanceIdentity, StereoFrame, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterModulation, ParameterNormalization,
    ParameterPresentation, ParameterSemantics, ParameterSmoothing, ParameterValue,
};
use std::any::Any;

mod runtime;
pub use runtime::{KilnRuntime, transfer_curve};
#[cfg(test)]
mod tests;

pub const KILN_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.kiln");
pub const KILN_STATE_VERSION: u32 = 2;

const CELL: usize = 10;
const GLOBAL: usize = 12;
pub(crate) const V1_PARAMETER_COUNT: usize = GLOBAL + 3 * CELL;
const STATE_WORDS: usize = V1_PARAMETER_COUNT + 3;
const STATE_BYTES: usize = STATE_WORDS * size_of::<u32>();
use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE,
};
const SMOOTHING_MS: f64 = 5.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Settings([f32; STATE_WORDS]);

impl Default for Settings {
    fn default() -> Self {
        Self(std::array::from_fn(|i| match DESCRIPTORS[i].default {
            ParameterValue::Float(v) => v,
            ParameterValue::Choice(v) => v as f32,
            ParameterValue::Bool(v) => f32::from(v),
        }))
    }
}

const SCALAR_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const FREQ_SEMANTICS: ParameterSemantics = ParameterSemantics {
    normalization: ParameterNormalization::PositiveLogarithmic,
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const MODE_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    ..crate::parameter_binding::CHOICE_ENVELOPE
};

const fn dial<const I: usize>(
    label: &'static str,
    min: f32,
    max: f32,
    value: f32,
    unit: Option<&'static str>,
    log: bool,
) -> Binding<Settings> {
    Binding::float(
        ParameterDescriptor {
            id: ParameterId::from_static(I as u32 + 1),
            label: hex_lattice_contract::ParameterLabel::from_static(label),
            kind: ParameterKind::Float { min, max, unit },
            default: ParameterValue::Float(value),
            presentation: if log {
                ParameterPresentation::Logarithmic
            } else {
                ParameterPresentation::Linear
            },
        },
        if log {
            FREQ_SEMANTICS
        } else {
            SCALAR_SEMANTICS
        },
        |s| s.0[I],
        |s, v| s.0[I] = v,
    )
}
const fn selector<const I: usize>(
    label: &'static str,
    labels: &'static [&'static str],
    default: u32,
) -> Binding<Settings> {
    Binding::choice(
        ParameterDescriptor {
            id: ParameterId::from_static(I as u32 + 1),
            label: hex_lattice_contract::ParameterLabel::from_static(label),
            kind: ParameterKind::Choice { labels },
            default: ParameterValue::Choice(default),
            presentation: ParameterPresentation::Linear,
        },
        MODE_SEMANTICS,
        |s| s.0[I] as u32,
        |s, v| {
            s.0[I] = v as f32;
            Ok(())
        },
    )
}

const fn mute<const I: usize>(label: &'static str) -> Binding<Settings> {
    Binding::boolean(
        ParameterDescriptor {
            id: ParameterId::from_static(I as u32 + 1),
            label: hex_lattice_contract::ParameterLabel::from_static(label),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        },
        ParameterSemantics {
            smoothing: ParameterSmoothing::DeviceManaged,
            ..crate::parameter_binding::BOOLEAN_ENVELOPE
        },
        |s| s.0[I] == 1.,
        |s, muted| s.0[I] = f32::from(muted),
    )
}

const SHAPES: &[&str] = &[
    "clean", "velvet", "iron", "clip", "fold", "sine", "diode", "rectify", "crush", "ribbon",
    "cubic", "fracture",
];
const FILTERS: &[&str] = &[
    "off", "low", "band", "high", "notch", "pre low", "pre bp", "pre hp", "pre cut",
];
const KEYS: &[&str] = &["self", "low", "mid", "high", "attack", "body"];
const DB: Option<&str> = Some("db");
const HZ: Option<&str> = Some("hz");
const BINDINGS: [Binding<Settings>; STATE_WORDS] = [
    selector::<0>(
        "routing",
        &["bands", "serial", "parallel", "mid/side", "loop", "single"],
        0,
    ),
    selector::<1>("listen", &["all", "a", "b", "c", "delta"], 0),
    dial::<2>("drive", -12., 36., 3., DB, false),
    dial::<3>("low split", 30., 800., 180., HZ, true),
    dial::<4>("high split", 850., 16000., 3200., HZ, true),
    dial::<5>("release", 10., 1000., 120., Some("ms"), true),
    dial::<6>("feedback", -0.95, 0.95, 0., None, false),
    dial::<7>("tune", 100., 8000., 330., HZ, true),
    dial::<8>("damping", 100., 20000., 5500., HZ, true),
    dial::<9>("compress", 0., 1., 0., None, false),
    dial::<10>("mix", 0., 1., 1., None, false),
    dial::<11>("output", -36., 12., -2., DB, false),
    selector::<12>("a shape", SHAPES, 1),
    selector::<13>("a filter", FILTERS, 0),
    selector::<14>("a key", KEYS, 0),
    dial::<15>("a drive", -24., 42., 3., DB, false),
    dial::<16>("a bias", -1., 1., 0., None, false),
    dial::<17>("a motion", -36., 36., 0., DB, false),
    dial::<18>("a cutoff", 20., 20000., 250., HZ, true),
    dial::<19>("a resonance", 0., 1., 0.15, None, false),
    dial::<20>("a mix", 0., 1., 1., None, false),
    dial::<21>("a level", -60., 12., 0., DB, false),
    selector::<22>("b shape", SHAPES, 2),
    selector::<23>("b filter", FILTERS, 0),
    selector::<24>("b key", KEYS, 0),
    dial::<25>("b drive", -24., 42., 3., DB, false),
    dial::<26>("b bias", -1., 1., 0., None, false),
    dial::<27>("b motion", -36., 36., 0., DB, false),
    dial::<28>("b cutoff", 20., 20000., 1500., HZ, true),
    dial::<29>("b resonance", 0., 1., 0.15, None, false),
    dial::<30>("b mix", 0., 1., 1., None, false),
    dial::<31>("b level", -60., 12., 0., DB, false),
    selector::<32>("c shape", SHAPES, 3),
    selector::<33>("c filter", FILTERS, 0),
    selector::<34>("c key", KEYS, 0),
    dial::<35>("c drive", -24., 42., 3., DB, false),
    dial::<36>("c bias", -1., 1., 0., None, false),
    dial::<37>("c motion", -36., 36., 0., DB, false),
    dial::<38>("c cutoff", 20., 20000., 6500., HZ, true),
    dial::<39>("c resonance", 0., 1., 0.15, None, false),
    dial::<40>("c mix", 0., 1., 1., None, false),
    dial::<41>("c level", -60., 12., 0., DB, false),
    mute::<42>("a mute"),
    mute::<43>("b mute"),
    mute::<44>("c mute"),
];
const DESCRIPTORS: &[ParameterDescriptor] =
    &crate::parameter_binding::descriptors(&BINDINGS, BINDINGS[0].descriptor);

fn validate(settings: Settings) -> Result<(), DeviceContractError> {
    for binding in &BINDINGS {
        let v = settings.0[binding.descriptor.id.value() as usize - 1];
        match binding.descriptor.kind {
            ParameterKind::Choice { .. } if v < 0. || v.fract() != 0. => {
                return Err(DeviceContractError::InvalidParameterValue);
            }
            ParameterKind::Bool if !matches!(v, 0. | 1.) => {
                return Err(DeviceContractError::InvalidParameterValue);
            }
            _ => {}
        }
        binding.descriptor.validate(binding.read(&settings))?;
    }
    Ok(())
}

fn decode(state: &NativeDeviceState) -> Result<Settings, DeviceContractError> {
    if state.type_id() != KILN_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    let expected = match state.state_version() {
        1 => V1_PARAMETER_COUNT * size_of::<f32>(),
        KILN_STATE_VERSION => STATE_BYTES,
        _ => return Err(DeviceContractError::UnsupportedStateVersion),
    };
    if state.payload().len() != expected {
        return Err(DeviceContractError::MalformedState);
    }

    let mut settings = Settings([0.; STATE_WORDS]);
    for (slot, chunk) in settings.0.iter_mut().zip(state.payload().chunks_exact(4)) {
        *slot = f32::from_le_bytes(
            chunk
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?,
        );
    }
    validate(settings)?;
    Ok(settings)
}
fn encode(settings: Settings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let mut bytes = Vec::with_capacity(STATE_BYTES);
    for v in settings.0 {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    NativeDeviceState::new(KILN_TYPE_ID, KILN_STATE_VERSION, bytes)
}
fn automation_supported(parameter: ParameterId) -> bool {
    crate::parameter_binding::binding(&BINDINGS, parameter)
        .is_ok_and(crate::parameter_binding::Binding::declares_arrangement_automation)
}

pub struct KilnDefinition;
pub static KILN_DEFINITION: KilnDefinition = KilnDefinition;

impl NativeDeviceMetadata for KilnDefinition {
    fn type_id(&self) -> DeviceTypeId {
        KILN_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("kiln")
    }
    fn state_version(&self) -> u32 {
        KILN_STATE_VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        DESCRIPTORS
    }
    fn static_descriptors_for_state(
        &self,
        _: &hex_lattice_contract::NativeDeviceState,
    ) -> Result<
        Option<&'static [hex_lattice_contract::ParameterDescriptor]>,
        hex_lattice_contract::DeviceContractError,
    > {
        Ok(Some(self.descriptors()))
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        encode(Settings::default())
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        encode(decode(state)?)
    }
    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        Ok(crate::parameter_binding::binding(&BINDINGS, id)?.read(&decode(state)?))
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        crate::parameter_binding::patch_parameter(&BINDINGS, state, id, value, decode, encode)
    }
    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<ParameterSemantics>, DeviceContractError> {
        crate::parameter_binding::parameter_semantics_for_state(&BINDINGS, state, id, decode)
    }
}

impl KilnDefinition {
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedKiln, DeviceContractError> {
        state.require_asset_free_processing()?;
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate)
            || parameters.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let settings = decode(state)?;
        let mut admitted = [false; STATE_WORDS];
        for &parameter in parameters {
            let binding = crate::parameter_binding::binding(&BINDINGS, parameter)?;
            binding.semantics.validate(binding.descriptor)?;
            if !automation_supported(parameter) {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            if let Some(index) = BINDINGS.iter().position(|b| b.descriptor.id == parameter) {
                admitted[index] = true;
            }
        }
        let smoothing = hex_dsp::one_pole_coefficient(sample_rate, SMOOTHING_MS * 0.001)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;

        Ok(PreparedKiln {
            settings,
            sample_rate,
            admitted,
            smoothing: smoothing as f32,
            silence_frames: sample_rate * 4,
        })
    }
}
impl NativeDeviceDefinition for KilnDefinition {
    fn source_effect_factory_bytes(&self) -> Option<usize> {
        Some(crate::source_effect_arc_bytes::<PreparedKiln>())
    }
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        decode(state)?;
        let Ok(binding) = crate::parameter_binding::binding(&BINDINGS, parameter) else {
            return Ok(false);
        };
        binding.semantics.validate(binding.descriptor)?;
        Ok(automation_supported(parameter))
    }
    fn prepare_automated_runtime_instance(
        &self,
        _identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<PreparedRuntimeDevice, DeviceContractError> {
        Ok(crate::inline_owned::prepared_owned_runtime(
            Self::prepare_owned(state, context.sample_rate, parameters)?,
        ))
    }
    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        Ok(Some(crate::inline_owned::owned_factory(
            Self::prepare_owned(state, context.sample_rate, &[])?,
        )))
    }
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        decode(state)?;
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_effect_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        decode(state)?;
        Ok(StereoMatrix::identity())
    }
    fn prepare_processor(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn PreparedNativeProcessor>>, DeviceContractError> {
        Ok(Some(Box::new(Self::prepare_owned(
            state,
            context.sample_rate,
            &[],
        )?)))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PreparedKiln {
    settings: Settings,
    sample_rate: u32,
    admitted: [bool; STATE_WORDS],

    smoothing: f32,
    silence_frames: u32,
}

impl PreparedKiln {
    fn supports(&self, parameter: ParameterId) -> bool {
        BINDINGS
            .iter()
            .position(|b| b.descriptor.id == parameter)
            .is_some_and(|index| self.admitted[index])
    }
}

impl PreparedNativeProcessor for PreparedKiln {
    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
    fn parameter_automation_descriptor(
        &self,
        parameter: ParameterId,
    ) -> Option<ParameterDescriptor> {
        self.supports(parameter)
            .then(|| {
                crate::parameter_binding::binding(&BINDINGS, parameter)
                    .ok()
                    .map(|b| b.descriptor)
            })
            .flatten()
    }
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.supports(parameter)
    }
    fn parameter_modulation_semantics(&self, parameter: ParameterId) -> Option<ParameterSemantics> {
        self.supports(parameter)
            .then(|| {
                crate::parameter_binding::binding(&BINDINGS, parameter)
                    .ok()
                    .map(|b| b.semantics)
            })
            .flatten()
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_runtime_bytes(&self) -> usize {
        size_of::<KilnRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(self))
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: u64::from(self.silence_frames),
        }
    }
}

impl crate::inline_owned::InlinePreparedProcessor for PreparedKiln {
    type Runtime = KilnRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        KilnRuntime::new(*self)
    }
}
