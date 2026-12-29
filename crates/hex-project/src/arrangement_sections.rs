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
            // Touching samples can have overlapping nominal beats after a
            // translation. Each edge can absorb one frame of rounding, so
            // only a larger nominal overlap is impossible to reconcile.
            if nominal_end > nominal_start + 2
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
    /// the captured span including silence, otherwise the longest active cell
    /// length in beats, or 4 bars (16 quarter notes) when empty.
    pub fn default_scene_placement_length(&self, scene: crate::SceneId) -> BeatTime {
        if let Some(timeline) = self
            .scenes()
            .iter()
            .find(|row| row.id() == scene)
            .and_then(crate::Scene::timeline)
        {
            return timeline.length();
        }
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
            track_sounds,
            review_markers,
            arrangement_locators,
            tag_colors,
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
            target_gain_db,
            automation_write_style,
            groove_pool,
            metronome_settings,
            scene_metronome,
            parameter_reader: _,
            main_devices,
            main_out_device_count,
            main_processing_bypassed,
            main_mono,
            main_automation_mode,
            reference_track,
            tempo_map,
            meter_map,
        } = self;
        *sample_rate == other.sample_rate
            && *sample_rate_mode == other.sample_rate_mode
            && master_gain.to_bits() == other.master_gain.to_bits()
            && target_gain_db.map(f32::to_bits) == other.target_gain_db.map(f32::to_bits)
            && *automation_write_style == other.automation_write_style
            && groove_pool == &other.groove_pool
            && metronome_settings == &other.metronome_settings
            && scene_metronome == &other.scene_metronome
            && *loop_region == other.loop_region
            && *tempo_map == other.tempo_map
            && *meter_map == other.meter_map
            && *tuning == other.tuning
            && *track_sounds == other.track_sounds
            && *review_markers == other.review_markers
            && *arrangement_locators == other.arrangement_locators
            && *tag_colors == other.tag_colors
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
            && *main_out_device_count == other.main_out_device_count
            && *main_processing_bypassed == other.main_processing_bypassed
            && *main_mono == other.main_mono
            && *main_automation_mode == other.main_automation_mode
            && *reference_track == other.reference_track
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
mod apply;
pub(crate) use self::apply::apply;
use self::apply::preview_reorder_at;

mod append;
pub(crate) mod auto_first;
mod clipboard;
mod color;
mod group_mutes;
#[cfg(test)]
mod linked_scene_tests;
mod meter;
mod mixer_and_mutes;
mod move_beyond_end;
mod reorder;
mod replace;
mod scene_time;
#[cfg(test)]
mod test_support;
pub use auto_first::{AutoFirstSection, AutoFirstSectionSnapshot};
pub use clipboard::SectionClipboard;
pub(crate) use reorder::base_value as gain_base_value;
use reorder::{reorder, reorder_after};
pub use scene_time::{SceneTimeClipboard, SceneTimeEdit};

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
            SectionCommand::EditSceneTime(edit) => Ok(SectionSplicePreview {
                sections: scene_time::preview(self, edit)?,
                tempo_map: self.shared_tempo_map(),
            }),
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
        right.name = next_split_section_name(source, &sections);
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

/// When splitting an unlinked default `scene N` section, assign the next unused
/// `scene K` label so repeated splits do not all read `scene 1`. Authored names
/// and linked scene placements keep their existing label.
fn next_split_section_name(source: &ArrangementSection, existing: &[ArrangementSection]) -> String {
    if source.linked_scene.is_some() || parse_default_scene_number(&source.name).is_none() {
        return source.name.clone();
    }
    let mut next = 2u32;
    while existing
        .iter()
        .filter_map(|section| parse_default_scene_number(&section.name))
        .any(|number| number == next)
    {
        next = next.saturating_add(1);
    }
    format!("scene {next}")
}

fn parse_default_scene_number(name: &str) -> Option<u32> {
    let suffix = name.strip_prefix("scene ")?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    suffix.parse::<u32>().ok().filter(|&n| n >= 1)
}

#[cfg(test)]
mod split_name_tests {
    use super::*;
    use crate::{BeatTime, Command, Created, Editor};

    #[test]
    fn splitting_default_scene_numbers_right_half_sequentially() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::ArrangementSection(first) = editor
            .execute(Command::from(
                crate::SectionCommand::AddArrangementSection {
                    name: "scene 1".into(),
                    start: BeatTime::ZERO,
                    end: BeatTime::from_quarters(16).unwrap(),
                    color: ElementColor::Blue,
                },
            ))
            .unwrap()
        else {
            panic!("first section");
        };
        let Created::ArrangementSection(second) = editor
            .execute(Command::from(
                crate::SectionCommand::SplitArrangementSection {
                    section: first,
                    at: BeatTime::from_quarters(8).unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("second section");
        };
        let Created::ArrangementSection(third) = editor
            .execute(Command::from(
                crate::SectionCommand::SplitArrangementSection {
                    section: second,
                    at: BeatTime::from_quarters(12).unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("third section");
        };
        assert_eq!(
            editor.project().arrangement_section(first).unwrap().name(),
            "scene 1"
        );
        assert_eq!(
            editor.project().arrangement_section(second).unwrap().name(),
            "scene 2"
        );
        assert_eq!(
            editor.project().arrangement_section(third).unwrap().name(),
            "scene 3"
        );
    }

    #[test]
    fn splitting_authored_section_preserves_its_name() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::ArrangementSection(verse) = editor
            .execute(Command::from(
                crate::SectionCommand::AddArrangementSection {
                    name: "verse".into(),
                    start: BeatTime::ZERO,
                    end: BeatTime::from_quarters(16).unwrap(),
                    color: ElementColor::Blue,
                },
            ))
            .unwrap()
        else {
            panic!("verse section");
        };
        let Created::ArrangementSection(right) = editor
            .execute(Command::from(
                crate::SectionCommand::SplitArrangementSection {
                    section: verse,
                    at: BeatTime::from_quarters(8).unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("split right");
        };
        assert_eq!(
            editor.project().arrangement_section(right).unwrap().name(),
            "verse"
        );
    }
}
