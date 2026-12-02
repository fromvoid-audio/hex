//! Validation and diff scoping helpers for canonical commands and history edges.
use super::*;

/// Validation and diff scope for a single canonical command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CommandValidationScope {
    /// Pure scalar mixer / mute / solo / send-level edit that cannot alter tracks,
    /// clips, devices, routing topology, or occupancy invariants.
    PureMixer,
    /// Single-track mixer automation lane edit (balance/mute/send) already
    /// validated by `set_track_mixer_automation`; cannot alter clips, devices,
    /// routing topology, or occupancy invariants.
    TrackMixerAutomation(crate::TrackId),
    /// Arrangement MIDI note edit that cannot alter audio clips, devices, routing,
    /// or track hierarchy invariants (when clip aliases did not expand).
    MidiNotesOnly,
    /// MIDI expression lane or per-note expression edit validated in place by
    /// `apply`; cannot alter note timing occupancy, audio clips, devices, or routing.
    MidiExpressionOnly,
    /// Pure Arrangement clip edit that only mutates track clip lists and clip
    /// aliases; cannot alter tracks, assets, devices, sidechains, routes,
    /// hierarchy, or Console cells.
    ArrangementAudioClips,
    /// General command requiring full project validation and structural diff.
    Full,
}

pub(super) fn command_validation_scope(
    project: &Project,
    command: &Command,
) -> CommandValidationScope {
    match command {
        Command::Gain { .. }
        | Command::GainBy { .. }
        | Command::SetTrackGains { .. }
        | Command::Balance { .. }
        | Command::BalanceBy { .. }
        | Command::MasterGain { .. }
        | Command::MasterGainBy { .. }
        | Command::Mute { .. }
        | Command::ToggleMute(..)
        | Command::ToggleTracksMute(..)
        | Command::ToggleSolo { .. }
        | Command::ToggleSoloTracks { .. }
        | Command::ReturnGain { .. }
        | Command::ReturnMute { .. } => CommandValidationScope::PureMixer,
        // Only a level change on an existing send preserves routing topology.
        Command::SetReturnSend {
            track,
            return_track,
            gain,
        } if *gain > 0.0
            && project.track(*track).is_some_and(|t| {
                t.sends()
                    .iter()
                    .any(|send| send.return_track() == *return_track)
            }) =>
        {
            CommandValidationScope::PureMixer
        }
        Command::SetTrackMixerAutomation { track, .. } => {
            CommandValidationScope::TrackMixerAutomation(*track)
        }
        Command::SetMidiExpressionLane { .. } | Command::SetMidiNoteExpression { .. } => {
            CommandValidationScope::MidiExpressionOnly
        }
        Command::AddMidiNote { .. }
        | Command::AddMidiNotes { .. }
        | Command::EditMidiNotesWithExpression { .. }
        | Command::AddMidiNotesWithExpression { .. }
        | Command::UpdateMidiNote { .. }
        | Command::UpdateMidiNotes { .. }
        | Command::EditMidiNotes { .. }
        | Command::SetMidiNotesActive { .. }
        | Command::RemoveMidiNote(_)
        | Command::RemoveMidiNotes { .. } => CommandValidationScope::MidiNotesOnly,
        Command::PlaceClip { .. }
        | Command::MoveClip { .. }
        | Command::MoveClipWithOverwrite { .. }
        | Command::MoveClipsWithOverwrite { .. }
        | Command::NudgeClip { .. }
        | Command::TrimClip { .. }
        | Command::TrimClipEdge { .. }
        | Command::TrimClipEndBy { .. }
        | Command::TrimClipFadeEdge { .. }
        | Command::SetClipFadeEnvelope { .. }
        | Command::SetClipFades { .. }
        | Command::SetClipLooping { .. }
        | Command::SetClipSourcePhase { .. }
        | Command::SplitClip { .. }
        | Command::RemoveClip(_)
            if project.auto_first_section() == crate::AutoFirstSection::Manual =>
        {
            CommandValidationScope::ArrangementAudioClips
        }
        _ => CommandValidationScope::Full,
    }
}

/// Fast pre-clone check for common scalar mixer no-ops.
/// Returns `true` only when the target exists and already has the exact requested value,
/// guaranteeing `apply()` would succeed with `Created::None` and zero state change.
pub(super) fn is_pure_mixer_noop(project: &Project, command: &Command) -> bool {
    match command {
        Command::Gain { track, gain } => project
            .track(*track)
            .is_some_and(|t| crate::track_gain_group::eligible(t) && t.gain() == *gain),
        Command::Balance { track, balance } => {
            balance.is_finite()
                && project
                    .track(*track)
                    .is_some_and(|t| t.balance() == *balance)
        }
        Command::MasterGain { gain } => gain.is_finite() && project.master_gain() == *gain,
        Command::Mute { track, muted } => {
            project.track(*track).is_some_and(|t| t.muted() == *muted)
        }
        Command::ReturnGain { return_track, gain } => {
            gain.is_finite()
                && project
                    .return_tracks()
                    .iter()
                    .find(|bus| bus.id() == *return_track)
                    .is_some_and(|bus| bus.gain() == *gain)
        }
        Command::ReturnMute {
            return_track,
            muted,
        } => project
            .return_tracks()
            .iter()
            .find(|bus| bus.id() == *return_track)
            .is_some_and(|bus| bus.muted() == *muted),
        _ => false,
    }
}

/// O(tracks + returns) diff for `PureMixer` commands, avoiding full-project `PartialEq`.
pub(super) fn pure_mixer_changed(before: &Project, after: &Project) -> bool {
    if before.master_gain() != after.master_gain()
        || before.tracks().len() != after.tracks().len()
        || before.return_tracks().len() != after.return_tracks().len()
    {
        return true;
    }
    if before.tracks().iter().zip(after.tracks()).any(|(a, b)| {
        !a.ptr_eq(b)
            && (a.gain() != b.gain()
                || a.balance() != b.balance()
                || a.muted() != b.muted()
                || a.soloed() != b.soloed()
                || a.sends() != b.sends())
    }) {
        return true;
    }
    before
        .return_tracks()
        .iter()
        .zip(after.return_tracks())
        .any(|(a, b)| a.gain() != b.gain() || a.muted() != b.muted())
}

/// Scoped diff for `TrackMixerAutomation` commands, comparing only the target track's lanes.
pub(super) fn track_mixer_automation_changed(
    before: &Project,
    after: &Project,
    track: crate::TrackId,
) -> bool {
    let (Some(a), Some(b)) = (before.track(track), after.track(track)) else {
        return true;
    };
    !a.ptr_eq(b)
        && (a.balance_lane() != b.balance_lane()
            || a.mute_lane() != b.mute_lane()
            || a.send_lanes() != b.send_lanes())
}

/// Scoped diff for `MidiNotesOnly` / `MidiExpressionOnly` commands.
pub(super) fn midi_notes_changed(before: &Project, after: &Project) -> bool {
    before.next_id != after.next_id
        || before.tracks().len() != after.tracks().len()
        || before.session() != after.session()
        || before
            .tracks()
            .iter()
            .zip(after.tracks())
            .any(|(a, b)| !a.ptr_eq(b) && a.midi_clips() != b.midi_clips())
}

/// Scoped diff for `ArrangementAudioClips` commands, skipping unchanged CoW tracks.
pub(super) fn arrangement_audio_clips_changed(before: &Project, after: &Project) -> bool {
    before.next_id != after.next_id
        || before.tracks().len() != after.tracks().len()
        || before.aliases != after.aliases
        || before.tracks().iter().zip(after.tracks()).any(|(a, b)| {
            !a.ptr_eq(b) && (a.clips() != b.clips() || a.midi_clips() != b.midi_clips())
        })
}

pub(super) fn needs_history_normalization(target: &Project, current: &Project) -> bool {
    target.next_id < current.next_id
        || target.tracks.iter().any(|track| {
            current.track(track.id).is_some_and(|old| {
                !track.ptr_eq(old)
                    && track.gain_lane.recording_epoch < old.gain_lane.recording_epoch
            })
        })
}
