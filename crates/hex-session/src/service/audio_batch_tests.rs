use super::*;
use crate::import_batch_decode::{AudioBatchCancel, AudioBatchPhase};
use crate::test_wait::HANG_BOUND;
use std::{fs, sync::atomic::AtomicU64};
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Files(PathBuf);
impl Files {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "hex-Batch-Service-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn wav(&self, name: &str, rate: u32, samples: &[i16]) -> PathBuf {
        let n = (samples.len() * 2) as u32;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + n).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&n.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let p = self.0.join(name);
        fs::write(&p, bytes).unwrap();
        p
    }
    fn recorded_wav(&self, name: &str, frames: &[[f32; 2]]) -> PathBuf {
        let n = (frames.len() * 8) as u32;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + n).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&3_u16.to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&48_000_u32.to_le_bytes());
        bytes.extend_from_slice(&(48_000_u32 * 8).to_le_bytes());
        bytes.extend_from_slice(&8_u16.to_le_bytes());
        bytes.extend_from_slice(&32_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&n.to_le_bytes());
        for frame in frames {
            for sample in frame {
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
        }
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn event(service: &Service) -> Event {
    // Blocks on the event channel; the old 5 s yield-spin both raced and burnt CPU.
    match service.events.recv_timeout(HANG_BOUND) {
        Ok(e) => e,
        Err(error) => panic!("worker result absent after {HANG_BOUND:?}: {error:?}"),
    }
}
fn service() -> (Service, Event) {
    let s = Service::new(48_000, 16, 8_000_000).unwrap();
    let e = event(&s);
    (s, e)
}
fn context(state: &ViewState) -> AudioBatchContext {
    AudioBatchContext {
        project_generation: 0,
        revision: state.revision,
        active_gesture: false,
    }
}
fn submit(
    s: &Service,
    paths: Vec<PathBuf>,
    destination: AudioBatchDestination,
    state: &ViewState,
) -> Arc<AudioBatchControl> {
    let (request, control) = Request::audio_batch(paths, destination, context(state)).unwrap();
    s.submit(request).unwrap();
    control
}
fn new_tracks() -> AudioBatchDestination {
    AudioBatchDestination::NewTracks {
        before_track: None,
        start: 0,
    }
}

#[test]
fn recorded_take_uses_captured_project_and_survives_undo_redo_and_reopen() {
    use hex_engine::playback::PlaybackCommand;
    let files = Files::new();
    let first = files.recorded_wav("first.wav", &[[0.125, 0.25]; 8]);
    let take = files.recorded_wav("take.wav", &[[0.5, 0.25]; 8]);
    let first_bytes = fs::read(&first).unwrap();
    let take_bytes = fs::read(&take).unwrap();
    let (s, _) = service();
    s.submit(Request::Edit(Command::from(
        hex_project::TrackCommand::InsertTrack {
            name: "record".into(),
            before_track: None,
        },
    )))
    .unwrap();
    let added = event(&s);
    let track = added.state.project.tracks()[0].id();
    let (request, _) =
        Request::recorded_audio_take(first.clone(), track, 16, 0, context(&added.state)).unwrap();
    s.submit(request).unwrap();
    let before = event(&s);
    assert!(before.error.is_none(), "{:?}", before.error);
    let snapshot = before.state.project.snapshot();

    let mut stale = context(&before.state);
    stale.revision += 1;
    for (path, source) in [
        (take.clone(), stale),
        (files.0.join("missing.wav"), context(&before.state)),
    ] {
        let (request, control) = Request::recorded_audio_take(path, track, 16, 0, source).unwrap();
        s.submit(request).unwrap();
        let refused = event(&s);
        assert!(refused.error.is_some());
        assert_eq!(control.progress().phase, AudioBatchPhase::Failed);
        assert_eq!(refused.state.project.snapshot(), snapshot);
        assert_eq!(refused.state.revision, before.state.revision);
        assert!(take.exists());
    }
    let (request, control) =
        Request::recorded_audio_take(take.clone(), track, 16, 0, context(&before.state)).unwrap();
    s.submit(request).unwrap();
    let mut committed = event(&s);
    assert!(committed.error.is_none(), "{:?}", committed.error);
    assert_eq!(control.progress().phase, AudioBatchPhase::Completed);
    let clips = committed.state.project.track(track).unwrap().clips();
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0].start(), 16);
    let prior_asset = before.state.project.track(track).unwrap().clips()[0].asset();
    assert_ne!(clips[0].asset(), prior_asset);
    let after = committed.state.project.snapshot();
    let mut playback = committed.playback.take().unwrap();
    playback.apply(PlaybackCommand::Seek(16));
    playback.apply(PlaybackCommand::Play);
    let mut out = [[0.0; 2]; 8];
    playback.render(&mut out).unwrap();
    assert!(out.iter().any(|frame| frame[0] > 0.0 && frame[1] > 0.0));
    s.submit(Request::Undo).unwrap();
    let mut restored = event(&s).state.project.snapshot();
    // IDs are monotonic across undo to prevent reuse; musical state is restored.
    assert!(restored.next_id >= snapshot.next_id);
    restored.next_id = snapshot.next_id;
    assert_eq!(restored, snapshot);
    s.submit(Request::Redo).unwrap();
    assert_eq!(event(&s).state.project.snapshot(), after);

    let document = files.0.join("recorded-take.hex");
    s.submit(Request::SaveNew(document.clone())).unwrap();
    let saved = event(&s);
    assert!(
        saved.save_complete && saved.error.is_none(),
        "{:?}",
        saved.error
    );
    drop(s);

    let (reopened_service, _) = service();
    reopened_service.submit(Request::Open(document)).unwrap();
    let mut reopened = event(&reopened_service);
    assert!(
        reopened.open_complete && reopened.error.is_none(),
        "{:?}",
        reopened.error
    );
    // Explicit save prunes the superseded reference while retaining both files.
    assert!(reopened.state.project.asset(prior_asset).is_none());
    assert_eq!(
        *reopened.state.project,
        (*committed.state.project).clone().without_unused_assets()
    );
    let mut playback = reopened.playback.take().unwrap();
    playback.apply(PlaybackCommand::Seek(16));
    playback.apply(PlaybackCommand::Play);
    let mut reopened_pcm = [[0.0; 2]; 8];
    playback.render(&mut reopened_pcm).unwrap();
    assert_eq!(reopened_pcm, out);
    assert_eq!(fs::read(first).unwrap(), first_bytes);
    assert_eq!(fs::read(take).unwrap(), take_bytes);
}

#[test]
fn a_console_take_fills_its_cell_and_repeats_through_undo_and_reopen() {
    for period in [None, Some(hex_project::BeatTime::from_ratio(1, 5).unwrap())] {
        let files = Files::new();
        let take = files.recorded_wav("take.wav", &[[0.5, 0.25]; 4_800]);
        let (s, _) = service();
        s.submit(Request::Edit(Command::from(
            hex_project::TrackCommand::InsertTrack {
                name: "record".into(),
                before_track: None,
            },
        )))
        .unwrap();
        assert!(event(&s).error.is_none());
        s.submit(Request::Edit(Command::from(
            hex_project::ClipCommand::AddScene {
                name: "scene".into(),
            },
        )))
        .unwrap();
        let before = event(&s);
        let track = before.state.project.tracks()[0].id();
        let scene = before.state.project.scenes()[0].id();
        let ctx = context(&before.state);
        assert!(
            Request::recorded_console_take_with_period(
                take.clone(),
                track,
                scene,
                ctx,
                Some(hex_project::BeatTime::ZERO)
            )
            .is_err()
        );
        let (request, _) = if period.is_some() {
            Request::recorded_console_take_with_period(take, track, scene, ctx, period)
        } else {
            Request::recorded_console_take(take, track, scene, ctx)
        }
        .unwrap();
        s.submit(request).unwrap();
        let placed = event(&s);
        assert!(placed.error.is_none(), "{:?}", placed.error);
        let check = |project: &hex_project::Project| {
            assert!(project.track(track).unwrap().clips().is_empty());
            assert_eq!(project.session_cells().len(), 1);
            let Some(hex_project::SessionCellContent::Audio(clip)) =
                project.session_cell(track, scene)
            else {
                panic!("the take is not in its cell")
            };
            assert_eq!((clip.source_start(), clip.source_end()), (0, 4_800));
            let cycle = clip.loop_range().expect("a recorded clip repeats");
            assert_eq!((cycle.start(), cycle.end()), (0, 4_800));
            assert_eq!(cycle.period(), period);
        };
        check(&placed.state.project);
        let encoded = hex_storage::encode(&placed.state.project).unwrap();
        check(&hex_storage::decode(&encoded).unwrap());
        s.submit(Request::Undo).unwrap();
        assert!(event(&s).state.project.session_cells().is_empty());
        s.submit(Request::Redo).unwrap();
        check(&event(&s).state.project);
    }
}

#[test]
fn recorded_loop_overwrites_only_the_last_pass_and_reopens_with_earlier_audio() {
    use hex_engine::playback::PlaybackCommand;
    let files = Files::new();
    // Leave a tail above the Arrangement's minimum remnant length.
    let neighbor = files.recorded_wav("neighbor.wav", &[[0.125, 0.25]; 2052]);
    let take = files.recorded_wav(
        "passes.wav",
        &[[[-0.5, -0.25]; 16].as_slice(), &[[0.5, 0.25]; 4]].concat(),
    );
    let (s, initial) = service();
    submit(
        &s,
        vec![neighbor],
        AudioBatchDestination::NewTracks {
            before_track: None,
            start: 16,
        },
        &initial.state,
    );
    let initial = event(&s);
    let track = initial.state.project.tracks()[0].id();
    let (request, _) =
        Request::recorded_audio_take(take.clone(), track, 16, 20, context(&initial.state)).unwrap();
    s.submit(request).unwrap();
    let refused = event(&s);
    assert!(refused.error.is_some());
    assert_eq!(refused.state.project, initial.state.project);
    let (request, _) =
        Request::recorded_audio_take(take, track, 16, 16, context(&initial.state)).unwrap();
    s.submit(request).unwrap();
    let mut placed = event(&s);
    assert!(placed.error.is_none(), "{:?}", placed.error);
    let clips = placed.state.project.track(track).unwrap().clips();
    assert_eq!(clips.len(), 2);
    let printed = clips.iter().find(|c| c.start() == 16).unwrap();
    let tail = clips.iter().find(|c| c.start() == 20).unwrap();
    assert_eq!((printed.duration(), printed.source_offset()), (4, 16));
    assert_eq!((tail.duration(), tail.source_offset()), (2048, 4));
    let mut playback = placed.playback.take().unwrap();
    playback.apply(PlaybackCommand::Seek(16));
    playback.apply(PlaybackCommand::Play);
    let mut out = [[0.; 2]; 8];
    playback.render(&mut out).unwrap();
    assert!(out[..4].iter().any(|frame| frame[0] > 0.));
    s.submit(Request::Undo).unwrap();
    assert_eq!(
        event(&s).state.project.track(track).unwrap().clips().len(),
        1
    );
    s.submit(Request::Redo).unwrap();
    assert_eq!(event(&s).state.project, placed.state.project);
    let encoded = hex_storage::encode(&placed.state.project).unwrap();
    let reopened = hex_storage::decode(&encoded).unwrap();
    let printed = reopened
        .track(track)
        .unwrap()
        .clips()
        .iter()
        .find(|c| c.id() == printed.id())
        .unwrap();
    assert_eq!(printed.source_offset(), 16);
    let restored = printed
        .preview_edge_trim(hex_project::TrimEdge::Left, 0, 20)
        .unwrap();
    assert_eq!(
        (
            restored.start(),
            restored.source_offset(),
            restored.duration()
        ),
        (0, 0, 20)
    );
}

#[test]
fn worker_batch_publishes_one_revision_playable_ordered_pcm_and_one_undo() {
    let files = Files::new();
    let first = files.wav("Z.WAV", 48_000, &[8192; 8]);
    let second = files.wav("a.wav", 24_000, &[-4096; 4]);
    let (s, initial) = service();
    let control = submit(
        &s,
        vec![first.clone(), second.clone()],
        new_tracks(),
        &initial.state,
    );
    let mut imported = event(&s);
    assert!(imported.request_complete);
    assert!(Arc::ptr_eq(
        imported.audio_batch_complete.as_ref().unwrap(),
        &control
    ));
    assert!(imported.error.is_none());
    assert_eq!(imported.state.revision, 1);
    assert!(imported.state.unsaved);
    assert_eq!(imported.state.waveforms.len(), 2);
    assert_eq!(imported.state.project.tracks().len(), 2);
    let paths: Vec<_> = imported
        .state
        .project
        .tracks()
        .iter()
        .map(|t| {
            imported
                .state
                .project
                .assets()
                .find(|a| a.id() == t.clips()[0].asset())
                .unwrap()
                .path()
                .to_path_buf()
        })
        .collect();
    assert_eq!(paths, vec![first.clone(), second.clone()]);
    let mut playback = imported.playback.take().unwrap();
    playback.apply(hex_engine::playback::PlaybackCommand::Play);
    let mut out = [[0.0; 2]; 8];
    playback.render(&mut out).unwrap();
    assert!(out.iter().all(|f| f[0].is_finite() && f[0] > 0.0));
    assert_eq!(control.progress().phase, AudioBatchPhase::Completed);
    assert_eq!(control.request_cancel(), AudioBatchCancel::TooLate);
    assert!(s.try_event().is_err());
    fs::remove_file(first).unwrap();
    fs::remove_file(second).unwrap();
    s.submit(Request::Undo).unwrap();
    let undone = event(&s);
    assert!(undone.state.project.tracks().is_empty());
    assert_eq!(
        undone.history_feedback.as_deref(),
        Some("undo · import audio")
    );
    assert!(!undone.state.can_undo);
    s.submit(Request::Undo).unwrap();
    let empty = event(&s);
    assert!(empty.history_feedback.is_none());
    assert!(undone.state.can_redo);
    s.submit(Request::Redo).unwrap();
    let redone = event(&s);
    assert_eq!(
        redone.history_feedback.as_deref(),
        Some("redo · import audio")
    );
    assert_eq!(redone.state.project, imported.state.project);
    assert_eq!(redone.state.waveforms.len(), 2);
}

#[test]
fn worker_bad_middle_or_end_never_publishes_partial_media_dirty_or_playback() {
    let files = Files::new();
    let good = files.wav("good.wav", 48_000, &[1; 8]);
    let bad = files.0.join("Kick.WAV");
    fs::write(&bad, b"not a wav").unwrap();
    for index in [1, 2] {
        let (s, initial) = service();
        let mut paths = vec![good.clone(); 3];
        paths[index] = bad.clone();
        let control = submit(&s, paths, new_tracks(), &initial.state);
        let refused = event(&s);
        assert!(
            refused
                .error
                .as_ref()
                .unwrap()
                .contains(&format!("file {}", index + 1))
        );
        let failure = refused.audio_batch_failure.as_ref().unwrap();
        assert_eq!(failure.member, index + 1);
        assert_eq!(failure.path.as_os_str(), bad.as_os_str());
        assert_eq!(fs::read(&failure.path).unwrap(), b"not a wav");
        assert!(
            refused
                .error
                .as_ref()
                .unwrap()
                .contains(bad.to_str().unwrap())
        );
        assert_eq!(refused.state.project, initial.state.project);
        assert_eq!(refused.state.revision, 0);
        assert!(!refused.state.unsaved);
        assert!(!refused.state.can_undo);
        assert!(!refused.state.can_redo);
        assert!(refused.state.waveforms.is_empty());
        assert!(refused.playback.is_none());
        assert_eq!(control.progress().phase, AudioBatchPhase::Failed);
        assert_eq!(control.progress().completed_members, index);
    }
}

#[test]
fn exhausted_pcm_reports_the_exact_next_file_without_publishing_the_batch() {
    let files = Files::new();
    let first = files.wav("first.wav", 48_000, &[1; 8]);
    let second = files.wav("Next.WAV", 48_000, &[2; 4]);
    let service = Service::new(48_000, 16, 8).unwrap();
    let initial = event(&service);
    let control = submit(
        &service,
        vec![first, second.clone()],
        new_tracks(),
        &initial.state,
    );
    let refused = event(&service);
    let failure = refused
        .audio_batch_failure
        .as_ref()
        .expect("failed file receipt");
    assert_eq!(failure.member, 2);
    assert_eq!(failure.path, second);
    assert!(failure.explanation.contains("resident audio frame limit"));
    assert_eq!(refused.state.project, initial.state.project);
    assert!(!refused.state.can_undo);
    assert!(!refused.state.unsaved);
    assert!(refused.state.waveforms.is_empty());
    assert_eq!(control.progress().completed_members, 1);
    assert_eq!(control.progress().phase, AudioBatchPhase::Failed);
}

#[test]
fn queued_cancel_and_stale_context_refuse_before_import_and_complete_correlated() {
    let files = Files::new();
    let good = files.wav("good.wav", 48_000, &[1; 8]);
    let (s, initial) = service();
    let (request, control) =
        Request::audio_batch(vec![good.clone()], new_tracks(), context(&initial.state)).unwrap();
    assert_eq!(control.request_cancel(), AudioBatchCancel::Requested);
    s.submit(request).unwrap();
    let canceled = event(&s);
    assert!(canceled.error.as_ref().unwrap().contains("canceled"));
    assert_eq!(control.progress().phase, AudioBatchPhase::Canceled);
    assert!(canceled.audio_batch_complete.is_some());
    assert_eq!(canceled.state.revision, 0);
    assert!(canceled.state.waveforms.is_empty());
    let (request, control) =
        Request::audio_batch(vec![good], new_tracks(), context(&initial.state)).unwrap();
    s.submit(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "changed".into(),
        },
    )))
    .unwrap();
    s.submit(request).unwrap();
    let changed = event(&s);
    let refused = event(&s);
    assert_eq!(refused.state.project, changed.state.project);
    assert_eq!(refused.state.revision, changed.state.revision);
    assert!(refused.error.as_ref().unwrap().contains("changed"));
    assert!(refused.playback.is_none());
    assert_eq!(control.progress().phase, AudioBatchPhase::Failed);
}

#[test]
fn worker_gesture_refusal_keeps_active_gesture_and_current_project() {
    let files = Files::new();
    let good = files.wav("good.wav", 48_000, &[1; 8]);
    let (s, _) = service();
    s.submit(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "target".into(),
        },
    )))
    .unwrap();
    let added = event(&s);
    let track = added.state.project.tracks()[0].id();
    s.submit(Request::AddNativeDevice {
        track,
        class: hex_engine::NativeDeviceClass::Effect,
        type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
            "hex.utility",
        )),
        before: None,
    })
    .unwrap();
    let added = event(&s);
    let device = added.state.project.tracks()[0].devices()[0].id();
    s.submit(Request::device_gesture(GestureRequest::Begin {
        key: crate::device_gesture::GestureKey {
            generation: 0,
            token: 77,
        },
        target: crate::device_gesture::GestureTarget::DeviceParameter {
            device,
            parameter: hex_lattice_contract::ParameterId::new(1).unwrap(),
        },
    }))
    .unwrap();
    let active = event(&s);
    assert!(active.active_device_gesture.is_some());
    let control = submit(&s, vec![good], new_tracks(), &active.state);
    let refused = event(&s);
    assert!(refused.error.is_some());
    assert_eq!(refused.state.project, active.state.project);
    assert_eq!(refused.state.revision, active.state.revision);
    assert!(refused.active_device_gesture.is_some());
    assert_eq!(control.progress().phase, AudioBatchPhase::Failed);
}

#[test]
fn additive_batch_preserves_target_identity_and_cancels_the_old_keyboard_lease_on_publication() {
    let files = Files::new();
    let audio = files.wav("audio.wav", 48_000, &[1; 8]);
    let (s, _) = service();
    s.submit(Request::Edit(Command::from(
        hex_project::TrackCommand::InsertTrackWithDevice {
            name: "typing".into(),
            before_track: None,
            slot: hex_project::TrackDeviceSlot::Instrument,
            state: hex_project::test_instrument_state().expect("fixture instrument state"),
        },
    )))
    .unwrap();
    let added = event(&s);
    let track = added.state.project.tracks()[0].id();
    let device = added
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let input = Arc::new(hex_live_input::ComputerKeyboardInput::default());
    input.set_key(0, Some((60, 100, 1))).unwrap();
    s.submit(Request::PrepareComputerKeyboard {
        project_generation: 0,
        revision: added.state.revision,
        track,
        request_id: 7,
        input: Arc::clone(&input),
    })
    .unwrap();
    let armed = event(&s);
    assert!(armed.error.is_none());
    let control = submit(
        &s,
        vec![audio],
        AudioBatchDestination::NewTracks {
            before_track: Some(track),
            start: 0,
        },
        &armed.state,
    );
    let imported = event(&s);
    assert!(imported.error.is_none(), "{:?}", imported.error);
    assert!(!imported.project_replaced);
    assert_eq!(imported.state.revision, armed.state.revision + 1);
    let mut previous = armed.playback.unwrap();
    let mut pcm = [[0.0; 2]; 256];
    previous.render(&mut pcm).unwrap();
    assert!(pcm.iter().flatten().any(|sample| sample.abs() > 1e-6));
    let mut playback = imported.playback.unwrap();
    assert!(playback.prepared_revision().is_some());
    playback.try_inherit_runtime_from(&mut previous).unwrap();
    assert!(
        input.is_cancelled(),
        "ordinary graph replacement cancels the old audition lease"
    );
    playback.render(&mut pcm).unwrap();
    assert_eq!(
        pcm, [[0.0; 2]; 256],
        "stopped playback cannot resurrect the held input"
    );
    assert_eq!(control.progress().phase, AudioBatchPhase::Completed);
    assert_eq!(
        imported
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id(),
        device
    );
}

#[test]
fn worker_conversion_failure_retains_mixed_case_source_without_history_or_media() {
    let files = Files::new();
    let path = files.wav("Kick.WAV", 24_000, &[1; 8]);
    let bytes = fs::read(&path).unwrap();
    let s = Service::new(48_000, 16, 8).unwrap();
    let initial = event(&s);
    let control = submit(&s, vec![path.clone()], new_tracks(), &initial.state);
    let refused = event(&s);
    let failure = refused.audio_batch_failure.as_ref().unwrap();
    assert_eq!(failure.member, 1);
    assert_eq!(failure.path.as_os_str(), path.as_os_str());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(refused.state.project, initial.state.project);
    assert_eq!(refused.state.revision, initial.state.revision);
    assert!(!refused.state.unsaved);
    assert!(!refused.state.can_undo);
    assert!(!refused.state.can_redo);
    assert!(refused.state.waveforms.is_empty());
    assert!(refused.playback.is_none());
    assert_eq!(control.progress().phase, AudioBatchPhase::Failed);
}

#[test]
fn captured_beats_import_is_one_revision_with_source_local_markers_history_and_roundtrip() {
    let files = Files::new();
    let first = files.wav("long.wav", 48_000, &[8192; 24_000]);
    let second = files.wav("short.wav", 48_000, &[-4096; 12_000]);
    for (warp, members) in [
        (hex_project::AudioImportWarp::Off, vec![first.clone()]),
        (
            hex_project::AudioImportWarp::Beats,
            vec![first.clone(), second.clone()],
        ),
    ] {
        let (s, initial) = service();
        let (mut request, control) =
            Request::audio_batch(members, new_tracks(), context(&initial.state)).unwrap();
        if let Request::ImportAudioBatch { options, .. } = &mut request {
            options.warp = warp;
        }
        s.submit(request).unwrap();
        let mut imported = event(&s);
        assert!(imported.error.is_none(), "{:?}", imported.error);
        assert_eq!(imported.state.revision, initial.state.revision + 1);
        let count = if warp == hex_project::AudioImportWarp::Beats {
            2
        } else {
            1
        };
        assert_eq!(imported.state.project.tracks().len(), count);
        for (index, track) in imported.state.project.tracks().iter().enumerate() {
            let clip = &track.clips()[0];
            let frames = if index == 0 { 24_000 } else { 12_000 };
            assert_eq!(clip.duration(), frames);
            if warp == hex_project::AudioImportWarp::Off {
                assert!(clip.audio_edit().is_none());
            } else {
                let domain = &clip.audio_edit().unwrap().domain;
                assert!(domain.warp_enabled);
                let settings = domain.warp.as_ref().unwrap();
                assert!(matches!(
                    settings.mode,
                    hex_project::WarpMode::Beats {
                        preserve: hex_project::BeatsPreserve::Transients,
                        tail: hex_project::BeatsTail::Forward,
                        decay: 100
                    }
                ));
                assert_eq!(settings.markers[0].source_frame, 0);
                assert_eq!(settings.markers[1].source_frame, frames);
                assert_eq!(settings.markers[0].beat, hex_project::BeatTime::ZERO);
                assert_eq!(
                    settings.markers[1].beat,
                    if index == 0 {
                        hex_project::BeatTime::ONE
                    } else {
                        hex_project::BeatTime::from_raw(hex_project::BeatTime::ONE.raw() / 2)
                    }
                );
            }
        }
        let mut playback = imported.playback.take().unwrap();
        playback.apply(hex_engine::playback::PlaybackCommand::Play);
        let mut out = [[0.0; 2]; 32];
        playback.render(&mut out).unwrap();
        let expected = if count == 2 { 0.125 } else { 0.25 };
        assert!(out.iter().all(|frame| (frame[0] - expected).abs() < 1e-6));
        assert_eq!(control.progress().phase, AudioBatchPhase::Completed);
        s.submit(Request::Undo).unwrap();
        let undone = event(&s);
        assert!(undone.state.project.tracks().is_empty());
        assert_eq!(undone.state.project.assets().count(), 0);
        assert_eq!(
            undone.state.project.tempo_map(),
            initial.state.project.tempo_map()
        );
        assert!(!undone.state.can_undo);
        s.submit(Request::Redo).unwrap();
        let redone = event(&s);
        assert_eq!(redone.state.project, imported.state.project);
        let document = files.0.join(format!("import-{count}.hex"));
        s.submit(Request::SaveNew(document.clone())).unwrap();
        let saved = event(&s);
        assert!(saved.error.is_none(), "{:?}", saved.error);
        s.submit(Request::Edit(Command::from(
            hex_project::TrackCommand::SetProjectTempo {
                tempo: hex_project::Tempo::new(60_000_000).unwrap(),
            },
        )))
        .unwrap();
        let mut changed = event(&s);
        assert!(changed.error.is_none(), "{:?}", changed.error);
        for (old, new) in imported
            .state
            .project
            .tracks()
            .iter()
            .zip(changed.state.project.tracks())
        {
            assert_eq!(
                new.clips()[0].duration(),
                old.clips()[0].duration() * if count == 2 { 2 } else { 1 }
            );
        }
        let mut slower = changed.playback.take().unwrap();
        slower.apply(hex_engine::playback::PlaybackCommand::Play);
        let mut stretched = vec![[0.0; 2]; 24_032];
        slower.render(&mut stretched).unwrap();
        if count == 2 {
            assert!(stretched[24_000..].iter().any(|frame| frame[0] > 0.1));
        } else {
            assert!(stretched[24_000..].iter().all(|frame| *frame == [0.0; 2]));
        }
        s.submit(Request::Open(document)).unwrap();
        let reopened = event(&s);
        assert!(reopened.error.is_none(), "{:?}", reopened.error);
        assert_eq!(reopened.state.project, imported.state.project);
        drop(s);
    }
}

#[test]
fn beats_batch_failure_and_cancel_preserve_the_complete_previous_state() {
    let files = Files::new();
    let good = files.wav("good.wav", 48_000, &[4096; 24_000]);
    let bad = files.0.join("bad.wav");
    fs::write(&bad, b"malformed").unwrap();
    for cancel in [false, true] {
        let (s, initial) = service();
        let (mut request, control) = Request::audio_batch(
            vec![good.clone(), bad.clone()],
            new_tracks(),
            context(&initial.state),
        )
        .unwrap();
        if let Request::ImportAudioBatch { options, .. } = &mut request {
            options.warp = hex_project::AudioImportWarp::Beats;
        }
        if cancel {
            assert_eq!(control.request_cancel(), AudioBatchCancel::Requested);
        }
        s.submit(request).unwrap();
        let refused = event(&s);
        assert!(refused.error.is_some());
        assert_eq!(refused.state.project, initial.state.project);
        assert_eq!(refused.state.revision, initial.state.revision);
        assert!(!refused.state.can_undo);
        assert!(!refused.state.unsaved);
        assert!(refused.state.waveforms.is_empty());
        drop(s);
    }
}

#[test]
fn queued_legacy_off_import_keeps_overwrite_intent_after_an_unrelated_edit() {
    let files = Files::new();
    // A 1/128 note at 48 kHz and 120 bpm is 750 frames. Both cut
    // remnants must be at least that long. The short import stays whole.
    const SIDE: usize = 750;
    const FRAMES: usize = 2 * SIDE + 8;
    let original = files.wav("original.wav", 48_000, &[8192; FRAMES]);
    let replacement = files.wav("replacement.wav", 48_000, &[-4096; 8]);
    for overwrite in [false, true] {
        let (s, _) = service();
        s.submit(Request::Import(original.clone())).unwrap();
        let initial = event(&s);
        assert!(initial.error.is_none(), "{:?}", initial.error);
        let track = initial.state.project.tracks()[0].id();
        // This owned legacy request was admitted with auto-warp Off. It carries
        // no late application-preference read or newly imposed revision guard.
        let queued = if overwrite {
            Request::ImportToTrackWithOverwrite {
                path: replacement.clone(),
                track,
                start: SIDE as u64,
            }
        } else {
            Request::ImportToTrack {
                path: replacement.clone(),
                track,
                start: SIDE as u64,
            }
        };
        s.submit(Request::Edit(Command::from(
            hex_project::TrackCommand::RenameTrack {
                track,
                name: "queued rename".into(),
            },
        )))
        .unwrap();
        s.submit(queued).unwrap();
        let renamed = event(&s);
        assert!(renamed.error.is_none(), "{:?}", renamed.error);
        let mut result = event(&s);
        assert_eq!(renamed.state.revision, initial.state.revision + 1);
        assert_eq!(result.state.project.tracks().len(), 1);
        assert_eq!(result.state.project.tracks()[0].name(), "queued rename");
        // Both legacy spellings already use the canonical Arrangement overwrite
        // policy. Preserve that actual behavior instead of inventing a refusal.
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(result.state.revision, renamed.state.revision + 1);
        let clips = result.state.project.tracks()[0].clips();
        assert_eq!(clips.len(), 3);
        assert!(clips.iter().all(|clip| {
            clip.audio_edit()
                .is_none_or(|edit| !edit.domain.warp_enabled)
        }));
        let mut playback = result.playback.take().unwrap();
        playback.apply(hex_engine::playback::PlaybackCommand::Play);
        let mut pcm = vec![[0.0; 2]; FRAMES];
        playback.render(&mut pcm).unwrap();
        assert!(pcm[..SIDE].iter().all(|frame| *frame == [0.25; 2]));
        assert!(
            pcm[SIDE..SIDE + 8]
                .iter()
                .all(|frame| *frame == [-0.125; 2])
        );
        assert!(pcm[SIDE + 8..].iter().all(|frame| *frame == [0.25; 2]));
        s.submit(Request::Undo).unwrap();
        let undone = event(&s);
        assert!(undone.error.is_none(), "{:?}", undone.error);
        assert_eq!(
            undone.state.project.tracks(),
            renamed.state.project.tracks()
        );
        s.submit(Request::Redo).unwrap();
        let redone = event(&s);
        assert_eq!(redone.state.project, result.state.project);
        drop(s);
    }
}

#[test]
fn editor_commands_complete_before_a_background_file_is_read_and_survive_install() {
    use crate::import_batch_decode::AudioBatchWork;
    let files = Files::new();
    let (service, state) = service();
    let (mut plan, control) = Request::audio_batch(
        vec![files.wav("foreign.wav", 32_000, &[800; 64])],
        new_tracks(),
        context(&state.state),
    )
    .unwrap();
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    let Request::ImportAudioBatch { work, options, .. } = &mut plan else {
        panic!("import")
    };
    options.history_group = Some(state.state.revision);
    *work = AudioBatchWork::Plan(send);
    service.submit(plan).unwrap();
    let plan_receipt = event(&service);
    assert!(plan_receipt.error.is_none());
    assert!(plan_receipt.audio_batch_complete.is_none());
    let file_read = receive.try_recv().unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "work in progress".into(),
            },
        )))
        .unwrap();
    let edited = event(&service);
    assert!(edited.error.is_none());
    let track = edited.state.project.tracks()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleMute(track),
        )))
        .unwrap();
    assert!(event(&service).state.project.track(track).unwrap().muted());
    // Complete the file after the unrelated edits. Its captured revision is now stale.
    service.submit(file_read.read()).unwrap();
    let done = event(&service);
    assert!(done.error.is_none(), "{:?}", done.error);
    assert!(Arc::ptr_eq(
        done.audio_batch_complete.as_ref().unwrap(),
        &control
    ));
    assert!(done.state.project.track(track).unwrap().muted());
    assert_eq!(done.state.project.tracks().len(), 2);
    let imported = done
        .state
        .project
        .tracks()
        .iter()
        .find(|t| t.id() != track)
        .unwrap()
        .id();
    service.submit(Request::Undo).unwrap();
    let unmuted = event(&service);
    assert!(!unmuted.state.project.track(track).unwrap().muted());
    assert!(unmuted.state.project.track(imported).is_some());
    service.submit(Request::Undo).unwrap();
    let only_import = event(&service);
    assert!(only_import.state.project.track(track).is_none());
    assert!(only_import.state.project.track(imported).is_some());
    service.submit(Request::Undo).unwrap();
    assert!(event(&service).state.project.tracks().is_empty());
}

#[test]
fn an_edit_inside_the_pending_finder_destination_is_never_overwritten() {
    use crate::import_batch_decode::AudioBatchWork;
    let files = Files::new();
    // Audio at frame 16, MIDI inside the import, and MIDI exactly at its end.
    for midi_start in [None, Some(20), Some(48)] {
        let (service, _) = service();
        service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::AddTrack {
                    name: "destination".into(),
                },
            )))
            .unwrap();
        let target = event(&service);
        let track = target.state.project.tracks()[0].id();
        let (mut plan, _) = Request::audio_batch(
            vec![files.wav("pending.wav", 48000, &[200; 32])],
            AudioBatchDestination::Track { track, start: 16 },
            context(&target.state),
        )
        .unwrap();
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let Request::ImportAudioBatch { work, options, .. } = &mut plan else {
            panic!("import")
        };
        options.history_group = Some(target.state.revision);
        *work = AudioBatchWork::Plan(send);
        service.submit(plan).unwrap();
        assert!(event(&service).error.is_none());
        let read = receive.try_recv().unwrap();
        let request = match midi_start {
            None => Request::ImportToTrack {
                path: files.wav("during.wav", 48000, &[400; 32]),
                track,
                start: 16,
            },
            Some(frame) => Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: target
                    .state
                    .project
                    .tempo_map()
                    .frame_to_beat(frame)
                    .unwrap(),
                length: hex_project::MIN_CLIP_LENGTH,
            })),
        };
        service.submit(request).unwrap();
        let edited = event(&service);
        assert!(edited.error.is_none(), "{:?}", edited.error);
        service.submit(read.read()).unwrap();
        let result = event(&service);
        if midi_start == Some(48) {
            assert!(result.error.is_none(), "{:?}", result.error);
            assert_eq!(result.state.project.tracks()[0].clips().len(), 1);
            assert_eq!(
                result.state.project.tracks()[0].midi_clips(),
                edited.state.project.tracks()[0].midi_clips()
            );
        } else {
            assert!(
                result
                    .error
                    .as_ref()
                    .is_some_and(|error| error.contains("destination was edited")),
                "MIDI start {midi_start:?}, import result {:?}",
                result.error
            );
            assert_eq!(edited.state.revision, result.state.revision);
            assert_eq!(edited.state.project, result.state.project);
        }
    }
}

#[test]
fn recorded_console_destinations_do_not_erase_clips_or_collapse_into_one() {
    for (capacity, alternate) in [(8_000_000, false), (0, false), (8_000_000, true), (0, true)] {
        let files = Files::new();
        let data = [
            [[0.5, -0.5]; 480].as_slice(),
            &[[0.25, 0.5]; 960],
            &[[-0.5, -0.25]; 720],
        ]
        .concat();
        let path = files.recorded_wav("sequence.wav", &data);
        let source = fs::read(&path).unwrap();
        let s = Service::new(48_000, 16, capacity).unwrap();
        event(&s);
        let send = |r| {
            s.submit(r).unwrap();
            event(&s)
        };
        let reset = || Request::NewWithAudioMode {
            mode: crate::DocumentAudioMode::Resident,
            reservation: Some(super::verified_source_tests::reservation(4)),
        };
        let blank = send(reset());
        assert!(blank.project_replaced && blank.error.is_none());
        let context = |state: &ViewState| AudioBatchContext {
            project_generation: 1,
            ..context(state)
        };
        let mut before = send(Request::Edit(
            hex_project::TrackCommand::AddTrack {
                name: "record".into(),
            }
            .into(),
        ));
        assert!(before.error.is_none());
        if alternate {
            before = send(Request::Edit(
                hex_project::TrackCommand::AddTrack {
                    name: "alternate".into(),
                }
                .into(),
            ));
            assert!(before.error.is_none());
        }
        for i in 0..3 {
            before = send(Request::Edit(
                hex_project::ClipCommand::AddScene {
                    name: format!("take {i}"),
                }
                .into(),
            ));
            assert!(before.error.is_none());
        }
        let track = before.state.project.tracks()[0].id();
        let scenes: Vec<_> = before
            .state
            .project
            .scenes()
            .iter()
            .map(|s| s.id())
            .collect();
        let middle = before.state.project.tracks().last().unwrap().id();
        let destination = |i: usize| {
            if i == 1 && alternate {
                (middle, scenes[0])
            } else {
                (track, scenes[i])
            }
        };
        let ctx = context(&before.state);

        let record = |context, frames| {
            let earlier = [(0, 480, 480), (1, 1440, 960)].map(|(i, end_frame, len)| {
                hex_project::CapturedAudioCell {
                    track: destination(i).0,
                    scene: destination(i).1,
                    end_frame,
                    period: Some(hex_project::BeatTime::from_ratio(len, 24_000).unwrap()),
                }
            });
            Request::recorded_console_sequence(
                path.clone(),
                track,
                scenes[2],
                context,
                None,
                earlier.into(),
                frames,
            )
            .unwrap()
        };
        for (request, control) in [
            record(
                AudioBatchContext {
                    revision: ctx.revision + 1,
                    ..ctx
                },
                2160,
            ),
            record(ctx, 2161),
        ] {
            let refused = send(request);
            assert!(refused.error.is_some());
            assert_ne!(control.progress().phase, AudioBatchPhase::Completed);
            assert_eq!(refused.state.revision, ctx.revision);
            assert_eq!(
                refused.state.project.snapshot(),
                before.state.project.snapshot()
            );
        }
        let (request, control) = record(ctx, 2160);
        let placed = send(request);
        assert!(placed.error.is_none(), "{:?}", placed.error);
        assert_eq!(control.progress().phase, AudioBatchPhase::Completed);
        assert_eq!(placed.state.revision, ctx.revision + 1);
        let prior = placed.state.project.snapshot();
        let other = files.recorded_wav("other.wav", &data);
        let (dup, _) =
            Request::recorded_console_take(other, track, scenes[2], context(&placed.state))
                .unwrap();
        let refused = send(dup);
        assert!(
            refused.error.is_some(),
            "recording overwrote an occupied scene"
        );
        assert_eq!(refused.state.project.snapshot(), prior);
        assert_eq!(placed.state.project.session_cells().len(), 3);
        assert_eq!(placed.state.project.assets().count(), 1);
        let asset = placed.state.project.assets().next().unwrap().id();
        for (i, (start, end)) in [(0, 480), (480, 1440), (1440, 2160)]
            .into_iter()
            .enumerate()
        {
            let Some(hex_project::SessionCellContent::Audio(clip)) = placed
                .state
                .project
                .session_cell(destination(i).0, destination(i).1)
            else {
                panic!("recording missing")
            };
            assert_eq!(clip.asset(), asset);
            assert_eq!((clip.source_start(), clip.source_end()), (start, end));
            assert_eq!(
                clip.loop_range().unwrap().period(),
                (i != 2).then(|| hex_project::BeatTime::from_ratio(end - start, 24_000).unwrap())
            );
        }
        for left in (0..3).rev() {
            let step = send(Request::Undo);
            assert!(step.error.is_none(), "{:?}", step.error);
            assert_eq!(step.state.project.session_cells().len(), left);
        }
        let redone = send(Request::Redo);
        let (collision, _) = record(context(&redone.state), 2160);
        let refused = send(collision);
        assert!(refused.error.is_some());
        assert_eq!(
            refused.state.project.snapshot(),
            redone.state.project.snapshot()
        );
        assert!(send(Request::Redo).error.is_none());
        assert_eq!(send(Request::Redo).state.project.snapshot(), prior);
        let doc = files.0.join("sequence.hex");
        assert!(send(Request::SaveNew(doc.clone())).save_complete);
        drop(s);
        let reopened = Service::new(48_000, 16, capacity).unwrap();
        event(&reopened);
        reopened.submit(reset()).unwrap();
        assert!(event(&reopened).error.is_none());
        reopened.submit(Request::Open(doc)).unwrap();
        let result = event(&reopened);
        assert!(result.open_complete, "{:?}", result.error);
        assert_eq!(*result.state.project, *placed.state.project);
        assert_eq!(fs::read(&path).unwrap(), source);
    }
}

#[test]
fn recorded_scene_uses_one_history_entry_for_both_audio_files_and_the_instrument() {
    use hex_project::{BeatTime, ClipCommand, TrackCommand, TrackDeviceSlot};
    for capacity in [8_000_000, 0] {
        let files = Files::new();
        let data = |name, sample: f32| files.recorded_wav(name, &vec![[sample, -sample]; 6_000]);
        let left = data("left.wav", 0.25f32);
        let right = data("right.wav", 0.5f32);
        let source = [&left, &right].map(|p| fs::read(p).unwrap());
        let s = Service::new(48_000, 16, capacity).unwrap();
        event(&s);
        let send = |r| {
            s.submit(r).unwrap();
            event(&s)
        };
        let reset = || Request::NewWithAudioMode {
            mode: crate::DocumentAudioMode::Resident,
            reservation: Some(super::verified_source_tests::reservation(4)),
        };
        assert!(send(reset()).project_replaced);
        let context = |state: &ViewState| AudioBatchContext {
            project_generation: 1,
            ..context(state)
        };
        for name in ["left", "right"] {
            assert!(
                send(Request::Edit(
                    TrackCommand::AddTrack { name: name.into() }.into()
                ))
                .error
                .is_none()
            );
        }
        let add = send(Request::Edit(
            TrackCommand::InsertTrackWithDevice {
                name: "keys".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            }
            .into(),
        ));
        assert!(add.error.is_none(), "{:?}", add.error);
        let before = send(Request::Edit(
            ClipCommand::AddScene {
                name: "pass".into(),
            }
            .into(),
        ));
        let project = &before.state.project;
        let [a, b, keys] = [0, 1, 2].map(|i| project.tracks()[i].id());
        let scene = project.scenes()[0].id();
        let period = BeatTime::from_ratio(1, 4).unwrap();
        let ctx = context(&before.state);
        use crate::midi_recording::{MidiTakeBinding, RecordedMidiNote, SceneMidiTake};
        let grid = hex_project::ResolvedInputGrid::fixed(project.meter_map(), period).unwrap();
        let mut binding =
            MidiTakeBinding::capture_session_cell(project, keys, scene, None, 0, grid).unwrap();
        binding.set_session_end(period).unwrap();
        let midi = SceneMidiTake {
            binding: Arc::new(binding),
            notes: Arc::from([RecordedMidiNote {
                start_frame: 0,
                end_frame: 600,
                pitch: 73,
                channel: 0,
                velocity: 85,
            }]),
            expressions: Arc::from([]),
            stop_frame: 6000,
        };
        let request_for = |context, second, path, midi| {
            Request::recorded_console_scene(
                vec![(a, left.clone()), (second, path)],
                scene,
                context,
                Some(period),
                6000,
                midi,
            )
        };
        assert!(request_for(ctx, a, right.clone(), None).is_err());
        assert!(request_for(ctx, b, left.clone(), None).is_err());
        let short = files.recorded_wav("short.wav", &[[0.0; 2]; 5999]);
        for (request, control) in [
            request_for(
                AudioBatchContext {
                    revision: ctx.revision + 1,
                    ..ctx
                },
                b,
                right.clone(),
                None,
            )
            .unwrap(),
            request_for(ctx, b, short, Some(midi.clone())).unwrap(),
            request_for(ctx, keys, right.clone(), None).unwrap(),
            request_for(
                ctx,
                b,
                right.clone(),
                Some(SceneMidiTake {
                    stop_frame: 5999,
                    ..midi.clone()
                }),
            )
            .unwrap(),
        ] {
            let refused = send(request);
            assert!(refused.error.is_some());
            assert_ne!(control.progress().phase, AudioBatchPhase::Completed);
            assert_eq!(refused.state.revision, ctx.revision);
            assert_eq!(refused.state.project.snapshot(), project.snapshot());
        }
        let (request, control) = request_for(ctx, b, right.clone(), Some(midi)).unwrap();
        let placed = send(request);
        assert!(placed.error.is_none(), "{:?}", placed.error);
        assert_eq!(control.progress().phase, AudioBatchPhase::Completed);
        assert_eq!(placed.state.revision, ctx.revision + 1);
        let saved = &placed.state.project;
        let (occupied, _) = request_for(context(&placed.state), b, right.clone(), None).unwrap();
        let refused = send(occupied);
        assert!(refused.error.is_some());
        assert_eq!(refused.state.project.snapshot(), saved.snapshot());
        assert_eq!(saved.session_cells().len(), 3);
        assert_eq!(saved.assets().count(), 2);
        for (track, path) in [(a, &left), (b, &right)] {
            let Some(hex_project::SessionCellContent::Audio(clip)) =
                saved.session_cell(track, scene)
            else {
                panic!("no audio cell")
            };
            assert_eq!(saved.asset(clip.asset()).unwrap().path(), path);
            assert_eq!((clip.source_start(), clip.source_end()), (0, 6000));
            assert_eq!(clip.loop_range().unwrap().period(), Some(period));
        }
        let notes = saved
            .midi_source(saved.session_cell(keys, scene).unwrap().clip_id().unwrap())
            .unwrap();
        assert_eq!(notes.loop_end(), period);
        assert_eq!(notes.notes()[0].pitch(), 73);
        // Committed IDs stay consumed even when a whole scene is undone.
        let mut expected = project.snapshot();
        expected.next_id = saved.snapshot().next_id;
        assert_eq!(send(Request::Undo).state.project.snapshot(), expected);
        assert_eq!(
            send(Request::Redo).state.project.snapshot(),
            saved.snapshot()
        );
        let doc = files.0.join("scene.hex");
        assert!(send(Request::SaveNew(doc.clone())).save_complete);
        drop(s);
        let reopened = Service::new(48_000, 16, capacity).unwrap();
        event(&reopened);
        reopened.submit(reset()).unwrap();
        assert!(event(&reopened).error.is_none());
        reopened.submit(Request::Open(doc)).unwrap();
        let result = event(&reopened);
        assert!(result.open_complete, "{:?}", result.error);
        assert_eq!(*result.state.project, **saved);
        assert_eq!([&left, &right].map(|p| fs::read(p).unwrap()), source);
    }
}
