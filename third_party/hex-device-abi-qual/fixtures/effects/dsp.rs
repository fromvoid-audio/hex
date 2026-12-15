//! External, independently linked copies of the shipping processors. C owns
//! the fixed buffers and the opaque instance, never Rust trait objects.
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeDeviceDefinition,
    NativeParameterAutomation, OwnedProcessorRuntime, PreparedProcessorFactory,
    ProcessorChainOwner, ProcessorInstanceIdentity, StereoMatrix, TuningTable,
};
use hex_lattice_contract::{
    DeviceTypeId, ParameterDescriptor, ParameterId, ParameterKind, ParameterValue, package_abi::*,
};

fn definition(name: &[u8; 128]) -> Option<&'static dyn NativeDeviceDefinition> {
    let name = std::str::from_utf8(name).ok()?.trim_end_matches('\0');
    hex_devices::native_registry()
        .ok()?
        .definition(DeviceTypeId::new(name).ok()?)
}
fn metadata(name: &[u8; 128]) -> Option<Vec<ParameterDescriptor>> {
    let d = definition(name)?;
    d.descriptors_for_state(&d.default_state().ok()?).ok()
}

#[unsafe(no_mangle)]
pub extern "C" fn effect_count(name: &[u8; 128]) -> u32 {
    metadata(name).map_or(0, |v| v.len() as u32)
}
#[unsafe(no_mangle)]
pub extern "C" fn effect_param(
    name: &[u8; 128],
    index: u32,
    out: &mut AbiParameterDescriptor,
) -> bool {
    let Some(provider) = definition(name) else {
        return false;
    };
    let Ok(state) = provider.default_state() else {
        return false;
    };
    let Ok(list) = provider.descriptors_for_state(&state) else {
        return false;
    };
    parameters::describe(&list, index, out, |id| {
        !provider
            .supports_parameter_automation(&state, id)
            .unwrap_or(false)
    })
}

#[path = "../parameters.rs"]
mod parameters;

pub struct Processor {
    runtime: Box<dyn OwnedProcessorRuntime>,
    controls: Controls,
}
struct Controls {
    ids: Vec<ParameterId>,
    descriptors: Vec<ParameterDescriptor>,
    values: Vec<ParameterValue>,
}
impl NativeParameterAutomation for Controls {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids
    }
    fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
        self.values
            .get(self.descriptors.iter().position(|x| x.id == id)?)
            .copied()
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn effect_new(
    name: &[u8; 128],
    rate: u32,
    base: &[f32; PACKAGE_ABI_WIDE_PARAMS as usize],
    latency: &mut u32,
) -> Option<Box<Processor>> {
    let d = definition(name)?;
    let mut state = d.default_state().ok()?;
    let descriptors = metadata(name)?;
    if descriptors.len() > PACKAGE_ABI_WIDE_PARAMS as usize {
        return None;
    }
    let mut ids = Vec::new();
    for (desc, &value) in descriptors.iter().zip(base) {
        if d.supports_parameter_automation(&state, desc.id).ok()? {
            ids.push(desc.id);
        } else {
            if !matches!(desc.kind, ParameterKind::Choice { .. })
                || value < 0.
                || value.fract() != 0.
            {
                return None;
            }
            state = d
                .patch_parameter(&state, desc.id, ParameterValue::Choice(value as u32))
                .ok()?;
        }
    }
    prepare_processor(d, state, rate, descriptors, ids, latency)
}

// Restore structural state on control. The caller publishes the matching
// ID/value arrays only after every node and lane has passed validation.
#[unsafe(no_mangle)]
pub extern "C" fn effect_restore_eq(
    rate: u32,
    bytes: &[u8; PACKAGE_ABI_MAX_STATE_BYTES as usize],
    len: u32,
    ids: &mut [u32; PACKAGE_ABI_WIDE_PARAMS as usize],
    values: &mut [f32; PACKAGE_ABI_WIDE_PARAMS as usize],
    count: &mut u32,
) -> Option<Box<Processor>> {
    use hex_lattice_contract::{NativeDeviceMetadata, NativeDeviceState};
    let d = &hex_devices::eq::EQ_DEFINITION;
    let state = if len == 0 {
        d.default_state().ok()?
    } else {
        NativeDeviceState::new(
            d.type_id(),
            d.state_version(),
            bytes.get(..len as usize)?.to_vec(),
        )
        .ok()?
    };
    let mut descriptors = Vec::new();
    let mut bank = Vec::new();
    for desc in d.descriptors_for_state(&state).ok()? {
        if d.supports_parameter_automation(&state, desc.id).ok()? {
            bank.push(match d.read_parameter(&state, desc.id).ok()? {
                ParameterValue::Float(v) => v,
                ParameterValue::Bool(v) => u8::from(v) as f32,
                ParameterValue::Choice(v) => v as f32,
            });
            descriptors.push(desc);
        }
    }
    if bank.len() > ids.len() {
        return None;
    }
    let mut active: Vec<_> = descriptors.iter().map(|d| d.id).collect();
    active.sort_unstable();
    let mut latency = 0;
    let processor = prepare_processor(d, state, rate, descriptors, active, &mut latency)?;
    if latency != 0 {
        return None;
    }
    for (slot, d) in ids.iter_mut().zip(&processor.controls.descriptors) {
        *slot = d.id.value();
    }
    values[..bank.len()].copy_from_slice(&bank);
    *count = bank.len() as u32;
    Some(processor)
}

fn prepare_processor(
    d: &dyn NativeDeviceDefinition,
    state: hex_lattice_contract::NativeDeviceState,
    rate: u32,
    descriptors: Vec<ParameterDescriptor>,
    ids: Vec<ParameterId>,
    latency: &mut u32,
) -> Option<Box<Processor>> {
    let values = descriptors.iter().map(|d| d.default).collect();
    let ctx = DevicePreparationContext {
        sample_rate: rate,
        tuning: &TuningTable::default(),
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let prepared = d
        .prepare_automated_runtime_instance(
            ProcessorInstanceIdentity::new(ProcessorChainOwner::Track(1), 1).ok()?,
            &state,
            &ctx,
            &ids,
        )
        .ok()?;
    if prepared.matrix != StereoMatrix::identity() {
        return None;
    }
    let PreparedProcessorFactory::Owned(factory) = prepared.processor? else {
        return None;
    };
    *latency = factory.algorithmic_latency_frames()?;
    let runtime = factory.create_runtime().ok()?;
    if !runtime.can_inherit_from(&*runtime) {
        return None;
    }
    Some(Box::new(Processor {
        runtime,
        controls: Controls {
            ids,
            descriptors,
            values,
        },
    }))
}
#[unsafe(no_mangle)]
pub extern "C" fn effect_free(_processor: Box<Processor>) {}
#[unsafe(no_mangle)]
pub extern "C" fn effect_copy(dst: &mut Processor, src: &Processor) {
    dst.runtime.inherit_from(&*src.runtime);
}
#[unsafe(no_mangle)]
pub extern "C" fn effect_quiet(src: &Processor) -> u32 {
    u32::from(src.runtime.speculative_is_quiescent())
}
#[unsafe(no_mangle)]
pub extern "C" fn effect_audition(p: &mut Processor, op: u32, index: u32, lane: u8) -> u64 {
    if op == AuditionOp::Reset as u32 {
        p.runtime.reset();
        return 0;
    }
    let Some(audition) = p.runtime.transient_audition() else {
        return 0;
    };
    let selection = hex_lattice::ProcessorAuditionSelection { index, lane };
    if op == AuditionOp::CanSelect as u32 {
        return u64::from(audition.can_select(selection));
    }
    if op == AuditionOp::Requested as u32 {
        return audition
            .requested_selection()
            .map_or(0, |s| 1 + u64::from(s.index) + (u64::from(s.lane) << 32));
    }
    if op == AuditionOp::Select as u32 && audition.can_select(selection) {
        audition.select(Some(selection));
    } else if op == AuditionOp::Release as u32 {
        audition.select(None);
    } else if op == AuditionOp::Cancel as u32 {
        audition.cancel_immediately();
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn effect_meter(p: &mut Processor, out: &mut AbiDynamicsMeter) -> u32 {
    let Some(meter) = p.runtime.take_dynamics_meter() else {
        return 0;
    };
    *out = AbiDynamicsMeter {
        reduction_db: meter.reduction_db,
        post_input_peak: meter.post_input_peak,
        clipped: u32::from(meter.clipped),
    };
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn effect_finish(p: &mut Processor, commit: u32) {
    if commit != 0 {
        p.runtime.commit_block()
    } else {
        p.runtime.rollback_block()
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn effect_render(
    p: &mut Processor,
    values: &[f32; PACKAGE_ABI_WIDE_PARAMS as usize],
    audio: &mut [[f32; 2]; 512],
    key: Option<&[[f32; 2]; 512]>,
    len: u32,
    flags: u32,
    clock: &[AbiClockFrame; 512],
    start: u32,
) -> bool {
    let Some(block) = audio.get_mut(..len as usize) else {
        return false;
    };
    for ((slot, d), &value) in p
        .controls
        .values
        .iter_mut()
        .zip(&p.controls.descriptors)
        .zip(values)
    {
        *slot = match d.kind {
            ParameterKind::Float { .. } => ParameterValue::Float(value),
            ParameterKind::Bool if matches!(value, 0.0 | 1.0) => ParameterValue::Bool(value == 1.),
            ParameterKind::Choice { .. } if value >= 0. && value.fract() == 0. => {
                ParameterValue::Choice(value as u32)
            }
            _ => return false,
        };
        if d.validate(*slot).is_err() {
            return false;
        }
    }
    if flags & PROCESS_RESET != 0 {
        p.runtime.reset()
    }
    if flags & PROCESS_SNAPSHOT != 0 {
        p.runtime.begin_block()
    }
    let view = Clock(clock.get(start as usize..).unwrap_or_default());
    let clock = (start < 512).then_some(&view as &dyn hex_lattice::NativeInstrumentClock);
    if let Some(key) = key {
        let Ok(aux) =
            hex_lattice::StereoAuxiliaryBlock::new(block, Some(&key[..len as usize]), &mut [], 512)
        else {
            return false;
        };
        p.runtime
            .process_block_with_auxiliary(
                aux,
                clock,
                Some(&p.controls),
                false,
                &EMPTY_DEVICE_RESOURCES,
            )
            .is_ok()
    } else {
        p.runtime
            .process_block_with_automation(block, clock, &p.controls, &EMPTY_DEVICE_RESOURCES)
            .is_ok()
    }
}

struct Clock<'a>(&'a [AbiClockFrame]);
impl hex_lattice::NativeInstrumentClock for Clock<'_> {
    fn beat_at_offset(&self, i: usize) -> Option<u64> {
        let frame = self.0.get(i)?;
        (frame.beat_available != 0).then_some(frame.beat_q32)
    }
    fn tempo_micro_bpm_at_offset(&self, i: usize) -> Option<u32> {
        let value = self.0.get(i)?.tempo_micro_bpm;
        (value != 0).then_some(value)
    }
}
