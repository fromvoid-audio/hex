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
    let sine_state = hex_project::test_instrument_state().unwrap();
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

fn clock(frame: u64) -> SessionPerformanceClock {
    SessionPerformanceClock {
        output_identity: 1,
        transport_epoch: 1,
        performance_frame: frame,
        content_frame: frame,
        loop_region: None,
    }
}

fn start(clock: SessionPerformanceClock, tracks: &[TrackId]) -> SessionPerformanceStart {
    SessionPerformanceStart {
        clock,
        performance_beat: BeatTime::from_ratio(clock.performance_frame, 4_000).unwrap(),
        routes: tracks
            .iter()
            .map(|track| (*track, AppliedSessionRouteTarget::Arrangement))
            .collect(),
    }
}

fn delivered(transition: AppliedSessionRouteTransition) -> DeliveredRouteTransition {
    DeliveredRouteTransition {
        output_identity: 1,
        transport_epoch: 1,
        transition,
    }
}

fn collect(capture: &mut SessionPerformanceCapture, live: &mut SessionPlayback) {
    let mut events = Vec::new();
    let overflowed = live.drain_applied_route_transitions(|event| events.push(delivered(event)));
    capture.record(&events, overflowed);
}

#[test]
fn a_performance_keeps_its_sources_and_sound_in_one_undo_step() {
    let (_dir, mut session, initial_rev, midi_track, audio_track, sess_asset, scene_1, _, _) =
        setup_two_track_session();
    let before_commit = session.project().snapshot();
    let mut live = SessionPlayback::new(Arc::clone(&initial_rev)).unwrap();
    let mut capture = SessionPerformanceCapture::new(
        session.project(),
        start(clock(0), &[midi_track, audio_track]),
    );

    // Beat 0 plays the Arrangement, beat 1 launches both clips, beat 2 stops
    // the audio track and beat 3 returns both tracks to the Arrangement.
    live.apply(SessionPlaybackCommand::Play).unwrap();
    let mut live_pcm = vec![[0.0; 2]; 16_000];
    live.render(&mut live_pcm[0..500]).unwrap();
    live.apply(SessionPlaybackCommand::LaunchScene {
        scene: scene_1,
        quantization: LaunchQuantization::Quarter,
    })
    .unwrap();
    live.render(&mut live_pcm[500..4500]).unwrap();
    collect(&mut capture, &mut live);
    assert!(capture.observe(clock(4_500)));
    live.apply(SessionPlaybackCommand::StopTrack {
        track: audio_track,
        quantization: LaunchQuantization::Quarter,
    })
    .unwrap();
    live.render(&mut live_pcm[4500..8500]).unwrap();
    collect(&mut capture, &mut live);
    live.apply(SessionPlaybackCommand::BackToArrangement {
        quantization: LaunchQuantization::Quarter,
    })
    .unwrap();
    live.render(&mut live_pcm[8500..16_000]).unwrap();
    collect(&mut capture, &mut live);
    assert!(capture.observe(clock(16_000)));

    let take = capture.resolve(session.project()).unwrap();
    assert_eq!(take.range(), Some((4_000, 12_000)));
    assert_eq!(take.replaced_clips, 2);
    let cells = session.project().session_cells().to_vec();
    session.editor.execute(take.command()).unwrap();
    assert_eq!(session.project().session_cells(), cells);
    let prepared = Arc::new(
        crate::prepare_with_waveforms(
            session.project(),
            &session.media_bank(),
            session.sine_table(),
            Some(initial_rev.session().as_ref()),
            &session.audio_transforms,
            &session.audio_clip_waveforms,
        )
        .unwrap(),
    );
    let midi = session.project().track(midi_track).unwrap().midi_clips();
    let riff = midi.iter().find(|clip| clip.name() == "riff").unwrap();
    assert_eq!(riff.start(), BeatTime::ONE);
    assert_eq!(riff.length(), BeatTime::from_quarters(2).unwrap());
    assert!(riff.looping(), "a looping clip stays one looping clip");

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

fn silence(track: TrackId, performance_frame: u64, content_frame: u64) -> DeliveredRouteTransition {
    delivered(AppliedSessionRouteTransition {
        track,
        scene: None,
        previous: AppliedSessionRouteTarget::Arrangement,
        target: AppliedSessionRouteTarget::Silence,
        performance_frame,
        content_frame,
        loop_pass: 0,
        beat: BeatTime::from_ratio(performance_frame, 4_000).unwrap(),
    })
}

#[test]
fn a_seek_ends_the_take_and_a_lost_launch_refuses_it() {
    let (_dir, session, _, midi_track, audio_track, _, _, _, _) = setup_two_track_session();
    let new = || {
        SessionPerformanceCapture::new(
            session.project(),
            start(clock(1_000), &[midi_track, audio_track]),
        )
    };

    let mut capture = new();
    capture.record(&[silence(audio_track, 4_000, 4_000)], false);
    assert!(capture.observe(clock(6_000)));
    // Later transitions belong to another place on the timeline.
    capture.record(&[silence(midi_track, 7_000, 500)], false);
    assert!(!capture.observe(clock(9_000)));
    let take = capture.resolve(session.project()).unwrap();
    assert_eq!(take.range(), Some((4_000, 6_000)));

    for ended in [
        SessionPerformanceClock {
            transport_epoch: 2,
            ..clock(7_000)
        },
        SessionPerformanceClock {
            output_identity: 2,
            ..clock(7_000)
        },
        SessionPerformanceClock {
            loop_region: Some((0, 8_000)),
            ..clock(7_000)
        },
        SessionPerformanceClock {
            content_frame: 100,
            ..clock(7_000)
        },
    ] {
        assert!(!new().observe(ended));
    }

    // A launch confirmed just before the start sets what plays at the start.
    let mut capture = new();
    capture.record(&[silence(audio_track, 900, 900)], false);
    assert!(capture.observe(clock(2_000)));
    let take = capture.resolve(session.project()).unwrap();
    assert_eq!(take.range(), Some((1_000, 2_000)));

    let mut capture = new();
    capture.record(&[], true);
    assert_eq!(
        capture.resolve(session.project()).unwrap_err(),
        SessionPerformanceError::Overflow
    );
}

#[test]
fn a_changed_tempo_or_a_removed_clip_refuses_the_take() {
    let (_dir, mut session, _, midi_track, _, _, scene, clip, _) = setup_two_track_session();
    let mut capture =
        SessionPerformanceCapture::new(session.project(), start(clock(0), &[midi_track]));
    let mut launch = silence(midi_track, 4_000, 4_000);
    launch.transition.target = AppliedSessionRouteTarget::SessionMidi {
        clip,
        origin: SessionMidiOrigin::launch(BeatTime::ONE),
    };
    capture.record(&[launch], false);
    assert!(capture.observe(clock(8_000)));

    // Ordinary edits while recording do not lose the take.
    let rename = hex_project::TrackCommand::RenameTrack {
        track: midi_track,
        name: "renamed".into(),
    };
    session.editor.execute(Command::from(rename)).unwrap();
    assert!(!capture.resolve(session.project()).unwrap().is_empty());

    let tempo = hex_project::TrackCommand::SetProjectTempo {
        tempo: hex_project::Tempo::new(90_000_000).unwrap(),
    };
    session.editor.execute(Command::from(tempo)).unwrap();
    assert_eq!(
        capture.resolve(session.project()).unwrap_err(),
        SessionPerformanceError::TempoChanged
    );
    assert!(session.undo());

    let take = capture.resolve(session.project()).unwrap();
    let clear = hex_project::ClipCommand::ClearSessionCell {
        track: midi_track,
        scene,
    };
    session.editor.execute(Command::from(clear)).unwrap();
    assert_eq!(
        capture.resolve(session.project()).unwrap_err(),
        SessionPerformanceError::ClipRemoved
    );
    // A take resolved before the removal is refused as a whole.
    let before = session.project().clone();
    assert!(session.editor.execute(take.command()).is_err());
    assert_eq!(session.project(), &before);
}

#[test]
fn a_jam_starting_on_a_later_pass_retains_the_running_audio_phase() {
    let (_dir, mut session, _, _, track, asset, _, _, clip) = setup_two_track_session();
    session
        .editor
        .execute(Command::from(
            hex_project::ClipCommand::SetSessionAudioClipLoop {
                clip,
                loop_range: Some(
                    hex_project::SessionAudioLoop::new(0, 4000)
                        .unwrap()
                        .with_period(BeatTime::ONE)
                        .unwrap(),
                ),
            },
        ))
        .unwrap();
    // The Arrangement has wrapped three times. The recorded one-beat cell
    // should be half way through a pass and should wrap again at frame 2000.
    let cursor = |offset| SessionPerformanceClock {
        content_frame: offset,
        loop_region: Some((0, 6000)),
        ..clock(18_000 + offset)
    };
    let mut begin = start(cursor(0), &[track]);
    begin.routes[0].1 = AppliedSessionRouteTarget::SessionAudio {
        clip,
        launch_frame: 0,
    };
    let mut capture = SessionPerformanceCapture::new(session.project(), begin);
    assert!(capture.observe(cursor(3000)));
    let take = capture.resolve(session.project()).unwrap();
    session.editor.execute(take.command()).unwrap();
    let clips = session.project().track(track).unwrap().clips();
    let placed = clips.iter().find(|c| c.asset() == asset).unwrap();
    let remainder = clips.iter().find(|c| c.asset() != asset).unwrap();
    assert_eq!((remainder.start(), remainder.duration()), (3000, 13_000));
    let view =
        hex_project::AudioViewProjection::new(placed, session.project().tempo_map()).unwrap();
    assert_eq!(view.occurrence(1).unwrap().destination_start, 2000);
    assert_eq!(view.outer_frame_bounds(), (0, 3000));
}

#[test]
fn a_later_loop_pass_replaces_only_what_it_played() {
    let (_dir, session, _, midi_track, _, _, _, clip, _) = setup_two_track_session();
    let looped = |performance_frame, content_frame| SessionPerformanceClock {
        content_frame,
        loop_region: Some((0, 16_000)),
        ..clock(performance_frame)
    };
    // The clip plays from beat 1 through the first pass and into the second,
    // which stops it from beat 1 to beat 2 and then plays the Arrangement.
    let mut capture =
        SessionPerformanceCapture::new(session.project(), start(looped(0, 0), &[midi_track]));
    let mut launch = silence(midi_track, 4_000, 4_000);
    launch.transition.target = AppliedSessionRouteTarget::SessionMidi {
        clip,
        origin: SessionMidiOrigin::launch(BeatTime::ONE),
    };
    let mut back = silence(midi_track, 24_000, 8_000);
    back.transition.target = AppliedSessionRouteTarget::Arrangement;
    capture.record(&[launch, silence(midi_track, 20_000, 4_000), back], false);
    assert!(capture.observe(looped(28_000, 12_000)));

    let mut project = hex_project::Editor::new(session.project().clone(), 4).unwrap();
    let take = capture.resolve(project.project()).unwrap();
    project.execute(take.command()).unwrap();
    let clips: Vec<_> = project
        .project()
        .track(midi_track)
        .unwrap()
        .midi_clips()
        .iter()
        .filter(|clip| clip.name() == "riff")
        .map(|clip| (clip.start(), clip.length()))
        .collect();
    let beat = |value| BeatTime::from_quarters(value).unwrap();
    // Pass two kept beat 0, cleared beat 1, and removed beat 2. Beat 3 is from pass one.
    assert_eq!(clips, [(beat(0), beat(1)), (beat(3), beat(1))]);
}

#[test]
fn an_audio_clip_that_follows_on_is_recorded_where_it_started() {
    use hex_project::ClipFollowTarget;
    for target in [
        ClipFollowTarget::Next,
        ClipFollowTarget::Pool { repeat: false },
    ] {
        record_a_follow(target);
    }
}

fn record_a_follow(target: hex_project::ClipFollowTarget) {
    let (dir, mut session, initial_rev, _, audio_track, _, _, _, first) = setup_two_track_session();
    let import = |session: &mut Session, name: &str| {
        let add = hex_project::ClipCommand::AddScene { name: name.into() };
        let Created::Scene(scene) = session.editor.execute(Command::from(add)).unwrap() else {
            panic!("scene")
        };
        let source = dir.prepared_wav(name, 6_000, 6_554);
        let previous = Some(initial_rev.as_ref());
        let imported =
            session.import_session_audio_clip_revision(source, audio_track, scene, previous);
        let (Created::SessionClip(clip), revision) = imported.unwrap() else {
            panic!("clip")
        };
        (clip, revision)
    };
    let (second, _) = import(&mut session, "next.wav");
    // With two clips in the pool, the other one always comes next.
    let pooled = matches!(target, hex_project::ClipFollowTarget::Pool { .. });
    for clip in [Some(first), pooled.then_some(second)]
        .into_iter()
        .flatten()
    {
        let follow = hex_project::ClipCommand::SetClipFollowAction {
            clip,
            action: Some(hex_project::ClipFollowAction::new(1, target).unwrap()),
        };
        session.editor.execute(Command::from(follow)).unwrap();
    }
    // A clip that never plays. Importing it prepares the rules above.
    let (_, revision) = import(&mut session, "unused.wav");

    let mut live = SessionPlayback::new(revision).unwrap();
    let mut capture =
        SessionPerformanceCapture::new(session.project(), start(clock(0), &[audio_track]));
    live.apply(SessionPlaybackCommand::Play).unwrap();
    live.render(&mut [[0.0; 2]; 500]).unwrap();
    live.apply(SessionPlaybackCommand::LaunchClip {
        clip: first,
        quantization: LaunchQuantization::Quarter,
    })
    .unwrap();
    live.render(&mut vec![[0.0; 2]; 11_500]).unwrap();
    collect(&mut capture, &mut live);
    assert!(capture.observe(clock(12_000)));

    let take = capture.resolve(session.project()).unwrap();
    session.editor.execute(take.command()).unwrap();
    let mut placed: Vec<_> = session
        .project()
        .track(audio_track)
        .unwrap()
        .clips()
        .iter()
        .map(|clip| (clip.start(), clip.duration()))
        .collect();
    placed.sort_unstable();
    // The arrangement clip around the take, and one pass of the first clip.
    assert_eq!(
        placed,
        [(0, 4_000), (4_000, 4_000), (8_000, 4_000), (12_000, 4_000)]
    );
}

mod control_moves {
    use super::*;
    use crate::capture_automation::{
        CaptureAutomationBuffer, CaptureAutomationEvent, CaptureAutomationTarget,
        CapturedAutomationPhrase, MAX_PERFORMANCE_AUTOMATION_EVENTS, build_capture_automation,
    };
    use crate::capture_midi::CaptureTransportClock;
    use hex_project::{GainInterpolation, MixerLaneTarget, Project, TrackCommand};

    /// Nanoseconds of one frame at the test rate.
    const FRAME_NS: u64 = 1_000_000_000 / RATE as u64;

    fn event(
        target: CaptureAutomationTarget,
        at: u64,
        content: u64,
        value: f32,
    ) -> CaptureAutomationEvent {
        CaptureAutomationEvent {
            generation: 1,
            target,
            timestamp_ns: at * FRAME_NS,
            transport: CaptureTransportClock {
                playing: true,
                arrangement_frame: content,
                sample_rate: RATE,
            },
            value,
            discrete: false,
        }
    }

    fn moves(
        capture: &SessionPerformanceCapture,
        history: &CaptureAutomationBuffer,
        end: u64,
        project: &Project,
    ) -> Result<Option<CapturedAutomationPhrase>, &'static str> {
        capture.moves(history, 1, 0..=end * FRAME_NS, project, project)
    }

    fn gain_at(project: &Project, track: TrackId, frame: u64) -> f32 {
        let beat = project.tempo_map().frame_to_beat(frame).unwrap();
        let points = project.track(track).unwrap().gain_envelope();
        let next = points.partition_point(|point| point.beat <= beat);
        let left = &points[next.saturating_sub(1)];
        match points.get(next) {
            Some(right) if next > 0 && left.outgoing == GainInterpolation::Linear => {
                let t = (beat.raw() - left.beat.raw()) as f64
                    / (right.beat.raw() - left.beat.raw()) as f64;
                (f64::from(left.gain) + f64::from(right.gain - left.gain) * t) as f32
            }
            _ => left.gain,
        }
    }

    #[test]
    fn launches_and_moves_are_one_undo_step_and_keep_the_heard_values() {
        let (_dir, mut session, _, track, other, _, _, clip, _) = setup_two_track_session();
        let before = session.project().clone();
        let mut capture = SessionPerformanceCapture::new(&before, start(clock(0), &[track, other]));
        let mut launch = silence(track, 4_000, 4_000);
        launch.transition.target = AppliedSessionRouteTarget::SessionMidi {
            clip,
            origin: SessionMidiOrigin::launch(BeatTime::ONE),
        };
        capture.record(&[launch], false);
        assert!(capture.observe(clock(16_000)));

        let gain = CaptureAutomationTarget::TrackGain { track };
        let balance = CaptureAutomationTarget::TrackMixer {
            track: other,
            target: MixerLaneTarget::Balance,
        };
        let mut history = CaptureAutomationBuffer::new();
        history.push(event(gain, 5_000, 5_000, 0.5));
        history.push(event(gain, 5_400, 5_400, 0.25));
        // Held for more than a beat, then a jump.
        history.push(event(gain, 12_000, 12_000, 0.75));
        history.push(event(balance, 8_000, 8_000, -0.5));
        // After the end of the recording.
        history.push(event(gain, 17_000, 17_000, 1.5));

        let phrase = moves(&capture, &history, 16_000, &before).unwrap().unwrap();
        let plan = build_capture_automation(&before, &phrase, 0).unwrap();
        assert_eq!(plan.lane_count, 2);
        let take = capture.resolve(&before).unwrap();
        let command = take.command_with(plan.commands);
        session.editor.execute(command).unwrap();

        let after = session.project().clone();
        assert!(after.track(track).unwrap().midi_clips().len() > 1);
        for (frame, value) in [
            (0, 1.0),
            (4_990, 1.0),
            (5_000, 0.5),
            (5_200, 0.375),
            (5_400, 0.25),
            (11_990, 0.25),
            (12_000, 0.75),
            (15_990, 0.75),
        ] {
            let heard = gain_at(&after, track, frame);
            assert!((heard - value).abs() < 0.01, "frame {frame}: {heard}");
        }
        let points = after.track(other).unwrap().balance_lane().points();
        assert_eq!(points.first().unwrap().value, 0.0);
        assert_eq!(points.last().unwrap().value, -0.5);
        assert!(session.undo());
        // Undo keeps the identities it handed out.
        assert_eq!(session.project().tracks(), before.tracks());
        assert!(session.redo());
        assert_eq!(session.project(), &after);
    }

    #[test]
    fn a_value_held_over_loop_passes_covers_the_loop() {
        let (_dir, session, _, track, _, _, _, _, _) = setup_two_track_session();
        let project = session.project();
        let looped = |performance_frame, content_frame| SessionPerformanceClock {
            performance_frame,
            content_frame,
            loop_region: Some((0, 8_000)),
            ..clock(0)
        };
        let gain = CaptureAutomationTarget::TrackGain { track };
        // One move in the first pass, heard until the end of the third.
        let mut capture = SessionPerformanceCapture::new(project, start(looped(0, 0), &[track]));
        assert!(capture.observe(looped(23_000, 7_000)));
        let mut history = CaptureAutomationBuffer::new();
        history.push(event(gain, 4_000, 4_000, 0.5));
        let written = |phrase: &CapturedAutomationPhrase| {
            let mut editor = hex_project::Editor::new(project.clone(), 8).unwrap();
            for command in build_capture_automation(project, phrase, 0)
                .unwrap()
                .commands
            {
                editor.execute(command).unwrap();
            }
            editor.project().clone()
        };
        let phrase = moves(&capture, &history, 23_000, project).unwrap().unwrap();
        let copy = written(&phrase);
        for frame in [0, 3_000, 4_000, 7_900] {
            assert_eq!(gain_at(&copy, track, frame), 0.5, "frame {frame}");
        }
        // A move in the second pass leaves the end of the first as it was heard.
        let mut capture = SessionPerformanceCapture::new(project, start(looped(0, 0), &[track]));
        assert!(capture.observe(looped(13_000, 5_000)));
        let mut history = CaptureAutomationBuffer::new();
        history.push(event(gain, 11_000, 3_000, 0.5));
        let phrase = moves(&capture, &history, 13_000, project).unwrap().unwrap();
        let copy = written(&phrase);
        for (frame, value) in [
            (0, 1.0),
            (2_990, 1.0),
            (3_000, 0.5),
            (4_990, 0.5),
            (7_900, 1.0),
        ] {
            let heard = gain_at(&copy, track, frame);
            assert!((heard - value).abs() < 0.01, "frame {frame}: {heard}");
        }
    }

    #[test]
    fn lost_moves_and_removed_controls_refuse_every_move() {
        let (_dir, mut session, _, track, other, _, _, _, _) = setup_two_track_session();
        let before = session.project().clone();
        let mut capture = SessionPerformanceCapture::new(&before, start(clock(0), &[track]));
        assert!(capture.observe(clock(80_000)));
        let gain = |track| CaptureAutomationTarget::TrackGain { track };
        let mut history = CaptureAutomationBuffer::new();
        history.set_performance(true);
        let fill = u64::try_from(MAX_PERFORMANCE_AUTOMATION_EVENTS).unwrap();
        for at in 1..=fill {
            history.push(event(gain(track), at, at, (at % 100) as f32 / 100.0));
        }
        let phrase = moves(&capture, &history, 80_000, &before).unwrap().unwrap();
        let begun = std::time::Instant::now();
        build_capture_automation(&before, &phrase, 0).unwrap();
        eprintln!("planned a full history in {:?}", begun.elapsed());
        history.push(event(gain(track), fill + 1, fill + 1, 0.5));
        assert_eq!(
            moves(&capture, &history, 80_000, &before),
            Err("too many control moves to record")
        );

        let mut history = CaptureAutomationBuffer::new();
        history.push(event(gain(track), 100, 100, 0.5));
        history.push(event(gain(other), 200, 200, 0.5));
        let remove = TrackCommand::RemoveTrack(other);
        session.editor.execute(Command::from(remove)).unwrap();
        assert_eq!(
            moves(&capture, &history, 80_000, session.project()),
            Err("a moved control was removed")
        );
        assert_eq!(
            moves(&capture, &CaptureAutomationBuffer::new(), 80_000, &before),
            Ok(None)
        );
    }
}

fn performance_scene(
    count: usize,
) -> (
    hex_project::Editor,
    hex_project::SceneId,
    Vec<TrackId>,
    Vec<ClipId>,
) {
    use hex_project::{ClipCommand, Editor, Project, TrackCommand};
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 4).unwrap();
    let Created::Scene(scene) = editor
        .execute(
            ClipCommand::AddScene {
                name: "band".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("scene")
    };
    let mut tracks = Vec::new();
    let mut clips = Vec::new();
    for i in 0..count {
        let Created::Track(track) = editor
            .execute(
                TrackCommand::AddTrack {
                    name: format!("lane {i}"),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("track")
        };
        let Created::SessionClip(clip) = editor
            .execute(
                ClipCommand::CreateSessionMidiClip {
                    track,
                    scene,
                    name: "phrase".into(),
                    source_length: BeatTime::ONE,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("clip")
        };
        tracks.push(track);
        clips.push(clip);
    }
    (editor, scene, tracks, clips)
}

#[test]
fn a_full_take_can_be_placed_in_track_subsets_after_capacity_refusal() {
    let (mut editor, scene, tracks, clips) = performance_scene(64);
    let mut capture = SessionPerformanceCapture::new(editor.project(), start(clock(0), &tracks));
    let mut owners = [AppliedSessionRouteTarget::Arrangement; 64];
    let length = 32 * 4_000;
    for step in 1..=256 {
        let at = step * length;
        for (i, &track) in tracks.iter().enumerate() {
            let mut item = silence(track, at, at);
            item.transition.scene = Some(scene);
            item.transition.target = AppliedSessionRouteTarget::SessionMidi {
                clip: clips[i],
                origin: SessionMidiOrigin::launch(item.transition.beat),
            };
            item.transition.previous = std::mem::replace(&mut owners[i], item.transition.target);
            capture.record(&[item], false);
        }
        assert!(capture.observe(clock(at + length)));
    }
    let before = editor.project().clone();
    assert_eq!(before.remaining_clip_slots(), hex_project::MAX_CLIPS - 64);
    let full = capture.resolve(editor.project()).unwrap();
    assert_eq!(
        editor.execute(full.command()).unwrap_err().0,
        "clip limit reached"
    );
    assert_eq!(editor.project(), &before);
    for half in tracks.chunks_exact(32) {
        let mut part = capture.clone();
        part.retain_tracks(|id| half.contains(&id));
        let take = part.resolve(editor.project()).unwrap();
        editor.execute(take.command()).unwrap();
        for &id in &tracks {
            assert_eq!(
                editor.project().track(id).unwrap().midi_clips().len(),
                if half.contains(&id) { 256 } else { 0 }
            );
        }
        assert!(editor.undo());
    }
}

#[test]
fn a_long_set_keeps_every_applied_change_and_one_undo() {
    use hex_project::{ClipCommand, ConsoleElapsed};
    let (mut editor, scene, tracks, clips) = performance_scene(16);
    let mut before = editor.project().snapshot();
    let mut capture = SessionPerformanceCapture::new(editor.project(), start(clock(0), &tracks));
    let mut previous = [AppliedSessionRouteTarget::Arrangement; 16];
    let mut batch = Vec::new();
    for step in 1..=257_u64 {
        let at = 4_000 * step;
        for (i, &track) in tracks.iter().enumerate() {
            let mut item = silence(track, at, at);
            item.transition.scene = Some(scene);
            if step % 2 == 1 {
                item.transition.target = AppliedSessionRouteTarget::SessionMidi {
                    clip: clips[i],
                    origin: SessionMidiOrigin::new(item.transition.beat, BeatTime::ZERO),
                };
            }
            item.transition.previous = std::mem::replace(&mut previous[i], item.transition.target);
            batch.push(item);
        }
        // Catch up after a control stall spanning multiple scene gestures.
        if step % 23 == 0 || step == 257 {
            capture.record(&batch, false);
            batch.clear();
            assert!(capture.observe(clock(at + 4_000)));
        }
    }
    let command = capture.resolve(editor.project()).unwrap().command();
    let Some(ClipCommand::PlaceConsolePerformance(takes)) = command.as_clip() else {
        panic!("jam edit")
    };
    assert_eq!(takes.len(), 257 * 16);
    for (i, row) in takes.chunks_exact(257).enumerate() {
        for (j, take) in row.iter().enumerate() {
            let at = (j as u64 + 1) * 4_000;
            assert_eq!(
                (take.track, take.start, take.end),
                (tracks[i], at, at + 4_000)
            );
            assert_eq!(
                take.clip.map(|c| (c.id, c.elapsed)),
                (j % 2 == 0).then_some((clips[i], ConsoleElapsed::Midi(BeatTime::ZERO)))
            );
        }
    }
    editor.execute(command).unwrap();
    for &track in &tracks {
        assert_eq!(
            editor.project().track(track).unwrap().midi_clips().len(),
            129
        );
    }
    let committed = editor.project().snapshot();
    assert!(committed.next_id > before.next_id);
    // Undo must not reissue the identities of removed clips.
    before.next_id = committed.next_id;
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), committed);
}

#[test]
fn after_a_delivery_gap_the_clock_never_extends_the_last_known_route() {
    use hex_project::{Editor, Project, TrackCommand};
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 4).unwrap();
    let Created::Track(track) = editor
        .execute(
            TrackCommand::AddTrack {
                name: "print".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("track")
    };
    let mut capture = SessionPerformanceCapture::new(editor.project(), start(clock(0), &[track]));
    assert!(capture.observe(clock(3_800)));
    // A render can finish between the clock read and the delivery drain.
    capture.record(&[silence(track, 4000, 4000)], false);
    assert!(
        capture.observe(clock(3_900)),
        "a newer transition incorrectly ended the jam"
    );
    assert_eq!(capture.confirmed_end(), 4_000);

    assert!(capture.observe(clock(8_000)));
    capture.record(&[silence(track, 16_000, 16_000)], true);
    assert!(
        !capture.observe(clock(20_000)),
        "unobserved launches advanced the take"
    );
    assert_eq!(capture.first_unconfirmed_frame(), Some(8_000));
    let recovered = capture.resolve_confirmed(editor.project()).unwrap();
    assert_eq!(recovered.range(), Some((4_000, 8_000)));
    capture.record(&[silence(track, 21_000, 21_000)], false);
    assert_eq!(capture.first_unconfirmed_frame(), Some(8_000));
    assert_eq!(
        capture.resolve(editor.project()).unwrap_err(),
        SessionPerformanceError::Overflow
    );
}

#[test]
fn a_track_added_after_recording_starts_owns_only_its_confirmed_range() {
    use hex_project::{ClipCommand, Editor, Project, TrackCommand};
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 16).unwrap();
    let Created::Scene(scene) = editor
        .execute(
            ClipCommand::AddScene {
                name: "Band".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("expected a new project item")
    };
    let Created::Track(track) = editor
        .execute(
            TrackCommand::AddTrack {
                name: "Existing".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("expected a new project item")
    };
    let mut capture =
        SessionPerformanceCapture::new(editor.project(), start(clock(2_000), &[track]));
    assert!(capture.observe(clock(4_000)));
    let Created::Track(extra) = editor
        .execute(
            TrackCommand::AddTrack {
                name: "New synth".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("expected a new project item")
    };
    let earlier = silence(extra, 1_000, 1_000);
    let unrelated = DeliveredRouteTransition {
        transport_epoch: 2,
        ..silence(extra, 4_000, 4_000)
    };
    capture.record(&[earlier, unrelated], false);
    assert!(capture.resolve(editor.project()).unwrap().is_empty());
    for id in [track, extra] {
        let Created::SessionClip(clip) = editor
            .execute(
                ClipCommand::CreateSessionMidiClip {
                    track: id,
                    scene,
                    name: "Phrase".into(),
                    source_length: BeatTime::ONE,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("expected a new project item")
        };
        let mut item = silence(id, 8_000, 8_000);
        if id == extra {
            item.transition.previous = AppliedSessionRouteTarget::Silence;
        }
        item.transition.scene = Some(scene);
        item.transition.target = AppliedSessionRouteTarget::SessionMidi {
            clip,
            origin: SessionMidiOrigin::new(item.transition.beat, BeatTime::ZERO),
        };
        capture.record(&[item], false);
    }
    assert!(capture.observe(clock(16_000)));
    assert_eq!(capture.first_unconfirmed_frame(), None);
    editor
        .execute(TrackCommand::RemoveTrack(extra).into())
        .unwrap();
    assert_eq!(
        capture.resolve(editor.project()).unwrap_err(),
        SessionPerformanceError::TrackRemoved
    );
    assert!(editor.undo());
    let take = capture.resolve(editor.project()).unwrap();
    assert_eq!(take.range(), Some((8_000, 16_000)));
    let command = take.command();
    editor.execute(command).unwrap();
    let counts = [track, extra].map(|id| editor.project().track(id).unwrap().midi_clips().len());
    assert_eq!(counts, [1, 1]);
    let added = editor.project().track(extra).unwrap();
    assert_eq!(
        added.midi_clips()[0].start(),
        BeatTime::from_quarters(2).unwrap()
    );
}
