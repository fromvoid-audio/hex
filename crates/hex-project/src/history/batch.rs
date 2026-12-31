//! Atomic multi-command and audio-import batch execution.
use super::*;

/// One empty Console destination and its completed performance. The
/// recording owner supplies the same armed track for the whole sequence.
pub struct CapturedMidiCell {
    pub scene: crate::SceneId,
    pub source_length: crate::BeatTime,
    pub notes: crate::CapturedNoteBatch,
}

impl CapturedMidiCell {
    /// Use the same clip creation and note validation for one cell or many.
    pub fn into_command(self, track: crate::TrackId) -> Command {
        let create = crate::ClipCommand::CreateSessionMidiClip {
            track,
            scene: self.scene,
            name: "recorded midi".into(),
            source_length: self.source_length,
        };
        crate::TrackCommand::RetrospectiveCapture {
            commands: vec![create.into()],
            session_notes: Some(self.notes),
        }
        .into()
    }
}

impl Editor {
    /// The largest set of nonempty overdub passes that can fit in a single
    /// preparation. Smaller history settings expire older passes as usual.
    pub const MAX_OVERDUB_PASSES: usize = 128;

    /// Preserve normal per-pass editing and Undo but publish only the final
    /// playback graph. A refusal on any pass leaves the original edit intact.
    pub fn execute_midi_overdub_prepared<T, E: From<Invalid>>(
        &mut self,
        clip: crate::ClipId,
        passes: Vec<crate::CapturedNoteBatch>,
        prepare: impl FnOnce(&Project, &Project) -> Result<T, E>,
    ) -> Result<(Created, T), E> {
        use crate::{CapturedNoteBatch, MidiCommand};
        if passes.is_empty() || passes.len() > Self::MAX_OVERDUB_PASSES {
            return Err(Invalid("invalid number of overdub passes").into());
        }
        if !self
            .project
            .session_midi_clip(clip)
            .is_some_and(|item| item.active() && item.source().looping())
        {
            return Err(Invalid("overdub passes require an active looping console clip").into());
        }
        let commands = passes.into_iter().map(|pass| {
            let command = match pass {
                CapturedNoteBatch::Plain(notes) if !notes.is_empty() => {
                    MidiCommand::AddMidiNotes { clip, notes }
                }
                CapturedNoteBatch::Expressive(notes) if !notes.is_empty() => {
                    MidiCommand::AddMidiNotesWithExpression { clip, notes }
                }
                _ => return Err(Invalid("empty midi overdub pass")),
            };
            Ok(command.into())
        });
        self.execute_recorded_steps(commands, prepare)
    }

    /// Keep a separate Undo for each filled cell, while allowing only the
    /// final graph to reach playback. On refusal no destination is consumed.
    pub fn execute_midi_cells_prepared<T, E: From<Invalid>>(
        &mut self,
        track: crate::TrackId,
        cells: Vec<CapturedMidiCell>,
        prepare: impl FnOnce(&Project, &Project) -> Result<T, E>,
    ) -> Result<(Created, T), E> {
        if cells.is_empty() || cells.len() > crate::MAX_SCENES {
            return Err(Invalid("invalid number of recorded midi cells").into());
        }
        let commands = cells.into_iter().map(|cell| {
            let empty = match &cell.notes {
                crate::CapturedNoteBatch::Plain(notes) => notes.is_empty(),
                crate::CapturedNoteBatch::Expressive(notes) => notes.is_empty(),
            };
            if empty {
                return Err(Invalid("empty recorded midi cell"));
            }
            Ok(cell.into_command(track))
        });
        self.execute_recorded_steps(commands, prepare)
    }

    fn execute_recorded_steps<T, E: From<Invalid>>(
        &mut self,
        commands: impl Iterator<Item = Result<Command, Invalid>>,
        prepare: impl FnOnce(&Project, &Project) -> Result<T, E>,
    ) -> Result<(Created, T), E> {
        // Keep the original Arc as the first undo preimage. This also keeps
        // earlier history markers valid while the private editor stages notes.
        let mut staged = Self::with_shared_project(self.project_arc(), self.capacity);
        let mut last = Created::None;
        for command in commands {
            last = staged.execute(command?)?;
        }
        self.commit_recorded_steps(staged, last, prepare)
    }

    pub(super) fn commit_recorded_steps<T, E: From<Invalid>>(
        &mut self,
        staged: Self,
        last: Created,
        prepare: impl FnOnce(&Project, &Project) -> Result<T, E>,
    ) -> Result<(Created, T), E> {
        self.undo
            .try_reserve(staged.undo.len())
            .map_err(|_| Invalid("could not reserve recording history"))?;
        self.renew_history_identity_if_exhausted();
        let prepared = prepare(&self.project, &staged.project)?;
        // Nothing after publication can fail. The private history has already
        // discarded any edits outside this editor's retention capacity.
        self.project = staged.project;
        for entry in staged.undo {
            self.push_undo(
                entry.project,
                entry.midi_effect,
                entry.section_publication,
                entry.stopped_bounce,
                entry.action,
            );
        }
        Ok((last, prepared))
    }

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
    /// before placement and preparation. `ClipCommand::ImportExistingAudio` members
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
        self.execute_grouped_audio_imports_prepared(
            commands,
            warp,
            new_track_gain,
            None,
            0,
            prepare,
        )
    }

    /// The parts of a Finder drop share one undo edge at the original drop.
    /// Later independent edits keep their chronological position. Imports that
    /// overwrite existing clips can cross an edit only when the Finder reader
    /// has checked that its destination stayed unchanged during preparation.
    /// A nonzero source offset is reserved for a single looped recording.
    /// The full source stays available behind its visible left edge.
    pub fn execute_grouped_audio_imports_prepared<T, E: From<Invalid>>(
        &mut self,
        commands: Vec<Command>,
        warp: crate::AudioImportWarp,
        new_track_gain: Option<f32>,
        group: Option<u64>,
        source_offset: u64,
        prepare: impl FnOnce(&Project, &[Created]) -> Result<T, E>,
    ) -> Result<(Vec<Created>, T), E> {
        if new_track_gain.is_some_and(|gain| !gain.is_finite() || !(0.0..=2.0).contains(&gain)) {
            return Err(E::from(Invalid("gain must be finite and within 0..2")));
        }
        if source_offset != 0 {
            let single_track = commands.len() == 1
                && matches!(
                    commands[0].as_clip(),
                    Some(
                        crate::ClipCommand::ImportPreparedAudioClipWithOverwrite { .. }
                            | crate::ClipCommand::ImportExistingAudio {
                                placement: crate::ExistingAudioPlacement::Clip {
                                    overwrite: true,
                                    ..
                                },
                                ..
                            }
                    )
                );
            if !single_track || group.is_some() || warp != crate::AudioImportWarp::Off {
                return Err(E::from(Invalid(
                    "recording trim requires a single unwarped track take",
                )));
            }
        }
        let arrangement = !commands.is_empty()
            && commands.iter().all(|command| {
                let inner = command.unwrap_auto_group_color();
                matches!(
                    inner.as_clip(),
                    Some(
                        crate::ClipCommand::ImportPreparedAudioTrackAt { .. }
                            | crate::ClipCommand::ImportPreparedAudioClip { .. }
                            | crate::ClipCommand::ImportPreparedAudioClipWithOverwrite { .. }
                    )
                ) || matches!(
                    inner.as_clip(),
                    Some(crate::ClipCommand::ImportExistingAudio { placement, .. })
                        if placement.is_arrangement()
                )
            });
        if !arrangement
            && new_track_gain.is_some()
            && commands.iter().any(|command| {
                matches!(
                    command.unwrap_auto_group_color().as_clip(),
                    Some(
                        crate::ClipCommand::ImportPreparedAudioTrackAt { .. }
                            | crate::ClipCommand::ImportExistingAudio {
                                placement: crate::ExistingAudioPlacement::NewTrack { .. },
                                ..
                            }
                    )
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
            arrangement.then_some((warp, new_track_gain, source_offset)),
            group.filter(|_| arrangement),
            prepare,
        )
    }

    fn execute_batch_prepared<T, E: From<Invalid>>(
        &mut self,
        commands: Vec<Command>,
        arrangement_import: Option<(crate::AudioImportWarp, Option<f32>, u64)>,
        group: Option<u64>,
        prepare: impl FnOnce(&Project, &[Created]) -> Result<T, E>,
    ) -> Result<(Vec<Created>, T), E> {
        if commands.len() > crate::MAX_CLIPS {
            return Err(E::from(Invalid("batch command limit reached")));
        }
        let action = if arrangement_import.is_some() || group.is_some() {
            Action::Named("import audio")
        } else if let [command] = commands.as_slice() {
            Action::command(command)
        } else {
            Action::Batch(commands.len())
        };
        let section_publication = commands.iter().any(Command::requires_section_publication);
        let mut results = Vec::new();
        results
            .try_reserve_exact(commands.len())
            .map_err(|_| E::from(Invalid("could not reserve batch results")))?;
        let track_group = group.filter(|group| {
            self.track_import_start
                .as_ref()
                .is_some_and(|(active, _)| active == group)
                || !commands.is_empty()
                    && commands.iter().all(|c| {
                        matches!(
                            c.unwrap_auto_group_color().as_clip(),
                            Some(
                                crate::ClipCommand::ImportPreparedAudioTrackAt { .. }
                                    | crate::ClipCommand::ImportExistingAudio {
                                        placement: crate::ExistingAudioPlacement::NewTrack { .. },
                                        ..
                                    }
                            )
                        )
                    })
        });
        // A later part must not silently resurrect an import the user undid.
        if track_group
            .is_some_and(|id| self.redo.iter().any(|entry| entry.track_import == Some(id)))
        {
            return Err(E::from(Invalid("audio import was undone")));
        }
        let edge = track_group.and_then(|id| {
            self.undo
                .iter()
                .rposition(|entry| entry.track_import == Some(id))
        });
        let mut insert_before = None;
        let mut history_start = edge.map(|index| index + 1);
        if edge.is_none()
            && let Some((_, position)) = self
                .track_import_start
                .as_ref()
                .filter(|(id, _)| Some(*id) == track_group)
        {
            match position {
                TrackImportPosition::Evicted => history_start = Some(0),
                // The user undid the import and branched, discarding redo.
                TrackImportPosition::Committed => {
                    return Err(E::from(Invalid("audio import was undone")));
                }
                TrackImportPosition::Pending(start) => {
                    let start = start.upgrade().ok_or_else(|| {
                        E::from(Invalid("audio import is outside retained undo history"))
                    })?;
                    if !Arc::ptr_eq(&start, &self.project) {
                        let index = self
                            .undo
                            .iter()
                            .rposition(|e| Arc::ptr_eq(&start, &e.project))
                            .ok_or_else(|| E::from(Invalid("audio import start was undone")))?;
                        insert_before = Some(index);
                        history_start = Some(index);
                    }
                }
            }
        }
        let historical_commands = history_start
            .filter(|&index| index < self.undo.len() || !self.redo.is_empty())
            .map(|_| commands.clone());
        let mut candidate = (*self.project).clone();
        if let Some((warp, new_track_gain, source_offset)) = arrangement_import {
            results =
                candidate.apply_audio_imports(commands, warp, new_track_gain, source_offset)?;
            self.initialize_new_tracks(&mut candidate, self.project.next_id)?;
            if candidate.has_clip_aliases() {
                crate::clip_alias_commands::prune(&mut candidate);
                candidate.validate_aliases()?;
            }
        } else {
            let mut alias_changed = false;
            for mut command in commands {
                let alias_plan = crate::clip_alias_edit::Plan::capture(&candidate, &mut command)?;
                results.push(self.apply_edit(&mut candidate, command)?);
                candidate.prune_deleted_sidechains();
                candidate.prune_deleted_device_output_routes();
                candidate.prune_invalid_midi_routes();
                candidate.prune_invalid_modulation_routes();
                alias_changed |= alias_plan.finish(&mut candidate)?;
            }
            if alias_changed {
                candidate.validate_aliases()?;
            }
        }
        candidate.sync_edited_scene_cells(&self.project)?;
        candidate.sync_auto_first_section()?;
        candidate.sync_group_instruments()?;
        candidate.sync_combined_automation()?;
        candidate.validate_serial_units()?;
        candidate.validate_source_bindings()?;
        candidate.validate_track_hierarchy()?;
        candidate.validate_changed_midi_occupancy(&self.project)?;
        candidate.validate_changed_arrangement_occupancy(&self.project)?;
        candidate.validate_changed_retained_audio_roots(&self.project)?;
        candidate.validate_device_asset_references()?;
        candidate.validate_reference_track()?;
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
        // Prepare replacement snapshots before admission. Replaying the admitted
        // import through the project owner preserves each snapshot's prior
        // edits, insertion anchor and routing. Use the live high-water mark
        // so Undo/Redo address exactly the same track, asset and clip IDs.
        let mut replacements = Vec::new();
        if let (Some(index), Some(commands), Some((warp, gain, source_offset))) = (
            history_start,
            historical_commands.as_ref(),
            arrangement_import,
        ) {
            let entries = self.undo.iter().skip(index).chain(&self.redo);
            replacements
                .try_reserve_exact(self.undo.len() - index + self.redo.len())
                .map_err(|_| E::from(Invalid("could not reserve import history")))?;
            for entry in entries {
                let mut snapshot = (*entry.project).clone();
                snapshot.next_id = self.project.next_id;
                if snapshot.apply_audio_imports(commands.clone(), warp, gain, source_offset)?
                    != results
                {
                    return Err(E::from(Invalid("audio import history identities changed")));
                }
                self.initialize_new_tracks(&mut snapshot, self.project.next_id)?;
                if snapshot.has_clip_aliases() {
                    crate::clip_alias_commands::prune(&mut snapshot);
                    snapshot.validate_aliases()?;
                }
                snapshot.sync_auto_first_section()?;
                replacements.push(Arc::new(snapshot));
            }
        }
        let prepared = prepare(&candidate, &results)?;
        if changed {
            if let Some(index) = history_start {
                let initial = insert_before.map(|index| Arc::clone(&self.undo[index].project));
                for (entry, snapshot) in self
                    .undo
                    .iter_mut()
                    .skip(index)
                    .chain(&mut self.redo)
                    .zip(replacements)
                {
                    entry.project = snapshot;
                }
                if let Some(project) = initial {
                    self.undo.insert(
                        index,
                        HistoryEntry {
                            action,
                            track_import: track_group,
                            project,
                            midi_effect: None,
                            section_publication,
                            stopped_bounce: false,
                        },
                    );
                    while self.undo.len() > self.capacity {
                        self.expire_oldest_edit();
                    }
                }
                self.project = candidate;
                self.advance_history_revision();
            } else if group.is_some() && self.import_group == group && !self.undo.is_empty() {
                self.project = candidate;
                self.advance_history_revision();
            } else {
                self.commit_candidate(candidate, None, section_publication, false, action);
                if let Some(entry) = self.undo.back_mut() {
                    entry.track_import = track_group;
                }
            }
            if let Some((id, position)) = &mut self.track_import_start
                && Some(*id) == track_group
                && matches!(position, TrackImportPosition::Pending(_))
            {
                *position = TrackImportPosition::Committed;
            }
            self.import_group = group;
        }
        Ok((results, prepared))
    }
}
