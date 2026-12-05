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
            worker_diagnostics,
            core,
        } = self;
        let WorkerLoopCore {
            mut session,
            history_capacity,
            mut document_intent,
            mut export_lane,
            mut recovery,
            mut resident_seek,
            mut revision,
            mut unsaved,
            mut range_clipboard,
            automation_locked,
            mut track_clipboard,
            mut device_clipboard,
            mut media_base,
            mut document,
            mut journal,
            mut recovery_tracker,
            mut midi_preview,
            project_generation,
            mut state,
            mut keyboard_activation,
            mut keyboard_tuning_hint,
            mut audition_activation,
            mut live_expression,
            mut compiled,
            mut current_sources,
            mut resident_snapshot,
            mut resident_preview,
            clip_audition_lane,
            verified_clip_audition_lane,
            verified_gain_lane,
            verified_play_start_lane,
            mut device_gesture,
            mut tuning_gesture,
            mut pending_sampler_parameter,
            mut pending_plugin_effect,
            mut pending_device_insert,
            mut pending_stopped_restore,
            mut native_automation_take,
            mut plugin_recording,
            recording_barrier,
            pending_recovery_notifications,
            pending_export_events,
        } = core;
        let save_correlation = exec.meta.save_correlation;
        let recording_barrier_completion = exec.meta.recording_barrier_completion;
        let repeated_device_insert = exec.meta.repeated_device_insert;
        let loading_track_catalog = exec.meta.loading_track_catalog;
        let defaults_root = exec
            .meta
            .defaults_directory
            .as_deref()
            .map(PathBuf::as_path);
        let mut import_decode = std::mem::take(&mut exec.meta.import_decode);
        let adopted_device_draft = exec.meta.adopted_device_draft.take();
        let failed_plugin_adoption = exec.meta.failed_plugin_adoption.take();
        let RequestOutcome {
            request_document_intent,
            mut device_insert_proposal,
            mut device_insert_proposal_accepted,
            replacing_catalog_instrument,
            time_range_copy,
            mut seek_submitted,
            mut request_complete,
            mut plugin_effect_complete,
            mut device_insert_confirmation,
            mut device_insert_complete,
            mut plugin_parameters,
            mut plugin_parameter_conversion,
            mut sampler_edit_complete,
            mut midi_take_complete,
            mut computer_keyboard_complete,
            mut tuning_audition_complete,
            mut live_expression_complete,
            mut live_expression_note_only,
            mut computer_keyboard_playback,
            mut tuning_input_publication,
            mut audio_batch_complete,
            mut audio_batch_failure,
            mut rate_transition,
            mut open_complete,
            mut save_complete,
            mut save_confirmation_required,
            mut project_replaced,
            mut replacement_revision,
            mut installed_verified_source,
            mut replacement_sources,
            mut comparison_changed,
            mut created,
            revision_before_request,
            mut duplicate_complete,
            mut restore_complete,
            mut stopped_playback_restore_complete,
            mut restore_prepared,
            mut status,
            mut error,
            mut resident_edit_source_unavailable,
            mut export_completion,
            mut export_job,
            mut gesture_ack,
            mut tuning_gesture_ack,
            mut tuning_gesture_request,
            mut tuning_library,
            mut gesture_protocol_ack,
            mut gesture_request,
            mut preview_prepared,
            mut preview_project,
            mut cut_clipboard,
            mut cut_device_clipboard,
            failed_plugin_adoption: _,
            mut failed_plugin_publication_confirmed,
            private_sampler: _,
            mut pending_unit_originals,
        } = exec.outcome;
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
            audio_batch_complete = Some(Arc::clone(control));
        }
        let pre_dispatch_refusal = if !recording_barrier::save_matches(
            save_correlation,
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
        } else if device_insert_proposal
            .as_ref()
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
            let mut refusal_outcome = RequestOutcome {
                request_document_intent,
                device_insert_proposal,
                device_insert_proposal_accepted,
                replacing_catalog_instrument,
                time_range_copy,
                seek_submitted,
                request_complete,
                plugin_effect_complete,
                device_insert_confirmation,
                device_insert_complete,
                plugin_parameters,
                plugin_parameter_conversion,
                sampler_edit_complete,
                midi_take_complete,
                computer_keyboard_complete,
                tuning_audition_complete,
                live_expression_complete,
                live_expression_note_only,
                computer_keyboard_playback,
                tuning_input_publication,
                audio_batch_complete,
                audio_batch_failure,
                rate_transition,
                open_complete,
                save_complete,
                save_confirmation_required,
                project_replaced,
                replacement_revision,
                installed_verified_source,
                replacement_sources,
                comparison_changed,
                created,
                revision_before_request,
                duplicate_complete,
                restore_complete,
                stopped_playback_restore_complete,
                restore_prepared,
                status,
                error,
                resident_edit_source_unavailable,
                export_completion,
                export_job,
                gesture_ack,
                tuning_gesture_ack,
                tuning_gesture_request,
                tuning_library,
                gesture_protocol_ack,
                gesture_request,
                preview_prepared,
                preview_project,
                cut_clipboard,
                cut_device_clipboard,
                failed_plugin_adoption: failed_plugin_adoption.is_some(),
                failed_plugin_publication_confirmed,
                private_sampler,
                pending_unit_originals,
            };
            refuse_request(
                &request,
                reason,
                kind,
                revision,
                &device_gesture,
                &tuning_gesture,
                &mut refusal_outcome,
            );
            device_insert_proposal = refusal_outcome.device_insert_proposal;
            device_insert_proposal_accepted = refusal_outcome.device_insert_proposal_accepted;
            seek_submitted = refusal_outcome.seek_submitted;
            request_complete = refusal_outcome.request_complete;
            plugin_effect_complete = refusal_outcome.plugin_effect_complete;
            device_insert_confirmation = refusal_outcome.device_insert_confirmation;
            device_insert_complete = refusal_outcome.device_insert_complete;
            plugin_parameters = refusal_outcome.plugin_parameters;
            plugin_parameter_conversion = refusal_outcome.plugin_parameter_conversion;
            sampler_edit_complete = refusal_outcome.sampler_edit_complete;
            midi_take_complete = refusal_outcome.midi_take_complete;
            computer_keyboard_complete = refusal_outcome.computer_keyboard_complete;
            tuning_audition_complete = refusal_outcome.tuning_audition_complete;
            live_expression_complete = refusal_outcome.live_expression_complete;
            live_expression_note_only = refusal_outcome.live_expression_note_only;
            computer_keyboard_playback = refusal_outcome.computer_keyboard_playback;
            tuning_input_publication = refusal_outcome.tuning_input_publication;
            audio_batch_complete = refusal_outcome.audio_batch_complete;
            audio_batch_failure = refusal_outcome.audio_batch_failure;
            rate_transition = refusal_outcome.rate_transition;
            open_complete = refusal_outcome.open_complete;
            save_complete = refusal_outcome.save_complete;
            save_confirmation_required = refusal_outcome.save_confirmation_required;
            project_replaced = refusal_outcome.project_replaced;
            replacement_revision = refusal_outcome.replacement_revision;
            installed_verified_source = refusal_outcome.installed_verified_source;
            replacement_sources = refusal_outcome.replacement_sources;
            comparison_changed = refusal_outcome.comparison_changed;
            created = refusal_outcome.created;
            duplicate_complete = refusal_outcome.duplicate_complete;
            restore_complete = refusal_outcome.restore_complete;
            stopped_playback_restore_complete = refusal_outcome.stopped_playback_restore_complete;
            restore_prepared = refusal_outcome.restore_prepared;
            status = refusal_outcome.status;
            error = refusal_outcome.error;
            resident_edit_source_unavailable = refusal_outcome.resident_edit_source_unavailable;
            export_completion = refusal_outcome.export_completion;
            export_job = refusal_outcome.export_job;
            gesture_ack = refusal_outcome.gesture_ack;
            tuning_gesture_ack = refusal_outcome.tuning_gesture_ack;
            tuning_gesture_request = refusal_outcome.tuning_gesture_request;
            tuning_library = refusal_outcome.tuning_library;
            gesture_protocol_ack = refusal_outcome.gesture_protocol_ack;
            gesture_request = refusal_outcome.gesture_request;
            preview_prepared = refusal_outcome.preview_prepared;
            preview_project = refusal_outcome.preview_project;
            cut_clipboard = refusal_outcome.cut_clipboard;
            cut_device_clipboard = refusal_outcome.cut_device_clipboard;
            failed_plugin_publication_confirmed =
                refusal_outcome.failed_plugin_publication_confirmed;
            pending_unit_originals = refusal_outcome.pending_unit_originals;
        } else {
            let mut ctx = WorkerDispatch {
                track_switch_request: exec.meta.track_switch_request,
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
                        adopted_device_draft: &adopted_device_draft,
                    },
                },
                outcome: RequestOutcome {
                    request_document_intent,
                    device_insert_proposal,
                    device_insert_proposal_accepted,
                    replacing_catalog_instrument,
                    time_range_copy,
                    seek_submitted,
                    request_complete,
                    plugin_effect_complete,
                    device_insert_confirmation,
                    device_insert_complete,
                    plugin_parameters,
                    plugin_parameter_conversion,
                    sampler_edit_complete,
                    midi_take_complete,
                    computer_keyboard_complete,
                    tuning_audition_complete,
                    live_expression_complete,
                    live_expression_note_only,
                    computer_keyboard_playback,
                    tuning_input_publication,
                    audio_batch_complete,
                    audio_batch_failure,
                    rate_transition,
                    open_complete,
                    save_complete,
                    save_confirmation_required,
                    project_replaced,
                    replacement_revision,
                    installed_verified_source,
                    replacement_sources,
                    comparison_changed,
                    created,
                    revision_before_request,
                    duplicate_complete,
                    restore_complete,
                    stopped_playback_restore_complete,
                    restore_prepared,
                    status,
                    error,
                    resident_edit_source_unavailable,
                    export_completion,
                    export_job,
                    gesture_ack,
                    tuning_gesture_ack,
                    tuning_gesture_request,
                    tuning_library,
                    gesture_protocol_ack,
                    gesture_request,
                    preview_prepared,
                    preview_project,
                    cut_clipboard,
                    cut_device_clipboard,
                    failed_plugin_adoption: failed_plugin_adoption.is_some(),
                    failed_plugin_publication_confirmed,
                    private_sampler,
                    pending_unit_originals,
                },
            };
            let flow = match request {
                req @ (Request::ArmGainRecording { .. }
                | Request::BounceArrangement { .. }
                | Request::CommitMidiTake { .. }
                | Request::ConvertClip { .. }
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
            device_insert_proposal = ctx.outcome.device_insert_proposal;
            device_insert_proposal_accepted = ctx.outcome.device_insert_proposal_accepted;
            seek_submitted = ctx.outcome.seek_submitted;
            request_complete = ctx.outcome.request_complete;
            plugin_effect_complete = ctx.outcome.plugin_effect_complete;
            device_insert_confirmation = ctx.outcome.device_insert_confirmation;
            device_insert_complete = ctx.outcome.device_insert_complete;
            plugin_parameters = ctx.outcome.plugin_parameters;
            plugin_parameter_conversion = ctx.outcome.plugin_parameter_conversion;
            sampler_edit_complete = ctx.outcome.sampler_edit_complete;
            midi_take_complete = ctx.outcome.midi_take_complete;
            computer_keyboard_complete = ctx.outcome.computer_keyboard_complete;
            tuning_audition_complete = ctx.outcome.tuning_audition_complete;
            live_expression_complete = ctx.outcome.live_expression_complete;
            live_expression_note_only = ctx.outcome.live_expression_note_only;
            computer_keyboard_playback = ctx.outcome.computer_keyboard_playback;
            tuning_input_publication = ctx.outcome.tuning_input_publication;
            audio_batch_complete = ctx.outcome.audio_batch_complete;
            audio_batch_failure = ctx.outcome.audio_batch_failure;
            rate_transition = ctx.outcome.rate_transition;
            open_complete = ctx.outcome.open_complete;
            save_complete = ctx.outcome.save_complete;
            save_confirmation_required = ctx.outcome.save_confirmation_required;
            project_replaced = ctx.outcome.project_replaced;
            replacement_revision = ctx.outcome.replacement_revision;
            installed_verified_source = ctx.outcome.installed_verified_source;
            replacement_sources = ctx.outcome.replacement_sources;
            comparison_changed = ctx.outcome.comparison_changed;
            created = ctx.outcome.created;
            duplicate_complete = ctx.outcome.duplicate_complete;
            restore_complete = ctx.outcome.restore_complete;
            stopped_playback_restore_complete = ctx.outcome.stopped_playback_restore_complete;
            restore_prepared = ctx.outcome.restore_prepared;
            status = ctx.outcome.status;
            error = ctx.outcome.error;
            resident_edit_source_unavailable = ctx.outcome.resident_edit_source_unavailable;
            export_completion = ctx.outcome.export_completion;
            export_job = ctx.outcome.export_job;
            gesture_ack = ctx.outcome.gesture_ack;
            tuning_gesture_ack = ctx.outcome.tuning_gesture_ack;
            tuning_gesture_request = ctx.outcome.tuning_gesture_request;
            tuning_library = ctx.outcome.tuning_library;
            gesture_protocol_ack = ctx.outcome.gesture_protocol_ack;
            gesture_request = ctx.outcome.gesture_request;
            preview_prepared = ctx.outcome.preview_prepared;
            preview_project = ctx.outcome.preview_project;
            cut_clipboard = ctx.outcome.cut_clipboard;
            cut_device_clipboard = ctx.outcome.cut_device_clipboard;
            failed_plugin_publication_confirmed = ctx.outcome.failed_plugin_publication_confirmed;
            pending_unit_originals = ctx.outcome.pending_unit_originals;
            dispatch_flow = flow;
        }
        if error.is_some()
            && let Some(control) = audio_batch_complete.as_ref()
        {
            control.refuse();
        }
        exec.meta.import_decode = import_decode;
        exec.meta.adopted_device_draft = adopted_device_draft;
        exec.meta.failed_plugin_adoption = failed_plugin_adoption;
        exec.meta.comparison_binding = comparison_binding;
        exec.meta.sampler_load_complete = sampler_load_complete;
        exec.outcome = RequestOutcome {
            request_document_intent,
            device_insert_proposal,
            device_insert_proposal_accepted,
            replacing_catalog_instrument,
            time_range_copy,
            seek_submitted,
            request_complete,
            plugin_effect_complete,
            device_insert_confirmation,
            device_insert_complete,
            plugin_parameters,
            plugin_parameter_conversion,
            sampler_edit_complete,
            midi_take_complete,
            computer_keyboard_complete,
            tuning_audition_complete,
            live_expression_complete,
            live_expression_note_only,
            computer_keyboard_playback,
            tuning_input_publication,
            audio_batch_complete,
            audio_batch_failure,
            rate_transition,
            open_complete,
            save_complete,
            save_confirmation_required,
            project_replaced,
            replacement_revision,
            installed_verified_source,
            replacement_sources,
            comparison_changed,
            created,
            revision_before_request,
            duplicate_complete,
            restore_complete,
            stopped_playback_restore_complete,
            restore_prepared,
            status,
            error,
            resident_edit_source_unavailable,
            export_completion,
            export_job,
            gesture_ack,
            tuning_gesture_ack,
            tuning_gesture_request,
            tuning_library,
            gesture_protocol_ack,
            gesture_request,
            preview_prepared,
            preview_project,
            cut_clipboard,
            cut_device_clipboard,
            failed_plugin_adoption: exec.meta.failed_plugin_adoption.is_some(),
            failed_plugin_publication_confirmed,
            private_sampler,
            pending_unit_originals,
        };
        let worker = Self {
            events,
            requests,
            export_events,
            track_switch_views,
            arrangement_edit_views,
            clip_audition,
            worker_diagnostics,
            core: WorkerLoopCore {
                session,
                history_capacity,
                document_intent,
                export_lane,
                recovery,
                resident_seek,
                revision,
                unsaved,
                range_clipboard,
                automation_locked,
                track_clipboard,
                device_clipboard,
                media_base,
                document,
                journal,
                recovery_tracker,
                midi_preview,
                project_generation,
                state,
                keyboard_activation,
                keyboard_tuning_hint,
                audition_activation,
                live_expression,
                compiled,
                current_sources,
                resident_snapshot,
                resident_preview,
                clip_audition_lane,
                verified_clip_audition_lane,
                verified_gain_lane,
                verified_play_start_lane,
                device_gesture,
                tuning_gesture,
                pending_sampler_parameter,
                pending_plugin_effect,
                pending_device_insert,
                pending_stopped_restore,
                native_automation_take,
                plugin_recording,
                recording_barrier,
                pending_recovery_notifications,
                pending_export_events,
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
        outcome.gesture_request = true;
        outcome.gesture_protocol_ack = true;
        outcome.gesture_ack = Some(GestureAck {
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
        outcome.tuning_gesture_request = true;
        outcome.gesture_protocol_ack = true;
        outcome.tuning_gesture_ack = Some(TuningGestureAck {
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
        outcome.sampler_edit_complete = Some(edit.request_id());
    }
    if request.is_project_open() {
        outcome.open_complete = true;
    }
    if let Request::TuningLibrary { operation_id, .. } = request {
        outcome.tuning_library = Some(TuningLibraryResult {
            operation_id: *operation_id,
            slots: tuning_library_directory()
                .map(|directory| hex_storage::tuning_library::list(&directory))
                .unwrap_or_default(),
            selected_slot: None,
            loaded_name: None,
            error: Some(reason.clone()),
        });
    }
    if let Request::PrepareComputerKeyboard { request_id, .. } = request {
        outcome.computer_keyboard_complete = Some(*request_id);
    }
    if let Request::PrepareTuningAudition { input, .. } = request {
        outcome.tuning_audition_complete = Some(Arc::clone(input));
    }
    if let Request::PrepareLiveExpression { input, .. } = request {
        outcome.live_expression_complete = Some(Arc::clone(input));
    }
    if let Request::RestorePlayback { generation } = request {
        outcome.restore_complete = Some(*generation);
    }
    if matches!(request, Request::RestoreStoppedPlayback) {
        outcome.stopped_playback_restore_complete = true;
    }
    if matches!(
        request,
        Request::SaveNew(_)
            | Request::SaveProjectAs { .. }
            | Request::SaveCurrent
            | Request::SaveCurrentWithFormatUpgrade { .. }
    ) {
        outcome.save_complete = true;
    }
    if let Request::Export(path) | Request::ExportRange { path, .. } = request {
        outcome.export_completion = Some(ExportEvent {
            revision,
            path: path.clone(),
            result: Err(reason.clone().into()),
        });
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
        RequestOutcome {
            request_document_intent: 0,
            device_insert_proposal: None,
            device_insert_proposal_accepted: false,
            replacing_catalog_instrument: false,
            time_range_copy: false,
            seek_submitted: false,
            request_complete: true,
            plugin_effect_complete: Vec::new(),
            device_insert_confirmation: None,
            device_insert_complete: None,
            plugin_parameters: None,
            plugin_parameter_conversion: None,
            sampler_edit_complete: None,
            midi_take_complete: None,
            computer_keyboard_complete: None,
            tuning_audition_complete: None,
            live_expression_complete: None,
            live_expression_note_only: None,
            computer_keyboard_playback: None,
            tuning_input_publication: None,
            audio_batch_complete: None,
            audio_batch_failure: None,
            rate_transition: None,
            open_complete: false,
            save_complete: false,
            save_confirmation_required: false,
            project_replaced: false,
            replacement_revision: None,
            installed_verified_source: None,
            replacement_sources: None,
            comparison_changed: false,
            created: None,
            revision_before_request: 1,
            duplicate_complete: false,
            restore_complete: None,
            stopped_playback_restore_complete: false,
            restore_prepared: None,
            status: None,
            error: None,
            resident_edit_source_unavailable: None,
            export_completion: None,
            export_job: None,
            gesture_ack: None,
            tuning_gesture_ack: None,
            tuning_gesture_request: false,
            tuning_library: None,
            gesture_protocol_ack: false,
            gesture_request: false,
            preview_prepared: None,
            preview_project: None,
            cut_clipboard: None,
            cut_device_clipboard: None,
            failed_plugin_adoption: false,
            failed_plugin_publication_confirmed: false,
            private_sampler: false,
            pending_unit_originals: Vec::new(),
        }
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
        assert!(out.gesture_request);
        assert!(out.gesture_protocol_ack);
        let ack = out.gesture_ack.expect("gesture ack");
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
        let lib = out.tuning_library.expect("tuning library result");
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
                hex_engine::computer_keyboard::ComputerKeyboardInput::with_native_sampler_activation(
                    1, 1,
                )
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
        assert_eq!(out.computer_keyboard_complete, Some(11));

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
        assert_eq!(out.restore_complete, Some(5));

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
        assert!(out.stopped_playback_restore_complete);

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
        assert!(!out.save_complete);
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
    }
}
