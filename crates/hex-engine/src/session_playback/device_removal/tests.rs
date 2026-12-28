use super::*;
use crate::{Audio, Frame, LaunchQuantization, PreparedRevision, SessionPlaybackCommand};
use hex_lattice_contract::NativeDeviceMetadata;
use hex_project::{Command, Created, Editor, Project};
use std::{collections::BTreeMap, sync::Arc};

#[test]
fn session_audio_track_removal_fades_the_live_route_before_handoff() {
    const RATE: u32 = 48_000;
    const FADE: usize = 240;
    const SIGNAL: Frame = [0.25, -0.125];
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 8).unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "session audio".into(),
            path: "session.wav".into(),
            sample_rate: RATE,
            frames: 2048,
        }))
        .unwrap()
    else {
        panic!("audio");
    };
    let clip = editor.project().track(track).unwrap().clips()[0].id();
    editor
        .execute(Command::from(hex_project::ClipCommand::RemoveClip(clip)))
        .unwrap();
    let Created::Scene(scene) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .unwrap()
    else {
        panic!("scene");
    };
    let Created::SessionClip(clip) = editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionAudioClip {
                track,
                scene,
                name: "session".into(),
                asset,
                source_start: 0,
                source_end: 2048,
            },
        ))
        .unwrap()
    else {
        panic!("session clip");
    };
    let media = BTreeMap::from([(asset, Audio::new(RATE, vec![SIGNAL; 2048]).unwrap())]);
    let table = Arc::new(crate::SineTable::new());
    let prepare = |project: &Project| {
        Arc::new(PreparedRevision::prepare(project, &media, Arc::clone(&table), None).unwrap())
    };
    let before = prepare(editor.project());
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(track)))
        .unwrap();
    let after = prepare(editor.project());
    for cancel in [false, true] {
        let mut old = SessionPlayback::new(Arc::clone(&before)).unwrap();
        old.apply(SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
        old.apply(SessionPlaybackCommand::Play).unwrap();
        let mut prefix = [[0.0; 2]; 32];
        old.render(&mut prefix).unwrap();
        assert_eq!(prefix, [SIGNAL; 32]);
        let mut next = SessionPlayback::new(Arc::clone(&after)).unwrap();
        next.handoff_policy.require_continuous_insert = true;
        assert_eq!(
            next.advance_native_removal_from(&mut old).unwrap(),
            NativeRemovalProgress::Fading
        );
        old.render(&mut prefix).unwrap();
        for (index, frame) in prefix.iter().enumerate() {
            let gain = 1.0 - (index + 1) as f32 / FADE as f32;
            assert!((frame[0] - SIGNAL[0] * gain).abs() < 1e-6);
        }
        if cancel {
            next.cancel_native_removal_from(&mut old);
            let mut restored = [[0.0; 2]; FADE];
            old.render(&mut restored).unwrap();
            assert!(restored[0][0] > prefix[31][0]);
            assert_eq!(restored[FADE - 1], SIGNAL);
        } else {
            let mut rest = [[0.0; 2]; FADE - 32];
            old.render(&mut rest).unwrap();
            assert_eq!(rest[FADE - 33], [0.0; 2]);
            assert_eq!(
                next.advance_native_removal_from(&mut old).unwrap(),
                NativeRemovalProgress::Ready
            );
            next.try_inherit_state_live_from(&mut old).unwrap();
            let mut output = [[0.0; 2]; 32];
            next.render(&mut output).unwrap();
            assert_eq!(output, [[0.0; 2]; 32]);
            assert_eq!(next.performance_frame(), (32 + FADE + 32) as u64);
        }
    }
}

#[test]
fn live_mute_unmute_solo_cancel_and_compensated_fade_smoothly() {
    use super::super::track_fader::TrackFader;

    fn assert_smooth_steps(samples: &[Frame], prev: Frame, max_step: f32) {
        let mut last = prev;
        for (index, &frame) in samples.iter().enumerate() {
            for ch in 0..2 {
                let delta = (frame[ch] - last[ch]).abs();
                assert!(
                    delta <= max_step,
                    "step jump at frame {index} ch {ch}: {} -> {} (delta {delta} > {max_step})",
                    last[ch],
                    frame[ch]
                );
            }
            last = frame;
        }
    }

    // Verify exact fade length and smoothness across rates and block sizes,
    // including mute, unmute, solo/unsolo, and cancellation rollback.
    for (rate, block, instrument) in [
        (44_100, 31, false),
        (44_100, 128, true),
        (48_000, 1, false),
        (48_000, 64, false),
        (96_000, 256, false),
    ] {
        let fade = TrackFader::fade_frames(rate) as usize;
        let len = fade * 8 + 512;
        let sig_a: Frame = [0.4, -0.2];
        let sig_b: Frame = [0.2, 0.3];
        let mut editor = Editor::new(Project::new(rate).unwrap(), 16).unwrap();
        let Created::Imported {
            track: track_a,
            asset: asset_a,
            ..
        } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "a".into(),
                path: "a.wav".into(),
                sample_rate: rate,
                frames: len as u64,
            }))
            .unwrap()
        else {
            panic!("import a");
        };
        let Created::Imported {
            track: track_b,
            asset: asset_b,
            ..
        } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "b".into(),
                path: "b.wav".into(),
                sample_rate: rate,
                frames: len as u64,
            }))
            .unwrap()
        else {
            panic!("import b");
        };
        if instrument {
            // A constant clip on a single instrument receiver isolates the
            // post-device fader from the instrument's own waveform.
            editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertInstrument {
                        track: track_b,
                        state: hex_project::test_instrument_state().unwrap(),
                    },
                ))
                .unwrap();
        }
        let media = BTreeMap::from([
            (asset_a, Audio::new(rate, vec![sig_a; len]).unwrap()),
            (asset_b, Audio::new(rate, vec![sig_b; len]).unwrap()),
        ]);
        let table = Arc::new(crate::SineTable::new());
        let prep = |p: &Project| {
            Arc::new(PreparedRevision::prepare(p, &media, Arc::clone(&table), None).unwrap())
        };
        let sum = [sig_a[0] + sig_b[0], sig_a[1] + sig_b[1]];
        let rev_both = prep(editor.project());
        editor
            .execute(Command::from(hex_project::TrackCommand::Mute {
                track: track_b,
                muted: true,
            }))
            .unwrap();
        let rev_b_muted = prep(editor.project());
        editor
            .execute(Command::from(hex_project::TrackCommand::Mute {
                track: track_b,
                muted: false,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
                track: track_a,
                exclusive: true,
            }))
            .unwrap();
        let rev_a_solo = prep(editor.project());
        editor
            .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
                track: track_a,
                exclusive: true,
            }))
            .unwrap();
        let rev_unsolo = prep(editor.project());

        let mut old = SessionPlayback::new(Arc::clone(&rev_both)).unwrap();
        old.apply(SessionPlaybackCommand::Play).unwrap();
        let mut buf = vec![[0.0; 2]; block];
        old.render(&mut buf).unwrap();
        assert_eq!(buf[block - 1], sum);

        // 1. Live mute track B + cancel halfway -> smooth recovery to sum.
        let mut cancel_cand = SessionPlayback::new(Arc::clone(&rev_b_muted)).unwrap();
        assert_eq!(
            cancel_cand.advance_mute_fade_from(&mut old).unwrap(),
            NativeRemovalProgress::Fading
        );
        let mut mid = vec![[0.0; 2]; (fade / 2).max(1)];
        old.render(&mut mid).unwrap();
        assert_smooth_steps(
            &mid,
            sum,
            (sig_b[0].abs().max(sig_b[1].abs())) / fade as f32 + 1e-4,
        );
        cancel_cand.cancel_native_removal_from(&mut old);
        let mut recovered = vec![[0.0; 2]; fade + 8];
        old.render(&mut recovered).unwrap();
        assert_smooth_steps(
            &recovered,
            *mid.last().unwrap(),
            (sig_b[0].abs().max(sig_b[1].abs())) / fade as f32 + 1e-4,
        );
        assert!((recovered.last().unwrap()[0] - sum[0]).abs() < 1e-5);

        // 2. Live mute track B to completion, then unmute smoothly.
        let mut mute_cand = SessionPlayback::new(Arc::clone(&rev_b_muted)).unwrap();
        let mut rendered = Vec::new();
        loop {
            match mute_cand.advance_mute_fade_from(&mut old).unwrap() {
                NativeRemovalProgress::Fading => {
                    let mut chunk = vec![[0.0; 2]; block];
                    old.render(&mut chunk).unwrap();
                    rendered.extend_from_slice(&chunk);
                }
                NativeRemovalProgress::Ready => break,
                NativeRemovalProgress::NotApplicable => panic!("expected mute fade"),
            }
        }
        assert!(rendered.len() >= fade);
        assert_smooth_steps(
            &rendered,
            sum,
            (sig_b[0].abs().max(sig_b[1].abs())) / fade as f32 + 1e-4,
        );
        assert!((rendered.last().unwrap()[0] - sig_a[0]).abs() < 1e-5);
        mute_cand.try_inherit_state_live_from(&mut old).unwrap();
        let mut post_mute = vec![[0.0; 2]; 16];
        mute_cand.render(&mut post_mute).unwrap();
        assert_eq!(post_mute[0], sig_a);

        // Unmute track B -> ramps smoothly from sig_a back to sum.
        let mut unmute_cand = SessionPlayback::new(Arc::clone(&rev_both)).unwrap();
        assert_eq!(
            unmute_cand.advance_mute_fade_from(&mut mute_cand).unwrap(),
            NativeRemovalProgress::NotApplicable
        );
        unmute_cand
            .try_inherit_state_live_from(&mut mute_cand)
            .unwrap();
        let mut ramp_in = vec![[0.0; 2]; fade + 8];
        unmute_cand.render(&mut ramp_in).unwrap();
        assert_smooth_steps(
            &ramp_in,
            sig_a,
            (sig_b[0].abs().max(sig_b[1].abs())) / fade as f32 + 1e-4,
        );
        assert!((ramp_in.last().unwrap()[0] - sum[0]).abs() < 1e-5);

        // 3. Solo track A -> track B fades out smoothly while A stays steady; unsolo ramps B in.
        let mut solo_cand = SessionPlayback::new(Arc::clone(&rev_a_solo)).unwrap();
        let mut solo_out = Vec::new();
        loop {
            match solo_cand.advance_mute_fade_from(&mut unmute_cand).unwrap() {
                NativeRemovalProgress::Fading => {
                    let mut chunk = vec![[0.0; 2]; block];
                    unmute_cand.render(&mut chunk).unwrap();
                    solo_out.extend_from_slice(&chunk);
                }
                NativeRemovalProgress::Ready => break,
                NativeRemovalProgress::NotApplicable => panic!("expected solo fade"),
            }
        }
        assert_smooth_steps(
            &solo_out,
            sum,
            (sig_b[0].abs().max(sig_b[1].abs())) / fade as f32 + 1e-4,
        );
        assert!((solo_out.last().unwrap()[0] - sig_a[0]).abs() < 1e-5);
        solo_cand
            .try_inherit_state_live_from(&mut unmute_cand)
            .unwrap();
        let mut unsolo_cand = SessionPlayback::new(Arc::clone(&rev_unsolo)).unwrap();
        unsolo_cand
            .try_inherit_state_live_from(&mut solo_cand)
            .unwrap();
        let mut unsolo_in = vec![[0.0; 2]; fade + 8];
        unsolo_cand.render(&mut unsolo_in).unwrap();
        assert_smooth_steps(
            &unsolo_in,
            sig_a,
            (sig_b[0].abs().max(sig_b[1].abs())) / fade as f32 + 1e-4,
        );
        assert!((unsolo_in.last().unwrap()[0] - sum[0]).abs() < 1e-5);
    }

    // Compensated routing: latency-bearing Limiter (True Peak) on track A;
    // muting zero-latency track B fades smoothly at Main without stepping.
    let rate = 48_000;
    let fade = TrackFader::fade_frames(rate) as usize;
    let len = 4096;
    let mut editor = Editor::new(Project::new(rate).unwrap(), 16).unwrap();
    let Created::Imported {
        track: track_a,
        asset: asset_a,
        ..
    } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "comp-a".into(),
            path: "comp-a.wav".into(),
            sample_rate: rate,
            frames: len as u64,
        }))
        .unwrap()
    else {
        panic!("comp a");
    };
    let Created::Imported {
        track: track_b,
        asset: asset_b,
        ..
    } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "comp-b".into(),
            path: "comp-b.wav".into(),
            sample_rate: rate,
            frames: len as u64,
        }))
        .unwrap()
    else {
        panic!("comp b");
    };
    let limiter_state = hex_devices::limiter::DEFINITION.default_state().unwrap();
    let limiter_state = crate::patch_native_device_parameter(
        &limiter_state,
        hex_devices::limiter::parameter::MODE,
        hex_lattice_contract::ParameterValue::Choice(2),
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: track_a,
            before: None,
            state: limiter_state,
        }))
        .unwrap();
    let media = BTreeMap::from([
        (asset_a, Audio::new(rate, vec![[0.15, 0.15]; len]).unwrap()),
        (asset_b, Audio::new(rate, vec![[0.25, -0.25]; len]).unwrap()),
    ]);
    let table = Arc::new(crate::SineTable::new());
    let before = Arc::new(
        PreparedRevision::prepare(editor.project(), &media, Arc::clone(&table), None).unwrap(),
    );
    assert!(before.arrangement().main_latency_frames() > 0);
    editor
        .execute(Command::from(hex_project::TrackCommand::Mute {
            track: track_b,
            muted: true,
        }))
        .unwrap();
    let after = Arc::new(
        PreparedRevision::prepare(editor.project(), &media, Arc::clone(&table), None).unwrap(),
    );
    let mut old = SessionPlayback::new(before).unwrap();
    old.apply(SessionPlaybackCommand::Play).unwrap();
    // Warm up past main latency so both tracks are settled at Main output.
    let mut warmup = vec![[0.0; 2]; 512];
    old.render(&mut warmup).unwrap();
    let settled = *warmup.last().unwrap();
    let mut next = SessionPlayback::new(after).unwrap();
    let mut out = Vec::new();
    loop {
        match next.advance_mute_fade_from(&mut old).unwrap() {
            NativeRemovalProgress::Fading => {
                let mut chunk = [[0.0; 2]; 64];
                old.render(&mut chunk).unwrap();
                out.extend_from_slice(&chunk);
            }
            NativeRemovalProgress::Ready => break,
            NativeRemovalProgress::NotApplicable => panic!("expected compensated mute fade"),
        }
    }
    next.try_inherit_state_live_from(&mut old).unwrap();
    let mut tail = vec![[0.0; 2]; 512];
    next.render(&mut tail).unwrap();
    out.extend_from_slice(&tail);
    assert_smooth_steps(&out, settled, 0.25 / fade as f32 + 2e-4);
    let final_frame = *out.last().unwrap();
    assert!((final_frame[0] - 0.15).abs() < 1e-3);
    assert!((final_frame[1] - 0.15).abs() < 1e-3);
}

#[test]
fn held_clip_only_needs_a_placement_fade_when_moved() {
    use hex_project::{BeatTime, DeviceCommand, MidiCommand, MidiNoteInsert};

    let mut editor = Editor::new(Project::new(44_100).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "held".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("track")
    };
    let beat = BeatTime::from_quarters(1).unwrap();
    let Created::Clip(clip) = editor
        .execute(Command::from(MidiCommand::PlaceMidiClipWithNotes {
            track,
            start: beat,
            length: beat,
            notes: vec![MidiNoteInsert {
                active: true,
                start: BeatTime::ZERO,
                duration: beat,
                pitch: 60,
                channel: 0,
                velocity: 100,
            }],
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    let project = editor.project();
    let device = project.track(track).unwrap().instrument().unwrap().id();
    let note = project.midi_clip(clip).unwrap().notes()[0].id();
    let table = Arc::new(crate::SineTable::new());
    let prepare = |p: &Project| {
        SessionPlayback::new(Arc::new(
            PreparedRevision::prepare(p, &BTreeMap::new(), Arc::clone(&table), None).unwrap(),
        ))
        .unwrap()
    };
    let mut old = prepare(project);
    old.apply(SessionPlaybackCommand::Play).unwrap();
    let onset = project.tempo_map().beat_to_frame(beat).unwrap() as usize;
    let mut warm = vec![[0.0; 2]; onset + 128];
    old.render(&mut warm).unwrap();
    assert!(
        warm[onset..]
            .iter()
            .flatten()
            .any(|sample| sample.abs() > 0.001)
    );

    let mut resized = Editor::new(project.clone(), 1).unwrap();
    resized
        .execute(Command::from(MidiCommand::ResizeMidiClipView {
            clip,
            operation: hex_project::MidiViewResizeOperation::RepeatOuterStart {
                beat: BeatTime::ZERO,
            },
        }))
        .unwrap();
    let mut next = prepare(resized.project());
    assert_eq!(
        next.advance_mute_fade_from(&mut old).unwrap(),
        NativeRemovalProgress::NotApplicable
    );
    let mut donor = prepare(project);
    donor.apply(SessionPlaybackCommand::Play).unwrap();
    donor.render(&mut warm).unwrap();
    next.try_inherit_state_live_from(&mut donor).unwrap();
    let mut expected = [[0.; 2]; 128];
    let mut actual = [[0.; 2]; 128];
    old.render(&mut expected).unwrap();
    next.render(&mut actual).unwrap();
    assert_eq!(
        actual, expected,
        "held note continues across left repeat resize"
    );

    for (edit, expected) in [
        (
            Command::from(DeviceCommand::SetDeviceBypass {
                device,
                bypassed: true,
            }),
            NativeRemovalProgress::NotApplicable,
        ),
        (
            Command::from(MidiCommand::SetMidiNotesActive {
                clip,
                notes: vec![note],
                active: false,
            }),
            NativeRemovalProgress::NotApplicable,
        ),
        (
            Command::from(MidiCommand::RemoveMidiClip(clip)),
            NativeRemovalProgress::NotApplicable,
        ),
        (
            Command::from(MidiCommand::MoveMidiClipWithOverwrite {
                clip,
                track,
                start: BeatTime::from_quarters(2).unwrap(),
            }),
            NativeRemovalProgress::Fading,
        ),
    ] {
        let mut edited = Editor::new(project.clone(), 1).unwrap();
        edited.execute(edit).unwrap();
        assert_eq!(
            prepare(edited.project())
                .advance_mute_fade_from(&mut old)
                .unwrap(),
            expected
        );
    }
}

#[test]
fn play_start_and_reverse_fade_only_when_the_sample_at_the_cut_changes() {
    use hex_project::{AudioViewResizeOperation, ClipCommand};

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
    let Created::Imported { clip, asset, .. } = editor
        .execute(
            ClipCommand::ImportAudioTrack {
                name: "source".into(),
                path: "source.wav".into(),
                sample_rate: 48_000,
                frames: 4096,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("audio import")
    };
    let mut samples = vec![[0.25; 2]; 4096];
    samples[2048..].fill([0.125; 2]);
    let media = BTreeMap::from([(asset, Audio::new(48_000, samples).unwrap())]);
    let table = Arc::new(crate::SineTable::new());
    let prepare = |editor: &Editor| {
        let revision =
            PreparedRevision::prepare(editor.project(), &media, Arc::clone(&table), None).unwrap();
        SessionPlayback::new(Arc::new(revision)).unwrap()
    };
    let mut old = prepare(&editor);
    old.apply(SessionPlaybackCommand::Play).unwrap();
    old.render(&mut [[0.0; 2]; 64]).unwrap();
    for (position, expected) in [
        (512, NativeRemovalProgress::NotApplicable),
        (2048, NativeRemovalProgress::Fading),
    ] {
        editor
            .execute(
                ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: AudioViewResizeOperation::PlayStart { position },
                }
                .into(),
            )
            .unwrap();
        assert_eq!(
            prepare(&editor).advance_mute_fade_from(&mut old).unwrap(),
            expected
        );
        assert!(editor.undo());
    }
    // A reverse can replace the prepared PCM at exactly the same placement.
    let mut old = prepare(&editor);
    old.apply(SessionPlaybackCommand::Play).unwrap();
    old.render(&mut [[0.0; 2]; 64]).unwrap();
    editor
        .execute(ClipCommand::ReverseClips(vec![clip]).into())
        .unwrap();
    assert_eq!(
        prepare(&editor).advance_mute_fade_from(&mut old).unwrap(),
        NativeRemovalProgress::Fading,
    );
}
