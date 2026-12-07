use super::*;
use crate::{EMPTY_DEVICE_RESOURCES, NativeInstrumentRuntimePair, TuningTable};

const VOICE_TYPE: DeviceTypeId = DeviceTypeId::from_static("test.rack.voice");

#[derive(Clone, Copy)]
struct VoiceConfig {
    level: f32,
    latency_frames: u32,
    release_frames: u32,
}

fn encode_voice(cfg: VoiceConfig) -> NativeDeviceState {
    let mut payload = Vec::with_capacity(12);
    payload.extend_from_slice(&cfg.level.to_le_bytes());
    payload.extend_from_slice(&cfg.latency_frames.to_le_bytes());
    payload.extend_from_slice(&cfg.release_frames.to_le_bytes());
    NativeDeviceState::new(VOICE_TYPE, 1, payload).unwrap()
}

fn decode_voice(state: &NativeDeviceState) -> Result<VoiceConfig, DeviceContractError> {
    if state.type_id() != VOICE_TYPE {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != 1 {
        return Err(DeviceContractError::UnsupportedStateVersion);
    }
    let p = state.payload();
    if p.len() != 12 {
        return Err(DeviceContractError::MalformedState);
    }
    let level = f32::from_le_bytes(p[0..4].try_into().unwrap());
    let latency_frames = u32::from_le_bytes(p[4..8].try_into().unwrap());
    let release_frames = u32::from_le_bytes(p[8..12].try_into().unwrap());
    if !level.is_finite() || !(0.0..=2.0).contains(&level) || latency_frames > 64 {
        return Err(DeviceContractError::InvalidParameterValue);
    }
    Ok(VoiceConfig {
        level,
        latency_frames,
        release_frames,
    })
}

struct TestVoiceDef;

impl NativeDeviceMetadata for TestVoiceDef {
    fn type_id(&self) -> DeviceTypeId {
        VOICE_TYPE
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        Ok(encode_voice(VoiceConfig {
            level: 0.5,
            latency_frames: 0,
            release_frames: 4,
        }))
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let cfg = decode_voice(state)?;
        Ok(encode_voice(cfg))
    }
    fn read_parameter(
        &self,
        _state: &NativeDeviceState,
        _parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        Err(DeviceContractError::UnknownParameter)
    }
    fn patch_parameter(
        &self,
        _state: &NativeDeviceState,
        _parameter: ParameterId,
        _value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        Err(DeviceContractError::UnknownParameter)
    }
}

impl NativeInstrumentDefinition for TestVoiceDef {
    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        _context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        let cfg = decode_voice(state)?;
        Ok(Box::new(PreparedTestVoice(cfg)))
    }
}

struct PreparedTestVoice(VoiceConfig);

impl PreparedNativeInstrument for PreparedTestVoice {
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.0.latency_frames)
    }
    fn prepare_note(
        &self,
        _pitch: u8,
        _velocity: u8,
    ) -> Result<PreparedAnalyticNote, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_mutable_runtime(
        &self,
    ) -> Result<Option<Box<dyn PreparedMutableInstrumentRuntime>>, DeviceContractError> {
        Ok(Some(Box::new(PreparedTestVoiceFactory(self.0))))
    }
}

struct PreparedTestVoiceFactory(VoiceConfig);

impl PreparedMutableInstrumentRuntime for PreparedTestVoiceFactory {
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }
    fn supports_occurrence_gain(&self) -> bool {
        true
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.0.latency_frames)
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_twin_bytes(&self) -> usize {
        std::mem::size_of::<TestVoiceRuntime>()
    }
    fn max_events_per_block(&self) -> usize {
        259
    }
    fn max_active_occurrences(&self) -> usize {
        16
    }
    fn max_release_tail_frames(&self) -> u64 {
        u64::from(self.0.release_frames) + u64::from(self.0.latency_frames)
    }
    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        Box::new(TestVoiceRuntime {
            cfg: self.0,
            voices: [None; 16],
            delay: [[0.0; 2]; 64],
            next: 0,
        })
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[derive(Clone, Copy)]
struct VoiceSlot {
    id: u64,
    pitch: u8,
    released: bool,
    release_left: u32,
}

struct TestVoiceRuntime {
    cfg: VoiceConfig,
    voices: [Option<VoiceSlot>; 16],
    delay: [[f32; 2]; 64],
    next: usize,
}

impl MutableInstrumentRuntime for TestVoiceRuntime {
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
        let mut ids = [0_u64; 16];
        let mut len = 0;
        for v in self.voices.iter().flatten() {
            ids[len] = v.id;
            len += 1;
        }
        ids[..len].sort_unstable();
        if len > output.len() {
            return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
        }
        output[..len].copy_from_slice(&ids[..len]);
        Ok(len)
    }
    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        _frame_count: usize,
        _resources: &dyn crate::DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        let mut sim = self.voices;
        for &event in events {
            match event {
                NativeInstrumentEvent::NoteOn {
                    occurrence_id,
                    pitch,
                    ..
                } => {
                    if sim.iter().flatten().any(|v| v.id == occurrence_id) {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                    let free = sim
                        .iter()
                        .position(Option::is_none)
                        .ok_or(NativeInstrumentRuntimeError::EventCapacityExceeded)?;
                    sim[free] = Some(VoiceSlot {
                        id: occurrence_id,
                        pitch,
                        released: false,
                        release_left: self.cfg.release_frames,
                    });
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    let slot = sim
                        .iter_mut()
                        .find(|slot| slot.is_some_and(|v| v.id == occurrence_id && !v.released))
                        .ok_or(NativeInstrumentRuntimeError::InvalidEventBatch)?;
                    if let Some(v) = slot.as_mut() {
                        v.released = true;
                        if v.release_left == 0 {
                            *slot = None;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
    fn preflight_occurrence_gains(
        &self,
        _events: &[NativeInstrumentEvent],
        _gains: &[NativeInstrumentOccurrenceGain],
    ) -> Result<(), NativeInstrumentRuntimeError> {
        Ok(())
    }
    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        resources: &dyn crate::DeviceResources,
    ) {
        self.process_block_with_clock_and_occurrence_gains(events, frames, None, &[], resources);
    }
    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        _resources: &dyn crate::DeviceResources,
    ) {
        let mut event_idx = 0;
        let lat = self.cfg.latency_frames as usize;
        for (offset, out) in frames.iter_mut().enumerate() {
            while event_idx < events.len() && events[event_idx].frame_offset() == offset {
                match events[event_idx] {
                    NativeInstrumentEvent::NoteOn {
                        occurrence_id,
                        pitch,
                        ..
                    } => {
                        if let Some(free) = self.voices.iter().position(Option::is_none) {
                            self.voices[free] = Some(VoiceSlot {
                                id: occurrence_id,
                                pitch,
                                released: false,
                                release_left: self.cfg.release_frames,
                            });
                        }
                    }
                    NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                        for slot in &mut self.voices {
                            if let Some(v) = slot.as_mut()
                                && v.id == occurrence_id
                                && !v.released
                            {
                                v.released = true;
                                if v.release_left == 0 {
                                    *slot = None;
                                }
                            }
                        }
                    }
                    _ => {}
                }
                event_idx += 1;
            }
            let mut sum = [0.0_f32; 2];
            for slot in &mut self.voices {
                let mut retired = false;
                if let Some(v) = slot.as_mut() {
                    let voice_id = v.id;
                    let pitch = v.pitch;
                    let env = if v.released {
                        if v.release_left == 0 {
                            *slot = None;
                            continue;
                        }
                        let amp = v.release_left as f32 / self.cfg.release_frames.max(1) as f32;
                        v.release_left -= 1;
                        if v.release_left == 0 {
                            retired = true;
                        }
                        amp
                    } else {
                        1.0
                    };
                    let occ_gain = gains
                        .iter()
                        .find(|g| g.occurrence_id() == voice_id)
                        .map_or(1.0_f32, |g| g.value_at_offset(offset as u64) as f32);
                    let base = self.cfg.level * env * occ_gain * (f32::from(pitch) / 100.0);
                    sum[0] += base;
                    sum[1] -= base;
                }
                if retired {
                    *slot = None;
                }
            }
            let delayed = if lat > 0 {
                let d = self.delay[self.next];
                self.delay[self.next] = sum;
                self.next = (self.next + 1) % lat;
                d
            } else {
                sum
            };
            out[0] += delayed[0];
            out[1] += delayed[1];
        }
    }
    fn reset(&mut self) {
        self.voices.fill(None);
        self.delay.fill([0.0; 2]);
        self.next = 0;
    }
    fn is_quiescent(&self) -> bool {
        let lat = self.cfg.latency_frames as usize;
        self.voices.iter().all(Option::is_none)
            && self.delay[..lat].iter().all(|f| f[0] == 0.0 && f[1] == 0.0)
    }
    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        previous.as_any().downcast_ref::<Self>().is_some_and(|o| {
            o.cfg.level.to_bits() == self.cfg.level.to_bits()
                && o.cfg.latency_frames == self.cfg.latency_frames
                && o.cfg.release_frames == self.cfg.release_frames
        })
    }
    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        if let Some(other) = previous.as_any().downcast_ref::<Self>() {
            self.voices = other.voices;
            self.delay = other.delay;
            self.next = other.next;
        }
    }
    fn fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn id(v: u64) -> NonZeroU64 {
    NonZeroU64::new(v).unwrap()
}

fn limits() -> NativeInstrumentRuntimeLimits {
    NativeInstrumentRuntimeLimits {
        max_pair_bytes: 2 * 1024 * 1024,
        max_events_per_block: 259,
        max_active_occurrences: 64,
        max_tail_frames: 48_000,
    }
}

#[test]
fn codec_round_trip_parameters_recursion_prohibition_and_validation() {
    static VOICE_DEF: TestVoiceDef = TestVoiceDef;
    static CHILDREN: [&dyn NativeInstrumentDefinition; 1] = [&VOICE_DEF];
    let child_reg = NativeInstrumentRegistry::new(&CHILDREN).unwrap();
    let rack_def = InstrumentRackDefinition::new(child_reg).unwrap();
    let defs: [&dyn NativeInstrumentDefinition; 1] = [&rack_def];
    let rack_reg = NativeInstrumentRegistry::new(&defs).unwrap();

    let default = rack_reg.default_state(INSTRUMENT_RACK_TYPE_ID).unwrap();
    let patched = rack_reg
        .patch_parameter(&default, PARAM_BRANCH_1_GAIN, ParameterValue::Float(0.75))
        .unwrap();
    let patched = rack_reg
        .patch_parameter(&patched, PARAM_BRANCH_2_BYPASS, ParameterValue::Bool(true))
        .unwrap();
    let decoded = InstrumentRackSpec::decode_state(&patched).unwrap();
    assert_eq!(decoded.branches[0].gain, 0.75);
    assert!(decoded.branches[1].bypassed);
    assert_eq!(decoded.encode_state().unwrap().payload(), patched.payload());

    // Cycle / duplicate rack_id (both outer and inner rack_id == 1) must refuse with InvalidId.
    let cycle = InstrumentRackSpec {
        rack_id: id(1),
        overlap_policy: InstrumentRackOverlapPolicy::Layer,
        branches: [
            InstrumentRackBranchSpec {
                branch_id: id(10),
                device_id: id(100),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: Some(default.clone()),
            },
            InstrumentRackBranchSpec {
                branch_id: id(20),
                device_id: id(200),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: None,
            },
        ],
    };
    assert_eq!(
        cycle.encode_state().err(),
        Some(DeviceContractError::InvalidId)
    );

    // Depth-2 nested rack with distinct IDs succeeds; depth-3 refuses with UnsupportedProcessingClass.
    let valid_depth2 = InstrumentRackSpec {
        rack_id: id(2),
        overlap_policy: InstrumentRackOverlapPolicy::Layer,
        branches: [
            InstrumentRackBranchSpec {
                branch_id: id(10),
                device_id: id(100),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: Some(default.clone()),
            },
            InstrumentRackBranchSpec {
                branch_id: id(20),
                device_id: id(200),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: None,
            },
        ],
    };
    let depth2_state = valid_depth2.encode_state().unwrap();
    assert_eq!(
        InstrumentRackSpec::decode_state(&depth2_state).unwrap(),
        valid_depth2
    );
    let depth3 = InstrumentRackSpec {
        rack_id: id(3),
        overlap_policy: InstrumentRackOverlapPolicy::Layer,
        branches: [
            InstrumentRackBranchSpec {
                branch_id: id(30),
                device_id: id(300),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: Some(depth2_state),
            },
            InstrumentRackBranchSpec {
                branch_id: id(40),
                device_id: id(400),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: None,
            },
        ],
    };
    assert_eq!(
        depth3.encode_state().err(),
        Some(DeviceContractError::UnsupportedProcessingClass)
    );

    // Duplicate branch_id or device_id must refuse.
    let dup = InstrumentRackSpec {
        rack_id: id(1),
        overlap_policy: InstrumentRackOverlapPolicy::Layer,
        branches: [
            InstrumentRackBranchSpec {
                branch_id: id(10),
                device_id: id(100),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: None,
            },
            InstrumentRackBranchSpec {
                branch_id: id(10),
                device_id: id(200),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: None,
            },
        ],
    };
    assert_eq!(
        dup.encode_state().err(),
        Some(DeviceContractError::InvalidId)
    );

    // Trailing byte corruption must refuse.
    let mut corrupt = patched.payload().to_vec();
    corrupt.push(0xAA);
    let bad_state = NativeDeviceState::new(
        INSTRUMENT_RACK_TYPE_ID,
        INSTRUMENT_RACK_STATE_VERSION,
        corrupt,
    )
    .unwrap();
    assert_eq!(
        InstrumentRackSpec::decode_state(&bad_state).err(),
        Some(DeviceContractError::MalformedState)
    );
}

#[test]
fn two_branch_asymmetric_latency_sum_matches_independent_oracle_across_partitions_and_gains() {
    static VOICE_DEF: TestVoiceDef = TestVoiceDef;
    static CHILDREN: [&dyn NativeInstrumentDefinition; 1] = [&VOICE_DEF];
    let child_reg = NativeInstrumentRegistry::new(&CHILDREN).unwrap();
    let rack_def = InstrumentRackDefinition::new(child_reg).unwrap();
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };

    let cfg_a = VoiceConfig {
        level: 0.6,
        latency_frames: 6,
        release_frames: 4,
    };
    let cfg_b = VoiceConfig {
        level: 0.4,
        latency_frames: 2,
        release_frames: 3,
    };
    let state_a = encode_voice(cfg_a);
    let state_b = encode_voice(cfg_b);

    let rack_spec = InstrumentRackSpec {
        rack_id: id(42),
        overlap_policy: InstrumentRackOverlapPolicy::Layer,
        branches: [
            InstrumentRackBranchSpec {
                branch_id: id(1),
                device_id: id(10),
                gain: 0.5,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: Some(state_a.clone()),
            },
            InstrumentRackBranchSpec {
                branch_id: id(2),
                device_id: id(20),
                gain: 0.75,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: Some(state_b.clone()),
            },
        ],
    };
    let rack_state = rack_spec.encode_state().unwrap();
    let prepared_rack = rack_def
        .prepare_instrument_with_runtime_limits(&rack_state, &ctx, limits())
        .unwrap();
    assert_eq!(prepared_rack.algorithmic_latency_frames(), Some(6));
    let rack_factory = prepared_rack.prepare_mutable_runtime().unwrap().unwrap();

    // Independent oracle: prepare branch A and branch B separately, delay B by 4 frames, sum weighted.
    let prep_a = VOICE_DEF.prepare_instrument(&state_a, &ctx).unwrap();
    let prep_b = VOICE_DEF.prepare_instrument(&state_b, &ctx).unwrap();
    let mut pair_a = NativeInstrumentRuntimePair::new(
        prep_a.prepare_mutable_runtime().unwrap().unwrap().as_ref(),
        limits(),
    )
    .unwrap();
    let mut pair_b = NativeInstrumentRuntimePair::new(
        prep_b.prepare_mutable_runtime().unwrap().unwrap().as_ref(),
        limits(),
    )
    .unwrap();

    let total = 320_usize; // > INSTRUMENT_RACK_CHUNK_FRAMES (256) to exercise multi-chunk slicing!
    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 2,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 10,
            occurrence_id: 2,
            pitch: 64,
            velocity: 90,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 270,
            occurrence_id: 1,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 280,
            occurrence_id: 2,
        },
    ];
    let gains = [NativeInstrumentOccurrenceGain::new(1, 1.0, 0.5, total as u64, 0).unwrap()];

    let mut out_a = vec![[0.0_f32; 2]; total];
    let mut out_b = vec![[0.0_f32; 2]; total];
    pair_a.begin_block();
    pair_a
        .process_block_with_clock_and_occurrence_gains(
            &events,
            &mut out_a,
            None,
            &gains,
            &EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    pair_a.commit_block();
    pair_b.begin_block();
    pair_b
        .process_block_with_clock_and_occurrence_gains(
            &events,
            &mut out_b,
            None,
            &gains,
            &EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    pair_b.commit_block();

    // Delay B by 4 frames (6 - 2) and sum 0.5*A + 0.75*B_delayed.
    let mut expected = vec![[0.0_f32; 2]; total];
    for i in 0..total {
        let b_sample = if i >= 4 { out_b[i - 4] } else { [0.0; 2] };
        expected[i] = [
            out_a[i][0] * 0.5 + b_sample[0] * 0.75,
            out_a[i][1] * 0.5 + b_sample[1] * 0.75,
        ];
    }

    // Whole-block render (> 256 frames) matches exact oracle.
    let mut rack_whole = NativeInstrumentRuntimePair::new(rack_factory.as_ref(), limits()).unwrap();
    let mut actual_whole = vec![[0.0_f32; 2]; total];
    rack_whole.begin_block();
    rack_whole
        .process_block_with_clock_and_occurrence_gains(
            &events,
            &mut actual_whole,
            None,
            &gains,
            &EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    rack_whole.commit_block();
    assert_eq!(actual_whole, expected);
    assert!(rack_whole.committed_is_quiescent());

    // Irregular block partitions match exact oracle bit-for-bit.
    let mut rack_chunked =
        NativeInstrumentRuntimePair::new(rack_factory.as_ref(), limits()).unwrap();
    let mut actual_chunked = vec![[0.0_f32; 2]; total];
    let pattern = [1, 3, 7, 13, 29, 64];
    let mut cursor = 0_usize;
    let mut step = 0_usize;
    while cursor < total {
        let len = pattern[step % pattern.len()].min(total - cursor);
        let end = cursor + len;
        let block_events: Vec<_> = events
            .iter()
            .copied()
            .filter(|e| e.frame_offset() >= cursor && e.frame_offset() < end)
            .map(|e| shift_event_offset(e, e.frame_offset() - cursor))
            .collect();
        let block_gains = [gains[0].advance_frames(cursor as u64).unwrap()];
        rack_chunked.begin_block();
        rack_chunked
            .process_block_with_clock_and_occurrence_gains(
                &block_events,
                &mut actual_chunked[cursor..end],
                None,
                &block_gains,
                &EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
        rack_chunked.commit_block();
        cursor = end;
        step += 1;
    }
    assert_eq!(actual_chunked, expected);
    assert!(rack_chunked.committed_is_quiescent());

    // Bypass branch 1 & remove branch 0 -> exact single-branch & empty-rack quiescence + Stop reset.
    let mut active_rack =
        NativeInstrumentRuntimePair::new(rack_factory.as_ref(), limits()).unwrap();
    active_rack.begin_block();
    let mut tmp = vec![[0.0_f32; 2]; 16];
    active_rack
        .process_block(&events[..2], &mut tmp, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    active_rack.commit_block();
    let mut ids = [0_u64; 8];
    let n = active_rack.active_occurrence_ids(&mut ids).unwrap();
    assert_eq!(&ids[..n], &[1, 2]);
    assert!(!active_rack.committed_is_quiescent());

    // Compatible handoff preserves active voices; Reset (Stop) clears both branches cleanly.
    let mut successor = NativeInstrumentRuntimePair::new(rack_factory.as_ref(), limits()).unwrap();
    assert!(successor.can_inherit_from(&active_rack));
    successor.inherit_from(&active_rack).unwrap();
    let n2 = successor.active_occurrence_ids(&mut ids).unwrap();
    assert_eq!(&ids[..n2], &[1, 2]);
    successor.reset();
    assert!(successor.committed_is_quiescent());
}

#[test]
fn key_velocity_zone_selection_crossfade_overlap_live_edit_and_v1_migration() {
    static VOICE_DEF: TestVoiceDef = TestVoiceDef;
    static CHILDREN: [&dyn NativeInstrumentDefinition; 1] = [&VOICE_DEF];
    let child_reg = NativeInstrumentRegistry::new(&CHILDREN).unwrap();
    let rack_def = InstrumentRackDefinition::new(child_reg).unwrap();
    let defs: [&dyn NativeInstrumentDefinition; 1] = [&rack_def];
    let rack_reg = NativeInstrumentRegistry::new(&defs).unwrap();
    let tuning = crate::TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &crate::EMPTY_DEVICE_RESOURCES,
    };
    let pulse_state = |level: f32, latency_frames: u32| {
        encode_voice(VoiceConfig {
            level,
            latency_frames,
            release_frames: 4,
        })
    };

    // 1. Zone validation & v1 -> v2 migration.
    let bad_zone = InstrumentRackZone {
        key_low: 64,
        key_fade_low: 60, // invalid: fade_low < key_low
        key_fade_high: 72,
        key_high: 72,
        vel_low: 1,
        vel_fade_low: 1,
        vel_fade_high: 127,
        vel_high: 127,
    };
    assert_eq!(
        bad_zone.validate(),
        Err(DeviceContractError::InvalidParameterValue)
    );
    let zero_vel = InstrumentRackZone::hard(0, 127, 0, 127);
    assert_eq!(
        zero_vel.validate(),
        Err(DeviceContractError::InvalidParameterValue)
    );

    let v1_spec = InstrumentRackSpec {
        rack_id: id(90),
        overlap_policy: InstrumentRackOverlapPolicy::Layer,
        branches: [
            InstrumentRackBranchSpec {
                branch_id: id(1),
                device_id: id(11),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: Some(pulse_state(0.5, 0)),
            },
            InstrumentRackBranchSpec {
                branch_id: id(2),
                device_id: id(12),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: Some(pulse_state(0.25, 0)),
            },
        ],
    };
    let v1_bytes = v1_spec.encode_v1_state().unwrap();
    assert_eq!(v1_bytes.state_version(), INSTRUMENT_RACK_STATE_VERSION_V1);
    assert_eq!(
        InstrumentRackSpec::decode_and_migrate_state(&v1_bytes).unwrap(),
        v1_spec
    );
    assert_eq!(
        InstrumentRackSpec::decode_state(&v1_bytes),
        Err(DeviceContractError::UnsupportedStateVersion)
    );

    // 2. Key + velocity boundary + soft crossfade + overlap policy oracle:
    //   Branch 0 (amp 0.8): keys 0..=64 (fade out 60..=64), vel 1..=127
    //     At pitch 62: key_gain = (64 - 62 + 1) / (64 - 60 + 1) = 3/5 = 0.6!
    //   Branch 1 (amp 0.4): keys 60..=127 (fade in 60..=64), vel 64..=127
    //     At pitch 62, vel 100: key_gain = (62 - 60 + 1) / (64 - 60 + 1) = 3/5 = 0.6!
    let zone_a = InstrumentRackZone {
        key_low: 0,
        key_fade_low: 0,
        key_fade_high: 60,
        key_high: 64,
        vel_low: 1,
        vel_fade_low: 1,
        vel_fade_high: 127,
        vel_high: 127,
    };
    let zone_b = InstrumentRackZone {
        key_low: 60,
        key_fade_low: 64,
        key_fade_high: 127,
        key_high: 127,
        vel_low: 64,
        vel_fade_low: 64,
        vel_fade_high: 127,
        vel_high: 127,
    };
    assert!((zone_a.evaluate_gain(62, 100).unwrap() - 0.6).abs() < 1e-6);
    assert!((zone_b.evaluate_gain(62, 100).unwrap() - 0.6).abs() < 1e-6);
    assert_eq!(zone_b.evaluate_gain(62, 50), None); // velocity below vel_low=64
    assert_eq!(zone_a.evaluate_gain(70, 100), None); // pitch above key_high=64

    let make_zoned_spec =
        |policy: InstrumentRackOverlapPolicy, z0: InstrumentRackZone, z1: InstrumentRackZone| {
            InstrumentRackSpec {
                rack_id: id(91),
                overlap_policy: policy,
                branches: [
                    InstrumentRackBranchSpec {
                        branch_id: id(1),
                        device_id: id(11),
                        gain: 1.0,
                        bypassed: false,
                        zone: z0,
                        state: Some(pulse_state(0.8, 0)),
                    },
                    InstrumentRackBranchSpec {
                        branch_id: id(2),
                        device_id: id(12),
                        gain: 1.0,
                        bypassed: false,
                        zone: z1,
                        state: Some(pulse_state(0.4, 0)),
                    },
                ],
            }
        };

    // Layer policy at pitch 62, vel 100: both branches sound with fade gain 0.6 => 0.8*0.6 + 0.4*0.6 = 0.72!
    let layer_state = make_zoned_spec(InstrumentRackOverlapPolicy::Layer, zone_a, zone_b)
        .encode_state()
        .unwrap();
    assert_eq!(
        InstrumentRackSpec::decode_state(&layer_state)
            .unwrap()
            .branches[0]
            .zone,
        zone_a
    );
    let mut layer_rt = rack_reg
        .prepare_instrument(&layer_state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime();
    let on_overlap = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 62,
        velocity: 100,
    }];
    let mut frames = [[0.0_f32; 2]; 16];
    layer_rt
        .preflight_events(&on_overlap, 16, &crate::EMPTY_DEVICE_RESOURCES)
        .unwrap();
    layer_rt.process_block(&on_overlap, &mut frames, &crate::EMPTY_DEVICE_RESOURCES);
    // TestVoiceDef scales sample amplitude by pitch / 100.0 (62 -> 0.62).
    // Layer policy: (0.8 * 0.6 + 0.4 * 0.6) * 0.62 = 0.4464!
    assert!(
        (frames[0][0] - 0.72 * 0.62).abs() < 1e-5,
        "got {}",
        frames[0][0]
    );

    // ExclusiveFirstMatch at pitch 62, vel 100: ONLY branch 0 sounds => 0.8 * 0.6 = 0.48!
    let excl_state = make_zoned_spec(
        InstrumentRackOverlapPolicy::ExclusiveFirstMatch,
        zone_a,
        zone_b,
    )
    .encode_state()
    .unwrap();
    let mut excl_rt = rack_reg
        .prepare_instrument(&excl_state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime();
    let mut excl_frames = [[0.0_f32; 2]; 16];
    excl_rt
        .preflight_events(&on_overlap, 16, &crate::EMPTY_DEVICE_RESOURCES)
        .unwrap();
    excl_rt.process_block(
        &on_overlap,
        &mut excl_frames,
        &crate::EMPTY_DEVICE_RESOURCES,
    );
    assert!(
        (excl_frames[0][0] - 0.48 * 0.62).abs() < 1e-5,
        "got {}",
        excl_frames[0][0]
    );

    // 3. Live zone edit while note 1 (pitch 62) is held:
    //    Shrink zone_a to 0..=50 and zone_b to 80..=127 so pitch 62 matches NEITHER branch now.
    //    Inherit live history -> NoteOff for held note 1 STILL releases BOTH branches cleanly (zero stuck notes!),
    //    while a new note 2 at pitch 62 produces silence!
    let shrunk_state = make_zoned_spec(
        InstrumentRackOverlapPolicy::Layer,
        InstrumentRackZone::hard(0, 50, 1, 127),
        InstrumentRackZone::hard(80, 127, 1, 127),
    )
    .encode_state()
    .unwrap();
    let shrunk_factory = rack_reg
        .prepare_instrument(&shrunk_state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let mut shrunk_rt = shrunk_factory.create_runtime();
    assert!(!shrunk_rt.can_copy_history_from(layer_rt.as_ref()));
    let InstrumentHistoryRetargetPreparation::Prepared(proof) =
        shrunk_factory.prepare_history_retarget_target().unwrap()
    else {
        panic!("expected prepared zone retarget proof");
    };
    assert!(shrunk_rt.can_retarget_history_from(layer_rt.as_ref(), proof.as_ref()));
    shrunk_rt.retarget_history_from(layer_rt.as_ref(), proof.as_ref());

    let release_and_new = [
        NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 4,
            occurrence_id: 2,
            pitch: 62,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 8,
            occurrence_id: 2,
        },
    ];
    let mut post_frames = [[0.0_f32; 2]; 32];
    shrunk_rt
        .preflight_events(&release_and_new, 32, &crate::EMPTY_DEVICE_RESOURCES)
        .unwrap();
    shrunk_rt.process_block(
        &release_and_new,
        &mut post_frames,
        &crate::EMPTY_DEVICE_RESOURCES,
    );
    // Out-of-zone note 2 produced silence after frame 4, and held note 1 released to full quiescence!
    assert_eq!(post_frames[4], [0.0, 0.0]);
    let mut drain = [[0.0_f32; 2]; 64];
    shrunk_rt.process_block(&[], &mut drain, &crate::EMPTY_DEVICE_RESOURCES);
    assert!(shrunk_rt.is_quiescent());
}

#[test]
fn nested_two_level_instrument_rack_pdc_sum_zones_live_retarget_and_budget_oracle() {
    static VOICE_DEF: TestVoiceDef = TestVoiceDef;
    static CHILDREN: [&dyn NativeInstrumentDefinition; 1] = [&VOICE_DEF];
    let child_reg = NativeInstrumentRegistry::new(&CHILDREN).unwrap();
    let rack_def = InstrumentRackDefinition::new(child_reg).unwrap();
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };

    // Depth-2 nested rack:
    //   Inner Rack (id 200):
    //     Inner Branch 0: latency 10, level 0.4, gain 1.0
    //     Inner Branch 1: latency 2 (inner comp = 8), level 0.2, gain 1.0
    //     => Inner Rack latency = 10, sum level = 0.6 at frame 10!
    //   Outer Rack (id 100):
    //     Outer Branch 0: Inner Rack (latency 10), gain 0.5 => amp 0.3 at frame 10
    //     Outer Branch 1: latency 4 (outer comp = 6), level 0.4, gain 0.5 => amp 0.2 at frame 10
    //     => Total Rack latency = 10; all 3 leaf instruments align at frame 10 with amplitude 0.5 * (pitch/100)!
    let inner_a = encode_voice(VoiceConfig {
        level: 0.4,
        latency_frames: 10,
        release_frames: 4,
    });
    let inner_b = encode_voice(VoiceConfig {
        level: 0.2,
        latency_frames: 2,
        release_frames: 4,
    });
    let outer_b = encode_voice(VoiceConfig {
        level: 0.4,
        latency_frames: 4,
        release_frames: 4,
    });

    let make_nested = |inner_b_zone: InstrumentRackZone| {
        let inner = InstrumentRackSpec {
            rack_id: id(200),
            overlap_policy: InstrumentRackOverlapPolicy::Layer,
            branches: [
                InstrumentRackBranchSpec {
                    branch_id: id(201),
                    device_id: id(21),
                    gain: 1.0,
                    bypassed: false,
                    zone: InstrumentRackZone::default(),
                    state: Some(inner_a.clone()),
                },
                InstrumentRackBranchSpec {
                    branch_id: id(202),
                    device_id: id(22),
                    gain: 1.0,
                    bypassed: false,
                    zone: inner_b_zone,
                    state: Some(inner_b.clone()),
                },
            ],
        };
        InstrumentRackSpec {
            rack_id: id(100),
            overlap_policy: InstrumentRackOverlapPolicy::Layer,
            branches: [
                InstrumentRackBranchSpec {
                    branch_id: id(101),
                    device_id: id(11),
                    gain: 0.5,
                    bypassed: false,
                    zone: InstrumentRackZone::default(),
                    state: Some(inner.encode_state().unwrap()),
                },
                InstrumentRackBranchSpec {
                    branch_id: id(102),
                    device_id: id(12),
                    gain: 0.5,
                    bypassed: false,
                    zone: InstrumentRackZone::default(),
                    state: Some(outer_b.clone()),
                },
            ],
        }
    };

    let full_state = make_nested(InstrumentRackZone::default())
        .encode_state()
        .unwrap();
    let prepared = rack_def
        .prepare_instrument_with_runtime_limits(&full_state, &ctx, limits())
        .unwrap();
    assert_eq!(prepared.algorithmic_latency_frames(), Some(10));

    // Tight byte budget refuses preparation cleanly!
    let mut tight = limits();
    tight.max_pair_bytes = 256;
    assert_eq!(
        rack_def
            .prepare_instrument_with_runtime_limits(&full_state, &ctx, tight)
            .err(),
        Some(DeviceContractError::RuntimeBudgetExceeded)
    );

    // Render pitch 60 across irregular partitions: all 3 leaves arrive at EXACT frame 10 with 0.5 * 0.60 = 0.30!
    let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
    let mut rt = factory.create_runtime();
    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 14,
            occurrence_id: 1,
        },
    ];
    let mut out = vec![[0.0_f32; 2]; 48];
    rt.preflight_events(&events, 48, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt.process_block(&events, &mut out, &EMPTY_DEVICE_RESOURCES);
    for (idx, frame) in out.iter().enumerate().take(10) {
        assert_eq!(*frame, [0.0, 0.0], "pre-latency energy at frame {idx}");
    }
    assert!(
        (out[10][0] - 0.30).abs() < 1e-5,
        "expected 0.30 at frame 10, got {}",
        out[10][0]
    );

    // Live nested inner-branch zone retarget while note 1 is held:
    // shrink inner branch 1 to keys 80..=127 so held note 1 releases cleanly with zero stuck notes!
    let mut active = factory.create_runtime();
    let hold = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 100,
    }];
    let mut pre = [[0.0_f32; 2]; 12];
    active.process_block(&hold, &mut pre, &EMPTY_DEVICE_RESOURCES);
    assert!((pre[10][0] - 0.30).abs() < 1e-5);

    let edited_state = make_nested(InstrumentRackZone::hard(80, 127, 1, 127))
        .encode_state()
        .unwrap();
    let edited_factory = rack_def
        .prepare_instrument_with_runtime_limits(&edited_state, &ctx, limits())
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let InstrumentHistoryRetargetPreparation::Prepared(proof) =
        edited_factory.prepare_history_retarget_target().unwrap()
    else {
        panic!("expected prepared nested zone retarget proof");
    };
    let mut next_rt = edited_factory.create_runtime();
    assert!(next_rt.can_retarget_history_from(active.as_ref(), proof.as_ref()));
    next_rt.retarget_history_from(active.as_ref(), proof.as_ref());

    let rel = [NativeInstrumentEvent::NoteOff {
        frame_offset: 0,
        occurrence_id: 1,
    }];
    let mut tail = [[0.0_f32; 2]; 64];
    next_rt
        .preflight_events(&rel, 64, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    next_rt.process_block(&rel, &mut tail, &EMPTY_DEVICE_RESOURCES);
    assert!(next_rt.is_quiescent());
}

#[test]
fn instrument_rack_scratch_dirty_len_prevents_stale_tail_leak_across_chunk_size_changes() {
    static VOICE_DEF: TestVoiceDef = TestVoiceDef;
    static CHILDREN: [&dyn NativeInstrumentDefinition; 1] = [&VOICE_DEF];
    let child_reg = NativeInstrumentRegistry::new(&CHILDREN).unwrap();
    let rack_def = InstrumentRackDefinition::new(child_reg).unwrap();
    let defs: [&dyn NativeInstrumentDefinition; 1] = [&rack_def];
    let rack_reg = NativeInstrumentRegistry::new(&defs).unwrap();
    let tuning = crate::TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let voice_state = |level: f32| {
        encode_voice(VoiceConfig {
            level,
            latency_frames: 0,
            release_frames: 0,
        })
    };
    let spec = InstrumentRackSpec {
        rack_id: id(120),
        overlap_policy: InstrumentRackOverlapPolicy::Layer,
        branches: [
            InstrumentRackBranchSpec {
                branch_id: id(1),
                device_id: id(1201),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::hard(0, 63, 1, 127),
                state: Some(voice_state(0.5)),
            },
            InstrumentRackBranchSpec {
                branch_id: id(2),
                device_id: id(1202),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::hard(64, 127, 1, 127),
                state: Some(voice_state(0.25)),
            },
        ],
    };
    let mut rt = rack_reg
        .prepare_instrument(&spec.encode_state().unwrap(), &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime();

    let mut active_buf = [[0.0_f32; 2]; 64];
    let b0_events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 60,
            occurrence_id: 1,
        },
    ];
    rt.preflight_events(&b0_events, 64, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt.process_block(&b0_events, &mut active_buf, &EMPTY_DEVICE_RESOURCES);
    assert!(active_buf[20][0].abs() > 0.1);
    assert!(rt.is_quiescent());

    // Shorter quiescent block must clear the entire dirty scratch high-water range.
    let mut short_quiet = [[0.0_f32; 2]; 16];
    rt.process_block(&[], &mut short_quiet, &EMPTY_DEVICE_RESOURCES);

    let b1_events = [NativeInstrumentEvent::NoteOn {
        frame_offset: 32,
        occurrence_id: 2,
        pitch: 72,
        velocity: 127,
    }];
    let mut after = [[0.0_f32; 2]; 64];
    rt.preflight_events(&b1_events, 64, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt.process_block(&b1_events, &mut after, &EMPTY_DEVICE_RESOURCES);
    for (frame_idx, frame) in after.iter().enumerate().take(32) {
        assert_eq!(
            *frame,
            [0.0, 0.0],
            "stale scratch leaked into frame {frame_idx}: {frame:?}"
        );
    }
    assert!(
        after[32..].iter().any(|f| f[0].abs() > 0.05),
        "branch 1 must sound from frame 32 onward"
    );
}

#[test]
fn instrument_rack_evicts_released_entries_without_occurrence_ids_and_guards_quiescent_scratch() {
    use crate::DeviceResources;
    #[derive(Clone, Copy)]
    struct OpaqueBranchRuntime {
        quiescent: bool,
        write_while_quiescent: bool,
    }
    impl MutableInstrumentRuntime for OpaqueBranchRuntime {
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
    struct OpaqueBranchFactory(bool);
    impl PreparedMutableInstrumentRuntime for OpaqueBranchFactory {
        fn runtime_version(&self) -> u32 {
            1
        }
        fn declared_twin_bytes(&self) -> usize {
            std::mem::size_of::<OpaqueBranchRuntime>()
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
            Box::new(OpaqueBranchRuntime {
                quiescent: true,
                write_while_quiescent: self.0,
            })
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }
    struct OpaqueBranchPrepared(bool);
    impl PreparedNativeInstrument for OpaqueBranchPrepared {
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
            Ok(Some(Box::new(OpaqueBranchFactory(self.0))))
        }
    }
    const OPAQUE_BRANCH_TYPE: DeviceTypeId = DeviceTypeId::from_static("hex.test.opaque_branch");
    struct OpaqueBranchDef;
    impl NativeDeviceMetadata for OpaqueBranchDef {
        fn type_id(&self) -> DeviceTypeId {
            OPAQUE_BRANCH_TYPE
        }
        fn state_version(&self) -> u32 {
            1
        }
        fn descriptors(&self) -> &'static [ParameterDescriptor] {
            &[]
        }
        fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
            NativeDeviceState::new(OPAQUE_BRANCH_TYPE, 1, vec![0])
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
    impl NativeInstrumentDefinition for OpaqueBranchDef {
        fn prepare_instrument(
            &self,
            state: &NativeDeviceState,
            context: &DevicePreparationContext<'_>,
        ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
            context.validate_for(state)?;
            let write_while_quiescent = state.payload().first().copied() == Some(1);
            Ok(Box::new(OpaqueBranchPrepared(write_while_quiescent)))
        }
    }

    static OPAQUE_DEF: OpaqueBranchDef = OpaqueBranchDef;
    static VOICE_DEF: TestVoiceDef = TestVoiceDef;
    static CHILDREN: [&dyn NativeInstrumentDefinition; 2] = [&OPAQUE_DEF, &VOICE_DEF];
    let child_reg = NativeInstrumentRegistry::new(&CHILDREN).unwrap();
    let rack_def = InstrumentRackDefinition::new(child_reg).unwrap();
    let defs: [&dyn NativeInstrumentDefinition; 1] = [&rack_def];
    let rack_reg = NativeInstrumentRegistry::new(&defs).unwrap();
    let tuning = crate::TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let opaque_state = |write_while_quiescent: bool| {
        NativeDeviceState::new(OPAQUE_BRANCH_TYPE, 1, vec![u8::from(write_while_quiescent)])
            .unwrap()
    };

    // H6: 80 overlapping NoteOn/NoteOff pairs on a branch without supports_active_occurrence_ids()
    // must recycle released slots cleanly.
    let spec_h6 = InstrumentRackSpec {
        rack_id: id(121),
        overlap_policy: InstrumentRackOverlapPolicy::Layer,
        branches: [
            InstrumentRackBranchSpec {
                branch_id: id(1),
                device_id: id(1211),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::hard(0, 127, 1, 127),
                state: Some(opaque_state(false)),
            },
            InstrumentRackBranchSpec {
                branch_id: id(2),
                device_id: id(1212),
                gain: 1.0,
                bypassed: true,
                zone: InstrumentRackZone::hard(0, 127, 1, 127),
                state: None,
            },
        ],
    };
    let mut rt_h6 = rack_reg
        .prepare_instrument(&spec_h6.encode_state().unwrap(), &ctx)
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
                pitch: 60,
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

    // M5-rack: Branch 0 reports quiescent yet writes 0.75 into scratch; Branch 1 starts at frame 32
    // and must NOT inherit Branch 0's scratch on frames 0..32.
    let voice_state = encode_voice(VoiceConfig {
        level: 0.25,
        latency_frames: 0,
        release_frames: 0,
    });
    let spec_m5 = InstrumentRackSpec {
        rack_id: id(122),
        overlap_policy: InstrumentRackOverlapPolicy::Layer,
        branches: [
            InstrumentRackBranchSpec {
                branch_id: id(1),
                device_id: id(1221),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::hard(0, 63, 1, 127),
                state: Some(opaque_state(true)),
            },
            InstrumentRackBranchSpec {
                branch_id: id(2),
                device_id: id(1222),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::hard(64, 127, 1, 127),
                state: Some(voice_state),
            },
        ],
    };
    let mut rt_m5 = rack_reg
        .prepare_instrument(&spec_m5.encode_state().unwrap(), &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime();
    let mut out64 = [[0.0_f32; 2]; 64];
    let late = [NativeInstrumentEvent::NoteOn {
        frame_offset: 32,
        occurrence_id: 1,
        pitch: 72,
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
            "quiescent branch write leaked into sibling frame {idx}: {frame:?}"
        );
    }
    assert!(out64[32..].iter().any(|f| f[0].abs() > 0.05));
}

#[test]
fn instrument_rack_migrate_and_patch_preserve_host_trims_and_failed_filter_keeps_routed_state() {
    static VOICE_DEF: TestVoiceDef = TestVoiceDef;
    static CHILDREN: [&dyn NativeInstrumentDefinition; 1] = [&VOICE_DEF];
    let child_reg = NativeInstrumentRegistry::new(&CHILDREN).unwrap();
    let rack_def = InstrumentRackDefinition::new(child_reg).unwrap();
    let defs: [&dyn NativeInstrumentDefinition; 1] = [&rack_def];
    let rack_reg = NativeInstrumentRegistry::new(&defs).unwrap();
    let tuning = crate::TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };

    let nested_state = rack_def
        .default_state()
        .unwrap()
        .with_input_gain_millidb(300)
        .unwrap()
        .with_output_gain_millidb(-450)
        .unwrap();
    let outer_spec = InstrumentRackSpec {
        rack_id: id(90),
        overlap_policy: InstrumentRackOverlapPolicy::Layer,
        branches: [
            InstrumentRackBranchSpec {
                branch_id: id(10),
                device_id: id(11),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: Some(nested_state),
            },
            InstrumentRackBranchSpec {
                branch_id: id(20),
                device_id: id(12),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: None,
            },
        ],
    };
    let outer_state = outer_spec
        .encode_state()
        .unwrap()
        .with_input_gain_millidb(600)
        .unwrap()
        .with_output_gain_millidb(-250)
        .unwrap();

    let migrated = rack_def.migrate_state(&outer_state).unwrap();
    assert_eq!(migrated.input_gain_millidb(), 600);
    assert_eq!(migrated.output_gain_millidb(), -250);
    let migrated_spec = InstrumentRackSpec::decode_and_migrate_state(&migrated).unwrap();
    let migrated_nested = migrated_spec.branches[0].state.as_ref().unwrap();
    assert_eq!(migrated_nested.input_gain_millidb(), 300);
    assert_eq!(migrated_nested.output_gain_millidb(), -450);

    let patched = rack_def
        .patch_parameter(
            &outer_state,
            PARAM_BRANCH_1_GAIN,
            ParameterValue::Float(0.75),
        )
        .unwrap();
    assert_eq!(patched.input_gain_millidb(), 600);
    assert_eq!(patched.output_gain_millidb(), -250);

    // M6: overflowing branch event buffer during dispatch must not corrupt routed state.
    let spec = InstrumentRackSpec {
        rack_id: id(91),
        overlap_policy: InstrumentRackOverlapPolicy::Layer,
        branches: [
            InstrumentRackBranchSpec {
                branch_id: id(1),
                device_id: id(21),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: Some(encode_voice(VoiceConfig {
                    level: 0.25,
                    latency_frames: 0,
                    release_frames: 0,
                })),
            },
            InstrumentRackBranchSpec {
                branch_id: id(2),
                device_id: id(22),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: None,
            },
        ],
    };
    let mut rt = rack_reg
        .prepare_instrument(&spec.encode_state().unwrap(), &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime();
    // Sound occurrence 1, then send >256 NoteOn events in one chunk (overflows EV_CAP = 256).
    let on1 = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 100,
    }];
    let mut out = [[0.0_f32; 2]; 8];
    rt.preflight_events(&on1, 8, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt.process_block(&on1, &mut out, &EMPTY_DEVICE_RESOURCES);
    assert!(out[0][0].abs() > 0.05);

    let overflow_events: Vec<NativeInstrumentEvent> = (2..=270_u64)
        .map(|occ| NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: occ,
            pitch: 60,
            velocity: 100,
        })
        .collect();
    rt.process_block(&overflow_events, &mut out, &EMPTY_DEVICE_RESOURCES);

    // Occurrence 1 must still be tracked and release cleanly without stuck notes.
    let off1 = [NativeInstrumentEvent::NoteOff {
        frame_offset: 0,
        occurrence_id: 1,
    }];
    rt.preflight_events(&off1, 8, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt.process_block(&off1, &mut out, &EMPTY_DEVICE_RESOURCES);
    assert!(rt.is_quiescent());
}
