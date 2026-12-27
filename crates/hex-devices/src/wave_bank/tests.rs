use super::*;
use hex_lattice::EMPTY_DEVICE_RESOURCES;
use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};

fn runtime(rate: u32, edits: &[(u32, f32)]) -> WaveBankRuntime {
    let mut state = DEFINITION.default_state().unwrap();
    for &(id, value) in edits {
        state = DEFINITION
            .patch_parameter(
                &state,
                ParameterId::from_static(id),
                ParameterValue::Float(value),
            )
            .unwrap();
    }
    PreparedWaveBank::prepare_owned(&state, rate, &[])
        .unwrap()
        .create_inline_runtime()
}

fn tone(rate: u32, hz: f32, n: usize) -> Vec<StereoFrame> {
    (0..n)
        .map(|i| [(i as f32 * std::f32::consts::TAU * hz / rate as f32).sin() * 0.25; 2])
        .collect()
}
fn render(rt: &mut WaveBankRuntime, frames: &mut [StereoFrame]) {
    rt.process_block(frames, &EMPTY_DEVICE_RESOURCES);
}
fn rms(f: &[StereoFrame]) -> f32 {
    (f.iter().map(|x| x[0] * x[0]).sum::<f32>() / f.len() as f32).sqrt()
}

#[test]
fn a_half_turn_moves_the_notch_across_a_steady_tone() {
    let mut levels = Vec::new();
    for pos in [0., 25., 50., 75.] {
        let mut rt = runtime(
            48000,
            &[
                (1, 0.),
                (6, pos),
                (7, 1.),
                (8, 0.),
                (9, 100.),
                (11, 0.),
                (21, 0.),
            ],
        );
        let mut frames = tone(48000, 800., 4096);
        render(&mut rt, &mut frames);
        assert!(frames.iter().all(|[l, r]| l == r));
        levels.push(rms(&frames[2048..]));
    }
    let peak = levels.iter().copied().fold(0., f32::max);
    let trough = levels.iter().copied().fold(1., f32::min);
    assert!(
        peak > 2. * trough,
        "manual position must change spectral gain: {levels:?}"
    );
}

#[test]
fn stereo_motion_advances_and_zero_depth_reassembles_the_input() {
    let mut moving = runtime(48000, &[(1, 2.)]);
    let input = tone(48000, 400., 6000);
    let mut wet = input.clone();
    let before = moving.band_levels();
    render(&mut moving, &mut wet);
    assert_ne!(before, moving.band_levels());
    assert!(wet.iter().any(|[l, r]| (l - r).abs() > 0.02));
    let mut plain = runtime(48000, &[(9, 0.)]);
    let mut flat = input.clone();
    render(&mut plain, &mut flat);
    assert_eq!(input, flat);
}

#[test]
fn saved_settings_roundtrip_and_invalid_controls_are_refused() {
    let mut state = DEFINITION.default_state().unwrap();
    for d in DEFINITION.descriptors() {
        assert_eq!(d.validate_descriptor(), Ok(()), "{d:?}");
        assert_eq!(DEFINITION.read_parameter(&state, d.id).unwrap(), d.default);
        let hex_lattice_contract::ParameterKind::Float { max, .. } = d.kind else {
            unreachable!()
        };
        let value = ParameterValue::Float(max);
        state = DEFINITION.patch_parameter(&state, d.id, value).unwrap();
        assert_eq!(DEFINITION.read_parameter(&state, d.id).unwrap(), value);
        for bad in [f32::NAN, f32::INFINITY, max + 1.] {
            assert!(
                DEFINITION
                    .patch_parameter(&state, d.id, ParameterValue::Float(bad))
                    .is_err()
            );
        }
    }
    assert_eq!(state.payload().len(), 48 * 4);
    assert_eq!(DEFINITION.migrate_state(&state).unwrap(), state);
    for invalid in [
        NativeDeviceState::new(TYPE_ID, 2, state.payload().to_vec()).unwrap(),
        NativeDeviceState::new(TYPE_ID, 1, vec![0; 4]).unwrap(),
        NativeDeviceState::new(TYPE_ID, 1, vec![255; 192]).unwrap(),
    ] {
        assert!(PreparedWaveBank::prepare_owned(&invalid, 48000, &[]).is_err());
    }
    for rate in [7999, 192001] {
        assert!(PreparedWaveBank::prepare_owned(&state, rate, &[]).is_err());
    }
}

#[test]
fn bypass_tracks_motion_and_history_across_variable_blocks_and_reset() {
    for rate in [8000, 44100, 48000, 96000, 192000] {
        let mut a = runtime(
            rate,
            &[(25, 1.), (28, 4.), (33, 2.), (41, 3.), (45, 4.), (23, 1.)],
        );
        let mut b = a;
        let mut input = tone(rate, 1300., 1777);
        let mut bypass = input.clone();
        let mut one_block = input.clone();
        render(&mut a, &mut one_block);
        for chunk in bypass.chunks_mut(31) {
            b.process_bypassed_block(chunk, &EMPTY_DEVICE_RESOURCES);
        }
        assert_eq!(input, bypass);
        let mut c = a;
        c.reset();
        for chunk in input.chunks_mut(7) {
            render(&mut c, chunk);
        }
        assert_eq!(one_block, input);
        assert_eq!(b.band_levels(), c.band_levels());
        let mut x = [[0.; 2]; 73];
        let mut y = x;
        render(&mut a, &mut x);
        render(&mut b, &mut y);
        assert_eq!(x, y);
        assert_ne!(x, [[0.; 2]; 73]);
        let mut bad = [[f32::INFINITY, f32::NAN], [f32::MAX, f32::MIN], [0., 0.]];
        render(&mut a, &mut bad);
        assert!(bad.iter().flatten().all(|s| s.is_finite()));
        assert!(b.can_copy_history_from(&a));
        b.copy_history_from(&a);
        assert_eq!(b.band_levels(), a.band_levels());
    }
    let mut a = runtime(8000, &[]);
    assert!(!a.can_copy_history_from(&runtime(48000, &[])));
    render(&mut a, &mut [[1.; 2]]);
    assert!(!a.is_quiescent());
    render(&mut a, &mut vec![[0.; 2]; 8000]);
    assert!(a.is_quiescent());
}

#[test]
fn width_mono_bass_and_mix_operate_on_the_wet_signal_only() {
    let mut side = tone(48000, 30., 6000);
    for frame in &mut side {
        frame[1] = -frame[0];
    }
    let mut mono = side.clone();
    render(&mut runtime(48000, &[(22, 0.)]), &mut mono);
    assert!(mono.iter().all(|[l, r]| (l - r).abs() < 1e-6));
    let mut dry = side.clone();
    render(
        &mut runtime(48000, &[(22, 0.), (23, 1.), (24, 0.)]),
        &mut dry,
    );
    assert_eq!(dry, side);
    let mut filtered = side.clone();
    render(&mut runtime(48000, &[(9, 0.), (23, 1.)]), &mut filtered);
    assert!(rms(&filtered[2000..]) < rms(&side[2000..]) * 0.3);
}

fn levels(edits: &[(u32, f32)]) -> [f32; 32] {
    let mut rt = runtime(48000, edits);
    render(&mut rt, &mut [[0.; 2]]);
    rt.band_levels()
}

#[test]
fn linked_and_separate_bypass_regions_slide_together_and_depth_can_invert() {
    let mut settings = vec![
        (9, 0.),
        (14, 150.),
        (15, 2200.),
        (17, 0.125),
        (18, 25.),
        (19, 75.),
    ];
    let separate = levels(&settings);
    assert_eq!((separate[0], separate[16], separate[31]), (0.25, 1., 0.75));
    settings.push((20, 1.));
    let linked = levels(&settings);
    assert_eq!(linked[31], linked[0]);
    settings.push((16, 1.));
    let slide = levels(&settings);
    assert!(slide.iter().zip(linked).any(|(&s, l)| s < l));
    assert!(slide.iter().zip(linked).any(|(&s, l)| s > l));
    let positive = levels(&[(9, 100.)]);
    let negative = levels(&[(9, -100.)]);
    for i in 8..24 {
        assert!((positive[i] + negative[i] - 1.).abs() < 1e-6);
    }
}

#[test]
fn each_oscillator_routes_to_each_axis_and_sums_with_the_others() {
    for first in [25, 33, 41] {
        for (route, target, value) in [(1., 6, 10.), (2., 9, 95.), (3., 10, 10.)] {
            let routed = levels(&[(first, route), (first + 1, 10.), (first + 2, 10.)]);
            assert_ne!(routed, levels(&[]));
            assert_eq!(routed, levels(&[(target, value)]));
        }
    }
    assert_eq!(
        levels(&[
            (25, 3.),
            (26, 10.),
            (27, 10.),
            (33, 3.),
            (34, -5.),
            (35, -5.),
            (41, 3.),
            (42, 15.),
            (43, 15.)
        ]),
        levels(&[(10, 20.)])
    );
}

struct Clock {
    start: usize,
}
impl NativeInstrumentClock for Clock {
    fn beat_at_offset(&self, offset: usize) -> Option<u64> {
        let frame = self.start + offset;
        let beats = 0.25 + (frame.min(128) + 2 * frame.saturating_sub(128)) as f64 / 48000.;
        Some((beats * 4294967296.).round() as u64)
    }
}

#[test]
fn sync_uses_the_local_beat_across_tempo_changes_in_automated_and_direct_paths() {
    struct Values([ParameterId; 1]);
    impl NativeParameterAutomation for Values {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.0
        }
        fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
            (id == self.0[0]).then_some(ParameterValue::Float(5.))
        }
    }
    let sync = Values([ParameterId::from_static(2)]);
    let state = DEFINITION.default_state().unwrap();
    let mut automated = PreparedWaveBank::prepare_owned(&state, 48000, &sync.0)
        .unwrap()
        .create_inline_runtime();
    let mut direct = runtime(48000, &[(2, 5.)]);
    let mut a = tone(48000, 113., 1200);
    let mut b = a.clone();
    automated
        .process_block_with_automation(
            &mut a,
            Some(&Clock { start: 0 }),
            &sync,
            &EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    for (i, c) in b.chunks_mut(11).enumerate() {
        direct.process_block_with_clock(c, Some(&Clock { start: i * 11 }), &EMPTY_DEVICE_RESOURCES);
    }
    assert_eq!(a, b);
    let mut t = runtime(48000, &[(2, 5.)]);
    t.process_block_with_clock(
        &mut [[0.; 2]],
        Some(&Clock { start: 0 }),
        &EMPTY_DEVICE_RESOURCES,
    );
    assert_eq!(t.band_levels(), levels(&[(6, 25.)]));
    let mut refusing = runtime(48000, &[]);
    assert!(
        refusing
            .process_block_with_automation(&mut b, None, &sync, &EMPTY_DEVICE_RESOURCES)
            .is_err()
    );
}

#[test]
fn frozen_motion_holds_all_axes_and_reverse_resumes_from_the_current_phase() {
    let mut rt = runtime(48000, &[(1, 4.), (25, 1.), (33, 2.), (41, 3.), (5, 1.)]);
    render(&mut rt, &mut [[0.; 2]]);
    let frozen = rt.band_levels();
    render(&mut rt, &mut [[0.; 2]; 512]);
    assert_eq!(rt.band_levels(), frozen);
    let mut next = runtime(48000, &[(1, 4.), (4, 1.), (25, 1.), (33, 2.), (41, 3.)]);
    next.copy_history_from(&rt);
    assert_eq!(next.band_levels(), frozen);
    render(&mut next, &mut [[0.; 2]; 512]);
    assert_ne!(next.band_levels(), frozen);
}

#[test]
fn meter_tracks_the_processed_gains_and_resets_to_unavailable() {
    let meter = hex_lattice::DeviceMeter::default();
    let mut rt = runtime(48000, &[(1, 4.), (25, 1.), (41, 2.)]);
    for n in [1, 17, 257, 1031] {
        render(&mut rt, &mut tone(48000, 523., n));
        rt.publish_meters(Some(&meter));
        for (read, applied) in meter.wave_bank().unwrap().into_iter().zip(rt.band_levels()) {
            assert!((read - applied).abs() <= 0.5 / 127.);
        }
    }
    rt.reset();
    rt.publish_meters(Some(&meter));
    assert_eq!(meter.wave_bank(), None);
}

#[test]
fn a_mix_change_between_motion_ticks_is_audible_and_recovers() {
    struct Dip([ParameterId; 1]);
    impl NativeParameterAutomation for Dip {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.0
        }
        fn value_at(&self, _: ParameterId, offset: usize) -> Option<ParameterValue> {
            Some(ParameterValue::Float(if offset == 5 { 0. } else { 100. }))
        }
    }
    let dip = Dip([ParameterId::from_static(24)]);
    let state = DEFINITION.default_state().unwrap();
    let mut automated = PreparedWaveBank::prepare_owned(&state, 48000, &dip.0)
        .unwrap()
        .create_inline_runtime();
    let mut a = tone(48000, 1400., 64);
    let mut b = a.clone();
    automated
        .process_block_with_automation(&mut a, None, &dip, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    render(&mut runtime(48000, &[]), &mut b);
    assert_eq!(&a[..5], &b[..5]);
    assert_ne!(a[5], b[5]);
    assert!(a.iter().flatten().all(|v| v.is_finite()));
}

#[test]
fn stopped_preview_matches_the_first_audio_frame_at_the_authored_position() {
    let state = DEFINITION
        .patch_parameter(
            &DEFINITION.default_state().unwrap(),
            ParameterId::from_static(6),
            ParameterValue::Float(57.),
        )
        .unwrap();
    for rate in [8000, 44100, 96000] {
        let mut rt = runtime(rate, &[(6, 57.)]);
        render(&mut rt, &mut [[0.35, -0.4]]);
        assert_eq!(preview(&state, rate).unwrap(), rt.band_levels());
    }
    assert!(preview(&state, 0).is_err());
}
