//! Top-level clip, time-range, alias, and placement edit command dispatch.
use super::geometry::interval_valid;
use super::split::preserve_crossfade_overlaps_on_split;
use crate::edit::{Command, Created, insert_track_before_with_gain};
use crate::{Clip, ClipFade, ClipId, Invalid, MAX_CLIPS, Project};

impl Project {
    pub(in crate::edit) fn apply_clip_command(
        &mut self,
        command: Command,
    ) -> Result<Created, Invalid> {
        match command {
            Command::DuplicateAliasClips(clips) => crate::clip_duplicate::apply_alias(self, clips),
            Command::DuplicateAliasClipsAt {
                clips,
                anchor,
                track,
                position,
            } => crate::clip_duplicate::apply_alias_at(self, clips, anchor, track, position),
            Command::DuplicateAliasClipToNewTrack {
                clip,
                name,
                before_track,
                position,
                initial_gain,
            } => {
                let track = insert_track_before_with_gain(self, name, before_track, initial_gain)?;
                crate::clip_duplicate::apply_alias_at(self, vec![clip], clip, track, position)
            }
            Command::MakeClipsUnique(clips) => crate::clip_alias_commands::unique(self, clips),
            Command::ApplyClipSettingsToAliases(clip) => {
                crate::clip_alias_commands::apply_settings(self, clip)
            }
            Command::DuplicateSessionCell {
                track,
                scene,
                alias,
            } => crate::clip_alias_commands::duplicate_console(self, track, scene, alias),
            Command::CommitArrangementBounce {
                target,
                in_place,
                adoption,
                files,
            } => crate::bounce::commit(self, target, in_place, adoption, files),
            Command::EditAudioEvents { clip, operation } => {
                crate::audio_events::apply(self, clip, operation)?;
                Ok(Created::None)
            }
            Command::ConvertAudioClipToMidi(_) => Err(Invalid(crate::AUDIO_TO_MIDI_UNSUPPORTED)),
            Command::ConvertMidiClipToAudio { clip, path, frames } => {
                crate::clip_conversion::midi_to_audio(self, clip, path, frames)
            }
            Command::SetClipActive { clip, active } => {
                crate::clip_activation::set(self, clip, active)
            }
            Command::SetTimeRangeActive { range, active } => {
                crate::clip_activation::set_range(self, &range, active)
            }
            Command::SetClipFlavor { clip, flavor } => self.set_clip_flavor(clip, flavor),
            Command::ReplaceMidiClipVolume { clip, volume } => {
                self.replace_midi_clip_volume(clip, volume)
            }
            Command::SetMidiClipGain { clip, gain } => self.set_midi_clip_gain(clip, gain),
            Command::DeleteTimeRange { range } => crate::time_range::clear(self, &range),
            Command::PasteTimeRange {
                clipboard,
                track,
                frame,
            } => crate::time_range::paste(self, &clipboard, track, frame),
            Command::PasteTimeRangeOnSourceTracks {
                clipboard,
                track,
                frame,
            } => crate::time_range::paste_on_source_tracks(self, &clipboard, track, frame),
            Command::PasteTimeRangeInto { clipboard, target } => {
                crate::time_range::paste_into(self, &clipboard, &target)
            }
            Command::InsertTimeRange {
                clipboard,
                track,
                frame,
            } => crate::time_range::insert(self, &clipboard, track, frame),
            Command::InsertTimeRangeOnSourceTracks {
                clipboard,
                track,
                frame,
            } => crate::time_range::insert_on_source_tracks(self, &clipboard, track, frame),
            Command::MoveTimeRange {
                range,
                track,
                frame,
            } => crate::time_range::move_range(self, &range, track, frame),
            Command::CopyTimeRangeTo {
                range,
                track,
                frame,
            } => crate::time_range::copy_range(self, &range, track, frame),
            Command::CopyMidiClipToNewTrack {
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
            Command::DuplicateClips(clips) => crate::clip_duplicate::apply(self, clips),
            Command::GroupClips(clips) => crate::clip_consolidate::apply(self, clips),
            Command::GroupTimeRange(range) => {
                crate::clip_consolidate::time_range(self, &range, false)
            }
            Command::GroupTimeRangeOrCreate(range) => {
                crate::clip_consolidate::time_range(self, &range, true)
            }
            Command::GroupAudioEventRange { clip, start, end } => {
                crate::clip_consolidate::event_range(self, clip, start, end)
            }
            Command::ReverseClips(clips) => crate::clip_reverse::apply(self, clips),
            Command::DuplicateClip(clip) => {
                let original = self.clip(clip).ok_or(Invalid("clip no longer exists"))?;
                let start = original
                    .start
                    .checked_add(original.duration)
                    .ok_or(Invalid("timeline end overflow"))?;
                let track = self
                    .tracks
                    .iter()
                    .find(|t| t.clips().iter().any(|c| c.id == clip))
                    .map(|t| t.id)
                    .ok_or(Invalid("clip track missing"))?;
                crate::clip_copy::audio_to(self, clip, track, start)
            }
            Command::SplitClip { clip, frame } => {
                let (track_index, clip_index) = self
                    .tracks
                    .iter()
                    .enumerate()
                    .find_map(|(track_index, track)| {
                        track
                            .clips()
                            .iter()
                            .position(|item| item.id == clip)
                            .map(|clip_index| (track_index, clip_index))
                    })
                    .ok_or(Invalid("clip no longer exists"))?;
                let original = self.tracks[track_index].clips()[clip_index].clone();
                if self
                    .tracks
                    .iter()
                    .map(|track| track.clips().len() + track.midi_clips().len())
                    .sum::<usize>()
                    >= MAX_CLIPS
                {
                    return Err(Invalid("clip limit reached"));
                }
                self.audio_clips_mut(self.tracks[track_index].id)?
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve clip storage"))?;
                let right_id = ClipId(self.allocate_id()?);
                let (mut left, mut right) =
                    crate::clip_fade_split::split(&original, frame, right_id, self.tempo_map())?;
                preserve_crossfade_overlaps_on_split(
                    &original,
                    &mut left,
                    &mut right,
                    self.tracks[track_index].clips(),
                    clip_index,
                    self.tempo_map(),
                )?;
                self.audio_clips_mut(self.tracks[track_index].id)?[clip_index] = left;
                self.audio_clips_mut(self.tracks[track_index].id)?
                    .insert(clip_index + 1, right);
                Ok(Created::Clip(right_id))
            }
            Command::SplitTracksAtFrame { tracks, frame } => {
                crate::split_tracks::apply(self, &tracks, frame)
            }
            Command::SplitTimeRange { range } => crate::split_tracks::apply_range(self, &range),
            Command::NudgeClip { clip, frames } => {
                let original = self.clip(clip).ok_or(Invalid("clip no longer exists"))?;
                let start = if frames < 0 {
                    original.start.saturating_sub(frames.unsigned_abs())
                } else {
                    original
                        .start
                        .checked_add(frames as u64)
                        .ok_or(Invalid("timeline start overflow"))?
                };
                let track = self
                    .tracks
                    .iter()
                    .find(|track| track.clips().iter().any(|item| item.id == clip))
                    .ok_or(Invalid("clip track missing"))?
                    .id;
                self.apply(Command::MoveClip { clip, track, start })
            }
            cmd @ (Command::ImportAudioTrack { .. }
            | Command::ImportPreparedAudioTrack { .. }
            | Command::ImportPreparedAudioTrackAt { .. }
            | Command::ImportPreparedAudioClip { .. }
            | Command::ImportPreparedAudioClipWithOverwrite { .. }
            | Command::ImportPreparedSessionAudioClip { .. }
            | Command::ImportExistingAudio { .. }
            | Command::AddAsset { .. }
            | Command::RelinkAssets(_)
            | Command::RemoveAsset(_)) => self.apply_import_or_asset_command(cmd),
            cmd @ (Command::TrimClipEndBy { .. }
            | Command::TrimClip { .. }
            | Command::TrimClipEdge { .. }
            | Command::TrimClipFadeEdge { .. }
            | Command::ResizeAudioClipView { .. }
            | Command::SetAudioClipGain { .. }
            | Command::CreateArrangementFades { .. }
            | Command::CreateAudioEventFades { .. }
            | Command::SetClipFadeEnvelope { .. }
            | Command::SetClipFades { .. }
            | Command::SetClipLooping { .. }
            | Command::SetClipSourcePhase { .. }) => self.apply_trim_and_policy_command(cmd),
            Command::EditClips { clips, edit } => {
                crate::clip_selection_edit::apply(self, clips, edit)
            }
            Command::UpdateMidiNotesWithSourcePrefix {
                clip,
                prefix,
                notes,
            } => crate::midi_source_prefix::apply(self, clip, prefix, notes),
            Command::RenameClip { clip, name } => crate::clip_name::rename(self, clip, name),
            Command::PlaceClip {
                track,
                asset,
                start,
                duration,
                source_offset,
                source_length,
                looping,
            } => {
                self.track(track).ok_or(Invalid("track no longer exists"))?;
                let media = self.asset(asset).ok_or(Invalid("media no longer exists"))?;
                if media.original_source().is_some() {
                    return Err(Invalid(
                        "device-original media cannot be used as a clip derivative",
                    ));
                }
                interval_valid(start, duration, source_offset, source_length, media)?;
                let fade = ClipFade::neutral(duration)?;
                let incoming = Clip {
                    active: true,
                    name: "clip".into(),
                    flavor: crate::ClipFlavor::default(),
                    id: ClipId(0),
                    asset,
                    start,
                    duration,
                    source_offset,
                    source_length,
                    looping,
                    source_phase: 0,
                    fade,
                    gain: crate::ClipGain::UNITY,
                    edit: None,
                };
                crate::clip_group::place_one(
                    self,
                    track,
                    crate::ClipGroupContent::Audio(incoming),
                    true,
                )
            }
            Command::MoveClip { clip, track, start } => {
                let (source_track_id, original) = self
                    .tracks
                    .iter()
                    .find_map(|t| t.clips().iter().find(|c| c.id == clip).map(|c| (t.id, c)))
                    .ok_or(Invalid("clip no longer exists"))?;
                self.track(track)
                    .ok_or(Invalid("destination track no longer exists"))?;
                if source_track_id == track && original.start == start {
                    return Ok(Created::None);
                }
                let mut moved = original.clone();
                crate::audio_edit::move_clip(&mut moved, start, self.tempo_map())?;
                crate::clip_group::place_one(
                    self,
                    track,
                    crate::ClipGroupContent::Audio(moved),
                    false,
                )
            }
            Command::MoveClipsWithOverwrite {
                clips,
                anchor,
                track,
                position,
                copy,
            } => crate::clip_group::apply(self, clips, anchor, track, position, copy),
            Command::MoveClipWithOverwrite { clip, track, start } => {
                self.apply(Command::MoveClip { clip, track, start })
            }
            Command::MoveClipToNewTrack {
                clip,
                name,
                before_track,
                start,
                initial_gain,
            } => {
                let original = self.clip(clip).ok_or(Invalid("clip no longer exists"))?;
                start
                    .checked_add(original.duration)
                    .ok_or(Invalid("timeline end overflow"))?;
                let track = insert_track_before_with_gain(self, name, before_track, initial_gain)?;
                self.apply(Command::MoveClip { clip, track, start })?;
                Ok(Created::Track(track))
            }
            Command::PasteClips {
                clipboard,
                track,
                frame,
                insert,
            } => crate::clip_clipboard::paste(self, &clipboard, track, frame, insert),
            Command::PasteClipsInto { clipboard, target } => {
                crate::clip_clipboard::paste_into(self, &clipboard, &target)
            }
            Command::CopyClipTo { clip, track, start } => {
                crate::clip_copy::audio_to(self, clip, track, start)
            }
            Command::CopyClipToNewTrack {
                clip,
                name,
                before_track,
                start,
                initial_gain,
            } => {
                let track = insert_track_before_with_gain(self, name, before_track, initial_gain)?;
                crate::clip_copy::audio_to(self, clip, track, start)?;
                Ok(Created::Track(track))
            }
            Command::RemoveClip(id) => {
                for track in &mut self.tracks {
                    if let Some(index) = track.clips().iter().position(|c| c.id == id) {
                        track.content.audio_clips.remove(index);
                        return Ok(Created::None);
                    }
                }
                Err(Invalid("clip no longer exists"))
            }
            _ => Err(Invalid("not a clip edit command")),
        }
    }
}
