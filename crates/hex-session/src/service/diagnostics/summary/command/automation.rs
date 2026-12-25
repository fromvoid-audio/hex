//! Exhaustive privacy-safe projection of `hex_project::AutomationCommand`.

use super::{Description, command};
use hex_project::AutomationCommand;

pub(super) fn automation_command(value: &AutomationCommand) -> Description {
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
        AutomationCommand::ReplaceGroupDeviceAutomation {
            track,
            device,
            target,
            points,
        } => {
            describe!("replace_group_device_automation"; ["track" => track.value(), "device" => device.value(), "target" => target, "points_count" => points.len()]; omitted="")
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
        AutomationCommand::SetAutomationMode { owner, mode } => {
            describe!("set_automation_mode"; ["owner" => format!("{owner:?}"), "mode" => mode.label()]; omitted="")
        }
        AutomationCommand::SetAutomationModes { changes } => {
            describe!("set_automation_modes"; ["changes_count" => changes.len()]; omitted="")
        }
    }
}
