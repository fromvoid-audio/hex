//! Verified-streaming candidate preparation advancement, file-domain activation, and refusal handling.
use super::*;

impl NativeAudioSink {
    pub(super) fn advance_preparation(
        &mut self,
        control: &mut hex_audio::prepared::PublicationControl,
        policy: AudioPolicy,
        edit: Option<&verified_graph_edit::Edit>,
    ) {
        let Some(mut pending) = self.verified.preparation.take() else {
            return;
        };
        let context = pending.snapshot.context();
        if !pending.bound {
            if pending.domain.is_none() {
                let destination = self.verified.domains.iter().position(Option::is_none);
                let Some(index) = destination else {
                    // Prefer a cached domain with no submitted/preparing user.
                    // Root remains authoritative: retiring never drops a live use.
                    if let Some(domain) = self.verified.domains.iter_mut().flatten().find(|d| {
                        !d.retiring
                            && !self
                                .verified
                                .submitted
                                .iter()
                                .flatten()
                                .any(|s| s.domain == Some(d.token))
                    }) {
                        domain.request_retirement(control);
                    }
                    self.verified.preparation = Some(pending);
                    self.observe(context, "busy", EditorPublicationState::Busy);
                    return;
                };
                let projection = DomainSources::capture(
                    pending.snapshot.canonical(),
                    pending.catalog,
                )
                .and_then(|sources| {
                    sources
                        .prepare_for_snapshot(
                            pending.snapshot.canonical(),
                            policy.stream,
                            policy.granular,
                            || match edit {
                                Some(edit) => {
                                    edit.cancellation.as_ref().is_some_and(|c| c.is_cancelled())
                                }
                                // The desired snapshot already committed. Document
                                // intent supersedes request-owned work; replacement of
                                // this source is driven by the next committed snapshot.
                                None => self
                                    .request_cancellation
                                    .as_ref()
                                    .is_some_and(|c| c.is_shutting_down()),
                            },
                        )
                        .map(|(definitions, granular)| (sources, definitions, granular))
                });
                let (sources, definitions, granular) = match projection {
                    Ok(pair) => pair,
                    Err(error) => {
                        self.fail_preparation(control, pending, error);
                        return;
                    }
                };
                let started = match granular {
                    Some(bank) => control.begin_audio_candidate_granular_domain_preparation(
                        policy.stream,
                        definitions,
                        bank,
                        hex_stream::StreamReadinessReservation {
                            // The existing pool retains one ordinary free page and
                            // the granular worker may hold one original-pool loan.
                            extents_per_role: policy
                                .readiness
                                .extents_per_role
                                .min(policy.stream.page_buffers.saturating_sub(2)),
                        },
                    ),
                    None => self.begin_verified_file_domain(control, policy, definitions),
                };
                match started {
                    Ok(token) => {
                        pending.domain = Some(token);
                        self.verified.domains[index] = Some(Domain {
                            token,
                            sources,
                            ready: false,
                            retiring: false,
                        });
                    }
                    Err(hex_audio::AudioCandidateDomainStartError::Busy(_)) => {
                        self.verified.preparation = Some(pending);
                        self.observe(context, "busy", EditorPublicationState::Busy);
                        return;
                    }
                    Err(error) => {
                        self.fail_preparation(
                            control,
                            pending,
                            format!("source preparation refused: {error:?}"),
                        );
                        return;
                    }
                }
            }
            let Some(token) = pending.domain else {
                self.fail_preparation(control, pending, "source association missing".into());
                return;
            };
            match control.poll_audio_candidate_domain_preparation(token) {
                Ok(hex_audio::AudioCandidateDomainPreparationProgress::Ready) => {
                    if let Some(record) = self
                        .verified
                        .domains
                        .iter_mut()
                        .flatten()
                        .find(|d| d.token == token)
                    {
                        record.ready = true;
                    }
                    match control
                        .bind_audio_candidate_preparation_domains(pending.token, Vec::from([token]))
                    {
                        Ok(()) => pending.bound = true,
                        Err(refused) => {
                            drop(refused.domains);
                            self.verified.preparation = Some(pending);
                            self.observe(context, "busy", EditorPublicationState::Busy);
                            return;
                        }
                    }
                }
                Ok(hex_audio::AudioCandidateDomainPreparationProgress::Verifying)
                | Err("candidate publication queue is full") => {
                    self.verified.preparation = Some(pending);
                    self.observe(context, "preparing", EditorPublicationState::Preparing);
                    return;
                }
                Ok(other) => {
                    self.fail_preparation(
                        control,
                        pending,
                        format!("source preparation unavailable: {other:?}"),
                    );
                    return;
                }
                Err(error) => {
                    self.fail_preparation(control, pending, error.into());
                    return;
                }
            }
        }
        if !pending.built {
            let record = pending.domain.and_then(|token| {
                self.verified
                    .domains
                    .iter()
                    .flatten()
                    .find(|d| d.token == token)
            });
            let prepare =
                |cell: &mut hex_engine::AudioCandidatePreparation,
                 effects: Option<&hex_engine::AudioCandidateEffects<'_, '_>>| {
                    for (asset, source) in pending.snapshot.canonical().required_sources() {
                        match source {
                            AudioSourceBinding::Resident(audio) => {
                                cell.copy_resident_source_on_control(asset, audio)?
                            }
                            AudioSourceBinding::VerifiedFile(_) => {
                                let metadata = record
                                    .and_then(|d| {
                                        d.sources.metadata_for(hex_engine::StreamSourceKey::new(
                                            pending.catalog,
                                            asset,
                                        ))
                                    })
                                    .ok_or(hex_engine::AudioStorageError::SourceMismatch)?;
                                cell.add_streamed_source_on_control(metadata.clone())?;
                            }
                        }
                    }
                    if let Some(domain) = record {
                        domain
                            .sources
                            .add_required_derived(pending.snapshot.canonical(), cell)?;
                    } else if pending
                        .snapshot
                        .canonical()
                        .required_plain_pitch_sources()
                        .next()
                        .is_some()
                        || pending
                            .snapshot
                            .canonical()
                            .required_repitch_sources()
                            .next()
                            .is_some()
                        || pending
                            .snapshot
                            .canonical()
                            .required_granular_roots(pending.catalog)
                            .next()
                            .is_some()
                    {
                        return Err(hex_engine::AudioStorageError::SourceMismatch);
                    }
                    if let Some(effects) = effects {
                        pending
                            .snapshot
                            .prepare_with_effects(pending.catalog, cell, effects)?;
                    } else {
                        pending.snapshot.prepare_candidate_on_control(
                            pending.catalog,
                            cell,
                            pending.builtin_effects,
                        )?;
                    }
                    if cell.resident_pcm_capacity_frames()? > pending.resident_copy_frames {
                        return Err(hex_engine::AudioStorageError::ReservationExceeded);
                    }
                    Ok(())
                };
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let prepared = if pending.hosted_effects.is_empty() {
                control
                    .prepare_audio_candidate_on_control(pending.token, |cell| prepare(cell, None))
            } else {
                control.prepare_audio_candidate_with_native_sources_on_control(
                    pending.token,
                    &pending.hosted_effects,
                    |cell, effects| prepare(cell, Some(effects)),
                )
            };
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            let prepared = control
                .prepare_audio_candidate_on_control(pending.token, |cell| prepare(cell, None));
            match prepared {
                Ok(hex_audio::AudioCandidatePreparationProgress::Ready) => pending.built = true,
                Err(
                    hex_audio::prepared::NativeControlError::CandidatePreparationBusy
                    | hex_audio::prepared::NativeControlError::SelectionBusy,
                ) => {
                    self.verified.preparation = Some(pending);
                    self.observe(context, "busy", EditorPublicationState::Busy);
                    return;
                }
                other => {
                    self.fail_preparation(
                        control,
                        pending,
                        format!("audio preparation refused: {other:?}"),
                    );
                    return;
                }
            }
        }
        let Some(index) = self.verified.submitted.iter().position(Option::is_none) else {
            self.verified.preparation = Some(pending);
            self.observe(context, "busy", EditorPublicationState::Busy);
            return;
        };
        let Some(output_identity) = control.output_identity() else {
            self.fail_preparation(
                control,
                pending,
                "verified audio output is unavailable".into(),
            );
            return;
        };
        let submitted = match edit.as_ref() {
            Some(edit) => edit
                .stage(control, pending.token, context)
                .map(|(ticket, receipt)| (ticket, Some(receipt))),
            None => control
                .stage_audio_candidate_preparation(pending.token, context.project_generation)
                .map(|ticket| (ticket, None)),
        };
        match submitted {
            Ok((ticket, receipt)) => {
                let revision = control.submitted_revision();
                self.verified.submitted[index] = Some(Submitted {
                    resident_copy_frames: pending.resident_copy_frames,
                    source: hex_audio::prepared::AppliedAudioSource {
                        context,
                        audio_revision: revision,
                        output_identity,
                    },
                    canonical: Arc::downgrade(pending.snapshot.canonical_arc()),
                    key: pending.snapshot.key(),
                    ticket,
                    domain: pending.domain,
                });
                if let Some((edit, receipt)) = edit.as_ref().zip(receipt) {
                    if edit.attempt.needs_tempo_cut() {
                        edit.attempt
                            .submitted(Box::new(resident::InsertReceipt::new(
                                hex_session::service::ResidentGraphSubmission {
                                    context,
                                    audio_revision: revision,
                                    output_identity: edit.predecessor.output_identity,
                                },
                                receipt,
                            )));
                    }
                    return;
                }
                self.last_context = Some(context);
                self.verified.last = Some(pending.snapshot.key());
                let state = match &pending.snapshot {
                    VerifiedSource::ArrangementGain(_) => {
                        EditorPublicationState::VerifiedArrangementGainSubmitted {
                            audio_revision: revision,
                        }
                    }
                    VerifiedSource::ArrangementPlayStart(_) => {
                        EditorPublicationState::VerifiedArrangementPlayStartSubmitted {
                            audio_revision: revision,
                        }
                    }
                    VerifiedSource::ClipMove(source) => {
                        EditorPublicationState::VerifiedClipMoveSubmitted {
                            audio_revision: revision,
                            identity: source.identity(),
                        }
                    }
                    snapshot => match snapshot.preview_identity() {
                        Some(identity) => EditorPublicationState::VerifiedPreviewSubmitted {
                            audio_revision: revision,
                            identity,
                        },
                        None => EditorPublicationState::Submitted {
                            audio_revision: revision,
                        },
                    },
                };
                self.observe(context, "submitted", state);
            }
            // Transient admission states keep the built candidate for a later poll.
            // Streamed or native source construction may still be in flight or
            // retiring when the newer canonical state is ready to publish.
            Err(hex_audio::prepared::NativeControlError::CandidatePreparationBusy) => {
                self.verified.preparation = Some(pending);
                self.observe(context, "busy", EditorPublicationState::Busy);
            }
            Err(ref error) if error.is_publication_retryable() => {
                self.verified.preparation = Some(pending);
                self.observe(context, "busy", EditorPublicationState::Busy);
            }
            Err(error) => self.fail_preparation(control, pending, error.to_string()),
        }
    }

    fn begin_verified_file_domain(
        &mut self,
        control: &mut hex_audio::prepared::PublicationControl,
        policy: AudioPolicy,
        definitions: Vec<hex_stream::SourceDefinition>,
    ) -> Result<AudioCandidateDomainToken, hex_audio::AudioCandidateDomainStartError> {
        #[cfg(all(test, feature = "allocation-probe"))]
        if let Some(definition) = definitions.first()
            && let Some(hold) = self.hooks.verified_page_hold.take()
        {
            let (gate, entered, release) =
                hex_stream::test_support::PageGate::new(hex_stream::PageKey {
                    source: definition.key,
                    page_index: hold.index,
                });
            if hold.armed.try_send((entered, release)).is_ok() {
                return control.begin_audio_candidate_domain_preparation_with_gate(
                    policy.stream,
                    definitions,
                    policy.readiness,
                    gate,
                );
            }
        }
        control.begin_audio_candidate_domain_preparation(
            policy.stream,
            definitions,
            policy.readiness,
        )
    }

    fn fail_preparation(
        &mut self,
        control: &mut hex_audio::prepared::PublicationControl,
        mut pending: Preparation,
        error: String,
    ) {
        control.cancel_audio_candidate_preparation(pending.token);
        pending.cancelling = true;
        if let Some(token) = pending.domain
            && let Some(domain) = self
                .verified
                .domains
                .iter_mut()
                .flatten()
                .find(|d| d.token == token && !d.ready)
        {
            domain.request_retirement(control);
        }
        self.refuse_verified_source(&pending.snapshot, error);
        self.verified.preparation = Some(pending);
    }

    pub(super) fn refuse_verified_source(&mut self, source: &VerifiedSource, error: String) {
        if let Some(edit) = self.verified.edit.as_ref()
            && Arc::ptr_eq(edit.attempt.source(), source.canonical_arc())
        {
            edit.attempt.refused(error);
            return;
        }
        let context = source.context();
        self.plugins.finish_reopen(context, false);
        self.verified.blocked = Some(source.key());
        let state = match source {
            VerifiedSource::ArrangementGain(_) => {
                self.verified.preview = None;
                EditorPublicationState::VerifiedArrangementGainRefused(error)
            }
            VerifiedSource::ArrangementPlayStart(_) => {
                self.verified.preview = None;
                EditorPublicationState::VerifiedArrangementPlayStartRefused(error)
            }
            VerifiedSource::ClipMove(_) => {
                self.verified.clip_control.clear_preview();
                EditorPublicationState::VerifiedClipMoveRefused(error)
            }
            _ => {
                self.blocked = Some(context);
                EditorPublicationState::Refused(error)
            }
        };
        self.observe(context, "refused", state);
    }

    pub(super) fn settle_verified_reopen(
        &mut self,
        control: &hex_audio::prepared::PublicationControl,
    ) {
        let Some(context) = self.plugins.reopen_ready() else {
            return;
        };
        let Some(snapshot) = self
            .desired
            .as_ref()
            .filter(|source| source.context() == context)
        else {
            return;
        };
        let key = VerifiedKey::canonical(context);
        let Some(submission) = self.verified.submitted.iter().flatten().find(|submission| {
            submission.key == key
                && control.output_identity() == Some(submission.source.output_identity)
                && std::ptr::eq(submission.canonical.as_ptr(), Arc::as_ptr(snapshot))
        }) else {
            return;
        };
        if control.status.applied_audio_source() == Some(submission.source) {
            self.plugins.finish_reopen(context, true);
        } else if let Some((revision, reason)) = control.status.rejected_revision()
            && revision == submission.source.audio_revision
        {
            let source = VerifiedSource::Canonical(Arc::clone(snapshot));
            self.refuse_verified_source(&source, reason.message().into());
        }
    }
}
