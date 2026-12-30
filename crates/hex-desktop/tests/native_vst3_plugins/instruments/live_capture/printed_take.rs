//! Follow the actual routed tap through Stop, take import, isolated track
//! export and playback with the surviving instrument back at its normal delay.
use super::*;
use hex_session::{
    import_batch_decode::AudioBatchContext,
    service::{ExportControl, ExportSignal},
};

pub(super) fn verify(
    h: &mut ResidentHarness,
    destination: hex_project::TrackId,
    start: u64,
    offset: u64,
    recorded: &[hex_engine::Frame],
) {
    let files = Files::new();
    let path = files.0.join("recording.wav");
    let previous = h.submitted.unwrap().0;
    let control = &mut h.audio.as_mut().unwrap().control;
    control.reclaim_sample_recording();
    control.command(PlaybackCommand::Stop).unwrap();
    h.render_plugin_block();
    h.service.submit(Request::RestoreStoppedPlayback).unwrap();
    let restored = restored_terminal(h);
    assert!(restored.error.is_none(), "{:?}", restored.error);
    let (applied, metadata) = h.applied(previous);

    let mut remaining = recorded;
    hex_export::write_float_wav_new(
        &path,
        restored.state.project.sample_rate(),
        recorded.len() as u64,
        &AtomicBool::new(false),
        |out| {
            let (block, tail) = remaining.split_at(out.len());
            out.copy_from_slice(block);
            remaining = tail;
            Ok(())
        },
    )
    .unwrap();
    assert!(remaining.is_empty());
    let context = AudioBatchContext {
        project_generation: metadata.context.project_generation,
        revision: restored.state.revision,
        active_gesture: false,
    };
    let (request, _) =
        Request::recorded_audio_take(path, destination, start, offset, context).unwrap();
    let committed = run_callback(h, request);
    assert!(committed.error.is_none(), "{:?}", committed.error);
    let clips = committed.state.project.track(destination).unwrap().clips();
    let expected = &recorded[offset as usize..];
    let frames = expected.len() as u64;
    assert_eq!(clips.len(), 1);
    assert_eq!(
        (
            clips[0].start(),
            clips[0].duration(),
            clips[0].source_offset()
        ),
        (start, frames, offset)
    );
    h.applied(applied);

    const INSTRUMENT_DELAY: u64 = 512;
    verify_export(
        h,
        files.0.join("mix.wav"),
        ExportSignal::Main,
        start,
        0,
        expected,
    );
    // Individual track exports keep the causal lead. Include the same
    // delay at the end so we can compare the entire printed note.
    verify_export(
        h,
        files.0.join("print.wav"),
        ExportSignal::CapturedMix(vec![hex_engine::OutputCaptureId::Track(destination)]),
        start,
        INSTRUMENT_DELAY,
        expected,
    );

    // The effect's held alignment ends at Stop. The instrument contributes
    // 512 frames on the new transport epoch and has no MIDI clips to replay.
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let onset = (start + INSTRUMENT_DELAY) as usize;
    let mut replay = Vec::new();
    while replay.len() < expected.len() + onset {
        replay.extend(render_completed_block(h));
    }
    assert!(replay[..onset].iter().all(|f| *f == [0.; 2]));
    for (i, (actual, sample)) in replay[onset..].iter().zip(expected).enumerate() {
        assert_eq!(actual, sample, "print playback frame {i}");
    }
}

fn verify_export(
    h: &mut ResidentHarness,
    export: PathBuf,
    signal: ExportSignal,
    start: u64,
    lead: u64,
    expected: &[hex_engine::Frame],
) {
    let frames = expected.len() as u64 + lead;
    let format = hex_export::ExportFormat::Float32;
    let queued = run_callback(
        h,
        Request::ExportRange {
            path: export.clone(),
            start,
            frames: Some(frames),
            signal,
            control: ExportControl::default(),
            format,
            publication: hex_session::service::ExportPublication::CreateNew,
            options: hex_export::ExportOptions::default(),
        },
    );
    assert!(queued.error.is_none(), "{:?}", queued.error);
    let deadline = Instant::now() + Duration::from_secs(10);
    let done = loop {
        h.pump();
        h.render();
        if let Ok(event) = h.service.try_export_event() {
            break event;
        }
        assert!(Instant::now() < deadline, "printed track export stalled");
        std::thread::yield_now();
    };
    assert_eq!(done.result.expect("track export").frames, frames);
    let wav = fs::read(export).unwrap();
    let data = &wav[format.header_bytes() as usize..];
    assert_eq!(data.len(), frames as usize * 8);
    let (silent, data) = data.split_at(lead as usize * 8);
    assert!(silent.iter().all(|byte| *byte == 0));
    for (i, (bytes, sample)) in data
        .chunks_exact(4)
        .zip(expected.iter().flatten())
        .enumerate()
    {
        let actual = f32::from_le_bytes(bytes.try_into().unwrap());
        assert!(
            (actual - sample).abs() < 1e-6,
            "export sample {i}: {actual} vs {sample}"
        );
    }
}
