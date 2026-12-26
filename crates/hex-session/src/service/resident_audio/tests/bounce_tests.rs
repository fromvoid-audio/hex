//! Actual resident prepare/publication, including final sink refusal and stale intent.
use super::*;
struct FenceSink {
    inner: OfflineSink,
    playing: Arc<AtomicBool>,
    rejected_predecessor: Arc<AtomicBool>,
    refuse_at_callback: Arc<AtomicBool>,
}
impl WorkerAudioSink for FenceSink {
    fn resident_publication_enabled(&self) -> bool {
        true
    }
    fn resident_admission(&self) -> [DeviceResourceAdmission<'_>; 3] {
        self.inner.resident_admission()
    }
    fn native_sampler_hold(&self) -> NativeSamplerReservationHold {
        self.inner.native_sampler_hold()
    }
    fn initialize(&mut self, s: &AtomicBool) -> Result<u32, String> {
        self.inner.initialize(s)
    }
    fn canonical_changed(&mut self, s: Arc<CanonicalAudioSourceSnapshot>) {
        self.inner.canonical_changed(s);
    }
    fn poll(&mut self) {
        self.inner.poll();
    }
    fn close(&mut self) {
        self.inner.close();
    }
    fn begin_section_edit(
        &mut self,
        _: hex_engine::AudioSourceContext,
        allow_playing: bool,
    ) -> Result<(), String> {
        assert!(allow_playing, "in-place bounces never ask for Stop");
        if self.rejected_predecessor.load(Ordering::Acquire) {
            return Err("arrangement audio is not current or publication is pending".into());
        }
        Ok(())
    }
    fn begin_recoverable_section_edit(
        &mut self,
        _: hex_engine::AudioSourceContext,
    ) -> Result<(), String> {
        Ok(())
    }
    fn confirm_bounce_publication(
        &mut self,
        _: hex_engine::AudioSourceContext,
        _: ResidentPublicationAcceptance,
    ) -> Result<(), String> {
        if self.refuse_at_callback.load(Ordering::Acquire) {
            return Err("bounce playback refused".into());
        }
        self.rejected_predecessor.store(false, Ordering::Release);
        Ok(())
    }
    fn section_edit_ready(&mut self) -> Option<Result<ArrangementEditPosition, String>> {
        Some(ArrangementEditPosition::from_frames(
            1,
            self.playing.load(Ordering::Acquire),
            None,
        ))
    }
    #[allow(clippy::too_many_arguments, clippy::result_large_err)]
    fn prepare_resident_file_metadata(
        &mut self,
        input: crate::service::audio_sink::ResidentFileInput<'_>,
    ) -> Result<Option<crate::service::audio_sink::ResidentFileMetadata>, String> {
        if input.files.is_empty() {
            return Ok(None);
        }
        let mut sources = std::collections::BTreeMap::new();
        for (id, file) in input.files {
            sources.insert(
                *id,
                Arc::new(
                    file.source_metadata(*id, input.semantic_source_epoch)
                        .map_err(|e| e.to_string())?,
                ),
            );
        }
        crate::service::audio_sink::ResidentFileMetadata::new(input.semantic_source_epoch, sources)
            .map(Some)
    }
    fn publish_resident_transition(
        &mut self,
        request: crate::service::ResidentPublicationRequest<'_>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
        self.publish_resident(request, admit)
    }
    fn publish_resident(
        &mut self,
        request: crate::service::ResidentPublicationRequest<'_>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
        if matches!(request.policy, ResidentPublicationPolicy::ArrangementEdit) {
            if self.playing.load(Ordering::Acquire) {
                assert!(
                    request.playback.live_restart_requested(),
                    "a playing bake restarts at the cursor, never carries tails"
                );
            } else {
                assert_eq!(
                    request.playback.position(),
                    1,
                    "keep the exact stopped cursor"
                );
                assert!(!request.playback.playing());
                assert!(!request.playback.live_restart_requested());
            }
        }
        self.inner.publish_resident(request, admit)
    }
}
#[test]
fn arrangement_bounce_admits_native_candidate_once_and_refusals_preserve_history() {
    for whole_track in [false, true] {
        arrangement_bounce_publication_case(whole_track);
    }
}

fn arrangement_bounce_publication_case(whole_track: bool) {
    let files = sampler_export::tests::Files::new(true);
    let root = files.source().parent().unwrap();
    let observed = Arc::new(Observed::default());
    let playing = Arc::new(AtomicBool::new(false));
    let rejected_predecessor = Arc::new(AtomicBool::new(false));
    let refuse_at_callback = Arc::new(AtomicBool::new(false));
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        2_000_000,
        Some(root.join("recovery/untitled.hex-journal")),
        Box::new(FenceSink {
            inner: OfflineSink {
                observed: observed.clone(),
                pending: None,
            },
            playing: playing.clone(),
            rejected_predecessor: rejected_predecessor.clone(),
            refuse_at_callback: refuse_at_callback.clone(),
        }),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 128,
                root_rows: 128,
                max_retained_bytes: retained,
                max_construction_peak_bytes: retained
                    + hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
            },
            max_scan_frames: 2_000_000,
        },
    )
    .unwrap();
    let receive = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    };
    let _ = receive();
    service
        .submit(Request::Import(files.source().to_owned()))
        .unwrap();
    let mut original = receive();
    assert!(original.error.is_none(), "{:?}", original.error);
    let clip = original.state.project.tracks()[0].clips()[0].id();
    if !whole_track {
        let collection = root.join("library");
        std::fs::create_dir(&collection).unwrap();
        let publications = observed.publications.lock().unwrap().len();
        for cancelled in [true, false] {
            let control = hex_export::ExportControl::default();
            if cancelled {
                assert!(control.cancel());
            }
            service
                .submit(Request::CollectBouncedSamples {
                    project_generation: 0,
                    revision: original.state.revision,
                    clips: vec![clip],
                    directory: collection.clone(),
                    control: control.clone(),
                })
                .unwrap();
            let event = receive();
            assert!(event.bounce_complete.as_ref().unwrap().same_job(&control));
            assert_eq!(event.error.is_some(), cancelled, "{:?}", event.error);
            assert_eq!(event.state.revision, original.state.revision);
            assert_eq!(event.state.project, original.state.project);
            assert_eq!(observed.publications.lock().unwrap().len(), publications);
            assert_eq!(
                std::fs::read_dir(&collection).unwrap().count(),
                usize::from(!cancelled)
            );
        }
    }
    let console = if whole_track {
        let track = original.state.project.tracks()[0].id();
        service
            .submit(Request::Edit(Command::from(
                hex_project::ClipCommand::AddScene {
                    name: "console".into(),
                },
            )))
            .unwrap();
        let added = receive();
        assert!(added.error.is_none(), "{:?}", added.error);
        let scene = added.state.project.scenes()[0].id();
        service
            .submit(Request::Edit(Command::from(
                hex_project::ClipCommand::CopyArrangementAudioClipToSession {
                    source: clip,
                    scene,
                },
            )))
            .unwrap();
        let copied = receive();
        assert!(copied.error.is_none(), "{:?}", copied.error);
        let hex_project::SessionCellContent::Audio(cell) =
            copied.state.project.session_cell(track, scene).unwrap()
        else {
            panic!("audio cell")
        };
        let id = cell.id();
        service
            .submit(Request::Edit(Command::from(
                hex_project::ClipCommand::SetSessionAudioClipLoop {
                    clip: id,
                    loop_range: Some(hex_project::SessionAudioLoop::new(1, 3).unwrap()),
                },
            )))
            .unwrap();
        let looped = receive();
        assert!(looped.error.is_none(), "{:?}", looped.error);
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: hex_engine::default_native_device_state_for_class(
                        hex_engine::NativeDeviceClass::Effect,
                        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                    )
                    .unwrap()
                    .with_output_gain_db(6.0)
                    .unwrap(),
                },
            )))
            .unwrap();
        original = receive();
        assert!(original.error.is_none(), "{:?}", original.error);
        Some(id)
    } else {
        None
    };
    let revision = original.state.revision;
    let bounces = crate::service::project_save::bounce_directory(
        None,
        Some(&root.join("recovery/untitled.hex-journal")),
    )
    .unwrap();
    // The accepted bake runs while playing (Pulse #3784).
    for (stale, refuse, cancel, active, rejected, callback_refusal) in [
        (true, false, false, false, false, false),
        (false, true, false, false, false, false),
        (false, false, true, false, false, false),
        (false, false, false, true, false, true),
        (false, false, false, true, true, false),
    ] {
        playing.store(active, Ordering::Release);
        observed.refuse.store(refuse, Ordering::Release);
        rejected_predecessor.store(rejected, Ordering::Release);
        refuse_at_callback.store(callback_refusal, Ordering::Release);
        let control = hex_export::ExportControl::default();
        if cancel {
            assert!(control.cancel());
        }
        service
            .submit(Request::BounceArrangement {
                project_generation: 0,
                revision: revision + u64::from(stale),
                target: hex_project::BounceTarget::Track(original.state.project.tracks()[0].id()),
                in_place: true,
                adoption: hex_project::BounceAdoption::NewTracks,
                control: control.clone(),
            })
            .unwrap();
        let event = receive();
        assert!(event.bounce_complete.as_ref().unwrap().same_job(&control));
        assert!(event.playback.is_none(), "native custody stays out of UI");
        if stale || refuse || cancel || callback_refusal {
            assert!(event.error.is_some());
            assert_eq!(event.state.project, original.state.project);
            assert_eq!(event.state.revision, revision);
            if callback_refusal {
                assert!(event.error.unwrap().contains("bounce playback refused"));
            }
            if bounces.exists() {
                assert!(bounces.read_dir().unwrap().next().is_none());
            }
        } else {
            assert!(event.error.is_none(), "{:?}", event.error);
            assert!(event.state.project.clip(clip).is_none());
            if let Some(id) = console {
                let cell = event.state.project.session_audio_clip(id).unwrap();
                assert_eq!(
                    cell.loop_range(),
                    Some(hex_project::SessionAudioLoop::new(3, 5).unwrap())
                );
                assert!(event.state.project.tracks()[0].devices().is_empty());
            }
            let bounced = &event.state.project.tracks()[0].clips()[0];
            assert_eq!(
                bounced.duration(),
                original.state.project.tracks()[0].clips()[0].duration()
            );
            assert!(
                event
                    .state
                    .project
                    .asset(bounced.asset())
                    .unwrap()
                    .path()
                    .starts_with(std::fs::canonicalize(root).unwrap())
            );
        }
    }
    assert!(matches!(
        observed.publications.lock().unwrap().last().unwrap().1,
        ResidentPublicationPolicy::ArrangementEdit
    ));
    playing.store(false, Ordering::Release);
    service.submit(Request::Undo).unwrap();
    let undo = receive();
    assert!(undo.error.is_none(), "{:?}", undo.error);
    assert_eq!(
        undo.state.project.snapshot().tracks,
        original.state.project.snapshot().tracks
    );
    assert_eq!(
        undo.state.project.snapshot().session,
        original.state.project.snapshot().session
    );
    assert!(matches!(
        observed.publications.lock().unwrap().last().unwrap().1,
        ResidentPublicationPolicy::ArrangementEdit
    ));
    playing.store(true, Ordering::Release);
    service.submit(Request::Redo).unwrap();
    let redo = receive();
    assert!(redo.error.is_none(), "{:?}", redo.error);
    assert!(redo.state.project.clip(clip).is_none());
    if let Some(id) = console {
        assert_eq!(
            redo.state
                .project
                .session_audio_clip(id)
                .unwrap()
                .loop_range(),
            Some(hex_project::SessionAudioLoop::new(3, 5).unwrap())
        );
    }
    assert!(matches!(
        observed.publications.lock().unwrap().last().unwrap().1,
        ResidentPublicationPolicy::ArrangementEdit
    ));
}

#[test]
fn resident_sampler_clip_and_console_bounces_keep_main_live_and_refusal_atomic() {
    for whole_track in [false, true] {
        resident_sampler_console_bounce_case(whole_track);
    }
}
fn resident_sampler_console_bounce_case(whole_track: bool) {
    fn context(revision: u64) -> hex_engine::AudioSourceContext {
        hex_engine::AudioSourceContext {
            project_generation: 0,
            editor_revision: revision,
        }
    }
    fn edit(
        session: &mut Session,
        sink: &mut FenceSink,
        current: &mut Snapshot,
        command: Command,
        revision: u64,
    ) -> Created {
        let (created, next) = session
            .command_resident_snapshot(
                command,
                context(revision),
                sink,
                sampler_export::Admission::default(),
                Some(current),
            )
            .unwrap();
        *current = next;
        created
    }
    let files = sampler_export::tests::Files::new(false);
    let mut session = interactive_sampler_session(&files);
    if whole_track {
        // Whole-device bakes reserve the bounded 30-second tail/decode horizon;
        // the tiny clip-conversion fixture otherwise admits only 1024 frames.
        session.max_resident_frames = 2_000_000;
        let reservation = session.native_reservation.as_mut().unwrap();
        reservation.storage.max_retained_bytes = 128 * 1024 * 1024;
        reservation.storage.max_construction_peak_bytes = 256 * 1024 * 1024;
        reservation.max_scan_frames = 2_000_000;
    }
    let track = session.project().tracks()[0].id();
    let observed = Arc::new(Observed::default());
    let mut sink = FenceSink {
        inner: OfflineSink {
            observed: observed.clone(),
            pending: None,
        },
        playing: Arc::new(AtomicBool::new(false)),
        rejected_predecessor: Arc::default(),
        refuse_at_callback: Arc::default(),
    };
    let mut snapshot = session
        .resident_seek_inputs(sampler_export::Admission::default(), None, None)
        .unwrap()
        .prepare_for_session(session.project(), &session, &mut sink, context(0))
        .unwrap();
    let length = hex_project::BeatTime::from_ratio(1, 100).unwrap();
    let Created::Clip(clip) = edit(
        &mut session,
        &mut sink,
        &mut snapshot,
        Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: hex_project::BeatTime::ZERO,
            length,
        }),
        1,
    ) else {
        panic!("clip")
    };
    edit(
        &mut session,
        &mut sink,
        &mut snapshot,
        Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: hex_project::BeatTime::ZERO,
            duration: length,
            pitch: 60,
            channel: 0,
            velocity: 127,
        }),
        2,
    );
    let main = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap()
    .with_output_gain_db(-6.0)
    .unwrap();
    edit(
        &mut session,
        &mut sink,
        &mut snapshot,
        Command::from(hex_project::DeviceCommand::InsertMainDevice {
            before: None,
            state: main,
        }),
        3,
    );
    let (render_clip, bounce_revision) = if whole_track {
        let Created::Scene(scene) = edit(
            &mut session,
            &mut sink,
            &mut snapshot,
            Command::from(hex_project::ClipCommand::AddScene {
                name: "console sampler".into(),
            }),
            4,
        ) else {
            panic!("scene")
        };
        let Created::SessionClip(cell) = edit(
            &mut session,
            &mut sink,
            &mut snapshot,
            Command::from(hex_project::ClipCommand::CopyArrangementMidiToSession {
                source: clip,
                scene,
            }),
            5,
        ) else {
            panic!("cell")
        };
        edit(
            &mut session,
            &mut sink,
            &mut snapshot,
            Command::from(hex_project::ClipCommand::SetSessionMidiClipSource {
                clip: cell,
                source_length: length,
                source_start: hex_project::BeatTime::ZERO,
                loop_start: hex_project::BeatTime::ZERO,
                loop_end: length,
                looping: true,
            }),
            6,
        );
        (cell, 7)
    } else {
        (clip, 4)
    };
    let original = session.project().clone();
    let original_bytes = std::fs::read(files.source()).unwrap();
    let frames = if whole_track {
        session
            .project()
            .tempo_map()
            .beat_to_frame(
                session
                    .project()
                    .console_midi_bounce_length(render_clip)
                    .unwrap(),
            )
            .unwrap() as usize
    } else {
        session.project().midi_bounce_range(clip).unwrap().1 as usize
    };
    let render = |snapshot: &Snapshot| {
        let mut runtime = super::super::playback_with_loop(snapshot, None).unwrap();
        if whole_track {
            runtime
                .try_apply_action(hex_engine::PlaybackAction::Session(
                    hex_engine::SessionPlaybackCommand::LaunchClip {
                        clip: render_clip,
                        quantization: hex_engine::LaunchQuantization::Immediate,
                    },
                ))
                .unwrap();
        }
        runtime
            .try_apply_action(hex_engine::PlaybackAction::Transport(
                hex_engine::PlaybackCommand::Play,
            ))
            .unwrap();
        let mut pcm = vec![[0.0; 2]; frames];
        runtime.render(&mut pcm).unwrap();
        pcm
    };
    let expected = render(&snapshot);
    assert!(expected.iter().flatten().any(|v| v.abs() > 0.001));
    let mut current = Some(snapshot);
    let bounce = |session: &mut Session, sink: &mut FenceSink, current: &mut Option<Snapshot>| {
        if whole_track {
            let control = hex_export::ExportControl::default();
            let cancellation = crate::service::RequestCancellation::new(
                Arc::new(AtomicBool::new(false)),
                Arc::new(std::sync::atomic::AtomicU64::new(0)),
                0,
            );
            super::super::bounce::bounce_arrangement(
                session,
                super::super::bounce::ResidentBounceContext {
                    target: hex_project::BounceTarget::Track(track),
                    in_place: true,
                    adoption: hex_project::BounceAdoption::NewTracks,
                    directory: files.source().parent().unwrap(),
                    control: &control,
                    cancellation: &cancellation,
                    context: context(bounce_revision),
                    admission: sampler_export::Admission::default(),
                    auto_color_group_tracks: false,
                },
                sink,
                current,
            )
        } else {
            super::super::bounce::bounce_clip(
                session,
                clip,
                files.source().parent().unwrap(),
                context(bounce_revision),
                sink,
                sampler_export::Admission::default(),
                current,
            )
        }
    };
    observed.refuse.store(true, Ordering::Release);
    assert!(bounce(&mut session, &mut sink, &mut current).is_err());
    assert_eq!(session.project(), &original);
    assert_eq!(std::fs::read(files.source()).unwrap(), original_bytes);
    observed.refuse.store(false, Ordering::Release);
    bounce(&mut session, &mut sink, &mut current).unwrap();
    let actual = render(current.as_ref().unwrap());
    let error = actual
        .iter()
        .flatten()
        .zip(expected.iter().flatten())
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        error < 1e-6,
        "resource-backed clip conversion changed PCM: {error}"
    );
    if whole_track {
        assert!(
            session
                .project()
                .track(track)
                .unwrap()
                .instrument()
                .is_none()
        );
        assert!(
            session
                .project()
                .session_audio_clip(render_clip)
                .unwrap()
                .loop_range()
                .is_some()
        );
    }
    assert_eq!(session.project().main_devices(), original.main_devices());
    let mut retained_sources = original.snapshot().native_sources;
    if whole_track {
        for source in &mut retained_sources {
            if source.receiver == Some(track.value()) {
                source.receiver = None;
            }
        }
    }
    assert_eq!(
        session.project().snapshot().native_sources,
        retained_sources
    );
}

#[test]
fn resident_multi_track_bounce_spills_when_admission_headroom_is_tight() {
    let files = sampler_export::tests::Files::new(false);
    let mut session = interactive_sampler_session(&files);
    // Keep max_resident_frames tight enough that decoding all 4 bounced tracks
    // into resident PCM alongside the existing sampler media would exceed it,
    // while giving a source_plan_reservation so parallel bounce spills cleanly.
    session.max_resident_frames = 10_000;
    let reservation = session.native_reservation.as_mut().unwrap();
    reservation.storage.max_retained_bytes = 32 * 1024 * 1024;
    reservation.storage.max_construction_peak_bytes = 48 * 1024 * 1024;
    reservation.max_scan_frames = 2_000_000;
    session.source_reservation = Some(
        crate::SourcePlanReservation {
            reader: hex_media::VerifiedWavReaderLimits {
                reader: hex_media::WavReaderLimits {
                    max_file_bytes: crate::MAX_STREAMED_FILE_BYTES,
                    max_source_frames: crate::MAX_STREAMED_SOURCE_FRAMES,
                    max_header_count: 32,
                    max_window_frames: 4096,
                },
                max_manifest_bytes: 1024 * 1024,
            },
            max_retained_sources: 64,
            max_path_bytes: 1024 * 1024,
            max_manifest_bytes: 8 * 1024 * 1024,
        }
        .validate()
        .unwrap(),
    );
    let observed = Arc::new(Observed::default());
    let mut sink = FenceSink {
        inner: OfflineSink {
            observed: Arc::clone(&observed),
            pending: None,
        },
        playing: Arc::new(AtomicBool::new(false)),
        rejected_predecessor: Arc::default(),
        refuse_at_callback: Arc::default(),
    };
    let ctx = |revision: u64| hex_engine::AudioSourceContext {
        project_generation: 0,
        editor_revision: revision,
    };
    let mut current = Some(
        session
            .resident_seek_inputs(sampler_export::Admission::default(), None, None)
            .unwrap()
            .prepare_for_session(session.project(), &session, &mut sink, ctx(0))
            .unwrap(),
    );
    let mut tracks = Vec::new();
    let mut rev = 1_u64;
    for i in 0..4 {
        let (Created::Track(track), next) = session
            .command_resident_snapshot(
                Command::from(hex_project::TrackCommand::InsertTrackWithDevice {
                    name: format!("tight-{i}"),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: hex_project::default_instrument_state().unwrap(),
                }),
                ctx(rev),
                &mut sink,
                sampler_export::Admission::default(),
                current.as_ref(),
            )
            .unwrap()
        else {
            panic!("track")
        };
        current = Some(next);
        rev += 1;
        let length = hex_project::BeatTime::ONE;
        let (Created::Clip(clip), next) = session
            .command_resident_snapshot(
                Command::from(hex_project::MidiCommand::PlaceMidiClip {
                    track,
                    start: hex_project::BeatTime::ZERO,
                    length,
                }),
                ctx(rev),
                &mut sink,
                sampler_export::Admission::default(),
                current.as_ref(),
            )
            .unwrap()
        else {
            panic!("clip")
        };
        current = Some(next);
        rev += 1;
        let (_, next) = session
            .command_resident_snapshot(
                Command::from(hex_project::MidiCommand::AddMidiNote {
                    clip,
                    start: hex_project::BeatTime::ZERO,
                    duration: hex_project::BeatTime::from_raw(length.raw() / 4),
                    pitch: 60 + i as u8,
                    channel: 0,
                    velocity: 100,
                }),
                ctx(rev),
                &mut sink,
                sampler_export::Admission::default(),
                current.as_ref(),
            )
            .unwrap();
        current = Some(next);
        rev += 1;
        tracks.push(track);
    }

    let control = hex_export::ExportControl::default();
    let cancellation = crate::service::RequestCancellation::new(
        Arc::new(AtomicBool::new(false)),
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
        0,
    );
    let result = super::super::bounce::bounce_arrangement(
        &mut session,
        super::super::bounce::ResidentBounceContext {
            target: hex_project::BounceTarget::Tracks(tracks.clone()),
            in_place: true,
            adoption: hex_project::BounceAdoption::NewTracks,
            directory: files.source().parent().unwrap(),
            control: &control,
            cancellation: &cancellation,
            context: ctx(rev),
            admission: sampler_export::Admission::default(),
            auto_color_group_tracks: false,
        },
        &mut sink,
        &mut current,
    );
    assert!(
        result.is_ok(),
        "unexpected bounce failure: {:?}",
        result.err()
    );
    assert_eq!(session.verified_sources.len(), tracks.len());
    for track in tracks {
        let row = session.project().track(track).unwrap();
        assert_eq!(row.clips().len(), 1);
        assert!(row.instrument().is_none());
    }
}

#[test]
fn in_place_bounce_and_history_succeed_with_live_midi_input_and_audition() {
    for is_playing in [false, true] {
        let files = sampler_export::tests::Files::new(true);
        let observed = Arc::new(Observed::default());
        let playing = Arc::new(AtomicBool::new(is_playing));
        let mut sink = FenceSink {
            inner: OfflineSink {
                observed: observed.clone(),
                pending: None,
            },
            playing: playing.clone(),
            rejected_predecessor: Arc::default(),
            refuse_at_callback: Arc::default(),
        };
        let mut session = Session::new(48_000, 16, 2_000_000)
            .unwrap()
            .with_native_reservation(crate::ResidentNativeReservation {
                storage: hex_engine::AudioStorageLedgerReservation {
                    data_rows: 512,
                    handle_rows: 128,
                    root_rows: 128,
                    max_retained_bytes: hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 4,
                    max_construction_peak_bytes: hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES
                        * 6,
                },
                max_scan_frames: 2_000_000,
            })
            .unwrap();
        let ctx = |rev| hex_engine::AudioSourceContext {
            project_generation: 3,
            editor_revision: rev,
        };
        let mut rev = 1u64;
        let mut current = None;

        // Vector admits live expression on both tracks without rebuilding an
        // Operator bank on every history step. Sine would drop expression.
        let instrument_state = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Instrument,
            hex_devices::operator_state::OPERATOR_TYPE_ID,
        )
        .unwrap();

        // Track 1: instrument track to bounce in place.
        let (Created::Track(track1), next) = session
            .command_resident_snapshot(
                Command::from(hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "bounce-me".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: instrument_state.clone(),
                }),
                ctx(rev),
                &mut sink,
                sampler_export::Admission::default(),
                current.as_ref(),
            )
            .unwrap()
        else {
            panic!("track1");
        };
        current = Some(next);
        rev += 1;

        let length = hex_project::BeatTime::ONE;
        let (Created::Clip(clip1), next) = session
            .command_resident_snapshot(
                Command::from(hex_project::MidiCommand::PlaceMidiClip {
                    track: track1,
                    start: hex_project::BeatTime::ZERO,
                    length,
                }),
                ctx(rev),
                &mut sink,
                sampler_export::Admission::default(),
                current.as_ref(),
            )
            .unwrap()
        else {
            panic!("clip1");
        };
        current = Some(next);
        rev += 1;

        let (_, next) = session
            .command_resident_snapshot(
                Command::from(hex_project::MidiCommand::AddMidiNote {
                    clip: clip1,
                    start: hex_project::BeatTime::ZERO,
                    duration: hex_project::BeatTime::from_raw(length.raw() / 2),
                    pitch: 60,
                    channel: 0,
                    velocity: 100,
                }),
                ctx(rev),
                &mut sink,
                sampler_export::Admission::default(),
                current.as_ref(),
            )
            .unwrap();
        current = Some(next);
        rev += 1;

        // Track 2: separate instrument track that keeps live MIDI input while track 1 bounces.
        let (Created::Track(track2), next) = session
            .command_resident_snapshot(
                Command::from(hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "live-midi".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: instrument_state,
                }),
                ctx(rev),
                &mut sink,
                sampler_export::Admission::default(),
                current.as_ref(),
            )
            .unwrap()
        else {
            panic!("track2");
        };
        current = Some(next);
        rev += 1;

        let track1_inst = session
            .project()
            .track(track1)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        let track2_inst = session
            .project()
            .track(track2)
            .unwrap()
            .instrument()
            .unwrap()
            .id();

        // Capture pure authored synthesis before attaching live MIDI/audition so we
        // can prove the offline bounce never captures live keys or reference tones.
        let render_authored = |snapshot: &Snapshot| -> Vec<[f32; 2]> {
            let mut runtime = Playback::try_from_prepared_with_device_resources(
                Arc::clone(&snapshot.prepared),
                &snapshot.resources,
            )
            .unwrap();
            runtime.apply(hex_engine::PlaybackCommand::Play);
            let mut pcm = vec![[0.0; 2]; 4_096];
            runtime.render(&mut pcm).unwrap();
            pcm
        };
        let expected_authored = render_authored(current.as_ref().unwrap());
        assert!(
            expected_authored.iter().flatten().any(|v| v.abs() > 0.001),
            "authored track1 MIDI clip must produce audible synthesis"
        );

        // Subtest A: live MIDI keyboard + controller expression on track2, plus tuning audition.
        let kb_t2 = Arc::new(hex_live_input::ComputerKeyboardInput::default());
        let expr_t2 = Arc::new(hex_engine::live_expression::LiveExpressionInput::new(
            3,
            track2,
            track2_inst,
        ));
        let audition = Arc::new(hex_engine::tuning_audition::TuningAuditionInput::new(3));
        kb_t2.set_key(0, Some((64, 100, 1))).unwrap();
        audition.set_key(0, Some((67, 100, 1))).unwrap();
        {
            let snap = current.as_mut().unwrap();
            snap.inputs.keyboard = Some((track2, Arc::clone(&kb_t2)));
            snap.inputs.expression = Some(Arc::clone(&expr_t2));
            snap.inputs.audition = Some(Arc::clone(&audition));
        }

        let control = hex_export::ExportControl::default();
        let cancellation = crate::service::RequestCancellation::new(
            Arc::new(AtomicBool::new(false)),
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            0,
        );
        super::super::bounce::bounce_arrangement(
            &mut session,
            super::super::bounce::ResidentBounceContext {
                target: hex_project::BounceTarget::Track(track1),
                in_place: true,
                adoption: hex_project::BounceAdoption::NewTracks,
                directory: files.source().parent().unwrap(),
                control: &control,
                cancellation: &cancellation,
                context: ctx(rev),
                admission: sampler_export::Admission::default(),
                auto_color_group_tracks: false,
            },
            &mut sink,
            &mut current,
        )
        .unwrap_or_else(|err| {
            panic!("in-place bounce failed with live inputs (playing={is_playing}): {err}")
        });
        rev += 1;

        assert!(
            session
                .project()
                .track(track1)
                .unwrap()
                .instrument()
                .is_none()
        );
        let snap = current.as_ref().unwrap();
        assert!(snap.inputs.keyboard.is_some());
        assert!(snap.inputs.expression.is_some());
        assert!(snap.inputs.audition.is_some());
        assert!(!kb_t2.is_cancelled());
        assert!(!expr_t2.is_cancelled());
        assert!(!audition.is_cancelled());

        // Undo and Redo of in-place bounce succeed while all live inputs stay active.
        super::super::bounce::bounce_history(
            &mut session,
            false,
            ctx(rev),
            &mut sink,
            sampler_export::Admission::default(),
            &mut current,
            None,
        )
        .unwrap_or_else(|err| {
            panic!("bounce undo failed with live inputs (playing={is_playing}): {err}")
        });
        rev += 1;
        assert!(
            session
                .project()
                .track(track1)
                .unwrap()
                .instrument()
                .is_some()
        );
        assert!(!kb_t2.is_cancelled());
        assert!(!expr_t2.is_cancelled());
        assert!(!audition.is_cancelled());

        super::super::bounce::bounce_history(
            &mut session,
            true,
            ctx(rev),
            &mut sink,
            sampler_export::Admission::default(),
            &mut current,
            None,
        )
        .unwrap_or_else(|err| {
            panic!("bounce redo failed with live inputs (playing={is_playing}): {err}")
        });
        rev += 1;
        assert!(
            session
                .project()
                .track(track1)
                .unwrap()
                .instrument()
                .is_none()
        );
        assert!(!kb_t2.is_cancelled());
        assert!(!expr_t2.is_cancelled());
        assert!(!audition.is_cancelled());

        // Subtest B: live MIDI keyboard + expression bound to track1 itself (the bounced track).
        super::super::bounce::bounce_history(
            &mut session,
            false,
            ctx(rev),
            &mut sink,
            sampler_export::Admission::default(),
            &mut current,
            None,
        )
        .unwrap();
        rev += 1;

        let kb_t1 = Arc::new(hex_live_input::ComputerKeyboardInput::default());
        let expr_t1 = Arc::new(hex_engine::live_expression::LiveExpressionInput::new(
            3,
            track1,
            track1_inst,
        ));
        kb_t1.set_key(0, Some((72, 127, 1))).unwrap();
        {
            let snap = current.as_mut().unwrap();
            snap.inputs.keyboard = Some((track1, Arc::clone(&kb_t1)));
            snap.inputs.expression = Some(Arc::clone(&expr_t1));
            snap.inputs.audition = Some(Arc::clone(&audition));
        }

        let control_b = hex_export::ExportControl::default();
        super::super::bounce::bounce_arrangement(
            &mut session,
            super::super::bounce::ResidentBounceContext {
                target: hex_project::BounceTarget::Track(track1),
                in_place: true,
                adoption: hex_project::BounceAdoption::NewTracks,
                directory: files.source().parent().unwrap(),
                control: &control_b,
                cancellation: &cancellation,
                context: ctx(rev),
                admission: sampler_export::Admission::default(),
                auto_color_group_tracks: false,
            },
            &mut sink,
            &mut current,
        )
        .unwrap_or_else(|err| {
            panic!("in-place bounce of live-armed track failed (playing={is_playing}): {err}")
        });
        rev += 1;

        let snap = current.as_ref().unwrap();
        assert!(snap.inputs.keyboard.is_none());
        assert!(snap.inputs.expression.is_none());
        assert!(snap.inputs.audition.is_some());
        assert!(kb_t1.is_cancelled());
        assert!(expr_t1.is_cancelled());
        assert!(!audition.is_cancelled());
        let baked_pcm = render_authored(snap);
        let max_diff = baked_pcm
            .iter()
            .flatten()
            .zip(expected_authored.iter().flatten())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_diff < 1e-6,
            "baked PCM must match pure authored synthesis despite held live MIDI/audition: {max_diff}"
        );

        // Undo restores track1's instrument cleanly with audition still active.
        super::super::bounce::bounce_history(
            &mut session,
            false,
            ctx(rev),
            &mut sink,
            sampler_export::Admission::default(),
            &mut current,
            None,
        )
        .unwrap();
        assert!(
            session
                .project()
                .track(track1)
                .unwrap()
                .instrument()
                .is_some()
        );
        assert!(!audition.is_cancelled());
    }
}

#[test]
fn bounce_arrangement_respects_auto_color_group_tracks_setting() {
    for resident in [false, true] {
        let files = sampler_export::tests::Files::new(true);
        let root = files.source().parent().unwrap();
        let service = if resident {
            let observed = Arc::new(Observed::default());
            let playing = Arc::new(AtomicBool::new(false));
            let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
            Service::with_audio_sink_and_native_reservation(
                16,
                2_000_000,
                Some(root.join("recovery/untitled.hex-journal")),
                Box::new(FenceSink {
                    inner: OfflineSink {
                        observed,
                        pending: None,
                    },
                    playing,
                    rejected_predecessor: Arc::default(),
                    refuse_at_callback: Arc::default(),
                }),
                crate::ResidentNativeReservation {
                    storage: hex_engine::AudioStorageLedgerReservation {
                        data_rows: 512,
                        handle_rows: 128,
                        root_rows: 128,
                        max_retained_bytes: retained,
                        max_construction_peak_bytes: retained
                            + hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
                    },
                    max_scan_frames: 2_000_000,
                },
            )
            .unwrap()
        } else {
            Service::with_recovery(
                48_000,
                16,
                2_000_000,
                root.join("recovery/untitled.hex-journal"),
            )
            .unwrap()
        };
        let receive = || {
            service
                .events
                .recv_timeout(crate::test_wait::HANG_BOUND)
                .unwrap()
        };
        let _ = receive();
        let submit = |request: Request| {
            service.submit(request).unwrap();
            let event = receive();
            assert!(
                event.error.is_none(),
                "resident={resident}: {:?}",
                event.error
            );
            event
        };

        let imported = submit(Request::Import(files.source().to_owned()));
        let track_a = imported.state.project.tracks()[0].id();
        let clip_a = imported.state.project.tracks()[0].clips()[0].id();
        let clip_end = imported.state.project.tracks()[0].clips()[0].duration();

        let grouped = submit(Request::Edit(Command::from(
            hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[track_a]).unwrap(),
                name: "bus".into(),
            },
        )));
        let Some(Created::Track(group)) = grouped.created else {
            panic!("expected group");
        };
        submit(Request::Edit(Command::from(
            hex_project::TrackCommand::SetTrackColor {
                track: group,
                color: hex_project::ElementColor::Cyan,
            },
        )));
        let styled = submit(Request::Edit(Command::from(
            hex_project::TrackCommand::SetTrackColor {
                track: track_a,
                color: hex_project::ElementColor::Amber,
            },
        )));

        // Auto-color OFF: new-track clip bounce keeps source track color (Amber).
        service.set_auto_color_group_tracks(false);
        let bounce_off = submit(Request::BounceArrangement {
            project_generation: 0,
            revision: styled.state.revision,
            target: hex_project::BounceTarget::Clips(vec![clip_a]),
            in_place: false,
            adoption: hex_project::BounceAdoption::NewTracks,
            control: hex_export::ExportControl::default(),
        });
        let Some(Created::Clips {
            first: clip_off, ..
        }) = bounce_off.created
        else {
            panic!("expected bounced clip");
        };
        let track_off = bounce_off
            .state
            .project
            .tracks()
            .iter()
            .find(|t| t.clips().iter().any(|c| c.id() == clip_off))
            .unwrap();
        assert_eq!(track_off.parent_group(), Some(group));
        assert_eq!(track_off.color(), hex_project::ElementColor::Amber);

        let undone = submit(Request::Undo);

        // Auto-color ON: new-track clip bounce adopts parent group color (Cyan).
        service.set_auto_color_group_tracks(true);
        let bounce_on = submit(Request::BounceArrangement {
            project_generation: 0,
            revision: undone.state.revision,
            target: hex_project::BounceTarget::Clips(vec![clip_a]),
            in_place: false,
            adoption: hex_project::BounceAdoption::NewTracks,
            control: hex_export::ExportControl::default(),
        });
        let Some(Created::Clips { first: clip_on, .. }) = bounce_on.created else {
            panic!("expected bounced clip");
        };
        let track_on = bounce_on
            .state
            .project
            .tracks()
            .iter()
            .find(|t| t.clips().iter().any(|c| c.id() == clip_on))
            .unwrap();
        assert_eq!(track_on.parent_group(), Some(group));
        assert_eq!(
            track_on.color(),
            hex_project::ElementColor::Cyan,
            "resident={resident}: clip bounce should inherit group color when flag is enabled"
        );

        let undone_again = submit(Request::Undo);

        // Auto-color ON: merged-range bounce inside group adopts parent group color (Cyan).
        let merged_on = submit(Request::BounceArrangement {
            project_generation: 0,
            revision: undone_again.state.revision,
            target: hex_project::BounceTarget::MergedRange {
                range: hex_project::TimeRange::new(vec![track_a], 0, clip_end).unwrap(),
                expand_groups: true,
            },
            in_place: false,
            adoption: hex_project::BounceAdoption::NewTracksMutingSources,
            control: hex_export::ExportControl::default(),
        });
        let Some(Created::Clips {
            first: merged_clip, ..
        }) = merged_on.created
        else {
            panic!("expected merged bounce clip");
        };
        let merged_track = merged_on
            .state
            .project
            .tracks()
            .iter()
            .find(|t| t.clips().iter().any(|c| c.id() == merged_clip))
            .unwrap();
        assert_eq!(merged_track.parent_group(), Some(group));
        assert_eq!(
            merged_track.color(),
            hex_project::ElementColor::Cyan,
            "resident={resident}: merged bounce should inherit group color when flag is enabled"
        );
    }
}

#[test]
fn paste_bounce_renders_copied_clips_and_ranges_onto_target_track_keeping_target_devices() {
    let files = sampler_export::tests::Files::new(true);
    let root = files.source().parent().unwrap();
    let service = Service::with_recovery(
        48_000,
        16,
        2_000_000,
        root.join("recovery/paste-bounce.hex-journal"),
    )
    .unwrap();
    let recv_event = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    };
    let submit = |request: Request| {
        service.submit(request).unwrap();
        let event = recv_event();
        assert!(event.error.is_none(), "unexpected error: {:?}", event.error);
        event
    };
    let _ = recv_event();

    // Empty clipboard refusal returns a clean lowercase error without altering revision.
    let empty_track = submit(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "dest".into(),
        },
    )));
    let dest = empty_track.state.project.tracks()[0].id();
    service
        .submit(Request::PasteBounce {
            project_generation: 0,
            revision: empty_track.state.revision,
            track: dest,
            frame: 0,
            control: hex_export::ExportControl::default(),
        })
        .unwrap();
    let refused = recv_event();
    assert!(
        refused
            .error
            .as_deref()
            .is_some_and(|e| e.contains("clipboard is empty")),
        "expected empty clipboard refusal, got {:?}",
        refused.error
    );

    // Import an audio source track and add a Gain device on it (+6 dB => 2x amplitude),
    // plus a second instrument track with a MIDI note, and keep a device + exterior clip on `dest`.
    let imported = submit(Request::Import(files.source().to_path_buf()));
    let src_audio = imported.state.project.tracks()[1].id();
    let src_clip = imported.state.project.track(src_audio).unwrap().clips()[0].id();
    let clip_len = imported.state.project.clip(src_clip).unwrap().duration();

    // Put a Gain device on `dest` and an exterior clip far to the right so we verify both stay intact.
    let dest_asset = imported.state.project.clip(src_clip).unwrap().asset();
    submit(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track: dest,
            before: None,
            state: hex_engine::default_native_device_state(hex_engine::DeviceTypeId::from_static(
                "hex.utility",
            ))
            .unwrap(),
        },
    )));
    let dest_setup = submit(Request::Edit(Command::from(
        hex_project::ClipCommand::PlaceClip {
            track: dest,
            asset: dest_asset,
            start: 48_000 * 2,
            duration: clip_len,
            source_offset: 0,
            source_length: clip_len,
            looping: false,
        },
    )));
    let dest_device_id = dest_setup.state.project.track(dest).unwrap().devices()[0].id();
    let dest_exterior_id = dest_setup.state.project.track(dest).unwrap().clips()[0].id();

    // Add a second source track with a MIDI clip and native instrument so we test
    // single-clip MIDI paste-bounce and multi-track range merge paste-bounce.
    let midi_track_ev = submit(Request::Edit(Command::from(
        hex_project::TrackCommand::InsertTrackWithDevice {
            name: "synth".into(),
            before_track: None,
            slot: hex_project::TrackDeviceSlot::Instrument,
            state: hex_project::default_instrument_state().unwrap(),
        },
    )));
    let src_midi = midi_track_ev.state.project.tracks().last().unwrap().id();
    let midi_clip_ev = submit(Request::Edit(Command::from(
        hex_project::MidiCommand::PlaceMidiClip {
            track: src_midi,
            start: hex_project::BeatTime::ZERO,
            length: hex_project::BeatTime::ONE,
        },
    )));
    let Some(Created::Clip(midi_clip_id)) = midi_clip_ev.created else {
        panic!("expected midi clip");
    };
    let with_note = submit(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiNote {
            clip: midi_clip_id,
            pitch: 60,
            channel: 0,
            start: hex_project::BeatTime::ZERO,
            duration: hex_project::BeatTime::ONE,
            velocity: 100,
        },
    )));

    // 1. Copy the MIDI clip and paste-bounce it onto `dest` at frame 0.
    let copied = submit(Request::CopyClips(vec![midi_clip_id]));
    let pasted = submit(Request::PasteBounce {
        project_generation: 0,
        revision: copied.state.revision,
        track: dest,
        frame: 0,
        control: hex_export::ExportControl::default(),
    });
    assert!(pasted.bounce_complete.is_some());
    let Some(Created::Clip(bounced_midi_clip)) = pasted.created else {
        panic!(
            "expected Created::Clip from PasteBounce, got {:?}",
            pasted.created
        );
    };
    let dest_track = pasted.state.project.track(dest).unwrap();
    assert_eq!(dest_track.devices().len(), 1);
    assert_eq!(dest_track.devices()[0].id(), dest_device_id);
    assert!(
        dest_track
            .clips()
            .iter()
            .any(|c| c.id() == dest_exterior_id),
        "exterior clip on target track must stay intact"
    );
    let bounced_clip = pasted.state.project.clip(bounced_midi_clip).unwrap();
    assert_eq!(bounced_clip.start(), 0);
    let bounced_asset = pasted.state.project.asset(bounced_clip.asset()).unwrap();
    let rendered = hex_media::decode_audio_file(
        bounced_asset.path(),
        hex_media::Limits::new(64 * 1024 * 1024, 2_000_000),
    )
    .unwrap();
    assert!(
        rendered
            .audio()
            .frames()
            .iter()
            .any(|[l, r]| l.abs().max(r.abs()) > 1e-4),
        "pasted MIDI bounce must render audible instrument output"
    );
    // Original MIDI clip remains active and untouched.
    assert!(pasted.state.project.midi_clip(midi_clip_id).is_some());

    // Undo removes the pasted bounced clip in one step.
    let undone = submit(Request::Undo);
    assert_eq!(undone.state.project.track(dest).unwrap().clips().len(), 1);
    assert_eq!(
        undone.state.project.track(dest).unwrap().clips()[0].id(),
        dest_exterior_id
    );
    let _ = with_note;

    // 2. Copy a multi-track time range across [src_audio, src_midi] and paste-bounce onto `dest`.
    let range_span = clip_len.min(12_000);
    let range = hex_project::TimeRange::new(vec![src_audio, src_midi], 0, range_span).unwrap();
    let copied_range = submit(Request::CopyTimeRange(range));
    let pasted_range = submit(Request::PasteBounce {
        project_generation: 0,
        revision: copied_range.state.revision,
        track: dest,
        frame: range_span,
        control: hex_export::ExportControl::default(),
    });
    assert!(pasted_range.bounce_complete.is_some());
    let Some(Created::Clip(merged_clip_id)) = pasted_range.created else {
        panic!("expected Created::Clip from range PasteBounce");
    };
    let merged_clip = pasted_range.state.project.clip(merged_clip_id).unwrap();
    assert_eq!(
        (merged_clip.start(), merged_clip.duration()),
        (range_span, range_span)
    );
    let merged_asset = pasted_range
        .state
        .project
        .asset(merged_clip.asset())
        .unwrap();
    let merged_audio = hex_media::decode_audio_file(
        merged_asset.path(),
        hex_media::Limits::new(64 * 1024 * 1024, 2_000_000),
    )
    .unwrap();
    assert!(
        merged_audio
            .audio()
            .frames()
            .iter()
            .any(|[l, r]| l.abs().max(r.abs()) > 1e-4),
        "multi-track range paste bounce must render merged wet audio"
    );
    let dest_after_range = pasted_range.state.project.track(dest).unwrap();
    assert_eq!(dest_after_range.devices().len(), 1);
    assert_eq!(dest_after_range.devices()[0].id(), dest_device_id);
}
