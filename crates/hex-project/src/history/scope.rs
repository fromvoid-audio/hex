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
    use crate::{AutomationCommand, ClipCommand, MidiCommand, TrackCommand};

    match command {
        Command::Track(c) => match c.as_ref() {
            TrackCommand::Gain { .. }
            | TrackCommand::GainBy { .. }
            | TrackCommand::SetTrackGains { .. }
            | TrackCommand::Balance { .. }
            | TrackCommand::BalanceBy { .. }
            | TrackCommand::MasterGain { .. }
            | TrackCommand::MasterGainBy { .. }
            | TrackCommand::SetTargetGain { .. }
            | TrackCommand::Mute { .. }
            | TrackCommand::ToggleMute(..)
            | TrackCommand::ToggleTracksMute(..)
            | TrackCommand::ToggleSolo { .. }
            | TrackCommand::ToggleSoloTracks { .. }
            | TrackCommand::IsolateSoloTracks { .. }
            | TrackCommand::ClearAllSolos
            | TrackCommand::ToggleSoloLock { .. }
            | TrackCommand::ToggleSoloLockTracks { .. }
            | TrackCommand::ToggleProcessingBypass { .. }
            | TrackCommand::ToggleMainProcessingBypass
            | TrackCommand::ToggleMainMono
            | TrackCommand::ReturnGain { .. }
            | TrackCommand::SetReturnPreFader { .. }
            | TrackCommand::ToggleReturnMute(_)
            | TrackCommand::ReturnMute { .. } => CommandValidationScope::PureMixer,
            // Only a level change on an existing send preserves routing topology.
            TrackCommand::SetReturnSend {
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
            _ => CommandValidationScope::Full,
        },
        Command::Automation(c) => match c.as_ref() {
            AutomationCommand::SetTrackMixerAutomation {
                track,
                target: crate::MixerLaneTarget::Balance | crate::MixerLaneTarget::Mute,
                ..
            } => CommandValidationScope::TrackMixerAutomation(*track),
            AutomationCommand::SetAutomationMode { .. }
            | AutomationCommand::SetAutomationModes { .. } => CommandValidationScope::PureMixer,
            _ => CommandValidationScope::Full,
        },
        Command::Midi(c) => match c.as_ref() {
            MidiCommand::SetMidiExpressionLane { .. }
            | MidiCommand::SetMidiNoteExpression { .. } => {
                CommandValidationScope::MidiExpressionOnly
            }
            MidiCommand::AddMidiNote { .. }
            | MidiCommand::AddMidiNotes { .. }
            | MidiCommand::EditMidiNotesWithExpression { .. }
            | MidiCommand::AddMidiNotesWithExpression { .. }
            | MidiCommand::UpdateMidiNote { .. }
            | MidiCommand::UpdateMidiNotes { .. }
            | MidiCommand::EditMidiNotes { .. }
            | MidiCommand::SetMidiNotesActive { .. }
            | MidiCommand::RemoveMidiNote(_)
            | MidiCommand::RemoveMidiNotes { .. } => CommandValidationScope::MidiNotesOnly,
            _ => CommandValidationScope::Full,
        },
        Command::Clip(c) if project.edits_console_audio_body(c) => CommandValidationScope::Full,
        Command::Clip(c) => match c.as_ref() {
            ClipCommand::PlaceClip { .. }
            | ClipCommand::MoveClip { .. }
            | ClipCommand::MoveClipWithOverwrite { .. }
            | ClipCommand::MoveClipsWithOverwrite { .. }
            | ClipCommand::NudgeClip { .. }
            | ClipCommand::TrimClip { .. }
            | ClipCommand::TrimClipEdge { .. }
            | ClipCommand::TrimClipEndBy { .. }
            | ClipCommand::TrimClipFadeEdge { .. }
            | ClipCommand::SetClipFadeEnvelope { .. }
            | ClipCommand::SetClipFades { .. }
            | ClipCommand::SetClipLooping { .. }
            | ClipCommand::SetClipSourcePhase { .. }
            | ClipCommand::SplitClip { .. }
            | ClipCommand::SplitWithAutoFade {
                target: crate::SplitTarget::Clip { .. },
                ..
            }
            | ClipCommand::FadeUnfadedClips { .. }
            | ClipCommand::RemoveClip(_)
                if project.auto_first_section() == crate::AutoFirstSection::Manual =>
            {
                CommandValidationScope::ArrangementAudioClips
            }
            _ => CommandValidationScope::Full,
        },
        Command::Device(_) | Command::Section(_) | Command::Routing(_) => {
            CommandValidationScope::Full
        }
    }
}

/// Fast pre-clone check for common scalar mixer no-ops.
/// Returns `true` only when the target exists and already has the exact requested value,
/// guaranteeing `apply()` would succeed with `Created::None` and zero state change.
pub(super) fn is_pure_mixer_noop(project: &Project, command: &Command) -> bool {
    use crate::{AutomationCommand, TrackCommand};

    if let Command::Automation(cmd) = command {
        return match cmd.as_ref() {
            AutomationCommand::SetAutomationMode { owner, mode } => {
                project.automation_mode(*owner) == Some(*mode)
            }
            _ => false,
        };
    }
    let Some(track_cmd) = command.as_track() else {
        return false;
    };
    match track_cmd {
        TrackCommand::Gain { track, gain } => project
            .track(*track)
            .is_some_and(|t| crate::track_gain_group::eligible(t) && t.gain() == *gain),
        TrackCommand::Balance { track, balance } => {
            balance.is_finite()
                && project
                    .track(*track)
                    .is_some_and(|t| t.balance() == *balance)
        }
        TrackCommand::MasterGain { gain } => gain.is_finite() && project.master_gain() == *gain,
        TrackCommand::SetTargetGain { target_db } => match target_db {
            None => project.target_gain_db().is_none(),
            Some(db) => crate::validate_target_gain_db(*db)
                .ok()
                .is_some_and(|normalized| {
                    project.target_gain_db().map(f32::to_bits) == Some(normalized.to_bits())
                }),
        },
        TrackCommand::Mute { track, muted } => {
            project.track(*track).is_some_and(|t| t.muted() == *muted)
        }
        TrackCommand::ReturnGain { return_track, gain } => {
            gain.is_finite()
                && project
                    .return_tracks()
                    .iter()
                    .find(|bus| bus.id() == *return_track)
                    .is_some_and(|bus| bus.gain() == *gain)
        }
        TrackCommand::ReturnMute {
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
        || before.target_gain_db().map(f32::to_bits) != after.target_gain_db().map(f32::to_bits)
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
                || a.solo_locked() != b.solo_locked()
                || a.processing_bypassed() != b.processing_bypassed()
                || a.automation_mode() != b.automation_mode()
                || a.sends() != b.sends())
    }) {
        return true;
    }
    if before.main_processing_bypassed() != after.main_processing_bypassed()
        || before.main_mono() != after.main_mono()
        || before.main_automation_mode() != after.main_automation_mode()
    {
        return true;
    }
    before
        .return_tracks()
        .iter()
        .zip(after.return_tracks())
        .any(|(a, b)| {
            a.gain() != b.gain()
                || a.muted() != b.muted()
                || a.pre_fader() != b.pre_fader()
                || a.automation_mode() != b.automation_mode()
        })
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
    if target.next_id < current.next_id {
        return true;
    }
    let mut current_by_id: Option<std::collections::HashMap<crate::TrackId, &crate::Track>> = None;
    for (index, track) in target.tracks.iter().enumerate() {
        let old = match current.tracks.get(index) {
            Some(candidate) if candidate.id == track.id => Some(candidate),
            _ => {
                let map = current_by_id
                    .get_or_insert_with(|| current.tracks.iter().map(|t| (t.id, t)).collect());
                map.get(&track.id).copied()
            }
        };
        if old.is_some_and(|old| {
            !track.ptr_eq(old) && track.gain_lane.recording_epoch < old.gain_lane.recording_epoch
        }) {
            return true;
        }
    }
    false
}
