//! Verified Arrangement route dispatch through Session and its real audio sink.
use super::*;
use hex_project::{Command, Created, TrackDestination, TrackSelectionIds};
use hex_session::service::DeviceInsertOutcome;

#[test]
fn verified_group_entry_waits_for_the_exact_callback_receipt() {
    check_verified_group_entry(EntryScenario::Reorder);
}

#[test]
fn verified_group_route_history_waits_for_each_exact_callback_receipt() {
    check_verified_group_entry(EntryScenario::History);
}

#[test]
fn verified_first_child_request_waits_for_the_exact_callback_receipt() {
    check_verified_group_entry(EntryScenario::FirstChild);
}

#[test]
fn verified_first_child_undo_and_redo_wait_for_their_audio_receipts() {
    check_verified_group_entry(EntryScenario::FirstChildHistory);
}

enum EntryScenario {
    Reorder,
    History,
    FirstChild,
    FirstChildHistory,
}

fn check_verified_group_entry(scenario: EntryScenario) {
    let _native = native_fixture();
    let files = Files::new();
    let mut h = actual_native_harness();
    h.next();
    h.open();
    h.run(Request::NewWithAudioMode {
        mode: DocumentAudioMode::VerifiedStreaming,
        reservation: Some(AudioPolicy::source_reservation()),
    });
    h.open();
    h.applied(h.context.unwrap());
    let imported = h.run(Request::Import(files.constant_wav(
        "child.wav",
        48_000,
        32_768,
        &[2048, 2048],
    )));
    h.applied(h.context.unwrap());
    let child = imported.state.project.tracks()[0].id();
    let imported = h.run(Request::Import(files.constant_wav(
        "moving.wav",
        48_000,
        32_768,
        &[8192, 8192],
    )));
    h.applied(h.context.unwrap());
    let leaf = imported.state.project.tracks()[1].id();
    let grouped = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[child]).unwrap(),
            name: "group".into(),
        },
    )));
    let Some(Created::Track(group)) = grouped.created else {
        panic!("group");
    };
    let first_child = matches!(
        scenario,
        EntryScenario::FirstChild | EntryScenario::FirstChildHistory
    );
    let (original, expected_rows, child_parent) = if first_child {
        h.applied(h.context.unwrap());
        h.run(Request::Edit(Command::from(
            hex_project::TrackCommand::ReparentTracks {
                tracks: TrackSelectionIds::new(&[child]).unwrap(),
                destination: TrackDestination {
                    parent_group: None,
                    before: Some(group),
                },
            },
        )));
        h.applied(h.context.unwrap());
        // The empty Group's gain makes the successor distinguishable in PCM.
        let original = h.run(Request::Edit(Command::from(
            hex_project::TrackCommand::Gain {
                track: group,
                gain: 0.5,
            },
        )));
        (original, [child, group, leaf], None)
    } else {
        (grouped, [group, child, leaf], Some(group))
    };
    let predecessor = h.applied(h.context.unwrap());
    assert_eq!(predecessor.context.editor_revision, original.state.revision);
    let rows = |event: &Event| {
        event
            .state
            .project
            .tracks()
            .iter()
            .map(|track| track.id())
            .collect::<Vec<_>>()
    };
    assert_eq!(rows(&original), expected_rows);
    assert_eq!(
        original.state.project.track(child).unwrap().parent_group(),
        child_parent
    );
    assert_eq!(
        original.state.project.track(leaf).unwrap().parent_group(),
        None
    );
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let applied_source = |h: &Harness| {
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .applied_audio_source()
    };
    let deadline = Instant::now() + h.wait;
    while h.render() != [[0.3125; 2]; 64] {
        assert!(
            Instant::now() < deadline,
            "original file-backed mix did not play"
        );
        std::thread::yield_now();
    }
    assert_eq!(applied_source(&h), Some(predecessor));
    let generation = predecessor.context.project_generation;
    let selection = TrackSelectionIds::new(&[leaf]).unwrap();
    let pending = h.run(Request::ReparentTracks {
        project_generation: generation,
        revision: original.state.revision,
        tracks: selection.clone(),
        destination: TrackDestination {
            parent_group: Some(group),
            before: None,
        },
    });
    assert!(
        !pending.request_complete,
        "track move completed before audio"
    );
    assert_eq!(
        pending.status.as_deref(),
        Some("track move pending · waiting for audio")
    );
    assert_eq!(pending.state.project, original.state.project);
    assert_eq!(pending.state.revision, original.state.revision);
    assert_eq!(applied_source(&h), Some(predecessor));
    h.render();
    assert_eq!(applied_source(&h), Some(predecessor));
    let installed = h.next_with_audio();
    assert!(installed.error.is_none(), "{:?}", installed.error);
    assert!(installed.request_complete);
    let receipt = installed.device_insert_complete.as_ref().unwrap();
    assert_eq!(receipt.outcome, DeviceInsertOutcome::Installed);
    let applied = applied_source(&h).unwrap();
    assert_eq!(applied.context, receipt.submission.context);
    assert_eq!(applied.audio_revision, receipt.submission.audio_revision);
    assert_eq!(applied.output_identity, receipt.submission.output_identity);
    assert_eq!(applied.output_identity, predecessor.output_identity);
    assert_eq!(installed.state.revision, original.state.revision + 1);
    assert_eq!(
        installed.state.project.track(leaf).unwrap().parent_group(),
        Some(group)
    );
    assert_eq!(rows(&installed), expected_rows);
    assert_eq!(
        installed.state.project.track(child).unwrap().parent_group(),
        child_parent
    );
    if first_child {
        let deadline = Instant::now() + h.wait;
        while h.render() != [[0.1875; 2]; 64] {
            assert!(
                Instant::now() < deadline,
                "first-child route did not reach the expected mix"
            );
            std::thread::yield_now();
        }
        if matches!(scenario, EntryScenario::FirstChild) {
            return;
        }
    }
    if matches!(
        scenario,
        EntryScenario::History | EntryScenario::FirstChildHistory
    ) {
        let before = Arc::clone(&original.state.project);
        let after = Arc::clone(&installed.state.project);
        let mut current = installed;
        let mut source = applied;
        for (request, expected, label) in [
            (Request::Undo, before, "Undo"),
            (Request::Redo, after, "Redo"),
        ] {
            let pending = h.run(request);
            assert!(pending.history_feedback.is_none());
            assert!(!pending.request_complete, "{label} completed before audio");
            assert_eq!(
                pending.status.as_deref(),
                Some("history pending · waiting for audio")
            );
            assert_eq!(pending.state.project, current.state.project);
            assert_eq!(pending.state.revision, current.state.revision);
            assert_eq!(applied_source(&h), Some(source));
            h.render();
            assert_eq!(applied_source(&h), Some(source));
            let committed = h.next_with_audio();
            assert!(committed.error.is_none(), "{:?}", committed.error);
            assert!(committed.request_complete);
            assert_eq!(committed.status.as_deref(), Some("history committed"));
            assert!(
                committed
                    .history_feedback
                    .as_deref()
                    .is_some_and(|text| text.starts_with(&label.to_lowercase()))
            );
            assert_eq!(committed.state.project, expected);
            assert_eq!(committed.state.revision, current.state.revision + 1);
            let receipt = committed.device_insert_complete.as_ref().unwrap();
            assert_eq!(receipt.outcome, DeviceInsertOutcome::Installed);
            source = applied_source(&h).unwrap();
            assert_eq!(source.context, receipt.submission.context);
            assert_eq!(source.audio_revision, receipt.submission.audio_revision);
            assert_eq!(source.output_identity, predecessor.output_identity);
            assert_eq!(source.output_identity, receipt.submission.output_identity);
            if first_child {
                let expected_gain = if label == "Undo" { 0.3125 } else { 0.1875 };
                let deadline = Instant::now() + h.wait;
                while h.render() != [[expected_gain; 2]; 64] {
                    assert!(
                        Instant::now() < deadline,
                        "{label} did not reach the expected file-backed mix"
                    );
                    std::thread::yield_now();
                }
            }
            current = committed;
        }
        return;
    }
    let reordered = h.run(Request::ReorderTracks {
        project_generation: generation,
        revision: installed.state.revision,
        tracks: selection,
        before: Some(child),
    });
    assert!(reordered.request_complete);
    assert!(reordered.device_insert_complete.is_none());
    assert_eq!(reordered.state.revision, installed.state.revision + 1);
    assert_eq!(
        reordered.state.project.track(leaf).unwrap().parent_group(),
        Some(group)
    );
    assert_eq!(rows(&reordered), [group, leaf, child]);
    h.applied(h.context.unwrap());
    let undo_reorder = h.run(Request::Undo);
    assert!(undo_reorder.error.is_none(), "{:?}", undo_reorder.error);
    assert!(undo_reorder.request_complete);
    assert!(undo_reorder.device_insert_complete.is_none());
    assert_eq!(undo_reorder.state.project, installed.state.project);
}
