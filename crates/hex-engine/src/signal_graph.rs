//! Typed production signal topology and control-prepared compensation ownership.
use crate::{Frame, Invalid, Project, Track, compensation::*};
mod append_latency;
mod compatibility;
mod group_reroute;
mod hosted_instrument_move;
pub(crate) mod hosted_track_effect_move;
mod latency_observation;
mod legacy;
mod port_graph;
mod prepare;
pub use port_graph::validate_project_device_port_graph;
#[cfg(feature = "instrument-test-support")]
mod printed_branch_probe;
mod runtime;
use hex_project::{GroupOutputMuteRange, ReturnId, RoutingOwner, TrackId};
pub use latency_observation::{OutputLatency, ProcessorGraphLatency};
#[cfg(feature = "instrument-test-support")]
pub use printed_branch_probe::PrintedBranchProbe;
pub(crate) use runtime::{BlockStageWindow, TrackFrameInput};
#[cfg(test)]
use std::collections::BTreeMap;
use std::{mem::size_of, sync::Arc};

pub(crate) const MAX_COEXISTING_COMPENSATION_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum NodeId {
    Audio(u64),
    TrackInput(u64),
    Generator(u64),
    Merge(u64),
    PrintedMerge(u64),
    Fader(u64),
    Device(u64),
    ReturnInput(u64),
    ReturnOutput(u64),
    Main,
}
impl NodeId {
    fn track_value(self) -> Option<u64> {
        match self {
            Self::Audio(id)
            | Self::TrackInput(id)
            | Self::Generator(id)
            | Self::Merge(id)
            | Self::PrintedMerge(id)
            | Self::Fader(id) => Some(id),
            _ => None,
        }
    }

    fn belongs_to_track(self, track: TrackId) -> bool {
        self.track_value() == Some(track.value())
    }
}
/// Changed owners excluded from retained compensation history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FreshHistory {
    Track(TrackId),
    /// An instrument installed on an empty track with one silent print track.
    /// Their local alignment changes together. Other paths keep their history.
    RoutedInstrument {
        source: TrackId,
        destination: TrackId,
    },
    /// Plain audio tracks minted together above all retained track IDs.
    /// Their positions in the mixer need not be adjacent.
    AudioBatch {
        first: TrackId,
        removing: bool,
    },
    /// An inserted or removed track with no source or devices. Its group
    /// output and Return sends may be excluded only when their rings are silent.
    ColdTrack(TrackId),
    /// An isolated source can cut its direct pre-Main PCM at handoff.
    /// A staged removal can also retire ordinary sends after the callback
    /// has faded the track and proved its outgoing rings silent.
    RemovedTrack {
        track: TrackId,
        staged: bool,
    },
    /// An existing leaf track with a stable output and unchanged Return sends.
    /// Only a confirmed fade at the cut may retire its buffered PCM.
    ChangedTrack {
        track: TrackId,
        device: u64,
        second_device: Option<u64>,
        cut_predecessor_pcm: bool,
    },
    Return(ReturnId),
    /// An existing Return whose sole stage switches between workerless Off and
    /// enabled within the running Main pass latency. Only its local send and
    /// Return output delay edges are excluded; unaffected routes keep 1:1 PCM.
    ChangedReturn {
        bus: ReturnId,
        device: u64,
        cut_predecessor_pcm: bool,
    },
}

impl FreshHistory {
    fn contains(self, node: NodeId) -> bool {
        match self {
            Self::RoutedInstrument {
                source,
                destination,
            } => node.belongs_to_track(source) || node.belongs_to_track(destination),
            Self::AudioBatch { first, .. } => {
                node.track_value().is_some_and(|id| id >= first.value())
            }
            Self::Track(id) | Self::ColdTrack(id) | Self::RemovedTrack { track: id, .. } => {
                node.belongs_to_track(id)
            }
            Self::ChangedTrack {
                track,
                device,
                second_device,
                ..
            } => {
                node.belongs_to_track(track)
                    || node == NodeId::Device(device)
                    || second_device.is_some_and(|device| node == NodeId::Device(device))
            }
            Self::Return(id) => {
                matches!(node, NodeId::ReturnInput(value) | NodeId::ReturnOutput(value) if value == id.value())
            }
            Self::ChangedReturn { bus, device, .. } => {
                matches!(node, NodeId::ReturnInput(value) | NodeId::ReturnOutput(value) if value == bus.value())
                    || node == NodeId::Device(device)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Send {
    pub target: usize,
    pub gain: f32,
    pub edge: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrackOutput {
    Main { edge: usize },
    Group { target: usize, edge: usize },
    Track { target: usize, edge: usize },
    Return { target: usize, edge: usize },
    SendsOnly,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TrackPlan {
    pub id: Option<TrackId>,
    pub devices: Vec<usize>,
    pub generator: Option<usize>,
    pub merge: usize,
    pub fader: usize,
    pub source_input: usize,
    pub audio_merge: usize,
    pub generator_merge: Option<usize>,
    /// Edges from the retained processing and printed-audio paths to their
    /// latency-aligned merge before the track fader.
    pub printed_merge: Option<(usize, usize)>,
    pub output: TrackOutput,
    pub sends: Vec<Send>,
    pub audio_feeds: Vec<Send>,
    pub(crate) group_output_mutes: Vec<GroupOutputMuteRange>,
}
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReturnPlan {
    pub id: ReturnId,
    pub devices: Vec<usize>,
    pub output: usize,
    pub main: usize,
    pub feeds: Vec<Send>,
    pub audio_feeds: Vec<Send>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Owner {
    Track(usize),
    Return(usize),
}

/// Contiguous slice `[start..end)` of `SignalGraph::owner_order` whose owners have
/// no inter-owner dependencies between each other and may execute in parallel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnerWave {
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KeyTap {
    source_track: usize,
    key_edge: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct KeyStage {
    main_edge: usize,
    sidechain: bool,
    taps: Vec<KeyTap>,
    bindings: Vec<(hex_lattice::ModulationSourceId, usize)>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct SignalGraph {
    pub plan: LatencyPlan,
    pub tracks: Vec<TrackPlan>,
    pub returns: Vec<ReturnPlan>,
    pub owner_order: Vec<Owner>,
    pub owner_waves: Vec<OwnerWave>,
    track_indices: Vec<(TrackId, usize)>,
    has_group_outputs: bool,
    has_custom_outputs: bool,
    pub main: usize,
    pub main_devices: Vec<usize>,
    pre_main_edges: Vec<usize>,
    key_stages: Vec<Option<KeyStage>>,
    typed: Vec<NodeId>,
}

/// Outcome of attempting to update send/return-feed gains on an existing `SignalGraph`
/// without rebuilding `LatencyPlan`.
pub(crate) enum UpdatedSignalGraph {
    /// All send and feed gains are identical; reuse the existing `Arc<SignalGraph>`.
    Unchanged,
    /// Topology is identical; cloned graph carries the updated send/feed gains and reused `LatencyPlan`.
    Updated(Arc<SignalGraph>),
    /// Send or feed edge topology changed; caller must run full `SignalGraph::prepare`.
    TopologyChanged,
}
fn error(error: CompensationError) -> Invalid {
    Invalid(match error {
        CompensationError::UnknownLatency => "enabled processor latency is unknown",
        CompensationError::LatencyLimit => {
            "cumulative latency exceeds the compensation frame limit"
        }
        CompensationError::StorageLimit => "signal compensation storage exceeds its bounded budget",
        CompensationError::GraphLimit => {
            "signal compensation graph exceeds its bounded node or edge limit"
        }
        CompensationError::Allocation => "could not reserve signal compensation storage",
        _ => "signal compensation plan is invalid or exceeds its bounded budget",
    })
}
#[derive(Default)]
struct Builder {
    nodes: Vec<(NodeId, Option<u32>)>,
    edges: Vec<(usize, usize)>,
}
impl Builder {
    fn try_with_capacity(nodes: usize, edges: usize) -> Result<Self, Invalid> {
        let mut node_vec = Vec::new();
        node_vec
            .try_reserve_exact(nodes)
            .map_err(|_| Invalid("could not reserve signal graph nodes"))?;
        let mut edge_vec = Vec::new();
        edge_vec
            .try_reserve_exact(edges)
            .map_err(|_| Invalid("could not reserve signal graph edges"))?;
        Ok(Self {
            nodes: node_vec,
            edges: edge_vec,
        })
    }
    fn node(&mut self, id: NodeId, latency: Option<u32>) -> usize {
        let index = self.nodes.len();
        self.nodes.push((id, latency));
        index
    }
    fn edge(&mut self, from: usize, to: usize) -> usize {
        let index = self.edges.len();
        self.edges.push((from, to));
        index
    }
}

pub(crate) use runtime::{OriginClock, SignalRuntime};

#[cfg(test)]
pub(crate) mod tests;
