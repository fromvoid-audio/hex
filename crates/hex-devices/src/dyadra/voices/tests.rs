use super::*;

fn patch() -> Patch {
    let mut p = Patch::default();
    for (i, l) in p.layers.iter_mut().enumerate() {
        l.cents = 0.;
        l.level = 1.;
        l.pan = if i == 0 { -1. } else { 1. };
        l.shape = 0.;
        l.attack = 0;
        l.release = 8;
    }
    p.layers[1].transpose = 12;
    p
}

#[test]
fn silence_until_note_on() {
    let mut voices = Voices::default();
    for _ in 0..64 {
        assert_eq!(
            voices.sample(&patch(), 48000, TuningTable::neutral(), |_| 1.),
            [0.; 2]
        );
    }
}

#[test]
fn tuned_layers_pan_independently_and_release_exactly() {
    let mut hz = *TuningTable::neutral().frequencies();
    hz[60] = 500.;
    hz[72] = 1250.;
    let tuning = TuningTable::new(hz).unwrap();
    let mut p = patch();
    let mut v = Voices::default();
    v.on(&p, 1, 60, 127);
    for frame in 0..96 {
        let out = v.sample(&p, 48000, &tuning, |_| 1.);
        for (actual, freq) in out.into_iter().zip([500., 1250.]) {
            let expected = (TAU * freq * f64::from(frame) / 48000.).sin() * p.volume;
            assert!((actual - expected).abs() < 1e-8);
        }
    }
    p.layers[1].level = 0.;
    v.off(&p, 1);
    for _ in 0..8 {
        assert_eq!(v.sample(&p, 48000, &tuning, |_| 1.)[1], 0.);
    }
    assert!(v.idle());
}

#[test]
fn mono_returns_to_held_key_and_legato_preserves_phase() {
    let mut p = patch();
    p.voices = 1;
    p.legato = true;
    p.glide = 4;
    let mut v = Voices::default();
    v.on(&p, 1, 60, 127);
    for _ in 0..12 {
        v.sample(&p, 48000, TuningTable::neutral(), |_| 1.);
    }
    v.on(&p, 2, 67, 127);
    assert!(v.sample(&p, 48000, TuningTable::neutral(), |_| 1.)[0] > 0.);
    assert_eq!(v.notes[0].key, 61.75);
    p.stepped = true;
    v.off(&p, 2);
    for _ in 0..4 {
        v.sample(&p, 48000, TuningTable::neutral(), |_| 1.);
    }
    assert_eq!(v.notes[0].key, 60.);
    assert_eq!(v.notes[0].id, 1);
    p.legato = false;
    v.on(&p, 3, 69, 127);
    assert_eq!(v.sample(&p, 48000, TuningTable::neutral(), |_| 1.), [0.; 2]);
}

#[test]
fn steals_released_first_and_hard_stop_clears_all() {
    let mut p = patch();
    p.voices = 2;
    let mut v = Voices::default();
    v.on(&p, 1, 60, 127);
    v.on(&p, 2, 62, 127);
    v.off(&p, 2);
    v.on(&p, 3, 64, 127);
    assert!(v.contains(1) && v.contains(3) && !v.contains(2));
    v.on(&p, 4, 65, 127);
    assert!(!v.contains(1));
    v.reset();
    assert!(v.idle());
}
#[test]
fn drive_precedes_voice_limiter_and_output_gain() {
    let mut p = patch();
    p.drive = 4.;
    p.limit = true;
    p.volume = 0.25;
    let mut v = Voices::default();
    v.on(&p, 1, 69, 127);
    for _ in 0..4 {
        v.sample(&p, 48000, TuningTable::neutral(), |_| 1.);
    }
    let sample = v.sample(&p, 48000, TuningTable::neutral(), |_| 1.)[0];
    let expected = ((TAU * 440. * 4. / 48000.).sin() * 4.).tanh() * 0.25;
    assert!((sample - expected).abs() < 1e-8);
}

#[test]
fn stack_spread_needs_a_route_and_limiter_bounds_each_voice() {
    let mut p = patch();
    p.layers[1].pan = -1.;
    p.layers[1].transpose = 0;
    p.stack = 2;
    p.spread = 1.;
    let mut v = Voices::default();
    v.on(&p, 1, 69, 127);
    for _ in 0..27 {
        v.sample(&p, 48000, TuningTable::neutral(), |_| 1.);
    }
    let mut dry = v.clone();
    assert_eq!(
        v.sample(&p, 48000, TuningTable::neutral(), |_| 1.),
        [p.volume, 0.]
    );
    p.limit = false;
    assert!(dry.sample(&p, 48000, TuningTable::neutral(), |_| 1.)[0] > 1.9 * p.volume);
    p.spread_to_pan = 1.;
    assert!(v.sample(&p, 48000, TuningTable::neutral(), |_| 1.)[1] > 0.);
}

#[test]
fn glissando_uses_discrete_project_keys_across_render_chunks() {
    fn render(chunk: usize, stepped: bool) -> Vec<[f64; 2]> {
        let mut p = patch();
        p.voices = 1;
        p.legato = true;
        p.glide = 90;
        p.stepped = stepped;
        let mut v = Voices::default();
        let mut out = vec![[0.; 2]; 160];
        for (block, frames) in out.chunks_mut(chunk).enumerate() {
            for (i, dst) in frames.iter_mut().enumerate() {
                match block * chunk + i {
                    0 => v.on(&p, 1, 60, 127),
                    12 => v.on(&p, 2, 64, 127),
                    120 => v.off(&p, 1),
                    127 => v.off(&p, 2),
                    _ => {}
                }
                *dst = v.sample(&p, 48000, TuningTable::neutral(), |_| 1.);
            }
        }
        out
    }
    let stepped = render(1, true);
    assert_eq!(stepped, render(31, true));
    let smooth = render(64, false);
    assert_ne!(stepped[18], smooth[18]);
    assert!(stepped[135..].iter().all(|x| *x == [0.; 2]));
}

#[test]
fn poly_glide_and_rate_scaling_are_layer_local() {
    let mut p = patch();
    p.glide = 8;
    p.b_glide = Some((0, true));
    let mut v = Voices::default();
    v.on(&p, 1, 60, 127);
    v.on(&p, 2, 68, 127);
    v.sample(&p, 48000, TuningTable::neutral(), |_| 1.);
    assert_eq!((v.notes[1].key, v.notes[1].b_key), (61., 68.));
    let mut delta = [0.; super::super::matrix::ROWS];
    delta[8] = 0.2;
    delta[14] = -0.5;
    let mut l = p.layers[0];
    l.attack = 400;
    l.motion.lfos[0].hz = 4.;
    super::super::matrix::modulate(&mut l, delta, 48000);
    assert_eq!(l.attack, 100);
    assert_eq!(l.motion.lfos[0].hz, 2.);
}
#[test]
fn scale_transpose_and_phase_spread_change_stacked_pitch_and_phase() {
    let mut l = Layer {
        scale_mode: 2,
        transpose: 2,
        ..Default::default()
    };
    assert_eq!(transposed(60., l), 63.);
    l.transpose = -1;
    assert_eq!(transposed(60., l), 58.);
    l.tracking = false;
    l.root = 2;
    l.transpose = 0;
    assert_eq!(transposed(93., l), 62.);
    let mut p = patch();
    p.stack = 2;
    p.spread = 1.;
    p.layers[0].phase_spread = true;
    let mut v = Voices::default();
    v.on(&p, 1, 60, 127);
    v.sample(&p, 48000, TuningTable::neutral(), |_| 1.);
    let parts = &v.notes[0].parts;
    assert_ne!(parts[0][0].osc.phase, parts[1][0].osc.phase);
    assert_eq!(parts[0][1].osc.phase, parts[1][1].osc.phase);
}
