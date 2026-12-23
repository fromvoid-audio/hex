//! Candidate-project splice operations (`resize`, `delete`, `delete_time`,
//! `duplicate`, `copy_section`, `duplicate_colored`, `duplicate_at`,
//! `resize_isolated`) and transactional `apply_transform`.

use super::clips::{FrameSplice, transform_audio, transform_midi};
use super::gain_lane::transform_gain_lane;
use super::maps::{transformed_loop, transformed_meter};
use super::preview::{layout_preview, resize_transform};
use super::{Transform, TransformPurpose, section_index};
use crate::TrimEdge;
use crate::arrangement_sections::{
    BeatTime, Created, ElementColor, Invalid, MAX_ARRANGEMENT_SECTIONS, Project, SectionId, color,
    reorder,
};

pub(in crate::arrangement_sections) fn resize(
    project: &mut Project,
    section: SectionId,
    edge: TrimEdge,
    length: BeatTime,
) -> Result<Created, Invalid> {
    let index = section_index(project, section)?;
    let old = &project.arrangement_sections[index];
    let old_len = old.end.raw() - old.start.raw();
    if length == BeatTime::ZERO {
        return Err(Invalid("arrangement section length must be positive"));
    }
    let start = old.start;
    let end = BeatTime::from_raw(
        old.start
            .raw()
            .checked_add(length.raw())
            .ok_or(Invalid("arrangement section end overflow"))?,
    );
    let target_length = end.raw() - start.raw();
    if target_length == old_len {
        return Ok(Created::None);
    }
    let transform = resize_transform(old, edge, target_length, old_len, end)?;
    apply_transform(
        project,
        transform,
        TransformPurpose::Resize(section, start, end),
    )?;
    Ok(Created::None)
}

pub(in crate::arrangement_sections) fn delete(
    project: &mut Project,
    section: SectionId,
) -> Result<Created, Invalid> {
    let index = section_index(project, section)?;
    let marker = project.arrangement_sections[index].clone();
    apply_transform(
        project,
        Transform::Delete {
            start: marker.start,
            end: marker.end,
        },
        TransformPurpose::Delete(section),
    )?;
    crate::device_automation::arrangement::delete_section(project, marker.start, marker.end)?;
    Ok(Created::None)
}

pub(in crate::arrangement_sections) fn delete_time(
    project: &mut Project,
    start: BeatTime,
    end: BeatTime,
) -> Result<Created, Invalid> {
    if start >= end {
        return Err(Invalid("arrangement time range must be positive"));
    }
    apply_transform(
        project,
        Transform::Delete { start, end },
        TransformPurpose::DeleteRange { start, end },
    )?;
    crate::device_automation::arrangement::delete_section(project, start, end)?;
    Ok(Created::None)
}

pub(in crate::arrangement_sections) fn duplicate(
    project: &mut Project,
    section: SectionId,
) -> Result<Created, Invalid> {
    copy_section(project, section, |_, _| Ok(()))
}

/// Lay out the copy on the private candidate, then transform device automation
/// once at the final insertion beat.
pub(in crate::arrangement_sections) fn copy_section(
    project: &mut Project,
    section: SectionId,
    place: impl FnOnce(&mut Project, SectionId) -> Result<(), Invalid>,
) -> Result<Created, Invalid> {
    let source = &project.arrangement_sections[section_index(project, section)?];
    let (start, end) = (source.start, source.end);
    let color = color::duplicate_color(project, section);
    let Created::ArrangementSection(copy) = duplicate_colored(project, section, color)? else {
        return Err(Invalid("section duplication produced no identity"));
    };
    place(project, copy)?;
    let insertion = project
        .arrangement_section(copy)
        .ok_or(Invalid("section copy is missing"))?
        .start;
    crate::device_automation::arrangement::copy_section(project, start, end, insertion)?;
    Ok(Created::ArrangementSection(copy))
}

/// Replacement carries source appearance; ordinary copies keep their normal draw.
pub(in crate::arrangement_sections) fn duplicate_colored(
    project: &mut Project,
    section: SectionId,
    color: ElementColor,
) -> Result<Created, Invalid> {
    let index = section_index(project, section)?;
    let marker = project.arrangement_sections[index].clone();
    if project.arrangement_sections.len() == MAX_ARRANGEMENT_SECTIONS {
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
    let copy_id = SectionId(project.next_id);
    apply_transform(
        project,
        Transform::Duplicate {
            start: marker.start,
            end: marker.end,
        },
        TransformPurpose::Duplicate(section, copy),
    )?;
    Ok(Created::ArrangementSection(copy_id))
}

/// Both established transforms run only on the Editor's isolated candidate;
/// a failed insertion cannot publish the intermediate adjacent copy or history.
pub(in crate::arrangement_sections) fn duplicate_at(
    project: &mut Project,
    section: SectionId,
    target: SectionId,
    after: bool,
) -> Result<Created, Invalid> {
    section_index(project, target)?;
    copy_section(project, section, |project, copy| {
        let target = &project.arrangement_sections[section_index(project, target)?];
        let insertion = if after { target.end } else { target.start };
        reorder::place_duplicate_at(project, copy, insertion)?;
        Ok(())
    })
}

pub(super) struct IsolatedResize {
    pub(super) section: SectionId,
    pub(super) start: BeatTime,
    pub(super) end: BeatTime,
    pub(super) temporary_start: BeatTime,
    pub(super) temporary_end: BeatTime,
    pub(super) delete: Transform,
    pub(super) insert: Transform,
}

pub(super) fn isolated_plan(
    project: &Project,
    section: SectionId,
    edge: TrimEdge,
    boundary: BeatTime,
) -> Result<Option<IsolatedResize>, Invalid> {
    let index = section_index(project, section)?;
    let old = &project.arrangement_sections[index];
    let (start, end, original) = match edge {
        TrimEdge::Left => (boundary, old.end, old.start),
        TrimEdge::Right => (old.start, boundary, old.end),
    };
    if start >= end {
        return Err(Invalid("section edge must leave a positive range"));
    }
    if project
        .arrangement_sections
        .iter()
        .any(|s| s.id != section && start < s.end && s.start < end)
    {
        return Err(Invalid(
            "section edge cannot overlap another section; drag the shared seam to resize both",
        ));
    }
    if original == boundary {
        return Ok(None);
    }
    let lo = original.min(boundary);
    let hi = original.max(boundary);
    let delete = Transform::Delete { start: lo, end: hi };
    Ok(Some(IsolatedResize {
        section,
        start,
        end,
        temporary_start: delete.map_position(old.start)?,
        temporary_end: delete.map_position(old.end)?,
        delete,
        insert: Transform::Insert {
            at: lo,
            end: hi,
            length: hi.raw() - lo.raw(),
        },
    }))
}

/// One candidate transaction: clear crossed edge time, then restore its duration.
/// Only the selected marker changes; all other markers return to their original
/// positions. Existing splice laws retain media processing, MIDI and automation.
pub(in crate::arrangement_sections) fn resize_isolated(
    project: &mut Project,
    section: SectionId,
    edge: TrimEdge,
    boundary: BeatTime,
) -> Result<Created, Invalid> {
    let Some(plan) = isolated_plan(project, section, edge, boundary)? else {
        return Ok(Created::None);
    };
    apply_transform(
        project,
        plan.delete,
        TransformPurpose::Resize(plan.section, plan.temporary_start, plan.temporary_end),
    )?;
    apply_transform(
        project,
        plan.insert,
        TransformPurpose::Resize(plan.section, plan.start, plan.end),
    )?;
    Ok(Created::None)
}

fn apply_transform(
    project: &mut Project,
    transform: Transform,
    purpose: TransformPurpose,
) -> Result<(), Invalid> {
    if project.has_frozen_tracks() {
        return Err(Invalid(
            "unfreeze tracks before editing arrangement sections",
        ));
    }
    if matches!(purpose, TransformPurpose::Resize(..)) && project.has_device_automation() {
        return Err(Invalid(crate::AUTOMATION_EDIT_UNSUPPORTED));
    }
    let mut next_id = project.next_id;
    let purpose = match purpose {
        TransformPurpose::Duplicate(source, mut marker) => {
            marker.id = SectionId(reorder::take_id(&mut next_id)?);
            TransformPurpose::Duplicate(source, marker)
        }
        other => other,
    };
    let old_tempo = std::sync::Arc::clone(&project.tempo_map);
    let start_frame = old_tempo.beat_to_frame(transform.start())?;
    let layout = layout_preview(
        &project.arrangement_sections,
        &project.tempo_map,
        transform,
        purpose.clone(),
    )?;
    let new_tempo = layout.tempo_map;
    let end_frame = if matches!(transform, Transform::Insert { .. }) {
        start_frame
            .checked_add(
                new_tempo
                    .beat_to_frame(transform.end())?
                    .checked_sub(new_tempo.beat_to_frame(transform.start())?)
                    .ok_or(Invalid("inserted time frame underflow"))?,
            )
            .ok_or(Invalid("inserted time frame overflow"))?
    } else {
        old_tempo.beat_to_frame(transform.end())?
    };
    let frame_length = end_frame
        .checked_sub(start_frame)
        .filter(|n| *n > 0)
        .ok_or(Invalid(
            "section interval must contain at least one audio frame",
        ))?;
    let copy_length = match &purpose {
        TransformPurpose::Duplicate(_, copy) => Some(
            new_tempo
                .beat_to_frame(copy.end)?
                .checked_sub(end_frame)
                .ok_or(Invalid("section copy frame span underflow"))?,
        ),
        _ => None,
    };
    let frames = FrameSplice {
        start: start_frame,
        end: end_frame,
        length: frame_length,
        copy_length,
    };
    let new_meter = transformed_meter(&project.meter_map, transform)?;
    let loop_region = transformed_loop(project.loop_region, &old_tempo, &new_tempo)?;
    let mut clip_count = project
        .session
        .cells
        .iter()
        .filter(|cell| !matches!(cell.content, crate::SessionCellContent::Stop))
        .count();
    let mut note_count = crate::midi::NoteBudget::with_session(project)?;
    let mut tracks = Vec::new();
    let mut gain_units = 0_usize;
    let mut mixer_units = 0_usize;
    tracks
        .try_reserve_exact(project.tracks.len())
        .map_err(|_| Invalid("could not reserve section splice track plan"))?;
    for source in &project.tracks {
        let mut track = source.clone();
        track.focal_ranges = crate::focal_points::transform_for_splice(
            source.focal_ranges(),
            transform.start(),
            transform.end(),
            match transform {
                Transform::Insert { length, .. } => {
                    crate::focal_points::FocalSplice::Insert { length }
                }
                Transform::Delete { .. } => crate::focal_points::FocalSplice::Delete,
                Transform::Duplicate { .. } => crate::focal_points::FocalSplice::Duplicate,
            },
        )?;
        track.gain_lane = transform_gain_lane(&source.gain_lane, source.gain, transform)?;
        gain_units = gain_units
            .checked_add(track.gain_lane.units()?)
            .filter(|units| *units <= crate::MAX_GAIN_POINTS)
            .ok_or(Invalid("project gain envelope point limit reached"))?;
        crate::arrangement_sections::mixer_and_mutes::transform_track_mixer_for_splice(
            &mut track, transform,
        )?;
        mixer_units = mixer_units
            .checked_add(
                crate::arrangement_sections::mixer_and_mutes::track_mixer_point_count(&track)?,
            )
            .filter(|units| *units <= crate::MAX_MIXER_AUTOMATION_POINTS)
            .ok_or(Invalid("project mixer automation point limit reached"))?;
        if track.is_group() {
            track.group_output_mutes =
                crate::arrangement_sections::mixer_and_mutes::splice_group_mutes(
                    source.group_output_mutes(),
                    transform,
                    frames.start,
                    frames.end,
                    frames.length,
                )?;
        }
        let mut audio = transform_audio(
            source.clips(),
            transform,
            &frames,
            &old_tempo,
            &new_tempo,
            &mut next_id,
            &mut clip_count,
        )?;
        crate::arrangement_sections::finish_audio_row(&mut audio, &new_tempo)?;
        let mut midi = transform_midi(
            source.midi_clips(),
            transform,
            &new_tempo,
            &mut next_id,
            &mut note_count,
            &mut clip_count,
        )?;
        midi.sort_by_key(|clip| clip.start());
        track.content = crate::midi::TrackContent {
            audio_clips: audio,
            midi_clips: midi,
        }
        .into();
        tracks.push(track);
    }
    project.arrangement_locators =
        crate::arrangement_locators::remap(project, &new_tempo, &mut next_id, |frame| {
            let original = transform.frame_map(frame, start_frame, end_frame)?;
            let copy = if matches!(transform, Transform::Duplicate { .. })
                && (start_frame..end_frame).contains(&frame)
            {
                Some(
                    frame
                        .checked_add(frame_length)
                        .ok_or(Invalid("section duplication frame overflow"))?,
                )
            } else {
                None
            };
            Ok((original, copy))
        })?;
    project.next_id = next_id;
    project.tracks = tracks.into();
    project.tempo_map = new_tempo;
    project.meter_map = std::sync::Arc::new(new_meter);
    project.loop_region = loop_region;
    project.arrangement_sections = layout.sections.into();
    Ok(())
}
