//! Document replacement, media open/import/relink, and private export
//! preparation for resident audio.
use super::*;

pub(in crate::service) fn prepare_private_export(
    session: &Session,
    context: hex_engine::AudioSourceContext,
    sink: &mut dyn WorkerAudioSink,
    admission: sampler_export::Admission<'_>,
    current: Option<&Snapshot>,
    cancellation: &RequestCancellation,
    control: &hex_export::ExportControl,
) -> Result<(Snapshot, Box<dyn OfflineBounceSource>), String> {
    prepare_private_render(
        session,
        sink,
        admission,
        current,
        PrivateRender {
            context,
            cancellation,
            control,
            scene: None,
        },
    )
    .map(|render| (render.snapshot, render.owner))
}

/// Scene prints need Console routing and a bounded stereo buffer. Linear file
/// exports can omit the interactive playback banks.
pub(in crate::service) struct PrivateRender<'a> {
    pub context: hex_engine::AudioSourceContext,
    pub cancellation: &'a RequestCancellation,
    pub control: &'a hex_export::ExportControl,
    pub scene: Option<(MetronomeScene, usize, &'a AtomicBool)>,
}

pub(in crate::service) struct PreparedPrivateRender {
    pub snapshot: Snapshot,
    pub owner: Box<dyn OfflineBounceSource>,
    pub pages: Option<Box<dyn ScenePages>>,
}

impl Snapshot {
    /// Capture against the graph that will actually play. A private processor
    /// preparation can have different file bindings from the live revision.
    pub(in crate::service) fn scene_pages(
        &self,
        sink: &dyn WorkerAudioSink,
        scene: MetronomeScene,
        cancel: &AtomicBool,
    ) -> Result<Option<Box<dyn ScenePages>>, String> {
        self.file_sources
            .as_ref()
            .map(|files| sink.prepare_scene_pages(&self.prepared, files, scene, cancel))
            .transpose()
    }
}

pub(in crate::service) fn prepare_private_render(
    session: &Session,
    sink: &mut dyn WorkerAudioSink,
    admission: sampler_export::Admission<'_>,
    current: Option<&Snapshot>,
    render: PrivateRender<'_>,
) -> Result<PreparedPrivateRender, String> {
    let PrivateRender {
        context,
        cancellation,
        control,
        scene,
    } = render;
    let inputs = session
        .resident_seek_inputs(admission, current, None)
        .map_err(|error| error.to_string())?;
    let project = plugin_state_save::project_for_export_with_capture(
        session.project(),
        context,
        cancellation,
        sink,
    )?;
    // Hosted automation is compiled against the graph's transport loop and
    // refuses a transient section override. Print once on a private linear
    // timeline even when the live transport loops somewhere else.
    let project = if scene.is_some() && project.loop_region().is_some_and(|region| region.enabled())
    {
        project
            .preview_command(hex_project::TrackCommand::ToggleLoopRegion.into())
            .map_err(|error| error.to_string())?
            .0
    } else {
        project
    };
    let input = ResidentEffectPreparation {
        import_cancellation: None,
        project: &project,
        context,
        restoring_plugin_state: false,
        preparing_edit: false,
        power_on: None,
        running_power_off: None,
        hosted_move: None,
        reload_plugin_device: None,
    };
    let mut owner = sink
        .prepare_offline_bounce(input, control)?
        .ok_or("private vst3 export processor unavailable")?;
    let media = session.media_bank();
    let mut snapshot = inputs
        .prepare_with_gain(
            &project,
            sink,
            CompileResources {
                media: &media,
                table: session.sine_table(),
                transforms: &session.audio_transforms,
                waveforms: &session.audio_clip_waveforms,
            },
            PrepareOptions {
                offline: Some(owner.as_ref()),
                ..PrepareOptions::default()
            },
            context,
        )
        .map_err(|error| error.to_string())?;
    snapshot.inputs = RuntimeInputs::default();
    owner.finalize_on_control(&snapshot.prepared, control)?;
    if cancellation.is_cancelled() {
        return Err("export cancelled".into());
    }
    let mut pages = None;
    let runtime = match scene {
        Some((source, frames, cancel)) => {
            pages = snapshot.scene_pages(sink, source, cancel)?;
            let page_bytes = pages
                .as_ref()
                .map_or(Ok(0), |reader| reader.storage_bytes())?;
            let pcm = frames
                .checked_mul(2 * std::mem::size_of::<hex_engine::Frame>())
                .ok_or("scene capture storage overflow")?;
            hex_engine::SessionPlayback::interactive_runtime_allowance(&snapshot.prepared)
                .map_err(|error| error.to_string())?
                .checked_add(pcm)
                .and_then(|bytes| bytes.checked_add(page_bytes))
                .ok_or("scene capture storage overflow")?
        }
        None => hex_engine::SessionPlayback::linear_export_runtime_allowance(&snapshot.prepared)
            .map_err(|error| error.to_string())?,
    };
    let runtime = runtime
        .checked_add(
            hex_export::control_storage_allowance(None).map_err(|error| error.to_string())?,
        )
        .and_then(|bytes| bytes.checked_add(owner.retained_data_bytes()))
        .and_then(|bytes| bytes.checked_add(sink.native_sampler_hold().construction_bytes))
        .ok_or("export runtime allowance overflow")?;
    inputs
        .admit_with_requirements(
            &snapshot.resources,
            Some(&snapshot.prepared),
            &sink.resident_admission(),
            runtime,
            0,
            snapshot.file_requirements(),
        )
        .map_err(|error| error.to_string())?;
    Ok(PreparedPrivateRender {
        snapshot,
        owner,
        pages,
    })
}

pub(in crate::service) struct PreparedDocumentReplacement {
    pub(in crate::service) prepared: Arc<PreparedRevision>,
    pub(in crate::service) sources:
        Option<hex_engine::native_device_resources::ControlSamplerSources>,
    pub(in crate::service) resident: Option<Snapshot>,
}
/// Prepare and admit the exact candidate before changing canonical state. The caller
/// performs only fixed moves into its canonical/document slots, then emits generation replacement.
pub(in crate::service) fn prepare_document_replacement(
    candidate: &Session,
    old: &Session,
    context: hex_engine::AudioSourceContext,
    events: &mut WorkerEvents,
    current: Option<&Snapshot>,
    admission: sampler_export::Admission<'_>,
) -> Result<PreparedDocumentReplacement, String> {
    prepare_document_replacement_with_cancel(
        candidate, old, context, events, current, admission, None,
    )
}

/// Prepare and admit the exact candidate before changing canonical state,
/// observing an optional cooperative cancellation flag during audio preparation.
pub(in crate::service) fn prepare_document_replacement_with_cancel(
    candidate: &Session,
    old: &Session,
    context: hex_engine::AudioSourceContext,
    events: &mut WorkerEvents,
    current: Option<&Snapshot>,
    admission: sampler_export::Admission<'_>,
    cancel: Option<&AtomicBool>,
) -> Result<PreparedDocumentReplacement, String> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err("project open cancelled".into());
    }
    let context = hex_engine::AudioSourceContext {
        project_generation: context
            .project_generation
            .checked_add(1)
            .ok_or("project generation exhausted")?,
        editor_revision: context
            .editor_revision
            .checked_add(1)
            .ok_or("project revision exhausted")?,
    };
    // Mixed verified/file and private sampler preparation needs the ordinary
    // resource owner so the worker hands off or opens on the ordinary path.
    let ordinary = candidate.uses_ordinary_worker_publication();
    if ordinary && let Some(sink) = events.resident_audio() {
        let resident = candidate
            .prepare_resident_document_replacement(old, context, sink, admission, current, cancel)
            .map_err(|e| e.to_string())?;
        return Ok(PreparedDocumentReplacement {
            prepared: Arc::clone(&resident.prepared),
            sources: None,
            resident: Some(resident),
        });
    }
    let saved_effects = if candidate.audio_mode() == DocumentAudioMode::VerifiedStreaming
        && audio_sink::requires_plugin_profile(candidate.project())
        && let Some(sink) = events.resident_audio()
    {
        let media = candidate.media_bank();
        let project = candidate.project();
        let prepared = sink.prepare_saved_verified_effects(
            ResidentEffectPreparation {
                import_cancellation: None,
                project,
                context,
                restoring_plugin_state: false,
                preparing_edit: false,
                power_on: None,
                running_power_off: None,
                hosted_move: None,
                reload_plugin_device: None,
            },
            &mut |effects| {
                crate::prepare_with_waveforms_using(
                    project,
                    &media,
                    &candidate.audio_transforms,
                    &candidate.audio_clip_waveforms,
                    || {
                        if media.verified.is_empty() {
                            effects.prepare_semantic_revision(
                                project,
                                &media.resident,
                                candidate.sine_table(),
                                None,
                                &candidate.audio_transforms,
                            )
                        } else {
                            media.prepare_with_effects(
                                project,
                                candidate.sine_table(),
                                None,
                                Some(effects),
                                Some(&candidate.audio_transforms),
                            )
                        }
                    },
                )
            },
        )?;
        Some(Arc::new(prepared))
    } else {
        None
    };
    let prepare =
        |admission: sampler_export::Admission<'_>| -> Result<PreparedDocumentReplacement, String> {
            let snapshot = if hex_engine::native_device_resources::requires_private_sampler_sources(
                candidate.project(),
            ) {
                candidate
                    .prepare_service_snapshot_against(old, candidate.project(), admission)
                    .map_err(|e| e.to_string())?
            } else {
                sampler_export::ServiceExportSnapshot {
                    prepared: match saved_effects {
                        Some(prepared) => prepared,
                        None => compile(candidate, None)?,
                    },
                    sources: None,
                }
            };
            if old.native_reservation.is_some() {
                admission
                    .check(old, candidate, snapshot.selection(), 0, None)
                    .map_err(|e| e.to_string())?;
            }
            Ok(PreparedDocumentReplacement {
                prepared: snapshot.prepared,
                sources: snapshot.sources,
                resident: None,
            })
        };
    let Some(sink) = events.resident_audio() else {
        return prepare(admission);
    };
    let native = sink.resident_admission();
    let current = current.map_or(DeviceResourceAdmission::default(), Snapshot::admission);
    let mut registered = admission.registered.to_vec();
    registered.push(current);
    registered.extend(native);
    prepare(sampler_export::Admission {
        registered: &registered,
        native: sink.native_sampler_hold(),
        ..admission
    })
}

/// Source decoding/reconstruction borrows the live sink inventory too: cached export-lane
/// scalars cannot substitute for original banks retained by current/retired/pending outputs.
pub(in crate::service) fn open_document(
    old: &Session,
    spec: OpenDocumentSpec<'_>,
    worker: ResidentWorkerContext<'_>,
    current: Option<&Snapshot>,
) -> Result<recovery::OpenCandidate, String> {
    open_document_with_file_backing(old, spec, worker, current, false)
}

pub(in crate::service) fn open_document_with_file_backing(
    old: &Session,
    spec: OpenDocumentSpec<'_>,
    worker: ResidentWorkerContext<'_>,
    current: Option<&Snapshot>,
    force_file_backed: bool,
) -> Result<recovery::OpenCandidate, String> {
    let OpenDocumentSpec {
        history_capacity,
        source,
        relinks,
        mode,
        reservation,
        progress,
        deferred_cache,
    } = spec;
    let ResidentWorkerContext { events, admission } = worker;
    prepare_document_media(old, events, current, admission, |allowance, admission| {
        recovery::open_source_with_file_backing(
            old,
            source,
            relinks,
            recovery::OpenSourceOptions {
                history_capacity,
                mode,
                reservation,
                native: old.native_reservation,
                frame_allowance: allowance,
                admission,
                force_file_backed,
                progress,
                deferred_cache,
            },
        )
    })
}

/// True when a replacement refusal came from resident PCM/storage limits while
/// the candidate still holds resident clip media that can spill to verified file backing.
pub(in crate::service) fn can_retry_replacement_file_backed(
    candidate: &Session,
    reason: &str,
) -> bool {
    candidate.audio_mode() == DocumentAudioMode::Resident
        && candidate.source_plan_reservation().is_some()
        && !candidate.media.is_empty()
        && (reason.contains("resident audio frame limit reached")
            || reason.contains("reservation exceeded"))
}

pub(in crate::service) fn prepare_document_media<T>(
    old: &Session,
    events: &mut WorkerEvents,
    current: Option<&Snapshot>,
    admission: sampler_export::Admission<'_>,
    prepare: impl FnOnce(u64, sampler_export::Admission<'_>) -> Result<T, String>,
) -> Result<T, String> {
    let open = |admission: sampler_export::Admission<'_>| {
        let allowance = admission
            .replacement_frame_allowance(old)
            .map_err(|e| e.to_string())?;
        prepare(allowance, admission)
    };
    let Some(sink) = events.resident_audio() else {
        return open(admission);
    };
    let native = sink.resident_admission();
    let current = current.map_or(DeviceResourceAdmission::default(), Snapshot::admission);
    let mut registered = admission.registered.to_vec();
    registered.push(current);
    registered.extend(native);
    open(sampler_export::Admission {
        registered: &registered,
        native: sink.native_sampler_hold(),
        ..admission
    })
}

/// Retire monitor selections only after actual replacement acceptance. Existing output teardown
/// owns old DSP/source custody; this control operation cancels shared inputs, never their runtime.
pub(in crate::service) fn adopt_document_snapshot(
    current: &mut Option<Snapshot>,
    next: Option<Snapshot>,
) {
    if let Some(old) = current.as_ref() {
        RuntimeInputs::default().cancel_retired_from(&old.inputs);
    }
    *current = next;
}

pub(in crate::service) fn prepare_import(
    input: crate::import_batch::Preparation<'_>,
    context: hex_engine::AudioSourceContext,
    sink: &mut dyn WorkerAudioSink,
    admission: sampler_export::Admission<'_>,
    current: Option<&Snapshot>,
    admit: &mut dyn FnMut() -> Result<(), SessionError>,
) -> Result<Snapshot, SessionError> {
    prepare_import_playback(
        input,
        context,
        sink,
        admission,
        current,
        ImportPlayback::Normal,
        admit,
    )
}
/// An in-place bounce passes the applied source context it fences after its
/// render. The lease admits playing (Pulse #3784): a stopped witness keeps the
/// raw cursor and a playing one restarts audio at the cursor, so carried live
/// voices cannot duplicate baked tails. The caller cancels it on failure.
pub(in crate::service) fn prepare_bounce_import(
    input: crate::import_batch::Preparation<'_>,
    context: hex_engine::AudioSourceContext,
    sink: &mut dyn WorkerAudioSink,
    admission: sampler_export::Admission<'_>,
    current: Option<&Snapshot>,
    fence: Option<hex_engine::AudioSourceContext>,
    admit: &mut dyn FnMut() -> Result<(), SessionError>,
) -> Result<Snapshot, SessionError> {
    let mode = fence.map_or(ImportPlayback::Normal, ImportPlayback::Bounce);
    prepare_import_playback(input, context, sink, admission, current, mode, admit)
}

pub(in crate::service) enum ImportPlayback<'a> {
    Normal,
    Bounce(hex_engine::AudioSourceContext),
    Samples {
        audition: Option<(
            hex_project::TrackId,
            u64,
            hex_engine::playback::BrowserAuditionTiming,
        )>,
        cancellation: &'a RequestCancellation,
    },
}
impl<'a> ImportPlayback<'a> {
    pub(in crate::service) fn samples(
        destination: AudioBatchDestination,
        timing: Option<hex_engine::playback::BrowserAuditionTiming>,
        cancellation: &'a RequestCancellation,
    ) -> Self {
        let audition = match destination {
            AudioBatchDestination::Track { track, start } => {
                timing.map(|timing| (track, start, timing))
            }
            _ => None,
        };
        Self::Samples {
            audition,
            cancellation,
        }
    }
}

pub(in crate::service) fn prepare_import_playback(
    input: crate::import_batch::Preparation<'_>,
    context: hex_engine::AudioSourceContext,
    sink: &mut dyn WorkerAudioSink,
    admission: sampler_export::Admission<'_>,
    current: Option<&Snapshot>,
    mode: ImportPlayback<'_>,
    admit: &mut dyn FnMut() -> Result<(), SessionError>,
) -> Result<Snapshot, SessionError> {
    let fence = match &mode {
        ImportPlayback::Bounce(source) => Some(*source),
        _ => None,
    };
    let position = fence
        .map(|source| {
            // Adoption fences after its render, so it keeps the bounded poll.
            crate::service::stopped_arrangement::acquire_recoverable_position(
                sink,
                source,
                input.shutdown,
                input.wake,
            )
        })
        .transpose()?;
    let inputs = Inputs {
        native_parameter_input: None,
        plugin_effect: None,
        device_insert_control: None,
        restoring_plugin_state: false,
        preparing_edit: false,
        power_on: None,
        running_power_off: None,
        hosted_move: None,
        reload_plugin_device: None,
        stopped_history: position.is_none(),
        predecessor: None,
        native: input.native,
        limits: input.limits.ok_or(SessionError::Invalid(
            "resident resource reservation unavailable",
        ))?,
        max_frames: input.max_frames,
        shutdown: input.shutdown,
        cancel: None,
        admission,
        current,
        legacy: input.legacy.to_vec(),
    };
    let result = (|| {
        let mut snapshot = inputs.prepare_with_gain(
            input.project,
            sink,
            CompileResources {
                media: input.media,
                table: input.table,
                transforms: input.transforms,
                waveforms: input.waveforms,
            },
            PrepareOptions {
                import_cancellation: match mode {
                    ImportPlayback::Samples { cancellation, .. } => Some(cancellation),
                    _ => None,
                },
                ..PrepareOptions::default()
            },
            context,
        )?;
        snapshot.source_origin = ResidentSourceOrigin::CanonicalCandidate;
        admit()?;
        if let Some(position) = position {
            inputs.publish_fenced_bounce(&mut snapshot, input.project, sink, context, position)?;
        } else if let ImportPlayback::Samples {
            audition: Some((track, start, timing)),
            ..
        } = mode
        {
            let (policy, section_loop) =
                inherited_runtime(sink, context, ResidentPublicationPolicy::InheritRuntime)?;
            let mut playback = playback_with_loop(&snapshot, section_loop)?;
            playback.arm_browser_audition(track, start, timing);
            let metadata = canonical_metadata(&snapshot, context);
            inputs.publish_tagged_playback(
                &mut snapshot,
                input.project,
                sink,
                metadata,
                policy,
                playback,
            )?;
        } else {
            inputs.publish(&mut snapshot, input.project, sink, context)?;
        }
        Ok(snapshot)
    })();
    if inputs.stopped_history {
        sink.finish_resident_effect_edit(context, result.is_ok());
    }
    result
}

/// Planning hint derived from the same owners as final publication admission.
/// This permits choosing file backing before allocating a whole decoded source.
pub(in crate::service) fn import_frame_allowance(
    session: &Session,
    sink: &dyn WorkerAudioSink,
    admission: sampler_export::Admission<'_>,
    current: Option<&Snapshot>,
) -> Result<u64, SessionError> {
    Ok(if session.source_plan_reservation().is_some() {
        // Plan before decoding against the same actual native/current/export
        // owners used by final admission, including original sampler banks.
        let native = sink.resident_admission();
        let current_view = current.map_or(DeviceResourceAdmission::default(), Snapshot::admission);
        let mut registered = admission.registered.to_vec();
        registered.push(current_view);
        registered.extend(native);
        sampler_export::Admission {
            registered: &registered,
            native: sink.native_sampler_hold(),
            ..admission
        }
        .append_original_frame_allowance(session)?
    } else {
        session
            .max_resident_frames()
            .saturating_sub(session.resident_frames())
    })
}

pub(in crate::service) fn import_file(
    session: &mut Session,
    path: PathBuf,
    destination: AudioBatchDestination,
    options: crate::import_batch::AudioImportOptions,
    resident: ResidentSinkContext<'_>,
    current: &mut Option<Snapshot>,
    decode: &mut super::truncated_import::ImportDecode,
) -> Result<Arc<PreparedRevision>, SessionError> {
    let ResidentSinkContext {
        context,
        sink,
        admission,
    } = resident;
    options.validate()?;
    if !options.overwrite
        && let AudioBatchDestination::Console(crate::import_batch::ConsoleDestination::Cell {
            track,
            scene,
        }) = destination
        && session.project().session_cell(track, scene).is_some()
    {
        return Err(SessionError::Invalid("session target cell is occupied"));
    }
    // An unchanged resident file needs no frame allowance, plan or decode; its
    // member shares the resident asset's PCM (see `import_reuse`).
    let reused = absolute_document_path(&path)
        .ok()
        .and_then(|absolute| session.unchanged_resident_import(&absolute));
    let prepared = if let Some(prepared) = reused {
        prepared
    } else {
        let allowance = import_frame_allowance(session, sink, admission, current.as_ref())?;
        if let Some(source) = decode.plan(session, &path, Some(allowance))? {
            let expected = session.project_arc();
            let mut accepted = None;
            let (_, prepared) = session.import_verified_batch_with(
                crate::verified_import::VerifiedBatchImport {
                    recording: None,
                    sources: vec![source],
                    destination,
                    expected: &expected,
                    previous: current.as_ref().map(|snapshot| snapshot.prepared.as_ref()),
                    options,
                },
                || Ok(()),
                |input, admit| {
                    let snapshot =
                        prepare_import(input, context, sink, admission, current.as_ref(), admit)?;
                    let prepared = Arc::clone(&snapshot.prepared);
                    accepted = Some(snapshot);
                    Ok(prepared)
                },
            )?;
            *current = accepted;
            return Ok(prepared);
        }
        let path = absolute_document_path(&path).map_err(SessionError::NativeAudio)?;
        decode.prepare_resident(session, path, allowance)?
    };
    let expected = session.project_arc();
    let mut accepted = None;
    let (_, prepared) = session.import_prepared_batch_with(
        crate::import_batch::PreparedBatchImport {
            recording: None,
            prepared: vec![prepared],
            destination,
            expected_project: &expected,
            previous: current.as_ref().map(|snapshot| snapshot.prepared.as_ref()),
            options,
        },
        || Ok(()),
        |input, admit| {
            let snapshot =
                prepare_import(input, context, sink, admission, current.as_ref(), admit)?;
            let prepared = Arc::clone(&snapshot.prepared);
            accepted = Some(snapshot);
            Ok(prepared)
        },
    )?;
    *current = accepted;
    Ok(prepared)
}

/// Decode found files for an in-place relink. Each is resampled with its asset's
/// saved conversion law; the session transaction then checks the saved metadata.
pub(in crate::service) fn decode_relinks(
    session: &Session,
    relinks: BTreeMap<hex_project::AssetId, PathBuf>,
    allowance: u64,
) -> Result<Vec<(hex_project::AssetId, PreparedImport)>, SessionError> {
    if session.audio_mode() != DocumentAudioMode::Resident {
        return Err(SessionError::Invalid(
            "relinking in place needs resident audio · reopen the project to relink",
        ));
    }
    let mut remaining = allowance;
    if remaining == 0 {
        return Err(SessionError::Invalid("resident audio frame limit reached"));
    }
    let mut prepared = Vec::new();
    prepared
        .try_reserve_exact(relinks.len())
        .map_err(|_| SessionError::Allocation)?;
    for (asset, path) in relinks {
        if session.shutdown.load(Ordering::Acquire) {
            return Err(SessionError::Invalid("relink cancelled"));
        }
        if remaining == 0 {
            return Err(SessionError::Invalid("resident audio frame limit reached"));
        }
        let capacity = usize::try_from(remaining)
            .map_err(|_| SessionError::Invalid("resident frame limit exceeds addressable range"))?;
        let metadata = session
            .project()
            .asset(asset)
            .ok_or(SessionError::Invalid("relinked media no longer exists"))?;
        let conversion = metadata.conversion_version();
        let path = absolute_document_path(&path).map_err(SessionError::NativeAudio)?;
        crate::service::missing_media::verify_relink_fingerprint(metadata, &path, || {
            session.shutdown.load(Ordering::Acquire)
        })
        .map_err(SessionError::NativeAudio)?;
        let decoded = crate::resident_import::decode_resident_import_with_frame_limit(
            path,
            capacity,
            &session.shutdown,
        )?;
        let max_output_frames =
            PreparedImport::playback_frame_allowance(decoded.audio(), conversion, capacity);
        let member = PreparedImport::convert(
            decoded,
            session.project().sample_rate(),
            ResampleLimits {
                max_source_frames: IMPORT_FRAME_LIMIT,
                max_output_frames,
            },
            conversion,
            &session.shutdown,
            |_, _| {},
        )?;
        remaining = remaining
            .checked_sub(member.retained_pcm_frames()?)
            .ok_or(SessionError::Invalid("resident audio frame limit reached"))?;
        prepared.push((asset, member));
    }
    Ok(prepared)
}

pub(in crate::service) struct DecodedDeviceRelinks {
    pub(in crate::service) paths: Vec<(hex_project::AssetId, PathBuf)>,
    pub(in crate::service) originals: Vec<(hex_project::AssetId, hex_media::DecodedAudio)>,
    pub(in crate::service) expected_facts:
        Vec<(hex_project::AssetId, hex_project::OriginalSourceFacts)>,
}

/// Decode and validate found original-rate files for in-place relinking of
/// offline device/sampler assets. Checks saved fingerprints, sample rates,
/// frame counts, and (when already retained from prior Undo) exact PCM frames.
pub(in crate::service) fn decode_device_relinks(
    session: &Session,
    relinks: BTreeMap<hex_project::AssetId, PathBuf>,
    allowance: u64,
) -> Result<DecodedDeviceRelinks, SessionError> {
    let mut remaining = allowance;
    let mut paths = Vec::new();
    let mut originals = Vec::new();
    let mut expected_facts = Vec::new();
    paths
        .try_reserve_exact(relinks.len())
        .map_err(|_| SessionError::Allocation)?;
    for (asset, path) in relinks {
        if session.shutdown.load(Ordering::Acquire) {
            return Err(SessionError::Invalid("relink cancelled"));
        }
        let metadata = session
            .project()
            .asset(asset)
            .ok_or(SessionError::Invalid("relinked media no longer exists"))?;
        if !session.project().asset_offline(asset) {
            return Err(SessionError::Invalid("only missing media can be relinked"));
        }
        let expected = metadata.original_source().ok_or(SessionError::Invalid(
            "device relink requires saved original source identity",
        ))?;
        let path = absolute_document_path(&path).map_err(SessionError::NativeAudio)?;
        crate::service::missing_media::verify_relink_fingerprint(metadata, &path, || {
            session.shutdown.load(Ordering::Acquire)
        })
        .map_err(SessionError::NativeAudio)?;
        let already_retained = session.native_assets.contains(asset);
        let decode_limit = if already_retained {
            usize::try_from(metadata.source_frames())
                .map_err(|_| {
                    SessionError::Invalid("resident frame limit exceeds addressable range")
                })?
                .min(IMPORT_FRAME_LIMIT)
        } else {
            if remaining == 0 {
                return Err(SessionError::Invalid("resident audio frame limit reached"));
            }
            usize::try_from(remaining)
                .map_err(|_| {
                    SessionError::Invalid("resident frame limit exceeds addressable range")
                })?
                .min(IMPORT_FRAME_LIMIT)
        };
        let decoded = crate::resident_import::decode_resident_import_with_frame_limit(
            path.clone(),
            decode_limit,
            &session.shutdown,
        )?;
        if decoded.sample_rate() != metadata.source_sample_rate()
            || u64::try_from(decoded.frames()).ok() != Some(metadata.source_frames())
        {
            return Err(SessionError::Invalid(
                "relinked media rate or frame count differs from project metadata",
            ));
        }
        if already_retained {
            let retained_facts = session
                .native_assets
                .original_source_facts_on_control(asset)?;
            let retained_frames = session
                .native_assets
                .source(asset)
                .and_then(|source| source.resident_frames());
            if retained_facts != expected || retained_frames != Some(decoded.audio().frames()) {
                return Err(SessionError::Invalid(
                    "original media content differs from saved source identity",
                ));
            }
        } else {
            let capacity = u64::try_from(decoded.audio().pcm_capacity_frames())
                .map_err(|_| SessionError::Invalid("resident pcm capacity exceeds frame range"))?;
            remaining = remaining
                .checked_sub(capacity)
                .ok_or(SessionError::Invalid("resident audio frame limit reached"))?;
            originals.push((asset, decoded));
            expected_facts.push((asset, expected));
        }
        paths.push((asset, path));
    }
    Ok(DecodedDeviceRelinks {
        paths,
        originals,
        expected_facts,
    })
}

pub(in crate::service) struct PartitionedRelinks {
    pub(in crate::service) clip: BTreeMap<hex_project::AssetId, PathBuf>,
    pub(in crate::service) device: BTreeMap<hex_project::AssetId, PathBuf>,
    pub(in crate::service) reference: BTreeMap<hex_project::AssetId, PathBuf>,
}

/// Partition incoming relinks into ordinary clip assets, device-original assets,
/// and reference-only assets.
pub(in crate::service) fn partition_relinks(
    project: &Project,
    relinks: BTreeMap<hex_project::AssetId, PathBuf>,
) -> Result<PartitionedRelinks, SessionError> {
    let mut clip = BTreeMap::new();
    let mut device = BTreeMap::new();
    let mut reference = BTreeMap::new();
    for (id, path) in relinks {
        let asset = project
            .asset(id)
            .ok_or(SessionError::Invalid("relinked media no longer exists"))?;
        if !project.asset_offline(id) {
            return Err(SessionError::Invalid("only missing media can be relinked"));
        }
        if asset.original_source().is_some() {
            device.insert(id, path);
        } else if crate::service::reference_audio::is_reference_only_asset(project, id) {
            reference.insert(id, path);
        } else {
            clip.insert(id, path);
        }
    }
    Ok(PartitionedRelinks {
        clip,
        device,
        reference,
    })
}

/// Validate found files for in-place relinking of offline reference-only assets.
pub(in crate::service) fn verify_reference_relinks(
    session: &Session,
    relinks: BTreeMap<hex_project::AssetId, PathBuf>,
) -> Result<Vec<(hex_project::AssetId, PathBuf)>, SessionError> {
    let mut paths = Vec::new();
    paths
        .try_reserve_exact(relinks.len())
        .map_err(|_| SessionError::Allocation)?;
    for (asset, path) in relinks {
        if session.shutdown.load(Ordering::Acquire) {
            return Err(SessionError::Invalid("relink cancelled"));
        }
        let metadata = session
            .project()
            .asset(asset)
            .ok_or(SessionError::Invalid("relinked media no longer exists"))?;
        let path = absolute_document_path(&path).map_err(SessionError::NativeAudio)?;
        crate::service::reference_audio::verify_reference_file(metadata, &path, || {
            session.shutdown.load(Ordering::Acquire)
        })
        .map_err(SessionError::NativeAudio)?;
        paths.push((asset, path));
    }
    Ok(paths)
}

/// Relink offline media through the resident native publication path.
pub(in crate::service) fn relink_files(
    session: &mut Session,
    relinks: BTreeMap<hex_project::AssetId, PathBuf>,
    context: hex_engine::AudioSourceContext,
    sink: &mut dyn WorkerAudioSink,
    admission: sampler_export::Admission<'_>,
    current: &mut Option<Snapshot>,
) -> Result<Arc<PreparedRevision>, SessionError> {
    let PartitionedRelinks {
        clip: clip_relinks,
        device: device_relinks,
        reference: reference_relinks,
    } = partition_relinks(session.project(), relinks)?;
    let mut last_revision = None;
    if !device_relinks.is_empty() {
        let allowance = if session.source_plan_reservation().is_some() {
            import_frame_allowance(session, sink, admission, current.as_ref())?
        } else {
            session.relink_frame_allowance(&device_relinks)?
        };
        let DecodedDeviceRelinks {
            paths,
            originals,
            expected_facts,
        } = decode_device_relinks(session, device_relinks, allowance)?;
        let command = Command::from(hex_project::ClipCommand::RelinkAssets(paths));
        let (_, snapshot) = session.execute_resident_command_with_verified_originals(
            command,
            originals,
            ResidentSinkContext {
                context,
                sink,
                admission,
            },
            current.as_ref(),
            |stage| {
                for (id, expected) in &expected_facts {
                    if stage.original_source_facts_on_control(*id)? != *expected {
                        return Err(SessionError::Invalid(
                            "original media content differs from saved source identity",
                        ));
                    }
                }
                Ok(())
            },
        )?;
        let prepared = Arc::clone(&snapshot.prepared);
        *current = Some(snapshot);
        last_revision = Some(prepared);
    }
    if !clip_relinks.is_empty() {
        let allowance = if session.source_plan_reservation().is_some() {
            // Registered native owners may still retain the original graph and PCM.
            import_frame_allowance(session, sink, admission, current.as_ref())?
        } else {
            session.relink_frame_allowance(&clip_relinks)?
        };
        let prepared = decode_relinks(session, clip_relinks, allowance)?;
        let expected = session.project_arc();
        let mut accepted = None;
        let revision = session.relink_offline_media_revision_using(
            prepared,
            &expected,
            current.as_ref().map(|snapshot| snapshot.prepared.as_ref()),
            || Ok(()),
            |input, admit| {
                let snapshot =
                    prepare_import(input, context, sink, admission, current.as_ref(), admit)?;
                let prepared = Arc::clone(&snapshot.prepared);
                accepted = Some(snapshot);
                Ok(prepared)
            },
        )?;
        *current = accepted;
        last_revision = Some(revision);
    }
    if !reference_relinks.is_empty() {
        let paths = verify_reference_relinks(session, reference_relinks)?;
        let command = Command::from(hex_project::ClipCommand::RelinkAssets(paths));
        let (_, snapshot) = session.execute_resident_command_with_originals(
            command,
            Vec::new(),
            ResidentSinkContext {
                context,
                sink,
                admission,
            },
            current.as_ref(),
        )?;
        let prepared = Arc::clone(&snapshot.prepared);
        *current = Some(snapshot);
        last_revision = Some(prepared);
    }
    last_revision.ok_or(SessionError::Invalid("relink must contain 1..4096 files"))
}
