//! Prepared Arrangement seek admission, worker polling, retirement, and invalidation.
use super::admission::*;
use super::*;

impl EditorView {
    pub(in crate::editor) fn admit_prepared_seek(
        &mut self,
        mut intent: super::SeekIntent,
        mut audio_revision: u64,
    ) {
        if let SeekKind::CommittedLocator { source, .. } = intent.kind {
            let fence = self
                .committed_locator_seek_source_is_current(source)
                .then(|| {
                    let state = self.committed_locator_seek_view(source)?;
                    let audio = self.audio.as_ref()?;
                    super::capture_arrangement_fence(
                        &audio.control,
                        &state.project,
                        source.audio_revision,
                    )
                })
                .flatten();
            // A Stop may have landed while the fence was captured. The
            // callback separately checks later commands and priority Stop.
            if let Some(fence) =
                fence.filter(|_| self.committed_locator_seek_source_is_current(source))
            {
                self.admit_worker_owned_seek(intent, fence);
            } else {
                self.error = Some("arrangement seek source is no longer available".into());
            }
            return;
        }
        if !self.seek_context_is_current(
            intent.project_generation,
            intent.project_revision,
            intent.recovery_generation,
            intent.kind,
        ) {
            self.error = Some("arrangement seek source is no longer available".into());
            return;
        }
        if let Some(previous) = intent.device_preview_identity {
            let Some(current) = self.active_seek_preview().filter(|current| {
                current.key == previous.key
                    && current.project_generation == intent.project_generation
                    && current.canonical_revision == intent.project_revision
            }) else {
                return;
            };
            intent.device_preview_identity = Some(current);
            if let Some(audible) = self.audio_pub.audible_playback.as_ref().filter(|audible| {
                audible.device_preview_identity == Some(current)
                    && audible.tuning_preview_identity.is_none()
                    && audible.clip_preview_identity.is_none()
            }) {
                intent.prepared_revision = audible.prepared_revision.clone();
                audio_revision = audible.audio_revision;
            }
            if self
                .capture_seek_admission_fence(&intent, audio_revision)
                .is_none()
            {
                // Keep only the user's latest intent, not a runtime owner. A
                // newer sequence can settle without requiring mouse release.
                latch_latest_intent(&mut self.audio_pub.latched_seek_intent, intent);
                self.status = "seek queued · waiting for the current device preview".into();
                return;
            }
        }
        let Some(fence) = self.capture_seek_admission_fence(&intent, audio_revision) else {
            self.error =
                Some("arrangement seek requires the current applied arrangement graph".into());
            return;
        };
        if intent.prepared_revision.is_none() {
            self.admit_worker_owned_seek(intent, fence);
            return;
        }
        let Some(spec) = intent.spec() else {
            self.error = Some("arrangement seek requires a prepared graph".into());
            return;
        };
        match self.service.request_arrangement_seek(spec) {
            Ok(request_id) => {
                self.audio_pub.prepared_seek =
                    Some(super::PendingSeek::from_intent(request_id, &intent, fence));
                self.status = intent.kind.preparation_status().into();
                self.error = None;
            }
            Err(ArrangementSeekSubmitError::RetirementPending) => {
                self.service.invalidate_arrangement_seek();
                self.audio_pub.prepared_seek = None;
                self.audio_pub.latched_seek_intent = Some(intent);
                self.status = "seek queued · reclaiming the previous candidate".into();
            }
            Err(error) => {
                self.error = Some(
                    format!(
                        "could not prepare arrangement seek · {}",
                        crate::editor::user_errors::seek_submit(&error)
                    )
                    .into(),
                );
            }
        }
    }

    fn admit_worker_owned_seek(&mut self, intent: SeekIntent, fence: FreshRuntimeFence) {
        let Some(request_id) = self.audio_pub.seek_request_serial.checked_add(1) else {
            self.error = Some("arrangement seek request identity exhausted".into());
            return;
        };
        let Some(output_identity) = self
            .audio
            .as_ref()
            .and_then(|audio| audio.control.output_identity())
        else {
            self.error = Some("arrangement seek output is unavailable".into());
            return;
        };
        let mut pending = PendingSeek::from_intent(request_id, &intent, fence);
        pending.native_output_identity = Some(output_identity);
        let request = hex_session::service::ResidentArrangementSeekIntent {
            note_chase: intent.note_chase,
            history: if matches!(intent.kind, SeekKind::History) {
                hex_session::service::ResidentSeekHistory::Preserve
            } else {
                hex_session::service::ResidentSeekHistory::Fresh
            },
            request_id,
            project_generation: intent.project_generation,
            project_revision: intent.project_revision,
            destination_frame: intent.destination_frame,
            start_playing: intent.start_playing,
            section: intent.kind.section(),
            locator_quantization: match intent.kind {
                SeekKind::Point(_, quantization) => Some(quantization),
                SeekKind::CommittedLocator { quantization, .. } => quantization,
                _ => None,
            },
            fence: hex_session::service::ResidentFreshRuntimeFence {
                output_identity,
                active_audio_revision: fence.expected_active_revision(),
                route_generation: fence.route_state_generation(),
                admitted_command_ticket: fence.admitted_command_ticket(),
                output_fault_epoch: fence.output_fault_epoch(),
                consumed_stop_generation: fence.consumed_stop_generation(),
            },
            device_preview: intent.device_preview_identity,
            tuning_preview: None,
            cancelled: Arc::clone(&pending.worker_cancel),
        };
        match self.service.submit_resident_arrangement_seek(request) {
            Ok(()) => {
                self.wake_poll();
                self.audio_pub.seek_request_serial = request_id;
                self.audio_pub.prepared_seek = Some(pending);
                self.status = intent.kind.preparation_status().into();
                self.error = None;
            }
            Err(hex_session::service::SubmitError::Full(_)) => {
                self.error = Some("arrangement seek request queue is full".into());
            }
            Err(hex_session::service::SubmitError::Closed(_)) => {
                self.error = Some("arrangement seek worker is unavailable".into());
            }
            Err(hex_session::service::SubmitError::Busy(_, reason)) => {
                self.error = Some(crate::editor::user_errors::busy(reason).into());
            }
        }
    }

    fn poll_worker_owned_seek(&mut self) -> bool {
        let Some(result) = self.service.try_resident_arrangement_seek_result() else {
            return false;
        };
        let Some(pending) = self.audio_pub.prepared_seek.as_mut().filter(|pending| {
            pending.prepared_revision.is_none()
                && pending.request_id == result.request_id
                && pending.project_generation == result.project_generation
                && pending.project_revision == result.project_revision
                && pending.note_chase == result.note_chase
        }) else {
            return true;
        };
        let worker_accepted = result.result.is_ok();
        let completion = result.result.and_then(|accepted| match accepted {
            hex_session::service::ResidentPublicationAcceptance::Submitted {
                output_identity,
                audio_revision,
            } if self
                .audio
                .as_ref()
                .and_then(|audio| audio.control.output_identity())
                == Some(output_identity)
                && pending.native_output_identity == Some(output_identity) =>
            {
                Ok(audio_revision)
            }
            _ => Err("arrangement seek output is no longer available".into()),
        });
        match completion {
            Ok(audio_revision) => {
                pending.stage = SeekStage::Published { audio_revision };
                match pending.kind {
                    SeekKind::Section(_) => self.status = "section launch queued".into(),
                    SeekKind::Point(LaunchPoint::Ruler, _) => {
                        self.status = "ruler launch queued".into()
                    }
                    SeekKind::Point(LaunchPoint::Locator, _)
                    | SeekKind::CommittedLocator {
                        quantization: Some(_),
                        ..
                    } => self.status = "locator launch queued".into(),
                    _ => {}
                }
                self.audio_pub
                    .recovery
                    .prepared_published(pending.request_id, audio_revision);
                if pending.cancelled {
                    let control = self.audio.as_ref().map(|audio| &audio.control);
                    pending.cancellation_retry = cancel_published_seek(control, pending)
                        == Some(FreshRuntimeCancellationResult::Busy);
                }
            }
            Err(error) => {
                let cancelled = pending.cancelled;
                let recovery = pending.recovery_generation;
                let request_id = pending.request_id;
                let superseded = !cancelled
                    && recovery.is_some()
                    && self.project_generation == pending.project_generation
                    && self
                        .state
                        .as_ref()
                        .is_some_and(|state| state.revision == pending.project_revision)
                    && self.audio.as_ref().is_some_and(|audio| {
                        audio.control.output_identity().is_some()
                            && audio.control.status().is_some_and(|status| {
                                !status.device_fault.load(Acquire)
                                    && !status.render_fault.load(Acquire)
                                    && !status.shutdown_complete.load(Acquire)
                                    && (worker_accepted
                                        || audio.control.output_identity()
                                            != pending.native_output_identity
                                        || status.applied_revision.load(Acquire)
                                            > pending.fence.expected_active_revision())
                            })
                    });
                self.audio_pub.prepared_seek = None;
                if let Some(generation) = recovery.filter(|generation| {
                    superseded && self.audio_pub.recovery.permits_seek(Some(*generation))
                }) {
                    if self
                        .audio_pub
                        .recovery
                        .retry_prepared_seek(generation, request_id)
                    {
                        self.status = "restarting audio · updating playback position".into();
                        self.error = None;
                    } else {
                        // A second advancing source still belongs to the healthy
                        // output. End this attempt with an explicit cursor retry.
                        self.clear_recovery();
                        self.audio_pub.pending_recovery_generation = None;
                        self.settings.playback.pending = None;
                        self.audio_pub.deferred_play = None;
                        self.status = "audio ready · playback position needs retry".into();
                        self.error = Some("audio changed again · recovery cancelled · set playback position and retry play".into());
                    }
                } else if !cancelled {
                    if recovery.is_some() && self.audio_pub.recovery.permits_seek(recovery) {
                        self.fail_audio_recovery(error);
                    } else {
                        self.error = Some(error.into());
                    }
                }
            }
        }
        true
    }

    pub(super) fn capture_seek_admission_fence(
        &self,
        intent: &super::SeekIntent,
        audio_revision: u64,
    ) -> Option<hex_audio::prepared::FreshRuntimeFence> {
        if !self.audio_pub.playback_candidates.is_empty() {
            return None;
        }
        self.capture_seek_source_fence(intent, audio_revision)
    }

    pub(super) fn capture_seek_source_fence(
        &self,
        intent: &SeekIntent,
        audio_revision: u64,
    ) -> Option<hex_audio::prepared::FreshRuntimeFence> {
        let state = self.state.as_ref()?;
        let audio = self.audio.as_ref()?;
        let audible = self.audio_pub.audible_playback.as_ref()?;
        let status = audio.control.status()?;
        let applied = status.applied_revision.load(Acquire);
        let replaces_refused_loop = intent.prepared_revision.is_none()
            && intent.device_preview_identity.is_none()
            && intent
                .kind
                .section()
                .is_some_and(|section| self.section_can_replace_refused_loop(section));
        if state.revision != intent.project_revision
            || self.project_generation != intent.project_generation
            || (!replaces_refused_loop
                && (self.audio_pub.applied_project_revision != Some(intent.project_revision)
                    || audible.state.revision != intent.project_revision))
            || audible.audio_revision != audio_revision
            || audible.audio_revision != applied
            || audible.project_generation != intent.project_generation
            || !seek_source_matches(audible, &intent.prepared_revision)
            || self.worker_requests_pending != 0
            || !self.pending_requests.is_empty()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || !self
                .audio_pub
                .recovery
                .permits_seek(intent.recovery_generation)
            || !self.device_panel.gesture_barriers.is_empty()
            || !self.seek_source_is_current(
                intent.project_generation,
                intent.project_revision,
                intent.device_preview_identity,
                intent.recovery_generation,
                intent.kind,
            )
            || audible.device_preview_identity != intent.device_preview_identity
            || audible.tuning_preview_identity.is_some()
            || !self.audio_pub.pending_audio_commands.is_empty()
            || self.audio_pub.pending_playback.is_some()
            || self.audio_pub.pending_resident_publication.is_some()
        {
            return None;
        }
        super::capture_arrangement_fence(&audio.control, &state.project, audio_revision)
    }

    pub(in crate::editor) fn tick_prepared_arrangement_seek(&mut self) -> bool {
        let mut changed = self.poll_worker_owned_seek();
        if let Some(pending) =
            self.audio_pub.prepared_seek.as_ref().filter(|pending| {
                !pending.cancelled && !self.pending_seek_source_is_current(pending)
            })
        {
            // Retain intent only for another sequence of this SAME held
            // gesture. Terminal, replacement, and other owners never restart it.
            let retry = pending.device_preview_identity.and_then(|previous| {
                self.active_seek_preview()
                    .filter(|current| {
                        current.key == previous.key
                            && current.project_generation == previous.project_generation
                            && current.canonical_revision == previous.canonical_revision
                    })
                    .map(|_| pending.intent())
            });
            let latest = self.audio_pub.latched_seek_intent.take();
            self.invalidate_prepared_seek();
            self.audio_pub.latched_seek_intent = latest.or(retry);
            changed = true;
        }
        if let Some(pending) = self
            .audio_pub
            .prepared_seek
            .as_mut()
            .filter(|pending| pending.cancellation_retry)
            && let Some(audio) = self.audio.as_ref()
        {
            let result = cancel_published_seek(Some(&audio.control), pending);
            pending.cancellation_retry = result == Some(FreshRuntimeCancellationResult::Busy);
            changed = !pending.cancellation_retry;
        }
        if let Some(result) = self.audio_pub.retired_seek_result.take() {
            changed |= self.retire_seek_result(result);
        }
        if self.audio_pub.retired_seek_result.is_some() {
            return changed;
        }
        if self.audio_pub.prepared_seek.is_none()
            && let Some(intent) = self.audio_pub.latched_seek_intent.take()
        {
            if let Some((_, audio_revision, _)) = if !matches!(intent.kind, SeekKind::Fresh) {
                self.current_prepared_seek_source()
            } else {
                self.current_preroll_source()
            } {
                self.admit_prepared_seek(intent, audio_revision);
                changed = true;
            } else {
                self.error = Some("queued arrangement seek source is no longer available".into());
                changed = true;
            }
        }
        let Some(pending) = self.audio_pub.prepared_seek.as_ref() else {
            return changed;
        };
        if pending.prepared_revision.is_none() {
            // Native completion is scalar-only. Its actual graph can only be consumed by the
            // canonical worker; never use the legacy headless graph-return path here.
            return changed;
        }
        if pending.cancelled || pending.stage != super::SeekStage::Preparing {
            return changed;
        }
        let Some(result) = self.service.try_arrangement_seek_result() else {
            return changed;
        };
        let matches = self
            .audio_pub
            .prepared_seek
            .as_ref()
            .is_some_and(|pending| pending.matches_result(&result));
        let is_current = self
            .audio_pub
            .prepared_seek
            .as_ref()
            .is_some_and(|pending| self.seek_candidate_is_current(pending, false));
        if !matches || !is_current {
            self.audio_pub.prepared_seek = None;
            self.service.invalidate_arrangement_seek();
            self.retire_seek_result(result);
            return true;
        }
        // The admitted runtime may derive from an uncommitted device preview.
        // Retain its exact view metadata as well as its prepared Arc/identity.
        let Some(state) = self
            .audio_pub
            .audible_playback
            .as_ref()
            .map(|audible| Arc::clone(&audible.state))
        else {
            self.audio_pub.prepared_seek = None;
            self.retire_seek_result(result);
            return true;
        };
        let ArrangementSeekResult {
            note_chase,
            request_id,
            mode,
            generation,
            revision,
            prepared_revision,
            destination_frame,
            work_budget_frames,
            start_playing,
            result,
        } = result;
        match result {
            Ok(playback) => {
                let Some(pending) = self.audio_pub.prepared_seek.as_mut() else {
                    self.retire_seek_result(ArrangementSeekResult {
                        note_chase,
                        request_id,
                        mode,
                        generation,
                        revision,
                        prepared_revision,
                        destination_frame,
                        work_budget_frames,
                        start_playing,
                        result: Ok(playback),
                    });
                    return true;
                };
                pending.stage = super::SeekStage::CandidateReady;
                self.audio_pub.pending_playback = Some(PendingPlayback {
                    project_revision: pending.project_revision,
                    project_generation: pending.project_generation,
                    state,
                    playback,
                    install_fresh_runtime: false,
                    fresh_runtime_fence: Some(pending.fence),
                    prepared_revision: Some(prepared_revision),
                    seek_request_id: Some(request_id),
                    device_preview_identity: pending.device_preview_identity,
                    tuning_preview_identity: None,
                });
                self.status = "arrangement seek ready · waiting for audio".into();
                changed = true;
            }
            Err(error) => {
                self.audio_pub.prepared_seek = None;
                self.error = Some(
                    format!(
                        "arrangement seek failed · {}",
                        crate::editor::user_errors::seek_preparation(&error)
                    )
                    .to_lowercase()
                    .into(),
                );
                changed = true;
            }
        }
        changed
    }

    fn seek_candidate_is_current(
        &self,
        pending: &super::PendingSeek,
        allow_candidate: bool,
    ) -> bool {
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(audio) = self.audio.as_ref() else {
            return false;
        };
        let Some(audible) = self.audio_pub.audible_playback.as_ref() else {
            return false;
        };
        let Some(status) = audio.control.status() else {
            return false;
        };
        let active_revision = status.applied_revision.load(Acquire);
        let mut entries = [hex_audio::prepared::SessionRouteEntry::default();
            hex_audio::prepared::SESSION_ROUTE_CAPACITY];
        let Some(routes) = status.session_routes(&mut entries) else {
            return false;
        };
        audio_ready_for_seek(&audio.control)
            && state.revision == pending.project_revision
            && self.project_generation == pending.project_generation
            && self.audio_pub.applied_project_revision == Some(pending.project_revision)
            && active_revision == pending.fence.expected_active_revision()
            && audible.audio_revision == active_revision
            && audible.project_generation == pending.project_generation
            && audible.state.revision == pending.project_revision
            && seek_source_matches(audible, &pending.prepared_revision)
            && routes.audio_revision == pending.fence.expected_active_revision()
            && routes.route_state_generation == pending.fence.route_state_generation()
            && routes.count <= entries.len()
            && routes.count == state.project.tracks().len()
            && routes.capability == hex_engine::SessionCapabilityStatus::Available
            && super::routes_are_current(&entries[..routes.count], &state.project)
            && self.worker_requests_pending == 0
            && self.pending_requests.is_empty()
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open
            && self
                .audio_pub
                .recovery
                .permits_seek(pending.recovery_generation)
            && self.device_panel.gesture_barriers.is_empty()
            && self.seek_source_is_current(
                pending.project_generation,
                pending.project_revision,
                pending.device_preview_identity,
                pending.recovery_generation,
                pending.kind,
            )
            && audible.device_preview_identity == pending.device_preview_identity
            && audible.tuning_preview_identity.is_none()
            && audible.clip_preview_identity.is_none()
            && (allow_candidate
                || (self.audio_pub.pending_playback.is_none()
                    && self.audio_pub.pending_resident_publication.is_none()
                    && self.audio_pub.playback_candidates.is_empty()))
    }

    pub(in crate::editor) fn retire_seek_before_playback_replacement(
        &mut self,
        incoming_preview: Option<DevicePreviewIdentity>,
    ) {
        let Some(pending) = self.audio_pub.prepared_seek.as_ref().filter(|pending| {
            pending.stage == SeekStage::CandidateReady
                && self
                    .audio_pub
                    .pending_playback
                    .as_ref()
                    .is_some_and(|playback| playback.seek_request_id == Some(pending.request_id))
        }) else {
            return;
        };
        // Busy forwarding still leaves the exact runtime in PendingPlayback.
        // Retire it BEFORE receive replaces that slot, not on the later tick.
        // Only the same live held owner can carry the user's intent forward.
        let retry = pending
            .device_preview_identity
            .zip(incoming_preview)
            .and_then(|(previous, incoming)| {
                (incoming.key == previous.key
                    && incoming.project_generation == previous.project_generation
                    && incoming.canonical_revision == previous.canonical_revision
                    && incoming.sequence >= previous.sequence
                    && self.active_seek_preview().is_some_and(|active| {
                        active.key == incoming.key
                            && active.project_generation == incoming.project_generation
                            && active.canonical_revision == incoming.canonical_revision
                            && active.sequence >= incoming.sequence
                    }))
                .then(|| pending.intent())
            });
        let latest = self.audio_pub.latched_seek_intent.take();
        self.invalidate_prepared_seek();
        if retry.is_some() {
            self.audio_pub.latched_seek_intent = latest.or(retry);
        }
    }

    fn retire_seek_result(&mut self, result: ArrangementSeekResult) -> bool {
        // One seek is admitted at a time. Both request admission and result
        // consumption stop while the UI retirement fallback owns a result;
        // CandidateReady can therefore never coexist with that fallback.
        #[cfg(test)]
        assert!(
            self.audio_pub.retired_seek_result.is_none(),
            "occupied seek retirement owner"
        );
        #[cfg(test)]
        let identity = (
            result.request_id,
            Arc::as_ptr(&result.prepared_revision) as usize,
        );
        let handback = self.service.retire_arrangement_seek_result(result);
        #[cfg(test)]
        LAST_SEEK_RETIREMENT.set(Some((identity.0, identity.1, handback.is_ok())));
        if let Err(result) = handback {
            self.audio_pub.retired_seek_result = Some(*result);
            false
        } else {
            true
        }
    }

    pub(in crate::editor) fn invalidate_prepared_seek(&mut self) {
        self.interaction.section_launch_after_loop = None;
        self.audio_pub.latched_seek_intent = None;
        let Some(mut pending) = self.audio_pub.prepared_seek.take() else {
            self.service.invalidate_arrangement_seek();
            return;
        };
        pending
            .worker_cancel
            .store(true, std::sync::atomic::Ordering::Release);
        match pending.stage {
            super::SeekStage::Preparing => {
                if pending.prepared_revision.is_none() {
                    // The final enqueue can race cancellation. Retain scalar correlation until
                    // completion supplies the revision needed by conditional cancellation.
                    pending.cancelled = true;
                    self.audio_pub.prepared_seek = Some(pending);
                } else {
                    self.service.invalidate_arrangement_seek();
                }
            }
            super::SeekStage::CandidateReady => {
                let Some(prepared_revision) = pending.prepared_revision.clone() else {
                    self.error =
                        Some("worker-owned seek returned an unexpected local candidate".into());
                    self.audio_pub.prepared_seek = Some(pending);
                    return;
                };
                if self
                    .audio_pub
                    .pending_playback
                    .as_ref()
                    .is_some_and(|playback| playback.seek_request_id == Some(pending.request_id))
                    && let Some(playback) = self.audio_pub.pending_playback.take()
                {
                    self.retire_seek_result(ArrangementSeekResult {
                        note_chase: pending.note_chase,
                        request_id: pending.request_id,
                        mode: pending.kind.mode(),
                        generation: pending.project_generation,
                        revision: pending.project_revision,
                        prepared_revision,
                        destination_frame: pending.destination_frame,
                        work_budget_frames: pending.work_budget_frames,
                        start_playing: pending.start_playing,
                        result: Ok(playback.playback),
                    });
                } else if self
                    .audio_pub
                    .pending_resident_publication
                    .as_ref()
                    .is_some_and(|publication| {
                        publication.seek_request_id == Some(pending.request_id)
                    })
                {
                    // The existing publication worker owns the runtime now.
                    // Keep its token until the response supplies the revision
                    // needed by the existing conditional cancellation API.
                    pending.cancelled = true;
                    self.audio_pub.prepared_seek = Some(pending);
                }
            }
            super::SeekStage::Published { .. } => {
                let control = self.audio.as_ref().map(|audio| &audio.control);
                pending.cancellation_retry = super::cancel_published_seek(control, &mut pending)
                    == Some(FreshRuntimeCancellationResult::Busy);
                self.audio_pub.prepared_seek = Some(pending);
            }
        }
    }
}
