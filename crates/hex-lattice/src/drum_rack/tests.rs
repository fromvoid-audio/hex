use super::*;
use crate::{
    BorrowedDeviceResources, DeviceResourceIdentity, DeviceResourcePcm, EMPTY_DEVICE_RESOURCES,
    TuningTable, instrument_rack::InstrumentRackBranchSpec, instrument_rack::InstrumentRackSpec,
    instrument_rack::InstrumentRackZone,
};
use std::num::{NonZeroU8, NonZeroU64};

const TEST_PAD_SYNTH_TYPE: DeviceTypeId = DeviceTypeId::from_static("test.drum.pad.synth");
const TEST_PAD_SAMPLE_TYPE: DeviceTypeId = DeviceTypeId::from_static("test.drum.pad.sample");

fn id(v: u64) -> NonZeroU64 {
    NonZeroU64::new(v).unwrap()
}

fn choke(v: u8) -> Option<NonZeroU8> {
    NonZeroU8::new(v)
}

fn synth_state(level: f32, latency: u32) -> NativeDeviceState {
    let mut bytes = Vec::with_capacity(8);
    bytes.extend_from_slice(&level.to_le_bytes());
    bytes.extend_from_slice(&latency.to_le_bytes());
    NativeDeviceState::new(TEST_PAD_SYNTH_TYPE, 1, bytes).unwrap()
}

fn sample_pad_state(asset_key: u64) -> NativeDeviceState {
    NativeDeviceState::new(TEST_PAD_SAMPLE_TYPE, 1, vec![1])
        .unwrap()
        .with_asset_references(vec![DeviceAssetReference {
            slot: DeviceAssetSlot::new(1).unwrap(),
            asset: DeviceAssetKey::new(asset_key).unwrap(),
        }])
        .unwrap()
}

/// Deterministic polyphonic test pad instrument whose output is
/// `level * (pitch / 100.0) * (velocity / 127.0)` per active voice.
struct TestPadSynthDef;

struct TestPadSynthPrepared {
    level: f32,
    latency: u32,
}

#[derive(Clone, Copy)]
struct ActivePadVoice {
    occurrence_id: u64,
    amplitude: f32,
}

struct TestPadSynthRuntime {
    level: f32,
    latency: u32,
    voices: [Option<ActivePadVoice>; 16],
}

impl NativeDeviceMetadata for TestPadSynthDef {
    fn type_id(&self) -> DeviceTypeId {
        TEST_PAD_SYNTH_TYPE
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

impl NativeInstrumentDefinition for TestPadSynthDef {
    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        context.validate_for(state)?;
        let bytes = state.payload();
        if bytes.len() != 8 {
            return Err(DeviceContractError::MalformedState);
        }
        let level = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let latency = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        Ok(Box::new(TestPadSynthPrepared { level, latency }))
    }
}

impl PreparedNativeInstrument for TestPadSynthPrepared {
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.latency)
    }
    fn prepare_note(&self, _: u8, _: u8) -> Result<PreparedAnalyticNote, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_mutable_runtime(
        &self,
    ) -> Result<Option<Box<dyn PreparedMutableInstrumentRuntime>>, DeviceContractError> {
        Ok(Some(Box::new(TestPadSynthPrepared {
            level: self.level,
            latency: self.latency,
        })))
    }
}

impl PreparedMutableInstrumentRuntime for TestPadSynthPrepared {
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }
    fn supports_occurrence_gain(&self) -> bool {
        true
    }
    fn steals_releasing_voices(&self) -> bool {
        false
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.latency)
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_twin_bytes(&self) -> usize {
        std::mem::size_of::<TestPadSynthRuntime>()
    }
    fn max_events_per_block(&self) -> usize {
        64
    }
    fn max_active_occurrences(&self) -> usize {
        16
    }
    fn max_release_tail_frames(&self) -> u64 {
        0
    }
    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        Box::new(TestPadSynthRuntime {
            level: self.level,
            latency: self.latency,
            voices: [None; 16],
        })
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl MutableInstrumentRuntime for TestPadSynthRuntime {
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
        let mut count = 0_usize;
        for voice in self.voices.iter().flatten() {
            if count >= output.len() {
                return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
            }
            output[count] = voice.occurrence_id;
            count += 1;
        }
        output[..count].sort_unstable();
        Ok(count)
    }
    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        _: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if events.len() > 64 {
            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
        }
        let mut active = [0_u64; 16];
        let mut active_len = 0_usize;
        for v in self.voices.iter().flatten() {
            active[active_len] = v.occurrence_id;
            active_len += 1;
        }
        for &ev in events {
            if ev.frame_offset() >= frame_count {
                return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
            }
            match ev {
                NativeInstrumentEvent::NoteOn { occurrence_id, .. } => {
                    if !active[..active_len].contains(&occurrence_id) {
                        if active_len >= active.len() {
                            return Err(
                                NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded,
                            );
                        }
                        active[active_len] = occurrence_id;
                        active_len += 1;
                    }
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    let Some(pos) = active[..active_len]
                        .iter()
                        .position(|&id| id == occurrence_id)
                    else {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    };
                    active[pos] = active[active_len - 1];
                    active_len -= 1;
                }
                _ => {}
            }
        }
        Ok(())
    }
    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _: &dyn DeviceResources,
    ) {
        let mut ev_idx = 0_usize;
        for (frame_idx, out) in frames.iter_mut().enumerate() {
            while ev_idx < events.len() && events[ev_idx].frame_offset() == frame_idx {
                match events[ev_idx] {
                    NativeInstrumentEvent::NoteOn {
                        occurrence_id,
                        pitch,
                        velocity,
                        ..
                    } => {
                        let amp =
                            self.level * (f32::from(pitch) / 100.0) * (f32::from(velocity) / 127.0);
                        if let Some(slot) = self.voices.iter_mut().find(|v| v.is_none()) {
                            *slot = Some(ActivePadVoice {
                                occurrence_id,
                                amplitude: amp,
                            });
                        }
                    }
                    NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                        for slot in &mut self.voices {
                            if slot.is_some_and(|v| v.occurrence_id == occurrence_id) {
                                *slot = None;
                            }
                        }
                    }
                    _ => {}
                }
                ev_idx += 1;
            }
            let mut sum = 0.0_f32;
            for v in self.voices.iter().flatten() {
                sum += v.amplitude;
            }
            out[0] += sum;
            out[1] += sum;
        }
    }
    fn reset(&mut self) {
        self.voices.fill(None);
    }
    fn is_quiescent(&self) -> bool {
        self.voices.iter().all(Option::is_none)
    }
    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|o| o.level.to_bits() == self.level.to_bits() && o.latency == self.latency)
    }
    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        if let Some(other) = previous.as_any().downcast_ref::<Self>() {
            self.voices = other.voices;
        }
    }
    fn fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Sample-backed test pad requiring `DeviceAssetSlot::new(1)` from `DeviceResources`.
struct TestSamplePadDef;

struct TestSamplePadPrepared {
    identity: DeviceResourceIdentity,
}

struct TestSamplePadRuntime {
    identity: DeviceResourceIdentity,
    active: Option<(u64, usize)>,
}

impl NativeDeviceMetadata for TestSamplePadDef {
    fn type_id(&self) -> DeviceTypeId {
        TEST_PAD_SAMPLE_TYPE
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        Ok(NativeDeviceState::new(TEST_PAD_SAMPLE_TYPE, 1, vec![1]).unwrap())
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

impl NativeInstrumentDefinition for TestSamplePadDef {
    fn supports_asset_resources(&self) -> bool {
        true
    }

    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        context.validate_for(state)?;
        let slot = DeviceAssetSlot::new(1)?;
        let view = context
            .resources
            .slot(slot)
            .ok_or(DeviceContractError::AssetResourcesUnavailable)?;
        Ok(Box::new(TestSamplePadPrepared {
            identity: view.identity,
        }))
    }
}

impl PreparedNativeInstrument for TestSamplePadPrepared {
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn prepare_note(&self, _: u8, _: u8) -> Result<PreparedAnalyticNote, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_mutable_runtime(
        &self,
    ) -> Result<Option<Box<dyn PreparedMutableInstrumentRuntime>>, DeviceContractError> {
        Ok(Some(Box::new(TestSamplePadPrepared {
            identity: self.identity,
        })))
    }
}

impl PreparedMutableInstrumentRuntime for TestSamplePadPrepared {
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }
    fn supports_occurrence_gain(&self) -> bool {
        true
    }
    fn steals_releasing_voices(&self) -> bool {
        false
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_twin_bytes(&self) -> usize {
        std::mem::size_of::<TestSamplePadRuntime>()
    }
    fn max_events_per_block(&self) -> usize {
        64
    }
    fn max_active_occurrences(&self) -> usize {
        8
    }
    fn max_release_tail_frames(&self) -> u64 {
        0
    }
    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        Box::new(TestSamplePadRuntime {
            identity: self.identity,
            active: None,
        })
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl MutableInstrumentRuntime for TestSamplePadRuntime {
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
        if let Some((occ, _)) = self.active {
            if output.is_empty() {
                return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
            }
            output[0] = occ;
            Ok(1)
        } else {
            Ok(0)
        }
    }
    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        let Some(view) = resources.slot(DeviceAssetSlot::new(1).unwrap()) else {
            return Err(NativeInstrumentRuntimeError::ResourceUnavailable);
        };
        if view.identity != self.identity {
            return Err(NativeInstrumentRuntimeError::ResourceUnavailable);
        }
        for &ev in events {
            if ev.frame_offset() >= frame_count {
                return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
            }
        }
        Ok(())
    }
    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        resources: &dyn DeviceResources,
    ) {
        let Some(view) = resources.slot(DeviceAssetSlot::new(1).unwrap()) else {
            return;
        };
        let mut ev_idx = 0_usize;
        for (i, out) in frames.iter_mut().enumerate() {
            while ev_idx < events.len() && events[ev_idx].frame_offset() == i {
                match events[ev_idx] {
                    NativeInstrumentEvent::NoteOn { occurrence_id, .. } => {
                        self.active = Some((occurrence_id, 0));
                    }
                    NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                        if self.active.is_some_and(|(o, _)| o == occurrence_id) {
                            self.active = None;
                        }
                    }
                    _ => {}
                }
                ev_idx += 1;
            }
            if let Some((_, pos)) = &mut self.active
                && let Some(sample) = view.pcm.frame(*pos % view.pcm.frames())
            {
                out[0] += sample[0];
                out[1] += sample[1];
                *pos += 1;
            }
        }
    }
    fn reset(&mut self) {
        self.active = None;
    }
    fn is_quiescent(&self) -> bool {
        self.active.is_none()
    }
    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|o| o.identity == self.identity)
    }
    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        if let Some(other) = previous.as_any().downcast_ref::<Self>() {
            self.active = other.active;
        }
    }
    fn fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn child_registry() -> NativeInstrumentRegistry<'static> {
    static SYNTH: TestPadSynthDef = TestPadSynthDef;
    static SAMPLE: TestSamplePadDef = TestSamplePadDef;
    static DEFS: [&dyn NativeInstrumentDefinition; 2] = [&SYNTH, &SAMPLE];
    NativeInstrumentRegistry::new(&DEFS).unwrap()
}

fn context<'a>(resources: &'a dyn DeviceResources) -> DevicePreparationContext<'a> {
    static TUNING: std::sync::LazyLock<TuningTable> =
        std::sync::LazyLock::new(TuningTable::default);
    DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &TUNING,
        resources,
    }
}

fn make_resource_view<'a>(
    outer_slot: u32,
    asset_key: u64,
    pcm: &'a [[f32; 2]],
) -> DeviceResourceView<'a> {
    DeviceResourceView {
        slot: DeviceAssetSlot::new(outer_slot).unwrap(),
        identity: DeviceResourceIdentity {
            asset: DeviceAssetKey::new(asset_key).unwrap(),
            content: [asset_key as u8; 32],
            derivation_version: 1,
            derivation: [1; 32],
        },
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Stereo(pcm),
    }
}

#[test]
fn pad_solo_isolates_a_sound_without_losing_mute_or_color() {
    let children = child_registry();
    let def = DrumRackDefinition::new(&children).unwrap();
    let mut spec = DrumRackSpec::empty_grid(id(1), 36, 2).unwrap();
    for pad in &mut spec.pads {
        pad.state = Some(synth_state(1., 0));
    }
    let old = spec
        .encode_state_version(DRUM_RACK_STATE_VERSION_V3)
        .unwrap();
    assert_eq!(DrumRackSpec::decode_and_migrate_state(&old).unwrap(), spec);
    spec.pads[1].soloed = true;
    spec.pads[1].color = 8;
    assert!(spec.encode_state_v1().is_err());
    for (muted, expected) in [(false, 0.6), (true, 0.)] {
        spec.pads[1].muted = muted;
        let encoded = spec.encode_state().unwrap();
        assert_eq!(DrumRackSpec::decode_state(&encoded).unwrap(), spec);
        let prepared = def
            .prepare_instrument(&encoded, &context(&EMPTY_DEVICE_RESOURCES))
            .unwrap();
        let mut rt = prepared
            .prepare_mutable_runtime()
            .unwrap()
            .unwrap()
            .create_runtime();
        let events = [36u8, 37].map(|pitch| NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: u64::from(pitch),
            pitch,
            velocity: 127,
        });
        let mut frames = [[0.0; 2]; 4];
        rt.process_block(&events, &mut frames, &EMPTY_DEVICE_RESOURCES);
        assert!((frames[0][0] - expected).abs() < 1e-6);
    }
}

#[test]
fn two_pad_routing_play_note_velocity_same_pitch_overlap_and_unmapped_notes() {
    let children = child_registry();
    let rack_def = DrumRackDefinition::new(&children).unwrap();

    let spec = DrumRackSpec {
        rack_id: id(10),
        gain: 1.0,
        pads: vec![
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(1),
                device_id: id(101),
                name: "kick".into(),
                receive_note: 36,
                play_note: 60,
                choke_group: None,
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(synth_state(0.5, 0)),
            },
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(2),
                device_id: id(102),
                name: "snare".into(),
                receive_note: 38,
                play_note: 80,
                choke_group: None,
                gain: 0.5,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(synth_state(1.0, 0)),
            },
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(3),
                device_id: id(103),
                name: "muted-hat".into(),
                receive_note: 42,
                play_note: 60,
                choke_group: None,
                gain: 1.0,
                muted: true,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(synth_state(1.0, 0)),
            },
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(4),
                device_id: id(104),
                name: "empty-pad".into(),
                receive_note: 44,
                play_note: 60,
                choke_group: None,
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: None,
            },
        ],
    };
    let encoded = spec.encode_state().unwrap();
    let decoded = DrumRackSpec::decode_and_migrate_state(&encoded).unwrap();
    assert_eq!(decoded, spec);

    let prepared = rack_def
        .prepare_instrument(&encoded, &context(&EMPTY_DEVICE_RESOURCES))
        .unwrap();
    let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
    let mut runtime = factory.create_runtime();
    assert!(runtime.fixed_storage_bytes() <= factory.declared_twin_bytes());

    // Frame 0: kick (36->60, vel 127 => 0.5*0.60*1.0 = 0.30) + unmapped 50 + muted 42 + empty 44
    // Frame 2: same-pitch overlap kick (36->60, vel 63 => 0.5*0.60*(63/127))
    // Frame 4: snare (38->80, vel 127 => gain 0.5 * 1.0 * 0.80 = 0.40)
    // Frame 6: note-off first kick (occ 1) only -> second kick + snare keep sounding
    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 36,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 90,
            pitch: 50,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 91,
            pitch: 42,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 92,
            pitch: 44,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 2,
            occurrence_id: 2,
            pitch: 36,
            velocity: 63,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 4,
            occurrence_id: 3,
            pitch: 38,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 6,
            occurrence_id: 1,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 6,
            occurrence_id: 90,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 6,
            occurrence_id: 91,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 6,
            occurrence_id: 92,
        },
    ];
    runtime
        .preflight_events(&events, 8, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    let mut frames = [[0.0_f32; 2]; 8];
    runtime.process_block(&events, &mut frames, &EMPTY_DEVICE_RESOURCES);

    let kick_1 = 0.5 * 0.60;
    let kick_2 = 0.5 * 0.60 * (63.0 / 127.0);
    let snare = 0.5 * 0.80;
    assert!((frames[0][0] - kick_1).abs() < 1e-6);
    assert!((frames[2][0] - (kick_1 + kick_2)).abs() < 1e-6);
    assert!((frames[4][0] - (kick_1 + kick_2 + snare)).abs() < 1e-6);
    assert!((frames[6][0] - (kick_2 + snare)).abs() < 1e-6);

    let mut active = [0_u64; 8];
    let n = runtime.active_occurrence_ids(&mut active).unwrap();
    assert_eq!(&active[..n], &[2, 3]);

    // Stop/reset clears all voices to quiescence.
    runtime.reset();
    assert!(runtime.is_quiescent());
}

#[test]
fn choke_group_cuts_other_pad_at_exact_frame_without_orphaned_note_off() {
    let children = child_registry();
    let rack_def = DrumRackDefinition::new(&children).unwrap();

    let spec = DrumRackSpec {
        rack_id: id(11),
        gain: 1.0,
        pads: vec![
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(1),
                device_id: id(101),
                name: "open-hat".into(),
                receive_note: 46,
                play_note: 100,
                choke_group: choke(1),
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(synth_state(0.5, 0)),
            },
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(2),
                device_id: id(102),
                name: "closed-hat".into(),
                receive_note: 42,
                play_note: 100,
                choke_group: choke(1),
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(synth_state(0.25, 0)),
            },
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(3),
                device_id: id(103),
                name: "kick".into(),
                receive_note: 36,
                play_note: 100,
                choke_group: choke(2),
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(synth_state(0.1, 0)),
            },
        ],
    };
    let encoded = spec.encode_state().unwrap();
    let prepared = rack_def
        .prepare_instrument(&encoded, &context(&EMPTY_DEVICE_RESOURCES))
        .unwrap();
    let mut runtime = prepared
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime();

    // Frame 0: open-hat (0.5) + kick (0.1) => 0.6
    // Frame 3: closed-hat (0.25) in group 1 chokes open-hat immediately, kick stays => 0.35
    // Frame 6: clip NoteOff for already-choked open-hat (occ 1) must NOT cause OrphanedNoteOff!
    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 46,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 2,
            pitch: 36,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 3,
            occurrence_id: 3,
            pitch: 42,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 6,
            occurrence_id: 1,
        },
    ];
    runtime
        .preflight_events(&events, 8, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    let mut frames = [[0.0_f32; 2]; 8];
    runtime.process_block(&events, &mut frames, &EMPTY_DEVICE_RESOURCES);

    assert!((frames[2][0] - 0.6).abs() < 1e-6);
    assert!((frames[3][0] - 0.35).abs() < 1e-6);
    assert!((frames[7][0] - 0.35).abs() < 1e-6);

    let mut active = [0_u64; 8];
    let n = runtime.active_occurrence_ids(&mut active).unwrap();
    assert_eq!(&active[..n], &[2, 3]);
}

#[test]
fn two_sample_backed_pads_remap_distinct_assets_and_refuse_missing_asset() {
    let children = child_registry();
    let rack_def = DrumRackDefinition::new(&children).unwrap();

    let spec = DrumRackSpec {
        rack_id: id(12),
        gain: 1.0,
        pads: vec![
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(1),
                device_id: id(201),
                name: "sample-a".into(),
                receive_note: 36,
                play_note: 60,
                choke_group: None,
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(sample_pad_state(1001)),
            },
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(2),
                device_id: id(202),
                name: "sample-b".into(),
                receive_note: 38,
                play_note: 60,
                choke_group: None,
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(sample_pad_state(1002)),
            },
        ],
    };
    let encoded = spec.encode_state().unwrap();
    assert_eq!(encoded.asset_references().len(), 2);
    assert_eq!(encoded.asset_references()[0].slot.value(), 1);
    assert_eq!(encoded.asset_references()[0].asset.value(), 1001);
    assert_eq!(encoded.asset_references()[1].slot.value(), 2);
    assert_eq!(encoded.asset_references()[1].asset.value(), 1002);

    // Missing asset refused cleanly on control.
    assert!(matches!(
        rack_def.prepare_instrument(&encoded, &context(&EMPTY_DEVICE_RESOURCES)),
        Err(DeviceContractError::AssetResourcesUnavailable)
    ));

    let pcm_a = [[0.25, 0.25], [0.5, 0.5]];
    let pcm_b = [[-0.125, -0.125], [-0.25, -0.25]];
    let views = [
        make_resource_view(1, 1001, &pcm_a),
        make_resource_view(2, 1002, &pcm_b),
    ];
    let resources = BorrowedDeviceResources(&views);

    let prepared = rack_def
        .prepare_instrument(&encoded, &context(&resources))
        .unwrap();
    let mut runtime = prepared
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime();

    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 36,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 2,
            pitch: 38,
            velocity: 127,
        },
    ];
    runtime.preflight_events(&events, 2, &resources).unwrap();
    let mut frames = [[0.0_f32; 2]; 2];
    runtime.process_block(&events, &mut frames, &resources);
    assert!((frames[0][0] - 0.125).abs() < 1e-6);
    assert!((frames[1][0] - 0.25).abs() < 1e-6);
}

#[test]
fn live_pad_rename_remap_and_idle_removal_retarget_without_stuck_notes() {
    let children = child_registry();
    let rack_def = DrumRackDefinition::new(&children).unwrap();

    let mut spec = DrumRackSpec {
        rack_id: id(13),
        gain: 1.0,
        pads: vec![
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(1),
                device_id: id(301),
                name: "kick".into(),
                receive_note: 36,
                play_note: 60,
                choke_group: None,
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(synth_state(0.5, 0)),
            },
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(2),
                device_id: id(302),
                name: "snare".into(),
                receive_note: 38,
                play_note: 60,
                choke_group: None,
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(synth_state(0.25, 0)),
            },
        ],
    };
    let state_a = spec.encode_state().unwrap();
    let factory_a = rack_def
        .prepare_instrument(&state_a, &context(&EMPTY_DEVICE_RESOURCES))
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let mut rt_a = factory_a.create_runtime();

    // Hold note on pad 1 (receive_note 36, occurrence 10).
    let on = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 10,
        pitch: 36,
        velocity: 127,
    }];
    let mut out = [[0.0; 2]; 4];
    rt_a.preflight_events(&on, 4, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt_a.process_block(&on, &mut out, &EMPTY_DEVICE_RESOURCES);
    assert!((out[0][0] - 0.3).abs() < 1e-6);

    // Rename pad 1, remap receive_note 36 -> 40, and remove idle pad 2!
    spec.rename_pad(id(1), "sub-kick").unwrap();
    spec.remap_pad(id(1), 40, 60).unwrap();
    spec.remove_pad(id(2)).unwrap();
    let state_b = spec.encode_state().unwrap();
    let factory_b = rack_def
        .prepare_instrument(&state_b, &context(&EMPTY_DEVICE_RESOURCES))
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let InstrumentHistoryRetargetPreparation::Prepared(proof) =
        factory_b.prepare_history_retarget_target().unwrap()
    else {
        panic!("expected retarget proof");
    };
    let mut rt_b = factory_b.create_runtime();
    assert!(rt_b.can_retarget_history_from(rt_a.as_ref(), proof.as_ref()));
    rt_b.retarget_history_from(rt_a.as_ref(), proof.as_ref());

    // NoteOff for occurrence 10 still releases held voice cleanly even after remap!
    let off = [NativeInstrumentEvent::NoteOff {
        frame_offset: 2,
        occurrence_id: 10,
    }];
    let mut out_b = [[0.0; 2]; 4];
    rt_b.preflight_events(&off, 4, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt_b.process_block(&off, &mut out_b, &EMPTY_DEVICE_RESOURCES);
    assert!((out_b[1][0] - 0.3).abs() < 1e-6);
    assert_eq!(out_b[2][0], 0.0);
    assert!(rt_b.is_quiescent());

    // Removing a pad that STILL holds an active voice refuses live retargeting.
    let mut spec_removed_active = spec.clone();
    spec_removed_active.remove_pad(id(1)).unwrap();
    let factory_c = rack_def
        .prepare_instrument(
            &spec_removed_active.encode_state().unwrap(),
            &context(&EMPTY_DEVICE_RESOURCES),
        )
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let InstrumentHistoryRetargetPreparation::Prepared(proof_c) =
        factory_c.prepare_history_retarget_target().unwrap()
    else {
        panic!("expected proof");
    };
    let rt_c = factory_c.create_runtime();
    assert!(!rt_c.can_retarget_history_from(rt_a.as_ref(), proof_c.as_ref()));
}

#[test]
fn pdc_alignment_validation_and_malformed_state_refusals() {
    let children = child_registry();
    let rack_def = DrumRackDefinition::new(&children).unwrap();

    // PDC: pad 0 latency 0, pad 1 latency 3 -> rack latency 3, both align at frame 3.
    let pdc_spec = DrumRackSpec {
        rack_id: id(14),
        gain: 1.0,
        pads: vec![
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(1),
                device_id: id(401),
                name: "dry".into(),
                receive_note: 36,
                play_note: 100,
                choke_group: None,
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(synth_state(0.5, 0)),
            },
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(2),
                device_id: id(402),
                name: "delayed".into(),
                receive_note: 38,
                play_note: 100,
                choke_group: None,
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(synth_state(0.25, 3)),
            },
        ],
    };
    let prepared = rack_def
        .prepare_instrument(
            &pdc_spec.encode_state().unwrap(),
            &context(&EMPTY_DEVICE_RESOURCES),
        )
        .unwrap();
    assert_eq!(prepared.algorithmic_latency_frames(), Some(3));
    let mut rt = prepared
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime();
    let on = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 36,
        velocity: 127,
    }];
    let mut frames = [[0.0; 2]; 5];
    rt.process_block(&on, &mut frames, &EMPTY_DEVICE_RESOURCES);
    assert_eq!(frames[0][0], 0.0);
    assert_eq!(frames[2][0], 0.0);
    assert!((frames[3][0] - 0.5).abs() < 1e-6);

    // Duplicate receive_note refused.
    let mut dup_note = pdc_spec.clone();
    dup_note.pads[1].receive_note = 36;
    assert_eq!(
        dup_note.validate(),
        Err(DeviceContractError::InvalidParameterValue)
    );

    // Choke group > 16 refused.
    let mut bad_choke = pdc_spec.clone();
    bad_choke.pads[0].choke_group = NonZeroU8::new(17);
    assert_eq!(
        bad_choke.validate(),
        Err(DeviceContractError::InvalidParameterValue)
    );

    // Nested Instrument Rack refused.
    let nested_ir = InstrumentRackSpec {
        rack_id: id(99),
        overlap_policy: crate::instrument_rack::InstrumentRackOverlapPolicy::Layer,
        branches: [
            InstrumentRackBranchSpec {
                branch_id: id(1),
                device_id: id(1),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: None,
            },
            InstrumentRackBranchSpec {
                branch_id: id(2),
                device_id: id(2),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: None,
            },
        ],
    }
    .encode_state()
    .unwrap();
    let mut nested = pdc_spec.clone();
    nested.pads[0].state = Some(nested_ir);
    assert_eq!(
        nested.validate(),
        Err(DeviceContractError::UnsupportedProcessingClass)
    );

    // Unsupported future state version refused.
    let future =
        NativeDeviceState::new(DRUM_RACK_TYPE_ID, DRUM_RACK_STATE_VERSION + 1, vec![0; 16])
            .unwrap();
    assert_eq!(
        DrumRackSpec::decode_and_migrate_state(&future),
        Err(DeviceContractError::UnsupportedStateVersion)
    );

    // Trailing garbage bytes refused.
    let good = pdc_spec.encode_state().unwrap();
    let mut trailing = good.payload().to_vec();
    trailing.push(0xFF);
    let bad = NativeDeviceState::new(DRUM_RACK_TYPE_ID, DRUM_RACK_STATE_VERSION, trailing).unwrap();
    assert_eq!(
        DrumRackSpec::decode_and_migrate_state(&bad),
        Err(DeviceContractError::MalformedState)
    );

    // Stale pad_id edit refused cleanly.
    let mut edit_target = pdc_spec;
    assert_eq!(
        edit_target.rename_pad(id(999), "ghost"),
        Err(DeviceContractError::InvalidId)
    );
}

#[test]
fn two_pad_multi_output_routing_pdc_choke_isolation_and_stop_quiescence() {
    use crate::{
        multi_output::MultiOutputDestinationBuffer, multi_output::MultiOutputInstrumentRuntime,
        multi_output::NativeGraphEdge, multi_output::NativeMultiOutputLimits,
        multi_output::NativeMultiOutputPlan, multi_output::NativeMultiOutputRoute,
        multi_output::NativeMultiOutputTopology, multi_output::NativeOutputDestination,
        multi_output::NativeOutputDestinationInfo, multi_output::PreparedMultiOutputRouter,
    };

    let children = child_registry();
    let rack_def = DrumRackDefinition::new(&children).unwrap();

    // Non-decorative port descriptor rule: all-MAIN rack exposes ONLY 1 port (MAIN_STEREO).
    let main_only_spec = DrumRackSpec {
        rack_id: id(50),
        gain: 1.0,
        pads: vec![DrumRackPadSpec {
            effects: Vec::new(),
            soloed: false,
            color: 0,
            pad_id: id(1),
            device_id: id(501),
            name: "kick".into(),
            receive_note: 36,
            play_note: 100,
            choke_group: None,
            gain: 1.0,
            muted: false,
            output_port: NativeOutputPortId::MAIN_STEREO,
            state: Some(synth_state(0.5, 0)),
        }],
    };
    let main_only_prepared = rack_def
        .prepare_multi_output_runtime(
            &main_only_spec.encode_state().unwrap(),
            &context(&EMPTY_DEVICE_RESOURCES),
            None,
        )
        .unwrap();
    assert_eq!(main_only_prepared.output_port_descriptors().len(), 1);
    assert_eq!(
        main_only_prepared.output_port_descriptors()[0].id,
        NativeOutputPortId::MAIN_STEREO
    );

    // Two-pad multi-output rack + muted AUX pad + empty AUX pad:
    // - Pad 1 ("open-hat"): MAIN_STEREO, latency 0, choke group 1, level 0.6
    // - Pad 2 ("closed-hat"): AUX_STEREO, latency 6, choke group 1, level 0.4
    // - Pad 3 ("muted-aux"): AUX_STEREO, muted (contributes zero audio)
    // - Pad 4 ("empty-aux"): AUX_STEREO, state None (contributes zero audio)
    let multi_spec = DrumRackSpec {
        rack_id: id(51),
        gain: 1.0,
        pads: vec![
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(1),
                device_id: id(511),
                name: "open-hat".into(),
                receive_note: 46,
                play_note: 100,
                choke_group: choke(1),
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(synth_state(0.6, 0)),
            },
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(2),
                device_id: id(512),
                name: "closed-hat".into(),
                receive_note: 42,
                play_note: 100,
                choke_group: choke(1),
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::AUX_STEREO,
                state: Some(synth_state(0.4, 6)),
            },
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(3),
                device_id: id(513),
                name: "muted-aux".into(),
                receive_note: 44,
                play_note: 100,
                choke_group: None,
                gain: 1.0,
                muted: true,
                output_port: NativeOutputPortId::AUX_STEREO,
                state: Some(synth_state(0.9, 0)),
            },
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(4),
                device_id: id(514),
                name: "empty-aux".into(),
                receive_note: 45,
                play_note: 100,
                choke_group: None,
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::AUX_STEREO,
                state: None,
            },
        ],
    };

    let prepared = rack_def
        .prepare_multi_output_runtime(
            &multi_spec.encode_state().unwrap(),
            &context(&EMPTY_DEVICE_RESOURCES),
            None,
        )
        .unwrap();
    let ports = prepared.output_port_descriptors();
    assert_eq!(ports.len(), 2);
    assert_eq!(ports[0].id, NativeOutputPortId::MAIN_STEREO);
    assert_eq!(ports[0].algorithmic_latency_frames, 0);
    assert_eq!(ports[1].id, NativeOutputPortId::AUX_STEREO);
    assert_eq!(ports[1].algorithmic_latency_frames, 6);

    let mut runtime = prepared.create_runtime();
    assert!(
        MultiOutputInstrumentRuntime::fixed_storage_bytes(&runtime)
            <= prepared.declared_twin_bytes()
    );

    // Route MAIN_STEREO -> Track(2) (dest latency 4 => path 0 + 4 = 4)
    // Route AUX_STEREO  -> Return(10) (dest latency 0 => path 6 + 0 = 6)
    // Optimal PDC target_arrival = 6: MAIN route gets comp delay = 2, AUX route gets comp delay = 0!
    let source = id(100);
    let topology = NativeMultiOutputTopology {
        source_host: NativeOutputDestination::Track(id(1)),
        destinations: vec![
            NativeOutputDestinationInfo {
                destination: NativeOutputDestination::Track(id(2)),
                latency_frames: 4,
            },
            NativeOutputDestinationInfo {
                destination: NativeOutputDestination::Return(id(10)),
                latency_frames: 0,
            },
        ],
        edges: vec![NativeGraphEdge {
            from: NativeOutputDestination::Track(id(2)),
            to: NativeOutputDestination::Return(id(10)),
        }],
    };
    let plan = NativeMultiOutputPlan {
        source_id: source,
        routes: vec![
            NativeMultiOutputRoute {
                route_id: id(1),
                source_id: source,
                port_id: NativeOutputPortId::MAIN_STEREO,
                destination: NativeOutputDestination::Track(id(2)),
                gain: 0.5,
                enabled: true,
            },
            NativeMultiOutputRoute {
                route_id: id(2),
                source_id: source,
                port_id: NativeOutputPortId::AUX_STEREO,
                destination: NativeOutputDestination::Return(id(10)),
                gain: 0.75,
                enabled: true,
            },
        ],
    };
    let mut router = PreparedMultiOutputRouter::prepare_on_control(
        &plan,
        ports,
        &topology,
        NativeMultiOutputLimits::default(),
    )
    .unwrap();
    assert_eq!(router.target_arrival_frames(), 6);
    assert_eq!(router.route_compensation_delay_frames(id(1)), Some(2));
    assert_eq!(router.route_compensation_delay_frames(id(2)), Some(0));

    // Frame 0: open-hat on MAIN (46) + muted (44) + empty (45)
    // Frame 4: closed-hat on AUX (42) chokes open-hat on MAIN at exact frame 4!
    // Frame 8: clip NoteOff for choked open-hat (occ 1) -> zero orphaned note-off!
    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 46,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 90,
            pitch: 44,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 91,
            pitch: 45,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 4,
            occurrence_id: 2,
            pitch: 42,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 8,
            occurrence_id: 1,
        },
    ];
    MultiOutputInstrumentRuntime::preflight_events(&runtime, &events, 12, &EMPTY_DEVICE_RESOURCES)
        .unwrap();

    let mut main_port = [[0.0_f32; 2]; 12];
    let mut aux_port = [[0.0_f32; 2]; 12];
    runtime
        .process_block_multi_output(
            &events,
            &mut [&mut main_port, &mut aux_port],
            None,
            &EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();

    // Direct port isolation (zero silent duplication):
    // MAIN sounds 0.6 on frames 0..4, then choked to 0.0 on frames 4..12!
    for f in 0..4 {
        assert!((main_port[f][0] - 0.6).abs() < 1e-6);
        assert_eq!(aux_port[f][0], 0.0);
    }
    for f in 4..12 {
        assert_eq!(main_port[f][0], 0.0);
        assert!((aux_port[f][0] - 0.4).abs() < 1e-6);
    }

    // Route through PreparedMultiOutputRouter to distinct Track(2) & Return(10) buffers:
    let mut track_2 = [[0.0_f32; 2]; 12];
    let mut return_10 = [[0.0_f32; 2]; 12];
    router.begin_block();
    router
        .route_ports(
            &[&main_port, &aux_port],
            &mut [
                MultiOutputDestinationBuffer {
                    destination: NativeOutputDestination::Track(id(2)),
                    frames: &mut track_2,
                },
                MultiOutputDestinationBuffer {
                    destination: NativeOutputDestination::Return(id(10)),
                    frames: &mut return_10,
                },
            ],
        )
        .unwrap();
    router.commit_block();

    // Track(2) receives MAIN delayed by 2 frames with gain 0.5 => 0.3 on frames 2..6, 0 elsewhere.
    assert_eq!(track_2[0][0], 0.0);
    assert_eq!(track_2[1][0], 0.0);
    for frame in &track_2[2..6] {
        assert!((frame[0] - 0.3).abs() < 1e-6);
    }
    for frame in &track_2[6..12] {
        assert_eq!(frame[0], 0.0);
    }
    // Return(10) receives AUX delayed by 0 frames with gain 0.75 => 0.3 on frames 4..12, 0 on 0..4.
    for frame in &return_10[0..4] {
        assert_eq!(frame[0], 0.0);
    }
    for frame in &return_10[4..12] {
        assert!((frame[0] - 0.3).abs() < 1e-6);
    }

    // Stop / reset clears both Drum Rack voices and router PDC rings to quiescence.
    MultiOutputInstrumentRuntime::reset(&mut runtime);
    router.reset();
    assert!(MultiOutputInstrumentRuntime::is_quiescent(&runtime));
    assert!(router.committed_is_quiescent());
}

#[test]
fn multi_output_route_removal_failed_stale_publication_history_and_v1_to_v2_migration() {
    use crate::{
        multi_output::MultiOutputRoutingError, multi_output::NativeGraphEdge,
        multi_output::NativeMultiOutputEdit, multi_output::NativeMultiOutputHistory,
        multi_output::NativeMultiOutputLimits, multi_output::NativeMultiOutputPlan,
        multi_output::NativeMultiOutputRoute, multi_output::NativeMultiOutputTopology,
        multi_output::NativeOutputDestination, multi_output::NativeOutputDestinationInfo,
        multi_output::PreparedMultiOutputRouter,
    };

    let children = child_registry();
    let rack_def = DrumRackDefinition::new(&children).unwrap();

    // 1. Historical HXDR v1 -> v2 migration: v1 pads migrate to MAIN_STEREO; strict decode_state
    //    refuses v1 until migrated; invalid port IDs and future v3 are refused explicitly.
    let v1_source_spec = DrumRackSpec {
        rack_id: id(60),
        gain: 0.8,
        pads: vec![DrumRackPadSpec {
            effects: Vec::new(),
            soloed: false,
            color: 0,
            pad_id: id(1),
            device_id: id(601),
            name: "legacy-kick".into(),
            receive_note: 36,
            play_note: 60,
            choke_group: choke(1),
            gain: 0.9,
            muted: false,
            output_port: NativeOutputPortId::MAIN_STEREO,
            state: Some(synth_state(0.5, 0)),
        }],
    };
    let v1_encoded = v1_source_spec.encode_state_v1().unwrap();
    assert_eq!(v1_encoded.state_version(), DRUM_RACK_STATE_VERSION_V1);
    assert_eq!(
        DrumRackSpec::decode_state(&v1_encoded),
        Err(DeviceContractError::UnsupportedStateVersion)
    );
    let migrated_spec = DrumRackSpec::decode_and_migrate_state(&v1_encoded).unwrap();
    assert_eq!(migrated_spec, v1_source_spec);
    let migrated_state = rack_def.migrate_state(&v1_encoded).unwrap();
    assert_eq!(migrated_state.state_version(), DRUM_RACK_STATE_VERSION);
    assert_eq!(
        DrumRackSpec::decode_state(&migrated_state).unwrap(),
        v1_source_spec
    );

    // Invalid output port (port 3) is refused by validation and set_pad_output_port.
    let mut bad_port_spec = v1_source_spec.clone();
    let invalid_port = NativeOutputPortId::new(std::num::NonZeroU32::new(3).unwrap());
    assert_eq!(
        bad_port_spec.set_pad_output_port(id(1), invalid_port),
        Err(DeviceContractError::InvalidParameterValue)
    );
    // Assigning AUX_STEREO succeeds, refuses encode_state_v1, and roundtrips cleanly in v2.
    bad_port_spec
        .set_pad_output_port(id(1), NativeOutputPortId::AUX_STEREO)
        .unwrap();
    assert_eq!(
        bad_port_spec.encode_state_v1(),
        Err(DeviceContractError::InvalidParameterValue)
    );
    let v2_roundtrip = DrumRackSpec::decode_state(&bad_port_spec.encode_state().unwrap()).unwrap();
    assert_eq!(
        v2_roundtrip.pads[0].output_port,
        NativeOutputPortId::AUX_STEREO
    );

    // 2. Multi-output routing plan history, route removal, missing destination, stale source,
    //    and cyclic route refusal leave prior committed plan/router untouched.
    let two_port_spec = DrumRackSpec {
        rack_id: id(61),
        gain: 1.0,
        pads: vec![
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(1),
                device_id: id(611),
                name: "kick".into(),
                receive_note: 36,
                play_note: 60,
                choke_group: None,
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(synth_state(0.5, 0)),
            },
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(2),
                device_id: id(612),
                name: "snare".into(),
                receive_note: 38,
                play_note: 64,
                choke_group: None,
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::AUX_STEREO,
                state: Some(synth_state(0.5, 0)),
            },
        ],
    };
    let prepared = rack_def
        .prepare_multi_output_runtime(
            &two_port_spec.encode_state().unwrap(),
            &context(&EMPTY_DEVICE_RESOURCES),
            None,
        )
        .unwrap();
    let ports = prepared.output_port_descriptors();

    let source = id(200);
    let topology = NativeMultiOutputTopology {
        source_host: NativeOutputDestination::Track(id(1)),
        destinations: vec![
            NativeOutputDestinationInfo {
                destination: NativeOutputDestination::Track(id(2)),
                latency_frames: 0,
            },
            NativeOutputDestinationInfo {
                destination: NativeOutputDestination::Return(id(10)),
                latency_frames: 0,
            },
        ],
        edges: vec![NativeGraphEdge {
            from: NativeOutputDestination::Return(id(10)),
            to: NativeOutputDestination::Track(id(1)),
        }],
    };
    let limits = NativeMultiOutputLimits::default();
    let initial_plan = NativeMultiOutputPlan {
        source_id: source,
        routes: vec![NativeMultiOutputRoute {
            route_id: id(1),
            source_id: source,
            port_id: NativeOutputPortId::MAIN_STEREO,
            destination: NativeOutputDestination::Track(id(2)),
            gain: 1.0,
            enabled: true,
        }],
    };
    let mut history =
        NativeMultiOutputHistory::new(initial_plan.clone(), ports, &topology, &limits).unwrap();

    // Cyclic route back into source_host via Return(10) -> Track(1) is refused!
    assert_eq!(
        history.apply(
            NativeMultiOutputEdit::AddRoute(NativeMultiOutputRoute {
                route_id: id(2),
                source_id: source,
                port_id: NativeOutputPortId::AUX_STEREO,
                destination: NativeOutputDestination::Return(id(10)),
                gain: 0.5,
                enabled: true,
            }),
            ports,
            &topology,
            &limits,
        ),
        Err(MultiOutputRoutingError::CyclicRoute)
    );
    // Missing destination is refused!
    assert_eq!(
        history.apply(
            NativeMultiOutputEdit::AddRoute(NativeMultiOutputRoute {
                route_id: id(3),
                source_id: source,
                port_id: NativeOutputPortId::AUX_STEREO,
                destination: NativeOutputDestination::Track(id(999)),
                gain: 0.5,
                enabled: true,
            }),
            ports,
            &topology,
            &limits,
        ),
        Err(MultiOutputRoutingError::UnknownDestination)
    );
    // Stale source identity is refused!
    assert_eq!(
        history.apply(
            NativeMultiOutputEdit::AddRoute(NativeMultiOutputRoute {
                route_id: id(4),
                source_id: id(999),
                port_id: NativeOutputPortId::AUX_STEREO,
                destination: NativeOutputDestination::Track(id(2)),
                gain: 0.5,
                enabled: true,
            }),
            ports,
            &topology,
            &limits,
        ),
        Err(MultiOutputRoutingError::StaleSourceIdentity)
    );
    // Prior committed plan remains intact after all refused edits.
    assert_eq!(history.current(), &initial_plan);

    // Valid route removal + Undo/Redo + binary snapshot save/reopen roundtrip!
    history
        .apply(
            NativeMultiOutputEdit::RemoveRoute(id(1)),
            ports,
            &topology,
            &limits,
        )
        .unwrap();
    assert!(history.current().routes.is_empty());
    let snap = history.current().encode_bytes().unwrap();
    assert_eq!(
        NativeMultiOutputPlan::decode_bytes(&snap).unwrap(),
        *history.current()
    );
    assert_eq!(history.undo(), Some(&initial_plan));
    assert_eq!(history.redo().unwrap().routes.len(), 0);
    // Router built from undone plan remains valid while refused publication never mutates it.
    let undone_router =
        PreparedMultiOutputRouter::prepare_on_control(&initial_plan, ports, &topology, limits)
            .unwrap();
    assert_eq!(undone_router.source_id(), source);
}

#[test]
fn drum_rack_scratch_dirty_len_prevents_stale_tail_leak_and_choke_preflight_overflow() {
    let children = child_registry();
    let rack_def = DrumRackDefinition::new(&children).unwrap();
    let spec = DrumRackSpec {
        rack_id: id(77),
        gain: 1.0,
        pads: vec![
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(1),
                device_id: id(771),
                name: "kick".into(),
                receive_note: 36,
                play_note: 60,
                choke_group: choke(1),
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(synth_state(0.5, 0)),
            },
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(2),
                device_id: id(772),
                name: "hat".into(),
                receive_note: 42,
                play_note: 60,
                choke_group: choke(1),
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(synth_state(0.25, 0)),
            },
        ],
    };
    let encoded = spec.encode_state().unwrap();
    let factory = rack_def
        .prepare_instrument(&encoded, &context(&EMPTY_DEVICE_RESOURCES))
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();

    // H9 regression: active 64-frame block -> shorter 16-frame quiescent block ->
    // 64-frame block with note-on at frame 32 must NOT expose stale scratch on frames 16..32.
    let mut rt = factory.create_runtime();
    let mut buf64 = [[0.0_f32; 2]; 64];
    let on_off_pad0 = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 36,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 60,
            occurrence_id: 1,
        },
    ];
    rt.preflight_events(&on_off_pad0, 64, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt.process_block(&on_off_pad0, &mut buf64, &EMPTY_DEVICE_RESOURCES);
    assert!(buf64[20][0].abs() > 0.1);
    assert!(rt.is_quiescent());

    let mut short_quiet = [[0.0_f32; 2]; 16];
    rt.process_block(&[], &mut short_quiet, &EMPTY_DEVICE_RESOURCES);

    let late_on_pad1 = [NativeInstrumentEvent::NoteOn {
        frame_offset: 32,
        occurrence_id: 2,
        pitch: 42,
        velocity: 127,
    }];
    let mut after = [[0.0_f32; 2]; 64];
    rt.preflight_events(&late_on_pad1, 64, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt.process_block(&late_on_pad1, &mut after, &EMPTY_DEVICE_RESOURCES);
    for (frame_idx, frame) in after.iter().enumerate().take(32) {
        assert_eq!(
            *frame,
            [0.0, 0.0],
            "stale scratch leaked into frame {frame_idx}: {frame:?}"
        );
    }
    assert!(
        after[32..].iter().any(|f| f[0].abs() > 0.05),
        "pad 1 must sound from frame 32 onward"
    );

    // M10 regression: 11 NoteOns on pad 0 + 1 choking NoteOn on pad 1 (12 total events <= 16,
    // routed_len == 0) generates 22 pad-0 events (11 NoteOns + 11 choke NoteOffs), which
    // previously overflowed the 16-slot stack fast path in preflight_events.
    let rt_choke = factory.create_runtime();
    let mut choke_batch = Vec::new();
    for i in 0..11_usize {
        choke_batch.push(NativeInstrumentEvent::NoteOn {
            frame_offset: i,
            occurrence_id: (i + 1) as u64,
            pitch: 36,
            velocity: 100,
        });
    }
    choke_batch.push(NativeInstrumentEvent::NoteOn {
        frame_offset: 11,
        occurrence_id: 100,
        pitch: 42,
        velocity: 100,
    });
    assert_eq!(choke_batch.len(), 12);
    rt_choke
        .preflight_events(&choke_batch, 64, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
}

#[test]
fn drum_rack_evicts_released_entries_without_occurrence_ids_and_guards_quiescent_scratch() {
    #[derive(Clone, Copy)]
    struct OpaquePadRuntime {
        quiescent: bool,
        write_while_quiescent: bool,
    }
    impl MutableInstrumentRuntime for OpaquePadRuntime {
        fn preflight_events(
            &self,
            _: &[NativeInstrumentEvent],
            _: usize,
            _: &dyn DeviceResources,
        ) -> Result<(), NativeInstrumentRuntimeError> {
            Ok(())
        }
        fn process_block(
            &mut self,
            events: &[NativeInstrumentEvent],
            frames: &mut [StereoFrame],
            _: &dyn DeviceResources,
        ) {
            if self.write_while_quiescent {
                for f in frames.iter_mut() {
                    f[0] += 0.75;
                    f[1] += 0.75;
                }
                return;
            }
            if events
                .iter()
                .any(|e| matches!(e, NativeInstrumentEvent::NoteOn { .. }))
            {
                self.quiescent = false;
            }
            if !self.quiescent {
                for f in frames.iter_mut() {
                    f[0] += 0.1;
                    f[1] += 0.1;
                }
            }
        }
        fn reset(&mut self) {
            self.quiescent = true;
        }
        fn is_quiescent(&self) -> bool {
            self.quiescent
        }
        fn can_copy_history_from(&self, _: &dyn MutableInstrumentRuntime) -> bool {
            false
        }
        fn copy_history_from(&mut self, _: &dyn MutableInstrumentRuntime) {}
        fn fixed_storage_bytes(&self) -> usize {
            std::mem::size_of::<Self>()
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }
    struct OpaquePadFactory(bool);
    impl PreparedMutableInstrumentRuntime for OpaquePadFactory {
        fn runtime_version(&self) -> u32 {
            1
        }
        fn declared_twin_bytes(&self) -> usize {
            std::mem::size_of::<OpaquePadRuntime>()
        }
        fn max_events_per_block(&self) -> usize {
            64
        }
        fn max_active_occurrences(&self) -> usize {
            64
        }
        fn max_release_tail_frames(&self) -> u64 {
            64
        }
        fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
            Box::new(OpaquePadRuntime {
                quiescent: true,
                write_while_quiescent: self.0,
            })
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }
    struct OpaquePadPrepared(bool);
    impl PreparedNativeInstrument for OpaquePadPrepared {
        fn algorithmic_latency_frames(&self) -> Option<u32> {
            Some(0)
        }
        fn prepare_note(&self, _: u8, _: u8) -> Result<PreparedAnalyticNote, DeviceContractError> {
            Err(DeviceContractError::UnsupportedProcessingClass)
        }
        fn prepare_mutable_runtime(
            &self,
        ) -> Result<Option<Box<dyn PreparedMutableInstrumentRuntime>>, DeviceContractError>
        {
            Ok(Some(Box::new(OpaquePadFactory(self.0))))
        }
    }
    const OPAQUE_PAD_TYPE: DeviceTypeId = DeviceTypeId::from_static("hex.test.opaque_pad");
    struct OpaquePadDef;
    impl NativeDeviceMetadata for OpaquePadDef {
        fn type_id(&self) -> DeviceTypeId {
            OPAQUE_PAD_TYPE
        }
        fn state_version(&self) -> u32 {
            1
        }
        fn descriptors(&self) -> &'static [ParameterDescriptor] {
            &[]
        }
        fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
            NativeDeviceState::new(OPAQUE_PAD_TYPE, 1, vec![0])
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
    impl NativeInstrumentDefinition for OpaquePadDef {
        fn prepare_instrument(
            &self,
            state: &NativeDeviceState,
            context: &DevicePreparationContext<'_>,
        ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
            context.validate_for(state)?;
            let write_while_quiescent = state.payload().first().copied() == Some(1);
            Ok(Box::new(OpaquePadPrepared(write_while_quiescent)))
        }
    }

    static OPAQUE_DEF: OpaquePadDef = OpaquePadDef;
    static TEST_SYNTH: TestPadSynthDef = TestPadSynthDef;
    static DEFS: [&dyn NativeInstrumentDefinition; 2] = [&OPAQUE_DEF, &TEST_SYNTH];
    let children = NativeInstrumentRegistry::new(&DEFS).unwrap();
    let rack_def = DrumRackDefinition::new(&children).unwrap();

    let opaque_state = |write_while_quiescent: bool| {
        NativeDeviceState::new(OPAQUE_PAD_TYPE, 1, vec![u8::from(write_while_quiescent)]).unwrap()
    };

    // H6: 80 overlapping NoteOn/NoteOff pairs on a pad without supports_active_occurrence_ids()
    // must recycle released slots instead of hitting ActiveOccurrenceCapacityExceeded after 64.
    let spec_h6 = DrumRackSpec {
        rack_id: id(88),
        gain: 1.0,
        pads: vec![DrumRackPadSpec {
            effects: Vec::new(),
            soloed: false,
            color: 0,
            pad_id: id(1),
            device_id: id(881),
            name: "pad".into(),
            receive_note: 36,
            play_note: 60,
            choke_group: None,
            gain: 1.0,
            muted: false,
            output_port: NativeOutputPortId::MAIN_STEREO,
            state: Some(opaque_state(false)),
        }],
    };
    let mut rt_h6 = rack_def
        .prepare_instrument(
            &spec_h6.encode_state().unwrap(),
            &context(&EMPTY_DEVICE_RESOURCES),
        )
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime();
    let mut buf = [[0.0_f32; 2]; 16];
    for i in 1..=80_u64 {
        let batch = [
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: i,
                pitch: 36,
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: 8,
                occurrence_id: i,
            },
        ];
        rt_h6
            .preflight_events(&batch, 16, &EMPTY_DEVICE_RESOURCES)
            .unwrap();
        rt_h6.process_block(&batch, &mut buf, &EMPTY_DEVICE_RESOURCES);
    }

    // M5-rack: Pad 0 reports quiescent yet writes 0.75 into scratch; Pad 1 (starts at frame 32)
    // must NOT inherit Pad 0's scratch on frames 0..32.
    let spec_m5 = DrumRackSpec {
        rack_id: id(89),
        gain: 1.0,
        pads: vec![
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(1),
                device_id: id(891),
                name: "quiet_writer".into(),
                receive_note: 36,
                play_note: 60,
                choke_group: None,
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(opaque_state(true)),
            },
            DrumRackPadSpec {
                effects: Vec::new(),
                soloed: false,
                color: 0,
                pad_id: id(2),
                device_id: id(892),
                name: "clean_pad".into(),
                receive_note: 42,
                play_note: 60,
                choke_group: None,
                gain: 1.0,
                muted: false,
                output_port: NativeOutputPortId::MAIN_STEREO,
                state: Some(synth_state(0.25, 0)),
            },
        ],
    };
    let mut rt_m5 = rack_def
        .prepare_instrument(
            &spec_m5.encode_state().unwrap(),
            &context(&EMPTY_DEVICE_RESOURCES),
        )
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime();
    let mut out64 = [[0.0_f32; 2]; 64];
    let late = [NativeInstrumentEvent::NoteOn {
        frame_offset: 32,
        occurrence_id: 1,
        pitch: 42,
        velocity: 127,
    }];
    rt_m5
        .preflight_events(&late, 64, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt_m5.process_block(&late, &mut out64, &EMPTY_DEVICE_RESOURCES);
    for (idx, frame) in out64.iter().enumerate().take(32) {
        assert_eq!(
            *frame,
            [0.0, 0.0],
            "quiescent pad write leaked into sibling frame {idx}: {frame:?}"
        );
    }
    assert!(out64[32..].iter().any(|f| f[0].abs() > 0.05));
}

#[test]
fn drum_rack_migrate_and_patch_preserve_host_input_and_output_trims() {
    static TEST_SYNTH: TestPadSynthDef = TestPadSynthDef;
    static DEFS: [&dyn NativeInstrumentDefinition; 1] = [&TEST_SYNTH];
    let children = NativeInstrumentRegistry::new(&DEFS).unwrap();
    let rack_def = DrumRackDefinition::new(&children).unwrap();

    let state = rack_def
        .default_state()
        .unwrap()
        .with_input_gain_millidb(500)
        .unwrap()
        .with_output_gain_millidb(-750)
        .unwrap();

    let migrated = rack_def.migrate_state(&state).unwrap();
    assert_eq!(migrated.input_gain_millidb(), 500);
    assert_eq!(migrated.output_gain_millidb(), -750);

    let patched = rack_def
        .patch_parameter(&state, PARAM_DRUM_RACK_GAIN, ParameterValue::Float(0.5))
        .unwrap();
    assert_eq!(patched.input_gain_millidb(), 500);
    assert_eq!(patched.output_gain_millidb(), -750);
}

#[test]
fn large_drum_rack_roundtrips_children_and_bindings() {
    let mut spec = DrumRackSpec::empty_grid(id(1), 36, 16).unwrap();
    for (i, pad) in spec.pads.iter_mut().enumerate() {
        pad.state = Some(
            NativeDeviceState::new(TEST_PAD_SAMPLE_TYPE, 1, vec![i as u8; 4096])
                .unwrap()
                .with_asset_references(sample_pad_state(i as u64 + 1).asset_references().to_vec())
                .unwrap(),
        );
    }
    let encoded = spec.encode_state().unwrap();
    assert!(encoded.payload().len() > hex_lattice_contract::MAX_NATIVE_DEVICE_STATE_BYTES);
    assert_eq!(encoded.asset_references().len(), 16);
    assert_eq!(DrumRackSpec::decode_state(&encoded).unwrap(), spec);
    spec.pads[0].state = Some(
        NativeDeviceState::new(hex_lattice_contract::VST3_DEVICE_TYPE_ID, 1, vec![0; 4097])
            .unwrap(),
    );
    assert_eq!(spec.encode_state(), Err(DeviceContractError::StateTooLarge));
    let mut small = DrumRackSpec::empty_grid(id(2), 36, 1).unwrap();
    small.pads[0].state = Some(sample_pad_state(1));
    for old in [
        small.encode_state_v1().unwrap(),
        small.encode_state().unwrap(),
    ] {
        assert_eq!(DrumRackSpec::decode_and_migrate_state(&old).unwrap(), small);
    }
}

#[test]
fn full_grid_migrates_v2_and_refuses_excess_slots_in_old_states() {
    let old = DrumRackSpec::empty_grid(id(1), 36, 16).unwrap();
    let data = old
        .encode_state_version(DRUM_RACK_STATE_VERSION_V2)
        .unwrap();
    // v2 carries the same output field and fixed-width count as v3.
    let historic = NativeDeviceState::new(DRUM_RACK_TYPE_ID, 2, data.payload().to_vec()).unwrap();
    assert_eq!(
        DrumRackSpec::decode_and_migrate_state(&historic).unwrap(),
        old
    );
    let all = DrumRackSpec::empty_grid(id(1), 0, 128).unwrap();
    let data = all.encode_state().unwrap();
    assert_eq!(DrumRackSpec::decode_state(&data).unwrap(), all);
    let forged = NativeDeviceState::new(DRUM_RACK_TYPE_ID, 2, data.payload().to_vec()).unwrap();
    assert!(DrumRackSpec::decode_and_migrate_state(&forged).is_err());
    assert!(DrumRackSpec::empty_grid(id(1), 0, 129).is_err());
}

#[test]
fn pad_effects_preserve_v4_flags_and_refuse_lossy_downgrades() {
    let mut spec = DrumRackSpec::empty_grid(id(1), 36, 2).unwrap();
    spec.pads[0].state = Some(synth_state(1., 0));
    spec.pads[0].soloed = true;
    spec.pads[0].color = 7;
    let legacy = spec
        .encode_state_version(DRUM_RACK_STATE_VERSION_V4)
        .unwrap();
    assert_eq!(
        DrumRackSpec::decode_and_migrate_state(&legacy).unwrap(),
        spec
    );
    let filter =
        NativeDeviceState::new(DeviceTypeId::from_static("hex.filter"), 1, vec![1, 2, 3]).unwrap();
    let filter = PadEffect {
        id: NonZeroU8::MIN,
        bypassed: true,
        state: filter,
    };
    spec.pads[0].effects.push(filter.clone());
    assert!(
        spec.encode_state_version(DRUM_RACK_STATE_VERSION_V4)
            .is_err()
    );
    let encoded = spec.encode_state().unwrap();
    assert_eq!(DrumRackSpec::decode_state(&encoded).unwrap(), spec);
    spec.pads[0].effects = vec![filter; MAX_PAD_EFFECTS + 1];
    assert!(spec.encode_state().is_err());
    spec.set_pad_state(id(1), None).unwrap();
    assert!(spec.pads[0].effects.is_empty());
}

#[test]
fn pad_preflight_and_release_reach_beyond_the_first_sixteen_loaded_chains() {
    let children = child_registry();
    let def = DrumRackDefinition::new(&children).unwrap();
    let mut spec = DrumRackSpec::empty_grid(id(1), 36, 17).unwrap();
    for pad in &mut spec.pads {
        pad.state = Some(synth_state(0.5, 0));
    }
    let prepared = def
        .prepare_instrument(
            &spec.encode_state().unwrap(),
            &context(&EMPTY_DEVICE_RESOURCES),
        )
        .unwrap();
    let mut runtime = prepared
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime();
    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 52,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 3,
            occurrence_id: 1,
        },
    ];
    let mut frames = [[0.; 2]; 8];
    runtime
        .preflight_events(&events, frames.len(), &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    runtime.process_block(&events, &mut frames, &EMPTY_DEVICE_RESOURCES);
    assert_ne!(frames[0], [0.; 2]);
    assert_eq!(frames[7], [0.; 2]);
}

#[test]
fn drum_rack_automates_master_gain_per_sample_and_copies_targets() {
    struct GainRamp;
    impl crate::NativeParameterAutomation for GainRamp {
        fn parameter_ids(&self) -> &[ParameterId] {
            static IDS: [ParameterId; 1] = [PARAM_DRUM_RACK_GAIN];
            &IDS
        }
        fn value_at(&self, parameter: ParameterId, offset: usize) -> Option<ParameterValue> {
            (parameter == PARAM_DRUM_RACK_GAIN).then_some(ParameterValue::Float(if offset < 4 {
                0.25
            } else {
                2.0
            }))
        }
    }

    static TEST_SYNTH: TestPadSynthDef = TestPadSynthDef;
    static DEFS: [&dyn NativeInstrumentDefinition; 1] = [&TEST_SYNTH];
    let children = NativeInstrumentRegistry::new(&DEFS).unwrap();
    let rack_def = DrumRackDefinition::new(&children).unwrap();

    let mut spec = DrumRackSpec::empty_grid(id(1), 36, 4).unwrap();
    spec.pads[0].state = Some(TEST_SYNTH.default_state().unwrap());
    let state = spec.encode_state().unwrap();

    let semantics = rack_def
        .parameter_semantics_for_state(&state, PARAM_DRUM_RACK_GAIN)
        .unwrap()
        .expect("gain semantics");
    assert_eq!(
        semantics.automation,
        hex_lattice_contract::ParameterAutomation::DeviceArrangementEnvelope
    );
    assert_eq!(
        semantics.modulation,
        hex_lattice_contract::ParameterModulation::SampleRate
    );

    let prepared = rack_def
        .prepare_instrument(&state, &context(&EMPTY_DEVICE_RESOURCES))
        .unwrap();
    let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
    assert_eq!(factory.parameter_automation_descriptors().len(), 1);
    assert_eq!(
        factory.parameter_modulation_semantics(PARAM_DRUM_RACK_GAIN),
        Some(semantics)
    );
    let mut pair = crate::NativeInstrumentRuntimePair::new(
        factory.as_ref(),
        NativeInstrumentRuntimeLimits {
            max_pair_bytes: 2 * 1024 * 1024,
            max_events_per_block: 64,
            max_active_occurrences: 64,
            max_tail_frames: 48_000,
        },
    )
    .unwrap();
    let events = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 36,
        velocity: 127,
    }];
    let mut out = [[0.0_f32; 2]; 8];
    pair.begin_block();
    pair.process_block_with_clock_and_automation(
        &events,
        &mut out,
        None,
        &[],
        &GainRamp,
        &EMPTY_DEVICE_RESOURCES,
    )
    .unwrap();
    pair.commit_block();
    assert!(out[0][0].abs() > 0.0);
    assert!((out[4][0] / out[0][0] - 8.0).abs() < 1e-4);
    let mut copied = [None; 1];
    pair.copy_committed_parameter_targets(&[PARAM_DRUM_RACK_GAIN], &mut copied)
        .unwrap();
    assert_eq!(copied[0], Some(ParameterValue::Float(2.0)));
}
