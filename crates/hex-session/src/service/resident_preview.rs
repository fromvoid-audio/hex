//! One worker-private audible overlay. Actual source/configuration/factory custody participates
//! in every control union; clip groups retain a bounded shared control identity.
use super::*;
use crate::device_gesture::{GesturePreparation, command_for_snapshot};
use hex_engine::native_device_resources::DeviceResourceAdmission;
pub(super) mod plugin_parameter;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Identity {
    Device(DevicePreviewIdentity),
    Tuning(TuningPreviewIdentity),
    Clip(clip_audition::Target),
}
pub(crate) struct Preview {
    pub(super) project: Arc<Project>,
    pub(super) snapshot: resident_audio::Snapshot,
    pub(super) identity: Identity,
}
impl Preview {
    /// A newer canonical preparation can supersede an overlay before rebase.
    pub(super) fn follows(&self, canonical: &resident_audio::Snapshot) -> bool {
        let overlay = self.snapshot.prepared_context;
        let canonical = canonical.prepared_context;
        overlay.project_generation == canonical.project_generation
            && overlay.editor_revision >= canonical.editor_revision
    }

    pub(super) fn device_identity(&self) -> Option<DevicePreviewIdentity> {
        match &self.identity {
            Identity::Device(id) => Some(*id),
            _ => None,
        }
    }
    pub(super) fn tuning_identity(&self) -> Option<TuningPreviewIdentity> {
        match &self.identity {
            Identity::Tuning(id) => Some(*id),
            _ => None,
        }
    }
    pub(super) fn clip_target(&self) -> Option<clip_audition::Target> {
        match &self.identity {
            Identity::Clip(target) => Some(target.clone()),
            _ => None,
        }
    }
    pub(super) fn clip_move_identity(&self) -> Option<ClipMovePreviewIdentity> {
        self.clip_target()?.move_identity()
    }
    pub(super) fn admission(&self) -> DeviceResourceAdmission<'_> {
        self.snapshot.admission()
    }
    /// Native accounting covers the resource/factory union and conservative
    /// input/control capture, including a retained clip selection. The shared
    /// Project remains in the existing bounded control-model/ViewState scope,
    /// not a claim of whole-model allocation provenance.
    pub(super) fn control_bytes(&self) -> Result<usize, String> {
        self.snapshot
            .inputs
            .capture_bytes()
            .map_err(|e| e.to_string())?
            .checked_add(std::mem::size_of::<Self>())
            .and_then(|bytes| {
                bytes.checked_add(match &self.identity {
                    Identity::Clip(target) => target.retained_bytes(),
                    _ => 0,
                })
            })
            .ok_or_else(|| "preview metadata overflow".into())
    }
}
impl Identity {
    pub(super) fn source_origin(&self) -> ResidentSourceOrigin {
        match self {
            Self::Device(_)
            | Self::Clip(
                clip_audition::Target::Automation(_) | clip_audition::Target::SamplerEdit(_),
            ) => ResidentSourceOrigin::DevicePreview,
            Self::Tuning(_) => ResidentSourceOrigin::TuningPreview,
            Self::Clip(clip_audition::Target::Move(_)) => ResidentSourceOrigin::ClipMovePreview,
            Self::Clip(clip_audition::Target::Stretch(_)) => {
                ResidentSourceOrigin::ClipStretchPreview
            }
            Self::Clip(clip_audition::Target::PlayStart(_)) => {
                ResidentSourceOrigin::ClipPlayStartPreview
            }
            Self::Clip(
                clip_audition::Target::Sample(_)
                | clip_audition::Target::File(_)
                | clip_audition::Target::Sampler(_),
            ) => ResidentSourceOrigin::ClipSamplePreview,
            Self::Clip(clip_audition::Target::Variation(_)) => {
                ResidentSourceOrigin::ClipVariationPreview
            }
            Self::Clip(clip_audition::Target::Gain(_)) => ResidentSourceOrigin::ClipGainPreview,
        }
    }
}
fn metadata(
    context: hex_engine::AudioSourceContext,
    identity: Option<Identity>,
    prepared: &PreparedRevision,
) -> ResidentPublicationMetadata {
    ResidentPublicationMetadata {
        source_origin: crate::service::ResidentSourceOrigin::Unknown,
        clip_preview: identity.as_ref().and_then(|id| match id {
            Identity::Clip(target) => target.move_identity(),
            _ => None,
        }),
        context,
        device_preview: identity.as_ref().and_then(|id| match id {
            Identity::Device(id) => Some(*id),
            _ => None,
        }),
        tuning_preview: identity.as_ref().and_then(|id| match id {
            Identity::Tuning(id) => Some(*id),
            _ => None,
        }),
        seek_request: None,
        stopped_restore: false,
        computer_keyboard_request: None,
        gain_recording_track: prepared.gain_recording_track(),
        requires_preroll: prepared.arrangement_seek_requires_preroll(),
    }
}
/// Borrowed canonical/preview owners, audio sink, and admission context shared
/// across resident preview preparation, commit, restore, and input publication.
pub(in crate::service) struct PreviewTarget<'a, 'b> {
    pub(in crate::service) current: &'a mut Option<resident_audio::Snapshot>,
    pub(in crate::service) preview: &'a mut Option<Preview>,
    pub(in crate::service) sink: &'a mut dyn WorkerAudioSink,
    pub(in crate::service) admission: sampler_export::Admission<'b>,
}

fn try_live_parameter_preview(
    session: &Session,
    draft: crate::device_gesture::GestureSnapshot,
    context: hex_engine::AudioSourceContext,
    target: &mut PreviewTarget<'_, '_>,
) -> bool {
    use crate::device_gesture::GestureTarget;
    use hex_lattice_contract::{ParameterId, ParameterValue};

    if target.preview.is_some() {
        return false;
    }
    let Some(canonical) = target
        .current
        .as_ref()
        .filter(|snapshot| snapshot.prepared_context == context)
    else {
        return false;
    };
    if draft.creation.is_some() || draft.track_gains.is_some() {
        return false;
    }
    if let ParameterValue::Float(value) = draft.value {
        let preview = match draft.target {
            GestureTarget::TrackGain { track } => {
                hex_engine::TrackGainPreview::prepare(&canonical.prepared, track, value)
            }
            GestureTarget::TrackBalance { track } => {
                hex_engine::TrackGainPreview::prepare_balance(&canonical.prepared, track, value)
            }
            _ => None,
        };
        if let Some(preview) = preview {
            return target.sink.resident_playing()
                && target
                    .sink
                    .set_track_gain_preview(context, draft.key, preview);
        }
    }
    let mut params = [(ParameterId::from_static(1), ParameterValue::Bool(false));
        hex_engine::MAX_TRANSIENT_BATCH];
    let (device, count) = match draft.target {
        GestureTarget::DeviceParameter { device, parameter } => {
            params[0] = (parameter, draft.value);
            (device, 1)
        }
        GestureTarget::DeviceParameterPair {
            device,
            first,
            second,
        } => {
            let Some(second_value) = draft.secondary_value else {
                return false;
            };
            params[0] = (first, draft.value);
            params[1] = (second, second_value);
            (device, 2)
        }
        GestureTarget::DeviceParameterSnapshot { device } => {
            let Some(snapshot) = draft.parameters else {
                return false;
            };
            let entries = snapshot.entries();
            if entries.is_empty() || entries.len() > hex_engine::MAX_TRANSIENT_BATCH {
                return false;
            }
            for (index, &(parameter, value)) in entries.iter().enumerate() {
                params[index] = (parameter, value);
            }
            (device, entries.len())
        }
        _ => return false,
    };
    let Ok(Some(batch)) = hex_engine::build_live_parameter_preview_batch(
        session.project(),
        Some(canonical.prepared.as_ref()),
        device,
        &params[..count],
    ) else {
        return false;
    };
    target
        .sink
        .set_live_parameter_preview(context, draft.key, batch)
}

/// The first creation preview installs the reserved node. While that exact
/// graph is active, only the three fields allowed by same_binding can move.
/// Always send all three so a coalesced update also restores earlier values.
fn live_creation_batch(
    draft: crate::device_gesture::GestureSnapshot,
    context: hex_engine::AudioSourceContext,
    target: &mut PreviewTarget<'_, '_>,
) -> Option<hex_engine::NativeTransientBatch> {
    use hex_devices::eq::NodeParameter::{Frequency, Gain, Q};

    let crate::device_gesture::GestureTarget::EqNodeCreation { device } = draft.target else {
        return None;
    };
    let overlay = target.preview.as_ref()?;
    let readiness = target.sink.resident_publication_readiness();
    if !matches!(readiness, ResidentPublicationReadiness::Applied { .. })
        || !preview_owner_unchanged(
            target.current.as_ref(),
            Some(overlay),
            context,
            draft.key,
            readiness,
        )
    {
        return None;
    }
    let node = draft.creation?.node;
    let parameter = |field| Some((node.id.parameter(field).ok()?, node.value(field)));
    hex_engine::build_live_parameter_preview_batch(
        &overlay.project,
        Some(&overlay.snapshot.prepared),
        device,
        &[parameter(Frequency)?, parameter(Gain)?, parameter(Q)?],
    )
    .ok()
    .flatten()
}

fn preview_device_draft(
    session: &Session,
    draft: crate::device_gesture::GestureSnapshot,
    context: hex_engine::AudioSourceContext,
    mut target: PreviewTarget<'_, '_>,
    phases: Option<&mut super::diagnostics::SectionPhases>,
) -> crate::device_gesture::PreparedGesture {
    if try_live_parameter_preview(session, draft, context, &mut target) {
        return Ok(None);
    }
    if target.preview.is_none()
        && (draft.target.track_gain_anchor().is_some()
            || matches!(
                draft.target,
                crate::device_gesture::GestureTarget::TrackBalance { .. }
            ))
        && target.sink.bound_recording_active()
    {
        // A linked fader or an output without live controls cannot audition the
        // change in place. Validate the draft and keep the take on its current
        // source. Release still applies the full edit as one history entry.
        session.stage_preview(command_for_snapshot(session, draft)?)?;
        return Ok(None);
    }
    if let Some(batch) = live_creation_batch(draft, context, &mut target)
        && let Some(overlay) = target.preview.as_mut()
    {
        // Stage before submission so a refused terminal can display the last
        // accepted position. The graph and publication identity stay fixed.
        let project = session.stage_preview(command_for_snapshot(session, draft)?)?;
        if target
            .sink
            .set_live_parameter_preview(context, draft.key, batch)
        {
            overlay.project = Arc::clone(&project);
            return Ok(Some((project, Arc::clone(&overlay.snapshot.prepared))));
        }
    }
    if target.preview.is_none() && target.sink.has_live_parameter_preview(draft.key) {
        target.sink.clear_live_parameter_preview(context, draft.key);
    }
    let identity = Identity::Device(DevicePreviewIdentity {
        project_generation: context.project_generation,
        canonical_revision: context.editor_revision,
        key: draft.key,
        sequence: draft.sequence,
    });
    prepare_preview(
        session,
        Edit::Command(command_for_snapshot(session, draft)?),
        identity,
        context,
        target,
        None,
        phases,
    )
}

pub(super) fn device_operation(
    session: &mut Session,
    operation: GesturePreparation,
    context: hex_engine::AudioSourceContext,
    target: PreviewTarget<'_, '_>,
) -> crate::device_gesture::PreparedGesture {
    observed_device_operation(session, operation, context, target, None)
}

pub(super) fn observed_device_operation(
    session: &mut Session,
    operation: GesturePreparation,
    context: hex_engine::AudioSourceContext,
    target: PreviewTarget<'_, '_>,
    phases: Option<&mut super::diagnostics::SectionPhases>,
) -> crate::device_gesture::PreparedGesture {
    match operation {
        GesturePreparation::Plugin(operation) => {
            plugin_parameter::operation(session, operation, context, target)
        }
        GesturePreparation::UnchangedPairPreview(draft) => {
            if preview_owner_unchanged(
                target.current.as_ref(),
                target.preview.as_ref(),
                context,
                draft.key,
                target.sink.resident_publication_readiness(),
            ) {
                return Ok(None);
            }
            preview_device_draft(session, draft, context, target, phases)
        }
        GesturePreparation::Preview(draft) => {
            preview_device_draft(session, draft, context, target, phases)
        }
        GesturePreparation::CommitRecordedEq(command) => {
            commit_preview(session, *command, context, target, phases)
        }
        GesturePreparation::Commit(draft) => commit_preview(
            session,
            command_for_snapshot(session, draft)?,
            context,
            target,
            phases,
        ),
        GesturePreparation::Restore(key) => {
            if target.preview.is_none()
                && key.is_some_and(|key| {
                    target.sink.clear_live_parameter_preview(context, key)
                        || target.sink.bound_recording_active()
                })
            {
                return Ok(None);
            }
            // With a structural preview the replacement retires its keyed
            // values at the cut. A refused restore must leave them audible.
            restore(session, context, target)
        }
    }
}

pub(super) fn tuning_operation(
    session: &mut Session,
    operation: crate::tuning_gesture::TuningPreparation,
    context: hex_engine::AudioSourceContext,
    target: PreviewTarget<'_, '_>,
) -> crate::device_gesture::PreparedGesture {
    use crate::tuning_gesture::TuningPreparation;
    match operation {
        TuningPreparation::Preview(draft) => prepare_preview(
            session,
            Edit::Command(Command::from(hex_project::TrackCommand::SetTuning(
                draft.tuning,
            ))),
            Identity::Tuning(TuningPreviewIdentity {
                project_generation: context.project_generation,
                canonical_revision: context.editor_revision,
                key: draft.key,
                sequence: draft.sequence,
            }),
            context,
            target,
            None,
            None,
        ),
        TuningPreparation::Commit(draft) => commit_preview(
            session,
            Command::from(hex_project::TrackCommand::SetTuning(draft.tuning)),
            context,
            target,
            None,
        ),
        TuningPreparation::Restore => {
            device_operation(session, GesturePreparation::Restore(None), context, target)
        }
    }
}

pub(super) fn restore(
    session: &Session,
    context: hex_engine::AudioSourceContext,
    target: PreviewTarget<'_, '_>,
) -> crate::device_gesture::PreparedGesture {
    let PreviewTarget {
        current,
        preview,
        sink,
        admission,
    } = target;
    let snapshot = current
        .as_mut()
        .ok_or(SessionError::Invalid("canonical playback unavailable"))?;
    let admission = with_preview(admission, preview.as_ref());
    if admission.preview.is_some_and(|overlay| {
        overlay.follows(snapshot) && overlay.snapshot.prepared.has_arrangement_foreign_programs()
    }) {
        *snapshot = session
            .restore_resident_preview_with_foreign_programs(snapshot, sink, admission, context)?;
    } else {
        let selected = snapshot.inputs.clone();
        session.publish_resident_runtime_inputs(
            snapshot,
            resident_audio::ResidentPublishContext {
                sink,
                admission,
                metadata: metadata(context, None, &snapshot.prepared),
                policy: ResidentPublicationPolicy::InheritRuntime,
            },
            selected,
            None,
        )?;
    }
    let prepared = Arc::clone(&snapshot.prepared);
    *preview = None;
    Ok(Some((session.project_arc(), prepared)))
}

pub(super) fn clip_audition(
    session: &Session,
    canonical_source: Option<&Arc<CanonicalAudioSourceSnapshot>>,
    target: clip_audition::Target,
    preview_target: PreviewTarget<'_, '_>,
    cancel: &Arc<AtomicBool>,
) -> crate::device_gesture::PreparedGesture {
    if let clip_audition::Target::Automation(lane) = &target
        && !device_automation_control::accepts_lane_target(
            session,
            lane.device,
            lane.target,
            lane.vst3_class,
        )
    {
        return Err(SessionError::Invalid(
            "automation preview target unavailable",
        ));
    }
    if session.audio_mode() == DocumentAudioMode::VerifiedStreaming
        && let clip_audition::Target::Move(move_target) = &target
    {
        let PreviewTarget {
            current,
            preview,
            sink,
            admission,
        } = preview_target;
        let canonical_source =
            canonical_source.ok_or(SessionError::Invalid("canonical audio source unavailable"))?;
        let canonical = current
            .as_mut()
            .ok_or(SessionError::Invalid("canonical playback unavailable"))?;
        let mut admission = with_preview(admission, preview.as_ref());
        let identity = Identity::Clip(target.clone());
        admission.runtime_bytes = admission
            .runtime_bytes
            .checked_add(
                canonical
                    .inputs
                    .capture_bytes()?
                    .checked_add(std::mem::size_of::<Preview>())
                    .and_then(|bytes| bytes.checked_add(target.retained_bytes()))
                    .ok_or(SessionError::Invalid("preview metadata overflow"))?,
            )
            .ok_or(SessionError::Invalid("preview metadata overflow"))?;
        let prepared_audition =
            verified_clip_move::PreparedVerifiedClipAudition::prepare_on_control(
                session,
                Arc::clone(canonical_source),
                move_target.clone(),
                canonical,
                sink,
                admission,
                cancel,
            )?;
        if !Arc::ptr_eq(prepared_audition.canonical(), canonical_source) {
            return Err(SessionError::Invalid("clip audition source changed"));
        }
        let (project, move_identity, mut snapshot) = prepared_audition.into_parts();
        session.publish_verified_clip_move_snapshot(
            &project,
            &mut snapshot,
            move_identity,
            resident_audio::ResidentSinkContext {
                context: move_identity.context,
                sink,
                admission,
            },
            canonical,
            cancel.as_ref(),
        )?;
        let prepared = Arc::clone(&snapshot.prepared);
        canonical.inputs = snapshot.inputs.clone();
        *preview = Some(Preview {
            project: Arc::clone(&project),
            snapshot,
            identity,
        });
        return Ok(Some((project, prepared)));
    }
    session
        .audio_transforms
        .with_preview_cancellation(cancel, || {
            prepare_preview(
                session,
                target.edit(),
                Identity::Clip(target.clone()),
                target.context(),
                preview_target,
                Some(cancel),
                None,
            )
        })
}

fn commit_preview(
    session: &mut Session,
    command: Command,
    context: hex_engine::AudioSourceContext,
    target: PreviewTarget<'_, '_>,
    phases: Option<&mut super::diagnostics::SectionPhases>,
) -> crate::device_gesture::PreparedGesture {
    let PreviewTarget {
        current,
        preview,
        sink,
        admission,
    } = target;
    let next = context
        .editor_revision
        .checked_add(1)
        .ok_or(SessionError::Invalid("preview revision exhausted"))?;
    let (_, snapshot) = session.command_resident_snapshot_timed(
        command,
        None,
        resident_audio::ResidentSinkContext {
            context: hex_engine::AudioSourceContext {
                editor_revision: next,
                ..context
            },
            sink,
            admission: with_preview(admission, preview.as_ref()),
        },
        current.as_ref(),
        phases,
    )?;
    let prepared = Arc::clone(&snapshot.prepared);
    *current = Some(snapshot);
    *preview = None;
    Ok(Some((session.project_arc(), prepared)))
}

pub(super) enum Edit {
    Command(Command),
    File(ArrangementFileAudition),
    Sampler(SamplerFileAudition),
    SamplerControl(SamplerAudition),
}

fn prepare_preview(
    session: &Session,
    edit: Edit,
    identity: Identity,
    context: hex_engine::AudioSourceContext,
    target: PreviewTarget<'_, '_>,
    cancel: Option<&AtomicBool>,
    phases: Option<&mut super::diagnostics::SectionPhases>,
) -> crate::device_gesture::PreparedGesture {
    let PreviewTarget {
        current,
        preview,
        sink,
        admission,
    } = target;
    let canonical = current
        .as_mut()
        .ok_or(SessionError::Invalid("canonical playback unavailable"))?;
    let mut admission = with_preview(admission, preview.as_ref());
    admission.runtime_bytes = admission
        .runtime_bytes
        .checked_add(
            canonical
                .inputs
                .capture_bytes()?
                .checked_add(std::mem::size_of::<Preview>())
                .and_then(|bytes| {
                    bytes.checked_add(match &identity {
                        Identity::Clip(target) => target.retained_bytes(),
                        _ => 0,
                    })
                })
                .ok_or(SessionError::Invalid("preview metadata overflow"))?,
        )
        .ok_or(SessionError::Invalid("preview metadata overflow"))?;
    let (project, snapshot) = session.prepare_resident_preview(
        edit,
        identity.clone(),
        resident_audio::ResidentSinkContext {
            context,
            sink,
            admission,
        },
        canonical,
        cancel,
        phases,
    )?;
    let prepared = Arc::clone(&snapshot.prepared);
    canonical.inputs = snapshot.inputs.clone();
    *preview = Some(Preview {
        project: Arc::clone(&project),
        snapshot,
        identity,
    });
    Ok(Some((project, prepared)))
}
/// Attach monitor inputs to the actual audible overlay, keeping canonical selection/version
/// synchronized only after acceptance. The selected target is visited as the candidate exactly
/// once; the canonical set is an additional real owner while an overlay is active.
pub(super) fn publish_inputs(
    session: &Session,
    target: PreviewTarget<'_, '_>,
    mut metadata: ResidentPublicationMetadata,
    policy: ResidentPublicationPolicy,
    selected: resident_audio::RuntimeInputs,
    required: Option<resident_audio::RequiredInput>,
) -> Result<Option<hex_engine::live_keyboard_runtime::ComputerKeyboardTuningHint>, SessionError> {
    let PreviewTarget {
        current,
        preview,
        sink,
        admission,
    } = target;
    let canonical = current
        .as_mut()
        .ok_or(SessionError::Invalid("native input source unavailable"))?;
    let Some(overlay) = preview.as_mut() else {
        return session.publish_resident_runtime_inputs(
            canonical,
            resident_audio::ResidentPublishContext {
                sink,
                admission,
                metadata,
                policy,
            },
            selected,
            required,
        );
    };
    let registered = admission
        .registered
        .iter()
        .copied()
        .chain(std::iter::once(canonical.admission()))
        .collect::<Vec<_>>();
    let runtime_bytes = admission
        .runtime_bytes
        .checked_add(overlay.control_bytes().map_err(SessionError::NativeAudio)?)
        .and_then(|bytes| bytes.checked_add(selected.capture_bytes().ok()?))
        .ok_or(SessionError::Invalid("preview input metadata overflow"))?;
    metadata.device_preview = overlay.device_identity();
    metadata.tuning_preview = overlay.tuning_identity();
    metadata.clip_preview = overlay.clip_move_identity();
    metadata.requires_preroll = overlay
        .snapshot
        .prepared
        .arrangement_seek_requires_preroll();
    metadata.gain_recording_track = overlay.snapshot.prepared.gain_recording_track();
    let (hint, accepted, submission) = session.prepare_resident_runtime_inputs(
        &overlay.snapshot,
        &overlay.project,
        resident_audio::ResidentPublishContext {
            sink,
            admission: sampler_export::Admission {
                registered: &registered,
                runtime_bytes,
                ..admission
            },
            metadata,
            policy,
        },
        selected,
        required,
    )?;
    drop(registered);
    overlay
        .snapshot
        .record_submission(metadata.context, submission);
    accepted.cancel_retired_from(&canonical.inputs);
    canonical.inputs = accepted.clone();
    overlay.snapshot.inputs = accepted;
    Ok(hint)
}
fn preview_owner_unchanged(
    current: Option<&resident_audio::Snapshot>,
    preview: Option<&Preview>,
    context: hex_engine::AudioSourceContext,
    key: crate::device_gesture::GestureKey,
    readiness: ResidentPublicationReadiness,
) -> bool {
    let (Some(canonical), Some(existing)) = (current, preview) else {
        return false;
    };
    if canonical.prepared_context != context || existing.snapshot.prepared_context != context {
        return false;
    }
    if existing.snapshot.inputs.version != canonical.inputs.version
        || !existing.snapshot.inputs.same_selection(&canonical.inputs)
    {
        return false;
    }
    let Some(identity) = existing.device_identity() else {
        return false;
    };
    if identity.project_generation != context.project_generation
        || identity.canonical_revision != context.editor_revision
        || identity.key != key
    {
        return false;
    }
    match (existing.snapshot.submission, readiness) {
        (None, ResidentPublicationReadiness::NoOutput) => true,
        (
            Some(submitted),
            ResidentPublicationReadiness::Applied {
                submission: live,
                publication_in_flight: false,
            },
        )
        | (
            Some(submitted),
            ResidentPublicationReadiness::Pending {
                submission: live, ..
            },
        ) => {
            live.output_identity == submitted.output_identity
                && live.audio_revision == submitted.audio_revision
                && live.source_context == Some(context)
        }
        _ => false,
    }
}

fn with_preview<'a>(
    admission: sampler_export::Admission<'a>,
    preview: Option<&'a Preview>,
) -> sampler_export::Admission<'a> {
    sampler_export::Admission {
        preview,
        runtime_bytes: admission.runtime_bytes.saturating_add(
            preview
                .map_or(Ok(0), Preview::control_bytes)
                .unwrap_or(usize::MAX),
        ),
        ..admission
    }
}
