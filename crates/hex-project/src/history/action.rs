//! Compact control-side intent. History never retains a command or a user's
//! file, clip or track name just to explain an undo.
use super::HistoryRemoval;
use crate::{
    ClipCommand as Clip, Command, DeviceCommand as Device, MidiCommand as Midi,
    TrackCommand as Track,
};

/// Every clip split, so a held cut can recognize the one it takes back.
const SPLIT_CLIP: &str = "split clip";

#[derive(Clone, Copy)]
pub(super) enum Action {
    Named(&'static str),
    Removal(HistoryRemoval),
    Clips(&'static str, usize),
    Batch(usize),
}

impl Action {
    pub(super) fn is_clip_split(self) -> bool {
        matches!(self, Self::Named(SPLIT_CLIP))
    }

    pub(super) fn describe(self) -> String {
        match self {
            Self::Named(label) => label.to_owned(),
            Self::Removal(HistoryRemoval::Track) => "remove track".into(),
            Self::Removal(HistoryRemoval::Tracks) => "remove tracks".into(),
            Self::Removal(HistoryRemoval::Device) => "remove device".into(),
            Self::Clips(verb, 1) => format!("{verb} clip"),
            Self::Clips(verb, count) => format!("{verb} {count} clips"),
            Self::Batch(count) => format!("{count} edits"),
        }
    }

    pub(super) fn command(command: &Command) -> Self {
        Self::Named(match command.unwrap_auto_group_color() {
            Command::Clip(command) => match command.as_ref() {
                Clip::MoveClipsWithOverwrite { clips, copy, .. }
                | Clip::MoveClipsToNewTracks { clips, copy, .. } => {
                    return Self::Clips(if *copy { "copy" } else { "move" }, clips.len());
                }
                Clip::MoveClip { .. }
                | Clip::MoveClipWithOverwrite { .. }
                | Clip::MoveClipToNewTrack { .. }
                | Clip::PlaceConsoleSelection {
                    target: crate::SessionColumnTarget::WithChain { .. },
                    ..
                }
                | Clip::TransferSessionClips { copy: false, .. }
                | Clip::MoveClipWithChain { .. }
                | Clip::NudgeClip { .. } => "move clip",
                Clip::PlaceConsoleSelection { .. }
                | Clip::TransferSessionClips { copy: true, .. }
                | Clip::CopyClipTo { .. }
                | Clip::CopyClipToNewTrack { .. } => "copy clip",
                Clip::DuplicateClip(_) => "duplicate clip",
                Clip::DuplicateClips(ids) => return Self::Clips("duplicate", ids.len()),
                Clip::DuplicateAliasClips(ids)
                | Clip::DuplicateAliasClipsAt { clips: ids, .. }
                | Clip::DuplicateAliasClipsToNewTracks { clips: ids, .. } => {
                    return Self::Clips("link", ids.len());
                }
                Clip::LoopTimeRange { .. } => "loop selected time",
                Clip::RegroupAudioLoop(_) => "regroup audio loop",
                Clip::GroupClips(ids) => return Self::Clips("group", ids.len()),
                Clip::ReverseClips(ids) => return Self::Clips("reverse", ids.len()),
                Clip::ImportAudioClipReplacement {
                    event: Some(crate::AudioEventSampleTarget::Place { .. }),
                    ..
                }
                | Clip::ReplaceAudioClipAsset {
                    event: Some(crate::AudioEventSampleTarget::Place { .. }),
                    ..
                } => "add audio event",
                Clip::ImportAudioClipReplacement { .. } | Clip::ReplaceAudioClipAsset { .. } => {
                    "replace clip sample"
                }
                Clip::RenameClip { .. } => "rename clip",
                Clip::RemoveClip(_) => "delete clip",
                Clip::CommitNormalizedAudio(_) => "normalize audio",
                Clip::CommitArrangementBounce { .. } => "bounce arrangement",
                Clip::SplitClip { .. }
                | Clip::SplitWithAutoFade { .. }
                | Clip::SplitTracksAtFrame { .. }
                | Clip::SplitTimeRange { .. } => SPLIT_CLIP,
                Clip::SplitWithoutShortPieces(inner) => return Self::command(inner),
                Clip::SetAudioClipGain { .. } => "change clip gain",
                Clip::SetAudioClipPitch { .. } => "change clip pitch",
                Clip::SetClipFades { .. } | Clip::SetClipFadeEnvelope { .. } => "edit fades",
                Clip::TrimClip { .. } | Clip::TrimClipEdge { .. } | Clip::TrimClipEndBy { .. } => {
                    "trim clip"
                }
                Clip::ImportAudioTrack { .. }
                | Clip::ImportPreparedAudioTrack { .. }
                | Clip::ImportPreparedAudioTrackAt { .. }
                | Clip::ImportPreparedAudioClip { .. }
                | Clip::ImportPreparedAudioClipWithOverwrite { .. }
                | Clip::ImportExistingAudio { .. }
                | Clip::ImportPreparedSessionAudioClip { .. } => "import audio",
                Clip::MoveTimeRange { .. } | Clip::MoveTimeRangeToNewTracks { .. } => {
                    "move time range"
                }
                Clip::PlaceConsolePerformance(..) => "record console jam",
                Clip::DeleteTimeRange { .. } => "delete time range",
                Clip::EditAudioEvents { .. } => "edit audio events",
                _ => "edit clip",
            },
            Command::Track(command) => match command.as_ref() {
                Track::AddTrack { .. }
                | Track::InsertTrack { .. }
                | Track::InsertDefaultTrack { .. }
                | Track::InsertDefaultTrackWithGain { .. } => "add track",
                Track::RemoveTrack(_) => return Self::Removal(HistoryRemoval::Track),
                Track::RemoveTracks(_) => return Self::Removal(HistoryRemoval::Tracks),
                Track::RenameTrack { .. } => "rename track",
                Track::MoveTrackBefore { .. } => "move track",
                Track::MoveTracksBefore { .. } => "move tracks",
                Track::GroupTracks { .. } => "group tracks",
                Track::Gain { .. } | Track::SetTrackGains { .. } => "change track gain",
                Track::Balance { .. } => "change pan",
                Track::Mute { .. } => "change mute",
                Track::SetProjectTempo { .. } | Track::SetTempoPoint { .. } => "change tempo",
                Track::SetMeterPoint { .. } => "change time signature",
                Track::EditGroove(_) => "edit groove pool",
                Track::SetTuning(_) => "change tuning",
                Track::RetrospectiveCapture { commands, .. }
                    if commands.iter().any(|command| {
                        matches!(command.as_clip(), Some(Clip::PlaceConsolePerformance(..)))
                    }) =>
                {
                    "record console jam"
                }
                _ => "edit track settings",
            },
            Command::Midi(command) => match command.as_ref() {
                Midi::AddMidiTrack { .. } => "add midi track",
                Midi::MoveMidiClip { .. }
                | Midi::MoveMidiClipWithOverwrite { .. }
                | Midi::MoveMidiClipToNewTrack { .. } => "move clip",
                Midi::CopyMidiClipTo { .. } | Midi::CopyMidiClipToNewTrack { .. } => "copy clip",
                Midi::SplitMidiClip { .. } => SPLIT_CLIP,
                Midi::RemoveMidiClip(_) => "delete clip",
                Midi::AddMidiNote { .. } => "add note",
                Midi::AddMidiNotes { .. } | Midi::AddMidiNotesWithExpression { .. } => "add notes",
                Midi::RemoveMidiNote(_) => "delete note",
                Midi::RemoveMidiNotes { .. } => "delete notes",
                _ => "edit midi",
            },
            Command::Device(command) => match command.as_ref() {
                Device::InsertMainDevice { .. }
                | Device::InsertDevice { .. }
                | Device::InsertDeviceInSection { .. } => "insert device",
                Device::MoveTrackDevice { .. }
                | Device::MoveDevice { .. }
                | Device::MoveMainDevice { .. } => "move device",
                Device::RemoveDevice(_) => return Self::Removal(HistoryRemoval::Device),
                Device::LoadInstrument { .. } | Device::InsertInstrument { .. } => {
                    "load instrument"
                }
                _ => "edit device",
            },
            Command::Section(_) => "edit section",
            Command::Routing(_) => "change routing",
            Command::Automation(_) => "edit automation",
        })
    }
}
