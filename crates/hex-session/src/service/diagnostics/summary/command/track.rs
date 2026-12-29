//! Exhaustive privacy-safe projection of `hex_project::TrackCommand`.

use super::{Description, FirstIds};
use hex_project::TrackCommand;

pub(super) fn track_command(value: &TrackCommand) -> Description {
    match value {
        TrackCommand::WithAutoGroupColor(inner) => {
            let mut description = describe!("with_auto_group_color"; []; omitted="");
            description.nested("command", super::command(inner));
            description
        }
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
        TrackCommand::EditGroove(_) => describe!("edit_groove"; []; omitted="value0"),
        TrackCommand::SetTuning(_) => describe!("set_tuning"; []; omitted="value0"),
        TrackCommand::SetTrackColor { track, .. } => {
            describe!("set_track_color"; ["track" => track.value()]; omitted="color")
        }
        TrackCommand::ApplyGroupColorToTracks(group) => {
            describe!("apply_group_color_to_tracks"; ["group" => group.value()]; omitted="")
        }
        TrackCommand::ToggleTrackFocalRange {
            tracks, start, end, ..
        } => {
            describe!("toggle_track_focal_range"; ["track_count" => tracks.len(), "start_raw" => start.raw(), "end_raw" => end.raw()]; omitted="tracks,mark_type")
        }
        TrackCommand::RemoveTrackFocalRange { track, start, end } => {
            describe!("remove_track_focal_range"; ["track" => track.value(), "start_raw" => start.raw(), "end_raw" => end.raw()]; omitted="")
        }
        TrackCommand::ClearTrackMarks { track, mark_type } => {
            describe!("clear_track_marks"; ["track" => track.value(), "mark_type" => mark_type.value()]; omitted="")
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
        TrackCommand::TransferDrumPad {
            track,
            receive_note,
            copy,
        } => {
            describe!("transfer_drum_pad"; ["track" => track.value(), "receive_note" => receive_note, "copy" => copy]; omitted="")
        }
        TrackCommand::SetDrumPadPlayNote { track, play_note } => {
            describe!("set_drum_pad_play_note"; ["track" => track.value(), "play_note" => play_note]; omitted="")
        }
        TrackCommand::InsertDrumPad {
            rack,
            receive_note,
            play_note,
            state,
            ..
        } => {
            describe!("insert_drum_pad"; ["rack" => rack.value(), "receive_note" => receive_note, "play_note" => play_note, "state_type" => state.type_id().as_str()]; omitted="name,state")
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
        TrackCommand::SetReturnPreFader {
            return_track,
            pre_fader,
        } => {
            describe!("set_return_pre_fader"; ["return_track" => return_track.value(), "pre_fader" => pre_fader]; omitted="")
        }
        TrackCommand::ToggleReturnMute(return_track) => {
            describe!("toggle_return_mute"; ["return_track" => return_track.value()]; omitted="")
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
        TrackCommand::InsertDefaultTrackWithGain { destination, gain } => {
            describe!("insert_default_track_with_gain"; ["parent_group" => destination.parent_group.map(|id| id.value()), "before_track" => destination.before.map(|id| id.value()), "gain" => gain]; omitted="")
        }
        TrackCommand::AddTakeLane { target } => {
            describe!("add_take_lane"; ["target" => target.value()]; omitted="")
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
        TrackCommand::AssignTrackTag { track, .. } => {
            describe!("assign_track_tag"; ["track" => track.value()]; omitted="tag_text")
        }
        TrackCommand::SetTrackTags { track, tags } => {
            describe!("set_track_tags"; ["track" => track.value(), "tags_count" => tags.len()]; omitted="tag_text")
        }
        TrackCommand::SetGroupTrackLimit { track, limit } => {
            describe!("set_group_track_limit"; ["track" => track.value(), "limit" => limit]; omitted="")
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
        TrackCommand::SetTargetGain { target_db } => {
            describe!("set_target_gain"; ["target_db" => target_db]; omitted="")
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
        TrackCommand::IsolateSoloTracks { tracks } => {
            describe!("isolate_solo_tracks"; ["tracks_count" => tracks.ids().len(), "tracks_first_ids" => FirstIds(tracks.ids())]; omitted="")
        }
        TrackCommand::ClearAllSolos => describe!("clear_all_solos"; []; omitted=""),
        TrackCommand::ToggleSoloLock { track } => {
            describe!("toggle_solo_lock"; ["track" => track.value()]; omitted="")
        }
        TrackCommand::ToggleSoloLockTracks { tracks } => {
            describe!("toggle_solo_lock_tracks"; ["tracks_count" => tracks.ids().len(), "tracks_first_ids" => FirstIds(tracks.ids())]; omitted="")
        }
        TrackCommand::ToggleProcessingBypass { track } => {
            describe!("toggle_processing_bypass"; ["track" => track.value()]; omitted="")
        }
        TrackCommand::ToggleMainProcessingBypass => {
            describe!("toggle_main_processing_bypass"; []; omitted="")
        }
        TrackCommand::ToggleMainMono => {
            describe!("toggle_main_mono"; []; omitted="")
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
        TrackCommand::SetReferenceTrackWithAsset(_) => {
            describe!("set_reference_track_with_asset"; []; omitted="path,name")
        }
        TrackCommand::SetReferenceTrack { asset, .. } => {
            describe!("set_reference_track"; ["asset" => asset.value()]; omitted="name")
        }
        TrackCommand::ClearReferenceTrack => {
            describe!("clear_reference_track"; []; omitted="")
        }
        TrackCommand::SetReferenceGain { gain_millidb } => {
            describe!("set_reference_gain"; ["gain_millidb" => gain_millidb]; omitted="")
        }
        TrackCommand::CaptureReferenceSlot { index, .. } => {
            describe!("capture_reference_slot"; ["index" => index]; omitted="label")
        }
        TrackCommand::SetReferenceSlot { index, slot } => {
            describe!("set_reference_slot"; ["index" => index, "present" => slot.is_some()]; omitted="label")
        }
        TrackCommand::SetReferenceActiveSlot { slot } => {
            describe!("set_reference_active_slot"; ["present" => slot.is_some(), "slot" => slot.unwrap_or(u8::MAX)]; omitted="")
        }
        TrackCommand::ToggleMute(value0) => {
            describe!("toggle_mute"; ["value0" => value0.value()]; omitted="")
        }
        TrackCommand::ToggleTracksMute(value0) => {
            describe!("toggle_tracks_mute"; ["value0_count" => value0.ids().len(), "value0_first_ids" => FirstIds(value0.ids())]; omitted="")
        }
    }
}
