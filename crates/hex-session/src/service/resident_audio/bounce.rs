//! Synchronous isolated source render followed by one reserved ordinary conversion transaction.
use super::*;
use crate::service::{RequestCancellation, plugin_state_save};

pub(in crate::service) fn bounce_clip(
    session: &mut Session,
    clip: hex_project::ClipId,
    directory: &Path,
    context: hex_engine::AudioSourceContext,
    sink: &mut dyn WorkerAudioSink,
    admission: sampler_export::Admission<'_>,
    current: &mut Option<Snapshot>,
) -> Result<(Created, Arc<PreparedRevision>), String> {
    let sink = std::cell::RefCell::new(sink);
    let (created, snapshot) = session.bounce_midi_clip_using(
        clip,
        directory,
        |session, project| {
            let mut sink = sink
                .try_borrow_mut()
                .map_err(|_| "bounce sink already borrowed")?;
            let inputs = session
                .resident_seek_inputs(admission, current.as_ref(), None)
                .map_err(|e| e.to_string())?;
            let media = session.media_bank();
            let empty_waveforms = std::cell::RefCell::new(BTreeMap::new());
            let mut isolated = inputs
                .prepare_with_gain(
                    project,
                    &mut **sink,
                    CompileResources {
                        media: &media,
                        table: session.sine_table(),
                        transforms: &session.audio_transforms,
                        waveforms: &empty_waveforms,
                    },
                    PrepareOptions {
                        is_offline_bounce: true,
                        ..PrepareOptions::default()
                    },
                    context,
                )
                .map_err(|e| e.to_string())?;
            // Offline conversion is authored synthesis only. No monitor selection is attached.
            isolated.inputs = RuntimeInputs::default();
            let runtime =
                hex_engine::SessionPlayback::linear_export_runtime_allowance(&isolated.prepared)
                    .map_err(|e| e.to_string())?
                    .checked_add(
                        hex_export::control_storage_allowance(None).map_err(|e| e.to_string())?,
                    )
                    .and_then(|bytes| {
                        bytes.checked_add(sink.native_sampler_hold().construction_bytes)
                    })
                    .ok_or("bounce runtime allowance overflow")?;
            // A conservative future decode allocation, not an identity/provenance claim.
            // The isolated runtime actually dies before decode; final actual media admission
            // still checks all real source/clip owners before the reserved conversion commit.
            let decoded = session
                .project()
                .midi_bounce_range(clip)
                .map_err(|e| e.to_string())?
                .1;
            let decoded_bytes = usize::try_from(decoded)
                .ok()
                .and_then(|frames| frames.checked_mul(std::mem::size_of::<hex_engine::Frame>()))
                .ok_or("bounce decode allowance overflow")?;
            inputs
                .admit(
                    &isolated.resources,
                    Some(&isolated.prepared),
                    &sink.resident_admission(),
                    runtime,
                    decoded_bytes,
                )
                .map_err(|e| e.to_string())?;
            Ok(isolated)
        },
        |path, isolated, start, frames, gain| {
            hex_export::render_bounce_new_with_device_resources(
                path,
                isolated.prepared,
                &isolated.resources,
                start,
                frames,
                gain,
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
            // The isolated runtime and all captured resources drop here, before decode/import.
        },
        |session, prepared, track, start| {
            session
                .import_prepared_audio_clip_with(
                    crate::session_import::PreparedAudioClipImport {
                        prepared,
                        track,
                        start,
                        previous: current.as_ref().map(|s| s.prepared.as_ref()),
                        overwrite: false,
                        bounce: Some(clip),
                    },
                    |input| {
                        let mut sink = sink
                            .try_borrow_mut()
                            .map_err(|_| SessionError::Invalid("bounce sink already borrowed"))?;
                        prepare_import(
                            input,
                            context,
                            &mut **sink,
                            admission,
                            current.as_ref(),
                            &mut || Ok(()),
                        )
                    },
                )
                .map_err(|e| e.to_string())
        },
    )?;
    let prepared = Arc::clone(&snapshot.prepared);
    *current = Some(snapshot);
    Ok((created, prepared))
}

/// Borrowed worker/control inputs for [`bounce_arrangement`].
pub(in crate::service) struct ResidentBounceContext<'a> {
    pub(in crate::service) target: hex_project::BounceTarget,
    pub(in crate::service) in_place: bool,
    pub(in crate::service) adoption: hex_project::BounceAdoption,
    pub(in crate::service) directory: &'a Path,
    pub(in crate::service) control: &'a hex_export::ExportControl,
    pub(in crate::service) cancellation: &'a RequestCancellation,
    pub(in crate::service) context: hex_engine::AudioSourceContext,
    pub(in crate::service) admission: sampler_export::Admission<'a>,
    pub(in crate::service) auto_color_group_tracks: bool,
}

/// Selected-track bounce through existing resident admission and final import
/// publication. The isolated render has no monitor/control inputs and dies before
/// decode. Earlier decoded outputs remain covered by conservative construction bytes.
pub(in crate::service) fn bounce_arrangement(
    session: &mut Session,
    bounce: ResidentBounceContext<'_>,
    sink: &mut dyn WorkerAudioSink,
    current: &mut Option<Snapshot>,
) -> Result<(Created, Arc<PreparedRevision>), String> {
    let ResidentBounceContext {
        target,
        in_place,
        adoption,
        directory,
        control,
        cancellation,
        context,
        admission,
        auto_color_group_tracks,
    } = bounce;
    session
        .project()
        .validate_bounce_adoption(&target, in_place, adoption)
        .map_err(|e| e.to_string())?;
    let replaces_devices = target.bakes_devices(in_place);
    // Fence the applied source only for adoption, never during the render, so
    // transport stays free. Outgoing voices the baked PCM now represents are
    // never inherited; surviving live MIDI/audition inputs rebind cleanly while
    // inputs bound to baked instruments retire on publication. Command-B
    // retains original ownership.
    let fence = replaces_devices.then_some(hex_engine::AudioSourceContext {
        editor_revision: context.editor_revision.saturating_sub(1),
        ..context
    });
    let streamed = sink.streamed_bouncer();
    // Account for live/retired audio-thread owners and staging headroom so
    // parallel workers spill to verified streamed sources before final adoption
    // can hit the resident frame or peak-construction ceiling.
    let resident_frame_budget = session.source_plan_reservation().is_some().then(|| {
        import_frame_allowance(session, sink, admission, current.as_ref())
            .unwrap_or(0)
            .saturating_sub(MAX_PER_ITEM_RENDER_STAGING_FRAMES)
    });
    let preparation = ResidentBouncePreparation {
        control,
        cancellation,
        context,
        admission,
    };
    let sink = std::cell::RefCell::new(sink);
    let captured = target.clone();
    let result = session.bounce_arrangement_parallel_with_spec(
        crate::arrangement_bounce::ParallelBounceSpec {
            target,
            in_place,
            directory,
            control,
            resident_frame_budget,
        },
        |session, project, _, retained_resident_frames, in_flight_bytes| {
            let mut sink = sink.try_borrow_mut().map_err(|_| {
                crate::arrangement_bounce::PrepareBounceError::Fatal(
                    "bounce sink already borrowed".into(),
                )
            })?;
            preparation.prepare(
                session,
                project,
                &mut **sink,
                current.as_ref(),
                retained_resident_frames,
                in_flight_bytes,
            )
        },
        |path, runtime, _, item, tails, control| {
            render_resident_item(path, runtime, item, tails, control, streamed)
        },
        |session, prepared, files| {
            session
                .adopt_arrangement_bounce_with(
                    crate::arrangement_bounce::BounceAdoptionInput {
                        target: captured,
                        in_place,
                        adoption,
                        files,
                        prepared,
                        previous: current.as_ref().map(|s| s.prepared.as_ref()),
                        auto_color_group_tracks,
                    },
                    |input| {
                        let mut sink = sink
                            .try_borrow_mut()
                            .map_err(|_| SessionError::Invalid("bounce sink already borrowed"))?;
                        prepare_bounce_import(
                            input,
                            context,
                            &mut **sink,
                            admission,
                            current.as_ref(),
                            fence,
                            &mut || {
                                control.seal_prepared_adoption().map_err(|_| {
                                    SessionError::Invalid("bounce cancelled before adoption")
                                })
                            },
                        )
                    },
                )
                .map_err(|e| e.to_string())
        },
    );
    if result.is_err() && fence.is_some() {
        sink.try_borrow_mut()
            .map_err(|_| "bounce cancellation sink already borrowed")?
            .cancel_section_edit();
    }
    let (created, snapshot) = result?;
    let prepared = Arc::clone(&snapshot.prepared);
    *current = Some(snapshot);
    Ok((created, prepared))
}

// Streaming float32 bounce caps per-item render staging RAM at 2 MiB
// (262,144 stereo float32 frames; longer bounces stream directly to disk).
const MAX_PER_ITEM_RENDER_STAGING_FRAMES: u64 = 262_144;
const MAX_PER_ITEM_RENDER_STAGING_BYTES: usize =
    MAX_PER_ITEM_RENDER_STAGING_FRAMES as usize * std::mem::size_of::<hex_engine::Frame>();
type ResidentBounceItem = (
    Snapshot,
    BTreeMap<hex_project::AssetId, crate::VerifiedAudioFile>,
    Option<Box<dyn OfflineBounceSource>>,
);

pub(in crate::service) struct ResidentBouncePreparation<'a> {
    pub(in crate::service) control: &'a hex_export::ExportControl,
    pub(in crate::service) cancellation: &'a RequestCancellation,
    pub(in crate::service) context: hex_engine::AudioSourceContext,
    pub(in crate::service) admission: sampler_export::Admission<'a>,
}

impl ResidentBouncePreparation<'_> {
    fn prepare(
        &self,
        session: &Session,
        project: &hex_project::Project,
        sink: &mut dyn WorkerAudioSink,
        current: Option<&Snapshot>,
        retained_resident_frames: u64,
        in_flight_bytes: usize,
    ) -> Result<
        crate::arrangement_bounce::PreparedBounceWork<ResidentBounceItem>,
        crate::arrangement_bounce::PrepareBounceError,
    > {
        use crate::arrangement_bounce::{PrepareBounceError, PreparedBounceWork};
        let Self {
            control,
            cancellation,
            context,
            admission,
        } = *self;
        let inputs = session
            .resident_seek_inputs(admission, current, None)
            .map_err(|e| PrepareBounceError::Fatal(e.to_string()))?;
        let empty_waveforms = std::cell::RefCell::new(BTreeMap::new());
        let effect_input = |project| ResidentEffectPreparation {
            import_cancellation: None,
            project,
            context,
            restoring_plugin_state: false,
            preparing_edit: false,
            power_on: None,
            running_power_off: None,
            hosted_move: None,
            reload_plugin_device: None,
        };
        let captured = plugin_state_save::project_for_bounce_with_capture(
            session.project(),
            &effect_input(project),
            cancellation,
            sink,
        )
        .map_err(PrepareBounceError::Fatal)?;
        let project = captured.as_ref().unwrap_or(project);
        let mut offline = sink
            .prepare_offline_bounce(effect_input(project), control)
            .map_err(|error| {
                if error.contains("limit reached") || error.contains("storage unavailable") {
                    PrepareBounceError::Backpressure(error)
                } else {
                    PrepareBounceError::Fatal(error)
                }
            })?;
        let media = session.media_bank();
        let mut isolated = inputs
            .prepare_with_gain(
                project,
                sink,
                CompileResources {
                    media: &media,
                    table: session.sine_table(),
                    transforms: &session.audio_transforms,
                    waveforms: &empty_waveforms,
                },
                PrepareOptions {
                    offline: offline.as_deref(),
                    is_offline_bounce: true,
                    ..PrepareOptions::default()
                },
                context,
            )
            .map_err(|error| {
                if matches!(
                    error,
                    SessionError::NativeResource(
                        hex_engine::native_device_resources::ResourcePreparationError::Storage(
                            hex_engine::AudioStorageError::ReservationExceeded
                        )
                    )
                ) {
                    PrepareBounceError::Backpressure(error.to_string())
                } else {
                    PrepareBounceError::Fatal(error.to_string())
                }
            })?;
        isolated.inputs = RuntimeInputs::default();
        if let Some(owner) = offline.as_mut() {
            owner
                .finalize_on_control(&isolated.prepared, control)
                .map_err(PrepareBounceError::Fatal)?;
        }

        let item_runtime =
            hex_engine::SessionPlayback::linear_export_runtime_allowance(&isolated.prepared)
                .map_err(|e| PrepareBounceError::Fatal(e.to_string()))?
                .checked_add(
                    hex_export::control_storage_allowance(None)
                        .map_err(|e| PrepareBounceError::Fatal(e.to_string()))?,
                )
                .and_then(|n| n.checked_add(sink.native_sampler_hold().construction_bytes))
                .and_then(|n| {
                    n.checked_add(
                        offline
                            .as_ref()
                            .map_or(0, |owner| owner.retained_data_bytes()),
                    )
                })
                .ok_or_else(|| {
                    PrepareBounceError::Fatal("bounce runtime allowance overflows".into())
                })?;
        let runtime = in_flight_bytes.checked_add(item_runtime).ok_or_else(|| {
            PrepareBounceError::Backpressure("bounce runtime allowance overflows".into())
        })?;
        let retained_resident_bytes = usize::try_from(retained_resident_frames)
            .ok()
            .and_then(|n| n.checked_mul(std::mem::size_of::<hex_engine::Frame>()))
            .ok_or_else(|| {
                PrepareBounceError::Fatal("bounce construction allowance overflows".into())
            })?;
        let construction = retained_resident_bytes
            .checked_add(MAX_PER_ITEM_RENDER_STAGING_BYTES)
            .ok_or_else(|| {
                PrepareBounceError::Fatal("bounce construction allowance overflows".into())
            })?;
        inputs
            .admit_with_requirements(
                &isolated.resources,
                Some(&isolated.prepared),
                &sink.resident_admission(),
                runtime,
                construction,
                isolated.file_requirements(),
            )
            .map_err(|error| {
                if matches!(
                    error,
                    SessionError::NativeResource(
                        hex_engine::native_device_resources::ResourcePreparationError::Storage(
                            hex_engine::AudioStorageError::ReservationExceeded
                        )
                    )
                ) {
                    PrepareBounceError::Backpressure(error.to_string())
                } else {
                    PrepareBounceError::Fatal(error.to_string())
                }
            })?;
        let files = crate::arrangement_bounce::streamed::BounceRevision::capture(
            Arc::clone(&isolated.prepared),
            &session.verified_sources,
        )
        .files;
        Ok(PreparedBounceWork {
            runtime: (isolated, files, offline),
            runtime_bytes: item_runtime,
        })
    }
}

fn render_resident_item(
    path: &Path,
    (isolated, files, mut offline): ResidentBounceItem,
    item: &hex_project::BounceTrack,
    tails: bool,
    control: &hex_export::ExportControl,
    streamed: Option<crate::arrangement_bounce::StreamedBouncer>,
) -> Result<u64, String> {
    crate::arrangement_bounce::streamed::render_item(
        crate::arrangement_bounce::streamed::BounceRenderInput {
            path,
            revision: crate::arrangement_bounce::streamed::BounceRevision {
                prepared: isolated.prepared,
                files,
                file_sources: isolated.file_sources,
            },
            isolated_project: None,
            resources: Some(&isolated.resources),
            start: item.start,
            frames: item.end - item.start,
            include_tails: tails,
            control,
            bouncer: streamed,
        },
        offline
            .as_deref_mut()
            .map(|source| source as &mut dyn hex_export::ForeignBounceRenderer),
    )
}

pub(in crate::service) fn collect_samples(
    session: &Session,
    spec: crate::arrangement_bounce::SampleCollection<'_>,
    preparation: ResidentBouncePreparation<'_>,
    sink: &mut dyn WorkerAudioSink,
    current: Option<&Snapshot>,
) -> Result<usize, String> {
    let streamed = sink.streamed_bouncer();
    session.render_sample_collection(
        spec,
        || preparation.cancellation.is_cancelled(),
        |project| preparation.prepare(session, project, sink, current, 0, 0),
        |path, runtime, _, item, tails, control| {
            render_resident_item(path, runtime, item, tails, control, streamed)
        },
    )
}

/// Undo and Redo of in-place bakes have the same live-voice replacement boundary;
/// surviving live MIDI/audition inputs rebind cleanly while invalidated inputs
/// retire on publication.
pub(in crate::service) fn bounce_history(
    session: &mut Session,
    redo: bool,
    context: hex_engine::AudioSourceContext,
    sink: &mut dyn WorkerAudioSink,
    admission: sampler_export::Admission<'_>,
    current: &mut Option<Snapshot>,
    prefence: Option<crate::service::stopped_arrangement::Prefence>,
) -> Result<Option<Arc<PreparedRevision>>, SessionError> {
    let position = crate::service::stopped_arrangement::acquire_position(
        sink,
        hex_engine::AudioSourceContext {
            editor_revision: context.editor_revision.saturating_sub(1),
            ..context
        },
        &session.shutdown,
        &session.wake_signal,
        None,
        true,
        prefence,
    )?;
    match session.bounce_history_snapshot(
        redo,
        position,
        context,
        sink,
        admission,
        current.as_ref(),
    ) {
        Ok(Some((_, snapshot))) => {
            let prepared = Arc::clone(&snapshot.prepared);
            *current = Some(snapshot);
            Ok(Some(prepared))
        }
        Ok(None) => {
            sink.cancel_section_edit();
            Ok(None)
        }
        Err(error) => {
            sink.cancel_section_edit();
            Err(error)
        }
    }
}
