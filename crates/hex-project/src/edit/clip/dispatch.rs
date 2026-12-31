//! Top-level clip, time-range, alias, and placement edit command dispatch.
use super::geometry::interval_valid;
use super::split::preserve_crossfade_overlaps_on_split;
use crate::edit::{ClipCommand, Command, Created, insert_track_before_with_gain};
use crate::{Clip, ClipFade, ClipId, Invalid, MAX_CLIPS, Project};

impl Project {
    fn apply_clip_split(
        &mut self,
        clip: ClipId,
        frame: u64,
        fade_frames: u64,
    ) -> Result<Created, Invalid> {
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
        if fade_frames > 0 {
            left =
                crate::clip_fade_split::fade_cut_edge(&left, false, fade_frames, self.tempo_map())?;
            right =
                crate::clip_fade_split::fade_cut_edge(&right, true, fade_frames, self.tempo_map())?;
        }
        self.audio_clips_mut(self.tracks[track_index].id)?[clip_index] = left;
        self.audio_clips_mut(self.tracks[track_index].id)?
            .insert(clip_index + 1, right);
        Ok(Created::Clip(right_id))
    }

    pub(in crate::edit) fn apply_clip_command(
        &mut self,
        command: ClipCommand,
    ) -> Result<Created, Invalid> {
        let cell = self.prepare_console_audio_edit(&command)?;
        let result = self.apply_clip_body(command)?;
        if let Some(id) = cell {
            self.fit_console_cycle(id)?;
        }
        Ok(result)
    }

    fn apply_clip_body(&mut self, command: ClipCommand) -> Result<Created, Invalid> {
        match command {
            ClipCommand::CommitNormalizedAudio(samples) => self.commit_normalized_audio(samples),
            ClipCommand::PaintClipDynamics { audio, velocities } => {
                self.paint_clip_dynamics(audio, velocities)
            }
            ClipCommand::ReplaceAudioClipAsset {
                clip,
                event,
                expected_asset,
                asset,
            } => self.replace_audio_clip_asset(clip, event, expected_asset, asset),
            ClipCommand::CopyConsoleClipToArrangement {
                source_track,
                scene,
                clip,
                track,
                start,
            } => {
                let placement = self.preview_console_clip_in_arrangement(
                    source_track,
                    scene,
                    clip,
                    track,
                    start,
                )?;
                let created = crate::clip_group::place_one(self, track, placement.content, true)?;
                crate::clip_group::validate_replacement(self)?;
                Ok(created)
            }
            ClipCommand::PlaceConsoleSelection {
                placements,
                target,
                group,
            } => crate::session::place_in_arrangement(self, placements, target, group),
            ClipCommand::PlaceConsolePerformance(takes) => self.place_console_performance(&takes),
            session_cmd @ (ClipCommand::AddScene { .. }
            | ClipCommand::InsertScene { .. }
            | ClipCommand::DuplicateScene(_)
            | ClipCommand::SceneFromClips { .. }
            | ClipCommand::MoveScene { .. }
            | ClipCommand::RenameScene { .. }
            | ClipCommand::SetSceneFollowAction { .. }
            | ClipCommand::SetSceneLeadIn { .. }
            | ClipCommand::SetSceneRecall { .. }
            | ClipCommand::SetConsolePad(..)
            | ClipCommand::RemoveConsolePad(..)
            | ClipCommand::SetClipFollowAction { .. }
            | ClipCommand::RemoveScene(_)
            | ClipCommand::CreateSessionMidiClip { .. }
            | ClipCommand::CreateSessionAudioClip { .. }
            | ClipCommand::CopyTimeRangeToConsole { .. }
            | ClipCommand::ExchangeSectionAlternative { .. }
            | ClipCommand::CaptureSectionAlternative(_)
            | ClipCommand::CopyArrangementSceneToConsole { .. }
            | ClipCommand::CopyArrangementClipToConsoleCell { .. }
            | ClipCommand::CopyArrangementAudioClipToSession { .. }
            | ClipCommand::CopyArrangementMidiToSession { .. }
            | ClipCommand::CopyArrangementAudioClipToNewSessionTrack { .. }
            | ClipCommand::CopyArrangementMidiToNewSessionTrack { .. }
            | ClipCommand::TransferSessionClips { .. }
            | ClipCommand::MoveSessionCell { .. }
            | ClipCommand::DuplicateSessionMidiCell { .. }
            | ClipCommand::DuplicateSessionAudioCell { .. }
            | ClipCommand::SetSessionAudioClipLoop { .. }
            | ClipCommand::SetSessionAudioClipSource { .. }
            | ClipCommand::ClearSessionCell { .. }
            | ClipCommand::SetSessionStopCell { .. }
            | ClipCommand::SetSessionMidiClipSource { .. }
            | ClipCommand::RenameSessionMidiClip { .. }) => {
                crate::session::apply(self, session_cmd)
            }
            ClipCommand::ApplyAudioBeatGrid {
                clip,
                tempo,
                first_beat_frame,
            } => {
                let incoming = self.preview_audio_beat_grid(clip, tempo, first_beat_frame)?;
                crate::clip_group::replace_audio(self, incoming)
            }
            audio_cmd @ (ClipCommand::SetAudioClipPitch { .. }
            | ClipCommand::SetAudioClipMusical { .. }
            | ClipCommand::SetAudioClipWarp { .. }
            | ClipCommand::SetAudioClipSampleBpm { .. }
            | ClipCommand::StretchAudioClipEdge { .. }
            | ClipCommand::SetAudioClipSourceGain { .. }) => {
                crate::audio_edit::apply(self, audio_cmd)
            }
            ClipCommand::DuplicateAliasClips(clips) => {
                crate::clip_duplicate::apply_alias(self, clips)
            }
            ClipCommand::DuplicateAliasClipsAt {
                clips,
                anchor,
                track,
                position,
            } => crate::clip_duplicate::apply_alias_at(self, clips, anchor, track, position),
            ClipCommand::DuplicateAliasClipToNewTrack {
                clip,
                name,
                before_track,
                position,
                initial_gain,
            } => {
                let track = insert_track_before_with_gain(self, name, before_track, initial_gain)?;
                crate::clip_duplicate::apply_alias_at(self, vec![clip], clip, track, position)
            }
            ClipCommand::DuplicateAliasClipsToNewTracks {
                clips,
                anchor,
                before_track,
                position,
                initial_gain,
            } => crate::clip_duplicate::apply_alias_to_new_tracks(
                self,
                clips,
                anchor,
                before_track,
                position,
                initial_gain,
            ),
            ClipCommand::MakeClipsUnique(clips) => crate::clip_alias_commands::unique(self, clips),
            ClipCommand::ApplyClipSettingsToAliases(clip) => {
                crate::clip_alias_commands::apply_settings(self, clip)
            }
            ClipCommand::DuplicateSessionCell {
                track,
                scene,
                alias,
            } => crate::clip_alias_commands::duplicate_console(self, track, scene, alias),
            ClipCommand::DuplicateSessionCells {
                tracks,
                scenes,
                only,
                alias,
            } => crate::session_cell_block::duplicate(self, &tracks, &scenes, only.as_ref(), alias),
            ClipCommand::ClearSessionCells {
                tracks,
                scenes,
                only,
            } => crate::session_cell_block::clear(self, &tracks, &scenes, only.as_ref()),
            ClipCommand::CommitArrangementBounce {
                target,
                in_place,
                adoption,
                files,
            } => crate::bounce::commit(self, target, in_place, adoption, files),
            ClipCommand::EditAudioEvents { clip, operation } => {
                crate::audio_events::apply(self, clip, operation)?;
                Ok(Created::None)
            }
            ClipCommand::ConvertAudioClipToMidi(_) => {
                Err(Invalid(crate::AUDIO_TO_MIDI_UNSUPPORTED))
            }
            ClipCommand::ConvertMidiClipToAudio { clip, path, frames } => {
                crate::clip_conversion::midi_to_audio(self, clip, path, frames)
            }
            ClipCommand::PromoteTakeRange {
                lane,
                target,
                start,
                end,
            } => crate::time_range::comp::promote(self, lane, target, start, end),
            ClipCommand::SetClipActive { clip, active } => {
                crate::clip_activation::set(self, clip, active)
            }
            ClipCommand::SetTimeRangeActive { range, active } => {
                crate::clip_activation::set_range(self, &range, active)
            }
            ClipCommand::ClearMutedClips { tracks, scope } => {
                crate::clip_activation::clear_muted_clips(self, &tracks, scope)
            }
            ClipCommand::SetClipFlavor { clip, flavor } => self.set_clip_flavor(clip, flavor),
            ClipCommand::DeleteTimeRange { range } => crate::time_range::clear(self, &range),
            ClipCommand::PasteTimeRange {
                clipboard,
                track,
                frame,
            } => crate::time_range::paste(self, &clipboard, track, frame),
            ClipCommand::PasteTimeRangeOnSourceTracks {
                clipboard,
                track,
                frame,
            } => crate::time_range::paste_on_source_tracks(self, &clipboard, track, frame),
            ClipCommand::PasteOverClips { clipboard, clips } => {
                crate::time_range::paste_over_clips(
                    self,
                    &clipboard,
                    &clips,
                    crate::time_range::AutomationPolicy::Follow,
                )
            }
            ClipCommand::PasteTimeRangeInto { clipboard, target } => {
                crate::time_range::paste_into(self, &clipboard, &target)
            }
            ClipCommand::InsertTimeRange {
                clipboard,
                track,
                frame,
            } => crate::time_range::insert(self, &clipboard, track, frame),
            ClipCommand::InsertTimeRangeOnSourceTracks {
                clipboard,
                track,
                frame,
            } => crate::time_range::insert_on_source_tracks(self, &clipboard, track, frame),
            ClipCommand::MoveTimeRange {
                range,
                track,
                frame,
            } => crate::time_range::move_range(self, &range, track, frame),
            ClipCommand::CopyTimeRangeTo {
                range,
                track,
                frame,
            } => crate::time_range::copy_range(self, &range, track, frame),
            ClipCommand::MoveTimeRangeToNewTracks {
                range,
                before_track,
                frame,
                initial_gain,
            } => crate::time_range::move_range_to_new_tracks(
                self,
                &range,
                before_track,
                frame,
                initial_gain,
            ),
            ClipCommand::CopyTimeRangeToNewTracks {
                range,
                before_track,
                frame,
                initial_gain,
            } => crate::time_range::copy_range_to_new_tracks(
                self,
                &range,
                before_track,
                frame,
                initial_gain,
            ),
            ClipCommand::DuplicateClips(clips) => crate::clip_duplicate::apply(self, clips),
            ClipCommand::GroupClips(clips) => crate::clip_consolidate::apply(self, clips),
            ClipCommand::GroupTimeRange(range) => crate::clip_consolidate::time_range(
                self,
                &range,
                crate::TimeRangeGrouping::Existing,
            ),
            ClipCommand::LoopTimeRange { range, extend } => crate::clip_consolidate::time_range(
                self,
                &range,
                crate::TimeRangeGrouping::LoopDuplicate { extend },
            ),
            ClipCommand::RegroupAudioLoop(range) => {
                crate::clip_consolidate::time_range(self, &range, crate::TimeRangeGrouping::Repeat)
            }
            ClipCommand::GroupTimeRangeOrCreate(range) => crate::clip_consolidate::time_range(
                self,
                &range,
                crate::TimeRangeGrouping::CreateIfEmpty,
            ),
            ClipCommand::GroupAudioEventRange { clip, start, end } => {
                crate::clip_consolidate::event_range(self, clip, start, end)
            }
            ClipCommand::ReverseTimeRange { range } => {
                crate::clip_reverse::apply_range(self, &range)
            }
            ClipCommand::ReverseClips(clips) => crate::clip_reverse::apply(self, clips),
            ClipCommand::RemoveClipSilence { clips, fade_ms } => {
                crate::clip_silence::apply(self, clips, fade_ms)
            }
            ClipCommand::DuplicateClip(clip) => {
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
            ClipCommand::SplitClip { clip, frame } => self.apply_clip_split(clip, frame, 0),
            ClipCommand::SplitTracksAtFrame { tracks, frame } => {
                crate::split_tracks::apply(self, &tracks, frame, None)
            }
            ClipCommand::SplitTimeRange { range } => {
                crate::split_tracks::apply_range(self, &range, None)
            }
            ClipCommand::SplitWithAutoFade {
                target,
                milliseconds,
            } => match target {
                crate::SplitTarget::Clip { clip, frame } => {
                    let fade_frames = crate::clip_fade_split::milliseconds_to_frames(
                        milliseconds,
                        self.sample_rate(),
                    )?;
                    self.apply_clip_split(clip, frame, fade_frames)
                }
                crate::SplitTarget::Tracks { tracks, frame } => {
                    crate::split_tracks::apply(self, &tracks, frame, Some(milliseconds))
                }
                crate::SplitTarget::Range(range) => {
                    crate::split_tracks::apply_range(self, &range, Some(milliseconds))
                }
            },
            ClipCommand::SplitWithoutShortPieces(split) => {
                crate::clip_split_length::apply(self, *split)
            }
            ClipCommand::FadeUnfadedClips {
                clips,
                milliseconds,
            } => crate::clip_fade_split::fade_unfaded(self, &clips, milliseconds),
            ClipCommand::NudgeClip { clip, frames } => {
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
                self.apply(Command::from(ClipCommand::MoveClip { clip, track, start }))
            }
            cmd @ (ClipCommand::ImportAudioTrack { .. }
            | ClipCommand::ImportAudioClipReplacement { .. }
            | ClipCommand::ImportPreparedAudioTrack { .. }
            | ClipCommand::ImportPreparedAudioTrackAt { .. }
            | ClipCommand::ImportPreparedAudioClip { .. }
            | ClipCommand::ImportPreparedAudioClipWithOverwrite { .. }
            | ClipCommand::ImportPreparedSessionAudioClip { .. }
            | ClipCommand::ImportExistingAudio { .. }
            | ClipCommand::AddAsset { .. }
            | ClipCommand::RelinkAssets(_)
            | ClipCommand::RemoveAsset(_)) => self.apply_import_or_asset_command(cmd),
            cmd @ (ClipCommand::TrimClipEndBy { .. }
            | ClipCommand::TrimClip { .. }
            | ClipCommand::TrimClipEdge { .. }
            | ClipCommand::TrimClipFadeEdge { .. }
            | ClipCommand::ResizeAudioClipView { .. }
            | ClipCommand::SetAudioClipGain { .. }
            | ClipCommand::CreateArrangementFades { .. }
            | ClipCommand::CreateAudioEventFades { .. }
            | ClipCommand::SetClipFadeEnvelope { .. }
            | ClipCommand::SetClipFades { .. }
            | ClipCommand::SetClipLooping { .. }
            | ClipCommand::SetClipSourcePhase { .. }) => self.apply_trim_and_policy_command(cmd),
            ClipCommand::EditClips { clips, edit } => {
                crate::clip_selection_edit::apply(self, clips, edit)
            }
            ClipCommand::RenameClip { clip, name } => crate::clip_name::rename(self, clip, name),
            ClipCommand::PlaceClip {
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
                    name: crate::imported_clip_name(media.path()).into(),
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
            ClipCommand::MoveClip { clip, track, start } => {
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
                let moved = original.moved_to(start, self.tempo_map())?;
                crate::clip_group::place_one(
                    self,
                    track,
                    crate::ClipGroupContent::Audio(moved),
                    false,
                )
            }
            ClipCommand::MoveClipsWithOverwrite {
                clips,
                anchor,
                track,
                position,
                copy,
            } => crate::clip_group::apply(self, clips, anchor, track, position, copy),
            ClipCommand::MoveClipsToNewTracks {
                clips,
                anchor,
                before_track,
                position,
                copy,
                initial_gain,
            } => crate::clip_group::apply_to_new_tracks(
                self,
                clips,
                anchor,
                before_track,
                position,
                copy,
                initial_gain,
            ),
            ClipCommand::MoveClipWithOverwrite { clip, track, start } => {
                self.apply(Command::from(ClipCommand::MoveClip { clip, track, start }))
            }
            ClipCommand::MoveClipToNewTrack {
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
                self.apply(Command::from(ClipCommand::MoveClip { clip, track, start }))?;
                Ok(Created::Track(track))
            }
            ClipCommand::MoveClipWithChain {
                clip,
                source,
                before_track,
                position,
                setup,
            } => {
                let setup = match setup {
                    Some(setup) => setup,
                    None => std::sync::Arc::new(crate::ClipTrackSetup::capture(
                        self,
                        source,
                        before_track,
                    )?),
                };
                setup.move_clip(self, source, clip, before_track, position)
            }
            ClipCommand::PasteClips {
                clipboard,
                track,
                frame,
                insert,
            } => crate::clip_clipboard::paste(self, &clipboard, track, frame, insert),
            ClipCommand::PasteClipsInto { clipboard, target } => {
                crate::clip_clipboard::paste_into(self, &clipboard, &target)
            }
            ClipCommand::CopyClipTo { clip, track, start } => {
                crate::clip_copy::audio_to(self, clip, track, start)
            }
            ClipCommand::CopyClipToNewTrack {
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
            ClipCommand::RemoveClip(id) => {
                for track in &mut self.tracks {
                    if let Some(index) = track.clips().iter().position(|c| c.id == id) {
                        track.content.audio_clips.remove(index);
                        return Ok(Created::None);
                    }
                }
                Err(Invalid("clip no longer exists"))
            }
        }
    }
}
