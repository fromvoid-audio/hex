//! Exhaustive privacy-safe projection of `hex_project::Command`.

use super::{
    super::{Description, FirstIds},
    clip_edit,
};
use hex_project::{
    AutomationCommand, ClipCommand, Command, DeviceCommand, ExistingAudioPlacement, MidiCommand,
    RoutingCommand, SectionCommand, TrackCommand,
};

pub(in super::super) fn command(value: &Command) -> Description {
    match value {
        Command::Track(cmd) => track_command(cmd),
        Command::Clip(cmd) => clip_command(cmd),
        Command::Midi(cmd) => midi_command(cmd),
        Command::Device(cmd) => device_command(cmd),
        Command::Section(cmd) => section_command(cmd),
        Command::Routing(cmd) => routing_command(cmd),
        Command::Automation(cmd) => automation_command(cmd),
    }
}

fn track_command(value: &TrackCommand) -> Description {
    match value {
        TrackCommand::RetrospectiveCapture { commands, .. } => {
            describe!("retrospective_capture"; ["command_count" => commands.len()]; omitted="commands,session_notes")
        }
        TrackCommand::GroupTracks { tracks, name } => {
            describe!("group_tracks"; ["tracks_count" => tracks.ids().len(), "tracks_first_ids" => FirstIds(tracks.ids()), "name_redacted_bytes" => name.len()]; omitted="")
        }
        TrackCommand::UngroupTrack(value0) => {
            describe!("ungroup_track"; ["value0" => value0.value()]; omitted="")
        }
        TrackCommand::ReparentTracks { tracks, .. } => {
            describe!("reparent_tracks"; ["tracks_count" => tracks.ids().len(), "tracks_first_ids" => FirstIds(tracks.ids())]; omitted="destination")
        }
        TrackCommand::DuplicateTracks {
            tracks,
            without_clips,
        } => {
            describe!("duplicate_tracks"; ["tracks_count" => tracks.ids().len(), "tracks_first_ids" => FirstIds(tracks.ids()), "without_clips" => without_clips]; omitted="")
        }
        TrackCommand::SetTuning(_) => describe!("set_tuning"; []; omitted="value0"),
        TrackCommand::SetTrackColor { track, .. } => {
            describe!("set_track_color"; ["track" => track.value()]; omitted="color")
        }
        TrackCommand::ToggleTrackFocalRange {
            tracks, start, end, ..
        } => {
            describe!("toggle_track_focal_range"; ["track_count" => tracks.len(), "start_raw" => start.raw(), "end_raw" => end.raw()]; omitted="tracks,mark_type")
        }
        TrackCommand::RemoveTrackFocalRange { track, start, end } => {
            describe!("remove_track_focal_range"; ["track" => track.value(), "start_raw" => start.raw(), "end_raw" => end.raw()]; omitted="")
        }
        TrackCommand::SeedDefaultMarkTypes => {
            describe!("seed_default_mark_types"; []; omitted="")
        }
        TrackCommand::AddMarkType { name, .. } => {
            describe!("add_mark_type"; ["name_redacted_bytes" => name.len()]; omitted="color")
        }
        TrackCommand::UpdateMarkType {
            mark_type, name, ..
        } => {
            describe!("update_mark_type"; ["mark_type" => mark_type.value(), "name_redacted_bytes" => name.len()]; omitted="color")
        }
        TrackCommand::RemoveMarkType(mark_type) => {
            describe!("remove_mark_type"; ["mark_type" => mark_type.value()]; omitted="")
        }
        TrackCommand::InsertTrackWithDevice {
            name,
            before_track,
            state,
            ..
        } => {
            describe!("insert_track_with_device"; ["name_redacted_bytes" => name.len(), "before_track" => before_track.map(|id| id.value()), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="slot")
        }
        TrackCommand::InsertDefaultTrackWithDevice {
            before_track,
            state,
            device_name,
            ..
        } => {
            describe!("insert_default_track_with_device"; ["before_track" => before_track.map(|id| id.value()), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len(), "device_name_redacted_bytes" => device_name.len()]; omitted="slot")
        }
        TrackCommand::InsertDefaultTrackWithDeviceAndGain {
            before_track,
            state,
            device_name,
            gain,
            ..
        } => {
            describe!("insert_default_track_with_device_and_gain"; ["before_track" => before_track.map(|id| id.value()), "state_type" => state.type_id().as_str(), "device_name_redacted_bytes" => device_name.len(), "gain" => gain]; omitted="slot,state")
        }
        TrackCommand::FreezeTrack {
            track,
            start,
            duration,
            frames,
            ..
        } => {
            describe!("freeze_track"; ["track" => track.value(), "start" => start, "duration" => duration, "frames" => frames]; omitted="path")
        }
        TrackCommand::FreezeTrackWithAsset {
            track,
            asset,
            start,
            duration,
        } => {
            describe!("freeze_track_with_asset"; ["track" => track.value(), "asset" => asset.value(), "start" => start, "duration" => duration]; omitted="")
        }
        TrackCommand::UnfreezeTrack { track } => {
            describe!("unfreeze_track"; ["track" => track.value()]; omitted="")
        }
        TrackCommand::AddReturnTrack { name } => {
            describe!("add_return_track"; ["name_redacted_bytes" => name.len()]; omitted="")
        }
        TrackCommand::AddReturnTrackWithGain { name, gain } => {
            describe!("add_return_track_with_gain"; ["name_redacted_bytes" => name.len(), "gain" => gain]; omitted="")
        }
        TrackCommand::RemoveReturnTrack(value0) => {
            describe!("remove_return_track"; ["value0" => value0.value()]; omitted="")
        }
        TrackCommand::RenameReturnTrack { return_track, name } => {
            describe!("rename_return_track"; ["return_track" => return_track.value(), "name_redacted_bytes" => name.len()]; omitted="")
        }
        TrackCommand::ReturnGain { return_track, gain } => {
            describe!("return_gain"; ["return_track" => return_track.value(), "gain" => gain]; omitted="")
        }
        TrackCommand::ReturnMute {
            return_track,
            muted,
        } => {
            describe!("return_mute"; ["return_track" => return_track.value(), "muted" => muted]; omitted="")
        }
        TrackCommand::SetReturnSend {
            track,
            return_track,
            gain,
        } => {
            describe!("set_return_send"; ["track" => track.value(), "return_track" => return_track.value(), "gain" => gain]; omitted="")
        }
        TrackCommand::PasteTracks { .. } => {
            describe!("paste_tracks"; []; omitted="clipboard,destination")
        }
        TrackCommand::AddTrack { name } => {
            describe!("add_track"; ["name_redacted_bytes" => name.len()]; omitted="")
        }
        TrackCommand::InsertDefaultTrack { before_track } => {
            describe!("insert_default_track"; ["before_track" => before_track.map(|id| id.value())]; omitted="")
        }
        TrackCommand::InsertDefaultTrackWithGain { before_track, gain } => {
            describe!("insert_default_track_with_gain"; ["before_track" => before_track.map(|id| id.value()), "gain" => gain]; omitted="")
        }
        TrackCommand::InsertTrack { name, before_track } => {
            describe!("insert_track"; ["name_redacted_bytes" => name.len(), "before_track" => before_track.map(|id| id.value())]; omitted="")
        }
        TrackCommand::MoveTrackBefore { track, before } => {
            describe!("move_track_before"; ["track" => track.value(), "before" => before.map(|id| id.value())]; omitted="")
        }
        TrackCommand::MoveTracksBefore { tracks, before } => {
            describe!("move_tracks_before"; ["tracks_count" => tracks.ids().len(), "tracks_first_ids" => FirstIds(tracks.ids()), "before" => before.map(|id| id.value())]; omitted="")
        }
        TrackCommand::RemoveTrack(value0) => {
            describe!("remove_track"; ["value0" => value0.value()]; omitted="")
        }
        TrackCommand::RemoveTracks(value0) => {
            describe!("remove_tracks"; ["value0_count" => value0.len()]; omitted="")
        }
        TrackCommand::SetTrackTags { track, tags } => {
            describe!("set_track_tags"; ["track" => track.value(), "tags_count" => tags.len()]; omitted="tag_text")
        }
        TrackCommand::RenameTrack { track, name } => {
            describe!("rename_track"; ["track" => track.value(), "name_redacted_bytes" => name.len()]; omitted="")
        }
        TrackCommand::Gain { track, gain } => {
            describe!("gain"; ["track" => track.value(), "gain" => gain]; omitted="")
        }
        TrackCommand::SetTrackGains { gains } => {
            describe!("set_track_gains"; ["tracks_count" => gains.len()]; omitted="gains")
        }
        TrackCommand::Balance { track, balance } => {
            describe!("balance"; ["track" => track.value(), "balance" => balance]; omitted="")
        }
        TrackCommand::MasterGain { gain } => {
            describe!("master_gain"; ["gain" => gain]; omitted="")
        }
        TrackCommand::SetProjectTempo { .. } => {
            describe!("set_project_tempo"; []; omitted="tempo")
        }
        TrackCommand::SetTempoPoint { beat, .. } => {
            describe!("set_tempo_point"; ["beat_beats_q32" => beat.raw()]; omitted="tempo")
        }
        TrackCommand::SetMeterPoint { beat, .. } => {
            describe!("set_meter_point"; ["beat_beats_q32" => beat.raw()]; omitted="meter")
        }
        TrackCommand::Mute { track, muted } => {
            describe!("mute"; ["track" => track.value(), "muted" => muted]; omitted="")
        }
        TrackCommand::ToggleSoloTracks { tracks, exclusive } => {
            describe!("toggle_solo_tracks"; ["tracks_count" => tracks.ids().len(), "tracks_first_ids" => FirstIds(tracks.ids()), "exclusive" => exclusive]; omitted="")
        }
        TrackCommand::ToggleSolo { track, exclusive } => {
            describe!("toggle_solo"; ["track" => track.value(), "exclusive" => exclusive]; omitted="")
        }
        TrackCommand::SetLoopRegion {
            start,
            end,
            enabled,
        } => {
            describe!("set_loop_region"; ["start" => start, "end" => end, "enabled" => enabled]; omitted="")
        }
        TrackCommand::ToggleLoopRegion => describe!("toggle_loop_region"; []; omitted=""),
        TrackCommand::ClearLoopRegion => describe!("clear_loop_region"; []; omitted=""),
        TrackCommand::GainBy { track, amount } => {
            describe!("gain_by"; ["track" => track.value(), "amount" => amount]; omitted="")
        }
        TrackCommand::BalanceBy { track, amount } => {
            describe!("balance_by"; ["track" => track.value(), "amount" => amount]; omitted="")
        }
        TrackCommand::MasterGainBy { amount } => {
            describe!("master_gain_by"; ["amount" => amount]; omitted="")
        }
        TrackCommand::ToggleMute(value0) => {
            describe!("toggle_mute"; ["value0" => value0.value()]; omitted="")
        }
        TrackCommand::ToggleTracksMute(value0) => {
            describe!("toggle_tracks_mute"; ["value0_count" => value0.ids().len(), "value0_first_ids" => FirstIds(value0.ids())]; omitted="")
        }
    }
}

fn clip_command(value: &ClipCommand) -> Description {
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
        ClipCommand::SetTimeRangeActive { active, .. } => {
            describe!("set_time_range_active"; ["active" => active]; omitted="range")
        }
        ClipCommand::EditClips { clips, edit } => {
            let mut description =
                describe!("edit_clips"; ["clips_count" => clips.len()]; omitted="");
            description.nested("edit", self::clip_edit(edit));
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
        } => {
            describe!("import_prepared_session_audio_clip"; ["track" => track.value(), "scene" => scene.value(), "name_redacted_bytes" => name.len(), "path_redacted_bytes" => path.as_os_str().len(), "source_sample_rate" => source_sample_rate, "source_frames" => source_frames, "playback_frames" => playback_frames, "conversion_version" => conversion_version, "source_start" => source_start, "source_end" => source_end]; omitted="")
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
        ClipCommand::GroupTimeRange(_) | ClipCommand::GroupTimeRangeOrCreate(_) => {
            describe!("group_time_range"; []; omitted="value0")
        }
        ClipCommand::GroupAudioEventRange { clip, start, end } => {
            describe!("group_audio_event_range"; ["clip" => clip.value(), "start" => start, "end" => end]; omitted="")
        }
        ClipCommand::ReverseClips(value0) => {
            describe!("reverse_clips"; ["value0_count" => value0.len()]; omitted="")
        }
        ClipCommand::SplitClip { clip, frame } => {
            describe!("split_clip"; ["clip" => clip.value(), "frame" => frame]; omitted="")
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
        ClipCommand::SetAudioClipGain { clip, millidb } => {
            describe!("set_audio_clip_gain"; ["clip" => clip.value(), "millidb" => millidb]; omitted="")
        }
        ClipCommand::SetAudioClipPitch { clip, cents } => {
            describe!("set_audio_clip_pitch"; ["clip" => clip.value(), "cents" => cents]; omitted="")
        }
        ClipCommand::SetAudioClipMusical { clip, enabled } => {
            describe!("set_audio_clip_musical"; ["clip" => clip.value(), "enabled" => enabled]; omitted="")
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
    }
}

fn midi_command(value: &MidiCommand) -> Description {
    match value {
        MidiCommand::AddMidiTrack { name } => {
            describe!("add_midi_track"; ["name_redacted_bytes" => name.len()]; omitted="")
        }
        MidiCommand::PlaceMidiClip {
            track,
            start,
            length,
        } => {
            describe!("place_midi_clip"; ["track" => track.value(), "start_beats_q32" => start.raw(), "length_beats_q32" => length.raw()]; omitted="")
        }
        MidiCommand::PlaceMidiClipWithOverwrite {
            track,
            start,
            length,
        } => {
            describe!("place_midi_clip_with_overwrite"; ["track" => track.value(), "start_beats_q32" => start.raw(), "length_beats_q32" => length.raw()]; omitted="")
        }
        MidiCommand::PlaceMidiClipWithNotes {
            track,
            start,
            length,
            notes,
        } => {
            describe!("place_midi_clip_with_notes"; ["track" => track.value(), "start_beats_q32" => start.raw(), "length_beats_q32" => length.raw(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::PlaceMidiClipWithExpressiveNotes {
            track,
            start,
            length,
            notes,
        } => {
            describe!("place_midi_clip_with_expressive_notes"; ["track" => track.value(), "start_beats_q32" => start.raw(), "length_beats_q32" => length.raw(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::ExtendMidiClipWithNotes {
            clip,
            length,
            notes,
        } => {
            describe!("extend_midi_clip_with_notes"; ["clip" => clip.value(), "length_beats_q32" => length.raw(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::ExtendMidiClipWithExpressiveNotes {
            clip,
            length,
            notes,
        } => {
            describe!("extend_midi_clip_with_expressive_notes"; ["clip" => clip.value(), "length_beats_q32" => length.raw(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::TrimMidiClipEdge { clip, beat, .. } => {
            describe!("trim_midi_clip_edge"; ["clip" => clip.value(), "beat_beats_q32" => beat.raw()]; omitted="edge")
        }
        MidiCommand::StretchMidiClipEdge { clip, beat, .. } => {
            describe!("stretch_midi_clip_edge"; ["clip" => clip.value(), "beat_beats_q32" => beat.raw()]; omitted="edge")
        }
        MidiCommand::SplitMidiClip { clip, beat } => {
            describe!("split_midi_clip"; ["clip" => clip.value(), "beat_beats_q32" => beat.raw()]; omitted="")
        }
        MidiCommand::SetMidiClipSource {
            clip,
            source_length,
            source_start,
            loop_start,
            loop_end,
            looping,
            length,
        } => {
            describe!("set_midi_clip_source"; ["clip" => clip.value(), "source_length_beats_q32" => source_length.raw(), "source_start_beats_q32" => source_start.raw(), "loop_start_beats_q32" => loop_start.raw(), "loop_end_beats_q32" => loop_end.raw(), "looping" => looping, "length_beats_q32" => length.raw()]; omitted="")
        }
        MidiCommand::ResizeMidiClipView { clip, .. } => {
            describe!("resize_midi_clip_view"; ["clip" => clip.value()]; omitted="operation")
        }
        MidiCommand::ReplaceMidiClipVolume { clip, .. } => {
            describe!("replace_midi_clip_volume"; ["clip" => clip.value()]; omitted="volume")
        }
        MidiCommand::SetMidiClipGain { clip, gain } => {
            describe!("set_midi_clip_gain"; ["clip" => clip.value(), "millidb" => gain.millidb()]; omitted="")
        }
        MidiCommand::AddMidiNote {
            clip,
            start,
            duration,
            pitch,
            channel,
            velocity,
        } => {
            describe!("add_midi_note"; ["clip" => clip.value(), "start_beats_q32" => start.raw(), "duration_beats_q32" => duration.raw(), "pitch" => pitch, "channel" => channel, "velocity" => velocity]; omitted="")
        }
        MidiCommand::AddMidiNotes { clip, notes } => {
            describe!("add_midi_notes"; ["clip" => clip.value(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::AddMidiNotesWithExpression { clip, notes } => {
            describe!("add_midi_notes_with_expression"; ["clip" => clip.value(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::EditMidiNotes {
            clip,
            remove,
            insert,
        } => {
            describe!("edit_midi_notes"; ["clip" => clip.value(), "remove_count" => remove.len(), "insert_count" => insert.len()]; omitted="")
        }
        MidiCommand::EditMidiNotesWithExpression {
            clip,
            remove,
            insert,
        } => {
            describe!("edit_midi_notes_with_expression"; ["clip" => clip.value(), "remove_count" => remove.len(), "insert_count" => insert.len()]; omitted="")
        }
        MidiCommand::EditMidiNotesWithSourceExtent {
            clip,
            remove,
            insert,
        } => {
            describe!("edit_midi_notes_with_source_extent"; ["clip" => clip.value(), "remove_count" => remove.len(), "insert_count" => insert.len()]; omitted="")
        }
        MidiCommand::DuplicateMidiSourceRange { clip, start, end } => {
            describe!("duplicate_midi_source_range"; ["clip" => clip.value(), "start_beats_q32" => start.raw(), "end_beats_q32" => end.raw()]; omitted="")
        }
        MidiCommand::UpdateMidiNote {
            note,
            start,
            duration,
            pitch,
            channel,
            velocity,
        } => {
            describe!("update_midi_note"; ["note" => note.value(), "start_beats_q32" => start.raw(), "duration_beats_q32" => duration.raw(), "pitch" => pitch, "channel" => channel, "velocity" => velocity]; omitted="")
        }
        MidiCommand::UpdateMidiNotesWithSourcePrefix {
            clip,
            prefix,
            notes,
        } => {
            describe!("update_midi_notes_with_source_prefix"; ["clip" => clip.value(),"prefix_beats_q32" => prefix.raw(),"notes_count" => notes.len()]; omitted="note_data")
        }
        MidiCommand::UpdateMidiNotesWithSourceExtent { clip, notes } => {
            describe!("update_midi_notes_with_source_extent"; ["clip" => clip.value(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::UpdateMidiNotes { clip, notes } => {
            describe!("update_midi_notes"; ["clip" => clip.value(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::SetMidiNotesActive {
            clip,
            notes,
            active,
        } => {
            describe!("set_midi_notes_active"; ["clip" => clip.value(), "notes_count" => notes.len(), "active" => active]; omitted="")
        }
        MidiCommand::SetMidiExpressionLane { clip, kind, points } => {
            describe!("set_midi_expression_lane"; ["clip" => clip.value(), "kind" => format!("{kind:?}"), "points_count" => points.len()]; omitted="point_data")
        }
        MidiCommand::SetMidiNoteExpression {
            clip,
            note,
            expression,
            points,
        } => {
            describe!("set_midi_note_expression"; ["clip" => clip.value(), "note" => note.value(), "pitch_cents" => expression.pitch_offset_cents, "timbre" => expression.timbre, "pressure" => expression.pressure, "points_count" => points.len()]; omitted="point_data")
        }
        MidiCommand::RemoveMidiNote(value0) => {
            describe!("remove_midi_note"; ["value0" => value0.value()]; omitted="")
        }
        MidiCommand::RemoveMidiNotes { clip, notes } => {
            describe!("remove_midi_notes"; ["clip" => clip.value(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::MoveMidiClip { clip, track, start } => {
            describe!("move_midi_clip"; ["clip" => clip.value(), "track" => track.value(), "start_beats_q32" => start.raw()]; omitted="")
        }
        MidiCommand::MoveMidiClipWithOverwrite { clip, track, start } => {
            describe!("move_midi_clip_with_overwrite"; ["clip" => clip.value(), "track" => track.value(), "start_beats_q32" => start.raw()]; omitted="")
        }
        MidiCommand::MoveMidiClipToNewTrack {
            clip,
            name,
            before_track,
            start,
            initial_gain,
        } => {
            describe!("move_midi_clip_to_new_track"; ["clip" => clip.value(), "name_redacted_bytes" => name.len(), "before_track" => before_track.map(|id| id.value()), "start_beats_q32" => start.raw(), "initial_gain" => initial_gain]; omitted="")
        }
        MidiCommand::CopyMidiClipTo { clip, track, start } => {
            describe!("copy_midi_clip_to"; ["clip" => clip.value(), "track" => track.value(), "start_beats_q32" => start.raw()]; omitted="")
        }
        MidiCommand::CopyMidiClipToNewTrack {
            clip,
            name,
            before_track,
            start,
            initial_gain,
        } => {
            describe!("copy_midi_clip_to_new_track"; ["clip" => clip.value(), "name_redacted_bytes" => name.len(), "before_track" => before_track.map(|id| id.value()), "start_beats_q32" => start.raw(), "initial_gain" => initial_gain]; omitted="")
        }
        MidiCommand::RemoveMidiClip(value0) => {
            describe!("remove_midi_clip"; ["value0" => value0.value()]; omitted="")
        }
        MidiCommand::DuplicateMidiClip(value0) => {
            describe!("duplicate_midi_clip"; ["value0" => value0.value()]; omitted="")
        }
    }
}

fn device_command(value: &DeviceCommand) -> Description {
    match value {
        DeviceCommand::InitializeDevice(initialization) => {
            let mut description = describe!("initialize_device"; ["comparison_present" => initialization.comparison().is_some()]; omitted="comparison");
            description.nested("creation", command(initialization.command()));
            description
        }
        DeviceCommand::CreateNativeSource {
            name,
            devices,
            instrument_index,
        } => {
            describe!("create_native_source"; ["name_redacted_bytes" => name.len(), "devices_count" => devices.len(), "instrument_index" => instrument_index]; omitted="")
        }
        DeviceCommand::BindTrackSource { track, source } => {
            describe!("bind_track_source"; ["track" => track.value(), "source" => source.map(|id| id.value())]; omitted="")
        }
        DeviceCommand::SetNativeSourceReceiver { source, track } => {
            describe!("set_native_source_receiver"; ["source" => source.value(), "track" => track.map(|id| id.value())]; omitted="")
        }
        DeviceCommand::RenameNativeSource { source, name } => {
            describe!("rename_native_source"; ["source" => source.value(), "name_redacted_bytes" => name.len()]; omitted="")
        }
        DeviceCommand::RemoveNativeSource(value0) => {
            describe!("remove_native_source"; ["value0" => value0.value()]; omitted="")
        }
        DeviceCommand::InsertMainDevice { before, state } => {
            describe!("insert_main_device"; ["before" => before.map(|id| id.value()), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="")
        }
        DeviceCommand::ReplaceMainDevice { replacing, state } => {
            describe!("replace_main_device"; ["replacing" => replacing.value(), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="")
        }
        DeviceCommand::MoveMainDevice { device, before } => {
            describe!("move_main_device"; ["device" => device.value(), "before" => before.map(|id| id.value())]; omitted="")
        }
        DeviceCommand::InsertDevice {
            track,
            before,
            state,
        } => {
            describe!("insert_device"; ["track" => track.value(), "before" => before.map(|id| id.value()), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="")
        }
        DeviceCommand::ReplaceTrackDevice {
            track,
            replacing,
            state,
        } => {
            describe!("replace_track_device"; ["track" => track.value(), "replacing" => replacing.value(), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="")
        }
        DeviceCommand::LoadInstrument {
            track,
            replacing,
            state,
            device_name,
        } => {
            describe!("load_instrument"; ["track" => track.value(), "replacing" => replacing.map(|id| id.value()), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len(), "device_name_redacted_bytes" => device_name.len()]; omitted="")
        }
        DeviceCommand::InsertMidiProcessor { track, state } => {
            describe!("insert_midi_processor"; ["track" => track.value(), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="")
        }
        DeviceCommand::RemoveMidiProcessor { track } => {
            describe!("remove_midi_processor"; ["track" => track.value()]; omitted="")
        }
        DeviceCommand::ReplaceTrackMidiProcessor {
            track,
            replacing,
            state,
        } => {
            describe!("replace_track_midi_processor"; ["track" => track.value(), "replacing" => replacing.value(), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="")
        }
        DeviceCommand::InsertInstrument { track, state } => {
            describe!("insert_instrument"; ["track" => track.value(), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="")
        }
        DeviceCommand::RemoveInstrument { track } => {
            describe!("remove_instrument"; ["track" => track.value()]; omitted="")
        }
        DeviceCommand::ReplaceTrackInstrument {
            track,
            replacing,
            state,
        } => {
            describe!("replace_track_instrument"; ["track" => track.value(), "replacing" => replacing.value(), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="")
        }
        DeviceCommand::RemoveDevice(value0) => {
            describe!("remove_device"; ["value0" => value0.value()]; omitted="")
        }
        DeviceCommand::MoveDevice {
            device,
            track,
            before,
        } => {
            describe!("move_device"; ["device" => device.value(), "track" => track.value(), "before" => before.map(|id| id.value())]; omitted="")
        }
        DeviceCommand::MoveTrackDevice {
            device,
            track,
            before,
        } => {
            describe!("move_track_device"; ["device" => device.value(), "track" => track.value(), "before" => before.map(|id| id.value())]; omitted="")
        }
        DeviceCommand::InsertNestedDevice { parent, state } => {
            describe!("insert_nested_device"; ["parent" => parent.value(), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="")
        }
        DeviceCommand::MoveNativeSourceDevice {
            source,
            device,
            before,
        } => {
            describe!("move_native_source_device"; ["source" => source.value(), "device" => device.value(), "before" => before.map(|id| id.value())]; omitted="")
        }
        DeviceCommand::ReparentDevice { device, parent } => {
            describe!("reparent_device"; ["device" => device.value(), "parent" => parent.map(|id| id.value())]; omitted="")
        }
        DeviceCommand::ReplaceDeviceModulation { device, modulation } => {
            describe!("replace_device_modulation"; ["device" => device.value(), "source_count" => modulation.sources().len(), "route_count" => modulation.routes().len()]; omitted="")
        }
        DeviceCommand::ManualDeviceEdit {
            device,
            state,
            targets,
        } => {
            describe!("manual_device_edit"; ["device" => device.value(), "state_type" => state.type_id().as_str(), "state_payload_bytes" => state.payload().len(), "targets_count" => targets.len()]; omitted="")
        }
        DeviceCommand::ReplaceDeviceState { device, state } => {
            describe!("replace_device_state"; ["device" => device.value(), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="")
        }
        DeviceCommand::ReplaceDeviceStateWithIdentityReservation {
            device,
            expected_state,
            state,
            expected_next_id,
            reserved_ids,
            ..
        } => {
            describe!("replace_device_state_with_identity_reservation"; ["device" => device.value(), "expected_state_type" => expected_state.type_id().as_str(), "expected_state_state_version" => expected_state.state_version(), "expected_state_payload_bytes" => expected_state.payload().len(), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len(), "expected_next_id" => expected_next_id, "reserved_ids" => reserved_ids]; omitted="expected_variant")
        }
        DeviceCommand::SetDeviceBypass { device, bypassed } => {
            describe!("set_device_bypass"; ["device" => device.value(), "bypassed" => bypassed]; omitted="")
        }
        DeviceCommand::ToggleDeviceBypass { device } => {
            describe!("toggle_device_bypass"; ["device" => device.value()]; omitted="")
        }
        DeviceCommand::CompareDevice { device, .. } => {
            describe!("compare_device"; ["device" => device.value()]; omitted="expected,action")
        }
        DeviceCommand::ReplaceDeviceComparison {
            device,
            state,
            comparison,
        } => {
            describe!("replace_device_comparison"; ["device" => device.value(), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len(), "comparison_present" => comparison.is_some()]; omitted="")
        }
        DeviceCommand::InsertReturnDevice {
            return_track,
            before,
            state,
        } => {
            describe!("insert_return_device"; ["return_track" => return_track.value(), "before" => before.map(|id| id.value()), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="")
        }
        DeviceCommand::ReplaceReturnDevice {
            return_track,
            replacing,
            state,
        } => {
            describe!("replace_return_device"; ["return_track" => return_track.value(), "replacing" => replacing.value(), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="")
        }
        DeviceCommand::MoveReturnDevice { device, before } => {
            describe!("move_return_device"; ["device" => device.value(), "before" => before.map(|id| id.value())]; omitted="")
        }
        DeviceCommand::RemoveDevices { .. } => {
            describe!("remove_devices"; []; omitted="owner,selected")
        }
        DeviceCommand::ReorderDevices {
            selected, before, ..
        } => {
            describe!("reorder_devices"; ["devices" => selected.ids().len(), "before" => before.map(|id| id.value())]; omitted="owner,device ids")
        }
        DeviceCommand::MoveTrackDevices {
            source,
            selected,
            destination,
        } => {
            describe!("move_track_devices"; ["source" => source.value(), "destination" => destination.value(), "devices" => selected.ids().len()]; omitted="device ids")
        }
        DeviceCommand::PasteDevices { .. } => {
            describe!("paste_devices"; []; omitted="clipboard,owner,before")
        }
        DeviceCommand::ImportDeviceAsset {
            path,
            sample_rate,
            frames,
        } => {
            describe!("import_device_asset"; ["path_redacted_bytes" => path.as_os_str().len(), "sample_rate" => sample_rate, "frames" => frames]; omitted="")
        }
        DeviceCommand::ImportDeviceAssetIntoNewInstrument {
            destination,
            path,
            sample_rate,
            frames,
            state,
            ..
        } => {
            describe!("import_device_asset_into_new_instrument"; ["destination" => destination, "path_redacted_bytes" => path.as_os_str().len(), "sample_rate" => sample_rate, "frames" => frames, "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="source_slot")
        }
        DeviceCommand::ImportDeviceAssetReplacingInstrument {
            owner,
            device,
            expected_state,
            path,
            sample_rate,
            frames,
            state,
            ..
        } => {
            describe!("import_device_asset_replacing_instrument"; ["owner" => owner, "device" => device.value(), "expected_state_type" => expected_state.type_id().as_str(), "expected_state_state_version" => expected_state.state_version(), "expected_state_payload_bytes" => expected_state.payload().len(), "path_redacted_bytes" => path.as_os_str().len(), "sample_rate" => sample_rate, "frames" => frames, "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="source_slot")
        }
        DeviceCommand::ImportDeviceAssetForDeviceState {
            device,
            expected_state,
            path,
            sample_rate,
            frames,
            expected_asset,
            next_state,
        } => {
            describe!("import_device_asset_for_device_state"; ["device" => device.value(), "expected_state_type" => expected_state.type_id().as_str(), "expected_state_state_version" => expected_state.state_version(), "expected_state_payload_bytes" => expected_state.payload().len(), "path_redacted_bytes" => path.as_os_str().len(), "sample_rate" => sample_rate, "frames" => frames, "expected_asset" => expected_asset.value(), "next_state_type" => next_state.type_id().as_str(), "next_state_state_version" => next_state.state_version(), "next_state_payload_bytes" => next_state.payload().len()]; omitted="")
        }
    }
}

fn section_command(value: &SectionCommand) -> Description {
    match value {
        SectionCommand::AddArrangementLocator { frame } => {
            describe!("add_arrangement_locator"; ["frame" => frame]; omitted="")
        }
        SectionCommand::MoveArrangementLocator { locator, frame } => {
            describe!("move_arrangement_locator"; ["locator" => locator.value(), "frame" => frame]; omitted="")
        }
        SectionCommand::RenameArrangementLocator { locator, name } => {
            describe!("rename_arrangement_locator"; ["locator" => locator.value(), "name_redacted_bytes" => name.as_deref().map_or(0, str::len)]; omitted="")
        }
        SectionCommand::RemoveArrangementLocator(locator) => {
            describe!("remove_arrangement_locator"; ["locator" => locator.value()]; omitted="")
        }
        SectionCommand::AddArrangementSection {
            name, start, end, ..
        } => {
            describe!("add_arrangement_section"; ["name_redacted_bytes" => name.len(), "start_beats_q32" => start.raw(), "end_beats_q32" => end.raw()]; omitted="color")
        }
        SectionCommand::PlaceLinkedScene {
            scene, start, end, ..
        } => {
            describe!("place_linked_scene"; ["scene" => scene.value(), "start_beats_q32" => start.raw(), "end_beats_q32" => end.raw()]; omitted="color")
        }
        SectionCommand::UnlinkSectionScene(section) => {
            describe!("unlink_section_scene"; ["section" => section.value()]; omitted="")
        }
        SectionCommand::SetArrangementSectionRange {
            section,
            start,
            end,
        } => {
            describe!("set_arrangement_section_range"; ["section" => section.value(), "start_beats_q32" => start.raw(), "end_beats_q32" => end.raw()]; omitted="")
        }
        SectionCommand::MoveArrangementSectionMarker { section, start } => {
            describe!("move_arrangement_section_marker"; ["section" => section.value(), "start_beats_q32" => start.raw()]; omitted="")
        }
        SectionCommand::ResizeArrangementSectionMarker {
            section, boundary, ..
        } => {
            describe!("resize_arrangement_section_marker"; ["section" => section.value(), "boundary_beats_q32" => boundary.raw()]; omitted="edge")
        }
        SectionCommand::RenameArrangementSection { section, name } => {
            describe!("rename_arrangement_section"; ["section" => section.value(), "name_redacted_bytes" => name.len()]; omitted="")
        }
        SectionCommand::SetArrangementSectionColor { section, .. } => {
            describe!("set_arrangement_section_color"; ["section" => section.value()]; omitted="color")
        }
        SectionCommand::RemoveArrangementSection(value0) => {
            describe!("remove_arrangement_section"; ["value0" => value0.value()]; omitted="")
        }
        SectionCommand::ResizeArrangementSection {
            section, length, ..
        } => {
            describe!("resize_arrangement_section"; ["section" => section.value(), "length_beats_q32" => length.raw()]; omitted="edge")
        }
        SectionCommand::ResizeArrangementSectionEdge {
            section, boundary, ..
        } => {
            describe!("resize_arrangement_section_edge"; ["section" => section.value(), "boundary_beats_q32" => boundary.raw()]; omitted="edge")
        }
        SectionCommand::ResizeArrangementSectionBoundary {
            left,
            right,
            boundary,
            marker_only,
        } => {
            describe!("resize_arrangement_section_boundary"; ["left" => left.value(), "right" => right.value(), "boundary_beats_q32" => boundary.raw(), "marker_only" => marker_only]; omitted="")
        }
        SectionCommand::DeleteArrangementSection(value0) => {
            describe!("delete_arrangement_section"; ["value0" => value0.value()]; omitted="")
        }
        SectionCommand::DeleteArrangementTime { start, end } => {
            describe!("delete_arrangement_time"; ["start_beats_q32" => start.raw(), "end_beats_q32" => end.raw()]; omitted="")
        }
        SectionCommand::DuplicateArrangementSection(value0) => {
            describe!("duplicate_arrangement_section"; ["value0" => value0.value()]; omitted="")
        }
        SectionCommand::DuplicateArrangementTime {
            start,
            end,
            name,
            gap_name,
            ..
        } => {
            describe!("duplicate_arrangement_time"; ["start_beats_q32" => start.raw(), "end_beats_q32" => end.raw(), "name_redacted_bytes" => name.len(), "gap_name_redacted_bytes" => gap_name.len()]; omitted="color,gap_color")
        }
        SectionCommand::InsertArrangementTime {
            start,
            length,
            name,
            gap_name,
            ..
        } => {
            describe!("insert_arrangement_time"; ["start_beats_q32" => start.raw(), "length_beats_q32" => length.raw(), "name_redacted_bytes" => name.len(), "gap_name_redacted_bytes" => gap_name.len()]; omitted="color,gap_color")
        }
        SectionCommand::DuplicateArrangementSectionAt {
            section,
            target,
            after,
        } => {
            describe!("duplicate_arrangement_section_at"; ["section" => section.value(), "target" => target.value(), "after" => after]; omitted="")
        }
        SectionCommand::AppendArrangementSectionCopy {
            section,
            start,
            gap_name,
            ..
        } => {
            describe!("append_arrangement_section_copy"; ["section" => section.value(), "start_beats_q32" => start.raw(), "gap_name_redacted_bytes" => gap_name.len()]; omitted="gap_color")
        }
        SectionCommand::MoveArrangementSectionBeyondEnd {
            section,
            start,
            gap_name,
            ..
        } => {
            describe!("move_arrangement_section_beyond_end"; ["section" => section.value(), "start_beats_q32" => start.raw(), "gap_name_redacted_bytes" => gap_name.len()]; omitted="gap_color")
        }
        SectionCommand::ReplaceArrangementSection {
            source,
            target,
            copy,
        } => {
            describe!("replace_arrangement_section"; ["source" => source.value(), "target" => target.value(), "copy" => copy]; omitted="")
        }
        SectionCommand::PasteArrangementSection {
            clipboard,
            at,
            gap_name,
            ..
        } => {
            describe!("paste_arrangement_section"; ["at_beats_q32" => at.raw(), "length_beats_q32" => clipboard.length().raw(), "gap_name_redacted_bytes" => gap_name.len()]; omitted="clipboard,gap_color")
        }
        SectionCommand::SplitArrangementSection { section, at } => {
            describe!("split_arrangement_section"; ["section" => section.value(), "at_beats_q32" => at.raw()]; omitted="")
        }
        SectionCommand::MergeArrangementSections(value0) => {
            describe!("merge_arrangement_sections"; ["value0_count" => value0.len()]; omitted="")
        }
        SectionCommand::ReorderSectionBefore { section, before } => {
            describe!("reorder_section_before"; ["section" => section.value(), "before" => before.value()]; omitted="")
        }
        SectionCommand::ReorderSectionAfter { section, after } => {
            describe!("reorder_section_after"; ["section" => section.value(), "after" => after.value()]; omitted="")
        }
    }
}

fn routing_command(value: &RoutingCommand) -> Description {
    match value {
        RoutingCommand::SetRouting(value0) => {
            describe!("set_routing"; ["value0_count" => value0.len()]; omitted="")
        }
        RoutingCommand::SetAudioFeed {
            destination, gain, ..
        } => {
            describe!("set_audio_feed"; ["destination" => destination.value(), "gain" => gain]; omitted="source")
        }
        RoutingCommand::SetSidechain { device, source } => {
            describe!("set_sidechain"; ["device" => device.value(), "source" => source.map(|id| id.value())]; omitted="")
        }
        RoutingCommand::SetDeviceOutputRoute {
            device, bus_index, ..
        } => {
            describe!("set_device_output_route"; ["device" => device.value(), "bus_index" => bus_index]; omitted="destination")
        }
        RoutingCommand::SetMidiSource {
            destination,
            source,
        } => {
            describe!("set_midi_source"; ["destination" => destination.value(), "source" => source.map(|id| id.value())]; omitted="")
        }
        RoutingCommand::AssignTrackAudioInput { destination, .. } => {
            describe!("assign_track_audio_input"; ["destination" => destination.value()]; omitted="source")
        }
        RoutingCommand::SetTrackOutput { track, .. } => {
            describe!("set_track_output"; ["track" => track.value()]; omitted="destination")
        }
        RoutingCommand::SetTrackInputMonitoring { track, .. } => {
            describe!("set_track_input_monitoring"; ["track" => track.value()]; omitted="mode")
        }
        RoutingCommand::SetReturnFeed {
            source,
            destination,
            gain,
        } => {
            describe!("set_return_feed"; ["source" => source.value(), "destination" => destination.value(), "gain" => gain]; omitted="")
        }
    }
}

fn automation_command(value: &AutomationCommand) -> Description {
    match value {
        AutomationCommand::WithLockedAutomation(inner) => {
            let mut description = describe!("with_locked_automation"; []; omitted="");
            description.nested("command", command(inner));
            description
        }
        AutomationCommand::SpliceGainTouch {
            track,
            expected_epoch,
            ..
        } => {
            describe!("splice_gain_touch"; ["track" => track.value(), "expected_epoch" => expected_epoch]; omitted="span")
        }
        AutomationCommand::SpliceGainTouchBatch {
            track,
            expected_epoch,
            spans,
        } => {
            describe!("splice_gain_touch_batch"; ["track" => track.value(), "expected_epoch" => expected_epoch, "spans_count" => spans.len()]; omitted="")
        }
        AutomationCommand::ReplaceTrackGainEnvelope { track, points } => {
            describe!("replace_track_gain_envelope"; ["track" => track.value(), "points_count" => points.len()]; omitted="")
        }
        AutomationCommand::UpsertTrackGainPoint { track, .. } => {
            describe!("upsert_track_gain_point"; ["track" => track.value()]; omitted="point")
        }
        AutomationCommand::MoveTrackGainPoint { track, from, to } => {
            describe!("move_track_gain_point"; ["track" => track.value(), "from_beats_q32" => from.raw(), "to_beats_q32" => to.raw()]; omitted="")
        }
        AutomationCommand::RemoveTrackGainPoint { track, beat } => {
            describe!("remove_track_gain_point"; ["track" => track.value(), "beat_beats_q32" => beat.raw()]; omitted="")
        }
        AutomationCommand::ClearTrackGainEnvelope { track } => {
            describe!("clear_track_gain_envelope"; ["track" => track.value()]; omitted="")
        }
        AutomationCommand::SetTrackMixerAutomation { track, points, .. } => {
            describe!("set_track_mixer_automation"; ["track" => track.value(), "points_count" => points.len()]; omitted="target")
        }
        AutomationCommand::SpliceDeviceAutomationTouch {
            device,
            target,
            spans,
            ..
        } => {
            describe!("splice_device_automation_touch"; ["device" => device.value(), "target" => target, "span_count" => spans.len()]; omitted="")
        }
        AutomationCommand::SpliceVst3AutomationTouchGroup { device, lanes, .. } => {
            describe!("splice_vst3_automation_touch_group"; ["device" => device.value(), "lane_count" => lanes.len()]; omitted="")
        }
        AutomationCommand::ReplaceDeviceAutomationTarget {
            device,
            target,
            points,
        } => {
            describe!("replace_device_automation_target"; ["device" => device.value(), "target" => target, "points_count" => points.len()]; omitted="")
        }
        AutomationCommand::ReplaceDeviceAutomation {
            device,
            parameter,
            points,
        } => {
            describe!("replace_device_automation"; ["device" => device.value(), "parameter" => parameter.value(), "points_count" => points.len()]; omitted="")
        }
        AutomationCommand::SetDeviceAutomationReadSelection {
            device,
            target,
            selection,
        } => {
            describe!("device_automation_read_selection"; ["device" => device.value(), "target" => target, "selection" => format!("{selection:?}")]; omitted="")
        }
        AutomationCommand::ReenableDeviceAutomation => {
            describe!("reenable_device_automation"; []; omitted="")
        }
    }
}
