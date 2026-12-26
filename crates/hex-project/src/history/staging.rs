//! Single-command execution, previewing, and private edit staging.
use super::*;

impl Project {
    /// Speculatively apply one command onto a single cloned candidate and validate
    /// the resulting project state, without constructing a throwaway [`Editor`].
    pub fn preview_command(&self, command: Command) -> Result<(Project, Created), Invalid> {
        let (candidate, mut created) = self.preview_commands(std::iter::once(command))?;
        Ok((candidate, created.pop().unwrap_or(Created::None)))
    }

    /// Speculatively apply an ordered sequence of commands onto a single cloned
    /// candidate and validate the resulting project state, without constructing
    /// a throwaway [`Editor`].
    pub fn preview_commands<I>(&self, commands: I) -> Result<(Project, Vec<Created>), Invalid>
    where
        I: IntoIterator<Item = Command>,
    {
        let mut candidate = self.clone();
        let mut results = Vec::new();
        let mut alias_changed = false;
        for mut command in commands {
            let alias_plan = crate::clip_alias_edit::Plan::capture(&candidate, &mut command)?;
            results.push(candidate.apply(command)?);
            candidate.prune_unreachable_routes();
            alias_changed |= alias_plan.finish(&mut candidate)?;
        }
        if alias_changed {
            candidate.validate_aliases()?;
        }
        candidate.settle(self)?;
        Ok((candidate, results))
    }

    /// This project without a retained instrument that no track plays.
    pub fn without_unplayed_source(&self, source: crate::SourceId) -> Result<Project, Invalid> {
        let mut candidate = self.clone();
        candidate.discard_unplayed_source(source)?;
        candidate.prune_unreachable_routes();
        candidate.settle(self)?;
        Ok(candidate)
    }

    fn prune_unreachable_routes(&mut self) {
        self.prune_deleted_sidechains();
        self.prune_deleted_device_output_routes();
        self.prune_invalid_midi_routes();
        self.prune_invalid_modulation_routes();
    }

    /// Refresh derived state and validate what changed since `before`.
    fn settle(&mut self, before: &Project) -> Result<(), Invalid> {
        self.sync_edited_scene_cells(before)?;
        self.sync_auto_first_section()?;
        self.sync_group_instruments()?;
        self.sync_combined_automation()?;
        self.validate_serial_units()?;
        self.validate_source_bindings()?;
        self.validate_track_hierarchy()?;
        self.validate_changed_midi_occupancy(before)?;
        self.validate_changed_arrangement_occupancy(before)?;
        self.validate_changed_retained_audio_roots(before)?;
        self.validate_device_asset_references()?;
        self.validate_reference_track()?;
        self.validate_device_automation()?;
        self.validate_device_modulation()?;
        self.validate_changed_midi_volumes(before)?;
        self.validate_playable_routes()?;
        Ok(())
    }
}

impl Editor {
    pub fn execute(&mut self, command: Command) -> Result<Created, Invalid> {
        self.execute_validated(command, |_| Ok(()))
    }

    /// Validate a prepared candidate before committing it or changing history.
    /// Control-side callers can reject edits that cannot produce a playable
    /// graph without consuming IDs, clearing redo, or introducing an undo step.
    pub fn execute_validated<E: From<Invalid>>(
        &mut self,
        command: Command,
        validate: impl FnOnce(&Project) -> Result<(), E>,
    ) -> Result<Created, E> {
        self.execute_prepared(command, validate)
            .map(|(created, ())| created)
    }

    /// Prepare a control-side artifact from the candidate and return that exact
    /// artifact with the committed edit. Failure preserves project and history.
    pub fn execute_prepared<T, E: From<Invalid>>(
        &mut self,
        command: Command,
        prepare: impl FnOnce(&Project) -> Result<T, E>,
    ) -> Result<(Created, T), E> {
        self.execute_prepared_transition(command, |_, candidate| prepare(candidate))
    }
    /// Prepare against the exact borrowed source and candidate before one atomic
    /// history commit. No caller clone is needed to prove a tuning-only delta.
    pub fn execute_prepared_transition<T, E: From<Invalid>>(
        &mut self,
        command: Command,
        prepare: impl FnOnce(&Project, &Project) -> Result<T, E>,
    ) -> Result<(Created, T), E> {
        self.execute_transition(command, false, prepare)
    }
    /// Closed MIDI edit: refuse unsupported or out-of-scope effects before the
    /// preparation hook can seal a native candidate.
    pub fn execute_midi_prepared_transition<T, E: From<Invalid>>(
        &mut self,
        command: Command,
        prepare: impl FnOnce(&Project, &Project) -> Result<T, E>,
    ) -> Result<(Created, T), E> {
        self.execute_transition(command, true, prepare)
    }
    fn execute_transition<T, E: From<Invalid>>(
        &mut self,
        command: Command,
        require_midi: bool,
        prepare: impl FnOnce(&Project, &Project) -> Result<T, E>,
    ) -> Result<(Created, T), E> {
        let edit = self.stage_transition(command, require_midi)?;
        let prepared = prepare(&self.project, edit.project())?;
        Ok((self.commit_staged_edit(edit)?, prepared))
    }

    /// Validate one command and reserve history before a delayed consumer
    /// can publish its graph. The canonical project remains available to save.
    pub fn stage_edit(&mut self, command: Command) -> Result<StagedProjectEdit, Invalid> {
        self.stage_transition(command, false)
    }

    /// Commit exactly the prepared edit, consuming its reserved history step.
    /// The caller owns the external approval and must prevent intervening edits
    /// once publication may install. A stale or foreign candidate is refused.
    pub fn commit_staged_edit(&mut self, edit: StagedProjectEdit) -> Result<Created, Invalid> {
        if edit.history_revision != self.history_revision
            || !Arc::ptr_eq(&edit.editor_identity, &self.identity)
        {
            return Err(Invalid("staged edit no longer matches project history"));
        }
        // No-op controls should neither add history nor erase a redo branch.
        if edit.changed {
            self.commit_candidate(
                edit.project,
                edit.midi_effect,
                edit.section_publication,
                edit.stopped_bounce,
                edit.action,
            );
        }
        Ok(edit.created)
    }

    /// Validate and apply one preview command without touching history or cloning
    /// `Editor`. Reuses the current `Arc<Project>` on no-ops and performs at most
    /// one `Project` clone otherwise.
    pub fn stage_preview(&self, command: Command) -> Result<Arc<Project>, Invalid> {
        let scope = command_validation_scope(&self.project, &command);
        if scope == CommandValidationScope::PureMixer && is_pure_mixer_noop(&self.project, &command)
        {
            return Ok(Arc::clone(&self.project));
        }
        let mut command = command;
        let alias_plan = crate::clip_alias_edit::Plan::capture(&self.project, &mut command)?;
        let mut candidate = (*self.project).clone();
        self.apply_edit(&mut candidate, command)?;
        let alias_changed = alias_plan.finish_staged(&self.project, &mut candidate)?;
        let changed =
            validate_and_diff_candidate(&self.project, &mut candidate, scope, alias_changed)?;
        if changed {
            Ok(Arc::new(candidate))
        } else {
            Ok(Arc::clone(&self.project))
        }
    }

    fn stage_transition(
        &mut self,
        command: Command,
        require_midi: bool,
    ) -> Result<StagedProjectEdit, Invalid> {
        let scope = command_validation_scope(&self.project, &command);
        let action = Action::command(&command);
        if !require_midi
            && scope == CommandValidationScope::PureMixer
            && is_pure_mixer_noop(&self.project, &command)
        {
            self.renew_history_identity_if_exhausted();
            return Ok(StagedProjectEdit {
                action,
                editor_identity: Arc::clone(&self.identity),
                history_revision: self.history_revision,
                project: Arc::clone(&self.project),
                created: Created::None,
                changed: false,
                midi_effect: None,
                section_publication: false,
                stopped_bounce: false,
            });
        }
        let mut command = command;
        let alias_plan = crate::clip_alias_edit::Plan::capture(&self.project, &mut command)?;
        let section_publication = command.requires_section_publication();
        let stopped_bounce = matches!(
            command.unwrap_auto_group_color().as_clip(),
            Some(crate::ClipCommand::CommitArrangementBounce {
                target, in_place, ..
            }) if target.bakes_devices(*in_place)
        );
        let plan = crate::midi_history::Plan::capture(&command, &self.project);
        let plan = if require_midi {
            plan?
        } else {
            plan.ok().flatten()
        };
        if require_midi && plan.is_none() {
            return Err(Invalid("unsupported midi edit command"));
        }
        let mut candidate = (*self.project).clone();
        let result = self.apply_edit(&mut candidate, command)?;
        let alias_changed = alias_plan.finish_staged(&self.project, &mut candidate)?;
        let changed =
            validate_and_diff_candidate(&self.project, &mut candidate, scope, alias_changed)?;
        let effect = plan.and_then(|p| p.finish(result, &self.project, &candidate));
        if require_midi && changed && effect.is_none() {
            return Err(Invalid("midi command changed unsupported project state"));
        }
        if changed {
            self.undo
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve edit history"))?;
        }
        self.renew_history_identity_if_exhausted();
        let project = if changed {
            Arc::new(candidate)
        } else {
            Arc::clone(&self.project)
        };
        Ok(StagedProjectEdit {
            action,
            editor_identity: Arc::clone(&self.identity),
            history_revision: self.history_revision,
            project,
            created: result,
            changed,
            midi_effect: effect,
            section_publication,
            stopped_bounce,
        })
    }
}

fn validate_and_diff_candidate(
    before: &Project,
    candidate: &mut Project,
    scope: CommandValidationScope,
    alias_changed: bool,
) -> Result<bool, Invalid> {
    candidate.sync_edited_scene_cells(before)?;
    Ok(match scope {
        CommandValidationScope::PureMixer => pure_mixer_changed(before, candidate),
        CommandValidationScope::TrackMixerAutomation(track) => {
            track_mixer_automation_changed(before, candidate, track)
        }
        CommandValidationScope::MidiExpressionOnly => {
            if alias_changed {
                candidate.validate_aliases()?;
            }
            candidate.aliases != before.aliases || midi_notes_changed(before, candidate)
        }
        CommandValidationScope::MidiNotesOnly if !alias_changed => {
            candidate.validate_changed_midi_occupancy(before)?;
            candidate.validate_changed_midi_volumes(before)?;
            midi_notes_changed(before, candidate)
        }
        CommandValidationScope::ArrangementAudioClips => {
            if alias_changed {
                candidate.validate_aliases()?;
            }
            candidate.validate_changed_midi_occupancy(before)?;
            candidate.validate_changed_arrangement_occupancy(before)?;
            candidate.validate_changed_retained_audio_roots(before)?;
            candidate.validate_changed_midi_volumes(before)?;
            arrangement_audio_clips_changed(before, candidate)
        }
        _ => {
            candidate.sync_auto_first_section()?;
            candidate.prune_unreachable_routes();
            if alias_changed {
                candidate.validate_aliases()?;
            }
            candidate.sync_group_instruments()?;
            candidate.sync_combined_automation()?;
            candidate.validate_serial_units()?;
            candidate.validate_source_bindings()?;
            candidate.validate_track_hierarchy()?;
            candidate.validate_changed_midi_occupancy(before)?;
            candidate.validate_changed_arrangement_occupancy(before)?;
            candidate.validate_changed_retained_audio_roots(before)?;
            candidate.validate_device_asset_references()?;
            candidate.validate_reference_track()?;
            candidate.validate_device_automation()?;
            candidate.validate_device_modulation()?;
            candidate.validate_changed_midi_volumes(before)?;
            candidate.validate_playable_routes()?;
            candidate != before
        }
    })
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn preview_command_and_commands_match_editor_without_mutating_source() {
        let mut seed_editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Track(track) = seed_editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "lead".into(),
            }))
            .unwrap()
        else {
            panic!("expected Track");
        };
        let base = seed_editor.project().clone();

        let rename = Command::from(crate::TrackCommand::RenameTrack {
            track,
            name: "bass".into(),
        });
        let (previewed, created) = base.preview_command(rename.clone()).unwrap();
        assert_eq!(created, Created::None);
        assert_eq!(
            base.track(track).unwrap().name(),
            "lead",
            "source project must stay intact"
        );

        let mut editor = Editor::new(base.clone(), 4).unwrap();
        assert_eq!(editor.execute(rename.clone()).unwrap(), Created::None);
        assert_eq!(&previewed, editor.project());

        let set_gain = Command::from(crate::TrackCommand::Gain { track, gain: 0.5 });
        let (batch_preview, batch_created) =
            base.preview_commands([rename, set_gain.clone()]).unwrap();
        assert_eq!(batch_created, vec![Created::None, Created::None]);
        editor.execute(set_gain).unwrap();
        assert_eq!(&batch_preview, editor.project());
    }
}
