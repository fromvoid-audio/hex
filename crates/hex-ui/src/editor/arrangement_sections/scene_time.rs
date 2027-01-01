//! Clip shortcuts and dragging for a range drawn on Main, which holds scenes
//! and no tracks. Duplicate and delete take the music along; the other edits
//! change the scenes alone. The project decides what happens to the scenes; this
//! module picks the span, keeps the copied scenes and moves the range with the
//! result.
use super::*;
use hex_project::{SceneTimeClipboard, SceneTimeEdit, SectionCommand};

#[derive(Clone)]
pub(super) struct CopiedScenes {
    pub(super) generation: u64,
    pub(super) scenes: Arc<SceneTimeClipboard>,
}

/// Where the range belongs after an edit, if the edit places scenes.
pub(super) fn placed_span(command: &Command) -> Option<(BeatTime, BeatTime)> {
    let (start, length) = match command.as_section()? {
        SectionCommand::DuplicateArrangementTime { start, end, .. } => {
            (*end, end.raw().checked_sub(start.raw())?)
        }
        SectionCommand::EditSceneTime(SceneTimeEdit::Move { start, end, to }) => {
            (*to, end.raw().checked_sub(start.raw())?)
        }
        SectionCommand::EditSceneTime(SceneTimeEdit::Paste { copied, at }) => {
            (*at, copied.length().raw())
        }
        _ => return None,
    };
    Some((start, BeatTime::from_raw(start.raw().checked_add(length)?)))
}

pub(super) fn is_copy(command: &Command) -> bool {
    matches!(
        command.as_section(),
        Some(SectionCommand::EditSceneTime(SceneTimeEdit::Paste { .. }))
    )
}

fn scene_time_command(edit: SceneTimeEdit) -> Command {
    Command::from(SectionCommand::EditSceneTime(edit))
}

impl EditorView {
    fn scene_time_beats(&self) -> Option<(BeatTime, BeatTime)> {
        let (start, end) = self.scene_time_range()?;
        let project = &self.state.as_ref()?.project;
        let start = Self::section_beat_at_frame(project, start)?;
        let end = Self::section_beat_at_frame(project, end)?;
        (start < end).then_some((start, end))
    }

    /// The scene range that a clip shortcut acts on.
    fn focused_scene_time(&self, window: &Window) -> Option<(BeatTime, BeatTime)> {
        if self.mode != EditorMode::Arrangement
            || !self.focus.is_focused(window)
            || self.midi_editor.focus.is_focused(window)
        {
            return None;
        }
        self.scene_time_beats()
    }

    fn scene_time_ready(&mut self) -> bool {
        let ready = self.sections_available() && !self.timeline_nav.sections.held();
        if !ready {
            self.error = Some(SECTION_BUSY.into());
        }
        ready
    }

    fn copied_scene_time(
        &mut self,
        start: BeatTime,
        end: BeatTime,
    ) -> Option<Arc<SceneTimeClipboard>> {
        match self.state.as_ref()?.project.copy_scene_time(start, end) {
            Ok(copied) => Some(Arc::new(copied)),
            Err(error) => {
                self.error = Some(error.to_string().into());
                None
            }
        }
    }

    /// Each shortcut returns true when the scene range owns it, including refusals.
    pub(super) fn copy_scene_time(&mut self, cut: bool, window: &Window) -> bool {
        let Some((start, end)) = self.focused_scene_time(window) else {
            return false;
        };
        if !self.scene_time_ready() {
            return true;
        }
        let Some(scenes) = self.copied_scene_time(start, end) else {
            return true;
        };
        self.error = None;
        self.timeline_nav.sections.copied_scenes = Some(CopiedScenes {
            generation: self.project_generation,
            scenes,
        });
        if cut {
            self.section_metadata(scene_time_command(SceneTimeEdit::Clear { start, end }));
        } else {
            self.status = "scenes copied".into();
        }
        true
    }

    /// Pastes at the range start, or at the cursor in the scene lane.
    pub(super) fn paste_scene_time(&mut self, window: &Window) -> bool {
        let Some(copied) = self
            .timeline_nav
            .sections
            .copied_scenes
            .as_ref()
            .filter(|copied| copied.generation == self.project_generation)
        else {
            return false;
        };
        let copied = Arc::clone(&copied.scenes);
        let at = match self.focused_scene_time(window) {
            Some((start, _)) => start,
            None if self.section_has_focus(window) => {
                let revision = self.state.as_ref().map(|state| state.revision);
                let Some(cursor) = self.timeline_nav.sections.cursor.filter(|cursor| {
                    cursor.generation == self.project_generation
                        && Some(cursor.revision) == revision
                }) else {
                    self.error = Some("click the scene lane to place the paste cursor".into());
                    return true;
                };
                cursor.beat
            }
            None => return false,
        };
        if self.scene_time_ready() {
            self.error = None;
            self.section_metadata(scene_time_command(SceneTimeEdit::Paste { copied, at }));
        }
        true
    }

    pub(super) fn delete_scene_time(&mut self, window: &Window) -> bool {
        let Some((start, end)) = self.focused_scene_time(window) else {
            return false;
        };
        if self.scene_time_ready() {
            self.error = None;
            self.section_metadata(Command::from(SectionCommand::DeleteArrangementTime {
                start,
                end,
            }));
        }
        true
    }

    pub(super) fn split_scene_time(&mut self, window: &Window) -> bool {
        let Some((start, end)) = self.focused_scene_time(window) else {
            return false;
        };
        if self.scene_time_ready() {
            self.error = None;
            self.section_metadata(scene_time_command(SceneTimeEdit::Split { start, end }));
        }
        true
    }

    /// Repeats the scenes and their music directly after the range. A repeat
    /// pressed while the last copy is still being applied continues from it.
    pub(super) fn duplicate_scene_time(&mut self, window: &Window) -> bool {
        let Some((start, end)) = self.focused_scene_time(window) else {
            return false;
        };
        let sections = &self.timeline_nav.sections;
        let applying = sections.pending.as_ref().filter(|pending| {
            sections.queued.is_none()
                && pending.selection_intent_epoch == self.interaction.selection_intent_epoch
        });
        let next = applying.and_then(|pending| {
            matches!(
                pending.command.as_section(),
                Some(SectionCommand::DuplicateArrangementTime { .. })
            )
            .then(|| placed_span(&pending.command))?
        });
        if next.is_some() || self.scene_time_ready() {
            let (start, end) = next.unwrap_or((start, end));
            // The copy's range leaves no track selected. Deselect now, so a
            // selected row does not change again when the edit completes.
            if let Some(range) = self.interaction.time_selection {
                self.enter_scene_range(range);
            }
            self.duplicate_time_span(start, end);
        }
        true
    }

    /// The range under a press on its visible handle, along the scene headers.
    pub(super) fn scene_time_grab(&self, x: f32, y: f32) -> Option<(BeatTime, BeatTime)> {
        let [left, top, width, height] = self.section_layout()?;
        if !(top..top + height.min(CLIP_NAME_HEIGHT)).contains(&y) {
            return None;
        }
        let (start, end) = self.scene_time_range()?;
        let viewport = self.visible_viewport(self.state.as_ref()?.timeline_frames);
        let frame = crate::editor::seek::pointer_to_frame(x, left, width, viewport)?;
        (start..end)
            .contains(&frame)
            .then(|| self.scene_time_beats())?
    }

    /// The edit a drag of the range asks for at `beat`.
    pub(super) fn scene_time_drag_command(
        &self,
        (start, end): (BeatTime, BeatTime),
        anchor: BeatTime,
        beat: BeatTime,
        copy: bool,
    ) -> Result<Option<Command>, hex_project::Invalid> {
        // The start stops at the beginning of the song.
        let to =
            (i128::from(start.raw()) + i128::from(beat.raw()) - i128::from(anchor.raw())).max(0);
        let to = u64::try_from(to)
            .map(BeatTime::from_raw)
            .map_err(|_| hex_project::Invalid("scene end overflow"))?;
        let Some(state) = self.state.as_ref().filter(|_| to != start) else {
            return Ok(None);
        };
        let edit = if copy {
            SceneTimeEdit::Paste {
                copied: Arc::new(state.project.copy_scene_time(start, end)?),
                at: to,
            }
        } else {
            SceneTimeEdit::Move { start, end, to }
        };
        Ok(Some(scene_time_command(edit)))
    }

    fn scene_time_frames(project: &hex_project::Project, command: &Command) -> Option<(u64, u64)> {
        let (start, end) = placed_span(command)?;
        let tempo = project.tempo_map();
        Some((
            tempo.beat_to_frame(start).ok()?,
            tempo.beat_to_frame(end).ok()?,
        ))
    }

    /// The range shown while a drag or its edit is still in flight.
    pub(in crate::editor) fn scene_time_preview(&self) -> Option<(u64, u64)> {
        self.scene_time_range()?;
        let sections = &self.timeline_nav.sections;
        let command = if let Some(gesture) = &sections.gesture {
            gesture.command.as_ref()
        } else {
            sections
                .queued
                .as_ref()
                .map(|queued| &queued.command)
                .or_else(|| {
                    let pending = sections.pending.as_ref()?;
                    (pending.selection_intent_epoch == self.interaction.selection_intent_epoch)
                        .then_some(&pending.command)
                })
        }?;
        Self::scene_time_frames(&self.arrangement_timeline_state()?.project, command)
    }

    /// The range follows the scenes that a finished edit placed.
    pub(super) fn follow_placed_scenes(&mut self, event: &Event) {
        if event.error.is_some() || event.project_replaced {
            return;
        }
        let Some(pending) = self
            .timeline_nav
            .sections
            .pending
            .as_ref()
            .filter(|pending| {
                pending.selection_intent_epoch == self.interaction.selection_intent_epoch
            })
        else {
            return;
        };
        if !matches!(
            pending.command.as_section(),
            Some(SectionCommand::EditSceneTime(_))
        ) {
            return;
        }
        let Some((start, end)) = Self::scene_time_frames(&event.state.project, &pending.command)
        else {
            return;
        };
        self.retire_section_pointer_context_for_range();
        self.enter_scene_range(crate::editor::time_selection::TimeSelection {
            anchor_track: None,
            end_track: None,
            anchor_frame: start,
            end_frame: end,
        });
    }
}
