//! Canonical edit command, placement and creation-receipt types.
mod automation;
mod clip;
mod device;
mod midi;
mod routing;
mod section;
mod track;

pub use automation::AutomationCommand;
pub use clip::{ClipCommand, SplitTarget};
pub use device::{DeviceCommand, LinkedSourceEdit};
pub use midi::MidiCommand;
pub use routing::RoutingCommand;
pub use section::SectionCommand;
pub use track::TrackCommand;

use crate::{AssetId, ClipId, DeviceId, NoteId, ReturnId, TrackId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackDeviceSlot {
    Instrument,
    Effect,
}

/// Placement of an instrument loaded with a newly imported source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstrumentLoadPlacement {
    First,
    Append,
    Replace(DeviceId),
}

/// Destination for a new instrument loaded with an original asset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstrumentLoadDestination {
    /// Create a loaded pad and its bound instrument in the asset transaction.
    DrumPad {
        rack: TrackId,
        receive_note: u8,
        play_note: u8,
        name: String,
    },
    /// Append the instrument with a one-shot MIDI clip. At most 128 triggers. Source and notes share the import transaction.
    PatternTrack {
        start: crate::BeatTime,
        length: crate::BeatTime,
        notes: Vec<MidiNoteInsert>,
    },
    Track {
        track: TrackId,
        placement: InstrumentLoadPlacement,
    },
    NewTrack {
        before_track: Option<TrackId>,
    },
}

/// Owner captured for an atomic original-asset replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstrumentAssetOwner {
    /// The instrument currently owned by this track.
    Track(TrackId),
    /// A retained source that is not linked to any track.
    Source(crate::SourceId),
}

impl InstrumentLoadPlacement {
    pub fn replacement(self) -> Option<DeviceId> {
        match self {
            Self::Replace(device) => Some(device),
            Self::First | Self::Append => None,
        }
    }
}

/// Note payload for a Session clip created by Capture MIDI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CapturedNoteBatch {
    Plain(Vec<MidiNoteInsert>),
    Expressive(Vec<MidiExpressiveNoteInsert>),
}

/// Validated edits on the control plane. One successful command is one undo step.
///
/// Each domain sub-enum is boxed so `Command` stays compact (16 bytes) across
/// editor queues, undo staging, and UI gesture state while domain handlers in
/// `hex-project` match exhaustively on their own typed sub-enum.
#[derive(Debug, Clone)]
pub enum Command {
    Track(Box<TrackCommand>),
    Clip(Box<ClipCommand>),
    Midi(Box<MidiCommand>),
    Device(Box<DeviceCommand>),
    Section(Box<SectionCommand>),
    Routing(Box<RoutingCommand>),
    Automation(Box<AutomationCommand>),
}

impl From<TrackCommand> for Command {
    fn from(command: TrackCommand) -> Self {
        Self::Track(Box::new(command))
    }
}

impl From<ClipCommand> for Command {
    fn from(command: ClipCommand) -> Self {
        Self::Clip(Box::new(command))
    }
}

impl From<MidiCommand> for Command {
    fn from(command: MidiCommand) -> Self {
        Self::Midi(Box::new(command))
    }
}

impl From<DeviceCommand> for Command {
    fn from(command: DeviceCommand) -> Self {
        Self::Device(Box::new(command))
    }
}

impl From<SectionCommand> for Command {
    fn from(command: SectionCommand) -> Self {
        Self::Section(Box::new(command))
    }
}

impl From<RoutingCommand> for Command {
    fn from(command: RoutingCommand) -> Self {
        Self::Routing(Box::new(command))
    }
}

impl From<AutomationCommand> for Command {
    fn from(command: AutomationCommand) -> Self {
        Self::Automation(Box::new(command))
    }
}

/// Complete canonical field replacement for one existing MIDI note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiNoteUpdate {
    pub note: NoteId,
    pub start: crate::BeatTime,
    pub duration: crate::BeatTime,
    pub pitch: u8,
    pub channel: u8,
    pub velocity: u8,
}

/// Musical fields for one newly inserted MIDI note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiNoteInsert {
    pub active: bool,
    pub start: crate::BeatTime,
    pub duration: crate::BeatTime,
    pub pitch: u8,
    pub channel: u8,
    pub velocity: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiExpressiveNoteInsert {
    pub active: bool,
    pub start: crate::BeatTime,
    pub duration: crate::BeatTime,
    pub pitch: u8,
    pub channel: u8,
    pub velocity: u8,
    pub expression: crate::NoteExpression,
    pub expression_points: Vec<crate::NoteExpressionPoint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Created {
    NativeSource(crate::SourceId),
    ArrangementSection(crate::SectionId),
    ArrangementLocator(crate::LocatorId),
    MarkType(crate::MarkTypeId),
    Track(TrackId),
    /// Inclusive track-only ID range born in one atomic paste.
    Tracks {
        first: TrackId,
        last: TrackId,
    },
    ReturnTrack(ReturnId),
    Device(DeviceId),
    Asset(AssetId),
    Clip(ClipId),
    /// Actual Arrangement clip births in this inclusive range are copies from
    /// one group command. Filter committed clips; note-ID holes are permitted.
    Clips {
        first: ClipId,
        last: ClipId,
    },
    Note(NoteId),
    Scene(crate::SceneId),
    SessionClip(ClipId),
    /// A copied block of Console cells whose first row is `scene`.
    SessionCells {
        scene: crate::SceneId,
    },
    /// Inclusive contiguous note-ID range created in `clip`; select IDs in the
    /// current clip whose values fall within this range. Only authored members
    /// surviving this atomic edit consume IDs, in their original input order.
    Notes {
        clip: ClipId,
        first: NoteId,
        last: NoteId,
    },
    Imported {
        track: TrackId,
        asset: AssetId,
        clip: ClipId,
    },
    None,
}

impl Command {
    pub fn as_track(&self) -> Option<&TrackCommand> {
        match self {
            Self::Track(cmd) => Some(cmd),
            _ => None,
        }
    }

    pub fn as_track_mut(&mut self) -> Option<&mut TrackCommand> {
        match self {
            Self::Track(cmd) => Some(cmd),
            _ => None,
        }
    }

    pub fn as_clip(&self) -> Option<&ClipCommand> {
        match self {
            Self::Clip(cmd) => Some(cmd),
            _ => None,
        }
    }

    pub fn as_clip_mut(&mut self) -> Option<&mut ClipCommand> {
        match self {
            Self::Clip(cmd) => Some(cmd),
            _ => None,
        }
    }

    pub fn as_midi(&self) -> Option<&MidiCommand> {
        match self {
            Self::Midi(cmd) => Some(cmd),
            _ => None,
        }
    }

    pub fn as_midi_mut(&mut self) -> Option<&mut MidiCommand> {
        match self {
            Self::Midi(cmd) => Some(cmd),
            _ => None,
        }
    }

    pub fn as_device(&self) -> Option<&DeviceCommand> {
        match self {
            Self::Device(cmd) => Some(cmd),
            _ => None,
        }
    }

    pub fn as_device_mut(&mut self) -> Option<&mut DeviceCommand> {
        match self {
            Self::Device(cmd) => Some(cmd),
            _ => None,
        }
    }

    pub fn as_section(&self) -> Option<&SectionCommand> {
        match self {
            Self::Section(cmd) => Some(cmd),
            _ => None,
        }
    }

    pub fn as_section_mut(&mut self) -> Option<&mut SectionCommand> {
        match self {
            Self::Section(cmd) => Some(cmd),
            _ => None,
        }
    }

    pub fn as_routing(&self) -> Option<&RoutingCommand> {
        match self {
            Self::Routing(cmd) => Some(cmd),
            _ => None,
        }
    }

    pub fn as_routing_mut(&mut self) -> Option<&mut RoutingCommand> {
        match self {
            Self::Routing(cmd) => Some(cmd),
            _ => None,
        }
    }

    pub fn as_automation(&self) -> Option<&AutomationCommand> {
        match self {
            Self::Automation(cmd) => Some(cmd),
            _ => None,
        }
    }

    pub fn as_automation_mut(&mut self) -> Option<&mut AutomationCommand> {
        match self {
            Self::Automation(cmd) => Some(cmd),
            _ => None,
        }
    }

    /// Wrap this command in `WithAutoGroupColor` when `enabled` is true without
    /// introducing redundant nesting.
    pub fn with_auto_group_color(self, enabled: bool) -> Self {
        if !enabled || matches!(self.as_track(), Some(TrackCommand::WithAutoGroupColor(_))) {
            self
        } else {
            Self::from(TrackCommand::WithAutoGroupColor(Box::new(self)))
        }
    }

    /// Inspect the underlying command inside any `WithAutoGroupColor` wrapper.
    pub fn unwrap_auto_group_color(&self) -> &Self {
        let mut current = self;
        while let Some(TrackCommand::WithAutoGroupColor(inner)) = current.as_track() {
            current = inner;
        }
        current
    }

    /// Unwrap any `WithAutoGroupColor` wrappers by value without panicking.
    pub(crate) fn into_without_auto_group_color(mut self) -> Self {
        loop {
            self = match self {
                Self::Track(inner_track) => match *inner_track {
                    TrackCommand::WithAutoGroupColor(inner) => *inner,
                    other => return Self::Track(Box::new(other)),
                },
                other => return other,
            };
        }
    }

    /// Wrap this command in `WithLockedAutomation` when `locked` is true without
    /// introducing redundant nesting.
    pub fn with_locked_automation(self, locked: bool) -> Self {
        if !locked
            || matches!(
                self.as_automation(),
                Some(AutomationCommand::WithLockedAutomation(_))
            )
        {
            self
        } else {
            Self::from(AutomationCommand::WithLockedAutomation(Box::new(self)))
        }
    }

    /// Inspect the underlying command inside any `WithLockedAutomation` wrapper.
    pub fn unwrap_locked(&self) -> &Self {
        let mut current = self;
        while let Some(AutomationCommand::WithLockedAutomation(inner)) = current.as_automation() {
            current = inner;
        }
        current
    }

    /// Unwrap any `WithLockedAutomation` wrappers by value without panicking.
    pub(crate) fn into_unlocked(mut self) -> Self {
        loop {
            self = match self {
                Self::Automation(inner_auto) => match *inner_auto {
                    AutomationCommand::WithLockedAutomation(inner) => *inner,
                    other => return Self::Automation(Box::new(other)),
                },
                other => return other,
            };
        }
    }

    /// Mutably inspect the underlying command inside any `WithLockedAutomation` wrapper.
    pub(crate) fn with_unlocked_mut<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        if let Self::Automation(inner_auto) = self
            && let AutomationCommand::WithLockedAutomation(inner) = inner_auto.as_mut()
        {
            return inner.with_unlocked_mut(f);
        }
        f(self)
    }

    /// Structural section edits use fenced resident preparation/publication.
    /// Metadata edits and marker merging do not alter musical material.
    pub fn requires_section_publication(&self) -> bool {
        matches!(
            self.unwrap_locked().as_section(),
            Some(
                SectionCommand::ReorderSectionBefore { .. }
                    | SectionCommand::ReorderSectionAfter { .. }
                    | SectionCommand::ResizeArrangementSection { .. }
                    | SectionCommand::ResizeArrangementSectionEdge { .. }
                    | SectionCommand::ResizeArrangementSectionBoundary {
                        marker_only: false,
                        ..
                    }
                    | SectionCommand::DeleteArrangementSection(_)
                    | SectionCommand::DeleteArrangementTime { .. }
                    | SectionCommand::DuplicateArrangementSection(_)
                    | SectionCommand::DuplicateArrangementTime { .. }
                    | SectionCommand::CopyConsoleSceneToArrangement { .. }
                    | SectionCommand::InsertArrangementTime { .. }
                    | SectionCommand::DuplicateArrangementSectionAt { .. }
                    | SectionCommand::AppendArrangementSectionCopy { .. }
                    | SectionCommand::MoveArrangementSectionBeyondEnd { .. }
                    | SectionCommand::ReplaceArrangementSection { .. }
                    | SectionCommand::PasteArrangementSection { .. }
            )
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instrument_load_placement_reports_replacement_target_only_for_replace() {
        let device = DeviceId(7);
        assert_eq!(InstrumentLoadPlacement::First.replacement(), None);
        assert_eq!(InstrumentLoadPlacement::Append.replacement(), None);
        assert_eq!(
            InstrumentLoadPlacement::Replace(device).replacement(),
            Some(device)
        );
    }

    #[test]
    fn requires_section_publication_distinguishes_structural_from_marker_only_edits() {
        let structural = Command::from(SectionCommand::DeleteArrangementSection(crate::SectionId(
            1,
        )));
        assert!(structural.requires_section_publication());

        let marker_only = Command::from(SectionCommand::ResizeArrangementSectionBoundary {
            left: crate::SectionId(1),
            right: crate::SectionId(2),
            boundary: crate::BeatTime::from_quarters(4).unwrap(),
            marker_only: true,
        });
        assert!(!marker_only.requires_section_publication());

        let non_section = Command::from(TrackCommand::ToggleLoopRegion);
        assert!(!non_section.requires_section_publication());
    }

    #[test]
    fn command_is_pointer_sized_via_boxed_domain_sub_enums() {
        assert!(
            std::mem::size_of::<Command>() <= 24,
            "Command stack size regressed to {} bytes",
            std::mem::size_of::<Command>()
        );
    }
}
