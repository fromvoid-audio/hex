use hex_project::{BeatTime, Command, Created, Editor, GainTouchContext, LoopRegion, Project};
use hex_session::gain_recording::{AppliedGain, GainTakeEnd, finish_take};

fn source(looping: bool) -> (Project, hex_project::TrackId) {
    let mut editor = Editor::new(Project::new(8000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "take".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let mut snapshot = editor.project().snapshot();
    if looping {
        snapshot.loop_region = Some(LoopRegion::new(4000, 8000, true).unwrap());
    }
    (Project::from_snapshot(snapshot).unwrap(), track)
}
fn context() -> GainTouchContext {
    GainTouchContext {
        recording_epoch: 1,
        project_generation: 0,
        canonical_revision: 2,
        audio_revision: 7,
        transport_epoch: 1,
        gesture_epoch: 1,
        gesture_serial: 1,
        sample_rate: 8000,
        loop_pass: 0,
    }
}
#[test]
fn delivered_sample_positions_form_one_undoable_take_without_reanchoring_other_content() {
    let (project, track) = source(false);
    let events = [
        AppliedGain {
            sequence: 1,
            performance_frame: 100,
            content_frame: 2000,
            loop_pass: 0,
            gain: 0.75,
        },
        AppliedGain {
            sequence: 4,
            performance_frame: 2100,
            content_frame: 4000,
            loop_pass: 0,
            gain: 0.5,
        },
    ];
    let end = GainTakeEnd {
        performance_frame: 4100,
        content_frame: 6000,
        loop_pass: 0,
    };
    let spans = finish_take(&project, track, 0, context(), &events, end).unwrap();
    let mut editor = Editor::new(project, 8).unwrap();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SpliceGainTouchBatch {
                track,
                expected_epoch: 0,
                spans,
            },
        ))
        .unwrap();
    let lane = editor.project().track(track).unwrap().gain_lane();
    for (quarters, gain) in [
        (0.0, None),
        (0.5, Some(0.75)),
        (0.999, Some(0.75)),
        (1.0, Some(0.5)),
        (1.499, Some(0.5)),
        (1.5, None),
    ] {
        let beat = BeatTime::from_ratio((quarters * 1000.0) as u64, 1000).unwrap();
        assert_eq!(lane.touch_gain_at(beat), gain);
    }
    assert!(editor.undo());
    assert!(
        editor
            .project()
            .track(track)
            .unwrap()
            .gain_lane()
            .spans()
            .is_empty()
    );
    assert_eq!(
        editor
            .project()
            .track(track)
            .unwrap()
            .gain_lane()
            .recording_epoch(),
        1
    );
    assert!(editor.redo());
    assert_eq!(
        hex_storage::decode(&hex_storage::encode(editor.project()).unwrap()).unwrap(),
        *editor.project()
    );
}
#[test]
fn loop_passes_commit_atomically_and_later_passes_replace_earlier_recording() {
    let (project, track) = source(true);
    let events = [
        AppliedGain {
            sequence: 1,
            performance_frame: 100,
            content_frame: 7000,
            loop_pass: 3,
            gain: 0.25,
        },
        AppliedGain {
            sequence: 2,
            performance_frame: 1200,
            content_frame: 4100,
            loop_pass: 4,
            gain: 1.5,
        },
    ];
    let end = GainTakeEnd {
        performance_frame: 5200,
        content_frame: 4100,
        loop_pass: 5,
    };
    let spans = finish_take(&project, track, 0, context(), &events, end).unwrap();
    assert_eq!(
        spans
            .iter()
            .map(|span| span.context.loop_pass)
            .collect::<Vec<_>>(),
        [3, 4, 5]
    );
    let mut editor = Editor::new(project, 8).unwrap();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SpliceGainTouchBatch {
                track,
                expected_epoch: 0,
                spans,
            },
        ))
        .unwrap();
    let lane = editor.project().track(track).unwrap().gain_lane();
    assert_eq!(lane.touch_gain_at(BeatTime::ONE), Some(1.5));
    assert_eq!(
        lane.touch_gain_at(BeatTime::from_ratio(7, 4).unwrap()),
        Some(1.5)
    );
    assert_eq!(
        lane.touch_gain_at(BeatTime::from_quarters(2).unwrap()),
        None
    );
    assert!(editor.undo());
    assert!(
        editor
            .project()
            .track(track)
            .unwrap()
            .gain_lane()
            .spans()
            .is_empty()
    );
    assert!(!editor.undo());
}
#[test]
fn discontinuity_or_excessive_loop_history_refuses_without_creating_a_partial_take() {
    let (project, track) = source(true);
    let first = AppliedGain {
        sequence: 1,
        performance_frame: 0,
        content_frame: 4000,
        loop_pass: 0,
        gain: 1.0,
    };
    assert!(
        finish_take(
            &project,
            track,
            0,
            context(),
            &[first],
            GainTakeEnd {
                performance_frame: 5000,
                content_frame: 5001,
                loop_pass: 1
            }
        )
        .is_err()
    );
    assert!(
        finish_take(
            &project,
            track,
            0,
            context(),
            &[first],
            GainTakeEnd {
                performance_frame: 4000 * 129,
                content_frame: 4000,
                loop_pass: 129
            }
        )
        .is_err()
    );
    let mut invalid = first;
    invalid.gain = f32::NAN;
    assert!(
        finish_take(
            &project,
            track,
            0,
            context(),
            &[invalid],
            GainTakeEnd {
                performance_frame: 1,
                content_frame: 4001,
                loop_pass: 0
            }
        )
        .is_err()
    );
    assert!(project.track(track).unwrap().gain_lane().spans().is_empty());
}

#[test]
fn explicit_loop_seams_use_exactly_their_own_step_budget() {
    let (project, track) = source(true);
    let passes = hex_project::MAX_GAIN_TOUCH_SPANS_PER_TRACK;
    let count = hex_project::MAX_GAIN_POINTS_PER_TRACK - 2 * passes;
    let mut events = Vec::new();
    for pass in 0..passes {
        for index in 0..count / passes {
            events.push(AppliedGain {
                sequence: events.len() as u64 + 1,
                performance_frame: (4000 * pass + 2 * index) as u64,
                content_frame: (4000 + 2 * index) as u64,
                loop_pass: pass as u64,
                gain: (index % 2) as f32,
            });
        }
    }
    assert_eq!(events.len(), count);
    let end = GainTakeEnd {
        performance_frame: 4000 * passes as u64,
        content_frame: 4000,
        loop_pass: passes as u64,
    };
    let spans = finish_take(&project, track, 0, context(), &events, end).unwrap();
    assert_eq!(spans.len(), passes);
    assert_eq!(spans.iter().map(|s| s.steps.len()).sum::<usize>(), count);
    let seam = &mut events[count / passes];
    seam.performance_frame += 1;
    seam.content_frame += 1;
    assert!(
        finish_take(&project, track, 0, context(), &events, end)
            .unwrap_err()
            .contains("point capacity")
    );
    let zero = GainTakeEnd {
        performance_frame: 0,
        content_frame: 4000,
        loop_pass: 0,
    };
    assert!(finish_take(&project, track, 0, context(), &events[..1], zero).is_err());
    assert!(
        finish_take(&project, track, 0, context(), &[], zero)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn recorded_gain_continues_after_loop_is_disabled() {
    use hex_project::{MixerAutomationLane, MixerLaneTarget};
    use hex_session::gain_recording::finish_mixer_take;
    let (project, track) = source(true);
    let mut snapshot = project.snapshot();
    snapshot.loop_region = Some(LoopRegion::new(4000, 8000, false).unwrap());
    let project = Project::from_snapshot(snapshot).unwrap();
    // Two actual wraps. The last pass keeps going past the previous end.
    let event = |sequence, content_frame, loop_pass, gain| AppliedGain {
        sequence,
        performance_frame: content_frame + (loop_pass - 3) * 4000,
        content_frame,
        loop_pass,
        gain,
    };
    let events = [
        event(1, 2000, 3, 0.25),
        event(2, 4100, 4, 0.5),
        event(3, 4500, 5, 0.75),
        event(4, 8500, 5, 1.0),
    ];
    let end = GainTakeEnd {
        performance_frame: 17000,
        content_frame: 9000,
        loop_pass: 5,
    };
    let spans = finish_take(&project, track, 0, context(), &events, end).unwrap();
    assert_eq!(
        spans
            .iter()
            .map(|s| s.context.loop_pass)
            .collect::<Vec<_>>(),
        [3, 4, 5]
    );
    let target = MixerLaneTarget::Balance;
    let mixer = MixerAutomationLane::new(
        target,
        finish_mixer_take(&project, track, target, 8000, &events, end).unwrap(),
    )
    .unwrap();
    let mut editor = Editor::new(project.clone(), 8).unwrap();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SpliceGainTouchBatch {
                track,
                expected_epoch: 0,
                spans,
            },
        ))
        .unwrap();
    let gain = editor.project().track(track).unwrap().gain_lane();
    for (frame, value) in [
        (2000, 0.25),
        (4000, 0.5),
        (4500, 0.75),
        (8000, 0.75),
        (8500, 1.0),
        (8999, 1.0),
    ] {
        let beat = project.tempo_map().frame_to_beat(frame).unwrap();
        assert_eq!(gain.touch_gain_at(beat), Some(value), "gain frame {frame}");
        let balance = mixer.value_at(beat).unwrap();
        // Gain is held. Balance follows the recorder’s fitted curve with a
        // maximum 0.005 error at receipts and interpolates across the old end.
        match frame {
            4500 => assert!((balance - value).abs() <= 0.005),
            8000 => assert!((0.75..1.0).contains(&balance)),
            _ => assert_eq!(balance, value, "balance frame {frame}"),
        }
    }
    // Undo restores the lane but must never recycle receipt epochs.
    let epoch = gain.recording_epoch();
    assert!(editor.undo());
    let restored = editor.project().track(track).unwrap().gain_lane();
    assert!(restored.spans().is_empty());
    assert_eq!(restored.recording_epoch(), epoch);
    assert_eq!(editor.project().loop_region(), project.loop_region());
    let mut wrong = events;
    wrong[2].loop_pass -= 1;
    assert!(finish_take(&project, track, 0, context(), &wrong, end).is_err());
    assert!(finish_mixer_take(&project, track, target, 8000, &wrong, end).is_err());
    assert!(
        finish_take(
            &project,
            track,
            0,
            context(),
            &events,
            GainTakeEnd {
                content_frame: 9001,
                ..end
            }
        )
        .is_err()
    );
}

#[test]
fn enabling_loop_after_its_end_does_not_invent_passes() {
    let (project, track) = source(true);
    let start = AppliedGain {
        sequence: 1,
        performance_frame: 120,
        content_frame: 7000,
        loop_pass: 4,
        gain: 0.2,
    };
    let end = GainTakeEnd {
        performance_frame: 2120,
        content_frame: 9000,
        loop_pass: 4,
    };
    let spans = finish_take(&project, track, 0, context(), &[start], end).unwrap();
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].context.loop_pass, 4);
    assert!(
        finish_take(
            &project,
            track,
            0,
            context(),
            &[start],
            GainTakeEnd {
                loop_pass: 3,
                ..end
            }
        )
        .is_err()
    );
    assert!(
        finish_take(
            &project,
            track,
            0,
            context(),
            &[start],
            GainTakeEnd {
                loop_pass: 5,
                ..end
            }
        )
        .is_err()
    );
    assert!(
        finish_take(
            &project,
            track,
            0,
            context(),
            &[start],
            GainTakeEnd {
                performance_frame: 1120,
                content_frame: 4000,
                loop_pass: 5
            }
        )
        .is_ok()
    );
}
