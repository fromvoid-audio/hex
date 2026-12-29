use super::*;

fn impulse(parameters: Settings, rate: u32, length: usize) -> Vec<[f32; 2]> {
    let mut body = Resonator::new(rate);
    (0..length)
        .map(|i| body.tick(if i == 0 { [0.8; 2] } else { [0.; 2] }, parameters, 2.0))
        .collect()
}

fn energy(samples: &[[f32; 2]]) -> f64 {
    samples
        .iter()
        .flatten()
        .map(|&x| f64::from(x).powi(2))
        .sum()
}

#[test]
fn seven_bodies_ring_at_their_fundamental_and_decay() {
    for rate in [8_000, 44_100, 96_000] {
        let mut responses = Vec::new();
        for body in 0..7 {
            let parameters = Settings {
                body,
                frequency: 220.,
                decay: 0.3,
                mix: 1.,
                ..Settings::default()
            };
            let signal = impulse(parameters, rate, rate as usize / 4);
            let section = signal.len() / 5;
            let peak = |hz: f64| {
                let mut bins = [0.; 2];
                for (i, sample) in signal.iter().enumerate() {
                    let (a, b) = (std::f64::consts::TAU * hz * i as f64 / rate as f64).sin_cos();
                    bins[0] += a * f64::from(sample[0]);
                    bins[1] += b * f64::from(sample[0]);
                }
                f64::hypot(bins[0], bins[1])
            };
            assert!(
                peak(220.) > 0.01 && peak(220.) > 4. * peak(195.),
                "missing tuned mode for {body} at {rate}"
            );
            assert!(
                energy(&signal[section * 4..]) < 0.005 * energy(&signal[..section]),
                "decay {body}"
            );
            assert!(!responses.contains(&signal), "identical body {body}");
            responses.push(signal);
        }
    }
}
#[test]
fn sympathetic_body_and_tone_controls_change_the_ringing_signal() {
    let p = Settings {
        body: 2,
        frequency: 120.,
        mix: 1.,
        ..Settings::default()
    };
    let original = impulse(p, 48000, 4096);
    let coupled = impulse(Settings { coupling: 0.6, ..p }, 48000, 4096);
    assert_ne!(original, coupled);
    assert_ne!(
        coupled,
        impulse(
            Settings {
                coupling: 0.6,
                interval: 7.,
                ..p
            },
            48000,
            4096
        )
    );
    for setting in [
        Settings { quality: 0, ..p },
        Settings { quality: 2, ..p },
        Settings { material: 1., ..p },
        Settings { strike: 0.8, ..p },
        Settings { pickup: 0.2, ..p },
        Settings { geometry: 0.1, ..p },
        Settings {
            brightness: 0.,
            ..p
        },
        Settings {
            dispersion: -0.6,
            ..p
        },
        Settings {
            filter: true,
            cutoff: 120.,
            bandwidth: 0.1,
            ..p
        },
        Settings { bleed: 0.3, ..p },
        Settings { gain: -6., ..p },
        Settings { detune: 25., ..p },
    ] {
        let signal = impulse(setting, 48000, 4096);
        assert!(energy(&signal) > 0.);
        assert_ne!(signal, original, "{setting:?}");
    }
    assert!(
        impulse(Settings { width: 0., ..p }, 48000, 1024)
            .iter()
            .all(|f| f[0] == f[1])
    );
}

#[test]
fn sync_follows_quarter_notes_and_stereo_motion_is_repeatable() {
    for shape in 0..7 {
        let p = Settings {
            lfo_sync: true,
            lfo_depth: 3.,
            lfo_shape: shape,
            phase: 110.,
            offset: 80.,
            division: 0,
            mix: 1.,
            ..Settings::default()
        };
        let mut a = Resonator::new(48000);
        let mut b = a;
        let mut c = a;
        let mut changes = 0;
        for i in 0..10000 {
            let frame = if i % 101 == 0 { [0.25; 2] } else { [0.; 2] };
            let x = a.tick(frame, p, 2.);
            assert_eq!(x, b.tick(frame, p, 2.));
            if x != c.tick(frame, p, 1.) {
                changes += 1;
            }
        }
        assert!(changes > 2000, "sync shape {shape}");
    }
    let p = Settings {
        lfo_depth: 3.,
        ..Settings::default()
    };
    assert_ne!(
        impulse(p, 48000, 2000),
        impulse(Settings { spin: 0.5, ..p }, 48000, 2000)
    );
}

#[test]
fn dry_stops_excitation_without_cutting_the_tail_and_silence_retires_it() {
    let mut a = Resonator::new(8000);
    let dry = Settings {
        mix: 0.,
        ..Settings::default()
    };
    let wet = Settings {
        mix: 1.,
        decay: 10.,
        coupling: 0.5,
        ..dry
    };
    assert_eq!(a.tick([0.75, -1.], dry, 2.), [0.75, -1.]);
    assert_eq!(a.tick([0.; 2], wet, 2.), [0.; 2]);
    a.tick([1.; 2], wet, 2.);
    let mut b = a;
    for _ in 0..256 {
        let response = a.tick([0.25; 2], dry, 2.);
        let tail = b.tick([0.; 2], dry, 2.);
        assert_ne!(tail, [0.; 2]);
        assert!((response[0] - 0.25 - tail[0]).abs() < 1e-6);
    }
    for _ in 0..8000 * TAIL_SECONDS {
        a.tick([0.; 2], wet, 2.);
    }
    assert_eq!(a.tick([0.; 2], wet, 2.), [0.; 2]);
}

#[test]
fn unstable_input_is_contained_and_limiter_recovers() {
    for rate in [8000, 44100, 192000] {
        let mut instance = Resonator::new(rate);
        assert_eq!(
            instance.tick([f32::NAN, f32::INFINITY], Settings::default(), 2.),
            [0.; 2]
        );
        let p = Settings {
            gain: 24.,
            quality: 2,
            width: 2.,
            decay: 10.,
            filter: true,
            cutoff: 20000.,
            bandwidth: 0.05,
            coupling: 1.,
            mix: 1.,
            bleed: 1.,
            ..Settings::default()
        };
        for i in 0..8192 {
            let output = instance.tick([10., -5.], Settings { body: i % 7, ..p }, 2.);
            assert!(output.iter().all(|value| value.abs() <= 1.));
        }
        assert!(instance.limiting());
        for _ in 0..rate / 3 {
            instance.tick([0.; 2], Settings { decay: 0.02, ..p }, 2.);
        }
        assert!(!instance.limiting());
    }
}

#[test]
fn note_priority_keeps_overlapping_occurrences_and_damping_waits_for_the_last_release() {
    use hex_lattice::NativeInstrumentEvent::*;
    let p = Settings {
        tracking: 1,
        damping: 1.,
        transpose: 12.,
        bend_range: 12.,
        ..Settings::default()
    };
    let low = Settings { tracking: 2, ..p };
    let mut a = Resonator::new(44100);
    let on = |occurrence_id, pitch| NoteOn {
        frame_offset: 0,
        occurrence_id,
        pitch,
        velocity: 100,
    };
    let off = |occurrence_id| NoteOff {
        frame_offset: 0,
        occurrence_id,
    };
    a.event(on(1, 57), &p);
    a.event(on(2, 69), &p);
    a.event(on(3, 69), &p);
    assert_eq!(a.keys.tuning(&p), 880.);
    assert_eq!(a.keys.tuning(&low), 440.);
    a.event(
        PitchBend {
            frame_offset: 0,
            value: -8192,
        },
        &p,
    );
    assert_eq!(a.keys.tuning(&p), 440.);
    a.tick([0.7; 2], p, 2.);
    a.event(off(3), &p);
    assert_eq!(a.keys.tuning(&p), 440.);
    a.event(off(2), &p);
    assert_eq!(a.keys.tuning(&p), 220.);
    assert_ne!(a.tick([0.; 2], p, 2.), [0.; 2]);
    a.event(off(1), &p);
    assert_eq!(a.tick([0.; 2], p, 2.), [0.; 2]);
}

use hex_lattice::{DevicePreparationContext, EMPTY_DEVICE_RESOURCES, TuningTable};
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState, ParameterId, ParameterValue};

fn definition() -> &'static dyn hex_lattice::NativeDeviceDefinition {
    crate::native_registry()
        .unwrap()
        .definition(DeviceTypeId::from_static("hex.alloy"))
        .expect("Alloy in the native effect picker")
}

#[test]
fn registered_effect_accepts_track_notes() {
    assert_eq!(
        definition().ports(),
        hex_lattice_contract::MIDI_CONTROLLED_STEREO_EFFECT_PORTS
    );
}

#[test]
fn bypass_advances_the_same_resonance_and_handoff_keeps_it_while_gain_changes() {
    use hex_lattice::PreparedNativeProcessor;
    let def = definition();
    let state = def.default_state().unwrap();
    let mut wet = AlloyDefinition::prepare_owned(&state, 48000, &[])
        .unwrap()
        .create_runtime();
    let mut bypassed = AlloyDefinition::prepare_owned(&state, 48000, &[])
        .unwrap()
        .create_runtime();
    let dry = [[1., -0.8]; 257];
    let mut signal = dry;
    let mut untouched = dry;
    wet.process_block(&mut signal, &EMPTY_DEVICE_RESOURCES);
    bypassed.process_bypassed_block(&mut untouched, &EMPTY_DEVICE_RESOURCES);
    assert_eq!(untouched, dry);
    assert_ne!(signal, dry);
    assert_eq!(wet.take_dynamics_meter().unwrap().post_input_peak, 1.);
    assert!(wet.take_dynamics_meter().is_none());
    assert!(bypassed.take_dynamics_meter().is_none());
    let mut a = [[0.; 2]; 256];
    let mut b = a;
    wet.process_block(&mut a, &EMPTY_DEVICE_RESOURCES);
    bypassed.process_block(&mut b, &EMPTY_DEVICE_RESOURCES);
    assert_ne!(a, [[0.; 2]; 256]);
    assert_eq!(a, b);
    let quiet = def
        .patch_parameter(&state, parameter::GAIN, ParameterValue::Float(-12.))
        .unwrap();
    let mut next = AlloyDefinition::prepare_owned(&quiet, 48000, &[])
        .unwrap()
        .create_runtime();
    assert!(next.can_retarget_parameters_from(wet.as_ref()));
    next.copy_history_from(wet.as_ref());
    let mut tail = [[0.; 2]; 1024];
    let mut reference = tail;
    next.process_block(&mut tail, &EMPTY_DEVICE_RESOURCES);
    wet.process_block(&mut reference, &EMPTY_DEVICE_RESOURCES);
    assert!(energy(&tail[..64]) > 0.);
    assert!(energy(&tail[768..]) < 0.1 * energy(&reference[768..]));
    next.reset();
    assert!(next.is_quiescent());
}

#[test]
fn registered_parameters_validate_round_trip_and_support_automation() {
    let def = definition();
    let state = def.default_state().unwrap();
    assert_eq!(state.payload().len(), 33 * 4);
    assert_eq!(def.descriptors().len(), 33);
    assert_eq!(def.migrate_state(&state).unwrap(), state);
    for d in def.descriptors() {
        assert_eq!(def.read_parameter(&state, d.id).unwrap(), d.default);
        assert!(
            def.supports_parameter_automation(&state, d.id).unwrap(),
            "{d:?}"
        );
        let mut bytes = state.payload().to_vec();
        let start = (d.id.value() as usize - 1) * 4;
        bytes[start..start + 4].copy_from_slice(&f32::NAN.to_le_bytes());
        let bad = NativeDeviceState::new(state.type_id(), 1, bytes).unwrap();
        assert!(def.migrate_state(&bad).is_err(), "{d:?}");
    }
    let id = ParameterId::from_static(3);
    let tuned = def
        .patch_parameter(&state, id, ParameterValue::Float(315.))
        .unwrap();
    assert_eq!(
        def.read_parameter(&tuned, id),
        Ok(ParameterValue::Float(315.))
    );
    assert_eq!(def.migrate_state(&tuned).unwrap(), tuned);
    for (v, bytes) in [
        (2, state.payload().to_vec()),
        (1, vec![0; 131]),
        (1, vec![0; 133]),
    ] {
        let bad = NativeDeviceState::new(state.type_id(), v, bytes).unwrap();
        assert!(def.migrate_state(&bad).is_err());
    }
}

#[test]
fn registered_effect_renders_the_same_tail_at_each_block_size() {
    let def = definition();
    let state = def.default_state().unwrap();
    let tuning = TuningTable::default();
    let context = DevicePreparationContext {
        sample_rate: 44100,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let prepared = def.prepare_processor(&state, &context).unwrap().unwrap();
    assert_eq!(prepared.algorithmic_latency_frames(), Some(0));
    let mut rendered = vec![[0.; 2]; 4096];
    rendered[0] = [0.75, -0.5];
    let mut runtime = prepared.create_runtime();
    runtime.process_block(&mut rendered, &EMPTY_DEVICE_RESOURCES);
    assert!(energy(&rendered[16..]) > 0.001);
    for size in [1, 63, 128, 257] {
        runtime.reset();
        let mut split = vec![[0.; 2]; 4096];
        split[0] = [0.75, -0.5];
        for chunk in split.chunks_mut(size) {
            runtime.process_block(chunk, &EMPTY_DEVICE_RESOURCES);
        }
        assert_eq!(rendered, split);
    }
}
