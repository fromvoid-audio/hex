//! Held EQ creation through the real control worker, resource admission and
//! callback. The fixture substitutes output creation only; every render probes
//! zero total and signed-net callback allocations/frees.
use super::resident_preview::ResidentHarness;
use super::*;
use hex_devices::eq::{EqState, Node, NodeId, NodeKind, NodeParameter};
use hex_project::{Command, Created};
use hex_session::device_gesture::{
    EqNodeCreationSnapshot, GestureKey, GestureRequest, GestureTarget, ParameterPairValue,
    ParameterValue,
};
use std::sync::atomic::Ordering;

fn periodic_source(files: &Files, frames: u32) -> PathBuf {
    let path = files.wav(48_000, frames);
    let mut bytes = fs::read(&path).unwrap();
    for (frame, sample) in bytes[44..].chunks_exact_mut(2).enumerate() {
        let value = ((frame as f32 * std::f32::consts::TAU / 64.0).sin() * 4096.0) as i16;
        sample.copy_from_slice(&value.to_le_bytes());
    }
    fs::write(&path, bytes).unwrap();
    path
}
fn level(h: &ResidentHarness) -> f32 {
    for _ in 0..16 {
        h.render();
    }
    let pcm = h.render();
    (pcm.iter().flatten().map(|v| v * v).sum::<f32>() / 128.0).sqrt()
}

#[test]
fn recorded_eq_creation_replays_the_drag_through_the_callback() {
    use hex_session::{automation_pass::AutomationPassClock, device_gesture::EqCreationRecording};
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(131_072);
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let imported = h.run(Request::Import(periodic_source(&files, 65_536)));
    let (applied, _) = h.applied(applied);
    let added = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track: imported.state.project.tracks()[0].id(),
            before: None,
            state: EqState::default().encode().unwrap(),
        },
    )));
    let Some(Created::Device(device)) = added.created else {
        panic!("eq device")
    };
    let (applied, _) = h.applied(applied);
    let cursor = added.state.project.next_identity();
    let mut draft = EqNodeCreationSnapshot::new(
        Node::new(NodeId::new(cursor).unwrap(), 750., 12., 0).unwrap(),
        added.state.project.device(device).unwrap().active_variant(),
        cursor,
    )
    .unwrap();
    let key = GestureKey {
        generation: 0,
        token: 1,
    };
    let clock = |frame| AutomationPassClock {
        performance_frame: frame,
        content_frame: frame,
        loop_pass: 0,
    };
    let mut take = EqCreationRecording::new(key, draft);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let dry = level(&h);
    assert!(dry > 0.01);
    let begin = h.run(Request::device_gesture(GestureRequest::BeginEqCreation {
        key,
        device,
        snapshot: draft,
    }));
    assert!(begin.gesture_ack.unwrap().accepted);
    let preview = h.run(Request::device_gesture(GestureRequest::ChangeEqCreation {
        key,
        sequence: 1,
        snapshot: draft,
    }));
    assert!(preview.gesture_ack.unwrap().accepted);
    let (applied, _) = h.applied(applied);
    // Hold each position for a few thousand frames so the 750 Hz input
    // settles before measuring. The last move takes the cut far off-frequency.
    for (frame, hz, db) in [
        (2048, 750., 12.),
        (6144, 750., 12.),
        (8192, 750., -12.),
        (12288, 750., -12.),
        (14336, 8000., -12.),
        (18432, 8000., -12.),
    ] {
        draft.node.frequency_hz = hz;
        draft.node.gain_db = db;
        take.push(draft, clock(frame)).unwrap();
    }
    let committed = h.run(Request::device_gesture(
        GestureRequest::CommitRecordedEqCreation {
            key,
            sequence: 2,
            snapshot: draft,
            recording: std::sync::Arc::new(take),
            end: clock(18433),
        },
    ));
    let ack = committed.gesture_ack.unwrap();
    assert!(ack.accepted, "{ack:?}");
    let (applied, metadata) = h.applied(applied);
    assert!(metadata.device_preview.is_none());
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Stop)
        .unwrap();
    h.render();
    let mut replay = |frame| {
        h.audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::PlayFrom(frame))
            .unwrap();
        level(&h)
    };
    let boost = replay(3072);
    let cut = replay(9216);
    let away = replay(15360);
    assert!(
        boost > 3. * dry && cut < 0.4 * dry && (away - dry).abs() < 0.1 * dry,
        "dry={dry} boost={boost} cut={cut} away={away}"
    );
    let undone = h.run(Request::Undo);
    let (applied, _) = h.applied(applied);
    assert_eq!(
        undone.state.project.device(device),
        added.state.project.device(device)
    );
    let redone = h.run(Request::Redo);
    h.applied(applied);
    assert_eq!(redone.state.project, committed.state.project);
}

#[test]
fn eq_curve_drag_and_burst_reach_the_actual_callback() {
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(131_072);
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 131_072)));
    (applied, _) = h.applied(applied);
    let track = imported.state.project.tracks()[0].id();
    let node_id = NodeId::new(1).unwrap();
    let mut node = Node::new(node_id, 750.0, 0.0, 0).unwrap();
    node.kind = NodeKind::LowShelf;
    let mut eq = EqState::default();
    eq.add(node).unwrap();
    let inserted = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: eq.encode().unwrap(),
        },
    )));
    let Some(Created::Device(device)) = inserted.created else {
        panic!("eq device");
    };
    (applied, _) = h.applied(applied);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    for _ in 0..20 {
        h.render();
    }
    let key = GestureKey {
        generation: 0,
        token: 17,
    };
    let began = h.run(Request::device_gesture(GestureRequest::Begin {
        key,
        target: GestureTarget::DeviceParameterPair {
            device,
            first: node_id.parameter(NodeParameter::Frequency).unwrap(),
            second: node_id.parameter(NodeParameter::Gain).unwrap(),
        },
    }));
    assert!(began.gesture_ack.as_ref().is_some_and(|ack| ack.accepted));
    let initial = h.render()[63];
    assert!(initial.iter().all(|sample| (*sample - 0.25).abs() < 0.001));
    let settled_sample = |h: &ResidentHarness| {
        let mut last = 0.0;
        for _ in 0..12 {
            for frame in h.render() {
                assert!(
                    frame
                        .iter()
                        .all(|sample| sample.is_finite() && sample.abs() < 4.0)
                );
                last = frame[0];
            }
        }
        last
    };
    for (sequence, frequency, gain) in [(1, 1000.0, 12.0), (2, 400.0, -12.0), (3, 750.0, 0.0)] {
        let event = h.run(Request::device_gesture(GestureRequest::ChangePair {
            key,
            sequence,
            value: ParameterPairValue {
                first: ParameterValue::Float(frequency),
                second: ParameterValue::Float(gain),
            },
        }));
        // A live pair changes the installed graph in place. The acknowledgement
        // orders the following renders, which verify the actual audible value.
        let ack = event.gesture_ack.unwrap();
        assert!(
            ack.accepted && ack.key == key && ack.sequence == sequence,
            "{ack:?}"
        );
        let last = settled_sample(&h);
        let expected = 0.25 * 10.0_f32.powf(gain / 20.0);
        assert!(
            (last - expected).abs() < 0.015,
            "EQ preview sequence {sequence}: {} vs {expected}",
            last
        );
    }
    // Queue repeated pointer moves before pumping the callback, then verify
    // that the final preview is really installed and its audio stays smooth.
    for sequence in 4..=11 {
        h.service
            .submit(Request::device_gesture(GestureRequest::ChangePair {
                key,
                sequence,
                value: ParameterPairValue {
                    first: ParameterValue::Float(if sequence % 2 == 0 { 400.0 } else { 1200.0 }),
                    second: ParameterValue::Float(if sequence == 11 {
                        6.0
                    } else if sequence % 2 == 0 {
                        -12.0
                    } else {
                        12.0
                    }),
                },
            }))
            .unwrap();
    }
    for sequence in 4..=11 {
        let ack = h.next().gesture_ack.unwrap();
        assert!(
            ack.accepted && ack.key == key && ack.sequence == sequence,
            "{ack:?}"
        );
    }
    assert_eq!(h.submitted.unwrap().0, applied);
    let last = settled_sample(&h);
    let expected = 0.25 * 10.0_f32.powf(6.0 / 20.0);
    assert!(
        (last - expected).abs() < 0.015,
        "EQ burst final level {} vs {expected}",
        last
    );
    let committed = h.run(Request::device_gesture(GestureRequest::CommitPair {
        key,
        sequence: 12,
        manual_edit: true,
        value: ParameterPairValue {
            first: ParameterValue::Float(1200.0),
            second: ParameterValue::Float(6.0),
        },
    }));
    (applied, _) = h.applied(applied);
    for (request, target, amplitude) in [
        (Request::Undo, &inserted, 0.25),
        (Request::Redo, &committed, expected),
    ] {
        let restored = h.run(request);
        assert_eq!(
            restored.state.project.device(device),
            target.state.project.device(device)
        );
        let (revision, metadata) = h.applied(applied);
        applied = revision;
        assert_eq!(metadata.context.editor_revision, restored.state.revision);
        let last = settled_sample(&h);
        assert!((last - amplitude).abs() < 0.015, "{last:?} vs {amplitude}");
    }
}

#[test]
fn held_eq_creation_reaches_track_return_and_main_pcm_before_commit_with_atomic_history() {
    let _native = native_fixture();
    for owner in 0..3 {
        for kind in [NodeKind::Bell, NodeKind::LowCut, NodeKind::Notch] {
            let files = Files::new();
            let mut h = ResidentHarness::new();
            assert!(h.next().error.is_none());
            let (mut applied, _) = h.applied(0);
            let imported = h.run(Request::Import(periodic_source(&files, 4096)));
            (applied, _) = h.applied(applied);
            let track = imported.state.project.tracks()[0].id();
            let launched_section = owner == 0 && kind != NodeKind::LowCut;
            let loop_set = h.run(Request::Edit(Command::from(
                hex_project::TrackCommand::SetLoopRegion {
                    start: 0,
                    end: 4096,
                    enabled: true,
                },
            )));
            assert!(loop_set.error.is_none(), "{:?}", loop_set.error);
            (applied, _) = h.applied(applied);
            let main_compensated = owner == 0 && kind == NodeKind::LowCut;
            if main_compensated {
                h.run(Request::Edit(Command::from(
                    hex_project::DeviceCommand::InsertMainDevice {
                        before: None,
                        state: hex_engine::default_native_device_state_for_class(
                            hex_engine::NativeDeviceClass::Effect,
                            hex_engine::DeviceTypeId::from_static("hex.limiter"),
                        )
                        .unwrap(),
                    },
                )));
                (applied, _) = h.applied(applied);
                // Reproduce the native report: insert the EQ into an already
                // sounding graph whose serial Main chain has latency.
                h.audio
                    .as_mut()
                    .unwrap()
                    .control
                    .command(PlaybackCommand::Play)
                    .unwrap();
                assert!(level(&h) > 0.01);
            }
            let state = EqState::default().encode().unwrap();
            let command = match owner {
                0 => Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state,
                }),
                1 => {
                    let added = h.run(Request::Edit(Command::from(
                        hex_project::TrackCommand::AddReturnTrack {
                            name: "eq return".into(),
                        },
                    )));
                    (applied, _) = h.applied(applied);
                    let Some(Created::ReturnTrack(return_track)) = added.created else {
                        panic!("return")
                    };
                    h.run(Request::Edit(Command::from(
                        hex_project::TrackCommand::SetReturnSend {
                            track,
                            return_track,
                            gain: 1.0,
                        },
                    )));
                    (applied, _) = h.applied(applied);
                    Command::from(hex_project::DeviceCommand::InsertReturnDevice {
                        return_track,
                        before: None,
                        state,
                    })
                }
                _ => Command::from(hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state,
                }),
            };
            let added = h.run(Request::Edit(command));
            (applied, _) = h.applied(applied);
            let Some(Created::Device(device)) = added.created else {
                panic!("eq")
            };
            let before = added.state.project.snapshot();
            if launched_section {
                // The enabled launch must match the canonical project loop.
                let mut intent = h.seek_intent(1, added.state.revision, None, None);
                intent.destination_frame = 0;
                intent.section = Some(hex_session::arrangement_seek::SectionLaunch {
                    region: hex_project::LoopRegion::new(0, 4096, true).unwrap(),
                    quantization: hex_engine::LaunchQuantization::Immediate,
                });
                h.service.submit_resident_arrangement_seek(intent).unwrap();
                assert!(h.next().error.is_none());
                assert!(h.seek_result().result.is_ok());
                (applied, _) = h.applied(applied);
                assert_eq!(
                    added.state.project.loop_region(),
                    Some(hex_project::LoopRegion::new(0, 4096, true).unwrap())
                );
            }
            h.audio
                .as_mut()
                .unwrap()
                .control
                .command(PlaybackCommand::Play)
                .unwrap();
            let dry = level(&h);
            assert!(dry > 0.01);
            let mut node = Node::new(NodeId::new(before.next_id).unwrap(), 750.0, 12.0, 0).unwrap();
            node.kind = kind;
            if kind == NodeKind::LowCut {
                node.frequency_hz = 2000.0;
            }
            let draft = EqNodeCreationSnapshot::new(
                node,
                added.state.project.device(device).unwrap().active_variant(),
                before.next_id,
            )
            .unwrap();
            let key = GestureKey {
                generation: 0,
                token: 1,
            };
            let begin = h.run(Request::device_gesture(GestureRequest::BeginEqCreation {
                key,
                device,
                snapshot: draft,
            }));
            assert!(begin.gesture_ack.unwrap().accepted);
            if owner == 0 && kind == NodeKind::Bell {
                h.refuse.store(true, Ordering::Release);
                let refused = h.run(Request::device_gesture(GestureRequest::ChangeEqCreation {
                    key,
                    sequence: 1,
                    snapshot: draft,
                }));
                assert!(!refused.gesture_ack.unwrap().accepted);
                assert_eq!(refused.state.project.snapshot(), before);
                assert!(refused.device_preview.is_none());
                assert!((level(&h) - dry).abs() < dry * 0.05);
                h.refuse.store(false, Ordering::Release);
            }
            let preview = h.run(Request::device_gesture(GestureRequest::ChangeEqCreation {
                key,
                sequence: 1,
                snapshot: draft,
            }));
            let (preview_audio, metadata) = h.applied(applied);
            assert_eq!(metadata.device_preview.unwrap().sequence, 1);
            assert_eq!(preview.state.project.snapshot(), before);
            assert_eq!(
                EqState::decode(
                    preview
                        .device_preview
                        .as_ref()
                        .unwrap()
                        .state
                        .project
                        .device(device)
                        .unwrap()
                        .state()
                )
                .unwrap()
                .nodes,
                vec![node]
            );
            let mut held = level(&h);
            let mut draft = draft;
            let mut terminal_sequence = 2;
            if launched_section {
                assert_runtime_loop(&h);
            }
            if kind == NodeKind::Bell {
                assert!(held > dry * 1.5, "owner={owner} held={held} dry={dry}");
                // Cross from boost to cut so stale audio and cancellation
                // back to dry are independently observable.
                node.gain_db = -12.0;
                node.q = 1.5;
                draft.node = node;
                let moved = h.run(Request::device_gesture(GestureRequest::ChangeEqCreation {
                    key,
                    sequence: 2,
                    snapshot: draft,
                }));
                assert!(moved.gesture_ack.unwrap().accepted);
                assert_eq!(moved.state.project.snapshot(), before);
                held = level(&h);
                assert!(held < dry * 0.8, "owner={owner} held={held} dry={dry}");
                assert_eq!(h.submitted.unwrap().0, preview_audio);
                terminal_sequence = 3;
            } else {
                assert!(
                    held < dry * 0.8,
                    "owner={owner} kind={kind:?} held={held} dry={dry}"
                );
            }
            if owner == 0 && kind == NodeKind::Bell {
                h.refuse.store(true, Ordering::Release);
                let mut changed = draft;
                changed.node.gain_db = 6.0;
                h.service
                    .submit(Request::device_gesture(GestureRequest::CommitEqCreation {
                        key,
                        sequence: terminal_sequence,
                        snapshot: changed,
                    }))
                    .unwrap();
                let refused = h.next();
                let ack = refused.gesture_ack.unwrap();
                assert!(!ack.accepted && ack.preview_retained);
                assert_eq!(refused.state.project.snapshot(), before);
                let retained = refused.device_preview.as_ref().unwrap();
                assert_eq!(retained.identity, metadata.device_preview.unwrap());
                let state = retained.state.project.device(device).unwrap().state();
                assert_eq!(EqState::decode(state).unwrap().nodes, vec![node]);
                assert!(
                    (level(&h) - held).abs() < held * 0.1,
                    "refused final state cannot replace accepted preview"
                );
                let refused = h.run(Request::device_gesture(GestureRequest::Cancel { key }));
                let ack = refused.gesture_ack.unwrap();
                assert!(!ack.accepted && ack.preview_retained);
                assert!((level(&h) - held).abs() < held * 0.1);
                // Otherwise the restored level probe ends exactly on the
                // 4096-frame section fade. Advance eight signal periods.
                h.render_frames::<512>();
                h.refuse.store(false, Ordering::Release);
                let cancelled = h.run(Request::device_gesture(GestureRequest::Cancel { key }));
                (applied, _) = h.applied(preview_audio);
                assert!(cancelled.gesture_ack.unwrap().accepted);
                assert_eq!(cancelled.state.project.snapshot(), before);
                let restored = level(&h);
                assert!(
                    (restored - dry).abs() < dry * 0.05,
                    "restored={restored} dry={dry} held={held} applied={applied}"
                );
                assert_runtime_loop(&h);
                // The cancelled creation consumed no history: undo removes the EQ.
                h.run(Request::Undo);
                h.applied(applied);
                continue;
            }
            let committed = h.run(Request::device_gesture(GestureRequest::CommitEqCreation {
                key,
                sequence: terminal_sequence,
                snapshot: draft,
            }));
            (applied, _) = h.applied(preview_audio);
            if launched_section {
                assert_runtime_loop(&h);
            }
            assert_eq!(committed.state.project.next_identity(), before.next_id + 1);
            assert_eq!(
                EqState::decode(committed.state.project.device(device).unwrap().state())
                    .unwrap()
                    .nodes,
                vec![node]
            );
            let undone = h.run(Request::Undo);
            (applied, _) = h.applied(applied);
            let mut restored = undone.state.project.snapshot();
            restored.next_id = before.next_id;
            assert_eq!(restored, before);
            assert!((level(&h) - dry).abs() < dry * 0.05);
            if launched_section {
                assert_runtime_loop(&h);
            }
            let redone = h.run(Request::Redo);
            let (audio_revision, metadata) = h.applied(applied);
            applied = audio_revision;
            if main_compensated {
                assert_eq!(metadata.context.editor_revision, redone.state.revision);
            }
            assert_eq!(redone.state.project, committed.state.project);
            if launched_section {
                assert_runtime_loop(&h);
            }
            if main_compensated {
                assert!(
                    h.audio
                        .as_ref()
                        .unwrap()
                        .status()
                        .unwrap()
                        .playing
                        .load(Acquire)
                );
                // Verify the section fence after live EQ edits, both playing
                // and paused (the latter matches the supplied failure log).
                // Import already created a full-bar section over the source.
                let section_id = redone.state.project.arrangement_sections()[0].id();
                let mut section = h.run(Request::EditArrangementSection {
                    project_generation: 0,
                    revision: redone.state.revision,
                    command: Command::from(
                        hex_project::SectionCommand::SetArrangementSectionRange {
                            section: section_id,
                            start: hex_project::BeatTime::ZERO,
                            end: hex_project::BeatTime::ONE,
                        },
                    ),
                });
                (applied, _) = h.applied(applied);
                // The captured report included both a copy after a different
                // section and a copy after the source itself. Exercise both
                // through the same applied-EQ and section-fence owner.
                let destination = h.run(Request::EditArrangementSection {
                    project_generation: 0,
                    revision: section.state.revision,
                    command: Command::from(hex_project::SectionCommand::AddArrangementSection {
                        name: "destination".into(),
                        color: hex_project::ElementColor::Cyan,
                        start: hex_project::BeatTime::from_quarters(2).unwrap(),
                        end: hex_project::BeatTime::from_quarters(3).unwrap(),
                    }),
                });
                (applied, _) = h.applied(applied);
                let Some(Created::ArrangementSection(destination_id)) = destination.created else {
                    panic!("destination section");
                };
                section = destination;
                for (paused, target) in [(false, destination_id), (true, section_id)] {
                    if paused {
                        // Applied publication precedes the worker's poll that
                        // releases its edit fence. Retain/retry the transport
                        // intent until that existing bounded handoff completes.
                        let deadline = Instant::now() + Duration::from_secs(10);
                        while h
                            .audio
                            .as_mut()
                            .unwrap()
                            .control
                            .command(PlaybackCommand::Pause)
                            .is_err()
                        {
                            h.pump();
                            h.render();
                            assert!(Instant::now() < deadline, "section fence was not released");
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        h.render();
                    }
                    let before = section.state.project.snapshot();
                    let duplicated = super::resident_sections::run_callback(
                        &mut h,
                        Request::EditArrangementSection {
                            project_generation: 0,
                            revision: section.state.revision,
                            command: Command::from(
                                hex_project::SectionCommand::DuplicateArrangementSectionAt {
                                    section: section_id,
                                    target,
                                    after: true,
                                },
                            ),
                        },
                    );
                    assert!(duplicated.error.is_none(), "{:?}", duplicated.error);
                    assert_eq!(duplicated.state.revision, section.state.revision + 1);
                    assert!(matches!(
                        duplicated.created,
                        Some(Created::ArrangementSection(_))
                    ));
                    let after = duplicated.state.project.snapshot();
                    assert_ne!(after, before);
                    let (audio_revision, metadata) = h.applied(applied);
                    applied = audio_revision;
                    assert_eq!(metadata.context.editor_revision, duplicated.state.revision);
                    let undone = super::resident_sections::run_callback(&mut h, Request::Undo);
                    assert!(undone.error.is_none(), "{:?}", undone.error);
                    (applied, _) = h.applied(applied);
                    let mut restored = undone.state.project.snapshot();
                    restored.next_id = before.next_id;
                    assert_eq!(restored, before);
                    let redone = super::resident_sections::run_callback(&mut h, Request::Redo);
                    assert!(redone.error.is_none(), "{:?}", redone.error);
                    let (audio_revision, metadata) = h.applied(applied);
                    applied = audio_revision;
                    assert_eq!(metadata.context.editor_revision, redone.state.revision);
                    assert_eq!(redone.state.project.snapshot(), after);
                    let undone = super::resident_sections::run_callback(&mut h, Request::Undo);
                    assert!(undone.error.is_none(), "{:?}", undone.error);
                    (applied, _) = h.applied(applied);
                    let mut restored = undone.state.project.snapshot();
                    restored.next_id = before.next_id;
                    assert_eq!(restored, before);
                    section = undone;
                }
            }
            assert!(h.publication_refusals.is_empty());
        }
    }
}

fn assert_runtime_loop(h: &ResidentHarness) {
    for _ in 0..70 {
        h.render();
    }
    let status = h.audio.as_ref().unwrap().status().unwrap();
    assert!(status.playing.load(Ordering::Acquire));
    assert!(status.position.load(Ordering::Acquire) < 4096);
}

#[test]
fn held_sampler_note_survives_eq_creation_commit_and_history_inside_a_launched_loop() {
    use hex_project::BeatTime;
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(8_000_000);
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let added = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiTrack {
            name: "held sampler".into(),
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
        // Keep natural source exhaustion beyond the held-note/release checks.
        path: periodic_source(&files, 192_000),
        cancel: Arc::new(AtomicBool::new(false)),
    });
    (applied, _) = h.applied(applied);
    // First load defaults to one-shot. This fixture needs note-off to
    // release the voice, independently of natural sample exhaustion.
    let sampler = loaded
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap();
    let state = hex_engine::patch_sampler_parameter_on_control(
        hex_engine::SamplerParameter::Mode,
        sampler.state(),
        0.0,
    )
    .unwrap();
    h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::ReplaceDeviceState {
            device: sampler.id(),
            state,
        },
    )));
    (applied, _) = h.applied(applied);
    h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        },
    )));
    (applied, _) = h.applied(applied);
    let loop_set = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 4096,
            enabled: true,
        },
    )));
    assert!(loop_set.error.is_none(), "{:?}", loop_set.error);
    (applied, _) = h.applied(applied);
    let added = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: EqState::default().encode().unwrap(),
        },
    )));
    let Some(Created::Device(device)) = added.created else {
        panic!("eq")
    };
    (applied, _) = h.applied(applied);
    let input = Arc::new(hex_live_input::ComputerKeyboardInput::default());
    h.run(Request::PrepareComputerKeyboard {
        project_generation: 0,
        revision: added.state.revision,
        request_id: 2,
        track,
        input: Arc::clone(&input),
    });
    (applied, _) = h.applied(applied);
    let mut intent = h.seek_intent(1, added.state.revision, None, None);
    intent.destination_frame = 0;
    intent.section = Some(hex_session::arrangement_seek::SectionLaunch {
        region: hex_project::LoopRegion::new(0, 4096, true).unwrap(),
        quantization: hex_engine::LaunchQuantization::Immediate,
    });
    h.service.submit_resident_arrangement_seek(intent).unwrap();
    assert!(h.next().error.is_none());
    assert!(h.seek_result().result.is_ok());
    (applied, _) = h.applied(applied);
    input.set_key(0, Some((60, 127, 1))).unwrap();
    let dry = level(&h);
    assert!(dry > 0.01);
    let before = added.state.project.snapshot();
    let draft = EqNodeCreationSnapshot::new(
        Node::new(NodeId::new(before.next_id).unwrap(), 750.0, 12.0, 0).unwrap(),
        added.state.project.device(device).unwrap().active_variant(),
        before.next_id,
    )
    .unwrap();
    let key = GestureKey {
        generation: 0,
        token: 1,
    };
    assert!(
        h.run(Request::device_gesture(GestureRequest::BeginEqCreation {
            key,
            device,
            snapshot: draft,
        }))
        .gesture_ack
        .unwrap()
        .accepted
    );
    let preview = h.run(Request::device_gesture(GestureRequest::ChangeEqCreation {
        key,
        sequence: 1,
        snapshot: draft,
    }));
    (applied, _) = h.applied(applied);
    assert_eq!(preview.state.project.snapshot(), before);
    let held = level(&h);
    assert!(held > dry * 1.5);
    assert_runtime_loop(&h);
    let committed = h.run(Request::device_gesture(GestureRequest::CommitEqCreation {
        key,
        sequence: 2,
        snapshot: draft,
    }));
    (applied, _) = h.applied(applied);
    assert!((level(&h) - held).abs() < held * 0.05);
    assert_runtime_loop(&h);
    let undone = h.run(Request::Undo);
    (applied, _) = h.applied(applied);
    let mut restored = undone.state.project.snapshot();
    restored.next_id = before.next_id;
    assert_eq!(restored, before);
    assert!((level(&h) - dry).abs() < dry * 0.05);
    assert_runtime_loop(&h);
    let redone = h.run(Request::Redo);
    h.applied(applied);
    assert_eq!(redone.state.project, committed.state.project);
    assert!((level(&h) - held).abs() < held * 0.05);
    assert_runtime_loop(&h);
    input.set_key(0, None).unwrap();
    for _ in 0..128 {
        h.render();
    }
    assert!(
        h.render()
            .iter()
            .flatten()
            .all(|sample| sample.abs() < 1e-7)
    );
    assert!(h.publication_refusals.is_empty());
}

#[test]
fn refused_eq_creation_releases_the_editor_and_restart_discards_only_the_preview() {
    use hex_devices::eq::EQ_TYPE_ID;
    use hex_project::DeviceVariant;
    use hex_session::device_gesture::GesturePhase;
    use std::sync::atomic::Ordering::Release;

    let _native = native_fixture();
    let mut h = ResidentHarness::new();
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack { name: "eq".into() },
    )));
    let Some(Created::Track(track)) = added.created else {
        panic!("track");
    };
    let (applied, _) = h.applied(applied);
    let before = h.run(Request::AddNativeDevice {
        track,
        class: hex_engine::NativeDeviceClass::Effect,
        type_id: Box::new(EQ_TYPE_ID),
        before: None,
    });
    let (applied, _) = h.applied(applied);
    let device = before.state.project.track(track).unwrap().devices()[0].id();
    let snapshot_for = |state: &hex_session::service::ViewState| {
        let next_id = state.project.next_identity();
        let node = Node::new(NodeId::new(next_id).unwrap(), 1200.0, 6.0, 0).unwrap();
        EqNodeCreationSnapshot::new(node, DeviceVariant::A, next_id).unwrap()
    };
    let snapshot = snapshot_for(&before.state);
    let key = |token| GestureKey {
        generation: 0,
        token,
    };
    let begin = |token, snapshot| {
        Request::device_gesture(GestureRequest::BeginEqCreation {
            key: key(token),
            device,
            snapshot,
        })
    };
    let change = |token, snapshot| {
        Request::device_gesture(GestureRequest::ChangeEqCreation {
            key: key(token),
            sequence: 1,
            snapshot,
        })
    };
    let commit = |token, snapshot| {
        Request::device_gesture(GestureRequest::CommitEqCreation {
            key: key(token),
            sequence: 2,
            snapshot,
        })
    };

    assert!(h.run(begin(1, snapshot)).gesture_ack.unwrap().accepted);
    h.refuse.store(true, Release);
    let refused = h.run(change(1, snapshot));
    assert!(!refused.gesture_ack.unwrap().accepted);
    assert!(refused.device_preview.is_none());
    let refused = h.run(commit(1, snapshot));
    let ack = refused.gesture_ack.unwrap();
    assert_eq!((ack.key, ack.phase), (key(1), GesturePhase::Commit));
    assert!(!ack.accepted && !ack.preview_retained);
    assert!(refused.active_device_gesture.is_none());
    assert_eq!(refused.state.revision, before.state.revision);
    assert_eq!(refused.state.project, before.state.project);

    h.refuse.store(false, Release);
    assert!(h.run(begin(2, snapshot)).gesture_ack.unwrap().accepted);
    let committed = h.run(commit(2, snapshot));
    assert!(committed.gesture_ack.unwrap().accepted);
    assert_eq!(committed.state.revision, before.state.revision + 1);
    let state = committed.state.project.device(device).unwrap().state();
    assert_eq!(EqState::decode(state).unwrap().nodes, vec![snapshot.node]);
    let (applied, _) = h.applied(applied);
    let undone = h.run(Request::Undo);
    let mut restored = undone.state.project.snapshot();
    let before = before.state.project.snapshot();
    restored.next_id = before.next_id;
    assert_eq!(restored, before);
    let (applied, _) = h.applied(applied);

    let snapshot = snapshot_for(&undone.state);
    assert!(h.run(begin(3, snapshot)).gesture_ack.unwrap().accepted);
    assert!(h.run(change(3, snapshot)).gesture_ack.unwrap().accepted);
    let (_, metadata) = h.applied(applied);
    assert_eq!(metadata.device_preview.unwrap().key, key(3));
    h.refuse.store(true, Release);
    let retained = h.run(commit(3, snapshot));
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
    assert_eq!(restarted.state.revision, undone.state.revision);
    assert_eq!(restarted.state.project, undone.state.project);
    h.release_relinquished_output();
    h.wait_fresh_output(old_output);
    let (_, metadata) = h.applied(0);
    assert_eq!(metadata.context.editor_revision, undone.state.revision);
    assert!(metadata.device_preview.is_none());
}

#[test]
fn eq_release_overlapping_solo_waits_for_the_editor_and_reaches_the_callback() {
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(131_072);
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let imported = h.run(Request::Import(periodic_source(&files, 65_536)));
    (applied, _) = h.applied(applied);
    let track = imported.state.project.tracks()[0].id();
    let added = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: EqState::default().encode().unwrap(),
        },
    )));
    let Some(Created::Device(device)) = added.created else {
        panic!("EQ missing")
    };
    (applied, _) = h.applied(applied);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let dry = level(&h);
    assert!(dry > 0.01);
    let entry = added.state.project.device(device).unwrap();
    let next = added.state.project.next_identity();
    let snapshot = |gain| {
        let node = Node::new(NodeId::new(next).unwrap(), 750.0, gain, 0).unwrap();
        EqNodeCreationSnapshot::new(node, entry.active_variant(), next).unwrap()
    };
    let key = GestureKey {
        generation: 0,
        token: 20,
    };
    let begin = h.run(Request::device_gesture(GestureRequest::BeginEqCreation {
        key,
        device,
        snapshot: snapshot(6.0),
    }));
    assert!(begin.gesture_ack.unwrap().accepted);
    let drag = h.run(Request::device_gesture(GestureRequest::ChangeEqCreation {
        key,
        sequence: 1,
        snapshot: snapshot(6.0),
    }));
    assert!(drag.gesture_ack.unwrap().accepted);
    (applied, _) = h.applied(applied);
    assert!(level(&h) > dry * 1.5);

    // Advance the actual callback for both submissions while the editor is
    // between ticks. Keep its audible view and the two unread audio events.
    h.service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleSolo {
                track,
                exclusive: true,
            },
        )))
        .unwrap();
    let status = h.audio.as_ref().unwrap().status().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let solo = loop {
        if let Ok(event) = h.service.try_event() {
            break event;
        }
        if status.publication_in_flight() {
            h.render();
        }
        assert!(Instant::now() < deadline, "Solo switch did not settle");
        std::thread::yield_now();
    };
    assert!(solo.error.is_none(), "{:?}", solo.error);
    assert!(solo.state.project.track(track).unwrap().soloed());
    assert!(solo.device_preview.is_some());
    while status.publication_in_flight() {
        h.render();
        assert!(Instant::now() < deadline, "preview did not settle");
    }
    let rebased = status.applied_revision.load(Acquire);
    assert!(rebased >= applied + 2);
    h.service
        .submit(Request::device_gesture(GestureRequest::CommitEqCreation {
            key,
            sequence: 2,
            snapshot: snapshot(-12.0),
        }))
        .unwrap();
    while !h.observation_blocked.load(Acquire) {
        if let Ok(event) = h.service.try_event() {
            panic!(
                "terminal arrived before the editor released its view: {:?}",
                event.gesture_ack
            );
        }
        assert!(Instant::now() < deadline, "missing observation pressure");
        std::thread::yield_now();
    }
    assert!(level(&h) > dry * 1.5);
    h.pump();
    let committed = h.next();
    assert!(committed.error.is_none(), "{:?}", committed.error);
    let ack = committed.gesture_ack.unwrap();
    assert!(ack.accepted, "{:?}", ack.reason);
    assert!(committed.device_preview.is_none());
    assert_eq!(committed.state.revision, solo.state.revision + 1);
    let (applied, metadata) = h.applied(rebased);
    assert_eq!(metadata.context.editor_revision, committed.state.revision);
    assert!(metadata.device_preview.is_none());
    assert!(level(&h) < dry * 0.5);

    let undo = h.run(Request::Undo);
    assert!(undo.state.project.track(track).unwrap().soloed());
    assert_eq!(
        undo.state.project.device(device).unwrap().state(),
        entry.state()
    );
    let (applied, _) = h.applied(applied);
    assert!((level(&h) - dry).abs() < dry * 0.05);
    let redo = h.run(Request::Redo);
    assert_eq!(
        redo.state.project.device(device).unwrap().state(),
        committed.state.project.device(device).unwrap().state()
    );
    h.applied(applied);
    assert!(level(&h) < dry * 0.5);
}
