//! Worker request deferral, recovery classification, and bounded export-event flushing.
use super::*;

/// Control lanes that still need worker polls (#4574): a resident seek
/// awaiting its result or completion delivery, or an admitted export.
pub(super) fn control_lanes_pending(
    seek: Option<&resident_seek::Lane>,
    export: &ExportLane,
) -> bool {
    seek.is_some_and(resident_seek::Lane::pending) || export.pending()
}

pub(in crate::service) fn is_track_switch(command: &Command) -> bool {
    use hex_project::TrackCommand;
    matches!(
        command.as_track(),
        Some(
            TrackCommand::Mute { .. }
                | TrackCommand::ToggleMute(_)
                | TrackCommand::ToggleTracksMute(_)
                | TrackCommand::ToggleSolo { .. }
                | TrackCommand::ToggleSoloTracks { .. }
                | TrackCommand::IsolateSoloTracks { .. }
                | TrackCommand::ClearAllSolos
                | TrackCommand::ToggleSoloLock { .. }
                | TrackCommand::ToggleSoloLockTracks { .. }
        )
    )
}

pub(super) fn is_section_copy(command: &Command) -> bool {
    use hex_project::SectionCommand;
    matches!(
        command.as_section(),
        Some(
            SectionCommand::DuplicateArrangementSection(_)
                | SectionCommand::DuplicateArrangementTime { .. }
                | SectionCommand::InsertArrangementTime { .. }
                | SectionCommand::DuplicateArrangementSectionAt { .. }
                | SectionCommand::AppendArrangementSectionCopy { .. }
                | SectionCommand::ReplaceArrangementSection { copy: true, .. }
                | SectionCommand::PasteArrangementSection { .. }
        )
    )
}

pub(in crate::service) fn defers_behind_resident_publication(request: &Request) -> bool {
    match request {
        Request::EditArrangementSection { command, .. } => command.requires_section_publication(),
        Request::MoveExistingClips { .. }
        | Request::LoadTrackCatalogDevice { .. }
        | Request::AddNativeDevice { .. }
        | Request::InsertEffectBusDevice { .. }
        | Request::InsertNestedCatalogDevice { .. }
        | Request::InsertBrowserInstrumentTrack { .. }
        | Request::DropBrowserDeviceOnArrangement { .. }
        | Request::DropNativeDevice { .. }
        | Request::ReplaceNativeDevice { .. }
        | Request::MoveTrackDevices { .. }
        | Request::ReorderDevices { .. }
        | Request::ReorderDevicesInSection { .. }
        | Request::ReparentTracks { .. }
        | Request::DeviceClipboard {
            action:
                DeviceClipboardAction::Cut { .. }
                | DeviceClipboardAction::Paste { .. }
                | DeviceClipboardAction::PasteInSection { .. }
                | DeviceClipboardAction::Duplicate { .. }
                | DeviceClipboardAction::DuplicateInSection { .. },
            ..
        }
        | Request::TrackClipboard {
            action:
                TrackClipboardAction::Cut(_)
                | TrackClipboardAction::Import { .. }
                | TrackClipboardAction::Paste { .. }
                | TrackClipboardAction::Duplicate { .. },
            ..
        }
        | Request::Undo
        | Request::Redo
        | Request::TakeBackSplit { .. }
        | Request::RestorePlayback { .. }
        | Request::RepublishPausedPlayback
        | Request::SetDeviceParameter { .. } => true,
        // Recorded automation arrives right behind another graph: the cancelled
        // drag preview, or the take of the gesture's other parameter.
        Request::CommitAutomationPass { .. } => true,
        Request::DeviceAutomationTake { action, .. } => matches!(
            action,
            DeviceAutomationTakeAction::Poll | DeviceAutomationTakeAction::CommitDeferred
        ),
        Request::DeviceGesture(gesture) => matches!(
            **gesture,
            GestureRequest::Change { .. }
                | GestureRequest::ChangePair { .. }
                | GestureRequest::ChangeSnapshot { .. }
                | GestureRequest::ChangeEqCreation { .. }
                | GestureRequest::Commit { .. }
                | GestureRequest::CommitPair { .. }
                | GestureRequest::CommitSnapshot { .. }
                | GestureRequest::CommitEqCreation { .. }
                | GestureRequest::CommitRecordedEqCreation { .. }
                | GestureRequest::Cancel { .. }
        ),
        Request::Edit(command) => {
            // Rapid L taps and a following promotion can reach the worker
            // before the preceding marker revision is acknowledged.
            matches!(
                command.as_section(),
                Some(
                    hex_project::SectionCommand::SetReviewMarkers(_)
                        | hex_project::SectionCommand::SetLocatorReview { .. }
                )
            ) || matches!(
                command.as_track(),
                Some(
                    hex_project::TrackCommand::SetLoopRegion { .. }
                        | hex_project::TrackCommand::ToggleLoopRegion
                        | hex_project::TrackCommand::ToggleProcessingBypass { .. }
                        | hex_project::TrackCommand::ToggleMainProcessingBypass
                        | hex_project::TrackCommand::ToggleMainMono
                )
            ) || matches!(
                command.as_device(),
                Some(
                    hex_project::DeviceCommand::ToggleDeviceBypass { .. }
                        | hex_project::DeviceCommand::SetDeviceBypass { .. }
                        | hex_project::DeviceCommand::SetDevicesBypass { .. }
                        | hex_project::DeviceCommand::ReplaceDeviceState { .. }
                )
            ) || is_track_switch(command)
                || resident_audio::device_insert::graph_edit_operation(command).is_some()
                || resident_audio::device_insert::resident_graph_edit_operation(command, false)
                    .is_some()
        }
        _ => false,
    }
}

/// Buffers worker-produced `ExportEvent`s when the capacity-1 `export_events`
/// channel already holds an unread event, flushing FIFO on subsequent polls
/// without blocking the worker loop or dropping terminal completions/errors.
#[derive(Default)]
pub(super) struct PendingExportEvents {
    queued: std::collections::VecDeque<ExportEvent>,
}

impl PendingExportEvents {
    pub(super) fn is_empty(&self) -> bool {
        self.queued.is_empty()
    }

    pub(super) fn push_and_flush(
        &mut self,
        event: ExportEvent,
        sender: &SyncSender<ExportEvent>,
    ) -> bool {
        self.queued.push_back(event);
        self.flush(sender)
    }

    pub(super) fn flush(&mut self, sender: &SyncSender<ExportEvent>) -> bool {
        let mut sent = false;
        while let Some(event) = self.queued.pop_front() {
            match sender.try_send(event) {
                Ok(()) => sent = true,
                Err(TrySendError::Full(event)) => {
                    self.queued.push_front(event);
                    break;
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.queued.clear();
                    break;
                }
            }
        }
        sent
    }
}
