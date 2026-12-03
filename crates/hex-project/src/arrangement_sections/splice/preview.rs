//! Pure layout and tempo-map preview queries for arrangement section splice
//! commands (`SectionSplicePreview`, `layout_preview`, `resize_transform`, and
//! command-specific preview entry points).

use super::maps::transformed_tempo;
use super::operations::isolated_plan;
use super::{Transform, TransformPurpose, section_index};
use crate::arrangement_sections::{
    ArrangementSection, BeatTime, ElementColor, Invalid, MAX_ARRANGEMENT_SECTIONS, Project,
    SectionId, color, preview_reorder_at, validate,
};
use crate::{TempoMap, TrimEdge};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionSplicePreview {
    pub(in crate::arrangement_sections) sections: Vec<ArrangementSection>,
    pub(in crate::arrangement_sections) tempo_map: std::sync::Arc<TempoMap>,
}

impl SectionSplicePreview {
    pub fn sections(&self) -> &[ArrangementSection] {
        &self.sections
    }

    pub fn tempo_map(&self) -> &TempoMap {
        &self.tempo_map
    }
    pub fn shared_tempo_map(&self) -> std::sync::Arc<TempoMap> {
        std::sync::Arc::clone(&self.tempo_map)
    }
}

pub(in crate::arrangement_sections) fn preview_delete_time(
    project: &Project,
    start: BeatTime,
    end: BeatTime,
) -> Result<SectionSplicePreview, Invalid> {
    if start >= end {
        return Err(Invalid("arrangement time range must be positive"));
    }
    project.tempo_map.beat_to_frame(start)?;
    project.tempo_map.beat_to_frame(end)?;
    layout_preview(
        &project.arrangement_sections,
        &project.tempo_map,
        Transform::Delete { start, end },
        TransformPurpose::DeleteRange { start, end },
    )
}

pub(in crate::arrangement_sections) fn preview_duplicate_at(
    project: &Project,
    section: SectionId,
    target: SectionId,
    after: bool,
) -> Result<SectionSplicePreview, Invalid> {
    section_index(project, target)?;
    let layout = preview_duplicate(project, section)?;
    let copy = layout
        .sections
        .iter()
        .find(|s| s.id == SectionId(0))
        .ok_or(Invalid("section copy preview is missing"))?;
    let target = layout
        .sections
        .iter()
        .find(|s| s.id == target)
        .ok_or(Invalid("arrangement destination no longer exists"))?;
    let insertion = if after { target.end } else { target.start };
    let reordered = preview_reorder_at(copy, insertion, &layout.sections, &layout.tempo_map)?;
    Ok(SectionSplicePreview {
        sections: reordered.sections,
        tempo_map: reordered.tempo_map,
    })
}

pub(in crate::arrangement_sections) fn preview_resize(
    project: &Project,
    section: SectionId,
    edge: TrimEdge,
    length: BeatTime,
) -> Result<SectionSplicePreview, Invalid> {
    preview_resize_parts(
        &project.arrangement_sections,
        &project.tempo_map,
        section,
        edge,
        length,
    )
}

pub(in crate::arrangement_sections) fn preview_resize_parts(
    source: &[ArrangementSection],
    tempo: &std::sync::Arc<TempoMap>,
    section: SectionId,
    edge: TrimEdge,
    length: BeatTime,
) -> Result<SectionSplicePreview, Invalid> {
    let marker = source
        .iter()
        .find(|s| s.id == section)
        .ok_or(Invalid("arrangement section no longer exists"))?;
    if length == BeatTime::ZERO {
        return Err(Invalid("arrangement section length must be positive"));
    }
    let end = BeatTime::from_raw(
        marker
            .start
            .raw()
            .checked_add(length.raw())
            .ok_or(Invalid("arrangement section end overflow"))?,
    );
    let old_len = marker.end.raw() - marker.start.raw();
    if length.raw() == old_len {
        let mut sections = Vec::new();
        sections
            .try_reserve_exact(source.len())
            .map_err(|_| Invalid("could not reserve section marker preview"))?;
        sections.extend(source.iter().cloned());
        return Ok(SectionSplicePreview {
            sections,
            tempo_map: std::sync::Arc::clone(tempo),
        });
    }
    let transform = resize_transform(marker, edge, length.raw(), old_len, end)?;
    layout_preview(
        source,
        tempo,
        transform,
        TransformPurpose::Resize(section, marker.start, end),
    )
}

pub(in crate::arrangement_sections) fn preview_delete(
    project: &Project,
    section: SectionId,
) -> Result<SectionSplicePreview, Invalid> {
    let marker = &project.arrangement_sections[section_index(project, section)?];
    layout_preview(
        &project.arrangement_sections,
        &project.tempo_map,
        Transform::Delete {
            start: marker.start,
            end: marker.end,
        },
        TransformPurpose::Delete(section),
    )
}

pub(in crate::arrangement_sections) fn preview_duplicate(
    project: &Project,
    section: SectionId,
) -> Result<SectionSplicePreview, Invalid> {
    preview_duplicate_in(
        &project.arrangement_sections,
        &project.tempo_map,
        section,
        color::duplicate_color(project, section),
    )
}

/// Bounded metadata composition after another private structural preview.
pub(in crate::arrangement_sections) fn preview_duplicate_in(
    sections: &[ArrangementSection],
    tempo: &TempoMap,
    section: SectionId,
    color: ElementColor,
) -> Result<SectionSplicePreview, Invalid> {
    let marker = sections
        .iter()
        .find(|m| m.id == section)
        .ok_or(Invalid("arrangement section no longer exists"))?;
    if sections.len() == MAX_ARRANGEMENT_SECTIONS {
        return Err(Invalid("arrangement section limit reached"));
    }
    let mut copy = marker.clone();
    copy.color = color;
    copy.id = SectionId(0);
    copy.start = marker.end;
    copy.end = BeatTime::from_raw(
        marker
            .end
            .raw()
            .checked_add(marker.end.raw() - marker.start.raw())
            .ok_or(Invalid("duplicated section end overflow"))?,
    );
    layout_preview(
        sections,
        tempo,
        Transform::Duplicate {
            start: marker.start,
            end: marker.end,
        },
        TransformPurpose::Duplicate(section, copy),
    )
}

pub(in crate::arrangement_sections) fn preview_isolated(
    project: &Project,
    section: SectionId,
    edge: TrimEdge,
    boundary: BeatTime,
) -> Result<SectionSplicePreview, Invalid> {
    let Some(plan) = isolated_plan(project, section, edge, boundary)? else {
        let old = &project.arrangement_sections[section_index(project, section)?];
        return preview_resize(
            project,
            section,
            edge,
            BeatTime::from_raw(old.end.raw() - old.start.raw()),
        );
    };
    let first = layout_preview(
        &project.arrangement_sections,
        &project.tempo_map,
        plan.delete,
        TransformPurpose::Resize(plan.section, plan.temporary_start, plan.temporary_end),
    )?;
    layout_preview(
        &first.sections,
        &first.tempo_map,
        plan.insert,
        TransformPurpose::Resize(plan.section, plan.start, plan.end),
    )
}

pub(super) fn layout_preview(
    source: &[ArrangementSection],
    tempo: &TempoMap,
    transform: Transform,
    purpose: TransformPurpose,
) -> Result<SectionSplicePreview, Invalid> {
    let mut sections = Vec::new();
    let capacity = source
        .len()
        .checked_add(1)
        .ok_or(Invalid("section marker preview count overflow"))?;
    sections
        .try_reserve_exact(capacity)
        .map_err(|_| Invalid("could not reserve section marker preview"))?;
    for marker in source {
        match &purpose {
            TransformPurpose::Delete(id) if marker.id == *id => continue,
            TransformPurpose::DeleteRange { start, end } => {
                let len = end.raw() - start.raw();
                if marker.end <= *start {
                    sections.push(marker.clone());
                } else if marker.start >= *end {
                    let mut shifted = marker.clone();
                    shifted.start = BeatTime::from_raw(marker.start.raw() - len);
                    shifted.end = BeatTime::from_raw(marker.end.raw() - len);
                    sections.push(shifted);
                } else if marker.start < *start && marker.end > *end {
                    let mut shrunk = marker.clone();
                    shrunk.end = BeatTime::from_raw(marker.end.raw() - len);
                    sections.push(shrunk);
                } else if marker.start < *start {
                    let mut trimmed = marker.clone();
                    trimmed.end = *start;
                    sections.push(trimmed);
                } else if marker.end > *end {
                    let mut trimmed = marker.clone();
                    trimmed.start = *start;
                    trimmed.end = BeatTime::from_raw(marker.end.raw() - len);
                    sections.push(trimmed);
                }
                continue;
            }
            TransformPurpose::Resize(id, start, end) if marker.id == *id => {
                let mut adjusted = marker.clone();
                adjusted.start = *start;
                adjusted.end = *end;
                sections.push(adjusted);
                continue;
            }
            TransformPurpose::Duplicate(source, _) if marker.id == *source => {
                sections.push(marker.clone());
                continue;
            }
            _ => {}
        }
        let mut adjusted = marker.clone();
        adjusted.start = transform.map_position(marker.start)?;
        adjusted.end = BeatTime::from_raw(
            adjusted
                .start
                .raw()
                .checked_add(marker.end.raw() - marker.start.raw())
                .ok_or(Invalid("section marker end overflow"))?,
        );
        if adjusted.start < adjusted.end {
            sections.push(adjusted);
        }
    }
    if let TransformPurpose::Duplicate(_, marker) = purpose {
        sections.push(marker);
    }
    sections.sort_by_key(|marker| marker.start);
    let tempo_map = transformed_tempo(tempo, transform)?;
    validate(&sections, &tempo_map)?;
    Ok(SectionSplicePreview {
        sections,
        tempo_map: tempo_map.into(),
    })
}

pub(super) fn resize_transform(
    marker: &ArrangementSection,
    edge: TrimEdge,
    target_length: u64,
    old_length: u64,
    new_end: BeatTime,
) -> Result<Transform, Invalid> {
    let delta = target_length.abs_diff(old_length);
    if target_length > old_length {
        let at = match edge {
            TrimEdge::Left => marker.start,
            TrimEdge::Right => marker.end,
        };
        Ok(Transform::Insert {
            at,
            end: BeatTime::from_raw(
                at.raw()
                    .checked_add(delta)
                    .ok_or(Invalid("section extension overflow"))?,
            ),
            length: delta,
        })
    } else {
        let (start, end) = match edge {
            TrimEdge::Left => (
                marker.start,
                BeatTime::from_raw(
                    marker
                        .start
                        .raw()
                        .checked_add(delta)
                        .ok_or(Invalid("section prefix removal overflow"))?,
                ),
            ),
            TrimEdge::Right => (new_end, marker.end),
        };
        Ok(Transform::Delete { start, end })
    }
}
