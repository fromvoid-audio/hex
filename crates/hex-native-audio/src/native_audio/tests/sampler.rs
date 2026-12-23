mod composition;
pub(crate) mod gain;
mod history;
pub(crate) mod replacement;
use super::*;
mod live_release;
use hex_project::{BeatTime, Command, Created};

/// The sampler's prepared ~2 ms declick release floor at this fixture's
/// 16 kHz output (#4087): no note-off releases in fewer frames.
pub(crate) const RELEASE_FLOOR_FRAMES: usize = 32;
pub(crate) const SAMPLER_OUTPUT_RATE: u32 = 16_000;

/// Release level `steps` frames after a note-off whose prepared release is
/// `max(authored, RELEASE_FLOOR_FRAMES)` frames.
pub(crate) fn floored_release_level(steps: usize, authored: usize) -> f32 {
    let release = authored.max(RELEASE_FLOOR_FRAMES);
    if steps >= release {
        0.0
    } else {
        1.0 - steps as f32 / release as f32
    }
}

impl Harness {
    pub(crate) fn resident_sampler(frame_limit: u64) -> Self {
        Self::sampler_fixture(frame_limit, false)
    }
    pub(crate) fn sampler_fixture(frame_limit: u64, rendered: bool) -> Self {
        let backend = Arc::new(Mutex::new(None));
        let factory_backend = Arc::clone(&backend);
        let (events, receiver) = mpsc::sync_channel(1);
        let setup_sender = rendered.then(|| events.clone());
        let mut sink = NativeAudioSink::new(events);
        sink.hooks.output_factory = Some(Box::new(move |rate| {
            let mut slot = factory_backend.lock().unwrap();
            if slot.is_some() {
                return Ok(None);
            }
            match hex_audio::worker_fixture::open_with_reliable_action_outcomes(
                rate.unwrap_or(SAMPLER_OUTPUT_RATE),
            ) {
                Ok((output, callback)) => {
                    *slot = Some(callback);
                    Ok(Some(output))
                }
                Err(e) if e == "audio output is open or still shutting down" => Ok(None),
                Err(e) => Err(e.into()),
            }
        }));
        let observation = Arc::new(Mutex::new(Observation::default()));
        let mut observed = if rendered {
            ObservedSink::rendered(sink, Arc::clone(&observation))
        } else {
            ObservedSink::legacy(sink, Arc::clone(&observation))
        };
        // The canonical project now starts before the asynchronous open
        // completes. Keep the rate assumed by the literal PCM and clock checks.
        observed.initial_rate = Some(SAMPLER_OUTPUT_RATE);
        let service = Service::with_audio_sink_and_native_reservation(
            16,
            frame_limit,
            None,
            Box::new(observed),
            AudioPolicy::new().unwrap().resident_native,
        )
        .unwrap();
        let wait = Duration::from_secs(10);
        let rendered_setup = setup_sender.map(|sender| {
            // Pre-window authoring drives the real callback on each event.
            // Wait for asynchronous output before its first render and keep
            // the actual Opened event for the later handoff to the editor.
            let opened = receiver
                .recv_timeout(wait)
                .expect("initial sampler output event");
            match &opened {
                EditorAudioEvent::Opened { audio, .. } => {
                    assert_eq!(audio.sample_rate, SAMPLER_OUTPUT_RATE);
                }
                EditorAudioEvent::Unavailable { error, .. } => panic!("{error}"),
                _ => panic!("expected the initial sampler output to open"),
            }
            RenderedSetup {
                sender,
                opened: Some(opened),
                observation: None,
            }
        });
        Self {
            rendered_setup,
            service: Some(service),
            events: receiver,
            backend,
            audio: None,
            context: None,
            observation,
            wait,
        }
    }
    pub(crate) fn open_sampler(&mut self, old_identity: u64) {
        let end = Instant::now() + self.wait;
        let mut released = false;
        loop {
            match self.events.try_recv() {
                Ok(EditorAudioEvent::RelinquishClient {
                    old_output_identity,
                    target,
                }) => {
                    assert_eq!(old_output_identity, old_identity);
                    assert_eq!(Some(target), self.context);
                    assert!(!released);
                    self.audio = None;
                    self.backend.lock().unwrap().take();
                    released = true;
                }
                Ok(EditorAudioEvent::Opened { audio, .. }) => {
                    assert!(
                        released,
                        "a new client must not precede old endpoint release"
                    );
                    assert_ne!(audio.control.output_identity(), Some(old_identity));
                    self.audio = Some(audio);
                    return;
                }
                Ok(EditorAudioEvent::Unavailable { error, .. }) => panic!("{error}"),
                Ok(EditorAudioEvent::Publication {
                    state: EditorPublicationState::Refused(e) | EditorPublicationState::Fault(e),
                    ..
                }) => panic!("{e}"),
                _ => {}
            }
            assert!(Instant::now() < end, "sampler output did not open");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
pub(crate) fn wav(files: &Files, stereo: bool) -> PathBuf {
    let samples = if stereo {
        vec![4096_i16, -8192, 16384, 0, -4096, 8192, 0, 0]
    } else {
        vec![4096_i16, 16384, -4096, 0]
    };
    let channels = if stereo { 2u16 } else { 1 };
    let length = u32::try_from(samples.len() * 2).unwrap();
    let mut bytes = b"RIFF".to_vec();
    bytes.extend_from_slice(&(36 + length).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(&8000u32.to_le_bytes());
    bytes.extend_from_slice(&(8000 * u32::from(channels) * 2).to_le_bytes());
    bytes.extend_from_slice(&(channels * 2).to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&length.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    let path = files.0.join("sampler.wav");
    fs::write(&path, bytes).unwrap();
    path
}
pub(crate) fn authored(
    h: &mut Harness,
    files: &Files,
    stereo: bool,
    tuned: bool,
    short_gate: bool,
) -> (hex_project::TrackId, hex_project::AssetId) {
    let initial = h.next();
    assert!(initial.error.is_none());
    h.open();
    authored_current(h, files, stereo, tuned, short_gate)
}
fn authored_current(
    h: &mut Harness,
    files: &Files,
    stereo: bool,
    tuned: bool,
    short_gate: bool,
) -> (hex_project::TrackId, hex_project::AssetId) {
    if tuned {
        h.run(Request::Edit(Command::from(
            hex_project::TrackCommand::SetTuning(tuning(880.0)),
        )));
    }
    let path = wav(files, stereo);
    let imported = h.run(Request::ImportDeviceAsset {
        path: path.clone(),
        cancel: Arc::new(AtomicBool::new(false)),
    });
    let Some(Created::Asset(asset)) = imported.created else {
        panic!("asset")
    };
    fs::remove_file(path).unwrap(); // Neither private preparation nor export may reread it.
    let Some(Created::Track(track)) = h
        .run(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "sampler".into(),
            },
        )))
        .created
    else {
        panic!("track")
    };
    let Some(Created::Clip(clip)) = h
        .run(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::ONE,
            },
        )))
        .created
    else {
        panic!("clip")
    };
    h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: if short_gate {
                BeatTime::from_raw(BeatTime::ONE.raw() / 8000)
            } else {
                BeatTime::ONE
            },
            pitch: 60,
            channel: 0,
            velocity: 127,
        },
    )));
    (track, asset)
}
#[test]
fn service_sampler_original_wav_reaches_real_fresh_native_current_with_tuning_stop_and_export() {
    let _serial = NATIVE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for (stereo, tuned, short_gate) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let files = Files::new();
        let mut h = Harness::resident_sampler(8);
        let (track, asset) = authored(&mut h, &files, stereo, tuned, short_gate);
        let old_identity = h.audio.as_ref().unwrap().control.output_identity().unwrap();
        let assigned = h.run(Request::AssignSampler { track, asset });
        assert!(assigned.playback.is_none());
        assert!(
            assigned
                .state
                .canonical_audio_source
                .as_ref()
                .unwrap()
                .sources()
                .is_empty()
        );
        assert!(
            assigned
                .state
                .canonical_audio_source
                .as_ref()
                .unwrap()
                .candidate_reservation_quote()
                .is_err(),
            "metadata alone must not construct a sampler"
        );
        let revision = assigned.state.revision;
        h.open_sampler(old_identity);
        let context = h.context.unwrap();
        h.applied(context);
        h.audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::Play)
            .unwrap();
        let output = h.render();
        let left = if tuned {
            vec![0.125, 0.5, -0.125, 0.0]
        } else {
            vec![0.125, 0.3125, 0.5, 0.1875, -0.125, -0.0625, 0.0]
        };
        let right = if stereo {
            if tuned {
                vec![-0.25, 0.0, 0.25, 0.0]
            } else {
                vec![-0.25, -0.125, 0.0, 0.125, 0.25, 0.125, 0.0]
            }
        } else {
            left.clone()
        };
        let mut expected = [[0.0; 2]; 64];
        for (index, (l, r)) in left.into_iter().zip(right).enumerate() {
            // The short gate ends after frame 0; the prepared declick floor
            // then ramps the rest of the one-shot down instead of cutting it.
            let level = if short_gate && index > 0 {
                floored_release_level(index - 1, 0)
            } else {
                1.0
            };
            expected[index] = [l * level, r * level];
        }
        for (a, b) in output.iter().zip(expected) {
            for i in 0..2 {
                assert!((a[i] - b[i]).abs() < 1e-6, "{a:?} != {b:?}");
            }
        }
        // Reach the authored gate-off through ordinary callback blocks; every
        // block also probes total and signed-net allocation/free counts.
        for _ in 0..128 {
            assert_eq!(h.render(), [[0.0; 2]; 64]);
        }
        h.audio.as_ref().unwrap().control.stop();
        assert_eq!(h.render(), [[0.0; 2]; 64]);
        h.audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::Play)
            .unwrap();
        assert_eq!(h.render(), output);
        h.service
            .as_ref()
            .unwrap()
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::Gain { track, gain: 0.5 },
            )))
            .unwrap();
        let refused = h.next();
        assert!(refused.error.is_some());
        assert_eq!(refused.state.revision, revision);
        // Existing exporter captures a separate scope but shares/charges only its
        // actual original source owner, alongside the installed independent copy.
        let export_path = files.0.join("export.wav");
        h.run(Request::ExportRange {
            options: hex_session::service::ExportOptions::default(),
            path: export_path.clone(),
            start: 0,
            frames: Some(12),
            signal: hex_session::service::ExportSignal::Main,
            format: hex_export::ExportFormat::Pcm16,
            publication: hex_session::service::ExportPublication::CreateNew,
            control: hex_export_control(),
        });
        let end = Instant::now() + h.wait;
        loop {
            match h.service.as_ref().unwrap().try_export_event() {
                Ok(event) => {
                    assert!(event.result.is_ok(), "{:?}", event.result);
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    assert!(Instant::now() < end);
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) => panic!("{e}"),
            }
        }
        let bytes = fs::read(&export_path).unwrap();
        assert_eq!(u32::from_le_bytes(bytes[24..28].try_into().unwrap()), 16000);
        let pcm = bytes[44..]
            .chunks_exact(4)
            .map(|f| {
                [
                    i16::from_le_bytes([f[0], f[1]]),
                    i16::from_le_bytes([f[2], f[3]]),
                ]
            })
            .collect::<Vec<_>>();
        let literal = expected[..12]
            .iter()
            .map(|f| [(f[0] * 32768.0) as i16, (f[1] * 32768.0) as i16])
            .collect::<Vec<_>>();
        // PCM16 export applies ±1 LSB TPDF dither.
        assert_eq!(pcm.len(), literal.len());
        for (actual, expected) in pcm.iter().flatten().zip(literal.iter().flatten()) {
            assert!(
                (i32::from(*actual) - i32::from(*expected)).abs() <= 1,
                "{pcm:?} vs {literal:?}"
            );
        }
        assert_eq!(
            h.render(),
            [[0.0; 2]; 64],
            "offline export must not reset the installed native runtime"
        );
    }
}
fn hex_export_control() -> hex_session::service::ExportControl {
    Default::default()
}

pub(crate) fn tuning(reference_hz: f64) -> hex_tuning::ProjectTuning {
    let base = hex_tuning::ProjectTuning::default();
    let mut scale = base.scale();
    scale
        .set_reference(scale.root_key(), reference_hz, scale.root_degree())
        .unwrap();
    hex_tuning::ProjectTuning::new(true, scale, base.audition()).unwrap()
}

#[test]
fn sampler_copy_uses_the_same_frame_cap_and_preserves_old_output_on_refusal() {
    let _serial = NATIVE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let files = Files::new();
    let mut h = Harness::resident_sampler(7);
    let (track, asset) = authored(&mut h, &files, false, false, false);
    let old = h.audio.as_ref().unwrap().control.output_identity();
    let assigned = h.run(Request::AssignSampler { track, asset });
    let end = Instant::now() + h.wait;
    loop {
        match h.events.try_recv() {
            Ok(EditorAudioEvent::Publication {
                context,
                state: EditorPublicationState::Refused(e),
                ..
            }) if Some(context) == h.context => {
                assert!(e.contains("frame limit"), "{e}");
                break;
            }
            Ok(EditorAudioEvent::RelinquishClient { .. }) | Ok(EditorAudioEvent::Opened { .. }) => {
                panic!("budget refusal must precede old output disturbance")
            }
            _ => {
                assert!(Instant::now() < end);
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
    assert_eq!(h.audio.as_ref().unwrap().control.output_identity(), old);
    assert_eq!(h.observation.lock().unwrap().native_hold.frames, 0);
    assert!(
        assigned
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .is_some()
    );
    assert_eq!(h.render(), [[0.0; 2]; 64]);
}
#[test]
fn new_during_sampler_drain_cleans_preflight_and_never_relabels_it_to_new_document() {
    let _serial = NATIVE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let files = Files::new();
    let mut h = Harness::resident_sampler(8);
    let (track, asset) = authored(&mut h, &files, true, false, false);
    h.run(Request::AssignSampler { track, asset });
    let old_context = h.context.unwrap();
    let end = Instant::now() + h.wait;
    while h.observation.lock().unwrap().native_hold.frames != 4 {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }
    // Do not service the release event: the old Client/backend still prevent
    // a fresh native open, while the original copy is already preflighted.
    let replacement = h.run(Request::NewWithAudioMode {
        mode: DocumentAudioMode::Resident,
        reservation: None,
    });
    assert!(replacement.state.project.tracks().is_empty());
    assert_ne!(
        h.context.unwrap().project_generation,
        old_context.project_generation
    );
    h.open();
    assert_eq!(h.render(), [[0.0; 2]; 64]);
    while h.observation.lock().unwrap().native_hold.frames != 0 {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn sampler_fresh_output_failure_cleans_unpublished_copy_and_allows_new_context_retry() {
    let _serial = NATIVE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let files = Files::new();
    let backend = Arc::new(Mutex::new(None));
    let factory_backend = Arc::clone(&backend);
    let (events, receiver) = mpsc::sync_channel(1);
    let mut sink = NativeAudioSink::new(events);
    let mut opens = 0;
    sink.hooks.output_factory = Some(Box::new(move |rate| {
        let mut slot = factory_backend.lock().unwrap();
        if slot.is_some() {
            return Ok(None);
        }
        match hex_audio::worker_fixture::open_with_reliable_action_outcomes(
            rate.unwrap_or(SAMPLER_OUTPUT_RATE),
        ) {
            Ok((output, callback)) => {
                opens += 1;
                if opens == 2 {
                    drop(callback);
                    drop(output);
                    return Err("injected fresh output failure".into());
                }
                *slot = Some(callback);
                Ok(Some(output))
            }
            Err(e) if e == "audio output is open or still shutting down" => Ok(None),
            Err(e) => Err(e.into()),
        }
    }));
    let observation = Arc::new(Mutex::new(Observation::default()));
    let mut observed = ObservedSink::legacy(sink, Arc::clone(&observation));
    observed.initial_rate = Some(SAMPLER_OUTPUT_RATE);
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        8,
        None,
        Box::new(observed),
        AudioPolicy::new().unwrap().resident_native,
    )
    .unwrap();
    let mut h = Harness {
        rendered_setup: None,
        service: Some(service),
        events: receiver,
        backend,
        audio: None,
        context: None,
        observation,
        wait: Duration::from_secs(10),
    };
    let (track, asset) = authored(&mut h, &files, false, false, false);
    let revision = h
        .run(Request::AssignSampler { track, asset })
        .state
        .revision;
    let end = Instant::now() + h.wait;
    loop {
        match h.events.try_recv() {
            Ok(EditorAudioEvent::RelinquishClient { .. }) => {
                h.audio = None;
                h.backend.lock().unwrap().take();
            }
            Ok(EditorAudioEvent::Unavailable { error, .. }) => {
                assert_eq!(error.to_string(), "injected fresh output failure");
                break;
            }
            Ok(EditorAudioEvent::Opened { .. }) => {
                panic!("a failed fresh output must not expose a client")
            }
            _ => {
                assert!(Instant::now() < end);
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
    while h.observation.lock().unwrap().native_hold.frames != 0 {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }
    let renamed = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::RenameTrack {
            track,
            name: "retry".into(),
        },
    )));
    assert!(renamed.state.revision > revision);
    // The failed unpublished copy was cleaned, so a fresh canonical borrow can
    // retry. No old owner is relabeled to this revision and no old client exists.
    loop {
        match h.events.try_recv() {
            Ok(EditorAudioEvent::Opened { audio, .. }) => {
                h.audio = Some(audio);
                break;
            }
            Ok(EditorAudioEvent::Unavailable { error, .. }) => panic!("{error}"),
            _ => {
                assert!(Instant::now() < end);
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
    h.applied(h.context.unwrap());
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    assert_eq!(h.render()[0], [0.125; 2]);
}

#[test]
fn new_cancels_actual_draining_sampler_before_immediate_fresh_open_poll() {
    let _serial = NATIVE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let files = Files::new();
    let mut h = Harness::resident_sampler(8);
    let (track, asset) = authored(&mut h, &files, false, false, false);
    h.run(Request::AssignSampler { track, asset });
    let end = Instant::now() + h.wait;
    while h.observation.lock().unwrap().native_hold.frames != 4 {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }
    h.observation.lock().unwrap().fresh_before_input =
        Some((h.audio.take().unwrap(), Arc::clone(&h.backend)));
    h.run(Request::NewWithAudioMode {
        mode: DocumentAudioMode::Resident,
        reservation: None,
    });
    assert!(h.observation.lock().unwrap().fresh_before_input_checked);
    h.open();
    while !h.observation.lock().unwrap().fresh_replacement_hold_checked {
        assert!(Instant::now() < end, "fresh-output policy was not checked");
        std::thread::yield_now();
    }
    assert_eq!(h.render(), [[0.0; 2]; 64]);
}

#[test]
fn actual_old_resident_current_pcm_remains_charged_across_new_and_sampler_preflight() {
    let _serial = NATIVE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for (cap, admitted) in [(15, false), (16, true)] {
        let files = Files::new();
        let mut h = Harness::resident_sampler(cap);
        h.next();
        h.open();
        let path = wav(&files, false);
        let mut imported = h.run(Request::Import(path));
        let playback = imported.playback.take().unwrap();
        assert_eq!(playback.resident_pcm_capacity_frames(), Some(8));
        h.audio
            .as_mut()
            .unwrap()
            .control
            .forward_resident_publication(
                playback,
                hex_audio::prepared::PublicationPolicy::InheritRuntime,
                h.context.unwrap().project_generation,
            )
            .unwrap();
        let end = Instant::now() + h.wait;
        loop {
            if h.audio
                .as_mut()
                .unwrap()
                .control
                .try_resident_publication_response()
                .is_some()
            {
                break;
            }
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(1));
        }
        h.render(); // actual old ordinary CURRENT now retains the graph/PCM
        let old_client = h.audio.take().unwrap();
        let old_backend = h.backend.lock().unwrap().take().unwrap();
        h.run(Request::NewWithAudioMode {
            mode: DocumentAudioMode::Resident,
            reservation: None,
        });
        let (track, asset) = authored_current(&mut h, &files, false, false, false);
        h.run(Request::AssignSampler { track, asset });
        loop {
            let state = h.observation.lock().unwrap();
            if admitted && state.native_hold.frames == 12 {
                break;
            }
            if !admitted && state.blocked == h.context {
                assert_eq!(
                    state.native_hold.frames, 8,
                    "old native PCM must survive Session replacement"
                );
                break;
            }
            drop(state);
            assert!(
                Instant::now() < end,
                "old PCM overlap admission did not settle"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        // The original4 + newcopy4 + actual oldCurrent8 require16, not8.
        assert!(
            h.backend.lock().unwrap().is_none(),
            "old lease must still bar new output"
        );
        drop(old_client);
        drop(old_backend);
    }
}

#[test]
fn rejected_sampler_open_keeps_actual_native_current_document_and_original_sound() {
    let _serial = NATIVE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for case in ["changed", "longer", "capacity"] {
        let capacity_refusal = case == "capacity";
        let files = Files::new();
        let mut h = Harness::resident_sampler(if capacity_refusal { 8 } else { 12 });
        let (track, asset) = authored(&mut h, &files, true, false, false);
        let old_output = h.audio.as_ref().unwrap().control.output_identity().unwrap();
        h.run(Request::AssignSampler { track, asset });
        h.open_sampler(old_output);
        let context = h.context.unwrap();
        let applied = h.applied(context);
        h.audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::Play)
            .unwrap();
        let original = h.render();
        let left = [0.125, 0.3125, 0.5, 0.1875, -0.125, -0.0625, 0.0];
        let right = [-0.25, -0.125, 0.0, 0.125, 0.25, 0.125, 0.0];
        for i in 0..64 {
            let expected = if i < left.len() {
                [left[i], right[i]]
            } else {
                [0.0; 2]
            };
            for c in 0..2 {
                assert!((original[i][c] - expected[c]).abs() < 1e-6);
            }
        }
        h.audio.as_ref().unwrap().control.stop();
        assert_eq!(h.render(), [[0.0; 2]; 64]);
        let path = wav(&files, true); // Restore the fixture file removed after initial ingress.
        let saved = files.0.join("native.hex");
        let before = h.run(Request::SaveNew(saved.clone()));
        let mut bytes = fs::read(&path).unwrap();
        if capacity_refusal {
            bytes = b"invalid wav".to_vec();
        } else if case == "longer" {
            bytes.extend_from_slice(&[0, 32, 0, 224]);
            let riff = u32::try_from(bytes.len() - 8).unwrap();
            let data = u32::try_from(bytes.len() - 44).unwrap();
            bytes[4..8].copy_from_slice(&riff.to_le_bytes());
            bytes[40..44].copy_from_slice(&data.to_le_bytes());
        } else {
            bytes[44..46].copy_from_slice(&8192_i16.to_le_bytes());
        }
        fs::write(&path, bytes).unwrap();
        h.service
            .as_ref()
            .unwrap()
            .submit(Request::Open(saved))
            .unwrap();
        let refused = h.next();
        assert!(refused.open_complete && !refused.project_replaced && refused.error.is_some());
        assert!(
            refused
                .error
                .as_ref()
                .unwrap()
                .contains(if capacity_refusal {
                    "frame limit"
                } else if case == "longer" {
                    "media limit exceeded: decoded frames"
                } else {
                    "content differs"
                }),
            "{:?}",
            refused.error
        );
        assert_eq!(
            refused.state.project.snapshot(),
            before.state.project.snapshot()
        );
        assert_eq!(refused.state.revision, before.state.revision);
        assert_eq!(refused.state.document_path, before.state.document_path);
        assert_eq!(h.context, Some(context));
        assert_eq!(
            h.audio.as_ref().unwrap().control.output_identity(),
            Some(applied.output_identity)
        );
        assert_eq!(
            h.audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .applied_audio_source(),
            Some(applied)
        );
        h.audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::Play)
            .unwrap();
        assert_eq!(
            h.render(),
            original,
            "refused Open must preserve actual native PCM and phase reset"
        );
    }
}

#[test]
fn catalog_empty_sampler_fills_same_device_and_reaches_native_current_from_ordinary_output() {
    let _serial = NATIVE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let files = Files::new();
    let mut h = Harness::resident_sampler(8);
    assert!(h.next().error.is_none());
    h.open();
    let Some(Created::Track(track)) = h
        .run(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "sampler".into(),
            },
        )))
        .created
    else {
        panic!("track")
    };
    let inserted = h.run(Request::AddNativeDevice {
        track,
        class: hex_engine::NativeDeviceClass::Instrument,
        type_id: Box::new(hex_engine::DeviceTypeId::from_static(
            "hex.instrument.sampler",
        )),
        before: None,
    });
    let device = inserted
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .clone();
    assert!(hex_engine::is_empty_sampler_state_on_control(
        device.state()
    ));
    let Some(Created::Clip(clip)) = h
        .run(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::ONE,
            },
        )))
        .created
    else {
        panic!("clip")
    };
    let before = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 127,
        },
    )));
    let old_identity = h.audio.as_ref().unwrap().control.output_identity().unwrap();
    let loaded = h.run(Request::LoadFirstSampler {
        request_id: 9,
        project_generation: h.context.unwrap().project_generation,
        revision: before.state.revision,
        target: hex_session::service::SamplerLoadTarget::Track {
            track,
            slot: hex_session::service::SamplerLoadSlot::Existing {
                device: device.id(),
                expected_state: device.state().clone(),
            },
        },
        path: wav(&files, false),
        cancel: Arc::new(AtomicBool::new(false)),
    });
    assert_eq!(
        loaded
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id(),
        device.id()
    );
    assert_eq!(loaded.state.project.assets().count(), 1);
    h.open_sampler(old_identity);
    h.applied(h.context.unwrap());
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let output = h.render();
    let mut expected = [[0.0; 2]; 64];
    for (frame, sample) in [0.125, 0.3125, 0.5, 0.1875, -0.125, -0.0625, 0.0]
        .into_iter()
        .enumerate()
    {
        expected[frame] = [sample; 2];
    }
    assert_eq!(output, expected);
    h.audio.as_ref().unwrap().control.stop();
    assert_eq!(h.render(), [[0.0; 2]; 64]);
}

#[test]
fn sampler_bypass_keeps_held_note_continuous_in_the_actual_callback() {
    use super::resident_preview::ResidentHarness;
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(131_072);
    h.next();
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
        request_id: 99,
        project_generation: 0,
        revision: added.state.revision,
        target: hex_session::service::SamplerLoadTarget::Track {
            track,
            slot: hex_session::service::SamplerLoadSlot::New(
                hex_project::InstrumentLoadPlacement::First,
            ),
        },
        path: files.wav(48_000, 65_536),
        cancel: Arc::new(AtomicBool::new(false)),
    });
    let device = loaded
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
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
    h.run(Request::Edit(Command::from(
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
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::PlayFrom(0))
        .unwrap();
    for _ in 0..16 {
        h.render();
    }
    let before = h.render();
    assert!(before[63][0].abs() > 0.01, "held note must be audible");
    let toggled = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::ToggleDeviceBypass { device },
    )));
    assert!(toggled.error.is_none());
    let after = h.render();
    assert!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_revision
            .load(std::sync::atomic::Ordering::Acquire)
            > applied,
        "bypass must reach the callback"
    );
    assert!(
        (after[0][0] - before[63][0]).abs() < 0.01,
        "sampler bypass: {:?} -> {:?}",
        before[63],
        after[0]
    );
    let bypass_revision = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .applied_revision
        .load(std::sync::atomic::Ordering::Acquire);
    let enabled = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::ToggleDeviceBypass { device },
    )));
    assert!(enabled.error.is_none(), "{:?}", enabled.error);
    let resumed = h.render();
    assert!(
        (resumed[0][0] - after[63][0]).abs() < 0.01,
        "sampler reenable: {:?} -> {:?}",
        after[63],
        resumed[0]
    );
    h.applied(bypass_revision);
    let settled = h.render();
    assert!(
        settled.iter().flatten().all(|sample| sample.abs() < 1e-6),
        "reenable must not retrigger the held note: {settled:?}"
    );
}

#[test]
fn sampler_power_cycle_starts_fresh_with_a_long_release() {
    scheduled_sampler_power_cycle(false, 0.0);
}

#[test]
fn sampler_power_cycle_starts_fresh_through_post_utility() {
    scheduled_sampler_power_cycle(true, 0.0);
}

#[test]
fn sampler_power_cycle_starts_fresh_through_non_neutral_utility() {
    scheduled_sampler_power_cycle(true, -6.0);
}

fn scheduled_sampler_power_cycle(post_utility: bool, gain_db: f32) {
    use super::resident_preview::ResidentHarness;
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(131_072);
    h.next();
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
        request_id: 99,
        project_generation: 0,
        revision: added.state.revision,
        target: hex_session::service::SamplerLoadTarget::Track {
            track,
            slot: hex_session::service::SamplerLoadSlot::New(
                hex_project::InstrumentLoadPlacement::First,
            ),
        },
        path: files.wav(48_000, 65_536),
        cancel: Arc::new(AtomicBool::new(false)),
    });
    let device = loaded
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    (applied, _) = h.applied(applied);
    let state = loaded
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .state()
        .clone();
    // Exercise a gated voice so note-off actually enters the long release.
    let state = hex_engine::patch_sampler_parameter_on_control(
        hex_engine::SamplerParameter::Mode,
        &state,
        0.0,
    )
    .unwrap();
    let state = hex_engine::patch_sampler_parameter_on_control(
        hex_engine::SamplerParameter::ReleaseMs,
        &state,
        100.0,
    )
    .unwrap();
    h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::ReplaceDeviceState { device, state },
    )));
    (applied, _) = h.applied(applied);
    if post_utility {
        h.run(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: hex_engine::default_native_device_state(
                    hex_engine::DeviceTypeId::from_static("hex.utility"),
                )
                .unwrap()
                .with_output_gain_db(gain_db)
                .unwrap(),
            },
        )));
        (applied, _) = h.applied(applied);
    }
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
    h.run(Request::Edit(Command::from(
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
    let fresh_start = BeatTime::from_raw(BeatTime::ONE.raw() / 6);
    let onset = placed
        .state
        .project
        .tempo_map()
        .beat_to_frame(fresh_start)
        .unwrap();
    h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiNote {
            clip,
            start: fresh_start,
            duration: BeatTime::from_raw(BeatTime::ONE.raw() / 32),
            pitch: 60,
            channel: 0,
            velocity: 127,
        },
    )));
    (applied, _) = h.applied(applied);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::PlayFrom(0))
        .unwrap();
    for _ in 0..16 {
        h.render();
    }
    let before = h.render();
    let level = 0.25 * 10.0_f32.powf(gain_db / 20.0);
    assert!(
        before[63]
            .iter()
            .all(|sample| (sample - level).abs() < 1e-5)
    );
    let toggled = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::ToggleDeviceBypass { device },
    )));
    assert!(toggled.error.is_none());
    let after = h.render();
    assert!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_revision
            .load(std::sync::atomic::Ordering::Acquire)
            > applied,
        "bypass must reach the callback"
    );
    assert!(
        (after[0][0] - before[63][0]).abs() < 0.01,
        "sampler bypass: {:?} -> {:?}",
        before[63],
        after[0]
    );
    let mut disabled = after;
    for block in 0..36 {
        for (offset, frame) in disabled.iter().enumerate() {
            let remaining = 240usize.saturating_sub(block * 64 + offset);
            let expected = level * remaining as f32 / 240.0;
            assert!(
                frame.iter().all(|sample| (sample - expected).abs() < 1e-5),
                "power-off frame {}: {frame:?}, expected {expected}",
                block * 64 + offset
            );
        }
        if block < 35 {
            disabled = h.render();
        }
    }
    let status = h.audio.as_ref().unwrap().status().unwrap();
    let cut = status
        .performance_frame
        .load(std::sync::atomic::Ordering::Acquire);
    let bypass_revision = status
        .applied_revision
        .load(std::sync::atomic::Ordering::Acquire);
    let enabled = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::ToggleDeviceBypass { device },
    )));
    assert!(enabled.error.is_none(), "{:?}", enabled.error);
    let resumed = h.render();
    assert_eq!(
        resumed, [[0.0; 2]; 64],
        "power-on must not chase the held note"
    );
    let status = h.audio.as_ref().unwrap().status().unwrap();
    assert_eq!(
        status
            .performance_frame
            .load(std::sync::atomic::Ordering::Acquire),
        cut + 64
    );
    assert!(
        status
            .applied_revision
            .load(std::sync::atomic::Ordering::Acquire)
            > bypass_revision,
        "reenable must reach the next callback"
    );
    h.applied(bypass_revision);
    let position = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .position
        .load(std::sync::atomic::Ordering::Acquire);
    let until_onset = usize::try_from(onset.checked_sub(position).unwrap()).unwrap();
    assert!(until_onset > 0);
    let mut release = Vec::new();
    for _ in 0..140 {
        release.extend_from_slice(&h.render());
    }
    assert!(
        release[..until_onset]
            .iter()
            .all(|frame| *frame == [0.0; 2]),
        "old note must stay silent up to the scheduled onset"
    );
    let fresh = &release[until_onset..];
    assert!(
        fresh[128..256]
            .iter()
            .flatten()
            .all(|sample| (sample - level).abs() < 1e-5),
        "only one fresh note should reach the expected post-device level"
    );
    assert!(
        fresh
            .iter()
            .flatten()
            .all(|sample| sample.abs() <= level + 1e-5)
    );
    assert!(
        fresh[1024]
            .iter()
            .all(|sample| *sample > 0.0 && *sample < level),
        "the fresh note must enter its own 100 ms release"
    );
    assert!(
        release[release.len() - 64..]
            .iter()
            .flatten()
            .all(|sample| sample.abs() < 1e-6),
        "release must end without a stuck note"
    );
}
