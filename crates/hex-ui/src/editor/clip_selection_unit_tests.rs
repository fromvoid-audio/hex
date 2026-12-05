use super::test_fixture::fixture;
use super::*;

#[test]
fn additive_range_on_another_track_preserves_toggle_fallback() {
    let (project, clips, other) = fixture();
    let owner = |clip| {
        project
            .tracks()
            .iter()
            .find(|track| {
                track.clips().iter().any(|c| c.id() == clip)
                    || track.midi_clips().iter().any(|c| c.id() == clip)
            })
            .unwrap()
            .id()
    };
    let mut selection = super::ClipSelection::default();
    selection.only(owner(clips[0]), clips[0]);
    let modifiers = Modifiers {
        platform: true,
        shift: true,
        ..Default::default()
    };
    selection.select(&project, owner(other), other, modifiers);
    assert_eq!(selection.members, BTreeSet::from([clips[0], other]));
    // If the range anchor has been invalidated, command+shift still toggles.
    selection.anchor = None;
    selection.select(&project, owner(other), other, modifiers);
    assert_eq!(selection.members, BTreeSet::from([clips[0]]));
}

#[test]
fn shift_selection_follows_the_anchor_across_a_track_move_and_undo() {
    let (project, clips, other) = fixture();
    let source = project.tracks()[0].id();
    let target = project.tracks()[1].id();
    let mut editor = hex_project::Editor::new(project, 8).unwrap();
    let mut selection = ClipSelection::default();
    let anchor = clips[0];
    selection.only(source, anchor);
    selection.reconcile(editor.project(), 0, 0);
    editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::MoveClip {
                clip: anchor,
                track: target,
                start: 48_000,
            },
        ))
        .unwrap();

    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    selection.reconcile(editor.project(), 0, 1);
    selection.select(editor.project(), target, other, shift);
    assert_eq!(selection.members, BTreeSet::from([anchor, other]));
    assert!(editor.undo());
    selection.reconcile(editor.project(), 0, 2);
    selection.select(editor.project(), source, clips[2], shift);
    assert_eq!(selection.members, clips[..=2].iter().copied().collect());
}
