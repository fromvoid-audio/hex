//! External qualification module. The C shim owns fixed-size buffers and returns
//! the opaque Box exactly once. No borrowed buffers survive a process call.
use hex_devices::utility::{UTILITY_DEFINITION, UtilityDefinition};
use hex_devices::utility_filters::UtilityFilterProcessor;
use hex_lattice::{
    EMPTY_DEVICE_RESOURCES, NativeParameterAutomation, NativeProcessorRuntime,
    PreparedNativeProcessor,
};
use hex_lattice_contract::package_abi::{PROCESS_RESET, PROCESS_RESTORE, PROCESS_SNAPSHOT};
use hex_lattice_contract::{NativeDeviceMetadata, ParameterId, ParameterKind, ParameterValue};

pub struct Processor {
    runtime: UtilityFilterProcessor,
    saved: UtilityFilterProcessor,
    controls: Controls,
}
struct Controls {
    ids: [ParameterId; 14],
    values: [ParameterValue; 14],
}
impl NativeParameterAutomation for Controls {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids
    }
    fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
        self.values
            .get(id.value().checked_sub(1)? as usize)
            .copied()
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn utility_new(rate: u32) -> Option<Box<Processor>> {
    let base = UTILITY_DEFINITION.default_state().ok()?;
    let prepared = UtilityDefinition::prepare_owned_automated_filter(&base, rate).ok()?;
    let descriptors = UTILITY_DEFINITION.descriptors();
    if descriptors.len() != 14
        || descriptors
            .iter()
            .enumerate()
            .any(|(i, d)| d.id.value() as usize != i + 1)
    {
        return None;
    }
    let runtime = *prepared
        .create_runtime()
        .as_any()
        .downcast_ref::<UtilityFilterProcessor>()?;
    Some(Box::new(Processor {
        runtime,
        saved: runtime,
        controls: Controls {
            ids: std::array::from_fn(|i| descriptors[i].id),
            values: std::array::from_fn(|i| descriptors[i].default),
        },
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn utility_free(_processor: Box<Processor>) {}

#[unsafe(no_mangle)]
pub extern "C" fn utility_render(
    processor: &mut Processor,
    values: &[f32; 14],
    audio: &mut [[f32; 2]; 512],
    len: u32,
    flags: u32,
) -> bool {
    let Some(block) = audio.get_mut(..len as usize) else {
        return false;
    };
    for ((slot, &value), d) in processor
        .controls
        .values
        .iter_mut()
        .zip(values)
        .zip(UTILITY_DEFINITION.descriptors())
    {
        *slot = match d.kind {
            ParameterKind::Bool if matches!(value, 0.0 | 1.0) => ParameterValue::Bool(value == 1.),
            ParameterKind::Choice { .. } if value >= 0. && value.fract() == 0. => {
                ParameterValue::Choice(value as u32)
            }
            ParameterKind::Float { .. } => ParameterValue::Float(value),
            _ => return false,
        };
        if d.validate(*slot).is_err() {
            return false;
        }
    }
    if flags & PROCESS_RESET != 0 {
        processor.runtime.reset();
    } else if flags & PROCESS_RESTORE != 0 {
        processor.runtime = processor.saved;
    }
    if flags & PROCESS_SNAPSHOT != 0 {
        processor.saved = processor.runtime;
    }
    processor
        .runtime
        .process_block_with_automation(block, None, &processor.controls, &EMPTY_DEVICE_RESOURCES)
        .is_ok()
}

#[unsafe(no_mangle)]
pub extern "C" fn utility_copy(dst: &mut Processor, src: &Processor) {
    dst.runtime = src.runtime;
    dst.saved = src.saved;
}

#[unsafe(no_mangle)]
pub extern "C" fn utility_quiet(src: &Processor) -> u32 {
    u32::from(src.runtime.is_quiescent())
}
