//! Focused visibility contract using the same private projection as the UI.
#[path = "../src/editor/arrangement_focus/interval.rs"]
mod interval;
#[path = "../src/editor/track_reorder/subtree.rs"]
mod subtree;
#[path = "../src/editor/track_hierarchy_indent.rs"]
mod track_hierarchy_indent;
#[path = "../src/editor/arrangement_focus/visibility.rs"]
mod visibility;

use hex_project::{BeatTime, Command, Created, Editor, Project, TrackId, TrackSelectionIds};
use std::collections::BTreeSet;

#[test]
fn matching_tracks_keep_nested_ancestors_and_revealed_track_context() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let add = |editor: &mut Editor, name: &str| {
        let Created::Track(id) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        id
    };
    let inside = add(&mut editor, "inside");
    let outside = add(&mut editor, "outside");
    for (track, start, length) in [(inside, 2, 1), (outside, 0, 2)] {
        editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::from_quarters(start).unwrap(),
                length: BeatTime::from_quarters(length).unwrap(),
            }))
            .unwrap();
    }
    let group = |editor: &mut Editor, track: TrackId| {
        let Created::Track(id) = editor
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[track]).unwrap(),
                name: "group".into(),
            }))
            .unwrap()
        else {
            panic!("group")
        };
        id
    };
    let inner = group(&mut editor, inside);
    let outer = group(&mut editor, inner);
    let unrelated = group(&mut editor, outside);
    let Created::ArrangementSection(section) = editor
        .execute(Command::from(
            hex_project::SectionCommand::AddArrangementSection {
                name: "selected".into(),
                color: hex_project::ElementColor::Cyan,
                start: BeatTime::from_quarters(2).unwrap(),
                end: BeatTime::from_quarters(3).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("section")
    };
    let project = editor.project();
    let mut indent = track_hierarchy_indent::HierarchyIndent::default();
    indent.reconcile(1, 1, project);
    assert_eq!(indent.console_band_height(), 4.0);
    assert_eq!(indent.pixels(outer), 0.0);
    assert_eq!(indent.pixels(inner), track_hierarchy_indent::RAIL_WIDTH);
    assert_eq!(
        indent.pixels(inside),
        2.0 * track_hierarchy_indent::RAIL_WIDTH
    );
    assert_eq!(indent.pixels(unrelated), 0.0);
    assert_eq!(indent.pixels(outside), track_hierarchy_indent::RAIL_WIDTH);
    let source =
        subtree::SourceRows::capture(project, &TrackSelectionIds::new(&[outer, inner]).unwrap())
            .unwrap();
    let index = |id| {
        project
            .tracks()
            .iter()
            .position(|track| track.id() == id)
            .unwrap()
    };
    assert!(!source.permits(index(inner), Some(outer)));
    assert!(!source.permits_group(inner));
    assert!(!source.permits(index(inside), Some(inner)));
    assert!(!source.group_ends_by(inner, index(inside)));
    assert!(source.group_ends_by(inner, index(unrelated)));
    assert!(source.group_ends_by(outer, index(unrelated)));
    assert!(
        !source.permits(index(unrelated), None),
        "the boundary after the complete subtree is a no-op"
    );
    assert!(
        source.permits(project.tracks().len(), None),
        "the group can move after an unrelated subtree"
    );
    let nested =
        subtree::SourceRows::capture(project, &TrackSelectionIds::new(&[inner]).unwrap()).unwrap();
    assert!(nested.permits_group(unrelated));
    assert!(!nested.permits_group(outer));
    assert!(
        nested.permits(index(unrelated), None),
        "unchanged order can still reparent a subtree"
    );
    assert!(
        !nested.permits(index(unrelated), Some(outer)),
        "same-parent trailing boundary is a no-op"
    );
    let mut moved = Editor::new(project.clone(), 8).unwrap();
    moved
        .execute(Command::from(hex_project::TrackCommand::MoveTracksBefore {
            tracks: TrackSelectionIds::new(&[inner]).unwrap(),
            before: Some(unrelated),
        }))
        .unwrap();
    assert_eq!(moved.project().track(inner).unwrap().parent_group(), None);
    assert_eq!(
        moved.project().track(inside).unwrap().parent_group(),
        Some(inner)
    );
    assert!(moved.undo());
    assert_eq!(moved.project(), project);

    let sparse = subtree::SourceRows::capture(
        project,
        &TrackSelectionIds::new(&[inside, outside]).unwrap(),
    )
    .unwrap();
    assert!(
        sparse.permits(index(unrelated), None),
        "a gap between selected subtrees remains a real move"
    );
    let ranges = [(48_000, 72_000)];
    let empty = BTreeSet::new();
    let visible = visibility::visible_tracks(project, &ranges, &[], &empty, None);
    assert_eq!(visible, BTreeSet::from([outer, inner, inside]));
    let ordered: Vec<_> = project
        .tracks()
        .iter()
        .filter(|track| visible.contains(&track.id()))
        .map(|track| track.id())
        .collect();
    assert_eq!(ordered, [outer, inner, inside]);
    assert_eq!(
        visibility::visible_tracks(project, &ranges, &[], &BTreeSet::from([outside]), None),
        BTreeSet::from([outer, inner, inside, unrelated, outside])
    );
    assert_eq!(
        visibility::visible_tracks(project, &ranges, &[outside], &empty, None),
        BTreeSet::from([outer, inner, inside, unrelated, outside])
    );
    assert!(
        visibility::visible_tracks(project, &[], &[], &empty, None).is_empty(),
        "empty ranges use the caller's unfiltered path"
    );
    let mut projection = visibility::Projection::default();
    projection.rebuild(1, 1, project, &[], &[]);
    let frame_revision = projection.fold_revision();
    projection.toggle_fold(inner);
    assert_ne!(
        projection.fold_revision(),
        frame_revision,
        "fold invalidates captured geometry"
    );
    assert!(projection.rebuild(1, 1, project, &[], &[]));
    assert_eq!(
        projection.tracks,
        BTreeSet::from([outer, inner, unrelated, outside])
    );
    assert!(!projection.tracks.contains(&inside));
    projection.toggle_fold(outer);
    projection.rebuild(1, 1, project, &[], &[]);
    assert_eq!(
        projection.tracks,
        BTreeSet::from([outer, unrelated, outside])
    );
    projection.toggle_fold(outer);
    projection.rebuild(1, 1, project, &[], &[]);
    assert!(projection.folded(inner));
    assert!(
        !projection.tracks.contains(&inside),
        "inner fold survives outer expansion"
    );
    projection.toggle_fold(inner);
    projection.rebuild(1, 1, project, &[], &[]);
    assert!(!projection.filtering());
    assert_eq!(projection.indices.len(), project.tracks().len());
    projection.enabled = true;
    projection.toggle_fold(outer);
    projection.rebuild(1, 1, project, &[section], &[]);
    assert_eq!(projection.tracks, BTreeSet::from([outer]));
    let console_tracks: Vec<_> = projection
        .console_indices
        .iter()
        .map(|index| project.tracks()[*index].id())
        .collect();
    assert_eq!(
        console_tracks,
        [outer, unrelated, outside],
        "section focus does not filter Console columns"
    );
    projection.toggle_fold(outer);
    projection.rebuild(1, 1, project, &[section], &[]);
    assert_eq!(projection.tracks, BTreeSet::from([outer, inner, inside]));
    projection.toggle_fold(inner);
    editor
        .execute(Command::from(hex_project::TrackCommand::UngroupTrack(
            inner,
        )))
        .unwrap();
    projection.rebuild(1, 2, editor.project(), &[section], &[]);
    assert!(!projection.folded(inner));
    assert!(projection.tracks.contains(&inside));
    projection.toggle_fold(outer);
    projection.rebuild(1, 2, editor.project(), &[section], &[]);
    assert!(projection.folded(outer));
    projection.rebuild(2, 2, editor.project(), &[section], &[]);
    assert!(!projection.folded(outer));
    assert!(!projection.enabled);

    indent.reconcile(1, 2, editor.project());
    assert_eq!(
        indent.console_band_height(),
        track_hierarchy_indent::RAIL_WIDTH
    );
    assert_eq!(indent.pixels(inside), track_hierarchy_indent::RAIL_WIDTH);
    assert_eq!(indent.pixels(outside), track_hierarchy_indent::RAIL_WIDTH);
    editor
        .execute(Command::from(hex_project::TrackCommand::UngroupTrack(
            outer,
        )))
        .unwrap();
    // A replacement document invalidates even if revisions happen to match.
    indent.reconcile(2, 2, editor.project());
    assert_eq!(indent.pixels(inside), 0.0);
}

#[path = "../src/editor/arrangement_focus/fixture.rs"]
mod fixture;
use fixture::model;
use visibility::Projection as State;

#[test]
fn projection_uses_cached_section_union_and_half_open_boundaries() {
    let f = model();
    #[cfg(feature = "ui-test-support")]
    let _ = f.asset;
    let mut state = State::default();
    assert!(state.rebuild(1, 1, f.model.project(), &f.sections[..1], &[]));
    assert!(!state.generation_changed(1));
    assert!(state.generation_changed(2));
    state.enabled = true;
    assert!(state.rebuild(1, 1, f.model.project(), &f.sections[..1], &[]));
    assert_eq!(state.indices, [1, 3]);
    assert_eq!(
        state.clips,
        BTreeSet::from([f.clips[0], f.clips[2], f.clips[4], f.clips[5]])
    );
    assert!(
        !state.rebuild(1, 1, f.model.project(), &f.sections[..1], &[]),
        "unchanged paints must not scan the project again"
    );
    assert!(!state.rebuild(1, 1, f.model.project(), &f.sections[..1], &[]));
    assert!(state.rebuild(
        1,
        1,
        f.model.project(),
        &[f.sections[0], f.sections[2]],
        &[]
    ));
    assert_eq!(state.indices, [1, 3]);
    assert_eq!(
        state.clips,
        BTreeSet::from([f.clips[0], f.clips[2], f.clips[4], f.clips[5]])
    );
    assert!(!state.clips.contains(&f.clips[3]), "gap is excluded");
    assert!(state.rebuild(1, 1, f.model.project(), &f.sections[1..2], &[]));
    assert!(
        state.indices.is_empty(),
        "audio ending at the section start is excluded"
    );
    assert!(state.rebuild(1, 1, f.model.project(), &[], &[]));
    assert!(state.enabled, "no selection leaves the mode armed");
    assert_eq!(state.indices, [0, 1, 2, 3, 4]);
    assert!(state.rebuild(2, 1, f.model.project(), &f.sections[..1], &[]));
    assert!(
        !state.enabled,
        "replacement document must start in the normal view"
    );
    assert_eq!(state.indices, [0, 1, 2, 3, 4]);
}
#[test]
fn sticky_retention_accumulates_new_tracks_self_cleans_sweeps_and_resets_on_scope_change() {
    let mut f = model();
    let mut state = State::default();
    state.enabled = true;
    state.rebuild(1, 1, f.model.project(), &f.sections[..1], &[]);
    assert_eq!(state.sweepable_count(), 0);

    // Creating multiple empty tracks accumulates them in retention without hiding earlier ones.
    let Created::Track(first) = f
        .model
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "first new".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    state.reveal_created_track(first);
    state.rebuild(1, 2, f.model.project(), &f.sections[..1], &[]);
    assert!(state.tracks.contains(&first));
    assert_eq!(state.sweepable_count(), 1);
    assert!(!state.rebuild(1, 2, f.model.project(), &f.sections[..1], &[]));

    let Created::Track(second) = f
        .model
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "second new".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    // Multi-track birth helper retains every created track at once.
    state.reveal_created_tracks(&[first, second]);
    state.rebuild(1, 3, f.model.project(), &f.sections[..1], &[]);
    assert!(state.tracks.contains(&first));
    assert!(state.tracks.contains(&second));
    assert_eq!(state.sweepable_count(), 2);

    // Adding an intersecting clip to `first` self-cleans it from retention.
    f.model
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: first,
            start: BeatTime::from_quarters(2).unwrap(),
            length: BeatTime::ONE,
        }))
        .unwrap();
    state.rebuild(1, 4, f.model.project(), &f.sections[..1], &[]);
    assert!(state.tracks.contains(&first));
    assert!(!state.retained_tracks().contains(&first));
    assert!(state.retained_tracks().contains(&second));
    assert_eq!(state.sweepable_count(), 1);

    // Sweeping hides only the remaining unmatched track while keeping focus active.
    assert_eq!(state.sweep(), 1);
    assert!(state.rebuild(1, 4, f.model.project(), &f.sections[..1], &[]));
    assert!(state.tracks.contains(&first));
    assert!(!state.tracks.contains(&second));
    assert_eq!(state.sweepable_count(), 0);

    // Undoing and redoing a track creation does not revive stale retention.
    let Created::Track(third) = f
        .model
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "third new".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    state.reveal_created_track(third);
    state.rebuild(1, 5, f.model.project(), &f.sections[..1], &[]);
    assert!(state.tracks.contains(&third));
    assert!(f.model.undo());
    state.rebuild(1, 6, f.model.project(), &f.sections[..1], &[]);
    assert!(f.model.redo());
    state.rebuild(1, 7, f.model.project(), &f.sections[..1], &[]);
    assert!(
        !state.tracks.contains(&third),
        "redo does not revive stale visibility"
    );

    // Section selection change retires retention.
    state.reveal_created_track(third);
    state.rebuild(1, 7, f.model.project(), &f.sections[..1], &[]);
    assert!(state.tracks.contains(&third));
    state.rebuild(1, 7, f.model.project(), &f.sections[1..2], &[]);
    assert!(!state.tracks.contains(&third));
    state.rebuild(1, 7, f.model.project(), &f.sections[..1], &[]);
    assert!(!state.tracks.contains(&third));

    // Editing focused section bounds retires retention.
    state.reveal_created_track(third);
    state.rebuild(1, 7, f.model.project(), &f.sections[..1], &[]);
    assert!(state.tracks.contains(&third));
    f.model
        .execute(Command::from(
            hex_project::SectionCommand::SetArrangementSectionRange {
                section: f.sections[0],
                start: BeatTime::ZERO,
                end: BeatTime::ONE,
            },
        ))
        .unwrap();
    state.rebuild(1, 8, f.model.project(), &f.sections[..1], &[]);
    assert!(
        !state.tracks.contains(&third),
        "editing the focused range retires retained tracks"
    );

    // Toggling focus off/on retires retention unless seeded by peek-and-grab.
    state.reveal_created_track(third);
    state.rebuild(1, 8, f.model.project(), &f.sections[..1], &[]);
    assert!(state.tracks.contains(&third));
    state.enabled = false;
    state.rebuild(1, 8, f.model.project(), &f.sections[..1], &[]);
    state.enabled = true;
    state.rebuild(1, 8, f.model.project(), &f.sections[..1], &[]);
    assert!(!state.tracks.contains(&third));

    // Seeding retained tracks right as focus turns on keeps them visible until swept.
    state.enabled = false;
    state.rebuild(1, 8, f.model.project(), &f.sections[..1], &[]);
    state.enabled = true;
    state.seed_retained_tracks(&[third]);
    state.rebuild(1, 8, f.model.project(), &f.sections[..1], &[]);
    assert!(state.tracks.contains(&third));
    assert_eq!(state.sweepable_count(), 1);
    assert_eq!(state.sweep(), 1);
    state.rebuild(1, 8, f.model.project(), &f.sections[..1], &[]);
    assert!(!state.tracks.contains(&third));

    // Document replacement retires retention.
    state.reveal_created_track(third);
    state.rebuild(2, 8, f.model.project(), &f.sections[..1], &[]);
    state.enabled = true;
    state.rebuild(2, 8, f.model.project(), &f.sections[..1], &[]);
    assert!(
        !state.tracks.contains(&third),
        "document identities cannot retain an exception"
    );
}

#[test]
fn armed_tracks_match_strictly_then_stay_sticky_on_disarm_until_swept() {
    let f = model();
    #[cfg(feature = "ui-test-support")]
    let _ = f.asset;
    let mut state = State::default();
    state.enabled = true;
    // Track 0 has no clip in section 0, so arming it includes it cleanly (sweepable == 0).
    state.rebuild(1, 1, f.model.project(), &f.sections[..1], &[f.tracks[0]]);
    assert_eq!(state.armed_tracks(), &[f.tracks[0]]);
    assert!(state.tracks.contains(&f.tracks[0]));
    assert_eq!(state.sweepable_count(), 0);
    assert!(state.retained_tracks().is_empty());

    // Disarming without adding content moves Track 0 into sticky retention instead of hiding it.
    assert!(state.rebuild(1, 1, f.model.project(), &f.sections[..1], &[]));
    assert!(state.tracks.contains(&f.tracks[0]));
    assert!(state.retained_tracks().contains(&f.tracks[0]));
    assert_eq!(state.sweepable_count(), 1);

    // Re-arming self-cleans it back to a strict match.
    assert!(state.rebuild(1, 1, f.model.project(), &f.sections[..1], &[f.tracks[0]]));
    assert!(state.tracks.contains(&f.tracks[0]));
    assert!(state.retained_tracks().is_empty());
    assert_eq!(state.sweepable_count(), 0);

    // Disarming then sweeping hides Track 0 cleanly.
    state.rebuild(1, 1, f.model.project(), &f.sections[..1], &[]);
    assert_eq!(state.sweep(), 1);
    state.rebuild(1, 1, f.model.project(), &f.sections[..1], &[]);
    assert!(!state.tracks.contains(&f.tracks[0]));
    assert_eq!(state.sweepable_count(), 0);
}

#[test]
fn folded_retained_child_under_strictly_visible_group_does_not_inflate_sweepable_count() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let add = |editor: &mut Editor, name: &str| {
        let Created::Track(id) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        id
    };
    let active_child = add(&mut editor, "active");
    let empty_child = add(&mut editor, "empty");
    editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: active_child,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        }))
        .unwrap();
    let Created::Track(group) = editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[active_child, empty_child]).unwrap(),
            name: "grp".into(),
        }))
        .unwrap()
    else {
        panic!("group");
    };
    let Created::ArrangementSection(section) = editor
        .execute(Command::from(
            hex_project::SectionCommand::AddArrangementSection {
                name: "s".into(),
                color: hex_project::ElementColor::Cyan,
                start: BeatTime::ZERO,
                end: BeatTime::ONE,
            },
        ))
        .unwrap()
    else {
        panic!("section");
    };
    let project = editor.project();
    let mut state = State::default();
    state.enabled = true;
    state.rebuild(1, 1, project, &[section], &[]);
    state.reveal_created_track(empty_child);
    state.rebuild(1, 1, project, &[section], &[]);
    assert_eq!(state.sweepable_count(), 1);

    // Folding `group` hides `empty_child` while `group` itself remains strictly visible via `active_child`.
    state.toggle_fold(group);
    state.rebuild(1, 1, project, &[section], &[]);
    assert_eq!(
        state.sweepable_count(),
        0,
        "hidden retained child inside a strictly visible folded group must not trigger an invisible sweep"
    );

    // Unfolding exposes `empty_child` again, restoring the dirty sweep count.
    state.toggle_fold(group);
    state.rebuild(1, 1, project, &[section], &[]);
    assert_eq!(state.sweepable_count(), 1);
}

#[test]
fn section_projection_follows_canonical_tempo_range_and_removal() {
    let mut f = model();
    let mut state = State::default();
    state.enabled = true;
    state.rebuild(1, 1, f.model.project(), &f.sections[..1], &[]);
    f.model
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::ZERO,
            tempo: hex_project::Tempo::new(60_000_000).unwrap(),
        }))
        .unwrap();
    state.rebuild(1, 2, f.model.project(), &f.sections[..1], &[]);
    assert_eq!(state.ranges.as_ref(), &[(96_000, 144_000)]);
    assert_eq!(state.indices, [3]);
    f.model
        .execute(Command::from(
            hex_project::SectionCommand::SetArrangementSectionRange {
                section: f.sections[0],
                start: BeatTime::ZERO,
                end: BeatTime::ONE,
            },
        ))
        .unwrap();
    state.rebuild(1, 3, f.model.project(), &f.sections[..1], &[]);
    assert_eq!(state.indices, [1, 2]);
    f.model
        .execute(Command::from(
            hex_project::SectionCommand::RemoveArrangementSection(f.sections[0]),
        ))
        .unwrap();
    state.rebuild(1, 4, f.model.project(), &f.sections[..1], &[]);
    assert!(state.enabled);
    assert_eq!(state.indices, [0, 1, 2, 3, 4]);
}

#[test]
fn tag_and_section_filters_intersect_only_in_arrangement_and_never_change_project() {
    let mut f = model();
    let tag = hex_project::TrackTag::new("drums").unwrap();
    for track in &f.tracks[..2] {
        f.model
            .execute(Command::from(hex_project::TrackCommand::SetTrackTags {
                track: *track,
                tags: vec![tag.clone()],
            }))
            .unwrap();
    }
    let before = f.model.project().snapshot();
    let mut projection = State::default();
    projection.enabled = true;
    projection.set_tag_filter(Some(tag));
    projection.rebuild(1, 1, f.model.project(), &f.sections[..1], &[]);
    assert_eq!(projection.indices, [1]);
    assert_eq!(projection.console_indices, [0, 1]);
    assert_eq!(f.model.project().snapshot(), before);
    f.model
        .execute(Command::from(hex_project::TrackCommand::SetTrackTags {
            track: f.tracks[1],
            tags: Vec::new(),
        }))
        .unwrap();
    projection.rebuild(1, 2, f.model.project(), &f.sections[..1], &[]);
    assert!(projection.indices.is_empty());
    assert_eq!(projection.console_indices, [0]);
}

#[test]
fn bounce_time_range_filtering_excludes_hidden_tracks_across_section_tag_and_group_states() {
    use hex_project::{BounceTarget, TimeRange, TrackSelectionIds};

    // Fixture tracks in section 0 ([24_000, 48_000)): tracks[1] and tracks[3] match;
    // tracks[0], tracks[2], tracks[4] are hidden when section 0 is focused.
    let mut f = model();
    let Created::Track(bus) = f
        .model
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[f.tracks[1], f.tracks[2]]).unwrap(),
            name: "bus".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    let project = f.model.project();
    let all_tracks: Vec<_> = project
        .tracks()
        .iter()
        .map(hex_project::Track::id)
        .collect();
    let full_range = TimeRange::new(all_tracks.clone(), 12_000, 72_000).unwrap();

    // 1. Unfiltered: merged bounce keeps all tracks with expand_groups = true.
    let mut projection = State::default();
    projection.rebuild(1, 1, project, &[], &[]);
    match projection
        .filter_bounce_time_range(project, full_range.clone(), true)
        .unwrap()
    {
        BounceTarget::MergedRange {
            range,
            expand_groups,
        } => {
            assert_eq!(range.tracks(), all_tracks);
            assert!(expand_groups);
        }
        other => panic!("expected MergedRange, got {other:?}"),
    }

    // 2. Section filter ON: visible rows are [bus, tracks[1], tracks[3]];
    // hidden tracks[0], hidden group sibling tracks[2], and hidden tracks[4] are excluded.
    projection.enabled = true;
    projection.rebuild(1, 1, project, &[f.sections[0]], &[]);
    match projection
        .filter_bounce_time_range(project, full_range.clone(), true)
        .unwrap()
    {
        BounceTarget::MergedRange {
            range,
            expand_groups,
        } => {
            assert_eq!(range.tracks(), &[bus, f.tracks[1], f.tracks[3]]);
            assert!(!expand_groups);
        }
        other => panic!("expected MergedRange, got {other:?}"),
    }
    match projection
        .filter_bounce_time_range(project, full_range.clone(), false)
        .unwrap()
    {
        BounceTarget::Range(range) => {
            assert_eq!(range.tracks(), &[bus, f.tracks[1], f.tracks[3]]);
        }
        other => panic!("expected Range, got {other:?}"),
    }

    // 3. Section filter ON + folded group: visible rows are [bus, tracks[3]].
    // Merged bounce expands folded `bus` to ONLY filter-matching child `tracks[1]`,
    // never hidden sibling `tracks[2]`.
    projection.toggle_fold(bus);
    projection.rebuild(1, 1, project, &[f.sections[0]], &[]);
    match projection
        .filter_bounce_time_range(project, full_range.clone(), true)
        .unwrap()
    {
        BounceTarget::MergedRange {
            range,
            expand_groups,
        } => {
            assert_eq!(range.tracks(), &[bus, f.tracks[1], f.tracks[3]]);
            assert!(!expand_groups);
        }
        other => panic!("expected MergedRange, got {other:?}"),
    }

    // 4. Folded group WITHOUT section/tag filter: expands folded `bus` to all children.
    projection.enabled = false;
    projection.rebuild(1, 1, project, &[f.sections[0]], &[]);
    match projection
        .filter_bounce_time_range(project, full_range.clone(), true)
        .unwrap()
    {
        BounceTarget::MergedRange {
            range,
            expand_groups,
        } => {
            assert_eq!(range.tracks(), all_tracks);
            assert!(!expand_groups);
        }
        other => panic!("expected MergedRange, got {other:?}"),
    }

    // 5. All tracks hidden in focused empty section (section 1: [4, 5) beats): refuses cleanly.
    projection.toggle_fold(bus);
    projection.enabled = true;
    projection.rebuild(1, 1, project, &[f.sections[1]], &[]);
    assert_eq!(
        projection
            .filter_bounce_time_range(project, full_range.clone(), true)
            .err(),
        Some("no visible tracks in bounce time selection")
    );

    // 6. Tag filter excludes untagged tracks even when section focus is off.
    let tag = hex_project::TrackTag::new("keep").unwrap();
    f.model
        .execute(Command::from(hex_project::TrackCommand::SetTrackTags {
            track: f.tracks[0],
            tags: vec![tag.clone()],
        }))
        .unwrap();
    f.model
        .execute(Command::from(hex_project::TrackCommand::SetTrackTags {
            track: f.tracks[3],
            tags: vec![tag.clone()],
        }))
        .unwrap();
    let project = f.model.project();
    projection.enabled = false;
    projection.set_tag_filter(Some(tag));
    projection.rebuild(1, 2, project, &[], &[]);
    match projection
        .filter_bounce_time_range(project, full_range, true)
        .unwrap()
    {
        BounceTarget::MergedRange {
            range,
            expand_groups,
        } => {
            assert_eq!(range.tracks(), &[f.tracks[0], f.tracks[3]]);
            assert!(!expand_groups);
        }
        other => panic!("expected MergedRange, got {other:?}"),
    }
}

#[test]
fn gap_queries_preserve_group_closure_and_ignore_ordinary_fold_or_tag_filtering() {
    let mut f = model();
    let mut child = f.tracks[3];
    let mut groups = Vec::new();
    for _ in 0..2 {
        let Created::Track(group) = f
            .model
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[child]).unwrap(),
                name: "group".into(),
            }))
            .unwrap()
        else {
            panic!("group")
        };
        groups.push(group);
        child = group;
    }
    let project = f.model.project();
    let index = |id| {
        project
            .tracks()
            .iter()
            .position(|track| track.id() == id)
            .unwrap()
    };
    let mut state = State::default();
    state.enabled = true;
    state.rebuild(1, 1, project, &[f.sections[0]], &[]);
    let p = &mut state;
    assert_eq!(
        p.indices
            .iter()
            .map(|index| project.tracks()[*index].id())
            .collect::<Vec<_>>(),
        [f.tracks[1], groups[1], groups[0], f.tracks[3]]
    );
    assert!(p.hidden_before(index(f.tracks[1])));
    assert!(p.hidden_before(index(groups[1])));
    assert!(!p.hidden_before(index(groups[0])));
    assert!(!p.hidden_before(index(f.tracks[3])));
    assert!(p.hidden_after(index(f.tracks[3])));
    p.toggle_fold(groups[1]);
    p.rebuild(1, 1, project, &[f.sections[0]], &[]);
    assert_eq!(
        p.indices
            .iter()
            .map(|index| project.tracks()[*index].id())
            .collect::<Vec<_>>(),
        [f.tracks[1], groups[1]]
    );
    assert!(p.hidden_after(index(groups[1])));
    assert!(
        !p.hidden_before(index(groups[0])),
        "a hidden child has no rendered edge"
    );
    p.enabled = false;
    p.rebuild(1, 1, project, &[f.sections[0]], &[]);
    for i in 0..project.tracks().len() {
        assert!(!p.hidden_before(i) && !p.hidden_after(i));
    }
    p.set_tag_filter(Some(hex_project::TrackTag::new("no matches").unwrap()));
    p.rebuild(1, 1, project, &[], &[]);
    assert!(p.indices.is_empty());
    assert!(
        !p.all_tracks_hidden(),
        "tag-only hiding has no section-focus cue"
    );
    p.enabled = true;
    p.rebuild(1, 1, project, &[], &[]);
    assert!(
        !p.all_tracks_hidden(),
        "armed focus without a section has no cue"
    );
}

#[test]
fn gap_queries_deduplicate_adjacent_rows_and_handle_all_hidden_or_all_visible() {
    let mut f = model();
    f.model
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: f.tracks[2],
            start: hex_project::BeatTime::from_quarters(2).unwrap(),
            length: hex_project::BeatTime::ONE,
        }))
        .unwrap();
    let mut state = State::default();
    state.enabled = true;
    state.rebuild(1, 1, f.model.project(), &[f.sections[0]], &[]);
    assert_eq!(state.indices, [1, 2, 3]);
    assert!(state.hidden_before(1));
    assert!(!state.hidden_before(2) && !state.hidden_before(3));
    assert!(!state.hidden_after(1) && !state.hidden_after(2));
    assert!(state.hidden_after(3));
    for track in [f.tracks[0], f.tracks[4]] {
        f.model
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: hex_project::BeatTime::from_quarters(2).unwrap(),
                length: hex_project::BeatTime::ONE,
            }))
            .unwrap();
    }
    state.rebuild(1, 2, f.model.project(), &[f.sections[0]], &[]);
    assert_eq!(state.indices, [0, 1, 2, 3, 4]);
    for i in 0..5 {
        assert!(!state.hidden_before(i) && !state.hidden_after(i));
    }
    assert!(!state.all_tracks_hidden());
    state.rebuild(1, 2, f.model.project(), &[f.sections[1]], &[]);
    assert!(state.indices.is_empty());
    assert!(state.all_tracks_hidden());
    assert!(!state.hidden_before(usize::MAX) && !state.hidden_after(usize::MAX));
}

#[test]
fn gap_queries_exclude_folded_and_tag_filtered_gaps_with_zero_false_positives() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let add = |editor: &mut Editor, name: &str| {
        let Created::Track(id) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        id
    };
    let tracks: Vec<_> = (0..6).map(|i| add(&mut editor, &format!("t{i}"))).collect();
    let Created::Track(interior_group) = editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[tracks[1]]).unwrap(),
            name: "interior".into(),
        }))
        .unwrap()
    else {
        panic!("interior group")
    };
    let Created::Track(trailing_group) = editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[tracks[4], tracks[5]]).unwrap(),
            name: "trailing".into(),
        }))
        .unwrap()
    else {
        panic!("trailing group")
    };
    let Created::ArrangementSection(section) = editor
        .execute(Command::from(
            hex_project::SectionCommand::AddArrangementSection {
                name: "s0".into(),
                color: hex_project::ElementColor::Cyan,
                start: BeatTime::from_quarters(1).unwrap(),
                end: BeatTime::from_quarters(2).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("section")
    };
    // Put clips inside the section on all tracks that will remain visible under folding.
    for track in [tracks[0], tracks[2], tracks[3]] {
        editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::from_quarters(1).unwrap(),
                length: BeatTime::ONE,
            }))
            .unwrap();
    }
    let tag = hex_project::TrackTag::new("keep").unwrap();
    for track in [tracks[2], tracks[3], trailing_group, tracks[4]] {
        editor
            .execute(Command::from(hex_project::TrackCommand::SetTrackTags {
                track,
                tags: vec![tag.clone()],
            }))
            .unwrap();
    }
    let project = editor.project();
    let index = |id| {
        project
            .tracks()
            .iter()
            .position(|track| track.id() == id)
            .unwrap()
    };

    // 1. Folded groups only (interior + trailing): section focus hides zero tracks in console_indices.
    // Give the folded children clips in the focused section so folding alone hides them.
    let mut editor2 = Editor::new(project.clone(), 16).unwrap();
    for track in [tracks[1], tracks[4]] {
        editor2
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::from_quarters(1).unwrap(),
                length: BeatTime::ONE,
            }))
            .unwrap();
    }
    let project2 = editor2.project();
    let idx2 = |id| {
        project2
            .tracks()
            .iter()
            .position(|track| track.id() == id)
            .unwrap()
    };
    let mut state = State::default();
    state.enabled = true;
    state.toggle_fold(interior_group);
    state.toggle_fold(trailing_group);
    state.rebuild(1, 1, project2, &[section], &[]);
    // All non-folded tracks intersect the section, so indices == console_indices despite non-contiguous gaps!
    assert_eq!(state.console_indices, state.indices);
    assert_eq!(
        state.indices,
        vec![
            idx2(tracks[0]),
            idx2(interior_group),
            idx2(tracks[2]),
            idx2(tracks[3]),
            idx2(trailing_group),
        ]
    );
    for &i in &state.indices {
        assert!(!state.hidden_before(i));
        assert!(!state.hidden_after(i));
    }
    assert!(!state.all_tracks_hidden());

    // 2. Tag filtering only (unfold groups, filter to `keep`): leading/interior/trailing tracks
    // excluded by tag must not trigger hidden_before / hidden_after.
    state.toggle_fold(interior_group);
    state.toggle_fold(trailing_group);
    state.set_tag_filter(Some(tag.clone()));
    state.rebuild(1, 1, project2, &[section], &[]);
    assert_eq!(state.console_indices, state.indices);
    assert_eq!(
        state.indices,
        vec![
            idx2(tracks[2]),
            idx2(tracks[3]),
            idx2(trailing_group),
            idx2(tracks[4]),
        ]
    );
    for &i in &state.indices {
        assert!(!state.hidden_before(i));
        assert!(!state.hidden_after(i));
    }
    assert!(!state.all_tracks_hidden());

    // Tag filter with 0 matches while section focus is active must NOT trigger all_tracks_hidden.
    state.set_tag_filter(Some(hex_project::TrackTag::new("empty").unwrap()));
    state.rebuild(1, 1, project2, &[section], &[]);
    assert!(state.console_indices.is_empty());
    assert!(state.indices.is_empty());
    assert!(!state.all_tracks_hidden());

    // 3. Mixed fold + tag + section focus: only gaps within console_indices trigger cues.
    // On `project` (where tracks[4] has NO clip in `section`, so trailing_group also has NO clip):
    // unfold trailing_group, fold interior_group, tag filter `keep` + clip on tracks[2..=3]:
    // console_indices = [tracks[2], tracks[3], trailing_group, tracks[4]]
    // indices         = [tracks[2], tracks[3]] (trailing_group + tracks[4] hidden by section focus)
    state = State::default();
    state.enabled = true;
    state.toggle_fold(interior_group);
    state.set_tag_filter(Some(tag));
    state.rebuild(2, 1, project, &[section], &[]);
    assert_eq!(
        state.console_indices,
        vec![
            index(tracks[2]),
            index(tracks[3]),
            index(trailing_group),
            index(tracks[4]),
        ]
    );
    assert_eq!(state.indices, vec![index(tracks[2]), index(tracks[3])]);
    assert!(
        !state.hidden_before(index(tracks[2])),
        "tracks[0..=1] excluded by tag, not section focus"
    );
    assert!(!state.hidden_before(index(tracks[3])));
    assert!(!state.hidden_after(index(tracks[2])));
    assert!(
        state.hidden_after(index(tracks[3])),
        "trailing_group & tracks[4] hidden by section focus"
    );
    assert!(!state.all_tracks_hidden());

    // 4. Disabling or clearing section focus clears all gap queries while keeping fold/tag intact.
    state.enabled = false;
    state.rebuild(2, 1, project, &[section], &[]);
    for &i in &state.indices {
        assert!(!state.hidden_before(i) && !state.hidden_after(i));
    }
    assert!(!state.all_tracks_hidden());

    state.enabled = true;
    state.rebuild(2, 1, project, &[], &[]);
    for &i in &state.indices {
        assert!(!state.hidden_before(i) && !state.hidden_after(i));
    }
    assert!(!state.all_tracks_hidden());
}

#[cfg(test)]
mod source_tag_projection_tests {
    use super::visibility::*;
    use hex_project::{Command, Created, Editor, Project, TrackTag};
    #[test]
    fn tag_filter_is_view_only_cached_clearable_and_generation_bound() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let mut tracks = Vec::new();
        for name in ["kick", "hat", "bass"] {
            let Created::Track(track) = editor
                .execute(Command::from(hex_project::TrackCommand::AddTrack {
                    name: name.into(),
                }))
                .unwrap()
            else {
                panic!("track")
            };
            tracks.push(track);
        }
        let drums = TrackTag::new("drums").unwrap();
        for track in &tracks[..2] {
            editor
                .execute(Command::from(hex_project::TrackCommand::SetTrackTags {
                    track: *track,
                    tags: vec![drums.clone()],
                }))
                .unwrap();
        }
        let canonical = editor.project().clone();
        let mut projection = Projection::default();
        projection.rebuild(1, 1, &canonical, &[], &[]);
        projection.set_tag_filter(Some(drums));
        assert!(projection.rebuild(1, 1, &canonical, &[], &[]));
        assert_eq!(projection.indices, vec![0, 1]);
        assert_eq!(projection.console_indices, vec![0, 1]);
        let ptr = projection.indices.as_ptr();
        for _ in 0..1000 {
            assert!(!projection.rebuild(1, 1, &canonical, &[], &[]));
        }
        assert_eq!(projection.indices.as_ptr(), ptr);
        projection.set_tag_filter(Some(TrackTag::new("no match").unwrap()));
        projection.rebuild(1, 1, &canonical, &[], &[]);
        assert!(projection.indices.is_empty());
        assert!(projection.console_indices.is_empty());
        projection.set_tag_filter(None);
        projection.rebuild(1, 1, &canonical, &[], &[]);
        assert_eq!(projection.indices, vec![0, 1, 2]);
        projection.set_tag_filter(Some(TrackTag::new("drums").unwrap()));
        projection.rebuild(2, 1, &canonical, &[], &[]);
        assert!(projection.tag_filter().is_none());
        assert_eq!(projection.indices, vec![0, 1, 2]);
        assert_eq!(editor.project(), &canonical);
    }
    #[test]
    fn hundred_track_filter_and_cached_repaint_cost_remain_separate() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let tag = TrackTag::new("drums").unwrap();
        for index in 0..100 {
            let Created::Track(track) = editor
                .execute(Command::from(hex_project::TrackCommand::AddTrack {
                    name: format!("track {index}"),
                }))
                .unwrap()
            else {
                panic!("track")
            };
            if index % 2 == 0 {
                editor
                    .execute(Command::from(hex_project::TrackCommand::SetTrackTags {
                        track,
                        tags: vec![tag.clone()],
                    }))
                    .unwrap();
            }
        }
        let project = editor.project();
        let mut projection = Projection::default();
        projection.rebuild(1, 1, project, &[], &[]);
        let before = std::time::Instant::now();
        for _ in 0..10000 {
            assert!(!std::hint::black_box(&mut projection).rebuild(1, 1, project, &[], &[]));
        }
        let unfiltered = before.elapsed();
        projection.set_tag_filter(Some(tag));
        let before = std::time::Instant::now();
        projection.rebuild(1, 1, project, &[], &[]);
        let rebuild = before.elapsed();
        assert_eq!(projection.indices.len(), 50);
        let before = std::time::Instant::now();
        for _ in 0..10000 {
            assert!(!std::hint::black_box(&mut projection).rebuild(1, 1, project, &[], &[]));
        }
        eprintln!(
            "tag filter100tracks unoptimized: rebuild {rebuild:?}; cached10000 unfiltered {unfiltered:?}, filtered {:?}",
            before.elapsed()
        );
    }
}

#[cfg(test)]
mod source_hierarchy_indent_tests {
    use super::track_hierarchy_indent::*;
    use hex_project::{Command, Created, Editor, ElementColor, Project, TrackSelectionIds};

    #[test]
    fn nested_ancestors_follow_canonical_order_and_refresh_colours() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let mut ids = Vec::new();
        for name in ["a", "b", "c"] {
            let Created::Track(id) = editor
                .execute(Command::from(hex_project::TrackCommand::AddTrack {
                    name: name.into(),
                }))
                .unwrap()
            else {
                panic!("track")
            };
            ids.push(id);
        }
        let Created::Track(inner) = editor
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&ids[..2]).unwrap(),
                name: "inner".into(),
            }))
            .unwrap()
        else {
            panic!("inner group")
        };
        let Created::Track(outer) = editor
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[inner, ids[2]]).unwrap(),
                name: "outer".into(),
            }))
            .unwrap()
        else {
            panic!("outer group")
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::SetTrackColor {
                track: outer,
                color: ElementColor::Red,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::SetTrackColor {
                track: inner,
                color: ElementColor::Blue,
            }))
            .unwrap();
        let mut projection = HierarchyIndent::default();
        projection.reconcile(1, 1, editor.project());
        assert!(projection.ancestors(outer).is_empty());
        assert_eq!(projection.ancestors(inner), &[(outer, ElementColor::Red)]);
        assert_eq!(
            projection.ancestors(ids[0]),
            &[(outer, ElementColor::Red), (inner, ElementColor::Blue)]
        );
        assert_eq!(projection.pixels(ids[0]), 2.0 * RAIL_WIDTH);
        editor
            .execute(Command::from(hex_project::TrackCommand::SetTrackColor {
                track: outer,
                color: ElementColor::Green,
            }))
            .unwrap();
        projection.reconcile(1, 2, editor.project());
        assert_eq!(
            projection.ancestors(ids[0])[0],
            (outer, ElementColor::Green)
        );
    }
}

#[test]
fn group_track_counts_follow_nesting_section_focus_folding_retention_arming_and_tags() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let add = |editor: &mut Editor, name: &str| {
        let Created::Track(id) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        id
    };
    let place_midi = |editor: &mut Editor, track: TrackId, start: u64, length: u64| {
        editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::from_quarters(start).unwrap(),
                length: BeatTime::from_quarters(length).unwrap(),
            }))
            .unwrap();
    };
    let group = |editor: &mut Editor, tracks: &[TrackId], name: &str| {
        let Created::Track(id) = editor
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(tracks).unwrap(),
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("group")
        };
        id
    };

    let kick = add(&mut editor, "kick");
    let snare = add(&mut editor, "snare");
    let bass = add(&mut editor, "bass");
    let doomed = add(&mut editor, "doomed");

    // Section A: beats 0..2 (only kick matches).
    // Section B: beats 4..6 (snare and bass match).
    place_midi(&mut editor, kick, 0, 2);
    place_midi(&mut editor, snare, 4, 2);
    place_midi(&mut editor, bass, 4, 2);

    let inner = group(&mut editor, &[kick, snare], "inner");
    let outer = group(&mut editor, &[inner, bass], "outer");
    let empty_group = group(&mut editor, &[doomed], "empty");
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
            doomed,
        )))
        .unwrap();

    editor
        .execute(Command::from(hex_project::TrackCommand::SetTrackTags {
            track: snare,
            tags: vec![hex_project::TrackTag::new("perc").unwrap()],
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTrackTags {
            track: bass,
            tags: vec![hex_project::TrackTag::new("perc").unwrap()],
        }))
        .unwrap();

    let Created::ArrangementSection(sec_a) = editor
        .execute(Command::from(
            hex_project::SectionCommand::AddArrangementSection {
                name: "a".into(),
                color: hex_project::ElementColor::Cyan,
                start: BeatTime::from_quarters(0).unwrap(),
                end: BeatTime::from_quarters(2).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("section a")
    };
    let Created::ArrangementSection(sec_b) = editor
        .execute(Command::from(
            hex_project::SectionCommand::AddArrangementSection {
                name: "b".into(),
                color: hex_project::ElementColor::Amber,
                start: BeatTime::from_quarters(4).unwrap(),
                end: BeatTime::from_quarters(6).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("section b")
    };

    let mut projection = visibility::Projection::default();
    let project = editor.project();

    // Unfiltered: non-group tracks are counted recursively; empty group is (0, 0);
    // non-group tracks have no group count entry.
    assert!(projection.rebuild(1, 1, project, &[], &[]));
    assert_eq!(projection.group_track_counts(inner), Some((2, 2)));
    assert_eq!(projection.group_track_counts(outer), Some((3, 3)));
    assert_eq!(projection.group_track_counts(empty_group), Some((0, 0)));
    assert_eq!(projection.group_track_counts(kick), None);

    // Folding a group preserves its track count.
    projection.toggle_fold(outer);
    assert!(projection.rebuild(1, 1, project, &[], &[]));
    assert_eq!(projection.group_track_counts(outer), Some((3, 3)));
    assert_eq!(projection.group_track_counts(inner), Some((2, 2)));
    projection.toggle_fold(outer);

    // Section focus enabled with no section selected remains unfiltered.
    projection.enabled = true;
    assert!(projection.rebuild(1, 1, project, &[], &[]));
    assert_eq!(projection.group_track_counts(outer), Some((3, 3)));
    assert_eq!(projection.group_track_counts(inner), Some((2, 2)));

    // Focusing section A: only kick matches -> both inner and outer show 1 visible track.
    assert!(projection.rebuild(1, 1, project, &[sec_a], &[]));
    assert_eq!(projection.group_track_counts(inner), Some((1, 2)));
    assert_eq!(projection.group_track_counts(outer), Some((1, 3)));
    assert_eq!(projection.group_track_counts(empty_group), Some((0, 0)));

    // Folding under section focus retains the section-focused count.
    projection.toggle_fold(inner);
    projection.toggle_fold(outer);
    assert!(projection.rebuild(1, 1, project, &[sec_a], &[]));
    assert_eq!(projection.group_track_counts(inner), Some((1, 2)));
    assert_eq!(projection.group_track_counts(outer), Some((1, 3)));
    projection.toggle_fold(inner);
    projection.toggle_fold(outer);

    // Arming bass while focused on section A reveals bass -> outer increases to 2, inner stays 1.
    assert!(projection.rebuild(1, 1, project, &[sec_a], &[bass]));
    assert_eq!(projection.group_track_counts(inner), Some((1, 2)));
    assert_eq!(projection.group_track_counts(outer), Some((2, 3)));

    // Disarming bass keeps it sticky-retained until swept -> count stays 2, then sweep drops to 1.
    assert!(projection.rebuild(1, 1, project, &[sec_a], &[]));
    assert_eq!(projection.group_track_counts(outer), Some((2, 3)));
    assert_eq!(projection.sweep(), 1);
    assert!(projection.rebuild(1, 1, project, &[sec_a], &[]));
    assert_eq!(projection.group_track_counts(outer), Some((1, 3)));

    // Focusing section B: snare + bass match -> inner = 1, outer = 2.
    assert!(projection.rebuild(1, 1, project, &[sec_b], &[]));
    assert_eq!(projection.group_track_counts(inner), Some((1, 2)));
    assert_eq!(projection.group_track_counts(outer), Some((2, 3)));

    // Focusing both sections A and B: all 3 tracks match.
    assert!(projection.rebuild(1, 1, project, &[sec_a, sec_b], &[]));
    assert_eq!(projection.group_track_counts(inner), Some((2, 2)));
    assert_eq!(projection.group_track_counts(outer), Some((3, 3)));

    // Tag filter ("perc" on snare + bass) combines cleanly with section focus.
    projection.set_tag_filter(Some(hex_project::TrackTag::new("perc").unwrap()));
    assert!(projection.rebuild(1, 1, project, &[sec_a, sec_b], &[]));
    assert_eq!(projection.group_track_counts(inner), Some((1, 2)));
    assert_eq!(projection.group_track_counts(outer), Some((2, 3)));
    assert!(projection.rebuild(1, 1, project, &[sec_a], &[]));
    assert_eq!(projection.group_track_counts(inner), Some((0, 2)));
    assert_eq!(projection.group_track_counts(outer), Some((0, 3)));

    // Disabling section focus and clearing tags restores full counts.
    projection.set_tag_filter(None);
    projection.enabled = false;
    assert!(projection.rebuild(1, 1, project, &[sec_a], &[]));
    assert_eq!(projection.group_track_counts(inner), Some((2, 2)));
    assert_eq!(projection.group_track_counts(outer), Some((3, 3)));
}
