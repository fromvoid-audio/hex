use super::*;
use hex_lattice::EMPTY_DEVICE_RESOURCES as RES;

fn runtime(s: Settings, rate: u32) -> KilnRuntime {
    KilnRuntime::new(KilnDefinition::prepare_owned(&encode(s).unwrap(), rate, &[]).unwrap())
}
fn drums() -> Vec<StereoFrame> {
    (0..1024)
        .map(|i| {
            let t = i as f32;
            let x = (0.45 * (t * 0.012).cos() + 0.09 * (t * 0.25).sin()) * (-t / 700.).exp();
            [x, x * 0.7]
        })
        .collect()
}
fn render(s: Settings) -> Vec<StereoFrame> {
    let mut x = drums();
    runtime(s, 48000).process_block(&mut x, &RES);
    x
}

#[test]
fn state_round_trip_and_refusal() {
    let def = &KILN_DEFINITION;
    let mut state = def.default_state().unwrap();
    for d in DESCRIPTORS {
        assert_eq!(def.read_parameter(&state, d.id).unwrap(), d.default);
        let v = match d.kind {
            ParameterKind::Choice { labels } => ParameterValue::Choice(labels.len() as u32 - 1),
            ParameterKind::Float { max, .. } => ParameterValue::Float(max),
            _ => panic!("unexpected control"),
        };
        state = def.patch_parameter(&state, d.id, v).unwrap();
        assert_eq!(def.read_parameter(&state, d.id).unwrap(), v);
    }
    assert_eq!(def.migrate_state(&state).unwrap(), state);
    for (version, word) in [(2, 0.), (1, 1.5f32), (1, -1.), (1, f32::NAN), (1, 100.)] {
        let mut bytes = state.payload().to_vec();
        bytes[..4].copy_from_slice(&word.to_le_bytes());
        let bad = NativeDeviceState::new(KILN_TYPE_ID, version, bytes).unwrap();
        assert!(def.migrate_state(&bad).is_err());
    }
}

#[test]
fn clean_routes_reconstruct_stereo_and_delta_nulls() {
    let mut s = Settings::default();
    for i in [11, 12, 22, 32] {
        s.0[i] = 0.;
    }
    for mode in 0..6 {
        s.0[0] = mode as f32;
        s.0[1] = 0.;
        for (x, y) in drums().iter().zip(render(s)) {
            for ch in 0..2 {
                assert!((x[ch] - y[ch]).abs() < 1e-6);
            }
        }
        s.0[1] = 4.;
        assert!(render(s).iter().flatten().all(|v| v.abs() < 1e-6));
    }
    s = Settings::default();
    s.0[10] = 0.;
    assert_eq!(render(s), drums());
}

#[test]
fn cross_band_motion_changes_only_the_keyed_stage_and_filter_order_matters() {
    let mut s = Settings::default();
    s.0[1] = 2.;
    s.0[24] = 1.;
    let fixed = render(s);
    s.0[27] = 24.;
    let keyed = render(s);
    assert!(
        keyed
            .iter()
            .zip(fixed)
            .any(|(x, y)| (x[0] - y[0]).abs() > 0.05)
    );
    s.0[1] = 1.;
    let low = render(s);
    s.0[27] = 0.;
    assert_eq!(low, render(s));
    s.0[1] = 2.;
    s.0[23] = 1.;
    let post = render(s);
    s.0[23] = 5.;
    assert_ne!(post, render(s));
}

#[test]
fn feedback_is_bounded_and_expires_at_the_declared_tail() {
    let mut s = Settings::default();
    s.0[0] = 4.;
    s.0[6] = 0.95;
    s.0[2] = 36.;
    s.0[33] = 2.;
    s.0[39] = 1.;
    for rate in [MIN_SAMPLE_RATE, 48000, MAX_SAMPLE_RATE] {
        let mut r = runtime(s, rate);
        let mut x = drums();
        x[0] = [f32::NAN, f32::INFINITY];
        r.process_block(&mut x, &RES);
        assert!(x.iter().flatten().all(|v| v.is_finite() && v.abs() < 20.));
        if rate == MIN_SAMPLE_RATE {
            let mut tail = vec![[0.; 2]; 4 * rate as usize];
            r.process_block(&mut tail, &RES);
            assert!(tail[100..500].iter().flatten().any(|v| v.abs() > 0.01));
            assert!(r.is_quiescent());
            assert_eq!(tail.last(), Some(&[0.; 2]));
        }
    }
}

#[test]
fn moving_drive_survives_block_boundaries_and_history_transfer() {
    struct Lane(usize);
    const DRIVE: ParameterId = ParameterId::from_static(3);
    impl hex_lattice::NativeParameterAutomation for Lane {
        fn parameter_ids(&self) -> &[ParameterId] {
            &[DRIVE]
        }
        fn value_at(&self, _: ParameterId, offset: usize) -> Option<ParameterValue> {
            Some(ParameterValue::Float((self.0 + offset) as f32 / 32.))
        }
    }
    let s = Settings::default();
    let prep = KilnDefinition::prepare_owned(&encode(s).unwrap(), 48000, &[DRIVE]).unwrap();
    let mut r = KilnRuntime::new(prep);
    let mut x = drums();
    r.process_block_with_automation(&mut x, None, &Lane(0), &RES)
        .unwrap();
    assert_ne!(x, render(s));
    r.reset();
    let mut y = drums();
    r.process_block_with_automation(&mut y[..417], None, &Lane(0), &RES)
        .unwrap();
    let mut next = KilnRuntime::new(prep);
    next.copy_history_from(&r);
    next.process_block_with_automation(&mut y[417..], None, &Lane(417), &RES)
        .unwrap();
    assert_eq!(x, y);
}

#[test]
fn preview_tracks_the_asymmetric_curve_and_all_shapes_are_bounded() {
    for kind in 0..SHAPES.len() as u32 {
        let curve = transfer_curve(kind, 36., 0.4).unwrap();
        assert_eq!(curve[32], [0.5, 0.5]);
        assert!(curve.iter().flatten().all(|v| (0.0..=1.0).contains(v)));
    }
    let diode = transfer_curve(6, 0., 0.).unwrap();
    assert!(diode[64][1] - 0.5 > 0.5 - diode[0][1]);
    assert!(transfer_curve(0, f32::NAN, 0.).is_none());
}
