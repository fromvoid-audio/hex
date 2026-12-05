//! Track I/O, audio/MIDI feed, sidechain, device-output, and return-feed routing commands.
use crate::{DeviceId, ReturnId, TrackId};

#[derive(Debug, Clone)]
pub enum RoutingCommand {
    /// Validate proposed metadata, then refuse non-legacy adoption until playback support.
    SetRouting(Vec<crate::RoutingEdge>),
    /// Add/change a post-fader stereo feed to a track input; zero removes it.
    SetAudioFeed {
        source: crate::RoutingOwner,
        destination: TrackId,
        gain: f32,
    },
    /// Select a post-mixer key track. None returns to the internal detector.
    SetSidechain {
        device: DeviceId,
        source: Option<TrackId>,
    },
    /// Assign or clear a hosted multi-output device's audio bus destination.
    SetDeviceOutputRoute {
        device: DeviceId,
        bus_index: u16,
        destination: Option<crate::DeviceOutputDestination>,
    },
    /// Select authored MIDI from another track; None restores local MIDI.
    SetMidiSource {
        destination: TrackId,
        source: Option<TrackId>,
    },
    /// Assign or clear a track's single selected stereo audio input in one atomic edit.
    AssignTrackAudioInput {
        destination: TrackId,
        source: Option<crate::RoutingOwner>,
    },
    /// Set a track's exclusive post-fader dry output destination.
    SetTrackOutput {
        track: TrackId,
        destination: crate::TrackOutputDestination,
    },
    /// Set a track's canonical input monitoring mode (In / Auto / Off).
    SetTrackInputMonitoring {
        track: TrackId,
        mode: crate::InputMonitoring,
    },
    /// Adopt or change a bounded additive stereo Return feed; zero removes it.
    SetReturnFeed {
        source: ReturnId,
        destination: ReturnId,
        gain: f32,
    },
}
