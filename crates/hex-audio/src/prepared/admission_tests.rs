use super::*;

#[test]
fn stop_admitted_after_fresh_fence_validation_stops_new_runtime() {
    let (mut control, mut callback) = channel(48_000).unwrap();
    control.publish(graph().0).unwrap();
    callback.begin_block();
    let fence = control.capture_fresh_runtime_fence().unwrap();
    let revision = control
        .publish_with_policy(
            graph().0,
            PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
        )
        .unwrap_or_else(|error| panic!("{}", error.reason));
    let barrier = std::sync::Arc::new(Barrier::new(2));
    callback.test_hooks.test_after_fresh_fence_validation = Some(Arc::clone(&barrier));
    std::thread::scope(|scope| {
        let callback_thread = scope.spawn(|| callback.begin_block());
        barrier.wait();
        control.stop();
        barrier.wait();
        callback_thread.join().unwrap();
    });
    assert_eq!(control.status.applied_revision.load(Acquire), revision);
    assert!(!control.status.playing.load(Acquire));
    assert_eq!(control.status.pending_stop_marker.load(Acquire), 0);
    assert_eq!(control.status.rejected_revision(), None);
    assert_eq!(control.reclaim(), 1);
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[test]
fn stale_fresh_runtime_fence_is_rechecked_after_retirement_backpressure() {
    let (mut control, mut callback) = channel(48_000).unwrap();
    control.publish(graph().0).unwrap();
    callback.begin_block();
    for _ in 0..RETIRED {
        control
            .publish_with_policy(graph().0, PublicationPolicy::InstallFreshRuntime)
            .unwrap();
        callback.begin_block();
    }
    assert!(callback.custody.retired().is_full());
    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    let fence = control.capture_fresh_runtime_fence().unwrap();
    let revision = control
        .publish_with_policy(
            graph_with_frame([0.91, -0.83]).0,
            PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
        )
        .unwrap();
    let ticket = control
        .command_with_ticket(PlaybackCommand::Seek(13))
        .unwrap();
    callback.begin_block();
    assert_eq!(control.status.applied_revision.load(Acquire), revision - 1);
    assert_eq!(control.status.consumed_command.load(Acquire), ticket);
    // A Seek while playing fades out, jumps and ramps in (#4140).
    assert_eq!(control.status.position.load(Acquire), 0);
    assert!(control.status.publication_pending.load(Acquire));
    let mut fade_out = [[0.0; 2]; 128];
    callback.render(&mut fade_out).unwrap();
    assert_eq!(control.status.position.load(Acquire), 13);
    let ramp = |frame: usize| [0.25 * (frame + 1) as f32 / 128.0; 2];
    let mut before_retry = [[0.0; 2]; 8];
    callback.render(&mut before_retry).unwrap();
    assert_eq!(before_retry, std::array::from_fn(ramp));
    assert_eq!(control.status.position.load(Acquire), 21);
    assert_eq!(control.reclaim(), RETIRED);
    callback.begin_block();
    assert_eq!(control.status.applied_revision.load(Acquire), revision - 1);
    assert_fresh_fence_rejection(&mut control, revision);
    let mut after_retry = [[0.0; 2]; 8];
    callback.render(&mut after_retry).unwrap();
    assert_eq!(after_retry, std::array::from_fn(|frame| ramp(frame + 8)));
    assert_eq!(control.status.position.load(Acquire), 29);
    assert_eq!(control.reclaim(), 1);
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[test]
fn rejected_candidate_is_held_until_control_reclaims_retirement_space() {
    let (mut control, mut callback) = channel(48_000).unwrap();
    for revision in 10..10 + RETIRED as u64 {
        callback
            .custody
            .retired_mut()
            .push(ReturnedPublication::Ordinary(Box::new(Publication {
                pcm_frames: 0,
                forwarded_pcm: false,
                revision,
                control_context_generation: 0,
                explicit_control_context: false,
                source_context: None,
                policy: PublicationPolicy::InstallFreshRuntime,
                fresh_runtime_cancellation: None,
                scheduled_cut_frame: None,
                streams: None,
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                native_references: None,
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                native_continuation: None,
                playback: Box::new(graph().0),
            })))
            .unwrap();
    }
    assert!(callback.custody.retired().is_full());

    let fence = control.capture_fresh_runtime_fence().unwrap();
    let (candidate, weak_candidate, _, _) = session_audio_graph();
    let rejected = control
        .publish_with_policy(
            candidate,
            PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
        )
        .unwrap();
    control.stop();
    callback.begin_block();

    assert_eq!(control.status.applied_revision.load(Acquire), 0);
    assert_fresh_fence_rejection(&mut control, rejected);
    assert!(callback.custody.held_retirement().is_some());
    assert!(weak_candidate.upgrade().is_some());

    assert_eq!(control.reclaim(), RETIRED);
    callback.begin_block();
    assert!(callback.custody.held_retirement().is_none());
    assert!(weak_candidate.upgrade().is_some());
    assert_eq!(control.reclaim(), 1);
    assert!(weak_candidate.upgrade().is_none());

    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

fn test_ordinary_publication(
    revision: u64,
    policy: PublicationPolicy,
    playback: Playback,
) -> Box<Publication> {
    Box::new(Publication {
        pcm_frames: 0,
        forwarded_pcm: false,
        revision,
        control_context_generation: 0,
        explicit_control_context: false,
        source_context: None,
        policy,
        fresh_runtime_cancellation: None,
        scheduled_cut_frame: None,
        streams: None,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        native_references: None,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        native_continuation: None,
        playback: Box::new(playback),
    })
}

#[test]
fn held_retirement_prevents_deferred_advance_from_overwriting_and_dropping_on_callback() {
    let (mut control, mut callback) = channel(48_000).unwrap();
    for revision in 10..10 + RETIRED as u64 {
        callback
            .custody
            .retired_mut()
            .push(ReturnedPublication::Ordinary(test_ordinary_publication(
                revision,
                PublicationPolicy::InstallFreshRuntime,
                graph().0,
            )))
            .unwrap();
    }
    let (held_graph, held_weak, _, _) = session_audio_graph();
    callback
        .custody
        .set_held_retirement(Some(ReturnedPublication::Ordinary(
            test_ordinary_publication(99, PublicationPolicy::InstallFreshRuntime, held_graph),
        )));
    let fence = control.capture_fresh_runtime_fence().unwrap();
    control.stop();
    let (deferred_graph, deferred_weak, _, _) = session_audio_graph();
    callback
        .custody
        .set_deferred(DeferredPublication::Ordinary(test_ordinary_publication(
            100,
            PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
            deferred_graph,
        )));

    let mut output = [[0.0; 2]; 8];
    callback.render(&mut output).unwrap();
    assert!(
        held_weak.upgrade().is_some(),
        "held_retirement must never be overwritten and dropped on the audio callback thread"
    );
    assert!(deferred_weak.upgrade().is_some());
    assert!(callback.custody.held_retirement().is_some());
    assert!(callback.custody.deferred().is_some());

    assert_eq!(control.reclaim(), RETIRED);
    callback.begin_block();
    assert!(callback.custody.held_retirement().is_none());
    assert!(callback.custody.deferred().is_none());
    assert_eq!(control.reclaim(), 2);
    assert!(held_weak.upgrade().is_none());
    assert!(deferred_weak.upgrade().is_none());
}

#[test]
fn drain_candidate_custody_on_control_drains_all_three_custody_slots() {
    let (mut control, mut callback) = channel(48_000).unwrap();
    let (held_graph, held_weak, _, _) = session_audio_graph();
    let (deferred_graph, deferred_weak, _, _) = session_audio_graph();
    let (queued_graph, queued_weak, _, _) = session_audio_graph();
    callback
        .custody
        .set_held_retirement(Some(ReturnedPublication::Ordinary(
            test_ordinary_publication(1, PublicationPolicy::InstallFreshRuntime, held_graph),
        )));
    callback
        .custody
        .set_deferred(DeferredPublication::Ordinary(test_ordinary_publication(
            2,
            PublicationPolicy::InstallFreshRuntime,
            deferred_graph,
        )));
    control.publish(queued_graph).unwrap();

    assert!(callback.drain_candidate_custody_on_control());
    assert!(callback.custody.held_retirement().is_none());
    assert!(callback.custody.deferred().is_none());
    assert!(callback.custody.publications().is_empty());
    assert!(held_weak.upgrade().is_none());
    assert!(deferred_weak.upgrade().is_none());
    assert!(queued_weak.upgrade().is_none());
}

#[test]
fn command_cut_distinguishes_captured_prefix_and_stop_boundary() {
    assert_eq!(
        command_cut(7, 4),
        CommandCut {
            stop_through: Some(3),
            process_through: 7,
        }
    );
    assert_eq!(
        command_cut(2, 8),
        CommandCut {
            stop_through: Some(7),
            process_through: 7,
        }
    );
    assert_eq!(
        command_cut(7, 0),
        CommandCut {
            stop_through: None,
            process_through: 7,
        }
    );
}

#[test]
fn stop_cut_suppresses_tickets_at_or_before_boundary_only() {
    for (stop_through, process_through, expected_position) in [
        (Some(2), 1, 0),
        (Some(2), 2, 0),
        (Some(2), 3, 33),
        (None, 3, 33),
    ] {
        let (mut control, mut callback) = channel(48_000).unwrap();
        assert!(control.publish(graph().0).is_ok());
        callback.begin_block();
        for frame in [11, 22, 33] {
            control.command(PlaybackCommand::Seek(frame)).unwrap();
        }
        callback.consume_commands_through(CommandCut {
            stop_through,
            process_through,
        });
        assert_eq!(control.status.position.load(Acquire), expected_position);
        assert_eq!(
            control.status.consumed_command.load(Acquire),
            process_through
        );
        control.request_shutdown();
        callback.begin_block();
        control.reclaim();
    }
}

#[test]
fn full_queue_does_not_advance_admitted_ticket_and_stop_never_wraps() {
    let (mut control, mut callback) = channel(48_000).unwrap();
    assert!(control.publish(graph().0).is_ok());
    for expected in 1..=COMMANDS as u64 {
        assert_eq!(
            control
                .command_with_ticket(PlaybackCommand::Seek(expected))
                .unwrap(),
            expected
        );
    }
    assert!(
        control
            .command_with_ticket(PlaybackCommand::Seek(99))
            .is_err()
    );
    assert_eq!(
        control.status.admitted_ticket.load(Acquire),
        COMMANDS as u64
    );
    callback.begin_block();
    assert_eq!(
        control.status.consumed_command.load(Acquire),
        COMMANDS as u64
    );

    control.command_ticket = u64::MAX - 1;
    control.status.admitted_ticket.store(u64::MAX - 1, Release);
    assert!(control.command_with_ticket(PlaybackCommand::Play).is_err());
    control.stop();
    assert_eq!(control.status.pending_stop_marker.load(Acquire), u64::MAX);
    callback.begin_block();
    assert!(!control.status.playing.load(Acquire));
    assert_eq!(control.status.pending_stop_marker.load(Acquire), 0);
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[test]
fn play_from_uses_one_ticket_and_priority_stop_cuts_it_off_under_full_queue() {
    let (mut control, mut callback) = channel(48_000).unwrap();
    assert!(control.publish(graph().0).is_ok());
    callback.begin_block();

    let ticket = control
        .command_with_ticket(PlaybackCommand::PlayFrom(37))
        .unwrap();
    assert_eq!(ticket, 1, "seek and start are admitted as one command");
    callback.begin_block();
    assert!(control.status.playing.load(Acquire));
    assert_eq!(control.status.position.load(Acquire), 37);
    assert_eq!(control.status.consumed_command.load(Acquire), ticket);

    control.command(PlaybackCommand::Pause).unwrap();
    callback.begin_block();
    for frame in 1..COMMANDS as u64 {
        control.command(PlaybackCommand::Seek(frame)).unwrap();
    }
    let play_from_ticket = control
        .command_with_ticket(PlaybackCommand::PlayFrom(91))
        .unwrap();
    assert_eq!(play_from_ticket, COMMANDS as u64 + 2);
    assert!(control.command(PlaybackCommand::Play).is_err());
    control.stop();
    callback.begin_block();
    assert!(!control.status.playing.load(Acquire));
    assert_eq!(control.status.position.load(Acquire), 0);
    assert_eq!(
        control.status.consumed_command.load(Acquire),
        play_from_ticket,
        "priority Stop consumes the queued prefix while suppressing playback"
    );

    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[test]
fn post_cut_admissions_remain_queued_until_the_next_actual_block() {
    let (mut control, mut callback) = channel(48_000).unwrap();
    assert!(control.publish(graph().0).is_ok());
    callback.begin_block();
    assert!(!control.status.playing.load(Acquire));

    // Capture the actual callback cut and marker, then admit Stop twice
    // and Play after that cut. Both Stops coalesce to the same cutoff.
    let entry_ticket = control.status.admitted_ticket.load(Acquire);
    let marker = control.status.pending_stop_marker.swap(0, AcqRel);
    let cut = command_cut(entry_ticket, marker);
    assert_eq!(cut.stop_through, None);
    control.stop();
    control.stop();
    let post_cut_play = control.command_with_ticket(PlaybackCommand::Play).unwrap();

    // Run the same captured cut production uses after the swap. The later
    // Play remains queued and the post-entry Stop marker is still pending.
    callback.consume_commands_through(cut);
    assert!(!control.status.playing.load(Acquire));
    assert_eq!(control.status.consumed_command.load(Acquire), 0);
    assert_eq!(
        control.status.pending_stop_marker.load(Acquire),
        post_cut_play
    );
    assert_eq!(
        callback.transport.commands().peek().unwrap().ticket,
        post_cut_play
    );

    // The next real block captures Stop + Play and applies them in order.
    callback.begin_block();
    assert!(control.status.playing.load(Acquire));
    assert_eq!(control.status.consumed_command.load(Acquire), post_cut_play);
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[cfg(feature = "allocation-probe")]
#[test]
fn derived_pcm_render_replace_and_retire_never_allocate_or_drop_on_callback() {
    fn transformed(cents: i16) -> (Playback, Weak<hex_engine::PreparedRevision>) {
        use hex_project::{Command, Created, Editor, Project};
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { clip, asset, track } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "audio".into(),
                path: "derived.wav".into(),
                sample_rate: 48_000,
                frames: 2_048,
            }))
            .unwrap()
        else {
            panic!("import")
        };
        editor
            .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
                clip,
                cents,
            }))
            .unwrap();
        let Created::Track(target) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "routed".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        editor
            .execute(Command::from(hex_project::RoutingCommand::SetAudioFeed {
                source: hex_project::RoutingOwner::Track(track),
                destination: target,
                gain: 0.5,
            }))
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                    track,
                    points: vec![hex_project::GainPoint {
                        incoming_gain: None,
                        beat: hex_project::BeatTime::ZERO,
                        gain: 0.5,
                        outgoing: hex_project::GainInterpolation::Step,
                    }],
                },
            ))
            .unwrap();
        let audio = hex_engine::Audio::new(
            48_000,
            (0..2_048)
                .map(|i| {
                    let x = (i as f32 * 0.173).sin() * 0.2;
                    [x, -x]
                })
                .collect(),
        )
        .unwrap();
        // The temporary default preparation cache is destroyed here. Only the
        // returned graph owns derived Audio; no UI/source/cache masks retirement.
        let revision = Arc::new(
            hex_engine::PreparedRevision::prepare(
                editor.project(),
                &std::collections::BTreeMap::from([(asset, audio)]),
                Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let weak = Arc::downgrade(&revision);
        (
            Playback::try_from_prepared_with_session(revision).unwrap(),
            weak,
        )
    }
    let (mut control, mut callback) = channel(48_000).unwrap();
    let mut roots = Vec::new();
    let mut output = [[0.0; 2]; 31];
    for cents in [137, 211, 337, 411] {
        let (graph, weak) = transformed(cents);
        roots.push(weak);
        let revision = control.publish(graph).unwrap();
        control.command(PlaybackCommand::Play).unwrap();
        // The three replacements need a 5 ms fade at 48 kHz. The final
        // candidate stays pending because control has not reclaimed either
        // retired graph. Shutdown must release that candidate too.
        let blocked = roots.len() > RETIRED + 1;
        let allocation = allocation_counter::measure(|| {
            for _ in 0..=240_usize.div_ceil(output.len()) {
                callback.begin_block();
                callback.render(&mut output).unwrap();
                if blocked || control.status.applied_revision.load(Acquire) == revision {
                    break;
                }
            }
        });
        assert_eq!((allocation.count_total, allocation.bytes_total), (0, 0));
        assert_eq!((allocation.count_current, allocation.bytes_current), (0, 0));
        let expected = if blocked { revision - 1 } else { revision };
        assert_eq!(control.status.applied_revision.load(Acquire), expected);
        assert!(
            roots.iter().all(|root| root.strong_count() > 0),
            "retired derived roots remain owned until control reclamation"
        );
    }
    control.request_shutdown();
    for _ in 0..3 {
        let allocation = allocation_counter::measure(|| {
            callback.begin_block();
        });
        assert_eq!(
            (
                allocation.count_total,
                allocation.bytes_total,
                allocation.count_current,
                allocation.bytes_current
            ),
            (0, 0, 0, 0)
        );
        control.reclaim();
    }
    assert!(roots.iter().all(|root| root.strong_count() == 0));
}

#[test]
fn split_gain_and_publication_each_reserve_before_the_other_actor_mutates() {
    for gain_first in [false, true] {
        let (mut control, mut callback) = channel(48_000).unwrap();
        control.status.split_endpoints.store(true, Release);
        if gain_first {
            control
                .gain_recording
                .begin(admission_gain_target(), 0.5)
                .unwrap();
            let (playback, weak) = graph();
            let refused = control.publish(playback).unwrap_err();
            assert_eq!(control.revision, 0);
            assert_eq!(
                control.publications.slots(),
                control.publications.buffer().capacity()
            );
            assert!(weak.upgrade().is_some());
            drop(refused);
            assert!(weak.upgrade().is_none());
        } else {
            control.publish(graph().0).unwrap();
            assert!(
                control
                    .gain_recording
                    .begin(admission_gain_target(), 0.5)
                    .is_err()
            );
            assert!(control.gain_recording.target().is_none());
            // Callback completion clears only publication; the next Begin
            // succeeds without any UI publication receipt collection.
            callback.begin_block();
            control
                .gain_recording
                .begin(admission_gain_target(), 0.5)
                .unwrap();
        }
    }
}

#[test]
fn unsplit_legacy_control_keeps_publish_then_begin_ordering() {
    let (mut control, mut callback) = channel(48_000).unwrap();
    control.publish(graph().0).unwrap();
    control
        .gain_recording
        .begin(admission_gain_target(), 0.5)
        .unwrap();
    callback.begin_block();
    assert!(!control.status.publication_pending.load(Acquire));
    assert!(!control.status.publication_pending.reserve_publication());
    // Publication completion did not clear gain's independent bit.
    assert_eq!(
        control.gain_recording.target(),
        Some(admission_gain_target())
    );
}

#[test]
fn arrangement_stopped_gate_holds_play_through_install_and_stop_keeps_priority() {
    for stop_stage in 0..3 {
        let (mut control, mut callback) = channel(48_000).unwrap();
        let mut old = graph().0;
        old.apply(PlaybackCommand::Seek(8));
        let revision = control
            .publish_with_policy_and_context_generation(
                old,
                PublicationPolicy::InstallFreshRuntime,
                7,
            )
            .unwrap();
        callback.begin_block();
        let gate = control.request_arrangement_edit_fence(7, revision).unwrap();
        callback.begin_block();
        assert_eq!(control.arrangement_edit_position(gate), Some(8));
        assert!(
            control.publish(graph().0).is_err(),
            "unrelated publication cannot cross gate"
        );
        let _ = control.command(PlaybackCommand::Play);
        callback.begin_block();
        assert!(!control.status.playing.load(Acquire));
        if stop_stage == 1 {
            control.stop();
            callback.begin_block();
        }
        let mut next = graph().0;
        next.apply(PlaybackCommand::Seek(16));
        let installed = control
            .publish_with_policy_and_context_generation(
                next,
                PublicationPolicy::InstallUnderStoppedArrangement(gate),
                7,
            )
            .unwrap();
        let _ = control.command(PlaybackCommand::Play);
        if stop_stage == 2 {
            control.stop();
        }
        #[cfg(feature = "allocation-probe")]
        let measured = allocation_counter::measure(|| callback.begin_block());
        #[cfg(not(feature = "allocation-probe"))]
        callback.begin_block();
        #[cfg(feature = "allocation-probe")]
        {
            assert_eq!(measured.count_total, 0);
            assert_eq!(measured.bytes_total, 0);
            assert_eq!(measured.count_current, 0);
            assert_eq!(measured.bytes_current, 0);
        }
        assert_eq!(control.status.applied_revision.load(Acquire), installed);
        assert!(!control.status.playing.load(Acquire));
        let position = callback
            .custody
            .active()
            .and_then(ActivePublication::ordinary)
            .unwrap()
            .playback
            .position();
        assert_eq!(position, if stop_stage == 0 { 16 } else { 0 });
        let _ = control.command(PlaybackCommand::Play);
        callback.begin_block();
        assert!(
            !control.status.playing.load(Acquire),
            "accepted candidate retains gate until ACK owner retires it"
        );
        control.release_stopped_edit_fence(gate);
        control.command(PlaybackCommand::Play).unwrap();
        callback.begin_block();
        assert!(control.status.playing.load(Acquire));
        control.request_shutdown();
        callback.begin_block();
        control.reclaim();
    }
}

#[test]
fn live_arrangement_gate_inherits_installation_cursor_and_priority_stop() {
    // Keep the clip sounding past both sides of the 5 ms replacement cut.
    let sounding = |level| {
        let audio = hex_engine::Audio::new(48_000, vec![[level; 2]]).unwrap();
        let clip = hex_engine::Clip::new(audio, 0, 1024, true).unwrap();
        let track = hex_engine::Track::new(vec![clip], 1.0, false).unwrap();
        Playback::from_shared(Arc::new(
            hex_engine::Project::new(48_000, vec![track]).unwrap(),
        ))
    };
    for stop in [false, true] {
        let (mut control, mut callback) = channel(48_000).unwrap();
        let revision = control
            .publish_with_policy_and_context_generation(
                sounding(0.25),
                PublicationPolicy::InstallFreshRuntime,
                7,
            )
            .unwrap();
        callback.begin_block();
        control.command(PlaybackCommand::Play).unwrap();
        let gate = control
            .request_live_arrangement_edit_fence(7, revision)
            .unwrap();
        let mut pcm = [[0.0; 2]; 8];
        callback.begin_block();
        callback.render(&mut pcm).unwrap();
        assert_eq!(control.arrangement_edit_playing(gate), Some(true));
        let captured = control.arrangement_edit_position(gate).unwrap();
        callback.begin_block();
        callback.render(&mut pcm).unwrap();
        callback.begin_block();
        callback.render(&mut pcm).unwrap();
        assert!(control.publish(graph().0).is_err());
        let installed = control
            .publish_with_policy_and_context_generation(
                sounding(0.5),
                PublicationPolicy::InheritUnderArrangement(gate),
                7,
            )
            .unwrap();
        if stop {
            control.stop();
        }
        let mut ramp = [[0.0; 2]; 480];
        let run = |callback: &mut Callback, ramp: &mut [Frame], pcm: &mut [Frame]| {
            if stop {
                // Stop must silence the current block. The held edit can
                // inherit the stopped cursor at the very next boundary.
                callback.begin_block();
                callback.render(pcm).unwrap();
                assert_eq!(*pcm, [[0.0; 2]; 8]);
                assert!(!control.status.playing.load(Acquire));
            } else {
                for (i, chunk) in ramp.chunks_mut(8).enumerate() {
                    callback.begin_block();
                    callback.render(chunk).unwrap();
                    let expected = if i < 30 { revision } else { installed };
                    assert_eq!(control.status.applied_revision.load(Acquire), expected);
                }
            }
            callback.begin_block();
            callback.render(pcm).unwrap();
        };
        #[cfg(feature = "allocation-probe")]
        {
            let measured = allocation_counter::measure(|| run(&mut callback, &mut ramp, &mut pcm));
            assert_eq!((measured.count_total, measured.bytes_total), (0, 0));
            assert_eq!((measured.count_current, measured.bytes_current), (0, 0));
        }
        #[cfg(not(feature = "allocation-probe"))]
        run(&mut callback, &mut ramp, &mut pcm);
        assert_eq!(control.status.applied_revision.load(Acquire), installed);
        assert_eq!(control.status.playing.load(Acquire), !stop);
        let active = callback
            .custody
            .active()
            .and_then(ActivePublication::ordinary)
            .unwrap();
        if stop {
            assert_eq!(active.playback.position(), 0);
            assert_eq!(pcm, [[0.0; 2]; 8]);
        } else {
            for (i, frame) in ramp.iter().enumerate() {
                let expected = if i < 240 {
                    0.25 * (1.0 - (i + 1) as f32 / 240.0)
                } else {
                    0.5 * (i - 239) as f32 / 240.0
                };
                assert!(
                    frame.iter().all(|v| (*v - expected).abs() < 1e-5),
                    "frame {i}: {frame:?} expected {expected}"
                );
            }
            assert!(active.playback.position() > captured + 8);
            assert_eq!(pcm, [[0.5; 2]; 8]);
        }
        control.release_stopped_edit_fence(gate);
        control.request_shutdown();
        callback.begin_block();
        control.reclaim();
    }
}

#[test]
fn arrangement_stopped_gate_refuses_an_earlier_play_without_changing_runtime() {
    let (mut control, mut callback) = channel(48_000).unwrap();
    let revision = control
        .publish_with_policy_and_context_generation(
            graph().0,
            PublicationPolicy::InstallFreshRuntime,
            7,
        )
        .unwrap();
    callback.begin_block();
    control.command(PlaybackCommand::Play).unwrap();
    let gate = control.request_arrangement_edit_fence(7, revision).unwrap();
    callback.begin_block();
    assert_eq!(
        control.stopped_edit_fence_state(gate),
        StoppedEditFenceState::Refused
    );
    assert!(control.status.playing.load(Acquire));
    control.release_stopped_edit_fence(gate);
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn test_native_endpoint(
    root: u64,
    instance: u64,
) -> (
    crate::plugin_effects::NativeEffectCallback,
    hex_plugin_host::transport::Control,
    hex_plugin_host::transport::Worker,
) {
    let binding = hex_lattice_contract::ForeignProcessorBinding {
        root,
        instance,
        graph: 1,
        epoch: 1,
    };
    let identity = hex_lattice::ProcessorInstanceIdentity::new(
        hex_lattice::ProcessorChainOwner::Main,
        instance,
    )
    .unwrap();
    let state =
        hex_engine::default_native_device_state(hex_devices::utility::UTILITY_TYPE_ID).unwrap();
    let (transport_control, transport_cb, worker) =
        hex_plugin_host::transport::native_pcm_channel_from_completed_prefix(binding, 4, 0)
            .unwrap();
    let endpoint = crate::plugin_effects::NativeEffectCallback::for_test(
        identity,
        binding,
        state,
        transport_cb,
    );
    (endpoint, transport_control, worker)
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn active_paused_and_held_endpoints_return_in_order_without_callback_allocations() {
    let (mut control, mut callback) = channel(44_100).unwrap();
    let root = control.output_identity().unwrap();
    let (active, _active_control, _active_worker) = test_native_endpoint(root, 2);
    let (paused, _paused_control, _paused_worker) = test_native_endpoint(root, 3);
    callback
        .plugins
        .native_sources_mut()
        .install_for_test(active);
    callback
        .plugins
        .paused_native_sources_mut()
        .install_for_test(paused);

    let poll = |callback: &mut Callback| {
        #[cfg(feature = "allocation-probe")]
        {
            let measured =
                allocation_counter::measure(|| callback.return_requested_native_sources());
            assert_eq!((measured.count_total, measured.bytes_total), (0, 0));
            assert_eq!((measured.count_current, measured.bytes_current), (0, 0));
        }
        #[cfg(not(feature = "allocation-probe"))]
        callback.return_requested_native_sources();
    };
    let returned = control.native_endpoint_returns.as_mut().unwrap();
    poll(&mut callback);
    assert!(returned.is_empty());

    callback.plugins.native_sources_mut().request_epoch_return();
    callback
        .plugins
        .paused_native_sources_mut()
        .request_epoch_return();
    poll(&mut callback);
    assert!(!callback.plugins.native_sources().has_endpoints());
    assert!(callback.plugins.paused_native_sources().has_endpoints());
    let first = returned.pop().unwrap();
    poll(&mut callback);
    assert!(!callback.has_native_source_endpoints());
    let second = returned.pop().unwrap();
    assert!(returned.is_empty());

    callback.plugins.set_held_native_return(Some(second));
    poll(&mut callback);
    assert!(callback.plugins.native_endpoints_drained());
    let retried = returned.pop().unwrap();
    assert!(returned.is_empty());
    drop((first, retried));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn priority_stop_marker_revokes_native_effects_as_stop_not_fault() {
    let (mut control, mut callback) = channel(48_000).unwrap();
    control.publish(graph().0).unwrap();
    callback.begin_block();
    let (endpoint, transport_control, _worker) =
        test_native_endpoint(control.output_identity().unwrap(), 2);
    callback
        .plugins
        .native_sources_mut()
        .install_for_test(endpoint);

    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    assert!(!transport_control.is_revoked());
    assert!(!transport_control.was_revoked_for_stop());

    // Priority stop sets `pending_stop_marker` before `begin_block` runs.
    // `begin_block_inner` must stop-revoke (not fault-revoke) so Control does
    // not falsely degrade healthy VST3 plugins on Stop.
    control.stop();
    callback.begin_block();
    assert!(transport_control.is_revoked());
    assert!(
        transport_control.was_revoked_for_stop(),
        "PriorityStop via pending_stop_marker must mark healthy native effects stop-revoked"
    );
    assert_eq!(transport_control.take_callback_fault(), None);

    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn mid_block_stop_marker_at_finish_native_effect_callback_marks_stop_revoked() {
    let (mut control, mut callback) = channel(48_000).unwrap();
    control.publish(graph().0).unwrap();
    callback.begin_block();
    let (endpoint, transport_control, _worker) =
        test_native_endpoint(control.output_identity().unwrap(), 3);
    callback
        .plugins
        .native_sources_mut()
        .install_for_test(endpoint);

    // Stop arrives mid-callback after begin_block and before finish_native_effect_callback.
    control.stop();
    assert_eq!(
        callback.finish_native_effect_callback(true),
        OutputTransportDelivery::Cancelled
    );
    assert!(transport_control.is_revoked());
    assert!(
        transport_control.was_revoked_for_stop(),
        "mid-block pending_stop_marker must stop-revoke healthy native effects"
    );
    assert_eq!(transport_control.take_callback_fault(), None);

    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn faded_and_immediate_transport_stop_mark_healthy_native_effects_stop_revoked() {
    let project = hex_project::Project::new(48_000).unwrap();
    let prepared = Arc::new(
        hex_engine::PreparedRevision::prepare(
            &project,
            &std::collections::BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    for playing_before_stop in [true, false] {
        let (mut control, mut callback) = channel(48_000).unwrap();
        control
            .publish(hex_engine::playback::Playback::from_prepared(Arc::clone(
                &prepared,
            )))
            .unwrap();
        callback.begin_block();
        let (endpoint, transport_control, _worker) =
            test_native_endpoint(control.output_identity().unwrap(), 4);
        callback
            .plugins
            .native_sources_mut()
            .install_for_test(endpoint);

        if playing_before_stop {
            control.command(PlaybackCommand::Play).unwrap();
            callback.begin_block();
            let mut block = [[0.0; 2]; 128];
            callback.render(&mut block).unwrap();
        }
        assert!(!transport_control.is_revoked());
        assert!(!transport_control.was_revoked_for_stop());

        // Ordinary Transport(Stop) — used by latency rebuilds — must stop-revoke
        // healthy native endpoints rather than fault-revoking them as degraded.
        control
            .action_with_ticket(PlaybackAction::Transport(PlaybackCommand::Stop))
            .unwrap();
        let mut block = [[0.0; 2]; 128];
        for _ in 0..8 {
            callback.begin_block();
            callback.render(&mut block).unwrap();
            if !control.status.playing.load(Acquire) && transport_control.is_revoked() {
                break;
            }
        }
        assert!(
            transport_control.is_revoked(),
            "playing_before_stop={playing_before_stop}"
        );
        assert!(
            transport_control.was_revoked_for_stop(),
            "ordinary Transport(Stop) must stop-revoke healthy native effects (playing_before_stop={playing_before_stop})"
        );
        assert_eq!(transport_control.take_callback_fault(), None);

        control.request_shutdown();
        callback.begin_block();
        control.reclaim();
    }
}
