//! Recovery request classification, currency validation, and status labels.
use super::*;

pub(super) fn clip_play_start(request: &Request) -> Option<ClipId> {
    let Request::Edit(command) = request else {
        return None;
    };
    match command.as_clip() {
        Some(ClipCommand::ResizeAudioClipView {
            clip,
            operation: AudioViewResizeOperation::PlayStart { .. },
        }) => Some(*clip),
        _ => None,
    }
}

pub(super) fn is_mixer_control_edit(request: &Request) -> bool {
    let Request::Edit(command) = request else {
        return false;
    };
    matches!(
        command.as_track(),
        Some(
            TrackCommand::Gain { .. }
                | TrackCommand::SetTrackGains { .. }
                | TrackCommand::MasterGain { .. }
                | TrackCommand::ReturnGain { .. }
                | TrackCommand::Balance { .. }
        )
    )
}

pub(super) fn is_track_switch_edit(request: &Request) -> bool {
    let Request::Edit(command) = request else {
        return false;
    };
    matches!(
        command.as_track(),
        Some(
            TrackCommand::ToggleSolo { .. }
                | TrackCommand::ToggleSoloTracks { .. }
                | TrackCommand::IsolateSoloTracks { .. }
                | TrackCommand::ClearAllSolos
                | TrackCommand::ToggleSoloLock { .. }
                | TrackCommand::ToggleSoloLockTracks { .. }
                | TrackCommand::ToggleMute(_)
                | TrackCommand::ToggleTracksMute(_)
                | TrackCommand::Mute { .. }
        )
    )
}

/// Exhaustively classifies whether a service request mutates/republishes the
/// resident playback graph (and therefore must recover degraded VST3 output
/// before submission) versus non-graph, control-only, or explicitly guarded
/// requests (`DeviceGesture`, `Save*`, `Open*`, `RestartAudio`, queries, etc.).
pub(in crate::editor) fn is_graph_republishing_edit(request: &Request) -> bool {
    if request.plans_background_import() {
        return false;
    }
    match request {
        // Core project edits, history, and clipboard mutations.
        Request::Edit(_)
        | Request::Undo
        | Request::Redo
        | Request::TakeBackSplit { .. }
        | Request::CutClips(_)
        | Request::CutTimeRange(_)
        | Request::PasteTimeRange { .. }
        | Request::PasteInPlace { .. }
        | Request::PasteTimeRangeInto(_)
        | Request::InsertTimeRange { .. }
        | Request::ReplaceClipSampleFile { .. }
        | Request::InsertProjectSample { .. }
        | Request::BindUnassignedNativeSource { .. }
        | Request::AppendSourceUtility { .. }
        | Request::RemoveSourceUtility { .. }
        | Request::MoveSourceUtility { .. }
        | Request::RebindNativeSource { .. }
        | Request::ChooseNativeSourceReceiver { .. }
        | Request::RenameRetainedSource { .. }
        | Request::DeleteRetainedSource { .. }
        | Request::CreateRetainedNativeSource { .. }
        | Request::PaintMidiClip(_)
        | Request::ReplaceDeviceModulation { .. }
        | Request::MoveTrackDevices { .. }
        | Request::ReorderDevices { .. }
        | Request::ReorderDevicesInSection { .. }
        | Request::ReorderTracks { .. }
        | Request::ReparentTracks { .. }
        | Request::EditArrangementSection { .. }
        | Request::MoveExistingClips { .. }
        | Request::DuplicateClips { .. }
        | Request::DuplicateAliasClips { .. }
        | Request::DuplicateSessionCell { .. }
        | Request::GroupClips { .. }
        | Request::GroupTimeRange { .. }
        | Request::NormalizeAudio { .. }
        | Request::GroupAudioEvents { .. }
        | Request::AppendChainPreset { .. }
        | Request::LoadPackagePreset { .. }
        | Request::LoadDevicePreset { .. }
        | Request::InsertBrowserInstrumentTrack { .. }
        | Request::InsertPluginEffect(_)
        | Request::InsertEffectBusDevice { .. }
        | Request::InsertNestedCatalogDevice { .. }
        | Request::DropBrowserDeviceOnArrangement { .. }
        | Request::CopyArrangementClipToConsoleTrack { .. }
        | Request::CommitMidiTake { .. }
        | Request::RecoverDeviceAutomationTake { .. }
        | Request::GainLane { .. }
        | Request::DeviceAutomation { .. }
        | Request::DeviceAutomationControl { .. }
        | Request::DropNativeDevice { .. }
        | Request::AddNativeDevice { .. }
        | Request::ReplaceNativeDevice { .. }
        | Request::LoadTrackCatalogDevice { .. }
        | Request::CompareDevice { .. }
        | Request::SamplerEdit(_)
        | Request::SetDeviceParameter { .. }
        | Request::Import(_)
        | Request::ImportReferenceTrack { .. }
        | Request::RecoverTruncatedImport(_)
        | Request::RelinkMedia(_)
        | Request::ImportDeviceAsset { .. }
        | Request::LoadFirstSampler { .. }
        | Request::AssignSampler { .. }
        | Request::ImportAudioBatch { .. }
        | Request::ImportToTrack { .. }
        | Request::ImportToTrackWithOverwrite { .. }
        | Request::ImportToNewTrack { .. }
        | Request::ImportToNewTrackWithGain { .. }
        | Request::ImportToSession { .. }
        | Request::ChangeProjectSampleRate { .. }
        | Request::BounceArrangement { .. }
        | Request::PasteBounce { .. }
        | Request::ConvertClip { .. }
        | Request::RemoveClipSilence { .. } => true,

        // Clipboard Copy is read-only; Cut/Paste/Duplicate mutate the graph.
        Request::DeviceClipboard { action, .. } => {
            !matches!(action, DeviceClipboardAction::Copy { .. })
        }
        Request::TrackClipboard { action, .. } => !matches!(action, TrackClipboardAction::Copy(_)),
        // Only Load mutates the project's tuning; other library ops are file-only.
        Request::TuningLibrary { operation, .. } => {
            matches!(operation, TuningLibraryOperation::Load { .. })
        }

        // Explicitly guarded live gestures, non-graph control/lifecycle requests,
        // read-only observations/copies, saves, opens, and offline exports.
        Request::DeviceGesture(_)
        | Request::TuningGesture(_)
        | Request::CopyTimeRange(_)
        | Request::CopyClips(_)
        | Request::SaveNew(_)
        | Request::CollectSamples(_)
        | Request::SaveVersion(_)
        | Request::SaveProjectAs { .. }
        | Request::SaveCommittedParameterCopy { .. }
        | Request::SaveCurrent
        | Request::SaveCurrentWithFormatUpgrade { .. }
        | Request::SaveDefaultTemplate
        | Request::ResetDefaultTemplate
        | Request::SetAutomationWriteStyle { .. }
        | Request::SaveDevicePreset { .. }
        | Request::SaveChainPreset { .. }
        | Request::SaveDeviceUnitPreset { .. }
        | Request::SaveDeviceUnitDefault { .. }
        | Request::SaveDeviceDefault { .. }
        | Request::SaveTrackDefault { .. }
        | Request::Open(_)
        | Request::OpenWith { .. }
        | Request::NewWithAudioMode { .. }
        | Request::OpenWithAudioMode { .. }
        | Request::RestartAudio { .. }
        | Request::RestartRecovery(_)
        | Request::RestorePlayback { .. }
        | Request::RepublishPausedPlayback
        | Request::RestoreStoppedPlayback
        | Request::ContinueStoppedPlaybackRestore
        | Request::ResidentArrangementSeek(_)
        | Request::PrepareTuningAudition { .. }
        | Request::PrepareLiveExpression { .. }
        | Request::PrepareComputerKeyboard { .. }
        | Request::PreparePausedInputMonitor { .. }
        | Request::TogglePluginEditor { .. }
        | Request::ReloadPlugin { .. }
        | Request::ContinuePluginEditor
        | Request::ContinueRetiringEditorReplay
        | Request::ContinuePluginEffect
        | Request::ContinueDeviceInsert
        | Request::ContinueRecovery
        | Request::ContinueSamplerEdit
        | Request::QueryPluginParameters(_)
        | Request::ContinuePluginParameters
        | Request::QueryPluginParameterConversion(_)
        | Request::ContinuePluginParameterConversion
        | Request::ContinuePluginStateRestore
        | Request::DeviceAutomationTake { .. }
        | Request::StartPluginEditorRecording { .. }
        | Request::StopPluginEditorRecording { .. }
        | Request::ContinuePluginEditorRecording { .. }
        | Request::QueryFailedPluginAutomation { .. }
        | Request::InspectSealedAutomationRecovery { .. }
        | Request::QueryDeviceAutomationCloseSafety { .. }
        | Request::PreparePluginEditorClose { .. }
        | Request::ArmNativeParameterRecording { .. }
        | Request::FlushAutomationPass { .. }
        | Request::FlushOwnerAutomation { .. }
        | Request::CommitAutomationPass { .. }
        | Request::ArmGainRecording { .. }
        | Request::Export(_)
        | Request::CollectBouncedSamples { .. }
        | Request::PreviewArrangementRange { .. }
        | Request::ExportRange { .. } => false,
    }
}

pub(super) fn deferred_graph_edit_waiting_status(request: &Request) -> &'static str {
    match request {
        Request::Edit(command) => match command.as_track() {
            Some(
                TrackCommand::ToggleSolo { .. }
                | TrackCommand::ToggleSoloTracks { .. }
                | TrackCommand::IsolateSoloTracks { .. }
                | TrackCommand::ClearAllSolos
                | TrackCommand::ToggleSoloLock { .. }
                | TrackCommand::ToggleSoloLockTracks { .. },
            ) => "restarting audio · solo will update when ready",
            Some(
                TrackCommand::ToggleMute(_)
                | TrackCommand::ToggleTracksMute(_)
                | TrackCommand::Mute { .. },
            ) => "restarting audio · mute will update when ready",
            Some(
                TrackCommand::ToggleProcessingBypass { .. }
                | TrackCommand::ToggleMainProcessingBypass,
            ) => "restarting audio · processing bypass will update when ready",
            Some(TrackCommand::ToggleMainMono) => {
                "restarting audio · main mono will update when ready"
            }
            _ => "restarting audio · edit will apply when ready",
        },
        Request::Undo => "restarting audio · undo will apply when ready",
        Request::Redo => "restarting audio · redo will apply when ready",
        _ => "restarting audio · edit will apply when ready",
    }
}

pub(super) fn deferred_graph_edit_applying_status(request: &Request) -> &'static str {
    match request {
        Request::Edit(command) => match command.as_track() {
            Some(
                TrackCommand::ToggleSolo { .. }
                | TrackCommand::ToggleSoloTracks { .. }
                | TrackCommand::IsolateSoloTracks { .. }
                | TrackCommand::ClearAllSolos
                | TrackCommand::ToggleSoloLock { .. }
                | TrackCommand::ToggleSoloLockTracks { .. },
            ) => "updating solo",
            Some(
                TrackCommand::ToggleMute(_)
                | TrackCommand::ToggleTracksMute(_)
                | TrackCommand::Mute { .. },
            ) => "updating mute",
            Some(
                TrackCommand::ToggleProcessingBypass { .. }
                | TrackCommand::ToggleMainProcessingBypass,
            ) => "updating processing bypass",
            Some(TrackCommand::ToggleMainMono) => "updating main mono",
            _ => "applying edit",
        },
        Request::Undo => "undoing",
        Request::Redo => "redoing",
        _ => "applying edit",
    }
}

pub(super) fn request_is_current_for_recovery(
    request: &Request,
    state: &ViewState,
    context: AudioSourceContext,
) -> bool {
    match request {
        Request::AppendChainPreset {
            project_generation,
            revision,
            track,
            ..
        } => {
            *project_generation == context.project_generation
                && *revision == context.editor_revision
                && state.project.track(*track).is_some()
        }
        Request::ReplaceClipSampleFile {
            project_generation,
            revision,
            ..
        }
        | Request::InsertProjectSample {
            project_generation,
            revision,
            ..
        }
        | Request::BindUnassignedNativeSource {
            project_generation,
            revision,
            ..
        }
        | Request::AppendSourceUtility {
            project_generation,
            revision,
            ..
        }
        | Request::RemoveSourceUtility {
            project_generation,
            revision,
            ..
        }
        | Request::MoveSourceUtility {
            project_generation,
            revision,
            ..
        }
        | Request::RebindNativeSource {
            project_generation,
            revision,
            ..
        }
        | Request::ChooseNativeSourceReceiver {
            project_generation,
            revision,
            ..
        }
        | Request::RenameRetainedSource {
            project_generation,
            revision,
            ..
        }
        | Request::DeleteRetainedSource {
            project_generation,
            revision,
            ..
        }
        | Request::CreateRetainedNativeSource {
            project_generation,
            revision,
            ..
        }
        | Request::ReplaceDeviceModulation {
            project_generation,
            revision,
            ..
        }
        | Request::DeviceClipboard {
            project_generation,
            revision,
            ..
        }
        | Request::MoveTrackDevices {
            project_generation,
            revision,
            ..
        }
        | Request::ReorderDevices {
            project_generation,
            revision,
            ..
        }
        | Request::ReorderDevicesInSection {
            project_generation,
            revision,
            ..
        }
        | Request::TrackClipboard {
            project_generation,
            revision,
            ..
        }
        | Request::ReorderTracks {
            project_generation,
            revision,
            ..
        }
        | Request::ReparentTracks {
            project_generation,
            revision,
            ..
        }
        | Request::EditArrangementSection {
            project_generation,
            revision,
            ..
        }
        | Request::MoveExistingClips {
            project_generation,
            revision,
            ..
        }
        | Request::DuplicateClips {
            project_generation,
            revision,
            ..
        }
        | Request::DuplicateAliasClips {
            project_generation,
            revision,
            ..
        }
        | Request::DuplicateSessionCell {
            project_generation,
            revision,
            ..
        }
        | Request::GroupClips {
            project_generation,
            revision,
            ..
        }
        | Request::GroupTimeRange {
            project_generation,
            revision,
            ..
        }
        | Request::NormalizeAudio {
            project_generation,
            revision,
            ..
        }
        | Request::GroupAudioEvents {
            project_generation,
            revision,
            ..
        }
        | Request::InsertBrowserInstrumentTrack {
            project_generation,
            revision,
            ..
        }
        | Request::InsertEffectBusDevice {
            project_generation,
            revision,
            ..
        }
        | Request::InsertNestedCatalogDevice {
            project_generation,
            revision,
            ..
        }
        | Request::DropBrowserDeviceOnArrangement {
            project_generation,
            revision,
            ..
        }
        | Request::CopyArrangementClipToConsoleTrack {
            project_generation,
            revision,
            ..
        }
        | Request::CommitMidiTake {
            project_generation,
            revision,
            ..
        }
        | Request::GainLane {
            project_generation,
            revision,
            ..
        }
        | Request::DeviceAutomation {
            project_generation,
            revision,
            ..
        }
        | Request::DeviceAutomationControl {
            project_generation,
            revision,
            ..
        }
        | Request::TuningLibrary {
            project_generation,
            revision,
            ..
        }
        | Request::DropNativeDevice {
            project_generation,
            revision,
            ..
        }
        | Request::LoadTrackCatalogDevice {
            project_generation,
            revision,
            ..
        }
        | Request::LoadFirstSampler {
            project_generation,
            revision,
            ..
        }
        | Request::ChangeProjectSampleRate {
            project_generation,
            revision,
            ..
        }
        | Request::BounceArrangement {
            project_generation,
            revision,
            ..
        }
        | Request::PasteBounce {
            project_generation,
            revision,
            ..
        }
        | Request::ConvertClip {
            project_generation,
            revision,
            ..
        }
        | Request::RemoveClipSilence {
            project_generation,
            revision,
            ..
        } => {
            (*project_generation, *revision)
                == (context.project_generation, context.editor_revision)
        }
        Request::PaintMidiClip(paint) => {
            (paint.project_generation, paint.revision)
                == (context.project_generation, context.editor_revision)
        }
        Request::InsertPluginEffect(insertion) => insertion.context == context,
        Request::RecoverDeviceAutomationTake {
            context: target, ..
        } => *target == context,
        Request::SamplerEdit(edit) => {
            let (project_generation, revision) = match edit {
                SamplerEdit::Parameter(edit) => (edit.project_generation, edit.revision),
                SamplerEdit::Slice(edit) => (edit.project_generation, edit.revision),
                SamplerEdit::LoopRegion(edit) => (edit.project_generation, edit.revision),
                SamplerEdit::Clear(edit) => (edit.project_generation, edit.revision),
                SamplerEdit::Replacement(edit) => (edit.project_generation, edit.revision),
                SamplerEdit::Midi(edit) => (edit.project_generation, edit.revision),
                SamplerEdit::History(edit) => (edit.project_generation, edit.revision),
            };
            (project_generation, revision) == (context.project_generation, context.editor_revision)
        }
        Request::AddNativeDevice { track, .. } => state.project.track(*track).is_some(),
        Request::Edit(command) => match command {
            Command::Device(device_cmd) => match device_cmd.as_ref() {
                DeviceCommand::RemoveDevice(device)
                | DeviceCommand::ToggleDeviceBypass { device } => {
                    state.project.device(*device).is_some()
                }
                DeviceCommand::SetDevicesBypass { devices, .. } => {
                    !devices.is_empty()
                        && devices
                            .iter()
                            .all(|device| state.project.device(*device).is_some())
                }
                _ => true,
            },
            Command::Track(track_cmd) => match track_cmd.as_ref() {
                TrackCommand::Gain { track, .. }
                | TrackCommand::Balance { track, .. }
                | TrackCommand::ToggleSolo { track, .. }
                | TrackCommand::ToggleSoloLock { track }
                | TrackCommand::ToggleProcessingBypass { track }
                | TrackCommand::ToggleMute(track)
                | TrackCommand::Mute { track, .. } => state.project.track(*track).is_some(),
                TrackCommand::ToggleMainProcessingBypass | TrackCommand::ToggleMainMono => true,
                TrackCommand::ToggleSoloTracks { tracks, .. }
                | TrackCommand::ToggleSoloLockTracks { tracks }
                | TrackCommand::IsolateSoloTracks { tracks }
                | TrackCommand::ToggleTracksMute(tracks) => tracks
                    .ids()
                    .iter()
                    .all(|track| state.project.track(*track).is_some()),
                TrackCommand::ClearAllSolos => true,
                TrackCommand::SetTrackGains { gains } => {
                    !gains.is_empty()
                        && gains
                            .iter()
                            .all(|(track, _)| state.project.track(*track).is_some())
                }
                TrackCommand::MasterGain { .. } => true,
                TrackCommand::ReturnGain { return_track, .. } => state
                    .project
                    .return_tracks()
                    .iter()
                    .any(|track| track.id() == *return_track),
                _ => true,
            },
            _ => true,
        },
        _ => true,
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[test]
fn chain_save_is_control_only_and_deferred_append_needs_the_same_project() {
    let (_service, state, track, device) =
        crate::editor::device_panel::tests::actor_native_effect_fixture(
            hex_devices::utility::UTILITY_TYPE_ID,
        );
    let context = AudioSourceContext {
        project_generation: 9,
        editor_revision: state.revision,
    };
    let path = std::path::PathBuf::from("chain.hexchain");
    let load = Request::AppendChainPreset {
        project_generation: 9,
        revision: state.revision,
        track,
        path: path.clone(),
    };
    let selected = hex_project::DeviceSelectionIds::new(&[
        device,
        state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id(),
    ])
    .unwrap();
    let save = Request::SaveChainPreset {
        project_generation: 9,
        revision: state.revision,
        track,
        path,
        selected,
    };
    assert!(!is_graph_republishing_edit(&save));
    assert!(is_graph_republishing_edit(&load));
    assert!(request_is_current_for_recovery(&load, &state, context));
    assert!(!request_is_current_for_recovery(
        &load,
        &state,
        AudioSourceContext {
            project_generation: 10,
            ..context
        }
    ));
    assert!(!request_is_current_for_recovery(
        &load,
        &state,
        AudioSourceContext {
            editor_revision: state.revision + 1,
            ..context
        }
    ));
}
