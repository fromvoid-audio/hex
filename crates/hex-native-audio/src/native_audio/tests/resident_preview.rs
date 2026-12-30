//! Exercise the production-default consumer, with only native output creation
//! substituted. Session transactions, prospective admission, publication and callback stay real.
use super::limiter::RESERVED_FRAMES_48K;
use super::*;
mod native_automation;
mod native_source_effect;
mod parameter_tail;
mod sampler_drag;
use hex_engine::{
    PreparedPlaybackObservation,
    native_device_resources::{DeviceResourceAdmission, PreparedDeviceResources},
    playback::Playback,
};
use hex_session::service::{
    ResidentPublicationAcceptance, ResidentPublicationMetadata, ResidentPublicationPolicy,
    ResidentPublicationRefusal,
};
use std::sync::atomic::AtomicU8;

// At 48 kHz the arrangement loop tapers its final 128 frames. Compare every
// sample against that envelope independently of publication scheduling.
fn assert_loop_pcm(h: &ResidentHarness, level: f32) -> [hex_engine::Frame; 64] {
    assert_loop_block(h, |_| level)
}

// h.applied rendered the first block after the source changed. Check the
// rest of the 5 ms route fade, including any loop seam under the ramp.
#[track_caller]
fn assert_loop_replacement(h: &ResidentHarness, unchanged: f32, changed: f32) {
    for block in 1..4 {
        assert_loop_block(h, |offset| {
            unchanged + changed * replacement_gain(block * 64 + offset)
        });
    }
    assert_loop_pcm(h, unchanged + changed);
}

fn replacement_gain(offset: usize) -> f32 {
    (offset + 1).min(240) as f32 / 240.0
}

#[track_caller]
fn assert_loop_block(h: &ResidentHarness, level: impl Fn(usize) -> f32) -> [hex_engine::Frame; 64] {
    let start = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .position
        .load(Acquire);
    let pcm = h.render();
    for (offset, frame) in pcm.iter().enumerate() {
        let position = (start + offset as u64) % 8192;
        let gain = if position >= 8192 - 128 {
            (8191 - position) as f32 / 127.0
        } else {
            1.0
        };
        let expected = level(offset) * gain;
        assert!(
            frame.iter().all(|sample| (*sample - expected).abs() < 1e-5),
            "loop frame {position}: {frame:?}, expected {expected}"
        );
    }
    pcm
}

// Native fixture parameters are uninhabited on targets without the host; the
// portable harness can still use its ordinary constructor with None.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[allow(dead_code)]
enum PluginFixture {
    Signed(
        Box<hex_audio::plugin_effects::Hosting>,
        Option<hex_audio::plugin_effects::EffectPresentation>,
        Option<hex_diagnostics::DiagnosticsHandle>,
    ),
    MissingCatalog,
}
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
enum PluginFixture {}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
type PluginFacts = crate::native_audio::plugins::FactsGate;
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
enum PluginFacts {}

#[test]
fn held_single_midi_move_reschedules_the_note_before_commit() {
    use hex_project::{BeatTime, ClipGroupPosition, Command, Created};
    use hex_session::service::{ArrangementMoveAudition, ArrangementMoveMode};
    let _native = native_fixture();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "midi".into(),
        },
    )));
    let Some(Created::Track(track)) = added.created else {
        panic!("track")
    };
    let (applied, _) = h.applied(applied);
    h.run(Request::AddNativeDevice {
        track,
        class: hex_engine::NativeDeviceClass::Instrument,
        type_id: Box::new(hex_engine::DeviceTypeId::from_static("hex.test.sine")),
        before: None,
    });
    let (applied, _) = h.applied(applied);
    let beat = |q| BeatTime::from_quarters(q).unwrap();
    let placed = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: beat(4),
        },
    )));
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("clip")
    };
    let (applied, _) = h.applied(applied);
    let before = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiNote {
            clip,
            start: beat(1),
            duration: beat(1),
            pitch: 60,
            channel: 0,
            velocity: 127,
        },
    )));
    let (applied, metadata) = h.applied(applied);
    let original = before.state.project.snapshot();
    let target = ArrangementMoveAudition {
        context: metadata.context,
        gesture: 11,
        sequence: 1,
        clips: vec![clip].into(),
        anchor: clip,
        destination: hex_session::service::ArrangementMoveDestination::Existing(track),
        position: ClipGroupPosition::Midi(beat(1)),
        mode: ArrangementMoveMode::Move,
    };
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    assert!(h.service.audition_arrangement_move(Some(target.clone())));
    let (preview, preview_metadata) = advance_clip_preview(&mut h, applied);
    assert_eq!(preview_metadata.clip_preview, Some(target.identity()));
    assert_eq!(
        preview_metadata.source_origin,
        hex_session::service::ResidentSourceOrigin::ClipMovePreview
    );
    let position = |h: &ResidentHarness| {
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .position
            .load(Acquire)
    };
    for _ in 0..800 {
        if position(&h) >= 24_128 {
            break;
        }
        assert!(h.render().iter().all(|frame| frame[0].abs() < 1e-5));
    }
    assert!(
        (24_128..48_000).contains(&position(&h)),
        "MIDI move at frame {}",
        position(&h)
    );
    assert!(h.render().iter().all(|frame| frame[0].abs() < 1e-5));
    for _ in 0..800 {
        if position(&h) >= 48_128 {
            break;
        }
        h.render();
    }
    assert!(position(&h) >= 48_128);
    assert!(h.render().iter().any(|frame| frame[0].abs() > 0.005));
    assert!(h.service.try_event().is_err());
    h.service.finish_arrangement_move_audition();
    let committed = h.run(Request::MoveExistingClips {
        project_generation: target.context.project_generation,
        revision: target.context.editor_revision,
        command: Command::from(hex_project::MidiCommand::MoveMidiClipWithOverwrite {
            clip,
            track,
            start: beat(1),
        }),
    });
    assert!(committed.error.is_none());
    h.service.retire_arrangement_move_audition();
    let (committed_audio, _) = h.applied(preview);
    assert_eq!(h.run(Request::Undo).state.project.snapshot(), original);
    h.applied(committed_audio);
}

#[test]
fn held_file_replacement_is_private_restores_on_bad_decode_and_commits_once() {
    use hex_project::{Command, TrackCommand};
    use hex_session::service::{ArrangementFileAudition, ResidentSourceOrigin};

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(524_288);
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.constant_wav(
        "first.wav",
        48_000,
        96_000,
        &[8192],
    )));
    assert!(imported.error.is_none());
    let (applied, _) = h.applied(applied);
    let looped = h.run(Request::Edit(Command::from(TrackCommand::SetLoopRegion {
        start: 0,
        end: 8192,
        enabled: true,
    })));
    let (applied, metadata) = h.applied(applied);
    let clip = &looped.state.project.tracks()[0].clips()[0];
    let choice = ArrangementFileAudition {
        context: metadata.context,
        clip: clip.id(),
        event: None,
        expected_asset: clip.asset(),
        path: files.constant_wav("new.wav", 48_000, 96_000, &[4096]),
    };
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    assert_loop_pcm(&h, 0.25);
    h.service.audition_arrangement_file(choice.clone());
    let (preview, report) = h.applied(applied);
    assert_eq!(
        report.source_origin,
        ResidentSourceOrigin::ClipSamplePreview
    );
    assert_loop_replacement(&h, 0.0, 0.125);
    let query = h.run(Request::QueryDeviceAutomationCloseSafety { request_id: 1 });
    assert_eq!(query.state.project, looped.state.project);
    assert_eq!(query.state.revision, looped.state.revision);
    h.service
        .audition_arrangement_file(ArrangementFileAudition {
            path: choice.path.with_file_name("missing.wav"),
            ..choice.clone()
        });
    let (restored, _) = h.applied(preview);
    assert_loop_replacement(&h, 0.0, 0.25);
    h.service.audition_arrangement_file(choice.clone());
    let (preview, _) = h.applied(restored);
    assert_loop_replacement(&h, 0.0, 0.125);
    h.service.finish_arrangement_sample_audition();
    let committed = h.run(choice.request());
    assert!(committed.error.is_none(), "{:?}", committed.error);
    assert_eq!(committed.state.revision, looped.state.revision + 1);
    h.service.audition_arrangement_sample(None);
    let (applied, _) = h.applied(preview);
    assert_loop_pcm(&h, 0.125);
    assert_eq!(
        h.run(Request::Undo).state.project.clip(clip.id()).unwrap(),
        clip
    );
    let (applied, metadata) = h.applied(applied);
    assert_loop_replacement(&h, 0.0, 0.25);

    // Event previews stage new media under the retained root, while the
    // container still references first.wav.
    let event = ArrangementFileAudition {
        context: metadata.context,
        clip: clip.id(),
        event: Some(clip.audio_events().events[0].id),
        expected_asset: clip.asset(),
        path: files.constant_wav("event.wav", 48_000, 16_384, &[2048]),
    };
    h.service.audition_arrangement_file(event.clone());
    let (preview, _) = h.applied(applied);
    assert_loop_replacement(&h, 0.0, 0.0625);
    h.service.finish_arrangement_sample_audition();
    let committed = h.run(event.request());
    assert!(committed.error.is_none(), "{:?}", committed.error);
    h.applied(preview);
    assert_loop_pcm(&h, 0.0625);
}

#[test]
fn held_sample_replacement_is_private_cancellable_and_commits_once() {
    use hex_project::{Command, TrackCommand};
    use hex_session::service::{ArrangementSampleAudition, ResidentSourceOrigin};

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(524_288);
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    for (name, value) in [("first.wav", 8192), ("second.wav", 4096)] {
        let event = h.run(Request::Import(files.constant_wav(
            name,
            48_000,
            96_000,
            &[value],
        )));
        assert!(event.error.is_none(), "{:?}", event.error);
        applied = h.applied(applied).0;
    }
    let looped = h.run(Request::Edit(Command::from(TrackCommand::SetLoopRegion {
        start: 0,
        end: 8192,
        enabled: true,
    })));
    let (applied, metadata) = h.applied(applied);
    let original = looped.state.project.snapshot();
    let tracks = looped.state.project.tracks();
    let clip = &tracks[0].clips()[0];
    let choice = ArrangementSampleAudition {
        context: metadata.context,
        clip: clip.id(),
        event: None,
        expected_asset: clip.asset(),
        asset: tracks[1].clips()[0].asset(),
    };
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    // Two tracks initially sum to 0.25 + 0.125. Only the first changes.
    assert_loop_pcm(&h, 0.375);
    h.service.audition_arrangement_sample(Some(choice));
    let (preview, report) = h.applied(applied);
    assert_eq!(
        report.source_origin,
        ResidentSourceOrigin::ClipSamplePreview
    );
    assert_loop_replacement(&h, 0.125, 0.125);
    let query = h.run(Request::QueryDeviceAutomationCloseSafety { request_id: 1 });
    assert_eq!(query.state.project.snapshot(), original);
    assert_eq!(query.state.revision, looped.state.revision);
    h.service.audition_arrangement_sample(None);
    let (restored, _) = h.applied(preview);
    assert_loop_replacement(&h, 0.125, 0.25);

    h.service.audition_arrangement_sample(Some(choice));
    let (preview, _) = h.applied(restored);
    assert_loop_replacement(&h, 0.125, 0.125);
    h.service
        .audition_arrangement_sample(Some(ArrangementSampleAudition {
            expected_asset: choice.asset,
            asset: choice.expected_asset,
            ..choice
        }));
    let (restored, _) = h.applied(preview);
    assert_loop_replacement(&h, 0.125, 0.25);
    h.service.audition_arrangement_sample(Some(choice));
    let (preview, _) = h.applied(restored);
    assert_loop_replacement(&h, 0.125, 0.125);
    h.service.finish_arrangement_sample_audition();
    let committed = h.run(Request::Edit(choice.command()));
    assert!(committed.error.is_none(), "{:?}", committed.error);
    h.service.audition_arrangement_sample(None);
    let (committed, _) = h.applied(preview);
    assert_loop_pcm(&h, 0.25);
    assert_eq!(h.run(Request::Undo).state.project.snapshot(), original);
    h.applied(committed);
    assert_loop_replacement(&h, 0.125, 0.25);
}

// The installation callback has consumed the first 64 frames of the
// 5 ms route fade. Check every remaining sample including the plateau.
#[track_caller]
fn check_preview_fade(h: &ResidentHarness, unchanged: f32, changed: f32) {
    for index in 1..4 {
        for (offset, frame) in h.render().into_iter().enumerate() {
            let elapsed = index * 64 + offset;
            let expected = unchanged + changed * replacement_gain(elapsed);
            assert!(
                frame.iter().all(|v| (*v - expected).abs() < 1e-5),
                "fade frame {elapsed}: {frame:?}, expected {expected}"
            );
        }
    }
}

#[test]
fn held_single_audio_move_uses_single_commit_and_restores_on_cancel() {
    use hex_project::{ClipGroupPosition, Command};
    use hex_session::service::{ArrangementMoveAudition, ArrangementMoveMode};
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 96_000)));
    let (applied, _) = h.applied(applied);
    let track = imported.state.project.tracks()[0].id();
    let clip = imported.state.project.tracks()[0].clips()[0].id();
    let looped = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 8192,
            enabled: true,
        },
    )));
    let (applied, metadata) = h.applied(applied);
    let original = looped.state.project.snapshot();
    let target = ArrangementMoveAudition {
        context: metadata.context,
        gesture: 11,
        sequence: 1,
        clips: vec![clip].into(),
        anchor: clip,
        destination: hex_session::service::ArrangementMoveDestination::Existing(track),
        position: ClipGroupPosition::Audio(48_000),
        mode: ArrangementMoveMode::Move,
    };
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    assert_loop_pcm(&h, 0.25);
    assert!(h.service.audition_arrangement_move(Some(target.clone())));
    let (preview, preview_metadata) = h.applied(applied);
    assert_eq!(preview_metadata.clip_preview, Some(target.identity()));
    assert!(h.render().iter().all(|f| *f == [0.0; 2]));
    // A refused newer move must leave the previously admitted preview and the
    // canonical project untouched; the FIFO request remains serviceable.
    let (entered, resume, _) = h.probe_next_native_publication();
    h.refuse.store(true, std::sync::atomic::Ordering::Release);
    assert!(
        h.service
            .audition_arrangement_move(Some(ArrangementMoveAudition {
                sequence: 2,
                position: ClipGroupPosition::Audio(24_000),
                ..target.clone()
            }))
    );
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    resume.send(()).unwrap();
    let unchanged = h.run(Request::QueryDeviceAutomationCloseSafety { request_id: 1 });
    h.refuse.store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(unchanged.state.project.snapshot(), original);
    assert_eq!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire),
        preview
    );
    assert!(h.render().iter().all(|f| *f == [0.0; 2]));
    assert!(!h.service.audition_arrangement_move(None));
    let (restored, restored_metadata) = h.applied(preview);
    assert!(restored_metadata.clip_preview.is_none());
    assert_loop_replacement(&h, 0.0, 0.25);
    assert!(h.service.audition_arrangement_move(Some(target.clone())));
    let (preview, _) = h.applied(restored);
    h.service.finish_arrangement_move_audition();
    let committed = h.run(Request::MoveExistingClips {
        project_generation: target.context.project_generation,
        revision: target.context.editor_revision,
        command: Command::from(hex_project::ClipCommand::MoveClipWithOverwrite {
            clip,
            track,
            start: 48_000,
        }),
    });
    assert!(committed.error.is_none());
    h.service.retire_arrangement_move_audition();
    let (committed_audio, committed_metadata) = h.applied(preview);
    assert!(committed_metadata.clip_preview.is_none());
    assert!(h.render().iter().all(|f| *f == [0.0; 2]));
    assert_eq!(h.run(Request::Undo).state.project.snapshot(), original);
    h.applied(committed_audio);
    assert_loop_replacement(&h, 0.0, 0.25);
}

#[test]
fn held_audio_move_to_new_track_is_transient_and_commits_once() {
    use hex_project::{ClipGroupPosition, Command};
    use hex_session::service::{
        ArrangementMoveAudition, ArrangementMoveDestination, ArrangementMoveMode,
        ClipMovePreviewDestination, NewTrackMoveDestination,
    };
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 96_000)));
    let (applied, _) = h.applied(initial);
    let track = imported.state.project.tracks()[0].id();
    let clip = imported.state.project.tracks()[0].clips()[0].id();
    let looped = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 8192,
            enabled: true,
        },
    )));
    let (applied, metadata) = h.applied(applied);
    let original = looped.state.project.snapshot();
    let destination = NewTrackMoveDestination::new(Arc::from("track 2"), Some(track), 0.5).unwrap();
    let mut target = ArrangementMoveAudition {
        context: metadata.context,
        gesture: 25,
        sequence: 1,
        clips: vec![clip].into(),
        anchor: clip,
        destination: ArrangementMoveDestination::NewTrack(destination),
        position: ClipGroupPosition::Audio(48_000),
        mode: ArrangementMoveMode::Move,
    };
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    assert_loop_pcm(&h, 0.25);
    assert!(h.service.audition_arrangement_move(Some(target.clone())));
    let (preview, preview_metadata) = h.applied(applied);
    assert_eq!(preview_metadata.clip_preview, Some(target.identity()));
    assert_eq!(
        target.identity().destination,
        ClipMovePreviewDestination::NewTrack {
            before_track: Some(track)
        }
    );
    assert!(h.render().iter().all(|f| *f == [0.0; 2]));
    assert!(h.service.try_event().is_err());
    assert!(!h.service.audition_arrangement_move(None));
    let (restored, _) = h.applied(preview);
    assert_loop_pcm(&h, 0.25);
    target.sequence = 2;
    target.position = ClipGroupPosition::Audio(0);
    assert!(h.service.audition_arrangement_move(Some(target.clone())));
    let (preview, _) = h.applied(restored);
    assert_loop_pcm(&h, 0.125);
    h.service.finish_arrangement_move_audition();
    let committed = h.run(Request::MoveExistingClips {
        project_generation: target.context.project_generation,
        revision: target.context.editor_revision,
        command: Command::from(hex_project::ClipCommand::MoveClipToNewTrack {
            clip,
            name: "track 2".into(),
            before_track: Some(track),
            start: 0,
            initial_gain: Some(0.5),
        }),
    });
    assert!(committed.error.is_none(), "{:?}", committed.error);
    assert_eq!(committed.state.revision, looped.state.revision + 1);
    assert_eq!(committed.state.project.tracks().len(), 2);
    assert_eq!(committed.state.project.tracks()[0].gain(), 0.5);
    h.service.retire_arrangement_move_audition();
    let (committed_audio, _) = h.applied(preview);
    assert_loop_pcm(&h, 0.125);
    let mut expected_undo = original;
    expected_undo.next_id = committed.state.project.snapshot().next_id;
    assert_eq!(h.run(Request::Undo).state.project.snapshot(), expected_undo);
    h.applied(committed_audio);
    assert_loop_pcm(&h, 0.25);
    for _ in 0..128 {
        if h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .position
            .load(Acquire)
            == 8128
        {
            break;
        }
        h.render();
    }
    assert_eq!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .position
            .load(Acquire),
        8128
    );
    let seam = assert_loop_pcm(&h, 0.25);
    assert_eq!(seam[63], [0.0; 2]);
    assert_loop_pcm(&h, 0.25);
}

#[test]
fn held_group_move_auditions_both_clips_and_commits_once() {
    use hex_project::{ClipGroupPosition, Command};
    use hex_session::service::{ArrangementMoveAudition, ArrangementMoveMode};

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let source = files.wav(48_000, 96_000);
    let first = h.run(Request::Import(source.clone()));
    let a = first.state.project.tracks()[0].clips()[0].id();
    let (applied, _) = h.applied(applied);
    let second = h.run(Request::Import(source));
    let (applied, metadata) = h.applied(applied);
    let b = second.state.project.tracks()[1].clips()[0].id();
    let original = second.state.project.snapshot();
    let target = ArrangementMoveAudition {
        context: metadata.context,
        gesture: 11,
        sequence: 1,
        clips: vec![a, b].into(),
        anchor: a,
        destination: hex_session::service::ArrangementMoveDestination::Existing(
            second.state.project.tracks()[0].id(),
        ),
        position: ClipGroupPosition::Audio(48_000),
        mode: ArrangementMoveMode::Move,
    };
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    assert!(h.render().iter().all(|f| (f[0] - 0.5).abs() < 1e-5));
    assert!(h.service.audition_arrangement_move(Some(target.clone())));
    let advance = |h: &mut ResidentHarness, previous| {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            h.pump();
            h.render();
            let status = h.audio.as_ref().unwrap().status().unwrap();
            let revision = status.applied_revision.load(Acquire);
            if revision > previous {
                break revision;
            }
            assert!(Instant::now() < deadline, "group preview did not apply");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let preview = advance(&mut h, applied);
    assert!(h.render().iter().all(|f| *f == [0.0; 2]));
    assert!(h.service.try_event().is_err());
    assert!(!h.service.audition_arrangement_move(None));
    let restored = advance(&mut h, preview);
    check_preview_fade(&h, 0.0, 0.5);
    assert!(h.render().iter().all(|f| (f[0] - 0.5).abs() < 1e-5));
    assert!(h.service.audition_arrangement_move(Some(target.clone())));
    let preview = advance(&mut h, restored);
    assert!(h.render().iter().all(|f| *f == [0.0; 2]));
    h.service.finish_arrangement_move_audition();
    let committed = h.run(Request::MoveExistingClips {
        project_generation: target.context.project_generation,
        revision: target.context.editor_revision,
        command: Command::from(hex_project::ClipCommand::MoveClipsWithOverwrite {
            clips: target.clips.to_vec(),
            anchor: a,
            track: second.state.project.tracks()[0].id(),
            position: target.position,
            copy: false,
        }),
    });
    assert!(committed.error.is_none());
    assert_eq!(committed.state.revision, second.state.revision + 1);
    h.service.retire_arrangement_move_audition();
    let committed_audio = advance(&mut h, preview);
    assert!(h.render().iter().all(|f| *f == [0.0; 2]));
    assert_eq!(h.run(Request::Undo).state.project.snapshot(), original);
    let undone_audio = advance(&mut h, committed_audio);
    check_preview_fade(&h, 0.0, 0.5);
    assert!(h.render().iter().all(|f| (f[0] - 0.5).abs() < 1e-5));
    assert_eq!(
        h.run(Request::Redo).state.project.snapshot(),
        committed.state.project.snapshot()
    );
    let redone_audio = advance(&mut h, undone_audio);
    assert!(h.render().iter().all(|f| *f == [0.0; 2]));

    let undone = h.run(Request::Undo);
    assert_eq!(undone.state.project.snapshot(), original);
    let restored_audio = advance(&mut h, redone_audio);
    check_preview_fade(&h, 0.0, 0.5);
    let copy = ArrangementMoveAudition {
        context: hex_engine::AudioSourceContext {
            project_generation: target.context.project_generation,
            editor_revision: undone.state.revision,
        },
        position: ClipGroupPosition::Audio(120_000),
        mode: ArrangementMoveMode::Copy,
        ..target.clone()
    };
    assert!(h.service.audition_arrangement_move(Some(copy.clone())));
    let copied_preview = advance(&mut h, restored_audio);
    assert!(h.render().iter().all(|f| (f[0] - 0.5).abs() < 1e-5));
    // The original ends before the new position, so PCM there proves the copy.
    for _ in 0..2_000 {
        if h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .position
            .load(Acquire)
            >= 121_000
        {
            break;
        }
        h.render();
    }
    assert!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .position
            .load(Acquire)
            >= 121_000
    );
    assert!(h.render().iter().all(|f| (f[0] - 0.5).abs() < 1e-5));
    h.service.finish_arrangement_move_audition();
    let copied = h.run(Request::MoveExistingClips {
        project_generation: copy.context.project_generation,
        revision: copy.context.editor_revision,
        command: Command::from(hex_project::ClipCommand::MoveClipsWithOverwrite {
            clips: copy.clips.to_vec(),
            anchor: copy.anchor,
            track: second.state.project.tracks()[0].id(),
            position: copy.position,
            copy: true,
        }),
    });
    assert!(copied.error.is_none());
    assert_eq!(copied.state.project.tracks()[0].clips().len(), 2);
    assert_eq!(copied.state.project.tracks()[1].clips().len(), 2);
    h.service.retire_arrangement_move_audition();
    let copied_audio = advance(&mut h, copied_preview);
    assert!(h.render().iter().all(|f| (f[0] - 0.5).abs() < 1e-5));
    let mut expected_after_copy_undo = original.clone();
    expected_after_copy_undo.next_id = copied.state.project.snapshot().next_id;
    let copy_undone = h.run(Request::Undo);
    assert_eq!(
        copy_undone.state.project.snapshot(),
        expected_after_copy_undo
    );
    let restored_audio = advance(&mut h, copied_audio);
    assert!(h.render().iter().all(|f| *f == [0.0; 2]));

    let alias = ArrangementMoveAudition {
        context: hex_engine::AudioSourceContext {
            project_generation: target.context.project_generation,
            editor_revision: copy_undone.state.revision,
        },
        position: ClipGroupPosition::Audio(120_000),
        mode: ArrangementMoveMode::AliasCopy,
        ..target.clone()
    };
    assert!(h.service.audition_arrangement_move(Some(alias.clone())));
    let alias_preview = advance(&mut h, restored_audio);
    check_preview_fade(&h, 0.0, 0.5);
    assert!(h.render().iter().all(|f| (f[0] - 0.5).abs() < 1e-5));
    h.service.finish_arrangement_move_audition();
    let aliased = h.run(Request::MoveExistingClips {
        project_generation: alias.context.project_generation,
        revision: alias.context.editor_revision,
        command: Command::from(hex_project::ClipCommand::DuplicateAliasClipsAt {
            clips: alias.clips.to_vec(),
            anchor: alias.anchor,
            track: second.state.project.tracks()[0].id(),
            position: alias.position,
        }),
    });
    assert!(aliased.error.is_none());
    assert!(aliased.state.project.clip_alias(a).is_some());
    assert!(aliased.state.project.clip_alias(b).is_some());
    h.service.retire_arrangement_move_audition();
    let alias_audio = advance(&mut h, alias_preview);
    assert!(h.render().iter().all(|f| (f[0] - 0.5).abs() < 1e-5));
    let mut expected_after_alias_undo = original;
    expected_after_alias_undo.next_id = aliased.state.project.snapshot().next_id;
    assert_eq!(
        h.run(Request::Undo).state.project.snapshot(),
        expected_after_alias_undo
    );
    advance(&mut h, alias_audio);
    assert!(h.render().iter().all(|f| *f == [0.0; 2]));
}

#[test]
fn held_verified_mixed_file_and_midi_move_auditions_and_commits_without_callback_allocations() {
    use hex_project::{BeatTime, ClipGroupPosition, Command, Created};
    use hex_session::service::{
        ArrangementMoveAudition, ArrangementMoveDestination, ArrangementMoveMode,
    };
    let _native = native_fixture();
    let files = Files::new();
    let clip_wav = files.wav(48_000, 96_000);
    let mut h = ResidentHarness::with_event_capacity(262_144, Arc::new(AtomicBool::new(true)), 8);
    assert!(h.next().error.is_none());
    let _ = h.applied(0);

    // 1. Open genuine VerifiedStreaming document and import a file-backed WAV clip.
    let fresh = h.run(Request::NewWithAudioMode {
        mode: hex_session::DocumentAudioMode::VerifiedStreaming,
        reservation: Some(AudioPolicy::source_reservation()),
    });
    assert!(fresh.project_replaced);
    h.release_relinquished_output();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        h.pump();
        if h.audio.is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "verified output did not open");
        std::thread::sleep(Duration::from_millis(1));
    }
    let imported = h.run(Request::Import(clip_wav));
    let audio_track = imported.state.project.tracks()[0].id();
    let audio_clip = imported.state.project.tracks()[0].clips()[0].id();
    let import_ctx = imported
        .state
        .canonical_audio_source
        .as_ref()
        .unwrap()
        .context();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        h.render();
        if h.audio
            .as_ref()
            .and_then(|audio| audio.status())
            .is_some_and(|status| {
                status
                    .applied_audio_source()
                    .is_some_and(|applied| applied.context == import_ctx)
            })
        {
            break;
        }
        assert!(Instant::now() < deadline, "verified import did not install");
        std::thread::sleep(Duration::from_millis(1));
    }

    // 2. Add a MIDI track with an audible instrument + MIDI clip (triggers verified->ordinary handoff).
    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "verified-midi".into(),
        },
    )));
    let Some(Created::Track(midi_track)) = added.created else {
        panic!("expected midi track")
    };
    let added_ctx = added
        .state
        .canonical_audio_source
        .as_ref()
        .unwrap()
        .context();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        h.render();
        if h.audio
            .as_ref()
            .and_then(|audio| audio.status())
            .is_some_and(|status| {
                status
                    .applied_audio_source()
                    .is_some_and(|applied| applied.context == added_ctx)
            })
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "verified add track did not install"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let before_handoff = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .applied_revision
        .load(Acquire);
    let inst = h.run(Request::AddNativeDevice {
        track: midi_track,
        class: hex_engine::NativeDeviceClass::Instrument,
        type_id: Box::new(hex_engine::DeviceTypeId::from_static("hex.test.sine")),
        before: None,
    });
    assert!(
        inst.state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .uses_ordinary_worker_publication()
    );
    let (applied, _) = h.applied(before_handoff);
    assert!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .ordinary_owner_active()
    );
    let beat = |q| BeatTime::from_quarters(q).unwrap();
    let placed = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::PlaceMidiClip {
            track: midi_track,
            start: BeatTime::ZERO,
            length: beat(4),
        },
    )));
    let Some(Created::Clip(midi_clip)) = placed.created else {
        panic!("expected midi clip")
    };
    let (applied, _) = h.applied(applied);
    h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiNote {
            clip: midi_clip,
            start: beat(1),
            duration: beat(1),
            pitch: 60,
            channel: 0,
            velocity: 127,
        },
    )));
    let (applied, _) = h.applied(applied);
    let looped = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 8192,
            enabled: true,
        },
    )));
    let (applied, metadata) = h.applied(applied);
    let original = looped.state.project.snapshot();
    assert!(
        looped
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .sources()
            .values()
            .any(|binding| matches!(binding, hex_session::AudioSourceBinding::VerifiedFile(_)))
    );

    // 3. Play and verify old file-backed audio clip placement inside loop 0..8192 before preview.
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let block = h.render();
        if block.iter().any(|frame| (frame[0] - 0.25).abs() < 0.01) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "verified file-backed clip did not render before drag"
        );
        std::thread::yield_now();
    }

    // 4. Held drag of the verified audio clip moves it out of 0..8192 before release (zero callback allocations).
    let audio_target = ArrangementMoveAudition {
        context: metadata.context,
        gesture: 41,
        sequence: 1,
        clips: vec![audio_clip].into(),
        anchor: audio_clip,
        destination: ArrangementMoveDestination::Existing(audio_track),
        position: ClipGroupPosition::Audio(48_000),
        mode: ArrangementMoveMode::Move,
    };
    assert!(
        h.service
            .audition_arrangement_move(Some(audio_target.clone()))
    );
    let (preview_rev, preview_meta) = h.applied(applied);
    assert_eq!(preview_meta.clip_preview, Some(audio_target.identity()));
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let block = h.render();
        if block.iter().all(|f| f[0].abs() < 1e-4) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "held verified audio move did not silence loop window"
        );
        std::thread::yield_now();
    }
    assert!(h.service.try_event().is_err());

    // 5. Escape / cancel restores canonical verified file playback.
    assert!(!h.service.audition_arrangement_move(None));
    let (restored_rev, restored_meta) = h.applied(preview_rev);
    assert!(restored_meta.clip_preview.is_none());
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let block = h.render();
        if block.iter().any(|frame| (frame[0] - 0.25).abs() < 0.01) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "cancel did not restore verified file playback"
        );
        std::thread::yield_now();
    }

    // 6. Held MIDI clip move with rapid target update -> release -> exactly-once Undo/Redo.
    let midi_first = ArrangementMoveAudition {
        context: metadata.context,
        gesture: 42,
        sequence: 1,
        clips: vec![midi_clip].into(),
        anchor: midi_clip,
        destination: ArrangementMoveDestination::Existing(midi_track),
        position: ClipGroupPosition::Midi(beat(1)),
        mode: ArrangementMoveMode::Move,
    };
    let midi_final = ArrangementMoveAudition {
        sequence: 2,
        position: ClipGroupPosition::Midi(beat(2)),
        ..midi_first.clone()
    };
    assert!(h.service.audition_arrangement_move(Some(midi_first)));
    assert!(
        h.service
            .audition_arrangement_move(Some(midi_final.clone()))
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut current_rev = restored_rev;
    loop {
        let (next_rev, next_meta) = h.applied(current_rev);
        current_rev = next_rev;
        if next_meta.clip_preview == Some(midi_final.identity()) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "coalesced verified MIDI move did not apply latest target"
        );
    }
    h.service.finish_arrangement_move_audition();
    let committed = h.run(Request::MoveExistingClips {
        project_generation: midi_final.context.project_generation,
        revision: midi_final.context.editor_revision,
        command: Command::from(hex_project::MidiCommand::MoveMidiClipWithOverwrite {
            clip: midi_clip,
            track: midi_track,
            start: beat(2),
        }),
    });
    assert!(committed.error.is_none(), "{:?}", committed.error);
    let moved_snapshot = committed.state.project.snapshot();
    h.service.retire_arrangement_move_audition();
    let (committed_rev, committed_meta) = h.applied(current_rev);
    assert!(committed_meta.clip_preview.is_none());
    let undone = h.run(Request::Undo);
    assert_eq!(undone.state.project.snapshot(), original);
    let (undone_rev, _) = h.applied(committed_rev);
    let redone = h.run(Request::Redo);
    assert_eq!(redone.state.project.snapshot(), moved_snapshot);
    let _ = h.applied(undone_rev);
}

#[test]
#[ignore = "optimized latency measurement for #3259; run in --release with -- --ignored --nocapture"]
fn measure_held_clip_move_audition_latency_release() {
    use hex_project::{BeatTime, ClipGroupPosition, Command, Created};
    use hex_session::service::{
        ArrangementMoveAudition, ArrangementMoveDestination, ArrangementMoveMode,
    };
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 96_000)));
    let (applied, _) = h.applied(applied);
    let audio_track = imported.state.project.tracks()[0].id();
    let audio_clip = imported.state.project.tracks()[0].clips()[0].id();
    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "midi".into(),
        },
    )));
    let Some(Created::Track(midi_track)) = added.created else {
        panic!("track")
    };
    let (applied, _) = h.applied(applied);
    h.run(Request::AddNativeDevice {
        track: midi_track,
        class: hex_engine::NativeDeviceClass::Instrument,
        type_id: Box::new(hex_engine::DeviceTypeId::from_static("hex.test.sine")),
        before: None,
    });
    let (applied, _) = h.applied(applied);
    let beat = |q| BeatTime::from_quarters(q).unwrap();
    let placed = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::PlaceMidiClip {
            track: midi_track,
            start: BeatTime::ZERO,
            length: beat(4),
        },
    )));
    let Some(Created::Clip(midi_clip)) = placed.created else {
        panic!("clip")
    };
    let (applied, _) = h.applied(applied);
    h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiNote {
            clip: midi_clip,
            start: beat(0),
            duration: beat(1),
            pitch: 60,
            channel: 0,
            velocity: 100,
        },
    )));
    let (mut rev, metadata) = h.applied(applied);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();

    let mut samples_us = Vec::new();
    for step in 0u64..25 {
        let target = ArrangementMoveAudition {
            context: metadata.context,
            gesture: 100,
            sequence: step + 1,
            clips: vec![audio_clip].into(),
            anchor: audio_clip,
            destination: ArrangementMoveDestination::Existing(audio_track),
            position: ClipGroupPosition::Audio(if step % 2 == 0 { 24_000 } else { 48_000 }),
            mode: ArrangementMoveMode::Move,
        };
        // Respect clip audition move cadence between measured drags so each sample
        // measures pointer-target submission -> worker prepare -> callback apply.
        std::thread::sleep(Duration::from_millis(35));
        let started = Instant::now();
        assert!(h.service.audition_arrangement_move(Some(target.clone())));
        let (next_rev, next_meta) = h.applied(rev);
        let elapsed_us = started.elapsed().as_micros();
        assert_eq!(next_meta.clip_preview, Some(target.identity()));
        rev = next_rev;
        if step >= 5 {
            samples_us.push(elapsed_us);
        }
    }
    samples_us.sort_unstable();
    let min_ms = samples_us[0] as f64 / 1000.0;
    let median_ms = samples_us[samples_us.len() / 2] as f64 / 1000.0;
    let p95_ms = samples_us[(samples_us.len() * 95) / 100] as f64 / 1000.0;
    let max_ms = *samples_us.last().unwrap() as f64 / 1000.0;
    println!(
        "held-drag pointer-target-to-admitted-audio latency (headless, 48000 Hz, 64-frame blocks, 1 audio clip + 1 sine MIDI track, 5 warmup, n={}): min={min_ms:.3} ms median={median_ms:.3} ms p95={p95_ms:.3} ms max={max_ms:.3} ms",
        samples_us.len()
    );
}

#[test]
fn held_stretch_audition_reaches_playing_callback_and_releases_once() {
    use hex_session::service::ArrangementStretchAudition;

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 96_000)));
    let (applied, metadata) = h.applied(initial);
    assert_eq!(
        metadata.source_origin,
        hex_session::service::ResidentSourceOrigin::CanonicalCandidate
    );
    let before = imported.state.project.snapshot();
    let clip = imported.state.project.tracks()[0].clips()[0].id();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    for _ in 0..438 {
        h.render();
    }
    assert!(h.render().iter().all(|f| (f[0] - 0.25).abs() < 1e-5));

    let target = ArrangementStretchAudition {
        context: metadata.context,
        clip,
        edge: hex_project::TrimEdge::Right,
        frame: 24_000,
    };
    let advance = |h: &mut ResidentHarness, previous| {
        let start = Instant::now();
        loop {
            h.pump();
            let before = h
                .audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .position
                .load(Acquire);
            let pcm = h.render();
            let status = h.audio.as_ref().unwrap().status().unwrap();
            assert!(status.playing.load(Acquire));
            assert_eq!(status.position.load(Acquire), before + 64);
            let revision = status.applied_revision.load(Acquire);
            if revision > previous {
                break (revision, pcm);
            }
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "preview did not apply"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    };

    h.service
        .audition_arrangement_stretch(Some(ArrangementStretchAudition {
            frame: 84_000,
            ..target
        }));
    h.service.audition_arrangement_stretch(Some(target));
    let previous = applied;
    let (applied, pcm) = advance(&mut h, previous);
    let (reported, preview_metadata) = h.applied(previous);
    assert_eq!(reported, applied);
    assert_eq!(preview_metadata.clip_preview, None);
    assert_eq!(
        preview_metadata.source_origin,
        hex_session::service::ResidentSourceOrigin::ClipStretchPreview
    );
    assert!(
        pcm.iter().all(|f| *f == [0.0; 2]),
        "latest held target is audible before release"
    );
    assert!(
        h.service.try_event().is_err(),
        "held preview does not edit the project"
    );

    let (entered, resume, _) = h.probe_next_native_publication();
    h.refuse.store(true, std::sync::atomic::Ordering::Release);
    h.service
        .audition_arrangement_stretch(Some(ArrangementStretchAudition {
            frame: 36_000,
            ..target
        }));
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    resume.send(()).unwrap();
    let unchanged = h.run(Request::QueryDeviceAutomationCloseSafety { request_id: 1 });
    h.refuse.store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(unchanged.state.revision, imported.state.revision);
    assert_eq!(unchanged.state.project.snapshot(), before);
    assert!(h.render().iter().all(|f| *f == [0.0; 2]));
    assert_eq!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire),
        applied
    );
    h.service.audition_arrangement_stretch(None);
    let check_restore = |h: &ResidentHarness, pcm: [hex_engine::Frame; 64]| {
        for (i, frame) in pcm.into_iter().enumerate() {
            let expected = 0.25 * (i + 1) as f32 / 240.0;
            assert!(frame.iter().all(|v| (*v - expected).abs() < 1e-5));
        }
        check_preview_fade(h, 0.0, 0.25);
    };
    let (restored, pcm) = advance(&mut h, applied);
    check_restore(&h, pcm);

    h.service.audition_arrangement_stretch(Some(target));
    let (held, _) = advance(&mut h, restored);
    h.service.finish_arrangement_stretch_audition();
    assert!(h.render().iter().all(|f| *f == [0.0; 2]));
    let committed = h.run(Request::Edit(hex_project::Command::from(
        hex_project::ClipCommand::StretchAudioClipEdge {
            clip,
            edge: target.edge,
            frame: target.frame,
        },
    )));
    assert_eq!(committed.state.revision, imported.state.revision + 1);
    assert_eq!(
        committed.state.project.clip(clip).unwrap().duration(),
        target.frame
    );
    h.service.audition_arrangement_stretch(None);
    let (committed_audio, pcm) = advance(&mut h, held);
    assert!(pcm.iter().all(|f| *f == [0.0; 2]));
    let undone = h.run(Request::Undo);
    assert_eq!(undone.state.project.snapshot(), before);
    let (undone_audio, pcm) = advance(&mut h, committed_audio);
    check_restore(&h, pcm);
    let redone = h.run(Request::Redo);
    assert_eq!(
        redone.state.project.snapshot(),
        committed.state.project.snapshot()
    );
    let (redone_audio, pcm) = advance(&mut h, undone_audio);
    assert!(pcm.iter().all(|f| *f == [0.0; 2]));

    let (entered, _resume, _) = h.probe_next_native_publication();
    h.service
        .audition_arrangement_stretch(Some(ArrangementStretchAudition {
            frame: 84_000,
            ..target
        }));
    assert!(matches!(
        entered.recv_timeout(Duration::from_millis(120)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert!(h.render().iter().all(|f| *f == [0.0; 2]));
    assert_eq!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire),
        redone_audio
    );
}

// Pace the callback while the worker prepares audio. A tight render loop can
// run past the end of the fixture before the new revision arrives.
fn advance_clip_preview(h: &mut ResidentHarness, after: u64) -> (u64, ResidentPublicationMetadata) {
    let deadline = Instant::now() + Duration::from_millis(750);
    loop {
        h.pump();
        let status = h.audio.as_ref().unwrap().status().unwrap();
        let applied = status.applied_revision.load(Acquire);
        if let Some((revision, metadata)) = h.submitted
            && revision == applied
            && revision > after
        {
            break (revision, metadata);
        }
        assert!(
            Instant::now() < deadline,
            "clip preview did not reach the callback"
        );
        if applied <= after {
            h.render_worker_step();
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn held_automation_reaches_callback_for_overdrive_mix() {
    check_held_automation("hex.overdrive", 6, 524_288);
}

#[test]
fn held_automation_reaches_callback_for_filter_cutoff() {
    check_held_automation("hex.filter", 3, 524_288);
}

#[test]
fn held_automation_reaches_callback_for_utility_gain() {
    check_held_automation("hex.utility", 1, 524_288);
}

#[test]
fn held_automation_reaches_callback_for_streamed_filter_cutoff() {
    check_held_automation("hex.filter", 3, 8192);
}

fn check_held_automation(kind: &'static str, parameter: u32, frame_limit: u64) {
    use hex_project::{
        AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime, Command, Created,
        DeviceAutomationTarget,
    };
    use hex_session::service::ArrangementAutomationAudition;
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(frame_limit);
    h.next();
    let (initial, _) = h.applied(0);
    let imported = h.run(Request::Import(files.pitch_tone()));
    let streamed = imported
        .state
        .canonical_audio_source
        .as_ref()
        .unwrap()
        .required_sources()
        .any(|(_, binding)| matches!(binding, hex_session::AudioSourceBinding::VerifiedFile(_)));
    assert_eq!(streamed, frame_limit < 96_000);
    let track = imported.state.project.tracks()[0].id();
    let (applied, _) = h.applied(initial);
    let inserted = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state(hex_engine::DeviceTypeId::from_static(
                kind,
            ))
            .unwrap(),
        },
    )));
    let Some(Created::Device(device)) = inserted.created else {
        panic!("missing {kind}")
    };
    let (applied, metadata) = h.applied(applied);
    let target = DeviceAutomationTarget::Parameter(
        hex_session::device_gesture::ParameterId::from_static(parameter),
    );
    let points = |value| {
        vec![AutomationPoint {
            beat: BeatTime::ZERO,
            value: AutomationValue::new(value).unwrap(),
            outgoing: AutomationInterpolation::Linear,
        }]
    };
    let request = |context: hex_engine::AudioSourceContext, value| Request::DeviceAutomation {
        track: None,
        project_generation: context.project_generation,
        revision: context.editor_revision,
        device,
        target,
        vst3_class: None,
        points: points(value),
    };
    let authored = h.run(request(metadata.context, 0.65));

    let (base, metadata) = h.applied(applied);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let steady = |h: &ResidentHarness| {
        for _ in 0..48 {
            // Allow the file worker to supply pages at playback speed.
            if streamed {
                std::thread::sleep(Duration::from_millis(1));
            }
            h.render();
        }
        h.render()
    };
    // Exactly one 750 Hz period per callback. Compare the entire waveform
    // including the block which installs the authored graph.
    let difference = |a: [hex_engine::Frame; 64], b: [hex_engine::Frame; 64]| {
        a.iter()
            .flatten()
            .zip(b.iter().flatten())
            .map(|(x, y)| (x - y).abs())
            .fold(0.0_f32, f32::max)
    };
    // Settle Overdrive's filters before using one period as a reference.
    if kind == "hex.overdrive" {
        for _ in 0..128 {
            h.render();
        }
    }
    let initial = steady(&h);
    let hold = |h: &ResidentHarness, value| {
        h.service
            .audition_arrangement_automation(Some(ArrangementAutomationAudition {
                track: None,
                context: metadata.context,
                device,
                target,
                vst3_class: None,
                points: points(value).into(),
            }))
    };
    let wait_for_change = |h: &mut ResidentHarness, previous| {
        let deadline = Instant::now() + Duration::from_millis(750);
        loop {
            h.pump();
            let block = h.render();
            let applied = h
                .audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .applied_revision
                .load(Acquire);
            assert_eq!(
                applied, base,
                "{kind} replaced playback during a curve drag"
            );
            if difference(block, previous) > 1e-4 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{kind} curve did not reach playback"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    hold(&h, 0.5);
    wait_for_change(&mut h, initial);
    let middle = steady(&h);
    hold(&h, 0.35);
    wait_for_change(&mut h, middle);
    let held = steady(&h);
    assert!(difference(initial, held) > 1e-4);
    h.service.audition_arrangement_automation(None);
    wait_for_change(&mut h, held);
    let after = steady(&h);
    assert!(
        difference(after, initial) < 1e-5,
        "base {:?} held {:?} restored {:?}",
        initial[0],
        held[0],
        after[0]
    );
    hold(&h, 0.35);
    wait_for_change(&mut h, after);
    assert!(difference(steady(&h), held) < 1e-5);
    h.service.finish_arrangement_automation_audition();
    let commit = h.run(request(metadata.context, 0.35));
    assert_eq!(commit.state.revision, authored.state.revision + 1);
    let deadline = Instant::now() + Duration::from_millis(750);
    loop {
        h.pump();
        let delta = difference(h.render(), held);
        assert!(delta < 1e-5, "{kind} release changed audio by {delta}");
        let applied = h
            .audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire);
        if applied > base && h.submitted.is_some_and(|(revision, _)| revision == applied) {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(difference(steady(&h), held) < 1e-5);
    let undone = h.run(Request::Undo);
    assert_eq!(
        undone.state.project.snapshot(),
        authored.state.project.snapshot()
    );
}

#[test]
fn held_pitch_changes_rendered_frequency_and_cancel_restores_it() {
    use hex_session::service::{ArrangementGainAudition, GainEdit};
    let _native = native_fixture();
    let files = Files::new();
    let path = files.pitch_tone();
    let mut h = ResidentHarness::with_frame_limit(524_288);
    h.next();
    let (initial, _) = h.applied(0);
    let imported = h.run(Request::Import(path));
    let clip = imported.state.project.tracks()[0].clips()[0].id();
    let (base, metadata) = h.applied(initial);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let cycles = |h: &ResidentHarness| {
        // Let the transition finish before counting positive-going crossings.
        for _ in 0..4 {
            h.render();
        }
        let frames: Vec<_> = (0..9).flat_map(|_| h.render()).collect();
        frames
            .windows(2)
            .take(512)
            .filter(|pair| pair[0][0] <= 0. && pair[1][0] > 0.)
            .count()
    };
    assert_eq!(cycles(&h), 8);
    h.service
        .audition_arrangement_gain(Some(ArrangementGainAudition {
            context: metadata.context,
            edit: GainEdit::Pitch { clip, cents: 1200 },
        }));
    let (preview, _) = advance_clip_preview(&mut h, base);
    assert_eq!(cycles(&h), 16);
    h.service.audition_arrangement_gain(None);
    advance_clip_preview(&mut h, preview);
    assert_eq!(cycles(&h), 8);
}

#[test]
fn held_clip_and_event_gains_reach_the_callback_without_editing_history() {
    use hex_project::{AudioEventEdit, ClipGain, Command};
    use hex_session::service::{ArrangementGainAudition, GainEdit, ResidentSourceOrigin};

    let _native = native_fixture();
    let files = Files::new();
    // The event preview can retain the original, canonical composed root
    // and newly gained root together while the callback replaces its graph.
    let mut h = ResidentHarness::with_frame_limit(524_288);
    h.next();
    let (initial, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 96_000)));
    let clip = imported.state.project.tracks()[0].clips()[0].id();
    let (applied, _) = h.applied(initial);
    let split = h.run(Request::Edit(Command::from(
        hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 48_000 },
        },
    )));
    assert!(split.error.is_none(), "{:?}", split.error);
    let (mut applied, metadata) = h.applied(applied);
    let event = split
        .state
        .project
        .clip(clip)
        .unwrap()
        .audio_events()
        .events[0]
        .id;
    let original = split.state.project.snapshot();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();

    let assert_audio = |h: &ResidentHarness, gain: ClipGain| {
        let expected = 0.25 * gain.linear();
        let status = h.audio.as_ref().unwrap().status().unwrap();
        let before = status.position.load(Acquire);
        let output = h.render();
        assert!(status.playing.load(Acquire));
        assert_eq!(status.position.load(Acquire), before + 64);
        assert!(
            output.iter().all(|f| (f[0] - expected).abs() < 1e-5),
            "audio should be {expected}"
        );
    };
    let hold = |h: &ResidentHarness, edit| {
        h.service
            .audition_arrangement_gain(Some(ArrangementGainAudition {
                context: metadata.context,
                edit,
            }));
    };
    assert_audio(&h, ClipGain::UNITY);
    let long = hex_project::ClipFade::new(96_000, 0, 48_000, 0).unwrap();
    let short = hex_project::ClipFade::new(96_000, 0, 24_000, 0)
        .unwrap()
        .with_endpoint_floors(250, 0)
        .unwrap();
    let selection = hex_project::ClipFadeEdit::FadeIn { frames: 36_000 };
    let selected = selection
        .apply_to_clip(
            split.state.project.clip(clip).unwrap(),
            split.state.project.tempo_map(),
        )
        .unwrap();
    let event_shape = hex_project::ClipFade::new(48_000, 0, 20_000, 0).unwrap();
    for (edit, fade) in [
        (GainEdit::Fade { clip, fade: long }, long),
        (GainEdit::Fade { clip, fade: short }, short),
        (
            GainEdit::SelectionFade {
                clips: Arc::from([clip]),
                edit: selection,
            },
            selected,
        ),
        (
            GainEdit::EventFade {
                clip,
                event,
                fade: Some(hex_project::AudioEventFade::new(0, event_shape).unwrap()),
            },
            event_shape,
        ),
    ] {
        let replaces_pcm = matches!(edit, GainEdit::EventFade { .. });
        hold(&h, edit);
        (applied, _) = advance_clip_preview(&mut h, applied);
        let status = h.audio.as_ref().unwrap().status().unwrap();
        let start = status.position.load(Acquire);
        assert!(start < fade.fade_in());
        // Clip envelopes keep the source and settle within the installation
        // block. Editing one event of this split clip replaces its composed
        // PCM, so the existing 5 ms route fade multiplies the event envelope.
        let blocks = if replaces_pcm { 3 } else { 1 };
        for block in 0..blocks {
            for (i, frame) in h.render().iter().enumerate() {
                let offset = block * 64 + i;
                let scale = if replaces_pcm {
                    replacement_gain(64 + offset)
                } else {
                    1.0
                };
                let expected = 0.25 * fade.gain_at(start + offset as u64) * scale;
                assert!(
                    frame.iter().all(|v| (*v - expected).abs() < 1e-5),
                    "held fade at {start}+{offset}: {frame:?} vs {expected}"
                );
            }
        }
        assert_eq!(status.position.load(Acquire), start + blocks as u64 * 64);
        assert!(h.service.try_event().is_err());
    }
    h.service.audition_arrangement_gain(None);
    (applied, _) = advance_clip_preview(&mut h, applied);
    check_preview_fade(&h, 0.0, 0.25);
    assert_audio(&h, ClipGain::UNITY);
    for millidb in [-6_000, -12_000] {
        let gain = ClipGain::new(millidb).unwrap();
        hold(&h, GainEdit::Clip { clip, gain });
        let (revision, report) = advance_clip_preview(&mut h, applied);
        applied = revision;
        assert_eq!(report.source_origin, ResidentSourceOrigin::ClipGainPreview);
        assert_audio(&h, gain);
        assert!(
            h.service.try_event().is_err(),
            "held values must never edit the project"
        );
    }
    h.service.audition_arrangement_gain(None);
    let (applied, _) = advance_clip_preview(&mut h, applied);
    assert_audio(&h, ClipGain::UNITY);

    let events = split.state.project.clip(clip).unwrap().audio_events();
    let paired = ClipGain::new(-4_000).unwrap();
    hold(
        &h,
        GainEdit::Events {
            clip,
            gains: Arc::from([
                (event, paired),
                (events.events[1].id, ClipGain::new(-1_000).unwrap()),
            ]),
        },
    );
    let (applied, _) = advance_clip_preview(&mut h, applied);
    check_preview_fade(&h, 0.0, 0.25 * paired.linear());
    assert_audio(&h, paired);
    assert!(h.service.try_event().is_err());
    h.service.audition_arrangement_gain(None);
    let (applied, _) = advance_clip_preview(&mut h, applied);
    check_preview_fade(&h, 0.0, 0.25);
    assert_audio(&h, ClipGain::UNITY);

    let gain = ClipGain::new(-3_000).unwrap();
    hold(
        &h,
        GainEdit::Event {
            clip,
            sources: Default::default(),
            event,
            gain,
        },
    );
    let (preview, report) = advance_clip_preview(&mut h, applied);
    assert_eq!(report.source_origin, ResidentSourceOrigin::ClipGainPreview);
    check_preview_fade(&h, 0.0, 0.25 * gain.linear());
    assert_audio(&h, gain);
    h.service.finish_arrangement_gain_audition();
    assert_audio(&h, gain);
    let committed = h.run(Request::Edit(Command::from(
        hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::SetGain { event, gain },
        },
    )));
    assert!(committed.error.is_none(), "{:?}", committed.error);
    assert_eq!(committed.state.revision, split.state.revision + 1);
    h.service.retire_arrangement_gain_audition();
    let (committed, _) = advance_clip_preview(&mut h, preview);
    assert_audio(&h, gain);
    let undone = h.run(Request::Undo);
    assert_eq!(undone.state.project.snapshot(), original);
    advance_clip_preview(&mut h, committed);
    check_preview_fade(&h, 0.0, 0.25);
    assert_audio(&h, ClipGain::UNITY);
}

#[test]
fn held_audio_play_start_changes_only_its_clip_during_arrangement_playback() {
    use hex_project::{AudioViewResizeOperation, Command};
    use hex_session::service::{ArrangementPlayStartAudition, PlayStartEdit};
    use std::io::{Seek, SeekFrom, Write};

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    let slip_frames = 48_000_u32;
    let source = files.constant_wav("slipped.wav", 48_000, slip_frames * 2, &[8192]);
    // Use a quieter second half so slipping one instance changes its audio
    // while the other instance keeps playing the first half.
    let mut wav = fs::OpenOptions::new().write(true).open(&source).unwrap();
    let tail_bytes = i64::from(slip_frames) * size_of::<i16>() as i64;
    wav.seek(SeekFrom::End(-tail_bytes)).unwrap();
    wav.write_all(&4096_i16.to_le_bytes().repeat(slip_frames as usize))
        .unwrap();
    drop(wav);
    let imported = h.run(Request::Import(source.clone()));
    let clip = imported.state.project.tracks()[0].clips()[0].id();
    let (applied, _) = h.applied(initial);
    let mixed = h.run(Request::Import(source));
    let (applied, metadata) = h.applied(applied);
    assert_eq!(mixed.state.project.tracks().len(), 2);
    let original = mixed.state.project.snapshot();
    let original_clip = mixed.state.project.clip(clip).unwrap();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();

    let target = ArrangementPlayStartAudition {
        context: metadata.context,
        edit: PlayStartEdit::Audio {
            clip,
            position: u64::from(slip_frames),
        },
    };
    let render = |h: &ResidentHarness, gain: f32| {
        let output = h.render();
        assert!(
            output
                .iter()
                .flatten()
                .all(|sample| (sample - gain).abs() < 1e-5),
            "mix should be {gain}, got {output:?}"
        );
    };
    let advance = |h: &mut ResidentHarness, previous| {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            h.pump();
            let status = h.audio.as_ref().unwrap().status().unwrap();
            let before = status.position.load(Acquire);
            h.render();
            assert!(status.playing.load(Acquire));
            assert_eq!(status.position.load(Acquire), before + 64);
            let revision = status.applied_revision.load(Acquire);
            if revision > previous {
                break revision;
            }
            assert!(
                Instant::now() < deadline,
                "play-start publication did not apply after {previous}, refusals={:?}",
                h.publication_refusals
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    };

    render(&h, 0.5);
    h.service.audition_arrangement_play_start(Some(target));
    let preview = advance(&mut h, applied);
    let (reported, preview_metadata) = h.applied(applied);
    assert_eq!(reported, preview);
    assert_eq!(preview_metadata.clip_preview, None);
    assert_eq!(
        preview_metadata.source_origin,
        hex_session::service::ResidentSourceOrigin::ClipPlayStartPreview
    );
    let slipped_mix = 0.125 + 0.25;
    check_preview_fade(&h, 0.25, 0.125);
    render(&h, slipped_mix);
    assert!(
        h.service.try_event().is_err(),
        "preview must leave canonical history alone"
    );

    h.service.audition_arrangement_play_start(None);
    let restored = advance(&mut h, preview);
    check_preview_fade(&h, 0.25, 0.25);
    render(&h, 0.5);

    h.service.audition_arrangement_play_start(Some(target));
    let preview = advance(&mut h, restored);
    check_preview_fade(&h, 0.25, 0.125);
    h.service.finish_arrangement_play_start_audition();
    render(&h, slipped_mix);
    let committed = h.run(Request::Edit(Command::from(
        hex_project::ClipCommand::ResizeAudioClipView {
            clip,
            operation: AudioViewResizeOperation::PlayStart {
                position: u64::from(slip_frames),
            },
        },
    )));
    assert_eq!(committed.state.revision, mixed.state.revision + 1);
    let edited_clip = committed.state.project.clip(clip).unwrap();
    assert_eq!(
        (edited_clip.start(), edited_clip.duration()),
        (
            original_clip.start(),
            original_clip.duration() - u64::from(slip_frames)
        )
    );
    let edited = committed.state.project.snapshot();
    h.service.retire_arrangement_play_start_audition();
    let committed = advance(&mut h, preview);
    render(&h, slipped_mix);
    assert_eq!(h.run(Request::Undo).state.project.snapshot(), original);
    let (undone, _) = h.applied(committed);
    check_preview_fade(&h, 0.25, 0.25);
    render(&h, 0.5);
    assert_eq!(h.run(Request::Redo).state.project.snapshot(), edited);
    let (redone, _) = h.applied(undone);
    check_preview_fade(&h, 0.25, 0.125);
    render(&h, slipped_mix);
    assert_eq!(h.run(Request::Undo).state.project.snapshot(), original);
    let (undone, metadata) = h.applied(redone);
    check_preview_fade(&h, 0.25, 0.25);
    render(&h, 0.5);

    h.service
        .audition_arrangement_play_start(Some(ArrangementPlayStartAudition {
            context: metadata.context,
            ..target
        }));
    let preview = advance(&mut h, undone);
    h.service.finish_arrangement_play_start_audition();
    h.service
        .submit(Request::Edit(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: AudioViewResizeOperation::PlayStart { position: u64::MAX },
            },
        )))
        .unwrap();
    let refused = h.next();
    assert!(refused.error.is_some());
    assert_eq!(refused.state.project.snapshot(), original);
    h.service.retire_arrangement_play_start_audition();
    advance(&mut h, preview);
    check_preview_fade(&h, 0.25, 0.25);
    render(&h, 0.5);
}

#[test]
fn continuous_play_start_slip_coalesces_looped_phase_and_unlooped_trim_without_editing_history() {
    use hex_project::Command;
    use hex_session::service::{ArrangementPlayStartAudition, PlayStartEdit};
    use std::io::{Seek, SeekFrom, Write};

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);

    // 3-segment 48 kHz mono WAV: [0..48k)=0.25, [48k..96k)=0.125, [96k..144k)=0.0625.
    let segment = 48_000_u32;
    let source = files.constant_wav("continuous-slip.wav", 48_000, segment * 3, &[8192]);
    {
        let mut wav = fs::OpenOptions::new().write(true).open(&source).unwrap();
        let seg_bytes = i64::from(segment) * size_of::<i16>() as i64;
        wav.seek(SeekFrom::End(-seg_bytes * 2)).unwrap();
        wav.write_all(&4096_i16.to_le_bytes().repeat(segment as usize))
            .unwrap();
        wav.write_all(&2048_i16.to_le_bytes().repeat(segment as usize))
            .unwrap();
    }
    let imported = h.run(Request::Import(source));
    let clip = imported.state.project.tracks()[0].clips()[0].id();
    let (applied, _) = h.applied(initial);
    h.run(Request::Edit(Command::from(
        hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        },
    )));
    let (applied, _) = h.applied(applied);
    let trimmed = h.run(Request::Edit(Command::from(
        hex_project::ClipCommand::TrimClip {
            clip,
            start: 0,
            duration: u64::from(segment),
            source_offset: 0,
            source_length: u64::from(segment * 3),
        },
    )));
    let original = trimmed.state.project.snapshot();
    let base_revision = trimmed.state.revision;
    let (applied, metadata) = h.applied(applied);

    let render_level = |h: &ResidentHarness, level: f32, step: &str| {
        let output = h.render();
        assert!(
            output
                .iter()
                .flatten()
                .all(|sample| (sample - level).abs() < 1e-5),
            "{step}: expected {level}, got {output:?}"
        );
    };
    let wait_level = |h: &mut ResidentHarness, level: f32| {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            h.pump();
            let status = h.audio.as_ref().unwrap().status().unwrap();
            let before = status.position.load(Acquire);
            let output = h.render();
            assert!(status.playing.load(Acquire));
            assert_eq!(status.position.load(Acquire), before + 64);
            if output
                .iter()
                .flatten()
                .all(|sample| (sample - level).abs() < 1e-5)
            {
                return status.applied_revision.load(Acquire);
            }
            assert!(
                Instant::now() < deadline,
                "did not hear {level}, last={:?}",
                output[63]
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    };

    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    render_level(&h, 0.25, "initial");

    // 1. Unlooped AudioTrimStart continuous slip: rapid targets coalesce without history edits.
    for offset in [segment / 2, segment, segment * 2] {
        h.service
            .audition_arrangement_play_start(Some(ArrangementPlayStartAudition {
                context: metadata.context,
                edit: PlayStartEdit::AudioTrimStart {
                    clip,
                    start: 0,
                    duration: u64::from(segment),
                    source_offset: u64::from(offset),
                    source_length: u64::from(segment * 3 - offset),
                },
            }));
    }
    let preview_rev = wait_level(&mut h, 0.0625);
    assert!(preview_rev > applied);
    assert!(h.service.try_event().is_err());

    // Refusal during continuous slip preserves applied preview & playback.
    let (entered, resume, _) = h.probe_next_native_publication();
    h.refuse.store(true, std::sync::atomic::Ordering::Release);
    h.service
        .audition_arrangement_play_start(Some(ArrangementPlayStartAudition {
            context: metadata.context,
            edit: PlayStartEdit::AudioTrimStart {
                clip,
                start: 0,
                duration: u64::from(segment),
                source_offset: u64::from(segment),
                source_length: u64::from(segment * 2),
            },
        }));
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    resume.send(()).unwrap();
    let unchanged = h.run(Request::QueryDeviceAutomationCloseSafety { request_id: 1 });
    h.refuse.store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(unchanged.state.project.snapshot(), original);
    render_level(&h, 0.0625, "after refusal");

    // Cancel restores 0.25.
    h.service.audition_arrangement_play_start(None);
    let restored_rev = wait_level(&mut h, 0.25);

    // Release + single commit + undo + redo.
    h.service
        .audition_arrangement_play_start(Some(ArrangementPlayStartAudition {
            context: metadata.context,
            edit: PlayStartEdit::AudioTrimStart {
                clip,
                start: 0,
                duration: u64::from(segment),
                source_offset: u64::from(segment * 2),
                source_length: u64::from(segment),
            },
        }));
    let preview_rev = wait_level(&mut h, 0.0625);
    assert!(preview_rev > restored_rev);
    h.service.finish_arrangement_play_start_audition();
    render_level(&h, 0.0625, "after release");
    let committed = h.run(Request::Edit(Command::from(
        hex_project::ClipCommand::TrimClip {
            clip,
            start: 0,
            duration: u64::from(segment),
            source_offset: u64::from(segment * 2),
            source_length: u64::from(segment),
        },
    )));
    assert_eq!(committed.state.revision, base_revision + 1);
    assert_eq!(
        committed.state.project.clip(clip).unwrap().source_offset(),
        u64::from(segment * 2)
    );
    let edited = committed.state.project.snapshot();
    h.service.retire_arrangement_play_start_audition();
    let (committed_rev, _) = h.applied(preview_rev);
    render_level(&h, 0.0625, "after trim commit");
    assert_eq!(h.run(Request::Undo).state.project.snapshot(), original);
    let (undone_rev, _) = h.applied(committed_rev);
    check_preview_fade(&h, 0.0, 0.25);
    render_level(&h, 0.25, "after trim undo");
    assert_eq!(h.run(Request::Redo).state.project.snapshot(), edited);
    let (redone_rev, _) = h.applied(undone_rev);
    check_preview_fade(&h, 0.0, 0.0625);
    render_level(&h, 0.0625, "after trim redo");
    assert_eq!(h.run(Request::Undo).state.project.snapshot(), original);
    let (back_rev, _) = h.applied(redone_rev);
    check_preview_fade(&h, 0.0, 0.25);
    render_level(&h, 0.25, "after trim second undo");

    // 2. Looped AudioSourcePhase continuous slip.
    let looped = h.run(Request::Edit(Command::from(
        hex_project::ClipCommand::SetClipLooping {
            clip,
            looping: true,
        },
    )));
    let looped_original = looped.state.project.snapshot();
    let looped_rev = looped.state.revision;
    let (_, looped_meta) = h.applied(back_rev);
    for phase in [segment, segment * 2] {
        h.service
            .audition_arrangement_play_start(Some(ArrangementPlayStartAudition {
                context: looped_meta.context,
                edit: PlayStartEdit::AudioSourcePhase {
                    clip,
                    phase: u64::from(phase),
                },
            }));
    }
    let _phase_preview = wait_level(&mut h, 0.0625);
    assert!(h.service.try_event().is_err());
    h.service.audition_arrangement_play_start(None);
    wait_level(&mut h, 0.25);

    h.service
        .audition_arrangement_play_start(Some(ArrangementPlayStartAudition {
            context: looped_meta.context,
            edit: PlayStartEdit::AudioSourcePhase {
                clip,
                phase: u64::from(segment * 2),
            },
        }));
    let phase_preview = wait_level(&mut h, 0.0625);
    h.service.finish_arrangement_play_start_audition();
    let phase_committed = h.run(Request::Edit(Command::from(
        hex_project::ClipCommand::SetClipSourcePhase {
            clip,
            phase: u64::from(segment * 2),
        },
    )));
    assert_eq!(phase_committed.state.revision, looped_rev + 1);
    h.service.retire_arrangement_play_start_audition();
    let (phase_applied, _) = h.applied(phase_preview);
    render_level(&h, 0.0625, "after phase commit");
    assert_eq!(
        h.run(Request::Undo).state.project.snapshot(),
        looped_original
    );
    let _ = h.applied(phase_applied);
    check_preview_fade(&h, 0.0, 0.25);
    render_level(&h, 0.25, "after phase undo");
}

#[test]
fn held_midi_play_start_reschedules_notes_in_the_playing_arrangement() {
    use hex_project::{BeatTime, Command, Created};
    use hex_session::service::{ArrangementPlayStartAudition, PlayStartEdit};

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    h.run(Request::Import(files.wav(48_000, 96_000)));
    (applied, _) = h.applied(applied);
    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "midi".into(),
        },
    )));
    let Some(Created::Track(track)) = added.created else {
        panic!("midi track")
    };
    (applied, _) = h.applied(applied);
    h.run(Request::AddNativeDevice {
        track,
        class: hex_engine::NativeDeviceClass::Instrument,
        type_id: Box::new(hex_engine::DeviceTypeId::from_static("hex.test.sine")),
        before: None,
    });
    (applied, _) = h.applied(applied);
    let beat = |quarters| BeatTime::from_quarters(quarters).unwrap();
    let placed = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: beat(4),
        },
    )));
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("midi clip")
    };
    (applied, _) = h.applied(applied);
    h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiNote {
            clip,
            start: beat(2),
            duration: beat(1),
            pitch: 60,
            channel: 0,
            velocity: 127,
        },
    )));
    (applied, _) = h.applied(applied);
    let source_edit = |source_start| {
        Command::from(hex_project::MidiCommand::SetMidiClipSource {
            clip,
            source_length: beat(4),
            source_start,
            loop_start: BeatTime::ZERO,
            loop_end: beat(4),
            looping: true,
            length: beat(4),
        })
    };
    let before = h.run(Request::Edit(source_edit(BeatTime::ZERO)));
    let (applied, metadata) = h.applied(applied);
    let first_note_frame = before
        .state
        .project
        .tempo_map()
        .beat_to_frame(beat(1))
        .unwrap();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let before_preview = h.render();
    assert!(before_preview.iter().all(|f| (f[0] - 0.25).abs() < 1e-5));
    let position = |h: &ResidentHarness| {
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .position
            .load(Acquire)
    };
    h.service
        .audition_arrangement_play_start(Some(ArrangementPlayStartAudition {
            context: metadata.context,
            edit: PlayStartEdit::from_midi_command(&source_edit(beat(1))).unwrap(),
        }));
    let start = position(&h);
    let (_, held_metadata) = advance_clip_preview(&mut h, applied);
    assert_eq!(held_metadata.context, metadata.context);
    assert!(
        (start..first_note_frame).contains(&position(&h)),
        "MIDI slip at {} start {start} onset {first_note_frame}",
        position(&h)
    );
    let frames_to_note = first_note_frame - position(&h);
    for _ in 0..frames_to_note.div_ceil(64) {
        let prefix = (first_note_frame - position(&h)).min(64) as usize;
        let pcm = h.render();
        assert!(pcm[..prefix].iter().all(|f| (f[0] - 0.25).abs() < 1e-5));
    }
    assert!((first_note_frame..first_note_frame + 64).contains(&position(&h)));
    let mixed = h.render();
    assert!(
        mixed.iter().any(|f| (f[0] - 0.25).abs() > 0.005),
        "the shifted MIDI note should sound over the backing audio a beat earlier"
    );
    assert!(h.service.try_event().is_err());
}

#[test]
fn live_paste_reuses_verified_browser_audio_during_playback() {
    live_paste_during_playback(None);
}

#[test]
fn live_paste_installed_just_before_the_next_page_of_the_hit_has_no_gap() {
    live_paste_during_playback(Some(PageBoundary::Hit));
}

#[test]
fn live_paste_installed_just_before_the_next_page_of_the_clip_has_no_gap() {
    live_paste_during_playback(Some(PageBoundary::Clip));
}

/// The sound whose next disk page starts right after the edit is installed.
#[derive(Clone, Copy)]
enum PageBoundary {
    /// What the player hears at once, from the start of the sample.
    Hit,
    /// The pasted clip, which the timeline has already played into.
    Clip,
}

fn live_paste_during_playback(boundary: Option<PageBoundary>) {
    use hex_engine::playback::BrowserAuditionTiming;
    use hex_session::{
        import_batch::AudioBatchDestination, import_batch_decode::AudioBatchContext,
    };

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(8192);
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    let added = h.run(Request::Edit(hex_project::Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "paste".into(),
        },
    )));
    let (applied, metadata) = h.applied(initial);
    let track = added.state.project.tracks()[0].id();
    let project_generation = metadata.context.project_generation;
    // Keep the first placement out of earshot. Only the repeated paste can sound.
    let path = files.wav(48_000, 32_768);
    let mut wav = std::fs::read(&path).unwrap();
    // Each 64-frame block has its own level, so what sounds names its place in the
    // file. How many blocks play before the edit is installed depends on the worker.
    let level = |block: usize| 1024 + 16 * i16::try_from(block).unwrap();
    for (block, samples) in wav[44..].chunks_exact_mut(64 * 2).enumerate() {
        for sample in samples.chunks_exact_mut(2) {
            sample.copy_from_slice(&level(block).to_le_bytes());
        }
    }
    wav[44..46].copy_from_slice(&24_576_i16.to_le_bytes());
    let heard = |block: usize| match block {
        0..512 => [f32::from(level(block)) / 32_768.0; 2],
        _ => [0.0; 2],
    };
    std::fs::write(&path, wav).unwrap();
    let (request, _control) = Request::browser_audio_batch(
        path,
        track,
        96_000,
        AudioBatchContext {
            project_generation,
            revision: added.state.revision,
            active_gesture: false,
        },
        None,
    )
    .unwrap();
    let imported = h.run(request);
    let (applied, _) = h.applied(applied);
    let asset = imported.state.project.track(track).unwrap().clips()[0].asset();
    let verified = |event: &Event| {
        let source = event.state.canonical_audio_source.as_ref().unwrap();
        let hex_session::AudioSourceBinding::VerifiedFile(file) = &source.sources()[&asset] else {
            panic!("expected file-backed browser audio");
        };
        file.clone()
    };
    let original = verified(&imported);
    let head = original.live_paste_window(|| false).unwrap();

    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    assert!(h.render().iter().all(|frame| *frame == [0.0; 2]));
    let audio = h.audio.as_ref().unwrap();
    let status = audio.status().unwrap();
    // Monitoring is ahead of the audible playhead by more than one page.
    for _ in 0..80 {
        h.render();
    }
    let launch_frame = status.position.load(Acquire);
    let position = |h: &ResidentHarness| {
        let audio = h.audio.as_ref().unwrap();
        audio.status().unwrap().position.load(Acquire)
    };
    let start = launch_frame - 5_120;
    let epoch = status.transport_epoch.load(Acquire);
    let revision = status.applied_revision.load(Acquire);
    let (entered, resume, _) = h.probe_next_native_publication();
    let mut timing = BrowserAuditionTiming {
        live_paste: None,
        output_identity: audio.control.output_identity().unwrap(),
        grid: hex_project::ResolvedInputGrid::off(),
        transport_epoch: epoch,
    };
    let head = head.for_press(&mut timing);
    h.service
        .submit(Request::InsertProjectSample {
            project_generation,
            revision: imported.state.revision,
            asset,
            destination: AudioBatchDestination::Track { track, start },
            new_track_gain: None,
            warp: hex_project::AudioImportWarp::Off,
            audition_timing: Some(timing),
        })
        .unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    let target = hex_engine::playback::LivePasteTarget {
        track,
        start,
        launch_frame,
    };
    h.audio.as_mut().unwrap().control.trigger_live_paste_window(
        target,
        head.clone(),
        epoch,
        revision + 1,
    );
    let stale = h.render();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .trigger_live_paste_window(target, head, epoch, revision);
    let hit_frame = position(&h);
    let before_commit = h.render();
    let page = hex_engine::STREAM_PAGE_FRAMES as u64;
    let page_start = boundary.map(|boundary| match boundary {
        PageBoundary::Hit => hit_frame + page,
        PageBoundary::Clip => start + 2 * page,
    });
    if let Some(page_start) = page_start {
        // One block asks for the pages and the next one installs the edit.
        while position(&h) + 128 < page_start {
            let played = usize::try_from(position(&h) - hit_frame).unwrap() / 64;
            assert_eq!(h.render(), [heard(played); 64]);
        }
        assert_eq!(position(&h) + 128, page_start);
    }
    resume.send(()).unwrap();
    assert_eq!(stale, [[0.0; 2]; 64]);
    assert_eq!(
        before_commit[0], [0.75; 2],
        "V must sound before publication"
    );
    assert_eq!(before_commit[1..], [heard(0); 63]);
    // Play no blocks while the worker builds the edit, then pace them like a
    // device. A slow machine must not decide where in the file the handoff lands.
    let until = Instant::now() + Duration::from_secs(10);
    while h.submitted.is_none_or(|(revision, _)| revision <= applied) {
        h.pump();
        assert!(Instant::now() < until, "the paste never reached the output");
        std::thread::yield_now();
    }
    let installed = |h: &ResidentHarness| {
        let audio = h.audio.as_ref().unwrap();
        audio.status().unwrap().applied_revision.load(Acquire) > applied
    };
    while !installed(&h) {
        h.render();
        assert!(Instant::now() < until, "the paste was never installed");
        // Give the page reader ample time, except once the edit has landed.
        if !installed(&h) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    if let Some(page_start) = page_start {
        assert_eq!(
            position(&h),
            page_start,
            "the edit should land in the last block before the page"
        );
        // Play on at once: the page must not depend on time after the edit.
        for _ in 0..6 {
            let played = usize::try_from(position(&h) - hit_frame).unwrap() / 64;
            assert_eq!(h.render(), [heard(played); 64], "gap after the edit");
        }
    }
    let pasted = h.next();
    assert!(pasted.error.is_none(), "{:?}", pasted.error);
    let (applied, _) = h.applied(applied);
    assert_eq!(pasted.state.project.assets().count(), 1);
    assert_eq!(verified(&pasted), original);
    let clips = pasted.state.project.track(track).unwrap().clips();
    assert_eq!(clips.len(), 2);
    assert!(
        clips.iter().any(|clip| clip.asset() == asset
            && clip.start() == start
            && clip.duration() == 32_768)
    );
    // The edit must reserve the performance page before taking over.
    for _ in 0..6 {
        let played = usize::try_from(position(&h) - hit_frame).unwrap() / 64;
        let block = h.render();
        assert_eq!(block, [heard(played); 64], "streamed handoff broke the hit");
    }

    // Undo restores the original placement without recycling the new clip ID.
    let mut expected = imported.state.project.snapshot();
    expected.next_id = pasted.state.project.snapshot().next_id;
    assert_eq!(h.run(Request::Undo).state.project.snapshot(), expected);
    h.applied(applied);
}

#[test]
fn browser_insert_audition_survives_publication_after_the_entire_clip() {
    for (quantized, looped) in [(false, false), (true, false), (false, true)] {
        late_browser_audition(quantized, looped);
    }
}

fn late_browser_audition(quantized: bool, looped: bool) {
    use hex_engine::playback::BrowserAuditionTiming;
    use hex_project::{BeatTime, Command, ResolvedInputGrid};
    use hex_session::import_batch_decode::AudioBatchContext;

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(16_384);
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "audition".into(),
        },
    )));
    let (applied, _) = h.applied(initial);
    let track = added.state.project.tracks()[0].id();
    // Exercise the compensated group route in the wrap case. Each real
    // callback render below is measured for allocation and deallocation.
    let applied = if looped {
        let grouped = h.run(Request::Edit(Command::from(
            hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
                name: "bus".into(),
            },
        )));
        assert!(grouped.error.is_none(), "{:?}", grouped.error);
        h.applied(applied).0
    } else {
        applied
    };
    let mixed = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::Gain { track, gain: 0.5 },
    )));
    let (applied, metadata) = h.applied(applied);
    let (revision, applied) = if looped {
        let looped = h.run(Request::Edit(Command::from(
            hex_project::TrackCommand::SetLoopRegion {
                start: 0,
                end: 512,
                enabled: true,
            },
        )));
        (looped.state.revision, h.applied(applied).0)
    } else {
        (mixed.state.revision, applied)
    };
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    assert!(h.render().iter().all(|frame| *frame == [0.0; 2]));
    let press = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .position
        .load(Acquire);
    let grid = if quantized {
        ResolvedInputGrid::fixed(mixed.state.project.meter_map(), BeatTime::ONE).unwrap()
    } else {
        ResolvedInputGrid::off()
    };
    let start = grid
        .snap_frame(mixed.state.project.tempo_map(), press)
        .unwrap();
    assert_eq!(start, if quantized { 0 } else { press });

    let (entered, resume, _) = h.probe_next_native_publication();
    let (request, _) = Request::browser_audio_batch(
        files.wav(48_000, 256),
        track,
        start,
        AudioBatchContext {
            project_generation: metadata.context.project_generation,
            revision,
            active_gesture: false,
        },
        Some(BrowserAuditionTiming {
            live_paste: None,
            output_identity: h.audio.as_ref().unwrap().control.output_identity().unwrap(),
            grid,
            transport_epoch: h
                .audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .transport_epoch
                .load(Acquire),
        }),
    )
    .unwrap();
    h.service.submit(request).unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    for _ in 0..6 {
        assert!(h.render().iter().all(|frame| *frame == [0.0; 2]));
    }
    let position = |h: &ResidentHarness| {
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .position
            .load(Acquire)
    };
    assert!(position(&h) >= start + 256);
    resume.send(()).unwrap();
    let imported = h.next();
    assert!(imported.error.is_none(), "{:?}", imported.error);
    let clip = &imported.state.project.track(track).unwrap().clips()[0];
    assert_eq!((clip.start(), clip.duration()), (start, 256));
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut audible = 0;
    let mut onset = None;
    loop {
        let before = h
            .audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .performance_frame
            .load(Acquire);
        let pcm = h.render();
        let status = h.audio.as_ref().unwrap().status().unwrap();
        assert!(status.playing.load(Acquire));
        assert_eq!(status.performance_frame.load(Acquire), before + 64);
        assert_eq!(
            position(&h),
            if looped {
                (before + 64) % 512
            } else {
                before + 64
            }
        );
        if status.applied_revision.load(Acquire) > applied {
            let expected = *onset.get_or_insert(if quantized { 24_000 } else { before });
            for (index, frame) in pcm.into_iter().enumerate() {
                let at = before + index as u64;
                if (expected..expected + 256).contains(&at) {
                    assert_eq!(frame, [0.125; 2], "wrong sample at {at}");
                    audible += 1;
                } else {
                    assert_eq!(frame, [0.0; 2], "sample duplicated at {at}");
                }
            }
            if before >= expected + 256 {
                break;
            }
        }
        assert!(Instant::now() < deadline, "import did not apply");
        std::thread::yield_now();
    }
    assert_eq!(audible, 256, "monitor must hear the whole late sample");
    if looped {
        // The live read survives the first wrap, then the saved clip plays
        // normally on a later pass from its authored onset.
        assert!(onset.unwrap() < 512 && onset.unwrap() + 256 > 512);
        let mut waits = 0;
        while position(&h) != start {
            assert!(waits < 8, "saved clip never reached");
            assert_eq!(h.render(), [[0.0; 2]; 64]);
            waits += 1;
        }
        assert_eq!(h.render(), [[0.125; 2]; 64]);
    }
    if !quantized && !looped {
        // Hold the real worker at publication longer than the whole hit.
        // Every h.render() also checks callback allocation and reclamation.
        let asset = clip.asset();
        let sources = imported.state.canonical_audio_source.as_ref().unwrap();
        let hex_session::AudioSourceBinding::Resident(audio) = &sources.sources()[&asset] else {
            panic!("resident source required")
        };
        let target = position(&h);
        let client = h.audio.as_ref().unwrap();
        let epoch = client.status().unwrap().transport_epoch.load(Acquire);
        let revision = client.status().unwrap().applied_revision.load(Acquire);
        let timing = BrowserAuditionTiming {
            live_paste: None,
            output_identity: client.control.output_identity().unwrap(),
            grid: ResolvedInputGrid::off(),
            transport_epoch: epoch,
        };
        let (entered, resume, _) = h.probe_next_native_publication();
        h.service
            .submit(Request::InsertProjectSample {
                project_generation: metadata.context.project_generation,
                revision: imported.state.revision,
                asset,
                destination: hex_session::import_batch::AudioBatchDestination::Track {
                    track,
                    start: target,
                },
                new_track_gain: None,
                warp: hex_project::AudioImportWarp::Off,
                audition_timing: Some(timing),
            })
            .unwrap();
        entered.recv_timeout(Duration::from_secs(2)).unwrap();
        h.audio.as_mut().unwrap().control.trigger_live_paste(
            hex_engine::playback::LivePaste {
                source_track: track,
                track,
                start: target,
                source_start: start,
                launch_frame: target,
                pcm_identity: audio.frames().as_ptr().addr(),
            },
            epoch,
            revision,
        );
        let blocks = std::array::from_fn::<_, 6, _>(|_| h.render());
        resume.send(()).unwrap();
        let pasted = h.next();
        assert!(pasted.error.is_none(), "{:?}", pasted.error);
        assert_eq!(blocks[..4], [[[0.125; 2]; 64]; 4]);
        assert_eq!(blocks[4..], [[[0.0; 2]; 64]; 2]);
        let deadline = Instant::now() + Duration::from_secs(2);
        while h
            .audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire)
            == revision
        {
            assert_eq!(h.render(), [[0.0; 2]; 64], "late double onset");
            assert!(Instant::now() < deadline);
        }
        assert_eq!(h.render(), [[0.0; 2]; 64]);
        let pasted_revision = h
            .audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire);
        let undone = h.run(Request::Undo);
        assert_eq!(undone.state.project.track(track).unwrap().clips().len(), 1);
        // Drain the first undo through the callback before asking the
        // single-publication channel to remove the original import.
        h.applied(pasted_revision);
    }
    let undone = h.run(Request::Undo);
    assert!(
        undone
            .state
            .project
            .track(track)
            .unwrap()
            .clips()
            .is_empty()
    );
}

#[test]
fn browser_insert_audition_keeps_superseded_tracks_silent_on_the_actual_callback() {
    use hex_engine::playback::BrowserAuditionTiming;
    use hex_project::{Command, ResolvedInputGrid};
    use hex_session::import_batch_decode::AudioBatchContext;

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    let mut state = h.next().state;
    let (mut applied, metadata) = h.applied(0);
    let mut tracks = Vec::new();
    for index in 0..3 {
        state = h
            .run(Request::Edit(Command::from(
                hex_project::TrackCommand::AddTrack {
                    name: index.to_string(),
                },
            )))
            .state;
        tracks.push(state.project.tracks().last().unwrap().id());
        applied = h.applied(applied).0;
    }
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    h.render();
    for (track, value) in tracks.into_iter().zip([4096, 8192, 16384]) {
        let path = files.constant_wav(&format!("sample-{value}.wav"), 48_000, 16_384, &[value]);
        let status = h.audio.as_ref().unwrap().status().unwrap();
        let start = status.position.load(Acquire);
        let (request, _) = Request::browser_audio_batch(
            path,
            track,
            start,
            AudioBatchContext {
                project_generation: metadata.context.project_generation,
                revision: state.revision,
                active_gesture: false,
            },
            Some(BrowserAuditionTiming {
                live_paste: None,
                output_identity: h.audio.as_ref().unwrap().control.output_identity().unwrap(),
                grid: ResolvedInputGrid::off(),
                transport_epoch: status.transport_epoch.load(Acquire),
            }),
        )
        .unwrap();
        state = h.run(request).state;
        applied = h.applied(applied).0;
        let level = f32::from(value) / 32768.0 * state.project.track(track).unwrap().gain();
        assert_eq!(h.render(), [[level; 2]; 64], "new audition on {track:?}");
    }
}

#[test]
fn browser_insert_audition_does_not_follow_a_restarted_output_with_the_same_epoch() {
    use hex_engine::playback::BrowserAuditionTiming;
    use hex_project::{Command, ResolvedInputGrid};
    use hex_session::import_batch_decode::AudioBatchContext;

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(16_384);
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "target".into(),
        },
    )));
    let (_, metadata) = h.applied(initial);
    let track = added.state.project.tracks()[0].id();

    let start_playing = |h: &mut ResidentHarness| {
        h.audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::Play)
            .unwrap();
        h.render();
        let audio = h.audio.as_ref().unwrap();
        let status = audio.status().unwrap();
        assert!(status.playing.load(Acquire));
        (
            audio.control.output_identity().unwrap(),
            status.transport_epoch.load(Acquire),
        )
    };
    let (original, epoch) = start_playing(&mut h);
    let (queued, _) = Request::browser_audio_batch(
        files.wav(48_000, 512),
        track,
        0,
        AudioBatchContext {
            project_generation: metadata.context.project_generation,
            revision: added.state.revision,
            active_gesture: false,
        },
        Some(BrowserAuditionTiming {
            live_paste: None,
            output_identity: original,
            grid: ResolvedInputGrid::off(),
            transport_epoch: epoch,
        }),
    )
    .unwrap();
    h.run(Request::RestartAudio {
        project_generation: metadata.context.project_generation,
        request_id: 1,
    });
    h.release_relinquished_output();
    h.wait_fresh_output(original);
    let (applied, _) = h.applied(0);
    let (replacement, new_epoch) = start_playing(&mut h);
    assert_ne!(replacement, original);
    assert_eq!(new_epoch, epoch);
    for _ in 0..10 {
        assert_eq!(h.render(), [[0.0; 2]; 64]);
    }
    let accepted = h.run(queued);
    let clip = &accepted.state.project.track(track).unwrap().clips()[0];
    assert_eq!((clip.start(), clip.duration()), (0, 512));
    let status = h.audio.as_ref().unwrap().status().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while status.applied_revision.load(Acquire) <= applied {
        assert_eq!(h.render(), [[0.0; 2]; 64]);
        assert!(
            Instant::now() < deadline,
            "placement did not reach the output"
        );
    }
    for _ in 0..8 {
        assert_eq!(h.render(), [[0.0; 2]; 64], "retired output audition");
    }
}

#[test]
fn browser_insert_audition_replaces_the_voice_and_does_not_restart_after_stop() {
    use hex_engine::playback::BrowserAuditionTiming;
    use hex_project::{Command, ResolvedInputGrid};
    use hex_session::import_batch_decode::AudioBatchContext;

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(16_384);
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "audition".into(),
        },
    )));
    let (applied, metadata) = h.applied(initial);
    let track = added.state.project.tracks()[0].id();
    let gain = added.state.project.track(track).unwrap().gain();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    h.render();

    let request = |h: &ResidentHarness, path, revision| {
        let status = h.audio.as_ref().unwrap().status().unwrap();
        let frame = status.position.load(Acquire);
        let epoch = status.transport_epoch.load(Acquire);
        let (request, _) = Request::browser_audio_batch(
            path,
            track,
            frame,
            AudioBatchContext {
                project_generation: metadata.context.project_generation,
                revision,
                active_gesture: false,
            },
            Some(BrowserAuditionTiming {
                live_paste: None,
                output_identity: h.audio.as_ref().unwrap().control.output_identity().unwrap(),
                grid: ResolvedInputGrid::off(),
                transport_epoch: epoch,
            }),
        )
        .unwrap();
        (request, frame, epoch)
    };
    let first_block = |h: &mut ResidentHarness, after| {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let pcm = h.render();
            let revision = h
                .audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .applied_revision
                .load(Acquire);
            if revision > after {
                break (revision, pcm);
            }
            assert!(Instant::now() < deadline, "import did not apply");
            std::thread::yield_now();
        }
    };

    let (initial, _, _) = request(&h, files.wav(48_000, 1024), added.state.revision);
    let first = h.run(initial);
    let (applied, pcm) = first_block(&mut h, applied);
    assert_eq!(pcm, [[0.25 * gain; 2]; 64]);

    let (replacement, _, _) = request(
        &h,
        files.constant_wav("replacement.wav", 48_000, 128, &[16_384]),
        first.state.revision,
    );
    let second = h.run(replacement);
    let (applied, pcm) = first_block(&mut h, applied);
    assert_eq!(pcm, [[0.5 * gain; 2]; 64]);
    assert_eq!(h.render(), [[0.5 * gain; 2]; 64]);
    // The previous authored sample may leave a right-hand overwrite fragment.
    // The two blocks above must contain only the new voice.

    let (entered, resume, _) = h.probe_next_native_publication();
    let (pending, captured_frame, epoch) = request(
        &h,
        files.constant_wav("late.wav", 48_000, 512, &[8192]),
        second.state.revision,
    );
    h.service.submit(pending).unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Stop)
        .unwrap();
    for _ in 0..8 {
        h.render();
    }
    let status = h.audio.as_ref().unwrap().status().unwrap();
    assert!(!status.playing.load(Acquire));
    assert_ne!(status.transport_epoch.load(Acquire), epoch);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::PlayFrom(12_000))
        .unwrap();
    assert_eq!(h.render(), [[0.0; 2]; 64]);
    resume.send(()).unwrap();
    let committed = h.next();
    assert!(committed.error.is_none(), "{:?}", committed.error);
    assert!(
        committed
            .state
            .project
            .track(track)
            .unwrap()
            .clips()
            .iter()
            .any(|clip| clip.start() == captured_frame),
        "the original placement remains a valid authored edit"
    );
    assert_eq!(first_block(&mut h, applied).1, [[0.0; 2]; 64]);
}

#[test]
fn linked_faders_leave_the_recording_source_in_place_until_release() {
    use hex_session::device_gesture::{GestureKey, GestureRequest, ParameterValue};
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(131_072);
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    h.run(Request::Import(files.wav(48_000, 131_072)));
    let (first, _) = h.applied(initial);
    let tracks = h.run(Request::Edit(
        hex_project::TrackCommand::AddTrack {
            name: "second".into(),
        }
        .into(),
    ));
    h.applied(first);
    let project = &tracks.state.project;
    let ids = [project.tracks()[0].id(), project.tracks()[1].id()];
    let group = hex_project::RelativeTrackGains::capture(project, ids[0], &ids).unwrap();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    for _ in 0..12 {
        h.render();
    }
    let audio = h.audio.as_mut().unwrap();
    let previous = audio.status().unwrap().recording_source().unwrap();
    let mut take = audio
        .control
        .start_bound_output_recording(previous)
        .unwrap();
    assert!(take.ready());
    let mut offset = 0;
    let mut render = |h: &ResidentHarness| {
        let mut pcm = [[0.; 2]; 64];
        h.callback
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .render_recording_fixture(&mut pcm, offset)
            .unwrap();
        offset += 64;
        let mut count = 0;
        assert_eq!(take.drain(|n, _, _| count += n), None);
        assert_eq!(count, pcm.len());
        take.source_binding().unwrap()
    };
    assert_eq!(render(&h), previous);
    for token in [1, 2] {
        let key = GestureKey {
            generation: 0,
            token,
        };
        for request in [
            GestureRequest::BeginTrackGains {
                key,
                group: Box::new(group),
            },
            GestureRequest::Change {
                key,
                sequence: 1,
                value: ParameterValue::Float(0.5),
            },
        ] {
            let event = h.run(Request::device_gesture(request));
            assert!(event.gesture_ack.is_some_and(|ack| ack.accepted));
            assert_eq!(render(&h), previous);
        }
        if token == 1 {
            h.run(Request::device_gesture(GestureRequest::Cancel { key }));
            assert_eq!(render(&h), previous);
        } else {
            let event = h.run(Request::device_gesture(GestureRequest::Commit {
                key,
                sequence: 2,
                manual_edit: true,
                value: ParameterValue::Float(0.5),
            }));
            for id in ids {
                assert_eq!(event.state.project.track(id).unwrap().gain(), 0.5);
            }
            let next = render(&h);
            assert_eq!(next.output_identity, previous.output_identity);
            assert_eq!(
                next.context.editor_revision,
                previous.context.editor_revision + 1
            );
            assert!(next.audio_revision > previous.audio_revision);
        }
    }
}

#[test]
fn track_balance_drag_keeps_playback_on_the_same_source_until_commit() {
    use hex_session::device_gesture::{GestureKey, GestureRequest, GestureTarget, ParameterValue};
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(131_072);
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 131_072)));
    let (applied, _) = h.applied(initial);
    let track = imported.state.project.tracks()[0].id();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    for _ in 0..12 {
        h.render();
    }
    let mut last = h.render()[63];
    assert_eq!(last, [0.25; 2]);
    for (token, pan, expected) in [(1, 0.75, [0.0625, 0.25]), (2, -0.5, [0.25, 0.125])] {
        let key = GestureKey {
            generation: 0,
            token,
        };
        for request in [
            GestureRequest::Begin {
                key,
                target: GestureTarget::TrackBalance { track },
            },
            GestureRequest::Change {
                key,
                sequence: 1,
                value: ParameterValue::Float(pan),
            },
        ] {
            let event = h.run(Request::device_gesture(request));
            assert!(event.gesture_ack.is_some_and(|ack| ack.accepted));
            assert_eq!(event.state.project.track(track).unwrap().balance(), 0.);
        }
        for _ in 0..12 {
            for frame in h.render() {
                for lane in 0..2 {
                    assert!(
                        (frame[lane] - last[lane]).abs() < 0.003,
                        "abrupt pan change"
                    );
                }
                last = frame;
            }
        }
        assert_eq!(
            h.audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .applied_revision
                .load(Acquire),
            applied,
            "a live pan change replaced the recording source"
        );
        assert_eq!(last, expected);
        if token == 1 {
            let event = h.run(Request::device_gesture(GestureRequest::Cancel { key }));
            assert!(event.gesture_ack.is_some_and(|ack| ack.accepted));
            for _ in 0..12 {
                for frame in h.render() {
                    assert!(
                        (frame[0] - last[0]).abs() < 0.003,
                        "abrupt pan cancellation"
                    );
                    assert_eq!(frame[1], 0.25);
                    last = frame;
                }
            }
            assert_eq!(last, [0.25; 2]);
        } else {
            let event = h.run(Request::device_gesture(GestureRequest::Commit {
                manual_edit: true,
                key,
                sequence: 2,
                value: ParameterValue::Float(pan),
            }));
            assert_eq!(event.state.project.track(track).unwrap().balance(), pan);
            for _ in 0..12 {
                for frame in h.render() {
                    assert_eq!(frame, expected, "pan jumped on release");
                }
            }
            assert!(
                h.audio
                    .as_ref()
                    .unwrap()
                    .status()
                    .unwrap()
                    .applied_revision
                    .load(Acquire)
                    > applied
            );
        }
    }
}

#[test]
fn track_gain_gesture_reaches_callback_without_a_pcm_step() {
    use hex_session::device_gesture::{GestureKey, GestureRequest, GestureTarget, ParameterValue};

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(131_072);
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 131_072)));
    (applied, _) = h.applied(applied);
    let track = imported.state.project.tracks()[0].id();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    for _ in 0..12 {
        h.render();
    }
    let mut last = h.render()[63];
    assert!((last[0] - 0.25).abs() < 1e-5);
    let key = GestureKey {
        generation: 0,
        token: 1,
    };
    let began = h.run(Request::device_gesture(GestureRequest::Begin {
        key,
        target: GestureTarget::TrackGain { track },
    }));
    assert!(began.gesture_ack.as_ref().is_some_and(|ack| ack.accepted));
    for (sequence, gain) in [(1, 0.0_f32), (2, 1.5_f32)] {
        h.service
            .submit(Request::device_gesture(GestureRequest::Change {
                key,
                sequence,
                value: ParameterValue::Float(gain),
            }))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut event = None;
        let mut max_step = 0.0_f32;
        let mut largest = (0.0, 0.0);
        let mut blocks = 0;
        loop {
            h.pump();
            for frame in h.render() {
                for lane in 0..2 {
                    let step = (frame[lane] - last[lane]).abs();
                    if step > max_step {
                        max_step = step;
                        largest = (last[lane], frame[lane]);
                    }
                }
                last = frame;
            }
            blocks += 1;
            if event.is_none() {
                event = h.service.try_event().ok();
            }
            let active = h
                .audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .applied_revision
                .load(Acquire);
            assert_eq!(active, applied, "gain change replaced the playing graph");
            if event
                .as_ref()
                .is_some_and(|event| event.gesture_ack.as_ref().is_some_and(|ack| ack.accepted))
                && (last[0] - 0.25 * gain).abs() < 1e-5
            {
                break;
            }
            assert!(
                blocks < 450,
                "track gain preview did not apply: {:?}",
                h.submitted
            );
            assert!(Instant::now() < deadline, "track gain preview timed out");
            std::thread::sleep(Duration::from_micros(200));
        }
        for _ in 0..12 {
            for frame in h.render() {
                for lane in 0..2 {
                    let step = (frame[lane] - last[lane]).abs();
                    if step > max_step {
                        max_step = step;
                        largest = (last[lane], frame[lane]);
                    }
                }
                last = frame;
            }
        }
        assert!(
            (last[0] - 0.25 * gain).abs() < 1e-5,
            "gain {gain}: {last:?}"
        );
        assert!(
            max_step < 0.003,
            "gain {gain}: PCM step {max_step}, {largest:?}"
        );
    }
    let cancelled = h.run(Request::device_gesture(GestureRequest::Cancel { key }));
    assert!(cancelled.gesture_ack.is_some_and(|ack| ack.accepted));
    for _ in 0..12 {
        for frame in h.render() {
            assert!((frame[0] - last[0]).abs() < 0.003);
            last = frame;
        }
    }
    assert!((last[0] - 0.25).abs() < 1e-5);
    assert_eq!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire),
        applied
    );
    let key = GestureKey { token: 2, ..key };
    for request in [
        GestureRequest::Begin {
            key,
            target: GestureTarget::TrackGain { track },
        },
        GestureRequest::Change {
            key,
            sequence: 1,
            value: ParameterValue::Float(1.5),
        },
    ] {
        assert!(
            h.run(Request::device_gesture(request))
                .gesture_ack
                .is_some_and(|ack| ack.accepted)
        );
    }
    for _ in 0..12 {
        last = h.render()[63];
    }
    assert!((last[0] - 0.375).abs() < 1e-5);
    let committed = h.run(Request::device_gesture(GestureRequest::Commit {
        manual_edit: true,
        key,
        sequence: 3,
        value: ParameterValue::Float(1.5),
    }));
    assert_eq!(committed.state.project.track(track).unwrap().gain(), 1.5);
    (applied, _) = h.applied(applied);
    for (request, expected) in [(Request::Undo, 1.0), (Request::Redo, 1.5)] {
        let event = h.run(request);
        assert_eq!(event.state.project.track(track).unwrap().gain(), expected);
        (applied, _) = h.applied(applied);
        for _ in 0..12 {
            last = h.render()[63];
        }
        assert!((last[0] - 0.25 * expected).abs() < 1e-5);
    }
}

pub(crate) static APPLIED_LIVE_PREVIEWS: AtomicU64 = AtomicU64::new(0);
pub(crate) static CONFIRMED_TEST_INTERRUPTS: AtomicU64 = AtomicU64::new(0);
pub(crate) static CONFIRMED_TEST_POINTS: AtomicU64 = AtomicU64::new(0);
pub(crate) static CONFIRMED_TEST_READY: AtomicU64 = AtomicU64::new(0);
pub(crate) static CONFIRMED_TEST_ENDS: AtomicU64 = AtomicU64::new(0);
pub(crate) static CONFIRMED_TEST_NOOPS: AtomicU64 = AtomicU64::new(0);
/// Copied original SDK receipts for the independent recorded-versus-authored
/// replay oracle. This is test/control-side custody, never callback work.
pub(crate) static SESSION_RECORDING_OBSERVATIONS: Mutex<
    Vec<hex_session::service::PluginParameterObservation>,
> = Mutex::new(Vec::new());
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[allow(dead_code)]
pub(crate) enum EditorRecordingProbe {
    Prepare(
        hex_session::service::PluginEditorRecordingInput,
        SyncSender<Result<hex_session::service::PluginParameterObservation, String>>,
    ),
    Start(
        hex_session::device_gesture::GestureKey,
        SyncSender<Result<(), String>>,
    ),
    Take(SyncSender<Option<hex_session::service::PluginParameterObservation>>),
    EditorFrontier(
        hex_audio::plugin_effects::EffectBinding,
        SyncSender<Option<u64>>,
    ),
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    RetiringBatch(
        hex_audio::plugin_effects::EffectBinding,
        SyncSender<Option<hex_session::service::RetiringEditorBatch>>,
    ),
}

struct ResidentSink {
    inner: NativeAudioSink,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    control_polls: Arc<AtomicU64>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    editor_recording_probe: Arc<Mutex<Option<EditorRecordingProbe>>>,
    initial_rate: u32,
    refuse: Arc<AtomicBool>,
    budget_refuse: Arc<AtomicBool>,
    loop_witness_fault: Arc<AtomicU8>,
    pending_present: Arc<AtomicBool>,
    file_publication_waiting: Arc<AtomicBool>,
    cancel_reused_files: Arc<AtomicBool>,
    pending_observation_generation: Arc<AtomicU64>,
    observation_blocked: Arc<AtomicBool>,
    publication_probe: Arc<Mutex<Option<PublicationProbe>>>,
    confirmation_probe: Arc<Mutex<Option<ConfirmationProbe>>>,
    device_insert_probe: Arc<DeviceInsertProbe>,
}
#[derive(Default)]
pub(crate) struct DeviceInsertProbe {
    // Keep older fixtures on their submission-only contract. The insertion
    // fixture opts into and retains the exact production callback receipt.
    enabled: AtomicBool,
    submitted: Mutex<Option<DeviceInsertGate>>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    foreign_binding: Mutex<Option<ForeignDeviceInsertProbe>>,
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[allow(dead_code)]
impl DeviceInsertProbe {
    pub(crate) fn next_submitted(
        &self,
    ) -> (
        mpsc::Receiver<hex_session::service::ResidentGraphSubmission>,
        SyncSender<()>,
    ) {
        self.enabled
            .store(true, std::sync::atomic::Ordering::Release);
        let (ready, submitted) = mpsc::sync_channel(1);
        let (resume, resumed) = mpsc::sync_channel(1);
        let previous = self.submitted.lock().unwrap().replace(DeviceInsertGate {
            ready,
            resume: resumed,
        });
        assert!(previous.is_none());
        (submitted, resume)
    }

    pub(crate) fn observe_next_foreign_binding(
        &self,
        track: hex_project::TrackId,
        device: hex_project::DeviceId,
    ) -> mpsc::Receiver<Option<PreparedForeignSource>> {
        self.observe_foreign_binding(Some(track), device)
    }

    pub(crate) fn observe_next_foreign_effect_binding(
        &self,
        device: hex_project::DeviceId,
    ) -> mpsc::Receiver<Option<PreparedForeignSource>> {
        self.observe_foreign_binding(None, device)
    }

    fn observe_foreign_binding(
        &self,
        instrument_track: Option<hex_project::TrackId>,
        device: hex_project::DeviceId,
    ) -> mpsc::Receiver<Option<PreparedForeignSource>> {
        let (ready, binding) = mpsc::sync_channel(1);
        let previous = self
            .foreign_binding
            .lock()
            .unwrap()
            .replace(ForeignDeviceInsertProbe {
                instrument_track,
                device,
                ready,
            });
        assert!(previous.is_none());
        binding
    }
}
struct DeviceInsertGate {
    ready: SyncSender<hex_session::service::ResidentGraphSubmission>,
    resume: mpsc::Receiver<()>,
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
struct ForeignDeviceInsertProbe {
    instrument_track: Option<hex_project::TrackId>,
    device: hex_project::DeviceId,
    ready: SyncSender<Option<PreparedForeignSource>>,
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
type PreparedForeignSource = (
    hex_engine::ProcessorChainOwner,
    hex_audio::plugin_effects::EffectBinding,
);
struct ConfirmationProbe {
    stage: ProbeStage,
    ready: SyncSender<()>,
    resume: mpsc::Receiver<()>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ProbeStage {
    ParameterConfirmation,
    ReplayCapture,
    NativeDefinition,
    NativeSourceLookup,
    SaveCapture,
}
struct PublicationProbe {
    ready: SyncSender<()>,
    resume: mpsc::Receiver<()>,
    busy: SyncSender<()>,
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) fn emit_replay_fixture_edit(trace: &std::path::Path) {
    let release =
        std::path::PathBuf::from(std::env::var_os("HEX_ORIGINAL_EDITOR_RELEASE_DIR").unwrap());
    std::fs::write(release.join(trace.file_stem().unwrap()), b"edit").unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if std::fs::read(trace)
            .ok()
            .is_some_and(|trace| trace.get(..4) == Some(&25_i32.to_le_bytes()))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "original SDK did not emit its edit"
        );
        std::thread::yield_now();
    }
}

impl WorkerAudioSink for ResidentSink {
    fn resident_transport_epoch(&mut self) -> Option<u64> {
        self.inner.resident_transport_epoch()
    }

    fn bound_recording_active(&mut self) -> bool {
        self.inner.bound_recording_active()
    }

    fn set_curve_preview(
        &mut self,
        context: AudioSourceContext,
        key: hex_session::device_gesture::GestureKey,
        patch: hex_engine::CurvePreview,
    ) -> bool {
        self.inner.set_curve_preview(context, key, patch)
    }

    fn set_track_gain_preview(
        &mut self,
        context: AudioSourceContext,
        key: hex_session::device_gesture::GestureKey,
        gain: hex_engine::TrackGainPreview,
    ) -> bool {
        self.inner.set_track_gain_preview(context, key, gain)
    }

    fn set_live_parameter_preview(
        &mut self,
        context: AudioSourceContext,
        key: hex_session::device_gesture::GestureKey,
        batch: hex_engine::NativeTransientBatch,
    ) -> bool {
        self.inner.set_live_parameter_preview(context, key, batch)
    }

    fn clear_live_parameter_preview(
        &mut self,
        context: AudioSourceContext,
        key: hex_session::device_gesture::GestureKey,
    ) -> bool {
        self.inner.clear_live_parameter_preview(context, key)
    }

    fn has_live_parameter_preview(&self, key: hex_session::device_gesture::GestureKey) -> bool {
        self.inner.has_live_parameter_preview(key)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn retiring_editor_replay_ready(&self) -> bool {
        self.inner.retiring_editor_replay_ready()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn prepare_retiring_editor_replay_restore(
        &mut self,
        context: AudioSourceContext,
    ) -> Result<bool, String> {
        self.inner.prepare_retiring_editor_replay_restore(context)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn prepare_plugin_editor_close(
        &mut self,
        context: AudioSourceContext,
        attempt: &std::sync::Weak<hex_session::service::PluginEditorCloseAttempt>,
    ) -> hex_session::service::PluginEditorCloseAdmission {
        self.inner.prepare_plugin_editor_close(context, attempt)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn retiring_editor_close_blocker(
        &self,
    ) -> Option<hex_session::service::RetiringEditorCloseBlocker> {
        self.inner.retiring_editor_close_blocker()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn next_retiring_editor_replay(&mut self) -> Option<hex_session::service::RetiringEditorBatch> {
        let batch = self.inner.next_retiring_editor_replay()?;
        if std::env::var_os("HEX_EXPECT_RETIRING_MIXED_BATCH").is_some() {
            let cut = batch.predecessor_admitted_through.unwrap();
            assert_eq!(cut, 3);
            assert!(batch.events().iter().any(|edit| {
                edit.sequence <= cut
                    && edit.kind == hex_session::service::RetiringEditorEventKind::Perform
                    && edit.parameter == 0
                    && edit.normalized == 0.5
            }));
        }
        if let Ok(shape) = std::env::var("HEX_EXPECT_RETIRING_EARLIER_GROUP") {
            use hex_session::service::RetiringEditorEventKind::{GroupEnd, Perform};
            let cut = batch.predecessor_admitted_through.unwrap();
            let terminal = batch.events().last().unwrap();
            let (expected_cut, expected_terminal) = match shape.as_str() {
                "complete" => (12, 12),
                "spanning" => (5, 8),
                _ => panic!("unknown earlier group shape: {shape}"),
            };
            assert_eq!(cut, expected_cut);
            assert_eq!(
                (terminal.sequence, terminal.kind),
                (expected_terminal, GroupEnd)
            );
            let values: Vec<_> = batch
                .events()
                .iter()
                .filter(|edit| edit.kind == Perform)
                .map(|edit| (edit.sequence <= cut, edit.parameter, edit.normalized))
                .collect();
            assert_eq!(values, [(true, 0, 0.75), (true, 11, 0.5)]);
        }
        Some(batch)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn capture_retiring_editor_replay(
        &mut self,
        batch: &hex_session::service::RetiringEditorBatch,
        mode: hex_session::service::RetiringEditorReplayMode<'_>,
    ) -> Result<hex_session::service::PluginParameterCapture, String> {
        if std::env::var_os("HEX_EXPECT_RETIRING_ORDERED_COHORTS").is_some() {
            use hex_session::service::RetiringEditorReplayMode::Apply;
            let Apply {
                verify_existing,
                cohorts,
                ..
            } = mode
            else {
                panic!("the original SDK cohorts need their own writes");
            };
            assert!(verify_existing.is_empty());
            assert_eq!(
                cohorts,
                [vec![(0, 0.75), (11, 0.5)], vec![(0, 0.25), (11, 0.25)]]
            );
        }
        if let Some(probe) = self
            .confirmation_probe
            .lock()
            .unwrap()
            .take_if(|probe| probe.stage == ProbeStage::ReplayCapture)
        {
            self.inner.plugins.replay_capture_gate = Some((probe.ready, probe.resume));
        }
        let captured = self.inner.capture_retiring_editor_replay(batch, mode);
        if captured.is_ok() && std::env::var_os("HEX_REPLAY_TEST_REFUSE").is_some() {
            let release = std::path::PathBuf::from(
                std::env::var_os("HEX_ORIGINAL_EDITOR_RELEASE_DIR").unwrap(),
            );
            if let Ok(trace) = std::fs::read_to_string(release.join("after-replay")) {
                emit_replay_fixture_edit(std::path::Path::new(&trace));
            }
            self.refuse
                .store(true, std::sync::atomic::Ordering::Release);
        }
        captured
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn finish_retiring_editor_replay(
        &mut self,
        batch: &hex_session::service::RetiringEditorBatch,
        disposition: hex_session::service::RetiringEditorReplayDisposition,
    ) -> Result<hex_session::service::RetiringEditorReplayCompletion, String> {
        self.inner.finish_retiring_editor_replay(batch, disposition)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn accept_retiring_editor_batch(
        &mut self,
        batch: &hex_session::service::RetiringEditorBatch,
    ) -> Result<(), String> {
        self.inner.accept_retiring_editor_batch(batch)
    }

    fn capture_plugin_states(
        &mut self,
        input: hex_session::service::PluginStateCaptureInput<'_>,
    ) -> Result<Vec<hex_session::service::PluginStateCapture>, String> {
        let probe = self
            .confirmation_probe
            .lock()
            .unwrap()
            .take_if(|probe| probe.stage == ProbeStage::SaveCapture);
        if let Some(probe) = probe {
            probe.ready.send(()).unwrap();
            probe.resume.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        self.inner.capture_plugin_states(input)
    }
    fn finish_plugin_state_save(&mut self, context: AudioSourceContext, saved: bool) {
        self.inner.finish_plugin_state_save(context, saved);
    }
    fn begin_request(&mut self, cancellation: hex_session::service::RequestCancellation) {
        self.inner.begin_request(cancellation);
    }
    fn finish_resident_effect_edit(&mut self, context: AudioSourceContext, accepted: bool) {
        self.inner.finish_resident_effect_edit(context, accepted);
    }
    fn plugin_state_restore_pending(&self, context: AudioSourceContext) -> bool {
        self.inner.plugin_state_restore_pending(context)
    }
    fn plugin_state_restore_ready(&self) -> Option<AudioSourceContext> {
        self.inner.plugin_state_restore_ready()
    }
    fn finish_plugin_state_restore(
        &mut self,
        context: AudioSourceContext,
        result: Result<(), &str>,
    ) {
        self.inner.finish_plugin_state_restore(context, result);
    }
    fn plugin_parameter_requires_stopped_restore(
        &mut self,
        context: AudioSourceContext,
        origin: hex_session::device_gesture::PluginParameterOrigin,
    ) -> Result<bool, String> {
        self.inner
            .plugin_parameter_requires_stopped_restore(context, origin)
    }
    fn prepare_stopped_playback_restore(
        &mut self,
        context: AudioSourceContext,
    ) -> Result<Option<bool>, String> {
        self.inner.prepare_stopped_playback_restore(context)
    }
    fn stopped_playback_restore_ready(&self) -> bool {
        self.inner.stopped_playback_restore_ready()
    }
    fn cancel_stopped_playback_restore(&mut self) {
        self.inner.cancel_stopped_playback_restore();
    }
    fn prepare_plugin_effect(
        &mut self,
        input: hex_session::service::PluginEffectPreparation<'_>,
    ) -> Result<hex_session::service::PluginEffectPreparationState, String> {
        self.inner.prepare_plugin_effect(input)
    }
    fn plugin_effect_ready(&self) -> bool {
        self.inner.plugin_effect_ready()
    }
    fn toggle_plugin_editor(&mut self, generation: u64, device: u64) -> Result<(), String> {
        self.inner.toggle_plugin_editor(generation, device)
    }
    fn prepare_plugin_parameter_gesture(
        &mut self,
        input: hex_session::service::PluginParameterGestureInput<'_>,
    ) -> Result<
        hex_session::service::PluginParameterGestureResult,
        hex_session::service::PluginParameterGestureError,
    > {
        use hex_session::device_gesture::PluginGesturePreparation;
        let case = std::env::var("HEX_DESKTOP_INSTRUMENT_TAKEOVER_CASE").unwrap_or_default();
        let retire = matches!(
            case.as_str(),
            "delivery_retire" | "touch_close_pending" | "touch_close_queued"
        );
        let touch = case.starts_with("touch");
        let close = case == "touch_close_begin"
            && matches!(input.operation(), PluginGesturePreparation::Begin { .. })
            || case == "touch_close_point"
                && matches!(input.operation(), PluginGesturePreparation::Preview(_))
            || case == "touch_close_restored"
                && matches!(input.operation(), PluginGesturePreparation::Commit(_));
        let preview = matches!(input.operation(), PluginGesturePreparation::Preview(_));
        let confirm = touch || (retire || case == "delivery") && preview;
        let expected = match input.operation() {
            PluginGesturePreparation::Begin { snapshot, .. }
            | PluginGesturePreparation::Preview(snapshot)
            | PluginGesturePreparation::Commit(snapshot)
            | PluginGesturePreparation::Restore { snapshot, .. } => snapshot,
        };
        let result = self.inner.prepare_plugin_parameter_gesture(if touch {
            input.with_touch_recording()
        } else if confirm {
            input.with_delivery_confirmation()
        } else {
            input
        });
        if confirm {
            if close {
                assert!(result.is_ok());
                self.inner.relinquish_output();
            }
            if retire && preview {
                assert!(result.is_err());
                self.inner.relinquish_output();
            }
            while let Some(observation) = self.inner.take_plugin_parameter_observation() {
                use hex_session::service::PluginParameterObservation as Observation;
                match observation {
                    Observation::Grouped(_) => {
                        panic!("generic parameter gesture emitted a grouped editor observation");
                    }
                    Observation::Ready {
                        key,
                        context,
                        target,
                        source,
                        ..
                    } => {
                        assert_eq!(key, expected.key);
                        assert_eq!(context.project_generation, key.generation);
                        assert_eq!(
                            source.target,
                            hex_session::service::DeviceCaptureTarget::Vst3(target)
                        );
                        assert_eq!(source.sample_rate, self.initial_rate);
                        assert_eq!(
                            CONFIRMED_TEST_POINTS.load(std::sync::atomic::Ordering::Relaxed),
                            CONFIRMED_TEST_ENDS.load(std::sync::atomic::Ordering::Relaxed)
                        );
                        CONFIRMED_TEST_READY.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    Observation::Delivered(point) | Observation::Restored(point) => {
                        assert_eq!(point.key, expected.key);
                        assert!(point.sequence <= expected.sequence);
                        assert_eq!(point.source.sample_rate, self.initial_rate);
                        assert_eq!(
                            point.source.target,
                            hex_session::service::DeviceCaptureTarget::Vst3(point.target)
                        );
                        assert_eq!(point.application.parameter, point.target.parameter);
                        assert_eq!(point.application.binding, point.target.binding);
                        assert!(
                            point.delivery_performance_frame
                                >= point.application.origin.performance_frame
                        );
                        match point.application.value {
                            hex_session::service::automation_draft::Vst3ApplicationValue::Value(
                                value,
                            ) => {
                                assert_eq!(value, expected.plugin_value.unwrap().normalized());
                                CONFIRMED_TEST_POINTS
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            }
                            hex_session::service::automation_draft::Vst3ApplicationValue::Restored => {
                                CONFIRMED_TEST_ENDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            }
                        }
                    }
                    Observation::Unchanged { key } => {
                        assert_eq!(key, expected.key);
                        CONFIRMED_TEST_NOOPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    Observation::Interrupted {
                        key,
                        context,
                        target,
                        source,
                        ..
                    } => {
                        assert!(case.starts_with("touch_close_"));
                        assert_eq!(key, expected.key);
                        assert_eq!(context.project_generation, key.generation);
                        assert_eq!(
                            source.target,
                            hex_session::service::DeviceCaptureTarget::Vst3(target)
                        );
                        assert_eq!(
                            CONFIRMED_TEST_POINTS.load(std::sync::atomic::Ordering::Relaxed),
                            u64::from(case != "touch_close_begin")
                        );
                        CONFIRMED_TEST_INTERRUPTS
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
        }
        result
    }
    fn prepare_plugin_editor_recording(
        &mut self,
        input: hex_session::service::PluginEditorRecordingInput,
    ) -> Result<hex_session::service::PluginParameterObservation, String> {
        self.inner.prepare_plugin_editor_recording(input)
    }
    fn start_plugin_editor_recording(
        &mut self,
        key: hex_session::device_gesture::GestureKey,
    ) -> Result<(), String> {
        self.inner.start_plugin_editor_recording(key)
    }
    fn cancel_plugin_editor_recording(
        &mut self,
        key: hex_session::device_gesture::GestureKey,
    ) -> bool {
        self.inner.cancel_plugin_editor_recording(key)
    }
    fn take_plugin_parameter_observation(
        &mut self,
    ) -> Option<hex_session::service::PluginParameterObservation> {
        let observation = self.inner.take_plugin_parameter_observation();
        if (std::env::var("HEX_DESKTOP_ORIGINAL_EDITOR_RECORDING_CHILD")
            .is_ok_and(|case| case == "session" || case.starts_with("group-"))
            || std::env::var("HEX_DESKTOP_INSTRUMENT_TAKEOVER_CASE").is_ok_and(|case| {
                case.starts_with("session_record")
                    || matches!(
                        case.as_str(),
                        "session_first_lane" | "session_first_lane_with_other"
                    )
                    || case == "session_recover"
                    || case.starts_with("session_writer_")
            }))
            && let Some(observation) = observation.as_ref()
        {
            let mut originals = SESSION_RECORDING_OBSERVATIONS.lock().unwrap();
            assert!(originals.len() < 8, "one bounded recording oracle");
            originals.push(observation.clone());
        }
        observation
    }
    fn device_automation_source(
        &mut self,
        context: hex_engine::AudioSourceContext,
        target: hex_session::service::DeviceCaptureTarget,
        unarmed_native_submission: Option<hex_session::service::ResidentGraphSubmission>,
    ) -> Result<Option<hex_session::service::DeviceAutomationSource>, String> {
        self.inner
            .device_automation_source(context, target, unarmed_native_submission)
    }
    fn confirm_plugin_parameter_publication(
        &mut self,
        context: AudioSourceContext,
        acceptance: hex_session::service::ResidentPublicationAcceptance,
    ) -> Result<(), hex_session::service::PluginParameterGestureError> {
        let probe = self
            .confirmation_probe
            .lock()
            .unwrap()
            .take_if(|probe| probe.stage == ProbeStage::ParameterConfirmation);
        if let Some(probe) = probe {
            probe.ready.send(()).unwrap();
            probe.resume.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        self.inner
            .confirm_plugin_parameter_publication(context, acceptance)
    }
    fn confirm_source_effect_publication(
        &mut self,
        context: AudioSourceContext,
        acceptance: ResidentPublicationAcceptance,
    ) -> Result<(), String> {
        // A headless fixture must pump the real callback while the service
        // waits for the source graph's exact publication acknowledgement.
        self.file_publication_waiting
            .store(true, std::sync::atomic::Ordering::Release);
        let result = self
            .inner
            .confirm_source_effect_publication(context, acceptance);
        self.file_publication_waiting
            .store(false, std::sync::atomic::Ordering::Release);
        result
    }
    fn source_page_retry_predecessor(
        &mut self,
        failed: hex_session::service::ResidentGraphSubmission,
    ) -> Option<hex_session::service::ResidentRuntimeLoop> {
        self.inner.source_page_retry_predecessor(failed)
    }

    fn confirm_resident_tempo_edit(
        &mut self,
        context: AudioSourceContext,
        acceptance: ResidentPublicationAcceptance,
    ) -> Result<hex_session::service::ResidentTempoEditOutcome, String> {
        self.file_publication_waiting
            .store(true, std::sync::atomic::Ordering::Release);
        let result = self.inner.confirm_resident_tempo_edit(context, acceptance);
        self.file_publication_waiting
            .store(false, std::sync::atomic::Ordering::Release);
        result
    }
    fn finish_plugin_parameter_commit(
        &mut self,
        context: AudioSourceContext,
        key: hex_session::device_gesture::GestureKey,
        sequence: u64,
        accepted: bool,
    ) {
        self.inner
            .finish_plugin_parameter_commit(context, key, sequence, accepted);
    }
    fn query_plugin_parameters(
        &mut self,
        query: hex_session::service::PluginParameterQuery,
    ) -> Result<(), String> {
        self.inner.query_plugin_parameters(query)
    }
    fn plugin_parameters_ready(&self) -> bool {
        self.inner.plugin_parameters_ready()
    }
    fn take_plugin_parameters(&mut self) -> Option<hex_session::service::PluginParameterResult> {
        self.inner.take_plugin_parameters()
    }
    fn query_plugin_parameter_conversion(
        &mut self,
        query: hex_session::service::PluginParameterConversionQuery,
    ) -> Result<(), String> {
        self.inner.query_plugin_parameter_conversion(query)
    }
    fn plugin_parameter_conversion_ready(&self) -> bool {
        self.inner.plugin_parameter_conversion_ready()
    }
    fn take_plugin_parameter_conversion(
        &mut self,
    ) -> Option<hex_session::service::PluginParameterConversionResult> {
        self.inner.take_plugin_parameter_conversion()
    }
    fn plugin_editor_ready(&self) -> bool {
        self.inner.plugin_editor_ready()
    }
    fn take_plugin_editor_result(&mut self, generation: u64) -> Option<Result<bool, String>> {
        self.inner.take_plugin_editor_result(generation)
    }
    fn finish_plugin_effect(
        &mut self,
        control: &Arc<hex_session::service::PluginEffectControl>,
        accepted: bool,
    ) {
        self.inner.finish_plugin_effect(control, accepted);
    }
    fn prepare_resident_effects(
        &mut self,
        input: hex_session::service::ResidentEffectPreparation<'_>,
        prepare: &mut dyn FnMut(
            &hex_engine::AudioCandidateEffects<'_, '_>,
        )
            -> Result<hex_engine::PreparedRevision, hex_engine::Invalid>,
    ) -> Result<Option<hex_engine::PreparedRevision>, String> {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some(probe) = self
            .confirmation_probe
            .lock()
            .unwrap()
            .take_if(|probe| probe.stage == ProbeStage::NativeDefinition)
        {
            self.inner.plugins.definition_gate = Some((probe.ready, probe.resume));
        }
        if let Some(probe) = self
            .confirmation_probe
            .lock()
            .unwrap()
            .take_if(|probe| probe.stage == ProbeStage::NativeSourceLookup)
        {
            probe.ready.send(()).unwrap();
            probe.resume.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        self.inner.prepare_resident_effects(input, prepare)
    }
    fn can_reuse_resident_effects_for_incremental(
        &mut self,
        input: hex_session::service::ResidentEffectPreparation<'_>,
        current: &hex_engine::PreparedRevision,
    ) -> Result<bool, String> {
        // A definition probe explicitly exercises compilation under contention.
        // Leave it armed for prepare_resident_effects instead of reusing the binding.
        if self
            .confirmation_probe
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|probe| probe.stage == ProbeStage::NativeDefinition)
        {
            return Ok(false);
        }
        self.inner
            .can_reuse_resident_effects_for_incremental(input, current)
    }
    fn begin_stopped_foreign_history(
        &mut self,
        predecessor: hex_session::service::ResidentGraphSubmission,
        context: AudioSourceContext,
    ) -> Result<bool, String> {
        self.inner
            .begin_stopped_foreign_history(predecessor, context)
    }
    fn confirm_stopped_foreign_history(
        &mut self,
        context: AudioSourceContext,
        accepted: hex_session::service::ResidentPublicationAcceptance,
    ) -> Result<(), String> {
        self.inner
            .confirm_stopped_foreign_history(context, accepted)
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn received_foreign_program_on_control(
        &mut self,
        binding: hex_audio::plugin_effects::EffectBinding,
    ) -> hex_engine::ForeignProgramFrontier {
        self.inner.received_foreign_program_on_control(binding)
    }
    fn prepare_offline_bounce(
        &mut self,
        input: hex_session::service::ResidentEffectPreparation<'_>,
        control: &hex_export::ExportControl,
    ) -> Result<Option<Box<dyn hex_session::service::OfflineBounceSource>>, String> {
        self.inner.prepare_offline_bounce(input, control)
    }
    fn ordinary_source_reservation(&self) -> Option<hex_session::SourcePlanReservation> {
        self.inner.ordinary_source_reservation()
    }
    fn prepare_resident_file_metadata(
        &mut self,
        input: hex_session::service::ResidentFileInput<'_>,
    ) -> Result<Option<hex_session::service::ResidentFileMetadata>, String> {
        self.inner.prepare_resident_file_metadata(input)
    }
    fn publish_resident_transition(
        &mut self,
        request: hex_session::service::ResidentPublicationRequest<'_>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
        if self.cancel_reused_files.swap(false, Acquire) {
            let files = request.inputs.files.as_ref().unwrap();
            assert!(
                self.inner
                    .poll_resident_files(files.sources, || false)
                    .unwrap()
            );
            let cancelled = AtomicBool::new(true);
            let earlier = hex_session::service::ResidentFilePublication {
                sources: files.sources,
                shutdown: files.shutdown,
                cancel: Some(&cancelled),
            };
            let error = self
                .inner
                .prepare_resident_publication_files(
                    &request.playback,
                    request.metadata,
                    request.policy,
                    Some(&earlier),
                )
                .unwrap_err();
            assert!(error.contains("cancelled"));
            let reusable = self
                .inner
                .poll_resident_files(files.sources, || false)
                .unwrap();
            self.cancel_reused_files
                .store(!reusable, std::sync::atomic::Ordering::Release);
        }
        self.file_publication_waiting.store(
            request.inputs.files.is_some(),
            std::sync::atomic::Ordering::Release,
        );
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if matches!(
            request.policy,
            ResidentPublicationPolicy::DeviceInsert { .. }
        ) && let Some(probe) = self
            .device_insert_probe
            .foreign_binding
            .lock()
            .unwrap()
            .take()
        {
            let binding = if let Some(track) = probe.instrument_track {
                request
                    .playback
                    .foreign_instrument_binding_on_control(track, probe.device)
            } else {
                let mut nodes = request
                    .playback
                    .foreign_nodes_on_control()
                    .filter(|node| node.device_id == probe.device.value());
                let observed = nodes
                    .next()
                    .and_then(|node| Some((node.owner, node.foreign_processor()?.binding()?)));
                assert!(nodes.next().is_none(), "duplicate prepared foreign device");
                observed
            };
            probe.ready.try_send(binding).unwrap();
        }
        let refuse = self.refuse.load(Acquire);
        if let Some(probe) = self.publication_probe.lock().unwrap().take() {
            self.inner.hooks.native_graph_gate = Some((probe.ready, probe.resume));
            self.inner.hooks.native_graph_busy_observer = Some(probe.busy);
        }
        let policy = request.policy;
        let context = request.metadata.context;
        let result = self
            .inner
            .publish_resident_transition(request, &mut |actual| {
                admit(actual)?;
                if refuse {
                    Err("fixture final admission refusal".into())
                } else {
                    Ok(())
                }
            });
        self.inner.hooks.native_graph_gate = None;
        self.inner.hooks.native_graph_busy_observer = None;
        self.file_publication_waiting
            .store(false, std::sync::atomic::Ordering::Release);
        if let Ok(ResidentPublicationAcceptance::Submitted {
            output_identity,
            audio_revision,
        }) = result.as_ref()
            && matches!(policy, ResidentPublicationPolicy::DeviceInsert { .. })
        {
            let probe = self.device_insert_probe.submitted.lock().unwrap().take();
            if let Some(probe) = probe
                && probe
                    .ready
                    .send(hex_session::service::ResidentGraphSubmission {
                        output_identity: *output_identity,
                        audio_revision: *audio_revision,
                        context,
                    })
                    .is_ok()
            {
                let _ = probe.resume.recv_timeout(Duration::from_secs(2));
            }
        }
        result
    }
    fn streamed_exporter(&self) -> Option<hex_session::service::StreamedExporter> {
        self.inner.streamed_exporter()
    }
    fn streamed_bouncer(&self) -> Option<hex_session::StreamedBouncer> {
        self.inner.streamed_bouncer()
    }
    fn prepare_scene_pages(
        &self,
        prepared: &hex_engine::PreparedRevision,
        files: &hex_session::service::ResidentFileSet,
        scene: hex_session::service::MetronomeScene,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Box<dyn hex_session::service::ScenePages>, String> {
        self.inner
            .prepare_scene_pages(prepared, files, scene, cancel)
    }

    fn resident_file_seek_preparer(
        &self,
    ) -> Option<hex_session::service::ResidentFileSeekPreparer> {
        self.inner.resident_file_seek_preparer()
    }
    fn resident_file_seek_storage_bytes(
        &self,
        prepared: &hex_engine::PreparedRevision,
        sources: &hex_session::service::ResidentFileSet,
    ) -> Result<usize, String> {
        self.inner
            .resident_file_seek_storage_bytes(prepared, sources)
    }

    fn running_resident_power_off(
        &mut self,
        context: AudioSourceContext,
        owner: hex_engine::ProcessorChainOwner,
        device: u64,
    ) -> Result<Option<hex_session::service::ResidentRunningPowerOff>, String> {
        self.inner
            .running_resident_power_off(context, owner, device)
    }
    fn resident_playing(&mut self) -> bool {
        self.inner.resident_playing()
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn running_resident_main_power_on(
        &mut self,
        context: hex_engine::AudioSourceContext,
        device: u64,
    ) -> Option<hex_session::service::ResidentGraphSubmission> {
        self.inner.running_resident_main_power_on(context, device)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn running_resident_return_power_on(
        &mut self,
        context: hex_engine::AudioSourceContext,
        owner: hex_engine::ProcessorChainOwner,
        device: u64,
    ) -> Option<hex_session::service::ResidentGraphSubmission> {
        self.inner
            .running_resident_return_power_on(context, owner, device)
    }

    fn stopped_resident_power_fence(
        &mut self,
        context: AudioSourceContext,
        device: u64,
    ) -> Result<Option<hex_session::service::ResidentFreshRuntimeFence>, String> {
        self.inner.stopped_resident_power_fence(context, device)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn stopped_resident_return_power_on_fence(
        &mut self,
        context: AudioSourceContext,
        owner: hex_engine::ProcessorChainOwner,
        device: u64,
    ) -> Result<Option<hex_session::service::ResidentFreshRuntimeFence>, String> {
        self.inner
            .stopped_resident_return_power_on_fence(context, owner, device)
    }

    fn stopped_resident_effect_history_fence(
        &mut self,
        context: AudioSourceContext,
        owner: hex_engine::ProcessorChainOwner,
        device: u64,
    ) -> Option<hex_session::service::ResidentFreshRuntimeFence> {
        self.inner
            .stopped_resident_effect_history_fence(context, owner, device)
    }

    fn running_resident_effect_history_source(
        &mut self,
        context: AudioSourceContext,
        owner: hex_engine::ProcessorChainOwner,
        device: u64,
    ) -> Option<hex_session::service::ResidentGraphSubmission> {
        self.inner
            .running_resident_effect_history_source(context, owner, device)
    }

    fn resident_runtime_loop(
        &mut self,
        context: AudioSourceContext,
    ) -> Result<Option<hex_session::service::ResidentRuntimeLoop>, String> {
        let Some(mut actual) = self.inner.resident_runtime_loop(context)? else {
            return Ok(None);
        };
        // Emulate a stale view between capture and final worker publication.
        // The native owner still observes the real output and refuses this copy.
        match self.loop_witness_fault.load(Acquire) {
            1 => actual.output_identity += 1,
            2 => actual.audio_revision += 1,
            3 => {
                if let Some(source) = actual.source_context.as_mut() {
                    source.project_generation += 1;
                }
            }
            4 => {
                if let Some(source) = actual.source_context.as_mut() {
                    source.editor_revision += 1;
                }
            }
            5 => {
                actual.section_loop = if actual.section_loop.is_some() {
                    None
                } else {
                    Some(hex_project::LoopRegion::new(0, 48_000, true).unwrap())
                };
            }
            6 => {
                if let Some(region) = actual.section_loop {
                    actual.section_loop = Some(
                        hex_project::LoopRegion::new(region.start() + 1, region.end(), true)
                            .unwrap(),
                    );
                } else {
                    actual.section_loop =
                        Some(hex_project::LoopRegion::new(1, 48_000, true).unwrap());
                }
            }
            _ => {}
        }
        Ok(Some(actual))
    }
    fn confirms_device_inserts(&self) -> bool {
        self.device_insert_probe.enabled.load(Acquire) && self.inner.confirms_device_inserts()
    }
    fn device_insert_receipt(
        &mut self,
        submission: hex_session::service::ResidentGraphSubmission,
    ) -> Option<Box<dyn hex_session::service::DeviceInsertAudioReceipt>> {
        self.inner.device_insert_receipt(submission)
    }
    fn offer_device_insert_consent(
        &mut self,
        submission: hex_session::service::ResidentGraphSubmission,
    ) -> Option<Instant> {
        self.inner.offer_device_insert_consent(submission)
    }
    fn resident_publication_enabled(&self) -> bool {
        self.inner.resident_publication_enabled()
    }
    fn resident_publication_readiness(
        &mut self,
    ) -> hex_session::service::ResidentPublicationReadiness {
        self.inner.resident_publication_readiness()
    }
    fn resident_observation_available(&mut self) -> bool {
        let available = self.inner.resident_observation_available();
        if !available {
            self.observation_blocked
                .store(true, std::sync::atomic::Ordering::Release);
        }
        available
    }
    fn resident_admission(&self) -> [DeviceResourceAdmission<'_>; 3] {
        self.inner.resident_admission()
    }
    fn prepare_paused_input_monitor(
        &mut self,
        request: hex_session::service::PausedInputMonitorRequest,
        revision: &Arc<hex_engine::PreparedRevision>,
        resources: &PreparedDeviceResources,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<hex_engine::PausedTrackMonitor, String> {
        self.inner
            .prepare_paused_input_monitor(request, revision, resources, admit)
    }
    fn poll_paused_note_monitor(
        &mut self,
        graph: Option<hex_session::service::PausedNoteGraph<'_>>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> bool {
        self.inner.poll_paused_note_monitor(graph, admit)
    }
    fn publish_resident(
        &mut self,
        request: hex_session::service::ResidentPublicationRequest<'_>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
        let refuse = self.refuse.load(Acquire);
        self.inner.publish_resident(request, &mut |actual| {
            admit(actual)?;
            if refuse {
                Err("fixture final admission refusal".into())
            } else {
                Ok(())
            }
        })
    }
    fn poll_resident_pending(
        &mut self,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) {
        let refuse = self.refuse.load(Acquire);
        self.inner.poll_resident_pending(&mut |views| {
            admit(views)?;
            if refuse {
                Err("fixture final admission refusal".into())
            } else {
                Ok(())
            }
        });
    }
    fn begin_section_edit(
        &mut self,
        context: AudioSourceContext,
        allow_playing: bool,
    ) -> Result<(), String> {
        WorkerAudioSink::begin_section_edit(&mut self.inner, context, allow_playing)
    }
    fn begin_recoverable_section_edit(
        &mut self,
        context: AudioSourceContext,
    ) -> Result<(), String> {
        self.inner.begin_recoverable_section_edit(context)
    }
    fn confirm_section_edit_recovery(
        &mut self,
        context: AudioSourceContext,
        acceptance: ResidentPublicationAcceptance,
    ) -> Result<(), String> {
        self.inner
            .confirm_section_edit_recovery(context, acceptance)
    }
    fn confirm_bounce_publication(
        &mut self,
        context: AudioSourceContext,
        acceptance: ResidentPublicationAcceptance,
    ) -> Result<(), String> {
        self.inner.confirm_bounce_publication(context, acceptance)
    }
    fn section_edit_ready(
        &mut self,
    ) -> Option<Result<hex_session::service::ArrangementEditPosition, String>> {
        self.inner.section_edit_ready()
    }
    fn cancel_section_edit(&mut self) {
        self.inner.cancel_section_edit();
    }
    fn restart_audio(&mut self, generation: u64, request_id: u64) -> Result<(), String> {
        self.inner.restart_audio(generation, request_id)
    }
    fn initialize(&mut self, shutdown: &AtomicBool) -> Result<u32, String> {
        self.inner.initialize(shutdown)?;
        assert!(
            self.inner.lifecycle.route_watch.is_none(),
            "headless output subscribed to host routes"
        );
        // The fixture selects its canonical rate before device completion.
        self.inner.lifecycle.requested_rate = Some(self.initial_rate);
        Ok(self.initial_rate)
    }
    fn canonical_changed(&mut self, source: Arc<CanonicalAudioSourceSnapshot>) {
        self.inner.canonical_changed(source);
    }
    fn native_sampler_hold(&self) -> hex_session::service::NativeSamplerReservationHold {
        let mut hold = self.inner.native_sampler_hold();
        if self.budget_refuse.load(Acquire) {
            hold.retained_bytes = usize::MAX;
            hold.construction_bytes = usize::MAX;
        }
        hold
    }
    fn poll(&mut self) {
        self.inner.poll();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some(probe) = self.editor_recording_probe.lock().unwrap().take() {
            match probe {
                EditorRecordingProbe::Prepare(input, reply) => {
                    reply
                        .try_send(self.inner.prepare_plugin_editor_recording(input))
                        .unwrap();
                }
                EditorRecordingProbe::Start(key, reply) => {
                    reply
                        .try_send(self.inner.start_plugin_editor_recording(key))
                        .unwrap();
                }
                EditorRecordingProbe::Take(reply) => {
                    reply
                        .try_send(self.inner.take_plugin_parameter_observation())
                        .unwrap();
                }
                EditorRecordingProbe::EditorFrontier(binding, reply) => {
                    use hex_audio::plugin_worker::{
                        ControllerRequest, NativeWorkerControllerProgress as Progress,
                    };
                    let control = self
                        .inner
                        .output
                        .as_mut()
                        .unwrap()
                        .publication
                        .control()
                        .unwrap();
                    let frontier = control
                        .begin_native_source_controller_query_on_control(
                            binding,
                            ControllerRequest::ReadEditorFrontier,
                        )
                        .ok()
                        .and_then(|query| {
                            let deadline = Instant::now() + Duration::from_millis(400);
                            loop {
                                match control
                                    .poll_native_source_controller_query_on_control(binding, &query)
                                {
                                    Ok(Progress::EditorFrontier(frontier)) => {
                                        return Some(frontier);
                                    }
                                    Ok(Progress::Pending)
                                    | Err(
                                        hex_audio::prepared::NativeControlError::PreparationBusy
                                        | hex_audio::prepared::NativeControlError::SourceBusy,
                                    ) => {
                                        control.reclaim();
                                        control.poll_resident_publication();
                                        assert!(
                                            Instant::now() < deadline,
                                            "editor frontier did not settle"
                                        );
                                        std::thread::yield_now();
                                    }
                                    _ => return None,
                                }
                            }
                        });
                    reply.try_send(frontier).unwrap();
                }
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                EditorRecordingProbe::RetiringBatch(binding, reply) => {
                    reply
                        .try_send(self.inner.plugins.retained_editor_batch(binding))
                        .unwrap();
                }
            }
        }
        self.pending_observation_generation.store(
            match self.inner.events.pending_observation.as_ref() {
                Some(EditorAudioEvent::Publication { context, .. }) => {
                    context.project_generation + 1
                }
                _ => 0,
            },
            std::sync::atomic::Ordering::Release,
        );
        self.pending_present.store(
            self.inner.resident.pending.is_some(),
            std::sync::atomic::Ordering::Release,
        );
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        self.control_polls
            .fetch_add(1, std::sync::atomic::Ordering::Release);
    }
    fn close(&mut self) {
        self.inner.close();
    }
}

#[allow(dead_code)]
pub(crate) struct ResidentHarness {
    pub(crate) service: Service,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) control_polls: Arc<AtomicU64>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) editor_recording_probe: Arc<Mutex<Option<EditorRecordingProbe>>>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    event_sender: mpsc::SyncSender<EditorAudioEvent>,
    events: mpsc::Receiver<EditorAudioEvent>,
    pub(crate) callback: Arc<Mutex<Option<HeadlessBackend>>>,
    pub(crate) audio: Option<EditorAudio>,
    pub(crate) submitted: Option<(u64, ResidentPublicationMetadata)>,
    submitted_observation: Option<Arc<PreparedPlaybackObservation>>,
    pub(crate) refuse: Arc<AtomicBool>,
    pub(crate) budget_refuse: Arc<AtomicBool>,
    pub(crate) loop_witness_fault: Arc<AtomicU8>,
    pub(crate) pending_present: Arc<AtomicBool>,
    file_publication_waiting: Arc<AtomicBool>,
    pub(super) cancel_reused_files: Arc<AtomicBool>,
    pub(crate) pending_observation_generation: Arc<AtomicU64>,
    pub(super) observation_blocked: Arc<AtomicBool>,
    publication_probe: Arc<Mutex<Option<PublicationProbe>>>,
    confirmation_probe: Arc<Mutex<Option<ConfirmationProbe>>>,
    device_insert_probe: Arc<DeviceInsertProbe>,
    pub(crate) allow_unavailable: bool,
    pub(crate) unavailable: Vec<String>,
    pub(crate) publication_refusals: Vec<String>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) retirement_issues: Vec<(u64, hex_editor_backend::PluginEditorRetirementIssue)>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) degraded_devices: Vec<u64>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) degraded_reasons: Vec<(u64, String)>,
    constructor_submitted: Option<(u64, AudioSourceContext)>,
    /// `OutputReleased` events in delivery order: (generation, old output).
    pub(crate) released: Vec<(u64, u64)>,
    pub(crate) rebound: Option<(u64, u64)>,
    native_plugins: bool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) plugin_completed: Arc<AtomicU64>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) latency_restart: Option<hex_audio::prepared::AppliedAudioSource>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) plugin_queued: Arc<AtomicBool>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) plugin_records: Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) plugin_progress: Arc<Mutex<crate::native_audio::plugins::PreparationObservation>>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) plugin_failure: Arc<Mutex<Option<String>>>,
}
#[allow(dead_code)]
impl ResidentHarness {
    pub(crate) fn new() -> Self {
        Self::with_frame_limit(8192)
    }
    pub(crate) fn with_frame_limit(frame_limit: u64) -> Self {
        Self::with_open_gate(frame_limit, Arc::new(AtomicBool::new(true)))
    }
    pub(crate) fn with_frame_limit_at_rate(frame_limit: u64, rate: u32) -> Self {
        Self::with_event_capacity_at_rate(frame_limit, Arc::new(AtomicBool::new(true)), 4, rate)
    }
    pub(crate) fn with_open_gate(frame_limit: u64, gate: Arc<AtomicBool>) -> Self {
        Self::with_event_capacity(frame_limit, gate, 4)
    }
    pub(crate) fn with_event_capacity(
        frame_limit: u64,
        gate: Arc<AtomicBool>,
        capacity: usize,
    ) -> Self {
        Self::with_event_capacity_at_rate(frame_limit, gate, capacity, 48_000)
    }
    fn with_event_capacity_at_rate(
        frame_limit: u64,
        gate: Arc<AtomicBool>,
        capacity: usize,
        rate: u32,
    ) -> Self {
        Self::with_plugin_fixture(frame_limit, gate, capacity, rate, None, None, None, None)
    }
    pub(crate) fn with_recovery(frame_limit: u64, recovery: PathBuf) -> Self {
        Self::with_recovery_at_rate(frame_limit, recovery, 48_000)
    }
    pub(crate) fn with_recovery_at_rate(frame_limit: u64, recovery: PathBuf, rate: u32) -> Self {
        Self::with_plugin_fixture(
            frame_limit,
            Arc::new(AtomicBool::new(true)),
            4,
            rate,
            None,
            None,
            None,
            Some(recovery),
        )
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn without_plugin_catalog_configuration() -> Self {
        Self::with_plugin_fixture(
            8192,
            Arc::new(AtomicBool::new(true)),
            4,
            48_000,
            Some(PluginFixture::MissingCatalog),
            None,
            None,
            None,
        )
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn with_plugins(
        host: hex_audio::plugin_effects::Hosting,
        presentation: Option<hex_audio::plugin_effects::EffectPresentation>,
    ) -> Self {
        Self::with_plugins_at_rate(host, presentation, 48_000)
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn with_plugins_at_rate(
        host: hex_audio::plugin_effects::Hosting,
        presentation: Option<hex_audio::plugin_effects::EffectPresentation>,
        rate: u32,
    ) -> Self {
        Self::with_plugins_at_rate_and_diagnostics(host, presentation, rate, None)
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn with_plugins_at_rate_and_diagnostics(
        host: hex_audio::plugin_effects::Hosting,
        presentation: Option<hex_audio::plugin_effects::EffectPresentation>,
        rate: u32,
        diagnostics: Option<hex_diagnostics::DiagnosticsHandle>,
    ) -> Self {
        Self::with_plugin_fixture(
            8192,
            Arc::new(AtomicBool::new(true)),
            4,
            rate,
            Some(PluginFixture::Signed(
                Box::new(host),
                presentation,
                diagnostics,
            )),
            None,
            None,
            None,
        )
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn with_plugins_paused_at_facts(
        host: hex_audio::plugin_effects::Hosting,
        presentation: Option<hex_audio::plugin_effects::EffectPresentation>,
        facts: crate::native_audio::plugins::FactsGate,
        catalog: Option<PathBuf>,
    ) -> Self {
        Self::with_plugin_fixture(
            8192,
            Arc::new(AtomicBool::new(true)),
            4,
            48_000,
            Some(PluginFixture::Signed(Box::new(host), presentation, None)),
            Some(facts),
            catalog,
            None,
        )
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn with_plugins_and_catalog(
        host: hex_audio::plugin_effects::Hosting,
        presentation: Option<hex_audio::plugin_effects::EffectPresentation>,
        catalog: PathBuf,
    ) -> Self {
        Self::with_plugins_at_rate_and_catalog(host, presentation, 48_000, catalog, 8192)
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn with_plugins_at_rate_catalog_and_diagnostics(
        host: hex_audio::plugin_effects::Hosting,
        presentation: Option<hex_audio::plugin_effects::EffectPresentation>,
        rate: u32,
        catalog: PathBuf,
        diagnostics: hex_diagnostics::DiagnosticsHandle,
    ) -> Self {
        Self::with_plugin_fixture(
            8192,
            Arc::new(AtomicBool::new(true)),
            4,
            rate,
            Some(PluginFixture::Signed(
                Box::new(host),
                presentation,
                Some(diagnostics),
            )),
            None,
            Some(catalog),
            None,
        )
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn with_plugins_at_rate_and_catalog(
        host: hex_audio::plugin_effects::Hosting,
        presentation: Option<hex_audio::plugin_effects::EffectPresentation>,
        rate: u32,
        catalog: PathBuf,
        frame_limit: u64,
    ) -> Self {
        Self::with_plugin_fixture(
            frame_limit,
            Arc::new(AtomicBool::new(true)),
            4,
            rate,
            Some(PluginFixture::Signed(Box::new(host), presentation, None)),
            None,
            Some(catalog),
            None,
        )
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn with_plugins_at_rate_and_catalog_recovery(
        host: hex_audio::plugin_effects::Hosting,
        presentation: Option<hex_audio::plugin_effects::EffectPresentation>,
        rate: u32,
        frame_limit: u64,
        catalog: PathBuf,
        recovery: PathBuf,
    ) -> Self {
        Self::with_plugin_fixture(
            frame_limit,
            Arc::new(AtomicBool::new(true)),
            4,
            rate,
            Some(PluginFixture::Signed(Box::new(host), presentation, None)),
            None,
            Some(catalog),
            Some(recovery),
        )
    }
    #[allow(clippy::too_many_arguments)] // Test fixture covers independent native failure modes.
    fn with_plugin_fixture(
        frame_limit: u64,
        gate: Arc<AtomicBool>,
        capacity: usize,
        rate: u32,
        plugin: Option<PluginFixture>,
        facts_gate: Option<PluginFacts>,
        catalog: Option<PathBuf>,
        recovery: Option<PathBuf>,
    ) -> Self {
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        assert!(plugin.is_none() && facts_gate.is_none() && catalog.is_none());
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let native_plugins = matches!(plugin, Some(PluginFixture::Signed(..)));
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let native_plugins = false;
        let allow_unavailable = !gate.load(Acquire);
        let (sender, events) = mpsc::sync_channel(capacity);
        let callback = Arc::new(Mutex::new(None));
        let target = Arc::clone(&callback);
        let mut inner = NativeAudioSink::new(sender.clone());
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let plugin_completed = Arc::new(AtomicU64::new(0));
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let plugin_queued = Arc::new(AtomicBool::new(false));
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let plugin_records = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let plugin_progress = Arc::new(Mutex::new(
            crate::native_audio::plugins::PreparationObservation::default(),
        ));
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let plugin_failure = Arc::new(Mutex::new(None));
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some(plugin) = plugin {
            match plugin {
                PluginFixture::Signed(host, presentation, diagnostics) => {
                    inner.plugins =
                        crate::native_audio::plugins::Plugins::with_fixture(*host, presentation);
                    inner.plugins.set_diagnostics(diagnostics);
                    inner.plugins.catalog = catalog;
                    inner.plugins.facts_gate = facts_gate;
                }
                PluginFixture::MissingCatalog => inner.plugins.initialize_for_home(None),
            }
            inner.plugins.progress = Some(Arc::clone(&plugin_progress));
            inner.plugins.failure_observation = Some(Arc::clone(&plugin_failure));
            // This optional Session-poll diagnostic can lag actual DSP replies.
            // The continuity driver must work without it as a processing clock.
            if std::env::var("HEX_DESKTOP_INSTRUMENT_TAKEOVER_CASE").as_deref()
                != Ok("touch_control_lag")
            {
                inner.plugins.completed = Some(Arc::clone(&plugin_completed));
            }
            inner.plugins.queued = Some(Arc::clone(&plugin_queued));
            inner.plugins.records = Some(Arc::clone(&plugin_records));
        }
        assert!(
            inner.worker_owned_resident_graphs,
            "production resident publication default"
        );
        inner.hooks.output_factory = Some(Box::new(move |requested_rate| {
            if !gate.load(Acquire) {
                return Err("fixture output unavailable".into());
            }
            // The prior fixture's async native carrier can still own the exclusive Lease
            // after its control owner has returned. Retry exactly as the existing Harness does.
            let (output, backend) =
                match hex_audio::worker_fixture::open_with_reliable_action_outcomes(
                    requested_rate.unwrap_or(rate),
                ) {
                    Ok(pair) => pair,
                    Err(error) if error == "audio output is open or still shutting down" => {
                        return Ok(None);
                    }
                    Err(error) => return Err(error.into()),
                };
            *target.lock().unwrap() = Some(backend);
            Ok(Some(output))
        }));
        let refuse = Arc::new(AtomicBool::new(false));
        let budget_refuse = Arc::new(AtomicBool::new(false));
        let loop_witness_fault = Arc::new(AtomicU8::new(0));
        let pending_present = Arc::new(AtomicBool::new(false));
        let cancel_reused_files = Arc::new(AtomicBool::new(false));
        let file_publication_waiting = Arc::new(AtomicBool::new(false));
        let pending_observation_generation = Arc::new(AtomicU64::new(0));
        let observation_blocked = Arc::new(AtomicBool::new(false));
        let publication_probe = Arc::new(Mutex::new(None));
        let confirmation_probe = Arc::new(Mutex::new(None));
        let device_insert_probe = Arc::new(DeviceInsertProbe::default());
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let control_polls = Arc::new(AtomicU64::new(0));
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let editor_recording_probe = Arc::new(Mutex::new(None));
        let service = Service::with_audio_sink_and_native_reservation(
            16,
            frame_limit,
            recovery,
            Box::new(ResidentSink {
                inner,
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                control_polls: Arc::clone(&control_polls),
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                editor_recording_probe: Arc::clone(&editor_recording_probe),
                initial_rate: rate,
                refuse: Arc::clone(&refuse),
                budget_refuse: Arc::clone(&budget_refuse),
                loop_witness_fault: Arc::clone(&loop_witness_fault),
                pending_present: Arc::clone(&pending_present),
                cancel_reused_files: Arc::clone(&cancel_reused_files),
                file_publication_waiting: Arc::clone(&file_publication_waiting),
                pending_observation_generation: Arc::clone(&pending_observation_generation),
                observation_blocked: Arc::clone(&observation_blocked),
                publication_probe: Arc::clone(&publication_probe),
                confirmation_probe: Arc::clone(&confirmation_probe),
                device_insert_probe: Arc::clone(&device_insert_probe),
            }),
            AudioPolicy::new().unwrap().resident_native,
        )
        .unwrap();
        Self {
            service,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            control_polls,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            editor_recording_probe,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            event_sender: sender,
            events,
            callback,
            audio: None,
            submitted: None,
            submitted_observation: None,
            refuse,
            budget_refuse,
            loop_witness_fault,
            pending_present,
            cancel_reused_files,
            file_publication_waiting,
            pending_observation_generation,
            observation_blocked,
            publication_probe,
            confirmation_probe,
            device_insert_probe,
            allow_unavailable,
            unavailable: Vec::new(),
            publication_refusals: Vec::new(),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            retirement_issues: Vec::new(),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            degraded_devices: Vec::new(),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            degraded_reasons: Vec::new(),
            constructor_submitted: None,
            released: Vec::new(),
            rebound: None,
            native_plugins,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            plugin_completed,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            latency_restart: None,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            plugin_queued,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            plugin_records,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            plugin_progress,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            plugin_failure,
        }
    }
    /// Attach the actual already-open output and latest submission observation
    /// to a rendered view. These are original events, never manufactured ACKs;
    /// the simulated callback and publication owner stay in their usual custody.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn into_plugin_ui_backend(mut self) -> EditorBackend {
        let audio = self.audio.take().expect("actual opened output");
        let output_identity = audio.control.output_identity().unwrap();
        let (audio_revision, metadata) = self.submitted.unwrap();
        assert_eq!(
            audio.status().unwrap().applied_revision.load(Acquire),
            audio_revision
        );
        self.event_sender
            .try_send(EditorAudioEvent::Opened {
                project_generation: metadata.context.project_generation,
                restart_request: None,
                audio,
            })
            .unwrap_or_else(|_| panic!("actual opened event handoff"));
        self.event_sender
            .try_send(EditorAudioEvent::Publication {
                context: metadata.context,
                output_identity,
                state: EditorPublicationState::ResidentSubmitted {
                    audio_revision,
                    metadata: Box::new(metadata),
                    observation: self.submitted_observation.take().unwrap(),
                },
            })
            .unwrap_or_else(|_| panic!("actual submission event handoff"));
        EditorBackend {
            service: self.service,
            audio_events: self.events,
            source_reservation: AudioPolicy::source_reservation(),
        }
    }

    pub(crate) fn submitted_observation(&self) -> Option<&PreparedPlaybackObservation> {
        self.submitted_observation.as_deref()
    }
    pub(crate) fn pump(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                EditorAudioEvent::Opened { audio, .. } => self.audio = Some(audio),
                EditorAudioEvent::OutputRebound {
                    project_generation,
                    output_identity,
                } => {
                    let audio = self.audio.as_mut().unwrap();
                    assert_eq!(audio.control.output_identity(), Some(output_identity));
                    audio.control.bind_resident_transport(project_generation);
                    self.rebound = Some((project_generation, output_identity));
                }
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                EditorAudioEvent::NativeLatencyRestart { source } => {
                    self.latency_restart = Some(source)
                }
                EditorAudioEvent::Publication {
                    state:
                        EditorPublicationState::ResidentSubmitted {
                            audio_revision,
                            metadata,
                            observation,
                        },
                    ..
                } => {
                    self.submitted = Some((audio_revision, *metadata));
                    self.submitted_observation = Some(observation);
                }
                EditorAudioEvent::Unavailable { error, .. } => {
                    assert!(self.allow_unavailable, "{error}");
                    self.unavailable.push(error.to_string());
                }
                EditorAudioEvent::Publication {
                    context,
                    state: EditorPublicationState::Submitted { audio_revision },
                    ..
                } => self.constructor_submitted = Some((audio_revision, context)),
                EditorAudioEvent::Publication {
                    state: EditorPublicationState::Refused(error),
                    ..
                } => self.publication_refusals.push(error),
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                EditorAudioEvent::DegradedPlugins {
                    devices, reasons, ..
                } => {
                    self.degraded_reasons = reasons;
                    self.degraded_devices = devices;
                }
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                EditorAudioEvent::PluginEditorRetirementIssue { device, issue, .. } => {
                    self.retirement_issues.push((device, issue));
                }
                EditorAudioEvent::OutputReleased {
                    project_generation,
                    old_output_identity,
                } => {
                    // Tests close the held endpoint with the headless carrier
                    // in `release_relinquished_output`; record the outcome.
                    self.released
                        .push((project_generation, old_output_identity));
                }
                _ => {}
            }
        }
    }
    #[track_caller]
    pub(crate) fn next(&mut self) -> Event {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            self.pump();
            if self.file_publication_waiting.load(Acquire) {
                self.render_worker_step();
            }
            if let Ok(event) = self.service.try_event() {
                return event;
            }
            assert!(Instant::now() < end, "canonical event timed out");
            std::thread::yield_now();
        }
    }
    pub(crate) fn run(&mut self, request: Request) -> Event {
        self.service.submit(request).unwrap();
        let event = self.next();
        assert!(event.error.is_none(), "{:?}", event.error);
        assert!(
            event.playback.is_none(),
            "native graph must stay worker-private"
        );
        event
    }
    #[track_caller]
    pub(crate) fn wait_constructor_applied(&mut self, context: AudioSourceContext) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.pump();
            self.render();
            let status = self.audio.as_ref().unwrap().status().unwrap();
            let applied = status.applied_audio_source();
            if let Some(applied) = applied
                && applied.context == context
                && Some((applied.audio_revision, context)) == self.constructor_submitted
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "verified constructor for {context:?} did not apply its exact context: \
                 submitted={:?}, applied={applied:?}, rejected={:?}, refusals={:?}",
                self.constructor_submitted,
                status
                    .rejected_revision()
                    .map(|(revision, reason)| (revision, reason.message())),
                self.publication_refusals,
            );
            // Unpaced polling can render past the end of the source before
            // the constructor publishes the next verified graph.
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    pub(crate) fn release_relinquished_output(&mut self) {
        let mut slot = self.callback.lock().unwrap();
        assert!(slot.as_ref().unwrap().shutdown_requested());
        slot.take().unwrap().close();
        self.audio = None;
        self.submitted = None;
        self.constructor_submitted = None;
    }
    pub(crate) fn wait_fresh_output(&mut self, old_output: u64) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.pump();
            if self.audio.as_ref().is_some_and(|audio| {
                audio
                    .control
                    .output_identity()
                    .is_some_and(|id| id != old_output)
            }) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "fresh output did not open after actual carrier/client release"
            );
            std::thread::yield_now();
        }
    }
    pub(crate) fn render(&self) -> [hex_engine::Frame; 64] {
        self.render_frames::<64>()
    }
    pub(crate) fn render_frames<const N: usize>(&self) -> [hex_engine::Frame; N] {
        let mut pcm = [[0.0; 2]; N];
        let mut slot = self.callback.lock().unwrap();
        let callback = slot.as_mut().unwrap();
        let mut host = [[0.0; 2]; N];
        let allocations = allocation_counter::measure(|| {
            if self.native_plugins {
                let host = host.as_flattened_mut();
                callback.render_native_direct(&mut pcm, host).unwrap();
            } else {
                callback.render(&mut pcm).unwrap();
            }
        });
        assert_eq!(
            (
                allocations.count_total,
                allocations.bytes_total,
                allocations.count_current,
                allocations.bytes_current
            ),
            (0, 0, 0, 0)
        );
        pcm
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn render_plugin_block(&self) -> [hex_engine::Frame; 256] {
        self.render_plugin_frames(256)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn render_plugin_frames(&self, frames: usize) -> [hex_engine::Frame; 256] {
        let mut pcm = [[0.0; 2]; 256];
        let mut host = [0.0; 512];
        let host = &mut host[..2 * frames];
        let mut slot = self.callback.lock().unwrap();
        let callback = slot.as_mut().unwrap();
        let mut rendered = Ok(());
        let counts = allocation_counter::measure(|| {
            rendered = callback.render_native_direct(&mut pcm[..frames], host);
        });
        assert!(
            rendered.is_ok(),
            "native render: {rendered:?}, fault={:?}, stream={:?}, worker={:?}",
            self.audio
                .as_ref()
                .and_then(EditorAudio::status)
                .and_then(|status| status.render_fault_snapshot()),
            self.audio
                .as_ref()
                .and_then(EditorAudio::status)
                .map(|status| (
                    status.stream_buffering.load(Acquire),
                    status.stream_committed_frames.load(Acquire),
                )),
            callback.native_worker_phase_for_test(),
        );
        assert_eq!(
            (
                counts.count_total,
                counts.bytes_total,
                counts.count_current,
                counts.bytes_current
            ),
            (0, 0, 0, 0)
        );
        assert!(host.chunks_exact(2).zip(&pcm).all(|(h, p)| h == p));
        pcm
    }
    /// Advance the simulated callback, then observe each exact original
    /// endpoint's committed requests on control. The Session worker may be
    /// waiting for page/callback progress and is not the DSP completion clock.
    pub(crate) fn render_worker_step(&self) {
        self.render();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if self.native_plugins
            && self
                .audio
                .as_ref()
                .and_then(EditorAudio::status)
                .is_some_and(|status| {
                    status.playing.load(Acquire) && status.native_effect_source().is_some()
                })
        {
            let end = Instant::now() + Duration::from_secs(10);
            loop {
                let ready = self
                    .callback
                    .lock()
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .native_workers_idle_on_control();
                if ready == Some(true) {
                    break;
                }
                assert!(
                    Instant::now() < end,
                    "original worker requests did not complete"
                );
                std::thread::yield_now();
            }
        }
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn hold_native_work_on_control(
        &self,
        held: SyncSender<()>,
        release: mpsc::Receiver<()>,
    ) -> std::thread::JoinHandle<()> {
        let callback = Arc::clone(&self.callback);
        std::thread::spawn(move || {
            let result = {
                callback
                    .lock()
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .with_native_source_work_held_on_control(|| {
                        held.send(()).map_err(|error| error.to_string())?;
                        release
                            .recv_timeout(Duration::from_secs(10))
                            .map_err(|error| error.to_string())
                    })
            };
            // A broken fixture channel must fail after both original locks
            // are released, without poisoning Root's production Work mutex.
            assert_eq!(result, Some(Ok(())));
        })
    }
    pub(crate) fn enable_confirmed_device_inserts(&self) {
        self.device_insert_probe
            .enabled
            .store(true, std::sync::atomic::Ordering::Release);
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn device_insert_probe(&self) -> Arc<DeviceInsertProbe> {
        Arc::clone(&self.device_insert_probe)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn probe_next_submitted_device_insert(
        &self,
    ) -> (
        mpsc::Receiver<hex_session::service::ResidentGraphSubmission>,
        SyncSender<()>,
    ) {
        self.device_insert_probe.next_submitted()
    }

    pub(crate) fn probe_next_parameter_confirmation(&self) -> (mpsc::Receiver<()>, SyncSender<()>) {
        self.probe_next_parameter_stage(ProbeStage::ParameterConfirmation)
    }

    pub(crate) fn probe_next_replay_capture(&self) -> (mpsc::Receiver<()>, SyncSender<()>) {
        self.probe_next_parameter_stage(ProbeStage::ReplayCapture)
    }

    pub(crate) fn probe_next_native_source_lookup(&self) -> (mpsc::Receiver<()>, SyncSender<()>) {
        self.probe_next_parameter_stage(ProbeStage::NativeSourceLookup)
    }

    pub(crate) fn probe_next_native_definition(&self) -> (mpsc::Receiver<()>, SyncSender<()>) {
        self.probe_next_parameter_stage(ProbeStage::NativeDefinition)
    }

    pub(crate) fn probe_next_save_capture(&self) -> (mpsc::Receiver<()>, SyncSender<()>) {
        self.probe_next_parameter_stage(ProbeStage::SaveCapture)
    }

    fn probe_next_parameter_stage(
        &self,
        stage: ProbeStage,
    ) -> (mpsc::Receiver<()>, SyncSender<()>) {
        let (ready, entered) = mpsc::sync_channel(1);
        let (resume, resumed) = mpsc::sync_channel(1);
        assert!(
            self.confirmation_probe
                .lock()
                .unwrap()
                .replace(ConfirmationProbe {
                    stage,
                    ready,
                    resume: resumed
                })
                .is_none()
        );
        (entered, resume)
    }
    pub(crate) fn probe_next_native_publication(
        &self,
    ) -> (mpsc::Receiver<()>, SyncSender<()>, mpsc::Receiver<()>) {
        let (ready, entered) = mpsc::sync_channel(1);
        let (resume, resumed) = mpsc::sync_channel(1);
        let (busy, observed_busy) = mpsc::sync_channel(1);
        let old = self
            .publication_probe
            .lock()
            .unwrap()
            .replace(PublicationProbe {
                ready,
                resume: resumed,
                busy,
            });
        assert!(old.is_none(), "one exact publication probe");
        (entered, resume, observed_busy)
    }
    pub(crate) fn applied(&mut self, after: u64) -> (u64, ResidentPublicationMetadata) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            self.pump();
            // Stop advancing once the callback has installed the successor. Scalar UI delivery
            // may lag independently; spinning extra audio blocks here can exhaust short media
            // before its literal PCM oracle, without indicating a renderer failure.
            if self.callback.lock().unwrap().is_some()
                && self
                    .audio
                    .as_ref()
                    .and_then(EditorAudio::status)
                    .is_none_or(|status| status.applied_revision.load(Acquire) <= after)
            {
                self.render_worker_step();
            }
            if let Some((revision, reason)) = self
                .audio
                .as_ref()
                .and_then(EditorAudio::status)
                .and_then(|status| status.rejected_revision())
                .filter(|(revision, _)| *revision > after)
            {
                panic!(
                    "native graph rejected after {after}: revision={revision}, reason={reason:?}, submitted={:?}",
                    self.submitted
                );
            }
            if let Some((revision, metadata)) =
                self.submitted.filter(|(revision, _)| *revision > after)
                && let Some(audio) = self.audio.as_ref()
                && audio.status().unwrap().applied_revision.load(Acquire) == revision
            {
                return (revision, metadata);
            }
            assert!(
                Instant::now() < end,
                "exact native ACK timed out: after={after}, submitted={:?}, actual={:?}",
                self.submitted,
                self.audio.as_ref().and_then(EditorAudio::status).map(|s| (
                    s.applied_revision.load(Acquire),
                    s.position.load(Acquire),
                    s.render_fault.load(Acquire)
                ))
            );
            std::thread::yield_now();
        }
    }
}

#[test]
fn default_audio_policy_admits_the_actual_stream_workspace_on_startup() {
    let _native = native_fixture();
    let mut h = ResidentHarness::new();
    assert!(h.next().error.is_none());
    let (revision, _) = h.applied(0);
    assert!(revision > 0);
}

#[test]
fn session_prepares_one_monitor_for_the_actual_paused_source_until_retired() {
    use hex_audio::{input_capture::MonitorStream, prepared::input_monitor::MonitorStatus};
    use hex_project::{Command, Created};
    use hex_session::service::{PausedInputMonitorRequest, ResidentGraphSubmission};

    let _native = native_fixture();
    let mut h = ResidentHarness::new();
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "input".into(),
        },
    )));
    let Some(Created::Track(track)) = added.created else {
        panic!("track")
    };
    let (applied, _) = h.applied(initial);
    let request = |h: &ResidentHarness| {
        let (source, transport_epoch) = h
            .audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .paused_input_source()
            .unwrap();
        PausedInputMonitorRequest {
            source: ResidentGraphSubmission {
                output_identity: source.output_identity,
                audio_revision: source.audio_revision,
                context: source.context,
            },
            track,
            transport_epoch,
        }
    };
    let prepare = |h: &mut ResidentHarness, request| {
        let (reply, result) = mpsc::sync_channel(1);
        let event = h.run(Request::PreparePausedInputMonitor { request, reply });
        assert!(event.error.is_none(), "{:?}", event.error);
        result.recv_timeout(Duration::from_millis(250)).unwrap()
    };
    let first = request(&h);
    let mut stale = first;
    stale.transport_epoch -= 1;
    assert_eq!(
        prepare(&mut h, stale).err().as_deref(),
        Some("paused input monitor transport changed")
    );
    let monitor = prepare(&mut h, first).unwrap();
    assert_eq!(
        prepare(&mut h, first).err().as_deref(),
        Some("paused input monitor is still retained")
    );

    let (input, feed, observer) = hex_audio::worker_fixture::monitored_input().unwrap();
    let stream = Box::new(MonitorStream::new_on_control(feed, 48_000).ok().unwrap());
    assert!(input.start_on_control());
    let deadline = Instant::now() + Duration::from_millis(250);
    while !observer.started() {
        assert!(Instant::now() < deadline, "synthetic capture did not start");
        std::thread::yield_now();
    }
    let source = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .recording_source()
        .unwrap();
    assert!(
        h.audio
            .as_mut()
            .unwrap()
            .control
            .input_monitor()
            .unwrap()
            .publish_paused(stream, monitor, source, first.transport_epoch)
            .is_ok()
    );
    let mut audible = false;
    while !audible {
        audible = h
            .render()
            .iter()
            .any(|frame| frame[0] > 0.0 && frame[1] > 0.0);
        assert!(Instant::now() < deadline, "synthetic monitor did not prime");
        std::thread::yield_now();
    }
    assert_eq!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .position
            .load(Acquire),
        0
    );
    assert!(
        h.run(Request::Edit(Command::from(
            hex_project::TrackCommand::RenameTrack {
                track,
                name: "edited".into()
            }
        )))
        .error
        .is_none()
    );
    h.applied(applied);
    assert_eq!(h.render(), [[0.0; 2]; 64]);
    let next = request(&h);
    assert_eq!(
        prepare(&mut h, first).err().as_deref(),
        Some("paused input monitor source changed")
    );
    assert_eq!(
        prepare(&mut h, next).err().as_deref(),
        Some("paused input monitor is still retained")
    );
    let control = h.audio.as_mut().unwrap().control.input_monitor().unwrap();
    assert_eq!(control.status(), MonitorStatus::SourceChanged);
    assert!(control.reclaim().is_some());
    assert!(prepare(&mut h, next).is_ok());

    let audio = h.audio.as_mut().unwrap();
    audio
        .control
        .command(hex_engine::playback::PlaybackCommand::Play)
        .unwrap();
    assert!(audio.status().unwrap().paused_input_source().is_none());
    h.render();
    assert!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .playing
            .load(Acquire)
    );
    assert_eq!(
        prepare(&mut h, next).err().as_deref(),
        Some("paused input monitor transport changed")
    );
}

#[test]
fn refused_unpublished_gain_releases_the_fader_and_restart_retires_a_real_preview() {
    use hex_project::{Command, Created};
    use hex_session::device_gesture::{
        GestureKey, GesturePhase, GestureRequest, GestureTarget, ParameterValue,
    };
    use std::sync::atomic::Ordering::Release;

    let _native = native_fixture();
    let mut h = ResidentHarness::new();
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let before = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "gain".into(),
        },
    )));
    let Some(Created::Track(track)) = before.created else {
        panic!("track");
    };
    let (mut applied, _) = h.applied(applied);
    let key = |token| GestureKey {
        generation: 0,
        token,
    };
    let begin = |token| {
        Request::device_gesture(GestureRequest::Begin {
            key: key(token),
            target: GestureTarget::TrackGain { track },
        })
    };
    let change = |token| {
        Request::device_gesture(GestureRequest::Change {
            key: key(token),
            sequence: 1,
            value: ParameterValue::Float(0.5),
        })
    };
    let commit = |token, value| {
        Request::device_gesture(GestureRequest::Commit {
            manual_edit: true,
            key: key(token),
            sequence: 2,
            value: ParameterValue::Float(value),
        })
    };

    assert!(h.run(begin(1)).gesture_ack.unwrap().accepted);
    h.refuse.store(true, Release);
    let refused = h.run(change(1));
    assert!(!refused.gesture_ack.unwrap().accepted);
    assert!(refused.device_preview.is_none());
    let refused = h.run(commit(1, 0.25));
    let ack = refused.gesture_ack.unwrap();
    assert_eq!((ack.key, ack.phase), (key(1), GesturePhase::Commit));
    assert!(!ack.accepted && !ack.preview_retained && ack.reason.is_some());
    assert!(refused.active_device_gesture.is_none());
    assert!(refused.device_preview.is_none());
    assert_eq!(refused.state.revision, before.state.revision);
    assert_eq!(refused.state.project, before.state.project);

    h.refuse.store(false, Release);
    assert!(h.run(begin(2)).gesture_ack.unwrap().accepted);
    assert!(h.run(change(2)).gesture_ack.unwrap().accepted);
    (applied, _) = h.applied(applied);
    let committed = h.run(commit(2, 0.25));
    assert!(committed.gesture_ack.unwrap().accepted);
    assert_eq!(committed.state.project.track(track).unwrap().gain(), 0.25);
    assert_eq!(committed.state.revision, before.state.revision + 1);
    (applied, _) = h.applied(applied);

    assert!(h.run(begin(3)).gesture_ack.unwrap().accepted);
    assert!(h.run(change(3)).gesture_ack.unwrap().accepted);
    let (_, metadata) = h.applied(applied);
    assert_eq!(metadata.device_preview.unwrap().key, key(3));
    h.refuse.store(true, Release);
    let retained = h.run(commit(3, 0.75));
    assert!(retained.gesture_ack.unwrap().preview_retained);
    assert!(retained.device_preview.is_some());
    h.refuse.store(false, Release);
    let old_output = h.audio.as_ref().unwrap().control.output_identity().unwrap();
    let restarted = h.run(Request::RestartAudio {
        project_generation: 0,
        request_id: 1,
    });
    let retired = restarted.gesture_ack.unwrap();
    assert_eq!((retired.key, retired.phase), (key(3), GesturePhase::Cancel));
    assert!(!retired.preview_retained);
    assert!(restarted.active_device_gesture.is_none());
    assert!(restarted.device_preview.is_none());
    assert_eq!(restarted.state.revision, committed.state.revision);
    assert_eq!(restarted.state.project, committed.state.project);
    h.release_relinquished_output();
    h.wait_fresh_output(old_output);
    let (applied, metadata) = h.applied(0);
    assert_eq!(metadata.context.editor_revision, committed.state.revision);
    assert!(metadata.device_preview.is_none());

    let undone = h.run(Request::Undo);
    assert_eq!(undone.state.project, before.state.project);
    let (applied, _) = h.applied(applied);
    let redone = h.run(Request::Redo);
    assert_eq!(redone.state.project, committed.state.project);
    h.applied(applied);
}

#[test]
fn loaded_resident_preview_refused_commit_keeps_pcm_and_cancel_restores_canonical() {
    use hex_project::{Command, Created};
    use hex_session::device_gesture::ParameterValue;
    use hex_session::device_gesture::{GestureKey, GestureRequest, GestureTarget};
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::new();
    let initial = h.next();
    assert!(initial.error.is_none(), "{:?}", initial.error);
    let (mut applied, _) = h.applied(0);
    let added = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiTrack {
            name: "sampler".into(),
        },
    )));
    let Some(Created::Track(track)) = added.created else {
        panic!("track")
    };
    (applied, _) = h.applied(applied);
    let loaded = h.run(Request::LoadFirstSampler {
        request_id: 1,
        project_generation: 0,
        revision: added.state.revision,
        target: hex_session::service::SamplerLoadTarget::Track {
            track,
            slot: hex_session::service::SamplerLoadSlot::New(
                hex_project::InstrumentLoadPlacement::First,
            ),
        },
        path: files.wav(48_000, 8192),
        cancel: Arc::new(AtomicBool::new(false)),
    });
    (applied, _) = h.applied(applied);
    let device = loaded
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let input = Arc::new(hex_live_input::ComputerKeyboardInput::default());
    h.run(Request::PrepareComputerKeyboard {
        project_generation: 0,
        revision: loaded.state.revision,
        request_id: 2,
        track,
        input: Arc::clone(&input),
    });
    (applied, _) = h.applied(applied);
    input.set_key(0, Some((60, 127, 1))).unwrap();
    assert!(h.render().iter().flatten().any(|sample| *sample != 0.0));
    let key = GestureKey {
        generation: 0,
        token: 1,
    };
    h.run(Request::device_gesture(GestureRequest::Begin {
        key,
        target: GestureTarget::TrackGain { track },
    }));
    let preview = h.run(Request::device_gesture(GestureRequest::Change {
        key,
        sequence: 1,
        value: ParameterValue::Float(0.5),
    }));
    let (preview_audio, metadata) = h.applied(applied);
    assert_eq!(metadata.device_preview.unwrap().sequence, 1);
    assert_eq!(preview.state.project, loaded.state.project);
    assert_eq!(
        preview
            .device_preview
            .as_ref()
            .unwrap()
            .state
            .project
            .track(track)
            .unwrap()
            .gain(),
        0.5
    );
    assert_eq!(
        preview
            .device_preview
            .as_ref()
            .unwrap()
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id(),
        device
    );
    // The active preview approaches its target over 5 ms. Compare settled
    // blocks so this test isolates refusal rather than ramp progress.
    for _ in 0..4 {
        h.render();
    }
    let preview_pcm = h.render();
    assert!(preview_pcm.iter().flatten().any(|sample| *sample != 0.0));
    h.refuse.store(true, std::sync::atomic::Ordering::Release);
    h.service
        .submit(Request::device_gesture(GestureRequest::Commit {
            manual_edit: true,
            key,
            sequence: 2,
            value: ParameterValue::Float(0.25),
        }))
        .unwrap();
    let refused = h.next();
    let ack = refused.gesture_ack.as_ref().unwrap();
    assert!(!ack.accepted && ack.preview_retained, "{ack:?}");
    assert_eq!(refused.active_device_gesture, preview.active_device_gesture);
    assert_eq!(refused.state.project, loaded.state.project);
    assert_eq!(refused.state.revision, loaded.state.revision);
    assert_eq!(refused.state.can_undo, loaded.state.can_undo);
    assert_eq!(
        refused.device_preview.as_ref().unwrap().identity,
        preview.device_preview.as_ref().unwrap().identity
    );
    assert_eq!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire),
        preview_audio
    );
    assert_eq!(
        h.render(),
        preview_pcm,
        "refused commit must preserve actual audible preview"
    );
    h.service
        .submit(Request::device_gesture(GestureRequest::Cancel { key }))
        .unwrap();
    let refused_cancel = h.next();
    assert!(refused_cancel.gesture_ack.unwrap().preview_retained);
    assert_eq!(
        refused_cancel.active_device_gesture,
        preview.active_device_gesture
    );
    h.refuse.store(false, std::sync::atomic::Ordering::Release);
    let cancelled = h.run(Request::device_gesture(GestureRequest::Cancel { key }));
    let (_, metadata) = h.applied(preview_audio);
    assert!(metadata.device_preview.is_none());
    assert!(cancelled.active_device_gesture.is_none());
    assert!(cancelled.device_preview.is_none());
    assert_eq!(cancelled.state.project, loaded.state.project);
    assert_eq!(cancelled.state.revision, loaded.state.revision);
    for _ in 0..4 {
        h.render();
    }
    assert_eq!(
        h.render(),
        preview_pcm.map(|frame| frame.map(|sample| sample * 2.0))
    );
    // Both an untouched Commit and a preview returned to its original value publish a new
    // audio revision in the SAME editor context, without fabricating canonical history.
    for (token, changed) in [(2, false), (3, true)] {
        let after = h.submitted.unwrap().0;
        let key = GestureKey {
            generation: 0,
            token,
        };
        h.run(Request::device_gesture(GestureRequest::Begin {
            key,
            target: GestureTarget::TrackGain { track },
        }));
        let mut last = after;
        if changed {
            h.run(Request::device_gesture(GestureRequest::Change {
                key,
                sequence: 1,
                value: ParameterValue::Float(0.25),
            }));
            (last, _) = h.applied(after);
        }
        let committed = h.run(Request::device_gesture(GestureRequest::Commit {
            manual_edit: true,
            key,
            sequence: 2,
            value: ParameterValue::Float(1.0),
        }));
        let (_, metadata) = h.applied(last);
        assert_eq!(metadata.context.editor_revision, loaded.state.revision);
        assert!(metadata.device_preview.is_none());
        assert!(committed.active_device_gesture.is_none());
        assert!(committed.device_preview.is_none());
        assert_eq!(committed.state.project, loaded.state.project);
        assert_eq!(committed.state.revision, loaded.state.revision);
        assert_eq!(committed.state.can_undo, loaded.state.can_undo);
        assert_eq!(committed.state.can_redo, loaded.state.can_redo);
    }
}

impl ResidentHarness {
    pub(crate) fn seek_intent(
        &self,
        request_id: u64,
        revision: u64,
        device_preview: Option<hex_session::service::DevicePreviewIdentity>,
        tuning_preview: Option<hex_session::service::TuningPreviewIdentity>,
    ) -> hex_session::service::ResidentArrangementSeekIntent {
        let control = &self.audio.as_ref().unwrap().control;
        let fence = control.capture_fresh_runtime_fence().unwrap();
        hex_session::service::ResidentArrangementSeekIntent {
            note_chase: hex_engine::NoteChase::On,
            history: hex_session::service::ResidentSeekHistory::Fresh,
            request_id,
            project_generation: 0,
            project_revision: revision,
            destination_frame: 129,
            start_playing: true,
            section: None,
            locator_quantization: None,
            fence: hex_session::service::ResidentFreshRuntimeFence {
                output_identity: control.output_identity().unwrap(),
                active_audio_revision: fence.expected_active_revision(),
                route_generation: fence.route_state_generation(),
                admitted_command_ticket: fence.admitted_command_ticket(),
                output_fault_epoch: fence.output_fault_epoch(),
                consumed_stop_generation: fence.consumed_stop_generation(),
            },
            device_preview,
            tuning_preview,
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }
    pub(crate) fn seek_result(&mut self) -> hex_session::service::ResidentArrangementSeekResult {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.pump();
            assert!(
                self.service.try_arrangement_seek_result().is_none(),
                "native Playback must not escape through legacy result getter"
            );
            if let Some(result) = self.service.try_resident_arrangement_seek_result() {
                return result;
            }
            assert!(Instant::now() < deadline, "seek result timed out");
            std::thread::yield_now();
        }
    }
}

#[test]
fn resident_seek_refuses_fault_epoch_changed_after_capture() {
    let _native = native_fixture();
    let mut h = ResidentHarness::new();
    let initial = h.next();
    assert!(initial.error.is_none());
    h.applied(0);
    let intent = h.seek_intent(1, initial.state.revision, None, None);
    h.callback
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .report_render_error()
        .unwrap();
    // Isolate epoch validation at the actual Session/Desktop handoff even
    // after the fault flag changes; keep the same output and revision.
    h.audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .render_fault
        .store(false, std::sync::atomic::Ordering::Release);
    h.service.submit_resident_arrangement_seek(intent).unwrap();
    assert!(h.next().error.is_none());
    let error = h.seek_result().result.unwrap_err();
    assert!(error.contains("runtime changed"), "{error}");
}

#[test]
fn loaded_resident_tuning_and_preview_seek_use_actual_sources_and_keep_refused_overlay() {
    use hex_project::{BeatTime, Command, Created};
    use hex_session::device_gesture::{GestureKey, GestureRequest, GestureTarget, ParameterValue};
    use hex_session::tuning_gesture::{TuningGestureKey, TuningGestureRequest};
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::new();
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let added = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiTrack {
            name: "sampler".into(),
        },
    )));
    let Some(Created::Track(track)) = added.created else {
        panic!("track")
    };
    (applied, _) = h.applied(applied);
    let loaded = h.run(Request::LoadFirstSampler {
        request_id: 1,
        project_generation: 0,
        revision: added.state.revision,
        target: hex_session::service::SamplerLoadTarget::Track {
            track,
            slot: hex_session::service::SamplerLoadSlot::New(
                hex_project::InstrumentLoadPlacement::First,
            ),
        },
        path: files.wav(48_000, 8192),
        cancel: Arc::new(AtomicBool::new(false)),
    });
    (applied, _) = h.applied(applied);
    // First load defaults to a one-shot trigger. This fixture needs note-off
    // to end the monitor voice before checking the authored overlay alone.
    let instrument = loaded
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap();
    let state = hex_engine::patch_sampler_parameter_on_control(
        hex_engine::SamplerParameter::Mode,
        instrument.state(),
        0.0,
    )
    .unwrap();
    let state = hex_engine::patch_sampler_parameter_on_control(
        hex_engine::SamplerParameter::ReleaseMs,
        &state,
        0.0,
    )
    .unwrap();
    let gated = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::ReplaceDeviceState {
            device: instrument.id(),
            state,
        },
    )));
    assert!(gated.error.is_none());
    (applied, _) = h.applied(applied);
    let placed = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        },
    )));
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("clip")
    };
    (applied, _) = h.applied(applied);
    let canonical = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 127,
        },
    )));
    (applied, _) = h.applied(applied);
    let key = GestureKey {
        generation: 0,
        token: 1,
    };
    h.run(Request::device_gesture(GestureRequest::Begin {
        key,
        target: GestureTarget::TrackGain { track },
    }));
    let preview = h.run(Request::device_gesture(GestureRequest::Change {
        key,
        sequence: 1,
        value: ParameterValue::Float(0.5),
    }));
    let (device_audio, device_metadata) = h.applied(applied);
    applied = device_audio;
    assert_eq!(
        device_metadata.source_origin,
        hex_session::service::ResidentSourceOrigin::DevicePreview
    );
    let identity = preview.device_preview.as_ref().unwrap().identity;

    // An explicit input request during a live overlay must not publish the canonical gain.
    let input = Arc::new(hex_live_input::ComputerKeyboardInput::default());
    input.set_key(0, Some((60, 127, 1))).unwrap();
    let keyboard = h.run(Request::PrepareComputerKeyboard {
        project_generation: 0,
        revision: canonical.state.revision,
        request_id: 9,
        track,
        input: Arc::clone(&input),
    });
    let (keyboard_audio, metadata) = h.applied(applied);
    assert_eq!(metadata.device_preview, Some(identity));
    assert_eq!(
        metadata.source_origin,
        hex_session::service::ResidentSourceOrigin::DevicePreview
    );
    assert_eq!(metadata.computer_keyboard_request, Some(9));
    assert_eq!(keyboard.device_preview.as_ref().unwrap().identity, identity);
    // The preview was published while stopped; monitoring advances its ramp.
    for _ in 0..4 {
        h.render();
    }
    assert_eq!(
        h.render(),
        [[0.125; 2]; 64],
        "original PCM 8192/32768 × preview gain0.5"
    );
    // A refused replacement input must not cancel the installed client or advance its selection.
    h.refuse.store(true, std::sync::atomic::Ordering::Release);
    let rejected_input = Arc::new(hex_live_input::ComputerKeyboardInput::default());
    h.service
        .submit(Request::PrepareComputerKeyboard {
            project_generation: 0,
            revision: canonical.state.revision,
            request_id: 11,
            track,
            input: Arc::clone(&rejected_input),
        })
        .unwrap();
    let refused_input = h.next();
    assert!(
        refused_input
            .error
            .as_ref()
            .unwrap()
            .contains("final admission refusal")
    );
    assert!(rejected_input.is_cancelled());
    assert!(!input.is_cancelled());
    assert_eq!(
        refused_input.device_preview.as_ref().unwrap().identity,
        identity
    );
    assert_eq!(h.render(), [[0.125; 2]; 64]);
    h.refuse.store(false, std::sync::atomic::Ordering::Release);
    input.set_key(0, None).unwrap();
    h.render();

    let intent = h.seek_intent(1, canonical.state.revision, Some(identity), None);
    h.service.submit_resident_arrangement_seek(intent).unwrap();
    assert!(h.next().error.is_none());
    let seek = h.seek_result();
    let ResidentPublicationAcceptance::Submitted {
        output_identity,
        audio_revision,
    } = seek.result.unwrap()
    else {
        panic!("actual native submission")
    };
    assert_eq!(
        h.audio.as_ref().unwrap().control.output_identity(),
        Some(output_identity)
    );
    let (seek_audio, metadata) = h.applied(keyboard_audio);
    assert_eq!(seek_audio, audio_revision);
    assert_eq!(metadata.device_preview, Some(identity));
    assert_eq!(metadata.seek_request, Some(1));
    assert_eq!(
        h.render(),
        [[0.125; 2]; 64],
        "nonzero preroll must use the actual source-bearing overlay"
    );
    input.set_key(0, Some((60, 127, 2))).unwrap();
    assert_eq!(
        h.render(),
        [[0.25; 2]; 64],
        "seek attaches the same live monitor only after historical preroll"
    );
    input.set_key(0, None).unwrap();
    // Drain the released monitor voice's declick tail (the prepared ~2 ms
    // floor, 96 frames at 48 kHz) so the refusals below compare the settled
    // authored overlay alone.
    h.render();
    h.render();

    let mut stale = identity;
    stale.sequence += 1;
    h.service
        .submit_resident_arrangement_seek(h.seek_intent(
            2,
            canonical.state.revision,
            Some(stale),
            None,
        ))
        .unwrap();
    assert!(h.next().error.as_ref().unwrap().contains("preview changed"));
    assert!(
        h.seek_result()
            .result
            .unwrap_err()
            .contains("preview changed")
    );
    assert_eq!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire),
        seek_audio
    );
    h.refuse.store(true, std::sync::atomic::Ordering::Release);
    h.service
        .submit_resident_arrangement_seek(h.seek_intent(
            3,
            canonical.state.revision,
            Some(identity),
            None,
        ))
        .unwrap();
    assert!(h.next().error.is_none());
    assert!(
        h.seek_result()
            .result
            .unwrap_err()
            .contains("final admission refusal")
    );
    assert_eq!(h.render(), [[0.125; 2]; 64]);
    h.refuse.store(false, std::sync::atomic::Ordering::Release);
    // Terminal input cancellation changes physical input words, not the accepted selection
    // version. The first seek must prune that still-captured binding on acceptance; the actual
    // Service post-drive mirror must let the next seek capture the same updated preview version.
    // Cancel before dispatch so this owning regression needs no worker scheduling race or delay.
    input.cancel();
    let mut last_seek_audio = seek_audio;
    for request_id in [4, 5] {
        h.service
            .submit_resident_arrangement_seek(h.seek_intent(
                request_id,
                canonical.state.revision,
                Some(identity),
                None,
            ))
            .unwrap();
        assert!(h.next().error.is_none());
        let result = h.seek_result();
        let ResidentPublicationAcceptance::Submitted { audio_revision, .. } =
            result.result.unwrap()
        else {
            panic!("native repeated preview seek")
        };
        let (actual, metadata) = h.applied(last_seek_audio);
        assert_eq!(actual, audio_revision);
        assert_eq!(metadata.device_preview, Some(identity));
        assert_eq!(metadata.seek_request, Some(request_id));
        assert_eq!(h.render(), [[0.125; 2]; 64]);
        last_seek_audio = actual;
    }
    h.run(Request::device_gesture(GestureRequest::Cancel { key }));
    (applied, _) = h.applied(last_seek_audio);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Stop)
        .unwrap();
    h.render();

    let key = TuningGestureKey {
        generation: 0,
        token: 1,
    };
    let tuned = super::sampler::tuning(880.0);
    h.run(Request::TuningGesture(TuningGestureRequest::Begin { key }));
    let preview = h.run(Request::TuningGesture(TuningGestureRequest::Change {
        key,
        sequence: 1,
        tuning: tuned,
    }));
    let (tuning_audio, tuning_metadata) = h.applied(applied);
    applied = tuning_audio;
    assert_eq!(
        tuning_metadata.source_origin,
        hex_session::service::ResidentSourceOrigin::TuningPreview
    );
    let identity = preview.tuning_preview.as_ref().unwrap().identity;
    assert_eq!(
        preview
            .tuning_preview
            .as_ref()
            .unwrap()
            .state
            .project
            .tuning(),
        tuned
    );
    let next = Arc::new(hex_live_input::ComputerKeyboardInput::default());
    next.set_key(0, Some((60, 127, 1))).unwrap();
    let prepared = h.run(Request::PrepareComputerKeyboard {
        project_generation: 0,
        revision: canonical.state.revision,
        request_id: 10,
        track,
        input: Arc::clone(&next),
    });
    let (next_applied, metadata) = h.applied(applied);
    applied = next_applied;
    assert_eq!(metadata.tuning_preview, Some(identity));
    assert_eq!(
        metadata.source_origin,
        hex_session::service::ResidentSourceOrigin::TuningPreview
    );
    assert_eq!(prepared.tuning_preview.as_ref().unwrap().identity, identity);
    assert!(!next.is_cancelled());
    assert_eq!(h.render(), [[0.25; 2]; 64]);
    // A preview returning exactly to canonical tuning still carries the
    // accepted family's live-note phase. Then change away again before Cancel.
    let canonical_preview = h.run(Request::TuningGesture(TuningGestureRequest::Change {
        key,
        sequence: 2,
        tuning: canonical.state.project.tuning(),
    }));
    (applied, _) = h.applied(applied);
    assert_eq!(canonical_preview.state.project, canonical.state.project);
    assert!(!next.is_cancelled());
    assert_eq!(h.render(), [[0.25; 2]; 64]);
    let preview = h.run(Request::TuningGesture(TuningGestureRequest::Change {
        key,
        sequence: 3,
        tuning: tuned,
    }));
    (applied, _) = h.applied(applied);
    let identity = preview.tuning_preview.as_ref().unwrap().identity;
    assert!(!next.is_cancelled());
    assert_eq!(h.render(), [[0.25; 2]; 64]);
    h.refuse.store(true, std::sync::atomic::Ordering::Release);
    h.service
        .submit(Request::TuningGesture(TuningGestureRequest::Commit {
            key,
            sequence: 4,
            tuning: super::sampler::tuning(660.0),
        }))
        .unwrap();
    let refused = h.next();
    assert!(
        refused
            .tuning_gesture_ack
            .as_ref()
            .unwrap()
            .preview_retained
    );
    assert_eq!(refused.active_tuning_gesture, preview.active_tuning_gesture);
    assert_eq!(refused.tuning_preview.as_ref().unwrap().identity, identity);
    assert_eq!(refused.state.project, canonical.state.project);
    assert_eq!(refused.state.revision, canonical.state.revision);
    assert_eq!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire),
        applied
    );
    assert_eq!(h.render(), [[0.25; 2]; 64]);
    h.refuse.store(false, std::sync::atomic::Ordering::Release);
    let cancelled = h.run(Request::TuningGesture(TuningGestureRequest::Cancel { key }));
    let (cancelled_audio, metadata) = h.applied(applied);
    applied = cancelled_audio;
    assert!(metadata.tuning_preview.is_none());
    assert!(cancelled.active_tuning_gesture.is_none());
    assert!(cancelled.tuning_preview.is_none());
    assert_eq!(cancelled.state.project, canonical.state.project);
    assert_eq!(cancelled.state.revision, canonical.state.revision);
    assert_eq!(h.render(), [[0.25; 2]; 64]);
    // Canonical tuning edits and their global history use the same validated
    // family as previews; none may cancel the held physical input.
    let committed = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::SetTuning(tuned),
    )));
    (applied, _) = h.applied(applied);
    assert_eq!(committed.state.project.tuning(), tuned);
    assert!(!next.is_cancelled());
    assert_eq!(h.render(), [[0.25; 2]; 64]);
    for (request, expected) in [
        (Request::Undo, canonical.state.project.tuning()),
        (Request::Redo, tuned),
        (Request::Undo, canonical.state.project.tuning()),
    ] {
        let changed = h.run(request);
        (applied, _) = h.applied(applied);
        assert_eq!(changed.state.project.tuning(), expected);
        assert!(!next.is_cancelled());
        assert_eq!(h.render(), [[0.25; 2]; 64]);
    }
    assert!(loaded.playback.is_none());
}

#[test]
fn midi_recording_wire_and_physical_input_deliver_then_commit_one_native_history_edit() {
    use hex_audio::midi_recording::{Receipt, Target};
    use hex_engine::midi_capture::MidiCaptureBinding;
    use hex_project::{BeatTime, Command};
    use hex_session::midi_recording::{MidiTake, MidiTakeBinding};
    let _native = native_fixture();
    let mut h = ResidentHarness::new();
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::InsertTrackWithDevice {
            name: "record".into(),
            before_track: None,
            slot: hex_project::TrackDeviceSlot::Instrument,
            state: hex_project::test_instrument_state().unwrap(),
        },
    )));
    let track = added.state.project.tracks()[0].id();
    (applied, _) = h.applied(applied);
    let placed = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).unwrap(),
        },
    )));
    let clip = placed.state.project.track(track).unwrap().midi_clips()[0].id();
    (applied, _) = h.applied(applied);
    let binding = Arc::new(MidiTakeBinding::capture(&placed.state.project, track, clip).unwrap());
    let input = Arc::new(
        h.audio
            .as_ref()
            .unwrap()
            .control
            .new_computer_keyboard_input_on_control()
            .unwrap()
            .with_live_notes()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    h.run(Request::PrepareComputerKeyboard {
        project_generation: 0,
        revision: placed.state.revision,
        request_id: 51,
        track,
        input: Arc::clone(&input),
    });
    (applied, _) = h.applied(applied);
    assert_eq!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .recording_source()
            .unwrap()
            .audio_revision,
        applied
    );
    let hardware = input.begin_live_notes_activation_on_control().unwrap();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    // Existing render is deliberately not host-delivery evidence. Confirmed
    // capture below uses the native conversion helper into an explicit fake sink.
    h.render();
    let keys = input.begin_ordered_keys_on_control().unwrap();
    let source = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .recording_source()
        .unwrap();
    let target = Target {
        capture: MidiCaptureBinding {
            take_id: 1,
            track,
            device: binding.instrument(),
            sample_rate: 48_000,
            output_epoch: input.output_epoch_on_control().unwrap(),
            keys,
            hardware: Some(hardware),
            first_frame: binding.first_frame(),
            end_frame: binding.end_frame(),
            loop_region: binding.loop_region(),
            route: binding.capture_route(),
        },
        project_generation: 0,
        canonical_revision: placed.state.revision,
        audio_revision: source.audio_revision,
        output_identity: source.output_identity,
        transport_epoch: h
            .audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .transport_epoch
            .load(Acquire),
    };
    h.audio
        .as_mut()
        .unwrap()
        .control
        .midi_begin(target)
        .unwrap();
    input.set_key(0, Some((60, 100, 1))).unwrap();
    input.set_key(0, None).unwrap();
    let held = hex_midi::HeldNoteInput::default();
    hex_midi::deliver_packets_with_notes(
        &mut hex_midi::Decoder::default(),
        2,
        Default::default(),
        [&[0x92, 64, 37, 64, 0, 67, 70][..]],
        &held,
        &|_| {},
        &|event| {
            use hex_live_input::LiveNoteEvent;
            let event = match event {
                hex_midi::NoteEvent::On {
                    channel,
                    pitch,
                    velocity,
                } => LiveNoteEvent::NoteOn {
                    channel,
                    pitch,
                    velocity,
                },
                hex_midi::NoteEvent::Off {
                    channel,
                    pitch,
                    velocity,
                } => LiveNoteEvent::NoteOff {
                    channel,
                    pitch,
                    velocity,
                },
                _ => panic!("valid fixture message"),
            };
            input
                .live_notes()
                .unwrap()
                .publish(hardware, event)
                .unwrap();
        },
    );
    assert!(h.audio.as_mut().unwrap().control.midi_receipt().is_none());
    let mut frames = [[0.0; 2]; 64];
    let mut sink = [0.0_f32; 128];
    {
        let mut backend = h.callback.lock().unwrap();
        let allocations = allocation_counter::measure(|| {
            backend
                .as_mut()
                .unwrap()
                .render_direct(&mut frames, &mut sink)
                .unwrap()
        });
        assert_eq!(
            (
                allocations.count_total,
                allocations.bytes_total,
                allocations.count_current,
                allocations.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    assert_eq!(frames.as_flattened(), &sink);
    assert!(sink.iter().any(|value| *value != 0.0));
    let Receipt::Armed { clock, .. } = h.audio.as_mut().unwrap().control.midi_receipt().unwrap()
    else {
        panic!("armed before notes")
    };
    let mut take = MidiTake::new(binding.first_frame(), binding.end_frame(), clock).unwrap();
    while let Some(receipt) = h.audio.as_mut().unwrap().control.midi_receipt() {
        let Receipt::Note {
            note,
            content_frame,
            ..
        } = receipt
        else {
            panic!("note prefix")
        };
        take.push(note, content_frame).unwrap();
    }
    h.audio.as_ref().unwrap().control.stop();
    h.callback
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .render_direct(&mut frames, &mut sink)
        .unwrap();
    let Receipt::Finished {
        clock: Some(stop), ..
    } = h.audio.as_mut().unwrap().control.midi_receipt().unwrap()
    else {
        panic!("finish from delivered boundary")
    };
    assert_eq!(stop.content_frame, clock.content_frame + 64);
    take.finish(stop).unwrap();
    let mut captured = take
        .notes()
        .iter()
        .map(|n| (n.pitch, n.channel, n.velocity))
        .collect::<Vec<_>>();
    captured.sort_unstable();
    assert_eq!(captured, [(60, 0, 100), (64, 2, 37), (67, 2, 70)]);
    assert_eq!(take.notes().last().unwrap().end_frame, stop.content_frame);
    let _ = input.seal_ordered_keys_on_control(keys);
    let notes: Arc<[_]> = Arc::from(take.notes());
    // Refuse the actual final resource admission. Canonical notes/history stay
    // unchanged and the immutable delivered take remains available for retry.
    h.refuse.store(true, std::sync::atomic::Ordering::Release);
    h.service
        .submit(Request::CommitMidiTake {
            author_order: None,
            request_id: 61,
            project_generation: 0,
            revision: placed.state.revision,
            binding: Arc::clone(&binding),
            notes: Arc::clone(&notes),
            expressions: Arc::from([]),
            stop_frame: stop.content_frame,
        })
        .unwrap();
    let refused = h.next();
    assert!(!refused.midi_take_complete.unwrap().accepted);
    assert!(refused.error.is_some());
    assert_eq!(refused.state.project, placed.state.project);
    h.refuse.store(false, std::sync::atomic::Ordering::Release);
    let committed = h.run(Request::CommitMidiTake {
        author_order: None,
        request_id: 62,
        project_generation: 0,
        revision: placed.state.revision,
        binding,
        notes: Arc::clone(&notes),
        expressions: Arc::from([]),
        stop_frame: stop.content_frame,
    });
    assert!(committed.midi_take_complete.unwrap().accepted);
    (applied, _) = h.applied(applied);
    let recorded = committed.state.project.midi_clip(clip).unwrap().notes();
    assert_eq!(recorded.len(), 3);
    for (actual, expected) in recorded.iter().zip(notes.iter()) {
        assert_eq!(
            (actual.pitch(), actual.channel(), actual.velocity()),
            (expected.pitch, expected.channel, expected.velocity)
        );
        let actual_frame = committed
            .state
            .project
            .tempo_map()
            .beat_to_frame(actual.start())
            .unwrap();
        assert!(actual_frame.abs_diff(expected.start_frame) <= 1);
        let end = BeatTime::from_raw(
            actual
                .start()
                .raw()
                .checked_add(actual.duration().raw())
                .unwrap(),
        );
        let actual_end = committed
            .state
            .project
            .tempo_map()
            .beat_to_frame(end)
            .unwrap();
        assert!(actual_end.abs_diff(expected.end_frame) <= 1);
    }
    let encoded = hex_storage::encode(&committed.state.project).unwrap();
    assert_eq!(
        hex_storage::decode(&encoded).unwrap().snapshot(),
        committed.state.project.snapshot()
    );
    let undone = h.run(Request::Undo);
    (applied, _) = h.applied(applied);
    assert!(
        undone
            .state
            .project
            .midi_clip(clip)
            .unwrap()
            .notes()
            .is_empty()
    );
    let redone = h.run(Request::Redo);
    h.applied(applied);
    assert_eq!(
        redone.state.project.snapshot(),
        committed.state.project.snapshot()
    );
    assert_eq!(notes.len(), 3);
}

#[test]
fn sealed_native_take_recovery_uses_canonical_publication_and_one_undo() {
    use hex_session::service::{
        AutomationRecoveryFileIdentity, DeviceAutomationTakeProgress, DeviceAutomationTakeScope,
        DeviceCaptureTarget,
    };
    use hex_storage::automation_draft::{
        AppliedEvent, CaptureClock, DraftClock, DraftProvenance, DraftTarget, DraftTerminal,
        DraftWriter,
    };
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(8192);
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let inserted = h.run(Request::Edit(hex_project::Command::from(
        hex_project::DeviceCommand::InsertMainDevice {
            before: None,
            state: hex_engine::default_native_device_state(hex_engine::DeviceTypeId::from_static(
                "hex.utility",
            ))
            .unwrap(),
        },
    )));
    applied = h.applied(applied).0;
    let device = inserted.state.project.main_devices()[0].id();
    let target = hex_engine::native_parameter_input_target(
        &inserted.state.project,
        device,
        hex_project::DeviceAutomationTarget::HostOutputGain,
    )
    .unwrap();
    let context = h.submitted.unwrap().1.context;
    let scope = DeviceAutomationTakeScope {
        target: DeviceCaptureTarget::Native(target),
        stamp: DraftProvenance {
            sample_rate: 48_000,
            output_identity: 1,
            project_generation: context.project_generation,
            editor_revision: context.editor_revision,
            audio_revision: 1,
            transport_epoch: 1,
            gesture_serial: 1,
        },
    };
    // Canonical sealed-file fixture; capture receipt provenance is tested by the
    // recording owner. This test exercises the real native publication consumer.
    let path = files.0.join("native-sealed.hex-automation-draft");
    let mut writer = DraftWriter::create_with_clock(
        &path,
        &inserted.state.project,
        DraftTarget::Device {
            device,
            target: target.target(),
        },
        scope.stamp,
        CaptureClock {
            sample_rate: 48_000,
            loop_region: None,
        },
    )
    .unwrap();
    writer
        .append(&[AppliedEvent {
            sequence: 1,
            performance_frame: 12,
            content_frame: 4,
            loop_pass: 0,
            value: hex_project::AutomationValue::new(0.75).unwrap(),
        }])
        .unwrap();
    writer
        .finish(DraftTerminal::Finished(DraftClock {
            performance_frame: 24,
            content_frame: 16,
            loop_pass: 0,
        }))
        .unwrap();
    drop(writer);
    let bytes = std::fs::read(&path).unwrap();
    let inspected = h.run(Request::InspectSealedAutomationRecovery {
        request_id: 41,
        path: path.clone(),
    });
    assert!(inspected.error.is_none(), "{:?}", inspected.error);
    assert_eq!(inspected.state.project, inserted.state.project);
    assert_eq!(inspected.state.revision, inserted.state.revision);
    let DeviceAutomationTakeProgress::SealedFile(selected) =
        inspected.device_automation_take_complete.unwrap().progress
    else {
        panic!("finished recovery file did not produce an exact selection");
    };
    let recovered = h.run(Request::RecoverDeviceAutomationTake {
        request_id: 42,
        target: selected.target,
        expected: selected.provenance,
        path: selected.path,
        context,
        identity: AutomationRecoveryFileIdentity::Sealed(selected.identity),
    });
    assert_eq!(
        recovered.device_automation_take_complete.unwrap().progress,
        DeviceAutomationTakeProgress::Committed
    );
    assert_ne!(recovered.state.project, inserted.state.project);
    h.applied(applied);
    #[cfg(all(
        feature = "allocation-probe",
        target_os = "macos",
        target_arch = "aarch64"
    ))]
    {
        let mut output = [[0.0; 2]; 64];
        let mut host = [0.0; 128];
        let mut slot = h.callback.lock().unwrap();
        let callback = slot.as_mut().unwrap();
        let measured = allocation_counter::measure(|| {
            callback
                .render_native_direct(&mut output, &mut host)
                .unwrap()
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
    }
    let undone = h.run(Request::Undo);
    assert_eq!(undone.state.project, inserted.state.project);
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}

#[test]
fn empty_track_creation_preserves_playing_resident_pcm() {
    use hex_project::{Command, Created};

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    h.next();
    let (initial, _) = h.applied(0);
    let before = h.run(Request::Import(files.wav(48_000, 96_000)));
    let (playing_source, _) = h.applied(initial);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    assert_eq!(h.render(), [[0.25; 2]; 64]);

    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::InsertDefaultTrackWithGain {
            destination: hex_project::TrackDestination {
                parent_group: None,
                before: None,
            },
            gain: 0.25,
        },
    )));
    let Some(Created::Track(track)) = added.created else {
        panic!("created empty track");
    };
    let track = added.state.project.track(track).unwrap();
    assert_eq!(track.gain(), 0.25);
    assert!(track.devices().is_empty() && track.instrument().is_none());
    assert!(track.clips().is_empty() && track.midi_clips().is_empty());
    assert_eq!(
        added.state.project.session(),
        before.state.project.session()
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        h.pump();
        assert_eq!(h.render(), [[0.25; 2]; 64]);
        let status = h.audio.as_ref().unwrap().status().unwrap();
        assert!(status.playing.load(Acquire));
        if status.applied_revision.load(Acquire) > playing_source {
            assert_eq!(h.render(), [[0.25; 2]; 64]);
            break;
        }
        assert!(Instant::now() < deadline, "empty track never installed");
        std::thread::yield_now();
    }
}

#[test]
fn resident_picker_replacement_cancels_the_exact_queued_graph() {
    use hex_engine::{DeviceTypeId, NativeDeviceClass};
    use hex_project::Command;
    use hex_session::service::{DeviceInsertOutcome, PluginEffectControl, TrackCatalogPlacement};

    let _native = native_fixture();
    let mut h = ResidentHarness::new();
    h.next();
    let (initial, _) = h.applied(0);
    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "instrument".into(),
        },
    )));
    let (without_instrument, _) = h.applied(initial);
    let track = added.state.project.tracks()[0].id();
    let class = NativeDeviceClass::Instrument;
    let state = hex_engine::default_native_device_state_for_class(
        class,
        DeviceTypeId::from_static("hex.test.sine"),
    )
    .unwrap();
    let seeded = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertInstrument { track, state },
    )));
    let (prior_revision, metadata) = h.applied(without_instrument);
    let instrument = seeded
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    h.enable_confirmed_device_inserts();

    let control = Arc::new(PluginEffectControl::default());
    let staged = h.run(Request::LoadTrackCatalogDevice {
        project_generation: metadata.context.project_generation,
        revision: seeded.state.revision,
        track,
        class,
        type_id: DeviceTypeId::from_static("hex.instrument.operator"),
        placement: TrackCatalogPlacement::ReplaceInstrument(instrument),
        control: Arc::clone(&control),
    });
    assert!(!staged.request_complete);
    assert_eq!(staged.state.project, seeded.state.project);
    assert!(control.cancel());
    assert_eq!(h.render(), [[0.0; 2]; 64]);
    let terminal = h.next();
    assert_eq!(terminal.state.project, seeded.state.project);
    let proposal = terminal.device_insert_proposal_complete.unwrap();
    assert!(!proposal.accepted && Arc::ptr_eq(&proposal.control, &control));
    assert_eq!(
        terminal.device_insert_complete.unwrap().outcome,
        DeviceInsertOutcome::Cancelled
    );
    assert_eq!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire),
        prior_revision
    );
}

#[test]
fn staged_native_insert_is_refused_on_real_output_fault_without_a_late_commit() {
    use hex_session::service::DeviceInsertOutcome;

    let _native = native_fixture();
    let mut h = ResidentHarness::new();
    let initial = h.next();
    assert!(initial.error.is_none());
    h.applied(0);
    let predecessor = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .recording_source()
        .unwrap();
    h.enable_confirmed_device_inserts();
    let insert = || {
        Request::Edit(hex_project::Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_engine::default_native_device_state_for_class(
                    hex_engine::NativeDeviceClass::Effect,
                    hex_engine::DeviceTypeId::from_static("hex.utility"),
                )
                .unwrap(),
            },
        ))
    };
    h.refuse.store(true, std::sync::atomic::Ordering::Release);
    h.service.submit(insert()).unwrap();
    let refused = h.next();
    assert!(refused.error.unwrap().contains("final admission refusal"));
    assert_eq!(refused.state.project, initial.state.project);
    let current = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .recording_source();
    assert_eq!(current, Some(predecessor));
    h.refuse.store(false, std::sync::atomic::Ordering::Release);

    h.service.submit(insert()).unwrap();

    let pending = h.next();
    assert!(pending.error.is_none(), "{:?}", pending.error);
    assert!(!pending.request_complete);
    assert_eq!(pending.state.project, initial.state.project);
    h.callback
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .report_device_error()
        .unwrap();
    // Do not run another callback. The actual resident worker must observe
    // the native error and close that publication without waiting for expiry.
    let terminal = h.next();
    let receipt = terminal.device_insert_complete.unwrap();
    assert_eq!(
        receipt.submission.output_identity,
        predecessor.output_identity
    );
    assert_eq!(receipt.outcome, DeviceInsertOutcome::OutputClosed);
    assert!(terminal.error.unwrap().contains("restart audio"));
    assert_eq!(terminal.state.project, initial.state.project);
    assert!(!terminal.state.can_undo);
    // A retired native callback still cannot make the lost candidate current.
    h.render();
    assert_ne!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire),
        receipt.submission.audio_revision,
    );

    let restarted = h.run(Request::RestartAudio {
        project_generation: predecessor.context.project_generation,
        request_id: 1,
    });
    assert_eq!(restarted.state.project, initial.state.project);
    h.release_relinquished_output();
    h.wait_fresh_output(predecessor.output_identity);
    let (_, recovered) = h.applied(0);
    assert_eq!(recovered.context, predecessor.context);
    let fresh = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .recording_source()
        .unwrap();
    assert_ne!(fresh.output_identity, predecessor.output_identity);
    assert_eq!(fresh.context, predecessor.context);

    h.service.submit(insert()).unwrap();
    let pending = h.next();
    assert!(pending.error.is_none(), "{:?}", pending.error);
    assert!(!pending.request_complete);
    assert!(pending.state.project.main_devices().is_empty());
    h.render();
    let installed = h.next();
    let receipt = installed.device_insert_complete.unwrap();
    assert_eq!(receipt.outcome, DeviceInsertOutcome::Installed);
    assert_eq!(receipt.submission.output_identity, fresh.output_identity);
    assert_eq!(installed.state.project.main_devices().len(), 1);
    assert!(installed.state.can_undo);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn running_native_replacement_keeps_the_installed_device_until_exact_receipt() {
    use hex_engine::{DeviceTypeId, NativeDeviceClass, default_native_device_state_for_class};
    use hex_project::Command;
    use hex_session::service::{DeviceInsertOutcome, GraphEditOperation};

    fn status(h: &ResidentHarness) -> &hex_audio::prepared::Status {
        h.audio.as_ref().unwrap().status().unwrap()
    }

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    h.next();
    let (applied, _) = h.applied(0);
    h.run(Request::Import(files.wav(48_000, 8192)));
    let (applied, _) = h.applied(applied);
    let before = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertMainDevice {
            before: None,
            state: default_native_device_state_for_class(
                NativeDeviceClass::Effect,
                DeviceTypeId::from_static("hex.utility"),
            )
            .unwrap(),
        },
    )));
    h.applied(applied);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    assert_eq!(h.render(), [[0.25; 2]; 64]);
    let predecessor = status(&h).recording_source().unwrap();
    h.enable_confirmed_device_inserts();
    let device = before.state.project.main_devices()[0].id();
    let limiter = DeviceTypeId::from_static("hex.limiter");
    for proceed in [false, true] {
        h.service
            .submit(Request::ReplaceNativeDevice {
                device,
                class: NativeDeviceClass::Effect,
                type_id: Box::new(limiter),
            })
            .unwrap();
        let pending = h.next();
        assert!(
            pending.error.is_none(),
            "replacement refused: {:?}",
            pending.error
        );
        assert_eq!(status(&h).recording_source(), Some(predecessor));
        assert!(
            !pending.request_complete,
            "replacement completed before audio confirmed its graph"
        );
        assert_eq!(pending.state.project, before.state.project);
        assert_eq!(h.render(), [[0.25; 2]; 64]);
        let offered = h.next();
        let offer = offered.device_insert_confirmation.unwrap();
        assert_eq!(offer.operation(), GraphEditOperation::ReplaceDevice);
        assert_eq!(offered.state.project, before.state.project);
        assert_eq!(status(&h).recording_source(), Some(predecessor));
        if !proceed {
            assert!(offer.cancel());
            let cancelled = h.next();
            assert_eq!(
                cancelled.device_insert_complete.unwrap().outcome,
                DeviceInsertOutcome::Cancelled
            );
            assert_eq!(cancelled.state.project, before.state.project);
            assert_eq!(cancelled.state.revision, before.state.revision);
            assert_eq!(cancelled.state.can_undo, before.state.can_undo);
            assert_eq!(h.render(), [[0.25; 2]; 64]);
            continue;
        }
        let (submitted, resume) = h.probe_next_submitted_device_insert();
        assert!(offer.proceed());
        let confirmed = submitted.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(status(&h).recording_source(), Some(predecessor));
        resume.send(()).unwrap();
        assert_eq!(h.render()[0], [0.25 * 127.0 / 128.0; 2]);
        assert_eq!(h.render()[63], [0.0; 2]);
        assert_eq!(status(&h).recording_source(), Some(predecessor));
        h.render();
        let installed = h.next();
        assert_eq!(installed.status.as_deref(), Some("device replaced"));
        let receipt = installed.device_insert_complete.unwrap();
        assert_eq!(receipt.outcome, DeviceInsertOutcome::Installed);
        assert_eq!(receipt.submission, confirmed);
        assert_eq!(
            confirmed.audio_revision,
            status(&h).recording_source().unwrap().audio_revision
        );
        assert_eq!(installed.state.project.main_devices().len(), 1);
        assert_eq!(
            installed
                .state
                .project
                .device(device)
                .unwrap()
                .state()
                .type_id(),
            limiter
        );
        assert_eq!(installed.state.revision, before.state.revision + 1);
        h.audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::Stop)
            .unwrap();
        h.render();
        let undone = h.run(Request::Undo);
        assert_eq!(undone.state.project, before.state.project);
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn confirmed_limiter_keeps_the_same_output_and_commits_only_after_its_fade() {
    confirmed_limiter_keeps_the_same_output(262_144, false, LimiterEdit::Insert);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn confirmed_limiter_resumes_file_backed_audio_on_the_same_output() {
    confirmed_limiter_keeps_the_same_output(8_192, true, LimiterEdit::Insert);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn removing_longer_main_limiter_retains_the_running_pass_delay_without_consent() {
    use hex_project::Command;
    const MARKER_START: u64 = 8192;
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    assert!(h.next().error.is_none());
    let mut applied = h.applied(0).0;
    h.run(Request::Import(files.wav(48_000, 16_384)));
    applied = h.applied(applied).0;
    h.run(Request::ImportToNewTrack {
        path: files.constant_wav("marker.wav", 48_000, 4096, &[4096]),
        before_track: None,
        start: MARKER_START,
    });
    applied = h.applied(applied).0;
    let limiter = hex_engine::default_native_device_state(hex_engine::DeviceTypeId::from_static(
        "hex.limiter",
    ))
    .unwrap();
    let lookahead = hex_engine::native_device_descriptors(limiter.type_id())
        .unwrap()
        .iter()
        .find(|descriptor| descriptor.label == "lookahead")
        .unwrap()
        .id;
    let limiter = hex_engine::patch_native_device_parameter(
        &limiter,
        lookahead,
        hex_session::device_gesture::ParameterValue::Choice(1),
    )
    .unwrap();
    let inserted = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertMainDevice {
            before: None,
            state: limiter,
        },
    )));
    h.applied(applied);
    let device = inserted.state.project.main_devices()[0].id();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    for block in 0..RESERVED_FRAMES_48K.div_ceil(64) {
        for (offset, frame) in h.render().into_iter().enumerate() {
            let index = block * 64 + offset;
            let expected = if index < RESERVED_FRAMES_48K {
                0.0
            } else {
                0.25
            };
            assert_eq!(frame, [expected; 2], "initial frame {index}");
        }
    }
    assert_eq!(h.render(), [[0.25; 2]; 64]);
    h.enable_confirmed_device_inserts();
    let installed = install_running_device_edit(
        &mut h,
        "remove main limiter",
        Request::Edit(Command::from(hex_project::DeviceCommand::RemoveDevice(
            device,
        ))),
        &inserted.state,
    );
    assert!(installed.state.project.main_devices().is_empty());
    let status = h.audio.as_ref().unwrap().status().unwrap();
    assert!(status.playing.load(Acquire));
    let expected_edge = MARKER_START + RESERVED_FRAMES_48K as u64;
    let mut frame = status.position.load(Acquire);
    assert!(
        frame < MARKER_START,
        "fixture marker played before the edit"
    );
    while frame <= expected_edge {
        let block = h.render();
        for (offset, sample) in block.into_iter().enumerate() {
            let expected = if frame + (offset as u64) < expected_edge {
                0.25
            } else {
                0.375
            };
            assert_eq!(
                sample,
                [expected; 2],
                "output frame {}",
                frame + offset as u64
            );
        }
        frame += 64;
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn cutting_limiter_from_file_backed_playback_requires_consent_and_commits_clipboard() {
    confirmed_limiter_keeps_the_same_output(8_192, true, LimiterEdit::CutDevice);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn removing_track_with_limiter_keeps_the_other_track_audible() {
    confirmed_limiter_keeps_the_same_output(
        262_144,
        false,
        LimiterEdit::RemoveTrack { routed: false },
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn removing_track_with_limiter_keeps_the_other_stream_audible() {
    confirmed_limiter_keeps_the_same_output(
        8_192,
        true,
        LimiterEdit::RemoveTrack { routed: false },
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn removing_track_with_limiter_and_return_requires_consent_and_keeps_the_same_output() {
    confirmed_limiter_keeps_the_same_output(
        262_144,
        false,
        LimiterEdit::RemoveTrack { routed: true },
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn install_running_device_edit(
    harness: &mut ResidentHarness,
    action: &str,
    request: Request,
    previous: &hex_session::service::ViewState,
) -> Event {
    install_running_device_edit_observing(harness, action, request, previous, |_| {})
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn install_running_device_edit_observing(
    harness: &mut ResidentHarness,
    action: &str,
    request: Request,
    previous: &hex_session::service::ViewState,
    observe: impl Fn(&[hex_engine::Frame; 64]),
) -> Event {
    use hex_session::service::DeviceInsertOutcome;

    fn status(harness: &ResidentHarness) -> &hex_audio::prepared::Status {
        harness.audio.as_ref().unwrap().status().unwrap()
    }

    assert!(status(harness).playing.load(Acquire));
    let predecessor = status(harness).recording_source().unwrap();
    let pending = harness.run(request);
    assert!(
        !pending.request_complete,
        "{action} completed before its exact callback receipt"
    );
    assert_eq!(pending.state.project, previous.project);
    assert_eq!(pending.state.revision, previous.revision);
    assert_eq!(status(harness).recording_source(), Some(predecessor));
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        observe(&harness.render());
        harness.pump();
        if let Ok(event) = harness.service.try_event() {
            assert!(event.error.is_none(), "{:?}", event.error);
            assert!(event.request_complete);
            assert!(
                event.device_insert_confirmation.is_none(),
                "{action} requested an interruption"
            );
            let receipt = event.device_insert_complete.unwrap();
            assert_eq!(receipt.outcome, DeviceInsertOutcome::Installed);
            assert_eq!(
                status(harness).recording_source(),
                Some(hex_audio::prepared::AppliedAudioSource {
                    output_identity: receipt.submission.output_identity,
                    audio_revision: receipt.submission.audio_revision,
                    context: receipt.submission.context,
                }),
                "{action} installed a different source"
            );
            assert_eq!(event.state.revision, previous.revision + 1);
            return event;
        }
        assert!(Instant::now() < deadline, "{action} did not install");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn undo_and_redo_a_held_sine_move_waits_for_the_callback_receipt() {
    assert_held_instrument_move_history(HeldMoveInstrument::Sine);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn undo_and_redo_a_held_vector_move_waits_for_the_callback_receipt() {
    assert_held_instrument_move_history(HeldMoveInstrument::Vector);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn undo_and_redo_a_held_sampler_move_waits_for_the_callback_receipt() {
    assert_held_instrument_move_history(HeldMoveInstrument::Sampler);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
enum HeldMoveInstrument {
    Sine,
    Vector,
    Sampler,
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn assert_held_instrument_move_history(instrument: HeldMoveInstrument) {
    use hex_project::{BeatTime, Command, Created, DeviceSelectionIds, TrackDeviceSlot};
    use hex_session::device_gesture::{ParameterId, ParameterValue};

    let _native = native_fixture();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let sampler_files = matches!(instrument, HeldMoveInstrument::Sampler).then(Files::new);
    let (source, added) = if let Some(files) = sampler_files.as_ref() {
        let track = h.run(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "source".into(),
            },
        )));
        let Some(Created::Track(source)) = track.created else {
            panic!("source track");
        };
        applied = h.applied(applied).0;
        let loaded = h.run(Request::LoadFirstSampler {
            request_id: 1,
            project_generation: 0,
            revision: track.state.revision,
            target: hex_session::service::SamplerLoadTarget::Track {
                track: source,
                slot: hex_session::service::SamplerLoadSlot::New(
                    hex_project::InstrumentLoadPlacement::First,
                ),
            },
            path: files.wav(48_000, 96_000),
            cancel: Arc::new(AtomicBool::new(false)),
        });
        assert!(loaded.error.is_none(), "{:?}", loaded.error);
        (source, loaded)
    } else {
        let state = if matches!(instrument, HeldMoveInstrument::Vector) {
            let class = hex_engine::NativeDeviceClass::Instrument;
            let state = hex_engine::default_native_device_state_for_class(
                class,
                hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
            )
            .unwrap();
            hex_engine::patch_native_device_parameter_for_class(
                class,
                &state,
                ParameterId::from_static(20_001),
                ParameterValue::Bool(true),
            )
            .unwrap()
        } else {
            hex_project::test_instrument_state().unwrap()
        };
        let added = h.run(Request::Edit(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "source".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state,
            },
        )));
        let Some(Created::Track(source)) = added.created else {
            panic!("source track");
        };
        (source, added)
    };
    applied = h.applied(applied).0;
    let device = added
        .state
        .project
        .track(source)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let target = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiTrack {
            name: "destination".into(),
        },
    )));
    let Some(Created::Track(destination)) = target.created else {
        panic!("destination track");
    };
    applied = h.applied(applied).0;
    let placed = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::PlaceMidiClip {
            track: source,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).unwrap(),
        },
    )));
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("midi clip");
    };
    applied = h.applied(applied).0;
    let original = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(3).unwrap(),
            pitch: 60,
            channel: 0,
            velocity: 100,
        },
    )));
    h.applied(applied);
    h.enable_confirmed_device_inserts();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    for _ in 0..8 {
        h.render();
    }
    assert!(
        h.render()
            .iter()
            .flat_map(|sample| sample.iter())
            .any(|lane| lane.abs() > 1e-4)
    );

    let moved = install_running_device_edit(
        &mut h,
        "move",
        Request::MoveTrackDevices {
            project_generation: 0,
            revision: original.state.revision,
            source,
            selected: DeviceSelectionIds::new(&[device]).unwrap(),
            destination,
        },
        &original.state,
    );
    assert!(
        moved
            .state
            .project
            .track(source)
            .unwrap()
            .instrument()
            .is_none()
    );
    assert_eq!(
        moved
            .state
            .project
            .track(destination)
            .unwrap()
            .instrument()
            .unwrap()
            .id(),
        device
    );

    let undone = install_running_device_edit(&mut h, "undo", Request::Undo, &moved.state);
    assert_eq!(undone.state.project, original.state.project);
    let redone = install_running_device_edit(&mut h, "redo", Request::Redo, &undone.state);
    assert_eq!(redone.state.project, moved.state.project);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn utility_prefix_move_undo_and_redo_wait_for_the_running_audio_cut() {
    use hex_project::{Command, Created, DeviceSelectionIds};

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 16_384)));
    applied = h.applied(applied).0;
    let source = imported.state.project.tracks()[0].id();
    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "destination".into(),
        },
    )));
    applied = h.applied(applied).0;
    let Some(Created::Track(destination)) = added.created else {
        panic!("destination track");
    };
    let state = |kind| {
        hex_engine::default_native_device_state(hex_engine::DeviceTypeId::from_static(kind))
            .unwrap()
    };
    h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track: destination,
            before: None,
            state: state("hex.utility"),
        },
    )));
    applied = h.applied(applied).0;
    let original = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track: source,
            before: None,
            state: state("hex.delay"),
        },
    )));
    h.applied(applied);
    let Some(Created::Device(device)) = original.created else {
        panic!("delay");
    };
    h.enable_confirmed_device_inserts();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    for _ in 0..8 {
        h.render();
    }
    let moved = install_running_device_edit(
        &mut h,
        "move",
        Request::MoveTrackDevices {
            project_generation: 0,
            revision: original.state.revision,
            source,
            selected: DeviceSelectionIds::new(&[device]).unwrap(),
            destination,
        },
        &original.state,
    );
    assert_eq!(
        moved
            .state
            .project
            .track(destination)
            .unwrap()
            .devices()
            .len(),
        2
    );
    let undone = install_running_device_edit(&mut h, "undo", Request::Undo, &moved.state);
    assert_eq!(undone.state.project, original.state.project);
    let redone = install_running_device_edit(&mut h, "redo", Request::Redo, &undone.state);
    assert_eq!(redone.state.project, moved.state.project);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn resident_discontiguous_reorder_history_restores_exact_order_at_each_audio_cut() {
    use hex_project::{Command, Created, DeviceChainOwner, DeviceSelectionIds};

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    assert!(h.next().error.is_none());
    let mut applied = h.applied(0).0;
    let imported = h.run(Request::Import(files.wav(48_000, 32_768)));
    applied = h.applied(applied).0;
    let track = imported.state.project.tracks()[0].id();
    let state = |kind| {
        hex_engine::default_native_device_state(hex_engine::DeviceTypeId::from_static(kind))
            .unwrap()
    };
    let mut original = imported;
    let mut order = Vec::with_capacity(4);
    for kind in ["hex.utility", "hex.delay", "hex.utility", "hex.delay"] {
        original = h.run(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: state(kind),
            },
        )));
        let Some(Created::Device(id)) = original.created else {
            panic!("one inserted device");
        };
        order.push(id);
        applied = h.applied(applied).0;
    }
    let [first, second, third, fourth]: [hex_project::DeviceId; 4] = order.try_into().unwrap();
    h.enable_confirmed_device_inserts();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    for _ in 0..8 {
        h.render();
    }
    assert!(h.render().iter().flatten().any(|sample| *sample != 0.0));

    let reordered = install_running_device_edit(
        &mut h,
        "reorder",
        Request::ReorderDevices {
            project_generation: 0,
            revision: original.state.revision,
            owner: DeviceChainOwner::Track(track),
            selected: DeviceSelectionIds::new(&[first, third]).unwrap(),
            before: None,
        },
        &original.state,
    );
    let devices = reordered.state.project.track(track).unwrap().devices();
    let order: Vec<_> = devices.iter().map(hex_project::Device::id).collect();
    assert_eq!(order, [second, fourth, first, third]);
    // This order cannot restore the original interleaving with a single reorder.
    let undone =
        install_running_device_edit(&mut h, "undo reorder", Request::Undo, &reordered.state);
    assert_eq!(undone.state.project, original.state.project);
    let redone = install_running_device_edit(&mut h, "redo reorder", Request::Redo, &undone.state);
    assert_eq!(redone.state.project, reordered.state.project);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn live_device_churn_keeps_the_other_track_playing_through_history() {
    use hex_project::{
        Command, Created, DeviceChainOwner, DeviceCommand, DeviceSelectionIds, TrackCommand,
    };

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    assert!(h.next().error.is_none());
    let mut applied = h.applied(0).0;
    let imported = h.run(Request::Import(files.constant_wav(
        "edited.wav",
        48_000,
        65_536,
        &[8192, 0],
    )));
    let source = imported.state.project.tracks()[0].id();
    applied = h.applied(applied).0;
    h.run(Request::ImportToNewTrack {
        path: files.constant_wav("bed.wav", 48_000, 65_536, &[0, 4096]),
        before_track: None,
        start: 0,
    });
    applied = h.applied(applied).0;
    let added = h.run(Request::Edit(Command::from(TrackCommand::AddTrack {
        name: "destination".into(),
    })));
    let Some(Created::Track(destination)) = added.created else {
        panic!("destination")
    };
    applied = h.applied(applied).0;
    let insert = || {
        Request::Edit(Command::from(DeviceCommand::InsertDevice {
            track: source,
            before: None,
            state: hex_engine::default_native_device_state(hex_devices::utility::UTILITY_TYPE_ID)
                .unwrap(),
        }))
    };
    let mut current = h.run(insert());
    let Some(Created::Device(anchor)) = current.created else {
        panic!("anchor")
    };
    h.applied(applied);
    h.enable_confirmed_device_inserts();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    for _ in 0..8 {
        h.render();
    }
    assert_eq!(h.render(), [[0.25, 0.125]; 64]);

    let apply = |h: &mut ResidentHarness, previous: &Event, action, request| {
        install_running_device_edit_observing(h, action, request, &previous.state, |block| {
            assert!(
                block
                    .iter()
                    .all(|[left, right]| left.is_finite() && *right == 0.125),
                "{action} interrupted the independent track"
            );
        })
    };
    // Reuse the same output and history so the next cut sees the last retirement.
    for _ in 0..4 {
        let inserted = apply(&mut h, &current, "insert", insert());
        let Some(Created::Device(device)) = inserted.created else {
            panic!("inserted device")
        };
        let chain = inserted.state.project.track(source).unwrap().devices();
        assert_eq!([chain[0].id(), chain[1].id()], [anchor, device]);
        let reordered = apply(
            &mut h,
            &inserted,
            "reorder",
            Request::ReorderDevices {
                project_generation: 0,
                revision: inserted.state.revision,
                owner: DeviceChainOwner::Track(source),
                selected: DeviceSelectionIds::new(&[device]).unwrap(),
                before: Some(anchor),
            },
        );
        let chain = reordered.state.project.track(source).unwrap().devices();
        assert_eq!([chain[0].id(), chain[1].id()], [device, anchor]);
        let moved = apply(
            &mut h,
            &reordered,
            "move",
            Request::Edit(Command::from(DeviceCommand::MoveDevice {
                device,
                track: destination,
                before: None,
            })),
        );
        assert_eq!(
            moved.state.project.track(destination).unwrap().devices()[0].id(),
            device
        );
        let undone = apply(&mut h, &moved, "undo move", Request::Undo);
        assert_eq!(undone.state.project, reordered.state.project);
        let redone = apply(&mut h, &undone, "redo move", Request::Redo);
        assert_eq!(redone.state.project, moved.state.project);
        let removed = apply(
            &mut h,
            &redone,
            "remove",
            Request::Edit(Command::from(DeviceCommand::RemoveDevice(device))),
        );
        assert!(removed.state.project.device(device).is_none());
        let restored = apply(&mut h, &removed, "undo remove", Request::Undo);
        assert_eq!(restored.state.project, moved.state.project);
        current = apply(&mut h, &restored, "redo remove", Request::Redo);
        assert_eq!(current.state.project, removed.state.project);
        assert_eq!(h.render(), [[0.25, 0.125]; 64]);
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn ordinary_zero_latency_track_and_device_edits_keep_compensated_playback_running() {
    use hex_project::{Command, Created};
    use hex_session::service::{DeviceInsertOutcome, ViewState};

    const REFERENCE_FRAMES: u32 = 16_384;
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(262_144);
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    // Independent channels distinguish a fade on the moved route from an output cut.
    let imported = h.run(Request::Import(files.constant_wav(
        "destination.wav",
        48_000,
        32_768,
        &[8192, 0],
    )));
    let destination = imported.state.project.tracks()[0].id();
    applied = h.applied(applied).0;
    h.run(Request::ImportToNewTrack {
        path: files.constant_wav("unaffected.wav", 48_000, REFERENCE_FRAMES, &[0, 4096]),
        before_track: None,
        start: 0,
    });
    applied = h.applied(applied).0;
    let state = |id| {
        hex_engine::default_native_device_state(hex_engine::DeviceTypeId::from_static(id)).unwrap()
    };
    h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertMainDevice {
            before: None,
            state: state("hex.limiter"),
        },
    )));
    h.applied(applied);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    assert_ne!(
        h.render(),
        [[0.25, 0.125]; 64],
        "limiter must introduce delay"
    );
    let deadline = Instant::now() + Duration::from_secs(1);
    while h.render() != [[0.25, 0.125]; 64] {
        assert!(Instant::now() < deadline, "compensated source never played");
    }
    h.enable_confirmed_device_inserts();
    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "empty".into(),
        },
    )));
    assert_eq!(h.render(), [[0.25, 0.125]; 64]);
    let Some(Created::Track(track)) = added.created else {
        panic!("empty track not created");
    };
    let apply = |h: &mut ResidentHarness, previous: &ViewState, command: Command| {
        let moving = matches!(
            (command).as_device(),
            Some(hex_project::DeviceCommand::MoveDevice { .. })
        );
        let previous_source = h
            .audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .recording_source()
            .unwrap();
        let mut rendered = Vec::new();
        h.service.submit(Request::Edit(command)).unwrap();
        let staged = h.next();
        assert!(!staged.request_complete);
        assert_eq!(staged.state.project, previous.project);
        let deadline = Instant::now() + Duration::from_secs(1);
        let installed = loop {
            rendered.extend(h.render());
            h.pump();
            if let Ok(event) = h.service.try_event() {
                break event;
            }
            assert!(
                Instant::now() < deadline,
                "compensated edit did not complete"
            );
            std::thread::sleep(Duration::from_millis(1));
        };
        assert!(installed.device_insert_confirmation.is_none());
        let receipt = installed.device_insert_complete.unwrap();
        assert_eq!(receipt.outcome, DeviceInsertOutcome::Installed);
        let status = h.audio.as_ref().unwrap().status().unwrap();
        let active = status.recording_source().unwrap();
        assert!(status.playing.load(Acquire));
        assert_eq!(active.output_identity, previous_source.output_identity);
        assert_eq!(active.output_identity, receipt.submission.output_identity);
        assert_eq!(active.audio_revision, receipt.submission.audio_revision);
        assert_eq!(active.context, receipt.submission.context);
        assert_eq!(installed.state.revision, previous.revision + 1);
        // Include the full compensated cut and the 240-frame route fade-in.
        for _ in 0..(RESERVED_FRAMES_48K + 240).div_ceil(64) {
            rendered.extend(h.render());
        }
        assert!(
            rendered.iter().all(|frame| frame[1] == 0.125),
            "unaffected route interrupted"
        );
        if moving {
            assert!(
                rendered.iter().any(|frame| frame[0] == 0.0),
                "moved route missed the cut"
            );
            assert!(
                rendered
                    .iter()
                    .all(|frame| (0.0..=0.25).contains(&frame[0]))
            );
            assert!(
                rendered
                    .windows(2)
                    .all(|pair| (pair[1][0] - pair[0][0]).abs() <= 0.25 / 240.0 + f32::EPSILON),
                "moved route stepped across the cut"
            );
        } else {
            assert!(
                rendered.iter().all(|frame| frame[0] == 0.25),
                "sounding route interrupted"
            );
        }
        assert_eq!(h.render(), [[0.25, 0.125]; 64]);
        installed
    };
    let inserted = apply(
        &mut h,
        &added.state,
        Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: state("hex.utility"),
        }),
    );
    let Some(Created::Device(device)) = inserted.created else {
        panic!("utility not created");
    };
    let moved = apply(
        &mut h,
        &inserted.state,
        Command::from(hex_project::DeviceCommand::MoveDevice {
            device,
            track: destination,
            before: None,
        }),
    );
    assert_eq!(
        moved.state.project.track(destination).unwrap().devices()[0].id(),
        device
    );
    assert_eq!(
        moved.state.project.device(device).unwrap().state(),
        inserted.state.project.device(device).unwrap().state()
    );
    let removed = apply(
        &mut h,
        &moved.state,
        Command::from(hex_project::DeviceCommand::RemoveDevice(device)),
    );
    assert!(removed.state.project.device(device).is_none());
    let removed = apply(
        &mut h,
        &removed.state,
        Command::from(hex_project::TrackCommand::RemoveTrack(track)),
    );
    assert!(removed.state.project.track(track).is_none());

    // A shifted or restarted output moves the compensated right-only clip edge.
    let right_end = u64::from(REFERENCE_FRAMES) + RESERVED_FRAMES_48K as u64;
    let mut frame = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .position
        .load(Acquire);
    assert!(frame < right_end);
    while frame <= right_end {
        for sample in h.render() {
            let right = if frame < right_end { 0.125 } else { 0.0 };
            assert_eq!(sample, [0.25, right], "route timing at frame {frame}");
            frame += 1;
        }
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn verified_file_zero_latency_removal_uses_the_stage_fade_without_consent() {
    verified_file_native_removal(false);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn verified_file_removal_yields_to_priority_stop_during_the_local_fade() {
    verified_file_native_removal(true);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn verified_file_native_removal(stop_during_fade: bool) {
    use hex_audio::audio_diagnostics::{
        AudioDiagnosticKind, AudioDiagnosticsFlags, PublicationWaitReason,
    };
    use hex_project::{Command, Created};
    use hex_session::service::DeviceInsertOutcome;

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(8_192);
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 96_000)));
    assert!(
        imported
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .required_sources()
            .any(|(_, binding)| matches!(
                binding,
                hex_session::AudioSourceBinding::VerifiedFile(_)
            ))
    );
    let (applied, _) = h.applied(applied);
    let native = |name| {
        hex_engine::default_native_device_state(hex_engine::DeviceTypeId::from_static(name))
            .unwrap()
    };
    let reverb = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertMainDevice {
            before: None,
            state: native("hex.reverb"),
        },
    )));
    let Some(Created::Device(removed)) = reverb.created else {
        panic!("reverb was not inserted");
    };
    let (applied, _) = h.applied(applied);
    let delay = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertMainDevice {
            before: None,
            state: native("hex.delay"),
        },
    )));
    let Some(Created::Device(surviving)) = delay.created else {
        panic!("delay was not inserted");
    };
    h.applied(applied);

    let status = |h: &ResidentHarness| {
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .recording_source()
            .unwrap()
    };
    let previous = status(&h);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while h.render().iter().flatten().all(|sample| *sample == 0.0) {
        assert!(
            Instant::now() < deadline,
            "verified-file source never played"
        );
        std::thread::yield_now();
    }
    for _ in 0..24 {
        h.render();
    }
    let cursor = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .position
        .load(Acquire);
    h.audio
        .as_ref()
        .unwrap()
        .control
        .set_audio_diagnostics(AudioDiagnosticsFlags::ALL);
    h.enable_confirmed_device_inserts();
    h.service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::RemoveDevice(removed),
        )))
        .unwrap();
    let staged = h.next();
    assert!(staged.error.is_none(), "{:?}", staged.error);
    assert!(!staged.request_complete);
    assert_eq!(staged.state.project, delay.state.project);
    assert_eq!(status(&h), previous);

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut saw_fade = false;
    let result = loop {
        h.pump();
        if let Ok(event) = h.service.try_event() {
            break event;
        }
        if status(&h) != previous {
            break h.next();
        }
        let pcm = h.render();
        if saw_fade && !stop_during_fade {
            assert!(
                pcm.iter().flatten().any(|sample| *sample != 0.0),
                "fitting removal interrupted the graph output"
            );
        }
        let audio = h.audio.as_mut().unwrap();
        while let Some(event) = audio.control.take_audio_diagnostic() {
            if !saw_fade
                && event.kind
                    == (AudioDiagnosticKind::PublicationWaiting {
                        reason: PublicationWaitReason::NativeRemovalFade,
                    })
            {
                saw_fade = true;
                assert_eq!(audio.status().unwrap().recording_source(), Some(previous));
                if stop_during_fade {
                    audio.control.stop();
                }
            }
        }
        assert!(Instant::now() < deadline, "removal did not terminate");
        std::thread::yield_now();
    };
    assert!(
        result.device_insert_confirmation.is_none(),
        "fitting verified-file removal offered an interruption"
    );
    assert!(saw_fade, "the original filter must fade before retirement");
    if stop_during_fade {
        assert_eq!(result.state.project, delay.state.project);
        assert_eq!(status(&h), previous);
        assert_ne!(
            result.device_insert_complete.unwrap().outcome,
            DeviceInsertOutcome::Installed
        );
        while h
            .audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .playing
            .load(Acquire)
        {
            h.render();
            assert!(Instant::now() < deadline, "priority Stop did not settle");
        }
        return;
    }
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(
        result.device_insert_complete.unwrap().outcome,
        DeviceInsertOutcome::Installed
    );
    let installed = status(&h);
    assert_eq!(installed.output_identity, previous.output_identity);
    assert_eq!(installed.context.editor_revision, result.state.revision);
    assert_ne!(installed.audio_revision, previous.audio_revision);
    let devices = result.state.project.main_devices();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].id(), surviving);
    let audio = h.audio.as_ref().unwrap().status().unwrap();
    assert!(audio.playing.load(Acquire));
    assert!(audio.position.load(Acquire) > cursor);
    assert!(h.render().iter().flatten().any(|sample| *sample != 0.0));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum LimiterEdit {
    Insert,
    CutDevice,
    RemoveTrack { routed: bool },
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn confirmed_limiter_keeps_the_same_output(frame_limit: u64, streamed: bool, edit: LimiterEdit) {
    use hex_project::{Command, Created, DeviceChainOwner, DeviceSelectionIds};
    use hex_session::service::{DeviceClipboardAction, DeviceInsertOutcome, GraphEditOperation};

    fn status(h: &ResidentHarness) -> &hex_audio::prepared::Status {
        h.audio.as_ref().unwrap().status().unwrap()
    }

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(frame_limit);
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 96_000)));
    assert_eq!(
        imported
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .required_sources()
            .any(|(_, binding)| matches!(
                binding,
                hex_session::AudioSourceBinding::VerifiedFile(_)
            )),
        streamed
    );
    let (mut applied, _) = h.applied(applied);
    let limiter = || {
        hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Effect,
            hex_engine::DeviceTypeId::from_static("hex.limiter"),
        )
        .unwrap()
    };
    let track = if let LimiterEdit::RemoveTrack { routed } = edit {
        let added = h.run(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "limiter".into(),
            },
        )));
        applied = h.applied(applied).0;
        let Some(Created::Track(track)) = added.created else {
            panic!("limiter track was not created");
        };
        if routed {
            // A second path through a return cannot move its history to Main.
            let bus = h.run(Request::Edit(Command::from(
                hex_project::TrackCommand::AddReturnTrack {
                    name: "shared".into(),
                },
            )));
            let Some(Created::ReturnTrack(bus)) = bus.created else {
                panic!("return track");
            };
            applied = h.applied(applied).0;
            h.run(Request::Edit(Command::from(
                hex_project::TrackCommand::SetReturnSend {
                    track,
                    return_track: bus,
                    gain: 0.5,
                },
            )));
            applied = h.applied(applied).0;
        }
        Some(track)
    } else {
        None
    };
    let insert = || {
        track.map_or_else(
            || {
                Command::from(hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: limiter(),
                })
            },
            |track| {
                Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: limiter(),
                })
            },
        )
    };
    let remove = edit != LimiterEdit::Insert;
    let before = if remove {
        let installed = h.run(Request::Edit(insert()));
        applied = h.applied(applied).0;
        installed.state
    } else {
        imported.state
    };
    let predecessor = status(&h).recording_source().unwrap();
    assert_eq!(predecessor.audio_revision, applied);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while h.render() != [[0.25; 2]; 64] {
        assert!(
            (streamed || remove) && Instant::now() < deadline,
            "source never played"
        );
        std::thread::yield_now();
    }
    h.enable_confirmed_device_inserts();
    if let (LimiterEdit::RemoveTrack { routed: false }, Some(track)) = (edit, track) {
        let installed = install_running_device_edit_observing(
            &mut h,
            "remove direct limiter track",
            Request::Edit(Command::from(hex_project::TrackCommand::RemoveTracks(
                vec![track],
            ))),
            &before,
            |block| assert_eq!(*block, [[0.25; 2]; 64]),
        );
        assert!(installed.state.project.track(track).is_none());
        assert!(status(&h).playing.load(Acquire));
        assert_eq!(h.render(), [[0.25; 2]; 64]);
        return;
    }
    for proceed in [false, true] {
        let request = match edit {
            LimiterEdit::Insert => Request::Edit(insert()),
            LimiterEdit::CutDevice => Request::DeviceClipboard {
                project_generation: predecessor.context.project_generation,
                revision: before.revision,
                action: DeviceClipboardAction::Cut {
                    owner: DeviceChainOwner::Main,
                    selected: DeviceSelectionIds::new(&[before.project.main_devices()[0].id()])
                        .unwrap(),
                },
            },
            LimiterEdit::RemoveTrack { .. } => Request::Edit(Command::from(
                hex_project::TrackCommand::RemoveTrack(track.unwrap()),
            )),
        };
        h.service.submit(request).unwrap();
        let staged = h.next();
        assert!(staged.error.is_none(), "{:?}", staged.error);
        assert!(!staged.request_complete, "edit committed before consent");
        assert_eq!(staged.state.project, before.project);
        assert_eq!(h.render(), [[0.25; 2]; 64]);
        let offered = h.next();
        assert!(offered.error.is_none(), "{:?}", offered.error);
        let offer = offered.device_insert_confirmation.unwrap();
        assert_eq!(
            offer.operation(),
            match edit {
                LimiterEdit::Insert => GraphEditOperation::InsertDevice,
                LimiterEdit::CutDevice => GraphEditOperation::RemoveDevice,
                LimiterEdit::RemoveTrack { .. } => GraphEditOperation::RemoveTrack,
            }
        );
        assert_eq!(
            offer.submission().output_identity,
            predecessor.output_identity
        );
        assert_eq!(status(&h).recording_source(), Some(predecessor));
        if !proceed {
            assert!(offer.cancel());
            let terminal = h.next();
            assert_eq!(
                terminal.device_insert_complete.unwrap().outcome,
                DeviceInsertOutcome::Cancelled
            );
            assert_eq!(terminal.state.project, before.project);
            assert_eq!(terminal.state.revision, before.revision);
            assert_eq!(h.render(), [[0.25; 2]; 64]);
            if edit == LimiterEdit::CutDevice {
                h.service
                    .submit(Request::DeviceClipboard {
                        project_generation: predecessor.context.project_generation,
                        revision: before.revision,
                        action: DeviceClipboardAction::Paste {
                            owner: DeviceChainOwner::Main,
                            before: None,
                        },
                    })
                    .unwrap();
                assert!(
                    h.next()
                        .error
                        .unwrap()
                        .contains("device clipboard is empty")
                );
            }
        } else {
            let (submitted, resume) = h.probe_next_submitted_device_insert();
            assert!(offer.proceed());
            let confirmed = submitted.recv_timeout(Duration::from_secs(2)).unwrap();
            resume.send(()).unwrap();
            assert_eq!(confirmed.output_identity, predecessor.output_identity);
            assert_eq!(confirmed.context, offer.submission().context);
            assert_ne!(confirmed.audio_revision, offer.submission().audio_revision);
            let deadline = Instant::now() + Duration::from_secs(2);
            let position = loop {
                let position = status(&h).position.load(Acquire);
                let pcm = h.render();
                if pcm[0] == [0.25 * 127.0 / 128.0; 2] {
                    break position;
                }
                assert_eq!(pcm, [[0.25; 2]; 64]);
                assert!(streamed && Instant::now() < deadline, "fade never started");
                std::thread::yield_now();
            };
            assert_eq!(h.render()[63], [0.0; 2]);
            assert_eq!(status(&h).recording_source(), Some(predecessor));
            assert_eq!(status(&h).position.load(Acquire), position + 128);
            h.render();
            let terminal = h.next();
            let receipt = terminal.device_insert_complete.unwrap();
            assert_eq!(receipt.submission, confirmed);
            assert_eq!(receipt.outcome, DeviceInsertOutcome::Installed);
            assert_eq!(
                terminal.state.project.main_devices().len(),
                usize::from(!remove)
            );
            assert_eq!(terminal.state.revision, before.revision + 1);
            assert_eq!(status(&h).position.load(Acquire), position + 192);
            assert!(status(&h).playing.load(Acquire));
            if let Some(track) = track {
                assert!(terminal.state.project.track(track).is_none());
            }
            if edit == LimiterEdit::CutDevice {
                h.audio
                    .as_mut()
                    .unwrap()
                    .control
                    .command(PlaybackCommand::Stop)
                    .unwrap();
                let stop_deadline = Instant::now() + Duration::from_secs(1);
                while status(&h).paused_input_interval().is_none() {
                    assert!(
                        Instant::now() < stop_deadline,
                        "paste requires a settled Stop"
                    );
                    h.render();
                    std::thread::yield_now();
                }
                let queued = h.run(Request::DeviceClipboard {
                    project_generation: predecessor.context.project_generation,
                    revision: terminal.state.revision,
                    action: DeviceClipboardAction::Paste {
                        owner: DeviceChainOwner::Main,
                        before: None,
                    },
                });
                assert!(!queued.request_complete);
                assert_eq!(queued.state.project, terminal.state.project);
                h.applied(confirmed.audio_revision);
                let pasted = h.next();
                assert_eq!(
                    pasted.device_insert_complete.unwrap().outcome,
                    DeviceInsertOutcome::Installed
                );
                assert_eq!(pasted.state.project.main_devices()[0].state(), &limiter());
            }
        }
    }
}

#[test]
fn scene_metronome_captures_file_backed_audio_without_changing_live_playback() {
    use hex_session::service::MetronomeScene;
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(8192);
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    let path = files.wav(48_000, 96_000);
    let imported = h.run(Request::Import(path.clone()));
    assert!(
        imported
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .required_sources()
            .any(|(_, file)| matches!(file, hex_session::AudioSourceBinding::VerifiedFile(_)))
    );
    let (applied, metadata) = h.applied(initial);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while h.render().iter().flatten().all(|sample| *sample == 0.) {
        assert!(
            Instant::now() < deadline,
            "file-backed playback did not start"
        );
        std::thread::yield_now();
    }
    let status = |h: &ResidentHarness| {
        let s = h.audio.as_ref().unwrap().status().unwrap();
        (
            s.applied_revision.load(Acquire),
            s.playing.load(Acquire),
            s.position.load(Acquire),
        )
    };
    let before = status(&h);
    assert_eq!((before.0, before.1), (applied, true));
    let capture = |h: &mut ResidentHarness| {
        let (reply, rx) = std::sync::mpsc::sync_channel(1);
        let observed = h.run(Request::RenderMetronomeScene {
            project_generation: metadata.context.project_generation,
            revision: imported.state.revision,
            source: MetronomeScene::Arrangement(
                imported.state.project.arrangement_sections()[0].id(),
            ),
            cancel: Default::default(),
            reply,
        });
        assert_eq!(observed.state.revision, imported.state.revision);
        rx.try_recv().unwrap()
    };
    let scene = capture(&mut h).unwrap();
    for beat in [1, 2, 3] {
        assert!((scene.sample(beat << 32)[0] - 0.16).abs() < 0.0001);
    }
    assert_eq!(status(&h), before);
    std::fs::remove_file(path).unwrap();
    let error = capture(&mut h).unwrap_err();
    assert!(
        error.starts_with("cannot read scene audio · media file unavailable")
            && error.contains("relink"),
        "{error}"
    );
    assert_eq!(status(&h), before);
}

#[test]
fn scene_metronome_reads_a_console_only_file_and_excludes_arrangement_tracks() {
    use hex_project::ClipCommand;
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(8192);
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.constant_wav(
        "cell.wav",
        48000,
        96000,
        &[4096, 0],
    )));
    (applied, _) = h.applied(applied);
    let track = &imported.state.project.tracks()[0];
    let clip = &track.clips()[0];
    let added = h.run(Request::Edit(
        ClipCommand::AddScene {
            name: "beat".into(),
        }
        .into(),
    ));
    (applied, _) = h.applied(applied);
    let scene = added.state.project.scenes().last().unwrap().id();
    h.run(Request::Edit(
        ClipCommand::CreateSessionAudioClip {
            track: track.id(),
            scene,
            name: "hit".into(),
            asset: clip.asset(),
            source_start: 48000,
            source_end: 72000,
        }
        .into(),
    ));
    (applied, _) = h.applied(applied);
    h.run(Request::Edit(ClipCommand::RemoveClip(clip.id()).into()));
    (applied, _) = h.applied(applied);
    let before = h.run(Request::ImportToNewTrack {
        path: files.constant_wav("arrangement.wav", 48000, 96000, &[0, 4096]),
        before_track: None,
        start: 0,
    });
    let (_, metadata) = h.applied(applied);
    let (reply, result) = std::sync::mpsc::sync_channel(1);
    let after = h.run(Request::RenderMetronomeScene {
        project_generation: metadata.context.project_generation,
        revision: before.state.revision,
        source: hex_session::service::MetronomeScene::Console(scene),
        cancel: Default::default(),
        reply,
    });
    let captured = result.try_recv().unwrap().unwrap();
    assert_eq!(captured.print().frames()[12000], [0.125, 0.]);
    assert_eq!(before.state.revision, after.state.revision);
    assert_eq!(before.state.project, after.state.project);
}

#[test]
fn scene_metronome_prints_the_applied_graph_and_mixes_only_on_output() {
    use hex_engine::playback::{MetronomeSettings, MetronomeSound};
    use hex_session::service::MetronomeScene;
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::new();
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48000, 8192)));
    let (applied, metadata) = h.applied(initial);
    let (reply, rx) = std::sync::mpsc::sync_channel(1);
    let observed = h.run(Request::RenderMetronomeScene {
        project_generation: metadata.context.project_generation,
        revision: imported.state.revision,
        source: MetronomeScene::Arrangement(imported.state.project.arrangement_sections()[0].id()),
        cancel: Default::default(),
        reply,
    });
    let scene = rx.try_recv().unwrap().unwrap();
    assert_eq!(observed.state.revision, imported.state.revision);
    let audio = h.audio.as_mut().unwrap();
    audio.control.set_metronome_loop(scene).unwrap();
    audio
        .status()
        .unwrap()
        .set_metronome_settings(MetronomeSettings::new(MetronomeSound::Custom, 50));
    audio
        .control
        .action_with_ticket(hex_engine::PlaybackAction::SetMetronome(true))
        .unwrap();
    assert_eq!(h.render(), [[0.; 2]; 64]);
    let status = h.audio.as_ref().unwrap().status().unwrap();
    assert_eq!(status.applied_revision.load(Acquire), applied);
    assert!(!status.playing.load(Acquire));
    assert_eq!(status.position.load(Acquire), 0);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    for _ in 0..8 {
        h.render();
    }
    let block = h.render();
    assert!((block[0][0] - 0.33).abs() < 0.0001, "{:?}", block[0]);
}

#[test]
fn arrangement_range_preview_renders_without_replacing_the_applied_graph() {
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::new();
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48000, 8192)));
    let (applied, metadata) = h.applied(initial);
    let (reply, rx) = std::sync::mpsc::sync_channel(1);
    let observed = h.run(Request::PreviewArrangementRange {
        project_generation: metadata.context.project_generation,
        revision: imported.state.revision,
        start: 1024,
        end: 4096,
        cancel: Default::default(),
        reply,
    });
    let audio = rx.try_recv().unwrap().unwrap();
    assert_eq!(audio.frames().len(), 3072);
    assert!((audio.frames()[512][0] - 0.25).abs() < 0.0001);
    assert_eq!(observed.state.revision, imported.state.revision);
    h.render();
    assert_eq!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire),
        applied
    );
}

#[test]
fn held_variation_retargets_and_restores_the_original_mix() {
    use hex_project::{Command, TrackCommand};
    use hex_session::service::{ArrangementVariationAudition, ClipVariation, ResidentSourceOrigin};
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(524_288);
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.constant_wav(
        "vary.wav",
        48000,
        96000,
        &[8192],
    )));
    assert!(imported.error.is_none());
    let (applied, _) = h.applied(applied);
    // Keep the pitch filter inside constant source material. Its taps read
    // silence before frame zero, where a flat gain reference is invalid.
    let original = h.run(Request::Edit(Command::from(TrackCommand::SetLoopRegion {
        start: 8192,
        end: 16_384,
        enabled: true,
    })));
    let (applied, metadata) = h.applied(applied);
    let candidate = |millidb| ArrangementVariationAudition {
        context: metadata.context,
        clip: original.state.project.tracks()[0].clips()[0].id(),
        edit: ClipVariation::Audio {
            cents: -100,
            millidb,
        },
    };
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::PlayFrom(8192))
        .unwrap();
    assert_loop_pcm(&h, 0.25);
    let mut last = applied;
    for db in [-6000, -12000] {
        assert!(h.service.audition_variation(Some(candidate(db))));
        let (preview, report) = h.applied(last);
        last = preview;
        assert_eq!(
            report.source_origin,
            ResidentSourceOrigin::ClipVariationPreview
        );
        // Observe the seam on every run, independent of publication timing.
        let level = 0.25 * 10_f32.powf(db as f32 / 20000.);
        // The second edit only changes gain on the same pitched source.
        if db == -6000 {
            assert_loop_replacement(&h, 0.0, level);
        }
        for _ in 0..8192 / 64 {
            assert_loop_pcm(&h, level);
        }
    }
    let query = h.run(Request::QueryDeviceAutomationCloseSafety { request_id: 1 });
    assert_eq!(query.state.project, original.state.project);
    assert_eq!(query.state.revision, original.state.revision);
    h.service.audition_variation(None);
    let (restored, _) = h.applied(last);
    assert_loop_replacement(&h, 0.0, 0.25);
    assert!(!h.service.holds_variation(&candidate(-12000)));
    assert!(
        !h.service
            .audition_variation(Some(ArrangementVariationAudition {
                edit: ClipVariation::Midi(Vec::new().into()),
                ..candidate(0)
            }))
    );
    let final_choice = candidate(-3000);
    assert!(h.service.audition_variation(Some(final_choice.clone())));
    let (preview, _) = h.applied(restored);
    assert_loop_replacement(&h, 0.0, 0.25 * 10_f32.powf(-0.15));
    assert!(h.service.holds_variation(&final_choice));
    h.service.finish_variation_audition();
    let changed = h.run(Request::Edit(final_choice.command()));
    assert!(changed.error.is_none(), "{:?}", changed.error);
    h.service.audition_variation(None);
    let (committed, _) = h.applied(preview);
    assert_loop_pcm(&h, 0.25 * 10_f32.powf(-0.15));
    assert_eq!(h.run(Request::Undo).state.project, original.state.project);
    h.applied(committed);
    assert_loop_replacement(&h, 0.0, 0.25);
}
