//! Unit tests for Arrangement clip audition edits, mailbox coalescing, and lanes.

use super::*;
use hex_project::{BeatTime, ClipGroupPosition, Created, Editor, Project};

#[test]
fn pitch_drag_coalesces_only_with_the_same_scope_and_matches_its_release() {
    let source = target();
    let single = GainEdit::Pitch {
        clip: source.anchor,
        cents: -100,
    };
    let group = |cents| GainEdit::SelectionPitch {
        clips: source.clips.clone(),
        cents,
    };
    assert!(single.matches_release(&single.command()));
    assert!(group(100).same_gesture(&group(-200)));
    assert!(group(100).matches_release(&group(-200).command()));
    assert!(!single.same_gesture(&group(100)));
    assert!(!group(100).matches_release(&single.command()));
    assert!(
        !single.matches_release(
            &GainEdit::Clip {
                clip: source.anchor,
                gain: hex_project::ClipGain::UNITY
            }
            .command()
        )
    );
}

#[test]
fn newer_gain_values_coalesce_without_cancelling_the_running_preparation() {
    let source = target();
    let gain_target = |millidb| {
        Target::Gain(ArrangementGainAudition {
            context: source.context,
            edit: GainEdit::Clip {
                clip: source.anchor,
                gain: hex_project::ClipGain::new(millidb).unwrap(),
            },
        })
    };
    let mailbox = Mailbox::default();
    let first = gain_target(-3_000);
    mailbox.set(first.clone());
    let preparing = mailbox.claim(first).unwrap();
    let latest = gain_target(-12_000);
    mailbox.set(gain_target(-6_000));
    mailbox.set(latest.clone());
    assert!(!preparing.load(Ordering::Acquire));
    assert!(mailbox.lock().intent == Intent::Held(latest));
    mailbox.release(Kind::Gain);
    assert!(preparing.load(Ordering::Acquire));
}

#[test]
fn newer_play_start_values_coalesce_without_cancelling_the_running_preparation() {
    let source = target();
    let play_start = |position| {
        Target::PlayStart(ArrangementPlayStartAudition {
            context: source.context,
            edit: PlayStartEdit::Audio {
                clip: source.anchor,
                position,
            },
        })
    };
    let mailbox = Mailbox::default();
    let first = play_start(12_000);
    mailbox.set(first.clone());
    let preparing = mailbox.claim(first).unwrap();
    let latest = play_start(36_000);
    mailbox.set(play_start(24_000));
    mailbox.set(latest.clone());
    assert!(
        !preparing.load(Ordering::Acquire),
        "continuous play-start drag must not starve in-flight preparation"
    );
    assert!(mailbox.lock().intent == Intent::Held(latest));
    mailbox.release(Kind::PlayStart);
    assert!(preparing.load(Ordering::Acquire));
}

#[test]
fn play_start_inspector_commands_roundtrip_and_match_release() {
    let source = target();
    for edit in [
        PlayStartEdit::AudioSlide {
            clip: source.anchor,
            ticks: -4800,
        },
        PlayStartEdit::MidiSlide {
            clip: source.anchor,
            ticks: 123,
        },
    ] {
        let target = Target::PlayStart(ArrangementPlayStartAudition {
            context: source.context,
            edit,
        });
        assert!(target.matches_release(&Request::Edit(edit.command())));
    }
    let phase_cmd = Command::from(hex_project::ClipCommand::SetClipSourcePhase {
        clip: source.anchor,
        phase: 4_800,
    });
    let phase_edit = PlayStartEdit::from_audio_command(&phase_cmd).unwrap();
    assert!(matches!(
        phase_edit.command().as_clip(),
        Some(hex_project::ClipCommand::SetClipSourcePhase {
            clip,
            phase: 4_800,
        }) if *clip == source.anchor
    ));
    let phase_target = Target::PlayStart(ArrangementPlayStartAudition {
        context: source.context,
        edit: phase_edit,
    });
    assert!(phase_target.matches_release(&Request::Edit(phase_cmd)));

    let trim_cmd = Command::from(hex_project::ClipCommand::TrimClip {
        clip: source.anchor,
        start: 0,
        duration: 48_000,
        source_offset: 2_400,
        source_length: 45_600,
    });
    let trim_edit = PlayStartEdit::from_audio_command(&trim_cmd).unwrap();
    assert!(matches!(
        trim_edit.command().as_clip(),
        Some(hex_project::ClipCommand::TrimClip {
            clip,
            start: 0,
            duration: 48_000,
            source_offset: 2_400,
            source_length: 45_600,
        }) if *clip == source.anchor
    ));
    let trim_target = Target::PlayStart(ArrangementPlayStartAudition {
        context: source.context,
        edit: trim_edit,
    });
    assert!(trim_target.matches_release(&Request::Edit(trim_cmd)));
    assert_eq!(
        attempt_interval(Kind::PlayStart, false, false),
        MOVE_PREVIEW_INTERVAL
    );
    assert_eq!(
        attempt_interval(Kind::PlayStart, true, false),
        RETRY_INTERVAL
    );
}

fn target() -> ArrangementMoveAudition {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "source".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let mut clips = Vec::new();
    for start in [BeatTime::ZERO, BeatTime::from_quarters(2).unwrap()] {
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start,
                length: BeatTime::ONE,
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        clips.push(clip);
    }
    ArrangementMoveAudition {
        context: hex_engine::AudioSourceContext {
            project_generation: 3,
            editor_revision: 7,
        },
        gesture: 1,
        sequence: 1,
        anchor: clips[0],
        clips: clips.into(),
        destination: ArrangementMoveDestination::Existing(track),
        position: ClipGroupPosition::Midi(BeatTime::from_quarters(4).unwrap()),
        mode: ArrangementMoveMode::Move,
    }
}

#[test]
fn move_cadence_bounds_work_and_keeps_failure_backoff() {
    let movement = Target::Move(target());
    let stretch = Target::Stretch(ArrangementStretchAudition {
        context: movement.context(),
        clip: target().anchor,
        edge: hex_project::TrimEdge::Right,
        frame: 1,
    });
    assert_eq!(
        attempt_interval(movement.kind(), false, false),
        Duration::from_millis(16)
    );
    assert_eq!(
        attempt_interval(movement.kind(), true, true),
        Duration::from_millis(16)
    );
    assert_eq!(
        attempt_interval(movement.kind(), true, false),
        Duration::from_millis(32)
    );
    assert_eq!(
        attempt_interval(stretch.kind(), false, false),
        Duration::from_millis(32)
    );
    // Count possible starts over a half-open one-second interval.
    assert_eq!(
        (1000_u64 - 1) / attempt_interval(movement.kind(), false, false).as_millis() as u64 + 1,
        63
    );
}

#[test]
fn new_track_targets_match_canonical_commands_and_reject_invalid_inputs() {
    let mut single = target();
    single.clips = vec![single.anchor].into();
    let before = match single.destination {
        ArrangementMoveDestination::Existing(track) => Some(track),
        _ => panic!("track"),
    };
    for gain in [f32::NAN, f32::INFINITY, -0.1, 2.1] {
        assert!(NewTrackMoveDestination::new(Arc::from("track 2"), before, gain).is_none());
    }
    for name in [
        String::new(),
        "bad\nname".into(),
        "x".repeat(hex_project::MAX_NAME_BYTES + 1),
    ] {
        assert!(NewTrackMoveDestination::new(Arc::from(name), before, 1.25).is_none());
    }
    let destination = NewTrackMoveDestination::new(Arc::from("track 2"), before, 1.25).unwrap();
    single.destination = ArrangementMoveDestination::NewTrack(destination);
    let mut at_end = single.clone();
    at_end.destination = ArrangementMoveDestination::NewTrack(
        NewTrackMoveDestination::new(Arc::from("track 2"), None, 1.25).unwrap(),
    );
    assert_eq!(
        at_end.identity().destination,
        ClipMovePreviewDestination::NewTrack { before_track: None }
    );
    let mut invalid_group = single.clone();
    invalid_group.clips = vec![single.anchor, single.anchor].into();
    assert!(!invalid_group.valid());
    assert!(single.valid());
    assert!(Target::Move(single.clone()).retained_bytes() >= "track 2".len());
    assert!(
        Target::Move(single.clone()).matches_release(&Request::MoveExistingClips {
            project_generation: single.context.project_generation,
            revision: single.context.editor_revision,
            command: Command::from(hex_project::ClipCommand::MoveClipWithChain {
                clip: single.anchor,
                source: before.unwrap(),
                before_track: None,
                position: single.position,
                setup: None,
            }),
        })
    );
    for position in [
        ClipGroupPosition::Audio(123),
        ClipGroupPosition::Midi(BeatTime::ONE),
    ] {
        for mode in [
            ArrangementMoveMode::Move,
            ArrangementMoveMode::Copy,
            ArrangementMoveMode::AliasCopy,
        ] {
            single.position = position;
            single.mode = mode;
            let target = Target::Move(single.clone());
            assert_eq!(
                single.identity().destination,
                ClipMovePreviewDestination::NewTrack {
                    before_track: before
                }
            );
            let command = single.command();
            let request = Request::MoveExistingClips {
                project_generation: single.context.project_generation,
                revision: single.context.editor_revision,
                command: command.clone(),
            };
            assert!(target.matches_release(&request));
            let (
                actual_mode,
                actual_clip,
                actual_name,
                actual_before,
                actual_position,
                actual_gain,
            ) = match command {
                Command::Clip(cmd) => match *cmd {
                    hex_project::ClipCommand::MoveClipToNewTrack {
                        clip,
                        name,
                        before_track,
                        start,
                        initial_gain,
                    } => (
                        ArrangementMoveMode::Move,
                        clip,
                        name,
                        before_track,
                        ClipGroupPosition::Audio(start),
                        initial_gain,
                    ),
                    hex_project::ClipCommand::CopyClipToNewTrack {
                        clip,
                        name,
                        before_track,
                        start,
                        initial_gain,
                    } => (
                        ArrangementMoveMode::Copy,
                        clip,
                        name,
                        before_track,
                        ClipGroupPosition::Audio(start),
                        initial_gain,
                    ),
                    hex_project::ClipCommand::DuplicateAliasClipToNewTrack {
                        clip,
                        name,
                        before_track,
                        position,
                        initial_gain,
                    } => (
                        ArrangementMoveMode::AliasCopy,
                        clip,
                        name,
                        before_track,
                        position,
                        initial_gain,
                    ),
                    other => panic!("unexpected command: {other:?}"),
                },
                Command::Midi(cmd) => match *cmd {
                    hex_project::MidiCommand::MoveMidiClipToNewTrack {
                        clip,
                        name,
                        before_track,
                        start,
                        initial_gain,
                    } => (
                        ArrangementMoveMode::Move,
                        clip,
                        name,
                        before_track,
                        ClipGroupPosition::Midi(start),
                        initial_gain,
                    ),
                    hex_project::MidiCommand::CopyMidiClipToNewTrack {
                        clip,
                        name,
                        before_track,
                        start,
                        initial_gain,
                    } => (
                        ArrangementMoveMode::Copy,
                        clip,
                        name,
                        before_track,
                        ClipGroupPosition::Midi(start),
                        initial_gain,
                    ),
                    other => panic!("unexpected command: {other:?}"),
                },
                other => panic!("unexpected command: {other:?}"),
            };
            assert_eq!(
                (
                    actual_mode,
                    actual_clip,
                    actual_name.as_str(),
                    actual_before,
                    actual_position,
                    actual_gain
                ),
                (mode, single.anchor, "track 2", before, position, Some(1.25))
            );
            let mut existing = single.clone();
            existing.destination = ArrangementMoveDestination::Existing(before.unwrap());
            assert!(!Target::Move(existing).matches_release(&request));
        }
    }
}

#[test]
fn group_custody_cancels_old_work_and_matches_only_its_source() {
    let first = target();
    let identity = first.identity();
    assert_eq!(
        identity.destination,
        ClipMovePreviewDestination::Existing(match first.destination {
            ArrangementMoveDestination::Existing(track) => track,
            _ => panic!("existing"),
        })
    );
    assert_eq!(identity.position, first.position);
    assert_eq!(identity.mode, first.mode);
    let mailbox = Mailbox::default();
    let a = Target::Move(first.clone());
    mailbox.set(a.clone());
    let canceled = mailbox.claim(a.clone()).unwrap();
    let mut moved = first.clone();
    moved.position = ClipGroupPosition::Midi(BeatTime::from_quarters(6).unwrap());
    let b = Target::Move(moved.clone());
    mailbox.set(b.clone());
    assert!(canceled.load(Ordering::Acquire));
    assert!(mailbox.claim(a.clone()).is_none());
    let Intent::Held(Target::Move(retained)) = mailbox.lock().intent.clone() else {
        panic!("held group")
    };
    assert!(Arc::ptr_eq(&first.clips, &retained.clips));
    assert!(a.same_gesture(&b));
    let mut other_gesture = moved.clone();
    other_gesture.gesture += 1;
    assert!(!a.same_gesture(&Target::Move(other_gesture)));
    let mut other = moved.clone();
    other.context.editor_revision += 1;
    assert!(!a.same_gesture(&Target::Move(other)));
    mailbox.release(Kind::Move);
    assert!(matches!(&mailbox.lock().intent, Intent::Released(target) if target.same_gesture(&b)));
    let request = Request::MoveExistingClips {
        project_generation: moved.context.project_generation,
        revision: moved.context.editor_revision,
        command: moved.command(),
    };
    assert!(a.matches_release(&request));
    let Request::MoveExistingClips {
        project_generation,
        revision,
        command,
    } = request
    else {
        panic!("move request")
    };
    assert!(!a.matches_release(&Request::MoveExistingClips {
        project_generation,
        revision: revision + 1,
        command: command.clone(),
    }));
    assert!(!a.matches_release(&Request::MoveExistingClips {
        project_generation: project_generation + 1,
        revision,
        command,
    }));
    let mut different_group = moved;
    different_group.clips = vec![different_group.anchor].into();
    assert!(!a.matches_release(&Request::MoveExistingClips {
        project_generation,
        revision,
        command: different_group.command(),
    }));
    mailbox.clear(Some(Kind::Move), false);
    assert!(matches!(mailbox.lock().intent, Intent::Idle));
}

#[test]
fn retained_group_bytes_cover_the_complete_selection() {
    let group = target();
    assert!(group.valid());
    let mut invalid = group.clone();
    invalid.clips = Arc::from([]);
    assert!(!invalid.valid());
    invalid.clips = vec![group.clips[1]].into();
    assert!(!invalid.valid());
    invalid.clips = vec![group.anchor; hex_project::MAX_CLIPS + 1].into();
    assert!(!invalid.valid());
    let target = Target::Move(group.clone());
    assert!(target.retained_bytes() >= group.clips.len() * std::mem::size_of::<ClipId>());
    assert!(matches!(
        group.command().as_clip(),
        Some(hex_project::ClipCommand::MoveClipsWithOverwrite { clips, anchor, .. })
            if clips.as_slice() == group.clips.as_ref() && *anchor == group.anchor
    ));
}

#[test]
fn targets_match_single_group_and_alias_commit_commands() {
    let mut group = target();
    for mode in [
        ArrangementMoveMode::Move,
        ArrangementMoveMode::Copy,
        ArrangementMoveMode::AliasCopy,
    ] {
        group.mode = mode;
        let target = Target::Move(group.clone());
        let command = group.command();
        assert!(matches!(
            (&mode, command.as_clip()),
            (
                ArrangementMoveMode::Move,
                Some(hex_project::ClipCommand::MoveClipsWithOverwrite { copy: false, .. })
            ) | (
                ArrangementMoveMode::Copy,
                Some(hex_project::ClipCommand::MoveClipsWithOverwrite { copy: true, .. })
            ) | (
                ArrangementMoveMode::AliasCopy,
                Some(hex_project::ClipCommand::DuplicateAliasClipsAt { .. })
            )
        ));
        assert!(target.matches_release(&Request::MoveExistingClips {
            project_generation: group.context.project_generation,
            revision: group.context.editor_revision,
            command,
        }));
    }
    group.clips = vec![group.anchor].into();
    for position in [
        ClipGroupPosition::Audio(100),
        ClipGroupPosition::Midi(BeatTime::ONE),
    ] {
        for mode in [
            ArrangementMoveMode::Move,
            ArrangementMoveMode::Copy,
            ArrangementMoveMode::AliasCopy,
        ] {
            group.position = position;
            group.mode = mode;
            let target = Target::Move(group.clone());
            let command = group.command();
            assert!(match (position, mode, &command) {
                (ClipGroupPosition::Audio(_), ArrangementMoveMode::Move, Command::Clip(cmd)) => {
                    matches!(
                        cmd.as_ref(),
                        hex_project::ClipCommand::MoveClipWithOverwrite { .. }
                    )
                }
                (ClipGroupPosition::Audio(_), ArrangementMoveMode::Copy, Command::Clip(cmd)) => {
                    matches!(cmd.as_ref(), hex_project::ClipCommand::CopyClipTo { .. })
                }
                (ClipGroupPosition::Midi(_), ArrangementMoveMode::Move, Command::Midi(cmd)) => {
                    matches!(
                        cmd.as_ref(),
                        hex_project::MidiCommand::MoveMidiClipWithOverwrite { .. }
                    )
                }
                (ClipGroupPosition::Midi(_), ArrangementMoveMode::Copy, Command::Midi(cmd)) => {
                    matches!(
                        cmd.as_ref(),
                        hex_project::MidiCommand::CopyMidiClipTo { .. }
                    )
                }
                (_, ArrangementMoveMode::AliasCopy, Command::Clip(cmd)) => matches!(
                    cmd.as_ref(),
                    hex_project::ClipCommand::DuplicateAliasClipsAt { .. }
                ),
                _ => false,
            });
            assert!(target.matches_release(&Request::MoveExistingClips {
                project_generation: group.context.project_generation,
                revision: group.context.editor_revision,
                command,
            }));
        }
    }
}

#[test]
fn replacing_a_sample_choice_cancels_preparation_and_only_matches_the_latest_commit() {
    let source = target();
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let mut asset = |name: &str| {
        let Created::Asset(id) = editor
            .execute(Command::from(hex_project::ClipCommand::AddAsset {
                path: name.into(),
                sample_rate: 48_000,
                frames: 128,
            }))
            .unwrap()
        else {
            panic!("asset")
        };
        id
    };
    let first = ArrangementSampleAudition {
        context: source.context,
        clip: source.anchor,
        event: None,
        expected_asset: asset("original.wav"),
        asset: asset("first.wav"),
    };
    let second = ArrangementSampleAudition {
        asset: asset("second.wav"),
        ..first
    };
    let mailbox = Mailbox::default();
    mailbox.set(Target::Sample(first));
    let preparing = mailbox.claim(Target::Sample(first)).unwrap();
    let latest = Target::Sample(second);
    mailbox.set(latest.clone());
    assert!(preparing.load(Ordering::Acquire));
    assert!(mailbox.claim(Target::Sample(first)).is_none());
    assert!(!latest.matches_release(&Request::Edit(first.command())));
    assert!(latest.matches_release(&Request::Edit(second.command())));
    let event = ArrangementSampleAudition {
        event: Some(1),
        ..second
    };
    assert!(!latest.matches_release(&Request::Edit(event.command())));
    let preparing = mailbox.claim(latest).unwrap();
    mailbox.clear(Some(Kind::Sample), false);
    assert!(preparing.load(Ordering::Acquire));
}

#[test]
fn variation_release_requires_the_exact_note_update() {
    let source = target();
    let mut editor = Editor::new(Project::new(48000).unwrap(), 4).unwrap();
    let Created::Track(track) = editor
        .execute(
            hex_project::MidiCommand::AddMidiTrack {
                name: "notes".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(
            hex_project::MidiCommand::PlaceMidiClipWithNotes {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::ONE,
                notes: vec![hex_project::MidiNoteInsert {
                    active: true,
                    start: BeatTime::ZERO,
                    duration: BeatTime::ONE,
                    pitch: 40,
                    velocity: 80,
                    channel: 0,
                }],
            }
            .into(),
        )
        .unwrap();
    let clip = &editor.project().track(track).unwrap().midi_clips()[0];
    let choice = |velocity| ArrangementVariationAudition {
        context: source.context,
        clip: clip.id(),
        edit: ClipVariation::Midi(
            vec![hex_project::MidiNoteUpdate {
                note: clip.notes()[0].id(),
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 41,
                velocity,
                channel: 0,
            }]
            .into(),
        ),
    };
    let mailbox = Mailbox::default();
    let first = Target::Variation(choice(70));
    let second = Target::Variation(choice(90));
    mailbox.set(first.clone());
    let preparing = mailbox.claim(first).unwrap();
    mailbox.set(second.clone());
    assert!(preparing.load(Ordering::Acquire));
    assert!(!second.matches_release(&Request::Edit(choice(70).command())));
    assert!(second.matches_release(&Request::Edit(choice(90).command())));
    editor.execute(choice(90).command()).unwrap();
    assert_eq!(
        editor.project().track(track).unwrap().midi_clips()[0].notes()[0].velocity(),
        90
    );
}

#[test]
fn fade_auditions_coalesce_by_target_and_match_only_their_own_release() {
    let source = target();
    let clip = source.anchor;
    let edits = |value| {
        let fade = hex_project::ClipFade::new(1_000, 0, value, 0).unwrap();
        [
            GainEdit::Fade { clip, fade },
            GainEdit::SelectionFade {
                clips: source.clips.clone(),
                edit: hex_project::ClipFadeEdit::FadeIn { frames: value },
            },
            GainEdit::FadeTrim {
                clip,
                edge: hex_project::TrimEdge::Left,
                frame: value,
            },
            GainEdit::EventFade {
                clip,
                event: 1,
                fade: Some(hex_project::AudioEventFade::new(0, fade).unwrap()),
            },
            GainEdit::EventFadeTrim {
                clip,
                event: 1,
                start: value,
                end: 1_000,
            },
        ]
    };
    for (held, latest) in edits(10).into_iter().zip(edits(20)) {
        assert!(held.same_gesture(&latest));
        assert!(held.matches_release(&latest.command()));
        for other in edits(20) {
            if other != latest {
                assert!(!held.same_gesture(&other));
                assert!(!held.matches_release(&other.command()));
            }
        }
    }
}

#[test]
fn sampler_motion_coalesces_until_the_control_changes_or_the_drag_ends() {
    use hex_engine::SamplerParameter::{AttackMs, DecayMs};
    let files = sampler_export::tests::Files::new(false);
    let (session, _) = sampler_export::tests::direct_sampler(&files);
    let track = &session.project().tracks()[0];
    let device = track.instrument().unwrap().id();
    let context = hex_engine::AudioSourceContext {
        project_generation: 1,
        editor_revision: 3,
    };
    let drag = |parameter, value| {
        Target::SamplerEdit(SamplerAudition {
            context,
            device,
            edit: SamplerDrag::parameter(None, parameter, value),
        })
    };
    let mailbox = Mailbox::default();
    let first = drag(AttackMs, 1.);
    mailbox.set(first.clone());
    let preparing = mailbox.claim(first).unwrap();
    mailbox.set(drag(AttackMs, 2.));
    mailbox.set(drag(AttackMs, 3.));
    assert!(!preparing.load(Ordering::Acquire));
    assert!(mailbox.lock().intent == Intent::Held(drag(AttackMs, 3.)));
    let decay = drag(DecayMs, 50.);
    mailbox.set(decay.clone());
    assert!(preparing.load(Ordering::Acquire));
    let preparing = mailbox.claim(decay.clone()).unwrap();
    mailbox.release(Kind::SamplerEdit);
    assert!(preparing.load(Ordering::Acquire));
    mailbox.clear(Some(Kind::SamplerEdit), true);
    assert!(mailbox.lock().intent == Intent::Released(decay.clone()));
    let release = |parameter| {
        Request::SamplerEdit(SamplerEdit::Parameter(SamplerParameterEdit {
            request_id: 1,
            project_generation: 1,
            revision: 3,
            owner: SamplerParameterOwner::Track(track.id()),
            device,
            parameter,
            value: 60.,
            cancel: Arc::new(AtomicBool::new(false)),
        }))
    };
    assert!(decay.matches_release(&release(DecayMs)));
    assert!(!decay.matches_release(&release(AttackMs)));
}

#[test]
fn event_gain_batches_coalesce_and_release_only_for_the_same_clip_and_events() {
    let source = target();
    let edit = |id, millidb| GainEdit::Events {
        clip: source.anchor,
        gains: vec![
            (1, hex_project::ClipGain::UNITY),
            (id, hex_project::ClipGain::new(millidb).unwrap()),
        ]
        .into(),
    };
    let held = edit(3, 1200);
    assert!(held.valid());
    assert!(held.same_gesture(&edit(3, 1600)));
    assert!(held.matches_release(&edit(3, 1750).command()));
    assert!(!held.same_gesture(&edit(2, 1200)));
    assert!(!held.matches_release(&edit(2, 1200).command()));
    assert!(held.retained_bytes() >= 2 * std::mem::size_of::<(u64, hex_project::ClipGain)>());
    assert!(
        !GainEdit::Events {
            clip: source.anchor,
            gains: Default::default()
        }
        .valid()
    );
}
