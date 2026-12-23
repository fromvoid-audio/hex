//! Playback continuity across canonical edits to a browser-monitored clip.
use super::*;
use crate::{
    Audio, PreparedRevision, SineTable,
    playback::{Playback, PlaybackCommand},
};
use hex_project::{Command, Created, Editor, ResolvedInputGrid};
use std::{collections::BTreeMap, sync::Arc};

#[test]
fn resizing_a_browser_audition_keeps_its_live_end_and_authored_playback_in_sync() {
    let signal = [0.25, -0.5];
    for (start, original, edited, elapsed) in
        [(512, 2048, 64, 32), (512, 64, 160, 32), (96, 64, 160, 80)]
    {
        let mut editor = Editor::new(hex_project::Project::new(44_100).unwrap(), 4).unwrap();
        let Created::Imported { track, asset, clip } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrackAt {
                    name: "sample".into(),
                    before_track: None,
                    start,
                    path: "sample.wav".into(),
                    source_sample_rate: 44_100,
                    source_frames: 2048,
                    playback_frames: 2048,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("expected import");
        };
        let resize = |duration| {
            Command::from(hex_project::ClipCommand::TrimClip {
                clip,
                start,
                duration,
                source_offset: 0,
                source_length: duration,
            })
        };
        if original < 2048 {
            editor.execute(resize(original)).unwrap();
        }
        let media = BTreeMap::from([(asset, Audio::new(44_100, vec![signal; 2048]).unwrap())]);
        let table = Arc::new(SineTable::new());
        let prepare = |editor: &Editor| {
            Arc::new(
                PreparedRevision::prepare(editor.project(), &media, Arc::clone(&table), None)
                    .unwrap(),
            )
        };
        let initial = prepare(&editor);
        editor.execute(resize(edited)).unwrap();
        let changed = prepare(&editor);
        for block in [1, 128] {
            let mut old = Playback::try_from_prepared_with_session(Arc::clone(&initial)).unwrap();
            old.apply(PlaybackCommand::Play);
            old.render(&mut [[0.0; 2]; 64]).unwrap();
            let mut audition =
                Playback::try_from_prepared_with_session(Arc::clone(&initial)).unwrap();
            audition.arm_browser_audition(
                track,
                start,
                BrowserAuditionTiming {
                    live_paste: None,
                    output_identity: 7,
                    grid: ResolvedInputGrid::off(),
                    transport_epoch: 1,
                },
            );
            audition.bind_browser_audition_transport(7, 1);
            audition
                .try_inherit_runtime_in_control_context(&mut old, Some(1), Some(1))
                .unwrap();
            audition
                .render(&mut vec![[0.0; 2]; elapsed as usize])
                .unwrap();
            let mut trimmed =
                Playback::try_from_prepared_with_session(Arc::clone(&changed)).unwrap();
            trimmed
                .try_inherit_runtime_in_control_context(&mut audition, Some(1), Some(1))
                .unwrap();
            let mut output = vec![[0.0; 2]; 700];
            for chunk in output.chunks_mut(block) {
                trimmed.render(chunk).unwrap();
            }
            for (i, sample) in output.iter().enumerate() {
                let frame = 64 + elapsed + i as u64;
                let live = elapsed < original && frame < 64 + edited;
                // If the original monitor finished within this authored occurrence,
                // that occurrence stays suppressed until it ends, even after extension.
                let authored = start >= 64 + edited && (start..start + edited).contains(&frame);
                assert_eq!(
                    *sample,
                    if live || authored { signal } else { [0.0; 2] },
                    "frame {frame}, gate {original} -> {edited}, block {block}"
                );
            }
        }
    }
}

#[test]
fn rapid_triggers_on_distinct_tracks_suppress_only_the_monitored_occurrences() {
    let mut editor = Editor::new(hex_project::Project::new(44_100).unwrap(), 8).unwrap();
    let table = Arc::new(SineTable::new());
    let mut media = BTreeMap::new();
    let prepare = |editor: &Editor, media: &BTreeMap<_, _>| {
        let revision =
            PreparedRevision::prepare(editor.project(), media, Arc::clone(&table), None).unwrap();
        Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap()
    };
    let import = |editor: &mut Editor, media: &mut BTreeMap<_, _>, start, level| {
        let Created::Imported { asset, track, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrackAt {
                    name: format!("sample {start}"),
                    before_track: editor.project().tracks().first().map(|track| track.id()),
                    start,
                    path: format!("{start}.wav").into(),
                    source_sample_rate: 44_100,
                    source_frames: 1024,
                    playback_frames: 1024,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("expected import");
        };
        media.insert(asset, Audio::new(44_100, vec![[level; 2]; 1024]).unwrap());
        track
    };
    let backing = 0.03125;
    import(&mut editor, &mut media, 0, backing);
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 512,
            enabled: true,
        }))
        .unwrap();
    let mut old = prepare(&editor, &media);
    old.apply(PlaybackCommand::Play);
    old.render(&mut [[0.0; 2]; 64]).unwrap();
    for (start, level) in [(64, 0.125), (96, 0.25), (128, 0.5), (160, 0.0625)] {
        let track = import(&mut editor, &mut media, start, level);
        let mut next = prepare(&editor, &media);
        next.arm_browser_audition(
            track,
            start,
            BrowserAuditionTiming {
                live_paste: None,
                output_identity: 7,
                grid: ResolvedInputGrid::off(),
                transport_epoch: 1,
            },
        );
        next.bind_browser_audition_transport(7, 1);
        next.try_inherit_runtime_in_control_context(&mut old, Some(1), Some(1))
            .unwrap();
        let mut pcm = [[0.0; 2]; 32];
        next.render(&mut pcm).unwrap();
        assert!(
            pcm.iter().all(|sample| *sample == [level + backing; 2]),
            "trigger at {start}, first frame {:?}",
            pcm[0]
        );
        old = next;
    }
    // A replacement at the same authored position can sound immediately.
    let first = editor
        .project()
        .tracks()
        .iter()
        .flat_map(|track| track.clips())
        .find(|clip| clip.start() == 64)
        .unwrap()
        .asset();
    media.insert(
        first,
        Audio::new(44_100, vec![[0.015625; 2]; 1024]).unwrap(),
    );
    let mut replaced = prepare(&editor, &media);
    replaced
        .try_inherit_runtime_in_control_context(&mut old, Some(1), Some(1))
        .unwrap();
    let mut immediate = [[0.0; 2]; 8];
    replaced.render(&mut immediate).unwrap();
    assert_eq!(immediate, [[backing + 0.015625 + 0.0625; 2]; 8]);

    // After wrap, the earlier authored clips are eligible on the new pass.
    let mut across_wrap = [[0.0; 2]; 528];
    replaced.render(&mut across_wrap).unwrap();
    assert_eq!(across_wrap[520], [0.828125 + backing; 2]);
    replaced.apply(PlaybackCommand::Seek(200));
    let mut pcm = [[0.0; 2]; 64];
    replaced.render(&mut pcm).unwrap();
    assert_eq!(pcm, [[0.828125 + backing; 2]; 64]);
}

#[test]
fn future_quantized_audition_keeps_sounding_voice_playing_until_launch_and_suppresses_early_leak() {
    // At 48 kHz and default 120 BPM, a sixteenth note = 6,000 frames (1 beat = 24,000).
    let rate = 48_000_u32;
    let beat_frames = 24_000_u64;
    let grid_step = 6_000_u64;
    let first_len = 8_000_usize;
    let second_len = 2_000_usize;

    // Distinct ramps/levels so we prove sample-0 onset AND zero early cutoff.
    let first_signal = [0.25_f32, -0.25_f32];
    let first_attack = [0.375, -0.375];
    let mut first_pcm = vec![first_signal; first_len];
    first_pcm[0] = first_attack;
    let mut second_pcm = vec![[0.5_f32, 0.5_f32]; second_len];
    second_pcm[0] = [0.75_f32, 0.75_f32]; // unmistakable sample-0 transient

    let mut editor = Editor::new(hex_project::Project::new(rate).unwrap(), 8).unwrap();
    let table = Arc::new(SineTable::new());
    let mut media = BTreeMap::new();
    let Created::Imported {
        track: track_a,
        asset: asset_a,
        ..
    } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrackAt {
                name: "first".into(),
                before_track: None,
                start: 0,
                path: "first.wav".into(),
                source_sample_rate: rate,
                source_frames: first_len as u64,
                playback_frames: first_len as u64,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("expected first import");
    };
    media.insert(asset_a, Audio::new(rate, first_pcm).unwrap());
    let rev_a = Arc::new(
        PreparedRevision::prepare(editor.project(), &media, Arc::clone(&table), None).unwrap(),
    );

    let (_, retrigger) = editor
        .execute_audio_imports_with_warp_prepared(
            vec![Command::from(
                hex_project::ClipCommand::ImportExistingAudio {
                    asset: asset_a,
                    placement: hex_project::ExistingAudioPlacement::Clip {
                        track: track_a,
                        start: 0,
                        overwrite: true,
                    },
                },
            )],
            hex_project::AudioImportWarp::Off,
            |project, _| {
                PreparedRevision::prepare(project, &media, Arc::clone(&table), None).map(Arc::new)
            },
        )
        .unwrap();

    // Second clip placed at frame 0 on track_b (behind the playhead at 5,800!),
    // simulating a backwards-snapped quantized paste while track_a is sounding.
    let Created::Imported {
        track: track_b,
        asset: asset_b,
        ..
    } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrackAt {
                name: "second".into(),
                before_track: None,
                start: 0,
                path: "second.wav".into(),
                source_sample_rate: rate,
                source_frames: second_len as u64,
                playback_frames: second_len as u64,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("expected second import");
    };
    media.insert(asset_b, Audio::new(rate, second_pcm).unwrap());
    let rev_b = Arc::new(
        PreparedRevision::prepare(editor.project(), &media, Arc::clone(&table), None).unwrap(),
    );
    let grid = ResolvedInputGrid::fixed(
        editor.project().meter_map(),
        hex_project::BeatTime::from_raw(hex_project::BeatTime::ONE.raw() / 4),
    )
    .unwrap();
    assert_eq!(
        grid.next_frame(editor.project().tempo_map(), 5_800)
            .unwrap(),
        grid_step
    );
    assert_eq!(
        editor
            .project()
            .tempo_map()
            .beat_to_frame(hex_project::BeatTime::ONE)
            .unwrap(),
        beat_frames
    );

    assert_eq!(
        grid.snap_frame(editor.project().tempo_map(), 2_900)
            .unwrap(),
        0
    );

    for (block, track, revision, install_frame, attack, sustain) in [
        (1, track_b, &rev_b, 5_800, [0.75, 0.75], [0.5, 0.5]),
        (128, track_b, &rev_b, 5_800, [0.75, 0.75], [0.5, 0.5]),
        (1, track_a, &retrigger, 2_900, first_attack, first_signal),
        (128, track_a, &retrigger, 2_900, first_attack, first_signal),
    ] {
        let mut old = Playback::try_from_prepared_with_session(Arc::clone(&rev_a)).unwrap();
        old.apply(PlaybackCommand::Play);
        // Advance 100 frames, then arm first clip immediately (grid off).
        old.render(&mut vec![[0.0; 2]; 100]).unwrap();

        let mut playing_first =
            Playback::try_from_prepared_with_session(Arc::clone(&rev_a)).unwrap();
        playing_first.arm_browser_audition(
            track_a,
            0,
            BrowserAuditionTiming {
                live_paste: None,
                output_identity: 9,
                grid: ResolvedInputGrid::off(),
                transport_epoch: 1,
            },
        );
        playing_first.bind_browser_audition_transport(9, 1);
        playing_first
            .try_inherit_runtime_in_control_context(&mut old, Some(1), Some(1))
            .unwrap();
        // The first voice launched at 100 and will still be sounding at 6,000.
        playing_first
            .render(&mut vec![[0.0; 2]; install_frame - 100])
            .unwrap();

        // Both a different clip and a retrigger of the same occurrence wait for frame 6,000.
        let mut with_pending =
            Playback::try_from_prepared_with_session(Arc::clone(revision)).unwrap();
        with_pending.arm_browser_audition(
            track,
            0,
            BrowserAuditionTiming {
                live_paste: None,
                output_identity: 9,
                grid: grid.clone(),
                transport_epoch: 1,
            },
        );
        with_pending.bind_browser_audition_transport(9, 1);
        with_pending
            .try_inherit_runtime_in_control_context(&mut playing_first, Some(1), Some(1))
            .unwrap();

        let until_launch = grid_step as usize - install_frame;
        let mut out = vec![[0.0; 2]; until_launch + 256];
        for chunk in out.chunks_mut(block) {
            with_pending.render(chunk).unwrap();
        }
        // The previous voice must continue alone until the new quantized onset.
        for (i, &sample) in out[..until_launch].iter().enumerate() {
            assert_eq!(
                sample,
                first_signal,
                "frame {} (block {block}) cut off active voice or leaked pending",
                install_frame + i
            );
        }
        // Frame 6,000: exact sample-0 transient of second voice.
        assert_eq!(
            out[until_launch], attack,
            "frame 6000 (block {block}) must launch second voice from sample 0"
        );
        // Frames 6,001..6,256: second voice continues cleanly without first
        // voice's authored occurrence re-leaking on the same pass.
        for (i, &sample) in out[until_launch + 1..].iter().enumerate() {
            assert_eq!(
                sample,
                sustain,
                "frame {} (block {block}) must play second voice cleanly",
                6_001 + i
            );
        }
    }
}

#[test]
fn replacement_onset_is_found_after_both_overwrite_fragments() {
    let source = Audio::new(48_000, vec![[0.25; 2]; 1024]).unwrap();
    let replacement = Audio::new(48_000, vec![[0.5; 2]; 128]).unwrap();
    let track = Track::new(
        vec![
            Clip::new(source.clone(), 64, 64, false).unwrap(),
            Clip::new(source, 256, 832, false).unwrap(),
            Clip::new(replacement, 128, 128, false).unwrap(),
        ],
        1.0,
        false,
    )
    .unwrap();
    assert_eq!(
        clip_at(&track, 128).map(|(slot, clip)| (slot, clip.index_bounds())),
        Some((2, (128, 256)))
    );
    assert!(clip_at(&track, 129).is_none());
}

#[test]
fn live_v_starts_before_publication_and_hands_off_without_retrigger() {
    let rate = 48_000_u32;

    let first_len = 8_000_usize;
    let first_signal = [0.25_f32, -0.25_f32];
    let first_attack = [0.375, -0.375];
    let mut first_pcm = vec![first_signal; first_len];
    first_pcm[0] = first_attack;
    let mut editor = Editor::new(hex_project::Project::new(rate).unwrap(), 8).unwrap();
    let table = Arc::new(SineTable::new());
    let mut media = BTreeMap::new();
    let Created::Imported {
        track: track_a,
        asset: asset_a,
        ..
    } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrackAt {
                name: "first".into(),
                before_track: None,
                start: 0,
                path: "first.wav".into(),
                source_sample_rate: rate,
                source_frames: first_len as u64,
                playback_frames: first_len as u64,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("expected first import");
    };
    media.insert(asset_a, Audio::new(rate, first_pcm).unwrap());
    let rev_a = Arc::new(
        PreparedRevision::prepare(editor.project(), &media, Arc::clone(&table), None).unwrap(),
    );

    let (_, retrigger) = editor
        .execute_audio_imports_with_warp_prepared(
            vec![Command::from(
                hex_project::ClipCommand::ImportExistingAudio {
                    asset: asset_a,
                    placement: hex_project::ExistingAudioPlacement::Clip {
                        track: track_a,
                        start: 0,
                        overwrite: true,
                    },
                },
            )],
            hex_project::AudioImportWarp::Off,
            |project, _| {
                PreparedRevision::prepare(project, &media, Arc::clone(&table), None).map(Arc::new)
            },
        )
        .unwrap();

    for delay in [0, 31] {
        let mut old = Playback::try_from_prepared_with_session(Arc::clone(&rev_a)).unwrap();
        old.apply(PlaybackCommand::Play);
        old.render(&mut [[0.0; 2]; 128]).unwrap();
        assert!(old.trigger_live_paste(LivePaste {
            source_track: track_a,
            track: track_a,
            source_start: 0,
            start: 0,
            launch_frame: 128 + delay as u64,
            pcm_identity: media[&asset_a].frames().as_ptr().addr(),
        }));
        let mut before = [[0.0; 2]; 128];
        ONSET_SEARCHES.set(0);
        old.render(&mut before).unwrap();
        let early_searches = ONSET_SEARCHES.get();
        assert_eq!(before[delay], first_attack);
        assert!(
            before
                .iter()
                .enumerate()
                .all(|(i, f)| i == delay || *f == first_signal)
        );
        let mut next = Playback::try_from_prepared_with_session(Arc::clone(&retrigger)).unwrap();
        next.arm_browser_audition(
            track_a,
            0,
            BrowserAuditionTiming {
                live_paste: None,
                grid: ResolvedInputGrid::off(),
                output_identity: 7,
                transport_epoch: 1,
            },
        );
        next.bind_browser_audition_transport(7, 1);
        next.try_inherit_runtime_in_control_context(&mut old, Some(1), Some(1))
            .unwrap();
        let mut after = [[0.0; 2]; 128];
        ONSET_SEARCHES.set(0);
        for _ in 0..32 {
            next.render(&mut after).unwrap();
            assert!(after.iter().all(|f| *f == first_signal));
        }
        assert_eq!((early_searches, ONSET_SEARCHES.get()), (0, 0));
    }
}
