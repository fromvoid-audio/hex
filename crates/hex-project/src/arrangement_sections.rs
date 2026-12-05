//! Song-form markers and one atomic beat-domain cut/insert permutation.
//! Sections are disjoint half-open ranges. Gaps are real song time and travel
//! with intervening content; explicit marker-only range edits never change music.
//! Fixed-span inner/shared edge edits and song-wide ripple resize/delete/duplicate
//! use the sibling splice planner. Inner edges keep other markers fixed; shared
//! edges keep the pair's outer span fixed. Crossed time becomes empty. Marker
//! merging preserves the earliest identity/name/color and all musical material.
//! Marker moves retain their identity/length and carve destination overlap from
//! other markers. A lone surviving fragment retains its identity; on an interior
//! cut the left retains it and the right receives a fresh identity/name/color copy.
//! Marker edge resizing uses the same carving law; isolated range/content edge
//! resizing still refuses overlap instead of carving neighbors.
//! Marker splitting retains the left identity and gives the adjoining right
//! marker a fresh ID with matching name and a drawn semantic color, without editing any musical data.
//! Reordering cuts `[start,end)` and inserts it before/after the target's original
//! range. Later destinations subtract the removed length. The entire intervening
//! interval (including gaps) shifts by that length. All tracks, gain base/touch
//! lanes, tempo and meter follow one permutation; the loop keeps its musical
//! beat interval. Authored tempo/meter points remain present even when their
//! values match neighbors. Synthetic meter anchors are added only where the
//! effective signature changes; equal-meter section seams do not restart bars.
//! Copies draw a semantic color with reuse allowed. Preview and publication agree
//! for the same candidate identity; history and storage retain the chosen color.
//! Appended copies use an absolute final beat beyond the last marker; one
//! nonempty gap marker and the musical copy share a single candidate/history edge.
//! Replacement removes the target interval, then moves or copies source content
//! into its former slot. The target identity retires; source name/color follow
//! the result. Copies get a fresh ID, moves retain source ID and close its old
//! interval. Self replacement is a no-op. All other music follows the established
//! cut/insert law. Metadata-only previews use zero IDs for unpublished markers.
//! Beyond-end moves preserve the source identity and close its original interval.
//! The gap starts at the remaining final marker (or zero for a sole section);
//! it may cover unmarked music, which is retained by the same ripple law.
//! Destination copies compose the adjacent-copy and stable-ID reorder laws in
//! one private candidate; display previews compose only markers and tempo.
//! The session/transport owner fences structural publication. Reorders/copies
//! may preserve active playback; resizing/deleting retain their stopped rules.
//! Recording and pending commits remain excluded before canonical preparation.
//! Audio sample intervals use the exact integer-frame cut/insert permutation.
//! Musical audio retains its full original processing context, with at most one
//! sample of explicit placement residual for nearest-frame tempo-prefix phase.
//! Unrepresentable residuals refuse the candidate. Later tempo/timing edits that
//! require rebasing these roots refuse explicitly. Uncut MIDI retains source
//! and loop metadata; boundary crossings reuse the finite canonical split law,
//! including retriggered carried gates and materialized source-beat volume.
//! Original source loops and finite outer Once/Repeat views retain their full
//! processing clock, crop, phase and silent tails. Musical outer views translate
//! the old integer-frame projection to their new onset, including internal repeat
//! and directed-read seams; splits trim that same saved clock before relocation.
//! Later global tempo replacement returns warped roots to live processing.
//! Every fragment is planned from the original state; Editor owns one atomic
//! preparation/history transition and preserves the original on any failure.
use crate::{
    BeatTime, Command, Created, ElementColor, Invalid, Project, SectionCommand, SectionId,
};

pub const MAX_ARRANGEMENT_SECTIONS: usize = 1_024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArrangementSection {
    pub(crate) id: SectionId,
    pub(crate) name: String,
    pub(crate) color: ElementColor,
    pub(crate) start: BeatTime,
    pub(crate) end: BeatTime,
    pub(crate) linked_scene: Option<crate::SceneId>,
}
impl ArrangementSection {
    pub fn id(&self) -> SectionId {
        self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn color(&self) -> ElementColor {
        self.color
    }
    pub fn start(&self) -> BeatTime {
        self.start
    }
    pub fn end(&self) -> BeatTime {
        self.end
    }
    pub fn linked_scene(&self) -> Option<crate::SceneId> {
        self.linked_scene
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArrangementSectionSnapshot {
    pub id: u64,
    pub name: String,
    pub color: ElementColor,
    pub start: BeatTime,
    pub end: BeatTime,
    pub linked_scene: Option<u64>,
}
impl From<&ArrangementSection> for ArrangementSectionSnapshot {
    fn from(section: &ArrangementSection) -> Self {
        Self {
            id: section.id.value(),
            name: section.name.clone(),
            color: section.color,
            start: section.start,
            end: section.end,
            linked_scene: section.linked_scene.map(crate::SceneId::value),
        }
    }
}
pub(crate) fn from_snapshot(
    section: ArrangementSectionSnapshot,
) -> Result<ArrangementSection, Invalid> {
    crate::edit::name_valid(&section.name)?;
    if section.id == 0 || section.start >= section.end {
        return Err(Invalid("arrangement section identity/range is invalid"));
    }
    let linked_scene = match section.linked_scene {
        None => None,
        Some(0) => return Err(Invalid("arrangement section linked scene id is invalid")),
        Some(id) => Some(crate::SceneId(id)),
    };
    Ok(ArrangementSection {
        id: SectionId(section.id),
        name: section.name,
        color: section.color,
        start: section.start,
        end: section.end,
        linked_scene,
    })
}
pub(crate) fn validate(
    sections: &[ArrangementSection],
    tempo: &crate::TempoMap,
) -> Result<(), Invalid> {
    if sections.len() > MAX_ARRANGEMENT_SECTIONS {
        return Err(Invalid("arrangement section limit reached"));
    }
    for (index, section) in sections.iter().enumerate() {
        crate::edit::name_valid(&section.name)?;
        tempo.beat_to_frame(section.start)?;
        tempo.beat_to_frame(section.end)?;
        if section.start >= section.end {
            return Err(Invalid("arrangement section range must be positive"));
        }
        if index > 0 && sections[index - 1].end > section.start {
            return Err(Invalid("arrangement sections must be ordered and disjoint"));
        }
    }
    Ok(())
}
/// Canonical read-only insertion geometry. This is metadata preview only;
/// preparation and publication still own the complete atomic project transition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionReorderPreview {
    source_start: BeatTime,
    source_end: BeatTime,
    insertion_beat: BeatTime,
    destination_start: BeatTime,
    sections: Vec<ArrangementSection>,
    tempo_map: std::sync::Arc<crate::TempoMap>,
}
impl SectionReorderPreview {
    pub fn source_start(&self) -> BeatTime {
        self.source_start
    }
    pub fn source_end(&self) -> BeatTime {
        self.source_end
    }
    pub fn insertion_beat(&self) -> BeatTime {
        self.insertion_beat
    }
    pub fn destination_start(&self) -> BeatTime {
        self.destination_start
    }
    pub fn sections(&self) -> &[ArrangementSection] {
        &self.sections
    }
    pub fn tempo_map(&self) -> &crate::TempoMap {
        &self.tempo_map
    }
    pub fn shared_tempo_map(&self) -> std::sync::Arc<crate::TempoMap> {
        std::sync::Arc::clone(&self.tempo_map)
    }

    pub fn is_noop(&self) -> bool {
        self.source_start == self.destination_start
    }
    /// Map an original song position through the half-open cut/insert law.
    pub fn map_beat(&self, beat: BeatTime) -> Result<BeatTime, Invalid> {
        let s = self.source_start.raw();
        let e = self.source_end.raw();
        let t = self.insertion_beat.raw();
        let b = beat.raw();
        let length = e - s;
        let mapped = if self.is_noop() {
            b
        } else if s <= b && b < e {
            self.destination_start
                .raw()
                .checked_add(b - s)
                .ok_or(Invalid("section placement overflow"))?
        } else if t < s && t <= b && b < s {
            b.checked_add(length)
                .ok_or(Invalid("section placement overflow"))?
        } else if t > e && e <= b && b < t {
            b - length
        } else {
            b
        };
        Ok(BeatTime::from_raw(mapped))
    }
    pub(crate) fn cuts(&self) -> [BeatTime; 3] {
        let mut cuts = [self.source_start, self.source_end, self.insertion_beat];
        cuts.sort();
        cuts
    }
}
/// An authored musical edge can carry a one-sample placement residual.
fn audio_fence(clip: &crate::Clip, end: u64, frame: u64) -> u64 {
    let Some(edit) = clip
        .audio_edit()
        .filter(|edit| edit.live_musical_start().is_some())
    else {
        return frame;
    };
    let nominal = |actual: u64, offset: i8| i128::from(actual) - i128::from(offset);
    if i128::from(frame) == nominal(clip.start(), edit.placement_start_offset) {
        clip.start()
    } else if i128::from(frame) == nominal(end, edit.placement_end_offset) {
        end
    } else {
        frame
    }
}

/// A song edit can leave touching beat spans one or two samples apart
/// in the wrong direction. Move within the existing residual allowance only.
/// A reverse pass handles a right neighbor already at its latest legal start.
fn finish_audio_row(clips: &mut [crate::Clip], tempo: &crate::TempoMap) -> Result<(), Invalid> {
    clips.sort_by_key(|clip| clip.start());
    for forward in [true, false] {
        for offset in 1..clips.len() {
            let index = if forward {
                offset
            } else {
                clips.len() - offset
            };
            let (left, right) = clips.split_at_mut(index);
            let left = &mut left[index - 1];
            let right = &mut right[0];
            let end = left.start() + left.duration();
            if end <= right.start() || end - right.start() > 2 {
                continue;
            }
            let nominal_end = i128::from(end)
                - i128::from(left.audio_edit().map_or(0, |e| e.placement_end_offset));
            let nominal_start = i128::from(right.start())
                - i128::from(right.audio_edit().map_or(0, |e| e.placement_start_offset));
            if nominal_end > nominal_start
                || crate::arrangement_occupancy::crossfade_covers(left, right, tempo)?
            {
                continue;
            }
            let (clip, candidate) = if forward {
                (right, end)
            } else {
                let start = right.start().saturating_sub(left.duration());
                (left, start)
            };
            if let Some(edit) = clip
                .edit
                .as_mut()
                .filter(|edit| edit.live_musical_start().is_some())
            {
                let duration = clip.duration;
                clip.start = std::sync::Arc::make_mut(edit)
                    .retain_moved_frame_span(candidate, duration, tempo)?;
                crate::audio_edit::project_clip(clip, tempo)?;
                if clip.duration != duration {
                    return Err(Invalid("rounded section placement changed sample length"));
                }
            }
        }
    }
    Ok(())
}

impl Project {
    pub fn arrangement_sections(&self) -> &[ArrangementSection] {
        &self.arrangement_sections
    }
    pub fn arrangement_section(&self, id: SectionId) -> Option<&ArrangementSection> {
        self.arrangement_sections
            .iter()
            .find(|section| section.id == id)
    }
    /// All Arrangement placements linked to the canonical Console `scene`.
    pub fn linked_sections_for_scene(
        &self,
        scene: crate::SceneId,
    ) -> impl Iterator<Item = &ArrangementSection> {
        self.arrangement_sections
            .iter()
            .filter(move |section| section.linked_scene == Some(scene))
    }
    /// Default beat length when placing `scene` onto the Arrangement Main track:
    /// longest active cell length in beats, or 4 bars (16 quarter notes) when empty.
    pub fn default_scene_placement_length(&self, scene: crate::SceneId) -> BeatTime {
        let mut longest = BeatTime::ZERO;
        for cell in self.session_cells().iter().filter(|c| c.scene() == scene) {
            let cell_beats = match cell.content() {
                crate::SessionCellContent::Midi(clip) if clip.active() => {
                    clip.source().source_length()
                }
                crate::SessionCellContent::Audio(clip) if clip.active() => {
                    let frames = clip.source_end().saturating_sub(clip.source_start());
                    self.tempo_map
                        .frame_to_beat(frames)
                        .unwrap_or(BeatTime::ZERO)
                }
                _ => BeatTime::ZERO,
            };
            if cell_beats > longest {
                longest = cell_beats;
            }
        }
        if longest > BeatTime::ZERO {
            longest
        } else {
            BeatTime::from_quarters(16).unwrap_or(BeatTime::from_raw(16_u64 << 32))
        }
    }
    /// True when `other` differs from `self` only in section markers and the
    /// ID allocator they advance. No playback input reads either, so a prepared
    /// audio graph for `self` also renders `other`. Every other field is compared
    /// by an exhaustive destructure: adding a project field must decide here.
    pub fn differs_only_in_arrangement_sections(&self, other: &Project) -> bool {
        let Project {
            aliases,
            native_sources,
            arrangement_sections: _,
            auto_first_section: _,
            arrangement_locators,
            mark_types,
            tuning,
            routing,
            audio_feeds,
            midi_routes,
            sidechains,
            device_output_routes,
            import_provenance,
            sample_rate,
            sample_rate_mode,
            next_id: _,
            assets,
            offline_assets,
            tracks,
            returns,
            session,
            loop_region,
            master_gain,
            main_devices,
            tempo_map,
            meter_map,
        } = self;
        *sample_rate == other.sample_rate
            && *sample_rate_mode == other.sample_rate_mode
            && master_gain.to_bits() == other.master_gain.to_bits()
            && *loop_region == other.loop_region
            && *tempo_map == other.tempo_map
            && *meter_map == other.meter_map
            && *tuning == other.tuning
            && *arrangement_locators == other.arrangement_locators
            && *mark_types == other.mark_types
            && *aliases == other.aliases
            && *native_sources == other.native_sources
            && *routing == other.routing
            && *audio_feeds == other.audio_feeds
            && *midi_routes == other.midi_routes
            && *sidechains == other.sidechains
            && *device_output_routes == other.device_output_routes
            && *import_provenance == other.import_provenance
            && *assets == other.assets
            && *offline_assets == other.offline_assets
            && *returns == other.returns
            && *session == other.session
            && *main_devices == other.main_devices
            && *tracks == other.tracks
    }
    pub fn preview_section_reorder(
        &self,
        section: SectionId,
        before: SectionId,
    ) -> Result<SectionReorderPreview, Invalid> {
        let source = self
            .arrangement_section(section)
            .ok_or(Invalid("arrangement section no longer exists"))?;
        let target = self
            .arrangement_section(before)
            .ok_or(Invalid("arrangement destination no longer exists"))?;
        let insertion = if section == before {
            source.start
        } else {
            target.start
        };
        self.preview_section_reorder_at(source, insertion)
    }
    /// Return canonical geometry for moving one section after another section.
    /// Insertion is at the target's original end, so it supports appending after
    /// the final marker and retains all intervening gaps under the cut/insert law.
    pub fn preview_section_reorder_after(
        &self,
        section: SectionId,
        after: SectionId,
    ) -> Result<SectionReorderPreview, Invalid> {
        let source = self
            .arrangement_section(section)
            .ok_or(Invalid("arrangement section no longer exists"))?;
        let target = self
            .arrangement_section(after)
            .ok_or(Invalid("arrangement destination no longer exists"))?;
        self.preview_section_reorder_at(source, target.end)
    }
    fn preview_section_reorder_at(
        &self,
        source: &ArrangementSection,
        insertion: BeatTime,
    ) -> Result<SectionReorderPreview, Invalid> {
        preview_reorder_at(
            source,
            insertion,
            &self.arrangement_sections,
            &self.tempo_map,
        )
    }
}
// Metadata-only composition also serves copy insertion; no project/PCM clone
// or audio preparation belongs in a pointer preview.
fn preview_reorder_at(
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
mod append;
pub(crate) mod auto_first;
mod clipboard;
mod color;
#[cfg(test)]
mod linked_scene_tests;
mod meter;
mod move_beyond_end;
mod reorder;
mod replace;
#[cfg(test)]
mod test_support;
pub use auto_first::{AutoFirstSection, AutoFirstSectionSnapshot};
pub use clipboard::SectionClipboard;
pub(crate) use reorder::base_value as gain_base_value;
use reorder::{reorder, reorder_after};

mod marker_move;
mod shared_boundary;
mod splice;
pub use splice::SectionSplicePreview;
impl Project {
    /// Lightweight section/tempo display projection. It does not compile audio,
    /// transfer source custody, or promise that later preparation will succeed.
    pub fn preview_arrangement_section_edit(
        &self,
        command: &Command,
    ) -> Result<SectionSplicePreview, Invalid> {
        let Some(command) = command.as_section() else {
            return Err(Invalid("command has no section splice preview"));
        };
        match command {
            SectionCommand::MoveArrangementSectionMarker { section, start } => {
                marker_move::preview(self, *section, *start)
            }
            SectionCommand::ResizeArrangementSectionMarker {
                section,
                edge,
                boundary,
            } => marker_move::preview_resize(self, *section, *edge, *boundary),
            SectionCommand::ResizeArrangementSection {
                section,
                edge,
                length,
            } => splice::preview_resize(self, *section, *edge, *length),
            SectionCommand::ResizeArrangementSectionBoundary {
                left,
                right,
                boundary,
                marker_only,
            } => shared_boundary::preview(self, *left, *right, *boundary, *marker_only),
            SectionCommand::ResizeArrangementSectionEdge {
                section,
                edge,
                boundary,
            } => splice::preview_isolated(self, *section, *edge, *boundary),
            SectionCommand::DeleteArrangementSection(section) => {
                splice::preview_delete(self, *section)
            }
            SectionCommand::DeleteArrangementTime { start, end } => {
                splice::preview_delete_time(self, *start, *end)
            }
            SectionCommand::DuplicateArrangementSection(section) => {
                splice::preview_duplicate(self, *section)
            }
            SectionCommand::DuplicateArrangementTime {
                start,
                end,
                name,
                color,
                gap_name,
                gap_color,
            } => clipboard::preview_duplicate_time(
                self, *start, *end, name, *color, gap_name, *gap_color,
            ),
            SectionCommand::InsertArrangementTime {
                start,
                length,
                name,
                color,
                gap_name,
                gap_color,
            } => clipboard::preview_insert_time(
                self, *start, *length, name, *color, gap_name, *gap_color,
            ),
            SectionCommand::DuplicateArrangementSectionAt {
                section,
                target,
                after,
            } => splice::preview_duplicate_at(self, *section, *target, *after),
            SectionCommand::AppendArrangementSectionCopy {
                section,
                start,
                gap_name,
                gap_color,
            } => append::preview(self, *section, *start, gap_name, *gap_color),
            SectionCommand::MoveArrangementSectionBeyondEnd {
                section,
                start,
                gap_name,
                gap_color,
            } => move_beyond_end::preview(self, *section, *start, gap_name, *gap_color),
            SectionCommand::ReplaceArrangementSection {
                source,
                target,
                copy,
            } => replace::preview(self, *source, *target, *copy),
            SectionCommand::PasteArrangementSection {
                clipboard,
                at,
                gap_name,
                gap_color,
            } => clipboard::preview(self, clipboard, *at, gap_name, *gap_color),
            SectionCommand::SplitArrangementSection { section, at } => {
                let (_, sections) = self.preview_section_split(*section, *at)?;
                Ok(SectionSplicePreview {
                    sections,
                    tempo_map: self.shared_tempo_map(),
                })
            }
            SectionCommand::MergeArrangementSections(selected) => {
                self.preview_section_merge(selected)
            }
            _ => Err(Invalid("command has no section splice preview")),
        }
    }
    /// Display-only clip layout for a structural section command, built once
    /// per submitted command. It applies the same candidate edit canonical
    /// history applies, without commit validation, history, audio preparation
    /// or source custody; the canonical result may still refuse or differ.
    pub fn preview_section_layout(&self, command: &Command) -> Result<Project, Invalid> {
        if !command.requires_section_publication() {
            return Err(Invalid("command has no section clip layout preview"));
        }
        let mut command = command.clone();
        let alias = crate::clip_alias_edit::Plan::capture(self, &mut command)?;
        let mut candidate = self.clone();
        candidate.apply(command)?;
        alias.finish(&mut candidate)?;
        Ok(candidate)
    }
    // Preview uses the same zero-ID convention as copied marker previews. The
    // fresh identity is allocated only by the canonical candidate, never input.
    fn preview_section_split(
        &self,
        section: SectionId,
        at: BeatTime,
    ) -> Result<(usize, Vec<ArrangementSection>), Invalid> {
        if self.arrangement_sections.len() >= MAX_ARRANGEMENT_SECTIONS {
            return Err(Invalid("arrangement section limit reached"));
        }
        let index = self
            .arrangement_sections
            .iter()
            .position(|s| s.id == section)
            .ok_or(Invalid("arrangement section no longer exists"))?;
        let source = &self.arrangement_sections[index];
        if at <= source.start || at >= source.end {
            return Err(Invalid(
                "edit cursor must be strictly inside a section to split",
            ));
        }
        self.tempo_map.beat_to_frame(at)?;
        let mut sections = Vec::new();
        sections
            .try_reserve_exact(self.arrangement_sections.len() + 1)
            .map_err(|_| Invalid("could not reserve section split"))?;
        sections.extend(self.arrangement_sections.iter().cloned());
        let mut right = source.clone();
        right.id = SectionId(0);
        right.start = at;
        right.color = color::split_color(self, section, at, source.color);
        sections[index].end = at;
        sections.insert(index + 1, right);
        validate(&sections, &self.tempo_map)?;
        Ok((index + 1, sections))
    }
    fn preview_section_merge(
        &self,
        selected: &[SectionId],
    ) -> Result<SectionSplicePreview, Invalid> {
        if selected.is_empty() || selected.len() > MAX_ARRANGEMENT_SECTIONS {
            return Err(Invalid("select at least two sections to merge"));
        }
        let mut ids = Vec::new();
        ids.try_reserve_exact(selected.len())
            .map_err(|_| Invalid("could not reserve section merge selection"))?;
        ids.extend_from_slice(selected);
        ids.sort_unstable();
        ids.dedup();
        let mut indices = self
            .arrangement_sections
            .iter()
            .enumerate()
            .filter_map(|(i, section)| ids.binary_search(&section.id).is_ok().then_some(i));
        let first = indices
            .next()
            .ok_or(Invalid("selected section no longer exists"))?;
        let (found, last) = indices.fold((1, first), |(count, _), i| (count + 1, i));
        if found != ids.len() {
            return Err(Invalid("selected section no longer exists"));
        }
        if found < 2 {
            return Err(Invalid("select at least two distinct sections to merge"));
        }
        let current = &self.arrangement_sections;
        let mut sections = Vec::new();
        sections
            .try_reserve_exact(current.len() - (last - first))
            .map_err(|_| Invalid("could not reserve merged sections"))?;
        sections.extend_from_slice(&current[..=first]);
        sections[first].end = current[last].end;
        sections.extend_from_slice(&current[last + 1..]);
        validate(&sections, &self.tempo_map)?;
        Ok(SectionSplicePreview {
            sections,
            tempo_map: self.shared_tempo_map(),
        })
    }
}
