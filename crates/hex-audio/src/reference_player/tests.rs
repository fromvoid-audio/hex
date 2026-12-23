use super::*;
use hex_engine::{Audio, Frame};
use std::sync::Arc;

fn constant_audio(rate: u32, sample: Frame, frames: usize) -> Arc<Audio> {
    Arc::new(Audio::new(rate, vec![sample; frames]).unwrap())
}

#[test]
fn constructor_storage_quote_matches_callback_storage() {
    let (_control, callback) = channel(48_000);
    let storage = callback.constructor_channel_storage().unwrap();
    assert_eq!(Some(storage.data_bytes), constructor_storage_quote());
    assert_eq!((storage.shared_groups, storage.shared_handles), (3, 6));
}

#[test]
fn play_pause_seek_loop_wrap_and_gain_slew() {
    let rate = 8_000;
    let (mut control, mut callback) = channel(rate);

    // Rejects mismatched rate, bad gains, bad loop bounds, and commands before load.
    assert!(control.load(constant_audio(44_100, [0.5; 2], 64)).is_err());
    for bad_gain in [-0.01, f32::NAN, f32::INFINITY, 4.01] {
        assert!(control.set_gain(bad_gain).is_err());
    }
    assert!(control.set_loop(true, 100, 100).is_err());
    assert!(control.set_loop(true, 200, 100).is_err());
    assert!(control.set_playing(true).is_err());
    assert!(control.set_monitor(true).is_err());

    // Build a 1000-frame ramp so exact positions are verifiable.
    let ramp: Vec<Frame> = (0..1000)
        .map(|i| {
            let v = (i as f32 + 1.0) / 1000.0;
            [v, -v]
        })
        .collect();
    let gen1 = control
        .load(Arc::new(Audio::new(rate, ramp).unwrap()))
        .unwrap();
    assert_eq!(gen1, 1);
    assert!(control.snapshot().loaded);
    assert!(!control.snapshot().playing);

    callback.begin_block(false);
    control.set_playing(true).unwrap();

    // Render 64 frames (~8 ms at 8 kHz, well past ~3 ms micro-fade).
    let mut out = [[0.0; 2]; 64];
    let mut ref_buf = [[0.0; 2]; 64];
    assert!(callback.render_and_mix(&mut out, &mut ref_buf));
    // Micro-fade avoids a full jump on frame 0 and reaches exact value by frame 63.
    assert!(ref_buf[0][0].abs() < 0.002);
    assert!((ref_buf[63][0] - 64.0 / 1000.0).abs() < 1e-6);
    assert_eq!(control.snapshot().position, 64);

    // Instant seek updates snapshot immediately before the callback runs.
    control.seek(500).unwrap();
    assert_eq!(control.snapshot().position, 500);
    assert!(callback.render_and_mix(&mut out, &mut ref_buf));
    assert_eq!(control.snapshot().position, 564);
    assert!((ref_buf[63][0] - 564.0 / 1000.0).abs() < 1e-6);

    // Configure loop [100, 200), seek to 180, render 64 frames -> wraps to 100 + 44 = 144.
    control.set_loop(true, 100, 200).unwrap();
    control.seek(180).unwrap();
    assert!(callback.render_and_mix(&mut out, &mut ref_buf));
    assert_eq!(control.snapshot().position, 144);
    // Steady-state sample at end of block matches frame 143 (value 144 / 1000).
    assert!((ref_buf[63][0] - 144.0 / 1000.0).abs() < 1e-5);

    // Gain trim slew to +6 dB (linear 2.0).
    control.set_gain(2.0).unwrap();
    let mut out_gain = [[0.0; 2]; 128];
    let mut ref_gain = [[0.0; 2]; 128];
    assert!(callback.render_and_mix(&mut out_gain, &mut ref_gain));
    // After ~16 ms at 8 kHz, gain slew (5 ms/unit) has settled to 2.0.
    let end_pos = control.snapshot().position as usize;
    let expected = (end_pos as f32 / 1000.0) * 2.0;
    assert!((ref_gain[127][0] - expected).abs() < 1e-5);

    // Disable loop, seek near EOF (980), render 64 frames -> stops at 1000 cleanly.
    control.set_loop(false, 0, 0).unwrap();
    control.seek(980).unwrap();
    assert!(callback.render_and_mix(&mut out, &mut ref_buf));
    assert_eq!(control.snapshot().position, 1000);
    assert!(!control.snapshot().playing);

    // Pressing play at EOF auto-rewinds to 0.
    control.set_playing(true).unwrap();
    assert_eq!(control.snapshot().position, 0);
    assert!(control.snapshot().playing);

    // Pause freezes position and fades out to silence.
    assert!(callback.render_and_mix(&mut out, &mut ref_buf));
    let paused_at = control.snapshot().position;
    control.set_playing(false).unwrap();
    let _ = callback.render_and_mix(&mut out, &mut ref_buf);
    assert_eq!(control.snapshot().position, paused_at);
    assert_eq!(ref_buf[63], [0.0; 2]);
}

#[test]
fn ab_monitor_crossfade_preserves_mix_and_reclaims_pcm_on_control() {
    let rate = 8_000;
    let (mut control, mut callback) = channel(rate);
    let audio = constant_audio(rate, [0.75, 0.5], 512);
    let weak = Arc::downgrade(&audio);
    control.load(audio).unwrap();
    callback.begin_block(false);
    control.set_playing(true).unwrap();

    // Warm past initial play micro-fade while monitoring mix (false).
    let mut out = [[0.25, -0.25]; 64];
    let mut ref_buf = [[0.0; 2]; 64];
    assert!(callback.render_and_mix(&mut out, &mut ref_buf));
    // Project output is bit-for-bit untouched while monitoring mix.
    assert_eq!(out, [[0.25, -0.25]; 64]);
    assert_eq!(ref_buf[63], [0.75, 0.5]);

    // Switch A/B monitor to reference -> smooth ~5 ms crossfade (40 frames at 8 kHz).
    control.set_monitor(true).unwrap();
    let mut out = [[0.25, -0.25]; 64];
    assert!(callback.render_and_mix(&mut out, &mut ref_buf));
    let mut max_jump = 0.0_f32;
    let mut prev = 0.25_f32;
    for frame in &out {
        max_jump = max_jump.max((frame[0] - prev).abs());
        prev = frame[0];
    }
    // 5 ms crossfade of 0.5 delta across 40 samples -> ~0.0125 max step per sample.
    assert!(
        max_jump < 0.02,
        "expected smooth crossfade, max_jump={max_jump}"
    );
    assert_eq!(out[63], [0.75, 0.5]);

    // Switch back to project mix -> smooth crossfade back to [0.25, -0.25].
    control.set_monitor(false).unwrap();
    let mut out = [[0.25, -0.25]; 64];
    assert!(callback.render_and_mix(&mut out, &mut ref_buf));
    assert_eq!(out[63], [0.25, -0.25]);

    // Clear retires PCM via ring; audio is NOT dropped on the callback thread.
    control.clear();
    callback.begin_block(false);
    assert!(weak.upgrade().is_some(), "callback must never drop PCM");
    control.reclaim();
    assert!(weak.upgrade().is_none(), "control must reclaim retired PCM");
}

#[test]
fn spectrum_listening_filters_both_sources_and_preserves_analysis() {
    let rate = 48_000;
    let (mut control, mut callback) = channel(rate);
    let tones: Vec<Frame> = (0..4800)
        .map(|i| {
            let t = std::f32::consts::TAU * i as f32 / rate as f32;
            [(120.0 * t).sin(), (8000.0 * t).sin()]
        })
        .collect();
    let mut output = tones.clone();
    let mut scratch = vec![[0.0; 2]; tones.len()];
    let peak = |frames: &[Frame], channel: usize| {
        frames[2400..]
            .iter()
            .map(|f| f[channel].abs())
            .fold(0.0, f32::max)
    };
    control.set_monitor_band(MonitorBand::Low).unwrap();
    callback.begin_block(false);
    callback.render_and_mix(&mut output, &mut scratch);
    assert!(peak(&output, 0) > 0.9 && peak(&output, 1) < 0.01);
    let response = MonitorBand::Low.response_db(rate);
    // Compare settled sine amplitude with the display transfer function.
    assert!((response(120.0) - 20.0 * peak(&output, 0).log10()).abs() < 0.01);
    assert!((response(250.0) + 3.01).abs() < 0.02);
    assert!(response(8000.0) < -90.0);
    assert_eq!(MonitorBand::Full.response_db(rate)(120.0), 0.0);
    assert!(MonitorBand::High.response_db(8000)(3500.0) < -100.0);
    let custom = MonitorSelection::new(MonitorBand::Low, Some(3500), Some(15000)).unwrap();
    control.set_monitor_selection(custom).unwrap();
    assert_eq!(control.snapshot().monitor, custom);
    output.copy_from_slice(&tones);
    callback.render_and_mix(&mut output, &mut scratch);
    // Six samples per cycle can miss the 8 kHz peak. Compare energy over whole cycles.
    let energy = |frames: &[Frame]| {
        frames[2400..]
            .iter()
            .map(|frame| frame[1].powi(2))
            .sum::<f32>()
    };
    let gain_db = 10.0 * (energy(&output) / energy(&tones)).log10();
    assert!(peak(&output, 0) < 0.01 && gain_db > -0.1);
    assert!((custom.response_db(rate)(8000.0) - gain_db).abs() < 0.01);
    control.set_monitor_band(MonitorBand::Low).unwrap();
    let reference: Vec<Frame> = tones.iter().map(|f| [f[1], f[0]]).collect();
    control
        .load(Arc::new(Audio::new(rate, reference.clone()).unwrap()))
        .unwrap();
    control.set_playing(true).unwrap();
    control.set_monitor(true).unwrap();
    callback.begin_block(false);
    output.copy_from_slice(&tones);
    callback.render_and_mix(&mut output, &mut scratch);
    assert!(peak(&output, 0) < 0.01 && peak(&output, 1) > 0.9);
    assert_eq!(scratch[2400..], reference[2400..]);
    let both = MonitorSelection::from(MonitorBand::Low).toggle(MonitorBand::High);
    control.set_monitor_selection(both).unwrap();
    control.seek(0).unwrap();
    control.set_playing(true).unwrap();
    output.copy_from_slice(&tones);
    callback.begin_block(false);
    callback.render_and_mix(&mut output, &mut scratch);
    assert!(peak(&output, 0) > 0.8 && peak(&output, 1) > 0.9);
    assert_eq!(scratch[2400..], reference[2400..]);
    control.set_monitor(false).unwrap();
    control.set_monitor_band(MonitorBand::Full).unwrap();
    output.copy_from_slice(&tones);
    callback.begin_block(false);
    callback.render_and_mix(&mut output, &mut scratch);
    assert_eq!(output[2400..], tones[2400..]);
}

#[test]
fn listening_edges_preserve_preset_identity_and_reject_invalid_ranges() {
    for band in [MonitorBand::Sub, MonitorBand::High] {
        let custom = MonitorSelection::new(band, Some(40), Some(9000)).unwrap();
        assert!(custom.modified());
        assert_eq!(custom.band(), band);
        let (low, high) = MonitorSelection::from(band).cutoffs_hz();
        assert!(!MonitorSelection::new(band, low, high).unwrap().modified());
    }
    for (low, high) in [(19, 60), (40, 0), (200, 200), (901, 900), (500, 20_001)] {
        assert!(MonitorSelection::new(MonitorBand::Low, Some(low), Some(high)).is_err());
    }
}

#[test]
fn spectrum_listening_bands_follow_device_rate_and_switch_smoothly() {
    for rate in [44_100, 96_000] {
        let (control, mut callback) = channel(rate);
        for (band, pass, reject) in [
            (MonitorBand::Sub, 30.0, 240.0),
            (MonitorBand::Low, 120.0, 1500.0),
            (MonitorBand::Mid, 800.0, 50.0),
            (MonitorBand::Presence, 3500.0, 300.0),
            (MonitorBand::High, 10000.0, 1000.0),
        ] {
            control.set_monitor_band(band).unwrap();
            let mut frames: Vec<Frame> = (0..rate / 10)
                .map(|i| {
                    let t = std::f32::consts::TAU * i as f32 / rate as f32;
                    [(pass * t).sin(), (reject * t).sin()]
                })
                .collect();
            for chunk in frames.chunks_mut(127) {
                callback.render_and_mix(chunk, &mut [[0.0; 2]; 127]);
            }
            let tail = &frames[frames.len() / 2..];
            assert!(tail.iter().any(|f| f[0].abs() > 0.9), "{rate} {band:?}");
            assert!(tail.iter().all(|f| f[1].abs() < 0.02), "{rate} {band:?}");
        }
        callback.invalidate_on_fault();
        assert_eq!(control.snapshot().monitor.band(), MonitorBand::Full);
        let mut frame = [[0.5; 2]];
        control.set_monitor_band(MonitorBand::High).unwrap();
        callback.render_and_mix(&mut frame, &mut [[0.0; 2]]);
        assert!((frame[0][0] - 0.5).abs() < 0.005);
    }
}

#[cfg(feature = "allocation-probe")]
#[test]
fn spectrum_listening_switches_without_callback_allocation_or_release() {
    let (control, mut callback) = channel(48_000);
    let mut frames = [[0.25; 2]; 128];
    let mut scratch = [[0.0; 2]; 128];
    for band in [
        MonitorBand::Low,
        MonitorBand::Mid,
        MonitorBand::High,
        MonitorBand::Full,
    ] {
        control.set_monitor_band(band).unwrap();
        if band == MonitorBand::Low {
            control
                .set_monitor_selection(MonitorSelection::new(band, Some(90), Some(700)).unwrap())
                .unwrap();
        }
        if band == MonitorBand::High {
            control
                .set_monitor_selection(
                    MonitorSelection::from(MonitorBand::Sub)
                        .toggle(MonitorBand::Mid)
                        .toggle(MonitorBand::High),
                )
                .unwrap();
        }
        let usage = allocation_counter::measure(|| {
            for _ in 0..5 {
                callback.render_and_mix(&mut frames, &mut scratch);
            }
        });
        assert_eq!(
            (
                usage.count_total,
                usage.bytes_total,
                usage.count_current,
                usage.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
}

#[test]
fn combined_monitor_bands_merge_neighbors_and_match_the_rendered_sum() {
    use MonitorBand::*;
    let rate = 48_000;
    let (control, mut callback) = channel(rate);
    let adjacent = MonitorSelection::from(Presence).toggle(High);
    assert!(adjacent.contains(Presence) && adjacent.contains(High));
    assert_eq!(adjacent.cutoffs_hz(), (Some(2000), None));
    assert!(adjacent.response_db(rate)(6000.) > -0.01);
    assert_eq!(adjacent.toggle(Presence), High.into());
    assert_eq!(adjacent.toggle(Full), Full.into());
    let edited = adjacent.with_cutoffs(Some(1500), Some(15000)).unwrap();
    assert!(edited.modified());
    assert_eq!(edited.toggle(High), adjacent);
    let split = MonitorSelection::from(Sub).toggle(Mid).toggle(High);
    control.set_monitor_selection(split).unwrap();
    assert_eq!(control.snapshot().monitor, split);
    let response = split.response_db(rate);
    for (hz, pass) in [
        (30., true),
        (120., false),
        (800., true),
        (3500., false),
        (10000., true),
    ] {
        let mut frames: Vec<Frame> = (0..9600)
            .map(|i| {
                let t = std::f64::consts::TAU * hz * i as f64 / rate as f64;
                [t.sin() as f32; 2]
            })
            .collect();
        for block in frames.chunks_mut(128) {
            callback.render_and_mix(block, &mut [[0.; 2]; 128]);
        }
        let power = frames[4800..].iter().map(|f| f[0].powi(2)).sum::<f32>() / 2400.;
        let db = 10. * power.log10();
        assert!(if pass { db > -1. } else { db < -14. }, "{hz}: {db}");
        assert!(
            (response(hz) - db).abs() < 0.05,
            "{hz}: {db} vs {}",
            response(hz)
        );
    }
}

#[test]
fn one_frame_loop_follows_gain_instead_of_holding_the_previous_sample() {
    for block in [1, 64] {
        let (mut control, mut callback) = channel(8_000);
        let sample = [0.5, -0.25];
        control.load(constant_audio(8_000, sample, 128)).unwrap();
        control.set_playing(true).unwrap();
        let mut render = || {
            let mut out = [[0.0; 2]; 64];
            let mut reference = out;
            for (output, scratch) in out.chunks_mut(block).zip(reference.chunks_mut(block)) {
                callback.begin_block(false);
                assert!(callback.render_and_mix(output, scratch));
            }
            reference
        };
        assert_eq!(render()[63], sample);
        control.set_loop(true, 63, 64).unwrap();
        control.set_gain(0.0).unwrap();
        #[cfg(feature = "allocation-probe")]
        let muted = {
            let mut frames = [[0.0; 2]; 64];
            let usage = allocation_counter::measure(|| frames = render());
            assert_eq!((usage.count_total, usage.bytes_total), (0, 0));
            assert_eq!((usage.count_current, usage.bytes_current), (0, 0));
            frames
        };
        #[cfg(not(feature = "allocation-probe"))]
        let muted = render();
        assert!(muted[0][0] > 0.4);
        assert_eq!(muted[63], [0.0; 2]);
        control.set_gain(1.0).unwrap();
        assert_eq!(render()[63], sample);
    }
}
