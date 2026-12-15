//! External, independently linked copies of the shipping processors. C owns
//! the fixed buffers and the opaque instance, never Rust trait objects.
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeDeviceDefinition,
    NativeParameterAutomation, OwnedProcessorRuntime, PreparedProcessorFactory,
    ProcessorChainOwner, ProcessorInstanceIdentity, StereoMatrix, TuningTable,
};
use hex_lattice_contract::{
    DeviceTypeId, ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation,
    ParameterValue, package_abi::*,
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
    let Some(list) = metadata(name) else {
        return false;
    };
    let label_query = index & CHOICE_QUERY != 0;
    let slot = if label_query {
        (index & !CHOICE_QUERY) >> 8
    } else {
        index
    };
    let Some(d) = list.get(slot as usize) else {
        return false;
    };
    out.id = d.id.value();
    let mut label = d.label.as_str();
    match d.kind {
        ParameterKind::Bool => {
            out.flags = PARAM_BOOLEAN;
            out.max = 1.;
        }
        ParameterKind::Choice { labels } => {
            out.flags = PARAM_CHOICE;
            let Some(provider) = definition(name) else {
                return false;
            };
            let Ok(state) = provider.default_state() else {
                return false;
            };
            if !provider
                .supports_parameter_automation(&state, d.id)
                .unwrap_or(false)
            {
                out.flags |= PARAM_SETUP;
            }
            out.max = (labels.len() - 1) as f32;
            if label_query {
                let Some(text) = labels.get((index & 255) as usize) else {
                    return false;
                };
                label = text;
            }
        }
        ParameterKind::Float { min, max, unit } => {
            out.min = min;
            out.max = max;
            let Some(unit) = PARAM_UNITS.iter().position(|u| *u == unit.unwrap_or("")) else {
                return false;
            };
            out.flags = (unit as u32) << 8
                | match d.presentation {
                    ParameterPresentation::Linear => 0,
                    ParameterPresentation::Logarithmic => PARAM_LOG,
                    ParameterPresentation::LinearAmplitudeDecibels => PARAM_AMPLITUDE,
                };
        }
    }
    out.default_value = match d.default {
        ParameterValue::Bool(b) => u8::from(b) as f32,
        ParameterValue::Choice(c) => c as f32,
        ParameterValue::Float(f) => f,
    };
    let Some(dst) = out.name.get_mut(..label.len()) else {
        return false;
    };
    dst.copy_from_slice(label.as_bytes());
    out.name_len = label.len() as u32;
    true
}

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
