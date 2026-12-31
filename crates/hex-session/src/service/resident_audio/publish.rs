//! Resident playback publication, runtime allowance calculation, and
//! command execution (`Inputs::publish*`, `execute_command*`).
use super::runtime_inputs::InputAllowance;
use super::*;

impl Inputs<'_> {
    pub(in crate::service) fn publish(
        &self,
        snapshot: &mut Snapshot,
        project: &Project,
        sink: &mut dyn WorkerAudioSink,
        context: hex_engine::AudioSourceContext,
    ) -> Result<ResidentPublicationAcceptance, SessionError> {
        let metadata = canonical_metadata(snapshot, context);
        self.publish_tagged(snapshot, project, sink, metadata)
    }
    /// Only a classified command may attach a recording predecessor. Matching
    /// loop bounds alone cannot rule out a simultaneous graph change.
    pub(super) fn publish_recording_change(
        &self,
        snapshot: &mut Snapshot,
        project: &Project,
        sink: &mut dyn WorkerAudioSink,
        context: hex_engine::AudioSourceContext,
        change: RecordingChange,
    ) -> Result<ResidentPublicationAcceptance, SessionError> {
        let (policy, section_loop) =
            inherited_runtime(sink, context, ResidentPublicationPolicy::InheritRuntime)?;
        let mut playback = playback_with_loop(snapshot, section_loop)?;
        if let (ResidentPublicationPolicy::InheritRuntimeAt(actual), Some(previous)) =
            (policy, self.current)
            && let Some(source) = previous.submission
            && actual.source_origin == ResidentSourceOrigin::CanonicalCandidate
            && actual.output_identity == source.output_identity
            && actual.audio_revision == source.audio_revision
            && actual.source_context == Some(source.context)
            && previous.prepared_context == source.context
            && snapshot.prepared_context == context
        {
            let marker = hex_engine::playback::RecordingEditSource {
                output_identity: source.output_identity,
                audio_revision: source.audio_revision,
                context: source.context,
            };
            match change {
                RecordingChange::ToggleLoop => {
                    playback.mark_recording_loop_toggle_on_control(
                        &previous.prepared,
                        marker,
                        context,
                    );
                    if playback.recording_loop_source().is_some() {
                        snapshot.loop_predecessor = Some(source);
                    }
                }
                RecordingChange::TrackMix => {
                    playback.mark_recording_mix_on_control(&previous.prepared, marker, context);
                }
            }
        }
        let metadata = canonical_metadata(snapshot, context);
        self.publish_tagged_playback(snapshot, project, sink, metadata, policy, playback)
    }

    /// Stopped section edits (and their Undo/Redo) keep the raw cursor but start
    /// every device, effect tail, compensation delay and instrument empty there:
    /// the song prefix is not replayed, so latency is independent of the cursor.
    pub(in crate::service) fn publish_stopped_section(
        &self,
        snapshot: &mut Snapshot,
        project: &Project,
        sink: &mut dyn WorkerAudioSink,
        context: hex_engine::AudioSourceContext,
        cursor: hex_project::BeatTime,
    ) -> Result<ResidentPublicationAcceptance, SessionError> {
        self.publish_stopped_at_frame(
            snapshot,
            project,
            sink,
            context,
            project.tempo_map().beat_to_frame(cursor)?,
        )
    }
    /// Publish a stopped runtime at `destination` with empty device history
    /// (the interactive seek law). Preserve the raw stopped cursor, including
    /// late positions and positions outside an enabled loop. A mutable
    /// instrument the strict Seek refuses (an active or chased note) uses the
    /// interactive seek candidate, which keeps that note's chase for Play.
    pub(in crate::service) fn publish_stopped_at_frame(
        &self,
        snapshot: &mut Snapshot,
        project: &Project,
        sink: &mut dyn WorkerAudioSink,
        context: hex_engine::AudioSourceContext,
        destination: u64,
    ) -> Result<ResidentPublicationAcceptance, SessionError> {
        let requires_preroll = snapshot.prepared.arrangement_seek_requires_preroll();
        let direct = {
            let mut playback = Playback::try_from_prepared_with_device_resources(
                Arc::clone(&snapshot.prepared),
                &snapshot.resources,
            )
            .map_err(|error| SessionError::NativeAudio(error.to_string()))?;
            match playback.try_apply_action(hex_engine::PlaybackAction::Transport(
                hex_engine::PlaybackCommand::Seek(destination),
            )) {
                Ok(()) => Some(playback),
                Err(hex_engine::PlaybackActionError::Session(
                    hex_engine::SessionPlaybackError::MutableInstrumentActive
                    | hex_engine::SessionPlaybackError::MutableInstrumentChase
                    | hex_engine::SessionPlaybackError::MutableInstrumentDiagnostic(_),
                )) if requires_preroll => None,
                Err(error) => {
                    return Err(SessionError::NativeAudio(format!(
                        "stopped arrangement positioning refused: {error:?}"
                    )));
                }
            }
        };
        let mut playback = match direct {
            Some(playback) => playback,
            None => {
                let runtime = hex_engine::SessionPlayback::prepare_interactive_arrangement_preroll_with_device_resources(
                    Arc::clone(&snapshot.prepared), &snapshot.resources, destination,
                    hex_engine::MAX_ARRANGEMENT_PREROLL_FRAMES, false, self.shutdown,
                ).map_err(|error| SessionError::NativeAudio(format!("stopped arrangement preparation refused: {error:?}")))?;
                Playback::from_interactive_arrangement_preroll(runtime).map_err(|error| {
                    SessionError::NativeAudio(format!(
                        "stopped arrangement runtime refused: {error:?}"
                    ))
                })?
            }
        };
        if playback.position() != destination || playback.playing() {
            return Err(SessionError::Invalid(
                "arrangement edit cannot retain the stopped cursor",
            ));
        }
        let previous = snapshot.inputs.clone();
        let mut selected = previous.clone();
        selected.attach(project, &mut playback, &snapshot.resources)?;
        selected.selected_after(&previous)?;
        let accepted = self.publish_runtime(
            snapshot,
            playback,
            sink,
            PublicationDirective {
                metadata: ResidentPublicationMetadata {
                    source_origin: crate::service::ResidentSourceOrigin::Unknown,
                    clip_preview: None,
                    context,
                    device_preview: None,
                    tuning_preview: None,
                    seek_request: None,
                    stopped_restore: false,
                    computer_keyboard_request: None,
                    gain_recording_track: None,
                    requires_preroll: snapshot.prepared.arrangement_seek_requires_preroll(),
                },
                policy: ResidentPublicationPolicy::ArrangementEdit,
            },
            selected.allowance(snapshot)?,
            None,
        )?;
        snapshot.record_submission(context, accepted);
        selected.cancel_retired_from(&previous);
        snapshot.inputs = selected;
        Ok(accepted)
    }
    pub(in crate::service) fn publish_tagged(
        &self,
        snapshot: &mut Snapshot,
        project: &Project,
        sink: &mut dyn WorkerAudioSink,
        metadata: ResidentPublicationMetadata,
    ) -> Result<ResidentPublicationAcceptance, SessionError> {
        self.publish_tagged_with_policy(
            snapshot,
            project,
            sink,
            metadata,
            ResidentPublicationPolicy::InheritRuntime,
        )
    }
    pub(in crate::service) fn publish_tagged_with_policy(
        &self,
        snapshot: &mut Snapshot,
        project: &Project,
        sink: &mut dyn WorkerAudioSink,
        metadata: ResidentPublicationMetadata,
        policy: ResidentPublicationPolicy,
    ) -> Result<ResidentPublicationAcceptance, SessionError> {
        if let ResidentPublicationPolicy::DeviceInsert {
            preparation_deadline,
            ..
        } = policy
            && Instant::now() >= preparation_deadline
        {
            return Err(SessionError::Invalid(
                "resident graph edit preparation timed out",
            ));
        }
        let (policy, section_loop) = inherited_runtime(sink, metadata.context, policy)?;
        self.publish_tagged_with_loop(snapshot, project, sink, metadata, policy, section_loop)
    }
    pub(in crate::service) fn publish_tagged_with_loop(
        &self,
        snapshot: &mut Snapshot,
        project: &Project,
        sink: &mut dyn WorkerAudioSink,
        metadata: ResidentPublicationMetadata,
        policy: ResidentPublicationPolicy,
        section_loop: Option<hex_project::LoopRegion>,
    ) -> Result<ResidentPublicationAcceptance, SessionError> {
        let playback = playback_with_loop(snapshot, section_loop)?;
        self.publish_tagged_playback(snapshot, project, sink, metadata, policy, playback)
    }
    /// An in-place bounce (or its Undo/Redo) adopts at the callback witness.
    /// Stopped keeps the raw cursor; playing restarts audio live at the cursor,
    /// so neither carried voices nor detached tails duplicate the baked PCM.
    pub(in crate::service) fn publish_fenced_bounce(
        &self,
        snapshot: &mut Snapshot,
        project: &Project,
        sink: &mut dyn WorkerAudioSink,
        context: hex_engine::AudioSourceContext,
        position: ArrangementEditPosition,
    ) -> Result<(), SessionError> {
        let accepted = if !position.playing {
            self.publish_stopped_at_frame(snapshot, project, sink, context, position.frame)?
        } else {
            let mut playback = playback_with_loop(snapshot, position.section_loop)?;
            if !playback.request_live_restart() {
                return Err(SessionError::Invalid(
                    "bounce in place has no live runtime to restart",
                ));
            }
            let requires_preroll = snapshot.prepared.arrangement_seek_requires_preroll();
            self.publish_tagged_playback(
                snapshot,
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
                playback,
            )?
        };
        sink.confirm_bounce_publication(context, accepted)
            .map_err(SessionError::NativeAudio)
    }
    pub(in crate::service) fn publish_tagged_playback(
        &self,
        snapshot: &mut Snapshot,
        project: &Project,
        sink: &mut dyn WorkerAudioSink,
        metadata: ResidentPublicationMetadata,
        policy: ResidentPublicationPolicy,
        mut playback: Playback,
    ) -> Result<ResidentPublicationAcceptance, SessionError> {
        let mut tempo_edit = match (policy, self.current) {
            (ResidentPublicationPolicy::InheritRuntimeAt(witness), Some(previous))
                if snapshot.prepared_context == metadata.context
                    && snapshot.source_origin == ResidentSourceOrigin::CanonicalCandidate
                    && playback.browser_audition_retained_bytes_on_control() == Some(0)
                    && witness.section_loop.is_none()
                    && snapshot
                        .prepared
                        .can_schedule_ordinary_tempo_edit_from(&previous.prepared) =>
            {
                previous
                    .submission
                    .filter(|source| {
                        witness.output_identity == source.output_identity
                            && witness.audio_revision == source.audio_revision
                            && witness.source_context == Some(source.context)
                    })
                    .map(|source| super::ResidentTempoEdit {
                        source,
                        previous: &previous.prepared,
                        retry_of: None,
                    })
            }
            _ => None,
        };
        let previous = snapshot.inputs.clone();
        let (accepted, selected) = loop {
            let mut selected = previous.clone();
            selected.attach(project, &mut playback, &snapshot.resources)?;
            selected.selected_after(&previous)?;
            let mut additional_bytes = selected.allowance(snapshot)?;
            additional_bytes.arrangement = additional_bytes
                .arrangement
                .checked_add(
                    playback
                        .browser_audition_retained_bytes_on_control()
                        .ok_or(SessionError::Invalid("browser audition storage overflow"))?,
                )
                .ok_or(SessionError::Invalid("resident runtime allowance overflow"))?;
            let accepted = self.publish_runtime(
                snapshot,
                playback,
                sink,
                PublicationDirective { metadata, policy },
                additional_bytes,
                tempo_edit,
            )?;
            if let Some(edit) = tempo_edit.as_mut()
                && sink
                    .confirm_resident_tempo_edit(metadata.context, accepted)
                    .map_err(SessionError::NativeAudio)?
                    == ResidentTempoEditOutcome::MissedCut
            {
                if edit.retry_of.is_some() {
                    return Err(SessionError::NativeAudio(
                        hex_engine::PlaybackHandoffRejection::TempoCutMissed
                            .message()
                            .into(),
                    ));
                }
                let ResidentPublicationAcceptance::Submitted {
                    output_identity,
                    audio_revision,
                } = accepted
                else {
                    return Err(SessionError::Invalid(
                        "a missed tempo cut requires a submission",
                    ));
                };
                edit.retry_of = Some(ResidentGraphSubmission {
                    output_identity,
                    audio_revision,
                    context: metadata.context,
                });
                playback = playback_with_loop(snapshot, None)?;
                continue;
            }
            if self.stopped_history
                && matches!(
                    policy,
                    ResidentPublicationPolicy::InheritRuntime
                        | ResidentPublicationPolicy::InheritRuntimeAt(_)
                )
            {
                sink.confirm_stopped_foreign_history(metadata.context, accepted)
                    .map_err(SessionError::NativeAudio)?;
            }
            break (accepted, selected);
        };
        snapshot.record_submission(metadata.context, accepted);
        if !matches!(policy, ResidentPublicationPolicy::DeviceInsert { .. }) {
            selected.cancel_retired_from(&previous);
        }
        snapshot.inputs = selected;
        Ok(accepted)
    }
    pub(super) fn publish_runtime(
        &self,
        snapshot: &Snapshot,
        playback: Playback,
        sink: &mut dyn WorkerAudioSink,
        directive: PublicationDirective,
        additional_runtime_bytes: InputAllowance,
        tempo_edit: Option<ResidentTempoEdit<'_>>,
    ) -> Result<ResidentPublicationAcceptance, SessionError> {
        let PublicationDirective { metadata, policy } = directive;
        if self.shutdown.load(Ordering::Acquire)
            || self
                .cancel
                .is_some_and(|cancel| cancel.load(Ordering::Acquire))
        {
            return Err(SessionError::Invalid("resident publication cancelled"));
        }
        let quoted = runtime_allowance_with_loop(
            &snapshot.prepared,
            additional_runtime_bytes,
            playback.section_loop(),
        )?;
        if playback
            .accounted_session_runtime_bytes_on_control()
            .is_none_or(|bytes| bytes > quoted)
        {
            return Err(SessionError::Invalid(
                "resident runtime exceeds its prepared allowance",
            ));
        }
        let runtime = sink
            .native_sampler_hold()
            .construction_bytes
            .checked_add(quoted)
            .ok_or(SessionError::Invalid("resident runtime allowance overflow"))?;
        let observation_quote = playback
            .observation_storage_quote_on_control()
            .map_err(SessionError::Engine)?;
        let admitted = self.admit_with_requirements_inventory(
            &snapshot.resources,
            Some(&snapshot.prepared),
            &sink.resident_admission(),
            runtime,
            observation_quote,
            snapshot.file_requirements(),
        )?;
        let observation = Arc::new(
            playback
                .prepare_observation_on_control()
                .map_err(SessionError::Engine)?,
        );
        let runtime = runtime
            .checked_add(
                observation
                    .retained_bytes_on_control()
                    .ok_or(SessionError::Invalid("observation storage overflow"))?,
            )
            .ok_or(SessionError::Invalid("observation storage overflow"))?;
        // The offline sink may capture configuration handles before final admission. Reserve
        // their bounded metadata overlap before that allocation using the exact union
        // inventory just audited above; actual capacities are visited again together with
        // the old pending owner inside publish_resident_transition before acceptance.
        admitted.recheck_allowances(
            self.admission
                .runtime_bytes
                .checked_add(runtime)
                .ok_or(SessionError::Invalid("resident runtime allowance overflow"))?,
            snapshot.resources.metadata_bytes()?,
            self.limits.storage,
        )?;
        // Derive the report from the actual prepared snapshot, not from the
        // caller's optional preview identifiers. A rebased context is unknown.
        let metadata = ResidentPublicationMetadata {
            source_origin: if snapshot.prepared_context == metadata.context {
                snapshot.source_origin
            } else {
                ResidentSourceOrigin::Unknown
            },
            ..metadata
        };
        let mut plugin_admitted = false;
        sink.publish_resident_transition(
            super::ResidentPublicationRequest {
                playback,
                resources: Some(&snapshot.resources),
                observation,
                metadata,
                policy,
                metadata_limit: self.limits.storage.max_retained_bytes,
                inputs: super::ResidentPublicationInputs {
                    files: snapshot
                        .file_sources
                        .as_ref()
                        .map(|sources| ResidentFilePublication {
                            sources,
                            shutdown: self.shutdown,
                            cancel: self.cancel,
                        }),
                    tempo_edit,
                    device_insert_control: self.device_insert_control,
                },
            },
            &mut |native| {
                self.admit_with_requirements(
                    &snapshot.resources,
                    Some(&snapshot.prepared),
                    native,
                    runtime,
                    0,
                    snapshot.file_requirements(),
                )
                .map_err(|error| error.to_string())?;
                // Check before enqueue. A scheduled edit can also be
                // cancelled while its callback receipt is pending.
                if self.shutdown.load(Ordering::Acquire)
                    || self
                        .cancel
                        .is_some_and(|cancel| cancel.load(Ordering::Acquire))
                {
                    return Err("resident publication cancelled".into());
                }
                if let Some(control) = self.plugin_effect
                    && !plugin_admitted
                {
                    if !control.begin_commit() {
                        return Err("vst3 effect insertion cancelled before admission".into());
                    }
                    plugin_admitted = true;
                }
                Ok(())
            },
        )
        .map_err(|refused| match refused.kind {
            super::ResidentPublicationFailure::NativeSourceUnavailable => {
                SessionError::NativeSourceUnavailable(refused.error)
            }
            super::ResidentPublicationFailure::Other => SessionError::NativeAudio(refused.error),
        })
    }
}

pub(super) fn runtime_allowance(
    prepared: &PreparedRevision,
    extra: InputAllowance,
) -> Result<usize, SessionError> {
    hex_engine::SessionPlayback::interactive_runtime_allowance(prepared)
        .map_err(|error| SessionError::NativeAudio(error.to_string()))?
        .checked_add(extra.arrangement)
        .map(|quote| quote.min(hex_engine::runtime_storage_limit_bytes()))
        .and_then(|quote| quote.checked_add(extra.monitor))
        .ok_or(SessionError::Invalid("runtime input allowance overflow"))
}

/// Capture only ordinary inheritance. Fresh seek/replacement callers own their
/// explicit loop and discontinuity policy; unavailable output stays editable.
pub(in crate::service) fn inherited_runtime(
    sink: &mut dyn WorkerAudioSink,
    context: hex_engine::AudioSourceContext,
    policy: ResidentPublicationPolicy,
) -> Result<(ResidentPublicationPolicy, Option<hex_project::LoopRegion>), SessionError> {
    match policy {
        ResidentPublicationPolicy::InheritRuntime => {
            let actual = sink
                .resident_runtime_loop(context)
                .map_err(SessionError::NativeAudio)?;
            Ok(actual.map_or((policy, None), |actual| {
                (
                    ResidentPublicationPolicy::InheritRuntimeAt(actual),
                    actual.section_loop,
                )
            }))
        }
        ResidentPublicationPolicy::InheritRuntimeAt(actual)
        | ResidentPublicationPolicy::DeviceInsert {
            predecessor: actual,
            ..
        } => Ok((policy, actual.section_loop)),
        _ => Ok((policy, None)),
    }
}

pub(in crate::service) fn playback_with_loop(
    snapshot: &Snapshot,
    section_loop: Option<hex_project::LoopRegion>,
) -> Result<Playback, SessionError> {
    match section_loop {
        Some(region) => Playback::try_from_prepared_section_candidate(
            Arc::clone(&snapshot.prepared),
            &snapshot.resources,
            region,
        ),
        None => Playback::try_from_prepared_with_device_resources(
            Arc::clone(&snapshot.prepared),
            &snapshot.resources,
        ),
    }
    .map_err(|error| SessionError::NativeAudio(error.to_string()))
}

pub(super) fn runtime_allowance_with_loop(
    prepared: &PreparedRevision,
    extra: InputAllowance,
    section_loop: Option<hex_project::LoopRegion>,
) -> Result<usize, SessionError> {
    let Some(region) = section_loop else {
        return runtime_allowance(prepared, extra);
    };
    hex_engine::SessionPlayback::section_runtime_allowance(prepared, region)
        .map_err(|error| SessionError::NativeAudio(error.to_string()))?
        .checked_add(extra.arrangement)
        .filter(|bytes| *bytes <= hex_engine::runtime_storage_limit_bytes())
        .and_then(|quote| quote.checked_add(extra.monitor))
        .ok_or(SessionError::Invalid(
            "section runtime input allowance overflow",
        ))
}

/// Publish a completed overdub exactly once, with its individual pass
/// history already reserved. The armed instrument and existing Console
/// clip use the ordinary worker owner even with file-backed media.
pub(in crate::service) fn execute_midi_take(
    session: &mut Session,
    edit: crate::midi_recording::MidiTakeEdit,
    previous: Option<&PreparedRevision>,
    context: hex_engine::AudioSourceContext,
    events: &mut WorkerEvents,
    resident: &mut Option<Snapshot>,
    admission: sampler_export::Admission<'_>,
) -> Result<(Created, Arc<PreparedRevision>), SessionError> {
    use crate::midi_recording::MidiTakeEdit;
    let (clip, passes) = match edit {
        MidiTakeEdit::Single(command) => {
            return execute_command(
                session, command, previous, context, events, resident, admission,
            );
        }
        MidiTakeEdit::Overdub { clip, passes } => (clip, passes),
    };
    if let Some(sink) = events.resident_audio() {
        let (created, snapshot) = session
            .resident_transition_timed(
                Transition::MidiOverdub { clip, passes },
                ResidentSinkContext {
                    context,
                    sink,
                    admission,
                },
                resident.as_ref(),
                None,
                None,
            )?
            .ok_or(SessionError::Invalid(
                "resident overdub produced no transition",
            ))?;
        let prepared = Arc::clone(&snapshot.prepared);
        *resident = Some(snapshot);
        Ok((created, prepared))
    } else {
        let media = session.media_bank();
        let table = session.sine_table();
        session
            .editor
            .execute_midi_overdub_prepared(clip, passes, |source, candidate| {
                let prepared = crate::prepare_transition_with_waveforms(
                    source,
                    candidate,
                    previous,
                    &media,
                    table,
                    &session.audio_transforms,
                    &session.audio_clip_waveforms,
                )?;
                Ok(Arc::new(crate::tuning_prepared_transition(
                    prepared, source, candidate, previous,
                )?))
            })
    }
}

/// One command seam for typed worker requests and ordinary edits. The native consumer publishes
/// inside Editor's reserved transaction; plain/headless and verified consumers keep their route.
pub(in crate::service) fn execute_command(
    session: &mut Session,
    command: Command,
    previous: Option<&PreparedRevision>,
    context: hex_engine::AudioSourceContext,
    events: &mut WorkerEvents,
    resident: &mut Option<Snapshot>,
    admission: sampler_export::Admission<'_>,
) -> Result<(Created, Arc<PreparedRevision>), SessionError> {
    execute_command_timed(
        session,
        command,
        previous,
        context,
        ResidentWorkerContext { events, admission },
        resident,
        None,
    )
}

/// Same as [`execute_command`], optionally arming live onset audition on the
/// newly pasted resident audio or MIDI clip during playback (`'v'` paste-in-place).
pub(in crate::service) fn execute_paste_command(
    session: &mut Session,
    command: Command,
    audition: Option<(
        hex_project::TrackId,
        u64,
        hex_engine::playback::BrowserAuditionTiming,
    )>,
    previous: Option<&PreparedRevision>,
    context: hex_engine::AudioSourceContext,
    worker: ResidentWorkerContext<'_>,
    resident: &mut Option<Snapshot>,
) -> Result<(Created, Arc<PreparedRevision>), SessionError> {
    let ResidentWorkerContext { events, admission } = worker;
    let Some((track, frame, timing)) = audition else {
        return execute_command(
            session, command, previous, context, events, resident, admission,
        );
    };
    if (session.uses_ordinary_worker_publication_for_command(&command) || resident.is_some())
        && let Some(sink) = events.resident_audio()
    {
        let (created, snapshot) = session
            .resident_transition_timed(
                Transition::PasteAuditionCommand {
                    command: Box::new(command),
                    track,
                    frame,
                    timing,
                },
                ResidentSinkContext {
                    context,
                    sink,
                    admission,
                },
                resident.as_ref(),
                None,
                None,
            )?
            .ok_or(SessionError::Invalid(
                "resident paste command produced no transition",
            ))?;
        let prepared = Arc::clone(&snapshot.prepared);
        *resident = Some(snapshot);
        Ok((created, prepared))
    } else {
        execute_command(
            session, command, previous, context, events, resident, admission,
        )
    }
}

/// Same as [`execute_command`], staging any verified preset/default original
/// audio files inside the same canonical/resident transaction.
pub(in crate::service) fn execute_command_with_originals(
    session: &mut Session,
    command: Command,
    originals: Vec<(hex_project::AssetId, hex_media::DecodedAudio)>,
    previous: Option<&PreparedRevision>,
    context: hex_engine::AudioSourceContext,
    worker: ResidentWorkerContext<'_>,
    resident: &mut Option<Snapshot>,
) -> Result<(Created, Arc<PreparedRevision>), SessionError> {
    let ResidentWorkerContext { events, admission } = worker;
    if originals.is_empty() {
        return execute_command(
            session, command, previous, context, events, resident, admission,
        );
    }
    if (session.uses_ordinary_worker_publication_for_command(&command) || resident.is_some())
        && let Some(sink) = events.resident_audio()
    {
        let (created, snapshot) = session.execute_resident_command_with_originals(
            command,
            originals,
            ResidentSinkContext {
                context,
                sink,
                admission,
            },
            resident.as_ref(),
        )?;
        let prepared = Arc::clone(&snapshot.prepared);
        *resident = Some(snapshot);
        Ok((created, prepared))
    } else {
        session.command_prepared_revision_with_native_originals(command, originals, previous)
    }
}
/// `execute_command` that reports resident transition phases when measured.
pub(in crate::service) fn execute_command_timed(
    session: &mut Session,
    command: Command,
    previous: Option<&PreparedRevision>,
    context: hex_engine::AudioSourceContext,
    worker: ResidentWorkerContext<'_>,
    resident: &mut Option<Snapshot>,
    phases: Option<&mut super::diagnostics::SectionPhases>,
) -> Result<(Created, Arc<PreparedRevision>), SessionError> {
    let ResidentWorkerContext { events, admission } = worker;
    use hex_project::ClipCommand;
    let mut paste_phases = (phases.is_none()
        && events.observing_request()
        && matches!(
            command.as_clip(),
            Some(
                ClipCommand::PasteTimeRangeOnSourceTracks { .. }
                    | ClipCommand::PasteTimeRangeInto { .. }
                    | ClipCommand::PasteClips { insert: false, .. }
                    | ClipCommand::PasteClipsInto { .. }
                    | ClipCommand::PasteOverClips { .. }
            )
        ))
    .then(super::diagnostics::SectionPhases::default);
    if (session.uses_ordinary_worker_publication_for_command(&command) || resident.is_some())
        && let Some(sink) = events.resident_audio()
    {
        let (created, snapshot) = session
            .resident_transition_timed(
                Transition::Command(Box::new(command)),
                ResidentSinkContext {
                    context,
                    sink,
                    admission,
                },
                resident.as_ref(),
                None,
                phases.or(paste_phases.as_mut()),
            )?
            .ok_or(SessionError::Invalid(
                "resident command produced no transition",
            ))?;
        if let Some(phases) = paste_phases {
            events.record_paste_phases(phases);
        }
        let prepared = Arc::clone(&snapshot.prepared);
        *resident = Some(snapshot);
        Ok((created, prepared))
    } else if session.audio_mode() == DocumentAudioMode::VerifiedStreaming
        && let Some(sink) = events.resident_audio()
    {
        session.validate_prepared_command(&command)?;
        let edit = session.editor.stage_edit(command)?;
        let prepared = session.prepare_verified_edit_revision(
            edit.project(),
            previous,
            context,
            None,
            sink,
        )?;
        let created = session.editor.commit_staged_edit(edit)?;
        Ok((created, Arc::new(prepared)))
    } else {
        session.command_prepared_revision(command, previous)
    }
}

/// Retry accepted offline custody only with a fresh borrow of the canonical/preview/export/seek
/// union. The pending owner is selected by the sink exactly once while its local capture moves
/// into the prospective publication. Refusal retains it for the next bounded control poll.
pub(in crate::service) fn poll_pending<'audio>(
    session: &Session,
    current: Option<&mut Snapshot>,
    audio: Option<&mut (dyn WorkerAudioSink + 'audio)>,
    admission: sampler_export::Admission<'_>,
) {
    let (Some(current), Some(audio)) = (current, audio) else {
        return;
    };
    if !audio.resident_publication_enabled() {
        return;
    }
    current.release_installed_predecessor(audio);
    let inputs = session.resident_seek_inputs(admission, None, None);
    let runtime = audio.native_sampler_hold().construction_bytes;
    audio.poll_resident_pending(&mut |views| {
        inputs
            .as_ref()
            .map_err(|error| error.to_string())?
            .admit(
                &current.resources,
                Some(&current.prepared),
                views,
                runtime,
                0,
            )
            .map_err(|e| e.to_string())
    });
}
