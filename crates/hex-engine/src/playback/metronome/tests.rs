use super::*;
use crate::playback::Playback;
use crate::{
    PlaybackAction, PlaybackActionError, PlaybackCommand, PreparedRevision, SessionPlayback,
    SessionPlaybackCommand, SineTable,
};
use hex_project::{Meter, MeterPoint, Project, Tempo, TempoMap, TempoPoint};
use std::{collections::BTreeMap, sync::Arc};

fn beat(numerator: u64, denominator: u64) -> BeatTime {
    BeatTime::from_ratio(numerator, denominator).unwrap()
}

#[test]
#[ignore = "manual release timing for active monitor playback"]
fn profile_metronome_mix() {
    let timing =
        PreparedTempoMap::prepare(TempoMap::constant(48_000, Tempo::DEFAULT).unwrap(), 48_000)
            .unwrap();
    let meter = MeterMap::common_time();
    let mut click = Metronome::prepare(48_000, 128).unwrap();
    click.set_settings(MetronomeSettings::new(MetronomeSound::KickHat, 100));
    click.set_enabled(true);
    let mut times = [0; 7];
    for elapsed in &mut times {
        click.reset();
        let start = std::time::Instant::now();
        for block in 0..8192 {
            let mut out = [[0.; 2]; 128];
            click.mix(&timing, &meter, block * 128, None, &mut out);
            std::hint::black_box(&out);
        }
        *elapsed = start.elapsed().as_micros();
    }
    times.sort_unstable();
    eprintln!(
        "8192 blocks of 128 at 48 kHz, median {} µs, runs {times:?}",
        times[3]
    );
}

#[test]
fn low_and_high_are_short_distinct_and_can_coincide_or_rest() {
    let source = revision(None);
    let render = |sound, block| {
        let mut player = playing(Arc::clone(&source));
        player.set_metronome_settings(MetronomeSettings::new(sound, 100));
        render_partitioned(&mut player, 18_000, block)
    };
    let pair = render(MetronomeSound::LowHigh, 63);
    let low = &pair[..160];
    let high = &pair[2000..2160];
    let crossings = |samples: &[Frame]| {
        samples
            .windows(2)
            .filter(|s| s[0][0].is_sign_positive() != s[1][0].is_sign_positive())
            .count()
    };
    assert!(low[0][0] > 0.1 && high[0][0] > 0.1);
    assert!(crossings(low) > 16 && crossings(high) > 2 * crossings(low));
    assert!(pair[160..2000].iter().all(|f| *f == [0.; 2]));
    assert_eq!(pair, render(MetronomeSound::LowHigh, 18_000));
    let pattern = MetronomeSound::Pattern(MetronomePattern::new(1, 8, 0b0101, 0b0110));
    let audio = render(pattern, 113);
    assert_eq!(audio, render(pattern, 1));
    assert_eq!(&audio[..160], low);
    assert_eq!(&audio[2000..2160], high);
    for (i, frame) in audio[4000..4160].iter().enumerate() {
        assert!((frame[0] - (low[i][0] + high[i][0])).abs() < 1e-6);
    }
    // The meter marker starts a fresh 3/8 bar at 6000. The tempo halves at 8000.
    assert_eq!(&audio[6000..6160], low);
    assert_eq!(&audio[6750..6910], high);
    assert!(audio[8000..16000].iter().all(|f| *f == [0.; 2]));
    assert_eq!(&audio[16000..16160], low);
    assert!(
        render(
            MetronomeSound::Pattern(MetronomePattern::new(4, 16, 0, 0)),
            128
        )
        .iter()
        .all(|sample| *sample == [0.; 2])
    );
}

#[test]
fn pattern_is_meter_relative_across_multiple_bars_seek_loop_and_latency() {
    let timing =
        PreparedTempoMap::prepare(TempoMap::constant(8_000, Tempo::DEFAULT).unwrap(), 8_000)
            .unwrap();
    let meter = MeterMap::common_time();
    let mut click = Metronome::prepare(8_000, 37).unwrap();
    click.set_enabled(true);
    let pattern = MetronomePattern::new(2, 3, 0b001, 0b100);
    click.set_settings(MetronomeSettings::new(
        MetronomeSound::Pattern(pattern),
        100,
    ));
    let region = LoopRegion::new(0, 32_409, true).unwrap();
    let mut whole = vec![[0.; 2]; 65_000];
    click.mix(&timing, &meter, 0, Some(region), &mut whole);
    for base in [37, 32_409 + 37] {
        assert_ne!(whole[base], [0.; 2]);
        assert!(
            whole[base + 160..base + 21_333]
                .iter()
                .all(|s| *s == [0.; 2])
        );
        assert_ne!(whole[base + 21_333], [0.; 2]);
        assert_eq!(whole[base + 32_000], whole[base]);
    }
    click.reset();
    let mut after_seek = [[0.; 2]; 480];
    click.mix(&timing, &meter, 21_320, None, &mut after_seek);
    assert_eq!(after_seek, whole[21_320..21_800]);
    assert_eq!(MetronomePattern::new(0, 0, 0, 0).steps(), 1);
    assert_eq!(MetronomePattern::new(255, 255, 0, 0).steps(), 16);
    assert_eq!(MetronomePattern::new(0, 0, 0, 0).bars(), 1);
    assert_eq!(MetronomePattern::new(255, 255, 0, 0).bars(), 4);
}

fn revision(loop_region: Option<LoopRegion>) -> Arc<PreparedRevision> {
    let mut snapshot = Project::new(8_000).unwrap().snapshot();
    snapshot.tempo_points = vec![
        TempoPoint::new(BeatTime::ZERO, Tempo::DEFAULT),
        TempoPoint::new(beat(2, 1), Tempo::new(60_000_000).unwrap()),
    ];
    snapshot.meter_points = vec![
        MeterPoint::new(BeatTime::ZERO, Meter::COMMON_TIME),
        MeterPoint::new(beat(3, 2), Meter::new(3, 8).unwrap()),
    ];
    snapshot.loop_region = loop_region;
    Arc::new(
        PreparedRevision::prepare(
            &Project::from_snapshot(snapshot).unwrap(),
            &BTreeMap::new(),
            Arc::new(SineTable::new()),
            None,
        )
        .unwrap(),
    )
}

fn playing(revision: Arc<PreparedRevision>) -> Playback {
    let mut playback = Playback::from_prepared(revision);
    playback
        .try_apply_action(PlaybackAction::SetMetronome(true))
        .unwrap();
    playback.apply(PlaybackCommand::Play);
    playback
}

fn render_partitioned(playback: &mut Playback, count: usize, block: usize) -> Vec<Frame> {
    let mut output = vec![[0.0; 2]; count];
    for chunk in output.chunks_mut(block) {
        playback.render(chunk).unwrap();
    }
    output
}

#[test]
fn separate_click_matches_direct_mix_across_parts_and_device_insert_fades() {
    let source = revision(None);
    let mut direct = playing(Arc::clone(&source));
    let mut split = playing(source);
    for insert in [false, true, false] {
        for playback in [&mut direct, &mut split] {
            if insert {
                assert!(playback.begin_device_insert_cut());
            } else {
                playback.release_device_insert_cut();
            }
        }
        let mut click = [f32::NAN; 32];
        assert!(split.begin_monitor_click(click.len()));
        let expected = render_partitioned(&mut direct, click.len(), 7);
        assert_eq!(
            render_partitioned(&mut split, click.len(), 7),
            [[0.0; 2]; 32]
        );
        split.finish_monitor_click(&mut click);
        assert_eq!(click.map(|sample| [sample; 2]).as_slice(), expected);
    }
    assert_eq!(
        render_partitioned(&mut split, 128, 128),
        render_partitioned(&mut direct, 128, 128)
    );
}

#[test]
fn tempo_and_meter_clicks_are_finite_accented_and_partition_invariant() {
    let source = revision(None);
    let mut contiguous = playing(Arc::clone(&source));
    let expected = render_partitioned(&mut contiguous, 20_000, 20_000);
    for block in [1, 63, 256, 1_023] {
        assert_eq!(
            render_partitioned(&mut playing(Arc::clone(&source)), 20_000, block),
            expected
        );
    }
    for (frame, amplitude) in [
        (0, 0.16),
        (4_000, 0.10),
        (6_000, 0.16),
        (8_000, 0.10),
        (12_000, 0.10),
        (16_000, 0.16),
    ] {
        assert_eq!(expected[frame], [amplitude; 2]);
        assert_eq!(expected[frame + 160], [0.0; 2]);
    }
    assert!(
        expected
            .iter()
            .flatten()
            .all(|sample| sample.is_finite() && sample.abs() <= 0.16)
    );
}

#[test]
fn off_pause_seek_stop_and_linear_export_have_no_stale_click() {
    let source = revision(None);
    let mut playback = Playback::from_prepared(Arc::clone(&source));
    playback.apply(PlaybackCommand::Play);
    assert_eq!(render_partitioned(&mut playback, 1, 1), vec![[0.0; 2]]);
    playback
        .try_apply_action(PlaybackAction::SetMetronome(true))
        .unwrap();
    playback.apply(PlaybackCommand::Stop);
    playback.apply(PlaybackCommand::Play);
    assert_eq!(render_partitioned(&mut playback, 1, 1), vec![[0.16; 2]]);
    playback.apply(PlaybackCommand::Pause);
    assert_eq!(
        render_partitioned(&mut playback, 400, 63),
        vec![[0.0; 2]; 400]
    );
    playback.apply(PlaybackCommand::PlayFrom(100));
    assert_eq!(
        render_partitioned(&mut playback, 400, 63),
        vec![[0.0; 2]; 400]
    );
    playback.apply(PlaybackCommand::Seek(4_000));
    assert_eq!(render_partitioned(&mut playback, 1, 1), vec![[0.1; 2]]);
    playback
        .try_apply_action(PlaybackAction::SetMetronome(false))
        .unwrap();
    assert_eq!(
        render_partitioned(&mut playback, 400, 63),
        vec![[0.0; 2]; 400]
    );
    let mut export = SessionPlayback::new_linear_arrangement_export(source).unwrap();
    export.apply(SessionPlaybackCommand::Play).unwrap();
    let mut output = vec![[1.0; 2]; 12_000];
    export.render(&mut output).unwrap();
    assert_eq!(output, vec![[0.0; 2]; 12_000]);
}

#[test]
fn loop_wraps_retrigger_from_arrangement_grid_and_cut_tail() {
    let source = revision(Some(LoopRegion::new(0, 4_050, true).unwrap()));
    let mut playback = playing(Arc::clone(&source));
    let expected = render_partitioned(&mut playback, 12_200, 12_200);
    assert_eq!(expected[0], [0.16; 2]);
    assert_eq!(expected[4_000], [0.1; 2]);
    assert_eq!(expected[4_050], [0.16; 2]);
    assert_eq!(expected[8_100], [0.16; 2]);
    for block in [1, 256, 4_049] {
        assert_eq!(
            render_partitioned(&mut playing(Arc::clone(&source)), 12_200, block),
            expected
        );
    }
    let mut seeked = playing(source);
    seeked.apply(PlaybackCommand::Seek(8_100));
    assert_eq!(render_partitioned(&mut seeked, 1, 1), vec![[0.0; 2]]);
    assert_eq!(seeked.position(), 8_101);
    seeked.apply(PlaybackCommand::Seek(12_000));
    assert_eq!(render_partitioned(&mut seeked, 1, 1), vec![[0.1; 2]]);
}

#[test]
fn compatible_revision_handoff_preserves_click_and_new_timing_reanchors() {
    let source = revision(None);
    let mut original = playing(Arc::clone(&source));
    render_partitioned(&mut original, 37, 37);
    let mut replacement = Playback::from_prepared(Arc::clone(&source));
    replacement.try_inherit_runtime_from(&mut original).unwrap();
    assert!(replacement.metronome_enabled());
    assert_eq!(
        render_partitioned(&mut replacement, 200, 63),
        render_partitioned(&mut original, 200, 63)
    );
    let mut snapshot = Project::new(8_000).unwrap().snapshot();
    snapshot.tempo_points = vec![TempoPoint::new(
        BeatTime::ZERO,
        Tempo::new(90_000_000).unwrap(),
    )];
    let changed = Arc::new(
        PreparedRevision::prepare(
            &Project::from_snapshot(snapshot).unwrap(),
            &BTreeMap::new(),
            Arc::new(SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut replacement = Playback::from_prepared(changed);
    replacement.try_inherit_runtime_from(&mut original).unwrap();
    assert!(replacement.metronome_enabled());
    assert_eq!(render_partitioned(&mut replacement, 1, 1), vec![[0.0; 2]]);
}

#[test]
fn supported_rates_and_dense_fractional_meter_markers_terminate() {
    for rate in [8_000, 44_100, 48_000, 192_000] {
        let timing = PreparedTempoMap::prepare(
            TempoMap::constant(rate, Tempo::new(1_000_000_000).unwrap()).unwrap(),
            rate,
        )
        .unwrap();
        let meter = MeterMap::new(
            (0..1_024)
                .map(|raw| MeterPoint::new(BeatTime::from_raw(raw), Meter::new(99, 64).unwrap()))
                .collect(),
        )
        .unwrap();
        let mut metronome = Metronome::prepare(rate, 0).unwrap();
        metronome.set_enabled(true);
        let mut output = vec![[0.0; 2]; rate as usize];
        metronome.mix(&timing, &meter, 0, None, &mut output);
        assert_eq!(output[0], [0.16; 2]);
        assert!(output.iter().flatten().all(|sample| sample.is_finite()));
        metronome.set_settings(MetronomeSettings::new(MetronomeSound::KickHat, 200));
        metronome.reset();
        output.fill([0.0; 2]);
        metronome.mix(&timing, &meter, 0, None, &mut output);
        assert_eq!(output[0], [0.36; 2]);
        assert!(output.iter().flatten().all(|sample| sample.abs() <= 0.36));
    }
    assert!(Metronome::prepare(0, 0).is_err());
    assert!(Metronome::prepare(192_001, 0).is_err());
    let mut legacy = Playback::new(crate::Project::new(8_000, Vec::new()).unwrap());
    assert_eq!(
        legacy.try_apply_action(PlaybackAction::SetMetronome(true)),
        Err(PlaybackActionError::MetronomeUnavailable)
    );
    assert!(
        legacy
            .try_apply_action(PlaybackAction::SetMetronome(false))
            .is_ok()
    );
}

#[test]
fn prepared_toggle_cannot_survive_demotion_to_legacy_or_linear_export() {
    let source = revision(None);
    let old = playing(Arc::clone(&source));
    let mut legacy = Playback::from_shared(Arc::clone(&old.project));
    legacy.inherit_transport(&old).unwrap();
    assert!(!legacy.metronome_enabled());
    assert_eq!(
        legacy.try_apply_action(PlaybackAction::SetMetronome(true)),
        Err(PlaybackActionError::MetronomeUnavailable)
    );
    let mut runtime = SessionPlayback::new_linear_arrangement_export(source).unwrap();
    runtime.apply(SessionPlaybackCommand::Play).unwrap();
    let mut export = Playback::from_arrangement_preroll(runtime).unwrap();
    export.set_metronome_settings(MetronomeSettings::new(MetronomeSound::KickHat, 200));
    export.inherit_transport(&old).unwrap();
    assert!(!export.metronome_enabled());
    assert_eq!(
        export.try_apply_action(PlaybackAction::SetMetronome(true)),
        Err(PlaybackActionError::MetronomeUnavailable)
    );
    assert_eq!(
        render_partitioned(&mut export, 400, 63),
        vec![[0.0; 2]; 400]
    );
}

#[test]
fn page_and_observer_rendering_mix_the_same_monitor_click() {
    struct NoPages;
    impl crate::MediaPages for NoPages {
        fn page(
            &mut self,
            _: crate::StreamSourceKey,
            _: u64,
        ) -> Option<crate::BorrowedMediaPage<'_>> {
            panic!("empty graph requested media")
        }
        fn request_page(&mut self, _: crate::StreamSourceKey, _: u64) {
            panic!("empty graph requested media")
        }
    }
    let source = revision(Some(LoopRegion::new(0, 4_050, true).unwrap()));
    let expected = render_partitioned(&mut playing(Arc::clone(&source)), 12_200, 31);
    for observed in [false, true] {
        let mut playback = playing(Arc::clone(&source));
        let mut output = vec![[0.; 2]; expected.len()];
        for chunk in output.chunks_mut(47) {
            let mut observer = |_: crate::PostNodeIdentity, _: usize, _: &[Frame]| {};
            playback
                .render_with_pages_and_post_node_observer(
                    chunk,
                    &mut NoPages,
                    if observed { Some(&mut observer) } else { None },
                )
                .unwrap();
        }
        assert_eq!(output, expected);
    }
}

#[test]
fn fractional_beat_clicks_stay_clock_locked_through_delayed_loop_wraps() {
    for (rate, bpm) in [(44_100_u32, 137_u64), (48_000, 140), (96_000, 173)] {
        let timing = PreparedTempoMap::prepare(
            TempoMap::constant(rate, Tempo::new((bpm * 1_000_000) as u32).unwrap()).unwrap(),
            rate,
        )
        .unwrap();
        let meter =
            MeterMap::new(vec![MeterPoint::new(BeatTime::ZERO, Meter::COMMON_TIME)]).unwrap();
        // Seek near a distant downbeat. Wrap mid-click, while its head is
        // still in flight through Main, and retrigger on the loop downbeat.
        let frame = |beat: u64| (beat * 60 * u64::from(rate) + bpm / 2) / bpm;
        let start = frame(100_000);
        let end = frame(100_001) + 37;
        let region = LoopRegion::new(start, end, true).unwrap();
        let span = (end - start) as usize;
        let latency = 211;
        for block in [97, 128, 512] {
            let mut click = Metronome::prepare(rate, latency).unwrap();
            click.set_enabled(true);
            let mut audio = vec![[0.0; 2]; span * 3 + latency as usize];
            let mut cursor = start;
            for chunk in audio.chunks_mut(block) {
                click.mix(&timing, &meter, cursor, Some(region), chunk);
                cursor = start + (cursor - start + chunk.len() as u64) % (end - start);
            }
            assert!(audio[..latency as usize].iter().all(|s| *s == [0.0; 2]));
            for cycle in audio[latency as usize..].chunks_exact(span) {
                assert_eq!(cycle[0], [0.16; 2]);
                assert_eq!(cycle[span - 37], [0.10; 2]);
                assert!(
                    cycle[rate as usize / 50..span - 37]
                        .iter()
                        .all(|s| *s == [0.0; 2])
                );
            }
        }
    }
}

#[test]
fn live_volume_slews_and_sound_switches_on_the_next_pulse_across_handoff() {
    let source = revision(None);
    let mut reference = playing(Arc::clone(&source));
    let drums = MetronomeSettings::new(MetronomeSound::KickHat, 100);
    reference.set_metronome_settings(drums);
    let expected = render_partitioned(&mut reference, 4_001, 128);
    let mut first = playing(Arc::clone(&source));
    first.set_metronome_settings(drums);
    render_partitioned(&mut first, 100, 64);
    first.set_metronome_settings(MetronomeSettings::new(MetronomeSound::Click, 0));
    let mut next = Playback::from_prepared(source);
    next.try_inherit_runtime_from(&mut first).unwrap();
    let fade = render_partitioned(&mut next, 200, 17);
    assert!((fade[0][0] - expected[100][0] * 0.975).abs() < 1e-6);
    assert!(fade[41..].iter().all(|f| *f == [0.0; 2]));
    next.set_metronome_settings(MetronomeSettings::new(MetronomeSound::Click, u16::MAX));
    let rest = render_partitioned(&mut next, 3_701, 23);
    assert_eq!(rest[2_000 - 300], [0.0; 2]);
    assert_eq!(rest[4_000 - 300], [0.48; 2]);
}

#[test]
fn sound_and_level_follow_meter_and_tempo_through_main_delay() {
    use MetronomeSound::{Click, KickHat, Wood};
    let timing = PreparedTempoMap::prepare(
        TempoMap::new(
            8_000,
            vec![
                TempoPoint::new(BeatTime::ZERO, Tempo::DEFAULT),
                TempoPoint::new(beat(2, 1), Tempo::new(60_000_000).unwrap()),
            ],
        )
        .unwrap(),
        8_000,
    )
    .unwrap();
    let meter = MeterMap::new(vec![
        MeterPoint::new(BeatTime::ZERO, Meter::COMMON_TIME),
        MeterPoint::new(beat(3, 2), Meter::new(3, 8).unwrap()),
    ])
    .unwrap();
    const DELAY: usize = 37;
    let render = |sound, percent, block| {
        let mut click = Metronome::prepare(8_000, DELAY as u32).unwrap();
        click.set_settings(MetronomeSettings::new(sound, percent));
        click.set_enabled(true);
        let mut output = vec![[0.0; 2]; 17_000];
        for (index, chunk) in output.chunks_mut(block).enumerate() {
            click.mix(&timing, &meter, (index * block) as u64, None, chunk);
        }
        assert!(output[..DELAY].iter().all(|f| *f == [0.0; 2]));
        output.split_off(DELAY)
    };
    let wood = render(Wood, 100, 128);
    let click = render(Click, 100, 128);
    let drums = render(KickHat, 100, 128);
    assert_ne!(&click[..32], &wood[..32]);
    assert!(click[..64].iter().any(|f| f[0] != 0.0));
    assert!(click[80..4_000].iter().all(|f| *f == [0.0; 2]));
    // At 120 bpm, quarter beats become eighths at frame 6000. At frame
    // 8000 the tempo halves. Each hat must divide its local meter beat.
    for frame in [0, 4_000, 6_000, 8_000, 12_000, 16_000] {
        assert!(
            drums[frame + 320..frame + 480]
                .iter()
                .any(|f| f[0].abs() > 0.01)
        );
    }
    assert_eq!(
        drums[5_000], [0.0; 2],
        "no subdivision before the meter marker"
    );
    for frame in [2_000, 7_000, 10_000, 14_000] {
        assert!(drums[frame - 1] == [0.0; 2] && drums[frame] != [0.0; 2]);
        assert!(drums[frame + 640] == [0.0; 2]);
        assert_eq!(wood[frame], [0.0; 2]);
        assert_eq!(click[frame], [0.0; 2]);
    }
    assert!(drums[0][0].abs() > drums[4_000][0].abs());
    for (sound, expected) in [(Wood, wood), (Click, click), (KickHat, drums)] {
        assert_eq!(render(sound, 100, 17_000), expected);
        for percent in [0, 50, 200, 255, 256, 400] {
            let actual = render(sound, percent, 63);
            for (frame, original) in actual.iter().zip(&expected) {
                assert_eq!(*frame, [original[0] * (f32::from(percent) / 100.0); 2]);
                assert!(frame[0].abs() <= 0.2 * (f32::from(percent) / 100.0));
            }
        }
    }
}
