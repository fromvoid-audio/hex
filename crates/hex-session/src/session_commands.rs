//! Session command execution, live preview/commit gestures, and prepare-before-commit Undo/Redo.
use crate::session_prepare::{prepare_transition_with_waveforms, tuning_prepared_transition};
use crate::*;

impl Session {
    /// Execute an edit that does not create a new audio asset.
    pub fn command(&mut self, command: Command) -> Result<Created, SessionError> {
        self.command_prepared(command).map(|(created, _)| created)
    }

    /// Compile before committing history, returning the exact prepared graph for
    /// publication without compiling the same candidate again.
    pub fn command_prepared(
        &mut self,
        command: Command,
    ) -> Result<(Created, PlaybackProject), SessionError> {
        let (created, prepared) = self.command_prepared_revision(command, None)?;
        Ok((created, prepared.arrangement().as_ref().clone()))
    }

    /// Prepare playback and its Arrangement MIDI preview before committing the
    /// edit, returning both outputs from the exact accepted candidate compile.
    pub fn command_prepared_with_midi_preview(
        &mut self,
        command: Command,
    ) -> Result<
        (
            Created,
            PlaybackProject,
            Arc<hex_engine::MidiArrangementPreview>,
        ),
        SessionError,
    > {
        let (created, prepared) = self.command_prepared_revision(command, None)?;
        Ok((
            created,
            prepared.arrangement().as_ref().clone(),
            Arc::clone(prepared.midi_preview()),
        ))
    }

    /// Prepare all worker products before committing one canonical edit.
    pub fn command_prepared_revision(
        &mut self,
        command: Command,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), SessionError> {
        self.command_prepared_revision_with(command, previous, |_, _, _| Ok(()))
            .map(|(created, (prepared, ()))| (created, prepared))
    }
    /// Finish a worker artifact inside the same canonical/history transaction.
    pub fn command_prepared_revision_with<T>(
        &mut self,
        command: Command,
        previous: Option<&hex_engine::PreparedRevision>,
        finish: impl FnOnce(
            &Project,
            &Project,
            &Arc<hex_engine::PreparedRevision>,
        ) -> Result<T, SessionError>,
    ) -> Result<(Created, (Arc<hex_engine::PreparedRevision>, T)), SessionError> {
        self.validate_prepared_command(&command)?;
        let media = self.media_bank();
        let sine_table = self.sine_table();
        self.editor
            .execute_prepared_transition(command, |source, candidate| {
                let prepared = prepare_transition_with_waveforms(
                    source,
                    candidate,
                    previous,
                    &media,
                    Arc::clone(&sine_table),
                    &self.audio_transforms,
                    &self.audio_clip_waveforms,
                )
                .and_then(|prepared| {
                    tuning_prepared_transition(prepared, source, candidate, previous)
                })
                .map(Arc::new)
                .map_err(SessionError::from)?;
                let completed = finish(source, candidate, &prepared)?;
                Ok((prepared, completed))
            })
    }

    pub(crate) fn validate_prepared_command(&self, command: &Command) -> Result<(), SessionError> {
        validate_command_media(command)?;
        if let Some(hex_project::ClipCommand::PlaceClip { asset, .. }) = command.as_clip() {
            if self.native_assets.contains(*asset) {
                return Err(SessionError::DeviceAssetClipUnsupported(*asset));
            }
        } else if let Some(hex_project::TrackCommand::FreezeTrackWithAsset { asset, .. }) =
            command.as_track()
        {
            if self.native_assets.contains(*asset) {
                return Err(SessionError::DeviceAssetClipUnsupported(*asset));
            }
            if !self.media.contains_key(asset) && !self.verified_sources.contains_key(asset) {
                return Err(SessionError::Invalid(
                    "frozen track asset requires resident or verified prepared media",
                ));
            }
        }
        Ok(())
    }

    /// Prepare a project-tuning overlay without changing canonical project
    /// metadata, dirty state or history.
    pub fn preview_tuning(
        &self,
        tuning: hex_tuning::ProjectTuning,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Arc<Project>, Arc<hex_engine::PreparedRevision>), SessionError> {
        let candidate = self
            .editor
            .stage_preview(Command::from(hex_project::TrackCommand::SetTuning(tuning)))?;
        let media = self.media_bank();
        let table = self.sine_table();
        let prepared = prepare_with_waveforms(
            &candidate,
            &media,
            Arc::clone(&table),
            previous.map(|artifact| artifact.session().as_ref()),
            &self.audio_transforms,
            &self.audio_clip_waveforms,
        )
        .and_then(|prepared| {
            tuning_prepared_transition(prepared, self.project(), &candidate, previous)
        })
        .map(Arc::new)
        .map_err(SessionError::from)?;
        Ok((candidate, prepared))
    }

    /// Prepare a typed native parameter overlay without changing canonical
    /// metadata, dirty state or history. All construction stays on control.
    pub fn preview_device_parameter(
        &self,
        device: hex_project::DeviceId,
        parameter: hex_lattice_contract::ParameterId,
        value: hex_lattice_contract::ParameterValue,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Arc<Project>, Arc<hex_engine::PreparedRevision>), SessionError> {
        let class = self.native_device_class(device)?;
        let current = self
            .project()
            .device(device)
            .ok_or(SessionError::Invalid("device no longer exists"))?;
        let state = hex_engine::patch_native_device_parameter_for_class(
            class,
            current.state(),
            parameter,
            value,
        )?;
        self.preview_mix_command(
            Command::from(hex_project::DeviceCommand::ReplaceDeviceState { device, state }),
            previous,
        )
    }

    /// Prepare two native parameter values as one atomic project overlay.
    /// Both values are validated into a single replacement state before any
    /// candidate project or playback revision is built.
    pub fn preview_device_parameter_pair(
        &self,
        device: hex_project::DeviceId,
        first: (
            hex_lattice_contract::ParameterId,
            hex_lattice_contract::ParameterValue,
        ),
        second: (
            hex_lattice_contract::ParameterId,
            hex_lattice_contract::ParameterValue,
        ),
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Arc<Project>, Arc<hex_engine::PreparedRevision>), SessionError> {
        if first.0 == second.0 {
            return Err(SessionError::Invalid(
                "device parameter pair must target two distinct parameters",
            ));
        }
        let class = self.native_device_class(device)?;
        let current = self
            .project()
            .device(device)
            .ok_or(SessionError::Invalid("device no longer exists"))?;
        let state = hex_engine::patch_native_device_parameter_for_class(
            class,
            current.state(),
            first.0,
            first.1,
        )?;
        let state =
            hex_engine::patch_native_device_parameter_for_class(class, &state, second.0, second.1)?;
        self.preview_mix_command(
            Command::from(hex_project::DeviceCommand::ReplaceDeviceState { device, state }),
            previous,
        )
    }

    /// Commit only this parameter onto the latest authored device state.
    pub fn commit_device_parameter(
        &mut self,
        device: hex_project::DeviceId,
        parameter: hex_lattice_contract::ParameterId,
        value: hex_lattice_contract::ParameterValue,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError> {
        let class = self.native_device_class(device)?;
        let current = self
            .project()
            .device(device)
            .ok_or(SessionError::Invalid("device no longer exists"))?;
        let state = hex_engine::patch_native_device_parameter_for_class(
            class,
            current.state(),
            parameter,
            value,
        )?;
        self.command_prepared_revision(
            Command::from(hex_project::DeviceCommand::ReplaceDeviceState { device, state }),
            previous,
        )
        .map(|(_, prepared)| prepared)
    }

    /// Commit a validated native parameter pair as one replacement state and
    /// one undoable editor command.
    pub fn commit_device_parameter_pair(
        &mut self,
        device: hex_project::DeviceId,
        first: (
            hex_lattice_contract::ParameterId,
            hex_lattice_contract::ParameterValue,
        ),
        second: (
            hex_lattice_contract::ParameterId,
            hex_lattice_contract::ParameterValue,
        ),
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError> {
        if first.0 == second.0 {
            return Err(SessionError::Invalid(
                "device parameter pair must target two distinct parameters",
            ));
        }
        let class = self.native_device_class(device)?;
        let current = self
            .project()
            .device(device)
            .ok_or(SessionError::Invalid("device no longer exists"))?;
        let state = hex_engine::patch_native_device_parameter_for_class(
            class,
            current.state(),
            first.0,
            first.1,
        )?;
        let state =
            hex_engine::patch_native_device_parameter_for_class(class, &state, second.0, second.1)?;
        self.command_prepared_revision(
            Command::from(hex_project::DeviceCommand::ReplaceDeviceState { device, state }),
            previous,
        )
        .map(|(_, prepared)| prepared)
    }

    /// Prepare absolute track-gain metadata through the shared preview compiler.
    /// Canonical history stays untouched. In verified mode this logical artifact
    /// grants no native pages or freshness: the worker separately pairs the gain
    /// Project with its actual canonical source for the existing native constructor.
    pub fn preview_track_gain(
        &self,
        track: hex_project::TrackId,
        gain: f32,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Arc<Project>, Arc<hex_engine::PreparedRevision>), SessionError> {
        self.preview_mix_command(
            Command::from(hex_project::TrackCommand::Gain { track, gain }),
            previous,
        )
    }

    // Validated finite mixer/native gesture callers only; never arbitrary UI commands.
    pub(crate) fn preview_mix_command(
        &self,
        command: Command,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Arc<Project>, Arc<hex_engine::PreparedRevision>), SessionError> {
        let candidate = self.editor.stage_preview(command)?;
        let prepared = if let Some(prev) = previous {
            device_comparison::validate_project(&candidate)?;
            if let Some(incremental) = hex_engine::PreparedRevision::try_prepare_incremental(
                self.project(),
                &candidate,
                prev,
            )? {
                Arc::new(incremental)
            } else {
                let media = self.media_bank();
                let sine_table = self.sine_table();
                Arc::new(prepare_with_waveforms(
                    &candidate,
                    &media,
                    sine_table,
                    Some(prev.session().as_ref()),
                    &self.audio_transforms,
                    &self.audio_clip_waveforms,
                )?)
            }
        } else {
            let media = self.media_bank();
            let sine_table = self.sine_table();
            Arc::new(prepare_with_waveforms(
                &candidate,
                &media,
                sine_table,
                None,
                &self.audio_transforms,
                &self.audio_clip_waveforms,
            )?)
        };
        Ok((candidate, prepared))
    }

    /// Publish the final absolute value as one ordinary canonical gain command.
    pub fn commit_track_gain(
        &mut self,
        track: hex_project::TrackId,
        gain: f32,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError> {
        self.command_prepared_revision(
            Command::from(hex_project::TrackCommand::Gain { track, gain }),
            previous,
        )
        .map(|(_, prepared)| prepared)
    }

    pub(crate) fn preview_track_balance(
        &self,
        track: hex_project::TrackId,
        balance: f32,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Arc<Project>, Arc<hex_engine::PreparedRevision>), SessionError> {
        self.preview_mix_command(
            Command::from(hex_project::TrackCommand::Balance { track, balance }),
            previous,
        )
    }

    pub(crate) fn commit_track_balance(
        &mut self,
        track: hex_project::TrackId,
        balance: f32,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError> {
        self.command_prepared_revision(
            Command::from(hex_project::TrackCommand::Balance { track, balance }),
            previous,
        )
        .map(|(_, prepared)| prepared)
    }

    pub(crate) fn preview_return_gain(
        &self,
        return_track: hex_project::ReturnId,
        gain: f32,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Arc<Project>, Arc<hex_engine::PreparedRevision>), SessionError> {
        self.preview_mix_command(
            Command::from(hex_project::TrackCommand::ReturnGain { return_track, gain }),
            previous,
        )
    }

    pub(crate) fn commit_return_gain(
        &mut self,
        return_track: hex_project::ReturnId,
        gain: f32,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError> {
        self.command_prepared_revision(
            Command::from(hex_project::TrackCommand::ReturnGain { return_track, gain }),
            previous,
        )
        .map(|(_, prepared)| prepared)
    }

    /// Prepare a sparse return-send overlay without changing canonical project
    /// state, dirty metadata or history.
    pub fn preview_return_send(
        &self,
        track: hex_project::TrackId,
        return_track: hex_project::ReturnId,
        gain: f32,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Arc<Project>, Arc<hex_engine::PreparedRevision>), SessionError> {
        if !gain.is_finite() || !(0.0..=2.0).contains(&gain) {
            return Err(SessionError::Invalid(
                "return send gain must be finite and between zero and two",
            ));
        }
        self.preview_mix_command(
            Command::from(hex_project::TrackCommand::SetReturnSend {
                track,
                return_track,
                gain,
            }),
            previous,
        )
    }

    /// Commit one return-send value onto the latest canonical project as one
    /// undoable command after the transient preview has been accepted.
    pub fn commit_return_send(
        &mut self,
        track: hex_project::TrackId,
        return_track: hex_project::ReturnId,
        gain: f32,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError> {
        if !gain.is_finite() || !(0.0..=2.0).contains(&gain) {
            return Err(SessionError::Invalid(
                "return send gain must be finite and between zero and two",
            ));
        }
        self.command_prepared_revision(
            Command::from(hex_project::TrackCommand::SetReturnSend {
                track,
                return_track,
                gain,
            }),
            previous,
        )
        .map(|(_, prepared)| prepared)
    }

    /// Restore metadata history while keeping all decoded assets available.
    pub fn undo(&mut self) -> bool {
        self.undo_prepared_revision(None)
            .is_ok_and(|result| result.is_some())
    }

    /// Compile the previous history snapshot before committing Undo.
    pub fn undo_prepared_with_midi_preview(
        &mut self,
    ) -> Result<Option<(PlaybackProject, Arc<hex_engine::MidiArrangementPreview>)>, SessionError>
    {
        self.undo_prepared_revision(None).map(|result| {
            result.map(|prepared| {
                (
                    prepared.arrangement().as_ref().clone(),
                    Arc::clone(prepared.midi_preview()),
                )
            })
        })
    }

    pub fn undo_prepared_revision(
        &mut self,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<Option<Arc<hex_engine::PreparedRevision>>, SessionError> {
        self.undo_prepared_revision_with(previous, |_, _, _| Ok(()))
            .map(|result| result.map(|(prepared, ())| prepared))
    }
    /// Prepare worker publication before accepting a history transition.
    pub fn undo_prepared_revision_with<T>(
        &mut self,
        previous: Option<&hex_engine::PreparedRevision>,
        finish: impl FnOnce(
            &Project,
            &Project,
            &Arc<hex_engine::PreparedRevision>,
        ) -> Result<T, SessionError>,
    ) -> Result<Option<(Arc<hex_engine::PreparedRevision>, T)>, SessionError> {
        let media = self.media_bank();
        let sine_table = self.sine_table();
        self.editor.undo_prepared_transition(|source, candidate| {
            let prepared = prepare_transition_with_waveforms(
                source,
                candidate,
                previous,
                &media,
                Arc::clone(&sine_table),
                &self.audio_transforms,
                &self.audio_clip_waveforms,
            )
            .and_then(|prepared| tuning_prepared_transition(prepared, source, candidate, previous))
            .map(Arc::new)
            .map_err(SessionError::from)?;
            let completed = finish(source, candidate, &prepared)?;
            Ok((prepared, completed))
        })
    }

    pub fn redo(&mut self) -> bool {
        self.redo_prepared_revision(None)
            .is_ok_and(|result| result.is_some())
    }

    /// Compile the next history snapshot before committing Redo.
    pub fn redo_prepared_with_midi_preview(
        &mut self,
    ) -> Result<Option<(PlaybackProject, Arc<hex_engine::MidiArrangementPreview>)>, SessionError>
    {
        self.redo_prepared_revision(None).map(|result| {
            result.map(|prepared| {
                (
                    prepared.arrangement().as_ref().clone(),
                    Arc::clone(prepared.midi_preview()),
                )
            })
        })
    }

    pub fn redo_prepared_revision(
        &mut self,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<Option<Arc<hex_engine::PreparedRevision>>, SessionError> {
        self.redo_prepared_revision_with(previous, |_, _, _| Ok(()))
            .map(|result| result.map(|(prepared, ())| prepared))
    }
    /// Prepare worker publication before accepting a history transition.
    pub fn redo_prepared_revision_with<T>(
        &mut self,
        previous: Option<&hex_engine::PreparedRevision>,
        finish: impl FnOnce(
            &Project,
            &Project,
            &Arc<hex_engine::PreparedRevision>,
        ) -> Result<T, SessionError>,
    ) -> Result<Option<(Arc<hex_engine::PreparedRevision>, T)>, SessionError> {
        let media = self.media_bank();
        let sine_table = self.sine_table();
        self.editor.redo_prepared_transition(|source, candidate| {
            let prepared = prepare_transition_with_waveforms(
                source,
                candidate,
                previous,
                &media,
                Arc::clone(&sine_table),
                &self.audio_transforms,
                &self.audio_clip_waveforms,
            )
            .and_then(|prepared| tuning_prepared_transition(prepared, source, candidate, previous))
            .map(Arc::new)
            .map_err(SessionError::from)?;
            let completed = finish(source, candidate, &prepared)?;
            Ok((prepared, completed))
        })
    }
}

#[cfg(test)]
mod validate_command_media_tests {
    use super::*;
    use hex_project::{Command, Created, Editor, Project};

    #[test]
    fn normalized_media_requires_a_prepared_transaction() {
        let command = Command::from(hex_project::ClipCommand::CommitNormalizedAudio(Vec::new()))
            .with_auto_group_color(true)
            .with_locked_automation(true);
        assert!(validate_command_media(&command).is_err());
    }

    #[test]
    fn validate_command_media_rejects_freeze_track_and_unbacked_freeze_asset() {
        let mut session = Session::new(48_000, 8, 1024).unwrap();
        let Created::Track(track) = session
            .command(Command::from(hex_project::TrackCommand::AddTrack {
                name: "synth".into(),
            }))
            .unwrap()
        else {
            panic!("track fixture");
        };
        let freeze_cmd = Command::from(hex_project::TrackCommand::FreezeTrack {
            track,
            path: PathBuf::from("frozen.wav"),
            start: 0,
            duration: 128,
            frames: 128,
        });
        assert!(validate_command_media(&freeze_cmd).is_err());
        assert!(session.command(freeze_cmd).is_err());

        // Offline asset in project has no resident/verified media backing in Session.
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported {
            track: offline_track,
            asset,
            ..
        } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "clip".into(),
                path: "clip.wav".into(),
                sample_rate: 48_000,
                frames: 64,
            }))
            .unwrap()
        else {
            panic!("import fixture");
        };
        let offline_project = editor
            .project()
            .clone()
            .with_offline_assets([asset])
            .unwrap();
        let mut offline_session =
            Session::from_loaded(offline_project, 8, 1024, Vec::new()).unwrap();
        assert!(
            offline_session
                .command(Command::from(
                    hex_project::TrackCommand::FreezeTrackWithAsset {
                        track: offline_track,
                        asset,
                        start: 0,
                        duration: 64,
                    }
                ))
                .is_err()
        );
    }
}
