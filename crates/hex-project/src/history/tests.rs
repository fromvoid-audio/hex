//! Unit tests for staged edits, retained source batches, capacity, gain epochs, and batches.

mod staged_edit_tests {
    use crate::history::*;

    fn insert() -> Command {
        Command::from(crate::DeviceCommand::InsertMainDevice {
            before: None,
            state: crate::test_instrument_state().unwrap(),
        })
    }

    #[test]
    fn removal_intent_follows_the_exact_history_edge_and_excludes_batches() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let add = || {
            Command::from(crate::TrackCommand::AddTrack {
                name: "keys".into(),
            })
        };
        let Created::Track(track) = editor.execute(add()).unwrap() else {
            panic!("track")
        };
        let remove = || Command::from(crate::TrackCommand::RemoveTrack(track));
        editor.execute(remove()).unwrap();
        assert_eq!(
            editor.next_history_removal(false),
            Some(HistoryRemoval::Track)
        );
        assert_eq!(
            editor.next_history_description(false).as_deref(),
            Some("remove track")
        );
        assert!(editor.undo());
        assert_eq!(
            editor.next_history_removal(true),
            Some(HistoryRemoval::Track)
        );
        assert_eq!(editor.next_history_removal(false), None);
        editor
            .execute_many_prepared(vec![remove(), add()], |_, _| Ok::<_, Invalid>(()))
            .unwrap();
        assert_eq!(editor.next_history_removal(false), None);
        assert_eq!(editor.next_history_removal(true), None);
    }

    #[test]
    fn staged_insert_is_private_until_its_one_history_commit() {
        let original = Project::new(48_000).unwrap();
        let mut editor = Editor::new(original.clone(), 2).unwrap();
        let abandoned = editor.stage_edit(insert()).unwrap();
        let candidate = abandoned.project().clone();
        assert_eq!(candidate.main_devices().len(), 1);
        assert_eq!(editor.project(), &original);
        assert!(!editor.can_undo());
        assert!(!editor.can_redo());
        drop(abandoned);
        assert_eq!(editor.project(), &original);

        let insertion = editor.stage_edit(insert()).unwrap();
        assert_eq!(insertion.project(), &candidate);
        assert_eq!(
            editor.commit_staged_edit(insertion).unwrap(),
            Created::Device(candidate.main_devices()[0].id())
        );
        assert_eq!(editor.project(), &candidate);
        assert!(editor.undo());
        assert!(editor.project().main_devices().is_empty());
        assert!(!editor.can_undo());
        assert!(editor.redo());
        assert_eq!(editor.project(), &candidate);
    }

    #[test]
    fn staged_history_keeps_undo_and_redo_private_until_exact_commit() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
        assert!(editor.stage_history(false).unwrap().is_none());
        editor.execute(insert()).unwrap();
        let before = editor.project().clone();

        let abandoned = editor.stage_history(false).unwrap().unwrap();
        assert!(abandoned.project().main_devices().is_empty());
        assert_eq!(abandoned.project().next_identity(), before.next_identity());
        drop(abandoned);
        assert_eq!(editor.project(), &before);
        assert!(editor.can_undo() && !editor.can_redo());

        let undo = editor.stage_history(false).unwrap().unwrap();
        assert!(!undo.is_redo());
        let expected = undo.project().clone();
        editor.commit_staged_history(undo).unwrap();
        assert_eq!(editor.next_history_description(false), None);
        assert_eq!(
            editor.next_history_description(true).as_deref(),
            Some("insert device")
        );
        assert_eq!(editor.project(), &expected);
        assert!(!editor.can_undo() && editor.can_redo());

        let redo = editor.stage_history(true).unwrap().unwrap();
        assert!(redo.is_redo());
        assert_eq!(redo.project(), &before);
        assert_eq!(editor.project(), &expected);
        editor.commit_staged_history(redo).unwrap();
        assert_eq!(
            editor.next_history_description(false).as_deref(),
            Some("insert device")
        );
        assert_eq!(editor.next_history_description(true), None);
        assert_eq!(editor.project(), &before);
        assert!(editor.can_undo() && !editor.can_redo());
    }

    #[test]
    fn staged_reorder_history_restores_interleaved_order_and_excludes_compound_edits() {
        use crate::{DeviceChainOwner, DeviceSelectionIds};

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "track".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let mut devices = Vec::new();
        for _ in 0..4 {
            let Created::Device(device) = editor
                .execute(Command::from(crate::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: crate::test_instrument_state().unwrap(),
                }))
                .unwrap()
            else {
                panic!("device");
            };
            devices.push(device);
        }
        let reorder = || {
            Command::from(crate::DeviceCommand::ReorderDevices {
                owner: DeviceChainOwner::Track(track),
                selected: DeviceSelectionIds::new(&[devices[0], devices[2]]).unwrap(),
                before: None,
            })
        };
        let original = editor.project().clone();
        editor.execute(reorder()).unwrap();
        let reordered = editor.project().clone();
        let reordered_ids: Vec<_> = reordered
            .track(track)
            .unwrap()
            .devices()
            .iter()
            .map(crate::Device::id)
            .collect();
        assert_eq!(
            reordered_ids,
            [devices[1], devices[3], devices[0], devices[2]]
        );

        let (owner, undo) = editor
            .stage_track_device_reorder_history(false)
            .unwrap()
            .unwrap();
        assert_eq!(owner, track);
        assert_eq!(undo.project(), &original);
        assert_eq!(editor.project(), &reordered);
        editor.commit_staged_history(undo).unwrap();
        let (owner, redo) = editor
            .stage_track_device_reorder_history(true)
            .unwrap()
            .unwrap();
        assert_eq!(owner, track);
        assert_eq!(redo.project(), &reordered);
        assert_eq!(editor.project(), &original);
        drop(redo);
        assert!(editor.can_redo());
        editor
            .execute_many_prepared::<(), Invalid>(
                vec![
                    reorder(),
                    Command::from(crate::TrackCommand::SetTrackGains {
                        gains: vec![(track, 0.5)],
                    }),
                ],
                |_, _| Ok(()),
            )
            .unwrap();
        let compound = editor.project().clone();
        assert!(
            editor
                .stage_track_device_reorder_history(false)
                .unwrap()
                .is_none()
        );
        assert_eq!(editor.project(), &compound);
        assert!(editor.can_undo());
        assert!(!editor.can_redo());
    }

    #[test]
    fn staged_history_refuses_foreign_and_obsolete_targets() {
        let initial = Project::new(48_000).unwrap();
        let mut editor = Editor::new(initial.clone(), 2).unwrap();
        let mut other = Editor::new(initial, 2).unwrap();
        editor.execute(insert()).unwrap();
        other.execute(insert()).unwrap();
        let before = editor.project().clone();

        let foreign = editor.stage_history(false).unwrap().unwrap();
        assert!(other.commit_staged_history(foreign).is_err());
        assert_eq!(other.project(), &before);
        assert!(other.can_undo() && !other.can_redo());

        let stale = editor.stage_history(false).unwrap().unwrap();
        assert!(editor.try_undo().unwrap());
        assert!(editor.try_redo().unwrap());
        assert!(editor.commit_staged_history(stale).is_err());
        assert_eq!(editor.project(), &before);
        assert!(editor.can_undo() && !editor.can_redo());
    }

    #[test]
    fn staged_edit_cannot_cross_editor_or_return_to_an_old_history_edge() {
        let original = Project::new(48_000).unwrap();
        let mut editor = Editor::new(original.clone(), 2).unwrap();
        let mut other = Editor::new(original.clone(), 2).unwrap();
        let foreign = editor.stage_edit(insert()).unwrap();
        assert!(other.commit_staged_edit(foreign).is_err());
        assert_eq!(other.project(), &original);
        assert!(!other.can_undo());

        let stale = editor.stage_edit(insert()).unwrap();
        editor
            .execute(Command::from(crate::TrackCommand::MasterGain { gain: 0.5 }))
            .unwrap();
        assert!(editor.try_undo().unwrap());
        assert_eq!(editor.project(), &original);
        assert!(editor.commit_staged_edit(stale).is_err());
        assert!(editor.can_redo());

        let before_redo = editor.stage_edit(insert()).unwrap();
        assert!(editor.try_redo().unwrap());
        assert!(editor.commit_staged_edit(before_redo).is_err());
        assert!(editor.project().main_devices().is_empty());
    }

    #[test]
    fn a_staged_no_op_keeps_redo_and_a_batch_invalidates_older_candidates() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
        editor
            .execute(Command::from(crate::TrackCommand::MasterGain { gain: 0.5 }))
            .unwrap();
        assert!(editor.undo());
        let no_op = editor
            .stage_edit(Command::from(crate::TrackCommand::MasterGain { gain: 1.0 }))
            .unwrap();
        editor.commit_staged_edit(no_op).unwrap();
        assert!(!editor.can_undo());
        assert!(editor.can_redo());

        let older = editor.stage_edit(insert()).unwrap();
        editor
            .execute_many_prepared(
                vec![Command::from(crate::TrackCommand::MasterGain { gain: 0.7 })],
                |_, _| Ok::<_, Invalid>(()),
            )
            .unwrap();
        assert!(editor.commit_staged_edit(older).is_err());
        assert!(editor.project().main_devices().is_empty());
        assert!(!editor.can_redo());
    }
}

mod retained_source_batch_tests {
    use crate::history::*;

    fn editor_with_receiver(retained: bool) -> (Editor, crate::TrackId, crate::SourceId) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(receiver) = editor
            .execute(Command::from(crate::MidiCommand::AddMidiTrack {
                name: "receiver".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::NativeSource(source) = editor
            .execute(Command::from(crate::LinkedSourceEdit::CreateNativeSource {
                name: "source".into(),
                devices: vec![crate::test_instrument_state().unwrap()],
                instrument_index: 0,
            }))
            .unwrap()
        else {
            panic!("source")
        };
        editor
            .execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
                track: receiver,
                source: Some(source),
            }))
            .unwrap();
        let mut snapshot = editor.project().snapshot();
        if retained {
            snapshot.retained_source_paths.push(receiver.value());
        }
        let editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 16).unwrap();
        (editor, receiver, source)
    }

    #[test]
    fn batches_validate_retained_receiver_before_preparation_and_preserve_history_on_refusal() {
        for unlink in [false, true] {
            let (mut editor, receiver, source) = editor_with_receiver(true);
            let Created::Track(unbound) = editor
                .execute(Command::from(crate::TrackCommand::AddTrack {
                    name: "unbound".into(),
                }))
                .unwrap()
            else {
                panic!("unbound track")
            };
            editor
                .execute(Command::from(crate::TrackCommand::RenameTrack {
                    track: receiver,
                    name: "changed".into(),
                }))
                .unwrap();
            assert!(editor.undo());
            let before = editor.project().snapshot();
            let undo = editor.can_undo();
            let redo = editor.can_redo();
            let mut called = false;
            // Assigning a receiver to an unbound track must fail validation before preparation
            // and preserve both project state and redo history.
            let invalid_result = editor.execute_many_prepared(
                vec![
                    Command::from(crate::TrackCommand::AddTrack {
                        name: "temporary".into(),
                    }),
                    Command::from(crate::LinkedSourceEdit::SetNativeSourceReceiver {
                        source,
                        track: Some(unbound),
                    }),
                ],
                |_, _| {
                    called = true;
                    Ok::<(), Invalid>(())
                },
            );
            assert!(invalid_result.is_err());
            assert!(!called, "invalid candidates must not reach preparation");
            assert_eq!(editor.project().snapshot(), before);
            assert_eq!(editor.can_undo(), undo);
            assert_eq!(editor.can_redo(), redo);

            // Unlinking or clearing a retained receiver succeeds and clears retained_source_path.
            let command = if unlink {
                Command::from(crate::LinkedSourceEdit::BindTrackSource {
                    track: receiver,
                    source: None,
                })
            } else {
                Command::from(crate::LinkedSourceEdit::SetNativeSourceReceiver {
                    source,
                    track: None,
                })
            };
            editor
                .execute_many_prepared(
                    vec![
                        Command::from(crate::TrackCommand::AddTrack {
                            name: "temporary".into(),
                        }),
                        command,
                    ],
                    |_, _| Ok::<(), Invalid>(()),
                )
                .unwrap();
            assert!(
                !editor
                    .project()
                    .track(receiver)
                    .unwrap()
                    .retained_source_path()
            );
            assert!(editor.undo());
            assert!(
                editor
                    .project()
                    .track(receiver)
                    .unwrap()
                    .retained_source_path()
            );
            let mut expected = before;
            expected.next_id = editor.project().next_identity();
            assert_eq!(editor.project().snapshot(), expected);
        }
    }

    #[test]
    fn valid_retained_and_ordinary_batches_remain_editable_and_undoable() {
        for retained in [false, true] {
            let (mut editor, receiver, source) = editor_with_receiver(retained);
            let before = editor.project().snapshot();
            editor
                .execute_many_prepared(
                    vec![
                        Command::from(crate::LinkedSourceEdit::SetNativeSourceReceiver {
                            source,
                            track: None,
                        }),
                        Command::from(crate::LinkedSourceEdit::SetNativeSourceReceiver {
                            source,
                            track: Some(receiver),
                        }),
                        Command::from(crate::TrackCommand::RenameTrack {
                            track: receiver,
                            name: "renamed".into(),
                        }),
                    ],
                    |_, _| Ok::<(), Invalid>(()),
                )
                .unwrap();
            assert_eq!(editor.project().track(receiver).unwrap().name(), "renamed");
            assert!(editor.undo());
            assert_eq!(editor.project().snapshot(), before);
            assert!(editor.redo());
            assert_eq!(editor.project().track(receiver).unwrap().name(), "renamed");
        }
    }

    fn add_peer(editor: &mut Editor, source: crate::SourceId) -> crate::TrackId {
        let Created::Track(peer) = editor
            .execute(Command::from(crate::MidiCommand::AddMidiTrack {
                name: "peer".into(),
            }))
            .unwrap()
        else {
            panic!("peer")
        };
        editor
            .execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
                track: peer,
                source: Some(source),
            }))
            .unwrap();
        peer
    }

    fn group(editor: &mut Editor, tracks: &[crate::TrackId]) -> crate::TrackId {
        let Created::Track(group) = editor
            .execute(Command::from(crate::TrackCommand::GroupTracks {
                tracks: crate::TrackSelectionIds::new(tracks).unwrap(),
                name: "group".into(),
            }))
            .unwrap()
        else {
            panic!("group")
        };
        group
    }

    #[test]
    fn deleting_retained_receiver_cannot_strand_surviving_source_peers() {
        for mode in 0..3 {
            let (mut editor, receiver, source) = editor_with_receiver(true);
            let peer = add_peer(&mut editor, source);
            let target = if mode == 2 {
                let inner = group(&mut editor, &[receiver]);
                group(&mut editor, &[inner])
            } else {
                receiver
            };
            editor
                .execute(Command::from(crate::TrackCommand::RenameTrack {
                    track: peer,
                    name: "changed".into(),
                }))
                .unwrap();
            assert!(editor.undo());
            let before = editor.project().snapshot();
            let undo = editor.can_undo();
            let mut prepared = false;
            let result = if mode == 1 {
                editor
                    .execute_many_prepared(
                        vec![Command::from(crate::TrackCommand::RemoveTrack(target))],
                        |_, _| {
                            prepared = true;
                            Ok::<(), Invalid>(())
                        },
                    )
                    .map(|_| ())
            } else {
                editor
                    .execute_prepared(
                        Command::from(crate::TrackCommand::RemoveTrack(target)),
                        |_| {
                            prepared = true;
                            Ok::<(), Invalid>(())
                        },
                    )
                    .map(|_| ())
            };
            assert!(result.is_err());
            assert!(!prepared);
            assert_eq!(editor.project().snapshot(), before);
            assert_eq!(editor.can_undo(), undo);
            assert!(editor.redo());
            assert_eq!(editor.project().track(peer).unwrap().name(), "changed");
        }
    }

    #[test]
    fn retained_receiver_and_all_peers_can_be_deleted_together_and_undone() {
        for grouped in [false, true] {
            let (mut editor, receiver, source) = editor_with_receiver(true);
            let peer = add_peer(&mut editor, source);
            let group = grouped.then(|| {
                let inner = group(&mut editor, &[receiver, peer]);
                group(&mut editor, &[inner])
            });
            let before = editor.project().snapshot();
            let command = match group {
                Some(group) => Command::from(crate::TrackCommand::RemoveTrack(group)),
                None => Command::from(crate::TrackCommand::RemoveTracks(vec![receiver, peer])),
            };
            editor.execute(command).unwrap();
            assert!(editor.project().track(receiver).is_none());
            assert!(editor.project().track(peer).is_none());
            assert_eq!(
                editor.project().native_source(source).unwrap().receiver(),
                None
            );
            assert!(editor.undo());
            assert_eq!(editor.project().snapshot(), before);
            assert!(editor.redo());
            assert!(editor.project().track(receiver).is_none());
        }
        let (mut editor, receiver, source) = editor_with_receiver(true);
        editor
            .execute(Command::from(crate::TrackCommand::RemoveTrack(receiver)))
            .unwrap();
        assert_eq!(
            editor.project().native_source(source).unwrap().receiver(),
            None
        );
        let (mut ordinary, receiver, source) = editor_with_receiver(false);
        let peer = add_peer(&mut ordinary, source);
        ordinary
            .execute(Command::from(crate::TrackCommand::RemoveTrack(receiver)))
            .unwrap();
        assert!(ordinary.project().track(peer).is_some());
        assert_eq!(
            ordinary.project().native_source(source).unwrap().receiver(),
            None
        );
    }
}

mod prepared_capacity_tests {
    use crate::history::*;

    #[test]
    fn fallible_simple_transitions_report_empty_and_retain_capacity() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
        assert!(!editor.try_undo().unwrap());
        assert!(!editor.try_redo().unwrap());
        for name in ["first", "second"] {
            editor
                .execute(Command::from(crate::TrackCommand::AddTrack {
                    name: name.into(),
                }))
                .unwrap();
        }
        assert!(editor.try_undo().unwrap());
        assert_eq!(editor.project().tracks().len(), 1);
        assert!(!editor.try_undo().unwrap());
        assert!(editor.try_redo().unwrap());
        assert_eq!(editor.project().tracks().len(), 2);
        assert!(!editor.try_redo().unwrap());
    }

    #[test]
    fn prepared_undo_and_redo_preserve_the_bounded_history() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
        for name in ["first", "second", "third"] {
            editor
                .execute(Command::from(crate::TrackCommand::AddTrack {
                    name: name.into(),
                }))
                .unwrap();
        }
        for expected_tracks in [2, 1] {
            assert!(
                editor
                    .undo_prepared(|_| Ok::<(), Invalid>(()))
                    .unwrap()
                    .is_some()
            );
            assert_eq!(editor.project().tracks().len(), expected_tracks);
        }
        assert!(
            editor
                .undo_prepared(|_| Ok::<(), Invalid>(()))
                .unwrap()
                .is_none()
        );
        for expected_tracks in [2, 3] {
            assert!(
                editor
                    .redo_prepared(|_| Ok::<(), Invalid>(()))
                    .unwrap()
                    .is_some()
            );
            assert_eq!(editor.project().tracks().len(), expected_tracks);
        }
        assert!(
            editor
                .redo_prepared(|_| Ok::<(), Invalid>(()))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn progressive_grouped_import_undo_redo_and_edits_never_exceed_undo_capacity() {
        let capacity = 2;
        let mut editor = Editor::new(Project::new(48_000).unwrap(), capacity).unwrap();
        let import_cmd = |name: &str, path: &str| {
            Command::from(crate::ClipCommand::ImportPreparedAudioTrackAt {
                before_track: None,
                name: name.into(),
                path: path.into(),
                source_sample_rate: 48_000,
                source_frames: 48_000,
                playback_frames: 48_000,
                conversion_version: 0,
                start: 0,
            })
        };

        // First progressive import chunk in group 1: undo = [0].
        editor
            .execute_grouped_audio_imports_prepared(
                vec![import_cmd("a", "a.wav")],
                crate::AudioImportWarp::Off,
                None,
                Some(1),
                0,
                |_, _| Ok::<(), Invalid>(()),
            )
            .unwrap();
        // Second unrelated edit fills undo capacity (undo = 2).
        editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "other".into(),
            }))
            .unwrap();
        // Undo once so redo is non-empty while undo holds the group-1 entry.
        assert!(editor.undo());
        assert!(editor.can_redo());

        // Second chunk of group 1 inserts into history while redo is preserved.
        editor
            .execute_grouped_audio_imports_prepared(
                vec![import_cmd("b", "b.wav")],
                crate::AudioImportWarp::Off,
                None,
                Some(1),
                0,
                |_, _| Ok::<(), Invalid>(()),
            )
            .unwrap();
        assert!(editor.undo.len() <= capacity);

        // Redo must never push undo past capacity.
        assert!(editor.redo());
        assert!(
            editor.undo.len() <= capacity,
            "undo len {} exceeded capacity {capacity} after redo",
            editor.undo.len()
        );

        // Subsequent edits must continue obeying capacity rather than leaking past it.
        for i in 0..4 {
            editor
                .execute(Command::from(crate::TrackCommand::AddTrack {
                    name: format!("extra-{i}"),
                }))
                .unwrap();
            assert!(
                editor.undo.len() <= capacity,
                "undo len {} exceeded capacity {capacity} on edit {i}",
                editor.undo.len()
            );
        }
        let mut undo_count = 0;
        while editor.undo() {
            undo_count += 1;
        }
        assert_eq!(undo_count, capacity);
    }
}

mod gain_touch_epoch_tests {
    use crate::history::*;
    #[test]
    fn ordinary_and_prepared_history_never_rewind_surviving_owner_epoch() {
        for prepared in [false, true] {
            let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
            let Created::Track(id) = editor
                .execute(Command::from(crate::TrackCommand::AddTrack {
                    name: "touch".into(),
                }))
                .unwrap()
            else {
                panic!("track")
            };
            editor
                .execute(Command::from(crate::TrackCommand::Gain {
                    track: id,
                    gain: 0.5,
                }))
                .unwrap();
            // Private metadata fixture: no production recording/adoption API is opened.
            Arc::make_mut(&mut editor.project).tracks[0]
                .gain_lane
                .recording_epoch = 9;
            if prepared {
                assert!(
                    editor
                        .undo_prepared::<_, Invalid>(|p| {
                            assert_eq!(p.track(id).unwrap().gain_lane().recording_epoch(), 9);
                            Ok(())
                        })
                        .unwrap()
                        .is_some()
                );
            } else {
                assert!(editor.undo());
            }
            assert_eq!(
                editor
                    .project
                    .track(id)
                    .unwrap()
                    .gain_lane()
                    .recording_epoch(),
                9
            );
            Arc::make_mut(&mut editor.project).tracks[0]
                .gain_lane
                .recording_epoch = 10;
            if prepared {
                assert!(
                    editor
                        .redo_prepared::<_, Invalid>(|p| {
                            assert_eq!(p.track(id).unwrap().gain_lane().recording_epoch(), 10);
                            Ok(())
                        })
                        .unwrap()
                        .is_some()
                );
            } else {
                assert!(editor.redo());
            }
            assert_eq!(
                editor
                    .project
                    .track(id)
                    .unwrap()
                    .gain_lane()
                    .recording_epoch(),
                10
            );
        }
    }
}

mod batch_tests {
    use crate::history::*;
    #[test]
    fn batch_prepares_once_and_one_undo_restores_all_commands() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let mut calls = 0;
        let (results, tracks) = editor
            .execute_many_prepared(
                vec![
                    Command::from(crate::TrackCommand::AddTrack {
                        name: "first".into(),
                    }),
                    Command::from(crate::TrackCommand::AddTrack {
                        name: "second".into(),
                    }),
                ],
                |candidate, results| {
                    calls += 1;
                    assert_eq!(results.len(), 2);
                    Ok::<_, Invalid>(candidate.tracks().len())
                },
            )
            .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(tracks, 2);
        assert_eq!(
            editor.next_history_description(false).as_deref(),
            Some("2 edits")
        );
        assert!(matches!(results[0], Created::Track(_)));
        assert!(matches!(results[1], Created::Track(_)));
        assert!(editor.undo());
        assert!(editor.project().tracks().is_empty());
        assert!(!editor.can_undo());
        assert!(editor.redo());
        assert_eq!(editor.project().tracks().len(), 2);
    }
    #[test]
    fn late_command_and_preparation_refusal_preserve_ids_and_redo() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "prior".into(),
            }))
            .unwrap();
        assert!(editor.undo());
        let before = editor.project().clone();
        let mut called = false;
        assert!(
            editor
                .execute_many_prepared(
                    vec![
                        Command::from(crate::TrackCommand::AddTrack {
                            name: "valid".into()
                        }),
                        Command::from(crate::TrackCommand::AddTrack {
                            name: String::new()
                        })
                    ],
                    |_, _| {
                        called = true;
                        Ok::<_, Invalid>(())
                    }
                )
                .is_err()
        );
        assert!(!called);
        assert_eq!(editor.project(), &before);
        assert!(editor.can_redo());
        assert!(!editor.can_undo());
        assert!(
            editor
                .execute_many_prepared(
                    vec![Command::from(crate::TrackCommand::AddTrack {
                        name: "valid".into()
                    })],
                    |_, _| Err::<(), _>(Invalid("preparation refused"))
                )
                .is_err()
        );
        assert_eq!(editor.project(), &before);
        assert!(editor.can_redo());
        assert!(!editor.can_undo());
    }
    #[test]
    fn empty_batch_preserves_redo_and_oversized_refuses_before_preparation() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "prior".into(),
            }))
            .unwrap();
        editor.undo();
        let before = editor.project().clone();
        editor
            .execute_many_prepared(Vec::new(), |_, results| {
                assert!(results.is_empty());
                Ok::<_, Invalid>(())
            })
            .unwrap();
        assert_eq!(editor.project(), &before);
        assert!(editor.can_redo());
        assert!(
            editor
                .execute_many_prepared(
                    vec![
                        Command::from(crate::TrackCommand::MasterGain { gain: 1.0 });
                        crate::MAX_CLIPS + 1
                    ],
                    |_, _| -> Result<(), Invalid> { panic!("must refuse before preparation") }
                )
                .is_err()
        );
        assert_eq!(editor.project(), &before);
        assert!(editor.can_redo());
    }

    fn import_track(editor: &mut Editor, index: usize) -> Result<(), Invalid> {
        editor.begin_track_import(1);
        editor
            .execute_grouped_audio_imports_prepared(
                vec![Command::from(
                    crate::ClipCommand::ImportPreparedAudioTrackAt {
                        before_track: None,
                        name: format!("stem {index}"),
                        path: format!("stem-{index}.wav").into(),
                        source_sample_rate: 48_000,
                        source_frames: 128,
                        playback_frames: 128,
                        conversion_version: 0,
                        start: 0,
                    },
                )],
                crate::AudioImportWarp::Off,
                None,
                Some(1),
                0,
                |_, _| Ok::<(), Invalid>(()),
            )
            .map(|_| ())
    }

    #[test]
    fn progressive_import_survives_eviction_but_respects_undo_and_branching() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
        let other = || {
            Command::from(crate::TrackCommand::AddTrack {
                name: "other".into(),
            })
        };
        for index in 0..55 {
            if index == 25 {
                editor.execute(other()).unwrap();
                editor.execute(other()).unwrap();
                assert!(editor.undo());
            }
            import_track(&mut editor, index).unwrap();
        }
        assert_eq!(editor.project().tracks().len(), 56);
        assert!(editor.redo());
        assert_eq!(editor.project().tracks().len(), 57);
        assert!(editor.undo());
        assert!(editor.undo());
        assert!(!editor.undo());
        assert_eq!(editor.project().tracks().len(), 55);
        assert_eq!(editor.project().assets().count(), 55);

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
        import_track(&mut editor, 0).unwrap();
        assert!(editor.undo());
        assert!(import_track(&mut editor, 1).is_err());
        editor.execute(other()).unwrap();
        assert!(import_track(&mut editor, 1).is_err());
        assert_eq!(editor.project().tracks().len(), 1);
        assert_eq!(editor.project().assets().count(), 0);
    }
}
