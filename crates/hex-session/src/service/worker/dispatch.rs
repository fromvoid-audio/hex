//! Pre-dispatch refusal gates and domain routing across clip, device, document, and live-input handlers.
use super::*;
use std::ops::ControlFlow;

impl WorkerLoop {
    pub(super) fn dispatch_domain_request(
        self,
        request: Request,
        barrier_failure: Option<String>,
        mut exec: RequestExecution,
    ) -> (Self, RequestExecution, ControlFlow<()>) {
        let Self {
            mut events,
            mut requests,
            export_events,
            track_switch_views,
            arrangement_edit_views,
            clip_audition,
            open_progress,
            worker_diagnostics,
            core,
        } = self;
        let WorkerLoopCore {
            doc:
                CoreDocumentState {
                    mut session,
                    history_capacity,
                    mut document_intent,
                    mut revision,
                    mut unsaved,
                    project_generation,
                    mut state,
                    mut document,
                    mut media_base,
                    mut recovery,
                    mut journal,
                    mut recovery_tracker,
                    mut range_clipboard,
                    mut track_clipboard,
                    mut device_clipboard,
                    automation_locked,
                    auto_color_group_tracks,
                    pending_recovery_notifications,
                },
            media:
                CoreMediaState {
                    mut midi_preview,
                    mut resident_seek,
                    mut compiled,
                    mut current_sources,
                    mut resident_snapshot,
                    mut resident_preview,
                    mut keyboard_activation,
                    mut keyboard_tuning_hint,
                    mut audition_activation,
                    mut live_expression,
                    clip_audition_lane,
                    verified_clip_audition_lane,
                    verified_gain_lane,
                    verified_play_start_lane,
                },
            devices:
                CoreDeviceState {
                    mut device_gesture,
                    mut tuning_gesture,
                    mut pending_sampler_parameter,
                    mut pending_plugin_effect,
                    mut pending_device_insert,
                    mut pending_stopped_restore,
                },
            lanes:
                CoreLaneState {
                    mut export_lane,
                    mut native_automation_take,
                    mut plugin_recording,
                    mut cache_warmer,
                    recording_barrier,
                    pending_export_events,
                },
        } = core;
        let save_correlation = exec.meta.save_correlation;
        let recording_barrier_completion = exec.meta.recording_barrier_completion;
        let repeated_device_insert = exec.meta.repeated_device_insert;
        let loading_track_catalog = exec.meta.loading_track_catalog;
        let defaults_directory = exec.meta.defaults_directory.take();
        let defaults_root = defaults_directory.as_deref().map(PathBuf::as_path);
        let mut import_decode = std::mem::take(&mut exec.meta.import_decode);
        let adopted_device_draft = exec.meta.adopted_device_draft.take();
        let mut dispatch_flow = ControlFlow::Continue(());
        let comparison_binding = match &request {
            Request::CompareDevice { .. } | Request::Undo | Request::Redo => {
                ComparisonAudioBinding::advance(
                    &state,
                    project_generation,
                    revision.saturating_add(1),
                    &session,
                )
            }
            _ => None,
        };
        let private_sampler = hex_engine::native_device_resources::requires_private_sampler_sources(
            session.project(),
        );
        exec.meta.private_sampler = private_sampler;
        let sampler_load_complete = match &request {
            Request::LoadFirstSampler {
                request_id,
                project_generation,
                target,
                ..
            } => Some(SamplerLoadCompletion {
                request_id: *request_id,
                project_generation: *project_generation,
                track: target.track(),
            }),
            _ => None,
        };
        let native_edit_refusal = !events.resident_publication_enabled()
            && export_lane
                .native_hold
                .current_context
                .is_some_and(|c| c.project_generation == project_generation)
            && matches!(
                &request,
                Request::AssignSampler { .. }
                    | Request::InsertProjectSample { .. }
                    | Request::LoadFirstSampler { .. }
                    | Request::Edit(_)
                    | Request::CommitMidiTake { .. }
                    | Request::EditArrangementSection { .. }
                    | Request::DeviceClipboard {
                        action: DeviceClipboardAction::Cut { .. }
                            | DeviceClipboardAction::Paste { .. }
                            | DeviceClipboardAction::Duplicate { .. },
                        ..
                    }
                    | Request::TrackClipboard {
                        action: TrackClipboardAction::Cut(_)
                            | TrackClipboardAction::Duplicate { .. }
                            | TrackClipboardAction::Paste { .. },
                        ..
                    }
                    | Request::ReorderTracks { .. }
                    | Request::ReparentTracks { .. }
                    | Request::MoveTrackDevices { .. }
                    | Request::ReorderDevices { .. }
                    | Request::ReorderDevicesInSection { .. }
                    | Request::MoveExistingClips { .. }
                    | Request::ImportDeviceAsset { .. }
            );
        let sampler_without_resident = private_sampler && !events.resident_publication_enabled();
        let sampler_refusal = sampler_without_resident
            && !matches!(
                &request,
                Request::RestartAudio { .. }
                    | Request::RestartRecovery(_)
                    | Request::SamplerEdit(_)
                    | Request::ContinueSamplerEdit
                    | Request::DeviceAutomationTake { .. }
                    | Request::QueryFailedPluginAutomation { .. }
                    | Request::InspectSealedAutomationRecovery { .. }
                    | Request::QueryDeviceAutomationCloseSafety { .. }
                    | Request::PreparePluginEditorClose { .. }
                    | Request::RecoverDeviceAutomationTake { .. }
                    | Request::InsertPluginEffect(_)
                    | Request::ContinuePluginEffect
                    | Request::ContinueDeviceInsert
                    | Request::TogglePluginEditor { .. }
                    | Request::ReloadPlugin { .. }
                    | Request::ContinuePluginEditor
                    | Request::QueryPluginParameters(_)
                    | Request::ContinueRetiringEditorReplay
                    | Request::ContinuePluginParameters
                    | Request::QueryPluginParameterConversion(_)
                    | Request::ContinuePluginParameterConversion
                    | Request::ContinuePluginStateRestore
                    | Request::PrepareComputerKeyboard { .. }
                    | Request::AssignSampler { .. }
                    | Request::LoadFirstSampler { .. }
                    | Request::Edit(_)
                    | Request::CommitMidiTake { .. }
                    | Request::EditArrangementSection { .. }
                    | Request::TrackClipboard { .. }
                    | Request::DeviceClipboard { .. }
                    | Request::ReorderTracks { .. }
                    | Request::ReparentTracks { .. }
                    | Request::MoveTrackDevices { .. }
                    | Request::ReorderDevices { .. }
                    | Request::ReorderDevicesInSection { .. }
                    | Request::MoveExistingClips { .. }
                    | Request::ImportDeviceAsset { .. }
                    | Request::SaveNew(_)
                    | Request::SaveProjectAs { .. }
                    | Request::SaveCommittedParameterCopy { .. }
                    | Request::SaveCurrent
                    | Request::SaveCurrentWithFormatUpgrade { .. }
                    | Request::Export(_)
                    | Request::ExportRange { .. }
                    | Request::NewWithAudioMode { .. }
                    | Request::Open(_)
                    | Request::OpenWith { .. }
                    | Request::OpenWithAudioMode { .. }
            );
        // A pre-dispatch refusal must release the Finder placeholder and read lease.
        // An admitted plan clears this receipt until its prepared read is installed.
        if let Request::ImportAudioBatch { control, .. } = &request {
            exec.outcome.payload = OutcomePayload::Clip(ClipOutcome::AudioBatch {
                complete: Some(Arc::clone(control)),
                failure: None,
            });
        }
        // A same-request gesture barrier may have committed an active device or
        // tuning gesture after `gesture_finalize` validated `save_correlation`.
        // Reconcile its revision across that serialized barrier commit while
        // keeping recording-barrier correlations exact.
        let effective_save_correlation = save_correlation.map(|identity| {
            if recording_barrier_completion.is_none() {
                SaveCorrelation {
                    revision: reconcile_barrier_revision(
                        identity.revision,
                        exec.meta.revision_before_request,
                        revision,
                    ),
                    ..identity
                }
            } else {
                identity
            }
        });
        let pre_dispatch_refusal = if !recording_barrier::save_matches(
            effective_save_correlation,
            recording_barrier_completion,
            hex_engine::AudioSourceContext {
                project_generation,
                editor_revision: revision,
            },
        ) {
            Some((
                RefusalKind::Error,
                "save target changed · save cancelled".to_string(),
            ))
        } else if matches!(&request, Request::Edit(command) if arrangement_sections::is_command(command))
        {
            Some((
                RefusalKind::Error,
                "section edits require a revision-bound section request".to_string(),
            ))
        } else if repeated_device_insert {
            Some((
                RefusalKind::Error,
                "device insertion request was already submitted".to_string(),
            ))
        } else if exec
            .outcome
            .device_insert_proposal()
            .is_some_and(|control| control.is_cancelled())
        {
            Some((
                RefusalKind::Status,
                "device insertion was cancelled".to_string(),
            ))
        } else if native_edit_refusal {
            Some((
                RefusalKind::Error,
                "sampler native playback requires a fresh output; close or open a project before changing its sources or configuration".to_string(),
            ))
        } else if sampler_refusal || (loading_track_catalog && sampler_without_resident) {
            Some((
                RefusalKind::Error,
                if events.native_audio_requested() {
                    "sampler supports computer keyboard, frame-zero arrangement play and stop; other history steps and runtime tools are unavailable"
                } else {
                    "sampler supports private offline export; native playback, other history steps and runtime tools are unavailable"
                }
                .to_string(),
            ))
        } else {
            barrier_failure.map(|reason| (RefusalKind::Error, reason))
        };

        if let Some((kind, reason)) = pre_dispatch_refusal {
            refuse_request(
                &request,
                reason,
                kind,
                revision,
                &device_gesture,
                &tuning_gesture,
                &mut exec.outcome,
            );
        } else {
            let mut ctx = WorkerDispatch {
                meta: &mut exec.meta,
                worker: WorkerState {
                    doc: WorkerDocumentState {
                        session,
                        history_capacity,
                        document_intent,
                        revision,
                        unsaved,
                        project_generation,
                        state,
                        document,
                        media_base,
                        recovery,
                        journal,
                        recovery_tracker,
                        range_clipboard,
                        track_clipboard,
                        device_clipboard,
                        automation_locked: Arc::clone(&automation_locked),
                        auto_color_group_tracks: Arc::clone(&auto_color_group_tracks),
                        defaults_root,
                    },
                    media: WorkerMediaState {
                        midi_preview,
                        resident_seek,
                        compiled,
                        current_sources,
                        resident_snapshot,
                        resident_preview,
                        import_decode,
                        keyboard_activation,
                        keyboard_tuning_hint,
                        audition_activation,
                        live_expression,
                    },
                    devices: WorkerDeviceState {
                        device_gesture,
                        tuning_gesture,
                        pending_sampler_parameter,
                        pending_plugin_effect,
                        pending_device_insert,
                        pending_stopped_restore,
                        comparison_binding: &comparison_binding,
                    },
                    io: WorkerIoState {
                        requests,
                        events,
                        export_lane,
                        native_automation_take,
                        plugin_recording,
                        cache_warmer,
                        open_progress: &open_progress,
                        adopted_device_draft: &adopted_device_draft,
                    },
                },
                outcome: exec.outcome,
            };
            let flow = match request {
                req @ (Request::ArmGainRecording { .. }
                | Request::BounceArrangement { .. }
                | Request::CommitMidiTake { .. }
                | Request::ConvertClip { .. }
                | Request::RemoveClipSilence { .. }
                | Request::CopyArrangementClipToConsoleTrack { .. }
                | Request::CopyClips(..)
                | Request::CutClips(..)
                | Request::CopyTimeRange(..)
                | Request::CutTimeRange(..)
                | Request::DuplicateAliasClips { .. }
                | Request::DuplicateClips { .. }
                | Request::DuplicateSessionCell { .. }
                | Request::Edit(..)
                | Request::EditArrangementSection { .. }
                | Request::GainLane { .. }
                | Request::GroupAudioEvents { .. }
                | Request::GroupClips { .. }
                | Request::GroupTimeRange { .. }
                | Request::Import(..)
                | Request::ImportAudioBatch { .. }
                | Request::ImportToNewTrack { .. }
                | Request::ImportToNewTrackWithGain { .. }
                | Request::ImportToSession { .. }
                | Request::ImportToTrack { .. }
                | Request::ImportToTrackWithOverwrite { .. }
                | Request::InsertProjectSample { .. }
                | Request::InsertTimeRange { .. }
                | Request::MoveExistingClips { .. }
                | Request::PaintMidiClip(..)
                | Request::PasteTimeRange { .. }
                | Request::PasteInPlace { .. }
                | Request::PasteTimeRangeInto(_)
                | Request::ReorderTracks { .. }
                | Request::ReparentTracks { .. }
                | Request::TrackClipboard { .. }) => clip_ops::handle(&mut ctx, req),
                req @ (Request::AddNativeDevice { .. }
                | Request::AppendSourceUtility { .. }
                | Request::ArmNativeParameterRecording { .. }
                | Request::SetAutomationRecordTracks { .. }
                | Request::AssignSampler { .. }
                | Request::BindUnassignedNativeSource { .. }
                | Request::ChooseNativeSourceReceiver { .. }
                | Request::CompareDevice { .. }
                | Request::ContinueDeviceInsert
                | Request::ContinuePluginEditor
                | Request::ContinuePluginEditorRecording { .. }
                | Request::ContinuePluginEffect
                | Request::ContinuePluginParameterConversion
                | Request::ContinuePluginParameters
                | Request::ContinuePluginStateRestore
                | Request::ContinueRetiringEditorReplay
                | Request::ContinueSamplerEdit
                | Request::CreateRetainedNativeSource { .. }
                | Request::DeleteRetainedSource { .. }
                | Request::DeviceAutomation { .. }
                | Request::DeviceAutomationControl { .. }
                | Request::DeviceAutomationTake { .. }
                | Request::DeviceClipboard { .. }
                | Request::DeviceGesture(..)
                | Request::DropBrowserDeviceOnArrangement { .. }
                | Request::DropNativeDevice { .. }
                | Request::ImportDeviceAsset { .. }
                | Request::InsertBrowserInstrumentTrack { .. }
                | Request::InsertEffectBusDevice { .. }
                | Request::InsertNestedCatalogDevice { .. }
                | Request::InsertPluginEffect(..)
                | Request::InspectSealedAutomationRecovery { .. }
                | Request::LoadDevicePreset { .. }
                | Request::LoadFirstSampler { .. }
                | Request::LoadTrackCatalogDevice { .. }
                | Request::MoveSourceUtility { .. }
                | Request::MoveTrackDevices { .. }
                | Request::PreparePluginEditorClose { .. }
                | Request::QueryDeviceAutomationCloseSafety { .. }
                | Request::QueryFailedPluginAutomation { .. }
                | Request::QueryPluginParameterConversion(..)
                | Request::QueryPluginParameters(..)
                | Request::RebindNativeSource { .. }
                | Request::RecoverDeviceAutomationTake { .. }
                | Request::RemoveSourceUtility { .. }
                | Request::RenameRetainedSource { .. }
                | Request::ReorderDevices { .. }
                | Request::ReorderDevicesInSection { .. }
                | Request::ReplaceDeviceModulation { .. }
                | Request::ReplaceNativeDevice { .. }
                | Request::SamplerEdit(..)
                | Request::SaveDeviceDefault { .. }
                | Request::SaveDevicePreset { .. }
                | Request::SaveDeviceUnitDefault { .. }
                | Request::SaveDeviceUnitPreset { .. }
                | Request::SetDeviceParameter { .. }
                | Request::StartPluginEditorRecording { .. }
                | Request::StopPluginEditorRecording { .. }
                | Request::TogglePluginEditor { .. }
                | Request::ReloadPlugin { .. }) => device_ops::handle(&mut ctx, req),
                req @ (Request::ChangeProjectSampleRate { .. }
                | Request::ContinueRecovery
                | Request::Export(..)
                | Request::ExportRange { .. }
                | Request::NewWithAudioMode { .. }
                | Request::Open(..)
                | Request::OpenWith { .. }
                | Request::OpenWithAudioMode { .. }
                | Request::RecoverTruncatedImport(..)
                | Request::Redo
                | Request::RelinkMedia(..)
                | Request::RestartRecovery(..)
                | Request::SaveCurrent
                | Request::SaveCurrentWithFormatUpgrade { .. }
                | Request::SaveCommittedParameterCopy { .. }
                | Request::SaveNew(..)
                | Request::SaveProjectAs { .. }
                | Request::TuningLibrary { .. }
                | Request::Undo) => document_ops::handle(&mut ctx, req),
                req @ (Request::ContinueStoppedPlaybackRestore
                | Request::PrepareComputerKeyboard { .. }
                | Request::PrepareLiveExpression { .. }
                | Request::PreparePausedInputMonitor { .. }
                | Request::PrepareTuningAudition { .. }
                | Request::RepublishPausedPlayback
                | Request::ResidentArrangementSeek(..)
                | Request::RestartAudio { .. }
                | Request::RestorePlayback { .. }
                | Request::RestoreStoppedPlayback
                | Request::TuningGesture(..)) => live_input::handle(&mut ctx, req),
            };
            session = ctx.worker.doc.session;
            document_intent = ctx.worker.doc.document_intent;
            revision = ctx.worker.doc.revision;
            unsaved = ctx.worker.doc.unsaved;
            state = ctx.worker.doc.state;
            document = ctx.worker.doc.document;
            media_base = ctx.worker.doc.media_base;
            recovery = ctx.worker.doc.recovery;
            journal = ctx.worker.doc.journal;
            recovery_tracker = ctx.worker.doc.recovery_tracker;
            range_clipboard = ctx.worker.doc.range_clipboard;
            track_clipboard = ctx.worker.doc.track_clipboard;
            device_clipboard = ctx.worker.doc.device_clipboard;
            midi_preview = ctx.worker.media.midi_preview;
            resident_seek = ctx.worker.media.resident_seek;
            compiled = ctx.worker.media.compiled;
            current_sources = ctx.worker.media.current_sources;
            resident_snapshot = ctx.worker.media.resident_snapshot;
            resident_preview = ctx.worker.media.resident_preview;
            import_decode = ctx.worker.media.import_decode;
            keyboard_activation = ctx.worker.media.keyboard_activation;
            keyboard_tuning_hint = ctx.worker.media.keyboard_tuning_hint;
            audition_activation = ctx.worker.media.audition_activation;
            live_expression = ctx.worker.media.live_expression;
            device_gesture = ctx.worker.devices.device_gesture;
            tuning_gesture = ctx.worker.devices.tuning_gesture;
            pending_sampler_parameter = ctx.worker.devices.pending_sampler_parameter;
            pending_plugin_effect = ctx.worker.devices.pending_plugin_effect;
            pending_device_insert = ctx.worker.devices.pending_device_insert;
            pending_stopped_restore = ctx.worker.devices.pending_stopped_restore;
            requests = ctx.worker.io.requests;
            events = ctx.worker.io.events;
            export_lane = ctx.worker.io.export_lane;
            native_automation_take = ctx.worker.io.native_automation_take;
            plugin_recording = ctx.worker.io.plugin_recording;
            cache_warmer = ctx.worker.io.cache_warmer;
            exec.outcome = ctx.outcome;
            dispatch_flow = flow;
        }
        if exec.outcome.error.is_some()
            && let Some(control) = exec.outcome.audio_batch_control()
        {
            control.refuse();
        }
        exec.meta.defaults_directory = defaults_directory;
        exec.meta.import_decode = import_decode;
        exec.meta.adopted_device_draft = adopted_device_draft;
        exec.meta.comparison_binding = comparison_binding;
        exec.meta.sampler_load_complete = sampler_load_complete;
        let worker = Self {
            events,
            requests,
            export_events,
            track_switch_views,
            arrangement_edit_views,
            clip_audition,
            open_progress,
            worker_diagnostics,
            core: WorkerLoopCore {
                doc: CoreDocumentState {
                    session,
                    history_capacity,
                    document_intent,
                    revision,
                    unsaved,
                    project_generation,
                    state,
                    document,
                    media_base,
                    recovery,
                    journal,
                    recovery_tracker,
                    range_clipboard,
                    track_clipboard,
                    device_clipboard,
                    automation_locked,
                    auto_color_group_tracks,
                    pending_recovery_notifications,
                },
                media: CoreMediaState {
                    midi_preview,
                    resident_seek,
                    compiled,
                    current_sources,
                    resident_snapshot,
                    resident_preview,
                    keyboard_activation,
                    keyboard_tuning_hint,
                    audition_activation,
                    live_expression,
                    clip_audition_lane,
                    verified_clip_audition_lane,
                    verified_gain_lane,
                    verified_play_start_lane,
                },
                devices: CoreDeviceState {
                    device_gesture,
                    tuning_gesture,
                    pending_sampler_parameter,
                    pending_plugin_effect,
                    pending_device_insert,
                    pending_stopped_restore,
                },
                lanes: CoreLaneState {
                    export_lane,
                    native_automation_take,
                    plugin_recording,
                    cache_warmer,
                    recording_barrier,
                    pending_export_events,
                },
            },
        };
        (worker, exec, dispatch_flow)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RefusalKind {
    Error,
    Status,
}

/// Emit every typed ACK, completion receipt, and oneshot reply channel for a
/// request refused before domain dispatch so no refusal branch can strand a
/// waiting caller.
pub(super) fn refuse_request(
    request: &Request,
    reason: String,
    kind: RefusalKind,
    revision: u64,
    device_gesture: &crate::device_gesture::GestureMachine,
    tuning_gesture: &crate::tuning_gesture::TuningGestureMachine,
    outcome: &mut RequestOutcome,
) {
    if let Request::DeviceGesture(gesture) = request {
        outcome.playback.gesture_request = true;
        outcome.playback.gesture_protocol_ack = true;
        outcome.playback.gesture_ack = Some(GestureAck {
            source_lost: false,
            key: gesture.key(),
            phase: gesture.phase(),
            sequence: gesture.sequence(),
            accepted: false,
            preview_retained: matches!(
                gesture.phase(),
                crate::device_gesture::GesturePhase::Commit
                    | crate::device_gesture::GesturePhase::Cancel
            ) && device_gesture
                .snapshot()
                .is_some_and(|active| active.key == gesture.key()),
            reason: Some(reason.clone()),
        });
    }
    if let Request::TuningGesture(gesture) = request {
        outcome.playback.tuning_gesture_request = true;
        outcome.playback.gesture_protocol_ack = true;
        outcome.playback.tuning_gesture_ack = Some(TuningGestureAck {
            preview_retained: matches!(
                gesture.phase(),
                crate::tuning_gesture::TuningGesturePhase::Commit
                    | crate::tuning_gesture::TuningGesturePhase::Cancel
            ) && tuning_gesture
                .snapshot()
                .is_some_and(|active| active.key == gesture.key()),
            key: gesture.key(),
            phase: gesture.phase(),
            sequence: gesture.sequence(),
            accepted: false,
            reason: Some(reason.clone()),
        });
    }
    if let Request::SamplerEdit(edit) = request {
        outcome.async_lanes.sampler_edit_complete = Some(edit.request_id());
    }
    if request.is_project_open() {
        outcome.payload = OutcomePayload::Document(DocumentOutcome::OpenComplete);
    }
    if let Request::TuningLibrary { operation_id, .. } = request {
        outcome.payload =
            OutcomePayload::Document(DocumentOutcome::TuningLibrary(TuningLibraryResult {
                operation_id: *operation_id,
                slots: tuning_library_directory()
                    .map(|directory| hex_storage::tuning_library::list(&directory))
                    .unwrap_or_default(),
                selected_slot: None,
                loaded_name: None,
                error: Some(reason.clone()),
            }));
    }
    if let Request::PrepareComputerKeyboard { request_id, .. } = request {
        outcome.payload = OutcomePayload::LiveInput(LiveInputOutcome::ComputerKeyboard {
            request_id: *request_id,
        });
    }
    if let Request::PrepareTuningAudition { input, .. } = request {
        input.cancel();
        outcome.payload =
            OutcomePayload::LiveInput(LiveInputOutcome::TuningAudition(Arc::clone(input)));
    }
    if let Request::PrepareLiveExpression { input, .. } = request {
        input.cancel();
    }
    if let Request::BounceArrangement { control, .. } = request {
        control.cancel();
    }
    if let Request::RestorePlayback { generation } = request {
        outcome.payload = OutcomePayload::LiveInput(LiveInputOutcome::RestorePlayback {
            generation: *generation,
        });
    }
    if matches!(request, Request::RestoreStoppedPlayback) {
        outcome.async_lanes.stopped_playback_restore_complete = true;
    }
    if matches!(
        request,
        Request::SaveNew(_)
            | Request::SaveProjectAs { .. }
            | Request::SaveCurrent
            | Request::SaveCurrentWithFormatUpgrade { .. }
    ) {
        outcome.payload = OutcomePayload::Document(DocumentOutcome::Save {
            confirmation_required: false,
        });
    }
    if let Request::Export(path) | Request::ExportRange { path, .. } = request {
        outcome.payload =
            OutcomePayload::Document(DocumentOutcome::ExportCompletion(ExportEvent {
                revision,
                path: path.clone(),
                result: Err(reason.clone().into()),
            }));
    }
    if let Request::SaveCommittedParameterCopy { reply, .. } = request {
        let _ = reply.try_send(Err(reason.clone()));
    }
    if let Request::PreparePausedInputMonitor { reply, .. } = request {
        let _ = reply.try_send(Err(reason.clone()));
    }
    match kind {
        RefusalKind::Error => outcome.error = Some(reason),
        RefusalKind::Status => outcome.status = Some(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device_gesture::{GestureKey, GesturePhase, GestureRequest};

    fn blank_outcome() -> RequestOutcome {
        RequestOutcome::new(true)
    }

    #[test]
    fn refuse_request_emits_all_typed_acks_and_oneshot_replies() {
        let device_gesture = crate::device_gesture::GestureMachine::default();
        let tuning_gesture = crate::tuning_gesture::TuningGestureMachine::default();

        // DeviceGesture refusal emits gesture_ack + gesture_protocol_ack.
        let mut out = blank_outcome();
        let gesture = Request::DeviceGesture(Box::new(GestureRequest::Cancel {
            key: GestureKey {
                generation: 1,
                token: 9,
            },
        }));
        refuse_request(
            &gesture,
            "refused".into(),
            RefusalKind::Error,
            7,
            &device_gesture,
            &tuning_gesture,
            &mut out,
        );
        assert!(out.playback.gesture_request);
        assert!(out.playback.gesture_protocol_ack);
        let ack = out.playback.gesture_ack.expect("gesture ack");
        assert!(!ack.accepted);
        assert_eq!(ack.phase, GesturePhase::Cancel);
        assert_eq!(ack.sequence, 0);
        assert_eq!(ack.reason.as_deref(), Some("refused"));
        assert_eq!(out.error.as_deref(), Some("refused"));

        // TuningLibrary refusal emits tuning_library result.
        let mut out = blank_outcome();
        let req = Request::TuningLibrary {
            project_generation: 1,
            revision: 7,
            operation_id: 42,
            operation: crate::service::TuningLibraryOperation::List,
        };
        refuse_request(
            &req,
            "busy".into(),
            RefusalKind::Error,
            7,
            &device_gesture,
            &tuning_gesture,
            &mut out,
        );
        let OutcomePayload::Document(DocumentOutcome::TuningLibrary(lib)) = out.payload else {
            panic!("expected tuning library result");
        };
        assert_eq!(lib.operation_id, 42);
        assert_eq!(lib.error.as_deref(), Some("busy"));

        // PrepareComputerKeyboard + RestorePlayback + RestoreStoppedPlayback receipts.
        let mut out = blank_outcome();
        let mut session = crate::Session::new(48_000, 16, 48_000).unwrap();
        let track_id = match session
            .command(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack { name: "t".into() },
            ))
            .unwrap()
        {
            hex_project::Created::Track(id) => id,
            other => panic!("expected track id, got {other:?}"),
        };
        let req = Request::PrepareComputerKeyboard {
            project_generation: 1,
            revision: 7,
            request_id: 11,
            track: track_id,
            input: Arc::new(
                hex_live_input::ComputerKeyboardInput::with_native_sampler_activation(1, 1)
                    .unwrap(),
            ),
        };
        refuse_request(
            &req,
            "barrier".into(),
            RefusalKind::Error,
            7,
            &device_gesture,
            &tuning_gesture,
            &mut out,
        );
        assert!(matches!(
            out.payload,
            OutcomePayload::LiveInput(LiveInputOutcome::ComputerKeyboard { request_id: 11 })
        ));

        let mut out = blank_outcome();
        refuse_request(
            &Request::RestorePlayback { generation: 5 },
            "barrier".into(),
            RefusalKind::Error,
            7,
            &device_gesture,
            &tuning_gesture,
            &mut out,
        );
        assert!(matches!(
            out.payload,
            OutcomePayload::LiveInput(LiveInputOutcome::RestorePlayback { generation: 5 })
        ));

        let mut out = blank_outcome();
        refuse_request(
            &Request::RestoreStoppedPlayback,
            "barrier".into(),
            RefusalKind::Error,
            7,
            &device_gesture,
            &tuning_gesture,
            &mut out,
        );
        assert!(out.async_lanes.stopped_playback_restore_complete);

        // Oneshot reply channels for SaveCommittedParameterCopy and PreparePausedInputMonitor.
        let (copy_tx, copy_rx) = std::sync::mpsc::sync_channel(1);
        let mut out = blank_outcome();
        let req = Request::SaveCommittedParameterCopy {
            path: PathBuf::from("/tmp/copy.hex"),
            revision: 7,
            key: GestureKey {
                generation: 1,
                token: 2,
            },
            sequence: 1,
            reply: copy_tx,
        };
        refuse_request(
            &req,
            "save target changed".into(),
            RefusalKind::Error,
            7,
            &device_gesture,
            &tuning_gesture,
            &mut out,
        );
        assert!(matches!(out.payload, OutcomePayload::None));
        assert_eq!(
            copy_rx.try_recv().unwrap(),
            Err("save target changed".to_string())
        );

        let (mon_tx, mon_rx) = std::sync::mpsc::sync_channel(1);
        let mut out = blank_outcome();
        let req = Request::PreparePausedInputMonitor {
            request: crate::service::PausedInputMonitorRequest {
                source: crate::service::ResidentGraphSubmission {
                    output_identity: 1,
                    audio_revision: 1,
                    context: hex_engine::AudioSourceContext {
                        project_generation: 1,
                        editor_revision: 7,
                    },
                },
                transport_epoch: 1,
                track: track_id,
            },
            reply: mon_tx,
        };
        refuse_request(
            &req,
            "sampler unavailable".into(),
            RefusalKind::Error,
            7,
            &device_gesture,
            &tuning_gesture,
            &mut out,
        );
        assert!(matches!(
            mon_rx.try_recv().unwrap(),
            Err(ref msg) if msg == "sampler unavailable"
        ));

        // H12: PrepareTuningAudition refusal cancels input and reports receipt;
        // PrepareLiveExpression refusal cancels input without emitting LiveExpression.
        let audition = Arc::new(hex_engine::tuning_audition::TuningAuditionInput::new(1));
        let mut out = blank_outcome();
        refuse_request(
            &Request::PrepareTuningAudition {
                revision: 7,
                input: Arc::clone(&audition),
            },
            "barrier".into(),
            RefusalKind::Error,
            7,
            &device_gesture,
            &tuning_gesture,
            &mut out,
        );
        assert!(audition.is_cancelled());
        assert!(matches!(
            out.payload,
            OutcomePayload::LiveInput(LiveInputOutcome::TuningAudition(_))
        ));

        let device_id = match session
            .command(hex_project::Command::from(
                hex_project::DeviceCommand::InsertDevice {
                    track: track_id,
                    before: None,
                    state: hex_engine::default_native_device_state(
                        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                    )
                    .unwrap(),
                },
            ))
            .unwrap()
        {
            hex_project::Created::Device(id) => id,
            other => panic!("expected device id, got {other:?}"),
        };
        let expression = Arc::new(hex_engine::live_expression::LiveExpressionInput::new(
            1, track_id, device_id,
        ));
        let mut out = blank_outcome();
        refuse_request(
            &Request::PrepareLiveExpression {
                revision: 7,
                input: Arc::clone(&expression),
            },
            "barrier".into(),
            RefusalKind::Error,
            7,
            &device_gesture,
            &tuning_gesture,
            &mut out,
        );
        assert!(expression.is_cancelled());
        assert!(matches!(out.payload, OutcomePayload::None));

        // L3: BounceArrangement refusal cancels its ExportControl so pending_bounces reclaims it.
        let bounce_control = hex_export::ExportControl::default();
        assert!(!bounce_control.is_finished());
        let mut out = blank_outcome();
        refuse_request(
            &Request::BounceArrangement {
                project_generation: 1,
                revision: 7,
                target: hex_project::BounceTarget::Track(track_id),
                in_place: true,
                adoption: hex_project::BounceAdoption::NewTracks,
                control: bounce_control.clone(),
            },
            "barrier".into(),
            RefusalKind::Error,
            7,
            &device_gesture,
            &tuning_gesture,
            &mut out,
        );
        assert!(bounce_control.is_cancelled());
        assert!(bounce_control.is_finished());
    }
}
