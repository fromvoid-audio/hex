use hex_project::{Command, Created, Editor, Project, TrackId};

fn setup() -> (Editor, [TrackId; 3]) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let tracks = std::array::from_fn(|index| {
        match editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: format!("track {index}"),
            }))
            .unwrap()
        {
            Created::Track(id) => id,
            result => panic!("unexpected add result: {result:?}"),
        }
    });
    (editor, tracks)
}

#[test]
fn additive_and_exclusive_solo_resolve_from_canonical_state() {
    let (mut editor, [first, second, third]) = setup();
    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: first,
            exclusive: false,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: second,
            exclusive: false,
        }))
        .unwrap();
    assert!(editor.project().track(first).unwrap().soloed());
    assert!(editor.project().track(second).unwrap().soloed());
    assert!(!editor.project().track(third).unwrap().soloed());

    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: third,
            exclusive: true,
        }))
        .unwrap();
    assert!(!editor.project().track(first).unwrap().soloed());
    assert!(!editor.project().track(second).unwrap().soloed());
    assert!(editor.project().track(third).unwrap().soloed());

    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: first,
            exclusive: false,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: third,
            exclusive: false,
        }))
        .unwrap();
    assert!(editor.project().track(first).unwrap().soloed());
    assert!(!editor.project().track(third).unwrap().soloed());
    assert!(!editor.project().track(second).unwrap().soloed());
}

#[test]
fn toggle_off_preserves_other_solos_and_invalid_ids_keep_history_unchanged() {
    let (mut editor, [first, second, stale]) = setup();
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(stale)))
        .unwrap();
    for track in [first, second] {
        editor
            .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
                track,
                exclusive: false,
            }))
            .unwrap();
    }
    editor.undo();
    let before = editor.project().clone();
    assert!(
        editor
            .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
                track: stale,
                exclusive: true,
            }))
            .is_err()
    );
    assert_eq!(editor.project(), &before);
    assert!(editor.can_redo());
    editor.redo();
    assert!(editor.project().track(first).unwrap().soloed());
    assert!(editor.project().track(second).unwrap().soloed());

    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: second,
            exclusive: true,
        }))
        .unwrap();
    assert!(editor.project().track(first).unwrap().soloed());
    assert!(!editor.project().track(second).unwrap().soloed());
}

#[test]
fn removing_a_soloed_track_and_undo_restore_the_exact_solo_state() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "only track".into(),
        }))
        .unwrap()
    else {
        panic!("track result");
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track,
            exclusive: false,
        }))
        .unwrap();
    let before = editor.project().clone();
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(track)))
        .unwrap();
    assert!(editor.project().track(track).is_none());
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    assert!(editor.project().track(track).unwrap().soloed());
}

#[test]
fn selected_solo_uses_one_group_intent_and_one_history_step() {
    let (mut editor, [first, outside, last]) = setup();
    for track in [first, outside] {
        editor
            .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
                track,
                exclusive: false,
            }))
            .unwrap();
    }
    let selection = hex_project::TrackSelectionIds::new(&[last, first]).unwrap();
    let before = editor.project().clone();
    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSoloTracks {
            tracks: selection.clone(),
            exclusive: false,
        }))
        .unwrap();
    assert!(
        editor.project().tracks().iter().all(|track| track.soloed()),
        "mixed states enable the complete discontiguous selection"
    );
    let enabled = editor.project().clone();
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    assert!(editor.redo());
    assert_eq!(editor.project(), &enabled);
    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSoloTracks {
            tracks: selection.clone(),
            exclusive: true,
        }))
        .unwrap();
    assert!(!editor.project().track(first).unwrap().soloed());
    assert!(!editor.project().track(last).unwrap().soloed());
    assert!(
        editor.project().track(outside).unwrap().soloed(),
        "disabling leaves outsiders intact"
    );
    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSoloTracks {
            tracks: selection,
            exclusive: true,
        }))
        .unwrap();
    assert!(editor.project().track(first).unwrap().soloed());
    assert!(editor.project().track(last).unwrap().soloed());
    assert!(
        !editor.project().track(outside).unwrap().soloed(),
        "exclusive enabling clears outsiders once"
    );
}

#[test]
fn stale_selected_solo_preserves_project_and_redo() {
    let (mut editor, [first, second, stale]) = setup();
    let selection = hex_project::TrackSelectionIds::new(&[first, stale]).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(stale)))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: second,
            exclusive: false,
        }))
        .unwrap();
    editor.undo();
    let before = editor.project().clone();
    assert!(
        editor
            .execute(Command::from(hex_project::TrackCommand::ToggleSoloTracks {
                tracks: selection,
                exclusive: true
            }))
            .is_err()
    );
    assert_eq!(editor.project(), &before);
    assert!(editor.can_redo());
    assert!(editor.redo());
    assert!(editor.project().track(second).unwrap().soloed());
}

#[test]
fn isolate_solo_tracks_enables_selection_disables_others_and_clear_all_solos_resets() {
    let (mut editor, [first, second, third]) = setup();
    for track in [first, second] {
        editor
            .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
                track,
                exclusive: false,
            }))
            .unwrap();
    }
    let before_isolate = editor.project().clone();
    // Isolating an already-soloed track keeps it soloed and clears every other track.
    let single = hex_project::TrackSelectionIds::new(&[first]).unwrap();
    editor
        .execute(Command::from(
            hex_project::TrackCommand::IsolateSoloTracks {
                tracks: single.clone(),
            },
        ))
        .unwrap();
    assert!(editor.project().track(first).unwrap().soloed());
    assert!(!editor.project().track(second).unwrap().soloed());
    assert!(!editor.project().track(third).unwrap().soloed());
    assert!(editor.undo());
    assert_eq!(editor.project(), &before_isolate);
    assert!(editor.redo());

    // Pressing isolate again on an already-isolated track toggles solo off with single-step Undo/Redo.
    let before_toggle_off = editor.project().clone();
    editor
        .execute(Command::from(
            hex_project::TrackCommand::IsolateSoloTracks { tracks: single },
        ))
        .unwrap();
    assert!(editor.project().tracks().iter().all(|t| !t.soloed()));
    assert!(editor.undo());
    assert_eq!(editor.project(), &before_toggle_off);
    assert!(editor.redo());
    assert!(editor.project().tracks().iter().all(|t| !t.soloed()));

    // Isolating a partially soloed multi-track selection (when no outsider is soloed)
    // enables every selected track rather than toggling off.
    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: second,
            exclusive: false,
        }))
        .unwrap();
    let pair = hex_project::TrackSelectionIds::new(&[second, third]).unwrap();
    editor
        .execute(Command::from(
            hex_project::TrackCommand::IsolateSoloTracks {
                tracks: pair.clone(),
            },
        ))
        .unwrap();
    assert!(!editor.project().track(first).unwrap().soloed());
    assert!(editor.project().track(second).unwrap().soloed());
    assert!(editor.project().track(third).unwrap().soloed());

    // Repeating isolate on the exact already-isolated multi-track selection toggles all solos off,
    // and repeating again isolates them back on.
    editor
        .execute(Command::from(
            hex_project::TrackCommand::IsolateSoloTracks {
                tracks: pair.clone(),
            },
        ))
        .unwrap();
    assert!(editor.project().tracks().iter().all(|t| !t.soloed()));
    editor
        .execute(Command::from(
            hex_project::TrackCommand::IsolateSoloTracks { tracks: pair },
        ))
        .unwrap();
    assert!(!editor.project().track(first).unwrap().soloed());
    assert!(editor.project().track(second).unwrap().soloed());
    assert!(editor.project().track(third).unwrap().soloed());

    // ClearAllSolos disables every solo atomically with single-step Undo/Redo.
    let before_clear = editor.project().clone();
    editor
        .execute(Command::from(hex_project::TrackCommand::ClearAllSolos))
        .unwrap();
    assert!(editor.project().tracks().iter().all(|t| !t.soloed()));
    assert!(editor.undo());
    assert_eq!(editor.project(), &before_clear);
    assert!(editor.redo());
    assert!(editor.project().tracks().iter().all(|t| !t.soloed()));

    // Stale selection refuses atomically before mutating.
    let stale = hex_project::TrackSelectionIds::new(&[first, third]).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(third)))
        .unwrap();
    let before_stale = editor.project().clone();
    assert!(
        editor
            .execute(Command::from(
                hex_project::TrackCommand::IsolateSoloTracks { tracks: stale }
            ))
            .is_err()
    );
    assert_eq!(editor.project(), &before_stale);
}
