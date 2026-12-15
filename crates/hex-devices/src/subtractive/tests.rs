use super::*;
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeInstrumentRuntimeLimits,
    NativeInstrumentRuntimePair,
};
use std::f64::consts::TAU;

fn limits(sample_rate: u32) -> NativeInstrumentRuntimeLimits {
    NativeInstrumentRuntimeLimits {
        max_pair_bytes: 2 * 1024 * 1024,
        max_events_per_block: EVENTS,
        max_active_occurrences: VOICES,
        max_tail_frames: u64::from(sample_rate) * 600,
    }
}

fn prepare_pair(
    state: &NativeDeviceState,
    sample_rate: u32,
    tuning: &TuningTable,
) -> NativeInstrumentRuntimePair {
    let context = DevicePreparationContext {
        sample_rate,
        tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let prepared = SUBTRACTIVE_DEFINITION
        .prepare_instrument(state, &context)
        .unwrap();
    let factory = prepared
        .prepare_mutable_runtime()
        .unwrap()
        .expect("mutable runtime");
    NativeInstrumentRuntimePair::new(factory.as_ref(), limits(sample_rate)).unwrap()
}

fn run_block(
    pair: &mut NativeInstrumentRuntimePair,
    events: &[NativeInstrumentEvent],
    buf: &mut [StereoFrame],
) -> Result<(), RuntimeError> {
    pair.begin_block();
    let result = pair.process_block(events, buf, &EMPTY_DEVICE_RESOURCES);
    if result.is_ok() {
        pair.commit_block();
    } else {
        pair.rollback_block();
    }
    result
}

fn patch(state: &NativeDeviceState, id: ParameterId, value: ParameterValue) -> NativeDeviceState {
    SUBTRACTIVE_DEFINITION
        .patch_parameter(state, id, value)
        .unwrap()
}

fn dft_magnitude(samples: &[f32], freq_hz: f64, sample_rate: u32) -> f64 {
    let n = samples.len();
    let mut re = 0.0_f64;
    let mut im = 0.0_f64;
    let w = TAU * freq_hz / f64::from(sample_rate);
    for (i, &x) in samples.iter().enumerate() {
        // Hann window for clean side-lobe rejection.
        let win = 0.5 * (1.0 - (TAU * i as f64 / n as f64).cos());
        let v = f64::from(x) * win;
        let angle = w * i as f64;
        re += v * angle.cos();
        im -= v * angle.sin();
    }
    (re * re + im * im).sqrt() * 4.0 / n as f64
}

fn dominant_frequency_hz(samples: &[f32], sample_rate: u32, low_hz: f64, high_hz: f64) -> f64 {
    let mut best_hz = low_hz;
    let mut best_mag = -1.0_f64;
    // Coarse 1 Hz scan, then 0.05 Hz local refinement.
    let mut f = low_hz;
    while f <= high_hz {
        let m = dft_magnitude(samples, f, sample_rate);
        if m > best_mag {
            best_mag = m;
            best_hz = f;
        }
        f += 1.0;
    }
    let refined_lo = (best_hz - 1.5).max(low_hz);
    let refined_hi = (best_hz + 1.5).min(high_hz);
    let mut f = refined_lo;
    while f <= refined_hi {
        let m = dft_magnitude(samples, f, sample_rate);
        if m > best_mag {
            best_mag = m;
            best_hz = f;
        }
        f += 0.05;
    }
    best_hz
}

#[test]
fn state_codec_validates_all_parameters_and_rejects_malformed_inputs() {
    let default = SUBTRACTIVE_DEFINITION.default_state().unwrap();
    assert_eq!(default.payload().len(), PAYLOAD_BYTES);
    assert_eq!(
        SUBTRACTIVE_DEFINITION.migrate_state(&default).unwrap(),
        default
    );
    for descriptor in &PARAMETERS {
        let read = SUBTRACTIVE_DEFINITION
            .read_parameter(&default, descriptor.id)
            .unwrap();
        assert_eq!(read, descriptor.default);
        let round_tripped = SUBTRACTIVE_DEFINITION
            .patch_parameter(&default, descriptor.id, descriptor.default)
            .unwrap();
        assert_eq!(round_tripped, default);
    }

    // Reject unknown parameter, out-of-range float, NaN, invalid choice, wrong version, truncated payload.
    assert_eq!(
        SUBTRACTIVE_DEFINITION.read_parameter(&default, ParameterId::from_static(99)),
        Err(DeviceContractError::UnknownParameter)
    );
    assert_eq!(
        SUBTRACTIVE_DEFINITION.patch_parameter(
            &default,
            parameter::FILTER_CUTOFF,
            ParameterValue::Float(f32::NAN)
        ),
        Err(DeviceContractError::InvalidParameterValue)
    );
    assert_eq!(
        SUBTRACTIVE_DEFINITION.patch_parameter(
            &default,
            parameter::FILTER_RESONANCE,
            ParameterValue::Float(100.0)
        ),
        Err(DeviceContractError::InvalidParameterValue)
    );
    assert_eq!(
        SUBTRACTIVE_DEFINITION.patch_parameter(
            &default,
            parameter::OSC1_WAVE,
            ParameterValue::Choice(4)
        ),
        Err(DeviceContractError::InvalidParameterValue)
    );
    let wrong_version =
        NativeDeviceState::new(SUBTRACTIVE_TYPE_ID, 2, default.payload().to_vec()).unwrap();
    assert_eq!(
        SUBTRACTIVE_DEFINITION.migrate_state(&wrong_version),
        Err(DeviceContractError::UnsupportedStateVersion)
    );
    let truncated =
        NativeDeviceState::new(SUBTRACTIVE_TYPE_ID, 1, vec![0; PAYLOAD_BYTES - 4]).unwrap();
    assert_eq!(
        SUBTRACTIVE_DEFINITION.migrate_state(&truncated),
        Err(DeviceContractError::MalformedState)
    );
    let mut bad_choice = default.payload().to_vec();
    bad_choice[0..4].copy_from_slice(&9_u32.to_le_bytes());
    let bad_state = NativeDeviceState::new(SUBTRACTIVE_TYPE_ID, 1, bad_choice).unwrap();
    assert_eq!(
        SUBTRACTIVE_DEFINITION.migrate_state(&bad_state),
        Err(DeviceContractError::MalformedState)
    );
}

#[test]
fn independent_pitch_and_custom_tuning_oracle() {
    let mut state = SUBTRACTIVE_DEFINITION.default_state().unwrap();
    state = patch(&state, parameter::OSC1_WAVE, ParameterValue::Choice(0)); // sine
    state = patch(&state, parameter::OSC1_LEVEL, ParameterValue::Float(1.0));
    state = patch(&state, parameter::OSC2_LEVEL, ParameterValue::Float(0.0));
    state = patch(
        &state,
        parameter::FILTER_CUTOFF,
        ParameterValue::Float(20_000.0),
    );
    state = patch(
        &state,
        parameter::FILTER_RESONANCE,
        ParameterValue::Float(0.0),
    );
    state = patch(&state, parameter::ATTACK, ParameterValue::Float(0.0));
    state = patch(&state, parameter::SUSTAIN, ParameterValue::Float(1.0));

    let rate = 48_000;
    let tuning = TuningTable::default();
    for (pitch, expected_hz) in [(57_u8, 220.0_f64), (69, 440.0), (81, 880.0)] {
        let mut pair = prepare_pair(&state, rate, &tuning);
        let mut buf = vec![[0.0_f32; 2]; 4096];
        run_block(
            &mut pair,
            &[NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch,
                velocity: 127,
            }],
            &mut buf,
        )
        .unwrap();
        let mono: Vec<f32> = buf[512..].iter().map(|f| f[0]).collect();
        let measured = dominant_frequency_hz(&mono, rate, expected_hz - 15.0, expected_hz + 15.0);
        assert!(
            (measured - expected_hz).abs() < 0.5,
            "pitch {pitch}: expected {expected_hz} Hz, got {measured} Hz"
        );
    }

    // Two-oscillator detune/semitone oracle: Osc1 at A4 (440 Hz), Osc2 at +7 st (659.255 Hz).
    let dual = patch(&state, parameter::OSC2_WAVE, ParameterValue::Choice(0));
    let dual = patch(&dual, parameter::OSC2_SEMITONES, ParameterValue::Float(7.0));
    let dual = patch(&dual, parameter::OSC2_DETUNE, ParameterValue::Float(0.0));
    let dual = patch(&dual, parameter::OSC2_LEVEL, ParameterValue::Float(1.0));
    let mut pair = prepare_pair(&dual, rate, &tuning);
    let mut buf = vec![[0.0_f32; 2]; 4096];
    run_block(
        &mut pair,
        &[NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 69,
            velocity: 127,
        }],
        &mut buf,
    )
    .unwrap();
    let mono: Vec<f32> = buf[512..].iter().map(|f| f[0]).collect();
    assert!(dft_magnitude(&mono, 440.0, rate) > 0.25);
    assert!(dft_magnitude(&mono, 659.255, rate) > 0.25);

    // Non-12-TET custom tuning table oracle: pitch 60 mapped to 337.45 Hz.
    let mut freqs = *tuning.frequencies();
    freqs[60] = 337.45;
    let custom_tuning = TuningTable::new(freqs).unwrap();
    let mut pair = prepare_pair(&state, rate, &custom_tuning);
    let mut buf = vec![[0.0_f32; 2]; 4096];
    run_block(
        &mut pair,
        &[NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 127,
        }],
        &mut buf,
    )
    .unwrap();
    let mono: Vec<f32> = buf[512..].iter().map(|f| f[0]).collect();
    let measured = dominant_frequency_hz(&mono, rate, 320.0, 355.0);
    assert!(
        (measured - 337.45).abs() < 0.5,
        "custom tuning expected 337.45 Hz, got {measured} Hz"
    );
}

#[test]
fn band_limited_spectrum_avoids_aliasing_and_mutes_above_nyquist() {
    let mut state = SUBTRACTIVE_DEFINITION.default_state().unwrap();
    state = patch(&state, parameter::OSC1_WAVE, ParameterValue::Choice(1)); // saw
    state = patch(&state, parameter::OSC1_LEVEL, ParameterValue::Float(1.0));
    state = patch(&state, parameter::OSC2_LEVEL, ParameterValue::Float(0.0));
    state = patch(
        &state,
        parameter::FILTER_CUTOFF,
        ParameterValue::Float(20_000.0),
    );
    state = patch(
        &state,
        parameter::FILTER_RESONANCE,
        ParameterValue::Float(0.0),
    );
    state = patch(&state, parameter::ATTACK, ParameterValue::Float(0.0));
    state = patch(&state, parameter::SUSTAIN, ParameterValue::Float(1.0));

    let rate = 48_000;
    let tuning = TuningTable::default();
    let mut pair = prepare_pair(&state, rate, &tuning);
    let mut buf = vec![[0.0_f32; 2]; 4096];
    // C7 (~2093 Hz): naive sawtooth would produce strong aliased foldback between harmonics.
    run_block(
        &mut pair,
        &[NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 96,
            velocity: 127,
        }],
        &mut buf,
    )
    .unwrap();
    let mono: Vec<f32> = buf[512..].iter().map(|f| f[0]).collect();
    let f0 = tuning.frequencies()[96];
    let fund = dft_magnitude(&mono, f0, rate);
    assert!(fund > 0.1, "fundamental must be present: {fund}");
    // Check midpoint non-harmonic frequencies where foldback aliasing lands.
    for k in 1..8 {
        let non_harmonic = f0 * (k as f64 + 0.5);
        if non_harmonic < 20_000.0 {
            let alias = dft_magnitude(&mono, non_harmonic, rate);
            let ratio_db = 20.0 * (alias.max(1e-9) / fund).log10();
            assert!(
                ratio_db < -55.0,
                "alias at {non_harmonic:.1} Hz too loud: {ratio_db:.1} dB"
            );
        }
    }

    // Extreme +24 st transpose at 8 kHz pushes pitch 108 above Nyquist -> mutes cleanly, finite.
    let extreme = patch(
        &state,
        parameter::OSC1_SEMITONES,
        ParameterValue::Float(24.0),
    );
    let mut pair = prepare_pair(&extreme, 8_000, &tuning);
    let mut buf = vec![[0.0_f32; 2]; 256];
    run_block(
        &mut pair,
        &[NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 96, // 2093 Hz base < 4 kHz Nyquist, but +24 st = 8372 Hz > 4 kHz Nyquist
            velocity: 127,
        }],
        &mut buf,
    )
    .unwrap();
    assert!(buf.iter().flatten().all(|&s| s == 0.0));
}

#[test]
fn lowpass_filter_attenuates_highs_and_stays_stable_across_rates_and_extremes() {
    let mut bright = SUBTRACTIVE_DEFINITION.default_state().unwrap();
    bright = patch(&bright, parameter::OSC1_WAVE, ParameterValue::Choice(1)); // saw
    bright = patch(&bright, parameter::OSC1_LEVEL, ParameterValue::Float(1.0));
    bright = patch(&bright, parameter::OSC2_LEVEL, ParameterValue::Float(0.0));
    bright = patch(
        &bright,
        parameter::FILTER_CUTOFF,
        ParameterValue::Float(18_000.0),
    );
    bright = patch(
        &bright,
        parameter::FILTER_RESONANCE,
        ParameterValue::Float(0.0),
    );
    bright = patch(&bright, parameter::ATTACK, ParameterValue::Float(0.0));
    bright = patch(&bright, parameter::SUSTAIN, ParameterValue::Float(1.0));

    let dark = patch(
        &bright,
        parameter::FILTER_CUTOFF,
        ParameterValue::Float(300.0),
    );
    let rate = 48_000;
    let tuning = TuningTable::default();

    let render = |st: &NativeDeviceState| {
        let mut pair = prepare_pair(st, rate, &tuning);
        let mut buf = vec![[0.0_f32; 2]; 4096];
        run_block(
            &mut pair,
            &[NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 57, // 220 Hz saw
                velocity: 127,
            }],
            &mut buf,
        )
        .unwrap();
        buf[512..].iter().map(|f| f[0]).collect::<Vec<_>>()
    };
    let bright_sig = render(&bright);
    let dark_sig = render(&dark);
    // 8th harmonic at 1760 Hz (> 2.5 octaves above 300 Hz) must be strongly attenuated (> 40 dB for 24 dB/oct).
    let bright_h8 = dft_magnitude(&bright_sig, 1760.0, rate);
    let dark_h8 = dft_magnitude(&dark_sig, 1760.0, rate);
    let atten_db = 20.0 * (dark_h8.max(1e-9) / bright_h8.max(1e-9)).log10();
    assert!(
        atten_db < -40.0,
        "24 dB/oct lowpass must attenuate 1760 Hz by >40 dB at 300 Hz cutoff, got {atten_db:.1} dB"
    );

    // Extreme resonance (95%) and extreme cutoffs (20 Hz, 20 kHz) across 8..=192 kHz remain finite and bounded.
    for sample_rate in [8_000, 44_100, 48_000, 96_000, 192_000] {
        for cutoff in [20.0_f32, 1_000.0, 20_000.0] {
            let st = patch(
                &bright,
                parameter::FILTER_CUTOFF,
                ParameterValue::Float(cutoff),
            );
            let st = patch(
                &st,
                parameter::FILTER_RESONANCE,
                ParameterValue::Float(95.0),
            );
            let mut pair = prepare_pair(&st, sample_rate, &tuning);
            let mut buf = vec![[0.0_f32; 2]; 512];
            run_block(
                &mut pair,
                &[NativeInstrumentEvent::NoteOn {
                    frame_offset: 0,
                    occurrence_id: 1,
                    pitch: 60,
                    velocity: 127,
                }],
                &mut buf,
            )
            .unwrap();
            for &sample in buf.iter().flatten() {
                assert!(
                    sample.is_finite() && sample.abs() < 32.0,
                    "unstable filter at fs={sample_rate} cutoff={cutoff}: {sample}"
                );
            }
        }
    }
}

#[test]
fn same_note_overlap_voice_capacity_envelope_quiescence_and_retarget() {
    let mut state = SUBTRACTIVE_DEFINITION.default_state().unwrap();
    state = patch(&state, parameter::ATTACK, ParameterValue::Float(0.0));
    state = patch(&state, parameter::DECAY, ParameterValue::Float(0.0));
    state = patch(&state, parameter::SUSTAIN, ParameterValue::Float(1.0));
    state = patch(&state, parameter::RELEASE, ParameterValue::Float(0.01)); // 480 frames at 48 kHz

    let rate = 48_000;
    let tuning = TuningTable::default();
    let mut pair = prepare_pair(&state, rate, &tuning);

    // Same-pitch overlap: two concurrent occurrences on pitch 60; releasing #1 leaves #2 sounding.
    let mut buf = vec![[0.0_f32; 2]; 600];
    run_block(
        &mut pair,
        &[
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 10,
                pitch: 60,
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOn {
                frame_offset: 10,
                occurrence_id: 20,
                pitch: 60,
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: 20,
                occurrence_id: 10,
            },
        ],
        &mut buf,
    )
    .unwrap();
    let mut active = [0_u64; 8];
    let count = pair.active_occurrence_ids(&mut active).unwrap();
    assert_eq!(&active[..count], &[20]);
    assert!(!pair.committed_is_quiescent());

    // Releasing #2 retires after exact 480-frame release tail -> quiescent.
    let mut tail = vec![[0.0_f32; 2]; 500];
    run_block(
        &mut pair,
        &[NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 20,
        }],
        &mut tail,
    )
    .unwrap();
    assert!(pair.committed_is_quiescent());
    assert!(tail[480..].iter().flatten().all(|&s| s == 0.0));

    // Voice capacity limit: 64 voices succeed, 65th fails read-only without corrupting the 64 voices.
    let events: Vec<_> = (1..=VOICES as u64)
        .map(|id| NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: id,
            pitch: 60,
            velocity: 80,
        })
        .collect();
    let mut block = vec![[0.0_f32; 2]; 32];
    run_block(&mut pair, &events, &mut block).unwrap();
    let overflow = run_block(
        &mut pair,
        &[NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 999,
            pitch: 60,
            velocity: 80,
        }],
        &mut block,
    );
    assert_eq!(overflow, Err(RuntimeError::EventCapacityExceeded));
    let mut full = [0_u64; VOICES];
    assert_eq!(pair.active_occurrence_ids(&mut full).unwrap(), VOICES);

    // Live retarget to darker cutoff preserves active voices without resetting or dropping notes.
    let darker = patch(
        &state,
        parameter::FILTER_CUTOFF,
        ParameterValue::Float(400.0),
    );
    let context = DevicePreparationContext {
        sample_rate: rate,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let target_factory = SUBTRACTIVE_DEFINITION
        .prepare_instrument(&darker, &context)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let InstrumentHistoryRetargetPreparation::Prepared(proof) =
        target_factory.prepare_history_retarget_target().unwrap()
    else {
        panic!("expected prepared retarget proof");
    };
    let mut next_pair =
        NativeInstrumentRuntimePair::new(target_factory.as_ref(), limits(rate)).unwrap();
    assert!(next_pair.can_retarget_from(&pair, proof.as_ref()));
    next_pair.retarget_from(&pair, proof.as_ref()).unwrap();
    assert_eq!(next_pair.active_occurrence_ids(&mut full).unwrap(), VOICES);
    run_block(&mut next_pair, &[], &mut block).unwrap();
    assert!(block.iter().flatten().any(|&s| s.abs() > 1e-4));

    // Reset clears all active voices immediately.
    next_pair.reset();
    assert!(next_pair.committed_is_quiescent());
}

#[test]
fn span_rendering_release_and_retarget_are_bit_exact_across_block_partitions() {
    let rate = 48_000_u32;
    let tuning = TuningTable::default();
    let mut state = SUBTRACTIVE_DEFINITION.default_state().unwrap();
    state = patch(&state, parameter::ATTACK, ParameterValue::Float(0.002));
    state = patch(&state, parameter::DECAY, ParameterValue::Float(0.005));
    state = patch(&state, parameter::RELEASE, ParameterValue::Float(0.004));

    let events = vec![
        NativeInstrumentEvent::NoteOn {
            frame_offset: 7,
            occurrence_id: 1,
            pitch: 60,
            velocity: 110,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 31,
            occurrence_id: 2,
            pitch: 64,
            velocity: 90,
        },
        NativeInstrumentEvent::PitchBend {
            frame_offset: 70,
            value: -2048,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 100,
            occurrence_id: 1,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 140,
            occurrence_id: 2,
        },
    ];

    let total = 384_usize;
    let mut pair_whole = prepare_pair(&state, rate, &tuning);
    let mut whole = vec![[0.0_f32; 2]; total];
    run_block(&mut pair_whole, &events, &mut whole).unwrap();

    let mut pair_part = prepare_pair(&state, rate, &tuning);
    let mut parted = vec![[0.0_f32; 2]; total];
    let splits = [0_usize, 19, 70, 111, 200, 300, total];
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
                other => other,
            })
            .collect();
        run_block(&mut pair_part, &sub_events, &mut parted[a..b]).unwrap();
    }

    assert_eq!(
        whole, parted,
        "subtractive partitioned render must be bit-exact"
    );
    assert!(pair_whole.committed_is_quiescent());
    assert!(pair_part.committed_is_quiescent());
}

#[test]
fn polyphonic_sustain_and_release_spans_match_scalar_oracle_bit_for_bit() {
    let rate = 48_000_u32;
    let tuning = TuningTable::default();
    let mut settings = SubtractiveSettings::defaults();
    settings.attack_s = 0.0;
    settings.decay_s = 0.0;
    settings.sustain = 0.7;
    settings.release_s = 0.25;
    let state = NativeDeviceState::new(
        SUBTRACTIVE_TYPE_ID,
        SUBTRACTIVE_STATE_VERSION,
        settings.encode(),
    )
    .unwrap();
    let ctx = hex_lattice::DevicePreparationContext {
        sample_rate: rate,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let factory = SUBTRACTIVE_DEFINITION
        .prepare_instrument(&state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();

    // Exercise CAP=2 (1, 3, 4 voices), CAP=8 (5, 16 voices), and CAP=32 (17 voices)
    // including odd tail voices in both steady sustain and active release spans.
    for voice_count in [1_usize, 3, 5, 17] {
        let mut fast = factory.create_runtime();
        let mut scalar = factory.create_runtime();
        let note_ons: Vec<_> = (0..voice_count)
            .map(|i| NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: (i + 1) as u64,
                pitch: 48 + (i as u8 * 2) % 36,
                velocity: 70 + (i as u8 * 3) % 55,
            })
            .collect();
        let unity_gains: Vec<_> = (0..voice_count)
            .map(|i| NativeInstrumentOccurrenceGain::new((i + 1) as u64, 1.0, 1.0, 1, 0).unwrap())
            .collect();
        let block_len = 129_usize;
        let mut fast_sustain = vec![[0.0_f32; 2]; block_len];
        let mut scalar_sustain = vec![[0.0_f32; 2]; block_len];

        fast.preflight_events(&note_ons, block_len, &EMPTY_DEVICE_RESOURCES)
            .unwrap();
        fast.process_block(&note_ons, &mut fast_sustain, &EMPTY_DEVICE_RESOURCES);

        scalar
            .preflight_events(&note_ons, block_len, &EMPTY_DEVICE_RESOURCES)
            .unwrap();
        scalar
            .preflight_occurrence_gains(&note_ons, &unity_gains)
            .unwrap();
        scalar.process_block_with_clock_and_occurrence_gains(
            &note_ons,
            &mut scalar_sustain,
            None,
            &unity_gains,
            &EMPTY_DEVICE_RESOURCES,
        );
        for i in 0..block_len {
            assert_eq!(
                fast_sustain[i][0].to_bits(),
                scalar_sustain[i][0].to_bits(),
                "sustain mismatch voices={voice_count} frame={i}"
            );
        }

        // Now release all voices and verify release-span fast path matches scalar path bit-exact.
        let note_offs: Vec<_> = (0..voice_count)
            .map(|i| NativeInstrumentEvent::NoteOff {
                frame_offset: 0,
                occurrence_id: (i + 1) as u64,
            })
            .collect();
        let mut fast_rel = vec![[0.0_f32; 2]; block_len];
        let mut scalar_rel = vec![[0.0_f32; 2]; block_len];
        fast.preflight_events(&note_offs, block_len, &EMPTY_DEVICE_RESOURCES)
            .unwrap();
        fast.process_block(&note_offs, &mut fast_rel, &EMPTY_DEVICE_RESOURCES);

        scalar
            .preflight_events(&note_offs, block_len, &EMPTY_DEVICE_RESOURCES)
            .unwrap();
        scalar
            .preflight_occurrence_gains(&note_offs, &unity_gains)
            .unwrap();
        scalar.process_block_with_clock_and_occurrence_gains(
            &note_offs,
            &mut scalar_rel,
            None,
            &unity_gains,
            &EMPTY_DEVICE_RESOURCES,
        );
        for i in 0..block_len {
            assert_eq!(
                fast_rel[i][0].to_bits(),
                scalar_rel[i][0].to_bits(),
                "release mismatch voices={voice_count} frame={i}"
            );
        }
        assert!(fast_sustain.iter().flatten().any(|&s| s.abs() > 1e-3));
        assert!(fast_rel.iter().flatten().any(|&s| s.abs() > 1e-3));
    }
}

#[test]
fn subtractive_mixes_additively_into_nonzero_buffer_across_quiescent_and_active_blocks() {
    let state = SUBTRACTIVE_DEFINITION.default_state().unwrap();
    let tuning = TuningTable::default();
    let ctx = hex_lattice::DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let prepared = SUBTRACTIVE_DEFINITION
        .prepare_instrument(&state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let mut rt = prepared.create_runtime();
    let seed = [0.35_f32, -0.25_f32];
    let mut quiescent_buf = [seed; 16];
    rt.process_block(&[], &mut quiescent_buf, &EMPTY_DEVICE_RESOURCES);
    assert_eq!(quiescent_buf, [seed; 16]);

    let note_on = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 100,
    }];
    let mut solo = [[0.0_f32; 2]; 32];
    let mut solo_rt = prepared.create_runtime();
    solo_rt.process_block(&note_on, &mut solo, &EMPTY_DEVICE_RESOURCES);

    let mut mixed = [seed; 32];
    rt.process_block(&note_on, &mut mixed, &EMPTY_DEVICE_RESOURCES);
    for i in 0..32 {
        assert!((mixed[i][0] - (seed[0] + solo[i][0])).abs() < 1e-6);
        assert!((mixed[i][1] - (seed[1] + solo[i][1])).abs() < 1e-6);
    }
}

#[test]
fn retarget_preserves_latched_release_start_amp_when_envelope_changes_mid_release() {
    let rate = 48_000_u32;
    let tuning = TuningTable::default();
    let mut initial = SUBTRACTIVE_DEFINITION.default_state().unwrap();
    initial = patch(&initial, parameter::ATTACK, ParameterValue::Float(0.0));
    initial = patch(&initial, parameter::DECAY, ParameterValue::Float(0.0));
    initial = patch(&initial, parameter::SUSTAIN, ParameterValue::Float(1.0));
    initial = patch(&initial, parameter::RELEASE, ParameterValue::Float(0.02));

    let mut oracle = prepare_pair(&initial, rate, &tuning);
    let mut active = prepare_pair(&initial, rate, &tuning);

    // Hold for 64 frames, then release at frame 64 and render 128 frames into release.
    let note_on = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 100,
    }];
    let note_off = [NativeInstrumentEvent::NoteOff {
        frame_offset: 0,
        occurrence_id: 1,
    }];
    let mut scratch = vec![[0.0_f32; 2]; 64];
    run_block(&mut oracle, &note_on, &mut scratch).unwrap();
    run_block(&mut active, &note_on, &mut scratch).unwrap();
    let mut pre_retarget = vec![[0.0_f32; 2]; 128];
    run_block(&mut oracle, &note_off, &mut pre_retarget).unwrap();
    run_block(&mut active, &note_off, &mut pre_retarget).unwrap();

    // Retarget mid-release to sustain = 0.0 (same release time). An already-releasing
    // voice must keep its latched release_start_amp instead of collapsing to 0.0.
    let zero_sustain = patch(&initial, parameter::SUSTAIN, ParameterValue::Float(0.0));
    let ctx = DevicePreparationContext {
        sample_rate: rate,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let target_factory = SUBTRACTIVE_DEFINITION
        .prepare_instrument(&zero_sustain, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let InstrumentHistoryRetargetPreparation::Prepared(proof) =
        target_factory.prepare_history_retarget_target().unwrap()
    else {
        panic!("expected prepared retarget proof");
    };
    let mut retargeted =
        NativeInstrumentRuntimePair::new(target_factory.as_ref(), limits(rate)).unwrap();
    assert!(retargeted.can_retarget_from(&active, proof.as_ref()));
    retargeted.retarget_from(&active, proof.as_ref()).unwrap();

    let mut expected_tail = vec![[0.0_f32; 2]; 256];
    let mut actual_tail = vec![[0.0_f32; 2]; 256];
    run_block(&mut oracle, &[], &mut expected_tail).unwrap();
    run_block(&mut retargeted, &[], &mut actual_tail).unwrap();
    assert!(expected_tail.iter().flatten().any(|&s| s.abs() > 1e-3));
    assert_eq!(
        actual_tail, expected_tail,
        "already-releasing voice must keep its latched release_start_amp across ADSR retarget"
    );
}

#[test]
fn direct_preflight_rejects_invalid_expression_payloads() {
    let state = SUBTRACTIVE_DEFINITION.default_state().unwrap();
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let factory = SUBTRACTIVE_DEFINITION
        .prepare_instrument(&state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let rt = factory.create_runtime();
    for ev in [
        NativeInstrumentEvent::Expression {
            frame_offset: 0,
            expression: hex_lattice::NativeInstrumentExpression::PitchBend(-9_000),
        },
        NativeInstrumentEvent::Expression {
            frame_offset: 0,
            expression: hex_lattice::NativeInstrumentExpression::ModWheel(128),
        },
    ] {
        assert_eq!(
            rt.preflight_events(&[ev], 16, &EMPTY_DEVICE_RESOURCES),
            Err(hex_lattice::NativeInstrumentRuntimeError::InvalidEventBatch),
            "Subtractive preflight must reject invalid expression {ev:?}"
        );
    }
}

#[test]
fn subtractive_process_block_terminates_on_unsorted_events() {
    let state = SUBTRACTIVE_DEFINITION.default_state().unwrap();
    let tuning = TuningTable::default();
    let ctx = hex_lattice::DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let mut rt = SUBTRACTIVE_DEFINITION
        .prepare_instrument(&state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime();
    let unsorted = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 8,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 2,
            occurrence_id: 2,
            pitch: 64,
            velocity: 100,
        },
    ];
    let mut frames = [[0.0_f32; 2]; 16];
    rt.process_block(&unsorted, &mut frames, &EMPTY_DEVICE_RESOURCES);
    assert!(frames.iter().flatten().all(|s| s.is_finite()));
}

#[test]
fn subtractive_automates_wave_cutoff_level_and_sustain_and_copies_targets() {
    struct MultiAuto {
        ids: Vec<ParameterId>,
        values: Vec<(ParameterId, ParameterValue)>,
    }
    impl hex_lattice::NativeParameterAutomation for MultiAuto {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.ids
        }
        fn value_at(&self, parameter: ParameterId, _offset: usize) -> Option<ParameterValue> {
            self.values
                .iter()
                .find(|(id, _)| *id == parameter)
                .map(|(_, val)| *val)
        }
    }

    let state = SUBTRACTIVE_DEFINITION.default_state().unwrap();
    for desc in PARAMETERS {
        let sem = SUBTRACTIVE_DEFINITION
            .parameter_semantics_for_state(&state, desc.id)
            .unwrap()
            .expect("subtractive semantics");
        assert_eq!(
            sem.automation,
            hex_lattice_contract::ParameterAutomation::DeviceArrangementEnvelope
        );
        assert_eq!(
            sem.modulation,
            hex_lattice_contract::ParameterModulation::SampleRate
        );
    }

    let tuning = TuningTable::default();
    let mut pair_a = prepare_pair(&state, 48_000, &tuning);
    let mut pair_b = prepare_pair(&state, 48_000, &tuning);
    let events = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 127,
    }];
    let ids = vec![
        parameter::OSC1_WAVE,
        parameter::OSC1_LEVEL,
        parameter::FILTER_CUTOFF,
        parameter::SUSTAIN,
    ];
    let bright = MultiAuto {
        ids: ids.clone(),
        values: vec![
            (parameter::OSC1_WAVE, ParameterValue::Choice(1)),
            (parameter::OSC1_LEVEL, ParameterValue::Float(1.0)),
            (parameter::FILTER_CUTOFF, ParameterValue::Float(16_000.0)),
            (parameter::SUSTAIN, ParameterValue::Float(1.0)),
        ],
    };
    let dark = MultiAuto {
        ids: ids.clone(),
        values: vec![
            (parameter::OSC1_WAVE, ParameterValue::Choice(0)),
            (parameter::OSC1_LEVEL, ParameterValue::Float(0.25)),
            (parameter::FILTER_CUTOFF, ParameterValue::Float(120.0)),
            (parameter::SUSTAIN, ParameterValue::Float(0.2)),
        ],
    };
    let mut out_a = [[0.0_f32; 2]; 256];
    let mut out_b = [[0.0_f32; 2]; 256];
    pair_a.begin_block();
    pair_a
        .process_block_with_clock_and_automation(
            &events,
            &mut out_a,
            None,
            &[],
            &bright,
            &EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    pair_a.commit_block();
    pair_b.begin_block();
    pair_b
        .process_block_with_clock_and_automation(
            &events,
            &mut out_b,
            None,
            &[],
            &dark,
            &EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    pair_b.commit_block();
    assert_ne!(out_a, out_b);
    let all_ids = PARAMETERS.map(|d| d.id);
    let mut copied = [None; FIELD_COUNT];
    pair_b
        .copy_committed_parameter_targets(&all_ids, &mut copied)
        .unwrap();
    assert_eq!(copied[0], Some(ParameterValue::Choice(0)));
    assert_eq!(copied[8], Some(ParameterValue::Float(120.0)));
}

#[test]
fn subtractive_per_note_mpe_timbre_and_pressure_modulate_targeted_voice_only() {
    use std::num::NonZeroU64;

    let rate = 48_000_u32;
    let tuning = TuningTable::default();
    let mut state = SUBTRACTIVE_DEFINITION.default_state().unwrap();
    state = patch(&state, parameter::OSC1_WAVE, ParameterValue::Choice(1));
    state = patch(
        &state,
        parameter::FILTER_CUTOFF,
        ParameterValue::Float(400.0),
    );
    state = patch(&state, parameter::ATTACK, ParameterValue::Float(0.0));
    state = patch(&state, parameter::SUSTAIN, ParameterValue::Float(1.0));

    let ctx = DevicePreparationContext {
        sample_rate: rate,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let factory = SUBTRACTIVE_DEFINITION
        .prepare_instrument(&state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    assert!(factory.supports_note_pressure());
    assert!(factory.create_runtime().supports_note_pressure());

    let note_on = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 100,
    }];
    let mut base = [[0.0_f32; 2]; 256];
    let mut with_timbre = [[0.0_f32; 2]; 256];
    let mut with_pressure = [[0.0_f32; 2]; 256];
    let mut other_occ = [[0.0_f32; 2]; 256];

    let mut rt_base = prepare_pair(&state, rate, &tuning);
    run_block(&mut rt_base, &note_on, &mut base).unwrap();

    let mut rt_timbre = prepare_pair(&state, rate, &tuning);
    run_block(
        &mut rt_timbre,
        &[
            note_on[0],
            NativeInstrumentEvent::NoteTimbre {
                frame_offset: 0,
                occurrence_id: NonZeroU64::new(1).unwrap(),
                value: 127,
            },
        ],
        &mut with_timbre,
    )
    .unwrap();

    let mut rt_pressure = prepare_pair(&state, rate, &tuning);
    run_block(
        &mut rt_pressure,
        &[
            note_on[0],
            NativeInstrumentEvent::NotePressure {
                frame_offset: 0,
                occurrence_id: NonZeroU64::new(1).unwrap(),
                value: 127,
            },
        ],
        &mut with_pressure,
    )
    .unwrap();

    let mut rt_other = prepare_pair(&state, rate, &tuning);
    run_block(
        &mut rt_other,
        &[
            note_on[0],
            NativeInstrumentEvent::NoteTimbre {
                frame_offset: 0,
                occurrence_id: NonZeroU64::new(99).unwrap(),
                value: 127,
            },
            NativeInstrumentEvent::NotePressure {
                frame_offset: 0,
                occurrence_id: NonZeroU64::new(99).unwrap(),
                value: 127,
            },
        ],
        &mut other_occ,
    )
    .unwrap();

    let rms = |buf: &[[f32; 2]]| -> f64 {
        (buf.iter().map(|f| f64::from(f[0]).powi(2)).sum::<f64>() / buf.len() as f64).sqrt()
    };
    assert_eq!(
        base, other_occ,
        "expression for another occurrence must not alter voice 1"
    );
    assert_ne!(
        base, with_timbre,
        "NoteTimbre must audibly modulate filter cutoff"
    );
    assert!(
        rms(&with_pressure) > rms(&base) * 1.45,
        "NotePressure=127 should boost voice amplitude by ~1.5x (base={}, press={})",
        rms(&base),
        rms(&with_pressure)
    );

    // Out-of-range payload is rejected cleanly.
    let mut rt_bad = prepare_pair(&state, rate, &tuning);
    let mut scratch = [[0.0_f32; 2]; 16];
    assert_eq!(
        run_block(
            &mut rt_bad,
            &[NativeInstrumentEvent::NotePressure {
                frame_offset: 0,
                occurrence_id: NonZeroU64::new(1).unwrap(),
                value: 128,
            }],
            &mut scratch,
        ),
        Err(hex_lattice::NativeInstrumentRuntimeError::InvalidEventBatch)
    );
}
