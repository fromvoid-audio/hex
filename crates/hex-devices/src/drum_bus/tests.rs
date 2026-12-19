use super::*;
use hex_lattice::EMPTY_DEVICE_RESOURCES;
use hex_lattice_contract::ParameterValue;

fn processor(rate: u32, edits: &[(usize, f32)]) -> DrumBusRuntime {
    let mut values = PreparedDrumBus::PARAMETERS.map(|p| match p.default {
        ParameterValue::Float(v) => v,
        _ => panic!(),
    });
    for &(id, v) in edits {
        values[id - 1] = v;
    }
    PreparedDrumBus::prepare(values, rate)
        .unwrap()
        .create_inline_runtime()
}

fn render(edits: &[(usize, f32)], input: &[StereoFrame]) -> Vec<StereoFrame> {
    let mut frames = input.to_vec();
    processor(48000, edits).process_block(&mut frames, &EMPTY_DEVICE_RESOURCES);
    frames
}

fn energy(frames: &[StereoFrame]) -> f32 {
    frames.iter().map(|x| x[0] * x[0]).sum()
}

#[test]
fn decay_shortens_the_original_kick_without_added_bass() {
    let kick: Vec<_> = (0..12000)
        .map(|i| {
            let t = i as f64 / 48000.;
            [((TAU * 52. * t).sin() * (-14. * t).exp()) as f32; 2]
        })
        .collect();
    let short = render(&[(12, 45.)], &kick);
    assert!(energy(&short[4800..]) < 0.7 * energy(&kick[4800..]));
}

#[test]
fn tuned_return_tracks_pitch_decay_and_meter() {
    for rate in [44100, 48000, 96000] {
        let mut rt = processor(
            rate,
            &[(9, 100.), (10, 56.), (11, 100.), (12, 600.), (13, 100.)],
        );
        let mut frames = vec![[0.; 2]; rate as usize / 2];
        frames[0] = [1., 0.];
        rt.process_block(&mut frames, &EMPTY_DEVICE_RESOURCES);
        let crossings: Vec<_> = frames
            .windows(2)
            .enumerate()
            .filter(|(_, pair)| pair[0][0] < 0. && pair[1][0] >= 0.)
            .map(|(i, _)| i)
            .collect();
        assert!(crossings.len() >= 25);
        let hz = rate as f64 * 20. / (crossings[23] - crossings[3]) as f64;
        assert!((hz - 55.).abs() < 0.02);
        let section = rate as usize / 5;
        let ratio = energy(&frames[section..2 * section]) / energy(&frames[..section]);
        assert!((0.008..0.013).contains(&ratio), "{ratio}");
        assert!(frames.iter().all(|f| f[1] == 0.));
        assert_eq!(
            rt.take_dynamics_meter().unwrap().post_input_peak,
            frames.iter().map(|f| f[0].abs()).fold(0., f32::max)
        );
    }
}

#[test]
fn modes_and_linked_dynamics_shape_a_burst() {
    let hit: Vec<_> = (0..4800)
        .map(|i| {
            if i % 2 == 0 {
                [0.25, 0.125]
            } else {
                [-0.25, -0.125]
            }
        })
        .collect();
    let tight = render(&[(7, -100.)], &hit);
    let full = render(&[(7, 100.)], &hit);
    for shaped in [&tight, &full] {
        assert!(energy(&shaped[..48]) > energy(&hit[..48]));
    }
    assert!(energy(&tight[2400..]) < energy(&hit[2400..]));
    assert!(energy(&full[2400..]) > energy(&hit[2400..]));
    assert!(energy(&render(&[(8, -100.)], &hit)[..48]) < energy(&hit[..48]));
    let comp = render(&[(1, 12.), (2, 100.)], &hit);
    assert!(comp[0][0] > comp[4798][0] * 2.);
    assert!(comp.iter().all(|f| f[0] == 2. * f[1]));
    let modes = [0., 50., 100.].map(|shape| render(&[(3, 50.), (4, shape)], &hit));
    assert!(modes[0][0][0] < modes[1][0][0] && modes[1][0][0] < modes[2][0][0]);
    assert!(energy(&render(&[(5, 50.)], &hit)) > energy(&hit));
    assert!(energy(&render(&[(6, 1000.)], &hit)) < energy(&hit) * 0.1);
}

#[test]
fn audition_mix_partition_bypass_and_reset() {
    let mut hit = vec![[0.; 2]; 4800];
    hit[0] = [0.7, -0.2];
    let settings = [(3, 30.), (9, 65.), (15, 50.), (16, -3.)];
    let wet = render(&settings, &hit);
    let mut rt = processor(48000, &settings);
    let mut split = hit.clone();
    rt.process_bypassed_block(&mut split[..32], &EMPTY_DEVICE_RESOURCES);
    assert_eq!(split[..32], hit[..32]);
    for block in split[32..].chunks_mut(37) {
        rt.process_block(block, &EMPTY_DEVICE_RESOURCES);
    }
    assert_eq!(split[32..], wet[32..]);
    rt.reset();
    assert!(rt.is_quiescent());
    let mut delta = settings.to_vec();
    delta.push((14, 100.));
    for ((d, w), x) in render(&delta, &hit).iter().zip(wet).zip(&hit) {
        assert!((d[0] - (w[0] - x[0])).abs() < 1e-6);
    }
    assert_eq!(render(&[(3, 90.), (15, 0.)], &hit), hit);
}

#[test]
fn automate_bass_and_reject_invalid_values() {
    struct Lane(f32);
    impl NativeParameterAutomation for Lane {
        fn parameter_ids(&self) -> &[ParameterId] {
            const IDS: [ParameterId; 1] = [ParameterId::from_static(9)];
            &IDS
        }
        fn value_at(&self, _: ParameterId, _: usize) -> Option<ParameterValue> {
            Some(ParameterValue::Float(self.0))
        }
    }
    let mut rt = processor(48000, &[]);
    rt.config.admitted[8] = true;
    let mut hit = [[0.; 2]; 512];
    hit[0] = [1.; 2];
    rt.process_block_with_automation(&mut hit, None, &Lane(100.), &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    assert!(energy(&hit[50..]) > 0.);
    assert!(
        rt.process_block_with_automation(&mut hit, None, &Lane(f32::NAN), &EMPTY_DEVICE_RESOURCES)
            .is_err()
    );
}

#[test]
fn drum_bus_is_available_with_recallable_controls() {
    let id = hex_lattice_contract::DeviceTypeId::from_static("hex.drum-bus");
    let registry = crate::native_registry().unwrap();
    let def = registry.definition(id).expect("drum bus missing");
    let state = def.default_state().unwrap();
    let state = def
        .patch_parameter(
            &state,
            ParameterId::from_static(10),
            ParameterValue::Float(49.),
        )
        .unwrap();
    assert_eq!(
        def.read_parameter(&state, ParameterId::from_static(10))
            .unwrap(),
        ParameterValue::Float(49.)
    );
    assert_eq!(def.migrate_state(&state).unwrap(), state);
    assert_eq!(def.descriptors().len(), 16);
}
