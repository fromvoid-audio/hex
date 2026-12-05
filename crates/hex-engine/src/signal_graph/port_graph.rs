//! Typed device-port graph validation bridging canonical projects and prepared
//! device latencies into `hex_lattice::ports::validate_port_graph` (`#2680`).
//!
//! Runs exclusively on control during compilation/inspection. Callback paths
//! never allocate or invoke port-graph validation.
use crate::{Invalid, NativeDeviceClass, Project};
use hex_lattice::{
    ports::DevicePortConnection, ports::DevicePortNode, ports::ValidatedPortGraph,
    ports::validate_port_graph,
};
use hex_lattice_contract::{
    CLAP_DEVICE_TYPE_ID, DevicePortCapabilities, DevicePortDescriptor, DevicePortDirection,
    DevicePortKind, PORT_MAIN_AUDIO_IN, PORT_MAIN_AUDIO_OUT, PORT_MIDI_IN, PORT_MIDI_OUT,
    PORT_SIDECHAIN_AUDIO_IN, SIDECHAIN_STEREO_EFFECT_PORTS, STEREO_AUDIO_EFFECT_PORTS,
    STEREO_INSTRUMENT_PORTS, VST3_DEVICE_TYPE_ID,
};
use std::collections::BTreeMap;

/// Synthetic stereo output-only port for a track's authored audio source/fader tap.
const TRACK_AUDIO_TAP_PORTS: &[DevicePortDescriptor] = &[
    DevicePortDescriptor {
        id: PORT_MAIN_AUDIO_IN,
        name: "track in",
        direction: DevicePortDirection::Input,
        kind: DevicePortKind::MainAudio,
        channels: 2,
        optional: true,
    },
    DevicePortDescriptor {
        id: PORT_MAIN_AUDIO_OUT,
        name: "track out",
        direction: DevicePortDirection::Output,
        kind: DevicePortKind::MainAudio,
        channels: 2,
        optional: false,
    },
];

/// Synthetic MIDI-emitting port for a track's authored MIDI clip stream.
const TRACK_MIDI_SOURCE_PORTS: &[DevicePortDescriptor] = &[DevicePortDescriptor {
    id: PORT_MIDI_OUT,
    name: "midi out",
    direction: DevicePortDirection::Output,
    kind: DevicePortKind::Midi,
    channels: 0,
    optional: false,
}];

// Distinct high-bit namespaces keep synthetic track source/tap node IDs disjoint
// from canonical `DeviceId` values (which start at 1).
const TRACK_MIDI_NODE_MASK: u64 = 1 << 62;
const TRACK_FADER_NODE_MASK: u64 = 1 << 63;

fn resolve_effect_ports(
    type_id: hex_lattice_contract::DeviceTypeId,
) -> Result<&'static [DevicePortDescriptor], Invalid> {
    if type_id == VST3_DEVICE_TYPE_ID {
        return Ok(SIDECHAIN_STEREO_EFFECT_PORTS);
    }
    if type_id == CLAP_DEVICE_TYPE_ID {
        return Ok(STEREO_AUDIO_EFFECT_PORTS);
    }
    crate::native_device_ports_for_class(NativeDeviceClass::Effect, type_id)
}

fn resolve_instrument_ports(
    type_id: hex_lattice_contract::DeviceTypeId,
) -> Result<&'static [DevicePortDescriptor], Invalid> {
    if type_id == VST3_DEVICE_TYPE_ID {
        return Ok(STEREO_INSTRUMENT_PORTS);
    }
    crate::native_device_ports_for_class(NativeDeviceClass::Instrument, type_id)
}

fn resolve_midi_processor_ports(
    type_id: hex_lattice_contract::DeviceTypeId,
) -> Result<&'static [DevicePortDescriptor], Invalid> {
    crate::native_device_ports_for_class(NativeDeviceClass::MidiProcessor, type_id)
}

/// Validate the project's typed device-port graph across track MIDI chains,
/// instruments, serial audio effect chains (including MIDI-controlled effects
/// such as Shifter), Return/Main chains, and external sidechain routes, using
/// each prepared device's actual algorithmic latency.
pub fn validate_project_device_port_graph(
    canonical: &hex_project::Project,
    prepared: &Project,
) -> Result<ValidatedPortGraph, Invalid> {
    let mut prepared_latency: BTreeMap<u64, u32> = BTreeMap::new();
    for track in &prepared.tracks {
        if let Some(id) = track.instrument_id {
            prepared_latency.insert(id.value(), track.instrument_latency.unwrap_or(0));
        }
        for device in track.device_chain.iter() {
            prepared_latency.insert(
                device.device_id,
                device.algorithmic_latency_frames().unwrap_or(0),
            );
        }
    }
    for bus in &prepared.return_buses {
        for device in bus.device_chain.iter() {
            prepared_latency.insert(
                device.device_id,
                device.algorithmic_latency_frames().unwrap_or(0),
            );
        }
    }
    for device in prepared.main_device_chain.iter() {
        prepared_latency.insert(
            device.device_id,
            device.algorithmic_latency_frames().unwrap_or(0),
        );
    }

    let mut nodes: Vec<DevicePortNode<'static>> = Vec::new();
    let mut connections: Vec<DevicePortConnection> = Vec::new();
    let mut track_fader_nodes: BTreeMap<hex_project::TrackId, u64> = BTreeMap::new();

    for track in canonical.tracks() {
        let track_raw = track.id().value();
        let midi_source_id = TRACK_MIDI_NODE_MASK | track_raw;
        let fader_id = TRACK_FADER_NODE_MASK | track_raw;
        track_fader_nodes.insert(track.id(), fader_id);

        let mut last_midi_node = None;
        if track.midi_processor().is_some()
            || track.instrument().is_some()
            || track.devices().iter().any(|dev| {
                resolve_effect_ports(dev.state().type_id())
                    .ok()
                    .and_then(|ports| DevicePortCapabilities::from_ports(ports).ok())
                    .is_some_and(DevicePortCapabilities::is_midi_controlled_audio_effect)
            })
        {
            nodes.push(DevicePortNode {
                node_id: midi_source_id,
                ports: TRACK_MIDI_SOURCE_PORTS,
                latency_frames: 0,
            });
            last_midi_node = Some(midi_source_id);
        }

        if let Some(midi_proc) = track.midi_processor() {
            let id = midi_proc.id().value();
            let ports = resolve_midi_processor_ports(midi_proc.state().type_id())?;
            nodes.push(DevicePortNode {
                node_id: id,
                ports,
                latency_frames: 0,
            });
            if let Some(prev) = last_midi_node {
                connections.push(DevicePortConnection {
                    source_node: prev,
                    source_port: PORT_MIDI_OUT,
                    target_node: id,
                    target_port: PORT_MIDI_IN,
                });
            }
            last_midi_node = Some(id);
        }

        let mut last_audio_node = None;
        if let Some(inst) = track.instrument() {
            let id = inst.id().value();
            let ports = resolve_instrument_ports(inst.state().type_id())?;
            let latency_frames = prepared_latency.get(&id).copied().unwrap_or(0);
            nodes.push(DevicePortNode {
                node_id: id,
                ports,
                latency_frames,
            });
            if let Some(midi_src) = last_midi_node {
                connections.push(DevicePortConnection {
                    source_node: midi_src,
                    source_port: PORT_MIDI_OUT,
                    target_node: id,
                    target_port: PORT_MIDI_IN,
                });
            }
            last_audio_node = Some(id);
        }

        for device in track.devices() {
            let id = device.id().value();
            let ports = resolve_effect_ports(device.state().type_id())?;
            let caps = DevicePortCapabilities::from_ports(ports)
                .map_err(|_| Invalid("native device port descriptors are invalid"))?;
            let latency_frames = prepared_latency.get(&id).copied().unwrap_or(0);
            nodes.push(DevicePortNode {
                node_id: id,
                ports,
                latency_frames,
            });
            if let Some(prev) = last_audio_node {
                connections.push(DevicePortConnection {
                    source_node: prev,
                    source_port: PORT_MAIN_AUDIO_OUT,
                    target_node: id,
                    target_port: PORT_MAIN_AUDIO_IN,
                });
            }
            if caps.is_midi_controlled_audio_effect()
                && let Some(midi_src) = last_midi_node
            {
                connections.push(DevicePortConnection {
                    source_node: midi_src,
                    source_port: PORT_MIDI_OUT,
                    target_node: id,
                    target_port: PORT_MIDI_IN,
                });
            }
            last_audio_node = Some(id);
        }

        nodes.push(DevicePortNode {
            node_id: fader_id,
            ports: TRACK_AUDIO_TAP_PORTS,
            latency_frames: 0,
        });
        if let Some(prev) = last_audio_node {
            connections.push(DevicePortConnection {
                source_node: prev,
                source_port: PORT_MAIN_AUDIO_OUT,
                target_node: fader_id,
                target_port: PORT_MAIN_AUDIO_IN,
            });
        }
    }

    for bus in canonical.return_tracks() {
        let mut last_audio_node = None;
        for device in bus.devices() {
            let id = device.id().value();
            let ports = resolve_effect_ports(device.state().type_id())?;
            let latency_frames = prepared_latency.get(&id).copied().unwrap_or(0);
            nodes.push(DevicePortNode {
                node_id: id,
                ports,
                latency_frames,
            });
            if let Some(prev) = last_audio_node {
                connections.push(DevicePortConnection {
                    source_node: prev,
                    source_port: PORT_MAIN_AUDIO_OUT,
                    target_node: id,
                    target_port: PORT_MAIN_AUDIO_IN,
                });
            }
            last_audio_node = Some(id);
        }
    }

    let mut last_main_node = None;
    for device in canonical.main_devices() {
        let id = device.id().value();
        let ports = resolve_effect_ports(device.state().type_id())?;
        let latency_frames = prepared_latency.get(&id).copied().unwrap_or(0);
        nodes.push(DevicePortNode {
            node_id: id,
            ports,
            latency_frames,
        });
        if let Some(prev) = last_main_node {
            connections.push(DevicePortConnection {
                source_node: prev,
                source_port: PORT_MAIN_AUDIO_OUT,
                target_node: id,
                target_port: PORT_MAIN_AUDIO_IN,
            });
        }
        last_main_node = Some(id);
    }

    for route in canonical.sidechains() {
        let &source_node = track_fader_nodes
            .get(&route.source)
            .ok_or(Invalid("sidechain source track is missing"))?;
        connections.push(DevicePortConnection {
            source_node,
            source_port: PORT_MAIN_AUDIO_OUT,
            target_node: route.device.value(),
            target_port: PORT_SIDECHAIN_AUDIO_IN,
        });
    }

    validate_port_graph(&nodes, &connections).map_err(|err| match err {
        hex_lattice::ports::DevicePortRouteError::SelfCycle
        | hex_lattice::ports::DevicePortRouteError::GraphCycle => {
            Invalid("device port routing graph contains a cycle")
        }
        hex_lattice::ports::DevicePortRouteError::UnknownPort
        | hex_lattice::ports::DevicePortRouteError::IncompatibleKind
        | hex_lattice::ports::DevicePortRouteError::IncompatibleDirection
        | hex_lattice::ports::DevicePortRouteError::ChannelLayoutMismatch => {
            Invalid("device port routing connection is incompatible with declared ports")
        }
        hex_lattice::ports::DevicePortRouteError::DuplicateTargetInput => {
            Invalid("device input port already has an assigned source")
        }
        hex_lattice::ports::DevicePortRouteError::DuplicateNode
        | hex_lattice::ports::DevicePortRouteError::InvalidNodePorts
        | hex_lattice::ports::DevicePortRouteError::UnknownNode => {
            Invalid("device port routing graph is malformed")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice_contract::{DeviceTypeId, ParameterValue};
    use hex_project::{Command, Created};

    #[test]
    fn catalog_and_views_expose_typed_ports_across_all_native_classes() {
        let effects = crate::native_device_catalog_for_class(NativeDeviceClass::Effect).unwrap();
        let compressor = effects.iter().find(|e| e.name == "compressor").unwrap();
        assert!(compressor.port_capabilities.has_sidechain_input());
        assert_eq!(compressor.port_capabilities.main_audio_input_channels, 2);
        assert_eq!(compressor.port_capabilities.main_audio_output_channels, 2);

        let gate = effects.iter().find(|e| e.name == "gate").unwrap();
        assert!(gate.port_capabilities.has_sidechain_input());

        let shifter = effects.iter().find(|e| e.name == "shifter").unwrap();
        assert!(shifter.port_capabilities.is_midi_controlled_audio_effect());
        assert!(!shifter.port_capabilities.has_sidechain_input());

        let utility = effects.iter().find(|e| e.name == "mix").unwrap();
        assert!(!utility.port_capabilities.has_sidechain_input());
        assert!(!utility.port_capabilities.is_midi_controlled_audio_effect());

        let instruments =
            crate::native_device_catalog_for_class(NativeDeviceClass::Instrument).unwrap();
        assert!(instruments.iter().all(|e| {
            e.port_capabilities.accepts_midi && e.port_capabilities.main_audio_output_channels == 2
        }));

        let midi =
            crate::native_device_catalog_for_class(NativeDeviceClass::MidiProcessor).unwrap();
        assert!(
            midi.iter()
                .all(|e| e.port_capabilities.accepts_midi && e.port_capabilities.emits_midi)
        );

        let gate_state = crate::default_native_device_state(gate.type_id).unwrap();
        let gate_view = crate::native_device_view(&gate_state).unwrap();
        assert!(gate_view.port_capabilities.has_sidechain_input());
        assert_eq!(gate_view.ports, gate.ports);
    }

    #[test]
    fn validates_compiled_gate_sidechain_pdc_and_shifter_midi_controlled_ports() {
        let mut doc =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(key_track) = doc
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "key".into(),
            }))
            .unwrap()
        else {
            panic!("key track");
        };
        let Created::Track(target_track) = doc
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "target".into(),
            }))
            .unwrap()
        else {
            panic!("target track");
        };

        // Put a 10 ms lookahead Compressor (480 frames latency at 48 kHz) upstream of a Gate
        // on target_track, plus a MIDI-controlled Shifter after the Gate.
        let mut comp_state =
            crate::default_native_device_state(DeviceTypeId::from_static("hex.compressor"))
                .unwrap();
        comp_state = crate::patch_native_device_parameter(
            &comp_state,
            hex_devices::compressor::parameter::LOOKAHEAD,
            ParameterValue::Choice(2), // 10 ms = 480 frames at 48 kHz
        )
        .unwrap();
        let _ = doc
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: target_track,
                before: None,
                state: comp_state,
            }))
            .unwrap();

        let gate_state =
            crate::default_native_device_state(DeviceTypeId::from_static("hex.gate")).unwrap();
        let Created::Device(gate_id) = doc
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: target_track,
                before: None,
                state: gate_state,
            }))
            .unwrap()
        else {
            panic!("gate device");
        };

        let shifter_state =
            crate::default_native_device_state(DeviceTypeId::from_static("hex.shifter")).unwrap();
        let _ = doc
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: target_track,
                before: None,
                state: shifter_state,
            }))
            .unwrap();

        // Route key_track -> Gate external sidechain.
        doc.execute(Command::from(hex_project::RoutingCommand::SetSidechain {
            device: gate_id,
            source: Some(key_track),
        }))
        .unwrap();

        let revision = crate::PreparedRevision::prepare(
            doc.project(),
            &BTreeMap::new(),
            std::sync::Arc::new(crate::SineTable::new()),
            None,
        )
        .unwrap();
        let validated =
            validate_project_device_port_graph(doc.project(), revision.arrangement()).unwrap();

        // Target Gate receives main audio delayed by 480 frames from upstream Compressor
        // and external sidechain from key_track at 0 frames -> sidechain edge needs 480f PDC!
        assert!(
            validated.connection_compensation_frames.contains(&480),
            "expected 480-frame PDC compensation on Gate external sidechain, got {:?}",
            validated.connection_compensation_frames
        );
    }
}
