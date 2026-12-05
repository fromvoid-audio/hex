//! Public constants, errors, descriptors, config, and diagnostics for hardware routing.

use hex_lattice_contract::{
    HardwareAudioPortRef, HardwareMidiPortRef, MAX_DEVICE_SAMPLE_RATE, MAX_HARDWARE_CHANNEL_PAIR,
    MIN_DEVICE_SAMPLE_RATE, is_supported_device_sample_rate, validate_hardware_port_id,
};
use std::fmt;

/// Minimum admitted sample rate for the hardware loopback bridge (Hz).
pub const HARDWARE_LOOPBACK_MIN_SAMPLE_RATE: u32 = MIN_DEVICE_SAMPLE_RATE;
/// Maximum admitted sample rate for the hardware loopback bridge (Hz).
pub const HARDWARE_LOOPBACK_MAX_SAMPLE_RATE: u32 = MAX_DEVICE_SAMPLE_RATE;
/// Maximum stereo frames processed in one preallocated loopback block.
pub const HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES: usize = 4_096;
/// Minimum preallocated slot capacity per ring direction.
pub const HARDWARE_LOOPBACK_MIN_SLOT_CAPACITY: usize = 2;
/// Maximum preallocated slot capacity per ring direction.
pub const HARDWARE_LOOPBACK_MAX_SLOT_CAPACITY: usize = 16;
/// Bounded linear de-click fade length across connect, disconnect, stop, underrun,
/// rate-mismatch, and feedback-guard transitions.
pub const DECLICK_FRAMES: usize = 32;
/// Maximum linear gain accepted on send/return paths (slightly above +12 dB).
pub const MAX_HARDWARE_LINEAR_GAIN: f32 = 4.0;
/// Maximum MIDI messages carried per preallocated hardware block.
pub const HARDWARE_LOOPBACK_MAX_MIDI_PER_BLOCK: usize = 256;
/// Default calibration impulse amplitude (headroom below clip, well above noise floor).
pub const DEFAULT_CALIBRATION_IMPULSE_AMPLITUDE: f32 = 0.5;
/// Default minimum correlation threshold for loopback impulse detection.
pub const DEFAULT_CALIBRATION_THRESHOLD: f32 = 0.25;
/// Default sample-magnitude ceiling above which calibration rejects a clipped return.
pub const DEFAULT_CALIBRATION_CLIP_THRESHOLD: f32 = 0.995;
/// Default ratio above which a secondary distinct peak is rejected as ambiguous.
pub const DEFAULT_CALIBRATION_AMBIGUITY_RATIO: f32 = 0.85;
/// Maximum stereo channel pairs a hardware endpoint descriptor may advertise (`1..=32`).
pub const MAX_HARDWARE_STEREO_PAIRS: u8 = MAX_HARDWARE_CHANNEL_PAIR + 1;

/// Operating mode of a bounded hardware loopback bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardwareRouteMode {
    ExternalAudioEffect,
    ExternalInstrument,
}

/// Explicit lifecycle state of a hardware loopback route.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum HardwareRouteStatus {
    #[default]
    Unavailable = 0,
    Active = 1,
    Disconnected = 2,
    FeedbackBlocked = 3,
    RateMismatch = 4,
    Stopped = 5,
}

impl HardwareRouteStatus {
    pub(super) const fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Active,
            2 => Self::Disconnected,
            3 => Self::FeedbackBlocked,
            4 => Self::RateMismatch,
            5 => Self::Stopped,
            _ => Self::Unavailable,
        }
    }

    /// Lowercase status label suitable for user-facing status/error text.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Active => "active",
            Self::Disconnected => "disconnected",
            Self::FeedbackBlocked => "feedback blocked",
            Self::RateMismatch => "rate mismatch",
            Self::Stopped => "stopped",
        }
    }
}

impl fmt::Display for HardwareRouteStatus {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.as_str())
    }
}

/// Typed admission, configuration, and calibration errors with lowercase messages.
#[derive(Clone, Debug, PartialEq)]
pub enum HardwareRouteError {
    UnassignedSendPort,
    UnassignedReturnPort,
    UnassignedMidiPort,
    InvalidPortRef {
        role: &'static str,
    },
    EndpointMissing {
        role: &'static str,
        port_id: String,
    },
    ChannelPairOutOfRange {
        role: &'static str,
        requested: u8,
        available_pairs: u8,
    },
    SampleRateMismatch {
        role: &'static str,
        expected_hz: u32,
        actual_hz: u32,
    },
    FeedbackGuardBlocked {
        port_id: String,
        channel_pair: u8,
    },
    InvalidSampleRate(u32),
    InvalidBlockFrames(usize),
    InvalidSlotCapacity(usize),
    InvalidLatencyFrames {
        requested: u32,
        max: u32,
    },
    InvalidGain(f32),
    InvalidDryWet(f32),
    InvalidCalibrationConfig(&'static str),
    CalibrationRouteUnavailable(HardwareRouteStatus),
    CalibrationNoReturnSignal {
        peak: f32,
        threshold: f32,
    },
    CalibrationClippedReturn {
        peak: f32,
    },
    CalibrationAmbiguousPeak {
        primary_frame: u32,
        secondary_frame: u32,
    },
    CalibrationOutOfRange {
        measured_frames: u32,
        max_frames: u32,
    },
    CalibrationIncomplete {
        captured_frames: usize,
        required_frames: usize,
    },
    GenerationExhausted,
}

impl fmt::Display for HardwareRouteError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnassignedSendPort => write!(out, "hardware send port is unassigned"),
            Self::UnassignedReturnPort => write!(out, "hardware return port is unassigned"),
            Self::UnassignedMidiPort => write!(out, "hardware midi port is unassigned"),
            Self::InvalidPortRef { role } => write!(out, "invalid hardware {role} port reference"),
            Self::EndpointMissing { role, port_id } => {
                write!(
                    out,
                    "hardware {role} endpoint '{port_id}' is unavailable or disconnected"
                )
            }
            Self::ChannelPairOutOfRange {
                role,
                requested,
                available_pairs,
            } => write!(
                out,
                "hardware {role} stereo channel pair {requested} is out of range (available pairs: {available_pairs})"
            ),
            Self::SampleRateMismatch {
                role,
                expected_hz,
                actual_hz,
            } => write!(
                out,
                "hardware {role} sample rate {actual_hz} hz does not match session rate {expected_hz} hz"
            ),
            Self::FeedbackGuardBlocked {
                port_id,
                channel_pair,
            } => write!(
                out,
                "hardware feedback guard blocked aliased send/return port '{port_id}' pair {channel_pair}"
            ),
            Self::InvalidSampleRate(rate) => write!(
                out,
                "invalid hardware loopback sample rate {rate} hz (expected {HARDWARE_LOOPBACK_MIN_SAMPLE_RATE}..={HARDWARE_LOOPBACK_MAX_SAMPLE_RATE})"
            ),
            Self::InvalidBlockFrames(frames) => write!(
                out,
                "invalid hardware loopback max block frames {frames} (expected 1..={HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES})"
            ),
            Self::InvalidSlotCapacity(capacity) => write!(
                out,
                "invalid hardware loopback slot capacity {capacity} (expected {HARDWARE_LOOPBACK_MIN_SLOT_CAPACITY}..={HARDWARE_LOOPBACK_MAX_SLOT_CAPACITY})"
            ),
            Self::InvalidLatencyFrames { requested, max } => write!(
                out,
                "hardware latency {requested} frames exceeds maximum {max} frames"
            ),
            Self::InvalidGain(gain) => write!(
                out,
                "invalid hardware loopback gain {gain} (expected finite 0.0..={MAX_HARDWARE_LINEAR_GAIN})"
            ),
            Self::InvalidDryWet(dry_wet) => write!(
                out,
                "invalid hardware loopback dry/wet mix {dry_wet} (expected finite 0.0..=1.0)"
            ),
            Self::InvalidCalibrationConfig(reason) => {
                write!(out, "invalid loopback calibration configuration: {reason}")
            }
            Self::CalibrationRouteUnavailable(status) => {
                write!(
                    out,
                    "loopback calibration refused while route status is {status}"
                )
            }
            Self::CalibrationNoReturnSignal { peak, threshold } => write!(
                out,
                "loopback calibration found no return impulse above threshold (peak {peak:.4} < {threshold:.4})"
            ),
            Self::CalibrationClippedReturn { peak } => {
                write!(
                    out,
                    "loopback calibration return signal clipped (peak {peak:.4})"
                )
            }
            Self::CalibrationAmbiguousPeak {
                primary_frame,
                secondary_frame,
            } => write!(
                out,
                "loopback calibration return signal had ambiguous peaks at frames {primary_frame} and {secondary_frame}"
            ),
            Self::CalibrationOutOfRange {
                measured_frames,
                max_frames,
            } => write!(
                out,
                "loopback calibration measured delay {measured_frames} frames exceeds window {max_frames} frames"
            ),
            Self::CalibrationIncomplete {
                captured_frames,
                required_frames,
            } => write!(
                out,
                "loopback calibration capture incomplete ({captured_frames} < {required_frames} frames)"
            ),
            Self::GenerationExhausted => {
                write!(out, "hardware loopback generation counter exhausted")
            }
        }
    }
}

impl std::error::Error for HardwareRouteError {}

/// Active discovered hardware audio endpoint described by stable `port_id`, available
/// stereo channel pairs, and active sample rate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HardwareEndpointDescriptor {
    pub port_id: String,
    pub stereo_pair_count: u8,
    pub sample_rate: u32,
}

impl HardwareEndpointDescriptor {
    /// Construct and validate a discovered hardware audio endpoint descriptor.
    pub fn new(
        port_id: impl Into<String>,
        stereo_pair_count: u8,
        sample_rate: u32,
    ) -> Result<Self, HardwareRouteError> {
        let port_id = port_id.into();
        if port_id.is_empty() || validate_hardware_port_id(&port_id).is_err() {
            return Err(HardwareRouteError::InvalidPortRef { role: "endpoint" });
        }
        if stereo_pair_count == 0 || stereo_pair_count > MAX_HARDWARE_STEREO_PAIRS {
            return Err(HardwareRouteError::ChannelPairOutOfRange {
                role: "endpoint",
                requested: stereo_pair_count,
                available_pairs: MAX_HARDWARE_STEREO_PAIRS,
            });
        }
        if !is_supported_device_sample_rate(sample_rate) {
            return Err(HardwareRouteError::InvalidSampleRate(sample_rate));
        }
        Ok(Self {
            port_id,
            stereo_pair_count,
            sample_rate,
        })
    }
}

/// Authored hardware route identity preserved across disconnects, rate mismatches,
/// feedback-guard blocks, and stop transitions so recovery binds strictly by saved ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HardwareRouteIdentity {
    pub mode: HardwareRouteMode,
    pub send: HardwareAudioPortRef,
    pub return_port: HardwareAudioPortRef,
    pub midi_out: HardwareMidiPortRef,
    pub feedback_guard_enabled: bool,
}

impl HardwareRouteIdentity {
    /// Construct an External Audio Effect route identity.
    pub fn external_audio_effect(
        send: HardwareAudioPortRef,
        return_port: HardwareAudioPortRef,
        feedback_guard_enabled: bool,
    ) -> Self {
        Self {
            mode: HardwareRouteMode::ExternalAudioEffect,
            send,
            return_port,
            midi_out: HardwareMidiPortRef::unassigned(),
            feedback_guard_enabled,
        }
    }

    /// Construct an External Instrument route identity.
    pub fn external_instrument(
        midi_out: HardwareMidiPortRef,
        audio_return: HardwareAudioPortRef,
    ) -> Self {
        Self {
            mode: HardwareRouteMode::ExternalInstrument,
            send: HardwareAudioPortRef::unassigned(),
            return_port: audio_return,
            midi_out,
            feedback_guard_enabled: false,
        }
    }
}

/// Validated configuration for [`HardwareLoopbackPair`].
#[derive(Clone, Debug, PartialEq)]
pub struct HardwareLoopbackConfig {
    pub identity: HardwareRouteIdentity,
    pub sample_rate: u32,
    pub max_block_frames: usize,
    pub slot_capacity: usize,
    pub send_gain: f32,
    pub return_gain: f32,
    pub dry_wet: f32,
    pub initial_status: HardwareRouteStatus,
}

impl HardwareLoopbackConfig {
    /// Validate every numeric bound, ring capacity, and port reference format.
    pub fn validate(&self) -> Result<(), HardwareRouteError> {
        if !is_supported_device_sample_rate(self.sample_rate) {
            return Err(HardwareRouteError::InvalidSampleRate(self.sample_rate));
        }
        if self.max_block_frames == 0 || self.max_block_frames > HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES
        {
            return Err(HardwareRouteError::InvalidBlockFrames(
                self.max_block_frames,
            ));
        }
        if !(HARDWARE_LOOPBACK_MIN_SLOT_CAPACITY..=HARDWARE_LOOPBACK_MAX_SLOT_CAPACITY)
            .contains(&self.slot_capacity)
        {
            return Err(HardwareRouteError::InvalidSlotCapacity(self.slot_capacity));
        }
        validate_gains(self.send_gain, self.return_gain, self.dry_wet)?;
        self.identity
            .send
            .validate()
            .map_err(|_| HardwareRouteError::InvalidPortRef { role: "send" })?;
        self.identity
            .return_port
            .validate()
            .map_err(|_| HardwareRouteError::InvalidPortRef { role: "return" })?;
        self.identity
            .midi_out
            .validate()
            .map_err(|_| HardwareRouteError::InvalidPortRef { role: "midi" })?;
        Ok(())
    }
}

pub(super) fn validate_gains(
    send_gain: f32,
    return_gain: f32,
    dry_wet: f32,
) -> Result<(), HardwareRouteError> {
    if !send_gain.is_finite() || !(0.0..=MAX_HARDWARE_LINEAR_GAIN).contains(&send_gain) {
        return Err(HardwareRouteError::InvalidGain(send_gain));
    }
    if !return_gain.is_finite() || !(0.0..=MAX_HARDWARE_LINEAR_GAIN).contains(&return_gain) {
        return Err(HardwareRouteError::InvalidGain(return_gain));
    }
    if !dry_wet.is_finite() || !(0.0..=1.0).contains(&dry_wet) {
        return Err(HardwareRouteError::InvalidDryWet(dry_wet));
    }
    Ok(())
}

/// Lock-free atomic diagnostic snapshot readable from control without blocking callback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HardwareLoopbackDiagnostics {
    pub active_generation: u64,
    pub status: HardwareRouteStatus,
    pub blocks_sent: u64,
    pub blocks_received: u64,
    pub send_overruns: u64,
    pub return_underruns: u64,
    pub stale_blocks_discarded: u64,
    pub non_finite_return_samples: u64,
    pub priority_stops_handled: u64,
    pub note_offs_emitted: u64,
    pub malformed_midi_ignored: u64,
}

/// Per-block observable outcome returned by [`HardwareLoopbackCallback`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardwareBlockOutcome {
    pub generation: u64,
    pub status: HardwareRouteStatus,
    pub frame_count: usize,
    pub sent_to_hardware: bool,
    pub received_from_hardware: bool,
    pub declick_active: bool,
    pub stale_discarded_in_block: usize,
    pub priority_stop_handled: bool,
    pub note_offs_emitted: usize,
    pub remaining_pending_note_offs: usize,
}

/// Control-side reclamation receipt proving 100% of preallocated blocks were reclaimed
/// strictly on the control thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardwareRetirementReport {
    pub reclaimed_send_blocks: usize,
    pub reclaimed_return_blocks: usize,
    pub total_reclaimed_blocks: usize,
}

#[inline]
pub(super) fn sanitize_finite(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}
