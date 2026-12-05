//! Exhaustive privacy-safe projection of `hex_project::RoutingCommand`.

use super::Description;
use hex_project::RoutingCommand;

pub(super) fn routing_command(value: &RoutingCommand) -> Description {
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
