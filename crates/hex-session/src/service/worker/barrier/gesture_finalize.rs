//! Request preflight checks and parameter/tuning gesture-barrier finalization on [`WorkerLoop`].
use super::super::*;

impl WorkerLoop {
    pub(in super::super) fn preflight_and_finalize_gesture_barrier(
        &mut self,
        request: &Request,
        resolution_failure: Option<String>,
        exec: &mut RequestExecution,
    ) -> Option<String> {
        let Self { events, core, .. } = self;
        let WorkerLoopCore {
            doc:
                CoreDocumentState {
                    session,
                    revision,
                    unsaved,
                    document,
                    project_generation,
                    state,
                    ..
                },
            media:
                CoreMediaState {
                    midi_preview,
                    resident_seek,
                    keyboard_activation,
                    keyboard_tuning_hint,
                    audition_activation,
                    compiled,
                    current_sources,
                    resident_snapshot,
                    resident_preview,
                    ..
                },
            devices:
                CoreDeviceState {
                    device_gesture,
                    tuning_gesture,
                    pending_sampler_parameter,
                    pending_device_insert,
                    ..
                },
            lanes:
                CoreLaneState {
                    export_lane,
                    plugin_recording,
                    ..
                },
        } = core;
        let project_generation = *project_generation;
        let mut revision = *revision;
        let mut unsaved = *unsaved;
        let save_correlation = exec.meta.save_correlation;
        let recording_barrier_completion = exec.meta.recording_barrier_completion;
        let publication_wait_failure = exec.meta.publication_wait_failure;
        let retiring_editor_replacement_failure = exec.meta.retiring_editor_replacement_failure;
        let mut gesture_ack = exec.outcome.playback.gesture_ack.take();
        let mut tuning_gesture_ack = exec.outcome.playback.tuning_gesture_ack.take();
        let mut gesture_protocol_ack = exec.outcome.playback.gesture_protocol_ack;
        let mut restore_prepared = exec.outcome.playback.restore_prepared.take();
        let mut tuning_input_publication = exec.outcome.playback.tuning_input_publication.take();
        let barrier = request.finalizes_parameter_gesture();
        // Reject stale comparison ownership before a barrier could commit an
        // unrelated live draft. Valid requests still use the existing barrier.
        let mut barrier_failure = resolution_failure.or_else(|| match &request {
            Request::ReplaceClipSampleFile {
                project_generation: captured,
                revision: captured_revision,
                ..
            }
            | Request::InsertProjectSample {
                project_generation: captured,
                revision: captured_revision,
                ..
            } => {
                if *captured != project_generation || *captured_revision != revision {
                    Some("sample edit canceled · project changed".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Some("finish or cancel the active gesture before editing samples".into())
                } else {
                    None
                }
            }
            Request::BounceArrangement {
                project_generation: captured,
                revision: captured_revision,
                control,
                ..
            }
            | Request::SaveLibraryItem {
                project_generation: captured,
                revision: captured_revision,
                control,
                ..
            }
            | Request::CollectBouncedSamples {
                project_generation: captured,
                revision: captured_revision,
                control,
                ..
            }
            | Request::PasteBounce {
                project_generation: captured,
                revision: captured_revision,
                control,
                ..
            } => {
                if *captured != project_generation
                    || *captured_revision != revision
                    || control.is_cancelled()
                {
                    Some("bounce cancelled · target changed".into())
                } else if compiled
                    .as_ref()
                    .is_some_and(|(_, p)| p.gain_recording_track().is_some())
                {
                    Some("finish gain recording before bouncing".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Some("finish or cancel the active gesture before bouncing".into())
                } else {
                    None
                }
            }
            Request::EditArrangementSection {
                project_generation: captured,
                revision: captured_revision,
                command,
            } => {
                if *captured != project_generation || *captured_revision != revision {
                    Some("arrangement section target changed".into())
                } else if !arrangement_sections::is_command(command) {
                    Some("section request requires a structural marker command".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Some("finish or cancel the active gesture before editing sections".into())
                } else {
                    None
                }
            }
            Request::SamplerEdit(SamplerEdit::Midi(edit)) => {
                if pending_sampler_parameter.is_some() {
                    Some("sampler edit is already preparing".into())
                } else if device_gesture.snapshot().is_some() || tuning_gesture.snapshot().is_some()
                {
                    Some("finish or cancel the active gesture before sampler midi editing".into())
                } else if edit.request_id == 0
                    || edit.project_generation != project_generation
                    || edit.revision != revision
                    || edit.cancel.load(Ordering::Acquire)
                {
                    Some("sampler midi target changed or edit was cancelled".into())
                } else {
                    None
                }
            }
            Request::SamplerEdit(SamplerEdit::History(edit)) => {
                if pending_sampler_parameter.is_some() {
                    Some("sampler edit is already preparing".into())
                } else if device_gesture.snapshot().is_some() || tuning_gesture.snapshot().is_some()
                {
                    Some("finish or cancel the active gesture before sampler history".into())
                } else {
                    let mut edit = SamplerEdit::History(edit.clone());
                    if events.resident_publication_enabled()
                        && (session.uses_ordinary_worker_publication()
                            || resident_snapshot.is_some())
                    {
                        edit.validate_resident(session, project_generation, revision)
                            .err()
                    } else {
                        edit.validate(session, project_generation, revision).err()
                    }
                }
            }
            Request::CompareDevice {
                owner, expected, ..
            } => device_comparison::preflight(
                session,
                project_generation,
                revision,
                *owner,
                *expected,
            )
            .err(),
            Request::SaveTrackDefault {
                project_generation: g,
                revision: r,
                track,
                ..
            } if *g != project_generation
                || *r != revision
                || track.is_some_and(|id| session.project().track(id).is_none()) =>
            {
                Some("track changed · save the default again".into())
            }
            Request::SaveChainPreset {
                project_generation: g,
                revision: r,
                track,
                ..
            }
            | Request::AppendChainPreset {
                project_generation: g,
                revision: r,
                track,
                ..
            } if *g != project_generation
                || *r != revision
                || session.project().track(*track).is_none() =>
            {
                Some("chain preset target changed".into())
            }
            Request::SaveDevicePreset { owner, .. }
            | Request::LoadPackagePreset { owner, .. }
            | Request::LoadDevicePreset { owner, .. }
            | Request::SaveDeviceDefault { owner, .. }
            | Request::SaveDeviceUnitPreset { owner, .. }
            | Request::SaveDeviceUnitDefault { owner, .. } => {
                preset::validate_owner(session, project_generation, revision, *owner).err()
            }
            Request::LoadFirstSampler {
                project_generation: target_generation,
                revision: target_revision,
                ..
            } if *target_generation != project_generation || *target_revision != revision => {
                Some("sampler load target changed".into())
            }
            Request::ConvertClip {
                project_generation: expected_generation,
                revision: expected_revision,
                ..
            } if *expected_generation != project_generation || *expected_revision != revision => {
                Some("clip conversion canceled · project changed".into())
            }
            Request::RemoveClipSilence {
                project_generation: expected_generation,
                revision: expected_revision,
                ..
            } if *expected_generation != project_generation || *expected_revision != revision => {
                Some("remove silence cancelled · project changed".into())
            }
            Request::ChangeProjectSampleRate {
                project_generation: captured,
                revision: captured_revision,
                ..
            } if *captured != project_generation || *captured_revision != revision => {
                Some("project changed · sample rate request cancelled".into())
            }
            Request::CommitMidiTake {
                project_generation: expected_generation,
                revision: expected_revision,
                ..
            } if *expected_generation != project_generation || *expected_revision != revision => {
                Some("midi take refused · project changed; take retained".into())
            }
            Request::TuningLibrary {
                project_generation: expected_generation,
                revision: expected_revision,
                operation,
                ..
            } if *expected_generation != project_generation || *expected_revision != revision => {
                match operation {
                    crate::tuning_gesture::TuningLibraryOperation::Save { .. }
                    | crate::tuning_gesture::TuningLibraryOperation::Export { .. } => {
                        Some("tuning save or export belongs to a changed project revision".into())
                    }
                    crate::tuning_gesture::TuningLibraryOperation::Load { .. } => {
                        Some("tuning load belongs to a changed project revision".into())
                    }
                    crate::tuning_gesture::TuningLibraryOperation::Import { .. } => {
                        Some("tuning import belongs to a changed project revision".into())
                    }
                    crate::tuning_gesture::TuningLibraryOperation::List
                    | crate::tuning_gesture::TuningLibraryOperation::Rename { .. }
                    | crate::tuning_gesture::TuningLibraryOperation::Duplicate { .. } => None,
                }
            }
            _ => None,
        });
        if barrier_failure.is_none() {
            barrier_failure = publication_wait_failure
                .or_else(|| recording_barrier::failure(recording_barrier_completion))
                .or(retiring_editor_replacement_failure)
                .map(str::to_owned);
        }
        if !recording_barrier::save_matches(
            save_correlation,
            recording_barrier_completion,
            hex_engine::AudioSourceContext {
                project_generation,
                editor_revision: revision,
            },
        ) {
            barrier_failure = Some("save target changed · save cancelled".to_owned());
        }
        if barrier && barrier_failure.is_none() && plugin_recording.owns(device_gesture.snapshot())
        {
            // A recorded terminal has its own asynchronous durable transaction.
            // Do not send it through ordinary opaque/manual gesture finalization.
            barrier_failure = Some("finish or cancel the vst3 recording before this action".into());
        }
        if barrier
            && barrier_failure.is_none()
            && pending_device_insert.is_some()
            && (device_gesture.snapshot().is_some() || tuning_gesture.snapshot().is_some())
        {
            // Requests served while a staged graph edit is pending must never
            // run mutating gesture barriers underneath the staged edit.
            barrier_failure = Some("finish the pending device edit before saving".into());
        }
        if barrier && barrier_failure.is_none() {
            let ordinary_resident = events.resident_publication_enabled()
                && (session.uses_ordinary_worker_publication() || resident_snapshot.is_some());
            let device_finished = if ordinary_resident {
                let admission = export_lane.admission_with_resident_owners(
                    compiled.as_ref().map(|(_, prepared)| {
                        hex_engine::native_device_resources::ControlSamplerSelection {
                            sources: current_sources.as_ref(),
                            prepared: Some(prepared),
                        }
                    }),
                    resident_seek.as_ref(),
                    None,
                );
                device_gesture.finish_prepared(
                    session,
                    compiled.as_ref().map(|(_, artifact)| artifact),
                    project_generation,
                    |session, operation| {
                        let sink = events
                            .resident_audio()
                            .ok_or(SessionError::Invalid("native preview output unavailable"))?;
                        resident_preview::device_operation(
                            session,
                            operation,
                            hex_engine::AudioSourceContext {
                                project_generation,
                                editor_revision: revision,
                            },
                            resident_preview::PreviewTarget {
                                current: resident_snapshot,
                                preview: resident_preview,
                                sink,
                                admission,
                            },
                        )
                    },
                )
            } else if session.audio_mode() == DocumentAudioMode::VerifiedStreaming
                && audio_sink::requires_plugin_profile(session.project())
                && events.resident_audio().is_some()
            {
                let previous = compiled.as_ref().map(|(_, artifact)| artifact);
                device_gesture.finish_verified(
                    session,
                    previous,
                    project_generation,
                    |session, operation| {
                        let sink = events
                            .resident_audio()
                            .ok_or(SessionError::Invalid("native preview output unavailable"))?;
                        session.verified_device_gesture_operation(
                            operation,
                            previous,
                            hex_engine::AudioSourceContext {
                                project_generation,
                                editor_revision: revision,
                            },
                            sink,
                        )
                    },
                )
            } else {
                device_gesture.finish(
                    session,
                    compiled.as_ref().map(|(_, artifact)| artifact),
                    project_generation,
                )
            };
            if let Some(outcome) = device_finished {
                gesture_ack = Some(outcome.ack.clone());
                gesture_protocol_ack = true;
                if outcome.ack.accepted {
                    if let Some(prepared) = outcome.playback {
                        if ordinary_resident && !outcome.canonical_changed {
                            *compiled = Some((revision, Arc::clone(&prepared)));
                        }
                        if outcome.canonical_changed {
                            revision = revision.saturating_add(1);
                            unsaved = true;
                            *midi_preview = Arc::clone(prepared.midi_preview());
                            *compiled = Some((revision, Arc::clone(&prepared)));
                            *state = view_state(
                                session,
                                Arc::clone(midi_preview),
                                revision,
                                project_generation,
                                unsaved,
                                document.as_ref().map(|handle| handle.path.as_path()),
                            );
                        }
                        restore_prepared = Some(prepared);
                    }
                } else {
                    barrier_failure = outcome.ack.reason;
                    restore_prepared = outcome.playback;
                }
            } else if let Some(outcome) = if ordinary_resident {
                let admission = export_lane.admission_with_resident_owners(
                    compiled.as_ref().map(|(_, prepared)| {
                        hex_engine::native_device_resources::ControlSamplerSelection {
                            sources: current_sources.as_ref(),
                            prepared: Some(prepared),
                        }
                    }),
                    resident_seek.as_ref(),
                    None,
                );
                tuning_gesture.finish_prepared(
                    session,
                    compiled.as_ref().map(|(_, artifact)| artifact),
                    project_generation,
                    |session, operation| {
                        let sink = events
                            .resident_audio()
                            .ok_or(SessionError::Invalid("native tuning output unavailable"))?;
                        resident_preview::tuning_operation(
                            session,
                            operation,
                            hex_engine::AudioSourceContext {
                                project_generation,
                                editor_revision: revision,
                            },
                            resident_preview::PreviewTarget {
                                current: resident_snapshot,
                                preview: resident_preview,
                                sink,
                                admission,
                            },
                        )
                    },
                )
            } else {
                tuning_gesture.finish_with(
                    session,
                    compiled.as_ref().map(|(_, artifact)| artifact),
                    project_generation,
                    |source, target, prepared| {
                        tuning_input_publication = prepare_tuning_input_publication(
                            source,
                            target,
                            prepared,
                            hex_engine::AudioSourceContext {
                                project_generation,
                                editor_revision: revision,
                            },
                            TuningInputState {
                                activation: keyboard_activation.as_ref(),
                                hint: keyboard_tuning_hint.as_ref(),
                                audition: audition_activation.as_ref(),
                            },
                            true,
                        )?;
                        Ok(())
                    },
                )
            } {
                tuning_gesture_ack = Some(outcome.ack.clone());
                gesture_protocol_ack = true;
                if outcome.ack.accepted {
                    if let Some(prepared) = outcome.playback {
                        if ordinary_resident && !outcome.canonical_changed {
                            *compiled = Some((revision, Arc::clone(&prepared)));
                        }
                        if outcome.canonical_changed {
                            revision = revision.saturating_add(1);
                            unsaved = true;
                            *midi_preview = Arc::clone(prepared.midi_preview());
                            *compiled = Some((revision, Arc::clone(&prepared)));
                            *state = view_state(
                                session,
                                Arc::clone(midi_preview),
                                revision,
                                project_generation,
                                unsaved,
                                document.as_ref().map(|handle| handle.path.as_path()),
                            );
                        }
                        restore_prepared = Some(prepared);
                    }
                } else {
                    barrier_failure = outcome.ack.reason;
                    restore_prepared = outcome.playback;
                }
            }
        }
        self.core.doc.revision = revision;
        self.core.doc.unsaved = unsaved;
        exec.outcome.playback.gesture_ack = gesture_ack;
        exec.outcome.playback.tuning_gesture_ack = tuning_gesture_ack;
        exec.outcome.playback.gesture_protocol_ack = gesture_protocol_ack;
        exec.outcome.playback.restore_prepared = restore_prepared;
        exec.outcome.playback.tuning_input_publication = tuning_input_publication;
        barrier_failure
    }
}
