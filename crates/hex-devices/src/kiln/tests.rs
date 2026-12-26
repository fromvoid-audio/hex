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
fn band_mutes_remove_only_the_selected_taps_and_solo_overrides_them() {
    let def = &KILN_DEFINITION;
    let mut s = Settings::default();
    s.0[6] = 0.3;
    let solo = [1., 2., 3.].map(|tap| {
        let mut single = s;
        single.0[1] = tap;
        render(single)
    });
    for mask in 0..8 {
        let mut state = encode(s).unwrap();
        for i in 0..3 {
            state = def
                .patch_parameter(
                    &state,
                    ParameterId::from_static(43 + i),
                    ParameterValue::Bool(mask & (1 << i) != 0),
                )
                .expect("each band has a mute");
        }
        let mut muted = decode(&state).unwrap();
        for (frame, output) in render(muted).into_iter().enumerate() {
            for (ch, sample) in output.into_iter().enumerate() {
                let expected: f32 = (0..3)
                    .filter(|i| mask & (1 << i) == 0)
                    .map(|i| solo[i][frame][ch])
                    .sum();
                assert!((sample - expected).abs() < 1e-6);
            }
        }
        muted.0[1] = 2.;
        assert_eq!(render(muted), solo[1]);
        muted.0[1] = 0.;
        for mode in 1..6 {
            muted.0[0] = mode as f32;
            let mut reference = s;
            reference.0[0] = mode as f32;
            assert_eq!(render(muted), render(reference));
        }
    }
}

#[test]
fn v1_keeps_the_original_bank_and_starts_with_all_bands_audible() {
    let def = &KILN_DEFINITION;
    let mut bytes = def.default_state().unwrap().payload()[..42 * 4].to_vec();
    bytes[4..8].copy_from_slice(&3_f32.to_le_bytes());
    bytes[164..].copy_from_slice(&(-12_f32).to_le_bytes());
    let legacy = NativeDeviceState::new(KILN_TYPE_ID, 1, bytes.clone()).unwrap();
    let migrated = def.migrate_state(&legacy).unwrap();
    assert_eq!(migrated.state_version(), 2);
    assert_eq!(&migrated.payload()[..42 * 4], bytes);
    assert_eq!(&migrated.payload()[42 * 4..], &[0; 12]);
    assert_eq!(def.migrate_state(&migrated).unwrap(), migrated);
    assert_eq!(legacy.payload(), bytes);
    for (version, wrong) in [(1, migrated.payload()), (2, &bytes[..]), (1, &bytes[..164])] {
        let bad = NativeDeviceState::new(KILN_TYPE_ID, version, wrong.to_vec()).unwrap();
        assert!(def.migrate_state(&bad).is_err());
    }
    for value in [-1_f32, 0.5, 2., f32::NAN, f32::INFINITY] {
        let mut bytes = migrated.payload().to_vec();
        bytes[172..176].copy_from_slice(&value.to_le_bytes());
        let bad = NativeDeviceState::new(KILN_TYPE_ID, 2, bytes).unwrap();
        assert!(def.migrate_state(&bad).is_err());
    }
}

#[test]
fn muting_over_a_block_edge_is_smoothed_and_matches_continuous_playback() {
    const MUTES: [ParameterId; 3] = [
        ParameterId::from_static(43),
        ParameterId::from_static(44),
        ParameterId::from_static(45),
    ];
    struct Lane(usize);
    impl hex_lattice::NativeParameterAutomation for Lane {
        fn parameter_ids(&self) -> &[ParameterId] {
            &MUTES
        }
        fn value_at(&self, _: ParameterId, offset: usize) -> Option<ParameterValue> {
            Some(ParameterValue::Bool(
                (127..513).contains(&(self.0 + offset)),
            ))
        }
    }
    let state = KILN_DEFINITION.default_state().unwrap();
    let prep = KilnDefinition::prepare_owned(&state, 48000, &MUTES).unwrap();
    let mut r = KilnRuntime::new(prep);
    let mut whole = drums();
    r.process_block_with_automation(&mut whole, None, &Lane(0), &RES)
        .unwrap();
    let reference = render(Settings::default());
    assert_eq!(&whole[..127], &reference[..127]);
    for (sample, original) in whole[174].into_iter().zip(reference[174]) {
        assert!((sample - 0.5 * original).abs() < 1e-6);
    }
    assert!(whole[224..513].iter().all(|frame| *frame == [0.; 2]));
    assert_eq!(&whole[620..], &reference[620..]);
    r.reset();
    let mut split = drums();
    for (index, block) in split.chunks_mut(128).enumerate() {
        r.process_block_with_automation(block, None, &Lane(index * 128), &RES)
            .unwrap();
    }
    assert_eq!(whole, split);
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
            ParameterKind::Bool => ParameterValue::Bool(true),
        };
        state = def.patch_parameter(&state, d.id, v).unwrap();
        assert_eq!(def.read_parameter(&state, d.id).unwrap(), v);
    }
    assert_eq!(def.migrate_state(&state).unwrap(), state);
    for (version, word) in [(3, 0.), (2, 1.5f32), (2, -1.), (2, f32::NAN), (2, 100.)] {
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
