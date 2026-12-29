use super::*;

fn settle(p: Settings, rate: u32, input: StereoFrame, key: Option<StereoFrame>) -> Sample {
    let mut bus = Bus::new(rate, p.oversample);
    let mut sample = Sample::default();
    for _ in 0..rate / 5 {
        sample = bus.tick(input, key, p, 2.);
    }
    sample
}

#[test]
fn stepped_curves_link_the_two_channels_and_cap_reduction() {
    for rate in [8000, 44100, 96000] {
        for (ratio, db) in [(0, 10.), (1, 15.), (2, 18.)] {
            let p = Settings {
                ratio,
                threshold: -20.,
                attack: 1,
                ..Default::default()
            };
            let sample = settle(p, rate, [1., -0.125], None);
            assert!((sample.reduction_db - db).abs() < 0.001, "{sample:?}");
            assert!((sample.output[0] - 10f32.powf(-db / 20.)).abs() < 1e-5);
            assert_eq!(sample.output[1], -0.125 * sample.output[0]);
            let limited = settle(Settings { range: 3., ..p }, rate, [1.; 2], None);
            assert!((limited.reduction_db - 3.).abs() < 0.001);
        }
    }
}

#[test]
fn attack_release_auto_and_sync_have_distinct_time_constants() {
    fn recovery(p: Settings, held: usize, tempo: f64) -> f32 {
        let mut bus = Bus::new(48000, false);
        for _ in 0..held {
            bus.tick([1.; 2], None, p, tempo);
        }
        for _ in 0..4799 {
            bus.tick([0.; 2], None, p, tempo);
        }
        bus.tick([0.; 2], None, p, tempo).reduction_db
    }
    let p = Settings {
        threshold: -20.,
        attack: 0,
        ratio: 1,
        release: 0,
        ..Default::default()
    };
    let mut previous = 0.;
    for release in 0..6 {
        let left = recovery(Settings { release, ..p }, 4800, 2.);
        assert!(left > previous);
        if release == 0 {
            assert!((left - 1.5).abs() < 0.001);
        }
        previous = left;
    }
    let timed = Settings {
        release: SYNC,
        division: 4,
        ..p
    };
    assert!(recovery(timed, 4800, 2.) > recovery(timed, 4800, 4.));
    let automatic = Settings { release: AUTO, ..p };
    assert!(recovery(automatic, 24000, 2.) > recovery(automatic, 480, 2.) * 4.);
    let mut previous = f32::MAX;
    for attack in 0..7 {
        let mut bus = Bus::new(96000, false);
        let sample = bus.tick([1.; 2], None, Settings { attack, ..p }, 2.);
        assert!(sample.reduction_db < previous);
        previous = sample.reduction_db;
    }
    let just_below = db_gain(-22.);
    assert!(demand(Settings { ratio: 0, ..p }, just_below) > 0.);
    assert_eq!(demand(Settings { ratio: 2, ..p }, just_below), 0.);
}

#[test]
fn key_blend_gain_filter_and_listen_are_isolated_from_program() {
    for oversample in [false, true] {
        let p = Settings {
            oversample,
            external: true,
            attack: 0,
            listen: true,
            ..Default::default()
        };
        let program = [0.01, -0.01];
        let key = Some([0.6, 0.3]);
        let heard = settle(p, 48000, program, key);
        assert!((heard.output[0] - 0.6).abs() < 1e-4);
        let half = settle(
            Settings {
                blend: 0.5,
                key_gain: -6.0206,
                ..p
            },
            48000,
            program,
            key,
        );
        assert!((half.output[0] - 0.155).abs() < 1e-4);
        assert!(half.reduction_db < heard.reduction_db);
        assert!(settle(Settings { eq: true, ..p }, 48000, program, key).output[0].abs() < 1e-5);
        let mut bus = Bus::new(48000, oversample);
        for _ in 0..100 {
            bus.tick([0.; 2], key, p, 2.);
        }
        for _ in 0..80 {
            let wet = bus.tick([0.; 2], key, Settings { listen: false, ..p }, 2.);
            assert_eq!(wet.output, [0.; 2]);
            assert!(wet.reduction_db > 0.);
        }
    }
}

#[test]
fn dry_delay_matches_the_wet_peak_and_parallel_mix_preserves_headroom() {
    for rate in [8000, 44100, 96000] {
        for oversample in [false, true] {
            let p = Settings {
                oversample,
                range: 0.,
                ..Default::default()
            };
            let mut wet = Bus::new(rate, oversample);
            let mut dry = wet;
            let latency = if oversample {
                LATENCY_FRAMES as usize
            } else {
                0
            };
            let mut peak = (0., usize::MAX);
            for i in 0..40 {
                let input = if i == 0 { [1., -0.1] } else { [0.; 2] };
                let output = wet.tick(input, None, p, 2.);
                let bypass = dry.tick(
                    input,
                    None,
                    Settings {
                        mix: 0.,
                        makeup: 24.,
                        soft: true,
                        ..p
                    },
                    2.,
                );
                assert_eq!(output.dry, bypass.output);
                assert_eq!(
                    bypass.output,
                    if i == latency { [1., -0.1] } else { [0.; 2] }
                );
                if output.output[0].abs() > peak.0 {
                    peak = (output.output[0].abs(), i);
                }
            }
            assert_eq!(peak.1, latency);
            let blend = settle(
                Settings {
                    makeup: 6.0206,
                    mix: 0.25,
                    ..p
                },
                rate,
                [0.25; 2],
                None,
            );
            assert!((blend.output[0] - 0.3125).abs() < 1e-4);
        }
    }
    let hot = Settings {
        range: 0.,
        makeup: 24.,
        ..Default::default()
    };
    let unbounded = settle(hot, 48000, [1.; 2], None);
    assert!(!unbounded.soft_clipped && unbounded.output[0] > 1.);
    let clipped = settle(Settings { soft: true, ..hot }, 48000, [1., -1.], None);
    assert!(clipped.soft_clipped);
    assert!((f64::from(clipped.output[0]) - CEILING).abs() < 1e-6);
    assert_eq!(clipped.output[0], -clipped.output[1]);
}

#[test]
fn oversampling_reduces_the_folded_third_harmonic() {
    fn alias(oversample: bool) -> f64 {
        let p = Settings {
            range: 0.,
            soft: true,
            oversample,
            ..Default::default()
        };
        let mut bus = Bus::new(48000, oversample);
        let mut bins = [0.; 2];
        for i in 0..2112 {
            let a = std::f64::consts::TAU * i as f64 / 16.;
            let s = bus.tick([(2. * (5. * a).sin()) as f32; 2], None, p, 2.);
            if i >= 64 {
                bins[0] += f64::from(s.output[0]) * a.sin();
                bins[1] += f64::from(s.output[0]) * a.cos();
            }
        }
        bins[0].hypot(bins[1]) / 1024.
    }
    let base = alias(false);
    assert!(base > 0.1);
    assert!(alias(true) < base * 0.25);
}

#[test]
fn filter_audition_and_resampling_tails_have_a_finite_bound() {
    for oversample in [false, true] {
        let p = Settings {
            external: true,
            oversample,
            eq: true,
            listen: true,
            q: 10.,
            frequency: 20.,
            mode: 1,
            ..Default::default()
        };
        let mut bus = Bus::new(8000, oversample);
        assert!(bus.is_quiescent());
        bus.tick([f32::NAN, f32::INFINITY], Some([1., -1.]), p, 2.);
        assert!(!bus.is_quiescent());
        let mut heard = false;
        for _ in 0..8000 * KEY_TAIL_SECONDS + 2 * LATENCY_FRAMES {
            let frame = bus.tick([0.; 2], None, p, 2.);
            assert!(frame.output.iter().all(|v| v.is_finite()));
            heard |= frame.output[0].abs() > 1e-5;
        }
        assert!(heard && bus.is_quiescent());
        assert_eq!(bus.tick([0.; 2], None, p, 2.).output, [0.; 2]);
    }
}

fn definition() -> &'static dyn hex_lattice::NativeDeviceDefinition {
    crate::native_registry()
        .unwrap()
        .definition(TYPE_ID)
        .expect("Bond in the native effect picker")
}

#[test]
fn registered_effect_accepts_a_stereo_sidechain() {
    let def = definition();
    assert_eq!(
        def.auxiliary_input(),
        hex_lattice_contract::AuxiliaryInput::Stereo
    );
    assert_eq!(def.descriptors().len(), 18);
}

use hex_lattice::{EMPTY_DEVICE_RESOURCES, PreparedNativeProcessor, StereoAuxiliaryBlock};

#[test]
fn routed_runtime_matches_the_bus_and_meter_across_bypass_reset_and_history_changes() {
    for oversample in [false, true] {
        let p = Settings {
            external: true,
            oversample,
            threshold: -12.,
            attack: 0,
            makeup: 24.,
            soft: true,
            ..Default::default()
        };
        let state = state::encode(p).unwrap();
        assert_eq!(decode(&state).unwrap(), p);
        assert!(BondDefinition::prepare_owned(&state, 48000, &[parameter::OVERSAMPLE]).is_err());
        let prepared =
            BondDefinition::prepare_owned(&state, 48000, &[parameter::THRESHOLD]).unwrap();
        assert_eq!(
            prepared.algorithmic_latency_frames(),
            Some(if oversample { 11 } else { 0 })
        );
        assert_eq!(prepared.supports_latency_aligned_bypass(), oversample);
        assert_eq!(prepared.supports_smoothed_bypass(), !oversample);
        let mut wet = prepared.create_runtime();
        let mut dry = prepared.create_runtime();
        let mut oracle = Bus::new(48000, oversample);
        let input = [[0.4, -0.01]; 129];
        let key = [[0., 1.]; 129];
        let mut output = input;
        let mut untouched = input;
        wet.process_block_with_auxiliary(
            StereoAuxiliaryBlock::new(&mut output, Some(&key), &mut [], 129).unwrap(),
            None,
            None,
            false,
            &EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
        dry.process_block_with_auxiliary(
            StereoAuxiliaryBlock::new(&mut untouched, Some(&key), &mut [], 129).unwrap(),
            None,
            None,
            true,
            &EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
        assert_eq!(untouched, input, "host aligns the dry signal");
        assert!(dry.take_dynamics_meter().is_none());
        let mut peak = 0f32;
        for i in 0..129 {
            let sample = oracle.tick(input[i], Some(key[i]), p, 2.);
            assert_eq!(output[i], sample.output);
            peak = peak.max(sample.reduction_db);
        }
        let meter = wet.take_dynamics_meter().unwrap();
        assert!(meter.clipped && peak > 8.9);
        assert_eq!(meter.reduction_db, [peak; 2]);
        assert_eq!(meter.post_input_peak, 0.4);
        assert!(wet.take_dynamics_meter().is_none());
        let mut next = prepared.create_runtime();
        assert!(next.can_copy_history_from(wet.as_ref()));
        next.copy_history_from(wet.as_ref());
        let mut a = input;
        let mut b = input;
        let mut c = input;
        wet.process_block(&mut a, &EMPTY_DEVICE_RESOURCES);
        dry.process_block(&mut b, &EMPTY_DEVICE_RESOURCES);
        next.process_block(&mut c, &EMPTY_DEVICE_RESOURCES);
        assert_eq!(a, b);
        assert_eq!(a, c);
        next.reset();
        let mut silent = [[0.; 2]; 31];
        next.process_block(&mut silent, &EMPTY_DEVICE_RESOURCES);
        assert_eq!(silent, [[0.; 2]; 31]);
        let changed = state::encode(Settings {
            oversample: !oversample,
            ..p
        })
        .unwrap();
        assert!(
            !next.can_copy_history_from(
                BondDefinition::prepare_owned(&changed, 48000, &[])
                    .unwrap()
                    .create_runtime()
                    .as_ref()
            )
        );
    }
}
