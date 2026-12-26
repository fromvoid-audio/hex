//! Ableton Live-style song-wide Arrangement time commands (`Cmd+Shift+X/C/V/D/Delete`
//! and `Cmd+I`) that operate across all tracks, tempo, meter, gain, locators and
//! device automation, creating new sections for pasted, duplicated or inserted chunks.
use super::*;

impl EditorView {
    /// A frame inside a time selection can represent an exact section seam.
    /// Recover that beat before a splice can split off a sub-frame marker.
    pub(super) fn section_beat_at_frame(
        project: &hex_project::Project,
        frame: u64,
    ) -> Option<BeatTime> {
        let tempo = project.tempo_map();
        let beat = tempo.frame_to_beat(frame).ok()?;
        let sections = project.arrangement_sections();
        let next = sections.partition_point(|section| section.start() <= beat);
        let edge = sections[next.saturating_sub(1)..]
            .iter()
            .take(2)
            .flat_map(|section| [section.start(), section.end()])
            .filter(|edge| tempo.beat_to_frame(*edge).ok() == Some(frame))
            .min_by_key(|edge| edge.raw().abs_diff(beat.raw()));
        Some(edge.unwrap_or(beat))
    }

    /// Resolve the active time interval in beats from either the current
    /// Arrangement time selection (on any track or Main lane) or a single
    /// selected Main section.
    fn arrangement_time_selection_beats(&self) -> Option<(BeatTime, BeatTime)> {
        let state = self.state.as_ref()?;
        if let Some(selection) = self.interaction.time_selection {
            let start_frame = selection.anchor_frame.min(selection.end_frame);
            let end_frame = selection.anchor_frame.max(selection.end_frame);
            if start_frame < end_frame {
                let start = Self::section_beat_at_frame(&state.project, start_frame)?;
                let end = Self::section_beat_at_frame(&state.project, end_frame)?;
                if start < end {
                    return Some((start, end));
                }
            }
        }
        if self.device_panel.main_selected == Some(self.project_generation)
            && self.timeline_nav.sections.selection.len() <= 1
            && let Some(id) = self.timeline_nav.sections.selected
            && let Some(section) = state.project.arrangement_section(id)
        {
            return Some((section.start(), section.end()));
        }
        None
    }

    /// Resolve the target insertion beat for song-wide Paste Time.
    fn arrangement_time_paste_target_beat(&self) -> Option<BeatTime> {
        let state = self.state.as_ref()?;
        if let Some(selection) = self.interaction.time_selection {
            let start_frame = selection.anchor_frame.min(selection.end_frame);
            let end_frame = selection.anchor_frame.max(selection.end_frame);
            if start_frame < end_frame {
                return Self::section_beat_at_frame(&state.project, start_frame);
            }
        }
        if self.device_panel.main_selected == Some(self.project_generation)
            && let Some(cursor) = self.timeline_nav.sections.cursor.filter(|cursor| {
                cursor.generation == self.project_generation && cursor.revision == state.revision
            })
        {
            return Some(cursor.beat);
        }
        if let Some(cursor) = self
            .interaction
            .edit_cursor
            .filter(|cursor| cursor.generation == self.project_generation)
            && let Some(beat) = Self::section_beat_at_frame(&state.project, cursor.frame)
        {
            return Some(beat);
        }
        if self.device_panel.main_selected == Some(self.project_generation)
            && let Some(id) = self.timeline_nav.sections.selected
            && let Some(section) = state.project.arrangement_section(id)
        {
            return Some(section.start());
        }
        self.timeline_nav
            .sections
            .cursor
            .filter(|cursor| {
                cursor.generation == self.project_generation && cursor.revision == state.revision
            })
            .map(|cursor| cursor.beat)
    }

    fn arrangement_time_commands_focused(&self, window: &Window) -> bool {
        self.mode == EditorMode::Arrangement
            && self.focus.is_focused(window)
            && !self.midi_editor.focus.is_focused(window)
            && !self.audio_detail.focus.is_focused(window)
    }

    fn capture_arrangement_time_clipboard(
        project: &hex_project::Project,
        start: BeatTime,
        end: BeatTime,
    ) -> Result<hex_project::SectionClipboard, hex_project::Invalid> {
        if let Some(exact) = project
            .arrangement_sections()
            .iter()
            .find(|section| section.start() == start && section.end() == end)
        {
            return project.capture_arrangement_section(exact.id());
        }
        let (name, color) = section_appearance::new_marker(project);
        project.capture_arrangement_time(start, end, name, color)
    }

    /// Pick section appearance for a newly created time chunk and, if `at`
    /// lies past the final existing section, a distinct appearance for the
    /// intervening gap marker.
    fn next_time_chunk_markers(
        project: &hex_project::Project,
        at: BeatTime,
    ) -> ((String, ElementColor), (String, ElementColor)) {
        let last_end = project
            .arrangement_sections()
            .last()
            .map(|section| section.end())
            .unwrap_or(BeatTime::ZERO);
        let (first_name, first_color) = section_appearance::new_marker(project);
        if at <= last_end {
            return ((first_name.clone(), first_color), (first_name, first_color));
        }
        let second_number = (1..=hex_project::MAX_ARRANGEMENT_SECTIONS + 2)
            .find(|n| {
                let candidate = format!("scene {n}");
                candidate != first_name
                    && !project
                        .arrangement_sections()
                        .iter()
                        .any(|s| s.name() == candidate)
            })
            .unwrap_or(hex_project::MAX_ARRANGEMENT_SECTIONS + 2);
        let second_color = ElementColor::TRACK_CHOICES
            .iter()
            .copied()
            .find(|&choice| choice != first_color)
            .unwrap_or(first_color);
        (
            (format!("scene {second_number}"), second_color),
            (first_name, first_color),
        )
    }

    /// `Cmd+Shift+C`: Copy Time across all tracks, tempo, meter, gain,
    /// locators and device automation into the song-time clipboard.
    pub(in crate::editor) fn copy_arrangement_time(&mut self, window: &Window) -> bool {
        if !self.arrangement_time_commands_focused(window) {
            return false;
        }
        if !self.sections_available() || self.timeline_nav.sections.held() {
            self.error = Some("finish the current edit before copying time".into());
            return true;
        }
        let Some((start, end)) = self.arrangement_time_selection_beats() else {
            self.error = Some("select a time range or scene to copy time".into());
            return true;
        };
        let Some(state) = self.state.as_ref() else {
            return true;
        };
        match Self::capture_arrangement_time_clipboard(&state.project, start, end) {
            Ok(captured) => {
                self.timeline_nav.sections.copied_scenes = None;
                self.timeline_nav.sections.clipboard = Some(clipboard::Captured {
                    generation: self.project_generation,
                    clipboard: Arc::new(captured),
                });
                self.error = None;
                self.status = "time copied".into();
            }
            Err(error) => {
                self.error = Some(error.to_string().into());
            }
        }
        true
    }

    /// `Cmd+Shift+X`: Cut Time across all tracks, closing the gap and
    /// committing the captured chunk to the song-time clipboard on ack.
    pub(in crate::editor) fn cut_arrangement_time(&mut self, window: &Window) -> bool {
        if !self.arrangement_time_commands_focused(window) {
            return false;
        }
        if !self.sections_available() || self.timeline_nav.sections.held() {
            self.error = Some("finish the current edit before cutting time".into());
            return true;
        }
        let Some((start, end)) = self.arrangement_time_selection_beats() else {
            self.error = Some("select a time range or scene to cut time".into());
            return true;
        };
        let Some(state) = self.state.as_ref() else {
            return true;
        };
        let captured = match Self::capture_arrangement_time_clipboard(&state.project, start, end) {
            Ok(captured) => clipboard::Captured {
                generation: self.project_generation,
                clipboard: Arc::new(captured),
            },
            Err(error) => {
                self.error = Some(error.to_string().into());
                return true;
            }
        };
        self.error = None;
        self.section_metadata(Command::from(
            hex_project::SectionCommand::DeleteArrangementTime { start, end },
        ));
        if let Some(pending) = self.timeline_nav.sections.pending.as_mut()
            && matches!(
                pending.command.as_section(),
                Some(hex_project::SectionCommand::DeleteArrangementTime { start: s, end: e })
                    if *s == start && *e == end
            )
        {
            pending.cut_clipboard = Some(captured);
            pending.cut_cursor = Some(start);
        }
        true
    }

    /// `Cmd+Shift+V`: Paste Time song-wide at the active cursor or selection
    /// start, rippling later content right and creating a new section for the
    /// pasted chunk. Returns `false` when no song-time chunk has been copied so
    /// per-track ripple insert remains reachable.
    pub(in crate::editor) fn paste_arrangement_time(&mut self, window: &Window) -> bool {
        if !self.arrangement_time_commands_focused(window) {
            return false;
        }
        let Some(captured) = self
            .timeline_nav
            .sections
            .clipboard
            .as_ref()
            .filter(|captured| captured.generation == self.project_generation)
            .cloned()
        else {
            return false;
        };
        if !self.sections_available() || self.timeline_nav.sections.held() {
            self.error = Some("finish the current edit before pasting time".into());
            return true;
        }
        let Some(at) = self.arrangement_time_paste_target_beat() else {
            self.error = Some("place the edit cursor or select time to paste time".into());
            return true;
        };
        let Some(state) = self.state.as_ref() else {
            return true;
        };
        let (gap_name, gap_color) = section_appearance::new_marker(&state.project);
        let command = Command::from(hex_project::SectionCommand::PasteArrangementSection {
            clipboard: Arc::clone(&captured.clipboard),
            at,
            gap_name,
            gap_color,
        });
        self.error = None;
        self.section_metadata(command);
        true
    }

    /// `Cmd+Shift+D`: Duplicate Time song-wide immediately after the selected
    /// interval, rippling later content right and creating a new section for
    /// the duplicated chunk.
    pub(in crate::editor) fn duplicate_arrangement_time(&mut self, window: &Window) -> bool {
        if !self.arrangement_time_commands_focused(window) {
            return false;
        }
        if !self.sections_available() || self.timeline_nav.sections.held() {
            self.error = Some("finish the current edit before duplicating time".into());
            return true;
        }
        let Some((start, end)) = self.arrangement_time_selection_beats() else {
            self.error = Some("select a time range or scene to duplicate time".into());
            return true;
        };
        self.duplicate_time_span(start, end);
        true
    }

    pub(super) fn duplicate_time_span(&mut self, start: BeatTime, end: BeatTime) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let ((name, color), (gap_name, gap_color)) =
            Self::next_time_chunk_markers(&state.project, end);
        self.error = None;
        self.section_metadata(Command::from(
            hex_project::SectionCommand::DuplicateArrangementTime {
                start,
                end,
                name,
                color,
                gap_name,
                gap_color,
            },
        ));
    }

    /// `Cmd+Shift+Delete` / `Cmd+Shift+Backspace`: Delete Time song-wide and
    /// close the gap across all tracks and sections.
    pub(in crate::editor) fn delete_arrangement_time(&mut self, window: &Window) -> bool {
        if !self.arrangement_time_commands_focused(window) {
            return false;
        }
        if !self.sections_available() || self.timeline_nav.sections.held() {
            self.error = Some("finish the current edit before deleting time".into());
            return true;
        }
        let Some((start, end)) = self.arrangement_time_selection_beats() else {
            self.error = Some("select a time range or scene to delete time".into());
            return true;
        };
        self.error = None;
        self.section_metadata(Command::from(
            hex_project::SectionCommand::DeleteArrangementTime { start, end },
        ));
        true
    }

    /// Whether `Cmd+I` has a focused Arrangement time or section range to
    /// insert silence into; otherwise the keystroke propagates to Arrangement
    /// review-marker placement at the audible playhead.
    pub(in crate::editor) fn has_arrangement_time_selection(&self, window: &Window) -> bool {
        self.arrangement_time_commands_focused(window)
            && self.arrangement_time_selection_beats().is_some()
    }

    /// `Cmd+I`: Insert Silence / Time song-wide for the selected time span,
    /// rippling later content right and creating a new section for the inserted
    /// chunk.
    pub(in crate::editor) fn insert_arrangement_time(&mut self, window: &Window) -> bool {
        if !self.arrangement_time_commands_focused(window) {
            return false;
        }
        if !self.sections_available() || self.timeline_nav.sections.held() {
            self.error = Some("finish the current edit before inserting time".into());
            return true;
        }
        let Some((start, end)) = self.arrangement_time_selection_beats() else {
            self.error = Some("select a time range to insert silence".into());
            return true;
        };
        let length = BeatTime::from_raw(end.raw().saturating_sub(start.raw()));
        if length == BeatTime::ZERO {
            self.error = Some("select a longer time range to insert silence".into());
            return true;
        }
        let Some(state) = self.state.as_ref() else {
            return true;
        };
        let ((name, color), (gap_name, gap_color)) =
            Self::next_time_chunk_markers(&state.project, start);
        self.error = None;
        self.section_metadata(Command::from(
            hex_project::SectionCommand::InsertArrangementTime {
                start,
                length,
                name,
                color,
                gap_name,
                gap_color,
            },
        ));
        true
    }
}
