//! Device placement, gain-lane, clipboard, and catalog drop edit payloads.
use super::*;

/// Preset contents and class are resolved only on the control worker.
#[derive(Clone, Debug)]
pub enum ArrangementDeviceSource {
    Catalog {
        class: hex_engine::NativeDeviceClass,
        type_id: hex_lattice_contract::DeviceTypeId,
    },
    Preset(PathBuf),
}

/// Stable captured identities; instrument expectation is explicit, never an effect ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArrangementDeviceDestination {
    ExistingTrack {
        track: hex_project::TrackId,
        instrument: Option<hex_project::DeviceId>,
    },
    NewTrack {
        before_track: Option<hex_project::TrackId>,
    },
}

/// Only gain-envelope commands may cross this revision-stamped UI boundary.
#[derive(Clone, Debug)]
pub enum GainLaneEdit {
    SpliceTake {
        expected_epoch: u64,
        spans: Vec<hex_project::GainTouchSpan>,
    },
    Replace(Vec<hex_project::GainPoint>),
    Upsert(hex_project::GainPoint),
    Move {
        from: hex_project::BeatTime,
        to: hex_project::BeatTime,
    },
    Remove(hex_project::BeatTime),
    Clear,
}
impl GainLaneEdit {
    pub(in crate::service) fn command(self, track: hex_project::TrackId) -> Command {
        match self {
            Self::SpliceTake {
                expected_epoch,
                spans,
            } => Command::from(hex_project::AutomationCommand::SpliceGainTouchBatch {
                track,
                expected_epoch,
                spans,
            }),
            Self::Replace(points) => {
                Command::from(hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                    track,
                    points,
                })
            }
            Self::Upsert(point) => {
                Command::from(hex_project::AutomationCommand::UpsertTrackGainPoint { track, point })
            }
            Self::Move { from, to } => {
                Command::from(hex_project::AutomationCommand::MoveTrackGainPoint {
                    track,
                    from,
                    to,
                })
            }
            Self::Remove(beat) => {
                Command::from(hex_project::AutomationCommand::RemoveTrackGainPoint { track, beat })
            }
            Self::Clear => {
                Command::from(hex_project::AutomationCommand::ClearTrackGainEnvelope { track })
            }
        }
    }
}
/// Context-specific, bounded whole-track clipboard operation. Metadata stays on
/// control; the service owns clipboard lifetime and existing audio admission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrackClipboardAction {
    /// Import a saved track without replacing the worker clipboard.
    Import {
        source: crate::service::SavedTrack,
        before: Option<hex_project::TrackId>,
    },
    Copy(hex_project::TrackSelectionIds),
    Cut(hex_project::TrackSelectionIds),
    Duplicate {
        tracks: hex_project::TrackSelectionIds,
        without_clips: bool,
    },
    Paste {
        before: Option<hex_project::TrackId>,
    },
}

/// Device clipboard intents are revision-bound; the worker retains copied state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceClipboardAction {
    Copy {
        owner: hex_project::DeviceChainOwner,
        selected: hex_project::DeviceSelectionIds,
    },
    Cut {
        owner: hex_project::DeviceChainOwner,
        selected: hex_project::DeviceSelectionIds,
    },
    Paste {
        owner: hex_project::DeviceChainOwner,
        before: Option<hex_project::DeviceId>,
    },
    PasteInSection {
        owner: hex_project::DeviceChainOwner,
        section: hex_project::DeviceChainSection,
        before: Option<hex_project::DeviceId>,
    },
    Duplicate {
        source: hex_project::DeviceChainOwner,
        selected: hex_project::DeviceSelectionIds,
        destination: hex_project::DeviceChainOwner,
        before: Option<hex_project::DeviceId>,
    },
    DuplicateInSection {
        source: hex_project::DeviceChainOwner,
        selected: hex_project::DeviceSelectionIds,
        destination: hex_project::DeviceChainOwner,
        section: hex_project::DeviceChainSection,
        before: Option<hex_project::DeviceId>,
    },
}

/// Direction for an adjacent, source-owned Utility move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceUtilityMove {
    Earlier,
    Later,
}

/// The terminal of one submitted device insert. An installed terminal is
/// emitted alongside the newly committed canonical project and Undo step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceInsertCompletion {
    pub submission: ResidentGraphSubmission,
    pub outcome: DeviceInsertOutcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceInsertOutcome {
    Installed,
    ConfirmationRequired,
    Cancelled,
    Expired,
    Refused(hex_engine::PlaybackHandoffRejection),
    OutputClosed,
    ProjectCommitFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectBusDestination {
    Main,
    MainOut,
    Return(hex_project::ReturnId),
    ReturnOut(hex_project::ReturnId),
}

impl EffectBusDestination {
    pub fn owner(self) -> hex_project::DeviceChainOwner {
        match self {
            Self::Main | Self::MainOut => hex_project::DeviceChainOwner::Main,
            Self::Return(id) | Self::ReturnOut(id) => hex_project::DeviceChainOwner::Return(id),
        }
    }

    pub fn section(self) -> hex_project::DeviceChainSection {
        match self {
            Self::Main | Self::Return(_) => hex_project::DeviceChainSection::Main,
            Self::MainOut | Self::ReturnOut(_) => hex_project::DeviceChainSection::Out,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackCatalogPlacement {
    Insert {
        before: Option<hex_project::DeviceId>,
    },
    InsertInOut {
        before: Option<hex_project::DeviceId>,
    },
    ReplaceInstrument(hex_project::DeviceId),
    ReplaceMidiProcessor(hex_project::DeviceId),
}

impl TrackCatalogPlacement {
    /// Match the captured slot against canonical project state after a known
    /// parameter gesture, or before worker-side catalog construction.
    pub fn matches_track(
        self,
        class: hex_engine::NativeDeviceClass,
        project: &hex_project::Project,
        track: &hex_project::Track,
    ) -> bool {
        use hex_engine::NativeDeviceClass::{Effect, Instrument, MidiProcessor};
        match (self, class) {
            (Self::Insert { before }, Effect) => before.is_none_or(|anchor| {
                track
                    .midi_processors()
                    .iter()
                    .any(|device| device.id() == anchor)
                    || track
                        .instrument()
                        .is_some_and(|device| device.id() == anchor)
                    || track.devices().iter().any(|device| device.id() == anchor)
            }),
            (Self::InsertInOut { before }, Effect) => before.is_none_or(|anchor| {
                track
                    .out_devices()
                    .iter()
                    .any(|device| device.id() == anchor)
            }),
            (Self::Insert { before: None }, Instrument) => {
                project.own_instrument(track.id()).is_none()
            }
            (Self::ReplaceInstrument(id), Instrument) => project
                .own_instrument(track.id())
                .is_some_and(|device| device.id() == id),
            (Self::Insert { before: None }, MidiProcessor) => {
                !track.is_group()
                    && track.midi_processors().len() < hex_project::MAX_MIDI_PROCESSORS_PER_TRACK
            }
            (Self::ReplaceMidiProcessor(id), MidiProcessor) => {
                !track.is_group()
                    && track
                        .midi_processors()
                        .iter()
                        .any(|device| device.id() == id)
            }
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeDeviceDropSource {
    Browser {
        class: hex_engine::NativeDeviceClass,
        type_id: hex_lattice_contract::DeviceTypeId,
    },
    Existing {
        device: hex_project::DeviceId,
        class: hex_engine::NativeDeviceClass,
        type_id: hex_lattice_contract::DeviceTypeId,
    },
}
