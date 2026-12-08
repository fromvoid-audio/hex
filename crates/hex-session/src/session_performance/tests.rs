use super::*;
use crate::{PreparedImport, Session};
use hex_engine::{
    AppliedSessionRouteTarget, AppliedSessionRouteTransition, LaunchQuantization, PreparedRevision,
    SessionMidiOrigin, SessionPlayback, SessionPlaybackCommand,
};
use hex_project::{AssetId, BeatTime, ClipId, Command, Created, TrackId};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const RATE: u32 = 8_000;

struct TempWavDir(PathBuf);

impl TempWavDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("hex-session-perf-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn prepared_wav(&self, name: &str, frames: u32, sample: i16) -> PreparedImport {
        let path = self.0.join(name);
        let data_bytes = frames * 4;
        let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&2u16.to_le_bytes()); // stereo
        bytes.extend_from_slice(&RATE.to_le_bytes());
        bytes.extend_from_slice(&(RATE * 4).to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_bytes.to_le_bytes());
        for _ in 0..frames {
            bytes.extend_from_slice(&sample.to_le_bytes());
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(&path, bytes).unwrap();
        let decoded = hex_media::decode_wav_file(
            &path,
            hex_media::Limits {
                max_file_bytes: 8 * 1024 * 1024,
                max_frames: 1_000_000,
            },
        )
        .unwrap();
        PreparedImport::new(decoded).unwrap()
    }
}

impl Drop for TempWavDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn setup_two_track_session() -> (
    TempWavDir,
    Session,
    Arc<PreparedRevision>,
    TrackId,
    TrackId,
    AssetId,
    hex_project::SceneId,
    ClipId,
    ClipId,
) {
    let dir = TempWavDir::new();
    let mut session = Session::new(RATE, 32, 8_000_000).unwrap();
    let sine_state = hex_project::default_instrument_state().unwrap();
    let Created::Track(midi_track) = session
        .editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "lead".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: sine_state,
            },
        ))
        .unwrap()
    else {
        panic!("midi track")
    };
    let Created::Track(audio_track) = session
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "drums".into(),
        }))
        .unwrap()
    else {
        panic!("audio track")
    };

    // Pre-existing Arrangement MIDI clip on Track 1 spanning beats 0..4 (note at beat 3..4).
    let Created::Clip(arr_midi) = session
        .editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: midi_track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap()
    else {
        panic!("arr midi")
    };
    session
        .editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: arr_midi,
            start: BeatTime::from_quarters(3).unwrap(),
            duration: BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();

    // Import resident audio into Track 2 Arrangement at frames 0..16000 (~0.1)
    // and create a distinct Session audio clip (~0.4, 4000 frames) on Scene 1.
    let arr_prepared = dir.prepared_wav("arr.wav", 16_000, 3_277);
    let (Created::Imported { .. }, rev_after_arr) = session
        .import_prepared_audio_clip_revision(arr_prepared, audio_track, 0, None)
        .unwrap()
    else {
        panic!("arr import")
    };

    let Created::Scene(scene_1) = session
        .editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "main".into(),
        }))
        .unwrap()
    else {
        panic!("scene 1")
    };
    let Created::SessionClip(sess_midi) = session
        .editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionMidiClip {
                track: midi_track,
                scene: scene_1,
                name: "riff".into(),
                source_length: BeatTime::ONE,
            },
        ))
        .unwrap()
    else {
        panic!("sess midi")
    };
    session
        .editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: sess_midi,
            start: BeatTime::ZERO,
            duration: BeatTime::from_raw(1 << 31),
            pitch: 72,
            channel: 0,
            velocity: 110,
        }))
        .unwrap();

    let sess_prepared = dir.prepared_wav("sess.wav", 4_000, 13_107);
    let (Created::SessionClip(sess_audio), initial_rev) = session
        .import_session_audio_clip_revision(
            sess_prepared,
            audio_track,
            scene_1,
            Some(rev_after_arr.as_ref()),
        )
        .unwrap()
    else {
        panic!("sess audio import")
    };
    let sess_asset = session
        .project()
        .session_audio_clip(sess_audio)
        .unwrap()
        .asset();

    (
        dir,
        session,
        initial_rev,
        midi_track,
        audio_track,
        sess_asset,
        scene_1,
        sess_midi,
        sess_audio,
    )
}

#[test]
fn two_track_session_performance_commits_with_original_sources_one_undo_save_reopen_and_matching_pcm()
 {
    let (
        _dir,
        mut session,
        initial_rev,
        midi_track,
        audio_track,
        sess_asset,
        scene_1,
        _sess_midi,
        _sess_audio,
    ) = setup_two_track_session();
    let before_commit = session.project().snapshot();

    // Prepare live SessionPlayback from the Session's actual canonical project & media.
    let mut live = SessionPlayback::new(Arc::clone(&initial_rev)).unwrap();
    let binding = SessionPerformanceBinding::capture(
        &session,
        SessionPerformanceEnvelope {
            output_identity: 1,
            audio_revision: 10,
            control_generation: 1,
            transport_epoch: 1,
        },
        &[midi_track, audio_track],
        0,
        &[
            (midi_track, AppliedSessionRouteTarget::Arrangement),
            (audio_track, AppliedSessionRouteTarget::Arrangement),
        ],
    )
    .unwrap();
    let mut capture = SessionPerformanceCapture::new(binding);

    let wrap = |events: Vec<AppliedSessionRouteTransition>| -> Vec<DeliveredRouteTransition> {
        events
            .into_iter()
            .map(|transition| DeliveredRouteTransition {
                output_identity: 1,
                audio_revision: 10,
                control_generation: 1,
                transport_epoch: 1,
                transition,
            })
            .collect()
    };

    // Run a real 4-beat (16_000-frame) performance:
    // - Beat 0..1 (0..4000): both tracks play Arrangement (0.1 on audio track, silent on midi track)
    // - Beat 1 (frame 4000): quantized LaunchScene(scene_1) starts Session MIDI on track 1 and Session Audio (0.4) on track 2
    // - Beat 2 (frame 8000): quantized StopTrack(audio_track) silences track 2 (cutting over pre-existing Arrangement 0.1!)
    // - Beat 3 (frame 12000): quantized BackToArrangement returns track 1 to Arrangement (note at beat 3..4)
    live.apply(SessionPlaybackCommand::Play).unwrap();
    let mut live_pcm = vec![[0.0; 2]; 16_000];
    live.render(&mut live_pcm[0..500]).unwrap();
    live.apply(SessionPlaybackCommand::LaunchScene {
        scene: scene_1,
        quantization: LaunchQuantization::Quarter,
    })
    .unwrap();
    live.render(&mut live_pcm[500..4500]).unwrap();
    let mut drained = Vec::new();
    let ov = live.drain_applied_route_transitions(|e| drained.push(e));
    capture.record_batch(&wrap(drained), ov).unwrap();

    live.apply(SessionPlaybackCommand::StopTrack {
        track: audio_track,
        quantization: LaunchQuantization::Quarter,
    })
    .unwrap();
    live.render(&mut live_pcm[4500..8500]).unwrap();
    let mut drained = Vec::new();
    let ov = live.drain_applied_route_transitions(|e| drained.push(e));
    capture.record_batch(&wrap(drained), ov).unwrap();

    live.apply(SessionPlaybackCommand::BackToArrangement {
        quantization: LaunchQuantization::Quarter,
    })
    .unwrap();
    live.render(&mut live_pcm[8500..16_000]).unwrap();
    let mut drained = Vec::new();
    let ov = live.drain_applied_route_transitions(|e| drained.push(e));
    capture.record_batch(&wrap(drained), ov).unwrap();

    capture.finish(16_000).unwrap();

    let committed = session
        .commit_session_performance(capture, Some(initial_rev.as_ref()))
        .unwrap();
    assert!(committed.commands_applied >= 3);
    let prepared = committed.prepared.expect("prepared revision");

    // Verify Track 2 preserved original Session AssetId (no duplicate assets created!)
    assert_eq!(session.project().assets().count(), 2);
    let track_2 = session.project().track(audio_track).unwrap();
    let session_placed = track_2
        .clips()
        .iter()
        .find(|c| c.start() == 4_000)
        .expect("session audio clip placed at 4000");
    assert_eq!(session_placed.asset(), sess_asset);
    assert_eq!(session_placed.duration(), 4_000);
    // Track 2 frames 8000..12000 were silenced by StopTrack (no clip covering 8000..12000).
    assert!(
        !track_2
            .clips()
            .iter()
            .any(|c| c.start() < 12_000 && c.start() + c.duration() > 8_000)
    );
    // Track 2 frames 12000..16000 restored Arrangement (0.1) via BackToArrangement.
    assert!(
        track_2
            .clips()
            .iter()
            .any(|c| c.start() <= 12_000 && c.start() + c.duration() >= 16_000)
    );

    // Render committed Arrangement-only playback and verify audible PCM!
    let mut arr_playback = SessionPlayback::new(prepared).unwrap();
    arr_playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut arr_pcm = vec![[0.0; 2]; 16_000];
    arr_playback.render(&mut arr_pcm).unwrap();

    // Beat 0 (0..4000): audio 0.1
    assert!((arr_pcm[100][0] - 0.1).abs() < 1e-4);
    // Beat 1 (4000..8000): session MIDI (pitch 72) + session audio (0.4)
    assert!(arr_pcm[4_500][0].abs() > 0.3);
    // Beat 2 (8000..12000): session MIDI still playing on beat 2..3 (looped!), audio stopped -> no 0.1 or 0.4 DC offset at quiet tail
    assert!((arr_pcm[11_500][0]).abs() < 1e-4);
    // Beat 3 (12000..16000): BackToArrangement -> pre-existing Arrangement MIDI + Arrangement audio 0.1
    assert!(arr_pcm[12_500][0].abs() > 0.05);

    // Strict save/reopen round trip via hex-storage!
    let encoded = hex_storage::encode(session.project()).unwrap();
    let reopened = hex_storage::decode(&encoded).unwrap();
    assert_eq!(&reopened, session.project());

    // Single Undo restores exact pre-commit project (preserving global next_id high-water mark);
    // single Redo restores committed state!
    let committed_snapshot = session.project().snapshot();
    assert!(session.undo());
    let mut expected_before = before_commit;
    expected_before.next_id = committed_snapshot.next_id;
    assert_eq!(session.project().snapshot(), expected_before);
    assert!(session.redo());
    assert_eq!(session.project().snapshot(), committed_snapshot);
}

#[test]
fn stale_project_overflow_cancel_and_discontinuity_refuse_without_mutating() {
    let (
        _dir,
        mut session,
        _initial_rev,
        midi_track,
        audio_track,
        _asset,
        scene_1,
        sess_midi,
        _sess_audio,
    ) = setup_two_track_session();
    let snapshot_before = session.project().clone();
    let binding = SessionPerformanceBinding::capture(
        &session,
        SessionPerformanceEnvelope {
            output_identity: 7,
            audio_revision: 2,
            control_generation: 1,
            transport_epoch: 1,
        },
        &[midi_track, audio_track],
        0,
        &[],
    )
    .unwrap();

    // 1. Stale observation refused.
    let mut stale_obs = SessionPerformanceCapture::new(binding.clone());
    let bad_obs = DeliveredRouteTransition {
        output_identity: 999,
        audio_revision: 2,
        control_generation: 1,
        transport_epoch: 1,
        transition: AppliedSessionRouteTransition {
            track: midi_track,
            scene: Some(scene_1),
            previous: AppliedSessionRouteTarget::Arrangement,
            target: AppliedSessionRouteTarget::SessionMidi {
                clip: sess_midi,
                origin: SessionMidiOrigin::launch(BeatTime::ZERO),
            },
            performance_frame: 0,
            content_frame: 0,
            loop_pass: 0,
            beat: BeatTime::ZERO,
        },
    };
    assert_eq!(
        stale_obs.record_batch(&[bad_obs], false),
        Err(SessionPerformanceError::StaleObservation)
    );

    // 2. Overflowed capture refuses commit with zero mutation.
    let mut overflowed = SessionPerformanceCapture::new(binding.clone());
    assert_eq!(
        overflowed.record_batch(&[], true),
        Err(SessionPerformanceError::Overflow)
    );
    assert!(
        session
            .commit_session_performance(overflowed, None)
            .is_err()
    );
    assert_eq!(session.project(), &snapshot_before);

    // 3. Cancelled capture refuses commit with zero mutation.
    let mut cancelled = SessionPerformanceCapture::new(binding.clone());
    cancelled.cancel();
    assert!(session.commit_session_performance(cancelled, None).is_err());
    assert_eq!(session.project(), &snapshot_before);

    // 4. Seek discontinuity in linear mode refused.
    let mut seek_jump = SessionPerformanceCapture::new(binding.clone());
    let ev1 = DeliveredRouteTransition {
        output_identity: 7,
        audio_revision: 2,
        control_generation: 1,
        transport_epoch: 1,
        transition: AppliedSessionRouteTransition {
            track: midi_track,
            scene: None,
            previous: AppliedSessionRouteTarget::Arrangement,
            target: AppliedSessionRouteTarget::Silence,
            performance_frame: 100,
            content_frame: 100,
            loop_pass: 0,
            beat: BeatTime::ZERO,
        },
    };
    let ev2 = DeliveredRouteTransition {
        transition: AppliedSessionRouteTransition {
            performance_frame: 200,
            content_frame: 50, // backward seek!
            ..ev1.transition
        },
        ..ev1
    };
    seek_jump.record_batch(&[ev1], false).unwrap();
    assert_eq!(
        seek_jump.record_batch(&[ev2], false),
        Err(SessionPerformanceError::TimingDiscontinuity)
    );
    // Discontinuity taint is sticky: subsequent finish() and commit refuse without mutation.
    assert_eq!(
        seek_jump.finish(400),
        Err(SessionPerformanceError::TimingDiscontinuity)
    );
    assert!(session.commit_session_performance(seek_jump, None).is_err());
    assert_eq!(session.project(), &snapshot_before);

    // 4b. Pre-first-event seek jump in linear mode (content_frame != performance_frame) is refused & tainted.
    let mut pre_event_seek = SessionPerformanceCapture::new(binding.clone());
    let jumped_first = DeliveredRouteTransition {
        transition: AppliedSessionRouteTransition {
            performance_frame: 100,
            content_frame: 500,
            ..ev1.transition
        },
        ..ev1
    };
    assert_eq!(
        pre_event_seek.record_batch(&[jumped_first], false),
        Err(SessionPerformanceError::TimingDiscontinuity)
    );
    assert_eq!(
        pre_event_seek.finish(400),
        Err(SessionPerformanceError::TimingDiscontinuity)
    );

    // 4c. Stale observation taint is sticky across finish() and commit.
    let mut stale = SessionPerformanceCapture::new(binding.clone());
    let bad_obs = DeliveredRouteTransition {
        transport_epoch: 99,
        ..ev1
    };
    assert_eq!(
        stale.record_batch(&[ev1, bad_obs], false),
        Err(SessionPerformanceError::StaleObservation)
    );
    assert_eq!(
        stale.finish(400),
        Err(SessionPerformanceError::StaleObservation)
    );
    assert!(session.commit_session_performance(stale, None).is_err());
    assert_eq!(session.project(), &snapshot_before);

    // 5. Same-block events at equal performance frame succeed, but stale project refuses commit!
    let mut same_block = SessionPerformanceCapture::new(binding);
    let sb1 = DeliveredRouteTransition {
        transition: AppliedSessionRouteTransition {
            performance_frame: 4000,
            content_frame: 4000,
            beat: BeatTime::ONE,
            target: AppliedSessionRouteTarget::Silence,
            ..ev1.transition
        },
        ..ev1
    };
    let sb2 = DeliveredRouteTransition {
        transition: AppliedSessionRouteTransition {
            performance_frame: 4000,
            content_frame: 4000,
            beat: BeatTime::ONE,
            previous: AppliedSessionRouteTarget::Silence,
            target: AppliedSessionRouteTarget::SessionMidi {
                clip: sess_midi,
                origin: SessionMidiOrigin::launch(BeatTime::ONE),
            },
            ..ev1.transition
        },
        ..ev1
    };
    same_block.record_batch(&[sb1, sb2], false).unwrap();
    same_block.finish(8000).unwrap();

    // Mutate the canonical project after capture -> history_revision changed -> commit refuses!
    session
        .editor
        .execute(Command::from(hex_project::TrackCommand::RenameTrack {
            track: midi_track,
            name: "renamed".into(),
        }))
        .unwrap();
    let after_rename = session.project().clone();
    assert!(
        session
            .commit_session_performance(same_block, None)
            .is_err()
    );
    assert_eq!(session.project(), &after_rename);
}
