//! Audition target classification, edit resolution, and memory-accounting helpers.

use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::service) enum Target {
    Variation(ArrangementVariationAudition),
    Sample(ArrangementSampleAudition),
    File(ArrangementFileAudition),
    Sampler(SamplerFileAudition),
    SamplerEdit(SamplerAudition),
    Stretch(ArrangementStretchAudition),
    PlayStart(ArrangementPlayStartAudition),
    Move(ArrangementMoveAudition),
    Gain(ArrangementGainAudition),
    Automation(ArrangementAutomationAudition),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::service) enum Kind {
    Variation,
    Sample,
    SamplerEdit,
    Stretch,
    PlayStart,
    Move,
    Gain,
    Automation,
}

impl Target {
    pub(super) fn kind(&self) -> Kind {
        match self {
            Self::Variation(_) => Kind::Variation,
            Self::Sample(_) | Self::File(_) | Self::Sampler(_) => Kind::Sample,
            Self::SamplerEdit(_) => Kind::SamplerEdit,
            Self::Stretch(_) => Kind::Stretch,
            Self::PlayStart(_) => Kind::PlayStart,
            Self::Move(_) => Kind::Move,
            Self::Gain(_) => Kind::Gain,
            Self::Automation(_) => Kind::Automation,
        }
    }

    pub(in crate::service) fn context(&self) -> hex_engine::AudioSourceContext {
        match self {
            Self::Variation(target) => target.context,
            Self::Sample(target) => target.context,
            Self::File(target) => target.context,
            Self::Sampler(target) => target.context,
            Self::SamplerEdit(target) => target.context,
            Self::Stretch(target) => target.context,
            Self::PlayStart(target) => target.context,
            Self::Move(target) => target.context,
            Self::Gain(target) => target.context,
            Self::Automation(target) => target.context,
        }
    }

    pub(in crate::service) fn move_identity(&self) -> Option<ClipMovePreviewIdentity> {
        match self {
            Self::Move(target) => Some(target.identity()),
            _ => None,
        }
    }

    pub(in crate::service) fn edit(&self) -> resident_preview::Edit {
        resident_preview::Edit::Command(match self {
            Self::SamplerEdit(target) => return resident_preview::Edit::SamplerControl(*target),
            Self::Sampler(target) => return resident_preview::Edit::Sampler(target.clone()),
            Self::File(target) => return resident_preview::Edit::File(target.clone()),
            Self::Variation(target) => target.command(),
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
            Self::Automation(lane) => crate::service::device_automation_control::replace_lane(
                lane.track,
                lane.device,
                lane.target,
                lane.points.to_vec(),
            ),
            Self::Move(target) => target.command(),
        })
    }

    pub(super) fn same_gesture(&self, other: &Self) -> bool {
        if self.context() != other.context() {
            return false;
        }
        match (self, other) {
            (Self::Variation(a), Self::Variation(b)) => a == b,
            (Self::Sample(a), Self::Sample(b)) => a == b,
            (Self::SamplerEdit(a), Self::SamplerEdit(b)) => a.same_gesture(*b),
            (Self::Sampler(a), Self::Sampler(b)) => a == b,
            (Self::File(a), Self::File(b)) => a == b,
            (Self::Stretch(a), Self::Stretch(b)) => a.clip == b.clip && a.edge == b.edge,
            (Self::PlayStart(a), Self::PlayStart(b)) => a.edit.clip() == b.edit.clip(),
            (Self::Move(a), Self::Move(b)) => {
                a.gesture == b.gesture && a.anchor == b.anchor && a.clips == b.clips
            }
            (Self::Automation(a), Self::Automation(b)) => {
                a.track == b.track
                    && a.device == b.device
                    && a.target == b.target
                    && a.vst3_class == b.vst3_class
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
                        | ClipCommand::MoveClipWithChain { .. }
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
                && (matches!(target.destination, ArrangementMoveDestination::Lifted)
                    || new_track_command
                        == matches!(target.destination, ArrangementMoveDestination::NewTrack(_)))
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
                        | ClipCommand::MoveClipWithChain { clip, .. }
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
        if let Self::Automation(lane) = self {
            // The final pointer position may differ from the last preview.
            return matches!(
                request,
                Request::DeviceAutomation {
                    project_generation, revision, track, device, target, vst3_class, ..
                } if *project_generation == lane.context.project_generation
                    && *revision == lane.context.editor_revision
                    && *track == lane.track
                    && *device == lane.device
                    && *target == lane.target
                    && *vst3_class == lane.vst3_class
            );
        }
        if let Self::SamplerEdit(edit) = self {
            return edit.matches_release(request);
        }
        if let Self::Sampler(file) = self {
            return matches!(request, Request::SamplerEdit(SamplerEdit::Replacement(edit))
                if edit.project_generation == file.context.project_generation
                    && edit.revision == file.context.editor_revision
                    && edit.owner == file.owner && edit.device == file.device
                    && edit.path == file.path);
        }
        if let Self::File(file) = self {
            return matches!(request, Request::ReplaceClipSampleFile {project_generation,revision,clip,event,expected_asset,path}
                if *project_generation == file.context.project_generation && *revision == file.context.editor_revision && *clip == file.clip && *event == file.event.map(hex_project::AudioEventSampleTarget::Replace) && *expected_asset == file.expected_asset && *path == file.path);
        }
        let Request::Edit(command) = request else {
            return false;
        };
        match self {
            Self::Variation(target) => target.matches(command),
            Self::Sample(target) => matches!(
                command.as_clip(),
                Some(hex_project::ClipCommand::ReplaceAudioClipAsset {clip, event, expected_asset, asset})
                    if *event == target.event.map(hex_project::AudioEventSampleTarget::Replace) && (*clip, *expected_asset, *asset) == (target.clip, target.expected_asset, target.asset)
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
            Self::SamplerEdit(_)
            | Self::Sampler(_)
            | Self::Move(_)
            | Self::File(_)
            | Self::Automation(_) => false,
            Self::Gain(target) => target.edit.matches_release(command),
        }
    }

    pub(in crate::service) fn retained_bytes(&self) -> usize {
        match self {
            Self::Variation(target) => match &target.edit {
                ClipVariation::Midi(notes) => std::mem::size_of_val(notes.as_ref())
                    .saturating_add(2 * std::mem::size_of::<usize>()),
                ClipVariation::Audio { .. } => 0,
            },
            Self::File(file) => file.path.capacity(),
            Self::Sampler(file) => file.path.capacity(),
            Self::Gain(target) => target.edit.retained_bytes(),
            Self::Automation(lane) => std::mem::size_of_val(lane.points.as_ref())
                .saturating_add(2 * std::mem::size_of::<usize>()),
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
                    ArrangementMoveDestination::Lifted
                    | ArrangementMoveDestination::Existing(_) => 0,
                }),
            _ => 0,
        }
    }
}

impl ArrangementMoveAudition {
    pub(in crate::service) fn command(&self) -> Command {
        match &self.destination {
            ArrangementMoveDestination::Lifted => {
                Command::from(hex_project::ClipCommand::EditClips {
                    clips: self.clips.to_vec(),
                    edit: hex_project::ClipEdit::Active { active: false },
                })
            }
            ArrangementMoveDestination::Existing(track) => {
                match (self.clips.len(), self.mode, self.position) {
                    (_, ArrangementMoveMode::AliasCopy, position) => {
                        Command::from(hex_project::ClipCommand::DuplicateAliasClipsAt {
                            clips: self.clips.to_vec(),
                            anchor: self.anchor,
                            track: *track,
                            position,
                        })
                    }
                    (
                        1,
                        ArrangementMoveMode::Move,
                        hex_project::ClipGroupPosition::Audio(start),
                    ) => Command::from(hex_project::ClipCommand::MoveClipWithOverwrite {
                        clip: self.anchor,
                        track: *track,
                        start,
                    }),
                    (1, ArrangementMoveMode::Move, hex_project::ClipGroupPosition::Midi(start)) => {
                        Command::from(hex_project::MidiCommand::MoveMidiClipWithOverwrite {
                            clip: self.anchor,
                            track: *track,
                            start,
                        })
                    }
                    (
                        1,
                        ArrangementMoveMode::Copy,
                        hex_project::ClipGroupPosition::Audio(start),
                    ) => Command::from(hex_project::ClipCommand::CopyClipTo {
                        clip: self.anchor,
                        track: *track,
                        start,
                    }),
                    (1, ArrangementMoveMode::Copy, hex_project::ClipGroupPosition::Midi(start)) => {
                        Command::from(hex_project::MidiCommand::CopyMidiClipTo {
                            clip: self.anchor,
                            track: *track,
                            start,
                        })
                    }
                    (_, mode, position) => {
                        Command::from(hex_project::ClipCommand::MoveClipsWithOverwrite {
                            clips: self.clips.to_vec(),
                            anchor: self.anchor,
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
                let clip = self.anchor;
                if self.clips.len() > 1 {
                    return match self.mode {
                        ArrangementMoveMode::AliasCopy => Command::from(
                            hex_project::ClipCommand::DuplicateAliasClipsToNewTracks {
                                clips: self.clips.to_vec(),
                                anchor: self.anchor,
                                before_track,
                                position: self.position,
                                initial_gain,
                            },
                        ),
                        ArrangementMoveMode::Move | ArrangementMoveMode::Copy => {
                            Command::from(hex_project::ClipCommand::MoveClipsToNewTracks {
                                clips: self.clips.to_vec(),
                                anchor: self.anchor,
                                before_track,
                                position: self.position,
                                copy: self.mode == ArrangementMoveMode::Copy,
                                initial_gain,
                            })
                        }
                    };
                }
                match (self.mode, self.position) {
                    (ArrangementMoveMode::AliasCopy, position) => {
                        Command::from(hex_project::ClipCommand::DuplicateAliasClipToNewTrack {
                            clip,
                            name,
                            before_track,
                            position,
                            initial_gain,
                        })
                    }
                    (ArrangementMoveMode::Move, hex_project::ClipGroupPosition::Audio(start)) => {
                        Command::from(hex_project::ClipCommand::MoveClipToNewTrack {
                            clip,
                            name,
                            before_track,
                            start,
                            initial_gain,
                        })
                    }
                    (ArrangementMoveMode::Move, hex_project::ClipGroupPosition::Midi(start)) => {
                        Command::from(hex_project::MidiCommand::MoveMidiClipToNewTrack {
                            clip,
                            name,
                            before_track,
                            start,
                            initial_gain,
                        })
                    }
                    (ArrangementMoveMode::Copy, hex_project::ClipGroupPosition::Audio(start)) => {
                        Command::from(hex_project::ClipCommand::CopyClipToNewTrack {
                            clip,
                            name,
                            before_track,
                            start,
                            initial_gain,
                        })
                    }
                    (ArrangementMoveMode::Copy, hex_project::ClipGroupPosition::Midi(start)) => {
                        Command::from(hex_project::MidiCommand::CopyMidiClipToNewTrack {
                            clip,
                            name,
                            before_track,
                            start,
                            initial_gain,
                        })
                    }
                }
            }
        }
    }
}
