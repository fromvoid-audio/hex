//! Bounded snapshot history, staging, and Undo/Redo editor state on control.
mod action;
mod audio_cells;
mod batch;
pub use audio_cells::CapturedAudioCell;
pub use batch::CapturedMidiCell;
#[cfg(test)]
mod overdub_tests;
mod scope;
#[cfg(test)]
mod section_history_tests;
mod staging;
#[cfg(test)]
mod tests;
mod undo_redo;

use self::action::Action;
use self::scope::{
    CommandValidationScope, arrangement_audio_clips_changed, command_validation_scope,
    is_pure_mixer_noop, midi_notes_changed, needs_history_normalization, pure_mixer_changed,
    track_mixer_automation_changed,
};
use crate::{Command, Created, Invalid, Project};
use std::collections::VecDeque;
use std::sync::Arc;

/// Bounded snapshot history on the control thread. Oldest edits expire at capacity.
/// IDs never rewind across undo, redo or branching, so stale references stay stale.
struct HistoryEntry {
    action: Action,
    // The single undo edge created by a progressive new-track drop.
    track_import: Option<u64>,
    project: Arc<Project>,
    midi_effect: Option<crate::MidiHistoryEffect>,
    // Structural intent can affect only markers in an empty arrangement.
    // Snapshot audio differences cannot recover the required publication law.
    section_publication: bool,
    // Ephemeral history-edge custody, never saved project state. Both directions
    // replace baked/live source ownership under the stopped Arrangement gate.
    stopped_bounce: bool,
}

/// Original single-command removal on either side of the history cursor.
/// Undo restores the removed content. Redo removes it again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryRemoval {
    Track,
    Tracks,
    Device,
}

/// A rate-changing edge uses the exact same bounded history stacks as edits.
pub enum SampleRateHistoryAction {
    Apply {
        rate: u32,
        mode: crate::SampleRateMode,
    },
    Undo,
    Redo,
}

/// One validated edit and its reserved history step. It can outlive the
/// Editor borrow while an external owner prepares or applies the candidate.
/// Dropping it leaves the authored project and history unchanged.
#[must_use]
pub struct StagedProjectEdit {
    action: Action,
    editor_identity: Arc<()>,
    history_revision: u64,
    project: Arc<Project>,
    created: Created,
    changed: bool,
    midi_effect: Option<crate::MidiHistoryEffect>,
    section_publication: bool,
    stopped_bounce: bool,
}

impl StagedProjectEdit {
    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn project_arc(&self) -> Arc<Project> {
        Arc::clone(&self.project)
    }

    pub fn changed(&self) -> bool {
        self.changed
    }
}

/// One exact Undo or Redo target and its reserved history transfer. Dropping
/// it leaves the canonical project and both history stacks unchanged.
#[must_use]
pub struct StagedProjectHistory {
    editor_identity: Arc<()>,
    history_revision: u64,
    project: Arc<Project>,
    redo: bool,
}

impl StagedProjectHistory {
    /// Direction of the exact transition awaiting its external acknowledgement.
    pub fn is_redo(&self) -> bool {
        self.redo
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn project_arc(&self) -> Arc<Project> {
        Arc::clone(&self.project)
    }
}

enum TrackImportPosition {
    Pending(std::sync::Weak<Project>),
    Committed,
    // The import is older than every retained snapshot. Later parts must
    // extend all of them, including redo, without creating a new undo step.
    Evicted,
}

pub struct Editor {
    default_track: Option<Arc<crate::TrackTemplate>>,
    import_group: Option<u64>,
    // Drop-time position for the one active progressive import. A weak marker
    // cannot retain an expired history snapshot or pin a canceled project.
    track_import_start: Option<(u64, TrackImportPosition)>,
    project: Arc<Project>,
    undo: VecDeque<HistoryEntry>,
    redo: Vec<HistoryEntry>,
    capacity: usize,
    identity: Arc<()>,
    history_revision: u64,
}
impl Editor {
    /// Change the creation preference without editing existing tracks or history.
    pub fn set_default_track_template(&mut self, template: Option<Arc<crate::TrackTemplate>>) {
        self.default_track = template.filter(|t| !t.units().is_empty());
    }

    /// Change the project's automation write style. It is a saved preference, not
    /// an edit: no Undo step is added, Redo is kept, and every retained snapshot
    /// takes the new style so moving through history never switches it back.
    /// Callers must not hold a staged edit or history edge across this call.
    /// Returns whether the style changed.
    pub fn set_automation_write_style(&mut self, style: crate::AutomationWriteStyle) -> bool {
        if self.project.automation_write_style == style {
            return false;
        }
        self.update_preference(|project| project.automation_write_style = style);
        true
    }

    /// Share a finished capture across history without adding an Undo step.
    /// Call only between staged edits, just like the automation write style.
    pub fn set_scene_metronome(&mut self, scene: crate::SceneMetronome) -> bool {
        if self.project.scene_metronome() == Some(&scene) {
            return false;
        }
        self.update_preference(|project| {
            if scene.selected() {
                project.metronome_settings.sound = crate::MetronomeSound::Custom;
            } else if project.metronome_settings.sound == crate::MetronomeSound::Custom {
                project.metronome_settings.sound = crate::MetronomeSound::Wood;
            }
            project.scene_metronome = Some(scene.clone());
        });
        true
    }

    /// Commit the sound and level together without disturbing Undo or Redo.
    pub fn set_metronome_settings(
        &mut self,
        settings: crate::MetronomeSettings,
    ) -> Result<bool, crate::Invalid> {
        if self.project.metronome_settings == settings {
            return Ok(false);
        }
        let custom = settings.sound == crate::MetronomeSound::Custom;
        if custom && self.project.scene_metronome.is_none() {
            return Err(crate::Invalid("set a metronome scene first"));
        }
        self.update_preference(|project| {
            project.metronome_settings = settings;
            if let Some(scene) = &mut project.scene_metronome {
                *scene = scene.with_selected(custom);
            }
        });
        Ok(true)
    }

    fn update_preference(&mut self, apply: impl Fn(&mut Project)) {
        let snapshots = std::iter::once(&mut self.project)
            .chain(self.undo.iter_mut().map(|entry| &mut entry.project))
            .chain(self.redo.iter_mut().map(|entry| &mut entry.project));
        for project in snapshots {
            // An unfinished import finds its start by snapshot identity.
            let import_start = match &mut self.track_import_start {
                Some((_, TrackImportPosition::Pending(start)))
                    if std::ptr::eq(start.as_ptr(), Arc::as_ptr(project)) =>
                {
                    Some(start)
                }
                _ => None,
            };
            apply(Arc::make_mut(project));
            if let Some(start) = import_start {
                *start = Arc::downgrade(project);
            }
        }
    }

    /// Frozen control-side locations used to stage media before admitting a new track.
    pub fn default_track_with_originals(&self) -> Option<&Arc<crate::TrackTemplate>> {
        self.default_track
            .as_ref()
            .filter(|t| t.has_bound_originals())
    }

    fn apply_edit(&self, candidate: &mut Project, command: Command) -> Result<Created, Invalid> {
        use crate::TrackCommand;
        let inner = command.unwrap_auto_group_color();
        if self.default_track.is_none()
            || matches!(
                inner.as_track(),
                Some(
                    TrackCommand::DuplicateTracks { .. }
                        | TrackCommand::PasteTracks { .. }
                        | TrackCommand::AddTakeLane { .. }
                )
            )
            || matches!(
                inner.as_clip(),
                Some(crate::ClipCommand::CommitArrangementBounce { .. })
            )
        {
            return candidate.apply(command);
        }
        let first = candidate.next_id;
        let count = candidate.tracks().len();
        let result = candidate.apply(command)?;
        if candidate.tracks().len() > count {
            self.initialize_new_tracks(candidate, first)?;
        }
        Ok(result)
    }

    fn initialize_new_tracks(&self, candidate: &mut Project, first: u64) -> Result<(), Invalid> {
        if let Some(template) = &self.default_track {
            for index in 0..candidate.tracks().len() {
                let row = &candidate.tracks()[index];
                if row.id().value() >= first && !row.is_group() {
                    template.apply_to_candidate(candidate, row.id())?;
                }
            }
        }
        Ok(())
    }

    /// Start history for an already validated project, including retained source
    /// paths. Subsequent edits validate source and receiver bindings before commit.
    pub fn new(project: Project, capacity: usize) -> Result<Self, Invalid> {
        if !(1..=128).contains(&capacity) {
            return Err(Invalid("history capacity must be 1..128"));
        }
        Ok(Self::with_shared_project(Arc::new(project), capacity))
    }

    fn with_shared_project(project: Arc<Project>, capacity: usize) -> Self {
        Self {
            default_track: None,
            project,
            undo: VecDeque::new(),
            redo: Vec::new(),
            capacity,
            identity: Arc::new(()),
            history_revision: 0,
            import_group: None,
            track_import_start: None,
        }
    }
    /// Reserve the drop's position relative to subsequent independent edits.
    /// No history entry is visible until the first track is prepared and committed.
    pub fn begin_track_import(&mut self, group: u64) {
        if self
            .track_import_start
            .as_ref()
            .is_none_or(|(id, _)| *id != group)
        {
            self.track_import_start = Some((
                group,
                TrackImportPosition::Pending(Arc::downgrade(&self.project)),
            ));
        }
    }

    pub fn project(&self) -> &Project {
        &self.project
    }
    /// Immutable shared handle to the current canonical project without deep cloning.
    pub fn project_arc(&self) -> Arc<Project> {
        Arc::clone(&self.project)
    }
    /// Monotonic history revision incremented on every committed edit, undo, or redo.
    pub fn history_revision(&self) -> u64 {
        self.history_revision
    }
    /// Describe the next undo or redo edge. A successful transition transfers
    /// the same intent to the opposite stack. Empty history has no description.
    pub fn next_history_description(&self, redo: bool) -> Option<String> {
        let edge = if redo {
            self.redo.last()
        } else {
            self.undo.back()
        }?;
        Some(edge.action.describe())
    }

    /// Bounded descriptions for every entry currently in the Undo stack
    /// (oldest to newest) and Redo stack (next redo first).
    pub fn history_descriptions(&self) -> (Vec<String>, Vec<String>) {
        let undo = self
            .undo
            .iter()
            .map(|edge| edge.action.describe())
            .collect();
        let redo = self
            .redo
            .iter()
            .rev()
            .map(|edge| edge.action.describe())
            .collect();
        (undo, redo)
    }

    /// Identify an explicit removal without inferring it from a change in
    /// inventory, which can also be part of an import or a compound edit.
    pub fn next_history_removal(&self, redo: bool) -> Option<HistoryRemoval> {
        let edge = if redo {
            self.redo.last()
        } else {
            self.undo.back()
        }?;
        match edge.action {
            Action::Removal(removal) => Some(removal),
            _ => None,
        }
    }

    /// Whether the newest edit split clips.
    pub fn next_undo_is_clip_split(&self) -> bool {
        self.undo
            .back()
            .is_some_and(|edge| edge.action.is_clip_split())
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    /// Inspect the actual next global history edge without cloning or consuming it.
    /// The target is borrowed before ID and recording-epoch normalization; callers
    /// must classify again inside the prepared transition before committing.
    pub fn inspect_history<T>(
        &self,
        redo: bool,
        inspect: impl FnOnce(&Project, &Project) -> T,
    ) -> Option<T> {
        let target = if redo {
            self.redo.last()
        } else {
            self.undo.back()
        }?;
        Some(inspect(&self.project, &target.project))
    }

    /// In-place bake edges replace live/baked voice custody in both directions.
    /// This control-only history annotation is not serialized with the project.
    pub fn next_history_requires_stopped_bounce(&self, redo: bool) -> bool {
        (if redo {
            self.redo.last()
        } else {
            self.undo.back()
        })
        .is_some_and(|edge| edge.stopped_bounce)
    }

    /// Origin of the actual adjacent edge, minted only by canonical single-command execution.
    pub fn next_midi_history_effect(&self, redo: bool) -> Option<crate::MidiHistoryEffect> {
        if redo {
            self.redo.last()
        } else {
            self.undo.back()
        }?
        .midi_effect
    }

    /// Origin of the actual adjacent structural section edge. The same flag
    /// follows ordinary/prepared Undo and Redo; refusals and no-ops retain it.
    pub fn next_section_history_requires_publication(&self, redo: bool) -> bool {
        if redo {
            self.redo.last()
        } else {
            self.undo.back()
        }
        .is_some_and(|entry| entry.section_publication)
    }

    /// Prepare a rate edge with the optional live-state projection validated
    /// by the Session owner. The projection describes the outgoing project
    /// with its freshly captured device state. Failure and no-op restore the
    /// exact original model and leave both history stacks unchanged.
    pub fn change_sample_rate_prepared<T, E: From<Invalid>>(
        &mut self,
        action: SampleRateHistoryAction,
        outgoing: Option<Project>,
        prepare: impl FnOnce(&Project) -> Result<T, E>,
    ) -> Result<Option<T>, E> {
        if outgoing.as_ref().is_some_and(|project| {
            project.sample_rate() != self.project.sample_rate()
                || project.sample_rate_mode() != self.project.sample_rate_mode()
        }) {
            return Err(E::from(Invalid(
                "captured project clock differs from the current rate",
            )));
        }
        let original =
            outgoing.map(|project| std::mem::replace(&mut self.project, Arc::new(project)));
        let result = match action {
            SampleRateHistoryAction::Apply { rate, mode } => {
                self.apply_sample_rate(rate, mode, prepare)
            }
            SampleRateHistoryAction::Undo => self.undo_prepared(prepare),
            SampleRateHistoryAction::Redo => self.redo_prepared(prepare),
        };
        if !matches!(result, Ok(Some(_)))
            && let Some(original) = original
        {
            self.project = original;
        }
        result
    }

    fn apply_sample_rate<T, E: From<Invalid>>(
        &mut self,
        rate: u32,
        mode: crate::SampleRateMode,
        prepare: impl FnOnce(&Project) -> Result<T, E>,
    ) -> Result<Option<T>, E> {
        let candidate = self
            .project
            .at_sample_rate(rate)?
            .with_sample_rate_mode(mode);
        if candidate == *self.project {
            return Ok(None);
        }
        self.undo
            .try_reserve(1)
            .map_err(|_| E::from(Invalid("could not reserve sample rate history")))?;
        let candidate = Arc::new(candidate);
        let prepared = prepare(&candidate)?;
        self.commit_candidate(
            candidate,
            None,
            false,
            false,
            Action::Named("change sample rate"),
        );
        Ok(Some(prepared))
    }

    fn commit_candidate(
        &mut self,
        candidate: Arc<Project>,
        midi_effect: Option<crate::MidiHistoryEffect>,
        section_publication: bool,
        stopped_bounce: bool,
        action: Action,
    ) {
        let previous = std::mem::replace(&mut self.project, candidate);
        self.push_undo(
            previous,
            midi_effect,
            section_publication,
            stopped_bounce,
            action,
        );
    }

    fn expire_oldest_edit(&mut self) {
        if let Some(entry) = self.undo.pop_front()
            && let Some((group, position)) = &mut self.track_import_start
            && entry.track_import == Some(*group)
        {
            *position = TrackImportPosition::Evicted;
        }
    }

    fn push_undo(
        &mut self,
        previous: Arc<Project>,
        midi_effect: Option<crate::MidiHistoryEffect>,
        section_publication: bool,
        stopped_bounce: bool,
        action: Action,
    ) {
        while self.undo.len() >= self.capacity {
            self.expire_oldest_edit();
        }
        self.undo.push_back(HistoryEntry {
            action,
            track_import: None,
            project: previous,
            midi_effect,
            section_publication,
            stopped_bounce,
        });
        self.redo.clear();
        self.advance_history_revision();
    }

    fn advance_history_revision(&mut self) {
        self.import_group = None;
        self.history_revision = self.history_revision.saturating_add(1);
    }

    fn renew_history_identity_if_exhausted(&mut self) {
        // Renew before admission so the commit does not allocate a new key and
        // an exhausted revision cannot alias older staged operations.
        if self.history_revision == u64::MAX {
            self.identity = Arc::new(());
            self.history_revision = 0;
        }
    }

    /// Commit one device state with the actual pre-gesture state as its Undo
    /// preimage. Preparation still compares the canonical source and candidate.
    pub fn replace_captured_device_state<T, E: From<Invalid>>(
        &mut self,
        device: crate::DeviceId,
        before: hex_lattice_contract::NativeDeviceState,
        after: hex_lattice_contract::NativeDeviceState,
        prepare: impl FnOnce(&Project, &Project) -> Result<T, E>,
    ) -> Result<T, E> {
        let original = self
            .project
            .device(device)
            .ok_or(Invalid("device no longer exists"))?;
        if before.type_id() != original.state().type_id() || after.type_id() != before.type_id() {
            return Err(Invalid("captured device type changed").into());
        }
        let previous = self.project.preview_device_edit(&Command::from(
            crate::DeviceCommand::ReplaceDeviceState {
                device,
                state: before,
            },
        ))?;
        let candidate = self.project.preview_device_edit(&Command::from(
            crate::DeviceCommand::ReplaceDeviceState {
                device,
                state: after,
            },
        ))?;
        if previous == candidate {
            // No-op captured device edits should neither fail nor alter history.
            return prepare(&self.project, &self.project);
        }
        self.undo
            .try_reserve(1)
            .map_err(|_| E::from(Invalid("could not reserve device edit history")))?;
        let prepared = prepare(&self.project, &candidate)?;
        self.project = Arc::new(candidate);
        self.push_undo(
            Arc::new(previous),
            None,
            false,
            false,
            Action::Named("edit device"),
        );
        Ok(prepared)
    }
}

#[cfg(test)]
mod write_style_tests {
    use super::*;
    use crate::{AutomationWriteStyle, TrackCommand};

    fn add_track(name: &str) -> Command {
        Command::from(TrackCommand::AddTrack { name: name.into() })
    }

    #[test]
    fn write_style_leaves_undo_and_redo_alone_and_survives_both() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        editor.execute(add_track("drums")).unwrap();
        editor.execute(add_track("bass")).unwrap();
        assert!(editor.undo());
        let history = editor.history_descriptions();
        let revision = editor.history_revision();

        assert!(editor.set_automation_write_style(AutomationWriteStyle::Latch));
        assert!(!editor.set_automation_write_style(AutomationWriteStyle::Latch));
        assert_eq!(editor.history_descriptions(), history);
        assert_eq!(editor.history_revision(), revision);

        for (step, tracks) in [(true, 2), (false, 1), (false, 0)] {
            assert!(if step { editor.redo() } else { editor.undo() });
            assert_eq!(editor.project().tracks().len(), tracks);
            assert_eq!(
                editor.project().automation_write_style(),
                AutomationWriteStyle::Latch
            );
        }
    }

    #[test]
    fn write_style_round_trips_through_a_snapshot_and_a_rate_change() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        editor.set_automation_write_style(AutomationWriteStyle::Latch);
        let restored = Project::from_snapshot(editor.project().snapshot()).unwrap();
        assert_eq!(&restored, editor.project());
        assert_eq!(
            editor
                .project()
                .at_sample_rate(44_100)
                .unwrap()
                .automation_write_style(),
            AutomationWriteStyle::Latch
        );
    }

    #[test]
    fn write_style_keeps_an_unfinished_track_import_open() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        editor.execute(add_track("drums")).unwrap();
        editor.track_import_start = Some((
            7,
            TrackImportPosition::Pending(Arc::downgrade(&editor.project)),
        ));
        editor.set_automation_write_style(AutomationWriteStyle::Latch);
        let Some((7, TrackImportPosition::Pending(start))) = &editor.track_import_start else {
            panic!("import start was dropped");
        };
        assert!(Arc::ptr_eq(&start.upgrade().unwrap(), &editor.project));
    }
}

#[cfg(test)]
mod summary_tests {
    use super::*;
    use crate::TrackCommand;

    #[test]
    fn history_descriptions_track_undo_redo_order_and_branch_truncation() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        assert_eq!(editor.history_descriptions(), (vec![], vec![]));

        let first = editor
            .stage_edit(Command::from(TrackCommand::AddTrack {
                name: "drums".into(),
            }))
            .unwrap();
        editor.commit_staged_edit(first).unwrap();
        let second = editor
            .stage_edit(Command::from(TrackCommand::AddTrack {
                name: "synth".into(),
            }))
            .unwrap();
        editor.commit_staged_edit(second).unwrap();
        let (undo, redo) = editor.history_descriptions();
        assert_eq!(undo.len(), 2);
        assert!(redo.is_empty());
        assert_eq!(undo.last().cloned(), editor.next_history_description(false));

        assert!(editor.undo());
        let (undo_after, redo_after) = editor.history_descriptions();
        assert_eq!(undo_after, vec![undo[0].clone()]);
        assert_eq!(redo_after, vec![undo[1].clone()]);
        assert_eq!(
            redo_after.first().cloned(),
            editor.next_history_description(true)
        );

        // New edit clears redo stack.
        let third = editor
            .stage_edit(Command::from(TrackCommand::SetLoopRegion {
                start: 0,
                end: 48_000,
                enabled: true,
            }))
            .unwrap();
        editor.commit_staged_edit(third).unwrap();
        let (undo_branched, redo_branched) = editor.history_descriptions();
        assert_eq!(undo_branched.len(), 2);
        assert_eq!(undo_branched[0], undo[0]);
        assert!(redo_branched.is_empty());
    }
}
