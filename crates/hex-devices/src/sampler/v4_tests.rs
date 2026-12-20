use super::catalog::{
    DEFINITION, FILTER_CUTOFF, FILTER_RESONANCE, LFO_AMP, LFO_FILTER, LFO_PITCH, LFO_RATE,
    SAMPLE_END,
};
use super::control::{
    SamplerParameter, patch_sampler_parameter_on_control, sampler_parameter_active_on_control,
    sampler_parameter_value_on_control,
};
use super::state::{
    AuthoredMode, COMPATIBLE_STATE_VERSION, SOURCE_SLOT, SamplerState, V4_STATE_VERSION,
};
use super::*;
use hex_lattice::{
    BorrowedDeviceResources, DevicePreparationContext, DeviceResourceIdentity, DeviceResourcePcm,
    DeviceResourceView, NativeInstrumentDefinition, NativeInstrumentEvent,
    NativeInstrumentExpression, NativeInstrumentRuntimeLimits, NativeInstrumentRuntimePair,
    TuningTable,
};
use hex_lattice_contract::{
    DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot, NativeDeviceMetadata, ParameterValue,
};

fn build_pair<'a>(
    authored: &SamplerState,
    pcm: &'a [f32],
    sample_rate: u32,
) -> (
    NativeInstrumentRuntimePair,
    [DeviceResourceView<'a>; 1],
    hex_lattice_contract::NativeDeviceState,
) {
    let slot = DeviceAssetSlot::new(SOURCE_SLOT).unwrap();
    let asset = DeviceAssetKey::new(42).unwrap();
    let state = authored
        .to_native()
        .unwrap()
        .with_asset_references(vec![DeviceAssetReference { slot, asset }])
        .unwrap();
    let views = [DeviceResourceView {
        slot,
        identity: DeviceResourceIdentity {
            asset,
            content: [7; 32],
            derivation_version: 1,
            derivation: [8; 32],
        },
        sample_rate,
        pcm: DeviceResourcePcm::Mono(pcm),
    }];
    let resources = BorrowedDeviceResources(&views);
    let tuning = TuningTable::default();
    let context = DevicePreparationContext {
        sample_rate,
        tuning: &tuning,
        resources: &resources,
    };
    let prepared = DEFINITION.prepare_instrument(&state, &context).unwrap();
    let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
    let pair = NativeInstrumentRuntimePair::new(
        factory.as_ref(),
        NativeInstrumentRuntimeLimits {
            max_pair_bytes: 2 * 1024 * 1024,
            max_events_per_block: 1024,
            max_active_occurrences: 32,
            max_tail_frames: sample_rate as u64 * 60,
        },
    )
    .unwrap();
    (pair, views, state)
}

fn render_block(
    pair: &mut NativeInstrumentRuntimePair,
    events: &[NativeInstrumentEvent],
    frames: usize,
    views: &[DeviceResourceView<'_>; 1],
) -> Vec<[f32; 2]> {
    let mut out = vec![[0.0; 2]; frames];
    let resources = BorrowedDeviceResources(views);
    pair.begin_block();
    pair.process_block(events, &mut out, &resources).unwrap();
    pair.commit_block();
    out
}

fn rms(frames: &[[f32; 2]]) -> f64 {
    if frames.is_empty() {
        return 0.0;
    }
    let sum: f64 = frames
        .iter()
        .map(|f| f64::from(f[0]) * f64::from(f[0]))
        .sum();
    (sum / frames.len() as f64).sqrt()
}

#[test]
fn svf_filter_modes_attenuate_expected_bands_and_cc74_modulates_cutoff() {
    let sr = 48_000_u32;
    let n = 1024_usize;
    let low_sine: Vec<f32> = (0..n)
        .map(|i| (2.0 * std::f32::consts::PI * 120.0 * i as f32 / sr as f32).sin())
        .collect();
    let high_sine: Vec<f32> = (0..n)
        .map(|i| (2.0 * std::f32::consts::PI * 8000.0 * i as f32 / sr as f32).sin())
        .collect();

    // LowPass at 500 Hz passes 120 Hz, strongly attenuates 8000 Hz.
    let mut lp = SamplerState::for_source_frames(n).unwrap();
    lp.v4.filter_mode = FilterMode::LowPass;
    lp.v4.filter_cutoff_hz = 500.0;
    let (mut p_lo, v_lo, _) = build_pair(&lp, &low_sine, sr);
    let (mut p_hi, v_hi, _) = build_pair(&lp, &high_sine, sr);
    let on = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 127,
    }];
    let lp_lo = render_block(&mut p_lo, &on, n, &v_lo);
    let lp_hi = render_block(&mut p_hi, &on, n, &v_hi);
    assert!(rms(&lp_lo[256..]) > 0.5);
    assert!(rms(&lp_hi[256..]) < 0.05);

    // HighPass at 2000 Hz passes 8000 Hz, strongly attenuates 120 Hz.
    let mut hp = SamplerState::for_source_frames(n).unwrap();
    hp.v4.filter_mode = FilterMode::HighPass;
    hp.v4.filter_cutoff_hz = 2000.0;
    let (mut p_lo, v_lo, _) = build_pair(&hp, &low_sine, sr);
    let (mut p_hi, v_hi, _) = build_pair(&hp, &high_sine, sr);
    let hp_lo = render_block(&mut p_lo, &on, n, &v_lo);
    let hp_hi = render_block(&mut p_hi, &on, n, &v_hi);
    assert!(rms(&hp_lo[256..]) < 0.05);
    assert!(rms(&hp_hi[256..]) > 0.5);

    // CC 74 opens the LP filter cutoff (increases 8000 Hz pass-through) rather than boosting DC gain.
    let (mut p_cc, v_cc, _) = build_pair(&lp, &high_sine, sr);
    let cc_and_on = [
        NativeInstrumentEvent::ControlChange {
            frame_offset: 0,
            cc: 74,
            value: 127,
        },
        on[0],
    ];
    let out_bright = render_block(&mut p_cc, &cc_and_on, n, &v_cc);
    // 500 Hz + 36 st = 4000 Hz: passes 8000 Hz >20x louder than closed 500 Hz LP.
    assert!(rms(&out_bright[256..]) > rms(&lp_hi[256..]) * 20.0);
    assert!(rms(&out_bright[256..]) > 0.12);

    // Notch at 120 Hz attenuates 120 Hz while passing 8000 Hz.
    let mut notch = SamplerState::for_source_frames(n).unwrap();
    notch.v4.filter_mode = FilterMode::Notch;
    notch.v4.filter_cutoff_hz = 120.0;
    notch.v4.filter_resonance = 0.5;
    let (mut p_nlo, v_nlo, _) = build_pair(&notch, &low_sine, sr);
    let (mut p_nhi, v_nhi, _) = build_pair(&notch, &high_sine, sr);
    let out_nlo = render_block(&mut p_nlo, &on, n, &v_nlo);
    let out_nhi = render_block(&mut p_nhi, &on, n, &v_nhi);
    assert!(rms(&out_nlo[256..]) < 0.05);
    assert!(rms(&out_nhi[256..]) > 0.6);

    // Filter envelope boosts cutoff during decay.
    let mut fenv = lp.clone();
    fenv.v4.filter_env_amount = 48.0;
    fenv.v4.filter_env = Envelope {
        attack_seconds: 0.0,
        decay_seconds: 0.01,
        sustain: 0.0,
        release_seconds: 0.01,
    };
    let (mut p_env, v_env, _) = build_pair(&fenv, &high_sine, sr);
    let out_env = render_block(&mut p_env, &on, n, &v_env);
    assert!(rms(&out_env[16..128]) > rms(&out_env[700..]) * 2.0);
}

#[test]
fn mono_legato_glide_choke_and_pitch_bend_range_work() {
    let sr = 48_000_u32;
    let pcm: Vec<f32> = (0..4096).map(|i| (i as f32 / 4096.0) * 0.8 + 0.1).collect();

    // Mono mode chokes held note smoothly without EventCapacityExceeded.
    let mut mono = SamplerState::for_source_frames(pcm.len()).unwrap();
    mono.voices = 1;
    mono.v4.voice_mode = VoiceMode::Mono;
    let (mut pair, views, _) = build_pair(&mono, &pcm, sr);
    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 32,
            occurrence_id: 2,
            pitch: 67,
            velocity: 127,
        },
    ];
    let out = render_block(&mut pair, &events, 128, &views);
    assert!(out.iter().all(|f| f[0].is_finite() && f[1].is_finite()));
    let mut ids = [0u64; 4];
    let count = pair.active_occurrence_ids(&mut ids).unwrap();
    assert_eq!(&ids[..count], &[2]);

    // Legato mode glides without restarting sample cursor.
    let mut legato = SamplerState::for_source_frames(pcm.len()).unwrap();
    legato.voices = 1;
    legato.v4.voice_mode = VoiceMode::Legato;
    legato.v4.glide_ms = 20.0;
    let (mut pair, views, _) = build_pair(&legato, &pcm, sr);
    let out = render_block(&mut pair, &events, 128, &views);
    // Sample cursor continued monotonically instead of jumping back to pcm[0] (~0.1).
    assert!(out[40][0] > pcm[35] * 0.9);
    let count = pair.active_occurrence_ids(&mut ids).unwrap();
    assert_eq!(&ids[..count], &[2]);

    // Pitch bend range = 12 semitones doubles playback rate at full up-bend.
    let mut bend = SamplerState::for_source_frames(pcm.len()).unwrap();
    bend.v4.pitch_bend_range = 12;
    let (mut pair_bend, views_b, _) = build_pair(&bend, &pcm, sr);
    let bend_events = [
        NativeInstrumentEvent::PitchBend {
            frame_offset: 0,
            value: 8191,
        },
        events[0],
    ];
    let out_bend = render_block(&mut pair_bend, &bend_events, 64, &views_b);
    // At +12 st (2x rate), frame 30 reads near pcm[60].
    assert!((out_bend[30][0] - pcm[60]).abs() < 0.01);
}

#[test]
fn ping_pong_loop_equal_power_crossfade_cubic_interp_and_fades_work() {
    // Ping-Pong bounces 0, 1, 2, 3, 2, 1, 0, 1, 2, 3 cleanly.
    let pcm = [0.0_f32, 0.25, 0.5, 0.75];
    let mut pp = SamplerState::for_source_frames(4).unwrap();
    pp.mode = AuthoredMode::Classic {
        loop_enabled: true,
        loop_region: Region { start: 0, end: 4 },
    };
    pp.v4.loop_mode = LoopMode::PingPong;
    let (mut pair, views, _) = build_pair(&pp, &pcm, 48_000);
    let on = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 127,
    }];
    let out = render_block(&mut pair, &on, 10, &views);
    let expected = [0.0, 0.25, 0.5, 0.75, 0.5, 0.25, 0.0, 0.25, 0.5, 0.75];
    for (actual, exp) in out.iter().zip(expected) {
        assert!(
            (actual[0] - exp).abs() < 1e-6,
            "got {}, exp {exp}",
            actual[0]
        );
    }

    // Equal-power crossfade keeps mid-fade amplitude higher than linear on constant 1.0 -> 0.0 seam.
    let mut xf_pcm = vec![0.0_f32; 16];
    for s in &mut xf_pcm[8..16] {
        *s = 1.0;
    }
    let mut lin = SamplerState::for_source_frames(16).unwrap();
    lin.mode = AuthoredMode::Classic {
        loop_enabled: true,
        loop_region: Region { start: 8, end: 16 },
    };
    lin.loop_crossfade_ms = 4.0 * 1000.0 / 48_000.0;
    let mut eqp = lin.clone();
    eqp.v4.crossfade_law = CrossfadeLaw::EqualPower;
    let (mut p_lin, v_lin, _) = build_pair(&lin, &xf_pcm, 48_000);
    let (mut p_eqp, v_eqp, _) = build_pair(&eqp, &xf_pcm, 48_000);
    let out_lin = render_block(&mut p_lin, &on, 16, &v_lin);
    let out_eqp = render_block(&mut p_eqp, &on, 16, &v_eqp);
    // Mid-crossfade at frame 14 (weight = 0.5): cos(pi/4) ~ 0.707 > 0.5.
    assert!((out_lin[14][0] - 0.5).abs() < 1e-3);
    assert!((out_eqp[14][0] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-3);

    // Cubic Hermite down-pitch matches smooth quadratic curve better than linear.
    let quad: Vec<f32> = (0..16).map(|i| ((i as f32) / 15.0).powi(2)).collect();
    let mut lin_dn = SamplerState::for_source_frames(16).unwrap();
    lin_dn.transpose_semitones = -12.0;
    let mut cub_dn = lin_dn.clone();
    cub_dn.v4.down_pitch_interp = DownPitchInterpolation::CubicHermite;
    let (mut p_ld, v_ld, _) = build_pair(&lin_dn, &quad, 48_000);
    let (mut p_cd, v_cd, _) = build_pair(&cub_dn, &quad, 48_000);
    let out_ld = render_block(&mut p_ld, &on, 20, &v_ld);
    let out_cd = render_block(&mut p_cd, &on, 20, &v_cd);
    // At output frame 11 -> source pos 5.5 -> true quadratic value is (5.5/15)^2.
    let exact = (5.5_f32 / 15.0).powi(2);
    assert!((out_cd[11][0] - exact).abs() < (out_ld[11][0] - exact).abs());

    // Source fade-in and fade-out ramp cleanly from 0 and to 0.
    let dc = vec![1.0_f32; 32];
    let mut faded = SamplerState::for_source_frames(32).unwrap();
    faded.v4.fade_in_ms = 8.0 * 1000.0 / 48_000.0;
    faded.v4.fade_out_ms = 8.0 * 1000.0 / 48_000.0;
    let (mut p_f, v_f, _) = build_pair(&faded, &dc, 48_000);
    let out_f = render_block(&mut p_f, &on, 32, &v_f);
    assert_eq!(out_f[0][0], 0.0);
    assert!((out_f[4][0] - 0.5).abs() < 1e-3);
    assert!((out_f[16][0] - 1.0).abs() < 1e-3);
    assert!(out_f[31][0] < 0.2);
}

#[test]
fn amp_hold_curve_pitch_env_sustain_loop_release_tail_and_lfo_mod_wheel_work() {
    let sr = 48_000_u32;
    let dc = vec![1.0_f32; 4096];
    let on = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 127,
    }];

    // Hold sustains peak 1.0 for 10 frames before exponential decay begins.
    let mut env_s = SamplerState::for_source_frames(dc.len()).unwrap();
    env_s.envelope = Envelope {
        attack_seconds: 0.0,
        decay_seconds: 20.0 / sr as f64,
        sustain: 0.0,
        release_seconds: 0.01,
    };
    env_s.v4.amp_hold_seconds = 10.0 / sr as f64;
    env_s.v4.amp_curve = 0.5;
    let (mut p_e, v_e, _) = build_pair(&env_s, &dc, sr);
    let out_e = render_block(&mut p_e, &on, 35, &v_e);
    assert!((out_e[9][0] - 1.0).abs() < 1e-6);
    // Mid-decay at frame 20 (t = 0.5) with positive curve (exp decay) is below linear 0.5.
    assert!(out_e[20][0] < 0.4);

    // Sustain-loop release tail exits loop after NoteOff and plays post-loop PCM (0.8 vs 0.2).
    let mut tail_pcm = vec![0.2_f32; 64];
    for s in &mut tail_pcm[16..64] {
        *s = 0.8;
    }
    let mut tail_s = SamplerState::for_source_frames(64).unwrap();
    tail_s.mode = AuthoredMode::Classic {
        loop_enabled: true,
        loop_region: Region { start: 0, end: 16 },
    };
    tail_s.envelope.release_seconds = 1.0;
    tail_s.v4.sustain_loop_release_tail = true;
    let (mut p_t, v_t, _) = build_pair(&tail_s, &tail_pcm, sr);
    let tail_events = [
        on[0],
        NativeInstrumentEvent::NoteOff {
            frame_offset: 24,
            occurrence_id: 1,
        },
    ];
    let out_t = render_block(&mut p_t, &tail_events, 48, &v_t);
    assert!((out_t[20][0] - 0.2).abs() < 1e-3);
    assert!(out_t[40][0] > 0.7);

    // LFO amp + Mod Wheel produces clear amplitude modulation when ModWheel is raised.
    let mut lfo_s = SamplerState::for_source_frames(dc.len()).unwrap();
    lfo_s.v4.lfo_rate_hz = 20.0;
    lfo_s.v4.lfo_amp_depth = 0.4;
    lfo_s.v4.mod_wheel_depth = 1.0;
    let (mut p_lfo, v_lfo, _) = build_pair(&lfo_s, &dc, sr);
    let mw_events = [
        NativeInstrumentEvent::Expression {
            frame_offset: 0,
            expression: NativeInstrumentExpression::ModWheel(127),
        },
        on[0],
    ];
    let out_lfo = render_block(&mut p_lfo, &mw_events, 2400, &v_lfo);
    let min_v = out_lfo.iter().map(|f| f[0]).fold(f32::INFINITY, f32::min);
    let max_v = out_lfo
        .iter()
        .map(|f| f[0])
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        max_v - min_v > 0.7,
        "expected strong LFO amp depth, got {min_v}..{max_v}"
    );

    // Pitch envelope accelerates playback initially then returns to 1x.
    let ramp: Vec<f32> = (0..4096).map(|i| i as f32 / 4096.0).collect();
    let mut pe_s = SamplerState::for_source_frames(ramp.len()).unwrap();
    pe_s.v4.pitch_env_semitones = 12.0;
    pe_s.v4.pitch_env_decay_seconds = 100.0 / sr as f64;
    let (mut p_pe, v_pe, _) = build_pair(&pe_s, &ramp, sr);
    let out_pe = render_block(&mut p_pe, &on, 50, &v_pe);
    // Faster than unity rate means frame 20 reads strictly past ramp[25].
    assert!(out_pe[20][0] > ramp[25]);
}

#[test]
fn sample_end_catalog_roundtrip_and_v4_controls_preserve_extent_and_history() {
    let slot = DeviceAssetSlot::new(SOURCE_SLOT).unwrap();
    let asset = DeviceAssetKey::new(11).unwrap();
    let base = SamplerState::for_source_frames(100)
        .unwrap()
        .to_native()
        .unwrap()
        .with_asset_references(vec![DeviceAssetReference { slot, asset }])
        .unwrap();
    assert_eq!(base.state_version(), COMPATIBLE_STATE_VERSION);

    // Trimming SAMPLE_END to 0.5 records source_frames = 100, reads back 0.5, and restores to 100.
    let trimmed = DEFINITION
        .patch_parameter(&base, SAMPLE_END, ParameterValue::Float(0.5))
        .unwrap();
    assert_eq!(trimmed.state_version(), V4_STATE_VERSION);
    assert_eq!(
        DEFINITION.read_parameter(&trimmed, SAMPLE_END).unwrap(),
        ParameterValue::Float(0.5)
    );
    let restored = DEFINITION
        .patch_parameter(&trimmed, SAMPLE_END, ParameterValue::Float(1.0))
        .unwrap();
    assert_eq!(restored.state_version(), COMPATIBLE_STATE_VERSION);
    assert_eq!(
        SamplerState::from_native(&restored).unwrap().region.end,
        100
    );

    // New catalog v4 parameters patch and read cleanly.
    let mut patched = base.clone();
    for (id, val) in [
        (FILTER_CUTOFF, 1500.0_f32),
        (FILTER_RESONANCE, 0.6_f32),
        (LFO_RATE, 3.5_f32),
        (LFO_PITCH, 2.0_f32),
        (LFO_FILTER, 12.0_f32),
        (LFO_AMP, 0.5_f32),
    ] {
        patched = DEFINITION
            .patch_parameter(&patched, id, ParameterValue::Float(val))
            .unwrap();
        assert_eq!(
            DEFINITION.read_parameter(&patched, id).unwrap(),
            ParameterValue::Float(val)
        );
    }

    // Control API read/patch/active and history classifier accept v4 fields.
    assert!(!sampler_parameter_active_on_control(SamplerParameter::FilterCutoffHz, &base).unwrap());
    let with_filter =
        patch_sampler_parameter_on_control(SamplerParameter::FilterMode, &base, 1.0).unwrap();
    assert!(
        sampler_parameter_active_on_control(SamplerParameter::FilterCutoffHz, &with_filter)
            .unwrap()
    );
    let with_cutoff =
        patch_sampler_parameter_on_control(SamplerParameter::FilterCutoffHz, &with_filter, 880.0)
            .unwrap();
    assert_eq!(
        sampler_parameter_value_on_control(SamplerParameter::FilterCutoffHz, &with_cutoff).unwrap(),
        880.0
    );
    assert!(
        crate::device_view::is_sampler_configuration_history_on_control(&base, &with_cutoff)
            .unwrap()
    );
    let (replaced, _) =
        crate::device_view::sampler_replacement_template_on_control(&trimmed, 64).unwrap();
    assert_eq!(
        SamplerState::from_native(&replaced)
            .unwrap()
            .v4
            .source_frames,
        0
    );
}

#[test]
fn verified_finite_resource_flag_gates_control_pcm_rescan() {
    struct VerifiedResources<'a>(DeviceResourceView<'a>, bool);
    impl hex_lattice::DeviceResources for VerifiedResources<'_> {
        fn len(&self) -> usize {
            1
        }
        fn get(&self, index: usize) -> Option<DeviceResourceView<'_>> {
            (index == 0).then_some(self.0)
        }
        fn is_verified_finite(&self, index: usize) -> bool {
            index == 0 && self.1
        }
    }
    let slot = DeviceAssetSlot::new(SOURCE_SLOT).unwrap();
    let asset = DeviceAssetKey::new(99).unwrap();
    let shape = SampleShape::new(4, 48_000, SampleChannels::Mono).unwrap();
    let plan = PreparedSamplerPlan::new(shape, 48_000, Settings::new(Region { start: 0, end: 4 }))
        .unwrap();
    let nan_pcm = [0.0_f32, f32::NAN, 0.0, 0.0];
    let view = DeviceResourceView {
        slot,
        identity: DeviceResourceIdentity {
            asset,
            content: [1; 32],
            derivation_version: 1,
            derivation: [2; 32],
        },
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Mono(&nan_pcm),
    };
    let unverified = VerifiedResources(view, false);
    assert!(plan.bind_source_from_resources(&unverified, 0).is_err());
    let verified = VerifiedResources(view, true);
    assert!(plan.bind_source_from_resources(&verified, 0).is_ok());
}

#[test]
fn polyphonic_playheads_and_instrument_rack_sampler_hosting_work() {
    use hex_lattice::instrument_rack::{
        INSTRUMENT_RACK_STATE_VERSION, INSTRUMENT_RACK_STATE_VERSION_V3, InstrumentRackBranchSpec,
        InstrumentRackDefinition, InstrumentRackOverlapPolicy, InstrumentRackRuntime,
        InstrumentRackSpec, InstrumentRackZone,
    };
    use std::num::NonZeroU64;

    // 1. Polyphonic SamplerRuntime::sample_playheads returns all active voices youngest-first.
    let pcm: Vec<f32> = (0..2048).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
    let s = SamplerState::for_source_frames(pcm.len()).unwrap();
    let (mut pair, view, _) = build_pair(&s, &pcm, 48_000);
    let _ = render_block(
        &mut pair,
        &[NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        }],
        100,
        &view,
    );
    let _ = render_block(
        &mut pair,
        &[NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 2,
            pitch: 64,
            velocity: 100,
        }],
        50,
        &view,
    );
    let mut heads = [hex_lattice::SamplePlayhead {
        frame: 0,
        age: 0,
        pad_note: None,
    }; hex_lattice::PLAYHEAD_SLOTS];
    let (written, voices) = pair.committed_sample_playheads(&mut heads);
    assert_eq!(written, 2);
    assert_eq!(voices, 2);
    assert!(heads[0].age < heads[1].age, "youngest voice must be first");
    assert_eq!(heads[0].age, 50);
    assert_eq!(heads[1].age, 150);

    // 2. Instrument Rack hosts two loaded Samplers with distinct assets (v3 encoding + slot remapping).
    let pcm_a: Vec<f32> = vec![0.4; 512];
    let pcm_b: Vec<f32> = vec![-0.2; 512];
    let slot = DeviceAssetSlot::new(SOURCE_SLOT).unwrap();
    let asset_a = DeviceAssetKey::new(201).unwrap();
    let asset_b = DeviceAssetKey::new(202).unwrap();
    let sampler_a = SamplerState::for_source_frames(pcm_a.len())
        .unwrap()
        .to_native()
        .unwrap()
        .with_asset_references(vec![DeviceAssetReference {
            slot,
            asset: asset_a,
        }])
        .unwrap();
    let sampler_b = SamplerState::for_source_frames(pcm_b.len())
        .unwrap()
        .to_native()
        .unwrap()
        .with_asset_references(vec![DeviceAssetReference {
            slot,
            asset: asset_b,
        }])
        .unwrap();

    let spec = InstrumentRackSpec {
        rack_id: NonZeroU64::new(10).unwrap(),
        overlap_policy: InstrumentRackOverlapPolicy::Layer,
        branches: [
            InstrumentRackBranchSpec {
                branch_id: NonZeroU64::new(11).unwrap(),
                device_id: NonZeroU64::new(12).unwrap(),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: Some(sampler_a),
            },
            InstrumentRackBranchSpec {
                branch_id: NonZeroU64::new(13).unwrap(),
                device_id: NonZeroU64::new(14).unwrap(),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: Some(sampler_b),
            },
        ],
    };
    let encoded = spec.encode_state().unwrap();
    assert_eq!(encoded.state_version(), INSTRUMENT_RACK_STATE_VERSION_V3);
    assert_eq!(encoded.asset_references().len(), 2);
    assert_eq!(InstrumentRackSpec::decode_state(&encoded).unwrap(), spec);

    // Asset-free rack still encodes as v2 for backward compatibility.
    let empty_rack = InstrumentRackSpec {
        rack_id: NonZeroU64::new(20).unwrap(),
        overlap_policy: InstrumentRackOverlapPolicy::Layer,
        branches: [
            InstrumentRackBranchSpec {
                branch_id: NonZeroU64::new(21).unwrap(),
                device_id: NonZeroU64::new(22).unwrap(),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: None,
            },
            InstrumentRackBranchSpec {
                branch_id: NonZeroU64::new(23).unwrap(),
                device_id: NonZeroU64::new(24).unwrap(),
                gain: 1.0,
                bypassed: false,
                zone: InstrumentRackZone::default(),
                state: None,
            },
        ],
    };
    assert_eq!(
        empty_rack.encode_state().unwrap().state_version(),
        INSTRUMENT_RACK_STATE_VERSION
    );

    let views = [
        DeviceResourceView {
            slot: encoded.asset_references()[0].slot,
            identity: DeviceResourceIdentity {
                asset: asset_a,
                content: [1; 32],
                derivation_version: 1,
                derivation: [2; 32],
            },
            sample_rate: 48_000,
            pcm: DeviceResourcePcm::Mono(&pcm_a),
        },
        DeviceResourceView {
            slot: encoded.asset_references()[1].slot,
            identity: DeviceResourceIdentity {
                asset: asset_b,
                content: [3; 32],
                derivation_version: 1,
                derivation: [4; 32],
            },
            sample_rate: 48_000,
            pcm: DeviceResourcePcm::Mono(&pcm_b),
        },
    ];
    let resources = BorrowedDeviceResources(&views);
    let tuning = hex_lattice::TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &resources,
    };
    let children = crate::native_instrument_registry().unwrap();
    let rack_def = InstrumentRackDefinition::new(children).unwrap();
    let prepared = rack_def.prepare_instrument(&encoded, &ctx).unwrap();
    let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
    assert!(
        InstrumentRackRuntime::resource_factory_bytes(
            factory.as_ref(),
            rack_def.resource_factory_inline_bound().unwrap(),
        )
        .is_some()
    );
    let mut rack_pair = NativeInstrumentRuntimePair::new(
        factory.as_ref(),
        NativeInstrumentRuntimeLimits {
            max_pair_bytes: 2 * 1024 * 1024,
            max_events_per_block: 1024,
            max_active_occurrences: 64,
            max_tail_frames: 48_000 * 600,
        },
    )
    .unwrap();
    let mut out = [[0.0_f32; 2]; 32];
    rack_pair.begin_block();
    rack_pair
        .process_block(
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
    rack_pair.commit_block();
    // Both branches sum: 0.4 + (-0.2) = +0.2.
    assert!((out[16][0] - 0.2).abs() < 1e-3, "got {}", out[16][0]);
    let (rack_heads, rack_voices) = rack_pair.committed_sample_playheads(&mut heads);
    assert_eq!(rack_heads, 2);
    assert_eq!(rack_voices, 2);
}
