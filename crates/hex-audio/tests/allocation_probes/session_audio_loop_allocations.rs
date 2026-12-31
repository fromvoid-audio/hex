//! Loop launch, dense wrapping and stop through the real prepared callback.
use allocation_counter::measure;
use hex_audio::prepared;
use hex_devices::SineTable;
use hex_engine::{
    Audio, LaunchQuantization, PreparedRevision, SessionPlaybackCommand, playback::Playback,
};
use hex_project::{
    ClipCommand, ClipFollowAction, ClipFollowTarget, Command, Created, Editor, Project,
    SessionAudioLoop, TrackCommand,
};
use std::{collections::BTreeMap, sync::Arc};
#[test]
fn console_audio_loop_launch_wrap_and_stop_have_no_callback_allocation_or_drop() {
    for (first, last, placement, edited) in [
        (7, 13, false, false),
        (7, 8, false, false),
        (3, 9, true, false),
        (7, 8, false, true),
    ] {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Asset(asset) = editor
            .execute(Command::from(hex_project::ClipCommand::AddAsset {
                path: "memory/cycle.wav".into(),
                sample_rate: 48_000,
                frames: 32,
            }))
            .unwrap()
        else {
            panic!("asset")
        };
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "audio".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Scene(scene) = editor
            .execute(Command::from(hex_project::ClipCommand::AddScene {
                name: "cycle".into(),
            }))
            .unwrap()
        else {
            panic!("scene")
        };
        let Created::SessionClip(clip) = editor
            .execute(Command::from(
                hex_project::ClipCommand::CreateSessionAudioClip {
                    track,
                    scene,
                    name: "intro and cycle".into(),
                    asset,
                    source_start: 3,
                    source_end: 29,
                },
            ))
            .unwrap()
        else {
            panic!("clip")
        };
        editor
            .execute(Command::from(
                hex_project::ClipCommand::SetSessionAudioClipLoop {
                    clip,
                    loop_range: Some(SessionAudioLoop::new(first, last).unwrap()),
                },
            ))
            .unwrap();
        if edited {
            editor
                .execute(
                    ClipCommand::EditAudioEvents {
                        clip,
                        operation: hex_project::AudioEventEdit::Split { at: 2 },
                    }
                    .into(),
                )
                .unwrap();
        }
        let project = if placement {
            let mut image = editor.project().snapshot();
            image.session.cells[0].content =
                hex_project::SessionCellContentSnapshot::AudioPlacement(Box::new(
                    hex_project::ClipSnapshot {
                        id: clip.value(),
                        name: "repeated placement".into(),
                        active: true,
                        flavor: Default::default(),
                        asset: asset.value(),
                        start: 127,
                        duration: 512,
                        source_offset: first,
                        source_length: last - first,
                        looping: true,
                        source_phase: 0,
                        edit: None,
                        fade: hex_project::ClipFade::neutral(512).unwrap(),
                        gain: hex_project::ClipGain::UNITY,
                    },
                ));
            Project::from_snapshot(image).unwrap()
        } else {
            editor.project().clone()
        };
        let pcm: Vec<_> = (0..32)
            .map(|i| [i as f32 / 64.0, -(i as f32) / 64.0])
            .collect();
        let media = BTreeMap::from([(asset, Audio::new(48_000, pcm.clone()).unwrap())]);
        let revision = Arc::new(
            PreparedRevision::prepare(&project, &media, Arc::new(SineTable::new()), None).unwrap(),
        );
        let (mut control, mut callback) = prepared::channel(48_000).unwrap();
        control
            .publish(Playback::try_from_prepared_with_session(revision).unwrap())
            .unwrap();
        control
            .launch_and_play_with_ticket(SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
        let mut output = [[0.0; 2]; 17];
        for block in 0..8 {
            let measured = measure(|| {
                callback.begin_block();
                callback.render(&mut output).unwrap();
            });
            assert_eq!(
                (
                    measured.count_total,
                    measured.bytes_total,
                    measured.count_current,
                    measured.bytes_current
                ),
                (0, 0, 0, 0)
            );
            for (offset, frame) in output.iter().enumerate() {
                let elapsed = block * 17 + offset as u64;
                let source = if elapsed < last - 3 {
                    3 + elapsed
                } else {
                    first + (elapsed - (last - 3)) % (last - first)
                };
                assert_eq!(*frame, pcm[source as usize]);
            }
        }
        control
            .session_command_with_ticket(SessionPlaybackCommand::Stop)
            .unwrap();
        let measured = measure(|| {
            // The queued Stop fades over 128 frames, ending in the eighth
            // 17-frame block; the ninth is silent (#4151).
            for _ in 0..9 {
                callback.begin_block();
                callback.render(&mut output).unwrap();
            }
        });
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0)
        );
        assert_eq!(output, [[0.0; 2]; 17]);
        control.request_shutdown();
        callback.begin_block();
        control.reclaim();
    }
}

#[test]
fn a_console_clip_starts_the_next_one_without_callback_allocation_or_drop() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut run = |command: Command| editor.execute(command).unwrap();
    let Created::Track(track) = run(Command::from(TrackCommand::AddTrack {
        name: "audio".into(),
    })) else {
        panic!("track")
    };
    let mut media = BTreeMap::new();
    let clips = [(0.25, 40), (0.5, 32)].map(|(level, frames)| {
        let Created::Asset(asset) = run(Command::from(ClipCommand::AddAsset {
            path: format!("memory/{level}.wav").into(),
            sample_rate: 48_000,
            frames,
        })) else {
            panic!("asset")
        };
        let pcm = vec![[level; 2]; frames as usize];
        media.insert(asset, Audio::new(48_000, pcm).unwrap());
        let Created::Scene(scene) = run(Command::from(ClipCommand::AddScene {
            name: "scene".into(),
        })) else {
            panic!("scene")
        };
        let Created::SessionClip(clip) = run(Command::from(ClipCommand::CreateSessionAudioClip {
            track,
            scene,
            name: "clip".into(),
            asset,
            source_start: 0,
            source_end: frames,
        })) else {
            panic!("clip")
        };
        run(Command::from(ClipCommand::SetSessionAudioClipLoop {
            clip,
            loop_range: Some(SessionAudioLoop::new(0, frames).unwrap()),
        }));
        clip
    });
    run(Command::from(ClipCommand::SetClipFollowAction {
        clip: clips[0],
        action: Some(ClipFollowAction::new(2, ClipFollowTarget::Next).unwrap()),
    }));
    // The next clip picks from a pool that holds only itself. Its passes are
    // shorter than a fade, so it starts again when the last fade has ended.
    run(Command::from(ClipCommand::SetClipFollowAction {
        clip: clips[1],
        action: Some(ClipFollowAction::new(1, ClipFollowTarget::Pool { repeat: true }).unwrap()),
    }));
    let revision = Arc::new(
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap(),
    );
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
    control
        .publish(Playback::try_from_prepared_with_session(revision).unwrap())
        .unwrap();
    control
        .launch_and_play_with_ticket(SessionPlaybackCommand::LaunchClip {
            clip: clips[0],
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    let mut output = [[0.0; 2]; 17];
    // Two passes of 40 frames end inside the fifth block.
    for block in 0..24 {
        let measured = measure(|| {
            callback.begin_block();
            callback.render(&mut output).unwrap();
        });
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0),
            "block {block}"
        );
        if block < 4 {
            assert_eq!(output, [[0.25; 2]; 17], "block {block}");
        }
    }
    let plays = |frame: &[f32; 2]| (0.5..=1.0).contains(&frame[0]);
    assert!(output.iter().all(plays), "the next clip plays: {output:?}");
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[test]
fn a_scene_that_recalls_and_morphs_values_allocates_nothing_on_callback() {
    use hex_devices::utility::{UTILITY_DEFINITION, parameter};
    use hex_lattice_contract::NativeDeviceMetadata;
    use hex_project::{DeviceAutomationTarget, SceneRecallTarget, SceneRecallValue};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let mut run = |command: Command| editor.execute(command).unwrap();
    let Created::Track(track) = run(Command::from(TrackCommand::AddTrack {
        name: "audio".into(),
    })) else {
        panic!("track")
    };
    let Created::Device(device) = run(Command::from(hex_project::DeviceCommand::InsertDevice {
        track,
        before: None,
        state: UTILITY_DEFINITION.default_state().unwrap(),
    })) else {
        panic!("device")
    };
    let Created::Asset(asset) = run(Command::from(ClipCommand::AddAsset {
        path: "memory/tone.wav".into(),
        sample_rate: 48_000,
        frames: 480,
    })) else {
        panic!("asset")
    };
    let media = BTreeMap::from([(asset, Audio::new(48_000, vec![[0.5; 2]; 480]).unwrap())]);
    let targets = [
        SceneRecallTarget::Gain(track),
        SceneRecallTarget::Mute(track),
        SceneRecallTarget::Device(device, DeviceAutomationTarget::HostOutputGain),
        SceneRecallTarget::Device(device, DeviceAutomationTarget::Parameter(parameter::GAIN)),
    ];
    // At once, over a bar, then back from the middle of that bar.
    let scenes = [(0, 0.5), (1, 0.1), (1, 0.4)].map(|(morph_bars, value)| {
        let Created::Scene(scene) = run(Command::from(ClipCommand::AddScene {
            name: "scene".into(),
        })) else {
            panic!("scene")
        };
        let Created::SessionClip(clip) = run(Command::from(ClipCommand::CreateSessionAudioClip {
            track,
            scene,
            name: "tone".into(),
            asset,
            source_start: 0,
            source_end: 480,
        })) else {
            panic!("clip")
        };
        run(Command::from(ClipCommand::SetSessionAudioClipLoop {
            clip,
            loop_range: Some(SessionAudioLoop::new(0, 480).unwrap()),
        }));
        let values = targets.map(|target| {
            let mute = matches!(target, SceneRecallTarget::Mute(_));
            let value = if mute { 0.0 } else { value };
            SceneRecallValue { target, value }
        });
        run(Command::from(ClipCommand::SetSceneRecall {
            scene,
            values: values.into(),
            morph_bars,
        }));
        scene
    });
    let revision = Arc::new(
        // As in the app, where every control accepts live input.
        PreparedRevision::prepare_with_armed_automation_tracks(
            editor.project(),
            &media,
            Arc::new(SineTable::new()),
            None,
            &Default::default(),
            &[track],
        )
        .unwrap(),
    );
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
    control
        .publish(Playback::try_from_prepared_with_session(revision).unwrap())
        .unwrap();
    let mut output = [[0.0; 2]; 480];
    // A bar is 200 blocks.
    for (index, (scene, blocks)) in scenes.into_iter().zip([10, 100, 210]).enumerate() {
        control
            .launch_and_play_with_ticket(SessionPlaybackCommand::LaunchScene {
                scene,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
        for block in 0..blocks {
            let measured = measure(|| {
                callback.begin_block();
                callback.render(&mut output).unwrap();
            });
            assert_eq!(
                (
                    measured.count_total,
                    measured.bytes_total,
                    measured.count_current,
                    measured.bytes_current
                ),
                (0, 0, 0, 0),
                "scene {index}, block {block}"
            );
        }
        let morph = control.status.scene_morph();
        assert_eq!(morph.is_some(), index == 1, "scene {index}: {morph:?}");
    }
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}
