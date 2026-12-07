//! Verified-graph staging, comparison, and device-gesture helpers on `Session`.

use super::*;

/// Borrowed source, worker, gesture, and insertion intent for
/// [`Session::stage_verified_graph_edit`].
pub(in crate::service) struct VerifiedGraphEditRequest<'a> {
    pub(in crate::service) state: &'a ViewState,
    pub(in crate::service) previous: Option<&'a hex_engine::PreparedRevision>,
    pub(in crate::service) sink: &'a mut dyn WorkerAudioSink,
    pub(in crate::service) document_intent: u64,
    pub(in crate::service) gesture: Option<&'a crate::device_gesture::GestureSnapshot>,
    pub(in crate::service) proposal_control: Option<Arc<PluginEffectControl>>,
}

struct VerifiedGraphStart<'a> {
    edit: StagedChange,
    operation: Operation,
    predecessor: hex_engine::AudioSourceContext,
    editor_revision: u64,
    previous: Option<&'a PreparedRevision>,
    document_intent: u64,
    retiring_gain: Option<DevicePreviewIdentity>,
    proposal_control: Option<Arc<PluginEffectControl>>,
}

impl Session {
    /// Select a fixed-row Verified Group reparent that Audio can de-click.
    /// The active source, page windows, and final candidate stay audio-owned.
    pub(in crate::service) fn should_stage_verified_group_route(
        &self,
        command: &Command,
        previous: Option<&PreparedRevision>,
    ) -> bool {
        let Some(hex_project::TrackCommand::ReparentTracks {
            tracks,
            destination,
        }) = command.unwrap_auto_group_color().as_track()
        else {
            return false;
        };
        let [leaf] = tracks.ids() else {
            return false;
        };
        let project = self.project();
        let fixed_row = match destination.parent_group {
            Some(group) => {
                destination.before.is_none() && group_history::fixed_entry(project, *leaf, group)
            }
            None => group_history::fixed_exit(project, *leaf, destination.before),
        };
        fixed_row && self.verified_group_route_inputs(previous)
    }

    fn verified_group_route_inputs(&self, previous: Option<&PreparedRevision>) -> bool {
        let Some(previous) = previous else {
            return false;
        };
        let project = self.project();
        if previous.arrangement().main_latency_frames() != 0
            || !previous.contains_streamed_sources()
            || previous.native_parameter_input_target().is_some()
            || previous.gain_recording_track().is_some()
            || previous.scalar_automation_binding().is_some()
            || project.has_gain_automation()
            || !project.session_cells().is_empty()
            || !project.return_tracks().is_empty()
            || !project.audio_feeds().is_empty()
            || !project.midi_routes().is_empty()
            || !project.sidechains().is_empty()
        {
            return false;
        }
        let vst3 = hex_lattice_contract::DeviceTypeId::from_static("hex.vst3");
        let plain_native_chain = |devices: &[hex_project::Device]| {
            devices.iter().all(|device| {
                device.state().type_id() != vst3
                    && device.modulation().is_empty()
                    && device.automation().is_empty()
            })
        };
        plain_native_chain(project.main_devices())
            && project.tracks().iter().all(|track| {
                track.instrument().is_none()
                    && track.midi_clips().is_empty()
                    && track.sends().is_empty()
                    && track.group_output_mutes().is_empty()
                    && plain_native_chain(track.devices())
                    && track.clips().iter().all(|clip| {
                        clip.audio_edit().is_none()
                            && self.verified_sources.contains_key(&clip.asset())
                    })
            })
    }

    fn verified_graph_predecessor(
        &self,
        state: &ViewState,
    ) -> Result<hex_engine::AudioSourceContext, SessionError> {
        let predecessor = state
            .canonical_audio_source
            .as_ref()
            .filter(|source| {
                source.audio_mode() == DocumentAudioMode::VerifiedStreaming
                    && source.matches_session_sources(self)
            })
            .ok_or(SessionError::Invalid("verified graph edit source changed"))?
            .context();
        if state.project.as_ref() != self.project()
            || state.audio_authoring_revision(predecessor) != Some(state.revision)
        {
            return Err(SessionError::Invalid(
                "verified graph edit authoring revision changed",
            ));
        }
        Ok(predecessor)
    }

    pub(in crate::service) fn has_verified_hosted_history(&self, redo: bool) -> bool {
        self.editor
            .inspect_history(redo, hosted_membership_operation)
            .flatten()
            .is_some()
    }

    pub(in crate::service) fn stage_verified_group_history(
        &mut self,
        redo: bool,
        state: &ViewState,
        previous: Option<&PreparedRevision>,
        sink: &mut dyn WorkerAudioSink,
        document_intent: u64,
    ) -> Result<Option<Pending>, SessionError> {
        let Some(command) = self
            .editor
            .inspect_history(redo, group_history::command)
            .flatten()
        else {
            return Ok(None);
        };
        if !self.verified_group_route_inputs(previous) {
            return Ok(None);
        }
        let Some(edge) = group_history::stage(&mut self.editor, redo, command)? else {
            return Ok(None);
        };
        let predecessor = self.verified_graph_predecessor(state)?;
        self.start_verified_graph_edit(
            VerifiedGraphStart {
                edit: StagedChange::History(edge),
                operation: Operation::VerifiedGroupHistory,
                predecessor,
                editor_revision: state.revision,
                previous,
                document_intent,
                retiring_gain: None,
                proposal_control: None,
            },
            sink,
        )
        .map(Some)
    }

    pub(in crate::service) fn stage_verified_hosted_history(
        &mut self,
        redo: bool,
        state: &ViewState,
        previous: Option<&PreparedRevision>,
        sink: &mut dyn WorkerAudioSink,
        document_intent: u64,
    ) -> Result<Pending, SessionError> {
        let predecessor = self.verified_graph_predecessor(state)?;
        let edge = self
            .editor
            .stage_history(redo)?
            .ok_or(SessionError::Invalid(
                "verified device history target changed",
            ))?;
        let operation = if main_history::replaces_one_main(self.project(), edge.project())
            || hosted_replacement_history::replaces_one_return(self.project(), edge.project())
            || hosted_replacement_history::replaces_one_track(self.project(), edge.project())
        {
            GraphEditOperation::ReplaceDevice
        } else {
            hosted_membership_operation(self.project(), edge.project()).ok_or(
                SessionError::Invalid("verified device history target changed"),
            )?
        };
        self.start_verified_graph_edit(
            VerifiedGraphStart {
                edit: StagedChange::History(edge),
                operation: Operation::HostedHistory(operation),
                predecessor,
                editor_revision: state.revision,
                previous,
                document_intent,
                retiring_gain: None,
                proposal_control: None,
            },
            sink,
        )
    }

    pub(in crate::service) fn stage_verified_graph_edit(
        &mut self,
        command: Command,
        request: VerifiedGraphEditRequest<'_>,
    ) -> Result<Option<Pending>, SessionError> {
        let VerifiedGraphEditRequest {
            state,
            previous,
            sink,
            document_intent,
            gesture,
            proposal_control,
        } = request;
        crate::validate_command_media(&command)?;
        let predecessor = self.verified_graph_predecessor(state)?;
        let clipboard = matches!(
            command.as_device(),
            Some(hex_project::DeviceCommand::PasteDevices { .. })
        );
        let operation = if is_tempo_edit(&command) {
            Operation::Tempo
        } else if clipboard {
            Operation::Device(GraphEditOperation::InsertDevice)
        } else if proposal_control.is_some()
            && matches!(
                command.as_device(),
                Some(
                    hex_project::DeviceCommand::ReplaceMainDevice { .. }
                        | hex_project::DeviceCommand::ReplaceReturnDevice { .. }
                        | hex_project::DeviceCommand::ReplaceTrackDevice { .. }
                )
            )
        {
            Operation::Device(GraphEditOperation::ReplaceDevice)
        } else if self.should_stage_verified_group_route(&command, previous) {
            Operation::Device(GraphEditOperation::MoveTrack)
        } else {
            Operation::Device(
                catalog_graph_edit_operation(&command, proposal_control.is_some())
                    .ok_or(SessionError::Invalid("unsupported staged graph edit"))?,
            )
        };
        let edit = self.editor.stage_edit(command)?;
        let operation = if clipboard
            && hosted_membership_operation(self.project(), edit.project())
                == Some(GraphEditOperation::InsertDevice)
        {
            Operation::HostedClipboard
        } else {
            operation
        };
        let tempo_cut = matches!(operation, Operation::Tempo);
        if (tempo_cut
            || operation.device() == Some(GraphEditOperation::MoveDevice)
            || proposal_control.is_some())
            && edit.project() == self.project()
        {
            return Ok(None);
        }
        let retiring_gain = gesture
            .filter(|active| {
                operation.device() == Some(GraphEditOperation::RemoveTrack)
                    && active.target.track_gain_anchor().is_some_and(|track| {
                        edit.project().track(track).is_none()
                            || active.track_gains.as_ref().is_some_and(|group| {
                                group
                                    .entries()
                                    .any(|(member, _)| edit.project().track(member).is_none())
                            })
                    })
            })
            .map(|active| DevicePreviewIdentity {
                project_generation: predecessor.project_generation,
                key: active.key,
                sequence: active.sequence,
                canonical_revision: state.revision,
            });
        self.start_verified_graph_edit(
            VerifiedGraphStart {
                edit: StagedChange::Command(edit),
                operation,
                predecessor,
                editor_revision: state.revision,
                previous,
                document_intent,
                retiring_gain,
                proposal_control,
            },
            sink,
        )
        .map(Some)
    }

    fn start_verified_graph_edit(
        &self,
        start: VerifiedGraphStart<'_>,
        sink: &mut dyn WorkerAudioSink,
    ) -> Result<Pending, SessionError> {
        let VerifiedGraphStart {
            edit,
            operation,
            predecessor,
            editor_revision,
            previous,
            document_intent,
            retiring_gain,
            proposal_control,
        } = start;
        let next = editor_revision
            .checked_add(1)
            .ok_or(SessionError::Invalid("editor revision exhausted"))?;
        let source = Arc::new(CanonicalAudioSourceSnapshot::capture(
            &Arc::new(edit.project().clone()),
            predecessor.project_generation,
            next,
            self,
        ));
        let tempo_cut = matches!(operation, Operation::Tempo);
        let hosted_sources = match operation {
            Operation::HostedHistory(GraphEditOperation::InsertDevice)
                if main_history::restores_one_main(self.project(), edit.project())
                    || hosted_effect_history::restores_one_track_or_return(
                        self.project(),
                        edit.project(),
                    ) =>
            {
                HostedSources::RunningHistory
            }
            Operation::HostedHistory(GraphEditOperation::RemoveDevice)
                if main_history::restores_one_main(edit.project(), self.project())
                    || hosted_effect_history::restores_one_track_or_return(
                        edit.project(),
                        self.project(),
                    ) =>
            {
                HostedSources::RunningHistory
            }
            Operation::HostedHistory(GraphEditOperation::ReplaceDevice) => {
                HostedSources::RunningHistory
            }
            Operation::HostedHistory(_) => HostedSources::PausedHistory,
            Operation::HostedClipboard => HostedSources::Clipboard,
            _ => HostedSources::InstalledOnly,
        };
        let begin_before_projection = tempo_cut || hosted_sources != HostedSources::InstalledOnly;
        let attempt = VerifiedGraphEditAttempt::new(
            source,
            predecessor,
            retiring_gain,
            None,
            tempo_cut,
            hosted_sources,
            proposal_control,
        );
        if begin_before_projection {
            // Keep the exact predecessor before timing projection or private hosted preparation.
            sink.begin_verified_graph_edit(attempt.clone())
                .map_err(SessionError::NativeAudio)?;
        }
        let prepared = self.prepare_verified_edit_revision(
            edit.project(),
            previous,
            attempt.source().context(),
            Some(&attempt),
            sink,
        );
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                if begin_before_projection {
                    sink.finish_verified_graph_edit(&attempt, false);
                }
                return Err(error);
            }
        };
        if !begin_before_projection {
            sink.begin_verified_graph_edit(attempt.clone())
                .map_err(SessionError::NativeAudio)?;
        }
        Ok(Pending {
            edit,
            prepared: Prepared::Verified {
                attempt,
                editor_revision: Arc::new(prepared),
            },
            confirmation: None,
            operation,
            cut_devices: None,
            cut_tracks: None,
            document_intent,
            plugin: None,
            proposal_control: None,
            publish_created: !matches!(
                operation,
                Operation::HostedHistory(_) | Operation::VerifiedGroupHistory
            ),
        })
    }

    pub(in crate::service) fn prepare_verified_edit_revision(
        &self,
        project: &Project,
        previous: Option<&PreparedRevision>,
        context: hex_engine::AudioSourceContext,
        attempt: Option<&VerifiedGraphEditAttempt>,
        sink: &mut dyn WorkerAudioSink,
    ) -> Result<PreparedRevision, SessionError> {
        let media = self.media_bank();
        let previous_session = previous.map(|artifact| artifact.session().as_ref());
        let input = ResidentEffectPreparation {
            import_cancellation: None,
            project,
            context,
            restoring_plugin_state: false,
            preparing_edit: true,
            power_on: None,
            running_power_off: None,
            hosted_move: None,
            reload_plugin_device: None,
        };
        let prepared = if input.requires_plugin_profile() {
            sink.prepare_verified_effects(input, attempt, &mut |effects| {
                crate::prepare_with_waveforms_using(
                    project,
                    &media,
                    &self.audio_transforms,
                    &self.audio_clip_waveforms,
                    || {
                        if media.verified.is_empty() {
                            effects.prepare_semantic_revision(
                                project,
                                &media.resident,
                                self.sine_table(),
                                previous_session,
                                &self.audio_transforms,
                            )
                        } else {
                            media.prepare_with_effects(
                                project,
                                self.sine_table(),
                                previous_session,
                                Some(effects),
                                Some(&self.audio_transforms),
                            )
                        }
                    },
                )
            })
            .map_err(SessionError::NativeAudio)?
        } else {
            crate::prepare_transition_with_waveforms(
                self.project(),
                project,
                previous,
                &media,
                self.sine_table(),
                &self.audio_transforms,
                &self.audio_clip_waveforms,
            )?
        };
        Ok(crate::tuning_prepared_transition(
            prepared,
            self.project(),
            project,
            previous,
        )?)
    }

    pub(in crate::service) fn command_verified_prepared_revision_with<T>(
        &mut self,
        command: Command,
        previous: Option<&PreparedRevision>,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        finish: impl FnOnce(&Project, &Project, &Arc<PreparedRevision>) -> Result<T, SessionError>,
    ) -> Result<(Created, (Arc<PreparedRevision>, T)), SessionError> {
        self.validate_prepared_command(&command)?;
        let edit = self.editor.stage_edit(command)?;
        let prepared = Arc::new(self.prepare_verified_edit_revision(
            edit.project(),
            previous,
            context,
            None,
            sink,
        )?);
        let completed = finish(self.project(), edit.project(), &prepared)?;
        let created = self.editor.commit_staged_edit(edit)?;
        Ok((created, (prepared, completed)))
    }

    pub(in crate::service) fn comparison_command_verified(
        &mut self,
        command: Command,
        previous: Option<&Arc<PreparedRevision>>,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
    ) -> Result<
        (
            Created,
            crate::comparison_transition::ComparisonTransition<()>,
        ),
        SessionError,
    > {
        if !matches!(
            command.as_device(),
            Some(hex_project::DeviceCommand::CompareDevice { .. })
        ) {
            return Err(SessionError::Invalid("comparison command required"));
        }
        let edit = self.editor.stage_edit(command)?;
        let transition = crate::comparison_transition::prepare_comparison(
            self.project(),
            edit.project(),
            previous,
            || {
                let prepared = self.prepare_verified_edit_revision(
                    edit.project(),
                    previous.map(Arc::as_ref),
                    context,
                    None,
                    sink,
                )?;
                Ok((Arc::new(prepared), ()))
            },
        )?;
        let created = self.editor.commit_staged_edit(edit)?;
        Ok((created, transition))
    }

    pub(in crate::service) fn comparison_history_verified<T>(
        &mut self,
        redo: bool,
        previous: Option<&Arc<PreparedRevision>>,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        finish: impl FnOnce(&Project, &Project, &Arc<PreparedRevision>) -> Result<T, SessionError>,
    ) -> Result<Option<crate::comparison_transition::ComparisonTransition<T>>, SessionError> {
        let Some(edge) = self.editor.stage_history(redo)? else {
            return Ok(None);
        };
        if let Some(previous) = previous
            && crate::device_comparison::metadata_pair(self.project(), edge.project())?
        {
            self.editor.commit_staged_history(edge)?;
            return Ok(Some(crate::comparison_transition::ComparisonTransition {
                prepared: Arc::clone(previous),
                completed: None,
                metadata_only: true,
            }));
        }
        let prepared = Arc::new(self.prepare_verified_edit_revision(
            edge.project(),
            previous.map(Arc::as_ref),
            context,
            None,
            sink,
        )?);
        let completed = finish(self.project(), edge.project(), &prepared)?;
        self.editor.commit_staged_history(edge)?;
        Ok(Some(crate::comparison_transition::ComparisonTransition {
            prepared,
            completed: Some(completed),
            metadata_only: false,
        }))
    }

    pub(in crate::service) fn verified_device_gesture_operation(
        &mut self,
        operation: crate::device_gesture::GesturePreparation,
        previous: Option<&Arc<PreparedRevision>>,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
    ) -> crate::device_gesture::PreparedGesture {
        match operation {
            crate::device_gesture::GesturePreparation::Plugin(_) => Err(SessionError::Invalid(
                "plugin gestures require native host preparation",
            )),
            crate::device_gesture::GesturePreparation::Preview(draft)
            | crate::device_gesture::GesturePreparation::UnchangedPairPreview(draft) => {
                let command = crate::device_gesture::command_for_snapshot(self, draft)?;
                self.validate_prepared_command(&command)?;
                let mut preview = hex_project::Editor::new(self.project().clone(), 1)?;
                preview.execute(command)?;
                let prepared = self.prepare_verified_edit_revision(
                    preview.project(),
                    previous.map(Arc::as_ref),
                    context,
                    None,
                    sink,
                )?;
                Ok(Some((
                    Arc::new(preview.project().clone()),
                    Arc::new(prepared),
                )))
            }
            crate::device_gesture::GesturePreparation::Commit(draft) => {
                let command = crate::device_gesture::command_for_snapshot(self, draft)?;
                self.validate_prepared_command(&command)?;
                let edit = self.editor.stage_edit(command)?;
                let prepared = self.prepare_verified_edit_revision(
                    edit.project(),
                    previous.map(Arc::as_ref),
                    hex_engine::AudioSourceContext {
                        editor_revision: context.editor_revision.saturating_add(1),
                        ..context
                    },
                    None,
                    sink,
                )?;
                self.editor.commit_staged_edit(edit)?;
                Ok(Some((Arc::new(self.project().clone()), Arc::new(prepared))))
            }
            crate::device_gesture::GesturePreparation::Restore(_) => {
                Ok(previous
                    .map(|prepared| (Arc::new(self.project().clone()), Arc::clone(prepared))))
            }
        }
    }
}
