use super::*;
use hex_lattice::{
    EMPTY_DEVICE_RESOURCES, NativeDeviceDefinition, NativeParameterAutomation, OutputTail,
    PreparedNativeProcessor,
};
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceMetadata, NativeDeviceState, ParameterAutomation, ParameterId,
    ParameterModulation, ParameterValue,
};

struct RampAutomation {
    ids: Vec<ParameterId>,
    start: f32,
    end: f32,
    length: usize,
    offset_base: usize,
}

impl NativeParameterAutomation for RampAutomation {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids
    }
    fn value_at(&self, id: ParameterId, frame_offset: usize) -> Option<ParameterValue> {
        if !self.ids.contains(&id) {
            return None;
        }
        let frame = (self.offset_base + frame_offset).min(self.length);
        let t = frame as f32 / self.length.max(1) as f32;
        Some(ParameterValue::Float(
            self.start + (self.end - self.start) * t,
        ))
    }
}

fn parameter(index: usize) -> ParameterId {
    DESCRIPTORS[index].id
}

fn patch(state: &NativeDeviceState, index: usize, value: ParameterValue) -> NativeDeviceState {
    DEFINITION
        .patch_parameter(state, parameter(index), value)
        .unwrap()
}

fn signal(frequency: f64) -> Vec<[f32; 2]> {
    (0..8192)
        .map(|sample| {
            let sample =
                (std::f64::consts::TAU * frequency * f64::from(sample) / 48_000.0).sin() as f32;
            [sample; 2]
        })
        .collect()
}

fn render(state: &NativeDeviceState, signal: &mut [[f32; 2]], block: usize) {
    let mut runtime = FilterDefinition::prepare_owned(state, 48_000, &[])
        .unwrap()
        .create_runtime();
    for block in signal.chunks_mut(block) {
        runtime.process_block(block, &EMPTY_DEVICE_RESOURCES);
    }
}

fn power(signal: &[[f32; 2]]) -> f32 {
    signal[4096..].iter().map(|frame| frame[0] * frame[0]).sum()
}

#[test]
fn cutoff_type_and_slope_follow_the_audio_response_and_dry_is_transparent() {
    let low = DEFINITION.default_state().unwrap();
    let high = patch(&low, TYPE, ParameterValue::Choice(1));
    let steep = patch(&low, SLOPE, ParameterValue::Choice(1));
    let dry = patch(&low, MIX, ParameterValue::Float(0.0));
    let mut pass = signal(4000.0);
    let input = pass.clone();
    let mut stop = input.clone();
    let mut steep_stop = input.clone();
    let mut dry_output = input.clone();
    render(&high, &mut pass, 127);
    render(&low, &mut stop, 127);
    render(&steep, &mut steep_stop, 127);
    render(&dry, &mut dry_output, 127);
    assert!(power(&pass) > 0.95 * power(&input));
    assert!(power(&stop) < power(&input) * 0.005);
    assert!(power(&steep_stop) < power(&stop) * 0.005);
    assert_eq!(dry_output, input);
    assert!(response(&low, 48_000).unwrap()[128][1] < response(&high, 48_000).unwrap()[128][1]);
}

#[test]
fn cutoff_modulation_respects_polarity_stereo_phase_and_block_partition() {
    let state = DEFINITION.default_state().unwrap();
    let positive = patch(&state, ENV_AMOUNT, ParameterValue::Float(3.0));
    let negative = patch(&state, ENV_AMOUNT, ParameterValue::Float(-3.0));
    let lfo = patch(&state, LFO_AMOUNT, ParameterValue::Float(2.0));
    let lfo = patch(&lfo, LFO_PHASE, ParameterValue::Float(180.0));
    let input = signal(2000.0);
    let mut closed = input.clone();
    let mut open = input.clone();
    let mut whole = input.clone();
    let mut partitioned = input.clone();
    render(&negative, &mut closed, 256);
    render(&positive, &mut open, 256);
    render(&lfo, &mut whole, 8192);
    render(&lfo, &mut partitioned, 113);
    assert!(power(&open) > power(&closed) * 10.0);
    assert_eq!(whole, partitioned);
    assert!(whole.iter().any(|frame| (frame[0] - frame[1]).abs() > 0.1));
}

#[test]
fn codec_round_trips_and_refuses_unvalidated_values_and_formats() {
    let original = DEFINITION.default_state().unwrap();
    let changed = patch(&original, CUTOFF, ParameterValue::Float(100.0));
    assert_eq!(DEFINITION.migrate_state(&changed).unwrap(), changed);
    assert_eq!(
        DEFINITION.read_parameter(&changed, parameter(CUTOFF)),
        Ok(ParameterValue::Float(100.0))
    );
    assert!(
        DEFINITION
            .patch_parameter(&changed, parameter(CUTOFF), ParameterValue::Float(f32::NAN))
            .is_err()
    );
    for version in [VERSION + 1, VERSION] {
        let broken = NativeDeviceState::new(TYPE_ID, version, vec![0; 4]).unwrap();
        assert!(DEFINITION.migrate_state(&broken).is_err());
    }
}

#[test]
fn all_parameters_declare_automation_and_continuous_declare_sample_rate_modulation() {
    let state = DEFINITION.default_state().unwrap();
    let continuous = [
        parameter::CUTOFF,
        parameter::RESONANCE,
        parameter::MORPH,
        parameter::MIX,
        parameter::LFO_AMOUNT,
        parameter::LFO_RATE,
        parameter::LFO_PHASE,
        parameter::ENV_AMOUNT,
        parameter::ENV_RELEASE,
        parameter::ENV_ATTACK,
    ];
    for id in continuous {
        assert_eq!(
            DEFINITION.supports_parameter_automation(&state, id),
            Ok(true)
        );
        let semantics = DEFINITION
            .parameter_semantics_for_state(&state, id)
            .unwrap()
            .expect("semantics declared");
        assert_eq!(semantics.modulation, ParameterModulation::SampleRate);
        assert_eq!(
            semantics.automation,
            ParameterAutomation::DeviceArrangementEnvelope
        );
        let prepared = FilterDefinition::prepare_owned(&state, 48_000, &[id]).unwrap();
        assert!(prepared.supports_parameter_automation(id));
        assert_eq!(prepared.parameter_modulation_semantics(id), Some(semantics));
        assert!(prepared.parameter_automation_descriptor(id).is_some());
    }

    for discrete in [
        parameter::TYPE,
        parameter::SLOPE,
        parameter::LFO_SHAPE,
        parameter::CIRCUIT,
        parameter::LFO_SYNC,
        parameter::LFO_SYNC_RATE,
        parameter::LFO_STEREO_MODE,
        parameter::ENV_KEY_ROUTING,
    ] {
        assert_eq!(
            DEFINITION.supports_parameter_automation(&state, discrete),
            Ok(true)
        );
        let semantics = DEFINITION
            .parameter_semantics_for_state(&state, discrete)
            .unwrap()
            .expect("discrete choice semantics declared");
        assert_eq!(
            semantics.automation,
            ParameterAutomation::DeviceArrangementEnvelope
        );
        assert_eq!(semantics.modulation, ParameterModulation::Unsupported);
        let prepared = FilterDefinition::prepare_owned(&state, 48_000, &[discrete]).unwrap();
        assert!(prepared.supports_parameter_automation(discrete));
        assert_eq!(
            prepared.parameter_modulation_semantics(discrete),
            Some(semantics)
        );
        assert!(prepared.parameter_automation_descriptor(discrete).is_some());
    }

    let unknown = ParameterId::from_static(99);
    assert_eq!(
        DEFINITION.supports_parameter_automation(&state, unknown),
        Ok(false)
    );
    assert_eq!(
        FilterDefinition::prepare_owned(&state, 48_000, &[unknown]).err(),
        Some(DeviceContractError::UnknownParameter)
    );
}

#[test]
fn automated_discrete_choices_update_filter_topology_lfo_and_routing_cleanly() {
    struct StepChoice {
        ids: Vec<ParameterId>,
        values: Vec<(ParameterId, ParameterValue)>,
    }
    impl NativeParameterAutomation for StepChoice {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.ids
        }
        fn value_at(
            &self,
            parameter: ParameterId,
            _sample_offset: usize,
        ) -> Option<ParameterValue> {
            self.values
                .iter()
                .find(|(id, _)| *id == parameter)
                .map(|(_, value)| *value)
        }
    }

    let mut state = DEFINITION.default_state().unwrap();
    state = patch(&state, CUTOFF, ParameterValue::Float(1200.0));
    state = patch(&state, RESONANCE, ParameterValue::Float(35.0));
    state = patch(&state, LFO_AMOUNT, ParameterValue::Float(1.5));
    state = patch(&state, ENV_AMOUNT, ParameterValue::Float(1.5));
    state = patch(&state, DRIVE, ParameterValue::Float(12.0));

    let discrete_ids = [
        parameter::TYPE,
        parameter::SLOPE,
        parameter::LFO_SHAPE,
        parameter::CIRCUIT,
        parameter::LFO_SYNC,
        parameter::LFO_SYNC_RATE,
        parameter::LFO_STEREO_MODE,
        parameter::ENV_KEY_ROUTING,
    ];
    use crate::inline_owned::InlinePreparedProcessor;
    use hex_lattice::{NativeProcessorRuntime, StereoFrame};
    let prepared = FilterDefinition::prepare_owned(&state, 48_000, &discrete_ids).unwrap();
    let mut runtime = prepared.create_inline_runtime();

    let signal: Vec<StereoFrame> = (0..128)
        .map(|i| {
            let phase = i as f32 * 0.25;
            [phase.sin() * 0.5, (phase * 0.5).cos() * 0.25]
        })
        .collect();

    // Baseline low-pass 12 dB.
    let mut lp_out = signal.clone();
    runtime
        .process_block_with_automation(
            &mut lp_out,
            None,
            &StepChoice {
                ids: discrete_ids.to_vec(),
                values: vec![
                    (parameter::TYPE, ParameterValue::Choice(0)),
                    (parameter::SLOPE, ParameterValue::Choice(0)),
                    (parameter::LFO_SHAPE, ParameterValue::Choice(0)),
                    (parameter::CIRCUIT, ParameterValue::Choice(0)),
                    (parameter::LFO_SYNC, ParameterValue::Choice(0)),
                    (parameter::LFO_SYNC_RATE, ParameterValue::Choice(2)),
                    (parameter::LFO_STEREO_MODE, ParameterValue::Choice(0)),
                    (parameter::ENV_KEY_ROUTING, ParameterValue::Choice(0)),
                ],
            },
            &EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();

    // Switch across all 8 discrete choices (HP / Comb / Vowel / Resample, 24 dB, S&H, drive circuit, sync, spin, left key).
    let mut switched_outputs = Vec::new();
    for (mode, shape, circuit, routing) in [(1, 5, 2, 1), (7, 2, 3, 2), (8, 4, 4, 3), (9, 1, 1, 4)]
    {
        let mut block = signal.clone();
        runtime
            .process_block_with_automation(
                &mut block,
                None,
                &StepChoice {
                    ids: discrete_ids.to_vec(),
                    values: vec![
                        (parameter::TYPE, ParameterValue::Choice(mode)),
                        (parameter::SLOPE, ParameterValue::Choice(1)),
                        (parameter::LFO_SHAPE, ParameterValue::Choice(shape)),
                        (parameter::CIRCUIT, ParameterValue::Choice(circuit)),
                        (parameter::LFO_SYNC, ParameterValue::Choice(1)),
                        (parameter::LFO_SYNC_RATE, ParameterValue::Choice(4)),
                        (parameter::LFO_STEREO_MODE, ParameterValue::Choice(1)),
                        (parameter::ENV_KEY_ROUTING, ParameterValue::Choice(routing)),
                    ],
                },
                &EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
        assert!(
            block
                .iter()
                .all(|frame| frame[0].is_finite() && frame[1].is_finite()),
            "mode {mode} produced non-finite output"
        );
        switched_outputs.push(block);
    }
    assert_ne!(
        switched_outputs[0], lp_out,
        "automated discrete choice change must audibly change filter output"
    );
}

#[test]
fn automated_cutoff_sweep_matches_across_block_partitions_and_preserves_bypass() {
    let state = DEFINITION.default_state().unwrap();
    let prepared = FilterDefinition::prepare_owned(&state, 48_000, &[parameter::CUTOFF]).unwrap();
    let input = signal(4000.0);

    let mut whole = input.clone();
    let mut rt_whole = prepared.create_runtime();
    let auto_whole = RampAutomation {
        ids: vec![parameter::CUTOFF],
        start: 150.0,
        end: 12_000.0,
        length: input.len(),
        offset_base: 0,
    };
    rt_whole
        .process_block_with_automation(&mut whole, None, &auto_whole, &EMPTY_DEVICE_RESOURCES)
        .unwrap();

    let mut partitioned = input.clone();
    let mut rt_part = prepared.create_runtime();
    let mut offset = 0;
    for chunk in partitioned.chunks_mut(113) {
        let auto = RampAutomation {
            ids: vec![parameter::CUTOFF],
            start: 150.0,
            end: 12_000.0,
            length: input.len(),
            offset_base: offset,
        };
        rt_part
            .process_block_with_automation(chunk, None, &auto, &EMPTY_DEVICE_RESOURCES)
            .unwrap();
        offset += chunk.len();
    }

    assert_eq!(whole, partitioned);
    let early_power: f32 = whole[256..1024].iter().map(|f| f[0] * f[0]).sum();
    let late_power: f32 = whole[7168..7936].iter().map(|f| f[0] * f[0]).sum();
    assert!(
        late_power > early_power * 20.0,
        "automated cutoff opening must raise high-frequency power ({early_power} -> {late_power})"
    );

    let mut bypassed = input.clone();
    let mut rt_bypass = prepared.create_runtime();
    rt_bypass
        .process_bypassed_block_with_automation(
            &mut bypassed,
            None,
            &auto_whole,
            &EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    assert_eq!(bypassed, input);
}

#[test]
fn finite_output_tail_drains_deterministically_even_at_extreme_resonance() {
    let state = DEFINITION.default_state().unwrap();
    let extreme = patch(&state, CUTOFF, ParameterValue::Float(20.0));
    let extreme = patch(&extreme, RESONANCE, ParameterValue::Float(100.0));
    let extreme = patch(&extreme, SLOPE, ParameterValue::Choice(1));
    let extreme = patch(&extreme, LFO_AMOUNT, ParameterValue::Float(1.0));
    let extreme = patch(&extreme, ENV_AMOUNT, ParameterValue::Float(2.0));

    let prepared = FilterDefinition::prepare_owned(&extreme, 48_000, &[]).unwrap();
    let OutputTail::Finite { max_tail_frames } = prepared.output_tail() else {
        panic!("hex.filter must declare a finite OutputTail");
    };
    assert!(max_tail_frames > 0 && max_tail_frames <= 48_000 * 6);

    let mut runtime = prepared.create_runtime();
    assert!(runtime.is_quiescent(), "fresh runtime starts quiescent");

    let mut impulse = [[0.0_f32; 2]; 256];
    impulse[0] = [1.0, -1.0];
    runtime.process_block(&mut impulse, &EMPTY_DEVICE_RESOURCES);
    assert!(
        !runtime.is_quiescent(),
        "resonant impulse must excite filter history"
    );

    let mut silence = vec![[0.0_f32; 2]; max_tail_frames as usize];
    for chunk in silence.chunks_mut(256) {
        runtime.process_block(chunk, &EMPTY_DEVICE_RESOURCES);
    }
    assert!(
        runtime.is_quiescent(),
        "filter must become quiescent within max_tail_frames"
    );
    assert!(silence.iter().flatten().all(|s| s.is_finite()));

    let mut after = [[0.0_f32; 2]; 128];
    runtime.process_block(&mut after, &EMPTY_DEVICE_RESOURCES);
    assert_eq!(after, [[0.0_f32; 2]; 128]);
}

#[test]
fn sample_rate_cutoff_modulation_tracks_without_five_ms_lag() {
    struct StepModulation {
        id: [ParameterId; 1],
        sample_rate_modulated: bool,
    }
    impl NativeParameterAutomation for StepModulation {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.id
        }
        fn value_at(&self, id: ParameterId, frame_offset: usize) -> Option<ParameterValue> {
            if id != self.id[0] {
                return None;
            }
            // Step immediately from 100 Hz to 16 kHz at sample 8.
            Some(ParameterValue::Float(if frame_offset < 8 {
                100.0
            } else {
                16_000.0
            }))
        }
        fn has_sample_rate_modulation(&self, parameter: ParameterId) -> bool {
            self.sample_rate_modulated && parameter == self.id[0]
        }
    }

    let state = patch(
        &DEFINITION.default_state().unwrap(),
        CUTOFF,
        ParameterValue::Float(100.0),
    );
    let prepared = FilterDefinition::prepare_owned(&state, 48_000, &[parameter::CUTOFF]).unwrap();

    // 8 kHz tone: strongly attenuated at 100 Hz, nearly transparent at 16 kHz.
    let input: Vec<[f32; 2]> = (0..64)
        .map(|i| {
            let s = (std::f64::consts::TAU * 8_000.0 * i as f64 / 48_000.0).sin() as f32;
            [s, s]
        })
        .collect();

    let mut modulated = input.clone();
    let mut rt_mod = prepared.create_runtime();
    rt_mod
        .process_block_with_automation(
            &mut modulated,
            None,
            &StepModulation {
                id: [parameter::CUTOFF],
                sample_rate_modulated: true,
            },
            &EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();

    let mut automated = input;
    let mut rt_auto = prepared.create_runtime();
    rt_auto
        .process_block_with_automation(
            &mut automated,
            None,
            &StepModulation {
                id: [parameter::CUTOFF],
                sample_rate_modulated: false,
            },
            &EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();

    // Within the first 32 samples after the step (~0.67 ms, well inside the 5 ms ramp),
    // sample-rate modulation must track immediately and pass far more 8 kHz energy than
    // stepped automation's 5 ms anti-zipper ramp.
    let mod_energy: f32 = modulated[16..48].iter().map(|f| f[0] * f[0]).sum();
    let auto_energy: f32 = automated[16..48].iter().map(|f| f[0] * f[0]).sum();
    assert!(
        mod_energy > auto_energy * 4.0 && mod_energy > 5.0,
        "sample-rate cutoff modulation must bypass the 5 ms ramp (mod={mod_energy}, auto={auto_energy})"
    );
}

#[test]
fn env_attack_and_release_modulation_matches_across_partitions() {
    let base = patch(
        &DEFINITION.default_state().unwrap(),
        ENV_AMOUNT,
        ParameterValue::Float(3.0),
    );
    let prepared = FilterDefinition::prepare_owned(
        &base,
        48_000,
        &[parameter::ENV_RELEASE, parameter::ENV_ATTACK],
    )
    .unwrap();

    let mut input = signal(2_000.0);
    input.truncate(1024);
    for frame in &mut input[512..] {
        *frame = [0.0, 0.0];
    }

    let mut whole = input.clone();
    let mut rt_whole = prepared.create_runtime();
    let auto_whole = RampAutomation {
        ids: vec![parameter::ENV_RELEASE, parameter::ENV_ATTACK],
        start: 5.0,
        end: 150.0,
        length: input.len(),
        offset_base: 0,
    };
    rt_whole
        .process_block_with_automation(&mut whole, None, &auto_whole, &EMPTY_DEVICE_RESOURCES)
        .unwrap();

    let mut partitioned = input.clone();
    let mut rt_part = prepared.create_runtime();
    let mut offset = 0;
    for chunk in partitioned.chunks_mut(73) {
        let auto = RampAutomation {
            ids: vec![parameter::ENV_RELEASE, parameter::ENV_ATTACK],
            start: 5.0,
            end: 150.0,
            length: input.len(),
            offset_base: offset,
        };
        rt_part
            .process_block_with_automation(chunk, None, &auto, &EMPTY_DEVICE_RESOURCES)
            .unwrap();
        offset += chunk.len();
    }
    assert_eq!(whole, partitioned);
}

#[test]
fn historical_v1_state_migrates_losslessly_and_renders_identically() {
    // Construct an exact historical 13-word (52-byte) v1 payload (low-pass, 12 dB, 1400 Hz, 35% res).
    let v1_words: [u32; V1_COUNT] = [
        0,                   // TYPE: low-pass
        0,                   // SLOPE: 12 db
        1400.0f32.to_bits(), // CUTOFF
        35.0f32.to_bits(),   // RESONANCE
        50.0f32.to_bits(),   // MORPH
        100.0f32.to_bits(),  // MIX
        0.0f32.to_bits(),    // LFO_AMOUNT
        0.5f32.to_bits(),    // LFO_RATE
        0,                   // LFO_SHAPE
        0.0f32.to_bits(),    // LFO_PHASE
        0.0f32.to_bits(),    // ENV_AMOUNT
        120.0f32.to_bits(),  // ENV_RELEASE
        5.0f32.to_bits(),    // ENV_ATTACK
    ];
    let v1_state = NativeDeviceState::new(
        TYPE_ID,
        V1_VERSION,
        v1_words.into_iter().flat_map(u32::to_le_bytes).collect(),
    )
    .unwrap();
    let migrated = DEFINITION.migrate_state(&v1_state).unwrap();
    assert_eq!(migrated.state_version(), VERSION);
    assert_eq!(migrated.payload().len(), COUNT * WORD_BYTES);
    assert_eq!(
        DEFINITION.read_parameter(&migrated, parameter::CUTOFF),
        Ok(ParameterValue::Float(1400.0))
    );
    assert_eq!(
        DEFINITION.read_parameter(&migrated, parameter::CIRCUIT),
        Ok(ParameterValue::Choice(0))
    );
    assert_eq!(
        DEFINITION.read_parameter(&migrated, parameter::DRIVE),
        Ok(ParameterValue::Float(0.0))
    );

    let mut direct_v1 = signal(2500.0);
    let mut migrated_v2 = direct_v1.clone();
    render(&v1_state, &mut direct_v1, 128);
    render(&migrated, &mut migrated_v2, 128);
    assert_eq!(direct_v1, migrated_v2);

    // Historical v1 payload with out-of-range v2-only mode must be rejected.
    let mut bad_v1 = v1_words;
    bad_v1[TYPE] = 7;
    let bad_v1_state = NativeDeviceState::new(
        TYPE_ID,
        V1_VERSION,
        bad_v1.into_iter().flat_map(u32::to_le_bytes).collect(),
    )
    .unwrap();
    assert_eq!(
        DEFINITION.migrate_state(&bad_v1_state),
        Err(DeviceContractError::MalformedState)
    );
}

#[test]
fn extended_auto_filter_modes_circuits_and_modulated_response_behave_deterministically() {
    let base = DEFINITION.default_state().unwrap();
    // Verify all 5 new filter modes (dj, notch+lp, comb, resampling, vowel) render finite,
    // distinct, block-partition-invariant audio and valid response curves.
    for mode_idx in 5..=9u32 {
        let mut st = patch(&base, TYPE, ParameterValue::Choice(mode_idx));
        st = patch(&st, CUTOFF, ParameterValue::Float(1200.0));
        st = patch(&st, RESONANCE, ParameterValue::Float(55.0));
        st = patch(&st, MORPH, ParameterValue::Float(25.0));

        let input = signal(1500.0);
        let mut whole = input.clone();
        let mut split = input.clone();
        render(&st, &mut whole, 8192);
        render(&st, &mut split, 97);
        assert_eq!(
            whole, split,
            "mode {mode_idx} must be block-partition invariant"
        );
        assert!(whole.iter().flatten().all(|s| s.is_finite()));

        let resp = response(&st, 48_000).unwrap();
        let mod_resp = modulated_response(&st, 48_000, 1.5).unwrap();
        assert!(resp.iter().flatten().all(|v| v.is_finite()));
        assert!(mod_resp.iter().flatten().all(|v| v.is_finite()));
        assert_ne!(
            resp, mod_resp,
            "mode {mode_idx} modulated response must track offset"
        );
    }

    // Circuit variants + drive produce distinct harmonic coloration vs clean.
    let clean = patch(&base, DRIVE, ParameterValue::Float(0.0));
    let mut clean_out = signal(400.0);
    render(&clean, &mut clean_out, 128);
    for circuit in 1..=4u32 {
        let mut driven = patch(&base, CIRCUIT, ParameterValue::Choice(circuit));
        driven = patch(&driven, DRIVE, ParameterValue::Float(18.0));
        let mut out = signal(400.0);
        render(&driven, &mut out, 128);
        assert!(out.iter().flatten().all(|s| s.is_finite()));
        assert_ne!(out, clean_out, "circuit {circuit} + drive must color audio");
    }
}

#[test]
fn beat_synced_lfo_stereo_spin_sample_and_hold_and_keyed_envelope_hold_work() {
    struct FixedTempoClock(u32);
    impl hex_lattice::NativeInstrumentClock for FixedTempoClock {
        fn beat_at_offset(&self, _offset: usize) -> Option<u64> {
            None
        }
        fn tempo_micro_bpm_at_offset(&self, _offset: usize) -> Option<u32> {
            Some(self.0)
        }
    }

    let base = DEFINITION.default_state().unwrap();
    // 1. Beat-synced LFO responds to host clock tempo changes (60 BPM vs 180 BPM).
    let mut synced = patch(&base, LFO_AMOUNT, ParameterValue::Float(2.5));
    synced = patch(&synced, LFO_SYNC, ParameterValue::Choice(1));
    synced = patch(&synced, LFO_SYNC_RATE, ParameterValue::Choice(2)); // 1/4 note
    let prep_sync = FilterDefinition::prepare_owned(&synced, 48_000, &[]).unwrap();
    let mut slow_out = signal(1800.0);
    let mut fast_out = slow_out.clone();
    let mut rt_slow = prep_sync.create_runtime();
    let mut rt_fast = prep_sync.create_runtime();
    let slow_clk = FixedTempoClock(60_000_000);
    let fast_clk = FixedTempoClock(180_000_000);
    rt_slow.process_block_with_clock(&mut slow_out, Some(&slow_clk), &EMPTY_DEVICE_RESOURCES);
    rt_fast.process_block_with_clock(&mut fast_out, Some(&fast_clk), &EMPTY_DEVICE_RESOURCES);
    assert_ne!(slow_out, fast_out, "beat-synced LFO must follow host tempo");

    // 2. Stereo spin produces L/R divergence even when LFO_PHASE == 0.
    let mut spin = patch(&base, LFO_AMOUNT, ParameterValue::Float(2.0));
    spin = patch(&spin, LFO_RATE, ParameterValue::Float(6.0));
    spin = patch(&spin, LFO_STEREO_MODE, ParameterValue::Choice(1));
    spin = patch(&spin, LFO_SPIN, ParameterValue::Float(35.0));
    let mut spin_out = signal(1800.0);
    render(&spin, &mut spin_out, 128);
    assert!(
        spin_out.iter().any(|f| (f[0] - f[1]).abs() > 0.05),
        "stereo spin must diverge L/R LFO modulation"
    );

    // 3. Sample-and-hold (shape 5) is deterministic across arbitrary block partitions.
    let mut sh = patch(&base, LFO_AMOUNT, ParameterValue::Float(2.0));
    sh = patch(&sh, LFO_RATE, ParameterValue::Float(12.0));
    sh = patch(&sh, LFO_SHAPE, ParameterValue::Choice(5));
    let mut sh_whole = signal(1800.0);
    let mut sh_part = sh_whole.clone();
    render(&sh, &mut sh_whole, 8192);
    render(&sh, &mut sh_part, 79);
    assert_eq!(sh_whole, sh_part);

    // 4. Envelope key routing (left vs right) and peak-hold window.
    let mut key_left = patch(&base, CUTOFF, ParameterValue::Float(200.0));
    key_left = patch(&key_left, ENV_AMOUNT, ParameterValue::Float(3.5));
    key_left = patch(&key_left, ENV_HOLD, ParameterValue::Float(60.0));
    key_left = patch(&key_left, ENV_KEY_ROUTING, ParameterValue::Choice(1)); // left only
    let key_right = patch(&key_left, ENV_KEY_ROUTING, ParameterValue::Choice(2)); // right only

    // Feed loud tone on Left only, quiet high-freq probe on Right!
    let stereo_probe: Vec<[f32; 2]> = (0..4096)
        .map(|i| {
            let s = (std::f64::consts::TAU * 2500.0 * i as f64 / 48_000.0).sin() as f32;
            if i < 512 {
                [s, s * 0.02]
            } else {
                [0.0, s * 0.02]
            }
        })
        .collect();
    let mut out_lkey = stereo_probe.clone();
    let mut out_rkey = stereo_probe;
    render(&key_left, &mut out_lkey, 128);
    render(&key_right, &mut out_rkey, 128);
    let probe_lkey: f32 = out_lkey[600..2400].iter().map(|f| f[1] * f[1]).sum();
    let probe_rkey: f32 = out_rkey[600..2400].iter().map(|f| f[1] * f[1]).sum();
    assert!(
        probe_lkey > probe_rkey * 5.0,
        "left-keyed envelope with 60ms hold must keep right probe open longer ({probe_lkey} vs {probe_rkey})"
    );
}

#[test]
fn automation_fast_paths_and_shared_mode_coeffs_match_scalar_reference() {
    struct LaneAuto {
        ids: Vec<ParameterId>,
        values: Vec<Vec<Option<ParameterValue>>>,
        advertise_constant: bool,
        sr_mod: Vec<ParameterId>,
    }
    impl hex_lattice::NativeParameterAutomation for LaneAuto {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.ids
        }
        fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
            let idx = self.ids.iter().position(|&p| p == id)?;
            self.values[idx][offset]
        }
        fn constant_block_values(
            &self,
            _frames: usize,
            output: &mut [Option<ParameterValue>],
        ) -> Result<bool, DeviceContractError> {
            if !self.advertise_constant {
                return Ok(false);
            }
            for (slot, lane) in output.iter_mut().zip(&self.values) {
                *slot = lane[0];
            }
            Ok(true)
        }
        fn has_sample_rate_modulation(&self, id: ParameterId) -> bool {
            self.sr_mod.contains(&id)
        }
    }

    let base = DEFINITION.default_state().unwrap();
    let input: Vec<[f32; 2]> = (0..128)
        .map(|i| {
            [
                (i as f32 * 0.13).sin() * 0.45,
                (i as f32 * 0.19).cos() * 0.4,
            ]
        })
        .collect();
    let params = [parameter::CUTOFF, parameter::DRIVE];

    for mode_idx in [0u32, 6, 7, 8, 9] {
        let mut st = patch(&base, TYPE, ParameterValue::Choice(mode_idx));
        st = patch(&st, CIRCUIT, ParameterValue::Choice(1));
        st = patch(&st, ENV_AMOUNT, ParameterValue::Float(1.0));
        let prep = FilterDefinition::prepare_owned(&st, 48_000, &params).unwrap();

        // 1. Constant-block fast path vs scalar fallback (bit-identical).
        let const_fast = LaneAuto {
            ids: params.to_vec(),
            values: vec![
                vec![Some(ParameterValue::Float(1_400.0)); input.len()],
                vec![Some(ParameterValue::Float(6.0)); input.len()],
            ],
            advertise_constant: true,
            sr_mod: vec![],
        };
        let const_scalar = LaneAuto {
            ids: params.to_vec(),
            values: const_fast.values.clone(),
            advertise_constant: false,
            sr_mod: vec![],
        };
        let mut rt_fast = prep.create_runtime();
        let mut rt_scalar = prep.create_runtime();
        let mut out_fast = input.clone();
        let mut out_scalar = input.clone();
        rt_fast
            .process_block_with_automation(
                &mut out_fast,
                None,
                &const_fast,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
        rt_scalar
            .process_block_with_automation(
                &mut out_scalar,
                None,
                &const_scalar,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
        assert_eq!(out_fast, out_scalar, "mode={mode_idx} const mismatch");

        // 2. Single-varying-lane on CUTOFF (with and without sr_mod) and on DRIVE.
        for (vary_drive, sr_cutoff) in [(false, false), (false, true), (true, false)] {
            let varying = LaneAuto {
                ids: params.to_vec(),
                values: if vary_drive {
                    vec![
                        vec![Some(ParameterValue::Float(1_200.0)); input.len()],
                        (0..input.len())
                            .map(|i| Some(ParameterValue::Float(12.0 * i as f32 / 128.0)))
                            .collect(),
                    ]
                } else {
                    vec![
                        (0..input.len())
                            .map(|i| {
                                Some(ParameterValue::Float(400.0 + 2_000.0 * i as f32 / 128.0))
                            })
                            .collect(),
                        vec![Some(ParameterValue::Float(3.0)); input.len()],
                    ]
                },
                advertise_constant: false,
                sr_mod: if sr_cutoff {
                    vec![parameter::CUTOFF]
                } else {
                    vec![]
                },
            };
            let mut rt_single = prep.create_runtime();
            let mut rt_ref = prep.create_runtime();
            let mut out_single = input.clone();
            let mut out_ref = input.clone();
            rt_single
                .process_block_with_automation(
                    &mut out_single,
                    None,
                    &varying,
                    &hex_lattice::EMPTY_DEVICE_RESOURCES,
                )
                .unwrap();
            for (i, frame) in out_ref.iter_mut().enumerate() {
                let one = LaneAuto {
                    ids: params.to_vec(),
                    values: vec![vec![varying.values[0][i]], vec![varying.values[1][i]]],
                    advertise_constant: false,
                    sr_mod: varying.sr_mod.clone(),
                };
                rt_ref
                    .process_block_with_automation(
                        std::slice::from_mut(frame),
                        None,
                        &one,
                        &hex_lattice::EMPTY_DEVICE_RESOURCES,
                    )
                    .unwrap();
            }
            assert_eq!(
                out_single, out_ref,
                "mode={mode_idx} vary_drive={vary_drive} sr_cutoff={sr_cutoff}"
            );
        }
    }
}

#[test]
fn quiescent_silent_block_fast_path_preserves_lfo_and_sh_state_bit_for_bit() {
    struct FixedClock(u32);
    impl hex_lattice::NativeInstrumentClock for FixedClock {
        fn beat_at_offset(&self, _offset: usize) -> Option<u64> {
            None
        }
        fn tempo_micro_bpm_at_offset(&self, _offset: usize) -> Option<u32> {
            Some(self.0)
        }
        fn constant_tempo_micro_bpm(&self, _start: usize, _len: usize) -> Option<u32> {
            Some(self.0)
        }
    }

    let base = DEFINITION.default_state().unwrap();
    // Cover S&H Phase (offset 0), S&H Phase (offset 90 deg), Spin mode, and beat-synced LFO.
    let sh_phase0 = patch(
        &patch(
            &patch(&base, LFO_AMOUNT, ParameterValue::Float(1.0)),
            LFO_RATE,
            ParameterValue::Float(25.0),
        ),
        LFO_SHAPE,
        ParameterValue::Choice(5),
    );
    let sh_phase90 = patch(&sh_phase0, LFO_PHASE, ParameterValue::Float(90.0));
    let sh_spin = patch(
        &patch(&sh_phase0, LFO_STEREO_MODE, ParameterValue::Choice(1)),
        LFO_SPIN,
        ParameterValue::Float(35.0),
    );
    let sh_sync = patch(&sh_phase0, LFO_SYNC, ParameterValue::Choice(1));

    let clock = FixedClock(140_000_000);
    let silent = vec![[0.0_f32; 2]; 2_048];
    let probe: Vec<[f32; 2]> = (0..256)
        .map(|i| {
            [
                (i as f32 * 0.13).sin() * 0.4,
                (i as f32 * 0.19).cos() * 0.35,
            ]
        })
        .collect();

    for (label, state) in [
        ("sh_phase0", &sh_phase0),
        ("sh_phase90", &sh_phase90),
        ("sh_spin", &sh_spin),
        ("sh_sync", &sh_sync),
    ] {
        let prep = FilterDefinition::prepare_owned(state, 48_000, &[]).unwrap();
        for bypassed in [false, true] {
            let mut rt_block = prep.create_runtime();
            let mut rt_scalar = prep.create_runtime();

            let mut s_sil = silent.clone();
            for f in &mut s_sil {
                if bypassed {
                    rt_scalar.process_bypassed_block_with_clock(
                        std::slice::from_mut(f),
                        Some(&clock),
                        &EMPTY_DEVICE_RESOURCES,
                    );
                } else {
                    rt_scalar.process_block_with_clock(
                        std::slice::from_mut(f),
                        Some(&clock),
                        &EMPTY_DEVICE_RESOURCES,
                    );
                }
            }
            let mut b_sil = silent.clone();
            for chunk in b_sil.chunks_mut(256) {
                if bypassed {
                    rt_block.process_bypassed_block_with_clock(
                        chunk,
                        Some(&clock),
                        &EMPTY_DEVICE_RESOURCES,
                    );
                } else {
                    rt_block.process_block_with_clock(chunk, Some(&clock), &EMPTY_DEVICE_RESOURCES);
                }
            }
            assert_eq!(b_sil, s_sil, "{label} bypassed={bypassed}: silent mismatch");
            assert!(rt_block.is_quiescent());

            // Verify post-silence audio matches 0-ULP bit-for-bit (proving exact LFO & S&H state).
            let mut s_out = probe.clone();
            for f in &mut s_out {
                rt_scalar.process_block_with_clock(
                    std::slice::from_mut(f),
                    Some(&clock),
                    &EMPTY_DEVICE_RESOURCES,
                );
            }
            let mut b_out = probe.clone();
            rt_block.process_block_with_clock(&mut b_out, Some(&clock), &EMPTY_DEVICE_RESOURCES);
            assert_eq!(
                b_out
                    .iter()
                    .map(|f| f.map(f32::to_bits))
                    .collect::<Vec<_>>(),
                s_out
                    .iter()
                    .map(|f| f.map(f32::to_bits))
                    .collect::<Vec<_>>(),
                "{label} bypassed={bypassed}: post-silence LFO/S&H state diverged"
            );
        }
    }
}

#[test]
fn settled_block_fast_paths_match_scalar_oracle_bit_for_bit() {
    let base = DEFINITION.default_state().unwrap();
    let cases = [
        ("svf_default", base.clone(), false),
        (
            "svf_24db",
            patch(&base, SLOPE, ParameterValue::Choice(1)),
            false,
        ),
        (
            "svf_hold_mid_key",
            patch(
                &patch(&base, ENV_HOLD, ParameterValue::Float(15.0)),
                ENV_KEY_ROUTING,
                ParameterValue::Choice(3),
            ),
            false,
        ),
        (
            "svf_side_key",
            patch(&base, ENV_KEY_ROUTING, ParameterValue::Choice(4)),
            false,
        ),
        (
            "svf_osr_drive",
            patch(
                &patch(&base, CIRCUIT, ParameterValue::Choice(1)),
                DRIVE,
                ParameterValue::Float(6.0),
            ),
            false,
        ),
        ("svf_bypassed", base.clone(), true),
        (
            "svf_env",
            patch(&base, ENV_AMOUNT, ParameterValue::Float(1.5)),
            false,
        ),
        (
            "notch_lp",
            patch(&base, TYPE, ParameterValue::Choice(6)),
            false,
        ),
        (
            "notch_lp_env",
            patch(
                &patch(&base, TYPE, ParameterValue::Choice(6)),
                ENV_AMOUNT,
                ParameterValue::Float(-1.25),
            ),
            false,
        ),
        ("comb", patch(&base, TYPE, ParameterValue::Choice(7)), false),
        (
            "resample",
            patch(&base, TYPE, ParameterValue::Choice(8)),
            false,
        ),
        (
            "vowel",
            patch(&base, TYPE, ParameterValue::Choice(9)),
            false,
        ),
        (
            "vowel_env",
            patch(
                &patch(&base, TYPE, ParameterValue::Choice(9)),
                ENV_AMOUNT,
                ParameterValue::Float(1.0),
            ),
            false,
        ),
        (
            "vowel_env_tiny",
            patch(
                &patch(&base, TYPE, ParameterValue::Choice(9)),
                ENV_AMOUNT,
                ParameterValue::Float(1.0e-5),
            ),
            false,
        ),
    ];

    let input: Vec<[f32; 2]> = (0..512)
        .map(|i| {
            let l = (i as f32 * 0.13 + 0.1).sin() * 0.45;
            let r = (i as f32 * 0.17 + 0.2).cos() * 0.40;
            [if l == 0.0 { 0.01 } else { l }, r]
        })
        .collect();
    let chunks = [64, 257, 13, 178];

    for (label, state, bypassed) in cases {
        let prepared = FilterDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
        let mut fast = prepared.create_runtime();
        let oracle_box = prepared.create_runtime();
        let oracle = oracle_box
            .as_any()
            .downcast_ref::<FilterRuntime>()
            .copied()
            .unwrap();
        let mut oracle = oracle;

        let mut fast_out = input.clone();
        let mut oracle_out = input.clone();
        let mut pos = 0;
        for &n in &chunks {
            if bypassed {
                fast.process_bypassed_block_with_clock(
                    &mut fast_out[pos..pos + n],
                    None,
                    &EMPTY_DEVICE_RESOURCES,
                );
            } else {
                fast.process_block(&mut fast_out[pos..pos + n], &EMPTY_DEVICE_RESOURCES);
            }
            oracle.process_frames_scalar_oracle(&mut oracle_out[pos..pos + n], bypassed);
            pos += n;
        }
        for i in 0..input.len() {
            assert_eq!(
                fast_out[i].map(f32::to_bits),
                oracle_out[i].map(f32::to_bits),
                "case {label} diverged at frame {i}"
            );
        }
        // Verify post-block internal state (env/LFO/S&H/comb_write) matches by running one more active frame.
        let mut tail_fast = [[0.25_f32, -0.35_f32]; 16];
        let mut tail_oracle = tail_fast;
        fast.process_block(&mut tail_fast, &EMPTY_DEVICE_RESOURCES);
        oracle.process_frames_scalar_oracle(&mut tail_oracle, false);
        for i in 0..tail_fast.len() {
            assert_eq!(
                tail_fast[i].map(f32::to_bits),
                tail_oracle[i].map(f32::to_bits),
                "case {label} post-block state diverged at frame {i}"
            );
        }
    }
}

#[test]
fn speculative_unflushed_svf_matches_oracle_across_active_and_quiet_replay() {
    let base = DEFINITION.default_state().unwrap();
    let mut input = Vec::with_capacity(706);
    // Active chunk (256), quiet/zero/-0.0 chunk forcing cold replay (257),
    // then warm re-excitation across uneven partitions (193).
    for i in 0..256 {
        input.push([
            0.45 * ((i as f32) * 0.13 + 0.1).sin(),
            -0.40 * ((i as f32) * 0.17 + 0.2).cos(),
        ]);
    }
    input.push([-0.0, 0.0]);
    for _ in 1..257 {
        input.push([0.0, 0.0]);
    }
    for i in 0..193 {
        let amp = if i < 32 { 1.0e-12_f32 } else { 0.35_f32 };
        input.push([
            amp * ((i as f32) * 0.23 + 0.05).sin(),
            -amp * ((i as f32) * 0.19 + 0.15).cos(),
        ]);
    }
    let chunks = [0, 1, 255, 257, 2, 3, 4, 5, 50, 129];
    assert_eq!(chunks.iter().sum::<usize>(), input.len());

    for mode_choice in [0_u32, 1, 2, 3, 4] {
        let state = patch(&base, TYPE, ParameterValue::Choice(mode_choice));
        let prepared = FilterDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
        let mut fast = prepared.create_runtime();
        let oracle_box = prepared.create_runtime();
        let mut oracle = *oracle_box.as_any().downcast_ref::<FilterRuntime>().unwrap();

        let mut fast_out = input.clone();
        let mut oracle_out = input.clone();
        let mut pos = 0;
        for &n in &chunks {
            fast.process_block(&mut fast_out[pos..pos + n], &EMPTY_DEVICE_RESOURCES);
            oracle.process_frames_scalar_oracle(&mut oracle_out[pos..pos + n], false);
            pos += n;
        }
        for i in 0..input.len() {
            assert_eq!(
                fast_out[i].map(f32::to_bits),
                oracle_out[i].map(f32::to_bits),
                "mode={mode_choice} diverged at frame {i}"
            );
        }
    }
}

#[test]
fn wrap_free_lfo_advance_and_reused_scratch_match_scalar_oracle_bit_for_bit() {
    use hex_lattice::PreparedOwnedProcessorRuntime;

    let base = DEFINITION.default_state().unwrap();
    // Rate chosen so 256-frame blocks traverse wrap-free spans AND cross integer
    // phase/offset boundaries across 6 consecutive blocks, exercising both the
    // fast path and wrap fallback while reusing InlineOwnedRuntime's FilterBlockScratch.
    let fast_rate = patch(
        &patch(&base, LFO_RATE, ParameterValue::Float(11.5)),
        LFO_SHAPE,
        ParameterValue::Choice(5), // S&H exposes any phase/wrap divergence
    );
    let cases = [
        (
            "phase0",
            patch(&fast_rate, LFO_PHASE, ParameterValue::Float(0.0)),
        ),
        (
            "phase90",
            patch(&fast_rate, LFO_PHASE, ParameterValue::Float(90.0)),
        ),
        (
            "phase180",
            patch(&fast_rate, LFO_PHASE, ParameterValue::Float(180.0)),
        ),
        (
            "phase270",
            patch(&fast_rate, LFO_PHASE, ParameterValue::Float(270.0)),
        ),
        (
            "spin",
            patch(
                &patch(&fast_rate, LFO_STEREO_MODE, ParameterValue::Choice(1)),
                LFO_SPIN,
                ParameterValue::Float(37.0),
            ),
        ),
    ];

    let input: Vec<[f32; 2]> = (0..1_536)
        .map(|i| {
            [
                0.42 * ((i as f32) * 0.11 + 0.2).sin(),
                -0.38 * ((i as f32) * 0.17 + 0.1).cos(),
            ]
        })
        .collect();

    for (label, state) in cases {
        let prepared = FilterDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
        let mut owned = PreparedOwnedProcessorRuntime::create_runtime(&prepared).unwrap();
        let oracle_box = PreparedNativeProcessor::create_runtime(&prepared);
        let mut oracle = *oracle_box.as_any().downcast_ref::<FilterRuntime>().unwrap();

        let mut fast_out = input.clone();
        let mut oracle_out = input.clone();
        for chunk_idx in 0..6 {
            let start = chunk_idx * 256;
            let end = start + 256;
            owned.begin_block();
            owned.process_block(&mut fast_out[start..end], &EMPTY_DEVICE_RESOURCES);
            owned.commit_block();
            oracle.process_frames_scalar_oracle(&mut oracle_out[start..end], false);
        }
        for i in 0..input.len() {
            assert_eq!(
                fast_out[i].map(f32::to_bits),
                oracle_out[i].map(f32::to_bits),
                "{label} diverged at frame {i}"
            );
        }
        // Enable LFO depth via retargeted inherit_from so exact phase_l, phase_r,
        // and S&H RNG values after 1,536 frames are directly observable in PCM.
        let active_state = patch(&state, LFO_AMOUNT, ParameterValue::Float(2.0));
        let active_prep = FilterDefinition::prepare_owned(&active_state, 48_000, &[]).unwrap();
        let mut active_fast = PreparedOwnedProcessorRuntime::create_runtime(&active_prep).unwrap();
        let mut active_oracle = PreparedNativeProcessor::create_runtime(&active_prep);
        active_fast.inherit_from(owned.as_ref());
        active_oracle.copy_history_from(&oracle);

        let mut probe_fast = input[..128].to_vec();
        let mut probe_oracle = probe_fast.clone();
        active_fast.begin_block();
        active_fast.process_block(&mut probe_fast, &EMPTY_DEVICE_RESOURCES);
        active_fast.commit_block();
        active_oracle.process_block(&mut probe_oracle, &EMPTY_DEVICE_RESOURCES);
        for i in 0..probe_fast.len() {
            assert_eq!(
                probe_fast[i].map(f32::to_bits),
                probe_oracle[i].map(f32::to_bits),
                "{label} post-block LFO/S&H state diverged at frame {i}"
            );
        }
    }
}

#[test]
fn vowel_resample_and_notch_lp_preserve_active_tails_when_mix_is_zero_on_silence() {
    use hex_lattice::{DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeDeviceRegistry};
    let defs: [&dyn hex_lattice::NativeDeviceDefinition; 1] = [&DEFINITION];
    let registry = NativeDeviceRegistry::new(&defs).unwrap();
    let tuning = hex_lattice::TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let base = DEFINITION.default_state().unwrap();

    for (mode_idx, label) in [(6_u32, "notch+lp"), (8_u32, "resample"), (9_u32, "vowel")] {
        let excited_state = patch(
            &patch(
                &patch(&base, TYPE, ParameterValue::Choice(mode_idx)),
                RESONANCE,
                ParameterValue::Float(85.0),
            ),
            MIX,
            ParameterValue::Float(1.0),
        );
        let dry_state = patch(&excited_state, MIX, ParameterValue::Float(0.0));
        let prep_wet = registry
            .prepare_processor(&excited_state, &ctx)
            .unwrap()
            .unwrap();
        let prep_dry = registry
            .prepare_processor(&dry_state, &ctx)
            .unwrap()
            .unwrap();

        let mut rt = prep_wet.create_runtime();
        let mut excite = [[1.0_f32, 1.0_f32]; 64];
        rt.process_block(&mut excite, &EMPTY_DEVICE_RESOURCES);

        // Retarget to mix=0 and feed a short silent block: previously clear_history()
        // wiped vowel_banks / resample_hold / secondary_lp on the very first silent frame.
        let mut dry_rt = prep_dry.create_runtime();
        dry_rt.copy_history_from(rt.as_ref());
        let mut silent = [[0.0_f32; 2]; 4];
        dry_rt.process_block(&mut silent, &EMPTY_DEVICE_RESOURCES);

        // Return to mix=1 and confirm the active resonant/held tail survived!
        let mut wet_after = prep_wet.create_runtime();
        wet_after.copy_history_from(dry_rt.as_ref());
        let mut tail = [[0.0_f32; 2]; 32];
        wet_after.process_block(&mut tail, &EMPTY_DEVICE_RESOURCES);
        let energy: f32 = tail.iter().map(|f| f[0].abs() + f[1].abs()).sum();
        assert!(
            energy > 1e-4,
            "{label} filter tail must not be prematurely cleared during silent mix=0 frames (energy={energy})"
        );
    }
}
