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

pub(in crate::native_audio) struct ResidentGraphPublication<'a> {
    pub playback: Playback,
    pub resources: Option<&'a PreparedDeviceResources>,
    pub observation: Arc<hex_engine::PreparedPlaybackObservation>,
    pub metadata: ResidentPublicationMetadata,
    pub policy: ResidentPublicationPolicy,
    pub metadata_limit: usize,
    pub file_sources: Option<&'a hex_session::service::ResidentFileSet>,
    pub tempo_edit: Option<ResidentTempoEdit<'a>>,
    pub device_insert_control: Option<&'a hex_session::service::PluginEffectControl>,
}

impl NativeAudioSink {
    /// Retry native Work contention with the exact returned graph. Once the
    /// caller's admission hook wins, later source intent cannot cancel that
    /// owned work; actual enqueue/refusal still determines its terminal.
    pub(in super::super) fn publish_resident_graph(
        &mut self,
        request: ResidentGraphPublication<'_>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
        let ResidentGraphPublication {
            playback,
            resources,
            observation,
            metadata,
            policy,
            metadata_limit,
            file_sources,
            tempo_edit,
            device_insert_control,
        } = request;
        let tempo_edit =
            tempo_edit.filter(|_| matches!(policy, ResidentPublicationPolicy::InheritRuntimeAt(_)));
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let mut playback = playback;
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let playback = playback;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let mut continuation_fence = None;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let mut isolated_replay = false;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            let control = self
                .output
                .as_mut()
                .and_then(|output| output.publication.control());
            let request = match self.plugins.sequenced_publication_request(
                control.as_deref(),
                self.desired.as_deref(),
                metadata.context,
                &playback,
            ) {
                Ok(request) => request,
                Err(error) => {
                    return Err(Box::new(ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback,
                        error,
                    }));
                }
            };
            match request {
                Some(request)
                    if matches!(
                        policy,
                        ResidentPublicationPolicy::InheritRuntime
                            | ResidentPublicationPolicy::InheritRuntimeAt(_)
                    ) =>
                {
                    continuation_fence =
                        Some((request.source, request.transport_epoch, request.playing));
                    let valid = if playback.has_foreign_continuation_states() {
                        playback.foreign_continuation_states_match_on_control(
                            request.identity,
                            request.binding,
                            request.previous_state,
                            request.capture.state(),
                        )
                    } else {
                        playback
                            .retain_foreign_continuation_states_on_control(
                                request.identity,
                                request.binding,
                                request.previous_state.clone(),
                                request.capture.state().clone(),
                            )
                            .is_ok()
                    };
                    if !valid {
                        return Err(Box::new(ResidentPublicationRefusal {
                            kind: hex_session::service::ResidentPublicationFailure::Other,
                            playback,
                            error: "vst3 continuation state differs".into(),
                        }));
                    }
                }
                Some(_) => {
                    return Err(Box::new(ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback,
                        error: "vst3 continuation policy differs".into(),
                    }));
                }
                None => {
                    if matches!(
                        policy,
                        ResidentPublicationPolicy::InheritRuntime
                            | ResidentPublicationPolicy::InheritRuntimeAt(_)
                    ) {
                        match self
                            .plugins
                            .retain_isolated_replay_states(metadata.context, &mut playback)
                        {
                            Ok(retained) => isolated_replay = retained,
                            Err(error) => {
                                return Err(Box::new(ResidentPublicationRefusal {
                                    kind: hex_session::service::ResidentPublicationFailure::Other,
                                    playback,
                                    error,
                                }));
                            }
                        }
                    }
                    if playback.has_foreign_continuation_states() && !isolated_replay {
                        return Err(Box::new(ResidentPublicationRefusal {
                            kind: hex_session::service::ResidentPublicationFailure::Other,
                            playback,
                            error: "vst3 continuation gesture changed".into(),
                        }));
                    }
                }
            }
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let parameter_source = self.plugins.override_publication_source(metadata.context);
        let native_publication = self.plugins.preparing_edit(metadata.context)
            || playback.foreign_nodes_on_control().next().is_some();
        let edit_cancellation = self
            .request_cancellation
            .as_ref()
            .filter(|cancellation| {
                native_publication
                    || tempo_edit.is_some()
                    || cancellation.requires_publication_admission_check()
            })
            .cloned();
        let cancellation_error = if native_publication {
            "vst3 edit cancelled before admission"
        } else {
            "edit cancelled before admission"
        };
        let publication_cancelled = || {
            edit_cancellation
                .as_ref()
                .is_some_and(hex_session::service::RequestCancellation::is_cancelled)
        };
        let edit_admitted = std::cell::Cell::new(false);
        let mut guarded_admit = |resources: &[DeviceResourceAdmission<'_>]| {
            if !edit_admitted.get() && publication_cancelled() {
                return Err(cancellation_error.into());
            }
            admit(resources)?;
            edit_admitted.set(true);
            Ok(())
        };
        let admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String> =
            &mut guarded_admit;
        if let Err(error) = self.plugins.check_reopen_publication(
            metadata.context,
            matches!(policy, ResidentPublicationPolicy::RestorePluginState),
        ) {
            return Err(Box::new(ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback,
                error,
            }));
        }
        self.remember_applied_loop();
        self.poll_section_edit();
        // A request can wake the Session worker directly after the callback's
        // restore ACK, before its next idle poll. Retire that exact applied
        // gate before testing a successor publication, as for section edits.
        if let Some(control) = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
        {
            self.plugins.poll_restore(
                control,
                self.desired.as_ref().map(|source| source.context()),
            );
        }
        let offline_edit = matches!(policy, ResidentPublicationPolicy::ArrangementEdit)
            && self.offline_section_edit.is_some();
        if offline_edit && self.output.is_some() {
            self.cancel_section_edit();
            return Err(Box::new(ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback,
                error: "audio output opened during the arrangement edit; try again".into(),
            }));
        }
        let section_policy = if offline_edit {
            None
        } else if matches!(policy, ResidentPublicationPolicy::ArrangementEdit) {
            match self.section_publication_policy() {
                Ok(policy) => Some(policy),
                Err(error) => {
                    return Err(Box::new(ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback,
                        error,
                    }));
                }
            }
        } else if self.section_edit.is_some() {
            return Err(Box::new(ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback,
                error: "stopped arrangement edit is pending".into(),
            }));
        } else {
            None
        };
        let powered_off = playback
            .prepared_revision()
            .and_then(|revision| revision.sole_powered_off_device_on_control())
            .filter(|identity| {
                observation.processor_status(
                    identity.device_id(),
                    hex_engine::DeviceTypeId::from_static("hex.vst3"),
                ) == Some(hex_engine::PreparedDeviceProcessing::PoweredOff)
            });
        self.reap_resident_control_owners();
        let existing = self.resident.observations.iter().position(|row| {
            row.as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, &observation))
        });
        let Some(observation_slot) =
            existing.or_else(|| self.resident.observations.iter().position(Option::is_none))
        else {
            return Err(Box::new(ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback,
                error: "audio observation retirement is waiting for capacity".into(),
            }));
        };
        self.flush_events();
        let replacing_document =
            matches!(policy, ResidentPublicationPolicy::ReplaceDocument { .. });
        // Current-output publication needs its previous observation delivered.
        // A document replacement uses either a private output or offline
        // retention. Observations of the previous endpoint do not gate that
        // admission; a refusal leaves the previous document canonical.
        if !replacing_document
            && (self.events.pending_observation.is_some()
                || self.events.pending_status_observation.is_some())
        {
            return Err(Box::new(ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback,
                error: "audio publication observation is waiting for capacity".into(),
            }));
        }
        let section_loop = playback.section_loop();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if section_loop.is_none()
            && file_sources.is_none()
            && metadata.device_preview.is_none()
            && metadata.tuning_preview.is_none()
            && metadata.clip_preview.is_none()
        {
            playback.defer_hosted_paused_source_monitor_on_control();
        }
        let inserting_device = matches!(policy, ResidentPublicationPolicy::DeviceInsert { .. });
        let hosted_insert = if matches!(
            policy,
            ResidentPublicationPolicy::DeviceInsert { hosted: true, .. }
        ) {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let operation = self.plugins.device_insert_control(metadata.context);
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            let operation = None::<Arc<hex_session::service::PluginEffectControl>>;
            let Some(operation) = operation else {
                return Err(Box::new(ResidentPublicationRefusal {
                    kind: hex_session::service::ResidentPublicationFailure::Other,
                    playback,
                    error: "hosted insertion lost its prepared operation".into(),
                }));
            };
            Some(operation)
        } else {
            None
        };
        if let ResidentPublicationPolicy::InheritRuntimeAt(expected)
        | ResidentPublicationPolicy::DeviceInsert {
            predecessor: expected,
            ..
        } = policy
        {
            match self.current_runtime_loop(metadata.context) {
                Ok(Some(actual)) if actual == expected && section_loop == actual.section_loop => {}
                Ok(_) => {
                    return Err(Box::new(ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback,
                        error: "resident runtime changed during preparation".into(),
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
        } else if matches!(policy, ResidentPublicationPolicy::InheritRuntime) {
            match self.current_runtime_loop(metadata.context) {
                Ok(Some(actual)) if actual.section_loop.is_some() || section_loop.is_some() => {
                    return Err(Box::new(ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback,
                        error: "resident audition loop requires an applied witness".into(),
                    }));
                }
                Err(error) => {
                    return Err(Box::new(ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback,
                        error,
                    }));
                }
                _ => {}
            }
        }
        if replacing_document
            && !self.desired.as_ref().is_some_and(|source| {
                source.context().project_generation.checked_add(1)
                    == Some(metadata.context.project_generation)
                    && metadata.device_preview.is_none()
                    && metadata.tuning_preview.is_none()
                    && metadata.clip_preview.is_none()
                    && metadata.seek_request.is_none()
                    && !metadata.stopped_restore
                    && metadata.computer_keyboard_request.is_none()
                    && metadata.gain_recording_track.is_none()
            })
        {
            return Err(Box::new(ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback,
                error: "document replacement context is stale".into(),
            }));
        }
        let on_replacement_output = self
            .lifecycle
            .replacement_output
            .as_ref()
            .is_some_and(|replacement| replacement.context == metadata.context);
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
            const NATIVE_GRAPH_BUSY_TIMEOUT: std::time::Duration =
                std::time::Duration::from_secs(5);
            let busy_deadline = replacement_deadline
                .unwrap_or_else(|| std::time::Instant::now() + NATIVE_GRAPH_BUSY_TIMEOUT);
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
                        if let Some(operation) = hosted_insert.as_deref().or(device_insert_control)
                        {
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
                        if let Some(preparation) = self.verified.preparation.take() {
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
                        if !inserting_device
                            && error.kind
                                == hex_audio::prepared::PublishErrorKind::GraphPreparationBusy =>
                    {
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
        if (self.output.is_some() && !replacing_document) || on_replacement_output {
            return Err(Box::new(ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback,
                error: "active audio publication endpoint is closed".into(),
            }));
        }
        if matches!(
            policy,
            ResidentPublicationPolicy::InheritRuntimeAt(_)
                | ResidentPublicationPolicy::DeviceInsert { .. }
                | ResidentPublicationPolicy::FreshIfUnchanged(_)
                | ResidentPublicationPolicy::QuantizedSeekWhenReady { .. }
        ) {
            return Err(Box::new(ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback,
                error: "fresh runtime publication requires its original active output".into(),
            }));
        }
        // Only explicit unavailable/opening state or the typed document-replacement transaction
        // reaches here. The latter retains before its immediate canonical swap starts teardown.
        // The old pending owner
        // stays selected until the exact new owner has passed full control-union admission.
        let captured = match resources
            .map(|resources| resources.capture_on_control(metadata_limit))
            .transpose()
        {
            Ok(captured) => captured,
            Err(error) => {
                return Err(Box::new(ResidentPublicationRefusal {
                    kind: hex_session::service::ResidentPublicationFailure::Other,
                    playback,
                    error: format!("resource capture refused: {error:?}"),
                }));
            }
        };
        let candidate =
            DeviceResourceAdmission::unpublished_on_control(&playback, captured.as_ref());
        let current = self.resident_inventory();
        if let Err(error) = admit(&[candidate, current[0], current[1], current[2]]) {
            return Err(Box::new(ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback,
                error,
            }));
        }
        self.resident.observations[observation_slot] = Some(Arc::clone(&observation));
        self.resident.powered_off_sources[observation_slot] = None;
        self.resident.pending = Some(Pending {
            playback,
            file_sources: file_sources.cloned(),
            resources: captured,
            observation,
            metadata,
            policy: if replacing_document || (offline_edit && self.take_offline_section_edit()) {
                ResidentPublicationPolicy::InstallFreshRuntime
            } else {
                policy
            },
        });
        Ok(ResidentPublicationAcceptance::OfflineRetained)
    }
    pub(in super::super) fn retry_resident_pending(
        &mut self,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) {
        if self.output.is_none() {
            return;
        }
        if !self.document_rebind_ready_to_submit() {
            return;
        }
        if self
            .resident
            .pending
            .as_ref()
            .is_some_and(|pending| self.plugins.hold_reopen(pending.metadata.context))
        {
            return;
        }
        let Some(pending) = self.resident.pending.take() else {
            return;
        };
        if let Some(files) = pending.file_sources.as_ref() {
            let cancellation = self.request_cancellation.clone();
            match self.poll_resident_files(files, || {
                cancellation.as_ref().is_some_and(|c| c.is_shutting_down())
            }) {
                Ok(true) => {}
                Ok(false) => {
                    self.resident.pending = Some(pending);
                    return;
                }
                Err(error) => {
                    self.observe(
                        pending.metadata.context,
                        "resident-source-refused",
                        EditorPublicationState::Refused(error),
                    );
                    self.resident.pending = Some(pending);
                    self.fallback_document_rebind();
                    return;
                }
            }
        }
        let Pending {
            playback,
            file_sources,
            resources,
            observation,
            metadata,
            policy,
        } = pending;
        // Taking the pending Playback for enqueue does not free its captured configuration set.
        // Select that actual local owner through the final check as well as the prospective book.
        let sets = resources.as_ref().map(|resources| [resources]);
        let capture =
            DeviceResourceAdmission::new(sets.as_ref().map_or(&[], |sets| sets.as_slice()), &[]);
        let mut with_capture = |views: &[DeviceResourceAdmission<'_>]| {
            let [prospective, retired, pending] = views else {
                return Err("resident retry admission shape changed".into());
            };
            admit(&[capture, *prospective, *retired, *pending])
        };
        if let Err(refused) = self.publish_resident_graph(
            ResidentGraphPublication {
                playback,
                resources: resources.as_ref(),
                observation: Arc::clone(&observation),
                metadata,
                policy,
                metadata_limit: 0,
                file_sources: file_sources.as_ref(),
                tempo_edit: None,
                device_insert_control: None,
            },
            &mut with_capture,
        ) {
            self.resident.pending = Some(Pending {
                playback: refused.playback,
                file_sources,
                resources,
                observation,
                metadata,
                policy,
            });
            if self.lifecycle.document_rebind.is_some() {
                self.fallback_document_rebind();
                return;
            }
            // Keep the actual owner through both transient backpressure and hard scope/budget
            // refusal, but expose the reason. Waiting never masquerades as Submitted/Applied.
            self.lifecycle.output_identity = self
                .output
                .as_mut()
                .and_then(|output| output.publication.control())
                .and_then(|control| control.output_identity());
            self.observe(
                metadata.context,
                "resident-pending-refused",
                EditorPublicationState::Refused(refused.error),
            );
        }
    }
}
