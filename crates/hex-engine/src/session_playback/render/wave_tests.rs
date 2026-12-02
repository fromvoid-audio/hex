use super::*;
use crate::signal_graph::tests::fixture;
use crate::wave_executor::{SerialWaveExecutor, WaveClockWindow, WaveExecutor, WaveStageArrival};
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
        owner_index: usize,
        chain: NativeRuntimeChain,
        audio: &[Frame],
        frame_offset: usize,
        stage_start: usize,
        stage_end: usize,
        compensated: bool,
        stage_arrivals: &[WaveStageArrival],
    ) -> Result<usize, NativeRuntimeChain> {
        let slot = self.inner.push_task(
            owner_index,
            chain,
            audio,
            frame_offset,
            stage_start,
            stage_end,
            compensated,
            stage_arrivals,
        )?;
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
            .execute(Command::InsertDevice {
                track,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.utility"))
                    .unwrap(),
            })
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
        Some(&mut observer),
        Some(&mut capture),
        &mut hex_lattice::RefuseForeign,
        RenderBlockInputs {
            sources: None,
            live_audio: None,
            pending_monitor_pcm: false,
        },
        Some(&mut exec),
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
        .execute(Command::GroupTracks {
            tracks: TrackSelectionIds::new(&[tracks[2]]).unwrap(),
            name: "bus".into(),
        })
        .unwrap()
    else {
        panic!("group track")
    };
    f.editor
        .execute(Command::InsertDevice {
            track: group,
            before: None,
            state: crate::default_native_device_state(DeviceTypeId::from_static("hex.saturator"))
                .unwrap(),
        })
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

    // Warm up past compensation horizon so `can_block_compensated_route` is active.
    let mut warmup = [[0.0; 2]; 256];
    playback.render(&mut warmup).unwrap();
    serial.render(&mut warmup).unwrap();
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
        Some(&mut observer),
        Some(&mut capture),
        &mut hex_lattice::RefuseForeign,
        RenderBlockInputs {
            sources: None,
            live_audio: None,
            pending_monitor_pcm: false,
        },
        Some(&mut exec),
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
    let mut parallel = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut serial = SessionPlayback::new(revision).unwrap();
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
            .execute(Command::AddReturnTrack {
                name: format!("ret {i}"),
            })
            .unwrap()
        else {
            panic!("return track")
        };
        rf.editor
            .execute(Command::InsertReturnDevice {
                return_track: bus,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.utility"))
                    .unwrap(),
            })
            .unwrap();
        rf.editor
            .execute(Command::SetReturnSend {
                track: rf.tracks[0],
                return_track: bus,
                gain: 0.25,
            })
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
            .execute(Command::AddReturnTrack {
                name: format!("ret {i}"),
            })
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
            .execute(Command::InsertReturnDevice {
                return_track: bus,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static(dev)).unwrap(),
            })
            .unwrap();
        f.editor
            .execute(Command::SetReturnSend {
                track: tracks[0],
                return_track: bus,
                gain: 0.2,
            })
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
            .execute(Command::ImportPreparedAudioTrack {
                name: format!("cap-track-{i}"),
                path: format!("cap-track-{i}.wav").into(),
                source_sample_rate: 48_000,
                source_frames: 1024,
                playback_frames: 1024,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            })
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
            .execute(Command::InsertDevice {
                track,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static("hex.eq8"))
                    .unwrap(),
            })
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
        owner_index: usize,
        chain: NativeRuntimeChain,
        audio: &[Frame],
        frame_offset: usize,
        stage_start: usize,
        stage_end: usize,
        compensated: bool,
        stage_arrivals: &[WaveStageArrival],
    ) -> Result<usize, NativeRuntimeChain> {
        self.inner.push_task(
            owner_index,
            chain,
            audio,
            frame_offset,
            stage_start,
            stage_end,
            compensated,
            stage_arrivals,
        )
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
        .execute(Command::AddReturnTrack {
            name: "ret-reverb".into(),
        })
        .unwrap()
    else {
        panic!("expected return track");
    };
    let Created::ReturnTrack(ret_b) = editor
        .execute(Command::AddReturnTrack {
            name: "ret-delay".into(),
        })
        .unwrap()
    else {
        panic!("expected return track");
    };
    editor
        .execute(Command::InsertReturnDevice {
            return_track: ret_a,
            before: None,
            state: crate::default_native_device_state(DeviceTypeId::from_static("hex.reverb"))
                .unwrap(),
        })
        .unwrap();
    editor
        .execute(Command::InsertReturnDevice {
            return_track: ret_b,
            before: None,
            state: crate::default_native_device_state(DeviceTypeId::from_static("hex.delay"))
                .unwrap(),
        })
        .unwrap();
    for dev in ["hex.compressor", "hex.limiter"] {
        editor
            .execute(Command::InsertMainDevice {
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static(dev)).unwrap(),
            })
            .unwrap();
    }
    let mut media = std::collections::BTreeMap::new();
    let mut tracks = Vec::new();
    let chains = ["hex.overdrive", "hex.eq8", "hex.compressor", "hex.filter"];
    for (i, dev) in chains.iter().enumerate() {
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::ImportPreparedAudioTrack {
                name: format!("pipe-track-{i}"),
                path: format!("pipe-track-{i}.wav").into(),
                source_sample_rate: 48_000,
                source_frames: frames as u64,
                playback_frames: frames as u64,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            })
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
            .execute(Command::InsertDevice {
                track,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static(dev)).unwrap(),
            })
            .unwrap();
        editor
            .execute(Command::SetReturnSend {
                track,
                return_track: if i % 2 == 0 { ret_a } else { ret_b },
                gain: 0.25,
            })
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
        None,
        Some(&mut fail_cap),
        None,
        &mut hex_lattice::RefuseForeign,
        Some(&mut exec),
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
        .execute(Command::AddScene {
            name: "last".into(),
        })
        .unwrap()
    else {
        panic!("expected scene")
    };
    f.editor
        .execute(Command::CreateSessionAudioClip {
            track,
            scene,
            asset,
            name: "last".into(),
            source_start: 0,
            source_end: 32,
        })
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
