//! Exhaustive privacy-safe projection of `hex_project::SectionCommand`.

use super::Description;
use hex_project::{SceneTimeEdit, SectionCommand};

pub(super) fn section_command(value: &SectionCommand) -> Description {
    match value {
        SectionCommand::SetReviewMarkers(frames) => {
            describe!("set_review_markers"; ["count" => frames.len()]; omitted="frames")
        }
        SectionCommand::AddArrangementLocator { frame } => {
            describe!("add_arrangement_locator"; ["frame" => frame]; omitted="")
        }
        SectionCommand::MoveArrangementLocator { locator, frame } => {
            describe!("move_arrangement_locator"; ["locator" => locator.value(), "frame" => frame]; omitted="")
        }
        SectionCommand::SetLocatorReview { frame, .. } => {
            describe!("set_locator_review"; ["frame"=>frame]; omitted="expected,review")
        }
        SectionCommand::RenameArrangementLocator { locator, name } => {
            describe!("rename_arrangement_locator"; ["locator" => locator.value(), "name_redacted_bytes" => name.as_deref().map_or(0, str::len)]; omitted="")
        }
        SectionCommand::RemoveArrangementLocator(locator) => {
            describe!("remove_arrangement_locator"; ["locator" => locator.value()]; omitted="")
        }
        SectionCommand::AddArrangementSection {
            name, start, end, ..
        } => {
            describe!("add_arrangement_section"; ["name_redacted_bytes" => name.len(), "start_beats_q32" => start.raw(), "end_beats_q32" => end.raw()]; omitted="color")
        }
        SectionCommand::CopyConsoleSceneToArrangement { scene, start, .. } => {
            describe!("copy_console_scene_to_arrangement"; ["scene" => scene.value(), "start" => start.raw()]; omitted="color")
        }
        SectionCommand::PlaceLinkedScene {
            scene, start, end, ..
        } => {
            describe!("place_linked_scene"; ["scene" => scene.value(), "start_beats_q32" => start.raw(), "end_beats_q32" => end.raw()]; omitted="color")
        }
        SectionCommand::UnlinkSectionScene(section) => {
            describe!("unlink_section_scene"; ["section" => section.value()]; omitted="")
        }
        SectionCommand::SetArrangementSectionRange {
            section,
            start,
            end,
        } => {
            describe!("set_arrangement_section_range"; ["section" => section.value(), "start_beats_q32" => start.raw(), "end_beats_q32" => end.raw()]; omitted="")
        }
        SectionCommand::MoveArrangementSectionMarker { section, start } => {
            describe!("move_arrangement_section_marker"; ["section" => section.value(), "start_beats_q32" => start.raw()]; omitted="")
        }
        SectionCommand::ResizeArrangementSectionMarker {
            section, boundary, ..
        } => {
            describe!("resize_arrangement_section_marker"; ["section" => section.value(), "boundary_beats_q32" => boundary.raw()]; omitted="edge")
        }
        SectionCommand::RenameArrangementSection { section, name } => {
            describe!("rename_arrangement_section"; ["section" => section.value(), "name_redacted_bytes" => name.len()]; omitted="")
        }
        SectionCommand::SetArrangementSectionColor { section, .. } => {
            describe!("set_arrangement_section_color"; ["section" => section.value()]; omitted="color")
        }
        SectionCommand::RemoveArrangementSection(value0) => {
            describe!("remove_arrangement_section"; ["value0" => value0.value()]; omitted="")
        }
        SectionCommand::ResizeArrangementSection {
            section, length, ..
        } => {
            describe!("resize_arrangement_section"; ["section" => section.value(), "length_beats_q32" => length.raw()]; omitted="edge")
        }
        SectionCommand::ResizeArrangementSectionEdge {
            section, boundary, ..
        } => {
            describe!("resize_arrangement_section_edge"; ["section" => section.value(), "boundary_beats_q32" => boundary.raw()]; omitted="edge")
        }
        SectionCommand::ResizeArrangementSectionBoundary {
            left,
            right,
            boundary,
            marker_only,
        } => {
            describe!("resize_arrangement_section_boundary"; ["left" => left.value(), "right" => right.value(), "boundary_beats_q32" => boundary.raw(), "marker_only" => marker_only]; omitted="")
        }
        SectionCommand::DeleteArrangementSection(value0) => {
            describe!("delete_arrangement_section"; ["value0" => value0.value()]; omitted="")
        }
        SectionCommand::DeleteArrangementTime { start, end } => {
            describe!("delete_arrangement_time"; ["start_beats_q32" => start.raw(), "end_beats_q32" => end.raw()]; omitted="")
        }
        SectionCommand::DuplicateArrangementSection(value0) => {
            describe!("duplicate_arrangement_section"; ["value0" => value0.value()]; omitted="")
        }
        SectionCommand::DuplicateArrangementTime {
            start,
            end,
            name,
            gap_name,
            ..
        } => {
            describe!("duplicate_arrangement_time"; ["start_beats_q32" => start.raw(), "end_beats_q32" => end.raw(), "name_redacted_bytes" => name.len(), "gap_name_redacted_bytes" => gap_name.len()]; omitted="color,gap_color")
        }
        SectionCommand::InsertArrangementTime {
            start,
            length,
            name,
            gap_name,
            ..
        } => {
            describe!("insert_arrangement_time"; ["start_beats_q32" => start.raw(), "length_beats_q32" => length.raw(), "name_redacted_bytes" => name.len(), "gap_name_redacted_bytes" => gap_name.len()]; omitted="color,gap_color")
        }
        SectionCommand::DuplicateArrangementSectionAt {
            section,
            target,
            after,
        } => {
            describe!("duplicate_arrangement_section_at"; ["section" => section.value(), "target" => target.value(), "after" => after]; omitted="")
        }
        SectionCommand::AppendArrangementSectionCopy {
            section,
            start,
            gap_name,
            ..
        } => {
            describe!("append_arrangement_section_copy"; ["section" => section.value(), "start_beats_q32" => start.raw(), "gap_name_redacted_bytes" => gap_name.len()]; omitted="gap_color")
        }
        SectionCommand::MoveArrangementSectionBeyondEnd {
            section,
            start,
            gap_name,
            ..
        } => {
            describe!("move_arrangement_section_beyond_end"; ["section" => section.value(), "start_beats_q32" => start.raw(), "gap_name_redacted_bytes" => gap_name.len()]; omitted="gap_color")
        }
        SectionCommand::ReplaceArrangementSection {
            source,
            target,
            copy,
        } => {
            describe!("replace_arrangement_section"; ["source" => source.value(), "target" => target.value(), "copy" => copy]; omitted="")
        }
        SectionCommand::PasteArrangementSection {
            clipboard,
            at,
            gap_name,
            ..
        } => {
            describe!("paste_arrangement_section"; ["at_beats_q32" => at.raw(), "length_beats_q32" => clipboard.length().raw(), "gap_name_redacted_bytes" => gap_name.len()]; omitted="clipboard,gap_color")
        }
        SectionCommand::SplitArrangementSection { section, at } => {
            describe!("split_arrangement_section"; ["section" => section.value(), "at_beats_q32" => at.raw()]; omitted="")
        }
        SectionCommand::EditSceneTime(edit) => match edit {
            SceneTimeEdit::Clear { start, end } => {
                describe!("clear_scene_time"; ["start_beats_q32" => start.raw(), "end_beats_q32" => end.raw()]; omitted="")
            }
            SceneTimeEdit::Split { start, end } => {
                describe!("split_scene_time"; ["start_beats_q32" => start.raw(), "end_beats_q32" => end.raw()]; omitted="")
            }
            SceneTimeEdit::Move { start, end, to } => {
                describe!("move_scene_time"; ["start_beats_q32" => start.raw(), "end_beats_q32" => end.raw(), "to_beats_q32" => to.raw()]; omitted="")
            }
            SceneTimeEdit::Paste { copied, at } => {
                describe!("paste_scene_time"; ["at_beats_q32" => at.raw(), "length_beats_q32" => copied.length().raw()]; omitted="scenes")
            }
        },
        SectionCommand::MergeArrangementSections(value0) => {
            describe!("merge_arrangement_sections"; ["value0_count" => value0.len()]; omitted="")
        }
        SectionCommand::ReorderSectionBefore { section, before } => {
            describe!("reorder_section_before"; ["section" => section.value(), "before" => before.value()]; omitted="")
        }
        SectionCommand::ReorderSectionAfter { section, after } => {
            describe!("reorder_section_after"; ["section" => section.value(), "after" => after.value()]; omitted="")
        }
    }
}
