//! Exhaustive privacy-safe projection of `hex_project::ClipCommand`.

use super::super::clip_edit;
use super::{Description, FirstIds};
use hex_project::{ClearMutedClipsScope, ClipCommand, ExistingAudioPlacement};

pub(super) fn clip_command(value: &ClipCommand) -> Description {
    match value {
        ClipCommand::DuplicateAliasClips(value0) => {
            describe!("duplicate_alias_clips"; ["value0_count" => value0.len()]; omitted="")
        }
        ClipCommand::DuplicateAliasClipsAt {
            clips,
            anchor,
            track,
            ..
        } => {
            describe!("duplicate_alias_clips_at"; ["clips_count" => clips.len(), "anchor" => anchor.value(), "track" => track.value()]; omitted="position")
        }
        ClipCommand::DuplicateAliasClipToNewTrack {
            clip,
            name,
            before_track,
            initial_gain,
            ..
        } => {
            describe!("duplicate_alias_clip_to_new_track"; ["clip" => clip.value(), "name_bytes" => name.len(), "has_before_track" => before_track.is_some(), "initial_gain" => initial_gain]; omitted="position")
        }
        ClipCommand::DuplicateAliasClipsToNewTracks {
            clips,
            anchor,
            before_track,
            initial_gain,
            ..
        } => {
            describe!("duplicate_alias_clips_to_new_tracks"; ["clips_count" => clips.len(), "anchor" => anchor.value(), "before_track" => before_track.map(|id| id.value()), "initial_gain" => initial_gain]; omitted="position")
        }
        ClipCommand::MakeClipsUnique(value0) => {
            describe!("make_clips_unique"; ["value0_count" => value0.len()]; omitted="")
        }
        ClipCommand::ApplyClipSettingsToAliases(value0) => {
            describe!("apply_clip_settings_to_aliases"; ["value0" => value0.value()]; omitted="")
        }
        ClipCommand::DuplicateSessionCell {
            track,
            scene,
            alias,
        } => {
            describe!("duplicate_session_cell"; ["track" => track.value(), "scene" => scene.value(), "alias" => alias]; omitted="")
        }
        ClipCommand::DuplicateSessionCells {
            tracks,
            scenes,
            alias,
            ..
        } => {
            describe!("duplicate_session_cells"; ["tracks_count" => tracks.len(), "scenes_count" => scenes.len(), "alias" => alias]; omitted="")
        }
        ClipCommand::ClearSessionCells { tracks, scenes, .. } => {
            describe!("clear_session_cells"; ["tracks_count" => tracks.len(), "scenes_count" => scenes.len()]; omitted="")
        }
        ClipCommand::CommitNormalizedAudio(samples) => {
            describe!("normalize_audio"; ["count" => samples.len()]; omitted="paths,media")
        }
        ClipCommand::CommitArrangementBounce {
            in_place,
            adoption,
            files,
            ..
        } => {
            describe!("commit_arrangement_bounce"; ["in_place" => in_place, "adoption" => adoption, "files_count" => files.len()]; omitted="target")
        }
        ClipCommand::SetClipActive { clip, active } => {
            describe!("set_clip_active"; ["clip" => clip.value(), "active" => active]; omitted="")
        }
        ClipCommand::PromoteTakeRange { lane, target, .. } => {
            describe!("promote_take_range"; ["lane" => lane.value(), "target" => target.value()]; omitted="start,end")
        }
        ClipCommand::SetTimeRangeActive { active, .. } => {
            describe!("set_time_range_active"; ["active" => active]; omitted="range")
        }
        ClipCommand::ClearMutedClips { tracks, scope } => {
            let scope = match scope {
                ClearMutedClipsScope::Arrangement => "arrangement",
                ClearMutedClipsScope::Session => "session",
            };
            describe!("clear_muted_clips"; ["tracks_count" => tracks.ids().len(), "tracks_first_ids" => FirstIds(tracks.ids()), "scope" => scope]; omitted="")
        }
        ClipCommand::EditClips { clips, edit } => {
            let mut description =
                describe!("edit_clips"; ["clips_count" => clips.len()]; omitted="");
            description.nested("edit", clip_edit(edit));
            description
        }
        ClipCommand::EditAudioEvents { clip, .. } => {
            describe!("edit_audio_events"; ["clip" => clip.value()]; omitted="operation")
        }
        ClipCommand::RenameClip { clip, name } => {
            describe!("rename_clip"; ["clip" => clip.value(), "name_redacted_bytes" => name.len()]; omitted="")
        }
        ClipCommand::SetClipFlavor { clip, .. } => {
            describe!("set_clip_flavor"; ["clip" => clip.value()]; omitted="flavor")
        }
        ClipCommand::ConvertAudioClipToMidi(value0) => {
            describe!("convert_audio_clip_to_midi"; ["value0" => value0.value()]; omitted="")
        }
        ClipCommand::ConvertMidiClipToAudio { clip, path, frames } => {
            describe!("convert_midi_clip_to_audio"; ["clip" => clip.value(), "path_redacted_bytes" => path.as_os_str().len(), "frames" => frames]; omitted="")
        }
        ClipCommand::DeleteTimeRange { .. } => {
            describe!("delete_time_range"; []; omitted="range")
        }
        ClipCommand::PasteTimeRange { track, frame, .. } => {
            describe!("paste_time_range"; ["track" => track.value(), "frame" => frame]; omitted="clipboard")
        }
        ClipCommand::PasteClips {
            track,
            frame,
            insert,
            ..
        } => {
            describe!("paste_clips"; ["track" => track.value(), "frame" => frame, "insert" => insert]; omitted="clipboard")
        }
        ClipCommand::PasteOverClips { clips, .. } => {
            describe!("paste_over_clips"; ["clip_count" => clips.len()]; omitted="clipboard,clips")
        }
        ClipCommand::PasteClipsInto { target, .. } => {
            describe!("paste_clips_into"; ["track_count" => target.tracks().len(), "start" => target.start(), "end" => target.end()]; omitted="clipboard")
        }
        ClipCommand::PasteTimeRangeOnSourceTracks { track, frame, .. } => {
            describe!("paste_time_range_on_source_tracks"; ["track" => track.value(), "frame" => frame]; omitted="clipboard")
        }
        ClipCommand::PasteTimeRangeInto { target, .. } => {
            describe!("paste_time_range_into"; ["track_count" => target.tracks().len(), "start" => target.start(), "end" => target.end()]; omitted="clipboard")
        }
        ClipCommand::InsertTimeRange { track, frame, .. } => {
            describe!("insert_time_range"; ["track" => track.value(), "frame" => frame]; omitted="clipboard")
        }
        ClipCommand::InsertTimeRangeOnSourceTracks { track, frame, .. } => {
            describe!("insert_time_range_on_source_tracks"; ["track" => track.value(), "frame" => frame]; omitted="clipboard")
        }
        ClipCommand::MoveTimeRange { track, frame, .. } => {
            describe!("move_time_range"; ["track" => track.value(), "frame" => frame]; omitted="range")
        }
        ClipCommand::CopyTimeRangeTo { track, frame, .. } => {
            describe!("copy_time_range_to"; ["track" => track.value(), "frame" => frame]; omitted="range")
        }
        ClipCommand::MoveTimeRangeToNewTracks {
            before_track,
            frame,
            initial_gain,
            ..
        } => {
            describe!("move_time_range_to_new_tracks"; ["before_track" => before_track.map(|id| id.value()), "frame" => frame, "initial_gain" => initial_gain]; omitted="range")
        }
        ClipCommand::CopyTimeRangeToNewTracks {
            before_track,
            frame,
            initial_gain,
            ..
        } => {
            describe!("copy_time_range_to_new_tracks"; ["before_track" => before_track.map(|id| id.value()), "frame" => frame, "initial_gain" => initial_gain]; omitted="range")
        }
        ClipCommand::ImportAudioTrack {
            name,
            path,
            sample_rate,
            frames,
        } => {
            describe!("import_audio_track"; ["name_redacted_bytes" => name.len(), "path_redacted_bytes" => path.as_os_str().len(), "sample_rate" => sample_rate, "frames" => frames]; omitted="")
        }
        ClipCommand::ImportPreparedAudioTrack {
            name,
            path,
            source_sample_rate,
            source_frames,
            playback_frames,
            conversion_version,
        } => {
            describe!("import_prepared_audio_track"; ["name_redacted_bytes" => name.len(), "path_redacted_bytes" => path.as_os_str().len(), "source_sample_rate" => source_sample_rate, "source_frames" => source_frames, "playback_frames" => playback_frames, "conversion_version" => conversion_version]; omitted="")
        }
        ClipCommand::ImportPreparedAudioTrackAt {
            name,
            before_track,
            start,
            path,
            source_sample_rate,
            source_frames,
            playback_frames,
            conversion_version,
        } => {
            describe!("import_prepared_audio_track_at"; ["name_redacted_bytes" => name.len(), "before_track" => before_track.map(|id| id.value()), "start" => start, "path_redacted_bytes" => path.as_os_str().len(), "source_sample_rate" => source_sample_rate, "source_frames" => source_frames, "playback_frames" => playback_frames, "conversion_version" => conversion_version]; omitted="")
        }
        ClipCommand::ImportPreparedAudioClip {
            track,
            start,
            path,
            source_sample_rate,
            source_frames,
            playback_frames,
            conversion_version,
        } => {
            describe!("import_prepared_audio_clip"; ["track" => track.value(), "start" => start, "path_redacted_bytes" => path.as_os_str().len(), "source_sample_rate" => source_sample_rate, "source_frames" => source_frames, "playback_frames" => playback_frames, "conversion_version" => conversion_version]; omitted="")
        }
        ClipCommand::ImportPreparedAudioClipWithOverwrite {
            track,
            start,
            path,
            source_sample_rate,
            source_frames,
            playback_frames,
            conversion_version,
        } => {
            describe!("import_prepared_audio_clip_with_overwrite"; ["track" => track.value(), "start" => start, "path_redacted_bytes" => path.as_os_str().len(), "source_sample_rate" => source_sample_rate, "source_frames" => source_frames, "playback_frames" => playback_frames, "conversion_version" => conversion_version]; omitted="")
        }
        ClipCommand::ImportPreparedSessionAudioClip {
            track,
            scene,
            name,
            path,
            source_sample_rate,
            source_frames,
            playback_frames,
            conversion_version,
            source_start,
            source_end,
            looping,
        } => {
            describe!("import_prepared_session_audio_clip"; ["track" => track.value(), "scene" => scene.value(), "name_redacted_bytes" => name.len(), "path_redacted_bytes" => path.as_os_str().len(), "source_sample_rate" => source_sample_rate, "source_frames" => source_frames, "playback_frames" => playback_frames, "conversion_version" => conversion_version, "source_start" => source_start, "source_end" => source_end, "looping" => looping]; omitted="")
        }
        ClipCommand::ImportExistingAudio { asset, placement } => match placement {
            ExistingAudioPlacement::NewTrack {
                name,
                before_track,
                start,
            } => {
                describe!("import_existing_audio_track_at"; ["asset" => asset.value(), "name_redacted_bytes" => name.len(), "before_track" => before_track.map(|id| id.value()), "start" => start]; omitted="")
            }
            ExistingAudioPlacement::Clip {
                track,
                start,
                overwrite,
            } => {
                describe!("import_existing_audio_clip"; ["asset" => asset.value(), "track" => track.value(), "start" => start, "overwrite" => overwrite]; omitted="")
            }
            ExistingAudioPlacement::Session {
                track,
                scene,
                name,
                source_start,
                source_end,
            } => {
                describe!("import_existing_session_audio_clip"; ["asset" => asset.value(), "track" => track.value(), "scene" => scene.value(), "name_redacted_bytes" => name.len(), "source_start" => source_start, "source_end" => source_end]; omitted="")
            }
        },
        ClipCommand::AddAsset {
            path,
            sample_rate,
            frames,
        } => {
            describe!("add_asset"; ["path_redacted_bytes" => path.as_os_str().len(), "sample_rate" => sample_rate, "frames" => frames]; omitted="")
        }
        ClipCommand::RelinkAssets(relinks) => {
            describe!("relink_assets"; ["count" => relinks.len()]; omitted="paths")
        }
        ClipCommand::RemoveAsset(value0) => {
            describe!("remove_asset"; ["value0" => value0.value()]; omitted="")
        }
        ClipCommand::PlaceClip {
            track,
            asset,
            start,
            duration,
            source_offset,
            source_length,
            looping,
        } => {
            describe!("place_clip"; ["track" => track.value(), "asset" => asset.value(), "start" => start, "duration" => duration, "source_offset" => source_offset, "source_length" => source_length, "looping" => looping]; omitted="")
        }
        ClipCommand::DuplicateClip(value0) => {
            describe!("duplicate_clip"; ["value0" => value0.value()]; omitted="")
        }
        ClipCommand::DuplicateClips(value0) => {
            describe!("duplicate_clips"; ["value0_count" => value0.len()]; omitted="")
        }
        ClipCommand::GroupClips(value0) => {
            describe!("group_clips"; ["value0_count" => value0.len()]; omitted="")
        }
        ClipCommand::LoopTimeRange { range, .. } => {
            describe!("loop_time_range"; ["start" => range.start(), "end" => range.end()]; omitted="tracks")
        }
        ClipCommand::RegroupAudioLoop(range) => {
            describe!("regroup_audio_loop"; ["start" => range.start(), "end" => range.end()]; omitted="tracks")
        }
        ClipCommand::GroupTimeRange(_) | ClipCommand::GroupTimeRangeOrCreate(_) => {
            describe!("group_time_range"; []; omitted="value0")
        }
        ClipCommand::GroupAudioEventRange { clip, start, end } => {
            describe!("group_audio_event_range"; ["clip" => clip.value(), "start" => start, "end" => end]; omitted="")
        }
        ClipCommand::ReverseTimeRange { range } => {
            describe!("reverse_time_range"; ["tracks_count" => range.tracks().len(), "start" => range.start(), "end" => range.end()]; omitted="")
        }
        ClipCommand::ReverseClips(value0) => {
            describe!("reverse_clips"; ["value0_count" => value0.len()]; omitted="")
        }
        ClipCommand::SplitClip { clip, frame } => {
            describe!("split_clip"; ["clip" => clip.value(), "frame" => frame]; omitted="")
        }
        ClipCommand::SplitWithAutoFade { milliseconds, .. } => {
            describe!("split_with_auto_fade"; ["milliseconds" => milliseconds]; omitted="target")
        }
        ClipCommand::SplitWithoutShortPieces(_) => {
            describe!("split_without_short_pieces"; []; omitted="split")
        }
        ClipCommand::FadeUnfadedClips {
            clips,
            milliseconds,
        } => {
            describe!("fade_unfaded_clips"; ["clips_count" => clips.len(), "milliseconds" => milliseconds]; omitted="")
        }
        ClipCommand::SplitTracksAtFrame { tracks, frame } => {
            describe!("split_tracks_at_frame"; ["tracks_count" => tracks.len(), "frame" => frame]; omitted="")
        }
        ClipCommand::SplitTimeRange { .. } => {
            describe!("split_time_range"; []; omitted="range")
        }
        ClipCommand::TrimClipEdge { clip, frame, .. } => {
            describe!("trim_clip_edge"; ["clip" => clip.value(), "frame" => frame]; omitted="edge")
        }
        ClipCommand::TrimClipFadeEdge { clip, frame, .. } => {
            describe!("trim_clip_fade_edge"; ["clip" => clip.value(), "frame" => frame]; omitted="edge")
        }
        ClipCommand::MoveClip { clip, track, start } => {
            describe!("move_clip"; ["clip" => clip.value(), "track" => track.value(), "start" => start]; omitted="")
        }
        ClipCommand::MoveClipWithOverwrite { clip, track, start } => {
            describe!("move_clip_with_overwrite"; ["clip" => clip.value(), "track" => track.value(), "start" => start]; omitted="")
        }
        ClipCommand::MoveClipsWithOverwrite {
            clips,
            anchor,
            track,
            copy,
            ..
        } => {
            describe!("move_clips_with_overwrite"; ["clips_count" => clips.len(), "anchor" => anchor.value(), "track" => track.value(), "copy" => copy]; omitted="position")
        }
        ClipCommand::MoveClipsToNewTracks {
            clips,
            anchor,
            before_track,
            copy,
            initial_gain,
            ..
        } => {
            describe!("move_clips_to_new_tracks"; ["clips_count" => clips.len(), "anchor" => anchor.value(), "before_track" => before_track.map(|id| id.value()), "copy" => copy, "initial_gain" => initial_gain]; omitted="position")
        }
        ClipCommand::MoveClipWithChain {
            clip,
            source,
            before_track,
            ..
        } => {
            describe!("move_clip_with_chain"; ["clip" => clip.value(), "source" => source.value(), "before_track" => before_track.map(|id| id.value())]; omitted="position,setup")
        }
        ClipCommand::MoveClipToNewTrack {
            clip,
            name,
            before_track,
            start,
            initial_gain,
        } => {
            describe!("move_clip_to_new_track"; ["clip" => clip.value(), "name_redacted_bytes" => name.len(), "before_track" => before_track.map(|id| id.value()), "start" => start, "initial_gain" => initial_gain]; omitted="")
        }
        ClipCommand::CopyClipTo { clip, track, start } => {
            describe!("copy_clip_to"; ["clip" => clip.value(), "track" => track.value(), "start" => start]; omitted="")
        }
        ClipCommand::CopyClipToNewTrack {
            clip,
            name,
            before_track,
            start,
            initial_gain,
        } => {
            describe!("copy_clip_to_new_track"; ["clip" => clip.value(), "name_redacted_bytes" => name.len(), "before_track" => before_track.map(|id| id.value()), "start" => start, "initial_gain" => initial_gain]; omitted="")
        }
        ClipCommand::TrimClip {
            clip,
            start,
            duration,
            source_offset,
            source_length,
        } => {
            describe!("trim_clip"; ["clip" => clip.value(), "start" => start, "duration" => duration, "source_offset" => source_offset, "source_length" => source_length]; omitted="")
        }
        ClipCommand::CreateArrangementFades { .. } => {
            describe!("create_arrangement_fades"; []; omitted="range")
        }
        ClipCommand::CreateAudioEventFades { clip, start, end } => {
            describe!("create_audio_event_fades"; ["clip" => clip.value(), "start" => start, "end" => end]; omitted="")
        }
        ClipCommand::SetClipFades {
            clip,
            fade_in,
            fade_out,
        } => {
            describe!("set_clip_fades"; ["clip" => clip.value(), "fade_in" => fade_in, "fade_out" => fade_out]; omitted="")
        }
        ClipCommand::SetClipFadeEnvelope { clip, .. } => {
            describe!("set_clip_fade_envelope"; ["clip" => clip.value()]; omitted="fade")
        }
        ClipCommand::ImportAudioClipReplacement {
            clip,
            expected_asset,
            ..
        } => {
            describe!("import_audio_clip_replacement"; ["clip" => clip.value(), "expected_asset" => expected_asset.value()]; omitted="path,media")
        }
        ClipCommand::ReplaceAudioClipAsset {
            clip,
            expected_asset,
            asset,
            ..
        } => {
            describe!("replace_audio_clip_asset"; ["clip" => clip.value(), "expected_asset" => expected_asset.value(), "asset" => asset.value()]; omitted="")
        }
        ClipCommand::SetAudioClipGain { clip, millidb } => {
            describe!("set_audio_clip_gain"; ["clip" => clip.value(), "millidb" => millidb]; omitted="")
        }
        ClipCommand::SetAudioClipPitch { clip, cents } => {
            describe!("set_audio_clip_pitch"; ["clip" => clip.value(), "cents" => cents]; omitted="")
        }
        ClipCommand::SetAudioClipMusical { clip, enabled } => {
            describe!("set_audio_clip_musical"; ["clip" => clip.value(), "enabled" => enabled]; omitted="")
        }
        ClipCommand::ApplyAudioBeatGrid { clip, .. } => {
            describe!("apply_audio_beat_grid"; ["clip" => clip.value()]; omitted="tempo,first_beat_frame")
        }
        ClipCommand::SetAudioClipSampleBpm { clip, .. } => {
            describe!("set_audio_clip_sample_bpm"; ["clip" => clip.value()]; omitted="tempo")
        }
        ClipCommand::StretchAudioClipEdge { clip, frame, .. } => {
            describe!("stretch_audio_clip_edge"; ["clip" => clip.value(), "frame" => frame]; omitted="edge")
        }
        ClipCommand::ResizeAudioClipView { clip, .. } => {
            describe!("resize_audio_clip_view"; ["clip" => clip.value()]; omitted="operation")
        }
        ClipCommand::SetAudioClipWarp { clip, settings } => {
            describe!("set_audio_clip_warp"; ["clip" => clip.value(), "settings_present" => settings.is_some()]; omitted="")
        }
        ClipCommand::PaintClipDynamics { audio, velocities } => {
            describe!("paint_clip_dynamics"; ["audio_count" => audio.len(), "midi_count" => velocities.len()]; omitted="")
        }
        ClipCommand::SetAudioClipSourceGain { clip, points } => {
            describe!("set_audio_clip_source_gain"; ["clip" => clip.value(), "points_count" => points.len()]; omitted="")
        }
        ClipCommand::SetClipLooping { clip, looping } => {
            describe!("set_clip_looping"; ["clip" => clip.value(), "looping" => looping]; omitted="")
        }
        ClipCommand::SetClipSourcePhase { clip, phase } => {
            describe!("set_clip_source_phase"; ["clip" => clip.value(), "phase" => phase]; omitted="")
        }
        ClipCommand::RemoveClip(value0) => {
            describe!("remove_clip"; ["value0" => value0.value()]; omitted="")
        }
        ClipCommand::NudgeClip { clip, frames } => {
            describe!("nudge_clip"; ["clip" => clip.value(), "frames" => frames]; omitted="")
        }
        ClipCommand::TrimClipEndBy { clip, frames } => {
            describe!("trim_clip_end_by"; ["clip" => clip.value(), "frames" => frames]; omitted="")
        }
        ClipCommand::AddScene { name } => {
            describe!("add_scene"; ["name_redacted_bytes" => name.len()]; omitted="")
        }
        ClipCommand::InsertScene { name, before } => {
            describe!("insert_scene"; ["name_redacted_bytes" => name.len(), "before" => before.map(|id| id.value())]; omitted="")
        }
        ClipCommand::DuplicateScene(value0) => {
            describe!("duplicate_scene"; ["value0" => value0.value()]; omitted="")
        }
        ClipCommand::PlaceConsolePerformance(takes) => {
            describe!("place_console_performance"; ["takes_count" => takes.len()]; omitted="takes")
        }
        ClipCommand::SceneFromClips {
            name,
            clips,
            stopped,
        } => {
            describe!("scene_from_clips"; ["name_redacted_bytes" => name.len(), "clips_count" => clips.len(), "stopped_count" => stopped.len()]; omitted="")
        }
        ClipCommand::MoveScene { scene, before } => {
            describe!("move_scene"; ["scene" => scene.value(), "before" => before.map(|id| id.value())]; omitted="")
        }
        ClipCommand::RenameScene { scene, name } => {
            describe!("rename_scene"; ["scene" => scene.value(), "name_redacted_bytes" => name.len()]; omitted="")
        }
        ClipCommand::SetSceneFollowAction { scene, action } => {
            let after_bars = match action {
                hex_project::SceneFollowAction::None => 0_u16,
                hex_project::SceneFollowAction::NextScene { after_bars } => *after_bars,
            };
            describe!("set_scene_follow_action"; ["scene" => scene.value(), "after_bars" => after_bars]; omitted="")
        }
        ClipCommand::SetConsolePad(pad) => {
            describe!("set_console_pad"; ["channel" => pad.channel]; omitted="port,port_name,control,action")
        }
        ClipCommand::RemoveConsolePad(_) => {
            describe!("remove_console_pad"; []; omitted="action")
        }
        ClipCommand::SetSceneRecall {
            scene,
            values,
            morph_bars,
        } => {
            describe!("set_scene_recall"; ["scene" => scene.value(), "values" => values.len(), "bars" => *morph_bars]; omitted="values")
        }
        ClipCommand::SetSceneLeadIn { scene, clip } => {
            let clip = clip.map(|clip| clip.value());
            describe!("set_scene_lead_in"; ["scene" => scene.value(), "clip" => clip]; omitted="")
        }
        ClipCommand::SetClipFollowAction { clip, action } => {
            let passes = action.map_or(0, |action| action.passes());
            let target = action.and_then(|action| match action.target() {
                hex_project::ClipFollowTarget::Next
                | hex_project::ClipFollowTarget::Pool { .. } => None,
                hex_project::ClipFollowTarget::Clip(target) => Some(target.value()),
            });
            describe!("set_clip_follow_action"; ["clip" => clip.value(), "passes" => passes, "target" => target]; omitted="")
        }
        ClipCommand::RemoveScene(value0) => {
            describe!("remove_scene"; ["value0" => value0.value()]; omitted="")
        }
        ClipCommand::CreateSessionMidiClip {
            track,
            scene,
            name,
            source_length,
        } => {
            describe!("create_session_midi_clip"; ["track" => track.value(), "scene" => scene.value(), "name_redacted_bytes" => name.len(), "source_length_beats_q32" => source_length.raw()]; omitted="")
        }
        ClipCommand::CreateSessionAudioClip {
            track,
            scene,
            name,
            asset,
            source_start,
            source_end,
        } => {
            describe!("create_session_audio_clip"; ["track" => track.value(), "scene" => scene.value(), "name_redacted_bytes" => name.len(), "asset" => asset.value(), "source_start" => source_start, "source_end" => source_end]; omitted="")
        }
        ClipCommand::CopyArrangementAudioClipToSession { source, scene } => {
            describe!("copy_arrangement_audio_clip_to_session"; ["source" => source.value(), "scene" => scene.value()]; omitted="")
        }
        ClipCommand::CopyArrangementMidiToSession { source, scene } => {
            describe!("copy_arrangement_midi_to_session"; ["source" => source.value(), "scene" => scene.value()]; omitted="")
        }
        ClipCommand::CopyTimeRangeToConsole {
            range,
            track,
            scene,
        } => {
            describe!("copy_time_range_to_console"; ["start" => range.start(), "end" => range.end(), "tracks" => range.tracks().len(), "track" => track.value(), "scene" => scene.value()]; omitted="")
        }
        ClipCommand::ExchangeSectionAlternative { section, scene } => {
            describe!("exchange_section_alternative";["section"=>section.value(),"scene"=>scene.value()];omitted="")
        }
        ClipCommand::CaptureSectionAlternative(section) => {
            describe!("capture_section_alternative";["section"=>section.value()];omitted="")
        }
        ClipCommand::CopyArrangementSceneToConsole {
            section,
            before,
            alias,
        } => {
            describe!("copy_arrangement_scene_to_console"; ["section" => section.value(), "before" => before.map(|id| id.value()), "alias" => alias]; omitted="")
        }
        ClipCommand::CopyArrangementClipToConsoleCell { clip, track, scene } => {
            describe!("copy_arrangement_clip_to_console_cell"; ["clip" => clip.value(), "track" => track.value(), "scene" => scene.value()]; omitted="")
        }
        ClipCommand::CopyConsoleClipToArrangement {
            source_track,
            scene,
            clip,
            track,
            start,
        } => {
            describe!("copy_console_clip_to_arrangement"; ["source_track" => source_track.value(), "scene" => scene.value(), "clip" => clip.value(), "track" => track.value(), "start" => start.raw()]; omitted="")
        }
        ClipCommand::CopyArrangementAudioClipToNewSessionTrack {
            source,
            before_track,
            initial_gain,
            ..
        } => {
            describe!("copy_arrangement_audio_clip_to_new_session_track"; ["source" => source.value(), "before_track" => before_track.map(|id| id.value()), "initial_gain" => initial_gain]; omitted="scene")
        }
        ClipCommand::CopyArrangementMidiToNewSessionTrack {
            source,
            before_track,
            initial_gain,
            ..
        } => {
            describe!("copy_arrangement_midi_to_new_session_track"; ["source" => source.value(), "before_track" => before_track.map(|id| id.value()), "initial_gain" => initial_gain]; omitted="scene")
        }
        ClipCommand::PlaceConsoleSelection {
            placements, group, ..
        } => {
            describe!("place_console_selection"; ["count" => placements.len(), "group" => group.map(|id|id.value())]; omitted="")
        }
        ClipCommand::TransferSessionClips {
            placements, copy, ..
        } => {
            describe!("transfer_session_clips"; ["count" => placements.len(), "copy" => copy]; omitted="")
        }
        ClipCommand::MoveSessionCell {
            from_track,
            from_scene,
            to_track,
            to_scene,
        } => {
            describe!("move_session_cell"; ["from_track" => from_track.value(), "from_scene" => from_scene.value(), "to_track" => to_track.value(), "to_scene" => to_scene.value()]; omitted="")
        }
        ClipCommand::DuplicateSessionMidiCell {
            track,
            from_scene,
            to_scene,
        } => {
            describe!("duplicate_session_midi_cell"; ["track" => track.value(), "from_scene" => from_scene.value(), "to_scene" => to_scene.value()]; omitted="")
        }
        ClipCommand::DuplicateSessionAudioCell {
            track,
            from_scene,
            to_scene,
        } => {
            describe!("duplicate_session_audio_cell"; ["track" => track.value(), "from_scene" => from_scene.value(), "to_scene" => to_scene.value()]; omitted="")
        }
        ClipCommand::SetSessionAudioClipLoop { clip, loop_range } => {
            describe!("set_session_audio_clip_loop"; ["clip" => clip.value(), "loop_range_present" => loop_range.is_some()]; omitted="")
        }
        ClipCommand::SetSessionAudioClipSource {
            clip,
            asset,
            source_start,
            source_end,
        } => {
            describe!("set_session_audio_clip_source"; ["clip" => clip.value(), "asset" => asset.value(), "source_start" => source_start, "source_end" => source_end]; omitted="")
        }
        ClipCommand::ClearSessionCell { track, scene } => {
            describe!("clear_session_cell"; ["track" => track.value(), "scene" => scene.value()]; omitted="")
        }
        ClipCommand::SetSessionStopCell { track, scene } => {
            describe!("set_session_stop_cell"; ["track" => track.value(), "scene" => scene.value()]; omitted="")
        }
        ClipCommand::SetSessionMidiClipSource {
            clip,
            source_length,
            source_start,
            loop_start,
            loop_end,
            looping,
        } => {
            describe!("set_session_midi_clip_source"; ["clip" => clip.value(), "source_length_beats_q32" => source_length.raw(), "source_start_beats_q32" => source_start.raw(), "loop_start_beats_q32" => loop_start.raw(), "loop_end_beats_q32" => loop_end.raw(), "looping" => looping]; omitted="")
        }
        ClipCommand::RenameSessionMidiClip { clip, name } => {
            describe!("rename_session_midi_clip"; ["clip" => clip.value(), "name_redacted_bytes" => name.len()]; omitted="")
        }
        ClipCommand::RemoveClipSilence { clips, fade_ms } => {
            describe!("remove_clip_silence"; ["clips_count" => clips.len(), "fade_ms" => fade_ms.unwrap_or_default()]; omitted="")
        }
    }
}
