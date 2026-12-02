//! Atomic multi-command and audio-import batch execution.
use super::*;

impl Editor {
    /// Apply at most MAX_CLIPS ordered commands to one private candidate and
    /// prepare it once. Preparation sees each command's result in input order.
    /// Validate the final routing graph, not each intermediate batch state.
    /// Any refusal preserves IDs, both history stacks and the current project.
    pub fn execute_many_prepared<T, E: From<Invalid>>(
        &mut self,
        commands: Vec<Command>,
        prepare: impl FnOnce(&Project, &[Created]) -> Result<T, E>,
    ) -> Result<(Vec<Created>, T), E> {
        self.execute_batch_prepared(commands, None, None, prepare)
    }

    /// Import an Arrangement audio batch as one replacement plan. Console imports
    /// retain their ordered cell commands. Only the final candidate is prepared;
    /// intermediate split capacity cannot reject an otherwise admissible batch.
    pub fn execute_audio_imports_prepared<T, E: From<Invalid>>(
        &mut self,
        commands: Vec<Command>,
        prepare: impl FnOnce(&Project, &[Created]) -> Result<T, E>,
    ) -> Result<(Vec<Created>, T), E> {
        self.execute_audio_imports_with_warp_prepared(
            commands,
            crate::AudioImportWarp::Off,
            prepare,
        )
    }

    /// Apply the captured import policy to each new or reused Arrangement source
    /// before placement and preparation. `Command::ImportExistingAudio` members
    /// place an existing asset under the same law without adding one. Refusal
    /// preserves the complete previous history.
    /// Console imports remain unwarped and reject a non-Off policy.
    pub fn execute_audio_imports_with_warp_prepared<T, E: From<Invalid>>(
        &mut self,
        commands: Vec<Command>,
        warp: crate::AudioImportWarp,
        prepare: impl FnOnce(&Project, &[Created]) -> Result<T, E>,
    ) -> Result<(Vec<Created>, T), E> {
        self.execute_audio_imports_with_track_gain_prepared(commands, warp, None, prepare)
    }

    /// Apply an optional linear gain to tracks created by an Arrangement import.
    /// Existing tracks and Console imports retain their authored gains. The gain
    /// is captured before preparation and participates in the same undo step.
    pub fn execute_audio_imports_with_track_gain_prepared<T, E: From<Invalid>>(
        &mut self,
        commands: Vec<Command>,
        warp: crate::AudioImportWarp,
        new_track_gain: Option<f32>,
        prepare: impl FnOnce(&Project, &[Created]) -> Result<T, E>,
    ) -> Result<(Vec<Created>, T), E> {
        self.execute_grouped_audio_imports_prepared(commands, warp, new_track_gain, None, prepare)
    }

    /// Consecutive parts of a progressive Arrangement import share one undo edge.
    /// Any intervening history mutation closes the group. Refusal never extends it.
    pub fn execute_grouped_audio_imports_prepared<T, E: From<Invalid>>(
        &mut self,
        commands: Vec<Command>,
        warp: crate::AudioImportWarp,
        new_track_gain: Option<f32>,
        group: Option<u64>,
        prepare: impl FnOnce(&Project, &[Created]) -> Result<T, E>,
    ) -> Result<(Vec<Created>, T), E> {
        if new_track_gain.is_some_and(|gain| !gain.is_finite() || !(0.0..=2.0).contains(&gain)) {
            return Err(E::from(Invalid("gain must be finite and within 0..2")));
        }
        let arrangement = !commands.is_empty()
            && commands.iter().all(|command| {
                matches!(
                    command,
                    Command::ImportPreparedAudioTrackAt { .. }
                        | Command::ImportPreparedAudioClip { .. }
                        | Command::ImportPreparedAudioClipWithOverwrite { .. }
                ) || matches!(
                    command,
                    Command::ImportExistingAudio { placement, .. } if placement.is_arrangement()
                )
            });
        if !arrangement
            && new_track_gain.is_some()
            && commands.iter().any(|command| {
                matches!(command, Command::ImportPreparedAudioTrackAt { .. })
                    || matches!(
                        command,
                        Command::ImportExistingAudio {
                            placement: crate::ExistingAudioPlacement::NewTrack { .. },
                            ..
                        }
                    )
            })
        {
            return Err(E::from(Invalid(
                "new track gain requires an arrangement import batch",
            )));
        }
        if !arrangement && warp != crate::AudioImportWarp::Off {
            return Err(E::from(Invalid(
                "auto-warp requires arrangement audio imports",
            )));
        }
        self.execute_batch_prepared(
            commands,
            arrangement.then_some((warp, new_track_gain)),
            group.filter(|_| arrangement),
            prepare,
        )
    }

    fn execute_batch_prepared<T, E: From<Invalid>>(
        &mut self,
        commands: Vec<Command>,
        arrangement_import: Option<(crate::AudioImportWarp, Option<f32>)>,
        group: Option<u64>,
        prepare: impl FnOnce(&Project, &[Created]) -> Result<T, E>,
    ) -> Result<(Vec<Created>, T), E> {
        if commands.len() > crate::MAX_CLIPS {
            return Err(E::from(Invalid("batch command limit reached")));
        }
        let section_publication = commands.iter().any(Command::requires_section_publication);
        let mut results = Vec::new();
        results
            .try_reserve_exact(commands.len())
            .map_err(|_| E::from(Invalid("could not reserve batch results")))?;
        let mut candidate = (*self.project).clone();
        if let Some((warp, new_track_gain)) = arrangement_import {
            results = candidate.apply_audio_imports(commands, warp, new_track_gain)?;
        } else {
            let mut alias_changed = false;
            for mut command in commands {
                let alias_plan = crate::clip_alias_edit::Plan::capture(&candidate, &mut command)?;
                results.push(candidate.apply(command)?);
                candidate.prune_deleted_sidechains();
                candidate.prune_deleted_device_output_routes();
                alias_changed |= alias_plan.finish(&mut candidate)?;
            }
            if alias_changed {
                candidate.validate_aliases()?;
            }
        }
        candidate.sync_auto_first_section()?;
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
        // Reserve before preparation/commit. No history allocation follows it.
        self.undo
            .try_reserve(1)
            .map_err(|_| E::from(Invalid("could not reserve batch history")))?;
        let changed = candidate != *self.project;
        let candidate = if changed {
            Arc::new(candidate)
        } else {
            Arc::clone(&self.project)
        };
        let prepared = prepare(&candidate, &results)?;
        if changed {
            if group.is_some() && self.import_group == group && !self.undo.is_empty() {
                self.project = candidate;
                self.advance_history_revision();
            } else {
                self.commit_candidate(candidate, None, section_publication, false);
            }
            self.import_group = group;
        }
        Ok((results, prepared))
    }
}
