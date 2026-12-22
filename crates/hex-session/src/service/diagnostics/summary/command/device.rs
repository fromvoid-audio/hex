//! Exhaustive privacy-safe projection of `hex_project::DeviceCommand`.

use super::{Description, command};
use hex_project::DeviceCommand;

pub(super) fn device_command(value: &DeviceCommand) -> Description {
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
        DeviceCommand::GroupDevices { selected, .. } => {
            describe!("group_devices"; ["device_count" => selected.ids().len()]; omitted="")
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
        DeviceCommand::SetDevicesBypass { devices, bypassed } => {
            describe!("set_devices_bypass"; ["count" => devices.len(), "bypassed" => bypassed]; omitted="devices")
        }
        DeviceCommand::ToggleDeviceBypass { device } => {
            describe!("toggle_device_bypass"; ["device" => device.value()]; omitted="")
        }
        DeviceCommand::RecallTrackSound { track, .. } => {
            describe!("recall_track_sound"; ["track" => track.value()]; omitted="slot,only")
        }
        DeviceCommand::CaptureTrackSound { track, .. } => {
            describe!("capture_track_sound"; ["track" => track.value()]; omitted="slot,overwrite")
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
        DeviceCommand::InsertDeviceInSection { before, state, .. } => {
            describe!("insert_device_in_section"; ["before" => before.map(|id| id.value()), "state_type" => state.type_id().as_str(), "state_state_version" => state.state_version(), "state_payload_bytes" => state.payload().len()]; omitted="owner,section")
        }
        DeviceCommand::ReorderDevicesInSection {
            selected, before, ..
        } => {
            describe!("reorder_devices_in_section"; ["devices" => selected.ids().len(), "before" => before.map(|id| id.value())]; omitted="owner,section,device ids")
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
        DeviceCommand::PasteDevicesInSection { .. } => {
            describe!("paste_devices_in_section"; []; omitted="clipboard,owner,section,before")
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
            let destination = match destination {
                hex_project::InstrumentLoadDestination::Track { .. } => "track",
                hex_project::InstrumentLoadDestination::NewTrack { .. } => "new_track",
                hex_project::InstrumentLoadDestination::PatternTrack { .. } => "pattern_track",
            };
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
