//! Staged device-insert continuation and commit-failure audio reconciliation.
use super::super::super::*;
use std::ops::ControlFlow;

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>) -> ControlFlow<()> {
    let Some(mut pending) = ctx.worker.devices.pending_device_insert.take() else {
        return ControlFlow::Continue(());
    };
    use resident_audio::device_insert::{Operation, Progress};
    let cancel = ctx.worker.doc.session.shutdown.load(Ordering::Acquire)
        || pending.document_intent != ctx.worker.doc.document_intent.load(Ordering::Acquire);
    let Some(progress) = pending.poll(cancel) else {
        // An ordinary request cannot force a pending transaction.
        ctx.worker.devices.pending_device_insert = Some(pending);
        return ControlFlow::Break(());
    };
    let terminal = match progress {
        Progress::PreparationFailed => {
            let proposal = pending.proposal_control.take();
            ctx.outcome
                .with_device_insert(|insert| insert.proposal = proposal);
            ctx.outcome.error = pending.preparation_error();
            if let Some(attempt) = pending.verified_attempt()
                && let Some(sink) = ctx.worker.io.events.resident_audio()
            {
                sink.finish_verified_graph_edit(attempt, false);
            }
            ctx.outcome.request_complete = pending.plugin.is_none();
            if let Some(plugin) = pending.plugin.take() {
                ctx.outcome
                    .async_lanes
                    .plugin_effect_complete
                    .push(plugin.finish(ctx.worker.io.events.sampler_edit_audio(), false));
            }
            return ControlFlow::Continue(());
        }
        Progress::Proceed => {
            let admission = ctx.worker.io.export_lane.admission_with_resident_owners(
                ctx.worker.media.compiled.as_ref().map(|(_, prepared)| {
                    hex_engine::native_device_resources::ControlSamplerSelection {
                        sources: ctx.worker.media.current_sources.as_ref(),
                        prepared: Some(prepared),
                    }
                }),
                ctx.worker.media.resident_seek.as_ref(),
                ctx.worker.media.resident_preview.as_ref(),
            );
            match ctx
                .worker
                .io
                .events
                .resident_audio()
                .ok_or(SessionError::Invalid("native worker unavailable"))
                .and_then(|sink| {
                    pending.proceed(
                        &mut ctx.worker.doc.session,
                        sink,
                        admission,
                        ctx.worker.media.resident_snapshot.as_ref(),
                    )
                }) {
                Ok(()) => {
                    ctx.worker.devices.pending_device_insert = Some(pending);
                    return ControlFlow::Break(());
                }
                Err(reason) => {
                    ctx.outcome.error = Some(reason.to_string());
                    DeviceInsertAudioState::Refused(
                        hex_engine::PlaybackHandoffRejection::RuntimeFenceChanged,
                    )
                }
            }
        }
        Progress::Terminal(DeviceInsertAudioState::Refused(
            hex_engine::PlaybackHandoffRejection::DeviceInsertNeedsConfirmation,
        )) if cancel => DeviceInsertAudioState::Cancelled,
        Progress::Terminal(terminal) => terminal,
    };
    if !cancel
        && terminal
            == DeviceInsertAudioState::Refused(
                hex_engine::PlaybackHandoffRejection::DeviceInsertNeedsConfirmation,
            )
        && let Some(offer) = ctx
            .worker
            .io
            .events
            .resident_audio()
            .and_then(|sink| pending.offer(sink))
    {
        ctx.outcome
            .with_device_insert(|insert| insert.confirmation = Some(offer));
        ctx.worker.devices.pending_device_insert = Some(pending);
        return ControlFlow::Continue(());
    }
    let operation = pending.operation;
    let edit_name = operation.edit_name();
    let Some(submission) = pending.submission() else {
        let proposal = pending.proposal_control.take();
        ctx.outcome
            .with_device_insert(|insert| insert.proposal = proposal);
        if let Some(attempt) = pending.verified_attempt()
            && let Some(sink) = ctx.worker.io.events.resident_audio()
        {
            sink.finish_verified_graph_edit(attempt, false);
        }
        ctx.outcome.status = Some(format!("{edit_name} cancelled"));
        ctx.outcome.request_complete = pending.plugin.is_none();
        if let Some(plugin) = pending.plugin.take() {
            ctx.outcome
                .async_lanes
                .plugin_effect_complete
                .push(plugin.finish(ctx.worker.io.events.sampler_edit_audio(), false));
        }
        return ControlFlow::Continue(());
    };
    let verified = pending.verified_attempt().cloned();
    let was_offered = pending.awaiting_confirmation();
    let plugin = pending.plugin.take();
    let publish_created = pending.publish_created
        && plugin.as_ref().is_none_or(|plugin| {
            !matches!(
                plugin.insertion.destination,
                PluginEffectDestination::NewTrack { .. }
            )
        });
    ctx.outcome.request_complete = plugin.is_none();
    let proposal = pending.proposal_control.take();
    ctx.outcome
        .with_device_insert(|insert| insert.proposal = proposal);
    let outcome = match terminal {
        DeviceInsertAudioState::Installed => {
            let history_direction = pending.history_direction();
            let cut_devices = pending.cut_devices.take();
            let cut_tracks = pending.cut_tracks.take();
            match pending.commit(
                &mut ctx.worker.doc.session,
                ctx.worker.media.resident_snapshot.as_ref(),
            ) {
                Ok((new, prepared, snapshot)) => {
                    if publish_created {
                        ctx.outcome.canonical.created = Some(new);
                    }
                    ctx.worker.doc.unsaved = true;
                    ctx.outcome.canonical.replacement_revision = Some(prepared);
                    ctx.outcome.canonical.installed_verified_source = verified
                        .as_ref()
                        .map(|attempt| Arc::clone(attempt.source()));
                    if let Some(snapshot) = snapshot {
                        ctx.worker.media.resident_snapshot = Some(snapshot);
                    }
                    ctx.outcome.canonical.cut_device_clipboard = cut_devices;
                    ctx.outcome.canonical.cut_clipboard = cut_tracks;
                    ctx.outcome.canonical.committed_redo = history_direction;
                    ctx.outcome.status = Some(operation.installed_status().into());
                    DeviceInsertOutcome::Installed
                }
                Err(reason) => {
                    ctx.outcome.error = Some(reason.to_string());
                    DeviceInsertOutcome::ProjectCommitFailed
                }
            }
        }
        DeviceInsertAudioState::Refused(
            reason @ hex_engine::PlaybackHandoffRejection::LatencyLayoutChanged,
        ) if matches!(
            operation,
            Operation::Device(GraphEditOperation::InsertDevice)
        ) =>
        {
            ctx.outcome.status = Some("device not inserted".into());
            ctx.outcome.error = Some("cannot change latency live · stop playback and retry".into());
            DeviceInsertOutcome::Refused(reason)
        }
        DeviceInsertAudioState::Refused(reason)
            if pending.is_live_return_power_off()
                && reason
                    == hex_engine::PlaybackHandoffRejection::DeviceInsertNeedsConfirmation =>
        {
            ctx.outcome.error =
                Some("running return power off cannot keep this route aligned".into());
            DeviceInsertOutcome::Refused(reason)
        }
        DeviceInsertAudioState::Refused(reason) => {
            if reason == hex_engine::PlaybackHandoffRejection::DeviceInsertNeedsConfirmation {
                ctx.outcome.error = Some(
                    match operation.device() {
                        Some(GraphEditOperation::InsertDevice) => {
                            "stop playback to insert this device"
                        }
                        Some(GraphEditOperation::ReplaceDevice) => {
                            "stop playback to replace this device"
                        }
                        Some(GraphEditOperation::RemoveDevice) => {
                            "stop playback to remove this device"
                        }
                        Some(GraphEditOperation::MoveDevice) => "stop playback to move devices",
                        Some(GraphEditOperation::MoveTrack) => "stop playback to move this track",
                        Some(GraphEditOperation::PowerDevice) => {
                            "stop playback to change device power"
                        }
                        Some(GraphEditOperation::RouteSidechain) => {
                            "stop playback to change sidechain routing"
                        }
                        Some(GraphEditOperation::RemoveTrack) => {
                            "stop playback to remove this track"
                        }
                        Some(GraphEditOperation::RestoreTrack) => {
                            "stop playback to undo track removal"
                        }
                        None => reason.message(),
                    }
                    .into(),
                );
                DeviceInsertOutcome::ConfirmationRequired
            } else {
                if ctx.outcome.error.is_none() {
                    ctx.outcome.error = Some(reason.message().into());
                }
                DeviceInsertOutcome::Refused(reason)
            }
        }
        DeviceInsertAudioState::OutputClosed => {
            ctx.outcome.error = Some("audio output closed · restart audio to recover".into());
            DeviceInsertOutcome::OutputClosed
        }
        DeviceInsertAudioState::Cancelled => {
            if was_offered
                || ctx
                    .outcome
                    .device_insert_proposal()
                    .is_some_and(|control| control.is_cancelled())
            {
                ctx.outcome.status = Some(format!("{edit_name} cancelled"));
            } else {
                ctx.outcome.error = Some(format!("{edit_name} cancelled before installation"));
            }
            DeviceInsertOutcome::Cancelled
        }
        DeviceInsertAudioState::Expired => {
            ctx.outcome.error = Some(format!("{edit_name} timed out before installation"));
            DeviceInsertOutcome::Expired
        }
        DeviceInsertAudioState::Pending | DeviceInsertAudioState::Applying => {
            pending.plugin = plugin;
            pending.proposal_control = ctx.outcome.take_device_insert_proposal();
            ctx.worker.devices.pending_device_insert = Some(pending);
            return ControlFlow::Break(());
        }
    };
    let accepted = outcome == DeviceInsertOutcome::Installed;
    ctx.outcome.with_device_insert(|insert| {
        if operation.device().is_some() {
            insert.complete = Some(DeviceInsertCompletion {
                submission,
                outcome,
            });
        }
        insert.proposal_accepted = accepted;
    });
    if let Some(sink) = ctx.worker.io.events.resident_audio() {
        if let Some(attempt) = verified.as_ref() {
            sink.finish_verified_graph_edit(attempt, accepted);
        } else {
            sink.finish_resident_effect_edit(submission.context, accepted);
        }
    }
    if outcome == DeviceInsertOutcome::ProjectCommitFailed {
        reconcile_audio_after_commit_failure(ctx, verified.is_some());
    }
    if let Some(plugin) = plugin {
        ctx.outcome
            .async_lanes
            .plugin_effect_complete
            .push(plugin.finish(ctx.worker.io.events.sampler_edit_audio(), accepted));
    }
    ControlFlow::Continue(())
}

/// Borrowed worker audio handles needed to resynchronize or fence playback after
/// a canonical project commit failure.
struct CommitFailureAudio<'a> {
    session: &'a Session,
    events: &'a mut WorkerEvents,
    resident_snapshot: &'a mut Option<resident_audio::Snapshot>,
    compiled: Option<&'a (u64, Arc<PreparedRevision>)>,
    admission: sampler_export::Admission<'a>,
    restore_prepared: &'a mut Option<Arc<PreparedRevision>>,
}

/// Reconcile native audio when the callback installed a staged device edit but
/// the canonical project commit failed. Re-publishes the committed project
/// snapshot in Resident mode (or restores compiled playback in legacy mode),
/// and closes/fences the audio sink with an explicit recovery message whenever
/// resynchronization cannot be guaranteed.
fn reconcile_audio_after_commit_failure(ctx: &mut WorkerDispatch<'_>, was_verified: bool) {
    let base_error = ctx
        .outcome
        .error
        .take()
        .unwrap_or_else(|| "project commit failed".into());
    let context = hex_engine::AudioSourceContext {
        project_generation: ctx.worker.doc.project_generation,
        editor_revision: ctx.worker.doc.revision,
    };
    let admission = ctx.worker.io.export_lane.admission_with_resident_owners(
        ctx.worker.media.compiled.as_ref().map(|(_, prepared)| {
            hex_engine::native_device_resources::ControlSamplerSelection {
                sources: ctx.worker.media.current_sources.as_ref(),
                prepared: Some(prepared),
            }
        }),
        ctx.worker.media.resident_seek.as_ref(),
        ctx.worker.media.resident_preview.as_ref(),
    );
    ctx.outcome.error = Some(reconcile_commit_failure_audio(
        CommitFailureAudio {
            session: &ctx.worker.doc.session,
            events: ctx.worker.io.events,
            resident_snapshot: &mut ctx.worker.media.resident_snapshot,
            compiled: ctx.worker.media.compiled.as_ref(),
            admission,
            restore_prepared: &mut ctx.outcome.playback.restore_prepared,
        },
        context,
        was_verified,
        base_error,
    ));
}

fn reconcile_commit_failure_audio(
    audio: CommitFailureAudio<'_>,
    context: hex_engine::AudioSourceContext,
    was_verified: bool,
    base_error: String,
) -> String {
    let CommitFailureAudio {
        session,
        events,
        resident_snapshot,
        compiled,
        admission,
        restore_prepared,
    } = audio;
    if !was_verified
        && events.resident_publication_enabled()
        && (session.uses_ordinary_worker_publication() || resident_snapshot.is_some())
    {
        let resync = events
            .resident_audio()
            .ok_or(SessionError::Invalid("native worker unavailable"))
            .and_then(|sink| {
                session.publish_resident_snapshot(
                    context,
                    sink,
                    admission,
                    resident_snapshot.as_ref(),
                )
            });
        match resync {
            Ok(restored) => {
                *resident_snapshot = Some(restored);
                format!("{base_error}; audio resynchronized to committed project")
            }
            Err(resync_error) => {
                if let Some(sink) = events.sampler_edit_audio() {
                    sink.close();
                }
                format!(
                    "{base_error}; audio output closed after resync failed ({resync_error}) · restart audio to recover"
                )
            }
        }
    } else if was_verified || session.audio_mode() == DocumentAudioMode::VerifiedStreaming {
        if let Some(sink) = events.sampler_edit_audio() {
            sink.close();
        }
        format!(
            "{base_error}; audio output closed to prevent model desync · restart audio to recover"
        )
    } else if let Some((_, prepared)) = compiled {
        *restore_prepared = Some(Arc::clone(prepared));
        format!("{base_error}; audio resynchronized to committed project")
    } else {
        if let Some(sink) = events.sampler_edit_audio() {
            sink.close();
        }
        format!(
            "{base_error}; audio output closed to prevent model desync · restart audio to recover"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    struct CommitFailureSink {
        resident: bool,
        allow_publish: bool,
        published_contexts: Arc<Mutex<Vec<hex_engine::AudioSourceContext>>>,
        close_calls: Arc<AtomicUsize>,
    }

    impl WorkerAudioSink for CommitFailureSink {
        fn initialize(&mut self, _shutdown: &AtomicBool) -> Result<u32, String> {
            Ok(48_000)
        }
        fn canonical_changed(&mut self, _source: Arc<CanonicalAudioSourceSnapshot>) {}
        fn poll(&mut self) {}
        fn close(&mut self) {
            self.close_calls.fetch_add(1, Ordering::AcqRel);
        }
        fn resident_publication_enabled(&self) -> bool {
            self.resident
        }
        fn publish_resident(
            &mut self,
            request: crate::service::ResidentPublicationRequest<'_>,
            _admit: &mut dyn FnMut(
                &[hex_engine::native_device_resources::DeviceResourceAdmission<'_>],
            ) -> Result<(), String>,
        ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
            if self.allow_publish {
                self.published_contexts
                    .lock()
                    .unwrap()
                    .push(request.metadata.context);
                Ok(ResidentPublicationAcceptance::Submitted {
                    output_identity: 1,
                    audio_revision: 7,
                })
            } else {
                Err(Box::new(ResidentPublicationRefusal {
                    kind: ResidentPublicationFailure::Other,
                    playback: request.playback,
                    error: "native audio sink refused resync".into(),
                }))
            }
        }
    }

    fn resident_session_with_limits() -> Session {
        Session::new(48_000, 8, 1024)
            .unwrap()
            .with_native_reservation(crate::ResidentNativeReservation {
                storage: hex_engine::AudioStorageLedgerReservation {
                    data_rows: 128,
                    handle_rows: 16,
                    root_rows: 8,
                    max_retained_bytes: 64 * 1024 * 1024,
                    max_construction_peak_bytes: 64 * 1024 * 1024,
                },
                max_scan_frames: 48_000 * 60,
            })
            .unwrap()
    }

    #[test]
    fn commit_failure_republishes_committed_project_in_resident_mode() {
        let session = resident_session_with_limits();
        let published = Arc::new(Mutex::new(Vec::new()));
        let closes = Arc::new(AtomicUsize::new(0));
        let (tx, _rx) = mpsc::sync_channel(4);
        let mut events = WorkerEvents::new(
            tx,
            Arc::new(AtomicBool::new(false)),
            Some(Box::new(CommitFailureSink {
                resident: true,
                allow_publish: true,
                published_contexts: Arc::clone(&published),
                close_calls: Arc::clone(&closes),
            })),
        );
        let mut snapshot = None;
        let mut restore = None;
        let context = hex_engine::AudioSourceContext {
            project_generation: 3,
            editor_revision: 11,
        };
        let message = reconcile_commit_failure_audio(
            CommitFailureAudio {
                session: &session,
                events: &mut events,
                resident_snapshot: &mut snapshot,
                compiled: None,
                admission: sampler_export::Admission::default(),
                restore_prepared: &mut restore,
            },
            context,
            false,
            "staged edit changed".into(),
        );
        assert!(
            message.contains("audio resynchronized to committed project"),
            "unexpected message: {message}"
        );
        assert_eq!(*published.lock().unwrap(), vec![context]);
        assert_eq!(closes.load(Ordering::Acquire), 0);
        assert!(snapshot.is_some());
        assert!(restore.is_none());
    }

    #[test]
    fn commit_failure_fences_audio_sink_when_resident_resync_fails() {
        let session = resident_session_with_limits();
        let published = Arc::new(Mutex::new(Vec::new()));
        let closes = Arc::new(AtomicUsize::new(0));
        let (tx, _rx) = mpsc::sync_channel(4);
        let mut events = WorkerEvents::new(
            tx,
            Arc::new(AtomicBool::new(false)),
            Some(Box::new(CommitFailureSink {
                resident: true,
                allow_publish: false,
                published_contexts: Arc::clone(&published),
                close_calls: Arc::clone(&closes),
            })),
        );
        let mut snapshot = None;
        let mut restore = None;
        let context = hex_engine::AudioSourceContext {
            project_generation: 3,
            editor_revision: 11,
        };
        let message = reconcile_commit_failure_audio(
            CommitFailureAudio {
                session: &session,
                events: &mut events,
                resident_snapshot: &mut snapshot,
                compiled: None,
                admission: sampler_export::Admission::default(),
                restore_prepared: &mut restore,
            },
            context,
            false,
            "staged edit changed".into(),
        );
        assert!(message.contains("restart audio to recover"));
        assert_eq!(closes.load(Ordering::Acquire), 1);
        assert!(snapshot.is_none());
    }

    #[test]
    fn commit_failure_fences_audio_sink_for_verified_graph_edits() {
        let session = resident_session_with_limits();
        let published = Arc::new(Mutex::new(Vec::new()));
        let closes = Arc::new(AtomicUsize::new(0));
        let (tx, _rx) = mpsc::sync_channel(4);
        let mut events = WorkerEvents::new(
            tx,
            Arc::new(AtomicBool::new(false)),
            Some(Box::new(CommitFailureSink {
                resident: true,
                allow_publish: true,
                published_contexts: Arc::clone(&published),
                close_calls: Arc::clone(&closes),
            })),
        );
        let mut snapshot = None;
        let mut restore = None;
        let context = hex_engine::AudioSourceContext {
            project_generation: 4,
            editor_revision: 2,
        };
        let message = reconcile_commit_failure_audio(
            CommitFailureAudio {
                session: &session,
                events: &mut events,
                resident_snapshot: &mut snapshot,
                compiled: None,
                admission: sampler_export::Admission::default(),
                restore_prepared: &mut restore,
            },
            context,
            true,
            "staged edit changed".into(),
        );
        assert!(message.contains("restart audio to recover"));
        assert_eq!(closes.load(Ordering::Acquire), 1);
        assert!(published.lock().unwrap().is_empty());
    }

    #[test]
    fn commit_failure_restores_compiled_playback_in_legacy_mode() {
        let session = Session::new(48_000, 8, 1024).unwrap();
        let prepared = session.compile_prepared_revision(None).unwrap();
        let closes = Arc::new(AtomicUsize::new(0));
        let (tx, _rx) = mpsc::sync_channel(4);
        let mut events = WorkerEvents::new(
            tx,
            Arc::new(AtomicBool::new(false)),
            Some(Box::new(CommitFailureSink {
                resident: false,
                allow_publish: true,
                published_contexts: Arc::new(Mutex::new(Vec::new())),
                close_calls: Arc::clone(&closes),
            })),
        );
        let mut snapshot = None;
        let mut restore = None;
        let compiled = (1, Arc::clone(&prepared));
        let message = reconcile_commit_failure_audio(
            CommitFailureAudio {
                session: &session,
                events: &mut events,
                resident_snapshot: &mut snapshot,
                compiled: Some(&compiled),
                admission: sampler_export::Admission::default(),
                restore_prepared: &mut restore,
            },
            hex_engine::AudioSourceContext {
                project_generation: 1,
                editor_revision: 1,
            },
            false,
            "staged edit changed".into(),
        );
        assert!(
            message.contains("audio resynchronized to committed project"),
            "unexpected message: {message}"
        );
        assert_eq!(closes.load(Ordering::Acquire), 0);
        assert!(restore.is_some());
    }
}
