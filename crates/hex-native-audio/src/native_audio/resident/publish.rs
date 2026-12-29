use super::*;

mod active_output;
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
    fn observation_delivery_pending(&self) -> bool {
        self.events.pending_observation.is_some()
            || self.events.pending_status_observation.is_some()
    }

    pub(in super::super) fn fresh_observation_available(&mut self) -> bool {
        self.flush_events();
        self.reap_resident_control_owners();
        !self.observation_delivery_pending()
            && self.resident.observations.iter().any(Option::is_none)
    }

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
        if !replacing_document && self.observation_delivery_pending() {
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
        if self
            .output
            .as_ref()
            .is_some_and(|_| !replacing_document || on_replacement_output)
            && self
                .output
                .as_mut()
                .and_then(|output| output.publication.control())
                .is_some()
        {
            return self.publish_resident_to_active_output(
                active_output::ActiveOutputPublication {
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
                    edit_admitted: &edit_admitted,
                    edit_cancellation: edit_cancellation.as_ref(),
                    cancellation_error,
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    continuation_fence,
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    isolated_replay,
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    parameter_source,
                },
                admit,
            );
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
