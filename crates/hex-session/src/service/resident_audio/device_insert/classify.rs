//! Graph-edit classification and browser edit submission helpers.

use super::*;

pub(super) fn hosted_membership_operation(
    before: &Project,
    after: &Project,
) -> Option<GraphEditOperation> {
    fn adds_hosted_effect(before: &Project, after: &Project) -> bool {
        let vst3 = hex_lattice_contract::DeviceTypeId::from_static("hex.vst3");
        after
            .tracks()
            .iter()
            .flat_map(|track| track.devices().iter().chain(track.instrument()))
            .chain(
                after
                    .return_tracks()
                    .iter()
                    .flat_map(|track| track.devices()),
            )
            .chain(after.main_devices())
            .any(|effect| {
                effect.state().type_id() == vst3
                    && before
                        .device(effect.id())
                        .is_none_or(|old| old.state().type_id() != vst3)
            })
    }
    if adds_hosted_effect(before, after) {
        Some(GraphEditOperation::InsertDevice)
    } else if adds_hosted_effect(after, before) {
        Some(GraphEditOperation::RemoveDevice)
    } else {
        None
    }
}

/// Effect edits whose routing can stay bound to a take. The output must
/// still validate the exact predecessor, capture taps, latency and transport
/// before the staged edit may become the canonical project.
pub fn recording_effect_operation(
    project: &Project,
    command: &Command,
) -> Option<GraphEditOperation> {
    use hex_project::DeviceCommand;
    let (operation, devices) = match command.unwrap_auto_group_color().as_device()? {
        DeviceCommand::ToggleDeviceBypass { device }
        | DeviceCommand::SetDeviceBypass { device, .. } => (
            GraphEditOperation::PowerDevice,
            std::slice::from_ref(device),
        ),
        DeviceCommand::SetDevicesBypass { devices, .. } => {
            (GraphEditOperation::PowerDevice, devices.as_slice())
        }
        DeviceCommand::RemoveDevice(device) => (
            GraphEditOperation::RemoveDevice,
            std::slice::from_ref(device),
        ),
        DeviceCommand::RemoveDevices { selected, .. } => {
            (GraphEditOperation::RemoveDevice, selected.ids())
        }
        _ => return None,
    };
    (!devices.is_empty()
        && devices.iter().all(|&id| {
            project
                .device_location(id)
                .is_some_and(|location| location.class == hex_project::DeviceUnitClass::Effect)
        }))
    .then_some(operation)
}

pub(in crate::service) fn is_tempo_edit(command: &Command) -> bool {
    matches!(
        command.as_track(),
        Some(
            hex_project::TrackCommand::SetProjectTempo { .. }
                | hex_project::TrackCommand::SetTempoPoint { .. }
        )
    )
}

pub(in crate::service) fn graph_edit_operation(command: &Command) -> Option<GraphEditOperation> {
    catalog_graph_edit_operation(command, false)
}

/// An installed Resident graph can prepare fresh clipboard processors through
/// its native effect binding path. With no output, retain ordinary clipboard
/// preparation and publish the canonical source when an output opens.
pub(in crate::service) fn should_stage_resident_graph_edit(
    project: &Project,
    command: &Command,
    sink: &mut dyn WorkerAudioSink,
) -> bool {
    sink.confirms_device_inserts()
        && sink.resident_publication_readiness() != ResidentPublicationReadiness::NoOutput
        && (graph_edit_operation(command) == Some(GraphEditOperation::InsertDevice)
            || staged_resident_operation(project, command, false).is_some()
            || (sink.bound_recording_active()
                && recording_effect_operation(project, command).is_some()))
}

/// A range edit on a hosted instrument can remove or split a gate that is
/// still sounding. Commit the edit only after the callback installs its graph
/// so a refusal preserves the project and the original note owner.
pub(super) fn staged_resident_operation(
    project: &Project,
    command: &Command,
    proposal: bool,
) -> Option<Operation> {
    // Range activation must still stage held notes when a cut is too short.
    let cut = match command.as_clip() {
        Some(hex_project::ClipCommand::SplitWithoutShortPieces(inner)) => inner.as_ref(),
        _ => command,
    };
    if let Some(hex_project::ClipCommand::SetTimeRangeActive { range, .. }) =
        cut.unwrap_auto_group_color().unwrap_locked().as_clip()
        && range.tracks().iter().any(|id| {
            project
                .track(*id)
                .and_then(|track| track.instrument())
                .is_some_and(|device| {
                    device.state().type_id()
                        == hex_lattice_contract::DeviceTypeId::from_static("hex.vst3")
                })
        })
    {
        return Some(Operation::HostedClipRange);
    }
    resident_graph_edit_operation(command, proposal).map(Operation::Device)
}

pub(in crate::service) fn stages_main_power_off(
    project: &Project,
    command: &Command,
    sink: &mut dyn WorkerAudioSink,
) -> bool {
    sink.confirms_device_inserts()
        && sink.resident_publication_readiness() != ResidentPublicationReadiness::NoOutput
        && stopped_power::eligible(project, command)
        && project
            .main_devices()
            .first()
            .is_some_and(|device| !device.bypassed())
}

pub(in crate::service) fn running_main_power_on(
    project: &Project,
    command: &Command,
    context: hex_engine::AudioSourceContext,
    sink: &mut dyn WorkerAudioSink,
) -> Option<ResidentPowerOn> {
    if !sink.confirms_device_inserts() || !stopped_power::eligible(project, command) {
        return None;
    }
    let [device] = project.main_devices() else {
        return None;
    };
    let [track] = project.tracks() else {
        return None;
    };
    if !device.bypassed()
        || track.is_group()
        || track.parent_group().is_some()
        || track.clips().len() != 1
        || !track.midi_clips().is_empty()
        || !track.devices().is_empty()
        || track.instrument().is_some()
        || !track.sends().is_empty()
        || !project.return_tracks().is_empty()
        || project.has_gain_automation()
    {
        return None;
    }
    let device = device.id().value();
    let source = sink.running_resident_main_power_on(context, device)?;
    (source.context == context).then_some(ResidentPowerOn {
        device,
        interval: ResidentPowerOnInterval::Running {
            owner: hex_engine::ProcessorChainOwner::Main,
            source,
        },
    })
}

pub(in crate::service) fn running_return_power_on(
    project: &Project,
    command: &Command,
    context: hex_engine::AudioSourceContext,
    sink: &mut dyn WorkerAudioSink,
) -> Option<ResidentPowerOn> {
    if !sink.confirms_device_inserts() {
        return None;
    }
    let (owner, device) = stopped_power::running_return_power_on_target(project, command)?;
    let device = device.id().value();
    let source = sink.running_resident_return_power_on(context, owner, device)?;
    (source.context == context).then_some(ResidentPowerOn {
        device,
        interval: ResidentPowerOnInterval::Running { owner, source },
    })
}

pub(in crate::service) fn running_return_power_target(
    project: &Project,
    command: &Command,
    sink: &mut dyn WorkerAudioSink,
) -> Option<(hex_engine::ProcessorChainOwner, u64)> {
    if !sink.confirms_device_inserts() {
        return None;
    }
    let target = match command.as_device() {
        Some(
            hex_project::DeviceCommand::ToggleDeviceBypass { device }
            | hex_project::DeviceCommand::SetDeviceBypass {
                device,
                bypassed: true,
            },
        ) => *device,
        _ => return None,
    };
    let (owner, device) = super::super::audio_sink::sole_hosted_return(project)?;
    (device.id() == target && !device.bypassed() && sink.resident_playing())
        .then_some((owner, target.value()))
}

pub(in crate::service) struct StoppedHostedPower {
    pub(super) fence: ResidentFreshRuntimeFence,
    pub(super) power_on: Option<ResidentPowerOn>,
}

pub(in crate::service) fn stopped_hosted_power(
    project: &Project,
    command: &Command,
    context: hex_engine::AudioSourceContext,
    sink: &mut dyn WorkerAudioSink,
) -> Result<Option<StoppedHostedPower>, SessionError> {
    if !sink.confirms_device_inserts() {
        return Ok(None);
    }
    let (owner, device, fence) = if stopped_power::eligible(project, command) {
        let [device] = project.main_devices() else {
            return Ok(None);
        };
        (
            hex_engine::ProcessorChainOwner::Main,
            device,
            sink.stopped_resident_power_fence(context, device.id().value()),
        )
    } else {
        let Some((owner, device)) = stopped_power::return_power_on_target(project, command) else {
            return Ok(None);
        };
        (
            owner,
            device,
            sink.stopped_resident_return_power_on_fence(context, owner, device.id().value()),
        )
    };
    Ok(fence
        .map_err(SessionError::NativeAudio)?
        .map(|fence| StoppedHostedPower {
            fence,
            power_on: device.bypassed().then_some(ResidentPowerOn {
                device: device.id().value(),
                interval: ResidentPowerOnInterval::Stopped {
                    owner,
                    context,
                    fence,
                },
            }),
        }))
}

pub(in crate::service) fn resident_graph_edit_operation(
    command: &Command,
    controlled: bool,
) -> Option<GraphEditOperation> {
    use hex_project::{DeviceCommand, TrackCommand};
    match command {
        Command::Track(cmd) => match cmd.as_ref() {
            TrackCommand::WithAutoGroupColor(inner) => {
                resident_graph_edit_operation(inner, controlled)
            }
            TrackCommand::RemoveReturnTrack(_) => Some(GraphEditOperation::RemoveTrack),
            // Resident route edits share exact receipt custody; the catalog/Verified
            // dispatcher keeps its existing route publication path.
            TrackCommand::ReparentTracks { tracks, .. } if tracks.ids().len() == 1 => {
                Some(GraphEditOperation::MoveTrack)
            }
            _ => catalog_graph_edit_operation(command, controlled),
        },
        Command::Device(cmd)
            if matches!(
                cmd.as_ref(),
                DeviceCommand::PasteDevices { .. } | DeviceCommand::PasteDevicesInSection { .. }
            ) =>
        {
            Some(GraphEditOperation::InsertDevice)
        }
        Command::Routing(cmd)
            if matches!(
                cmd.as_ref(),
                hex_project::RoutingCommand::SetSidechain { .. }
            ) =>
        {
            Some(GraphEditOperation::RouteSidechain)
        }
        _ => catalog_graph_edit_operation(command, controlled),
    }
}

pub(super) fn catalog_graph_edit_operation(
    command: &Command,
    controlled: bool,
) -> Option<GraphEditOperation> {
    use hex_project::{DeviceCommand, TrackCommand};
    match command {
        Command::Device(cmd) => match cmd.as_ref() {
            DeviceCommand::InitializeDevice(initialization) => {
                catalog_graph_edit_operation(initialization.command(), controlled)
            }
            // The picker keeps the instrument's identity but uses the same exact
            // install fence as an insertion. Ordinary state edits retain their
            // existing publication and parameter semantics.
            DeviceCommand::ReplaceDeviceState { .. } if controlled => {
                Some(GraphEditOperation::InsertDevice)
            }
            DeviceCommand::InsertDevice { .. }
            | DeviceCommand::InsertDeviceInSection { .. }
            | DeviceCommand::InsertInstrument { .. }
            | DeviceCommand::LoadInstrument { .. }
            | DeviceCommand::InsertMainDevice { .. }
            | DeviceCommand::InsertReturnDevice { .. }
            | DeviceCommand::GroupDevices { .. }
            | DeviceCommand::InsertNestedDevice { .. } => Some(GraphEditOperation::InsertDevice),
            DeviceCommand::RemoveDevice(_)
            | DeviceCommand::RemoveDevices { .. }
            | DeviceCommand::RemoveInstrument { .. } => Some(GraphEditOperation::RemoveDevice),
            DeviceCommand::MoveDevice { .. }
            | DeviceCommand::ReparentDevice { .. }
            | DeviceCommand::MoveMainDevice { .. }
            | DeviceCommand::MoveReturnDevice { .. }
            | DeviceCommand::MoveTrackDevice { .. }
            | DeviceCommand::MoveTrackDevices { .. }
            | DeviceCommand::ReorderDevices { .. }
            | DeviceCommand::ReorderDevicesInSection { .. } => Some(GraphEditOperation::MoveDevice),
            _ => None,
        },
        Command::Track(cmd) => match cmd.as_ref() {
            TrackCommand::WithAutoGroupColor(inner) => {
                catalog_graph_edit_operation(inner, controlled)
            }
            TrackCommand::InsertTrackWithDevice { .. }
            | TrackCommand::InsertDrumPad { .. }
            | TrackCommand::InsertDefaultTrackWithDevice { .. }
            | TrackCommand::InsertDefaultTrackWithDeviceAndGain { .. } => {
                Some(GraphEditOperation::InsertDevice)
            }
            TrackCommand::RemoveTrack(_) | TrackCommand::RemoveTracks(_) => {
                Some(GraphEditOperation::RemoveTrack)
            }
            _ => None,
        },
        _ => None,
    }
}

pub(in crate::service) enum BrowserEdit {
    Pending(Box<Pending>),
    Applied(Created, Arc<PreparedRevision>),
    Unchanged,
}

impl BrowserEdit {
    fn from_pending(pending: Option<Pending>) -> Self {
        pending.map_or(Self::Unchanged, |pending| Self::Pending(Box::new(pending)))
    }
}

pub(in crate::service) struct BrowserEditRequest<'a> {
    pub(in crate::service) state: &'a ViewState,
    pub(in crate::service) project_generation: u64,
    pub(in crate::service) previous: Option<&'a PreparedRevision>,
    pub(in crate::service) events: &'a mut WorkerEvents,
    pub(in crate::service) resident: &'a mut Option<Snapshot>,
    pub(in crate::service) admission: sampler_export::Admission<'a>,
    pub(in crate::service) document_intent: u64,
    pub(in crate::service) proposal_control: Option<&'a Arc<PluginEffectControl>>,
}

/// Device drops that insert or move a device use the same install receipt as
/// explicit graph commands. Other browser actions and offline callers use
/// ordinary command preparation.
fn submit_browser_edit(
    session: &mut Session,
    command: Command,
    request: BrowserEditRequest<'_>,
) -> Result<BrowserEdit, SessionError> {
    let BrowserEditRequest {
        state,
        project_generation,
        previous,
        events,
        resident,
        admission,
        document_intent,
        proposal_control,
    } = request;
    let context = hex_engine::AudioSourceContext {
        project_generation,
        editor_revision: state.revision,
    };
    if matches!(
        catalog_graph_edit_operation(&command, proposal_control.is_some()),
        Some(GraphEditOperation::InsertDevice | GraphEditOperation::MoveDevice)
    ) && let Some(sink) = events.resident_audio()
    {
        if session.uses_ordinary_worker_publication_for_command(&command) || resident.is_some() {
            if sink.resident_publication_enabled()
                && sink.confirms_device_inserts()
                && sink.resident_publication_readiness() != ResidentPublicationReadiness::NoOutput
            {
                return session
                    .stage_resident_device_insert(
                        command,
                        ResidentDeviceInsertRequest {
                            context,
                            sink,
                            admission,
                            current: resident.as_ref(),
                            plugin: None,
                            proposal_control: proposal_control.map(Arc::as_ref),
                            document_intent,
                        },
                    )
                    .map(BrowserEdit::from_pending);
            }
        } else if session.audio_mode() == DocumentAudioMode::VerifiedStreaming
            && sink.confirms_verified_device_inserts()
        {
            return session
                .stage_verified_graph_edit(
                    command,
                    VerifiedGraphEditRequest {
                        state,
                        previous,
                        sink,
                        document_intent,
                        gesture: None,
                        proposal_control: proposal_control.cloned(),
                    },
                )
                .map(BrowserEdit::from_pending);
        }
    }
    // The synchronous fallback has no cancellable audio receipt. Its commit
    // and cancellation race at admission, before it changes the project.
    if proposal_control.is_some_and(|control| !control.begin_commit()) {
        return Err(SessionError::Invalid("device insertion was cancelled"));
    }
    let (created, prepared) = super::execute_command(
        session,
        command,
        previous,
        hex_engine::AudioSourceContext {
            editor_revision: context.editor_revision.saturating_add(1),
            ..context
        },
        events,
        resident,
        admission,
    )?;
    Ok(BrowserEdit::Applied(created, prepared))
}

/// Same as [`submit_browser_edit`], staging any verified default-unit original
/// audio files atomically with the canonical edit and audio publication.
pub(in crate::service) fn submit_browser_edit_with_originals(
    session: &mut Session,
    command: Command,
    originals: Vec<(hex_project::AssetId, hex_media::DecodedAudio)>,
    request: BrowserEditRequest<'_>,
) -> Result<BrowserEdit, SessionError> {
    let mut originals = originals;
    session.append_track_originals(&command, &mut originals)?;
    if originals.is_empty() {
        return submit_browser_edit(session, command, request);
    }
    let BrowserEditRequest {
        state,
        project_generation,
        previous,
        events,
        resident,
        admission,
        document_intent: _,
        proposal_control,
    } = request;
    if proposal_control.is_some_and(|control| !control.begin_commit()) {
        return Err(SessionError::Invalid("device insertion was cancelled"));
    }
    let (created, prepared) = super::execute_command_with_originals(
        session,
        command,
        originals,
        previous,
        hex_engine::AudioSourceContext {
            project_generation,
            editor_revision: state.revision.saturating_add(1),
        },
        ResidentWorkerContext { events, admission },
        resident,
    )?;
    Ok(BrowserEdit::Applied(created, prepared))
}
