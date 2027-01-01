//! Section history/marker operations and resident audio command/history transitions.
use super::super::*;

impl Session {
    /// Validate a structural no-op without invoking the resource-free legacy
    /// compiler on private sampler sources. The existing admitted prepared owner
    /// remains authoritative; neither publication nor history is created.
    pub(in crate::service) fn section_noop_revision(
        &mut self,
        command: Command,
        current: &Snapshot,
    ) -> Result<(Created, Arc<PreparedRevision>), SessionError> {
        self.editor
            .execute_prepared_transition(command, |source, target| {
                if source != target {
                    return Err(SessionError::Invalid(
                        "section no-op changed canonical state",
                    ));
                }
                Ok(Arc::clone(&current.prepared))
            })
    }

    /// The next Undo/Redo step changes only section markers (Pulse #3823).
    pub(in crate::service) fn section_history_marker_only(&self, redo: bool) -> bool {
        !self.editor.next_section_history_requires_publication(redo)
            && self
                .editor
                .inspect_history(redo, |source, target| {
                    source.arrangement_sections() != target.arrangement_sections()
                        && source.differs_only_in_arrangement_sections(target)
                })
                .unwrap_or(false)
    }
    /// Marker-only section edits and their history steps change no playback
    /// input (Pulse #3823). Commit canonically and republish the current
    /// resident preparation under the new editor revision. Publication still
    /// runs because the native source context must follow the revision; only
    /// `prepare_transition` is skipped. A failed publication leaves the current
    /// snapshot and history unchanged.
    pub(in crate::service) fn section_marker_transition(
        &mut self,
        command: Option<Command>,
        redo: bool,
        resident: ResidentSinkContext<'_>,
        current: &mut Snapshot,
        phases: &mut crate::service::diagnostics::SectionPhases,
    ) -> Result<Option<(Created, Arc<PreparedRevision>)>, SessionError> {
        let ResidentSinkContext {
            context,
            sink,
            admission,
        } = resident;
        let started = Instant::now();
        let mut publish_time = Duration::ZERO;
        let inputs = Inputs {
            native_parameter_input: None,
            plugin_effect: None,
            device_insert_control: None,
            restoring_plugin_state: false,
            preparing_edit: false,
            power_on: None,
            running_power_off: None,
            hosted_move: None,
            reload_plugin_device: None,
            stopped_history: false,
            predecessor: None,
            native: NativeSamplerSources::Committed(&self.native_assets),
            limits: self.native_reservation.ok_or(SessionError::Invalid(
                "resident resource reservation unavailable",
            ))?,
            max_frames: self.max_resident_frames,
            shutdown: &self.shutdown,
            cancel: None,
            admission,
            current: None,
            legacy: self
                .media
                .values()
                .flat_map(|m| [&m.source_audio, &m.audio])
                .collect(),
        };
        let mut finish_context = context;
        let publish = |source: &Project, project: &Project| {
            if !source.differs_only_in_arrangement_sections(project) {
                return Err(SessionError::Invalid(
                    "section marker edit changed playback input",
                ));
            }
            let changed = !std::ptr::eq(source, project);
            let publish_context = if !changed {
                hex_engine::AudioSourceContext {
                    editor_revision: context.editor_revision.saturating_sub(1),
                    ..context
                }
            } else {
                context
            };
            finish_context = publish_context;
            let previous_context = current.prepared_context;
            current.prepared_context = publish_context;
            let publish_started = Instant::now();
            let published = inputs.publish(current, project, sink, publish_context);
            publish_time = publish_started.elapsed();
            if let Err(error) = published {
                current.prepared_context = previous_context;
                return Err(error);
            }
            Ok(Arc::clone(&current.prepared))
        };
        let result = match command {
            Some(command) => self
                .editor
                .execute_prepared_transition(command, publish)
                .map(Some),
            None => if redo {
                self.editor.redo_prepared_transition(publish)
            } else {
                self.editor.undo_prepared_transition(publish)
            }
            .map(|prepared| prepared.map(|prepared| (Created::None, prepared))),
        };
        let finish_started = Instant::now();
        sink.finish_resident_effect_edit(finish_context, result.is_ok());
        phases.finish = finish_started.elapsed();
        phases.publish = publish_time;
        phases.edit = (finish_started - started).saturating_sub(publish_time);
        result
    }
    pub(in crate::service) fn section_history_requires_publication(&self, redo: bool) -> bool {
        self.editor.next_section_history_requires_publication(redo)
            || self
                .editor
                .inspect_history(redo, |source, target| {
                    // Automatic first-section creation/resize/clearing tracks ordinary clip,
                    // tempo, and meter edits in the same undo step while both endpoints remain
                    // non-Manual. Structural section edits always set `section_publication` and
                    // transition to `Manual`.
                    let auto_only = source.auto_first_section()
                        != hex_project::AutoFirstSection::Manual
                        && target.auto_first_section() != hex_project::AutoFirstSection::Manual;
                    !auto_only
                        && source.arrangement_sections() != target.arrangement_sections()
                        && (source.tracks() != target.tracks()
                            || source.tempo_map() != target.tempo_map()
                            || source.meter_map() != target.meter_map())
                })
                .unwrap_or(false)
    }
    pub(in crate::service) fn section_snapshot(
        &mut self,
        command: Option<Command>,
        redo: bool,
        position: ArrangementEditPosition,
        resident: ResidentSinkContext<'_>,
        current: Option<&Snapshot>,
        phases: &mut crate::service::diagnostics::SectionPhases,
    ) -> Result<Option<(Created, Snapshot)>, SessionError> {
        let cursor = if position.playing {
            None
        } else {
            Some(self.project().tempo_map().frame_to_beat(position.frame)?)
        };
        let section_loop = position
            .section_loop
            .map(|region| -> Result<_, SessionError> {
                Ok((
                    self.project().tempo_map().frame_to_beat(region.start())?,
                    self.project().tempo_map().frame_to_beat(region.end())?,
                ))
            })
            .transpose()?;
        let transition = match command {
            Some(command) => Transition::SectionCommand {
                command: Box::new(command),
                cursor,
                section_loop,
            },
            None => Transition::SectionHistory {
                redo,
                cursor,
                section_loop,
            },
        };
        self.resident_transition_timed(transition, resident, current, None, Some(phases))
    }
    #[cfg(test)]
    pub(in crate::service) fn command_resident_snapshot(
        &mut self,
        command: Command,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<(Created, Snapshot), SessionError> {
        self.command_resident_snapshot_timed(
            command,
            None,
            ResidentSinkContext {
                context,
                sink,
                admission,
            },
            current,
            None,
        )
    }

    /// Keep the same input only across adoption of its delivered take. A
    /// replacement output must publish the exact target at its new revision.
    pub(in crate::service) fn device_take_resident_snapshot(
        &mut self,
        command: Command,
        target: crate::service::native_automation_recording::TakePublication,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<(Created, Snapshot), SessionError> {
        self.command_resident_snapshot_timed(
            command,
            Some(target),
            ResidentSinkContext {
                context,
                sink,
                admission,
            },
            current,
            None,
        )
    }

    pub(in crate::service) fn command_resident_snapshot_timed(
        &mut self,
        command: Command,
        take: Option<crate::service::native_automation_recording::TakePublication>,
        resident: ResidentSinkContext<'_>,
        current: Option<&Snapshot>,
        phases: Option<&mut crate::service::diagnostics::SectionPhases>,
    ) -> Result<(Created, Snapshot), SessionError> {
        let command = Box::new(command);
        let (transition, missing) = match take {
            Some(target) => (
                Transition::DeviceAutomationTake { command, target },
                "native automation take produced no transition",
            ),
            None => (
                Transition::Command(command),
                "resident command produced no transition",
            ),
        };
        self.resident_transition_timed(transition, resident, current, None, phases)?
            .ok_or(SessionError::Invalid(missing))
    }

    /// Publish all lanes against the same resident instruments and hosted
    /// processors as a normal edit, with one candidate and one undo edge.
    pub(in crate::service) fn automation_pass_resident_snapshot(
        &mut self,
        mut pass: crate::automation_pass::AutomationPassCommit,
        resident: ResidentSinkContext<'_>,
        current: Option<&Snapshot>,
    ) -> Result<Snapshot, SessionError> {
        pass.automation_commands.extend(pass.mode_downgrade);
        for command in &pass.automation_commands {
            crate::validate_command_media(command)?;
        }
        self.resident_transition_timed(
            Transition::AutomationPass(pass.automation_commands),
            resident,
            current,
            None,
            None,
        )?
        .map(|(_, snapshot)| snapshot)
        .ok_or(SessionError::Invalid(
            "automation pass produced no transition",
        ))
    }

    pub(in crate::service) fn plugin_parameter_resident_snapshot(
        &mut self,
        commit: PluginParameterCommit,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<Snapshot, SessionError> {
        self.resident_transition(
            Transition::PluginParameter(commit),
            context,
            sink,
            admission,
            current,
            None,
        )?
        .map(|(_, snapshot)| snapshot)
        .ok_or(SessionError::Invalid(
            "plugin parameter produced no transition",
        ))
    }

    pub(in crate::service) fn plugin_effect_resident_snapshot(
        &mut self,
        command: Command,
        control: Arc<PluginEffectControl>,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<(Created, Snapshot), SessionError> {
        self.resident_transition(
            Transition::PluginEffect {
                command: Box::new(command),
                control,
            },
            context,
            sink,
            admission,
            current,
            None,
        )?
        .ok_or(SessionError::Invalid(
            "plugin effect produced no transition",
        ))
    }
    /// A same-audio A/B edge retains its proved compiler owner and existing correlation binding.
    /// An audible edge constructs/admit/enqueues before the Editor's reserved canonical commit.
    pub(in crate::service) fn comparison_resident_snapshot(
        &mut self,
        command: Command,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
        reuse: bool,
    ) -> Result<
        (
            Created,
            crate::comparison_transition::ComparisonTransition<Snapshot>,
        ),
        SessionError,
    > {
        if !matches!(
            command.as_device(),
            Some(hex_project::DeviceCommand::CompareDevice { .. })
        ) {
            return Err(SessionError::Invalid("comparison command required"));
        }
        let inputs = Inputs {
            native_parameter_input: None,
            plugin_effect: None,
            device_insert_control: None,
            restoring_plugin_state: false,
            preparing_edit: true,
            power_on: None,
            running_power_off: None,
            hosted_move: None,
            reload_plugin_device: None,
            stopped_history: true,
            predecessor: None,
            native: NativeSamplerSources::Committed(&self.native_assets),
            limits: self.native_reservation.ok_or(SessionError::Invalid(
                "resident resource reservation unavailable",
            ))?,
            max_frames: self.max_resident_frames,
            shutdown: &self.shutdown,
            cancel: None,
            admission,
            current,
            legacy: self
                .media
                .values()
                .flat_map(|media| [&media.source_audio, &media.audio])
                .collect(),
        };
        let media = self.media_bank();
        let table = self.sine_table();
        let transforms = &self.audio_transforms;
        let waveforms = &self.audio_clip_waveforms;
        let mut finish_context = context;
        let result = self
            .editor
            .execute_prepared_transition(command, |source, target| {
                crate::comparison_transition::prepare_comparison(
                    source,
                    target,
                    current.filter(|_| reuse).map(|snapshot| &snapshot.prepared),
                    || {
                        // Unknown previous audio correlation cannot justify reusing a no-op compiler
                        // owner, but it still must publish at the unchanged authored revision.
                        let context = if source == target {
                            hex_engine::AudioSourceContext {
                                editor_revision: context.editor_revision.saturating_sub(1),
                                ..context
                            }
                        } else {
                            context
                        };
                        finish_context = context;
                        let mut snapshot = inputs.prepare_transition(
                            source,
                            target,
                            false,
                            sink,
                            CompileResources {
                                media: &media,
                                table: Arc::clone(&table),
                                transforms,
                                waveforms,
                            },
                            context,
                        )?;
                        snapshot.source_origin = ResidentSourceOrigin::CanonicalCandidate;
                        inputs.publish(&mut snapshot, target, sink, context)?;
                        Ok((Arc::clone(&snapshot.prepared), snapshot))
                    },
                )
            });
        sink.finish_resident_effect_edit(finish_context, result.is_ok());
        result
    }
    pub(in crate::service) fn history_resident_snapshot(
        &mut self,
        redo: bool,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<Option<Snapshot>, SessionError> {
        self.resident_transition(
            Transition::History { redo },
            context,
            sink,
            admission,
            current,
            None,
        )
        .map(|result| result.map(|(_, snapshot)| snapshot))
    }
    pub(super) fn resident_transition(
        &mut self,
        transition: Transition,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Option<(Created, Snapshot)>, SessionError> {
        self.resident_transition_timed(
            transition,
            ResidentSinkContext {
                context,
                sink,
                admission,
            },
            current,
            cancel,
            None,
        )
    }
    /// `phases` receives control-worker durations; `edit` is the remainder of
    /// the canonical transition around preparation and publication.
    pub(in crate::service::resident_audio) fn resident_transition_timed(
        &mut self,
        transition: Transition,
        resident: ResidentSinkContext<'_>,
        current: Option<&Snapshot>,
        cancel: Option<&AtomicBool>,
        phases: Option<&mut crate::service::diagnostics::SectionPhases>,
    ) -> Result<Option<(Created, Snapshot)>, SessionError> {
        let ResidentSinkContext {
            context,
            sink,
            admission,
        } = resident;
        let started = Instant::now();
        let mut prepare_time = Duration::ZERO;
        let mut publish_time = Duration::ZERO;
        if let Transition::Command(command)
        | Transition::PasteAuditionCommand { command, .. }
        | Transition::DeviceAutomationTake { command, .. }
        | Transition::PluginEffect { command, .. }
        | Transition::MidiCommand(command)
        | Transition::SectionCommand { command, .. } = &transition
        {
            crate::validate_command_media(command)?;
            match command.as_ref() {
                Command::Clip(cmd) => {
                    if let hex_project::ClipCommand::PlaceClip { asset, .. } = cmd.as_ref()
                        && self.native_assets.contains(*asset)
                        && !self.media.contains_key(asset)
                    {
                        return Err(SessionError::DeviceAssetClipUnsupported(*asset));
                    }
                }
                Command::Track(cmd) => {
                    if let hex_project::TrackCommand::FreezeTrackWithAsset { asset, .. } =
                        cmd.as_ref()
                    {
                        if self.native_assets.contains(*asset) {
                            return Err(SessionError::DeviceAssetClipUnsupported(*asset));
                        }
                        if !self.media.contains_key(asset)
                            && !self.verified_sources.contains_key(asset)
                        {
                            return Err(SessionError::Invalid(
                                "frozen track asset requires resident or verified prepared media",
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
        let plugin_control = match &transition {
            Transition::PluginEffect { control, .. } => Some(Arc::clone(control)),
            _ => None,
        };
        let recording_change = match &transition {
            Transition::Command(command)
                if matches!(
                    command.as_track(),
                    Some(hex_project::TrackCommand::ToggleLoopRegion)
                ) =>
            {
                Some(RecordingChange::ToggleLoop)
            }
            Transition::Command(command) if is_recording_track_mix(command) => {
                Some(RecordingChange::TrackMix)
            }
            _ => None,
        };
        let native_parameter_input = match &transition {
            _ if matches!(recording_change, Some(RecordingChange::ToggleLoop)) => {
                current.and_then(|s| s.prepared.native_parameter_input_target())
            }
            // A global take must not turn its last touched parameter into
            // an exclusive arm on the successor graph.
            Transition::DeviceAutomationTake { target, .. } => target.native().filter(|input| {
                current.and_then(|s| s.prepared.native_parameter_input_target()) == Some(*input)
            }),
            _ => None,
        };
        let inputs = Inputs {
            native_parameter_input,
            plugin_effect: plugin_control.as_deref(),
            device_insert_control: None,
            restoring_plugin_state: false,
            preparing_edit: !matches!(&transition, Transition::PluginEffect { .. }),
            power_on: None,
            running_power_off: None,
            hosted_move: None,
            reload_plugin_device: None,
            stopped_history: !matches!(
                &transition,
                Transition::BounceHistory { .. }
                    | Transition::SectionCommand { .. }
                    | Transition::SectionHistory { .. }
            ),
            predecessor: None,
            native: NativeSamplerSources::Committed(&self.native_assets),
            limits: self.native_reservation.ok_or(SessionError::Invalid(
                "resident resource reservation unavailable",
            ))?,
            max_frames: self.max_resident_frames,
            shutdown: &self.shutdown,
            cancel,
            admission,
            current,
            legacy: self
                .media
                .values()
                .flat_map(|m| [&m.source_audio, &m.audio])
                .collect(),
        };
        let media = self.media_bank();
        let table = self.sine_table();
        let transforms = &self.audio_transforms;
        let waveforms = &self.audio_clip_waveforms;
        let bounce_position = match &transition {
            Transition::BounceHistory { position, .. } => Some(*position),
            _ => None,
        };
        let stopped_cursor = match &transition {
            Transition::SectionCommand { cursor, .. }
            | Transition::SectionHistory { cursor, .. } => *cursor,
            _ => None,
        };
        let section_loop = match &transition {
            Transition::SectionCommand { section_loop, .. }
            | Transition::SectionHistory { section_loop, .. } => *section_loop,
            _ => None,
        };
        let section_transition = matches!(
            &transition,
            Transition::SectionCommand { .. } | Transition::SectionHistory { .. }
        );
        // A rejected hosted handoff must leave history and the visible mixer
        // on the graph that is still audible.
        let history_or_switch = matches!(&transition, Transition::History { .. })
            || matches!(&transition, Transition::Command(command)
                if crate::service::worker::is_track_switch(command));
        let plugin_parameter = matches!(&transition, Transition::PluginParameter(_))
            || matches!(
                &transition,
                Transition::DeviceAutomationTake {
                    target: crate::service::native_automation_recording::TakePublication::Vst3,
                    ..
                }
            );
        let paste_audition = match &transition {
            Transition::PasteAuditionCommand {
                track,
                frame,
                timing,
                ..
            } => Some((*track, *frame, timing.clone())),
            _ => None,
        };
        let explicit_tuning = matches!(
            &transition,
            Transition::Command(command)
                if matches!(command.as_track(), Some(hex_project::TrackCommand::SetTuning(..)))
        );
        let mut finish_context = context;
        let mut incremental = None;
        // An audition or gesture can carry one-shot state. Only a plain
        // canonical publication can be rebuilt from this same prepared owner.
        let retryable_source = matches!(
            &transition,
            Transition::History { .. } | Transition::Command(_) | Transition::MidiOverdub { .. }
        );
        let mut source_confirmation = Duration::ZERO;
        let mut prepare = |source: &Project, project: &Project| {
            let changed = !std::ptr::eq(source, project);
            let context = if !changed {
                hex_engine::AudioSourceContext {
                    editor_revision: context.editor_revision.saturating_sub(1),
                    ..context
                }
            } else {
                context
            };
            finish_context = context;
            let prepare_started = Instant::now();
            let (mut snapshot, reused) = inputs.prepare_with_deferred_resources(
                project,
                sink,
                || CompileResources {
                    media: &media,
                    table: Arc::clone(&table),
                    transforms,
                    waveforms,
                },
                PrepareOptions {
                    tuning_source: Some((source, explicit_tuning)),
                    ..Default::default()
                },
                context,
            )?;
            incremental = Some(reused);
            snapshot.source_origin = ResidentSourceOrigin::CanonicalCandidate;
            let publish_started = Instant::now();
            prepare_time = publish_started - prepare_started;
            if let Some(position) = bounce_position {
                inputs.publish_fenced_bounce(&mut snapshot, project, sink, context, position)?;
            } else if let Some(cursor) = stopped_cursor {
                let accepted = inputs.publish_stopped_section(
                    &mut snapshot,
                    project,
                    sink,
                    context,
                    cursor,
                )?;
                sink.confirm_section_edit_recovery(context, accepted)
                    .map_err(SessionError::NativeAudio)?;
            } else if section_transition {
                // A changed tempo map or relocated instrument MIDI no longer
                // refuses here: the callback's live handoff restarts audio at
                // the musically equivalent cursor instead (Pulse #3774).
                // Keep the launched loop at its musical timeline range. A section
                // move changes the music under that range, never teleports transport.
                let region = section_loop
                    .map(|(start, end)| -> Result<_, SessionError> {
                        Ok(hex_project::LoopRegion::new(
                            project.tempo_map().beat_to_frame(start)?,
                            project.tempo_map().beat_to_frame(end)?,
                            true,
                        )?)
                    })
                    .transpose()?;
                let requires_preroll = snapshot.prepared.arrangement_seek_requires_preroll();
                let accepted = inputs.publish_tagged_with_loop(
                    &mut snapshot,
                    project,
                    sink,
                    ResidentPublicationMetadata {
                        source_origin: crate::service::ResidentSourceOrigin::Unknown,
                        clip_preview: None,
                        context,
                        device_preview: None,
                        tuning_preview: None,
                        seek_request: None,
                        stopped_restore: false,
                        computer_keyboard_request: None,
                        gain_recording_track: None,
                        requires_preroll,
                    },
                    ResidentPublicationPolicy::ArrangementEdit,
                    region,
                )?;
                sink.confirm_section_edit_recovery(context, accepted)
                    .map_err(SessionError::NativeAudio)?;
            } else {
                let accepted = if changed && let Some(change) = recording_change {
                    inputs.publish_recording_change(
                        &mut snapshot,
                        project,
                        sink,
                        context,
                        change,
                    )?
                } else if changed
                    && let Some((target_track, target_frame, timing)) = paste_audition.as_ref()
                    && let Some((audition_track, midi)) =
                        pasted_clip_at(source, project, *target_track, *target_frame)
                {
                    let (policy, section_loop) = inherited_runtime(
                        sink,
                        context,
                        ResidentPublicationPolicy::InheritRuntime,
                    )?;
                    let mut playback = playback_with_loop(&snapshot, section_loop)?;
                    if let Some(clip) = midi {
                        playback.arm_midi_paste(audition_track, clip, *target_frame, timing);
                    } else {
                        playback.arm_browser_audition(
                            audition_track,
                            *target_frame,
                            timing.clone(),
                        );
                    }
                    let metadata = canonical_metadata(&snapshot, context);
                    inputs.publish_tagged_playback(
                        &mut snapshot,
                        project,
                        sink,
                        metadata,
                        policy,
                        playback,
                    )?
                } else {
                    inputs.publish(&mut snapshot, project, sink, context)?
                };
                if plugin_parameter {
                    sink.confirm_plugin_parameter_publication(context, accepted)
                        .map_err(|error| match error {
                            crate::service::PluginParameterGestureError::Refused(reason) => {
                                SessionError::NativeAudio(reason)
                            }
                            crate::service::PluginParameterGestureError::SourceLost(reason) => {
                                SessionError::PluginSourceLost(reason)
                            }
                        })?;
                } else if changed
                    && [source, project].into_iter().any(|project| {
                        (history_or_switch && project_has_vst3_devices(project))
                            || project.native_sources().iter().any(|unit| {
                                unit.receiver().is_some()
                                    && !unit.post_instrument_effects().is_empty()
                            })
                    })
                {
                    let started = Instant::now();
                    let confirmation = sink.confirm_source_effect_publication(context, accepted);
                    source_confirmation = started.elapsed();
                    if let Err(error) = confirmation {
                        let Some(failed) = snapshot.submission.filter(|_| retryable_source) else {
                            return Err(SessionError::NativeAudio(error));
                        };
                        let predecessor = sink
                            .source_page_retry_predecessor(failed)
                            .ok_or(SessionError::NativeAudio(error))?;
                        // Rebuild playback once while still inside the prepared
                        // edit. Neither the command nor history is replayed.
                        let metadata = canonical_metadata(&snapshot, context);
                        let retry = inputs.publish_tagged_with_policy(
                            &mut snapshot,
                            project,
                            sink,
                            metadata,
                            ResidentPublicationPolicy::InheritRuntimeAt(predecessor),
                        )?;
                        if !matches!(retry, ResidentPublicationAcceptance::Submitted { output_identity, audio_revision }
                            if output_identity == failed.output_identity && audio_revision > failed.audio_revision)
                        {
                            return Err(SessionError::NativeAudio(
                                "audio output changed · retry the edit after audio restarts".into(),
                            ));
                        }
                        let confirmation = sink.confirm_source_effect_publication(context, retry);
                        source_confirmation = started.elapsed();
                        confirmation.map_err(|reason| {
                            SessionError::NativeAudio(format!(
                                "{reason} · edit not applied · try again with playback paused"
                            ))
                        })?;
                    }
                }
            }
            publish_time = publish_started.elapsed();
            Ok(snapshot)
        };
        let result = match transition {
            Transition::MidiOverdub { clip, passes } => self
                .editor
                .execute_midi_overdub_prepared(clip, passes, prepare)
                .map(Some),
            Transition::AutomationPass(commands) => {
                let source = self.editor.project_arc();
                self.editor
                    .execute_many_prepared(commands, |candidate, _| prepare(&source, candidate))
                    .map(|(_, snapshot)| Some((Created::None, snapshot)))
            }
            Transition::PluginParameter(PluginParameterCommit::Captured { device, capture }) => {
                let PluginParameterCapture { before, after } = *capture;
                self.editor
                    .replace_captured_device_state(device, before, after, prepare)
                    .map(|snapshot| Some((Created::None, snapshot)))
            }
            Transition::Command(command)
            | Transition::PasteAuditionCommand { command, .. }
            | Transition::PluginParameter(PluginParameterCommit::Override(command))
            | Transition::DeviceAutomationTake { command, .. }
            | Transition::PluginEffect { command, .. }
            | Transition::SectionCommand { command, .. } => self
                .editor
                .execute_prepared_transition(*command, prepare)
                .map(Some),
            Transition::MidiCommand(command) => self
                .editor
                .execute_midi_prepared_transition(*command, prepare)
                .map(Some),
            Transition::History { redo }
            | Transition::SectionHistory { redo, .. }
            | Transition::BounceHistory { redo, .. } => {
                let result = if redo {
                    self.editor.redo_prepared_transition(prepare)
                } else {
                    self.editor.undo_prepared_transition(prepare)
                };
                result.map(|result| result.map(|snapshot| (Created::None, snapshot)))
            }
        };
        let finish_started = Instant::now();
        sink.finish_resident_effect_edit(finish_context, result.is_ok());
        if let Some(phases) = phases {
            phases.finish = finish_started.elapsed();
            phases.incremental = incremental;
            phases.source_confirmation = source_confirmation;
            phases.prepare = prepare_time;
            phases.publish = publish_time;
            phases.edit = (finish_started - started)
                .saturating_sub(prepare_time)
                .saturating_sub(publish_time);
        }
        result
    }
}

/// Prefer the destination, then source-track range pastes. Only a new clip
/// at the paste anchor needs onset recovery. Later clips play normally.
fn pasted_clip_at(
    source: &Project,
    project: &Project,
    target_track: hex_project::TrackId,
    target_frame: u64,
) -> Option<(hex_project::TrackId, Option<hex_project::ClipId>)> {
    project
        .track(target_track)
        .into_iter()
        .chain(
            project
                .tracks()
                .iter()
                .filter(|track| track.id() != target_track),
        )
        .find_map(|track| {
            if track.clips().iter().any(|clip| {
                clip.start() == target_frame
                    && clip.duration() > 0
                    && source.clip(clip.id()).is_none()
            }) {
                return Some((track.id(), None));
            }
            track
                .midi_clips()
                .iter()
                .find(|clip| {
                    project.tempo_map().beat_to_frame(clip.start()) == Ok(target_frame)
                        && source.midi_clip(clip.id()).is_none()
                })
                .map(|clip| (track.id(), Some(clip.id())))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::diagnostics::SectionPhases;
    use std::sync::atomic::AtomicBool;

    #[derive(Debug)]
    struct MarkerTestReceipt(ResidentGraphSubmission);

    impl DeviceInsertAudioReceipt for MarkerTestReceipt {
        fn submission(&self) -> ResidentGraphSubmission {
            self.0
        }

        fn state(&self) -> DeviceInsertAudioState {
            DeviceInsertAudioState::Installed
        }

        fn cancel(&self) -> bool {
            false
        }
    }

    #[derive(Default)]
    struct MarkerTestSink {
        revision: u64,
        active: Option<ResidentRuntimeLoop>,
        published: Vec<ResidentPublicationMetadata>,
        loop_source: Option<hex_engine::playback::RecordingLoopSource>,
        mix_source: Option<hex_engine::playback::RecordingEditSource>,
        finished: Vec<(hex_engine::AudioSourceContext, bool)>,
        refuse_next_publish: bool,
    }

    impl WorkerAudioSink for MarkerTestSink {
        fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
            Ok(48_000)
        }

        fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {}
        fn close(&mut self) {}
        fn poll(&mut self) {}

        fn resident_publication_enabled(&self) -> bool {
            true
        }

        fn confirms_device_inserts(&self) -> bool {
            true
        }

        fn resident_runtime_loop(
            &mut self,
            _: hex_engine::AudioSourceContext,
        ) -> Result<Option<ResidentRuntimeLoop>, String> {
            Ok(self.active)
        }

        fn device_insert_receipt(
            &mut self,
            submission: ResidentGraphSubmission,
        ) -> Option<Box<dyn DeviceInsertAudioReceipt>> {
            Some(Box::new(MarkerTestReceipt(submission)))
        }

        fn finish_resident_effect_edit(
            &mut self,
            context: hex_engine::AudioSourceContext,
            committed: bool,
        ) {
            self.finished.push((context, committed));
        }

        fn publish_resident_transition(
            &mut self,
            request: crate::service::ResidentPublicationRequest<'_>,
            _: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
        ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
            let crate::service::ResidentPublicationRequest {
                playback,
                metadata,
                policy,
                ..
            } = request;
            if self.refuse_next_publish {
                self.refuse_next_publish = false;
                return Err(Box::new(ResidentPublicationRefusal {
                    kind: ResidentPublicationFailure::Other,
                    playback,
                    error: "injected publication refusal".into(),
                }));
            }
            self.revision += 1;
            self.published.push(metadata);
            self.loop_source = playback.recording_loop_source();
            self.mix_source = playback.recording_mix_source();
            let installed = ResidentRuntimeLoop {
                output_identity: 1,
                audio_revision: self.revision,
                source_context: Some(metadata.context),
                source_origin: metadata.source_origin,
                section_loop: None,
            };
            if let ResidentPublicationPolicy::DeviceInsert { predecessor, .. } = policy {
                assert_eq!(Some(predecessor), self.active);
            } else {
                self.active = Some(installed);
            }
            Ok(ResidentPublicationAcceptance::Submitted {
                output_identity: installed.output_identity,
                audio_revision: installed.audio_revision,
            })
        }
    }

    fn resident_session_with_track() -> (Session, MarkerTestSink, Snapshot, hex_project::TrackId) {
        let mut session = Session::new(48_000, 16, 2_000_000)
            .unwrap()
            .with_native_reservation(crate::ResidentNativeReservation {
                storage: hex_engine::AudioStorageLedgerReservation {
                    data_rows: 256,
                    handle_rows: 64,
                    root_rows: 64,
                    max_retained_bytes: hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2,
                    max_construction_peak_bytes: hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES
                        * 3,
                },
                max_scan_frames: 2_000_000,
            })
            .unwrap();
        let mut sink = MarkerTestSink::default();
        let initial_ctx = hex_engine::AudioSourceContext {
            project_generation: 1,
            editor_revision: 1,
        };
        let (created, snapshot) = session
            .command_resident_snapshot(
                Command::from(hex_project::TrackCommand::AddTrack {
                    name: "audio 1".into(),
                }),
                initial_ctx,
                &mut sink,
                sampler_export::Admission::default(),
                None,
            )
            .unwrap();
        let Created::Track(track) = created else {
            panic!("expected created track");
        };
        assert_eq!(snapshot.prepared_context, initial_ctx);
        assert_eq!(
            snapshot.source_origin,
            ResidentSourceOrigin::CanonicalCandidate
        );
        (session, sink, snapshot, track)
    }

    #[test]
    fn track_mix_changes_name_only_the_current_canonical_recording_source() {
        use hex_project::TrackCommand::*;
        let (mut session, mut sink, mut current, track) = resident_session_with_track();
        for (command, carries) in [
            (ToggleMute(track), true),
            (ToggleMute(track), true),
            (
                ToggleSolo {
                    track,
                    exclusive: false,
                },
                true,
            ),
            (ClearAllSolos, true),
            (Gain { track, gain: 0.6 }, true),
            (
                Balance {
                    track,
                    balance: -0.5,
                },
                true,
            ),
            (
                RenameTrack {
                    track,
                    name: "different".into(),
                },
                false,
            ),
            (
                AddTrack {
                    name: "independent".into(),
                },
                false,
            ),
            (ToggleMute(track), false),
        ] {
            let previous = current.submission.unwrap();
            if !carries && matches!(command, ToggleMute(_)) {
                sink.active.as_mut().unwrap().audio_revision += 1;
            }
            let mut context = previous.context;
            context.editor_revision += 1;
            (_, current) = session
                .command_resident_snapshot(
                    Command::from(command),
                    context,
                    &mut sink,
                    sampler_export::Admission::default(),
                    Some(&current),
                )
                .unwrap();
            assert_eq!(
                sink.mix_source,
                carries.then_some(hex_engine::playback::RecordingEditSource {
                    output_identity: previous.output_identity,
                    audio_revision: previous.audio_revision,
                    context: previous.context,
                })
            );
            assert_eq!(sink.loop_source, None);
            assert_eq!(current.loop_predecessor, None);
        }
    }

    #[test]
    fn only_a_saved_loop_toggle_names_the_applied_recording_source() {
        use hex_project::TrackCommand::{SetLoopRegion, ToggleLoopRegion};
        let (mut session, mut sink, mut current, _) = resident_session_with_track();
        for (command, carries) in [
            (
                SetLoopRegion {
                    start: 5,
                    end: 1000,
                    enabled: true,
                },
                false,
            ),
            (ToggleLoopRegion, true),
            (ToggleLoopRegion, true),
            (
                SetLoopRegion {
                    start: 5,
                    end: 1000,
                    enabled: false,
                },
                false,
            ),
            (
                SetLoopRegion {
                    start: 10,
                    end: 1000,
                    enabled: true,
                },
                false,
            ),
        ] {
            let previous = current.submission.unwrap();
            let next = hex_engine::AudioSourceContext {
                editor_revision: previous.context.editor_revision + 1,
                ..previous.context
            };
            let (_, snapshot) = session
                .command_resident_snapshot(
                    Command::from(command),
                    next,
                    &mut sink,
                    sampler_export::Admission::default(),
                    Some(&current),
                )
                .unwrap();
            assert_eq!(
                sink.loop_source,
                carries.then_some(hex_engine::playback::RecordingLoopSource {
                    output_identity: previous.output_identity,
                    audio_revision: previous.audio_revision,
                    context: previous.context,
                })
            );
            assert_eq!(snapshot.loop_predecessor, carries.then_some(previous));
            current = snapshot;
        }

        // A preview or stale output is not the graph the worker last
        // submitted, even if it reports exactly the same project clock.
        for preview in [false, true] {
            let actual = sink.active.as_mut().unwrap();
            if preview {
                actual.source_origin = ResidentSourceOrigin::DevicePreview;
            } else {
                actual.audio_revision += 1;
            }
            let mut next = current.prepared_context;
            next.editor_revision += 1;
            (_, current) = session
                .command_resident_snapshot(
                    Command::from(ToggleLoopRegion),
                    next,
                    &mut sink,
                    sampler_export::Admission::default(),
                    Some(&current),
                )
                .unwrap();
            assert!(sink.loop_source.is_none());
        }
        let mut next = current.prepared_context;
        next.editor_revision += 1;
        session
            .history_resident_snapshot(
                false,
                next,
                &mut sink,
                sampler_export::Admission::default(),
                Some(&current),
            )
            .unwrap()
            .unwrap();
        assert!(
            sink.loop_source.is_none(),
            "undo is not a live transport toggle"
        );
    }

    #[test]
    fn section_marker_transition_keeps_prepared_context_aligned_for_device_edits() {
        let (mut session, mut sink, mut snapshot, track) = resident_session_with_track();
        let mut phases = SectionPhases::default();
        let add_ctx = hex_engine::AudioSourceContext {
            project_generation: 1,
            editor_revision: 2,
        };
        let Some((Created::ArrangementSection(section), _)) = session
            .section_marker_transition(
                Some(Command::from(
                    hex_project::SectionCommand::AddArrangementSection {
                        name: "verse".into(),
                        color: hex_project::ElementColor::Blue,
                        start: hex_project::BeatTime::ZERO,
                        end: hex_project::BeatTime::from_quarters(8).unwrap(),
                    },
                )),
                false,
                ResidentSinkContext {
                    context: add_ctx,
                    sink: &mut sink,
                    admission: sampler_export::Admission::default(),
                },
                &mut snapshot,
                &mut phases,
            )
            .unwrap()
        else {
            panic!("expected created section");
        };
        assert_eq!(snapshot.prepared_context, add_ctx);
        assert_eq!(
            sink.published.last().unwrap().source_origin,
            ResidentSourceOrigin::CanonicalCandidate
        );
        assert_eq!(
            snapshot.submission,
            Some(ResidentGraphSubmission {
                output_identity: 1,
                audio_revision: sink.revision,
                context: add_ctx,
            })
        );

        let resize_ctx = hex_engine::AudioSourceContext {
            project_generation: 1,
            editor_revision: 3,
        };
        session
            .section_marker_transition(
                Some(Command::from(
                    hex_project::SectionCommand::ResizeArrangementSectionMarker {
                        section,
                        edge: hex_project::TrimEdge::Right,
                        boundary: hex_project::BeatTime::from_quarters(12).unwrap(),
                    },
                )),
                false,
                ResidentSinkContext {
                    context: resize_ctx,
                    sink: &mut sink,
                    admission: sampler_export::Admission::default(),
                },
                &mut snapshot,
                &mut phases,
            )
            .unwrap()
            .expect("resized section marker");
        assert_eq!(snapshot.prepared_context, resize_ctx);
        assert_eq!(
            sink.published.last().unwrap().source_origin,
            ResidentSourceOrigin::CanonicalCandidate
        );
        assert_eq!(
            snapshot.submission,
            Some(ResidentGraphSubmission {
                output_identity: 1,
                audio_revision: sink.revision,
                context: resize_ctx,
            })
        );

        // Regression: inserting a device immediately after a marker-only section
        // edit must see the installed graph as matching `snapshot.prepared_context`.
        let limiter = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Effect,
            hex_lattice_contract::DeviceTypeId::from_static("hex.limiter"),
        )
        .unwrap();
        let pending = session
            .stage_resident_device_insert(
                Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: limiter.clone(),
                }),
                device_insert::ResidentDeviceInsertRequest {
                    context: resize_ctx,
                    sink: &mut sink,
                    admission: sampler_export::Admission::default(),
                    current: Some(&snapshot),
                    plugin: None,
                    proposal_control: None,
                    document_intent: 0,
                },
            )
            .expect("device insert after section marker resize should not fail with stale graph");
        assert!(pending.is_some(), "expected staged device insert");

        // Marker-only Undo and Redo must also advance `prepared_context` and
        // allow immediate device staging afterward.
        let undo_ctx = hex_engine::AudioSourceContext {
            project_generation: 1,
            editor_revision: 4,
        };
        session
            .section_marker_transition(
                None,
                false,
                ResidentSinkContext {
                    context: undo_ctx,
                    sink: &mut sink,
                    admission: sampler_export::Admission::default(),
                },
                &mut snapshot,
                &mut phases,
            )
            .unwrap()
            .expect("marker undo");
        assert_eq!(snapshot.prepared_context, undo_ctx);
        assert_eq!(
            snapshot.submission.map(|submission| submission.context),
            Some(undo_ctx)
        );
        let pending_after_undo = session
            .stage_resident_device_insert(
                Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: limiter,
                }),
                device_insert::ResidentDeviceInsertRequest {
                    context: undo_ctx,
                    sink: &mut sink,
                    admission: sampler_export::Admission::default(),
                    current: Some(&snapshot),
                    plugin: None,
                    proposal_control: None,
                    document_intent: 0,
                },
            )
            .expect("device insert after marker undo should succeed");
        assert!(pending_after_undo.is_some());
    }

    #[test]
    fn section_marker_transition_preserves_revision_on_noop_and_rolls_back_on_refusal() {
        let (mut session, mut sink, mut snapshot, _track) = resident_session_with_track();
        let mut phases = SectionPhases::default();
        let add_ctx = hex_engine::AudioSourceContext {
            project_generation: 1,
            editor_revision: 2,
        };
        let Some((Created::ArrangementSection(section), _)) = session
            .section_marker_transition(
                Some(Command::from(
                    hex_project::SectionCommand::AddArrangementSection {
                        name: "verse".into(),
                        color: hex_project::ElementColor::Blue,
                        start: hex_project::BeatTime::ZERO,
                        end: hex_project::BeatTime::from_quarters(8).unwrap(),
                    },
                )),
                false,
                ResidentSinkContext {
                    context: add_ctx,
                    sink: &mut sink,
                    admission: sampler_export::Admission::default(),
                },
                &mut snapshot,
                &mut phases,
            )
            .unwrap()
        else {
            panic!("expected created section");
        };

        // No-op marker resize: worker revision does not advance, so publication
        // and `prepared_context` must stay at `editor_revision: 2`.
        let noop_candidate_ctx = hex_engine::AudioSourceContext {
            project_generation: 1,
            editor_revision: 3,
        };
        session
            .section_marker_transition(
                Some(Command::from(
                    hex_project::SectionCommand::ResizeArrangementSectionMarker {
                        section,
                        edge: hex_project::TrimEdge::Right,
                        boundary: hex_project::BeatTime::from_quarters(8).unwrap(),
                    },
                )),
                false,
                ResidentSinkContext {
                    context: noop_candidate_ctx,
                    sink: &mut sink,
                    admission: sampler_export::Admission::default(),
                },
                &mut snapshot,
                &mut phases,
            )
            .unwrap()
            .expect("noop marker edit");
        assert_eq!(snapshot.prepared_context, add_ctx);
        assert_eq!(sink.published.last().unwrap().context, add_ctx);
        assert_eq!(sink.finished.last().copied(), Some((add_ctx, true)));

        // Failed publication must leave `prepared_context`, `submission`, and
        // canonical project state unchanged.
        let submission_before = snapshot.submission;
        let sections_before = session.project().arrangement_sections().to_vec();
        sink.refuse_next_publish = true;
        let failed = session.section_marker_transition(
            Some(Command::from(
                hex_project::SectionCommand::ResizeArrangementSectionMarker {
                    section,
                    edge: hex_project::TrimEdge::Right,
                    boundary: hex_project::BeatTime::from_quarters(16).unwrap(),
                },
            )),
            false,
            ResidentSinkContext {
                context: noop_candidate_ctx,
                sink: &mut sink,
                admission: sampler_export::Admission::default(),
            },
            &mut snapshot,
            &mut phases,
        );
        assert!(failed.is_err());
        assert_eq!(snapshot.prepared_context, add_ctx);
        assert_eq!(snapshot.submission, submission_before);
        assert_eq!(
            session.project().arrangement_sections(),
            sections_before.as_slice()
        );
    }
}
