//! Section command application and metadata-only reorder preview.
use super::*;

// Metadata-only composition also serves copy insertion; no project/PCM clone
// or audio preparation belongs in a pointer preview.
pub(super) fn preview_reorder_at(
    source: &ArrangementSection,
    insertion: BeatTime,
    sections: &[ArrangementSection],
    tempo: &std::sync::Arc<crate::TempoMap>,
) -> Result<SectionReorderPreview, Invalid> {
    let destination = if insertion >= source.end {
        BeatTime::from_raw(insertion.raw() - (source.end.raw() - source.start.raw()))
    } else {
        insertion
    };
    let mut result = SectionReorderPreview {
        source_start: source.start,
        source_end: source.end,
        insertion_beat: insertion,
        destination_start: destination,
        sections: Vec::new(),
        tempo_map: std::sync::Arc::clone(tempo),
    };
    result
        .sections
        .try_reserve_exact(sections.len())
        .map_err(|_| Invalid("could not reserve arrangement section preview"))?;
    for old in sections {
        let mut new = old.clone();
        new.start = result.map_beat(old.start)?;
        new.end = BeatTime::from_raw(
            new.start
                .raw()
                .checked_add(old.end.raw() - old.start.raw())
                .ok_or(Invalid("section end overflow"))?,
        );
        result.sections.push(new);
    }
    result.sections.sort_by_key(|s| s.start);
    result.tempo_map = reorder::tempo_map(tempo, &result)?.into();
    validate(&result.sections, &result.tempo_map)?;
    Ok(result)
}

pub(crate) fn apply(project: &mut Project, command: SectionCommand) -> Result<Created, Invalid> {
    let preserves_auto = matches!(
        command,
        SectionCommand::RenameArrangementSection { .. }
            | SectionCommand::SetArrangementSectionColor { .. }
    );
    let is_delete_time = matches!(command, SectionCommand::DeleteArrangementTime { .. });
    let result = match command {
        SectionCommand::AddArrangementSection {
            name,
            color,
            start,
            end,
        } => {
            crate::edit::name_valid(&name)?;
            if project.arrangement_sections.len() == MAX_ARRANGEMENT_SECTIONS {
                return Err(Invalid("arrangement section limit reached"));
            }
            let id = SectionId(project.allocate_id()?);
            project.arrangement_sections.push(ArrangementSection {
                id,
                name,
                color,
                start,
                end,
                linked_scene: None,
            });
            project.arrangement_sections.sort_by_key(|s| s.start);
            validate(&project.arrangement_sections, project.tempo_map())?;
            Ok(Created::ArrangementSection(id))
        }
        SectionCommand::CopyConsoleSceneToArrangement {
            scene,
            start,
            color,
        } => {
            let end = project.console_scene_copy_end(scene, start)?;
            let name = project
                .scenes()
                .iter()
                .find(|item| item.id() == scene)
                .ok_or(Invalid("console scene no longer exists"))?
                .name()
                .to_owned();
            let marker = apply(
                project,
                SectionCommand::AddArrangementSection {
                    name,
                    color,
                    start,
                    end,
                },
            )?;
            project.place_console_scene_clips(scene, start)?;
            Ok(marker)
        }
        SectionCommand::PlaceLinkedScene {
            scene,
            start,
            end,
            color,
        } => {
            let name = project
                .scenes()
                .iter()
                .find(|item| item.id() == scene)
                .map(|item| item.name().to_owned())
                .ok_or(Invalid("console scene no longer exists"))?;
            if project.arrangement_sections.len() == MAX_ARRANGEMENT_SECTIONS {
                return Err(Invalid("arrangement section limit reached"));
            }
            let id = SectionId(project.allocate_id()?);
            project.arrangement_sections.push(ArrangementSection {
                id,
                name,
                color,
                start,
                end,
                linked_scene: Some(scene),
            });
            project.arrangement_sections.sort_by_key(|s| s.start);
            validate(&project.arrangement_sections, project.tempo_map())?;
            Ok(Created::ArrangementSection(id))
        }
        SectionCommand::UnlinkSectionScene(id) => {
            let section = project
                .arrangement_sections
                .iter_mut()
                .find(|s| s.id == id)
                .ok_or(Invalid("arrangement section no longer exists"))?;
            if section.linked_scene.is_none() {
                return Err(Invalid("arrangement section is not linked to a scene"));
            }
            section.linked_scene = None;
            Ok(Created::None)
        }
        SectionCommand::ReorderSectionBefore { section, before } => {
            reorder(project, section, before)
        }
        SectionCommand::MoveArrangementSectionMarker { section, start } => {
            marker_move::apply(project, section, start)
        }
        SectionCommand::ResizeArrangementSectionMarker {
            section,
            edge,
            boundary,
        } => marker_move::resize(project, section, edge, boundary),
        SectionCommand::ReorderSectionAfter { section, after } => {
            reorder_after(project, section, after)
        }
        SectionCommand::ResizeArrangementSection {
            section,
            edge,
            length,
        } => splice::resize(project, section, edge, length),
        SectionCommand::ResizeArrangementSectionBoundary {
            left,
            right,
            boundary,
            marker_only,
        } => shared_boundary::apply(project, left, right, boundary, marker_only),
        SectionCommand::ResizeArrangementSectionEdge {
            section,
            edge,
            boundary,
        } => splice::resize_isolated(project, section, edge, boundary),
        SectionCommand::DeleteArrangementSection(section) => splice::delete(project, section),
        SectionCommand::DeleteArrangementTime { start, end } => {
            splice::delete_time(project, start, end)
        }
        SectionCommand::DuplicateArrangementSection(section) => splice::duplicate(project, section),
        SectionCommand::DuplicateArrangementTime {
            start,
            end,
            name,
            color,
            gap_name,
            gap_color,
        } => clipboard::duplicate_time(project, start, end, name, color, gap_name, gap_color),
        SectionCommand::InsertArrangementTime {
            start,
            length,
            name,
            color,
            gap_name,
            gap_color,
        } => clipboard::insert_time(project, start, length, name, color, gap_name, gap_color),
        SectionCommand::DuplicateArrangementSectionAt {
            section,
            target,
            after,
        } => splice::duplicate_at(project, section, target, after),
        SectionCommand::AppendArrangementSectionCopy {
            section,
            start,
            gap_name,
            gap_color,
        } => append::apply(project, section, start, gap_name, gap_color),
        SectionCommand::MoveArrangementSectionBeyondEnd {
            section,
            start,
            gap_name,
            gap_color,
        } => move_beyond_end::apply(project, section, start, gap_name, gap_color),
        SectionCommand::ReplaceArrangementSection {
            source,
            target,
            copy,
        } => replace::apply(project, source, target, copy),
        SectionCommand::PasteArrangementSection {
            clipboard,
            at,
            gap_name,
            gap_color,
        } => clipboard::paste(project, &clipboard, at, gap_name, gap_color),
        SectionCommand::SplitArrangementSection { section, at } => {
            let (right, mut sections) = project.preview_section_split(section, at)?;
            let id = SectionId(project.allocate_id()?);
            sections[right].id = id;
            project.arrangement_sections = sections.into();
            Ok(Created::ArrangementSection(id))
        }
        SectionCommand::MergeArrangementSections(selected) => {
            project.arrangement_sections =
                project.preview_section_merge(&selected)?.sections.into();
            Ok(Created::None)
        }
        SectionCommand::EditSceneTime(edit) => scene_time::apply(project, &edit),
        SectionCommand::RemoveArrangementSection(id) => {
            let index = project
                .arrangement_sections
                .iter()
                .position(|s| s.id == id)
                .ok_or(Invalid("arrangement section no longer exists"))?;
            project.arrangement_sections.remove(index);
            Ok(Created::None)
        }
        command => {
            let id = match &command {
                SectionCommand::SetArrangementSectionRange { section, .. }
                | SectionCommand::RenameArrangementSection { section, .. }
                | SectionCommand::SetArrangementSectionColor { section, .. } => *section,
                _ => return Err(Invalid("unsupported arrangement section command")),
            };
            let section = project
                .arrangement_sections
                .iter_mut()
                .find(|s| s.id == id)
                .ok_or(Invalid("arrangement section no longer exists"))?;
            match command {
                SectionCommand::SetArrangementSectionRange { start, end, .. } => {
                    section.start = start;
                    section.end = end;
                }
                SectionCommand::RenameArrangementSection { name, .. } => {
                    crate::edit::name_valid(&name)?;
                    let linked = section.linked_scene;
                    section.name = name.clone();
                    if let Some(scene_id) = linked {
                        if let Some(scene) = project
                            .session
                            .scenes
                            .iter_mut()
                            .find(|item| item.id == scene_id)
                        {
                            scene.name = name.clone();
                        }
                        for sibling in project.arrangement_sections.iter_mut() {
                            if sibling.linked_scene == Some(scene_id) {
                                sibling.name = name.clone();
                            }
                        }
                    }
                }
                SectionCommand::SetArrangementSectionColor { color, .. } => section.color = color,
                _ => return Err(Invalid("unsupported arrangement section command")),
            }
            project.arrangement_sections.sort_by_key(|s| s.start);
            validate(&project.arrangement_sections, project.tempo_map())?;
            Ok(Created::None)
        }
    }?;
    if is_delete_time {
        if let AutoFirstSection::Active(id) = project.auto_first_section
            && project.arrangement_sections.is_empty()
            && project.arrangement_section(id).is_none()
        {
            project.auto_first_section = AutoFirstSection::Armed;
        }
    } else if !preserves_auto {
        project.auto_first_section = AutoFirstSection::Manual;
    }
    Ok(result)
}
