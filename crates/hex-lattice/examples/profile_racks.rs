//! Release microbenchmark for `hex-lattice` `DrumRackRuntime` and `InstrumentRackRuntime`.
//!
//! Run with:
//! `cargo run --release -p hex-lattice --example profile_racks`

use hex_lattice::{
    DevicePreparationContext, DeviceResources, EMPTY_DEVICE_RESOURCES, MutableInstrumentRuntime,
    NativeDeviceDefinition, NativeDeviceRegistry, NativeInstrumentDefinition,
    NativeInstrumentEvent, NativeInstrumentOccurrenceGain, NativeInstrumentRegistry,
    NativeInstrumentRuntimeError, NativeProcessorRuntime, PreparedAnalyticNote,
    PreparedMutableInstrumentRuntime, PreparedNativeInstrument, PreparedNativeProcessor,
    ProcessorChainOwner, StereoFrame, StereoMatrix, TuningTable, audio_rack::AudioRackBranchSpec,
    audio_rack::AudioRackDeviceSpec, audio_rack::AudioRackLimits, audio_rack::AudioRackRuntime,
    audio_rack::AudioRackSpec, drum_rack::DrumRackDefinition, drum_rack::DrumRackPadSpec,
    drum_rack::DrumRackSpec, instrument_rack::InstrumentRackBranchSpec,
    instrument_rack::InstrumentRackDefinition, instrument_rack::InstrumentRackOverlapPolicy,
    instrument_rack::InstrumentRackSpec, instrument_rack::InstrumentRackZone,
    multi_output::MultiOutputInstrumentRuntime, multi_output::NativeOutputPortId,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterValue,
};
use std::any::Any;
use std::hint::black_box;
use std::num::{NonZeroU8, NonZeroU64};
use std::time::{Duration, Instant};

const SAMPLE_RATE: u32 = 48_000;
const BLOCK_SIZE: usize = 256;
const BENCH_SYNTH_TYPE: DeviceTypeId = DeviceTypeId::from_static("bench.rack.synth");
const BENCH_LATENCY_FX_TYPE: DeviceTypeId = DeviceTypeId::from_static("bench.rack.latency_fx");
const BENCH_GAIN_FX_TYPE: DeviceTypeId = DeviceTypeId::from_static("bench.rack.gain_fx");

struct BenchLatencyFxDef;
struct BenchLatencyFxPrepared(u32);
struct BenchLatencyFxRuntime {
    buf: Vec<StereoFrame>,
    next: usize,
}

impl NativeDeviceMetadata for BenchLatencyFxDef {
    fn type_id(&self) -> DeviceTypeId {
        BENCH_LATENCY_FX_TYPE
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        NativeDeviceState::new(BENCH_LATENCY_FX_TYPE, 1, 256_u32.to_le_bytes().to_vec())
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
        Err(DeviceContractError::UnknownParameter)
    }
    fn patch_parameter(
        &self,
        _: &NativeDeviceState,
        _: ParameterId,
        _: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        Err(DeviceContractError::UnknownParameter)
    }
}

impl NativeDeviceDefinition for BenchLatencyFxDef {
    fn prepare_matrix(&self, _: &NativeDeviceState) -> Result<StereoMatrix, DeviceContractError> {
        StereoMatrix::new([[1.0, 0.0], [0.0, 1.0]])
            .map_err(|_| DeviceContractError::InvalidParameterValue)
    }
    fn prepare_processor(
        &self,
        state: &NativeDeviceState,
        _: &DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn PreparedNativeProcessor>>, DeviceContractError> {
        let bytes: [u8; 4] = state
            .payload()
            .try_into()
            .map_err(|_| DeviceContractError::MalformedState)?;
        Ok(Some(Box::new(BenchLatencyFxPrepared(u32::from_le_bytes(
            bytes,
        )))))
    }
}

impl PreparedNativeProcessor for BenchLatencyFxPrepared {
    fn runtime_version(&self) -> u32 {
        1
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.0)
    }
    fn declared_runtime_bytes(&self) -> usize {
        std::mem::size_of::<BenchLatencyFxRuntime>()
            + (self.0 as usize) * std::mem::size_of::<StereoFrame>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(BenchLatencyFxRuntime {
            buf: vec![[0.0; 2]; self.0 as usize],
            next: 0,
        })
    }
}

impl NativeProcessorRuntime for BenchLatencyFxRuntime {
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn DeviceResources) {
        let len = self.buf.len();
        if len == 0 {
            return;
        }
        let mut next = self.next;
        for f in frames {
            let out = self.buf[next];
            self.buf[next] = *f;
            next += 1;
            if next == len {
                next = 0;
            }
            *f = out;
        }
        self.next = next;
    }
    fn reset(&mut self) {
        self.buf.fill([0.0; 2]);
        self.next = 0;
    }
    fn is_quiescent(&self) -> bool {
        self.buf.iter().all(|f| f[0] == 0.0 && f[1] == 0.0)
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|p| p.buf.len() == self.buf.len())
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        if let Some(p) = previous.as_any().downcast_ref::<Self>()
            && p.buf.len() == self.buf.len()
        {
            self.buf.copy_from_slice(&p.buf);
            self.next = p.next;
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct BenchGainFxDef;
impl NativeDeviceMetadata for BenchGainFxDef {
    fn type_id(&self) -> DeviceTypeId {
        BENCH_GAIN_FX_TYPE
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        NativeDeviceState::new(BENCH_GAIN_FX_TYPE, 1, 0.75_f32.to_le_bytes().to_vec())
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
        Err(DeviceContractError::UnknownParameter)
    }
    fn patch_parameter(
        &self,
        _: &NativeDeviceState,
        _: ParameterId,
        _: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        Err(DeviceContractError::UnknownParameter)
    }
}
impl NativeDeviceDefinition for BenchGainFxDef {
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        let bytes: [u8; 4] = state
            .payload()
            .try_into()
            .map_err(|_| DeviceContractError::MalformedState)?;
        let g = f32::from_le_bytes(bytes);
        StereoMatrix::new([[g, 0.0], [0.0, g]])
            .map_err(|_| DeviceContractError::InvalidParameterValue)
    }
}

fn synth_state(level: f32, latency: u32) -> NativeDeviceState {
    let mut bytes = Vec::with_capacity(8);
    bytes.extend_from_slice(&level.to_le_bytes());
    bytes.extend_from_slice(&latency.to_le_bytes());
    NativeDeviceState::new(BENCH_SYNTH_TYPE, 1, bytes).expect("synth state")
}

struct BenchSynthDef;
struct BenchSynthPrepared {
    level: f32,
    latency: u32,
}

#[derive(Clone, Copy, Default)]
struct Voice {
    id: u64,
    amp: f32,
}

struct BenchSynthRuntime {
    level: f32,
    latency: u32,
    voices: [Voice; 16],
    active: usize,
}

impl NativeDeviceMetadata for BenchSynthDef {
    fn type_id(&self) -> DeviceTypeId {
        BENCH_SYNTH_TYPE
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        Ok(synth_state(1.0, 0))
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
        Err(DeviceContractError::UnknownParameter)
    }
    fn patch_parameter(
        &self,
        _: &NativeDeviceState,
        _: ParameterId,
        _: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        Err(DeviceContractError::UnknownParameter)
    }
}

impl NativeInstrumentDefinition for BenchSynthDef {
    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        context.validate_for(state)?;
        let b = state.payload();
        let level = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let latency = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
        Ok(Box::new(BenchSynthPrepared { level, latency }))
    }
}

impl PreparedNativeInstrument for BenchSynthPrepared {
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.latency)
    }
    fn prepare_note(&self, _: u8, _: u8) -> Result<PreparedAnalyticNote, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_mutable_runtime(
        &self,
    ) -> Result<Option<Box<dyn PreparedMutableInstrumentRuntime>>, DeviceContractError> {
        Ok(Some(Box::new(BenchSynthPrepared {
            level: self.level,
            latency: self.latency,
        })))
    }
}

impl PreparedMutableInstrumentRuntime for BenchSynthPrepared {
    fn runtime_version(&self) -> u32 {
        1
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.latency)
    }
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }
    fn supports_occurrence_gain(&self) -> bool {
        true
    }
    fn max_active_occurrences(&self) -> usize {
        16
    }
    fn max_events_per_block(&self) -> usize {
        259
    }
    fn max_release_tail_frames(&self) -> u64 {
        0
    }
    fn declared_twin_bytes(&self) -> usize {
        std::mem::size_of::<BenchSynthRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        Box::new(BenchSynthRuntime {
            level: self.level,
            latency: self.latency,
            voices: [Voice::default(); 16],
            active: 0,
        })
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl MutableInstrumentRuntime for BenchSynthRuntime {
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }
    fn supports_occurrence_gain(&self) -> bool {
        true
    }
    fn active_occurrence_ids(
        &self,
        output: &mut [u64],
    ) -> Result<usize, NativeInstrumentRuntimeError> {
        let n = self.active.min(output.len());
        for (dst, voice) in output.iter_mut().zip(&self.voices[..n]) {
            *dst = voice.id;
        }
        output[..n].sort_unstable();
        Ok(n)
    }
    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        _: usize,
        _: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if events.len() > 259 {
            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
        }
        Ok(())
    }
    fn preflight_occurrence_gains(
        &self,
        _: &[NativeInstrumentEvent],
        _: &[NativeInstrumentOccurrenceGain],
    ) -> Result<(), NativeInstrumentRuntimeError> {
        Ok(())
    }
    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        resources: &dyn DeviceResources,
    ) {
        self.process_block_with_clock_and_occurrence_gains(events, frames, None, &[], resources);
    }
    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _: Option<&dyn hex_lattice::NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        _: &dyn DeviceResources,
    ) {
        if events.is_empty() && self.active == 0 {
            return;
        }
        let mut cursor = 0;
        for (i, frame) in frames.iter_mut().enumerate() {
            while cursor < events.len() && events[cursor].frame_offset() == i {
                match events[cursor] {
                    NativeInstrumentEvent::NoteOn {
                        occurrence_id,
                        pitch,
                        velocity,
                        ..
                    } => {
                        if self.active < self.voices.len() {
                            self.voices[self.active] = Voice {
                                id: occurrence_id,
                                amp: self.level
                                    * (f32::from(pitch) * 0.01)
                                    * (f32::from(velocity) / 127.0),
                            };
                            self.active += 1;
                        }
                    }
                    NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                        if let Some(pos) = self.voices[..self.active]
                            .iter()
                            .position(|v| v.id == occurrence_id)
                        {
                            self.active -= 1;
                            self.voices[pos] = self.voices[self.active];
                        }
                    }
                    _ => {}
                }
                cursor += 1;
            }
            let mut sum = 0.0_f32;
            for v in &self.voices[..self.active] {
                let g = gains
                    .iter()
                    .find(|g| g.occurrence_id() == v.id)
                    .map_or(1.0_f32, |g| g.value_at_offset(i as u64) as f32);
                sum += v.amp * g;
            }
            frame[0] += sum;
            frame[1] += sum;
        }
    }
    fn reset(&mut self) {
        self.active = 0;
    }
    fn is_quiescent(&self) -> bool {
        self.active == 0
    }
    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|p| p.latency == self.latency)
    }
    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        if let Some(p) = previous.as_any().downcast_ref::<Self>() {
            self.voices = p.voices;
            self.active = p.active;
        }
    }
    fn fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn fnv1a_frames(frames: &[StereoFrame]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &[l, r] in frames {
        for b in l.to_bits().to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        for b in r.to_bits().to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

fn bench(warmup: usize, iters: usize, mut run: impl FnMut()) -> (f64, f64) {
    for _ in 0..warmup {
        run();
    }
    let mut best = Duration::MAX;
    let mut total = Duration::ZERO;
    for _ in 0..iters {
        let t0 = Instant::now();
        run();
        let dt = t0.elapsed();
        best = best.min(dt);
        total += dt;
    }
    (
        best.as_secs_f64() * 1e9,
        (total.as_secs_f64() * 1e9) / (iters as f64),
    )
}

fn report(name: &str, (best_ns, avg_ns): (f64, f64), hash: u64) {
    println!("{name:28} best={best_ns:9.1} ns/op  avg={avg_ns:9.1} ns/op  hash={hash:#018x}");
}

fn main() {
    let defs: [&dyn NativeInstrumentDefinition; 1] = [&BenchSynthDef];
    let registry = NativeInstrumentRegistry::new(&defs).expect("registry");
    let tuning = TuningTable::default();
    let context = DevicePreparationContext {
        sample_rate: SAMPLE_RATE,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };

    // Build 16-pad Drum Rack: pad 0 has 64-frame latency so pads 1..15 have 64-frame compensation delays.
    let pads: Vec<DrumRackPadSpec> = (0..16_u8)
        .map(|i| DrumRackPadSpec {
            effects: Vec::new(),
            soloed: false,
            color: 0,
            pad_id: NonZeroU64::new(u64::from(i) + 1).expect("pad id"),
            device_id: NonZeroU64::new(u64::from(i) + 100).expect("device id"),
            name: format!("pad {i}"),
            receive_note: 36 + i,
            play_note: 60 + i,
            choke_group: if i == 6 || i == 8 {
                NonZeroU8::new(1)
            } else {
                None
            },
            gain: 0.85,
            muted: false,
            output_port: if i % 4 == 0 {
                NativeOutputPortId::AUX_STEREO
            } else {
                NativeOutputPortId::MAIN_STEREO
            },
            state: Some(synth_state(0.5, if i == 0 { 64 } else { 0 })),
        })
        .collect();
    let drum_spec = DrumRackSpec {
        rack_id: NonZeroU64::new(1).expect("rack id"),
        gain: 1.0,
        pads,
    };
    let drum_state = drum_spec.encode_state().expect("encode drum");
    let drum_def = DrumRackDefinition::new(&registry).expect("drum def");
    let drum_prepared = drum_def
        .prepare_instrument(&drum_state, &context)
        .expect("prepare drum");
    let drum_factory = drum_prepared
        .prepare_mutable_runtime()
        .expect("drum mutable")
        .expect("some factory");
    let mut drum_idle = drum_factory.create_runtime();
    let mut drum_active = drum_factory.create_runtime();

    let drum_multi_prepared = drum_def
        .prepare_multi_output_runtime(&drum_state, &context, None)
        .expect("prepare drum multi");
    let mut drum_multi = drum_multi_prepared.create_runtime();

    // Build 2-branch Instrument Rack (branch 1 latency=64 -> branch 0 has 64-frame delay; crossfade zone).
    let inst_spec = InstrumentRackSpec {
        rack_id: NonZeroU64::new(2).expect("rack id"),
        overlap_policy: InstrumentRackOverlapPolicy::Layer,
        branches: [
            InstrumentRackBranchSpec {
                branch_id: NonZeroU64::new(1).expect("b1"),
                device_id: NonZeroU64::new(201).expect("d1"),
                gain: 0.9,
                bypassed: false,
                zone: InstrumentRackZone {
                    key_low: 0,
                    key_fade_low: 0,
                    key_fade_high: 64,
                    key_high: 84,
                    vel_low: 1,
                    vel_fade_low: 1,
                    vel_fade_high: 127,
                    vel_high: 127,
                },
                state: Some(synth_state(0.6, 0)),
            },
            InstrumentRackBranchSpec {
                branch_id: NonZeroU64::new(2).expect("b2"),
                device_id: NonZeroU64::new(202).expect("d2"),
                gain: 0.8,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: Some(synth_state(0.5, 64)),
            },
        ],
    };
    let inst_state = inst_spec.encode_state().expect("encode inst");
    let inst_def = InstrumentRackDefinition::new(registry).expect("inst def");
    let inst_prepared = inst_def
        .prepare_instrument(&inst_state, &context)
        .expect("prepare inst");
    let inst_factory = inst_prepared
        .prepare_mutable_runtime()
        .expect("inst mutable")
        .expect("some factory");
    let mut inst_idle = inst_factory.create_runtime();
    let mut inst_active = inst_factory.create_runtime();

    let mut buf = [[0.0_f32; 2]; BLOCK_SIZE];

    let t = bench(200, 10_000, || {
        buf.fill([0.0; 2]);
        drum_idle
            .preflight_events(&[], BLOCK_SIZE, &EMPTY_DEVICE_RESOURCES)
            .expect("preflight");
        drum_idle.process_block(&[], &mut buf, &EMPTY_DEVICE_RESOURCES);
        black_box(&buf);
    });
    report("drum_rack_16p_idle", t, fnv1a_frames(&buf));

    let ev_on = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 36,
            velocity: 110,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 32,
            occurrence_id: 2,
            pitch: 42,
            velocity: 95,
        },
    ];
    let ev_choke = [NativeInstrumentEvent::NoteOn {
        frame_offset: 16,
        occurrence_id: 3,
        pitch: 44,
        velocity: 100,
    }];
    let ev_off = [
        NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 2,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 64,
            occurrence_id: 3,
        },
    ];

    let mut drum_blocks = [[[0.0_f32; 2]; BLOCK_SIZE]; 4];
    let t = bench(100, 3_000, || {
        drum_active.reset();
        for (slot, events) in
            drum_blocks
                .iter_mut()
                .zip([&ev_on[..], &[], &ev_choke[..], &ev_off[..]])
        {
            slot.fill([0.0; 2]);
            drum_active
                .preflight_events(events, BLOCK_SIZE, &EMPTY_DEVICE_RESOURCES)
                .expect("preflight");
            drum_active.process_block(events, slot, &EMPTY_DEVICE_RESOURCES);
            black_box(slot);
        }
    });
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for block in &drum_blocks {
        h ^= fnv1a_frames(block);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    report("drum_rack_16p_active_4blk", t, h);

    let mut multi_main = [[[0.0_f32; 2]; BLOCK_SIZE]; 4];
    let mut multi_aux = [[[0.0_f32; 2]; BLOCK_SIZE]; 4];
    let t = bench(100, 3_000, || {
        MultiOutputInstrumentRuntime::reset(&mut drum_multi);
        for (i, events) in [&ev_on[..], &[], &ev_choke[..], &ev_off[..]]
            .into_iter()
            .enumerate()
        {
            MultiOutputInstrumentRuntime::preflight_events(
                &drum_multi,
                events,
                BLOCK_SIZE,
                &EMPTY_DEVICE_RESOURCES,
            )
            .expect("preflight");
            let mut outs: [&mut [StereoFrame]; 2] = [&mut multi_main[i][..], &mut multi_aux[i][..]];
            drum_multi
                .process_block_multi_output(events, &mut outs, None, &EMPTY_DEVICE_RESOURCES)
                .expect("multi");
            black_box(&multi_main[i]);
            black_box(&multi_aux[i]);
        }
    });
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for i in 0..4 {
        h ^= fnv1a_frames(&multi_main[i]) ^ fnv1a_frames(&multi_aux[i]);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    report("drum_rack_16p_multi_4blk", t, h);

    let t = bench(200, 10_000, || {
        buf.fill([0.0; 2]);
        inst_idle
            .preflight_events(&[], BLOCK_SIZE, &EMPTY_DEVICE_RESOURCES)
            .expect("preflight");
        inst_idle.process_block(&[], &mut buf, &EMPTY_DEVICE_RESOURCES);
        black_box(&buf);
    });
    report("inst_rack_2b_idle", t, fnv1a_frames(&buf));

    let inst_on = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 10,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 16,
            occurrence_id: 11,
            pitch: 72,
            velocity: 90,
        },
    ];
    let inst_off = [
        NativeInstrumentEvent::NoteOff {
            frame_offset: 32,
            occurrence_id: 10,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 64,
            occurrence_id: 11,
        },
    ];

    let mut inst_blocks = [[[0.0_f32; 2]; BLOCK_SIZE]; 4];
    let t = bench(100, 3_000, || {
        inst_active.reset();
        for (slot, events) in inst_blocks
            .iter_mut()
            .zip([&inst_on[..], &[], &[], &inst_off[..]])
        {
            slot.fill([0.0; 2]);
            inst_active
                .preflight_events(events, BLOCK_SIZE, &EMPTY_DEVICE_RESOURCES)
                .expect("preflight");
            inst_active.process_block(events, slot, &EMPTY_DEVICE_RESOURCES);
            black_box(slot);
        }
    });
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for block in &inst_blocks {
        h ^= fnv1a_frames(block);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    report("inst_rack_2b_active_4blk", t, h);

    // Build 2-branch AudioRack (branch 0: 256-frame latency; branch 1: gain 0.75 -> 256-frame PDC).
    let fx_defs: [&dyn NativeDeviceDefinition; 2] = [&BenchLatencyFxDef, &BenchGainFxDef];
    let fx_reg = NativeDeviceRegistry::new(&fx_defs).expect("fx registry");
    let make_audio_rack = |bypassed: bool| {
        let spec = AudioRackSpec {
            rack_id: NonZeroU64::new(3).expect("id"),
            sample_rate: SAMPLE_RATE,
            bypassed,
            branches: [
                AudioRackBranchSpec {
                    branch_id: NonZeroU64::new(301).expect("b1"),
                    gain: 0.7,
                    muted: false,
                    devices: vec![AudioRackDeviceSpec {
                        device_id: NonZeroU64::new(401).expect("d1"),
                        state: NativeDeviceState::new(
                            BENCH_LATENCY_FX_TYPE,
                            1,
                            256_u32.to_le_bytes().to_vec(),
                        )
                        .expect("lat state"),
                        bypassed: false,
                    }],
                },
                AudioRackBranchSpec {
                    branch_id: NonZeroU64::new(302).expect("b2"),
                    gain: 0.6,
                    muted: false,
                    devices: vec![AudioRackDeviceSpec {
                        device_id: NonZeroU64::new(402).expect("d2"),
                        state: NativeDeviceState::new(
                            BENCH_GAIN_FX_TYPE,
                            1,
                            0.75_f32.to_le_bytes().to_vec(),
                        )
                        .expect("gain state"),
                        bypassed: false,
                    }],
                },
            ],
            macros: Vec::new(),
            variations: Vec::new(),
        };
        AudioRackRuntime::prepare_on_control(
            ProcessorChainOwner::Main,
            &spec,
            &fx_reg,
            AudioRackLimits::default(),
        )
        .expect("prepare audio rack")
    };

    let mut audio_bypass = make_audio_rack(true);
    let mut audio_idle = make_audio_rack(false);
    let mut audio_active = make_audio_rack(false);
    let signal: [StereoFrame; BLOCK_SIZE] = std::array::from_fn(|i| {
        let t = i as f32 * 0.07;
        [t.sin() * 0.5, t.cos() * 0.4]
    });

    let t = bench(200, 10_000, || {
        buf = signal;
        audio_bypass.begin_block();
        audio_bypass.process_block(&mut buf).expect("bypass");
        audio_bypass.commit_block();
        black_box(&buf);
    });
    report("audio_rack_2b_bypass", t, fnv1a_frames(&buf));

    let t = bench(200, 10_000, || {
        buf.fill([0.0; 2]);
        audio_idle.begin_block();
        audio_idle.process_block(&mut buf).expect("idle");
        audio_idle.commit_block();
        black_box(&buf);
    });
    report("audio_rack_2b_idle", t, fnv1a_frames(&buf));

    let t = bench(200, 10_000, || {
        buf = signal;
        audio_active.begin_block();
        audio_active.process_block(&mut buf).expect("active");
        audio_active.commit_block();
        black_box(&buf);
    });
    report("audio_rack_2b_active", t, fnv1a_frames(&buf));
}
