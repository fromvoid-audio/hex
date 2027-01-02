use super::ClipEdit;
use crate::{ClipId, Command, NoteId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipCommandScope {
    Property {
        clip: ClipId,
        edit: ClipEdit,
    },
    /// Typed source-coordinate edits retain their explicit source owner.
    FocusedSource {
        clip: ClipId,
    },
    /// Whole-source snapshots cannot be broadcast to different retained roots;
    /// a caller explicitly opts into its focused source when multi-selected.
    FocusedSnapshot {
        clip: ClipId,
    },
    FocusedNote {
        note: NoteId,
    },
    Geometry {
        clip: ClipId,
    },
    Explicit,
    Unrelated,
}

impl Command {
    pub fn clip_scope(&self) -> ClipCommandScope {
        use crate::{
            AutomationCommand, ClipCommand, DeviceCommand, MidiCommand, RoutingCommand,
            SectionCommand, TrackCommand,
        };

        match self {
            Self::Automation(c) => match c.as_ref() {
                AutomationCommand::WithLockedAutomation(inner) => inner.clip_scope(),
                AutomationCommand::SpliceGainTouch { .. }
                | AutomationCommand::SpliceGainTouchBatch { .. }
                | AutomationCommand::ReplaceTrackGainEnvelope { .. }
                | AutomationCommand::UpsertTrackGainPoint { .. }
                | AutomationCommand::MoveTrackGainPoint { .. }
                | AutomationCommand::RemoveTrackGainPoint { .. }
                | AutomationCommand::ClearTrackGainEnvelope { .. }
                | AutomationCommand::SetTrackMixerAutomation { .. }
                | AutomationCommand::SpliceDeviceAutomationTouch { .. }
                | AutomationCommand::SpliceVst3AutomationTouchGroup { .. }
                | AutomationCommand::ReplaceDeviceAutomationTarget { .. }
                | AutomationCommand::ReplaceGroupDeviceAutomation { .. }
                | AutomationCommand::ReplaceDeviceAutomation { .. }
                | AutomationCommand::SetDeviceAutomationReadSelection { .. }
                | AutomationCommand::ReenableDeviceAutomation
                | AutomationCommand::SetAutomationMode { .. }
                | AutomationCommand::SetAutomationModes { .. } => ClipCommandScope::Unrelated,
            },
            Self::Clip(c) => match c.as_ref() {
                ClipCommand::SetClipActive { clip, active } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Active { active: *active },
                },
                ClipCommand::SetAudioClipGain { clip, millidb } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Gain { millidb: *millidb },
                },
                ClipCommand::SetAudioClipPitch { clip, cents } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Pitch { cents: *cents },
                },
                ClipCommand::SetAudioClipMusical { clip, enabled } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Musical { enabled: *enabled },
                },
                ClipCommand::SetAudioClipSampleBpm { clip, tempo } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::SampleBpm { tempo: *tempo },
                },
                ClipCommand::SetClipLooping { clip, looping } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Looping { looping: *looping },
                },
                ClipCommand::SetClipFlavor { clip, flavor } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Flavor { flavor: *flavor },
                },
                ClipCommand::RenameClip { clip, name }
                | ClipCommand::RenameSessionMidiClip { clip, name } => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Rename { name: name.clone() },
                },
                ClipCommand::RemoveClip(clip) => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Delete,
                },
                ClipCommand::ImportAudioClipReplacement { clip, .. }
                | ClipCommand::ReplaceAudioClipAsset { clip, .. }
                | ClipCommand::SetClipFades { clip, .. }
                | ClipCommand::SetClipFadeEnvelope { clip, .. }
                | ClipCommand::SetAudioClipWarp { clip, .. }
                | ClipCommand::ApplyAudioBeatGrid { clip, .. }
                | ClipCommand::SetAudioClipSourceGain { clip, .. }
                | ClipCommand::SetClipSourcePhase { clip, .. } => {
                    ClipCommandScope::FocusedSnapshot { clip: *clip }
                }
                ClipCommand::EditAudioEvents { clip, .. }
                | ClipCommand::CreateAudioEventFades { clip, .. }
                | ClipCommand::SetSessionAudioClipLoop { clip, .. }
                | ClipCommand::SetSessionAudioClipSource { clip, .. }
                | ClipCommand::SetSessionMidiClipSource { clip, .. } => {
                    ClipCommandScope::FocusedSource { clip: *clip }
                }
                ClipCommand::ConvertMidiClipToAudio { clip, .. }
                | ClipCommand::SplitClip { clip, .. }
                | ClipCommand::SplitWithAutoFade {
                    target: crate::SplitTarget::Clip { clip, .. },
                    ..
                }
                | ClipCommand::TrimClipEdge { clip, .. }
                | ClipCommand::TrimClipFadeEdge { clip, .. }
                | ClipCommand::MoveClip { clip, .. }
                | ClipCommand::MoveClipWithOverwrite { clip, .. }
                | ClipCommand::MoveClipToNewTrack { clip, .. }
                | ClipCommand::MoveClipWithChain { clip, .. }
                | ClipCommand::CopyClipTo { clip, .. }
                | ClipCommand::CopyClipToNewTrack { clip, .. }
                | ClipCommand::CopyArrangementClipToConsoleCell { clip, .. }
                | ClipCommand::CopyConsoleClipToArrangement { clip, .. }
                | ClipCommand::TrimClip { clip, .. }
                | ClipCommand::StretchAudioClipEdge { clip, .. }
                | ClipCommand::ResizeAudioClipView { clip, .. }
                | ClipCommand::NudgeClip { clip, .. }
                | ClipCommand::TrimClipEndBy { clip, .. } => {
                    ClipCommandScope::Geometry { clip: *clip }
                }
                ClipCommand::SplitWithoutShortPieces(split) => split.clip_scope(),
                ClipCommand::DuplicateClip(clip) | ClipCommand::ConvertAudioClipToMidi(clip) => {
                    ClipCommandScope::Geometry { clip: *clip }
                }
                ClipCommand::CopyArrangementAudioClipToSession { source, .. }
                | ClipCommand::CopyArrangementAudioClipToNewSessionTrack { source, .. }
                | ClipCommand::CopyArrangementMidiToSession { source, .. }
                | ClipCommand::CopyArrangementMidiToNewSessionTrack { source, .. } => {
                    ClipCommandScope::Geometry { clip: *source }
                }
                ClipCommand::CopyTimeRangeToConsole { .. }
                | ClipCommand::ExchangeSectionAlternative { .. }
                | ClipCommand::CaptureSectionAlternative(_)
                | ClipCommand::CopyArrangementSceneToConsole { .. } => ClipCommandScope::Unrelated,
                ClipCommand::PromoteTakeRange { .. }
                | ClipCommand::SetTimeRangeActive { .. }
                | ClipCommand::ClearMutedClips { .. }
                | ClipCommand::PaintClipDynamics { .. }
                | ClipCommand::EditClips { .. }
                | ClipCommand::DeleteTimeRange { .. }
                | ClipCommand::PasteTimeRange { .. }
                | ClipCommand::PasteClips { .. }
                | ClipCommand::PasteOverClips { .. }
                | ClipCommand::PasteClipsInto { .. }
                | ClipCommand::PasteTimeRangeOnSourceTracks { .. }
                | ClipCommand::PasteTimeRangeInto { .. }
                | ClipCommand::InsertTimeRange { .. }
                | ClipCommand::InsertTimeRangeOnSourceTracks { .. }
                | ClipCommand::MoveTimeRange { .. }
                | ClipCommand::CopyTimeRangeTo { .. }
                | ClipCommand::MoveTimeRangeToNewTracks { .. }
                | ClipCommand::CopyTimeRangeToNewTracks { .. }
                | ClipCommand::SplitTracksAtFrame { .. }
                | ClipCommand::SplitWithAutoFade { .. }
                | ClipCommand::FadeUnfadedClips { .. }
                | ClipCommand::ReverseTimeRange { .. }
                | ClipCommand::SplitTimeRange { .. }
                | ClipCommand::CreateArrangementFades { .. }
                | ClipCommand::MoveClipsWithOverwrite { .. }
                | ClipCommand::MoveClipsToNewTracks { .. }
                | ClipCommand::CommitNormalizedAudio(_)
                | ClipCommand::GroupAudioEventRange { .. }
                | ClipCommand::LoopTimeRange { .. }
                | ClipCommand::RegroupAudioLoop(_)
                | ClipCommand::GroupTimeRange(_)
                | ClipCommand::GroupTimeRangeOrCreate(_)
                | ClipCommand::GroupClips(_)
                | ClipCommand::DuplicateClips(_)
                | ClipCommand::DuplicateAliasClips(_)
                | ClipCommand::DuplicateAliasClipsAt { .. }
                | ClipCommand::DuplicateAliasClipToNewTrack { .. }
                | ClipCommand::DuplicateAliasClipsToNewTracks { .. }
                | ClipCommand::MakeClipsUnique(_)
                | ClipCommand::ApplyClipSettingsToAliases(_)
                | ClipCommand::DuplicateSessionCell { .. }
                | ClipCommand::DuplicateSessionCells { .. }
                | ClipCommand::ReverseClips(_)
                | ClipCommand::RemoveClipSilence { .. } => ClipCommandScope::Explicit,
                ClipCommand::ImportAudioTrack { .. }
                | ClipCommand::CommitArrangementBounce { .. }
                | ClipCommand::ImportPreparedAudioTrack { .. }
                | ClipCommand::ImportPreparedAudioTrackAt { .. }
                | ClipCommand::ImportPreparedAudioClip { .. }
                | ClipCommand::ImportPreparedAudioClipWithOverwrite { .. }
                | ClipCommand::ImportPreparedSessionAudioClip { .. }
                | ClipCommand::ImportExistingAudio { .. }
                | ClipCommand::AddAsset { .. }
                | ClipCommand::RemoveAsset(..)
                | ClipCommand::RelinkAssets(..)
                | ClipCommand::PlaceClip { .. }
                | ClipCommand::PlaceConsolePerformance(..)
                | ClipCommand::AddScene { .. }
                | ClipCommand::InsertScene { .. }
                | ClipCommand::DuplicateScene(..)
                | ClipCommand::SceneFromClips { .. }
                | ClipCommand::MoveScene { .. }
                | ClipCommand::RenameScene { .. }
                | ClipCommand::SetSceneFollowAction { .. }
                | ClipCommand::SetSceneLeadIn { .. }
                | ClipCommand::SetSceneRecall { .. }
                | ClipCommand::SetConsolePad(..)
                | ClipCommand::RemoveConsolePad(..)
                | ClipCommand::SetClipFollowAction { .. }
                | ClipCommand::RemoveScene(..)
                | ClipCommand::CreateSessionMidiClip { .. }
                | ClipCommand::CreateSessionAudioClip { .. }
                | ClipCommand::PlaceConsoleSelection { .. }
                | ClipCommand::TransferSessionClips { .. }
                | ClipCommand::MoveSessionCell { .. }
                | ClipCommand::DuplicateSessionMidiCell { .. }
                | ClipCommand::DuplicateSessionAudioCell { .. }
                | ClipCommand::ClearSessionCell { .. }
                | ClipCommand::ClearSessionCells { .. }
                | ClipCommand::SetSessionStopCell { .. } => ClipCommandScope::Unrelated,
            },
            Self::Midi(c) => match c.as_ref() {
                MidiCommand::RemoveMidiClip(clip) => ClipCommandScope::Property {
                    clip: *clip,
                    edit: ClipEdit::Delete,
                },
                MidiCommand::SetMidiClipSource { clip, .. }
                | MidiCommand::ReplaceMidiClipVolume { clip, .. }
                | MidiCommand::SetMidiClipGain { clip, .. }
                | MidiCommand::SetMidiExpressionLane { clip, .. }
                | MidiCommand::SetMidiNoteExpression { clip, .. }
                | MidiCommand::EditMidiNotesWithExpression { clip, .. }
                | MidiCommand::AddMidiNotesWithExpression { clip, .. }
                | MidiCommand::AddMidiNote { clip, .. }
                | MidiCommand::AddMidiNotes { clip, .. }
                | MidiCommand::SetMidiNotesActive { clip, .. }
                | MidiCommand::SetMidiGenerator { clip, .. }
                | MidiCommand::BakeMidiGenerator { clip }
                | MidiCommand::SetMidiPatternMode { clip, .. }
                | MidiCommand::SetMidiPatternLength { clip, .. }
                | MidiCommand::EditMidiNotes { clip, .. }
                | MidiCommand::EditMidiNotesWithSourceExtent { clip, .. }
                | MidiCommand::EditMidiNotesWithSourcePrefix { clip, .. }
                | MidiCommand::DuplicateMidiSourceRange { clip, .. }
                | MidiCommand::UpdateMidiNotes { clip, .. }
                | MidiCommand::UpdateMidiNotesWithSourceExtent { clip, .. }
                | MidiCommand::UpdateMidiNotesWithSourcePrefix { clip, .. }
                | MidiCommand::RemoveMidiNotes { clip, .. } => {
                    ClipCommandScope::FocusedSource { clip: *clip }
                }
                MidiCommand::ResizeMidiClipView { clip, .. }
                | MidiCommand::TrimMidiClipEdge { clip, .. }
                | MidiCommand::ExtendMidiClipWithNotes { clip, .. }
                | MidiCommand::ExtendMidiClipWithExpressiveNotes { clip, .. }
                | MidiCommand::StretchMidiClipEdge { clip, .. }
                | MidiCommand::SplitMidiClip { clip, .. }
                | MidiCommand::MoveMidiClip { clip, .. }
                | MidiCommand::MoveMidiClipWithOverwrite { clip, .. }
                | MidiCommand::MoveMidiClipToNewTrack { clip, .. }
                | MidiCommand::CopyMidiClipTo { clip, .. }
                | MidiCommand::CopyMidiClipToNewTrack { clip, .. } => {
                    ClipCommandScope::Geometry { clip: *clip }
                }
                MidiCommand::DuplicateMidiClip(clip) => ClipCommandScope::Geometry { clip: *clip },
                MidiCommand::UpdateMidiNote { note, .. } | MidiCommand::RemoveMidiNote(note) => {
                    ClipCommandScope::FocusedNote { note: *note }
                }
                MidiCommand::AddMidiTrack { .. }
                | MidiCommand::PlaceMidiClip { .. }
                | MidiCommand::PlaceMidiClipWithOverwrite { .. }
                | MidiCommand::PlaceMidiClipWithNotes { .. }
                | MidiCommand::PlaceMidiClipWithExpressiveNotes { .. }
                | MidiCommand::PlaceMidiClipWithSourceWindow { .. } => ClipCommandScope::Unrelated,
            },
            Self::Section(c) => match c.as_ref() {
                SectionCommand::SetReviewMarkers(_)
                | SectionCommand::AddArrangementLocator { .. }
                | SectionCommand::MoveArrangementLocator { .. }
                | SectionCommand::SetLocatorReview { .. }
                | SectionCommand::RenameArrangementLocator { .. }
                | SectionCommand::RemoveArrangementLocator(_)
                | SectionCommand::AddArrangementSection { .. }
                | SectionCommand::CopyConsoleSceneToArrangement { .. }
                | SectionCommand::PlaceLinkedScene { .. }
                | SectionCommand::UnlinkSectionScene(_)
                | SectionCommand::SetArrangementSectionRange { .. }
                | SectionCommand::MoveArrangementSectionMarker { .. }
                | SectionCommand::ResizeArrangementSectionMarker { .. }
                | SectionCommand::RenameArrangementSection { .. }
                | SectionCommand::SetArrangementSectionColor { .. }
                | SectionCommand::RemoveArrangementSection(..)
                | SectionCommand::ReorderSectionBefore { .. }
                | SectionCommand::ReorderSectionAfter { .. }
                | SectionCommand::ResizeArrangementSection { .. }
                | SectionCommand::ResizeArrangementSectionEdge { .. }
                | SectionCommand::ResizeArrangementSectionBoundary { .. }
                | SectionCommand::DeleteArrangementSection(_)
                | SectionCommand::DeleteArrangementTime { .. }
                | SectionCommand::DuplicateArrangementSection(_)
                | SectionCommand::DuplicateArrangementTime { .. }
                | SectionCommand::InsertArrangementTime { .. }
                | SectionCommand::DuplicateArrangementSectionAt { .. }
                | SectionCommand::AppendArrangementSectionCopy { .. }
                | SectionCommand::MoveArrangementSectionBeyondEnd { .. }
                | SectionCommand::ReplaceArrangementSection { .. }
                | SectionCommand::PasteArrangementSection { .. }
                | SectionCommand::SplitArrangementSection { .. }
                | SectionCommand::EditSceneTime(_)
                | SectionCommand::MergeArrangementSections(_) => ClipCommandScope::Unrelated,
            },
            Self::Routing(c) => match c.as_ref() {
                RoutingCommand::SetRouting(..)
                | RoutingCommand::SetAudioFeed { .. }
                | RoutingCommand::SetSidechain { .. }
                | RoutingCommand::SetDeviceOutputRoute { .. }
                | RoutingCommand::SetMidiSource { .. }
                | RoutingCommand::AssignTrackAudioInput { .. }
                | RoutingCommand::SetTrackOutput { .. }
                | RoutingCommand::SetTrackInputMonitoring { .. }
                | RoutingCommand::SetReturnFeed { .. } => ClipCommandScope::Unrelated,
            },
            Self::Device(c) => match c.as_ref() {
                DeviceCommand::InitializeDevice(_)
                | DeviceCommand::LinkedSource(_)
                | DeviceCommand::InsertMainDevice { .. }
                | DeviceCommand::ReplaceMainDevice { .. }
                | DeviceCommand::MoveMainDevice { .. }
                | DeviceCommand::InsertDevice { .. }
                | DeviceCommand::ReplaceTrackDevice { .. }
                | DeviceCommand::InsertMidiProcessor { .. }
                | DeviceCommand::RemoveMidiProcessor { .. }
                | DeviceCommand::ReplaceTrackMidiProcessor { .. }
                | DeviceCommand::InsertInstrument { .. }
                | DeviceCommand::LoadInstrument { .. }
                | DeviceCommand::ReplaceTrackInstrument { .. }
                | DeviceCommand::RemoveInstrument { .. }
                | DeviceCommand::RemoveDevice(..)
                | DeviceCommand::MoveDevice { .. }
                | DeviceCommand::MoveTrackDevice { .. }
                | DeviceCommand::MoveTrackDevices { .. }
                | DeviceCommand::ReorderDevices { .. }
                | DeviceCommand::InsertDeviceInSection { .. }
                | DeviceCommand::ReorderDevicesInSection { .. }
                | DeviceCommand::PasteDevicesInSection { .. }
                | DeviceCommand::MoveNativeSourceDevice { .. }
                | DeviceCommand::InsertNestedDevice { .. }
                | DeviceCommand::GroupDevices { .. }
                | DeviceCommand::ReparentDevice { .. }
                | DeviceCommand::ReplaceDeviceModulation { .. }
                | DeviceCommand::ManualDeviceEdit { .. }
                | DeviceCommand::ReplaceDeviceState { .. }
                | DeviceCommand::ReplaceDeviceStateWithIdentityReservation { .. }
                | DeviceCommand::SetDeviceBypass { .. }
                | DeviceCommand::SetDevicesBypass { .. }
                | DeviceCommand::ToggleDeviceBypass { .. }
                | DeviceCommand::RecallTrackSound { .. }
                | DeviceCommand::CaptureTrackSound { .. }
                | DeviceCommand::CompareDevice { .. }
                | DeviceCommand::ReplaceDeviceComparison { .. }
                | DeviceCommand::InsertReturnDevice { .. }
                | DeviceCommand::ReplaceReturnDevice { .. }
                | DeviceCommand::MoveReturnDevice { .. }
                | DeviceCommand::RemoveDevices { .. }
                | DeviceCommand::PasteDevices { .. }
                | DeviceCommand::ImportDeviceAsset { .. }
                | DeviceCommand::ImportDeviceAssetIntoNewInstrument { .. }
                | DeviceCommand::ImportDeviceAssetReplacingInstrument { .. }
                | DeviceCommand::ImportDeviceAssetForDeviceState { .. } => {
                    ClipCommandScope::Unrelated
                }
            },
            Self::Track(c) => match c.as_ref() {
                TrackCommand::WithAutoGroupColor(inner) => inner.clip_scope(),
                TrackCommand::RetrospectiveCapture { .. }
                | TrackCommand::GroupTracks { .. }
                | TrackCommand::UngroupTrack(..)
                | TrackCommand::ReparentTracks { .. }
                | TrackCommand::DuplicateTracks { .. }
                | TrackCommand::EditGroove(..)
                | TrackCommand::SetTuning(..)
                | TrackCommand::SetTrackColor { .. }
                | TrackCommand::ApplyGroupColorToTracks(..)
                | TrackCommand::ToggleTrackFocalRange { .. }
                | TrackCommand::RemoveTrackFocalRange { .. }
                | TrackCommand::ClearTrackMarks { .. }
                | TrackCommand::SeedDefaultMarkTypes
                | TrackCommand::AddMarkType { .. }
                | TrackCommand::UpdateMarkType { .. }
                | TrackCommand::RemoveMarkType(..)
                | TrackCommand::InsertTrackWithDevice { .. }
                | TrackCommand::InsertDrumPad { .. }
                | TrackCommand::TransferDrumPad { .. }
                | TrackCommand::SetDrumPadPlayNote { .. }
                | TrackCommand::InsertDefaultTrackWithDevice { .. }
                | TrackCommand::InsertDefaultTrackWithDeviceAndGain { .. }
                | TrackCommand::FreezeTrack { .. }
                | TrackCommand::FreezeTrackWithAsset { .. }
                | TrackCommand::UnfreezeTrack { .. }
                | TrackCommand::AddReturnTrack { .. }
                | TrackCommand::AddReturnTrackWithGain { .. }
                | TrackCommand::RemoveReturnTrack(..)
                | TrackCommand::RenameReturnTrack { .. }
                | TrackCommand::ReturnGain { .. }
                | TrackCommand::SetReturnPreFader { .. }
                | TrackCommand::ToggleReturnMute(_)
                | TrackCommand::ReturnMute { .. }
                | TrackCommand::SetReturnSend { .. }
                | TrackCommand::PasteTracks { .. }
                | TrackCommand::AddTrack { .. }
                | TrackCommand::AddTakeLane { .. }
                | TrackCommand::InsertTrack { .. }
                | TrackCommand::InsertDefaultTrack { .. }
                | TrackCommand::InsertDefaultTrackWithGain { .. }
                | TrackCommand::MoveTrackBefore { .. }
                | TrackCommand::MoveTracksBefore { .. }
                | TrackCommand::RemoveTrack(..)
                | TrackCommand::RemoveTracks(..)
                | TrackCommand::AssignTrackTag { .. }
                | TrackCommand::SetTrackTags { .. }
                | TrackCommand::SetGroupTrackLimit { .. }
                | TrackCommand::RenameTrack { .. }
                | TrackCommand::Gain { .. }
                | TrackCommand::SetTrackGains { .. }
                | TrackCommand::Balance { .. }
                | TrackCommand::MasterGain { .. }
                | TrackCommand::SetTargetGain { .. }
                | TrackCommand::SetProjectTempo { .. }
                | TrackCommand::SetTempoPoint { .. }
                | TrackCommand::SetMeterPoint { .. }
                | TrackCommand::Mute { .. }
                | TrackCommand::ToggleSolo { .. }
                | TrackCommand::ToggleSoloTracks { .. }
                | TrackCommand::IsolateSoloTracks { .. }
                | TrackCommand::ClearAllSolos
                | TrackCommand::ToggleSoloLock { .. }
                | TrackCommand::ToggleSoloLockTracks { .. }
                | TrackCommand::ToggleProcessingBypass { .. }
                | TrackCommand::ToggleMainProcessingBypass
                | TrackCommand::ToggleMainMono
                | TrackCommand::SetLoopRegion { .. }
                | TrackCommand::ToggleLoopRegion
                | TrackCommand::ClearLoopRegion
                | TrackCommand::GainBy { .. }
                | TrackCommand::BalanceBy { .. }
                | TrackCommand::MasterGainBy { .. }
                | TrackCommand::ToggleMute(..)
                | TrackCommand::ToggleTracksMute(..)
                | TrackCommand::SetReferenceTrackWithAsset(..)
                | TrackCommand::SetReferenceTrack { .. }
                | TrackCommand::ClearReferenceTrack
                | TrackCommand::SetReferenceGain { .. }
                | TrackCommand::CaptureReferenceSlot { .. }
                | TrackCommand::SetReferenceSlot { .. }
                | TrackCommand::SetReferenceActiveSlot { .. } => ClipCommandScope::Unrelated,
            },
        }
    }
}
