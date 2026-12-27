//! Clip-clipboard paste and insert events carry the clips they created.
use super::service_tests::next_event;
use super::*;
use hex_project::BeatTime;

fn run(service: &Service, request: Request) -> Event {
    service.submit(request).unwrap();
    let event = next_event(service);
    assert!(event.error.is_none(), "{:?}", event.error);
    event
}

#[test]
fn unread_paste_observation_retains_the_newest_contiguous_state() {
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let added = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "track".into(),
        })),
    );
    let track = added.state.project.tracks()[0].id();
    let placed = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        })),
    );
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("placed clip")
    };
    run(&service, Request::CopyClips(vec![clip]));
    let first = run(
        &service,
        Request::PasteTimeRange {
            track,
            frame: 48_000,
        },
    );
    let second = run(
        &service,
        Request::PasteTimeRange {
            track,
            frame: 96_000,
        },
    );
    let observation = service.try_arrangement_edit_view().unwrap();
    let observed = observation.state.upgrade().unwrap();
    assert_eq!(
        observation.first_previous_revision + 1,
        first.state.revision
    );
    assert_eq!(observation.previous_revision, first.state.revision);
    assert_eq!(observed.revision, second.state.revision);
    assert_eq!(observed.project.track(track).unwrap().midi_clips().len(), 3);
    assert_eq!(first.state.revision + 1, second.state.revision);
}

#[test]
fn clip_paste_and_insert_events_report_created_clips() {
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let added = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "track".into(),
        })),
    );
    let track = added.state.project.tracks()[0].id();
    let mut clips = Vec::new();
    for start in [0, 1] {
        let placed = run(
            &service,
            Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::from_quarters(start).unwrap(),
                length: BeatTime::ONE,
            })),
        );
        let Some(Created::Clip(clip)) = placed.created else {
            panic!("placed clip")
        };
        clips.push(clip);
    }
    run(&service, Request::CopyClips(clips.clone()));
    let pasted = run(
        &service,
        Request::PasteTimeRange {
            track,
            frame: 480_000,
        },
    );
    let Some(Created::Clips { first, last }) = pasted.created else {
        panic!("paste reports clips: {:?}", pasted.created)
    };
    assert!(first > clips[1] && last > first);
    let midi = pasted.state.project.track(track).unwrap().midi_clips();
    assert!(midi.iter().any(|c| c.id() == first));
    assert!(midi.iter().any(|c| c.id() == last));

    run(&service, Request::CopyClips(vec![clips[0]]));
    let inserted = run(
        &service,
        Request::InsertTimeRange {
            track,
            frame: 960_000,
        },
    );
    let Some(Created::Clips { first: clip, last }) = inserted.created else {
        panic!("insert reports one clip: {:?}", inserted.created)
    };
    assert_eq!(clip, last);
    assert!(
        inserted
            .state
            .project
            .track(track)
            .unwrap()
            .midi_clips()
            .iter()
            .any(|c| c.id() == clip)
    );
}

#[test]
fn cut_clips_captures_and_removes_atomically_supports_paste_undo_and_refuses_invalid_inputs() {
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let source = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "source".into(),
        })),
    )
    .state
    .project
    .tracks()[0]
        .id();
    let target = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "target".into(),
        })),
    )
    .state
    .project
    .tracks()[1]
        .id();
    let mut clips = Vec::new();
    for start in [0, 2] {
        let placed = run(
            &service,
            Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track: source,
                start: BeatTime::from_quarters(start).unwrap(),
                length: BeatTime::ONE,
            })),
        );
        let Some(Created::Clip(clip)) = placed.created else {
            panic!("placed clip")
        };
        clips.push(clip);
    }

    let cut = run(&service, Request::CutClips(clips.clone()));
    assert_eq!(cut.status.as_deref(), Some("clips cut"));
    assert!(
        cut.state
            .project
            .track(source)
            .unwrap()
            .midi_clips()
            .is_empty()
    );

    // Malformed cuts refuse without replacing the previously captured clipboard.
    for invalid in [vec![], vec![clips[0]], vec![clips[0], clips[0]]] {
        service.submit(Request::CutClips(invalid)).unwrap();
        let refused = next_event(&service);
        assert!(refused.error.is_some());
    }

    let pasted = run(
        &service,
        Request::PasteTimeRange {
            track: target,
            frame: 48_000,
        },
    );
    let target_clips = pasted.state.project.track(target).unwrap().midi_clips();
    assert_eq!(target_clips.len(), 2);
    assert_eq!(
        target_clips[1].start().raw() - target_clips[0].start().raw(),
        BeatTime::from_quarters(2).unwrap().raw()
    );

    // Undo paste, then one atomic Undo restores both cut clips.
    run(&service, Request::Undo);
    let restored = run(&service, Request::Undo);
    assert_eq!(
        restored
            .state
            .project
            .track(source)
            .unwrap()
            .midi_clips()
            .len(),
        2
    );
    assert!(
        restored
            .state
            .project
            .track(target)
            .unwrap()
            .midi_clips()
            .is_empty()
    );
}

#[test]
fn paste_time_range_into_fills_selection_reports_births_and_noops_when_unaligned() {
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let mut tracks = Vec::new();
    for name in ["a", "b", "c"] {
        let added = run(
            &service,
            Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
                name: name.into(),
            })),
        );
        let Some(Created::Track(track)) = added.created else {
            panic!("track")
        };
        tracks.push(track);
    }
    let (t1, t2, t3) = (tracks[0], tracks[1], tracks[2]);
    let c1 = match run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: t1,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        })),
    )
    .created
    {
        Some(Created::Clip(id)) => id,
        _ => panic!("c1"),
    };
    let c2 = match run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: t2,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        })),
    )
    .created
    {
        Some(Created::Clip(id)) => id,
        _ => panic!("c2"),
    };

    // Single-track copy fills another single track and reports created clip births.
    run(&service, Request::CopyClips(vec![c1]));
    let filled = run(
        &service,
        Request::PasteTimeRangeInto(
            hex_project::TimeRange::new(vec![t3], 48_000, 120_000).unwrap(),
        ),
    );
    assert_eq!(filled.status.as_deref(), Some("clips pasted"));
    assert!(matches!(filled.created, Some(Created::Clips { .. })));
    assert_eq!(
        filled.state.project.track(t3).unwrap().midi_clips().len(),
        3
    );

    // Multi-track copy pasted into unaligned [t3] is a clean no-op with no revision bump.
    run(&service, Request::CopyClips(vec![c1, c2]));
    let before_rev = filled.state.revision;
    let noop = run(
        &service,
        Request::PasteTimeRangeInto(
            hex_project::TimeRange::new(vec![t3], 144_000, 192_000).unwrap(),
        ),
    );
    assert_eq!(noop.state.revision, before_rev);
    assert!(noop.created.is_none());
    assert!(noop.error.is_none());
    assert!(noop.status.is_none());
    assert_eq!(noop.state.project.track(t3).unwrap().midi_clips().len(), 3);
}

#[test]
fn automation_locked_controls_cut_paste_insert_and_fill_time_range() {
    let service = Service::new(48_000, 16, 0).expect("service");
    next_event(&service);
    let track = match run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "lead".into(),
        })),
    )
    .created
    {
        Some(Created::Track(id)) => id,
        _ => panic!("track"),
    };
    run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(2).unwrap(),
        })),
    );
    let points = vec![
        hex_project::GainPoint {
            incoming_gain: None,
            beat: BeatTime::ZERO,
            gain: 0.25,
            outgoing: hex_project::GainInterpolation::Linear,
        },
        hex_project::GainPoint {
            incoming_gain: None,
            beat: BeatTime::from_quarters(2).unwrap(),
            gain: 0.75,
            outgoing: hex_project::GainInterpolation::Step,
        },
    ];
    let seeded = run(
        &service,
        Request::Edit(Command::from(
            hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                track,
                points: points.clone(),
            },
        )),
    );
    assert_eq!(
        seeded.state.project.track(track).unwrap().gain_envelope(),
        points.as_slice()
    );

    // Locked mode: Cut, Paste, Insert, and PasteInto move clips only and keep automation untouched.
    assert!(!service.automation_locked());
    service.set_automation_locked(true);
    assert!(service.automation_locked());

    let range = hex_project::TimeRange::new(vec![track], 0, 48_000).unwrap();
    let cut = run(&service, Request::CutTimeRange(range.clone()));
    assert!(cut.error.is_none());
    assert!(
        cut.state
            .project
            .track(track)
            .unwrap()
            .midi_clips()
            .is_empty()
    );
    assert_eq!(
        cut.state.project.track(track).unwrap().gain_envelope(),
        points.as_slice()
    );

    let pasted = run(
        &service,
        Request::PasteTimeRange {
            track,
            frame: 48_000,
        },
    );
    assert!(pasted.error.is_none());
    assert_eq!(
        pasted
            .state
            .project
            .track(track)
            .unwrap()
            .midi_clips()
            .len(),
        1
    );
    assert_eq!(
        pasted.state.project.track(track).unwrap().gain_envelope(),
        points.as_slice()
    );

    let inserted = run(&service, Request::InsertTimeRange { track, frame: 0 });
    assert!(inserted.error.is_none());
    assert_eq!(
        inserted
            .state
            .project
            .track(track)
            .unwrap()
            .midi_clips()
            .len(),
        2
    );
    assert_eq!(
        inserted.state.project.track(track).unwrap().gain_envelope(),
        points.as_slice()
    );

    let filled = run(
        &service,
        Request::PasteTimeRangeInto(
            hex_project::TimeRange::new(vec![track], 96_000, 192_000).unwrap(),
        ),
    );
    assert!(filled.error.is_none());
    assert_eq!(
        filled.state.project.track(track).unwrap().gain_envelope(),
        points.as_slice()
    );

    let destinations = filled
        .state
        .project
        .track(track)
        .unwrap()
        .midi_clips()
        .iter()
        .filter(|clip| clip.start() >= BeatTime::from_quarters(4).unwrap())
        .map(|clip| clip.id())
        .collect::<Vec<_>>();
    assert_eq!(destinations.len(), 2);
    let over = run(&service, Request::PasteOverClips(destinations));
    assert!(over.error.is_none(), "{:?}", over.error);
    assert_eq!(over.state.revision, filled.state.revision + 1);
    assert_eq!(
        over.state.project.track(track).unwrap().gain_envelope(),
        points.as_slice()
    );

    // Unlocked mode: Cut clears [0, 2 beats) (leaving only the suffix anchor at beat 2)
    // and Paste carries the captured ramp onto [2, 4 beats).
    service.set_automation_locked(false);
    let cut_unlocked = run(&service, Request::CutTimeRange(range));
    assert!(cut_unlocked.error.is_none());
    let after_cut = cut_unlocked
        .state
        .project
        .track(track)
        .unwrap()
        .gain_envelope();
    assert_eq!(after_cut.len(), 1);
    assert_eq!(after_cut[0].beat, BeatTime::from_quarters(2).unwrap());
    assert!((after_cut[0].gain - 0.75).abs() < 1e-4);

    let pasted_unlocked = run(
        &service,
        Request::PasteTimeRange {
            track,
            frame: 48_000,
        },
    );
    assert!(pasted_unlocked.error.is_none());
    let after_paste = pasted_unlocked
        .state
        .project
        .track(track)
        .unwrap()
        .gain_envelope();
    assert!(after_paste.len() >= 2);
    // The old first point held backward. Pasting at beat two preserves that prefix.
    assert_eq!(after_paste[0].beat, BeatTime::ZERO);
    assert_eq!(after_paste[0].gain, 0.75);
    assert_eq!(after_paste[1].beat, BeatTime::from_quarters(2).unwrap());
    assert_eq!(after_paste[1].incoming_gain, Some(0.75));
    assert_eq!(after_paste[1].gain, 0.25);

    // Every selected placement starts the copied envelope at its own left edge.
    let destinations = pasted_unlocked
        .state
        .project
        .track(track)
        .unwrap()
        .midi_clips()
        .iter()
        .filter(|clip| clip.start() >= BeatTime::from_quarters(4).unwrap())
        .map(|clip| clip.id())
        .collect::<Vec<_>>();
    assert_eq!(destinations.len(), 2);
    let over = run(&service, Request::PasteOverClips(destinations));
    assert!(over.error.is_none(), "{:?}", over.error);
    let envelope = over.state.project.track(track).unwrap().gain_envelope();
    for start in [4, 6] {
        assert!(envelope.iter().any(
            |point| point.beat == BeatTime::from_quarters(start).unwrap() && point.gain == 0.25
        ));
    }
}

#[test]
fn clip_paste_in_place_arms_live_audition_on_late_handoff_and_undoes_cleanly() {
    struct TempWav {
        dir: std::path::PathBuf,
        path: std::path::PathBuf,
    }
    impl TempWav {
        fn new(frames: usize, attack: usize) -> Self {
            let unique = format!(
                "hex-paste-audition-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            );
            let dir = std::env::temp_dir().join(unique);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("hit.wav");
            let data_bytes = (frames * 4) as u32;
            let mut wav = Vec::with_capacity(44 + data_bytes as usize);
            wav.extend_from_slice(b"RIFF");
            wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
            wav.extend_from_slice(b"WAVEfmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&2u16.to_le_bytes());
            wav.extend_from_slice(&48_000u32.to_le_bytes());
            wav.extend_from_slice(&(48_000u32 * 4).to_le_bytes());
            wav.extend_from_slice(&4u16.to_le_bytes());
            wav.extend_from_slice(&16u16.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&data_bytes.to_le_bytes());
            for frame in 0..frames {
                // Distinct 4-frame attack transient (~0.9) followed by sustain (~0.2).
                let sample: i16 = if (attack..attack + 4).contains(&frame) {
                    29_491
                } else {
                    6_554
                };
                wav.extend_from_slice(&sample.to_le_bytes());
                wav.extend_from_slice(&sample.to_le_bytes());
            }
            std::fs::write(&path, wav).unwrap();
            Self { dir, path }
        }
    }
    impl Drop for TempWav {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    let wav = TempWav::new(64, 0);
    for cut in [false, true] {
        check_live_paste(&wav.path, cut);
    }
    let wav = TempWav::new(8_192, 1_500);
    check_live_range_cut(&wav.path);
}

// Cut the interior attack while playing, then overwrite another part of the
// same clip. The callback has advanced one block before the paste arrives.
fn check_live_range_cut(path: &std::path::Path) {
    let (service, latest) = paste_service();
    let imported = run(&service, Request::Import(path.to_owned()));
    let track = imported.state.project.tracks()[0].id();
    let mut playing = latest.lock().unwrap().take().unwrap();
    playing.apply(hex_engine::playback::PlaybackCommand::Seek(4_592));
    playing.apply(hex_engine::playback::PlaybackCommand::Play);
    let mut block = [[0.0; 2]; 16];
    playing.render(&mut block).unwrap();
    // Leave at least 1/128 on each side of both the cut and overwrite.
    let range = hex_project::TimeRange::new(vec![track], 1_500, 3_000).unwrap();
    let cut = run(&service, Request::CutTimeRange(range));
    assert_eq!(cut.state.project.tracks()[0].clips().len(), 2);
    let mut after_cut = latest.lock().unwrap().take().unwrap();
    after_cut
        .try_inherit_runtime_in_control_context(&mut playing, Some(0), Some(0))
        .unwrap();
    let frame = after_cut.position();
    assert_eq!(frame, 4_608);
    after_cut.render(&mut block).unwrap();
    let pasted = run(
        &service,
        Request::PasteInPlace {
            track,
            frame,
            audition_timing: Some(hex_engine::playback::BrowserAuditionTiming {
                live_paste: None,
                grid: hex_project::ResolvedInputGrid::off(),
                output_identity: 7,
                transport_epoch: 1,
            }),
        },
    );
    let clips = pasted.state.project.tracks()[0].clips();
    assert_eq!(clips.len(), 4);
    assert!(clips.iter().any(|clip| clip.start() == frame
        && clip.duration() == 1_500
        && clip.source_offset() == 1_500));
    let mut next = latest.lock().unwrap().take().unwrap();
    next.bind_browser_audition_transport(7, 1);
    next.try_inherit_runtime_in_control_context(&mut after_cut, Some(0), Some(0))
        .unwrap();
    next.render(&mut block).unwrap();
    assert!(
        block[0][0] > 0.8 && block[3][0] > 0.8 && block[4][0] < 0.3,
        "{block:?}"
    );
}

#[test]
fn empty_playhead_paste_explains_both_clipboard_shortcuts_without_editing() {
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let added = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "target".into(),
        })),
    );
    let track = added.state.project.tracks()[0].id();
    service
        .submit(Request::PasteInPlace {
            track,
            frame: 1_040,
            audition_timing: None,
        })
        .unwrap();
    let empty = next_event(&service);
    let error = empty.error.expect("empty clipboard refusal");
    assert!(
        error.contains("cmd-x") && error.contains("cmd-c"),
        "{error}"
    );
    assert_eq!(empty.state.revision, added.state.revision);
}

fn check_live_paste(path: &std::path::Path, cut: bool) {
    let (service, latest) = paste_service();
    let imported = run(&service, Request::Import(path.to_owned()));
    let track = imported.state.project.tracks()[0].id();
    let original_clip = imported.state.project.tracks()[0].clips()[0].id();
    let remaining = if cut {
        run(&service, Request::CutClips(vec![original_clip]));
        0
    } else {
        run(&service, Request::CopyClips(vec![original_clip]));
        1
    };

    // Advance the pre-paste runtime past frame 1_000 (simulating compile/publish
    // latency or backward input-quantization snap).
    let mut prev = latest.lock().unwrap().take().expect("pre-paste playback");
    prev.apply(hex_engine::playback::PlaybackCommand::Seek(1_040));
    prev.apply(hex_engine::playback::PlaybackCommand::Play);
    let mut scratch = [[0.0; 2]; 16];
    prev.render(&mut scratch).unwrap();
    assert_eq!(prev.position(), 1_056);

    let pasted = run(
        &service,
        Request::PasteInPlace {
            track,
            frame: 1_000,
            audition_timing: Some(hex_engine::playback::BrowserAuditionTiming {
                live_paste: None,
                grid: hex_project::ResolvedInputGrid::off(),
                output_identity: 7,
                transport_epoch: 1,
            }),
        },
    );
    assert_eq!(
        pasted.state.project.track(track).unwrap().clips().len(),
        remaining + 1
    );

    let mut next = latest.lock().unwrap().take().expect("pasted playback");
    next.bind_browser_audition_transport(7, 1);
    next.try_inherit_runtime_in_control_context(&mut prev, Some(0), Some(0))
        .unwrap();
    let mut rendered = [[0.0; 2]; 16];
    next.render(&mut rendered).unwrap();
    assert!(
        rendered[0][0] > 0.8 && rendered[3][0] > 0.8 && rendered[4][0] < 0.3,
        "live PasteInPlace should play the full sample-0 onset despite late handoff, got {:?}",
        &rendered[..6]
    );

    // Without audition_timing (e.g. stopped/non-resident), late handoff enters
    // the clip mid-body rather than retriggering sample 0.
    next.apply(hex_engine::playback::PlaybackCommand::Seek(2_040));
    next.apply(hex_engine::playback::PlaybackCommand::Play);
    let pasted_plain = run(
        &service,
        Request::PasteInPlace {
            track,
            frame: 2_000,
            audition_timing: None,
        },
    );
    assert_eq!(
        pasted_plain
            .state
            .project
            .track(track)
            .unwrap()
            .clips()
            .len(),
        remaining + 2
    );
    let mut plain_next = latest
        .lock()
        .unwrap()
        .take()
        .expect("plain pasted playback");
    plain_next.bind_browser_audition_transport(7, 1);
    plain_next
        .try_inherit_runtime_in_control_context(&mut next, Some(0), Some(0))
        .unwrap();
    let mut plain_rendered = [[0.0; 2]; 16];
    plain_next.render(&mut plain_rendered).unwrap();
    assert!(
        plain_rendered[0][0] > 0.1 && plain_rendered[0][0] < 0.3,
        "PasteInPlace without audition_timing should play mid-clip sustain, got {:?}",
        &plain_rendered[..4]
    );

    // Undo and Redo preserve clip history cleanly.
    let undone = run(&service, Request::Undo);
    assert_eq!(
        undone.state.project.track(track).unwrap().clips().len(),
        remaining + 1
    );
    let redone = run(&service, Request::Redo);
    assert_eq!(
        redone.state.project.track(track).unwrap().clips().len(),
        remaining + 2
    );
}

type CapturedPlayback = std::sync::Arc<std::sync::Mutex<Option<hex_engine::playback::Playback>>>;

fn paste_service() -> (Service, CapturedPlayback) {
    use std::sync::{Arc, Mutex, atomic::AtomicBool};
    struct CapturePlaybackSink {
        latest: Arc<Mutex<Option<hex_engine::playback::Playback>>>,
        revision: u64,
    }
    impl WorkerAudioSink for CapturePlaybackSink {
        fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
            Ok(48_000)
        }
        fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {}
        fn close(&mut self) {}
        fn poll(&mut self) {}
        fn resident_publication_enabled(&self) -> bool {
            true
        }
        fn publish_resident_transition(
            &mut self,
            request: crate::service::ResidentPublicationRequest<'_>,
            _: &mut dyn FnMut(
                &[hex_engine::native_device_resources::DeviceResourceAdmission<'_>],
            ) -> Result<(), String>,
        ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
            self.revision += 1;
            *self.latest.lock().unwrap() = Some(request.playback);
            Ok(ResidentPublicationAcceptance::Submitted {
                output_identity: 7,
                audio_revision: self.revision,
            })
        }
    }

    let latest = Arc::new(Mutex::new(None));
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES
        .checked_mul(2)
        .unwrap();
    let service = Service::with_audio_sink_and_native_reservation(
        32,
        8_000_000,
        None,
        Box::new(CapturePlaybackSink {
            latest: Arc::clone(&latest),
            revision: 0,
        }),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 256,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: retained,
                max_construction_peak_bytes: retained
                    + hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
            },
            max_scan_frames: 8_000_000,
        },
    )
    .unwrap();
    next_event(&service);

    (service, latest)
}

#[test]
fn clip_paste_in_place_plays_missed_midi_attack_only_on_the_paste_pass() {
    check_midi_paste(3_064, 1, hex_project::test_instrument_state().unwrap());
    check_midi_paste(0, 1, hex_project::test_instrument_state().unwrap());
    check_midi_paste(3_064, 2, hex_project::test_instrument_state().unwrap());
    check_midi_paste(
        3_064,
        1,
        hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Instrument,
            hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.operator"),
        )
        .unwrap(),
    );
}

fn check_midi_paste(lateness: u64, epoch: u64, state: hex_lattice_contract::NativeDeviceState) {
    use hex_engine::playback::{BrowserAuditionTiming, PlaybackAction, PlaybackCommand};
    let (service, latest) = paste_service();
    let added = run(
        &service,
        Request::Edit(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "keys".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state,
            }
            .into(),
        ),
    );
    let track = added.state.project.tracks()[0].id();
    let placed = run(
        &service,
        Request::Edit(
            hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::ONE,
            }
            .into(),
        ),
    );
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("missing clip")
    };
    for (pitch, start) in [(60, 0), (67, 0), (64, 1)] {
        run(
            &service,
            Request::Edit(
                hex_project::MidiCommand::AddMidiNote {
                    clip,
                    start: BeatTime::from_ratio(start, 4).unwrap(),
                    duration: BeatTime::from_ratio(1, 32).unwrap(),
                    pitch,
                    channel: 0,
                    velocity: 110,
                }
                .into(),
            ),
        );
    }
    run(&service, Request::CopyClips(vec![clip]));
    let mut previous = latest.lock().unwrap().take().unwrap();
    let target = 96_000;
    previous
        .try_apply_action(PlaybackAction::Transport(PlaybackCommand::PlayFrom(
            target + lateness - 64,
        )))
        .unwrap();
    previous.render(&mut [[0.0; 2]; 64]).unwrap();
    run(
        &service,
        Request::PasteInPlace {
            track,
            frame: target,
            audition_timing: Some(BrowserAuditionTiming {
                live_paste: None,
                grid: hex_project::ResolvedInputGrid::off(),
                output_identity: 7,
                transport_epoch: 1,
            }),
        },
    );
    let mut next = latest.lock().unwrap().take().unwrap();
    next.bind_browser_audition_transport(7, epoch);
    next.try_inherit_runtime_in_control_context(&mut previous, Some(0), Some(0))
        .unwrap();
    let mut heard = vec![[0.0; 2]; 8_000];
    for block in heard.chunks_mut(128) {
        next.render(block).unwrap();
    }
    // A stale gesture must match ordinary playback at the inherited position,
    // including any existing release tail, instead of restarting the chord.
    let reference_start = if epoch == 1 {
        target
    } else {
        target + lateness
    };
    next.try_apply_action(PlaybackAction::Transport(PlaybackCommand::PlayFrom(
        reference_start,
    )))
    .unwrap();
    let mut reference = vec![[0.0; 2]; heard.len()];
    for block in reference.chunks_mut(128) {
        next.render(block).unwrap();
    }
    if epoch == 1 {
        assert!(reference[..512].iter().any(|f| f[0].abs() > 0.001));
        assert!(reference[6_000..6_512].iter().any(|f| f[0].abs() > 0.001));
        assert!(
            heard[..512].iter().any(|f| f[0].abs() > 0.001),
            "missed chord during paste"
        );
    }
    let error = reference
        .iter()
        .zip(heard)
        .map(|(a, b)| (a[0] - b[0]).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        error < 0.0001,
        "MIDI paste at delay {lateness}, epoch {epoch} differed from replay by {error}"
    );
}

#[test]
fn ordinary_paste_reports_preparation_and_publication_separately() {
    use crate::service::diagnostics::{DiagnosticObserver, DiagnosticStage};
    let (service, _) = paste_service();
    let (tx, rx) = std::sync::mpsc::channel();
    service
        .set_diagnostic_observer(Arc::new(DiagnosticObserver::new(move |event| {
            if matches!(event.stage, DiagnosticStage::OutcomeReady { .. })
                && event.request.is_some_and(|r| r.kind == "paste_time_range")
            {
                tx.send(event.details.clone()).unwrap();
            }
        })))
        .unwrap();
    let added = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "track".into(),
        })),
    );
    let track = added.state.project.tracks()[0].id();
    let placed = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        })),
    );
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("placed clip")
    };
    run(&service, Request::CopyClips(vec![clip]));
    let first = run(
        &service,
        Request::PasteTimeRange {
            track,
            frame: 48_000,
        },
    );
    let details = rx.try_recv().unwrap();
    for field in [
        "paste_edit_us=",
        "paste_prepare_us=",
        "paste_publish_us=",
        "paste_view_us=",
    ] {
        assert!(
            details.split_whitespace().any(|token| token
                .strip_prefix(field)
                .is_some_and(|v| v.parse::<u64>().is_ok())),
            "{field} missing from {details}"
        );
    }
    let undone = run(&service, Request::Undo);
    assert_eq!(
        first.state.project.track(track).unwrap().midi_clips().len(),
        2
    );
    assert_eq!(
        undone
            .state
            .project
            .track(track)
            .unwrap()
            .midi_clips()
            .len(),
        1
    );
}

#[test]
fn duplicate_reports_resident_phases_for_raw_and_pitched_audio() {
    use super::service_tests::{TestDir, wav_mono};
    use crate::service::diagnostics::{DiagnosticObserver, DiagnosticStage};
    let dir = TestDir::new();
    let source = dir.0.join("duplicate.wav");
    std::fs::write(&source, wav_mono(&[8192; 4800])).unwrap();
    let (service, _) = paste_service();
    let (tx, rx) = std::sync::mpsc::channel();
    service
        .set_diagnostic_observer(Arc::new(DiagnosticObserver::new(move |event| {
            if matches!(event.stage, DiagnosticStage::OutcomeReady { .. })
                && event.request.is_some_and(|r| r.kind == "duplicate_clips")
            {
                tx.send(event.details.clone()).unwrap();
            }
        })))
        .unwrap();
    let mut before = run(&service, Request::Import(source));
    let clip = before.state.project.tracks()[0].clips()[0].id();
    for cents in [0, 100] {
        if cents != 0 {
            before = run(
                &service,
                Request::Edit(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
                    clip,
                    cents,
                })),
            );
        }
        let duplicated = run(
            &service,
            Request::DuplicateClips {
                project_generation: 0,
                revision: before.state.revision,
                clips: vec![clip],
            },
        );
        let details = rx.try_recv().unwrap();
        assert!(!details.contains("track_switch_prepare_us="));
        assert!(!details.contains("paste_edit_us="));
        for field in [
            "duplicate_edit_us=",
            "duplicate_prepare_us=",
            "duplicate_publish_us=",
            "duplicate_finish_us=",
            "duplicate_view_us=",
        ] {
            assert!(
                details.split_whitespace().any(|token| token
                    .strip_prefix(field)
                    .is_some_and(|v| v.parse::<u64>().is_ok())),
                "{field} missing from {details}"
            );
        }
        let clips = duplicated.state.project.tracks()[0].clips();
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[1].start(), clips[0].duration());
        let undone = run(&service, Request::Undo);
        assert_eq!(
            undone.state.project.tracks()[0].clips(),
            before.state.project.tracks()[0].clips()
        );
        before = undone;
    }
}

#[test]
fn grouping_reports_resident_work_separately_from_view_installation() {
    use super::service_tests::{TestDir, wav_mono};
    use crate::service::diagnostics::{DiagnosticObserver, DiagnosticStage};
    let dir = TestDir::new();
    let source = dir.0.join("group.wav");
    std::fs::write(&source, wav_mono(&[8192; 4800])).unwrap();
    let (service, _) = paste_service();
    let (tx, rx) = std::sync::mpsc::channel();
    service
        .set_diagnostic_observer(Arc::new(DiagnosticObserver::new(move |event| {
            if matches!(event.stage, DiagnosticStage::OutcomeReady { .. })
                && event.request.is_some_and(|r| r.kind == "group_clips")
            {
                tx.send(event.details.clone()).unwrap();
            }
        })))
        .unwrap();
    let imported = run(&service, Request::Import(source));
    let before = run(
        &service,
        Request::DuplicateClips {
            project_generation: 0,
            revision: imported.state.revision,
            clips: vec![imported.state.project.tracks()[0].clips()[0].id()],
        },
    );
    let selected = before.state.project.tracks()[0].clips();
    let result = run(
        &service,
        Request::GroupClips {
            project_generation: 0,
            revision: before.state.revision,
            clips: selected.iter().map(|clip| clip.id()).collect(),
        },
    );
    assert_eq!(result.state.project.tracks()[0].clips().len(), 1);
    let details = rx.try_recv().unwrap();
    for field in [
        "group_edit_us=",
        "group_prepare_us=",
        "group_publish_us=",
        "group_finish_us=",
        "group_view_us=",
    ] {
        assert!(
            details.split_whitespace().any(|token| token
                .strip_prefix(field)
                .is_some_and(|v| v.parse::<u64>().is_ok())),
            "{field} missing from {details}"
        );
    }
    assert!(!details.contains("duplicate_edit_us="));
    assert_eq!(
        run(&service, Request::Undo).state.project.tracks()[0].clips(),
        selected
    );
}
