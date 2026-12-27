//! Canonical edit command definitions and exhaustive `Project::apply` dispatch.
mod clip;
mod command;
mod device;
mod track;

pub(crate) use clip::{
    interval_valid, preview_edge_trim, retained_audio_fragment, split_audio_fragment,
    split_clip_at, split_clip_at_tempo,
};
pub use command::{
    AutomationCommand, CapturedNoteBatch, ClipCommand, Command, Created, DeviceCommand,
    InstrumentAssetOwner, InstrumentLoadDestination, InstrumentLoadPlacement, LinkedSourceEdit,
    MidiCommand, MidiExpressiveNoteInsert, MidiNoteInsert, MidiNoteUpdate, RoutingCommand,
    SectionCommand, SplitTarget, TrackCommand, TrackDeviceSlot,
};
pub(crate) use track::{insert_track_before, insert_track_before_with_gain, name_valid, new_track};

use crate::{Invalid, Project};

impl Project {
    pub(crate) fn apply(&mut self, command: Command) -> Result<Created, Invalid> {
        let created = match command {
            Command::Track(cmd) => self.apply_track_command(*cmd),
            Command::Clip(cmd) => self.apply_clip_command(*cmd),
            Command::Midi(cmd) => self.apply_midi_command(*cmd),
            Command::Device(cmd) => self.apply_device_command(*cmd),
            Command::Section(cmd) => self.apply_section_command(*cmd),
            Command::Routing(cmd) => self.apply_routing_command(*cmd),
            Command::Automation(cmd) => self.apply_automation_command(*cmd),
        }?;
        self.retain_groove_links();
        Ok(created)
    }

    fn apply_section_command(&mut self, command: SectionCommand) -> Result<Created, Invalid> {
        match command {
            cmd @ (SectionCommand::SetReviewMarkers(_)
            | SectionCommand::AddArrangementLocator { .. }
            | SectionCommand::MoveArrangementLocator { .. }
            | SectionCommand::SetLocatorReview { .. }
            | SectionCommand::RenameArrangementLocator { .. }
            | SectionCommand::RemoveArrangementLocator(_)) => {
                crate::arrangement_locators::apply(self, cmd)
            }
            other => crate::arrangement_sections::apply(self, other),
        }
    }

    fn apply_midi_command(&mut self, command: MidiCommand) -> Result<Created, Invalid> {
        match command {
            MidiCommand::ReplaceMidiClipVolume { clip, volume } => {
                self.replace_midi_clip_volume(clip, volume)
            }
            MidiCommand::SetMidiClipGain { clip, gain } => self.set_midi_clip_gain(clip, gain),
            MidiCommand::CopyMidiClipToNewTrack {
                clip,
                name,
                before_track,
                start,
                initial_gain,
            } => {
                let track = insert_track_before_with_gain(self, name, before_track, initial_gain)?;
                crate::clip_copy::midi_to(self, clip, track, start)?;
                Ok(Created::Track(track))
            }
            MidiCommand::UpdateMidiNotesWithSourcePrefix {
                clip,
                prefix,
                notes,
            } => crate::midi_source_prefix::apply(self, clip, prefix, notes),
            MidiCommand::EditMidiNotesWithSourcePrefix {
                clip,
                prefix,
                remove,
                insert,
            } => {
                if insert.len() > crate::midi_note_capacity()
                    || remove.len() > crate::midi_note_capacity()
                {
                    return Err(Invalid("invalid midi edit batch size"));
                }
                crate::midi_source_prefix::prepend(
                    self,
                    clip,
                    prefix,
                    insert.iter().map(|n| n.start).min(),
                )?;
                crate::midi::apply(
                    self,
                    MidiCommand::EditMidiNotesWithSourceExtent {
                        clip,
                        remove,
                        insert,
                    },
                )
            }
            other => crate::midi::apply(self, other),
        }
    }

    // The editor stages this entire command on a private candidate. Only
    // performance edits belong here; never admit nested batches or resource edits.
    pub(super) fn apply_with_locked_automation(
        &mut self,
        mut command: Command,
    ) -> Result<Created, Invalid> {
        command = command.into_unlocked();
        let locked = crate::time_range::AutomationPolicy::Locked;
        match command {
            Command::Clip(clip_cmd) => match *clip_cmd {
                ClipCommand::DeleteTimeRange { range } => {
                    crate::time_range::clear_with_policy(self, &range, locked)
                }
                ClipCommand::PasteTimeRange {
                    clipboard,
                    track,
                    frame,
                } => crate::time_range::paste_with_policy(self, &clipboard, track, frame, locked),
                ClipCommand::PasteTimeRangeOnSourceTracks {
                    clipboard,
                    track,
                    frame,
                } => crate::time_range::paste_on_source_tracks_with_policy(
                    self, &clipboard, track, frame, locked,
                ),
                ClipCommand::PasteOverClips { clipboard, clips } => {
                    crate::time_range::paste_over_clips(self, &clipboard, &clips, locked)
                }
                ClipCommand::PasteTimeRangeInto { clipboard, target } => {
                    crate::time_range::paste_into_with_policy(self, &clipboard, &target, locked)
                }
                ClipCommand::InsertTimeRange {
                    clipboard,
                    track,
                    frame,
                } => crate::time_range::insert_with_policy(self, &clipboard, track, frame, locked),
                ClipCommand::InsertTimeRangeOnSourceTracks {
                    clipboard,
                    track,
                    frame,
                } => crate::time_range::insert_on_source_tracks_with_policy(
                    self, &clipboard, track, frame, locked,
                ),
                ClipCommand::MoveTimeRange {
                    range,
                    track,
                    frame,
                } => crate::time_range::move_range_with_policy(self, &range, track, frame, locked),
                ClipCommand::CopyTimeRangeTo {
                    range,
                    track,
                    frame,
                } => crate::time_range::copy_range_with_policy(self, &range, track, frame, locked),
                ClipCommand::MoveTimeRangeToNewTracks {
                    range,
                    before_track,
                    frame,
                    initial_gain,
                } => crate::time_range::move_range_to_new_tracks_with_policy(
                    self,
                    &range,
                    before_track,
                    frame,
                    initial_gain,
                    locked,
                ),
                ClipCommand::CopyTimeRangeToNewTracks {
                    range,
                    before_track,
                    frame,
                    initial_gain,
                } => crate::time_range::copy_range_to_new_tracks_with_policy(
                    self,
                    &range,
                    before_track,
                    frame,
                    initial_gain,
                    locked,
                ),
                ClipCommand::PasteClips {
                    clipboard,
                    track,
                    frame,
                    insert,
                } => crate::clip_clipboard::paste_with_policy(
                    self, &clipboard, track, frame, insert, locked,
                ),
                other => self.apply_clip_command(other),
            },
            other => self.apply(other),
        }
    }

    pub(super) fn apply_retrospective_capture(
        &mut self,
        commands: Vec<Command>,
        session_notes: Option<CapturedNoteBatch>,
    ) -> Result<Created, Invalid> {
        if commands.is_empty() || commands.len() > crate::MAX_CLIPS {
            return Err(Invalid("invalid capture size"));
        }
        let mut created = Created::None;
        for mut command in commands {
            let allowed = match &command {
                Command::Track(c) => matches!(
                    c.as_ref(),
                    TrackCommand::SetProjectTempo { .. } | TrackCommand::SetLoopRegion { .. }
                ),
                Command::Midi(c) => matches!(
                    c.as_ref(),
                    MidiCommand::PlaceMidiClipWithNotes { .. }
                        | MidiCommand::PlaceMidiClipWithExpressiveNotes { .. }
                        | MidiCommand::PlaceMidiClipWithSourceWindow { .. }
                        | MidiCommand::ExtendMidiClipWithNotes { .. }
                        | MidiCommand::ExtendMidiClipWithExpressiveNotes { .. }
                ),
                Command::Clip(c) => {
                    matches!(
                        c.as_ref(),
                        ClipCommand::CreateSessionMidiClip { .. }
                            | ClipCommand::PlaceConsolePerformance(..)
                    )
                }
                Command::Automation(c) => matches!(
                    c.as_ref(),
                    AutomationCommand::ReplaceTrackGainEnvelope { .. }
                        | AutomationCommand::SetTrackMixerAutomation { .. }
                        | AutomationCommand::SpliceDeviceAutomationTouch { .. }
                        | AutomationCommand::ReplaceDeviceAutomationTarget { .. }
                        | AutomationCommand::ReplaceGroupDeviceAutomation { .. }
                        | AutomationCommand::SetDeviceAutomationReadSelection { .. }
                ),
                Command::Device(_) | Command::Section(_) | Command::Routing(_) => false,
            };
            if !allowed {
                return Err(Invalid("unsupported retrospective capture edit"));
            }
            let aliases = crate::clip_alias_edit::Plan::capture(self, &mut command)?;
            let result = self.apply(command)?;
            if aliases.finish(self)? {
                self.validate_aliases()?;
            }
            if !matches!(result, Created::None) {
                if !matches!(created, Created::None) {
                    return Err(Invalid("capture can create only one clip"));
                }
                created = result;
            }
        }
        match (created, session_notes) {
            (Created::SessionClip(clip), Some(batch)) => {
                self.apply(Command::from(match batch {
                    CapturedNoteBatch::Plain(notes) => MidiCommand::AddMidiNotes { clip, notes },
                    CapturedNoteBatch::Expressive(notes) => {
                        MidiCommand::AddMidiNotesWithExpression { clip, notes }
                    }
                }))?;
            }
            (Created::SessionClip(_), None) | (_, Some(_)) => {
                return Err(Invalid("missing session capture clip or notes"));
            }
            _ => {}
        }
        Ok(created)
    }
}
#[cfg(test)]
#[path = "track_remove_tests.rs"]
mod track_remove_tests;
