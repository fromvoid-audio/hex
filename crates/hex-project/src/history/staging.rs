//! Single-command execution, previewing, and private edit staging.
use super::*;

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
        let _ = candidate.apply(command)?;
        let alias_changed = alias_plan.finish_staged(&self.project, &mut candidate)?;
        let changed = match scope {
            CommandValidationScope::PureMixer => pure_mixer_changed(&self.project, &candidate),
            CommandValidationScope::TrackMixerAutomation(track) => {
                track_mixer_automation_changed(&self.project, &candidate, track)
            }
            CommandValidationScope::MidiExpressionOnly => {
                if alias_changed {
                    candidate.validate_aliases()?;
                }
                candidate.aliases != self.project.aliases
                    || midi_notes_changed(&self.project, &candidate)
            }
            CommandValidationScope::MidiNotesOnly if !alias_changed => {
                candidate.validate_changed_midi_occupancy(&self.project)?;
                candidate.validate_changed_midi_volumes(&self.project)?;
                midi_notes_changed(&self.project, &candidate)
            }
            CommandValidationScope::ArrangementAudioClips => {
                if alias_changed {
                    candidate.validate_aliases()?;
                }
                candidate.validate_changed_midi_occupancy(&self.project)?;
                candidate.validate_changed_arrangement_occupancy(&self.project)?;
                candidate.validate_changed_retained_audio_roots(&self.project)?;
                candidate.validate_changed_midi_volumes(&self.project)?;
                arrangement_audio_clips_changed(&self.project, &candidate)
            }
            _ => {
                candidate.sync_auto_first_section()?;
                candidate.prune_deleted_sidechains();
                candidate.prune_deleted_device_output_routes();
                candidate.prune_invalid_midi_routes();
                if alias_changed {
                    candidate.validate_aliases()?;
                }
                candidate.validate_serial_units()?;
                candidate.validate_source_bindings()?;
                candidate.validate_track_hierarchy()?;
                candidate.validate_changed_midi_occupancy(&self.project)?;
                candidate.validate_changed_arrangement_occupancy(&self.project)?;
                candidate.validate_changed_retained_audio_roots(&self.project)?;
                candidate.validate_device_asset_references()?;
                candidate.validate_device_automation()?;
                candidate.validate_device_modulation()?;
                candidate.validate_changed_midi_volumes(&self.project)?;
                candidate.validate_playable_routes()?;
                candidate != *self.project
            }
        };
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
        if !require_midi
            && scope == CommandValidationScope::PureMixer
            && is_pure_mixer_noop(&self.project, &command)
        {
            self.renew_history_identity_if_exhausted();
            return Ok(StagedProjectEdit {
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
        let stopped_bounce = matches!(command.as_clip(), Some(crate::ClipCommand::CommitArrangementBounce { target, in_place, .. }) if target.bakes_devices(*in_place));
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
        let result = candidate.apply(command)?;
        let alias_changed = alias_plan.finish_staged(&self.project, &mut candidate)?;
        let changed = match scope {
            CommandValidationScope::PureMixer => pure_mixer_changed(&self.project, &candidate),
            CommandValidationScope::TrackMixerAutomation(track) => {
                track_mixer_automation_changed(&self.project, &candidate, track)
            }
            CommandValidationScope::MidiExpressionOnly => {
                if alias_changed {
                    candidate.validate_aliases()?;
                }
                candidate.aliases != self.project.aliases
                    || midi_notes_changed(&self.project, &candidate)
            }
            CommandValidationScope::MidiNotesOnly if !alias_changed => {
                candidate.validate_changed_midi_occupancy(&self.project)?;
                candidate.validate_changed_midi_volumes(&self.project)?;
                midi_notes_changed(&self.project, &candidate)
            }
            CommandValidationScope::ArrangementAudioClips => {
                if alias_changed {
                    candidate.validate_aliases()?;
                }
                candidate.validate_changed_midi_occupancy(&self.project)?;
                candidate.validate_changed_arrangement_occupancy(&self.project)?;
                candidate.validate_changed_retained_audio_roots(&self.project)?;
                candidate.validate_changed_midi_volumes(&self.project)?;
                arrangement_audio_clips_changed(&self.project, &candidate)
            }
            _ => {
                candidate.sync_auto_first_section()?;
                candidate.prune_deleted_sidechains();
                candidate.prune_deleted_device_output_routes();
                candidate.prune_invalid_midi_routes();
                if alias_changed {
                    candidate.validate_aliases()?;
                }
                candidate.validate_serial_units()?;
                candidate.validate_source_bindings()?;
                candidate.validate_track_hierarchy()?;
                candidate.validate_changed_midi_occupancy(&self.project)?;
                candidate.validate_changed_arrangement_occupancy(&self.project)?;
                candidate.validate_changed_retained_audio_roots(&self.project)?;
                candidate.validate_device_asset_references()?;
                candidate.validate_device_automation()?;
                candidate.validate_device_modulation()?;
                candidate.validate_changed_midi_volumes(&self.project)?;
                candidate.validate_playable_routes()?;
                candidate != *self.project
            }
        };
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
