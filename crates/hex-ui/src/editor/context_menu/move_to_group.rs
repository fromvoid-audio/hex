//! Track context-menu group-picker targets, staleness guards, and reparent dispatch.
use super::*;
use hex_project::{
    MAX_GROUP_DEPTH, MAX_TRACKS, Project, TrackDestination, TrackKind, TrackSelectionIds,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MoveGroupTargetStatus {
    Available,
    Current,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MoveGroupTarget {
    pub(super) group: TrackId,
    pub(super) depth: usize,
    pub(super) color: ElementColor,
    pub(super) name: String,
    pub(super) status: MoveGroupTargetStatus,
}

#[derive(Clone)]
pub(in super::super) enum MoveTracksToGroupAction {
    Open {
        generation: u64,
        revision: u64,
        tracks: TrackSelectionIds,
        position: Point<Pixels>,
    },
    Move {
        generation: u64,
        revision: u64,
        tracks: TrackSelectionIds,
        group: TrackId,
        label: gpui::SharedString,
        enabled: bool,
    },
}

/// Resolve all group tracks in canonical project preorder together with their
/// move eligibility for `selection`.
///
/// Groups inside any selected subtree or whose depth would exceed
/// `MAX_GROUP_DEPTH` are marked `Unavailable`. A group that is already the
/// direct parent of every selected root is marked `Current`.
pub(super) fn move_to_group_targets(
    project: &Project,
    selection: &TrackSelectionIds,
) -> Vec<MoveGroupTarget> {
    if !project.has_group_tracks() {
        return Vec::new();
    }
    let Ok(hierarchy) = project.track_hierarchy() else {
        return Vec::new();
    };
    if selection
        .ids()
        .iter()
        .any(|id| hierarchy.row(*id).is_none())
    {
        return Vec::new();
    }
    let mut roots = Vec::new();
    let mut selected = [false; MAX_TRACKS];
    let mut covered_end = 0;
    for (index, row) in hierarchy.rows().iter().enumerate() {
        if index >= covered_end && selection.ids().contains(&row.id()) {
            roots.push(index);
            let range = row.subtree_range();
            if let Some(flags) = selected.get_mut(range.clone()) {
                flags.fill(true);
            }
            covered_end = range.end;
        }
    }
    if roots.is_empty() {
        return Vec::new();
    }
    let mut max_group_height: Option<usize> = None;
    for &root_index in &roots {
        let Some(root) = hierarchy.rows().get(root_index) else {
            continue;
        };
        let Some(subtree) = hierarchy.rows().get(root.subtree_range()) else {
            continue;
        };
        for row in subtree {
            if row.kind() == TrackKind::Group {
                let relative = row.depth().saturating_sub(root.depth());
                max_group_height = Some(max_group_height.map_or(relative, |h| h.max(relative)));
            }
        }
    }
    let common_parent = roots
        .first()
        .and_then(|&first| {
            let parent = hierarchy.rows().get(first)?.parent_group();
            roots
                .iter()
                .all(|&index| {
                    hierarchy.rows().get(index).map(|row| row.parent_group()) == Some(parent)
                })
                .then_some(parent)
        })
        .flatten();

    let mut targets = Vec::new();
    for row in hierarchy.rows() {
        if row.kind() != TrackKind::Group {
            continue;
        }
        let Some(track) = project.track(row.id()) else {
            continue;
        };
        let in_selection = selected
            .get(row.subtree_range().start)
            .copied()
            .unwrap_or(true);
        let exceeds_depth = max_group_height.is_some_and(|height| {
            row.depth()
                .checked_add(1)
                .and_then(|depth| depth.checked_add(height))
                .is_none_or(|depth| depth >= MAX_GROUP_DEPTH)
        });
        let status = if in_selection || exceeds_depth {
            MoveGroupTargetStatus::Unavailable
        } else if common_parent == Some(row.id()) {
            MoveGroupTargetStatus::Current
        } else {
            MoveGroupTargetStatus::Available
        };
        targets.push(MoveGroupTarget {
            group: row.id(),
            depth: row.depth(),
            color: track.color(),
            name: track.name().to_owned(),
            status,
        });
    }
    targets
}

pub(super) fn has_available_move_to_group_target(
    project: &Project,
    selection: &TrackSelectionIds,
) -> bool {
    move_to_group_targets(project, selection)
        .iter()
        .any(|target| target.status == MoveGroupTargetStatus::Available)
}

pub(super) fn group_picker_label(depth: usize, name: &str) -> gpui::SharedString {
    let indent = "  ".repeat(depth);
    let verbatim = hex_session::service::text::verbatim(name);
    format!("{indent}{verbatim}").into()
}

impl EditorView {
    pub(super) fn move_tracks_to_group_stale(&self, action: &MoveTracksToGroupAction) -> bool {
        let (generation, revision, tracks, group) = match action {
            MoveTracksToGroupAction::Open {
                generation,
                revision,
                tracks,
                ..
            } => (*generation, *revision, tracks, None),
            MoveTracksToGroupAction::Move {
                generation,
                revision,
                tracks,
                group,
                ..
            } => (*generation, *revision, tracks, Some(*group)),
        };
        generation != self.project_generation
            || self.state.as_ref().is_none_or(|state| {
                state.revision != revision
                    || tracks
                        .ids()
                        .iter()
                        .any(|id| state.project.track(*id).is_none())
                    || group.is_some_and(|id| {
                        !state
                            .project
                            .track(id)
                            .is_some_and(hex_project::Track::is_group)
                    })
            })
    }

    pub(super) fn perform_move_tracks_to_group(
        &mut self,
        action: MoveTracksToGroupAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_edit_blocks_context_command() {
            self.error = Some("finish the current edit before moving tracks".into());
            cx.notify();
            return;
        }
        if self.move_tracks_to_group_stale(&action)
            || self.edit_pending()
            || !device_panel::finalize_controls(self, cx)
        {
            return;
        }
        match action {
            MoveTracksToGroupAction::Open {
                generation,
                revision,
                tracks,
                position,
            } => {
                let Some(state) = &self.state else {
                    return;
                };
                let targets = move_to_group_targets(&state.project, &tracks);
                if !targets
                    .iter()
                    .any(|target| target.status == MoveGroupTargetStatus::Available)
                {
                    return;
                }
                let active_theme = crate::theme::ActiveTheme::get(cx);
                let items: Vec<MenuItem<EditorContextAction>> = targets
                    .into_iter()
                    .map(|target| {
                        let label = group_picker_label(target.depth, &target.name);
                        MenuItem {
                            label: "group",
                            swatch: Some(
                                crate::theme::element_colors(active_theme, target.color).accent,
                            ),
                            checked: target.status == MoveGroupTargetStatus::Current,
                            action: EditorContextAction::MoveTracksToGroup(
                                MoveTracksToGroupAction::Move {
                                    generation,
                                    revision,
                                    tracks: tracks.clone(),
                                    group: target.group,
                                    label,
                                    enabled: target.status == MoveGroupTargetStatus::Available,
                                },
                            ),
                        }
                    })
                    .collect();
                let selected = items
                    .iter()
                    .position(dispatch::context_item_enabled)
                    .unwrap_or(0);
                let scroll = gpui::ScrollHandle::new();
                if selected > 0 {
                    scroll.scroll_to_item(selected);
                }
                let previous_focus = self
                    .interaction
                    .context_menu
                    .take()
                    .and_then(|menu| menu.previous_focus)
                    .or_else(|| window.focused(cx));
                let focus = cx.focus_handle();
                window.focus(&focus);
                self.interaction.context_menu = Some(PopupMenu {
                    scroll,
                    icon_grid: None,
                    position,
                    selected,
                    focus,
                    previous_focus,
                    items,
                });
                cx.notify();
            }
            MoveTracksToGroupAction::Move {
                generation,
                revision,
                tracks,
                group,
                enabled,
                ..
            } => {
                if !enabled {
                    return;
                }
                let still_available = self.state.as_ref().is_some_and(|state| {
                    move_to_group_targets(&state.project, &tracks)
                        .iter()
                        .any(|target| {
                            target.group == group
                                && target.status == MoveGroupTargetStatus::Available
                        })
                });
                if !still_available {
                    return;
                }
                self.focus.focus(window);
                self.enqueue(Request::ReparentTracks {
                    project_generation: generation,
                    revision,
                    tracks,
                    destination: TrackDestination {
                        parent_group: Some(group),
                        before: None,
                    },
                });
                cx.notify();
            }
        }
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use hex_project::{Command, Created, Editor, ElementColor, Project, TrackCommand};

    fn add_track(editor: &mut Editor, name: &str, color: ElementColor) -> TrackId {
        let Created::Track(id) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: name.into() }))
            .unwrap()
        else {
            panic!("track")
        };
        editor
            .execute(Command::from(TrackCommand::SetTrackColor {
                track: id,
                color,
            }))
            .unwrap();
        id
    }

    fn group_tracks(
        editor: &mut Editor,
        ids: &[TrackId],
        name: &str,
        color: ElementColor,
    ) -> TrackId {
        let Created::Track(id) = editor
            .execute(Command::from(TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(ids).unwrap(),
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("group")
        };
        editor
            .execute(Command::from(TrackCommand::SetTrackColor {
                track: id,
                color,
            }))
            .unwrap();
        id
    }

    #[test]
    fn move_to_group_targets_handles_hierarchy_current_self_descendants_and_mixed_selection() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let kick = add_track(&mut editor, "Kick", ElementColor::Red);
        let hat = add_track(&mut editor, "Hat", ElementColor::Orange);
        let pad = add_track(&mut editor, "Pad", ElementColor::Cyan);
        let lead = add_track(&mut editor, "Lead", ElementColor::Violet);

        // No group tracks yet -> no move targets.
        let sel = TrackSelectionIds::new(&[kick, lead]).unwrap();
        assert!(move_to_group_targets(editor.project(), &sel).is_empty());
        assert!(!has_available_move_to_group_target(editor.project(), &sel));

        let perc = group_tracks(&mut editor, &[hat], "Percussion", ElementColor::Amber);
        let drums = group_tracks(&mut editor, &[kick, perc], "Drums", ElementColor::Red);
        let synths = group_tracks(&mut editor, &[pad], "Synths", ElementColor::Cyan);

        // Top-level track can move to every group in canonical preorder with depth & color.
        let lead_sel = TrackSelectionIds::new(&[lead]).unwrap();
        assert_eq!(
            move_to_group_targets(editor.project(), &lead_sel),
            vec![
                MoveGroupTarget {
                    group: drums,
                    depth: 0,
                    color: ElementColor::Red,
                    name: "Drums".into(),
                    status: MoveGroupTargetStatus::Available,
                },
                MoveGroupTarget {
                    group: perc,
                    depth: 1,
                    color: ElementColor::Amber,
                    name: "Percussion".into(),
                    status: MoveGroupTargetStatus::Available,
                },
                MoveGroupTarget {
                    group: synths,
                    depth: 0,
                    color: ElementColor::Cyan,
                    name: "Synths".into(),
                    status: MoveGroupTargetStatus::Available,
                },
            ]
        );

        // Track already inside Drums marks Drums as Current, while Percussion and Synths stay Available.
        let kick_sel = TrackSelectionIds::new(&[kick]).unwrap();
        let kick_statuses: Vec<_> = move_to_group_targets(editor.project(), &kick_sel)
            .into_iter()
            .map(|t| (t.group, t.status))
            .collect();
        assert_eq!(
            kick_statuses,
            vec![
                (drums, MoveGroupTargetStatus::Current),
                (perc, MoveGroupTargetStatus::Available),
                (synths, MoveGroupTargetStatus::Available),
            ]
        );

        // Mixed selection (kick inside Drums + lead at top-level) makes Drums Available too.
        let mixed_sel = TrackSelectionIds::new(&[kick, lead]).unwrap();
        let mixed_statuses: Vec<_> = move_to_group_targets(editor.project(), &mixed_sel)
            .into_iter()
            .map(|t| (t.group, t.status))
            .collect();
        assert_eq!(
            mixed_statuses,
            vec![
                (drums, MoveGroupTargetStatus::Available),
                (perc, MoveGroupTargetStatus::Available),
                (synths, MoveGroupTargetStatus::Available),
            ]
        );

        // Selecting a group marks itself and its descendant groups Unavailable; sibling groups remain Available.
        let drums_sel = TrackSelectionIds::new(&[drums, kick]).unwrap();
        let drums_statuses: Vec<_> = move_to_group_targets(editor.project(), &drums_sel)
            .into_iter()
            .map(|t| (t.group, t.status))
            .collect();
        assert_eq!(
            drums_statuses,
            vec![
                (drums, MoveGroupTargetStatus::Unavailable),
                (perc, MoveGroupTargetStatus::Unavailable),
                (synths, MoveGroupTargetStatus::Available),
            ]
        );

        // Stale (deleted) track ID yields empty targets.
        let removed = add_track(&mut editor, "Removed", ElementColor::Green);
        editor
            .execute(Command::from(TrackCommand::RemoveTrack(removed)))
            .unwrap();
        let stale = TrackSelectionIds::new(&[removed]).unwrap();
        assert!(move_to_group_targets(editor.project(), &stale).is_empty());
    }

    #[test]
    fn move_to_group_targets_enforces_max_group_depth_and_preserves_verbatim_labels() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let leaf = add_track(&mut editor, "leaf", ElementColor::Red);
        let mut child = leaf;
        for level in 0..MAX_GROUP_DEPTH {
            child = group_tracks(
                &mut editor,
                &[child],
                &format!("G{level}"),
                ElementColor::Cyan,
            );
        }
        // G7 is depth 0 (outermost), ..., G0 is depth 7 (innermost).
        let outer_ordinary = add_track(&mut editor, "Outside", ElementColor::Green);
        let sibling_child = add_track(&mut editor, "SibChild", ElementColor::Rose);
        let sibling_group = group_tracks(
            &mut editor,
            &[sibling_child],
            "SibGroup",
            ElementColor::Rose,
        );

        // An ordinary leaf can enter even the deepest (depth 7) group (ordinary child becomes depth 8).
        let ordinary_sel = TrackSelectionIds::new(&[outer_ordinary]).unwrap();
        let ordinary_targets = move_to_group_targets(editor.project(), &ordinary_sel);
        assert!(
            ordinary_targets
                .iter()
                .all(|t| t.status == MoveGroupTargetStatus::Available)
        );

        // A single-level group cannot enter a depth-7 group (would become depth 8 >= MAX_GROUP_DEPTH),
        // but can enter depth 0..=6 groups.
        let group_sel = TrackSelectionIds::new(&[sibling_group]).unwrap();
        let group_targets = move_to_group_targets(editor.project(), &group_sel);
        for target in &group_targets {
            if target.group == sibling_group || target.depth == MAX_GROUP_DEPTH - 1 {
                assert_eq!(target.status, MoveGroupTargetStatus::Unavailable);
            } else {
                assert_eq!(target.status, MoveGroupTargetStatus::Available);
            }
        }

        // Indentation and verbatim casing survive theme::text rendering.
        let rendered = crate::theme::text(group_picker_label(2, "LeadVox_Bus A").as_ref());
        assert_eq!(rendered.as_ref(), "    LeadVox_Bus A");
    }
}
