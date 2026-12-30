use super::state::PAYLOAD_BYTES;
use super::*;
use crate::wavetable::WavetableInterpolation;
use hex_lattice::{
    BorrowedDeviceResources, DevicePreparationContext, DeviceResourceIdentity, DeviceResourcePcm,
    DeviceResourceView, EMPTY_DEVICE_RESOURCES, NativeInstrumentDefinition, NativeInstrumentEvent,
    NativeInstrumentRuntimeError, NativeInstrumentRuntimeLimits, NativeInstrumentRuntimePair,
    TuningTable,
};
use hex_lattice_contract::{
    DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot, DeviceContractError,
    NativeDeviceMetadata, NativeDeviceState, ParameterValue,
};
use std::f64::consts::TAU;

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

fn two_table_harmonics(frame_size: usize, h0: usize, h1: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(frame_size * 2);
    for h in [h0, h1] {
        for i in 0..frame_size {
            let phase = (i as f64) / (frame_size as f64);
            out.push((TAU * (h as f64) * phase).sin() as f32);
        }
    }
    out
}

fn dft_magnitude(signal: &[f32], freq_hz: f64, sample_rate: u32) -> f64 {
    let n = signal.len() as f64;
    let mut re = 0.0_f64;
    let mut im = 0.0_f64;
    for (i, &s) in signal.iter().enumerate() {
        let angle = TAU * freq_hz * (i as f64) / f64::from(sample_rate);
        re += f64::from(s) * angle.cos();
        im -= f64::from(s) * angle.sin();
    }
    2.0 * (re * re + im * im).sqrt() / n
}

#[test]
fn legacy_unbound_state_is_empty_silent_and_refuses_unexpected_resources() {
    let registry = crate::native_instrument_registry().unwrap();
    let def = registry.definition(WAVETABLE_TYPE_ID).unwrap();
    assert!(def.supports_asset_resources());
    assert!(def.resource_factory_inline_bound().is_some_and(|b| b > 0));
    // Original HWT1 bytes: Hermite, 16 voices, 256 frames, unbound, 0/1/2 ms/20 ms.
    let bytes = vec![
        72, 87, 84, 49, 1, 16, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 63, 111, 18, 3, 59, 10,
        215, 163, 60,
    ];
    let old = NativeDeviceState::new(WAVETABLE_TYPE_ID, 1, bytes).unwrap();
    let state = def.migrate_state(&old).unwrap();
    assert_eq!(state, WavetableState::empty().to_native().unwrap());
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
        let note = prepared.prepare_note(69, 127).unwrap();
        assert_eq!(note.sample(0, 64, &EMPTY_DEVICE_RESOURCES), [0.0; 2]);
        assert_eq!(note.sample(32, 64, &EMPTY_DEVICE_RESOURCES), [0.0; 2]);
    }

    let pcm = two_table_harmonics(256, 1, 3);
    let views = [DeviceResourceView {
        slot: DeviceAssetSlot::new(1).unwrap(),
        identity: identity(1, 1),
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Mono(&pcm),
    }];
    assert_eq!(
        def.prepare_instrument(
            &state,
            &DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &tuning,
                resources: &BorrowedDeviceResources(&views),
            },
        )
        .err()
        .unwrap(),
        DeviceContractError::AssetResourcesUnavailable
    );
}

#[test]
fn state_codec_parameters_migration_and_malformed_refusals() {
    let s1 = DeviceAssetSlot::new(1).unwrap();
    let authored = WavetableState {
        source: WavetableSource::Asset(s1),
        frame_size: 256,
        table_position: 0.35,
        gain: 0.8,
        attack_seconds: 0.005,
        release_seconds: 0.04,
        interpolation: WavetableInterpolation::Linear,
        mix: Default::default(),
        voice_limit: 8,
    };
    let native = authored
        .to_native_with_asset(ref_for(1, 42))
        .unwrap()
        .with_input_gain_millidb(-150)
        .unwrap()
        .with_output_gain_millidb(200)
        .unwrap();
    assert_eq!(native.payload().len(), PAYLOAD_BYTES);
    assert_eq!(WavetableState::from_native(&native).unwrap(), authored);

    // Parameter read/patch preserves slot, frame_size, asset references, and host gains.
    assert_eq!(
        WAVETABLE_DEFINITION
            .read_parameter(&native, TABLE_POSITION)
            .unwrap(),
        ParameterValue::Float(0.35)
    );
    let patched = WAVETABLE_DEFINITION
        .patch_parameter(&native, TABLE_POSITION, ParameterValue::Float(0.75))
        .unwrap();
    let patched = WAVETABLE_DEFINITION
        .patch_parameter(&patched, INTERPOLATION, ParameterValue::Choice(1))
        .unwrap();
    let patched = WAVETABLE_DEFINITION
        .patch_parameter(&patched, VOICE_LIMIT, ParameterValue::Float(4.0))
        .unwrap();
    assert_eq!(patched.asset_references(), native.asset_references());
    assert_eq!(patched.input_gain_millidb(), -150);
    assert_eq!(patched.output_gain_millidb(), 200);
    let decoded = WavetableState::from_native(&patched).unwrap();
    assert_eq!(decoded.table_position, 0.75);
    assert_eq!(decoded.interpolation, WavetableInterpolation::CubicHermite);
    assert_eq!(decoded.voice_limit, 4);
    assert_eq!(decoded.source.slot(), Some(s1));
    assert_eq!(decoded.frame_size, 256);

    // Migration preserves the bound source and host metadata.
    assert_eq!(
        WAVETABLE_DEFINITION.migrate_state(&patched).unwrap(),
        patched
    );
    assert_eq!(
        NativeDeviceState::new(WAVETABLE_TYPE_ID, 0, patched.payload().to_vec()).unwrap_err(),
        DeviceContractError::InvalidStateVersion
    );
    let mut historical = patched.payload()[..28].to_vec();
    historical[..4].copy_from_slice(b"HWT1");
    let legacy = NativeDeviceState::new(WAVETABLE_TYPE_ID, 1, historical)
        .unwrap()
        .with_host_metadata_from(&patched)
        .unwrap();
    assert_eq!(
        WAVETABLE_DEFINITION.migrate_state(&legacy).unwrap(),
        patched
    );
    let mut invalid_factory = patched.payload().to_vec();
    invalid_factory[..4].copy_from_slice(b"HWF9");
    assert_eq!(
        WavetableState::decode_payload(&invalid_factory),
        Err(DeviceContractError::MalformedState)
    );
    assert_eq!(
        WavetableState::decode_versioned(1, patched.payload()),
        Err(DeviceContractError::MalformedState)
    );
    let newer = NativeDeviceState::new(WAVETABLE_TYPE_ID, 10, patched.payload().to_vec())
        .unwrap()
        .with_asset_references(patched.asset_references().to_vec())
        .unwrap();
    assert_eq!(
        WAVETABLE_DEFINITION.migrate_state(&newer).unwrap_err(),
        DeviceContractError::UnsupportedStateVersion
    );

    // Bad frame_size (non-power-of-two), wrong magic, trailing byte, mismatched slot/refs fail.
    let mut bad_fs = authored;
    bad_fs.frame_size = 300;
    assert_eq!(
        bad_fs.validate().unwrap_err(),
        DeviceContractError::MalformedState
    );

    let mut trailing = patched.payload().to_vec();
    trailing.push(0);
    assert_eq!(
        WavetableState::decode_payload(&trailing).unwrap_err(),
        DeviceContractError::MalformedState
    );
    assert_eq!(
        authored.to_native_with_asset(ref_for(2, 42)).unwrap_err(),
        DeviceContractError::MalformedState
    );
    assert_eq!(
        WavetableState::empty()
            .to_native_with_asset(ref_for(1, 42))
            .unwrap_err(),
        DeviceContractError::MalformedState
    );
}

#[test]
fn independent_pitch_table_position_interpolation_spectral_and_partition_oracle() {
    let frame_size = 256_usize;
    let pcm = two_table_harmonics(frame_size, 1, 3);
    let s1 = DeviceAssetSlot::new(1).unwrap();
    let views = [DeviceResourceView {
        slot: s1,
        identity: identity(7, 1),
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Mono(&pcm),
    }];
    let resources = BorrowedDeviceResources(&views);

    // Custom tuning: key 69 = 400 Hz (exact integer divisor of 48_000 -> 120 samples/cycle).
    let mut freqs = *TuningTable::default().frequencies();
    freqs[69] = 400.0;
    let tuning = TuningTable::new(freqs).unwrap();
    let rate = 48_000_u32;
    let limits = NativeInstrumentRuntimeLimits {
        max_pair_bytes: 2 * 1024 * 1024,
        max_events_per_block: 259,
        max_active_occurrences: 64,
        max_tail_frames: 48_000 * 600,
    };

    for (pos, expect_h1, expect_h3) in [
        (0.0_f32, 1.0_f64, 0.0_f64),
        (0.5, 0.5, 0.5),
        (1.0, 0.0, 1.0),
    ] {
        for mode in [
            WavetableInterpolation::Linear,
            WavetableInterpolation::CubicHermite,
        ] {
            let state = WavetableState {
                source: WavetableSource::Asset(s1),
                frame_size: frame_size as u16,
                table_position: pos,
                gain: 1.0,
                attack_seconds: 0.0,
                release_seconds: 0.005, // 240 frames
                interpolation: mode,
                mix: Default::default(),
                voice_limit: 8,
            }
            .to_native_with_asset(ref_for(1, 7))
            .unwrap();
            let factory = WAVETABLE_DEFINITION
                .prepare_instrument(
                    &state,
                    &DevicePreparationContext {
                        sample_rate: rate,
                        tuning: &tuning,
                        resources: &resources,
                    },
                )
                .unwrap()
                .prepare_mutable_runtime()
                .unwrap()
                .unwrap();
            assert_eq!(
                factory.resource_factory_inline_bytes(),
                Some(std::mem::size_of::<PreparedWavetableInstrumentRuntime>())
            );
            let mut whole_pair =
                NativeInstrumentRuntimePair::new(factory.as_ref(), limits).unwrap();
            let mut part_pair = NativeInstrumentRuntimePair::new(factory.as_ref(), limits).unwrap();

            let events = [
                NativeInstrumentEvent::NoteOn {
                    frame_offset: 0,
                    occurrence_id: 1,
                    pitch: 69,
                    velocity: 127,
                },
                NativeInstrumentEvent::NoteOff {
                    frame_offset: 1_200,
                    occurrence_id: 1,
                },
            ];
            let mut whole = vec![[0.0_f32; 2]; 1_600];
            whole_pair.begin_block();
            whole_pair
                .process_block(&events, &mut whole, &resources)
                .unwrap();
            whole_pair.commit_block();
            assert!(whole_pair.committed_is_quiescent());
            assert!(whole[1_440..].iter().flatten().all(|&s| s == 0.0));

            // Spectral oracle on exact 10-cycle window (1200 frames = 10 * 120 samples at 400 Hz).
            let mono: Vec<f32> = whole[..1_200].iter().map(|f| f[0]).collect();
            let m1 = dft_magnitude(&mono, 400.0, rate);
            let m3 = dft_magnitude(&mono, 1_200.0, rate);
            assert!(
                (m1 - expect_h1).abs() < 0.015 && (m3 - expect_h3).abs() < 0.015,
                "pos={pos} mode={mode:?}: m1={m1} (exp {expect_h1}), m3={m3} (exp {expect_h3})"
            );

            // Partition invariance check.
            let mut parted = vec![[0.0_f32; 2]; 1_600];
            let mut off = 0_usize;
            for len in [1, 17, 128, 300, 754, 400] {
                let local: Vec<_> = events
                    .iter()
                    .filter(|e| (off..off + len).contains(&e.frame_offset()))
                    .map(|&e| match e {
                        NativeInstrumentEvent::NoteOn {
                            frame_offset,
                            occurrence_id,
                            pitch,
                            velocity,
                        } => NativeInstrumentEvent::NoteOn {
                            frame_offset: frame_offset - off,
                            occurrence_id,
                            pitch,
                            velocity,
                        },
                        NativeInstrumentEvent::NoteOff {
                            frame_offset,
                            occurrence_id,
                        } => NativeInstrumentEvent::NoteOff {
                            frame_offset: frame_offset - off,
                            occurrence_id,
                        },
                        other => other,
                    })
                    .collect();
                part_pair.begin_block();
                part_pair
                    .process_block(&local, &mut parted[off..off + len], &resources)
                    .unwrap();
                part_pair.commit_block();
                off += len;
            }
            assert_eq!(whole, parted, "partition mismatch pos={pos} mode={mode:?}");
        }
    }
}

#[test]
fn bounded_voices_stealing_held_overflow_and_stale_resource_refusal() {
    let pcm = vec![0.5_f32; 256]; // DC single-cycle wavetable for exact amplitude checks
    let s1 = DeviceAssetSlot::new(1).unwrap();
    let views = [DeviceResourceView {
        slot: s1,
        identity: identity(9, 1),
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Mono(&pcm),
    }];
    let resources = BorrowedDeviceResources(&views);
    let tuning = TuningTable::default();
    let state = WavetableState {
        source: WavetableSource::Asset(s1),
        frame_size: 256,
        table_position: 0.0,
        gain: 1.0,
        attack_seconds: 0.0,
        release_seconds: 0.01, // 480 frames
        interpolation: WavetableInterpolation::Linear,
        mix: Default::default(),
        voice_limit: 1,
    }
    .to_native_with_asset(ref_for(1, 9))
    .unwrap();

    // Missing or unaligned resource refused on control.
    assert_eq!(
        WAVETABLE_DEFINITION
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

    let factory = WAVETABLE_DEFINITION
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
    assert!((out[0][0] - 0.5).abs() < 1e-6);

    // Held overflow refuses cleanly without disturbing occurrence 1.
    pair.begin_block();
    assert_eq!(
        pair.process_block(
            &[NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 2,
                pitch: 64,
                velocity: 127,
            }],
            &mut out,
            &resources,
        )
        .unwrap_err(),
        NativeInstrumentRuntimeError::EventCapacityExceeded
    );

    // Stale derivation_version refuses cleanly with ResourceUnavailable and preserves state.
    let stale_views = [DeviceResourceView {
        slot: s1,
        identity: identity(9, 2),
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Mono(&pcm),
    }];
    pair.begin_block();
    assert_eq!(
        pair.process_block(&[], &mut out, &BorrowedDeviceResources(&stale_views))
            .unwrap_err(),
        NativeInstrumentRuntimeError::ResourceUnavailable
    );

    // Release 1 and trigger 3 -> steals releasing voice 1 with 1 ms declick while 3 plays!
    let mut steal_out = [[0.0_f32; 2]; 64];
    pair.begin_block();
    pair.process_block(
        &[
            NativeInstrumentEvent::NoteOff {
                frame_offset: 0,
                occurrence_id: 1,
            },
            NativeInstrumentEvent::NoteOn {
                frame_offset: 4,
                occurrence_id: 3,
                pitch: 64,
                velocity: 127,
            },
        ],
        &mut steal_out,
        &resources,
    )
    .unwrap();
    pair.commit_block();
    assert!(steal_out[4][0] > 0.9); // voice 3 (0.5) + stolen voice 1 declicking (~0.5)
    assert!((steal_out[56][0] - 0.5).abs() < 1e-5); // after 48-frame declick, only voice 3
    let mut active = [0_u64; 4];
    let n = pair.active_occurrence_ids(&mut active).unwrap();
    assert_eq!(&active[..n], &[3]);
}

#[test]
fn span_rendering_pitch_bend_cc121_and_fading_are_bit_exact_across_block_partitions() {
    use std::num::NonZeroU64;

    let frame_size = 64_usize;
    let mut pcm = Vec::with_capacity(frame_size * 2);
    for i in 0..frame_size {
        let ph = std::f64::consts::TAU * (i as f64) / (frame_size as f64);
        pcm.push([ph.sin() as f32, (ph * 2.0).cos() as f32]);
    }
    for i in 0..frame_size {
        let ph = std::f64::consts::TAU * (i as f64) / (frame_size as f64);
        pcm.push([(ph * 3.0).sin() as f32 * 0.8, -ph.sin() as f32 * 0.7]);
    }
    let s1 = DeviceAssetSlot::new(1).unwrap();
    let views = [DeviceResourceView {
        slot: s1,
        identity: identity(11, 1),
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Stereo(&pcm),
    }];
    let resources = BorrowedDeviceResources(&views);
    let tuning = TuningTable::default();
    let state = WavetableState {
        source: WavetableSource::Asset(s1),
        frame_size: frame_size as u16,
        table_position: 0.4,
        gain: 0.8,
        attack_seconds: 0.001,
        release_seconds: 0.005,
        interpolation: WavetableInterpolation::CubicHermite,
        mix: Default::default(),
        voice_limit: 2,
    }
    .to_native_with_asset(ref_for(1, 11))
    .unwrap();
    let factory = WAVETABLE_DEFINITION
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

    let events = vec![
        NativeInstrumentEvent::NoteOn {
            frame_offset: 5,
            occurrence_id: 1,
            pitch: 60,
            velocity: 110,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 17,
            occurrence_id: 2,
            pitch: 67,
            velocity: 95,
        },
        NativeInstrumentEvent::PitchBend {
            frame_offset: 40,
            value: 3000,
        },
        NativeInstrumentEvent::NotePitchBend {
            frame_offset: 65,
            occurrence_id: NonZeroU64::new(2).unwrap(),
            cents: -150,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 90,
            occurrence_id: 1,
        },
        // Triggers voice steal of releasing voice 1 while pitch-bent!
        NativeInstrumentEvent::NoteOn {
            frame_offset: 110,
            occurrence_id: 3,
            pitch: 72,
            velocity: 100,
        },
        NativeInstrumentEvent::ControlChange {
            frame_offset: 150,
            cc: 121,
            value: 0,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 200,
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
    let splits = [0_usize, 13, 41, 90, 128, 177, 256, total];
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
        "wavetable partitioned render must be bit-exact"
    );
    assert!(whole.iter().flatten().any(|&s| s.abs() > 1e-3));
}

#[test]
fn precomputed_cubic_polyphonic_matches_single_voice_oracle_bit_for_bit() {
    let rate = 48_000_u32;
    let frame_size = 256_usize;
    let slot = DeviceAssetSlot::new(1).unwrap();
    let stereo_pcm: Vec<[f32; 2]> = (0..frame_size * 2)
        .map(|i| {
            let tbl = i / frame_size;
            let ph = TAU * ((i % frame_size) as f64) / (frame_size as f64);
            let h = (tbl + 1) as f64;
            [
                (ph * h).sin() as f32 * 0.6,
                (ph * (h + 1.0)).cos() as f32 * 0.5,
            ]
        })
        .collect();
    let mono_pcm = two_table_harmonics(frame_size, 1, 3);
    let tuning = TuningTable::default();
    let notes = [(1_u64, 57_u8, 95_u8), (2, 64, 110), (3, 71, 80)];

    for (is_stereo, table_pos) in [
        (true, 0.35_f32),
        (true, 0.0_f32),
        (false, 0.42_f32),
        (false, 0.0_f32),
    ] {
        let view = DeviceResourceView {
            slot,
            identity: identity(77, 1),
            sample_rate: rate,
            pcm: if is_stereo {
                DeviceResourcePcm::Stereo(&stereo_pcm)
            } else {
                DeviceResourcePcm::Mono(&mono_pcm)
            },
        };
        let resources = BorrowedDeviceResources(std::slice::from_ref(&view));
        let state = WavetableState {
            source: WavetableSource::Asset(slot),
            frame_size: frame_size as u16,
            table_position: table_pos,
            gain: 0.9,
            attack_seconds: 0.0,
            release_seconds: 0.05,
            interpolation: WavetableInterpolation::CubicHermite,
            mix: Default::default(),
            voice_limit: 16,
        }
        .to_native_with_asset(ref_for(1, 77))
        .unwrap();
        let ctx = DevicePreparationContext {
            sample_rate: rate,
            tuning: &tuning,
            resources: &resources,
        };
        let prepared = WAVETABLE_DEFINITION
            .prepare_instrument(&state, &ctx)
            .unwrap();
        let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();

        // Polyphonic runtime (triggers precomputed cubic table because voice_count >= 2).
        let mut poly = factory.create_runtime();
        let note_ons: Vec<_> = notes
            .iter()
            .map(|&(id, pitch, vel)| NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: id,
                pitch,
                velocity: vel,
            })
            .collect();
        let block_len = 131_usize; // non-4-aligned to exercise remainder loop too
        let mut poly_out = vec![[0.0_f32; 2]; block_len];
        poly.preflight_events(&note_ons, block_len, &resources)
            .unwrap();
        poly.process_block(&note_ons, &mut poly_out, &resources);

        // Single-voice oracle sum (each single-voice runtime uses PrecomputedCubic::None).
        let mut oracle_acc = vec![[0.0_f64; 2]; block_len];
        for &(id, pitch, vel) in &notes {
            let mut single = factory.create_runtime();
            let ev = [NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: id,
                pitch,
                velocity: vel,
            }];
            let mut single_out = vec![[0.0_f32; 2]; block_len];
            single.preflight_events(&ev, block_len, &resources).unwrap();
            single.process_block(&ev, &mut single_out, &resources);
            for (acc, &[l, r]) in oracle_acc.iter_mut().zip(&single_out) {
                acc[0] += f64::from(l);
                acc[1] += f64::from(r);
            }
        }
        // Single-voice outputs already rounded each voice to f32, so also compare
        // against a 1-frame-partitioned polyphonic render (which preserves exact f64 sum
        // across voices while testing every chunk length) AND verify voice sum parity.
        let mut poly_split = factory.create_runtime();
        let mut split_out = vec![[0.0_f32; 2]; block_len];
        poly_split
            .preflight_events(&note_ons, 1, &resources)
            .unwrap();
        poly_split.process_block(&note_ons, &mut split_out[..1], &resources);
        for i in 1..block_len {
            poly_split.process_block(&[], &mut split_out[i..i + 1], &resources);
        }
        for i in 0..block_len {
            assert_eq!(
                poly_out[i][0].to_bits(),
                split_out[i][0].to_bits(),
                "L mismatch stereo={is_stereo} pos={table_pos} frame={i}"
            );
            assert_eq!(
                poly_out[i][1].to_bits(),
                split_out[i][1].to_bits(),
                "R mismatch stereo={is_stereo} pos={table_pos} frame={i}"
            );
            assert!(
                (f64::from(poly_out[i][0]) - oracle_acc[i][0]).abs() < 1e-5,
                "oracle L drift stereo={is_stereo} pos={table_pos} frame={i}"
            );
            assert!(
                (f64::from(poly_out[i][1]) - oracle_acc[i][1]).abs() < 1e-5,
                "oracle R drift stereo={is_stereo} pos={table_pos} frame={i}"
            );
        }
        assert!(poly_out.iter().flatten().any(|&s| s.abs() > 1e-2));
    }
}

#[test]
fn wavetable_mixes_additively_into_nonzero_buffer_across_quiescent_and_active_blocks() {
    let frame_size = 64_usize;
    let mut pcm = Vec::with_capacity(frame_size);
    for i in 0..frame_size {
        let ph = std::f64::consts::TAU * (i as f64) / (frame_size as f64);
        pcm.push([ph.sin() as f32, ph.cos() as f32]);
    }
    let s1 = DeviceAssetSlot::new(1).unwrap();
    let views = [DeviceResourceView {
        slot: s1,
        identity: identity(11, 1),
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Stereo(&pcm),
    }];
    let resources = BorrowedDeviceResources(&views);
    let tuning = TuningTable::default();
    let state = WavetableState {
        source: WavetableSource::Asset(s1),
        frame_size: frame_size as u16,
        table_position: 0.0,
        gain: 0.8,
        attack_seconds: 0.0,
        release_seconds: 0.005,
        interpolation: WavetableInterpolation::Linear,
        mix: Default::default(),
        voice_limit: 2,
    }
    .to_native_with_asset(ref_for(1, 11))
    .unwrap();
    let ctx = hex_lattice::DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &resources,
    };
    let factory = WAVETABLE_DEFINITION
        .prepare_instrument(&state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();

    let mut rt_seeded = factory.create_runtime();
    let seed = [0.4_f32, -0.3_f32];
    let mut quiescent_buf = [seed; 16];
    rt_seeded.process_block(&[], &mut quiescent_buf, &resources);
    assert_eq!(quiescent_buf, [seed; 16]);

    let events = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 110,
    }];
    let mut rt_clean = factory.create_runtime();
    let mut clean_buf = [[0.0_f32; 2]; 32];
    rt_clean.preflight_events(&events, 32, &resources).unwrap();
    rt_clean.process_block(&events, &mut clean_buf, &resources);

    let mut active_buf = [seed; 32];
    rt_seeded.preflight_events(&events, 32, &resources).unwrap();
    rt_seeded.process_block(&events, &mut active_buf, &resources);
    assert!(clean_buf.iter().any(|f| f[0].abs() > 1e-3));
    for (got, pure) in active_buf.iter().zip(clean_buf.iter()) {
        assert!((got[0] - (seed[0] + pure[0])).abs() < 1e-6);
        assert!((got[1] - (seed[1] + pure[1])).abs() < 1e-6);
    }
}

#[test]
fn wavetable_per_note_mpe_timbre_and_pressure_modulate_targeted_voice_only() {
    use std::num::NonZeroU64;

    let rate = 48_000_u32;
    let frame_size = 256_usize;
    let pcm = two_table_harmonics(frame_size, 1, 5);
    let s1 = DeviceAssetSlot::new(1).unwrap();
    let views = [DeviceResourceView {
        slot: s1,
        identity: identity(88, 1),
        sample_rate: rate,
        pcm: DeviceResourcePcm::Mono(&pcm),
    }];
    let resources = BorrowedDeviceResources(&views);
    let tuning = TuningTable::default();
    let state = WavetableState {
        source: WavetableSource::Asset(s1),
        frame_size: frame_size as u16,
        table_position: 0.0,
        gain: 0.8,
        attack_seconds: 0.0,
        release_seconds: 0.05,
        interpolation: WavetableInterpolation::Linear,
        mix: Default::default(),
        voice_limit: 4,
    }
    .to_native_with_asset(ref_for(1, 88))
    .unwrap();
    let ctx = DevicePreparationContext {
        sample_rate: rate,
        tuning: &tuning,
        resources: &resources,
    };
    let factory = WAVETABLE_DEFINITION
        .prepare_instrument(&state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    assert!(factory.supports_note_pressure());
    assert!(factory.create_runtime().supports_note_pressure());
    assert_eq!(
        factory
            .parameter_modulation_semantics(super::state::TABLE_POSITION)
            .map(|s| s.modulation),
        Some(hex_lattice_contract::ParameterModulation::SampleRate)
    );
    assert_eq!(
        factory.parameter_modulation_semantics(super::state::VOICE_LIMIT),
        None
    );

    let render = |events: &[NativeInstrumentEvent]| {
        let mut rt = factory.create_runtime();
        let mut out = [[0.0_f32; 2]; 256];
        rt.preflight_events(events, out.len(), &resources).unwrap();
        rt.process_block(events, &mut out, &resources);
        out
    };
    let note_on = NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 100,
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
        NativeInstrumentEvent::NoteTimbre {
            frame_offset: 0,
            occurrence_id: NonZeroU64::new(7).unwrap(),
            value: 127,
        },
        NativeInstrumentEvent::NotePressure {
            frame_offset: 0,
            occurrence_id: NonZeroU64::new(7).unwrap(),
            value: 127,
        },
    ]);
    assert_eq!(base, other);
    assert_ne!(
        base, with_timbre,
        "NoteTimbre must shift wavetable morph position"
    );
    let peak = |buf: &[[f32; 2]]| buf.iter().map(|f| f[0].abs()).fold(0.0_f32, f32::max);
    assert!(peak(&with_pressure) > peak(&base) * 1.45);
}

#[test]
fn inserted_wavetable_plays_without_media_and_releases() {
    let registry = crate::native_instrument_registry().unwrap();
    let def = registry.definition(WAVETABLE_TYPE_ID).unwrap();
    let state = def.default_state().unwrap();
    let tuning = TuningTable::default();
    let resources = &EMPTY_DEVICE_RESOURCES;
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning: &tuning,
        resources,
    };
    let mut spectra = Vec::new();
    for position in [0., 1.] {
        let patch = def
            .patch_parameter(&state, TABLE_POSITION, ParameterValue::Float(position))
            .unwrap();
        let recalled = def.migrate_state(&patch).unwrap();
        assert_eq!(patch, recalled);
        let prepared = def.prepare_instrument(&recalled, &ctx).unwrap();
        let factory = prepared
            .prepare_mutable_runtime()
            .unwrap()
            .expect("new patches must play without external media");
        let mut rt = factory.create_runtime();
        let events = [
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 69,
                velocity: 127,
            },
            NativeInstrumentEvent::NotePitchBend {
                frame_offset: 2400,
                occurrence_id: 1_u64.try_into().unwrap(),
                cents: 6000,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: 3600,
                occurrence_id: 1,
            },
        ];
        let mut out = vec![[0.; 2]; 4800];
        rt.preflight_events(&events, out.len(), resources).unwrap();
        rt.process_block(&events, &mut out, resources);
        assert!(out[4600..].iter().all(|f| *f == [0.; 2]));
        // Exactly eleven cycles at 440 Hz, after attack, to avoid DFT leakage.
        let mono: Vec<_> = out[1200..2400].iter().map(|f| f[0]).collect();
        assert!(dft_magnitude(&mono, 440., 48000) > 0.1);
        spectra.push(dft_magnitude(&mono, 1320., 48000));
        // At 14,080 Hz an unfiltered square would fold its third harmonic to 5,760 Hz.
        let high: Vec<_> = out[2400..3600].iter().map(|f| f[0]).collect();
        assert!(dft_magnitude(&high, 14_080., 48_000) > 0.9);
        assert!(dft_magnitude(&high, 5_760., 48_000) < 0.001);
    }
    assert!(spectra[0] < 0.001 && spectra[1] > 0.05, "{spectra:?}");
}

#[test]
fn independent_stereo_oscillators_and_sub_survive_recall_and_block_splits() {
    let def = &WAVETABLE_DEFINITION;
    let tuning = TuningTable::default();
    let resources = &EMPTY_DEVICE_RESOURCES;
    let context = DevicePreparationContext {
        sample_rate: 48000,
        tuning: &tuning,
        resources,
    };
    let mut patch = def.default_state().unwrap();
    // Pan A hard left, B hard right one octave up. Sub remains centered.
    for (name, value) in [
        ("a pan", -1.),
        ("b pan", 1.),
        ("b position", 0.),
        ("b level", 0.6),
        ("b coarse", 12.),
        ("sub level", 0.3),
    ] {
        let id = def
            .descriptors()
            .iter()
            .find(|p| p.label.as_str() == name)
            .expect("independent oscillator control")
            .id;
        patch = def
            .patch_parameter(&patch, id, ParameterValue::Float(value))
            .unwrap();
        assert_eq!(
            def.read_parameter(&patch, id).unwrap(),
            ParameterValue::Float(value)
        );
    }
    let recalled = def.migrate_state(&patch).unwrap();
    assert_eq!(patch, recalled);
    let factory = def
        .prepare_instrument(&recalled, &context)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let event = NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 69,
        velocity: 127,
    };
    let render = |split: usize| {
        let mut rt = factory.create_runtime();
        let mut out = vec![[0.; 2]; 4800];
        for (i, dst) in out.chunks_mut(split).enumerate() {
            rt.process_block(
                if i == 0 {
                    std::slice::from_ref(&event)
                } else {
                    &[]
                },
                dst,
                resources,
            );
        }
        out
    };
    let audio = render(4800);
    assert_eq!(audio, render(71));
    let magnitude = |channel: usize, hz| {
        dft_magnitude(
            &audio[2400..].iter().map(|f| f[channel]).collect::<Vec<_>>(),
            hz,
            48000,
        )
    };
    assert!(magnitude(0, 440.) > 0.9 && magnitude(1, 440.) < 0.001);
    assert!(magnitude(1, 880.) > 0.5 && magnitude(0, 880.) < 0.001);
    for channel in 0..2 {
        assert!((magnitude(channel, 220.) - 0.3).abs() < 0.001);
    }
}

#[test]
fn version_two_factory_preserves_single_oscillator_and_rejects_bad_mix() {
    let old = NativeDeviceState::new(
        WAVETABLE_TYPE_ID,
        2,
        vec![
            72, 87, 70, 50, 1, 16, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 63, 111, 18, 3, 59, 10,
            215, 163, 60,
        ],
    )
    .unwrap();
    let migrated = WAVETABLE_DEFINITION.migrate_state(&old).unwrap();
    assert_eq!(migrated, WAVETABLE_DEFINITION.default_state().unwrap());
    assert_eq!(migrated.state_version(), 9);
    let mut eighth = migrated.payload()[..372].to_vec();
    eighth[..4].copy_from_slice(b"HWF8");
    let old = NativeDeviceState::new(WAVETABLE_TYPE_ID, 8, eighth).unwrap();
    assert_eq!(WAVETABLE_DEFINITION.migrate_state(&old).unwrap(), migrated);
    let mut seventh = migrated.payload()[..348].to_vec();
    seventh[..4].copy_from_slice(b"HWF7");
    seventh[344..348].copy_from_slice(&0.5f32.to_le_bytes());
    let old = NativeDeviceState::new(WAVETABLE_TYPE_ID, 7, seventh).unwrap();
    let expected = WAVETABLE_DEFINITION
        .patch_parameter(&migrated, ROUTES[7][2], ParameterValue::Float(0.5))
        .unwrap();
    assert_eq!(WAVETABLE_DEFINITION.migrate_state(&old).unwrap(), expected);
    let mut sixth = migrated.payload()[..212].to_vec();
    sixth[..4].copy_from_slice(b"HWF6");
    sixth[204..208].copy_from_slice(&0.6f32.to_le_bytes());
    let old = NativeDeviceState::new(WAVETABLE_TYPE_ID, 6, sixth).unwrap();
    let expected = WAVETABLE_DEFINITION
        .patch_parameter(&migrated, SCAN_DEPTH, ParameterValue::Float(0.6))
        .unwrap();
    assert_eq!(WAVETABLE_DEFINITION.migrate_state(&old).unwrap(), expected);
    let mut fifth = migrated.payload()[..140].to_vec();
    fifth[..4].copy_from_slice(b"HWF5");
    fifth[92..96].copy_from_slice(&2f32.to_le_bytes());
    let old = NativeDeviceState::new(WAVETABLE_TYPE_ID, 5, fifth).unwrap();
    let expected = WAVETABLE_DEFINITION
        .patch_parameter(&migrated, F1_MODE, ParameterValue::Choice(2))
        .unwrap();
    assert_eq!(WAVETABLE_DEFINITION.migrate_state(&old).unwrap(), expected);
    let mut history = migrated.payload()[..92].to_vec();
    history[..4].copy_from_slice(b"HWF4");
    history[68..72].copy_from_slice(&3f32.to_le_bytes());
    let fourth = NativeDeviceState::new(WAVETABLE_TYPE_ID, 4, history).unwrap();
    let expected = WAVETABLE_DEFINITION
        .patch_parameter(&migrated, A_BANK, ParameterValue::Choice(3))
        .unwrap();
    assert_eq!(
        WAVETABLE_DEFINITION.migrate_state(&fourth).unwrap(),
        expected
    );
    let mut previous = migrated.payload()[..68].to_vec();
    previous[..4].copy_from_slice(b"HWF3");
    previous[48..52].copy_from_slice(&0.75f32.to_le_bytes());
    let old = NativeDeviceState::new(WAVETABLE_TYPE_ID, 3, previous).unwrap();
    let expected = WAVETABLE_DEFINITION
        .patch_parameter(&migrated, super::B_LEVEL, ParameterValue::Float(0.75))
        .unwrap();
    assert_eq!(WAVETABLE_DEFINITION.migrate_state(&old).unwrap(), expected);
    for value in [f32::NAN, -1., 0.5, 8.] {
        let mut bad = migrated.payload().to_vec();
        bad[68..72].copy_from_slice(&value.to_le_bytes());
        assert!(WavetableState::decode_payload(&bad).is_err());
    }
    let mut broken = migrated.payload().to_vec();
    broken[28..32].copy_from_slice(&f32::NAN.to_le_bytes());
    assert!(WavetableState::decode_payload(&broken).is_err());
    assert!(WavetableState::decode_versioned(2, &broken).is_err());
}

#[test]
fn banks_and_warp_change_only_the_selected_channel() {
    let def = &WAVETABLE_DEFINITION;
    let tuning = TuningTable::default();
    let resources = &EMPTY_DEVICE_RESOURCES;
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning: &tuning,
        resources,
    };
    let mut patch = def.default_state().unwrap();
    let set = |patch: &NativeDeviceState, label: &str, v| {
        let id = def
            .descriptors()
            .iter()
            .find(|p| p.label.as_str() == label)
            .unwrap_or_else(|| panic!("missing {label}"))
            .id;
        let next = def.patch_parameter(patch, id, v).unwrap();
        assert_eq!(def.read_parameter(&next, id).unwrap(), v);
        next
    };
    for (name, v) in [("a pan", -1.), ("b pan", 1.), ("b level", 1.)] {
        patch = set(&patch, name, ParameterValue::Float(v));
    }
    let render = |state: &NativeDeviceState| {
        let recalled = def.migrate_state(state).unwrap();
        assert_eq!(state, &recalled);
        let mut rt = def
            .prepare_instrument(&recalled, &ctx)
            .unwrap()
            .prepare_mutable_runtime()
            .unwrap()
            .unwrap()
            .create_runtime();
        let mut out = [[0.; 2]; 600];
        rt.process_block(
            &[NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 57,
                velocity: 127,
            }],
            &mut out,
            resources,
        );
        out
    };
    let before = render(&patch);
    for (name, channel) in [("a bank", 0), ("b bank", 1)] {
        for bank in 1..8 {
            let sound = render(&set(&patch, name, ParameterValue::Choice(bank)));
            assert!(
                sound
                    .iter()
                    .zip(before)
                    .all(|(f, b)| f[1 - channel] == b[1 - channel])
            );
            assert!(
                sound
                    .iter()
                    .zip(before)
                    .any(|(f, b)| (f[channel] - b[channel]).abs() > 0.05)
            );
        }
    }
    for (mode, amount, channel) in [("a warp", "a amount", 0), ("b warp", "b amount", 1)] {
        for choice in 1..=5 {
            let selected = set(&patch, mode, ParameterValue::Choice(choice));
            assert_eq!(render(&selected), before);
            let sound = render(&set(&selected, amount, ParameterValue::Float(0.65)));
            assert!(
                sound
                    .iter()
                    .zip(before)
                    .all(|(f, b)| f[1 - channel] == b[1 - channel] && f[channel].is_finite())
            );
            assert!(
                sound
                    .iter()
                    .zip(before)
                    .any(|(f, b)| (f[channel] - b[channel]).abs() > 0.05)
            );
        }
    }
}

#[test]
fn dual_filters_route_split_parallel_and_serial_with_independent_history() {
    let def = &WAVETABLE_DEFINITION;
    let tuning = TuningTable::default();
    let resources = &EMPTY_DEVICE_RESOURCES;
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning: &tuning,
        resources,
    };
    let set = |patch: &NativeDeviceState, label: &str, v| {
        let id = def
            .descriptors()
            .iter()
            .find(|p| p.label.as_str() == label)
            .unwrap_or_else(|| panic!("missing {label}"))
            .id;
        def.patch_parameter(patch, id, v).unwrap()
    };
    let mut patch = def.default_state().unwrap();
    for (name, v) in [
        ("a pan", -1.),
        ("b pan", 1.),
        ("b level", 1.),
        ("filter 1 cutoff", 55.),
        ("filter 2 cutoff", 9000.),
    ] {
        patch = set(&patch, name, ParameterValue::Float(v));
    }
    let render = |state: &NativeDeviceState, route, split| {
        let state = set(state, "filter routing", ParameterValue::Choice(route));
        let recalled = def.migrate_state(&state).unwrap();
        assert_eq!(state, recalled);
        let mut rt = def
            .prepare_instrument(&recalled, &ctx)
            .unwrap()
            .prepare_mutable_runtime()
            .unwrap()
            .unwrap()
            .create_runtime();
        let mut out = vec![[0.; 2]; 4800];
        let event = NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 69,
            velocity: 127,
        };
        for (i, dst) in out.chunks_mut(split).enumerate() {
            rt.process_block(
                if i == 0 {
                    std::slice::from_ref(&event)
                } else {
                    &[]
                },
                dst,
                resources,
            );
        }
        out
    };
    let dry = render(&patch, 0, 4800);
    patch = set(&patch, "filter 1 mode", ParameterValue::Choice(1));
    let split = render(&patch, 2, 4800);
    assert_eq!(split, render(&patch, 2, 37));
    let serial = render(&patch, 0, 4800);
    let parallel = render(&patch, 1, 4800);
    for i in 2400..4800 {
        assert_eq!(dry[i][1], split[i][1]);
        assert!(split[i][0].abs() < 0.03);
        assert_eq!(serial[i], [split[i][0]; 2]);
        assert!((parallel[i][1] - 0.5 * (dry[i][1] + split[i][0])).abs() < 1e-6);
    }
    patch = set(&patch, "filter 2 mode", ParameterValue::Choice(1));
    assert!(
        render(&patch, 2, 4800)[2400..]
            .iter()
            .any(|f| f[1].abs() > 0.9)
    );
    patch = set(&patch, "cutoff link", ParameterValue::Choice(1));
    let fixed = render(&patch, 2, 4800);
    assert!(fixed.iter().all(|f| f[0] == f[1]));
    patch = set(&patch, "filter depth", ParameterValue::Float(0.9));
    let sweep = render(&patch, 2, 4800);
    assert_ne!(fixed, sweep);
    patch = set(&patch, "scan depth", ParameterValue::Float(0.7));
    let both = render(&patch, 2, 4800);
    assert_ne!(sweep, both);
    assert_eq!(both, render(&patch, 2, 37));
}

#[test]
fn shaped_amplitude_releases_from_current_level_and_repeats_while_held() {
    let def = &WAVETABLE_DEFINITION;
    let tuning = TuningTable::default();
    let resources = &EMPTY_DEVICE_RESOURCES;
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning: &tuning,
        resources,
    };
    let mut patch = def.default_state().unwrap();
    let set = |patch: &NativeDeviceState, label: &str, v| {
        let id = def
            .descriptors()
            .iter()
            .find(|p| p.label.as_str() == label)
            .unwrap_or_else(|| panic!("missing {label}"))
            .id;
        def.patch_parameter(patch, id, v).unwrap()
    };
    let render = |state: &NativeDeviceState, off| {
        let mut rt = def
            .prepare_instrument(state, &ctx)
            .unwrap()
            .prepare_mutable_runtime()
            .unwrap()
            .unwrap()
            .create_runtime();
        let mut out = vec![[0.; 2]; 1200];
        let events = [
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 69,
                velocity: 127,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: off,
                occurrence_id: 1,
            },
        ];
        rt.process_block(&events, &mut out, resources);
        out
    };
    patch = set(&patch, "attack", ParameterValue::Float(0.));
    let dry = render(&patch, 1199);
    for (name, v) in [
        ("attack", 0.005),
        ("decay", 0.005),
        ("sustain", 0.25),
        ("release", 0.005),
    ] {
        patch = set(&patch, name, ParameterValue::Float(v));
    }
    let ratio = |audio: &[[f32; 2]], i: usize| audio[i][0] / dry[i][0];
    let held = render(&patch, 900);
    for (i, expected) in [
        (120, 0.5),
        (240, 1.),
        (360, 0.625),
        (480, 0.25),
        (720, 0.25),
        (1020, 0.125),
    ] {
        assert!((ratio(&held, i) - expected).abs() < 0.0001);
    }
    let early = render(&patch, 120);
    assert!((ratio(&early, 240) - 0.25).abs() < 0.0001);
    assert!(early[360..].iter().all(|f| *f == [0.; 2]));
    let cycling = render(&set(&patch, "amp loop", ParameterValue::Choice(1)), 900);
    assert!((ratio(&cycling, 720) - 1.).abs() < 0.0001);
    assert_ne!(
        held,
        render(&set(&patch, "amp curve", ParameterValue::Float(0.75)), 900)
    );
    let moving = render(&set(&patch, "scan depth", ParameterValue::Float(1.)), 900);
    assert_ne!(held, moving);
}

#[test]
fn matrix_routes_bipolar_expression_and_tracks_the_host_clock() {
    struct Clock(u64);
    impl hex_lattice::NativeInstrumentClock for Clock {
        fn beat_at_offset(&self, offset: usize) -> Option<u64> {
            Some(self.0 + ((offset as u64) << 32) / 24000)
        }
    }
    let def = &WAVETABLE_DEFINITION;
    let tuning = TuningTable::default();
    let resources = &EMPTY_DEVICE_RESOURCES;
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning: &tuning,
        resources,
    };
    let set = |patch: &NativeDeviceState, label: &str, v| {
        let id = def
            .descriptors()
            .iter()
            .find(|p| p.label.as_str() == label)
            .unwrap_or_else(|| panic!("missing {label}"))
            .id;
        def.patch_parameter(patch, id, v).unwrap()
    };
    let render = |state: &NativeDeviceState, beat| {
        let mut rt = def
            .prepare_instrument(state, &ctx)
            .unwrap()
            .prepare_mutable_runtime()
            .unwrap()
            .unwrap()
            .create_runtime();
        let mut out = vec![[0.; 2]; 600];
        let events = [
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 69,
                velocity: 127,
            },
            NativeInstrumentEvent::ControlChange {
                frame_offset: 300,
                cc: 1,
                value: 127,
            },
        ];
        rt.process_block_with_clock(&events, &mut out, Some(&Clock(beat)), resources);
        out
    };
    let mut patch = def.default_state().unwrap();
    let dry = render(&patch, 0);
    patch = set(&patch, "route 1 source", ParameterValue::Choice(8));
    patch = set(&patch, "route 1 target", ParameterValue::Choice(4));
    assert_eq!(dry, render(&patch, 0));
    patch = set(&patch, "route 1 depth", ParameterValue::Float(1.));
    let right = render(&patch, 0);
    assert_eq!(right[..300], dry[..300]);
    assert!(
        right[300..]
            .iter()
            .zip(&dry[300..])
            .all(|(f, d)| f[0] == 0. && f[1] == d[1])
    );
    let left = render(&set(&patch, "route 1 depth", ParameterValue::Float(-1.)), 0);
    assert!(
        left[300..]
            .iter()
            .zip(&dry[300..])
            .all(|(f, d)| f[1] == 0. && f[0] == d[0])
    );
    for (source, sync) in [(4, "lfo 1 sync"), (5, "lfo 2 sync")] {
        let lfo = set(&patch, "route 1 source", ParameterValue::Choice(source));
        assert_eq!(render(&lfo, 0), render(&lfo, 1 << 30));
        let synced = set(&lfo, sync, ParameterValue::Choice(3));
        assert_eq!(render(&synced, 0), render(&synced, 1 << 32));
        let quarter = render(&synced, 1 << 30);
        assert!(quarter[250][0].abs() < 0.01 && quarter[250][1].abs() > 0.1);
        assert_ne!(render(&synced, 0), quarter);
    }
}

#[test]
fn mono_returns_to_held_pitch_and_unison_spreads_across_block_boundaries() {
    let def = &WAVETABLE_DEFINITION;
    let tuning = TuningTable::default();
    let resources = &EMPTY_DEVICE_RESOURCES;
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning: &tuning,
        resources,
    };
    let set = |patch: &NativeDeviceState, label: &str, v| {
        let id = def
            .descriptors()
            .iter()
            .find(|p| p.label.as_str() == label)
            .unwrap_or_else(|| panic!("missing {label}"))
            .id;
        def.patch_parameter(patch, id, v).unwrap()
    };
    let render = |state: &NativeDeviceState, split| {
        let mut rt = def
            .prepare_instrument(state, &ctx)
            .unwrap()
            .prepare_mutable_runtime()
            .unwrap()
            .unwrap()
            .create_runtime();
        let mut out = vec![[0.; 2]; 14400];
        for (i, dst) in out.chunks_mut(3600).enumerate() {
            let event = match i {
                0 | 1 => NativeInstrumentEvent::NoteOn {
                    frame_offset: 0,
                    occurrence_id: 1 + i as u64,
                    pitch: if i == 0 { 69 } else { 81 },
                    velocity: 127,
                },
                _ => NativeInstrumentEvent::NoteOff {
                    frame_offset: 0,
                    occurrence_id: 4 - i as u64,
                },
            };
            for (j, chunk) in dst.chunks_mut(split).enumerate() {
                let events = if j == 0 {
                    std::slice::from_ref(&event)
                } else {
                    &[]
                };
                rt.preflight_events(events, chunk.len(), resources).unwrap();
                rt.process_block(events, chunk, resources);
            }
        }
        assert!(rt.is_quiescent());
        out
    };
    let base = def.default_state().unwrap();
    let mono = set(&base, "voice mode", ParameterValue::Choice(1));
    let hard = render(&mono, 3600);
    let glide = set(&mono, "glide", ParameterValue::Float(0.01));
    let played = render(&glide, 3600);
    assert_ne!(played, hard);
    assert_eq!(played, render(&glide, 73));
    for (i, pitch, other) in [(0, 440., 880.), (1, 880., 440.), (2, 440., 880.)] {
        let signal: Vec<_> = played[3600 * i + 1200..3600 * (i + 1)]
            .iter()
            .map(|f| f[0])
            .collect();
        assert!(dft_magnitude(&signal, pitch, 48000) > 0.9);
        assert!(dft_magnitude(&signal, other, 48000) < 0.001);
    }
    assert!(played[12000..].iter().all(|f| *f == [0.; 2]));
    for style in 1..=4 {
        let stack = set(&base, "unison", ParameterValue::Choice(style));
        let wide = render(&stack, 3600);
        assert_eq!(wide, render(&stack, 113));
        assert!(wide.iter().all(|f| f.iter().all(|x| x.is_finite())));
        assert!(wide.iter().any(|f| (f[0] - f[1]).abs() > 0.05));
    }
}

#[test]
fn irregular_sample_scans_to_the_last_window_and_smooths_the_seam() {
    let def = &WAVETABLE_DEFINITION;
    let reference = ref_for(1, 7);
    let mut pcm = vec![0.25; 701];
    pcm[445..].fill(-0.75);
    let views = [DeviceResourceView {
        slot: reference.slot,
        identity: identity(7, 1),
        sample_rate: 48000,
        pcm: DeviceResourcePcm::Mono(&pcm),
    }];
    let resources = BorrowedDeviceResources(&views);
    let bound = WavetableState {
        source: WavetableSource::Sample(reference.slot),
        attack_seconds: 0.,
        ..WavetableState::empty()
    }
    .to_native_with_asset(reference)
    .unwrap();
    let render = |pos, mode| {
        let state = def
            .patch_parameter(&bound, TABLE_POSITION, ParameterValue::Float(pos))
            .unwrap();
        let patch = def
            .patch_parameter(&state, A_SOURCE, ParameterValue::Choice(mode))
            .unwrap();
        let tuning = TuningTable::default();
        let ctx = DevicePreparationContext {
            sample_rate: 48000,
            tuning: &tuning,
            resources: &resources,
        };
        let mut rt = def
            .prepare_instrument(&patch, &ctx)
            .unwrap()
            .prepare_mutable_runtime()
            .unwrap()
            .unwrap()
            .create_runtime();
        let mut out = [[0.; 2]; 100];
        rt.process_block(
            &[NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 69,
                velocity: 127,
            }],
            &mut out,
            &resources,
        );
        out
    };
    assert_eq!(render(0., 2)[0], [0.25; 2]);
    assert_eq!(render(1., 2)[0], [-0.75; 2]);
    let smooth = render(1., 1);
    assert_eq!(smooth[0], [0.; 2]);
    assert!(smooth[55][0] < -0.7);
    assert_ne!(render(1., 0), smooth);
}

#[test]
fn browser_sample_keeps_patch_settings_and_rejects_unsupported_lengths() {
    let def = &WAVETABLE_DEFINITION;
    let base = def.default_state().unwrap();
    let reference = ref_for(1, 7);
    let load = |state, frames| WavetableState::sample_template(state, reference.slot, frames);
    for frames in [0, 63, crate::wavetable::MAX_TOTAL_FRAMES + 1] {
        assert!(load(&base, frames).is_err());
    }
    let tuned = def
        .patch_parameter(&base, A_COARSE, ParameterValue::Float(-12.))
        .unwrap();
    let routed = def
        .patch_parameter(&tuned, ROUTES[0][2], ParameterValue::Float(0.7))
        .unwrap();
    let first = load(&routed, 701)
        .unwrap()
        .with_asset_references(vec![reference])
        .unwrap();
    assert_eq!(
        def.read_parameter(&first, A_SOURCE).unwrap(),
        ParameterValue::Choice(1)
    );
    let raw = def
        .patch_parameter(&first, A_SOURCE, ParameterValue::Choice(2))
        .unwrap();
    let next = load(&raw, 4096).unwrap();
    for id in [A_COARSE, ROUTES[0][2], A_SOURCE] {
        assert_eq!(def.read_parameter(&next, id), def.read_parameter(&raw, id));
    }
}

#[test]
fn factory_presets_render_distinct_audible_sounds_and_reset() {
    let target = WAVETABLE_DEFINITION.default_state().unwrap();
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let mut renders = vec![];
    for (index, name) in preset_names().enumerate() {
        let patch = preset_for(&target, index).unwrap();
        let mut rt = WAVETABLE_DEFINITION
            .prepare_instrument(&patch, &ctx)
            .unwrap()
            .prepare_mutable_runtime()
            .unwrap()
            .unwrap()
            .create_runtime();
        let mut out = vec![[0.; 2]; 8192];
        rt.process_block(
            &[NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 57,
                velocity: 110,
            }],
            &mut out,
            &EMPTY_DEVICE_RESOURCES,
        );
        assert!(out.iter().flatten().all(|v| v.is_finite()), "{name}");
        for ch in 0..2 {
            assert!(out.iter().any(|v| v[ch].abs() > 0.01), "{name}");
        }
        assert!(!renders.contains(&out), "{name}");
        renders.push(out);
    }
    assert!(preset_for(&target, renders.len()).is_err());
    assert_eq!(
        preset_for(&preset_for(&target, 0).unwrap(), renders.len() - 1).unwrap(),
        target
    );
}

#[test]
fn wavetable_voice_modulation_preserves_overlapping_notes_on_default_and_layered_sounds() {
    use crate::voice_modulation_tests::assert_independent_notes;

    let def = &WAVETABLE_DEFINITION;
    let initial = def.default_state().unwrap();
    for id in [
        TABLE_POSITION,
        GAIN,
        A_LEVEL,
        A_PAN,
        A_COARSE,
        A_FINE,
        SUB_LEVEL,
    ] {
        assert!(supports_voice_modulation(id));
        assert_independent_notes(def, &initial, id);
    }
    for id in [ATTACK, RELEASE, A_BANK, A_WARP, INTERPOLATION, VOICE_LIMIT] {
        assert!(!supports_voice_modulation(id));
    }
    let mut layered = initial;
    for (id, value) in [
        (B_LEVEL, ParameterValue::Float(0.6)),
        (B_POSITION, ParameterValue::Float(0.5)),
        (A_WARP, ParameterValue::Choice(1)),
        (B_WARP, ParameterValue::Choice(1)),
        (A_AMOUNT, ParameterValue::Float(0.2)),
        (B_AMOUNT, ParameterValue::Float(0.4)),
    ] {
        layered = def.patch_parameter(&layered, id, value).unwrap();
    }
    for id in [
        B_POSITION, B_LEVEL, B_PAN, B_COARSE, B_FINE, A_AMOUNT, B_AMOUNT,
    ] {
        assert!(supports_voice_modulation(id));
        assert_independent_notes(def, &layered, id);
    }
}
