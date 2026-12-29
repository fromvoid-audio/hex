//! Active-output resident graph publication, tempo cut fencing, and rollback custody.
use super::*;

fn prepare_resident_tempo_cut(
    control: &hex_audio::prepared::PublicationControl,
    playback: &Playback,
    edit: ResidentTempoEdit<'_>,
) -> Option<hex_audio::prepared::FencedTempoCut> {
    use hex_audio::prepared::{SESSION_ROUTE_CAPACITY, SessionRouteEntry, SessionRouteOwner};
    if control.output_identity() != Some(edit.source.output_identity)
        || playback.has_foreign_continuation_states()
    {
        return None;
    }
    let source = control.status.recording_source()?;
    if source.audio_revision != edit.source.audio_revision || source.context != edit.source.context
    {
        return None;
    }
    let (observation, fence) = control.capture_running_transport_fence()?;
    let mut routes = [SessionRouteEntry::default(); SESSION_ROUTE_CAPACITY];
    let snapshot = control.status.session_routes(&mut routes)?;
    if snapshot.audio_revision != edit.source.audio_revision
        || snapshot.route_state_generation != fence.route_state_generation()
        || routes[..snapshot.count]
            .iter()
            .any(|entry| entry.owner != SessionRouteOwner::Arrangement || entry.pending.is_some())
    {
        return None;
    }
    // Give the ordinary resource publisher time to enqueue. Hosted workers
    // use two of their configured quanta on the original performance clock.
    let lead = control
        .plugin_callback_quantum_on_control()
        .map_or(256, |quantum| u64::from(quantum) * 2);
    // File pages need worker pickup before the exact cut. Leave up to four
    // ordinary demand quanta of lead, inside the existing edit receipt bound.
    let lead = if playback.contains_streamed_sources() {
        lead.max(1024)
    } else {
        lead
    };
    let candidate = playback.prepared_revision()?;
    if let Some(missed) = edit.retry_of {
        if missed.output_identity != edit.source.output_identity {
            return None;
        }
        // Leave additional lead after a proven miss, on the same clock fence.
        return control
            .reprepare_missed_tempo_cut(
                missed.audio_revision,
                missed.context,
                edit.previous,
                candidate,
                observation.performance_frame.checked_add(lead * 2)?,
            )
            .ok()
            .flatten();
    }
    control
        .prepare_fenced_tempo_anchor(
            edit.source.audio_revision,
            edit.source.context.project_generation,
            Arc::clone(edit.previous),
            Arc::clone(candidate),
            observation.performance_frame.checked_add(lead)?,
        )
        .ok()
        .flatten()
}

pub(super) struct ActiveOutputPublication<'a> {
    pub(super) playback: Playback,
    pub(super) observation: Arc<hex_engine::PreparedPlaybackObservation>,
    pub(super) metadata: ResidentPublicationMetadata,
    pub(super) policy: ResidentPublicationPolicy,
    pub(super) tempo_edit: Option<ResidentTempoEdit<'a>>,
    pub(super) device_insert_control: Option<&'a hex_session::service::PluginEffectControl>,
    pub(super) replacing_document: bool,
    pub(super) on_replacement_output: bool,
    pub(super) section_policy: Option<hex_audio::prepared::PublicationPolicy>,
    pub(super) hosted_insert: Option<Arc<hex_session::service::PluginEffectControl>>,
    pub(super) observation_slot: usize,
    pub(super) edit_admitted: &'a std::cell::Cell<bool>,
    pub(super) edit_cancellation: Option<&'a hex_session::service::RequestCancellation>,
    pub(super) cancellation_error: &'static str,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) continuation_fence: Option<(hex_audio::prepared::AppliedAudioSource, u64, bool)>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) isolated_replay: bool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) parameter_source: Option<(hex_audio::prepared::AppliedAudioSource, u64, bool)>,
}

impl NativeAudioSink {
    pub(super) fn publish_resident_to_active_output(
        &mut self,
        request: ActiveOutputPublication<'_>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
        let ActiveOutputPublication {
            playback,
            observation,
            metadata,
            policy,
            tempo_edit,
            device_insert_control,
            replacing_document,
            on_replacement_output,
            section_policy,
            hosted_insert,
            observation_slot,
            edit_admitted,
            edit_cancellation,
            cancellation_error,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            continuation_fence,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            isolated_replay,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            parameter_source,
        } = request;
        let section_loop = playback.section_loop();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let parameter_loop = self
            .plugins
            .parameter_loop_source(&playback, metadata.context);
        let powered_off = playback
            .prepared_revision()
            .and_then(|revision| revision.sole_powered_off_device_on_control())
            .filter(|identity| {
                observation.processor_status(
                    identity.device_id(),
                    hex_engine::DeviceTypeId::from_static("hex.vst3"),
                ) == Some(hex_engine::PreparedDeviceProcessing::PoweredOff)
            });
        let publication_cancelled = || {
            edit_cancellation.is_some_and(hex_session::service::RequestCancellation::is_cancelled)
        };
        let replacement_deadline = self
            .lifecycle
            .replacement_output
            .as_ref()
            .map(|replacement| replacement.deadline);
        let request_cancellation = self.request_cancellation.as_ref();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let stopped_history = self
            .stopped_foreign_history
            .as_ref()
            .filter(|lease| lease.context == metadata.context)
            .map(|lease| (lease.source, lease.fence));
        // Active-output refusal never enters the offline slot. The prospective view already
        // includes the active book, so it must not also be selected from resident_inventory.
        if let Some(control) = self
            .output
            .as_mut()
            .filter(|_| !replacing_document || on_replacement_output)
            .and_then(|output| output.publication.control())
        {
            control.reclaim();
            let output_identity = match control.output_identity() {
                Some(identity) => identity,
                None => {
                    return Err(Box::new(ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback,
                        error: "audio output identity unavailable".into(),
                    }));
                }
            };
            let rebind_policy = self
                .lifecycle
                .document_rebind
                .as_ref()
                .filter(|rebind| rebind.context == metadata.context)
                .map(|rebind| {
                    hex_audio::prepared::PublicationPolicy::InstallUnderStoppedArrangement(
                        rebind.fence,
                    )
                });
            let approved_insert = if let ResidentPublicationPolicy::DeviceInsert {
                confirmation: Some(refused),
                ..
            } = policy
            {
                let Some(consent) = resident_insert_consent(control, refused)
                    .filter(|consent| consent.candidate_context() == metadata.context)
                else {
                    return Err(Box::new(ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback,
                        error: "device insert confirmation is no longer current".into(),
                    }));
                };
                Some(consent)
            } else {
                None
            };
            let resident_device_deadline = match policy {
                ResidentPublicationPolicy::DeviceInsert {
                    preparation_deadline,
                    ..
                } => Some(preparation_deadline),
                _ => None,
            };
            let policy = match policy {
                ResidentPublicationPolicy::DeviceInsert {
                    predecessor: expected,
                    stopped_fence,
                    ..
                } => {
                    let source = control.status.recording_source().filter(|source| {
                        source.output_identity == expected.output_identity
                            && source.audio_revision == expected.audio_revision
                            && Some(source.context) == expected.source_context
                    });
                    let fence = control.capture_fresh_runtime_fence();
                    let (Some(predecessor), Some(fence)) = (source, fence) else {
                        return Err(Box::new(ResidentPublicationRefusal {
                            kind: hex_session::service::ResidentPublicationFailure::Other,
                            playback,
                            error: "device insert lost its installed source".into(),
                        }));
                    };
                    if let Some(stopped) = stopped_fence
                        && (control
                            .status
                            .paused_input_interval()
                            .is_none_or(|(source, _)| source != predecessor)
                            || stopped.output_identity != output_identity
                            || stopped.active_audio_revision != fence.expected_active_revision()
                            || stopped.route_generation != fence.route_state_generation()
                            || stopped.admitted_command_ticket != fence.admitted_command_ticket()
                            || stopped.output_fault_epoch != fence.output_fault_epoch()
                            || stopped.consumed_stop_generation != fence.consumed_stop_generation())
                    {
                        return Err(Box::new(ResidentPublicationRefusal {
                            kind: hex_session::service::ResidentPublicationFailure::Other,
                            playback,
                            error: "stopped audio source changed during preparation".into(),
                        }));
                    }
                    hex_audio::prepared::PublicationPolicy::DeviceInsert { predecessor, fence }
                }
                ResidentPublicationPolicy::ArrangementEdit => {
                    let Some(policy) = section_policy else {
                        return Err(Box::new(ResidentPublicationRefusal {
                            kind: hex_session::service::ResidentPublicationFailure::Other,
                            playback,
                            error: "stopped arrangement fence unavailable".into(),
                        }));
                    };
                    policy
                }
                ResidentPublicationPolicy::InheritRuntime
                | ResidentPublicationPolicy::InheritRuntimeAt(_) => {
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    if let Some((source, fence)) = stopped_history {
                        hex_audio::prepared::PublicationPolicy::InheritUnderStoppedNative {
                            source,
                            fence,
                        }
                    } else if let Some((source, transport_epoch, playing)) = parameter_source {
                        hex_audio::prepared::PublicationPolicy::InheritUnderNativeParameter {
                            source,
                            transport_epoch,
                            playing,
                        }
                    } else {
                        hex_audio::prepared::PublicationPolicy::InheritRuntime
                    }
                    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                    hex_audio::prepared::PublicationPolicy::InheritRuntime
                }
                ResidentPublicationPolicy::InstallFreshRuntime => {
                    if let Some(policy) = rebind_policy {
                        policy
                    } else {
                        match self.plugins.restore_policy(metadata.context) {
                            Ok(Some(policy)) if metadata.stopped_restore => policy,
                            Ok(None) => hex_audio::prepared::PublicationPolicy::InstallFreshRuntime,
                            Ok(Some(_)) => {
                                return Err(Box::new(ResidentPublicationRefusal {
                                    kind: hex_session::service::ResidentPublicationFailure::Other,
                                    playback,
                                    error: "stopped vst3 restore owns publication".into(),
                                }));
                            }
                            Err(error) => {
                                return Err(Box::new(ResidentPublicationRefusal {
                                    kind: hex_session::service::ResidentPublicationFailure::Other,
                                    playback,
                                    error,
                                }));
                            }
                        }
                    }
                }
                ResidentPublicationPolicy::RestorePluginState => rebind_policy
                    .unwrap_or(hex_audio::prepared::PublicationPolicy::InstallFreshRuntime),
                ResidentPublicationPolicy::ReplaceDocument { .. } => {
                    self.plugins
                        .cancel_restore_for_document_replacement(Some(control));
                    hex_audio::prepared::PublicationPolicy::InstallFreshRuntime
                }
                ResidentPublicationPolicy::FreshIfUnchanged(expected)
                | ResidentPublicationPolicy::QuantizedSeekWhenReady {
                    fence: expected, ..
                } => {
                    let Some(actual) = control.capture_fresh_runtime_fence().filter(|actual| {
                        expected.output_identity == output_identity
                            && expected.active_audio_revision == actual.expected_active_revision()
                            && expected.route_generation == actual.route_state_generation()
                            && expected.admitted_command_ticket == actual.admitted_command_ticket()
                            && expected.output_fault_epoch == actual.output_fault_epoch()
                            && expected.consumed_stop_generation
                                == actual.consumed_stop_generation()
                    }) else {
                        return Err(Box::new(ResidentPublicationRefusal {
                            kind: hex_session::service::ResidentPublicationFailure::Other,
                            playback,
                            error: "audio runtime changed while preparing graph".into(),
                        }));
                    };
                    match policy {
                        ResidentPublicationPolicy::QuantizedSeekWhenReady {
                            quantization, ..
                        } => {
                            hex_audio::prepared::PublicationPolicy::InstallQuantizedSeekWhenReady {
                                fence: actual,
                                quantization,
                            }
                        }
                        _ => {
                            hex_audio::prepared::PublicationPolicy::InstallFreshRuntimeIfUnchanged(
                                actual,
                            )
                        }
                    }
                }
            };
            let retired = self.resident.retired_admission();
            let pending = self.resident.pending.as_ref().map_or(
                DeviceResourceAdmission::default(),
                |pending| {
                    DeviceResourceAdmission::unpublished_on_control(
                        &pending.playback,
                        pending.resources.as_ref(),
                    )
                },
            );
            let mut retained_playback = playback;
            // Fresh runtime replacements for the same document (such as stopped
            // VST3 buffer resets before Play, plugin-state restores, stopped
            // arrangement edits, and fresh seeks) construct a brand-new
            // `Playback` whose metronome defaults to off. Carry the active
            // output's metronome toggle forward so pressing Play never turns
            // the metronome off on its own.
            if !replacing_document
                && matches!(
                    policy,
                    hex_audio::prepared::PublicationPolicy::InstallFreshRuntime
                        | hex_audio::prepared::PublicationPolicy::InstallUnderStoppedArrangement(_)
                        | hex_audio::prepared::PublicationPolicy::InstallUnderNativeEpoch(_)
                        | hex_audio::prepared::PublicationPolicy::InstallFreshRuntimeIfUnchanged(_)
                        | hex_audio::prepared::PublicationPolicy::InstallQuantizedSeekWhenReady { .. }
                )
                && control
                    .status
                    .metronome_enabled
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                retained_playback.inherit_metronome_toggle(true);
            }
            const NATIVE_GRAPH_BUSY_TIMEOUT: std::time::Duration =
                std::time::Duration::from_secs(5);
            let busy_deadline = replacement_deadline
                .unwrap_or_else(|| std::time::Instant::now() + NATIVE_GRAPH_BUSY_TIMEOUT);
            let insert_control = hosted_insert.as_deref().or(device_insert_control);
            let result = loop {
                let cut = tempo_edit
                    .and_then(|edit| prepare_resident_tempo_cut(control, &retained_playback, edit));
                #[cfg(all(test, feature = "allocation-probe"))]
                if let Some((ready, resume)) = self.hooks.native_graph_gate.take()
                    && (ready.send(()).is_err()
                        || resume
                            .recv_timeout(std::time::Duration::from_secs(10))
                            .is_err())
                {
                    return Err(Box::new(ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback: retained_playback,
                        error: "fixture native graph publication gate closed".into(),
                    }));
                }
                if let Some(deadline) = replacement_deadline
                    && let Err(error) =
                        super::document_output::check_deadline(deadline, request_cancellation)
                {
                    return Err(Box::new(ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback: retained_playback,
                        error,
                    }));
                }
                if !edit_admitted.get() && publication_cancelled() {
                    return Err(Box::new(ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback: retained_playback,
                        error: cancellation_error.into(),
                    }));
                }
                let bind_insert_receipt =
                    |receipt: &hex_audio::prepared::CancellablePublicationReceipt| {
                        if let Some(operation) = insert_control {
                            operation.bind_device_insert_receipt(Box::new(InsertReceipt {
                                submission: ResidentGraphSubmission {
                                    output_identity: receipt.output_identity(),
                                    audio_revision: receipt.revision(),
                                    context: metadata.context,
                                },
                                receipt: receipt.clone(),
                            }));
                        }
                    };
                let published = match (resident_device_deadline, cut) {
                    (Some(deadline), _) => {
                        let admit_resources = |prospective: DeviceResourceAdmission<'_>| {
                            admit(&[prospective, retired, pending])
                        };
                        if let Some(consent) = approved_insert {
                            control.publish_confirmed_device_insert_with_receipt_on_control(
                                retained_playback,
                                consent,
                                deadline,
                                bind_insert_receipt,
                                admit_resources,
                            )
                        } else {
                            control.publish_device_insert_with_receipt_on_control(
                                retained_playback,
                                policy,
                                metadata.context,
                                deadline,
                                bind_insert_receipt,
                                admit_resources,
                            )
                        }
                    }
                    (None, None) if tempo_edit.is_some_and(|edit| edit.retry_of.is_some()) => {
                        Err(hex_audio::prepared::AdmittedPublishError::Admission {
                            reason: "tempo retry lost its original running source".into(),
                            playback: Box::new(retained_playback),
                        })
                    }
                    (None, Some(cut)) => control.publish_tempo_cut_with_admission_on_control(
                        retained_playback,
                        cut,
                        metadata.context,
                        |prospective| admit(&[prospective, retired, pending]),
                    ),
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    _ if retained_playback.has_foreign_continuation_states()
                        && !isolated_replay =>
                    {
                        match self.plugins.sequenced_publication_request(
                            Some(control),
                            self.desired.as_deref(),
                            metadata.context,
                            &retained_playback,
                        ) {
                            Ok(Some(request))
                                if continuation_fence
                                    == Some((
                                        request.source,
                                        request.transport_epoch,
                                        request.playing,
                                    )) =>
                            {
                                control.publish_native_parameter_continuation_on_control(
                                    retained_playback,
                                    request,
                                    |prospective| admit(&[prospective, retired, pending]),
                                )
                            }
                            Ok(_) => Err(hex_audio::prepared::AdmittedPublishError::Admission {
                                reason: "vst3 continuation gesture changed".into(),
                                playback: Box::new(retained_playback),
                            }),
                            Err(error) => {
                                Err(hex_audio::prepared::AdmittedPublishError::Admission {
                                    reason: error,
                                    playback: Box::new(retained_playback),
                                })
                            }
                        }
                    }
                    _ if control.needs_ordinary_handoff_from_verified() => {
                        if let Some(preparation) = self.verified.reclaim_cancelled_preparation() {
                            let _ = control.cancel_audio_candidate_preparation(preparation.token);
                        }
                        let predecessor = control.status.applied_audio_source();
                        control.publish_ordinary_handoff_from_verified_on_control(
                            retained_playback,
                            output_identity,
                            predecessor,
                            metadata.context,
                            |prospective| admit(&[prospective, retired, pending]),
                        )
                    }
                    _ => control.publish_with_admission_and_source_on_control(
                        retained_playback,
                        policy,
                        metadata.context,
                        |prospective| admit(&[prospective, retired, pending]),
                    ),
                };
                // Observe the real Root refusal, never synthesize contention,
                // source readiness, admission or an audio acknowledgement.
                #[cfg(all(test, feature = "allocation-probe"))]
                if let Err(hex_audio::prepared::AdmittedPublishError::Publication(error)) =
                    &published
                    && error.kind == hex_audio::prepared::PublishErrorKind::GraphPreparationBusy
                    && let Some(observer) = self.hooks.native_graph_busy_observer.as_ref()
                {
                    let _ = observer.try_send(());
                }
                match published {
                    Err(hex_audio::prepared::AdmittedPublishError::Publication(error))
                        if error.kind
                            == hex_audio::prepared::PublishErrorKind::GraphPreparationBusy =>
                    {
                        // Root checks the original device deadline and consent on
                        // every attempt. No receipt is bound until retention wins.
                        if insert_control.is_some_and(|operation| operation.is_cancelled()) {
                            return Err(Box::new(ResidentPublicationRefusal {
                                kind: hex_session::service::ResidentPublicationFailure::Other,
                                playback: *error.playback,
                                error: "device insertion was cancelled".into(),
                            }));
                        }
                        if std::time::Instant::now() >= busy_deadline {
                            break Err(hex_audio::prepared::AdmittedPublishError::Publication(
                                error,
                            ));
                        }
                        // Root has not retained sources or enqueued the graph,
                        // but the caller's admission hook may already have won.
                        // Retry the exact graph and preserve that cutoff while
                        // the resource owner rolls back its unpublished proposal.
                        retained_playback = *error.playback;
                        control.wait_control_progress(std::time::Duration::from_millis(5));
                    }
                    result => break result,
                }
            };
            return match result {
                Ok(audio_revision) => {
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    if let Some(before) = parameter_loop {
                        self.plugins.parameter_loop_submitted(
                            before,
                            hex_audio::prepared::AppliedAudioSource {
                                context: metadata.context,
                                audio_revision,
                                output_identity,
                            },
                        );
                    }
                    if metadata.stopped_restore {
                        self.plugins.restore_submitted(audio_revision);
                    }
                    // Initial worker publication can precede Client exposure. The accepted
                    // control already proves this identity; retain its exact submission now
                    // rather than losing the observation while deliver_open is still pending.
                    if section_policy.is_some() {
                        self.section_submitted(audio_revision);
                    }
                    self.resident.current_submission = Some(ResidentRuntimeLoop {
                        output_identity,
                        audio_revision,
                        source_context: Some(metadata.context),
                        source_origin: metadata.source_origin,
                        section_loop,
                    });
                    // Keep `active_live_preview` intact until the callback
                    // actually installs `audio_revision` and emits `SourceChanged`;
                    // if the candidate graph is rejected, `clear_live_parameter_preview`
                    // must still be able to send `Command::Clear` to the predecessor.
                    self.resident.capture_target = observation.native_parameter_input_target();
                    self.lifecycle.output_identity = Some(output_identity);
                    self.resident.observations[observation_slot] = Some(Arc::clone(&observation));
                    self.resident.powered_off_sources[observation_slot] =
                        powered_off.map(|device| {
                            (
                                hex_audio::prepared::AppliedAudioSource {
                                    context: metadata.context,
                                    audio_revision,
                                    output_identity,
                                },
                                device,
                            )
                        });
                    self.observe(
                        metadata.context,
                        "submitted",
                        EditorPublicationState::ResidentSubmitted {
                            audio_revision,
                            metadata: Box::new(metadata),
                            observation,
                        },
                    );
                    Ok(ResidentPublicationAcceptance::Submitted {
                        output_identity,
                        audio_revision,
                    })
                }
                Err(hex_audio::prepared::AdmittedPublishError::Admission { reason, playback }) => {
                    Err(Box::new(ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback: *playback,
                        error: reason,
                    }))
                }
                Err(hex_audio::prepared::AdmittedPublishError::Publication(error)) => {
                    let kind = match error.kind {
                        hex_audio::prepared::PublishErrorKind::NativeSourceUnavailable => {
                            hex_session::service::ResidentPublicationFailure::NativeSourceUnavailable
                        }
                        hex_audio::prepared::PublishErrorKind::GraphPreparationBusy
                        | hex_audio::prepared::PublishErrorKind::Other => {
                            hex_session::service::ResidentPublicationFailure::Other
                        }
                    };
                    Err(Box::new(ResidentPublicationRefusal {
                        kind,
                        playback: *error.playback,
                        error: error.reason.into(),
                    }))
                }
            };
        }
        Err(Box::new(ResidentPublicationRefusal {
            kind: hex_session::service::ResidentPublicationFailure::Other,
            playback,
            error: "active audio publication endpoint is closed".into(),
        }))
    }
}
