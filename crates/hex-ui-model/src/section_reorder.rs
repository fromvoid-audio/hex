//! Canonical section reorder/copy preview shared by native section hosts.
//!
//! The host owns pointer capture, snapping, selection and receipt custody. This
//! boundary chooses stable edges within the song and snapped absolute positions
//! beyond it, pairing the exact project preview with its typed command.
use hex_project::{
    ArrangementSection, BeatTime, Command, ElementColor, Invalid, Project, SectionId,
    SectionReorderPreview, SectionSplicePreview, TempoMap,
};

enum Geometry {
    Move(SectionReorderPreview),
    Splice(SectionSplicePreview),
}

pub struct Preview {
    pub command: Command,
    geometry: Geometry,
    feedback: Option<DropFeedback>,
}

/// Original drop coordinates stay under the pointer while canonical previews
/// ripple the result. The capture/receipt owns this single feedback value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropFeedback {
    Insert(BeatTime),
    Replace {
        target: SectionId,
        start: BeatTime,
        end: BeatTime,
    },
}

impl Preview {
    pub fn feedback(&self) -> Option<DropFeedback> {
        self.feedback
    }
    pub fn sections(&self) -> &[ArrangementSection] {
        match &self.geometry {
            Geometry::Move(preview) => preview.sections(),
            Geometry::Splice(preview) => preview.sections(),
        }
    }

    pub fn tempo_map(&self) -> &TempoMap {
        match &self.geometry {
            Geometry::Move(preview) => preview.tempo_map(),
            Geometry::Splice(preview) => preview.tempo_map(),
        }
    }
    pub fn shared_tempo_map(&self) -> std::sync::Arc<TempoMap> {
        match &self.geometry {
            Geometry::Move(preview) => preview.shared_tempo_map(),
            Geometry::Splice(preview) => preview.shared_tempo_map(),
        }
    }
}

/// Strict body hits replace; the existing edge width wins over body placement.
/// A source-body drop is a no-op, including copy gestures. Source edges still
/// support the established adjacent insertion behavior.
pub fn drop_preview(
    project: &Project,
    source: SectionId,
    raw: BeatTime,
    snapped: BeatTime,
    copy: bool,
    edge_frames: u64,
    gap_appearance: &mut Option<(String, ElementColor)>,
) -> Result<Option<Preview>, Invalid> {
    if let Some(target) = project
        .arrangement_sections()
        .iter()
        .find(|m| m.start() <= raw && raw < m.end())
    {
        let map = project.tempo_map();
        let pointer = map.beat_to_frame(raw)?;
        let start = map.beat_to_frame(target.start())?;
        let end = map.beat_to_frame(target.end())?;
        if pointer.saturating_sub(start) > edge_frames && end.saturating_sub(pointer) > edge_frames
        {
            if target.id() == source {
                return Ok(None);
            }
            let command = Command::from(hex_project::SectionCommand::ReplaceArrangementSection {
                source,
                target: target.id(),
                copy,
            });
            let geometry = Geometry::Splice(project.preview_arrangement_section_edit(&command)?);
            return Ok(Some(Preview {
                command,
                geometry,
                feedback: Some(DropFeedback::Replace {
                    target: target.id(),
                    start: target.start(),
                    end: target.end(),
                }),
            }));
        }
    }
    let Some(mut preview) = drag_preview(project, source, raw, snapped, copy, gap_appearance)?
    else {
        return Ok(None);
    };
    let at = match preview.command.as_section() {
        Some(
            hex_project::SectionCommand::AppendArrangementSectionCopy { start, .. }
            | hex_project::SectionCommand::MoveArrangementSectionBeyondEnd { start, .. },
        ) => *start,
        Some(hex_project::SectionCommand::ReorderSectionBefore { before, .. }) => project
            .arrangement_section(*before)
            .ok_or(Invalid("section drop target disappeared"))?
            .start(),
        Some(hex_project::SectionCommand::ReorderSectionAfter { after, .. }) => project
            .arrangement_section(*after)
            .ok_or(Invalid("section drop target disappeared"))?
            .end(),
        Some(hex_project::SectionCommand::DuplicateArrangementSectionAt {
            target, after, ..
        }) => {
            let target = project
                .arrangement_section(*target)
                .ok_or(Invalid("section drop target disappeared"))?;
            if *after { target.end() } else { target.start() }
        }
        _ => return Err(Invalid("section insertion preview has no destination")),
    };
    preview.feedback = Some(DropFeedback::Insert(at));
    Ok(Some(preview))
}

/// Beyond the final edge, use the host's snapped pointer beat. The host retains
/// `gap_appearance` for the entire capture, including live modifier changes.
/// Interior/end-edge placements retain the original structural insertion law.
pub fn drag_preview(
    project: &Project,
    source: SectionId,
    raw: BeatTime,
    snapped: BeatTime,
    copy: bool,
    gap_appearance: &mut Option<(String, ElementColor)>,
) -> Result<Option<Preview>, Invalid> {
    let end = project
        .arrangement_sections()
        .last()
        .ok_or(Invalid("arrangement has no section to move"))?
        .end();
    if raw <= end || (!copy && snapped <= end) {
        return preview(project, source, raw, copy);
    }
    let start = snapped.max(end);
    let (name, color) =
        gap_appearance.get_or_insert_with(|| crate::section_appearance::new_marker(project));
    let command = if copy {
        Command::from(hex_project::SectionCommand::AppendArrangementSectionCopy {
            section: source,
            start,
            gap_name: name.clone(),
            gap_color: *color,
        })
    } else {
        Command::from(
            hex_project::SectionCommand::MoveArrangementSectionBeyondEnd {
                section: source,
                start,
                gap_name: name.clone(),
                gap_color: *color,
            },
        )
    };
    let geometry = Geometry::Splice(project.preview_arrangement_section_edit(&command)?);
    Ok(Some(Preview {
        command,
        geometry,
        feedback: None,
    }))
}

/// Resolve a raw pointer beat to the same insertion edge and project preview
/// used to create the command. `None` represents an unchanged move.
pub fn preview(
    project: &Project,
    source: SectionId,
    beat: BeatTime,
    copy: bool,
) -> Result<Option<Preview>, Invalid> {
    let Some((target, after)) = insertion_target(project, source, beat, copy) else {
        return Ok(None);
    };
    if copy {
        let command = Command::from(hex_project::SectionCommand::DuplicateArrangementSectionAt {
            section: source,
            target,
            after,
        });
        let geometry = Geometry::Splice(project.preview_arrangement_section_edit(&command)?);
        return Ok(Some(Preview {
            command,
            geometry,
            feedback: None,
        }));
    }
    let (command, geometry) = if after {
        (
            Command::from(hex_project::SectionCommand::ReorderSectionAfter {
                section: source,
                after: target,
            }),
            project.preview_section_reorder_after(source, target)?,
        )
    } else {
        (
            Command::from(hex_project::SectionCommand::ReorderSectionBefore {
                section: source,
                before: target,
            }),
            project.preview_section_reorder(source, target)?,
        )
    };
    if geometry.is_noop() {
        return Ok(None);
    }
    Ok(Some(Preview {
        command,
        geometry: Geometry::Move(geometry),
        feedback: None,
    }))
}

pub fn insertion_target(
    project: &Project,
    source: SectionId,
    beat: BeatTime,
    copy: bool,
) -> Option<(SectionId, bool)> {
    if !copy
        && project
            .arrangement_section(source)
            .is_some_and(|section| section.start() <= beat && beat < section.end())
    {
        return None;
    }
    project
        .arrangement_sections()
        .iter()
        .filter(|section| copy || section.id() != source)
        .flat_map(|section| {
            [
                (section.id(), false, section.start()),
                (section.id(), true, section.end()),
            ]
        })
        .min_by_key(|(_, _, at)| at.raw().abs_diff(beat.raw()))
        .map(|(id, after, _)| (id, after))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::{Created, Editor, ElementColor};

    fn beat(quarters: u64) -> BeatTime {
        BeatTime::from_quarters(quarters).unwrap()
    }

    fn fixture() -> (Editor, [SectionId; 3]) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let mut ids = Vec::new();
        for (start, end) in [(0, 4), (8, 12), (16, 20)] {
            let Created::ArrangementSection(id) = editor
                .execute(Command::from(
                    hex_project::SectionCommand::AddArrangementSection {
                        name: format!("section {}", ids.len() + 1),
                        color: ElementColor::Cyan,
                        start: beat(start),
                        end: beat(end),
                    },
                ))
                .unwrap()
            else {
                panic!("fixture must create a section");
            };
            ids.push(id);
        }
        (editor, [ids[0], ids[1], ids[2]])
    }

    fn geometry(sections: &[ArrangementSection]) -> Vec<(String, BeatTime, BeatTime)> {
        sections
            .iter()
            .map(|section| (section.name().to_owned(), section.start(), section.end()))
            .collect()
    }

    #[test]
    fn move_preview_and_command_share_canonical_geometry() {
        let (mut editor, ids) = fixture();
        let original = editor.project().snapshot();
        let preview = preview(editor.project(), ids[0], beat(16), false)
            .unwrap()
            .unwrap();
        assert!(
            matches!(preview.command.as_section(), Some(hex_project::SectionCommand::ReorderSectionBefore { section, before }) if *section == ids[0] && *before == ids[2])
        );
        let expected = geometry(preview.sections());
        let tempo = preview.tempo_map().clone();
        assert_eq!(editor.project().snapshot(), original);
        editor.execute(preview.command).unwrap();
        assert_eq!(geometry(editor.project().arrangement_sections()), expected);
        assert_eq!(editor.project().tempo_map(), &tempo);
    }

    #[test]
    fn copy_to_self_uses_real_preview_and_leaves_source_unchanged() {
        let (mut editor, ids) = fixture();
        let original = editor.project().snapshot();
        assert!(
            preview(editor.project(), ids[0], beat(1), false)
                .unwrap()
                .is_none()
        );
        let preview = preview(editor.project(), ids[0], beat(1), true)
            .unwrap()
            .unwrap();
        assert!(
            matches!(preview.command.as_section(), Some(hex_project::SectionCommand::DuplicateArrangementSectionAt { section, target, after: false }) if *section == ids[0] && *target == ids[0])
        );
        let expected = geometry(preview.sections());
        assert_eq!(editor.project().snapshot(), original);
        editor.execute(preview.command).unwrap();
        assert_eq!(geometry(editor.project().arrangement_sections()), expected);
        assert!(editor.project().arrangement_section(ids[0]).is_some());
    }

    #[test]
    fn moving_before_an_adjacent_target_is_a_noop() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let mut first = None;
        for (start, end) in [(0, 4), (4, 8)] {
            let Created::ArrangementSection(id) = editor
                .execute(Command::from(
                    hex_project::SectionCommand::AddArrangementSection {
                        name: format!("section {start}"),
                        color: ElementColor::Cyan,
                        start: beat(start),
                        end: beat(end),
                    },
                ))
                .unwrap()
            else {
                panic!("fixture must create a section");
            };
            if first.is_none() {
                first = Some(id);
            }
        }
        let original = editor.project().snapshot();
        assert!(
            preview(editor.project(), first.unwrap(), beat(4), false)
                .unwrap()
                .is_none()
        );
        assert_eq!(editor.project().snapshot(), original);
    }

    #[test]
    fn closest_edge_ties_are_stable_and_missing_source_is_refused() {
        let (mut editor, ids) = fixture();
        assert_eq!(
            insertion_target(editor.project(), ids[0], beat(14), false),
            Some((ids[1], true))
        );
        editor
            .execute(Command::from(
                hex_project::SectionCommand::RemoveArrangementSection(ids[0]),
            ))
            .unwrap();
        assert!(preview(editor.project(), ids[0], beat(12), false).is_err());
    }
    #[test]
    fn beyond_end_drag_uses_snapped_absolute_commands_and_retains_appearance() {
        let (mut editor, ids) = fixture();
        let before = editor.project().snapshot();
        let mut appearance = None;
        let copy = drag_preview(
            editor.project(),
            ids[2],
            beat(25),
            beat(24),
            true,
            &mut appearance,
        )
        .unwrap()
        .unwrap();
        let chosen = appearance.clone().unwrap();
        assert!(
            matches!(copy.command.as_section(), Some(hex_project::SectionCommand::AppendArrangementSectionCopy { start, gap_name, gap_color, .. }) if *start == beat(24) && (gap_name, gap_color) == (&chosen.0, &chosen.1))
        );
        let moved = drag_preview(
            editor.project(),
            ids[2],
            beat(26),
            beat(26),
            false,
            &mut appearance,
        )
        .unwrap()
        .unwrap();
        assert_eq!(appearance, Some(chosen.clone()));
        assert!(
            matches!(moved.command.as_section(), Some(hex_project::SectionCommand::MoveArrangementSectionBeyondEnd { start, gap_name, gap_color, .. }) if *start == beat(26) && (gap_name, gap_color) == (&chosen.0, &chosen.1))
        );
        assert_eq!(editor.project().snapshot(), before);
        let expected = geometry(moved.sections());
        editor.execute(moved.command).unwrap();
        assert_eq!(geometry(editor.project().arrangement_sections()), expected);
        let gap = editor
            .project()
            .arrangement_sections()
            .iter()
            .find(|m| m.name() == chosen.0)
            .unwrap();
        assert_eq!((gap.start(), gap.end()), (beat(12), beat(26)));
    }

    #[test]
    fn interior_and_exact_end_drag_keep_edges_and_do_not_allocate_gap_appearance() {
        let (editor, ids) = fixture();
        for raw in [beat(0), beat(14), beat(20)] {
            for copy in [false, true] {
                let mut appearance = None;
                let old = preview(editor.project(), ids[0], raw, copy).unwrap();
                let new = drag_preview(
                    editor.project(),
                    ids[0],
                    raw,
                    beat(30),
                    copy,
                    &mut appearance,
                )
                .unwrap();
                assert_eq!(
                    old.as_ref().map(|p| geometry(p.sections())),
                    new.as_ref().map(|p| geometry(p.sections()))
                );
                assert!(appearance.is_none());
            }
        }
        let mut appearance = None;
        let edge = drag_preview(
            editor.project(),
            ids[0],
            beat(21),
            beat(20),
            false,
            &mut appearance,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            (edge.command).as_section(),
            Some(hex_project::SectionCommand::ReorderSectionAfter { .. })
        ));
        assert!(
            appearance.is_none(),
            "snapping to the end keeps the edge law"
        );
        let edge_copy = drag_preview(
            editor.project(),
            ids[2],
            beat(21),
            beat(20),
            true,
            &mut appearance,
        )
        .unwrap()
        .unwrap();
        assert_eq!(edge_copy.sections().len(), 4, "equal-end copy has no gap");
    }
    #[test]
    fn drop_body_edge_self_and_dense_targets_choose_one_canonical_feedback() {
        let (editor, ids) = fixture();
        for copy in [false, true] {
            let mut appearance = None;
            assert!(
                drop_preview(
                    editor.project(),
                    ids[0],
                    beat(2),
                    beat(2),
                    copy,
                    100,
                    &mut appearance
                )
                .unwrap()
                .is_none()
            );
            let body = drop_preview(
                editor.project(),
                ids[0],
                beat(10),
                beat(10),
                copy,
                100,
                &mut appearance,
            )
            .unwrap()
            .unwrap();
            assert!(
                matches!(body.command.as_section(), Some(hex_project::SectionCommand::ReplaceArrangementSection { source, target, copy: mode }) if *source == ids[0] && *target == ids[1] && *mode == copy)
            );
            assert_eq!(
                body.feedback(),
                Some(DropFeedback::Replace {
                    target: ids[1],
                    start: beat(8),
                    end: beat(12)
                })
            );
            for at in [beat(8), beat(12)] {
                let edge =
                    drop_preview(editor.project(), ids[0], at, at, copy, 100, &mut appearance)
                        .unwrap()
                        .unwrap();
                assert_eq!(edge.feedback(), Some(DropFeedback::Insert(at)));
            }
            let dense = drop_preview(
                editor.project(),
                ids[0],
                beat(10),
                beat(10),
                copy,
                100_000,
                &mut appearance,
            )
            .unwrap()
            .unwrap();
            assert!(matches!(dense.feedback(), Some(DropFeedback::Insert(_))));
            let beyond = drop_preview(
                editor.project(),
                ids[0],
                beat(25),
                beat(24),
                copy,
                100,
                &mut appearance,
            )
            .unwrap()
            .unwrap();
            assert_eq!(beyond.feedback(), Some(DropFeedback::Insert(beat(24))));
        }
    }
}
