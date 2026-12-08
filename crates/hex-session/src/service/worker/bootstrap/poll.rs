//! Bounded control polling between requests and during event delivery on [`WorkerLoop`].
use super::super::*;

impl WorkerLoop {
    pub(in super::super) fn next_queued_request(&mut self) -> Option<QueuedRequest> {
        let Self {
            events,
            requests,
            export_events,
            clip_audition,
            worker_diagnostics,
            core,
            ..
        } = self;
        let export_wake = events.wake_hook_clone();
        let WorkerLoopCore {
            doc:
                CoreDocumentState {
                    session,
                    document_intent,
                    recovery,
                    revision,
                    media_base,
                    recovery_tracker,
                    project_generation,
                    state,
                    pending_recovery_notifications,
                    ..
                },
            media:
                CoreMediaState {
                    resident_seek,
                    compiled,
                    current_sources,
                    resident_snapshot,
                    resident_preview,
                    clip_audition_lane,
                    verified_clip_audition_lane,
                    verified_gain_lane,
                    verified_play_start_lane,
                    ..
                },
            devices:
                CoreDeviceState {
                    device_gesture,
                    tuning_gesture,
                    pending_sampler_parameter,
                    pending_plugin_effect,
                    pending_device_insert,
                    pending_stopped_restore,
                },
            lanes:
                CoreLaneState {
                    export_lane,
                    native_automation_take,
                    plugin_recording,
                    recording_barrier,
                    pending_export_events,
                    cache_warmer: _,
                },
        } = core;
        let revision = *revision;
        let project_generation = *project_generation;
        events.next_request_with_control_poll(
            audio_sink::ControlPollContext {
                requests,
                document_intent,
                recording_barrier,
                bounded: session.native_reservation.is_some()
                    || recovery_tracker.has_pending()
                    || !pending_recovery_notifications.is_empty()
                    || !pending_export_events.is_empty(),
                plugin_effect: pending_plugin_effect.as_ref(),
                device_gesture_active: device_gesture.snapshot().is_some(),
                tuning_gesture_active: tuning_gesture.snapshot().is_some(),
                device_insert: pending_device_insert.as_ref(),
                stopped_restore: *pending_stopped_restore,
                context: hex_engine::AudioSourceContext {
                    project_generation,
                    editor_revision: revision,
                },
            },
            |mut audio, audition| {
                if audition {
                    let available = !resident_seek
                        .as_ref()
                        .is_some_and(resident_seek::Lane::pending)
                        && device_gesture.snapshot().is_none()
                        && tuning_gesture.snapshot().is_none()
                        && pending_plugin_effect.is_none()
                        && pending_sampler_parameter.is_none()
                        && pending_stopped_restore.is_none()
                        && !plugin_recording.editor_active()
                        && !plugin_recording.pending();
                    let pending = audio.is_some_and(|sink| {
                        let context = hex_engine::AudioSourceContext {
                            project_generation,
                            editor_revision: revision,
                        };
                        let ordinary_owner = session.uses_ordinary_worker_publication()
                            || resident_snapshot.is_some();
                        let verified_available = available
                            && session.audio_mode() == DocumentAudioMode::VerifiedStreaming
                            && !ordinary_owner;
                        let verified_pending = verified_clip_audition_lane.drive_for_session(
                            clip_audition,
                            state,
                            session,
                            context,
                            sink,
                            verified_available,
                        );
                        let verified_gain_pending = verified_gain_lane.drive_for_session(
                            clip_audition,
                            state,
                            session,
                            context,
                            sink,
                            verified_available,
                        );
                        let verified_play_start_pending = verified_play_start_lane
                            .drive_for_session(
                                clip_audition,
                                state,
                                session,
                                context,
                                sink,
                                verified_available,
                            );
                        let clip_pending = clip_audition_lane
                            .drive(clip_audition::AuditionDriveContext {
                            mailbox: clip_audition,
                            session,
                            canonical_source: state.canonical_audio_source.as_ref(),
                            context,
                            current: resident_snapshot,
                            preview: resident_preview,
                            sink,
                            admission: export_lane.admission_with_resident_owners(
                                compiled.as_ref().map(|(_, prepared)| {
                                    hex_engine::native_device_resources::ControlSamplerSelection {
                                        sources: current_sources.as_ref(),
                                        prepared: Some(prepared),
                                    }
                                }),
                                resident_seek.as_ref(),
                                None,
                            ),
                            diagnostics: Some(worker_diagnostics.as_ref()),
                            available,
                        });
                        let pause_snapshot = resident_snapshot.as_ref().filter(|snapshot| {
                            available
                                && resident_preview.is_none()
                                && snapshot
                                    .submission
                                    .is_some_and(|source| source.context == context)
                        });
                        let cancellation = RequestCancellation::new(
                            Arc::clone(&session.shutdown),
                            Arc::clone(document_intent),
                            document_intent.load(Ordering::Acquire),
                        );
                        let notes_pending = session.poll_resident_paused_notes(
                            pause_snapshot,
                            sink,
                            export_lane.admission_with_resident_owners(
                                compiled.as_ref().map(|(_, prepared)| {
                                    hex_engine::native_device_resources::ControlSamplerSelection {
                                        sources: current_sources.as_ref(),
                                        prepared: Some(prepared),
                                    }
                                }),
                                resident_seek.as_ref(),
                                resident_preview.as_ref(),
                            ),
                            &cancellation,
                        );
                        clip_pending
                            || verified_pending
                            || verified_gain_pending
                            || verified_play_start_pending
                            || notes_pending
                    });
                    // Cancelling a preview can prepare a new canonical audio owner.
                    if let Some(snapshot) = resident_snapshot.as_ref()
                        && compiled
                            .as_ref()
                            .is_some_and(|(_, prepared)| !Arc::ptr_eq(prepared, &snapshot.prepared))
                    {
                        *compiled = Some((revision, Arc::clone(&snapshot.prepared)));
                    }
                    return audio_sink::ControlPoll {
                        pending,
                        ..Default::default()
                    };
                }
                if let Some(seek) = resident_seek.as_mut() {
                    seek.drive(
                        session,
                        resident_snapshot.as_mut(),
                        audio.as_deref_mut(),
                        export_lane.admission_with_resident_owners(
                            compiled.as_ref().map(|(_, p)| {
                                hex_engine::native_device_resources::ControlSamplerSelection {
                                    sources: current_sources.as_ref(),
                                    prepared: Some(p),
                                }
                            }),
                            None,
                            resident_preview.as_ref(),
                        ),
                        hex_engine::AudioSourceContext {
                            project_generation,
                            editor_revision: revision,
                        },
                    );
                    if let (Some(overlay), Some(current)) =
                        (resident_preview.as_mut(), resident_snapshot.as_ref())
                    {
                        overlay.snapshot.inputs = current.inputs.clone();
                    }
                }
                resident_audio::poll_pending(
                    session,
                    resident_snapshot.as_ref(),
                    audio.as_deref_mut(),
                    export_lane.admission_with_resident_owners(
                        compiled.as_ref().map(|(_, p)| {
                            hex_engine::native_device_resources::ControlSamplerSelection {
                                sources: current_sources.as_ref(),
                                prepared: Some(p),
                            }
                        }),
                        resident_seek.as_ref(),
                        resident_preview.as_ref(),
                    ),
                );
                if let Some(sink) = audio.as_deref_mut() {
                    plugin_recording::Preparation {
                        state: plugin_recording,
                        lane: native_automation_take,
                        document_base: media_base.as_deref(),
                        recovery: recovery.as_deref(),
                        may_defer: false,
                        deferred: false,
                    }
                    .drive(
                        session,
                        hex_engine::AudioSourceContext {
                            project_generation,
                            editor_revision: revision,
                        },
                        sink,
                    );
                }
                let editor_replay_ready = (session.uses_ordinary_worker_publication()
                    || resident_snapshot.is_some())
                    && resident_preview.is_none()
                    && !resident_seek
                        .as_ref()
                        .is_some_and(resident_seek::Lane::pending)
                    && device_gesture.snapshot().is_none()
                    && tuning_gesture.snapshot().is_none()
                    && pending_plugin_effect.is_none()
                    && pending_stopped_restore.is_none()
                    && !plugin_recording.editor_active()
                    && !plugin_recording.pending()
                    && audio
                        .as_ref()
                        .is_some_and(|sink| sink.retiring_editor_replay_ready());
                audio_sink::native_sampler::drive(
                    audio,
                    session,
                    hex_engine::AudioSourceContext {
                        project_generation,
                        editor_revision: revision,
                    },
                    export_lane,
                    compiled.as_ref().map(|(_, p)| {
                        hex_engine::native_device_resources::ControlSamplerSelection {
                            sources: current_sources.as_ref(),
                            prepared: Some(p),
                        }
                    }),
                );
                if pending_export_events.flush(export_events) {
                    export_wake.wake();
                }
                audio_sink::ControlPoll {
                    pending: control_lanes_pending(resident_seek.as_ref(), export_lane)
                        || plugin_recording.pending()
                        || recovery_tracker.has_pending()
                        || !pending_recovery_notifications.is_empty()
                        || !pending_export_events.is_empty(),
                    gesture: plugin_recording.ready(),
                    editor_take: plugin_recording.editor_ready(),
                    recovery_ready: recovery_tracker.async_ready()
                        || !pending_recovery_notifications.is_empty(),
                    editor_replay_ready,
                }
            },
        )
    }
}

impl WorkerLoopCore {
    pub(in super::super) fn poll_control_during_send(
        &mut self,
        mut audio: Option<&mut dyn WorkerAudioSink>,
    ) {
        if let Some(pending) = self.devices.pending_device_insert.as_ref() {
            pending.poll(
                self.doc.session.shutdown.load(Ordering::Acquire)
                    || pending.document_intent != self.doc.document_intent.load(Ordering::Acquire),
            );
            return;
        }
        if let Some(seek) = self.media.resident_seek.as_mut() {
            seek.drive(
                &self.doc.session,
                self.media.resident_snapshot.as_mut(),
                audio.as_deref_mut(),
                self.lanes.export_lane.admission_with_resident_owners(
                    self.media.compiled.as_ref().map(|(_, p)| {
                        hex_engine::native_device_resources::ControlSamplerSelection {
                            sources: self.media.current_sources.as_ref(),
                            prepared: Some(p),
                        }
                    }),
                    None,
                    self.media.resident_preview.as_ref(),
                ),
                hex_engine::AudioSourceContext {
                    project_generation: self.doc.project_generation,
                    editor_revision: self.doc.revision,
                },
            );
            if let (Some(overlay), Some(current)) = (
                self.media.resident_preview.as_mut(),
                self.media.resident_snapshot.as_ref(),
            ) {
                overlay.snapshot.inputs = current.inputs.clone();
            }
        }
        resident_audio::poll_pending(
            &self.doc.session,
            self.media.resident_snapshot.as_ref(),
            audio.as_deref_mut(),
            self.lanes.export_lane.admission_with_resident_owners(
                self.media.compiled.as_ref().map(|(_, p)| {
                    hex_engine::native_device_resources::ControlSamplerSelection {
                        sources: self.media.current_sources.as_ref(),
                        prepared: Some(p),
                    }
                }),
                self.media.resident_seek.as_ref(),
                self.media.resident_preview.as_ref(),
            ),
        );
        if let Some(sink) = audio.as_deref_mut() {
            plugin_recording::Preparation {
                state: &mut self.lanes.plugin_recording,
                lane: &mut self.lanes.native_automation_take,
                document_base: self.doc.media_base.as_deref(),
                recovery: self.doc.recovery.as_deref(),
                may_defer: false,
                deferred: false,
            }
            .drive(
                &self.doc.session,
                hex_engine::AudioSourceContext {
                    project_generation: self.doc.project_generation,
                    editor_revision: self.doc.revision,
                },
                sink,
            );
        }
        if self.doc.recovery_tracker.async_ready() {
            self.doc.pending_recovery_notifications.extend(
                self.doc
                    .recovery_tracker
                    .poll_complete(&mut self.doc.journal),
            );
        }
        audio_sink::native_sampler::drive(
            audio,
            &self.doc.session,
            hex_engine::AudioSourceContext {
                project_generation: self.doc.project_generation,
                editor_revision: self.doc.revision,
            },
            &mut self.lanes.export_lane,
            self.media.compiled.as_ref().map(|(_, p)| {
                hex_engine::native_device_resources::ControlSamplerSelection {
                    sources: self.media.current_sources.as_ref(),
                    prepared: Some(p),
                }
            }),
        )
    }
}
