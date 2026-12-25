//! Canonical state publication, gesture rebase, and fast edit-view emission on [`WorkerLoop`].
use super::super::*;
use super::CanonicalPublication;

impl WorkerLoop {
    pub(super) fn apply_canonical_publication(
        &mut self,
        exec: &mut RequestExecution,
    ) -> CanonicalPublication {
        let request_document_intent = exec.meta.request_document_intent;
        let revision_before_request = exec.meta.revision_before_request;
        let time_range_copy = exec.meta.time_range_copy;
        let track_switch_request = exec.meta.track_switch_request;
        let locator_add = exec.meta.locator_add;
        let arrangement_paste = exec.meta.arrangement_paste;
        let arrangement_duplicate = exec.meta.arrangement_duplicate;
        let comparison_binding = exec.meta.comparison_binding.take();

        let replacement_revision = exec.outcome.canonical.replacement_revision.take();
        let replacement_sources = exec.outcome.canonical.replacement_sources.take();
        let installed_verified_source = exec.outcome.canonical.installed_verified_source.take();
        let comparison_changed = exec.outcome.canonical.comparison_changed;
        let project_replaced = exec.outcome.canonical.project_replaced;
        let cut_clipboard = exec.outcome.canonical.cut_clipboard.take();
        let cut_device_clipboard = exec.outcome.canonical.cut_device_clipboard.take();
        let tuning_input_publication = exec.outcome.playback.tuning_input_publication.take();

        let Self {
            events,
            track_switch_views,
            arrangement_edit_views,
            core,
            ..
        } = self;
        let WorkerLoopCore {
            doc:
                CoreDocumentState {
                    session,
                    document_intent,
                    revision: revision_ref,
                    unsaved: unsaved_ref,
                    project_generation: project_generation_ref,
                    state,
                    document,
                    media_base,
                    recovery,
                    range_clipboard,
                    track_clipboard,
                    device_clipboard,
                    ..
                },
            media:
                CoreMediaState {
                    midi_preview,
                    resident_seek,
                    compiled,
                    current_sources,
                    resident_snapshot,
                    resident_preview,
                    keyboard_activation,
                    keyboard_tuning_hint,
                    audition_activation,
                    ..
                },
            devices:
                CoreDeviceState {
                    device_gesture,
                    tuning_gesture,
                    ..
                },
            lanes:
                CoreLaneState {
                    export_lane,
                    native_automation_take,
                    plugin_recording,
                    ..
                },
        } = core;
        let mut revision = *revision_ref;
        let unsaved = *unsaved_ref;
        let mut project_generation = *project_generation_ref;
        // Only successful canonical removal installs a cut. Failed preparation,
        // queue/publication admission or stale input retains the previous copy.
        if exec.outcome.canonical.created.is_some()
            && let Some(captured) = cut_clipboard
        {
            *track_clipboard = Some(captured);
        }
        if exec.outcome.canonical.created.is_some()
            && let Some(captured) = cut_device_clipboard
        {
            *device_clipboard = Some(captured);
        }
        if project_replaced {
            *device_clipboard = None;
            *track_clipboard = None;
            if let Some(input) = audition_activation.take() {
                input.cancel();
            }
            *range_clipboard = None;
            device_gesture.reset();
            tuning_gesture.reset();
            *resident_preview = None;
            project_generation = project_generation.saturating_add(1);
        }
        if exec.outcome.canonical.preference_changed {
            // Same revision and audio sources; only the saved preference differs.
            *state = view_state_bound(
                session,
                Arc::clone(midi_preview),
                revision,
                project_generation,
                unsaved,
                document.as_ref().map(|handle| handle.path.as_path()),
                state
                    .canonical_audio_source
                    .clone()
                    .map(|source| (source, state.comparison_audio.clone())),
            );
        }
        if comparison_changed {
            // The only producer is the comparison-classified Editor transaction.
            // Keep the actual prepared owner and its exact preparation snapshot.
            let next = revision.saturating_add(1);
            if let Some(binding) = comparison_binding {
                revision = next;
                *state = view_state_bound(
                    session,
                    Arc::clone(midi_preview),
                    revision,
                    project_generation,
                    unsaved,
                    document.as_ref().map(|handle| handle.path.as_path()),
                    Some((Arc::clone(&binding.source), Some(binding))),
                );
                if let Some((compiled_revision, _)) = compiled {
                    *compiled_revision = revision;
                }
                if let Some((generation, keyboard_revision, _, _)) = keyboard_activation
                    && *generation == project_generation
                    && *keyboard_revision == revision_before_request
                {
                    *keyboard_revision = revision;
                }
            }
        }
        if events.resident_publication_enabled()
            && !project_replaced
            && replacement_revision.is_none()
            && let Some(snapshot) = resident_snapshot.as_ref()
        {
            // A no-op can accept a fresh audio revision without changing authored history.
            // Keep the canonical compiler owner aligned with that actual admitted snapshot;
            // retaining the superseded factory here would escape its resource inventory.
            *compiled = Some((revision, Arc::clone(&snapshot.prepared)));
        }
        let canonical_changed = replacement_revision.is_some();
        let canonical_prepared = if let Some(prepared) = replacement_revision {
            if resident_preview
                .as_ref()
                .is_some_and(|overlay| overlay.clip_target().is_some())
                && resident_snapshot
                    .as_ref()
                    .is_some_and(|snapshot| Arc::ptr_eq(&snapshot.prepared, &prepared))
            {
                *resident_preview = None;
            }
            if let Some(sources) = replacement_sources {
                *current_sources = sources;
            } else if !prepared.requires_control_sampler_sources() {
                *current_sources = None;
            }
            revision = revision.saturating_add(1);
            *midi_preview = Arc::clone(prepared.midi_preview());
            // The verified receipt and committed edit refer to the same staged
            // snapshot. Keep that identity for the next native admission.
            *state = events.measure_edit_view(|| {
                view_state_bound(
                    session,
                    Arc::clone(midi_preview),
                    revision,
                    project_generation,
                    unsaved,
                    document.as_ref().map(|handle| handle.path.as_path()),
                    installed_verified_source.map(|source| (source, None)),
                )
            });
            *compiled = Some((revision, Arc::clone(&prepared)));
            Some(prepared)
        } else {
            None
        };
        if let Some((playback, hint)) = tuning_input_publication {
            *keyboard_tuning_hint = hint;
            if keyboard_tuning_hint.is_none() {
                *keyboard_activation = None;
            }
            if let Some((generation, prepared_revision, _, _)) = keyboard_activation {
                *generation = project_generation;
                *prepared_revision = revision;
            }
            exec.outcome.playback.live_input_playback = Some(playback);
        } else if project_replaced
            || canonical_changed
            || (!comparison_changed && revision != revision_before_request)
        {
            // Invalidate control-side inheritance immediately, but let the
            // actual audio publication cancel the audible lease. A candidate
            // can wait or be refused without silencing the installed graph.
            *keyboard_activation = None;
            *keyboard_tuning_hint = None;
        }
        // The canonical switch is committed. Its display can advance while a held
        // preview is rebuilt; the request terminal still owns recovery and the rebase.
        let committed_track_switch =
            track_switch_request && canonical_changed && exec.outcome.error.is_none();
        if committed_track_switch {
            let mut tracks = Vec::new();
            if tracks
                .try_reserve_exact(state.project.tracks().len())
                .is_ok()
            {
                tracks.extend(state.project.tracks().iter().map(|track| TrackSwitchState {
                    track: track.id(),
                    muted: track.muted(),
                    soloed: track.soloed(),
                    solo_locked: track.solo_locked(),
                }));
                track_switch_views.send(TrackSwitchViewObservation {
                    project_generation,
                    first_previous_revision: revision_before_request,
                    previous_revision: revision_before_request,
                    revision,
                    tracks,
                });
            }
        }
        if canonical_changed && !project_replaced && device_gesture.snapshot().is_some() {
            let outcome = if events.resident_publication_enabled()
                && (session.uses_ordinary_worker_publication() || resident_snapshot.is_some())
            {
                // This path is permitted to retire a failed rebase only after the actual
                // canonical snapshot accepted publication, never merely after a model edit.
                let accepted = resident_snapshot
                    .as_ref()
                    .zip(compiled.as_ref())
                    .is_some_and(|(snapshot, (_, prepared))| {
                        Arc::ptr_eq(&snapshot.prepared, prepared)
                    });
                if accepted {
                    let switch_submission = resident_snapshot
                        .as_ref()
                        .and_then(|snapshot| snapshot.submission)
                        .filter(|_| {
                            committed_track_switch
                                && device_gesture.snapshot().is_some_and(|active| {
                                    matches!(
                                        active.target,
                                        crate::device_gesture::GestureTarget::DeviceParameterPair { .. }
                                            | crate::device_gesture::GestureTarget::EqNodeCreation { .. }
                                            | crate::device_gesture::GestureTarget::PadFilter { .. }
                                    )
                                })
                        });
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
                    let outcome = device_gesture.rebase_prepared(
                        session,
                        compiled.as_ref().map(|(_, artifact)| artifact),
                        &mut |session, operation| {
                            let sink = events.resident_audio().ok_or(SessionError::Invalid(
                                "native preview output unavailable",
                            ))?;
                            if let Some(submission) = switch_submission {
                                super::super::publication_wait::wait_for_switch_rebase(
                                    sink,
                                    submission,
                                    &session.wake_signal,
                                    || {
                                        session.shutdown.load(Ordering::Acquire)
                                            || document_intent.load(Ordering::Acquire)
                                                != request_document_intent
                                    },
                                )?;
                            }
                            if let crate::device_gesture::GesturePreparation::Plugin(operation) =
                                operation
                            {
                                let mut recording = plugin_recording::Preparation {
                                    state: plugin_recording,
                                    lane: native_automation_take,
                                    document_base: media_base.as_deref(),
                                    recovery: recovery.as_deref(),
                                    may_defer: false,
                                    deferred: false,
                                };
                                return resident_preview::plugin_parameter::operation_using(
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
                                    Some(&mut recording),
                                );
                            }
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
                    );
                    if outcome
                        .as_ref()
                        .is_some_and(|outcome| !outcome.ack.accepted)
                    {
                        *resident_preview = None;
                    }
                    outcome
                } else {
                    None
                }
            } else if session.audio_mode() == DocumentAudioMode::VerifiedStreaming
                && audio_sink::requires_plugin_profile(session.project())
                && events.resident_audio().is_some()
            {
                let previous = compiled.as_ref().map(|(_, artifact)| artifact);
                device_gesture.rebase_prepared(session, previous, &mut |session, operation| {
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
                })
            } else {
                device_gesture.rebase(
                    session,
                    compiled.as_ref().map(|(_, artifact)| artifact),
                    project_generation,
                )
            };
            if let Some(outcome) = outcome {
                exec.outcome.playback.gesture_ack = Some(outcome.ack);
                exec.outcome.playback.preview_prepared = outcome.playback;
                exec.outcome.playback.preview_project = outcome.preview_project;
                let existing_restore = exec.outcome.playback.restore_prepared.take();
                exec.outcome.playback.restore_prepared = exec
                    .outcome
                    .playback
                    .preview_prepared
                    .is_none()
                    .then_some(existing_restore)
                    .flatten();
            }
        } else if canonical_changed && !project_replaced && tuning_gesture.snapshot().is_some() {
            let outcome = if events.resident_publication_enabled()
                && (session.uses_ordinary_worker_publication() || resident_snapshot.is_some())
            {
                // This path is permitted to retire a failed rebase only after the actual
                // canonical snapshot accepted publication, never merely after a model edit.
                let accepted = resident_snapshot
                    .as_ref()
                    .zip(compiled.as_ref())
                    .is_some_and(|(snapshot, (_, prepared))| {
                        Arc::ptr_eq(&snapshot.prepared, prepared)
                    });
                if accepted {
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
                    let outcome = tuning_gesture.rebase_prepared(
                        session,
                        compiled.as_ref().map(|(_, artifact)| artifact),
                        &mut |session, operation| {
                            let sink = events.resident_audio().ok_or(SessionError::Invalid(
                                "native preview output unavailable",
                            ))?;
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
                    );
                    if outcome
                        .as_ref()
                        .is_some_and(|outcome| !outcome.ack.accepted)
                    {
                        *resident_preview = None;
                    }
                    outcome
                } else {
                    None
                }
            } else {
                tuning_gesture.rebase(session, compiled.as_ref().map(|(_, artifact)| artifact))
            };
            if let Some(outcome) = outcome {
                exec.outcome.playback.tuning_gesture_ack = Some(outcome.ack);
                exec.outcome.playback.preview_prepared = outcome.playback;
                exec.outcome.playback.preview_project = outcome.preview_project;
                let existing_restore = exec.outcome.playback.restore_prepared.take();
                exec.outcome.playback.restore_prepared = exec
                    .outcome
                    .playback
                    .preview_prepared
                    .is_none()
                    .then_some(existing_restore)
                    .flatten();
            }
        }
        let committed_arrangement_duplicate = exec.outcome.canonical.created.filter(|created| {
            arrangement_duplicate
                && canonical_changed
                && exec.outcome.error.is_none()
                && matches!(
                    created,
                    Created::Clips { .. } | Created::ArrangementSection(_)
                )
        });
        let committed_arrangement_paste =
            arrangement_paste && canonical_changed && exec.outcome.error.is_none();
        let arrangement_edit_view = if committed_arrangement_paste {
            // Single-clip pastes use the same ordered selection receipt as a
            // batch. A generic clip creation would reselect after newer input.
            if let Some(Created::Clip(clip)) = exec.outcome.canonical.created {
                exec.outcome.canonical.created = Some(Created::Clips {
                    first: clip,
                    last: clip,
                });
            }
            Some(ArrangementEditViewKind::Paste)
        } else if time_range_copy && canonical_changed && exec.outcome.error.is_none() {
            Some(ArrangementEditViewKind::TimeRangeCopy)
        } else if locator_add
            && canonical_changed
            && exec.outcome.error.is_none()
            && let Some(Created::ArrangementLocator(id)) = exec.outcome.canonical.created
        {
            Some(ArrangementEditViewKind::LocatorAdd(id))
        } else {
            committed_arrangement_duplicate.map(ArrangementEditViewKind::Duplicate)
        };
        if let Some(kind) = arrangement_edit_view {
            arrangement_edit_views.send(ArrangementEditViewObservation {
                project_generation,
                first_previous_revision: revision_before_request,
                previous_revision: revision_before_request,
                kind,
                state: Arc::downgrade(state),
            });
        }
        *revision_ref = revision;
        *project_generation_ref = project_generation;
        CanonicalPublication {
            canonical_changed,
            canonical_prepared,
            committed_arrangement_duplicate,
            committed_arrangement_paste,
            committed_track_switch,
        }
    }
}
