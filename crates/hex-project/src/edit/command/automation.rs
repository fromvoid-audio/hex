//! Automation lock wrapper, track gain/mixer automation, and device automation/touch commands.
use super::Command;
use crate::{DeviceId, TrackId};

#[derive(Debug, Clone)]
pub enum AutomationCommand {
    /// Execute an edit with track and device automation locked in place.
    /// Time-range edits leave track gain, mixer, and device automation untouched.
    WithLockedAutomation(Box<Command>),
    /// Atomically splice a bounded touch span, preserving the underlying base curve.
    SpliceGainTouch {
        track: TrackId,
        expected_epoch: u64,
        span: crate::GainTouchSpan,
    },
    /// One completed take, including loop passes, commits as one history edit.
    SpliceGainTouchBatch {
        track: TrackId,
        expected_epoch: u64,
        spans: Vec<crate::GainTouchSpan>,
    },
    ReplaceTrackGainEnvelope {
        track: TrackId,
        points: Vec<crate::GainPoint>,
    },
    UpsertTrackGainPoint {
        track: TrackId,
        point: crate::GainPoint,
    },
    MoveTrackGainPoint {
        track: TrackId,
        from: crate::BeatTime,
        to: crate::BeatTime,
    },
    RemoveTrackGainPoint {
        track: TrackId,
        beat: crate::BeatTime,
    },
    /// Clear base and recorded overlays, retaining the recording epoch high-water mark.
    ClearTrackGainEnvelope { track: TrackId },
    /// Replace or clear a track mixer automation lane (balance/pan, mute, or send level).
    SetTrackMixerAutomation {
        track: TrackId,
        target: crate::MixerLaneTarget,
        points: Vec<crate::MixerAutomationPoint>,
    },
    /// Splice half-open touches in one history edge. VST3 targets require the
    /// exact captured class; native/host targets require no class stamp.
    SpliceDeviceAutomationTouch {
        device: DeviceId,
        target: crate::DeviceAutomationTarget,
        vst3_class: Option<[u8; 16]>,
        spans: Vec<crate::DeviceAutomationTouchSpan>,
    },
    /// Adopt a complete group of two to eight distinct raw VST3 ParamIDs on
    /// one exact device and class. Lanes are ordered by raw ID, including zero.
    SpliceVst3AutomationTouchGroup {
        device: DeviceId,
        class: [u8; 16],
        lanes: Vec<(u32, Vec<crate::DeviceAutomationTouchSpan>)>,
    },
    ReplaceDeviceAutomationTarget {
        device: DeviceId,
        target: hex_lattice_contract::DeviceAutomationTarget,
        points: Vec<crate::AutomationPoint>,
    },
    /// Replace or clear a lane that a track inside a group writes for one of the
    /// group's devices. See [`crate::TrackDeviceAutomation`] for its values.
    ReplaceGroupDeviceAutomation {
        track: TrackId,
        device: DeviceId,
        target: hex_lattice_contract::DeviceAutomationTarget,
        points: Vec<crate::AutomationPoint>,
    },
    /// Provider-parameter convenience; host trims use the typed target command.
    ReplaceDeviceAutomation {
        device: DeviceId,
        parameter: hex_lattice_contract::ParameterId,
        points: Vec<crate::AutomationPoint>,
    },
    SetDeviceAutomationReadSelection {
        device: DeviceId,
        target: hex_lattice_contract::DeviceAutomationTarget,
        selection: crate::AutomationReadSelection,
    },
    /// Resume every retained device envelope in one canonical history edit.
    ReenableDeviceAutomation,
    /// Set the console automation mode of a single track, return bus, or Main.
    SetAutomationMode {
        owner: crate::AutomationModeOwner,
        mode: crate::AutomationMode,
    },
    /// Set console automation modes for one or more distinct owners in one atomic history edit.
    SetAutomationModes {
        changes: Vec<(crate::AutomationModeOwner, crate::AutomationMode)>,
    },
}
