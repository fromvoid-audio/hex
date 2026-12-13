//! Audition target classification, edit resolution, and memory-accounting helpers.

use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::service) enum Target {
    Sample(ArrangementSampleAudition),
    Stretch(ArrangementStretchAudition),
    PlayStart(ArrangementPlayStartAudition),
    Move(ArrangementMoveAudition),
    Gain(ArrangementGainAudition),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::service) enum Kind {
    Sample,
    Stretch,
    PlayStart,
    Move,
    Gain,
}

impl Target {
    pub(super) fn kind(&self) -> Kind {
        match self {
            Self::Sample(_) => Kind::Sample,
            Self::Stretch(_) => Kind::Stretch,
            Self::PlayStart(_) => Kind::PlayStart,
            Self::Move(_) => Kind::Move,
            Self::Gain(_) => Kind::Gain,
        }
    }

    pub(in crate::service) fn context(&self) -> hex_engine::AudioSourceContext {
        match self {
            Self::Sample(target) => target.context,
            Self::Stretch(target) => target.context,
            Self::PlayStart(target) => target.context,
            Self::Move(target) => target.context,
            Self::Gain(target) => target.context,
        }
    }

    pub(in crate::service) fn move_identity(&self) -> Option<ClipMovePreviewIdentity> {
        match self {
            Self::Move(target) => Some(target.identity()),
            _ => None,
        }
    }

    pub(in crate::service) fn command(&self) -> Command {
        match self {
            Self::Sample(target) => target.command(),
            Self::Stretch(target) => {
                Command::from(hex_project::ClipCommand::StretchAudioClipEdge {
                    clip: target.clip,
                    edge: target.edge,
                    frame: target.frame,
                })
            }
            Self::PlayStart(target) => target.edit.command(),
            Self::Gain(target) => target.edit.command(),
            Self::Move(target) => match &target.destination {
                ArrangementMoveDestination::Existing(track) => {
                    match (target.clips.len(), target.mode, target.position) {
                        (_, ArrangementMoveMode::AliasCopy, position) => {
                            Command::from(hex_project::ClipCommand::DuplicateAliasClipsAt {
                                clips: target.clips.to_vec(),
                                anchor: target.anchor,
                                track: *track,
                                position,
                            })
                        }
                        (
                            1,
                            ArrangementMoveMode::Move,
                            hex_project::ClipGroupPosition::Audio(start),
                        ) => Command::from(hex_project::ClipCommand::MoveClipWithOverwrite {
                            clip: target.anchor,
                            track: *track,
                            start,
                        }),
                        (
                            1,
                            ArrangementMoveMode::Move,
                            hex_project::ClipGroupPosition::Midi(start),
                        ) => Command::from(hex_project::MidiCommand::MoveMidiClipWithOverwrite {
                            clip: target.anchor,
                            track: *track,
                            start,
                        }),
                        (
                            1,
                            ArrangementMoveMode::Copy,
                            hex_project::ClipGroupPosition::Audio(start),
                        ) => Command::from(hex_project::ClipCommand::CopyClipTo {
                            clip: target.anchor,
                            track: *track,
                            start,
                        }),
                        (
                            1,
                            ArrangementMoveMode::Copy,
                            hex_project::ClipGroupPosition::Midi(start),
                        ) => Command::from(hex_project::MidiCommand::CopyMidiClipTo {
                            clip: target.anchor,
                            track: *track,
                            start,
                        }),
                        (_, mode, position) => {
                            Command::from(hex_project::ClipCommand::MoveClipsWithOverwrite {
                                clips: target.clips.to_vec(),
                                anchor: target.anchor,
                                track: *track,
                                position,
                                copy: mode == ArrangementMoveMode::Copy,
                            })
                        }
                    }
                }
                ArrangementMoveDestination::NewTrack(destination) => {
                    let name = destination.name.to_string();
                    let before_track = destination.before_track;
                    let initial_gain = Some(f32::from_bits(destination.gain_bits));
                    let clip = target.anchor;
                    if target.clips.len() > 1 {
                        return match target.mode {
                            ArrangementMoveMode::AliasCopy => Command::from(
                                hex_project::ClipCommand::DuplicateAliasClipsToNewTracks {
                                    clips: target.clips.to_vec(),
                                    anchor: target.anchor,
                                    before_track,
                                    position: target.position,
                                    initial_gain,
                                },
                            ),
                            ArrangementMoveMode::Move | ArrangementMoveMode::Copy => {
                                Command::from(hex_project::ClipCommand::MoveClipsToNewTracks {
                                    clips: target.clips.to_vec(),
                                    anchor: target.anchor,
                                    before_track,
                                    position: target.position,
                                    copy: target.mode == ArrangementMoveMode::Copy,
                                    initial_gain,
                                })
                            }
                        };
                    }
                    match (target.mode, target.position) {
                        (ArrangementMoveMode::AliasCopy, position) => {
                            Command::from(hex_project::ClipCommand::DuplicateAliasClipToNewTrack {
                                clip,
                                name,
                                before_track,
                                position,
                                initial_gain,
                            })
                        }
                        (
                            ArrangementMoveMode::Move,
                            hex_project::ClipGroupPosition::Audio(start),
                        ) => Command::from(hex_project::ClipCommand::MoveClipToNewTrack {
                            clip,
                            name,
                            before_track,
                            start,
                            initial_gain,
                        }),
                        (
                            ArrangementMoveMode::Move,
                            hex_project::ClipGroupPosition::Midi(start),
                        ) => Command::from(hex_project::MidiCommand::MoveMidiClipToNewTrack {
                            clip,
                            name,
                            before_track,
                            start,
                            initial_gain,
                        }),
                        (
                            ArrangementMoveMode::Copy,
                            hex_project::ClipGroupPosition::Audio(start),
                        ) => Command::from(hex_project::ClipCommand::CopyClipToNewTrack {
                            clip,
                            name,
                            before_track,
                            start,
                            initial_gain,
                        }),
                        (
                            ArrangementMoveMode::Copy,
                            hex_project::ClipGroupPosition::Midi(start),
                        ) => Command::from(hex_project::MidiCommand::CopyMidiClipToNewTrack {
                            clip,
                            name,
                            before_track,
                            start,
                            initial_gain,
                        }),
                    }
                }
            },
        }
    }

    pub(super) fn same_gesture(&self, other: &Self) -> bool {
        if self.context() != other.context() {
            return false;
        }
        match (self, other) {
            (Self::Sample(a), Self::Sample(b)) => a == b,
            (Self::Stretch(a), Self::Stretch(b)) => a.clip == b.clip && a.edge == b.edge,
            (Self::PlayStart(a), Self::PlayStart(b)) => a.edit.clip() == b.edit.clip(),
            (Self::Move(a), Self::Move(b)) => {
                a.gesture == b.gesture && a.anchor == b.anchor && a.clips == b.clips
            }
            (Self::Gain(a), Self::Gain(b)) => a.edit.same_gesture(&b.edit),
            _ => false,
        }
    }

    pub(in crate::service) fn matches_release(&self, request: &Request) -> bool {
        if let (
            Self::Move(target),
            Request::MoveExistingClips {
                project_generation,
                revision,
                command,
            },
        ) = (self, request)
        {
            use hex_project::{ClipCommand, MidiCommand};
            let new_track_command = match command {
                Command::Clip(cmd) => matches!(
                    cmd.as_ref(),
                    ClipCommand::MoveClipToNewTrack { .. }
                        | ClipCommand::CopyClipToNewTrack { .. }
                        | ClipCommand::DuplicateAliasClipToNewTrack { .. }
                        | ClipCommand::MoveClipsToNewTracks { .. }
                        | ClipCommand::DuplicateAliasClipsToNewTracks { .. }
                ),
                Command::Midi(cmd) => matches!(
                    cmd.as_ref(),
                    MidiCommand::MoveMidiClipToNewTrack { .. }
                        | MidiCommand::CopyMidiClipToNewTrack { .. }
                ),
                _ => false,
            };
            return *project_generation == target.context.project_generation
                && *revision == target.context.editor_revision
                && new_track_command
                    == matches!(target.destination, ArrangementMoveDestination::NewTrack(_))
                && match command {
                    Command::Clip(cmd) => match cmd.as_ref() {
                        ClipCommand::MoveClipsWithOverwrite { clips, anchor, .. }
                        | ClipCommand::MoveClipsToNewTracks { clips, anchor, .. }
                        | ClipCommand::DuplicateAliasClipsAt { clips, anchor, .. }
                        | ClipCommand::DuplicateAliasClipsToNewTracks { clips, anchor, .. } => {
                            *anchor == target.anchor && clips.as_slice() == target.clips.as_ref()
                        }
                        ClipCommand::MoveClipWithOverwrite { clip, .. }
                        | ClipCommand::CopyClipTo { clip, .. }
                        | ClipCommand::MoveClipToNewTrack { clip, .. }
                        | ClipCommand::CopyClipToNewTrack { clip, .. }
                        | ClipCommand::DuplicateAliasClipToNewTrack { clip, .. } => {
                            target.clips.len() == 1 && *clip == target.anchor
                        }
                        _ => false,
                    },
                    Command::Midi(cmd) => match cmd.as_ref() {
                        MidiCommand::MoveMidiClipWithOverwrite { clip, .. }
                        | MidiCommand::CopyMidiClipTo { clip, .. }
                        | MidiCommand::MoveMidiClipToNewTrack { clip, .. }
                        | MidiCommand::CopyMidiClipToNewTrack { clip, .. } => {
                            target.clips.len() == 1 && *clip == target.anchor
                        }
                        _ => false,
                    },
                    _ => false,
                };
        }
        let Request::Edit(command) = request else {
            return false;
        };
        match self {
            Self::Sample(target) => matches!(
                command.as_clip(),
                Some(hex_project::ClipCommand::ReplaceAudioClipAsset {clip, expected_asset, asset})
                    if (*clip, *expected_asset, *asset) == (target.clip, target.expected_asset, target.asset)
            ),
            Self::Stretch(_) => matches!(
                command.as_clip(),
                Some(
                    hex_project::ClipCommand::StretchAudioClipEdge { .. }
                        | hex_project::ClipCommand::TrimClipEdge { .. }
                )
            ),
            Self::PlayStart(target) => PlayStartEdit::from_command(command)
                .is_some_and(|edit| edit.clip() == target.edit.clip()),
            Self::Move(_) => false,
            Self::Gain(target) => target.edit.matches_release(command),
        }
    }

    pub(in crate::service) fn retained_bytes(&self) -> usize {
        match self {
            Self::Gain(target) => target.edit.retained_bytes(),
            Self::Move(target) => target
                .clips
                .len()
                .saturating_mul(std::mem::size_of::<ClipId>())
                .saturating_add(2 * std::mem::size_of::<usize>())
                .saturating_add(match &target.destination {
                    ArrangementMoveDestination::NewTrack(destination) => destination
                        .name
                        .len()
                        .saturating_add(2 * std::mem::size_of::<usize>()),
                    ArrangementMoveDestination::Existing(_) => 0,
                }),
            _ => 0,
        }
    }
}
