//! Exhaustive privacy-safe projections of device gesture requests and targets.

use super::super::{Description, Parameter, Snapshot};

pub(in super::super) fn gesture(value: &crate::device_gesture::GestureRequest) -> Description {
    match value {
        crate::device_gesture::GestureRequest::BeginPlugin { key, origin, .. } => {
            describe!("begin_plugin"; ["key_generation" => key.generation, "key_token" => key.token,
                "device" => origin.device.value(), "parameter" => origin.parameter,
                "normalized" => origin.initial.normalized(),
                "project_generation" => origin.context.project_generation,
                "editor_revision" => origin.context.editor_revision,
                "page_first" => origin.page_first, "metadata_revision" => origin.metadata_revision]; omitted="")
        }
        crate::device_gesture::GestureRequest::ChangePlugin {
            key,
            sequence,
            value,
        } => {
            describe!("change_plugin"; ["key_generation" => key.generation, "key_token" => key.token,
                "sequence" => sequence, "normalized" => value.normalized()]; omitted="")
        }
        crate::device_gesture::GestureRequest::CommitPlugin {
            key,
            sequence,
            value,
        } => {
            describe!("commit_plugin"; ["key_generation" => key.generation, "key_token" => key.token,
                "sequence" => sequence, "normalized" => value.normalized()]; omitted="")
        }
        crate::device_gesture::GestureRequest::Begin { key, target } => {
            let mut description = describe!("begin"; ["key_generation" => key.generation, "key_token" => key.token]; omitted="");
            description.nested("target", self::gesture_target(target));
            description
        }
        crate::device_gesture::GestureRequest::Change {
            key,
            sequence,
            value,
        } => {
            describe!("change"; ["key_generation" => key.generation, "key_token" => key.token, "sequence" => sequence, "value" => Parameter(value)]; omitted="")
        }
        crate::device_gesture::GestureRequest::ChangePair {
            key,
            sequence,
            value,
        } => {
            describe!("change_pair"; ["key_generation" => key.generation, "key_token" => key.token, "sequence" => sequence, "value_first" => Parameter(&value.first), "value_second" => Parameter(&value.second)]; omitted="")
        }
        crate::device_gesture::GestureRequest::Commit {
            manual_edit,
            key,
            sequence,
            value,
        } => {
            describe!("commit"; ["key_generation" => key.generation, "key_token" => key.token, "sequence" => sequence, "manual_edit" => manual_edit, "value" => Parameter(value)]; omitted="")
        }
        crate::device_gesture::GestureRequest::CommitPair {
            manual_edit,
            key,
            sequence,
            value,
        } => {
            describe!("commit_pair"; ["key_generation" => key.generation, "key_token" => key.token, "sequence" => sequence, "manual_edit" => manual_edit, "value_first" => Parameter(&value.first), "value_second" => Parameter(&value.second)]; omitted="")
        }
        crate::device_gesture::GestureRequest::BeginTrackGains { key, group } => {
            describe!("begin_track_gains"; ["key_generation" => key.generation, "key_token" => key.token, "anchor" => group.anchor().value(), "tracks_count" => group.len()]; omitted="gains")
        }
        crate::device_gesture::GestureRequest::BeginSnapshot {
            key,
            device,
            snapshot,
        } => {
            describe!("begin_snapshot"; ["key_generation" => key.generation, "key_token" => key.token, "device" => device.value(), "snapshot_count" => snapshot.entries().len(), "snapshot" => Snapshot(snapshot)]; omitted="")
        }
        crate::device_gesture::GestureRequest::ChangeSnapshot {
            touched_parameters,
            key,
            sequence,
            snapshot,
        } => {
            describe!("change_snapshot"; ["key_generation" => key.generation, "key_token" => key.token, "sequence" => sequence, "snapshot_count" => snapshot.entries().len(), "touched_count" => touched_parameters.len(), "snapshot" => Snapshot(snapshot)]; omitted="")
        }
        crate::device_gesture::GestureRequest::CommitSnapshot {
            touched_parameters,
            key,
            sequence,
            snapshot,
        } => {
            describe!("commit_snapshot"; ["key_generation" => key.generation, "key_token" => key.token, "sequence" => sequence, "snapshot_count" => snapshot.entries().len(), "touched_count" => touched_parameters.len(), "snapshot" => Snapshot(snapshot)]; omitted="")
        }
        crate::device_gesture::GestureRequest::BeginEqCreation { key, device, .. } => {
            describe!("begin_eq_creation"; ["key_generation" => key.generation, "key_token" => key.token, "device" => device.value()]; omitted="snapshot")
        }
        crate::device_gesture::GestureRequest::ChangeEqCreation { key, sequence, .. } => {
            describe!("change_eq_creation"; ["key_generation" => key.generation, "key_token" => key.token, "sequence" => sequence]; omitted="snapshot")
        }
        crate::device_gesture::GestureRequest::CommitRecordedEqCreation {
            key, sequence, ..
        } => {
            describe!("commit_recorded_eq_creation"; ["key_generation" => key.generation, "key_token" => key.token, "sequence" => sequence]; omitted="snapshot recording")
        }
        crate::device_gesture::GestureRequest::CommitEqCreation { key, sequence, .. } => {
            describe!("commit_eq_creation"; ["key_generation" => key.generation, "key_token" => key.token, "sequence" => sequence]; omitted="snapshot")
        }
        crate::device_gesture::GestureRequest::Cancel { key } => {
            describe!("cancel"; ["key_generation" => key.generation, "key_token" => key.token]; omitted="")
        }
    }
}

pub(in super::super) fn gesture_target(
    value: &crate::device_gesture::GestureTarget,
) -> Description {
    match value {
        crate::device_gesture::GestureTarget::PluginParameter { device, parameter } => {
            describe!("plugin_parameter"; ["device" => device.value(), "parameter" => parameter]; omitted="")
        }
        crate::device_gesture::GestureTarget::TrackGain { track } => {
            describe!("track_gain"; ["track" => track.value()]; omitted="")
        }
        crate::device_gesture::GestureTarget::TrackGains { track } => {
            describe!("track_gains"; ["anchor" => track.value()]; omitted="")
        }
        crate::device_gesture::GestureTarget::MainGain => describe!("main_gain"; []; omitted=""),
        crate::device_gesture::GestureTarget::TrackBalance { track } => {
            describe!("track_balance"; ["track" => track.value()]; omitted="")
        }
        crate::device_gesture::GestureTarget::ReturnGain { return_track } => {
            describe!("return_gain"; ["return_track" => return_track.value()]; omitted="")
        }
        crate::device_gesture::GestureTarget::DeviceParameter { device, parameter } => {
            describe!("device_parameter"; ["device" => device.value(), "parameter" => parameter.value()]; omitted="")
        }
        crate::device_gesture::GestureTarget::PadFilter { device, pad, slot } => {
            describe!("pad_filter"; ["device" => device.value(), "pad" => pad.get(), "slot" => slot]; omitted="")
        }
        crate::device_gesture::GestureTarget::DeviceParameterPair {
            device,
            first,
            second,
        } => {
            describe!("device_parameter_pair"; ["device" => device.value(), "first" => first.value(), "second" => second.value()]; omitted="")
        }
        crate::device_gesture::GestureTarget::DeviceParameterSnapshot { device } => {
            describe!("device_parameter_snapshot"; ["device" => device.value()]; omitted="")
        }
        crate::device_gesture::GestureTarget::EqNodeCreation { device } => {
            describe!("eq_node_creation"; ["device" => device.value()]; omitted="")
        }
        crate::device_gesture::GestureTarget::ReturnSend {
            track,
            return_track,
        } => {
            describe!("return_send"; ["track" => track.value(), "return_track" => return_track.value()]; omitted="")
        }
    }
}
