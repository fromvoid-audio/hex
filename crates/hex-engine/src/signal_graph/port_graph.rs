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

// Distinct high-bit namespaces keep synthetic bus/source/tap/sum node IDs disjoint
// from canonical `DeviceId` values (which start at 1).
const MAIN_INPUT_NODE_ID: u64 = 1 << 57;
const SUM_NODE_MASK: u64 = 1 << 58;
const RETURN_OUTPUT_NODE_MASK: u64 = 1 << 59;
const RETURN_INPUT_NODE_MASK: u64 = 1 << 60;
const TRACK_INPUT_NODE_MASK: u64 = 1 << 61;
const TRACK_MIDI_NODE_MASK: u64 = 1 << 62;
const TRACK_FADER_NODE_MASK: u64 = 1 << 63;

fn sum_audio_sources(
    sources: &[u64],
    next_sum_id: &mut u64,
    nodes: &mut Vec<DevicePortNode<'static>>,
    connections: &mut Vec<DevicePortConnection>,
) -> Option<u64> {
    let mut iter = sources.iter().copied();
    let mut acc = iter.next()?;
    for next in iter {
        *next_sum_id = next_sum_id.saturating_add(1);
        let sum_id = SUM_NODE_MASK | *next_sum_id;
        // `SIDECHAIN_STEREO_EFFECT_PORTS` declares two stereo audio inputs
        // (`PORT_MAIN_AUDIO_IN` + `PORT_SIDECHAIN_AUDIO_IN`) and one stereo output,
        // so `validate_port_graph` models zero-latency bus summing without tripping
        // `DuplicateTargetInput` or `InvalidNodePorts`.
        nodes.push(DevicePortNode {
            node_id: sum_id,
            ports: SIDECHAIN_STEREO_EFFECT_PORTS,
            latency_frames: 0,
        });
        connections.push(DevicePortConnection {
            source_node: acc,
            source_port: PORT_MAIN_AUDIO_OUT,
            target_node: sum_id,
            target_port: PORT_MAIN_AUDIO_IN,
        });
        connections.push(DevicePortConnection {
            source_node: next,
            source_port: PORT_MAIN_AUDIO_OUT,
            target_node: sum_id,
            target_port: PORT_SIDECHAIN_AUDIO_IN,
        });
        acc = sum_id;
    }
    Some(acc)
}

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
    let mut next_sum_id: u64 = 0;
    let mut track_input_nodes: BTreeMap<hex_project::TrackId, u64> = BTreeMap::new();
    let mut track_fader_nodes: BTreeMap<hex_project::TrackId, u64> = BTreeMap::new();
    let mut return_input_nodes: BTreeMap<hex_project::ReturnId, u64> = BTreeMap::new();
    let mut return_output_nodes: BTreeMap<hex_project::ReturnId, u64> = BTreeMap::new();

    for track in canonical.tracks() {
        let track_raw = track.id().value();
        let track_input_id = TRACK_INPUT_NODE_MASK | track_raw;
        let midi_source_id = TRACK_MIDI_NODE_MASK | track_raw;
        let fader_id = TRACK_FADER_NODE_MASK | track_raw;
        track_input_nodes.insert(track.id(), track_input_id);
        track_fader_nodes.insert(track.id(), fader_id);

        nodes.push(DevicePortNode {
            node_id: track_input_id,
            ports: TRACK_AUDIO_TAP_PORTS,
            latency_frames: 0,
        });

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

        let devices = track.devices();
        let instrument_pos = track.instrument_position().unwrap_or(0).min(devices.len());
        let mut last_audio_node = track_input_id;

        for device in &devices[..instrument_pos] {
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
            connections.push(DevicePortConnection {
                source_node: last_audio_node,
                source_port: PORT_MAIN_AUDIO_OUT,
                target_node: id,
                target_port: PORT_MAIN_AUDIO_IN,
            });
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
            last_audio_node = id;
        }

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
            if let Some(merged) = sum_audio_sources(
                &[last_audio_node, id],
                &mut next_sum_id,
                &mut nodes,
                &mut connections,
            ) {
                last_audio_node = merged;
            }
        }

        for device in &devices[instrument_pos..] {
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
            connections.push(DevicePortConnection {
                source_node: last_audio_node,
                source_port: PORT_MAIN_AUDIO_OUT,
                target_node: id,
                target_port: PORT_MAIN_AUDIO_IN,
            });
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
            last_audio_node = id;
        }

        nodes.push(DevicePortNode {
            node_id: fader_id,
            ports: TRACK_AUDIO_TAP_PORTS,
            latency_frames: 0,
        });
        connections.push(DevicePortConnection {
            source_node: last_audio_node,
            source_port: PORT_MAIN_AUDIO_OUT,
            target_node: fader_id,
            target_port: PORT_MAIN_AUDIO_IN,
        });
    }

    for bus in canonical.return_tracks() {
        let bus_raw = bus.id().value();
        let ret_in = RETURN_INPUT_NODE_MASK | bus_raw;
        let ret_out = RETURN_OUTPUT_NODE_MASK | bus_raw;
        return_input_nodes.insert(bus.id(), ret_in);
        return_output_nodes.insert(bus.id(), ret_out);
        nodes.push(DevicePortNode {
            node_id: ret_in,
            ports: TRACK_AUDIO_TAP_PORTS,
            latency_frames: 0,
        });
        let mut last_audio_node = ret_in;
        for device in bus.devices() {
            let id = device.id().value();
            let ports = resolve_effect_ports(device.state().type_id())?;
            let latency_frames = prepared_latency.get(&id).copied().unwrap_or(0);
            nodes.push(DevicePortNode {
                node_id: id,
                ports,
                latency_frames,
            });
            connections.push(DevicePortConnection {
                source_node: last_audio_node,
                source_port: PORT_MAIN_AUDIO_OUT,
                target_node: id,
                target_port: PORT_MAIN_AUDIO_IN,
            });
            last_audio_node = id;
        }
        nodes.push(DevicePortNode {
            node_id: ret_out,
            ports: TRACK_AUDIO_TAP_PORTS,
            latency_frames: 0,
        });
        connections.push(DevicePortConnection {
            source_node: last_audio_node,
            source_port: PORT_MAIN_AUDIO_OUT,
            target_node: ret_out,
            target_port: PORT_MAIN_AUDIO_IN,
        });
    }

    nodes.push(DevicePortNode {
        node_id: MAIN_INPUT_NODE_ID,
        ports: TRACK_AUDIO_TAP_PORTS,
        latency_frames: 0,
    });
    let mut last_main_node = MAIN_INPUT_NODE_ID;
    for device in canonical.main_devices() {
        let id = device.id().value();
        let ports = resolve_effect_ports(device.state().type_id())?;
        let latency_frames = prepared_latency.get(&id).copied().unwrap_or(0);
        nodes.push(DevicePortNode {
            node_id: id,
            ports,
            latency_frames,
        });
        connections.push(DevicePortConnection {
            source_node: last_main_node,
            source_port: PORT_MAIN_AUDIO_OUT,
            target_node: id,
            target_port: PORT_MAIN_AUDIO_IN,
        });
        last_main_node = id;
    }

    let mut track_bus_sources: BTreeMap<hex_project::TrackId, Vec<u64>> = BTreeMap::new();
    let mut return_bus_sources: BTreeMap<hex_project::ReturnId, Vec<u64>> = BTreeMap::new();
    let mut main_bus_sources: Vec<u64> = Vec::new();

    for track in canonical.tracks() {
        let Some(&fader_id) = track_fader_nodes.get(&track.id()) else {
            continue;
        };
        match track.output_destination() {
            hex_project::TrackOutputDestination::Default => {
                if let Some(group_id) = track.parent_group() {
                    track_bus_sources
                        .entry(group_id)
                        .or_default()
                        .push(fader_id);
                } else {
                    main_bus_sources.push(fader_id);
                }
            }
            hex_project::TrackOutputDestination::Main => main_bus_sources.push(fader_id),
            hex_project::TrackOutputDestination::Track(target_id) => {
                track_bus_sources
                    .entry(target_id)
                    .or_default()
                    .push(fader_id);
            }
            hex_project::TrackOutputDestination::Return(return_id) => {
                return_bus_sources
                    .entry(return_id)
                    .or_default()
                    .push(fader_id);
            }
            hex_project::TrackOutputDestination::SendsOnly => {}
        }
        for send in track.sends() {
            if send.gain() > 0.0 {
                return_bus_sources
                    .entry(send.return_track())
                    .or_default()
                    .push(fader_id);
            }
        }
    }

    for bus in canonical.return_tracks() {
        if let Some(&ret_out) = return_output_nodes.get(&bus.id()) {
            main_bus_sources.push(ret_out);
        }
    }

    for feed in canonical.return_feeds() {
        if feed.gain() > 0.0
            && let Some(&src_out) = return_output_nodes.get(&feed.source())
        {
            return_bus_sources
                .entry(feed.destination())
                .or_default()
                .push(src_out);
        }
    }

    for feed in canonical.audio_feeds() {
        let src_node = match feed.source() {
            hex_project::RoutingOwner::Track(id) => track_fader_nodes.get(&id).copied(),
            hex_project::RoutingOwner::Return(id) => return_output_nodes.get(&id).copied(),
            hex_project::RoutingOwner::Main => Some(last_main_node),
        };
        if let Some(src_node) = src_node {
            track_bus_sources
                .entry(feed.destination())
                .or_default()
                .push(src_node);
        }
    }

    for (target_id, sources) in track_bus_sources {
        let Some(&target_in) = track_input_nodes.get(&target_id) else {
            return Err(Invalid("audio routing target track is missing"));
        };
        if let Some(summed) =
            sum_audio_sources(&sources, &mut next_sum_id, &mut nodes, &mut connections)
        {
            connections.push(DevicePortConnection {
                source_node: summed,
                source_port: PORT_MAIN_AUDIO_OUT,
                target_node: target_in,
                target_port: PORT_MAIN_AUDIO_IN,
            });
        }
    }

    for (return_id, sources) in return_bus_sources {
        let Some(&target_in) = return_input_nodes.get(&return_id) else {
            return Err(Invalid("audio routing target return is missing"));
        };
        if let Some(summed) =
            sum_audio_sources(&sources, &mut next_sum_id, &mut nodes, &mut connections)
        {
            connections.push(DevicePortConnection {
                source_node: summed,
                source_port: PORT_MAIN_AUDIO_OUT,
                target_node: target_in,
                target_port: PORT_MAIN_AUDIO_IN,
            });
        }
    }

    if let Some(summed) = sum_audio_sources(
        &main_bus_sources,
        &mut next_sum_id,
        &mut nodes,
        &mut connections,
    ) {
        connections.push(DevicePortConnection {
            source_node: summed,
            source_port: PORT_MAIN_AUDIO_OUT,
            target_node: MAIN_INPUT_NODE_ID,
            target_port: PORT_MAIN_AUDIO_IN,
        });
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

    #[test]
    fn port_graph_wires_return_and_main_sidechain_pdc_and_respects_instrument_position() {
        let mut doc =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(src_track) = doc
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "src".into(),
            }))
            .unwrap()
        else {
            panic!("src track");
        };
        let Created::Track(key_track) = doc
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "key".into(),
            }))
            .unwrap()
        else {
            panic!("key track");
        };

        // Put a 10 ms lookahead Compressor (480 frames) on src_track, feeding Main.
        let mut comp_state =
            crate::default_native_device_state(DeviceTypeId::from_static("hex.compressor"))
                .unwrap();
        comp_state = crate::patch_native_device_parameter(
            &comp_state,
            hex_devices::compressor::parameter::LOOKAHEAD,
            ParameterValue::Choice(2), // 10 ms = 480 frames
        )
        .unwrap();
        let _ = doc
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: src_track,
                before: None,
                state: comp_state,
            }))
            .unwrap();

        // Put a Gate on Main sidechained from zero-latency key_track.
        let gate_state =
            crate::default_native_device_state(DeviceTypeId::from_static("hex.gate")).unwrap();
        let Created::Device(main_gate_id) = doc
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: gate_state,
                },
            ))
            .unwrap()
        else {
            panic!("main gate");
        };
        doc.execute(Command::from(hex_project::RoutingCommand::SetSidechain {
            device: main_gate_id,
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

        // Main receives src_track (480 frames latency) summed with key_track (0 frames),
        // so Main Gate's external sidechain from key_track must receive 480-frame PDC.
        assert!(
            validated.connection_compensation_frames.contains(&480),
            "expected 480-frame PDC on Main Gate sidechain via Track->Main edge, got {:?}",
            validated.connection_compensation_frames
        );
    }

    #[test]
    fn port_graph_pre_instrument_effect_does_not_inherit_instrument_latency() {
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

        // Insert an instrument, then insert a Gate BEFORE it so instrument_position == Some(1).
        let inst_state = hex_project::default_instrument_state().unwrap();
        let Created::Device(inst_device_id) = doc
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track: target_track,
                    state: inst_state,
                },
            ))
            .unwrap()
        else {
            panic!("instrument");
        };
        let gate_state =
            crate::default_native_device_state(DeviceTypeId::from_static("hex.gate")).unwrap();
        let Created::Device(gate_id) = doc
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: target_track,
                before: Some(inst_device_id),
                state: gate_state,
            }))
            .unwrap()
        else {
            panic!("gate");
        };
        assert_eq!(
            doc.project()
                .track(target_track)
                .unwrap()
                .instrument_position(),
            Some(1)
        );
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
        let mut prepared = (**revision.arrangement()).clone();
        // Inject artificial 320-frame latency on the instrument (e.g. a latent VST3 synth).
        let target_idx = prepared
            .tracks
            .iter()
            .position(|t| t.canonical_track_id() == Some(target_track))
            .unwrap();
        prepared.tracks[target_idx].instrument_latency = Some(320);

        let validated = validate_project_device_port_graph(doc.project(), &prepared).unwrap();
        // The pre-instrument Gate runs in parallel with the instrument (before merge), so
        // its external sidechain must NOT receive 320f compensation from the instrument.
        // Instead, the track merge node aligns the 0f pre-instrument branch with the 320f instrument.
        let gate_pos = validated
            .topological_order
            .iter()
            .position(|&id| id == gate_id.value())
            .unwrap();
        let inst_id = doc
            .project()
            .track(target_track)
            .unwrap()
            .instrument()
            .unwrap()
            .id()
            .value();
        let inst_pos = validated
            .topological_order
            .iter()
            .position(|&id| id == inst_id)
            .unwrap();
        // Neither depends on the other; ensure the graph validated cleanly and gate is not
        // forced after inst with 320f sidechain compensation.
        assert_ne!(gate_pos, inst_pos);
        // Sidechain connection is the final edge added; its compensation must be 0.
        assert_eq!(
            *validated.connection_compensation_frames.last().unwrap(),
            0,
            "pre-instrument Gate sidechain must not inherit instrument latency: {:?}",
            validated.connection_compensation_frames
        );
    }
}
