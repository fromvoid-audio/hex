//! Stock voice engines linked independently into signed comparison modules.
//! The external package borrows a resource view only during its C entry call.
mod multisample;
mod sampler;
use hex_devices::multisample::instrument::MULTISAMPLE_TYPE_ID;
mod table;
use hex_devices::operator_state::OPERATOR_TYPE_ID;
use hex_devices::sampler::state::TYPE_ID as SAMPLER;
use hex_devices::wavetable::instrument::{VOICE_LIMIT, WAVETABLE_TYPE_ID, WavetableState};
use hex_lattice::NativeInstrumentOccurrenceGain as Gain;
use hex_lattice::{BorrowedDeviceResources, DeviceResources};
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, MutableInstrumentRuntime,
    NativeInstrumentDefinition, NativeInstrumentEvent as Event,
    NativeInstrumentExpression as Expression, NativeParameterAutomation, TuningTable,
};
use hex_lattice_contract::{
    DeviceTypeId, ParameterDescriptor, ParameterId, ParameterKind, ParameterValue, package_abi::*,
};
#[path = "../parameters.rs"]
mod parameters;

fn definition(name: &[u8; 128]) -> Option<&'static dyn NativeInstrumentDefinition> {
    let id = DeviceTypeId::new(std::str::from_utf8(name).ok()?.trim_end_matches('\0')).ok()?;
    hex_devices::native_leaf_instrument_registry()
        .ok()?
        .definition(id)
}
// Every library has one compile-time source ID. Resolve the real default
// patch and its runtime grants once, on control, including fixed selectors.
struct Metadata {
    descriptors: Vec<ParameterDescriptor>,
    live: Vec<ParameterId>,
}
fn metadata(name: &[u8; 128]) -> Option<&'static Metadata> {
    static CACHE: std::sync::OnceLock<Option<Metadata>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            let d = definition(name)?;
            if d.type_id() == MULTISAMPLE_TYPE_ID {
                return multisample::metadata();
            }
            if d.type_id() == SAMPLER {
                return sampler::metadata();
            }
            let state = d.default_state().ok()?;
            let mut descriptors = d.descriptors_for_state(&state).ok()?;
            let live = if d.type_id() == OPERATOR_TYPE_ID {
                for desc in &mut descriptors {
                    desc.default = d.read_parameter(&state, desc.id).ok()?;
                }
                let ctx = DevicePreparationContext {
                    sample_rate: 48000,
                    tuning: &TuningTable::default(),
                    resources: &EMPTY_DEVICE_RESOURCES,
                };
                let prepared = d.prepare_instrument(&state, &ctx).ok()?;
                let factory = prepared.prepare_mutable_continuation_runtime().ok()??;
                factory
                    .parameter_automation_descriptors()
                    .iter()
                    .map(|d| d.id)
                    .collect()
            } else if d.type_id() == WAVETABLE_TYPE_ID {
                descriptors
                    .iter()
                    .map(|d| d.id)
                    .filter(|id| *id != VOICE_LIMIT)
                    .collect()
            } else {
                descriptors.iter().map(|d| d.id).collect()
            };
            Some(Metadata { descriptors, live })
        })
        .as_ref()
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_count(name: &[u8; 128]) -> u32 {
    metadata(name).map_or(0, |m| m.descriptors.len() as u32)
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_param(
    name: &[u8; 128],
    index: u32,
    out: &mut AbiParameterDescriptor,
) -> bool {
    metadata(name).is_some_and(|m| {
        parameters::describe(&m.descriptors, index, out, |id| !m.live.contains(&id))
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_modulation(s: &mut Synth, mask: &AbiInstrumentModulation) {
    if let Synth::Mutable(voices) = s {
        voices.controls.modulation = *mask;
    }
}

struct Controls {
    modulation: AbiInstrumentModulation,
    ids: Vec<ParameterId>,
    values: Vec<ParameterValue>,
    descriptors: Vec<ParameterDescriptor>,
}
impl NativeParameterAutomation for Controls {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids
    }
    fn has_sample_rate_modulation(&self, id: ParameterId) -> bool {
        self.ids
            .binary_search(&id)
            .is_ok_and(|slot| self.modulation[slot / 64] & (1_u64 << (slot % 64)) != 0)
    }
    fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
        self.values
            .get(self.ids.iter().position(|&x| x == id)?)
            .copied()
    }
}
impl Controls {
    fn set(&mut self, e: &AbiParamEvent) -> Option<()> {
        let i = self.ids.iter().position(|x| x.value() == e.parameter_id)?;
        let d = self.descriptors.get(i)?;
        let v = typed(d, e.value)?;
        *self.values.get_mut(i)? = v;
        Some(())
    }
}
fn typed(d: &ParameterDescriptor, value: f32) -> Option<ParameterValue> {
    let v = match d.kind {
        ParameterKind::Float { .. } => ParameterValue::Float(value),
        ParameterKind::Bool if matches!(value, 0. | 1.) => ParameterValue::Bool(value == 1.),
        ParameterKind::Choice { .. } if value >= 0. && value.fract() == 0. => {
            ParameterValue::Choice(value as u32)
        }
        _ => return None,
    };
    d.validate(v).ok()?;
    Some(v)
}
mod sine;

pub enum Synth {
    Analytic(sine::Bank),
    Unbound(WavetableState, u32, &'static [ParameterId]),
    Sampler(sampler::Settings),
    Multisample(multisample::Settings),
    Mutable(Voices),
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_compatible(next: &Synth, old: &Synth) -> bool {
    match (next, old) {
        (Synth::Mutable(a), Synth::Mutable(b)) => {
            a.controls.ids == b.controls.ids && a.runtime.can_copy_history_from(b.runtime.as_ref())
        }
        (Synth::Analytic(_), Synth::Analytic(_))
        | (Synth::Unbound(..), Synth::Unbound(..))
        | (Synth::Sampler(_), Synth::Sampler(_))
        | (Synth::Multisample(_), Synth::Multisample(_)) => true,
        _ => false,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn synth_copy(next: &mut Synth, old: &Synth) {
    match (next, old) {
        (Synth::Mutable(a), Synth::Mutable(b)) => {
            a.runtime.copy_history_from(b.runtime.as_ref());
            a.controls.modulation = b.controls.modulation;
            a.controls.values.copy_from_slice(&b.controls.values);
        }
        (Synth::Analytic(a), Synth::Analytic(b)) => a.copy_history(b),
        _ => {}
    }
}

pub struct Voices {
    event_limit: u32,
    runtime: Box<dyn MutableInstrumentRuntime>,
    gains: Vec<Gain>,
    controls: Controls,
    capacity: u32,
    steals_releasing: bool,
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_new(
    name: &[u8; 128],
    sample_rate: u32,
    hz: &mut [f64; 128],
) -> Option<Box<Synth>> {
    *hz = *TuningTable::neutral().frequencies();
    let d = definition(name)?;
    if d.type_id() == hex_devices::SINE_INSTRUMENT_TYPE_ID {
        return Some(Box::new(Synth::Analytic(sine::Bank::new(sample_rate, hz)?)));
    }
    prepare(
        name,
        sample_rate,
        None,
        &mut 0,
        TuningTable::neutral(),
        None,
    )
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_tune_sine(s: &mut Synth, rate: u32, hz: &[f64; 128]) -> bool {
    let Some(bank) = sine::Bank::new(rate, hz) else {
        return false;
    };
    *s = Synth::Analytic(bank);
    true
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_restore(
    synth: &mut Synth,
    bytes: &[u8; PACKAGE_ABI_MAX_STATE_BYTES as usize],
    len: u32,
) -> bool {
    let Some((version, payload)) = bytes
        .get(..len as usize)
        .and_then(|b| b.split_first_chunk::<4>())
    else {
        return false;
    };
    let version = u32::from_le_bytes(*version);
    if let Synth::Unbound(authored, ..) = synth {
        // The live bank owns all exposed controls. The resource call binds
        // the actual slot. Only cycle size is unique to the setup payload.
        let Ok(setup) = WavetableState::decode_versioned(version, payload) else {
            return false;
        };
        authored.frame_size = setup.frame_size;
        return true;
    }
    sampler::restore(synth, version, payload)
}

#[unsafe(no_mangle)]
pub extern "C" fn synth_prepare(
    name: &[u8; 128],
    sample_rate: u32,
    values: &[f32; PACKAGE_ABI_WIDE_PARAMS as usize],
    count: u32,
    tail: &mut u32,
    hz: &[f64; 128],
    pressure: &AbiPressureRoute,
) -> Option<Box<Synth>> {
    prepare(
        name,
        sample_rate,
        Some(values.get(..count as usize)?),
        tail,
        &TuningTable::new(*hz).ok()?,
        (pressure.source != 0).then_some(pressure),
    )
}
fn prepare(
    name: &[u8; 128],
    sample_rate: u32,
    values: Option<&[f32]>,
    tail: &mut u32,
    tuning: &TuningTable,
    pressure: Option<&AbiPressureRoute>,
) -> Option<Box<Synth>> {
    let d = definition(name)?;
    let meta = metadata(name)?;
    if d.type_id() == MULTISAMPLE_TYPE_ID {
        return multisample::prepare(meta, sample_rate, values, tail);
    }
    if d.type_id() == SAMPLER {
        return sampler::prepare(meta, sample_rate, values, tail);
    }
    let mut state = d.default_state().ok()?;
    if let Some(bank) = values {
        if bank.len() != meta.descriptors.len() {
            return None;
        }
        for (desc, &value) in meta.descriptors.iter().zip(bank) {
            let v = typed(desc, value)?;
            if v != desc.default {
                state = d.patch_parameter(&state, desc.id, v).ok()?;
            }
        }
    }
    if d.type_id() == WAVETABLE_TYPE_ID {
        let authored = WavetableState::from_native(&state).ok()?;
        *tail = table::tail_frames(&authored, sample_rate);
        return Some(Box::new(Synth::Unbound(authored, sample_rate, &meta.live)));
    }
    if let Some(request) = pressure {
        let source = hex_lattice_contract::ModulationSourceId::new(request.source).ok()?;
        let route = if request.parameter == 0 {
            None
        } else {
            let id = ParameterId::new(request.parameter).ok()?;
            let descriptor = *d.descriptors().iter().find(|desc| desc.id == id)?;
            let semantics = d.parameter_semantics_for_state(&state, id).ok()??;
            Some(
                hex_lattice::PreparedPressureRoute::new(
                    descriptor,
                    semantics,
                    request.amount,
                    request.range,
                )
                .ok()?,
            )
        };
        let ctx = DevicePreparationContext {
            sample_rate,
            tuning,
            resources: &EMPTY_DEVICE_RESOURCES,
        };
        let factory = d
            .prepare_instrument(&state, &ctx)
            .ok()?
            .prepare_mutable_note_pressure(source, route)
            .ok()?;
        return build_voices(factory.as_ref(), ctx.resources, &meta.live, tail).map(Box::new);
    }
    voices(
        d,
        &state,
        sample_rate,
        &EMPTY_DEVICE_RESOURCES,
        &meta.live,
        tail,
        tuning,
    )
    .map(Box::new)
}

fn voices(
    d: &dyn NativeInstrumentDefinition,
    state: &hex_lattice_contract::NativeDeviceState,
    sample_rate: u32,
    resources: &dyn DeviceResources,
    live: &[ParameterId],
    tail: &mut u32,
    tuning: &TuningTable,
) -> Option<Synth> {
    let ctx = DevicePreparationContext {
        sample_rate,
        tuning,
        resources,
    };
    let prepared = d.prepare_instrument(state, &ctx).ok()?;
    let factory = if d.type_id() == OPERATOR_TYPE_ID {
        prepared.prepare_mutable_continuation_runtime().ok()??
    } else {
        prepared.prepare_mutable_runtime().ok()??
    };
    build_voices(factory.as_ref(), resources, live, tail)
}

fn build_voices(
    factory: &dyn hex_lattice::PreparedMutableInstrumentRuntime,
    resources: &dyn DeviceResources,
    live: &[ParameterId],
    tail: &mut u32,
) -> Option<Synth> {
    let descriptors = factory.parameter_automation_descriptors().to_vec();
    if descriptors
        .iter()
        .map(|desc| desc.id)
        .ne(live.iter().copied())
    {
        return None;
    }
    *tail = u32::try_from(factory.max_release_tail_frames()).ok()?;
    Some(Synth::Mutable(Voices {
        event_limit: factory.max_events_per_block().min(DENSE_NOTE_LIMIT) as u32,
        runtime: factory.create_runtime_with_resources(resources).ok()?,
        gains: Vec::with_capacity(MAX_OCCURRENCE_GAINS + EXTRA_NOTES),
        controls: Controls {
            modulation: AbiInstrumentModulation::default(),
            ids: descriptors.iter().map(|d| d.id).collect(),
            values: descriptors.iter().map(|d| d.default).collect(),
            descriptors,
        },
        capacity: u32::try_from(factory.max_active_occurrences()).ok()?,
        steals_releasing: factory.steals_releasing_voices(),
    }))
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_free(_synth: Box<Synth>) {}

struct Clock<'a>(&'a AbiInstrumentClock, usize);

impl hex_lattice::NativeInstrumentClock for Clock<'_> {
    fn beat_at_offset(&self, offset: usize) -> Option<u64> {
        let index = self.1.checked_add(offset)?;
        if index > self.0.frames as usize {
            return None;
        }
        self.0
            .beats
            .get(index)
            .copied()
            .filter(|beat| *beat != u64::MAX)
    }

    fn transport_is_running(&self) -> Option<bool> {
        match self.0.transport {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn synth_check_clock(s: &Synth, clock: &AbiInstrumentClock) -> bool {
    // An unbound comparison wavetable is silent and requires no clock.
    if matches!(s, Synth::Unbound(..)) {
        return true;
    }
    let Synth::Mutable(voices) = s else {
        return false;
    };
    voices
        .runtime
        .preflight_clock(
            Some(&Clock(clock, 0)),
            clock.frames as usize,
            &EMPTY_DEVICE_RESOURCES,
        )
        .is_ok()
}

impl Voices {
    fn event(e: &AbiNoteEvent, frame_offset: usize, occurrence_id: u64) -> Option<Event> {
        let value = (e.velocity * 127.).round() as u8;
        Some(match e.kind {
            NOTE_EVENT_ON => Event::NoteOn {
                frame_offset,
                occurrence_id,
                pitch: e.note,
                velocity: value,
            },
            NOTE_EVENT_OFF => Event::NoteOff {
                frame_offset,
                occurrence_id,
            },
            NOTE_EVENT_CC if e.note == NOTE_EVENT_CC_TIMBRE && e.channel >= NOTE_SLOT_COUNT => {
                Event::NoteTimbre {
                    frame_offset,
                    occurrence_id: std::num::NonZeroU64::new(occurrence_id)?,
                    value,
                }
            }
            NOTE_EVENT_CC => Event::ControlChange {
                frame_offset,
                cc: e.note,
                value,
            },
            NOTE_EVENT_PITCH_BEND if e.note == NOTE_EVENT_CHANNEL_WIDE => {
                let v = e.detune_cents / 200.;
                Event::PitchBend {
                    frame_offset,
                    value: (v * if v < 0. { 8192. } else { 8191. }).round() as i16,
                }
            }
            NOTE_EVENT_PRESSURE if e.note == NOTE_EVENT_CHANNEL_WIDE => Event::Expression {
                frame_offset,
                expression: Expression::ChannelPressure(value),
            },
            NOTE_EVENT_PRESSURE => Event::NotePressure {
                frame_offset,
                occurrence_id: std::num::NonZeroU64::new(occurrence_id)?,
                value,
            },
            NOTE_EVENT_PITCH_BEND => Event::NotePitchBend {
                frame_offset,
                occurrence_id: std::num::NonZeroU64::new(occurrence_id)?,
                cents: e.detune_cents as i16,
            },
            _ => return None,
        })
    }

    fn render(
        &mut self,
        block: &mut [[f32; 2]],
        mut params: &[AbiParamEvent],
        mut notes: &[AbiNoteEvent],
        mut ids: &[u64],
        gains: &[Gain],
        automated: bool,
        clock: Option<&AbiInstrumentClock>,
        resources: &dyn DeviceResources,
    ) -> Option<()> {
        block.fill([0.; 2]);
        let mut start = 0;
        let mut events = [Event::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; DENSE_NOTE_LIMIT];
        while start < block.len() {
            while let Some((e, rest)) = params
                .split_first()
                .filter(|(e, _)| e.sample_offset as usize == start)
            {
                self.controls.set(e)?;
                params = rest;
            }
            let end = params
                .first()
                .map_or(block.len(), |e| e.sample_offset as usize);
            if end <= start || end > block.len() {
                return None;
            }
            let mut count = 0;
            while let Some((e, rest)) = notes
                .split_first()
                .filter(|(e, _)| (e.sample_offset as usize) < end)
            {
                let (&id, tail) = ids.split_first()?;
                ids = tail;
                let offset = (e.sample_offset as usize).checked_sub(start)?;
                if e.kind == NOTE_EVENT_ALL_NOTES_OFF && start == 0 && offset == 0 && count == 0 {
                    self.runtime.reset();
                } else {
                    *events.get_mut(count)? = Self::event(e, offset, id)?;
                    count += 1;
                }
                notes = rest;
            }
            let batch = &events[..count];
            self.runtime
                .preflight_events(batch, end - start, resources)
                .ok()?;
            let segment = clock.map(|timing| Clock(timing, start));
            let timing = segment
                .as_ref()
                .map(|c| c as &dyn hex_lattice::NativeInstrumentClock);
            // A split can precede an onset or follow the end of a tail.
            // Supply only gains known to this segment, on original ramp coordinates.
            self.gains.clear();
            if !gains.is_empty() {
                let mut active = [0; MAX_VOICE_IDENTITIES];
                let n = self.runtime.active_occurrence_ids(&mut active).ok()?;
                for gain in gains {
                    let id = gain.occurrence_id();
                    if active[..n].binary_search(&id).is_ok()
                        || batch.iter().any(
                            |e| matches!(e,Event::NoteOn{occurrence_id,..} if *occurrence_id==id),
                        )
                    {
                        self.gains.push(gain.advance_frames(start as u64).ok()?);
                    }
                }
            }
            // Plain playback uses the prepared coefficients. Re-applying the
            // authored bank as automation changes Sampler rounding and smoothing.
            if !automated {
                self.runtime
                    .preflight_occurrence_gains(batch, &self.gains)
                    .ok()?;
                self.runtime.process_block_with_clock_and_occurrence_gains(
                    batch,
                    &mut block[start..end],
                    timing,
                    &self.gains,
                    resources,
                );
                start = end;
                continue;
            }
            let automation = self.runtime.parameter_automation()?;
            automation
                .preflight(
                    batch,
                    end - start,
                    timing,
                    &self.gains,
                    &self.controls,
                    resources,
                )
                .ok()?;
            automation.process(
                batch,
                &mut block[start..end],
                timing,
                &self.gains,
                &self.controls,
                resources,
            );
            start = end;
        }
        (params.is_empty() && notes.is_empty()).then_some(())
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_event_limit(s: &Synth) -> u32 {
    match s {
        Synth::Mutable(v) => v.event_limit,
        _ => DENSE_NOTE_LIMIT as u32,
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_status(s: &Synth, out: &mut AbiVoiceStatus) -> bool {
    let count = match s {
        Synth::Mutable(v) => {
            out.capacity = v.capacity;
            out.steals_releasing = u32::from(v.steals_releasing);
            let Ok(n) = v.runtime.active_occurrence_ids(&mut out.ids) else {
                return false;
            };
            n
        }
        Synth::Analytic(bank) => {
            out.capacity = 64;
            out.steals_releasing = 1;
            bank.active_ids(&mut out.ids)
        }
        Synth::Unbound(authored, ..) => {
            out.capacity = u32::from(authored.voice_limit);
            out.steals_releasing = 1;
            0
        }
        _ => {
            out.capacity = 64;
            0
        }
    };
    out.count = count as u32;
    true
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_render(
    s: &mut Synth,
    audio: &mut [[f32; 2]; 512],
    frames: u32,
    params: &[AbiParamEvent; PACKAGE_ABI_WIDE_PARAMS as usize],
    np: u32,
    notes: &[AbiNoteEvent; DENSE_NOTE_LIMIT],
    nn: u32,
    flags: u32,
    sources: &[Option<&table::Source>; 64],
    count: u32,
    tail: &mut u32,
    hz: &[f64; 128],
    clock: Option<&AbiInstrumentClock>,
    ids: &[u64; DENSE_NOTE_LIMIT],
    raw: &AbiGainBatch,
    gain_offset: u64,
    extra: &AbiDenseNotes,
) -> bool {
    let (Some(block), Some(params), Some(notes)) = (
        audio.get_mut(..frames as usize),
        params.get(..np as usize),
        notes.get(..nn as usize),
    ) else {
        return false;
    };
    let Some(sources) = sources.get(..count as usize) else {
        return false;
    };
    let automated = raw.automated != 0;
    let Some(raw) = raw.gains.get(..raw.count as usize) else {
        return false;
    };
    let Some(extra) = extra.gains.get(..extra.gain_count as usize) else {
        return false;
    };
    if !extra.is_empty() && raw.len() != MAX_OCCURRENCE_GAINS {
        return false;
    }
    let mut decoded;
    let gains = if let Some(&first) = raw.first() {
        let Ok(seed) = Gain::try_from(first) else {
            return false;
        };
        decoded = [seed; MAX_OCCURRENCE_GAINS + EXTRA_NOTES];
        for (dst, &g) in decoded.iter_mut().zip(raw.iter().chain(extra)) {
            let Ok(value) = Gain::try_from(g).and_then(|v| v.advance_frames(gain_offset)) else {
                return false;
            };
            *dst = value;
        }
        &decoded[..raw.len() + extra.len()]
    } else {
        &[][..]
    };
    let mut render = |resources: &dyn DeviceResources| {
        if flags == PROCESS_PREPARE_RESOURCES {
            block.fill([0.; 2]);
            if resources.is_empty() {
                return matches!(
                    s,
                    Synth::Sampler(_) | Synth::Multisample(_) | Synth::Unbound(..)
                );
            }
            let Ok(tuning) = TuningTable::new(*hz) else {
                return false;
            };
            let next = match s {
                Synth::Sampler(settings) => settings.bind(resources, tail, &tuning),
                Synth::Multisample(settings) => settings.bind(resources, &tuning),
                Synth::Unbound(authored, rate, live) => {
                    table::bind(authored, *rate, live, resources, &tuning)
                }
                _ => None,
            };
            let Some(next) = next else { return false };
            *s = next;
            return true;
        }
        match s {
            Synth::Unbound(..) | Synth::Sampler(_) | Synth::Multisample(_) => {
                block.fill([0.; 2]);
                (flags == 0 || flags == PROCESS_RESET) && resources.is_empty()
            }
            Synth::Analytic(bank) => {
                params.is_empty()
                    && bank
                        .render(block, notes, &ids[..notes.len()], gains, flags)
                        .is_some()
            }
            Synth::Mutable(voices) => {
                if flags == PROCESS_RESET {
                    // Start cold at the first real frame. A dummy reset frame
                    // would start the carrier smoother at its authored value.
                    voices.runtime.reset();
                }
                (flags == 0 || flags == PROCESS_RESET)
                    && voices
                        .render(
                            block,
                            params,
                            notes,
                            &ids[..notes.len()],
                            gains,
                            automated,
                            clock,
                            resources,
                        )
                        .is_some()
            }
        }
    };
    match sources {
        [] => render(&EMPTY_DEVICE_RESOURCES),
        [Some(src)] => src
            .view()
            .is_some_and(|view| render(&BorrowedDeviceResources(&[view]))),
        _ => multisample::with_sources(sources, render).unwrap_or(false),
    }
}
