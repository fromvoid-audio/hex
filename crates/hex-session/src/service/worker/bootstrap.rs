//! Worker startup bootstrap, initial audio compilation, and submodules for control polling and recovery.
use super::*;

mod poll;
mod recovery;

impl WorkerLoop {
    pub(super) fn new(init: WorkerInit) -> Self {
        let WorkerInit {
            session,
            history_capacity,
            requests,
            document_intent,
            events,
            export_lane,
            export_events,
            recovery,
            default_template,
            resident_seek,
            track_switch_views,
            arrangement_edit_views,
            clip_audition,
            automation_locked,
            auto_color_group_tracks,
            open_progress,
        } = init;
        let revision = 0_u64;
        let unsaved = false;
        let project_generation = 0_u64;
        let midi_preview = Arc::new(hex_engine::MidiArrangementPreview::default());
        let state = view_state(
            &session,
            Arc::clone(&midi_preview),
            revision,
            project_generation,
            unsaved,
            None,
        );
        let worker_diagnostics = events.diagnostics();
        let cache_warmer = cache_warmer::CacheWarmer::new(Arc::clone(&session.shutdown));
        Self {
            events,
            requests,
            export_events,
            track_switch_views,
            arrangement_edit_views,
            clip_audition,
            open_progress,
            worker_diagnostics,
            core: WorkerLoopCore {
                doc: CoreDocumentState {
                    session,
                    history_capacity,
                    document_intent,
                    revision,
                    unsaved,
                    project_generation,
                    state,
                    document: None,
                    bounced_tracks: Default::default(),
                    media_base: None,
                    recovery,
                    default_template,
                    journal: None,
                    recovery_tracker: crate::service::recovery::RecoveryTracker::default(),
                    range_clipboard: None,
                    track_clipboard: None,
                    device_clipboard: None,
                    automation_locked,
                    auto_color_group_tracks,
                    pending_recovery_notifications: Vec::new(),
                },
                media: CoreMediaState {
                    midi_preview,
                    resident_seek,
                    compiled: None,
                    current_sources: None,
                    resident_snapshot: None,
                    resident_preview: None,
                    keyboard_activation: None,
                    keyboard_tuning_hint: None,
                    audition_activation: None,
                    live_expression: None,
                    clip_audition_lane: clip_audition::Lane::default(),
                    verified_clip_audition_lane: clip_audition::VerifiedLane::default(),
                    verified_gain_lane: clip_audition::VerifiedGainLane::default(),
                    verified_play_start_lane: clip_audition::VerifiedPlayStartLane::default(),
                },
                devices: CoreDeviceState {
                    device_gesture: GestureMachine::default(),
                    tuning_gesture: TuningGestureMachine::default(),
                    pending_sampler_parameter: None,
                    pending_plugin_effect: None,
                    pending_device_insert: None,
                    pending_stopped_restore: None,
                },
                lanes: CoreLaneState {
                    export_lane,
                    native_automation_take: native_automation_recording::Lane::default(),
                    plugin_recording: plugin_recording::State::default(),
                    cache_warmer,
                    recording_barrier: recording_barrier::State::default(),
                    pending_export_events: PendingExportEvents::default(),
                },
            },
        }
    }

    pub(super) fn bootstrap_initial_event(&mut self) -> bool {
        let Self { events, core, .. } = self;
        let WorkerLoopCore {
            doc:
                CoreDocumentState {
                    session,
                    history_capacity,
                    revision,
                    unsaved,
                    project_generation,
                    state,
                    media_base,
                    default_template,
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
                    ..
                },
            lanes: CoreLaneState { export_lane, .. },
            ..
        } = core;
        let revision = *revision;
        let unsaved = *unsaved;
        let project_generation = *project_generation;
        let has_default_template = default_template
            .as_deref()
            .is_some_and(document_ops::default_template::exists);
        let mut loaded_from_template = false;
        let mut template_warning: Option<String> = None;
        if has_default_template && let Some(template_path) = default_template.as_ref() {
            let source = ProjectSource::Template(template_path.clone());
            let relinks = BTreeMap::new();
            let reservation = events.ordinary_source_reservation();
            let admission = export_lane.admission_with_resident_owners(None, None, None);
            match resident_audio::open_document(
                session,
                resident_audio::OpenDocumentSpec {
                    history_capacity: *history_capacity,
                    source: &source,
                    relinks: &relinks,
                    mode: DocumentAudioMode::Resident,
                    reservation,
                    progress: None,
                    deferred_cache: None,
                },
                resident_audio::ResidentWorkerContext { events, admission },
                None,
            ) {
                Ok((candidate, base, _document, _dirty)) => {
                    *session = candidate;
                    *media_base = Some(base);
                    *state = view_state(
                        session,
                        Arc::clone(midi_preview),
                        revision,
                        project_generation,
                        unsaved,
                        None,
                    );
                    loaded_from_template = true;
                }
                Err(reason) => {
                    template_warning = Some(format!(
                        "could not load default template ({reason}) · opened blank project"
                    ));
                }
            }
        }
        if events.resident_publication_enabled()
            && let Some(source) = state.canonical_audio_source.as_ref()
        {
            events.canonical_source_changed(source);
        }
        let initial_compile = if events.resident_publication_enabled()
            && session.uses_ordinary_worker_publication()
        {
            events
                .resident_audio()
                .ok_or_else(|| "native worker unavailable".to_owned())
                .and_then(|sink| {
                    session
                        .publish_resident_snapshot(
                            hex_engine::AudioSourceContext {
                                project_generation,
                                editor_revision: revision,
                            },
                            sink,
                            sampler_export::Admission::default(),
                            None,
                        )
                        .map_err(|error| error.to_string())
                })
                .map(|snapshot| {
                    let prepared = Arc::clone(&snapshot.prepared);
                    *resident_snapshot = Some(snapshot);
                    prepared
                })
        } else if session.native_reservation.is_some() {
            session
                .prepare_service_snapshot(session.project(), sampler_export::Admission::default())
                .map(|s| s.prepared)
                .map_err(|e| e.to_string())
        } else {
            compile(session, None)
        };
        let mut initial = match initial_compile {
            Ok(prepared) => {
                *midi_preview = Arc::clone(prepared.midi_preview());
                *state = view_state(
                    session,
                    Arc::clone(midi_preview),
                    revision,
                    project_generation,
                    unsaved,
                    None,
                );
                *compiled = Some((revision, Arc::clone(&prepared)));
                Event {
                    state: Arc::clone(state),
                    playback: (!events.resident_publication_enabled())
                        .then(|| native_playback(prepared)),
                    status: Some(
                        if loaded_from_template {
                            "project ready · default template"
                        } else {
                            "project ready"
                        }
                        .into(),
                    ),
                    error: None,
                    history_feedback: None,
                    history_summary: Some(Arc::new(HistorySummary::default())),
                    resident_edit_source_unavailable: None,
                    recovery_failure: None,
                    audio_batch_failure: None,
                    import_truncation: None,
                    request_complete: false,
                    sampler_load_complete: None,
                    sampler_edit_complete: None,
                    plugin_effect_complete: Vec::new(),
                    device_insert_proposal_complete: None,
                    device_insert_confirmation: None,
                    device_insert_complete: None,
                    plugin_parameter_observation: false,
                    plugin_parameters: None,
                    plugin_parameter_conversion: None,
                    computer_keyboard_complete: None,
                    midi_take_complete: None,
                    device_automation_take_complete: None,
                    tuning_audition_complete: None,
                    live_expression_complete: None,
                    live_expression_note_only: None,
                    bounce_complete: None,
                    audio_batch_complete: None,
                    save_complete: false,
                    save_correlation: None,
                    document_format_upgrade_required: false,
                    save_confirmation_required: false,
                    open_complete: false,
                    project_replaced: false,
                    stopped_playback_restore_complete: false,
                    stopped_playback_restore_cancelled: false,
                    created: None,
                    duplicate_complete: false,
                    restore_complete: None,
                    device_preview: None,
                    gesture_ack: None,
                    gesture_protocol_ack: false,
                    gesture_request: false,
                    active_device_gesture: None,
                    tuning_preview: None,
                    tuning_gesture_ack: None,
                    tuning_gesture_request: false,
                    active_tuning_gesture: None,
                    tuning_library: None,
                    default_template_exists: Some(has_default_template),
                }
            }
            Err(error) => Event {
                state: Arc::clone(state),
                playback: None,
                status: None,
                error: Some(error),
                history_feedback: None,
                history_summary: None,
                resident_edit_source_unavailable: None,
                recovery_failure: None,
                audio_batch_failure: None,
                import_truncation: None,
                request_complete: false,
                sampler_load_complete: None,
                sampler_edit_complete: None,
                plugin_effect_complete: Vec::new(),
                device_insert_proposal_complete: None,
                device_insert_confirmation: None,
                device_insert_complete: None,
                plugin_parameter_observation: false,
                plugin_parameters: None,
                plugin_parameter_conversion: None,
                computer_keyboard_complete: None,
                midi_take_complete: None,
                device_automation_take_complete: None,
                tuning_audition_complete: None,
                live_expression_complete: None,
                live_expression_note_only: None,
                bounce_complete: None,
                audio_batch_complete: None,
                save_complete: false,
                save_correlation: None,
                document_format_upgrade_required: false,
                save_confirmation_required: false,
                open_complete: false,
                project_replaced: false,
                stopped_playback_restore_complete: false,
                stopped_playback_restore_cancelled: false,
                created: None,
                duplicate_complete: false,
                restore_complete: None,
                device_preview: None,
                gesture_ack: None,
                gesture_protocol_ack: false,
                gesture_request: false,
                active_device_gesture: None,
                tuning_preview: None,
                tuning_gesture_ack: None,
                tuning_gesture_request: false,
                active_tuning_gesture: None,
                tuning_library: None,
                default_template_exists: Some(has_default_template),
            },
        };
        let audio_error = events.take_startup_error();
        if audio_error.is_some() && initial.error.is_none() {
            initial.error = audio_error;
        }
        if template_warning.is_some() && initial.error.is_none() {
            initial.error = template_warning;
        }
        events.send_with_control_poll(initial, |mut audio| {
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
                resident_snapshot.as_mut(),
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
            )
        })
    }
}
