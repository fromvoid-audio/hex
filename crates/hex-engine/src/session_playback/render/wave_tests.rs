use super::*;
use crate::signal_graph::tests::fixture;
use crate::wave_executor::{SerialWaveExecutor, WaveClockWindow, WaveExecutor};
use crate::{FilteredNodeSignalObserver, NodeSignalPhase, PostNodeIdentity, ProcessorChainOwner};
use hex_lattice::NativeRuntimeChain;
use hex_lattice_contract::{DeviceContractError, DeviceTypeId};
use hex_project::{Command, Created, ReturnId, TrackSelectionIds};

struct CountingWaveExecutor {
    inner: SerialWaveExecutor,
    workers: usize,
    waves_started: usize,
    tasks_pushed: usize,
    tasks_reclaimed: usize,
    waves_finished: usize,
}

impl CountingWaveExecutor {
    fn new(workers: usize) -> Self {
        Self::with_max_frames(workers, crate::wave_executor::WAVE_MAX_FRAMES)
    }

    fn with_max_frames(workers: usize, max_frames: usize) -> Self {
        Self {
            inner: SerialWaveExecutor::with_max_frames(
                crate::wave_executor::MAX_WAVE_TASKS,
                max_frames,
            ),
            workers,
            waves_started: 0,
            tasks_pushed: 0,
            tasks_reclaimed: 0,
            waves_finished: 0,
        }
    }
}

impl WaveExecutor for CountingWaveExecutor {
    fn worker_count(&self) -> usize {
        self.workers
    }

    fn max_wave_frames(&self) -> usize {
        self.inner.max_wave_frames()
    }

    fn prepare_clock(&mut self) -> Option<&mut WaveClockWindow> {
        let clock = self.inner.prepare_clock()?;
        self.waves_started += 1;
        Some(clock)
    }

    fn push_task(
        &mut self,
        audio: &[Frame],
        spec: crate::wave_executor::WaveSlotSpec<'_>,
    ) -> Result<usize, NativeRuntimeChain> {
        let slot = self.inner.push_task(audio, spec)?;
        self.tasks_pushed += 1;
        Ok(slot)
    }

    fn execute_staged(&mut self) {
        self.inner.execute_staged();
    }

    fn reclaim_task(
        &mut self,
        slot: usize,
        audio_out: &mut [Frame],
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        self.tasks_reclaimed += 1;
        self.inner.reclaim_task(slot, audio_out)
    }

    fn finish_wave(&mut self) {
        self.waves_finished += 1;
        self.inner.finish_wave();
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn output_warmup_completes_the_first_play_and_live_handoff_waves() {
    let mut executor = CountingWaveExecutor::new(2);
    crate::wave_executor::prime_playback_on_control(44_100, &mut executor).unwrap();
    assert_eq!(executor.waves_finished, 2);
    assert_eq!(executor.tasks_pushed, executor.tasks_reclaimed);
}

struct FailingTrackCapture {
    fail_track: TrackId,
    failed: bool,
}

impl CaptureSink for FailingTrackCapture {
    fn selects(&self, id: OutputCaptureId) -> bool {
        id == OutputCaptureId::Track(self.fail_track)
    }

    fn add(
        &mut self,
        id: OutputCaptureId,
        _offset: usize,
        _frames: &[Frame],
    ) -> Result<(), SessionPlaybackError> {
        if id == OutputCaptureId::Track(self.fail_track) {
            self.failed = true;
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        Ok(())
    }
}

fn fill_distinct_media(f: &mut crate::signal_graph::tests::Fixture, frames: usize) {
    for (index, audio) in f.media.values_mut().enumerate() {
        let scale = 0.08 * (index + 1) as f32;
        let samples = (0..frames)
            .map(|i| {
                let phase = (i as f32 * 0.07) + (index as f32 * 0.5);
                [phase.sin() * scale, phase.cos() * -scale]
            })
            .collect();
        *audio = crate::Audio::new(48_000, samples).unwrap();
    }
}

fn insert_utility_on_tracks(f: &mut crate::signal_graph::tests::Fixture, tracks: &[TrackId]) {
    for &track in tracks {
        f.editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.utility"))
                    .unwrap(),
            }))
            .unwrap();
    }
}

#[test]
fn flat_wave_reclaims_all_chains_and_finishes_wave_when_inline_track_fails() {
    let mut f = fixture(&[&[], &[], &[], &[], &[]], 512);
    fill_distinct_media(&mut f, 512);
    let tracks = f.tracks.clone();
    insert_utility_on_tracks(&mut f, &tracks);

    let revision = Arc::new(
        PreparedRevision::prepare(
            f.editor.project(),
            &f.media,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut playback = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut serial = SessionPlayback::new(revision).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    serial.apply(SessionPlaybackCommand::Play).unwrap();

    // Mark track 2 observed so tracks 0, 1, 3, 4 stage into the wave executor
    // while track 2 executes inline between tracks 1 and 3 and fails capture.
    let fail_track = tracks[2];
    let mut observer = FilteredNodeSignalObserver::for_owner(
        ProcessorChainOwner::Track(fail_track.value()),
        |_, _, _, _| {},
    );
    let mut capture = FailingTrackCapture {
        fail_track,
        failed: false,
    };
    let mut exec = CountingWaveExecutor::new(2);
    let mut failed_buf = [[0.0; 2]; 128];
    let result = playback.render_internal_borrowed::<dyn MediaPages>(
        &mut failed_buf,
        None,
        super::dispatch::RenderHost {
            observer: Some(&mut observer),
            capture: Some(&mut capture),
            foreign: &mut hex_lattice::foreign::RefuseForeign,
            wave: Some(&mut exec),
        },
        RenderBlockInputs {
            sources: None,
            live_audio: None,
            pending_monitor_pcm: false,
        },
    );

    assert_eq!(result, Err(SessionPlaybackError::DeviceRuntime));
    assert!(capture.failed);
    assert_eq!(exec.waves_started, 1);
    assert_eq!(exec.tasks_pushed, 4);
    assert_eq!(exec.tasks_reclaimed, 4);
    assert_eq!(exec.waves_finished, 1);
    for (index, chain) in playback.device_chains.iter().enumerate() {
        assert_eq!(chain.len(), 1, "track {index} chain must be reclaimed");
    }

    // Executor must remain usable on the following block.
    assert!(exec.prepare_clock().is_some());
    exec.finish_wave();

    // Follow-up block renders cleanly via parallel wave and matches serial PCM.
    let mut wave_out = [[0.0; 2]; 128];
    let mut serial_out = [[0.0; 2]; 128];
    playback
        .render_with_wave_executor(&mut wave_out, &mut exec)
        .unwrap();
    serial.render(&mut serial_out).unwrap();
    assert!(wave_out.iter().any(|frame| *frame != [0.0; 2]));
    for (actual, expected) in wave_out.iter().zip(&serial_out) {
        assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits));
    }
}

#[test]
fn cold_compensated_wave_splits_delayed_stages_at_first_arrival() {
    let mut f = fixture(&[&[7, 9], &[16], &[3, 5, 8], &[1, 15]], 1024);
    fill_distinct_media(&mut f, 1024);
    let revision = crate::signal_graph::tests::prepare(&f).unwrap();
    let mut parallel = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut serial = SessionPlayback::new(revision).unwrap();
    for runtime in [&mut parallel, &mut serial] {
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
    }

    // The short seek block leaves partial history, requiring inline processing
    // on the next block until the full 16-frame latency has elapsed.
    for (start, count, next_tasks) in [(0, 128, 4), (191, 8, 0)] {
        if start != 0 {
            for runtime in [&mut parallel, &mut serial] {
                runtime.apply(SessionPlaybackCommand::Seek(start)).unwrap();
            }
        }
        let mut exec = CountingWaveExecutor::new(2);
        for (frames, tasks) in [(count, 4), (128, next_tasks)] {
            let before = exec.tasks_reclaimed;
            let mut actual = vec![[0.0; 2]; frames];
            let mut reference = actual.clone();
            parallel
                .render_with_wave_executor(&mut actual, &mut exec)
                .unwrap();
            serial.render(&mut reference).unwrap();
            for (a, b) in actual.iter().zip(&reference) {
                assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits));
            }
            assert_eq!(exec.tasks_reclaimed - before, tasks);
        }
    }
}

#[test]
fn compensated_wave_reclaims_all_chains_and_finishes_wave_when_inline_track_fails() {
    let mut f = fixture(&[&[], &[], &[], &[], &[]], 1024);
    fill_distinct_media(&mut f, 1024);
    let tracks = f.tracks.clone();
    insert_utility_on_tracks(&mut f, &tracks);

    // Group track 2 so its output routes into a group edge (exercising
    // compensated wave 0 alongside tracks 0, 1, 3, 4 and invoking capture.add
    // inside the wave loop). Add latency on the group bus so compensated block
    // routing activates.
    let Created::Track(group) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[tracks[2]]).unwrap(),
            name: "bus".into(),
        }))
        .unwrap()
    else {
        panic!("group track")
    };
    f.editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: group,
            before: None,
            state: crate::default_native_device_state(DeviceTypeId::from_static("hex.saturator"))
                .unwrap(),
        }))
        .unwrap();

    let revision = Arc::new(
        PreparedRevision::prepare(
            f.editor.project(),
            &f.media,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut playback = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut serial = SessionPlayback::new(revision).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    serial.apply(SessionPlaybackCommand::Play).unwrap();

    // The five tracks need only current stamps, even while the bus warms up.
    let mut first = [[0.0; 2]; 128];
    let mut reference = first;
    let mut startup = CountingWaveExecutor::new(2);
    playback
        .render_with_wave_executor(&mut first, &mut startup)
        .unwrap();
    serial.render(&mut reference).unwrap();
    assert_eq!(
        first.map(|f| f.map(f32::to_bits)),
        reference.map(|f| f.map(f32::to_bits))
    );
    assert_eq!(startup.tasks_pushed, 5);
    assert_eq!(startup.tasks_reclaimed, 5);
    assert!(playback.can_block_compensated_route(128));

    let fail_track = tracks[2];
    let mut observer = FilteredNodeSignalObserver::for_owner(
        ProcessorChainOwner::Track(fail_track.value()),
        |_, _, _, _| {},
    );
    let mut capture = FailingTrackCapture {
        fail_track,
        failed: false,
    };
    let mut exec = CountingWaveExecutor::new(2);
    let mut failed_buf = [[0.0; 2]; 128];
    let result = playback.render_internal_borrowed::<dyn MediaPages>(
        &mut failed_buf,
        None,
        super::dispatch::RenderHost {
            observer: Some(&mut observer),
            capture: Some(&mut capture),
            foreign: &mut hex_lattice::foreign::RefuseForeign,
            wave: Some(&mut exec),
        },
        RenderBlockInputs {
            sources: None,
            live_audio: None,
            pending_monitor_pcm: false,
        },
    );

    assert_eq!(result, Err(SessionPlaybackError::DeviceRuntime));
    assert!(capture.failed);
    assert_eq!(exec.waves_started, 1);
    assert_eq!(exec.tasks_pushed, 4);
    assert_eq!(exec.tasks_reclaimed, 4);
    assert_eq!(exec.waves_finished, 1);
    for (index, chain) in playback.device_chains.iter().enumerate() {
        assert!(!chain.is_empty(), "track {index} chain must be reclaimed");
    }

    assert!(exec.prepare_clock().is_some());
    exec.finish_wave();

    // Subsequent compensated block executes cleanly and stays bit-exact.
    let mut wave_out = [[0.0; 2]; 128];
    let mut serial_out = [[0.0; 2]; 128];
    playback
        .render_with_wave_executor(&mut wave_out, &mut exec)
        .unwrap();
    serial.render(&mut serial_out).unwrap();
    assert!(wave_out.iter().any(|frame| *frame != [0.0; 2]));
    for (actual, expected) in wave_out.iter().zip(&serial_out) {
        assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits));
    }
}

#[test]
fn filtered_observer_dispatches_unobserved_flat_tracks_and_returns_in_parallel() {
    // 1) Flat tracks: 5 tracks with utility, observe only track 2.
    let mut f = fixture(&[&[], &[], &[], &[], &[]], 256);
    fill_distinct_media(&mut f, 256);
    let tracks = f.tracks.clone();
    insert_utility_on_tracks(&mut f, &tracks);
    let observed_track = ProcessorChainOwner::Track(tracks[2].value());

    let revision = Arc::new(
        PreparedRevision::prepare(
            f.editor.project(),
            &f.media,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let observation = crate::PreparedPlaybackObservation::prepare_on_control(&revision).unwrap();
    observation.set_render_work_enabled(true);
    observation.set_device_render_work_enabled(true);
    let mut parallel = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut serial = SessionPlayback::new(revision).unwrap();
    parallel.set_device_metering(true);
    parallel.apply(SessionPlaybackCommand::Play).unwrap();
    serial.apply(SessionPlaybackCommand::Play).unwrap();

    let mut parallel_out = [[0.0; 2]; 128];
    let mut serial_out = [[0.0; 2]; 128];
    let mut seen_parallel = Vec::new();
    let mut seen_serial = Vec::new();
    let mut exec = CountingWaveExecutor::new(2);

    {
        let mut obs = FilteredNodeSignalObserver::for_owner(
            observed_track,
            |id: PostNodeIdentity, phase: NodeSignalPhase, offset: usize, frames: &[Frame]| {
                seen_parallel.push((id, phase, offset, frames.len()));
            },
        );
        parallel
            .render_with_signal_observers_and_wave(
                &mut parallel_out,
                Some(&mut obs),
                None,
                Some(&mut exec),
            )
            .unwrap();
    }
    {
        let mut obs =
            |id: PostNodeIdentity, phase: NodeSignalPhase, offset: usize, frames: &[Frame]| {
                if id.owner == observed_track {
                    seen_serial.push((id, phase, offset, frames.len()));
                }
            };
        serial
            .render_with_node_signal_observer(&mut serial_out, Some(&mut obs))
            .unwrap();
    }

    assert_eq!(exec.waves_started, 1);
    // Track zero's effect ran outside the measured preparation and reclaim scopes.
    let sample = observation
        .track_output_meter(tracks[0])
        .unwrap()
        .render_work()
        .sample()
        .unwrap();
    let effect_id = f.editor.project().track(tracks[0]).unwrap().devices()[0]
        .id()
        .value();
    let effect = observation
        .device_render_work_meters()
        .find(|entry| entry.device_id == effect_id)
        .unwrap()
        .meter;
    assert!(effect.sample().is_some());
    assert_eq!(effect.contribution(sample), None);
    assert_eq!(exec.tasks_pushed, 4);
    assert_eq!(exec.tasks_reclaimed, 4);
    assert_eq!(exec.waves_finished, 1);
    assert_eq!(seen_parallel, seen_serial);
    assert!(
        seen_parallel
            .iter()
            .any(|(_, phase, _, _)| *phase == NodeSignalPhase::Input)
    );
    assert!(
        seen_parallel
            .iter()
            .any(|(_, phase, _, _)| *phase == NodeSignalPhase::Output)
    );
    for (actual, expected) in parallel_out.iter().zip(&serial_out) {
        assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits));
    }

    // 2) Flat returns: 1 track sending to 5 return buses with utility, observe only return 2.
    let mut rf = fixture(&[&[]], 256);
    fill_distinct_media(&mut rf, 256);
    let mut returns: Vec<ReturnId> = Vec::new();
    for i in 0..5 {
        let Created::ReturnTrack(bus) = rf
            .editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: format!("ret {i}"),
            }))
            .unwrap()
        else {
            panic!("return track")
        };
        rf.editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: bus,
                    before: None,
                    state: crate::default_native_device_state(DeviceTypeId::from_static(
                        "hex.utility",
                    ))
                    .unwrap(),
                },
            ))
            .unwrap();
        rf.editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track: rf.tracks[0],
                return_track: bus,
                gain: 0.25,
            }))
            .unwrap();
        returns.push(bus);
    }
    let observed_return = ProcessorChainOwner::Return(returns[2].value());

    let rev = Arc::new(
        PreparedRevision::prepare(
            rf.editor.project(),
            &rf.media,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut par_ret = SessionPlayback::new(Arc::clone(&rev)).unwrap();
    let mut ser_ret = SessionPlayback::new(rev).unwrap();
    par_ret.apply(SessionPlaybackCommand::Play).unwrap();
    ser_ret.apply(SessionPlaybackCommand::Play).unwrap();

    let mut par_ret_out = [[0.0; 2]; 128];
    let mut ser_ret_out = [[0.0; 2]; 128];
    let mut seen_par_ret = Vec::new();
    let mut seen_ser_ret = Vec::new();
    let mut ret_exec = CountingWaveExecutor::new(2);

    {
        let mut obs = FilteredNodeSignalObserver::for_owner(
            observed_return,
            |id: PostNodeIdentity, phase: NodeSignalPhase, offset: usize, frames: &[Frame]| {
                seen_par_ret.push((id, phase, offset, frames.len()));
            },
        );
        par_ret
            .render_with_signal_observers_and_wave(
                &mut par_ret_out,
                Some(&mut obs),
                None,
                Some(&mut ret_exec),
            )
            .unwrap();
    }
    {
        let mut obs =
            |id: PostNodeIdentity, phase: NodeSignalPhase, offset: usize, frames: &[Frame]| {
                if id.owner == observed_return {
                    seen_ser_ret.push((id, phase, offset, frames.len()));
                }
            };
        ser_ret
            .render_with_node_signal_observer(&mut ser_ret_out, Some(&mut obs))
            .unwrap();
    }

    assert_eq!(ret_exec.waves_started, 1);
    assert_eq!(ret_exec.tasks_pushed, 4);
    assert_eq!(ret_exec.tasks_reclaimed, 4);
    assert_eq!(ret_exec.waves_finished, 1);
    assert_eq!(seen_par_ret, seen_ser_ret);
    assert!(
        seen_par_ret
            .iter()
            .any(|(_, phase, _, _)| *phase == NodeSignalPhase::Input)
    );
    assert!(
        seen_par_ret
            .iter()
            .any(|(_, phase, _, _)| *phase == NodeSignalPhase::Output)
    );
    for (actual, expected) in par_ret_out.iter().zip(&ser_ret_out) {
        assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits));
    }
}

#[test]
fn filtered_observer_dispatches_unobserved_compensated_tracks_and_returns_in_parallel() {
    let mut f = fixture(&[&[], &[], &[], &[], &[]], 1024);
    fill_distinct_media(&mut f, 1024);
    let tracks = f.tracks.clone();
    insert_utility_on_tracks(&mut f, &tracks);

    let mut returns: Vec<ReturnId> = Vec::new();
    for i in 0..5 {
        let Created::ReturnTrack(bus) = f
            .editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: format!("ret {i}"),
            }))
            .unwrap()
        else {
            panic!("return track")
        };
        // Latency on return 0 ensures compensated block routing activates with
        // both a track wave (5 tracks) and a return wave (5 returns).
        let dev = if i == 0 {
            "hex.saturator"
        } else {
            "hex.utility"
        };
        f.editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: bus,
                    before: None,
                    state: crate::default_native_device_state(DeviceTypeId::from_static(dev))
                        .unwrap(),
                },
            ))
            .unwrap();
        f.editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track: tracks[0],
                return_track: bus,
                gain: 0.2,
            }))
            .unwrap();
        returns.push(bus);
    }

    let revision = Arc::new(
        PreparedRevision::prepare(
            f.editor.project(),
            &f.media,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );

    for observed_owner in [
        ProcessorChainOwner::Track(tracks[2].value()),
        ProcessorChainOwner::Return(returns[2].value()),
    ] {
        let mut parallel = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        let mut serial = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        parallel.apply(SessionPlaybackCommand::Play).unwrap();
        serial.apply(SessionPlaybackCommand::Play).unwrap();

        let mut warmup = [[0.0; 2]; 256];
        parallel.render(&mut warmup).unwrap();
        serial.render(&mut warmup).unwrap();
        assert!(parallel.can_block_compensated_route(128));

        let mut parallel_out = [[0.0; 2]; 128];
        let mut serial_out = [[0.0; 2]; 128];
        let mut seen_parallel = Vec::new();
        let mut seen_serial = Vec::new();
        let mut exec = CountingWaveExecutor::new(2);

        {
            let mut obs = FilteredNodeSignalObserver::for_owner(
                observed_owner,
                |id: PostNodeIdentity, phase: NodeSignalPhase, offset: usize, frames: &[Frame]| {
                    seen_parallel.push((id, phase, offset, frames.len()));
                },
            );
            parallel
                .render_with_signal_observers_and_wave(
                    &mut parallel_out,
                    Some(&mut obs),
                    None,
                    Some(&mut exec),
                )
                .unwrap();
        }
        {
            let mut obs =
                |id: PostNodeIdentity, phase: NodeSignalPhase, offset: usize, frames: &[Frame]| {
                    if id.owner == observed_owner {
                        seen_serial.push((id, phase, offset, frames.len()));
                    }
                };
            serial
                .render_with_node_signal_observer(&mut serial_out, Some(&mut obs))
                .unwrap();
        }

        // Track wave (5 tracks) + Return wave (5 returns) = 10 owners; 1 observed inline, 9 staged!
        assert_eq!(exec.waves_started, 2, "owner {observed_owner:?}");
        assert_eq!(exec.tasks_pushed, 9, "owner {observed_owner:?}");
        assert_eq!(exec.tasks_reclaimed, 9, "owner {observed_owner:?}");
        assert_eq!(exec.waves_finished, 2, "owner {observed_owner:?}");
        assert_eq!(seen_parallel, seen_serial, "owner {observed_owner:?}");
        assert!(
            seen_parallel
                .iter()
                .any(|(_, phase, _, _)| *phase == NodeSignalPhase::Input),
            "owner {observed_owner:?}"
        );
        assert!(
            seen_parallel
                .iter()
                .any(|(_, phase, _, _)| *phase == NodeSignalPhase::Output),
            "owner {observed_owner:?}"
        );
        for (actual, expected) in parallel_out.iter().zip(&serial_out) {
            assert_eq!(
                actual.map(f32::to_bits),
                expected.map(f32::to_bits),
                "owner {observed_owner:?}"
            );
        }
    }
}

#[test]
fn capture_with_wave_matches_serial_capture_and_reports_wave_capacity() {
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 16).unwrap();
    let mut media = std::collections::BTreeMap::new();
    let mut tracks = Vec::new();
    for i in 0..4 {
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: format!("cap-track-{i}"),
                    path: format!("cap-track-{i}.wav").into(),
                    source_sample_rate: 48_000,
                    source_frames: 1024,
                    playback_frames: 1024,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("expected imported track");
        };
        let samples: Vec<Frame> = (0..1024)
            .map(|n| {
                let v = ((n as f32) * (0.01 + i as f32 * 0.005)).sin() * 0.25;
                [v, -v * 0.8]
            })
            .collect();
        media.insert(asset, crate::Audio::new(48_000, samples).unwrap());
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.eq8"))
                    .unwrap(),
            }))
            .unwrap();
        tracks.push(track);
    }

    let revision = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &media,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );

    let mut serial = SessionPlayback::new_linear_arrangement_export(Arc::clone(&revision)).unwrap();
    let mut parallel =
        SessionPlayback::new_linear_arrangement_export(Arc::clone(&revision)).unwrap();
    serial.apply(SessionPlaybackCommand::Play).unwrap();
    parallel.apply(SessionPlaybackCommand::Play).unwrap();
    assert_eq!(parallel.max_parallel_wave_tasks(), 4);

    let ids = [
        crate::OutputCaptureId::Track(tracks[0]),
        crate::OutputCaptureId::Track(tracks[3]),
    ];
    let plan_s = serial.output_capture_plan(&ids, 128).unwrap();
    let plan_p = parallel.output_capture_plan(&ids, 128).unwrap();

    let mut main_s = [[0.0; 2]; 128];
    let mut main_p = [[0.0; 2]; 128];
    let mut s0 = [[0.0; 2]; 128];
    let mut s1 = [[0.0; 2]; 128];
    let mut p0 = [[0.0; 2]; 128];
    let mut p1 = [[0.0; 2]; 128];
    let mut slices_s: [&mut [Frame]; 2] = [&mut s0[..], &mut s1[..]];
    let mut slices_p: [&mut [Frame]; 2] = [&mut p0[..], &mut p1[..]];
    let mut cap_s = crate::OutputCapture::new(&plan_s, &mut slices_s);
    let mut cap_p = crate::OutputCapture::new(&plan_p, &mut slices_p);
    let mut exec = CountingWaveExecutor::new(2);

    serial.render_with_capture(&mut main_s, &mut cap_s).unwrap();
    parallel
        .render_with_capture_and_wave(&mut main_p, &mut cap_p, Some(&mut exec))
        .unwrap();

    assert_eq!(exec.waves_started, 1);
    assert_eq!(exec.tasks_pushed, 4);
    assert_eq!(exec.tasks_reclaimed, 4);
    assert_eq!(exec.waves_finished, 1);
    for (a, b) in main_p.iter().zip(&main_s) {
        assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits));
    }
    for idx in 0..ids.len() {
        for (a, b) in cap_p
            .output(idx)
            .unwrap()
            .iter()
            .zip(cap_s.output(idx).unwrap())
        {
            assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits));
        }
    }
}

struct PipelinedCountingWaveExecutor {
    inner: CountingWaveExecutor,
    slot_cap: usize,
}

impl PipelinedCountingWaveExecutor {
    fn new(workers: usize, slot_cap: usize) -> Self {
        Self {
            inner: CountingWaveExecutor::new(workers),
            slot_cap,
        }
    }

    fn new_wide(workers: usize, slot_cap: usize, max_frames: usize) -> Self {
        Self {
            inner: CountingWaveExecutor::with_max_frames(workers, max_frames),
            slot_cap,
        }
    }
}

impl WaveExecutor for PipelinedCountingWaveExecutor {
    fn worker_count(&self) -> usize {
        self.inner.worker_count()
    }

    fn slot_capacity(&self) -> usize {
        self.slot_cap
    }

    fn max_wave_frames(&self) -> usize {
        self.inner.max_wave_frames()
    }

    fn prepare_clock(&mut self) -> Option<&mut WaveClockWindow> {
        self.inner.prepare_clock()
    }

    fn push_task(
        &mut self,
        audio: &[Frame],
        spec: crate::wave_executor::WaveSlotSpec<'_>,
    ) -> Result<usize, NativeRuntimeChain> {
        self.inner.push_task(audio, spec)
    }

    fn execute_staged(&mut self) {
        self.inner.execute_staged();
    }

    fn reclaim_task(
        &mut self,
        slot: usize,
        audio_out: &mut [Frame],
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        self.inner.reclaim_task(slot, audio_out)
    }

    fn finish_wave(&mut self) {
        self.inner.finish_wave();
    }
}

fn build_pipelined_compensated_revision(
    frames: usize,
) -> (Arc<PreparedRevision>, Vec<TrackId>, ReturnId, ReturnId) {
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 32).unwrap();
    let Created::ReturnTrack(ret_a) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "ret-reverb".into(),
        }))
        .unwrap()
    else {
        panic!("expected return track");
    };
    let Created::ReturnTrack(ret_b) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "ret-delay".into(),
        }))
        .unwrap()
    else {
        panic!("expected return track");
    };
    // Exercise both tap positions across wide blocks and the narrow fallback.
    editor
        .execute(Command::from(
            hex_project::TrackCommand::SetReturnPreFader {
                return_track: ret_a,
                pre_fader: true,
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: ret_a,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.reverb"))
                    .unwrap(),
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: ret_b,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.delay"))
                    .unwrap(),
            },
        ))
        .unwrap();
    for dev in ["hex.compressor", "hex.limiter"] {
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: crate::default_native_device_state(DeviceTypeId::from_static(dev))
                        .unwrap(),
                },
            ))
            .unwrap();
    }
    let mut media = std::collections::BTreeMap::new();
    let mut tracks = Vec::new();
    let chains = ["hex.overdrive", "hex.eq8", "hex.compressor", "hex.filter"];
    for (i, dev) in chains.iter().enumerate() {
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: format!("pipe-track-{i}"),
                    path: format!("pipe-track-{i}.wav").into(),
                    source_sample_rate: 48_000,
                    source_frames: frames as u64,
                    playback_frames: frames as u64,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("expected imported track");
        };
        let samples: Vec<Frame> = (0..frames)
            .map(|n| {
                let v = ((n as f32) * (0.015 + i as f32 * 0.007)).sin() * 0.2;
                [v, -v * 0.75]
            })
            .collect();
        media.insert(asset, crate::Audio::new(48_000, samples).unwrap());
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static(dev)).unwrap(),
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track,
                return_track: if i % 2 == 0 { ret_a } else { ret_b },
                gain: 0.25,
            }))
            .unwrap();
        tracks.push(track);
    }
    let revision = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &media,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    (revision, tracks, ret_a, ret_b)
}

#[test]
fn pipelined_compensated_blocks_match_serial_bit_exact_main_and_capture() {
    let total_frames = 2560;
    let (revision, tracks, ret_a, ret_b) = build_pipelined_compensated_revision(total_frames);
    let mut serial = SessionPlayback::new_linear_arrangement_export(Arc::clone(&revision)).unwrap();
    let mut pipelined =
        SessionPlayback::new_linear_arrangement_export(Arc::clone(&revision)).unwrap();
    serial.apply(SessionPlaybackCommand::Play).unwrap();
    pipelined.apply(SessionPlaybackCommand::Play).unwrap();
    assert_eq!(pipelined.max_pipelined_wave_tasks(), 7);

    // Warm up past the full compensation horizon (Limiter lookahead + Overdrive = >256 frames)
    // identically on both runtimes so the 6-block span starts in steady-state pipelining.
    let mut warm_s = [[0.0; 2]; 512];
    let mut warm_p = [[0.0; 2]; 512];
    serial.render(&mut warm_s).unwrap();
    pipelined.render(&mut warm_p).unwrap();

    // Render 6 x 256 = 1536 frames in one call, exercising prologue, steady-state
    // Tracks||Returns||Main waves, and epilogue drain with OutputCapture.
    const SPAN: usize = 6 * 256;
    let ids = [
        crate::OutputCaptureId::Track(tracks[0]),
        crate::OutputCaptureId::Track(tracks[2]),
        crate::OutputCaptureId::Return(ret_a),
        crate::OutputCaptureId::Return(ret_b),
    ];
    let plan_s = serial.output_capture_plan(&ids, SPAN).unwrap();
    let plan_p = pipelined.output_capture_plan(&ids, SPAN).unwrap();

    let mut main_s = vec![[0.0; 2]; SPAN];
    let mut main_p = vec![[0.0; 2]; SPAN];
    let mut cap_bufs_s = vec![vec![[0.0; 2]; SPAN]; ids.len()];
    let mut cap_bufs_p = vec![vec![[0.0; 2]; SPAN]; ids.len()];
    let mut slices_s: Vec<&mut [Frame]> = cap_bufs_s.iter_mut().map(Vec::as_mut_slice).collect();
    let mut slices_p: Vec<&mut [Frame]> = cap_bufs_p.iter_mut().map(Vec::as_mut_slice).collect();
    let mut cap_s = crate::OutputCapture::new(&plan_s, &mut slices_s);
    let mut cap_p = crate::OutputCapture::new(&plan_p, &mut slices_p);
    let mut exec = PipelinedCountingWaveExecutor::new(3, 16);

    serial.render_with_capture(&mut main_s, &mut cap_s).unwrap();
    pipelined
        .render_with_capture_and_wave(&mut main_p, &mut cap_p, Some(&mut exec))
        .unwrap();

    // 6 blocks + 2 drain steps = 8 waves total (instead of 12 separate Track/Return waves).
    assert_eq!(exec.inner.waves_started, 8);
    assert_eq!(exec.inner.waves_finished, 8);
    assert_eq!(exec.inner.tasks_pushed, exec.inner.tasks_reclaimed);
    assert_eq!(exec.inner.tasks_pushed, 6 * 7);

    for (i, (a, b)) in main_p.iter().zip(&main_s).enumerate() {
        assert_eq!(
            a.map(f32::to_bits),
            b.map(f32::to_bits),
            "main frame {i} diverged"
        );
    }
    for idx in 0..ids.len() {
        for (i, (a, b)) in cap_p
            .output(idx)
            .unwrap()
            .iter()
            .zip(cap_s.output(idx).unwrap())
            .enumerate()
        {
            assert_eq!(
                a.map(f32::to_bits),
                b.map(f32::to_bits),
                "capture {idx} frame {i} diverged"
            );
        }
    }
}

#[test]
fn pipelined_compensated_blocks_reclaim_chains_on_capture_error() {
    let total_frames = 2560;
    let (revision, tracks, _, _) = build_pipelined_compensated_revision(total_frames);
    let mut serial = SessionPlayback::new_linear_arrangement_export(Arc::clone(&revision)).unwrap();
    let mut pipelined =
        SessionPlayback::new_linear_arrangement_export(Arc::clone(&revision)).unwrap();
    serial.apply(SessionPlaybackCommand::Play).unwrap();
    pipelined.apply(SessionPlaybackCommand::Play).unwrap();

    let mut warm_s = [[0.0; 2]; 512];
    let mut warm_p = [[0.0; 2]; 512];
    serial.render(&mut warm_s).unwrap();
    pipelined.render(&mut warm_p).unwrap();

    let mut fail_cap = FailingTrackCapture {
        fail_track: tracks[0],
        failed: false,
    };
    let mut exec = PipelinedCountingWaveExecutor::new(3, 16);
    let mut failed_out = vec![[1.0; 2]; 4 * 256];
    let err = pipelined.render_internal_with_foreign_and_wave::<dyn MediaPages>(
        &mut failed_out,
        None,
        super::dispatch::RenderHost {
            observer: None,
            capture: Some(&mut fail_cap),
            foreign: &mut hex_lattice::foreign::RefuseForeign,
            wave: Some(&mut exec),
        },
        None,
    );
    assert!(err.is_err());
    assert!(fail_cap.failed);
    assert_eq!(exec.inner.waves_started, exec.inner.waves_finished);
    assert_eq!(exec.inner.tasks_pushed, exec.inner.tasks_reclaimed);
    assert!(failed_out.iter().all(|f| *f == [0.0; 2]));

    // Every chain was reclaimed and transactional state rolled back cleanly.
    let mut ok_s = vec![[0.0; 2]; 256];
    let mut ok_p = vec![[0.0; 2]; 256];
    serial.render(&mut ok_s).unwrap();
    pipelined.render(&mut ok_p).unwrap();
    for (i, (a, b)) in ok_p.iter().zip(&ok_s).enumerate() {
        assert_eq!(
            a.map(f32::to_bits),
            b.map(f32::to_bits),
            "post-rollback frame {i} diverged"
        );
    }
}

#[test]
fn wide_pipelined_compensated_blocks_match_serial_and_fallback_at_clip_end() {
    use crate::wave_executor::OFFLINE_WIDE_WAVE_FRAMES;

    // Clips end mid-batch (after 3 full wide blocks + 400 frames past warmup) so a single
    // wide render call exercises:
    // 1) 3 full wide (`OFFLINE_WIDE_WAVE_FRAMES`) pipelined blocks,
    // 2) clean pre-edge mid-batch drain when clips end inside wide block 4, and
    // 3) 256-frame + tail fallback across the clip boundary and trailing silence.
    let warmup_frames = 512;
    let clip_frames = warmup_frames + 3 * OFFLINE_WIDE_WAVE_FRAMES + 400;
    let span = 4 * OFFLINE_WIDE_WAVE_FRAMES + 300;
    let (revision, tracks, ret_a, ret_b) = build_pipelined_compensated_revision(clip_frames);

    let mut serial = SessionPlayback::new_linear_arrangement_export(Arc::clone(&revision)).unwrap();
    let mut wide = SessionPlayback::new_linear_arrangement_export(Arc::clone(&revision)).unwrap();
    serial.apply(SessionPlaybackCommand::Play).unwrap();
    wide.apply(SessionPlaybackCommand::Play).unwrap();
    serial.enable_offline_direct_commit();
    wide.enable_offline_direct_commit();

    let mut warm_s = vec![[0.0; 2]; warmup_frames];
    let mut warm_w = vec![[0.0; 2]; warmup_frames];
    serial.render(&mut warm_s).unwrap();
    wide.render(&mut warm_w).unwrap();

    let ids = [
        crate::OutputCaptureId::Track(tracks[0]),
        crate::OutputCaptureId::Track(tracks[2]),
        crate::OutputCaptureId::Return(ret_a),
        crate::OutputCaptureId::Return(ret_b),
    ];
    let plan_s = serial.output_capture_plan(&ids, span).unwrap();
    let plan_w = wide.output_capture_plan(&ids, span).unwrap();

    let mut main_s = vec![[0.0; 2]; span];
    let mut main_w = vec![[0.0; 2]; span];
    let mut cap_bufs_s = vec![vec![[0.0; 2]; span]; ids.len()];
    let mut cap_bufs_w = vec![vec![[0.0; 2]; span]; ids.len()];
    let mut slices_s: Vec<&mut [Frame]> = cap_bufs_s.iter_mut().map(Vec::as_mut_slice).collect();
    let mut slices_w: Vec<&mut [Frame]> = cap_bufs_w.iter_mut().map(Vec::as_mut_slice).collect();
    let mut cap_s = crate::OutputCapture::new(&plan_s, &mut slices_s);
    let mut cap_w = crate::OutputCapture::new(&plan_w, &mut slices_w);
    let mut exec = PipelinedCountingWaveExecutor::new_wide(3, 16, OFFLINE_WIDE_WAVE_FRAMES);

    serial.render_with_capture(&mut main_s, &mut cap_s).unwrap();
    wide.render_with_capture_and_wave(&mut main_w, &mut cap_w, Some(&mut exec))
        .unwrap();

    // 3 wide blocks -> 5 waves (3 + 2 drain), then the remaining 1324 frames fall back to
    // 5 x 256-frame pipelined blocks (7 waves) + 44-frame tail (2 waves) = 14 waves total
    // (vs 20+ waves without wide blocks).
    assert_eq!(exec.inner.waves_started, exec.inner.waves_finished);
    assert_eq!(exec.inner.tasks_pushed, exec.inner.tasks_reclaimed);
    assert!(
        exec.inner.waves_started <= 16,
        "expected wide waves to cut total wave count, got {}",
        exec.inner.waves_started
    );

    for (i, (a, b)) in main_w.iter().zip(&main_s).enumerate() {
        assert_eq!(
            a.map(f32::to_bits),
            b.map(f32::to_bits),
            "wide main frame {i} diverged"
        );
    }
    for idx in 0..ids.len() {
        for (i, (a, b)) in cap_w
            .output(idx)
            .unwrap()
            .iter()
            .zip(cap_s.output(idx).unwrap())
            .enumerate()
        {
            assert_eq!(
                a.map(f32::to_bits),
                b.map(f32::to_bits),
                "wide capture {idx} frame {i} diverged"
            );
        }
    }
}

#[test]
fn scene_beyond_wave_capacity_renders_last_track_and_capture() {
    let mut f = fixture(
        &[&[] as &[u32]; crate::wave_executor::MAX_WAVE_TASKS + 1],
        32,
    );
    let track = *f.tracks.last().unwrap();
    let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
    for (&id, audio) in &mut f.media {
        if id != asset {
            *audio = crate::Audio::new(48000, vec![[0.; 2]; 32]).unwrap();
        }
    }
    let Created::Scene(scene) = f
        .editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "last".into(),
        }))
        .unwrap()
    else {
        panic!("expected scene")
    };
    f.editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionAudioClip {
                track,
                scene,
                asset,
                name: "last".into(),
                source_start: 0,
                source_end: 32,
            },
        ))
        .unwrap();
    let revision = PreparedRevision::prepare(
        f.editor.project(),
        &f.media,
        Arc::new(crate::SineTable::new()),
        None,
    )
    .unwrap();
    let revision = Arc::new(revision);
    let mut playback = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    playback
        .apply(SessionPlaybackCommand::LaunchScene {
            scene,
            quantization: crate::LaunchQuantization::Immediate,
        })
        .unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut launched = [[0.; 2]; 32];
    playback.render(&mut launched).unwrap();
    assert_eq!(launched[0], [0.25, -0.5]);
    let mut playback = SessionPlayback::new_linear_arrangement_export(revision).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut ids: Vec<_> = f
        .tracks
        .iter()
        .rev()
        .copied()
        .map(crate::OutputCaptureId::Track)
        .collect();
    ids.rotate_right(3);
    let plan = playback.output_capture_plan(&ids, 32).unwrap();
    assert_eq!(plan.ids(), ids);
    let mut main = [[0.; 2]; 32];
    let mut stems = vec![[[0.; 2]; 32]; ids.len()];
    let mut slices: Vec<_> = stems.iter_mut().map(|s| &mut s[..]).collect();
    playback
        .render_with_capture(
            &mut main,
            &mut crate::OutputCapture::new(&plan, &mut slices),
        )
        .unwrap();
    assert_eq!(main[0], [0.25, -0.5]);
    assert_eq!(main, stems[3]);
    assert!(
        stems
            .iter()
            .enumerate()
            .all(|(i, stem)| i == 3 || *stem == [[0.; 2]; 32])
    );
}

#[test]
fn subwave_chunking_executes_waves_above_max_wave_tasks_in_parallel_bit_exact() {
    let track_count = crate::wave_executor::MAX_WAVE_TASKS + 4;
    let specs = vec![&[] as &[u32]; track_count];
    let mut f = fixture(&specs, 512);
    fill_distinct_media(&mut f, 512);
    let tracks = f.tracks.clone();
    insert_utility_on_tracks(&mut f, &tracks);
    // Add one Return bus so compensated wave routing activates.
    let Created::ReturnTrack(ret) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "ret".into(),
        }))
        .unwrap()
    else {
        panic!("expected return track");
    };
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: ret,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.utility"))
                    .unwrap(),
            },
        ))
        .unwrap();

    let revision = Arc::new(
        PreparedRevision::prepare(
            f.editor.project(),
            &f.media,
            Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut serial = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut parallel = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    serial.apply(SessionPlaybackCommand::Play).unwrap();
    parallel.apply(SessionPlaybackCommand::Play).unwrap();

    let mut exec = CountingWaveExecutor::new(4);
    let mut serial_out = vec![[0.0; 2]; 256];
    let mut parallel_out = vec![[0.0; 2]; 256];
    serial.render(&mut serial_out).unwrap();
    parallel
        .render_with_wave_executor(&mut parallel_out, &mut exec)
        .unwrap();

    assert_eq!(
        exec.waves_started, 2,
        "132 tracks must split into 2 parallel sub-waves (128 + 4)"
    );
    assert_eq!(exec.tasks_pushed, track_count);
    assert_eq!(exec.tasks_reclaimed, track_count);
    assert_eq!(exec.waves_finished, 2);
    for (i, (a, b)) in serial_out.iter().zip(&parallel_out).enumerate() {
        assert_eq!(
            a.map(f32::to_bits),
            b.map(f32::to_bits),
            "sub-wave frame {i} diverged"
        );
    }
}

#[test]
fn scalar_automated_tracks_execute_in_parallel_wave_bit_exact() {
    use crate::{
        BorrowedMediaPage, BorrowedScalarPage, ScalarAutomationBinding, ScalarFileIdentity,
        ScalarProjectionIdentity, ScalarSourceKey, ScalarSourceMetadata,
    };
    use hex_lattice_contract::DeviceAutomationTarget;
    use sha2::{Digest, Sha256};

    struct ScalarPages {
        key: ScalarSourceKey,
        values: Vec<f32>,
        coverage: Vec<u64>,
    }
    impl MediaPages for ScalarPages {
        fn page(&mut self, _: crate::StreamSourceKey, _: u64) -> Option<BorrowedMediaPage<'_>> {
            None
        }
        fn request_page(&mut self, _: crate::StreamSourceKey, _: u64) {}
        fn scalar_page(
            &mut self,
            key: ScalarSourceKey,
            page_index: u64,
        ) -> Option<BorrowedScalarPage<'_>> {
            if key != self.key || page_index != 0 {
                return None;
            }
            Some(BorrowedScalarPage {
                key,
                page_index,
                values: &self.values,
                coverage: &self.coverage,
            })
        }
        fn request_scalar_page(&mut self, _: ScalarSourceKey, _: u64) {}
    }

    let mut f = fixture(&[&[] as &[u32]; 8], 512);
    fill_distinct_media(&mut f, 512);
    let tracks = f.tracks.clone();
    insert_utility_on_tracks(&mut f, &tracks);
    let Created::ReturnTrack(ret) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "ret".into(),
        }))
        .unwrap()
    else {
        panic!("expected return track");
    };
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: ret,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.utility"))
                    .unwrap(),
            },
        ))
        .unwrap();

    let device = f.editor.project().track(tracks[0]).unwrap().devices()[0].id();
    let target = DeviceAutomationTarget::HostInputGain;
    let mut hash = Sha256::new();
    hex_project::visit_automation_projection_identity(f.editor.project().tempo_map(), &mut |b| {
        hash.update(b)
    });
    let key = ScalarSourceKey::new(7, 1, 1).unwrap();
    let source = ScalarSourceMetadata::new(
        key,
        crate::ScalarSourceTarget::Device { device, target },
        48_000,
        0,
        512,
        ScalarProjectionIdentity {
            version: hex_project::AUTOMATION_PROJECTION_VERSION,
            fingerprint: hash.finalize().into(),
        },
        ScalarFileIdentity {
            format_version: 2,
            file_bytes: 100,
            terminal_chain: [1; 32],
        },
    )
    .unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare_with_scalar_automation(
            f.editor.project(),
            &f.media,
            Arc::new(crate::SineTable::new()),
            None,
            ScalarAutomationBinding {
                device,
                target,
                source,
            },
        )
        .unwrap(),
    );
    assert!(revision.wave_precompute.track_has_scalar_automation(0));
    assert!(!revision.wave_precompute.track_has_scalar_automation(1));

    let mut values = vec![0.0_f32; 512];
    for (i, v) in values.iter_mut().enumerate() {
        *v = (i as f32 / 511.0).clamp(0.0, 1.0);
    }
    let coverage = vec![u64::MAX; 8];
    let mut serial_pages = ScalarPages {
        key,
        values: values.clone(),
        coverage: coverage.clone(),
    };
    let mut parallel_pages = ScalarPages {
        key,
        values,
        coverage,
    };

    let mut serial = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut parallel = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    serial.apply(SessionPlaybackCommand::Play).unwrap();
    parallel.apply(SessionPlaybackCommand::Play).unwrap();

    let mut exec = CountingWaveExecutor::new(4);
    let mut serial_out = vec![[0.0; 2]; 256];
    let mut parallel_out = vec![[0.0; 2]; 256];
    serial
        .render_with_pages(&mut serial_out, &mut serial_pages)
        .unwrap();
    parallel
        .render_with_pages_and_signal_observers_and_wave(
            &mut parallel_out,
            &mut parallel_pages,
            None,
            None,
            Some(&mut exec),
        )
        .unwrap();

    assert_eq!(exec.waves_started, 1);
    assert_eq!(
        exec.tasks_pushed, 8,
        "all 8 tracks including scalar-automated track 0 must execute in parallel"
    );
    for (i, (a, b)) in serial_out.iter().zip(&parallel_out).enumerate() {
        assert_eq!(
            a.map(f32::to_bits),
            b.map(f32::to_bits),
            "scalar automated wave frame {i} diverged"
        );
    }
}

#[test]
fn active_parameter_drag_disqualifies_only_dragged_owner_and_matches_serial() {
    use hex_lattice::{NativeTransientOperation, NativeTransientValue};
    use hex_lattice_contract::{DeviceAutomationTarget, HostGain};

    let mut f = fixture(&[&[] as &[u32]; 8], 512);
    fill_distinct_media(&mut f, 512);
    let tracks = f.tracks.clone();
    insert_utility_on_tracks(&mut f, &tracks);
    let Created::ReturnTrack(ret) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "ret".into(),
        }))
        .unwrap()
    else {
        panic!("expected return track");
    };
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: ret,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.utility"))
                    .unwrap(),
            },
        ))
        .unwrap();

    let device = f.editor.project().track(tracks[0]).unwrap().devices()[0].id();
    let target = DeviceAutomationTarget::HostInputGain;
    let revision = Arc::new(
        PreparedRevision::prepare_for_native_parameter_input(
            f.editor.project(),
            &f.media,
            Arc::new(crate::SineTable::new()),
            None,
            device,
            target,
        )
        .unwrap(),
    );

    let mut serial = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut parallel = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    serial.apply(SessionPlaybackCommand::Play).unwrap();
    parallel.apply(SessionPlaybackCommand::Play).unwrap();

    let operation = NativeTransientOperation::Set(NativeTransientValue::HostInputGain(
        HostGain::from_db(-6.0).unwrap(),
    ));
    serial.set_native_parameter_input(operation).unwrap();
    parallel.set_native_parameter_input(operation).unwrap();

    let mut exec = CountingWaveExecutor::new(4);
    let mut serial_out = vec![[0.0; 2]; 256];
    let mut parallel_out = vec![[0.0; 2]; 256];
    serial.render(&mut serial_out).unwrap();
    parallel
        .render_with_wave_executor(&mut parallel_out, &mut exec)
        .unwrap();

    assert_eq!(exec.waves_started, 1);
    assert_eq!(
        exec.tasks_pushed, 7,
        "only dragged track 0 should run inline; unaffected tracks 1..8 must stay parallel"
    );
    let serial_receipt = serial.take_native_parameter_application().unwrap();
    let parallel_receipt = parallel.take_native_parameter_application().unwrap();
    assert_eq!(serial_receipt, parallel_receipt);
    assert_eq!(serial_receipt.operation, operation);
    for (i, (a, b)) in serial_out.iter().zip(&parallel_out).enumerate() {
        assert_eq!(
            a.map(f32::to_bits),
            b.map(f32::to_bits),
            "dragged wave frame {i} diverged"
        );
    }
}

#[test]
fn observer_on_single_track_preserves_passthrough_for_unaffected_tracks_during_warmup() {
    use crate::session_playback::render::compensated::ResidentRoute;

    let mut f = fixture(&[&[8], &[], &[], &[]], 64);
    fill_distinct_media(&mut f, 64);
    let tracks = f.tracks.clone();
    let _ = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&tracks[..2]).unwrap(),
            name: "g".into(),
        }))
        .unwrap();
    let revision = crate::signal_graph::tests::prepare(&f).unwrap();
    let mut playback = SessionPlayback::new(revision).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    playback.render(&mut [[0.0; 2]; 1]).unwrap();
    assert!(playback.compensation.is_some());

    // Observe only track 2; track 3 (also a dry leaf) must remain Passthrough.
    let observed_owner = ProcessorChainOwner::Track(tracks[2].value());
    let filtered = FilteredNodeSignalObserver::for_owner(
        observed_owner,
        |_: PostNodeIdentity, _: NodeSignalPhase, _: usize, _: &[Frame]| {},
    );
    let observer: &crate::NodeSignalObserver<'_> = &filtered;

    let mut passthrough = [ResidentRoute::Scalar; MAX_TRACKS];
    playback.classify_resident_passthrough_tracks(
        &[true; MAX_TRACKS],
        Some(observer),
        false,
        &mut passthrough,
    );
    let track2_idx = playback
        .revision
        .arrangement()
        .tracks()
        .iter()
        .position(|t| t.canonical_track_id() == Some(tracks[2]))
        .unwrap();
    let track3_idx = playback
        .revision
        .arrangement()
        .tracks()
        .iter()
        .position(|t| t.canonical_track_id() == Some(tracks[3]))
        .unwrap();
    assert!(
        passthrough[track2_idx] == ResidentRoute::Scalar,
        "observed track must stay scalar"
    );
    assert!(
        passthrough[track3_idx] == ResidentRoute::Passthrough,
        "unaffected track must retain passthrough during warmup"
    );
}

#[test]
fn pipelined_wave_keeps_unobserved_tracks_parallel_and_matches_serial_with_track_observer() {
    let (revision, tracks, _, _) = build_pipelined_compensated_revision(2560);
    let mut pipelined = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut serial = SessionPlayback::new(revision).unwrap();
    pipelined.apply(SessionPlaybackCommand::Play).unwrap();
    serial.apply(SessionPlaybackCommand::Play).unwrap();

    // Warm up PDC history beyond horizon so pure_uniform_history qualifies for pipelined wave.
    let mut warm_p = vec![[0.0; 2]; 512];
    let mut warm_s = vec![[0.0; 2]; 512];
    pipelined.render(&mut warm_p).unwrap();
    serial.render(&mut warm_s).unwrap();
    assert_eq!(warm_p, warm_s);

    // Render 4 consecutive 256-frame blocks (1024 frames >= 3 * 256) with track 1 (hex.eq8) observed.
    let observed_owner = ProcessorChainOwner::Track(tracks[1].value());
    let mut pipe_in = vec![[0.0; 2]; 1024];
    let mut pipe_out = vec![[0.0; 2]; 1024];
    let mut ser_in = vec![[0.0; 2]; 1024];
    let mut ser_out = vec![[0.0; 2]; 1024];
    let mut pipe_observer = FilteredNodeSignalObserver::for_owner(
        observed_owner,
        |id: PostNodeIdentity, phase: NodeSignalPhase, offset: usize, frames: &[Frame]| {
            if id.owner == observed_owner {
                match phase {
                    NodeSignalPhase::Input => {
                        pipe_in[offset..offset + frames.len()].copy_from_slice(frames);
                    }
                    NodeSignalPhase::Output => {
                        pipe_out[offset..offset + frames.len()].copy_from_slice(frames);
                    }
                }
            }
        },
    );
    let mut ser_observer = FilteredNodeSignalObserver::for_owner(
        observed_owner,
        |id: PostNodeIdentity, phase: NodeSignalPhase, offset: usize, frames: &[Frame]| {
            if id.owner == observed_owner {
                match phase {
                    NodeSignalPhase::Input => {
                        ser_in[offset..offset + frames.len()].copy_from_slice(frames);
                    }
                    NodeSignalPhase::Output => {
                        ser_out[offset..offset + frames.len()].copy_from_slice(frames);
                    }
                }
            }
        },
    );

    let mut exec = PipelinedCountingWaveExecutor::new(3, 16);
    let mut actual = vec![[0.0; 2]; 1024];
    let mut expected = vec![[0.0; 2]; 1024];
    pipelined
        .render_internal_borrowed::<dyn MediaPages>(
            &mut actual,
            None,
            super::dispatch::RenderHost {
                observer: Some(&mut pipe_observer),
                capture: None,
                foreign: &mut hex_lattice::foreign::RefuseForeign,
                wave: Some(&mut exec),
            },
            RenderBlockInputs {
                sources: None,
                live_audio: None,
                pending_monitor_pcm: false,
            },
        )
        .unwrap();
    serial
        .render_internal_borrowed::<dyn MediaPages>(
            &mut expected,
            None,
            super::dispatch::RenderHost {
                observer: Some(&mut ser_observer),
                capture: None,
                foreign: &mut hex_lattice::foreign::RefuseForeign,
                wave: None,
            },
            RenderBlockInputs {
                sources: None,
                live_audio: None,
                pending_monitor_pcm: false,
            },
        )
        .unwrap();

    // 4 blocks with 2 returns (main_lag = 2) => 6 pipelined waves.
    // Each of the 4 blocks stages 3 unobserved tracks + 2 returns + 1 main = 6 tasks => 24 total.
    assert_eq!(exec.inner.waves_started, 6);
    assert_eq!(exec.inner.waves_finished, 6);
    assert_eq!(exec.inner.tasks_pushed, 24);
    assert_eq!(exec.inner.tasks_reclaimed, 24);

    for (i, (a, b)) in actual.iter().zip(&expected).enumerate() {
        assert_eq!(
            a.map(f32::to_bits),
            b.map(f32::to_bits),
            "pipelined observed frame {i} diverged"
        );
    }
    assert_eq!(
        pipe_in, ser_in,
        "observed track Input tap must be bit-exact"
    );
    assert_eq!(
        pipe_out, ser_out,
        "observed track Output tap must be bit-exact"
    );
    assert!(
        pipe_out.iter().any(|f| f[0].abs() > 1e-4),
        "observed track must carry audible signal"
    );
}

#[test]
fn pipelined_wave_reclaims_all_chains_when_observed_inline_track_fails() {
    let (revision, tracks, _, _) = build_pipelined_compensated_revision(2560);
    let mut playback = SessionPlayback::new(revision).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut warm = vec![[0.0; 2]; 512];
    playback.render(&mut warm).unwrap();

    let fail_track = tracks[1];
    let mut observer = FilteredNodeSignalObserver::for_owner(
        ProcessorChainOwner::Track(fail_track.value()),
        |_, _, _, _| {},
    );
    let mut capture = FailingTrackCapture {
        fail_track,
        failed: false,
    };
    let mut exec = PipelinedCountingWaveExecutor::new(3, 16);
    let mut out = vec![[0.0; 2]; 1024];
    let res = playback.render_internal_borrowed::<dyn MediaPages>(
        &mut out,
        None,
        super::dispatch::RenderHost {
            observer: Some(&mut observer),
            capture: Some(&mut capture),
            foreign: &mut hex_lattice::foreign::RefuseForeign,
            wave: Some(&mut exec),
        },
        RenderBlockInputs {
            sources: None,
            live_audio: None,
            pending_monitor_pcm: false,
        },
    );
    assert_eq!(res, Err(SessionPlaybackError::DeviceRuntime));
    assert!(capture.failed);
    assert_eq!(exec.inner.waves_started, 1);
    assert_eq!(exec.inner.waves_finished, 1);
    assert_eq!(exec.inner.tasks_pushed, 3);
    assert_eq!(exec.inner.tasks_reclaimed, 3);
    for (index, chain) in playback.device_chains.iter().enumerate() {
        assert_eq!(chain.len(), 1, "track {index} chain must be reclaimed");
    }
    for (index, chain) in playback.return_chains.iter().enumerate() {
        assert_eq!(chain.len(), 1, "return {index} chain must be reclaimed");
    }
    assert_eq!(playback.main_chain.len(), 2, "main chain must be reclaimed");
}

struct TestHybridForeignEffect {
    latency: u32,
}

impl hex_lattice_contract::NativeDeviceMetadata for TestHybridForeignEffect {
    fn type_id(&self) -> DeviceTypeId {
        DeviceTypeId::from_static("hex.vst3")
    }

    fn state_version(&self) -> u32 {
        1
    }

    fn descriptors(&self) -> &'static [hex_lattice_contract::ParameterDescriptor] {
        &[]
    }

    fn default_state(
        &self,
    ) -> Result<hex_lattice_contract::NativeDeviceState, DeviceContractError> {
        hex_lattice_contract::NativeDeviceState::new(self.type_id(), 1, vec![19])
            .map_err(|_| DeviceContractError::MalformedState)
    }

    fn migrate_state(
        &self,
        value: &hex_lattice_contract::NativeDeviceState,
    ) -> Result<hex_lattice_contract::NativeDeviceState, DeviceContractError> {
        Ok(value.clone())
    }

    fn read_parameter(
        &self,
        _value: &hex_lattice_contract::NativeDeviceState,
        _id: hex_lattice_contract::ParameterId,
    ) -> Result<hex_lattice_contract::ParameterValue, DeviceContractError> {
        Err(DeviceContractError::UnknownParameter)
    }

    fn patch_parameter(
        &self,
        _value: &hex_lattice_contract::NativeDeviceState,
        _id: hex_lattice_contract::ParameterId,
        _parameter: hex_lattice_contract::ParameterValue,
    ) -> Result<hex_lattice_contract::NativeDeviceState, DeviceContractError> {
        Err(DeviceContractError::UnknownParameter)
    }
}

impl hex_lattice::NativeDeviceDefinition for TestHybridForeignEffect {
    fn prepare_matrix(
        &self,
        _value: &hex_lattice_contract::NativeDeviceState,
    ) -> Result<hex_lattice::StereoMatrix, DeviceContractError> {
        Ok(hex_lattice::StereoMatrix::identity())
    }

    fn prepare_instance_runtime_factory(
        &self,
        identity: hex_lattice::ProcessorInstanceIdentity,
        _value: &hex_lattice_contract::NativeDeviceState,
        _context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Option<hex_lattice::PreparedProcessorFactory>, DeviceContractError> {
        let prepared = hex_lattice::foreign::PreparedForeignProcessor::new(16, self.latency, 64)?
            .with_output_tail(hex_lattice::OutputTail::Finite {
                max_tail_frames: u64::from(self.latency) + 64,
            })
            .with_binding(hex_lattice_contract::ForeignProcessorBinding {
                root: 1,
                instance: identity.device_id(),
                graph: 1,
                epoch: 1,
            })?;
        Ok(Some(hex_lattice::PreparedProcessorFactory::Foreign(
            prepared,
        )))
    }
}

struct ScaleForeignProcessors {
    fail_on_call: Option<usize>,
    calls: usize,
    max_segment_len: usize,
}

impl ScaleForeignProcessors {
    fn new() -> Self {
        Self {
            fail_on_call: None,
            calls: 0,
            max_segment_len: 0,
        }
    }
}

impl hex_lattice::foreign::ForeignProcessors for ScaleForeignProcessors {
    fn process_segment(
        &mut self,
        node: hex_lattice::foreign::ForeignProcessorNode<'_>,
        _offset: usize,
        frames: &mut [Frame],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.calls += 1;
        self.max_segment_len = self.max_segment_len.max(frames.len());
        if self.fail_on_call == Some(self.calls) {
            return Err(DeviceContractError::ForeignProcessingUnavailable);
        }
        let tag = (node.device_id % 7) as f32;
        let l_gain = 0.65 + 0.05 * tag;
        let r_gain = 0.85 - 0.04 * tag;
        for frame in frames.iter_mut() {
            *frame = [frame[0] * l_gain + 0.002 * tag, frame[1] * r_gain];
        }
        Ok(())
    }

    fn reject_callback(&mut self) {}
}

fn prepare_hybrid_registry_revision(
    f: &crate::signal_graph::tests::Fixture,
    latency: u32,
) -> Arc<PreparedRevision> {
    let foreign = TestHybridForeignEffect { latency };
    let filter = &hex_devices::filter::DEFINITION;
    let delay = &hex_devices::delay::DEFINITION;
    let definitions: [&dyn hex_lattice::NativeDeviceDefinition; 3] = [&foreign, filter, delay];
    let registry = hex_lattice::NativeDeviceRegistry::new(&definitions).unwrap();
    Arc::new(
        PreparedRevision::prepare_with_effect_registry(
            f.editor.project(),
            &f.media,
            Arc::new(crate::SineTable::new()),
            None,
            &registry,
        )
        .unwrap(),
    )
}

#[test]
fn hybrid_tracks_with_foreign_and_native_stages_execute_in_parallel_bit_exact() {
    let mut f = fixture(&[&[] as &[u32]; 5], 1024);
    fill_distinct_media(&mut f, 1024);
    let tracks = f.tracks.clone();
    let filter =
        || crate::default_native_device_state(DeviceTypeId::from_static("hex.filter")).unwrap();
    let delay =
        || crate::default_native_device_state(DeviceTypeId::from_static("hex.delay")).unwrap();
    let vst3 = || {
        hex_lattice_contract::NativeDeviceState::new(
            DeviceTypeId::from_static("hex.vst3"),
            1,
            vec![19],
        )
        .unwrap()
    };
    let insert = |f: &mut crate::signal_graph::tests::Fixture,
                  track: TrackId,
                  state: hex_lattice_contract::NativeDeviceState| {
        f.editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))
            .unwrap();
    };
    // Track 0: [Native, Foreign, Native] (2 native passes)
    insert(&mut f, tracks[0], filter());
    insert(&mut f, tracks[0], vst3());
    insert(&mut f, tracks[0], delay());
    // Track 1: [Foreign, Native] (leading foreign, then parallel native)
    insert(&mut f, tracks[1], vst3());
    insert(&mut f, tracks[1], delay());
    // Track 2: [Native, Foreign] (parallel native, then trailing foreign)
    insert(&mut f, tracks[2], delay());
    insert(&mut f, tracks[2], vst3());
    // Track 3: [Native, Native] (pure native sibling in same wave)
    insert(&mut f, tracks[3], filter());
    insert(&mut f, tracks[3], delay());
    // Track 4: [Foreign] (pure foreign sibling runs inline)
    insert(&mut f, tracks[4], vst3());

    let revision = prepare_hybrid_registry_revision(&f, 32);
    assert!(revision.wave_precompute.track_hybrid_eligible(0));
    assert!(revision.wave_precompute.track_hybrid_eligible(1));
    assert!(revision.wave_precompute.track_hybrid_eligible(2));
    assert!(revision.wave_precompute.track_static_eligible(3));
    assert!(!revision.wave_precompute.track_hybrid_eligible(4));
    assert!(!revision.wave_precompute.track_static_eligible(4));

    let mut serial = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut parallel = SessionPlayback::new(revision).unwrap();
    serial.apply(SessionPlaybackCommand::Play).unwrap();
    parallel.apply(SessionPlaybackCommand::Play).unwrap();

    let mut serial_foreign = ScaleForeignProcessors::new();
    let mut parallel_foreign = ScaleForeignProcessors::new();
    let mut exec = CountingWaveExecutor::new(4);

    // Require work on the first callback as well as after the 96-frame horizon.
    for (block, frames) in [128, 256, 256].into_iter().enumerate() {
        let before = exec.tasks_pushed;
        let mut s_out = vec![[0.0; 2]; frames];
        let mut p_out = vec![[0.0; 2]; frames];
        serial
            .render_internal_borrowed::<dyn MediaPages>(
                &mut s_out,
                None,
                super::dispatch::RenderHost {
                    observer: None,
                    capture: None,
                    foreign: &mut serial_foreign,
                    wave: None,
                },
                RenderBlockInputs {
                    sources: None,
                    live_audio: None,
                    pending_monitor_pcm: false,
                },
            )
            .unwrap();
        parallel
            .render_internal_borrowed::<dyn MediaPages>(
                &mut p_out,
                None,
                super::dispatch::RenderHost {
                    observer: None,
                    capture: None,
                    foreign: &mut parallel_foreign,
                    wave: Some(&mut exec),
                },
                RenderBlockInputs {
                    sources: None,
                    live_audio: None,
                    pending_monitor_pcm: false,
                },
            )
            .unwrap();
        for (i, (a, b)) in s_out.iter().zip(&p_out).enumerate() {
            assert_eq!(
                a.map(f32::to_bits),
                b.map(f32::to_bits),
                "hybrid track wave diverged at block {block} frame {i}"
            );
        }
        // Tracks 0 through 3 each have a native run ready on the first pass.
        assert!(
            exec.tasks_pushed - before >= 4,
            "expected four parallel native runs at block {block}, got {}",
            exec.tasks_pushed - before
        );
    }

    assert!(exec.waves_started >= 3);
    assert_eq!(exec.waves_started, exec.waves_finished);
    assert_eq!(exec.tasks_pushed, exec.tasks_reclaimed);
    assert!(parallel_foreign.calls > 0);
}

#[test]
fn hybrid_returns_with_foreign_and_native_stages_execute_in_parallel_bit_exact() {
    let mut f = fixture(&[&[] as &[u32]; 1], 1024);
    fill_distinct_media(&mut f, 1024);
    let source_track = f.tracks[0];
    let filter =
        || crate::default_native_device_state(DeviceTypeId::from_static("hex.filter")).unwrap();
    let delay =
        || crate::default_native_device_state(DeviceTypeId::from_static("hex.delay")).unwrap();
    let vst3 = || {
        hex_lattice_contract::NativeDeviceState::new(
            DeviceTypeId::from_static("hex.vst3"),
            1,
            vec![19],
        )
        .unwrap()
    };

    let mut returns = Vec::new();
    for i in 0..4 {
        let Created::ReturnTrack(ret) = f
            .editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: format!("ret-{i}"),
            }))
            .unwrap()
        else {
            panic!("expected return track");
        };
        f.editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track: source_track,
                return_track: ret,
                gain: 0.5,
            }))
            .unwrap();
        returns.push(ret);
    }
    let insert_ret = |f: &mut crate::signal_graph::tests::Fixture,
                      return_track: ReturnId,
                      state: hex_lattice_contract::NativeDeviceState| {
        f.editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track,
                    before: None,
                    state,
                },
            ))
            .unwrap();
    };
    // Return 0: [Native, Foreign]
    insert_ret(&mut f, returns[0], delay());
    insert_ret(&mut f, returns[0], vst3());
    // Return 1: [Foreign, Native]
    insert_ret(&mut f, returns[1], vst3());
    insert_ret(&mut f, returns[1], delay());
    // Return 2: [Native, Foreign, Native]
    insert_ret(&mut f, returns[2], filter());
    insert_ret(&mut f, returns[2], vst3());
    insert_ret(&mut f, returns[2], delay());
    // Return 3: [Native] (pure native return in same wave)
    insert_ret(&mut f, returns[3], delay());

    let revision = prepare_hybrid_registry_revision(&f, 16);
    assert!(revision.wave_precompute.return_hybrid_eligible(0));
    assert!(revision.wave_precompute.return_hybrid_eligible(1));
    assert!(revision.wave_precompute.return_hybrid_eligible(2));
    assert!(revision.wave_precompute.return_static_eligible(3));

    let mut serial = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut parallel = SessionPlayback::new(revision).unwrap();
    serial.apply(SessionPlaybackCommand::Play).unwrap();
    parallel.apply(SessionPlaybackCommand::Play).unwrap();

    let mut serial_foreign = ScaleForeignProcessors::new();
    let mut parallel_foreign = ScaleForeignProcessors::new();
    let mut exec = CountingWaveExecutor::new(4);

    for block in 0..3 {
        let mut s_out = vec![[0.0; 2]; 256];
        let mut p_out = vec![[0.0; 2]; 256];
        serial
            .render_internal_borrowed::<dyn MediaPages>(
                &mut s_out,
                None,
                super::dispatch::RenderHost {
                    observer: None,
                    capture: None,
                    foreign: &mut serial_foreign,
                    wave: None,
                },
                RenderBlockInputs {
                    sources: None,
                    live_audio: None,
                    pending_monitor_pcm: false,
                },
            )
            .unwrap();
        parallel
            .render_internal_borrowed::<dyn MediaPages>(
                &mut p_out,
                None,
                super::dispatch::RenderHost {
                    observer: None,
                    capture: None,
                    foreign: &mut parallel_foreign,
                    wave: Some(&mut exec),
                },
                RenderBlockInputs {
                    sources: None,
                    live_audio: None,
                    pending_monitor_pcm: false,
                },
            )
            .unwrap();
        for (i, (a, b)) in s_out.iter().zip(&p_out).enumerate() {
            assert_eq!(
                a.map(f32::to_bits),
                b.map(f32::to_bits),
                "hybrid return wave diverged at block {block} frame {i}"
            );
        }
    }

    assert!(
        exec.waves_started >= 2,
        "steady-state hybrid return blocks must execute native runs in parallel waves"
    );
    assert_eq!(exec.waves_started, exec.waves_finished);
    assert_eq!(exec.tasks_pushed, exec.tasks_reclaimed);
    assert!(
        exec.tasks_pushed >= 8,
        "expected >= 8 parallel return native tasks across 2 steady-state blocks, got {}",
        exec.tasks_pushed
    );
}

#[test]
fn hybrid_wave_preserves_all_chains_when_foreign_stage_fails() {
    let mut f = fixture(&[&[] as &[u32]; 4], 1024);
    fill_distinct_media(&mut f, 1024);
    let tracks = f.tracks.clone();
    let filter =
        || crate::default_native_device_state(DeviceTypeId::from_static("hex.filter")).unwrap();
    let vst3 = || {
        hex_lattice_contract::NativeDeviceState::new(
            DeviceTypeId::from_static("hex.vst3"),
            1,
            vec![19],
        )
        .unwrap()
    };
    for &track in &tracks {
        f.editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: filter(),
            }))
            .unwrap();
        f.editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: vst3(),
            }))
            .unwrap();
    }

    let revision = prepare_hybrid_registry_revision(&f, 16);
    let mut playback = SessionPlayback::new(revision).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();

    // Warm up past horizon.
    let mut ok_foreign = ScaleForeignProcessors::new();
    let mut warm = vec![[0.0; 2]; 256];
    playback
        .render_internal_borrowed::<dyn MediaPages>(
            &mut warm,
            None,
            super::dispatch::RenderHost {
                observer: None,
                capture: None,
                foreign: &mut ok_foreign,
                wave: None,
            },
            RenderBlockInputs {
                sources: None,
                live_audio: None,
                pending_monitor_pcm: false,
            },
        )
        .unwrap();

    let mut failing_foreign = ScaleForeignProcessors {
        fail_on_call: Some(2),
        calls: 0,
        max_segment_len: 0,
    };
    let mut exec = CountingWaveExecutor::new(4);
    let mut out = vec![[0.0; 2]; 256];
    let res = playback.render_internal_borrowed::<dyn MediaPages>(
        &mut out,
        None,
        super::dispatch::RenderHost {
            observer: None,
            capture: None,
            foreign: &mut failing_foreign,
            wave: Some(&mut exec),
        },
        RenderBlockInputs {
            sources: None,
            live_audio: None,
            pending_monitor_pcm: false,
        },
    );
    assert!(res.is_err(), "expected foreign error to propagate");
    assert_eq!(exec.waves_started, 1);
    assert_eq!(exec.waves_finished, 1);
    assert_eq!(exec.tasks_pushed, 4);
    assert_eq!(exec.tasks_reclaimed, 4);
    for (index, chain) in playback.device_chains.iter().enumerate() {
        assert_eq!(chain.len(), 2, "track {index} chain must remain intact");
    }
}

#[test]
fn stopped_compensated_monitor_batches_blocks_and_matches_scalar_bit_exact() {
    let mut f = fixture(&[&[] as &[u32]; 4], 1024);
    fill_distinct_media(&mut f, 1024);
    let tracks = f.tracks.clone();
    let filter =
        || crate::default_native_device_state(DeviceTypeId::from_static("hex.filter")).unwrap();
    let delay =
        || crate::default_native_device_state(DeviceTypeId::from_static("hex.delay")).unwrap();
    let vst3 = || {
        hex_lattice_contract::NativeDeviceState::new(
            DeviceTypeId::from_static("hex.vst3"),
            1,
            vec![19],
        )
        .unwrap()
    };
    for &track in &tracks {
        f.editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: filter(),
            }))
            .unwrap();
        f.editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: vst3(),
            }))
            .unwrap();
        f.editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: delay(),
            }))
            .unwrap();
    }
    // Enable live input monitoring on track 0 so stopped monitor carries live signal.
    f.editor
        .execute(Command::from(
            hex_project::RoutingCommand::SetTrackInputMonitoring {
                track: tracks[0],
                mode: hex_project::InputMonitoring::In,
            },
        ))
        .unwrap();

    let revision = prepare_hybrid_registry_revision(&f, 32);
    let mut batched = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut scalar = SessionPlayback::new(revision).unwrap();

    // Feed 128-frame live input blocks while stopped (never started playing).
    let live_frames: Vec<Frame> = (0..128)
        .map(|i| {
            let t = i as f32 * 0.11;
            [t.sin() * 0.3, t.cos() * 0.25]
        })
        .collect();
    let live_audio = Some(LiveTrackAudio {
        track: tracks[0],
        frames: &live_frames,
    });

    let mut batched_foreign = ScaleForeignProcessors::new();
    let mut scalar_foreign = ScaleForeignProcessors::new();
    let mut exec = CountingWaveExecutor::new(4);

    // Block 0 warms up the stopped stamp streak past the 96-frame PDC horizon;
    // blocks 1 and 2 must run as full 128-frame batched monitor blocks with parallel waves.
    for block in 0..3 {
        if block == 1 {
            batched_foreign.calls = 0;
            batched_foreign.max_segment_len = 0;
        }
        let mut batched_out = vec![[0.0; 2]; 128];
        batched
            .render_internal_borrowed::<dyn MediaPages>(
                &mut batched_out,
                None,
                super::dispatch::RenderHost {
                    observer: None,
                    capture: None,
                    foreign: &mut batched_foreign,
                    wave: Some(&mut exec),
                },
                RenderBlockInputs {
                    sources: None,
                    live_audio,
                    pending_monitor_pcm: false,
                },
            )
            .unwrap();

        // Render the exact same 128 frames one sample at a time on `scalar` to force
        // the per-frame `render_compensated_route_frame` kernel for every frame.
        let mut scalar_out = vec![[0.0; 2]; 128];
        for frame_idx in 0..128 {
            let single_live = Some(LiveTrackAudio {
                track: tracks[0],
                frames: &live_frames[frame_idx..frame_idx + 1],
            });
            scalar
                .render_internal_borrowed::<dyn MediaPages>(
                    &mut scalar_out[frame_idx..frame_idx + 1],
                    None,
                    super::dispatch::RenderHost {
                        observer: None,
                        capture: None,
                        foreign: &mut scalar_foreign,
                        wave: None,
                    },
                    RenderBlockInputs {
                        sources: None,
                        live_audio: single_live,
                        pending_monitor_pcm: false,
                    },
                )
                .unwrap();
        }

        for (i, (a, b)) in batched_out.iter().zip(&scalar_out).enumerate() {
            assert_eq!(
                a.map(f32::to_bits),
                b.map(f32::to_bits),
                "stopped compensated monitor diverged at block {block} frame {i}"
            );
        }
    }

    assert_eq!(
        batched_foreign.max_segment_len, 128,
        "steady-state stopped monitor must batch full 128-frame segments"
    );
    // 2 steady-state blocks * 4 tracks * 1 VST3 stage = 8 calls (not 2 * 4 * 128 = 1024!).
    assert_eq!(
        batched_foreign.calls, 8,
        "expected 1 foreign segment call per track per steady-state block"
    );
    assert!(
        exec.waves_started >= 4,
        "steady-state stopped monitor must execute hybrid native runs in parallel waves"
    );
    assert_eq!(exec.waves_started, exec.waves_finished);
    assert_eq!(exec.tasks_pushed, exec.tasks_reclaimed);
}
