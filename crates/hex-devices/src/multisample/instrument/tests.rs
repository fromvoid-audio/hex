use super::*;
use crate::multisample::{KeyZoneSpec, MultisampleLimits, PreparedMultisampleMap};
use hex_lattice::{
    BorrowedDeviceResources, DevicePreparationContext, DeviceResourceIdentity, DeviceResourcePcm,
    DeviceResourceView, EMPTY_DEVICE_RESOURCES, NativeInstrumentDefinition, NativeInstrumentEvent,
    NativeInstrumentRuntimeError, NativeInstrumentRuntimeLimits, NativeInstrumentRuntimePair,
    TuningTable,
};
use hex_lattice_contract::{
    DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot, NativeDeviceMetadata, NativeDeviceState,
};

fn identity(asset: u64, derivation_version: u32) -> DeviceResourceIdentity {
    DeviceResourceIdentity {
        asset: DeviceAssetKey::new(asset).unwrap(),
        content: [asset as u8; 32],
        derivation_version,
        derivation: [derivation_version as u8; 32],
    }
}

fn ref_for(slot: u32, asset: u64) -> DeviceAssetReference {
    DeviceAssetReference {
        slot: DeviceAssetSlot::new(slot).unwrap(),
        asset: DeviceAssetKey::new(asset).unwrap(),
    }
}

fn oracle_interp_mono(pcm: &[f32], pos: f64) -> [f64; 2] {
    let idx = pos.floor() as usize;
    let frac = pos - pos.floor();
    let a = f64::from(*pcm.get(idx).unwrap_or(&0.0));
    let b = f64::from(*pcm.get(idx + 1).unwrap_or(&0.0));
    let v = a + (b - a) * frac;
    [v, v]
}

fn oracle_interp_stereo(pcm: &[[f32; 2]], pos: f64) -> [f64; 2] {
    let idx = pos.floor() as usize;
    let frac = pos - pos.floor();
    let a = *pcm.get(idx).unwrap_or(&[0.0; 2]);
    let b = *pcm.get(idx + 1).unwrap_or(&[0.0; 2]);
    [
        f64::from(a[0]) + (f64::from(b[0]) - f64::from(a[0])) * frac,
        f64::from(a[1]) + (f64::from(b[1]) - f64::from(a[1])) * frac,
    ]
}

#[test]
fn default_state_is_empty_silent_and_distinct_from_sampler() {
    let registry = crate::native_instrument_registry().unwrap();
    assert_ne!(MULTISAMPLE_TYPE_ID, crate::sampler::state::TYPE_ID);
    let def = registry.definition(MULTISAMPLE_TYPE_ID).unwrap();
    assert!(def.supports_asset_resources());
    assert!(def.resource_factory_inline_bound().is_some_and(|b| b > 0));
    let state = def.default_state().unwrap();
    assert!(state.asset_references().is_empty());

    let tuning = TuningTable::default();
    for rate in [44_100, 48_000, 96_000] {
        let prepared = def
            .prepare_instrument(
                &state,
                &DevicePreparationContext {
                    sample_rate: rate,
                    tuning: &tuning,
                    resources: &EMPTY_DEVICE_RESOURCES,
                },
            )
            .unwrap();
        let note = prepared.prepare_note(60, 100).unwrap();
        assert_eq!(note.sample(0, 64, &EMPTY_DEVICE_RESOURCES), [0.0; 2]);
        assert_eq!(note.sample(32, 64, &EMPTY_DEVICE_RESOURCES), [0.0; 2]);
    }

    // Empty default state must refuse unexpected host resources.
    let pcm = [0.25_f32; 16];
    let views = [DeviceResourceView {
        slot: DeviceAssetSlot::new(1).unwrap(),
        identity: identity(1, 1),
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Mono(&pcm),
    }];
    let err = def
        .prepare_instrument(
            &state,
            &DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &tuning,
                resources: &BorrowedDeviceResources(&views),
            },
        )
        .err()
        .unwrap();
    assert_eq!(err, DeviceContractError::AssetResourcesUnavailable);
}

#[test]
fn state_codec_parameters_migration_and_malformed_refusals() {
    let s1 = DeviceAssetSlot::new(1).unwrap();
    let s2 = DeviceAssetSlot::new(2).unwrap();
    let authored = MultisampleState {
        gain: 0.75,
        overlap_policy: ZoneOverlapPolicy::HighestRootProximity,
        voice_limit: 16,
        zones: vec![
            KeyZoneSpec {
                slot: s1,
                low_key: 36,
                high_key: 60,
                low_velocity: 1,
                high_velocity: 80,
                root_key: 48,
                detune_cents: -12.5,
                gain: 0.9,
                release_seconds: 0.05,
            },
            KeyZoneSpec {
                slot: s2,
                low_key: 55,
                high_key: 84,
                low_velocity: 60,
                high_velocity: 127,
                root_key: 72,
                detune_cents: 5.0,
                gain: 1.1,
                release_seconds: 0.1,
            },
        ],
    };
    let native = authored
        .to_native_with_assets(vec![ref_for(1, 101), ref_for(2, 202)])
        .unwrap()
        .with_input_gain_millidb(-300)
        .unwrap()
        .with_output_gain_millidb(150)
        .unwrap();
    assert_eq!(native.payload().len(), HEADER_BYTES + 2 * ZONE_BYTES_V2);
    assert_eq!(MultisampleState::from_native(&native).unwrap(), authored);

    // Parameter read/patch preserves zones and host metadata.
    assert_eq!(
        MULTISAMPLE_DEFINITION
            .read_parameter(&native, GAIN)
            .unwrap(),
        ParameterValue::Float(0.75)
    );
    assert_eq!(
        MULTISAMPLE_DEFINITION
            .read_parameter(&native, OVERLAP_POLICY)
            .unwrap(),
        ParameterValue::Choice(1)
    );
    assert_eq!(
        MULTISAMPLE_DEFINITION
            .read_parameter(&native, VOICE_LIMIT)
            .unwrap(),
        ParameterValue::Float(16.0)
    );
    let patched = MULTISAMPLE_DEFINITION
        .patch_parameter(&native, GAIN, ParameterValue::Float(1.25))
        .unwrap();
    let patched = MULTISAMPLE_DEFINITION
        .patch_parameter(&patched, OVERLAP_POLICY, ParameterValue::Choice(2))
        .unwrap();
    let patched = MULTISAMPLE_DEFINITION
        .patch_parameter(&patched, VOICE_LIMIT, ParameterValue::Float(8.0))
        .unwrap();
    assert_eq!(patched.asset_references(), native.asset_references());
    assert_eq!(patched.input_gain_millidb(), -300);
    assert_eq!(patched.output_gain_millidb(), 150);
    let decoded = MultisampleState::from_native(&patched).unwrap();
    assert_eq!(decoded.gain, 1.25);
    assert_eq!(decoded.overlap_policy, ZoneOverlapPolicy::LayerAll);
    assert_eq!(decoded.voice_limit, 8);
    assert_eq!(decoded.zones, authored.zones);

    // Migration accepts v2, losslessly migrates historical v1 (HMS1 -> HMS2 full velocity 1..=127),
    // and rejects v0 / v3+.
    assert_eq!(
        MULTISAMPLE_DEFINITION.migrate_state(&patched).unwrap(),
        patched
    );
    assert_eq!(
        NativeDeviceState::new(MULTISAMPLE_TYPE_ID, 0, patched.payload().to_vec()).unwrap_err(),
        DeviceContractError::InvalidStateVersion
    );
    let v1_source = MultisampleState {
        gain: 0.85,
        overlap_policy: ZoneOverlapPolicy::FirstMatch,
        voice_limit: 12,
        zones: vec![KeyZoneSpec {
            slot: s1,
            low_key: 36,
            high_key: 72,
            low_velocity: 1,
            high_velocity: 127,
            root_key: 60,
            detune_cents: -5.0,
            gain: 0.95,
            release_seconds: 0.02,
        }],
    };
    let v1_native = NativeDeviceState::new(
        MULTISAMPLE_TYPE_ID,
        MULTISAMPLE_STATE_VERSION_V1,
        v1_source.encode_v1_payload().unwrap(),
    )
    .unwrap()
    .with_asset_references(vec![ref_for(1, 101)])
    .unwrap()
    .with_input_gain_millidb(-200)
    .unwrap()
    .with_output_gain_millidb(100)
    .unwrap();
    let migrated_v2 = MULTISAMPLE_DEFINITION.migrate_state(&v1_native).unwrap();
    assert_eq!(migrated_v2.state_version(), MULTISAMPLE_STATE_VERSION);
    assert_eq!(migrated_v2.asset_references(), v1_native.asset_references());
    assert_eq!(migrated_v2.input_gain_millidb(), -200);
    assert_eq!(migrated_v2.output_gain_millidb(), 100);
    assert_eq!(
        MultisampleState::from_native(&migrated_v2).unwrap(),
        v1_source
    );

    let newer = NativeDeviceState::new(MULTISAMPLE_TYPE_ID, 3, patched.payload().to_vec())
        .unwrap()
        .with_asset_references(patched.asset_references().to_vec())
        .unwrap();
    assert_eq!(
        MULTISAMPLE_DEFINITION.migrate_state(&newer).unwrap_err(),
        DeviceContractError::UnsupportedStateVersion
    );

    // Truncated, trailing, bad magic, non-zero reserved byte, and dangling asset refs fail.
    let mut trailing = patched.payload().to_vec();
    trailing.push(0);
    assert_eq!(
        MultisampleState::decode_payload(&trailing).unwrap_err(),
        DeviceContractError::MalformedState
    );
    assert_eq!(
        MultisampleState::decode_payload(&patched.payload()[..HEADER_BYTES + 4]).unwrap_err(),
        DeviceContractError::MalformedState
    );
    let mut bad_reserved = patched.payload().to_vec();
    bad_reserved[HEADER_BYTES + 7] = 1;
    assert_eq!(
        MultisampleState::decode_payload(&bad_reserved).unwrap_err(),
        DeviceContractError::MalformedState
    );
    // Unbound zone slot refused.
    assert_eq!(
        authored
            .to_native_with_assets(vec![ref_for(1, 101)])
            .unwrap_err(),
        DeviceContractError::MalformedState
    );
    // Unreferenced extra asset slot refused.
    assert_eq!(
        authored
            .to_native_with_assets(vec![ref_for(1, 101), ref_for(2, 202), ref_for(3, 303)])
            .unwrap_err(),
        DeviceContractError::MalformedState
    );
    // Empty zones with dangling asset reference refused.
    assert_eq!(
        MultisampleState::empty()
            .to_native_with_assets(vec![ref_for(1, 101)])
            .unwrap_err(),
        DeviceContractError::MalformedState
    );
}

#[test]
fn independent_source_rate_pitch_key_boundary_and_overlap_pcm_oracle() {
    let pcm_low: Vec<f32> = (0..1024).map(|i| 0.1 + 0.0005 * (i as f32)).collect();
    let pcm_mid: Vec<[f32; 2]> = (0..1024)
        .map(|i| {
            let phase = (i as f32) * 0.05;
            [0.4 * phase.sin(), -0.3 * phase.cos()]
        })
        .collect();
    let pcm_high: Vec<f32> = (0..1024).map(|i| 0.6 - 0.0003 * (i as f32)).collect();

    let s1 = DeviceAssetSlot::new(1).unwrap();
    let s2 = DeviceAssetSlot::new(2).unwrap();
    let s3 = DeviceAssetSlot::new(3).unwrap();
    let views = [
        DeviceResourceView {
            slot: s1,
            identity: identity(11, 1),
            sample_rate: 44_100,
            pcm: DeviceResourcePcm::Mono(&pcm_low),
        },
        DeviceResourceView {
            slot: s2,
            identity: identity(22, 1),
            sample_rate: 48_000,
            pcm: DeviceResourcePcm::Stereo(&pcm_mid),
        },
        DeviceResourceView {
            slot: s3,
            identity: identity(33, 1),
            sample_rate: 96_000,
            pcm: DeviceResourcePcm::Mono(&pcm_high),
        },
    ];
    let resources = BorrowedDeviceResources(&views);
    let tuning = TuningTable::default();
    let out_rate = 48_000_u32;

    let zones = vec![
        KeyZoneSpec {
            slot: s1,
            low_key: 36,
            high_key: 60,
            low_velocity: 1,
            high_velocity: 127,
            root_key: 48,
            detune_cents: 0.0,
            gain: 0.8,
            release_seconds: 0.001,
        },
        KeyZoneSpec {
            slot: s2,
            low_key: 55,
            high_key: 72,
            low_velocity: 1,
            high_velocity: 127,
            root_key: 60,
            detune_cents: 25.0,
            gain: 1.0,
            release_seconds: 0.001,
        },
        KeyZoneSpec {
            slot: s3,
            low_key: 76,
            high_key: 96,
            low_velocity: 1,
            high_velocity: 127,
            root_key: 84,
            detune_cents: -15.0,
            gain: 0.7,
            release_seconds: 0.001,
        },
    ];
    let refs = vec![ref_for(1, 11), ref_for(2, 22), ref_for(3, 33)];
    let master_gain = 0.9_f32;

    for policy in [
        ZoneOverlapPolicy::FirstMatch,
        ZoneOverlapPolicy::HighestRootProximity,
        ZoneOverlapPolicy::LayerAll,
    ] {
        let authored = MultisampleState {
            gain: master_gain,
            overlap_policy: policy,
            voice_limit: 16,
            zones: zones.clone(),
        };
        let state = authored.to_native_with_assets(refs.clone()).unwrap();
        let prepared = MULTISAMPLE_DEFINITION
            .prepare_instrument(
                &state,
                &DevicePreparationContext {
                    sample_rate: out_rate,
                    tuning: &tuning,
                    resources: &resources,
                },
            )
            .unwrap();
        let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
        assert_eq!(
            factory.resource_factory_inline_bytes(),
            Some(std::mem::size_of::<PreparedMultisampleInstrumentRuntime>())
        );
        assert!(factory.declared_twin_bytes() * 2 <= 2 * 1024 * 1024);

        let limits = NativeInstrumentRuntimeLimits {
            max_pair_bytes: 2 * 1024 * 1024,
            max_events_per_block: 259,
            max_active_occurrences: 64,
            max_tail_frames: 48_000 * 600,
        };
        let mut pair = NativeInstrumentRuntimePair::new(factory.as_ref(), limits).unwrap();
        let mut chunked = NativeInstrumentRuntimePair::new(factory.as_ref(), limits).unwrap();

        // Key 58 sits in overlap of zone 0 (root 48, dist 10) and zone 1 (root 60, dist 2).
        // Key 74 is unmapped -> silence. Key 84 hits zone 2 (96 kHz, -15 ct).
        let events = [
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 58,
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 2,
                pitch: 74,
                velocity: 127,
            },
            NativeInstrumentEvent::NoteOn {
                frame_offset: 8,
                occurrence_id: 3,
                pitch: 84,
                velocity: 64,
            },
        ];

        let mut whole = [[0.0_f32; 2]; 64];
        pair.begin_block();
        pair.process_block(&events, &mut whole, &resources).unwrap();
        pair.commit_block();

        // Partition invariance check.
        let mut parts = [[0.0_f32; 2]; 64];
        let mut offset = 0;
        for len in [1, 7, 13, 43] {
            let local: Vec<_> = events
                .iter()
                .filter(|e| (offset..offset + len).contains(&e.frame_offset()))
                .map(|&e| match e {
                    NativeInstrumentEvent::NoteOn {
                        frame_offset,
                        occurrence_id,
                        pitch,
                        velocity,
                    } => NativeInstrumentEvent::NoteOn {
                        frame_offset: frame_offset - offset,
                        occurrence_id,
                        pitch,
                        velocity,
                    },
                    other => other,
                })
                .collect();
            chunked.begin_block();
            chunked
                .process_block(&local, &mut parts[offset..offset + len], &resources)
                .unwrap();
            chunked.commit_block();
            offset += len;
        }
        assert_eq!(whole, parts, "partition invariance failed for {policy:?}");

        // Independent PCM oracle.
        let freqs = tuning.frequencies();
        let step_z0_58 = (freqs[58] / freqs[48]) * (44_100.0 / 48_000.0);
        let step_z1_58 =
            (freqs[58] / freqs[60]) * 2.0_f64.powf(25.0 / 1200.0) * (48_000.0 / 48_000.0);
        let step_z2_84 =
            (freqs[84] / freqs[84]) * 2.0_f64.powf(-15.0 / 1200.0) * (96_000.0 / 48_000.0);

        for (n, actual) in whole.iter().enumerate() {
            let mut expected = [0.0_f64; 2];
            let v1 = 100.0 / 127.0;
            let add_z0 = matches!(
                policy,
                ZoneOverlapPolicy::FirstMatch | ZoneOverlapPolicy::LayerAll
            );
            let add_z1 = matches!(
                policy,
                ZoneOverlapPolicy::HighestRootProximity | ZoneOverlapPolicy::LayerAll
            );
            if add_z0 {
                let s = oracle_interp_mono(&pcm_low, (n as f64) * step_z0_58);
                let sc = 0.8 * v1 * f64::from(master_gain);
                expected[0] += s[0] * sc;
                expected[1] += s[1] * sc;
            }
            if add_z1 {
                let s = oracle_interp_stereo(&pcm_mid, (n as f64) * step_z1_58);
                let sc = 1.0 * v1 * f64::from(master_gain);
                expected[0] += s[0] * sc;
                expected[1] += s[1] * sc;
            }
            if n >= 8 {
                let s = oracle_interp_mono(&pcm_high, ((n - 8) as f64) * step_z2_84);
                let sc = 0.7 * (64.0 / 127.0) * f64::from(master_gain);
                expected[0] += s[0] * sc;
                expected[1] += s[1] * sc;
            }
            for ch in 0..2 {
                assert!(
                    (f64::from(actual[ch]) - expected[ch]).abs() < 1e-5,
                    "policy={policy:?} frame={n} ch={ch} actual={} expected={}",
                    actual[ch],
                    expected[ch]
                );
            }
        }
    }
}
#[test]
fn simultaneous_same_note_note_off_and_voice_stealing_with_declick() {
    let pcm = [0.5_f32; 2048];
    let s1 = DeviceAssetSlot::new(1).unwrap();
    let views = [DeviceResourceView {
        slot: s1,
        identity: identity(1, 1),
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Mono(&pcm),
    }];
    let resources = BorrowedDeviceResources(&views);
    let tuning = TuningTable::default();

    // 1. Simultaneous same-note occurrences with independent NoteOff.
    let state_poly = MultisampleState {
        gain: 1.0,
        overlap_policy: ZoneOverlapPolicy::FirstMatch,
        voice_limit: 4,
        zones: vec![KeyZoneSpec {
            slot: s1,
            low_key: 0,
            high_key: 127,
            low_velocity: 1,
            high_velocity: 127,
            root_key: 60,
            detune_cents: 0.0,
            gain: 1.0,
            release_seconds: 0.0,
        }],
    }
    .to_native_with_assets(vec![ref_for(1, 1)])
    .unwrap();
    let factory = MULTISAMPLE_DEFINITION
        .prepare_instrument(
            &state_poly,
            &DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &tuning,
                resources: &resources,
            },
        )
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let limits = NativeInstrumentRuntimeLimits {
        max_pair_bytes: 2 * 1024 * 1024,
        max_events_per_block: 259,
        max_active_occurrences: 64,
        max_tail_frames: 48_000 * 600,
    };
    let mut pair = NativeInstrumentRuntimePair::new(factory.as_ref(), limits).unwrap();
    let mut out = [[0.0_f32; 2]; 32];
    pair.begin_block();
    pair.process_block(
        &[
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 60,
                velocity: 127,
            },
            NativeInstrumentEvent::NoteOn {
                frame_offset: 4,
                occurrence_id: 2,
                pitch: 60,
                velocity: 127,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: 12,
                occurrence_id: 1,
            },
        ],
        &mut out,
        &resources,
    )
    .unwrap();
    pair.commit_block();
    assert!((out[0][0] - 0.5).abs() < 1e-6);
    assert!((out[4][0] - 1.0).abs() < 1e-6); // both simultaneous pitch-60 notes sounding
    assert!((out[12][0] - 0.5).abs() < 1e-6); // only occurrence 1 released; #2 holds
    let mut active = [0_u64; 8];
    let count = pair.active_occurrence_ids(&mut active).unwrap();
    assert_eq!(&active[..count], &[2]);

    // 2. Voice limit = 1: stealing oldest releasing voice with 1 ms declick,
    //    while held overflow refuses cleanly without corrupting the held note.
    let pcm_a = [0.4_f32; 4096];
    let pcm_b = [0.2_f32; 4096];
    let s2 = DeviceAssetSlot::new(2).unwrap();
    let views_two = [
        DeviceResourceView {
            slot: s1,
            identity: identity(1, 1),
            sample_rate: 48_000,
            pcm: DeviceResourcePcm::Mono(&pcm_a),
        },
        DeviceResourceView {
            slot: s2,
            identity: identity(2, 1),
            sample_rate: 48_000,
            pcm: DeviceResourcePcm::Mono(&pcm_b),
        },
    ];
    let resources_two = BorrowedDeviceResources(&views_two);
    let state_mono = MultisampleState {
        gain: 1.0,
        overlap_policy: ZoneOverlapPolicy::FirstMatch,
        voice_limit: 1,
        zones: vec![
            KeyZoneSpec {
                slot: s1,
                low_key: 0,
                high_key: 60,
                low_velocity: 1,
                high_velocity: 127,
                root_key: 60,
                detune_cents: 0.0,
                gain: 1.0,
                release_seconds: 0.01, // 480 frames
            },
            KeyZoneSpec {
                slot: s2,
                low_key: 61,
                high_key: 127,
                low_velocity: 1,
                high_velocity: 127,
                root_key: 72,
                detune_cents: 0.0,
                gain: 1.0,
                release_seconds: 0.01,
            },
        ],
    }
    .to_native_with_assets(vec![ref_for(1, 1), ref_for(2, 2)])
    .unwrap();
    let mono_factory = MULTISAMPLE_DEFINITION
        .prepare_instrument(
            &state_mono,
            &DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &tuning,
                resources: &resources_two,
            },
        )
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    assert!(mono_factory.steals_releasing_voices());
    assert_eq!(mono_factory.max_active_occurrences(), 1);

    let mut mono_pair = NativeInstrumentRuntimePair::new(mono_factory.as_ref(), limits).unwrap();
    let mut b1 = [[0.0_f32; 2]; 16];
    mono_pair.begin_block();
    mono_pair
        .process_block(
            &[NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 10,
                pitch: 60,
                velocity: 127,
            }],
            &mut b1,
            &resources_two,
        )
        .unwrap();
    mono_pair.commit_block();
    assert!((b1[0][0] - 0.4).abs() < 1e-6);

    // Held overflow refuses cleanly and preserves occurrence 10!
    let mut b_refused = [[0.0_f32; 2]; 16];
    mono_pair.begin_block();
    assert_eq!(
        mono_pair
            .process_block(
                &[NativeInstrumentEvent::NoteOn {
                    frame_offset: 0,
                    occurrence_id: 11,
                    pitch: 72,
                    velocity: 127,
                }],
                &mut b_refused,
                &resources_two,
            )
            .unwrap_err(),
        NativeInstrumentRuntimeError::EventCapacityExceeded
    );
    let count = mono_pair.active_occurrence_ids(&mut active).unwrap();
    assert_eq!(&active[..count], &[10]);

    // Release occurrence 10 at offset 0 and retrigger occurrence 12 at offset 4:
    // steals releasing voice 10 into 48-frame (1 ms) declick fade while 12 starts cleanly!
    let mut b_steal = [[0.0_f32; 2]; 64];
    mono_pair.begin_block();
    mono_pair
        .process_block(
            &[
                NativeInstrumentEvent::NoteOff {
                    frame_offset: 0,
                    occurrence_id: 10,
                },
                NativeInstrumentEvent::NoteOn {
                    frame_offset: 4,
                    occurrence_id: 12,
                    pitch: 72,
                    velocity: 127,
                },
            ],
            &mut b_steal,
            &resources_two,
        )
        .unwrap();
    mono_pair.commit_block();
    // At frame 4: voice 12 = 0.2, stolen voice 10 releasing (rel=4/480) * declick(0/48=1.0).
    let expected_at_4 = 0.2 + 0.4 * (1.0 - 4.0 / 480.0);
    assert!(
        (f64::from(b_steal[4][0]) - expected_at_4).abs() < 1e-5,
        "actual={} expected={expected_at_4}",
        b_steal[4][0]
    );
    // After 48-frame declick finishes (frame 52 = 4 + 48), only voice 12 (0.2) remains!
    assert!((b_steal[52][0] - 0.2).abs() < 1e-6);
    let count = mono_pair.active_occurrence_ids(&mut active).unwrap();
    assert_eq!(&active[..count], &[12]);
}

#[test]
fn missing_changed_or_stale_resources_fail_preflight_and_preserve_runtime() {
    let pcm = [0.25_f32; 64];
    let s1 = DeviceAssetSlot::new(1).unwrap();
    let views = [DeviceResourceView {
        slot: s1,
        identity: identity(7, 1),
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Mono(&pcm),
    }];
    let resources = BorrowedDeviceResources(&views);
    let tuning = TuningTable::default();
    let state = MultisampleState {
        gain: 1.0,
        overlap_policy: ZoneOverlapPolicy::FirstMatch,
        voice_limit: 4,
        zones: vec![KeyZoneSpec {
            slot: s1,
            low_key: 48,
            high_key: 72,
            low_velocity: 1,
            high_velocity: 127,
            root_key: 60,
            detune_cents: 0.0,
            gain: 1.0,
            release_seconds: 0.0,
        }],
    }
    .to_native_with_assets(vec![ref_for(1, 7)])
    .unwrap();

    // Prepare fails with missing or mismatched asset id.
    assert_eq!(
        MULTISAMPLE_DEFINITION
            .prepare_instrument(
                &state,
                &DevicePreparationContext {
                    sample_rate: 48_000,
                    tuning: &tuning,
                    resources: &EMPTY_DEVICE_RESOURCES,
                },
            )
            .err()
            .unwrap(),
        DeviceContractError::AssetResourcesUnavailable
    );

    let factory = MULTISAMPLE_DEFINITION
        .prepare_instrument(
            &state,
            &DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &tuning,
                resources: &resources,
            },
        )
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let limits = NativeInstrumentRuntimeLimits {
        max_pair_bytes: 2 * 1024 * 1024,
        max_events_per_block: 259,
        max_active_occurrences: 64,
        max_tail_frames: 48_000 * 600,
    };
    let mut pair = NativeInstrumentRuntimePair::new(factory.as_ref(), limits).unwrap();
    let mut out = [[0.0_f32; 2]; 16];
    pair.begin_block();
    pair.process_block(
        &[NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 127,
        }],
        &mut out,
        &resources,
    )
    .unwrap();
    pair.commit_block();
    assert!((out[0][0] - 0.25).abs() < 1e-6);

    // Stale derivation_version fails preflight with ResourceUnavailable.
    let stale_views = [DeviceResourceView {
        slot: s1,
        identity: identity(7, 2),
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Mono(&pcm),
    }];
    pair.begin_block();
    assert_eq!(
        pair.process_block(&[], &mut out, &BorrowedDeviceResources(&stale_views))
            .unwrap_err(),
        NativeInstrumentRuntimeError::ResourceUnavailable
    );
    // Original resource still works cleanly on the next block (state preserved)
    // and mixes additively into pre-existing buffer audio.
    let prior = out[0][0];
    pair.begin_block();
    pair.process_block(&[], &mut out, &resources).unwrap();
    pair.commit_block();
    assert!((out[0][0] - (prior + 0.25)).abs() < 1e-6);
}

#[test]
fn velocity_layer_boundaries_overlap_policies_disjoint_limits_and_pcm_oracle() {
    let pcm_soft: Vec<f32> = (0..512).map(|i| 0.2 + 0.0004 * (i as f32)).collect();
    let pcm_mid: Vec<[f32; 2]> = (0..512)
        .map(|i| [0.35 + 0.0002 * (i as f32), -0.25])
        .collect();
    let pcm_hard: Vec<f32> = (0..512).map(|i| 0.6 - 0.0003 * (i as f32)).collect();

    let s1 = DeviceAssetSlot::new(1).unwrap();
    let s2 = DeviceAssetSlot::new(2).unwrap();
    let s3 = DeviceAssetSlot::new(3).unwrap();
    let views = [
        DeviceResourceView {
            slot: s1,
            identity: identity(10, 1),
            sample_rate: 44_100,
            pcm: DeviceResourcePcm::Mono(&pcm_soft),
        },
        DeviceResourceView {
            slot: s2,
            identity: identity(20, 1),
            sample_rate: 48_000,
            pcm: DeviceResourcePcm::Stereo(&pcm_mid),
        },
        DeviceResourceView {
            slot: s3,
            identity: identity(30, 1),
            sample_rate: 96_000,
            pcm: DeviceResourcePcm::Mono(&pcm_hard),
        },
    ];
    let resources = BorrowedDeviceResources(&views);
    let mut freqs = *TuningTable::default().frequencies();
    freqs[62] = 300.0; // custom tuning for key 62
    let tuning = TuningTable::new(freqs).unwrap();
    let out_rate = 48_000_u32;

    // Velocity intervals on key 48..=72:
    // - Zone 0 (soft, root 56): vel 1..=50
    // - Zone 1 (mid,  root 60): vel 40..=85  (overlaps zone 0 on 40..=50)
    // - Gap:                    vel 86..=95  (unmapped -> silence!)
    // - Zone 2 (hard, root 64): vel 96..=127
    let zones = vec![
        KeyZoneSpec {
            slot: s1,
            low_key: 48,
            high_key: 72,
            low_velocity: 1,
            high_velocity: 50,
            root_key: 56,
            detune_cents: 0.0,
            gain: 1.0,
            release_seconds: 0.0,
        },
        KeyZoneSpec {
            slot: s2,
            low_key: 48,
            high_key: 72,
            low_velocity: 40,
            high_velocity: 85,
            root_key: 60,
            detune_cents: 0.0,
            gain: 1.0,
            release_seconds: 0.0,
        },
        KeyZoneSpec {
            slot: s3,
            low_key: 48,
            high_key: 72,
            low_velocity: 96,
            high_velocity: 127,
            root_key: 64,
            detune_cents: 0.0,
            gain: 1.0,
            release_seconds: 0.0,
        },
    ];
    let refs = vec![ref_for(1, 10), ref_for(2, 20), ref_for(3, 30)];

    // Invalid velocity specs rejected explicitly.
    for (lo, hi) in [(0, 64), (1, 128), (80, 79)] {
        let bad = MultisampleState {
            gain: 1.0,
            overlap_policy: ZoneOverlapPolicy::FirstMatch,
            voice_limit: 8,
            zones: vec![KeyZoneSpec {
                slot: s1,
                low_key: 48,
                high_key: 72,
                low_velocity: lo,
                high_velocity: hi,
                root_key: 60,
                detune_cents: 0.0,
                gain: 1.0,
                release_seconds: 0.0,
            }],
        };
        assert_eq!(
            bad.validate().unwrap_err(),
            DeviceContractError::MalformedState
        );
    }

    // Disjoint velocity splits >8 on the SAME key are valid under LayerAll,
    // while 9 overlapping zones at one (key, velocity) are rejected!
    let disjoint_zones: Vec<KeyZoneSpec> = (0..10_u8)
        .map(|i| KeyZoneSpec {
            slot: s1,
            low_key: 60,
            high_key: 60,
            low_velocity: 1 + i * 12,
            high_velocity: 12 + i * 12,
            root_key: 60,
            detune_cents: 0.0,
            gain: 1.0,
            release_seconds: 0.0,
        })
        .collect();
    let disjoint_map = PreparedMultisampleMap::prepare_on_control(
        &disjoint_zones,
        &resources,
        out_rate,
        &tuning,
        ZoneOverlapPolicy::LayerAll,
        MultisampleLimits::DEFAULT,
    )
    .unwrap();
    assert_eq!(disjoint_map.selected_zones_for(60, 1).as_slice(), &[0]);
    assert_eq!(disjoint_map.selected_zones_for(60, 12).as_slice(), &[0]);
    assert_eq!(disjoint_map.selected_zones_for(60, 13).as_slice(), &[1]);
    assert_eq!(disjoint_map.selected_zones_for(60, 121).as_slice(), &[]); // gap above 120

    let too_many_overlap: Vec<KeyZoneSpec> = (0..9)
        .map(|_| KeyZoneSpec {
            slot: s1,
            low_key: 60,
            high_key: 60,
            low_velocity: 50,
            high_velocity: 60,
            root_key: 60,
            detune_cents: 0.0,
            gain: 1.0,
            release_seconds: 0.0,
        })
        .collect();
    assert_eq!(
        PreparedMultisampleMap::prepare_on_control(
            &too_many_overlap,
            &resources,
            out_rate,
            &tuning,
            ZoneOverlapPolicy::LayerAll,
            MultisampleLimits::DEFAULT,
        )
        .unwrap_err(),
        MultisampleError::OverlapLayerLimitExceeded
    );

    // Independent PCM oracle for key 62 across inclusive velocity boundaries,
    // overlap vel 45 (zones 0+1), gap vel 90 (silence), and hard boundary vel 96 (zone 2).
    let limits = NativeInstrumentRuntimeLimits {
        max_pair_bytes: 2 * 1024 * 1024,
        max_events_per_block: 259,
        max_active_occurrences: 64,
        max_tail_frames: 48_000 * 600,
    };
    let step_z0 = (freqs[62] / freqs[56]) * (44_100.0 / 48_000.0);
    let step_z1 = (freqs[62] / freqs[60]) * (48_000.0 / 48_000.0);
    let step_z2 = (freqs[62] / freqs[64]) * (96_000.0 / 48_000.0);

    for policy in [
        ZoneOverlapPolicy::FirstMatch,
        ZoneOverlapPolicy::HighestRootProximity,
        ZoneOverlapPolicy::LayerAll,
    ] {
        let state = MultisampleState {
            gain: 1.0,
            overlap_policy: policy,
            voice_limit: 8,
            zones: zones.clone(),
        }
        .to_native_with_assets(refs.clone())
        .unwrap();
        let factory = MULTISAMPLE_DEFINITION
            .prepare_instrument(
                &state,
                &DevicePreparationContext {
                    sample_rate: out_rate,
                    tuning: &tuning,
                    resources: &resources,
                },
            )
            .unwrap()
            .prepare_mutable_runtime()
            .unwrap()
            .unwrap();
        let mut pair = NativeInstrumentRuntimePair::new(factory.as_ref(), limits).unwrap();

        // 1. Velocity gap (90) on mapped key 62 -> exact silence.
        let mut gap_out = [[0.0_f32; 2]; 16];
        pair.begin_block();
        pair.process_block(
            &[NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 62,
                velocity: 90,
            }],
            &mut gap_out,
            &resources,
        )
        .unwrap();
        pair.commit_block();
        assert!(gap_out.iter().flatten().all(|&s| s == 0.0));
        assert!(pair.committed_is_quiescent());

        // 2. Overlap velocity 45 (both zone 0 [root 56, dist 6] & zone 1 [root 60, dist 2])
        //    plus simultaneous same-note at hard boundary velocity 96 (zone 2) at offset 8!
        let mut out = [[0.0_f32; 2]; 32];
        pair.begin_block();
        pair.process_block(
            &[
                NativeInstrumentEvent::NoteOn {
                    frame_offset: 0,
                    occurrence_id: 10,
                    pitch: 62,
                    velocity: 45,
                },
                NativeInstrumentEvent::NoteOn {
                    frame_offset: 8,
                    occurrence_id: 11,
                    pitch: 62,
                    velocity: 96,
                },
            ],
            &mut out,
            &resources,
        )
        .unwrap();
        pair.commit_block();

        for (n, actual) in out.iter().enumerate() {
            let mut expected = [0.0_f64; 2];
            let v10 = 45.0 / 127.0;
            if matches!(
                policy,
                ZoneOverlapPolicy::FirstMatch | ZoneOverlapPolicy::LayerAll
            ) {
                let s = oracle_interp_mono(&pcm_soft, (n as f64) * step_z0);
                expected[0] += s[0] * v10;
                expected[1] += s[1] * v10;
            }
            if matches!(
                policy,
                ZoneOverlapPolicy::HighestRootProximity | ZoneOverlapPolicy::LayerAll
            ) {
                let s = oracle_interp_stereo(&pcm_mid, (n as f64) * step_z1);
                expected[0] += s[0] * v10;
                expected[1] += s[1] * v10;
            }
            if n >= 8 {
                let s = oracle_interp_mono(&pcm_hard, ((n - 8) as f64) * step_z2);
                let v11 = 96.0 / 127.0;
                expected[0] += s[0] * v11;
                expected[1] += s[1] * v11;
            }
            for ch in 0..2 {
                assert!(
                    (f64::from(actual[ch]) - expected[ch]).abs() < 1e-5,
                    "policy={policy:?} frame={n} ch={ch} actual={} expected={}",
                    actual[ch],
                    expected[ch]
                );
            }
        }
    }
}

#[test]
fn span_rendering_pitch_bend_cc121_and_fading_are_bit_exact_across_block_partitions() {
    use std::num::NonZeroU64;

    let sample_rate = 48_000_u32;
    let pcm_mono: Vec<f32> = (0..4096)
        .map(|i| (std::f64::consts::TAU * 220.0 * (i as f64) / f64::from(sample_rate)).sin() as f32)
        .collect();
    let pcm_stereo: Vec<[f32; 2]> = (0..4096)
        .map(|i| {
            let ph = std::f64::consts::TAU * 330.0 * (i as f64) / f64::from(sample_rate);
            [ph.sin() as f32 * 0.7, ph.cos() as f32 * 0.6]
        })
        .collect();
    let s1 = DeviceAssetSlot::new(1).unwrap();
    let s2 = DeviceAssetSlot::new(2).unwrap();
    let views = [
        DeviceResourceView {
            slot: s1,
            identity: identity(21, 1),
            sample_rate,
            pcm: DeviceResourcePcm::Mono(&pcm_mono),
        },
        DeviceResourceView {
            slot: s2,
            identity: identity(22, 1),
            sample_rate,
            pcm: DeviceResourcePcm::Stereo(&pcm_stereo),
        },
    ];
    let resources = BorrowedDeviceResources(&views);
    let tuning = TuningTable::default();
    let state = MultisampleState {
        gain: 0.9,
        overlap_policy: ZoneOverlapPolicy::FirstMatch,
        voice_limit: 2,
        zones: vec![
            KeyZoneSpec {
                slot: s1,
                low_key: 0,
                high_key: 63,
                low_velocity: 1,
                high_velocity: 127,
                root_key: 60,
                detune_cents: 0.0,
                gain: 1.0,
                release_seconds: 0.005,
            },
            KeyZoneSpec {
                slot: s2,
                low_key: 64,
                high_key: 127,
                low_velocity: 1,
                high_velocity: 127,
                root_key: 67,
                detune_cents: 0.0,
                gain: 0.85,
                release_seconds: 0.005,
            },
        ],
    }
    .to_native_with_assets(vec![ref_for(1, 21), ref_for(2, 22)])
    .unwrap();
    let factory = MULTISAMPLE_DEFINITION
        .prepare_instrument(
            &state,
            &DevicePreparationContext {
                sample_rate,
                tuning: &tuning,
                resources: &resources,
            },
        )
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();

    let events = vec![
        NativeInstrumentEvent::NoteOn {
            frame_offset: 6,
            occurrence_id: 1,
            pitch: 60,
            velocity: 112,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 19,
            occurrence_id: 2,
            pitch: 67,
            velocity: 96,
        },
        NativeInstrumentEvent::PitchBend {
            frame_offset: 45,
            value: 3500,
        },
        NativeInstrumentEvent::NotePitchBend {
            frame_offset: 70,
            occurrence_id: NonZeroU64::new(2).unwrap(),
            cents: -175,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 92,
            occurrence_id: 1,
        },
        // Steals releasing voice 1 into fading pool while pitch-bent.
        NativeInstrumentEvent::NoteOn {
            frame_offset: 108,
            occurrence_id: 3,
            pitch: 72,
            velocity: 104,
        },
        NativeInstrumentEvent::ControlChange {
            frame_offset: 145,
            cc: 121,
            value: 0,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 210,
            occurrence_id: 2,
        },
    ];

    let total = 320_usize;
    let mut rt_whole = factory.create_runtime();
    let mut whole = vec![[0.0_f32; 2]; total];
    rt_whole
        .preflight_events(&events, total, &resources)
        .unwrap();
    rt_whole.process_block(&events, &mut whole, &resources);

    let mut rt_part = factory.create_runtime();
    let mut parted = vec![[0.0_f32; 2]; total];
    let splits = [0_usize, 13, 45, 92, 128, 177, 256, total];
    for w in splits.windows(2) {
        let (a, b) = (w[0], w[1]);
        let sub_events: Vec<_> = events
            .iter()
            .filter(|e| (a..b).contains(&e.frame_offset()))
            .map(|e| match *e {
                NativeInstrumentEvent::NoteOn {
                    frame_offset,
                    occurrence_id,
                    pitch,
                    velocity,
                } => NativeInstrumentEvent::NoteOn {
                    frame_offset: frame_offset - a,
                    occurrence_id,
                    pitch,
                    velocity,
                },
                NativeInstrumentEvent::NoteOff {
                    frame_offset,
                    occurrence_id,
                } => NativeInstrumentEvent::NoteOff {
                    frame_offset: frame_offset - a,
                    occurrence_id,
                },
                NativeInstrumentEvent::PitchBend {
                    frame_offset,
                    value,
                } => NativeInstrumentEvent::PitchBend {
                    frame_offset: frame_offset - a,
                    value,
                },
                NativeInstrumentEvent::NotePitchBend {
                    frame_offset,
                    occurrence_id,
                    cents,
                } => NativeInstrumentEvent::NotePitchBend {
                    frame_offset: frame_offset - a,
                    occurrence_id,
                    cents,
                },
                NativeInstrumentEvent::ControlChange {
                    frame_offset,
                    cc,
                    value,
                } => NativeInstrumentEvent::ControlChange {
                    frame_offset: frame_offset - a,
                    cc,
                    value,
                },
                other => other,
            })
            .collect();
        rt_part
            .preflight_events(&sub_events, b - a, &resources)
            .unwrap();
        rt_part.process_block(&sub_events, &mut parted[a..b], &resources);
    }

    assert_eq!(
        whole, parted,
        "multisample partitioned render must be bit-exact"
    );
    assert!(whole.iter().flatten().any(|&s| s.abs() > 1e-3));
}

#[test]
fn steady_sustain_fast_path_matches_scalar_and_handles_reordered_resources() {
    let s1 = DeviceAssetSlot::new(1).unwrap();
    let s2 = DeviceAssetSlot::new(2).unwrap();
    let stereo_pcm: Vec<[f32; 2]> = (0..120)
        .map(|i| {
            let t = i as f32 / 120.0;
            [(t * 17.0).sin() * 0.6, (t * 23.0).cos() * 0.5]
        })
        .collect();
    let mono_pcm: Vec<f32> = (0..115)
        .map(|i| ((i as f32 / 115.0) * 19.0).sin() * 0.55)
        .collect();

    let state = MultisampleState {
        gain: 0.9,
        overlap_policy: ZoneOverlapPolicy::FirstMatch,
        voice_limit: 8,
        zones: vec![
            KeyZoneSpec {
                slot: s1,
                low_key: 48,
                high_key: 60,
                low_velocity: 1,
                high_velocity: 127,
                root_key: 60,
                detune_cents: 13.0,
                gain: 0.85,
                release_seconds: 0.01,
            },
            KeyZoneSpec {
                slot: s2,
                low_key: 61,
                high_key: 72,
                low_velocity: 1,
                high_velocity: 127,
                root_key: 64,
                detune_cents: -9.0,
                gain: 0.8,
                release_seconds: 0.01,
            },
        ],
    }
    .to_native()
    .unwrap()
    .with_asset_references(vec![ref_for(1, 301), ref_for(2, 302)])
    .unwrap();

    let view1 = DeviceResourceView {
        slot: s1,
        identity: identity(301, 1),
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Stereo(&stereo_pcm),
    };
    let view2 = DeviceResourceView {
        slot: s2,
        identity: identity(302, 1),
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Mono(&mono_pcm),
    };
    let ordered_views = [view1, view2];
    let reordered_views = [view2, view1];
    let ordered_res = BorrowedDeviceResources(&ordered_views);
    let reordered_res = BorrowedDeviceResources(&reordered_views);

    let tuning = TuningTable::default();
    let factory = MULTISAMPLE_DEFINITION
        .prepare_instrument(
            &state,
            &DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &tuning,
                resources: &ordered_res,
            },
        )
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();

    // Prime two non-4-aligned blocks (55 + 73 = 128 frames) across both stereo and mono
    // steady-sustain voices, running past the end of each PCM buffer.
    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 58,
            velocity: 110,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 2,
            pitch: 67,
            velocity: 95,
        },
    ];

    let mut rt_ordered = factory.create_runtime();
    let mut rt_reordered = factory.create_runtime();
    let mut out_ordered = vec![[0.0_f32; 2]; 128];
    let mut out_reordered = vec![[0.0_f32; 2]; 128];

    // Ordered resources: 55 then 73 frames (exercises 4-wide chunks + 3-frame and 1-frame tails).
    rt_ordered
        .preflight_events(&events, 55, &ordered_res)
        .unwrap();
    rt_ordered.process_block(&events, &mut out_ordered[..55], &ordered_res);
    rt_ordered.preflight_events(&[], 73, &ordered_res).unwrap();
    rt_ordered.process_block(&[], &mut out_ordered[55..], &ordered_res);

    // Reordered resources: exercises O(1) hint miss -> linear scan fallback in both
    // resources_valid and resolve_zone_views.
    rt_reordered
        .preflight_events(&events, 128, &reordered_res)
        .unwrap();
    rt_reordered.process_block(&events, &mut out_reordered, &reordered_res);

    for (i, (a, b)) in out_ordered.iter().zip(&out_reordered).enumerate() {
        assert_eq!(
            a.map(f32::to_bits),
            b.map(f32::to_bits),
            "ordered vs reordered mismatch at frame {i}"
        );
    }

    // Compare against the exact scalar f64-accumulated linear interpolation oracle.
    let mut expected = vec![[0.0_f32; 2]; 128];
    let step1 = (tuning.frequency(58).unwrap() / tuning.frequency(60).unwrap())
        * 2.0_f64.powf(f64::from(13.0_f32) / 1200.0);
    let step2 = (tuning.frequency(67).unwrap() / tuning.frequency(64).unwrap())
        * 2.0_f64.powf(f64::from(-9.0_f32) / 1200.0);
    let gain1 = (f64::from(0.85_f32) * (110.0 / 127.0)) * f64::from(0.9_f32);
    let gain2 = (f64::from(0.8_f32) * (95.0 / 127.0)) * f64::from(0.9_f32);
    let mut pos1 = 0.0_f64;
    let mut pos2 = 0.0_f64;
    for frame in &mut expected {
        let mut sum0 = 0.0_f64;
        let mut sum1 = 0.0_f64;
        if pos1 < stereo_pcm.len() as f64 {
            let s = oracle_interp_stereo(&stereo_pcm, pos1);
            sum0 += s[0] * gain1;
            sum1 += s[1] * gain1;
            pos1 += step1;
        }
        if pos2 < mono_pcm.len() as f64 {
            let s = oracle_interp_mono(&mono_pcm, pos2);
            sum0 += s[0] * gain2;
            sum1 += s[1] * gain2;
            pos2 += step2;
        }
        *frame = [sum0 as f32, sum1 as f32];
    }
    for (i, (got, want)) in out_ordered.iter().zip(&expected).enumerate() {
        assert_eq!(
            got.map(f32::to_bits),
            want.map(f32::to_bits),
            "scalar oracle mismatch at frame {i}: got={got:?} want={want:?}"
        );
    }
    assert!(out_ordered.iter().flatten().any(|&s| s.abs() > 1e-3));
}

#[test]
fn multisample_fast_path_and_slow_path_share_exact_multiplicative_position_law() {
    // Non-dyadic step (e.g. 44_100 / 48_000 = 0.91875 or pitched ratio) where repeated
    // `pos += step` drifts from `start_pos + step * n`. Verify fast path and slow path
    // (triggered via unity occurrence gain) agree bit-for-bit on every frame and voice EOF.
    let pcm: Vec<f32> = (0..1024).map(|i| (i as f32) / 1024.0).collect();
    let s1 = DeviceAssetSlot::new(1).unwrap();
    let views = [DeviceResourceView {
        slot: s1,
        identity: identity(1, 1),
        sample_rate: 44_100,
        pcm: DeviceResourcePcm::Mono(&pcm),
    }];
    let resources = BorrowedDeviceResources(&views);
    let tuning = TuningTable::default();
    let state = MultisampleState {
        gain: 1.0,
        overlap_policy: ZoneOverlapPolicy::FirstMatch,
        voice_limit: 4,
        zones: vec![KeyZoneSpec {
            slot: s1,
            low_key: 0,
            high_key: 127,
            low_velocity: 1,
            high_velocity: 127,
            root_key: 60,
            detune_cents: 17.0,
            gain: 1.0,
            release_seconds: 0.0,
        }],
    }
    .to_native_with_assets(vec![ref_for(1, 1)])
    .unwrap();
    let factory = MULTISAMPLE_DEFINITION
        .prepare_instrument(
            &state,
            &DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &tuning,
                resources: &resources,
            },
        )
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();

    let mut fast = factory.create_runtime();
    let mut slow = factory.create_runtime();
    let note_on = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 61,
        velocity: 127,
    }];
    let unity = [hex_lattice::NativeInstrumentOccurrenceGain::new(1, 1.0, 1.0, 1, 0).unwrap()];

    // Render 512 frames (well inside source, exercises fast-path), then 700 frames past EOF.
    let mut fast_a = vec![[0.0_f32; 2]; 512];
    let mut slow_a = vec![[0.0_f32; 2]; 512];
    fast.preflight_events(&note_on, 512, &resources).unwrap();
    fast.process_block(&note_on, &mut fast_a, &resources);
    slow.preflight_events(&note_on, 512, &resources).unwrap();
    slow.preflight_occurrence_gains(&note_on, &unity).unwrap();
    slow.process_block_with_clock_and_occurrence_gains(
        &note_on,
        &mut slow_a,
        None,
        &unity,
        &resources,
    );
    for (i, (a, b)) in fast_a.iter().zip(&slow_a).enumerate() {
        assert_eq!(
            a.map(f32::to_bits),
            b.map(f32::to_bits),
            "fast vs slow mismatch at frame {i}"
        );
    }

    let mut fast_b = vec![[0.0_f32; 2]; 700];
    let mut slow_b = vec![[0.0_f32; 2]; 700];
    fast.preflight_events(&[], 700, &resources).unwrap();
    fast.process_block(&[], &mut fast_b, &resources);
    slow.preflight_events(&[], 700, &resources).unwrap();
    slow.process_block(&[], &mut slow_b, &resources);
    assert_eq!(fast_b, slow_b);
    assert!(fast.is_quiescent());
    assert!(slow.is_quiescent());
}

#[test]
fn multisample_per_note_mpe_timbre_and_pressure_modulate_targeted_voice_only() {
    use std::num::NonZeroU64;

    let pcm = [0.4_f32; 128];
    let s1 = DeviceAssetSlot::new(1).unwrap();
    let views = [DeviceResourceView {
        slot: s1,
        identity: identity(91, 1),
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Mono(&pcm),
    }];
    let resources = BorrowedDeviceResources(&views);
    let tuning = TuningTable::default();
    let state = MultisampleState {
        gain: 1.0,
        overlap_policy: ZoneOverlapPolicy::FirstMatch,
        voice_limit: 4,
        zones: vec![KeyZoneSpec {
            slot: s1,
            low_key: 0,
            high_key: 127,
            low_velocity: 1,
            high_velocity: 127,
            root_key: 60,
            detune_cents: 0.0,
            gain: 1.0,
            release_seconds: 0.0,
        }],
    }
    .to_native_with_assets(vec![ref_for(1, 91)])
    .unwrap();
    let factory = MULTISAMPLE_DEFINITION
        .prepare_instrument(
            &state,
            &DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &tuning,
                resources: &resources,
            },
        )
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    assert!(factory.supports_note_pressure());
    assert!(factory.create_runtime().supports_note_pressure());
    assert_eq!(
        factory
            .parameter_modulation_semantics(GAIN)
            .map(|s| s.modulation),
        Some(hex_lattice_contract::ParameterModulation::SampleRate)
    );
    assert_eq!(factory.parameter_modulation_semantics(VOICE_LIMIT), None);

    let render = |events: &[NativeInstrumentEvent]| {
        let mut rt = factory.create_runtime();
        let mut out = [[0.0_f32; 2]; 32];
        rt.preflight_events(events, out.len(), &resources).unwrap();
        rt.process_block(events, &mut out, &resources);
        out
    };
    let note_on = NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 127,
    };
    let base = render(&[note_on]);
    let with_timbre = render(&[
        note_on,
        NativeInstrumentEvent::NoteTimbre {
            frame_offset: 0,
            occurrence_id: NonZeroU64::new(1).unwrap(),
            value: 127,
        },
    ]);
    let with_pressure = render(&[
        note_on,
        NativeInstrumentEvent::NotePressure {
            frame_offset: 0,
            occurrence_id: NonZeroU64::new(1).unwrap(),
            value: 127,
        },
    ]);
    let other = render(&[
        note_on,
        NativeInstrumentEvent::NotePressure {
            frame_offset: 0,
            occurrence_id: NonZeroU64::new(9).unwrap(),
            value: 127,
        },
    ]);
    assert_eq!(base, other);
    assert!((base[0][0] - 0.4).abs() < 1e-6);
    assert!((with_timbre[0][0] - 0.5).abs() < 1e-6);
    assert!((with_pressure[0][0] - 0.6).abs() < 1e-6);
}
